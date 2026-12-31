//! Creasing (bigovanie): where the crease lines of one product are, and finding them in a PDF.
//!
//! Positions are measured on the finished product (trim, upright): vertical creases from
//! the left edge, horizontal creases from the top edge, in mm.

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::analyze::PageInfo;
use crate::geom::{apply, compose, Matrix, Point, IDENTITY, MM};
use crate::pdf::{as_array, as_dict, as_name, deref, dict_get, inherited, num, page_ids, page_content};
use crate::settings::Settings;
use crate::spots::is_crease;

pub const PRESETS: [&str; 7] = ["off", "half", "z3", "c3", "custom", "pdf", "joins"];
pub const C_FOLD_INSET: f64 = 3.0;
pub const EDGE_MIN: f64 = 1.0;

/// "99; 198" or "99,5 198" → mm. A comma inside a number is a decimal comma.
pub fn parse_positions(text: &str) -> Result<Vec<f64>, String> {
    let mut out = vec![];
    for tok in text.split(|c: char| c == ';' || c.is_whitespace()) {
        let tok = tok.trim().trim_end_matches(',').replace(',', ".");
        if tok.is_empty() {
            continue;
        }
        out.push(tok.parse::<f64>().map_err(|_| tok.clone())?);
    }
    Ok(out)
}

pub fn fmt1(v: f64) -> String {
    let s = format!("{v:.1}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

pub fn format_positions(vals: &[f64]) -> String {
    vals.iter().map(|v| fmt1(*v).replace('.', ",")).collect::<Vec<_>>().join("; ")
}

pub fn preset_positions(preset: &str, l: f64) -> Vec<f64> {
    match preset {
        "half" => vec![l / 2.0],
        "z3" => vec![l / 3.0, 2.0 * l / 3.0],
        "c3" => {
            let a = (l + C_FOLD_INSET) / 3.0;
            vec![a, 2.0 * a]
        }
        _ => vec![],
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreaseSpec {
    pub vertical: bool,
    pub positions: Vec<f64>,
    pub rejected: Vec<f64>,
}

pub fn crease_spec(s: &Settings, w_pt: f64, h_pt: f64) -> Option<CreaseSpec> {
    let preset = s.crease.as_str();
    if preset.is_empty() || preset == "off" {
        return None;
    }
    // at the joins of the panels (pages joined into one product): across the joining direction
    let joins = preset == "joins";
    if joins && !crate::join::active(s) {
        return None;
    }
    let vertical = if joins { s.join_dir != "v" } else { s.crease_dir != "h" };
    let length = (if vertical { w_pt } else { h_pt }) / MM;
    let vals = if joins {
        let n = s.join.clamp(2, 4);
        (1..n).map(|k| length * k as f64 / n as f64).collect()
    } else if preset == "custom" || preset == "pdf" {
        parse_positions(&s.crease_pos).unwrap_or_default()
    } else {
        preset_positions(preset, length)
    };
    let ok: Vec<f64> = vals.iter().cloned().filter(|v| EDGE_MIN <= *v && *v <= length - EDGE_MIN).collect();
    let bad: Vec<f64> = vals.iter().cloned().filter(|v| !ok.contains(v)).collect();
    if ok.is_empty() && bad.is_empty() {
        return None;
    }
    Some(CreaseSpec { vertical, positions: ok, rejected: bad })
}

/// A crease moved with the mouse: half a millimeter steps, held by the middle of the product
/// within `pull` mm, never closer to an edge than creasing allows.
pub fn snap_position(v: f64, l: f64, pull: f64) -> f64 {
    if (v - l / 2.0).abs() < pull {
        return l / 2.0;
    }
    ((v * 2.0).round() / 2.0).clamp(EDGE_MIN, (l - EDGE_MIN).max(EDGE_MIN))
}

/// Positions set by hand → (preset, text of the positions). One crease in the middle is the
/// “in half” preset: it stays in the middle when the PDF changes.
pub fn from_hand(vals: &[f64], l: f64) -> (&'static str, String) {
    let mut v: Vec<f64> = vals.iter().cloned().filter(|x| (EDGE_MIN..=l - EDGE_MIN).contains(x)).collect();
    v.sort_by(|a, b| a.total_cmp(b));
    v.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    match v[..] {
        [] => ("off", String::new()),
        [m] if (m - l / 2.0).abs() < 1e-6 => ("half", String::new()),
        _ => ("custom", format_positions(&v)),
    }
}

/// Crease lines on the upright product (card coordinates, pt).
pub fn card_segments(spec: &CreaseSpec, w: f64, h: f64) -> Vec<(Point, Point)> {
    spec.positions
        .iter()
        .map(|v| {
            let p = v * MM;
            if spec.vertical { ((p, 0.0), (p, h)) } else { ((0.0, h - p), (w, h - p)) }
        })
        .collect()
}

// --------------------------------------------------------------------------
// Finding crease lines in a PDF page (spot color “Crease” and its aliases)

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Detected {
    pub vertical: Vec<f64>,
    pub horizontal: Vec<f64>,
    pub other: usize,
    pub spot: String,
}

impl Detected {
    pub fn found(&self) -> bool {
        !self.vertical.is_empty() || !self.horizontal.is_empty()
    }
    pub fn main_vertical(&self) -> bool {
        self.vertical.len() >= self.horizontal.len()
    }
}

fn cs_spot(doc: &Document, cs: &Object, res: Option<&Dictionary>, depth: u32) -> Option<String> {
    if depth > 4 {
        return None;
    }
    match deref(doc, cs) {
        Object::Name(n) => {
            let nm = String::from_utf8_lossy(n);
            if ["DeviceGray", "DeviceRGB", "DeviceCMYK", "Pattern"].contains(&nm.as_ref()) {
                return None;
            }
            let spaces = res.and_then(|r| dict_get(doc, r, b"ColorSpace")).and_then(|o| as_dict(doc, o))?;
            let v = spaces.get(n).ok()?;
            cs_spot(doc, v, res, depth + 1)
        }
        Object::Array(a) if !a.is_empty() => {
            let fam = as_name(doc, &a[0])?;
            if fam == "Separation" && a.len() > 1 {
                let nm = as_name(doc, &a[1])?;
                return is_crease(&nm).then_some(nm);
            }
            if fam == "DeviceN" && a.len() > 1 {
                for n in as_array(doc, &a[1])? {
                    if let Some(nm) = as_name(doc, n) {
                        if is_crease(&nm) {
                            return Some(nm);
                        }
                    }
                }
            }
            None
        }
        _ => None,
    }
}

#[derive(Default)]
struct WalkState {
    spot: Option<String>,
    found_spot: String,
    other: usize,
}

fn f(o: &Object) -> f64 {
    num(o).unwrap_or(0.0)
}

#[allow(clippy::too_many_arguments)]
fn walk(
    doc: &Document,
    data: &[u8],
    res: Option<&Dictionary>,
    mut ctm: Matrix,
    segs: &mut Vec<(Point, Point)>,
    state: &mut WalkState,
    depth: u32,
    seen: &mut Vec<ObjectId>,
) {
    if depth > 10 {
        return;
    }
    let Ok(content) = Content::decode(data) else { return };
    let mut stack: Vec<(Matrix, Option<String>)> = vec![];
    let mut spot = state.spot.clone();
    let mut path: Vec<(Point, Point)> = vec![];
    let (mut cur, mut start, mut curved): (Option<Point>, Option<Point>, bool) = (None, None, false);
    let xobjs = res.and_then(|r| dict_get(doc, r, b"XObject")).and_then(|o| as_dict(doc, o));
    for op in content.operations {
        let o = op.operator.as_str();
        let a = &op.operands;
        match o {
            "q" => stack.push((ctm, spot.clone())),
            "Q" => {
                if let Some((c, s)) = stack.pop() {
                    ctm = c;
                    spot = s;
                }
            }
            "cm" if a.len() == 6 => {
                let m = [f(&a[0]), f(&a[1]), f(&a[2]), f(&a[3]), f(&a[4]), f(&a[5])];
                ctm = compose(&m, &ctm);
            }
            "CS" if !a.is_empty() => spot = cs_spot(doc, &a[0], res, 0),
            "RG" | "G" | "K" => spot = None,
            "m" if a.len() == 2 => {
                cur = Some((f(&a[0]), f(&a[1])));
                start = cur;
            }
            "l" if a.len() == 2 && cur.is_some() => {
                let p = (f(&a[0]), f(&a[1]));
                let c = cur.unwrap();
                path.push((apply(&ctm, c.0, c.1), apply(&ctm, p.0, p.1)));
                cur = Some(p);
            }
            "c" | "v" | "y" if a.len() >= 2 => {
                curved = true;
                cur = Some((f(&a[a.len() - 2]), f(&a[a.len() - 1])));
            }
            "re" if a.len() == 4 => {
                let (x, y, w, h) = (f(&a[0]), f(&a[1]), f(&a[2]), f(&a[3]));
                let pts = [(x, y), (x + w, y), (x + w, y + h), (x, y + h), (x, y)];
                for k in 0..4 {
                    path.push((apply(&ctm, pts[k].0, pts[k].1), apply(&ctm, pts[k + 1].0, pts[k + 1].1)));
                }
                cur = Some((x, y));
                start = cur;
            }
            "h" if cur.is_some() && start.is_some() => {
                let (c, s) = (cur.unwrap(), start.unwrap());
                if c != s {
                    path.push((apply(&ctm, c.0, c.1), apply(&ctm, s.0, s.1)));
                }
                cur = start;
            }
            "S" | "s" | "B" | "B*" | "b" | "b*" | "f" | "F" | "f*" | "n" => {
                if matches!(o, "s" | "b" | "b*") {
                    if let (Some(c), Some(s)) = (cur, start) {
                        if c != s {
                            path.push((apply(&ctm, c.0, c.1), apply(&ctm, s.0, s.1)));
                        }
                    }
                }
                if matches!(o, "S" | "s" | "B" | "B*" | "b" | "b*") {
                    if let Some(sp) = &spot {
                        segs.append(&mut path);
                        state.found_spot = sp.clone();
                        if curved {
                            state.other += 1;
                        }
                    }
                }
                path.clear();
                cur = None;
                start = None;
                curved = false;
            }
            "Do" if !a.is_empty() => {
                let Object::Name(nm) = &a[0] else { continue };
                let Some(xo) = xobjs else { continue };
                let Ok(r) = xo.get(nm) else { continue };
                let Object::Reference(id) = r else { continue };
                if seen.contains(id) {
                    continue;
                }
                let Ok(Object::Stream(st)) = doc.get_object(*id) else { continue };
                if as_name(doc, st.dict.get(b"Subtype").unwrap_or(&Object::Null)).as_deref() != Some("Form") {
                    continue;
                }
                let sub = match st.dict.get(b"Matrix").ok().and_then(|m| as_array(doc, m)) {
                    Some(m) if m.len() == 6 => {
                        let mm = [f(&m[0]), f(&m[1]), f(&m[2]), f(&m[3]), f(&m[4]), f(&m[5])];
                        compose(&mm, &ctm)
                    }
                    _ => ctm,
                };
                let body = if st.dict.has(b"Filter") { st.decompressed_content().unwrap_or_default() } else { st.content.clone() };
                let sres = dict_get(doc, &st.dict, b"Resources").and_then(|o| as_dict(doc, o)).or(res);
                state.spot = spot.clone();
                seen.push(*id);
                walk(doc, &body, sres, sub, segs, state, depth + 1, seen);
                seen.pop();
            }
            _ => {}
        }
    }
}

/// Crease lines on the page `info`, measured on the upright product (0.1 mm).
pub fn detect(doc: &Document, info: &PageInfo, tol_mm: f64) -> Detected {
    let Some(pid) = page_ids(doc).get(info.pdf_page).cloned() else { return Detected::default() };
    let data = page_content(doc, pid).unwrap_or_default();
    let res = inherited(doc, pid, b"Resources").and_then(|o| as_dict(doc, o));
    let mut segs = vec![];
    let mut state = WalkState::default();
    walk(doc, &data, res, IDENTITY, &mut segs, &mut state, 0, &mut vec![]);
    let mut out = Detected { other: state.other, spot: state.found_spot, ..Default::default() };
    let (w, h) = (info.vis_w, info.vis_h);
    let tol = tol_mm * MM;
    let (mut v, mut hz) = (vec![], vec![]);
    for (p0, p1) in segs {
        let (x0, y0) = apply(&info.r, p0.0, p0.1);
        let (x1, y1) = apply(&info.r, p1.0, p1.1);
        if (x1 - x0).abs() <= tol && (y1 - y0).abs() > 2.0 * MM {
            let x = (x0 + x1) / 2.0;
            if EDGE_MIN * MM <= x && x <= w - EDGE_MIN * MM {
                v.push(x / MM);
            }
        } else if (y1 - y0).abs() <= tol && (x1 - x0).abs() > 2.0 * MM {
            let y = (y0 + y1) / 2.0;
            if EDGE_MIN * MM <= y && y <= h - EDGE_MIN * MM {
                hz.push((h - y) / MM);
            }
        } else if (x1 - x0).abs().max((y1 - y0).abs()) > 2.0 * MM {
            out.other += 1;
        }
    }
    out.vertical = cluster(v, tol_mm);
    out.horizontal = cluster(hz, tol_mm);
    out
}

/// First page (of the first few) with crease lines.
pub fn detect_any(doc: &Document, infos: &[PageInfo]) -> Detected {
    let mut best = Detected::default();
    for info in infos.iter().take(8) {
        let d = detect(doc, info, 0.3);
        if d.found() {
            return d;
        }
        best.other += d.other;
    }
    best
}

fn round1(v: f64) -> f64 {
    // Python's round(v, 1): round half to even on the decimal value
    let s = format!("{v:.1}");
    s.parse().unwrap_or(v)
}

fn cluster(mut vals: Vec<f64>, tol: f64) -> Vec<f64> {
    vals.sort_by(|a, b| a.total_cmp(b));
    let mut groups: Vec<Vec<f64>> = vec![];
    for v in vals {
        match groups.last_mut() {
            Some(g) if v - g[g.len() - 1] <= tol => g.push(v),
            _ => groups.push(vec![v]),
        }
    }
    groups.iter().map(|g| round1(g.iter().sum::<f64>() / g.len() as f64)).collect()
}

pub fn apply_detected(s: &mut Settings, det: &Detected) -> bool {
    if !det.found() {
        s.crease_pos.clear();
        return false;
    }
    s.crease_dir = if det.main_vertical() { "v".into() } else { "h".into() };
    s.crease_pos = format_positions(if det.main_vertical() { &det.vertical } else { &det.horizontal });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_positions() {
        assert_eq!(snap_position(104.2, 210.0, 1.5), 105.0);
        assert_eq!(snap_position(102.3, 210.0, 1.5), 102.5);
        assert_eq!(snap_position(-4.0, 210.0, 1.5), EDGE_MIN);
        assert_eq!(snap_position(230.0, 210.0, 1.5), 209.0);
        assert_eq!(from_hand(&[105.0], 210.0), ("half", String::new()));
        assert_eq!(from_hand(&[198.0, 99.5, 99.5], 297.0), ("custom", "99,5; 198".into()));
        assert_eq!(from_hand(&[400.0], 297.0), ("off", String::new()));
    }
}
