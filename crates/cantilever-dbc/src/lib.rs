//! DBC export, import and merge for cantilever projects.
//!
//! * [`export()`] writes a project as a Vector DBC, validating it first.
//! * [`import_file`] reads a DBC (UTF-8 or Windows-1252) into annotations.
//! * [`merge`] combines imported annotations with a project.

pub mod encoding;
pub mod export;
pub mod import;
pub mod merge;

pub use export::{ExportInput, ExportReport, Exported, Issue, Observed, Severity, export, observe};
pub use import::{ImportError, ImportOptions, Imported, import_bytes, import_file, import_str};
pub use merge::{Conflict, MergePlan, Resolution};
