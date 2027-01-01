//! The back correction from what is seen on the calibration sheet, and the part of a plan
//! that goes to the printer.

use crate::plan::Plan;
use crate::settings::Settings;

/// Distance of the outer targets of the calibration sheet from its edge, in mm.
pub const EDGE: f64 = 12.0;

/// Where the back's crosses lie against the front's, in mm, looking at the back: `x` to the
/// right (the same for both), `l` and `r` up at the left and the right cross.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Seen {
    pub x: f64,
    pub l: f64,
    pub r: f64,
}

impl Seen {
    /// How far the back has to move: right (mm), up (mm), turn counter-clockwise (degrees).
    pub fn change(&self, sheet_w_mm: f64) -> (f64, f64, f64) {
        let dist = (sheet_w_mm - 2.0 * EDGE).max(1.0);
        // + 0.0: no "-0"
        (-self.x + 0.0, -(self.l + self.r) / 2.0 + 0.0, -((self.r - self.l) / dist).atan().to_degrees() + 0.0)
    }

    /// The correction that puts the crosses on each other; the sheet was printed with the
    /// correction that is in `s`.
    pub fn corrected(&self, s: &Settings, sheet_w_mm: f64) -> (f64, f64, f64) {
        let (x, y, a) = self.change(sheet_w_mm);
        let r = |v: f64, max: f64| ((v * 100.0).round() / 100.0).clamp(-max, max) + 0.0;
        (r(s.back_dx + x, 10.0), r(s.back_dy + y, 10.0), r(s.back_rot + a, 2.0))
    }
}

/// The plan with only these sheets (numbers from 1) and, with `back`, only their fronts or
/// backs. Sheet numbers in the info line stay as they are in the whole job.
pub fn part_of(plan: &Plan, sheets: &[usize], back: Option<bool>) -> Plan {
    let mut p = plan.clone();
    p.sides.retain(|s| sheets.contains(&s.sheet_no) && back.is_none_or(|b| s.is_back == b));
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{apply, mm, to_mm};
    use crate::render::back_correction;

    /// A printer that moves and turns the back: after the correction the crosses fit.
    #[test]
    fn correction_removes_the_error() {
        let (w, h) = (450.0, 320.0);
        let (ex, ey, ea) = (1.2f64, -0.7f64, -0.15f64.to_radians());
        let press = |x: f64, y: f64| {
            let (cx, cy) = (x - w / 2.0, y - h / 2.0);
            (w / 2.0 + cx * ea.cos() - cy * ea.sin() + ex, h / 2.0 + cx * ea.sin() + cy * ea.cos() + ey)
        };
        let printed = |s: &Settings, x: f64, y: f64| {
            let (px, py) = match back_correction(s, mm(w), mm(h)) {
                Some(m) => apply(&m, mm(x), mm(y)),
                None => (mm(x), mm(y)),
            };
            press(to_mm(px), to_mm(py))
        };
        let look = |s: &Settings| {
            let (l, r) = (printed(s, EDGE, h / 2.0), printed(s, w - EDGE, h / 2.0));
            Seen { x: (l.0 - EDGE + r.0 - w + EDGE) / 2.0, l: l.1 - h / 2.0, r: r.1 - h / 2.0 }
        };
        let mut s = Settings::default();
        let first = look(&s);
        assert!(first.x > 1.0 && first.r < first.l);
        for _ in 0..2 {
            (s.back_dx, s.back_dy, s.back_rot) = look(&s).corrected(&s, w);
        }
        let left = look(&s);
        assert!(left.x.abs() < 0.02 && left.l.abs() < 0.05 && left.r.abs() < 0.05, "{left:?}");
        assert_eq!(Seen::default().corrected(&s, w), (s.back_dx, s.back_dy, s.back_rot));
    }
}
