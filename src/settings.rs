//! Era's persistent user settings, stored as `settings.json` in the app data
//! directory.

use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, mpsc},
    time::{Duration, Instant},
};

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
    path: Option<PathBuf>,
    value: Arc<Mutex<Current>>,
    writer: OnceLock<Option<mpsc::SyncSender<Write>>>,
}

struct Current {
    settings: Settings,
    revision: u64,
}

enum Write {
    Changed,
    Flush(mpsc::Sender<()>),
}

impl SettingsStore {
    pub fn load(data_dir: Option<&Path>) -> Self {
        let path = data_dir.map(|dir| dir.join("settings.json"));
        let settings = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            path,
            value: Arc::new(Mutex::new(Current {
                settings,
                revision: 0,
            })),
            writer: OnceLock::new(),
        }
    }

    pub fn icon_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|path| path.with_file_name("custom-icon.ico"))
    }

    pub fn get(&self) -> Settings {
        self.value
            .lock()
            .map(|value| value.settings.clone())
            .unwrap_or_default()
    }

    /// Publish changes immediately. One queued wakeup covers every newer
    /// revision, even if the writer is still waiting on the desktop keyring.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Settings {
        let snapshot = {
            let Ok(mut value) = self.value.lock() else {
                return Settings::default();
            };
            change(&mut value.settings);
            value.revision = value.revision.wrapping_add(1);
            value.settings.clone()
        };
        if let Some(path) = &self.path {
            let writer = self.writer.get_or_init(|| {
                let (tx, rx) = mpsc::sync_channel(1);
                let value = self.value.clone();
                let path = path.clone();
                std::thread::Builder::new()
                    .name("era-settings".into())
                    .spawn(move || write_loop(&path, &value, rx))
                    .ok()
                    .map(|_| tx)
            });
            // A full channel already has a request to read the newest state.
            if writer.as_ref().is_none_or(|tx| {
                matches!(
                    tx.try_send(Write::Changed),
                    Err(mpsc::TrySendError::Disconnected(_))
                )
            }) {
                let _ = save(path, &snapshot);
            }
        }
        snapshot
    }

    /// Wait for the last edit before the process exits.
    pub fn flush(&self) {
        if let Some(Some(writer)) = self.writer.get() {
            let (tx, rx) = mpsc::channel();
            if writer.send(Write::Flush(tx)).is_ok() {
                let _ = rx.recv();
            }
        }
    }
}

impl Drop for SettingsStore {
    fn drop(&mut self) {
        self.flush();
    }
}

fn write_loop(path: &Path, value: &Mutex<Current>, rx: mpsc::Receiver<Write>) {
    let mut saved = 0;
    while let Ok(mut request) = rx.recv() {
        // Batch rapid edits into 50 ms windows. Continuous dragging cannot
        // postpone persistence forever, and shutdown bypasses the wait.
        let deadline = Instant::now() + Duration::from_millis(50);
        while matches!(request, Write::Changed) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let Ok(next) = rx.recv_timeout(remaining) else {
                break;
            };
            request = next;
        }
        let pending = value.lock().ok().and_then(|value| {
            (value.revision != saved).then(|| (value.revision, value.settings.clone()))
        });
        if let Some((revision, settings)) = pending
            && save(path, &settings).is_ok()
        {
            saved = revision;
        }
        if let Write::Flush(done) = request {
            let _ = done.send(());
        }
    }
}

fn save(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_vec_pretty(settings)?;
    // Write-then-rename so a crash mid-write can't leave a torn file.
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_changes_are_visible_immediately_and_the_last_revision_is_durable() {
        let dir = std::env::temp_dir().join(format!("era-settings-{}", std::process::id()));
        let store = SettingsStore::load(Some(&dir));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..100 {
                        store.update(|s| s.autoplay = !s.autoplay);
                    }
                });
            }
        });
        store.update(|s| s.volume = 0.17);
        assert_eq!(store.get().volume, 0.17);
        store.flush();
        let disk = SettingsStore::load(Some(&dir)).get();
        assert_eq!(disk.volume, 0.17);
        assert_eq!(disk.autoplay, Settings::default().autoplay);
        store.update(|s| s.volume = 0.27);
        drop(store);
        assert_eq!(SettingsStore::load(Some(&dir)).get().volume, 0.27);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "Run with --release and --nocapture in a temporary directory"]
    fn measure_volume_updates() {
        let dir = std::env::temp_dir().join(format!("era-bench-volume-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let store = SettingsStore::load(Some(&dir));
        let mut samples = Vec::with_capacity(1000);
        let start = std::time::Instant::now();
        for i in 0..=1000 {
            let level = i as f32 / 1000.0;
            let tick = std::time::Instant::now();
            let current = store.update(|s| s.volume = level);
            if i > 0 {
                samples.push(tick.elapsed().as_secs_f64() * 1000.0);
            }
            assert_eq!(current.volume, level);
        }
        drop(store);
        let complete = start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(SettingsStore::load(Some(&dir)).get().volume, 1.0);
        std::fs::remove_dir_all(&dir).unwrap();
        samples.sort_by(f64::total_cmp);
        eprintln!(
            "Volume update median {:.6} ms, p95 {:.6} ms, burst including persistence {:.6} ms",
            samples[499], samples[949], complete
        );
    }
}
