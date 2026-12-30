//! Source PDF analysis: page geometry (trim, bleed, rotation), splitting spreads,
//! page ranges.

use lopdf::Document;

use crate::geom::{intersect, mm, raw_to_visual, Matrix, Rect, IDENTITY};
use crate::i18n::tf;
use crate::pdf::{as_dict, as_name, dict_get, inherited, num, page_ids, rect_of};
use crate::settings::Settings;
use crate::ImposeError;

#[derive(Debug, Clone, PartialEq)]
pub struct PageInfo {
    pub index: usize,
    pub trim: Rect,  // raw coordinates
    pub limit: Rect, // raw: BleedBox ∩ MediaBox – nothing is drawn beyond it
    pub media: Rect,
    pub rotate: i32,
    pub has_trim: bool,
    pub vis_w: f64, // trim size in upright position (pt)
    pub vis_h: f64,
    pub bleed_avail: f64, // smallest available bleed of the four sides (pt)
    pub r: Matrix,        // raw → visual
    pub pdf_page: usize,  // page index in the PDF (one PDF page = two pages for a split spread)
    pub half: String,     // "" | "left" | "right"
}

pub const SPREAD_TOL: f64 = 3.0;

/// Indexes of pages that are spreads in a PDF that also contains single pages
/// (export "as spreads" from InDesign or Affinity).
pub fn spread_pages(infos: &[PageInfo]) -> Vec<usize> {
    let upright: Vec<&PageInfo> = infos.iter().filter(|p| p.rotate == 0).collect();
    if upright.len() < 2 {
        return vec![];
    }
    let single_w = upright.iter().map(|p| p.vis_w).fold(f64::INFINITY, f64::min);
    let h = upright.iter().find(|p| (p.vis_w - single_w).abs() <= SPREAD_TOL).map(|p| p.vis_h).unwrap();
    let out: Vec<usize> = upright
        .iter()
        .filter(|p| (p.vis_w - 2.0 * single_w).abs() <= SPREAD_TOL && (p.vis_h - h).abs() <= SPREAD_TOL)
        .map(|p| p.index)
        .collect();
    let has_single = upright.iter().any(|p| (p.vis_w - single_w).abs() <= SPREAD_TOL);
    if !out.is_empty() && has_single { out } else { vec![] }
}

fn split(p: &PageInfo) -> Vec<PageInfo> {
    let [x0, y0, x1, y1] = p.trim;
    let mid = (x0 + x1) / 2.0;
    let [lx0, ly0, lx1, ly1] = p.limit;
    let mut out = vec![];
    for (half, trim, limit) in [
        ("left", [x0, y0, mid, y1], [lx0, ly0, mid, ly1]),
        ("right", [mid, y0, x1, y1], [mid, ly0, lx1, ly1]),
    ] {
        // bleed only on the three outer sides – the spine side continues on the other half
        let mut sides = vec![trim[1] - limit[1], limit[3] - trim[3]];
        sides.push(if half == "left" { trim[0] - limit[0] } else { limit[2] - trim[2] });
        let avail = sides.iter().cloned().fold(f64::INFINITY, f64::min).max(0.0);
        out.push(PageInfo {
            index: 0,
            trim,
            limit,
            media: p.media,
            rotate: 0,
            has_trim: p.has_trim,
            vis_w: mid - x0,
            vis_h: y1 - y0,
            bleed_avail: avail,
            r: raw_to_visual(&trim, 0),
            pdf_page: p.pdf_page,
            half: half.into(),
        });
    }
    out
}

/// The PDF says that it is read right to left (/ViewerPreferences /Direction /R2L).
pub fn reads_right_to_left(doc: &Document) -> bool {
    let dir = || {
        let prefs = as_dict(doc, doc.catalog().ok()?.get(b"ViewerPreferences").ok()?)?;
        as_name(doc, prefs.get(b"Direction").ok()?)
    };
    dir().as_deref() == Some("R2L")
}

/// Page geometry for a job: with the spine on the right, a spread starts with its right half.
pub fn analyze_for(doc: &Document, s: &Settings) -> Result<Vec<PageInfo>, ImposeError> {
    let mut infos = analyze(doc, s.assume_bleed, s.split_spreads)?;
    if s.spine_right() {
        for i in 1..infos.len() {
            if infos[i - 1].half == "left" && infos[i].half == "right" && infos[i - 1].pdf_page == infos[i].pdf_page {
                infos.swap(i - 1, i);
                infos[i - 1].index = i - 1;
                infos[i].index = i;
            }
        }
    }
    Ok(infos)
}

/// Page geometry. With split_spreads, spread pages become two logical pages.
pub fn analyze(doc: &Document, assume_bleed_mm: f64, split_spreads: bool) -> Result<Vec<PageInfo>, ImposeError> {
    let infos = analyze_pages(doc, assume_bleed_mm)?;
    if !split_spreads {
        return Ok(infos);
    }
    let spreads = spread_pages(&infos);
    if spreads.is_empty() {
        return Ok(infos);
    }
    let mut out = vec![];
    for p in infos {
        if spreads.contains(&p.index) {
            out.extend(split(&p));
        } else {
            out.push(p);
        }
    }
    for (i, p) in out.iter_mut().enumerate() {
        p.index = i;
    }
    Ok(out)
}

fn analyze_pages(doc: &Document, assume_bleed_mm: f64) -> Result<Vec<PageInfo>, ImposeError> {
    let mut infos = vec![];
    for (i, pid) in page_ids(doc).into_iter().enumerate() {
        let pd = doc.get_dictionary(pid).map_err(|e| ImposeError(e.to_string()))?;
        let media = inherited(doc, pid, b"MediaBox").and_then(|o| rect_of(doc, o)).unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let crop = inherited(doc, pid, b"CropBox").and_then(|o| rect_of(doc, o)).unwrap_or(media);
        let crop = intersect(&crop, &media);
        let trim_box = dict_get(doc, pd, b"TrimBox").and_then(|o| rect_of(doc, o));
        let has_trim = trim_box.is_some();
        let trim = match trim_box {
            Some(t) => intersect(&t, &media),
            None => {
                let inset = mm(assume_bleed_mm);
                let t = [crop[0] + inset, crop[1] + inset, crop[2] - inset, crop[3] - inset];
                if t[2] - t[0] < 1.0 || t[3] - t[1] < 1.0 {
                    return Err(ImposeError(tf("err_inset", &[("page", &(i + 1)), ("mm", &fmt_g(assume_bleed_mm))])));
                }
                t
            }
        };
        let limit = match dict_get(doc, pd, b"BleedBox").and_then(|o| rect_of(doc, o)) {
            Some(b) => intersect(&b, &media),
            None => crop,
        };
        let limit = [limit[0].min(trim[0]), limit[1].min(trim[1]), limit[2].max(trim[2]), limit[3].max(trim[3])];
        let rot = inherited(doc, pid, b"Rotate").and_then(num).map(|v| (v as i64).rem_euclid(360) as i32).unwrap_or(0);
        let rot = if [0, 90, 180, 270].contains(&rot) { rot } else { 0 };
        let (w, h) = (trim[2] - trim[0], trim[3] - trim[1]);
        let (vis_w, vis_h) = if rot == 90 || rot == 270 { (h, w) } else { (w, h) };
        let avail = (trim[0] - limit[0])
            .min(trim[1] - limit[1])
            .min(limit[2] - trim[2])
            .min(limit[3] - trim[3])
            .max(0.0);
        infos.push(PageInfo {
            index: i,
            trim,
            limit,
            media,
            rotate: rot,
            has_trim,
            vis_w,
            vis_h,
            bleed_avail: avail,
            r: raw_to_visual(&trim, rot),
            pdf_page: i,
            half: String::new(),
        });
    }
    Ok(infos)
}

impl PageInfo {
    pub fn blank(w: f64, h: f64) -> PageInfo {
        PageInfo {
            index: 0,
            trim: [0.0, 0.0, w, h],
            limit: [0.0, 0.0, w, h],
            media: [0.0, 0.0, w, h],
            rotate: 0,
            has_trim: true,
            vis_w: w,
            vis_h: h,
            bleed_avail: 0.0,
            r: IDENTITY,
            pdf_page: 0,
            half: String::new(),
        }
    }
}

/// Python's `f"{v:g}"` for the values that appear in messages.
pub fn fmt_g(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// '1-4, 7, 10-' → zero-based indexes. Empty string = all pages. A turn ('2@180') is allowed
/// and left out here: see `parse_range_turns`.
pub fn parse_range(text: &str, n: usize) -> Result<Vec<usize>, ImposeError> {
    Ok(parse_range_turns(text, n)?.into_iter().map(|(p, _)| p).collect())
}

/// A page list as it is typed in its field: a space after every comma (so a long list wraps
/// between pages) and pasted lines joined with commas. `caret` is a byte offset in `text`;
/// returns the tidied text, the caret in it, and whether a line break was typed (Enter = apply,
/// the list itself never has more lines).
pub fn tidy_page_list(text: &str, caret: usize) -> (String, usize, bool) {
    let mut out = String::with_capacity(text.len() + 8);
    let mut new_caret = None;
    let mut enter = false;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if i >= caret && new_caret.is_none() {
            new_caret = Some(out.len());
        }
        match c {
            '\r' => {}
            '\n' => {
                enter = true;
                // a new line is a comma, unless one is there already or nothing comes after
                let last = out.trim_end().chars().last();
                let rest = chars.peek().is_some_and(|(_, n)| !n.is_whitespace());
                if rest && last.is_some() {
                    out.truncate(out.trim_end().len());
                    out.push_str(if last == Some(',') { " " } else { ", " });
                }
            }
            ',' => {
                out.push(',');
                if chars.peek().is_some_and(|(_, n)| *n != ' ' && *n != '\n' && *n != '\r') {
                    out.push(' ');
                }
            }
            _ => out.push(c),
        }
    }
    let caret = new_caret.unwrap_or(out.len()).min(out.len());
    if enter {
        let t = out.trim_end().trim_end_matches(',').trim_end().to_string();
        let c = caret.min(t.len());
        return (t, c, true);
    }
    (out, caret, false)
}

/// '6,7,8,1, 2-5@180' → zero-based indexes, each with a turn in degrees (0 or 180): the page is
/// turned upside down in its place (heads together, tête-bêche).
pub fn parse_range_turns(text: &str, n: usize) -> Result<Vec<(usize, i32)>, ImposeError> {
    let text = text.trim();
    if text.is_empty() {
        return Ok((0..n).map(|p| (p, 0)).collect());
    }
    let parts: Vec<&str> = text.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|p| !p.is_empty()).collect();
    let mut out = vec![];
    for part in parts {
        let (pages, turn) = match part.split_once('@') {
            Some((a, b)) => {
                let deg: i64 = b.trim_end_matches('°').parse().map_err(|_| ImposeError(tf("err_range", &[("part", &part)])))?;
                match deg.rem_euclid(360) {
                    0 => (a, 0),
                    180 => (a, 180),
                    _ => return Err(ImposeError(tf("err_range_turn", &[("part", &part)]))),
                }
            }
            None => (part, 0),
        };
        let seq: Vec<i64> = if let Some((a, b)) = pages.split_once('-') {
            let ok = |s: &str| s.chars().all(|c| c.is_ascii_digit());
            if !ok(a) || !ok(b) {
                return Err(ImposeError(tf("err_range", &[("part", &part)])));
            }
            let a: i64 = if a.is_empty() { 1 } else { a.parse().unwrap_or(0) };
            let b: i64 = if b.is_empty() { n as i64 } else { b.parse().unwrap_or(0) };
            if b >= a { (a..=b).collect() } else { (b..=a).rev().collect() }
        } else if !pages.is_empty() && pages.chars().all(|c| c.is_ascii_digit()) {
            vec![pages.parse().unwrap_or(0)]
        } else {
            return Err(ImposeError(tf("err_range", &[("part", &part)])));
        };
        for p in seq {
            if p < 1 || p > n as i64 {
                return Err(ImposeError(tf("err_page_missing", &[("p", &p), ("n", &n)])));
            }
            out.push(((p - 1) as usize, turn));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("", 3).unwrap(), vec![0, 1, 2]);
        assert_eq!(parse_range("1-3, 5", 6).unwrap(), vec![0, 1, 2, 4]);
        assert_eq!(parse_range("4-2", 6).unwrap(), vec![3, 2, 1]);
        assert_eq!(parse_range("5-", 6).unwrap(), vec![4, 5]);
        assert_eq!(parse_range("-2", 6).unwrap(), vec![0, 1]);
        assert!(parse_range("7", 6).is_err());
        assert!(parse_range("x", 6).is_err());
        assert_eq!(parse_range("2@180, 1", 6).unwrap(), vec![1, 0]);
    }

    #[test]
    fn page_list_tidied() {
        assert_eq!(tidy_page_list("6,7", 3), ("6, 7".to_string(), 4, false));
        assert_eq!(tidy_page_list("6,", 2), ("6,".to_string(), 2, false));
        assert_eq!(tidy_page_list("1, 2", 4), ("1, 2".to_string(), 4, false));
        // Enter at the end applies the list, nothing is added
        assert_eq!(tidy_page_list("1-4, 7\n", 7), ("1-4, 7".to_string(), 6, true));
        // pasted lines
        assert_eq!(tidy_page_list("6,7,8,1\n2@180\n3@180", 0).0, "6, 7, 8, 1, 2@180, 3@180");
        assert_eq!(tidy_page_list("6,\n7", 0).0, "6, 7");
        let long = "6,7,8,1,6,7,8,1,5@180,4@180,3@180,2@180,5@180,4@180,3@180,2@180";
        let (t, _, _) = tidy_page_list(long, 0);
        assert_eq!(parse_range_turns(&t, 8).unwrap(), parse_range_turns(long, 8).unwrap());
    }

    #[test]
    fn ranges_with_turns() {
        assert_eq!(parse_range_turns("6,1, 2-3@180", 6).unwrap(), vec![(5, 0), (0, 0), (1, 180), (2, 180)]);
        assert_eq!(parse_range_turns("4@-180 5@0", 6).unwrap(), vec![(3, 180), (4, 0)]);
        assert!(parse_range_turns("2@90", 6).is_err());
        assert!(parse_range_turns("2@x", 6).is_err());
        assert!(parse_range_turns("@180", 6).is_err());
    }

    /// Cover, one spread, back cover, as exported from a layout program; `dir` = /Direction.
    fn spreads_pdf(dir: &str) -> Document {
        use lopdf::{dictionary, Object};
        let mut doc = Document::with_version("1.6");
        let pages = doc.new_object_id();
        let kids: Vec<Object> = [100, 200, 100]
            .iter()
            .map(|w| doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), (*w).into(), 150.into()] }).into())
            .collect();
        doc.objects.insert(pages, dictionary! { "Type" => "Pages", "Count" => 3, "Kids" => kids }.into());
        let prefs = doc.add_object(dictionary! { "Direction" => Object::Name(dir.into()) });
        let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages, "ViewerPreferences" => prefs });
        doc.trailer.set("Root", root);
        doc
    }

    #[test]
    fn right_to_left_spreads() {
        assert!(reads_right_to_left(&spreads_pdf("R2L")));
        assert!(!reads_right_to_left(&spreads_pdf("L2R")));
        let doc = spreads_pdf("R2L");
        let halves = |mode: &str, spine: &str| -> Vec<String> {
            let s = Settings { mode: mode.into(), spine: spine.into(), ..Settings::default() };
            let infos = analyze_for(&doc, &s).unwrap();
            assert!(infos.iter().enumerate().all(|(i, p)| p.index == i));
            infos.into_iter().map(|p| p.half).collect()
        };
        assert_eq!(halves("booklet", "left"), ["", "left", "right", ""]);
        assert_eq!(halves("booklet", "right"), ["", "right", "left", ""]);
        assert_eq!(halves("sequential", "right"), ["", "left", "right", ""]);
    }
}
