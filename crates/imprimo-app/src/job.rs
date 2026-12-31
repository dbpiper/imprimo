//! Job tabs: several jobs open at once, one of them active.
//!
//! The active job lives in `App` as before. An inactive tab keeps its job as a project
//! snapshot (the same JSON as a `.imprimo` file, absolute paths) plus the PDFs already read,
//! so switching back does not read them from disk again. Later steps move more state from
//! `App` into `Tab` (undo history, page selection, view, preview cache); each one shrinks
//! what the snapshot has to carry.

use super::*;

/// Inactive tabs keep their PDFs in memory until all tabs together pass this (bytes on disk).
const MEMORY_CAP: u64 = 1 << 30;

#[derive(Default)]
pub(super) struct Tab {
    pub name: String,
    pub project: Option<PathBuf>,
    pub dirty: bool,
    /// the job as a project; None while the tab is active (its state is in `App`)
    pub snapshot: Option<serde_json::Value>,
    /// workflow tab (Impose / Finish / Output) the job was left on
    pub step: i32,
    /// PDFs already read (canonical path → document); empty after a memory drop
    pub docs: HashMap<String, Arc<Document>>,
    pub bytes: u64,
    pub used: u64,
}

/// The active job, taken out of `App` before another one replaces it.
struct Stash {
    snapshot: serde_json::Value,
    docs: HashMap<String, Arc<Document>>,
    gang_file: Option<PathBuf>,
    step: i32,
}

pub(super) fn canon(p: &str) -> String {
    std::fs::canonicalize(p).map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_string())
}

fn bytes_of(docs: &HashMap<String, Arc<Document>>) -> u64 {
    docs.keys().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum()
}

impl App {
    /// A PDF for the open job: one this tab read before, or from disk.
    pub(super) fn pdf(&self, path: &str) -> Result<Arc<Document>, ImposeError> {
        if !self.doc_cache.is_empty() {
            if let Some(d) = self.doc_cache.get(path).or_else(|| self.doc_cache.get(&canon(path))) {
                return Ok(d.clone());
            }
        }
        open_pdf(path).map(Arc::new)
    }

    fn job_docs(&self) -> HashMap<String, Arc<Document>> {
        let mut m = HashMap::new();
        for j in self.jobs.iter().filter(|j| !j.main) {
            m.insert(canon(&j.path), j.doc.clone());
        }
        for e in &self.layers {
            m.insert(canon(&e.layer.path), e.doc.clone());
        }
        for (p, d) in self.extra_paths.iter().zip(&self.extra_docs) {
            m.insert(canon(p), d.clone());
        }
        if let (Some(p), Some(b)) = (&self.path, &self.base) {
            m.insert(canon(p), b.clone());
        }
        m
    }

    fn stash(&self, ui: &AppWindow) -> Option<Stash> {
        self.src.as_ref()?;
        let dir = self.project.as_ref().and_then(|p| p.parent()).map(|d| d.to_path_buf()).unwrap_or_default();
        let mut snapshot = self.project_json(ui, &dir, &|p| p.to_string())?;
        if let Some(im) = &self.images {
            snapshot["images"]["temp"] = im.file.to_string_lossy().into_owned().into();
        }
        Some(Stash {
            snapshot,
            docs: self.job_docs(),
            gang_file: self.gang.as_ref().map(|g| g.path.clone()),
            step: ui.get_tab(),
        })
    }

    fn put_away(&mut self, i: usize, st: Stash) {
        if let Some(f) = &st.gang_file {
            let _ = std::fs::remove_file(f);
        }
        self.tab_clock += 1;
        let t = &mut self.tabs[i];
        t.bytes = bytes_of(&st.docs);
        t.docs = st.docs;
        t.snapshot = Some(st.snapshot);
        t.step = st.step;
        t.used = self.tab_clock;
    }

    fn base_changed(&self, old: &Option<Arc<Document>>) -> bool {
        match (old, &self.base) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            (None, Some(_)) => true,
            _ => false,
        }
    }

    fn fresh_history(&mut self, ui: &AppWindow) {
        self.history.clear();
        self.hist_idx = 0;
        self.restoring = false;
        ui.set_can_undo(false);
        ui.set_can_redo(false);
    }

    /// Opens a PDF or project (`open` does it) in a new tab when a job is open already.
    /// Nothing changes when the opening fails or is cancelled.
    pub fn open_in_tab(&mut self, ui: &AppWindow, open: impl FnOnce(&mut App)) -> bool {
        let st = self.stash(ui);
        let old = self.base.clone();
        self.tabs_hold = st.is_some();
        open(self);
        self.tabs_hold = false;
        if !self.base_changed(&old) {
            return false;
        }
        if let Some(st) = st {
            if self.tabs.is_empty() {
                self.tabs.push(Tab::default());
                self.active_tab = 0;
            }
            let prev = self.active_tab;
            self.put_away(prev, st);
            self.tabs.push(Tab::default());
            self.active_tab = self.tabs.len() - 1;
            self.fresh_history(ui);
        }
        self.sync_tabs(ui);
        self.limit_memory();
        true
    }

    /// Loads tab `i` into `App` (the active job is replaced, not kept). False when it could
    /// not be loaded (its PDF is gone and was not found) – then nothing changed.
    fn restore(&mut self, ui: &AppWindow, i: usize) -> bool {
        let Some(snap) = self.tabs[i].snapshot.clone() else { return false };
        let project = self.tabs[i].project.clone();
        let dir = project.as_ref().and_then(|p| p.parent()).map(|d| d.to_path_buf()).unwrap_or_default();
        let old = self.base.clone();
        self.doc_cache = std::mem::take(&mut self.tabs[i].docs);
        self.quiet_open = true;
        self.tabs_hold = true;
        self.load_project(ui, &snap, &dir, project.clone());
        self.quiet_open = false;
        let ok = self.base_changed(&old);
        let docs = std::mem::take(&mut self.doc_cache);
        if !ok {
            self.tabs_hold = false;
            self.tabs[i].docs = docs;
            return false;
        }
        let t = &mut self.tabs[i];
        t.snapshot = None;
        t.docs.clear();
        t.bytes = 0;
        let (dirty, step) = (t.dirty, t.step);
        self.project = project;
        ui.set_tab(step);
        self.fresh_history(ui);
        self.set_dirty(ui, dirty);
        self.tabs_hold = false;
        true
    }

    pub fn tab_select(&mut self, ui: &AppWindow, i: usize) {
        if i == self.active_tab || i >= self.tabs.len() {
            return;
        }
        let Some(st) = self.stash(ui) else { return };
        // its PDF is gone: once found on the card, the tab is selected again
        self.src_retry = Some(Box::new(move |a, ui| a.tab_select(ui, i)));
        let ok = self.restore(ui, i);
        self.src_retry = None;
        if !ok {
            return;
        }
        let prev = self.active_tab;
        self.put_away(prev, st);
        self.active_tab = i;
        self.sync_tabs(ui);
        self.limit_memory();
    }

    /// ✕ on a tab: asks first when its job is not saved.
    pub fn tab_close(&mut self, ui: &AppWindow, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        if i != self.active_tab {
            if !self.tabs[i].dirty {
                self.tabs.remove(i);
                if self.active_tab > i {
                    self.active_tab -= 1;
                }
                self.sync_tabs(ui);
                return;
            }
            // show the job the question is about
            self.tab_select(ui, i);
            if self.active_tab != i {
                return;
            }
        }
        self.may_close_job(ui, "tab_close_unsaved", move |a, ui| a.tab_close_now(ui, i));
    }

    /// Closes the active tab `i` (the question was answered).
    fn tab_close_now(&mut self, ui: &AppWindow, i: usize) {
        if i != self.active_tab || i >= self.tabs.len().max(1) {
            return;
        }
        self.cleanup();
        self.gang = None;
        if self.tabs.len() <= 1 {
            self.tabs.clear();
            self.active_tab = 0;
            self.clear_job(ui);
            return;
        }
        let next = if i + 1 < self.tabs.len() { i + 1 } else { i - 1 };
        if !self.restore(ui, next) {
            // the neighbour could not be loaded: the closed job still goes away
            self.tabs.remove(i);
            self.active_tab = 0;
            if !self.tabs.is_empty() && !self.restore(ui, 0) {
                self.tabs.clear();
                self.clear_job(ui);
            }
            self.sync_tabs(ui);
            return;
        }
        self.tabs.remove(i);
        self.active_tab = if next > i { next - 1 } else { next };
        self.sync_tabs(ui);
    }

    /// + on the tab row: a PDF or a project in a new tab.
    pub fn tab_new(&mut self, ui: &AppWindow) {
        let Some(p) = crate::dialogs::file(|d| d
            .set_title(t("tab_open_title"))
            .set_directory(&self.last_dir)
            .add_filter(t("tab_open_filter"), &["pdf", "PDF", "jpg", "JPG", "jpeg", "JPEG", "png", "PNG", "imprimo"])
            .pick_file())
        else {
            return;
        };
        let p = p.to_string_lossy().into_owned();
        self.open_in_tab(ui, |a| a.open_any(ui, &p));
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab
    pub fn tab_step(&mut self, ui: &AppWindow, d: i32) {
        let n = self.tabs.len() as i32;
        if n > 1 {
            let i = (self.active_tab as i32 + d).rem_euclid(n) as usize;
            self.tab_select(ui, i);
        }
    }

    /// Whether closing Imprimo has to ask first (unsaved jobs, a PDF being saved).
    pub fn quit_asks(&self) -> bool {
        let ask_new = self.store.bool("ask_close", true);
        let needs = |dirty: bool, project: bool| dirty && (project || ask_new);
        self.exporting()
            || needs(self.dirty, self.project.is_some())
            || self.tabs.iter().enumerate().any(|(i, t)| i != self.active_tab && needs(t.dirty, t.project.is_some()))
    }

    /// Before Imprimo closes: one question for all unsaved jobs; `then` runs when Imprimo
    /// may close (at once when nothing has to be asked).
    pub fn may_quit(&mut self, ui: &AppWindow, then: impl FnOnce(&mut App, &AppWindow) + 'static) {
        if self.exporting() {
            // the file being written would stay half done
            crate::dialogs::warn(&t("export_wait"));
            return;
        }
        let ask_new = self.store.bool("ask_close", true);
        let needs = |dirty: bool, project: bool| dirty && (project || ask_new);
        let mut list: Vec<usize> = vec![];
        for (i, t) in self.tabs.iter().enumerate() {
            let (dirty, project) = if i == self.active_tab { (self.dirty, self.project.is_some()) } else { (t.dirty, t.project.is_some()) };
            if needs(dirty, project) {
                list.push(i);
            }
        }
        if list.len() <= 1 {
            if let Some(&i) = list.first() {
                self.tab_select(ui, i);
            }
            self.may_close_job(ui, "close_unsaved", then);
            return;
        }
        let names: Vec<String> = list.iter().map(|&i| format!("• {}", self.tabs[i].name)).collect();
        let uw = ui.as_weak();
        crate::dialogs::three(&tf("quit_unsaved_many", &[("names", &names.join("\n"))]), &t("close_save_all"), &t("close_discard"), &t("cancel"), move |c| {
            let Some(ui) = uw.upgrade() else { return };
            with_app(|a| match c {
                1 => {
                    for i in list {
                        a.tab_select(&ui, i);
                        if a.active_tab != i || !a.save_project(&ui, a.project.is_none()) {
                            return;
                        }
                    }
                    then(a, &ui);
                }
                2 => then(a, &ui),
                _ => {}
            });
        });
    }

    /// No job open (the last tab was closed).
    fn clear_job(&mut self, ui: &AppWindow) {
        self.src = None;
        self.base = None;
        self.path = None;
        self.images = None;
        self.extra_docs.clear();
        self.extra_paths.clear();
        self.edits = None;
        self.page_sel.clear();
        self.profile = None;
        self.main_findings = None;
        self.findings = None;
        self.infos = None;
        self.infos_key = None;
        self.layers.clear();
        self.reset_jobs();
        self.gang_active = false;
        self.crease_key = None;
        self.crease_detected = None;
        self.plan = None;
        self.project = None;
        self.side_idx = 0;
        self.sent.clear();
        self.shown = None;
        self.thumbs.clear();
        self.thumbs_model.set_vec(vec![]);
        self.pages.clear();
        self.pages_model.set_vec(vec![]);
        self.pages_for = None;
        self.sides.clear();
        self.sides_model.set_vec(vec![]);
        self.sides_for = None;
        if let Some(p) = &self.preview {
            p.send(Request::Clear);
        }
        ui.set_preview(Default::default());
        ui.set_file_lines(model(vec![]));
        ui.set_pages_edited(false);
        ui.set_page_sel_count(0);
        self.fresh_history(ui);
        self.rebuild_layer_rows(ui);
        self.rebuild_job_rows(ui);
        self.set_dirty(ui, false);
        self.refresh(ui);
        self.sync_tabs(ui);
    }

    /// The tab row: the active tab follows the open job (name, unsaved dot).
    pub(super) fn sync_tabs(&mut self, ui: &AppWindow) {
        if self.tabs_hold {
            return;
        }
        if self.src.is_some() {
            if self.tabs.is_empty() {
                self.tabs.push(Tab::default());
                self.active_tab = 0;
            }
            let name = match (&self.project, &self.path) {
                (Some(p), _) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                (None, Some(p)) => basename(p),
                _ => String::new(),
            };
            let a = self.active_tab;
            let t = &mut self.tabs[a];
            t.name = name;
            t.dirty = self.dirty;
            t.project = self.project.clone();
        }
        let rows: Vec<crate::JobTab> =
            self.tabs.iter().enumerate().map(|(i, t)| crate::JobTab { name: ss(&t.name), dirty: t.dirty, active: i == self.active_tab }).collect();
        if ui.get_job_tabs().row_count() != rows.len() || rows.iter().enumerate().any(|(i, r)| ui.get_job_tabs().row_data(i).as_ref() != Some(r)) {
            ui.set_job_tabs(model(rows));
        }
        ui.set_job_tab_active(self.active_tab as i32);
    }

    /// Inactive tabs give up their PDFs, least recently used first, while all tabs together
    /// hold more than `MEMORY_CAP`; such a tab reads them from disk again when opened.
    fn limit_memory(&mut self) {
        let active = bytes_of(&self.job_docs());
        loop {
            let total: u64 = active + self.tabs.iter().map(|t| t.bytes).sum::<u64>();
            if total <= MEMORY_CAP {
                break;
            }
            let Some(i) = (0..self.tabs.len()).filter(|&i| i != self.active_tab && !self.tabs[i].docs.is_empty()).min_by_key(|&i| self.tabs[i].used) else { break };
            crate::crash::diag(format!("tabs: {} gives up its PDFs ({} MB in all)", self.tabs[i].name, total >> 20));
            self.tabs[i].docs.clear();
            self.tabs[i].bytes = 0;
        }
    }
}
