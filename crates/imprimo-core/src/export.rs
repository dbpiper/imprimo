//! Export: PDF/X standard, output intent, metadata, output file names, writing all outputs.

use std::path::Path;

use lopdf::{Dictionary, Document, Object, SaveOptions, Stream};

use crate::cmyk::{Cmyk, CmykStats};
use crate::analyze::{analyze_for, reads_right_to_left, PageInfo};
use crate::crease::{apply_detected, detect_any};
use crate::i18n::{t, tf};
use crate::pdf::{as_array, name, text_obj, Copier};
use crate::pdfinfo::{detect_profile, icc_info, standard, SourceProfile, BUNDLED_ICC};
use crate::outline::{text_to_curves, CurveStats};
use crate::plan::{build_plan, Plan};
use crate::render::{render_sources, Layer, Rendered, RenderOptions, Source, CANCELLED};
use crate::settings::Settings;
use crate::{ImposeError, APP_NAME, VERSION};

#[derive(Debug, Clone, Default)]
pub struct ExportPlan {
    pub label: Option<String>,
    pub gts_version: Option<String>,
    pub gts_conformance: Option<String>,
    pub pdf_version: Option<String>,
    pub family: Option<String>,
    pub intent: Option<String>, // copy | icc
    pub icc_bytes: Option<Vec<u8>>,
    pub icc_desc: String,
    pub intent_id: Option<String>,
    pub warnings: Vec<String>,
}

fn set_std(ex: &mut ExportPlan, key: &str) {
    if let Some(s) = standard(key) {
        ex.label = Some(s.1.into());
        ex.gts_version = Some(s.2.into());
        ex.gts_conformance = s.3.map(String::from);
        ex.pdf_version = Some(s.4.into());
        ex.family = Some(s.5.into());
    }
}

pub fn resolve_export(s: &Settings, prof: &SourceProfile) -> ExportPlan {
    let mut ex = ExportPlan::default();
    let std = s.pdf_standard.as_str();
    if std == "keep" {
        if let Some(x) = &prof.pdfx {
            if let Some(key) = prof.standard_key() {
                set_std(&mut ex, key);
            } else {
                ex.label = Some(x.clone());
                ex.gts_version = prof.pdfx_version_key.clone();
                ex.gts_conformance = prof.pdfx_conformance.clone();
                ex.pdf_version = Some(if prof.pdf_version.as_str() > "1.6" { prof.pdf_version.clone() } else { "1.6".into() });
                ex.family = Some("x4".into());
            }
        }
    } else if standard(std).is_some() {
        set_std(&mut ex, std);
    }

    // converting to CMYK: only a CMYK profile describes the result
    let fits = |space: &str| !s.rgb_to_cmyk || space == "CMYK";
    let src_oi = prof.pdfx_intent().filter(|o| o.icc.as_ref().is_none_or(|i| fits(&i.colorspace)));
    let choice = if s.icc_profile.is_empty() { "keep" } else { s.icc_profile.as_str() };
    if choice == "keep" {
        if let Some(oi) = src_oi {
            ex.intent = Some("copy".into());
            ex.intent_id = Some(oi.identifier.clone());
            if matches!(ex.intent_id.as_deref(), None | Some("") | Some("Custom")) {
                if let Some(icc) = &oi.icc {
                    ex.intent_id = Some(icc.condition_id());
                }
            }
            ex.icc_desc = oi.label();
            if ex.label.is_some() && oi.icc.is_none() && ex.family.as_deref() == Some("x4") {
                ex.warnings.push(t("ex_no_icc_in_src"));
            }
            return ex;
        }
        if ex.label.is_none() {
            return ex;
        }
    }
    let mut data: Option<Vec<u8>> = None;
    if choice != "keep" && choice != "bundled" {
        data = std::fs::read(choice).ok().filter(|d| icc_info(d, None).is_some());
        if data.is_none() {
            ex.warnings.push(tf("ex_icc_missing", &[("path", &choice)]));
        } else if data.as_ref().and_then(|d| icc_info(d, None)).is_some_and(|i| !fits(&i.colorspace)) {
            ex.warnings.push(t("ex_icc_not_cmyk"));
            data = None;
        }
    }
    if data.is_none() {
        if choice == "keep" {
            ex.warnings.push(t("ex_icc_fallback"));
        }
        data = Some(BUNDLED_ICC.to_vec());
    }
    let data = data.unwrap();
    let Some(info) = icc_info(&data, None) else { return ex };
    ex.intent = Some("icc".into());
    ex.icc_desc = info.desc.clone();
    ex.intent_id = Some(info.condition_id());
    ex.icc_bytes = Some(data);
    ex
}

fn pdf_date(now: &chrono::DateTime<chrono::Local>) -> String {
    let off = now.offset().local_minus_utc() / 60;
    let sign = if off >= 0 { '+' } else { '-' };
    let off = off.abs();
    format!("{}{sign}{:02}'{:02}'", now.format("D:%Y%m%d%H%M%S"), off / 60, off % 60)
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Adds the standard, output intent and metadata to the imposed PDF; returns the save options.
pub fn finalize(rendered: &mut Rendered, src: &Document, prof: &SourceProfile, s: &Settings, filename: &str) -> SaveOptions {
    let map = rendered.map_for(src);
    let out = &mut rendered.doc;
    let ex = resolve_export(s, prof);
    for (_, pid) in out.get_pages() {
        if let Ok(pd) = out.get_dictionary_mut(pid) {
            if let Ok(mb) = pd.get(b"MediaBox").cloned() {
                pd.set("TrimBox", mb.clone());
                pd.set("BleedBox", mb);
            }
        }
    }
    let root_id = out.trailer.get(b"Root").and_then(|o| o.as_reference()).expect("root");
    let mut cp = Copier::with_map(src, map);
    let src_root = src.catalog().ok().cloned().unwrap_or_default();

    // output intent
    if ex.intent.as_deref() == Some("copy") {
        let mut arr = vec![];
        if let Some(ois) = src_root.get(b"OutputIntents").ok().and_then(|o| as_array(src, o)) {
            for oi in ois {
                let copied = cp.copy(out, oi);
                let id = match copied {
                    Object::Reference(id) => id,
                    other => out.add_object(other),
                };
                if let Ok(d) = out.get_dictionary_mut(id) {
                    let ident = d.get(b"OutputConditionIdentifier").ok().map(|o| match o {
                        Object::String(b, _) => crate::pdf::decode_text(b),
                        _ => String::new(),
                    });
                    let ident = ident.unwrap_or_default();
                    if (ident.is_empty() || ident == "Custom") && !matches!(ex.intent_id.as_deref(), None | Some("") | Some("Custom")) {
                        d.set("OutputConditionIdentifier", text_obj(ex.intent_id.as_deref().unwrap()));
                        d.set("RegistryName", text_obj("http://www.color.org"));
                    }
                }
                arr.push(Object::Reference(id));
            }
        }
        if !arr.is_empty() {
            out.get_dictionary_mut(root_id).unwrap().set("OutputIntents", Object::Array(arr));
        }
    } else if ex.intent.as_deref() == Some("icc") {
        let bytes = ex.icc_bytes.clone().unwrap();
        let info = icc_info(&bytes, None).unwrap();
        let mut sd = Dictionary::new();
        sd.set("N", Object::Integer(info.channels()));
        let mut st = Stream::new(sd, bytes);
        let _ = st.compress();
        let prof_id = out.add_object(st);
        let registered = ex.intent_id.as_deref().is_some_and(|i| !i.is_empty() && i != "Custom");
        let mut oi = Dictionary::new();
        oi.set("Type", name("OutputIntent"));
        oi.set("S", name("GTS_PDFX"));
        oi.set("OutputConditionIdentifier", text_obj(if registered { ex.intent_id.as_deref().unwrap() } else { "Custom" }));
        oi.set("OutputCondition", text_obj(&info.desc));
        oi.set("Info", text_obj(&info.desc));
        oi.set("RegistryName", text_obj("http://www.color.org"));
        oi.set("DestOutputProfile", Object::Reference(prof_id));
        let oid = out.add_object(oi);
        out.get_dictionary_mut(root_id).unwrap().set("OutputIntents", Object::Array(vec![Object::Reference(oid)]));
    }

    // layers (not allowed in PDF/X-1a and X-3)
    let fam = ex.family.as_deref();
    if fam == Some("x1a") || fam == Some("x3") {
        out.get_dictionary_mut(root_id).unwrap().remove(b"OCProperties");
    } else if let Ok(theirs) = src_root.get(b"OCProperties") {
        let theirs = cp.copy(out, theirs);
        let theirs_d = match &theirs {
            Object::Reference(id) => out.get_dictionary(*id).ok().cloned(),
            Object::Dictionary(d) => Some(d.clone()),
            _ => None,
        };
        let root = out.get_dictionary_mut(root_id).unwrap();
        if !root.has(b"OCProperties") {
            root.set("OCProperties", theirs);
        } else if let Some(td) = theirs_d {
            let groups: Vec<Object> = match td.get(b"OCGs") {
                Ok(Object::Array(a)) => a.clone(),
                _ => vec![],
            };
            if let Ok(Object::Dictionary(mine)) = root.get_mut(b"OCProperties") {
                if let Ok(Object::Array(a)) = mine.get_mut(b"OCGs") {
                    a.extend(groups.iter().cloned());
                }
                if let Ok(Object::Dictionary(d)) = mine.get_mut(b"D") {
                    if let Ok(Object::Array(on)) = d.get_mut(b"ON") {
                        on.extend(groups.iter().cloned());
                    }
                }
            }
        }
    }

    // Info + XMP (dates must match)
    let now = chrono::Local::now();
    let now = now.with_nanosecond_zero();
    let pdate = pdf_date(&now);
    let xdate = now.format("%Y-%m-%dT%H:%M:%S%:z").to_string();
    let tool = format!("{APP_NAME} {VERSION}");
    let title = if filename.is_empty() {
        APP_NAME.to_string()
    } else {
        Path::new(filename).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    };
    let producer = format!("{tool} (lopdf)");
    let mut info = Dictionary::new();
    info.set("Title", text_obj(&title));
    info.set("Creator", text_obj(&tool));
    info.set("Producer", text_obj(&producer));
    info.set("CreationDate", text_obj(&pdate));
    info.set("ModDate", text_obj(&pdate));
    info.set("Trapped", name("False"));
    if let Some(v) = &ex.gts_version {
        info.set("GTS_PDFXVersion", text_obj(v));
    }
    if let Some(c) = &ex.gts_conformance {
        info.set("GTS_PDFXConformance", text_obj(c));
    }
    let info_id = out.add_object(info);
    out.trailer.set("Info", Object::Reference(info_id));

    let mut attrs = vec![
        format!("xmp:CreateDate=\"{xdate}\""),
        format!("xmp:ModifyDate=\"{xdate}\""),
        format!("xmp:MetadataDate=\"{xdate}\""),
        format!("xmp:CreatorTool=\"{}\"", xml(&tool)),
        format!("pdf:Producer=\"{}\"", xml(&producer)),
        "pdf:Trapped=\"False\"".into(),
        format!("xmpMM:DocumentID=\"uuid:{}\"", uuid::Uuid::new_v4()),
        format!("xmpMM:InstanceID=\"uuid:{}\"", uuid::Uuid::new_v4()),
        "xmpMM:RenditionClass=\"default\"".into(),
        "xmpMM:VersionID=\"1\"".into(),
    ];
    if let Some(v) = &ex.gts_version {
        if fam == Some("x4") {
            attrs.push(format!("pdfxid:GTS_PDFXVersion=\"{}\"", xml(v)));
        } else {
            attrs.push(format!("pdfx:GTS_PDFXVersion=\"{}\"", xml(v)));
            if let Some(c) = &ex.gts_conformance {
                attrs.push(format!("pdfx:GTS_PDFXConformance=\"{}\"", xml(c)));
            }
        }
    }
    let pad = vec![" ".repeat(100); 20].join("\n");
    let xmp = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n \
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n  \
<rdf:Description rdf:about=\"\"\n    \
xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n    \
xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\n    \
xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n    \
xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\"\n    \
xmlns:pdfx=\"http://ns.adobe.com/pdfx/1.3/\"\n    \
xmlns:pdfxid=\"http://www.npes.org/pdfx/ns/id/\"\n    {}>\n   \
<dc:format>application/pdf</dc:format>\n   \
<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:title>\n  \
</rdf:Description>\n \
</rdf:RDF>\n\
</x:xmpmeta>\n{pad}\n<?xpacket end=\"w\"?>",
        attrs.join("\n    "),
        xml(&title)
    );
    let mut md = Dictionary::new();
    md.set("Type", name("Metadata"));
    md.set("Subtype", name("XML"));
    let mut ms = Stream::new(md, xmp.into_bytes());
    ms.allows_compression = false; // XMP stays readable for preflight tools
    let meta = out.add_object(ms);
    out.get_dictionary_mut(root_id).unwrap().set("Metadata", Object::Reference(meta));

    // like qpdf: a forced version for a standard, otherwise the source version, and at
    // least 1.5 because of object streams
    let version = match &ex.pdf_version {
        Some(v) => v.clone(),
        None => {
            if prof.pdf_version.as_str() > "1.5" { prof.pdf_version.clone() } else { "1.5".into() }
        }
    };
    save_options(out, &version)
}

/// Object streams for PDF 1.5 and newer, a classic xref table before that.
pub fn save_options(out: &mut Document, version: &str) -> SaveOptions {
    out.version = version.to_string();
    let modern = version >= "1.5";
    out.reference_table.cross_reference_type =
        if modern { lopdf::xref::XrefType::CrossReferenceStream } else { lopdf::xref::XrefType::CrossReferenceTable };
    SaveOptions::builder().use_object_streams(modern).use_xref_streams(modern).build()
}

trait NoNanos {
    fn with_nanosecond_zero(self) -> Self;
}

impl NoNanos for chrono::DateTime<chrono::Local> {
    fn with_nanosecond_zero(self) -> Self {
        use chrono::Timelike;
        self.with_nanosecond(0).unwrap_or(self)
    }
}

pub fn save(doc: &mut Document, path: &Path, opts: SaveOptions) -> Result<(), ImposeError> {
    doc.compress();
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| ImposeError(format!("{}: {e}", path.display())))?);
    doc.save_with_options(&mut f, opts).map_err(|e| ImposeError(format!("{}: {e}", path.display())))?;
    Ok(())
}

pub struct OutputPaths {
    pub print: String,
    pub layers: Vec<String>,
    pub combined: String,
    pub dummy: String,
}

/// Names of all outputs derived from the chosen print file name.
pub fn output_paths(base: &str, layers: &[&Layer]) -> OutputPaths {
    let p = Path::new(base);
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_else(|| ".pdf".into());
    let stem = match p.extension() {
        Some(e) => base[..base.len() - e.len() - 1].to_string(),
        None => base.to_string(),
    };
    let mut used: Vec<String> = vec![];
    let mut layer_paths = vec![];
    for ly in layers {
        let base_sfx = ly.suffix();
        let (mut sfx, mut n) = (base_sfx.clone(), 2);
        while used.contains(&sfx) {
            sfx = format!("{base_sfx}-{n}");
            n += 1;
        }
        used.push(sfx.clone());
        layer_paths.push(format!("{stem}_{sfx}{ext}"));
    }
    OutputPaths { print: format!("{stem}{ext}"), layers: layer_paths, combined: format!("{stem}_layers{ext}"), dummy: format!("{stem}_dummy{ext}") }
}

pub struct LoadedLayer {
    pub layer: Layer,
    pub doc: Document,
    pub infos: Vec<PageInfo>,
}

pub struct ExportWants {
    pub print: bool,
    pub layers: bool,
    pub combined: bool,
    pub dummy: bool,
}

/// What `export_outputs` wrote.
#[derive(Debug, Default)]
pub struct Exported {
    pub written: Vec<String>,
    /// text to outlines (None when switched off): all outputs together
    pub curves: Option<CurveStats>,
    /// RGB to CMYK (None when switched off): all outputs together
    pub cmyk: Option<CmykStats>,
}

/// Text → outlines when the settings ask for it (before the PDF/X finishing touches).
fn outline_text(doc: &mut Document, s: &Settings, acc: &mut Option<CurveStats>) {
    if !s.text_to_curves {
        return;
    }
    let st = text_to_curves(doc);
    let a = acc.get_or_insert_with(CurveStats::default);
    a.glyphs += st.glyphs;
    a.kept.extend(st.kept);
}

/// Where saving is (for a progress bar).
#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    /// sheet side `0` of `1` drawn
    Sheet(usize, usize),
    Cmyk,
    Curves,
    Write,
}

#[derive(Debug, Clone)]
pub struct Progress {
    /// 1-based number of the output file, of `files`
    pub file: usize,
    pub files: usize,
    pub path: String,
    pub stage: Stage,
    /// 0..1 over all files
    pub fraction: f64,
}

/// Write the selected outputs; returns the written paths. `progress` is told where saving
/// is; when it returns false, saving stops (the file being made is not written) and the
/// error is `export_cancelled`.
#[allow(clippy::too_many_arguments)]
pub fn export_outputs(
    src: &Document,
    infos: &[PageInfo],
    prof: &SourceProfile,
    plan: &Plan,
    s: &Settings,
    layers: &[LoadedLayer],
    base_path: &str,
    want: &ExportWants,
    filename: &str,
    progress: &dyn Fn(&Progress) -> bool,
) -> Result<Exported, ImposeError> {
    let paths = output_paths(base_path, &layers.iter().map(|l| &l.layer).collect::<Vec<_>>());
    let combined = want.combined && !layers.is_empty();
    let files = want.print as usize + if want.layers { paths.layers.len() } else { 0 } + combined as usize + want.dummy as usize;
    let files = files.max(1);
    let file = std::cell::Cell::new(0usize);
    let cur_path = std::cell::RefCell::new(String::new());
    let cancelled = || ImposeError(t("export_cancelled"));
    // share of one file: drawing the sheets, then text to outlines, then writing
    let (draw_end, cmyk_end, curves_end) = match (s.rgb_to_cmyk, s.text_to_curves) {
        (false, false) => (0.85, 0.85, 0.85),
        (false, true) => (0.75, 0.75, 0.9),
        (true, false) => (0.4, 0.85, 0.85),
        (true, true) => (0.35, 0.75, 0.9),
    };
    let cmyk = s.rgb_to_cmyk.then(|| Cmyk::for_export(s, src, prof));
    let mut cmyk_stats = cmyk.as_ref().map(|_| CmykStats::default());
    let report = |stage: Stage| -> bool {
        let within = match stage {
            Stage::Sheet(i, n) => draw_end * i as f64 / n.max(1) as f64,
            Stage::Cmyk => draw_end,
            Stage::Curves => cmyk_end,
            Stage::Write => curves_end,
        };
        let f = file.get();
        progress(&Progress { file: f, files, path: cur_path.borrow().clone(), stage, fraction: ((f.max(1) - 1) as f64 + within) / files as f64 })
    };
    let sheet_cb = |i: usize, n: usize| report(Stage::Sheet(i, n));
    let begin = |path: &str| {
        file.set(file.get() + 1);
        *cur_path.borrow_mut() = path.to_string();
    };
    let mut written = vec![];
    let mut curves: Option<CurveStats> = None;
    let opts = |label: Option<String>, layered: bool, dummy: bool| RenderOptions {
        filename: filename.to_string(),
        label,
        layered,
        dummy,
        progress: Some(&sheet_cb),
        ..Default::default()
    };
    let render = |srcs: &[Source], o: &RenderOptions| render_sources(srcs, plan, s, o).map_err(|e| if e == CANCELLED { cancelled() } else { ImposeError(e) });
    let mut emit = |mut out: Rendered, path: &str, pdfx: bool, written: &mut Vec<String>| -> Result<(), ImposeError> {
        if let (true, Some(c)) = (pdfx, &cmyk) {
            if !report(Stage::Cmyk) {
                return Err(cancelled());
            }
            let st = c.convert(&mut out.doc);
            cmyk_stats.get_or_insert_default().add(&st);
        }
        if pdfx && s.text_to_curves {
            if !report(Stage::Curves) {
                return Err(cancelled());
            }
            outline_text(&mut out.doc, s, &mut curves); // the fold dummy (no PDF/X) is a test print only
        }
        if !report(Stage::Write) {
            return Err(cancelled());
        }
        let so = if pdfx {
            finalize(&mut out, src, prof, s, filename)
        } else {
            save_options(&mut out.doc, "1.3")
        };
        save(&mut out.doc, Path::new(path), so)?;
        written.push(path.to_string());
        Ok(())
    };
    if want.print {
        begin(&paths.print);
        let out = render(&[Source::print(src, infos)], &opts(None, false, false))?;
        emit(out, &paths.print, true, &mut written)?;
    }
    if want.layers {
        for (ll, path) in layers.iter().zip(&paths.layers) {
            begin(path);
            let srcs = [ll.layer.source(&ll.doc, &ll.infos, "L", None, None)];
            let out = render(&srcs, &opts(Some(ll.layer.display_name()), false, false))?;
            emit(out, path, true, &mut written)?;
        }
    }
    let fam = resolve_export(s, prof).family;
    let layered = !matches!(fam.as_deref(), Some("x1a") | Some("x3"));
    if combined {
        begin(&paths.combined);
        let mut srcs = vec![];
        for (k, ll) in layers.iter().filter(|l| l.layer.position == "below").enumerate() {
            srcs.push(ll.layer.source(&ll.doc, &ll.infos, &format!("B{k}"), Some(ll.layer.display_name()), None));
        }
        let mut p = Source::print(src, infos);
        p.ocg = Some(t("layer_print"));
        srcs.push(p);
        for (k, ll) in layers.iter().filter(|l| l.layer.position != "below").enumerate() {
            srcs.push(ll.layer.source(&ll.doc, &ll.infos, &format!("A{k}"), Some(ll.layer.display_name()), None));
        }
        let out = render(&srcs, &opts(None, layered, false))?;
        emit(out, &paths.combined, true, &mut written)?;
    }
    if want.dummy {
        begin(&paths.dummy);
        let out = render(&[], &opts(Some(t("dummy_label")), false, true))?;
        emit(out, &paths.dummy, false, &mut written)?; // a test print only: no PDF/X
    }
    Ok(Exported { written, curves, cmyk: cmyk_stats })
}

/// Open a PDF for imposing (decrypted when it only has an owner password).
pub fn open_pdf(path: &str) -> Result<Document, ImposeError> {
    let doc = Document::load(path).map_err(|e| ImposeError(tf("cant_open", &[("err", &e)])))?;
    if doc.is_encrypted() {
        return Err(ImposeError(t("pwd")));
    }
    Ok(doc)
}

/// Impose one file in one go (command line, tests).
pub fn impose_file(in_path: &str, out_path: &str, s: &Settings) -> Result<Plan, ImposeError> {
    impose_doc(open_pdf(in_path)?, in_path, out_path, s)
}

/// Like `impose_file` with nobody watching (hot folder, batch): a PDF that says it is read
/// right to left gets its spine on the right.
pub fn impose_unattended(in_path: &str, out_path: &str, s: &Settings) -> Result<Plan, ImposeError> {
    let doc = open_pdf(in_path)?;
    let mut s = s.clone();
    if reads_right_to_left(&doc) {
        s.spine = "right".into();
    }
    impose_doc(doc, in_path, out_path, &s)
}

fn impose_doc(doc: Document, in_path: &str, out_path: &str, s: &Settings) -> Result<Plan, ImposeError> {
    let src = crate::join::prepare(doc, s)?;
    let infos = analyze_for(&src, s)?;
    let mut s = s.clone();
    if s.crease == "pdf" {
        apply_detected(&mut s, &detect_any(&src, &infos));
    }
    let plan = build_plan(&infos, &s, None)?;
    let prof = detect_profile(&src);
    let name = Path::new(in_path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut out = render_sources(&[Source::print(&src, &infos)], &plan, &s, &RenderOptions { filename: name.clone(), ..Default::default() })
        .map_err(ImposeError)?;
    if s.rgb_to_cmyk {
        Cmyk::for_export(&s, &src, &prof).convert(&mut out.doc);
    }
    outline_text(&mut out.doc, &s, &mut None);
    let so = finalize(&mut out, &src, &prof, &s, &name);
    save(&mut out.doc, Path::new(out_path), so)?;
    Ok(plan)
}


#[cfg(test)]
mod progress_tests {
    use super::*;
    use crate::analyze::analyze;

    fn job() -> (Document, Vec<PageInfo>, Plan, Settings) {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/05_brozura_A5_12_stran.pdf");
        let src = open_pdf(path).unwrap();
        let mut s = Settings::default();
        s.mode = "booklet".into();
        s.text_to_curves = true;
        s.export_dummy = true;
        let infos = analyze(&src, 0.0, true).unwrap();
        let plan = build_plan(&infos, &s, None).unwrap();
        (src, infos, plan, s)
    }

    #[test]
    fn progress_goes_up_and_cancel_stops() {
        let (src, infos, plan, s) = job();
        let prof = detect_profile(&src);
        let dir = std::env::temp_dir().join(format!("imprimo-progress-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("x_imposed.pdf").to_string_lossy().into_owned();
        let want = ExportWants { print: true, layers: false, combined: false, dummy: true };
        let seen = std::cell::RefCell::new(vec![]);
        let ex = export_outputs(&src, &infos, &prof, &plan, &s, &[], &base, &want, "x.pdf", &|p| {
            seen.borrow_mut().push((p.file, p.stage.clone(), p.fraction));
            true
        })
        .unwrap();
        assert_eq!(ex.written.len(), 2);
        let seen = seen.into_inner();
        assert!(seen.windows(2).all(|w| w[1].2 >= w[0].2), "{seen:?}");
        assert!(seen.iter().any(|x| x.1 == Stage::Curves && x.0 == 1));
        assert!(!seen.iter().any(|x| x.1 == Stage::Curves && x.0 == 2)); // no outlines on the dummy
        assert!(seen.last().unwrap().2 < 1.0 && seen.last().unwrap().0 == 2);

        let base2 = dir.join("y_imposed.pdf").to_string_lossy().into_owned();
        let calls = std::cell::Cell::new(0);
        let r = export_outputs(&src, &infos, &prof, &plan, &s, &[], &base2, &want, "x.pdf", &|_| {
            calls.set(calls.get() + 1);
            calls.get() < 2
        });
        assert_eq!(r.unwrap_err().0, t("export_cancelled"));
        assert!(!Path::new(&base2).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
