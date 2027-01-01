//! Command line: imprimo-cli input.pdf output.pdf --set mode=booklet --set bleed=3

use imprimo_core::export::impose_file;
use imprimo_core::{i18n, Settings};

fn usage() -> ! {
    eprintln!(
        "usage: imprimo-cli INPUT.pdf OUTPUT.pdf [--set KEY=VALUE]... [--lang cs|sk|en]\n\n\
         a setting, e.g. mode=booklet, sheet_w=320, duplex=true\n\
         settings: {}",
        Settings::field_names().join(", ")
    );
    std::process::exit(2)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut pos = vec![];
    let mut s = Settings::default();
    let mut layers: Vec<(String, String)> = vec![];
    while let Some(a) = args.next() {
        match a.as_str() {
            "--set" => {
                let kv = args.next().unwrap_or_else(|| usage());
                let (k, v) = kv.split_once('=').unwrap_or_else(|| usage());
                if let Err(e) = s.set_field(k, v) {
                    eprintln!("Error: {e}");
                    std::process::exit(2);
                }
            }
            "--lang" => i18n::set_language(&args.next().unwrap_or_else(|| usage())),
            "--preflight" => {
                let path = args.next().unwrap_or_else(|| usage());
                preflight(&path);
                return;
            }
            "-h" | "--help" => usage(),
            "--layer" => {
                // path or path:kind (varnish, white, diecut, foil, custom)
                let v = args.next().unwrap_or_else(|| usage());
                let (p, k) = match v.rsplit_once(':') {
                    Some((p, k)) if !k.contains('/') => (p.to_string(), k.to_string()),
                    _ => (v.clone(), "varnish".to_string()),
                };
                layers.push((p, k));
            }
            _ if a.starts_with("--set=") => {
                let (k, v) = a[6..].split_once('=').unwrap_or_else(|| usage());
                if let Err(e) = s.set_field(k, v) {
                    eprintln!("Error: {e}");
                    std::process::exit(2);
                }
            }
            _ => pos.push(a),
        }
    }
    if pos.len() != 2 {
        usage();
    }
    if !layers.is_empty() || s.export_combined || s.export_dummy {
        export_all(&pos[0], &pos[1], &s, &layers);
        return;
    }
    match impose_file(&pos[0], &pos[1], &s) {
        Ok(plan) => {
            for w in &plan.warnings {
                println!("Warning: {w}");
            }
            println!(
                "{} | sheets: {} | PDF pages: {} | usage {:.0}%",
                plan.summary(&s),
                plan.n_sheets,
                plan.sides.len(),
                plan.utilization() * 100.0
            );
        }
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}

/// Source check as JSON (used by tools/compare.py).
fn preflight(path: &str) {
    use imprimo_core::preflight::{evaluate, scan};
    let doc = match imprimo_core::export::open_pdf(path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };
    let f = scan(&doc, None);
    let sel: std::collections::BTreeSet<usize> = f.scanned.clone();
    let ev = |fam: Option<&str>| evaluate(&f, fam, &sel, None, None, false).into_iter().map(|(l, t)| format!("{}|{t}", l.as_str())).collect::<Vec<_>>();
    let ppi: std::collections::BTreeMap<String, i64> = f.min_ppi.iter().map(|(k, v)| (k.to_string(), v.round() as i64)).collect();
    let out = serde_json::json!({
        "fonts_missing": f.fonts_missing, "rgb_device": f.rgb_device, "rgb_icc": f.rgb_icc, "lab": f.lab,
        "transparency": f.transparency, "jpx": f.jpx, "optional_content": f.optional_content,
        "spots": f.spots, "min_ppi": ppi, "overprint": f.overprint,
        "eval_none": ev(None), "eval_x1a": ev(Some("x1a")), "eval_x4": ev(Some("x4")),
    });
    println!("{out}");
}

/// All outputs (print, layers, combined, fold dummy) like the app's Save.
fn export_all(input: &str, output: &str, s: &Settings, layers: &[(String, String)]) {
    use imprimo_core::export::{export_outputs, open_pdf, ExportWants, LoadedLayer};
    use imprimo_core::render::Layer;
    let run = || -> Result<imprimo_core::export::Exported, imprimo_core::ImposeError> {
        let src = imprimo_core::join::prepare(open_pdf(input)?, s)?;
        let infos = imprimo_core::analyze_for(&src, s)?;
        let plan = imprimo_core::build_plan(&infos, s, None)?;
        let prof = imprimo_core::pdfinfo::detect_profile(&src);
        let mut loaded = vec![];
        for (p, k) in layers {
            let doc = imprimo_core::join::prepare(open_pdf(p)?, s)?;
            let li = imprimo_core::analyze_for(&doc, s)?;
            loaded.push(LoadedLayer { layer: Layer::new(p, k), doc, infos: li });
        }
        let want = ExportWants {
            print: s.export_print || loaded.is_empty(),
            layers: !loaded.is_empty() && s.export_layers,
            combined: !loaded.is_empty() && s.export_combined,
            dummy: s.export_dummy && (s.mode == "booklet" || s.mode == "signatures"),
        };
        let name = std::path::Path::new(input).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        export_outputs(&src, &infos, &prof, &plan, s, &loaded, output, &want, &name, &|_| true)
    };
    match run() {
        Ok(ex) => {
            for p in ex.written {
                println!("{p}");
            }
            if let Some(c) = ex.cmyk {
                let kept: usize = c.kept.values().sum();
                println!("RGB to CMYK: {} images, {} gradients, {} colors{}", c.images, c.gradients, c.colors, if kept == 0 { String::new() } else { format!(", left in RGB: {:?}", c.kept) });
            }
            if let Some(c) = ex.curves {
                let kept = c.kept.into_iter().collect::<Vec<_>>().join(", ");
                println!("Text to outlines: {} glyphs{}", c.glyphs, if kept.is_empty() { String::new() } else { format!(", left as text: {kept}") });
            }
        }
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}
