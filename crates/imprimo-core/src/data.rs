//! Tables for variable data (names, seats, codes on tickets): CSV files as Excel, Numbers
//! and LibreOffice save them. The first row holds the names of the columns.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use crate::i18n::tf;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    /// A text with columns in braces ("Seat {Seat}") filled in from row `k`; `{000}` is the
    /// number of the piece. An unknown name stays as it is, so the mistake is visible.
    pub fn fill(&self, template: &str, k: usize, number: i64) -> String {
        let mut out = String::new();
        let mut rest = template;
        while let Some(a) = rest.find('{') {
            let Some(len) = rest[a..].find('}') else { break };
            out += &rest[..a];
            let key = &rest[a + 1..a + len];
            if let Some(c) = self.columns.iter().position(|c| c == key.trim()) {
                out += self.rows.get(k).and_then(|r| r.get(c)).map(String::as_str).unwrap_or("");
            } else if !key.is_empty() && key.chars().all(|c| c == '0') {
                out += &format!("{number:0w$}", w = key.len());
            } else {
                out += &rest[a..a + len + 1];
            }
            rest = &rest[a + len + 1..];
        }
        out + rest
    }
}

/// UTF-8 or UTF-16 with a mark, plain UTF-8, otherwise the Central European Windows code
/// page (Excel's "CSV").
fn decode(bytes: &[u8]) -> String {
    if let Some((enc, skip)) = encoding_rs::Encoding::for_bom(bytes) {
        return enc.decode_without_bom_handling(&bytes[skip..]).0.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::WINDOWS_1250.decode(bytes).0.into_owned(),
    }
}

/// Semicolon, comma or tab: the one the header row has most of (outside quotes).
fn separator(text: &str) -> char {
    let mut n = [(';', 0), ('\t', 0), (',', 0)];
    let mut quoted = false;
    for ch in text.chars() {
        match ch {
            '"' => quoted = !quoted,
            '\n' if !quoted => break,
            _ if !quoted => n.iter_mut().filter(|x| x.0 == ch).for_each(|x| x.1 += 1),
            _ => {}
        }
    }
    let best = n.iter().map(|x| x.1).max().unwrap_or(0);
    n.iter().find(|x| x.1 == best).map(|x| x.0).unwrap_or(';')
}

pub fn parse(bytes: &[u8]) -> Table {
    let text = decode(bytes);
    let mut text = text.as_str();
    let mut sep = separator(text);
    // Excel's own hint in the first line
    if let Some(r) = text.strip_prefix("sep=") {
        sep = r.chars().next().unwrap_or(sep);
        text = r.split_once('\n').map(|x| x.1).unwrap_or("");
    }
    let mut lines: Vec<Vec<String>> = vec![];
    let (mut row, mut cell, mut quoted) = (vec![], String::new(), false);
    let mut it = text.chars().peekable();
    while let Some(ch) = it.next() {
        match ch {
            '"' if quoted && it.peek() == Some(&'"') => {
                it.next();
                cell.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if cell.trim().is_empty() => {
                cell.clear();
                quoted = true;
            }
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                lines.push(std::mem::take(&mut row));
            }
            // a line break inside a cell: one line on the piece
            '\r' => {}
            '\n' => cell.push(' '),
            c if c == sep && !quoted => row.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        lines.push(row);
    }
    let mut lines: Vec<Vec<String>> = lines
        .into_iter()
        .map(|r| r.into_iter().map(|c| c.trim().to_string()).collect::<Vec<_>>())
        .filter(|r| r.iter().any(|c| !c.is_empty()))
        .collect();
    if lines.is_empty() {
        return Table::default();
    }
    let head = lines.remove(0);
    let n = lines.iter().map(|r| r.len()).chain([head.len()]).max().unwrap_or(0);
    let mut columns: Vec<String> = vec![];
    for i in 0..n {
        // braces mark the columns in a text
        let c = head.get(i).map(|c| c.replace(['{', '}'], "")).unwrap_or_default();
        let empty_column = c.is_empty() && lines.iter().all(|r| r.get(i).is_none_or(|v| v.is_empty()));
        if empty_column && i + 1 == n && n > 1 {
            break; // a separator at the end of every line
        }
        let c = if c.is_empty() || columns.contains(&c) { tf("data_column", &[("n", &(i + 1))]) } else { c };
        columns.push(c);
    }
    Table { columns, rows: lines }
}

type Loaded = Result<Arc<Table>, String>;

/// The table of a file, read again only when the file has changed.
pub fn load(path: &str) -> Loaded {
    static CACHE: OnceLock<Mutex<HashMap<String, (SystemTime, u64, Loaded)>>> = OnceLock::new();
    let fail = |e: String| tf("data_fail", &[("name", &file_name(path)), ("err", &e)]);
    let meta = std::fs::metadata(path).map_err(|e| fail(e.to_string()))?;
    let key = (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len());
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, l, v)) = cache.get(path) {
        if (*t, *l) == key {
            return v.clone();
        }
    }
    let v = match std::fs::read(path) {
        Err(e) => Err(fail(e.to_string())),
        Ok(b) => {
            let t = parse(&b);
            if t.rows.is_empty() { Err(tf("data_empty", &[("name", &file_name(path))])) } else { Ok(Arc::new(t)) }
        }
    };
    cache.insert(path.to_string(), (key.0, key.1, v.clone()));
    v
}

pub fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string())
}

/// A template with one column or number in it, taken apart: the text before it, the braces
/// themselves and the text after. None for a plain text or one with more columns.
pub fn split<'a>(template: &'a str, columns: &[String]) -> Option<(&'a str, &'a str, &'a str)> {
    let a = template.find('{')?;
    let b = a + template[a..].find('}')? + 1;
    let key = &template[a + 1..b - 1];
    let known = columns.iter().any(|c| c == key.trim()) || (!key.is_empty() && key.chars().all(|c| c == '0'));
    (known && !template[b..].contains('{')).then(|| (&template[..a], &template[a..b], &template[b..]))
}

/// An address for a QR code: the common part and the end of this piece. A phone opens it only
/// with a scheme in front, so a missing one is added; spaces and accents are escaped.
pub fn link(base: &str, end: &str) -> String {
    let all = format!("{}{end}", base.trim());
    if all.is_empty() {
        return all;
    }
    let mut out = String::from(if all.contains("://") || all.starts_with("mailto:") || all.starts_with("tel:") { "" } else { "https://" });
    for ch in all.chars() {
        if ch.is_ascii_graphic() && !"\"<>\\^`{|}".contains(ch) {
            out.push(ch);
        } else {
            let mut b = [0; 4];
            ch.encode_utf8(&mut b).bytes().for_each(|v| out += &format!("%{v:02X}"));
        }
    }
    out
}

/// The most bytes a QR code with medium error correction holds.
pub const QR_MAX: usize = 2331;

/// A QR code as rows of modules (true = dark), medium error correction. None when the text
/// is empty or too long.
pub fn qr(text: &str) -> Option<Vec<Vec<bool>>> {
    if text.is_empty() {
        return None;
    }
    let q = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    Some((0..q.size()).map(|y| (0..q.size()).map(|x| q.get_module(x, y)).collect()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excel_files() {
        // Excel on a Slovak Windows: semicolons and code page 1250
        let (b, _, _) = encoding_rs::WINDOWS_1250.encode("Meno;Miesto\r\nEva Ďurišová;B 01\r\nĽubomír Žák;B 02\r\n;\r\n");
        let t = parse(&b);
        assert_eq!(t.columns, ["Meno", "Miesto"]);
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.fill("{Meno}, miesto {Miesto} ({000})", 1, 7), "Ľubomír Žák, miesto B 02 (007)");
        // quotes, commas, a mark at the start and a line break inside a cell
        let t = parse("\u{feff}Name,Note\n\"Doe, Jane\",\"says \"\"hi\"\"\nagain\"\n".as_bytes());
        assert_eq!(t.rows, [["Doe, Jane", "says \"hi\" again"]]);
        // UTF-16 with tabs ("Unicode text")
        let b: Vec<u8> = [0xFF, 0xFE].into_iter().chain("A\tB\nč\tď\n".encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
        assert_eq!(parse(&b).rows, [["č", "ď"]]);
        // an unknown column stays visible
        assert_eq!(t.fill("{Nmae}", 0, 1), "{Nmae}");
    }

    #[test]
    fn templates() {
        let c = ["Seat".to_string()];
        assert_eq!(split("Seat {Seat}!", &c), Some(("Seat ", "{Seat}", "!")));
        assert_eq!(split("{000}", &[]), Some(("", "{000}", "")));
        assert_eq!(split("{Seat} {Seat}", &c), None);
        assert_eq!(split("{Row}", &c), None);
        assert_eq!(split("Text", &c), None);
    }

    #[test]
    fn links() {
        assert_eq!(link("https://skola.sk/ples/", "VST-0412"), "https://skola.sk/ples/VST-0412");
        assert_eq!(link("skola.sk/", "Eva Ďurišová"), "https://skola.sk/Eva%20%C4%8Euri%C5%A1ov%C3%A1");
        // the column holds the whole address; nothing at all stays nothing
        assert_eq!(link("", "http://a.sk/?x=1&y=2"), "http://a.sk/?x=1&y=2");
        assert_eq!(link(" ", ""), "");
        // the same without a table: the number of the piece
        let s = crate::settings::Settings { num_start: 5, ..Default::default() };
        let f = crate::settings::NumberField { kind: "link".into(), base: "a.sk/".into(), text: "{000}".into(), ..Default::default() };
        assert_eq!(s.piece_text(&f, 2), "https://a.sk/007");
    }

    #[test]
    fn qr_code() {
        let q = qr("VST-0412").unwrap();
        assert_eq!(q.len(), 21);
        assert!(q[0][..7].iter().all(|v| *v) && !q[1][1]);
        assert!(qr("").is_none() && qr(&"x".repeat(QR_MAX)).is_some() && qr(&"x".repeat(QR_MAX + 1)).is_none());
    }
}
