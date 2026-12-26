//! The record written whole (`VICTORY_FLIGHT_NAMES=1`): a thread of its own, `victory-flight-stream`, takes what
//! every ring has got since its last look ten times a second and appends it to `flight-<run>-whole-<n>.bin` beside
//! the run's log, from the first present to the end of the process. A ring holds the last seconds of a run and a
//! dump of it 20 at most, so most long frames of a measured window had no record; this one has them all, also when
//! the process is ended from outside (at most the last tenth of a second goes).
//!
//! No thread of the title or of the layer does more than without it: the rings are read where they are. What a
//! ring's writer overwrote before it was read is counted and written down as lost; of a thread that ends, what it
//! wrote since the last look goes uncounted if another takes its ring before the next one.
//!
//! The file: `VFLS1\n`, then records of a byte of kind, four of length (little-endian) and that many:
//! 1 `hz=`, `start_tsc=`, `start_unix=`, `env=` lines; 2 a thread (id, name); 3 a text (the word events name it by, the text);
//! 4 events of a thread (id, then 32 bytes each, as the ring holds them); 5 events lost (thread id, count);
//! 6 the module an address is in (address, the module's base, name); 7 what of the title's lies at an address
//! (address, its first byte, length, kind).

use std::collections::{HashMap, HashSet};
use std::io::Write;

use super::*;

const EVERY: std::time::Duration = std::time::Duration::from_millis(100);
/// Looks after which what lies at a faulting block is asked again (buffers come and go).
const CLASS_AGAIN: u64 = 10;

/// Starts the writer (once).
pub(super) fn spawn() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(error) = std::thread::Builder::new().name("victory-flight-stream".into()).spawn(run) {
            tracing::warn!(%error, id = "E-GPU-FLIGHT-NO-STREAM", "the flight record is not written whole (VICTORY_FLIGHT_NAMES)");
        }
    });
}

/// (At the normal priority: a thread that is kept from a processor on a busy PC loses what the small rings lap.)
fn run() {
    let mut path = dump_path("whole");
    path.set_extension("bin");
    let written = std::fs::File::create(&path).and_then(|file| {
        tracing::info!(target: "victory_gpu::flight", "flight recorder: written whole to {} (VICTORY_FLIGHT_NAMES)", path.display());
        Stream::new(std::io::BufWriter::with_capacity(1 << 20, file)).run()
    });
    if let Err(error) = written {
        tracing::warn!(%error, id = "E-GPU-FLIGHT-NO-STREAM", "the flight record is not written whole (VICTORY_FLIGHT_NAMES)");
    }
}

/// Where a ring was read to, and whose it was.
#[derive(Clone, Copy, Default)]
struct Read {
    head: u64,
    tid: u32,
}

struct Stream<W: Write> {
    out: W,
    rings: [Read; MAX_RINGS + 2],
    texts: HashSet<u64>,
    code: HashSet<u64>,
    classes: HashMap<u64, u64>,
    looks: u64,
}

impl<W: Write> Stream<W> {
    fn new(out: W) -> Self {
        Stream { out, rings: [Read::default(); MAX_RINGS + 2], texts: HashSet::new(), code: HashSet::new(), classes: HashMap::new(), looks: 0 }
    }

    fn record(&mut self, kind: u8, parts: &[&[u8]]) -> std::io::Result<()> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        self.out.write_all(&[kind])?;
        self.out.write_all(&(len as u32).to_le_bytes())?;
        parts.iter().try_for_each(|p| self.out.write_all(p))
    }

    /// The clock's rate is measured ever better as the run goes on: written now and again.
    fn header(&mut self) -> std::io::Result<()> {
        // (When the recorder's clock stood at its start, so that a reader can find a moment a script noted.)
        let now_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64();
        let start_unix = now_unix - now().wrapping_sub(start().tsc) as f64 / hz();
        let text = format!("hz={:.0}\nstart_tsc={}\nstart_unix={start_unix:.3}\nenv={}", hz(), start().tsc, env_set().join(" "));
        self.record(1, &[text.as_bytes()])
    }

    fn run(mut self) -> std::io::Result<()> {
        self.out.write_all(b"VFLS1\n")?;
        loop {
            if self.looks.is_multiple_of(100) {
                self.header()?;
            }
            self.look()?;
            self.out.flush()?;
            std::thread::sleep(EVERY);
        }
    }

    /// What every ring got since the last look.
    fn look(&mut self) -> std::io::Result<()> {
        self.looks += 1;
        for at in 0..MAX_RINGS + 2 {
            let ring = if at < MAX_RINGS {
                // SAFETY: rings are never freed.
                unsafe { RINGS[at].load(Acquire).as_ref() }
            } else {
                CARD_MADE[at - MAX_RINGS].get().copied()
            };
            if let Some(ring) = ring {
                self.ring(at, ring)?;
            }
        }
        Ok(())
    }

    fn ring(&mut self, at: usize, ring: &Ring) -> std::io::Result<()> {
        let (tid, head) = (ring.tid.load(Relaxed), ring.head.load(Acquire));
        let mut read = self.rings[at];
        if read.tid != tid || head < read.head {
            read = Read { head: 0, tid };
            let name = ring.name.lock().unwrap_or_else(|e| e.into_inner()).clone();
            self.record(2, &[&tid.to_le_bytes(), name.as_bytes()])?;
        }
        if head == read.head {
            self.rings[at] = read;
            return Ok(());
        }
        let len = ring.len as u64;
        let from = read.head.max(head.saturating_sub(len));
        let mut events: Vec<Ev> = (from..head)
            // SAFETY: inside the buffer; a racy copy of plain bytes.
            .map(|i| unsafe { ring.buf.add(i as usize & (ring.len - 1)).read_volatile() })
            .collect();
        // What the writer may have overwritten while it was copied.
        let lapped = (ring.head.load(Acquire) + 1).saturating_sub(len).saturating_sub(from).min(events.len() as u64);
        events.drain(..lapped as usize);
        let lost = from - read.head + lapped;
        if lost != 0 {
            self.record(5, &[&tid.to_le_bytes(), &lost.to_le_bytes()])?;
        }
        for e in &events {
            self.about(e)?;
        }
        // SAFETY: `Ev` is 32 bytes of plain numbers with no padding (the size is asserted), read as bytes.
        let bytes = unsafe { std::slice::from_raw_parts(events.as_ptr().cast::<u8>(), size_of_val(&events[..])) };
        self.record(4, &[&tid.to_le_bytes(), bytes])?;
        read.head = head;
        self.rings[at] = read;
        Ok(())
    }

    /// What a reader of the file cannot know from the event's numbers: its text, the module of an instruction, what
    /// lies at an address.
    fn about(&mut self, e: &Ev) -> std::io::Result<()> {
        if named(e.kind) && e.name != 0 && self.texts.insert(e.name) {
            self.record(3, &[&e.name.to_le_bytes(), crate::freeze::unpack(e.name).as_bytes()])?;
        }
        if e.kind == FAULT_CODE
            && self.code.insert(e.name)
            && let Some((base, module)) = crate::freeze::module_at(e.name)
        {
            self.record(6, &[&e.name.to_le_bytes(), &(base as u64).to_le_bytes(), module.as_bytes()])?;
        }
        if e.kind == FAULT {
            let block = e.a >> 16;
            if self.classes.get(&block).is_none_or(|&look| self.looks - look >= CLASS_AGAIN) {
                let (kind, start, len) = crate::watch::names::class_of(e.a as usize);
                self.record(7, &[&e.a.to_le_bytes(), &(start as u64).to_le_bytes(), &(len as u64).to_le_bytes(), kind.as_bytes()])?;
                self.classes.insert(block, self.looks);
            }
        }
        Ok(())
    }
}
