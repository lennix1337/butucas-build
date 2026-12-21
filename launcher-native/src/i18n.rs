//! Bilingual language detection and selection (Portuguese / English),
//! matching `scripts/panel.ps1` and `scripts/setup.ps1`.

use std::{env, sync::OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Pt,
    En,
}

impl Lang {
    #[inline]
    pub const fn t<'a>(self, pt: &'a str, en: &'a str) -> &'a str {
        match self {
            Self::Pt => pt,
            Self::En => en,
        }
    }

    #[inline]
    pub const fn help_file(self) -> &'static str {
        match self {
            Self::Pt => "AJUDA.md",
            Self::En => "HELP.md",
        }
    }
}

static ACTIVE: OnceLock<Lang> = OnceLock::new();

/// Active language for this process, resolved once at startup.
pub fn current() -> Lang {
    *ACTIVE.get_or_init(detect)
}

/// Resolves the launcher language using `VICTORY_PANEL_LANG` first, then
/// Windows UI language and user regional locale.
pub fn detect() -> Lang {
    let env_override = env::var("VICTORY_PANEL_LANG").ok();
    let (ui_lang, user_locale) = os_locales();
    resolve_lang(
        env_override.as_deref(),
        ui_lang.as_deref(),
        user_locale.as_deref(),
    )
}

/// Pure language resolution matching `scripts/panel.ps1` and `scripts/setup.ps1`:
/// - When `VICTORY_PANEL_LANG` is non-empty, `"pt"` (case-insensitive) selects
///   Portuguese and any other non-empty value (such as `"en"`) selects English.
/// - Otherwise, Portuguese is selected if either the UI language or user
///   regional locale is Portuguese (`"pt"`, `"pt-..."`, `"pt_..."`), and
///   English otherwise.
pub fn resolve_lang(
    env_override: Option<&str>,
    ui_lang: Option<&str>,
    user_locale: Option<&str>,
) -> Lang {
    if let Some(val) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return if val.eq_ignore_ascii_case("pt") {
            Lang::Pt
        } else {
            Lang::En
        };
    }
    if ui_lang.is_some_and(is_portuguese_tag) || user_locale.is_some_and(is_portuguese_tag) {
        Lang::Pt
    } else {
        Lang::En
    }
}

fn is_portuguese_tag(tag: &str) -> bool {
    let trimmed = tag.trim();
    trimmed.eq_ignore_ascii_case("pt")
        || trimmed
            .get(..3)
            .is_some_and(|p| p.eq_ignore_ascii_case("pt-") || p.eq_ignore_ascii_case("pt_"))
}

#[cfg(windows)]
fn os_locales() -> (Option<String>, Option<String>) {
    use windows_sys::Win32::Globalization::{GetUserDefaultLocaleName, GetUserDefaultUILanguage};
    // Primary language ID for Portuguese (LANG_PORTUGUESE = 0x16) and Win32 LOCALE_NAME_MAX_LENGTH (85).
    const PRIMARY_LANG_PORTUGUESE: u16 = 0x16;
    const LOCALE_NAME_MAX_LENGTH: usize = 85;
    // SAFETY: GetUserDefaultUILanguage takes no pointers and returns a LANGID.
    let ui_lang_id = unsafe { GetUserDefaultUILanguage() };
    let ui_lang = if (ui_lang_id & 0x03ff) == PRIMARY_LANG_PORTUGUESE {
        Some("pt".to_owned())
    } else {
        None
    };

    let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH];
    // SAFETY: buf is writable for LOCALE_NAME_MAX_LENGTH UTF-16 code units.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    let user_locale = if len > 1 {
        Some(String::from_utf16_lossy(&buf[..(len as usize - 1)]))
    } else {
        None
    };
    (ui_lang, user_locale)
}

#[cfg(not(windows))]
fn os_locales() -> (Option<String>, Option<String>) {
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_override_takes_precedence_over_windows_locales() {
        assert_eq!(
            resolve_lang(Some("en"), Some("pt-BR"), Some("pt-BR")),
            Lang::En
        );
        assert_eq!(
            resolve_lang(Some("EN"), Some("pt"), Some("pt-PT")),
            Lang::En
        );
        assert_eq!(
            resolve_lang(Some("pt"), Some("en-US"), Some("en-US")),
            Lang::Pt
        );
        assert_eq!(
            resolve_lang(Some("PT"), Some("en-US"), Some("en-GB")),
            Lang::Pt
        );
        // Any non-empty non-"pt" value selects English, matching panel.ps1.
        assert_eq!(
            resolve_lang(Some("fr"), Some("pt-BR"), Some("pt-BR")),
            Lang::En
        );
    }

    #[test]
    fn empty_or_missing_env_falls_back_to_ui_language_and_regional_locale() {
        assert_eq!(resolve_lang(None, Some("pt"), Some("en-US")), Lang::Pt);
        assert_eq!(resolve_lang(None, Some("pt-BR"), Some("en-US")), Lang::Pt);
        assert_eq!(resolve_lang(None, Some("en-US"), Some("pt-BR")), Lang::Pt);
        assert_eq!(resolve_lang(None, Some("en-US"), Some("pt-PT")), Lang::Pt);
        assert_eq!(resolve_lang(Some(""), Some("en-US"), Some("pt_BR")), Lang::Pt);
        assert_eq!(resolve_lang(Some("   "), Some("en-US"), Some("en-US")), Lang::En);
        assert_eq!(resolve_lang(None, Some("en-US"), Some("en-GB")), Lang::En);
        assert_eq!(resolve_lang(None, None, None), Lang::En);
        // Avoid false positives on unrelated tags starting with "pt" (not a subtag separator).
        assert_eq!(resolve_lang(None, Some("ptx-US"), Some("en-US")), Lang::En);
    }

    #[test]
    fn help_file_matches_active_language() {
        assert_eq!(Lang::Pt.help_file(), "AJUDA.md");
        assert_eq!(Lang::En.help_file(), "HELP.md");
        assert_eq!(Lang::Pt.t("pt-copy", "en-copy"), "pt-copy");
        assert_eq!(Lang::En.t("pt-copy", "en-copy"), "en-copy");
    }
}
