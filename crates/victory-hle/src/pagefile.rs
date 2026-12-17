//! The page files of the PC and the free space of their drives, for the startup report.
//!
//! Windows grows a page file on demand, and a drive with little free space cannot be counted on
//! to raise the commit limit: the title commits more than a 16 GB PC holds, so a full page-file
//! drive ends in a commit refusal in the middle of a run. The report says it before the run.

/// Free space under which a page-file drive is reported as too full to grow its page file (2 GiB).
pub const DRIVE_RESERVE: u64 = 2 << 30;

/// The drive letter, upper case, of a file named as the system names page files
/// (`\??\C:\pagefile.sys`, or without the `\??\` prefix); `None` for a name without one.
pub fn drive_of(nt_path: &str) -> Option<char> {
    let path = nt_path.strip_prefix("\\??\\").unwrap_or(nt_path);
    match path.as_bytes() {
        [letter, b':', ..] if letter.is_ascii_alphabetic() => Some(letter.to_ascii_uppercase() as char),
        _ => None,
    }
}

/// One page file of the system: its drive, its size now, and the free space of that drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageFile {
    pub drive: char,
    /// Bytes the page file has now.
    pub size: u64,
    /// Bytes free on its drive; `None` when Windows does not say.
    pub drive_free: Option<u64>,
}

/// The startup report line of one page file, and whether it is a warning: the drive has less
/// than [`DRIVE_RESERVE`] free (or Windows does not say how much).
pub fn report_line(file: &PageFile) -> (String, bool) {
    let mib = |bytes: u64| bytes >> 20;
    match file.drive_free {
        Some(free) if free >= DRIVE_RESERVE => (
            format!("page file {}: {} MiB, {} MiB free on the drive", file.drive, mib(file.size), mib(free)),
            false,
        ),
        Some(free) => (
            format!(
                "page file {}: {} MiB, only {} MiB free on the drive (under {} MiB): Windows may not be able to grow it, \
                 and the title can reach the commit limit",
                file.drive,
                mib(file.size),
                mib(free),
                mib(DRIVE_RESERVE),
            ),
            true,
        ),
        None => (
            format!("page file {}: {} MiB, the free space of the drive is not known", file.drive, mib(file.size)),
            true,
        ),
    }
}

/// The page files of the PC, with their drives' free space; empty when there is none or the
/// system does not say. Not on Windows: always empty.
#[cfg(windows)]
pub fn page_files() -> Vec<PageFile> {
    use windows_sys::core::BOOL;
    use windows_sys::Win32::System::ProcessStatus::{ENUM_PAGE_FILE_INFORMATION, K32EnumPageFilesW};
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

    /// Called once per page file, on this thread, inside `K32EnumPageFilesW`.
    unsafe extern "system" fn each(
        context: *mut core::ffi::c_void,
        info: *mut ENUM_PAGE_FILE_INFORMATION,
        name: windows_sys::core::PCWSTR,
    ) -> BOOL {
        // SAFETY: the context is the `Vec` of `page_files` below and the system passes a valid
        // information record and a NUL-terminated name for the call.
        let (found, info, name) = unsafe {
            let mut len = 0;
            while *name.add(len) != 0 {
                len += 1;
            }
            (&mut *context.cast::<Vec<(String, u64)>>(), &*info, String::from_utf16_lossy(core::slice::from_raw_parts(name, len)))
        };
        found.push((name, info.TotalSize as u64));
        1
    }

    // SAFETY: plain data the call fills in.
    let page_size = unsafe {
        let mut system: SYSTEM_INFO = std::mem::zeroed();
        GetSystemInfo(&mut system);
        u64::from(system.dwPageSize)
    };
    let mut found: Vec<(String, u64)> = Vec::new();
    // SAFETY: `each` only uses the context as the `Vec` it is, and `found` outlives the call.
    if unsafe { K32EnumPageFilesW(Some(each), (&raw mut found).cast()) } == 0 {
        return Vec::new();
    }
    found
        .into_iter()
        .filter_map(|(name, pages)| {
            let drive = drive_of(&name)?;
            Some(PageFile { drive, size: pages.saturating_mul(page_size), drive_free: drive_free(drive) })
        })
        .collect()
}

#[cfg(not(windows))]
pub fn page_files() -> Vec<PageFile> {
    Vec::new()
}

/// The free space on a drive for this process, in bytes; `None` when Windows does not say.
#[cfg(windows)]
fn drive_free(drive: char) -> Option<u64> {
    // `X:\`, NUL-terminated.
    let root = [u16::from(drive as u8), u16::from(b':'), u16::from(b'\\'), 0];
    let mut free = 0u64;
    let null = std::ptr::null_mut();
    // SAFETY: a NUL-terminated root path and a writable u64; the other outputs are optional.
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(root.as_ptr(), &mut free, null, null) };
    (ok != 0).then_some(free)
}

/// The report lines for the startup report: one per page file, `(text, is_warning)`. A PC with
/// no page file gets one warning line: it has no commit beyond its memory.
pub fn report() -> Vec<(String, bool)> {
    let files = page_files();
    if files.is_empty() {
        return if cfg!(windows) {
            vec![("no page file with a drive letter was found: the commit limit is the memory of the PC".to_string(), true)]
        } else {
            Vec::new()
        };
    }
    files.iter().map(report_line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_is_read_from_the_system_name() {
        assert_eq!(drive_of("\\??\\C:\\pagefile.sys"), Some('C'));
        assert_eq!(drive_of("d:\\swap\\pagefile.sys"), Some('D'));
        assert_eq!(drive_of("\\Device\\HarddiskVolume3\\pagefile.sys"), None);
        assert_eq!(drive_of(""), None);
    }

    #[test]
    fn a_roomy_drive_is_reported_without_a_warning() {
        let file = PageFile { drive: 'C', size: 4096 << 20, drive_free: Some(DRIVE_RESERVE) };
        let (line, warn) = report_line(&file);
        assert!(!warn, "{line}");
        assert_eq!(line, "page file C: 4096 MiB, 2048 MiB free on the drive");
    }

    #[test]
    fn a_drive_under_two_gib_free_is_a_warning_that_names_the_drive_and_the_free_bytes() {
        let file = PageFile { drive: 'E', size: 1024 << 20, drive_free: Some(DRIVE_RESERVE - 1) };
        let (line, warn) = report_line(&file);
        assert!(warn);
        assert!(line.starts_with("page file E: 1024 MiB, only 2047 MiB free on the drive"), "{line}");
    }

    #[test]
    fn an_unknown_free_space_is_a_warning() {
        let file = PageFile { drive: 'C', size: 0, drive_free: None };
        assert!(report_line(&file).1);
    }

    /// Asks the system of this PC (its page files and disks): every line is one of the two
    /// shapes. Ignored by default because the answer depends on the machine; run it with
    /// `--ignored` on a Windows PC.
    #[test]
    #[ignore = "asks the page files and disks of the machine it runs on"]
    fn the_report_of_this_pc_has_the_known_shapes() {
        for (line, _) in report() {
            eprintln!("{line}");
            assert!(line.starts_with("page file ") || line.starts_with("no page file "), "{line}");
        }
    }
}
