//! Fast preview (the same idea as the Python preview.py): every source page is rendered
//! once by pdfium into a bitmap and cached; sheets are composed from those bitmaps with
//! affine transforms (tiny-skia). Only the marks (crop marks, targets, slug, guides) are
//! rendered as a small PDF per sheet. Changing settings never decodes the images again.
//!
//! All pdfium work happens in one worker thread; the UI sends requests and gets images
//! back. Only the newest request is rendered (older ones are dropped).

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender, SyncSender};
use std::sync::Arc;

use imprimo_core::analyze::PageInfo;
use imprimo_core::cmyk::Cmyk;
use imprimo_core::geom::{chain, compose, map_rect, translate, Matrix, Rect};
use imprimo_core::plan::{bleed_patches, Plan, Side};
use imprimo_core::render::{render_sources, PageMap, RenderOptions};
use imprimo_core::Settings;
use pdfium_render::prelude::*;
use tiny_skia::{FilterQuality, Paint, Pattern, Pixmap, PixmapPaint, SpreadMode, Transform};

const LEVELS: [f64; 9] = [0.25, 0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0]; // pixels per point
const MAX_SIDE: f64 = 8000.0;
const BUDGET: usize = 700 << 20;
/// (highest bitmap level, longest image side in px) of the preview proxies
const PROXY_STEPS: [(f64, u32); 3] = [(0.5, 600), (2.0, 1200), (99.0, 2400)];

/// Big JPEGs make pdfium slow (it decodes and color-converts every pixel even for a tiny
/// preview). A proxy is a one-page copy of the page whose JPEGs are downscaled while they
/// are decoded (IDCT scaling, like Pillow's draft) – same color space, uncompressed.
/// Exported PDFs always use the original. Returns the proxy PDF, or None if not needed.
/// With `cmyk`, the (small) copy is then converted to CMYK – there is always a proxy.
pub fn make_proxy(src: &lopdf::Document, page: usize, cap: u32, invert_cmyk: bool, cmyk: Option<&Cmyk>) -> Option<Vec<u8>> {
    use imprimo_core::pdf::{inherited, page_ids, Copier};
    use lopdf::{Dictionary, Document, Object};
    let pid = *page_ids(src).get(page)?;
    let mut out = Document::with_version("1.7");
    let pages_id = out.new_object_id();
    let mut cp = Copier::new(src);
    let pd = src.get_dictionary(pid).ok()?;
    let mut nd = cp.copy_dict(&mut out, pd);
    for k in [&b"MediaBox"[..], b"CropBox", b"Rotate", b"Resources"] {
        if !nd.has(k) {
            if let Some(v) = inherited(src, pid, k) {
                let v = cp.copy(&mut out, &v.clone());
                nd.set(k.to_vec(), v);
            }
        }
    }
    nd.set("Parent", Object::Reference(pages_id));
    nd.remove(b"Annots");
    let page_ref = out.add_object(nd);
    let mut changed = false;
    for obj in out.objects.values_mut() {
        let Object::Stream(st) = obj else { continue };
        if !matches!(st.dict.get(b"Subtype"), Ok(Object::Name(n)) if n == b"Image") {
            continue;
        }
        let dct = match st.dict.get(b"Filter") {
            Ok(Object::Name(n)) => n == b"DCTDecode",
            Ok(Object::Array(a)) => a.len() == 1 && matches!(&a[0], Object::Name(n) if n == b"DCTDecode"),
            _ => false,
        };
        let num = |k: &[u8]| st.dict.get(k).ok().and_then(imprimo_core::pdf::num).unwrap_or(0.0) as u32;
        let (w, h) = (num(b"Width"), num(b"Height"));
        if w.max(h) <= cap || num(b"BitsPerComponent") != 8 {
            continue;
        }
        if !dct {
            // Flate / uncompressed images and soft masks: box-downscaled
            let flate_only = match st.dict.get(b"Filter") {
                Ok(Object::Name(n)) => n == b"FlateDecode",
                Ok(Object::Array(a)) => a.iter().all(|f| matches!(f, Object::Name(n) if n == b"FlateDecode")),
                Err(_) => true,
                _ => false,
            };
            if !flate_only || st.dict.has(b"DecodeParms") && st.dict.has(b"Filter") && !matches!(st.dict.get(b"DecodeParms"), Ok(Object::Null)) {
                if !flate_only {
                    continue;
                }
            }
            let Ok(data) = (if st.dict.has(b"Filter") { st.decompressed_content() } else { Ok(st.content.clone()) }) else { continue };
            let px = (w * h) as usize;
            if px == 0 || data.len() < px || data.len() % px != 0 {
                continue;
            }
            let nc = data.len() / px;
            let k = w.max(h).div_ceil(cap).max(2);
            let (nw, nh) = (w.div_ceil(k), h.div_ceil(k));
            let mut out = vec![0u8; (nw * nh) as usize * nc];
            for y in 0..nh {
                for x in 0..nw {
                    let mut acc = [0u32; 8];
                    let mut cnt = 0u32;
                    for yy in (y * k)..((y + 1) * k).min(h) {
                        for xx in (x * k)..((x + 1) * k).min(w) {
                            let o = ((yy * w + xx) as usize) * nc;
                            for c in 0..nc.min(8) {
                                acc[c] += data[o + c] as u32;
                            }
                            cnt += 1;
                        }
                    }
                    let o = ((y * nw + x) as usize) * nc;
                    for c in 0..nc.min(8) {
                        out[o + c] = (acc[c] / cnt.max(1)) as u8;
                    }
                }
            }
            st.dict.set("Width", Object::Integer(nw as i64));
            st.dict.set("Height", Object::Integer(nh as i64));
            st.set_plain_content(out);
            st.allows_compression = false;
            changed = true;
            continue;
        }
        let mut dec = jpeg_decoder::Decoder::new(std::io::Cursor::new(&st.content));
        if dec.read_info().is_err() {
            continue;
        }
        let f = w.max(h) as f64 / cap as f64;
        let _ = dec.scale(((w as f64 / f) as u16).max(1), ((h as f64 / f) as u16).max(1));
        let Ok(mut data) = dec.decode() else { continue };
        let Some(info) = dec.info() else { continue };
        if info.pixel_format == jpeg_decoder::PixelFormat::L16 {
            continue;
        }
        if info.pixel_format == jpeg_decoder::PixelFormat::CMYK32 && invert_cmyk {
            for v in data.iter_mut() {
                *v = 255 - *v;
            }
        }
        st.dict.remove(b"Filter");
        st.dict.remove(b"DecodeParms");
        st.dict.remove(b"SMaskInData");
        st.dict.set("Width", Object::Integer(info.width as i64));
        st.dict.set("Height", Object::Integer(info.height as i64));
        st.set_plain_content(data);
        st.allows_compression = false;
        changed = true;
    }
    if !changed && cmyk.is_none() {
        return None;
    }
    let mut pages = Dictionary::new();
    pages.set("Type", Object::Name(b"Pages".to_vec()));
    pages.set("Count", Object::Integer(1));
    pages.set("Kids", Object::Array(vec![Object::Reference(page_ref)]));
    out.objects.insert(pages_id, Object::Dictionary(pages));
    let mut cat = Dictionary::new();
    cat.set("Type", Object::Name(b"Catalog".to_vec()));
    cat.set("Pages", Object::Reference(pages_id));
    let cat = out.add_object(cat);
    out.trailer.set("Root", Object::Reference(cat));
    if let Some(c) = cmyk {
        c.convert(&mut out);
    }
    let mut bytes = vec![];
    out.save_to(&mut bytes).ok()?;
    Some(bytes)
}

/// One PDF drawn in the preview: the print or a layer.
#[derive(Clone)]
pub struct PreviewSource {
    pub path: PathBuf,
    pub doc: Option<Arc<lopdf::Document>>, // for the JPEG proxies
    pub infos: Arc<Vec<PageInfo>>,
    pub map: PageMap,
    pub opacity: f32,
    pub fill: (String, f64), // generated bleed: (method, bleed in pt)
    pub cmyk: Option<Arc<Cmyk>>, // drawn as it will be after RGB → CMYK
}

impl PreviewSource {
    /// Names the bitmaps of this source in the cache.
    fn key(&self) -> PathBuf {
        match &self.cmyk {
            Some(c) => {
                let mut p = self.path.clone().into_os_string();
                p.push(format!("\0{:x}", c.id));
                p.into()
            }
            None => self.path.clone(),
        }
    }

    fn page_for(&self, i: usize) -> Option<usize> {
        match self.map {
            PageMap::Same => Some(i),
            PageMap::Upto => (i < self.infos.len()).then_some(i),
            PageMap::First => (!self.infos.is_empty()).then_some(0),
        }
    }
}

#[derive(Clone)]
pub struct Frame {
    pub plan: Arc<Plan>,
    pub settings: Settings,
    pub sources: Vec<PreviewSource>,
    pub guides: bool,
    pub no_crease_guides: bool,
    pub filename: String,
    pub tags: Option<Tags>,
    /// Separations mode (MuPDF): what to show
    pub seps: Option<crate::seps::SepView>,
    /// Problem images to outline: (side, kind 0 RGB / 1 low resolution, sheet rectangle).
    pub problems: Vec<(usize, u8, [f64; 4])>,
    /// RGB → CMYK on export: the separations show the result
    pub cmyk: Option<Arc<Cmyk>>,
}

/// Page tags: a small dark tag in the top-left corner of every page – ▲ points to the head
/// of the page, then the page number and the page size. The tag turns with the page.
#[derive(Clone)]
pub struct Tags {
    pub blank: String,
    pub labels: Vec<String>,        // per page index: "3", or the gang letter "B"
    pub jobs: Vec<Option<usize>>,   // gang run: job of every page (its color)
    pub halves: Vec<String>,        // split spreads: "page 3 · left half", "" otherwise
    pub issues: Vec<u8>,            // preflight: 0 fine, 1 warning, 2 error ("!" next to the tag)
    pub show_labels: bool,          // false: only the "!" badges (Numbers off, Warnings on)
    pub dpr: f64,
}

pub enum Request {
    /// One side at the given view: device px size, sheet→device matrix (y down).
    Sheet { frame: Frame, side: usize, w: u32, h: u32, s2w: Matrix, bg: [u8; 3], token: u64 },
    /// Thumbnails of all sides (each fitted into `size` px).
    Overview { frame: Frame, size: u32, token: u64, first: usize },
    /// Thumbnails of the sheet sides for the left panel (Sheets tab), low priority, resumable.
    SideThumbs { frame: Frame, size: u32, token: u64 },
    /// Thumbnails of the source pages (left panel), each fitted into `size` px.
    Pages { source: PreviewSource, size: u32, token: u64 },
    /// The inks at one place of a side (sheet coordinates): the Color tool.
    Ink { frame: Frame, side: usize, at: (f64, f64), token: u64 },
    /// Forget the cached bitmaps (a file was closed or replaced).
    Clear,
    /// All pages of a PDF in strips, for the printer (see `print_strips`).
    Print { path: PathBuf, w: i32, h: i32, turn: bool, out: SyncSender<Result<Strip, String>> },
}

/// Some rows of a page, 4 bytes per pixel (B, G, R, unused), on white.
pub struct Strip {
    pub page: usize,
    pub y: i32,
    pub rows: i32,
    pub data: Vec<u8>,
}

static PRINT: std::sync::OnceLock<std::sync::Mutex<Sender<Request>>> = std::sync::OnceLock::new();

/// Every page drawn `w` × `h` px (`turn`: by 90° clockwise first), from the top in strips.
/// None when the preview does not run (no pdfium).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn print_strips(path: PathBuf, w: i32, h: i32, turn: bool) -> Option<Receiver<Result<Strip, String>>> {
    let (out, rx) = std::sync::mpsc::sync_channel(2);
    PRINT.get()?.lock().ok()?.send(Request::Print { path, w, h, turn, out }).ok()?;
    Some(rx)
}

fn draw_strips(b: &dyn PdfiumLibraryBindings, path: &Path, w: i32, h: i32, turn: bool, out: &SyncSender<Result<Strip, String>>) -> Result<(), String> {
    const ROWS: i32 = 512;
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    // SAFETY: the buffers live longer than the bitmaps and the document made from them
    unsafe {
        let doc = b.FPDF_LoadMemDocument64(&bytes, None);
        if doc.is_null() {
            return Err("pdfium: document".into());
        }
        let mut res = Ok(());
        'pages: for page in 0..b.FPDF_GetPageCount(doc) {
            let pg = b.FPDF_LoadPage(doc, page);
            if pg.is_null() {
                res = Err(format!("pdfium: page {}", page + 1));
                break;
            }
            let mut y = 0;
            while y < h {
                let rows = ROWS.min(h - y);
                let mut data = vec![255u8; w as usize * rows as usize * 4];
                let bm = b.FPDFBitmap_CreateEx(w, rows, 3 /* BGRx */, data.as_mut_ptr() as *mut c_void, w * 4);
                // 0x01 annotations, 0x800 for printing
                b.FPDF_RenderPageBitmap(bm, pg, 0, -y, w, h, turn as i32, 0x01 | 0x800);
                b.FPDFBitmap_Destroy(bm);
                if out.send(Ok(Strip { page: page as usize, y, rows, data })).is_err() {
                    b.FPDF_ClosePage(pg);
                    break 'pages; // the printer gave up
                }
                y += rows;
            }
            b.FPDF_ClosePage(pg);
        }
        b.FPDF_CloseDocument(doc);
        res
    }
}

pub enum Reply {
    Sheet { img: Pixmap, token: u64 },
    Thumb { index: usize, img: Pixmap, token: u64 },
    Page { index: usize, img: Pixmap, token: u64 },
    SideThumb { index: usize, img: Pixmap, token: u64 },
    /// Separations: the plates under the view (for the values under the cursor) and the
    /// coverage of the whole side (plates, %, highest total ink and where on the sheet)
    Seps { plates: Arc<crate::seps::Plates>, coverage: Vec<f32>, names: Vec<String>, rgb: Vec<[f32; 3]>, max: f32, at: (f64, f64), token: u64 },
    /// Names of the inks, their screen colors and values in %; None = could not be read.
    #[allow(clippy::type_complexity)]
    Ink { value: Option<(Vec<String>, Vec<[f32; 3]>, Vec<f32>)>, token: u64 },
    Error(String),
}

pub struct Preview {
    tx: Sender<Request>,
}

impl Preview {
    pub fn start(on_reply: impl Fn(Reply) + Send + 'static) -> Result<Preview, String> {
        let lib = load_pdfium()?;
        let (tx, rx) = channel::<Request>();
        let _ = PRINT.set(std::sync::Mutex::new(tx.clone()));
        std::thread::Builder::new()
            .name("preview".into())
            .spawn(move || worker(lib, rx, on_reply))
            .map_err(|e| e.to_string())?;
        Ok(Preview { tx })
    }

    pub fn send(&self, r: Request) {
        let _ = self.tx.send(r);
    }
}

/// pdfium next to the executable (app bundle / zip), in vendor/ (development) or system-wide.
fn load_pdfium() -> Result<Box<dyn PdfiumLibraryBindings>, String> {
    let name = Pdfium::pdfium_platform_library_name();
    let mut dirs: Vec<PathBuf> = vec![];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.to_path_buf());
            dirs.push(d.join("lib"));
            dirs.push(d.join("../Frameworks")); // macOS .app
        }
    }
    let plat = if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") { "mac-arm64" } else { "mac-x64" }
    } else if cfg!(windows) {
        "win-x64"
    } else {
        "linux-x64"
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium").join(plat);
    dirs.push(root.join("lib"));
    dirs.push(root.join("bin"));
    if cfg!(target_os = "macos") {
        // the universal pdfium of the macOS package (tools/fetch_pdfium.sh mac-univ) works too
        dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium/mac-univ/lib"));
    }
    for d in &dirs {
        let p = d.join(&name);
        if p.exists() {
            let r = Pdfium::bind_to_library(&p).map_err(|e| format!("pdfium {}: {e}", p.display()));
            crate::crash::diag(format!("pdfium {}: {}", p.display(), if r.is_ok() { "loaded".into() } else { r.as_ref().err().cloned().unwrap_or_default() }));
            return r;
        }
    }
    crate::crash::diag(format!("pdfium not next to the app, searched {dirs:?}"));
    Pdfium::bind_to_system_library().map_err(|e| format!("pdfium not found ({e})"))
}

struct Doc {
    handle: FPDF_DOCUMENT,
    _bytes: Option<Vec<u8>>,
}

struct Raster {
    img: Arc<Pixmap>,
    media: Rect,
}

/// IMPRIMO_TIMING=1 prints how long every part of the preview takes (stderr).
fn timing() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var_os("IMPRIMO_TIMING").is_some())
}

#[derive(Default)]
struct Stats {
    renders: usize,
    render_ms: f64,
    compose_ms: f64,
    overlay_ms: f64,
}

type Wanted = (PathBuf, Option<Arc<lopdf::Document>>, usize, f64);

struct Worker {
    stats: Stats,
    /// sharper bitmaps to render after the first, quick reply
    wanted: Vec<Wanted>,
    b: Box<dyn PdfiumLibraryBindings>,
    docs: HashMap<PathBuf, Doc>,
    proxies: HashMap<(PathBuf, usize, u32), Option<Doc>>,
    cache: Vec<((PathBuf, usize, u32), Raster)>, // LRU: oldest first; level as ‰
    size: usize,
    /// sources drawn in CMYK: their file and conversion
    cmyk: HashMap<PathBuf, (PathBuf, Arc<Cmyk>)>,
    mupdf: Option<crate::seps::Mupdf>,
    /// the imposed side as a PDF for MuPDF, and its coverage: (plan, side, settings) key
    /// what `sep_doc` was made from: kept, so that its address (the key) is not used again
    sep_of: Option<(Arc<Plan>, Arc<lopdf::Document>)>,
    sep_doc: Option<(String, Arc<Vec<u8>>, (Vec<f32>, Vec<String>, Vec<[f32; 3]>, f32, (f64, f64)))>,
}

fn worker(b: Box<dyn PdfiumLibraryBindings>, rx: Receiver<Request>, on_reply: impl Fn(Reply)) {
    unsafe { b.FPDF_InitLibrary() };
    crate::crash::diag("preview worker started");
    let mut w = Worker { stats: Stats::default(), wanted: vec![], b, docs: HashMap::new(), proxies: HashMap::new(), cache: vec![], size: 0, cmyk: HashMap::new(), mupdf: None, sep_doc: None, sep_of: None };
    let mut pending: Vec<Request> = vec![];
    let mut page_job: Option<(PreviewSource, u32, u64, usize)> = None;
    let mut side_job: Option<(Frame, u32, u64, usize)> = None;
    loop {
        if pending.is_empty() && page_job.is_none() && side_job.is_none() {
            match rx.recv() {
                Ok(r) => pending.push(r),
                Err(_) => return,
            }
        }
        pending.extend(rx.try_iter());
        // only the newest request of each kind counts
        let mut sheet = None;
        let mut overview = None;
        let mut pages = None;
        let mut ink = None;
        let mut clear = false;
        for r in pending.drain(..) {
            match r {
                Request::Clear => clear = true,
                Request::Print { path, w: pw, h: ph, turn, out } => {
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| draw_strips(w.b.as_ref(), &path, pw, ph, turn, &out)));
                    if let Err(e) = r.unwrap_or_else(|_| Err("pdfium crashed".into())) {
                        let _ = out.send(Err(e));
                    }
                }
                r @ Request::Pages { .. } => pages = Some(r),
                Request::Ink { frame, side, at, token } => ink = Some((frame, side, at, token)),
                r @ Request::Sheet { .. } => sheet = Some(r),
                r @ Request::Overview { .. } => overview = Some(r),
                Request::SideThumbs { frame, size, token } => side_job = Some((frame, size, token, 0)),
            }
        }
        if clear {
            w.clear();
            if pages.is_none() {
                page_job = None;
            }
        }
        // separations: MuPDF instead of the normal sheet (the request is taken only then)
        let is_seps = matches!(&sheet, Some(Request::Sheet { frame, .. }) if frame.seps.is_some());
        if let Some(Request::Sheet { frame, side, w: pw, h: ph, s2w, bg, token }) = if is_seps { sheet.take() } else { None } {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.sep_sheet(&frame, side, pw, ph, &s2w, bg)));
            match res {
                Ok(Ok((img, plates, st))) => {
                    on_reply(Reply::Sheet { img, token });
                    on_reply(Reply::Seps { plates, coverage: st.0, names: st.1, rgb: st.2, max: st.3, at: st.4, token });
                }
                Ok(Err(e)) => on_reply(Reply::Error(e)),
                Err(_) => on_reply(Reply::Error("separations crashed".into())),
            }
        }
        if let Some((frame, side, at, token)) = ink {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.ink(&frame, side, at)));
            on_reply(Reply::Ink { value: res.ok().and_then(|r| r.ok()), token });
        }
        if let Some(Request::Sheet { frame, side, w: pw, h: ph, s2w, bg, token }) = sheet {
            w.wanted.clear();
            let t0 = std::time::Instant::now();
            crate::crash::diag(format!("sheet {token}: {pw}x{ph}"));
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.sheet(&frame, side, pw, ph, &s2w, bg)));
            match res {
                Ok(Ok(img)) => {
                    crate::crash::diag(format!("sheet {token}: ok {}x{} in {} ms", img.width(), img.height(), t0.elapsed().as_millis()));
                    on_reply(Reply::Sheet { img, token })
                }
                Ok(Err(e)) => {
                    crate::crash::diag(format!("sheet {token}: error {e}"));
                    on_reply(Reply::Error(e))
                }
                Err(_) => {
                    crate::crash::diag(format!("sheet {token}: crashed"));
                    on_reply(Reply::Error("preview crashed".into()))
                }
            }
            // sharpen: render the wanted bitmaps unless the user already moved on
            let wanted = std::mem::take(&mut w.wanted);
            if !wanted.is_empty() {
                let mut sharpened = false;
                for (path, doc, page, level) in wanted {
                    pending.extend(rx.try_iter());
                    if !pending.is_empty() {
                        break;
                    }
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.raster(&path, doc.as_deref(), page, level)));
                    sharpened |= matches!(r, Ok(Ok(_)));
                }
                pending.extend(rx.try_iter());
                if sharpened && pending.is_empty() {
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.sheet(&frame, side, pw, ph, &s2w, bg)));
                    if let Ok(Ok(img)) = res {
                        on_reply(Reply::Sheet { img, token });
                    }
                    w.wanted.clear();
                }
            }
        }
        if let Some(Request::Overview { frame, size, token, first }) = overview {
            let t0 = std::time::Instant::now();
            let n = frame.plan.sides.len();
            let mut done = 0;
            // the current sheet first, then the ones after it
            for k in 0..n {
                let i = (first + k) % n.max(1);
                // a newer request (zoom, another sheet, new settings) stops the old thumbnails
                pending.extend(rx.try_iter());
                if !pending.is_empty() {
                    break;
                }
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.thumb(&frame, i, size)));
                if let Ok(Ok(img)) = res {
                    on_reply(Reply::Thumb { index: i, img, token });
                }
                done += 1;
            }
            if timing() {
                eprintln!("overview {done}/{n} thumbnails: {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        // sheet thumbnails (left panel, Sheets tab): resumed after every newer request
        if let Some((frame, size, token, mut next)) = side_job.take() {
            let n = frame.plan.sides.len();
            while next < n {
                pending.extend(rx.try_iter());
                if !pending.is_empty() {
                    break;
                }
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.thumb(&frame, next, size)));
                match res {
                    Ok(Ok(img)) => on_reply(Reply::SideThumb { index: next, img, token }),
                    other if timing() => eprintln!("side thumb {next}: {:?}", other.map(|r| r.err())),
                    _ => {}
                }
                next += 1;
            }
            if next < n {
                side_job = Some((frame, size, token, next));
            }
            if !pending.is_empty() {
                continue;
            }
        }
        // source page thumbnails (left panel): lowest priority, resumed after every newer request
        if let Some(Request::Pages { source, size, token }) = pages {
            page_job = Some((source, size, token, 0));
        }
        if let Some((source, size, token, mut next)) = page_job.take() {
            while next < source.infos.len() {
                pending.extend(rx.try_iter());
                if !pending.is_empty() {
                    break;
                }
                let info = &source.infos[next];
                let lv = (size as f64 / info.vis_w.max(info.vis_h)).min(8.0);
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.page_thumb(&source, info, lv)));
                match res {
                    Ok(Ok(img)) => {
                        if next < 3 {
                            crate::crash::diag(format!("page {next}: ok {}x{}", img.width(), img.height()));
                        }
                        on_reply(Reply::Page { index: next, img, token });
                    }
                    Ok(Err(e)) => crate::crash::diag(format!("page {next}: error {e}")),
                    Err(_) => crate::crash::diag(format!("page {next}: crashed")),
                }
                next += 1;
            }
            if next < source.infos.len() {
                page_job = Some((source, size, token, next));
            }
        }
    }
}

impl Worker {
    fn clear(&mut self) {
        for (_, d) in self.docs.drain() {
            unsafe { self.b.FPDF_CloseDocument(d.handle) };
        }
        for (_, d) in self.proxies.drain() {
            if let Some(d) = d {
                unsafe { self.b.FPDF_CloseDocument(d.handle) };
            }
        }
        self.cache.clear();
        self.cmyk.clear();
        self.size = 0;
        // keyed by the plan's address, which a new job may get again
        self.sep_doc = None;
        self.sep_of = None;
    }

    fn doc(&mut self, path: &Path) -> Result<FPDF_DOCUMENT, String> {
        if let Some(d) = self.docs.get(path) {
            return Ok(d.handle);
        }
        // Windows: pdfium opens a path in the ANSI code page, so a folder like
        // "OneDrive\Pracovná plocha" fails – the file is read here and given from memory
        let (h, bytes) = if cfg!(windows) || !path.to_string_lossy().is_ascii() {
            let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            (unsafe { self.b.FPDF_LoadMemDocument64(&bytes, None) }, Some(bytes))
        } else {
            (unsafe { self.b.FPDF_LoadDocument(&path.to_string_lossy(), None) }, None)
        };
        if h.is_null() {
            return Err(format!("pdfium: cannot open {}", path.display()));
        }
        self.docs.insert(path.to_path_buf(), Doc { handle: h, _bytes: bytes });
        Ok(h)
    }

    fn level_for(ppt: f64, media: &Rect) -> f64 {
        let (w, h) = (media[2] - media[0], media[3] - media[1]);
        let cap = MAX_SIDE / w.max(h).max(1.0);
        for lv in LEVELS {
            if lv >= ppt * 0.95 {
                return lv.min(cap);
            }
        }
        LEVELS[LEVELS.len() - 1].min(cap)
    }

    /// The pdfium document and page index to render `page` from: a proxy with downscaled
    /// images when the page has big ones, otherwise the original.
    fn page_source(&mut self, path: &Path, src: Option<&lopdf::Document>, page: usize, level: f64) -> Result<(FPDF_DOCUMENT, usize), String> {
        let cap = PROXY_STEPS.iter().find(|(lv, _)| level <= *lv).map(|s| s.1).unwrap_or(2400);
        let key = (path.to_path_buf(), page, cap);
        if !self.proxies.contains_key(&key) {
            let cmyk = self.cmyk.get(path).map(|c| c.1.clone());
            let doc = src.and_then(|d| make_proxy(d, page, cap, true, cmyk.as_deref())).and_then(|bytes| {
                let h = unsafe { self.b.FPDF_LoadMemDocument64(&bytes, None) };
                (!h.is_null()).then_some(Doc { handle: h, _bytes: Some(bytes) })
            });
            self.proxies.insert(key.clone(), doc);
        }
        match &self.proxies[&key] {
            Some(d) => Ok((d.handle, 0)),
            None => {
                let file = self.cmyk.get(path).map(|c| c.0.clone()).unwrap_or(path.to_path_buf());
                Ok((self.doc(&file)?, page))
            }
        }
    }

    /// The cached bitmap closest to `level` from below (or the smallest above), if any.
    fn best(&mut self, path: &Path, page: usize, level: f64) -> Option<(Arc<Pixmap>, Rect, f64)> {
        let mut below: Option<(usize, f64)> = None;
        let mut above: Option<(usize, f64)> = None;
        for (i, ((p, pg, lv), _)) in self.cache.iter().enumerate() {
            if p != path || *pg != page {
                continue;
            }
            let lv = *lv as f64 / 1000.0;
            if lv <= level + 1e-6 {
                if below.is_none_or(|b| lv > b.1) {
                    below = Some((i, lv));
                }
            } else if above.is_none_or(|a| lv < a.1) {
                above = Some((i, lv));
            }
        }
        let (i, lv) = below.or(above)?;
        let item = self.cache.remove(i);
        let out = (item.1.img.clone(), item.1.media, lv);
        self.cache.push(item);
        Some(out)
    }

    fn raster(&mut self, path: &Path, src: Option<&lopdf::Document>, page: usize, level: f64) -> Result<(Arc<Pixmap>, Rect), String> {
        let key = (path.to_path_buf(), page, (level * 1000.0).round() as u32);
        if let Some(pos) = self.cache.iter().position(|(k, _)| *k == key) {
            let item = self.cache.remove(pos);
            let out = (item.1.img.clone(), item.1.media);
            self.cache.push(item);
            return Ok(out);
        }
        let t0 = std::time::Instant::now();
        let (doc, idx) = self.page_source(path, src, page, level)?;
        let b = &self.b;
        let (pix, media) = unsafe {
            let pg = b.FPDF_LoadPage(doc, idx as i32);
            if pg.is_null() {
                return Err(format!("pdfium: page {}", page + 1));
            }
            b.FPDFPage_SetRotation(pg, 0); // raw orientation – the rotation is in our matrix
            let (mut l, mut bt, mut r, mut t) = (0f32, 0f32, 0f32, 0f32);
            b.FPDFPage_GetMediaBox(pg, &mut l, &mut bt, &mut r, &mut t);
            let media = [l.min(r) as f64, bt.min(t) as f64, l.max(r) as f64, bt.max(t) as f64];
            b.FPDFPage_SetCropBox(pg, media[0] as f32, media[1] as f32, media[2] as f32, media[3] as f32);
            let w = ((media[2] - media[0]) * level).ceil().max(1.0) as u32;
            let h = ((media[3] - media[1]) * level).ceil().max(1.0) as u32;
            let pix = render_page(b.as_ref(), pg, w, h, &[level, 0.0, 0.0, level, 0.0, 0.0]);
            b.FPDF_ClosePage(pg);
            (pix, media)
        };
        let pix = Arc::new(pix.ok_or("pdfium: bitmap")?);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.stats.renders += 1;
        self.stats.render_ms += ms;
        if timing() {
            eprintln!("  pdfium page {} at {level} px/pt ({}×{} px): {ms:.0} ms", page + 1, pix.width(), pix.height());
        }
        self.size += pix.data().len();
        self.cache.push((key, Raster { img: pix.clone(), media }));
        while self.size > BUDGET && self.cache.len() > 1 {
            let (_, old) = self.cache.remove(0);
            self.size -= old.img.data().len();
        }
        Ok((pix, media))
    }

    /// The side composed into a w × h pixmap; s2w maps sheet points to device pixels.
    fn compose_side(&mut self, frame: &Frame, side: &Side, pix: &mut Pixmap, s2w: &Matrix) -> Result<(), String> {
        let bleed = imprimo_core::geom::mm(frame.settings.bleed.max(0.0));
        for src in &frame.sources {
            let key = src.key();
            if let Some(c) = &src.cmyk {
                self.cmyk.entry(key.clone()).or_insert_with(|| (src.path.clone(), c.clone()));
            }
            for it in &side.items {
                let Some(page) = it.page else { continue };
                let Some(pi) = src.page_for(page) else { continue };
                let Some(info) = src.infos.get(pi) else { continue };
                let c = translate((it.w - info.vis_w) / 2.0, (it.h - info.vis_h) / 2.0);
                let r2w = chain(&[info.r, c, it.matrix, *s2w]);
                let ppt = r2w[0].hypot(r2w[1]);
                let want = Self::level_for(ppt, &info.media);
                // what is cached now; a sharper bitmap is rendered after the first reply
                let (img, media, level) = match self.best(&key, info.pdf_page, want) {
                    Some((img, media, lv)) => {
                        if lv + 1e-6 < want && !self.wanted.iter().any(|w| w.0 == key && w.2 == info.pdf_page && w.3 == want) {
                            self.wanted.push((key.clone(), src.doc.clone(), info.pdf_page, want));
                        }
                        (img, media, lv)
                    }
                    None => {
                        let (img, media) = self.raster(&key, src.doc.as_deref(), info.pdf_page, want)?;
                        (img, media, want)
                    }
                };
                let i2r: Matrix = [1.0 / level, 0.0, 0.0, -1.0 / level, media[0], media[3]];
                let ca = map_rect(s2w, &it.clip);
                let v2w = chain(&[c, it.matrix, *s2w]);
                let _ = bleed;
                for (m, strip) in bleed_patches(info, src.fill.1, &src.fill.0) {
                    let pw = compose(&chain(&[info.r, m]), &v2w);
                    draw(pix, &img, &i2r, &pw, src.opacity, &[ca, map_rect(&v2w, &strip), map_rect(&pw, &info.limit)]);
                }
                draw(pix, &img, &i2r, &r2w, src.opacity, &[ca, map_rect(&r2w, &info.limit)]);
            }
        }
        Ok(())
    }

    /// Marks, slug and guides of one side, rendered by pdfium over the pages.
    fn overlay(&mut self, frame: &Frame, side: usize, pix: &mut Pixmap, s2w: &Matrix) -> Result<(), String> {
        let opts = RenderOptions {
            side_indices: Some(vec![side]),
            guides: frame.guides,
            no_crease_guides: frame.no_crease_guides,
            filename: frame.filename.clone(),
            ..Default::default()
        };
        let mut r = render_sources(&[], &frame.plan, &frame.settings, &opts)?;
        if let Some(tags) = &frame.tags {
            add_tags(&mut r.doc, &frame.plan.sides[side], tags, s2w);
        }
        let mut bytes = vec![];
        r.doc.save_to(&mut bytes).map_err(|e| e.to_string())?;
        let b = &self.b;
        unsafe {
            let doc = b.FPDF_LoadMemDocument64(&bytes, None);
            if doc.is_null() {
                return Err("pdfium: overlay".into());
            }
            let pg = b.FPDF_LoadPage(doc, 0);
            if !pg.is_null() {
                // pdfium's page space is y-down from the top of the sheet: undo that flip
                let sh = frame.plan.sheet_h;
                let m = compose(&[1.0, 0.0, 0.0, -1.0, 0.0, sh], s2w);
                if let Some(ov) = render_page(b.as_ref(), pg, pix.width(), pix.height(), &m) {
                    pix.draw_pixmap(0, 0, ov.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
                }
                b.FPDF_ClosePage(pg);
            }
            b.FPDF_CloseDocument(doc);
        }
        Ok(())
    }

    fn sheet(&mut self, frame: &Frame, side: usize, w: u32, h: u32, s2w: &Matrix, bg: [u8; 3]) -> Result<Pixmap, String> {
        let mut pix = Pixmap::new(w.max(1), h.max(1)).ok_or("pixmap")?;
        pix.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], 255));
        let plan = frame.plan.clone();
        let sd = plan.sides.get(side).ok_or("side")?;
        paper(&mut pix, s2w, plan.sheet_w, plan.sheet_h);
        self.stats = Stats::default();
        let t0 = std::time::Instant::now();
        // the back correction moves the pages; the marks (overlay) carry it themselves
        let corr = back_s2w(frame, sd, s2w);
        self.compose_side(frame, sd, &mut pix, &corr)?;
        let t1 = std::time::Instant::now();
        self.overlay(frame, side, &mut pix, s2w)?;
        draw_problems(&mut pix, frame, side, &corr);
        draw_number_boxes(&mut pix, frame, side, &corr);
        let t2 = std::time::Instant::now();
        if timing() {
            let st = &self.stats;
            let comp = (t1 - t0).as_secs_f64() * 1000.0 - st.render_ms;
            eprintln!(
                "sheet {} {w}×{h}: pdfium {} pages {:.0} ms · compose {comp:.0} ms · marks {:.0} ms · total {:.0} ms",
                side + 1,
                st.renders,
                st.render_ms,
                (t2 - t1).as_secs_f64() * 1000.0,
                (t2 - t0).as_secs_f64() * 1000.0
            );
        }
        Ok(pix)
    }

    /// One source page, upright and trimmed (with its bleed hidden), for the left panel.
    fn page_thumb(&mut self, src: &PreviewSource, info: &PageInfo, level: f64) -> Result<Pixmap, String> {
        let (w, h) = ((info.vis_w * level).round().max(1.0) as u32, (info.vis_h * level).round().max(1.0) as u32);
        let mut pix = Pixmap::new(w, h).ok_or("pixmap")?;
        pix.fill(tiny_skia::Color::WHITE);
        let (img, media) = self.raster(&src.path, src.doc.as_deref(), info.pdf_page, level)?;
        let i2r: Matrix = [1.0 / level, 0.0, 0.0, -1.0 / level, media[0], media[3]];
        let v2w: Matrix = [level, 0.0, 0.0, -level, 0.0, h as f64];
        let r2w = compose(&info.r, &v2w);
        draw(&mut pix, &img, &i2r, &r2w, 1.0, &[[0.0, 0.0, w as f64, h as f64]]);
        Ok(pix)
    }

    /// Separations: the side imposed for real (as in the export), rendered by MuPDF into
    /// plates, composed for the screen; the coverage of the whole side once per side.
    #[allow(clippy::type_complexity)]
    fn sep_sheet(
        &mut self,
        frame: &Frame,
        side: usize,
        w: u32,
        h: u32,
        s2w: &Matrix,
        bg: [u8; 3],
    ) -> Result<(Pixmap, Arc<crate::seps::Plates>, (Vec<f32>, Vec<String>, Vec<[f32; 3]>, f32, (f64, f64))), String> {
        let view = frame.seps.clone().unwrap_or_default();
        self.sep_side(frame, side)?;
        let (sw, sh) = (frame.plan.sheet_w, frame.plan.sheet_h);
        let (_, bytes, st) = self.sep_doc.clone().ok_or("separations")?;
        // MuPDF's page space is y down from the top of the sheet
        let ctm = compose(&[1.0, 0.0, 0.0, -1.0, 0.0, sh], s2w);
        let mu = self.mupdf.as_ref().ok_or("MuPDF")?;
        let plates = mu.render(&bytes, ctm, w.max(1), h.max(1))?;
        let mut pix = crate::seps::compose(&plates, &view);
        // outside the sheet: the workspace color
        let r = map_rect(s2w, &[0.0, 0.0, sw, sh]);
        let mut paint = Paint::default();
        paint.set_color_rgba8(bg[0], bg[1], bg[2], 255);
        let (pw, ph) = (pix.width() as f32, pix.height() as f32);
        for rr in [
            tiny_skia::Rect::from_ltrb(0.0, 0.0, pw, r[1].max(0.0) as f32),
            tiny_skia::Rect::from_ltrb(0.0, r[3].min(ph as f64) as f32, pw, ph),
            tiny_skia::Rect::from_ltrb(0.0, r[1].max(0.0) as f32, r[0].max(0.0) as f32, r[3].min(ph as f64) as f32),
            tiny_skia::Rect::from_ltrb(r[2].min(pw as f64) as f32, r[1].max(0.0) as f32, pw, r[3].min(ph as f64) as f32),
        ]
        .into_iter()
        .flatten()
        {
            pix.fill_rect(rr, &paint, Transform::identity(), None);
        }
        Ok((pix, Arc::new(plates), st))
    }

    /// The imposed side for MuPDF and its coverage, made again only after a change.
    fn sep_side(&mut self, frame: &Frame, side: usize) -> Result<(), String> {
        use imprimo_core::render::{render_sources, RenderOptions, Source};
        if self.mupdf.is_none() {
            self.mupdf = crate::seps::Mupdf::new();
        }
        let main = frame.sources.first().ok_or("no source")?;
        let doc = main.doc.clone().ok_or("no source")?;
        let key = format!(
            "{:p}/{:p}/{side}/{}",
            Arc::as_ptr(&frame.plan),
            Arc::as_ptr(&doc),
            serde_json::to_string(&frame.settings).unwrap_or_default()
        );
        let (sw, sh) = (frame.plan.sheet_w, frame.plan.sheet_h);
        if self.sep_doc.as_ref().is_none_or(|d| d.0 != key) {
            let src = Source::print(&doc, &main.infos);
            let opts = RenderOptions { side_indices: Some(vec![side]), filename: frame.filename.clone(), ..Default::default() };
            let mut r = render_sources(&[src], &frame.plan, &frame.settings, &opts)?;
            if let Some(c) = &frame.cmyk {
                c.convert(&mut r.doc);
            }
            let mut bytes = vec![];
            r.doc.save_to(&mut bytes).map_err(|e| e.to_string())?;
            // coverage of the whole side: a small render of all of it
            let k = 900.0 / sw.max(sh);
            let (fw, fh) = ((sw * k).round().max(1.0) as u32, (sh * k).round().max(1.0) as u32);
            let mu = self.mupdf.as_ref().ok_or("MuPDF")?;
            let full = mu.render(&bytes, [k, 0.0, 0.0, k, 0.0, 0.0], fw, fh)?;
            // the pieces (trim) in pixels of this render, y down
            let areas: Vec<[u32; 4]> = frame
                .plan
                .sides
                .get(side)
                .map(|sd| {
                    sd.items
                        .iter()
                        .filter(|it| it.page.is_some())
                        .map(|it| {
                            let t = it.trim;
                            [(t[0] * k).max(0.0) as u32, ((sh - t[3]) * k).max(0.0) as u32, (t[2] * k) as u32, ((sh - t[1]) * k) as u32]
                        })
                        .collect()
                })
                .unwrap_or_default();
            let (cov, max, at) = crate::seps::stats(&full, &areas);
            // where the highest ink is, in sheet coordinates (y up)
            let at = (at.0 as f64 / k, sh - at.1 as f64 / k);
            self.sep_of = Some((frame.plan.clone(), doc));
            self.sep_doc = Some((key, Arc::new(bytes), (cov, full.names.clone(), full.rgb.clone(), max, at)));
        }
        Ok(())
    }

    /// The inks at one place: a tiny render around it at 288 dpi.
    #[allow(clippy::type_complexity)]
    fn ink(&mut self, frame: &Frame, side: usize, at: (f64, f64)) -> Result<(Vec<String>, Vec<[f32; 3]>, Vec<f32>), String> {
        self.sep_side(frame, side)?;
        let (_, bytes, _) = self.sep_doc.clone().ok_or("separations")?;
        const K: f64 = 4.0;
        let ctm = [K, 0.0, 0.0, K, 1.5 - at.0 * K, 1.5 - (frame.plan.sheet_h - at.1) * K];
        let p = self.mupdf.as_ref().ok_or("MuPDF")?.render(&bytes, ctm, 3, 3)?;
        let v = p.at(1, 1).ok_or("ink")?;
        Ok((p.names, p.rgb, v))
    }

    fn thumb(&mut self, frame: &Frame, side: usize, size: u32) -> Result<Pixmap, String> {
        let plan = frame.plan.clone();
        let (sw, sh) = (plan.sheet_w, plan.sheet_h);
        let k = size as f64 / sw.max(sh);
        let (w, h) = ((sw * k).round().max(1.0) as u32, (sh * k).round().max(1.0) as u32);
        let s2w: Matrix = [k, 0.0, 0.0, -k, 0.0, sh * k];
        let mut pix = Pixmap::new(w, h).ok_or("pixmap")?;
        pix.fill(tiny_skia::Color::WHITE);
        let sd = plan.sides.get(side).ok_or("side")?;
        let corr = back_s2w(frame, sd, &s2w);
        self.compose_side(frame, sd, &mut pix, &corr)?;
        self.overlay(frame, side, &mut pix, &s2w)?;
        Ok(pix)
    }
}

/// Sheet → device for the pages of a side: with the back correction on backs.
fn back_s2w(frame: &Frame, sd: &Side, s2w: &Matrix) -> Matrix {
    match (sd.is_back, imprimo_core::render::back_correction(&frame.settings, frame.plan.sheet_w, frame.plan.sheet_h)) {
        (true, Some(m)) => compose(&m, s2w),
        _ => *s2w,
    }
}

/// White sheet with a soft shadow.
fn paper(pix: &mut Pixmap, s2w: &Matrix, sw: f64, sh: f64) {
    let r = map_rect(s2w, &[0.0, 0.0, sw, sh]);
    let mut paint = Paint::default();
    for (i, a) in [(3.0, 30u8), (2.0, 40), (1.0, 50)] {
        paint.set_color_rgba8(0, 0, 0, a);
        if let Some(rr) = tiny_skia::Rect::from_ltrb((r[0] + i) as f32, (r[1] + i) as f32, (r[2] + i) as f32, (r[3] + i) as f32) {
            pix.fill_rect(rr, &paint, Transform::identity(), None);
        }
    }
    paint.set_color_rgba8(255, 255, 255, 255);
    if let Some(rr) = tiny_skia::Rect::from_ltrb(r[0] as f32, r[1] as f32, r[2] as f32, r[3] as f32) {
        pix.fill_rect(rr, &paint, Transform::identity(), None);
    }
}

/// Draws a page bitmap with the image → device transform, clipped to all `rects`.
fn draw(pix: &mut Pixmap, img: &Pixmap, i2r: &Matrix, r2w: &Matrix, opacity: f32, rects: &[Rect]) {
    let x0 = rects.iter().map(|r| r[0]).fold(f64::NEG_INFINITY, f64::max).max(0.0);
    let y0 = rects.iter().map(|r| r[1]).fold(f64::NEG_INFINITY, f64::max).max(0.0);
    let x1 = rects.iter().map(|r| r[2]).fold(f64::INFINITY, f64::min).min(pix.width() as f64);
    let y1 = rects.iter().map(|r| r[3]).fold(f64::INFINITY, f64::min).min(pix.height() as f64);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let m = compose(i2r, r2w);
    let ts = Transform::from_row(m[0] as f32, m[1] as f32, m[2] as f32, m[3] as f32, m[4] as f32, m[5] as f32);
    let paint = Paint {
        shader: Pattern::new(img.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, opacity, ts),
        anti_alias: false,
        ..Default::default()
    };
    if let Some(r) = tiny_skia::Rect::from_ltrb(x0 as f32, y0 as f32, x1 as f32, y1 as f32) {
        pix.fill_rect(r, &paint, Transform::identity(), None);
    }
}

/// Render a pdfium page into a premultiplied RGBA pixmap with a transparent background.
/// `m` maps pdfium page space (pt, y down from the top of the crop box) to pixels.
unsafe fn render_page(b: &dyn PdfiumLibraryBindings, pg: FPDF_PAGE, w: u32, h: u32, m: &Matrix) -> Option<Pixmap> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let bm = unsafe { b.FPDFBitmap_CreateEx(w as i32, h as i32, 4 /* BGRA */, buf.as_mut_ptr() as *mut c_void, (w * 4) as i32) };
    if bm.is_null() {
        return None;
    }
    let fm = FS_MATRIX { a: m[0] as f32, b: m[1] as f32, c: m[2] as f32, d: m[3] as f32, e: m[4] as f32, f: m[5] as f32 };
    let clip = FS_RECTF { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 };
    // FPDF_ANNOT | FPDF_REVERSE_BYTE_ORDER (RGBA)
    unsafe {
        b.FPDF_RenderPageBitmapWithMatrix(bm, pg, &fm, &clip, 0x01 | 0x10);
        b.FPDFBitmap_Destroy(bm);
    }
    // pdfium writes straight (not premultiplied) alpha; tiny-skia wants premultiplied
    for px in buf.chunks_exact_mut(4) {
        let a = px[3] as u16;
        if a < 255 {
            px[0] = ((px[0] as u16 * a + 127) / 255) as u8;
            px[1] = ((px[1] as u16 * a + 127) / 255) as u8;
            px[2] = ((px[2] as u16 * a + 127) / 255) as u8;
        }
    }
    Pixmap::from_vec(buf, tiny_skia::IntSize::from_wh(w, h)?)
}

const TAG_H: f64 = 18.0; // logical px – the same size on screen at every zoom
const TAG_FONT: f64 = 11.0;
const TAG_INSET: f64 = 4.0;
const JOB_COLOURS: [(u8, u8, u8); 6] = [(24, 95, 165), (153, 60, 29), (15, 110, 86), (83, 74, 183), (153, 53, 86), (133, 79, 11)];
const PAGE_NAMES: [(&str, f64, f64); 9] = [
    ("A0", 841.0, 1189.0),
    ("A1", 594.0, 841.0),
    ("A2", 420.0, 594.0),
    ("A3", 297.0, 420.0),
    ("A4", 210.0, 297.0),
    ("A5", 148.0, 210.0),
    ("A6", 105.0, 148.0),
    ("A7", 74.0, 105.0),
    ("DL", 99.0, 210.0),
];

/// “A5”, “DL”, or “90×50” – the trimmed page size in mm, either orientation.
pub fn page_size_label(w_pt: f64, h_pt: f64) -> String {
    let (w, h) = (w_pt * 25.4 / 72.0, h_pt * 25.4 / 72.0);
    let (a, b) = (w.min(h), w.max(h));
    for (name, x, y) in PAGE_NAMES {
        if (a - x).abs() <= 1.0 && (b - y).abs() <= 1.0 {
            return name.into();
        }
    }
    format!("{w:.0}×{h:.0}")
}

fn rrect(x: f64, y: f64, w: f64, h: f64, r: f64) -> String {
    use imprimo_core::geom::n;
    let k = 0.5523 * r;
    format!(
        "{} {} m {} {} l {} {} {} {} {} {} c {} {} l {} {} {} {} {} {} c {} {} l {} {} {} {} {} {} c {} {} l {} {} {} {} {} {} c h",
        n(x + r), n(y),
        n(x + w - r), n(y),
        n(x + w - r + k), n(y), n(x + w), n(y + r - k), n(x + w), n(y + r),
        n(x + w), n(y + h - r),
        n(x + w), n(y + h - r + k), n(x + w - r + k), n(y + h), n(x + w - r), n(y + h),
        n(x + r), n(y + h),
        n(x + r - k), n(y + h), n(x), n(y + h - r + k), n(x), n(y + h - r),
        n(x), n(y + r),
        n(x), n(y + r - k), n(x + r - k), n(y), n(x + r), n(y)
    )
}

/// Problem images (preflight): a light fill and a dashed outline, red for RGB, orange for
/// a low resolution – so a beginner sees which picture the warning means.
fn draw_problems(pix: &mut Pixmap, frame: &Frame, side: usize, s2w: &Matrix) {
    use tiny_skia::{PathBuilder, Rect, Stroke, StrokeDash};
    for (s, kind, r) in &frame.problems {
        if *s != side {
            continue;
        }
        let p = |x: f64, y: f64| (s2w[0] * x + s2w[2] * y + s2w[4], s2w[1] * x + s2w[3] * y + s2w[5]);
        let (a, b) = (p(r[0], r[1]), p(r[2], r[3]));
        let (x0, y0, x1, y1) = (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
        let Some(rect) = Rect::from_ltrb(x0 as f32, y0 as f32, x1 as f32, y1 as f32) else { continue };
        let (cr, cg, cb) = if *kind == 0 { (226, 48, 48) } else { (240, 140, 20) };
        let mut fill = Paint::default();
        fill.set_color_rgba8(cr, cg, cb, 40);
        pix.fill_rect(rect, &fill, Transform::identity(), None);
        let mut line = Paint::default();
        line.set_color_rgba8(cr, cg, cb, 255);
        line.anti_alias = true;
        let w = 2.0f32;
        let stroke = Stroke { width: w, dash: StrokeDash::new(vec![6.0, 4.0], 0.0), ..Default::default() };
        let inset = w / 2.0;
        if let Some(path) = Rect::from_ltrb(rect.left() + inset, rect.top() + inset, rect.right() - inset, rect.bottom() - inset).map(PathBuilder::from_rect) {
            // a white line under the dashes: visible on any picture, red ones too
            let mut under = Paint::default();
            under.set_color_rgba8(255, 255, 255, 230);
            under.anti_alias = true;
            pix.stroke_path(&path, &under, &Stroke { width: w + 2.0, ..Default::default() }, Transform::identity(), None);
            pix.stroke_path(&path, &line, &stroke, Transform::identity(), None);
        }
    }
}

/// Numbered tickets: a thin dashed frame around every number (preview only), so it's
/// clear what the pointer tool can move.
fn draw_number_boxes(pix: &mut Pixmap, frame: &Frame, side: usize, s2w: &Matrix) {
    use tiny_skia::{PathBuilder, Stroke, StrokeDash};
    let s = &frame.settings;
    // with the guides (# in the toolbar), like the trim and bleed lines
    if !frame.guides || !imprimo_core::plan::numbered(s) {
        return;
    }
    let Some(sd) = frame.plan.sides.get(side) else { return };
    if sd.is_back {
        return;
    }
    let fields = s.number_fields();
    let mut under = Paint::default();
    under.set_color_rgba8(255, 255, 255, 170);
    under.anti_alias = true;
    let mut line = Paint::default();
    line.set_color_rgba8(60, 64, 72, 200);
    line.anti_alias = true;
    let dash = Stroke { width: 1.0, dash: StrokeDash::new(vec![3.0, 2.0], 0.0), ..Default::default() };
    for it in &sd.items {
        let (Some(k), Some(_)) = (it.no, it.page) else { continue };
        for f in &fields {
            let w = f.width(&s.piece_text(f, k));
            // the frame in the number's text space (baseline y = 0), then to the device
            let r = f.frame_rect(w);
            let m = compose(&compose(&f.text_matrix(w, it.h), &it.matrix), s2w);
            let p = |x: f64, y: f64| ((m[0] * x + m[2] * y + m[4]) as f32, (m[1] * x + m[3] * y + m[5]) as f32);
            let mut pb = PathBuilder::new();
            let c = [p(r[0], r[1]), p(r[2], r[1]), p(r[2], r[3]), p(r[0], r[3])];
            pb.move_to(c[0].0, c[0].1);
            for q in &c[1..] {
                pb.line_to(q.0, q.1);
            }
            pb.close();
            if let Some(path) = pb.finish() {
                pix.stroke_path(&path, &under, &Stroke { width: 2.0, ..Default::default() }, Transform::identity(), None);
                pix.stroke_path(&path, &line, &dash, Transform::identity(), None);
            }
        }
    }
}

/// Appends the page tags to the overlay page (vector, with the slug font).
/// The round "!" badge of a page with a preflight warning (yellow) or error (red), centred
/// at `cx` in tag space.
fn badge(lvl: u8, cx: f64) -> String {
    use imprimo_core::geom::n;
    let r = TAG_H / 2.0;
    let fill = if lvl == 2 { "0.86 0.2 0.18 rg" } else { "0.98 0.75 0.14 rg" };
    let mark = if lvl == 2 { "1 g" } else { "0.1 g" };
    format!(
        "{fill} {} f {mark} {} {} {} {} re f {} {} {} {} re f",
        rrect(cx - r, 0.0, 2.0 * r, 2.0 * r, r),
        n(cx - 1.0), n(4.0), n(2.0), n(6.5),
        n(cx - 1.0), n(12.0), n(2.0), n(2.0)
    )
}

fn add_tags(doc: &mut lopdf::Document, side: &Side, tags: &Tags, s2w: &Matrix) {
    use imprimo_core::fonts::{encode_str, make_font, slug_width as text_width};
    use imprimo_core::geom::{mat, n};
    use lopdf::Object;
    let scale = s2w[0].hypot(s2w[1]) / tags.dpr; // logical px per pt
    if scale <= 0.0 {
        return;
    }
    let k = 1.0 / scale;
    let mut ops: Vec<String> = vec![];
    for it in &side.items {
        let (pw, ph) = (it.w * scale, it.h * scale);
        if pw.min(ph) < TAG_H + 2.0 * TAG_INSET {
            continue;
        }
        // tag space: 1 unit = 1 px, y down, origin = top-left corner of the upright page
        let t2s = chain(&[[k, 0.0, 0.0, -k, TAG_INSET * k, it.h - TAG_INSET * k], it.matrix]);
        let avail = pw - 2.0 * TAG_INSET;
        let (pad, tri, gap) = (6.0, 7.0, 5.0);
        let text = |x: f64, s: &str, gray: f64| -> String {
            format!("{} g BT /F1 {} Tf 1 0 0 -1 {} {} Tm ({}) Tj ET", n(gray), n(TAG_FONT), n(x), n(TAG_H / 2.0 + TAG_FONT * 0.36), encode_str(s))
        };
        let Some(page) = it.page else {
            if !tags.show_labels {
                continue;
            }
            let w = pad * 2.0 + text_width(&tags.blank, TAG_FONT);
            if w > avail {
                continue;
            }
            ops.push(format!("q {} cm 1 w [3 2] 0 d 0.43 G 1 g {} B {} Q", mat(&t2s), rrect(0.0, 0.0, w, TAG_H, 4.0), text(pad, &tags.blank, 0.35)));
            continue;
        };
        // Warnings without the page tags: the badge alone in the corner
        if !tags.show_labels {
            let lvl = tags.issues.get(page).copied().unwrap_or(0);
            if lvl > 0 {
                ops.push(format!("q {} cm {} Q", mat(&t2s), badge(lvl, TAG_H / 2.0)));
            }
            continue;
        }
        let num = tags.labels.get(page).cloned().unwrap_or_else(|| (page + 1).to_string());
        let size = page_size_label(it.w, it.h);
        let (w_num, w_size) = (text_width(&num, TAG_FONT), text_width(&size, TAG_FONT));
        let full = pad + tri + gap + w_num + gap + 1.0 + gap + w_size + pad;
        let short = pad + tri + gap + w_num + pad;
        let (w, with_size) = if full <= avail {
            (full, true)
        } else if short <= avail {
            (short, false)
        } else {
            continue;
        };
        let (r, g, b) = match tags.jobs.get(page).copied().flatten() {
            Some(j) => JOB_COLOURS[j % JOB_COLOURS.len()],
            None => (28, 28, 30),
        };
        let c = |v: u8| n(v as f64 / 255.0);
        let mut o = format!("q {} cm {} {} {} rg {} f", mat(&t2s), c(r), c(g), c(b), rrect(0.0, 0.0, w, TAG_H, 4.0));
        let cy = TAG_H / 2.0;
        o += &format!(
            " 1 g {} {} m {} {} l {} {} l h f",
            n(pad),
            n(cy + tri * 0.42),
            n(pad + tri / 2.0),
            n(cy - tri * 0.5),
            n(pad + tri),
            n(cy + tri * 0.42)
        );
        let mut x = pad + tri + gap;
        o += &format!(" {}", text(x, &num, 1.0));
        x += w_num + gap;
        if with_size {
            o += &format!(" 0.55 G 1 w {} 4 m {} {} l S", n(x), n(x), n(TAG_H - 4.0));
            x += 1.0 + gap;
            o += &format!(" {}", text(x, &size, 0.78));
        }
        // preflight: a round "!" badge right of the tag (yellow warning, red error)
        let lvl = tags.issues.get(page).copied().unwrap_or(0);
        if lvl > 0 && w + 4.0 + TAG_H <= avail {
            o += &format!(" {}", badge(lvl, w + 4.0 + TAG_H / 2.0));
        }
        if let Some(h) = tags.halves.get(page).filter(|h| !h.is_empty()) {
            let hw = pad * 2.0 + text_width(h, TAG_FONT);
            if hw <= avail && ph > 2.0 * TAG_H + 3.0 * TAG_INSET {
                o += &format!(" 0.25 g q 1 0 0 1 0 {} cm {} f {} Q", n(TAG_H + 3.0), rrect(0.0, 0.0, hw, TAG_H, 4.0), text(pad, h, 1.0));
            }
        }
        o += " Q";
        ops.push(o);
    }
    if ops.is_empty() {
        return;
    }
    let Some((_, pid)) = doc.get_pages().into_iter().next() else { return };
    let font_ref = {
        let pd = doc.get_dictionary(pid).ok();
        let res = pd.and_then(|d| d.get(b"Resources").ok()).and_then(|r| r.as_dict().ok());
        res.and_then(|r| r.get(b"Font").ok()).and_then(|f| f.as_dict().ok()).and_then(|f| f.get(b"F1").ok()).cloned()
    };
    let font_ref = match font_ref {
        Some(f) => f,
        None => Object::Reference(make_font(doc)),
    };
    let content_id = {
        let Ok(pd) = doc.get_dictionary_mut(pid) else { return };
        if let Ok(Object::Dictionary(res)) = pd.get_mut(b"Resources") {
            let mut fonts = match res.get(b"Font") {
                Ok(Object::Dictionary(f)) => f.clone(),
                _ => lopdf::Dictionary::new(),
            };
            fonts.set("F1", font_ref);
            res.set("Font", Object::Dictionary(fonts));
        }
        match pd.get(b"Contents") {
            Ok(Object::Reference(id)) => *id,
            _ => return,
        }
    };
    if let Ok(Object::Stream(st)) = doc.get_object_mut(content_id) {
        let mut body = st.content.clone();
        body.extend_from_slice(b"\n");
        for o in ops {
            body.extend(o.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }));
            body.push(b'\n');
        }
        st.set_content(body);
    }
}

/// IMPRIMO_PROXY_TEST=file.pdf:page – renders a page from the original and from both proxy
/// variants, prints the times and the mean difference (development check).
pub fn proxy_selftest(spec: &str) {
    let (path, page) = spec.rsplit_once(':').unwrap_or((spec, "1"));
    let page: usize = page.parse::<usize>().unwrap_or(1).saturating_sub(1);
    let b = load_pdfium().expect("pdfium");
    unsafe { b.FPDF_InitLibrary() };
    let src = lopdf::Document::load(path).expect("pdf");
    let render = |bytes: Option<&Vec<u8>>, idx: usize| -> (Pixmap, f64) {
        let t0 = std::time::Instant::now();
        let doc = unsafe {
            match bytes {
                Some(b2) => b.FPDF_LoadMemDocument64(b2, None),
                None => b.FPDF_LoadDocument(path, None),
            }
        };
        let pg = unsafe { b.FPDF_LoadPage(doc, idx as i32) };
        let lv = 0.5;
        let (w, h) = unsafe { (b.FPDF_GetPageWidthF(pg), b.FPDF_GetPageHeightF(pg)) };
        let pix = unsafe { render_page(b.as_ref(), pg, (w as f64 * lv) as u32, (h as f64 * lv) as u32, &[lv, 0.0, 0.0, lv, 0.0, 0.0]) }.unwrap();
        unsafe {
            b.FPDF_ClosePage(pg);
            b.FPDF_CloseDocument(doc);
        }
        (pix, t0.elapsed().as_secs_f64() * 1000.0)
    };
    let (orig, t) = render(None, page);
    eprintln!("original: {t:.0} ms");
    for inv in [false, true] {
        let t0 = std::time::Instant::now();
        let Some(bytes) = make_proxy(&src, page, 600, inv, None) else {
            eprintln!("no proxy needed");
            return;
        };
        let tp = t0.elapsed().as_secs_f64() * 1000.0;
        let (px, t) = render(Some(&bytes), 0);
        let n = orig.data().len().min(px.data().len());
        let diff: f64 = orig.data()[..n].iter().zip(&px.data()[..n]).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / n as f64;
        eprintln!("proxy invert={inv}: build {tp:.0} ms + render {t:.0} ms, mean diff {diff:.2}");
    }
}

#[cfg(test)]
mod print_tests {
    use super::*;

    /// The strips put together are the whole page: nothing missing, nothing twice.
    #[test]
    fn strips_make_the_page() {
        let Ok(b) = load_pdfium() else { return }; // no pdfium here (CI without vendor/)
        unsafe { b.FPDF_InitLibrary() };
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/05_brozura_A5_12_stran.pdf");
        let (w, h) = (874, 1240);
        let (tx, rx) = std::sync::mpsc::sync_channel(200);
        draw_strips(b.as_ref(), &path, w, h, false, &tx).unwrap();
        drop(tx);
        let strips: Vec<Strip> = rx.iter().map(|s| s.unwrap()).collect();
        assert_eq!(strips.iter().filter(|s| s.y == 0).count(), 12);
        let mut page = vec![];
        for s in strips.iter().filter(|s| s.page == 0) {
            assert_eq!(page.len(), (s.y * w * 4) as usize);
            page.extend_from_slice(&s.data);
        }
        let mut whole = vec![255u8; (w * h * 4) as usize];
        unsafe {
            let bytes = std::fs::read(&path).unwrap();
            let doc = b.FPDF_LoadMemDocument64(&bytes, None);
            let pg = b.FPDF_LoadPage(doc, 0);
            let bm = b.FPDFBitmap_CreateEx(w, h, 3, whole.as_mut_ptr() as *mut c_void, w * 4);
            b.FPDF_RenderPageBitmap(bm, pg, 0, 0, w, h, 0, 0x01 | 0x800);
            b.FPDFBitmap_Destroy(bm);
            b.FPDF_ClosePage(pg);
            b.FPDF_CloseDocument(doc);
        }
        assert_eq!(page.len(), whole.len());
        let off = page.iter().zip(&whole).filter(|(a, b)| a.abs_diff(**b) > 24).count();
        assert!(off * 1000 < whole.len(), "{off} bytes differ");
        assert!(whole.iter().any(|v| *v < 128));
    }
}
