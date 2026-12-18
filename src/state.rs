//! Shared state between the UI, the media engine and the background pumps.
//!
//! The old Tauri build passed everything through webview events; the
//! rust-glass UI reads this state directly and background threads wake it
//! with a [`Waker`].

use crate::settings::SettingsStore;
use crate::updates::{InstallState, UpdateStatus};
use media_playback_engine::engine::EngineRuntime;
use rust_glass::Waker;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub type MediaKind = crate::formats::MediaKind;

/// A short notification message, shown as a toast.
#[derive(Clone)]
pub struct Toast {
    pub icon: ToastIcon,
    pub title: String,
    pub description: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum ToastIcon {
    Info,
    Warning,
}

/// The latest converted video frame, handed from the conversion thread to the
/// UI. Ownership moves, so the UI never copies pixel data.
#[derive(Clone)]
pub struct VideoFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Hand-off point for converted video frames.
#[derive(Default)]
pub struct VideoInbox {
    slot: Mutex<Option<VideoFrame>>,
    seq: AtomicU64,
}

impl VideoInbox {
    pub fn push(&self, frame: VideoFrame, wake: &dyn Fn()) {
        if let Ok(mut slot) = self.slot.lock() {
            *slot = Some(frame);
        }
        self.seq.fetch_add(1, Ordering::Release);
        wake();
    }

    /// Signals that no frame should be shown (audio playback), so the UI
    /// drops the previous picture.
    pub fn clear(&self, wake: &dyn Fn()) {
        if let Ok(mut slot) = self.slot.lock() {
            *slot = None;
        }
        self.seq.fetch_add(1, Ordering::Release);
        wake();
    }

    /// Takes the newest frame along with its sequence number.
    pub fn take(&self) -> (Option<VideoFrame>, u64) {
        let frame = self.slot.lock().ok().and_then(|mut slot| slot.take());
        (frame, self.seq.load(Ordering::Acquire))
    }
}

/// A decoded subtitle cue, mirrored from the engine.
#[derive(Clone, PartialEq)]
pub struct Cue {
    pub text: String,
    pub bitmap: Option<CueBitmap>,
    pub video_width: u32,
    pub video_height: u32,
}

#[derive(Clone, PartialEq)]
pub struct CueBitmap {
    pub rgba: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct PlayerTime {
    pub position: f64,
    pub duration: f64,
}

/// A decoded scrubber-hover thumbnail.
#[derive(Clone)]
pub struct PreviewFrame {
    pub seconds: f64,
    pub rgba: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
}

/// Requests scrubber-hover thumbnails and hands back the newest decode.
#[derive(Default)]
pub struct PreviewChannel {
    request: Mutex<Option<(String, f64)>>,
    result: Mutex<Option<PreviewFrame>>,
}

impl PreviewChannel {
    /// Asks for the frame at `seconds`; a newer request replaces an older one.
    pub fn request(&self, source: &str, seconds: f64, wake: &dyn Fn()) {
        if let Ok(mut slot) = self.request.lock() {
            let changed = slot.as_ref().map(|(_, at)| *at != seconds).unwrap_or(true);
            *slot = Some((source.to_string(), seconds));
            if changed {
                wake();
            }
        }
    }

    pub fn take_request(&self) -> Option<(String, f64)> {
        self.request.lock().ok().and_then(|mut slot| slot.take())
    }

    pub fn publish(&self, frame: PreviewFrame, wake: &dyn Fn()) {
        if let Ok(mut slot) = self.result.lock() {
            *slot = Some(frame);
        }
        wake();
    }

    pub fn peek(&self) -> Option<PreviewFrame> {
        self.result.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn clear(&self) {
        if let Ok(mut slot) = self.result.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.request.lock() {
            *slot = None;
        }
    }
}

/// Everything the UI and the background threads share.
pub struct Shared {
    pub runtime: Mutex<EngineRuntime>,
    pub watcher: Mutex<Option<crate::instance::Watcher>>,
    pub shutdown: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Newest decoded frame from the engine, consumed by the conversion
    /// thread.
    pub slot: media_playback_engine::renderer::LatestFrameSlot,
    /// Wakes the conversion thread when the engine produces a frame.
    pub frame_wake: Arc<crate::video::FrameWake>,
    pub waker: Mutex<Option<Waker>>,
    pub toasts: Mutex<Vec<Toast>>,
    pub video: VideoInbox,
    pub pending_fit: Mutex<Option<(f64, f64)>>,
    pub levels: Mutex<[f32; 24]>,
    pub cue: Mutex<Option<Cue>>,
    /// Bumped whenever the subtitle pump replaces the cue, so the UI can
    /// re-upload bitmap cues.
    pub cue_seq: AtomicU64,
    pub time: Mutex<PlayerTime>,
    pub playing: AtomicBool,
    pub kind: Mutex<MediaKind>,
    pub source: Mutex<String>,
    /// Source whose probe announcement and remembered-track inference were
    /// already applied; track switches re-probe the same source.
    pub probed_source: Mutex<String>,
    pub last_probed_kind: Mutex<MediaKind>,
    pub demux_eof: AtomicBool,
    pub subtitles_enabled: AtomicBool,
    pub error: Mutex<Option<String>>,
    pub settings: SettingsStore,
    pub profiles: crate::library::ProfileStore,
    pub playlist: Mutex<crate::library::Playlist>,
    /// Registered series with per-file metadata and resume positions.
    pub library: crate::media_library::LibraryStore,
    /// True while the library page covers the player.
    pub library_open: AtomicBool,
    pub preview: PreviewChannel,
    pub update: Mutex<Option<UpdateStatus>>,
    /// Progress of an in-flight in-app update install.
    pub update_state: Mutex<InstallState>,
    pub dynamic_fullscreen: AtomicBool,
    /// The mode chosen on entering fullscreen decides how to leave.
    pub entered_dynamic: AtomicBool,
    /// Bumped on every settings change so the UI re-reads them.
    pub settings_version: AtomicU64,
    pub hwnd: AtomicI64,
    /// A second launch asked this instance to come to the front.
    pub show_request: AtomicBool,
    /// True while the window is in OS fullscreen.
    pub fullscreen_active: AtomicBool,
    /// Physical pixels per point, stored as bits, kept current by the UI.
    pub scale_bits: AtomicU64,
}

/// Reads the UI scale back out of its atomic bits store.
pub fn scale_from_bits(bits: u64) -> f64 {
    f64::from_bits(bits).max(1.0)
}

impl Shared {
    pub fn new(data_dir: Option<std::path::PathBuf>) -> Self {
        let wiring = crate::player::build_engine();
        let settings = SettingsStore::load(data_dir.as_deref());
        // The runtime flags start from the persisted settings, so features
        // like dynamic fullscreen work from the first launch.
        let loaded = settings.get();
        Self {
            runtime: Mutex::new(wiring.runtime),
            watcher: Mutex::new(None),
            shutdown: Mutex::new(None),
            slot: wiring.slot,
            frame_wake: wiring.frame_wake,
            waker: Mutex::new(None),
            toasts: Mutex::new(Vec::new()),
            video: VideoInbox::default(),
            pending_fit: Mutex::new(None),
            levels: Mutex::new([0.0; 24]),
            cue: Mutex::new(None),
            cue_seq: AtomicU64::new(0),
            time: Mutex::new(PlayerTime::default()),
            playing: AtomicBool::new(false),
            kind: Mutex::new(MediaKind::Video),
            source: Mutex::new(String::new()),
            probed_source: Mutex::new(String::new()),
            last_probed_kind: Mutex::new(MediaKind::Video),
            demux_eof: AtomicBool::new(false),
            subtitles_enabled: AtomicBool::new(loaded.subtitles_enabled),
            error: Mutex::new(None),
            settings,
            profiles: crate::library::ProfileStore::load(data_dir.as_deref()),
            playlist: Mutex::new(crate::library::Playlist::default()),
            library: crate::media_library::LibraryStore::load(data_dir.as_deref()),
            library_open: AtomicBool::new(false),
            preview: PreviewChannel::default(),
            update: Mutex::new(None),
            update_state: Mutex::new(InstallState::Idle),
            dynamic_fullscreen: AtomicBool::new(loaded.dynamic_fullscreen),
            entered_dynamic: AtomicBool::new(false),
            settings_version: AtomicU64::new(0),
            hwnd: AtomicI64::new(0),
            show_request: AtomicBool::new(false),
            fullscreen_active: AtomicBool::new(false),
            scale_bits: AtomicU64::new(f64::to_bits(1.0)),
        }
    }

    pub fn wake(&self) {
        if let Ok(waker) = self.waker.lock() {
            if let Some(waker) = waker.as_ref() {
                waker.wake();
            }
        }
    }

    pub fn store_waker(&self, waker: Waker) {
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(waker);
        }
    }

    pub fn bump_settings(&self) {
        self.settings_version.fetch_add(1, Ordering::Release);
        self.wake();
    }

    pub fn notify(&self, title: impl Into<String>, description: Option<String>) {
        self.toast(ToastIcon::Info, title, description);
    }

    pub fn toast(&self, icon: ToastIcon, title: impl Into<String>, description: Option<String>) {
        if let Ok(mut toasts) = self.toasts.lock() {
            toasts.push(Toast { icon, title: title.into(), description });
        }
        self.wake();
    }

    pub fn take_toasts(&self) -> Vec<Toast> {
        self.toasts
            .lock()
            .map(|mut toasts| std::mem::take(&mut *toasts))
            .unwrap_or_default()
    }

    pub fn set_error(&self, message: Option<String>) {
        if let Ok(mut error) = self.error.lock() {
            *error = message;
        }
        self.wake();
    }

    pub fn current_kind(&self) -> MediaKind {
        self.kind.lock().map(|kind| *kind).unwrap_or(MediaKind::Video)
    }

    pub fn current_source(&self) -> String {
        self.source.lock().map(|source| source.clone()).unwrap_or_default()
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.load(Ordering::Relaxed) as isize
    }
}

