//! Writing the imposed sheets: source pages as vector Form XObjects (content unchanged),
//! crop / fold / crease / registration marks, labels, the slug line, fold dummy, layers (OCG).

use std::collections::HashMap;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::analyze::{fmt_g, PageInfo};
use crate::crease::{crease_spec, fmt1};
use crate::fonts::{encode_str, make_font};
use crate::fonts_uni::UniFont;
use crate::geom::*;
use crate::i18n::{decimal_comma, t, tf};
use crate::pdf::{name, page_ids, page_to_form, real, rect_obj, text_obj, Copier};
use crate::plan::{bleed_patches, gang_letter, numbered, reg_targets, tile_name, Plan, Side};
use crate::settings::Settings;
use crate::APP_NAME;

/// Which page of a source is drawn for a base page index.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PageMap {
    Same,  // page n ↔ n
    Upto,  // page n ↔ n while n < count
    First, // page 1 for all
}

/// One PDF drawn onto the sheets.
pub struct Source<'a> {
    pub doc: &'a Document,
    pub infos: &'a [PageInfo],
    pub page_map: PageMap,
    pub ocg: Option<String>,
    pub overprint: bool,
    pub alpha: Option<f64>,
    pub key: String,
}

impl<'a> Source<'a> {
    pub fn print(doc: &'a Document, infos: &'a [PageInfo]) -> Self {
        Source { doc, infos, page_map: PageMap::Same, ocg: None, overprint: false, alpha: None, key: "P".into() }
    }
    pub fn page_for(&self, i: usize) -> Option<usize> {
        match self.page_map {
            PageMap::Same => Some(i),
            PageMap::Upto => (i < self.infos.len()).then_some(i),
            PageMap::First => (!self.infos.is_empty()).then_some(0),
        }
    }
}

pub const LAYER_KINDS: [(&str, &str, &str); 6] = [
    // kind, file suffix, default position
    ("varnish", "varnish", "above"),
    ("white", "white", "below"),
    ("diecut", "diecut", "above"),
    ("foil", "foil", "above"),
    ("crease", "crease", "above"),
    ("custom", "layer", "above"),
];

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Layer {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub spot: String,
    pub position: String,
    pub overprint: bool,
    pub pages: String, // same | first
    pub visible: bool,
}

impl Layer {
    pub fn new(path: &str, kind: &str) -> Layer {
        let pos = LAYER_KINDS.iter().find(|k| k.0 == kind).map(|k| k.2).unwrap_or("above");
        Layer {
            path: path.into(),
            name: String::new(),
            kind: kind.into(),
            spot: String::new(),
            position: pos.into(),
            overprint: true,
            pages: "same".into(),
            visible: true,
        }
    }

    pub fn suffix(&self) -> String {
        if self.kind != "custom" {
            return LAYER_KINDS.iter().find(|k| k.0 == self.kind).map(|k| k.1).unwrap_or("layer").to_string();
        }
        use unicode_normalization::UnicodeNormalization;
        let base = if self.name.is_empty() { "layer" } else { &self.name };
        let s: String = base.nfkd().filter(|c| !unicode_normalization::char::is_combining_mark(*c)).collect();
        let mut out = String::new();
        let mut dash = false;
        for c in s.chars() {
            if c.is_ascii_alphanumeric() {
                out.push(c.to_ascii_lowercase());
                dash = false;
            } else if !dash {
                out.push('-');
                dash = true;
            }
        }
        let out = out.trim_matches('-').to_string();
        if out.is_empty() { "layer".into() } else { out }
    }

    pub fn display_name(&self) -> String {
        if self.name.is_empty() { t(&format!("layer_{}", self.kind)) } else { self.name.clone() }
    }

    pub fn source<'a>(&self, doc: &'a Document, infos: &'a [PageInfo], key: &str, ocg: Option<String>, alpha: Option<f64>) -> Source<'a> {
        let page_map = if self.pages == "first" { PageMap::First } else { PageMap::Upto };
        Source { doc, infos, page_map, ocg, overprint: self.overprint, alpha, key: key.into() }
    }
}

fn circle(cx: f64, cy: f64, r: f64) -> String {
    let k = 0.5523 * r;
    format!(
        "{} {} m {} {} {} {} {} {} c {} {} {} {} {} {} c {} {} {} {} {} {} c {} {} {} {} {} {} c S",
        n(cx + r), n(cy),
        n(cx + r), n(cy + k), n(cx + k), n(cy + r), n(cx), n(cy + r),
        n(cx - k), n(cy + r), n(cx - r), n(cy + k), n(cx - r), n(cy),
        n(cx - r), n(cy - k), n(cx - k), n(cy - r), n(cx), n(cy - r),
        n(cx + k), n(cy - r), n(cx + r), n(cy - k), n(cx + r), n(cy)
    )
}

fn marks(side: &Side, s: &Settings, sw: f64, sh: f64, bleed: f64) -> Vec<String> {
    let mut ops = vec![];
    let [bx0, by0, bx1, by1] = side.block;
    let off = mm(s.mark_offset).max(bleed);
    let l = mm(s.mark_length);
    let vseg = |ops: &mut Vec<String>, x: f64, ya: f64, yb: f64| {
        let (ya, yb) = (ya.max(0.0), yb.min(sh));
        if yb - ya > 0.5 {
            ops.push(format!("{} {} m {} {} l S", n(x), n(ya), n(x), n(yb)));
        }
    };
    let hseg = |ops: &mut Vec<String>, y: f64, xa: f64, xb: f64| {
        let (xa, xb) = (xa.max(0.0), xb.min(sw));
        if xb - xa > 0.5 {
            ops.push(format!("{} {} m {} {} l S", n(xa), n(y), n(xb), n(y)));
        }
    };
    let both_x = |ops: &mut Vec<String>, xs: &[f64]| {
        for &x in xs {
            vseg(ops, x, by0 - off - l, by0 - off);
            vseg(ops, x, by1 + off, by1 + off + l);
        }
    };
    let both_y = |ops: &mut Vec<String>, ys: &[f64]| {
        for &y in ys {
            hseg(ops, y, bx0 - off - l, bx0 - off);
            hseg(ops, y, bx1 + off, bx1 + off + l);
        }
    };
    if s.crop_marks {
        both_x(&mut ops, &side.cuts_x);
        both_y(&mut ops, &side.cuts_y);
        if !side.folds_x.is_empty() || !side.folds_y.is_empty() {
            ops.push("[2 2] 0 d".into());
            both_x(&mut ops, &side.folds_x);
            both_y(&mut ops, &side.folds_y);
            ops.push("[] 0 d".into());
        }
    }
    if s.crease_marks && !side.crease_segs.is_empty() {
        ops.push("[4 1.5 0.8 1.5] 0 d".into());
        both_x(&mut ops, &side.creases_x());
        both_y(&mut ops, &side.creases_y());
        ops.push("[] 0 d".into());
    }
    if s.reg_marks {
        for (tx, ty, r, arm) in reg_targets(side, s, sw, sh, bleed).0 {
            ops.push(circle(tx, ty, r));
            ops.push(format!("{} {} m {} {} l S", n(tx - arm), n(ty), n(tx + arm), n(ty)));
            ops.push(format!("{} {} m {} {} l S", n(tx), n(ty - arm), n(tx), n(ty + arm)));
        }
    }
    ops
}

/// The back correction (printer misregistration): the whole back side turned about the
/// sheet center, then moved. None when there is nothing to correct.
pub fn back_correction(s: &Settings, sw: f64, sh: f64) -> Option<Matrix> {
    if s.back_dx == 0.0 && s.back_dy == 0.0 && s.back_rot == 0.0 {
        return None;
    }
    let a = s.back_rot.to_radians();
    let (c, sn) = (a.cos(), a.sin());
    let (cx, cy) = (sw / 2.0, sh / 2.0);
    // rotate about (cx, cy), then translate
    let tx = cx - c * cx + sn * cy + mm(s.back_dx);
    let ty = cy - sn * cx - c * cy + mm(s.back_dy);
    Some([c, sn, -sn, c, tx, ty])
}

/// The number of the piece at `ordinal` (0-based) in the format: "{000}" is replaced by
/// the number with as many digits (leading zeros), "{0}" by the plain number; without
/// braces the number follows the text.
pub fn format_number(fmt: &str, value: i64) -> String {
    if let (Some(a), Some(b)) = (fmt.find('{'), fmt.find('}')) {
        if a < b {
            let inner = &fmt[a + 1..b];
            let width = inner.chars().filter(|c| *c == '0').count().max(1);
            return format!("{}{:0width$}{}", &fmt[..a], value, &fmt[b + 1..], width = width);
        }
    }
    format!("{fmt}{value}")
}

/// Numbers on the pieces of one side (front only): every number field at its place
/// (mm from the top-left corner of the piece), turned with the piece, in its own color.
fn number_ops(side: &Side, s: &Settings, spot: bool, uni: &mut Option<UniFont>) -> Vec<String> {
    let fields = s.number_fields();
    // a color of a number or its frame: fill (k, scn) or outline (K, SCN)
    let paint = |c: &str, cmyk: &[f64; 4], stroke: bool| -> String {
        let (k, cs, scn) = if stroke { ("K", "CS", "SCN") } else { ("k", "cs", "scn") };
        match c {
            "white" => format!("0 0 0 0 {k}"),
            "cmyk" => format!("{} {} {} {} {k}", n(cmyk[0] / 100.0), n(cmyk[1] / 100.0), n(cmyk[2] / 100.0), n(cmyk[3] / 100.0)),
            "spot" if spot => format!("/CSNum {cs} 1 {scn}"),
            _ => format!("0 0 0 1 {k}"),
        }
    };
    let mut out = vec![];
    for it in &side.items {
        let (Some(k), Some(_)) = (it.no, it.page) else { continue };
        for f in &fields {
            let plain = s.piece_text(f, k);
            if plain.is_empty() {
                continue; // an empty cell of the table: nothing, no empty frame
            }
            let size = f.size.max(4.0);
            let width = f.width(&plain);
            let local: Matrix = f.text_matrix(width, it.h);
            let m = compose(&local, &it.matrix);
            if f.has_frame() {
                let mut ops = vec![];
                let filled = f.fill != "none";
                let stroked = f.stroke != "none" && f.stroke_w > 0.0;
                if filled {
                    ops.push(paint(&f.fill, &f.fill_cmyk, false));
                }
                if stroked {
                    ops.push(format!("{} {} w", paint(&f.stroke, &f.stroke_cmyk, true), n(f.stroke_w)));
                }
                if filled || stroked {
                    let op = match (filled, stroked) {
                        (true, true) => "B",
                        (true, false) => "f",
                        _ => "S",
                    };
                    out.push(format!("q {} cm {} {} {op} Q", mat(&m), ops.join(" "), frame_path(f.frame_rect(width), mm(f.radius))));
                }
            }
            let fill = paint(&f.color, &f.cmyk, false);
            if f.is_qr() {
                if let Some(q) = crate::data::qr(&plain) {
                    // a scanner needs dark on white with a white edge of 4 modules
                    let dark = if f.color == "white" { "0 0 0 1 k" } else { &fill };
                    out.push(format!("q {} cm {} {dark} {} f Q", mat(&m), qr_white(width, q.len()), qr_path(&q, width)));
                }
                continue;
            }
            if let (false, Some(u)) = (crate::fonts::shows(&plain), uni.as_mut()) {
                out.push(format!("q {fill} {} cm BT /F2 {} Tf 0 0 Td <{}> Tj ET Q", mat(&m), n(size), u.encode(&plain)));
                continue;
            }
            let txt = encode_str(&plain);
            out.push(format!("q {fill} {} cm BT /F1 {} Tf 0 0 Td ({txt}) Tj ET Q", mat(&m), n(size)));
        }
    }
    out
}

/// The white ground of a QR code of `len` modules, `side` pt wide.
fn qr_white(side: f64, len: usize) -> String {
    let e = 4.0 * side / len as f64;
    format!("0 0 0 0 k {} {} {} {} re f", n(-e), n(-e), n(side + 2.0 * e), n(side + 2.0 * e))
}

/// The dark modules as one path; neighbors overlap a little, so no hairlines show.
fn qr_path(q: &[Vec<bool>], side: f64) -> String {
    let u = side / q.len() as f64;
    let e = u * 0.02;
    let f = |v: f64| format!("{v:.4}");
    let mut out = vec![];
    for (y, row) in q.iter().enumerate() {
        let mut x = 0;
        while x < row.len() {
            let from = x;
            while x < row.len() && row[x] {
                x += 1;
            }
            if x > from {
                out.push(format!("{} {} {} {} re", f(from as f64 * u), f(side - (y + 1) as f64 * u - e), f((x - from) as f64 * u), f(u + 2.0 * e)));
            }
            x += 1;
        }
    }
    out.join(" ")
}

/// A rectangle (x0, y0, x1, y1) with rounded corners of radius `r` as a path.
fn frame_path(b: [f64; 4], r: f64) -> String {
    let [x0, y0, x1, y1] = b;
    let r = r.max(0.0).min((x1 - x0) / 2.0).min((y1 - y0) / 2.0);
    if r < 0.01 {
        return format!("{} {} {} {} re", n(x0), n(y0), n(x1 - x0), n(y1 - y0));
    }
    let c = r * 0.5523; // the Bézier handle of a quarter circle
    [
        format!("{} {} m", n(x0 + r), n(y0)),
        format!("{} {} l", n(x1 - r), n(y0)),
        format!("{} {} {} {} {} {} c", n(x1 - r + c), n(y0), n(x1), n(y0 + r - c), n(x1), n(y0 + r)),
        format!("{} {} l", n(x1), n(y1 - r)),
        format!("{} {} {} {} {} {} c", n(x1), n(y1 - r + c), n(x1 - r + c), n(y1), n(x1 - r), n(y1)),
        format!("{} {} l", n(x0 + r), n(y1)),
        format!("{} {} {} {} {} {} c", n(x0 + r - c), n(y1), n(x0), n(y1 - r + c), n(x0), n(y1 - r)),
        format!("{} {} l", n(x0), n(y0 + r)),
        format!("{} {} {} {} {} {} c h", n(x0), n(y0 + r - c), n(x0 + r - c), n(y0), n(x0 + r), n(y0)),
    ]
    .join(" ")
}

/// The patches of the CMYK control strip (C, M, Y, K): solids, 50 %, 25 %, the
/// overprints blue, green, red, the three-color gray and the black gray next to it.
const BAR: [[f64; 4]; 18] = [
    [1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0],
    [0.5, 0.0, 0.0, 0.0], [0.0, 0.5, 0.0, 0.0], [0.0, 0.0, 0.5, 0.0], [0.0, 0.0, 0.0, 0.5],
    [0.25, 0.0, 0.0, 0.0], [0.0, 0.25, 0.0, 0.0], [0.0, 0.0, 0.25, 0.0], [0.0, 0.0, 0.0, 0.25],
    [1.0, 1.0, 0.0, 0.0], [1.0, 0.0, 1.0, 0.0], [0.0, 1.0, 1.0, 0.0],
    [0.5, 0.4, 0.4, 0.0], [0.0, 0.0, 0.0, 0.5], [0.0, 0.0, 0.0, 0.0],
];

/// Where the control strip goes: above the imposition, beyond the crop marks (the info line
/// is below); below the info line when there's no room on top. (x0, x1, y, patch size).
pub fn color_bar_place(side: &Side, s: &Settings, sw: f64, sh: f64, bleed: f64) -> Option<(f64, f64, f64, f64)> {
    let [bx0, by0, bx1, by1] = side.block;
    let off = mm(s.mark_offset).max(bleed);
    let reach = off + if s.crop_marks { mm(s.mark_length) } else { 0.0 } + mm(1.0);
    let edge = mm(2.0);
    let x0 = mm(4.0).max(bx0 - off);
    let x1 = (sw - mm(4.0)).min(bx1 + off);
    let top_room = sh - edge - (by1 + reach);
    if top_room >= mm(3.0) {
        let ps = mm(5.0).min(top_room);
        return Some((x0, x1, by1 + reach, ps));
    }
    let slug = if s.slug { 6.0 + mm(1.0) } else { 0.0 };
    let bottom_top = by0 - reach - slug;
    if bottom_top - edge >= mm(3.0) {
        let ps = mm(5.0).min(bottom_top - edge);
        return Some((x0, x1, bottom_top - ps, ps));
    }
    None
}

fn color_bar_ops(side: &Side, s: &Settings, sw: f64, sh: f64, bleed: f64) -> Vec<String> {
    let Some((x0, x1, y, ps)) = color_bar_place(side, s, sw, sh, bleed) else { return vec![] };
    // keep clear of the registration target in the middle of that edge
    let gap = if s.reg_marks {
        reg_targets(side, s, sw, sh, bleed).0.iter().find(|t| (t.1 - (y + ps / 2.0)).abs() < ps + mm(6.0)).map(|t| (t.0 - t.3 - mm(2.0), t.0 + t.3 + mm(2.0)))
    } else {
        None
    };
    let mut out = vec![];
    let mut x = x0;
    let mut i = 0;
    while x + ps <= x1 + 0.01 {
        if let Some((g0, g1)) = gap {
            if x + ps > g0 && x < g1 {
                x = g1;
                continue;
            }
        }
        let [c, m, yy, k] = BAR[i % BAR.len()];
        out.push(format!("{} {} {} {} k {} {} {} {} re f", n(c), n(m), n(yy), n(k), n(x), n(y), n(ps), n(ps)));
        if i % BAR.len() == BAR.len() - 1 {
            // the white patch gets a thin outline, so the strip's end is visible
            out.push(format!("0 0 0 0.3 K 0.2 w {} {} {} {} re S", n(x), n(y), n(ps), n(ps)));
        }
        x += ps;
        i += 1;
    }
    out
}

fn text_op(size: f64, x: f64, y: f64, txt: &str) -> String {
    format!("BT /F1 {} Tf {} {} Td ({txt}) Tj ET", n(size), n(x), n(y))
}

fn crease_labels(side: &Side, s: &Settings, sw: f64, sh: f64, bleed: f64) -> Vec<String> {
    let size = 5.0;
    let [bx0, by0, bx1, by1] = side.block;
    let off = mm(s.mark_offset).max(bleed);
    let l = mm(s.mark_length);
    let txt = encode_str(&t("crease_mark_letter"));
    let mut out = vec![];
    let mut put = |x: f64, y: f64| {
        if 0.0 <= x && x <= sw - size && 0.0 <= y && y <= sh - size {
            out.push(text_op(size, x, y, &txt));
        }
    };
    for x in side.creases_x() {
        put(x + 1.2, by1 + off + l - size);
        put(x + 1.2, by0 - off - l);
    }
    for y in side.creases_y() {
        put(bx0 - off - l, y + 1.2);
        put(bx1 + off + l - size * 0.7, y + 1.2);
    }
    out
}

fn fold_labels(side: &Side, s: &Settings, sw: f64, sh: f64, bleed: f64) -> Vec<String> {
    let size = 6.0;
    let [bx0, by0, bx1, by1] = side.block;
    let off = mm(s.mark_offset).max(bleed);
    let l = mm(s.mark_length);
    let mut out = vec![];
    let mut put = |x: f64, y: f64, nn: usize| {
        if 0.0 <= x && x <= sw - size && 0.0 <= y && y <= sh - size {
            out.push(text_op(size, x, y, &nn.to_string()));
        }
    };
    for &(ax, v, nn) in &side.fold_nums {
        if ax == 'x' {
            put(v + 1.2, by1 + off + l - size, nn);
            put(v + 1.2, by0 - off - l, nn);
        } else {
            put(bx0 - off - l, v + 1.2, nn);
            put(bx1 + off + l - size * 0.6, v + 1.2, nn);
        }
    }
    out
}

/// “Big: 99 / 198 mm zľava” – for the info line and the panel.
pub fn crease_summary(s: &Settings, w: f64, h: f64) -> String {
    let Some(spec) = crease_spec(s, w, h) else { return String::new() };
    if spec.positions.is_empty() {
        return String::new();
    }
    let mut pos = spec.positions.iter().map(|v| fmt1(*v)).collect::<Vec<_>>().join(" / ");
    if decimal_comma() {
        pos = pos.replace('.', ",");
    }
    tf(if spec.vertical { "crease_from_left" } else { "crease_from_top" }, &[("pos", &pos)])
}

#[allow(clippy::too_many_arguments)]
fn slug(side: &Side, plan: &Plan, s: &Settings, sh: f64, bleed: f64, filename: &str, stamp: &str, extra_label: Option<&str>) -> String {
    let size = 6.0;
    let [bx0, by0, _bx1, by1] = side.block;
    let off = mm(s.mark_offset).max(bleed);
    let reach = off + if s.crop_marks { mm(s.mark_length) } else { 0.0 } + mm(1.0);
    let mut label = if side.is_back { t("slug_back") } else { t("slug_front") };
    if let Some((r, c, rows, cols)) = side.tile {
        label = tf("slug_tile", &[("name", &tile_name(r, c)), ("rows", &rows), ("cols", &cols), ("ov", &fmt_g(s.tile_overlap))]);
    }
    if !side.note.is_empty() {
        label = format!("{} {label}", side.note);
    }
    if let Some(x) = extra_label {
        label = format!("{label} | {x}");
    }
    let mut crease = if side.crease_segs.is_empty() { String::new() } else { crease_summary(s, plan.page_w, plan.page_h) };
    if !plan.gang.is_empty() {
        let mut pos = 1;
        let mut out = vec![];
        for (i, (nm, qty, k, _)) in plan.gang.iter().enumerate() {
            out.push(format!("{} {}-{}: {nm} ({qty})", gang_letter(i), pos, pos + k - 1));
            pos += k;
        }
        crease = out.join(" ; ") + &if crease.is_empty() { String::new() } else { format!(" | {crease}") };
    }
    let text = format!(
        "{filename} | {} {}/{} {label} | {}{} | {stamp}",
        t("slug_sheet"),
        side.sheet_no,
        plan.n_sheets,
        plan.summary(s),
        if crease.is_empty() { String::new() } else { format!(" | {crease}") }
    );
    let mut y = by0 - reach - size;
    if y < mm(2.0) {
        let y_top = by1 + reach;
        y = if y_top + size < sh - mm(2.0) { y_top } else { mm(1.0).max(y) };
    }
    let x = mm(4.0).max(bx0);
    text_op(size, x, y, &encode_str(&text))
}

fn tile_map_ops(side: &Side, sh: f64) -> Vec<String> {
    let Some((r0, c0, rows, cols)) = side.tile else { return vec![] };
    let [_bx0, _by0, bx1, by1] = side.block;
    let room = sh - by1 - mm(2.0);
    let cell = mm(3.0).min(room / rows.max(1) as f64).min(mm(30.0) / cols.max(1) as f64);
    if cell < mm(0.8) {
        return vec![];
    }
    let x = bx1 - mm(12.0) - cols as f64 * cell;
    let y = by1 + (room - rows as f64 * cell) / 2.0 + mm(1.0);
    let mut ops = vec!["0.3 w".to_string()];
    for r in 0..rows {
        for c in 0..cols {
            let (rx, ry) = (x + c as f64 * cell, y + (rows - 1 - r) as f64 * cell);
            ops.push(format!("{} {} {} {} re {}", n(rx), n(ry), n(cell), n(cell), if (r, c) == (r0, c0) { "B" } else { "S" }));
        }
    }
    ops
}

fn dummy_ops(side: &Side) -> Vec<String> {
    let mut ops = vec!["q 0.6 w 0 0 0 1 K".to_string()];
    for it in &side.items {
        let Some(no) = it.no else { continue };
        let (w, h) = (it.w, it.h);
        let s = no.to_string();
        let txt = encode_str(&s);
        let size = w.min(h) * 0.42;
        let tw = size * 0.55 * s.len() as f64;
        ops.push(format!("q {} cm 0 0 {} {} re S", mat(&it.matrix), n(w), n(h)));
        let bar = w.min(h) * 0.25;
        ops.push(format!("0 0 0 0.35 k {} {} {} {} re f", n((w - bar) / 2.0), n(h - mm(6.0)), n(bar), n(mm(2.0))));
        let ty = (h - size * 0.7) / 2.0;
        ops.push(format!("0 0 0 1 k {}", text_op(size, (w - tw) / 2.0, ty, &txt)));
        ops.push(format!("{} {} {} {} re f Q", n((w - tw) / 2.0), n(ty - size * 0.12), n(tw), n(size * 0.05)));
    }
    ops.push("Q".into());
    ops
}

/// Content-stream text → bytes (each char is one Latin-1 byte, see `encode_str`).
pub(crate) fn latin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect()
}

#[derive(Default, Clone)]
pub struct RenderOptions<'a> {
    pub side_indices: Option<Vec<usize>>,
    pub guides: bool,
    /// the guides without the creases (the Crease tool draws them itself)
    pub no_crease_guides: bool,
    pub filename: String,
    pub label: Option<String>,
    pub layered: bool,
    pub dummy: bool,
    pub stamp: Option<String>,
    /// told (sides done, sides) before each sheet side; false stops with `CANCELLED`
    pub progress: Option<&'a dyn Fn(usize, usize) -> bool>,
    pub _p: std::marker::PhantomData<&'a ()>,
}

/// The error of `render_sources` when `progress` stopped it.
pub const CANCELLED: &str = "cancelled";

/// An imposed document plus, for every source, which of its objects were copied where
/// (so metadata copied later, e.g. the source layers, points to the same objects).
pub struct Rendered {
    pub doc: Document,
    pub maps: Vec<(*const Document, HashMap<ObjectId, ObjectId>)>,
}

impl Rendered {
    pub fn map_for(&self, src: &Document) -> HashMap<ObjectId, ObjectId> {
        self.maps.iter().find(|(p, _)| std::ptr::eq(*p, src)).map(|(_, m)| m.clone()).unwrap_or_default()
    }
}

/// Draw the given sources in order onto the sheets of `plan`.
pub fn render_sources(sources: &[Source], plan: &Plan, s: &Settings, o: &RenderOptions) -> Result<Rendered, String> {
    let mut out = Document::with_version("1.6");
    let (sw, sh) = (plan.sheet_w, plan.sheet_h);
    let bleed = mm(s.bleed.max(0.0));
    let stamp = o.stamp.clone().unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d %H:%M").to_string());

    let mut copiers: Vec<Copier> = sources.iter().map(|src| Copier::new(src.doc)).collect();
    let src_pages: Vec<Vec<ObjectId>> = sources.iter().map(|src| page_ids(src.doc)).collect();
    let mut forms: HashMap<(usize, usize), ObjectId> = HashMap::new();

    // /All separation for marks (registration color)
    let mut fnd = Dictionary::new();
    fnd.set("FunctionType", Object::Integer(2));
    fnd.set("Domain", Object::Array(vec![0.into(), 1.into()]));
    fnd.set("C0", Object::Array(vec![0.into(), 0.into(), 0.into(), 0.into()]));
    fnd.set("C1", Object::Array(vec![1.into(), 1.into(), 1.into(), 1.into()]));
    fnd.set("N", Object::Integer(1));
    let fnid = out.add_object(fnd);
    let cs_reg = out.add_object(Object::Array(vec![name("Separation"), name("All"), name("DeviceCMYK"), Object::Reference(fnid)]));
    let has_creases = s.crease_marks && plan.sides.iter().any(|sd| !sd.crease_segs.is_empty());
    let has_folds = s.crop_marks && plan.sides.iter().any(|sd| !sd.fold_nums.is_empty());
    let numbers = numbered(s) && o.label.is_none() && !o.dummy;
    let font = if s.slug || has_creases || has_folds || o.dummy || numbers { Some(make_font(&mut out)) } else { None };
    // letters the small font lacks (č, ľ, ť) come from the full one
    let mut uni = if numbers && s.num_source == "table" { Some(UniFont::new(&mut out)) } else { None };
    let mut uni_used = false;
    // numbers in their own separation for a numbering unit, or plain black
    let cs_num = if numbers && s.number_fields().iter().any(|f| f.uses_spot()) {
        Some(out.add_object(Object::Array(vec![name("Separation"), name("Numbering"), name("DeviceCMYK"), Object::Reference(fnid)])))
    } else {
        None
    };

    let mut gstates = Dictionary::new();
    if sources.iter().any(|x| x.overprint) {
        let mut g = Dictionary::new();
        g.set("Type", name("ExtGState"));
        g.set("OP", true);
        g.set("op", true);
        g.set("OPM", Object::Integer(1));
        gstates.set("GSop", Object::Reference(out.add_object(g)));
    }
    for src in sources {
        if let Some(a) = src.alpha {
            let key = format!("GSa{}", (a * 100.0) as i64);
            if !gstates.has(key.as_bytes()) {
                let mut g = Dictionary::new();
                g.set("Type", name("ExtGState"));
                g.set("CA", real(a));
                g.set("ca", real(a));
                gstates.set(key, Object::Reference(out.add_object(g)));
            }
        }
    }

    let mut ocgs: Vec<(String, ObjectId)> = vec![];
    if o.layered {
        for src in sources {
            if let Some(nm) = &src.ocg {
                if !ocgs.iter().any(|(k, _)| k == nm) {
                    let mut g = Dictionary::new();
                    g.set("Type", name("OCG"));
                    g.set("Name", text_obj(nm));
                    ocgs.push((nm.clone(), out.add_object(g)));
                }
            }
        }
    }
    let mut props = Dictionary::new();
    for (i, (_, id)) in ocgs.iter().enumerate() {
        props.set(format!("OC{i}"), Object::Reference(*id));
    }

    let pages_id = out.new_object_id();
    let mut kids = vec![];
    let indices: Vec<usize> = o.side_indices.clone().unwrap_or_else(|| (0..plan.sides.len()).collect());
    let total = indices.len();
    for (done, si) in indices.into_iter().enumerate() {
        if let Some(p) = o.progress {
            if !p(done, total) {
                return Err(CANCELLED.into());
            }
        }
        let side = &plan.sides[si];
        let mut xobjs = Dictionary::new();
        let mut ops: Vec<String> = vec![];
        for (ni, src) in sources.iter().enumerate() {
            let mut body = vec![];
            for it in &side.items {
                let Some(page) = it.page else { continue };
                let Some(pi) = src.page_for(page) else { continue };
                if pi >= src.infos.len() {
                    continue;
                }
                let info = &src.infos[pi];
                let c = translate((it.w - info.vis_w) / 2.0, (it.h - info.vis_h) / 2.0);
                let m = chain(&[info.r, c, it.matrix]);
                let xname = format!("{}{}_{}", src.key, ni, info.pdf_page);
                let fid = match forms.get(&(ni, info.pdf_page)) {
                    Some(id) => *id,
                    None => {
                        let pid = *src_pages[ni].get(info.pdf_page).ok_or("page missing")?;
                        let id = page_to_form(&mut out, &mut copiers[ni], pid, &info.media)?;
                        forms.insert((ni, info.pdf_page), id);
                        id
                    }
                };
                xobjs.set(xname.clone(), Object::Reference(fid));
                let mut gs = String::new();
                if src.overprint {
                    gs += "/GSop gs ";
                }
                if let Some(a) = src.alpha {
                    gs += &format!("/GSa{} gs ", (a * 100.0) as i64);
                }
                let v2s = chain(&[c, it.matrix]);
                for (pm0, strip) in bleed_patches(info, bleed, &s.bleed_fill) {
                    let pm = chain(&[info.r, pm0]);
                    body.push(format!(
                        "q {} W n {gs}{} cm {} W n {} cm {} W n /{xname} Do Q",
                        re(&it.clip),
                        mat(&v2s),
                        re(&strip),
                        mat(&pm),
                        re(&info.limit)
                    ));
                }
                body.push(format!("q {} W n {gs}{} cm {} W n /{xname} Do Q", re(&it.clip), mat(&m), re(&info.limit)));
            }
            if body.is_empty() {
                continue;
            }
            let oc = if o.layered { src.ocg.as_ref().and_then(|nm| ocgs.iter().position(|(k, _)| k == nm)) } else { None };
            if let Some(i) = oc {
                ops.push(format!("/OC /OC{i} BDC"));
                ops.extend(body);
                ops.push("EMC".into());
            } else {
                ops.extend(body);
            }
        }

        if o.dummy {
            ops.extend(dummy_ops(side));
        }
        if let Some(c) = side.collation {
            if o.label.is_none() || o.dummy {
                ops.push(format!("q 0 0 0 1 k {} f Q", re(&c)));
            }
        }
        if s.color_bar && o.label.is_none() && !o.dummy {
            let bar = color_bar_ops(side, s, sw, sh, bleed);
            if !bar.is_empty() {
                ops.push("q".into());
                ops.extend(bar);
                ops.push("Q".into());
            }
        }
        let mark_ops = marks(side, s, sw, sh, bleed);
        if !mark_ops.is_empty() {
            ops.push(format!("q /CSReg CS 1 SCN {} w 0 J", n(s.mark_weight)));
            ops.extend(mark_ops);
            ops.push("Q".into());
        }
        if side.tile.is_some() {
            ops.push("q /CSReg CS 1 SCN /CSReg cs 0.35 scn".into());
            ops.extend(tile_map_ops(side, sh));
            ops.push("Q".into());
        }
        if font.is_some() && s.crop_marks && !side.fold_nums.is_empty() {
            let lbl = fold_labels(side, s, sw, sh, bleed);
            if !lbl.is_empty() {
                ops.push("q /CSReg cs 1 scn".into());
                ops.extend(lbl);
                ops.push("Q".into());
            }
        }
        if font.is_some() && s.crease_marks && !side.crease_segs.is_empty() {
            let lbl = crease_labels(side, s, sw, sh, bleed);
            if !lbl.is_empty() {
                ops.push("q /CSReg cs 1 scn".into());
                ops.extend(lbl);
                ops.push("Q".into());
            }
        }
        if s.slug {
            ops.push(format!("q /CSReg cs 1 scn {} Q", slug(side, plan, s, sh, bleed, &o.filename, &stamp, o.label.as_deref())));
        }
        if numbers && !side.is_back {
            let body = number_ops(side, s, cs_num.is_some(), &mut uni);
            uni_used |= body.iter().any(|o| o.contains(" BT /F2 "));
            if !body.is_empty() {
                ops.push("q".into());
                ops.extend(body);
                ops.push("Q".into());
            }
        }
        if o.guides {
            ops.push("q 0.5 w 0 0.62 1 RG".into());
            ops.extend(side.items.iter().map(|it| format!("{} S", re(&it.trim))));
            ops.push("[3 2] 0 d 1 0 0.6 RG".into());
            ops.extend(side.items.iter().map(|it| format!("{} S", re(&it.clip))));
            if !side.crease_segs.is_empty() && !o.no_crease_guides {
                ops.push("0.8 w [6 2 1.5 2] 0 d 0 0.62 0.25 RG".into());
                ops.extend(side.crease_segs.iter().map(|(a, b)| format!("{} {} m {} {} l S", n(a.0), n(a.1), n(b.0), n(b.1))));
            }
            ops.push("Q".into());
        }

        let mut res = Dictionary::new();
        res.set("XObject", Object::Dictionary(xobjs));
        let mut csd = Dictionary::new();
        csd.set("CSReg", Object::Reference(cs_reg));
        if let Some(c) = cs_num {
            csd.set("CSNum", Object::Reference(c));
        }
        res.set("ColorSpace", Object::Dictionary(csd));
        let mut fd = Dictionary::new();
        if let Some(f) = font {
            fd.set("F1", Object::Reference(f));
        }
        if let (true, Some(u)) = (uni_used, &uni) {
            fd.set("F2", Object::Reference(u.id));
        }
        res.set("Font", Object::Dictionary(fd));
        if !gstates.is_empty() {
            res.set("ExtGState", Object::Dictionary(gstates.clone()));
        }
        if !props.is_empty() {
            res.set("Properties", Object::Dictionary(props.clone()));
        }
        if side.is_back {
            if let Some(m) = back_correction(s, sw, sh) {
                ops.insert(0, format!("q {} cm", mat(&m)));
                ops.push("Q".into());
            }
        }
        let content = out.add_object(Stream::new(Dictionary::new(), latin1(&ops.join("\n"))));
        let mut page = Dictionary::new();
        page.set("Type", name("Page"));
        page.set("Parent", Object::Reference(pages_id));
        page.set("MediaBox", rect_obj(&[0.0, 0.0, sw, sh]));
        page.set("Resources", Object::Dictionary(res));
        page.set("Contents", Object::Reference(content));
        kids.push(Object::Reference(out.add_object(page)));
    }
    let mut pages = Dictionary::new();
    pages.set("Type", name("Pages"));
    pages.set("Count", Object::Integer(kids.len() as i64));
    pages.set("Kids", Object::Array(kids));
    out.objects.insert(pages_id, Object::Dictionary(pages));
    if let (true, Some(u)) = (uni_used, uni) {
        u.finish(&mut out)?;
    }
    let mut cat = Dictionary::new();
    cat.set("Type", name("Catalog"));
    cat.set("Pages", Object::Reference(pages_id));
    if !ocgs.is_empty() {
        let arr: Vec<Object> = ocgs.iter().map(|(_, id)| Object::Reference(*id)).collect();
        let mut d = Dictionary::new();
        d.set("Name", text_obj(APP_NAME));
        d.set("BaseState", name("ON"));
        d.set("Order", Object::Array(arr.clone()));
        d.set("ON", Object::Array(arr.clone()));
        let mut ocp = Dictionary::new();
        ocp.set("OCGs", Object::Array(arr));
        ocp.set("D", Object::Dictionary(d));
        cat.set("OCProperties", Object::Dictionary(ocp));
    }
    let cat = out.add_object(cat);
    out.trailer.set("Root", Object::Reference(cat));
    let maps = sources.iter().zip(copiers).map(|(src, cp)| (src.doc as *const Document, cp.into_map())).collect();
    Ok(Rendered { doc: out, maps })
}

/// Calibration sheet for the back correction: two pages of the press sheet with targets
/// in the middle and in the middle of every edge, millimeter scales next to them and a
/// label. Every mark is symmetric, so it falls on itself on the back whichever edge the
/// sheet is turned over; printed on both sides and held against the light, the back's
/// marks show how far it is off. The back already carries the current correction.
pub fn calibration_doc(s: &Settings, sw: f64, sh: f64) -> Document {
    let mut out = Document::with_version("1.6");
    let font = make_font(&mut out);
    let pages_id = out.new_object_id();
    let mut kids = vec![];
    let edge = mm(crate::backfix::EDGE);
    let targets = [(sw / 2.0, sh / 2.0), (sw / 2.0, edge), (sw / 2.0, sh - edge), (edge, sh / 2.0), (sw - edge, sh / 2.0)];
    for back in [false, true] {
        let mut ops: Vec<String> = vec!["0 0 0 1 K 0 0 0 1 k 0.25 w".into()];
        for (x, y) in targets {
            ops.push(circle(x, y, mm(3.0)));
            ops.push(format!("{} {} m {} {} l S", n(x - mm(6.0)), n(y), n(x + mm(6.0)), n(y)));
            ops.push(format!("{} {} m {} {} l S", n(x), n(y - mm(6.0)), n(x), n(y + mm(6.0))));
            // scales: a tick every mm for ±10 mm, longer every 5 mm, right of and above the target
            for k in -10i32..=10 {
                let len = if k % 5 == 0 { mm(2.5) } else { mm(1.2) };
                let d = mm(k as f64);
                ops.push(format!("{} {} m {} {} l S", n(x + d), n(y - mm(9.0)), n(x + d), n(y - mm(9.0) + len)));
                ops.push(format!("{} {} m {} {} l S", n(x - mm(9.0)), n(y + d), n(x - mm(9.0) + len), n(y + d)));
            }
        }
        let side = if back { t("side_back") } else { t("side_front") };
        let label = format!(
            "{} – {} · {} × {} mm · {} {} / {} mm · {}°",
            APP_NAME,
            side.to_uppercase(),
            fmt_g(to_mm(sw)),
            fmt_g(to_mm(sh)),
            t("backfix"),
            fmt_g(s.back_dx),
            fmt_g(s.back_dy),
            fmt_g(s.back_rot)
        );
        ops.push(format!("BT /F1 8 Tf {} {} Td ({}) Tj ET", n(sw / 2.0 + mm(14.0)), n(sh / 2.0 + mm(14.0)), encode_str(&label)));
        // big enough to know at once which side to look from
        ops.push(format!("BT /F1 20 Tf {} {} Td ({}) Tj ET", n(sw / 2.0 + mm(14.0)), n(sh / 2.0 + mm(18.0)), encode_str(&side.to_uppercase())));
        if back {
            ops.push(format!("BT /F1 10 Tf {} {} Td ({}) Tj ET", n(sw / 2.0 + mm(14.0)), n(sh / 2.0 - mm(18.0)), encode_str(&t("fixb_look"))));
            if let Some(m) = back_correction(s, sw, sh) {
                ops.insert(0, format!("q {} cm", mat(&m)));
                ops.push("Q".into());
            }
        }
        let content = out.add_object(Stream::new(Dictionary::new(), latin1(&ops.join("\n"))));
        let mut fd = Dictionary::new();
        fd.set("F1", Object::Reference(font));
        let mut res = Dictionary::new();
        res.set("Font", Object::Dictionary(fd));
        let mut page = Dictionary::new();
        page.set("Type", name("Page"));
        page.set("Parent", Object::Reference(pages_id));
        page.set("MediaBox", rect_obj(&[0.0, 0.0, sw, sh]));
        page.set("Resources", Object::Dictionary(res));
        page.set("Contents", Object::Reference(content));
        kids.push(Object::Reference(out.add_object(page)));
    }
    let mut pages = Dictionary::new();
    pages.set("Type", name("Pages"));
    pages.set("Count", Object::Integer(kids.len() as i64));
    pages.set("Kids", Object::Array(kids));
    out.objects.insert(pages_id, Object::Dictionary(pages));
    let mut cat = Dictionary::new();
    cat.set("Type", name("Catalog"));
    cat.set("Pages", Object::Reference(pages_id));
    let cat_id = out.add_object(cat);
    out.trailer.set("Root", Object::Reference(cat_id));
    out
}

#[cfg(test)]
mod number_tests {
    use super::*;
    use crate::plan::{Item, Side};
    use crate::settings::NumberField;

    fn side() -> Side {
        let it = Item { page: Some(0), matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], clip: [0.0, 0.0, 200.0, 100.0], trim: [0.0, 0.0, 200.0, 100.0], w: 200.0, h: 100.0, no: Some(0) };
        Side {
            sheet_no: 0,
            is_back: false,
            items: vec![it],
            block: [0.0, 0.0, 200.0, 100.0],
            cuts_x: vec![],
            cuts_y: vec![],
            folds_x: vec![],
            folds_y: vec![],
            crease_segs: vec![],
            tile: None,
            spine_x: vec![],
            fold_nums: vec![],
            collation: None,
            note: String::new(),
        }
    }

    #[test]
    fn frame_is_drawn_under_the_number() {
        let mut s = Settings { numbering: true, ..Default::default() };
        // no frame: only the text, as before
        s.num_fields = vec![NumberField::default()];
        let ops = number_ops(&side(), &s, false, &mut None);
        assert_eq!(ops.len(), 1);
        assert!(ops[0].contains(" Tj "));
        // black fill, spot outline with round corners: the path first, then the text
        s.num_fields[0].fill = "black".into();
        s.num_fields[0].stroke = "spot".into();
        s.num_fields[0].radius = 1.0;
        let ops = number_ops(&side(), &s, true, &mut None);
        assert_eq!(ops.len(), 2);
        assert!(ops[0].contains("0 0 0 1 k") && ops[0].contains("/CSNum CS 1 SCN") && ops[0].ends_with(" c h B Q"), "{}", ops[0]);
        assert!(ops[1].contains(" Tj "));
        // a square frame is a plain rectangle
        s.num_fields[0].radius = 0.0;
        s.num_fields[0].stroke = "none".into();
        let ops = number_ops(&side(), &s, true, &mut None);
        assert!(ops[0].ends_with(" re f Q"), "{}", ops[0]);
    }
}
