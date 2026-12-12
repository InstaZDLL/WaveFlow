//! Studio loads the same interface strings as Tauri.

use std::sync::OnceLock;

use serde_json::Value;

pub(crate) struct Language {
    pub code: &'static str,
    pub name: &'static str,
    strings: &'static str,
    parsed: OnceLock<Value>,
}

macro_rules! language {
    ($code:literal, $name:literal) => {
        Language {
            code: $code,
            name: $name,
            strings: include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../src/i18n/locales/",
                $code,
                ".json"
            )),
            parsed: OnceLock::new(),
        }
    };
}

pub(crate) static LANGUAGES: [Language; 17] = [
    language!("en", "English"),
    language!("fr", "Français"),
    language!("de", "Deutsch"),
    language!("es", "Español"),
    language!("it", "Italiano"),
    language!("nl", "Nederlands"),
    language!("pt", "Português"),
    language!("pt-BR", "Português (Brasil)"),
    language!("tr", "Türkçe"),
    language!("id", "Bahasa Indonesia"),
    language!("ru", "Русский"),
    language!("ja", "日本語"),
    language!("ko", "한국어"),
    language!("zh-CN", "简体中文"),
    language!("zh-TW", "繁體中文"),
    language!("hi", "हिन्दी"),
    language!("ar", "العربية"),
];

impl Language {
    pub fn from_code(code: Option<&str>) -> &'static Self {
        code.and_then(|code| LANGUAGES.iter().find(|lang| lang.code == code))
            .unwrap_or(&LANGUAGES[0])
    }

    pub fn is_rtl(&self) -> bool {
        self.code == "ar"
    }

    pub fn text(&'static self, key: &str, fallback: &'static str) -> &'static str {
        self.lookup(key)
            .or_else(|| LANGUAGES[0].lookup(key))
            .unwrap_or(fallback)
    }

    fn lookup(&self, key: &str) -> Option<&str> {
        let root = self.parsed.get_or_init(|| {
            serde_json::from_str(self.strings).expect("WaveFlow locale is valid JSON")
        });
        key.split('.').try_fold(root, Value::get)?.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_strings_load_from_every_tauri_locale() {
        for language in &LANGUAGES {
            for key in [
                "sidebar.nav.home",
                "sidebar.myMusic.title",
                "topbar.profile.changeProfile",
                "topbar.search.placeholder",
                "settings.language.title",
            ] {
                assert!(language.lookup(key).is_some(), "{}: {key}", language.code);
            }
        }
        assert_eq!(
            Language::from_code(Some("fr")).text("sidebar.nav.home", "Home"),
            "Accueil"
        );
        assert_ne!(
            Language::from_code(Some("ar")).text("sidebar.nav.home", "Home"),
            "Home"
        );
        assert!(Language::from_code(Some("ar")).is_rtl());
        assert!(!Language::from_code(Some("pt-BR")).is_rtl());
        assert_eq!(Language::from_code(None).code, "en");
        assert_eq!(Language::from_code(Some("unknown")).code, "en");
    }
}
