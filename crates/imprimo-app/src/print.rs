//! Printing a PDF on the system's printers, in its real size.
//!
//! macOS: PDFKit and the system print window. Windows: the system print window, the pages are
//! drawn by pdfium in strips (preview worker). Linux: CUPS (`lp`), the printer is chosen in
//! Imprimo's own panel. Scaling is always off unless `fit` asks for it.

use std::path::PathBuf;

/// What goes to the printer: every page of a PDF, all of one size.
pub struct Job {
    pub path: PathBuf,
    pub name: String,
    /// sheet size in mm
    pub w: f64,
    pub h: f64,
    /// both sides in one go; true = the printer turns the paper over its short edge
    pub duplex: Option<bool>,
    /// shrink to the paper in the printer
    pub fit: bool,
    /// Linux only: the printer and the number of copies from Imprimo's panel
    pub printer: String,
    pub copies: i32,
}

/// Ok(false) = the person closed the print window.
pub type Outcome = Result<bool, String>;

/// Does the system have its own print window? (Linux: the printer is in Imprimo's panel.)
pub const SYSTEM_WINDOW: bool = cfg!(any(target_os = "macos", windows));

#[cfg(target_os = "macos")]
pub use mac::{printers, run};
#[cfg(windows)]
pub use win::{printers, run};
#[cfg(all(unix, not(target_os = "macos")))]
pub use cups::{printers, run};

#[cfg(target_os = "macos")]
mod mac {
    use super::{Job, Outcome};
    use objc2::encode::{Encode, Encoding};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{class, msg_send};
    use std::ffi::{c_void, CString};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        w: f64,
        h: f64,
    }

    // SAFETY: the same layout as NSSize / CGSize
    unsafe impl Encode for Size {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[Encoding::Double, Encoding::Double]);
    }

    #[link(name = "Quartz", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        static NSPrintSaveJob: *const AnyObject;
        static NSPrintJobSavingURL: *const AnyObject;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn PMSetDuplex(settings: *mut c_void, mode: u32) -> i32;
    }

    pub fn printers() -> (Vec<String>, usize) {
        (vec![], 0)
    }

    unsafe fn string(s: &str) -> *mut AnyObject {
        let c = CString::new(s.replace('\0', "")).unwrap_or_default();
        unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
    }

    unsafe fn file_url(p: &std::path::Path) -> *mut AnyObject {
        unsafe { msg_send![class!(NSURL), fileURLWithPath: string(&p.to_string_lossy())] }
    }

    pub fn run(job: Job, done: impl FnOnce(Outcome) + Send + 'static) {
        // SAFETY: main thread (called from the event loop), plain AppKit / PDFKit calls
        let r = objc2::rc::autoreleasepool(|_| unsafe { print(&job) });
        done(r);
    }

    unsafe fn print(job: &Job) -> Outcome {
        unsafe {
            let cls = AnyClass::get(c"PDFDocument").ok_or("PDFKit")?;
            let doc: *mut AnyObject = msg_send![cls, alloc];
            let doc: *mut AnyObject = msg_send![doc, initWithURL: file_url(&job.path)];
            if doc.is_null() {
                return Err("PDFDocument".into());
            }
            let shared: *mut AnyObject = msg_send![class!(NSPrintInfo), sharedPrintInfo];
            let info: *mut AnyObject = msg_send![&*shared, copy];
            let landscape = job.w > job.h;
            let _: () = msg_send![&*info, setOrientation: landscape as isize];
            if !job.fit {
                let pt = |v: f64| v * 72.0 / 25.4;
                let _: () = msg_send![&*info, setPaperSize: Size { w: pt(job.w), h: pt(job.h) }];
                for m in 0..4 {
                    let _: () = match m {
                        0 => msg_send![&*info, setLeftMargin: 0.0f64],
                        1 => msg_send![&*info, setRightMargin: 0.0f64],
                        2 => msg_send![&*info, setTopMargin: 0.0f64],
                        _ => msg_send![&*info, setBottomMargin: 0.0f64],
                    };
                }
            }
            // 1 = one side, 2 = long edge ("no tumble"), 3 = short edge ("tumble")
            let settings: *mut c_void = msg_send![&*info, PMPrintSettings];
            if !settings.is_null() {
                PMSetDuplex(settings, match job.duplex { None => 1, Some(false) => 2, Some(true) => 3 });
                let _: () = msg_send![&*info, updateFromPMPrintSettings];
            }
            // IMPRIMO_PRINT_TO=file.pdf: no window and no printer, the pages go to a PDF (tests)
            let to_file = std::env::var_os("IMPRIMO_PRINT_TO");
            if let Some(f) = &to_file {
                let _: () = msg_send![&*info, setJobDisposition: NSPrintSaveJob];
                let dict: *mut AnyObject = msg_send![&*info, dictionary];
                let _: () = msg_send![&*dict, setObject: file_url(std::path::Path::new(f)), forKey: NSPrintJobSavingURL];
            }
            // scaling: 0 = none, 2 = only down to the paper
            let scaling: isize = if job.fit { 2 } else { 0 };
            let op: *mut AnyObject = msg_send![&*doc, printOperationForPrintInfo: info, scalingMode: scaling, autoRotate: Bool::YES];
            let ok = if op.is_null() {
                Err("NSPrintOperation".to_string())
            } else {
                let _: () = msg_send![&*op, setJobTitle: string(&job.name)];
                if to_file.is_some() {
                    let _: () = msg_send![&*op, setShowsPrintPanel: Bool::NO];
                    let _: () = msg_send![&*op, setShowsProgressPanel: Bool::NO];
                }
                let ok: Bool = msg_send![&*op, runOperation];
                Ok(ok.as_bool())
            };
            let _: () = msg_send![&*info, release];
            let _: () = msg_send![&*doc, release];
            ok
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod cups {
    use super::{Job, Outcome};
    use std::process::Command;

    fn output(cmd: &str, arg: &str) -> String {
        Command::new(cmd).arg(arg).env("LC_ALL", "C").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    }

    /// The printers CUPS knows and which one is the default.
    pub fn printers() -> (Vec<String>, usize) {
        let list: Vec<String> = output("lpstat", "-e").lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        let d = output("lpstat", "-d");
        let default = d.rsplit(':').next().unwrap_or("").trim();
        let i = list.iter().position(|p| p == default).unwrap_or(0);
        (list, i)
    }

    /// The paper name for CUPS, always written upright.
    fn media(w: f64, h: f64) -> String {
        let (a, b) = (w.min(h), w.max(h));
        let is = |x: f64, y: f64| (a - x).abs() < 1.0 && (b - y).abs() < 1.0;
        if is(320.0, 450.0) {
            "iso_sra3_320x450mm".into()
        } else if is(297.0, 420.0) {
            "A3".into()
        } else if is(210.0, 297.0) {
            "A4".into()
        } else {
            format!("Custom.{a}x{b}mm")
        }
    }

    pub fn run(job: Job, done: impl FnOnce(Outcome) + Send + 'static) {
        let mut c = Command::new("lp");
        c.args(["-d", &job.printer, "-n", &job.copies.max(1).to_string(), "-t", &job.name]);
        c.args(["-o", if job.fit { "print-scaling=fit" } else { "print-scaling=none" }]);
        if !job.fit {
            c.args(["-o", &format!("media={}", media(job.w, job.h))]);
        }
        let sides = match job.duplex {
            None => "one-sided",
            Some(false) => "two-sided-long-edge",
            Some(true) => "two-sided-short-edge",
        };
        c.args(["-o", &format!("sides={sides}"), "--"]).arg(&job.path);
        done(match c.output() {
            Ok(o) if o.status.success() => Ok(true),
            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
            Err(e) => Err(format!("lp: {e}")),
        });
    }
}

#[cfg(windows)]
mod win {
    use super::{Job, Outcome};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{GlobalFree, HWND};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::Storage::Xps::*;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows_sys::Win32::UI::Controls::Dialogs::*;

    pub fn printers() -> (Vec<String>, usize) {
        (vec![], 0)
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// The driver's number for a paper of this size (mm, either way round), if it has one.
    unsafe fn paper_id(names: windows_sys::Win32::Foundation::HGLOBAL, w: f64, h: f64) -> Option<i16> {
        unsafe {
            let dn = GlobalLock(names) as *const DEVNAMES;
            if dn.is_null() {
                return None;
            }
            let base = dn as *const u16;
            let (dev, port) = (base.add((*dn).wDeviceOffset as usize), base.add((*dn).wOutputOffset as usize));
            let n = DeviceCapabilitiesW(dev, port, DC_PAPERS, null_mut(), null());
            let mut found = None;
            if n > 0 {
                let mut ids = vec![0u16; n as usize];
                let mut sizes = vec![windows_sys::Win32::Foundation::POINT { x: 0, y: 0 }; n as usize];
                let a = DeviceCapabilitiesW(dev, port, DC_PAPERS, ids.as_mut_ptr(), null());
                let b = DeviceCapabilitiesW(dev, port, DC_PAPERSIZE, sizes.as_mut_ptr() as *mut u16, null());
                if a == n && b == n {
                    let near = |v: i32, mm: f64| (v as f64 / 10.0 - mm).abs() < 1.5;
                    found = ids.iter().zip(&sizes).find(|(_, p)| (near(p.x, w) && near(p.y, h)) || (near(p.x, h) && near(p.y, w))).map(|(i, _)| *i as i16);
                }
            }
            GlobalUnlock(names);
            found
        }
    }

    pub fn run(job: Job, done: impl FnOnce(Outcome) + Send + 'static) {
        // SAFETY: plain Win32 calls; every handle is freed below or on the drawing thread
        unsafe {
            let mut pd: PRINTDLGW = std::mem::zeroed();
            pd.lStructSize = std::mem::size_of::<PRINTDLGW>() as u32;
            pd.Flags = PD_RETURNDEFAULT;
            if PrintDlgW(&mut pd) == 0 {
                return done(Err(format!("PrintDlg {}", CommDlgExtendedError())));
            }
            // the sheet's paper, orientation and both sides are set before the window opens
            let paper = if job.fit || pd.hDevNames.is_null() { None } else { paper_id(pd.hDevNames, job.w, job.h) };
            let dm = GlobalLock(pd.hDevMode) as *mut DEVMODEW;
            if !dm.is_null() {
                let p = &mut (*dm).Anonymous1.Anonymous1;
                p.dmOrientation = if job.w > job.h { 2 } else { 1 };
                if let Some(id) = paper {
                    p.dmPaperSize = id;
                    (*dm).dmFields |= DM_PAPERSIZE;
                    (*dm).dmFields &= !(DM_PAPERWIDTH | DM_PAPERLENGTH | DM_FORMNAME);
                }
                p.dmScale = 100;
                (*dm).dmDuplex = match job.duplex {
                    None => DMDUP_SIMPLEX,
                    Some(false) => DMDUP_VERTICAL,
                    Some(true) => DMDUP_HORIZONTAL,
                };
                (*dm).dmFields |= DM_ORIENTATION | DM_DUPLEX | DM_SCALE;
                GlobalUnlock(pd.hDevMode);
            }
            pd.hwndOwner = crate::dialogs::owner_hwnd() as HWND;
            pd.Flags = PD_RETURNDC | PD_USEDEVMODECOPIESANDCOLLATE | PD_NOPAGENUMS | PD_NOSELECTION | PD_HIDEPRINTTOFILE;
            pd.nCopies = 1;
            let ok = PrintDlgW(&mut pd);
            let err = CommDlgExtendedError();
            for h in [pd.hDevMode, pd.hDevNames] {
                if !h.is_null() {
                    GlobalFree(h);
                }
            }
            if ok == 0 || pd.hDC.is_null() {
                return done(if err == 0 { Ok(false) } else { Err(format!("PrintDlg {err}")) });
            }
            let dc = pd.hDC as usize;
            let cap = |i: u32| GetDeviceCaps(pd.hDC, i as i32) as f64;
            let page = (cap(PHYSICALWIDTH) * 25.4 / cap(LOGPIXELSX).max(1.0), cap(PHYSICALHEIGHT) * 25.4 / cap(LOGPIXELSY).max(1.0));
            let (long, short) = (page.0.max(page.1), page.0.min(page.1));
            if !job.fit && (long + 2.0 < job.w.max(job.h) || short + 2.0 < job.w.min(job.h)) {
                let text = imprimo_core::i18n::tf("print_small", &[("pw", &page.0.round()), ("ph", &page.1.round()), ("w", &job.w.round()), ("h", &job.h.round())]);
                if !crate::dialogs::native_yes(&text) {
                    DeleteDC(pd.hDC);
                    return done(Ok(false));
                }
            }
            std::thread::spawn(move || {
                let r = draw(dc as HDC, &job);
                DeleteDC(dc as HDC);
                done(r.map(|_| true));
            });
        }
    }

    /// Every page centered on the paper, in strips, so a big sheet needs little memory.
    unsafe fn draw(dc: HDC, job: &Job) -> Result<(), String> {
        unsafe {
            let cap = |i: u32| GetDeviceCaps(dc, i as i32) as f64;
            let (dx, dy) = (cap(LOGPIXELSX).max(1.0), cap(LOGPIXELSY).max(1.0));
            let (pw, ph) = (cap(PHYSICALWIDTH), cap(PHYSICALHEIGHT));
            // the sheet lies the other way than the paper: turned by 90°
            let turn = (job.w > job.h) != (pw / dx > ph / dy) && (job.w - job.h).abs() > 1.0;
            let (w, h) = if turn { (job.h, job.w) } else { (job.w, job.h) };
            let (w, h) = (w / 25.4 * dx, h / 25.4 * dy);
            let (x0, y0, k) = if job.fit {
                let (aw, ah) = (cap(HORZRES), cap(VERTRES));
                let k = (aw / w).min(ah / h).min(1.0);
                ((aw - w * k) / 2.0, (ah - h * k) / 2.0, k)
            } else {
                // the printer's zero is the corner of the area it can print on
                ((pw - w) / 2.0 - cap(PHYSICALOFFSETX), (ph - h) / 2.0 - cap(PHYSICALOFFSETY), 1.0)
            };
            let (w, h) = (w * k, h * k);
            // 600 dpi is enough for text; more only makes the job huge
            let res = (600.0 / dx.max(dy)).min(1.0);
            let (rw, rh) = ((w * res).round().max(1.0) as i32, (h * res).round().max(1.0) as i32);
            let strips = crate::preview::print_strips(job.path.clone(), rw, rh, turn).ok_or("pdfium")?;
            let name = wide(&job.name);
            let info = DOCINFOW { cbSize: std::mem::size_of::<DOCINFOW>() as i32, lpszDocName: name.as_ptr(), lpszOutput: null(), lpszDatatype: null(), fwType: 0 };
            if StartDocW(dc, &info) <= 0 {
                return Err("StartDoc".into());
            }
            let mut page = usize::MAX;
            let mut fail = None;
            for s in strips {
                let s = match s {
                    Ok(s) => s,
                    Err(e) => {
                        fail = Some(e);
                        break;
                    }
                };
                if s.page != page {
                    if page != usize::MAX && EndPage(dc) <= 0 {
                        fail = Some("EndPage".to_string());
                        break;
                    }
                    if StartPage(dc) <= 0 {
                        fail = Some("StartPage".to_string());
                        break;
                    }
                    page = s.page;
                    SetStretchBltMode(dc, COLORONCOLOR);
                }
                let mut bi: BITMAPINFO = std::mem::zeroed();
                bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bi.bmiHeader.biWidth = rw;
                bi.bmiHeader.biHeight = -s.rows; // from the top
                bi.bmiHeader.biPlanes = 1;
                bi.bmiHeader.biBitCount = 32;
                bi.bmiHeader.biCompression = BI_RGB;
                // edges rounded the same way, so there is no gap between two strips
                let at = |row: i32| (y0 + row as f64 * h / rh as f64).round() as i32;
                let (top, bottom, left) = (at(s.y), at(s.y + s.rows), x0.round() as i32);
                if StretchDIBits(dc, left, top, w.round() as i32, bottom - top, 0, 0, rw, s.rows, s.data.as_ptr() as *const _, &bi, DIB_RGB_COLORS, SRCCOPY) == 0 {
                    fail = Some("StretchDIBits".to_string());
                    break;
                }
            }
            if let Some(e) = fail {
                AbortDoc(dc);
                return Err(e);
            }
            if page == usize::MAX || EndPage(dc) <= 0 || EndDoc(dc) <= 0 {
                AbortDoc(dc);
                return Err("EndDoc".into());
            }
            Ok(())
        }
    }
}
