//! JPG and PNG pictures: the panel where they get their size and cut, and the job made of
//! them. The pictures become a PDF in the temporary folder (imprimo_core::pictures); a tab
//! and a project keep only the pictures, their size and position.

use super::*;

use imprimo_core::pictures::{self, build, thumbnail, turn, Info, Picture, PictureJob, Pixels};

use crate::{ImgDlg, ImgItem, ImgSize};

/// The pictures of the open job and the PDF made of them.
pub(super) struct Images {
    pub job: PictureJob,
    pub file: PathBuf,
}

/// What `open_file` opens next instead of a PDF.
pub(super) struct NextImages {
    pub job: PictureJob,
    pub doc: Option<Arc<Document>>,
    pub file: Option<PathBuf>,
}

/// The panel while it is open.
pub(super) struct ImgEdit {
    job: PictureJob,
    infos: Vec<Info>,
    thumbs: Vec<Option<Pixels>>,
    small: Vec<slint::Image>,
    cur: usize,
    /// the open job is changed, not a new one made
    change: bool,
    drag: (f64, f64),
    id: u32,
}

/// Text key and size in mm; the panel turns it like the first picture.
const SIZES: [(&str, f64, f64); 6] = [
    ("img_s_photo", 150.0, 100.0),
    ("img_s_card", 90.0, 50.0),
    ("img_s_a6", 148.0, 105.0),
    ("img_s_a5", 210.0, 148.0),
    ("img_s_sticker", 50.0, 50.0),
    ("img_s_square", 100.0, 100.0),
];
const BLEED: f64 = 3.0;
const SIZE_MIN: f64 = 10.0;
const SIZE_MAX: f64 = 1500.0;
/// ppi: sharp from here, usable from here, and what printers ask for
const SHARP: f64 = 250.0;
const USABLE: f64 = 150.0;
const WANTED: f64 = 300.0;

fn next_id() -> u32 {
    static ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn temp_file() -> PathBuf {
    // a new name every time: the preview keeps open documents by their path
    std::env::temp_dir().join(format!("imprimo-image-{}-{}.pdf", std::process::id(), next_id()))
}

fn level(ppi: f64) -> i32 {
    if ppi >= SHARP {
        0
    } else if ppi >= USABLE {
        1
    } else {
        2
    }
}

fn picture(p: &Pixels) -> slint::Image {
    slint::Image::from_rgba8(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&p.data, p.w, p.h))
}

/// Runs `f` when the app is free (a system dialog can be open just now).
fn when_free<F: FnMut(&mut App, &AppWindow) + 'static>(mut f: F) {
    let Some(ui) = crate::main_ui() else { return };
    let mut ran = false;
    with_app(|a| {
        ran = true;
        f(a, &ui);
    });
    if !ran {
        slint::Timer::single_shot(std::time::Duration::from_millis(200), move || when_free(f));
    }
}

/// Formats people try that Imprimo can't read: they get advice instead of silence.
pub fn is_foreign_picture(path: &str) -> bool {
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    ["heic", "heif", "tif", "tiff", "webp", "gif", "bmp", "psd", "svg", "avif"].contains(&ext.as_str())
}

impl ImgEdit {
    /// The other pictures lie like the piece, so that little is cut off.
    fn lay(&mut self, from: usize) {
        for i in from.max(1)..self.job.items.len() {
            let (w, h) = self.infos[i].seen(0);
            self.job.items[i].rot = u8::from(w != h && self.job.w != self.job.h && (w > h) != (self.job.w > self.job.h));
        }
    }

    fn set_size(&mut self, w: f64, h: f64) {
        let was = self.job.w > self.job.h;
        self.job.w = w.clamp(SIZE_MIN, SIZE_MAX);
        self.job.h = h.clamp(SIZE_MIN, SIZE_MAX);
        if was != (self.job.w > self.job.h) {
            self.lay(1);
        }
    }

    /// A size from the list, turned like the first picture.
    fn pick_size(&mut self, w: f64, h: f64) {
        let (pw, ph) = self.infos[0].seen(self.job.items[0].rot);
        if pw != ph && w != h && (pw > ph) != (w > h) { self.set_size(h, w) } else { self.set_size(w, h) }
    }
}

impl App {
    // ------------------------------------------------------------ the panel

    /// Pictures were dropped or chosen: the panel asks for their size.
    pub fn images_ask(&mut self, ui: &AppWindow, paths: Vec<String>) {
        if ui.global::<ImgDlg>().get_open() && self.img.is_some() {
            self.images_add(ui, paths);
            return;
        }
        let num = |k: &str, d: f64| self.store.get(k).and_then(|v| v.as_f64()).unwrap_or(d);
        let job = PictureJob { w: num("img_w", 150.0), h: num("img_h", 100.0), cover: true, bleed: BLEED, items: vec![] };
        self.img = Some(ImgEdit { job, infos: vec![], thumbs: vec![], small: vec![], cur: 0, change: false, drag: (0.0, 0.0), id: next_id() });
        self.images_add(ui, paths);
        let Some(e) = &mut self.img else { return };
        if e.infos.is_empty() {
            self.img = None;
            return;
        }
        let (w, h) = (e.job.w, e.job.h);
        e.pick_size(w, h);
        e.lay(1);
        // a logo without a background is not cut
        e.job.cover = !e.infos.iter().all(|i| i.alpha);
        self.images_open(ui);
    }

    /// The size and cut of the open job's pictures again.
    pub fn images_change(&mut self, ui: &AppWindow) {
        let Some(im) = &self.images else { return };
        let job = im.job.clone();
        let mut infos = vec![];
        for p in &job.items {
            match pictures::read(&p.path).and_then(|d| pictures::info(&d)) {
                Ok(i) => infos.push(i),
                Err(_) => {
                    crate::dialogs::warn(&tf("img_gone", &[("name", &basename(&p.path))]));
                    return;
                }
            }
        }
        let n = infos.len();
        self.img = Some(ImgEdit { job, infos, thumbs: vec![None; n], small: vec![Default::default(); n], cur: 0, change: true, drag: (0.0, 0.0), id: next_id() });
        self.images_load(0);
        self.images_open(ui);
    }

    fn images_open(&mut self, ui: &AppWindow) {
        let g = ui.global::<ImgDlg>();
        g.set_change(self.img.as_ref().is_some_and(|e| e.change));
        g.set_busy(false);
        self.images_show(ui);
        g.set_open(true);
    }

    pub fn images_close(&mut self, ui: &AppWindow) {
        self.img = None;
        ui.global::<ImgDlg>().set_open(false);
    }

    pub fn images_add(&mut self, ui: &AppWindow, paths: Vec<String>) {
        let Some(e) = &mut self.img else { return };
        let from = e.infos.len();
        let mut bad = vec![];
        for p in paths {
            match pictures::read(&p).and_then(|d| pictures::info(&d)) {
                Ok(i) => {
                    e.infos.push(i);
                    e.thumbs.push(None);
                    e.small.push(Default::default());
                    e.job.items.push(Picture::new(&p));
                }
                Err(_) => bad.push(basename(&p)),
            }
        }
        e.lay(from);
        if e.infos.len() > from {
            if from > 0 {
                e.cur = from;
            }
            self.images_load(from);
            self.images_show(ui);
        }
        if !bad.is_empty() {
            crate::dialogs::warn(&tf("img_bad", &[("names", &bad.join("\n"))]));
        }
    }

    /// Decodes the pictures from `from` on in the background, for looking at them.
    fn images_load(&self, from: usize) {
        let Some(e) = &self.img else { return };
        let id = e.id;
        let paths: Vec<String> = e.job.items[from..].iter().map(|p| p.path.clone()).collect();
        std::thread::spawn(move || {
            for path in paths {
                // a broken picture is empty on the screen, never a crash
                let px = std::panic::catch_unwind(|| pictures::read(&path).and_then(|d| thumbnail(&d, 900)).ok()).ok().flatten();
                let Some(px) = px else { continue };
                let _ = slint::invoke_from_event_loop(move || {
                    when_free(move |a, ui| {
                        let Some(e) = a.img.as_mut().filter(|e| e.id == id) else { return };
                        for i in 0..e.job.items.len() {
                            if e.job.items[i].path == path && e.thumbs[i].is_none() {
                                e.small[i] = picture(&pictures::shrink(px.clone(), 150));
                                e.thumbs[i] = Some(px.clone());
                            }
                        }
                        a.images_show(ui);
                    });
                });
            }
        });
    }

    /// Everything in the panel.
    fn images_show(&self, ui: &AppWindow) {
        let Some(e) = &self.img else { return };
        let g = ui.global::<ImgDlg>();
        let pic = &e.job.items[e.cur];
        g.set_picture(e.thumbs[e.cur].as_ref().map(|t| picture(&turn(t, 1, pic.rot))).unwrap_or_default());
        g.set_loading(e.thumbs[e.cur].is_none());
        g.set_many(e.infos.len() > 1);
        g.set_current(e.cur as i32);
        g.set_name(ss(if e.infos.len() > 1 { format!("{}: {}", t("img_count"), e.infos.len()) } else { basename(&pic.path) }));
        let same = |w: f64, h: f64| (e.job.w == w && e.job.h == h) || (e.job.w == h && e.job.h == w);
        g.set_sizes(model(SIZES.iter().map(|(k, w, h)| ImgSize { name: ss(t(k)), text: ss(format!("{w} × {h}")), on: same(*w, *h) }).collect()));
        self.images_place(ui);
    }

    /// Position, size and quality (while the picture is dragged only this changes).
    fn images_place(&self, ui: &AppWindow) {
        let Some(e) = &self.img else { return };
        let g = ui.global::<ImgDlg>();
        let (pic, inf) = (&e.job.items[e.cur], &e.infos[e.cur]);
        let p = e.job.place(pic, inf);
        g.set_w(e.job.w as f32);
        g.set_h(e.job.h as f32);
        g.set_cover(e.job.cover);
        g.set_bleed_on(e.job.bleed > 0.0);
        g.set_bleed(e.job.bleed_used() as f32);
        g.set_px(p.x as f32);
        g.set_py(p.y as f32);
        g.set_pw(p.w as f32);
        g.set_ph(p.h as f32);
        g.set_movable(p.free_x > 0.2 || p.free_y > 0.2);
        let (sw, sh) = inf.seen(0);
        let size = format!("{sw} × {sh} px");
        g.set_info(ss(if e.infos.len() > 1 { format!("{} · {size}", basename(&pic.path)) } else { size }));
        let lv = level(p.ppi);
        g.set_level(lv);
        g.set_quality(ss(t(["img_q_sharp", "img_q_usable", "img_q_bad"][lv as usize])));
        let k = p.ppi / WANTED;
        let (mw, mh) = ((e.job.w * k).floor(), (e.job.h * k).floor());
        let mut text = tf("img_ppi", &[("ppi", &format!("{:.0}", p.ppi))]);
        if lv > 0 && mw >= SIZE_MIN && mh >= SIZE_MIN {
            text += " ";
            text += &tf("img_sharp_to", &[("w", &mw), ("h", &mh)]);
        }
        if lv == 2 {
            text += " ";
            text += &t("img_original");
        }
        g.set_quality_text(ss(text));
        g.set_smaller(ss(if lv == 2 && mw >= 20.0 && mh >= 20.0 { tf("img_smaller", &[("w", &mw), ("h", &mh)]) } else { String::new() }));
        let mut hint = match inf.channels {
            3 => t("img_rgb"),
            _ => String::new(),
        };
        if inf.alpha {
            hint = format!("{} {hint}", t("img_alpha"));
        }
        g.set_hint(ss(hint.trim()));
        if g.get_many() {
            let items: Vec<ImgItem> = (0..e.infos.len()).map(|i| ImgItem { picture: e.small[i].clone(), level: level(e.job.place(&e.job.items[i], &e.infos[i]).ppi) }).collect();
            // only what changed: a new model would throw the row away while it is dragged
            let old = g.get_items();
            if old.row_count() != items.len() || items.iter().enumerate().any(|(i, x)| old.row_data(i).as_ref() != Some(x)) {
                g.set_items(model(items));
            }
        }
    }

    // ------------------------------------------------------------ what the user does there

    pub fn images_size(&mut self, ui: &AppWindow, i: usize) {
        let (Some(e), Some((_, w, h))) = (&mut self.img, SIZES.get(i)) else { return };
        e.pick_size(*w, *h);
        self.images_show(ui);
    }

    pub fn images_own_size(&mut self, ui: &AppWindow, w: f64, h: f64) {
        if let Some(e) = &mut self.img {
            e.set_size(w, h);
        }
        self.images_show(ui);
    }

    /// As big as the picture allows for a sharp print.
    pub fn images_smaller(&mut self, ui: &AppWindow) {
        if let Some(e) = &mut self.img {
            let k = e.job.place(&e.job.items[e.cur], &e.infos[e.cur]).ppi / WANTED;
            e.set_size((e.job.w * k).floor(), (e.job.h * k).floor());
        }
        self.images_show(ui);
    }

    pub fn images_fit(&mut self, ui: &AppWindow, cover: bool, bleed: bool) {
        if let Some(e) = &mut self.img {
            e.job.cover = cover;
            e.job.bleed = if bleed { BLEED } else { 0.0 };
        }
        self.images_place(ui);
    }

    pub fn images_select(&mut self, ui: &AppWindow, i: usize) {
        if let Some(e) = self.img.as_mut().filter(|e| i < e.infos.len()) {
            e.cur = i;
        }
        self.images_show(ui);
    }

    /// A quarter turn; the only picture turns its piece with it.
    pub fn images_turn(&mut self, ui: &AppWindow) {
        if let Some(e) = &mut self.img {
            let alone = e.infos.len() == 1;
            let p = &mut e.job.items[e.cur];
            p.rot = (p.rot + 1) % 4;
            (p.ox, p.oy) = (-p.oy, p.ox); // the same part stays
            if alone {
                e.set_size(e.job.h, e.job.w);
            }
        }
        self.images_show(ui);
    }

    pub fn images_center(&mut self, ui: &AppWindow) {
        if let Some(e) = &mut self.img {
            (e.job.items[e.cur].ox, e.job.items[e.cur].oy) = (0.0, 0.0);
        }
        self.images_place(ui);
    }

    pub fn images_remove(&mut self, ui: &AppWindow) {
        if let Some(e) = self.img.as_mut().filter(|e| e.infos.len() > 1) {
            let i = e.cur;
            e.job.items.remove(i);
            e.infos.remove(i);
            e.thumbs.remove(i);
            e.small.remove(i);
            e.cur = i.min(e.infos.len() - 1);
        }
        self.images_show(ui);
    }

    /// The picture is dragged: `dx`, `dy` in mm since the press (`start`).
    pub fn images_drag(&mut self, ui: &AppWindow, start: bool, dx: f64, dy: f64) {
        if let Some(e) = &mut self.img {
            let place = e.job.place(&e.job.items[e.cur], &e.infos[e.cur]);
            let p = &mut e.job.items[e.cur];
            if start {
                e.drag = (p.ox, p.oy);
                return;
            }
            if place.free_x > 0.0 {
                p.ox = (e.drag.0 + dx / place.free_x).clamp(-1.0, 1.0);
            }
            if place.free_y > 0.0 {
                p.oy = (e.drag.1 + dy / place.free_y).clamp(-1.0, 1.0);
            }
        }
        self.images_place(ui);
    }

    /// The PDF is made in the background, then it goes on the sheet.
    pub fn images_done(&mut self, ui: &AppWindow) {
        let g = ui.global::<ImgDlg>();
        let Some(e) = &self.img else { return };
        if g.get_busy() {
            return;
        }
        g.set_busy(true);
        let (job, change, id) = (e.job.clone(), e.change, e.id);
        self.store.set("img_w", job.w);
        self.store.set("img_h", job.h);
        std::thread::spawn(move || {
            let made = std::panic::catch_unwind(|| {
                let mut doc = build(&job)?;
                let file = temp_file();
                doc.save(&file).map_err(|e| e.to_string())?;
                Ok::<_, String>((Arc::new(doc), file))
            })
            .unwrap_or_else(|_| Err("JPG, PNG".into()));
            let _ = slint::invoke_from_event_loop(move || {
                when_free(move |a, ui| {
                    if a.img.as_ref().is_none_or(|e| e.id != id) {
                        // closed in the meantime
                        if let Ok((_, f)) = &made {
                            let _ = std::fs::remove_file(f);
                        }
                        return;
                    }
                    match &made {
                        Err(e) => {
                            ui.global::<ImgDlg>().set_busy(false);
                            crate::dialogs::error(&tf("img_bad", &[("names", e)]));
                        }
                        Ok((doc, file)) => {
                            a.images_close(ui);
                            a.image_files.push(file.clone());
                            if change {
                                a.images_replace(ui, job.clone(), doc.clone(), file.clone());
                                return;
                            }
                            let first = job.items[0].path.clone();
                            a.next_images = Some(NextImages { job: job.clone(), doc: Some(doc.clone()), file: Some(file.clone()) });
                            a.open_in_tab(ui, |a| a.open_file(ui, &first));
                            a.next_images = None;
                        }
                    }
                });
            });
        });
    }

    /// Changed size or cut: the settings of the job stay.
    fn images_replace(&mut self, ui: &AppWindow, job: PictureJob, doc: Arc<Document>, file: PathBuf) {
        let same_pages = self.base.as_ref().is_some_and(|b| page_ids(b).len() == page_ids(&doc).len());
        self.path = Some(job.items[0].path.clone());
        self.images = Some(Images { job, file });
        self.base = Some(doc.clone());
        self.src = Some(doc);
        if self.edits.is_some() && same_pages {
            self.apply_edits(ui);
        } else {
            // other pages than the edits were made for
            self.edits = None;
            self.extra_docs.clear();
            self.extra_paths.clear();
            self.after_source_change(ui);
        }
        self.set_dirty(ui, true);
    }

    // ------------------------------------------------------------ opening and projects

    /// The PDF of the pictures `open_file` was asked to open.
    pub(super) fn images_pdf(&mut self, path: &str, next: &mut NextImages) -> Result<Arc<Document>, ImposeError> {
        let cached = self.doc_cache.get(path).or_else(|| self.doc_cache.get(&job::canon(path))).cloned();
        let doc = match next.doc.take().or(cached) {
            Some(d) => d,
            None => Arc::new(build(&next.job).map_err(|e| ImposeError(tf("img_bad", &[("names", &e)])))?),
        };
        if !next.file.as_ref().is_some_and(|f| f.is_file()) {
            let file = temp_file();
            (*doc).clone().save(&file).map_err(|e| ImposeError(e.to_string()))?;
            self.image_files.push(file.clone());
            next.file = Some(file);
        }
        Ok(doc)
    }

    /// The pictures for a project file (and with `temp` for a tab: the PDF is kept).
    pub(super) fn images_json(&self, file: &dyn Fn(&str) -> serde_json::Value) -> serde_json::Value {
        let Some(im) = &self.images else { return serde_json::Value::Null };
        let j = &im.job;
        let items: Vec<_> = j.items.iter().map(|p| serde_json::json!({ "file": file(&p.path), "ox": p.ox, "oy": p.oy, "rot": p.rot })).collect();
        serde_json::json!({ "w": j.w, "h": j.h, "cover": j.cover, "bleed": j.bleed, "items": items })
    }

    /// The pictures of a project; `find` looks for a file that moved, the first one is `src`.
    pub(super) fn images_from_json(&self, v: &serde_json::Value, src: &str, find: &dyn Fn(&serde_json::Value) -> Option<String>, skipped: &mut Vec<String>) -> Option<NextImages> {
        let num = |v: &serde_json::Value, k: &str, d: f64| v.get(k).and_then(|x| x.as_f64()).filter(|x| x.is_finite()).unwrap_or(d);
        let file = v.get("temp").and_then(|t| t.as_str()).map(PathBuf::from).filter(|f| f.is_file());
        let mut items = vec![];
        for (i, it) in v.get("items")?.as_array()?.iter().enumerate() {
            let f = it.get("file").cloned().unwrap_or_default();
            let raw = f.get("path").and_then(|p| p.as_str()).unwrap_or("").to_string();
            let path = if i == 0 { Some(src.to_string()) } else if file.is_some() { Some(raw.clone()) } else { find(&f) };
            match path {
                Some(path) => items.push(Picture { path, ox: num(it, "ox", 0.0), oy: num(it, "oy", 0.0), rot: num(it, "rot", 0.0) as u8 % 4 }),
                None => skipped.push(basename(&raw)),
            }
        }
        let size = |k: &str, d: f64| num(v, k, d).clamp(SIZE_MIN, SIZE_MAX);
        let job = PictureJob { w: size("w", 150.0), h: size("h", 100.0), cover: v.get("cover").and_then(|c| c.as_bool()).unwrap_or(true), bleed: num(v, "bleed", BLEED).clamp(0.0, 50.0), items };
        (!job.items.is_empty()).then_some(NextImages { job, doc: None, file })
    }

    /// The PDFs made of pictures (Imprimo closes).
    pub fn images_forget(&mut self) {
        for f in self.image_files.drain(..) {
            let _ = std::fs::remove_file(f);
        }
    }
}
