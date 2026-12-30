//! Search on the start screen: a problem in the user's words → the place in the panel.

use imprimo_core::i18n::t;

use crate::FixItem;

/// (text key, section title key, tab, section number, mode or -1); `<key>_k` holds more
/// words to find it by.
const FIXES: [(&str, &str, i32, i32, i32); 16] = [
    ("fix_bleed", "bleed_group", 1, 9, -1),
    ("fix_back", "duplex_group", 0, 8, -1),
    ("fix_cmyk", "export_group", 2, 13, -1),
    ("fix_font", "export_group", 2, 13, -1),
    ("fix_gang", "gang_group", 0, 2, 6),
    ("fix_marks", "marks_group", 1, 10, -1),
    ("fix_rtl", "booklet_group", 0, 3, 3),
    ("fix_creep", "booklet_group", 0, 3, 3),
    ("fix_cover", "sig_group", 0, 4, 4),
    ("fix_number", "num_group", 1, 14, 2),
    ("fix_crease", "crease_group", 1, 11, -1),
    ("fix_layers", "layers_group", 1, 12, -1),
    ("fix_run", "run_group", 0, 16, -1),
    ("fix_ink", "sep_section", 2, 15, -1),
    ("fix_cut", "cut_group", 2, 17, -1),
    ("fix_table", "num_group", 1, 14, 2),
];
/// Rows shown before anything is typed, and at most.
const SHOWN: usize = 4;

/// Lower case without Slovak accents, so "spadavka" finds "Spadávka".
fn plain(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'ä' => 'a',
            'č' => 'c',
            'ď' => 'd',
            'é' | 'ě' => 'e',
            'í' => 'i',
            'ĺ' | 'ľ' => 'l',
            'ň' => 'n',
            'ó' | 'ô' => 'o',
            'ŕ' | 'ř' => 'r',
            'š' => 's',
            'ť' => 't',
            'ú' | 'ů' => 'u',
            'ý' => 'y',
            'ž' => 'z',
            c => c,
        })
        .collect()
}

pub fn search(query: &str) -> Vec<FixItem> {
    let q = plain(query);
    let words: Vec<&str> = q.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    FIXES
        .iter()
        .map(|&(key, group, tab, section, mode)| {
            let path = format!("{} → {}", t(["tab_impose", "tab_finish", "tab_output"][tab as usize]), t(group));
            (plain(&format!("{} {} {path}", t(key), t(&format!("{key}_k")))), FixItem { title: t(key).into(), path: path.into(), tab, section, mode })
        })
        .filter(|(hay, _)| words.iter().all(|w| hay.contains(w)))
        .map(|(_, f)| f)
        .take(SHOWN)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_by_words_without_accents() {
        imprimo_core::i18n::set_language("sk");
        assert_eq!(search("").len(), SHOWN);
        assert_eq!(search("rub nesedi")[0].section, 8);
        assert_eq!(search("SPADAVKA")[0].section, 9);
        assert_eq!(search("cmyk")[0].section, 13);
        assert_eq!(search("hebrejčina")[0].mode, 3);
        assert!(search("xyzxyz").is_empty());
        for (key, group, ..) in FIXES {
            for k in [key.to_string(), format!("{key}_k"), group.to_string()] {
                assert_ne!(t(&k), k, "missing text");
            }
        }
    }
}
