use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};

/// Application UI and message language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    #[default]
    #[serde(alias = "en-US", alias = "en_US", alias = "english")]
    En,
    #[serde(
        alias = "zh",
        alias = "zh-CN",
        alias = "zh_CN",
        alias = "zh-Hans",
        alias = "chinese"
    )]
    ZhCn,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::En, Self::ZhCn];

    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
        }
    }

    /// Always displayed in the language's own native script so users can identify it in any locale.
    pub const fn native_label(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::ZhCn => "简体中文",
        }
    }

    pub const fn webview_locale(self) -> &'static str {
        match self {
            Self::En => "en-US",
            Self::ZhCn => "zh-CN",
        }
    }

    const fn as_u8(self) -> u8 {
        match self {
            Self::En => 0,
            Self::ZhCn => 1,
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::ZhCn,
            _ => Self::En,
        }
    }
}

static CURRENT_LANGUAGE: AtomicU8 = AtomicU8::new(Language::En.as_u8());

#[inline]
pub fn current_language() -> Language {
    Language::from_u8(CURRENT_LANGUAGE.load(Ordering::Relaxed))
}

#[inline]
pub fn set_language(lang: Language) {
    CURRENT_LANGUAGE.store(lang.as_u8(), Ordering::Relaxed);
}

#[inline]
pub fn is_zh() -> bool {
    current_language() == Language::ZhCn
}

/// Return the localized static string for the active language (English by default, Chinese when `zh-CN`).
#[inline]
pub fn t(en: &'static str, zh: &'static str) -> &'static str {
    if is_zh() { zh } else { en }
}

/// Return the localized static string for an explicit language.
#[inline]
pub fn t_for(lang: Language, en: &'static str, zh: &'static str) -> &'static str {
    match lang {
        Language::En => en,
        Language::ZhCn => zh,
    }
}

/// Load the persisted `general.language` from `<dir>/settings.json` and apply it globally.
/// Falls back to `Language::En` when missing or unreadable.
pub fn init_from_data_dir(dir: &Path) -> Language {
    let path = dir.join("settings.json");
    let lang = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|val| val.get("general")?.get("language").cloned())
        .and_then(|lang_val| serde_json::from_value::<Language>(lang_val).ok())
        .unwrap_or_default();
    set_language(lang);
    lang
}

/// Temporarily switch the active language for the duration of `f`, restoring the previous value even on panic.
pub fn with_language<R>(lang: Language, f: impl FnOnce() -> R) -> R {
    let prev = current_language();
    set_language(lang);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    set_language(prev);
    match result {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Format a localized string using standard `format!` syntax for both English and Chinese branches.
#[macro_export]
macro_rules! tf {
    ($en:literal, $zh:literal $(, $($args:tt)*)?) => {
        if $crate::i18n::is_zh() {
            format!($zh $(, $($args)*)?)
        } else {
            format!($en $(, $($args)*)?)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_language_is_english_and_roundtrips_serde() {
        assert_eq!(Language::default(), Language::En);
        assert_eq!(serde_json::to_string(&Language::En).unwrap(), "\"en\"");
        assert_eq!(serde_json::to_string(&Language::ZhCn).unwrap(), "\"zh-cn\"");
        assert_eq!(
            serde_json::from_str::<Language>("\"en\"").unwrap(),
            Language::En
        );
        assert_eq!(
            serde_json::from_str::<Language>("\"zh-cn\"").unwrap(),
            Language::ZhCn
        );
        assert_eq!(
            serde_json::from_str::<Language>("\"zh-CN\"").unwrap(),
            Language::ZhCn
        );
    }

    #[test]
    fn with_language_switches_t_and_tf_and_restores() {
        let before = current_language();
        with_language(Language::En, || {
            assert_eq!(t("Settings", "设置"), "Settings");
            let n = 3;
            assert_eq!(crate::tf!("Pending ({n})", "待处理（{n}）"), "Pending (3)");
        });
        with_language(Language::ZhCn, || {
            assert_eq!(t("Settings", "设置"), "设置");
            let n = 3;
            assert_eq!(crate::tf!("Pending ({n})", "待处理（{n}）"), "待处理（3）");
        });
        assert_eq!(current_language(), before);
    }

    #[test]
    fn init_from_data_dir_reads_persisted_language_or_defaults_to_en() {
        let dir = tempfile::tempdir().unwrap();
        let before = current_language();
        assert_eq!(init_from_data_dir(dir.path()), Language::En);
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"general":{"language":"zh-cn"}}"#,
        )
        .unwrap();
        assert_eq!(init_from_data_dir(dir.path()), Language::ZhCn);
        set_language(before);
    }
}
