//! Joining pages into one product (a folder made of panels): a menu exported from InDesign
//! page by page (6 pages 140 × 297 mm) becomes A3 sheets (420 × 297 mm), each side made of 3
//! panels side by side, in the order they are printed. The result is a new PDF that is imposed
//! instead of the source – like a PDF exported as spreads. Page content is placed as it is
//! (Form XObjects); between the panels their bleed is cut off, the outer bleed stays.

use lopdf::Document;

use crate::analyze::{analyze, PageInfo};
use crate::geom::MM;
use crate::i18n::{t, tf};
use crate::pages::{assemble, PageSrc};
use crate::pdf::{page_ids, rect_obj, Copier};
use crate::plan::build_plan;
use crate::render::{render_sources, RenderOptions, Source};
use crate::settings::Settings;
use crate::ImposeError;

/// Panels may differ this much (pt) and still count as the same size.
const SIZE_TOL: f64 = 1.0;
/// The most outer bleed the joined product keeps (pt).
const MAX_BLEED: f64 = 10.0 * MM;

/// Whether the settings ask for joining (2 to 4 panels).
pub fn active(s: &Settings) -> bool {
    (2..=4).contains(&s.join)
}

/// The panel order: "1 6 5 / 2 3 4" → [[1, 6, 5], [2, 3, 4]] (page numbers on the front from
/// left to right, then on the back as one looks at it). Empty = the pages as they come.
/// Every side has `n` numbers, and the numbers are 1 … their count, each once.
pub fn parse_order(text: &str, n: usize) -> Result<Vec<Vec<usize>>, String> {
    if text.trim().is_empty() {
        return Ok(vec![]);
    }
    let mut sides = vec![];
    for part in text.split('/') {
        let mut side = vec![];
        for tok in part.split(|c: char| c.is_whitespace() || c == ',' || c == ';').filter(|t| !t.is_empty()) {
            side.push(tok.parse::<usize>().map_err(|_| tok.to_string())?);
        }
        if side.len() != n {
            return Err(part.trim().to_string());
        }
        sides.push(side);
    }
    let mut all: Vec<usize> = sides.iter().flatten().cloned().collect();
    all.sort_unstable();
    if all.iter().enumerate().any(|(i, v)| *v != i + 1) {
        return Err(text.trim().to_string());
    }
    Ok(sides)
}

/// Which source page (0-based, None = an empty panel) goes on each panel of each side of the
/// joined PDF: the order repeats for every product (6 pages per menu: the 2nd menu is 7 – 12).
pub fn layout(pages: usize, n: usize, order: &[Vec<usize>]) -> Vec<Vec<Option<usize>>> {
    let order: Vec<Vec<usize>> = if order.is_empty() { vec![(1..=n).collect()] } else { order.to_vec() };
    let group: usize = order.iter().map(|s| s.len()).sum();
    let groups = pages.div_ceil(group).max(1);
    let mut out = vec![];
    for g in 0..groups {
        for side in &order {
            let row: Vec<Option<usize>> = side.iter().map(|p| g * group + p - 1).map(|p| (p < pages).then_some(p)).collect();
            // a side with nothing on it (the last product of pages "as they come") is left out
            if row.iter().any(|p| p.is_some()) {
                out.push(row);
            }
        }
    }
    out
}

/// The PDF to impose: joined when the settings ask for it, else `src` itself.
pub fn prepare(src: Document, s: &Settings) -> Result<Document, ImposeError> {
    if active(s) { join(&src, s) } else { Ok(src) }
}

/// The joined PDF. `src` is the PDF to impose (after page edits).
pub fn join(src: &Document, s: &Settings) -> Result<Document, ImposeError> {
    let n = s.join.clamp(2, 4) as usize;
    let vertical = s.join_dir == "v"; // panels under each other
    let order = parse_order(&s.join_order, n).map_err(|tok| ImposeError(tf("join_order_bad", &[("tok", &tok)])))?;
    let infos = analyze(src, s.assume_bleed, false)?;
    let first = infos.first().ok_or_else(|| ImposeError(t("err_no_pages")))?;
    let (pw, ph) = (first.vis_w, first.vis_h);
    if let Some(p) = infos.iter().find(|p| (p.vis_w - pw).abs() > SIZE_TOL || (p.vis_h - ph).abs() > SIZE_TOL) {
        let size = |w: f64, h: f64| format!("{} × {} mm", fmt(w / MM), fmt(h / MM));
        return Err(ImposeError(tf("join_sizes", &[("p", &(p.index + 1)), ("size", &size(p.vis_w, p.vis_h)), ("first", &size(pw, ph))])));
    }
    let bleed = infos.iter().map(|p| p.bleed_avail).fold(MAX_BLEED, f64::min).max(0.0);

    // the pages in panel order (an empty panel keeps the size of page 1)
    let rows = layout(infos.len(), n, &order);
    let list: Vec<PageSrc> = rows
        .iter()
        .flatten()
        .map(|p| match p {
            Some(i) => PageSrc::Page { doc: 0, page: infos[*i].pdf_page, rot: 0 },
            None => PageSrc::Blank { doc: 0, like: first.pdf_page },
        })
        .collect();
    let ordered = assemble(&[src], &list).map_err(ImposeError)?;
    let oinfos: Vec<PageInfo> = analyze(&ordered, s.assume_bleed, false)?;

    // one sheet per side: the panels next to each other without gaps, the bleed around
    let (w, h) = if vertical { (pw, ph * n as f64) } else { (pw * n as f64, ph) };
    let js = Settings {
        mode: "sequential".into(),
        fit_sheet: false,
        sheet_w: (w + 2.0 * bleed) / MM,
        sheet_h: (h + 2.0 * bleed) / MM,
        orientation: if w >= h { "landscape".into() } else { "portrait".into() },
        margin: 0.0,
        cols: if vertical { 1 } else { n as i64 },
        rows: if vertical { n as i64 } else { 1 },
        gutter_x: 0.0,
        gutter_y: 0.0,
        rotation: "0".into(),
        bleed: bleed / MM,
        bleed_fill: "off".into(),
        assume_bleed: s.assume_bleed,
        duplex: false,
        crop_marks: false,
        reg_marks: false,
        color_bar: false,
        numbering: false,
        slug: false,
        page_range: String::new(),
        split_spreads: false,
        crease: "off".into(),
        crease_marks: false,
        text_to_curves: false,
        rgb_to_cmyk: false,
        join: 0,
        ..Settings::default()
    };
    let plan = build_plan(&oinfos, &js, None)?;
    let rendered = render_sources(&[Source::print(&ordered, &oinfos)], &plan, &js, &RenderOptions::default()).map_err(ImposeError)?;
    let map = rendered.map_for(&ordered);
    let mut out = rendered.doc;

    // the product's trim inside the bleed
    let trim = [bleed, bleed, bleed + w, bleed + h];
    for pid in page_ids(&out) {
        if let Ok(d) = out.get_dictionary_mut(pid) {
            d.set("TrimBox", rect_obj(&trim));
            if let Ok(m) = d.get(b"MediaBox").cloned() {
                d.set("BleedBox", m);
            }
            d.remove(b"CropBox");
        }
    }
    // what the source's catalog says about printing (output intent, optional content) and its
    // Info (PDF/X keys) come along, pointing at the objects already copied
    let mut cp = Copier::with_map(&ordered, map);
    if let (Ok(theirs), Ok(root_id)) = (ordered.catalog().cloned(), out.trailer.get(b"Root").and_then(|o| o.as_reference())) {
        for k in [&b"OutputIntents"[..], b"OCProperties"] {
            if let Ok(v) = theirs.get(k) {
                let v = cp.copy(&mut out, v);
                if let Ok(root) = out.get_dictionary_mut(root_id) {
                    if !root.has(k) {
                        root.set(k.to_vec(), v);
                    }
                }
            }
        }
    }
    if let Ok(info) = ordered.trailer.get(b"Info") {
        let v = cp.copy(&mut out, info);
        out.trailer.set("Info", v);
    }
    Ok(out)
}

fn fmt(v: f64) -> String {
    crate::crease::fmt1(v).replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_parses() {
        assert_eq!(parse_order("1 6 5 / 2 3 4", 3).unwrap(), vec![vec![1, 6, 5], vec![2, 3, 4]]);
        assert_eq!(parse_order("  ", 3).unwrap(), Vec::<Vec<usize>>::new());
        assert_eq!(parse_order("1,2,3", 3).unwrap(), vec![vec![1, 2, 3]]);
        assert!(parse_order("1 6 / 2 3 4", 3).is_err()); // a side too short
        assert!(parse_order("1 6 6 / 2 3 4", 3).is_err()); // twice
        assert!(parse_order("1 7 5 / 2 3 4", 3).is_err()); // no page 6
        assert!(parse_order("1 x 5 / 2 3 4", 3).is_err());
    }

    #[test]
    fn layout_repeats_per_product() {
        let o = parse_order("1 6 5 / 2 3 4", 3).unwrap();
        let l = layout(12, 3, &o);
        assert_eq!(l.len(), 4);
        assert_eq!(l[0], vec![Some(0), Some(5), Some(4)]);
        assert_eq!(l[1], vec![Some(1), Some(2), Some(3)]);
        assert_eq!(l[2], vec![Some(6), Some(11), Some(10)]);
        // 7 pages as they come: the last panel row has one page and two empty panels
        let l = layout(7, 3, &[]);
        assert_eq!(l.len(), 3);
        assert_eq!(l[2], vec![Some(6), None, None]);
    }
}
