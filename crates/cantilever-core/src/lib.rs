//! Core of cantilever: capture model, candump parser, statistics, comparison,
//! playback engine and the annotation project model. No UI dependencies.

pub mod analysis;
pub mod cache;
pub mod capture;
pub mod compare;
pub mod dtc;
pub mod filter;
pub mod frame;
pub mod j1939;
pub mod parser;
pub mod playback;
pub mod project;
pub mod signal;
pub mod stats;
pub mod undo;

pub use capture::{Capture, CaptureBuilder, CaptureId, LoadError, LoadOptions, Progress, load_capture};
pub use filter::{Filter, FilterContext};
pub use frame::{Frame, FrameKind, KeyMap, KeySet, MessageKey};
pub use playback::{CaptureSource, Engine, FrameSource, PlayState};
pub use project::{MessageAnnotation, Project, SignalAnnotation};
pub use stats::{BitMask, MessageStats};
pub use undo::{Edit, History};
