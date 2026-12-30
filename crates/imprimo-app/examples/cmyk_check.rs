//! RGB → CMYK check (development): converts PDFs, looks for RGB that is left and renders
//! the original and the result side by side with pdfium.
//!
//! cargo run --release -p imprimo-app --example cmyk_check -- out_dir file.pdf…

use std::path::Path;

use imprimo_core::cmyk::Cmyk;
use imprimo_core::pdfinfo::BUNDLED_ICC;
use pdfium_render::prelude::*;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out_dir = Path::new(&args[0]);
    std::fs::create_dir_all(out_dir).unwrap();
    let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium/mac-univ/lib").join(Pdfium::pdfium_platform_library_name());
    let pdfium = Pdfium::new(Pdfium::bind_to_library(&lib).expect("pdfium"));
    let conv = Cmyk::new(BUNDLED_ICC).unwrap();
    for (n, input) in args[1..].iter().enumerate() {
        let stem = Path::new(input).file_stem().unwrap().to_string_lossy().into_owned();
        let Ok(mut doc) = lopdf::Document::load(input) else {
            println!("{stem}: can't open");
            continue;
        };
        let before = imprimo_core::preflight::scan(&doc, None);
        let rgb = |f: &imprimo_core::preflight::Findings| f.rgb_device.union(&f.rgb_icc).count();
        if rgb(&before) == 0 && std::env::var("ALL").is_err() {
            continue;
        }
        let t = std::time::Instant::now();
        let st = conv.convert(&mut doc);
        let ms = t.elapsed().as_millis();
        let out = out_dir.join(format!("{n:02}.pdf"));
        doc.compress();
        doc.save(&out).unwrap();
        let after = imprimo_core::preflight::scan(&lopdf::Document::load(&out).unwrap(), None);
        let kb = |p: &Path| std::fs::metadata(p).unwrap().len() / 1024;
        println!(
            "{n:02} {stem}: {} images, {} gradients, {} colors, kept {:?} · RGB pages {} → {} · {ms} ms · {} → {} kB",
            st.images, st.gradients, st.colors, st.kept, rgb(&before), rgb(&after), kb(Path::new(input)), kb(&out)
        );
        let (Ok(a), Ok(b)) = (pdfium.load_pdf_from_file(input, None), pdfium.load_pdf_from_file(&out, None)) else {
            println!("   pdfium can't open it");
            continue;
        };
        let cfg = PdfRenderConfig::new().set_target_width(700).set_maximum_height(900).render_form_data(false);
        let page = before.rgb_device.union(&before.rgb_icc).next().copied().unwrap_or(1) as i32 - 1;
        let img = |d: &PdfDocument| d.pages().get(page as _).unwrap().render_with_config(&cfg).unwrap().as_image().unwrap().into_rgb8();
        let (ia, ib) = (img(&a), img(&b));
        let mut pair = image::RgbImage::from_pixel(ia.width() * 2 + 10, ia.height(), image::Rgb([255, 0, 255]));
        image::imageops::replace(&mut pair, &ia, 0, 0);
        image::imageops::replace(&mut pair, &ib, ia.width() as i64 + 10, 0);
        pair.save(out_dir.join(format!("{n:02}.png"))).unwrap();
    }
}
