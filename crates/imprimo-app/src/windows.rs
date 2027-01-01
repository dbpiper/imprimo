//! Secondary windows: cover with spine, spot colors, sample lessons, about, report, updates.

use std::path::{Path, PathBuf};

use imprimo_core::cover::{caliper, crease_positions, num_txt, prepare, spine_width, write_template, PAPERS};
use imprimo_core::i18n::{get_language, t, tf};
use imprimo_core::spots::{ase_bytes, SPOTS};
use imprimo_core::{APP_NAME, VERSION};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::{strip_tags, with_app, REPO_URL, SUPPORT_URL, WEBSITE};
use crate::{dialogs, main_ui, open_path, AboutDlg, AppWindow, CoverDlg, ExamplesDlg, Lesson, SpotRow, SpotsDlg, TextDlg};

fn ss(s: impl Into<SharedString>) -> SharedString {
    s.into()
}

// ---------------------------------------------------------------- cover

pub fn cover(ui: &AppWindow) {
    let d = ui.global::<CoverDlg>();
    let (w, h, pages, bleed, spine_side, last_dir) = with_app(|a| {
        let (w, h, p) = a.plan_book_size(ui);
        (w, h, p, ui.get_form().bleed as f64, ui.get_form().spine, a.last_dir.clone())
    })
    .unwrap_or((148.0, 210.0, 64, 3.0, 0, String::new()));
    let mut papers: Vec<SharedString> = PAPERS
        .iter()
        .map(|(key, g, v)| {
            let bulk = imprimo_core::analyze::fmt_g(*v);
            let bulk = if imprimo_core::i18n::decimal_comma() { bulk.replace('.', ",") } else { bulk };
            ss(tf(&format!("cover_paper_{key}"), &[("g", g), ("v", &bulk)]))
        })
        .collect();
    papers.push(ss(t("cover_paper_custom")));
    d.set_papers(ModelRc::new(VecModel::from(papers)));
    d.set_w(((w * 10.0).round() / 10.0) as f32);
    d.set_h(((h * 10.0).round() / 10.0) as f32);
    d.set_pages((pages + pages % 2).max(4) as f32);
    d.set_caliper(caliper(PAPERS[0].1, PAPERS[0].2) as f32);
    d.set_bleed(bleed as f32);
    d.set_spine(spine_side);

    let spine = |d: &CoverDlg| (spine_width(d.get_pages() as usize, d.get_caliper() as f64) * 10.0).round() / 10.0;
    let update = move |d: &CoverDlg| {
        let s = spine(d);
        let (w, h, b) = (d.get_w() as f64, d.get_h() as f64, d.get_bleed() as f64);
        let cw = 2.0 * w + s;
        d.set_result(ss(strip_tags(&tf(
            "cover_result",
            &[("s", &num_txt(s)), ("w", &num_txt(cw)), ("h", &num_txt(h)), ("wb", &num_txt(cw + 2.0 * b)), ("hb", &num_txt(h + 2.0 * b))],
        ))));
    };
    update(&d);
    let uw = ui.as_weak();
    d.on_update(move || {
        if let Some(ui) = uw.upgrade() {
            update(&ui.global::<CoverDlg>());
        }
    });
    let uw = ui.as_weak();
    d.on_paper_chosen(move |i| {
        let Some(ui) = uw.upgrade() else { return };
        let d = ui.global::<CoverDlg>();
        if let Some((_, g, v)) = PAPERS.get(i as usize) {
            d.set_caliper(caliper(*g, *v) as f32);
        }
        update(&d);
    });
    let uw = ui.as_weak();
    d.on_caliper_edited(move || {
        let Some(ui) = uw.upgrade() else { return };
        let d = ui.global::<CoverDlg>();
        if let Some((_, g, v)) = PAPERS.get(d.get_paper() as usize) {
            if (caliper(*g, *v) as f32 - d.get_caliper()).abs() > 1e-6 {
                d.set_paper(PAPERS.len() as i32); // custom
            }
        }
        update(&d);
    });
    let uw = ui.as_weak();
    let dir = last_dir.clone();
    d.on_save_template(move || {
        let Some(ui) = uw.upgrade() else { return };
        let d = ui.global::<CoverDlg>();
        let (w, h, s) = (d.get_w() as f64, d.get_h() as f64, spine(&d));
        let name = tf("cover_tpl_file", &[("w", &num_txt(w)), ("h", &num_txt(h)), ("s", &num_txt(s))]);
        let Some(p) = crate::dialogs::file(|d| d
            .set_title(t("cover_save_tpl").trim_end_matches('…'))
            .set_directory(&dir)
            .set_file_name(&name)
            .add_filter("PDF", &["pdf"])
            .save_file())
        else {
            return;
        };
        let mut path = p.to_string_lossy().into_owned();
        if !path.to_lowercase().ends_with(".pdf") {
            path += ".pdf";
        }
        let info = tf(
            "cover_tpl_info",
            &[("w", &num_txt(w)), ("h", &num_txt(h)), ("s", &num_txt(s)), ("p", &(d.get_pages() as usize)), ("c", &format!("{:.3}", d.get_caliper()))],
        );
        match write_template(&path, w, h, s, d.get_bleed() as f64, d.get_hinge() as f64, d.get_spine() == 1, &info) {
            Ok(_) => dialogs::info(&tf("cover_saved_tpl", &[("path", &path)])),
            Err(e) => dialogs::error(&tf("save_fail", &[("err", &e)])),
        }
    });
    let uw = ui.as_weak();
    d.on_make_cover(move || {
        let Some(ui) = uw.upgrade() else { return };
        let d = ui.global::<CoverDlg>();
        let Some(src) = dialogs::open_pdf(&t("cover_open_title"), &last_dir) else { return };
        let (w, h, s) = (d.get_w() as f64, d.get_h() as f64, spine(&d));
        let res = match prepare(&src, w, h, s, d.get_spine() == 1) {
            Ok(r) => r,
            Err(e) => {
                dialogs::warn(&e.0);
                return;
            }
        };
        let mut notes = res.warnings.clone();
        if res.blank_spine {
            notes.push(tf("cover_joined", &[("name", &Path::new(&res.path).file_name().unwrap_or_default().to_string_lossy())]));
            notes.push(t("cover_blank_spine"));
        }
        if !notes.is_empty() {
            dialogs::info(&notes.join("\n\n"));
        }
        let pos = crease_positions(w, res.spine_mm, d.get_hinge() as f64);
        d.set_open(false);
        with_app(|a| a.open_cover(&ui, &res.path, &pos, res.two_sided));
    });
    d.set_open(true);
}

// ---------------------------------------------------------------- spot colors

pub fn spots(last_dir: &str) {
    let Some(ui) = main_ui() else { return };
    let d = ui.global::<SpotsDlg>();
    let rows: Vec<SpotRow> = SPOTS
        .iter()
        .map(|sp| {
            let [c, m, y, k] = sp.cmyk.map(|v| v / 100.0);
            let rgb = |x: f32| (((1.0 - x) * (1.0 - k)) * 255.0).round() as u8;
            SpotRow {
                name: ss(sp.name),
                usage: ss(t(&format!("spot_use_{}", sp.kind))),
                cmyk: ss(sp.cmyk.iter().map(|v| imprimo_core::analyze::fmt_g(*v as f64)).collect::<Vec<_>>().join(" / ")),
                print: ss(if sp.technical { t("spots_no") } else { t("spots_yes") }),
                swatch: slint::Color::from_rgb_u8(rgb(c), rgb(m), rgb(y)),
                aliases: ss(tf("spots_aliases", &[("names", &sp.aliases.join(", "))])),
            }
        })
        .collect();
    d.set_rows(ModelRc::new(VecModel::from(rows)));
    let uw = ui.as_weak();
    d.on_copy_name(move |i| {
        let Some(ui) = uw.upgrade() else { return };
        let d = ui.global::<SpotsDlg>();
        if let Some(sp) = SPOTS.get(i as usize) {
            if let Ok(mut cb) = arboard::Clipboard::new() {
                let _ = cb.set_text(sp.name);
            }
            d.set_current(i);
            dialogs::info(&tf("spots_copied", &[("name", &sp.name)]));
        }
    });
    let dir = last_dir.to_string();
    d.on_save_ase(move || {
        let Some(p) = crate::dialogs::file(|d| d
            .set_title(t("spots_save"))
            .set_directory(&dir)
            .set_file_name("Imprimo-spot-colors.ase")
            .add_filter("Adobe Swatch Exchange", &["ase"])
            .save_file())
        else {
            return;
        };
        let mut path = p.to_string_lossy().into_owned();
        if !path.to_lowercase().ends_with(".ase") {
            path += ".ase";
        }
        match std::fs::write(&path, ase_bytes(&SPOTS, None)) {
            Ok(_) => dialogs::info(&tf("spots_saved", &[("path", &path)])),
            Err(e) => dialogs::warn(&tf("save_fail", &[("err", &e)])),
        }
    });
    d.set_current(0);
    d.set_open(true);
}

// ---------------------------------------------------------------- sample lessons

/// (lesson, main PDF, preset key)
pub const LESSONS: [(&str, &str, &str); 12] = [
    ("01", "01_vizitky_90x50_obojstranne.pdf", "preset_cards"),
    ("02", "02_vizitka_bez_spadavky.pdf", "preset_cards_1s"),
    ("03", "03_pozvanka_A5_na_polovicu.pdf", "preset_invite"),
    ("04", "04_DL_skladacka_zavinovacia.pdf", "preset_dl"),
    ("05", "05_brozura_A5_12_stran.pdf", "preset_booklet"),
    ("06", "06_vstupenky_cut_and_stack.pdf", "preset_tickets"),
    ("07", "07_vizitka_s_lakom.pdf", "preset_cards_1s"),
    ("08", "08_chybne_pdf_na_preflight.pdf", ""),
    ("09", "09_plagat_A2.pdf", "preset_poster"),
    ("10", "10_vizitky_jana.pdf", "preset_gang_cards"),
    ("11", "11_zbornik_A6_48_stran.pdf", "preset_signatures"),
    ("12", "12_vstupenka_na_cislovanie.pdf", "preset_tickets"),
];

/// examples/ next to the app (zip, .app Resources) or the Python checkout (development).
pub fn examples_dir() -> Option<PathBuf> {
    let mut dirs = vec![];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.join("examples"));
            dirs.push(d.join("../Resources/examples"));
            dirs.push(d.join("../examples"));
        }
    }
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")); // running from the repository
    dirs.into_iter().find(|d| d.is_dir())
}

pub fn examples(ui: &AppWindow) {
    let d = ui.global::<ExamplesDlg>();
    let dir = examples_dir();
    let lessons: Vec<Lesson> = LESSONS
        .iter()
        .map(|(num, pdf, _)| Lesson {
            title: ss(format!("{num}  {}", t(&format!("ex_{num}")))),
            desc: ss(t(&format!("ex_{num}_d"))),
            ok: dir.as_ref().is_some_and(|d| d.join(pdf).is_file()),
        })
        .collect();
    d.set_lessons(ModelRc::new(VecModel::from(lessons)));
    d.set_has_dir(dir.is_some());
    let (uw, dir2) = (ui.as_weak(), dir.clone());
    d.on_open_lesson(move |i| {
        let (Some(ui), Some(dir)) = (uw.upgrade(), dir2.clone()) else { return };
        let Some((_, pdf, preset)) = LESSONS.get(i as usize) else { return };
        ui.global::<ExamplesDlg>().set_open(false);
        let path = dir.join(pdf).to_string_lossy().into_owned();
        with_app(|a| {
            if !a.open_in_tab(&ui, |a| a.open_file(&ui, &path)) {
                return;
            }
            if !preset.is_empty() && a.src.is_some() {
                let idx = imprimo_core::presets::builtins().iter().position(|p| p.builtin == *preset);
                if let Some(k) = idx {
                    ui.set_job_index(k as i32 + 1);
                    a.job_chosen(&ui, k as i32 + 1);
                }
                if pdf.starts_with("12_") {
                    a.lesson_numbering(&ui);
                }
            }
        });
    });
    d.on_guide(|| {
        // the lessons are in Slovak and English; Czech readers get the Slovak ones
        let name = if get_language() != "en" { "CITAJ-MA.md" } else { "README.md" };
        open_path(&format!("{REPO_URL}/blob/main/examples/{name}"));
    });
    d.on_folder(move || {
        if let Some(d) = &dir {
            open_path(&d.to_string_lossy());
        }
    });
    d.set_open(true);
}

// ---------------------------------------------------------------- about, license

pub fn component_versions() -> String {
    let os = if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(windows) {
        "Windows"
    } else {
        "Linux"
    };
    format!("Rust · Slint 1.19 · lopdf 0.47 · PDFium (bblanchon chromium/8138) · {os} {}", std::env::consts::ARCH)
}

fn find_doc(names: &[&str]) -> Option<String> {
    let mut dirs = vec![];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.to_path_buf());
            dirs.push(d.join("../Resources"));
            dirs.push(d.join(".."));
        }
    }
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    for d in dirs {
        for n in names {
            if let Ok(t) = std::fs::read_to_string(d.join(n)) {
                return Some(t);
            }
        }
    }
    None
}

/// A long text over the window; `act` gets the (edited) text and the button 1 or 2.
pub fn text_window(title: &str, intro: &str, body: &str, editable: bool, actions: (&str, &str), act: impl Fn(String, i32) + 'static) {
    let Some(ui) = main_ui() else { return };
    let d = ui.global::<TextDlg>();
    d.set_dlg_title(ss(title));
    d.set_intro(ss(intro));
    d.set_body(ss(body));
    d.set_editable(editable);
    d.set_action1(ss(actions.0));
    d.set_action2(ss(actions.1));
    let uw = ui.as_weak();
    d.on_act(move |i| {
        if let Some(ui) = uw.upgrade() {
            act(ui.global::<TextDlg>().get_body().to_string(), i);
        }
    });
    d.set_open(true);
}

pub fn license() {
    match find_doc(&["LICENSE", "LICENSE.txt"]) {
        Some(txt) => text_window(&t("about_show_license"), "", &txt, false, ("", ""), |_, _| {}),
        None => open_path("https://www.gnu.org/licenses/gpl-3.0.html"),
    }
}

pub fn notices() {
    match find_doc(&["THIRD-PARTY-NOTICES.txt"]) {
        Some(txt) => text_window(&t("about_show_notices"), "", &txt, false, ("", ""), |_, _| {}),
        None => open_path(&format!("{REPO_URL}/blob/main/THIRD-PARTY-NOTICES.txt")),
    }
}

pub fn about() {
    let Some(ui) = main_ui() else { return };
    let d = ui.global::<AboutDlg>();
    d.set_version(ss(VERSION));
    d.set_components(ss(component_versions()));
    d.on_link(|which| open_path(if which == "repo" { REPO_URL } else { SUPPORT_URL }));
    d.on_show_license(license);
    d.on_show_notices(notices);
    d.set_open(true);
}

// ---------------------------------------------------------------- report a problem

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn report(ui: &AppWindow) {
    let info = with_app(|a| {
        let mut lines = vec![format!("{APP_NAME} {VERSION} (Rust)"), format!("System: {}", std::env::consts::OS), component_versions()];
        lines.push(format!("Language: {}", get_language()));
        if let (Some(_), Some(prof)) = (&a.src, &a.profile) {
            lines.push(format!("File: (name hidden) · {}", prof.pdfx.clone().or(prof.pdfa.clone()).unwrap_or("no PDF/X".into())));
        }
        let s = a.read_settings(ui);
        lines.push(format!("Mode: {}", s.mode));
        if let Some(p) = &a.plan {
            lines.push(format!("Result: {}", p.summary(&s)));
            if !p.warnings.is_empty() {
                lines.push(format!("Warnings: {}", p.warnings.join(" | ")));
            }
        }
        if let Some(e) = crate::crash::last() {
            lines.push(format!("Error: {e}"));
        }
        lines.join("\n")
    })
    .unwrap_or_default();
    let body = format!("{}\n\n\n---\n{info}", t("report_what_ph"));
    text_window(
        &t("report_title"),
        &strip_tags(&t("report_intro")),
        &body,
        true,
        (&t("report_copy"), &t("report_github")),
        move |text, i| {
            if let Ok(mut cb) = arboard::Clipboard::new() {
                let _ = cb.set_text(text.clone());
            }
            if i == 2 {
                let (what, sys) = text.split_once("\n---\n").unwrap_or((&text, ""));
                let title = what.lines().next().unwrap_or("").chars().take(80).collect::<String>();
                let title = if title.trim().is_empty() { t("report_default_title") } else { title };
                let url = format!(
                    "{REPO_URL}/issues/new?template=bug_report.yml&title={}&description={}&system={}",
                    urlencode(&title),
                    urlencode(what.trim()),
                    urlencode(&sys.chars().take(4000).collect::<String>())
                );
                open_path(&url);
            }
        },
    );
}

// ---------------------------------------------------------------- updates

pub const LATEST_URL: &str = "https://imprimo-imposition.github.io/imprimo/latest.json";

/// Sortable version: the numbers, then whether it is final, then the beta's number –
/// 0.9.0-beta.13 < 0.9.0 < 0.9.1-beta.1 < 0.9.1.
fn version_key(v: &str) -> (Vec<u32>, bool, Vec<u32>) {
    let nums = |s: &str| -> Vec<u32> { s.split('.').filter_map(|p| p.parse().ok()).collect() };
    let (main, pre) = v.trim().trim_start_matches('v').split_once('-').unwrap_or((v.trim().trim_start_matches('v'), ""));
    (nums(main), pre.is_empty(), nums(pre))
}

/// The package for this system in latest.json. Linux on ARM64 has its own key; without it the
/// release page opens (never the x86_64 package).
fn download_url(info: &serde_json::Value, os: &str, arch: &str) -> String {
    let key = match (os, arch) {
        ("windows", _) => "win",
        ("macos", _) => "mac",
        (_, "aarch64") => "linux-arm64",
        _ => "linux",
    };
    info["downloads"][key].as_str().or(info["page"].as_str()).unwrap_or(WEBSITE).to_string()
}

/// latest.json with the system curl (Windows 10/11, macOS and Linux have it) – one plain
/// download of a small public file, nothing about the user is sent.
fn fetch_latest() -> Result<serde_json::Value, String> {
    let exe = if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        format!(r"{root}\System32\curl.exe")
    } else {
        "curl".into()
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["-fsSL", "--max-time", "8", "-A", &format!("Imprimo/{VERSION}"), LATEST_URL]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

/// auto = at start, at most once a day, silent unless there is a newer version.
pub fn check_updates(ui: &AppWindow, auto: bool) {
    if auto {
        let skip = with_app(|a| {
            if !a.store.bool("updates/auto", true) {
                return true;
            }
            let today = chrono_today();
            if a.store.str("updates/last", "") == today {
                return true;
            }
            a.store.set("updates/last", today);
            false
        })
        .unwrap_or(true);
        if skip {
            return;
        }
    } else {
        with_app(|a| a.status(ui, &t("upd_checking"), 5));
    }
    let uw = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_latest();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(_ui) = uw.upgrade() else { return };
            update_result(res, auto);
        });
    });
}

fn chrono_today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    (secs / 86400).to_string()
}

fn update_result(res: Result<serde_json::Value, String>, auto: bool) {
    let info = match res {
        Ok(v) if v.get("version").is_some() => v,
        Ok(_) | Err(_) => {
            if !auto {
                dialogs::confirm(&t("upd_failed"), &t("upd_open_web"), &t("close"), |yes| {
                    if yes {
                        open_path(WEBSITE);
                    }
                });
            }
            return;
        }
    };
    let latest = info["version"].as_str().unwrap_or("0").to_string();
    if version_key(&latest) <= version_key(VERSION) {
        if !auto {
            dialogs::info(&tf("upd_current", &[("v", &VERSION)]));
        }
        return;
    }
    if auto && with_app(|a| a.store.str("updates/skipped", "") == latest).unwrap_or(false) {
        return;
    }
    let lang = get_language();
    let notes: Vec<String> = info["notes"][lang.as_str()]
        .as_array()
        .or(if lang == "cs" { info["notes"]["sk"].as_array() } else { None })
        .or(info["notes"]["en"].as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| format!("• {s}"))).collect())
        .unwrap_or_default();
    let url = download_url(&info, std::env::consts::OS, std::env::consts::ARCH);
    let msg = format!(
        "{}\n\n{}\n\n{}",
        strip_tags(&tf("upd_new", &[("v", &latest), ("cur", &VERSION)])),
        notes.join("\n"),
        strip_tags(&t("upd_how"))
    );
    // automatic check: Download / Later, "skip this version" as a quiet link (Escape = Later)
    let (buttons, esc) = if auto {
        (vec![(t("upd_skip"), dialogs::LINK), (t("upd_later"), dialogs::RIGHT), (t("upd_download"), dialogs::PRIMARY)], 1)
    } else {
        (vec![(t("close"), dialogs::RIGHT), (t("upd_download"), dialogs::PRIMARY)], 0)
    };
    let download = buttons.len() as i32 - 1;
    dialogs::choose(1, &msg, &buttons, esc, move |i| {
        if i == download {
            open_path(&url);
        } else if auto && i == 0 {
            with_app(|a| a.store.set("updates/skipped", latest.clone()));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{download_url, version_key};

    #[test]
    fn versions_in_order() {
        let v = ["0.8.1", "0.9.0-beta.2", "0.9.0-beta.13", "0.9.0", "0.9.1-beta.1", "0.9.1", "0.10.0", "1.0.0"];
        for w in v.windows(2) {
            assert!(version_key(w[0]) < version_key(w[1]), "{} < {}", w[0], w[1]);
        }
        assert_eq!(version_key("v0.9.0"), version_key("0.9.0"));
    }

    #[test]
    fn download_for_the_system() {
        let mut info = serde_json::json!({"page": "P", "downloads": {"win": "W", "mac": "M", "linux": "L", "linux-arm64": "A"}});
        assert_eq!(download_url(&info, "windows", "x86_64"), "W");
        assert_eq!(download_url(&info, "macos", "aarch64"), "M");
        assert_eq!(download_url(&info, "linux", "x86_64"), "L");
        assert_eq!(download_url(&info, "linux", "aarch64"), "A");
        info["downloads"].as_object_mut().unwrap().remove("linux-arm64");
        assert_eq!(download_url(&info, "linux", "aarch64"), "P");
    }
}
