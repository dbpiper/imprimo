//! The Skip tool: a click on a place of the sheet leaves it empty (damaged paper, room for a
//! test), another click puts the piece back; dragging does the same to more places.

use super::*;
use imprimo_core::plan::{parse_skip, skip_text};

impl App {
    fn place_at(&mut self, ui: &AppWindow, x: f64, y: f64) -> Option<usize> {
        let m = self.s2w(ui, 1.0);
        let p = self.plan.as_ref()?;
        let back = p.sides.get(self.side_idx)?.is_back;
        let (sx, sy) = ((x - m[4]) / m[0], (y - m[5]) / m[3]);
        p.places[back as usize].iter().position(|r| sx >= r[0] && sx <= r[2] && sy >= r[1] && sy <= r[3])
    }

    /// Pressed (0), moved (1), released or canceled (2).
    pub fn skip_pointer(&mut self, ui: &AppWindow, kind: i32, x: f64, y: f64) {
        if kind > 1 {
            self.skip_drag = None;
            return;
        }
        ui.set_piece_label(ss(""));
        let Some(k) = self.place_at(ui, x, y) else { return };
        let Some((cols, rows, all)) = self.plan.as_ref().map(|p| (p.cols, p.rows, p.places[0].len())) else { return };
        let mut v = parse_skip(&self.skip, cols, rows).0;
        let was = v.contains(&k);
        if kind == 0 {
            self.skip_drag = Some(!was);
        }
        let Some(empty) = self.skip_drag else { return };
        if was == empty {
            return;
        }
        if empty {
            // every job of a gang run needs a place
            let least = if self.gang_active { self.jobs.len().max(1) } else { 1 };
            if all - v.len() <= least {
                self.status(ui, &t("skip_last"), 6);
                return;
            }
            v.push(k);
            v.sort();
        } else {
            v.retain(|i| *i != k);
        }
        self.skip = skip_text(&v, cols, rows);
        self.changed(ui);
        self.show_skipped(ui);
    }

    pub fn skip_none(&mut self, ui: &AppWindow) {
        self.skip.clear();
        self.changed(ui);
        self.show_skipped(ui);
    }

    /// The empty places over the sheet and what stands above the tools.
    pub fn show_skipped(&mut self, ui: &AppWindow) {
        let mut boxes = vec![];
        if ui.get_tool() == 6 {
            let s2w = self.s2w(ui, 1.0);
            let grid = matches!(MODES[ui.get_form().mode as usize], "repeat" | "sequential" | "cutstack" | "gang");
            ui.set_skip_can(grid);
            let mut text = String::new();
            if let Some(p) = self.plan.as_ref().filter(|p| grid && !p.places[0].is_empty()) {
                let v = parse_skip(&self.skip, p.cols, p.rows).0;
                let back = p.sides.get(self.side_idx).is_some_and(|sd| sd.is_back);
                boxes = v.iter().filter_map(|k| p.places[back as usize].get(*k)).map(|r| view_box(r, &s2w, 1.0)).collect();
                if !v.is_empty() {
                    text = tf("skip_count", &[("x", &v.len()), ("n", &(p.places[0].len() - v.len()))]);
                }
            }
            ui.set_skip_text(ss(text));
            ui.set_skip_any(!self.skip.is_empty());
        }
        ui.set_skip_boxes(model(boxes));
    }
}
