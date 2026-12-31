//! The cutting plan, the table with texts for the pieces, and the drawings behind the
//! question marks of the panel.

use super::*;

use imprimo_core::cutplan::{cut_plan, possible, size_text, CutPlan};
use imprimo_core::data;

/// The drawings and sentences of a question mark: key, largest value, step, start value.
const HELP: [(&str, f64, f64, f64); 6] = [
    ("bleed", 6.0, 0.5, 3.0),
    ("gap", 10.0, 0.5, 4.0),
    ("margin", 25.0, 1.0, 10.0),
    ("marks", 8.0, 0.5, 3.0),
    ("creep", 4.0, 0.25, 1.5),
    ("overlap", 30.0, 1.0, 10.0),
];

/// Business cards that fit on SRA3 with this margin, for the drawing: columns, rows.
fn cards_on_sheet(margin: f64) -> (i32, i32) {
    (((450.0 - 2.0 * margin) / 90.0) as i32, ((320.0 - 2.0 * margin) / 50.0) as i32)
}

/// The drawing for `key` with the value `v` in mm (300 × 190 units, no texts).
fn help_svg(key: &str, v: f64) -> String {
    let r = |x: f64, y: f64, w: f64, h: f64, fill: &str| format!("<rect x=\"{x:.2}\" y=\"{y:.2}\" width=\"{w:.2}\" height=\"{h:.2}\" fill=\"{fill}\"/>");
    let line = |d: String, color: &str, w: f64, dash: &str| format!("<path d=\"{d}\" stroke=\"{color}\" stroke-width=\"{w}\" stroke-dasharray=\"{dash}\" fill=\"none\"/>");
    let (paper, print, light, knife, ink) = ("#f4f4f6", "#8f8dff", "#d9d8ff", "#ff5a76", "#1b1b1e");
    let mut b = String::new();
    match key {
        "bleed" => {
            let o = v * 5.0;
            b += &r(0.0, 0.0, 300.0, 190.0, paper);
            b += &r(60.0 - o, 40.0 - o, 180.0 + 2.0 * o, 110.0 + 2.0 * o, print);
            b += &line("M60 40h180v110h-180z".into(), ink, 1.0, "6 4");
            b += &line("M248 12V178".into(), knife, 2.0, "none"); // the knife a little off
        }
        "gap" => {
            let g = v * 3.0;
            b += &r(0.0, 0.0, 300.0, 190.0, paper);
            for i in [-1.0, 1.0] {
                for j in [-1.0, 1.0] {
                    b += &r(if i < 0.0 { 40.0 - g / 2.0 } else { 150.0 + g / 2.0 }, if j < 0.0 { 29.0 - g / 2.0 } else { 95.0 + g / 2.0 }, 110.0, 66.0, print);
                }
            }
            b += &line(format!("M{} 6V184", 150.0 - g / 2.0), knife, 2.0, "none");
            if g > 0.0 {
                b += &line(format!("M{} 6V184", 150.0 + g / 2.0), knife, 2.0, "none");
            }
        }
        "margin" => {
            let s = 0.58;
            let (w, h, m) = (450.0 * s, 320.0 * s, v * s);
            let (c, k) = cards_on_sheet(v);
            let (x, y) = ((300.0 - w) / 2.0, (190.0 - h) / 2.0);
            b += &r(x, y, w, h, paper);
            b += &r(x + m, y + m, w - 2.0 * m, h - 2.0 * m, "#dfeee5");
            for i in 0..c {
                for j in 0..k {
                    let (cw, ch) = (90.0 * s, 50.0 * s);
                    b += &r(x + (w - c as f64 * cw) / 2.0 + i as f64 * cw + 0.6, y + (h - k as f64 * ch) / 2.0 + j as f64 * ch + 0.6, cw - 1.2, ch - 1.2, print);
                }
            }
        }
        "marks" => {
            // a corner of a piece with 3 mm of bleed: marks inside the bleed stay on it
            let (u, x, y) = (9.0, 120.0, 95.0);
            b += &r(0.0, 0.0, 300.0, 190.0, paper);
            b += &r(x - 3.0 * u, y - 3.0 * u, 300.0 - x + 3.0 * u, 190.0 - y + 3.0 * u, print);
            b += &line(format!("M{x} 190V{y}H300"), ink, 1.0, "6 4");
            let (o, l) = (v * u, 5.0 * u);
            let color = if v < 3.0 { knife } else { ink };
            b += &line(format!("M{} {y}h{}M{x} {}v{}", x - o, -l, y - o, -l), color, 2.0, "none");
        }
        "creep" => {
            // folded sheets from the side: the inner ones stick out and get cut off
            b += &r(0.0, 0.0, 300.0, 190.0, paper);
            let n = 6;
            for i in 0..n {
                let k = i as f64;
                let out = v * 8.0 * k / (n - 1) as f64;
                let y = 28.0 + k * 11.0;
                let x = 40.0 + k * 7.0;
                b += &line(format!("M{} {y}H{}A{q} {q} 0 0 0 {} {}H{}", 220.0 + out, x + (95.0 - y), x + (95.0 - y), 190.0 - y, 220.0 + out, q = 95.0 - y), print, 4.0, "none");
            }
            b += &line("M222 12V178".into(), knife, 2.0, "none");
        }
        _ => {
            // two sheets of a poster, glued over each other
            let o = v * 2.0;
            b += &r(20.0 + o / 2.0, 30.0, 130.0, 130.0, light);
            b += &r(150.0 - o / 2.0, 30.0, 130.0, 130.0, print);
            if o > 0.0 {
                b += &format!("<rect x=\"{:.2}\" y=\"30\" width=\"{o:.2}\" height=\"130\" fill=\"{knife}\" fill-opacity=\"0.45\"/>", 150.0 - o / 2.0);
            }
            b += &line(format!("M{:.2} 18V172", 150.0 + o / 2.0), ink, 1.0, "6 4");
        }
    }
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 300 190\" width=\"900\" height=\"570\">{b}</svg>")
}

fn svg_image(svg: &str) -> slint::Image {
    slint::Image::load_from_svg_data(svg.as_bytes()).unwrap_or_default()
}

/// What the drawing shows with this value, in a sentence.
fn help_note(key: &str, v: f64) -> String {
    match key {
        "margin" => {
            let (c, r) = cards_on_sheet(v);
            tf("help_margin_n", &[("n", &(c * r))])
        }
        "bleed" => t(if v < 2.0 { "help_bleed_low" } else { "help_bleed_ok" }),
        "gap" => t(if v > 0.0 { "help_gap_two" } else { "help_gap_one" }),
        "marks" => t(if v < 3.0 { "help_marks_low" } else { "help_marks_ok" }),
        _ => String::new(),
    }
}

/// The question mark next to a setting: its card with the drawing.
pub fn help_ask(ui: &AppWindow, key: &str) {
    let Some(h) = HELP.iter().find(|h| h.0 == key) else { return };
    let g = ui.global::<crate::HelpDlg>();
    g.set_key(ss(key));
    g.set_maximum(h.1 as f32);
    g.set_step(h.2 as f32);
    help_draw(ui, key, h.3);
    g.set_open(true);
}

pub fn help_draw(ui: &AppWindow, key: &str, v: f64) {
    let g = ui.global::<crate::HelpDlg>();
    g.set_value(v as f32);
    g.set_picture(svg_image(&help_svg(key, v)));
    g.set_note(ss(help_note(key, v)));
}

impl App {
    // ------------------------------------------------------------ cutting plan

    fn cut_plan(&self, ui: &AppWindow) -> Option<CutPlan> {
        cut_plan(self.plan.as_ref()?, &self.read_settings(ui))
    }

    /// Sheets to print and cut: the print run when it is filled in, else the sheets of the PDF.
    fn cut_sheets(&self, ui: &AppWindow) -> usize {
        let Some(p) = &self.plan else { return 0 };
        let s = self.read_settings(ui);
        let qty = ui.get_run_qty().max(0.0).round() as usize;
        let per = if s.mode == "repeat" && !imprimo_core::plan::numbered(&s) { p.per_sheet.max(1) } else { 1 };
        qty.div_ceil(per).max(1) * p.n_sheets
    }

    /// "90 × 50 mm · 24 on a sheet · 21 sheets 320 × 450 mm"
    fn cut_info(&self, ui: &AppWindow) -> String {
        let Some(p) = &self.plan else { return String::new() };
        let num = |v: f64| num((v * 10.0).round() / 10.0);
        tf("cut_info", &[
            ("w", &num(to_mm(p.page_w))),
            ("h", &num(to_mm(p.page_h))),
            ("n", &p.per_sheet),
            ("s", &self.cut_sheets(ui)),
            ("sw", &num(to_mm(p.sheet_w))),
            ("sh", &num(to_mm(p.sheet_h))),
        ])
    }

    /// The panel's section: can this job be cut into pieces, and in how many cuts?
    pub fn update_cut_section(&self, ui: &AppWindow) {
        let c = self.cut_plan(ui);
        ui.set_cut_ready(c.is_some());
        ui.set_cut_summary(ss(match &c {
            Some(c) => tf("cut_count", &[("n", &c.len())]),
            None => String::new(),
        }));
        ui.set_cut_note(ss(t(if c.is_some() {
            "cut_intro"
        } else if self.plan.is_none() {
            "cut_no_file"
        } else if possible(&self.read_settings(ui)) {
            "cut_no_grid"
        } else {
            "cut_no_mode"
        })));
    }

    pub fn show_cut_plan(&mut self, ui: &AppWindow) {
        let Some(c) = self.cut_plan(ui) else { return };
        let rows = c
            .cuts
            .iter()
            .enumerate()
            .map(|(i, q)| crate::CutRow { turn: ss(q.turn_text(i == 0, c.ys.len())), what: ss(q.what_text()), size: ss(size_text(q.set)), waste: q.is_waste() })
            .collect();
        let g = ui.global::<crate::CutDlg>();
        g.set_rows(model(rows));
        g.set_info(ss(self.cut_info(ui)));
        g.set_result(ss(c.result_text(self.cut_sheets(ui))));
        self.cut_step(ui, 0);
        g.set_open(true);
    }

    pub fn cut_step(&self, ui: &AppWindow, i: usize) {
        let Some(c) = self.cut_plan(ui) else { return };
        let i = i.min(c.len().saturating_sub(1));
        let g = ui.global::<crate::CutDlg>();
        g.set_current(i as i32);
        g.set_picture(svg_image(&c.svg(i)));
    }

    /// The slip for the cutter as a PDF next to the job.
    pub fn save_cut_slip(&mut self, ui: &AppWindow) {
        let Some(c) = self.cut_plan(ui) else { return };
        let stem = self.path.as_ref().map(|p| Path::new(p).file_stem().unwrap_or_default().to_string_lossy().to_string()).unwrap_or_else(|| "imprimo".into());
        let file = tf("cut_file", &[("name", &stem)]);
        let Some(p) = crate::dialogs::file(|d| d.set_title(t("cut_save")).set_directory(&self.last_dir).set_file_name(&file).add_filter("PDF", &["pdf"]).save_file()) else { return };
        let info = [self.cut_info(ui), c.result_text(self.cut_sheets(ui))];
        let done = c.slip(&stem, &info).and_then(|mut d| d.save(&p).map(|_| ()).map_err(|e| e.to_string()));
        match done {
            Ok(()) => crate::open_path(&p.to_string_lossy()), // to look at it and print it
            Err(e) => crate::dialogs::error(&tf("save_fail", &[("err", &e)])),
        }
    }

    // ------------------------------------------------------------ texts from a table

    /// Numbers or a table: each keeps its own items. Without a table yet, the file dialog
    /// comes at once; when it is cancelled, everything stays as it was.
    pub fn num_source_chosen(&mut self, ui: &AppWindow, table: bool) {
        let mut form = ui.get_form();
        if (form.num_source == 1) == table {
            return;
        }
        let was = self.num_fields.clone();
        std::mem::swap(&mut self.num_fields, &mut self.num_other);
        if self.num_fields.is_empty() {
            // a text without a column yet (use_table gives it one), or the plain number
            self.num_fields = vec![imprimo_core::settings::NumberField { text: if table { " " } else { "" }.into(), ..Default::default() }];
        }
        let path = form.num_table.to_string();
        form.num_source = table as i32;
        ui.set_form(form);
        ui.set_num_open(0);
        if table && data::load(&path).is_err() {
            if !self.pick_table(ui) {
                let mut form = ui.get_form();
                form.num_source = 0;
                ui.set_form(form);
                self.num_other = std::mem::replace(&mut self.num_fields, was);
                self.num_other.clear();
            }
        } else if table {
            self.use_table(ui, &path);
        }
        self.show_table(ui);
        self.show_num_fields(ui);
        self.changed(ui);
    }

    /// The list "what stands here" of an item (see `field_pick`).
    pub fn num_field_pick(&mut self, ui: &AppWindow, i: usize, pick: i32) {
        let columns = self.read_settings(ui).table().map(|t| t.columns.clone()).unwrap_or_default();
        let Some(f) = self.num_fields.get_mut(i) else { return };
        let k = pick.max(0) as usize;
        // the texts around the column stay when another one is picked
        let (before, after) = data::split(&f.text, &columns).map(|p| (p.0.to_string(), p.2.to_string())).unwrap_or_default();
        f.text = match columns.get(k) {
            Some(c) => format!("{before}{{{c}}}{after}"),
            None if k == columns.len() => format!("{before}{{00000}}{after}"),
            None if k == columns.len() + 2 => String::new(),
            None => t("data_new_text"),
        };
        self.show_num_fields(ui);
        self.changed(ui);
    }

    /// A typed part of an item: 0 the address of its QR code, 1 its own text, 2 the text
    /// before the column, 3 the text after it.
    pub fn num_field_text(&mut self, ui: &AppWindow, i: usize, part: i32, text: &str) {
        let columns = self.read_settings(ui).table().map(|t| t.columns.clone()).unwrap_or_default();
        let Some(f) = self.num_fields.get_mut(i) else { return };
        let parts = data::split(&f.text, &columns).map(|p| (p.0.to_string(), p.1.to_string(), p.2.to_string()));
        match (part, parts) {
            (0, _) => f.base = text.trim().to_string(),
            (2, Some((_, key, after))) => f.text = format!("{text}{key}{after}"),
            (3, Some((before, key, _))) => f.text = format!("{before}{key}{text}"),
            // an empty text would be the plain number
            (1, _) => f.text = if text.is_empty() { " ".into() } else { text.to_string() },
            _ => return,
        }
        self.show_num_fields(ui);
        self.changed(ui);
    }

    /// An item opened in the panel is the one selected on the sheet.
    pub fn num_item_opened(&mut self, ui: &AppWindow, i: usize) {
        let item = self.num_sel.map(|s| s.0).or_else(|| self.plan.as_ref()?.sides.get(self.side_idx)?.items.iter().position(|it| it.no.is_some()));
        self.num_sel = item.map(|k| (k, i));
        ui.set_num_sel_field(i as i32);
        self.show_num_sel(ui);
    }

    pub fn pick_table(&mut self, ui: &AppWindow) -> bool {
        let dir = Path::new(ui.get_form().num_table.as_str()).parent().filter(|p| p.is_dir()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(&self.last_dir));
        let Some(p) = crate::dialogs::file(|d| d.set_title(t("data_pick")).set_directory(&dir).add_filter("CSV", &["csv", "txt", "tsv"]).pick_file()) else {
            return false;
        };
        self.use_table(ui, &p.to_string_lossy())
    }

    /// A new table: the texts that name none of its columns get the columns in order.
    pub fn use_table(&mut self, ui: &AppWindow, path: &str) -> bool {
        let table = match data::load(path) {
            Ok(t) => t,
            Err(e) => {
                crate::dialogs::error(&e);
                return false;
            }
        };
        let mut f = ui.get_form();
        f.num_source = 1;
        f.num_table = ss(path);
        ui.set_form(f);
        for (i, f) in self.num_fields.iter_mut().enumerate() {
            let known = table.columns.iter().any(|c| f.text.contains(&format!("{{{c}}}")));
            // texts with columns of another table and new ones get a column, the rest stays
            let lost = f.text.trim().is_empty() || (f.text.contains('{') && !f.text.contains("{0"));
            if !known && lost && !f.is_number() && !(f.kind == "link" && f.text.is_empty()) {
                let column = table.columns.get(i).or(table.columns.first()).map(|c| format!("{{{c}}}")).unwrap_or_default();
                // "Seat {Row}" with another table: only the column changes
                f.text = match (f.text.find('{'), f.text.rfind('}')) {
                    (Some(a), Some(b)) if a < b => format!("{}{column}{}", &f.text[..a], &f.text[b + 1..]),
                    _ => column,
                };
            }
        }
        self.show_table(ui);
        self.show_num_fields(ui);
        self.changed(ui);
        true
    }

    /// Dev (IMPRIMO_DEBUG_WINDOW=table): numbered pieces with three texts from a table.
    pub fn debug_table(&mut self, ui: &AppWindow, path: &str, open: i32) {
        use imprimo_core::settings::NumberField;
        self.lesson_numbering(ui);
        let seat = data::load(path).ok().and_then(|t| t.columns.get(1).cloned()).unwrap_or_default();
        self.num_fields = vec![
            NumberField { x: 8.0, y: 5.0, size: 13.0, text: " ".into(), ..Default::default() },
            NumberField { x: 8.0, y: 11.0, size: 10.0, text: format!("{seat} {{x}}"), ..Default::default() },
            NumberField { x: 92.0, y: 30.0, size: mm(14.0) / 0.72, kind: "link".into(), base: "https://example.com/".into(), text: "{x}".into(), ..Default::default() },
        ];
        self.use_table(ui, path);
        ui.set_num_open(open);
        ui.invoke_show_section(1, 14, 2);
    }

    /// The column a new text starts with: the first one no text uses yet.
    pub(super) fn free_column(&self, ui: &AppWindow) -> Option<String> {
        let s = self.read_settings(ui);
        let t = s.table()?;
        let used = |c: &str| self.num_fields.iter().any(|f| f.text.contains(&format!("{{{c}}}")));
        t.columns.iter().find(|c| !used(c)).or(t.columns.first()).map(|c| format!("{{{c}}}"))
    }

    pub(super) fn show_table(&self, ui: &AppWindow) {
        let path = ui.get_form().num_table.to_string();
        let table = if path.is_empty() { None } else { data::load(&path).ok() };
        let mut names: Vec<SharedString> = table.iter().flat_map(|t| t.columns.iter()).map(|c| ss(c.as_str())).collect();
        if ui.get_form().num_source != 1 {
            names.clear();
        }
        names.push(ss(t("data_number")));
        names.push(ss(t("data_own")));
        let mut ends = names.clone();
        ends.push(ss(t("data_same_page")));
        ui.set_data_ends(model(ends));
        ui.set_data_columns(model(names));
        ui.set_data_file(ss(if path.is_empty() { t("data_none") } else { data::file_name(&path) }));
        ui.set_data_rows(table.as_ref().map(|t| t.rows.len()).unwrap_or(0) as i32);
        self.show_row(ui, ui.get_data_row().max(0) as usize);
    }

    fn show_row(&self, ui: &AppWindow, k: usize) {
        let table = data::load(&ui.get_form().num_table).ok();
        let row = table.as_ref().and_then(|t| t.rows.get(k)).map(|r| r.iter().filter(|c| !c.is_empty()).cloned().collect::<Vec<_>>().join(" · "));
        ui.set_data_row(if row.is_some() { k as i32 } else { 0 });
        ui.set_data_row_text(ss(row.unwrap_or_default()));
    }

    /// A row of the table: its values in the panel and its sheet in the preview.
    pub fn data_row_go(&mut self, ui: &AppWindow, k: i32) {
        let k = k.clamp(0, (ui.get_data_rows() - 1).max(0)) as usize;
        self.show_row(ui, k);
        self.show_num_fields(ui);
        let open = ui.get_num_open().clamp(0, self.num_fields.len() as i32 - 1);
        let place = self.plan.as_ref().and_then(|p| {
            p.sides.iter().enumerate().find_map(|(i, sd)| if sd.is_back { None } else { sd.items.iter().position(|it| it.no == Some(k)).map(|j| (i, j)) })
        });
        if let Some((side, item)) = place {
            if side != self.side_idx {
                self.side_clicked(ui, side);
            }
            self.num_sel = Some((item, open as usize));
            ui.set_num_sel_field(open);
            self.show_num_sel(ui);
        }
    }

    /// Checks of the texts: no file, texts longer than the piece, letters the font lacks,
    /// QR codes too small or too long.
    pub(super) fn data_checks(&self, s: &Settings) -> Vec<(Level, String)> {
        let mut out = vec![];
        if !imprimo_core::plan::numbered(s) {
            return out;
        }
        if s.num_source == "table" && s.num_table.is_empty() {
            out.push((Level::Warn, t("data_none_check")));
        }
        let Some(it) = self.plan.as_ref().and_then(|p| p.sides.iter().flat_map(|sd| &sd.items).find(|it| it.no.is_some())) else { return out };
        let n = s.piece_count();
        for (i, f) in s.number_fields().iter().enumerate() {
            if f.is_number() {
                continue; // plain numbers as before
            }
            let (mut over, mut odd, mut long) = (vec![], vec![], vec![]);
            let mut longest = String::new(); // the QR code with the smallest modules
            for k in 0..n {
                let text = s.piece_text(f, k);
                if text.is_empty() {
                    continue;
                }
                let w = f.width(&text);
                if f.is_qr() {
                    // making every code would take too long with thousands of rows
                    if text.len() > data::QR_MAX {
                        long.push(k + 1);
                    } else if text.len() > longest.len() {
                        longest = text.clone();
                    }
                } else if !imprimo_core::fonts_uni::covers(&text) {
                    odd.push(k + 1);
                }
                let m = f.text_matrix(w, it.h);
                let cap = f.size.max(4.0) * 0.72;
                let outside = [(0.0, 0.0), (w, 0.0), (0.0, cap), (w, cap)].iter().any(|(u, v)| {
                    let (x, y) = (m[0] * u + m[2] * v + m[4], m[1] * u + m[3] * v + m[5]);
                    x < -0.5 || y < -0.5 || x > it.w + 0.5 || y > it.h + 0.5
                });
                if outside {
                    over.push(k + 1);
                }
            }
            let mut say = |key: &str, rows: &[usize], lvl: Level| {
                if let Some(first) = rows.first() {
                    out.push((lvl, tf(key, &[("f", &(i + 1)), ("n", &rows.len()), ("row", first)])));
                }
            };
            say("data_over", &over, Level::Warn);
            say("data_letters", &odd, Level::Warn);
            say("data_qr_long", &long, Level::Error);
            if data::qr(&longest).is_some_and(|q| to_mm(f.width(&longest) / q.len() as f64) < 0.35) {
                out.push((Level::Warn, tf("data_qr_small", &[("f", &(i + 1))])));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawings_load() {
        for (key, max, step, start) in HELP {
            for v in [0.0, step, start, max] {
                let svg = help_svg(key, v);
                assert!(!svg.contains("NaN"));
                let img = slint::Image::load_from_svg_data(svg.as_bytes()).unwrap();
                assert_eq!(img.size().width, 900);
            }
            assert_ne!(t(&format!("help_{key}_t")), format!("help_{key}_t"));
        }
        assert_eq!(cards_on_sheet(10.0), (4, 6));
    }
}
