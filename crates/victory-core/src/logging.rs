//! One tracing setup for every binary.
//!
//! Filter with `VICTORY_LOG` (falls back to `RUST_LOG`), e.g.
//! `VICTORY_LOG=victory_loader=trace,info`. Debug and trace output exist
//! only in builds with the `diagnostics` feature; a plain release build
//! logs info and above whatever the filter asks for.
//!
//! `VICTORY_LOG_FILE=<path>`: every line is added to that file too, without
//! colours (`victory play` names one for each start).
//!
//! `VICTORY_LOG_ASYNC=1` (off unless exactly `1`, read once here): lines go
//! to a queue and a thread of their own writes them to the window and the
//! file. Without it every line is a synchronous console write plus an
//! unbuffered file write on the calling thread. The once-a-second frame
//! meter emits about 60 lines on the submitting thread, and in abwideA and
//! abwideB (28/11) that burst took 0.25 to 0.98 s with gaps of 12 to 125 ms,
//! while the title's present waited for the submit thread. When the queue is
//! full a line is dropped and counted, never waited for. Lines still queued
//! when the process ends are lost, unless the one ending it calls [`drain`]
//! first (the crash reports do).

use std::collections::BTreeMap;
use std::sync::Mutex;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// Lines waiting for the writer thread before new ones are dropped.
const QUEUE_LINES: usize = 16384;

/// Lines dropped because the queue was full (see `VICTORY_LOG_ASYNC`).
pub static DROPPED_LINES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Lines queued and not yet written.
static PENDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Waits until the queued lines are written, two seconds at most (the thread
/// that crashed may hold what the writer needs). For a thread about to end
/// the process; without `VICTORY_LOG_ASYNC` it returns at once.
pub fn drain() {
    let began = std::time::Instant::now();
    while PENDING.load(std::sync::atomic::Ordering::Acquire) != 0 && began.elapsed().as_secs() < 2 {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// A writer that only queues: it never blocks and never touches a file or
/// the console, so a title or submit thread can log without waiting.
#[derive(Clone)]
struct Queued(std::sync::mpsc::SyncSender<Vec<u8>>);

impl std::io::Write for Queued {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        PENDING.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if self.0.try_send(buf.to_vec()).is_err() {
            PENDING.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            DROPPED_LINES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Starts the thread that writes what `Queued` took, in order, until every
/// sender is gone.
fn pump<W: std::io::Write + Send + 'static>(mut sink: W) -> std::io::Result<(Queued, std::thread::JoinHandle<()>)> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(QUEUE_LINES);
    let thread = std::thread::Builder::new().name("victory-log".into()).spawn(move || {
        while let Ok(line) = rx.recv() {
            let _ = sink.write_all(&line);
            PENDING.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
        let _ = sink.flush();
    })?;
    Ok((Queued(tx), thread))
}

/// Warnings and errors this process emits, by `id` (`-` for a line with
/// none), counted on stderr, which every launch uses. The optional file
/// receives the same events without counting them again; filtered lines do not count.
static COUNTS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

/// The warnings and errors logged so far, by id, the most frequent first.
pub fn warning_counts() -> Vec<(String, u64)> {
    let mut all: Vec<(String, u64)> = COUNTS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), *v)).collect();
    all.sort_by_key(|(id, n)| (std::cmp::Reverse(*n), id.clone()));
    all
}

/// Counts the warning or error that a formatted line holds, by its `id="..."` field (the layers' own text,
/// possibly coloured: `<time>  WARN <target>: <message> id="E-..."`). Done on the text, as `victory-core` has no `tracing` of its own
/// to name an event with, and a new dependency would change `Cargo.lock`, which every translation is keyed on.
fn count_line(line: &[u8]) {
    let text = String::from_utf8_lossy(line);
    // The console formatter colours both the level and the field names. Strip
    // its SGR sequences only for counting; the writer keeps the original bytes.
    let mut plain;
    let text: &str = if text.contains("\x1b[") {
        plain = String::with_capacity(text.len());
        let mut parts = text.split("\x1b[");
        plain.push_str(parts.next().unwrap_or_default());
        for part in parts {
            match part.find(|c: char| !c.is_ascii_digit() && c != ';') {
                Some(end) if part.as_bytes()[end] == b'm' => plain.push_str(&part[end + 1..]),
                _ => {
                    plain.push_str("\x1b[");
                    plain.push_str(part);
                }
            }
        }
        &plain
    } else {
        &text
    };
    if !text.split_whitespace().nth(1).is_some_and(|level| level == "WARN" || level == "ERROR") {
        return;
    }
    let id = text.rfind("id=\"").and_then(|at| text[at + 4..].split('"').next()).unwrap_or("-");
    *COUNTS.lock().unwrap_or_else(|e| e.into_inner()).entry(id.to_owned()).or_default() += 1;
}

/// A writer that counts each line before it goes on ([`count_line`]).
struct Counted<W>(W);

impl<W: std::io::Write> std::io::Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        count_line(buf);
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// A file shared by the writers a layer asks for, locked for each write.
#[derive(Clone)]
struct Shared(std::sync::Arc<Mutex<std::fs::File>>);

impl std::io::Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).flush()
    }
}

pub fn init(default_level: &str) {
    init_with_header(default_level, "");
}

// Whitespace-only overrides are unset; preserve the precedence of an
// explicitly supplied, nonempty filter, including invalid directives.
fn selected_filter<'a>(victory: Option<&'a str>, rust: Option<&'a str>) -> Option<&'a str> {
    victory.map(str::trim).filter(|v| !v.is_empty())
        .or_else(|| rust.map(str::trim).filter(|v| !v.is_empty()))
}

/// A run's identity must survive a WARN-only filter and precede queued log lines.
pub fn init_with_header(default_level: &str, header: &str) {
    use std::io::Write as _;
    if !header.is_empty() {
        let _ = writeln!(std::io::stderr(), "{header}");
    }
    let victory = std::env::var("VICTORY_LOG").ok();
    let rust = std::env::var("RUST_LOG").ok();
    let filter = selected_filter(victory.as_deref(), rust.as_deref())
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(default_level));
    // (Opened again right after it was made: a virus scanner may hold a new
    // file for a moment, so a refusal is tried again a few times.)
    let open = |path: &std::ffi::OsString| {
        let mut tries = 0;
        loop {
            match std::fs::OpenOptions::new().create(true).append(true).open(path) {
                Ok(file) => return Some(file),
                Err(_) if tries < 20 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => {
                    eprintln!("VICTORY_LOG_FILE: no log file ({e}); this run logs to this window only");
                    return None;
                }
            }
        }
    };
    let queued = std::env::var("VICTORY_LOG_ASYNC").is_ok_and(|v| v == "1");
    let file = std::env::var_os("VICTORY_LOG_FILE")
        .filter(|path| !path.is_empty())
        .and_then(|path| open(&path))
        .map(|mut file| {
            if !header.is_empty() {
                let _ = writeln!(file, "{header}");
            }
            let layer = tracing_subscriber::fmt::layer().with_target(true).with_ansi(false);
            match queued.then(|| file.try_clone().and_then(pump)).transpose() {
                Ok(Some((q, _))) => layer.with_writer(move || q.clone()).boxed(),
                _ => {
                    let shared = Shared(std::sync::Arc::new(Mutex::new(file)));
                    layer.with_writer(move || shared.clone()).boxed()
                }
            }
        });
    let stderr = tracing_subscriber::fmt::layer().with_target(true);
    let stderr = match queued.then(|| pump(std::io::stderr())).transpose() {
        Ok(Some((q, _))) => stderr.with_writer(move || Counted(q.clone())).boxed(),
        _ => stderr.with_writer(|| Counted(std::io::stderr())).boxed(),
    };
    let _ = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(stderr)
        .with(file)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn whitespace_log_overrides_are_unset() {
        assert_eq!(selected_filter(Some("  info  "), Some("warn")), Some("info"));
        assert_eq!(selected_filter(Some(""), Some(" warn ")), Some("warn"));
        assert_eq!(selected_filter(Some(" \t"), Some(" ")), None);
        assert_eq!(selected_filter(None, Some("debug")), Some("debug"));
        assert_eq!(selected_filter(Some("bad directive"), Some("info")), Some("bad directive"));
    }

    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn warnings_and_errors_are_counted_by_id() {
        let before = |id: &str| warning_counts().iter().find(|(i, _)| i == id).map_or(0, |(_, n)| *n);
        for with_file in [false, true] {
            for ansi in [false, true] {
                let id = format!("E-TEST-COUNT-{with_file}-{ansi}");
                let (a, b) = (before(&id), before("-"));
                let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                let copy = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                let mut stderr = Counted(Sink(out.clone()));
                let mut file = with_file.then(|| Sink(copy.clone()));
                let mut expected = Vec::new();
                for (level, named) in [("WARN", true), ("ERROR", true), ("ERROR", false), ("INFO", true)] {
                    let field = if !named {
                        String::new()
                    } else if ansi {
                        format!(" \x1b[3mid\x1b[0m\x1b[2m=\x1b[0m\"{id}\"")
                    } else {
                        format!(" id=\"{id}\"")
                    };
                    let line = if ansi {
                        format!("\x1b[2m2026-12-04T00:37:51.9Z\x1b[0m \x1b[33m{level:>5}\x1b[0m victory_core::test: WARN in the message{field}\n")
                    } else {
                        format!("2026-12-04T00:37:51.9Z {level:>5} victory_core::test: WARN in the message{field}\n")
                    };
                    stderr.write_all(line.as_bytes()).unwrap();
                    if let Some(file) = &mut file {
                        file.write_all(line.as_bytes()).unwrap();
                    }
                    expected.extend_from_slice(line.as_bytes());
                }
                assert_eq!((before(&id) - a, before("-") - b), (2, 1));
                assert_eq!(*out.lock().unwrap(), expected);
                if with_file {
                    assert_eq!(*copy.lock().unwrap(), expected);
                }
            }
        }
    }

    #[test]
    fn queued_lines_arrive_in_order() {
        let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (mut q, thread) = pump(Sink(out.clone())).unwrap();
        q.write_all(b"one
").unwrap();
        q.write_all(b"two
").unwrap();
        drop(q);
        thread.join().unwrap();
        assert_eq!(&*out.lock().unwrap(), b"one
two
");
    }

    #[test]
    fn a_full_queue_drops_and_counts_instead_of_waiting() {
        let (tx, _rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
        let mut q = Queued(tx);
        let before = DROPPED_LINES.load(std::sync::atomic::Ordering::Relaxed);
        q.write_all(b"a").unwrap();
        q.write_all(b"b").unwrap();
        assert!(DROPPED_LINES.load(std::sync::atomic::Ordering::Relaxed) > before);
    }
}
