//! RGB → CMYK (optional, on export): colors of text and vectors, images, gradients and
//! patterns. Vectors stay vectors; CMYK, gray, Lab and spot colors are not touched.
//! What can't be converted reliably stays as it is and is reported.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::sync::{Arc, Mutex};

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::color::{Grid, RgbSource, Target};
use crate::outline::lost_inline_image;
use crate::pdf::{as_array, as_dict, deref, dict_get, inherited, name, num, page_content, page_ids};
use crate::pdfinfo::{icc_info, SourceProfile, BUNDLED_ICC};
use crate::settings::Settings;

/// RGB that stays RGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kept {
    /// JPEG 2000 images
    Jpx,
    /// mesh gradients and gradients made by a program
    Gradient,
    /// other images (damaged, unusual)
    Image,
    /// page content that can't be written back
    Content,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CmykStats {
    pub images: usize,
    /// color settings of text and vectors
    pub colors: usize,
    pub gradients: usize,
    pub kept: BTreeMap<Kept, usize>,
}

impl CmykStats {
    pub fn add(&mut self, o: &CmykStats) {
        self.images += o.images;
        self.colors += o.colors;
        self.gradients += o.gradients;
        for (k, n) in &o.kept {
            *self.kept.entry(*k).or_default() += n;
        }
    }
}

/// The conversion into one output profile (shared by the export and the preview).
pub struct Cmyk {
    target: Target,
    /// name of the output profile
    pub desc: String,
    /// changes with the profile
    pub id: u64,
    grids: Mutex<Vec<(RgbSource, Option<Arc<Grid>>)>>,
}

impl Cmyk {
    pub fn new(icc: &[u8]) -> Option<Cmyk> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        icc.hash(&mut h);
        Some(Cmyk { target: Target::new(icc)?, desc: icc_info(icc, None)?.desc, id: h.finish(), grids: Mutex::new(vec![]) })
    }

    /// The profile the output is made for: the chosen one, the one in the source PDF, or
    /// the bundled FOGRA39 (also when the chosen one is not a CMYK print profile).
    pub fn for_export(s: &Settings, src: &Document, prof: &SourceProfile) -> Cmyk {
        let ex = crate::export::resolve_export(s, prof);
        let icc = match ex.intent.as_deref() {
            Some("icc") => ex.icc_bytes,
            Some("copy") => source_icc(src),
            _ => None,
        };
        icc.and_then(|d| Cmyk::new(&d)).unwrap_or_else(|| Cmyk::new(BUNDLED_ICC).expect("bundled profile"))
    }

    fn grid(&self, src: RgbSource) -> Arc<Grid> {
        let mut g = self.grids.lock().unwrap_or_else(|e| e.into_inner());
        let found = match g.iter().find(|(s, _)| *s == src) {
            Some((_, f)) => f.clone(),
            None => {
                let f = self.target.grid(&src).map(Arc::new);
                g.push((src, f.clone()));
                f
            }
        };
        drop(g);
        // a damaged profile: the usual meaning of RGB
        found.unwrap_or_else(|| self.grid(RgbSource::Srgb))
    }

    /// Converts all pages of `doc`.
    pub fn convert(&self, doc: &mut Document) -> CmykStats {
        let (edits, stats, next) = {
            let mut c = Conv { doc, cmyk: self, edits: HashMap::new(), frozen: HashSet::new(), done: HashSet::new(), inherited: HashMap::new(), stats: CmykStats::default(), next: doc.max_id };
            for p in page_ids(doc) {
                c.page(p);
            }
            for id in std::mem::take(&mut c.frozen) {
                c.edits.remove(&id);
            }
            (c.edits, c.stats, c.next)
        };
        if edits.is_empty() {
            return stats;
        }
        doc.max_id = next;
        doc.objects.extend(edits);
        doc.prune_objects();
        stats
    }
}

fn source_icc(src: &Document) -> Option<Vec<u8>> {
    let ois = as_array(src, src.catalog().ok()?.get(b"OutputIntents").ok()?)?;
    let dicts: Vec<&Dictionary> = ois.iter().filter_map(|o| as_dict(src, o)).collect();
    let x = |d: &&&Dictionary| matches!(dict_get(src, d, b"S"), Some(Object::Name(n)) if n == b"GTS_PDFX");
    let d = dicts.iter().find(x).or(dicts.first())?;
    match dict_get(src, d, b"DestOutputProfile")? {
        Object::Stream(s) => s.decompressed_content().ok(),
        _ => None,
    }
}

#[derive(Clone)]
enum Space {
    Rgb(Arc<Grid>),
    /// RGB palette: the source and the converted colors
    Indexed(Arc<Grid>, Vec<u8>),
    /// uncolored tiling pattern in an RGB color
    Pattern(Arc<Grid>),
    Other,
}

/// The part of the graphics state that matters here. Forms start with that of the content
/// that draws them.
#[derive(Clone)]
struct State {
    fill: Space,
    stroke: Space,
    /// overprint where a zero ink lets the background through (OPM 1)
    opm: bool,
}

impl State {
    fn new() -> State {
        State { fill: Space::Other, stroke: Space::Other, opm: false }
    }

    fn is_new(&self) -> bool {
        matches!((&self.fill, &self.stroke, self.opm), (Space::Other, Space::Other, false))
    }
}

struct Conv<'a> {
    doc: &'a Document,
    cmyk: &'a Cmyk,
    /// objects replaced or added
    edits: HashMap<ObjectId, Object>,
    /// resource dictionaries used by content that could not be rewritten
    frozen: HashSet<ObjectId>,
    done: HashSet<ObjectId>,
    /// the state forms are drawn in, where it is not the initial one
    inherited: HashMap<ObjectId, State>,
    stats: CmykStats,
    next: u32,
}

fn cmyk_objs(c: [f32; 4], opm: bool) -> Vec<Object> {
    c.iter()
        .map(|v| {
            // RGB covers what is under it; with OPM 1 a zero would not
            let v = if opm { v.max(0.002) } else { *v };
            let v = (v * 1000.0).round() / 1000.0;
            if v == v.trunc() { Object::Integer(v as i64) } else { Object::Real(v) }
        })
        .collect()
}

fn rgb_of(a: &[Object]) -> Option<[f32; 3]> {
    if a.len() != 3 {
        return None;
    }
    Some([num(&a[0])? as f32, num(&a[1])? as f32, num(&a[2])? as f32])
}

fn is_name(o: Option<&Object>, n: &[u8]) -> bool {
    matches!(o, Some(Object::Name(x)) if x == n)
}

impl<'a> Conv<'a> {
    fn add(&mut self, o: Object) -> Object {
        self.next += 1;
        let id = (self.next, 0);
        self.edits.insert(id, o);
        Object::Reference(id)
    }

    fn keep(&mut self, k: Kept) {
        *self.stats.kept.entry(k).or_default() += 1;
    }

    fn sub(&self, res: Option<&'a Dictionary>, key: &[u8]) -> Option<&'a Dictionary> {
        res.and_then(|r| dict_get(self.doc, r, key)).and_then(|o| as_dict(self.doc, o))
    }

    fn device_rgb(&self, res: Option<&'a Dictionary>) -> Arc<Grid> {
        if let Some(o) = self.sub(res, b"ColorSpace").and_then(|d| d.get(b"DefaultRGB").ok()) {
            if let Space::Rgb(g) = self.space(o, None, 1) {
                return g;
            }
        }
        self.cmyk.grid(RgbSource::Srgb)
    }

    /// `res`: names in content streams and inline images are looked up there.
    fn space(&self, cs: &'a Object, res: Option<&'a Dictionary>, depth: u32) -> Space {
        let doc = self.doc;
        if depth > 6 {
            return Space::Other;
        }
        match deref(doc, cs) {
            Object::Name(n) if n == b"DeviceRGB" || n == b"RGB" || n == b"CalRGB" => Space::Rgb(self.device_rgb(res)),
            Object::Name(n) => match self.sub(res, b"ColorSpace").and_then(|d| d.get(n).ok()) {
                Some(o) if !is_name(Some(o), n) => self.space(o, res, depth + 1),
                _ => Space::Other,
            },
            Object::Array(a) if !a.is_empty() => {
                let fam = match deref(doc, &a[0]) {
                    Object::Name(n) => n.as_slice(),
                    _ => return Space::Other,
                };
                match fam {
                    b"DeviceRGB" => Space::Rgb(self.device_rgb(res)),
                    b"CalRGB" => {
                        let d = a.get(1).and_then(|o| as_dict(doc, o));
                        let v = |k: &[u8]| -> Option<Vec<f64>> { Some(as_array(doc, d?.get(k).ok()?)?.iter().filter_map(|o| num(deref(doc, o))).collect()) };
                        let src = match v(b"WhitePoint").and_then(|w| w.try_into().ok()) {
                            Some(white) => RgbSource::Cal {
                                white,
                                gamma: v(b"Gamma").and_then(|g| g.try_into().ok()).unwrap_or([1.0; 3]),
                                matrix: v(b"Matrix").and_then(|m| m.try_into().ok()).unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
                            },
                            None => RgbSource::Srgb,
                        };
                        Space::Rgb(self.cmyk.grid(src))
                    }
                    b"ICCBased" => {
                        let Some(Object::Stream(s)) = a.get(1).map(|o| deref(doc, o)) else { return Space::Other };
                        if dict_get(doc, &s.dict, b"N").and_then(num) != Some(3.0) {
                            return Space::Other;
                        }
                        let data = s.decompressed_content().unwrap_or_default();
                        if data.get(16..20) == Some(b"Lab ") {
                            return Space::Other;
                        }
                        Space::Rgb(self.cmyk.grid(RgbSource::Icc(data)))
                    }
                    b"Indexed" | b"I" if a.len() >= 4 => match self.space(&a[1], res, depth + 1) {
                        Space::Rgb(g) => {
                            let hival = num(deref(doc, &a[2])).unwrap_or(255.0).clamp(0.0, 255.0) as usize;
                            let mut lut = match deref(doc, &a[3]) {
                                Object::String(b, _) => b.clone(),
                                Object::Stream(s) => s.decompressed_content().unwrap_or_default(),
                                _ => vec![],
                            };
                            lut.resize((hival + 1) * 3, 0);
                            Space::Indexed(g, lut)
                        }
                        _ => Space::Other,
                    },
                    b"Pattern" if a.len() > 1 => match self.space(&a[1], res, depth + 1) {
                        Space::Rgb(g) => Space::Pattern(g),
                        _ => Space::Other,
                    },
                    _ => Space::Other,
                }
            }
            _ => Space::Other,
        }
    }

    fn cmyk_space(sp: &Space) -> Option<Object> {
        let cmyk = name("DeviceCMYK");
        match sp {
            Space::Rgb(_) => Some(cmyk),
            Space::Indexed(g, lut) => Some(Object::Array(vec![
                name("Indexed"),
                cmyk,
                Object::Integer(lut.len() as i64 / 3 - 1),
                Object::String(g.pixels(lut), lopdf::StringFormat::Hexadecimal),
            ])),
            Space::Pattern(_) => Some(Object::Array(vec![name("Pattern"), cmyk])),
            Space::Other => None,
        }
    }

    /// Ok(None): nothing to convert. Err: the content can't be written back.
    fn content(&mut self, data: &[u8], res: Option<&'a Dictionary>, mut st: State) -> Result<Option<Vec<u8>>, ()> {
        let Ok(content) = Content::decode(data) else { return Err(()) };
        let doc = self.doc;
        let relevant = |o: &Operation| matches!(o.operator.as_str(), "rg" | "RG" | "cs" | "CS" | "BI" | "gs");
        if st.is_new() && !content.operations.iter().any(relevant) {
            return Ok(None);
        }
        let lost = lost_inline_image(&content);
        let gs = self.sub(res, b"ExtGState");
        let grid = std::cell::OnceCell::new();
        let xobjects = self.sub(res, b"XObject");
        let mut stack = vec![];
        let mut out = Vec::with_capacity(content.operations.len());
        let mut colors = 0;
        let mut changed = false;
        for mut o in content.operations {
            let op = o.operator.clone();
            let stroke = matches!(op.as_str(), "RG" | "CS" | "SC" | "SCN");
            let set = if stroke { "K" } else { "k" };
            match op.as_str() {
                "q" => stack.push(st.clone()),
                "Q" => {
                    if let Some(s) = stack.pop() {
                        st = s;
                    }
                }
                "gs" => {
                    let d = match o.operands.first() {
                        Some(Object::Name(n)) => gs.and_then(|g| g.get(n).ok()).and_then(|g| as_dict(doc, g)),
                        _ => None,
                    };
                    if let Some(m) = d.and_then(|d| dict_get(doc, d, b"OPM")).and_then(num) {
                        st.opm = m == 1.0;
                    }
                    if let (Space::Rgb(_), Some(m)) = (&st.fill, d.and_then(|d| self.sub(Some(d), b"SMask"))) {
                        self.mask(m);
                    }
                }
                "Do" if !st.is_new() => {
                    if let Some(Object::Name(n)) = o.operands.first() {
                        if let Some(Object::Reference(id)) = xobjects.and_then(|x| x.get(n).ok()) {
                            self.inherited.entry(*id).or_insert_with(|| st.clone());
                        }
                    }
                }
                "rg" | "RG" => {
                    if let Some(c) = rgb_of(&o.operands) {
                        o = Operation::new(set, cmyk_objs(grid.get_or_init(|| self.device_rgb(res)).vector(c), st.opm));
                        colors += 1;
                        changed = true;
                    }
                    *(if stroke { &mut st.stroke } else { &mut st.fill }) = Space::Other;
                }
                "g" | "k" => st.fill = Space::Other,
                "G" | "K" => st.stroke = Space::Other,
                "cs" | "CS" => {
                    // the operand lives only as long as this content: look it up by name
                    let sp = match o.operands.first() {
                        Some(Object::Name(n)) if n == b"DeviceRGB" => Space::Rgb(grid.get_or_init(|| self.device_rgb(res)).clone()),
                        Some(Object::Name(n)) => match self.sub(res, b"ColorSpace").and_then(|d| d.get(n).ok()) {
                            Some(cs) => self.space(cs, res, 0),
                            None => Space::Other,
                        },
                        _ => Space::Other,
                    };
                    match &sp {
                        // the first color of an RGB space is black
                        Space::Rgb(_) => {
                            o = Operation::new(set, cmyk_objs([0.0, 0.0, 0.0, 1.0], st.opm));
                            changed = true;
                        }
                        Space::Indexed(g, lut) => {
                            o = Operation::new(set, cmyk_objs(g.vector([0, 1, 2].map(|i| lut[i] as f32 / 255.0)), st.opm));
                            changed = true;
                        }
                        _ => {}
                    }
                    *(if stroke { &mut st.stroke } else { &mut st.fill }) = sp;
                }
                "sc" | "scn" | "SC" | "SCN" => {
                    let sp = if stroke { &st.stroke } else { &st.fill };
                    let new = match sp {
                        Space::Rgb(g) => rgb_of(&o.operands).map(|c| Operation::new(set, cmyk_objs(g.vector(c), st.opm))),
                        Space::Indexed(g, lut) => o.operands.first().and_then(num).map(|i| {
                            let i = (i.max(0.0) as usize).min(lut.len() / 3 - 1) * 3;
                            Operation::new(set, cmyk_objs(g.vector([lut[i], lut[i + 1], lut[i + 2]].map(|v| v as f32 / 255.0)), st.opm))
                        }),
                        Space::Pattern(g) => o.operands.get(..3).and_then(rgb_of).map(|c| {
                            let mut a = cmyk_objs(g.vector(c), st.opm);
                            a.extend(o.operands[3..].iter().cloned());
                            Operation::new(&op, a)
                        }),
                        Space::Other => None,
                    };
                    if let Some(n) = new {
                        o = n;
                        colors += 1;
                        changed = true;
                    }
                }
                "BI" if !lost => {
                    if let Some(Object::Stream(s)) = o.operands.first() {
                        match self.inline(s, res) {
                            Ok(Some(n)) => {
                                o.operands = vec![Object::Stream(n)];
                                self.stats.images += 1;
                                changed = true;
                            }
                            Ok(None) => {}
                            Err(k) => self.keep(k),
                        }
                    }
                }
                _ => {}
            }
            out.push(o);
        }
        if lost {
            // writing it back would lose an inline image
            return if changed { Err(()) } else { Ok(None) };
        }
        self.stats.colors += colors;
        if !changed {
            return Ok(None);
        }
        Content { operations: out }.encode().map(Some).map_err(|_| ())
    }

    /// Masks keep their colors. One that relied on the RGB space of the content around it
    /// gets it itself.
    fn mask(&mut self, m: &'a Dictionary) {
        let Ok(Object::Reference(id)) = m.get(b"G") else { return };
        let Ok(Object::Stream(s)) = self.doc.get_object(*id) else { return };
        if self.edits.contains_key(id) {
            return;
        }
        let data = if s.dict.has(b"Filter") { s.decompressed_content().unwrap_or_default() } else { s.content.clone() };
        let Ok(c) = Content::decode(&data) else { return };
        let first = c.operations.iter().find(|o| matches!(o.operator.as_str(), "g" | "rg" | "k" | "cs" | "sc" | "scn"));
        if first.is_some_and(|o| o.operator.starts_with("sc") && rgb_of(&o.operands).is_some()) {
            let mut n = s.clone();
            n.set_plain_content([b"/DeviceRGB cs /DeviceRGB CS\n".as_slice(), &data].concat());
            n.allows_compression = true;
            self.edits.insert(*id, Object::Stream(n));
        }
    }

    fn inline(&mut self, s: &Stream, res: Option<&'a Dictionary>) -> Result<Option<Stream>, Kept> {
        // abbreviated keys and names → the full ones
        let mut d = Dictionary::new();
        for (k, v) in s.dict.iter() {
            let k: &[u8] = match k.as_slice() {
                b"BPC" => b"BitsPerComponent",
                b"CS" => b"ColorSpace",
                b"D" => b"Decode",
                b"DP" => b"DecodeParms",
                b"F" => b"Filter",
                b"H" => b"Height",
                b"IM" => b"ImageMask",
                b"W" => b"Width",
                k => k,
            };
            let full = |o: &Object| match o {
                Object::Name(n) => name(match n.as_slice() {
                    b"AHx" => "ASCIIHexDecode",
                    b"A85" => "ASCII85Decode",
                    b"LZW" => "LZWDecode",
                    b"Fl" => "FlateDecode",
                    b"RL" => "RunLengthDecode",
                    b"CCF" => "CCITTFaxDecode",
                    b"DCT" => "DCTDecode",
                    _ => return o.clone(),
                }),
                o => o.clone(),
            };
            let v = match v {
                Object::Array(a) if k == b"Filter" => Object::Array(a.iter().map(full).collect()),
                v if k == b"Filter" => full(v),
                v => v.clone(),
            };
            d.set(k.to_vec(), v);
        }
        if matches!(d.get(b"ImageMask"), Ok(Object::Boolean(true))) {
            return Ok(None);
        }
        let sp = match d.get(b"ColorSpace") {
            Ok(Object::Name(n)) if n == b"RGB" || n == b"DeviceRGB" => Space::Rgb(self.device_rgb(res)),
            Ok(Object::Name(n)) => match self.sub(res, b"ColorSpace").and_then(|c| c.get(n).ok()) {
                Some(cs) => self.space(cs, res, 0),
                None => Space::Other,
            },
            // [/I /RGB 255 <…>] only with a device space inside
            Ok(Object::Array(a)) if a.len() >= 4 && (is_name(a.get(1), b"RGB") || is_name(a.get(1), b"DeviceRGB")) => {
                let hival = num(&a[2]).unwrap_or(255.0).clamp(0.0, 255.0) as usize;
                let Object::String(b, _) = &a[3] else { return Err(Kept::Image) };
                let mut lut = b.clone();
                lut.resize((hival + 1) * 3, 0);
                Space::Indexed(self.device_rgb(res), lut)
            }
            _ => Space::Other,
        };
        let mut st = Stream::new(d, s.content.clone());
        st.allows_compression = false;
        let new = self.image(&st, &sp)?;
        Ok(new.map(|mut n| {
            if matches!(n.dict.get(b"ColorSpace"), Ok(Object::Name(_))) && !matches!(n.dict.get(b"Filter"), Ok(Object::Name(f)) if f == b"DCTDecode") {
                // raw pixels: every reader understands them in an inline image
                if let Ok(raw) = n.decompressed_content() {
                    n.dict.remove(b"DecodeParms");
                    n.dict.remove(b"Filter");
                    n.set_content(raw);
                }
            }
            n.dict.remove(b"Length");
            n
        }))
    }

    /// The image in CMYK; None when it has no RGB.
    fn image(&mut self, s: &Stream, sp: &Space) -> Result<Option<Stream>, Kept> {
        let doc = self.doc;
        let mut d = s.dict.clone();
        let Space::Rgb(grid) = sp else {
            // a palette: only its colors change, the pixels stay
            return Ok(match sp {
                Space::Indexed(..) => {
                    d.set("ColorSpace", Self::cmyk_space(sp).unwrap());
                    let mut n = Stream::new(d, s.content.clone());
                    n.allows_compression = s.allows_compression;
                    Some(n)
                }
                _ => None,
            });
        };
        let get = |k: &[u8]| dict_get(doc, &s.dict, k);
        let int = |k: &[u8]| get(k).and_then(num).unwrap_or(0.0) as usize;
        let filters: Vec<Vec<u8>> = match get(b"Filter") {
            Some(Object::Name(n)) => vec![n.clone()],
            Some(Object::Array(a)) => a.iter().filter_map(|o| deref(doc, o).as_name().ok().map(|n| n.to_vec())).collect(),
            _ => vec![],
        };
        let last = filters.last().map(|f| f.as_slice());
        let dct = last == Some(b"DCTDecode");
        let mut photo = (95, false);
        let (w, h, bpc, raw) = if dct {
            let jpeg = if filters.len() > 1 { self.unpack(s, &filters[..filters.len() - 1])? } else { s.content.clone() };
            let mut dec = jpeg_decoder::Decoder::new(std::io::Cursor::new(&jpeg));
            let px = dec.decode().map_err(|_| Kept::Image)?;
            photo = jpeg_quality(&jpeg);
            let info = dec.info().ok_or(Kept::Image)?;
            if info.pixel_format != jpeg_decoder::PixelFormat::RGB24 {
                return Err(Kept::Image);
            }
            (info.width as usize, info.height as usize, 8, px)
        } else {
            let raw = if filters.is_empty() { s.content.clone() } else { self.unpack(s, &filters)? };
            (int(b"Width"), int(b"Height"), int(b"BitsPerComponent"), raw)
        };
        if w == 0 || h == 0 || !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
            return Err(Kept::Image);
        }
        let row = (w * 3 * bpc).div_ceil(8);
        if raw.len() < row * h / 2 {
            return Err(Kept::Image);
        }
        let mut raw = raw;
        raw.resize(row * h, 0);
        // one byte per value; `codes` stay raw for a color key mask
        let key: Option<Vec<usize>> = match get(b"Mask") {
            Some(Object::Array(a)) => Some(a.iter().map(|o| num(deref(doc, o)).unwrap_or(0.0) as usize).collect()),
            _ => None,
        };
        let sample = |x: usize, y: usize| -> usize {
            let line = &raw[y * row..];
            match bpc {
                8 => line[x] as usize,
                16 => (line[2 * x] as usize) << 8 | line[2 * x + 1] as usize,
                _ => (line[x * bpc / 8] >> (8 - bpc - x * bpc % 8)) as usize & ((1 << bpc) - 1),
            }
        };
        let mask = key.filter(|k| k.len() >= 6).map(|k| {
            let mrow = w.div_ceil(8);
            let mut m = vec![0u8; mrow * h];
            for y in 0..h {
                for x in 0..w {
                    if (0..3).all(|c| (k[2 * c]..=k[2 * c + 1]).contains(&sample(3 * x + c, y))) {
                        m[y * mrow + x / 8] |= 0x80 >> (x % 8); // 1 = not painted
                    }
                }
            }
            m
        });
        let mut rgb = if bpc == 8 {
            raw
        } else {
            let max = (1usize << bpc) - 1;
            let mut v = Vec::with_capacity(w * h * 3);
            for y in 0..h {
                v.extend((0..w * 3).map(|x| ((sample(x, y) * 255 + max / 2) / max) as u8));
            }
            v
        };
        if let Some(a) = get(b"Decode").and_then(|o| as_array(doc, o)) {
            let v: Vec<f64> = a.iter().map(|o| num(deref(doc, o)).unwrap_or(0.0)).collect();
            if v.len() >= 6 && v[..6] != [0.0, 1.0, 0.0, 1.0, 0.0, 1.0] {
                let lut: Vec<[u8; 256]> = (0..3)
                    .map(|c| std::array::from_fn(|i| ((v[2 * c] + i as f64 / 255.0 * (v[2 * c + 1] - v[2 * c])).clamp(0.0, 1.0) * 255.0).round() as u8))
                    .collect();
                for (i, p) in rgb.iter_mut().enumerate() {
                    *p = lut[i % 3][*p as usize];
                }
            }
        }
        // colors mixed with a background by the soft mask: undone, the plain colors are
        // converted and the mask no longer says it
        if let Some(Object::Stream(m)) = get(b"SMask").filter(|m| as_dict(doc, m).is_some_and(|m| m.has(b"Matte"))) {
            let matte = f_nums(doc, &m.dict, b"Matte").filter(|v| v.len() == 3).ok_or(Kept::Image)?;
            let alpha = self.gray(m, w, h)?;
            for (p, a) in rgb.chunks_exact_mut(3).zip(alpha) {
                if a > 0 && a < 255 {
                    for (v, m) in p.iter_mut().zip(&matte) {
                        let m = m * 255.0;
                        *v = (m + (*v as f64 - m) * 255.0 / a as f64).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
            let mut m = m.clone();
            m.dict.remove(b"Matte");
            let r = self.add(Object::Stream(m));
            d.set("SMask", r);
        }
        let ink = grid.pixels(&rgb);
        drop(rgb);
        for k in [&b"Decode"[..], b"Filter", b"DecodeParms", b"Length", b"Alternates", b"SMaskInData"] {
            d.remove(k);
        }
        d.set("Width", Object::Integer(w as i64));
        d.set("Height", Object::Integer(h as i64));
        d.set("ColorSpace", name("DeviceCMYK"));
        d.set("BitsPerComponent", Object::Integer(8));
        if let Some(m) = mask {
            let mut md = Dictionary::new();
            md.set("Type", name("XObject"));
            md.set("Subtype", name("Image"));
            md.set("Width", Object::Integer(w as i64));
            md.set("Height", Object::Integer(h as i64));
            md.set("ImageMask", Object::Boolean(true));
            md.set("BitsPerComponent", Object::Integer(1));
            let mut ms = Stream::new(md, m);
            let _ = ms.compress();
            let r = self.add(Object::Stream(ms));
            d.set("Mask", r);
        }
        let data = if dct && w <= 65535 && h <= 65535 {
            // photos stay JPEG, a little finer than they were
            let neg: Vec<u8> = ink.iter().map(|v| 255 - v).collect(); // the encoder inverts CMYK
            let mut out = vec![];
            let mut enc = jpeg_encoder::Encoder::new(&mut out, photo.0);
            enc.set_sampling_factor(if photo.1 { jpeg_encoder::SamplingFactor::F_2_2 } else { jpeg_encoder::SamplingFactor::F_1_1 });
            enc.set_optimized_huffman_tables(true);
            enc.encode(&neg, w as u16, h as u16, jpeg_encoder::ColorType::CmykAsYcck).map_err(|_| Kept::Image)?;
            d.set("Filter", name("DCTDecode"));
            out
        } else {
            let mut p = Dictionary::new();
            p.set("Predictor", Object::Integer(15));
            p.set("Colors", Object::Integer(4));
            p.set("BitsPerComponent", Object::Integer(8));
            p.set("Columns", Object::Integer(w as i64));
            d.set("Filter", name("FlateDecode"));
            d.set("DecodeParms", Object::Dictionary(p));
            flate_png(&ink, w * 4).map_err(|_| Kept::Image)?
        };
        let mut n = Stream::new(d, data);
        n.allows_compression = false;
        Ok(Some(n))
    }

    /// A soft mask as 8-bit values, w × h.
    fn gray(&self, s: &Stream, w: usize, h: usize) -> Result<Vec<u8>, Kept> {
        let int = |k: &[u8]| dict_get(self.doc, &s.dict, k).and_then(num).unwrap_or(0.0) as usize;
        let filters: Vec<Vec<u8>> = match dict_get(self.doc, &s.dict, b"Filter") {
            Some(Object::Name(n)) => vec![n.clone()],
            Some(Object::Array(a)) => a.iter().filter_map(|o| deref(self.doc, o).as_name().ok().map(|n| n.to_vec())).collect(),
            _ => vec![],
        };
        if (int(b"Width"), int(b"Height"), int(b"BitsPerComponent")) != (w, h, 8) {
            return Err(Kept::Image);
        }
        let mut v = if filters == [b"DCTDecode".to_vec()] {
            let mut dec = jpeg_decoder::Decoder::new(std::io::Cursor::new(&s.content));
            let v = dec.decode().map_err(|_| Kept::Image)?;
            if dec.info().is_none_or(|i| i.pixel_format != jpeg_decoder::PixelFormat::L8) {
                return Err(Kept::Image);
            }
            v
        } else if filters.is_empty() {
            s.content.clone()
        } else {
            self.unpack(s, &filters)?
        };
        if v.len() < w * h {
            return Err(Kept::Image);
        }
        if f_nums(self.doc, &s.dict, b"Decode").is_some_and(|d| d.len() == 2 && d[0] > d[1]) {
            v.iter_mut().for_each(|v| *v = 255 - *v);
        }
        Ok(v)
    }

    /// The first filters of a stream undone.
    fn unpack(&self, s: &Stream, filters: &[Vec<u8>]) -> Result<Vec<u8>, Kept> {
        if filters.iter().any(|f| f == b"JPXDecode") {
            return Err(Kept::Jpx);
        }
        let mut d = Dictionary::new();
        d.set("Filter", Object::Array(filters.iter().map(|f| Object::Name(f.clone())).collect()));
        // the parameters without references
        let plain = |o: &Object| match as_dict(self.doc, o) {
            Some(p) => Object::Dictionary(p.iter().map(|(k, v)| (k.clone(), deref(self.doc, v).clone())).collect()),
            None => Object::Null,
        };
        match dict_get(self.doc, &s.dict, b"DecodeParms") {
            Some(Object::Array(a)) => d.set("DecodeParms", Object::Array(a.iter().map(plain).collect())),
            Some(o) => d.set("DecodeParms", Object::Array(vec![plain(o)])),
            None => {}
        }
        Stream::new(d, s.content.clone()).decompressed_content().map_err(|_| Kept::Image)
    }

    /// A gradient in CMYK. Colors are mixed in RGB, so the ramp is sampled finely.
    fn shading(&mut self, d: &'a Dictionary, res: Option<&'a Dictionary>) -> Result<Option<Dictionary>, Kept> {
        let doc = self.doc;
        let Some(cs) = d.get(b"ColorSpace").ok() else { return Ok(None) };
        let sp = match self.space(cs, res, 0) {
            Space::Rgb(g) => g,
            Space::Indexed(..) => return Err(Kept::Gradient),
            _ => return Ok(None),
        };
        let nums = |k: &[u8]| -> Option<Vec<f64>> { Some(as_array(doc, d.get(k).ok()?)?.iter().map(|o| num(deref(doc, o)).unwrap_or(0.0)).collect()) };
        let kind = dict_get(doc, d, b"ShadingType").and_then(num).unwrap_or(0.0) as i64;
        let domain = match kind {
            2 | 3 => nums(b"Domain").unwrap_or(vec![0.0, 1.0]),
            4..=7 => nums(b"Decode").filter(|v| v.len() >= 6).map(|v| v[4..6].to_vec()).unwrap_or_default(),
            _ => vec![],
        };
        let funcs: Vec<&'a Object> = match d.get(b"Function").ok().map(|o| (o, deref(doc, o))) {
            Some((_, Object::Array(a))) => a.iter().collect(),
            Some((o, _)) => vec![o],
            None => vec![],
        };
        if funcs.is_empty() || domain.len() < 2 || domain[1] <= domain[0] {
            return Err(Kept::Gradient);
        }
        let (t0, t1) = (domain[0], domain[1]);
        let mut cuts = vec![];
        for f in &funcs {
            breaks(doc, f, t0, t1, 0, &mut cuts);
        }
        let eps = (t1 - t0) * 1e-6;
        cuts.retain(|c| *c > t0 + eps && *c < t1 - eps);
        cuts.push(t0);
        cuts.push(t1);
        cuts.sort_by(f64::total_cmp);
        cuts.dedup_by(|a, b| (*a - *b).abs() < eps);
        let mut parts = vec![];
        for w in cuts.windows(2) {
            const STEPS: usize = 64;
            let mut data = vec![];
            for i in 0..=STEPS {
                // just inside the part: a hard edge stays hard
                let t = (w[0] + (w[1] - w[0]) * i as f64 / STEPS as f64).clamp(w[0] + eps * 0.01, w[1] - eps * 0.01);
                let mut c = vec![];
                for f in &funcs {
                    c.extend(eval(doc, f, t, 0).ok_or(Kept::Gradient)?);
                }
                if c.len() < 3 {
                    return Err(Kept::Gradient);
                }
                for v in sp.cmyk([c[0] as f32, c[1] as f32, c[2] as f32]) {
                    data.extend(((v * 65535.0).round() as u16).to_be_bytes());
                }
            }
            let mut fd = Dictionary::new();
            fd.set("FunctionType", Object::Integer(0));
            fd.set("Domain", reals(&[w[0], w[1]]));
            fd.set("Range", reals(&[0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0]));
            fd.set("Size", Object::Array(vec![Object::Integer(STEPS as i64 + 1)]));
            fd.set("BitsPerSample", Object::Integer(16));
            let mut s = Stream::new(fd, data);
            let _ = s.compress();
            parts.push(self.add(Object::Stream(s)));
        }
        let f = if parts.len() == 1 {
            parts.remove(0)
        } else {
            let mut fd = Dictionary::new();
            fd.set("FunctionType", Object::Integer(3));
            fd.set("Domain", reals(&[t0, t1]));
            fd.set("Functions", Object::Array(parts));
            fd.set("Bounds", reals(&cuts[1..cuts.len() - 1]));
            fd.set("Encode", reals(&cuts.windows(2).flat_map(|w| [w[0], w[1]]).collect::<Vec<_>>()));
            self.add(Object::Dictionary(fd))
        };
        let mut n = d.clone();
        n.set("Function", f);
        n.set("ColorSpace", name("DeviceCMYK"));
        if let Some(b) = nums(b"Background").filter(|b| b.len() >= 3) {
            n.set("Background", Object::Array(cmyk_objs(sp.cmyk([b[0] as f32, b[1] as f32, b[2] as f32]), false)));
        }
        self.stats.gradients += 1;
        Ok(Some(n))
    }

    /// A shading object (dictionary or mesh stream), referenced or direct.
    fn shading_obj(&mut self, o: &'a Object, res: Option<&'a Dictionary>) -> Option<Object> {
        let id = match o {
            Object::Reference(id) => Some(*id),
            _ => None,
        };
        if id.is_some_and(|id| !self.done.insert(id)) {
            return None;
        }
        let real = deref(self.doc, o);
        let nd = match self.shading(as_dict(self.doc, real)?, res) {
            Ok(n) => n?,
            Err(k) => {
                self.keep(k);
                return None;
            }
        };
        let new = match real {
            Object::Stream(s) => {
                let mut n = Stream::new(nd, s.content.clone());
                n.allows_compression = s.allows_compression;
                Object::Stream(n)
            }
            _ => Object::Dictionary(nd),
        };
        match id {
            Some(id) => {
                self.edits.insert(id, new);
                None
            }
            None => Some(new),
        }
    }

    /// Everything reachable from a resource dictionary; the dictionary itself when it changes.
    /// `spaces`: its color spaces may be replaced (all content using them was rewritten).
    fn resources(&mut self, res: &'a Dictionary, spaces: bool, depth: u32) -> Option<Dictionary> {
        let doc = self.doc;
        if depth > 16 {
            return None;
        }
        let mut out = res.clone();
        let mut changed = false;
        for (key, val) in res.iter() {
            let Some(d) = as_dict(doc, val) else { continue };
            let mut nd = d.clone();
            let mut sub = false;
            for (k, v) in d.iter() {
                let new = match key.as_slice() {
                    b"ColorSpace" if spaces => Self::cmyk_space(&self.space(v, Some(res), 0)),
                    b"XObject" => {
                        if let Object::Reference(id) = v {
                            self.xobject(*id, Some(res), depth + 1);
                        }
                        None
                    }
                    b"Shading" => self.shading_obj(v, Some(res)),
                    b"Pattern" => self.pattern(v, Some(res), depth + 1),
                    b"Font" => {
                        self.type3(v, Some(res), depth + 1);
                        None
                    }
                    _ => None,
                };
                if let Some(n) = new {
                    nd.set(k.clone(), n);
                    sub = true;
                }
            }
            if key == b"ColorSpace" && spaces && nd.has(b"DefaultRGB") {
                nd.remove(b"DefaultRGB");
                sub = true;
            }
            if sub {
                match val {
                    Object::Reference(id) => {
                        self.edits.insert(*id, Object::Dictionary(nd));
                    }
                    _ => {
                        out.set(key.clone(), Object::Dictionary(nd));
                        changed = true;
                    }
                }
            }
        }
        changed.then_some(out)
    }

    /// The /Resources of a page, form, pattern or font: a new value for the owner if needed.
    fn owned_resources(&mut self, o: Option<&'a Object>, spaces: bool, depth: u32) -> Option<Object> {
        let o = o?;
        let res = as_dict(self.doc, o)?;
        if !spaces {
            if let Object::Reference(id) = o {
                self.frozen.insert(*id);
            }
            if let Ok(Object::Reference(id)) = res.get(b"ColorSpace") {
                self.frozen.insert(*id);
            }
        }
        match o {
            Object::Reference(id) => {
                if self.done.insert(*id) {
                    if let Some(n) = self.resources(res, spaces, depth) {
                        self.edits.insert(*id, Object::Dictionary(n));
                    }
                }
                None
            }
            _ => self.resources(res, spaces, depth).map(Object::Dictionary),
        }
    }

    /// A transparency group mixes its colors in this space: RGB would take the CMYK
    /// objects in it through RGB.
    fn group(&self, d: &'a Dictionary) -> Option<Dictionary> {
        let g = as_dict(self.doc, d.get(b"Group").ok()?)?;
        match self.space(g.get(b"CS").ok()?, None, 0) {
            Space::Rgb(_) => {
                let mut g = g.clone();
                g.set("CS", name("DeviceCMYK"));
                Some(g)
            }
            _ => None,
        }
    }

    /// A form or tiling pattern: its content, resources and group.
    fn form(&mut self, s: &'a Stream, parent: Option<&'a Dictionary>, st: State, depth: u32) -> Option<Stream> {
        let own = s.dict.get(b"Resources").ok();
        let res = own.and_then(|o| as_dict(self.doc, o)).or(parent);
        let data = if s.dict.has(b"Filter") { s.decompressed_content().map_err(|_| ()) } else { Ok(s.content.clone()) };
        let new = data.and_then(|d| self.content(&d, res, st));
        if new.is_err() {
            self.keep(Kept::Content);
        }
        let r = self.owned_resources(own, new.is_ok(), depth);
        let g = self.group(&s.dict);
        let content = new.ok().flatten();
        if content.is_none() && r.is_none() && g.is_none() {
            return None;
        }
        let mut n = s.clone();
        if let Some(c) = content {
            n.set_plain_content(c);
            n.allows_compression = true;
        }
        if let Some(r) = r {
            n.dict.set("Resources", r);
        }
        if let Some(g) = g {
            n.dict.set("Group", g);
        }
        Some(n)
    }

    fn xobject(&mut self, id: ObjectId, res: Option<&'a Dictionary>, depth: u32) {
        let doc = self.doc;
        if depth > 16 || !self.done.insert(id) {
            return;
        }
        let Ok(Object::Stream(s)) = doc.get_object(id) else { return };
        match dict_get(doc, &s.dict, b"Subtype") {
            o if is_name(o, b"Form") => {
                let st = self.inherited.get(&id).cloned().unwrap_or_else(State::new);
                if let Some(n) = self.form(s, res, st, depth) {
                    self.edits.insert(id, Object::Stream(n));
                }
            }
            o if is_name(o, b"Image") => {
                if matches!(dict_get(doc, &s.dict, b"ImageMask"), Some(Object::Boolean(true))) {
                    return;
                }
                let sp = match s.dict.get(b"ColorSpace") {
                    Ok(cs) => self.space(cs, res, 0),
                    // JPEG 2000 may say its color space only inside
                    Err(_) if jpx_rgb(&s.content) => return self.keep(Kept::Jpx),
                    Err(_) => return,
                };
                match self.image(s, &sp) {
                    Ok(Some(n)) => {
                        self.stats.images += 1;
                        self.edits.insert(id, Object::Stream(n));
                    }
                    Ok(None) => {}
                    Err(k) => self.keep(k),
                }
            }
            _ => {}
        }
    }

    fn pattern(&mut self, o: &'a Object, res: Option<&'a Dictionary>, depth: u32) -> Option<Object> {
        let doc = self.doc;
        let id = match o {
            Object::Reference(id) => Some(*id),
            _ => None,
        };
        if depth > 16 || id.is_some_and(|id| !self.done.insert(id)) {
            return None;
        }
        let new = match deref(doc, o) {
            Object::Stream(s) => Object::Stream(self.form(s, res, State::new(), depth)?),
            Object::Dictionary(d) => {
                let sh = self.shading_obj(d.get(b"Shading").ok()?, res)?;
                let mut n = d.clone();
                n.set("Shading", sh);
                Object::Dictionary(n)
            }
            _ => return None,
        };
        match id {
            Some(id) => {
                self.edits.insert(id, new);
                None
            }
            None => Some(new),
        }
    }

    /// Glyphs drawn as page content.
    fn type3(&mut self, o: &'a Object, res: Option<&'a Dictionary>, depth: u32) {
        let doc = self.doc;
        let Some(f) = as_dict(doc, o) else { return };
        if !is_name(dict_get(doc, f, b"Subtype"), b"Type3") {
            return;
        }
        if let Object::Reference(id) = o {
            if !self.done.insert(*id) {
                return;
            }
        }
        let own = f.get(b"Resources").ok();
        let fres = own.and_then(|o| as_dict(doc, o)).or(res);
        let mut ok = true;
        for (_, p) in dict_get(doc, f, b"CharProcs").and_then(|o| as_dict(doc, o)).into_iter().flat_map(|d| d.iter()) {
            let (Object::Reference(id), Object::Stream(s)) = (p, deref(doc, p)) else { continue };
            if !self.done.insert(*id) {
                continue;
            }
            let data = s.decompressed_content().map_err(|_| ());
            match data.and_then(|d| self.content(&d, fres, State::new())) {
                Ok(Some(c)) => {
                    let mut n = s.clone();
                    n.set_plain_content(c);
                    self.edits.insert(*id, Object::Stream(n));
                }
                Ok(None) => {}
                Err(()) => {
                    ok = false;
                    self.keep(Kept::Content);
                }
            }
        }
        if let (Some(r), Object::Reference(id)) = (self.owned_resources(own, ok, depth), o) {
            let mut n = f.clone();
            n.set("Resources", r);
            self.edits.insert(*id, Object::Dictionary(n));
        }
    }

    fn page(&mut self, page: ObjectId) {
        let doc = self.doc;
        let Ok(d) = doc.get_dictionary(page) else { return };
        let own = d.get(b"Resources").ok();
        let res = own.or_else(|| inherited(doc, page, b"Resources"));
        let new = page_content(doc, page).map_err(|_| ()).and_then(|c| self.content(&c, res.and_then(|o| as_dict(doc, o)), State::new()));
        if new.is_err() {
            self.keep(Kept::Content);
        }
        let r = self.owned_resources(res, new.is_ok(), 0);
        let g = self.group(d);
        let content = new.ok().flatten();
        if content.is_none() && r.is_none() && g.is_none() {
            return;
        }
        let mut n = d.clone();
        if let Some(c) = content {
            let c = self.add(Object::Stream(Stream::new(Dictionary::new(), c)));
            n.set("Contents", c);
        }
        if let Some(r) = r {
            n.set("Resources", r);
        }
        if let Some(g) = g {
            n.set("Group", g);
        }
        self.edits.insert(page, Object::Dictionary(n));
    }
}

/// Whether an RGB gradient can be converted (for the check before saving).
pub fn convertible_shading(doc: &Document, sh: &Dictionary) -> bool {
    let kind = dict_get(doc, sh, b"ShadingType").and_then(num).unwrap_or(0.0) as i64;
    let Some(f) = sh.get(b"Function").ok() else { return false };
    let one = |f: &Object| f_nums(doc, as_dict(doc, f).unwrap_or(&Dictionary::new()), b"Domain").is_some_and(|d| !d.is_empty() && eval(doc, f, d[0], 0).is_some());
    kind >= 2 && match deref(doc, f) {
        Object::Array(a) => a.iter().all(one),
        _ => one(f),
    }
}

fn reals(v: &[f64]) -> Object {
    Object::Array(v.iter().map(|x| crate::pdf::real(*x)).collect())
}

/// The quality to save a photo with, from the tables of the JPEG it was, and whether its
/// colors were stored in half the resolution.
fn jpeg_quality(d: &[u8]) -> (u8, bool) {
    const STANDARD: f64 = 3688.0; // sum of the usual luminance table at quality 50
    let (mut quality, mut half) = (90.0, false);
    let mut i = 2;
    while i + 4 <= d.len() && d[i] == 0xFF {
        let len = (d[i + 2] as usize) << 8 | d[i + 3] as usize;
        let body = d.get(i + 4..i + 2 + len).unwrap_or(&[]);
        match d[i + 1] {
            0xDB if body.first() == Some(&0) && body.len() >= 65 => {
                let scale = body[1..65].iter().map(|v| *v as f64).sum::<f64>() * 100.0 / STANDARD;
                quality = if scale <= 100.0 { (200.0 - scale) / 2.0 } else { 5000.0 / scale };
            }
            0xC0..=0xC2 => half = body.len() >= 8 && body[7] == 0x22,
            0xDA => break,
            _ => {}
        }
        i += 2 + len.max(2);
    }
    ((quality + 4.0).clamp(84.0, 95.0) as u8, half)
}

/// An sRGB (or sYCC) color box in a JPEG 2000 file.
fn jpx_rgb(d: &[u8]) -> bool {
    let head = &d[..d.len().min(4096)];
    head.windows(11).any(|w| &w[..4] == b"colr" && w[4] == 1 && matches!(u32::from_be_bytes([w[7], w[8], w[9], w[10]]), 16 | 18))
}

/// zlib with a PNG filter chosen per line (smallest sum of differences).
fn flate_png(data: &[u8], row: usize) -> std::io::Result<Vec<u8>> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::with_capacity(data.len() / 3), flate2::Compression::new(6));
    let zero = vec![0u8; row];
    let mut prev = zero.as_slice();
    let mut lines = [vec![0u8; row], vec![0u8; row], vec![0u8; row]];
    for cur in data.chunks_exact(row) {
        for i in 0..row {
            let (a, b, c) = if i >= 4 { (cur[i - 4], prev[i], prev[i - 4]) } else { (0, prev[i], 0) };
            let p = a as i16 + b as i16 - c as i16;
            let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
            let paeth = if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c };
            lines[0][i] = cur[i].wrapping_sub(a);
            lines[1][i] = cur[i].wrapping_sub(b);
            lines[2][i] = cur[i].wrapping_sub(paeth);
        }
        let cost = |l: &[u8]| l.iter().map(|v| (*v as i8).unsigned_abs() as u64).sum::<u64>();
        let best = (0..3).min_by_key(|i| cost(&lines[*i])).unwrap_or(0);
        z.write_all(&[[1u8, 2, 4][best]])?;
        z.write_all(&lines[best])?;
        prev = cur;
    }
    z.finish()
}

fn f_nums(doc: &Document, d: &Dictionary, k: &[u8]) -> Option<Vec<f64>> {
    Some(as_array(doc, d.get(k).ok()?)?.iter().map(|o| num(deref(doc, o)).unwrap_or(0.0)).collect())
}

/// Where a function of one value may jump or bend: the bounds of its parts, as values of
/// `t` in t0..t1.
fn breaks(doc: &Document, f: &Object, t0: f64, t1: f64, depth: u32, out: &mut Vec<f64>) {
    let Some(d) = as_dict(doc, f) else { return };
    if depth > 6 || dict_get(doc, d, b"FunctionType").and_then(num) != Some(3.0) {
        return;
    }
    let (Some(bounds), Some(enc), Some(dom)) = (f_nums(doc, d, b"Bounds"), f_nums(doc, d, b"Encode"), f_nums(doc, d, b"Domain")) else { return };
    let Some(fs) = dict_get(doc, d, b"Functions").and_then(|o| as_array(doc, o)) else { return };
    if dom.len() < 2 {
        return;
    }
    let mut edge = vec![dom[0]];
    edge.extend(&bounds);
    edge.push(dom[1]);
    out.extend(bounds.iter().filter(|b| **b > t0 && **b < t1));
    for (i, g) in fs.iter().enumerate() {
        let (Some(a), Some(b), Some(e)) = (edge.get(i), edge.get(i + 1), enc.get(2 * i..2 * i + 2)) else { return };
        if b <= a || e[0] == e[1] {
            continue;
        }
        let mut inner = vec![];
        breaks(doc, g, e[0].min(e[1]), e[0].max(e[1]), depth + 1, &mut inner);
        out.extend(inner.iter().map(|x| a + (x - e[0]) / (e[1] - e[0]) * (b - a)));
    }
}

/// A PDF function of one value (sampled, exponential, stitching); None for the others.
fn eval(doc: &Document, f: &Object, t: f64, depth: u32) -> Option<Vec<f64>> {
    let d = as_dict(doc, f)?;
    if depth > 8 {
        return None;
    }
    let dom = f_nums(doc, d, b"Domain").filter(|v| v.len() == 2)?;
    let t = t.clamp(dom[0].min(dom[1]), dom[1].max(dom[0]));
    let mut out = match dict_get(doc, d, b"FunctionType").and_then(num)? as i64 {
        0 => {
            let Object::Stream(s) = deref(doc, f) else { return None };
            let range = f_nums(doc, d, b"Range")?;
            let n = range.len() / 2;
            let size = *f_nums(doc, d, b"Size")?.first()? as usize;
            let bps = dict_get(doc, d, b"BitsPerSample").and_then(num)? as usize;
            if size == 0 || bps == 0 || bps > 32 {
                return None;
            }
            let data = s.decompressed_content().ok()?;
            let enc = f_nums(doc, d, b"Encode").filter(|e| e.len() >= 2).unwrap_or(vec![0.0, size as f64 - 1.0]);
            let dec = f_nums(doc, d, b"Decode").filter(|e| e.len() >= 2 * n).unwrap_or(range);
            let e = enc[0] + (t - dom[0]) / (dom[1] - dom[0]) * (enc[1] - enc[0]);
            let e = e.clamp(0.0, size as f64 - 1.0);
            let (i, fr) = (e.floor() as usize, e.fract());
            let sample = |i: usize, c: usize| -> f64 {
                let bit = (i.min(size - 1) * n + c) * bps;
                let v = (bit..bit + bps).fold(0u64, |v, b| v << 1 | (data.get(b / 8).copied().unwrap_or(0) >> (7 - b % 8) & 1) as u64);
                v as f64 / ((1u64 << bps) - 1) as f64
            };
            (0..n).map(|c| dec[2 * c] + (sample(i, c) * (1.0 - fr) + sample(i + 1, c) * fr) * (dec[2 * c + 1] - dec[2 * c])).collect()
        }
        2 => {
            let c0 = f_nums(doc, d, b"C0").unwrap_or(vec![0.0]);
            let c1 = f_nums(doc, d, b"C1").unwrap_or(vec![1.0]);
            let p = t.powf(dict_get(doc, d, b"N").and_then(num).unwrap_or(1.0));
            c0.iter().zip(&c1).map(|(a, b)| a + p * (b - a)).collect::<Vec<_>>()
        }
        3 => {
            let (bounds, enc) = (f_nums(doc, d, b"Bounds")?, f_nums(doc, d, b"Encode")?);
            let fs = dict_get(doc, d, b"Functions").and_then(|o| as_array(doc, o))?;
            let i = bounds.iter().take_while(|b| t >= **b).count().min(fs.len().checked_sub(1)?);
            let a = if i == 0 { dom[0] } else { bounds[i - 1] };
            let b = bounds.get(i).copied().unwrap_or(dom[1]);
            let e = enc.get(2 * i..2 * i + 2)?;
            let x = if b > a { e[0] + (t - a) / (b - a) * (e[1] - e[0]) } else { e[0] };
            eval(doc, &fs[i], x, depth + 1)?
        }
        _ => return None,
    };
    if let Some(r) = f_nums(doc, d, b"Range") {
        for (v, r) in out.iter_mut().zip(r.chunks_exact(2)) {
            *v = v.clamp(r[0], r[1]);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn doc_with(content: &str, build: impl FnOnce(&mut Document) -> Dictionary) -> (Document, ObjectId) {
        let mut doc = Document::with_version("1.6");
        let res = build(&mut doc);
        let c = doc.add_object(Stream::new(Dictionary::new(), content.as_bytes().to_vec()));
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Resources" => res, "Contents" => c,
            "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceRGB" },
        });
        doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }));
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", cat);
        (doc, page)
    }

    fn run(doc: &mut Document) -> CmykStats {
        Cmyk::new(BUNDLED_ICC).unwrap().convert(doc)
    }

    fn text(doc: &Document, page: ObjectId) -> String {
        String::from_utf8(page_content(doc, page).unwrap()).unwrap().split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn res<'a>(doc: &'a Document, page: ObjectId, kind: &[u8], key: &[u8]) -> &'a Object {
        let r = as_dict(doc, doc.get_dictionary(page).unwrap().get(b"Resources").unwrap()).unwrap();
        deref(doc, dict_get(doc, r, kind).and_then(|o| as_dict(doc, o)).unwrap().get(key).unwrap())
    }

    #[test]
    fn operators() {
        let (mut doc, page) = doc_with("0 0 0 rg 1 1 1 RG 0 0 m 9 9 l S 0.2 0.3 0.4 0 k 0.5 g 1 0 0 rg", |_| Dictionary::new());
        let st = run(&mut doc);
        let t = text(&doc, page);
        assert_eq!(st.colors, 3);
        assert!(t.starts_with("0 0 0 1 k 0 0 0 0 K 0 0 m 9 9 l S 0.2 0.3 0.4 0 k 0.5 g 0"), "{t}");
        assert!(t.ends_with(" k") && !t.contains("rg") && !t.contains("RG"));
        let g = doc.get_dictionary(page).unwrap().get(b"Group").unwrap().as_dict().unwrap();
        assert!(is_name(g.get(b"CS").ok(), b"DeviceCMYK"));
    }

    #[test]
    fn cmyk_only_is_untouched() {
        let src = "0 0 0 1 k 0 0 9 9 re f /S cs 1 scn 0 0 9 9 re f";
        let (mut doc, page) = doc_with(src, |_| {
            let f = dictionary! { "FunctionType" => 2, "Domain" => vec![0.into(), 1.into()], "N" => 1 };
            dictionary! { "ColorSpace" => dictionary! { "S" => vec!["Separation".into(), "Varnish".into(), "DeviceRGB".into(), f.into()] } }
        });
        doc.get_dictionary_mut(page).unwrap().remove(b"Group");
        let before = doc.objects.clone();
        assert_eq!(run(&mut doc), CmykStats::default());
        assert_eq!(doc.objects, before);
    }

    #[test]
    fn overprint_keeps_covering() {
        let (mut doc, page) = doc_with("/G gs 1 0 0 rg q Q", |_| dictionary! { "ExtGState" => dictionary! { "G" => dictionary! { "OPM" => 1, "op" => true } } });
        run(&mut doc);
        assert!(text(&doc, page).starts_with("/G gs 0.002 "), "{}", text(&doc, page));
    }

    #[test]
    fn named_spaces_and_patterns() {
        let (mut doc, page) = doc_with("/C cs 0 0 0 sc /I cs 1 sc /P cs 1 1 1 /T scn /C CS 0 0 1 SCN", |doc| {
            let icc = moxcms::ColorProfile::new_srgb().encode().unwrap();
            let icc = doc.add_object(Stream::new(dictionary! { "N" => 3 }, icc));
            let lut = Object::String(vec![255, 0, 0, 255, 255, 255], lopdf::StringFormat::Hexadecimal);
            let mut tile = Stream::new(dictionary! { "PatternType" => 1, "PaintType" => 2, "Resources" => Dictionary::new() }, b"0 0 5 5 re f".to_vec());
            tile.dict.set("BBox", vec![0.into(), 0.into(), 9.into(), 9.into()]);
            let tile = doc.add_object(tile);
            dictionary! {
                "ColorSpace" => dictionary! {
                    "C" => vec!["ICCBased".into(), icc.into()],
                    "I" => vec!["Indexed".into(), "DeviceRGB".into(), 1.into(), lut],
                    "P" => vec!["Pattern".into(), "DeviceRGB".into()],
                },
                "Pattern" => dictionary! { "T" => tile },
            }
        });
        let st = run(&mut doc);
        assert!(st.kept.is_empty() && st.colors == 4, "{st:?}");
        let t = text(&doc, page);
        assert!(t.contains("0 0 0 0 k /P cs 0 0 0 0 /T scn"), "{t}");
        assert!(!t.contains("/C ") && !t.contains("/I "), "{t}");
        assert_eq!(res(&doc, page, b"ColorSpace", b"P"), &Object::Array(vec![name("Pattern"), name("DeviceCMYK")]));
        assert_eq!(res(&doc, page, b"ColorSpace", b"C"), &name("DeviceCMYK"));
    }

    fn image(extra: Dictionary, data: Vec<u8>) -> Stream {
        let mut d = dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 1, "BitsPerComponent" => 8, "ColorSpace" => "DeviceRGB" };
        for (k, v) in extra.iter() {
            d.set(k.clone(), v.clone());
        }
        Stream::new(d, data)
    }

    fn with_image(s: Stream) -> (Document, ObjectId) {
        doc_with("/X Do", |doc| {
            let id = doc.add_object(s);
            dictionary! { "XObject" => dictionary! { "X" => id } }
        })
    }

    #[test]
    fn images() {
        let (mut doc, page) = with_image(image(dictionary! { "Mask" => vec![0.into(), 0.into(), 0.into(), 0.into(), 0.into(), 0.into()] }, vec![255, 255, 255, 0, 0, 0]));
        assert_eq!(run(&mut doc).images, 1);
        let Object::Stream(s) = res(&doc, page, b"XObject", b"X") else { panic!() };
        let px = s.decompressed_content().unwrap();
        assert_eq!(px[..4], [0, 0, 0, 0]);
        assert!(px[7] > 240 && px[4] > 150, "{px:?}"); // black in a picture is a rich black
        let Object::Stream(m) = deref(&doc, s.dict.get(b"Mask").unwrap()) else { panic!() };
        assert_eq!(m.decompressed_content().unwrap(), vec![0x40]);

        // a palette: only the colors change
        let lut = Object::String(vec![255, 255, 255, 0, 0, 0], lopdf::StringFormat::Hexadecimal);
        let (mut doc, page) = with_image(image(dictionary! { "ColorSpace" => vec!["Indexed".into(), "DeviceRGB".into(), 1.into(), lut], "BitsPerComponent" => 1 }, vec![0x40]));
        assert_eq!(run(&mut doc).images, 1);
        let Object::Stream(s) = res(&doc, page, b"XObject", b"X") else { panic!() };
        assert_eq!(s.decompressed_content().unwrap(), vec![0x40]);
        assert!(is_name(s.dict.get(b"ColorSpace").unwrap().as_array().unwrap().get(1), b"DeviceCMYK"));

        // JPEG 2000 stays and is reported
        let (mut doc, _) = with_image(image(dictionary! { "Filter" => "JPXDecode" }, vec![1, 2, 3]));
        assert_eq!(run(&mut doc).kept, BTreeMap::from([(Kept::Jpx, 1)]));
    }

    #[test]
    fn forms_inherit_the_color_space() {
        let (mut doc, page) = doc_with("/DeviceRGB cs /F Do", |doc| {
            let f = |c: &str, d: Dictionary| Stream::new(dictionary! { "Subtype" => "Form", "Resources" => d }, c.as_bytes().to_vec());
            let inner = doc.add_object(f("1 1 1 scn 0 0 5 5 re f", Dictionary::new()));
            let outer = doc.add_object(f("/G Do", dictionary! { "XObject" => dictionary! { "G" => inner } }));
            dictionary! { "XObject" => dictionary! { "F" => outer } }
        });
        run(&mut doc);
        let Object::Stream(f) = res(&doc, page, b"XObject", b"F") else { panic!() };
        let r = as_dict(&doc, f.dict.get(b"Resources").unwrap()).unwrap();
        let g = as_dict(&doc, r.get(b"XObject").unwrap()).unwrap().get(b"G").unwrap();
        let Object::Stream(g) = deref(&doc, g) else { panic!() };
        let c = g.decompressed_content().unwrap_or(g.content.clone());
        assert!(c.starts_with(b"0 0 0 0 k"), "{}", String::from_utf8_lossy(&c));
    }

    #[test]
    fn premultiplied_images_get_their_colors_back() {
        // red at half opacity mixed with black
        let mut m = image(dictionary! { "Matte" => vec![0.into(), 0.into(), 0.into()] }, vec![128, 255]);
        m.dict.set("ColorSpace", "DeviceGray");
        let (mut doc, page) = doc_with("/X Do", |doc| {
            let m = doc.add_object(m);
            let id = doc.add_object(image(dictionary! { "SMask" => m }, vec![128, 0, 0, 255, 0, 0]));
            dictionary! { "XObject" => dictionary! { "X" => id } }
        });
        let st = run(&mut doc);
        assert_eq!((st.images, st.kept.len()), (1, 0));
        let Object::Stream(s) = res(&doc, page, b"XObject", b"X") else { panic!() };
        let px = s.decompressed_content().unwrap();
        assert_eq!(px[..4], px[4..]);
        assert!(!as_dict(&doc, s.dict.get(b"SMask").unwrap()).unwrap().has(b"Matte"));
    }

    #[test]
    fn jpeg_stays_jpeg() {
        let mut jpg = vec![];
        let rgb: Vec<u8> = [220, 40, 60].repeat(64 * 32);
        jpeg_encoder::Encoder::new(&mut jpg, 95).encode(&rgb, 64, 32, jpeg_encoder::ColorType::Rgb).unwrap();
        let (mut doc, page) = with_image(image(dictionary! { "Filter" => "DCTDecode", "Width" => 64, "Height" => 32 }, jpg));
        assert_eq!(run(&mut doc).images, 1);
        let Object::Stream(s) = res(&doc, page, b"XObject", b"X") else { panic!() };
        assert!(is_name(s.dict.get(b"Filter").ok(), b"DCTDecode"));
        let mut dec = jpeg_decoder::Decoder::new(std::io::Cursor::new(&s.content));
        let px = dec.decode().unwrap();
        assert_eq!(dec.info().unwrap().pixel_format, jpeg_decoder::PixelFormat::CMYK32);
        // the preview reads such images the same way (inverted by the decoder)
        let ink: Vec<i32> = px[..4].iter().map(|v| 255 - *v as i32).collect();
        let want = Target::bundled().grid(&RgbSource::Srgb).unwrap().pixels(&[220, 40, 60]);
        assert_eq!(jpeg_quality(&s.content), (95, false)); // like the source
        assert!(ink.iter().zip(want).all(|(a, b)| (a - b as i32).abs() < 6), "{ink:?}");
    }

    #[test]
    fn gradient_with_a_hard_edge() {
        let part = |a: [i64; 3], b: [i64; 3]| -> Object {
            dictionary! { "FunctionType" => 2, "Domain" => vec![0.into(), 1.into()], "N" => 1,
                "C0" => a.map(Object::Integer).to_vec(), "C1" => b.map(Object::Integer).to_vec() }.into()
        };
        let f = dictionary! { "FunctionType" => 3, "Domain" => vec![0.into(), 1.into()], "Bounds" => vec![Object::Real(0.5)],
            "Encode" => vec![0.into(), 1.into(), 0.into(), 1.into()], "Functions" => vec![part([1, 1, 1], [1, 0, 0]), part([0, 0, 1], [1, 1, 1])] };
        let sh = dictionary! { "ShadingType" => 2, "ColorSpace" => "DeviceRGB", "Coords" => vec![0.into(), 0.into(), 9.into(), 0.into()], "Function" => f };
        let (mut doc, page) = doc_with("/S sh", |_| dictionary! { "Shading" => dictionary! { "S" => sh } });
        assert_eq!(run(&mut doc).gradients, 1);
        let s = as_dict(&doc, res(&doc, page, b"Shading", b"S")).unwrap();
        assert!(is_name(s.get(b"ColorSpace").ok(), b"DeviceCMYK"));
        let at = |t: f64| eval(&doc, s.get(b"Function").unwrap(), t, 0).unwrap();
        assert!(at(0.0).iter().chain(&at(1.0)).all(|v| *v < 0.01), "{:?}", at(0.0));
        let (red, blue) = (at(0.499), at(0.501));
        assert!(red[0] < 0.1 && red[2] > 0.8 && blue[0] > 0.8 && blue[2] < 0.1, "{red:?} {blue:?}");
    }

    #[test]
    fn mesh_is_reported() {
        let sh = Stream::new(dictionary! { "ShadingType" => 4, "ColorSpace" => "DeviceRGB", "Decode" => vec![0.into(); 10] }, vec![0; 20]);
        let (mut doc, _) = doc_with("/S sh", |doc| {
            let id = doc.add_object(sh);
            dictionary! { "Shading" => dictionary! { "S" => id } }
        });
        assert_eq!(run(&mut doc).kept, BTreeMap::from([(Kept::Gradient, 1)]));
    }
}
