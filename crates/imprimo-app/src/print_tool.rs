//! Printing from Imprimo: the Print panel, and the helper that puts the back on the front.
//!
//! A run is made in one go, or in two when the person turns the paper: first the fronts,
//! then the backs. Everything after the system's print window happens without the app being
//! borrowed (the window runs its own event loop).

use super::*;

use imprimo_core::backfix::{part_of, Seen, EDGE};

use crate::print::{self, Job};

#[derive(Clone)]
enum What {
    /// these sheets of the job (from 1)
    Sheets(Vec<usize>),
    /// the sheet with crosses in this size (mm)
    Crosses(f64, f64),
}

#[derive(Clone)]
struct Run {
    what: What,
    by_hand: bool,
    fit: bool,
    two_sided: bool,
    short_edge: bool,
    printer: String,
    copies: i32,
}

/// "450 × 320 mm"
fn size_mm(w: f64, h: f64) -> String {
    let n = |v: f64| num((v * 10.0).round() / 10.0);
    format!("{} × {} mm", n(w), n(h))
}

fn svg(body: &str, vb: (f64, f64, f64, f64), px: f64) -> slint::Image {
    let k = px / vb.2.max(vb.3);
    let s = format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{} {} {} {}\" width=\"{}\" height=\"{}\">{body}</svg>", vb.0, vb.1, vb.2, vb.3, vb.2 * k, vb.3 * k);
    slint::Image::load_from_svg_data(s.as_bytes()).unwrap_or_default()
}

fn cross(x: f64, y: f64, k: f64, color: &str, w: f64) -> String {
    format!(
        "<g stroke=\"{color}\" stroke-width=\"{w}\" fill=\"none\"><circle cx=\"{x}\" cy=\"{y}\" r=\"{}\"/><path d=\"M{} {y}H{}M{x} {}V{}\"/></g>",
        3.0 * k,
        x - 6.0 * k,
        x + 6.0 * k,
        y - 6.0 * k,
        y + 6.0 * k
    )
}

/// A cross as it is seen on the paper: the front black, the back violet; 1 square = 1 mm.
fn cross_picture(x: f64, up: f64) -> slint::Image {
    let mut b = String::from("<rect x=\"-8\" y=\"-8\" width=\"16\" height=\"16\" fill=\"#f6f5f1\"/>");
    for i in -7..=7 {
        b += &format!("<path d=\"M{i} -8V8M-8 {i}H8\" stroke=\"{}\" stroke-width=\"0.05\"/>", if i % 5 == 0 { "#bdb9ad" } else { "#dedbd2" });
    }
    b += &cross(0.0, 0.0, 1.0, "#333333", 0.14);
    b += &cross(x, -up, 1.0, "#7a3fe0", 0.2);
    svg(&b, (-8.0, -8.0, 16.0, 16.0), 560.0)
}

fn temp_pdf() -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!("imprimo-print-{}-{}.pdf", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

impl App {
    /// The sheets picked in the panel; empty when the typed numbers make no sense.
    fn print_sheets(&self, ui: &AppWindow) -> Vec<usize> {
        let Some(p) = &self.plan else { return vec![] };
        let g = ui.global::<crate::PrintDlg>();
        match g.get_what() {
            0 => p.sides.get(self.side_idx).map(|s| vec![s.sheet_no]).unwrap_or_default(),
            1 => (1..=p.n_sheets).collect(),
            _ => {
                let text = g.get_range().to_string();
                if text.trim().is_empty() {
                    return vec![];
                }
                let mut v: Vec<usize> = parse_range(&text, p.n_sheets).unwrap_or_default().iter().map(|i| i + 1).collect();
                v.sort();
                v.dedup();
                v
            }
        }
    }

    pub fn show_print(&mut self, ui: &AppWindow) {
        let Some(p) = self.plan.clone() else { return };
        if self.exporting() {
            return;
        }
        let g = ui.global::<crate::PrintDlg>();
        let (w, h) = (to_mm(p.sheet_w), to_mm(p.sheet_h));
        let two = p.sides.iter().any(|s| s.is_back);
        g.set_two_sided(two);
        g.set_by_hand(self.store.bool("print_by_hand", false));
        g.set_short_edge(self.read_settings(ui).duplex_flip == "short");
        g.set_what(0);
        g.set_fit(false);
        g.set_sheets(p.n_sheets as i32);
        if g.get_range().is_empty() {
            g.set_range(ss(if p.n_sheets > 1 { "1-2" } else { "1" }));
        }
        g.set_size(ss(size_mm(w, h)));
        g.set_layers(self.layers.iter().any(|e| e.layer.kind != "crease"));
        self.list_printers(ui);
        // the sheet, drawn simply: where the pieces are
        let mut b = format!("<rect width=\"{}\" height=\"{}\" fill=\"#ffffff\"/>", p.sheet_w, p.sheet_h);
        if let Some(s) = p.sides.get(self.side_idx) {
            for it in &s.items {
                let c = it.trim;
                b += &format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#d9d8ff\" stroke=\"#8f8dff\" stroke-width=\"2\"/>", c[0], p.sheet_h - c[3], c[2] - c[0], c[3] - c[1]);
            }
        }
        g.set_picture(svg(&b, (0.0, 0.0, p.sheet_w, p.sheet_h), 600.0));
        self.print_count(ui);
        g.set_open(true);
    }

    /// Linux: the printers are in Imprimo's panel, there is no system window.
    fn list_printers(&self, ui: &AppWindow) {
        let g = ui.global::<crate::PrintDlg>();
        g.set_system_window(print::SYSTEM_WINDOW);
        if !print::SYSTEM_WINDOW {
            let (list, i) = print::printers();
            g.set_printer(i as i32);
            g.set_printers(model(list.into_iter().map(ss).collect()));
        }
    }

    pub fn print_count(&self, ui: &AppWindow) {
        let g = ui.global::<crate::PrintDlg>();
        let v = self.print_sheets(ui);
        let sides = self.plan.as_ref().map(|p| part_of(p, &v, None).sides.len()).unwrap_or(0);
        g.set_ready(sides > 0);
        g.set_count(ss(if sides > 0 { tf("print_count", &[("n", &v.len()), ("s", &sides)]) } else { tf("print_range_bad", &[("n", &g.get_sheets())]) }));
    }

    fn run_of(&mut self, ui: &AppWindow, what: What, two_sided: bool, fit: bool, by_hand: bool) -> Run {
        let g = ui.global::<crate::PrintDlg>();
        self.store.set("print_by_hand", by_hand);
        Run {
            what,
            by_hand: by_hand && two_sided,
            fit,
            two_sided,
            short_edge: self.read_settings(ui).duplex_flip == "short",
            printer: g.get_printers().row_data(g.get_printer().max(0) as usize).unwrap_or_default().to_string(),
            copies: g.get_copies().max(1),
        }
    }

    /// The button of the Print panel.
    pub fn print_go(&mut self, ui: &AppWindow) {
        let g = ui.global::<crate::PrintDlg>();
        let v = self.print_sheets(ui);
        let Some(p) = &self.plan else { return };
        // a sheet can have only a front (the last one of an odd job)
        let two = part_of(p, &v, Some(true)).sides.len() > 0;
        if v.is_empty() {
            return;
        }
        let run = self.run_of(ui, What::Sheets(v), two, g.get_fit(), g.get_by_hand());
        g.set_open(false);
        self.print_pass(ui, run, false);
    }

    /// Makes the PDF of one pass and hands it over; `backs` = the second pass by hand.
    fn print_pass(&mut self, ui: &AppWindow, run: Run, backs: bool) {
        let side = if run.by_hand { Some(backs) } else { None };
        let path = temp_pdf();
        let sheets = match &run.what {
            What::Crosses(w, h) => {
                let mut doc = imprimo_core::render::calibration_doc(&self.read_settings(ui), mm(*w), mm(*h));
                if let Some(back) = side {
                    doc.delete_pages(&[if back { 1 } else { 2 }]);
                }
                let r = doc.save(&path).map(|_| ()).map_err(|e| e.to_string());
                let size = (*w, *h);
                // after this callback: the app must not be borrowed under the print window
                slint::Timer::single_shot(std::time::Duration::ZERO, move || hand_over(run, backs, path, size, "Imprimo".into(), r));
                return;
            }
            What::Sheets(v) => v.clone(),
        };
        if self.exporting() {
            return;
        }
        let (Some(plan), Some(src_path)) = (self.plan.clone(), self.path.clone()) else { return };
        let plan = part_of(&plan, &sheets, side);
        let size = (to_mm(plan.sheet_w), to_mm(plan.sheet_h));
        let mut s = self.read_settings(ui);
        s.text_to_curves = false; // only for files that go to a print shop
        let (src, infos) = if self.gang_active {
            let Some(g) = self.gang.as_ref() else { return };
            (g.doc.clone(), g.infos.clone())
        } else {
            let (Some(d), Some(i)) = (self.imposed_doc(), self.infos.clone()) else { return };
            (d, i)
        };
        let prof = self.profile.clone().unwrap_or_default();
        let name = basename(&src_path);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.export_cancel = Some(cancel.clone());
        let g = ui.global::<crate::ExportDlg>();
        g.set_done(false);
        g.set_running(true);
        g.set_fraction(0.0);
        g.set_file(ss(&name));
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
        std::thread::spawn(move || {
            let (wp, stop) = (w.clone(), cancel.clone());
            let shown = std::cell::Cell::new(usize::MAX);
            let progress = move |p: &imprimo_core::export::Progress| -> bool {
                let pct = (p.fraction * 100.0) as usize;
                if shown.replace(pct) != pct {
                    let (w, f) = (wp.clone(), p.fraction as f32);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.global::<crate::ExportDlg>().set_fraction(f);
                        }
                    });
                }
                !stop.load(std::sync::atomic::Ordering::Relaxed)
            };
            let want = ExportWants { print: true, layers: false, combined: false, dummy: false };
            let out = path.to_string_lossy().into_owned();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| export_outputs(&src, &infos, &prof, &plan, &s, &[], &out, &want, &name, &progress)));
            let res = match res {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("export".to_string()),
            };
            let cancelled = cancel.load(std::sync::atomic::Ordering::Relaxed);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = w.upgrade() else { return };
                let g = ui.global::<crate::ExportDlg>();
                g.set_running(false);
                g.set_open(false);
                with_app(|a| a.export_cancel = None);
                if cancelled {
                    let _ = std::fs::remove_file(&path);
                    return;
                }
                hand_over(run, backs, path, size, name, res);
            });
        });
    }

    // ------------------------------------------------------------ the back on the front

    /// The sheet sizes of the helper in mm, the job's own first.
    fn cross_sizes(&self, ui: &AppWindow) -> Vec<(String, f64, f64)> {
        let s = self.read_settings(ui);
        let (w, h) = self.plan.as_ref().map(|p| (to_mm(p.sheet_w), to_mm(p.sheet_h))).unwrap_or((s.sheet_w, s.sheet_h));
        let mut v = vec![(tf("fixb_size_job", &[("size", &size_mm(w, h))]), w, h)];
        for (name, a, b) in SHEET_PRESETS {
            // lying the same way as the job's sheet
            let (a, b) = if w > h { (b.max(a), a.min(b)) } else { (a.min(b), b.max(a)) };
            if (a - w).abs() > 0.5 || (b - h).abs() > 0.5 {
                v.push((name.to_string(), a, b));
            }
        }
        v
    }

    fn cross_size(&self, ui: &AppWindow) -> (f64, f64) {
        let v = self.cross_sizes(ui);
        let i = (ui.global::<crate::BackDlg>().get_size().max(0) as usize).min(v.len() - 1);
        (v[i].1, v[i].2)
    }

    pub fn show_back(&mut self, ui: &AppWindow) {
        let g = ui.global::<crate::BackDlg>();
        g.set_sizes(model(self.cross_sizes(ui).into_iter().map(|v| ss(v.0)).collect()));
        g.set_size(0);
        g.set_step(1);
        g.set_by_hand(self.store.bool("print_by_hand", false));
        self.list_printers(ui);
        self.back_size(ui);
        g.set_open(true);
    }

    pub fn back_size(&self, ui: &AppWindow) {
        let g = ui.global::<crate::BackDlg>();
        let (w, h) = self.cross_size(ui);
        let mut b = format!("<rect width=\"{w}\" height=\"{h}\" fill=\"#ffffff\"/>");
        for (x, y) in [(w / 2.0, h / 2.0), (w / 2.0, EDGE), (w / 2.0, h - EDGE), (EDGE, h / 2.0), (w - EDGE, h / 2.0)] {
            b += &cross(x, y, 1.6, "#222222", 1.2);
        }
        g.set_picture(svg(&b, (0.0, 0.0, w, h), 600.0));
        g.set_info(ss(size_mm(w, h)));
    }

    /// Step 2: nothing measured yet.
    pub fn back_measure(&self, ui: &AppWindow) {
        let g = ui.global::<crate::BackDlg>();
        g.set_x(0.0);
        g.set_l(0.0);
        g.set_r(0.0);
        g.set_step(2);
        self.back_draw(ui);
        g.set_open(true);
    }

    fn back_seen(ui: &AppWindow) -> Seen {
        let g = ui.global::<crate::BackDlg>();
        let r = |v: f32| (v as f64 * 100.0).round() / 100.0;
        Seen { x: r(g.get_x()), l: r(g.get_l()), r: r(g.get_r()) }
    }

    pub fn back_draw(&self, ui: &AppWindow) {
        let g = ui.global::<crate::BackDlg>();
        let s = Self::back_seen(ui);
        g.set_left_picture(cross_picture(s.x, s.l));
        g.set_right_picture(cross_picture(s.x, s.r));
        let n = |v: f64| num((v.abs() * 100.0).round() / 100.0);
        let say = |v: f64, plus: &str, minus: &str| if v == 0.0 { t("fixb_fits") } else { tf(if v > 0.0 { plus } else { minus }, &[("v", &n(v))]) };
        g.set_x_text(ss(say(s.x, "fixb_right", "fixb_left")));
        g.set_l_text(ss(say(s.l, "fixb_up", "fixb_down")));
        g.set_r_text(ss(say(s.r, "fixb_up", "fixb_down")));
        let (x, y, a) = s.change(self.cross_size(ui).0);
        let mut v = vec![];
        if x != 0.0 {
            v.push(say(x, "fixb_right", "fixb_left"));
        }
        if y.abs() > 0.004 {
            v.push(say(y, "fixb_up", "fixb_down"));
        }
        if a.abs() > 0.004 {
            v.push(say(a, "fixb_ccw", "fixb_cw"));
        }
        g.set_ready(!v.is_empty());
        g.set_result(ss(if v.is_empty() { t("fixb_nothing") } else { tf("fixb_result", &[("what", &v.join(", "))]) }));
    }

    pub fn back_print(&mut self, ui: &AppWindow) {
        let g = ui.global::<crate::BackDlg>();
        let (w, h) = self.cross_size(ui);
        let run = self.run_of(ui, What::Crosses(w, h), true, false, g.get_by_hand());
        self.print_pass(ui, run, false);
    }

    /// For a press or a print shop: the same sheet as a PDF.
    pub fn back_save(&mut self, ui: &AppWindow) {
        let (w, h) = self.cross_size(ui);
        let Some(p) = crate::dialogs::file(|d| d.set_title(t("backfix_cal_title")).set_directory(&self.last_dir).set_file_name("imprimo-calibration.pdf").add_filter("PDF", &["pdf"]).save_file()) else { return };
        match imprimo_core::render::calibration_doc(&self.read_settings(ui), mm(w), mm(h)).save(&p) {
            Ok(_) => crate::dialogs::info(&tf("backfix_saved", &[("path", &p.to_string_lossy())])),
            Err(e) => crate::dialogs::error(&tf("save_fail", &[("err", &e)])),
        }
    }

    pub fn back_apply(&mut self, ui: &AppWindow) {
        let (dx, dy, rot) = Self::back_seen(ui).corrected(&self.read_settings(ui), self.cross_size(ui).0);
        let mut f = ui.get_form();
        f.back_dx = dx as f32;
        f.back_dy = dy as f32;
        f.back_rot = rot as f32;
        ui.set_form(f);
        ui.global::<crate::BackDlg>().set_open(false);
        self.changed(ui);
        let uw = ui.as_weak();
        crate::dialogs::choose(1, &t("fixb_done"), &[(t("fixb_ok"), crate::dialogs::RIGHT), (t("fixb_again"), crate::dialogs::PRIMARY)], 0, move |i| {
            if let (1, Some(ui)) = (i, uw.upgrade()) {
                // the new correction is in the settings a moment later (see `changed`)
                with_app(|a| {
                    ui.global::<crate::BackDlg>().set_open(true);
                    a.back_print(&ui);
                });
            }
        });
    }
}

/// The PDF is ready: the system's print window, then what comes next.
fn hand_over(run: Run, backs: bool, path: PathBuf, size: (f64, f64), name: String, made: Result<(), String>) {
    if let Err(e) = made {
        let _ = std::fs::remove_file(&path);
        crate::dialogs::error(&tf("print_fail", &[("err", &e)]));
        return;
    }
    let job = Job {
        path: path.clone(),
        name,
        w: size.0,
        h: size.1,
        duplex: (run.two_sided && !run.by_hand).then_some(run.short_edge),
        fit: run.fit,
        printer: run.printer.clone(),
        copies: run.copies,
    };
    print::run(job, move |r| {
        let _ = std::fs::remove_file(&path);
        // may come from another thread
        let _ = slint::invoke_from_event_loop(move || printed(run, backs, r));
    });
}

fn printed(run: Run, backs: bool, r: print::Outcome) {
    use crate::dialogs::{choose, LEFT, LINK, PRIMARY};
    match r {
        Err(e) => return crate::dialogs::error(&tf("print_fail", &[("err", &e)])),
        Ok(false) => return,
        Ok(true) => {}
    }
    if run.by_hand && !backs {
        let text = t(if run.short_edge { "print_turn_short" } else { "print_turn_long" });
        choose(0, &text, &[(t("cancel"), LEFT), (t("print_backs"), PRIMARY)], 0, move |i| {
            if let (1, Some(ui)) = (i, crate::main_ui()) {
                with_app(|a| a.print_pass(&ui, run, true));
            }
        });
        return;
    }
    if matches!(run.what, What::Crosses(..)) {
        if let Some(ui) = crate::main_ui() {
            with_app(|a| a.back_measure(&ui));
        }
        return;
    }
    if run.two_sided && !run.fit {
        choose(1, &t("print_sent_back"), &[(t("fixb_open"), LINK), (t("ok"), PRIMARY)], 1, |i| {
            if let (0, Some(ui)) = (i, crate::main_ui()) {
                with_app(|a| a.show_back(&ui));
            }
        });
    } else if let Some(ui) = crate::main_ui() {
        with_app(|a| a.status(&ui, &t("print_sent"), 8));
    }
}
