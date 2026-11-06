//! Translations: English is the source; catalogs map English text to another language. Text
//! without an entry stays English. The language follows the system unless chosen in Settings.

use std::{
    collections::HashMap,
    sync::{OnceLock, RwLock},
};

use gpui::SharedString;

/// Languages offered: code and its own name.
pub const LANGUAGES: [(&str, &str); 4] = [("en", "English"), ("de", "Deutsch"), ("fr", "Français"), ("es", "Español")];

fn catalog_source(code: &str) -> Option<&'static str> {
    Some(match code {
        "de" => include_str!("../assets/i18n/de.json"),
        "fr" => include_str!("../assets/i18n/fr.json"),
        "es" => include_str!("../assets/i18n/es.json"),
        _ => return None,
    })
}

fn current() -> &'static RwLock<HashMap<String, String>> {
    static CURRENT: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
    CURRENT.get_or_init(Default::default)
}

/// The system's language code (`de` from `de_DE.UTF-8`), from LC_ALL / LC_MESSAGES / LANG.
pub fn system_language() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty() && s != "C" && s != "POSIX"))
        .map(|s| s.split(['_', '.', '@']).next().unwrap_or("en").to_lowercase())
        .unwrap_or_else(|| "en".into())
}

/// Switch language: a code from [`LANGUAGES`], or "system".
pub fn set_language(choice: &str) {
    let code = if choice == "system" { system_language() } else { choice.to_owned() };
    let table: HashMap<String, String> =
        catalog_source(&code).and_then(|src| serde_json::from_str(src).ok()).unwrap_or_default();
    if let Ok(mut t) = current().write() {
        *t = table;
    }
}

/// `text` in the current language (or as is).
pub fn tr(text: &str) -> SharedString {
    current()
        .read()
        .ok()
        .and_then(|t| t.get(text).cloned())
        .map(SharedString::from)
        .unwrap_or_else(|| SharedString::from(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every catalog parses, and its entries have the same placeholders as the English text.
    #[test]
    fn catalogs_parse() {
        for (code, _) in LANGUAGES.iter().skip(1) {
            let src = catalog_source(code).unwrap();
            let map: HashMap<String, String> = serde_json::from_str(src).unwrap_or_else(|e| panic!("{code}: {e}"));
            assert!(map.len() > 50, "{code} has only {} entries", map.len());
            for (k, v) in &map {
                assert_eq!(k.matches("{}").count(), v.matches("{}").count(), "{code}: {k}");
                assert!(!v.trim().is_empty(), "{code}: empty for {k}");
            }
        }
    }

    #[test]
    fn falls_back_to_english() {
        set_language("de");
        assert_eq!(tr("Settings"), "Einstellungen");
        assert_eq!(tr("No such text anywhere"), "No such text anywhere");
        set_language("en");
        assert_eq!(tr("Settings"), "Settings");
    }
}
