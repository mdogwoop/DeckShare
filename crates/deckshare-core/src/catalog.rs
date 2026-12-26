//! Local game title catalog for observed GameShare titles.
//! Used purely for display labels; no online lookup or network request is made.
use serde::Serialize;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct GameEntry {
    pub app_id: &'static str,
    pub title_en: &'static str,
    pub title_zh: &'static str,
    pub platform: &'static str,
}

pub const CATALOG: &[GameEntry] = &[
    GameEntry {
        app_id: "0400CA40208C8000",
        title_en: "Split Fiction",
        title_zh: "双影奇境",
        platform: "Nintendo Switch 2",
    },
    GameEntry {
        app_id: "0400D5302788C000",
        title_en: "It Takes Two",
        title_zh: "双人成行",
        platform: "Nintendo Switch 2",
    },
];

pub fn lookup(app_id: &str) -> Option<&'static GameEntry> {
    CATALOG
        .iter()
        .find(|entry| entry.app_id.eq_ignore_ascii_case(app_id))
}

pub fn display_title(app_id: &str) -> String {
    match lookup(app_id) {
        Some(entry) => format!("{} ({})", entry.title_en, entry.title_zh),
        None => format!("Unknown ({app_id})"),
    }
}

pub fn validate_app_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_lookup_is_case_insensitive() {
        let entry = lookup("0400d5302788c000").unwrap();
        assert_eq!(entry.title_en, "It Takes Two");
        assert!(lookup("0000000000000000").is_none());
        assert!(validate_app_id("0400CA40208C8000"));
        assert!(!validate_app_id("0400CA40"));
    }
}
