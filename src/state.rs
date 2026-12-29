//! Shared state between the UI, the media engine and the background pumps.
//!
//! The old Tauri build passed everything through webview events; the
//! rust-glass UI reads this state directly and background threads wake it
//! with a [`Waker`].

use crate::settings::SettingsStore;
#[cfg(windows)]
use crate::updates::{InstallState, UpdateStatus};
use media_playback_engine::engine::EngineRuntime;
use rust_glass::Waker;
#[cfg(windows)]
use std::sync::atomic::AtomicI64;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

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

/// Keep the update and the picture under one lock. An empty inbox means
/// "no change", which is different from an explicit request to clear it.
pub enum VideoUpdate {
    Show(VideoFrame),
    Clear,
}

#[derive(Default)]
pub struct VideoInbox {
    slot: Mutex<Option<VideoUpdate>>,
    /// One completed upload can supply storage for the next conversion.
    #[cfg(any(target_os = "linux", era_stream_uploads))]
    pub recycled: Arc<Mutex<Option<Vec<u8>>>>,
}

impl VideoInbox {
    pub fn push(&self, frame: VideoFrame, wake: &dyn Fn()) {
        self.publish(VideoUpdate::Show(frame), wake);
    }

    pub fn clear(&self, wake: &dyn Fn()) {
        self.publish(VideoUpdate::Clear, wake);
    }

    fn publish(&self, update: VideoUpdate, wake: &dyn Fn()) {
        // Drop or recycle a superseded frame outside the inbox lock.
        let previous = self.slot.lock().ok().and_then(|mut slot| slot.replace(update));
        #[cfg(any(target_os = "linux", era_stream_uploads))]
        if let Some(VideoUpdate::Show(frame)) = previous
            && frame.rgba.capacity() <= 1920 * 1080 * 4
            && let Ok(mut recycled) = self.recycled.lock()
        {
            *recycled = Some(frame.rgba);
        }
        #[cfg(not(any(target_os = "linux", era_stream_uploads)))]
        drop(previous);
        wake();
    }

    /// Returned allocations are only available with the release renderer.
    pub fn take_pixels(&self) -> Option<Vec<u8>> {
        #[cfg(any(target_os = "linux", era_stream_uploads))]
        { self.recycled.lock().ok()?.take() }
        #[cfg(not(any(target_os = "linux", era_stream_uploads)))]
        { None }
    }

    /// Borrow the paused picture without consuming the first GPU upload.
    #[cfg(era_stream_uploads)]
    pub fn with_first_picture<R>(&self, paint: impl FnOnce(&VideoFrame) -> R) -> Option<R> {
        let slot = self.slot.lock().ok()?;
        match slot.as_ref()? {
            VideoUpdate::Show(frame) => Some(paint(frame)),
            VideoUpdate::Clear => None,
        }
    }

    pub fn take(&self) -> Option<VideoUpdate> {
        self.slot.lock().ok()?.take()
    }
}

/// Photon owns cue timing. Bitmap coordinates refer to the original
/// dimensions, before aspect correction or texture downsampling.
#[derive(Clone, Default)]
pub struct Subtitles {
    pub active: Option<Arc<media_playback_engine::events::SubtitleCue>>,
    pub video_width: u32,
    pub video_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct PlayerTime {
    pub position: f64,
    pub duration: f64,
}

/// A single worker only needs to know that something changed. Remember
/// notifications arriving during work and wake a parked worker on close.
#[derive(Default)]
pub struct WorkerSignal {
    state: Mutex<Signal>,
    ready: Condvar,
}

#[derive(Default, PartialEq)]
enum Signal {
    #[default]
    Idle,
    Pending,
    Closed,
}

impl WorkerSignal {
    pub fn wake(&self) {
        if let Ok(mut state) = self.state.lock()
            && *state == Signal::Idle
        {
            *state = Signal::Pending;
            self.ready.notify_one();
        }
    }

    pub fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            *state = Signal::Closed;
            self.ready.notify_one();
        }
    }

    /// Return false on shutdown. A timeout lets metadata retry failed
    /// probes and the playback clock advance without polling idle players.
    pub fn wait(&self, timeout: Option<std::time::Duration>) -> bool {
        let Ok(state) = self.state.lock() else {
            return false;
        };
        let idle = |signal: &mut Signal| *signal == Signal::Idle;
        let waiting = match timeout {
            Some(limit) => self
                .ready
                .wait_timeout_while(state, limit, idle)
                .map(|v| v.0)
                .ok(),
            None => self.ready.wait_while(state, idle).ok(),
        };
        let Some(mut state) = waiting else {
            return false;
        };
        if *state == Signal::Closed {
            return false;
        }
        *state = Signal::Idle;
        true
    }
}

/// A decoded scrubber-hover thumbnail.
#[derive(Clone)]
pub struct PreviewFrame {
    pub seconds: f64,
    pub rgba: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
}

/// One latest request. Keep the target while decoding so a stationary
/// pointer doesn't queue the same thumbnail every time the UI draws.
#[derive(Default)]
struct PreviewState {
    closed: bool,
    target: Option<(String, f64)>,
    pending: bool,
    result: Option<PreviewFrame>,
}

#[derive(Default)]
pub struct PreviewChannel {
    state: Mutex<PreviewState>,
    ready: Condvar,
}

impl PreviewChannel {
    pub fn request(&self, source: &str, seconds: f64) {
        let Ok(mut state) = self.state.lock() else { return };
        if state.closed || state.target.as_ref().is_some_and(|(current, at)| current == source && *at == seconds) {
            return;
        }
        // Keep the bubble open while the next thumbnail for this file decodes.
        if !matches!(&state.target, Some((current, _)) if current == source) {
            state.result = None;
        }
        state.target = Some((source.to_owned(), seconds));
        state.pending = true;
        self.ready.notify_one();
    }

    pub fn wait_for_request(&self) -> Option<(String, f64)> {
        let state = self.state.lock().ok()?;
        let mut state = self.ready.wait_while(state, |s| !s.pending && !s.closed).ok()?;
        state.pending = false;
        state.target.clone()
    }

    pub fn publish(&self, source: &str, frame: PreviewFrame, wake: &dyn Fn()) {
        let Ok(mut state) = self.state.lock() else { return };
        if let Some((current, at)) = &state.target
            && current == source && *at == frame.seconds
        {
            state.result = Some(frame);
            drop(state);
            wake();
        }
    }

    pub fn peek(&self) -> Option<PreviewFrame> {
        self.state.lock().ok()?.result.clone()
    }

    pub fn clear(&self) {
        if let Ok(mut state) = self.state.lock() {
            *state = PreviewState { closed: state.closed, ..Default::default() };
        }
    }

    pub fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            *state = PreviewState { closed: true, ..Default::default() };
            self.ready.notify_one();
        }
    }
}

/// Everything the UI and the background threads share.
pub struct Shared {
    pub runtime: Mutex<EngineRuntime>,
    pub transport: crate::player::transport::Transport,
    pub watcher: Mutex<Option<crate::instance::Watcher>>,
    pub shutdown: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Newest decoded frame from the engine, consumed by the conversion
    /// thread.
    pub slot: media_playback_engine::renderer::LatestFrameSlot,
    /// Wakes the conversion thread when the engine produces a frame.
    pub frame_wake: Arc<WorkerSignal>,
    pub time_wake: WorkerSignal,
    pub waker: Mutex<Option<Waker>>,
    pub toasts: Mutex<Vec<Toast>>,
    pub video: VideoInbox,
    pub sequence: crate::sequence::Player,
    pub pending_fit: Mutex<Option<(f64, f64)>>,
    pub monitor: Mutex<media_playback_engine::audio::OutputMonitor>,
    pub subtitles: Mutex<Subtitles>,
    pub time: Mutex<PlayerTime>,
    pub playing: AtomicBool,
    pub kind: Mutex<MediaKind>,
    pub source: Mutex<String>,
    /// Source whose probe announcement and remembered-track inference were
    /// already applied; track switches re-probe the same source.
    pub probed_source: Mutex<String>,
    pub prime_on_probe: AtomicBool,
    pub last_probed_kind: Mutex<MediaKind>,
    pub looping: AtomicBool,
    pub finished: AtomicBool,
    pub demux_eof: AtomicBool,
    /// True while the engine reports that playback is buffering.
    pub buffering: AtomicBool,
    pub subtitles_enabled: AtomicBool,
    pub error: Mutex<Option<String>>,
    pub settings: SettingsStore,
    pub profiles: crate::library::ProfileStore,
    pub playlist: Mutex<crate::library::Playlist>,
    /// Registered series with per-file metadata and resume positions.
    pub library: crate::media_library::LibraryStore,
    /// Saved Jellyfin and custom stream sources.
    pub sources: crate::sources::SourcesStore,
    /// Background Jellyfin catalog, detail, image and progress workers.
    pub jellyfin: crate::jellyfin::JellyfinStore,
    /// The active source-aware playback session.
    pub playback: Mutex<Option<crate::playback::PlaybackSession>>,
    /// Shared disk cache for range-capable remote streams.
    pub source_cache: Option<Arc<media_playback_engine::cache::SourceCache>>,
    /// True while the library page covers the player.
    pub library_open: AtomicBool,
    pub preview: PreviewChannel,
    #[cfg(windows)]
    pub update: Mutex<Option<UpdateStatus>>,
    /// Progress of an in-flight in-app update install.
    #[cfg(windows)]
    pub update_state: Mutex<InstallState>,
    pub dynamic_fullscreen: AtomicBool,
    /// The mode chosen on entering fullscreen decides how to leave.
    pub entered_dynamic: AtomicBool,
    /// Bumped on every settings change so the UI re-reads them.
    pub settings_version: AtomicU64,
    #[cfg(windows)]
    pub hwnd: AtomicI64,
    /// A second launch asked this instance to come to the front.
    pub show_request: AtomicBool,
    /// True while the window is in OS fullscreen.
    #[cfg(windows)]
    pub fullscreen_active: AtomicBool,
    /// Physical pixels per point, stored as bits, kept current by the UI.
    pub scale_bits: AtomicU64,
}

/// Reads the UI scale back out of its atomic bits store.
#[cfg(windows)]
pub fn scale_from_bits(bits: u64) -> f64 {
    f64::from_bits(bits).max(1.0)
}

impl Shared {
    pub fn new(data_dir: Option<std::path::PathBuf>) -> Self {
        let wiring = crate::player::build_engine();
        #[cfg(windows)]
        let settings = SettingsStore::load(data_dir.as_deref());
        #[cfg(target_os = "linux")]
        let settings = SettingsStore::load(data_dir.as_ref()
            .and_then(|_| crate::xdg("XDG_CONFIG_HOME", ".config")).as_deref());
        // The runtime flags start from the persisted settings, so features
        // like dynamic fullscreen work from the first launch.
        let loaded = settings.get();
        let sources = crate::sources::SourcesStore::load(data_dir.as_deref());
        let jellyfin = crate::jellyfin::JellyfinStore::new(data_dir.clone(), sources.clone());
        let source_cache = data_dir.as_ref().and_then(|dir| {
            let config = media_playback_engine::cache::SourceCacheConfig {
                #[cfg(windows)]
                directory: dir.join("cache").join("source"),
                #[cfg(target_os = "linux")]
                directory: crate::xdg("XDG_CACHE_HOME", ".cache")
                    .unwrap_or_else(|| dir.join("cache")).join("source"),
                ..Default::default()
            };
            media_playback_engine::cache::SourceCache::new(config).ok()
        });
        Self {
            runtime: Mutex::new(wiring.runtime),
            transport: Default::default(),
            watcher: Mutex::new(None),
            shutdown: Mutex::new(None),
            slot: wiring.slot,
            frame_wake: wiring.frame_wake,
            time_wake: WorkerSignal::default(),
            waker: Mutex::new(None),
            toasts: Mutex::new(Vec::new()),
            video: VideoInbox::default(),
            sequence: Default::default(),
            pending_fit: Mutex::new(None),
            monitor: Mutex::new(wiring.monitor),
            subtitles: Mutex::default(),
            time: Mutex::new(PlayerTime::default()),
            playing: AtomicBool::new(false),
            kind: Mutex::new(MediaKind::Video),
            source: Mutex::new(String::new()),
            probed_source: Mutex::new(String::new()),
            prime_on_probe: AtomicBool::new(false),
            last_probed_kind: Mutex::new(MediaKind::Video),
            looping: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            demux_eof: AtomicBool::new(false),
            buffering: AtomicBool::new(false),
            subtitles_enabled: AtomicBool::new(loaded.subtitles_enabled),
            error: Mutex::new(None),
            settings,
            profiles: crate::library::ProfileStore::load(data_dir.as_deref()),
            playlist: Mutex::new(crate::library::Playlist::default()),
            library: crate::media_library::LibraryStore::load(data_dir.as_deref()),
            sources,
            jellyfin,
            playback: Mutex::new(None),
            source_cache,
            library_open: AtomicBool::new(false),
            preview: PreviewChannel::default(),
            #[cfg(windows)]
            update: Mutex::new(None),
            #[cfg(windows)]
            update_state: Mutex::new(InstallState::Idle),
            dynamic_fullscreen: AtomicBool::new(loaded.dynamic_fullscreen),
            entered_dynamic: AtomicBool::new(false),
            settings_version: AtomicU64::new(0),
            #[cfg(windows)]
            hwnd: AtomicI64::new(0),
            show_request: AtomicBool::new(false),
            #[cfg(windows)]
            fullscreen_active: AtomicBool::new(false),
            scale_bits: AtomicU64::new(f64::to_bits(1.0)),
        }
    }

    pub fn set_library_open(&self, open: bool) {
        self.library_open.store(open, Ordering::Release);
        if !open {
            // Also present the last frame when playback paused behind the library.
            self.frame_wake.wake();
        }
        self.wake();
    }

    pub fn wake(&self) {
        if let Ok(waker) = self.waker.lock() {
            if let Some(waker) = waker.as_ref() {
                waker.wake();
            }
        }
    }

    pub fn store_waker(&self, waker: Waker) {
        self.jellyfin.set_waker(waker.clone());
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

    #[cfg(windows)]
    pub fn hwnd(&self) -> isize {
        self.hwnd.load(Ordering::Relaxed) as isize
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_notifications_coalesce_and_stop_is_final() {
        let signal = WorkerSignal::default();
        signal.wake();
        signal.wake();
        assert!(signal.wait(None));
        assert!(*signal.state.lock().unwrap() == Signal::Idle);
        assert!(signal.wait(Some(std::time::Duration::ZERO)));
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| signal.wait(None));
            signal.close();
            assert!(!waiter.join().unwrap());
        });
        signal.wake();
        assert!(!signal.wait(None));
    }

    #[test]
    fn previews_deduplicate_and_reject_late_results() {
        let channel = PreviewChannel::default();
        let frame = |seconds| PreviewFrame { seconds, rgba: Arc::new(vec![0; 4]), width: 1, height: 1 };
        channel.request("video", 2.0);
        assert_eq!(channel.wait_for_request(), Some(("video".into(), 2.0)));
        channel.request("video", 2.0);
        assert!(!channel.state.lock().unwrap().pending);
        channel.request("video", 3.0);
        channel.publish("video", frame(2.0), &|| panic!("stale wake"));
        assert!(channel.peek().is_none());
        channel.publish("video", frame(3.0), &|| {});
        assert_eq!(channel.peek().unwrap().seconds, 3.0);
        channel.request("video", 4.0);
        assert_eq!(channel.peek().unwrap().seconds, 3.0);
        channel.request("other", 4.0);
        assert!(channel.peek().is_none());
        channel.publish("video", frame(4.0), &|| panic!("previous source"));
        channel.clear();
        channel.publish("video", frame(3.0), &|| panic!("late wake"));
        assert!(channel.peek().is_none());
        channel.close();
        channel.clear();
        channel.request("other", 4.0);
        assert!(channel.wait_for_request().is_none());
    }

    #[test]
    fn clear_supersedes_unread_picture() {
        let inbox = VideoInbox::default();
        inbox.push(VideoFrame { rgba: vec![0; 4], width: 1, height: 1 }, &|| {});
        inbox.clear(&|| {});
        assert!(matches!(inbox.take(), Some(VideoUpdate::Clear)));
        assert!(inbox.take().is_none());
    }
}
