//! Hot folder: PDFs put into a watched folder are imposed with a chosen preset on a
//! background thread. Results go to `Imposed/`, the originals to `Originals/`, files that
//! fail to `Errors/` (with a .txt saying why). Runs while Imprimo is open.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use imprimo_core::export::impose_unattended;
use imprimo_core::settings::Settings;

pub const DONE: &str = "Imposed";
pub const ORIGINALS: &str = "Originals";
pub const ERRORS: &str = "Errors";

pub enum Event {
    Done(String, String), // file, result file
    Failed(String, String),
    Gone, // the folder was deleted or moved: watching stops
}

pub struct HotFolder {
    stop: Arc<AtomicBool>,
    settings: Arc<Mutex<(Settings, String)>>, // settings and the preset's name
    pub dir: PathBuf,
}

impl HotFolder {
    /// Starts watching `dir`; `report` runs on the worker thread for every processed file.
    pub fn start(dir: PathBuf, settings: (Settings, String), report: impl Fn(Event) + Send + 'static) -> Result<HotFolder, String> {
        if !dir.is_dir() {
            return Err(dir.to_string_lossy().into_owned());
        }
        for sub in [DONE, ORIGINALS, ERRORS] {
            std::fs::create_dir_all(dir.join(sub)).map_err(|e| e.to_string())?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let settings = Arc::new(Mutex::new(settings));
        let (st, se, d) = (stop.clone(), settings.clone(), dir.clone());
        std::thread::Builder::new()
            .name("hotfolder".into())
            .spawn(move || watch(d, st, se, report))
            .map_err(|e| e.to_string())?;
        Ok(HotFolder { stop, settings, dir })
    }

    pub fn set_settings(&self, s: (Settings, String)) {
        if let Ok(mut g) = self.settings.lock() {
            *g = s;
        }
    }
}

impl Drop for HotFolder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// A free name in `dir`: name.pdf, name (2).pdf, …
pub fn free_name(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut p = dir.join(format!("{stem}{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    p
}

fn watch(dir: PathBuf, stop: Arc<AtomicBool>, settings: Arc<Mutex<(Settings, String)>>, report: impl Fn(Event)) {
    // a file is taken once its size stayed the same for one round (copying has finished)
    let mut sizes: HashMap<PathBuf, u64> = HashMap::new();
    while !stop.load(Ordering::Relaxed) {
        if !dir.is_dir() {
            report(Event::Gone);
            return;
        }
        let mut seen = vec![];
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                // Imprimo's own results (saved here by hand) are not imposed again
                let low = name.to_lowercase();
                if name.starts_with('.') || !p.is_file() || !low.ends_with(".pdf") || low.contains("_imposed") {
                    continue;
                }
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                seen.push(p.clone());
                if size == 0 || sizes.get(&p) != Some(&size) {
                    sizes.insert(p, size);
                    continue;
                }
                sizes.remove(&p);
                let (s, preset) = settings.lock().map(|g| g.clone()).unwrap_or_default();
                let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let out = free_name(&dir.join(DONE), &format!("{stem}_imposed"), ".pdf");
                let res = std::panic::catch_unwind(|| impose_unattended(&p.to_string_lossy(), &out.to_string_lossy(), &s));
                match res {
                    Ok(Ok(_)) => {
                        let _ = std::fs::rename(&p, free_name(&dir.join(ORIGINALS), &stem, ".pdf"));
                        report(Event::Done(name, out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                    }
                    other => {
                        let why = match other {
                            Ok(Err(e)) => e.0,
                            _ => "unexpected error".into(),
                        };
                        let _ = std::fs::remove_file(&out);
                        let target = free_name(&dir.join(ERRORS), &stem, ".pdf");
                        let _ = std::fs::rename(&p, &target);
                        let used = format!(
                            "{preset} · {} × {} mm, margin {} mm",
                            imprimo_core::analyze::fmt_g(s.sheet_w),
                            imprimo_core::analyze::fmt_g(s.sheet_h),
                            imprimo_core::analyze::fmt_g(s.margin)
                        );
                        let _ = std::fs::write(target.with_extension("txt"), format!("{name}\n{why}\n\n{used}\n"));
                        report(Event::Failed(name, why));
                    }
                }
            }
        }
        sizes.retain(|p, _| seen.contains(p));
        for _ in 0..20 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

// ---------------------------------------------------------------- batch

/// One file of a batch: (file name, Ok(result name) | Err(why)).
pub type BatchEvent = (usize, String, Result<String, String>);

/// Imposes `files` one after another on a background thread; `out_dir` None = next to
/// each file. `report` gets every result, `done` the end (cancelled or not).
pub fn batch(
    files: Vec<PathBuf>,
    out_dir: Option<PathBuf>,
    settings: Settings,
    cancel: Arc<AtomicBool>,
    report: impl Fn(BatchEvent) + Send + 'static,
    done: impl FnOnce() + Send + 'static,
) {
    let _ = std::thread::Builder::new().name("batch".into()).spawn(move || {
        for (i, p) in files.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let dir = out_dir.clone().unwrap_or_else(|| p.parent().map(|d| d.to_path_buf()).unwrap_or_default());
            let out = free_name(&dir, &format!("{stem}_imposed"), ".pdf");
            let res = std::panic::catch_unwind(|| impose_unattended(&p.to_string_lossy(), &out.to_string_lossy(), &settings));
            let r = match res {
                Ok(Ok(_)) => Ok(out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
                Ok(Err(e)) => {
                    let _ = std::fs::remove_file(&out);
                    Err(e.0.split_whitespace().collect::<Vec<_>>().join(" "))
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&out);
                    Err("unexpected error".into())
                }
            };
            report((i, name, r));
        }
        done();
    });
}
