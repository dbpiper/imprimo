//! Job presets: named sets of Settings (“Business cards 85×55 – SRA3 double-sided”).
//! Built-ins come with Imprimo; the user's own presets are stored as JSON and can be
//! exported to / imported from a .json file (same format as the Python version).

use serde_json::{Map, Value};

use crate::settings::{Settings, SHEET_PRESETS};

pub const FILE_FORMAT: &str = "imprimo-presets";
pub const FILE_VERSION: i64 = 1;
pub const NOT_SAVED: [&str; 2] = ["page_range", "skip"];
pub const SRA3: &str = "SRA3 (320 × 450)";

#[derive(Debug, Clone, PartialEq)]
pub struct Preset {
    pub name: String,
    pub sheet_key: String,
    pub settings: Map<String, Value>,
    pub builtin: String, // i18n key of a built-in preset, "" = user's
}

fn settings_map(s: &Settings) -> Map<String, Value> {
    match serde_json::to_value(s) {
        Ok(Value::Object(mut m)) => {
            for k in NOT_SAVED {
                m.remove(k);
            }
            m
        }
        _ => Map::new(),
    }
}

impl Preset {
    pub fn to_settings(&self) -> Settings {
        let mut base = match serde_json::to_value(Settings::default()) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        for (k, v) in &self.settings {
            if let Some(cur) = base.get(k) {
                // ints stored as floats (or the other way round) by other tools are fine
                let v = match (cur, v) {
                    (Value::Number(c), Value::Number(n)) if c.is_i64() && !n.is_i64() => Value::from(n.as_f64().unwrap_or(0.0) as i64),
                    _ => v.clone(),
                };
                base.insert(k.clone(), v);
            }
        }
        serde_json::from_value(Value::Object(base)).unwrap_or_default()
    }

    pub fn to_value(&self) -> Value {
        serde_json::json!({"name": self.name, "sheet_key": self.sheet_key, "settings": self.settings})
    }
}

pub fn from_settings(name: &str, s: &Settings, sheet_key: &str) -> Preset {
    Preset { name: name.into(), sheet_key: sheet_key.into(), settings: settings_map(s), builtin: String::new() }
}

fn builtin(key: &str, sheet_key: &str, over: Value) -> Preset {
    let mut d = settings_map(&Settings::default());
    if let Some((_, w, h)) = SHEET_PRESETS.iter().find(|p| p.0 == sheet_key) {
        d.insert("sheet_w".into(), Value::from(*w));
        d.insert("sheet_h".into(), Value::from(*h));
    }
    if let Value::Object(o) = over {
        for (k, v) in o {
            d.insert(k, v);
        }
    }
    d.remove("spine"); // depends on the language of the PDF, not on the kind of job
    Preset { name: key.into(), sheet_key: sheet_key.into(), settings: d, builtin: key.into() }
}

/// Defaults every new user gets.
pub fn builtins() -> Vec<Preset> {
    use serde_json::json;
    vec![
        builtin("preset_cards", SRA3, json!({"mode": "repeat", "duplex": true, "bleed": 3.0, "gutter_x": 6.0, "gutter_y": 6.0})),
        builtin("preset_cards2", SRA3, json!({"mode": "repeat", "duplex": true, "bleed": 2.0, "gutter_x": 4.0, "gutter_y": 4.0})),
        builtin("preset_cards_1s", SRA3, json!({"mode": "repeat", "duplex": false, "bleed": 3.0, "gutter_x": 6.0, "gutter_y": 6.0})),
        builtin("preset_cards2_1s", SRA3, json!({"mode": "repeat", "duplex": false, "bleed": 2.0, "gutter_x": 4.0, "gutter_y": 4.0})),
        builtin("preset_invite", SRA3, json!({"mode": "repeat", "duplex": true, "gutter_x": 6.0, "gutter_y": 6.0, "crease": "half", "crease_dir": "v"})),
        builtin("preset_dl", SRA3, json!({"mode": "repeat", "duplex": true, "gutter_x": 6.0, "gutter_y": 6.0, "crease": "c3", "crease_dir": "v"})),
        builtin("preset_booklet", SRA3, json!({"mode": "booklet"})),
        builtin("preset_signatures", SRA3, json!({"mode": "signatures", "binding": "perfect", "milling": 3.0, "collation_marks": true})),
        builtin("preset_tickets", SRA3, json!({"mode": "cutstack", "gutter_x": 6.0, "gutter_y": 6.0})),
        builtin("preset_gang_cards", SRA3, json!({"mode": "gang", "duplex": true, "bleed": 2.0, "gutter_x": 4.0, "gutter_y": 4.0})),
        builtin("preset_poster", "A4 (210 × 297)", json!({"mode": "tile", "margin": 10.0, "tile_overlap": 10.0})),
    ]
}

impl Preset {
    /// The side of the spine this preset sets; None = it keeps the current one (built-in
    /// presets, presets of flat products, presets saved before 0.9.1).
    pub fn spine(&self) -> Option<&str> {
        let get = |k: &str| self.settings.get(k).and_then(|v| v.as_str());
        get("spine").filter(|_| matches!(get("mode"), Some("booklet" | "signatures")))
    }
}

/// True when two settings describe the same job (ignoring page range and detected creases).
pub fn same(a: &Settings, b: &Settings) -> bool {
    let (mut da, mut db) = (settings_map(a), settings_map(b));
    if da.get("crease").and_then(|v| v.as_str()) != Some("custom") {
        da.remove("crease_pos");
        db.remove("crease_pos");
    }
    da == db
}

/// User presets from the stored JSON or a .json file (both formats are the same).
pub fn loads(text: &str) -> Result<Vec<Preset>, String> {
    let data: Value = serde_json::from_str(if text.trim().is_empty() { "[]" } else { text }).map_err(|e| e.to_string())?;
    let list = match data {
        Value::Object(o) => {
            if o.get("format").and_then(|v| v.as_str()) != Some(FILE_FORMAT) {
                return Err("not an Imprimo presets file".into());
            }
            o.get("presets").cloned().unwrap_or(Value::Array(vec![]))
        }
        v => v,
    };
    let mut out = vec![];
    if let Value::Array(items) = list {
        for d in items {
            let (Some(name), Some(Value::Object(st))) = (d.get("name").and_then(|v| v.as_str()), d.get("settings")) else { continue };
            if name.is_empty() {
                continue;
            }
            let sk = d.get("sheet_key").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or(SRA3);
            out.push(Preset { name: name.into(), sheet_key: sk.into(), settings: st.clone(), builtin: String::new() });
        }
    }
    Ok(out)
}

pub fn dumps(presets: &[Preset]) -> String {
    Value::Array(presets.iter().map(|p| p.to_value()).collect()).to_string()
}

pub fn file_text(presets: &[Preset]) -> String {
    let v = serde_json::json!({"format": FILE_FORMAT, "version": FILE_VERSION,
                               "presets": presets.iter().map(|p| p.to_value()).collect::<Vec<_>>()});
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

pub fn unique_name(name: &str, taken: &[String]) -> String {
    if !taken.iter().any(|t| t == name) {
        return name.into();
    }
    let mut n = 2;
    while taken.iter().any(|t| *t == format!("{name} ({n})")) {
        n += 1;
    }
    format!("{name} ({n})")
}

/// Imported presets added to the user's; identical ones skipped, clashing names get “(2)”.
pub fn merge(own: &[Preset], new: Vec<Preset>) -> (Vec<Preset>, usize) {
    let mut out = own.to_vec();
    let mut added = 0;
    for mut p in new {
        if out.iter().any(|q| q.name == p.name && q.sheet_key == p.sheet_key && q.settings == p.settings) {
            continue;
        }
        let taken: Vec<String> = out.iter().map(|q| q.name.clone()).collect();
        p.name = unique_name(&p.name, &taken);
        out.push(p);
        added += 1;
    }
    (out, added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_list_kept_when_asked() {
        let s = Settings { page_range: "6,7,8,1, 2-5@180".into(), ..Settings::default() };
        let plain = from_settings("a", &s, SRA3);
        assert!(!plain.settings.contains_key("page_range"));
        let mut kept = from_settings("b", &s, SRA3);
        kept.settings.insert("page_range".into(), s.page_range.clone().into());
        let back = loads(&dumps(&[plain, kept])).unwrap();
        assert_eq!(back[0].to_settings().page_range, "");
        assert_eq!(back[1].to_settings().page_range, "6,7,8,1, 2-5@180");
    }

    #[test]
    fn roundtrip() {
        let b = builtins();
        let s = b[1].to_settings();
        assert_eq!(s.bleed, 2.0);
        assert!(s.duplex);
        let txt = file_text(&b[..2]);
        let back = loads(&txt).unwrap();
        assert_eq!(back.len(), 2);
        assert!(same(&back[0].to_settings(), &b[0].to_settings()));
        let (m, n) = merge(&back, b[..2].to_vec());
        assert_eq!((m.len(), n), (2, 0));
    }
}
