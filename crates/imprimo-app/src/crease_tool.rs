//! The Crease tool: a click on a piece adds a crease, dragging moves it, dragging it out of the
//! piece removes it. All pieces share the creases – they are the Creasing section's settings.

use super::*;
use imprimo_core::crease::{from_hand, snap_position};
use imprimo_core::geom::compose;

pub(super) struct Drag {
    /// the piece it is measured on, and which of the positions moves
    item: usize,
    k: usize,
    vals: Vec<f64>,
    /// out of the piece: gone on release
    out: bool,
    changed: bool,
}

/// How near the mouse takes a crease (px) and how far out of the piece removes it (mm).
const NEAR: f64 = 6.0;
const OUT: f64 = 3.0;

impl App {
    /// The pieces of the shown side that can be creased: index, their front → view (px), size (pt).
    fn crease_pieces(&mut self, ui: &AppWindow) -> Vec<(usize, Matrix, f64, f64)> {
        let mode = MODES[ui.get_form().mode as usize];
        if matches!(mode, "booklet" | "signatures" | "tile") {
            return vec![];
        }
        let Some(p) = self.plan.clone() else { return vec![] };
        let s2w = self.s2w(ui, 1.0);
        let flip = self.read_settings(ui).back_orientation;
        let Some(sd) = p.sides.get(self.side_idx) else { return vec![] };
        // a blank back still has the creases of its front
        let front = if sd.is_back { p.sides.iter().find(|f| !f.is_back && f.sheet_no == sd.sheet_no).unwrap_or(sd) } else { sd };
        let used = |i: usize| front.items.get(i).is_some_and(|it| it.page.is_some());
        let of = |it: &imprimo_core::plan::Item| compose(&it.front_matrix(sd.is_back, &flip), &s2w);
        sd.items.iter().enumerate().filter(|(i, _)| used(*i)).map(|(i, it)| (i, of(it), it.w, it.h)).collect()
    }

    /// The creases now (mm) on a piece of this size, and whether they are vertical.
    fn creases_on(&self, ui: &AppWindow, w: f64, h: f64) -> (Vec<f64>, bool) {
        match crease_spec(&self.read_settings(ui), w, h) {
            Some(c) => (c.positions, c.vertical),
            None => (vec![], ui.get_form().crease_dir == 0),
        }
    }

    /// The crease under the mouse: (piece, which one, its positions).
    fn crease_near(&mut self, ui: &AppWindow, x: f64, y: f64) -> Option<(usize, usize, Vec<f64>)> {
        let mut best: Option<(f64, usize, usize, Vec<f64>)> = None;
        for (i, m, w, h) in self.crease_pieces(ui) {
            let (vals, vertical) = self.creases_on(ui, w, h);
            for (k, v) in vals.iter().enumerate() {
                let b = line_box(&m, w, h, *v, vertical);
                let (dx, dy) = ((b.0 - x).max(x - b.2).max(0.0), (b.1 - y).max(y - b.3).max(0.0));
                let d = dx.max(dy);
                if d <= NEAR && best.as_ref().is_none_or(|b| d < b.0) {
                    best = Some((d, i, k, vals.clone()));
                }
            }
        }
        best.map(|(_, i, k, v)| (i, k, v))
    }

    /// Pressed (0), moved (1), released (2) or canceled (3) at (x, y) of the view.
    pub fn crease_pointer(&mut self, ui: &AppWindow, kind: i32, x: f64, y: f64) {
        match kind {
            0 => {
                ui.set_piece_label(ss(""));
                self.crease_drag = None;
                if let Some((item, k, vals)) = self.crease_near(ui, x, y) {
                    self.crease_drag = Some(Drag { item, k, vals, out: false, changed: false });
                } else {
                    let hit = self.piece_at(ui, x, y);
                    let Some((item, _, w, h)) = self.crease_pieces(ui).into_iter().find(|p| Some(p.0) == hit) else { return };
                    let (mut vals, _) = self.creases_on(ui, w, h);
                    vals.push(0.0);
                    self.crease_drag = Some(Drag { item, k: vals.len() - 1, vals, out: false, changed: true });
                    self.crease_move(ui, x, y);
                }
                self.show_creases(ui);
            }
            1 if self.crease_drag.is_some() => {
                self.crease_move(ui, x, y);
                self.show_creases(ui);
            }
            2 => {
                let Some(mut d) = self.crease_drag.take() else { return };
                if d.changed {
                    if d.out {
                        d.vals.remove(d.k);
                    }
                    self.crease_store(ui, d.item, &d.vals);
                }
                self.show_creases(ui);
            }
            _ => {
                self.crease_drag = None;
                self.show_creases(ui);
            }
        }
    }

    fn crease_move(&mut self, ui: &AppWindow, x: f64, y: f64) {
        let Some(item) = self.crease_drag.as_ref().map(|d| d.item) else { return };
        let Some((_, m, w, h)) = self.crease_pieces(ui).into_iter().find(|p| p.0 == item) else { return };
        let vertical = self.creases_on(ui, w, h).1;
        let det = m[0] * m[3] - m[1] * m[2];
        if det.abs() < 1e-12 {
            return;
        }
        let (dx, dy) = (x - m[4], y - m[5]);
        let (cx, cy) = ((m[3] * dx - m[2] * dy) / det, (m[0] * dy - m[1] * dx) / det);
        let l = to_mm(if vertical { w } else { h });
        let v = to_mm(if vertical { cx } else { h - cy });
        // the middle holds it for a few pixels, at most 1.5 mm
        let pull = (NEAR / (det.abs().sqrt() * mm(1.0))).min(1.5);
        let pos = snap_position(v, l, pull);
        let Some(d) = self.crease_drag.as_mut() else { return };
        d.out = v < -OUT || v > l + OUT;
        d.changed |= d.out || (d.vals[d.k] - pos).abs() > 1e-6;
        d.vals[d.k] = pos;
        ui.set_num_ghost_label(ss(if d.out {
            t("crease_drop")
        } else if (pos - l / 2.0).abs() < 1e-6 {
            tf("crease_at_mid", &[("a", &dec(pos))])
        } else {
            tf("crease_at", &[("a", &dec(pos)), ("b", &dec(l - pos))])
        }));
        ui.set_num_ghost_lx(x as f32);
        ui.set_num_ghost_ly(y as f32);
    }

    /// Into the settings; the sheet, its marks and the undo steps follow as after any change.
    fn crease_store(&mut self, ui: &AppWindow, item: usize, vals: &[f64]) {
        let Some((_, _, w, h)) = self.crease_pieces(ui).into_iter().find(|p| p.0 == item) else { return };
        let vertical = self.creases_on(ui, w, h).1;
        let (preset, pos) = from_hand(vals, to_mm(if vertical { w } else { h }));
        self.crease_set(ui, preset, pos, vertical);
    }

    fn crease_set(&mut self, ui: &AppWindow, preset: &str, pos: String, vertical: bool) {
        let mut f = ui.get_form();
        if f.crease == 0 && preset != "off" {
            f.crease_marks = true;
        }
        f.crease = CREASE_PRESETS.iter().position(|p| *p == preset).unwrap_or(0) as i32;
        f.crease_dir = if vertical { 0 } else { 1 };
        f.crease_pos = ss(pos);
        ui.set_form(f);
        self.changed(ui);
        self.show_creases(ui);
    }

    /// The buttons above the tools: 0 vertical, 1 horizontal, 2 in the middle, 3 none.
    pub fn crease_op(&mut self, ui: &AppWindow, op: i32) {
        let Some((_, _, w, h)) = self.crease_pieces(ui).into_iter().next() else { return };
        let (_, vertical) = self.creases_on(ui, w, h);
        let preset = CREASE_PRESETS[ui.get_form().crease as usize];
        match op {
            0 | 1 if (op == 0) != vertical => {
                // presets turn with the direction; positions made for the other side don't fit
                let keep = if matches!(preset, "half" | "z3" | "c3") { preset } else { "off" };
                self.crease_set(ui, keep, String::new(), op == 0);
            }
            2 => self.crease_set(ui, "half", String::new(), vertical),
            3 => self.crease_set(ui, "off", String::new(), vertical),
            _ => {}
        }
    }

    pub(super) fn crease_hover(&mut self, ui: &AppWindow, x: f64, y: f64) {
        let c = self.crease_near(ui, x, y).and_then(|(i, _, _)| {
            let (_, m, w, h) = self.crease_pieces(ui).into_iter().find(|p| p.0 == i)?;
            let b = line_box(&m, w, h, 1.0, self.creases_on(ui, w, h).1);
            Some(if b.2 - b.0 < b.3 - b.1 { 1 } else { 2 })
        });
        ui.set_crease_cursor(c.unwrap_or(0));
    }

    /// The creases over the sheet and what stands above the tools.
    pub(super) fn show_creases(&mut self, ui: &AppWindow) {
        let mut lines = vec![];
        if ui.get_tool() == 5 {
            let pieces = self.crease_pieces(ui);
            ui.set_crease_can(!pieces.is_empty());
            for (n, (i, m, w, h)) in pieces.iter().enumerate() {
                let (now, vertical) = self.creases_on(ui, *w, *h);
                let l = to_mm(if vertical { *w } else { *h });
                let vals = self.crease_drag.as_ref().map(|d| d.vals.clone()).unwrap_or_else(|| now.clone());
                for (k, v) in vals.iter().enumerate() {
                    let held = self.crease_drag.as_ref().filter(|d| d.k == k);
                    if held.is_some_and(|d| d.out) || *v >= l {
                        continue;
                    }
                    let b = line_box(m, *w, *h, *v, vertical);
                    lines.push(crate::CreaseLine {
                        x: b.0 as f32,
                        y: b.1 as f32,
                        w: (b.2 - b.0) as f32,
                        h: (b.3 - b.1) as f32,
                        held: held.is_some_and(|d| d.item == *i),
                    });
                }
                if n == 0 {
                    ui.set_crease_vertical(vertical);
                    let mut vals = vals;
                    if let Some(d) = self.crease_drag.as_ref().filter(|d| d.out) {
                        vals.remove(d.k);
                    }
                    vals.sort_by(|a, b| a.total_cmp(b));
                    let list: Vec<String> = vals.iter().map(|v| dec(*v)).collect();
                    ui.set_crease_text(ss(if list.is_empty() { String::new() } else { format!("{} mm", list.join(" · ")) }));
                }
            }
        }
        if self.crease_drag.is_none() && self.view.num_drag.is_none() {
            ui.set_num_ghost_label(ss(""));
        }
        ui.set_crease_lines(model(lines));
    }
}

/// A crease on the screen: left, top, right, bottom (px).
fn line_box(m: &Matrix, w: f64, h: f64, v: f64, vertical: bool) -> (f64, f64, f64, f64) {
    let p = mm(v);
    let (a, b) = if vertical { ((p, 0.0), (p, h)) } else { ((0.0, h - p), (w, h - p)) };
    let (a, b) = (imprimo_core::geom::apply(m, a.0, a.1), imprimo_core::geom::apply(m, b.0, b.1));
    (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
}

/// 99.5 the way the language writes it.
fn dec(v: f64) -> String {
    let s = fmt_mm(v);
    if imprimo_core::i18n::get_language() == "sk" { s.replace('.', ",") } else { s }
}
