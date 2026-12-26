//! When a resident replay (`victory replay --serve`) must give its card memory back: a game runs or is about to, a
//! replay runs that does not ask it first, or another's turn on the card has come.

use std::os::windows::fs::FileExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, TerminateProcess,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(process: HANDLE, class: i32, into: *mut core::ffi::c_void, size: u32, needed: *mut u32) -> i32;
}

/// `ProcessCommandLineInformation`: a `UNICODE_STRING` with the text after it.
const COMMAND_LINE: i32 = 60;

/// The command line of a process, if it may be asked.
fn command_line(pid: u32) -> Option<String> {
    // SAFETY: a handle closed below; the buffer is of the size said, and 8-byte aligned for the string's header.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut into = vec![0u64; 8 << 10];
        let mut needed = 0;
        let status = NtQueryInformationProcess(process, COMMAND_LINE, into.as_mut_ptr().cast(), (into.len() * 8) as u32, &mut needed);
        CloseHandle(process);
        if status < 0 {
            return None;
        }
        let text = &*into.as_ptr().cast::<UNICODE_STRING>();
        if text.Buffer.is_null() {
            return None;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(text.Buffer, usize::from(text.Length / 2))))
    }
}

/// The words of a command line after the program: its path, quoted or not, is not one of them.
fn words(line: &str) -> std::str::SplitWhitespace<'_> {
    let line = line.trim_start();
    let rest = match line.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').map_or("", |x| x.1),
        None => line.split_once(char::is_whitespace).map_or("", |x| x.1),
    };
    rest.split_whitespace()
}

/// Whether the command line of a `victory` process starts a title.
pub fn plays(line: &str) -> bool {
    words(line).any(|w| matches!(w, "run" | "play"))
}

/// Whether a command line, of a program of any name, runs a recorded frame on the card: its first words are
/// `replay <a path>`, and none of what only reads the capture or translates it follows. (Copies of the layer are run
/// under many names: `base.exe`, `replay-runner.exe`, `sets.exe`. A shell whose command merely says so does not count.)
pub fn replays(line: &str) -> bool {
    let cpu = ["--retranslate", "--identity", "--listing", "--dump", "--flow", "--hazards", "--dispatch-census", "--ei-census"];
    let mut all = words(line);
    all.next() == Some("replay")
        && all.next().is_some_and(|path| !path.starts_with('-') && path.contains(['/', '\\']))
        && !words(line).any(|w| cpu.iter().any(|c| w.split('=').next() == Some(c)))
}

/// Another process on the card that the card's line does not speak for: a game, by a `victory*.exe` that plays (one
/// whose command line cannot be read counts as one); and with `holding`, the frame's memory being on the card, a replay
/// of any name, which cannot fit beside it. The crates' test and bench executables do not count.
pub fn other_on_card(holding: bool) -> Option<String> {
    // SAFETY: a snapshot closed below; the entry has its size set.
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if all == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(all, &mut entry) != 0;
        let mut found = None;
        while more && found.is_none() {
            let length = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..length]).to_lowercase();
            let ours = name.starts_with("victory") && !name.starts_with("victory_");
            if (ours || holding) && !name.starts_with("victory_") && entry.th32ProcessID != GetCurrentProcessId() {
                let there = match command_line(entry.th32ProcessID) {
                    Some(line) => (ours && plays(&line)) || (holding && replays(&line)),
                    None => ours,
                };
                found = there.then(|| format!("{name} runs"));
            }
            more = Process32NextW(all, &mut entry) != 0;
        }
        CloseHandle(all);
        found
    }
}

/// Who is first in the card's line (`scripts/lab/frame.py`, `Card`: a ticket per asker, the oldest has the card) if that
/// one will not speak to the resident replay: a ticket whose text does not start with `serve `. Those further back do not
/// matter yet: the askers ahead of them are served first. Tickets of processes that are gone are removed, as every asker
/// removes them.
pub fn foreign_first(line: &Path) -> Option<String> {
    let mut all: Vec<_> = std::fs::read_dir(line)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "ticket"))
        .collect();
    all.sort();
    for path in all {
        if std::fs::remove_file(&path).is_ok() {
            continue;
        }
        // (The first byte is the holder's lock; one not written yet is left for the next look.)
        let mut text = [0u8; 200];
        let n = std::fs::File::open(&path).and_then(|f| f.seek_read(&mut text, 1)).unwrap_or(0);
        let text = String::from_utf8_lossy(&text[..n]);
        return (!text.is_empty() && !text.starts_with("serve ")).then(|| text.into_owned());
    }
    None
}

/// Ends this process at once, and with it all it holds of the card: no destructor runs, so none can wait for a lock a
/// busy thread holds.
pub fn end_now() -> ! {
    // SAFETY: this process's own handle.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_takes_the_card() {
        assert!(plays(r#""D:\a run\victory.exe" run --execute x"#));
        assert!(plays("victory.exe play"));
        assert!(!plays(r#""D:\run\victory.exe""#));
        assert!(!plays("victory.exe preload"));
        assert!(replays(r"D:\x\replay-runner.exe replay D:\rec --loops 4"));
        assert!(replays(r#""D:\a b\base.exe" replay "D:/r e c" --awake"#));
        assert!(!replays(r#""D:\play\victory.exe" replay D:\rec --retranslate D:\out"#));
        assert!(!replays("victory.exe replay D:\\rec --identity"));
        assert!(!replays("cargo.exe test --test replay"));
        assert!(!replays("cargo.exe test -p x -- replay --nocapture"));
        assert!(!replays(r#"bash.exe -c "victory replay D:/rec""#));
    }

    #[test]
    fn the_server_leaves_for_the_next_who_does_not_ask_it() {
        let dir = tempfile::tempdir().expect("folder");
        let hold = |name: &str, text: &str| {
            use std::io::Write as _;
            use std::os::windows::fs::OpenOptionsExt as _;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .share_mode(1)
                .open(dir.path().join(name))
                .expect("ticket");
            write!(f, " {text}").expect("written");
            f
        };
        std::fs::write(dir.path().join("1.ticket"), " pass of a process that is gone").expect("written");
        let ours = hold("2.ticket", "serve pass x");
        let theirs = hold("3.ticket", "frame street");
        assert_eq!(foreign_first(dir.path()), None, "behind one who asks the server");
        assert!(!dir.path().join("1.ticket").exists(), "the dead one is removed");
        drop(ours);
        assert_eq!(foreign_first(dir.path()).as_deref(), Some("frame street"));
        drop(theirs);
    }
}
