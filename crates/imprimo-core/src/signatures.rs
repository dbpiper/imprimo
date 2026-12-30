//! Signatures for perfect (V2) and sewn binding: folding schemes found by folding the
//! sheet virtually, and how the pages of a book split into signatures.
//!
//! Check for students: pages next to each other across a spine fold add up to n + 1.

#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub col: usize, // 0 = left, as seen on the side with page 1
    pub row: usize, // 0 = bottom
    pub front: usize,
    pub back: usize,
    pub rot: i32, // 0 = upright, 180 = upside down
}

#[derive(Debug, Clone)]
pub struct Scheme {
    pub pages: usize,
    pub cols: usize,
    pub rows: usize,
    pub folds: &'static str,
    pub panels: Vec<Panel>,
    pub spine_cols: Vec<usize>,
    pub fold_order: Vec<(char, usize, usize)>, // (axis 'x'/'y', boundary index, fold number)
}

impl Scheme {
    pub fn at(&self, col: usize, row: usize) -> &Panel {
        self.panels.iter().find(|p| p.col == col && p.row == row).expect("panel")
    }

    /// The same folding mirrored left to right, for a spine on the right: the pages change
    /// their places, their content is not mirrored.
    pub fn mirrored(mut self) -> Scheme {
        for p in &mut self.panels {
            p.col = self.cols - 1 - p.col;
        }
        self.panels.sort_by_key(|p| (p.row, p.col));
        for b in &mut self.spine_cols {
            *b = self.cols - *b;
        }
        self.spine_cols.sort();
        for (axis, b, _) in &mut self.fold_order {
            if *axis == 'x' {
                *b = self.cols - *b;
            }
        }
        self
    }
}

pub const SIZES: [usize; 4] = [32, 16, 8, 4];

fn folds(pages: usize) -> (usize, usize, &'static str) {
    match pages {
        4 => (2, 1, "v"),
        8 => (2, 2, "hv"),
        16 => (4, 2, "vhv"),
        32 => (4, 4, "hvhv"),
        _ => panic!("unsupported signature size {pages}"),
    }
}

type M2 = [i32; 4];
const I2: M2 = [1, 0, 0, 1];
const MX: M2 = [-1, 0, 0, 1];
const MY: M2 = [1, 0, 0, -1];

fn mul(a: M2, b: M2) -> M2 {
    [a[0] * b[0] + a[1] * b[2], a[0] * b[1] + a[1] * b[3], a[2] * b[0] + a[3] * b[2], a[2] * b[1] + a[3] * b[3]]
}

fn app(a: M2, v: (i32, i32)) -> (i32, i32) {
    (a[0] * v.0 + a[1] * v.1, a[2] * v.0 + a[3] * v.1)
}

fn det(a: M2) -> i32 {
    a[0] * a[3] - a[1] * a[2]
}

pub fn scheme(pages: usize) -> Scheme {
    let (cols, rows, folds) = folds(pages);
    // every panel: center in packet units, linear map front face → packet, layer (0 = bottom)
    struct St {
        x: f64,
        y: f64,
        l: M2,
        layer: i64,
    }
    let mut keys = vec![];
    let mut st = vec![];
    for c in 0..cols {
        for r in 0..rows {
            keys.push((c, r));
            st.push(St { x: c as f64 + 0.5, y: r as f64 + 0.5, l: I2, layer: 0 });
        }
    }
    let (mut w, mut h, mut n) = (cols as f64, rows as f64, 1i64);
    for f in folds.chars() {
        if f == 'v' {
            let a = w / 2.0;
            for p in st.iter_mut() {
                if p.x > a {
                    p.x = 2.0 * a - p.x;
                    p.l = mul(MX, p.l);
                    p.layer = 2 * n - 1 - p.layer;
                }
            }
            w = a;
        } else {
            let a = h / 2.0;
            for p in st.iter_mut() {
                if p.y > a {
                    p.y = 2.0 * a - p.y;
                    p.l = mul(MY, p.l);
                    p.layer = 2 * n - 1 - p.layer;
                }
            }
            h = a;
        }
        n *= 2;
    }

    let edge = |c: char| if c == 'v' { (1, 0) } else { (0, 1) };
    let fc: Vec<char> = folds.chars().collect();
    let spine = edge(*fc.last().unwrap());
    let head = if fc.len() > 1 { edge(fc[fc.len() - 2]) } else { (0, 1) };
    let mut best = None;
    'outer: for g in [[1, 0, 0, 1], [0, -1, 1, 0], [-1, 0, 0, -1], [0, 1, -1, 0]] {
        for f in [I2, MY] {
            let t = mul(f, g);
            if app(t, spine) == (-1, 0) && app(t, head) == (0, 1) {
                best = Some(t);
                break 'outer;
            }
        }
    }
    let best = best.expect("orientation");
    let flip = det(best) < 0;

    let mut raw = vec![];
    for (k, p) in keys.iter().zip(st.iter()) {
        let layer = if flip { n - 1 - p.layer } else { p.layer };
        let leaf = (n - layer) as usize;
        let l = mul(best, p.l);
        let up = det(l) > 0;
        let (pf, pb) = if up { (2 * leaf - 1, 2 * leaf) } else { (2 * leaf, 2 * leaf - 1) };
        let lf = if up { l } else { mul(MX, l) };
        let u = app([lf[0], lf[2], lf[1], lf[3]], (0, 1));
        let rot = if u.1 == 1 { 0 } else { 180 };
        raw.push((*k, pf, pb, rot));
    }
    let one_on_front = raw.iter().any(|r| r.1 == 1);
    let mut panels: Vec<Panel> = raw
        .into_iter()
        .map(|((c, r), pf, pb, rot)| {
            if one_on_front {
                Panel { col: c, row: r, front: pf, back: pb, rot }
            } else {
                Panel { col: cols - 1 - c, row: r, front: pb, back: pf, rot }
            }
        })
        .collect();
    panels.sort_by_key(|p| (p.row, p.col));

    let mut sch = Scheme { pages, cols, rows, folds, panels, spine_cols: vec![], fold_order: vec![] };
    for b in 1..cols {
        if sch.at(b - 1, 0).front + sch.at(b, 0).front == pages + 1 {
            sch.spine_cols.push(b);
        }
    }
    let (mut cv, mut ch) = (0u32, 0u32);
    for (i, f) in fc.iter().enumerate() {
        let k = if *f == 'v' { cv } else { ch };
        if *f == 'v' { cv += 1 } else { ch += 1 }
        let nn = if *f == 'v' { cols } else { rows };
        let step = nn / 2usize.pow(k + 1);
        for j in 0..2usize.pow(k) {
            sch.fold_order.push((if *f == 'v' { 'x' } else { 'y' }, step * (2 * j + 1), i + 1));
        }
    }
    sch
}

/// Pages of every signature: as many of `size` as possible, the rest in smaller ones.
pub fn split(total: usize, size: usize) -> Vec<usize> {
    let mut out = vec![];
    let mut rest = total;
    for s in SIZES.iter().filter(|&&x| x <= size) {
        while rest >= *s {
            out.push(*s);
            rest -= s;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spine_sums() {
        for k in SIZES {
            let sc = scheme(k);
            let mut seen: Vec<usize> = sc.panels.iter().flat_map(|p| [p.front, p.back]).collect();
            seen.sort();
            assert_eq!(seen, (1..=k).collect::<Vec<_>>());
            assert!(!sc.spine_cols.is_empty());
        }
        assert_eq!(split(104, 16), vec![16, 16, 16, 16, 16, 16, 8]);
    }

    #[test]
    fn mirrored_for_a_spine_on_the_right() {
        for k in SIZES {
            let (a, b) = (scheme(k), scheme(k).mirrored());
            for p in &a.panels {
                let q = b.at(a.cols - 1 - p.col, p.row);
                assert_eq!((q.front, q.back, q.rot), (p.front, p.back, p.rot));
            }
            // the pages at every spine fold still add up to k + 1
            for &s in &b.spine_cols {
                assert_eq!(b.at(s - 1, 0).front + b.at(s, 0).front, k + 1);
            }
            assert_eq!(a.spine_cols.len(), b.spine_cols.len());
            // the first page is left of its spine fold: read right to left
            let one = b.panels.iter().find(|p| p.front == 1).unwrap();
            let right = if one.rot == 0 { one.col + 1 } else { one.col };
            assert!(b.spine_cols.contains(&right), "{k}");
        }
    }
}
