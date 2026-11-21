//! User configuration (`~/.config/cantilever/config.toml`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cantilever_core::compare::DiffWeights;
use cantilever_core::project::ByteOrder;
use serde::Deserialize;

use crate::theme::ColourMode;

#[derive(Deserialize, Default, Debug)]
#[serde(default, deny_unknown_fields)]
struct WeightsFile {
    presence: Option<f64>,
    rate: Option<f64>,
    dlc: Option<f64>,
    bits: Option<f64>,
}

#[derive(Deserialize, Default, Debug)]
#[serde(default, deny_unknown_fields)]
struct ConfigFile {
    fps: Option<u32>,
    theme: Option<String>,
    default_byte_order: Option<ByteOrder>,
    cache: Option<bool>,
    rate_change_percent: Option<f64>,
    autosave_secs: Option<u64>,
    undo_levels: Option<usize>,
    mouse: Option<bool>,
    diff_weights: WeightsFile,
    keys: BTreeMap<String, BTreeMap<String, String>>,
}

/// Effective configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Screen refresh cap in frames per second.
    pub fps: u32,
    /// Colour mode, or `None` to detect it from the environment.
    pub theme: Option<ColourMode>,
    /// Byte order proposed for new signals.
    pub default_byte_order: ByteOrder,
    /// Keep a binary cache of parsed captures in `.cantilever-cache/`.
    pub cache: bool,
    /// Threshold of the "Rate changed" preset in the Compare view.
    pub rate_change_percent: f64,
    /// Seconds between autosaves of a modified project (0 disables).
    pub autosave_secs: u64,
    pub undo_levels: usize,
    pub mouse: bool,
    pub weights: DiffWeights,
    /// Key overrides as `(context, key, action)`.
    pub key_overrides: Vec<(String, String, String)>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            fps: 30,
            theme: None,
            default_byte_order: ByteOrder::Intel,
            cache: false,
            rate_change_percent: 10.0,
            autosave_secs: 60,
            undo_levels: cantilever_core::undo::DEFAULT_UNDO_LEVELS,
            mouse: true,
            weights: DiffWeights::default(),
            key_overrides: Vec::new(),
        }
    }
}

impl Config {
    /// Where the config file lives by default.
    pub fn default_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "cantilever").map(|d| d.config_dir().join("config.toml"))
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        let file: ConfigFile = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut cfg = Config::default();
        if let Some(fps) = file.fps {
            if !(1..=240).contains(&fps) {
                return Err(format!("fps must be between 1 and 240, not {fps}"));
            }
            cfg.fps = fps;
        }
        if let Some(theme) = &file.theme {
            cfg.theme = match theme.as_str() {
                "auto" => None,
                "truecolor" | "truecolour" | "24bit" => Some(ColourMode::TrueColour),
                "256" | "256color" | "256colour" => Some(ColourMode::Indexed),
                "mono" | "monochrome" => Some(ColourMode::Mono),
                other => return Err(format!("unknown theme `{other}` (expected auto, truecolor, 256 or mono)")),
            };
        }
        if let Some(o) = file.default_byte_order {
            cfg.default_byte_order = o;
        }
        if let Some(c) = file.cache {
            cfg.cache = c;
        }
        if let Some(p) = file.rate_change_percent {
            if !(p > 0.0 && p.is_finite()) {
                return Err("rate_change_percent must be a positive number".into());
            }
            cfg.rate_change_percent = p;
        }
        if let Some(s) = file.autosave_secs {
            cfg.autosave_secs = s;
        }
        if let Some(n) = file.undo_levels {
            cfg.undo_levels = n.max(1);
        }
        if let Some(m) = file.mouse {
            cfg.mouse = m;
        }
        let w = &file.diff_weights;
        for (value, slot, name) in [
            (w.presence, &mut cfg.weights.presence, "presence"),
            (w.rate, &mut cfg.weights.rate, "rate"),
            (w.dlc, &mut cfg.weights.dlc, "dlc"),
            (w.bits, &mut cfg.weights.bits, "bits"),
        ] {
            if let Some(v) = value {
                if !(v >= 0.0 && v.is_finite()) {
                    return Err(format!("diff_weights.{name} must be zero or positive"));
                }
                *slot = v;
            }
        }
        for (ctx, keys) in file.keys {
            for (key, action) in keys {
                cfg.key_overrides.push((ctx.clone(), key, action));
            }
        }
        // Fail early on bad bindings rather than at first key press.
        crate::keymap::Keymap::with_overrides(&cfg.key_overrides)?;
        Ok(cfg)
    }

    /// Load the config file. A missing file at the default location is not
    /// an error; a missing explicitly requested file is.
    pub fn load(explicit: Option<&Path>) -> Result<Config, String> {
        let (path, required) = match explicit {
            Some(p) => (p.to_path_buf(), true),
            None => match Self::default_path() {
                Some(p) => (p, false),
                None => return Ok(Config::default()),
            },
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => Ok(Config::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_config_is_default() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn full_config() {
        let cfg = Config::parse(
            r#"
fps = 60
theme = "mono"
default_byte_order = "motorola"
cache = true
rate_change_percent = 25
autosave_secs = 0
undo_levels = 50
mouse = false

[diff_weights]
presence = 1.0
bits = 0.5

[keys.global]
"ctrl-q" = "quit"
q = "none"

[keys.playback]
p = "play-pause"
"#,
        )
        .unwrap();
        assert_eq!(cfg.fps, 60);
        assert_eq!(cfg.theme, Some(ColourMode::Mono));
        assert_eq!(cfg.default_byte_order, ByteOrder::Motorola);
        assert!(cfg.cache && !cfg.mouse);
        assert_eq!(cfg.rate_change_percent, 25.0);
        assert_eq!(cfg.autosave_secs, 0);
        assert_eq!(cfg.undo_levels, 50);
        assert_eq!(cfg.weights, DiffWeights { presence: 1.0, rate: 0.15, dlc: 0.10, bits: 0.5 });
        assert_eq!(cfg.key_overrides.len(), 3);
    }

    #[test]
    fn errors_are_specific() {
        for (text, needle) in [
            ("fps = 0", "fps must be between"),
            ("theme = \"neon\"", "unknown theme"),
            ("colour = true", "unknown field"),
            ("[keys.playback]\np = \"fly\"", "unknown action"),
            ("[keys.nowhere]\np = \"quit\"", "unknown key context"),
            ("[diff_weights]\nrate = -1", "must be zero or positive"),
            ("rate_change_percent = 0", "positive number"),
            ("fps = \"fast\"", "invalid type"),
        ] {
            let err = Config::parse(text).unwrap_err();
            assert!(err.contains(needle), "{text}: {err}");
        }
    }

    #[test]
    fn missing_files() {
        let missing = Path::new("/nonexistent/cantilever/config.toml");
        assert!(Config::load(Some(missing)).is_err());
    }
}
