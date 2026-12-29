//! What the KDE settings say about the look. Read only.
use crate::draw;
use std::path::PathBuf;

const DEFAULT_HUE: f32 = 250.0;

pub struct Theme {
    pub hue: f32,
    /// Readable on the dark glass.
    pub accent: [f32; 3],
    pub animate: bool,
    pub icons: String,
    /// Family of the general font.
    pub font: String,
}

/// `XDG_CONFIG_HOME`, or `~/.config`.
pub fn config_dir() -> Option<PathBuf> {
    crate::config::path()?.parent()?.parent().map(PathBuf::from)
}

/// `key` of `[group]` in a KDE config file.
fn value<'a>(config: &'a str, group: &str, key: &str) -> Option<&'a str> {
    config
        .lines()
        .skip_while(|l| l.trim() != format!("[{group}]"))
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim())
}

pub fn load() -> Theme {
    let kdeglobals = config_dir().and_then(|d| std::fs::read_to_string(d.join("kdeglobals")).ok()).unwrap_or_default();
    let accent = value(&kdeglobals, "General", "AccentColor").or_else(|| value(&kdeglobals, "Colors:Selection", "BackgroundNormal"));
    let factor = value(&kdeglobals, "KDE", "AnimationDurationFactor");
    Theme {
        hue: accent.and_then(draw::hue).unwrap_or(DEFAULT_HUE),
        accent: draw::readable(accent.and_then(draw::rgb).unwrap_or_else(|| draw::hsl(DEFAULT_HUE, 0.9, 0.7))),
        animate: factor.and_then(|f| f.parse::<f32>().ok()) != Some(0.0),
        icons: value(&kdeglobals, "Icons", "Theme").unwrap_or("breeze").to_string(),
        font: value(&kdeglobals, "General", "font").and_then(|f| f.split(',').next()).unwrap_or("sans-serif").to_string(),
    }
}
