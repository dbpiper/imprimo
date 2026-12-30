//! RGB → CMYK through ICC profiles: relative colorimetric with black point compensation,
//! the way InDesign and Acrobat do it. A 33 × 33 × 33 grid is computed once per source
//! profile, colors are interpolated in it.

use moxcms::{ColorProfile, DataColorSpace, Layout, RenderingIntent, ToneReprCurve, TransformOptions};

use crate::pdfinfo::BUNDLED_ICC;

const N: usize = 33;
const GAMMA: f32 = 1.8;

/// Where an RGB color comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum RgbSource {
    /// DeviceRGB, or a profile that can't be read
    Srgb,
    Icc(Vec<u8>),
    /// CalRGB: white point, gamma, matrix (columns XYZ of R, G, B)
    Cal { white: [f64; 3], gamma: [f64; 3], matrix: [f64; 9] },
}

/// The CMYK output profile of the conversion.
pub struct Target {
    profile: ColorProfile,
    /// the Lab → CMYK table of the usual (ICC v2) print profiles, read exactly;
    /// other profiles go through moxcms
    table: Option<LabTable>,
    /// luminance of the darkest printable color: black point compensation
    black: f32,
}

/// One source profile into the target: CMYK 0..1 at every grid point.
pub struct Grid {
    v: Vec<[f32; 4]>,
}

fn opts() -> TransformOptions {
    TransformOptions { rendering_intent: RenderingIntent::RelativeColorimetric, ..Default::default() }
}

/// A wide RGB space between the profiles (ProPhoto primaries, D50, plain gamma).
fn wide() -> ColorProfile {
    let mut p = ColorProfile::new_pro_photo_rgb();
    let trc = Some(ToneReprCurve::Parametric(vec![GAMMA]));
    p.red_trc = trc.clone();
    p.green_trc = trc.clone();
    p.blue_trc = trc;
    p
}

impl Target {
    /// None: not a CMYK profile that can be printed to.
    pub fn new(icc: &[u8]) -> Option<Target> {
        let profile = ColorProfile::new_from_slice(icc).ok()?;
        if profile.color_space != DataColorSpace::Cmyk {
            return None;
        }
        let mut t = Target { profile, table: LabTable::read(icc), black: 0.0 };
        // the darkest color the profile makes of black, seen again as light
        let ink = t.wide_to_cmyk(&[0.0, 0.0, 0.0])?;
        let back = t.profile.create_transform_f32(Layout::Rgba, &wide(), Layout::Rgb, opts()).ok()?;
        let mut rgb = [0f32; 3];
        back.transform(&ink[0], &mut rgb).ok()?;
        let lin = rgb.map(|v| v.clamp(0.0, 1.0).powf(GAMMA));
        t.black = (0.288 * lin[0] + 0.7119 * lin[1] + 0.0001 * lin[2]).clamp(0.0, 0.2);
        Some(t)
    }

    pub fn bundled() -> Target {
        Target::new(BUNDLED_ICC).expect("bundled profile")
    }

    fn wide_to_cmyk(&self, wide_rgb: &[f32]) -> Option<Vec<[f32; 4]>> {
        if let Some(t) = &self.table {
            return Some(wide_rgb.chunks_exact(3).map(|c| t.cmyk(wide_to_lab([c[0], c[1], c[2]]))).collect());
        }
        let tr = wide().create_transform_f32(Layout::Rgb, &self.profile, Layout::Rgba, opts()).ok()?;
        let mut out = vec![0f32; wide_rgb.len() / 3 * 4];
        tr.transform(wide_rgb, &mut out).ok()?;
        Some(out.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]].map(|v| v.clamp(0.0, 1.0))).collect())
    }

    /// None: the source profile can't be used.
    pub fn grid(&self, src: &RgbSource) -> Option<Grid> {
        let mut rgb = Vec::with_capacity(N * N * N * 3);
        let at = |i: usize| i as f32 / (N - 1) as f32;
        for r in 0..N {
            for g in 0..N {
                for b in 0..N {
                    rgb.extend([at(r), at(g), at(b)]);
                }
            }
        }
        let mut w = match src {
            RgbSource::Cal { white, gamma, matrix } => cal_to_wide(&rgb, white, gamma, matrix)?,
            _ => {
                let p = match src {
                    RgbSource::Icc(d) => ColorProfile::new_from_slice(d).ok()?,
                    _ => ColorProfile::new_srgb(),
                };
                if p.color_space != DataColorSpace::Rgb {
                    return None;
                }
                let tr = p.create_transform_f32(Layout::Rgb, &wide(), Layout::Rgb, opts()).ok()?;
                let mut out = vec![0f32; rgb.len()];
                tr.transform(&rgb, &mut out).ok()?;
                out
            }
        };
        // black point compensation: the source black lands on the darkest printable color;
        // white is (1, 1, 1) here, so it is a plain lift of the linear values
        for v in &mut w {
            let lin = v.clamp(0.0, 1.0).powf(GAMMA);
            *v = (lin * (1.0 - self.black) + self.black).powf(1.0 / GAMMA);
        }
        let mut v = self.wide_to_cmyk(&w)?;
        *v.last_mut()? = [0.0; 4]; // white stays paper
        Some(Grid { v })
    }
}

/// Lab → CMYK of an ICC v2 profile (lut8 / lut16 in B2A1): curves, a grid, curves.
struct LabTable {
    /// lut16 scales Lab by 65280, lut8 by 255
    wide: bool,
    grid: usize,
    input: [Vec<f32>; 3],
    clut: Vec<[f32; 4]>,
    output: [Vec<f32>; 4],
}

fn curve(t: &[f32], x: f32) -> f32 {
    let p = x.clamp(0.0, 1.0) * (t.len() - 1) as f32;
    let i = (p as usize).min(t.len().saturating_sub(2));
    t[i] + (t[(i + 1).min(t.len() - 1)] - t[i]) * (p - i as f32)
}

impl LabTable {
    fn read(d: &[u8]) -> Option<LabTable> {
        let u32_at = |o: usize| d.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
        let u16_at = |o: usize| d.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize);
        if d.get(16..24)? != b"CMYKLab " || d[8] >= 4 {
            return None;
        }
        let tag = |sig: &[u8]| (0..u32_at(128)?.min(200)).map(|i| 132 + 12 * i).find(|o| d.get(*o..*o + 4) == Some(sig)).and_then(|o| u32_at(o + 4));
        let o = tag(b"B2A1").or_else(|| tag(b"B2A0"))?;
        let wide = match d.get(o..o + 4)? {
            b"mft2" => true,
            b"mft1" => false,
            _ => return None,
        };
        let grid = *d.get(o + 10)? as usize;
        if d[o + 8] != 3 || d[o + 9] != 4 || grid < 2 {
            return None;
        }
        let (n_in, n_out, start) = if wide { (u16_at(o + 48)?, u16_at(o + 50)?, o + 52) } else { (256, 256, o + 48) };
        if n_in < 2 || n_out < 2 {
            return None;
        }
        let count = 3 * n_in + grid.pow(3) * 4 + 4 * n_out;
        let v: Vec<f32> = if wide {
            d.get(start..start + count * 2)?.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]]) as f32 / 65535.0).collect()
        } else {
            d.get(start..start + count)?.iter().map(|b| *b as f32 / 255.0).collect()
        };
        let clut_at = 3 * n_in;
        let out_at = clut_at + grid.pow(3) * 4;
        Some(LabTable {
            wide,
            grid,
            input: [0, 1, 2].map(|i| v[i * n_in..(i + 1) * n_in].to_vec()),
            clut: v[clut_at..out_at].chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect(),
            output: [0, 1, 2, 3].map(|i| v[out_at + i * n_out..out_at + (i + 1) * n_out].to_vec()),
        })
    }

    fn cmyk(&self, lab: [f32; 3]) -> [f32; 4] {
        let k = if self.wide { 65280.0 / 65535.0 } else { 1.0 };
        let ab = |v: f32| if self.wide { (v + 128.0) * 256.0 / 65535.0 } else { (v + 128.0) / 255.0 };
        let enc = [lab[0] / 100.0 * k, ab(lab[1]), ab(lab[2])];
        let c = interpolate(&self.clut, self.grid, [0, 1, 2].map(|i| curve(&self.input[i], enc[i])));
        [0, 1, 2, 3].map(|i| curve(&self.output[i], c[i]).clamp(0.0, 1.0))
    }
}

fn wide_to_lab(c: [f32; 3]) -> [f32; 3] {
    let l = c.map(|v| (v.clamp(0.0, 1.0) as f64).powf(GAMMA as f64));
    let xyz = mul(&WIDE_TO_XYZ, l);
    let f = [0, 1, 2].map(|i| {
        let t = xyz[i] / D50[i];
        if t > 216.0 / 24389.0 { t.cbrt() } else { (24389.0 / 27.0 * t + 16.0) / 116.0 }
    });
    [116.0 * f[1] - 16.0, 500.0 * (f[0] - f[1]), 200.0 * (f[1] - f[2])].map(|v| v as f32)
}

type M3 = [[f64; 3]; 3];

fn mul(a: &M3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| a[i][0] * v[0] + a[i][1] * v[1] + a[i][2] * v[2])
}

const D50: [f64; 3] = [0.9642, 1.0, 0.8249];
const XYZ_TO_WIDE: M3 = [[1.3459433, -0.2556075, -0.0511118], [-0.5445989, 1.5081673, 0.0205351], [0.0, 0.0, 1.2118128]];
const WIDE_TO_XYZ: M3 = [[0.7976749, 0.1351917, 0.0313534], [0.2880402, 0.7118741, 0.0000857], [0.0, 0.0, 0.8252100]];
const BRADFORD: M3 = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
const BRADFORD_INV: M3 = [[0.9869929, -0.1470543, 0.1599627], [0.4323053, 0.5183603, 0.0492912], [-0.0085287, 0.0400428, 0.9684867]];

fn cal_to_wide(rgb: &[f32], white: &[f64; 3], gamma: &[f64; 3], m: &[f64; 9]) -> Option<Vec<f32>> {
    if white.iter().any(|v| *v <= 0.0) {
        return None;
    }
    let (from, to) = (mul(&BRADFORD, *white), mul(&BRADFORD, D50));
    let mut out = Vec::with_capacity(rgb.len());
    for c in rgb.chunks_exact(3) {
        let l = [0, 1, 2].map(|i| (c[i] as f64).powf(gamma[i]));
        let xyz = [0, 1, 2].map(|i| m[i] * l[0] + m[i + 3] * l[1] + m[i + 6] * l[2]);
        let cone = mul(&BRADFORD, xyz);
        let xyz = mul(&BRADFORD_INV, [0, 1, 2].map(|i| cone[i] * to[i] / from[i]));
        out.extend(mul(&XYZ_TO_WIDE, xyz).map(|v| v.clamp(0.0, 1.0).powf(1.0 / GAMMA as f64) as f32));
    }
    Some(out)
}

/// Tetrahedral interpolation in an n × n × n grid (the first value changes slowest):
/// grays stay even.
fn interpolate(v: &[[f32; 4]], n: usize, p: [f32; 3]) -> [f32; 4] {
    let mut i = [0usize; 3];
    let mut f = [0f32; 3];
    for k in 0..3 {
        let x = p[k].clamp(0.0, 1.0) * (n - 1) as f32;
        i[k] = (x as usize).min(n - 2);
        f[k] = x - i[k] as f32;
    }
    let step = [n * n, n, 1];
    let mut order = [0usize, 1, 2];
    if f[order[0]] < f[order[1]] {
        order.swap(0, 1);
    }
    if f[order[1]] < f[order[2]] {
        order.swap(1, 2);
    }
    if f[order[0]] < f[order[1]] {
        order.swap(0, 1);
    }
    let mut at = i[0] * step[0] + i[1] * step[1] + i[2];
    let mut prev = 1.0;
    let mut out = [0f32; 4];
    for k in 0..4 {
        let next = if k < 3 { f[order[k]] } else { 0.0 };
        let w = prev - next;
        for (o, x) in out.iter_mut().zip(&v[at]) {
            *o += w * x;
        }
        if k < 3 && next > 0.0 {
            at += step[order[k]];
        } else {
            break;
        }
        prev = next;
    }
    out
}

impl Grid {
    /// RGB 0..1 → CMYK 0..1
    pub fn cmyk(&self, rgb: [f32; 3]) -> [f32; 4] {
        interpolate(&self.v, N, rgb)
    }

    /// Text, lines and areas: black is printed with black ink only.
    pub fn vector(&self, rgb: [f32; 3]) -> [f32; 4] {
        if rgb.iter().all(|v| *v <= 0.001) { [0.0, 0.0, 0.0, 1.0] } else { self.cmyk(rgb) }
    }

    /// 8-bit RGB pixels → 8-bit CMYK.
    pub fn pixels(&self, rgb: &[u8]) -> Vec<u8> {
        let n = rgb.len() / 3;
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).clamp(1, 8);
        let part = n.div_ceil(threads).max(65536);
        let mut out = vec![0u8; n * 4];
        std::thread::scope(|sc| {
            for (src, dst) in rgb[..n * 3].chunks(part * 3).zip(out.chunks_mut(part * 4)) {
                sc.spawn(move || {
                    let (mut last, mut ink) = ([255u8; 3], [0u8; 4]);
                    for (s, d) in src.chunks_exact(3).zip(dst.chunks_exact_mut(4)) {
                        if s != last {
                            last = [s[0], s[1], s[2]];
                            ink = self.cmyk(last.map(|v| v as f32 / 255.0)).map(|v| (v * 255.0 + 0.5) as u8);
                        }
                        d.copy_from_slice(&ink);
                    }
                });
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference: LittleCMS, sRGB → FOGRA39, relative colorimetric + black point compensation.
    #[test]
    fn matches_littlecms() {
        let g = Target::bundled().grid(&RgbSource::Srgb).unwrap();
        for (rgb, want) in [
            ([0, 214, 90], [67.1, 0.0, 78.0, 0.0]),
            ([20, 60, 255], [86.7, 74.1, 0.0, 0.0]),
            ([255, 0, 170], [5.9, 90.6, 0.0, 0.0]),
            ([255, 122, 0], [0.0, 62.0, 94.9, 0.4]),
            ([0, 0, 0], [85.5, 79.2, 53.7, 98.0]),
            ([128, 128, 128], [50.6, 41.2, 40.8, 16.9]),
            ([30, 30, 30], [79.6, 72.2, 61.6, 82.7]),
            ([200, 180, 160], [24.3, 28.2, 37.3, 2.4]),
        ] {
            let c = g.cmyk(rgb.map(|v: i32| v as f32 / 255.0)).map(|v| v * 100.0);
            eprintln!("{rgb:?} {c:.1?} {want:?}");
            assert!(c.iter().zip(want).all(|(a, b): (&f32, f32)| (a - b).abs() < 2.0), "{rgb:?}: {c:.1?}, expected {want:?}");
        }
    }

    #[test]
    fn white_is_paper_and_black_is_k() {
        let g = Target::bundled().grid(&RgbSource::Srgb).unwrap();
        assert_eq!(g.cmyk([1.0; 3]), [0.0; 4]);
        assert_eq!(g.vector([0.0; 3]), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(g.pixels(&[255, 255, 255]), [0, 0, 0, 0]);
    }

    #[test]
    fn calrgb_with_srgb_values_is_like_srgb() {
        let t = Target::bundled();
        let cal = RgbSource::Cal {
            white: [0.9505, 1.0, 1.089],
            gamma: [2.2; 3],
            matrix: [0.4124, 0.2126, 0.0193, 0.3576, 0.7152, 0.1192, 0.1805, 0.0722, 0.9505],
        };
        let (a, b) = (t.grid(&cal).unwrap(), t.grid(&RgbSource::Srgb).unwrap());
        for c in [[0.8, 0.2, 0.3], [0.2, 0.6, 0.9], [0.5, 0.5, 0.5]] {
            assert!(a.cmyk(c).iter().zip(b.cmyk(c)).all(|(x, y)| (x - y).abs() < 0.03), "{:?} {:?}", a.cmyk(c), b.cmyk(c));
        }
    }

    #[test]
    fn a_target_must_be_cmyk() {
        assert!(Target::new(b"no profile").is_none());
        assert!(Target::new(&ColorProfile::new_srgb().encode().unwrap()).is_none());
    }
}
