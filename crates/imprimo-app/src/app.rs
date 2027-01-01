//! Main window logic (the Python MainWindow): panel ↔ Settings, plan, preview, saving.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use imprimo_core::cmyk::Cmyk;
use imprimo_core::analyze::{analyze, analyze_for, fmt_g, parse_range, reads_right_to_left, spread_pages, PageInfo};
use imprimo_core::crease::{crease_spec, detect_any, format_positions, parse_positions, Detected, PRESETS as CREASE_PRESETS};
use imprimo_core::export::{export_outputs, open_pdf, output_paths, resolve_export, ExportWants, LoadedLayer};
use imprimo_core::geom::{mm, to_mm, Matrix};
use imprimo_core::i18n::{self, t, tf};
use imprimo_core::pdf::{inherited, page_ids, Copier};
use imprimo_core::pdfinfo::{detect_profile, icc_from_file, system_cmyk_profiles, SourceProfile};
use imprimo_core::plan::{build_plan, gang_letter, tile_name, GangJob, Plan};
use imprimo_core::preflight::{evaluate_layer, scan, Findings, Level};
use imprimo_core::presets::{self, Preset};
use imprimo_core::render::{Layer, PageMap, LAYER_KINDS};
use imprimo_core::settings::{Settings, MODES, SHEET_PRESETS};
use imprimo_core::spots::kind_of;
use imprimo_core::{ImposeError, APP_NAME, VERSION};
use lopdf::{Dictionary, Document, Object};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::preview::{Frame, Preview, PreviewSource, Reply, Request, Tags};
use crate::store::Store;
#[path = "job.rs"]
mod job;
#[path = "extras.rs"]
pub mod extras;
#[path = "ink.rs"]
mod ink;
#[path = "skip_tool.rs"]
mod skip_tool;
#[path = "crease_tool.rs"]
mod crease_tool;
#[path = "images.rs"]
pub mod images;
#[path = "print_tool.rs"]
mod print_tool;

use crate::{AppWindow, CheckItem, FileLine, IssueItem, JobRow, LayerData, PickCell, Thumb, Tick};

pub const TILE_TARGETS: [(&str, f64, f64); 7] =
    [("custom", 0.0, 0.0), ("A3", 297.0, 420.0), ("A2", 420.0, 594.0), ("A1", 594.0, 841.0), ("A0", 841.0, 1189.0), ("B2", 500.0, 707.0), ("B1", 707.0, 1000.0)];
const STD_KEYS: [&str; 7] = ["keep", "none", "x1a2001", "x1a2003", "x32002", "x32003", "x4"];
const LAYER_COMBO: [&str; 5] = ["varnish", "white", "diecut", "foil", "custom"];
const CHOOSE: &str = "__choose__";
const RECENT_MAX: usize = 10;
pub const REPO_URL: &str = "https://github.com/imprimo-imposition/imprimo";
pub const SUPPORT_URL: &str = "https://ko-fi.com/imprimo";
pub const WEBSITE: &str = "https://imprimo-imposition.github.io/imprimo/";

fn sheet_keys() -> Vec<String> {
    let mut v: Vec<String> = SHEET_PRESETS.iter().map(|p| p.0.to_string()).collect();
    v.push("custom".into());
    v.push("fit".into());
    v
}

fn ss(s: impl Into<SharedString>) -> SharedString {
    s.into()
}

pub fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn basename(p: &str) -> String {
    Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `{v:g}` with a decimal comma in Slovak.
pub fn num(v: f64) -> String {
    let s = fmt_g((v * 1e6).round() / 1e6);
    if i18n::decimal_comma() { s.replace('.', ",") } else { s }
}

pub struct LayerEntry {
    pub layer: Layer,
    pub doc: Arc<Document>,
    pub infos: Arc<Vec<PageInfo>>,
    pub findings: Findings,
}

struct Job {
    path: String,
    doc: Arc<Document>,
    qty: usize,
    main: bool,
}

struct Gang {
    key: Vec<String>,
    assume: f64,
    doc: Arc<Document>,
    path: PathBuf,
    pages: Vec<Vec<usize>>,
    infos: Arc<Vec<PageInfo>>,
    findings: Findings,
}

#[derive(Clone, Copy)]
pub struct View {
    pub zoom: f64, // relative to fit
    pub cx: f64,   // sheet point in the middle of the view
    pub cy: f64,
    pub fit: bool,
    drag: Option<(f64, f64, f64, f64)>, // start x, y, cx, cy
    num_drag: Option<NumDrag>,
    measure: Option<([f64; 2], [f64; 2])>,      // Shift + drag: from, to (sheet pt)
    zoom_from: Option<(f64, f64)>,               // Zoom tool: press point (view px)
}

/// The PDF of folders joined from the pages of `src`, and its copy on disk for the preview.
struct Joined {
    key: String,
    doc: Arc<Document>,
    path: PathBuf,
}

/// A number being moved with the pointer tool.
#[derive(Clone, Copy)]
struct NumDrag {
    item: usize,
    field: usize,
    off: (f64, f64),   // pointer − anchor (card pt)
    start: (f64, f64), // the field's x, y (mm) at the press, for Shift = one axis
    moved: bool,
    /// Resizing the frame: the handle (0, ½, 1 along the text and across it) and the
    /// pointer − handle in the number's text space at the press (pt)
    handle: Option<((f64, f64), (f64, f64))>,
    /// Turning it (dragged just past a frame corner): the frame's center (view px), the
    /// pointer's angle around it at the press (degrees, counter-clockwise on screen) and
    /// ±1 – how a turn on screen maps to the number's turn (mirrored views)
    turn: Option<(f64, f64, f64, f64)>,
}

pub struct App {
    /// how to open the job again once its missing PDF was found (see `load_project`)
    pub src_retry: Option<Box<dyn FnOnce(&mut App, &AppWindow)>>,
    pub found_src: Option<String>,
    /// the open job is made of pictures; what is opened next; the panel; PDFs to delete
    images: Option<images::Images>,
    next_images: Option<images::NextImages>,
    img: Option<images::ImgEdit>,
    /// the Color tool: the clicked place
    ink: Option<ink::Ink>,
    ink_token: u64,
    /// the Crease tool: the crease being moved
    crease_drag: Option<crease_tool::Drag>,
    /// places left empty (`Settings::skip`), and what a drag of the Skip tool sets them to
    skip: String,
    skip_drag: Option<bool>,
    image_files: Vec<PathBuf>,
    /// numbering was just switched on: select the first number when the sheet renders
    num_sel_first: bool,
    pub ui: slint::Weak<AppWindow>,
    pub store: Store,
    pub path: Option<String>,
    pub src: Option<Arc<Document>>,
    /// page edits: the PDF as opened, appended PDFs, the page list and its file for pdfium
    base: Option<Arc<Document>>,
    extra_docs: Vec<Arc<Document>>,
    extra_paths: Vec<String>,
    edits: Option<Vec<imprimo_core::pages::PageSrc>>,
    edit_path: Option<PathBuf>,
    page_sel: BTreeSet<usize>, // selected pages (of the imposed PDF, 0-based)
    pub profile: Option<SourceProfile>,
    cmyk_cache: std::cell::RefCell<Option<(String, Arc<Cmyk>)>>,
    main_findings: Option<Findings>,
    findings: Option<Findings>,
    infos: Option<Arc<Vec<PageInfo>>>,
    infos_key: Option<(u64, bool, bool)>, // assumed bleed, split spreads, spine on the right
    pub layers: Vec<LayerEntry>,
    jobs: Vec<Job>,
    gang: Option<Gang>,
    gang_active: bool,
    /// Pages joined into folders (see `imprimo_core::join`): imposed instead of `src`
    joined: Option<Joined>,
    /// A panel picked on the sheet to swap with another one: (panel row, panel, item)
    join_pick: Option<(usize, usize, usize)>,
    crease_detected: Option<Detected>,
    crease_from_print: bool,
    crease_key: Option<(Option<String>, Option<String>)>,
    pub plan: Option<Arc<Plan>>,
    side_idx: usize,
    pub view: View,
    pub overview: bool,
    thumbs: Vec<Thumb>,
    /// s2w of every sheet request (token → matrix, side) and of the image on screen
    sent: Vec<(u64, Matrix, usize)>,
    shown: Option<(Matrix, usize)>,
    thumbs_model: Rc<VecModel<Thumb>>,
    pages: Vec<Thumb>,
    pages_model: Rc<VecModel<Thumb>>,
    /// the infos the page thumbnails show (held, so a new one never gets the same address)
    pages_for: Option<Arc<Vec<PageInfo>>>,
    pub hot: Option<crate::hotfolder::HotFolder>,
    pub project: Option<PathBuf>,
    sep_plates: Option<Arc<crate::seps::Plates>>,
    sep_names: Vec<String>,
    sep_rgb: Vec<[f32; 3]>,
    sep_cov: Vec<f32>,
    sep_max_v: f64,
    sep_hidden: Vec<String>,
    sep_single: Option<String>,
    num_fields: Vec<imprimo_core::settings::NumberField>,
    /// the items of the other source (numbers or table), kept while switching between them
    num_other: Vec<imprimo_core::settings::NumberField>,
    num_sel: Option<(usize, usize)>,                 // the selected number: piece, field
    num_f0: imprimo_core::settings::NumberField,     // the number at the press (moving, resizing)
    pub dirty: bool,
    pub batch: Vec<PathBuf>,
    batch_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// set while the imposed PDF is being saved (worker thread)
    export_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The saved PDF and its folder, for the buttons of the "Saved" card.
    export_paths: Option<(String, String)>,
    sides: Vec<Thumb>, // left panel, Sheets tab
    sides_model: Rc<VecModel<Thumb>>,
    /// the plan the sheet thumbnails show (held, like pages_for)
    sides_for: Option<Arc<Plan>>,
    side_token: u64,
    page_token: u64,
    /// undo / redo: (settings, sheet key) after every change
    history: Vec<(Settings, String)>,
    hist_idx: usize,
    restoring: bool,
    token: u64,
    loading: bool,
    pub last_dir: String,
    icc_values: Vec<String>,
    icc_prev: i32,
    pub job_presets: Vec<Preset>,
    preview: Option<Preview>,
    timer: slint::Timer,
    pub status_timer: slint::Timer,
    busy_timer: slint::Timer,
    waiting: bool,
    overview_left: usize,
    /// job tabs (job.rs): the active job is in the fields above
    tabs: Vec<job::Tab>,
    active_tab: usize,
    tab_clock: u64,
    /// while a tab is restored: the PDFs it read before
    doc_cache: HashMap<String, Arc<Document>>,
    /// a tab is restored: no recent files, last folder or tips
    quiet_open: bool,
    /// the tab row waits until a switch is complete
    tabs_hold: bool,
}

pub type Shared = Rc<RefCell<App>>;

/// The room the floating tools panel takes from the view (at the left, at the bottom).
fn dock_room(ui: &AppWindow) -> (f64, f64) {
    if ui.get_dock_left() { (54.0, 0.0) } else { (0.0, 56.0) }
}

impl App {
    pub fn new(ui: &AppWindow) -> Shared {
        let store = Store::open();
        i18n::set_language(&effective_language(&store.str("language", "system")));
        let job_presets = presets::loads(&store.str("job_presets", "[]")).unwrap_or_default();
        let last_dir = store.str("last_dir", &dirs_home());
        let app = Rc::new(RefCell::new(App {
            src_retry: None,
            found_src: None,
            images: None,
            next_images: None,
            img: None,
            ink: None,
            ink_token: 0,
            crease_drag: None,
            skip: String::new(),
            skip_drag: None,
            image_files: vec![],
            num_sel_first: false,
            ui: ui.as_weak(),
            store,
            path: None,
            src: None,
            profile: None,
            cmyk_cache: Default::default(),
            main_findings: None,
            findings: None,
            infos: None,
            infos_key: None,
            base: None,
            extra_docs: vec![],
            extra_paths: vec![],
            edits: None,
            edit_path: None,
            page_sel: BTreeSet::new(),
            layers: vec![],
            jobs: vec![],
            gang: None,
            gang_active: false,
            joined: None,
            join_pick: None,
            crease_detected: None,
            crease_from_print: false,
            crease_key: None,
            plan: None,
            side_idx: 0,
            view: View { zoom: 1.0, cx: 0.0, cy: 0.0, fit: true, drag: None, num_drag: None, measure: None, zoom_from: None },
            overview: false,
            thumbs: vec![],
            sent: vec![],
            shown: None,
            thumbs_model: Rc::new(VecModel::default()),
            pages: vec![],
            pages_model: Rc::new(VecModel::default()),
            pages_for: None,
            hot: None,
            project: None,
            sep_plates: None,
            sep_names: vec![],
            sep_rgb: vec![],
            sep_cov: vec![],
            sep_max_v: 0.0,
            sep_hidden: vec![],
            sep_single: None,
            num_fields: vec![Default::default()],
            num_other: vec![],
            num_sel: None,
            num_f0: Default::default(),
            dirty: false,
            batch: vec![],
            batch_cancel: None,
            export_cancel: None,
            export_paths: None,
            sides: vec![],
            sides_model: Rc::new(VecModel::default()),
            sides_for: None,
            side_token: 0,
            page_token: 0,
            history: vec![],
            hist_idx: 0,
            restoring: false,
            token: 0,
            loading: false,
            last_dir,
            icc_values: vec![],
            icc_prev: 0,
            job_presets,
            preview: None,
            timer: slint::Timer::default(),
            status_timer: slint::Timer::default(),
            busy_timer: slint::Timer::default(),
            waiting: false,
            overview_left: 0,
            tabs: vec![],
            active_tab: 0,
            tab_clock: 0,
            doc_cache: HashMap::new(),
            quiet_open: false,
            tabs_hold: false,
        }));
        // preview worker: replies come back on the UI thread
        let weak = Rc::downgrade(&app);
        let ui_weak = ui.as_weak();
        let started = Preview::start(move |reply| {
            let ui_weak = ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui_weak.upgrade() {
                    APP.with(|a| {
                        if let Some(app) = a.borrow().as_ref() {
                            app.borrow_mut().on_reply(&ui, reply);
                        }
                    });
                }
            });
        });
        let _ = weak;
        match started {
            Ok(p) => app.borrow_mut().preview = Some(p),
            Err(e) => {
                crate::crash::diag(format!("preview did not start: {e}"));
                ui.set_preview_message(ss(format!("{}\n{e}", t("preview_fail").replace("{err}", ""))))
            }
        }
        {
            let mut a = app.borrow_mut();
            a.overview = a.store.str("view_mode", "sheet") == "all";
            ui.set_overview_mode(a.overview);
            ui.set_numbers(a.store.bool("page_numbers", false));
            ui.set_show_issues(a.store.bool("show_issues", true));
            let theme = a.store.str("theme", "system");
            crate::set_theme(ui, &theme);
            a.build_texts(ui);
            a.load_sections(ui);
            a.load_settings(ui);
        }
        app
    }

    // ------------------------------------------------------------ texts and lists

    /// Lists that depend on the language (preset names, ICC names, languages, recent files).
    pub fn build_texts(&mut self, ui: &AppWindow) {
        ui.global::<crate::T>().set_decimal_comma(i18n::decimal_comma());
        let choices = language_choices();
        let chosen = self.store.str("language", "system");
        ui.set_languages(model(choices.iter().map(|(_, n)| ss(n.as_str())).collect()));
        ui.set_language_index(choices.iter().position(|(k, _)| *k == chosen).unwrap_or(0) as i32);
        self.fill_job_combo(ui);
        self.fill_icc(ui);
        self.fill_recent(ui);
        ui.set_std_keep_name(ss(self.profile.as_ref().and_then(|p| p.pdfx.clone()).unwrap_or_else(|| t("src_no_std"))));
        ui.window().set_size(ui.window().size());
        ui.set_app_title(ss(format!("{APP_NAME} {VERSION}")));
    }

    fn fill_job_combo(&self, ui: &AppWindow) {
        let mut names = vec![ss(t("job_custom"))];
        for p in presets::builtins() {
            names.push(ss(format!("★ {}", t(&p.builtin))));
        }
        for p in &self.job_presets {
            names.push(ss(p.name.as_str()));
        }
        ui.set_job_presets(model(names));
    }

    fn job_at(&self, index: i32) -> Option<Preset> {
        if index <= 0 {
            return None;
        }
        let b = presets::builtins();
        let i = (index - 1) as usize;
        if i < b.len() { Some(b[i].clone()) } else { self.job_presets.get(i - b.len()).cloned() }
    }

    fn fill_icc(&mut self, ui: &AppWindow) {
        let keep_label = self
            .profile
            .as_ref()
            .and_then(|p| p.pdfx_intent().map(|o| o.label()))
            .unwrap_or_else(|| t("icc_none"));
        let mut names = vec![ss(tf("icc_keep", &[("icc", &keep_label)])), ss(t("icc_bundled"))];
        let mut values = vec!["keep".to_string(), "bundled".to_string()];
        let extra: Vec<String> = self.icc_values.iter().skip(2).filter(|v| *v != CHOOSE).cloned().collect();
        let mut seen = vec![];
        for info in system_cmyk_profiles() {
            if let Some(p) = &info.path {
                names.push(ss(info.desc.as_str()));
                values.push(p.clone());
                seen.push(p.clone());
            }
        }
        for p in extra {
            if !seen.contains(&p) {
                if let Some(info) = icc_from_file(&p) {
                    names.push(ss(info.desc.as_str()));
                    values.push(p);
                }
            }
        }
        names.push(ss(t("icc_file")));
        values.push(CHOOSE.into());
        self.icc_values = values;
        ui.set_icc_names(model(names));
    }

    fn add_icc(&mut self, ui: &AppWindow, path: &str) -> i32 {
        if let Some(i) = self.icc_values.iter().position(|v| v == path) {
            return i as i32;
        }
        if icc_from_file(path).is_none() {
            return -1;
        }
        let at = self.icc_values.len() - 1;
        self.icc_values.insert(at, path.to_string());
        let cur = ui.get_form().icc;
        self.fill_icc(ui);
        let mut f = ui.get_form();
        f.icc = cur;
        ui.set_form(f);
        self.icc_values.iter().position(|v| v == path).map(|i| i as i32).unwrap_or(-1)
    }

    pub fn fill_recent(&self, ui: &AppWindow) {
        ui.set_fixes(model(crate::start::search(&ui.get_fix_query())));
        let files: Vec<SharedString> = self.recent().iter().map(|p| ss(basename(p))).collect();
        ui.set_recent(model(files));
    }

    pub fn recent(&self) -> Vec<String> {
        self.store.strings("recent_files").into_iter().filter(|p| Path::new(p).exists()).collect()
    }

    fn add_recent(&mut self, path: &str) {
        let abs = std::fs::canonicalize(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or(path.into());
        let mut lst = vec![abs.clone()];
        lst.extend(self.store.strings("recent_files").into_iter().filter(|p| *p != abs));
        lst.truncate(RECENT_MAX);
        self.store.set("recent_files", lst);
    }

    fn load_sections(&self, ui: &AppWindow) {
        let keys = SECTION_KEYS;
        let get = |i: usize| self.store.get(&format!("section/{}", keys[i])).and_then(|v| v.as_bool()).unwrap_or(true);
        ui.set_sec0(get(0));
        ui.set_sec1(get(1));
        ui.set_sec2(get(2));
        ui.set_sec3(get(3));
        ui.set_sec4(get(4));
        ui.set_sec5(get(5));
        ui.set_sec6(get(6));
        ui.set_sec7(get(7));
        ui.set_sec8(get(8));
        ui.set_sec9(get(9));
        ui.set_sec10(get(10));
        ui.set_sec11(get(11));
        ui.set_sec12(get(12));
        ui.set_sec13(get(13));
        ui.set_sec14(get(14));
        ui.set_sec15(get(15));
        ui.set_sec16(get(16));
        ui.set_sec17(get(17));
    }

    pub fn section_toggled(&mut self, i: usize, open: bool) {
        self.store.set(&format!("section/{}", SECTION_KEYS[i]), open);
    }

    // ------------------------------------------------------------ settings ↔ panel

    pub fn read_settings(&self, ui: &AppWindow) -> Settings {
        let f = ui.get_form();
        let keys = sheet_keys();
        let key = keys.get(f.sheet as usize).cloned().unwrap_or_default();
        let manual = f.manual;
        let pick = |list: &[&str], i: i32| list.get(i as usize).copied().unwrap_or(list[0]).to_string();
        let mode = pick(&MODES, f.mode);
        let mut s = Settings {
            mode: mode.clone(),
            fit_sheet: key == "fit",
            sheet_w: f.sheet_w as f64,
            sheet_h: f.sheet_h as f64,
            orientation: pick(&["auto", "portrait", "landscape"], f.orientation),
            margin: f.margin as f64,
            cols: if manual { f.cols as i64 } else { 0 },
            rows: if manual { f.rows as i64 } else { 0 },
            gutter_x: f.gutter_x as f64,
            gutter_y: f.gutter_y as f64,
            rotation: pick(&["auto", "0", "90"], f.rotation),
            bleed: f.bleed as f64,
            bleed_fill: pick(&["off", "mirror", "stretch"], f.bleed_fill),
            assume_bleed: f.assume as f64,
            duplex: f.duplex,
            duplex_flip: pick(&["long", "short"], f.flip),
            back_dx: f.back_dx as f64,
            back_dy: f.back_dy as f64,
            back_rot: f.back_rot as f64,
            back_orientation: pick(&["book", "calendar"], f.back_or),
            crop_marks: f.crop,
            mark_offset: f.mark_off as f64,
            mark_length: f.mark_len as f64,
            mark_weight: f.mark_w as f64,
            reg_marks: f.reg,
            color_bar: f.color_bar,
            numbering: f.numbering,
            num_count: (f.num_count.round() as i64).max(1),
            num_start: (f.num_start.round() as i64).max(0),
            num_format: f.num_format.to_string(),
            num_source: pick(&["count", "table"], f.num_source),
            num_table: f.num_table.to_string(),
            num_x: f.num_x as f64,
            num_y: f.num_y as f64,
            num_size: f.num_size as f64,
            num_rot: if f.num_rot == 1 { 90 } else { 0 },
            num_color: (if f.num_color == 1 { "spot" } else { "black" }).into(),
            num2: f.num2,
            num2_x: f.num2_x as f64,
            num2_y: f.num2_y as f64,
            // one plain number stays as the defaults (presets compare equal)
            num_fields: if self.num_fields == vec![imprimo_core::settings::NumberField::default()] { vec![] } else { self.num_fields.clone() },
            slug: f.slug,
            creep: f.creep as f64,
            spine: pick(&["left", "right"], f.spine),
            creep_mode: pick(&["shift", "scale"], f.creep_mode),
            blanks: pick(&["end", "before_back"], if mode == "signatures" { f.sig_blanks } else { f.blanks }),
            page_range: f.range.to_string(),
            skip: self.skip.clone(),
            split_spreads: f.split,
            join: if f.join { f.join_n.clamp(0, 2) as i64 + 2 } else { 0 },
            join_dir: (if f.join_dir == 1 { "v" } else { "h" }).into(),
            join_order: f.join_order.trim().to_string(),
            export_print: f.out_print,
            export_layers: f.out_layers,
            export_combined: f.out_combined,
            pdf_standard: pick(&STD_KEYS, f.std),
            icc_profile: {
                let v = self.icc_values.get(f.icc as usize).cloned().unwrap_or("keep".into());
                if v == CHOOSE { "keep".into() } else { v }
            },
            crease: pick(&CREASE_PRESETS, f.crease),
            crease_dir: pick(&["v", "h"], f.crease_dir),
            crease_pos: f.crease_pos.trim().to_string(),
            crease_marks: f.crease_marks,
            tile_scale: f.tile_scale as f64,
            tile_overlap: f.tile_overlap as f64,
            sig_pages: [0, 4, 8, 16, 32].get(f.sig_pages as usize).copied().unwrap_or(0),
            binding: pick(&["perfect", "sewn"], f.binding),
            milling: f.milling as f64,
            collation_marks: f.collation,
            export_dummy: f.out_dummy,
            text_to_curves: f.out_curves,
            rgb_to_cmyk: f.out_cmyk,
        };
        // creases: what the preset / the detected PDF gives
        if s.crease == "pdf" {
            match &self.crease_detected {
                Some(det) if det.found() => {
                    s.crease_dir = if det.main_vertical() { "v".into() } else { "h".into() };
                    s.crease_pos = format_positions(if det.main_vertical() { &det.vertical } else { &det.horizontal });
                }
                _ => s.crease_pos.clear(),
            }
        } else if s.crease != "custom" {
            s.crease_pos.clear();
        }
        s
    }

    pub fn sheet_key(&self, ui: &AppWindow) -> String {
        sheet_keys().get(ui.get_form().sheet as usize).cloned().unwrap_or_default()
    }

    pub fn apply_settings(&mut self, ui: &AppWindow, s: &Settings, sheet_key: Option<&str>) {
        self.loading = true;
        let mut f = ui.get_form();
        let idx = |list: &[&str], v: &str| list.iter().position(|x| *x == v).map(|i| i as i32);
        if let Some(i) = idx(&MODES, &s.mode) {
            f.mode = i;
        }
        if let Some(k) = sheet_key {
            if let Some(i) = sheet_keys().iter().position(|x| x == k) {
                f.sheet = i as i32;
            }
        }
        f.sheet_w = s.sheet_w as f32;
        f.sheet_h = s.sheet_h as f32;
        f.orientation = idx(&["auto", "portrait", "landscape"], &s.orientation).unwrap_or(0);
        f.margin = s.margin as f32;
        let manual = s.cols > 0 && s.rows > 0;
        f.manual = manual;
        if manual {
            f.cols = s.cols as f32;
            f.rows = s.rows as f32;
        }
        f.gutter_x = s.gutter_x as f32;
        f.gutter_y = s.gutter_y as f32;
        f.rotation = idx(&["auto", "0", "90"], &s.rotation).unwrap_or(0);
        f.bleed = s.bleed as f32;
        f.bleed_fill = idx(&["off", "mirror", "stretch"], &s.bleed_fill).unwrap_or(0);
        f.tile_scale = s.tile_scale as f32;
        f.tile_overlap = s.tile_overlap as f32;
        f.assume = s.assume_bleed as f32;
        f.duplex = s.duplex;
        f.flip = idx(&["long", "short"], &s.duplex_flip).unwrap_or(0);
        f.back_dx = s.back_dx as f32;
        f.back_dy = s.back_dy as f32;
        f.back_rot = s.back_rot as f32;
        f.back_or = idx(&["book", "calendar"], &s.back_orientation).unwrap_or(0);
        f.crop = s.crop_marks;
        f.mark_off = s.mark_offset as f32;
        f.mark_len = s.mark_length as f32;
        f.mark_w = s.mark_weight as f32;
        f.reg = s.reg_marks;
        f.color_bar = s.color_bar;
        f.numbering = s.numbering;
        f.num_count = s.num_count as f32;
        f.num_start = s.num_start as f32;
        f.num_format = ss(s.num_format.as_str());
        f.num_source = idx(&["count", "table"], &s.num_source).unwrap_or(0);
        f.num_table = ss(s.num_table.as_str());
        f.num_x = s.num_x as f32;
        f.num_y = s.num_y as f32;
        f.num_size = s.num_size as f32;
        f.num_rot = if s.num_rot == 90 { 1 } else { 0 };
        f.num_color = if s.num_color == "spot" { 1 } else { 0 };
        f.num2 = s.num2;
        f.num2_x = s.num2_x as f32;
        f.num2_y = s.num2_y as f32;
        self.num_fields = s.number_fields();
        self.num_other.clear();
        f.slug = s.slug;
        f.creep = s.creep as f32;
        f.spine = idx(&["left", "right"], &s.spine).unwrap_or(0);
        f.creep_mode = idx(&["shift", "scale"], &s.creep_mode).unwrap_or(0);
        f.blanks = idx(&["end", "before_back"], &s.blanks).unwrap_or(0);
        f.sig_blanks = f.blanks;
        f.sig_pages = [0i64, 4, 8, 16, 32].iter().position(|v| *v == s.sig_pages).unwrap_or(0) as i32;
        f.binding = idx(&["perfect", "sewn"], &s.binding).unwrap_or(0);
        f.milling = s.milling as f32;
        f.collation = s.collation_marks;
        f.out_dummy = s.export_dummy;
        f.out_curves = s.text_to_curves;
        f.out_cmyk = s.rgb_to_cmyk;
        f.crease = idx(&CREASE_PRESETS, &s.crease).unwrap_or(0);
        f.crease_dir = idx(&["v", "h"], &s.crease_dir).unwrap_or(0);
        f.crease_pos = ss(if s.crease == "custom" { s.crease_pos.as_str() } else { "" });
        f.crease_marks = s.crease_marks;
        f.range = ss(s.page_range.as_str());
        self.skip = s.skip.clone();
        f.split = s.split_spreads;
        f.join = imprimo_core::join::active(s);
        f.join_n = (s.join.clamp(2, 4) - 2) as i32;
        f.join_dir = if s.join_dir == "v" { 1 } else { 0 };
        f.join_order = ss(s.join_order.as_str());
        f.out_print = s.export_print;
        f.out_layers = s.export_layers;
        f.out_combined = s.export_combined;
        f.std = idx(&STD_KEYS, &s.pdf_standard).unwrap_or(0);
        ui.set_form(f);
        self.show_table(ui);
        self.show_num_fields(ui);
        let icc = if s.icc_profile != "keep" && s.icc_profile != "bundled" && !self.icc_values.contains(&s.icc_profile) {
            self.add_icc(ui, &s.icc_profile)
        } else {
            self.icc_values.iter().position(|v| *v == s.icc_profile).map(|i| i as i32).unwrap_or(0)
        };
        let mut f = ui.get_form();
        f.icc = icc.max(0);
        ui.set_form(f);
        self.icc_prev = icc.max(0);
        self.loading = false;
        self.sheet_changed(ui);
    }

    fn load_settings(&mut self, ui: &AppWindow) {
        let mut s: Settings = self.store.get("settings").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
        s.page_range.clear();
        s.skip.clear();
        let key = self.store.str("sheet_key", SHEET_PRESETS[0].0);
        self.apply_settings(ui, &s, Some(&key));
    }

    pub fn store_settings(&mut self, ui: &AppWindow) {
        let s = self.read_settings(ui);
        let key = self.sheet_key(ui);
        self.store.set("settings", serde_json::to_value(&s).unwrap_or_default());
        self.store.set("sheet_key", key);
        let d = self.last_dir.clone();
        self.store.set("last_dir", d);
    }

    pub fn sheet_changed(&mut self, ui: &AppWindow) {
        let key = self.sheet_key(ui);
        if let Some((_, w, h)) = SHEET_PRESETS.iter().find(|p| p.0 == key) {
            let mut f = ui.get_form();
            f.sheet_w = *w as f32;
            f.sheet_h = *h as f32;
            ui.set_form(f);
        }
        self.changed(ui);
    }

    // ------------------------------------------------------------ changes

    pub fn changed(&mut self, ui: &AppWindow) {
        if self.loading {
            return;
        }
        self.set_dirty(ui, true);
        self.update_visibility(ui);
        self.sync_job(ui);
        let weak = self.ui.clone();
        self.timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(180), move || {
            if let Some(ui) = weak.upgrade() {
                with_app(|a| a.refresh(&ui));
            }
        });
    }

    fn update_visibility(&mut self, ui: &AppWindow) {
        let f = ui.get_form();
        let mode = MODES.get(f.mode as usize).copied().unwrap_or("repeat");
        let mut st = ui.get_st();
        let sig = mode == "signatures";
        st.milling_visible = f.binding == 0;
        st.dummy_enabled = mode == "booklet" || sig;
        st.mode_hint = ss(t(&format!("mode_hint_{mode}")));
        let booklet = mode == "booklet" || sig;
        let tile = mode == "tile";
        let gang = mode == "gang";
        st.range_enabled = !gang;
        if gang {
            self.ensure_jobs(ui);
        }
        st.duplex_enabled = !booklet && !tile;
        st.duplex_text = ss(if booklet { t("duplex_booklet") } else { t("duplex") });
        st.two_sided = booklet || f.duplex;
        st.booklet_like = booklet;
        let key = self.sheet_key(ui);
        st.sheet_editable = key == "custom";
        st.orientation_enabled = key != "fit";
        if key == "fit" && !f.manual {
            let mut f2 = ui.get_form();
            f2.manual = true;
            ui.set_form(f2);
        }
        st.has_layers = !self.layers.is_empty();
        ui.set_st(st);
        self.update_crease_panel(ui);
        self.update_summaries(ui);
    }

    fn update_summaries(&self, ui: &AppWindow) {
        self.update_cut_section(ui);
        {
            let s = self.read_settings(ui);
            let a = imprimo_core::render::format_number(&s.num_format, s.num_start);
            let b = imprimo_core::render::format_number(&s.num_format, s.num_start + s.num_count - 1);
            let mut st = ui.get_st();
            st.num_example = ss(if s.num_source == "table" { tf("data_count", &[("n", &ui.get_data_rows())]) } else { tf("num_example", &[("a", &a), ("b", &b)]) });
            ui.set_st(st);
        }
        let f = ui.get_form();
        let mut st = ui.get_st();
        let sep = " · ";
        let combo = |list: &[SharedString], i: i32| list.get(i as usize).map(|s| s.to_string()).unwrap_or_default();
        st.s_file = ss(match (&self.path, &self.infos) {
            (Some(p), Some(infos)) if !infos.is_empty() => {
                let i0 = &infos[0];
                format!(
                    "{}{sep}{}{sep}{} × {} mm",
                    basename(p),
                    tf("sum_pages", &[("n", &infos.len())]),
                    num((to_mm(i0.vis_w) * 10.0).round() / 10.0),
                    num((to_mm(i0.vis_h) * 10.0).round() / 10.0)
                )
            }
            (Some(p), _) => basename(p),
            _ => t("no_file"),
        });
        let modes: Vec<SharedString> = MODES.iter().map(|m| ss(t(&format!("mode_{m}")))).collect();
        let rng = f.range.trim().to_string();
        st.s_mode = ss(combo(&modes, f.mode) + &if !rng.is_empty() && st.range_enabled { format!("{sep}{rng}") } else { String::new() });
        st.s_gang = ss(tf("sum_jobs", &[("n", &self.jobs.len())]));
        let spine = if f.spine == 1 { format!("{}{sep}", t("sum_spine_right")) } else { String::new() };
        st.s_booklet = ss(spine.clone() + &tf(if f.creep_mode == 1 && f.creep > 0.0 { "sum_creep_scale" } else { "sum_creep" }, &[("mm", &num(f.creep as f64))]));
        let sigp = [t("sig_auto"), "4".into(), "8".into(), "16".into(), "32".into()];
        let bind = [t("binding_perfect"), t("binding_sewn")];
        st.s_sig = ss(format!("{spine}{}{sep}{}", sigp.get(f.sig_pages as usize).cloned().unwrap_or_default(), bind.get(f.binding as usize).cloned().unwrap_or_default()));
        let tt = if f.tile_target == 0 { t("tile_target_custom") } else { TILE_TARGETS[f.tile_target as usize].0.to_string() };
        st.s_tile = ss(format!("{tt}{sep}{} %", num(f.tile_scale as f64)));
        let key = self.sheet_key(ui);
        let sheet = match key.as_str() {
            "custom" => format!("{} × {} mm", num(f.sheet_w as f64), num(f.sheet_h as f64)),
            "fit" => t("sheet_fit"),
            k => k.to_string(),
        };
        let mut parts = vec![sheet];
        if f.orientation != 0 {
            parts.push([t("or_auto"), t("or_portrait"), t("or_landscape")][f.orientation as usize].clone());
        }
        parts.push(tf("sum_margin", &[("mm", &num(f.margin as f64))]));
        st.s_sheet = ss(parts.join(sep));
        let mut parts = vec![if f.manual { t("sum_manual") } else { t("sum_auto") }];
        if let Some(p) = &self.plan {
            if p.cols > 0 {
                parts.push(format!("{} × {}", p.cols, p.rows));
            }
        }
        if f.gutter_x > 0.0 || f.gutter_y > 0.0 {
            parts.push(tf("sum_gaps", &[("x", &num(f.gutter_x as f64)), ("y", &num(f.gutter_y as f64))]));
        }
        st.s_grid = ss(parts.join(sep));
        let flips = [t("flip_long"), t("flip_short")];
        st.s_duplex = ss(if !st.duplex_enabled && f.mode == 5 {
            t("sum_off")
        } else if f.duplex || !st.duplex_enabled {
            flips[f.flip as usize].clone()
        } else {
            t("sum_off")
        });
        let mut parts = vec![format!("{} mm", num(f.bleed as f64))];
        if f.bleed_fill != 0 {
            parts.push([t("bleed_fill_off"), t("bleed_fill_mirror"), t("bleed_fill_stretch")][f.bleed_fill as usize].clone());
        }
        st.s_bleed = ss(parts.join(sep));
        let marks: Vec<String> = [("sum_crop", f.crop), ("sum_reg", f.reg), ("sum_slug", f.slug)].iter().filter(|(_, on)| *on).map(|(k, _)| t(k)).collect();
        st.s_marks = ss(if marks.is_empty() { t("sum_none") } else { marks.join(sep) });
        let mut cr = t(&format!("crease_{}", CREASE_PRESETS[f.crease as usize]));
        if f.crease != 0 && !f.crease_pos.trim().is_empty() {
            cr += &format!("{sep}{} mm", f.crease_pos.trim());
        }
        st.s_crease = ss(cr);
        let names: Vec<String> = self.layers.iter().filter(|e| e.layer.kind != "crease").map(|e| e.layer.display_name()).collect();
        st.s_layers = ss(if names.is_empty() { t("sum_none") } else { names.join(sep) });
        let stds: Vec<String> = vec![
            tf("std_keep", &[("std", &self.profile.as_ref().and_then(|p| p.pdfx.clone()).unwrap_or_else(|| t("src_no_std")))]),
            t("std_none"),
            "PDF/X-1a:2001".into(),
            "PDF/X-1a:2003".into(),
            "PDF/X-3:2002".into(),
            "PDF/X-3:2003".into(),
            "PDF/X-4".into(),
        ];
        let std_name = stds.get(f.std as usize).cloned().unwrap_or_default();
        let mut ex = vec![std_name];
        if f.out_cmyk {
            ex.push(t("sum_cmyk_short"));
        }
        if f.out_curves {
            ex.push(t("sum_curves_short"));
        }
        st.s_export = ss(ex.join(sep));
        ui.set_st(st);
    }

    // ------------------------------------------------------------ job presets

    /// The guide “What are you printing?”: its job, both sides, sheet (0 SRA3, 1 A3, 2 A4).
    pub fn apply_wizard(&mut self, ui: &AppWindow, job: usize, both: bool, sheet: usize) {
        let key = match job {
            0 | 2 => if both { "preset_cards" } else { "preset_cards_1s" },
            1 => "preset_cards_1s",
            3 => "preset_invite",
            4 => "preset_booklet",
            5 => "preset_signatures",
            6 => "preset_tickets",
            _ => "preset_poster",
        };
        let Some(k) = presets::builtins().iter().position(|p| p.builtin == key) else { return };
        self.job_chosen(ui, k as i32 + 1);
        let sheet_key = ["SRA3 (320 × 450)", "A3 (297 × 420)", "A4 (210 × 297)"][sheet.min(2)];
        let mut s = self.read_settings(ui);
        if job == 6 {
            s.duplex = both;
        }
        self.apply_settings(ui, &s, Some(sheet_key));
        self.changed(ui);
    }

    /// The card "What are you printing": the preset or mode with the piece size, and a
    /// short line about the sheet (pieces, sides, bleed).
    fn update_job_card(&self, ui: &AppWindow) {
        let f = ui.get_form();
        let sep = " · ";
        let mode = MODES.get(f.mode as usize).copied().unwrap_or("repeat");
        let mut title = match self.job_at(ui.get_job_index()) {
            Some(p) if p.builtin.is_empty() => p.name.clone(),
            Some(p) => t(&p.builtin),
            None => t(&format!("mode_short_{mode}")),
        };
        if let Some(i0) = self.infos.as_ref().and_then(|v| v.first()) {
            title += &format!("{sep}{} × {} mm", fmt_mm(to_mm(i0.vis_w)), fmt_mm(to_mm(i0.vis_h)));
        }
        let mut parts = vec![];
        let key = self.sheet_key(ui);
        parts.push(match key.as_str() {
            "custom" => format!("{} × {} mm", num(f.sheet_w as f64), num(f.sheet_h as f64)),
            "fit" => t("sheet_fit"),
            k => k.split(" (").next().unwrap_or(k).to_string(),
        });
        if let Some(p) = &self.plan {
            if let Some(sd) = p.sides.first() {
                if matches!(mode, "repeat" | "sequential" | "cutstack" | "gang") {
                    parts.push(tf("card_pieces", &[("n", &sd.items.len())]));
                }
            }
            parts.push(tf("card_sheets", &[("n", &p.n_sheets)]));
            parts.push(t(if p.sides.iter().any(|sd| sd.is_back) { "sum_duplex" } else { "sum_simplex" }));
        }
        if f.spine == 1 && matches!(mode, "booklet" | "signatures") {
            parts.push(t("sum_spine_right"));
        }
        parts.push(tf("card_bleed", &[("mm", &num(f.bleed as f64))]));
        let run = self.update_run(ui);
        if let Some(r) = &run {
            parts.push(r.clone());
        }
        let mut st = ui.get_st();
        st.job_title = ss(title);
        st.job_sub = ss(if self.src.is_some() { parts.join(sep) } else { t("card_no_file") });
        ui.set_st(st);
    }

    /// Print run and paper: how many copies of the imposed PDF and how many sheets to
    /// prepare (run + set-up sheets + a percentage). Returns the short line for the card.
    fn update_run(&self, ui: &AppWindow) -> Option<String> {
        let qty = ui.get_run_qty().max(0.0).round() as u64;
        let setup = ui.get_run_setup().max(0.0).round() as u64;
        let pct = ui.get_run_pct().max(0.0) as f64;
        let s = self.read_settings(ui);
        let mode = s.mode.as_str();
        let numbered = imprimo_core::plan::numbered(&s);
        let note = |k: &str| ui.set_run_note(ss(t(k)));
        let Some(p) = self.plan.as_ref().filter(|_| qty > 0) else {
            ui.set_run_total(ss(""));
            ui.set_run_lines(model(vec![]));
            ui.set_run_summary(ss(t("run_none")));
            note("run_hint");
            return None;
        };
        // what one copy of the imposed PDF gives: in repeat mode every page k times,
        // otherwise one set (one booklet, one of each page, all numbered tickets)
        let per_copy = if mode == "repeat" && !numbered { p.sides.first().map(|sd| sd.items.len()).unwrap_or(1).max(1) as u64 } else { 1 };
        let copies = qty.div_ceil(per_copy);
        let run_sheets = copies * p.n_sheets as u64;
        let extra = (run_sheets as f64 * pct / 100.0).ceil() as u64;
        let total = run_sheets + setup + extra;
        let duplex = p.sides.iter().any(|sd| sd.is_back);
        let sheet = {
            let k = self.sheet_key(ui);
            match k.as_str() {
                "custom" | "fit" => format!("{} × {} mm", num((to_mm(p.sheet_w)).round()), num((to_mm(p.sheet_h)).round())),
                k => k.split(" (").next().unwrap_or(k).to_string(),
            }
        };
        ui.set_run_total(ss(tf("run_total", &[("n", &total), ("sheet", &sheet)])));
        let mut lines = vec![];
        let mut push = |a: String, b: String| {
            lines.push(ss(a));
            lines.push(ss(b));
        };
        if per_copy > 1 && p.n_sheets > 1 {
            // several designs, each on its own sheet: copies × sheets, pieces of each design
            push(t("run_for_run"), tf("run_for_run_multi", &[("c", &copies), ("h", &p.n_sheets), ("s", &run_sheets)]));
            push(t("run_each"), tf("run_each_v", &[("c", &copies), ("k", &per_copy), ("n", &(copies * per_copy))]));
        } else if per_copy > 1 {
            push(t("run_for_run"), tf("run_for_run_v", &[("s", &run_sheets), ("k", &per_copy), ("n", &(copies * per_copy))]));
        } else {
            push(t("run_for_run"), tf("run_copies_v", &[("c", &copies), ("s", &run_sheets)]));
        }
        push(t("run_waste"), tf("run_waste_v", &[("a", &setup), ("b", &extra)]));
        push(t("run_clicks"), tf(if duplex { "run_clicks_duplex" } else { "run_clicks_simplex" }, &[("n", &(total * if duplex { 2 } else { 1 }))]));
        if per_copy > 1 && copies * per_copy > qty {
            push(t("run_spare"), tf("run_spare_v", &[("n", &(copies * per_copy - qty))]));
        }
        ui.set_run_lines(model(lines));
        ui.set_run_summary(ss(tf("run_summary", &[("q", &qty), ("n", &total)])));
        note(if numbered {
            "run_hint_numbered"
        } else if mode == "booklet" || mode == "signatures" {
            "run_hint_booklet"
        } else if per_copy > 1 && p.n_sheets > 1 {
            "run_hint_pages"
        } else {
            "run_hint_ok"
        });
        Some(tf("run_summary", &[("q", &qty), ("n", &total)]))
    }

    pub fn run_changed(&mut self, ui: &AppWindow) {
        self.store.set("run/setup", ui.get_run_setup() as f64);
        self.store.set("run/pct", ui.get_run_pct() as f64);
        self.update_job_card(ui);
        self.set_dirty(ui, true);
    }

    pub fn job_chosen(&mut self, ui: &AppWindow, index: i32) {
        let Some(p) = self.job_at(index) else { return };
        let mut s = p.to_settings();
        // a preset with its own page list sets it, the others keep the one typed
        if !p.settings.contains_key("page_range") {
            s.page_range = ui.get_form().range.to_string();
        }
        if p.spine().is_none() {
            s.spine = self.read_settings(ui).spine;
        }
        self.apply_settings(ui, &s, Some(&p.sheet_key));
        self.crease_key = None;
        self.changed(ui);
        let name = if p.builtin.is_empty() { p.name.clone() } else { t(&p.builtin) };
        self.status(ui, &tf("job_applied", &[("name", &name)]), 6);
    }

    fn sync_job(&self, ui: &AppWindow) {
        let cur = self.read_settings(ui);
        let key = self.sheet_key(ui);
        let n = 1 + presets::builtins().len() + self.job_presets.len();
        let mut m = 0;
        for i in 1..n as i32 {
            if let Some(p) = self.job_at(i) {
                let mut s = p.to_settings();
                if p.spine().is_none() {
                    s.spine = cur.spine.clone();
                }
                if p.sheet_key == key && presets::same(&s, &cur) {
                    m = i;
                    break;
                }
            }
        }
        if ui.get_job_index() != m {
            ui.set_job_index(m);
        }
    }

    pub fn store_jobs(&mut self, ui: &AppWindow) {
        let t = presets::dumps(&self.job_presets);
        self.store.set("job_presets", t);
        self.fill_job_combo(ui);
        self.sync_job(ui);
    }

    pub fn current_user_preset_name(&self, ui: &AppWindow) -> String {
        match self.job_at(ui.get_job_index()) {
            Some(p) if p.builtin.is_empty() => p.name,
            _ => String::new(),
        }
    }

    /// `keep_range`: the page list (order, turns) is saved in the preset too.
    pub fn save_job_preset(&mut self, ui: &AppWindow, name: &str, keep_range: bool) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let mut new = presets::from_settings(name, &self.read_settings(ui), &self.sheet_key(ui));
        if keep_range {
            new.settings.insert("page_range".into(), ui.get_form().range.trim().into());
        }
        if self.job_presets.iter().any(|p| p.name == name) {
            let uw = ui.as_weak();
            let name = name.to_string();
            crate::dialogs::ask(&tf("job_overwrite", &[("name", &name)]), move |yes| {
                if let (true, Some(ui)) = (yes, uw.upgrade()) {
                    with_app(|a| a.put_job_preset(&ui, &name, new));
                }
            });
            return;
        }
        self.put_job_preset(ui, name, new);
    }

    /// A new job preset, or the one with the same name replaced.
    fn put_job_preset(&mut self, ui: &AppWindow, name: &str, new: Preset) {
        match self.job_presets.iter().position(|p| p.name == name) {
            Some(i) => self.job_presets[i] = new,
            None => self.job_presets.push(new),
        }
        self.store_jobs(ui);
        self.status(ui, &tf("job_saved", &[("name", &name)]), 6);
    }

    // ------------------------------------------------------------ status line

    pub fn status(&mut self, ui: &AppWindow, text: &str, secs: u64) {
        ui.set_status(ss(text));
        let weak = self.ui.clone();
        self.status_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(secs.max(1)), move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_status(ss(""));
            }
        });
    }

    // ------------------------------------------------------------ files

    pub fn open_file(&mut self, ui: &AppWindow, path: &str) {
        let mut next = self.next_images.take();
        if next.is_none() && imprimo_core::pictures::is_picture(path) {
            self.images_ask(ui, vec![path.to_string()]);
            return;
        }
        let doc = match &mut next {
            Some(n) => self.images_pdf(path, n),
            None => self.pdf(path),
        };
        let doc = match doc {
            Ok(d) => d,
            Err(e) => {
                crate::dialogs::warn(&e.0);
                return;
            }
        };
        self.src = Some(doc.clone());
        self.base = Some(doc.clone());
        self.extra_docs.clear();
        self.extra_paths.clear();
        self.project = None;
        self.dirty = false;
        self.edits = None;
        self.page_sel.clear();
        ui.set_pages_edited(false);
        ui.set_page_sel_count(0);
        self.path = Some(path.to_string());
        self.images = next.and_then(|n| Some(images::Images { job: n.job, file: n.file? }));
        if !self.quiet_open {
            // a new PDF starts at the first step (a restored tab keeps its own step)
            ui.set_tab(0);
            if let Some(d) = Path::new(path).parent() {
                self.last_dir = d.to_string_lossy().into_owned();
            }
            self.add_recent(path);
            self.fill_recent(ui);
        }
        self.infos = None;
        self.infos_key = None;
        self.crease_key = None;
        self.reset_jobs();
        self.layers.clear();
        self.gang_active = false;
        if let Some(p) = &self.preview {
            p.send(Request::Clear);
        }
        self.profile = Some(detect_profile(&doc));
        let f = scan(&doc, None);
        self.findings = Some(f.clone());
        self.main_findings = Some(f);
        self.side_idx = 0;
        self.ink_clear(ui);
        self.view.fit = true;
        self.view.zoom = 1.0;
        let mut form = ui.get_form();
        form.range = ss("");
        self.skip.clear(); // like the pages, it belongs to one job
        // numbers belong to one job: a new PDF starts without them (a project and a restored
        // tab bring their own settings; the fields' place and look are kept for next time)
        let numbering_off = form.numbering && !self.quiet_open && !self.loading;
        if numbering_off {
            form.numbering = false;
        }
        // a PDF that says it is read right to left gets its spine on the right, and the next
        // one without it goes back to the left (a side chosen by hand stays)
        let rtl = reads_right_to_left(&doc);
        let was_rtl = self.store.bool("spine_auto", false);
        self.store.set("spine_auto", rtl);
        let spine_auto = rtl && !self.quiet_open && !self.loading;
        if spine_auto {
            form.spine = 1;
        } else if was_rtl && !rtl {
            form.spine = 0;
        }
        ui.set_form(form);
        ui.set_run_qty(0.0);
        self.describe_source(ui);
        self.rebuild_layer_rows(ui);
        self.refresh(ui);
        self.sync_tabs(ui);
        let notes: Vec<String> = [(spine_auto, "spine_auto"), (numbering_off, "num_off_new")].iter().filter(|n| n.0).map(|n| t(n.1)).collect();
        if !notes.is_empty() {
            self.status(ui, &notes.join(" "), 8);
        }
        // three short tips the first time a PDF is open (Help → Tips shows them again)
        if !self.quiet_open && !self.store.bool("tips_done", false) && ui.get_level_known() {
            ui.set_tip_step(1);
        } else if !self.quiet_open && !self.store.bool("dock_seen", false) && ui.get_level_known() {
            // who knows Imprimo from before: the tools have moved
            ui.set_tip_step(4);
        }
    }

    fn describe_source(&mut self, ui: &AppWindow) {
        let (Some(doc), Some(path), Some(pr)) = (&self.src, &self.path, &self.profile) else { return };
        let raw = match analyze(doc, 0.0, false) {
            Ok(r) => r,
            Err(e) => {
                ui.set_file_lines(model(vec![FileLine { text: ss(e.0), bold: false, gray: false }]));
                return;
            }
        };
        let spreads = spread_pages(&raw);
        let mut st = ui.get_st();
        st.show_split = !spreads.is_empty();
        st.show_join = raw.len() >= 2 && raw.iter().all(|p| (p.vis_w - raw[0].vis_w).abs() <= 1.0 && (p.vis_h - raw[0].vis_h).abs() <= 1.0);
        ui.set_st(st);
        let p = if spreads.is_empty() {
            raw[0].clone()
        } else {
            raw.iter().cloned().fold(raw[0].clone(), |a, b| if b.vis_w < a.vis_w { b } else { a })
        };
        let pages_txt = if !spreads.is_empty() {
            tf("src_spreads", &[("n", &(raw.len() + spreads.len())), ("pdf", &raw.len()), ("s", &spreads.len())])
        } else {
            let n = raw.len();
            tf(if n == 1 { "src_page_one" } else if n < 5 { "src_pages_few" } else { "src_pages" }, &[("n", &n)])
        };
        let trim = if p.has_trim { t("src_trim_ok") } else { t("src_trim_no") };
        let std = pr.pdfx.clone().or(pr.pdfa.clone()).unwrap_or_else(|| t("src_no_std"));
        let intent = pr.pdfx_intent().map(|o| o.label()).unwrap_or_else(|| t("src_no_intent"));
        let app = pr.app();
        let mut lines = vec![
            FileLine { text: ss(basename(path)), bold: true, gray: false },
            FileLine { text: ss(format!("{pages_txt} · {:.1} × {:.1} mm", to_mm(p.vis_w), to_mm(p.vis_h))), bold: false, gray: false },
            FileLine { text: ss(format!("{trim} · {}", tf("src_bleed", &[("mm", &format!("{:.1}", to_mm(p.bleed_avail)))]))), bold: false, gray: false },
            FileLine { text: ss(format!("{std} · {intent} · PDF {}", pr.pdf_version)), bold: false, gray: false },
        ];
        if !app.is_empty() {
            lines.push(FileLine { text: ss(tf("src_made", &[("app", &app)])), bold: false, gray: true });
        }
        ui.set_file_lines(model(lines));
        ui.set_from_images(self.images.is_some());
        ui.set_std_keep_name(ss(pr.pdfx.clone().unwrap_or_else(|| t("src_no_std"))));
        let cur = ui.get_form().icc;
        self.fill_icc(ui);
        let mut f = ui.get_form();
        f.icc = cur;
        ui.set_form(f);
    }

    // ------------------------------------------------------------ gang run

    fn reset_jobs(&mut self) {
        self.jobs.clear();
        self.gang = None;
    }

    fn ensure_jobs(&mut self, ui: &AppWindow) {
        if let (Some(doc), Some(path)) = (&self.src, &self.path) {
            if self.jobs.is_empty() {
                self.jobs.push(Job { path: path.clone(), doc: doc.clone(), qty: 100, main: true });
                self.rebuild_job_rows(ui);
            }
        }
    }

    pub fn rebuild_job_rows(&self, ui: &AppWindow) {
        let rows: Vec<JobRow> = self
            .jobs
            .iter()
            .enumerate()
            .map(|(i, j)| JobRow { letter: ss(gang_letter(i)), name: ss(basename(&j.path)), qty: j.qty as i32, main: j.main })
            .collect();
        ui.set_jobs(model(rows));
    }

    pub fn add_jobs(&mut self, ui: &AppWindow, paths: Vec<String>) {
        if self.src.is_none() {
            crate::dialogs::info(&t("drop_here"));
            return;
        }
        self.ensure_jobs(ui);
        for p in paths {
            match open_pdf(&p) {
                Ok(d) => {
                    let qty = self.jobs[0].qty;
                    self.jobs.push(Job { path: p, doc: Arc::new(d), qty, main: false });
                }
                Err(e) => crate::dialogs::warn(&e.0),
            }
        }
        self.rebuild_job_rows(ui);
        self.changed(ui);
    }

    pub fn job_qty(&mut self, ui: &AppWindow, i: usize, v: usize) {
        if let Some(j) = self.jobs.get_mut(i) {
            j.qty = v.max(1);
        }
        self.changed(ui);
    }

    pub fn job_remove(&mut self, ui: &AppWindow, i: usize) {
        if i < self.jobs.len() && !self.jobs[i].main {
            self.jobs.remove(i);
        }
        self.rebuild_job_rows(ui);
        self.changed(ui);
    }

    /// Merges the jobs (their first one or two pages) into one PDF, so preview, export and
    /// preflight work with a single source (written to a temporary file for pdfium).
    fn gang_build(&mut self, s: &Settings) -> Result<Vec<GangJob>, ImposeError> {
        let key: Vec<String> = self.jobs.iter().map(|j| format!("{}#{:p}", j.path, Arc::as_ptr(&j.doc))).collect();
        let stale = self.gang.as_ref().is_none_or(|g| g.key != key || g.assume != s.assume_bleed);
        if stale {
            let mut out = Document::with_version("1.6");
            let pages_id = out.new_object_id();
            let mut kids = vec![];
            let mut pages = vec![];
            for j in &self.jobs {
                let start = kids.len();
                let ids = page_ids(&j.doc);
                let mut cp = Copier::new(&j.doc);
                for pid in ids.iter().take(2) {
                    let Ok(pd) = j.doc.get_dictionary(*pid) else { continue };
                    let mut nd = cp.copy_dict(&mut out, pd);
                    for k in [&b"MediaBox"[..], b"CropBox", b"Rotate", b"Resources"] {
                        if !nd.has(k) {
                            if let Some(v) = inherited(&j.doc, *pid, k) {
                                let v = cp.copy(&mut out, &v.clone());
                                nd.set(k.to_vec(), v);
                            }
                        }
                    }
                    nd.set("Parent", Object::Reference(pages_id));
                    nd.remove(b"Annots");
                    kids.push(Object::Reference(out.add_object(nd)));
                }
                pages.push((start..kids.len()).collect());
            }
            let mut pd = Dictionary::new();
            pd.set("Type", Object::Name(b"Pages".to_vec()));
            pd.set("Count", Object::Integer(kids.len() as i64));
            pd.set("Kids", Object::Array(kids));
            out.objects.insert(pages_id, Object::Dictionary(pd));
            let mut cat = Dictionary::new();
            cat.set("Type", Object::Name(b"Catalog".to_vec()));
            cat.set("Pages", Object::Reference(pages_id));
            let cat = out.add_object(cat);
            out.trailer.set("Root", Object::Reference(cat));
            let path = std::env::temp_dir().join(format!("imprimo-gang-{}.pdf", std::process::id()));
            out.save(&path).map_err(|e| ImposeError(e.to_string()))?;
            if let Some(p) = &self.preview {
                p.send(Request::Clear);
            }
            let infos = Arc::new(analyze(&out, s.assume_bleed, false)?);
            let findings = scan(&out, None);
            self.gang = Some(Gang { key, assume: s.assume_bleed, doc: Arc::new(out), path, pages, infos, findings });
        }
        let g = self.gang.as_ref().unwrap();
        Ok(self.jobs.iter().zip(&g.pages).map(|(j, pg)| GangJob { name: basename(&j.path), pages: pg.clone(), qty: j.qty }).collect())
    }

    fn gang_job_of(&self, page: usize) -> Option<usize> {
        self.gang.as_ref()?.pages.iter().position(|p| p.contains(&page))
    }

    fn hark(n: usize) -> String {
        if n == 1 {
            t("sheets_1")
        } else if (2..=4).contains(&n) {
            t("sheets_2")
        } else {
            t("sheets_5")
        }
    }

    fn update_gang_info(&self, ui: &AppWindow) {
        let mut st = ui.get_st();
        st.gang_info = ss("");
        if let (true, Some(p)) = (self.gang_active, &self.plan) {
            if !p.gang.is_empty() {
                let slots = |k: usize| {
                    let form = if k == 1 {
                        "1"
                    } else if (2..=4).contains(&(k % 100)) && !(12..=14).contains(&(k % 100)) {
                        "2"
                    } else {
                        "5"
                    };
                    tf(&format!("gang_slots_{form}"), &[("k", &k)])
                };
                let mut rows = vec![];
                for (i, (_n, qty, k, made)) in p.gang.iter().enumerate() {
                    let extra = if made > qty { format!(" (+{})", made - qty) } else { String::new() };
                    rows.push(strip_tags(&tf("gang_row", &[("l", &gang_letter(i)), ("slots", &slots(*k)), ("made", made), ("extra", &extra)])));
                }
                let n = p.n_sheets;
                rows.push(tf("gang_total", &[("sheets", &format!("{n} {}", Self::hark(n))), ("slots", &slots(p.per_sheet))]));
                st.gang_info = ss(rows.join("\n"));
            }
        }
        ui.set_st(st);
    }

    // ------------------------------------------------------------ poster

    pub fn tile_target_chosen(&mut self, ui: &AppWindow, index: i32) {
        let Some((key, tw, th)) = TILE_TARGETS.get(index as usize).copied() else { return };
        if key == "custom" {
            return;
        }
        let Some(infos) = &self.infos else { return };
        let f = ui.get_form();
        let rf = parse_range(&f.range, infos.len()).ok().and_then(|r| r.first().cloned()).map(|i| &infos[i]).unwrap_or(&infos[0]);
        let (w, h) = (to_mm(rf.vis_w), to_mm(rf.vis_h));
        let (tw, th) = if (w > h) != (tw > th) { (th, tw) } else { (tw, th) };
        let mut f = ui.get_form();
        f.tile_scale = (((tw / w).min(th / h) * 1000.0).round() / 10.0) as f32;
        ui.set_form(f);
        self.changed(ui);
    }

    fn update_tile_info(&self, ui: &AppWindow, s: &Settings) {
        let Some(p) = &self.plan else { return };
        if s.mode != "tile" {
            return;
        }
        let k = s.tile_scale / 100.0;
        let (pw, ph) = (to_mm(p.page_w) * k, to_mm(p.page_h) * k);
        let mut st = ui.get_st();
        st.tile_info = ss(strip_tags(&tf(
            "tile_info",
            &[
                ("c", &p.cols),
                ("r", &p.rows),
                ("n", &(p.cols * p.rows)),
                ("w", &format!("{pw:.0}")),
                ("h", &format!("{ph:.0}")),
                ("sw", &format!("{:.0}", to_mm(p.sheet_w))),
                ("sh", &format!("{:.0}", to_mm(p.sheet_h))),
            ],
        )));
        ui.set_st(st);
        let (big, small) = (pw.max(ph), pw.min(ph));
        let mut idx = 0;
        for (j, (_, tw, th)) in TILE_TARGETS.iter().enumerate().skip(1) {
            let (tb, ts) = (tw.max(*th), tw.min(*th));
            if big <= tb + 1.0 && small <= ts + 1.0 && ((big - tb).abs() < 1.0 || (small - ts).abs() < 1.0) {
                idx = j as i32;
                break;
            }
        }
        let mut f = ui.get_form();
        if f.tile_target != idx {
            f.tile_target = idx;
            ui.set_form(f);
        }
    }

    // ------------------------------------------------------------ creasing

    fn crease_entry(&self) -> Option<&LayerEntry> {
        self.layers.iter().find(|e| e.layer.kind == "crease")
    }

    fn detect_creases(&mut self) {
        let key = (self.path.clone(), self.crease_entry().map(|e| e.layer.path.clone()));
        if Some(&key) == self.crease_key.as_ref() {
            return;
        }
        self.crease_key = Some(key);
        self.crease_detected = None;
        self.crease_from_print = false;
        if let Some(ce) = self.crease_entry() {
            self.crease_detected = Some(detect_any(&ce.doc, &ce.infos));
        } else if let (Some(doc), Some(infos)) = (&self.src, &self.infos) {
            let d = detect_any(doc, infos);
            self.crease_from_print = d.found();
            self.crease_detected = Some(d);
        }
    }

    pub fn choose_crease_pdf(&mut self, ui: &AppWindow) {
        if self.src.is_none() {
            crate::dialogs::info(&t("drop_here"));
            return;
        }
        let Some(path) = crate::dialogs::open_pdf(&t("crease_pick_title"), &self.last_dir) else { return };
        match self.load_layer(ui, &path, "crease") {
            Ok(e) => self.set_crease_entry(ui, e),
            Err(e) => crate::dialogs::warn(&e),
        }
    }

    fn set_crease_entry(&mut self, ui: &AppWindow, mut entry: LayerEntry) {
        if entry.infos.len() == 1 && self.src.as_ref().is_some_and(|d| page_ids(d).len() > 1) {
            entry.layer.pages = "first".into();
        }
        self.layers.retain(|e| e.layer.kind != "crease");
        self.layers.push(entry);
        self.crease_key = None;
        let mut f = ui.get_form();
        f.crease = CREASE_PRESETS.iter().position(|p| *p == "pdf").unwrap() as i32;
        ui.set_form(f);
        self.rebuild_layer_rows(ui);
        self.changed(ui);
    }

    pub fn remove_crease_pdf(&mut self, ui: &AppWindow) {
        self.layers.retain(|e| e.layer.kind != "crease");
        self.crease_key = None;
        self.changed(ui);
    }

    // ------------------------------------------------------------ joining pages into folders

    /// Panel order presets for `n` panels: (name key, order).
    fn join_presets(n: i64) -> Vec<(&'static str, &'static str)> {
        match n {
            2 => vec![("join_p_half", "4 1 / 2 3"), ("join_p_pdf", "")],
            3 => vec![("join_p_c_left", "1 6 5 / 2 3 4"), ("join_p_c_right", "5 6 1 / 2 3 4"), ("join_p_pdf", "")],
            _ => vec![("join_p_pdf", "")],
        }
    }

    /// The order presets in the panel and which one the order is (else "Custom").
    fn update_join_panel(&self, ui: &AppWindow, s: &Settings) {
        use imprimo_core::join::parse_order;
        let n = s.join.clamp(2, 4);
        let presets = Self::join_presets(n);
        let mut names: Vec<String> = presets.iter().map(|(k, _)| t(k)).collect();
        names.push(t("join_custom"));
        let cur = parse_order(&s.join_order, n as usize).ok();
        let idx = presets.iter().position(|(_, o)| cur.is_some() && parse_order(o, n as usize).ok() == cur).unwrap_or(presets.len());
        let mut st = ui.get_st();
        st.join_presets = model(names.into_iter().map(ss).collect());
        st.join_preset = idx as i32;
        ui.set_st(st);
    }

    /// Joining switched on or off, or another panel count: the first order preset, and the
    /// creases go to the joins (back to none when joining is off).
    pub fn join_toggled(&mut self, ui: &AppWindow) {
        let mut f = ui.get_form();
        let joins = CREASE_PRESETS.iter().position(|p| *p == "joins").unwrap_or(0) as i32;
        if f.join {
            let n = f.join_n.clamp(0, 2) as i64 + 2;
            f.join_order = ss(Self::join_presets(n)[0].1);
            if f.crease == 0 {
                f.crease = joins;
                f.crease_marks = true;
            }
        } else if f.crease == joins {
            f.crease = 0;
        }
        ui.set_form(f);
        self.join_pick = None;
        ui.set_join_pick_on(false);
        self.changed(ui);
    }

    pub fn join_preset(&mut self, ui: &AppWindow, i: usize) {
        let mut f = ui.get_form();
        let presets = Self::join_presets(f.join_n.clamp(0, 2) as i64 + 2);
        let Some((_, o)) = presets.get(i) else { return }; // "Custom": the field stays as it is
        f.join_order = ss(*o);
        ui.set_form(f);
        self.changed(ui);
    }

    /// The pointer tool on joined folders: the first click picks a panel, the second swaps
    /// the two pages in the order. A click beside the folders cancels. True when handled.
    fn join_click(&mut self, ui: &AppWindow, x: f64, y: f64) -> bool {
        use imprimo_core::join::parse_order;
        if self.joined.is_none() {
            return false;
        }
        let s = self.read_settings(ui);
        let n = s.join.clamp(2, 4) as usize;
        let vertical = s.join_dir == "v";
        let mut order = parse_order(&s.join_order, n).unwrap_or_default();
        if order.is_empty() {
            order = vec![(1..=n).collect()];
        }
        let hit = self.piece_at(ui, x, y).and_then(|i| {
            let it = self.plan.as_ref()?.sides.get(self.side_idx)?.items.get(i)?.clone();
            let p = it.page?;
            let (cx, cy) = self.view_to_card(ui, i, x, y)?;
            let k = if vertical { ((it.h - cy) / (it.h / n as f64)).floor() } else { (cx / (it.w / n as f64)).floor() };
            Some((p % order.len(), (k.max(0.0) as usize).min(n - 1), i))
        });
        let Some((r, k, item)) = hit else {
            if self.join_pick.take().is_some() {
                ui.set_join_pick_on(false);
                ui.set_status(ss(""));
            }
            return false;
        };
        match self.join_pick.take() {
            Some((r0, k0, _)) if (r0, k0) != (r, k) => {
                let (a, b) = (order[r0][k0], order[r][k]);
                order[r0][k0] = b;
                order[r][k] = a;
                let mut f = ui.get_form();
                f.join_order = ss(order.iter().map(|side| side.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(" / "));
                ui.set_form(f);
                ui.set_join_pick_on(false);
                self.status(ui, &tf("join_swapped", &[("a", &a), ("b", &b)]), 4);
                self.changed(ui);
            }
            Some(_) => {
                // the same panel again: cancel
                ui.set_join_pick_on(false);
                ui.set_status(ss(""));
            }
            None => {
                self.join_pick = Some((r, k, item));
                self.show_join_pick(ui);
                self.status(ui, &tf("join_pick", &[("p", &order[r][k])]), 30);
            }
        }
        true
    }

    /// The picked panel's frame over the preview (view px).
    fn show_join_pick(&mut self, ui: &AppWindow) {
        let shown = (|| {
            let (_, k, item) = self.join_pick?;
            let s = self.read_settings(ui);
            let n = s.join.clamp(2, 4) as f64;
            let it = self.plan.as_ref()?.sides.get(self.side_idx)?.items.get(item)?.clone();
            let r = if s.join_dir == "v" {
                [0.0, it.h - (k as f64 + 1.0) * it.h / n, it.w, it.h - k as f64 * it.h / n]
            } else {
                [k as f64 * it.w / n, 0.0, (k as f64 + 1.0) * it.w / n, it.h]
            };
            let dpr = ui.window().scale_factor() as f64;
            let s2w = self.s2w(ui, dpr);
            Some(view_box(&imprimo_core::geom::map_rect(&it.matrix, &r), &s2w, dpr))
        })();
        match shown {
            Some(b) => {
                ui.set_join_pick(b);
                ui.set_join_pick_on(true);
            }
            None => ui.set_join_pick_on(false),
        }
    }

    fn update_crease_panel(&mut self, ui: &AppWindow) {
        let f = ui.get_form();
        let preset = CREASE_PRESETS[f.crease as usize];
        let mode = MODES[f.mode as usize];
        let booklet = mode == "booklet" || mode == "signatures";
        let on = preset != "off" && !booklet;
        let from_pdf = on && preset == "pdf";
        let det = if from_pdf { self.crease_detected.clone() } else { None };
        let found = det.as_ref().is_some_and(|d| d.found());
        let ce_path = self.crease_entry().map(|e| e.layer.path.clone());
        let mut st = ui.get_st();
        st.crease_enabled = !booklet;
        st.crease_from_pdf = from_pdf;
        st.crease_rows = !from_pdf || found;
        st.crease_dir_enabled = on && preset != "pdf" && preset != "joins"; // joins: across the joining
        st.crease_pos_enabled = on && preset == "custom";
        st.crease_marks_enabled = on && (!from_pdf || found);
        if from_pdf {
            st.crease_src = ss(match (&ce_path, found) {
                (Some(p), _) => basename(p),
                (None, true) => t("crease_src_print"),
                _ => "–".into(),
            });
            st.crease_pick = ss(if ce_path.is_some() { t("crease_change") } else { t("crease_pick") });
            st.crease_has_file = ce_path.is_some();
        }
        let mut msg = vec![];
        if booklet {
            msg.push(t("crease_booklet"));
        } else if from_pdf {
            if let (true, Some(d)) = (found, &det) {
                let n = if d.main_vertical() { d.vertical.len() } else { d.horizontal.len() };
                let spot = if d.spot.is_empty() { "Crease".to_string() } else { d.spot.clone() };
                msg.push(tf("crease_found_n", &[("n", &n), ("spot", &spot)]));
                if !d.vertical.is_empty() && !d.horizontal.is_empty() {
                    msg.push(t("crease_both_dirs"));
                }
                if self.crease_from_print {
                    msg.push(t("crease_in_print_warn"));
                }
            } else if let Some(p) = &ce_path {
                msg.push(tf("crease_none_file", &[("file", &basename(p))]));
            } else {
                msg.push(t("crease_none_print"));
            }
        }
        ui.set_st(st);
        let mut form = ui.get_form();
        if on && preset != "custom" {
            let (mut vals, mut vertical) = (vec![], true);
            if let Some(p) = &self.plan {
                if let Some(spec) = crease_spec(&self.read_settings(ui), p.page_w, p.page_h) {
                    vals = spec.positions;
                    vertical = spec.vertical;
                }
            }
            form.crease_pos = ss(format_positions(&vals));
            if preset == "pdf" || preset == "joins" {
                form.crease_dir = if vertical { 0 } else { 1 };
            }
        } else if !on && preset != "custom" {
            form.crease_pos = ss("");
        }
        ui.set_form(form);
        if on {
            if let Some(p) = &self.plan {
                if let Some(spec) = crease_spec(&self.read_settings(ui), p.page_w, p.page_h) {
                    if !spec.rejected.is_empty() {
                        msg.push(tf("crease_outside", &[("pos", &format_positions(&spec.rejected))]));
                    }
                }
            }
            if preset == "custom" {
                if let Err(tok) = parse_positions(&ui.get_form().crease_pos) {
                    msg.push(tf("crease_bad", &[("tok", &tok)]));
                }
            }
        }
        let mut st = ui.get_st();
        st.crease_status = ss(msg.join("\n"));
        ui.set_st(st);
    }

    // ------------------------------------------------------------ layers

    fn load_layer(&self, ui: &AppWindow, path: &str, kind: &str) -> Result<LayerEntry, String> {
        let doc = self.pdf(path).map_err(|e| e.0)?;
        let s = self.read_settings(ui);
        let infos = analyze_for(&doc, &s).map_err(|e| e.0)?;
        let findings = scan(&doc, None);
        let kind = if kind.is_empty() { guess_kind(path, findings.spots.keys().map(|s| s.as_str())) } else { kind.to_string() };
        let layer = Layer::new(path, &kind);
        Ok(LayerEntry { layer, doc, infos: Arc::new(infos), findings })
    }

    pub fn add_layer(&mut self, ui: &AppWindow) {
        if self.src.is_none() {
            crate::dialogs::info(&t("drop_here"));
            return;
        }
        let Some(path) = crate::dialogs::open_pdf(&t("layer_dialog"), &self.last_dir) else { return };
        let mut e = match self.load_layer(ui, &path, "") {
            Ok(e) => e,
            Err(err) => {
                crate::dialogs::warn(&tf("cant_open", &[("err", &err)]));
                return;
            }
        };
        if e.layer.kind == "crease" {
            // crease lines are not a printed layer – they belong to the Creasing section
            self.set_crease_entry(ui, e);
            ui.set_sec11(true);
            self.status(ui, &t("crease_moved"), 8);
            return;
        }
        if e.infos.len() == 1 && self.src.as_ref().is_some_and(|d| page_ids(d).len() > 1) {
            e.layer.pages = "first".into();
        }
        self.layers.push(e);
        self.rebuild_layer_rows(ui);
        self.changed(ui);
    }

    fn printed_layers(&self) -> Vec<usize> {
        self.layers.iter().enumerate().filter(|(_, e)| e.layer.kind != "crease").map(|(i, _)| i).collect()
    }

    pub fn layer_changed(&mut self, ui: &AppWindow, row: usize, d: LayerData) {
        let Some(&i) = self.printed_layers().get(row) else { return };
        let first_spot = self.layers[i].findings.spots.keys().next().cloned().unwrap_or_default();
        let ly = &mut self.layers[i].layer;
        let new_kind = LAYER_COMBO.get(d.kind as usize).copied().unwrap_or("varnish").to_string();
        if new_kind != ly.kind {
            // follow the defaults of the new type unless the user changed the position
            let old_def = LAYER_KINDS.iter().find(|k| k.0 == ly.kind).map(|k| k.2).unwrap_or("above");
            if ly.position == old_def {
                ly.position = LAYER_KINDS.iter().find(|k| k.0 == new_kind).map(|k| k.2).unwrap_or("above").to_string();
            }
            ly.kind = new_kind;
        } else {
            ly.position = if d.pos == 1 { "below".into() } else { "above".into() };
        }
        ly.spot = if d.spot_auto { String::new() } else if d.spot.trim().is_empty() { ly.spot.clone() } else { d.spot.trim().to_string() };
        if !d.spot_auto && ly.spot.is_empty() {
            ly.spot = first_spot;
        }
        ly.overprint = d.overprint;
        ly.pages = if d.pages == 1 { "first".into() } else { "same".into() };
        ly.visible = d.visible;
        self.rebuild_layer_rows(ui);
        self.changed(ui);
    }

    pub fn layer_removed(&mut self, ui: &AppWindow, row: usize) {
        if let Some(&i) = self.printed_layers().get(row) {
            self.layers.remove(i);
        }
        self.rebuild_layer_rows(ui);
        self.changed(ui);
    }

    fn rebuild_layer_rows(&self, ui: &AppWindow) {
        let sel = self.selected_pages(ui, true);
        let rows: Vec<LayerData> = self
            .layers
            .iter()
            .filter(|e| e.layer.kind != "crease")
            .map(|e| {
                let ly = &e.layer;
                let checks = evaluate_layer(&e.findings, ly, &e.infos, self.infos.as_deref().map(|v| v.as_slice()).unwrap_or(&[]), &sel);
                LayerData {
                    title: ss(format!("{} · {}", ly.display_name(), basename(&ly.path))),
                    kind: LAYER_COMBO.iter().position(|k| *k == ly.kind).unwrap_or(0) as i32,
                    spot_auto: ly.spot.is_empty(),
                    spot: ss(ly.spot.as_str()),
                    spots: model(e.findings.spots.keys().map(|s| ss(s.as_str())).collect()),
                    pos: if ly.position == "below" { 1 } else { 0 },
                    overprint: ly.overprint,
                    pages: if ly.pages == "first" { 1 } else { 0 },
                    visible: ly.visible,
                    checks: model(checks.into_iter().map(|(l, t)| CheckItem { level: ss(l.as_str()), text: ss(t), fix: false }).collect()),
                }
            })
            .collect();
        ui.set_layers(model(rows));
    }

    // ------------------------------------------------------------ grid picker

    pub fn manual_toggled(&mut self, ui: &AppWindow, on: bool) {
        if on && !self.loading {
            if let Some(p) = &self.plan {
                if p.cols > 0 {
                    let mut f = ui.get_form();
                    f.cols = p.cols as f32;
                    f.rows = p.rows as f32;
                    ui.set_form(f);
                }
            }
        }
        self.changed(ui);
    }

    pub fn picked(&mut self, ui: &AppWindow, c: i32, r: i32) {
        let mut f = ui.get_form();
        f.cols = c as f32;
        f.rows = r as f32;
        f.manual = true;
        ui.set_form(f);
        self.changed(ui);
    }

    pub fn picker_hover(&mut self, ui: &AppWindow, c: i32, r: i32) {
        let mut st = ui.get_st();
        if c > 0 && r > 0 {
            st.picker_label = ss(strip_tags(&tf("picker_hover", &[("c", &c), ("r", &r), ("n", &(c * r))])));
            ui.set_st(st);
        } else {
            ui.set_st(st);
            self.layout_label(ui);
        }
    }

    fn layout_label(&self, ui: &AppWindow) {
        let mut st = ui.get_st();
        let mode = MODES[ui.get_form().mode as usize];
        st.picker_label = ss(match &self.plan {
            Some(p) if mode != "booklet" && mode != "signatures" => {
                let mut txt = strip_tags(&if p.skipped.is_empty() {
                    tf("layout_result", &[("c", &p.cols), ("r", &p.rows), ("n", &p.per_sheet)])
                } else {
                    tf("layout_result_skip", &[("c", &p.cols), ("r", &p.rows), ("x", &p.skipped.len()), ("n", &p.per_sheet)])
                });
                if let Some((c, r)) = p.cap {
                    txt += &format!("\n{}", strip_tags(&tf("layout_cap", &[("c", &c), ("r", &r)])));
                }
                txt
            }
            _ => strip_tags(&t("picker_hint")),
        });
        ui.set_st(st);
    }

    fn update_picker(&self, ui: &AppWindow) {
        let (w, h) = (300.0f64, 190.0f64); // picker area in the inspector (logical px)
        let mode = MODES[ui.get_form().mode as usize];
        let (sheet, cell, gap, cap, sel) = match &self.plan {
            Some(p) if mode != "booklet" && mode != "signatures" && p.cols > 0 => {
                let (cw, ch) = if p.rot != 0 { (p.page_h, p.page_w) } else { (p.page_w, p.page_h) };
                let (sheet, cap) = match p.cap {
                    Some(c) => (Some((p.sheet_w, p.sheet_h)), c),
                    None => (None, ((p.cols + 1).max(6), (p.rows + 1).max(6))),
                };
                (sheet, (cw, ch), p.gutter, cap, (p.cols, p.rows))
            }
            _ => (None, (85.0, 55.0), (0.0, 0.0), (0, 0), (0, 0)),
        };
        let (cols, rows) = cap;
        let mut cells = vec![];
        if cols > 0 && rows > 0 {
            let (cw, ch) = cell;
            let (gx, gy) = gap;
            let bw = cols as f64 * cw + (cols as f64 - 1.0) * gx;
            let bh = rows as f64 * ch + (rows as f64 - 1.0) * gy;
            let (sw, sh) = sheet.unwrap_or((bw * 1.15, bh * 1.15));
            let (aw, ah) = (w - 16.0, h - 16.0);
            let k = (aw / sw).min(ah / sh);
            let (pw, ph) = (sw * k, sh * k);
            let sx = 8.0 + (aw - pw) / 2.0;
            let sy = 8.0 + (ah - ph) / 2.0;
            let bx = sx + (pw - bw * k) / 2.0;
            let by = sy + (ph - bh * k) / 2.0;
            for r in 0..rows {
                for c in 0..cols {
                    cells.push(PickCell {
                        x: (bx + c as f64 * (cw + gx) * k) as f32,
                        y: (by + r as f64 * (ch + gy) * k) as f32,
                        w: (cw * k) as f32,
                        h: (ch * k) as f32,
                        c: c as i32,
                        r: r as i32,
                    });
                }
            }
            ui.set_pick_sheet_x(sx as f32);
            ui.set_pick_sheet_y(sy as f32);
            ui.set_pick_sheet_w(pw as f32);
            ui.set_pick_sheet_h(ph as f32);
        } else {
            ui.set_pick_sheet_w(0.0);
            ui.set_pick_sheet_h(0.0);
        }
        ui.set_pick_sheet_solid(sheet.is_some());
        ui.set_pick_cells(model(cells));
        ui.set_pick_sel_c(sel.0 as i32);
        ui.set_pick_sel_r(sel.1 as i32);
        if let Some(p) = &self.plan {
            if !ui.get_form().manual && p.cols > 0 {
                let mut f = ui.get_form();
                f.cols = p.cols as f32;
                f.rows = p.rows as f32;
                ui.set_form(f);
            }
        }
        self.layout_label(ui);
    }

    // ------------------------------------------------------------ refresh

    pub fn refresh(&mut self, ui: &AppWindow) {
        relayout_soon(ui);
        self.update_visibility(ui);
        self.sync_job(ui);
        let Some(src) = self.src.clone() else {
            self.plan = None;
            ui.set_spine_warn(ss(""));
            self.update_nav(ui);
            self.update_picker(ui);
            ui.set_preview_message(ss(t("drop_here")));
            ui.set_check_level(ss("ok"));
            ui.set_check_text(ss(t("st_nofile")));
            self.clear_stats(ui);
            return;
        };
        let mut s = self.read_settings(ui);
        let res: Result<Plan, ImposeError> = (|| {
            let mut gang = None;
            if s.mode == "gang" {
                self.ensure_jobs(ui);
                gang = Some(self.gang_build(&s)?);
                let g = self.gang.as_ref().unwrap();
                self.infos = Some(g.infos.clone());
                self.infos_key = None;
                self.findings = Some(g.findings.clone());
                self.gang_active = true;
            } else if self.gang_active {
                self.gang_active = false;
                self.infos = None;
                self.findings = self.main_findings.clone();
            }
            if !self.gang_active {
                self.update_joined(&src, &s)?;
            }
            let src = self.joined.as_ref().map(|j| j.doc.clone()).unwrap_or(src);
            let key = ((s.assume_bleed * 1000.0) as u64, s.split_spreads, s.spine_right());
            if !self.gang_active && (self.infos.is_none() || self.infos_key != Some(key)) {
                self.infos = Some(Arc::new(analyze_for(&src, &s)?));
                self.infos_key = Some(key);
                for e in self.layers.iter_mut() {
                    if let Ok(i) = analyze_for(&e.doc, &s) {
                        e.infos = Arc::new(i);
                    }
                }
            }
            if s.crease == "pdf" {
                self.detect_creases();
                s = self.read_settings(ui);
            }
            build_plan(self.infos.as_ref().unwrap(), &s, gang.as_deref())
        })();
        let spine_warn = self.spine_warning(&s).map(t);
        ui.set_spine_warn(ss(spine_warn.clone().unwrap_or_default()));
        let plan = match res {
            Ok(mut p) => {
                p.warnings.extend(spine_warn);
                p
            }
            Err(e) => {
                self.plan = None;
                ui.set_preview_message(ss(e.0));
                ui.set_info_head(ss(""));
                ui.set_info_tail(ss(""));
                ui.set_warnings(ss(""));
                self.clear_stats(ui);
                self.update_nav(ui);
                self.update_picker(ui);
                // the pages on the left are this PDF's even when it does not fit the sheet
                self.request_pages(ui);
                self.request_sides(ui);
                return;
            }
        };
        ui.set_preview_message(ss(""));
        self.side_idx = self.side_idx.min(plan.sides.len().saturating_sub(1));
        let p = &plan;
        let harky = Self::hark(p.n_sheets);
        let head = match s.mode.as_str() {
            "booklet" => tf("info_booklet", &[("pages", &(p.n_sheets * 4)), ("sheets", &p.n_sheets), ("harky", &harky)]),
            "signatures" => tf("info_signatures", &[("pages", &p.pages), ("desc", &sig_desc(&p.signatures)), ("sheets", &p.n_sheets), ("harky", &harky)]),
            _ => tf(
                "info_grid",
                &[
                    ("n", &p.per_sheet),
                    ("c", &p.cols),
                    ("r", &p.rows),
                    ("rot", &if p.rot != 0 { t("info_rot") } else { String::new() }),
                    ("sheets", &p.n_sheets),
                    ("harky", &harky),
                    ("duplex", &if s.duplex { t("info_duplex") } else { String::new() }),
                ],
            ),
        };
        let tail = tf(
            "info_tail",
            &[("w", &format!("{:.1}", to_mm(p.sheet_w))), ("h", &format!("{:.1}", to_mm(p.sheet_h))), ("u", &format!("{:.0}%", p.utilization() * 100.0))],
        );
        ui.set_info_head(ss(strip_tags(&head)));
        ui.set_info_tail(ss(strip_tags(&tail)));
        ui.set_warnings(ss(p.warnings.iter().map(|w| format!("⚠ {}", strip_tags(w))).collect::<Vec<_>>().join("\n")));
        ui.set_warn_count(p.warnings.len() as i32);
        ui.set_stat_pages(ss(tf("st_pages", &[("n", &self.infos.as_ref().map(|i| i.len()).unwrap_or(0))])));
        ui.set_stat_sheets(ss(tf("st_sheets", &[("n", &p.n_sheets)])));
        ui.set_stat_size(ss(format!("{} × {} mm", num((to_mm(p.sheet_w) * 10.0).round() / 10.0), num((to_mm(p.sheet_h) * 10.0).round() / 10.0))));
        ui.set_stat_usage(ss(tf("st_usage", &[("u", &format!("{:.0} %", p.utilization() * 100.0))])));
        self.plan = Some(Arc::new(plan));
        self.remember(ui);
        self.request_pages(ui);
        self.update_crease_panel(ui);
        self.update_join_panel(ui, &s);
        self.update_tile_info(ui, &s);
        self.update_gang_info(ui);
        self.update_nav(ui);
        self.update_picker(ui);
        self.update_preflight(ui, &s);
        self.update_summaries(ui);
        self.render_current(ui);
        self.request_sides(ui);
        // the hot folder with “current settings” follows them
        if self.hot.is_some() && ui.global::<crate::HotDlg>().get_preset() == 0 {
            self.hot_update(ui);
        }
    }

    fn selected_pages(&self, ui: &AppWindow, logical: bool) -> BTreeSet<usize> {
        let n = self.infos.as_ref().map(|i| i.len()).or_else(|| self.src.as_ref().map(|d| page_ids(d).len())).unwrap_or(0);
        let sel = parse_range(&ui.get_form().range, n).unwrap_or_else(|_| (0..n).collect());
        match (&self.infos, logical) {
            (Some(infos), false) => sel.iter().filter_map(|i| infos.get(*i)).map(|i| i.pdf_page + 1).collect(),
            _ => sel.iter().map(|i| i + 1).collect(),
        }
    }

    /// (export plan, [(level, text, source PDF pages)]) for the current settings.
    pub fn check(&self, ui: &AppWindow, s: &Settings) -> Option<(imprimo_core::export::ExportPlan, Vec<(Level, String, BTreeSet<usize>)>)> {
        let prof = self.profile.as_ref()?;
        let ex = resolve_export(s, prof);
        let src_id = prof.pdfx_intent().map(|o| {
            if !o.identifier.is_empty() { o.identifier.clone() } else { o.icc.as_ref().map(|i| i.condition_id()).unwrap_or_default() }
        });
        let mut items: Vec<(Level, String, BTreeSet<usize>)> = ex.warnings.iter().map(|w| (Level::Warn, w.clone(), BTreeSet::new())).collect();
        let f = self.findings.as_ref()?;
        let out_id = if ex.intent.as_deref() == Some("icc") { ex.intent_id.clone() } else { None };
        items.extend(imprimo_core::preflight::evaluate_pages(
            f,
            ex.family.as_deref(),
            &self.selected_pages(ui, false),
            src_id.as_deref(),
            out_id.as_deref(),
            prof.encrypted,
            s.text_to_curves,
            s.rgb_to_cmyk,
        ));
        // numbers are easy to overlook (they come over from the last job's settings)
        if let Some(line) = self.numbering_line(s, "pf_numbering") {
            items.push((Level::Info, line, BTreeSet::new()));
        }
        items.extend(self.data_checks(s).into_iter().map(|(l, m)| (l, m, BTreeSet::new())));
        if self.joined.is_some() && self.layers.iter().any(|e| e.layer.visible) {
            items.push((Level::Warn, t("join_layers"), BTreeSet::new()));
        }
        if s.color_bar {
            if let Some(p) = &self.plan {
                let bleed = mm(s.bleed.max(0.0));
                if p.sides.iter().any(|sd| imprimo_core::render::color_bar_place(sd, s, p.sheet_w, p.sheet_h, bleed).is_none()) {
                    items.push((Level::Warn, t("color_bar_none"), BTreeSet::new()));
                }
            }
        }
        Some((ex, items))
    }

    /// The numbers on the pieces in words (`key`: a summary or a check line), None when the
    /// sheet is not numbered.
    fn numbering_line(&self, s: &Settings, key: &str) -> Option<String> {
        if !imprimo_core::plan::numbered(s) {
            return None;
        }
        if s.num_source == "table" {
            let name = if s.num_table.is_empty() { "–".into() } else { imprimo_core::data::file_name(&s.num_table) };
            return Some(tf("data_line", &[("name", &name), ("n", &s.piece_count()), ("f", &self.num_fields.len().max(1))]));
        }
        let a = imprimo_core::render::format_number(&s.num_format, s.num_start);
        let b = imprimo_core::render::format_number(&s.num_format, s.num_start + s.num_count - 1);
        Some(tf(key, &[("a", &a), ("b", &b), ("n", &s.num_count), ("f", &self.num_fields.len().max(1))]))
    }

    /// The side of the spine does not match what the PDF says about its reading direction
    /// (most PDFs say nothing, so a spine on the right is worth a look).
    fn spine_warning(&self, s: &Settings) -> Option<&'static str> {
        if !matches!(s.mode.as_str(), "booklet" | "signatures") {
            return None;
        }
        let rtl = self.base.as_ref().is_some_and(|d| reads_right_to_left(d));
        match (s.spine_right(), rtl) {
            (true, false) => Some("warn_spine_right"),
            (false, true) => Some("warn_spine_left"),
            _ => None,
        }
    }

    fn update_preflight(&self, ui: &AppWindow, s: &Settings) {
        let mut st = ui.get_st();
        let Some((ex, mut items)) = self.check(ui, s) else {
            st.preflight_title = ss("");
            st.preflight_sub = ss("");
            ui.set_preflight(model(vec![]));
            st.has_rgb = false;
            ui.set_st(st);
            ui.set_issues(model(vec![]));
            return;
        };
        st.has_rgb = self.has_rgb();
        st.cmyk_icc = ss(if s.rgb_to_cmyk { self.cmyk(s).map(|c| c.desc.clone()).unwrap_or_default() } else { String::new() });
        st.preflight_title = ss(match &ex.label {
            Some(l) => tf("preflight_title", &[("std", l)]),
            None => t("preflight_title_none"),
        });
        st.preflight_sub = ss(if ex.label.is_some() || !ex.icc_desc.is_empty() {
            format!(
                "→ {}{}",
                ex.label.clone().unwrap_or_else(|| t("std_none")),
                if ex.icc_desc.is_empty() { String::new() } else { format!(" · {}", ex.icc_desc) }
            )
        } else {
            String::new()
        });
        ui.set_st(st);
        if !self.printed_layers().is_empty() && s.export_combined && matches!(ex.family.as_deref(), Some("x1a") | Some("x3")) {
            items.push((Level::Warn, tf("pf_layers_std", &[("std", &ex.label.clone().unwrap_or_default())]), BTreeSet::new()));
        }
        let errors = items.iter().filter(|(l, ..)| *l == Level::Error).count();
        let warns = items.iter().filter(|(l, ..)| *l == Level::Warn).count();
        // the status bar popup: only what needs attention, worst first, with the first page
        let mut issues: Vec<&(Level, String, BTreeSet<usize>)> = items.iter().filter(|(l, ..)| matches!(l, Level::Error | Level::Warn)).collect();
        issues.sort_by_key(|(l, ..)| if *l == Level::Error { 0 } else { 1 });
        let first_logical = |pp: &BTreeSet<usize>| -> i32 {
            let Some(first) = pp.iter().next() else { return -1 };
            match &self.infos {
                Some(infos) => infos.iter().position(|i| i.pdf_page + 1 == *first).map(|i| i as i32).unwrap_or(-1),
                None => *first as i32 - 1,
            }
        };
        ui.set_issues(model(
            issues
                .iter()
                .map(|(l, t, pp)| IssueItem { level: ss(l.as_str()), text: ss(strip_tags(t)), page: first_logical(pp) })
                .collect(),
        ));
        if errors > 0 {
            ui.set_check_level(ss("error"));
            ui.set_check_text(ss(tf("st_err", &[("n", &errors)])));
        } else if warns > 0 {
            ui.set_check_level(ss("warn"));
            ui.set_check_text(ss(tf("st_warn", &[("n", &warns)])));
        } else {
            ui.set_check_level(ss("ok"));
            ui.set_check_text(ss(t("st_ok")));
        }
        // the RGB warning gets a button (one, under the last of its lines)
        let rgb_lines = [t("pf_rgb_device"), t("pf_rgb_icc")];
        let fix = items.iter().rposition(|(l, x, _)| matches!(l, Level::Error | Level::Warn) && rgb_lines.iter().any(|r| x.starts_with(r)));
        ui.set_preflight(model(
            items.into_iter().enumerate().map(|(i, (l, t, _))| CheckItem { level: ss(l.as_str()), text: ss(strip_tags(&t)), fix: fix == Some(i) }).collect(),
        ));
        self.rebuild_layer_rows(ui);
    }

    // ------------------------------------------------------------ preview

    /// The print PDF has RGB colors (images, vectors).
    fn has_rgb(&self) -> bool {
        self.findings.as_ref().is_some_and(|f| !f.rgb_device.is_empty() || !f.rgb_icc.is_empty())
    }

    /// RGB → CMYK for the current file and output profile (kept until one of them changes).
    fn cmyk(&self, s: &Settings) -> Option<Arc<Cmyk>> {
        let doc = if self.gang_active { self.gang.as_ref().map(|g| g.doc.clone()) } else { self.imposed_doc() }?;
        let key = format!("{:p}|{}|{}", Arc::as_ptr(&doc), s.pdf_standard, s.icc_profile);
        let mut cache = self.cmyk_cache.borrow_mut();
        if cache.as_ref().is_none_or(|(k, _)| *k != key) {
            let c = Cmyk::for_export(s, &doc, &self.profile.clone().unwrap_or_default());
            *cache = Some((key, Arc::new(c)));
        }
        cache.as_ref().map(|(_, c)| c.clone())
    }

    fn frame(&self, ui: &AppWindow) -> Option<Frame> {
        let plan = self.plan.clone()?;
        let s = self.read_settings(ui);
        let fill = (s.bleed_fill.clone(), mm(s.bleed.max(0.0)));
        let main_path = if self.gang_active { self.gang.as_ref()?.path.clone() } else { self.imposed_path()? };
        let infos = self.infos.clone()?;
        let infos_len = infos.len();
        let cmyk = if s.rgb_to_cmyk && self.has_rgb() { self.cmyk(&s) } else { None };
        let mut sources = vec![];
        // the crease PDF is drawn as green guides, not as a layer
        let visible: Vec<&LayerEntry> = if self.gang_active || self.joined.is_some() {
            vec![]
        } else {
            self.layers.iter().filter(|e| e.layer.visible && e.layer.kind != "crease").collect()
        };
        let lsrc = |e: &LayerEntry| PreviewSource {
            path: PathBuf::from(&e.layer.path),
            doc: Some(e.doc.clone()),
            infos: e.infos.clone(),
            map: if e.layer.pages == "first" { PageMap::First } else { PageMap::Upto },
            opacity: 0.6,
            fill: fill.clone(),
            cmyk: None,
        };
        for e in visible.iter().filter(|e| e.layer.position == "below") {
            sources.push(lsrc(e));
        }
        let main_doc = if self.gang_active { self.gang.as_ref().map(|g| g.doc.clone()) } else { self.imposed_doc() };
        sources.push(PreviewSource { path: main_path, doc: main_doc, infos, map: PageMap::Same, opacity: 1.0, fill: fill.clone(), cmyk: cmyk.clone().filter(|_| ui.get_cmyk_after()) });
        for e in visible.iter().filter(|e| e.layer.position != "below") {
            sources.push(lsrc(e));
        }
        let tags = (ui.get_numbers() || ui.get_show_issues()).then(|| {
            let blank = t("pn_blank");
            let labels = (0..infos_len)
                .map(|p| if self.gang_active { self.gang_job_of(p).map(gang_letter).unwrap_or((p + 1).to_string()) } else { (p + 1).to_string() })
                .collect();
            let jobs = (0..infos_len).map(|p| if self.gang_active { self.gang_job_of(p) } else { None }).collect();
            let halves = self
                .infos
                .as_ref()
                .map(|v| {
                    v.iter()
                        .map(|i| {
                            if i.half.is_empty() {
                                String::new()
                            } else {
                                let side = if i.half == "left" { t("pn_left") } else { t("pn_right") };
                                tf("pn_half", &[("page", &(i.pdf_page + 1)), ("half", &side)])
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let issues = if ui.get_show_issues() { self.page_issues(ui, infos_len) } else { vec![] };
            Tags { blank, labels, jobs, halves, issues, show_labels: ui.get_numbers(), dpr: ui.window().scale_factor() as f64 }
        });
        let problems = if ui.get_show_issues() { self.problem_rects(&plan, &s) } else { vec![] };
        let seps = ui.get_sep_mode().then(|| crate::seps::SepView {
            hidden: self.sep_hidden.clone(),
            single: self.sep_single.clone(),
            tac: if ui.get_sep_tac_on() { ui.get_sep_tac() } else { 0.0 },
        });
        Some(Frame { plan, settings: s, sources, guides: ui.get_guides(), no_crease_guides: ui.get_tool() == 5, filename: self.path.as_deref().map(basename).unwrap_or_default(), tags, seps, problems, cmyk })
    }

    fn show_sep_rows(&self, ui: &AppWindow) {
        let rows: Vec<crate::SepRow> = self
            .sep_names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let c = self.sep_rgb.get(i).cloned().unwrap_or([0.5; 3]);
                crate::SepRow {
                    name: ss(n.as_str()),
                    color: slint::Color::from_rgb_f32(c[0], c[1], c[2]),
                    cov: ss(self.sep_cov.get(i).map(|v| format!("{:.0} %", v)).unwrap_or_default()),
                    shown: !self.sep_hidden.contains(n),
                    single: self.sep_single.as_deref() == Some(n.as_str()),
                }
            })
            .collect();
        ui.set_sep_any_single(self.sep_single.is_some());
        ui.set_sep_any_hidden(!self.sep_hidden.is_empty());
        ui.set_sep_rows(model(rows));
        self.ink_parts(ui);
    }

    pub fn sep_toggle(&mut self, ui: &AppWindow, i: usize) {
        let Some(n) = self.sep_names.get(i).cloned() else { return };
        if let Some(k) = self.sep_hidden.iter().position(|h| *h == n) {
            self.sep_hidden.remove(k);
        } else {
            self.sep_hidden.push(n);
        }
        self.show_sep_rows(ui);
        self.render_current(ui);
    }

    pub fn sep_single(&mut self, ui: &AppWindow, i: i32) {
        let n = self.sep_names.get(i.max(0) as usize).cloned();
        if i < 0 {
            // All plates: back to the composite with every plate shown
            self.sep_single = None;
            self.sep_hidden.clear();
        } else {
            self.sep_single = if self.sep_single == n { None } else { n };
        }
        self.show_sep_rows(ui);
        self.render_current(ui);
    }

    /// The values of all plates under the cursor (separations mode).
    /// Pieces of the selected pages on the sheet side on screen (outlined in the view).
    fn update_piece_marks(&self, ui: &AppWindow, s2w: &Matrix, dpr: f64) {
        let mut out = vec![];
        if let (Some(p), Some(infos)) = (&self.plan, &self.infos) {
            if let Some(sd) = p.sides.get(self.side_idx) {
                for it in &sd.items {
                    let sel = it.page.and_then(|i| infos.get(i)).is_some_and(|inf| self.page_sel.contains(&inf.pdf_page));
                    if sel {
                        out.push(view_box(&it.trim, s2w, dpr));
                    }
                }
            }
        }
        ui.set_piece_marks(model(out));
    }

    /// The piece under (x, y) in view coordinates: its index on the sheet side.
    fn piece_at(&mut self, ui: &AppWindow, x: f64, y: f64) -> Option<usize> {
        let dpr = ui.window().scale_factor() as f64;
        let m = self.s2w(ui, dpr);
        let det = m[0] * m[3] - m[1] * m[2];
        if det.abs() < 1e-12 {
            return None;
        }
        let (dx, dy) = (x * dpr - m[4], y * dpr - m[5]);
        let (sx, sy) = ((m[3] * dx - m[2] * dy) / det, (-m[1] * dx + m[0] * dy) / det);
        let sd = self.plan.as_ref()?.sides.get(self.side_idx)?;
        sd.items.iter().position(|it| sx >= it.trim[0] && sx <= it.trim[2] && sy >= it.trim[1] && sy <= it.trim[3])
    }

    /// Mouse over the sheet: separations read the ink, otherwise the piece under the
    /// cursor is outlined with its page, size and position on the sheet.
    pub fn view_hover(&mut self, ui: &AppWindow, x: f64, y: f64) {
        // the pointer tool: resize arrows over the selected number's handles, move over a number
        if ui.get_tool() == 1 && !ui.get_space_hand() && x >= 0.0 {
            self.hover(ui, x, y);
        } else {
            set_num_cursor(ui, 0);
        }
        if ui.get_tool() == 5 {
            self.crease_hover(ui, x, y);
        }
        if self.sep_plates.is_none() || !ui.get_sep_mode() {
            let hit = if x < 0.0 { None } else { self.piece_at(ui, x, y) };
            let dpr = ui.window().scale_factor() as f64;
            let s2w = self.s2w(ui, dpr);
            let info = hit.and_then(|i| {
                let p = self.plan.as_ref()?;
                let sd = p.sides.get(self.side_idx)?;
                let it = sd.items.get(i)?;
                let page = match it.page {
                    Some(pg) => tf("piece_page", &[("p", &(pg + 1))]),
                    None => t("piece_blank"),
                };
                let size = format!("{} × {} mm", fmt_mm(to_mm(it.w)), fmt_mm(to_mm(it.h)));
                let label = tf("piece_label", &[("page", &page), ("size", &size), ("i", &(i + 1)), ("n", &sd.items.len())]);
                Some((view_box(&it.trim, &s2w, dpr), label))
            });
            match info {
                Some((b, label)) => {
                    ui.set_piece_hover(b);
                    ui.set_piece_label(ss(label));
                    ui.set_piece_label_x(x as f32);
                    ui.set_piece_label_y(y as f32);
                }
                None => ui.set_piece_label(ss("")),
            }
            return;
        }
        let Some(p) = &self.sep_plates else { return };
        let dpr = ui.window().scale_factor() as f64;
        if x < 0.0 {
            ui.set_sep_readout(ss(""));
            return;
        }
        let Some(v) = p.at((x * dpr) as u32, (y * dpr) as u32) else {
            ui.set_sep_readout(ss(""));
            return;
        };
        let parts: Vec<String> = self.sep_names.iter().zip(v.iter()).map(|(n, val)| format!("{} {:.0}", ink::short_ink(n), val)).collect();
        let total: f32 = v.iter().take(4).sum();
        ui.set_sep_readout(ss(format!("{}  ·  Σ {:.0} %", parts.join(" · "), total)));
        ui.set_sep_readout_x(x as f32);
        ui.set_sep_readout_y(y as f32);
    }

    /// Problem images on every sheet side (sheet coordinates), as far as the warnings concern
    /// them: RGB without a profile always, RGB with a profile unless PDF/X-3/X-4 allows it,
    /// low resolution always.
    fn problem_rects(&self, plan: &Plan, s: &Settings) -> Vec<(usize, u8, [f64; 4])> {
        use imprimo_core::geom::compose;
        use imprimo_core::preflight::MarkKind;
        let mut out = vec![];
        if self.gang_active || self.joined.is_some() {
            return out;
        }
        let (Some(f), Some(infos), Some(prof)) = (&self.findings, &self.infos, &self.profile) else { return out };
        if f.marks.is_empty() {
            return out;
        }
        let fam = resolve_export(s, prof).family;
        let icc_ok = matches!(fam.as_deref(), Some("x3") | Some("x4"));
        let tr = |m: &Matrix, x: f64, y: f64| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        let bbox = |m: &Matrix, r: [f64; 4]| {
            let pts = [tr(m, r[0], r[1]), tr(m, r[2], r[1]), tr(m, r[0], r[3]), tr(m, r[2], r[3])];
            let f = |g: fn(f64, f64) -> f64, init: f64, sel: fn(&(f64, f64)) -> f64| pts.iter().map(sel).fold(init, g);
            [f(f64::min, f64::INFINITY, |p| p.0), f(f64::min, f64::INFINITY, |p| p.1), f(f64::max, f64::NEG_INFINITY, |p| p.0), f(f64::max, f64::NEG_INFINITY, |p| p.1)]
        };
        for (k, sd) in plan.sides.iter().enumerate() {
            for it in &sd.items {
                let Some(p) = it.page else { continue };
                let Some(info) = infos.get(p) else { continue };
                let card = bbox(&it.matrix, [0.0, 0.0, info.vis_w, info.vis_h]);
                let m = compose(&info.r, &it.matrix);
                for mk in f.marks.iter().filter(|mk| mk.page == info.pdf_page + 1) {
                    // converted on export: no longer a problem
                    if s.rgb_to_cmyk && mk.kind != MarkKind::LowPpi && !f.rgb_jpx.contains(&mk.page) {
                        continue;
                    }
                    let kind = match mk.kind {
                        MarkKind::RgbDevice => 0,
                        MarkKind::RgbIcc if !icc_ok => 0,
                        MarkKind::RgbIcc => continue,
                        MarkKind::LowPpi => 1,
                    };
                    let r = bbox(&m, mk.rect);
                    // only what shows of the finished piece
                    let c = [r[0].max(card[0]), r[1].max(card[1]), r[2].min(card[2]), r[3].min(card[3])];
                    if c[2] - c[0] > 0.5 && c[3] - c[1] > 0.5 {
                        out.push((k, kind, c));
                    }
                }
            }
        }
        out
    }

    /// Per logical page: 0 = fine, 1 = a warning, 2 = an error (the "!" on the page tag).
    fn page_issues(&self, ui: &AppWindow, n: usize) -> Vec<u8> {
        let mut out = vec![0u8; n];
        let Some((_, items)) = self.check(ui, &self.read_settings(ui)) else { return out };
        for (i, o) in out.iter_mut().enumerate() {
            let pdf = self.infos.as_ref().and_then(|v| v.get(i)).map(|x| x.pdf_page + 1).unwrap_or(i + 1);
            for (l, _, pp) in &items {
                if pp.contains(&pdf) {
                    *o = (*o).max(match l { Level::Error => 2, Level::Warn => 1, _ => 0 });
                }
            }
        }
        out
    }

    pub fn render_current(&mut self, ui: &AppWindow) {
        let Some(frame) = self.frame(ui) else { return };
        if self.preview.is_none() {
            return;
        }
        if std::mem::take(&mut self.num_sel_first) {
            if let Some(i) = self.plan.as_ref().and_then(|p| p.sides.get(self.side_idx)?.items.iter().position(|it| it.no.is_some())) {
                self.num_sel = Some((i, 0));
                ui.set_num_sel_field(0);
            }
        }
        // the selected number's frame follows zooming and moving the sheet
        self.show_num_sel(ui);
        self.show_join_pick(ui);
        self.ink_follow(ui);
        self.show_creases(ui);
        self.show_skipped(ui);
        self.token += 1;
        if self.overview {
            let n = frame.plan.sides.len();
            self.layout_thumbs(ui, n);
            let size = self.thumb_px(ui);
            self.overview_left = n;
            self.waiting = true;
            let (weak, tok) = (self.ui.clone(), self.token);
            self.busy_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(250), move || {
                if let Some(ui) = weak.upgrade() {
                    let r = with_app(|a| (a.token, a.waiting));
                    if std::env::var_os("IMPRIMO_TIMING").is_some() {
                        eprintln!("busy check: token {tok} app {r:?}");
                    }
                    if r.is_some_and(|(t, w)| t == tok && w) {
                        ui.set_busy(true);
                    }
                }
            });
            if let Some(p) = &self.preview {
                p.send(Request::Overview { frame, size, token: self.token, first: self.side_idx });
            }
        } else {
            let dpr = ui.window().scale_factor() as f64;
            let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
            if vw < 2.0 || vh < 2.0 {
                return;
            }
            let s2w = self.s2w(ui, dpr);
            self.update_rulers(ui, &s2w, dpr);
            self.update_piece_marks(ui, &s2w, dpr);
            ui.set_piece_label(ss("")); // the view moved: the hover box is out of place
            self.show_measure(ui, &s2w, dpr);
            let c = ui.global::<crate::Theme>().get_workspace();
            let bg = [c.red(), c.green(), c.blue()];
            // the spinner only when rendering takes longer (no flicker while zooming)
            let (weak, tok) = (self.ui.clone(), self.token);
            self.busy_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(250), move || {
                if let Some(ui) = weak.upgrade() {
                    let r = with_app(|a| (a.token, a.waiting));
                    if std::env::var_os("IMPRIMO_TIMING").is_some() {
                        eprintln!("busy check: token {tok} app {r:?}");
                    }
                    if r.is_some_and(|(t, w)| t == tok && w) {
                        ui.set_busy(true);
                    }
                }
            });
            self.waiting = true;
            self.sent.push((self.token, s2w, self.side_idx));
            if self.sent.len() > 64 {
                self.sent.remove(0);
            }
            self.place_image(ui, &s2w, dpr);
            let Some(preview) = &self.preview else {
                crate::crash::diag("ui: no preview worker – sheet not requested");
                return;
            };
            crate::crash::diag(format!("ui: request sheet {}", self.token));
            preview.send(Request::Sheet {
                frame,
                side: self.side_idx,
                w: (vw * dpr).round() as u32,
                h: (vh * dpr).round() as u32,
                s2w,
                bg,
                token: self.token,
            });
        }
        self.zoom_label(ui);
    }

    fn on_reply(&mut self, ui: &AppWindow, reply: Reply) {
        match reply {
            Reply::Sheet { img, token } => {
                crate::crash::diag(format!("ui: sheet {token} (current {}) {}x{} scale {}", self.token, img.width(), img.height(), ui.window().scale_factor()));
                if token == self.token {
                    self.waiting = false;
                    self.busy_timer.stop();
                    ui.set_busy(false);
                }
                ui.set_preview(to_image(img));
                if token == self.token && self.view.num_drag.is_none() {
                    ui.set_num_ghosts(model(vec![]));
                }
                self.shown = self.sent.iter().find(|s| s.0 == token).map(|s| (s.1, s.2));
                let dpr = ui.window().scale_factor() as f64;
                if !self.overview && self.plan.is_some() {
                    let cur = self.s2w(ui, dpr);
                    self.place_image(ui, &cur, dpr);
                }
            }
            Reply::Thumb { index, img, token } => {
                if token != self.token || !self.overview {
                    return;
                }
                if let Some(th) = self.thumbs.get_mut(index) {
                    th.img = to_image(img);
                    self.thumbs_model.set_row_data(index, th.clone());
                }
                self.overview_left = self.overview_left.saturating_sub(1);
                if self.overview_left == 0 {
                    self.waiting = false;
                    self.busy_timer.stop();
                    ui.set_busy(false);
                }
            }
            Reply::Page { index, img, token } => {
                if token != self.page_token {
                    return;
                }
                if let Some(th) = self.pages.get_mut(index) {
                    th.img = to_image(img);
                    self.pages_model.set_row_data(index, th.clone());
                }
            }
            Reply::Seps { plates, coverage, names, rgb, max, at, token } => {
                if token != self.token || !ui.get_sep_mode() {
                    return;
                }
                self.sep_plates = Some(plates);
                self.sep_names = names;
                self.sep_rgb = rgb;
                self.sep_cov = coverage;
                self.sep_max_v = max as f64;
                // the page under the highest ink
                let page = self.plan.as_ref().and_then(|p| {
                    p.sides.get(self.side_idx)?.items.iter().find(|it| at.0 >= it.trim[0] && at.0 <= it.trim[2] && at.1 >= it.trim[1] && at.1 <= it.trim[3]).and_then(|it| it.page)
                });
                let pg = page.map(|p| tf("sep_max_page", &[("p", &(p + 1))])).unwrap_or_default();
                ui.set_sep_max(ss(if max > 0.0 { tf("sep_max", &[("v", &(max.round() as i64)), ("page", &pg)]) } else { String::new() }));
                self.show_sep_rows(ui);
            }
            Reply::Ink { value, token } => self.ink_value(ui, value, token),
            Reply::SideThumb { index, img, token } => {
                if token != self.side_token {
                    return;
                }
                if let Some(th) = self.sides.get_mut(index) {
                    th.img = to_image(img);
                    self.sides_model.set_row_data(index, th.clone());
                }
            }
            Reply::Error(e) => {
                crate::crash::diag(format!("ui: error {e}"));
                self.waiting = false;
                ui.set_busy(false);
                ui.set_preview_message(ss(tf("preview_fail", &[("err", &e)])));
            }
        }
    }

    fn clear_stats(&self, ui: &AppWindow) {
        for f in [AppWindow::set_stat_pages, AppWindow::set_stat_sheets, AppWindow::set_stat_size, AppWindow::set_stat_usage] {
            f(ui, ss(""));
        }
        ui.set_warn_count(0);
    }

    /// Left panel: one thumbnail per source page (two columns), rendered by the worker.
    fn request_pages(&mut self, ui: &AppWindow) {
        let Some(infos) = self.infos.clone() else {
            // no pages known (the PDF could not be analyzed): no thumbnails of another PDF
            if self.pages_for.take().is_some() || !self.pages.is_empty() {
                self.pages.clear();
                self.pages_model.set_vec(vec![]);
            }
            return;
        };
        if self.pages_for.as_ref().is_some_and(|p| Arc::ptr_eq(p, &infos)) {
            return;
        }
        self.pages_for = Some(infos.clone());
        // two columns between the panel's 12 px margins, edges in line with the buttons
        // above (panel 220 px: 12 + 92 + 12 + 92 + 12)
        let (pad, gap, top) = (12.0f64, 12.0f64, 12.0f64);
        let col_w = (220.0 - 2.0 * pad - gap) / 2.0;
        let (mut y, mut row_h) = (top, 0.0f64);
        let mut out = vec![];
        for (i, info) in infos.iter().enumerate() {
            let k = (col_w / info.vis_w).min(col_w * 1.3 / info.vis_h);
            let (w, h) = (info.vis_w * k, info.vis_h * k);
            let c = i % 2;
            if c == 0 && i > 0 {
                y += row_h + 18.0 + gap;
                row_h = 0.0;
            }
            row_h = row_h.max(h);
            let x = pad + c as f64 * (col_w + gap) + (col_w - w) / 2.0;
            let label = if info.half.is_empty() {
                (i + 1).to_string()
            } else {
                format!("{} {}", info.pdf_page + 1, if info.half == "left" { "L" } else { "R" })
            };
            out.push(Thumb { x: x as f32, y: y as f32, w: w as f32, h: h as f32, img: Default::default(), label: ss(label), current: false, selected: false });
        }
        ui.set_pages_height((y + row_h + 18.0 + gap) as f32);
        self.pages = out;
        self.pages_model.set_vec(self.pages.clone());
        ui.set_pages(ModelRc::from(self.pages_model.clone()));
        let main_path = if self.gang_active { self.gang.as_ref().map(|g| g.path.clone()) } else { self.imposed_path() };
        let main_doc = if self.gang_active { self.gang.as_ref().map(|g| g.doc.clone()) } else { self.imposed_doc() };
        let (Some(path), Some(p)) = (main_path, &self.preview) else { return };
        self.page_token += 1;
        let dpr = ui.window().scale_factor() as f64;
        let source = PreviewSource { path, doc: main_doc, infos, map: PageMap::Same, opacity: 1.0, fill: ("off".into(), 0.0), cmyk: None };
        crate::crash::diag(format!("ui: request {} page thumbnails", source.infos.len()));
        p.send(Request::Pages { source, size: (col_w * 1.3 * dpr) as u32, token: self.page_token });
    }

    // ------------------------------------------------------------ hot folder

    /// The hot folder's settings and their name (a preset, or what the panel shows now).
    fn hot_settings(&self, ui: &AppWindow) -> (Settings, String) {
        let idx = ui.global::<crate::HotDlg>().get_preset();
        match self.job_at(idx) {
            Some(p) => (p.to_settings(), if p.builtin.is_empty() { p.name.clone() } else { t(&p.builtin) }),
            // places left empty belong to the open job, not to the PDFs in the folder
            None => (Settings { skip: String::new(), ..self.read_settings(ui) }, t("job_custom")),
        }
    }

    /// Stops watching and forgets the folder (Clear in the panel, or the folder is gone).
    pub fn hot_forget(&mut self, ui: &AppWindow, gone: bool) {
        let g = ui.global::<crate::HotDlg>();
        let dir = g.get_dir().to_string();
        self.hot = None;
        g.set_on(false);
        g.set_dir(ss(""));
        self.store.set("hotfolder/on", false);
        self.store.set("hotfolder/dir", "");
        if gone {
            let msg = tf("hot_gone", &[("dir", &dir)]);
            let mut log: Vec<SharedString> = g.get_log().iter().collect();
            log.insert(0, ss(format!("✗ {msg}")));
            g.set_log(model(log));
            self.status(ui, &msg, 12);
        }
    }

    /// Starts or stops watching the chosen folder.
    pub fn hot_set(&mut self, ui: &AppWindow, on: bool) {
        let g = ui.global::<crate::HotDlg>();
        self.hot = None;
        g.set_on(false);
        self.store.set("hotfolder/on", on);
        if !on {
            return;
        }
        let dir = g.get_dir().to_string();
        if dir.is_empty() {
            crate::dialogs::info(&t("hot_no_dir"));
            self.store.set("hotfolder/on", false);
            return;
        }
        if !Path::new(&dir).is_dir() {
            self.hot_forget(ui, true);
            return;
        }
        let weak = ui.as_weak();
        let started = crate::hotfolder::HotFolder::start(PathBuf::from(&dir), self.hot_settings(ui), move |ev| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                let g = ui.global::<crate::HotDlg>();
                if matches!(ev, crate::hotfolder::Event::Gone) {
                    with_app(|a| a.hot_forget(&ui, true));
                    return;
                }
                let line = match ev {
                    crate::hotfolder::Event::Gone => String::new(),
                    crate::hotfolder::Event::Done(f, out) => {
                        g.set_count(g.get_count() + 1);
                        format!("✓ {f} → {out}")
                    }
                    crate::hotfolder::Event::Failed(f, why) => format!("✗ {f}: {}", why.split_whitespace().collect::<Vec<_>>().join(" ")),
                };
                let mut log: Vec<SharedString> = g.get_log().iter().collect();
                log.insert(0, ss(line));
                log.truncate(50);
                g.set_log(model(log));
            });
        });
        match started {
            Ok(h) => {
                self.hot = Some(h);
                g.set_on(true);
            }
            Err(e) => {
                crate::dialogs::warn(&tf("hot_failed_start", &[("err", &e)]));
                self.store.set("hotfolder/on", false);
            }
        }
    }

    // ------------------------------------------------------------ best sheet

    /// Every common sheet format with the current settings (orientation and layout
    /// automatic), compared by usage. Opens the panel.
    pub fn best_sheet(&mut self, ui: &AppWindow) {
        use imprimo_core::settings::SHEET_PRESETS;
        let Some(infos) = self.infos.clone() else { return };
        if self.gang_active {
            return;
        }
        let cur = self.read_settings(ui);
        let cur_idx = ui.get_form().sheet;
        let mut rows: Vec<crate::SheetRow> = vec![];
        for (i, (name, w, h)) in SHEET_PRESETS.iter().enumerate() {
            let mut s = cur.clone();
            s.sheet_w = *w;
            s.sheet_h = *h;
            s.fit_sheet = false;
            s.orientation = "auto".into();
            s.skip.clear();
            s.cols = 0;
            s.rows = 0;
            let (per, sheets, usage) = match build_plan(&infos, &s, None) {
                Ok(p) if p.per_sheet > 0 => (p.per_sheet.to_string(), p.n_sheets.to_string(), p.utilization() as f32),
                _ => ("–".into(), "–".into(), -1.0),
            };
            rows.push(crate::SheetRow { index: i as i32, name: ss(*name), per: ss(per), sheets: ss(sheets), r#use: usage, best: false, current: i as i32 == cur_idx });
        }
        let best = rows.iter().enumerate().filter(|(_, r)| r.r#use >= 0.0).max_by(|a, b| a.1.r#use.total_cmp(&b.1.r#use)).map(|(i, _)| i);
        if let Some(b) = best {
            rows[b].best = true;
        }
        rows.sort_by(|a, b| b.r#use.total_cmp(&a.r#use));
        let g = ui.global::<crate::SheetDlg>();
        g.set_rows(model(rows));
        g.set_open(true);
    }

    // ------------------------------------------------------------ batch

    fn batch_rows(&self, ui: &AppWindow) {
        let g = ui.global::<crate::BatchDlg>();
        g.set_rows(model(self.batch.iter().map(|p| crate::BatchRow { name: ss(basename(&p.to_string_lossy())), state: ss(""), note: ss("") }).collect()));
        g.set_summary(ss(""));
    }

    pub fn batch_add(&mut self, ui: &AppWindow, paths: Vec<String>) {
        for p in paths.into_iter().filter(|p| is_pdf(p)) {
            let p = PathBuf::from(p);
            if !self.batch.contains(&p) {
                self.batch.push(p);
            }
        }
        self.batch_rows(ui);
    }

    pub fn batch_remove(&mut self, ui: &AppWindow, i: usize) {
        if i < self.batch.len() {
            self.batch.remove(i);
        }
        self.batch_rows(ui);
    }

    pub fn batch_clear(&mut self, ui: &AppWindow) {
        self.batch.clear();
        self.batch_rows(ui);
    }

    pub fn batch_start(&mut self, ui: &AppWindow) {
        if self.batch.is_empty() {
            return;
        }
        let g = ui.global::<crate::BatchDlg>();
        let s = self.job_at(g.get_preset()).map(|p| p.to_settings()).unwrap_or_else(|| self.read_settings(ui));
        let out = g.get_out_dir().to_string();
        let out = (!out.is_empty()).then(|| PathBuf::from(out));
        // files imposed in an earlier run leave the list
        let rows: Vec<crate::BatchRow> = g.get_rows().iter().collect();
        if rows.len() == self.batch.len() {
            self.batch = self.batch.iter().zip(rows.iter()).filter(|(_, r)| r.state != "ok").map(|(p, _)| p.clone()).collect();
        }
        if self.batch.is_empty() {
            self.batch_rows(ui);
            return;
        }
        self.batch_rows(ui);
        g.set_running(true);
        g.set_done(0);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.batch_cancel = Some(cancel.clone());
        let (w1, w2) = (ui.as_weak(), ui.as_weak());
        crate::hotfolder::batch(
            self.batch.clone(),
            out,
            s,
            cancel,
            move |(i, _name, r)| {
                let w = w1.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = w.upgrade() else { return };
                    let g = ui.global::<crate::BatchDlg>();
                    let rows = g.get_rows();
                    if let Some(mut row) = rows.row_data(i) {
                        match r {
                            Ok(out) => {
                                row.state = ss("ok");
                                row.note = ss(format!("→ {out}"));
                            }
                            Err(e) => {
                                row.state = ss("err");
                                row.note = ss(e);
                            }
                        }
                        rows.set_row_data(i, row);
                    }
                    g.set_done(g.get_done() + 1);
                });
            },
            move || {
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = w2.upgrade() else { return };
                    let g = ui.global::<crate::BatchDlg>();
                    let rows: Vec<crate::BatchRow> = g.get_rows().iter().collect();
                    let ok = rows.iter().filter(|r| r.state == "ok").count();
                    let err = rows.iter().filter(|r| r.state == "err").count();
                    g.set_running(false);
                    g.set_summary(ss(tf("batch_finished", &[("ok", &ok), ("err", &err)])));
                    with_app(|a| a.batch_cancel = None);
                });
            },
        );
    }

    pub fn batch_stop(&mut self) {
        if let Some(c) = &self.batch_cancel {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The preset (or the current settings) changed: the watcher uses the new ones.
    pub fn hot_update(&mut self, ui: &AppWindow) {
        if let Some(h) = &self.hot {
            h.set_settings(self.hot_settings(ui));
        }
    }

    /// Left panel, Sheets tab: one thumbnail per sheet side (one column), rendered by the worker.
    pub fn request_sides(&mut self, ui: &AppWindow) {
        if ui.get_side_tab() != 1 {
            return;
        }
        let Some(plan) = self.plan.clone() else {
            self.sides.clear();
            self.sides_model.set_vec(vec![]);
            self.sides_for = None;
            return;
        };
        if self.sides_for.as_ref().is_some_and(|p| Arc::ptr_eq(p, &plan)) {
            return;
        }
        self.sides_for = Some(plan.clone());
        let (box_w, gap) = (190.0f64, 14.0f64);
        let k = (box_w / plan.sheet_w).min(box_w * 1.2 / plan.sheet_h);
        let (w, h) = (plan.sheet_w * k, plan.sheet_h * k);
        let labels = self.side_labels();
        let old = std::mem::take(&mut self.sides);
        for i in 0..plan.sides.len() {
            self.sides.push(Thumb {
                x: ((220.0 - w) / 2.0) as f32,
                y: (gap + i as f64 * (h + 18.0 + gap)) as f32,
                w: w as f32,
                h: h as f32,
                img: old.get(i).map(|t| t.img.clone()).unwrap_or_default(),
                label: ss(labels.get(i).cloned().unwrap_or_default()),
                current: i == self.side_idx,
                selected: false,
            });
        }
        ui.set_sides_height((gap + plan.sides.len() as f64 * (h + 18.0 + gap)) as f32);
        self.sides_model.set_vec(self.sides.clone());
        ui.set_sides(ModelRc::from(self.sides_model.clone()));
        let Some(mut frame) = self.frame(ui) else { return };
        frame.tags = None; // too small for page tags; the label names the pages
        self.side_token += 1;
        if std::env::var_os("IMPRIMO_TIMING").is_some() {
            eprintln!("side thumbs: {} sides, preview {}", plan.sides.len(), self.preview.is_some());
        }
        let size = (w.max(h) * ui.window().scale_factor() as f64) as u32;
        if let Some(p) = &self.preview {
            p.send(Request::SideThumbs { frame, size, token: self.side_token });
        }
    }

    pub fn side_clicked(&mut self, ui: &AppWindow, i: usize) {
        let n = self.plan.as_ref().map(|p| p.sides.len()).unwrap_or(0);
        if i < n {
            self.side_idx = i;
            self.update_nav(ui);
            self.render_current(ui);
        }
    }

    /// The booklet's innermost sheet, back side: the center spread, where creep shows the most.
    pub fn show_inner_sheet(&mut self, ui: &AppWindow) {
        let n = self.plan.as_ref().map(|p| p.sides.len()).unwrap_or(0);
        if n > 0 && self.overview {
            self.open_side(ui, n - 1);
        } else if n > 0 {
            self.side_clicked(ui, n - 1);
        }
    }

    // ------------------------------------------------------------ project

    pub fn set_dirty(&mut self, ui: &AppWindow, dirty: bool) {
        let dirty = dirty && self.src.is_some();
        if dirty != self.dirty {
            crate::crash::diag(format!("job {}", if dirty { "changed" } else { "saved / fresh" }));
        }
        self.dirty = dirty;
        let name = self.project.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        let mut title = format!("{APP_NAME} {VERSION}");
        if let Some(n) = name {
            title = format!("{title} — {n}");
        }
        if self.dirty && self.project.is_some() {
            title.push_str(" •");
        }
        ui.set_app_title(ss(title));
        self.sync_tabs(ui);
    }

    fn file_ref(p: &str, dir: &Path) -> serde_json::Value {
        let abs = std::fs::canonicalize(p).map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_string());
        let rel = pathdiff(Path::new(&abs), dir).unwrap_or_default();
        serde_json::json!({ "path": abs, "rel": rel })
    }

    /// The job as JSON: PDFs (absolute and relative to the project), page edits, layers,
    /// gang jobs, settings and the sheet.
    fn project_json(&self, ui: &AppWindow, dir: &Path, rename: &dyn Fn(&str) -> String) -> Option<serde_json::Value> {
        let src = self.path.clone()?;
        let s = self.read_settings(ui);
        let fr = |p: &str| Self::file_ref(&rename(p), dir);
        let jobs: Vec<serde_json::Value> = self.jobs.iter().map(|j| serde_json::json!({ "file": fr(&j.path), "qty": j.qty, "main": j.main })).collect();
        let layers: Vec<serde_json::Value> = self
            .layers
            .iter()
            .map(|e| {
                let mut l = e.layer.clone();
                l.path = String::new();
                serde_json::json!({ "file": fr(&e.layer.path), "layer": l })
            })
            .collect();
        Some(serde_json::json!({
            "format": "imprimo-project",
            "version": 1,
            "app": format!("{APP_NAME} {VERSION}"),
            "source": fr(&src),
            "appended": self.extra_paths.iter().map(|p| fr(p)).collect::<Vec<_>>(),
            "edits": self.edits,
            "images": self.images_json(&fr),
            "settings": serde_json::to_value(&s).unwrap_or_default(),
            "sheet_key": self.sheet_key(ui),
            "layers": layers,
            "jobs": jobs,
            "run": { "qty": ui.get_run_qty() },
        }))
    }

    /// Save (as): asks for a file when there is none yet. False when cancelled or failed.
    pub fn save_project(&mut self, ui: &AppWindow, ask: bool) -> bool {
        if self.src.is_none() {
            crate::dialogs::info(&t("proj_no_file"));
            return false;
        }
        let path = match (&self.project, ask) {
            (Some(p), false) => p.clone(),
            _ => {
                let stem = self.path.as_deref().map(|p| Path::new(p).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()).unwrap_or_default();
                let Some(p) = crate::dialogs::file(|d| d
                    .set_title(t("proj_save_as").trim_end_matches('…'))
                    .set_directory(&self.last_dir)
                    .set_file_name(format!("{stem}.imprimo"))
                    .add_filter(t("proj_filter"), &["imprimo"])
                    .save_file())
                else {
                    return false;
                };
                if p.extension().is_none() { p.with_extension("imprimo") } else { p }
            }
        };
        self.write_project(ui, &path)
    }

    pub fn write_project(&mut self, ui: &AppWindow, path: &Path) -> bool {
        let path = path.to_path_buf();
        let dir = path.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        let Some(v) = self.project_json(ui, &dir, &|p| p.to_string()) else { return false };
        match std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default()) {
            Ok(_) => {
                self.project = Some(path.clone());
                self.add_recent(&path.to_string_lossy());
                self.fill_recent(ui);
                self.set_dirty(ui, false);
                self.status(ui, &tf("proj_saved", &[("name", &basename(&path.to_string_lossy()))]), 6);
                true
            }
            Err(e) => {
                crate::dialogs::error(&tf("save_fail", &[("err", &e.to_string())]));
                false
            }
        }
    }

    /// A folder with the project and copies of all its PDFs.
    pub fn package_project(&mut self, ui: &AppWindow) {
        let Some(src) = self.path.clone() else {
            crate::dialogs::info(&t("proj_no_file"));
            return;
        };
        let Some(parent) = crate::dialogs::file(|d| d.set_title(t("proj_pack_choose")).set_directory(&self.last_dir).pick_folder()) else { return };
        let stem = self
            .project
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| Path::new(&src).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
        let dir = crate::hotfolder::free_name(&parent, &stem, "");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            crate::dialogs::error(&tf("save_fail", &[("err", &e.to_string())]));
            return;
        }
        let mut all: Vec<String> = vec![src.clone()];
        all.extend(self.extra_paths.iter().cloned());
        all.extend(self.layers.iter().map(|e| e.layer.path.clone()));
        all.extend(self.jobs.iter().map(|j| j.path.clone()));
        all.extend(self.images.iter().flat_map(|im| im.job.items.iter().map(|p| p.path.clone())));
        let mut copies: HashMap<String, String> = HashMap::new();
        for p in all {
            if copies.contains_key(&p) {
                continue;
            }
            let name = Path::new(&p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (st, ext) = name.rsplit_once('.').map(|(a, b)| (a.to_string(), format!(".{b}"))).unwrap_or((name.clone(), String::new()));
            let target = crate::hotfolder::free_name(&dir, &st, &ext);
            if let Err(e) = std::fs::copy(&p, &target) {
                crate::dialogs::error(&tf("save_fail", &[("err", &format!("{name}: {e}"))]));
                return;
            }
            copies.insert(p, target.to_string_lossy().into_owned());
        }
        let rename = |p: &str| copies.get(p).cloned().unwrap_or_else(|| p.to_string());
        let Some(v) = self.project_json(ui, &dir, &rename) else { return };
        let path = dir.join(format!("{stem}.imprimo"));
        if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default()) {
            crate::dialogs::error(&tf("save_fail", &[("err", &e.to_string())]));
            return;
        }
        crate::dialogs::info(&tf("proj_packed", &[("path", &dir.to_string_lossy())]));
        crate::open_path(&dir.to_string_lossy());
    }

    /// Opens a project; PDFs that moved are looked for next to the project and in the
    /// folders where the others were found, the main one can be found by hand.
    pub fn open_project(&mut self, ui: &AppWindow, path: &str) {
        let v: serde_json::Value = match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).map_err(|e| e.to_string())) {
            Ok(v) if v.get("format").and_then(|f| f.as_str()) == Some("imprimo-project") => v,
            Ok(_) => {
                crate::dialogs::warn(&tf("proj_bad", &[("err", &"format")]));
                return;
            }
            Err(e) => {
                crate::dialogs::warn(&tf("proj_bad", &[("err", &e)]));
                return;
            }
        };
        let dir = Path::new(path).parent().map(|d| d.to_path_buf()).unwrap_or_default();
        let again = path.to_string();
        self.src_retry = Some(Box::new(move |a, ui| {
            a.open_in_tab(ui, |a| a.open_project(ui, &again));
        }));
        self.load_project(ui, &v, &dir, Some(PathBuf::from(path)));
    }

    /// A project's job (from a file, or a tab's snapshot) replaces the open one.
    fn load_project(&mut self, ui: &AppWindow, v: &serde_json::Value, dir: &Path, project: Option<PathBuf>) {
        let retry = self.src_retry.take();
        let dir = dir.to_path_buf();
        let cached: std::collections::HashSet<String> = self.doc_cache.keys().cloned().collect();
        let mut search: Vec<PathBuf> = vec![dir.clone()];
        let resolve = |f: &serde_json::Value, search: &[PathBuf]| -> Option<String> {
            let abs = f.get("path").and_then(|x| x.as_str()).unwrap_or("");
            if !abs.is_empty() && (cached.contains(abs) || Path::new(abs).is_file()) {
                return Some(abs.to_string());
            }
            let rel = f.get("rel").and_then(|x| x.as_str()).unwrap_or("");
            if !rel.is_empty() && dir.join(rel).is_file() {
                return Some(dir.join(rel).to_string_lossy().into_owned());
            }
            let name = Path::new(abs).file_name()?;
            search.iter().map(|d| d.join(name)).find(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned())
        };
        let name_of = |f: &serde_json::Value| Path::new(f.get("path").and_then(|x| x.as_str()).unwrap_or("?")).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let srcref = v.get("source").cloned().unwrap_or_default();
        let src = match resolve(&srcref, &search) {
            Some(p) => p,
            None => match self.found_src.take() {
                Some(p) => p,
                None => {
                    // asked on the card; with the PDF found the caller tries again
                    if let Some(retry) = retry {
                        let uw = ui.as_weak();
                        let dir = dir.to_string_lossy().into_owned();
                        crate::dialogs::confirm(&tf("proj_missing", &[("name", &name_of(&srcref))]), &t("proj_find"), &t("proj_skip"), move |yes| {
                            if !yes {
                                return;
                            }
                            let (Some(p), Some(ui)) = (crate::dialogs::open_source(&t("proj_find"), &dir), uw.upgrade()) else { return };
                            with_app(|a| {
                                a.found_src = Some(p);
                                retry(a, &ui);
                                a.found_src = None;
                            });
                        });
                    }
                    return;
                }
            },
        };
        if let Some(d) = Path::new(&src).parent() {
            search.push(d.to_path_buf());
        }
        let mut skipped: Vec<String> = vec![];
        if let Some(im) = v.get("images").filter(|i| !i.is_null()) {
            self.next_images = self.images_from_json(im, &src, &|f| resolve(f, &search), &mut skipped);
        }
        self.loading = true;
        self.open_file(ui, &src);
        self.loading = false;
        if self.src.is_none() {
            return;
        }
        // settings first (they decide how the edits and layers are analyzed)
        if let Ok(s) = serde_json::from_value::<Settings>(v.get("settings").cloned().unwrap_or_default()) {
            let key = v.get("sheet_key").and_then(|k| k.as_str()).unwrap_or("").to_string();
            self.apply_settings(ui, &s, if key.is_empty() { None } else { Some(&key) });
        }
        // appended PDFs and page edits
        let mut ok_extra = true;
        for f in v.get("appended").and_then(|a| a.as_array()).cloned().unwrap_or_default() {
            match resolve(&f, &search).and_then(|p| self.pdf(&p).ok().map(|d| (p, d))) {
                Some((p, d)) => {
                    self.extra_docs.push(d);
                    self.extra_paths.push(p);
                }
                None => {
                    ok_extra = false;
                    skipped.push(name_of(&f));
                }
            }
        }
        if let Some(list) = v.get("edits").filter(|e| !e.is_null()).and_then(|e| serde_json::from_value::<Vec<imprimo_core::pages::PageSrc>>(e.clone()).ok()) {
            let n = self.extra_docs.len();
            let list: Vec<_> = list
                .into_iter()
                .filter(|p| match p {
                    imprimo_core::pages::PageSrc::Page { doc, .. } | imprimo_core::pages::PageSrc::Blank { doc, .. } => doc <= &n,
                })
                .collect();
            if ok_extra || !list.is_empty() {
                self.edits = Some(list);
                self.apply_edits(ui);
            }
        }
        // layers
        for l in v.get("layers").and_then(|a| a.as_array()).cloned().unwrap_or_default() {
            let f = l.get("file").cloned().unwrap_or_default();
            let Some(p) = resolve(&f, &search) else {
                skipped.push(name_of(&f));
                continue;
            };
            let saved: Option<Layer> = serde_json::from_value(l.get("layer").cloned().unwrap_or_default()).ok();
            match self.load_layer(ui, &p, saved.as_ref().map(|x| x.kind.as_str()).unwrap_or("")) {
                Ok(mut e) => {
                    if let Some(mut s) = saved {
                        s.path = p.clone();
                        e.layer = s;
                    }
                    self.layers.push(e);
                }
                Err(_) => skipped.push(name_of(&f)),
            }
        }
        self.rebuild_layer_rows(ui);
        // gang jobs
        let jobs = v.get("jobs").and_then(|a| a.as_array()).cloned().unwrap_or_default();
        if !jobs.is_empty() {
            self.ensure_jobs(ui);
            for j in jobs {
                let qty = j.get("qty").and_then(|q| q.as_u64()).unwrap_or(100) as usize;
                if j.get("main").and_then(|m| m.as_bool()) == Some(true) {
                    if let Some(m) = self.jobs.first_mut() {
                        m.qty = qty;
                    }
                    continue;
                }
                let f = j.get("file").cloned().unwrap_or_default();
                match resolve(&f, &search).and_then(|p| self.pdf(&p).ok().map(|d| (p, d))) {
                    Some((p, d)) => self.jobs.push(Job { path: p, doc: d, qty, main: false }),
                    None => skipped.push(name_of(&f)),
                }
            }
            self.rebuild_job_rows(ui);
        }
        if let Some(q) = v.get("run").and_then(|r| r.get("qty")).and_then(|q| q.as_f64()) {
            ui.set_run_qty(q as f32);
        }
        self.refresh(ui);
        if let (Some(p), false) = (&project, self.quiet_open) {
            let p = p.to_string_lossy().into_owned();
            self.add_recent(&p);
            self.fill_recent(ui);
        }
        self.project = project;
        self.set_dirty(ui, false);
        if !skipped.is_empty() {
            crate::dialogs::warn(&tf("proj_skipped", &[("names", &skipped.join("\n"))]));
        }
    }

    // ------------------------------------------------------------ page edits

    /// The file pdfium shows for the open PDF: the edited one while there are edits.
    fn view_path(&self) -> Option<PathBuf> {
        if self.edits.is_some() {
            return self.edit_path.clone();
        }
        if let Some(im) = &self.images {
            return Some(im.file.clone());
        }
        self.path.as_ref().map(PathBuf::from)
    }

    /// The PDF that is imposed: the joined folders, or the (edited) PDF.
    fn imposed_doc(&self) -> Option<Arc<Document>> {
        match &self.joined {
            Some(j) => Some(j.doc.clone()),
            None => self.src.clone(),
        }
    }

    fn imposed_path(&self) -> Option<PathBuf> {
        match &self.joined {
            Some(j) => Some(j.path.clone()),
            None => self.view_path(),
        }
    }

    /// Joins the pages into folders when the settings ask for it (again only when the PDF or
    /// the joining changed); the pages' analysis and the preview follow.
    fn update_joined(&mut self, src: &Arc<Document>, s: &Settings) -> Result<(), ImposeError> {
        if !imprimo_core::join::active(s) {
            if self.joined.take().is_some() {
                self.join_changed();
            }
            return Ok(());
        }
        let key = format!("{:p}|{}|{}|{}|{}", Arc::as_ptr(src), s.join, s.join_dir, s.join_order.trim(), s.assume_bleed);
        if self.joined.as_ref().is_some_and(|j| j.key == key) {
            return Ok(());
        }
        let mut doc = match imprimo_core::join::join(src, s) {
            Ok(d) => d,
            Err(e) => {
                if self.joined.take().is_some() {
                    self.join_changed();
                }
                return Err(e);
            }
        };
        // a new file every time: the preview keeps open documents by their path
        thread_local! { static GEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
        let generation = GEN.with(|g| {
            g.set(g.get() + 1);
            g.get()
        });
        let path = std::env::temp_dir().join(format!("imprimo-join-{}-{generation}.pdf", std::process::id()));
        doc.save(&path).map_err(|e| ImposeError(e.to_string()))?;
        if let Some(old) = self.joined.take() {
            let _ = std::fs::remove_file(&old.path);
        }
        self.joined = Some(Joined { key, doc: Arc::new(doc), path });
        self.join_changed();
        Ok(())
    }

    fn join_changed(&mut self) {
        self.infos = None;
        self.infos_key = None;
        self.join_pick = None;
        if let Some(p) = &self.preview {
            p.send(Request::Clear);
        }
    }

    fn mark_selected(&mut self) {
        let Some(infos) = &self.infos else { return };
        for (i, th) in self.pages.iter_mut().enumerate() {
            let sel = infos.get(i).is_some_and(|inf| self.page_sel.contains(&inf.pdf_page));
            if th.selected != sel {
                th.selected = sel;
                self.pages_model.set_row_data(i, th.clone());
            }
        }
    }

    /// Click on a page in the left panel: select it (Shift: a range, Cmd/Ctrl: add or
    /// remove) and show its sheet.
    pub fn page_select(&mut self, ui: &AppWindow, i: usize, range: bool, toggle: bool) {
        if self.joined.is_some() {
            // the joined pages are the sides of the product (front, back, …): a click only
            // shows the side, nothing is selected (page edits are off while joined)
            self.page_clicked(ui, i);
            return;
        }
        let Some(infos) = &self.infos else { return };
        let Some(pdf) = infos.get(i).map(|x| x.pdf_page) else { return };
        if range {
            let from = self.page_sel.iter().next().cloned().unwrap_or(pdf);
            let (a, b) = (from.min(pdf), from.max(pdf));
            self.page_sel = (a..=b).collect();
        } else if toggle {
            if !self.page_sel.remove(&pdf) {
                self.page_sel.insert(pdf);
            }
        } else {
            self.page_sel = [pdf].into();
        }
        ui.set_page_sel_count(self.page_sel.len() as i32);
        self.mark_selected();
        self.page_clicked(ui, i);
        let dpr = ui.window().scale_factor() as f64;
        let s2w = self.s2w(ui, dpr);
        self.update_piece_marks(ui, &s2w, dpr);
    }

    /// Debug: measure from the top-left corner of piece 1 to the bottom-right one of piece 4.
    pub fn debug_measure(&mut self, ui: &AppWindow) {
        let dpr = ui.window().scale_factor() as f64;
        let s2w = self.s2w(ui, dpr);
        let Some(sd) = self.plan.as_ref().and_then(|p| p.sides.get(self.side_idx)).cloned() else { return };
        let (Some(a), Some(b)) = (sd.items.first(), sd.items.get(3.min(sd.items.len() - 1))) else { return };
        let (ba, bb) = (view_box(&a.trim, &s2w, dpr), view_box(&b.trim, &s2w, dpr));
        self.measure(ui, 0, ba.x as f64 + 3.0, ba.y as f64 + 3.0, false);
        self.measure(ui, 2, (bb.x + bb.w) as f64 - 3.0, (bb.y + bb.h) as f64 + 40.0, true);
    }

    /// Debug: select page 2 and hover the fifth piece (screenshots without input).
    pub fn debug_piece(&mut self, ui: &AppWindow) {
        self.page_select(ui, 1, false, false);
        let dpr = ui.window().scale_factor() as f64;
        let s2w = self.s2w(ui, dpr);
        let b = self.plan.as_ref().and_then(|p| p.sides.get(self.side_idx).and_then(|sd| sd.items.get(4.min(sd.items.len().saturating_sub(1)))).map(|it| view_box(&it.trim, &s2w, dpr)));
        if let Some(b) = b {
            self.view_hover(ui, (b.x + b.w / 2.0) as f64, (b.y + b.h / 2.0) as f64);
        }
    }

    /// Shift + drag on the sheet: measure (0 press, 1 move, 2 release, 3 clear). The ends
    /// snap to piece corners and edges and to the sheet edges within a few pixels.
    pub fn measure(&mut self, ui: &AppWindow, kind: i32, x: f64, y: f64, lock: bool) {
        let dpr = ui.window().scale_factor() as f64;
        let m = self.s2w(ui, dpr);
        if kind == 3 {
            self.view.measure = None;
            self.show_measure(ui, &m, dpr);
            return;
        }
        let det = m[0] * m[3] - m[1] * m[2];
        if det.abs() < 1e-12 {
            return;
        }
        let (dx, dy) = (x * dpr - m[4], y * dpr - m[5]);
        let (mut sx, mut sy) = ((m[3] * dx - m[2] * dy) / det, (-m[1] * dx + m[0] * dy) / det);
        // Shift: the line keeps 0°, 45° or 90° from its start
        let start = self.view.measure.map(|(a, _)| a).filter(|_| kind != 0);
        let mut axis = 0; // 0 free, 1 horizontal, 2 vertical, 3 diagonal
        if let (true, Some(a)) = (lock, start) {
            let (dx, dy) = (sx - a[0], sy - a[1]);
            let ang = dy.atan2(dx).to_degrees().rem_euclid(180.0);
            if ang < 22.5 || ang >= 157.5 {
                sy = a[1];
                axis = 1;
            } else if (67.5..112.5).contains(&ang) {
                sx = a[0];
                axis = 2;
            } else {
                let d = dx.abs().max(dy.abs());
                sx = a[0] + d * dx.signum();
                sy = a[1] + d * dy.signum();
                axis = 3;
            }
        }
        // snapping: corners first, then single edges (along the locked direction only)
        let tol = 8.0 * dpr / m[0].abs().max(1e-9); // 8 px in sheet points
        if let Some(p) = &self.plan {
            let mut xs = vec![0.0, p.sheet_w];
            let mut ys = vec![0.0, p.sheet_h];
            if let Some(sd) = p.sides.get(self.side_idx) {
                for it in &sd.items {
                    xs.extend([it.trim[0], it.trim[2]]);
                    ys.extend([it.trim[1], it.trim[3]]);
                }
            }
            let near = |v: f64, list: &[f64]| list.iter().copied().filter(|c| (c - v).abs() <= tol).min_by(|a, b| (a - v).abs().total_cmp(&(b - v).abs()));
            if axis == 0 || axis == 1 {
                if let Some(nx) = near(sx, &xs) {
                    sx = nx;
                }
            }
            if axis == 0 || axis == 2 {
                if let Some(ny) = near(sy, &ys) {
                    sy = ny;
                }
            }
        }
        match kind {
            0 => self.view.measure = Some(([sx, sy], [sx, sy])),
            _ => {
                if let Some((a, _)) = self.view.measure {
                    // a click without a drag measures nothing
                    self.view.measure = if kind == 2 && (a[0] - sx).abs() < 1e-6 && (a[1] - sy).abs() < 1e-6 { None } else { Some((a, [sx, sy])) };
                }
            }
        }
        self.show_measure(ui, &m, dpr);
    }

    /// Zoom tool: a click zooms in at the point (Alt: out), a drag zooms to the area.
    pub fn zoom_tool(&mut self, ui: &AppWindow, kind: i32, x: f64, y: f64, alt: bool) {
        match kind {
            0 => self.view.zoom_from = Some((x, y)),
            1 => {
                if let Some((x0, y0)) = self.view.zoom_from {
                    ui.set_zoom_rect(crate::Box4 { x: x0.min(x) as f32, y: y0.min(y) as f32, w: (x - x0).abs() as f32, h: (y - y0).abs() as f32 });
                    ui.set_zoom_rect_on((x - x0).abs() > 4.0 || (y - y0).abs() > 4.0);
                }
            }
            _ => {
                ui.set_zoom_rect_on(false);
                let Some((x0, y0)) = self.view.zoom_from.take() else { return };
                let (w, h) = ((x - x0).abs(), (y - y0).abs());
                if w > 4.0 && h > 4.0 && !alt {
                    // the area fills the view: zoom by the smaller ratio around its middle
                    let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
                    let f = (vw / w).min(vh / h);
                    let (cx, cy) = ((x0 + x) / 2.0, (y0 + y) / 2.0);
                    // first move the area's middle to the view's middle, then zoom there
                    let _ = self.s2w(ui, ui.window().scale_factor() as f64); // cx, cy of a fitted view
                    let s = self.scale(ui);
                    self.view.fit = false;
                    self.view.cx += (cx - vw / 2.0) / s;
                    self.view.cy -= (cy - vh / 2.0) / s;
                    self.zoom_by(ui, f, Some((vw / 2.0, vh / 2.0)));
                } else {
                    self.zoom_by(ui, if alt { 0.5 } else { 2.0 }, Some((x0, y0)));
                }
            }
        }
    }

    fn show_measure(&self, ui: &AppWindow, m: &Matrix, dpr: f64) {
        let Some((a, b)) = self.view.measure else {
            ui.set_measure_on(false);
            return;
        };
        let v = |p: [f64; 2]| ((m[0] * p[0] + m[2] * p[1] + m[4]) / dpr, (m[1] * p[0] + m[3] * p[1] + m[5]) / dpr);
        let (p1, p2) = (v(a), v(b));
        ui.set_measure_x1(p1.0 as f32);
        ui.set_measure_y1(p1.1 as f32);
        ui.set_measure_x2(p2.0 as f32);
        ui.set_measure_y2(p2.1 as f32);
        let (w, h) = (to_mm((b[0] - a[0]).abs()), to_mm((b[1] - a[1]).abs()));
        let r = |v: f64| num((v * 10.0).round() / 10.0);
        ui.set_measure_label(ss(tf("measure_label", &[("d", &r(w.hypot(h))), ("x", &r(w)), ("y", &r(h))])));
        ui.set_measure_on(true);
    }

    /// Pointer click on a piece: select its page in the left panel (the sheet stays);
    /// a click beside the pieces clears the selection.
    fn select_piece(&mut self, ui: &AppWindow, x: f64, y: f64) {
        let page = self.piece_at(ui, x, y).and_then(|i| self.plan.as_ref()?.sides.get(self.side_idx)?.items.get(i)?.page);
        let pdf = page.and_then(|i| self.infos.as_ref()?.get(i).map(|inf| inf.pdf_page));
        self.page_sel = pdf.into_iter().collect();
        ui.set_page_sel_count(self.page_sel.len() as i32);
        self.mark_selected();
        if let Some(i) = page {
            ui.set_reveal_page(i as i32);
            ui.set_reveal_page_token(ui.get_reveal_page_token() + 1);
        }
        let dpr = ui.window().scale_factor() as f64;
        let s2w = self.s2w(ui, dpr);
        self.update_piece_marks(ui, &s2w, dpr);
    }

    /// Insert blank, duplicate, turn, move, delete the selected pages.
    pub fn page_edit(&mut self, ui: &AppWindow, op: &str) {
        if self.joined.is_some() {
            self.status(ui, &t("join_pages_locked"), 6);
            return;
        }
        use imprimo_core::pages::{identity, PageSrc};
        let Some(base) = self.base.clone() else { return };
        let mut list = self.edits.clone().unwrap_or_else(|| identity(&base));
        let n = list.len();
        let mut sel: Vec<usize> = self.page_sel.iter().cloned().filter(|i| *i < n).collect();
        if sel.is_empty() && op != "blank" {
            return;
        }
        let like = |p: &PageSrc| match p {
            PageSrc::Page { doc, page, .. } => PageSrc::Blank { doc: *doc, like: *page },
            b => b.clone(),
        };
        match op {
            "blank" => {
                let at = sel.first().cloned().unwrap_or(n);
                let model = list.get(at.min(n.saturating_sub(1))).map(like).unwrap_or(PageSrc::Blank { doc: 0, like: 0 });
                list.insert(at, model);
                sel = vec![at];
            }
            "dup" => {
                for (k, i) in sel.clone().into_iter().enumerate() {
                    let at = i + k + 1;
                    let item = list[i + k].clone();
                    list.insert(at, item);
                }
                sel = sel.iter().enumerate().map(|(k, i)| i + k + 1).collect();
            }
            "rot" => {
                for i in &sel {
                    list[*i] = list[*i].rotated(90);
                }
            }
            "left" => {
                if sel[0] == 0 {
                    return;
                }
                for i in sel.iter_mut() {
                    list.swap(*i - 1, *i);
                    *i -= 1;
                }
            }
            "right" => {
                if *sel.last().unwrap() + 1 >= n {
                    return;
                }
                for i in sel.iter_mut().rev() {
                    list.swap(*i, *i + 1);
                    *i += 1;
                }
            }
            "del" => {
                if sel.len() >= n {
                    return; // at least one page stays
                }
                for i in sel.iter().rev() {
                    list.remove(*i);
                }
                sel = vec![sel[0].min(list.len() - 1)];
            }
            _ => return,
        }
        self.page_sel = sel.into_iter().collect();
        self.edits = Some(list);
        self.apply_edits(ui);
        self.set_dirty(ui, true);
    }

    /// The page thumbnail under (x, y) in the left panel (with its label below), -1 for none.
    pub fn page_at(&self, x: f32, y: f32) -> i32 {
        self.pages
            .iter()
            .position(|t| x >= t.x - 3.0 && x <= t.x + t.w + 3.0 && y >= t.y - 3.0 && y <= t.y + t.h + 18.0)
            .map_or(-1, |i| i as i32)
    }

    /// Where a dragged page would land for the pointer at (x, y): before thumbnail `k`
    /// (0..=n, n = at the end) – the left half of a thumbnail is before it, the right half
    /// after it; between thumbnails the nearest one counts.
    pub fn page_slot(&self, x: f32, y: f32) -> i32 {
        let mut best: Option<(usize, f32)> = None;
        for (i, th) in self.pages.iter().enumerate() {
            let inside = x >= th.x - 3.0 && x <= th.x + th.w + 3.0 && y >= th.y - 3.0 && y <= th.y + th.h + 18.0;
            let d = if inside { 0.0 } else { (th.x + th.w / 2.0 - x).hypot(th.y + th.h / 2.0 - y) };
            if best.is_none_or(|b| d < b.1) {
                best = Some((i, d));
            }
        }
        match best {
            Some((i, _)) => {
                let th = &self.pages[i];
                (if x < th.x + th.w / 2.0 { i } else { i + 1 }) as i32
            }
            None => -1,
        }
    }

    /// A drop at (x, y) in the left panel: the page (or the selection) goes to the slot shown
    /// by the line while dragging.
    pub fn page_drop(&mut self, ui: &AppWindow, from: usize, x: f64, y: f64) {
        if self.joined.is_some() {
            self.status(ui, &t("join_pages_locked"), 6);
            return;
        }
        let slot = self.page_slot(x as f32, y as f32);
        if slot >= 0 {
            self.page_move_to_slot(ui, from, slot as usize);
        }
    }

    /// Moves page `from` (or the selection it belongs to) before thumbnail `slot`.
    fn page_move_to_slot(&mut self, ui: &AppWindow, from: usize, slot: usize) {
        use imprimo_core::pages::identity;
        let Some(base) = self.base.clone() else { return };
        let Some(infos) = &self.infos else { return };
        let Some(f) = infos.get(from).map(|x| x.pdf_page) else { return };
        let mut list = self.edits.clone().unwrap_or_else(|| identity(&base));
        let s = infos.get(slot).map_or(list.len(), |x| x.pdf_page);
        let mut moving: Vec<usize> = if self.page_sel.contains(&f) { self.page_sel.iter().cloned().collect() } else { vec![f] };
        moving.sort_unstable();
        // dropped onto itself (a contiguous block right before or after its own place)
        let contiguous = moving.windows(2).all(|w| w[1] == w[0] + 1);
        if contiguous && s >= moving[0] && s <= moving[moving.len() - 1] + 1 {
            return;
        }
        let items: Vec<_> = moving.iter().map(|i| list[*i].clone()).collect();
        let before = moving.iter().filter(|i| **i < s).count();
        for i in moving.iter().rev() {
            list.remove(*i);
        }
        let at = (s - before).min(list.len());
        for (k, it) in items.into_iter().enumerate() {
            list.insert(at + k, it);
        }
        self.page_sel = (at..at + moving.len()).collect();
        self.edits = Some(list);
        self.apply_edits(ui);
    }

    pub fn append_pdfs(&mut self, ui: &AppWindow, paths: Vec<String>) {
        use imprimo_core::pages::{identity, PageSrc};
        let Some(base) = self.base.clone() else { return };
        let mut list = self.edits.clone().unwrap_or_else(|| identity(&base));
        for p in paths {
            match open_pdf(&p) {
                Ok(d) => {
                    let d = Arc::new(d);
                    self.extra_docs.push(d.clone());
                    self.extra_paths.push(p.clone());
                    let k = self.extra_docs.len();
                    list.extend((0..page_ids(&d).len()).map(|i| PageSrc::Page { doc: k, page: i, rot: 0 }));
                }
                Err(e) => crate::dialogs::warn(&e.0),
            }
        }
        self.edits = Some(list);
        self.apply_edits(ui);
    }

    pub fn reset_edits(&mut self, ui: &AppWindow) {
        self.edits = None;
        self.extra_docs.clear();
        self.extra_paths.clear();
        self.page_sel.clear();
        self.src = self.base.clone();
        self.after_source_change(ui);
    }

    /// Builds the edited PDF (written to a temporary file for the preview) and uses it.
    fn apply_edits(&mut self, ui: &AppWindow) {
        let (Some(base), Some(list)) = (self.base.clone(), self.edits.clone()) else { return };
        let mut docs: Vec<&Document> = vec![&base];
        docs.extend(self.extra_docs.iter().map(|d| d.as_ref()));
        let mut out = match imprimo_core::pages::assemble(&docs, &list) {
            Ok(d) => d,
            Err(e) => {
                crate::dialogs::warn(&e);
                return;
            }
        };
        let path = std::env::temp_dir().join(format!("imprimo-edit-{}.pdf", std::process::id()));
        if let Err(e) = out.save(&path) {
            crate::dialogs::warn(&e.to_string());
            return;
        }
        self.edit_path = Some(path);
        self.src = Some(Arc::new(out));
        self.after_source_change(ui);
    }

    fn after_source_change(&mut self, ui: &AppWindow) {
        let Some(doc) = self.src.clone() else { return };
        if let Some(p) = &self.preview {
            p.send(Request::Clear);
        }
        self.infos = None;
        self.infos_key = None;
        self.crease_key = None;
        self.pages_for = None;
        self.sides_for = None;
        self.reset_jobs();
        let f = scan(&doc, None);
        self.findings = Some(f.clone());
        self.main_findings = Some(f);
        let n = page_ids(&doc).len();
        self.page_sel.retain(|i| *i < n);
        ui.set_pages_edited(self.edits.is_some());
        ui.set_page_sel_count(self.page_sel.len() as i32);
        self.describe_source(ui);
        self.refresh(ui);
        self.request_pages(ui);
        self.mark_selected();
    }

    /// The first sheet side with page `i`.
    pub fn page_clicked(&mut self, ui: &AppWindow, i: usize) {
        let Some(p) = &self.plan else { return };
        if let Some(k) = p.sides.iter().position(|sd| sd.items.iter().any(|it| it.page == Some(i))) {
            self.side_idx = k;
            self.update_nav(ui);
            self.render_current(ui);
        }
    }

    /// Rulers in mm: from the left edge of the sheet and from its top edge.
    fn update_rulers(&self, ui: &AppWindow, s2w: &Matrix, dpr: f64) {
        let Some(p) = &self.plan else { return };
        let px_mm = s2w[0] / dpr * imprimo_core::geom::MM; // logical px per mm
        let major = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0].into_iter().find(|m| m * px_mm >= 48.0).unwrap_or(1000.0);
        let minor = if (major / 5.0).fract() == 0.0 || major < 5.0 { major / 5.0 } else { major / 2.0 };
        let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
        let ox = s2w[4] / dpr; // sheet x = 0 on screen
        let oy = (s2w[5] + s2w[3] * p.sheet_h) / dpr; // sheet top on screen
        let ticks = |origin: f64, len: f64| -> Vec<Tick> {
            let mut out = vec![];
            let first = ((-origin) / px_mm / minor).floor() as i64;
            let last = ((len - origin) / px_mm / minor).ceil() as i64;
            for k in first..=last {
                let v = k as f64 * minor;
                let pos = origin + v * px_mm;
                if pos < -1.0 || pos > len + 1.0 {
                    continue;
                }
                let is_major = (v / major).round() * major == v || ((v / major) - (v / major).round()).abs() < 1e-6;
                out.push(Tick { pos: pos as f32, major: is_major, label: ss(if is_major { format!("{}", v as i64) } else { String::new() }) });
                if out.len() > 600 {
                    break;
                }
            }
            out
        };
        ui.set_ruler_x(model(ticks(ox, vw)));
        ui.set_ruler_y(model(ticks(oy, vh)));
    }

    /// After a change: remember the settings for undo (not while undoing).
    fn remember(&mut self, ui: &AppWindow) {
        let cur = (self.read_settings(ui), self.sheet_key(ui));
        if self.restoring {
            self.restoring = false;
        } else if self.history.get(self.hist_idx).is_none_or(|h| *h != cur) {
            if !self.history.is_empty() {
                self.history.truncate(self.hist_idx + 1);
            }
            self.history.push(cur);
            if self.history.len() > 200 {
                self.history.remove(0);
            }
            self.hist_idx = self.history.len() - 1;
        }
        ui.set_can_undo(self.hist_idx > 0);
        ui.set_can_redo(self.hist_idx + 1 < self.history.len());
    }

    pub fn undo_redo(&mut self, ui: &AppWindow, d: i64) {
        let i = self.hist_idx as i64 + d;
        if i < 0 || i as usize >= self.history.len() {
            return;
        }
        self.hist_idx = i as usize;
        let (s, key) = self.history[self.hist_idx].clone();
        self.restoring = true;
        self.apply_settings(ui, &s, Some(&key));
        self.crease_key = None;
        self.refresh(ui);
    }

    /// Shows the last rendered image where it belongs at the current zoom and position, so
    /// zooming and panning follow the fingers at once; the sharp image replaces it later.
    fn place_image(&self, ui: &AppWindow, cur: &Matrix, dpr: f64) {
        let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
        match self.shown {
            Some((m, side)) if side == self.side_idx && m[0] > 0.0 => {
                let k = cur[0] / m[0];
                ui.set_img_x(((cur[4] - k * m[4]) / dpr) as f32);
                ui.set_img_y(((cur[5] - k * m[5]) / dpr) as f32);
                ui.set_img_w((vw * k).max(1.0) as f32);
                ui.set_img_h((vh * k).max(1.0) as f32);
            }
            // another sheet is on screen than the one being rendered: show nothing of it
            Some(_) => {
                ui.set_img_x(0.0);
                ui.set_img_y(0.0);
                ui.set_img_w(0.01);
                ui.set_img_h(0.01);
            }
            _ => {
                ui.set_img_x(0.0);
                ui.set_img_y(0.0);
                ui.set_img_w(vw as f32);
                ui.set_img_h(vh as f32);
            }
        }
    }

    // sheet view: zoom is relative to "fit"; (cx, cy) = the sheet point in the middle
    fn fit_scale(&self, ui: &AppWindow) -> f64 {
        let Some(p) = &self.plan else { return 1.0 };
        let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
        let (pad, (dx, dy)) = (24.0, dock_room(ui));
        ((vw - 2.0 * pad - dx) / p.sheet_w).min((vh - 2.0 * pad - dy) / p.sheet_h).max(0.01)
    }

    fn scale(&self, ui: &AppWindow) -> f64 {
        self.fit_scale(ui) * self.view.zoom
    }

    /// Sheet points → device pixels (y down).
    fn s2w(&mut self, ui: &AppWindow, dpr: f64) -> Matrix {
        let Some(p) = self.plan.clone() else { return [1.0, 0.0, 0.0, -1.0, 0.0, 0.0] };
        if self.view.fit {
            // in the middle of what the tools panel leaves free
            let ((dx, dy), s) = (dock_room(ui), self.scale(ui));
            self.view.cx = p.sheet_w / 2.0 - dx / 2.0 / s;
            self.view.cy = p.sheet_h / 2.0 - dy / 2.0 / s;
        }
        let s = self.scale(ui);
        let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
        // origin of the sheet (its lower-left corner) on screen, y down
        let ox = vw / 2.0 - self.view.cx * s;
        let oy = vh / 2.0 + self.view.cy * s;
        [s * dpr, 0.0, 0.0, -s * dpr, ox * dpr, oy * dpr]
    }

    fn pt_per_px(&self) -> f64 {
        // 100 % = real size: 1 pt = 1 logical px on macOS, 96/72 px elsewhere
        if cfg!(target_os = "macos") { 1.0 } else { 96.0 / 72.0 }
    }

    pub fn zoom_label(&self, ui: &AppWindow) {
        if self.plan.is_none() {
            ui.set_zoom_label(ss("–"));
            return;
        }
        let pct = if self.overview {
            (self.thumb_px(ui) as f64 / ui.window().scale_factor() as f64 / self.plan.as_ref().map(|p| p.sheet_w.max(p.sheet_h)).unwrap_or(1.0)
                / self.pt_per_px()
                * 100.0)
                .round()
        } else {
            (self.scale(ui) / self.pt_per_px() * 100.0).round()
        };
        ui.set_zoom_label(ss(format!("{pct} %")));
    }

    pub fn zoom_by(&mut self, ui: &AppWindow, f: f64, anchor: Option<(f64, f64)>) {
        if self.plan.is_none() {
            return;
        }
        if self.overview {
            let cur = self.store.get("overview_size").and_then(|v| v.as_f64()).unwrap_or(240.0);
            let new = (cur * f).clamp(90.0, 900.0);
            self.store.set("overview_size", new);
            self.render_current(ui);
            return;
        }
        let s0 = self.scale(ui);
        let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
        let (ax, ay) = anchor.unwrap_or((vw / 2.0, vh / 2.0));
        // the sheet point under the anchor stays under it
        let px = self.view.cx + (ax - vw / 2.0) / s0;
        let py = self.view.cy - (ay - vh / 2.0) / s0;
        self.view.zoom = (self.view.zoom * f).clamp(0.2, 60.0);
        self.view.fit = false;
        let s1 = self.scale(ui);
        self.view.cx = px - (ax - vw / 2.0) / s1;
        self.view.cy = py + (ay - vh / 2.0) / s1;
        self.render_current(ui);
    }

    pub fn zoom_fit(&mut self, ui: &AppWindow) {
        if self.overview {
            self.store.set("overview_size", 240.0);
        }
        self.view.zoom = 1.0;
        self.view.fit = true;
        self.render_current(ui);
    }

    pub fn zoom_actual(&mut self, ui: &AppWindow) {
        if self.overview {
            if let Some(p) = &self.plan {
                let v = p.sheet_w.max(p.sheet_h) * self.pt_per_px();
                self.store.set("overview_size", v.min(900.0));
            }
            self.render_current(ui);
            return;
        }
        let fit = self.fit_scale(ui);
        let f = self.pt_per_px() / fit / self.view.zoom;
        self.zoom_by(ui, f, None);
    }

    pub fn toggle_zoom(&mut self, ui: &AppWindow, x: f64, y: f64) {
        if self.view.fit || (self.view.zoom - 1.0).abs() < 1e-3 {
            let f = (self.pt_per_px() / self.fit_scale(ui)).max(2.0) / self.view.zoom;
            self.zoom_by(ui, f, Some((x, y)));
        } else {
            self.zoom_fit(ui);
        }
    }

    /// Lesson 12: numbering on, 600 tickets, a number on the ticket and a white one on the stub.
    pub fn lesson_numbering(&mut self, ui: &AppWindow) {
        use imprimo_core::settings::NumberField;
        let mut s = self.read_settings(ui);
        s.numbering = true;
        s.num_count = 600;
        s.num_start = 1;
        s.num_format = "Nº {00000}".into();
        s.num_fields = vec![
            NumberField { x: 60.0, y: 36.0, size: 11.0, ..Default::default() },
            NumberField { x: 120.0, y: 25.0, size: 12.0, rot: 90.0, color: "white".into(), halign: 1, valign: 1, ..Default::default() },
        ];
        let key = self.sheet_key(ui);
        self.apply_settings(ui, &s, Some(&key));
        ui.set_tab(1);
        self.changed(ui);
    }

    fn show_num_fields(&self, ui: &AppWindow) {
        const COLORS: [&str; 5] = ["none", "white", "black", "cmyk", "spot"];
        let s = self.read_settings(ui);
        let row = if s.num_source == "table" { ui.get_data_row().max(0) as usize } else { 0 };
        let columns = s.table().map(|t| t.columns.clone()).unwrap_or_default();
        let rows: Vec<crate::NumFieldUi> = self
            .num_fields
            .iter()
            .map(|f| {
                let r = f.frame_rect(self.num_sample_w(ui, f));
                crate::NumFieldUi {
                    x: f.x as f32,
                    y: f.y as f32,
                    size: f.size as f32,
                    rot: f.rot as f32,
                    color: ["black", "white", "cmyk", "spot"].iter().position(|c| *c == f.color).unwrap_or(0) as i32,
                    c: f.cmyk[0] as f32,
                    m: f.cmyk[1] as f32,
                    yy: f.cmyk[2] as f32,
                    k: f.cmyk[3] as f32,
                    halign: f.halign as i32,
                    valign: f.valign as i32,
                    bw: ((to_mm(r[2] - r[0]) * 10.0).round() / 10.0) as f32,
                    bh: ((to_mm(r[3] - r[1]) * 10.0).round() / 10.0) as f32,
                    fixed: f.box_w > 0.0 || f.box_h > 0.0,
                    fill: COLORS.iter().position(|c| *c == f.fill).unwrap_or(0) as i32,
                    fc: f.fill_cmyk[0] as f32,
                    fm: f.fill_cmyk[1] as f32,
                    fy: f.fill_cmyk[2] as f32,
                    fk: f.fill_cmyk[3] as f32,
                    stroke: COLORS.iter().position(|c| *c == f.stroke).unwrap_or(0) as i32,
                    sc: f.stroke_cmyk[0] as f32,
                    sm: f.stroke_cmyk[1] as f32,
                    sy: f.stroke_cmyk[2] as f32,
                    sk: f.stroke_cmyk[3] as f32,
                    sw: f.stroke_w as f32,
                    pad: f.pad as f32,
                    radius: f.radius as f32,
                    qr: f.is_qr(),
                    side: ((to_mm(f.size.max(4.0) * 0.72) * 10.0).round() / 10.0) as f32,
                    text: ss(f.text.trim()),
                    before: ss(imprimo_core::data::split(&f.text, &columns).map(|p| p.0).unwrap_or("")),
                    after: ss(imprimo_core::data::split(&f.text, &columns).map(|p| p.2).unwrap_or("")),
                    kind: if f.is_qr() { 2 } else { !f.is_number() as i32 },
                    link: f.kind == "link",
                    base: ss(f.base.as_str()),
                    value: ss(s.piece_text(f, row)),
                    column: field_pick(f, &columns),
                }
            })
            .collect();
        ui.set_data_numbers(self.num_fields.iter().any(|f| f.is_number()));
        ui.set_num_fields(model(rows));
    }

    pub fn num_field_edit(&mut self, ui: &AppWindow, i: usize, key: &str, v: f64) {
        const COLORS: [&str; 5] = ["none", "white", "black", "cmyk", "spot"];
        let Some(f0) = self.num_fields.get(i).cloned() else { return };
        let w = self.num_sample_w(ui, &f0);
        let Some(f) = self.num_fields.get_mut(i) else { return };
        let pct = v.clamp(0.0, 100.0);
        match key {
            "x" => f.x = v.max(0.0),
            "y" => f.y = v.max(0.0),
            "size" => f.size = v.clamp(4.0, 72.0),
            // a QR code: its side in mm is the height of a text of that size
            "side" => f.size = (mm(v.clamp(3.0, 200.0)) / 0.72).max(4.0),
            // a QR code: an address to open, or a plain text
            "link" => f.kind = if v > 0.0 { "link" } else { "qr" }.into(),
            "rot" => *f = turned(&f0, v, w),
            "rot90" => *f = turned(&f0, f0.rot + v, w),
            "color" => f.color = ["black", "white", "cmyk", "spot"][(v as usize).min(3)].into(),
            "c" => f.cmyk[0] = pct,
            "m" => f.cmyk[1] = pct,
            "yy" => f.cmyk[2] = pct,
            "k" => f.cmyk[3] = pct,
            "bw" => f.box_w = v.max(2.0),
            "bh" => f.box_h = v.max(2.0),
            "fit" => (f.box_w, f.box_h) = (0.0, 0.0),
            "pad" => f.pad = v.clamp(0.0, 50.0),
            "radius" => f.radius = v.clamp(0.0, 50.0),
            "sw" => f.stroke_w = v.clamp(0.1, 20.0),
            "fill" => f.fill = COLORS[(v as usize).min(4)].into(),
            "stroke" => f.stroke = COLORS[(v as usize).min(4)].into(),
            "fc" => f.fill_cmyk[0] = pct,
            "fm" => f.fill_cmyk[1] = pct,
            "fy" => f.fill_cmyk[2] = pct,
            "fk" => f.fill_cmyk[3] = pct,
            "sc" => f.stroke_cmyk[0] = pct,
            "sm" => f.stroke_cmyk[1] = pct,
            "sy" => f.stroke_cmyk[2] = pct,
            "sk" => f.stroke_cmyk[3] = pct,
            // the text moves inside the frame; the frame stays where it is
            "ha" | "va" => {
                if key == "ha" {
                    f.halign = (v as i64).clamp(0, 2);
                } else {
                    f.valign = (v as i64).clamp(0, 2);
                }
                let corner = |g: &imprimo_core::settings::NumberField| {
                    let (r, t) = (g.frame_rect(w), g.text_matrix(w, 0.0));
                    (t[0] * r[0] + t[2] * r[1] + t[4], t[1] * r[0] + t[3] * r[1] + t[5])
                };
                let (a, b) = (corner(&f0), corner(f));
                let r2 = |v: f64| (v * 100.0).round() / 100.0;
                f.x = r2(f.x + to_mm(a.0 - b.0));
                f.y = r2(f.y - to_mm(a.1 - b.1));
            }
            _ => return,
        }
        self.show_num_fields(ui);
        self.changed(ui);
    }

    /// The number's box on the piece (card points: x0, y0, x1, y1) and the piece size,
    /// measured on the first numbered piece of the current side.
    fn num_box(&self, ui: &AppWindow, f: &imprimo_core::settings::NumberField) -> Option<([f64; 4], f64, f64)> {
        let s = self.read_settings(ui);
        let p = self.plan.as_ref()?;
        let it = p.sides.iter().flat_map(|sd| sd.items.iter()).find(|it| it.no.is_some())?;
        let size = f.size.max(4.0);
        let w = f.width(&s.piece_text(f, 0));
        let m = f.text_matrix(w, it.h);
        let pts = [(0.0, 0.0), (w, 0.0), (0.0, size * 0.72), (w, size * 0.72)].map(|(u, v)| (m[0] * u + m[2] * v + m[4], m[1] * u + m[3] * v + m[5]));
        let xs = pts.map(|q| q.0);
        let ys = pts.map(|q| q.1);
        let b = [
            xs.iter().cloned().fold(f64::INFINITY, f64::min),
            ys.iter().cloned().fold(f64::INFINITY, f64::min),
            xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
            ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
        ];
        Some((b, it.w, it.h))
    }

    /// Align buttons: the number to the left / middle / right, top / middle / bottom of the
    /// piece (3 mm from the trim at the edges).
    pub fn num_field_align(&mut self, ui: &AppWindow, i: usize, how: i32) {
        let Some(f) = self.num_fields.get(i).cloned() else { return };
        let Some((b, pw, ph)) = self.num_box(ui, &f) else { return };
        let inset = mm(3.0);
        let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
        let (mut dx, mut dy) = (0.0, 0.0);
        match how {
            0 => dx = inset - b[0],
            1 => dx = (pw - bw) / 2.0 - b[0],
            2 => dx = pw - inset - b[2],
            3 => dy = ph - inset - b[3],
            4 => dy = (ph - bh) / 2.0 - b[1],
            5 => dy = inset - b[1],
            _ => return,
        }
        let r = |v: f64| (v * 10.0).round() / 10.0;
        if let Some(f) = self.num_fields.get_mut(i) {
            f.x = r(f.x + to_mm(dx));
            f.y = r(f.y - to_mm(dy));
        }
        self.show_num_fields(ui);
        self.changed(ui);
    }

    /// A new item on the piece: 0 the number, 1 a text, 2 a QR code.
    pub fn num_field_add(&mut self, ui: &AppWindow, kind: i32) {
        let last = self.num_fields.last().cloned().unwrap_or_default();
        let y = last.y + if last.is_qr() { 0.0 } else { last.size * 0.3528 } + 4.0; // below the last one
        let look = if last.is_qr() { Default::default() } else { last.clone() };
        let mut f = imprimo_core::settings::NumberField { x: last.x, y, text: String::new(), base: String::new(), kind: "text".into(), ..look };
        let column = if kind > 0 { self.free_column(ui) } else { None };
        if kind == 1 {
            f.text = column.unwrap_or_else(|| t("data_new_text"));
        } else if kind == 2 {
            f = imprimo_core::settings::NumberField { x: last.x, y, size: mm(15.0) / 0.72, kind: "qr".into(), text: column.unwrap_or_else(|| "{00000}".into()), ..Default::default() };
        }
        self.num_fields.push(f);
        let i = self.num_fields.len() as i32 - 1;
        ui.set_num_open(i);
        ui.set_num_place_index(i);
        self.show_num_fields(ui);
        self.changed(ui);
    }

    pub fn num_field_remove(&mut self, ui: &AppWindow, i: usize) {
        if self.num_fields.len() > 1 && i < self.num_fields.len() {
            self.num_fields.remove(i);
        }
        ui.set_num_open(ui.get_num_open().clamp(0, self.num_fields.len() as i32 - 1));
        ui.set_num_place_index(-1);
        self.show_num_fields(ui);
        self.changed(ui);
    }

    /// Place mode: the number goes where the click is (on any piece of the side).
    fn num_place(&mut self, ui: &AppWindow, idx: usize, x: f64, y: f64) -> bool {
        let Some(p) = self.plan.clone() else { return false };
        let Some(sd) = p.sides.get(self.side_idx) else { return false };
        for (i, it) in sd.items.iter().enumerate() {
            if it.page.is_none() {
                continue;
            }
            let Some((cx, cy)) = self.view_to_card(ui, i, x, y) else { continue };
            if cx < 0.0 || cy < 0.0 || cx > it.w || cy > it.h {
                continue;
            }
            let Some(f) = self.num_fields.get(idx).cloned() else { return false };
            // the click becomes the middle of the number
            let Some((b, _, _)) = self.num_box(ui, &f) else { return false };
            let (mx, my) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
            let r = |v: f64| (v * 10.0).round() / 10.0;
            if let Some(f) = self.num_fields.get_mut(idx) {
                f.x = r(f.x + to_mm(cx - mx));
                f.y = r(f.y - to_mm(cy - my));
            }
            ui.set_num_place_index(-1);
            self.show_num_fields(ui);
            self.changed(ui);
            return true;
        }
        false
    }

    /// View point (logical px) → card coordinates of item `i` on the current side.
    fn view_to_card(&mut self, ui: &AppWindow, i: usize, x: f64, y: f64) -> Option<(f64, f64)> {
        let dpr = ui.window().scale_factor() as f64;
        let s2w = self.s2w(ui, dpr);
        let p = self.plan.clone()?;
        let it = p.sides.get(self.side_idx)?.items.get(i)?.clone();
        let inv = |m: &Matrix| -> Option<Matrix> {
            let det = m[0] * m[3] - m[1] * m[2];
            if det.abs() < 1e-12 {
                return None;
            }
            let (a, b, c, d) = (m[3] / det, -m[1] / det, -m[2] / det, m[0] / det);
            Some([a, b, c, d, -(m[4] * a + m[5] * c), -(m[4] * b + m[5] * d)])
        };
        let full = imprimo_core::geom::compose(&it.matrix, &s2w);
        let m = inv(&full)?;
        let (dx, dy) = (x * dpr, y * dpr);
        Some((m[0] * dx + m[2] * dy + m[4], m[1] * dx + m[3] * dy + m[5]))
    }

    /// The width of the first number at the field's size (pt) – the frame and the hit area.
    fn num_sample_w(&self, ui: &AppWindow, f: &imprimo_core::settings::NumberField) -> f64 {
        let s = self.read_settings(ui);
        f.width(&s.piece_text(f, 0))
    }

    /// The number's text space (pt, baseline y = 0) → the view (logical px), on piece `i`.
    fn num_space(&mut self, ui: &AppWindow, i: usize, f: &imprimo_core::settings::NumberField, w: f64) -> Option<Matrix> {
        let it = self.plan.as_ref()?.sides.get(self.side_idx)?.items.get(i)?.clone();
        let s2w = self.s2w(ui, 1.0);
        Some(imprimo_core::geom::chain(&[f.text_matrix(w, it.h), it.matrix, s2w]))
    }

    /// Numbered tickets: a press on a number (its frame) selects it and starts moving it, a
    /// press on a handle of the selected number's frame starts resizing it (true); else false.
    fn num_grab(&mut self, ui: &AppWindow, x: f64, y: f64) -> bool {
        match self.num_hit(ui, x, y) {
            Some(NumHit::Handle { item, field, h, off, .. }) => {
                let f = self.num_fields[field].clone();
                self.view.num_drag = Some(NumDrag { item, field, off: (0.0, 0.0), start: (f.x, f.y), moved: false, handle: Some((h, off)), turn: None });
                self.num_f0 = f;
                true
            }
            Some(NumHit::Turn { item, field, dir }) => {
                let f = self.num_fields[field].clone();
                let w = self.num_sample_w(ui, &f);
                let Some(m) = self.num_space(ui, item, &f, w) else { return false };
                let r = f.frame_rect(w);
                let (mu, mv) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
                let (cx, cy) = (m[0] * mu + m[2] * mv + m[4], m[1] * mu + m[3] * mv + m[5]);
                // the view's y points down: a plain (unmirrored) number has a negative determinant
                let sign = if m[0] * m[3] - m[1] * m[2] < 0.0 { 1.0 } else { -1.0 };
                let a0 = (cy - y).atan2(x - cx).to_degrees();
                self.view.num_drag = Some(NumDrag { item, field, off: (0.0, 0.0), start: (f.x, f.y), moved: false, handle: None, turn: Some((cx, cy, a0, sign)) });
                self.num_f0 = f;
                set_num_cursor(ui, 6 + dir);
                true
            }
            Some(NumHit::Frame { item, field, off }) => {
                let f = self.num_fields[field].clone();
                self.view.num_drag = Some(NumDrag { item, field, off, start: (f.x, f.y), moved: false, handle: None, turn: None });
                self.num_f0 = f;
                self.num_sel = Some((item, field));
                ui.set_num_sel_field(field as i32);
                ui.set_num_open(field as i32);
                self.show_num_sel(ui);
                true
            }
            None => false,
        }
    }

    /// The pointer over the sheet (no button pressed, pointer tool): a resize arrow over a
    /// handle of the selected frame, the move cursor over a number.
    fn hover(&mut self, ui: &AppWindow, x: f64, y: f64) {
        if self.view.num_drag.is_some() {
            return; // the pointer keeps its shape while dragging
        }
        let c = match self.num_hit(ui, x, y) {
            Some(NumHit::Handle { cursor, .. }) => cursor,
            Some(NumHit::Turn { dir, .. }) => 6 + dir,
            Some(NumHit::Frame { .. }) => 5,
            None => 0,
        };
        set_num_cursor(ui, c);
    }

    /// What is under the pointer (view px): a handle of the selected number's frame, or a
    /// number's frame (the last field on top).
    fn num_hit(&mut self, ui: &AppWindow, x: f64, y: f64) -> Option<NumHit> {
        let s = self.read_settings(ui);
        let p = self.plan.clone()?;
        if !imprimo_core::plan::numbered(&s) {
            return None;
        }
        let sd = p.sides.get(self.side_idx)?;
        if sd.is_back {
            return None;
        }
        let to_text = |m: &Matrix, x: f64, y: f64| {
            let det = m[0] * m[3] - m[1] * m[2];
            let (dx, dy) = (x - m[4], y - m[5]);
            ((m[3] * dx - m[2] * dy) / det, (-m[1] * dx + m[0] * dy) / det)
        };
        // a handle of the selected frame
        if let Some((i, fi)) = self.num_sel {
            if let Some(f) = self.num_fields.get(fi).cloned() {
                let w = self.num_sample_w(ui, &f);
                if let Some(m) = self.num_space(ui, i, &f, w) {
                    let r = f.frame_rect(w);
                    // the frame's sides on screen: a small frame shows only its corners, and a
                    // click inside it moves the number (the handles would cover it all)
                    let (wpx, hpx) = (m[0].hypot(m[1]) * (r[2] - r[0]), m[2].hypot(m[3]) * (r[3] - r[1]));
                    let (pu, pv) = to_text(&m, x, y);
                    let inside = pu >= r[0] && pu <= r[2] && pv >= r[1] && pv <= r[3];
                    let small = wpx < SMALL_FRAME || hpx < SMALL_FRAME;
                    let view = |u: f64, v: f64| (m[0] * u + m[2] * v + m[4], m[1] * u + m[3] * v + m[5]);
                    let (cx, cy) = view((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
                    for h in NUM_HANDLES {
                        if (small && inside) || (h.0 == 0.5 && wpx < SMALL_FRAME) || (h.1 == 0.5 && hpx < SMALL_FRAME) {
                            continue;
                        }
                        let (hu, hv) = (r[0] + h.0 * (r[2] - r[0]), r[1] + h.1 * (r[3] - r[1]));
                        let (vx, vy) = view(hu, hv);
                        if (vx - x).hypot(vy - y) <= 7.0 {
                            // the arrow points from the frame's center to the handle (rotated
                            // pieces and numbers too), in steps of 45°
                            let a = (vy - cy).atan2(vx - cx).to_degrees().rem_euclid(180.0);
                            let cursor = match a {
                                a if !(22.5..157.5).contains(&a) => 1,
                                a if a < 67.5 => 3,
                                a if a < 112.5 => 2,
                                _ => 4,
                            };
                            return Some(NumHit::Handle { item: i, field: fi, h, off: (pu - hu, pv - hv), cursor });
                        }
                    }
                    // just past a corner, outside the frame: turning
                    if !inside {
                        for (hu, hv) in [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])] {
                            let (vx, vy) = view(hu, hv);
                            if (vx - x).hypot(vy - y) <= TURN_ZONE {
                                return Some(NumHit::Turn { item: i, field: fi, dir: turn_dir(vx - cx, vy - cy) });
                            }
                        }
                    }
                }
            }
        }
        for (i, it) in sd.items.iter().enumerate() {
            if it.no.is_none() {
                continue;
            }
            let Some((cx, cy)) = self.view_to_card(ui, i, x, y) else { continue };
            // the last number on top
            for (fi, f) in self.num_fields.clone().iter().enumerate().rev() {
                let w = self.num_sample_w(ui, f);
                // the pointer in the number's text space
                let (u, v) = to_text(&f.text_matrix(w, it.h), cx, cy);
                let r = f.frame_rect(w);
                let pad = 2.0;
                if u >= r[0] - pad && u <= r[2] + pad && v >= r[1] - pad && v <= r[3] + pad {
                    let (ax, ay) = (mm(f.x), it.h - mm(f.y));
                    return Some(NumHit::Frame { item: i, field: fi, off: (cx - ax, cy - ay) });
                }
            }
        }
        None
    }

    /// Resizing the frame with a handle: the frame follows the pointer, the opposite side stays.
    fn num_resize(&mut self, ui: &AppWindow, x: f64, y: f64) -> Option<String> {
        let d = self.view.num_drag?;
        let ((su, sv), (ou, ov)) = d.handle?;
        let f0 = self.num_f0.clone();
        let w = self.num_sample_w(ui, &f0);
        let m = self.num_space(ui, d.item, &f0, w)?;
        let det = m[0] * m[3] - m[1] * m[2];
        let (dx, dy) = (x - m[4], y - m[5]);
        let (pu, pv) = ((m[3] * dx - m[2] * dy) / det - ou, (-m[1] * dx + m[0] * dy) / det - ov);
        if f0.is_qr() {
            let f = f0.resized_qr((su, sv), pu, pv);
            let label = format!("{} mm", num((to_mm(f.width("")) * 10.0).round() / 10.0));
            *self.num_fields.get_mut(d.field)? = f;
            return Some(label);
        }
        let r0 = f0.frame_rect(w);
        let mut r = r0;
        let min = mm(2.0);
        let step = |v: f64| mm((to_mm(v) * 2.0).round() / 2.0).max(min); // sizes in 0.5 mm steps
        let mut f = f0.clone();
        if su != 0.5 {
            if su == 0.0 {
                r[0] = r[2] - step(r[2] - pu);
            } else {
                r[2] = r[0] + step(pu - r[0]);
            }
            f.box_w = to_mm(r[2] - r[0]);
        }
        if sv != 0.5 {
            if sv == 0.0 {
                r[1] = r[3] - step(r[3] - pv);
            } else {
                r[3] = r[1] + step(pv - r[1]);
            }
            f.box_h = to_mm(r[3] - r[1]);
        }
        // the frame where it was dragged to: move the number's point by the difference
        let r1 = f.frame_rect(w);
        let (du, dv) = (r[0] - r1[0], r[1] - r1[1]);
        let it = self.plan.as_ref()?.sides.get(self.side_idx)?.items.get(d.item)?.clone();
        let t = f0.text_matrix(w, it.h);
        let (cx, cy) = (t[0] * du + t[2] * dv, t[1] * du + t[3] * dv);
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        f.x = r2(f0.x + to_mm(cx));
        f.y = r2(f0.y - to_mm(cy));
        let label = format!("{} × {} mm", num(to_mm(r[2] - r[0])), num(to_mm(r[3] - r[1])));
        *self.num_fields.get_mut(d.field)? = f;
        Some(label)
    }

    /// Numbering switched on: the first number on the sheet is selected (its frame with
    /// handles shows when the pointer tool is on).
    /// (The sheet is planned again a moment later: the selection is made when it renders.)
    pub fn numbering_on(&mut self, _ui: &AppWindow) {
        self.num_sel_first = true;
    }

    /// Dev (IMPRIMO_DEBUG_WINDOW=num-turn): the first number in a frame, turned by 30°.
    pub fn debug_num_turn(&mut self, ui: &AppWindow) {
        if let Some(mut f) = self.num_fields.first().cloned() {
            f.fill = "white".into();
            f.stroke = "black".into();
            f.stroke_w = 0.5;
            f.pad = 1.5;
            let w = self.num_sample_w(ui, &f);
            self.num_fields[0] = turned(&f, 30.0, w);
        }
        self.show_num_fields(ui);
        self.changed(ui);
        self.numbering_on(ui);
    }

    /// Dev (IMPRIMO_DEBUG_WINDOW=num-drag): the first number with a frame selected and as if
    /// dragged 12 mm right and 6 mm down, the pointer still pressed.
    pub fn debug_num_drag(&mut self, ui: &AppWindow) {
        let Some(f) = self.num_fields.first().cloned() else { return };
        let i = self.plan.as_ref().and_then(|p| p.sides.get(self.side_idx)?.items.iter().position(|it| it.no.is_some())).unwrap_or(0);
        self.num_sel = Some((i, 0));
        ui.set_num_sel_field(0);
        ui.set_tool(1);
        self.view.num_drag = Some(NumDrag { item: i, field: 0, off: (0.0, 0.0), start: (f.x, f.y), moved: true, handle: None, turn: None });
        if let Some(f) = self.num_fields.first_mut() {
            f.x += 12.0;
            f.y += 6.0;
            f.box_w = 40.0;
            f.box_h = 10.0;
            f.halign = 1;
            f.valign = 1;
            f.color = "white".into();
            f.fill = "black".into();
            f.stroke = "cmyk".into();
            f.stroke_w = 1.0;
            f.radius = 2.0;
        }
        self.show_num_fields(ui);
        self.show_num_ghosts(ui, 300.0, 200.0, None);
        self.show_num_sel(ui);
    }

    /// A number and its frame drawn over the preview (view px): `w` is the text's width.
    fn num_ghost(&mut self, ui: &AppWindow, i: usize, f: &imprimo_core::settings::NumberField, text: &str, w: f64) -> Option<crate::NumGhost> {
        let m = self.num_space(ui, i, f, w)?;
        let size = f.size.max(4.0);
        let cap = size * 0.72;
        let r = f.frame_rect(w);
        let scale = m[0].hypot(m[1]);
        // the frame's center on screen; the element is turned around it (y down: clockwise)
        let (mu, mv) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
        let (cx, cy) = (m[0] * mu + m[2] * mv + m[4], m[1] * mu + m[3] * mv + m[5]);
        let (fw, fh) = ((r[2] - r[0]) * scale, (r[3] - r[1]) * scale);
        let none = slint::Color::from_argb_u8(0, 0, 0, 0);
        Some(crate::NumGhost {
            x: (cx - fw / 2.0) as f32,
            y: (cy - fh / 2.0) as f32,
            w: fw as f32,
            h: fh as f32,
            angle: m[1].atan2(m[0]).to_degrees() as f32,
            tx: ((0.0 - r[0]) * scale) as f32,
            ty: ((r[3] - cap) * scale) as f32,
            tw: (w * scale) as f32,
            th: (cap * scale) as f32,
            old: false,
            qr: if f.is_qr() { qr_image(text, f) } else { Default::default() },
            text: ss(if f.is_qr() { "" } else { text }),
            size: (size * scale) as f32,
            color: num_rgb(&f.color, &f.cmyk),
            fill: if !f.has_frame() || f.fill == "none" { none } else { num_rgb(&f.fill, &f.fill_cmyk) },
            stroke: if !f.has_frame() || f.stroke == "none" { none } else { num_rgb(&f.stroke, &f.stroke_cmyk) },
            stroke_w: if !f.has_frame() || f.stroke == "none" { 0.0 } else { (f.stroke_w * scale).max(1.0) as f32 },
            radius: (mm(f.radius) * scale).min(fw.min(fh) / 2.0) as f32,
        })
    }

    /// The number being dragged, on every numbered piece of the side (view px), and its
    /// position or size next to the pointer. They stay until the sheet is rendered again.
    fn show_num_ghosts(&mut self, ui: &AppWindow, px: f64, py: f64, label: Option<String>) {
        let Some(d) = self.view.num_drag.as_ref() else { return };
        let fi = d.field;
        let st = self.read_settings(ui);
        let Some(f) = self.num_fields.get(fi).cloned() else { return };
        let Some(p) = self.plan.clone() else { return };
        let Some(sd) = p.sides.get(self.side_idx) else { return };
        let mut ghosts = vec![];
        for (i, it) in sd.items.iter().enumerate() {
            let (Some(k), Some(_)) = (it.no, it.page) else { continue };
            let text = st.piece_text(&f, k);
            let w = f.width(&text);
            if f.is_qr() {
                // the code still drawn in the preview fades, so only the moved one stands out
                let f0 = self.num_f0.clone();
                let w0 = f0.width(&text);
                if let Some(g) = self.num_ghost(ui, i, &f0, "", w0) {
                    ghosts.push(crate::NumGhost { fill: slint::Color::from_argb_u8(215, 255, 255, 255), old: true, ..g });
                }
            }
            if let Some(g) = self.num_ghost(ui, i, &f, &text, w) {
                ghosts.push(g);
            }
        }
        ui.set_num_ghosts(model(ghosts));
        ui.set_num_ghost_label(ss(label.unwrap_or_else(|| format!("X {}   Y {} mm", num(f.x), num(f.y)))));
        ui.set_num_ghost_lx(px as f32);
        ui.set_num_ghost_ly(py as f32);
    }

    /// Development: a QR code just being made bigger (after `debug_table`).
    pub fn debug_qr_drag(&mut self, ui: &AppWindow) {
        let Some(i) = self.plan.as_ref().and_then(|p| p.sides.get(self.side_idx)?.items.iter().position(|it| it.no.is_some())) else { return };
        let Some(k) = self.num_fields.iter().position(|f| f.is_qr()) else { return };
        let f = self.num_fields[k].clone();
        self.num_sel = Some((i, k));
        ui.set_num_sel_field(k as i32);
        ui.set_tool(1);
        self.view.num_drag = Some(NumDrag { item: i, field: k, off: (0.0, 0.0), start: (f.x, f.y), moved: true, handle: Some(((0.0, 1.0), (0.0, 0.0))), turn: None });
        self.num_f0 = f.clone();
        self.num_fields[k] = f.resized_qr((0.0, 1.0), mm(-8.0), mm(5.0));
        self.show_num_fields(ui);
        self.show_num_ghosts(ui, 300.0, 200.0, None);
        self.show_num_sel(ui);
    }

    /// The selected number's frame with its handles (pointer tool).
    pub fn show_num_sel(&mut self, ui: &AppWindow) {
        let st = self.read_settings(ui);
        let ok = self.num_sel.and_then(|(i, fi)| {
            let p = self.plan.as_ref()?;
            let sd = p.sides.get(self.side_idx)?;
            let it = sd.items.get(i)?;
            if sd.is_back || it.no.is_none() || !imprimo_core::plan::numbered(&st) {
                return None;
            }
            let f = self.num_fields.get(fi)?.clone();
            let w = self.num_sample_w(ui, &f);
            self.num_ghost(ui, i, &f, "", w)
        });
        match ok {
            Some(g) => {
                ui.set_num_sel(g);
                ui.set_num_sel_on(true);
            }
            None => {
                if self.num_sel.is_some() && self.view.num_drag.is_none() {
                    self.num_sel = None;
                    ui.set_num_sel_field(-1);
                }
                ui.set_num_sel_on(false);
            }
        }
    }

    pub fn pointer(&mut self, ui: &AppWindow, kind: i32, x: f64, y: f64, shift: bool) {
        if kind == 0 {
            ui.set_piece_label(ss(""));
        }
        let place = ui.get_num_place_index();
        if kind == 0 && place >= 0 && self.num_place(ui, place as usize, x, y) {
            return;
        }
        if let Some(d) = self.view.num_drag {
            let (i, fi, (ox, oy), (x0, y0)) = (d.item, d.field, d.off, d.start);
            match kind {
                1 if d.turn.is_some() => {
                    let (cx, cy, a0, sign) = d.turn.unwrap_or_default();
                    set_num_cursor(ui, 6 + turn_dir(x - cx, y - cy)); // the pointer turns with it
                    let f0 = self.num_f0.clone();
                    let a = f0.rot + sign * ((cy - y).atan2(x - cx).to_degrees() - a0);
                    // Shift: 15° steps (0, 15, 30, 45 …), otherwise half a degree
                    let a = if shift { (a / 15.0).round() * 15.0 } else { (a * 2.0).round() / 2.0 };
                    let w = self.num_sample_w(ui, &f0);
                    let f = turned(&f0, a, w);
                    let label = format!("{}°", num(f.rot));
                    if let Some(g) = self.num_fields.get_mut(fi) {
                        *g = f;
                    }
                    if let Some(d) = self.view.num_drag.as_mut() {
                        d.moved = true;
                    }
                    self.show_num_fields(ui);
                    self.show_num_ghosts(ui, x, y, Some(label));
                    self.show_num_sel(ui);
                }
                1 if d.handle.is_some() => {
                    if let Some(label) = self.num_resize(ui, x, y) {
                        if let Some(d) = self.view.num_drag.as_mut() {
                            d.moved = true;
                        }
                        self.show_num_fields(ui);
                        self.show_num_ghosts(ui, x, y, Some(label));
                        self.show_num_sel(ui);
                    }
                }
                1 => {
                    if let (Some((cx, cy)), Some(h)) = (self.view_to_card(ui, i, x, y), self.plan.as_ref().and_then(|p| p.sides.get(self.side_idx)?.items.get(i).map(|it| it.h))) {
                        let r = |v: f64| (v * 2.0).round() / 2.0; // 0.5 mm steps
                        let (mut nx, mut ny) = (r(to_mm(cx - ox).max(0.0)), r(to_mm(h - (cy - oy)).max(0.0)));
                        if shift {
                            // one axis: the one moved further
                            if (nx - x0).abs() >= (ny - y0).abs() { ny = y0 } else { nx = x0 }
                        }
                        if let Some(f) = self.num_fields.get_mut(fi) {
                            f.x = nx;
                            f.y = ny;
                        }
                        if let Some(d) = self.view.num_drag.as_mut() {
                            d.moved = true;
                        }
                        // the panel and the overlay follow at once; the sheet renders on release
                        self.show_num_fields(ui);
                        self.show_num_ghosts(ui, x, y, None);
                        self.show_num_sel(ui);
                    }
                }
                0 => {}
                _ => {
                    let moved = self.view.num_drag.take().is_some_and(|d| d.moved);
                    set_num_cursor(ui, 0); // the next move over the sheet sets it again
                    ui.set_num_ghost_label(ss(""));
                    if moved {
                        self.changed(ui);
                    }
                }
            }
            return;
        }
        // the pointer tool moves numbers and never the sheet; the hand only moves the sheet
        if ui.get_tool() == 1 && !ui.get_space_hand() {
            if kind == 0 && !self.num_grab(ui, x, y) && !self.join_click(ui, x, y) {
                if self.num_sel.take().is_some() {
                    ui.set_num_sel_field(-1);
                    self.show_num_sel(ui);
                }
                self.select_piece(ui, x, y);
            }
            return;
        }
        self.pan(ui, kind, x, y);
    }

    /// Moving the sheet (hand tool, middle mouse button).
    pub fn pan(&mut self, ui: &AppWindow, kind: i32, x: f64, y: f64) {
        match kind {
            0 => self.view.drag = Some((x, y, self.view.cx, self.view.cy)),
            1 => {
                if let Some((x0, y0, cx, cy)) = self.view.drag {
                    let s = self.scale(ui);
                    self.view.fit = false;
                    self.view.cx = cx - (x - x0) / s;
                    self.view.cy = cy + (y - y0) / s;
                    self.render_current(ui);
                }
            }
            _ => self.view.drag = None,
        }
    }

    pub fn scroll(&mut self, ui: &AppWindow, dx: f64, dy: f64, zoom: bool, x: f64, y: f64) {
        if self.plan.is_none() {
            return;
        }
        if zoom {
            self.zoom_by(ui, (1.0018f64).powf(dy), Some((x, y)));
            return;
        }
        let s = self.scale(ui);
        self.view.fit = false;
        self.view.cx -= dx / s;
        self.view.cy += dy / s;
        self.render_current(ui);
    }

    fn thumb_px(&self, ui: &AppWindow) -> u32 {
        let size = self.store.get("overview_size").and_then(|v| v.as_f64()).unwrap_or(240.0);
        (size * ui.window().scale_factor() as f64) as u32
    }

    fn layout_thumbs(&mut self, ui: &AppWindow, n: usize) {
        let Some(p) = &self.plan else { return };
        let size = self.store.get("overview_size").and_then(|v| v.as_f64()).unwrap_or(240.0);
        let k = size / p.sheet_w.max(p.sheet_h);
        let (w, h) = (p.sheet_w * k, p.sheet_h * k);
        let vw = ui.get_view_w() as f64;
        let gap = 24.0;
        let cols = (((vw - gap) / (w + gap)).floor() as usize).max(1);
        let labels = self.side_labels();
        let old = std::mem::take(&mut self.thumbs);
        let total_w = cols as f64 * (w + gap) - gap;
        let x0 = ((vw - total_w) / 2.0).max(gap);
        for i in 0..n {
            let (c, r) = (i % cols, i / cols);
            self.thumbs.push(Thumb {
                x: (x0 + c as f64 * (w + gap)) as f32,
                y: (gap + r as f64 * (h + 22.0 + gap)) as f32,
                w: w as f32,
                h: h as f32,
                img: old.get(i).map(|t| t.img.clone()).unwrap_or_default(),
                label: ss(labels.get(i).cloned().unwrap_or_default()),
                current: i == self.side_idx,
                selected: false,
            });
        }
        let rows = n.div_ceil(cols);
        ui.set_thumbs_height((gap + rows as f64 * (h + 22.0 + gap)) as f32);
        self.thumbs_model.set_vec(self.thumbs.clone());
        ui.set_thumbs(ModelRc::from(self.thumbs_model.clone()));
    }

    fn side_labels(&self) -> Vec<String> {
        let Some(p) = &self.plan else { return vec![] };
        p.sides
            .iter()
            .map(|sd| {
                let side = if sd.is_back { t("side_back") } else { t("side_front") };
                if !p.gang.is_empty() {
                    let jobs = p.gang.iter().enumerate().map(|(i, g)| format!("{}×{}", gang_letter(i), g.2)).collect::<Vec<_>>().join(" ");
                    return format!("{} {} · {side} · {jobs}", t("slug_sheet"), sd.sheet_no);
                }
                if let Some((r, c, _, _)) = sd.tile {
                    let pg = sd.items.first().and_then(|i| i.page).map(|p| p + 1).unwrap_or(0);
                    return format!("{} · {}", tile_name(r, c), tf("ov_pages", &[("pages", &pg)]));
                }
                let mut items: Vec<&imprimo_core::plan::Item> = sd.items.iter().collect();
                items.sort_by(|a, b| (-(a.trim[1].round() as i64), a.trim[0] as i64).cmp(&(-(b.trim[1].round() as i64), b.trim[0] as i64)));
                let mut pages: Vec<usize> = vec![];
                for it in items {
                    if let Some(pg) = it.page {
                        if !pages.contains(&(pg + 1)) {
                            pages.push(pg + 1);
                        }
                    }
                }
                let mut txt = format!("{} {} · {side}", t("slug_sheet"), sd.sheet_no);
                if !pages.is_empty() {
                    let mut shown = pages.iter().take(6).map(|p| p.to_string()).collect::<Vec<_>>().join(", ");
                    if pages.len() > 6 {
                        shown.push('…');
                    }
                    txt += &format!(" · {}", tf("ov_pages", &[("pages", &shown)]));
                }
                txt
            })
            .collect()
    }

    pub fn set_view_mode(&mut self, ui: &AppWindow, overview: bool) {
        self.overview = overview;
        self.store.set("view_mode", if overview { "all" } else { "sheet" });
        ui.set_overview_mode(overview);
        self.render_current(ui);
    }

    pub fn open_side(&mut self, ui: &AppWindow, i: usize) {
        self.side_idx = i;
        self.update_nav(ui);
        self.set_view_mode(ui, false);
    }

    pub fn step(&mut self, ui: &AppWindow, d: i32) {
        let Some(p) = &self.plan else { return };
        let i = self.side_idx as i64 + d as i64;
        if i >= 0 && (i as usize) < p.sides.len() {
            self.side_idx = i as usize;
            self.update_nav(ui);
            if self.overview {
                for (k, th) in self.thumbs.iter_mut().enumerate() {
                    if th.current != (k == self.side_idx) {
                        th.current = k == self.side_idx;
                        self.thumbs_model.set_row_data(k, th.clone());
                    }
                }
            } else {
                self.render_current(ui);
            }
        }
    }

    fn update_nav(&mut self, ui: &AppWindow) {
        match &self.plan {
            Some(p) => {
                let n = p.sides.len();
                ui.set_can_prev(self.side_idx > 0);
                ui.set_can_next(self.side_idx + 1 < n);
                ui.set_can_save(true);
                let sd = &p.sides[self.side_idx.min(n - 1)];
                // "Sheet 1 / 2" and the front/back switch next to it
                ui.set_side_label(ss(tf("sheet_label", &[("n", &sd.sheet_no), ("total", &p.n_sheets)])));
                ui.set_side_back(sd.is_back);
                ui.set_sheet_count(p.n_sheets as i32);
                ui.set_creep_where(ss(tf("creep_where", &[("n", &p.n_sheets)])));
                ui.set_creep_show(ss(tf("creep_show", &[("n", &p.n_sheets)])));
                ui.set_sheet_has_back(p.sides.iter().any(|o| o.sheet_no == sd.sheet_no && o.is_back));
                self.update_job_card(ui);
                // frame the pages of this sheet side only (and remember it, so the old frames go)
                let on_side: Vec<usize> = sd.items.iter().filter_map(|it| it.page).collect();
                for (i, th) in self.pages.iter_mut().enumerate() {
                    let cur = on_side.contains(&i);
                    if th.current != cur {
                        th.current = cur;
                        self.pages_model.set_row_data(i, th.clone());
                    }
                }
                self.mark_selected();
                self.view.measure = None;
                ui.set_reveal_side(self.side_idx as i32);
                ui.set_reveal_side_token(ui.get_reveal_side_token() + 1);
                for (i, th) in self.sides.iter_mut().enumerate() {
                    let cur = i == self.side_idx;
                    if th.current != cur {
                        th.current = cur;
                        self.sides_model.set_row_data(i, th.clone());
                    }
                }
            }
            None => {
                ui.set_can_prev(false);
                ui.set_can_next(false);
                ui.set_can_save(false);
                ui.set_side_label(ss("–"));
                ui.set_side_back(false);
                ui.set_sheet_count(0);
                ui.set_sheet_has_back(false);
                self.update_job_card(ui);
            }
        }
    }

    /// Front/back switch: the other side of the sheet on screen.
    pub fn side_face(&mut self, ui: &AppWindow, back: bool) {
        let Some(p) = &self.plan else { return };
        let Some(no) = p.sides.get(self.side_idx).map(|sd| sd.sheet_no) else { return };
        let Some(k) = p.sides.iter().position(|sd| sd.sheet_no == no && sd.is_back == back) else { return };
        if k != self.side_idx {
            self.step(ui, k as i32 - self.side_idx as i32);
        }
    }

    // ------------------------------------------------------------ ICC

    pub fn icc_chosen(&mut self, ui: &AppWindow, idx: i32) {
        if self.icc_values.get(idx as usize).map(|s| s.as_str()) == Some(CHOOSE) {
            let path = crate::dialogs::file(|d| d.set_title(t("icc_dialog")).set_directory(&self.last_dir).add_filter("ICC", &["icc", "icm"]).pick_file());
            let mut i = self.icc_prev;
            if let Some(p) = path {
                let r = self.add_icc(ui, &p.to_string_lossy());
                if r < 0 {
                    crate::dialogs::warn(&t("icc_bad"));
                } else {
                    i = r;
                }
            }
            let mut f = ui.get_form();
            f.icc = i;
            ui.set_form(f);
        }
        self.icc_prev = ui.get_form().icc;
        self.changed(ui);
    }

    // ------------------------------------------------------------ saving

    /// Save button / Cmd+E: the summary first (unless switched off in Settings).
    pub fn save(&mut self, ui: &AppWindow) {
        if self.store.bool("save_summary", true) {
            self.save_summary(ui);
        } else {
            self.save_now(ui, false);
        }
    }

    /// What will be saved: file names, sheets, standard, checks, ink.
    fn save_summary(&mut self, ui: &AppWindow) {
        let (Some(plan), Some(src_path)) = (self.plan.clone(), self.path.clone()) else { return };
        let s = self.read_settings(ui);
        let printed: Vec<&LayerEntry> = self.layers.iter().filter(|e| e.layer.kind != "crease").collect();
        let has_layers = !printed.is_empty() && !self.gang_active && self.joined.is_none();
        let want = ExportWants {
            print: s.export_print || !has_layers,
            layers: has_layers && s.export_layers,
            combined: has_layers && s.export_combined,
            dummy: s.export_dummy && (s.mode == "booklet" || s.mode == "signatures"),
        };
        if !(want.print || want.layers || want.combined) {
            crate::dialogs::warn(&t("out_none"));
            return;
        }
        let stem = Path::new(&src_path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let dir = Path::new(&src_path).parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let main = dir.join(format!("{stem}{}.pdf", t("suffix"))).to_string_lossy().into_owned();
        let lys: Vec<&Layer> = printed.iter().map(|e| &e.layer).collect();
        let paths = output_paths(&main, &lys);
        let mut files = vec![];
        if want.print {
            files.push(basename(&paths.print));
        }
        if want.layers {
            files.extend(paths.layers.iter().map(|p| basename(p)));
        }
        if want.combined {
            files.push(basename(&paths.combined));
        }
        if want.dummy {
            files.push(basename(&paths.dummy));
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let mut folder = std::fs::canonicalize(&dir).unwrap_or(dir.clone()).to_string_lossy().into_owned();
        if !home.is_empty() && folder.starts_with(&home) {
            folder = format!("~{}", &folder[home.len()..]);
        }
        let duplex = plan.sides.iter().any(|sd| sd.is_back);
        let sheets = tf(
            "sum_sheets_text",
            &[
                ("n", &plan.n_sheets),
                ("size", &ui.get_stat_size().to_string()),
                ("sides", &t(if duplex { "sum_duplex" } else { "sum_simplex" })),
                ("usage", &ui.get_stat_usage().to_string()),
            ],
        );
        let (standard, errors) = match self.check(ui, &s) {
            Some((ex, items)) => (ex.label.clone().unwrap_or_else(|| t("std_none")), items.iter().any(|(l, ..)| *l == Level::Error)),
            None => (t("std_none"), false),
        };
        // ink is measured only by the separations view, for the sheet side on screen
        let max = ui.get_sep_max().to_string();
        let (ink, ink_warn) = if ui.get_sep_mode() && !max.is_empty() {
            let over = ui.get_sep_tac_on() && self.sep_max_v > ui.get_sep_tac() as f64;
            (tf("sum_ink_seen", &[("max", &max), ("tac", &(ui.get_sep_tac().round() as i64))]), over)
        } else {
            (t("sum_ink_unchecked"), false)
        };
        let g = ui.global::<crate::SaveDlg>();
        g.set_files(model(files.into_iter().map(|f| ss(&f)).collect()));
        g.set_folder(ss(&folder));
        g.set_sheets(ss(&sheets));
        let standard = if s.text_to_curves { format!("{standard} · {}", t("sum_curves")) } else { standard };
        g.set_standard(ss(&standard));
        g.set_colors(ss(match self.has_rgb() && s.rgb_to_cmyk {
            true => tf("sum_cmyk", &[("icc", &self.cmyk(&s).map(|c| c.desc.clone()).unwrap_or_default())]),
            false => String::new(),
        }));
        let run_lines = ui.get_run_lines();
        let run = if ui.get_run_total().is_empty() {
            String::new()
        } else {
            let label = t("run_waste");
            let waste = (0..run_lines.row_count()).step_by(2).find(|&i| run_lines.row_data(i).is_some_and(|v| v.as_str() == label)).and_then(|i| run_lines.row_data(i + 1)).map(|v| v.to_string()).unwrap_or_default();
            tf("sum_run_v", &[("total", &ui.get_run_total().to_string()), ("qty", &(ui.get_run_qty().round() as i64)), ("waste", &waste)])
        };
        g.set_run(ss(&run));
        g.set_numbering(ss(&self.numbering_line(&s, "sum_num_v").unwrap_or_default()));
        let spine_warn = self.spine_warning(&s);
        g.set_spine(ss(match spine_warn {
            Some(k) => t(k),
            None if s.spine_right() => t("sum_spine_ok"),
            None => String::new(),
        }));
        g.set_spine_warn(spine_warn.is_some());
        g.set_ink(ss(&ink));
        g.set_ink_warn(ink_warn);
        g.set_errors(errors);
        g.set_open(true);
    }

    /// Ask for the file name and write the outputs; `summary_seen` skips the error question
    /// (the summary already showed the errors and the user chose "Save anyway").
    pub fn save_now(&mut self, ui: &AppWindow, summary_seen: bool) {
        if self.exporting() {
            return;
        }
        let (Some(_), Some(src_path)) = (self.plan.clone(), self.path.clone()) else { return };
        let s = self.read_settings(ui);
        let printed: Vec<&LayerEntry> = self.layers.iter().filter(|e| e.layer.kind != "crease").collect();
        let has_layers = !printed.is_empty() && !self.gang_active && self.joined.is_none();
        let want = ExportWants {
            print: s.export_print || !has_layers,
            layers: has_layers && s.export_layers,
            combined: has_layers && s.export_combined,
            dummy: s.export_dummy && (s.mode == "booklet" || s.mode == "signatures"),
        };
        if !(want.print || want.layers || want.combined) {
            crate::dialogs::warn(&t("out_none"));
            return;
        }
        let stem = Path::new(&src_path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let dir = Path::new(&src_path).parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let Some(path) = crate::dialogs::file(|d| d
            .set_title(t("save_title"))
            .set_directory(&dir)
            .set_file_name(format!("{stem}{}.pdf", t("suffix")))
            .add_filter("PDF", &["pdf"])
            .save_file())
        else {
            return;
        };
        let mut path = path.to_string_lossy().into_owned();
        if !path.to_lowercase().ends_with(".pdf") {
            path += ".pdf";
        }
        self.save_to(ui, path, summary_seen, false);
    }

    /// Writes the outputs to `path` (chosen already). The questions on the card – files that
    /// exist, a source that does not meet the standard – come back here with the answer.
    fn save_to(&mut self, ui: &AppWindow, path: String, summary_seen: bool, overwrite_ok: bool) {
        if self.exporting() {
            return;
        }
        let (Some(plan), Some(src_path)) = (self.plan.clone(), self.path.clone()) else { return };
        let s = self.read_settings(ui);
        let printed: Vec<&LayerEntry> = self.layers.iter().filter(|e| e.layer.kind != "crease").collect();
        let has_layers = !printed.is_empty() && !self.gang_active && self.joined.is_none();
        let want = ExportWants {
            print: s.export_print || !has_layers,
            layers: has_layers && s.export_layers,
            combined: has_layers && s.export_combined,
            dummy: s.export_dummy && (s.mode == "booklet" || s.mode == "signatures"),
        };
        let lys: Vec<&Layer> = printed.iter().map(|e| &e.layer).collect();
        let paths = output_paths(&path, &lys);
        let mut targets = vec![];
        if want.print {
            targets.push(paths.print.clone());
        }
        if want.layers {
            targets.extend(paths.layers.iter().cloned());
        }
        if want.combined {
            targets.push(paths.combined.clone());
        }
        if want.dummy {
            targets.push(paths.dummy.clone());
        }
        let canon = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
        let mut src_abs = vec![canon(&src_path)];
        src_abs.extend(self.layers.iter().map(|e| canon(&e.layer.path)));
        if targets.iter().any(|p| src_abs.contains(&canon(p))) {
            crate::dialogs::warn(&t("no_overwrite"));
            return;
        }
        // the dialog already asked about the main file
        let exists: Vec<String> = targets.iter().filter(|p| Path::new(p).exists() && canon(p) != canon(&path)).map(|p| basename(p)).collect();
        if !exists.is_empty() && !overwrite_ok {
            let uw = ui.as_weak();
            crate::dialogs::ask(&tf("overwrite", &[("files", &exists.join("\n"))]), move |yes| {
                if let (true, Some(ui)) = (yes, uw.upgrade()) {
                    with_app(|a| a.save_to(&ui, path, summary_seen, true));
                }
            });
            return;
        }
        if let (false, Some((ex, items))) = (summary_seen, self.check(ui, &s)) {
            let errors: Vec<String> = items.iter().filter(|(l, ..)| *l == Level::Error).map(|(_, t, _)| format!("• {}", strip_tags(t))).collect();
            if let (Some(label), false) = (&ex.label, errors.is_empty()) {
                let q = tf("save_confirm", &[("std", label), ("errors", &errors.join("\n"))]);
                let uw = ui.as_weak();
                crate::dialogs::confirm(&q, &t("save_anyway"), &t("cancel"), move |yes| {
                    if let (true, Some(ui)) = (yes, uw.upgrade()) {
                        with_app(|a| a.save_to(&ui, path, true, true));
                    }
                });
                return;
            }
        }
        let (src, infos) = if self.gang_active {
            let g = self.gang.as_ref().unwrap();
            (g.doc.clone(), g.infos.clone())
        } else {
            (self.imposed_doc().unwrap(), self.infos.clone().unwrap())
        };
        let loaded: Vec<LoadedLayer> = if self.gang_active || self.joined.is_some() {
            vec![]
        } else {
            printed
                .iter()
                .map(|e| LoadedLayer { layer: e.layer.clone(), doc: (*e.doc).clone(), infos: (*e.infos).clone() })
                .collect()
        };
        let prof = self.profile.clone().unwrap_or_default();
        self.store_settings(ui);
        // saving runs on a worker thread; the card with its progress shows after 0.5 s
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.export_cancel = Some(cancel.clone());
        let g = ui.global::<crate::ExportDlg>();
        g.set_done(false);
        g.set_running(true);
        g.set_fraction(0.0);
        g.set_file(ss(""));
        g.set_step(ss(""));
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(500), move || {
            if let Some(ui) = w.upgrade() {
                let g = ui.global::<crate::ExportDlg>();
                if g.get_running() {
                    g.set_open(true);
                }
            }
        });
        let w = ui.as_weak();
        let name = basename(&src_path);
        std::thread::spawn(move || {
            let shown = std::cell::Cell::new((usize::MAX, String::new()));
            let wp = w.clone();
            let stop = cancel.clone();
            let progress = move |p: &imprimo_core::export::Progress| -> bool {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return false;
                }
                let file = tf("export_busy_file", &[("name", &basename(&p.path)), ("i", &p.file), ("n", &p.files)]);
                let step = match p.stage {
                    imprimo_core::export::Stage::Sheet(i, n) => tf("export_busy_sheet", &[("i", &(i + 1)), ("n", &n)]),
                    imprimo_core::export::Stage::Cmyk => t("export_busy_cmyk"),
                    imprimo_core::export::Stage::Curves => t("export_busy_curves"),
                    imprimo_core::export::Stage::Write => t("export_busy_write"),
                };
                // the event loop only hears about visible changes
                let key = ((p.fraction * 200.0) as usize, step.clone());
                let last = shown.replace(key.clone());
                if last != key {
                    let (w, frac) = (wp.clone(), p.fraction as f32);
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = w.upgrade() else { return };
                        let g = ui.global::<crate::ExportDlg>();
                        g.set_file(ss(file));
                        g.set_step(ss(step));
                        g.set_fraction(frac);
                    });
                }
                true
            };
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                export_outputs(&src, &infos, &prof, &plan, &s, &loaded, &path, &want, &name, &progress)
            }))
            .unwrap_or_else(|e| {
                let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                Err(imprimo_core::ImposeError(msg))
            });
            let cancelled = cancel.load(std::sync::atomic::Ordering::Relaxed);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = w.upgrade() else { return };
                let g = ui.global::<crate::ExportDlg>();
                g.set_running(false);
                with_app(|a| a.export_done(&ui, res, path, cancelled));
            });
        });
    }

    /// Escape or Cancel on the progress card.
    pub fn export_stop(&mut self) {
        if let Some(c) = &self.export_cancel {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn exporting(&self) -> bool {
        self.export_cancel.is_some()
    }

    /// Saving finished (on the worker thread): the result, or the error.
    fn export_done(&mut self, ui: &AppWindow, res: Result<imprimo_core::export::Exported, imprimo_core::ImposeError>, path: String, cancelled: bool) {
        self.export_cancel = None;
        // the result shows on the saving card in Imprimo's window (a system message box
        // opened after the work on another thread landed behind the window on Windows)
        let g = ui.global::<crate::ExportDlg>();
        match res {
            Err(_) if cancelled => {
                g.set_open(false);
                self.status(ui, &t("export_cancelled"), 6);
                return;
            }
            Err(e) => {
                g.set_failed(true);
                g.set_files(ss(tf("save_fail", &[("err", &e)])));
                g.set_note(ss(""));
            }
            Ok(ex) => {
                let written = ex.written;
                // the export is not a saved job: closing still asks to save the project
                let first = written.first().cloned().unwrap_or(path.clone());
                let mut status = tf("saved_status", &[("path", &first)]);
                let files = written.iter().map(|p| basename(p)).collect::<Vec<_>>().join("\n");
                let mut note = String::new();
                if let Some(c) = ex.cmyk.as_ref().filter(|c| **c != Default::default()) {
                    status += &format!(" · {}", tf("cmyk_done", &[("images", &c.images), ("other", &(c.colors + c.gradients))]));
                    if !c.kept.is_empty() {
                        use imprimo_core::cmyk::Kept;
                        let what = c.kept.iter().map(|(k, n)| {
                            let key = match k {
                                Kept::Jpx => "cmyk_kept_jpx",
                                Kept::Gradient => "cmyk_kept_mesh",
                                Kept::Image => "cmyk_kept_image",
                                Kept::Content => "cmyk_kept_content",
                            };
                            format!("{} ({n}×)", t(key))
                        });
                        note = tf("cmyk_kept", &[("what", &what.collect::<Vec<_>>().join(", "))]);
                    }
                }
                if let Some(c) = &ex.curves {
                    status += &format!(" · {}", tf("curves_done", &[("glyphs", &c.glyphs)]));
                    if !c.kept.is_empty() {
                        let fonts = c.kept.iter().cloned().collect::<Vec<_>>().join(", ");
                        status += &format!(" · {}", tf("curves_kept_short", &[("fonts", &fonts)]));
                        if !note.is_empty() {
                            note.push('\n');
                        }
                        note += &tf("curves_kept", &[("fonts", &fonts)]);
                    }
                }
                self.status(ui, &status, 10);
                g.set_failed(false);
                g.set_files(ss(tf("saved_files", &[("n", &written.len()), ("files", &files)])));
                g.set_note(ss(note));
                self.export_paths = Some((first, Path::new(&path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()));
            }
        }
        g.set_done(true);
        g.set_open(true);
    }

    /// A button on the "Saved" card: 1 opens the PDF, 2 the folder, 0 only closes the card.
    pub fn export_finish(&mut self, ui: &AppWindow, what: i32) {
        let g = ui.global::<crate::ExportDlg>();
        g.set_open(false);
        g.set_done(false);
        if let Some((file, dir)) = self.export_paths.take() {
            match what {
                1 => crate::open_path(&file),
                2 => crate::open_path(&dir),
                _ => {}
            }
        }
    }

    /// The open job goes away: `key` is the question for a job that is not a project yet
    /// (a PDF with its imposition set up), else unsaved project changes – save, discard or
    /// stay. `then` runs when the job may go (at once when nothing has to be asked).
    pub fn may_close_job(&mut self, ui: &AppWindow, key: &str, then: impl FnOnce(&mut App, &AppWindow) + 'static) {
        // (question, its buttons, whether saving asks for the file name)
        let q = if self.dirty && self.project.is_none() && self.store.bool("ask_close", true) {
            let name = self.path.as_deref().map(|p| Path::new(p).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()).unwrap_or_default();
            (tf(key, &[("name", &name)]), t("close_save"), t("close_discard"), true)
        } else if !self.dirty || self.project.is_none() {
            then(self, ui);
            return;
        } else {
            (t("proj_unsaved"), t("proj_unsaved_save"), t("proj_unsaved_discard"), false)
        };
        let uw = ui.as_weak();
        crate::dialogs::three(&q.0, &q.1, &q.2, &t("cancel"), move |c| {
            let Some(ui) = uw.upgrade() else { return };
            with_app(|a| match c {
                1 => {
                    if a.save_project(&ui, q.3) {
                        then(a, &ui);
                    }
                }
                2 => then(a, &ui),
                _ => {}
            });
        });
    }

    /// A PDF or an Imprimo project.
    pub fn open_any(&mut self, ui: &AppWindow, path: &str) {
        if path.to_lowercase().ends_with(".imprimo") {
            self.open_project(ui, path);
        } else {
            self.open_file(ui, path);
        }
    }

    pub fn drop_files(&mut self, ui: &AppWindow, paths: Vec<String>) {
        if let Some(p) = paths.iter().find(|p| p.to_lowercase().ends_with(".imprimo")) {
            let p = p.clone();
            self.open_in_tab(ui, |a| a.open_project(ui, &p));
            return;
        }
        if ui.global::<crate::BatchDlg>().get_open() && !ui.global::<crate::BatchDlg>().get_running() {
            self.batch_add(ui, paths);
            return;
        }
        // pictures ask for their size first, all of them together
        let (pics, paths): (Vec<String>, Vec<String>) = paths.into_iter().partition(|p| imprimo_core::pictures::is_picture(p));
        let foreign: Vec<String> = paths.iter().filter(|p| images::is_foreign_picture(p)).map(|p| basename(p)).collect();
        let pdfs: Vec<String> = paths.into_iter().filter(|p| is_pdf(p)).collect();
        if !foreign.is_empty() {
            crate::dialogs::warn(&tf("img_foreign", &[("names", &foreign.join("\n"))]));
        }
        if !pics.is_empty() {
            self.images_ask(ui, pics);
        }
        if pdfs.is_empty() {
            return;
        }
        if self.src.is_some() && MODES[ui.get_form().mode as usize] == "gang" {
            self.add_jobs(ui, pdfs);
            return;
        }
        // every dropped PDF in its own tab
        for p in pdfs {
            self.open_in_tab(ui, |a| a.open_file(ui, &p));
        }
    }

    pub fn cleanup(&mut self) {
        if let Some(g) = &self.gang {
            let _ = std::fs::remove_file(&g.path);
        }
        if let Some(im) = &self.images {
            let _ = std::fs::remove_file(&im.file);
        }
    }

    pub fn plan_book_size(&self, ui: &AppWindow) -> (f64, f64, usize) {
        let mode = MODES[ui.get_form().mode as usize];
        if let (Some(p), true) = (&self.plan, mode == "booklet" || mode == "signatures") {
            return (to_mm(p.page_w), to_mm(p.page_h), if p.pages > 0 { p.pages } else { p.n_sheets * 4 });
        }
        if let Some(i) = self.infos.as_ref().and_then(|i| i.first().cloned()) {
            return (to_mm(i.vis_w), to_mm(i.vis_h), self.infos.as_ref().unwrap().len());
        }
        (148.0, 210.0, 64)
    }

    /// Opens an assembled cover for imposing: one per sheet position, creases on the spine.
    pub fn open_cover(&mut self, ui: &AppWindow, path: &str, creases: &[f64], two_sided: bool) {
        if !self.open_in_tab(ui, |a| a.open_file(ui, path)) {
            return;
        }
        self.loading = true;
        let mut f = ui.get_form();
        f.mode = 0;
        f.split = false;
        f.duplex = two_sided;
        f.crease = CREASE_PRESETS.iter().position(|p| *p == "custom").unwrap() as i32;
        f.crease_dir = 0;
        f.crease_pos = ss(format_positions(creases));
        f.crease_marks = true;
        ui.set_form(f);
        self.loading = false;
        self.changed(ui);
        self.status(ui, &tf("cover_status", &[("pos", &format_positions(creases))]), 15);
    }
}

pub const SECTION_KEYS: [&str; 18] =
    ["file", "mode", "gang", "booklet", "signatures", "tile", "sheet", "layout", "duplex", "bleed", "marks", "crease", "layers", "export", "numbering", "separations", "run", "cut"];

thread_local! {
    pub static APP: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

/// Run `f` with the app (callbacks that arrive after start-up).
/// Nothing happens when the app is busy (an event that arrives during a native dialog).
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| {
        let shared = a.borrow().as_ref()?.clone();
        let mut app = shared.try_borrow_mut().ok()?;
        // a panic becomes an error message, never an abort in the native event loop
        crate::crash::guard(|| f(&mut app))
    })
}

fn to_image(p: tiny_skia::Pixmap) -> slint::Image {
    let (w, h) = (p.width(), p.height());
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(p.data(), w, h);
    slint::Image::from_rgba8_premultiplied(buf)
}

/// Texts in strings.json may contain Qt rich text (<b>, <br>): plain text for Slint.
pub fn strip_tags(s: &str) -> String {
    let s = s.replace("<br>", "\n").replace("<br/>", "\n");
    let mut out = String::new();
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// [16, 16, 16, 8] → “3 × 16 + 8”.
fn sig_desc(sizes: &[usize]) -> String {
    let mut out = vec![];
    let mut i = 0;
    while i < sizes.len() {
        let mut j = i;
        while j < sizes.len() && sizes[j] == sizes[i] {
            j += 1;
        }
        out.push(if j - i > 1 { format!("{} × {}", j - i, sizes[i]) } else { sizes[i].to_string() });
        i = j;
    }
    out.join(" + ")
}

/// Layer type from the spot color names in the PDF, then from the file name.
pub fn guess_kind<'a>(path: &str, spots: impl Iterator<Item = &'a str>) -> String {
    let spots: Vec<&str> = spots.collect();
    for sp in &spots {
        let k = match kind_of(sp) {
            Some("crease") => "crease",
            Some("cut") | Some("perf") => "diecut",
            Some("white") => "white",
            Some("varnish") => "varnish",
            Some("foil") => "foil",
            _ => "",
        };
        if !k.is_empty() {
            return k.into();
        }
    }
    let words: [(&str, &[&str]); 5] = [
        ("crease", &["crease", "bigov", "ryhov", "score", "_big", "-big", " big"]),
        ("white", &["biel", "white", "wit", "weiss", "weiß"]),
        ("diecut", &["vysek", "výsek", "cut", "die", "stanz", "kontur"]),
        ("foil", &["foil", "folia", "fólia", "razba", "ražba", "gold", "silver"]),
        ("varnish", &["lak", "varnish", "uv", "clear", "gloss", "matt"]),
    ];
    let mut texts: Vec<String> = spots.iter().map(|s| s.to_lowercase()).collect();
    texts.push(basename(path).to_lowercase());
    for text in texts {
        for (kind, keys) in words {
            if keys.iter().any(|w| text.contains(w)) {
                return kind.into();
            }
        }
    }
    "varnish".into()
}

pub fn is_pdf(path: &str) -> bool {
    if path.to_lowercase().ends_with(".pdf") {
        return true;
    }
    use std::io::Read;
    let mut head = [0u8; 1024];
    std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).map(|n| head[..n].windows(5).any(|w| w == b"%PDF-")).unwrap_or(false)
}

fn dirs_home() -> String {
    directories::UserDirs::new().map(|d| d.home_dir().to_string_lossy().into_owned()).unwrap_or_default()
}

/// The language choices in the menu: (stored value, shown name).
pub fn language_choices() -> Vec<(String, String)> {
    let mut v = vec![("system".to_string(), t("lang_system"))];
    v.push(("cs".into(), "Čeština".into()));
    v.push(("en".into(), "English".into()));
    v.push(("sk".into(), "Slovenčina".into()));
    v
}

/// "system" → the first preferred language of the system: Czech, Slovak,
/// or English for everything else.
pub fn effective_language(choice: &str) -> String {
    match choice {
        "cs" | "sk" | "en" => choice.to_string(),
        _ => {
            let first = sys_locale::get_locales().next().unwrap_or_default().to_lowercase();
            if first.starts_with("cs") { "cs".into() } else if first.starts_with("sk") { "sk".into() } else { "en".into() }
        }
    }
}

#[allow(dead_code)]
fn _unused(m: &ModelRc<SharedString>) -> usize {
    m.row_count()
}

/// `path` relative to `base` ("../x/y.pdf"), both absolute.
fn pathdiff(path: &Path, base: &Path) -> Option<String> {
    let base = std::fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
    let (p, b): (Vec<_>, Vec<_>) = (path.components().collect(), base.components().collect());
    let common = p.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    if common == 0 {
        return None;
    }
    let mut out = PathBuf::new();
    for _ in common..b.len() {
        out.push("..");
    }
    for c in &p[common..] {
        out.push(c.as_os_str());
    }
    Some(out.to_string_lossy().into_owned())
}

/// A rectangle in sheet points as a box in view coordinates (logical px).
fn view_box(r: &imprimo_core::geom::Rect, m: &Matrix, dpr: f64) -> crate::Box4 {
    let p = |x: f64, y: f64| ((m[0] * x + m[2] * y + m[4]) / dpr, (m[1] * x + m[3] * y + m[5]) / dpr);
    let (a, b) = (p(r[0], r[1]), p(r[2], r[3]));
    crate::Box4 { x: a.0.min(b.0) as f32, y: a.1.min(b.1) as f32, w: (a.0 - b.0).abs() as f32, h: (a.1 - b.1).abs() as f32 }
}

/// 90 or 90.5 (mm, no trailing zero).
fn fmt_mm(v: f64) -> String {
    let r = (v * 10.0).round() / 10.0;
    if r.fract() == 0.0 { format!("{r:.0}") } else { format!("{r:.1}") }
}

/// Lets the side panel's sections measure their wrapped texts again a moment after the panel
/// changed (see `Relayout` in widgets.slint): on Windows a section sometimes kept a height that
/// was a line or two short, and the next section overlapped it.
pub fn relayout_soon(ui: &AppWindow) {
    for ms in [40, 400] {
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(ms), move || {
            if let Some(ui) = w.upgrade() {
                let g = ui.global::<crate::Relayout>();
                g.set_n(g.get_n().wrapping_add(1) % 1000);
            }
        });
    }
}

/// The handles of a number's frame: (along the text, across it), 0 = start / bottom.
/// Under the pointer: a handle of the selected number's frame (`cursor` 1 ↔, 2 ↕, 3 ⤡, 4 ⤢)
/// or a number's frame.
enum NumHit {
    Handle { item: usize, field: usize, h: (f64, f64), off: (f64, f64), cursor: i32 },
    /// just past a corner of the selected frame: turning
    Turn { item: usize, field: usize, dir: i32 },
    Frame { item: usize, field: usize, off: (f64, f64) },
}

/// A number's frame narrower or lower than this on screen (px) has no middle handles.
const SMALL_FRAME: f64 = 30.0;

/// Past a corner of the selected frame up to this distance (px), the pointer turns the number.
const TURN_ZONE: f64 = 22.0;

/// The turn pointer's direction for a corner at (dx, dy) from the frame's center (view px,
/// y down): 0 = east, 1 = south-east … in 45° steps clockwise.
fn turn_dir(dx: f64, dy: f64) -> i32 {
    ((dy.atan2(dx).to_degrees() / 45.0).round() as i32).rem_euclid(8)
}

/// The pointer over the sheet (`num-cursor`). macOS: the turn pointer is set natively (see
/// `macos_open::rotate_cursor`) – again on every move, as AppKit may put its own back.
fn set_num_cursor(ui: &AppWindow, c: i32) {
    let old = ui.get_num_cursor();
    if old != c {
        ui.set_num_cursor(c);
    }
    #[cfg(target_os = "macos")]
    if c >= 6 {
        crate::macos_open::rotate_cursor(Some((c - 6) as usize));
    } else if old >= 6 {
        crate::macos_open::rotate_cursor(None);
    }
}

/// The number turned to `rot` degrees (counter-clockwise, kept in −180 … 180) around the middle
/// of its frame: the frame's center stays where it was.
fn turned(f0: &imprimo_core::settings::NumberField, rot: f64, w: f64) -> imprimo_core::settings::NumberField {
    let mut a = (rot + 180.0).rem_euclid(360.0) - 180.0;
    if a <= -180.0 {
        a = 180.0;
    }
    let mut f = f0.clone();
    f.rot = (a * 100.0).round() / 100.0;
    let r = f0.frame_rect(w);
    let (mu, mv) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
    let center = |g: &imprimo_core::settings::NumberField| {
        let t = g.text_matrix(w, 0.0);
        (t[0] * mu + t[2] * mv + t[4], t[1] * mu + t[3] * mv + t[5])
    };
    let (a, b) = (center(f0), center(&f));
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    f.x = r2(f0.x + to_mm(a.0 - b.0));
    f.y = r2(f0.y - to_mm(a.1 - b.1));
    f
}

const NUM_HANDLES: [(f64, f64); 8] = [(0.0, 0.0), (0.5, 0.0), (1.0, 0.0), (1.0, 0.5), (1.0, 1.0), (0.5, 1.0), (0.0, 1.0), (0.0, 0.5)];

/// A number's color on screen (preview overlay only; the PDF keeps CMYK / the spot color).
fn num_rgb(c: &str, cmyk: &[f64; 4]) -> slint::Color {
    match c {
        "white" => slint::Color::from_rgb_u8(255, 255, 255),
        "cmyk" => {
            let k = 1.0 - cmyk[3] / 100.0;
            let ch = |c: f64| ((1.0 - c / 100.0) * k * 255.0).round() as u8;
            slint::Color::from_rgb_u8(ch(cmyk[0]), ch(cmyk[1]), ch(cmyk[2]))
        }
        "spot" => slint::Color::from_rgb_u8(226, 0, 26),
        _ => slint::Color::from_rgb_u8(0, 0, 0),
    }
}

/// Which row of the list "what stands here" a field has: a column, then the number of the
/// piece, an own text and (addresses only) nothing.
pub(crate) fn field_pick(f: &imprimo_core::settings::NumberField, columns: &[String]) -> i32 {
    let n = columns.len();
    let i = match imprimo_core::data::split(&f.text, columns) {
        Some((_, key, _)) => columns.iter().position(|c| c == key[1..key.len() - 1].trim()).unwrap_or(n),
        None if f.text.is_empty() && f.kind == "link" => n + 2,
        None if f.text.is_empty() => n, // a QR code of the plain number
        None => n + 1,
    };
    i as i32
}

/// A QR code as an image with one pixel per module, with its white edge – shown while it is
/// dragged. Kept, because every move draws the codes of all pieces again.
fn qr_image(text: &str, f: &imprimo_core::settings::NumberField) -> slint::Image {
    thread_local!(static MADE: std::cell::RefCell<HashMap<(String, [u8; 3]), slint::Image>> = Default::default());
    let c = if f.color == "white" { slint::Color::from_rgb_u8(0, 0, 0) } else { num_rgb(&f.color, &f.cmyk) };
    let dark = [c.red(), c.green(), c.blue()];
    let key = (text.to_string(), dark);
    if let Some(img) = MADE.with_borrow(|m| m.get(&key).cloned()) {
        return img;
    }
    let Some(q) = imprimo_core::data::qr(text) else { return Default::default() };
    let n = q.len() + 8;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(n as u32, n as u32);
    for (i, p) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i % n, i / n);
        let on = (4..n - 4).contains(&x) && (4..n - 4).contains(&y) && q[y - 4][x - 4];
        let [r, g, b] = if on { dark } else { [255; 3] };
        *p = slint::Rgb8Pixel { r, g, b };
    }
    let img = slint::Image::from_rgb8(buf);
    MADE.with_borrow_mut(|m| {
        if m.len() > 2000 {
            m.clear();
        }
        m.insert(key, img.clone());
    });
    img
}
