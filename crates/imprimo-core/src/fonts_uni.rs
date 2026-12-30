//! The full DejaVu Sans Condensed for texts the small cp1252 font can't show (č, ľ, ť …):
//! only the glyphs in use are embedded, as a Type 0 font with a ToUnicode map.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use subsetter::GlyphRemapper;
use ttf_parser::Face;

use crate::pdf::name;

const FONT_DATA: &[u8] = include_bytes!("../assets/DejaVuSansCondensed.ttf");
const FONT_NAME: &str = "IMPRMU+DejaVuSansCondensed";

fn face() -> &'static Face<'static> {
    static F: OnceLock<Face<'static>> = OnceLock::new();
    F.get_or_init(|| Face::parse(FONT_DATA, 0).expect("DejaVuSansCondensed.ttf"))
}

fn glyph(ch: char) -> Option<u16> {
    face().glyph_index(ch).map(|g| g.0)
}

/// Can the font show every character?
pub fn covers(text: &str) -> bool {
    text.chars().all(|c| glyph(c).is_some())
}

/// Width of a text at `size` pt.
pub fn text_width(text: &str, size: f64) -> f64 {
    let f = face();
    let w: f64 = text
        .chars()
        .filter_map(|c| f.glyph_index(c).or_else(|| f.glyph_index('?')))
        .map(|g| f.glyph_hor_advance(g).unwrap_or(0) as f64)
        .sum();
    w * size / f.units_per_em() as f64
}

/// Collects the characters of a document and embeds them at the end.
pub struct UniFont {
    pub id: ObjectId,
    map: GlyphRemapper,
    used: BTreeMap<u16, (u16, char)>, // glyph in the PDF → (glyph in the font, character)
}

impl UniFont {
    /// Reserves the font's object, so pages can refer to it before `finish`.
    pub fn new(doc: &mut Document) -> UniFont {
        UniFont { id: doc.new_object_id(), map: GlyphRemapper::new(), used: BTreeMap::new() }
    }

    /// Text → the hexadecimal string of a `Tj` operator, without the brackets.
    pub fn encode(&mut self, text: &str) -> String {
        let mut out = String::new();
        for ch in text.chars() {
            let (g, ch) = match glyph(ch) {
                Some(g) => (g, ch),
                None => (glyph('?').unwrap_or(0), '?'),
            };
            let new = self.map.remap(g);
            self.used.entry(new).or_insert((g, ch));
            out += &format!("{new:04X}");
        }
        out
    }

    pub fn finish(self, doc: &mut Document) -> Result<(), String> {
        let f = face();
        let em = f.units_per_em() as f64;
        let k = |v: f64| Object::Integer((v * 1000.0 / em).round() as i64);
        let data = subsetter::subset(FONT_DATA, 0, &self.map).map_err(|e| e.to_string())?;
        let mut d = Dictionary::new();
        d.set("Length1", Object::Integer(data.len() as i64));
        let mut file = Stream::new(d, data);
        let _ = file.compress();
        let file = doc.add_object(file);
        let b = f.global_bounding_box();
        let mut desc = Dictionary::new();
        desc.set("Type", name("FontDescriptor"));
        desc.set("FontName", name(FONT_NAME));
        desc.set("Flags", Object::Integer(4));
        desc.set("FontBBox", Object::Array(vec![k(b.x_min as f64), k(b.y_min as f64), k(b.x_max as f64), k(b.y_max as f64)]));
        desc.set("ItalicAngle", Object::Integer(0));
        desc.set("Ascent", k(f.ascender() as f64));
        desc.set("Descent", k(f.descender() as f64));
        desc.set("CapHeight", k(f.capital_height().unwrap_or(1493) as f64));
        desc.set("StemV", Object::Integer(80));
        desc.set("FontFile2", Object::Reference(file));
        let desc = doc.add_object(desc);
        let mut info = Dictionary::new();
        info.set("Registry", Object::string_literal("Adobe"));
        info.set("Ordering", Object::string_literal("Identity"));
        info.set("Supplement", Object::Integer(0));
        let mut widths = vec![];
        let mut cmap = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        );
        let all: Vec<(u16, u16, char)> = self.used.iter().map(|(n, (g, c))| (*n, *g, *c)).collect();
        for part in all.chunks(100) {
            cmap += &format!("{} beginbfchar\n", part.len());
            for (new, _, ch) in part {
                let mut buf = [0u16; 2];
                let u: String = ch.encode_utf16(&mut buf).iter().map(|v| format!("{v:04X}")).collect();
                cmap += &format!("<{new:04X}> <{u}>\n");
            }
            cmap += "endbfchar\n";
        }
        cmap += "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n";
        for (new, g, _) in &all {
            widths.push(Object::Integer(*new as i64));
            widths.push(Object::Array(vec![k(f.glyph_hor_advance(ttf_parser::GlyphId(*g)).unwrap_or(0) as f64)]));
        }
        let mut cid = Dictionary::new();
        cid.set("Type", name("Font"));
        cid.set("Subtype", name("CIDFontType2"));
        cid.set("BaseFont", name(FONT_NAME));
        cid.set("CIDSystemInfo", Object::Dictionary(info));
        cid.set("FontDescriptor", Object::Reference(desc));
        cid.set("CIDToGIDMap", name("Identity"));
        cid.set("DW", Object::Integer(600));
        cid.set("W", Object::Array(widths));
        let cid = doc.add_object(cid);
        let mut tu = Stream::new(Dictionary::new(), cmap.into_bytes());
        let _ = tu.compress();
        let tu = doc.add_object(tu);
        let mut font = Dictionary::new();
        font.set("Type", name("Font"));
        font.set("Subtype", name("Type0"));
        font.set("BaseFont", name(FONT_NAME));
        font.set("Encoding", name("Identity-H"));
        font.set("DescendantFonts", Object::Array(vec![Object::Reference(cid)]));
        font.set("ToUnicode", Object::Reference(tu));
        doc.objects.insert(self.id, Object::Dictionary(font));
        Ok(())
    }
}
