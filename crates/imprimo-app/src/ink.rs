//! The Color tool: a click on the sheet tells its inks in that place (C, M, Y, K, spot
//! colors) and their total, as they will be printed.

use super::*;

/// The place that was clicked and what its value was made for.
pub(super) struct Ink {
    /// sheet coordinates (pt)
    at: (f64, f64),
    /// the plan and the side of the last request
    of: (usize, usize),
    token: u64,
    /// the inks and their values, once they are read
    value: Option<(Vec<String>, Vec<f32>)>,
}

/// The inks to write (spot colors only where they are, or when their plate is the one on
/// screen) and whether their plate is shown in the separations.
fn parts(names: &[String], v: &[f32], single: Option<&str>, hidden: &[String]) -> Vec<(String, bool)> {
    names
        .iter()
        .zip(v)
        .enumerate()
        .filter(|(i, (n, x))| *i < 4 || **x >= 0.5 || single == Some(n.as_str()))
        .map(|(_, (n, x))| (format!("{} {x:.0}", short_ink(n)), single.map_or(!hidden.contains(n), |s| s == n)))
        .collect()
}

/// What stands next to the values: key of a text, most important first.
fn note(names: &[String], v: &[f32], limit: f32) -> Option<&'static str> {
    let get = |n: &str| names.iter().position(|x| x == n).and_then(|i| v.get(i)).copied().unwrap_or(0.0);
    let (cmy, k) = (get("Cyan") + get("Magenta") + get("Yellow"), get("Black"));
    if v.iter().all(|x| *x < 0.5) {
        Some("ink_paper")
    } else if [get("Cyan"), get("Magenta"), get("Yellow"), k].iter().all(|x| *x > 99.0) {
        Some("ink_registration")
    } else if cmy + k > limit {
        Some("ink_much")
    } else if k > 60.0 && cmy > 20.0 {
        Some("ink_rich")
    } else if k > 99.0 && cmy < 1.0 {
        Some("ink_black")
    } else {
        None
    }
}

impl App {
    /// The Color tool was pressed or dragged at (x, y) of the view.
    pub fn ink_at(&mut self, ui: &AppWindow, x: f64, y: f64) {
        let Some(p) = self.plan.clone() else { return };
        let dpr = ui.window().scale_factor() as f64;
        let m = self.s2w(ui, dpr);
        let at = ((x * dpr - m[4]) / m[0], (y * dpr - m[5]) / m[3]);
        if at.0 < 0.0 || at.1 < 0.0 || at.0 > p.sheet_w || at.1 > p.sheet_h {
            self.ink_clear(ui);
            return;
        }
        if self.ink.is_none() {
            ui.set_ink_text(ss(t("ink_wait")));
            ui.set_ink_note(ss(""));
            ui.set_ink_known(false);
        }
        self.ink = Some(Ink { at, of: (0, 0), token: 0, value: None });
        ui.set_ink_on(true);
        self.ink_follow(ui);
    }

    pub fn ink_clear(&mut self, ui: &AppWindow) {
        self.ink = None;
        ui.set_ink_on(false);
    }

    /// The mark stays on its place of the sheet; after a change its value is read again.
    pub(super) fn ink_follow(&mut self, ui: &AppWindow) {
        let Some(at) = self.ink.as_ref().map(|i| i.at) else { return };
        let Some(plan) = self.plan.clone() else {
            self.ink_clear(ui);
            return;
        };
        let dpr = ui.window().scale_factor() as f64;
        let m = self.s2w(ui, dpr);
        ui.set_ink_x(((at.0 * m[0] + m[4]) / dpr) as f32);
        ui.set_ink_y(((at.1 * m[3] + m[5]) / dpr) as f32);
        let of = (Arc::as_ptr(&plan) as usize, self.side_idx);
        if self.ink.as_ref().is_some_and(|i| i.of == of) {
            return;
        }
        let Some(frame) = self.frame(ui) else { return };
        self.ink_token += 1;
        if let Some(i) = &mut self.ink {
            i.of = of;
            i.token = self.ink_token;
        }
        if let Some(p) = &self.preview {
            p.send(Request::Ink { frame, side: self.side_idx, at, token: self.ink_token });
        }
    }

    pub(super) fn ink_value(&mut self, ui: &AppWindow, value: Option<(Vec<String>, Vec<[f32; 3]>, Vec<f32>)>, token: u64) {
        if self.ink.as_ref().is_none_or(|i| i.token != token) {
            return;
        }
        let Some((names, rgb, v)) = value else {
            ui.set_ink_text(ss(t("ink_fail")));
            ui.set_ink_note(ss(""));
            ui.set_ink_known(false);
            return;
        };
        let mut c = [1f32; 3];
        for (ink, x) in rgb.iter().zip(&v) {
            for i in 0..3 {
                c[i] *= 1.0 - x / 100.0 * (1.0 - ink[i]);
            }
        }
        ui.set_ink_color(slint::Color::from_rgb_f32(c[0], c[1], c[2]));
        ui.set_ink_known(true);
        if let Some(i) = &mut self.ink {
            i.value = Some((names.clone(), v.clone()));
        }
        self.ink_parts(ui);
        let limit = if ui.get_sep_tac_on() { ui.get_sep_tac() } else { 300.0 };
        let mut text = tf("ink_total", &[("v", &format!("{:.0}", v.iter().map(|x| x.round()).sum::<f32>()))]);
        if let Some(k) = note(&names, &v, limit) {
            text = if k == "ink_paper" { t(k) } else { format!("{text} · {}", t(k)) };
        }
        ui.set_ink_note(ss(text));
    }

    /// Always all inks, as they are printed; the plates shown in the separations stand out.
    pub fn ink_parts(&self, ui: &AppWindow) {
        let Some((names, v)) = self.ink.as_ref().and_then(|i| i.value.as_ref()) else { return };
        let (single, hidden) = if ui.get_sep_mode() { (self.sep_single.as_deref(), &self.sep_hidden[..]) } else { (None, &[][..]) };
        let list = parts(names, v, single, hidden);
        ui.set_ink_text(ss(list.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(" · ")));
        ui.set_ink_parts(model(list.into_iter().map(|(text, strong)| crate::InkPart { text: ss(text), strong }).collect()));
    }
}

/// C, M, Y, K, or the name of a spot color.
pub(super) fn short_ink(n: &str) -> &str {
    match n {
        "Cyan" => "C",
        "Magenta" => "M",
        "Yellow" => "Y",
        "Black" => "K",
        o => o,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn shown_plates_stand_out() {
        let n: Vec<String> = ["Cyan", "Magenta", "Yellow", "Black", "Gold"].map(String::from).to_vec();
        let v = [70.0, 20.0, 10.0, 0.0, 0.0];
        let strong = |single: Option<&str>, hidden: &[String]| super::parts(&n, &v, single, hidden).into_iter().filter(|p| p.1).map(|p| p.0).collect::<Vec<_>>().join(" ");
        assert_eq!(strong(None, &[]), "C 70 M 20 Y 10 K 0");
        assert_eq!(strong(Some("Cyan"), &[]), "C 70");
        assert_eq!(strong(None, &["Cyan".into()]), "M 20 Y 10 K 0");
        // a single plate is shown even when it was switched off in the list
        assert_eq!(strong(Some("Gold"), &["Gold".into()]), "Gold 0");
        assert_eq!(super::parts(&n, &v, Some("Cyan"), &[]).len(), 4);
    }

    #[test]
    fn notes() {
        let n: Vec<String> = ["Cyan", "Magenta", "Yellow", "Black", "Gold"].map(String::from).to_vec();
        let f = |v: [f32; 5]| super::note(&n, &v, 300.0);
        assert_eq!(f([0.0; 5]), Some("ink_paper"));
        assert_eq!(f([0.0, 0.0, 0.0, 100.0, 0.0]), Some("ink_black"));
        assert_eq!(f([75.0, 68.0, 67.0, 80.0, 0.0]), Some("ink_rich"));
        assert_eq!(f([90.0, 80.0, 70.0, 80.0, 0.0]), Some("ink_much"));
        assert_eq!(f([100.0, 100.0, 100.0, 100.0, 0.0]), Some("ink_registration"));
        assert_eq!(f([0.0, 48.0, 86.0, 0.0, 0.0]), None);
        assert_eq!(f([0.0, 0.0, 0.0, 0.0, 80.0]), None);
    }
}
