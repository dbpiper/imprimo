//! Translations. All texts live in `assets/strings.json` (generated from the Python
//! `imprimo/i18n.py`; all languages have the same keys). `t("key")` or `tf("key", &[..])`.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

#[derive(serde::Deserialize)]
struct Table {
    languages: HashMap<String, String>,
    strings: HashMap<String, HashMap<String, String>>,
}

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| serde_json::from_str(include_str!("../assets/strings.json")).expect("strings.json"))
}

fn lang_cell() -> &'static RwLock<String> {
    static L: OnceLock<RwLock<String>> = OnceLock::new();
    L.get_or_init(|| RwLock::new("sk".into()))
}

pub fn languages() -> Vec<(String, String)> {
    let mut v: Vec<_> = table().languages.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    v.sort();
    v
}

pub fn set_language(lang: &str) {
    let l = if table().languages.contains_key(lang) { lang } else { "en" };
    *lang_cell().write().unwrap() = l.to_string();
}

pub fn get_language() -> String {
    lang_cell().read().unwrap().clone()
}

fn raw(key: &str) -> String {
    let lang = get_language();
    let s = &table().strings;
    s.get(&lang)
        .and_then(|m| m.get(key))
        .filter(|v| !v.is_empty())
        .or_else(|| s.get("en").and_then(|m| m.get(key)))
        .cloned()
        .unwrap_or_else(|| key.to_string())
}

pub fn t(key: &str) -> String {
    raw(key)
}

/// Text with `{name}` placeholders filled in.
pub fn tf(key: &str, params: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut s = raw(key);
    for (k, v) in params {
        s = s.replace(&format!("{{{k}}}"), &v.to_string());
    }
    s
}

/// Does the chosen language write 99,5 instead of 99.5?
pub fn decimal_comma() -> bool {
    raw("decimal") == ","
}

pub fn has_key(key: &str) -> bool {
    table().strings.get("en").is_some_and(|m| m.contains_key(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_keys() {
        let s = &table().strings;
        let keys = |l: &str| s[l].keys().cloned().collect::<std::collections::BTreeSet<_>>();
        for lang in table().languages.keys() {
            assert_eq!(keys(lang), keys("en"), "{lang}");
        }
    }

    /// A text filled in by `tf` must keep its `{name}` places in every language.
    #[test]
    fn same_placeholders() {
        let s = &table().strings;
        let places = |text: &str| {
            let mut v: Vec<String> = text.split('{').skip(1).filter_map(|p| p.split_once('}')).map(|(n, _)| n.to_string()).collect();
            v.sort();
            v.dedup();
            v
        };
        for (key, sk) in &s["sk"] {
            // the example names the columns of the user's table
            if key != "data_own_hint_table" {
                assert_eq!(places(&s["cs"][key]), places(sk), "{key}");
            }
        }
    }
}
