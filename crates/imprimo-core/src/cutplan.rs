//! Cutting plan for a guillotine: the order of the cuts of one sheet, the size to set on the
//! back gauge for each, and when to turn the pile. Plus a slip to print for the cutter.
//!
//! Sizes are in mm on the front side of the sheet, y down (as one looks at it).

use lopdf::{Dictionary, Document, Object, Stream};

use crate::fonts_uni::{text_width, UniFont};
use crate::geom::{mm, n, to_mm};
use crate::i18n::{t, tf};
use crate::pdf::{name, rect_obj};
use crate::render::latin1;
use crate::plan::{numbered, Plan};
use crate::settings::Settings;

const EPS: f64 = 0.05;

/// The edge of the sheet that lies against the back gauge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Edge {
    Top,
    Right,
    Bottom,
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum What {
    /// a margin of the sheet: the edge that falls off
    Trim(Edge),
    /// a strip of pieces comes off (its number from the last one, how many there are)
    Strip(usize, usize),
    Column(usize, usize),
    /// the space between two pieces
    Gap,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Turn {
    None,
    Quarter,
    Half,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cut {
    pub edge: Edge,
    pub set: f64, // mm from the back gauge to the knife
    pub what: What,
    pub turn: Turn,
    /// the edge against the gauge has just been cut
    pub fresh: bool,
    /// the columns start: the strips are piled up first (Some(true)) or cut one by one
    pub strips: Option<bool>,
    pub area: [f64; 4], // the piece before the cut: x0, y0, x1, y1
}

#[derive(Debug, Clone, Default)]
pub struct CutPlan {
    pub sheet: (f64, f64),
    pub xs: Vec<(f64, f64)>, // columns of pieces, left to right
    pub ys: Vec<(f64, f64)>, // rows, top to bottom
    pub cuts: Vec<Cut>,
    /// the strips may be piled up before the columns (the order of the pieces is the same)
    pub pile: bool,
    /// places without a piece: (column, row)
    pub holes: Vec<(usize, usize)>,
}

/// Modes whose sheet is cut into single pieces.
pub fn possible(s: &Settings) -> bool {
    matches!(s.mode.as_str(), "repeat" | "sequential" | "cutstack" | "gang")
}

/// The cutting plan of the plan's first sheet (all its sheets are cut alike).
pub fn cut_plan(p: &Plan, s: &Settings) -> Option<CutPlan> {
    if !possible(s) {
        return None;
    }
    let side = p.sides.iter().find(|sd| !sd.is_back)?;
    let (w, h) = (to_mm(p.sheet_w), to_mm(p.sheet_h));
    let ranges = |v: Vec<(f64, f64)>| -> Vec<(f64, f64)> {
        let mut v = v;
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        v.dedup_by(|a, b| (a.0 - b.0).abs() < EPS && (a.1 - b.1).abs() < EPS);
        v
    };
    let xs = ranges(side.items.iter().map(|i| (to_mm(i.trim[0]), to_mm(i.trim[2]))).collect());
    let ys = ranges(side.items.iter().map(|i| (h - to_mm(i.trim[3]), h - to_mm(i.trim[1]))).collect());
    // straight cuts from edge to edge need a regular grid
    let apart = |v: &[(f64, f64)]| v.windows(2).all(|q| q[1].0 > q[0].1 - EPS);
    if xs.is_empty() || ys.is_empty() || !apart(&xs) || !apart(&ys) {
        return None;
    }
    // stacks in order and jobs side by side would get mixed in a pile of strips
    let mut holes = vec![];
    for (r, y) in ys.iter().enumerate() {
        for (c, x) in xs.iter().enumerate() {
            let at = |i: &crate::plan::Item| (to_mm(i.trim[0]) - x.0).abs() < EPS && (h - to_mm(i.trim[3]) - y.0).abs() < EPS;
            if !side.items.iter().any(at) {
                holes.push((c, r));
            }
        }
    }
    // … and so would empty paper with the pieces
    let pile = matches!(s.mode.as_str(), "repeat" | "sequential") && !numbered(s) && holes.is_empty();
    let mut out = CutPlan { sheet: (w, h), xs: xs.clone(), ys: ys.clone(), cuts: vec![], pile, holes };
    let mut a = [0.0, 0.0, w, h];
    let mut at: Option<Edge> = None;
    let mut fresh = [false; 4]; // cut edges: top, right, bottom, left
    let mut add = |edge: Edge, knife: f64, what: What, strips: Option<bool>, a: &mut [f64; 4], at: &mut Option<Edge>| {
        let i = edge as usize;
        let turn = match *at {
            None => Turn::None,
            Some(e) => match (e as usize + 4 - i) % 4 {
                0 => Turn::None,
                2 => Turn::Half,
                _ => Turn::Quarter,
            },
        };
        let set = match edge {
            Edge::Top => knife - a[1],
            Edge::Bottom => a[3] - knife,
            Edge::Left => knife - a[0],
            Edge::Right => a[2] - knife,
        };
        out.cuts.push(Cut { edge, set, what, turn, fresh: fresh[i], strips, area: *a });
        a[match edge { Edge::Top => 3, Edge::Bottom => 1, Edge::Left => 2, Edge::Right => 0 }] = knife;
        fresh[(i + 2) % 4] = true;
        *at = Some(edge);
    };
    let (x0, x1) = (xs[0].0, xs[xs.len() - 1].1);
    let (y0, y1) = (ys[0].0, ys[ys.len() - 1].1);
    if h - y1 > EPS {
        add(Edge::Top, y1, What::Trim(Edge::Bottom), None, &mut a, &mut at);
    }
    if y0 > EPS {
        add(Edge::Bottom, y0, What::Trim(Edge::Top), None, &mut a, &mut at);
    }
    if w - x1 > EPS {
        add(Edge::Left, x1, What::Trim(Edge::Right), None, &mut a, &mut at);
    }
    if x0 > EPS {
        add(Edge::Right, x0, What::Trim(Edge::Left), None, &mut a, &mut at);
    }
    let r = ys.len();
    for k in (1..r).rev() {
        // no needless turn when the pile already lies the right way
        let up = at == Some(Edge::Bottom);
        let (edge, first, second) = if up { (Edge::Bottom, ys[r - 1 - k].1, ys[r - k].0) } else { (Edge::Top, ys[k].0, ys[k - 1].1) };
        add(edge, first, What::Strip(r - k, r), None, &mut a, &mut at);
        if (first - second).abs() > EPS {
            add(edge, second, What::Gap, None, &mut a, &mut at);
        }
    }
    let c = xs.len();
    for k in (1..c).rev() {
        let strips = (k == c - 1 && r > 1).then_some(pile);
        let back = at == Some(Edge::Right);
        let (edge, first, second) = if back { (Edge::Right, xs[c - 1 - k].1, xs[c - k].0) } else { (Edge::Left, xs[k].0, xs[k - 1].1) };
        add(edge, first, What::Column(c - k, c), strips, &mut a, &mut at);
        if (first - second).abs() > EPS {
            add(edge, second, What::Gap, None, &mut a, &mut at);
        }
    }
    Some(out)
}

fn edge_name(e: Edge) -> String {
    t(["cut_edge_top", "cut_edge_right", "cut_edge_bottom", "cut_edge_left"][e as usize])
}

/// 12,5 / 12.5: one decimal place, in the language of the app.
pub fn size_text(v: f64) -> String {
    let x = format!("{:.1}", v);
    if crate::i18n::decimal_comma() { x.replace('.', ",") } else { x }
}

impl Cut {
    pub fn what_text(&self) -> String {
        match self.what {
            What::Trim(e) => t(["cut_trim_top", "cut_trim_right", "cut_trim_bottom", "cut_trim_left"][e as usize]),
            What::Strip(a, b) => tf("cut_strip", &[("a", &a), ("b", &b)]),
            What::Column(a, b) => tf("cut_column", &[("a", &a), ("b", &b)]),
            What::Gap => t("cut_gap"),
        }
    }

    /// What to do with the pile before this cut, empty when it stays as it lies.
    pub fn turn_text(&self, first: bool, rows: usize) -> String {
        let e = edge_name(self.edge);
        let turn = if first {
            tf("cut_first", &[("edge", &e)])
        } else {
            match self.turn {
                Turn::None => String::new(),
                Turn::Quarter => tf("cut_turn_90", &[("edge", &e)]),
                Turn::Half if self.fresh => tf("cut_turn_180_fresh", &[("edge", &e)]),
                Turn::Half => tf("cut_turn_180", &[("edge", &e)]),
            }
        };
        let strips = match self.strips {
            Some(true) => tf("cut_pile", &[("n", &rows)]),
            Some(false) => tf("cut_one_by_one", &[("n", &rows)]),
            None => return turn,
        };
        format!("{strips} {turn}").trim().to_string()
    }

    /// The cut's place on the whole sheet (mm).
    pub fn place(&self) -> f64 {
        match self.edge {
            Edge::Top => self.area[1] + self.set,
            Edge::Bottom => self.area[3] - self.set,
            Edge::Left => self.area[0] + self.set,
            Edge::Right => self.area[2] - self.set,
        }
    }

    pub fn is_waste(&self) -> bool {
        matches!(self.what, What::Trim(_) | What::Gap)
    }
}

impl CutPlan {
    /// "3 piles of 168" (sheets = the print run)
    pub fn result_text(&self, sheets: usize) -> String {
        let (piles, each) = if self.pile { (self.xs.len(), self.ys.len() * sheets) } else { (self.xs.len() * self.ys.len() - self.holes.len(), sheets) };
        let text = tf("cut_result", &[("n", &piles), ("k", &each)]);
        if self.holes.is_empty() { text } else { format!("{text} · {}", tf("cut_empty", &[("n", &self.holes.len())])) }
    }

    /// The knife is set this often: a cut repeated for every strip counts once.
    pub fn len(&self) -> usize {
        self.cuts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cuts.is_empty()
    }

    /// The pile on the table of the cutter for cut `i`, seen from above with the back gauge
    /// at the top, as an SVG (no texts).
    pub fn svg(&self, i: usize) -> String {
        let Some(c) = self.cuts.get(i) else { return String::new() };
        let [x0, y0, x1, y1] = c.area;
        let (w, h) = (x1 - x0, y1 - y0);
        let side = matches!(c.edge, Edge::Left | Edge::Right);
        let (vw, vh) = if side { (h, w) } else { (w, h) };
        let big = self.sheet.0.max(self.sheet.1);
        let u = big / 100.0; // line widths follow the sheet
        let map = |r: [f64; 4]| -> [f64; 4] {
            // x, y, width, height in the view
            let (rw, rh) = (r[2] - r[0], r[3] - r[1]);
            match c.edge {
                Edge::Top => [r[0] - x0, r[1] - y0, rw, rh],
                Edge::Bottom => [x1 - r[2], y1 - r[3], rw, rh],
                Edge::Left => [y1 - r[3], r[0] - x0, rh, rw],
                Edge::Right => [r[1] - y0, x1 - r[2], rh, rw],
            }
        };
        let rect = |r: [f64; 4], more: &str| format!("<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" {more}/>", r[0], r[1], r[2], r[3]);
        let (tw, th) = (big + 10.0 * u, big + 8.0 * u);
        let (ox, oy) = ((tw - vw) / 2.0, 3.0 * u);
        let mut b = format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {tw:.2} {th:.2}\" width=\"{:.0}\" height=\"{:.0}\">", tw * 1200.0 / th, 1200.0);
        b += &rect([0.0, 0.0, tw, oy], "fill=\"#5a5a66\"");
        b += &format!("<g transform=\"translate({ox:.2} {oy:.2})\">");
        b += &rect([0.0, 0.0, vw, vh], &format!("fill=\"#fdfdfe\" stroke=\"#a9a9b6\" stroke-width=\"{:.2}\"", 0.25 * u));
        for (row, (ya, yb)) in self.ys.iter().enumerate() {
            for (col, (xa, xb)) in self.xs.iter().enumerate() {
                if self.holes.contains(&(col, row)) || *xa < x0 - EPS || *ya < y0 - EPS || *xb > x1 + EPS || *yb > y1 + EPS {
                    continue;
                }
                b += &rect(map([*xa, *ya, *xb, *yb]), &format!("fill=\"#d9d8ff\" stroke=\"#8f8dff\" stroke-width=\"{:.2}\"", 0.25 * u));
                // a mark in the bottom left corner shows how the pile is turned
                let k = (xb - xa).min(yb - ya) * 0.22;
                b += &rect(map([xa + k * 0.6, yb - k * 1.6, xa + k * 1.6, yb - k * 0.6]), "fill=\"#8f8dff\"");
            }
        }
        b += &rect([0.0, c.set, vw, vh - c.set], "fill=\"#ff5a76\" fill-opacity=\"0.3\"");
        b += "</g>";
        let y = oy + c.set;
        b += &format!("<path d=\"M{:.2} {y:.2}H{:.2}\" stroke=\"#ff5a76\" stroke-width=\"{:.2}\"/>", 0.5 * u, tw - 0.5 * u, 0.6 * u);
        // the size from the gauge to the knife
        let dx = ox - 2.2 * u;
        b += &format!(
            "<path d=\"M{dx:.2} {oy:.2}V{y:.2}M{:.2} {oy:.2}H{:.2}M{:.2} {y:.2}H{:.2}\" stroke=\"#8f8dff\" stroke-width=\"{:.2}\" fill=\"none\"/>",
            dx - u, dx + u, dx - u, dx + u, 0.35 * u
        );
        b + "</svg>"
    }

    /// The slip for the cutter: an A4 PDF with the sheet, the numbered cuts and the sizes.
    pub fn slip(&self, title: &str, info: &[String]) -> Result<Document, String> {
        let mut doc = Document::with_version("1.6");
        let mut font = UniFont::new(&mut doc);
        let pages_id = doc.new_object_id();
        let (pw, ph) = (mm(210.0), mm(297.0));
        let (left, right) = (mm(18.0), pw - mm(18.0));
        let mut kids = vec![];
        let mut pages: Vec<Vec<String>> = vec![vec!["0 0 0 1 k 0 0 0 1 K".into()]];
        let mut text = |ops: &mut Vec<String>, x: f64, y: f64, size: f64, s: &str| {
            ops.push(format!("BT /F1 {} Tf {} {} Td <{}> Tj ET", n(size), n(x), n(y), font.encode(s)));
        };
        let fit = |s: &str, size: f64, w: f64| -> String {
            if text_width(s, size) <= w {
                return s.to_string();
            }
            let mut v: Vec<char> = s.chars().collect();
            while !v.is_empty() && text_width(&(v.iter().collect::<String>() + "…"), size) > w {
                v.pop();
            }
            v.iter().collect::<String>() + "…"
        };
        let mut y = ph - mm(20.0);
        let ops = &mut pages[0];
        text(ops, left, y, 18.0, &t("cut_slip_title"));
        y -= 18.0;
        text(ops, left, y, 11.0, &fit(title, 11.0, right - left));
        for l in info {
            y -= 14.0;
            text(ops, left, y, 10.0, &fit(l, 10.0, right - left));
        }
        // the sheet with the cuts, numbered at their ends
        let (box_w, box_h) = (mm(120.0), mm(92.0));
        let k = (box_w / self.sheet.0).min(box_h / self.sheet.1);
        let (gw, gh) = (self.sheet.0 * k, self.sheet.1 * k);
        let (gx, gy) = ((pw - gw) / 2.0, y - 26.0 - gh);
        ops.push(format!("0.5 w {} {} {} {} re S", n(gx), n(gy), n(gw), n(gh)));
        ops.push("0 0 0 0.1 k".into());
        for (row, (ya, yb)) in self.ys.iter().enumerate() {
            for (col, (xa, xb)) in self.xs.iter().enumerate() {
                if self.holes.contains(&(col, row)) {
                    continue;
                }
                ops.push(format!("{} {} {} {} re f", n(gx + xa * k), n(gy + gh - yb * k), n((xb - xa) * k), n((yb - ya) * k)));
            }
        }
        ops.push("0 0 0 1 k 0.6 w".into());
        let mut last: [Option<f64>; 2] = [None, None];
        for (i, c) in self.cuts.iter().enumerate() {
            let no = (i + 1).to_string();
            let half = text_width(&no, 7.0) / 2.0;
            let p = c.place();
            let across = matches!(c.edge, Edge::Top | Edge::Bottom);
            // two cuts of a narrow gap: the second number goes to the other end
            let at = if across { gy + gh - p * k } else { gx + p * k };
            let j = across as usize;
            let far = last[j].is_some_and(|v| (v - at).abs() < 9.0);
            last[j] = if far { None } else { Some(at) };
            if across {
                ops.push(format!("{} {} m {} {} l S", n(gx - 6.0), n(at), n(gx + gw + 6.0), n(at)));
                let x = if far { gx + gw + 9.0 } else { gx - 9.0 - 2.0 * half };
                text(ops, x, at - 2.5, 7.0, &no);
            } else {
                ops.push(format!("{} {} m {} {} l S", n(at), n(gy - 6.0), n(at), n(gy + gh + 6.0)));
                text(ops, at - half, if far { gy - 14.0 } else { gy + gh + 9.0 }, 7.0, &no);
            }
        }
        y = gy - 34.0;
        let head = |ops: &mut Vec<String>, y: &mut f64, text: &mut dyn FnMut(&mut Vec<String>, f64, f64, f64, &str)| {
            text(ops, left, *y, 9.0, &t("cut_col_no"));
            text(ops, left + 34.0, *y, 9.0, &t("cut_col_what"));
            let l = t("cut_col_size");
            text(ops, right - text_width(&l, 9.0), *y, 9.0, &l);
            *y -= 5.0;
            ops.push(format!("0.8 w {} {} m {} {} l S 0.3 w", n(left), n(*y), n(right), n(*y)));
        };
        head(pages.last_mut().unwrap(), &mut y, &mut text);
        for (i, c) in self.cuts.iter().enumerate() {
            let turn = c.turn_text(i == 0, self.ys.len());
            // the instruction wraps over the width of the table
            let mut lines: Vec<String> = vec![];
            for w in turn.split_whitespace() {
                match lines.last_mut() {
                    Some(l) if text_width(&format!("{l} {w}"), 10.0) <= right - left - 34.0 => *l = format!("{l} {w}"),
                    _ => lines.push(w.to_string()),
                }
            }
            let need = 20.0 + 14.0 * lines.len() as f64;
            if y - need < mm(16.0) {
                pages.push(vec!["0 0 0 1 k 0 0 0 1 K".into()]);
                y = ph - mm(20.0);
                head(pages.last_mut().unwrap(), &mut y, &mut text);
            }
            let ops = pages.last_mut().unwrap();
            if !lines.is_empty() {
                ops.push(format!("0 0 0 0.12 k {} {} {} {} re f 0 0 0 1 k", n(left), n(y - 14.0 * lines.len() as f64 - 4.0), n(right - left), n(14.0 * lines.len() as f64 + 4.0)));
                for l in &lines {
                    y -= 14.0;
                    text(ops, left + 34.0, y, 10.0, l);
                }
                y -= 4.0;
            }
            y -= 15.0;
            text(ops, left, y, 11.0, &(i + 1).to_string());
            text(ops, left + 34.0, y, 11.0, &c.what_text());
            let v = size_text(c.set);
            text(ops, right - text_width(&v, 13.0), y, 13.0, &v);
            y -= 5.0;
            ops.push(format!("{} {} m {} {} l S", n(left), n(y), n(right), n(y)));
        }
        let font_id = font.id;
        for ops in pages {
            let content = doc.add_object(Stream::new(Dictionary::new(), latin1(&ops.join("\n"))));
            let mut fd = Dictionary::new();
            fd.set("F1", Object::Reference(font_id));
            let mut res = Dictionary::new();
            res.set("Font", Object::Dictionary(fd));
            let mut page = Dictionary::new();
            page.set("Type", name("Page"));
            page.set("Parent", Object::Reference(pages_id));
            page.set("MediaBox", rect_obj(&[0.0, 0.0, pw, ph]));
            page.set("Resources", Object::Dictionary(res));
            page.set("Contents", Object::Reference(content));
            kids.push(Object::Reference(doc.add_object(page)));
        }
        font.finish(&mut doc)?;
        let mut d = Dictionary::new();
        d.set("Type", name("Pages"));
        d.set("Count", Object::Integer(kids.len() as i64));
        d.set("Kids", Object::Array(kids));
        doc.objects.insert(pages_id, Object::Dictionary(d));
        let mut cat = Dictionary::new();
        cat.set("Type", name("Catalog"));
        cat.set("Pages", Object::Reference(pages_id));
        let cat = doc.add_object(cat);
        doc.trailer.set("Root", Object::Reference(cat));
        Ok(doc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::PageInfo;
    use crate::plan::build_plan;

    fn plan(mode: &str, gutter: f64) -> CutPlan {
        let mut s = Settings { mode: mode.into(), margin: 5.0, bleed: 0.0, ..Default::default() };
        s.gutter_x = gutter;
        s.gutter_y = gutter;
        s.orientation = "portrait".into();
        let info = PageInfo::blank(mm(90.0), mm(50.0));
        let p = build_plan(&[info], &s, None).unwrap();
        cut_plan(&p, &s).unwrap()
    }

    /// Cut a sheet as the plan says and look at what is left: every cut must follow an edge
    /// of the pieces and the last piece must have its finished size.
    fn check(c: &CutPlan) {
        let mut a = [0.0, 0.0, c.sheet.0, c.sheet.1];
        for q in &c.cuts {
            assert!(q.area.iter().zip(a).all(|(p, q)| (p - q).abs() < 0.001), "{q:?}");
            assert!(q.set > 0.0);
            let p = q.place();
            let across = matches!(q.edge, Edge::Top | Edge::Bottom);
            let v = if across { &c.ys } else { &c.xs };
            assert!(v.iter().any(|r| (r.0 - p).abs() < 0.01 || (r.1 - p).abs() < 0.01), "{q:?}");
            a[match q.edge { Edge::Top => 3, Edge::Bottom => 1, Edge::Left => 2, Edge::Right => 0 }] = p;
        }
        assert!((a[2] - a[0] - (c.xs[0].1 - c.xs[0].0)).abs() < 0.01);
        assert!((a[3] - a[1] - (c.ys[0].1 - c.ys[0].0)).abs() < 0.01);
    }

    #[test]
    fn cards_on_sra3() {
        let c = plan("repeat", 0.0);
        check(&c);
        assert_eq!(c.len(), 4 + c.xs.len() - 1 + c.ys.len() - 1);
        assert_eq!(c.cuts[1].turn, Turn::Half);
        assert!(c.cuts[1].fresh && c.pile);
        // with a gap every inner cut is doubled
        let g = plan("repeat", 4.0);
        check(&g);
        assert_eq!(g.len(), 4 + 2 * (g.xs.len() - 1) + 2 * (g.ys.len() - 1));
        // stacks in order must not be piled up
        let s = plan("cutstack", 0.0);
        check(&s);
        assert!(!s.pile && s.cuts.iter().any(|q| q.strips == Some(false)));
    }

    #[test]
    fn empty_places_are_not_piled_up() {
        let mut s = Settings { mode: "repeat".into(), margin: 5.0, bleed: 0.0, orientation: "portrait".into(), ..Default::default() };
        let info = PageInfo::blank(mm(90.0), mm(50.0));
        let full = build_plan(&[info.clone()], &s, None).unwrap();
        s.skip = crate::plan::skip_text(&[1], full.cols, full.rows);
        let c = cut_plan(&build_plan(&[info.clone()], &s, None).unwrap(), &s).unwrap();
        check(&c);
        assert!(!c.pile && c.holes == [(1, 0)]);
        // a whole row left out comes off as waste
        s.skip = crate::plan::skip_text(&(full.cols..2 * full.cols).collect::<Vec<_>>(), full.cols, full.rows);
        let c = cut_plan(&build_plan(&[info], &s, None).unwrap(), &s).unwrap();
        check(&c);
        assert!(c.pile && c.holes.is_empty() && c.ys.len() == full.rows - 1 && c.cuts.iter().any(|q| q.what == What::Gap));
    }

    #[test]
    fn slip_is_a_pdf_with_our_letters() {
        let c = plan("repeat", 4.0);
        let mut d = c.slip("vizitky_ľščťž.pdf", &["90 × 50 mm".into()]).unwrap();
        let mut b = vec![];
        d.save_to(&mut b).unwrap();
        let d = Document::load_mem(&b).unwrap();
        assert!(!d.get_pages().is_empty());
        assert!(d.extract_text(&[1]).unwrap_or_default().contains("ľščťž"));
        assert!(c.svg(0).starts_with("<svg") && c.svg(99).is_empty());
    }
}
