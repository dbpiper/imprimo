//! Native message boxes and file dialogs (rfd).

use imprimo_core::i18n::t;
use imprimo_core::APP_NAME;
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

fn dlg(level: MessageLevel, text: &str) -> Dlg {
    Dlg(MessageDialog::new().set_level(level).set_title(APP_NAME).set_description(text))
}

/// A message box that belongs to Imprimo's window on Windows: always in front of it and
/// modal (without an owner it could open behind the window – Imprimo then seemed stuck).
struct Dlg(MessageDialog);

impl Dlg {
    fn set_buttons(self, b: MessageButtons) -> Dlg {
        Dlg(self.0.set_buttons(b))
    }

    fn show(self) -> MessageDialogResult {
        #[cfg(windows)]
        if let Some(owner) = Owner::main() {
            return self.0.set_parent(&owner).show();
        }
        self.0.show()
    }
}

/// The main window's handle, copied out of winit (the dialog runs its own message loop, so
/// winit's window must not stay borrowed meanwhile).
#[cfg(windows)]
struct Owner(slint::winit_030::winit::raw_window_handle::RawWindowHandle);

#[cfg(windows)]
impl Owner {
    /// The handle is remembered: a dialog opened when the work of another thread finishes
    /// (saving) did not always get it from winit, and then opened behind the window.
    fn main() -> Option<Owner> {
        use slint::winit_030::winit::raw_window_handle::HasWindowHandle;
        use slint::winit_030::WinitWindowAccessor;
        use slint::ComponentHandle;
        let fresh = crate::main_ui().and_then(|ui| ui.window().with_winit_window(|w| w.window_handle().ok().map(|h| h.as_raw())).flatten());
        if let Some(h) = fresh {
            OWNER.with(|o| o.set(Some(h)));
            return Some(Owner(h));
        }
        let kept = OWNER.with(|o| o.get());
        if kept.is_none() {
            crate::crash::diag("dialog without an owner window");
        }
        kept.map(Owner)
    }
}

#[cfg(windows)]
thread_local! {
    static OWNER: std::cell::Cell<Option<slint::winit_030::winit::raw_window_handle::RawWindowHandle>> = const { std::cell::Cell::new(None) };
}

/// Windows: the main window for the system's print window.
#[cfg(windows)]
pub fn owner_hwnd() -> isize {
    use slint::winit_030::winit::raw_window_handle::RawWindowHandle;
    match Owner::main() {
        Some(Owner(RawWindowHandle::Win32(h))) => h.hwnd.get(),
        _ => 0,
    }
}

/// A yes / no question while a system window is being handled (the card would come late).
#[cfg(windows)]
pub fn native_yes(text: &str) -> bool {
    dlg(MessageLevel::Warning, text).set_buttons(MessageButtons::YesNo).show() == MessageDialogResult::Yes
}

/// Windows: remembers the main window's handle once it exists (see `Owner::main`).
pub fn remember_owner() {
    #[cfg(windows)]
    let _ = Owner::main();
}

#[cfg(windows)]
impl slint::winit_030::winit::raw_window_handle::HasWindowHandle for Owner {
    fn window_handle(&self) -> Result<slint::winit_030::winit::raw_window_handle::WindowHandle<'_>, slint::winit_030::winit::raw_window_handle::HandleError> {
        // SAFETY: the main window lives as long as the app, longer than any dialog
        Ok(unsafe { slint::winit_030::winit::raw_window_handle::WindowHandle::borrow_raw(self.0) })
    }
}

#[cfg(windows)]
impl slint::winit_030::winit::raw_window_handle::HasDisplayHandle for Owner {
    fn display_handle(&self) -> Result<slint::winit_030::winit::raw_window_handle::DisplayHandle<'_>, slint::winit_030::winit::raw_window_handle::HandleError> {
        Ok(slint::winit_030::winit::raw_window_handle::DisplayHandle::windows())
    }
}

/// A notice on a card in Imprimo's window (it cannot open behind the window, and it looks
/// the same on every system). One card at a time: the others wait in a queue.
pub fn info(text: &str) {
    note(0, text);
}

pub fn warn(text: &str) {
    note(2, text);
}

pub fn error(text: &str) {
    note(3, text);
}

/// The system's own message box: for a crash, when Imprimo's window may no longer work.
pub fn native_error(text: &str) {
    dlg(MessageLevel::Error, text).set_buttons(MessageButtons::Ok).show();
}

/// Kinds of buttons on the card: on the right (the primary one is blue, Enter), and on the
/// left – Cancel, away from the others, or a quiet link.
pub const RIGHT: i32 = 0;
pub const PRIMARY: i32 = 1;
pub const LEFT: i32 = 2;
pub const LINK: i32 = 3;

type Done = Box<dyn FnOnce(i32)>;

struct Note {
    level: i32,
    text: String,
    buttons: Vec<(String, i32)>,
    esc: i32,
    done: Option<Done>,
}

thread_local! {
    static NOTES: std::cell::RefCell<std::collections::VecDeque<Note>> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    static DONE: std::cell::RefCell<Option<Done>> = const { std::cell::RefCell::new(None) };
}

/// Level: 0 information, 1 done, 2 warning, 3 error. Shown after the current callback ends
/// (the app is not borrowed then), also when it comes from another thread.
fn note(level: i32, text: &str) {
    let text = text.to_string();
    let shown = slint::invoke_from_event_loop(move || {
        NOTES.with(|q| q.borrow_mut().push_back(Note { level, text, buttons: vec![(t("ok"), PRIMARY)], esc: 0, done: None }));
        show_next();
    });
    if shown.is_err() {
        crate::crash::diag("notice without an event loop");
    }
}

/// A question on the card: `done` gets the index of the button (Escape = `esc`). It runs
/// when the button is clicked, after the current callback – never while the app is borrowed.
pub fn choose(level: i32, text: &str, buttons: &[(String, i32)], esc: i32, done: impl FnOnce(i32) + 'static) {
    NOTES.with(|q| q.borrow_mut().push_back(Note { level, text: text.to_string(), buttons: buttons.to_vec(), esc, done: Some(Box::new(done)) }));
    // shown from the event loop: the caller may still hold the app
    slint::Timer::single_shot(std::time::Duration::ZERO, show_next);
}

/// Yes / No.
pub fn ask(text: &str, done: impl FnOnce(bool) + 'static) {
    choose(0, text, &[(t("no"), RIGHT), (t("yes"), PRIMARY)], 0, move |i| done(i == 1));
}

/// A warning with two named buttons; true = `yes`.
pub fn confirm(text: &str, yes: &str, no: &str, done: impl FnOnce(bool) + 'static) {
    choose(2, text, &[(no.to_string(), RIGHT), (yes.to_string(), PRIMARY)], 0, move |i| done(i == 1));
}

/// `a` (primary), `b` and `cancel` (on the left): 1, 2 or 0.
pub fn three(text: &str, a: &str, b: &str, cancel: &str, done: impl FnOnce(i32) + 'static) {
    choose(0, text, &[(cancel.to_string(), LEFT), (b.to_string(), RIGHT), (a.to_string(), PRIMARY)], 0, move |i| done([0, 2, 1][i.clamp(0, 2) as usize]));
}

/// Shows the first waiting card unless one is open already.
fn show_next() {
    let Some(ui) = crate::main_ui() else {
        // no window (yet / any more): the system message box
        while let Some(n) = NOTES.with(|q| q.borrow_mut().pop_front()) {
            let i = native(&n);
            if let Some(f) = n.done {
                f(i);
            }
        }
        return;
    };
    let g = slint::ComponentHandle::global::<crate::NoteDlg>(&ui);
    if g.get_open() {
        return;
    }
    let Some(n) = NOTES.with(|q| q.borrow_mut().pop_front()) else { return };
    let (title, detail, rest) = split_note(&n.text, n.done.is_some());
    g.set_level(n.level);
    g.set_title(title.into());
    g.set_detail(detail.into());
    g.set_text(rest.into());
    g.set_full(n.text.as_str().into());
    g.set_copied(false);
    let rows = |left: bool| -> slint::ModelRc<crate::NoteButton> {
        let v: Vec<crate::NoteButton> = n.buttons.iter().enumerate()
            .filter(|(_, b)| (b.1 >= LEFT) == left)
            .map(|(i, (text, kind))| crate::NoteButton { text: text.as_str().into(), kind: *kind, index: i as i32 })
            .collect();
        slint::ModelRc::new(slint::VecModel::from(v))
    };
    g.set_enter(n.buttons.iter().position(|b| b.1 == PRIMARY).map(|i| i as i32).unwrap_or(n.esc));
    g.set_esc(n.esc);
    g.set_left(rows(true));
    g.set_right(rows(false));
    #[cfg(target_os = "macos")]
    crate::macos_open::attention(&ui, n.done.is_some());
    #[cfg(not(target_os = "macos"))]
    if n.done.is_some() {
        attention(&ui);
    }
    DONE.with(|d| *d.borrow_mut() = n.done);
    g.set_open(true);
}

/// Windows, Linux: a question while Imprimo is minimized or in the background – the window
/// comes back and asks for focus (Windows flashes the taskbar button if it may not come to
/// the front, Linux marks the window as urgent).
#[cfg(not(target_os = "macos"))]
fn attention(ui: &crate::AppWindow) {
    use slint::winit_030::winit::window::UserAttentionType;
    use slint::winit_030::WinitWindowAccessor;
    slint::ComponentHandle::window(ui).with_winit_window(|w| {
        if w.is_minimized() == Some(true) {
            w.set_minimized(false);
        }
        if !w.has_focus() {
            w.request_user_attention(Some(UserAttentionType::Critical));
            w.focus_window();
        }
    });
}

/// A button of the card (or Enter / Escape): close it, answer the question, the next card.
pub fn note_chosen(i: i32) {
    if let Some(ui) = crate::main_ui() {
        slint::ComponentHandle::global::<crate::NoteDlg>(&ui).set_open(false);
    }
    if let Some(f) = DONE.with(|d| d.borrow_mut().take()) {
        f(i);
    }
    show_next();
}

/// The system's message box for a card (before the window exists): the button's index.
fn native(n: &Note) -> i32 {
    let l = match n.level {
        3 => MessageLevel::Error,
        2 => MessageLevel::Warning,
        _ => MessageLevel::Info,
    };
    let d = dlg(l, &n.text);
    let name = |i: usize| n.buttons[i].0.clone();
    let pick = |r: MessageDialogResult, order: &[usize]| -> i32 {
        match r {
            MessageDialogResult::Custom(s) => order.iter().find(|&&i| name(i) == s).map(|&i| i as i32).unwrap_or(n.esc),
            MessageDialogResult::Ok | MessageDialogResult::Yes => order[0] as i32,
            MessageDialogResult::No => order.get(1).map(|&i| i as i32).unwrap_or(n.esc),
            _ => n.esc,
        }
    };
    // primary first, the rest as given
    let mut order: Vec<usize> = (0..n.buttons.len()).filter(|&i| n.buttons[i].1 == PRIMARY).collect();
    order.extend((0..n.buttons.len()).filter(|&i| n.buttons[i].1 != PRIMARY));
    match order.len() {
        0 | 1 => {
            d.set_buttons(MessageButtons::Ok).show();
            0
        }
        2 => {
            let r = d.set_buttons(MessageButtons::OkCancelCustom(name(order[0]), name(order[1]))).show();
            pick(r, &order)
        }
        _ => {
            let r = d.set_buttons(MessageButtons::YesNoCancelCustom(name(order[0]), name(order[1]), name(order[2]))).show();
            pick(r, &order)
        }
    }
}

/// Title, detail (file names, the error) and the remaining text of a message. A first line
/// ending with ":" or "?" is the title; after a ":" title the next paragraph is the detail.
/// In a question a first line followed by an empty line is the title too.
fn split_note(text: &str, question: bool) -> (String, String, String) {
    let text = text.trim();
    let Some((first, rest)) = text.split_once('\n') else {
        return (String::new(), String::new(), text.to_string());
    };
    let first = first.trim();
    let paragraph = rest.starts_with('\n');
    let rest = rest.trim_start_matches('\n');
    if first.ends_with(':') {
        let (detail, after) = rest.split_once("\n\n").unwrap_or((rest, ""));
        (first.to_string(), detail.trim().to_string(), after.trim().to_string())
    } else if first.ends_with('?') || (question && paragraph) {
        (first.to_string(), String::new(), rest.trim().to_string())
    } else {
        (String::new(), String::new(), text.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::split_note;

    #[test]
    fn notes_split_into_title_detail_and_text() {
        let s = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        assert_eq!(split_note("Najprv vyber priečinok.", false), s("", "", "Najprv vyber priečinok."));
        assert_eq!(split_note("Uloženie zlyhalo:\nPermission denied", false), s("Uloženie zlyhalo:", "Permission denied", ""));
        assert_eq!(split_note("Súbory už existujú:\n\na.pdf\nb.pdf\n\nPrepísať?", true), s("Súbory už existujú:", "a.pdf\nb.pdf", "Prepísať?"));
        assert_eq!(split_note("Zavrieť x.pdf?\n\nNastavenia sa stratia.", true), s("Zavrieť x.pdf?", "", "Nastavenia sa stratia."));
        assert_eq!(split_note("Jedna veta.\n\nDruhá veta.", false), s("", "", "Jedna veta.\n\nDruhá veta."));
        assert_eq!(split_note("Nová verzia 1.0 (máš 0.9).\n\n• novinka", true), s("Nová verzia 1.0 (máš 0.9).", "", "• novinka"));
    }
}

pub fn open_pdf(title: &str, dir: &str) -> Option<String> {
    crate::dialogs::file(|d| d
        .set_title(title)
        .set_directory(dir)
        .add_filter(t("pdf_open_filter").split('(').next().unwrap_or("PDF").trim(), &["pdf", "PDF"])
        .pick_file())
        .map(|p| p.to_string_lossy().into_owned())
}

const PICTURES: [&str; 6] = ["jpg", "JPG", "jpeg", "JPEG", "png", "PNG"];

/// What a job can be made of: a PDF or a picture.
pub fn open_source(title: &str, dir: &str) -> Option<String> {
    let all: Vec<&str> = ["pdf", "PDF"].into_iter().chain(PICTURES).collect();
    crate::dialogs::file(|d| d.set_title(title).set_directory(dir).add_filter("PDF, JPG, PNG", &all).pick_file()).map(|p| p.to_string_lossy().into_owned())
}

pub fn open_pictures(title: &str, dir: &str) -> Vec<String> {
    crate::dialogs::file(|d| d.set_title(title).set_directory(dir).add_filter("JPG, PNG", &PICTURES).pick_files())
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

pub fn open_pdfs(title: &str, dir: &str) -> Vec<String> {
    crate::dialogs::file(|d| d
        .set_title(title)
        .set_directory(dir)
        .add_filter("PDF", &["pdf", "PDF"])
        .pick_files())
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

thread_local! {
    static FILE_DIALOG_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Every open/save/folder dialog goes through here: one at a time (a second click while
/// one is open does nothing), and a failure inside the system dialog (macOS once returned
/// no panel) becomes a message instead of a crash.
pub fn file<R>(f: impl FnOnce(rfd::FileDialog) -> Option<R>) -> Option<R> {
    if FILE_DIALOG_OPEN.with(|o| o.replace(true)) {
        return None;
    }
    // Windows: the dialog belongs to Imprimo's window (in front of it, never behind)
    #[allow(unused_mut)]
    let mut base = rfd::FileDialog::new();
    #[cfg(windows)]
    if let Some(owner) = Owner::main() {
        base = base.set_parent(&owner);
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(base)));
    FILE_DIALOG_OPEN.with(|o| o.set(false));
    match r {
        Ok(v) => v,
        Err(_) => {
            let _ = slint::invoke_from_event_loop(|| {
                let _ = std::panic::catch_unwind(|| warn(&t("file_dialog_failed")));
            });
            None
        }
    }
}
