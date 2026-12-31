//! Imposition plan: which page goes where on which sheet side, in every mode
//! (repeat / sequential / cutstack / booklet / signatures / tile / gang).

use crate::analyze::{fmt_g, parse_range_turns, PageInfo};
use crate::crease::{card_segments, crease_spec};
use crate::geom::*;
use crate::i18n::{t, tf};
use crate::settings::Settings;
use crate::signatures::{scheme, split, SIZES};
use crate::ImposeError;

#[derive(Debug, Clone, Copy)]
pub struct Cell {
    pub x: f64, // lower-left corner of the trim on the sheet (after rotation)
    pub y: f64,
    pub rot: i32,
    pub w: f64, // cell size before rotation (page trim)
    pub h: f64,
    pub dx: f64, // content shift (creep)
    pub sx: f64, // content width (creep by scaling), 1 = as it is
}

impl Cell {
    pub fn new(x: f64, y: f64, rot: i32, w: f64, h: f64) -> Cell {
        Cell { x, y, rot, w, h, dx: 0.0, sx: 1.0 }
    }
    pub fn size(&self) -> (f64, f64) {
        if self.rot == 90 || self.rot == 270 { (self.h, self.w) } else { (self.w, self.h) }
    }
    pub fn rect(&self) -> Rect {
        let (cw, ch) = self.size();
        [self.x, self.y, self.x + cw, self.y + ch]
    }
    pub fn matrix(&self) -> Matrix {
        let m = compose(&card_rotation(self.rot, self.w, self.h), &[self.sx, 0.0, 0.0, 1.0, 0.0, 0.0]);
        compose(&m, &translate(self.x + self.dx, self.y))
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    pub page: Option<usize>, // source page index or None (blank)
    pub matrix: Matrix,      // card → sheet
    pub clip: Rect,          // trim + allowed bleed on the sheet
    pub trim: Rect,
    pub w: f64,
    pub h: f64,
    pub no: Option<usize>, // booklet / signatures: page number in the finished book
}

impl Item {
    /// The front of this product → the sheet: on the back of a sheet the product is seen from
    /// behind (creases are measured on its front).
    pub fn front_matrix(&self, is_back: bool, back_flip: &str) -> Matrix {
        if !is_back {
            return self.matrix;
        }
        compose(&turned_over(back_flip, self.w, self.h), &self.matrix)
    }
}

/// A product turned over, like a book page or a calendar sheet.
fn turned_over(back_flip: &str, w: f64, h: f64) -> Matrix {
    if back_flip == FLIP_BOOK { [-1.0, 0.0, 0.0, 1.0, w, 0.0] } else { [1.0, 0.0, 0.0, -1.0, 0.0, h] }
}

pub type Seg = (Point, Point);

#[derive(Debug, Clone)]
pub struct Side {
    pub sheet_no: usize,
    pub is_back: bool,
    pub items: Vec<Item>,
    pub block: Rect,
    pub cuts_x: Vec<f64>,
    pub cuts_y: Vec<f64>,
    pub folds_x: Vec<f64>,
    pub folds_y: Vec<f64>,
    pub crease_segs: Vec<Seg>,
    pub tile: Option<(usize, usize, usize, usize)>, // poster piece: (row, column, rows, columns)
    pub spine_x: Vec<f64>,
    pub fold_nums: Vec<(char, f64, usize)>,
    pub collation: Option<Rect>,
    pub note: String,
}

impl Side {
    fn new(sheet_no: usize, is_back: bool, items: Vec<Item>, block: Rect, cuts: (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>), creases: Vec<Seg>) -> Side {
        Side {
            sheet_no,
            is_back,
            items,
            block,
            cuts_x: cuts.0,
            cuts_y: cuts.1,
            folds_x: cuts.2,
            folds_y: cuts.3,
            crease_segs: creases,
            tile: None,
            spine_x: vec![],
            fold_nums: vec![],
            collation: None,
            note: String::new(),
        }
    }
    pub fn creases_x(&self) -> Vec<f64> {
        uniq(self.crease_segs.iter().filter(|(a, b)| (a.0 - b.0).abs() < EPS).map(|(a, _)| a.0), &[])
    }
    pub fn creases_y(&self) -> Vec<f64> {
        uniq(self.crease_segs.iter().filter(|(a, b)| (a.1 - b.1).abs() < EPS).map(|(a, _)| a.1), &[])
    }
}

#[derive(Debug, Clone)]
pub struct GangJob {
    pub name: String,
    pub pages: Vec<usize>, // [front] or [front, back] – page indices in the merged source
    pub qty: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub sheet_w: f64,
    pub sheet_h: f64,
    pub sides: Vec<Side>,
    pub n_sheets: usize,
    pub per_sheet: usize,
    pub page_w: f64,
    pub page_h: f64,
    pub cols: usize,
    pub rows: usize,
    pub rot: i32,
    pub blanks: usize,
    pub warnings: Vec<String>,
    pub cap: Option<(usize, usize)>,
    pub gutter: (f64, f64),
    pub margin: f64,
    pub gang: Vec<(String, usize, usize, usize)>, // (name, qty, slots, made)
    pub gang_owner: Vec<usize>,
    pub area_used: f64,
    pub pages: usize,
    pub signatures: Vec<usize>,
    /// grid modes: every place of the front and of the back of a sheet, row by row, and the
    /// ones left empty (the items are only on the others)
    pub places: [Vec<Rect>; 2],
    pub skipped: Vec<usize>,
}

impl Plan {
    #[allow(clippy::too_many_arguments)]
    fn new(sw: f64, sh: f64, sides: Vec<Side>, n_sheets: usize, per_sheet: usize, pw: f64, ph: f64, cols: usize, rows: usize, rot: i32) -> Plan {
        Plan { sheet_w: sw, sheet_h: sh, sides, n_sheets, per_sheet, page_w: pw, page_h: ph, cols, rows, rot, ..Default::default() }
    }

    pub fn utilization(&self) -> f64 {
        if self.area_used > 0.0 {
            return self.area_used / (self.n_sheets as f64 * self.sheet_w * self.sheet_h);
        }
        self.per_sheet as f64 * self.page_w * self.page_h / (self.sheet_w * self.sheet_h)
    }

    pub fn summary(&self, s: &Settings) -> String {
        let core = match s.mode.as_str() {
            "booklet" => tf("sum_booklet", &[("n", &(self.n_sheets * 4))]),
            "signatures" => tf("sum_signatures", &[("n", &self.pages), ("k", &(self.per_sheet * 2))]),
            "tile" => tf("sum_tile", &[("c", &self.cols), ("r", &self.rows), ("pct", &fmt_g(s.tile_scale))]),
            "gang" => tf("sum_gang", &[("n", &self.gang.len()), ("N", &self.per_sheet)]),
            _ => {
                let less = if self.skipped.is_empty() { String::new() } else { format!("-{}", self.skipped.len()) };
                let mut c = format!("{}x{}{less}={}", self.cols, self.rows, self.per_sheet);
                if self.rot != 0 {
                    c += &format!(" rot {}", self.rot);
                }
                c
            }
        };
        format!(
            "{core} | {:.0}x{:.0} mm | {} {:.0}x{:.0} mm",
            to_mm(self.page_w),
            to_mm(self.page_h),
            t("sum_sheet"),
            to_mm(self.sheet_w),
            to_mm(self.sheet_h)
        )
    }
}

/// Bleed on each side of a cell; a neighbor closer than 2× bleed splits the gap.
fn side_bleeds(i: usize, rects: &[Rect], bleed: f64) -> (f64, f64, f64, f64) {
    let [x0, y0, x1, y1] = rects[i];
    let (mut l, mut b, mut r, mut t) = (bleed, bleed, bleed, bleed);
    for (j, o) in rects.iter().enumerate() {
        if j == i {
            continue;
        }
        let [ox0, oy0, ox1, oy1] = *o;
        if y1.min(oy1) - y0.max(oy0) > EPS {
            let g = ox0 - x1;
            if -EPS <= g && g < 2.0 * bleed {
                r = r.min(g.max(0.0) / 2.0);
            }
            let g = x0 - ox1;
            if -EPS <= g && g < 2.0 * bleed {
                l = l.min(g.max(0.0) / 2.0);
            }
        }
        if x1.min(ox1) - x0.max(ox0) > EPS {
            let g = oy0 - y1;
            if -EPS <= g && g < 2.0 * bleed {
                t = t.min(g.max(0.0) / 2.0);
            }
            let g = y0 - oy1;
            if -EPS <= g && g < 2.0 * bleed {
                b = b.min(g.max(0.0) / 2.0);
            }
        }
    }
    (l, b, r, t)
}

pub const STRETCH_BAND: f64 = 0.5;

/// Generated bleed: [(M, strip)] in upright page coordinates for the sides where the page
/// has less bleed than `bleed` (pt). M maps the page onto itself (mirror / stretch).
pub fn bleed_patches(info: &PageInfo, bleed: f64, method: &str) -> Vec<(Matrix, Rect)> {
    if !(method == "mirror" || method == "stretch") || bleed <= EPS {
        return vec![];
    }
    let (w, h, b) = (info.vis_w, info.vis_h, bleed);
    let [lx0, ly0, lx1, ly1] = map_rect(&info.r, &info.limit);
    let short = |k: char| match k {
        'l' => -lx0 < b - EPS,
        'r' => lx1 - w < b - EPS,
        'b' => -ly0 < b - EPS,
        't' => ly1 - h < b - EPS,
        _ => false,
    };
    if !['l', 'r', 'b', 't'].iter().any(|k| short(*k)) {
        return vec![];
    }
    let (fx, fy): (Box<dyn Fn(char) -> (f64, f64)>, Box<dyn Fn(char) -> (f64, f64)>) = if method == "mirror" {
        (
            Box::new(move |k| match k { 'l' => (-1.0, 0.0), 'r' => (-1.0, 2.0 * w), _ => (1.0, 0.0) }),
            Box::new(move |k| match k { 'b' => (-1.0, 0.0), 't' => (-1.0, 2.0 * h), _ => (1.0, 0.0) }),
        )
    } else {
        let e = mm(STRETCH_BAND).min(w / 4.0).min(h / 4.0);
        let k = b / e;
        (
            Box::new(move |c| match c { 'l' => (k, -b), 'r' => (k, w - (w - e) * k), _ => (1.0, 0.0) }),
            Box::new(move |c| match c { 'b' => (k, -b), 't' => (k, h - (h - e) * k), _ => (1.0, 0.0) }),
        )
    };
    let o = 0.5;
    let xs = |k: char| match k { 'l' => (-b, o), 'r' => (w - o, w + b), _ => (0.0, w) };
    let ys = |k: char| match k { 'b' => (-b, o), 't' => (h - o, h + b), _ => (0.0, h) };
    let mut out = vec![];
    for sx in ['l', ' ', 'r'] {
        for sy in ['b', ' ', 't'] {
            if sx == ' ' && sy == ' ' {
                continue;
            }
            if !((sx != ' ' && short(sx)) || (sy != ' ' && short(sy))) {
                continue;
            }
            let (ax, ex) = fx(sx);
            let (ay, ey) = fy(sy);
            out.push(([ax, 0.0, 0.0, ay, ex, ey], [xs(sx).0, ys(sy).0, xs(sx).1, ys(sy).1]));
        }
    }
    out
}

pub const FLIP_BOOK: &str = "book";

/// Front of the sheet → its back, as the sheet is turned over.
fn back_matrix(s: &Settings, sw: f64, sh: f64) -> Matrix {
    let mirror_x = (s.duplex_flip == "long") == (sw <= sh);
    if mirror_x { [-1.0, 0.0, 0.0, 1.0, sw, 0.0] } else { [1.0, 0.0, 0.0, -1.0, 0.0, sh] }
}

/// `Settings::skip` → the places left empty in this layout (from 0), and whether it was made
/// for another one.
pub fn parse_skip(text: &str, cols: usize, rows: usize) -> (Vec<usize>, bool) {
    let (grid, list) = text.split_once(':').unwrap_or(("", text));
    let mut v: Vec<usize> = list.split([',', ';', ' ']).filter_map(|x| x.trim().parse::<usize>().ok()).filter(|k| (1..=cols * rows).contains(k)).map(|k| k - 1).collect();
    if !grid.is_empty() && grid.trim() != format!("{cols}x{rows}") {
        return (vec![], !v.is_empty() || !list.trim().is_empty());
    }
    v.sort();
    v.dedup();
    (v, false)
}

/// The other way round.
pub fn skip_text(places: &[usize], cols: usize, rows: usize) -> String {
    if places.is_empty() {
        return String::new();
    }
    format!("{cols}x{rows}:{}", places.iter().map(|k| (k + 1).to_string()).collect::<Vec<_>>().join(","))
}

type Entry = (Cell, Option<usize>, Option<usize>);

#[allow(clippy::too_many_arguments)]
fn sheet_sides(sheet_no: usize, entries: &[Entry], sw: f64, sh: f64, s: &Settings, bleed: f64, duplex: bool, back_flip: &str, folds_x: &[f64], folds_y: &[f64]) -> Vec<Side> {
    let rects: Vec<Rect> = entries.iter().map(|e| e.0.rect()).collect();
    let block = [
        rects.iter().map(|r| r[0]).fold(f64::INFINITY, f64::min),
        rects.iter().map(|r| r[1]).fold(f64::INFINITY, f64::min),
        rects.iter().map(|r| r[2]).fold(f64::NEG_INFINITY, f64::max),
        rects.iter().map(|r| r[3]).fold(f64::NEG_INFINITY, f64::max),
    ];
    let cuts_x = uniq(rects.iter().flat_map(|r| [r[0], r[2]]), folds_x);
    let cuts_y = uniq(rects.iter().flat_map(|r| [r[1], r[3]]), folds_y);

    let (mut front, mut back) = (vec![], vec![]);
    let m = back_matrix(s, sw, sh);
    let mirror_x = m[0] < 0.0;

    let mut creases = vec![];
    for (i, (cell, fp, bp)) in entries.iter().enumerate() {
        let rect = rects[i];
        let (l, b, r, t) = side_bleeds(i, &rects, bleed);
        let clip = [rect[0] - l, rect[1] - b, rect[2] + r, rect[3] + t];
        let p = cell.matrix();
        front.push(Item { page: *fp, matrix: p, clip, trim: rect, w: cell.w, h: cell.h, no: None });
        if s.mode != "booklet" && s.mode != "signatures" && fp.is_some() {
            if let Some(spec) = crease_spec(s, cell.w, cell.h) {
                for (a, bb) in card_segments(&spec, cell.w, cell.h) {
                    creases.push((apply(&p, a.0, a.1), apply(&p, bb.0, bb.1)));
                }
            }
        }
        if duplex {
            let f = turned_over(back_flip, cell.w, cell.h);
            back.push(Item { page: *bp, matrix: chain(&[f, p, m]), clip: map_rect(&m, &clip), trim: map_rect(&m, &rect), w: cell.w, h: cell.h, no: None });
        }
    }

    let mut sides = vec![Side::new(sheet_no, false, front, block, (cuts_x.clone(), cuts_y.clone(), folds_x.to_vec(), folds_y.to_vec()), creases.clone())];
    if duplex {
        let bx = if mirror_x {
            (uniq(cuts_x.iter().map(|v| sw - v), &[]), cuts_y.clone(), folds_x.iter().map(|v| sw - v).collect(), folds_y.to_vec())
        } else {
            (cuts_x.clone(), uniq(cuts_y.iter().map(|v| sh - v), &[]), folds_x.to_vec(), folds_y.iter().map(|v| sh - v).collect())
        };
        let back_creases = creases.iter().map(|(a, b)| (apply(&m, a.0, a.1), apply(&m, b.0, b.1))).collect();
        sides.push(Side::new(sheet_no, true, back, map_rect(&m, &block), bx, back_creases));
    }
    sides
}

fn sheet_candidates(s: &Settings) -> Vec<(f64, f64)> {
    let (x, y) = (mm(s.sheet_w), mm(s.sheet_h));
    let (a, b) = if x <= y { (x, y) } else { (y, x) };
    match s.orientation.as_str() {
        "portrait" => vec![(a, b)],
        "landscape" => vec![(b, a)],
        _ => {
            if (a - b).abs() > EPS { vec![(a, b), (b, a)] } else { vec![(a, b)] }
        }
    }
}

pub fn build_plan(infos: &[PageInfo], s: &Settings, gang: Option<&[GangJob]>) -> Result<Plan, ImposeError> {
    if infos.is_empty() {
        return Err(ImposeError(t("err_no_pages")));
    }
    let list: Vec<(usize, i32)> = if s.mode == "gang" {
        let g = gang.filter(|g| !g.is_empty()).ok_or_else(|| ImposeError(t("err_gang_none")))?;
        g.iter().filter_map(|j| j.pages.first().map(|p| (*p, 0))).collect()
    } else {
        parse_range_turns(&s.page_range, infos.len())?
    };
    if list.is_empty() {
        return Err(ImposeError(t("err_none_selected")));
    }
    // pages turned upside down ('2@180'): the plan places positions in the list, which become
    // the pages (and their turn) afterwards
    let turned = list.iter().any(|(_, r)| *r != 0);
    let ids: Vec<usize> = if turned { (0..list.len()).collect() } else { list.iter().map(|(p, _)| *p).collect() };
    if numbered(s) && s.num_source == "table" && !s.num_table.is_empty() {
        crate::data::load(&s.num_table).map_err(ImposeError)?; // moved or empty: say so
    }
    // numbered tickets: one design (front, and back when two-sided) for every piece
    let design = |v: &[usize]| -> Vec<usize> {
        if numbered(s) {
            let d: Vec<usize> = v.iter().take(if s.duplex { 2 } else { 1 }).cloned().collect();
            (0..s.piece_count()).flat_map(|_| d.clone()).collect()
        } else {
            v.to_vec()
        }
    };
    let pages: Vec<usize> = design(&list.iter().map(|(p, _)| *p).collect::<Vec<_>>());
    let ids = design(&ids);
    let rf = &infos[pages[0]];
    let (w, h) = (rf.vis_w, rf.vis_h);
    let mut warnings = vec![];

    let mut odd: Vec<usize> = pages
        .iter()
        .filter(|&&p| (infos[p].vis_w - w).abs() > mm(0.5) || (infos[p].vis_h - h).abs() > mm(0.5))
        .map(|p| p + 1)
        .collect();
    odd.sort();
    odd.dedup();
    if !odd.is_empty() {
        let mut lst = odd.iter().take(8).map(|v| v.to_string()).collect::<Vec<_>>().join(", ");
        if odd.len() > 8 {
            lst.push('…');
        }
        warnings.push(tf("warn_size", &[("pages", &lst)]));
    }
    if !rf.has_trim && s.assume_bleed <= 0.0 && s.bleed > 0.0 {
        warnings.push(t("warn_no_trim"));
    }
    let bleed = mm(s.bleed.max(0.0));
    let avail = pages.iter().map(|&p| infos[p].bleed_avail).fold(f64::INFINITY, f64::min);
    if bleed > avail + EPS {
        let a = format!("{:.1}", to_mm(avail));
        if s.bleed_fill == "mirror" || s.bleed_fill == "stretch" {
            warnings.push(tf(&format!("info_bleed_fill_{}", s.bleed_fill), &[("avail", &a), ("want", &fmt_g(s.bleed))]));
        } else if rf.has_trim || s.assume_bleed > 0.0 {
            warnings.push(tf("warn_bleed_short", &[("avail", &a), ("want", &fmt_g(s.bleed))]));
        }
    }

    let mut plan = match s.mode.as_str() {
        "booklet" => plan_booklet(&ids, w, h, s, bleed)?,
        "signatures" => plan_signatures(&ids, w, h, s, bleed)?,
        "tile" => plan_tile(&ids, w, h, s, bleed)?,
        "gang" => plan_gang(gang.unwrap(), w, h, s, bleed)?,
        "repeat" | "sequential" | "cutstack" => plan_grid(&ids, w, h, s, bleed)?,
        m => return Err(ImposeError(tf("err_mode", &[("mode", &m)]))),
    };
    if turned && s.mode != "gang" {
        for it in plan.sides.iter_mut().flat_map(|sd| sd.items.iter_mut()) {
            if let Some(k) = it.page {
                let (p, r) = list[k];
                it.page = Some(p);
                if r == 180 {
                    // upside down in its own place: the page's center stays where it was
                    it.matrix = compose(&[-1.0, 0.0, 0.0, -1.0, it.w, it.h], &it.matrix);
                }
            }
        }
    }
    warnings.append(&mut plan.warnings);
    plan.warnings = warnings;
    if s.reg_marks && !plan.sides.is_empty() {
        let skipped = plan.sides.iter().map(|sd| reg_targets(sd, s, plan.sheet_w, plan.sheet_h, bleed).1).max().unwrap_or(0);
        if skipped > 0 {
            plan.warnings.push(tf("warn_reg_marks", &[("n", &skipped)]));
        }
    }
    Ok(plan)
}

struct Grid {
    n: usize, // places in use
    places: [Vec<Rect>; 2],
    skipped: Vec<usize>,
    stale: bool,
    sw: f64,
    sh: f64,
    rot: i32,
    cols: usize,
    rows: usize,
    cells: Vec<Cell>,
    cap: Option<(usize, usize)>,
    gx: f64,
    gy: f64,
    m: f64,
}

impl Grid {
    fn describe(self, plan: &mut Plan) {
        plan.cap = self.cap;
        plan.gutter = (self.gx, self.gy);
        plan.margin = self.m;
        plan.places = self.places;
        plan.skipped = self.skipped;
        if self.stale {
            plan.warnings.push(t("warn_skip_layout"));
        }
    }
}

fn grid_geometry(w: f64, h: f64, s: &Settings) -> Result<Grid, ImposeError> {
    let (gx, gy) = (mm(s.gutter_x.max(0.0)), mm(s.gutter_y.max(0.0)));
    let m = mm(s.margin.max(0.0));
    let rots: Vec<i32> = match s.rotation.as_str() {
        "auto" => vec![0, 90],
        "90" => vec![90],
        _ => vec![0],
    };
    let dims = |rot: i32| if rot == 90 { (h, w) } else { (w, h) };

    let mut best: Option<(usize, f64, f64, i32, usize, usize)> = None;
    let mut cap: Option<(usize, usize)> = None;
    if s.fit_sheet {
        let (cols, rows) = (s.cols.max(1) as usize, s.rows.max(1) as usize);
        let rot = rots[0];
        let (cw, ch) = dims(rot);
        let sw = cols as f64 * cw + (cols as f64 - 1.0) * gx + 2.0 * m;
        let sh = rows as f64 * ch + (rows as f64 - 1.0) * gy + 2.0 * m;
        best = Some((cols * rows, sw, sh, rot, cols, rows));
    } else {
        let mut cands = vec![];
        for &rot in &rots {
            for (sw, sh) in sheet_candidates(s) {
                let (cw, ch) = dims(rot);
                let fc = ((sw - 2.0 * m + gx + EPS) / (cw + gx)).floor().max(0.0) as usize;
                let fr = ((sh - 2.0 * m + gy + EPS) / (ch + gy)).floor().max(0.0) as usize;
                cands.push((sw, sh, rot, fc, fr));
            }
        }
        for &(sw, sh, rot, fc, fr) in &cands {
            let cols = if s.cols > 0 { s.cols as usize } else { fc };
            let rows = if s.rows > 0 { s.rows as usize } else { fr };
            if cols > fc || rows > fr || cols < 1 || rows < 1 {
                continue;
            }
            let better = match (best, cap) {
                (Some(b), Some(c)) => (cols * rows, fc * fr) > (b.0, c.0 * c.1),
                _ => true,
            };
            if better {
                best = Some((cols * rows, sw, sh, rot, cols, rows));
                cap = Some((fc, fr));
            }
        }
        if best.is_none() {
            let mut top = cands[0];
            for c in &cands {
                if c.3 * c.4 > top.3 * top.4 {
                    top = *c;
                }
            }
            let (sw, sh, _rot, fc, fr) = top;
            if fc * fr == 0 {
                return Err(ImposeError(tf(
                    "err_grid_none",
                    &[
                        ("pw", &format!("{:.1}", to_mm(w))),
                        ("ph", &format!("{:.1}", to_mm(h))),
                        ("sw", &fmt_g(s.sheet_w)),
                        ("sh", &fmt_g(s.sheet_h)),
                        ("m", &fmt_g(s.margin)),
                    ],
                )));
            }
            return Err(ImposeError(tf(
                "err_grid_cap",
                &[("mc", &fc), ("mr", &fr), ("sw", &format!("{:.0}", to_mm(sw))), ("sh", &format!("{:.0}", to_mm(sh)))],
            )));
        }
    }
    let (_, sw, sh, rot, cols, rows) = best.unwrap();
    let (cw, ch) = dims(rot);
    let block_w = cols as f64 * cw + (cols as f64 - 1.0) * gx;
    let block_h = rows as f64 * ch + (rows as f64 - 1.0) * gy;
    let x0 = (sw - block_w) / 2.0;
    let ytop = (sh + block_h) / 2.0;
    let mut cells = vec![];
    for r in 0..rows {
        for c in 0..cols {
            cells.push(Cell::new(x0 + c as f64 * (cw + gx), ytop - (r as f64 + 1.0) * ch - r as f64 * gy, rot, w, h));
        }
    }
    let m_back = back_matrix(s, sw, sh);
    let front: Vec<Rect> = cells.iter().map(|c| c.rect()).collect();
    let places = [front.clone(), front.iter().map(|r| map_rect(&m_back, r)).collect()];
    let (skipped, stale) = parse_skip(&s.skip, cols, rows);
    let mut k = 0;
    cells.retain(|_| {
        k += 1;
        !skipped.contains(&(k - 1))
    });
    if cells.is_empty() {
        return Err(ImposeError(t("err_skip_all")));
    }
    Ok(Grid { n: cells.len(), places, skipped, stale, sw, sh, rot, cols, rows, cells, cap, gx, gy, m })
}

/// Numbering is on and the mode can number its pieces.
pub fn numbered(s: &Settings) -> bool {
    s.numbering && (s.mode == "cutstack" || s.mode == "repeat")
}

fn plan_grid(pages: &[usize], w: f64, h: f64, s: &Settings, bleed: f64) -> Result<Plan, ImposeError> {
    let g = grid_geometry(w, h, s)?;
    let n = g.n;
    let num = numbered(s);
    // the piece's place in the order (numbered tickets): stack order for cut & stack,
    // one after another for repeat
    let mut ords: Vec<Vec<Option<usize>>> = vec![];
    let items: Vec<(Option<usize>, Option<usize>)> = if s.duplex {
        pages.chunks(2).map(|c| (Some(c[0]), c.get(1).cloned())).collect()
    } else {
        pages.iter().map(|p| (Some(*p), None)).collect()
    };
    let mut sheets: Vec<Vec<(Option<usize>, Option<usize>)>> = vec![];
    match s.mode.as_str() {
        "repeat" if num => {
            for (k, chunk) in items.chunks(n).enumerate() {
                let mut v = chunk.to_vec();
                v.resize(n, (None, None));
                sheets.push(v);
                ords.push((0..n).map(|c| (k * n + c < items.len()).then_some(k * n + c)).collect());
            }
        }
        "repeat" => {
            for it in &items {
                sheets.push(vec![*it; n]);
            }
        }
        "sequential" => {
            for chunk in items.chunks(n) {
                let mut v = chunk.to_vec();
                v.resize(n, (None, None));
                sheets.push(v);
            }
        }
        _ => {
            let ss = items.len().div_ceil(n);
            for sh in 0..ss {
                sheets.push((0..n).map(|c| items.get(c * ss + sh).cloned().unwrap_or((None, None))).collect());
                ords.push((0..n).map(|c| (c * ss + sh < items.len()).then_some(c * ss + sh)).collect());
            }
        }
    }
    let mut sides = vec![];
    for (k, sheet) in sheets.iter().enumerate() {
        let entries: Vec<Entry> = g.cells.iter().zip(sheet.iter()).map(|(c, (f, b))| (*c, *f, *b)).collect();
        let mut new = sheet_sides(k + 1, &entries, g.sw, g.sh, s, bleed, s.duplex, &s.back_orientation, &[], &[]);
        if num {
            for sd in new.iter_mut() {
                for (c, it) in sd.items.iter_mut().enumerate() {
                    it.no = if it.page.is_some() { ords.get(k).and_then(|o| o.get(c).cloned().flatten()) } else { None };
                }
            }
        }
        sides.extend(new);
    }
    let mut plan = Plan::new(g.sw, g.sh, sides, sheets.len(), n, w, h, g.cols, g.rows, g.rot);
    g.describe(&mut plan);
    if s.mode == "cutstack" && items.len() % n != 0 {
        plan.warnings.push(tf("warn_cutstack", &[("n", &items.len()), ("N", &(n * sheets.len()))]));
    }
    if s.duplex && pages.len() % 2 == 1 {
        plan.warnings.push(t("warn_duplex_odd"));
    }
    Ok(plan)
}

/// Slots per job on a sheet of N slots, so that the number of sheets is smallest.
pub fn gang_allocate(qtys: &[usize], n_slots: usize) -> Vec<usize> {
    let mut n = vec![1usize; qtys.len()];
    for _ in 0..n_slots.saturating_sub(qtys.len()) {
        let need: Vec<usize> = qtys.iter().zip(&n).map(|(q, k)| (*q).max(1).div_ceil(*k)).collect();
        let key = |i: usize| (need[i] as i64, -(n[i] as i64), qtys[i] as i64);
        let mut j = 0;
        for i in 1..n.len() {
            if key(i) > key(j) {
                j = i;
            }
        }
        n[j] += 1;
    }
    n
}

pub fn tile_name(r: usize, c: usize) -> String {
    let mut letters = String::new();
    let mut r = r + 1;
    while r > 0 {
        let k = (r - 1) % 26;
        r = (r - 1) / 26;
        letters.insert(0, (b'A' + k as u8) as char);
    }
    format!("{letters}{}", c + 1)
}

pub fn gang_letter(j: usize) -> String {
    let s = tile_name(j, 0);
    s[..s.len() - 1].to_string()
}

fn plan_gang(jobs: &[GangJob], w: f64, h: f64, s: &Settings, bleed: f64) -> Result<Plan, ImposeError> {
    let g = grid_geometry(w, h, s)?;
    if jobs.len() > g.n {
        return Err(ImposeError(tf("err_gang_too_many", &[("jobs", &jobs.len()), ("n", &g.n)])));
    }
    let alloc = gang_allocate(&jobs.iter().map(|j| j.qty).collect::<Vec<_>>(), g.n);
    let ss = jobs.iter().zip(&alloc).map(|(j, k)| j.qty.max(1).div_ceil(*k)).max().unwrap_or(1);
    let (mut slots, mut owners) = (vec![], vec![]);
    for (ji, (job, k)) in jobs.iter().zip(&alloc).enumerate() {
        let front = job.pages.first().cloned();
        let back = if s.duplex { job.pages.get(1).cloned() } else { None };
        for _ in 0..*k {
            slots.push((front, back));
            owners.push(ji);
        }
    }
    let mut sides = vec![];
    for sheet in 0..ss {
        let entries: Vec<Entry> = g.cells.iter().zip(slots.iter()).map(|(c, (f, b))| (*c, *f, *b)).collect();
        sides.extend(sheet_sides(sheet + 1, &entries, g.sw, g.sh, s, bleed, s.duplex, &s.back_orientation, &[], &[]));
    }
    let mut plan = Plan::new(g.sw, g.sh, sides, ss, g.n, w, h, g.cols, g.rows, g.rot);
    g.describe(&mut plan);
    plan.gang = jobs.iter().zip(&alloc).map(|(j, k)| (j.name.clone(), j.qty, *k, k * ss)).collect();
    plan.gang_owner = owners;
    if s.duplex && jobs.iter().any(|j| j.pages.len() < 2) {
        let l = jobs.iter().enumerate().filter(|(_, j)| j.pages.len() < 2).map(|(i, _)| gang_letter(i)).collect::<Vec<_>>().join(", ");
        plan.warnings.push(tf("warn_gang_no_back", &[("jobs", &l)]));
    }
    Ok(plan)
}

fn tile_grid(pw: f64, ph: f64, aw: f64, ah: f64, ov: f64) -> (usize, usize) {
    let count = |p: f64, a: f64| if p <= a + EPS { 1 } else { ((p - ov - EPS) / (a - ov)).ceil() as usize };
    (count(pw, aw), count(ph, ah))
}

fn plan_tile(pages: &[usize], w: f64, h: f64, s: &Settings, bleed: f64) -> Result<Plan, ImposeError> {
    let k = s.tile_scale.max(1.0) / 100.0;
    let (pw, ph) = (w * k, h * k);
    let m = mm(s.margin.max(0.0));
    let ov = mm(s.tile_overlap.max(0.0));
    let mut best: Option<(usize, f64, f64, usize, usize)> = None;
    for (sw, sh) in sheet_candidates(s) {
        let (aw, ah) = (sw - 2.0 * m, sh - 2.0 * m);
        if aw - ov < mm(5.0) || ah - ov < mm(5.0) {
            continue;
        }
        let (cols, rows) = tile_grid(pw, ph, aw, ah, ov);
        if best.is_none_or(|b| cols * rows < b.0) {
            best = Some((cols * rows, sw, sh, cols, rows));
        }
    }
    let (_, sw, sh, cols, rows) =
        best.ok_or_else(|| ImposeError(tf("err_tile_overlap", &[("ov", &fmt_g(s.tile_overlap)), ("m", &fmt_g(s.margin))])))?;
    let (aw, ah) = (sw - 2.0 * m, sh - 2.0 * m);
    let mut sides: Vec<Side> = vec![];
    for &page in pages {
        for r in 0..rows {
            for c in 0..cols {
                let (ox, oy) = (c as f64 * (aw - ov), r as f64 * (ah - ov));
                let (vis_w, vis_h) = (aw.min(pw - ox), ah.min(ph - oy));
                let (x0, x1) = (m, m + vis_w);
                let y1 = sh - m;
                let y0 = y1 - vis_h;
                let mtx = [k, 0.0, 0.0, k, m - ox, sh - m - ph + oy];
                let (last_c, last_r) = (c == cols - 1, r == rows - 1);
                let clip = [
                    x0 - if c == 0 { bleed } else { 0.0 },
                    y0 - if last_r { bleed } else { 0.0 },
                    x1 + if last_c { bleed } else { 0.0 },
                    y1 + if r == 0 { bleed } else { 0.0 },
                ];
                let item = Item { page: Some(page), matrix: mtx, clip, trim: [x0, y0, x1, y1], w, h, no: None };
                let mut cuts_x = vec![x0];
                if last_c {
                    cuts_x.push(x1);
                }
                let mut cuts_y = vec![y1];
                if last_r {
                    cuts_y.push(y0);
                }
                let glue_x = if last_c { vec![] } else { vec![x1 - ov] };
                let glue_y = if last_r { vec![] } else { vec![y0 + ov] };
                let mut side = Side::new(sides.len() + 1, false, vec![item], [x0, y0, x1, y1], (cuts_x, cuts_y, glue_x, glue_y), vec![]);
                side.tile = Some((r, c, rows, cols));
                sides.push(side);
            }
        }
    }
    let n = sides.len();
    let mut plan = Plan::new(sw, sh, sides, n, 1, w, h, cols, rows, 0);
    plan.margin = m;
    plan.area_used = pw * ph * pages.len() as f64;
    Ok(plan)
}

fn padded_pages(pages: &[usize], s: &Settings) -> (Vec<Option<usize>>, usize, usize) {
    let p0 = pages.len();
    let p = (p0.div_ceil(4) * 4).max(4);
    let blanks = p - p0;
    let mut padded: Vec<Option<usize>>;
    if s.blanks == "before_back" && p0 > 1 {
        padded = pages[..p0 - 1].iter().map(|v| Some(*v)).collect();
        padded.extend(std::iter::repeat_n(None, blanks));
        padded.push(Some(pages[p0 - 1]));
    } else {
        padded = pages.iter().map(|v| Some(*v)).collect();
        padded.extend(std::iter::repeat_n(None, blanks));
    }
    (padded, p, blanks)
}

fn plan_booklet(pages: &[usize], w: f64, h: f64, s: &Settings, bleed: f64) -> Result<Plan, ImposeError> {
    let (padded, p, blanks) = padded_pages(pages, s);
    let ss = p / 4;
    let m = mm(s.margin.max(0.0));
    let (bw, bh) = (2.0 * w, h);
    let (sw, sh) = if s.fit_sheet {
        (bw + 2.0 * m, bh + 2.0 * m)
    } else {
        *sheet_candidates(s)
            .iter()
            .find(|(sw, sh)| bw <= sw - 2.0 * m + EPS && bh <= sh - 2.0 * m + EPS)
            .ok_or_else(|| {
                ImposeError(tf(
                    "err_booklet",
                    &[
                        ("bw", &format!("{:.1}", to_mm(bw))),
                        ("bh", &format!("{:.1}", to_mm(bh))),
                        ("sw", &fmt_g(s.sheet_w)),
                        ("sh", &fmt_g(s.sheet_h)),
                        ("m", &fmt_g(s.margin)),
                    ],
                ))
            })?
    };
    let (x0, y0) = ((sw - bw) / 2.0, (sh - bh) / 2.0);
    let crp = mm(s.creep.max(0.0));
    let mut sides = vec![];
    for k in 0..ss {
        let d = if ss > 1 { crp * k as f64 / (ss - 1) as f64 } else { 0.0 };
        let mut left = Cell::new(x0, y0, 0, w, h);
        let mut right = Cell::new(x0 + w, y0, 0, w, h);
        left.dx = d;
        if s.creep_mode == "scale" {
            // the spine edge stays, the outer edge comes in by d
            left.dx = d.min(w / 2.0);
            left.sx = 1.0 - left.dx / w;
            right.sx = left.sx;
        } else {
            right.dx = -d;
        }
        let (last, first) = ((p - 2 * k, p - 1 - 2 * k), (2 * k + 1, 2 * k + 2)); // (front, back)
        // spine on the right: the first page is on the left of the fold
        let (a, b) = if s.spine_right() { (first, last) } else { (last, first) };
        let entries = [(left, padded[a.0 - 1], padded[a.1 - 1]), (right, padded[b.0 - 1], padded[b.1 - 1])];
        let mut new = sheet_sides(k + 1, &entries, sw, sh, s, bleed, true, FLIP_BOOK, &[x0 + w], &[]);
        let nos = [(a.0, b.0), (a.1, b.1)];
        for (side, (a, b)) in new.iter_mut().zip(nos) {
            side.items[0].no = Some(a);
            side.items[1].no = Some(b);
        }
        sides.extend(new);
    }
    let mut plan = Plan::new(sw, sh, sides, ss, 2, w, h, 2, 1, 0);
    plan.blanks = blanks;
    if blanks > 0 {
        let key = if s.blanks == "before_back" { "warn_blanks_before" } else { "warn_blanks_end" };
        plan.warnings.push(tf(key, &[("n", &blanks)]));
    }
    if crp > bleed + EPS {
        plan.warnings.push(t("warn_creep"));
    }
    Ok(plan)
}

// --------------------------------------------------------------------------
// Signatures (perfect binding V2, sewn binding)

pub const COLLATION_W: f64 = 4.0;
pub const COLLATION_H: f64 = 8.0;
pub const COLLATION_TOP: f64 = 5.0;

struct SigGeo {
    xs: Vec<f64>,
    ys: Vec<f64>,
    bw: f64,
    bh: f64,
    gx: Vec<f64>,
    gy: Vec<f64>,
}

fn sig_geometry(sc: &crate::signatures::Scheme, w: f64, h: f64, bleed: f64, mill: f64) -> SigGeo {
    let gaps = |n: usize, spine: &[usize]| {
        let mut g = vec![0.0];
        for b in 1..n {
            g.push(if spine.contains(&b) { 2.0 * mill } else { 2.0 * bleed });
        }
        g
    };
    let gx = gaps(sc.cols, &sc.spine_cols);
    let gy = gaps(sc.rows, &[]);
    let (mut xs, mut ys, mut x, mut y) = (vec![], vec![], 0.0, 0.0);
    for g in gx.iter().take(sc.cols) {
        x += g;
        xs.push(x);
        x += w;
    }
    for g in gy.iter().take(sc.rows) {
        y += g;
        ys.push(y);
        y += h;
    }
    SigGeo { xs, ys, bw: x, bh: y, gx, gy }
}

fn plan_signatures(pages: &[usize], w: f64, h: f64, s: &Settings, bleed: f64) -> Result<Plan, ImposeError> {
    let (padded, p, blanks) = padded_pages(pages, s);
    let m = mm(s.margin.max(0.0));
    let mill = if s.binding == "perfect" { mm(s.milling.max(0.0)) } else { 0.0 };

    let sheet_for = |k: usize| -> Option<(f64, f64)> {
        let g = sig_geometry(&scheme(k), w, h, bleed, mill);
        if s.fit_sheet {
            return Some((g.bw + 2.0 * m, g.bh + 2.0 * m));
        }
        sheet_candidates(s).into_iter().find(|(sw, sh)| g.bw <= sw - 2.0 * m + EPS && g.bh <= sh - 2.0 * m + EPS)
    };

    let sp = s.sig_pages.max(0) as usize;
    let size = if SIZES.contains(&sp) {
        if sheet_for(sp).is_none() {
            let fits: Vec<usize> = SIZES.iter().cloned().filter(|&k| k < sp && sheet_for(k).is_some()).collect();
            let f = fits.first().map(|v| v.to_string()).unwrap_or("–".into());
            return Err(ImposeError(tf("err_sig_size", &[("k", &sp), ("sw", &fmt_g(s.sheet_w)), ("sh", &fmt_g(s.sheet_h)), ("fits", &f)])));
        }
        sp
    } else {
        SIZES.iter().cloned().find(|&k| k <= p && sheet_for(k).is_some()).ok_or_else(|| {
            ImposeError(tf(
                "err_sig_none",
                &[("w", &format!("{:.0}", to_mm(w))), ("h", &format!("{:.0}", to_mm(h))), ("sw", &fmt_g(s.sheet_w)), ("sh", &fmt_g(s.sheet_h))],
            ))
        })?
    };
    let sizes = split(p, size);
    let size = sizes[0];
    let (sw, sh) = sheet_for(size).unwrap();

    let portrait = sw <= sh;
    let mirror_x = (s.duplex_flip == "long") == portrait;
    let mut sides = vec![];
    let mut start = 0;
    let scheme = |k: usize| if s.spine_right() { scheme(k).mirrored() } else { scheme(k) };
    let main = scheme(size);
    for (no, &k) in sizes.iter().enumerate() {
        let no = no + 1;
        let sc = scheme(k);
        let g = sig_geometry(&sc, w, h, bleed, mill);
        let (x0, y0) = ((sw - g.bw) / 2.0, (sh - g.bh) / 2.0);
        let (mut entries, mut nos) = (vec![], vec![]);
        for pn in &sc.panels {
            let cell = Cell::new(x0 + g.xs[pn.col], y0 + g.ys[pn.row], pn.rot, w, h);
            entries.push((cell, padded[start + pn.front - 1], padded[start + pn.back - 1]));
            nos.push((start + pn.front, start + pn.back));
        }
        let fold_x = |b: usize| x0 + g.xs[b] - g.gx[b] / 2.0;
        let fold_y = |b: usize| y0 + g.ys[b] - g.gy[b] / 2.0;
        let mut fxs: Vec<f64> = (1..sc.cols).map(fold_x).collect();
        fxs.sort_by(|a, b| a.total_cmp(b));
        let mut fys: Vec<f64> = (1..sc.rows).map(fold_y).collect();
        fys.sort_by(|a, b| a.total_cmp(b));
        let mut new = sheet_sides(no, &entries, sw, sh, s, bleed, true, FLIP_BOOK, &fxs, &fys);
        let spine: Vec<f64> = sc.spine_cols.iter().map(|&b| fold_x(b)).collect();
        let nums: Vec<(char, f64, usize)> = sc.fold_order.iter().map(|&(ax, b, n)| (ax, if ax == 'x' { fold_x(b) } else { fold_y(b) }, n)).collect();

        // collation mark: on the outer spine fold, between the first and the last page
        let pn1 = sc.panels.iter().find(|pn| pn.front == 1).unwrap();
        let sx = sc
            .spine_cols
            .iter()
            .find(|&&b| {
                (b == pn1.col || b == pn1.col + 1) && {
                    let a = sc.at(b - 1, pn1.row).front;
                    let c = sc.at(b, pn1.row).front;
                    (a == 1 && c == k) || (a == k && c == 1)
                }
            })
            .map(|&b| fold_x(b))
            .unwrap();
        let (cy0, cy1) = (y0 + g.ys[pn1.row], y0 + g.ys[pn1.row] + h);
        let (step, top) = (mm(COLLATION_H), mm(COLLATION_TOP));
        let slots = (((h - 2.0 * top) / step).floor() as i64).max(1) as usize;
        let d = top + ((no - 1) % slots) as f64 * step;
        let (ya, yb) = if pn1.rot == 0 { (cy1 - d - step, cy1 - d) } else { (cy0 + d, cy0 + d + step) };
        let cw = mm(COLLATION_W) / 2.0;
        let collation = [sx - cw, ya, sx + cw, yb];

        let note = tf("slug_signature", &[("no", &no), ("n", &sizes.len()), ("a", &(start + 1)), ("b", &(start + k))]);
        for side in new.iter_mut() {
            let back = side.is_back;
            let fx = |v: f64| if back && mirror_x { sw - v } else { v };
            let fy = |v: f64| if back && !mirror_x { sh - v } else { v };
            let mut sx: Vec<f64> = spine.iter().map(|v| fx(*v)).collect();
            sx.sort_by(|a, b| a.total_cmp(b));
            side.spine_x = sx;
            side.fold_nums = nums.iter().map(|&(ax, v, n)| (ax, if ax == 'x' { fx(v) } else { fy(v) }, n)).collect();
            let spx = side.spine_x.clone();
            side.cuts_x.retain(|x| !spx.iter().any(|f| (x - f).abs() <= mill + EPS));
            side.collation = if !back && s.collation_marks { Some(collation) } else { None };
            side.note = note.clone();
            for (it, (a, b)) in side.items.iter_mut().zip(&nos) {
                it.no = Some(if back { *b } else { *a });
            }
        }
        sides.extend(new);
        start += k;
    }
    let mut plan = Plan::new(sw, sh, sides, sizes.len(), size / 2, w, h, main.cols, main.rows, 0);
    plan.blanks = blanks;
    plan.pages = p;
    plan.signatures = sizes.clone();
    if blanks > 0 {
        let key = if s.blanks == "before_back" { "warn_blanks_before" } else { "warn_blanks_end" };
        plan.warnings.push(tf(key, &[("n", &blanks)]));
    }
    if sizes.iter().any(|&k| k != size) {
        let rest = sizes.iter().filter(|&&k| k != size).map(|k| k.to_string()).collect::<Vec<_>>().join(" + ");
        plan.warnings.push(tf("info_sig_rest", &[("rest", &rest)]));
    }
    Ok(plan)
}

// --------------------------------------------------------------------------
// Registration targets

pub const REG_ARM: f64 = 3.5 * MM;
pub const REG_MIN_ARM: f64 = 1.5 * MM;
pub const REG_PAD: f64 = 0.5 * MM;

/// Registration targets in the middle of each sheet margin: ([(x, y, radius, arm)], skipped).
pub fn reg_targets(side: &Side, s: &Settings, sw: f64, sh: f64, bleed: f64) -> (Vec<(f64, f64, f64, f64)>, usize) {
    let [bx0, by0, bx1, by1] = side.block;
    let off = mm(s.mark_offset).max(bleed);
    let l = if s.crop_marks { mm(s.mark_length) } else { 0.0 };
    let mid = |vals: Vec<f64>, lo: f64, hi: f64, center: f64| -> f64 {
        let mut pts2: Vec<f64> = vals.into_iter().chain([lo, hi]).collect();
        pts2.sort_by(|a, b| a.total_cmp(b));
        pts2.dedup();
        let gaps: Vec<f64> = pts2.windows(2).filter(|w| w[1] - w[0] > mm(12.0)).map(|w| (w[0] + w[1]) / 2.0).collect();
        if gaps.is_empty() {
            return (lo + hi) / 2.0;
        }
        let mut best = gaps[0];
        for g in &gaps {
            if (g - center).abs() < (best - center).abs() {
                best = *g;
            }
        }
        best
    };
    let cx = mid(side.cuts_x.iter().chain(&side.folds_x).cloned().collect(), bx0, bx1, sw / 2.0);
    let cy = mid(side.cuts_y.iter().chain(&side.folds_y).cloned().collect(), by0, by1, sh / 2.0);
    let sides = [
        ((Some(cx), None), by0 - bleed, -1.0, by0),
        ((Some(cx), None), sh - (by1 + bleed), 1.0, by1),
        ((None, Some(cy)), bx0 - bleed, -1.0, bx0),
        ((None, Some(cy)), sw - (bx1 + bleed), 1.0, bx1),
    ];
    let (mut out, mut skipped) = (vec![], 0);
    for ((fx, fy), free, sign, edge) in sides {
        let free = free - 2.0 * REG_PAD;
        let arm = REG_ARM.min(free / 2.0);
        if arm < REG_MIN_ARM {
            skipped += 1;
            continue;
        }
        let want = off + l.max(mm(4.0)) / 2.0;
        let lo = bleed + REG_PAD + arm;
        let hi = bleed + REG_PAD + free - arm;
        let dist = want.max(lo).min(hi);
        let pos = edge + sign * dist;
        let (x, y) = match (fx, fy) {
            (Some(x), _) => (x, pos),
            (_, Some(y)) => (pos, y),
            _ => unreachable!(),
        };
        out.push((x, y, arm * 0.57, arm));
    }
    (out, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Crease tool draws creases from the settings: on both sides they must lie where the
    /// plan has them, however the sheet and the product are turned.
    /// Places left empty: nothing is lost, the back is empty in the same place, the numbers go on.
    #[test]
    fn places_left_empty() {
        let info = PageInfo::blank(mm(90.0), mm(50.0));
        let base = Settings { mode: "cutstack".into(), duplex: true, orientation: "portrait".into(), rotation: "0".into(), numbering: true, num_count: 100, bleed: 3.0, ..Settings::default() };
        let infos = vec![info; 2];
        let full = build_plan(&infos, &base, None).unwrap();
        let (c, r) = (full.cols, full.rows);
        let s = Settings { skip: skip_text(&[0, 4], c, r), ..base.clone() };
        assert_eq!(s.skip, format!("{c}x{r}:1,5"));
        let p = build_plan(&infos, &s, None).unwrap();
        assert_eq!((p.per_sheet, p.skipped.clone()), (c * r - 2, vec![0, 4]));
        assert_eq!(p.n_sheets, 100usize.div_ceil(c * r - 2));
        let mut got: Vec<usize> = p.sides.iter().filter(|sd| !sd.is_back).flat_map(|sd| sd.items.iter().filter_map(|it| it.no)).collect();
        got.sort();
        assert_eq!(got, (0..100).collect::<Vec<_>>());
        for sd in &p.sides {
            for k in [0, 4] {
                let hole = p.places[sd.is_back as usize][k];
                assert!(sd.items.iter().all(|it| (it.trim[0] - hole[0]).abs() > 1.0 || (it.trim[1] - hole[1]).abs() > 1.0));
            }
        }
        // the neighbor bleeds into the empty place
        let near = &p.sides[0].items[0]; // the 2nd place, right of the empty one
        assert!((near.trim[0] - near.clip[0] - mm(3.0)).abs() < 0.01);
        // another layout: all pieces and a warning
        let o = build_plan(&infos, &Settings { skip: "1x1:1".into(), ..base.clone() }, None).unwrap();
        assert!(o.skipped.is_empty() && o.per_sheet == c * r && o.warnings.len() > full.warnings.len());
        let all: Vec<usize> = (0..c * r).collect();
        assert!(build_plan(&infos, &Settings { skip: skip_text(&all, c, r), ..base }, None).is_err());
    }

    #[test]
    fn creases_seen_from_both_sides() {
        let infos = vec![PageInfo::blank(mm(210.0), mm(100.0)); 2];
        for (flip, back, rot, dir) in [("long", "book", "0", "v"), ("short", "book", "90", "v"), ("long", "calendar", "90", "h"), ("short", "calendar", "0", "v"), ("long", "calendar", "0", "h")] {
            let s = Settings {
                duplex: true,
                duplex_flip: flip.into(),
                back_orientation: back.into(),
                rotation: rot.into(),
                crease: "custom".into(),
                crease_dir: dir.into(),
                crease_pos: "30".into(),
                ..Settings::default()
            };
            let p = build_plan(&infos, &s, None).unwrap();
            assert!(p.sides.iter().any(|sd| sd.is_back));
            for sd in &p.sides {
                assert!(!sd.crease_segs.is_empty());
                let mut got = vec![];
                for it in &sd.items {
                    let m = it.front_matrix(sd.is_back, back);
                    for (a, b) in card_segments(&crease_spec(&s, it.w, it.h).unwrap(), it.w, it.h) {
                        got.push((apply(&m, a.0, a.1), apply(&m, b.0, b.1)));
                    }
                }
                let near = |a: &Point, b: &Point| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6;
                for (a, b) in &sd.crease_segs {
                    assert!(got.iter().any(|(c, d)| (near(a, c) && near(b, d)) || (near(a, d) && near(b, c))), "{flip} {back} {rot} {dir}");
                }
            }
        }
    }

    #[test]
    fn pages_turned_upside_down() {
        let (w, h) = (mm(74.0), mm(105.0));
        let infos: Vec<PageInfo> = (0..8).map(|i| PageInfo { index: i, pdf_page: i, ..PageInfo::blank(w, h) }).collect();
        let s = Settings {
            mode: "sequential".into(),
            sheet_w: 320.0,
            sheet_h: 450.0,
            orientation: "portrait".into(),
            rotation: "0".into(),
            bleed: 0.0,
            gutter_x: 0.0,
            gutter_y: 0.0,
            page_range: "6,1, 2@180".into(),
            ..Settings::default()
        };
        let plan = build_plan(&infos, &s, None).unwrap();
        let items = &plan.sides[0].items;
        assert_eq!(items.iter().map(|it| it.page).collect::<Vec<_>>()[..3], [Some(5), Some(0), Some(1)]);
        // the turned page covers the same place, upside down: its lower-left corner lands
        // where the upright page's upper-right corner would be
        let it = &items[2];
        let (x0, y0) = apply(&it.matrix, 0.0, 0.0);
        let (x1, y1) = apply(&it.matrix, w, h);
        assert!((x0 - it.trim[2]).abs() < 1e-6 && (y0 - it.trim[3]).abs() < 1e-6);
        assert!((x1 - it.trim[0]).abs() < 1e-6 && (y1 - it.trim[1]).abs() < 1e-6);
        let (a, _) = apply(&items[0].matrix, 0.0, 0.0);
        assert!((a - items[0].trim[0]).abs() < 1e-6);
    }

    /// Page numbers of every sheet side, from left to right in the bottom row.
    fn rows(mode: &str, spine: &str, flip: &str, n: usize) -> Vec<Vec<usize>> {
        let (w, h) = (mm(105.0), mm(148.0));
        let infos: Vec<PageInfo> = (0..n).map(|i| PageInfo { index: i, pdf_page: i, ..PageInfo::blank(w, h) }).collect();
        let s = Settings { mode: mode.into(), spine: spine.into(), duplex_flip: flip.into(), fit_sheet: true, ..Settings::default() };
        let plan = build_plan(&infos, &s, None).unwrap();
        plan.sides
            .iter()
            .map(|side| {
                let y = side.items.iter().map(|it| it.trim[1]).fold(f64::INFINITY, f64::min);
                let mut row: Vec<_> = side.items.iter().filter(|it| (it.trim[1] - y).abs() < 1.0).collect();
                row.sort_by(|a, b| a.trim[0].total_cmp(&b.trim[0]));
                row.iter()
                    .map(|it| {
                        let page = it.page.unwrap() + 1;
                        assert!(it.no.is_none_or(|no| no == page), "the printed page number is the page");
                        page
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn spine_on_the_right_swaps_the_pages() {
        // turned like a book page (the block is wider than high, so along the short edge)
        assert_eq!(rows("booklet", "left", "short", 8), [vec![8, 1], vec![2, 7], vec![6, 3], vec![4, 5]]);
        assert_eq!(rows("booklet", "right", "short", 8), [vec![1, 8], vec![7, 2], vec![3, 6], vec![5, 4]]);
        for flip in ["long", "short"] {
            for n in [4, 8, 16, 32] {
                let (l, r) = (rows("signatures", "left", flip, n), rows("signatures", "right", flip, n));
                let turned: Vec<Vec<usize>> = l.iter().map(|row| row.iter().rev().cloned().collect()).collect();
                assert_eq!(r, turned, "{flip} {n}");
            }
        }
        // the setting means nothing for flat products
        assert_eq!(rows("sequential", "right", "long", 4), rows("sequential", "left", "long", 4));
    }

    /// Where the page edges land, measured from the fold: (spine edge, outer edge, height).
    fn creep_edges(mode: &str, flip: &str) -> Vec<(f64, f64, f64)> {
        let (w, h) = (mm(148.0), mm(210.0));
        let infos: Vec<PageInfo> = (0..12).map(|i| PageInfo { index: i, pdf_page: i, ..PageInfo::blank(w, h) }).collect();
        let s = Settings {
            mode: "booklet".into(),
            sheet_w: 320.0,
            sheet_h: 450.0,
            duplex_flip: flip.into(),
            creep: 2.0,
            creep_mode: mode.into(),
            ..Settings::default()
        };
        let plan = build_plan(&infos, &s, None).unwrap();
        assert_eq!(plan.sides.len(), 6);
        let mut out = vec![];
        for side in &plan.sides {
            let fold = side.folds_x[0];
            for it in &side.items {
                let (a, b) = (apply(&it.matrix, 0.0, 0.0), apply(&it.matrix, w, h));
                let (da, db) = ((a.0 - fold).abs(), (b.0 - fold).abs());
                // which page edge is at the spine: the one on the fold's side of the trim
                let left = it.trim[0] + 1.0 < fold;
                let upright = b.0 > a.0;
                let (spine, outer) = if left == upright { (db, da) } else { (da, db) };
                assert!((it.trim[2] - it.trim[0] - w).abs() < 1e-6, "the trim keeps its size");
                out.push((spine, outer, (b.1 - a.1).abs()));
            }
        }
        out
    }

    #[test]
    fn creep_by_scaling_keeps_the_spine() {
        let (w, h) = (mm(148.0), mm(210.0));
        for flip in ["long", "short"] {
            // 3 sheets: 0, 1 and 2 mm; front and back, left and right page alike
            for (i, (spine, outer, high)) in creep_edges("scale", flip).into_iter().enumerate() {
                let d = mm((i / 4) as f64);
                assert!(spine.abs() < 1e-6, "{flip} {i}: spine {spine}");
                assert!((outer - (w - d)).abs() < 1e-6, "{flip} {i}: outer {outer}");
                assert!((high - h).abs() < 1e-6);
            }
            // the shift as before: both edges move by d
            for (i, (spine, outer, high)) in creep_edges("shift", flip).into_iter().enumerate() {
                let d = mm((i / 4) as f64);
                assert!((spine - d).abs() < 1e-6 && (outer - (w - d)).abs() < 1e-6 && (high - h).abs() < 1e-6);
            }
        }
    }
}
