//! Imprimo desktop app (Slint).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();


/// Translations and number formatting for the texts of a window (every Slint window
/// has its own copy of the `T` global).
#[macro_export]
macro_rules! install_tr {
    ($w:expr) => {{
        let tr = $w.global::<$crate::T>();
        tr.on_tr(|_rev, key| $crate::app::strip_tags(&imprimo_core::i18n::t(&key)).into());
        tr.on_trf(|_rev, key, params| {
            let pairs: Vec<(String, String)> =
                params.split('|').filter_map(|p| p.split_once('=').map(|(a, b)| (a.to_string(), b.to_string()))).collect();
            let refs: Vec<(&str, &dyn std::fmt::Display)> = pairs.iter().map(|(a, b)| (a.as_str(), b as &dyn std::fmt::Display)).collect();
            $crate::app::strip_tags(&imprimo_core::i18n::tf(&key, &refs)).into()
        });
        tr.on_fmt_num(|v, dec, comma| {
            let s = format!("{:.*}", dec.max(0) as usize, v);
            if comma { s.replace('.', ",").into() } else { s.into() }
        });
        tr.on_parse_num(|text, fallback| {
            let s: String = text.trim().replace(',', ".").chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-').collect();
            s.parse::<f32>().unwrap_or(fallback)
        });
        tr.set_decimal_comma(imprimo_core::i18n::decimal_comma());
        // texts evaluated before the callbacks existed are evaluated again
        tr.set_rev(tr.get_rev() + 1);
        // the same light / dark as the main window (title bar once it is shown)
        let mode = $crate::THEME_MODE.lock().unwrap().clone();
        $w.global::<$crate::Palette>().set_color_scheme($crate::color_scheme(&mode));
        let weak = $w.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(30), move || {
            use slint::winit_030::WinitWindowAccessor;
            if let Some(d) = weak.upgrade() {
                d.window().with_winit_window(|w| w.set_theme($crate::window_theme(&mode)));
            }
        });
    }};
}

mod app;
mod crash;
#[cfg(all(unix, not(target_os = "macos")))]
mod linux;
mod hotfolder;
#[cfg(target_os = "macos")]
mod macos_open;
mod dialogs;
mod preview;
mod print;
mod seps;
mod start;
mod store;
mod windows;

use app::{with_app, App, APP};
use imprimo_core::i18n::{self, t, tf};
use slint::ComponentHandle;

/// The chosen appearance (system / light / dark) – dialogs follow it too.
pub static THEME_MODE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub fn color_scheme(mode: &str) -> slint::language::ColorScheme {
    match mode {
        "light" => slint::language::ColorScheme::Light,
        "dark" => slint::language::ColorScheme::Dark,
        _ => slint::language::ColorScheme::Unknown,
    }
}

pub fn window_theme(mode: &str) -> Option<slint::winit_030::winit::window::Theme> {
    match mode {
        "light" => Some(slint::winit_030::winit::window::Theme::Light),
        "dark" => Some(slint::winit_030::winit::window::Theme::Dark),
        _ => None,
    }
}

pub fn set_theme(ui: &AppWindow, mode: &str) {
    *THEME_MODE.lock().unwrap() = mode.to_string();
    let scheme = match mode {
        "light" => slint::language::ColorScheme::Light,
        "dark" => slint::language::ColorScheme::Dark,
        _ => slint::language::ColorScheme::Unknown,
    };
    ui.global::<Palette>().set_color_scheme(scheme);
    // the title bar (macOS, Windows) in the same light / dark as the app
    use slint::winit_030::{winit, WinitWindowAccessor};
    let wt = match mode {
        "light" => Some(winit::window::Theme::Light),
        "dark" => Some(winit::window::Theme::Dark),
        _ => None,
    };
    ui.window().with_winit_window(|w| w.set_theme(wt));
}

/// Windows / Linux: tells the window system the light / dark look Imprimo shows (Windows:
/// the title bar; GNOME / X11: the GTK theme variant of the frame). Also for "system", so the
/// frame matches what Slint resolved. Tries again until the native window exists.
#[cfg(not(target_os = "macos"))]
fn frame_theme(ui: &AppWindow) {
    frame_theme_at(ui, false);
}

#[cfg(not(target_os = "macos"))]
static FRAME_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `remap`: Linux reads the frame's light / dark only when the window is mapped, so after a
/// change in Settings the window is hidden and shown again at once (a short blink).
#[cfg(not(target_os = "macos"))]
fn frame_theme_at(ui: &AppWindow, remap: bool) {
    use slint::winit_030::{winit, WinitWindowAccessor};
    let dark = ui.global::<Theme>().get_dark();
    let t = if dark { winit::window::Theme::Dark } else { winit::window::Theme::Light };
    let done = ui.window().with_winit_window(|w| {
        if w.theme() == Some(t) && remap {
            return;
        }
        w.set_theme(Some(t));
        // not for the palette settling at start, only for a change the user makes
        if remap && cfg!(all(unix, not(target_os = "macos"))) && !ui.get_csd() && FRAME_READY.load(std::sync::atomic::Ordering::Relaxed) {
            w.set_visible(false);
            w.set_visible(true);
            w.focus_window();
        }
    });
    if done.is_none() {
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(50), move || {
            if let Some(ui) = w.upgrade() {
                frame_theme_at(&ui, remap);
            }
        });
    }
}

/// Open a file or folder in the system (Finder, Explorer, default PDF viewer).
pub fn open_path(path: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

thread_local! {
    /// The main window: panels (dialogs.slint) live in it.
    static MAIN_UI: std::cell::RefCell<Option<slint::Weak<AppWindow>>> = const { std::cell::RefCell::new(None) };
}

/// The main window (for panels opened from places without a handle to it).
pub fn main_ui() -> Option<AppWindow> {
    MAIN_UI.with(|m| m.borrow().as_ref().and_then(|w| w.upgrade()))
}

/// The cursor of the current tool, set through winit right after Slint's own (Slint updates
/// it only on pointer events and has no magnifier).
fn tool_cursor(ui: &AppWindow, alt: bool) {
    use slint::winit_030::{winit::window::CursorIcon, WinitWindowAccessor};
    let w = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(1), move || {
        let Some(ui) = w.upgrade() else { return };
        let icon = if ui.get_num_place_index() >= 0 {
            CursorIcon::Crosshair
        } else if ui.get_space_hand() {
            CursorIcon::Grab
        } else {
            match ui.get_tool() {
                1 => CursorIcon::Default,
                6 => CursorIcon::Pointer,
                2 | 4 | 5 => CursorIcon::Crosshair,
                3 if alt => CursorIcon::ZoomOut,
                3 => CursorIcon::ZoomIn,
                _ => CursorIcon::Grab,
            }
        };
        ui.window().with_winit_window(|win| win.set_cursor(icon));
    });
}

/// How the window buttons look: the system's own traffic lights (macOS), round GNOME
/// buttons (Linux) or flat Windows 11 buttons in the corner.
#[derive(Clone, Copy, PartialEq)]
enum Header {
    Mac,
    Gnome,
    Windows,
}

/// Imprimo's top bar as the window header: dragging, double click and the window buttons
/// follow the system's settings (macOS: “Double-click a window's title bar”, GNOME:
/// button-layout and action-double-click-titlebar).
fn own_header(ui: &AppWindow, style: Header) {
    use slint::winit_030::WinitWindowAccessor;
    ui.set_csd(true);
    match style {
        Header::Mac => {
            ui.set_native_buttons(true);
            ui.set_win_right(slint::ModelRc::default());
        }
        Header::Gnome => {
            ui.set_round_frame(true);
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let (l, r) = linux::button_layout();
                ui.set_win_left(slint::ModelRc::new(slint::VecModel::from(l)));
                ui.set_win_right(slint::ModelRc::new(slint::VecModel::from(r)));
            }
        }
        Header::Windows => ui.set_windows_buttons(true),
    }
    // the debug look on a Mac keeps the Mac's frame (a frameless window would not show)
    if cfg!(target_os = "macos") {
        ui.set_native_buttons(true);
    }
    let w = ui.as_weak();
    ui.on_win_drag(move || {
        if let Some(ui) = w.upgrade() {
            ui.window().with_winit_window(|win| {
                let _ = win.drag_window();
            });
        }
    });
    let w = ui.as_weak();
    ui.on_win_button(move |k| {
        if let Some(ui) = w.upgrade() {
            win_action(&ui, match k {
                0 => "minimize",
                1 => "toggle-maximize",
                _ => "close",
            });
        }
    });
    let w = ui.as_weak();
    ui.on_win_double_click(move || {
        if let Some(ui) = w.upgrade() {
            let act = match style {
                #[cfg(target_os = "macos")]
                Header::Mac => macos_open::double_click_action(),
                #[cfg(all(unix, not(target_os = "macos")))]
                Header::Gnome => linux_double_click_action(),
                _ => "toggle-maximize",
            };
            win_action(&ui, act);
        }
    });
    // keep the header in step with the window (keyboard shortcuts, dragging to the top
    // edge, full screen); on macOS AppKit lays the traffic lights out again on resize
    let w = ui.as_weak();
    let _ = ui.window().set_rendering_notifier(move |state, _| {
        if let slint::RenderingState::BeforeRendering = state {
            if let Some(ui) = w.upgrade() {
                let st = ui.window().with_winit_window(|win| (win.is_maximized(), win.fullscreen().is_some()));
                let Some((max, full)) = st else { return };
                if ui.get_win_maximized() != (max || full) {
                    ui.set_win_maximized(max || full);
                }
                #[cfg(target_os = "macos")]
                if style == Header::Mac {
                    let inset = if full { 0.0 } else { macos_open::LIGHTS_INSET };
                    if ui.get_lights_inset() != inset {
                        ui.set_lights_inset(inset);
                    }
                    if !full {
                        macos_open::hook_resize(&ui);
                        macos_open::place_lights(&ui);
                    }
                }
            }
        }
    });
    // X11 / Windows report a maximized window a moment after the resize was drawn: check
    // the state now and then too, so the corners and the maximize button follow
    let w = ui.as_weak();
    let t = slint::Timer::default();
    t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(250), move || {
        if let Some(ui) = w.upgrade() {
            let st = ui.window().with_winit_window(|win| win.is_maximized() || win.fullscreen().is_some());
            if let Some(max) = st {
                if ui.get_win_maximized() != max {
                    ui.set_win_maximized(max);
                }
            }
        }
    });
    std::mem::forget(t); // runs as long as the app
}

#[cfg(all(unix, not(target_os = "macos")))]
fn linux_double_click_action() -> &'static str {
    match linux::gsetting("action-double-click-titlebar").as_deref() {
        Some("minimize") => "minimize",
        Some("none") | Some("lower") | Some("menu") => "none",
        _ => "toggle-maximize",
    }
}
fn win_action(ui: &AppWindow, act: &str) {
    use slint::winit_030::WinitWindowAccessor;
    match act {
        "minimize" => {
            ui.window().with_winit_window(|win| win.set_minimized(true));
        }
        "toggle-maximize" => {
            ui.window().with_winit_window(|win| win.set_maximized(!win.is_maximized()));
        }
        "close" => {
            // the same way as the system's close button (asks about an unsaved project)
            let _ = ui.window().try_dispatch_event(slint::platform::WindowEvent::CloseRequested);
        }
        _ => {}
    }
}

fn main() -> Result<(), slint::PlatformError> {
    if let Ok(spec) = std::env::var("IMPRIMO_PROXY_TEST") {
        preview::proxy_selftest(&spec);
        return Ok(());
    }
    crash::install();
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux::install_desktop_entry();
        if let Err(e) = linux::backend().select() {
            eprintln!("backend: {e}");
        }
    }
    // macOS: content under a transparent title bar, so the traffic lights sit in the top bar
    #[cfg(target_os = "macos")]
    if let Err(e) = slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|a| {
            use slint::winit_030::winit::platform::macos::WindowAttributesExtMacOS;
            a.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true)
        })
        .select()
    {
        eprintln!("backend: {e}");
    }
    // Windows: without the system frame (Imprimo's own header) the window keeps the
    // shadow and the rounded corners of Windows 11
    #[cfg(windows)]
    if let Err(e) = slint::BackendSelector::new()
        .renderer_name("skia".into())
        .with_winit_window_attributes_hook(|a| {
            use slint::winit_030::winit::platform::windows::{CornerPreference, WindowAttributesExtWindows};
            a.with_undecorated_shadow(true).with_corner_preference(CornerPreference::Round)
        })
        .select()
    {
        eprintln!("backend: {e}");
    }
    let ui = AppWindow::new()?;
    // own window header: on Windows and Linux instead of the system frame
    // (IMPRIMO_SYSTEM_FRAME keeps the frame), on macOS the system's traffic lights inside
    // Imprimo's top bar. Debug builds: IMPRIMO_DEBUG_HEADER=windows|gnome shows that look
    // on any system (screenshots).
    let debug_header = match std::env::var("IMPRIMO_DEBUG_HEADER").as_deref() {
        Ok("windows") if cfg!(debug_assertions) => Some(Header::Windows),
        Ok("gnome") if cfg!(debug_assertions) => Some(Header::Gnome),
        _ => None,
    };
    if let Some(h) = debug_header {
        own_header(&ui, h);
    } else if cfg!(target_os = "macos") {
        own_header(&ui, Header::Mac);
    } else if std::env::var_os("IMPRIMO_SYSTEM_FRAME").is_none() {
        own_header(&ui, if cfg!(windows) { Header::Windows } else { Header::Gnome });
    }
    // Linux: the window's class / app id = the .desktop file's name (dock name and icon);
    // Slint needs its context first, so after the window exists, before it is shown
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = slint::set_xdg_app_id(linux::APP_ID);
    MAIN_UI.with(|m| *m.borrow_mut() = Some(ui.as_weak()));
    // Windows: started straight from the ZIP (Explorer unpacks only Imprimo.exe into a temp
    // folder – no pdfium, no examples): say how to unpack it first
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let dir = exe.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        let in_temp = std::env::var_os("TEMP").is_some_and(|t| dir.starts_with(&t));
        if in_temp && !dir.join("pdfium.dll").exists() {
            crash::diag(format!("started from a ZIP: {}", dir.display()));
            slint::Timer::single_shot(std::time::Duration::from_millis(400), || {
                dialogs::warn(&t("run_from_zip"));
            });
        }
    }
    #[cfg(target_os = "macos")]
    {
        macos_open::install();
        ui.set_native_turn_cursor(true);
    }

    install_tr!(ui);

    let app = App::new(&ui);
    // window size: the last one, or 1440 × 900 (less on a small screen – the OS fits it)
    {
        let st = &app.borrow().store;
        let w = st.get("window_w").and_then(|v| v.as_f64()).unwrap_or(1440.0).max(1100.0);
        let h = st.get("window_h").and_then(|v| v.as_f64()).unwrap_or(900.0).max(680.0);
        ui.window().set_size(slint::LogicalSize::new(w as f32, h as f32));
        ui.set_tab(st.get("tab").and_then(|v| v.as_i64()).unwrap_or(0).clamp(0, 2) as i32);
        ui.set_side_tab(st.get("side_tab").and_then(|v| v.as_i64()).unwrap_or(0).clamp(0, 1) as i32);
    }
    APP.with(|a| *a.borrow_mut() = Some(app));

    macro_rules! on {
        ($setter:ident, |$ui:ident, $a:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
            let w = ui.as_weak();
            ui.$setter(move |$($arg: $ty),*| {
                let Some($ui) = w.upgrade() else { return Default::default() };
                with_app(|$a| $body).unwrap_or_default()
            });
        }};
    }

    on!(on_changed, |ui, a| a.changed(&ui));
    ui.on_tidy_list(|text, caret| {
        let (text, caret, accept) = imprimo_core::tidy_page_list(&text, caret.max(0) as usize);
        Tidied { text: text.into(), caret: caret as i32, accept }
    });
    on!(on_join_toggled, |ui, a| a.join_toggled(&ui));
    on!(on_join_preset, |ui, a, i: i32| a.join_preset(&ui, i.max(0) as usize));
    on!(on_numbering_on, |ui, a| a.numbering_on(&ui));
    on!(on_sheet_changed, |ui, a| a.sheet_changed(&ui));
    on!(on_open_file, |ui, a| {
        if let Some(p) = dialogs::open_source(&t("open_title"), &a.last_dir.clone()) {
            a.open_in_tab(&ui, |a| a.open_file(&ui, &p));
        }
    });
    on!(on_fix_search, |ui, a, q: slint::SharedString| {
        let _ = &a;
        ui.set_fixes(app::model(start::search(&q)));
    });
    on!(on_open_recent, |ui, a, i: i32| {
        if let Some(p) = a.recent().get(i as usize).cloned() {
            a.open_in_tab(&ui, |a| a.open_any(&ui, &p));
        }
    });
    on!(on_clear_recent, |ui, a| {
        a.store.set("recent_files", Vec::<String>::new());
        a.fill_recent(&ui);
    });
    on!(on_save, |ui, a| a.save(&ui));
    on!(on_quit_app, |ui, a| a.may_quit(&ui, quit));
    on!(on_open_project, |ui, a| {
        let Some(p) = crate::dialogs::file(|d| d
            .set_title(t("proj_open").trim_end_matches('…'))
            .set_directory(&a.last_dir)
            .add_filter(t("proj_filter"), &["imprimo"])
            .pick_file())
        else {
            return;
        };
        let p = p.to_string_lossy().into_owned();
        a.open_in_tab(&ui, |a| a.open_project(&ui, &p));
    });
    on!(on_job_tab_select, |ui, a, i: i32| a.tab_select(&ui, i.max(0) as usize));
    on!(on_job_tab_close, |ui, a, i: i32| a.tab_close(&ui, i.max(0) as usize));
    on!(on_job_tab_new, |ui, a| a.tab_new(&ui));
    on!(on_job_tab_step, |ui, a, d: i32| a.tab_step(&ui, d));
    on!(on_save_project, |ui, a| {
        a.save_project(&ui, false);
    });
    on!(on_save_project_as, |ui, a| {
        a.save_project(&ui, true);
    });
    on!(on_package_project, |ui, a| a.package_project(&ui));
    on!(on_job_chosen, |ui, a, i: i32| a.job_chosen(&ui, i));
    on!(on_job_save, |ui, a| {
        let suggest = a.current_user_preset_name(&ui);
        let w = ui.as_weak();
        ask_text(&t("job_save_title"), &t("job_save_prompt"), &suggest, move |name| {
            let Some(ui) = w.upgrade() else { return };
            // a typed page list (an order, pages turned upside down) can go into the preset too
            let range = ui.get_form().range.trim().to_string();
            if range.is_empty() {
                with_app(|a| a.save_job_preset(&ui, &name, false));
                return;
            }
            let w = ui.as_weak();
            crate::dialogs::ask(&tf("job_save_range", &[("range", &range)]), move |keep| {
                if let Some(ui) = w.upgrade() {
                    with_app(|a| a.save_job_preset(&ui, &name, keep));
                }
            });
        });
    });
    on!(on_job_manage, |ui, a| manage_presets(&ui, a));
    on!(on_job_import, |ui, a| {
        let Some(p) = crate::dialogs::file(|d| d.set_title(t("job_import_action")).set_directory(&a.last_dir).add_filter("JSON", &["json"]).pick_file()) else {
            return;
        };
        let res = std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|txt| imprimo_core::presets::loads(&txt));
        match res {
            Ok(new) if !new.is_empty() => {
                let (merged, n) = imprimo_core::presets::merge(&a.job_presets, new);
                a.job_presets = merged;
                a.store_jobs(&ui);
                dialogs::info(&i18n::tf("job_imported", &[("n", &n)]));
            }
            Ok(_) => dialogs::warn(&i18n::tf("job_import_fail", &[("err", &p.display())])),
            Err(e) => dialogs::warn(&i18n::tf("job_import_fail", &[("err", &e)])),
        }
    });
    on!(on_job_export, |ui, a| {
        if a.job_presets.is_empty() {
            dialogs::info(&t("job_none_to_export"));
            return;
        }
        let Some(p) = crate::dialogs::file(|d| d
            .set_title(t("job_export_action"))
            .set_directory(&a.last_dir)
            .set_file_name("imprimo-predvolby.json")
            .add_filter("JSON", &["json"])
            .save_file())
        else {
            return;
        };
        let mut path = p.to_string_lossy().into_owned();
        if !path.to_lowercase().ends_with(".json") {
            path += ".json";
        }
        match std::fs::write(&path, imprimo_core::presets::file_text(&a.job_presets)) {
            Ok(_) => a.status(&ui, &i18n::tf("job_exported", &[("n", &a.job_presets.len()), ("path", &path)]), 8),
            Err(e) => dialogs::warn(&i18n::tf("save_fail", &[("err", &e)])),
        }
    });
    on!(on_manual_toggled, |ui, a, on: bool| a.manual_toggled(&ui, on));
    on!(on_gutter_double, |ui, a| {
        let mut f = ui.get_form();
        f.gutter_x = 2.0 * f.bleed;
        f.gutter_y = 2.0 * f.bleed;
        ui.set_form(f);
        a.changed(&ui);
    });
    on!(on_picked, |ui, a, c: i32, r: i32| a.picked(&ui, c, r));
    on!(on_picker_hover, |ui, a, c: i32, r: i32| a.picker_hover(&ui, c, r));
    on!(on_tile_target_chosen, |ui, a, i: i32| a.tile_target_chosen(&ui, i));
    on!(on_icc_chosen, |ui, a, i: i32| a.icc_chosen(&ui, i));
    on!(on_crease_pick, |ui, a| a.choose_crease_pdf(&ui));
    on!(on_crease_clear, |ui, a| a.remove_crease_pdf(&ui));
    on!(on_add_layer, |ui, a| a.add_layer(&ui));
    on!(on_layer_changed, |ui, a, i: i32, d: LayerData| a.layer_changed(&ui, i as usize, d));
    on!(on_layer_removed, |ui, a, i: i32| a.layer_removed(&ui, i as usize));
    on!(on_add_jobs, |ui, a| {
        let paths = dialogs::open_pdfs(&t("gang_add"), &a.last_dir.clone());
        if !paths.is_empty() {
            a.add_jobs(&ui, paths);
        }
    });
    on!(on_job_qty, |ui, a, i: i32, v: i32| a.job_qty(&ui, i as usize, v.max(1) as usize));
    on!(on_job_remove, |ui, a, i: i32| a.job_remove(&ui, i as usize));
    on!(on_section_toggled, |ui, a, i: i32, o: bool| {
        let _ = &ui;
        a.section_toggled(i as usize, o)
    });
    on!(on_view_mode, |ui, a, all: bool| a.set_view_mode(&ui, all));
    on!(on_step, |ui, a, d: i32| a.step(&ui, d));
    on!(on_side_face, |ui, a, back: bool| a.side_face(&ui, back));
    on!(on_run_changed, |ui, a| a.run_changed(&ui));
    on!(on_view_zoom_tool, |ui, a, kind: i32, x: f32, y: f32, alt: bool| a.zoom_tool(&ui, kind, x as f64, y as f64, alt));
    on!(on_view_measure, |ui, a, kind: i32, x: f32, y: f32, lock: bool| a.measure(&ui, kind, x as f64, y as f64, lock));
    on!(on_view_ink, |ui, a, x: f32, y: f32| a.ink_at(&ui, x as f64, y as f64));
    on!(on_view_crease, |ui, a, k: i32, x: f32, y: f32| a.crease_pointer(&ui, k, x as f64, y as f64));
    on!(on_view_skip, |ui, a, k: i32, x: f32, y: f32| a.skip_pointer(&ui, k, x as f64, y as f64));
    on!(on_skip_none, |ui, a| a.skip_none(&ui));
    on!(on_crease_op, |ui, a, op: i32| a.crease_op(&ui, op));
    on!(on_skip_tool_changed, |ui, a| a.show_skipped(&ui));
    on!(on_crease_tool_changed, |ui, a| a.render_current(&ui));
    on!(on_ink_clear, |ui, a| a.ink_clear(&ui));
    on!(on_dock_changed, |ui, a, left: bool| {
        a.store.set("tools_left", left);
        a.render_current(&ui);
    });
    on!(on_zoom, |ui, a, f: f32| a.zoom_by(&ui, f as f64, None));
    on!(on_zoom_fit, |ui, a| a.zoom_fit(&ui));
    on!(on_zoom_actual, |ui, a| a.zoom_actual(&ui));
    on!(on_view_resized, |ui, a| a.render_current(&ui));
    on!(on_view_pointer, |ui, a, k: i32, x: f32, y: f32, sh: bool| a.pointer(&ui, k, x as f64, y as f64, sh));
    on!(on_view_scroll, |ui, a, dx: f32, dy: f32, z: bool, sh: bool, x: f32, y: f32| {
        // Shift + wheel scrolls sideways (macOS does that by itself)
        let (dx, dy) = if sh && dx == 0.0 { (dy, 0.0) } else { (dx, dy) };
        a.scroll(&ui, dx as f64, dy as f64, z, x as f64, y as f64)
    });
    on!(on_view_double, |ui, a, x: f32, y: f32| a.toggle_zoom(&ui, x as f64, y as f64));
    on!(on_thumb_clicked, |ui, a, i: i32| a.open_side(&ui, i as usize));
    on!(on_page_clicked, |ui, a, i: i32| a.page_clicked(&ui, i as usize));
    on!(on_page_select, |ui, a, i: i32, range: bool, toggle: bool| a.page_select(&ui, i.max(0) as usize, range, toggle));
    on!(on_page_edit, |ui, a, op: slint::SharedString| a.page_edit(&ui, &op));
    ui.on_page_at(|x, y| with_app(|a| a.page_at(x, y)).unwrap_or(-1));
    ui.on_page_slot(|x, y| with_app(|a| a.page_slot(x, y)).unwrap_or(-1));
    on!(on_page_drop, |ui, a, from: i32, x: f32, y: f32| a.page_drop(&ui, from.max(0) as usize, x as f64, y as f64));
    on!(on_reset_edits, |ui, a| a.reset_edits(&ui));
    on!(on_append_pdf, |ui, a| {
        let files = dialogs::open_pdfs(&t("pe_append"), &a.last_dir.clone());
        if !files.is_empty() {
            a.append_pdfs(&ui, files);
        }
    });
    on!(on_side_clicked, |ui, a, i: i32| a.side_clicked(&ui, i as usize));
    on!(on_show_inner_sheet, |ui, a| a.show_inner_sheet(&ui));
    on!(on_side_tab_changed, |ui, a| {
        a.store.set("side_tab", ui.get_side_tab() as f64);
        a.request_sides(&ui);
    });
    on!(on_undo, |ui, a| a.undo_redo(&ui, -1));
    on!(on_tab_changed, |ui, a, i: i32| {
        app::relayout_soon(&ui);
        a.store.set("tab", i as i64)
    });
    on!(on_redo, |ui, a| a.undo_redo(&ui, 1));
    on!(on_guides_toggled, |ui, a| a.render_current(&ui));
    on!(on_issues_toggled, |ui, a| {
        a.store.set("show_issues", ui.get_show_issues());
        a.render_current(&ui);
    });
    on!(on_numbers_toggled, |ui, a| {
        a.store.set("page_numbers", ui.get_numbers());
        a.render_current(&ui);
    });
    on!(on_language, |ui, a, i: i32| {
        let choices = app::language_choices();
        let Some((choice, _)) = choices.get(i as usize) else { return };
        a.store.set("language", choice.as_str());
        let lang = app::effective_language(choice);
        let s = a.read_settings(&ui);
        let key = a.sheet_key(&ui);
        i18n::set_language(&lang);
        let tr = ui.global::<T>();
        tr.set_rev(tr.get_rev() + 1);
        a.build_texts(&ui);
        a.apply_settings(&ui, &s, Some(&key));
        a.refresh(&ui);
    });
    on!(on_theme, |ui, a, i: i32| {
        let mode = ["system", "light", "dark"][i.clamp(0, 2) as usize];
        a.store.set("theme", mode);
        ui.set_theme_index(i);
        set_theme(&ui, mode);
        a.render_current(&ui);
    });
    on!(on_github, |ui, a| {
        let _ = (&ui, &a);
        open_path(app::REPO_URL)
    });
    on!(on_support, |ui, a| {
        let _ = (&ui, &a);
        open_path(app::SUPPORT_URL)
    });
    // batch
    {
        let g = ui.global::<BatchDlg>();
        let w = ui.as_weak();
        g.on_add(move || {
            let Some(ui) = w.upgrade() else { return };
            let dir = with_app(|a| a.last_dir.clone()).unwrap_or_default();
            let files = dialogs::open_pdfs(&t("batch_add"), &dir);
            if !files.is_empty() {
                with_app(|a| a.batch_add(&ui, files));
            }
        });
        let w = ui.as_weak();
        g.on_clear(move || {
            if let Some(ui) = w.upgrade() {
                with_app(|a| a.batch_clear(&ui));
            }
        });
        let w = ui.as_weak();
        g.on_remove(move |i| {
            if let Some(ui) = w.upgrade() {
                with_app(|a| a.batch_remove(&ui, i.max(0) as usize));
            }
        });
        let w = ui.as_weak();
        g.on_choose_out(move || {
            let Some(ui) = w.upgrade() else { return };
            if let Some(p) = crate::dialogs::file(|d| d.set_title(t("batch_out")).pick_folder()) {
                ui.global::<BatchDlg>().set_out_dir(p.to_string_lossy().as_ref().into());
            }
        });
        let w = ui.as_weak();
        g.on_start(move || {
            if let Some(ui) = w.upgrade() {
                with_app(|a| a.batch_start(&ui));
            }
        });
        g.on_cancel(|| {
            with_app(|a| a.batch_stop());
        });
        ui.global::<NoteDlg>().on_choose(dialogs::note_chosen);
        let w = ui.as_weak();
        ui.global::<NoteDlg>().on_copy(move || {
            let Some(ui) = w.upgrade() else { return };
            let g = ui.global::<NoteDlg>();
            if let Ok(mut cb) = arboard::Clipboard::new() {
                if cb.set_text(g.get_full().to_string()).is_ok() {
                    g.set_copied(true);
                }
            }
        });
        ui.global::<ExportDlg>().on_cancel(|| {
            with_app(|a| a.export_stop());
        });
        let w = ui.as_weak();
        ui.global::<ExportDlg>().on_finish(move |what| {
            if let Some(ui) = w.upgrade() {
                with_app(|a| a.export_finish(&ui, what));
            }
        });
        let w = ui.as_weak();
        g.on_open_out(move || {
            let Some(ui) = w.upgrade() else { return };
            let out = ui.global::<BatchDlg>().get_out_dir().to_string();
            let dir = if out.is_empty() {
                with_app(|a| a.batch.first().and_then(|p| p.parent()).map(|d| d.to_string_lossy().into_owned())).flatten().unwrap_or_default()
            } else {
                out
            };
            if !dir.is_empty() {
                open_path(&dir);
            }
        });
    }

    // hot folder
    {
        let g = ui.global::<HotDlg>();
        let w = ui.as_weak();
        g.on_choose_dir(move || {
            let Some(ui) = w.upgrade() else { return };
            let start = ui.global::<HotDlg>().get_dir().to_string();
            if let Some(p) = crate::dialogs::file(|d| d.set_title(t("hot_title")).set_directory(&start).pick_folder()) {
                let dir = p.to_string_lossy().into_owned();
                ui.global::<HotDlg>().set_dir(dir.as_str().into());
                with_app(|a| {
                    a.store.set("hotfolder/dir", dir.as_str());
                    if a.hot.is_some() {
                        a.hot_set(&ui, true);
                    }
                });
            }
        });
        let w = ui.as_weak();
        g.on_toggled(move |on| {
            if let Some(ui) = w.upgrade() {
                with_app(|a| a.hot_set(&ui, on));
            }
        });
        let w = ui.as_weak();
        g.on_preset_changed(move |i| {
            if let Some(ui) = w.upgrade() {
                with_app(|a| {
                    a.store.set("hotfolder/preset", i as f64);
                    a.hot_update(&ui);
                });
            }
        });
        let w = ui.as_weak();
        g.on_open_dir(move || {
            if let Some(ui) = w.upgrade() {
                open_path(&ui.global::<HotDlg>().get_dir());
            }
        });
        let w = ui.as_weak();
        g.on_clear_dir(move || {
            if let Some(ui) = w.upgrade() {
                with_app(|a| a.hot_forget(&ui, false));
            }
        });
        with_app(|a| {
            g.set_dir(a.store.str("hotfolder/dir", "").as_str().into());
            g.set_preset(a.store.get("hotfolder/preset").and_then(|v| v.as_i64()).unwrap_or(0) as i32);
            if a.store.bool("hotfolder/on", false) {
                a.hot_set(&ui, true);
            }
        });
    }
    on!(on_show_best_sheet, |ui, a| a.best_sheet(&ui));
    on!(on_sep_changed, |ui, a| {
        if !ui.get_sep_mode() {
            ui.set_sep_readout("".into());
        }
        a.ink_parts(&ui);
        a.render_current(&ui);
    });
    on!(on_sep_toggle, |ui, a, i: i32| a.sep_toggle(&ui, i.max(0) as usize));
    on!(on_sep_single, |ui, a, i: i32| a.sep_single(&ui, i));
    on!(on_view_hover, |ui, a, x: f32, y: f32| a.view_hover(&ui, x as f64, y as f64));
    on!(on_num_field_edit, |ui, a, i: i32, key: slint::SharedString, v: f32| a.num_field_edit(&ui, i.max(0) as usize, &key, v as f64));
    on!(on_num_field_text, |ui, a, i: i32, part: i32, text: slint::SharedString| a.num_field_text(&ui, i.max(0) as usize, part, &text));
    on!(on_num_field_pick, |ui, a, i: i32, k: i32| a.num_field_pick(&ui, i.max(0) as usize, k));
    on!(on_num_item_opened, |ui, a, i: i32| a.num_item_opened(&ui, i.max(0) as usize));
    on!(on_num_source_chosen, |ui, a, table: bool| a.num_source_chosen(&ui, table));
    on!(on_pick_table, |ui, a| {
        a.pick_table(&ui);
    });
    on!(on_data_row_go, |ui, a, k: i32| a.data_row_go(&ui, k));
    on!(on_show_cut_plan, |ui, a| a.show_cut_plan(&ui));
    on!(on_images_change, |ui, a| a.images_change(&ui));
    macro_rules! img {
        ($setter:ident, |$ui:ident, $a:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
            let w = ui.as_weak();
            ui.global::<ImgDlg>().$setter(move |$($arg: $ty),*| {
                let Some($ui) = w.upgrade() else { return };
                with_app(|$a| $body);
            });
        }};
    }
    img!(on_size, |ui, a, i: i32| a.images_size(&ui, i.max(0) as usize));
    img!(on_own_size, |ui, a, w: f32, h: f32| a.images_own_size(&ui, w as f64, h as f64));
    img!(on_make_smaller, |ui, a| a.images_smaller(&ui));
    img!(on_fit, |ui, a, cover: bool, bleed: bool| a.images_fit(&ui, cover, bleed));
    img!(on_select, |ui, a, i: i32| a.images_select(&ui, i.max(0) as usize));
    img!(on_turn, |ui, a| a.images_turn(&ui));
    img!(on_center, |ui, a| a.images_center(&ui));
    img!(on_remove, |ui, a| a.images_remove(&ui));
    img!(on_drag, |ui, a, start: bool, dx: f32, dy: f32| a.images_drag(&ui, start, dx as f64, dy as f64));
    img!(on_done, |ui, a| a.images_done(&ui));
    img!(on_cancel, |ui, a| a.images_close(&ui));
    img!(on_add, |ui, a| {
        let files = dialogs::open_pictures(&t("img_add_title"), &a.last_dir.clone());
        if !files.is_empty() {
            a.images_add(&ui, files);
        }
    });
    on!(on_cut_step, |ui, a, i: i32| a.cut_step(&ui, i.max(0) as usize));
    on!(on_save_cut_slip, |ui, a| a.save_cut_slip(&ui));
    on!(on_help_changed, |_ui, a, on: bool| {
        a.store.set("help_marks", on);
    });
    {
        let w = ui.as_weak();
        ui.global::<Help>().on_ask(move |key| {
            if let Some(ui) = w.upgrade() {
                app::extras::help_ask(&ui, &key);
            }
        });
        let w = ui.as_weak();
        ui.global::<HelpDlg>().on_draw(move |key, v| {
            if let Some(ui) = w.upgrade() {
                app::extras::help_draw(&ui, &key, v as f64);
            }
        });
    }
    on!(on_num_field_add, |ui, a, kind: i32| a.num_field_add(&ui, kind));
    on!(on_num_field_align, |ui, a, i: i32, how: i32| a.num_field_align(&ui, i.max(0) as usize, how));
    on!(on_num_field_remove, |ui, a, i: i32| a.num_field_remove(&ui, i.max(0) as usize));
    on!(on_print, |ui, a| a.show_print(&ui));
    on!(on_fix_back, |ui, a| a.show_back(&ui));
    macro_rules! panel {
        ($global:ident, $setter:ident, |$u:ident, $a:ident| $body:expr) => {{
            let w = ui.as_weak();
            ui.global::<$global>().$setter(move || {
                if let Some($u) = w.upgrade() {
                    with_app(|$a| $body);
                }
            });
        }};
    }
    panel!(PrintDlg, on_changed, |ui, a| a.print_count(&ui));
    panel!(PrintDlg, on_go, |ui, a| a.print_go(&ui));
    panel!(BackDlg, on_size_chosen, |ui, a| a.back_size(&ui));
    panel!(BackDlg, on_print, |ui, a| a.back_print(&ui));
    panel!(BackDlg, on_save, |ui, a| a.back_save(&ui));
    panel!(BackDlg, on_measure, |ui, a| a.back_measure(&ui));
    panel!(BackDlg, on_changed, |ui, a| a.back_draw(&ui));
    panel!(BackDlg, on_apply, |ui, a| a.back_apply(&ui));
    on!(on_show_fold, |ui, a| {
        let Some(p) = &a.plan else { return };
        if !p.signatures.is_empty() {
            let mut start = 1;
            let sigs: Vec<SigInfo> = p
                .signatures
                .iter()
                .map(|n| {
                    let s = SigInfo { start, pages: *n as i32 };
                    start += *n as i32;
                    s
                })
                .collect();
            let g = ui.global::<SigFoldDlg>();
            g.set_sigs(slint::ModelRc::new(slint::VecModel::from(sigs)));
            let s = a.read_settings(&ui);
            g.set_sewn(s.binding == "sewn");
            g.set_rtl(s.spine_right());
            g.set_open(true);
            return;
        }
        let g = ui.global::<FoldDlg>();
        g.set_sheets(p.n_sheets.max(1) as i32);
        g.set_rtl(a.read_settings(&ui).spine_right());
        g.set_open(true);
    });
    on!(on_wizard_at_start_changed, |ui, a, on: bool| {
        let _ = &ui;
        a.store.set("wizard_at_start", on);
    });
    on!(on_ask_level_changed, |ui, a, ask: bool| {
        let _ = &ui;
        a.store.set("ask_level", ask);
    });
    on!(on_level_chosen, |ui, a, novice: bool| {
        let _ = &ui;
        a.store.set("level", if novice { "novice" } else { "advanced" });
    });
    on!(on_wizard_finish, |ui, a, job: i32, both: bool, sheet: i32| {
        a.apply_wizard(&ui, job.max(0) as usize, both, sheet.max(0) as usize);
        if a.src.is_none() {
            if let Some(p) = dialogs::open_source(&t("open_title"), &a.last_dir.clone()) {
                a.open_file(&ui, &p);
            }
        }
    });
    on!(on_tips_done, |ui, a| {
        let _ = &ui;
        a.store.set("tips_done", true);
        a.store.set("dock_seen", true);
    });
    ui.global::<SettingsDlg>().set_version(imprimo_core::VERSION.into());
    ui.global::<ShortcutsDlg>().set_mod(if cfg!(target_os = "macos") { "⌘".into() } else { "Ctrl".into() });
    {
        let w = ui.as_weak();
        ui.global::<SaveDlg>().on_confirm(move || {
            if let Some(ui) = w.upgrade() {
                with_app(|a| a.save_now(&ui, true));
            }
        });
    }
    // Windows / Linux: the window frame in the app's light / dark, once the window exists
    // and whenever the theme changes
    #[cfg(not(target_os = "macos"))]
    {
        let w = ui.as_weak();
        ui.on_chrome_changed(move || {
            if let Some(ui) = w.upgrade() {
                frame_theme_at(&ui, true);
            }
        });
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(0), move || {
            if let Some(ui) = w.upgrade() {
                frame_theme(&ui);
            }
        });
        slint::Timer::single_shot(std::time::Duration::from_millis(2000), || {
            FRAME_READY.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        // Linux: no "not responding" from GNOME while a file dialog is open
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let w = ui.as_weak();
            let t = std::rc::Rc::new(slint::Timer::default());
            let tw = std::rc::Rc::downgrade(&t);
            t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(100), move || {
                if w.upgrade().is_none_or(|ui| linux::no_ping(&ui)) {
                    if let Some(t) = tw.upgrade() {
                        t.stop();
                    }
                }
            });
            std::mem::forget(t);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let w = ui.as_weak();
        ui.on_chrome_changed(move || {
            if let Some(ui) = w.upgrade() {
                macos_open::titlebar(&ui);
            }
        });
        // menu icons as templates (again whenever Slint rebuilds menu items)
        let menu_timer = slint::Timer::default();
        menu_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(700), macos_open::template_menu_icons);
        std::mem::forget(menu_timer);
        // the window exists only once the event loop runs
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(0), move || {
            if let Some(ui) = w.upgrade() {
                macos_open::titlebar(&ui);
            }
        });
    }
    on!(on_accent_changed, |ui, a, blue: bool| {
        let _ = &ui;
        a.store.set("accent", if blue { "blue" } else { "violet" });
        #[cfg(target_os = "macos")]
        macos_open::dock_icon(blue);
    });
    on!(on_save_summary_changed, |ui, a, on: bool| {
        let _ = &ui;
        a.store.set("save_summary", on);
    });
    on!(on_ask_close_changed, |ui, a, on: bool| {
        let _ = &ui;
        a.store.set("ask_close", on);
    });
    on!(on_tool_labels_changed, |ui, a, on: bool| {
        let _ = &ui;
        a.store.set("tool_labels", on);
    });
    on!(on_updates_auto_changed, |ui, a, on: bool| {
        let _ = &ui;
        a.store.set("updates/auto", on);
    });
    on!(on_show_about, |ui, a| {
        let _ = (&ui, &a);
        windows::about()
    });
    on!(on_license, |ui, a| {
        let _ = (&ui, &a);
        windows::license()
    });
    on!(on_check_updates, |ui, a| {
        let _ = &a;
        windows::check_updates(&ui, false)
    });
    on!(on_report, |ui, a| {
        let _ = &a;
        windows::report(&ui)
    });
    on!(on_examples, |ui, a| {
        let _ = &a;
        windows::examples(&ui)
    });
    on!(on_cover, |ui, a| {
        let _ = &a;
        windows::cover(&ui)
    });
    on!(on_spots, |ui, a| {
        let _ = &ui;
        windows::spots(&a.last_dir.clone())
    });

    // the theme menu shows the stored choice
    with_app(|a| {
        let i = ["system", "light", "dark"].iter().position(|m| *m == a.store.str("theme", "system")).unwrap_or(0);
        ui.set_theme_index(i as i32);
        ui.set_updates_auto(a.store.bool("updates/auto", true));
        ui.set_dock_left(a.store.bool("tools_left", false));
        ui.set_show_tool_labels(a.store.bool("tool_labels", true));
        ui.set_save_summary(a.store.bool("save_summary", true));
        ui.set_ask_close(a.store.bool("ask_close", true));
        ui.global::<Help>().set_on(a.store.bool("help_marks", true));
        let blue = a.store.str("accent", "violet") == "blue";
        ui.global::<Theme>().set_blue(blue);
        #[cfg(target_os = "macos")]
        if blue {
            // after the event loop starts (NSApp exists then)
            slint::Timer::single_shot(std::time::Duration::from_millis(0), || macos_open::dock_icon(true));
        }
        ui.set_run_setup(a.store.get("run/setup").and_then(|v| v.as_f64()).unwrap_or(10.0) as f32);
        ui.set_run_pct(a.store.get("run/pct").and_then(|v| v.as_f64()).unwrap_or(3.0) as f32);
        ui.set_novice(a.store.str("level", "") == "novice");
        ui.set_level_known(!a.store.str("level", "").is_empty());
        ui.set_wizard_at_start(a.store.bool("wizard_at_start", false));
    });
    // the title bar color can be set only once the system window exists
    {
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(30), move || {
            if let Some(ui) = w.upgrade() {
                let mode = with_app(|a| a.store.str("theme", "system")).unwrap_or_default();
                set_theme(&ui, &mode);
            }
        });
    }

    // a PDF given on the command line (or by the system: “Open with”)
    if let Some(p) = std::env::args().nth(1).filter(|p| std::path::Path::new(p).exists()) {
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(50), move || {
            if let Some(ui) = w.upgrade() {
                with_app(|a| a.open_any(&ui, &p));
            }
        });
    } else {
        with_app(|a| a.refresh(&ui));
        // first start: beginner or advanced; beginners start with the guide
        let (level, ask, wizard) =
            with_app(|a| (a.store.str("level", ""), a.store.bool("ask_level", false), a.store.bool("wizard_at_start", false))).unwrap_or_default();
        if level.is_empty() || ask {
            ui.global::<WelcomeDlg>().set_open(true);
        } else if level == "novice" && wizard {
            ui.invoke_open_wizard();
        }
    }

    // PDFs dropped anywhere on the window (several files come one event each)
    {
        use slint::winit_030::{winit, WinitWindowAccessor};
        let dropped: std::rc::Rc<std::cell::RefCell<Vec<String>>> = Default::default();
        let w = ui.as_weak();
        let w2 = ui.as_weak();
        // trackpad gestures (macOS) and the middle button for panning
        let cursor = std::rc::Rc::new(std::cell::Cell::new((0.0f64, 0.0f64)));
        let middle = std::rc::Rc::new(std::cell::Cell::new(false));
        let zoom_mods = std::rc::Rc::new(std::cell::Cell::new(false)); // Ctrl / Cmd / Alt held
        let alt = std::rc::Rc::new(std::cell::Cell::new(false));
        let over_view = std::rc::Rc::new(std::cell::Cell::new(false));
        ui.window().on_winit_window_event(move |win, ev| {
            use winit::event::{ElementState, MouseButton, WindowEvent};
            let Some(ui) = w.upgrade() else { return slint::winit_030::EventResult::Propagate };
            let in_view = |(x, y): (f64, f64)| -> Option<(f64, f64)> {
                let (vx, vy) = (ui.get_view_x() as f64, ui.get_view_y() as f64);
                let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
                let (lx, ly) = (x - vx, y - vy);
                (lx >= 0.0 && ly >= 0.0 && lx <= vw && ly <= vh && !ui.get_overview_mode()).then_some((lx, ly))
            };
            // like in_view, but also over All sheets (pinch there changes the thumbnail size)
            let in_area = |(x, y): (f64, f64)| -> Option<(f64, f64)> {
                let (vx, vy) = (ui.get_view_x() as f64, ui.get_view_y() as f64);
                let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
                let (lx, ly) = (x - vx, y - vy);
                (lx >= 0.0 && ly >= 0.0 && lx <= vw && ly <= vh).then_some((lx, ly))
            };
            // Space / V / H switch the tool: show its cursor at once, not only after the next
            // mouse move (Slint updates the cursor on pointer events)
            if let WindowEvent::KeyboardInput { event, .. } = ev {
                use winit::keyboard::{Key, NamedKey};
                let tool_key = match &event.logical_key {
                    Key::Named(NamedKey::Space) => true,
                    Key::Character(c) => matches!(c.as_str(), "v" | "V" | "h" | "H" | "m" | "M" | "z" | "Z" | "i" | "I" | "b" | "B" | "x" | "X"),
                    _ => false,
                };
                if tool_key && in_view(cursor.get()).is_some() {
                    tool_cursor(&ui, alt.get());
                }
            }
            // the Zoom tool: Slint has no magnifier cursor, so set it when the pointer enters
            // the sheet and when Alt changes (+ / −)
            if let WindowEvent::CursorMoved { position, .. } = ev {
                let sf = win.scale_factor() as f64;
                let p = (position.x / sf, position.y / sf);
                let (dx, dy) = (p.0 - ui.get_dock_x() as f64, p.1 - ui.get_dock_y() as f64);
                let in_dock = dx >= 0.0 && dy >= 0.0 && dx <= ui.get_dock_w() as f64 && dy <= ui.get_dock_h() as f64;
                let inside = !in_dock && in_view(p).is_some();
                if inside && !over_view.get() && ui.get_tool() == 3 {
                    tool_cursor(&ui, alt.get());
                }
                over_view.set(inside);
            }
            if let WindowEvent::ModifiersChanged(m) = ev {
                let a = m.state().alt_key();
                if a != alt.get() {
                    alt.set(a);
                    if ui.get_tool() == 3 && in_view(cursor.get()).is_some() {
                        tool_cursor(&ui, a);
                    }
                }
            }
            match ev {
                WindowEvent::CursorMoved { position, .. } => {
                    let sf = win.scale_factor() as f64;
                    cursor.set((position.x / sf, position.y / sf));
                    if middle.get() {
                        let (vx, vy) = (ui.get_view_x() as f64, ui.get_view_y() as f64);
                        let (x, y) = cursor.get();
                        with_app(|a| a.pan(&ui, 1, x - vx, y - vy));
                    }
                }
                WindowEvent::PinchGesture { delta, .. } if delta.is_finite() => {
                    if let Some(p) = in_area(cursor.get()) {
                        with_app(|a| a.zoom_by(&ui, 1.0 + *delta, Some(p)));
                        return slint::winit_030::EventResult::PreventDefault;
                    }
                }
                WindowEvent::ModifiersChanged(m) => {
                    let st = m.state();
                    zoom_mods.set(st.control_key() || st.super_key() || st.alt_key());
                }
                // All sheets: Ctrl/Cmd + wheel changes the thumbnail size (the list scrolls otherwise)
                WindowEvent::MouseWheel { delta, .. } if zoom_mods.get() && ui.get_overview_mode() => {
                    if let Some(p) = in_area(cursor.get()) {
                        let dy = match delta {
                            winit::event::MouseScrollDelta::LineDelta(_, y) => *y as f64 * 40.0,
                            winit::event::MouseScrollDelta::PixelDelta(d) => d.y / win.scale_factor() as f64,
                        };
                        if dy != 0.0 {
                            with_app(|a| a.zoom_by(&ui, (dy / 400.0).exp(), Some(p)));
                        }
                        return slint::winit_030::EventResult::PreventDefault;
                    }
                }
                WindowEvent::DoubleTapGesture { .. } => {
                    if let Some((x, y)) = in_view(cursor.get()) {
                        with_app(|a| a.toggle_zoom(&ui, x, y));
                        return slint::winit_030::EventResult::PreventDefault;
                    }
                }
                WindowEvent::MouseInput { state, button: MouseButton::Middle, .. } => {
                    if *state == ElementState::Pressed {
                        if let Some((x, y)) = in_view(cursor.get()) {
                            middle.set(true);
                            with_app(|a| a.pan(&ui, 0, x, y));
                        }
                    } else if middle.get() {
                        middle.set(false);
                        with_app(|a| a.pan(&ui, 2, 0.0, 0.0));
                    }
                }
                _ => {}
            }
            if let WindowEvent::DroppedFile(p) = ev {
                let first = dropped.borrow().is_empty();
                dropped.borrow_mut().push(p.to_string_lossy().into_owned());
                if first {
                    let (w, dropped) = (w2.clone(), dropped.clone());
                    // open after the drop returns, so Finder is not kept waiting
                    slint::Timer::single_shot(std::time::Duration::from_millis(60), move || {
                        let paths = std::mem::take(&mut *dropped.borrow_mut());
                        if let Some(ui) = w.upgrade() {
                            with_app(|a| a.drop_files(&ui, paths));
                        }
                    });
                }
            }
            slint::winit_030::EventResult::Propagate
        });
    }

    // development: open a window at start for screenshots (tools/shot.sh)
    #[cfg(debug_assertions)]
    if let Ok(which) = std::env::var("IMPRIMO_DEBUG_WINDOW") {
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
            let Some(ui) = w.upgrade() else { return };
            match which.as_str() {
                "cover" => windows::cover(&ui),
                "spots" => windows::spots(""),
                "examples" => windows::examples(&ui),
                "about" => windows::about(),
                "settings" => ui.global::<SettingsDlg>().set_open(true),
                "welcome" => ui.global::<WelcomeDlg>().set_open(true),
                "hot" => ui.global::<HotDlg>().set_open(true),
                "seps" => ui.invoke_set_seps(true),
                "run" | "runsave" => {
                    ui.set_run_qty(500.0);
                    with_app(|a| {
                        a.run_changed(&ui);
                        if which == "runsave" {
                            a.save(&ui);
                        }
                    });
                }
                "measure" => {
                    with_app(|a| a.debug_measure(&ui));
                }
                "piece" => {
                    with_app(|a| a.debug_piece(&ui));
                }
                w if w.starts_with("cut") => {
                    ui.set_tab(2);
                    let i = w[3..].parse::<usize>().unwrap_or(0); // cut5: the sixth cut
                    with_app(|a| {
                        a.show_cut_plan(&ui);
                        a.cut_step(&ui, i);
                    });
                }
                w if w.starts_with("help-") => app::extras::help_ask(&ui, &w[5..]),
                "numbers" => {
                    ui.set_tab(1);
                    with_app(|a| a.lesson_numbering(&ui));
                    ui.set_num_look(true);
                    ui.invoke_show_section(1, 14, 2);
                }
                // IMPRIMO_DEBUG_TABLE=file.csv: name, seat and a QR code from a table
                "table" | "table1" | "qr-drag" => {
                    let open = if which == "table1" { 1 } else { 2 };
                    ui.set_tab(1);
                    with_app(|a| {
                        a.debug_table(&ui, &std::env::var("IMPRIMO_DEBUG_TABLE").unwrap_or_default(), open);
                    });
                    if which == "qr-drag" {
                        slint::Timer::single_shot(std::time::Duration::from_millis(1500), || {
                            if let Some(ui) = main_ui() {
                                with_app(|a| a.debug_qr_drag(&ui));
                            }
                        });
                    }
                }
                "keys" => ui.global::<ShortcutsDlg>().set_open(true),
                "print" => {
                    with_app(|a| a.show_print(&ui));
                }
                "back" => {
                    with_app(|a| a.show_back(&ui));
                }
                // the second step with values as if read from the paper
                "back2" => {
                    with_app(|a| {
                        a.show_back(&ui);
                        a.back_measure(&ui);
                        let g = ui.global::<BackDlg>();
                        g.set_x(1.2);
                        g.set_l(-0.5);
                        g.set_r(-0.9);
                        a.back_draw(&ui);
                    });
                }
                // with IMPRIMO_PRINT_TO=file.pdf: all sheets / the crosses, without a printer
                "print-run" => {
                    with_app(|a| a.show_print(&ui));
                    ui.global::<PrintDlg>().set_what(1);
                    ui.global::<PrintDlg>().set_by_hand(std::env::var_os("IMPRIMO_PRINT_BY_HAND").is_some());
                    ui.global::<PrintDlg>().set_fit(std::env::var_os("IMPRIMO_PRINT_FIT").is_some());
                    with_app(|a| a.print_go(&ui));
                }
                "back-run" => {
                    with_app(|a| {
                        a.show_back(&ui);
                        a.back_print(&ui);
                    });
                }
                // the saving progress card with sample values
                "export" => {
                    let g = ui.global::<ExportDlg>();
                    g.set_running(true);
                    g.set_file(imprimo_core::i18n::tf("export_busy_file", &[("name", &"brozura_A5_imposed.pdf"), ("i", &1), ("n", &2)]).into());
                    g.set_step(imprimo_core::i18n::tf("export_busy_sheet", &[("i", &7), ("n", &12)]).into());
                    g.set_fraction(0.58);
                    g.set_open(true);
                }
                "note-error" => {
                    dialogs::error(&i18n::tf("save_fail", &[("err", &"Permission denied (os error 13): /Volumes/USB/tlac/06_vstupenky_cut_and_stack_imposed.pdf")]));
                }
                "q-close" => {
                    dialogs::three(&i18n::tf("tab_close_unsaved", &[("name", &"06_vstupenky_cut_and_stack.pdf")]), &t("close_save"), &t("close_discard"), &t("cancel"), |_| {});
                }
                "q-overwrite" => {
                    dialogs::ask(&i18n::tf("overwrite", &[("files", &"06_vstupenky_cut_and_stack_imposed_varnish.pdf\n06_vstupenky_cut_and_stack_imposed_white.pdf")]), |_| {});
                }
                "q-update" => {
                    let msg = format!("{}\n\n• {}\n\n{}", app::strip_tags(&i18n::tf("upd_new", &[("v", &"0.9.0"), ("cur", &imprimo_core::VERSION)])), "Rámček okolo čísla", t("upd_how"));
                    dialogs::choose(1, &msg, &[(t("upd_skip"), dialogs::LINK), (t("upd_later"), dialogs::RIGHT), (t("upd_download"), dialogs::PRIMARY)], 1, |_| {});
                }
                "note-info" => {
                    dialogs::info(&t("hot_no_dir"));
                }
                "note-list" => {
                    dialogs::warn(&i18n::tf("proj_skipped", &[("names", &"06_vstupenky_cut_and_stack.pdf\nlak.pdf")]));
                }
                "num-on" => {
                    ui.set_tab(1);
                    let mut f = ui.get_form();
                    f.numbering = true;
                    ui.set_form(f);
                    ui.set_tool(1);
                    with_app(|a| {
                        a.changed(&ui);
                        a.numbering_on(&ui);
                    });
                }
                // pages joined into a 3-panel folder (roll fold, cover on the left), both sides
                "join" | "join-crease" => {
                    if which == "join-crease" {
                        ui.set_tab(1);
                    }
                    let mut f = ui.get_form();
                    f.join = true;
                    f.join_n = 1;
                    f.duplex = true;
                    ui.set_form(f);
                    with_app(|a| a.join_toggled(&ui));
                }
                // the link under the booklet's creep
                "inner-sheet" => {
                    with_app(|a| a.show_inner_sheet(&ui));
                }
                // a page list with pages turned upside down (IMPRIMO_DEBUG_RANGE)
                "range" => {
                    let mut f = ui.get_form();
                    let r = std::env::var("IMPRIMO_DEBUG_RANGE").unwrap_or_default();
                    f.range = imprimo_core::tidy_page_list(&r, 0).0.into();
                    ui.set_form(f);
                    with_app(|a| a.changed(&ui));
                }
                // the first number turned by 30° with a frame, selected (pointer tool)
                "num-turn" => {
                    ui.set_tab(1);
                    let mut f = ui.get_form();
                    f.numbering = true;
                    ui.set_form(f);
                    ui.set_tool(1);
                    with_app(|a| a.debug_num_turn(&ui));
                }
                "num-save" => {
                    let mut f = ui.get_form();
                    f.numbering = true;
                    ui.set_form(f);
                    with_app(|a| a.changed(&ui));
                    let w = ui.as_weak();
                    slint::Timer::single_shot(std::time::Duration::from_millis(600), move || {
                        if let Some(ui) = w.upgrade() {
                            with_app(|a| a.save(&ui));
                        }
                    });
                }
                "num-drag" => {
                    ui.set_tab(1);
                    with_app(|a| a.debug_num_drag(&ui));
                }
                // the "Saved" card with sample values
                "export-done" => {
                    let g = ui.global::<ExportDlg>();
                    g.set_files(imprimo_core::i18n::tf("saved_files", &[("n", &2), ("files", &"06_vstupenky_cut_and_stack_imposed.pdf\n06_vstupenky_cut_and_stack_imposed_varnish.pdf")]).into());
                    g.set_note(imprimo_core::i18n::tf("curves_kept", &[("fonts", &"Helvetica")]).into());
                    g.set_done(true);
                    g.set_open(true);
                }
                // the Output step; "output-curves" with text to outlines switched on
                "output" | "output-curves" | "output-cmyk" | "output-cmyk-before" => {
                    ui.set_tab(2);
                    if which == "output-curves" {
                        let mut f = ui.get_form();
                        f.out_curves = true;
                        ui.set_form(f);
                        with_app(|a| a.changed(&ui));
                    }
                    if which.starts_with("output-cmyk") {
                        let mut f = ui.get_form();
                        f.out_cmyk = true;
                        ui.set_form(f);
                        ui.set_cmyk_after(which == "output-cmyk");
                        with_app(|a| a.changed(&ui));
                    }
                }
                // the search of the start screen: jumps to a section of the panel
                "fix" => ui.invoke_show_section(0, 8, -1),
                "save" => {
                    with_app(|a| a.save(&ui));
                }
                w if w.starts_with("tip") => ui.set_tip_step(w[3..].parse().unwrap_or(1)),
                // IMPRIMO_DEBUG_ALIGN="0:1,0:4": number 0 to the middle across, then up/down
                "align" => {
                    let spec = std::env::var("IMPRIMO_DEBUG_ALIGN").unwrap_or_default();
                    with_app(|a| {
                        for p in spec.split(',') {
                            if let Some((i, h)) = p.split_once(':') {
                                a.num_field_align(&ui, i.parse().unwrap_or(0), h.parse().unwrap_or(0));
                            }
                        }
                    });
                }
                // IMPRIMO_DEBUG_PROJECT=/path/x.imprimo: save the current job as a project
                "saveproject" => {
                    if let Ok(p) = std::env::var("IMPRIMO_DEBUG_PROJECT") {
                        with_app(|a| a.write_project(&ui, std::path::Path::new(&p)));
                    }
                }
                // IMPRIMO_DEBUG_EDITS="1,rot,dup": select page 1 (0-based logical), then the ops
                "edits" => {
                    let spec = std::env::var("IMPRIMO_DEBUG_EDITS").unwrap_or_default();
                    with_app(|a| {
                        for part in spec.split(',') {
                            match part.parse::<usize>() {
                                Ok(i) => a.page_select(&ui, i, false, false),
                                Err(_) if part == "append" => a.append_pdfs(&ui, vec![a.path.clone().unwrap_or_default()]),
                                Err(_) => a.page_edit(&ui, part),
                            }
                        }
                        if let Ok(p) = std::env::var("IMPRIMO_DEBUG_PROJECT") {
                            a.write_project(&ui, std::path::Path::new(&p));
                        }
                    });
                }
                // IMPRIMO_DEBUG_IMAGES=a.jpg|b.png: the panel for pictures; "images-go" puts them on
                // the sheet, "images-tabs" also opens a PDF, comes back and opens the panel again
                w if w.starts_with("images") => {
                    let files: Vec<String> = std::env::var("IMPRIMO_DEBUG_IMAGES").unwrap_or_default().split('|').map(String::from).collect();
                    let pdf = std::env::var("IMPRIMO_DEBUG_PDF").unwrap_or_default();
                    with_app(|a| a.drop_files(&ui, files));
                    let wait = |ms: u64, f: fn(&mut App, &AppWindow, &str), pdf: String| {
                        slint::Timer::single_shot(std::time::Duration::from_millis(ms), move || {
                            if let Some(ui) = main_ui() {
                                with_app(|a| f(a, &ui, &pdf));
                            }
                        });
                    };
                    if w != "images" {
                        wait(1500, |a, ui, _| a.images_done(ui), String::new());
                    }
                    if let Ok(p) = std::env::var("IMPRIMO_DEBUG_PROJECT") {
                        wait(4000, |a, ui, p| { a.write_project(ui, std::path::Path::new(p)); }, p);
                    }
                    if w == "images-tabs" {
                        wait(4000, |a, ui, p| { a.open_in_tab(ui, |a| a.open_file(ui, p)); }, pdf);
                        wait(6000, |a, ui, _| a.tab_select(ui, 0), String::new());
                        wait(8000, |a, ui, _| a.images_change(ui), String::new());
                    }
                }
                // IMPRIMO_DEBUG_GANG=a.pdf|b.pdf: more jobs on the sheet ("mode": "gang"), then the
                // Color tool (IMPRIMO_DEBUG_INK) or, without it, the separations
                "gang-ink" => {
                    let files: Vec<String> = std::env::var("IMPRIMO_DEBUG_GANG").unwrap_or_default().split('|').map(String::from).collect();
                    with_app(|a| a.add_jobs(&ui, files));
                    let w = ui.as_weak();
                    slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
                        let Some(ui) = w.upgrade() else { return };
                        let v: Vec<f64> = std::env::var("IMPRIMO_DEBUG_INK").unwrap_or_default().split(',').filter_map(|x| x.parse().ok()).collect();
                        if let [x, y] = v[..] {
                            ui.set_tool(4);
                            with_app(|a| a.ink_at(&ui, x * ui.get_view_w() as f64, y * ui.get_view_h() as f64));
                            // IMPRIMO_DEBUG_PLATE=0: the separations with this plate alone
                            if let Some(i) = std::env::var("IMPRIMO_DEBUG_PLATE").ok().and_then(|p| p.parse().ok()) {
                                ui.invoke_set_seps(true);
                                let w = ui.as_weak();
                                slint::Timer::single_shot(std::time::Duration::from_millis(2500), move || {
                                    if let Some(ui) = w.upgrade() {
                                        with_app(|a| a.sep_single(&ui, i));
                                    }
                                });
                            }
                        } else {
                            ui.invoke_set_seps(true);
                        }
                    });
                }
                // IMPRIMO_DEBUG_INK=0.3,0.4: the Color tool at this part of the view
                "ink" => {
                    let v: Vec<f64> = std::env::var("IMPRIMO_DEBUG_INK").unwrap_or_default().split(',').filter_map(|x| x.parse().ok()).collect();
                    ui.set_tool(4);
                    if let [x, y] = v[..] {
                        with_app(|a| a.ink_at(&ui, x * ui.get_view_w() as f64, y * ui.get_view_h() as f64));
                    }
                }
                // IMPRIMO_DEBUG_CREASE=x1,y1,x2,y2,r;… (parts of the view): press at 1, move to 2,
                // r = 1 release
                "crease" | "crease-back" => {
                    let env = std::env::var("IMPRIMO_DEBUG_CREASE").unwrap_or_default();
                    let drags: Vec<Vec<f64>> = env.split(';').map(|d| d.split(',').filter_map(|x| x.parse().ok()).collect()).collect();
                    ui.set_tool(5);
                    let (w, h) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
                    with_app(|a| {
                        if which == "crease-back" {
                            let mut f = ui.get_form();
                            f.duplex = true;
                            ui.set_form(f);
                            a.refresh(&ui);
                            a.side_face(&ui, true);
                        }
                        a.render_current(&ui);
                        for v in drags.iter().filter(|v| v.len() >= 4) {
                            a.crease_pointer(&ui, 0, v[0] * w, v[1] * h);
                            a.crease_pointer(&ui, 1, v[2] * w, v[3] * h);
                            if v.get(4) == Some(&1.0) {
                                a.crease_pointer(&ui, 2, v[2] * w, v[3] * h);
                            }
                        }
                    });
                }
                // IMPRIMO_DEBUG_SKIP=x1,y1;… (parts of the view): clicks of the Skip tool
                "skip" | "skip-cut" | "skip-back" => {
                    let env = std::env::var("IMPRIMO_DEBUG_SKIP").unwrap_or_default();
                    ui.set_tool(6);
                    let (w, h) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
                    with_app(|a| {
                        for d in env.split(';') {
                            let v: Vec<f64> = d.split(',').filter_map(|x| x.parse().ok()).collect();
                            if let [x, y] = v[..] {
                                a.skip_pointer(&ui, 0, x * w, y * h);
                                a.skip_pointer(&ui, 2, 0.0, 0.0);
                            }
                        }
                        a.show_skipped(&ui);
                        if which == "skip-back" {
                            let mut f = ui.get_form();
                            f.duplex = true;
                            ui.set_form(f);
                            a.refresh(&ui);
                            a.side_face(&ui, true);
                        }
                        if which == "skip-cut" {
                            a.refresh(&ui);
                            a.show_cut_plan(&ui);
                        }
                    });
                }
                "best" => {
                    with_app(|a| a.best_sheet(&ui));
                }
                "batch" => {
                    ui.global::<BatchDlg>().set_open(true);
                    // IMPRIMO_DEBUG_BATCH=out_dir|file1|file2…: fill and start
                    if let Ok(spec) = std::env::var("IMPRIMO_DEBUG_BATCH") {
                        let mut parts = spec.split('|').map(String::from);
                        let out = parts.next().unwrap_or_default();
                        ui.global::<BatchDlg>().set_out_dir(out.as_str().into());
                        let files: Vec<String> = parts.collect();
                        with_app(|a| {
                            a.batch_add(&ui, files);
                            a.batch_start(&ui);
                        });
                    }
                }
                "sigfold" => {
                    let sigs: Vec<SigInfo> = [16, 16, 16, 8].iter().scan(1, |st, n| {
                        let s = SigInfo { start: *st, pages: *n };
                        *st += n;
                        Some(s)
                    }).collect();
                    let g = ui.global::<SigFoldDlg>();
                    g.set_sigs(slint::ModelRc::new(slint::VecModel::from(sigs)));
                    g.set_rtl(ui.get_form().spine == 1);
                    g.set_open(true);
                }
                "fold" => {
                    ui.global::<FoldDlg>().set_sheets(3);
                    ui.global::<FoldDlg>().set_rtl(ui.get_form().spine == 1);
                    ui.global::<FoldDlg>().set_open(true);
                }
                w if w.starts_with("wizard") => {
                    let g = ui.global::<WizardDlg>();
                    g.set_step(w.trim_start_matches("wizard").parse::<i32>().unwrap_or(1) - 1);
                    g.set_open(true);
                }
                "report" => windows::report(&ui),
                "tabs" => {
                    // switch the tabs every second (to watch the sliding pill)
                    let w = ui.as_weak();
                    let t = slint::Timer::default();
                    t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(1000), move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_tab((ui.get_tab() + 1) % 3);
                        }
                    });
                    std::mem::forget(t);
                }
                _ => {}
            }
        });
    }

    // IMPRIMO_BENCH=1: zoom in, pan and step through sheets like a user (with IMPRIMO_TIMING)
    if std::env::var_os("IMPRIMO_BENCH").is_some() {
        let w = ui.as_weak();
        let step = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(250), move || {
            let Some(ui) = w.upgrade() else { return };
            let i = step.get();
            step.set(i + 1);
            let (vw, vh) = (ui.get_view_w() as f64, ui.get_view_h() as f64);
            with_app(|a| match i {
                8..=17 => {
                    eprintln!("[bench] zoom in {}", i - 7);
                    a.zoom_by(&ui, 1.25, Some((vw * 0.4, vh * 0.4)));
                }
                18..=27 => {
                    eprintln!("[bench] pan {}", i - 17);
                    a.scroll(&ui, 40.0, 25.0, false, vw / 2.0, vh / 2.0);
                }
                28..=32 => {
                    eprintln!("[bench] next sheet");
                    a.step(&ui, 1);
                }
                33 => {
                    eprintln!("[bench] fit");
                    a.zoom_fit(&ui);
                }
                40 => {
                    eprintln!("[bench] done");
                    let _ = slint::quit_event_loop();
                }
                _ => {}
            });
        });
        std::mem::forget(timer);
    }

    // a newer version? (at most once a day, silent otherwise)
    {
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_secs(4), move || {
            if let Some(ui) = w.upgrade() {
                windows::check_updates(&ui, true);
            }
        });
    }

    ui.window().on_close_requested({
        let w = ui.as_weak();
        move || {
            // the questions are on a card in the window: Imprimo quits once they are answered
            if let Some(ui) = w.upgrade() {
                with_app(|a| a.may_quit(&ui, quit));
            }
            slint::CloseRequestResponse::KeepWindowShown
        }
    });

    // Windows: message boxes and file dialogs belong to the main window (in front of it)
    slint::Timer::single_shot(std::time::Duration::from_millis(300), dialogs::remember_owner);

    ui.run()
}

/// Set once Imprimo is closing (macOS: the Dock's Quit no longer asks).
static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Imprimo closes (the unsaved jobs were saved or discarded).
fn quit(a: &mut App, ui: &AppWindow) {
    QUITTING.store(true, std::sync::atomic::Ordering::Relaxed);
    let sz = ui.window().size().to_logical(ui.window().scale_factor());
    a.store.set("window_w", sz.width as f64);
    a.store.set("window_h", sz.height as f64);
    a.store_settings(ui);
    a.cleanup();
    a.images_forget();
    let _ = slint::quit_event_loop();
}

/// A panel asking for one line of text.
fn ask_text(title: &str, prompt: &str, value: &str, done: impl Fn(String) + 'static) {
    let Some(ui) = main_ui() else { return };
    let d = ui.global::<InputDlg>();
    d.set_dlg_title(title.into());
    d.set_prompt(prompt.into());
    d.set_value(value.into());
    let uw = ui.as_weak();
    d.on_accept(move |v| {
        if let Some(ui) = uw.upgrade() {
            ui.global::<InputDlg>().set_open(false);
        }
        done(v.to_string());
    });
    let uw = ui.as_weak();
    d.on_cancel(move || {
        if let Some(ui) = uw.upgrade() {
            ui.global::<InputDlg>().set_open(false);
        }
    });
    d.set_open(true);
}

/// Rename, delete and reorder the user's job presets.
fn manage_presets(ui: &AppWindow, a: &mut app::App) {
    let d = ui.global::<PresetsDlg>();
    let refill = |d: &PresetsDlg, a: &app::App, sel: i32| {
        let names = preset_items(a);
        let n = names.len() as i32;
        d.set_items(slint::ModelRc::new(slint::VecModel::from(names)));
        d.set_current(if n == 0 { -1 } else { sel.clamp(0, n - 1) });
    };
    refill(&d, a, 0);
    let uw = ui.as_weak();
    d.on_rename(move |r| {
        let Some(ui) = uw.upgrade() else { return };
        let old = with_app(|a| a.job_presets.get(r as usize).map(|p| p.name.clone())).flatten();
        let Some(old) = old else { return };
        let uw2 = ui.as_weak();
        ask_text(&t("job_rename"), &t("job_save_prompt"), &old.clone(), move |name| {
            let name = name.trim().to_string();
            let Some(ui) = uw2.upgrade() else { return };
            with_app(|a| {
                if !name.is_empty() && name != old {
                    let taken: Vec<String> = a.job_presets.iter().map(|p| p.name.clone()).collect();
                    a.job_presets[r as usize].name = imprimo_core::presets::unique_name(&name, &taken);
                    a.store_jobs(&ui);
                }
                ui.global::<PresetsDlg>().set_items(slint::ModelRc::new(slint::VecModel::from(preset_items(a))));
            });
        });
    });
    let uw = ui.as_weak();
    d.on_delete(move |r| {
        let Some(ui) = uw.upgrade() else { return };
        with_app(|a| {
            let Some(name) = a.job_presets.get(r as usize).map(|p| p.name.clone()) else { return };
            let uw = ui.as_weak();
            dialogs::ask(&i18n::tf("job_delete_q", &[("name", &name)]), move |yes| {
                let (true, Some(ui)) = (yes, uw.upgrade()) else { return };
                with_app(|a| {
                    if let Some(i) = a.job_presets.iter().position(|p| p.name == name) {
                        a.job_presets.remove(i);
                        a.store_jobs(&ui);
                        refill(&ui.global::<PresetsDlg>(), a, i as i32);
                    }
                });
            });
        });
    });
    let uw = ui.as_weak();
    d.on_move(move |r, delta| {
        let Some(ui) = uw.upgrade() else { return };
        with_app(|a| {
            let (r, n) = (r as usize, a.job_presets.len());
            let to = r as i32 + delta;
            if r < n && to >= 0 && (to as usize) < n {
                a.job_presets.swap(r, to as usize);
                a.store_jobs(&ui);
                refill(&ui.global::<PresetsDlg>(), a, to);
            }
        });
    });
    d.set_open(true);
}

fn preset_items(a: &app::App) -> Vec<slint::SharedString> {
    a.job_presets.iter().map(|p| slint::SharedString::from(p.name.as_str())).collect()
}
