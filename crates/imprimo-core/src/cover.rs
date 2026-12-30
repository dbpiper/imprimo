//! Cover with a spine for perfect (V2) and sewn binding.
//!
//!   spine width = leaves × caliper (thickness of one leaf),
//!   caliper     = grammage × bulk / 1000  (mm; bulk = volume of the paper, cm³/g)

use std::path::Path;

use lopdf::{Dictionary, Document, Object, Stream};

use crate::analyze::analyze;
use crate::export::{open_pdf, save, save_options};
use crate::fonts::{encode_str, make_font};
use crate::geom::*;
use crate::i18n::{get_language, t, tf};
use crate::pdf::{name, page_ids, page_to_form, rect_obj, text_obj, Copier};
use crate::ImposeError;

/// (key, grammage g/m², bulk)
pub const PAPERS: [(&str, f64, f64); 10] = [
    ("offset", 80.0, 1.25),
    ("offset", 90.0, 1.2),
    ("offset", 100.0, 1.2),
    ("offset", 120.0, 1.15),
    ("bulky", 80.0, 1.5),
    ("bulky", 100.0, 1.5),
    ("silk", 115.0, 1.0),
    ("silk", 135.0, 1.0),
    ("gloss", 115.0, 0.9),
    ("gloss", 135.0, 0.9),
];
pub const SIZE_TOL: f64 = 1.0 * MM;
pub const SPINE_TOL: f64 = 0.5;

pub fn caliper(grammage: f64, bulk: f64) -> f64 {
    grammage * bulk / 1000.0
}

pub fn spine_width(pages: usize, leaf_mm: f64) -> f64 {
    pages.div_ceil(2) as f64 * leaf_mm
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Crease lines of the cover in mm from the left trim edge (outside view).
pub fn crease_positions(w_mm: f64, spine_mm: f64, hinge_mm: f64) -> Vec<f64> {
    let mut out = vec![w_mm, w_mm + spine_mm];
    if hinge_mm > 0.0 {
        out = vec![w_mm - hinge_mm, w_mm, w_mm + spine_mm, w_mm + spine_mm + hinge_mm];
    }
    out.into_iter().map(round2).collect()
}

pub fn num_txt(v: f64) -> String {
    let s = crate::crease::fmt1(v);
    if get_language() == "sk" { s.replace('.', ",") } else { s }
}

fn boxes(page: &mut Dictionary, w: f64, h: f64, b: f64) {
    page.set("TrimBox", rect_obj(&[b, b, b + w, b + h]));
    page.set("BleedBox", rect_obj(&[0.0, 0.0, w + 2.0 * b, h + 2.0 * b]));
}

struct Builder {
    doc: Document,
    pages_id: lopdf::ObjectId,
    kids: Vec<Object>,
}

impl Builder {
    fn new() -> Builder {
        let mut doc = Document::with_version("1.6");
        let pages_id = doc.new_object_id();
        Builder { doc, pages_id, kids: vec![] }
    }
    fn add_page(&mut self, w: f64, h: f64, mut page: Dictionary, ops: &str) {
        let content = self.doc.add_object(Stream::new(Dictionary::new(), ops.chars().map(|c| c as u8).collect()));
        page.set("Type", name("Page"));
        page.set("Parent", Object::Reference(self.pages_id));
        page.set("MediaBox", rect_obj(&[0.0, 0.0, w, h]));
        page.set("Contents", Object::Reference(content));
        let id = self.doc.add_object(page);
        self.kids.push(Object::Reference(id));
    }
    fn finish(mut self, extra_root: Dictionary) -> Document {
        let mut pages = Dictionary::new();
        pages.set("Type", name("Pages"));
        pages.set("Count", Object::Integer(self.kids.len() as i64));
        pages.set("Kids", Object::Array(self.kids));
        self.doc.objects.insert(self.pages_id, Object::Dictionary(pages));
        let mut cat = extra_root;
        cat.set("Type", name("Catalog"));
        cat.set("Pages", Object::Reference(self.pages_id));
        let cat = self.doc.add_object(cat);
        self.doc.trailer.set("Root", Object::Reference(cat));
        self.doc
    }
}

/// An empty cover PDF with guides (a layer visible on screen, never printed).
pub fn write_template(path: &str, w_mm: f64, h_mm: f64, spine_mm: f64, bleed_mm: f64, hinge_mm: f64, spine_right: bool, info: &str) -> Result<(), ImposeError> {
    let (w, h, s, b) = (mm(w_mm), mm(h_mm), mm(spine_mm), mm(bleed_mm));
    let cw = 2.0 * w + s;
    let mut bl = Builder::new();
    let font = make_font(&mut bl.doc);

    let mut usage = Dictionary::new();
    let mut pr = Dictionary::new();
    pr.set("PrintState", name("OFF"));
    let mut vw = Dictionary::new();
    vw.set("ViewState", name("ON"));
    usage.set("Print", Object::Dictionary(pr));
    usage.set("View", Object::Dictionary(vw));
    let mut g = Dictionary::new();
    g.set("Type", name("OCG"));
    g.set("Name", text_obj(&t("cover_tpl_layer")));
    g.set("Usage", Object::Dictionary(usage));
    let ocg = bl.doc.add_object(g);

    let (x_left, x_spine, x_right) = (b, b + w, b + w + s);
    let safe = mm(5.0);
    let mut ops = vec!["/OC /G BDC q".to_string()];
    ops.push(format!("0.5 w 0 1 0 0 K {} S", re(&[0.25, 0.25, cw + 2.0 * b - 0.25, h + 2.0 * b - 0.25])));
    ops.push(format!("0.75 w 1 0 0 0 K {} S", re(&[b, b, b + cw, b + h])));
    ops.push("[1 2] 0 d 0.4 w 0 0 0 0.45 K".into());
    for x in [x_left, x_right] {
        ops.push(format!("{} S", re(&[x + safe, b + safe, x + w - safe, b + h - safe])));
    }
    ops.push("[4 2] 0 d 0.75 w 0 1 1 0 K".into());
    for x in [x_spine, x_right] {
        ops.push(format!("{} 0 m {} {} l S", n(x), n(x), n(h + 2.0 * b)));
    }
    if hinge_mm > 0.0 {
        let hh = mm(hinge_mm);
        ops.push("[1 1.5] 0 d".into());
        for x in [x_spine - hh, x_right + hh] {
            ops.push(format!("{} 0 m {} {} l S", n(x), n(x), n(h + 2.0 * b)));
        }
    }
    ops.push("[] 0 d".into());
    let text = |x: f64, y: f64, size: f64, s: &str, center: bool, rot: bool| -> String {
        let s = encode_str(s);
        let w = size * 0.5 * s.chars().count() as f64;
        if rot {
            return format!("BT /F1 {} Tf 0 1 -1 0 {} {} Tm ({s}) Tj ET", n(size), n(x + size * 0.35), n(y - w / 2.0));
        }
        format!("BT /F1 {} Tf {} {} Td ({s}) Tj ET", n(size), n(if center { x - w / 2.0 } else { x }), n(y))
    };
    ops.push("0 0 0 0.55 k".into());
    // seen from outside, the front cover is right of the spine; with the spine on the right, left
    let (left, right) = if spine_right { ("cover_tpl_front", "cover_tpl_back") } else { ("cover_tpl_back", "cover_tpl_front") };
    ops.push(text(x_left + w / 2.0, b + h / 2.0, 14.0, &t(left), true, false));
    ops.push(text(x_right + w / 2.0, b + h / 2.0, 14.0, &t(right), true, false));
    let size = (s * 0.6).clamp(4.0, 9.0);
    ops.push(text(x_spine + s / 2.0, b + h / 2.0, size, &tf("cover_tpl_spine", &[("s", &num_txt(spine_mm))]), true, true));
    if !info.is_empty() {
        ops.push(text(x_left + safe, b + safe + 2.0, 6.0, info, false, false));
    }
    ops.push("Q EMC".into());

    let mut page = Dictionary::new();
    boxes(&mut page, cw, h, b);
    let mut res = Dictionary::new();
    let mut fd = Dictionary::new();
    fd.set("F1", Object::Reference(font));
    res.set("Font", Object::Dictionary(fd));
    let mut props = Dictionary::new();
    props.set("G", Object::Reference(ocg));
    res.set("Properties", Object::Dictionary(props));
    page.set("Resources", Object::Dictionary(res));
    bl.add_page(cw + 2.0 * b, h + 2.0 * b, page, &ops.join("\n"));

    let arr = Object::Array(vec![Object::Reference(ocg)]);
    let mut as_d = Dictionary::new();
    as_d.set("Event", name("Print"));
    as_d.set("OCGs", arr.clone());
    as_d.set("Category", Object::Array(vec![name("Print")]));
    let mut d = Dictionary::new();
    d.set("Order", arr.clone());
    d.set("ON", arr.clone());
    d.set("AS", Object::Array(vec![Object::Dictionary(as_d)]));
    let mut ocp = Dictionary::new();
    ocp.set("OCGs", arr);
    ocp.set("D", Object::Dictionary(d));
    let mut root = Dictionary::new();
    root.set("OCProperties", Object::Dictionary(ocp));
    let mut doc = bl.finish(root);
    let mut info_d = Dictionary::new();
    info_d.set("Title", text_obj(&t("cover_tpl_title")));
    let iid = doc.add_object(info_d);
    doc.trailer.set("Info", Object::Reference(iid));
    let so = save_options(&mut doc, "1.6");
    save(&mut doc, Path::new(path), so)
}

#[derive(Debug, Clone)]
pub struct CoverResult {
    pub path: String,
    pub spine_mm: f64,
    pub two_sided: bool,
    pub blank_spine: bool,
    pub warnings: Vec<String>,
}

fn err_size(w: f64, h: f64, w_mm: f64, h_mm: f64) -> ImposeError {
    ImposeError(tf(
        "cover_err_size",
        &[("w", &format!("{:.1}", to_mm(w))), ("h", &format!("{:.1}", to_mm(h))), ("bw", &num_txt(w_mm)), ("bh", &num_txt(h_mm))],
    ))
}

/// Opened cover (back | spine | front) from `src_path`: 1–2 pages of the whole cover,
/// 2 pages (front, back) or 4 pages (front, inside front, inside back, back).
/// With `spine_right` (books read right to left) it is front | spine | back.
pub fn assemble(src_path: &str, out_path: &str, w_mm: f64, h_mm: f64, spine_mm: f64, spine_right: bool) -> Result<CoverResult, ImposeError> {
    let (w, h) = (mm(w_mm), mm(h_mm));
    let mut s = mm(spine_mm);
    let mut warnings = vec![];
    let src = open_pdf(src_path)?;
    let infos = analyze(&src, 0.0, false)?;
    let p0 = infos.first().ok_or_else(|| ImposeError(t("err_no_pages")))?;
    if (p0.vis_h - h).abs() > SIZE_TOL {
        return Err(err_size(p0.vis_w, p0.vis_h, w_mm, h_mm));
    }
    let whole = p0.vis_w > 1.5 * w;
    if whole {
        if infos.len() > 2 {
            return Err(ImposeError(tf("cover_err_pages_whole", &[("n", &infos.len())])));
        }
        s = p0.vis_w - 2.0 * w;
        if s < -EPS {
            return Err(err_size(p0.vis_w, p0.vis_h, w_mm, h_mm));
        }
        if (to_mm(s) - spine_mm).abs() > SPINE_TOL {
            warnings.push(tf("cover_warn_spine", &[("pdf", &num_txt(to_mm(s))), ("calc", &num_txt(spine_mm))]));
        }
    } else {
        if (p0.vis_w - w).abs() > SIZE_TOL {
            return Err(err_size(p0.vis_w, p0.vis_h, w_mm, h_mm));
        }
        if infos.len() != 2 && infos.len() != 4 {
            return Err(ImposeError(tf("cover_err_pages", &[("n", &infos.len())])));
        }
    }
    for i in &infos[1..] {
        if (i.vis_w - p0.vis_w).abs() > SIZE_TOL || (i.vis_h - p0.vis_h).abs() > SIZE_TOL {
            return Err(ImposeError(t("cover_err_mixed")));
        }
    }
    let b = infos.iter().map(|i| i.bleed_avail).fold(f64::INFINITY, f64::min).max(0.0).min(mm(5.0));
    let cw = 2.0 * w + s;
    let full = [0.0, 0.0, cw + 2.0 * b, h + 2.0 * b];
    let left = [0.0, 0.0, b + w, h + 2.0 * b];
    let right = [b + w + s, 0.0, cw + 2.0 * b, h + 2.0 * b];
    let pair = |l: usize, r: usize| {
        let (l, r) = if spine_right { (r, l) } else { (l, r) };
        vec![(l, b, left), (r, b + w + s, right)]
    };
    let sides: Vec<Vec<(usize, f64, Rect)>> = if whole {
        let mut v = vec![vec![(0, b, full)]];
        if infos.len() == 2 {
            v.push(vec![(1, b, full)]);
        }
        v
    } else if infos.len() == 2 {
        vec![pair(1, 0)]
    } else {
        vec![pair(3, 0), pair(1, 2)]
    };

    let mut bl = Builder::new();
    let mut cp = Copier::new(&src);
    let pids = page_ids(&src);
    let mut forms = std::collections::HashMap::new();
    for side in &sides {
        let mut xo = Dictionary::new();
        let mut ops = vec![];
        for &(i, x, clip) in side {
            let info = &infos[i];
            let fid = match forms.get(&i) {
                Some(id) => *id,
                None => {
                    let id = page_to_form(&mut bl.doc, &mut cp, pids[info.pdf_page], &info.media).map_err(ImposeError)?;
                    forms.insert(i, id);
                    id
                }
            };
            xo.set(format!("P{i}"), Object::Reference(fid));
            let m = chain(&[info.r, translate(x, b)]);
            ops.push(format!("q {} W n {} cm {} W n /P{i} Do Q", re(&clip), mat(&m), re(&info.limit)));
        }
        let mut page = Dictionary::new();
        boxes(&mut page, cw, h, b);
        let mut res = Dictionary::new();
        res.set("XObject", Object::Dictionary(xo));
        page.set("Resources", Object::Dictionary(res));
        bl.add_page(cw + 2.0 * b, h + 2.0 * b, page, &ops.join("\n"));
    }
    let mut root = Dictionary::new();
    if let Ok(oi) = src.catalog().and_then(|c| c.get(b"OutputIntents")) {
        let oi = oi.clone();
        root.set("OutputIntents", cp.copy(&mut bl.doc, &oi));
    }
    if b < mm(3.0) - EPS {
        warnings.push(tf("cover_warn_bleed", &[("b", &num_txt(to_mm(b)))]));
    }
    let mut doc = bl.finish(root);
    let so = save_options(&mut doc, if src.version.as_str() > "1.5" { &src.version } else { "1.5" });
    save(&mut doc, Path::new(out_path), so)?;
    Ok(CoverResult { path: out_path.into(), spine_mm: round2(to_mm(s)), two_sided: sides.len() == 2, blank_spine: !whole, warnings })
}

fn free_name(path: &Path) -> std::path::PathBuf {
    let stem = path.with_extension("");
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "pdf".into());
    let mut out = path.to_path_buf();
    let mut n = 2;
    while out.exists() {
        out = std::path::PathBuf::from(format!("{}-{n}.{ext}", stem.display()));
        n += 1;
    }
    out
}

/// A cover ready for imposing: a whole opened cover is used as it is; front and back as
/// separate pages are joined into “<name>_cover.pdf” next to the source (never overwritten).
pub fn prepare(src_path: &str, w_mm: f64, h_mm: f64, spine_mm: f64, spine_right: bool) -> Result<CoverResult, ImposeError> {
    let src = open_pdf(src_path)?;
    let infos = analyze(&src, 0.0, false)?;
    let whole = infos.first().is_some_and(|p| p.vis_w > 1.5 * mm(w_mm));
    if !whole {
        let stem = Path::new(src_path).with_extension("");
        let out = free_name(Path::new(&format!("{}{}.pdf", stem.display(), t("cover_file_sfx"))));
        return assemble(src_path, &out.to_string_lossy(), w_mm, h_mm, spine_mm, spine_right);
    }
    let tmp = free_name(&std::env::temp_dir().join("imprimo_cover_check.pdf"));
    let res = assemble(src_path, &tmp.to_string_lossy(), w_mm, h_mm, spine_mm, spine_right);
    let _ = std::fs::remove_file(&tmp);
    let mut res = res?;
    res.path = src_path.into();
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Source pages of every cover side, from left to right.
    fn sides(pages: usize, spine_right: bool) -> Vec<Vec<usize>> {
        let dir = std::env::temp_dir().join(format!("imprimo-cover-{}-{pages}-{spine_right}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, out) = (dir.join("in.pdf"), dir.join("out.pdf"));
        let mut bl = Builder::new();
        for _ in 0..pages {
            bl.add_page(mm(100.0), mm(150.0), Dictionary::new(), "");
        }
        bl.finish(Dictionary::new()).save(&src).unwrap();
        assemble(&src.to_string_lossy(), &out.to_string_lossy(), 100.0, 150.0, 8.0, spine_right).unwrap();
        let doc = open_pdf(&out.to_string_lossy()).unwrap();
        let res = page_ids(&doc)
            .into_iter()
            .map(|id| {
                let ops = String::from_utf8(crate::pdf::page_content(&doc, id).unwrap()).unwrap();
                let mut placed: Vec<(f64, usize)> = ops
                    .lines()
                    .filter(|l| l.contains(" Do"))
                    .map(|l| {
                        let x = l.split(" cm").next().unwrap().split_whitespace().rev().nth(1).unwrap().parse().unwrap();
                        (x, l.split("/P").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap())
                    })
                    .collect();
                placed.sort_by(|a, b| a.0.total_cmp(&b.0));
                placed.into_iter().map(|p| p.1).collect()
            })
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        res
    }

    #[test]
    fn front_cover_beside_the_right_side_of_the_spine() {
        // pages: front, back – or front, inside front, inside back, back
        assert_eq!(sides(2, false), [[1, 0]]);
        assert_eq!(sides(2, true), [[0, 1]]);
        assert_eq!(sides(4, false), [[3, 0], [1, 2]]);
        assert_eq!(sides(4, true), [[0, 3], [2, 1]]);
    }
}
