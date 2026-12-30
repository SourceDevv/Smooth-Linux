//! The user's settings: `key = value` lines, a subset of TOML.
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    BarSize,
    IconSize,
    Radius,
    Gap,
    Opacity,
    Border,
    Magnify,
    Strength,
    AutoHide,
    HideDelay,
    ClockTop,
    BarTop,
    ClockAutoHide,
    /// 0 left, 1 centre, 2 right.
    ClockAlign,
    BarAlign,
    SystemTop,
    SystemAlign,
    SystemAutoHide,
    /// Off follows the system's accent hue; the three below then do nothing.
    BackgroundCustom,
    BackgroundHue,
    BackgroundSaturation,
    BackgroundBrightness,
    /// 0 follows the system, the rest are preset colours.
    Accent,
    Shadow,
    Gloss,
    /// Hide only while a window is under the pill; auto-hide wins over these.
    ClockHideCovered,
    HideCovered,
    SystemHideCovered,
    /// Whether the desktops pill is shown at all.
    DesktopsPill,
    DesktopsTop,
    DesktopsAlign,
    DesktopsAutoHide,
    DesktopsHideCovered,
    /// Keep one empty virtual desktop at the end, and no other.
    DynamicDesktops,
    /// Show the notifications, rather than leave them to Plasma.
    Notifications,
}

pub struct Spec {
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    default: f32,
    /// Written as `true` or `false`.
    switch: bool,
}

const fn number(name: &'static str, min: f32, max: f32, step: f32, default: f32) -> Spec {
    Spec { name, min, max, step, default, switch: false }
}

const fn switch(name: &'static str, default: f32) -> Spec {
    Spec { name, min: 0.0, max: 1.0, step: 1.0, default, switch: true }
}

/// In the order of [`Key`]. The defaults are the look without a config file.
const SPECS: [Spec; 35] = [
    number("bar_size", 70.0, 150.0, 5.0, 100.0),
    number("icon_size", 70.0, 130.0, 5.0, 100.0),
    number("radius", 0.0, 20.0, 1.0, 12.0),
    number("gap", 0.0, 24.0, 1.0, 8.0),
    number("opacity", 10.0, 95.0, 1.0, 36.0),
    number("border", 0.0, 200.0, 5.0, 100.0),
    switch("magnify", 1.0),
    number("magnify_strength", 1.0, 1.6, 0.05, 1.5),
    switch("auto_hide", 0.0),
    number("hide_delay_ms", 0.0, 2000.0, 100.0, 500.0),
    switch("clock_top", 0.0),
    switch("bar_top", 0.0),
    switch("clock_auto_hide", 0.0),
    number("clock_align", 0.0, 2.0, 1.0, 1.0),
    number("bar_align", 0.0, 2.0, 1.0, 1.0),
    switch("system_top", 0.0),
    number("system_align", 0.0, 2.0, 1.0, 2.0),
    switch("system_auto_hide", 0.0),
    switch("background_custom", 0.0),
    number("background_hue", 0.0, 360.0, 1.0, 250.0),
    number("background_saturation", 0.0, 100.0, 1.0, 18.0),
    // Capped so white text stays readable.
    number("background_brightness", 0.0, 40.0, 1.0, 7.0),
    number("accent", 0.0, 8.0, 1.0, 0.0),
    number("shadow", 0.0, 150.0, 5.0, 100.0),
    number("gloss", 0.0, 200.0, 5.0, 100.0),
    switch("clock_hide_covered", 0.0),
    switch("hide_covered", 0.0),
    switch("system_hide_covered", 0.0),
    switch("desktops_pill", 1.0),
    switch("desktops_top", 0.0),
    number("desktops_align", 0.0, 2.0, 1.0, 0.0),
    switch("desktops_auto_hide", 0.0),
    switch("desktops_hide_covered", 0.0),
    switch("dynamic_desktops", 0.0),
    switch("notifications", 1.0),
];

impl Key {
    pub const ALL: [Key; 35] = [Key::BarSize, Key::IconSize, Key::Radius, Key::Gap, Key::Opacity, Key::Border, Key::Magnify, Key::Strength, Key::AutoHide, Key::HideDelay, Key::ClockTop, Key::BarTop, Key::ClockAutoHide, Key::ClockAlign, Key::BarAlign, Key::SystemTop, Key::SystemAlign, Key::SystemAutoHide, Key::BackgroundCustom, Key::BackgroundHue, Key::BackgroundSaturation, Key::BackgroundBrightness, Key::Accent, Key::Shadow, Key::Gloss, Key::ClockHideCovered, Key::HideCovered, Key::SystemHideCovered, Key::DesktopsPill, Key::DesktopsTop, Key::DesktopsAlign, Key::DesktopsAutoHide, Key::DesktopsHideCovered, Key::DynamicDesktops, Key::Notifications];

    pub fn spec(self) -> &'static Spec {
        &SPECS[self as usize]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    values: [f32; 35],
    /// Comments and keys this version does not know, written back as they were.
    extra: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self { values: SPECS.map(|s| s.default), extra: Vec::new() }
    }
}

impl Config {
    pub fn get(&self, key: Key) -> f32 {
        self.values[key as usize]
    }

    pub fn on(&self, key: Key) -> bool {
        self.get(key) != 0.0
    }

    pub fn set(&mut self, key: Key, value: f32) {
        let spec = key.spec();
        if !value.is_nan() {
            // Three decimals keep steps like 0.05 from drifting.
            self.values[key as usize] = (value.clamp(spec.min, spec.max) * 1000.0).round() / 1000.0;
        }
    }

    /// The settings in `text`, and whether all of it made sense. What did not keeps its default.
    pub fn parse(text: &str) -> (Config, bool) {
        let (mut config, mut clean) = (Config::default(), true);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let pair = trimmed.split_once('=').filter(|_| !trimmed.starts_with('#'));
            let Some((name, value)) = pair else {
                if trimmed.starts_with('#') {
                    config.extra.push(line.to_string());
                } else {
                    clean = false;
                }
                continue;
            };
            let Some(key) = Key::ALL.into_iter().find(|k| k.spec().name == name.trim()) else {
                config.extra.push(line.to_string());
                continue;
            };
            let value = value.split('#').next().unwrap_or_default().trim();
            let value = match value {
                "true" if key.spec().switch => Some(1.0),
                "false" if key.spec().switch => Some(0.0),
                _ if !key.spec().switch => value.parse::<f32>().ok().filter(|v| !v.is_nan()),
                _ => None,
            };
            match value {
                Some(value) => config.set(key, value),
                None => clean = false,
            }
        }
        (config, clean)
    }

    pub fn to_text(&self) -> String {
        let known = Key::ALL.map(|key| {
            let value = self.get(key);
            let value = if key.spec().switch { (value != 0.0).to_string() } else { value.to_string() };
            format!("{} = {value}\n", key.spec().name)
        });
        let extra = self.extra.iter().map(|line| format!("{line}\n"));
        extra.chain(known).collect()
    }
}

/// `smooth-linux/config.toml` under `XDG_CONFIG_HOME`, or `~/.config`.
pub fn path() -> Option<PathBuf> {
    let set = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let base = set.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(base.join("smooth-linux/config.toml"))
}

/// The settings on disk, and whether the file could be read completely. No file is fine.
pub fn load(path: &Path) -> (Config, bool) {
    match fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Config::parse(&text),
            Err(_) => (Config::default(), false),
        },
        Err(e) => (Config::default(), e.kind() == std::io::ErrorKind::NotFound),
    }
}

/// Replace the file in one step. An old file that was not `clean` is copied aside first.
pub fn save(path: &Path, config: &Config, clean: bool) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    if !clean && path.exists() {
        fs::copy(path, path.with_extension("toml.bak"))?;
    }
    let temporary = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&temporary, config.to_text())?;
    fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_todays_look_and_round_trip() {
        let c = Config::default();
        assert_eq!((c.get(Key::BarSize), c.get(Key::Radius), c.get(Key::Opacity), c.get(Key::Strength)), (100.0, 12.0, 36.0, 1.5));
        assert!(!c.on(Key::AutoHide) && c.on(Key::Magnify));
        assert!(!c.on(Key::ClockTop) && !c.on(Key::BarTop) && !c.on(Key::ClockAutoHide));
        assert_eq!((c.get(Key::ClockAlign), c.get(Key::BarAlign)), (1.0, 1.0));
        assert_eq!(Config::parse("auto_hide = false\n"), (c.clone(), true), "an old file");
        assert!(!c.on(Key::SystemTop) && !c.on(Key::SystemAutoHide));
        assert_eq!(c.get(Key::SystemAlign), 2.0, "the system pill starts at the bottom right");
        let (old, clean) = Config::parse("bar_top = true\nclock_align = 0\n");
        assert!(clean && old.on(Key::BarTop) && old.get(Key::ClockAlign) == 0.0 && old.get(Key::SystemAlign) == 2.0);
        assert_eq!(Config::parse(&c.to_text()), (c, true));
    }

    #[test]
    fn the_colour_settings_round_trip_and_old_files_keep_the_old_look() {
        let old = Config::parse("opacity = 36\n").0;
        assert!(!old.on(Key::BackgroundCustom));
        assert_eq!((old.get(Key::Accent), old.get(Key::Shadow), old.get(Key::Gloss)), (0.0, 100.0, 100.0));
        let (c, clean) = Config::parse("background_custom = true\nbackground_hue = 500\nbackground_saturation = 45\nbackground_brightness = 90\naccent = 3\nshadow = 0\ngloss = 150\n");
        assert!(clean && c.on(Key::BackgroundCustom));
        assert_eq!((c.get(Key::BackgroundHue), c.get(Key::BackgroundSaturation), c.get(Key::BackgroundBrightness)), (360.0, 45.0, 40.0));
        assert_eq!((c.get(Key::Accent), c.get(Key::Shadow), c.get(Key::Gloss)), (3.0, 0.0, 150.0));
        assert_eq!(Config::parse(&c.to_text()), (c, true));
    }

    #[test]
    fn hiding_when_covered_is_off_in_old_files_and_round_trips() {
        let keys = [Key::ClockHideCovered, Key::HideCovered, Key::SystemHideCovered];
        let old = Config::parse("auto_hide = true\n").0;
        assert!(keys.iter().all(|&k| !old.on(k)));
        let (c, clean) = Config::parse("clock_hide_covered = true\nhide_covered = true\nsystem_hide_covered = true\n");
        assert!(clean && keys.iter().all(|&k| c.on(k)));
        assert_eq!(Config::parse(&c.to_text()), (c, true));
    }

    #[test]
    fn old_files_get_the_desktops_pill_at_the_bottom_left_and_fixed_desktops() {
        let old = Config::parse("auto_hide = true\n").0;
        assert!(old.on(Key::DesktopsPill) && !old.on(Key::DynamicDesktops));
        assert_eq!((old.on(Key::DesktopsTop), old.get(Key::DesktopsAlign)), (false, 0.0));
        let (c, clean) = Config::parse("desktops_pill = false\ndesktops_top = true\ndesktops_align = 2\ndesktops_auto_hide = true\ndesktops_hide_covered = true\ndynamic_desktops = true\n");
        assert!(clean && !c.on(Key::DesktopsPill) && c.on(Key::DynamicDesktops));
        assert_eq!(Config::parse(&c.to_text()), (c, true));
    }

    #[test]
    fn clamps_and_falls_back_per_key() {
        let (c, clean) = Config::parse("bar_size = 9000\nopacity = -5\nradius = nan\ngap = inf\nauto_hide = true\nmagnify = maybe\nicon_size=80\n");
        assert_eq!((c.get(Key::BarSize), c.get(Key::Opacity), c.get(Key::Radius), c.get(Key::Gap)), (150.0, 10.0, 12.0, 24.0));
        assert!(c.on(Key::AutoHide) && c.on(Key::Magnify));
        assert_eq!(c.get(Key::IconSize), 80.0);
        assert!(!clean, "NaN and words are not values");
    }

    #[test]
    fn keeps_unknown_keys_and_comments() {
        let (mut c, clean) = Config::parse("# mine\nfuture = \"x\"\nradius = 4\n");
        assert!(clean);
        c.set(Key::Radius, 5.0);
        let text = c.to_text();
        assert!(text.contains("# mine") && text.contains("future = \"x\"") && text.contains("radius = 5\n"), "{text}");
    }

    #[test]
    fn saves_atomically_and_backs_up_an_unreadable_file_first() {
        let dir = crate::pins::scratch("config");
        let path = dir.join("smooth-linux/config.toml");
        assert_eq!(load(&path), (Config::default(), true), "no file");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "\0garbage[[\nradius = 3\n").unwrap();
        let (config, clean) = load(&path);
        assert!(!clean);
        assert_eq!(config.get(Key::Radius), 3.0);
        save(&path, &config, clean).unwrap();
        assert_eq!(std::fs::read(path.with_extension("toml.bak")).unwrap(), b"\0garbage[[\nradius = 3\n");
        assert_eq!(load(&path), (config, true));
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 2, "no temporary file left");
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(load(&path), (Config::default(), false), "not even text");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
