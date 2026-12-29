//! Media engine wiring and every playback operation.
//!
//! These are the old Tauri commands, turned into plain functions over
//! [`Shared`]. The engine itself is untouched: it decodes, schedules
//! subtitles and publishes events; this module copies the interesting bits
//! into shared state and wakes the UI.

pub mod transport;

use crate::sequence::Command;
use crate::formats::{self, MediaKind};
use crate::library::{Profile, TrackSig};
use crate::state::{PlayerTime, Shared, ToastIcon};
#[cfg(test)]
use crate::video;
#[cfg(windows)]
use crate::updates;
#[cfg(target_os = "linux")]
pub use crate::window_frame::{
    drag_window, focus_window, is_window_active, is_zoomed, maximize_window, minimize_window,
    pinned, set_pinned, supports_pin,
};

use media_playback_engine::{
    audio::CpalAudioOutputConfig,
    core::{MediaTime, StreamKind},
    demuxer::StreamSelection,
    engine::{EngineBuilder, EngineRuntime, PipelineBackends, PlaybackState},
    events::{MediaInfo, PlaybackEvent},
    renderer::{LatestFrameRenderer, LatestFrameSlot},
};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::Mutex;
use std::time::Duration;
#[cfg(windows)]
use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowRect, SetWindowLongPtrW, SetWindowPos, ShowWindow, SW_MAXIMIZE,
        SW_MINIMIZE, SW_RESTORE, GWL_STYLE, SWP_FRAMECHANGED, SWP_NOZORDER, WS_OVERLAPPEDWINDOW,
        WS_VISIBLE,
    },
};

#[cfg(windows)]
pub fn supports_pin() -> bool {
    true
}

/// The engine plus the frame slot the conversion thread reads.
pub struct EngineWiring {
    pub runtime: EngineRuntime,
    pub monitor: media_playback_engine::audio::OutputMonitor,
    pub slot: LatestFrameSlot,
    pub frame_wake: Arc<crate::state::WorkerSignal>,
}

/// Builds the media engine. Audio output is best-effort: without a working
/// endpoint the player falls back to silent playback.
pub fn build_engine() -> EngineWiring {
    let frame_wake = Arc::new(crate::state::WorkerSignal::default());
    let slot = LatestFrameSlot::new();
    let wake_signal = frame_wake.clone();
    let renderer = Box::new(LatestFrameRenderer::with_slot(slot.clone(), move || {
        wake_signal.wake()
    }));
    let (builder, monitor) = EngineBuilder::new()
        .with_renderer(renderer)
        .with_ffmpeg_cpal_audio_output(CpalAudioOutputConfig::default())
        .with_output_monitor();
    let runtime = match builder.build() {
        Ok(runtime) => runtime,
        Err(audio_error) => {
            eprintln!(
                "Audio output unavailable; falling back to silent playback: {audio_error}"
            );
            let wake_signal = frame_wake.clone();
            let renderer = Box::new(LatestFrameRenderer::with_slot(slot.clone(), move || {
                wake_signal.wake()
            }));
            EngineBuilder::new()
                .with_backends(PipelineBackends::ffmpeg_with_null_renderer())
                .with_renderer(renderer)
                .build()
                .map_err(|error| format!("Could not initialize the media engine: {error}"))
                .expect("failed to initialize Era media engine")
        }
    };
    EngineWiring { runtime, slot, frame_wake, monitor }
}

/// Overlap the engine's orderly shutdown with the window and GPU teardown.
/// Both the caption button and Alt+F4 can initiate this, but only once.
pub fn begin_shutdown(shared: &Arc<Shared>) {
    #[cfg(windows)]
    let hwnd = shared.hwnd();
    #[cfg(windows)]
    if hwnd != 0 {
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        unsafe {
            let _ = ShowWindow(HWND(hwnd as *mut _), SW_HIDE);
        }
    }
    // Join the listener after hiding so scheduler delays cannot hold
    // the last frame on screen. Release the name before GPU teardown.
    if let Some(watcher) = shared.watcher.lock().ok().and_then(|mut slot| slot.take()) {
        watcher.stop();
    }
    if let Ok(mut task) = shared.shutdown.lock() && task.is_none() {
        let worker = shared.clone();
        *task = std::thread::Builder::new().name("era-shutdown".into())
            .spawn(move || shutdown(&worker)).ok();
    }
}

pub fn finish_shutdown(shared: &Shared) {
    let task = shared.shutdown.lock().ok().and_then(|mut task| task.take());
    if let Some(task) = task {
        if task.join().is_ok() {
            return;
        }
    }
    shutdown(shared);
}

/// Stops the engine when the window closes.
pub fn shutdown(shared: &Shared) {
    shared.transport.close();
    shared.frame_wake.close();
    shared.time_wake.close();
    shared.preview.close();
    shared.library.probe_wake.close();
    shared.library.online_wake.close();
    crate::playback::on_shutdown(shared);
    shared.sequence.stop();
    shared.settings.flush();
    shared.library.flush();
    if let Ok(mut runtime) = shared.runtime.lock() {
        if let Err(error) = runtime.shutdown() {
            eprintln!("Media engine shutdown failed: {error}");
        }
    }
}

/// Start after the event subscription and initial open have been dispatched.
pub fn spawn_background_pumps(shared: Arc<Shared>) {
    spawn_time_pump(shared.clone());
    spawn_preview_worker(shared.clone());
    crate::media_library::spawn_metadata_worker(shared.clone());
    crate::metadata::spawn_online_metadata_worker(shared.clone());
    #[cfg(windows)]
    updates::spawn_startup_check(shared);
}

// ----- loading -----


pub fn open_source(shared: &Arc<Shared>, source: &str) -> Result<(), String> {
    crate::playback::open_request(shared, crate::playback::PlayRequest::local(source), None)
}

/// Photon already starts at zero on load. Only reuse that position when
/// the startup probe confirms a simple timeline with no track choices.
/// Subtitles need a flush and delayed streams need the seek target clamped.
pub(crate) fn starts_at_zero(info: &MediaInfo, source: &str) -> bool {
    info.source_uri == source
        && info.video.is_some()
        && info.start_time_micros.unwrap_or(0) == 0
        && info.video_start_micros.unwrap_or(0) == 0
        && info.variants.is_empty()
        && info.streams.iter().filter(|s| s.kind == StreamKind::Video).count() == 1
        && info.streams.iter().filter(|s| s.kind == StreamKind::Audio).count() <= 1
        && !info.streams.iter().any(|s| s.kind == StreamKind::Subtitle)
}

pub fn open_when_ready(
    shared: &Arc<Shared>,
    source: &str,
    window: Option<std::sync::mpsc::Receiver<()>>,
) -> Result<(), String> {
    crate::playback::open_request(shared, crate::playback::PlayRequest::local(source), window)
}
/// Opens the video `delta` places away in the folder playlist, off-thread.
pub fn advance_playlist(shared: Arc<Shared>, delta: i64) {
    if shared.sequence.multiframe() && shared.sequence.send(Command::Step(delta)) {
        return;
    }
    std::thread::spawn(move || {
        match crate::playback::advance_request(&shared, delta) {
            Some(request) => {
                if let Err(error) = crate::playback::open_request(&shared, request, None) {
                    shared.set_error(Some(error));
                }
            }
            None => {
                let jellyfin = crate::playback::is_jellyfin(&shared);
                shared.notify(
                    match (jellyfin, delta > 0) {
                        (true, true) => "No next episode",
                        (true, false) => "No previous episode",
                        (false, true) => "No next file",
                        (false, false) => "No previous file",
                    },
                    None,
                );
            }
        }
    });
}

// ----- transport -----

#[cfg(test)]
pub fn toggle_playback(shared: &Shared) -> Result<(), String> {
    toggle(shared, &shared.runtime.lock().unwrap())
}

fn toggle(shared: &Shared, runtime: &EngineRuntime) -> Result<(), String> {
    let paused_at_end = runtime.playback_state() == PlaybackState::Paused
        && runtime.media_info().and_then(|info| info.duration_micros)
            .is_some_and(|end| end > 0 && runtime.position().as_micros() >= end);
    if paused_at_end || shared.finished.load(Ordering::Acquire) {
        rewind(shared, runtime)
    } else if runtime.playback_state() == PlaybackState::Playing {
        runtime.pause().map_err(|error| format!("Could not pause playback: {error}"))
    } else {
        runtime.play().map_err(|error| format!("Could not start playback: {error}"))
    }
}

fn rewind(shared: &Shared, runtime: &EngineRuntime) -> Result<(), String> {
    runtime.seek(MediaTime::from_micros(0), true)
        .map_err(|error| format!("Could not replay: {error}"))?;
    shared.finished.store(false, Ordering::Release);
    Ok(())
}

#[cfg(test)]
fn seek_media(shared: &Shared, seconds: f64) -> Result<(), String> {
    seek(shared, &shared.runtime.lock().unwrap(), seconds)
}

fn seek(shared: &Shared, runtime: &EngineRuntime, seconds: f64) -> Result<(), String> {
    let micros = (seconds * 1_000_000.0).round() as i64;
    if micros < 0 {
        return Err("Seek position cannot be negative.".to_string());
    }
    shared.finished.store(false, Ordering::Release);
    runtime
        .seek(
            MediaTime::from_micros(micros),
            runtime.playback_state() == PlaybackState::Playing,
        )
        .map_err(|error| format!("Could not seek: {error}"))
}

/// Seeks relative to the current position. `frames` steps by whole video
/// frames (pausing first); otherwise `delta_micros` is used.
fn seek_relative(shared: &Shared, runtime: &EngineRuntime, delta_micros: i64, frames: Option<i64>) -> Result<(), String> {
    let Some(info) = runtime.media_info() else {
        return Ok(());
    };
    let mut delta = delta_micros;
    let mut playing = runtime.playback_state() == PlaybackState::Playing;
    if let Some(frames) = frames {
        let fps = info
            .video
            .as_ref()
            .and_then(|video| video.frame_rate)
            .filter(|fps| fps.is_finite() && *fps > 0.0)
            .unwrap_or(24.0);
        delta = (frames as f64 * 1_000_000.0 / fps).round() as i64;
        if playing {
            runtime.pause().map_err(|error| format!("Could not pause playback: {error}"))?;
            playing = false;
        }
    }
    shared.finished.store(false, Ordering::Release);
    let mut target = runtime.position().as_micros().saturating_add(delta);
    if let Some(duration) = info.duration_micros {
        target = target.min(duration);
    }
    runtime
        .seek(MediaTime::from_micros(target.max(0)), playing)
        .map_err(|error| format!("Could not seek: {error}"))
}

pub fn set_playback_speed(shared: &Arc<Shared>, rate: f32) -> Result<(), String> {
    if !rate.is_finite() || !(0.25..=4.0).contains(&rate) {
        return Err("Speed must be between 0.25x and 4x.".to_string());
    }
    let changed = (shared.settings.get().playback_speed - rate).abs() > 0.001;
    shared.settings.update(|settings| settings.playback_speed = rate);
    shared.bump_settings();
    if !transport::submit(shared, transport::Action::Speed(rate)) {
        return Err("Could not schedule speed change.".into());
    }
    if changed {
        shared.notify("Playback speed", Some(format!("{rate}×")));
    }
    Ok(())
}

// ----- tracks -----

/// One selectable stream as the UI presents it.
pub struct TrackEntry {
    pub index: usize,
    pub label: String,
    pub selected: bool,
}

#[derive(Default)]
pub struct TrackList {
    pub audio: Vec<TrackEntry>,
    pub subtitles: Vec<TrackEntry>,
}

/// The audio and subtitle tracks of the current source, with the active ones
/// marked.
pub fn track_list(shared: &Shared) -> Option<TrackList> {
    let kind = shared.current_kind();
    let subtitles_enabled =
        shared.subtitles_enabled.load(Ordering::Acquire) && kind == MediaKind::Video;
    let runtime = shared.runtime.try_lock().ok()?;
    let mut list = TrackList::default();
    let Some(info) = runtime.media_info() else {
        return Some(list);
    };
    let selection = runtime.stream_selection().unwrap_or_default();
    drop(runtime);
    let active_audio = selection
        .audio
        .or_else(|| info.audio.as_ref().map(|audio| audio.stream_index));
    for stream in info.streams {
        let label = match (stream.title.clone(), stream.language.clone()) {
            (Some(title), Some(language)) => format!("{title} ({language})"),
            (Some(value), None) | (None, Some(value)) => value,
            (None, None) => stream
                .codec
                .clone()
                .unwrap_or_else(|| format!("Track {}", stream.stream_index + 1)),
        };
        match stream.kind {
            StreamKind::Audio => list.audio.push(TrackEntry {
                index: stream.stream_index,
                label,
                selected: active_audio == Some(stream.stream_index),
            }),
            StreamKind::Subtitle if kind == MediaKind::Video => list.subtitles.push(TrackEntry {
                index: stream.stream_index,
                label,
                selected: subtitles_enabled && selection.subtitle == Some(stream.stream_index),
            }),
            StreamKind::Subtitle | StreamKind::Video => {}
        }
    }
    Some(list)
}

type Tracks = Vec<(usize, TrackSig)>;

fn collect_tracks(runtime: &EngineRuntime) -> (Tracks, Tracks) {
    let (mut audio, mut subtitles) = (Vec::new(), Vec::new());
    if let Some(info) = runtime.media_info() {
        for stream in info.streams {
            let sig = TrackSig::new(stream.language, stream.title);
            match stream.kind {
                StreamKind::Audio => audio.push((stream.stream_index, sig)),
                StreamKind::Subtitle => subtitles.push((stream.stream_index, sig)),
                StreamKind::Video => {}
            }
        }
    }
    (audio, subtitles)
}

fn stream_label(runtime: &EngineRuntime, index: usize) -> Option<String> {
    let stream = runtime
        .media_info()?
        .streams
        .into_iter()
        .find(|stream| stream.stream_index == index)?;
    let label = match (stream.title, stream.language) {
        (Some(title), Some(language)) => format!("{title} ({language})"),
        (Some(value), None) | (None, Some(value)) => value,
        (None, None) => stream.codec.unwrap_or_else(|| format!("Track {}", index + 1)),
    };
    Some(label)
}

/// Selects the tracks a similar, previously configured video used.
fn apply_inferred_tracks(shared: &Shared, source: &str) {
    if shared.current_kind() != MediaKind::Video {
        return;
    }
    let Ok(runtime) = shared.runtime.lock() else {
        return;
    };
    let (audio, subtitles) = collect_tracks(&runtime);
    let Some((inferred, _series)) = shared.profiles.infer(source, &audio, &subtitles) else {
        return;
    };
    if inferred.audio.is_some() || inferred.subtitle.is_some() {
        let _ = runtime.switch_streams(StreamSelection {
            audio: inferred.audio,
            subtitle: inferred.subtitle,
            ..Default::default()
        });
    }
    let mut parts = Vec::new();
    if let Some(label) = inferred.audio.and_then(|index| stream_label(&runtime, index)) {
        parts.push(label);
    }
    if let Some(enabled) = inferred.subtitles_on {
        shared.subtitles_enabled.store(enabled, Ordering::Release);
        shared.settings.update(|settings| settings.subtitles_enabled = enabled);
        shared.bump_settings();
        if enabled {
            if let Some(label) = inferred.subtitle.and_then(|index| stream_label(&runtime, index)) {
                parts.push(format!("Subs: {label}"));
            }
        } else {
            parts.push("Subtitles off".to_string());
        }
    }
    if !parts.is_empty() {
        shared.notify("Tracks matched to similar video", Some(parts.join(" · ")));
    }
}

/// Stores the tracks in use as this kind of video's preference. The overrides
/// cover a switch that the engine may not report yet.
fn remember_choice(
    shared: &Shared,
    runtime: &EngineRuntime,
    audio_override: Option<usize>,
    subtitle_override: Option<usize>,
) {
    if shared.current_kind() != MediaKind::Video {
        return;
    }
    let source = shared.current_source();
    if source.is_empty() {
        return;
    }
    let (audio, subtitles) = collect_tracks(runtime);
    let selection = runtime.stream_selection().unwrap_or_default();
    let default_audio = runtime
        .media_info()
        .and_then(|info| info.audio.map(|audio| audio.stream_index));
    let audio_index = audio_override.or(selection.audio).or(default_audio);
    let subtitle_index = subtitle_override.or(selection.subtitle);
    let sig_for = |list: &Tracks, index: Option<usize>| {
        index.and_then(|index| {
            list.iter()
                .find(|(candidate, _)| *candidate == index)
                .map(|(_, sig)| sig.clone())
        })
    };
    shared.profiles.remember(
        &source,
        Profile {
            name_key: String::new(),
            folder: String::new(),
            audio_layout: audio.iter().map(|(_, sig)| sig.clone()).collect(),
            subtitle_layout: subtitles.iter().map(|(_, sig)| sig.clone()).collect(),
            audio: sig_for(&audio, audio_index),
            subtitle: sig_for(&subtitles, subtitle_index),
            subtitles_on: shared.subtitles_enabled.load(Ordering::Acquire),
            updated: 0,
        },
    );
}

pub fn select_audio_track(shared: &Shared, index: usize) -> Result<(), String> {
    let runtime = shared
        .runtime
        .lock()
        .map_err(|_| "Media engine state is unavailable.".to_string())?;
    runtime
        .switch_streams(StreamSelection {
            audio: Some(index),
            ..Default::default()
        })
        .map_err(|error| format!("Could not switch audio track: {error}"))?;
    shared.notify("Audio track switched", stream_label(&runtime, index));
    remember_choice(shared, &runtime, Some(index), None);
    Ok(())
}

pub fn select_subtitle_track(shared: &Shared, index: usize) -> Result<(), String> {
    shared.subtitles_enabled.store(true, Ordering::Release);
    shared.settings.update(|settings| settings.subtitles_enabled = true);
    shared.bump_settings();
    let runtime = shared
        .runtime
        .lock()
        .map_err(|_| "Media engine state is unavailable.".to_string())?;
    runtime
        .switch_streams(StreamSelection {
            subtitle: Some(index),
            ..Default::default()
        })
        .map_err(|error| format!("Could not switch subtitle track: {error}"))?;
    shared.notify("Subtitles on", stream_label(&runtime, index));
    remember_choice(shared, &runtime, None, Some(index));
    Ok(())
}

pub fn set_subtitles_enabled(shared: Arc<Shared>, enabled: bool) {
    shared.subtitles_enabled.store(enabled, Ordering::Release);
    shared.settings.update(|settings| settings.subtitles_enabled = enabled);
    shared.bump_settings();
    shared.notify(if enabled { "Subtitles on" } else { "Subtitles off" }, None);
    // Off the UI thread: the runtime lock may be held by a seek.
    std::thread::spawn(move || {
        if let Ok(runtime) = shared.runtime.lock() {
            remember_choice(&shared, &runtime, None, None);
        }
    });
}

pub fn forget_track_memory(shared: &Shared) {
    shared.profiles.forget_all();
    shared.notify("Remembered track choices cleared", None);
}

pub fn set_autoplay(shared: &Shared, enabled: bool) {
    shared.settings.update(|settings| settings.autoplay = enabled);
    shared.bump_settings();
    shared.notify(if enabled { "Autoplay on" } else { "Autoplay off" }, None);
}

pub fn set_dynamic_fullscreen(shared: &Shared, enabled: bool) {
    shared.dynamic_fullscreen.store(enabled, Ordering::Release);
    shared.settings.update(|settings| settings.dynamic_fullscreen = enabled);
    shared.bump_settings();
    shared.notify(
        if enabled { "Dynamic fullscreen on" } else { "Dynamic fullscreen off" },
        None,
    );
}

// ----- fullscreen -----

/// Saved window placement to restore after OS fullscreen.
#[cfg(windows)]
static SAVED_PLACEMENT: Mutex<Option<RECT>> = Mutex::new(None);

pub fn toggle_fullscreen(shared: &Shared) -> Result<(), String> {
    let entering = !crate::window_frame::fullscreen_layout();
    if entering {
        let dynamic = shared.dynamic_fullscreen.load(Ordering::Acquire);
        shared.entered_dynamic.store(dynamic, Ordering::Release);
    }
    crate::window_frame::set_fullscreen_layout(entering);
    if shared.entered_dynamic.load(Ordering::Acquire) {
        // Same window rect, no title bar.
        shared.wake();
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    crate::window_frame::set_fullscreen(entering);
    #[cfg(windows)]
    set_windows_fullscreen(shared, entering);
    shared.wake();
    Ok(())
}

#[cfg(windows)]
fn set_windows_fullscreen(shared: &Shared, entering: bool) {
    let hwnd = shared.hwnd();
    if hwnd == 0 {
        return;
    }
    let hwnd = HWND(hwnd as *mut _);
    unsafe {
        if entering {
            let mut placement = RECT::default();
            let _ = GetWindowRect(hwnd, &mut placement);
            if let Ok(mut saved) = SAVED_PLACEMENT.lock() {
                *saved = Some(placement);
            }
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let new_style = style & !(WS_OVERLAPPEDWINDOW.0 as isize) | (WS_VISIBLE.0 as isize);
            SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
            let mut info = windows::Win32::Graphics::Gdi::MONITORINFO {
                cbSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32,
                ..Default::default()
            };
            if windows::Win32::Graphics::Gdi::GetMonitorInfoW(
                windows::Win32::Graphics::Gdi::MonitorFromWindow(
                    hwnd,
                    windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
                ),
                &mut info,
            )
            .as_bool()
            {
                let m = info.rcMonitor;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    m.left,
                    m.top,
                    m.right - m.left,
                    m.bottom - m.top,
                    SWP_NOZORDER | SWP_FRAMECHANGED,
                );
            }
            shared.fullscreen_active.store(true, Ordering::Release);
        } else {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            SetWindowLongPtrW(hwnd, GWL_STYLE, style | (WS_OVERLAPPEDWINDOW.0 as isize));
            if let Ok(Some(saved)) = SAVED_PLACEMENT.lock().map(|slot| *slot) {
                let width = (saved.right - saved.left).max(1);
                let height = (saved.bottom - saved.top).max(1);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    saved.left,
                    saved.top,
                    width,
                    height,
                    SWP_NOZORDER | SWP_FRAMECHANGED,
                );
            }
            shared.fullscreen_active.store(false, Ordering::Release);
        }
    }
}

pub fn exit_fullscreen(shared: &Shared) {
    if crate::window_frame::fullscreen_layout() {
        let _ = toggle_fullscreen(shared);
    }
}

// ----- window chrome -----

/// The corner preference last applied, as a `DWM_WINDOW_CORNER_PREFERENCE`
/// raw value, or -1 before the first frame.
#[cfg(windows)]
static CORNER_PREF: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Applies the Windows 11 window look: rounded corners, and a dark system
/// menu when the app is dark. Called once, when the window is created.
#[cfg(windows)]
pub fn apply_win11_chrome(shared: &Shared) {
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_ROUND,
    };
    let hwnd = shared.hwnd();
    if hwnd == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(hwnd as *mut _);
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &round as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE>()
                as u32,
        );
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        CORNER_PREF.store(DWMWCP_ROUND.0, Ordering::Release);
    }
}

/// Keeps the corner rounding in step with the window state: square corners
/// while maximized or fullscreen, rounded the rest of the time.
/// Last time the corner preference was written, as unix millis; the
/// preference is re-applied periodically in case DWM drops it (the rounding
/// has been observed to lapse until the window moves).
#[cfg(windows)]
static LAST_CORNER_APPLY: Mutex<u128> = Mutex::new(0);

#[cfg(windows)]
pub fn sync_window_chrome(shared: &Shared) {
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    };
    let hwnd = shared.hwnd();
    if hwnd == 0 {
        return;
    }
    let floating = !is_zoomed(shared) && !crate::window_frame::fullscreen_layout();
    let want = if floating { DWMWCP_ROUND } else { DWMWCP_DONOTROUND };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    let unchanged = CORNER_PREF.load(Ordering::Acquire) == want.0;
    let recently_applied = {
        let Ok(last) = LAST_CORNER_APPLY.lock() else {
            return;
        };
        now.saturating_sub(*last) < 2_000
    };
    if unchanged && recently_applied {
        return;
    }
    if let Ok(mut last) = LAST_CORNER_APPLY.lock() {
        *last = now;
    }
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &want as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE>()
                as u32,
        );
    }
    CORNER_PREF.store(want.0, Ordering::Release);
}

/// True while the player window is the foreground window, for the active and
/// inactive looks of the title bar.
#[cfg(windows)]
pub fn is_window_active(shared: &Shared) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let hwnd = shared.hwnd();
    hwnd != 0 && unsafe { GetForegroundWindow() == HWND(hwnd as *mut _) }
}

/// Read the actual window style so external changes are reflected in the pin.
#[cfg(windows)]
pub fn pinned(shared: &Shared) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, WS_EX_TOPMOST};
    let hwnd = shared.hwnd();
    hwnd != 0 && unsafe { GetWindowLongPtrW(HWND(hwnd as *mut _), GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

#[cfg(windows)]
pub fn set_pinned(shared: &Shared, on: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    };
    let hwnd = HWND(shared.hwnd() as *mut _);
    let order = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    if unsafe { SetWindowPos(hwnd, order, 0, 0, 0, 0, flags) }.is_err() || pinned(shared) != on {
        shared.toast(ToastIcon::Warning, "Could not change Keep on top", None);
    }
    shared.wake();
}

#[cfg(windows)]
pub fn minimize_window(shared: &Shared) {
    let hwnd = shared.hwnd();
    if hwnd != 0 {
        unsafe {
            let _ = ShowWindow(HWND(hwnd as *mut _), SW_MINIMIZE);
        }
    }
}

#[cfg(windows)]
pub fn maximize_window(shared: &Shared) {
    let hwnd = shared.hwnd();
    if hwnd == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(hwnd as *mut _);
        let zoomed = windows::Win32::UI::WindowsAndMessaging::IsZoomed(hwnd).as_bool();
        let _ = ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
    }
}

#[cfg(windows)]
pub fn is_zoomed(shared: &Shared) -> bool {
    let hwnd = shared.hwnd();
    hwnd != 0
        && unsafe { windows::Win32::UI::WindowsAndMessaging::IsZoomed(HWND(hwnd as *mut _)) }
            .as_bool()
}

/// Brings the player window to the front when a second launch asks for it.
#[cfg(windows)]
pub fn focus_window(shared: &Shared) {
    use windows::Win32::UI::WindowsAndMessaging::{SetForegroundWindow, ShowWindow, SW_SHOW};
    let hwnd = shared.hwnd();
    if hwnd == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(hwnd as *mut _);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Hands the drag to the OS title-bar move loop.
#[cfg(windows)]
pub fn drag_window(shared: &Shared) {
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageW, HTCAPTION, WM_NCLBUTTONDOWN,
    };
    let hwnd = shared.hwnd();
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = ReleaseCapture();
        SendMessageW(
            HWND(hwnd as *mut _),
            WM_NCLBUTTONDOWN,
            windows::Win32::Foundation::WPARAM(HTCAPTION as usize),
            windows::Win32::Foundation::LPARAM(0),
        );
    }
}

// ----- file picker -----

/// Copies `list` with the supported `common` formats moved to the front,
/// keeping the remaining formats in their original order.
fn lead_common<'a>(list: &[&'a str], common: &[&'a str]) -> Vec<&'a str> {
    let mut ordered: Vec<&'a str> = common
        .iter()
        .filter(|entry| list.contains(entry))
        .copied()
        .collect();
    for entry in list {
        if !ordered.contains(entry) {
            ordered.push(entry);
        }
    }
    ordered
}

/// A file dialog pre-filtered to the media the engine can play, with the
/// everyday formats leading each filter.
pub fn media_file_dialog(title: &str) -> rfd::FileDialog {
    const PREFERRED: &[&str] = &[
        "mp4", "mkv", "m4v", "mov", "webm", "avi", "flv", "wmv", "asf", "mpg", "mpeg", "m2ts",
        "mts", "ts", "vob", "ogv", "3gp", "3g2", "rm", "rmvb", "divx", "mxf", "nut", "gif",
    ];
    let supported = formats::media_extensions();
    let mut ordered: Vec<&str> = Vec::with_capacity(supported.len());
    for extension in PREFERRED {
        if supported
            .binary_search_by(|candidate| candidate.as_str().cmp(*extension))
            .is_ok()
        {
            ordered.push(extension);
        }
    }
    for extension in supported {
        if !PREFERRED.contains(&extension.as_str()) {
            ordered.push(extension.as_str());
        }
    }
    let mut video_list: Vec<&str> = Vec::new();
    let mut audio: Vec<&str> = Vec::new();
    let mut images: Vec<&str> = Vec::new();
    for extension in &ordered {
        if formats::is_audio_extension(extension) {
            audio.push(extension);
        } else if formats::is_image_extension(extension) {
            images.push(extension);
        } else {
            video_list.push(extension);
        }
    }
    let video_list = lead_common(&video_list, formats::COMMON_VIDEO_EXTENSIONS);
    let audio = lead_common(&audio, formats::COMMON_AUDIO_EXTENSIONS);
    let images = lead_common(&images, formats::COMMON_IMAGE_EXTENSIONS);

    let mut dialog = rfd::FileDialog::new().set_title(title);
    dialog = dialog.add_filter("All Media", &ordered);
    for (name, list) in [("Video", video_list), ("Audio", audio), ("Photos", images)] {
        if !list.is_empty() {
            dialog = dialog.add_filter(name, &list);
        }
    }
    dialog.add_filter("All Files", &["*"])
}

/// Opens the file picker and plays the picked file. The dialog runs on its
/// own thread so the UI keeps drawing.
pub fn pick_media(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        if let Some(path) = crate::dialogs::pick_file(media_file_dialog("Open media")) {
            let _ = open_source(&shared, &path.to_string_lossy());
        }
    });
}

// ----- background pumps -----

fn publish_kind(shared: &Shared, kind: MediaKind) {
    let changed = shared
        .kind
        .lock()
        .map(|mut current| {
            let changed = *current != kind;
            *current = kind;
            changed
        })
        .unwrap_or(false);
    if changed {
        if kind == MediaKind::Audio {
            let _ = shared.slot.take();
            shared.video.clear(&|| shared.wake());
        }
        shared.wake();
    }
}

/// The demuxer finished probing `info`: the source is really loaded. The
/// kind chosen in `open_source` was an extension guess that cannot see the
/// container's actual streams, so re-classify from the fresh probe and
/// correct the UI when it differs. The first probe of each source also
/// announces the load and applies remembered track choices.
fn on_source_probed(shared: &Shared, info: &MediaInfo) {
    // Match and publish under the same source lock as the loader. Remote
    // event URIs are sanitized (no query), so compare against the session.
    let Ok(current) = shared.source.lock() else { return };
    if !crate::playback::matches_current(shared, &info.source_uri) {
        // A newer load is already in flight; this probe is stale.
        return;
    }
    if let Ok(mut subtitles) = shared.subtitles.lock() {
        (subtitles.video_width, subtitles.video_height) = info.video.as_ref()
            .map_or((0, 0), |video| (video.width, video.height));
    }
    let kind = formats::classify(&info.source_uri, Some(info));
    if let Ok(mut last) = shared.last_probed_kind.lock() {
        *last = kind;
    }
    let first_probe = shared
        .probed_source
        .lock()
        .map(|mut probed| {
            let first = *probed != info.source_uri;
            if first {
                *probed = info.source_uri.clone();
            }
            first
        })
        .unwrap_or(false);
    // The seek bar can use the duration as soon as this probe is accepted.
    // Later track probes must not reset the current position.
    if first_probe && let Ok(mut time) = shared.time.lock() {
        *time = PlayerTime {
            position: 0.0,
            duration: info.duration_micros.unwrap_or(0).max(0) as f64 / 1_000_000.0,
        };
    }
    publish_kind(shared, kind);
    drop(current);
    shared.time_wake.wake();
    if first_probe {
        // Decode from the original packets as soon as the probe confirms a
        // simple video. Resumes, offset streams and track choices still seek.
        if shared.prime_on_probe.swap(false, Ordering::AcqRel)
            && kind == MediaKind::Video
            && info.duration_micros.is_some_and(|us| us >= 2_000_000)
            && starts_at_zero(info, &info.source_uri)
            && shared.library.resume_seconds(&info.source_uri).is_none()
            && let Ok(runtime) = shared.runtime.lock()
            && runtime.playback_state() == PlaybackState::Loading
            && crate::playback::matches_current(shared, &info.source_uri)
        {
            // The normal play command still works when no prime is available.
            let _ = runtime.prime_video();
        }
        crate::playback::on_first_probe(shared);
        let title = crate::playback::current_title(shared)
            .unwrap_or_else(|| crate::library::file_name(&info.source_uri));
        shared.notify(
            match kind {
                MediaKind::Video => "Video loaded",
                MediaKind::Audio => "Audio loaded",
                MediaKind::Image => "Image loaded",
            },
            Some(title),
        );
        // Track inference applies to every probed video source: saved
        // profiles match by track signature, so Jellyfin items get the same
        // audio/subtitle auto-selection as local files.
        if kind == MediaKind::Video {
            apply_inferred_tracks(shared, &info.source_uri);
        }
    }
}

/// Subscribe before submitting the first file so a fast probe cannot be lost.
pub fn spawn_media_event_pump(shared: Arc<Shared>) {
    let events = match shared.runtime.lock() {
        Ok(runtime) => runtime.subscribe(),
        Err(_) => {
            eprintln!("Could not subscribe to media engine events: state lock poisoned");
            return;
        }
    };

    // The runtime also owns a sender. Holding it through this receive
    // loop would keep a closed player and its device resources alive.
    let weak = Arc::downgrade(&shared);
    std::thread::spawn(move || {
        while let Ok(event) = events.recv() {
            let Some(shared) = weak.upgrade() else { return };
            if shared.sequence.active() { continue; }
            match event {
                PlaybackEvent::LoadFailed { source, message } => {
                    if crate::playback::on_load_failed(&shared, &source) {
                        continue;
                    }
                    let title = crate::playback::current_title(&shared)
                        .unwrap_or_else(|| crate::library::file_name(&source));
                    shared.toast(
                        ToastIcon::Warning,
                        format!("Could not open {title}"),
                        Some(message),
                    );
                    // The demuxer never opened the file, so the player still
                    // shows the previous source; the provisional kind
                    // `open_source` announced for the failed file would now
                    // describe nothing on screen. Restore the kind of the
                    // last source that actually probed.
                    if crate::playback::matches_current(&shared, &source) {
                        let kind = shared
                            .last_probed_kind
                            .lock()
                            .map(|kind| *kind)
                            .unwrap_or(MediaKind::Video);
                        publish_kind(&shared, kind);
                    }
                }
                PlaybackEvent::WorkerError { worker, message } => {
                    shared.set_error(Some(format!("Media {worker} failed: {message}")));
                }
                PlaybackEvent::SourceInfo(info) => on_source_probed(&shared, &info),
                // Keep the current cue even when hidden. Turning subtitles
                // back on in the middle of a cue must be immediate.
                PlaybackEvent::SubtitleCue(cue) => set_cue(&shared, Some(Arc::new(cue))),
                PlaybackEvent::SubtitleCleared => set_cue(&shared, None),
                PlaybackEvent::StateChanged { to, .. } => {
                    if to == PlaybackState::Seeking || to == PlaybackState::Loading {
                        shared.demux_eof.store(false, Ordering::Release);
                    }
                    // A flush leaves the user's transport intent unchanged.
                    if to == PlaybackState::Seeking {
                        continue;
                    }
                    let playing = to == PlaybackState::Playing;
                    shared.playing.store(playing, Ordering::Release);
                    if playing {
                        shared.set_error(None);
                    }
                    if playing || to == PlaybackState::Paused {
                        crate::playback::on_state_changed(&shared, playing);
                    }
                    shared.wake();
                }
                PlaybackEvent::Ended => {
                    // Ended only means the demuxer hit EOF; queued media
                    // keeps playing, so the time pump pauses once the clock
                    // stops.
                    shared.demux_eof.store(true, Ordering::Release);
                }
                PlaybackEvent::Buffering { buffering } => {
                    shared.buffering.store(buffering, Ordering::Release);
                }
                _ => {}
            }
        }
    });
}

fn set_cue(shared: &Shared, cue: Option<Arc<media_playback_engine::events::SubtitleCue>>) {
    if let Ok(mut subtitles) = shared.subtitles.lock() {
        subtitles.active = cue;
    }
    if shared.subtitles_enabled.load(Ordering::Acquire) {
        shared.wake();
    }
}

fn spawn_time_pump(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        let mut last_position = -1.0_f64;
        let mut still_ticks = 0;
        let mut delay = Duration::from_millis(250);
        let mut buffering_ticks = 0;
        let mut warned_about_output = false;
        loop {
            let idle = shared.sequence.active()
                || shared.source.lock().is_ok_and(|source| source.is_empty());
            if !shared.time_wake.wait((!idle).then_some(delay)) {
                return;
            }
            delay = Duration::from_millis(250);
            if shared.sequence.active() { continue; }
            let mut advance_from = None;
            let mut finished = false;
            let mut finished_position = 0.0;
            let mut progress = None;
            let time_changed = {
                // A seek holds the lock while it flushes; skip that tick.
                let Ok(runtime) = shared.runtime.try_lock() else {
                    continue;
                };
                // Until the fresh probe lands, `media_info` still describes
                // the previous file � its duration must not flash on the new
                // source's timeline. Remote event URIs are sanitized.
                let current = crate::playback::current_event_uri(&shared);
                let probe = runtime.media_info().filter(|info| info.source_uri == current);
                // Photon can detect a stalled device only after the first
                // samples arrive. Warn once and leave silent files alone.
                if !warned_about_output
                    && probe.as_ref().is_some_and(|info| info.audio.is_some())
                    && shared.monitor.try_lock().is_ok_and(|monitor| monitor.sample_rate() == 0)
                {
                    warned_about_output = true;
                    shared.toast(
                        ToastIcon::Warning,
                        "Audio output unavailable",
                        Some("Check your sound device and restart Era to try again.".into()),
                    );
                }
                let time = probe.as_ref().map(|info| PlayerTime {
                    position: runtime.position().as_micros() as f64 / 1_000_000.0,
                    duration: info.duration_micros.unwrap_or(0) as f64 / 1_000_000.0,
                });
                // Persisting progress can involve a network-mounted home
                // directory. Carry the source with the time and release the
                // engine before doing any reporting or filesystem work.
                if let Some(time) = time {
                    progress = Some((current.clone(), time, runtime.playback_state() == PlaybackState::Playing));
                }
                // After demuxer EOF, a clock that stops advancing means
                // playback has drained to the end.
                if let Some(time) = &time {
                    if (time.position - last_position).abs() < 0.001 {
                        still_ticks += 1;
                    } else {
                        still_ticks = 0;
                    }
                    last_position = time.position;
                    if time.duration > time.position && time.duration - time.position < 1.0
                        && runtime.playback_state() == PlaybackState::Playing
                    {
                        let speed = shared.settings.get().playback_speed.clamp(0.25, 4.0);
                        let remaining = (time.duration - time.position) / f64::from(speed);
                        delay = Duration::from_secs_f64(remaining.clamp(0.008, 0.25));
                    }
                    if shared.demux_eof.load(Ordering::Acquire)
                        && (still_ticks >= 3
                            || (time.duration > 0.0 && time.position >= time.duration))
                        && runtime.playback_state() == PlaybackState::Playing
                        && shared.current_kind() != MediaKind::Image
                    {
                        shared.demux_eof.store(false, Ordering::Release);
                        still_ticks = 0;
                        if shared.looping.load(Ordering::Acquire) {
                            match rewind(&shared, &runtime) {
                                Ok(()) => continue,
                                Err(error) => shared.set_error(Some(error)),
                            }
                        } else if shared.settings.get().autoplay {
                            advance_from = Some(current);
                        }
                        shared.finished.store(true, Ordering::Release);
                        let _ = runtime.pause();
                        finished = true;
                        finished_position = time.position;
                    }
                }
                // Publish before releasing the runtime lock. Otherwise a
                // new file can publish its duration and be overwritten here.
                if let Some(time) = time
                    && let Ok(mut slot) = shared.time.lock()
                    && *slot != time
                {
                    *slot = time;
                    true
                } else {
                    false
                }
            };
            if let Some((uri, time, playing)) = progress {
                crate::playback::on_time_tick(&shared, &uri, time.position, time.duration, playing);
            }
            if shared.buffering.load(Ordering::Acquire) && !finished {
                buffering_ticks += 1;
                // 11 seconds of a stalled remote stream: move to the next
                // server-provided candidate (for example HLS after direct).
                if buffering_ticks >= 44 {
                    buffering_ticks = 0;
                    shared.buffering.store(false, Ordering::Release);
                    crate::playback::fallback_on_stall(&shared);
                }
            } else {
                buffering_ticks = 0;
            }
            if finished {
                crate::playback::on_finished(&shared, finished_position);
                if shared.settings.get().autoplay
                    && shared.current_kind() != MediaKind::Image
                    && !crate::playback::is_custom(&shared)
                {
                    // Automatic advance is silent at the end of the folder.
                    // Only an explicit Next command should report a missing
                    // neighbour. Jellyfin queues keep their episode notices.
                    let next = advance_from.as_ref().and_then(|_| {
                        shared.playlist.lock().ok()?.neighbour(1)
                    });
                    if let (Some(source), Some(next)) = (advance_from, next)
                        && shared.finished.load(Ordering::Acquire)
                        && shared.current_source() == source
                        && !shared.looping.load(Ordering::Acquire)
                    {
                        if let Err(error) = open_source(&shared, &next) {
                            shared.set_error(Some(error));
                        }
                    } else if crate::playback::is_jellyfin(&shared) {
                        advance_playlist(shared.clone(), 1);
                    }
                }
            }
            if time_changed {
                shared.wake();
            }
        }
    });
}
/// Decodes scrubber-hover thumbnails off the UI thread. One thumbnailer per
/// source; frames are memoized in buckets by the thumbnailer itself.
fn spawn_preview_worker(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        let mut thumbnailer: Option<(String, crate::thumbnail::Thumbnailer)> = None;
        while let Some((source, seconds)) = shared.preview.wait_for_request() {
            // Remote streams carry transport options/auth that the local
            // thumbnailer cannot reproduce; scrub previews stay local-only.
            if !Path::new(&source).is_file() {
                thumbnailer = None;
                continue;
            }
            let stale = thumbnailer
                .as_ref()
                .map(|(cached, _)| cached != &source)
                .unwrap_or(true);
            if stale {
                thumbnailer = crate::thumbnail::Thumbnailer::open(&source)
                    .ok()
                    .map(|t| (source.clone(), t));
            }
            let Some((_, thumbnailer)) = thumbnailer.as_mut() else {
                continue;
            };
            if let Ok(frame) = thumbnailer.frame_at(seconds) {
                shared.preview.publish(
                    &source,
                    crate::state::PreviewFrame {
                        seconds,
                        rgba: Arc::new(frame.rgba),
                        width: frame.width,
                        height: frame.height,
                    },
                    &|| shared.wake(),
                );
            }
        }
    });
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use std::time::Instant;

    #[track_caller]
    fn wait_until(condition: impl Fn() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < Duration::from_secs(5), "Transport timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn shutdown_releases_parked_workers_and_their_player() {
        let shared = Arc::new(Shared::new(None));
        shared
            .settings
            .update(|value| value.metadata.enabled = false);
        let held = Arc::downgrade(&shared);
        spawn_media_event_pump(shared.clone());
        spawn_time_pump(shared.clone());
        spawn_preview_worker(shared.clone());
        video::spawn_convert_thread(shared.clone());
        crate::media_library::spawn_metadata_worker(shared.clone());
        crate::metadata::spawn_online_metadata_worker(shared.clone());
        shutdown(&shared);
        drop(shared);
        wait_until(|| held.upgrade().is_none());
    }

    #[test]
    #[ignore = "Requires the FFmpeg command-line tool"]
    fn subtitle_events_follow_track_switches_and_seeks() {
        let folder = std::env::temp_dir().join(format!("era-subtitles-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for track in ["first", "second"] {
            std::fs::write(
                folder.join(format!("{track}.srt")),
                format!("1\n00:00:00,100 --> 00:00:03,000\n{track}\n\n"),
            )
            .unwrap();
        }
        assert!(
            std::process::Command::new("ffmpeg")
                .current_dir(&folder)
                .args([
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=black:size=320x180:rate=24:duration=6",
                    "-i",
                    "first.srt",
                    "-i",
                    "second.srt",
                    "-map",
                    "0:v",
                    "-map",
                    "1:s",
                    "-map",
                    "2:s",
                    "-c:v",
                    "mpeg4",
                    "-c:s",
                    "srt",
                    "tracks.mkv",
                ])
                .status()
                .unwrap()
                .success()
        );

        let shared = Arc::new(Shared::new(None));
        spawn_media_event_pump(shared.clone());
        spawn_time_pump(shared.clone());
        let caption = || shared.subtitles.lock().unwrap().active.clone();
        let showing = |text: &str| caption().is_some_and(|cue| cue.text.trim() == text);
        open_source(&shared, folder.join("tracks.mkv").to_str().unwrap()).unwrap();
        // Hide only the overlay. The current cue should be ready on enable.
        wait_until(|| showing("first"));
        wait_until(|| shared.time.lock().unwrap().position > 0.0);
        let state = shared.subtitles.lock().unwrap().clone();
        assert_eq!((state.video_width, state.video_height), (320, 180));
        select_subtitle_track(&shared, 2).unwrap();
        wait_until(|| showing("second"));
        seek_media(&shared, 4.0).unwrap();
        wait_until(|| caption().is_none());
        seek_media(&shared, 0.0).unwrap();
        wait_until(|| showing("second"));
        shutdown(&shared);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    #[ignore = "Requires ERA_BENCH_VIDEO and FFmpeg"]
    fn autoplay_stops_at_the_last_file_and_replay_stays_there() {
        let fixture = std::env::var("ERA_BENCH_VIDEO").unwrap();
        let folder = std::env::temp_dir().join(format!("era-playlist-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let first = folder.join("episode1.mp4");
        let second = folder.join("episode2.mp4");
        std::fs::copy(&fixture, &first).unwrap();
        std::fs::copy(&fixture, &second).unwrap();
        let shared = Arc::new(Shared::new(None));
        spawn_media_event_pump(shared.clone());
        spawn_time_pump(shared.clone());
        video::spawn_convert_thread(shared.clone());
        open_source(&shared, first.to_str().unwrap()).unwrap();
        wait_until(|| shared.time.lock().unwrap().duration > 1.0);
        let end = shared.time.lock().unwrap().duration;
        seek_media(&shared, end - 0.35).unwrap();
        wait_until(|| shared.current_source() == second.to_string_lossy()
            && shared.playing.load(Ordering::Acquire));
        seek_media(&shared, end - 0.35).unwrap();
        wait_until(|| shared.finished.load(Ordering::Acquire));
        assert!(shared.take_toasts().iter().all(|toast| toast.title != "No next file"));
        toggle_playback(&shared).unwrap();
        wait_until(|| shared.runtime.lock().unwrap().position().as_micros() < 1_000_000);
        assert_eq!(shared.current_source(), second.to_string_lossy());
        shutdown(&shared);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    #[ignore = "Requires ERA_BENCH_VIDEO and FFmpeg"]
    fn loop_overrides_autoplay_then_play_rewinds() {
        let source = std::env::var("ERA_BENCH_VIDEO").unwrap();
        let shared = Arc::new(Shared::new(None));
        assert!(shared.settings.get().autoplay);
        assert!(!shared.looping.load(Ordering::Acquire));
        spawn_media_event_pump(shared.clone());
        spawn_time_pump(shared.clone());
        video::spawn_convert_thread(shared.clone());
        open_source(&shared, &source).unwrap();
        wait_until(|| shared.time.lock().unwrap().duration > 1.0);
        let end = shared.time.lock().unwrap().duration;
        let position = || shared.runtime.lock().unwrap().position().as_micros();
        shared.looping.store(true, Ordering::Release);
        seek_media(&shared, end - 0.4).unwrap();
        wait_until(|| position() < 1_000_000);
        assert_eq!(shared.current_source(), source);
        assert!(shared.playing.load(Ordering::Acquire));
        shared.looping.store(false, Ordering::Release);
        set_autoplay(&shared, false);
        seek_media(&shared, end - 0.4).unwrap();
        wait_until(|| shared.finished.load(Ordering::Acquire));
        toggle_playback(&shared).unwrap();
        wait_until(|| position() < 1_000_000 && shared.playing.load(Ordering::Acquire));
        assert_eq!(shared.current_source(), source);
        toggle_playback(&shared).unwrap();
        seek_media(&shared, end).unwrap();
        toggle_playback(&shared).unwrap();
        wait_until(|| position() < 1_000_000 && shared.playing.load(Ordering::Acquire));
        assert_eq!(shared.current_source(), source);
        shutdown(&shared);
    }
}
