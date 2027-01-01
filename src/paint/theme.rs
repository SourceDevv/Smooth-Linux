//! What the KDE settings say about the look. Read only.
use crate::config::{Config, Key};
use crate::paint::draw;
use std::path::PathBuf;

const DEFAULT_HUE: f32 = 250.0;

/// The accents to choose from: blue, purple, pink, red, orange, yellow, green, graphite.
pub const ACCENTS: [[u8; 3]; 8] = [[10, 132, 255], [191, 90, 242], [255, 79, 160], [255, 69, 58], [255, 159, 10], [255, 214, 10], [48, 209, 88], [152, 152, 157]];

/// The system's glass tint as the settings show it: saturation and brightness in percent.
pub const SYSTEM_TINT: [f32; 2] = [18.0, 7.0];

/// The top and bottom colours of the glass.
pub fn tints(system_hue: f32, config: &Config) -> [[f32; 3]; 2] {
    if !config.on(Key::BackgroundCustom) {
        return [draw::hsl(system_hue, 0.16, 0.075), draw::hsl(system_hue, 0.20, 0.055)];
    }
    let (hue, saturation) = (config.get(Key::BackgroundHue), config.get(Key::BackgroundSaturation) / 100.0);
    let brightness = config.get(Key::BackgroundBrightness) / 100.0;
    // A little lighter at the top than at the bottom, in the system tint's proportion.
    [0.075, 0.055].map(|light| legible(draw::hsl(hue, saturation, brightness * light / 0.065)))
}

/// A background dark enough for the white text on it: yellows and greens are far brighter than
/// blues of the same lightness.
fn legible(rgb: [f32; 3]) -> [f32; 3] {
    let luma = draw::luma(rgb);
    rgb.map(|v| v * (0.42 / luma.max(0.42)))
}

pub struct Theme {
    pub hue: f32,
    /// The one in use, readable on the dark glass.
    pub accent: [f32; 3],
    pub system_accent: [f32; 3],
    /// The colour scheme's red, for closing.
    pub negative: [f32; 3],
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

/// The system's sound theme, or none while its sounds are switched off.
pub fn sound_theme() -> Option<String> {
    let kdeglobals = config_dir().and_then(|d| std::fs::read_to_string(d.join("kdeglobals")).ok()).unwrap_or_default();
    let off = value(&kdeglobals, "Sounds", "Enable") == Some("false");
    (!off).then(|| value(&kdeglobals, "Sounds", "Theme").unwrap_or("ocean").to_string())
}

/// Whether KWin lets each screen show a desktop of its own.
pub fn kwin_per_screen() -> bool {
    let kwinrc = config_dir().and_then(|d| std::fs::read_to_string(d.join("kwinrc")).ok()).unwrap_or_default();
    value(&kwinrc, "Windows", "PerOutputVirtualDesktops") == Some("true")
}

/// Preset accent `i` as it is shown, from 1.
pub fn preset(i: usize) -> Option<[f32; 3]> {
    ACCENTS.get(i.checked_sub(1)?).map(|c| draw::readable(c.map(|v| f32::from(v) / 255.0)))
}

impl Theme {
    pub fn accent_for(&self, config: &Config) -> [f32; 3] {
        preset(config.get(Key::Accent).round() as usize).unwrap_or(self.system_accent)
    }

    pub fn look(&self, config: &Config, blur: bool) -> draw::Look {
        let [top, bottom] = tints(self.hue, config);
        let percent = |key| config.get(key) / 100.0;
        draw::Look { top, bottom, opacity: percent(Key::Opacity), border: percent(Key::Border), shadow: percent(Key::Shadow), gloss: percent(Key::Gloss), blur }
    }
}

pub fn load() -> Theme {
    let kdeglobals = config_dir().and_then(|d| std::fs::read_to_string(d.join("kdeglobals")).ok()).unwrap_or_default();
    let accent = value(&kdeglobals, "General", "AccentColor").or_else(|| value(&kdeglobals, "Colors:Selection", "BackgroundNormal"));
    let factor = value(&kdeglobals, "KDE", "AnimationDurationFactor");
    let system_accent = draw::readable(accent.and_then(draw::rgb).unwrap_or_else(|| draw::hsl(DEFAULT_HUE, 0.9, 0.7)));
    Theme {
        hue: accent.and_then(draw::hue).unwrap_or(DEFAULT_HUE),
        accent: system_accent,
        system_accent,
        negative: value(&kdeglobals, "Colors:Window", "ForegroundNegative").and_then(draw::rgb).unwrap_or([0.973, 0.443, 0.443]),
        animate: factor.and_then(|f| f.parse::<f32>().ok()) != Some(0.0),
        icons: value(&kdeglobals, "Icons", "Theme").unwrap_or("breeze").to_string(),
        font: value(&kdeglobals, "General", "font").and_then(|f| f.split(',').next()).unwrap_or("sans-serif").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> Theme {
        Theme { hue: 210.0, accent: [0.5; 3], system_accent: [0.5; 3], negative: [0.5; 3], animate: true, icons: String::new(), font: String::new() }
    }

    #[test]
    fn defaults_are_the_systems_look() {
        let look = theme().look(&Config::default(), true);
        assert_eq!((look.top, look.bottom), (draw::hsl(210.0, 0.16, 0.075), draw::hsl(210.0, 0.20, 0.055)));
        assert_eq!((look.opacity, look.border, look.shadow, look.gloss), (0.36, 1.0, 1.0, 1.0));
        assert_eq!(theme().accent_for(&Config::default()), [0.5; 3]);
    }

    #[test]
    fn a_chosen_background_and_accent_replace_the_systems() {
        let mut config = Config::default();
        config.set(Key::BackgroundHue, 30.0);
        assert_eq!(tints(210.0, &config), tints(210.0, &Config::default()), "off until made custom");
        config.set(Key::BackgroundCustom, 1.0);
        config.set(Key::BackgroundSaturation, 50.0);
        config.set(Key::BackgroundBrightness, 13.0);
        assert_eq!(tints(210.0, &config), [draw::hsl(30.0, 0.5, 0.13 * 0.075 / 0.065), draw::hsl(30.0, 0.5, 0.13 * 0.055 / 0.065)]);
        for (hue, saturation) in [(60.0, 100.0), (120.0, 100.0), (240.0, 100.0), (0.0, 0.0)] {
            for (key, value) in [(Key::BackgroundHue, hue), (Key::BackgroundSaturation, saturation), (Key::BackgroundBrightness, 40.0)] {
                config.set(key, value);
            }
            assert!(tints(210.0, &config).into_iter().all(|c| draw::luma(c) < 0.421), "white text at hue {hue}");
        }
        for i in 1..=8 {
            config.set(Key::Accent, i as f32);
            let [r, g, b] = theme().accent_for(&config);
            assert!(0.2126 * r + 0.7152 * g + 0.0722 * b >= 0.45, "{i} is readable");
        }
    }
}
