//! Background GitHub release check and staging bridge for `scripts/self-update.ps1`.
use crate::i18n::Lang;
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const CHECK_UPDATES_W: i32 = 170;

pub const fn check_updates_label(lang: Lang) -> &'static str {
    lang.t("Verificar atualizações", "Check for updates")
}

pub const DEFAULT_RELEASE_API: &str =
    "https://api.github.com/repos/lennix1337/butucas-build/releases/latest";
pub const USER_AGENT: &str = "butucas-build-launcher";
const STAGE_DIR_PREFIX: &str = "butucas-update-";
const STAGED_SCRIPT_NAME: &str = "self-update.ps1";
const SUMMARY_MAX_CHARS: usize = 110;
#[cfg(windows)]
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
#[cfg(windows)]
const HTTP_TIMEOUT_MS: i32 = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrebuiltInfo {
    pub tag: String,
    pub modified_unix: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckResult {
    Available(ReleaseInfo),
    UpToDate { current_tag: String },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

#[derive(serde::Deserialize)]
struct GithubRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    body: String,
}

/// Prebuilt installs carry `target/release/PREBUILT` and no `.git` directory.
pub fn is_prebuilt_install(root: &Path) -> bool {
    root.join("target/release/PREBUILT").is_file() && !root.join(".git").exists()
}

/// Reads the installed release tag and UTC modification timestamp from `target/release/PREBUILT`.
pub fn read_prebuilt(root: &Path) -> Option<PrebuiltInfo> {
    let pre = root.join("target/release/PREBUILT");
    let meta = fs::metadata(&pre).ok()?;
    let modified = meta.modified().ok()?;
    let modified_unix = match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok()?,
        Err(e) => -(i64::try_from(e.duration().as_secs()).ok()?),
    };
    let text = fs::read_to_string(&pre).ok()?;
    let tag = text
        .strip_prefix('\u{feff}')
        .unwrap_or(&text)
        .lines()
        .find_map(|line| line.trim().strip_prefix("tag="))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    Some(PrebuiltInfo { tag, modified_unix })
}

/// Returns the release API endpoint, honoring `VICTORY_RELEASE_API` when set and non-empty.
pub fn release_api_url() -> String {
    std::env::var("VICTORY_RELEASE_API")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_API.to_owned())
}

pub fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let trimmed = url.trim();
    let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("unsupported URL scheme".into());
    };
    let split = rest
        .find(['/', '?'])
        .unwrap_or(rest.len());
    let authority = &rest[..split];
    let tail = &rest[split..];
    if authority.is_empty() {
        return Err("missing host".into());
    }
    let path_and_query = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_owned()
    };
    let default_port = if https { 443 } else { 80 };
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']').ok_or("unclosed IPv6 host")?;
        let host = &after_open[..close];
        let rem = &after_open[close + 1..];
        let port = if let Some(p) = rem.strip_prefix(':') {
            p.parse::<u16>().map_err(|_| "invalid port")?
        } else if rem.is_empty() {
            default_port
        } else {
            return Err("invalid IPv6 authority".into());
        };
        (host, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| "invalid port")?;
        (h, port)
    } else {
        (authority, default_port)
    };
    if host.is_empty() {
        return Err("empty host".into());
    }
    if !https && !is_loopback_host(host) {
        return Err("plain HTTP is only allowed for loopback hosts".into());
    }
    Ok(ParsedUrl {
        https,
        host: host.to_owned(),
        port,
        path_and_query,
    })
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "::1") || host.eq_ignore_ascii_case("localhost")
}

/// Parses an RFC 3339 / ISO 8601 timestamp (e.g. `2026-06-15T18:30:00Z`) to UTC Unix seconds.
pub fn parse_rfc3339_utc(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 20 {
        return None;
    }
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year: i64 = std::str::from_utf8(&b[0..4]).ok()?.parse().ok()?;
    let month: u32 = std::str::from_utf8(&b[5..7]).ok()?.parse().ok()?;
    let day: u32 = std::str::from_utf8(&b[8..10]).ok()?.parse().ok()?;
    let hour: u32 = std::str::from_utf8(&b[11..13]).ok()?.parse().ok()?;
    let minute: u32 = std::str::from_utf8(&b[14..16]).ok()?.parse().ok()?;
    let second: u32 = std::str::from_utf8(&b[17..19]).ok()?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut i = 19;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    let tz = std::str::from_utf8(&b[i..]).ok()?;
    let offset_secs: i64 = if tz.eq_ignore_ascii_case("z") {
        0
    } else if tz.len() == 6 && matches!(tz.as_bytes()[0], b'+' | b'-') && tz.as_bytes()[3] == b':' {
        let sign: i64 = if tz.as_bytes()[0] == b'+' { 1 } else { -1 };
        let oh: i64 = tz[1..3].parse().ok()?;
        let om: i64 = tz[4..6].parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day)?;
    let local_secs = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
    Some(local_secs - offset_secs)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if day > max_day {
        return None;
    }
    // Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

pub fn is_valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && !tag.contains("..")
        && !tag.starts_with('.')
        && !tag.ends_with('.')
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

/// Extracts the first changelog summary line matching `scripts/panel.ps1:L1432,L1516-L1518`.
pub fn extract_summary(body: &str) -> String {
    let prefixes = ["changes:", "what's new:", "novidades:"];
    let matched = body.lines().map(str::trim).find_map(|line| {
        let lower = line.to_ascii_lowercase();
        prefixes.iter().find_map(|prefix| {
            lower
                .starts_with(prefix)
                .then(|| line[prefix.len()..].trim())
        })
    });
    let Some(clean) = matched.filter(|s| !s.is_empty()) else {
        return String::new();
    };
    if clean.chars().count() > SUMMARY_MAX_CHARS {
        let mut head: String = clean.chars().take(SUMMARY_MAX_CHARS - 3).collect();
        while head.ends_with(char::is_whitespace) {
            head.pop();
        }
        head.push_str("...");
        head
    } else {
        clean.to_owned()
    }
}

/// Evaluates a GitHub Releases API JSON payload against the installed `PREBUILT` metadata.
pub fn evaluate_release_json(
    installed: &PrebuiltInfo,
    body: &str,
) -> Result<UpdateCheckResult, String> {
    let rel: GithubRelease =
        serde_json::from_str(body).map_err(|e| format!("invalid release JSON: {e}"))?;
    let tag = rel.tag_name.trim();
    if tag.is_empty() || !is_valid_tag(tag) {
        return Ok(UpdateCheckResult::UpToDate {
            current_tag: installed.tag.clone(),
        });
    }
    let published_unix = parse_rfc3339_utc(&rel.published_at)
        .ok_or_else(|| "invalid published_at timestamp".to_owned())?;
    if tag != installed.tag && published_unix > installed.modified_unix {
        Ok(UpdateCheckResult::Available(ReleaseInfo {
            tag: tag.to_owned(),
            summary: extract_summary(&rel.body),
        }))
    } else {
        Ok(UpdateCheckResult::UpToDate {
            current_tag: installed.tag.clone(),
        })
    }
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Copies `scripts/self-update.ps1` into a newly created unique folder under `temp_dir`
/// so the updater can safely overwrite files in the install root without using a fixed path.
pub fn stage_self_update_script(
    lang: Lang,
    root: &Path,
    temp_dir: &Path,
) -> Result<PathBuf, String> {
    let src = root.join("scripts/self-update.ps1");
    if !src.is_file() {
        return Err(lang
            .t(
                "Script scripts\\self-update.ps1 não encontrado.",
                "Script scripts\\self-update.ps1 not found.",
            )
            .into());
    }
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut dir = None;
    for attempt in 0..64u32 {
        let candidate = temp_dir.join(format!("{STAGE_DIR_PREFIX}{pid}-{nanos}-{attempt}"));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                dir = Some(candidate);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(match lang {
                    Lang::Pt => {
                        format!("Não foi possível criar pasta temporária para atualização: {e}")
                    }
                    Lang::En => {
                        format!("Could not create temporary update folder: {e}")
                    }
                });
            }
        }
    }
    let dir = dir.ok_or_else(|| {
        lang.t(
            "Não foi possível criar pasta temporária única para atualização.",
            "Could not create a unique temporary update folder.",
        )
        .to_owned()
    })?;
    let meta = fs::symlink_metadata(&dir).map_err(|e| match lang {
        Lang::Pt => format!("Não foi possível inspecionar pasta temporária: {e}"),
        Lang::En => format!("Could not inspect temporary folder: {e}"),
    })?;
    if is_reparse_or_symlink(&meta) {
        return Err(lang
            .t(
                "Pasta temporária de atualização é um link/reparse point.",
                "Temporary update folder is a symlink or reparse point.",
            )
            .into());
    }
    let dst = dir.join(STAGED_SCRIPT_NAME);
    let copy_res = (|| -> io::Result<()> {
        let mut reader = fs::File::open(&src)?;
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dst)?;
        io::copy(&mut reader, &mut writer)?;
        Ok(())
    })();
    if let Err(e) = copy_res {
        let _ = fs::remove_dir_all(&dir);
        return Err(match lang {
            Lang::Pt => format!("Não foi possível copiar scripts\\self-update.ps1: {e}"),
            Lang::En => format!("Could not copy scripts\\self-update.ps1: {e}"),
        });
    }
    Ok(dst)
}

/// Builds the `powershell.exe` arguments matching `scripts/panel.ps1:L1468`.
pub fn self_update_args(temp_script: &Path, root: &Path, tag: &str, pid: u32) -> Vec<OsString> {
    vec![
        OsString::from("-NoProfile"),
        OsString::from("-ExecutionPolicy"),
        OsString::from("Bypass"),
        OsString::from("-File"),
        temp_script.as_os_str().to_owned(),
        OsString::from("-Root"),
        root.as_os_str().to_owned(),
        OsString::from("-Tag"),
        OsString::from(tag),
        OsString::from("-WaitPid"),
        OsString::from(pid.to_string()),
    ]
}

#[cfg(windows)]
pub fn check_for_update(root: &Path) -> UpdateCheckResult {
    let Some(installed) = read_prebuilt(root) else {
        return UpdateCheckResult::Failed("PREBUILT metadata unavailable".into());
    };
    let url = release_api_url();
    match fetch_url_winhttp(&url).and_then(|body| evaluate_release_json(&installed, &body)) {
        Ok(result) => result,
        Err(e) => UpdateCheckResult::Failed(e),
    }
}

#[cfg(windows)]
fn fetch_url_winhttp(url: &str) -> Result<String, String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Networking::WinHttp::*;

    struct Handle(*mut core::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle was returned by WinHttpOpen/Connect/OpenRequest.
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    let parsed = parse_url(url)?;
    let agent = wide(USER_AGENT);
    let host = wide(&parsed.host);
    let verb = wide("GET");
    let path = wide(&parsed.path_and_query);
    let headers = wide("Accept: application/vnd.github+json\r\n");

    // SAFETY: all WinHTTP handles are owned by RAII `Handle` guards and closed in
    // reverse creation order; UTF-16 buffers outlive each synchronous WinHTTP call.
    unsafe {
        let mut raw_session = WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        );
        if raw_session.is_null() {
            raw_session = WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                null(),
                null(),
                0,
            );
        }
        if raw_session.is_null() {
            return Err(format!("WinHttpOpen failed: {}", std::io::Error::last_os_error()));
        }
        let session = Handle(raw_session);

        WinHttpSetTimeouts(
            session.0,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
        );

        let raw_connect = WinHttpConnect(session.0, host.as_ptr(), parsed.port, 0);
        if raw_connect.is_null() {
            return Err(format!(
                "WinHttpConnect failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let connect = Handle(raw_connect);

        let flags = if parsed.https { WINHTTP_FLAG_SECURE } else { 0 };
        let raw_req = WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            null(),
            flags,
        );
        if raw_req.is_null() {
            return Err(format!(
                "WinHttpOpenRequest failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let request = Handle(raw_req);

        let sent = WinHttpSendRequest(
            request.0,
            headers.as_ptr(),
            (headers.len() - 1) as u32,
            null(),
            0,
            0,
            0,
        );
        if sent == 0 {
            return Err(format!(
                "WinHttpSendRequest failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        if WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            return Err(format!(
                "WinHttpReceiveResponse failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        let mut status: u32 = 0;
        let mut status_len = size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut status_len,
            null_mut(),
        ) == 0
        {
            return Err(format!(
                "WinHttpQueryHeaders failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }

        let mut out = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(request.0, &mut avail) == 0 {
                return Err(format!(
                    "WinHttpQueryDataAvailable failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if avail == 0 {
                break;
            }
            let remaining = MAX_RESPONSE_BYTES.saturating_sub(out.len());
            if remaining == 0 {
                return Err("response exceeded size limit".into());
            }
            let to_read = (avail as usize).min(remaining).min(16 * 1024);
            let old_len = out.len();
            out.resize(old_len + to_read, 0);
            let mut read: u32 = 0;
            if WinHttpReadData(
                request.0,
                out[old_len..].as_mut_ptr().cast(),
                to_read as u32,
                &mut read,
            ) == 0
            {
                return Err(format!(
                    "WinHttpReadData failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            out.truncate(old_len + read as usize);
            if read == 0 {
                break;
            }
        }
        String::from_utf8(out).map_err(|e| format!("non-UTF-8 response: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prebuilt_detection_requires_prebuilt_file_and_no_git_dir() {
        let dir = std::env::temp_dir().join(format!("victory-prebuilt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("target/release")).unwrap();

        assert!(!is_prebuilt_install(&dir));

        let pre = dir.join("target/release/PREBUILT");
        fs::write(&pre, "\u{feff}tag=v2026.05.01\r\ncommit=abcdef123456\r\n").unwrap();
        assert!(is_prebuilt_install(&dir));

        let info = read_prebuilt(&dir).unwrap();
        assert_eq!(info.tag, "v2026.05.01");
        assert!(info.modified_unix > 0);

        fs::create_dir_all(dir.join(".git")).unwrap();
        assert!(!is_prebuilt_install(&dir));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn url_parser_handles_https_http_ports_queries_and_ipv6() {
        let gh = parse_url(DEFAULT_RELEASE_API).unwrap();
        assert!(gh.https);
        assert_eq!(gh.host, "api.github.com");
        assert_eq!(gh.port, 443);
        assert_eq!(gh.path_and_query, "/repos/lennix1337/butucas-build/releases/latest");

        let local = parse_url("http://127.0.0.1:18080/releases/latest?foo=1").unwrap();
        assert!(!local.https);
        assert_eq!(local.host, "127.0.0.1");
        assert_eq!(local.port, 18080);
        assert_eq!(local.path_and_query, "/releases/latest?foo=1");

        let root_only = parse_url("http://localhost:9000").unwrap();
        assert_eq!(root_only.path_and_query, "/");

        let ipv6 = parse_url("http://[::1]:8080/api").unwrap();
        assert_eq!(ipv6.host, "::1");
        assert_eq!(ipv6.port, 8080);
        assert_eq!(ipv6.path_and_query, "/api");

        assert!(parse_url("https://example.com/releases/latest").is_ok());
        assert!(parse_url("http://example.com/releases/latest").is_err());
        assert!(parse_url("file:///etc/passwd").is_err());
        assert!(parse_url("https://").is_err());
    }

    #[test]
    fn is_valid_tag_rejects_traversal_and_leading_or_trailing_dots() {
        assert!(is_valid_tag("v2026.06.01"));
        assert!(is_valid_tag("v1.0.0-rc.1+build.2"));
        assert!(!is_valid_tag(""));
        assert!(!is_valid_tag(".."));
        assert!(!is_valid_tag("v1..2"));
        assert!(!is_valid_tag(".hidden"));
        assert!(!is_valid_tag("v1.0."));
        assert!(!is_valid_tag("v1/2"));
        assert!(!is_valid_tag("v1.0; calc.exe"));
    }

    #[test]
    fn rfc3339_utc_parser_handles_z_fractional_and_offsets() {
        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_utc("2026-06-15T18:30:00Z"), Some(1_781_548_200));
        assert_eq!(
            parse_rfc3339_utc("2026-06-15T18:30:00.987Z"),
            Some(1_781_548_200)
        );
        assert_eq!(
            parse_rfc3339_utc("2026-06-15T15:30:00-03:00"),
            Some(1_781_548_200)
        );
        assert_eq!(
            parse_rfc3339_utc("2026-06-15T20:30:00+02:00"),
            Some(1_781_548_200)
        );
        // Leap day valid in 2024, invalid in 2025.
        assert!(parse_rfc3339_utc("2024-02-29T00:00:00Z").is_some());
        assert!(parse_rfc3339_utc("2025-02-29T00:00:00Z").is_none());
        assert!(parse_rfc3339_utc("not-a-timestamp").is_none());
    }

    #[test]
    fn summary_extraction_matches_panel_ps1_rules() {
        assert_eq!(
            extract_summary("Novidades: Melhora de estabilidade e FPS.\n\nButuca's Build..."),
            "Melhora de estabilidade e FPS."
        );
        assert_eq!(
            extract_summary("intro\nWhat's new: Native self-update support\nmore"),
            "Native self-update support"
        );
        assert_eq!(
            extract_summary("CHANGES: Faster shader load"),
            "Faster shader load"
        );
        assert_eq!(extract_summary("Butuca's Build: boilerplate body"), "");

        let long_note = format!("Novidades: {}", "a".repeat(140));
        let truncated = extract_summary(&long_note);
        assert!(truncated.ends_with("..."));
        assert!(truncated.chars().count() <= SUMMARY_MAX_CHARS);
    }

    #[test]
    fn evaluate_release_json_matches_freshness_rule() {
        let installed = PrebuiltInfo {
            tag: "v2026.05.01".into(),
            modified_unix: parse_rfc3339_utc("2026-05-01T12:00:00Z").unwrap(),
        };

        // Newer tag + newer timestamp -> Available.
        let newer = r#"{
            "tag_name": "v2026.06.01",
            "published_at": "2026-06-01T12:00:00Z",
            "body": "Novidades: Atualiza launcher nativo.\r\n\r\nResto do texto."
        }"#;
        assert_eq!(
            evaluate_release_json(&installed, newer).unwrap(),
            UpdateCheckResult::Available(ReleaseInfo {
                tag: "v2026.06.01".into(),
                summary: "Atualiza launcher nativo.".into(),
            })
        );

        // Same tag even with newer timestamp -> UpToDate.
        let same_tag = r#"{
            "tag_name": "v2026.05.01",
            "published_at": "2026-06-01T12:00:00Z",
            "body": "Novidades: Mesma tag."
        }"#;
        assert_eq!(
            evaluate_release_json(&installed, same_tag).unwrap(),
            UpdateCheckResult::UpToDate {
                current_tag: "v2026.05.01".into(),
            }
        );

        // Different tag but older or equal timestamp -> UpToDate.
        let older_ts = r#"{
            "tag_name": "v2026.04.20",
            "published_at": "2026-05-01T12:00:00Z",
            "body": "Novidades: Mais antiga."
        }"#;
        assert_eq!(
            evaluate_release_json(&installed, older_ts).unwrap(),
            UpdateCheckResult::UpToDate {
                current_tag: "v2026.05.01".into(),
            }
        );

        // Unsafe tag characters rejected.
        let unsafe_tag = r#"{
            "tag_name": "v1.0; calc.exe",
            "published_at": "2026-06-01T12:00:00Z",
            "body": ""
        }"#;
        assert_eq!(
            evaluate_release_json(&installed, unsafe_tag).unwrap(),
            UpdateCheckResult::UpToDate {
                current_tag: "v2026.05.01".into(),
            }
        );

        assert!(evaluate_release_json(&installed, "{bad json").is_err());
    }

    #[test]
    fn stage_script_and_build_args_match_panel_ps1() {
        let dir = std::env::temp_dir().join(format!("victory-stage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("install");
        let temp = dir.join("temp");
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::create_dir_all(&temp).unwrap();

        let err_pt = stage_self_update_script(Lang::Pt, &root, &temp).unwrap_err();
        assert_eq!(err_pt, "Script scripts\\self-update.ps1 não encontrado.");
        let err_en = stage_self_update_script(Lang::En, &root, &temp).unwrap_err();
        assert_eq!(err_en, "Script scripts\\self-update.ps1 not found.");

        fs::write(root.join("scripts/self-update.ps1"), "# updater\n").unwrap();

        let missing_temp = dir.join("missing-parent").join("temp");
        let dir_err_pt = stage_self_update_script(Lang::Pt, &root, &missing_temp).unwrap_err();
        assert!(
            dir_err_pt.starts_with("Não foi possível criar pasta temporária para atualização:"),
            "{dir_err_pt}"
        );
        let dir_err_en = stage_self_update_script(Lang::En, &root, &missing_temp).unwrap_err();
        assert!(
            dir_err_en.starts_with("Could not create temporary update folder:"),
            "{dir_err_en}"
        );

        let staged = stage_self_update_script(Lang::Pt, &root, &temp).unwrap();
        let staged_dir = staged.parent().unwrap();
        assert_eq!(staged_dir.parent(), Some(temp.as_path()));
        assert!(
            staged_dir
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(STAGE_DIR_PREFIX)
        );
        assert_eq!(staged.file_name().unwrap(), STAGED_SCRIPT_NAME);
        assert_eq!(fs::read_to_string(&staged).unwrap(), "# updater\n");

        let staged_second = stage_self_update_script(Lang::En, &root, &temp).unwrap();
        assert_ne!(staged_second, staged);
        assert_ne!(staged_second.parent(), staged.parent());

        let args = self_update_args(&staged, &root, "v2026.06.01", 4321);
        let strings: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            strings,
            vec![
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &staged.to_string_lossy(),
                "-Root",
                &root.to_string_lossy(),
                "-Tag",
                "v2026.06.01",
                "-WaitPid",
                "4321",
            ]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_updates_button_labels_fit_within_logical_width() {
        let pt = check_updates_label(Lang::Pt);
        let en = check_updates_label(Lang::En);
        assert_eq!(pt, "Verificar atualizações");
        assert_eq!(en, "Check for updates");
        // Segoe UI 14px (~7px average glyph width) inside CHECK_UPDATES_W (170px) minus 12px padding.
        let max_px = CHECK_UPDATES_W - 12;
        for label in [pt, en] {
            let est_px = label.chars().count() as i32 * 7;
            assert!(
                est_px <= max_px,
                "label {label:?} estimated {est_px}px exceeds {max_px}px"
            );
        }
    }
}
