//! Imprimo core: imposition of print-ready PDFs (geometry, plan, rendering, PDF/X export).
//!
//! Page content is never changed: source pages are placed as vector Form XObjects –
//! no rasterizing, no transparency flattening. Only on request: text to outlines
//! (`outline`) and RGB to CMYK (`cmyk`).

pub mod analyze;
pub mod backfix;
pub mod cmyk;
pub mod color;
pub mod cover;
pub mod crease;
pub mod cutplan;
pub mod data;
pub mod export;
pub mod fonts;
pub mod fonts_uni;
pub mod geom;
pub mod i18n;
pub mod join;
pub mod outline;
pub mod pages;
pub mod pdf;
pub mod pdfinfo;
pub mod pictures;
pub mod plan;
pub mod preflight;
pub mod presets;
pub mod render;
pub mod settings;
pub mod signatures;
pub mod spots;

pub use analyze::{analyze, analyze_for, reads_right_to_left, parse_range, parse_range_turns, tidy_page_list, PageInfo};
pub use plan::{build_plan, GangJob, Plan};
pub use settings::Settings;

pub const APP_NAME: &str = "Imprimo";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// An error to be shown to the user.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct ImposeError(pub String);
