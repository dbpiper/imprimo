//! Job settings (mm unless noted). Field names match the Python `Settings`, so presets
//! (.json) and `--set field=value` work the same.

use serde::{Deserialize, Serialize};

pub const MODES: [&str; 7] = ["repeat", "sequential", "cutstack", "booklet", "signatures", "tile", "gang"];

/// Sheets in portrait orientation (width × height in mm)
pub const SHEET_PRESETS: [(&str, f64, f64); 8] = [
    ("SRA3 (320 × 450)", 320.0, 450.0),
    ("A3+ (330 × 487)", 330.0, 487.0),
    ("A3 (297 × 420)", 297.0, 420.0),
    ("SRA4 (225 × 320)", 225.0, 320.0),
    ("A4 (210 × 297)", 210.0, 297.0),
    ("B3 (353 × 500)", 353.0, 500.0),
    ("SRA2 (450 × 640)", 450.0, 640.0),
    ("B2 (500 × 707)", 500.0, 707.0),
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub mode: String,
    pub fit_sheet: bool,
    pub sheet_w: f64,
    pub sheet_h: f64,
    pub orientation: String, // auto | portrait | landscape
    pub margin: f64,
    pub cols: i64, // 0 = automatic
    pub rows: i64,
    pub gutter_x: f64,
    pub gutter_y: f64,
    pub rotation: String, // auto | 0 | 90
    pub bleed: f64,
    pub bleed_fill: String, // off | mirror | stretch
    pub assume_bleed: f64,
    pub duplex: bool,
    pub duplex_flip: String,      // long | short
    pub back_orientation: String, // book | calendar
    pub back_dx: f64,  // back correction: move the back side right (mm)
    pub back_dy: f64,  // … up (mm)
    pub back_rot: f64, // … turn it counter-clockwise (degrees)
    pub crop_marks: bool,
    pub mark_offset: f64,
    pub mark_length: f64,
    pub mark_weight: f64, // pt
    pub reg_marks: bool,
    pub color_bar: bool, // CMYK control strip above the imposition
    pub numbering: bool,    // numbered tickets (cut & stack, repeat)
    pub num_count: i64,     // how many pieces
    pub num_start: i64,     // first number
    pub num_format: String, // "Nº {00000}": zeros = digits with leading zeros
    pub num_x: f64,         // mm from the left edge of the piece
    pub num_y: f64,         // mm from the top edge of the piece
    pub num_size: f64,      // pt
    pub num_rot: i64,       // 0 | 90
    pub num_color: String,  // black | spot (separation "Numbering")
    pub num2: bool,         // a second number (stub)
    pub num2_x: f64,
    pub num2_y: f64,
    /// The numbers on a piece, each with its own look (replaces num_x … num2_y when set)
    pub num_fields: Vec<NumberField>,
    /// Where the texts on the pieces come from: "count" (1, 2, 3 …) or "table" (a CSV file,
    /// one piece for every row)
    pub num_source: String,
    pub num_table: String, // path of the CSV file
    pub slug: bool,
    pub creep: f64,
    /// How the inner sheets make room for the creep: "shift" moves the page to the spine,
    /// "scale" narrows it with the spine edge fixed (pictures across a spread stay whole)
    pub spine: String, // left | right: booklets and signatures read right to left (Hebrew, Arabic)
    pub creep_mode: String,
    pub blanks: String, // end | before_back
    pub page_range: String,
    /// Places on the sheet left empty: "3x8:1,5" = the 1st and 5th place of a layout 3 across
    /// × 8 down, row by row (in another layout nothing is left out); "1,5" = in any layout.
    pub skip: String,
    pub split_spreads: bool,
    /// Pages joined into one product before imposing (a folder made of panels): 0 = off,
    /// 2 – 4 panels, side by side ("h") or under each other ("v"), in this order
    /// ("1 6 5 / 2 3 4" = front, then back as one looks at it; empty = as they come)
    pub join: i64,
    pub join_dir: String,
    pub join_order: String,
    pub export_print: bool,
    pub export_layers: bool,
    pub export_combined: bool,
    pub pdf_standard: String, // keep | none | x1a2001 | x1a2003 | x32002 | x32003 | x4
    pub icc_profile: String,  // keep | bundled | path to .icc
    pub crease: String,       // off | half | z3 | c3 | custom | pdf | joins
    pub crease_dir: String,   // v | h
    pub crease_pos: String,
    pub crease_marks: bool,
    pub tile_scale: f64,
    pub tile_overlap: f64,
    pub sig_pages: i64,
    pub binding: String, // perfect | sewn
    pub milling: f64,
    pub collation_marks: bool,
    pub export_dummy: bool,
    pub text_to_curves: bool, // export: text → outlines (fonts that can't be converted stay text)
    pub rgb_to_cmyk: bool, // export: RGB → CMYK of the output profile
}

/// One number on the piece: position (mm from the top-left corner), size, turn, color.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NumberField {
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub rot: f64,      // degrees counter-clockwise (−180 … 180; older files: 0 | 90)
    pub color: String, // black | white | cmyk | spot
    pub cmyk: [f64; 4], // 0–100 for "cmyk"
    pub halign: i64,   // the point is the number's 0 start | 1 middle | 2 end
    pub valign: i64,   // … 0 top | 1 middle | 2 bottom
    /// The frame around the number: its size (mm, 0 = around the text), the text's distance
    /// from it (mm), fill and outline (none | white | black | cmyk | spot), outline width (pt)
    /// and rounded corners (mm). Without fill and outline it is invisible and only places the
    /// number, as before.
    pub box_w: f64,
    pub box_h: f64,
    pub pad: f64,
    pub fill: String,
    pub fill_cmyk: [f64; 4],
    pub stroke: String,
    pub stroke_cmyk: [f64; 4],
    pub stroke_w: f64,
    pub radius: f64,
    /// text | qr (a square as tall as the text would be) | link (a QR code with an address)
    pub kind: String,
    /// The text, with columns of the table in braces ("Seat {Seat}") and `{000}` for the
    /// number of the piece; an empty text of kind "text" is the plain number.
    pub text: String,
    pub base: String, // link: the address `text` is added to
}

impl NumberField {
    pub fn is_qr(&self) -> bool {
        self.kind == "qr" || self.kind == "link"
    }

    /// The plain number of the piece in the common format.
    pub fn is_number(&self) -> bool {
        !self.is_qr() && self.text.is_empty()
    }

    /// The width of a text of this number (pt); a QR code is a square.
    pub fn width(&self, text: &str) -> f64 {
        let size = self.size.max(4.0);
        if self.is_qr() { size * 0.72 } else { crate::fonts::text_width(text, size) }
    }

    /// Text → card: the number's text space (baseline at y = 0, `width` long, cap height
    /// `cap`) placed so the alignment point sits at (x, y) of a piece `piece_h` tall.
    pub fn text_matrix(&self, width: f64, piece_h: f64) -> [f64; 6] {
        let size = self.size.max(4.0);
        let cap = size * 0.72;
        let (ax, ay) = (self.x * 72.0 / 25.4, piece_h - self.y * 72.0 / 25.4);
        let (u, v) = (width * self.halign.clamp(0, 2) as f64 / 2.0, cap * (1.0 - self.valign.clamp(0, 2) as f64 / 2.0));
        // turned counter-clockwise around the alignment point (90° reads bottom to top)
        let (c, s) = self.cos_sin();
        [c, s, -s, c, ax - (c * u - s * v), ay - (s * u + c * v)]
    }

    /// Cosine and sine of the turn, exact for multiples of 90°.
    pub fn cos_sin(&self) -> (f64, f64) {
        let r = self.rot.rem_euclid(360.0);
        match r {
            0.0 => (1.0, 0.0),
            90.0 => (0.0, 1.0),
            180.0 => (-1.0, 0.0),
            270.0 => (0.0, -1.0),
            _ => (r.to_radians().cos(), r.to_radians().sin()),
        }
    }

    /// The frame in the number's text space (pt; baseline y = 0, text `width` long): around
    /// the text with `pad`, or the fixed size placed so that the text keeps its point – a
    /// number aligned to the start keeps `pad` from the frame's start, one in the middle stays
    /// in the middle, and so on.
    pub fn frame_rect(&self, width: f64) -> [f64; 4] {
        let size = self.size.max(4.0);
        let cap = size * 0.72;
        if self.is_qr() {
            return [0.0, 0.0, width, cap]; // always the code itself
        }
        let pad = self.pad.max(0.0) * 72.0 / 25.4;
        let (mut u0, mut v0, mut u1, mut v1) = (-pad, -pad, width + pad, cap + pad);
        if self.box_w > 0.0 {
            let bw = self.box_w * 72.0 / 25.4;
            match self.halign.clamp(0, 2) {
                0 => u1 = u0 + bw,
                2 => u0 = u1 - bw,
                _ => (u0, u1) = (width / 2.0 - bw / 2.0, width / 2.0 + bw / 2.0),
            }
        }
        if self.box_h > 0.0 {
            let bh = self.box_h * 72.0 / 25.4;
            match self.valign.clamp(0, 2) {
                0 => v0 = v1 - bh,
                2 => v1 = v0 + bh,
                _ => (v0, v1) = (cap / 2.0 - bh / 2.0, cap / 2.0 + bh / 2.0),
            }
        }
        [u0, v0, u1, v1]
    }

    /// A QR code resized by the handle `h` (0 | 0.5 | 1 across and up) dragged to (u, v) of its
    /// text space (pt): it stays a square, in steps of 0.5 mm, and the opposite corner or the
    /// middle of the opposite side stays where it is.
    pub fn resized_qr(&self, h: (f64, f64), u: f64, v: f64) -> NumberField {
        let a = self.size.max(4.0) * 0.72;
        let along = |h: f64, p: f64| if h == 0.0 { a - p } else if h == 1.0 { p } else { 0.0 };
        let side = along(h.0, u).max(along(h.1, v));
        let side = ((side * 25.4 / 72.0 * 2.0).round() / 2.0).clamp(3.0, 200.0) * 72.0 / 25.4;
        let mut f = self.clone();
        f.size = side / 0.72;
        // its lower left corner in the old text space, then the same place with the new size
        let (cu, cv) = ((1.0 - h.0) * (a - side), (1.0 - h.1) * (a - side));
        let (m, n) = (self.text_matrix(a, 0.0), f.text_matrix(side, 0.0));
        let r = |v: f64| (v * 100.0).round() / 100.0;
        f.x = r(self.x + (m[0] * cu + m[2] * cv + m[4] - n[4]) * 25.4 / 72.0);
        f.y = r(self.y - (m[1] * cu + m[3] * cv + m[5] - n[5]) * 25.4 / 72.0);
        f
    }

    /// A frame that prints (fill or outline).
    pub fn has_frame(&self) -> bool {
        !self.is_qr() && (self.fill != "none" || self.stroke != "none")
    }

    pub fn uses_spot(&self) -> bool {
        self.color == "spot" || self.fill == "spot" || self.stroke == "spot"
    }
}

impl Default for NumberField {
    fn default() -> Self {
        NumberField {
            x: 5.0,
            y: 5.0,
            size: 10.0,
            rot: 0.0,
            color: "black".into(),
            cmyk: [0.0, 100.0, 100.0, 10.0],
            halign: 0,
            valign: 0,
            box_w: 0.0,
            box_h: 0.0,
            pad: 1.0,
            fill: "none".into(),
            fill_cmyk: [0.0, 0.0, 0.0, 10.0],
            stroke: "none".into(),
            stroke_cmyk: [0.0, 100.0, 100.0, 10.0],
            stroke_w: 0.5,
            radius: 0.0,
            kind: "text".into(),
            text: String::new(),
            base: String::new(),
        }
    }
}

impl Settings {
    /// The table with the texts for the pieces, when there is one and it can be read.
    pub fn table(&self) -> Option<std::sync::Arc<crate::data::Table>> {
        if self.num_source != "table" || self.num_table.is_empty() {
            return None;
        }
        crate::data::load(&self.num_table).ok()
    }

    /// How many numbered pieces there are: the rows of the table, or the number typed.
    pub fn piece_count(&self) -> usize {
        if self.num_source == "table" {
            return self.table().map(|t| t.rows.len()).unwrap_or(1).max(1);
        }
        self.num_count.max(1) as usize
    }

    /// What field `f` says on piece `k` (from 0).
    pub fn piece_text(&self, f: &NumberField, k: usize) -> String {
        let no = self.num_start + k as i64;
        if f.text.is_empty() && f.kind != "link" {
            return crate::render::format_number(&self.num_format, no);
        }
        let text = self.table().unwrap_or_default().fill(&f.text, k, no);
        let text = text.trim();
        if f.kind == "link" { crate::data::link(&f.base, text) } else { text.to_string() }
    }

    /// The numbers to print: the list, or the older single settings (main number + stub).
    pub fn number_fields(&self) -> Vec<NumberField> {
        if !self.num_fields.is_empty() {
            return self.num_fields.clone();
        }
        let one = |x: f64, y: f64| NumberField { x, y, size: self.num_size, rot: self.num_rot as f64, color: self.num_color.clone(), ..Default::default() };
        let mut v = vec![one(self.num_x, self.num_y)];
        if self.num2 {
            v.push(one(self.num2_x, self.num2_y));
        }
        v
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mode: "repeat".into(),
            fit_sheet: false,
            sheet_w: 320.0,
            sheet_h: 450.0,
            orientation: "auto".into(),
            margin: 10.0,
            cols: 0,
            rows: 0,
            gutter_x: 0.0,
            gutter_y: 0.0,
            rotation: "auto".into(),
            bleed: 3.0,
            bleed_fill: "off".into(),
            assume_bleed: 0.0,
            duplex: false,
            duplex_flip: "long".into(),
            back_orientation: "book".into(),
            back_dx: 0.0,
            back_dy: 0.0,
            back_rot: 0.0,
            crop_marks: true,
            mark_offset: 3.0,
            mark_length: 5.0,
            mark_weight: 0.25,
            reg_marks: false,
            color_bar: false,
            numbering: false,
            num_count: 100,
            num_start: 1,
            num_format: "Nº {00000}".into(),
            num_x: 5.0,
            num_y: 5.0,
            num_size: 10.0,
            num_rot: 0,
            num_color: "black".into(),
            num2: false,
            num2_x: 5.0,
            num2_y: 20.0,
            num_fields: vec![],
            num_source: "count".into(),
            num_table: String::new(),
            slug: true,
            creep: 0.0,
            spine: "left".into(),
            creep_mode: "shift".into(),
            blanks: "end".into(),
            page_range: String::new(),
            skip: String::new(),
            split_spreads: true,
            join: 0,
            join_dir: "h".into(),
            join_order: String::new(),
            export_print: true,
            export_layers: true,
            export_combined: false,
            pdf_standard: "keep".into(),
            icc_profile: "keep".into(),
            crease: "off".into(),
            crease_dir: "v".into(),
            crease_pos: String::new(),
            crease_marks: true,
            tile_scale: 100.0,
            tile_overlap: 10.0,
            sig_pages: 0,
            binding: "perfect".into(),
            milling: 3.0,
            collation_marks: true,
            export_dummy: false,
            text_to_curves: false,
            rgb_to_cmyk: false,
        }
    }
}

impl Settings {
    /// The product has its spine on the right (only booklets and signatures have one).
    pub fn spine_right(&self) -> bool {
        self.spine == "right" && matches!(self.mode.as_str(), "booklet" | "signatures")
    }

    /// Set one field from text (`--set field=value`), typed like the field.
    pub fn set_field(&mut self, field: &str, value: &str) -> Result<(), String> {
        let mut v = serde_json::to_value(&*self).map_err(|e| e.to_string())?;
        let obj = v.as_object_mut().unwrap();
        let cur = obj.get(field).ok_or_else(|| format!("unknown field: {field}"))?;
        let new = match cur {
            serde_json::Value::Bool(_) => match value.to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" | "ano" => serde_json::Value::Bool(true),
                "0" | "false" | "no" | "off" | "nie" => serde_json::Value::Bool(false),
                _ => return Err(format!("{field}: expected true/false, got {value}")),
            },
            serde_json::Value::Number(n) if n.is_i64() || n.is_u64() => {
                let i: i64 = value.parse().map_err(|_| format!("{field}: expected an integer, got {value}"))?;
                serde_json::Value::from(i)
            }
            serde_json::Value::Number(_) => {
                let f: f64 = value
                    .replace(',', ".")
                    .parse()
                    .map_err(|_| format!("{field}: expected a number, got {value}"))?;
                serde_json::Value::from(f)
            }
            // lists (num_fields) as JSON
            serde_json::Value::Array(_) => serde_json::from_str(value).map_err(|e| format!("{field}: expected a JSON list ({e})"))?,
            _ => serde_json::Value::String(value.to_string()),
        };
        obj.insert(field.to_string(), new);
        *self = serde_json::from_value(v).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn field_names() -> Vec<String> {
        match serde_json::to_value(Settings::default()) {
            Ok(serde_json::Value::Object(m)) => m.keys().cloned().collect(),
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_resize() {
        let mm = |v: f64| v * 72.0 / 25.4;
        let f = NumberField { x: 10.0, y: 10.0, size: mm(20.0) / 0.72, kind: "qr".into(), box_w: 40.0, box_h: 5.0, ..Default::default() };
        // an old frame size doesn't matter: the frame is the code
        assert_eq!(f.frame_rect(f.width("")), [0.0, 0.0, f.width(""), f.width("")]);
        // lower right corner (its text space: y up) out by 5 mm: the upper left one stays
        let g = f.resized_qr((1.0, 0.0), mm(25.0), mm(-2.0));
        assert!((g.width("") - mm(25.0)).abs() < 0.01);
        assert_eq!((g.x, g.y), (10.0, 10.0));
        // upper left corner in by 10 mm: the lower right one stays at 30, 30
        let g = f.resized_qr((0.0, 1.0), mm(10.0), mm(10.0));
        assert_eq!((g.x, g.y), (20.0, 20.0));
        // the right side: the middle of the left side stays; turned by 90° too
        let g = f.resized_qr((1.0, 0.5), mm(30.0), 0.0);
        assert_eq!((g.x, g.y), (10.0, 5.0));
        let t = NumberField { rot: 90.0, ..f.clone() };
        let g = t.resized_qr((1.0, 0.0), mm(25.0), mm(-5.0));
        assert_eq!((g.x, g.y), (10.0, 10.0));
        // never smaller than 3 mm
        assert!((f.resized_qr((1.0, 0.0), -5.0, mm(30.0)).width("") - mm(3.0)).abs() < 0.01);
    }


    #[test]
    fn text_matrix_any_angle() {
        let mut f = NumberField { x: 10.0, y: 20.0, size: 10.0, halign: 1, valign: 1, ..Default::default() };
        let (ax, ay) = (10.0 * 72.0 / 25.4, 200.0 - 20.0 * 72.0 / 25.4);
        let (u, v) = (25.0, 10.0 * 0.72 / 2.0);
        let near = |a: [f64; 6], b: [f64; 6]| a.iter().zip(b).all(|(p, q)| (p - q).abs() < 1e-9);
        assert!(near(f.text_matrix(50.0, 200.0), [1.0, 0.0, 0.0, 1.0, ax - u, ay - v]));
        f.rot = 90.0; // as before: reads bottom to top
        assert!(near(f.text_matrix(50.0, 200.0), [0.0, 1.0, -1.0, 0.0, ax + v, ay - u]));
        // any angle keeps the alignment point where it is
        for r in [30.0, -45.0, 137.5, 180.0] {
            f.rot = r;
            let m = f.text_matrix(50.0, 200.0);
            let (px, py) = (m[0] * u + m[2] * v + m[4], m[1] * u + m[3] * v + m[5]);
            assert!((px - ax).abs() < 1e-9 && (py - ay).abs() < 1e-9);
        }
        // older files store the turn as a whole number
        let g: NumberField = serde_json::from_str(r#"{"rot": 90}"#).unwrap();
        assert_eq!(g.rot, 90.0);
    }

    #[test]
    fn frame_around_text_and_fixed() {
        let mut f = NumberField { size: 10.0, pad: 1.0, ..Default::default() };
        let pad = 72.0 / 25.4;
        let r = f.frame_rect(50.0);
        assert!((r[0] + pad).abs() < 1e-9 && (r[2] - 50.0 - pad).abs() < 1e-9);
        assert!((r[1] + pad).abs() < 1e-9 && (r[3] - 7.2 - pad).abs() < 1e-9);
        // a fixed frame keeps the side the number is aligned to
        f.box_w = 40.0;
        f.box_h = 10.0;
        let r = f.frame_rect(50.0);
        assert!((r[0] + pad).abs() < 1e-9 && ((r[2] - r[0]) - 40.0 * 72.0 / 25.4).abs() < 1e-9);
        assert!((r[3] - 7.2 - pad).abs() < 1e-9 && ((r[3] - r[1]) - 10.0 * 72.0 / 25.4).abs() < 1e-9);
        // centered: the frame's middle is the text's middle
        f.halign = 1;
        f.valign = 1;
        let r = f.frame_rect(50.0);
        assert!(((r[0] + r[2]) / 2.0 - 25.0).abs() < 1e-9 && ((r[1] + r[3]) / 2.0 - 3.6).abs() < 1e-9);
        assert!(!f.has_frame());
        f.stroke = "spot".into();
        assert!(f.has_frame() && f.uses_spot());
    }

    #[test]
    fn old_number_fields_load_without_a_frame() {
        let f: NumberField = serde_json::from_str(r#"{"x": 3, "y": 4, "size": 12, "color": "white"}"#).unwrap();
        assert_eq!((f.fill.as_str(), f.stroke.as_str(), f.box_w, f.box_h), ("none", "none", 0.0, 0.0));
        assert!(!f.has_frame());
    }
}
