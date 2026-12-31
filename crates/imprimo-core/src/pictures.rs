//! JPG and PNG pictures as pages: every picture becomes one page of a new PDF with the
//! trimmed size the user chose, the rest of Imprimo works with it like with any other PDF.
//!
//! The picture itself is not changed. JPG data goes into the PDF as it is (no second
//! compression), PNG without transparency too; PNG with transparency keeps its pixels and
//! gets a soft mask. Data about the photo (place, camera) is left out.

use std::io::{Cursor, Read, Write};
use std::path::Path;

use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};

use crate::geom::{chain, mm, Matrix};
use crate::pdf::{name, real, rect_obj};

/// One picture of the job: where it lies on the piece.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Picture {
    pub path: String,
    /// −1 … 1: which part stays when the picture is bigger than the piece (0 = the middle)
    pub ox: f64,
    pub oy: f64,
    /// quarter turns clockwise
    pub rot: u8,
}

impl Picture {
    pub fn new(path: &str) -> Self {
        Picture { path: path.into(), ox: 0.0, oy: 0.0, rot: 0 }
    }
}

/// Pictures with the size of the piece in mm.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PictureJob {
    pub w: f64,
    pub h: f64,
    /// true: the picture fills the piece and its rest is cut off; false: all of it is shown
    pub cover: bool,
    pub bleed: f64,
    pub items: Vec<Picture>,
}

/// Where a picture lies, in mm from the top left corner of the trimmed piece (y down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// how far it can be moved to each side
    pub free_x: f64,
    pub free_y: f64,
    pub ppi: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Jpg,
    Png,
}

/// What is known without decoding the picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub kind: Kind,
    /// pixels as stored
    pub px: (u32, u32),
    /// EXIF orientation, 1–8
    pub orient: u8,
    /// color channels: 1 gray, 3 RGB, 4 CMYK
    pub channels: u8,
    pub alpha: bool,
}

impl Info {
    /// Pixels as the picture is seen, turned by `rot` quarters.
    pub fn seen(&self, rot: u8) -> (u32, u32) {
        if (self.orient >= 5) != (rot % 2 == 1) { (self.px.1, self.px.0) } else { self.px }
    }
}

impl PictureJob {
    /// The bleed that is used: a picture shown whole has white around it.
    pub fn bleed_used(&self) -> f64 {
        if self.cover { self.bleed.max(0.0) } else { 0.0 }
    }

    pub fn place(&self, pic: &Picture, info: &Info) -> Place {
        let (pw, ph) = info.seen(pic.rot);
        let (pw, ph) = (pw.max(1) as f64, ph.max(1) as f64);
        let b = self.bleed_used();
        let (tw, th) = (self.w + 2.0 * b, self.h + 2.0 * b);
        let s = if self.cover { (tw / pw).max(th / ph) } else { (tw / pw).min(th / ph) };
        let (w, h) = (pw * s, ph * s);
        let (free_x, free_y) = (((w - tw) / 2.0).max(0.0), ((h - th) / 2.0).max(0.0));
        Place {
            x: (self.w - w) / 2.0 + pic.ox.clamp(-1.0, 1.0) * free_x,
            y: (self.h - h) / 2.0 + pic.oy.clamp(-1.0, 1.0) * free_y,
            w,
            h,
            free_x,
            free_y,
            ppi: 25.4 / s,
        }
    }
}

/// JPG or PNG by its first bytes (the ending of the name can lie).
pub fn is_picture(path: &str) -> bool {
    let mut head = [0u8; 8];
    std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).map(|n| kind_of(&head[..n]).is_some()).unwrap_or(false)
}

fn kind_of(b: &[u8]) -> Option<Kind> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Kind::Jpg)
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Kind::Png)
    } else {
        None
    }
}

pub fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(Path::new(path)).map_err(|e| e.to_string())
}

pub fn info(data: &[u8]) -> Result<Info, String> {
    match kind_of(data).ok_or("JPG, PNG")? {
        Kind::Jpg => Ok(jpg(data)?.info),
        Kind::Png => {
            let r = png_reader(data)?;
            let i = r.info();
            let gray = matches!(i.color_type, png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha);
            let alpha = i.trns.is_some() || matches!(i.color_type, png::ColorType::Rgba | png::ColorType::GrayscaleAlpha);
            Ok(Info { kind: Kind::Png, px: (i.width, i.height), orient: 1, channels: if gray { 1 } else { 3 }, alpha })
        }
    }
}

// ------------------------------------------------------------------ JPG

struct Jpg {
    info: Info,
    adobe: bool,
    icc: Vec<u8>,
    /// the file without EXIF, thumbnails and comments
    clean: Vec<u8>,
}

fn jpg(data: &[u8]) -> Result<Jpg, String> {
    const BAD: &str = "JPG";
    let be = |i: usize| -> Option<usize> { Some(u16::from_be_bytes([*data.get(i)?, *data.get(i + 1)?]) as usize) };
    let mut clean = vec![0xFF, 0xD8];
    let (mut px, mut channels, mut orient, mut adobe) = (None, 3u8, 1u8, false);
    let mut icc: Vec<(u8, &[u8])> = vec![];
    let mut i = 2;
    loop {
        // markers may be padded with more FF
        while data.get(i) == Some(&0xFF) && data.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        if data.get(i) != Some(&0xFF) {
            return Err(BAD.into());
        }
        let m = *data.get(i + 1).ok_or(BAD)?;
        if m == 0xDA {
            clean.extend_from_slice(&data[i..]); // the picture itself, to the end
            break;
        }
        let len = be(i + 2).ok_or(BAD)?;
        let seg = data.get(i + 4..i + 2 + len).ok_or(BAD)?;
        let mut keep = true;
        match m {
            0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => {
                if seg.len() < 6 || seg[0] != 8 {
                    return Err(BAD.into());
                }
                let (h, w) = (u16::from_be_bytes([seg[1], seg[2]]) as u32, u16::from_be_bytes([seg[3], seg[4]]) as u32);
                channels = seg[5];
                px = Some((w, h));
            }
            0xE1 => {
                if let Some(t) = seg.strip_prefix(b"Exif\0\0") {
                    orient = exif_orientation(t).unwrap_or(orient);
                }
                keep = false;
            }
            0xE2 => {
                if let Some(p) = seg.strip_prefix(b"ICC_PROFILE\0") {
                    if p.len() > 2 {
                        icc.push((p[0], &p[2..]));
                    }
                }
                keep = false;
            }
            0xEE => adobe |= seg.starts_with(b"Adobe"),
            0xE3..=0xED | 0xEF | 0xFE => keep = false,
            _ => {}
        }
        if keep {
            clean.extend_from_slice(&data[i..i + 2 + len]);
        }
        i += 2 + len;
    }
    let px = px.filter(|p| p.0 > 0 && p.1 > 0).ok_or(BAD)?;
    if !matches!(channels, 1 | 3 | 4) {
        return Err(BAD.into());
    }
    icc.sort_by_key(|p| p.0);
    let icc: Vec<u8> = icc.iter().flat_map(|p| p.1.iter().copied()).collect();
    Ok(Jpg { info: Info { kind: Kind::Jpg, px, orient, channels, alpha: false }, adobe, icc, clean })
}

fn exif_orientation(t: &[u8]) -> Option<u8> {
    let le = t.starts_with(b"II");
    let u16_at = |i: usize| -> Option<u16> {
        let b = [*t.get(i)?, *t.get(i + 1)?];
        Some(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let u32_at = |i: usize| -> Option<usize> {
        let b: [u8; 4] = t.get(i..i.checked_add(4)?)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) } as usize)
    };
    let ifd = u32_at(4)?;
    for k in 0..u16_at(ifd)? as usize {
        let e = ifd + 2 + 12 * k;
        if u16_at(e)? == 0x0112 {
            return Some(u16_at(e + 8)? as u8).filter(|o| (1..=8).contains(o));
        }
    }
    None
}

// ------------------------------------------------------------------ PNG

fn png_reader(data: &[u8]) -> Result<png::Reader<Cursor<&[u8]>>, String> {
    png::Decoder::new(Cursor::new(data)).read_info().map_err(|e| e.to_string())
}

/// The compressed rows of a PNG, one after another: PDF reads them as they are.
fn png_rows(data: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    let mut i = 8;
    while let Some(h) = data.get(i..i + 8) {
        let len = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
        let Some(body) = i.checked_add(8 + len).and_then(|e| data.get(i + 8..e)) else { break };
        if &h[4..8] == b"IDAT" {
            out.extend_from_slice(body);
        }
        i += len + 12;
    }
    out
}

/// 8-bit pixels: (width, height, channels with alpha last, data).
fn png_pixels(data: &[u8]) -> Result<(u32, u32, usize, Vec<u8>), String> {
    let mut d = png::Decoder::new(Cursor::new(data));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("PNG")?];
    let f = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(f.buffer_size());
    Ok((f.width, f.height, f.color_type.samples(), buf))
}

fn flate(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
    let _ = e.write_all(data);
    e.finish().unwrap_or_default()
}

// ------------------------------------------------------------------ PDF

/// The color space: the picture's own profile, sRGB for RGB without one.
fn space(doc: &mut Document, channels: u8, icc: &[u8], srgb: &mut Option<ObjectId>) -> Object {
    match channels {
        1 => return name("DeviceGray"),
        4 => return name("DeviceCMYK"),
        _ => {}
    }
    let own = icc.len() > 128 && &icc[16..20] == b"RGB ";
    let id = if own {
        doc.add_object(profile(icc))
    } else {
        match *srgb {
            Some(id) => id,
            None => {
                let Ok(p) = moxcms::ColorProfile::new_srgb().encode() else { return name("DeviceRGB") };
                *srgb.insert(doc.add_object(profile(&p)))
            }
        }
    };
    vec![name("ICCBased"), Object::Reference(id)].into()
}

fn profile(icc: &[u8]) -> Stream {
    Stream::new(dictionary! { "N" => 3, "Alternate" => "DeviceRGB", "Filter" => "FlateDecode" }, flate(icc))
}

fn image_dict(w: u32, h: u32, bits: u8, cs: Object) -> Dictionary {
    dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64,
        "BitsPerComponent" => bits as i64, "ColorSpace" => cs,
    }
}

fn add_image(doc: &mut Document, data: &[u8], srgb: &mut Option<ObjectId>) -> Result<(ObjectId, Info), String> {
    if kind_of(data) == Some(Kind::Jpg) {
        let j = jpg(data)?;
        let cs = space(doc, j.info.channels, &j.icc, srgb);
        let mut d = image_dict(j.info.px.0, j.info.px.1, 8, cs);
        d.set("Filter", name("DCTDecode"));
        if j.info.channels == 4 && j.adobe {
            // Adobe programs store CMYK upside down
            d.set("Decode", Object::Array([1, 0, 1, 0, 1, 0, 1, 0].map(Object::Integer).to_vec()));
        }
        return Ok((doc.add_object(Stream::new(d, j.clean).with_compression(false)), j.info));
    }
    let inf = info(data)?;
    let (w, h) = inf.px;
    let r = png_reader(data)?;
    let i = r.info();
    let icc = i.icc_profile.as_deref().unwrap_or(&[]).to_vec();
    let cs = space(doc, inf.channels, &icc, srgb);
    if !inf.alpha && !i.interlaced {
        let bits = i.bit_depth as u8;
        let cs = match (i.color_type, &i.palette) {
            (png::ColorType::Indexed, Some(p)) => vec![name("Indexed"), cs, Object::Integer((p.len() / 3) as i64 - 1), Object::String(p.to_vec(), lopdf::StringFormat::Hexadecimal)].into(),
            _ => cs,
        };
        let colors = if i.color_type == png::ColorType::Rgb { 3 } else { 1 };
        let mut d = image_dict(w, h, bits, cs);
        d.set("Filter", name("FlateDecode"));
        d.set("DecodeParms", dictionary! { "Predictor" => 15, "Colors" => colors, "BitsPerComponent" => bits as i64, "Columns" => w as i64 });
        return Ok((doc.add_object(Stream::new(d, png_rows(data)).with_compression(false)), inf));
    }
    drop(r);
    let (w, h, n, px) = png_pixels(data)?;
    let (color, alpha) = if n == 2 || n == 4 {
        let (mut c, mut a) = (Vec::with_capacity(px.len()), Vec::with_capacity(px.len() / n));
        for p in px.chunks_exact(n) {
            c.extend_from_slice(&p[..n - 1]);
            a.push(p[n - 1]);
        }
        (c, a)
    } else {
        (px, vec![])
    };
    let mut d = image_dict(w, h, 8, cs);
    d.set("Filter", name("FlateDecode"));
    if alpha.iter().any(|a| *a != 255) {
        let mut m = image_dict(w, h, 8, name("DeviceGray"));
        m.set("Filter", name("FlateDecode"));
        let id = doc.add_object(Stream::new(m, flate(&alpha)).with_compression(false));
        d.set("SMask", Object::Reference(id));
    }
    Ok((doc.add_object(Stream::new(d, flate(&color)).with_compression(false)), inf))
}

/// The unit square of a stored picture → the unit square as it is seen (y up).
fn upright(orient: u8, rot: u8) -> Matrix {
    const CW: Matrix = [0.0, -1.0, 1.0, 0.0, 0.0, 1.0];
    let o: Matrix = match orient {
        2 => [-1.0, 0.0, 0.0, 1.0, 1.0, 0.0],
        3 => [-1.0, 0.0, 0.0, -1.0, 1.0, 1.0],
        4 => [1.0, 0.0, 0.0, -1.0, 0.0, 1.0],
        5 => [0.0, -1.0, -1.0, 0.0, 1.0, 1.0],
        6 => CW,
        7 => [0.0, 1.0, 1.0, 0.0, 0.0, 0.0],
        8 => [0.0, 1.0, -1.0, 0.0, 1.0, 0.0],
        _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };
    let mut ms = vec![o];
    ms.extend(std::iter::repeat_n(CW, (rot % 4) as usize));
    chain(&ms)
}

/// The PDF: one page for every picture, with TrimBox and bleed.
pub fn build(job: &PictureJob) -> Result<Document, String> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let mut srgb = None;
    let mut kids = vec![];
    let b = job.bleed_used();
    for pic in &job.items {
        let fail = |e: String| format!("{}: {e}", Path::new(&pic.path).file_name().unwrap_or_default().to_string_lossy());
        let data = read(&pic.path).map_err(fail)?;
        let (img, inf) = add_image(&mut doc, &data, &mut srgb).map_err(fail)?;
        let p = job.place(pic, &inf);
        let (pw, ph) = (mm(job.w + 2.0 * b), mm(job.h + 2.0 * b));
        // mm from the top left corner of the trim → points from the bottom left of the page
        let m = chain(&[upright(inf.orient, pic.rot), [mm(p.w), 0.0, 0.0, mm(p.h), mm(p.x + b), ph - mm(p.y + b + p.h)]]);
        let nums: Vec<String> = m.iter().map(|v| format!("{v:.5}")).collect();
        let content = format!("q 0 0 {pw:.5} {ph:.5} re W n {} cm /Im0 Do Q", nums.join(" "));
        let content = doc.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
        let media = rect_obj(&[0.0, 0.0, pw, ph]);
        let mut d = dictionary! {
            "Type" => "Page", "Parent" => pages, "MediaBox" => media.clone(), "BleedBox" => media, "Contents" => content,
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img } },
        };
        d.set("TrimBox", Object::Array(vec![real(mm(b)), real(mm(b)), real(pw - mm(b)), real(ph - mm(b))]));
        kids.push(Object::Reference(doc.add_object(d)));
    }
    if kids.is_empty() {
        return Err("JPG, PNG".into());
    }
    doc.objects.insert(pages, dictionary! { "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids }.into());
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", cat);
    Ok(doc)
}

// ------------------------------------------------------------------ on the screen

/// RGBA pixels for the panel.
#[derive(Clone)]
pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

/// The picture as it is seen (upright), at most `max` pixels on its longer side.
pub fn thumbnail(data: &[u8], max: u32) -> Result<Pixels, String> {
    let inf = info(data)?;
    let (w, h, px): (u32, u32, Vec<u8>) = match inf.kind {
        Kind::Jpg => {
            let mut d = jpeg_decoder::Decoder::new(data);
            let k = (max as f64 / inf.px.0.max(inf.px.1) as f64).min(1.0);
            let (w, h) = d.scale((inf.px.0 as f64 * k).ceil() as u16, (inf.px.1 as f64 * k).ceil() as u16).map_err(|e| e.to_string())?;
            let raw = d.decode().map_err(|e| e.to_string())?;
            let out = match inf.channels {
                1 => raw.iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
                4 => raw.chunks_exact(4).flat_map(|p| {
                    let v = |i: usize| ((255 - p[i] as u32) * (255 - p[3] as u32) / 255) as u8;
                    [v(0), v(1), v(2), 255]
                }).collect(),
                _ => raw.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            };
            (w as u32, h as u32, out)
        }
        Kind::Png => {
            let (w, h, n, raw) = png_pixels(data)?;
            let out = raw
                .chunks_exact(n)
                .flat_map(|p| match n {
                    1 => [p[0], p[0], p[0], 255],
                    2 => [p[0], p[0], p[0], p[1]],
                    3 => [p[0], p[1], p[2], 255],
                    _ => [p[0], p[1], p[2], p[3]],
                })
                .collect();
            (w, h, out)
        }
    };
    Ok(turn(&shrink(Pixels { w, h, data: px }, max), inf.orient, 0))
}

/// Smaller by averaging whole blocks of pixels.
pub fn shrink(p: Pixels, max: u32) -> Pixels {
    let k = p.w.max(p.h).div_ceil(max.max(1));
    if k <= 1 {
        return p;
    }
    let (w, h) = ((p.w / k).max(1), (p.h / k).max(1));
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (mut sum, mut n) = ([0u32; 4], 0u32);
            for yy in y * k..((y + 1) * k).min(p.h) {
                for xx in x * k..((x + 1) * k).min(p.w) {
                    let i = ((yy * p.w + xx) * 4) as usize;
                    let a = p.data[i + 3] as u32;
                    for c in 0..3 {
                        sum[c] += p.data[i + c] as u32 * a;
                    }
                    sum[3] += a;
                    n += 1;
                }
            }
            let a = sum[3].max(1);
            data.extend_from_slice(&[(sum[0] / a) as u8, (sum[1] / a) as u8, (sum[2] / a) as u8, (sum[3] / n.max(1)) as u8]);
        }
    }
    Pixels { w, h, data }
}

/// Turned like the page: EXIF orientation, then quarter turns clockwise.
pub fn turn(p: &Pixels, orient: u8, rot: u8) -> Pixels {
    let m = upright(orient, rot);
    if m == upright(1, 0) {
        return p.clone();
    }
    let (w, h) = if m[0].abs() < 0.5 { (p.h, p.w) } else { (p.w, p.h) };
    let mut data = vec![0; p.data.len()];
    for y in 0..p.h {
        for x in 0..p.w {
            let (u, v) = ((x as f64 + 0.5) / p.w as f64, 1.0 - (y as f64 + 0.5) / p.h as f64);
            let nx = ((m[0] * u + m[2] * v + m[4]) * w as f64) as u32;
            let ny = ((1.0 - (m[1] * u + m[3] * v + m[5])) * h as f64) as u32;
            let (i, j) = (((y * p.w + x) * 4) as usize, ((ny.min(h - 1) * w + nx.min(w - 1)) * 4) as usize);
            data[j..j + 4].copy_from_slice(&p.data[i..i + 4]);
        }
    }
    Pixels { w, h, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(file: &str, data: &[u8]) -> String {
        let p = std::env::temp_dir().join(format!("imprimo-test-{}-{file}", std::process::id()));
        std::fs::write(&p, data).unwrap();
        p.to_string_lossy().into_owned()
    }

    /// A JPG 40 × 20 with EXIF (orientation, a made-up place) and its left half red.
    fn jpg_file(orient: u8) -> Vec<u8> {
        let px: Vec<u8> = (0..800).flat_map(|i| if i % 40 < 20 { [220, 0, 0] } else { [0, 0, 220] }).collect();
        let mut j = vec![];
        jpeg_encoder::Encoder::new(&mut j, 95).encode(&px, 40, 20, jpeg_encoder::ColorType::Rgb).unwrap();
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
        exif.extend([orient, 0, 0, 0, 0, 0, 0]);
        exif.extend(b"GPS-SECRET");
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend(((exif.len() + 2) as u16).to_be_bytes());
        out.extend(exif);
        out.extend(&j[2..]);
        out
    }

    fn png_file(ct: png::ColorType, data: &[u8], w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![];
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(ct);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(data).unwrap();
        out
    }

    fn image_of(doc: &Document) -> Stream {
        doc.objects.values().filter_map(|o| o.as_stream().ok()).find(|s| s.dict.get(b"Subtype").and_then(|n| n.as_name()).is_ok_and(|n| n == b"Image") && s.dict.has(b"ColorSpace") && s.dict.get(b"ColorSpace").unwrap().as_array().is_ok()).unwrap().clone()
    }

    #[test]
    fn fills_the_piece_with_bleed() {
        let i = Info { kind: Kind::Jpg, px: (4032, 3024), orient: 1, channels: 3, alpha: false };
        let mut j = PictureJob { w: 150.0, h: 100.0, cover: true, bleed: 3.0, items: vec![] };
        let mut p = Picture::new("a.jpg");
        let a = j.place(&p, &i);
        assert!((a.w - 156.0).abs() < 1e-9 && a.x.abs() - 3.0 < 1e-9);
        assert_eq!(a.ppi.round(), 656.0);
        // moved to the end it still covers the bleed
        p.oy = 1.0;
        assert!((j.place(&p, &i).y + 3.0).abs() < 1e-9);
        p.oy = -1.0;
        let c = j.place(&p, &i);
        assert!((c.y + c.h - 103.0).abs() < 1e-9);
        // shown whole
        j.cover = false;
        let d = j.place(&p, &i);
        assert!((d.h - 100.0).abs() < 1e-9 && d.w < 150.0 && d.x > 0.0);
        // a photo turned in the phone
        assert_eq!(Info { orient: 6, ..i.clone() }.seen(0), (3024, 4032));
        assert_eq!(Info { orient: 6, ..i }.seen(1), (4032, 3024));
    }

    #[test]
    fn jpg_goes_in_unchanged_without_its_place() {
        let data = jpg_file(6);
        assert_eq!(info(&data).unwrap(), Info { kind: Kind::Jpg, px: (40, 20), orient: 6, channels: 3, alpha: false });
        let path = write("a.jpg", &data);
        assert!(is_picture(&path));
        let job = PictureJob { w: 50.0, h: 100.0, cover: true, bleed: 3.0, items: vec![Picture::new(&path)] };
        let doc = build(&job).unwrap();
        let s = image_of(&doc);
        // the compressed picture is byte for byte the same
        let sos = |d: &[u8]| d.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        assert_eq!(s.content[sos(&s.content)..], data[sos(&data)..]);
        assert!(!s.content.windows(10).any(|w| w == b"GPS-SECRET"));
        let a = crate::analyze::analyze(&doc, 0.0, false).unwrap();
        assert!(a[0].has_trim && (crate::geom::to_mm(a[0].vis_w) - 50.0).abs() < 0.01 && (crate::geom::to_mm(a[0].bleed_avail) - 3.0).abs() < 0.01);
        // orientation 6: the left side of the file is the top of the photo
        let t = thumbnail(&data, 100).unwrap();
        assert_eq!((t.w, t.h), (20, 40));
        assert!(t.data[0] > 150 && t.data[t.data.len() - 2] > 150);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn orientation_matches_the_pixels() {
        // the corner that is the top left of the file, for every EXIF value
        for (o, want) in [(1, (0, 0)), (2, (1, 0)), (3, (1, 1)), (4, (0, 1)), (5, (0, 0)), (6, (1, 0)), (7, (1, 1)), (8, (0, 1))] {
            let mut p = Pixels { w: 3, h: 2, data: vec![0; 24] };
            p.data[0] = 9;
            let t = turn(&p, o, 0);
            let i = t.data.iter().position(|v| *v == 9).unwrap() as u32 / 4;
            assert_eq!((i % t.w / (t.w - 1), i / t.w / (t.h - 1)), want, "orientation {o}");
        }
    }

    #[test]
    fn png_keeps_its_pixels() {
        let rgb: Vec<u8> = (0..300u32).map(|i| (i * 7 % 256) as u8).collect();
        let path = write("b.png", &png_file(png::ColorType::Rgb, &rgb, 10, 10));
        let job = |p: &str| PictureJob { w: 50.0, h: 50.0, cover: false, bleed: 3.0, items: vec![Picture::new(p)] };
        let s = image_of(&build(&job(&path)).unwrap());
        assert_eq!(s.decompressed_content().unwrap(), rgb);
        std::fs::remove_file(path).unwrap();
        // transparency becomes a soft mask
        let rgba: Vec<u8> = (0..100).flat_map(|i| [10, 20, 30, if i < 50 { 0 } else { 255 }]).collect();
        let data = png_file(png::ColorType::Rgba, &rgba, 10, 10);
        assert!(info(&data).unwrap().alpha);
        let path = write("c.png", &data);
        let doc = build(&job(&path)).unwrap();
        let s = image_of(&doc);
        assert_eq!(s.decompressed_content().unwrap()[..3], [10, 20, 30]);
        let m = doc.get_object(s.dict.get(b"SMask").unwrap().as_reference().unwrap()).unwrap().as_stream().unwrap().decompressed_content().unwrap();
        assert_eq!((m[0], m[99]), (0, 255));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn broken_files_are_refused() {
        assert!(info(b"%PDF-1.7").is_err());
        assert!(info(&jpg_file(1)[..30]).is_err());
        assert!(info(b"\x89PNG\r\n\x1a\n....").is_err());
        assert!(build(&PictureJob { w: 50.0, h: 50.0, cover: true, bleed: 3.0, items: vec![Picture::new("/none.jpg")] }).is_err());
    }
}
