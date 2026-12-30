//! Embedded font for the slug line and labels (PDF/X needs embedded fonts): a cp1252
//! subset of DejaVu Sans Condensed (built by tools/make_font_subset.py), WinAnsiEncoding.

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use unicode_normalization::UnicodeNormalization;

use crate::pdf::name;

pub const FONT_NAME: &str = "IMPRMO+DejaVuSansCondensed";
const FONT_DATA: &[u8] = include_bytes!("../assets/slug-font.ttf");

#[derive(serde::Deserialize)]
struct Metrics {
    widths: Vec<i64>,
    bbox: [i64; 4],
    ascent: i64,
    descent: i64,
    cap: i64,
    italic: f64,
}

/// cp1252 bytes 0x80..0x9F (0 = undefined)
const CP1252_HIGH: [u32; 32] = [
    0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0, 0x017D, 0, 0, 0x2018, 0x2019, 0x201C,
    0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178,
];

fn cp1252(ch: char) -> Option<u8> {
    let c = ch as u32;
    if c < 0x80 || (0xA0..=0xFF).contains(&c) {
        return Some(c as u8);
    }
    CP1252_HIGH.iter().position(|&u| u == c && u != 0).map(|i| 0x80 + i as u8)
}

/// Text → cp1252 bytes for a PDF literal string (escaped); accents the font can't show
/// are dropped, anything else becomes '?'.
pub fn encode(text: &str) -> Vec<u8> {
    let mut out = vec![];
    for ch in text.chars() {
        let ch = if ch == '×' { 'x' } else { ch };
        let bytes: Vec<u8> = match cp1252(ch) {
            Some(b) => vec![b],
            None => ch
                .to_string()
                .nfkd()
                .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
                .map(|c| cp1252(c).unwrap_or(b'?'))
                .collect(),
        };
        for b in bytes {
            if b == b'(' || b == b')' || b == b'\\' {
                out.push(b'\\');
            }
            out.push(b);
        }
    }
    out
}

/// Encoded text as a String with one char per byte (U+0000..U+00FF), so it can sit inside
/// the content-stream text that is written out as Latin-1.
pub fn encode_str(text: &str) -> String {
    encode(text).into_iter().map(|b| b as char).collect()
}

/// The font dictionary (indirect objects) in `doc`.
pub fn make_font(doc: &mut Document) -> ObjectId {
    let m: Metrics = serde_json::from_str(include_str!("../assets/slug-font.json")).expect("slug-font.json");
    let mut fd = Dictionary::new();
    fd.set("Length1", Object::Integer(FONT_DATA.len() as i64));
    let ff = doc.add_object(Stream::new(fd, FONT_DATA.to_vec()));
    let mut desc = Dictionary::new();
    desc.set("Type", name("FontDescriptor"));
    desc.set("FontName", name(FONT_NAME));
    desc.set("Flags", Object::Integer(32));
    desc.set("FontBBox", Object::Array(m.bbox.iter().map(|v| Object::Integer(*v)).collect()));
    desc.set("ItalicAngle", Object::Real(m.italic as f32));
    desc.set("Ascent", Object::Integer(m.ascent));
    desc.set("Descent", Object::Integer(m.descent));
    desc.set("CapHeight", Object::Integer(m.cap));
    desc.set("StemV", Object::Integer(80));
    desc.set("FontFile2", Object::Reference(ff));
    let desc = doc.add_object(desc);
    let mut f = Dictionary::new();
    f.set("Type", name("Font"));
    f.set("Subtype", name("TrueType"));
    f.set("BaseFont", name(FONT_NAME));
    f.set("FirstChar", Object::Integer(32));
    f.set("LastChar", Object::Integer(255));
    f.set("Widths", Object::Array(m.widths.iter().map(|v| Object::Integer(*v)).collect()));
    f.set("Encoding", name("WinAnsiEncoding"));
    f.set("FontDescriptor", Object::Reference(desc));
    doc.add_object(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slovak() {
        assert_eq!(encode("Hárok (1)"), b"H\xe1rok \\(1\\)".to_vec());
        assert_eq!(encode("šťava"), vec![0x9a, b't', b'a', b'v', b'a']);
        assert_eq!(encode("90×50 – ľ"), b"90x50 \x96 l".to_vec());
    }
}

/// Can the small font show the text as it is (no accents dropped)?
pub fn shows(text: &str) -> bool {
    text.chars().all(|c| cp1252(c).is_some())
}

/// Width of a text on a piece at `size` pt: in the small font, or in the full one when the
/// small one lacks a letter (č, ľ, ť).
pub fn text_width(text: &str, size: f64) -> f64 {
    if !shows(text) {
        return crate::fonts_uni::text_width(text, size);
    }
    slug_width(text, size)
}

/// Width of a text set in the slug font at `size` pt (cp1252, as `encode` writes it).
pub fn slug_width(text: &str, size: f64) -> f64 {
    static W: std::sync::OnceLock<Vec<i64>> = std::sync::OnceLock::new();
    let widths = W.get_or_init(|| {
        serde_json::from_str::<Metrics>(include_str!("../assets/slug-font.json")).map(|m| m.widths).unwrap_or_default()
    });
    let mut w = 0i64;
    let enc = encode(text);
    let mut i = 0;
    while i < enc.len() {
        let mut b = enc[i];
        if b == b'\\' && i + 1 < enc.len() {
            i += 1;
            b = enc[i];
        }
        if b >= 32 {
            w += widths.get((b - 32) as usize).copied().unwrap_or(500);
        }
        i += 1;
    }
    w as f64 * size / 1000.0
}
