//! Source PDF check (preflight): fonts, color spaces, transparency, image resolution,
//! JPEG 2000, layers. Results are kept per page so they can be evaluated for the
//! selected pages only.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::analyze::PageInfo;
use crate::geom::{compose, Matrix, IDENTITY};
use crate::i18n::{t, tf};
use crate::pdf::{as_array, as_dict, as_name, deref, dict_get, inherited, num, page_content, page_ids};
use crate::render::Layer;
use crate::spots::spot_for;

pub const PROCESS: [&str; 6] = ["Cyan", "Magenta", "Yellow", "Black", "All", "None"];
pub const LOW_PPI: f64 = 250.0;
pub const MIN_FONT_LIST: usize = 6;

type Pages = BTreeSet<usize>;

#[derive(Debug, Clone, Default)]
pub struct Findings {
    pub fonts_missing: BTreeMap<String, Pages>,
    pub rgb_device: Pages,
    pub rgb_icc: Pages,
    pub lab: Pages,
    /// RGB that `cmyk` can't convert: JPEG 2000 images; mesh gradients and the like
    pub rgb_jpx: Pages,
    pub rgb_mesh: Pages,
    pub transparency: Pages,
    pub jpx: Pages,
    pub optional_content: Pages,
    pub spots: BTreeMap<String, Pages>,
    pub min_ppi: BTreeMap<usize, f64>,
    pub overprint: Pages,
    pub scanned: Pages,
    /// Where on the page: images in RGB or with a low resolution (shown in the preview).
    pub marks: Vec<ProblemMark>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    RgbDevice,
    RgbIcc,
    LowPpi,
}

/// A problem image: PDF page (1-based), kind and its bounding box in raw page coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ProblemMark {
    pub page: usize,
    pub kind: MarkKind,
    pub rect: [f64; 4],
}

/// Bounding box of the unit square (an image) under `m`.
fn unit_bbox(m: &Matrix) -> [f64; 4] {
    let pts = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].map(|(x, y)| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]));
    let xs = pts.map(|p| p.0);
    let ys = pts.map(|p| p.1);
    [
        xs.iter().cloned().fold(f64::INFINITY, f64::min),
        ys.iter().cloned().fold(f64::INFINITY, f64::min),
        xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
        ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(&self) -> &'static str {
        match self {
            Level::Ok => "ok",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

struct Scanner<'a> {
    doc: &'a Document,
    f: Findings,
    page: usize,
    res_seen: HashSet<(usize, usize)>,
}

fn nm(doc: &Document, o: &Object) -> String {
    as_name(doc, o).unwrap_or_default()
}

fn f64of(doc: &Document, o: Option<&Object>, default: f64) -> f64 {
    o.map(|o| deref(doc, o)).and_then(num).unwrap_or(default)
}

impl<'a> Scanner<'a> {
    fn classify(&self, cs: &Object, depth: u32, tags: &mut BTreeSet<String>) {
        if depth > 6 {
            return;
        }
        let doc = self.doc;
        match deref(doc, cs) {
            Object::Name(n) => {
                if n == b"DeviceRGB" {
                    tags.insert("rgb_device".into());
                }
            }
            Object::Array(a) if !a.is_empty() => {
                let fam = nm(doc, &a[0]);
                match fam.as_str() {
                    "ICCBased" => {
                        let n = a.get(1).and_then(|o| as_dict(doc, o)).map(|d| f64of(doc, d.get(b"N").ok(), 4.0)).unwrap_or(4.0);
                        if n == 3.0 {
                            tags.insert("rgb_icc".into());
                        }
                    }
                    "CalRGB" => {
                        tags.insert("rgb_icc".into());
                    }
                    "Lab" => {
                        tags.insert("lab".into());
                    }
                    "Indexed" => {
                        if let Some(b) = a.get(1) {
                            self.classify(b, depth + 1, tags);
                        }
                    }
                    "Separation" => {
                        let n = a.get(1).map(|o| nm(doc, o)).unwrap_or_default();
                        if !PROCESS.contains(&n.as_str()) {
                            tags.insert(format!("spot:{n}"));
                        }
                        if let Some(alt) = a.get(2) {
                            let mut sub = BTreeSet::new();
                            self.classify(alt, depth + 1, &mut sub);
                            if sub.contains("lab") {
                                tags.insert("lab".into());
                            }
                        }
                    }
                    "DeviceN" => {
                        if let Some(names) = a.get(1).and_then(|o| as_array(doc, o)) {
                            for n in names {
                                let n = nm(doc, n);
                                if !PROCESS.contains(&n.as_str()) {
                                    tags.insert(format!("spot:{n}"));
                                }
                            }
                        }
                    }
                    "Pattern" if a.len() > 1 => self.classify(&a[1], depth + 1, tags),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn mark(&mut self, tags: BTreeSet<String>) {
        let p = self.page;
        for tg in tags {
            if let Some(s) = tg.strip_prefix("spot:") {
                self.f.spots.entry(s.to_string()).or_default().insert(p);
            } else {
                match tg.as_str() {
                    "rgb_device" => self.f.rgb_device.insert(p),
                    "rgb_icc" => self.f.rgb_icc.insert(p),
                    "lab" => self.f.lab.insert(p),
                    _ => false,
                };
            }
        }
    }

    fn mark_cs(&mut self, cs: Option<&Object>) {
        if let Some(cs) = cs {
            let mut tags = BTreeSet::new();
            self.classify(cs, 0, &mut tags);
            self.mark(tags);
        }
    }

    fn gs_transparent(&self, gs: &Dictionary) -> bool {
        let doc = self.doc;
        for k in [&b"CA"[..], b"ca"] {
            if let Some(v) = dict_get(doc, gs, k).and_then(num) {
                if v < 0.999 {
                    return true;
                }
            }
        }
        if let Some(sm) = dict_get(doc, gs, b"SMask") {
            if !matches!(sm, Object::Name(n) if n == b"None") {
                return true;
            }
        }
        if let Some(bm) = dict_get(doc, gs, b"BM") {
            let names: Vec<String> = match bm {
                Object::Array(a) => a.iter().map(|o| nm(doc, o)).collect(),
                o => vec![nm(doc, o)],
            };
            if names.iter().any(|b| b != "Normal" && b != "Compatible") {
                return true;
            }
        }
        false
    }

    fn scan_resources(&mut self, res: Option<&Dictionary>, key: usize) {
        let Some(res) = res else { return };
        if !self.res_seen.insert((key, self.page)) {
            return;
        }
        let doc = self.doc;
        let each = |k: &[u8]| -> Vec<&Object> {
            dict_get(doc, res, k).and_then(|o| as_dict(doc, o)).map(|d| d.iter().map(|(_, v)| v).collect()).unwrap_or_default()
        };
        for cs in each(b"ColorSpace") {
            self.mark_cs(Some(cs));
        }
        for sh in each(b"Shading") {
            if let Some(d) = as_dict(doc, sh) {
                self.mark_cs(d.get(b"ColorSpace").ok());
                self.check_shading(d);
            }
        }
        for pat in each(b"Pattern") {
            let Some(d) = as_dict(doc, pat) else { continue };
            let pt = f64of(doc, d.get(b"PatternType").ok(), 0.0);
            if pt == 2.0 {
                if let Some(sh) = dict_get(doc, d, b"Shading").and_then(|o| as_dict(doc, o)) {
                    self.mark_cs(sh.get(b"ColorSpace").ok());
                    self.check_shading(sh);
                }
            } else if pt == 1.0 {
                if let Object::Stream(st) = deref(doc, pat) {
                    let data = st.decompressed_content().unwrap_or_else(|_| st.content.clone());
                    let r = dict_get(doc, &st.dict, b"Resources").and_then(|o| as_dict(doc, o));
                    let id = match pat {
                        Object::Reference(id) => id.0 as usize,
                        _ => st as *const _ as usize,
                    };
                    self.walk(&data, r, id, None, 1, &mut vec![]);
                }
            }
        }
        for gs in each(b"ExtGState") {
            let Some(d) = as_dict(doc, gs) else { continue };
            if self.gs_transparent(d) {
                self.f.transparency.insert(self.page);
            }
            let flag = |k: &[u8]| matches!(dict_get(doc, d, k), Some(Object::Boolean(true)));
            if flag(b"OP") || flag(b"op") {
                self.f.overprint.insert(self.page);
            }
        }
    }

    fn is_rgb(&self, cs: Option<&Object>) -> bool {
        let mut tags = BTreeSet::new();
        if let Some(cs) = cs {
            self.classify(cs, 0, &mut tags);
        }
        tags.contains("rgb_device") || tags.contains("rgb_icc")
    }

    fn check_shading(&mut self, sh: &Dictionary) {
        if self.is_rgb(sh.get(b"ColorSpace").ok()) && !crate::cmyk::convertible_shading(self.doc, sh) {
            self.f.rgb_mesh.insert(self.page);
        }
    }

    fn check_font(&mut self, font: &Dictionary) {
        let doc = self.doc;
        let sub = dict_get(doc, font, b"Subtype").map(|o| nm(doc, o)).unwrap_or_default();
        if sub == "Type3" {
            return;
        }
        let base = dict_get(doc, font, b"BaseFont").map(|o| nm(doc, o)).unwrap_or_else(|| "?".into());
        let fd = if sub == "Type0" {
            dict_get(doc, font, b"DescendantFonts")
                .and_then(|o| as_array(doc, o))
                .and_then(|a| a.first())
                .and_then(|o| as_dict(doc, o))
                .and_then(|d| dict_get(doc, d, b"FontDescriptor"))
                .and_then(|o| as_dict(doc, o))
        } else {
            dict_get(doc, font, b"FontDescriptor").and_then(|o| as_dict(doc, o))
        };
        let embedded = fd.is_some_and(|fd| [&b"FontFile"[..], b"FontFile2", b"FontFile3"].iter().any(|k| fd.has(k)));
        if !embedded {
            let short = base.rsplit('+').next().unwrap_or(&base).to_string();
            self.f.fonts_missing.entry(short).or_default().insert(self.page);
        }
    }

    fn ppi(&mut self, w: f64, h: f64, ctm: &Matrix) -> Option<f64> {
        let [a, b, c, d, _, _] = *ctm;
        let (wpt, hpt) = (a.hypot(b), c.hypot(d));
        if wpt < 2.0 || hpt < 2.0 || w < 8.0 || h < 8.0 {
            return None;
        }
        let v = (w / (wpt / 72.0)).min(h / (hpt / 72.0));
        let e = self.f.min_ppi.entry(self.page).or_insert(v);
        if v < *e {
            *e = v;
        }
        Some(v)
    }

    /// Remembers where a problem image is (RGB first, then low resolution).
    fn mark_image(&mut self, cs: Option<&Object>, ppi: Option<f64>, ctm: Option<&Matrix>) {
        let Some(ctm) = ctm else { return };
        let mut tags = BTreeSet::new();
        if let Some(cs) = cs {
            self.classify(cs, 0, &mut tags);
        }
        let rect = unit_bbox(ctm);
        if tags.contains("rgb_device") {
            self.f.marks.push(ProblemMark { page: self.page, kind: MarkKind::RgbDevice, rect });
        } else if tags.contains("rgb_icc") {
            self.f.marks.push(ProblemMark { page: self.page, kind: MarkKind::RgbIcc, rect });
        }
        if ppi.is_some_and(|v| v < LOW_PPI) {
            self.f.marks.push(ProblemMark { page: self.page, kind: MarkKind::LowPpi, rect });
        }
    }

    fn image(&mut self, img: &Dictionary, ctm: Option<&Matrix>) {
        let doc = self.doc;
        let smask_in = f64of(doc, img.get(b"SMaskInData").ok(), 0.0);
        if img.has(b"SMask") || smask_in > 0.0 {
            self.f.transparency.insert(self.page);
        }
        let flts: Vec<String> = match dict_get(doc, img, b"Filter") {
            Some(Object::Array(a)) => a.iter().map(|o| nm(doc, o)).collect(),
            Some(o) => vec![nm(doc, o)],
            None => vec![],
        };
        if flts.iter().any(|f| f == "JPXDecode") {
            self.f.jpx.insert(self.page);
            if self.is_rgb(img.get(b"ColorSpace").ok()) {
                self.f.rgb_jpx.insert(self.page);
            }
        }
        if matches!(dict_get(doc, img, b"ImageMask"), Some(Object::Boolean(true))) {
            return;
        }
        self.mark_cs(img.get(b"ColorSpace").ok());
        if f64of(doc, img.get(b"BitsPerComponent").ok(), 8.0) == 1.0 {
            return;
        }
        let mut v = None;
        if let Some(ctm) = ctm {
            let w = f64of(doc, img.get(b"Width").ok(), 0.0);
            let h = f64of(doc, img.get(b"Height").ok(), 0.0);
            v = self.ppi(w, h, ctm);
        }
        self.mark_image(img.get(b"ColorSpace").ok(), v, ctm);
    }

    fn inline(&mut self, d: &Dictionary, ctm: Option<&Matrix>) {
        let doc = self.doc;
        let g = |a: &[u8], b: &[u8]| d.get(a).ok().or_else(|| d.get(b).ok());
        if matches!(g(b"IM", b"ImageMask"), Some(Object::Boolean(true))) {
            return;
        }
        if let Some(cs) = g(b"CS", b"ColorSpace") {
            let n = nm(doc, cs);
            if n == "RGB" || n == "DeviceRGB" {
                self.f.rgb_device.insert(self.page);
            }
        }
        let bpc = f64of(doc, g(b"BPC", b"BitsPerComponent"), 8.0);
        let mut v = None;
        if let Some(ctm) = ctm {
            if bpc > 1.0 {
                let w = f64of(doc, g(b"W", b"Width"), 0.0);
                let h = f64of(doc, g(b"H", b"Height"), 0.0);
                v = self.ppi(w, h, ctm);
            }
        }
        let rgb = g(b"CS", b"ColorSpace").map(|cs| nm(doc, cs)).is_some_and(|n| n == "RGB" || n == "DeviceRGB");
        if let Some(ctm) = ctm {
            let rect = unit_bbox(ctm);
            if rgb {
                self.f.marks.push(ProblemMark { page: self.page, kind: MarkKind::RgbDevice, rect });
            }
            if v.is_some_and(|v| v < LOW_PPI) {
                self.f.marks.push(ProblemMark { page: self.page, kind: MarkKind::LowPpi, rect });
            }
        }
    }

    fn walk(&mut self, data: &[u8], res: Option<&Dictionary>, res_key: usize, ctm: Option<Matrix>, depth: u32, stack: &mut Vec<ObjectId>) {
        if depth > 12 {
            return;
        }
        self.scan_resources(res, res_key);
        let Ok(content) = Content::decode(data) else { return };
        let doc = self.doc;
        let mut cur = ctm;
        let mut font: Option<&Dictionary> = None;
        let mut saved: Vec<(Option<Matrix>, Option<&Dictionary>)> = vec![];
        let xobjs = res.and_then(|r| dict_get(doc, r, b"XObject")).and_then(|o| as_dict(doc, o));
        let fonts = res.and_then(|r| dict_get(doc, r, b"Font")).and_then(|o| as_dict(doc, o));
        for op in &content.operations {
            let a = &op.operands;
            match op.operator.as_str() {
                "q" => saved.push((cur, font)),
                "Q" => {
                    if let Some((c, f)) = saved.pop() {
                        cur = c;
                        font = f;
                    }
                }
                "cm" if a.len() == 6 => {
                    if let Some(c) = cur {
                        let v: Option<Vec<f64>> = a.iter().map(num).collect();
                        if let Some(v) = v {
                            cur = Some(compose(&[v[0], v[1], v[2], v[3], v[4], v[5]], &c));
                        }
                    }
                }
                "Tf" if !a.is_empty() => {
                    font = match (&a[0], fonts) {
                        (Object::Name(n), Some(fs)) => fs.get(n).ok().and_then(|o| as_dict(doc, o)),
                        _ => None,
                    };
                }
                "Tj" | "TJ" | "'" | "\"" => {
                    if let Some(f) = font {
                        self.check_font(f);
                    }
                }
                "rg" | "RG" => {
                    self.f.rgb_device.insert(self.page);
                }
                "cs" | "CS" if !a.is_empty() => {
                    if nm(doc, &a[0]) == "DeviceRGB" {
                        self.f.rgb_device.insert(self.page);
                    }
                }
                "BDC" if !a.is_empty() => {
                    if nm(doc, &a[0]) == "OC" {
                        self.f.optional_content.insert(self.page);
                    }
                }
                "BI" => {
                    if let Some(Object::Stream(st)) = a.first() {
                        self.inline(&st.dict, cur.as_ref());
                    }
                }
                "Do" if !a.is_empty() => {
                    let (Object::Name(n), Some(xo)) = (&a[0], xobjs) else { continue };
                    let Ok(r) = xo.get(n) else { continue };
                    let id = match r {
                        Object::Reference(id) => Some(*id),
                        _ => None,
                    };
                    let Object::Stream(st) = deref(doc, r) else { continue };
                    let sub = dict_get(doc, &st.dict, b"Subtype").map(|o| nm(doc, o)).unwrap_or_default();
                    if sub == "Image" {
                        self.image(&st.dict, cur.as_ref());
                    } else if sub == "Form" {
                        if let Some(id) = id {
                            if stack.contains(&id) {
                                continue;
                            }
                        }
                        if let Some(g) = dict_get(doc, &st.dict, b"Group").and_then(|o| as_dict(doc, o)) {
                            if dict_get(doc, g, b"S").map(|o| nm(doc, o)).as_deref() == Some("Transparency") {
                                self.f.transparency.insert(self.page);
                            }
                        }
                        if st.dict.has(b"OC") {
                            self.f.optional_content.insert(self.page);
                        }
                        let mut sub_ctm = cur;
                        if let (Some(c), Some(m)) = (cur, dict_get(doc, &st.dict, b"Matrix").and_then(|o| as_array(doc, o))) {
                            if m.len() == 6 {
                                let v: Vec<f64> = m.iter().map(|o| num(deref(doc, o)).unwrap_or(0.0)).collect();
                                sub_ctm = Some(compose(&[v[0], v[1], v[2], v[3], v[4], v[5]], &c));
                            }
                        }
                        let body = st.decompressed_content().unwrap_or_else(|_| st.content.clone());
                        let sres = dict_get(doc, &st.dict, b"Resources").and_then(|o| as_dict(doc, o)).or(res);
                        let key = id.map(|i| i.0 as usize).unwrap_or(st as *const _ as usize);
                        if let Some(id) = id {
                            stack.push(id);
                        }
                        self.walk(&body, sres, key, sub_ctm, depth + 1, stack);
                        if id.is_some() {
                            stack.pop();
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Scan the given PDF pages (0-based; None = all).
pub fn scan(doc: &Document, pages: Option<&[usize]>) -> Findings {
    let ids = page_ids(doc);
    let mut sc = Scanner { doc, f: Findings::default(), page: 0, res_seen: HashSet::new() };
    let idx: Vec<usize> = pages.map(|p| p.to_vec()).unwrap_or_else(|| (0..ids.len()).collect());
    for i in idx {
        let Some(pid) = ids.get(i).cloned() else { continue };
        sc.page = i + 1;
        sc.f.scanned.insert(i + 1);
        let data = page_content(doc, pid).unwrap_or_default();
        let res = inherited(doc, pid, b"Resources").and_then(|o| as_dict(doc, o));
        let key = res.map(|r| r as *const _ as usize).unwrap_or(0);
        sc.walk(&data, res, key, Some(IDENTITY), 0, &mut vec![]);
    }
    sc.f
}

fn pages_txt(s: &Pages, sel: &BTreeSet<usize>) -> String {
    let pg: Vec<usize> = s.iter().filter(|p| sel.contains(p)).cloned().collect();
    if pg.is_empty() {
        return String::new();
    }
    let mut txt = pg.iter().take(6).map(|p| p.to_string()).collect::<Vec<_>>().join(", ");
    if pg.len() > 6 {
        txt.push('…');
    }
    tf("pf_pages", &[("pages", &txt)])
}

/// family: None (no standard) | x1a | x3 | x4. Returns [(level, text)].
/// The checks of the print PDF: level and text (with the pages it concerns).
pub fn evaluate(
    f: &Findings,
    family: Option<&str>,
    selected: &BTreeSet<usize>,
    src_intent_id: Option<&str>,
    out_intent_id: Option<&str>,
    encrypted: bool,
) -> Vec<(Level, String)> {
    evaluate_pages(f, family, selected, src_intent_id, out_intent_id, encrypted, false, false).into_iter().map(|(l, t, _)| (l, t)).collect()
}

/// Like `evaluate`, plus the source pages each check concerns (empty when not page specific).
/// `curves`: the export converts text to outlines; `cmyk`: it converts RGB to CMYK.
pub fn evaluate_pages(
    f: &Findings,
    family: Option<&str>,
    selected: &BTreeSet<usize>,
    src_intent_id: Option<&str>,
    out_intent_id: Option<&str>,
    encrypted: bool,
    curves: bool,
    cmyk: bool,
) -> Vec<(Level, String, Pages)> {
    let sel = selected;
    let mut out = vec![];
    let hit = |s: &Pages| s.iter().any(|p| sel.contains(p));
    let std = family.is_some();
    let err_or_warn = if std { Level::Error } else { Level::Warn };
    if encrypted {
        out.push((err_or_warn, t("pf_encrypted"), Pages::new()));
    }
    let missing: Vec<&String> = f.fonts_missing.iter().filter(|(_, pp)| hit(pp)).map(|(n, _)| n).collect();
    if !missing.is_empty() {
        let mut names = missing.iter().take(MIN_FONT_LIST).map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
        if missing.len() > MIN_FONT_LIST {
            names.push('…');
        }
        let pp: Pages = f.fonts_missing.values().flatten().filter(|p| sel.contains(p)).cloned().collect();
        out.push((err_or_warn, tf("pf_fonts", &[("fonts", &names)]), pp.clone()));
        if curves {
            out.push((Level::Warn, t("pf_fonts_curves_missing"), pp));
        }
    } else {
        out.push((Level::Ok, t(if curves { "pf_fonts_curves_ok" } else { "pf_fonts_ok" }), Pages::new()));
    }
    let rgb: Pages = f.rgb_device.union(&f.rgb_icc).cloned().collect();
    if cmyk && hit(&rgb) {
        out.push((Level::Ok, t("pf_rgb_convert") + &pages_txt(&rgb, sel), Pages::new()));
        for (pp, key) in [(&f.rgb_jpx, "pf_rgb_jpx"), (&f.rgb_mesh, "pf_rgb_mesh")] {
            if hit(pp) {
                out.push((err_or_warn, t(key) + &pages_txt(pp, sel), pp.intersection(sel).cloned().collect()));
            }
        }
    }
    if !cmyk && hit(&f.rgb_device) {
        out.push((err_or_warn, t("pf_rgb_device") + &pages_txt(&f.rgb_device, sel), f.rgb_device.intersection(sel).cloned().collect()));
    }
    if !cmyk && hit(&f.rgb_icc) {
        let lvl = if family == Some("x1a") {
            Level::Error
        } else if !std {
            Level::Warn
        } else {
            Level::Ok
        };
        out.push((lvl, t("pf_rgb_icc") + &pages_txt(&f.rgb_icc, sel), f.rgb_icc.intersection(sel).cloned().collect()));
    }
    if hit(&f.lab) {
        let lvl = if family == Some("x1a") { Level::Error } else { Level::Warn };
        out.push((lvl, t("pf_lab") + &pages_txt(&f.lab, sel), f.lab.intersection(sel).cloned().collect()));
    }
    if !(hit(&f.rgb_device) || hit(&f.rgb_icc) || hit(&f.lab)) {
        out.push((Level::Ok, t("pf_cmyk_ok"), Pages::new()));
    }
    let spots: Vec<&String> = f.spots.iter().filter(|(_, pp)| hit(pp)).map(|(n, _)| n).collect();
    if !spots.is_empty() {
        let l = spots.iter().take(8).map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
        out.push((Level::Info, tf("pf_spots", &[("spots", &l)]), Pages::new()));
    }
    for n in &spots {
        if let Some(sp) = spot_for(n) {
            if sp.technical {
                let txt = tf("pf_technical_spot", &[("spot", n), ("use", &t(&format!("spot_use_{}", sp.kind)))]);
                out.push((Level::Warn, txt + &pages_txt(&f.spots[*n], sel), f.spots[*n].intersection(sel).cloned().collect()));
            }
        }
    }
    if hit(&f.transparency) {
        let lvl = match family {
            Some("x1a") | Some("x3") => Level::Error,
            Some("x4") => Level::Ok,
            _ => Level::Info,
        };
        out.push((lvl, t("pf_transp") + &pages_txt(&f.transparency, sel), f.transparency.intersection(sel).cloned().collect()));
    }
    let old = matches!(family, Some("x1a") | Some("x3"));
    if hit(&f.jpx) && old {
        out.push((Level::Error, t("pf_jpx") + &pages_txt(&f.jpx, sel), f.jpx.intersection(sel).cloned().collect()));
    }
    if hit(&f.optional_content) && old {
        out.push((Level::Error, t("pf_layers") + &pages_txt(&f.optional_content, sel), f.optional_content.intersection(sel).cloned().collect()));
    }
    let low: Vec<(usize, f64)> = f.min_ppi.iter().filter(|(p, v)| sel.contains(p) && **v < LOW_PPI).map(|(p, v)| (*p, *v)).collect();
    let vals: Vec<f64> = f.min_ppi.iter().filter(|(p, _)| sel.contains(p)).map(|(_, v)| *v).collect();
    if !low.is_empty() {
        let mut worst = low[0];
        for x in &low {
            if x.1 < worst.1 {
                worst = *x;
            }
        }
        out.push((Level::Warn, tf("pf_ppi_low", &[("ppi", &worst.1.round()), ("page", &worst.0), ("limit", &LOW_PPI)]), low.iter().map(|x| x.0).collect()));
    } else if !vals.is_empty() {
        let m = vals.iter().cloned().fold(f64::INFINITY, f64::min);
        out.push((Level::Ok, tf("pf_ppi_ok", &[("ppi", &m.round())]), Pages::new()));
    }
    if let (Some(a), Some(b)) = (src_intent_id, out_intent_id) {
        if !a.is_empty() && !b.is_empty() && a != b {
            out.push((Level::Warn, tf("pf_intent_diff", &[("src", &a), ("out", &b)]), Pages::new()));
        }
    }
    out
}

/// Checks a layer PDF against the print PDF.
pub fn evaluate_layer(f: &Findings, layer: &Layer, layer_infos: &[PageInfo], base_infos: &[PageInfo], base_pages: &BTreeSet<usize>) -> Vec<(Level, String)> {
    let mut out = vec![];
    let n_layer = layer_infos.len();
    let pages: BTreeSet<usize> = if layer.pages == "first" {
        if n_layer > 0 { [1].into() } else { BTreeSet::new() }
    } else {
        let missing = base_pages.iter().filter(|p| **p > n_layer).count();
        if missing > 0 {
            out.push((Level::Warn, tf("lc_pages", &[("n", &n_layer), ("m", &base_pages.len())])));
        }
        base_pages.iter().filter(|p| **p <= n_layer).cloned().collect()
    };
    if n_layer == 0 {
        return vec![(Level::Error, t("err_no_pages"))];
    }
    let rf = match base_pages.iter().next() {
        Some(p) => &base_infos[p - 1],
        None => &base_infos[0],
    };
    let li = &layer_infos[0];
    let mmf = |v: f64| format!("{:.1}", v / 72.0 * 25.4);
    if (li.vis_w - rf.vis_w).abs() > 1.5 || (li.vis_h - rf.vis_h).abs() > 1.5 {
        out.push((Level::Warn, tf("lc_size", &[("lw", &mmf(li.vis_w)), ("lh", &mmf(li.vis_h)), ("pw", &mmf(rf.vis_w)), ("ph", &mmf(rf.vis_h))])));
    }
    let spots: Vec<&String> = f.spots.iter().filter(|(_, pp)| pp.iter().any(|p| pages.contains(p))).map(|(n, _)| n).collect();
    let want = layer.spot.trim();
    let found = spots.iter().take(5).map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
    if !want.is_empty() {
        if spots.iter().any(|s| s.to_lowercase() == want.to_lowercase()) {
            out.push((Level::Ok, tf("lc_spot_ok", &[("spot", &want)])));
        } else if !spots.is_empty() {
            out.push((Level::Warn, tf("lc_spot_other", &[("spot", &want), ("found", &found)])));
        } else {
            out.push((Level::Warn, tf("lc_spot_none", &[("spot", &want)])));
        }
    } else if !spots.is_empty() {
        out.push((Level::Ok, tf("lc_spots", &[("found", &found)])));
    } else {
        out.push((Level::Warn, t("lc_no_spot")));
    }
    let process = f.rgb_device.iter().chain(&f.rgb_icc).chain(&f.lab).any(|p| pages.contains(p));
    if process {
        out.push((Level::Info, t("lc_process")));
    }
    if layer.overprint {
        out.push((Level::Ok, t("lc_op_forced")));
    } else if f.overprint.iter().any(|p| pages.contains(p)) {
        out.push((Level::Ok, t("lc_op_ok")));
    } else {
        out.push((Level::Warn, t("lc_op_none")));
    }
    out
}
