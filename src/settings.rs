//! Era's persistent user settings, stored as `settings.json` in the app data
//! directory.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubtitleStyle {
    pub font_family: String,
    /// Multiplier on the base subtitle size.
    pub size_scale: f64,
    pub bold: bool,
    pub text_color: String,
    pub background_color: String,
    pub background_opacity: f64,
    pub outline: bool,
    /// Distance in px from the bottom of the window.
    pub bottom_offset: f64,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            font_family: "sans".to_string(),
            size_scale: 1.0,
            bold: true,
            text_color: "#ffffff".to_string(),
            background_color: "#000000".to_string(),
            background_opacity: 0.55,
            outline: true,
            bottom_offset: 110.0,
        }
    }
}

impl SubtitleStyle {
    /// Parses `#rrggbb` into a rust-glass color.
    pub fn parse_color(hex: &str) -> Option<rust_glass::Color> {
        let text = hex.trim().trim_start_matches('#');
        let value = u32::from_str_radix(text, 16).ok()?;
        if text.len() == 6 {
            Some(rust_glass::Color::hex(value))
        } else if text.len() == 8 {
            let (a, rgb) = (value & 0xFF, value >> 8);
            Some(rust_glass::Color::hex(rgb).alpha(a as f32 / 255.0))
        } else {
            None
        }
    }

    pub fn write_color(color: rust_glass::Color) -> String {
        format!("#{:06x}", color.to_hex())
    }
}

/// Glass buttons have white labels. Keep the chosen hue and saturation,
/// limiting very bright fills so those labels remain legible.
pub fn control_accent(rgb: u32) -> rust_glass::Color {
    use rust_glass::Color;
    let color = Color::hex(rgb);
    let gain = 0.5 / color.luma().max(0.5);
    Color::rgb(color.r * gain, color.g * gain, color.b * gain)
}

/// How the glass surface is tuned. These map onto the rust-glass theme.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GlassSettings {
    pub dark: bool,
    pub accent: u32,
    pub glass_tint: f32,
    pub reduce_transparency: bool,
    pub reduce_motion: bool,
    pub increase_contrast: bool,
}

impl Default for GlassSettings {
    fn default() -> Self {
        Self { dark: true, accent: rust_glass::Color::BLUE.to_hex(), glass_tint: 0.35, reduce_transparency: false, reduce_motion: false, increase_contrast: false }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MetadataSettings {
    pub enabled: bool,
    pub tmdb_api_key: crate::sources::Secret,
    pub omdb_api_key: crate::sources::Secret,
    pub language: String,
}

impl Default for MetadataSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            tmdb_api_key: Default::default(),
            omdb_api_key: Default::default(),
            language: "en-US".to_string(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub audio_layout: AudioLayout,
    pub playback_speed: f32,
    pub volume: f32,
    pub dynamic_fullscreen: bool,
    pub subtitles_enabled: bool,
    pub subtitle_style: SubtitleStyle,
    /// Play the next video in the folder playlist when one ends.
    pub autoplay: bool,
    pub glass: GlassSettings,
    pub sequence: crate::sequence::Settings,
    pub metadata: MetadataSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            audio_layout: AudioLayout::default(),
            playback_speed: 1.0,
            volume: 0.8,
            dynamic_fullscreen: false,
            subtitles_enabled: false,
            subtitle_style: SubtitleStyle::default(),
            autoplay: true,
            glass: GlassSettings::default(),
            sequence: Default::default(),
            metadata: MetadataSettings::default(),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioLayout {
    #[default]
    CoverAndBackdrop,
    Backdrop,
    Cover,
    Bars,
}

impl AudioLayout {
    pub const ALL: [Self; 4] = [Self::CoverAndBackdrop, Self::Backdrop, Self::Cover, Self::Bars];

    pub fn label(self) -> &'static str {
        match self {
            Self::CoverAndBackdrop => "Cover and backdrop",
            Self::Backdrop => "Backdrop only",
            Self::Cover => "Cover only",
            Self::Bars => "Bars only",
        }
    }
}

pub struct SettingsStore {
    path: Option<std::path::PathBuf>,
    value: Mutex<Settings>,
}

use std::sync::Mutex;

impl SettingsStore {
    pub fn load(data_dir: Option<&Path>) -> Self {
        let path = data_dir.map(|dir| dir.join("settings.json"));
        let value = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self { path, value: Mutex::new(value) }
    }

    pub fn icon_path(&self) -> Option<std::path::PathBuf> {
        self.path.as_ref().map(|path| path.with_file_name("custom-icon.ico"))
    }

    pub fn get(&self) -> Settings {
        self.value.lock().map(|value| value.clone()).unwrap_or_default()
    }

    /// Applies `change`, writes the file, and returns the new snapshot. The
    /// caller bumps the shared settings version so the UI re-reads.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Settings {
        let snapshot = {
            let Ok(mut value) = self.value.lock() else {
                return Settings::default();
            };
            change(&mut value);
            value.clone()
        };
        self.save(&snapshot);
        snapshot
    }

    fn save(&self, settings: &Settings) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(text) = serde_json::to_string_pretty(settings) else {
            return;
        };
        // Write-then-rename so a crash mid-write can't leave a torn file.
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, text).is_ok() {
            let _ = std::fs::rename(&temp, path);
        }
    }
}
