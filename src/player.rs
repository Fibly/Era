//! Media engine wiring and every playback operation.
//!
//! These are the old Tauri commands, turned into plain functions over
//! [`Shared`]. The engine itself is untouched: it decodes, schedules
//! subtitles and publishes events; this module copies the interesting bits
//! into shared state and wakes the UI.

use crate::sequence::Command;
use crate::formats::{self, MediaKind};
use crate::library::{Profile, TrackSig};
use crate::state::{Cue, CueBitmap, PlayerTime, Shared, ToastIcon};
use crate::{audio_meter, updates, video};
use media_playback_engine::{
    audio::CpalAudioOutputConfig,
    core::{MediaTime, StreamKind},
    demuxer::{MediaSource, StreamSelection},
    engine::{EngineBuilder, EngineRuntime, PipelineBackends, PlaybackState},
    events::{MediaInfo, PlaybackEvent},
    renderer::{LatestFrameRenderer, LatestFrameSlot},
};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowRect, SetWindowLongPtrW, SetWindowPos, ShowWindow, SW_MAXIMIZE,
        SW_MINIMIZE, SW_RESTORE, GWL_STYLE, SWP_FRAMECHANGED, SWP_NOZORDER, WS_OVERLAPPEDWINDOW,
        WS_VISIBLE,
    },
};

/// The engine plus the frame slot the conversion thread reads.
pub struct EngineWiring {
    pub runtime: EngineRuntime,
    pub slot: LatestFrameSlot,
    pub frame_wake: Arc<video::FrameWake>,
}

/// Builds the media engine. Audio output is best-effort: without a working
/// endpoint the player falls back to silent playback.
pub fn build_engine() -> EngineWiring {
    let frame_wake = Arc::new(video::FrameWake::default());
    let slot = LatestFrameSlot::new();
    let wake_signal = frame_wake.clone();
    let renderer = Box::new(LatestFrameRenderer::with_slot(slot.clone(), move || {
        wake_signal.wake()
    }));
    let runtime = match EngineBuilder::new()
        .with_renderer(renderer)
        .with_ffmpeg_cpal_audio_output(CpalAudioOutputConfig::default())
        .build()
    {
        Ok(runtime) => runtime,
        Err(audio_error) => {
            eprintln!(
                "Audio output unavailable; falling back to silent playback: {audio_error}"
            );
            let slot = LatestFrameSlot::new();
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
    EngineWiring { runtime, slot, frame_wake }
}

/// Overlap the engine's orderly shutdown with the window and GPU teardown.
/// Both the caption button and Alt+F4 can initiate this, but only once.
pub fn begin_shutdown(shared: &Arc<Shared>) {
    // Stop accepting file handoffs before the window disappears. The GPU
    // driver can take hundreds of milliseconds to release a swapchain.
    if let Some(watcher) = shared.watcher.lock().ok().and_then(|mut slot| slot.take()) {
        watcher.stop();
    }
    let hwnd = shared.hwnd();
    if hwnd != 0 {
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        unsafe {
            let _ = ShowWindow(HWND(hwnd as *mut _), SW_HIDE);
        }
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
    shared.sequence.stop();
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
    spawn_subtitle_pump(shared.clone());
    spawn_preview_worker(shared.clone());
    crate::media_library::spawn_metadata_worker(shared.clone());
    audio_meter::start_monitor(shared.clone());
    updates::spawn_startup_check(shared);
}

// ----- loading -----

fn load_source(shared: &Shared, source: &str) -> Result<(), String> {
    if source.trim().is_empty() {
        return Err("Choose a media source first.".to_string());
    }
    let source_lower = source.to_ascii_lowercase();
    if !source_lower.starts_with("http://") && !source_lower.starts_with("https://") {
        if !Path::new(source).is_file() {
            return Err(format!("Media file does not exist: {source}"));
        }
    }
    // The mov demuxer opens HEIF containers, but this build cannot assemble a
    // tiled HEIC image: the engine would render one 512x512 grid tile of the
    // photo instead of the picture. Refuse it honestly instead.
    if matches!(formats::extension(source).as_deref(), Some("heic") | Some("heif")) {
        return Err(
            "HEIC images are not supported by this build; convert the photo to JPG or PNG."
                .to_string(),
        );
    }
    shared.sequence.stop();
    let runtime = shared.runtime.lock().map_err(|_| "Media engine state is unavailable.")?;
    // Publish the source before the probe handler can inspect it, even if
    // the demuxer finishes while the load command is returning.
    let mut current = shared.source.lock().map_err(|_| "Media source is unavailable.")?;
    runtime.load(MediaSource::new(source.to_owned()))
        .map_err(|error| format!("Could not load the media source: {error}"))?;
    shared.finished.store(false, Ordering::Release);
    shared.demux_eof.store(false, Ordering::Release);
    if let Ok(mut probed) = shared.probed_source.lock() {
        probed.clear();
    }
    // Install the provisional kind under the same lock as the source. A
    // fast SourceInfo received during window initialization must win.
    let kind = formats::classify(source, None);
    if let Ok(mut provisional) = shared.kind.lock() {
        *provisional = kind;
    }
    if kind == MediaKind::Audio {
        shared.slot.take();
        shared.video.clear(&|| shared.wake());
    }
    *current = source.to_owned();
    Ok(())
}

/// Loads `source`, applies the saved playback settings, and starts playing.
/// The probe of the new source lands later as a `SourceInfo` event, which
/// announces the load, finalizes the media kind and applies remembered tracks.
pub fn open_source(shared: &Arc<Shared>, source: &str) -> Result<(), String> {
    open_when_ready(shared, source, None)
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
    if formats::extension(source).as_deref() == Some("exr") && Path::new(source).is_file() {
        if let Some(ready) = window && ready.recv().is_err() {
            return Ok(());
        }
        crate::sequence::open(shared, Path::new(source), false);
        return Ok(());
    }
    let switch = shared.sequence.switching.lock().map_err(|_| "Cannot switch source")?;
    let settings = shared.settings.get();
    // Only an initial local file can have a window still waiting for graphics.
    let prime = window.is_some() && Path::new(source).is_file();
    shared.prime_on_probe.store(prime, Ordering::Release);
    // Load failures — an unsupported format, a missing file — surface as a
    // notification instead of the controller's error strip, so a bad file
    // never reads as a broken player.
    if let Err(error) = load_source(shared, source) {
        shared.toast(
            ToastIcon::Warning,
            format!("Could not open {}", crate::library::file_name(source)),
            Some(error),
        );
        return Ok(());
    }
    let startup = window.is_some();
    if let Some(ready) = window && ready.recv().is_err() {
        return Ok(());
    }
    let kind = shared.current_kind();
    shared.wake();
    {
        let runtime = shared
            .runtime
            .lock()
            .map_err(|_| "Media engine state is unavailable.".to_string())?;
        runtime
            .set_volume(settings.volume)
            .map_err(|error| format!("Could not change volume: {error}"))?;
        runtime
            .set_muted(false)
            .map_err(|error| format!("Could not change mute state: {error}"))?;
        runtime
            .play()
            .map_err(|error| format!("Could not start playback: {error}"))?;
        runtime
            .set_playback_rate(settings.playback_speed)
            .map_err(|error| format!("Could not change playback speed: {error}"))?;
        // Never flush away a still image's only frame. Keep the usual
        // seek for resume, source switches and incomplete startup probes.
        if kind != MediaKind::Image {
            let resume = shared.library.resume_seconds(source);
            let keep_first_frame = startup
                && resume.is_none()
                && shared.probed_source.lock().is_ok_and(|path| *path == source)
                && runtime.media_info().is_some_and(|info| starts_at_zero(&info, source));
            if !keep_first_frame {
                let seconds = resume.unwrap_or(0.0).max(0.0);
                let target = MediaTime::from_micros((seconds * 1_000_000.0) as i64);
                runtime.seek(target, true)
                    .map_err(|error| format!("Could not seek: {error}"))?;
            }
            if let Some(resume) = resume {
                shared.notify("Resumed", Some(crate::ui::format_time(resume)));
            }
        }
    }
    shared.set_error(None);
    shared.wake();
    // Playback is underway before we enumerate and sort adjacent files.
    if let Ok(mut playlist) = shared.playlist.lock() && shared.current_source() == source {
        playlist.focus(source);
    }
    shared.wake();
    drop(switch);
    Ok(())
}

/// Opens the video `delta` places away in the folder playlist, off-thread.
pub fn advance_playlist(shared: Arc<Shared>, delta: i64) {
    if shared.sequence.multiframe() && shared.sequence.send(Command::Step(delta)) {
        return;
    }
    std::thread::spawn(move || {
        let target = shared
            .playlist
            .lock()
            .ok()
            .and_then(|playlist| playlist.neighbour(delta));
        match target {
            Some(path) => {
                if let Err(error) = open_source(&shared, &path) {
                    shared.set_error(Some(error));
                }
            }
            None => shared.notify(
                if delta > 0 { "No next file" } else { "No previous file" },
                None,
            ),
        }
    });
}

pub fn play_playlist_item(shared: &Arc<Shared>, index: usize) -> Result<(), String> {
    let target = shared
        .playlist
        .lock()
        .map_err(|_| "The playlist is unavailable.".to_string())?
        .at(index);
    match target {
        Some(path) => open_source(shared, &path),
        None => Err("That playlist entry no longer exists.".to_string()),
    }
}

// ----- transport -----

pub fn toggle_playback(shared: &Shared) -> Result<(), String> {
    if shared.sequence.send(Command::Toggle) { return Ok(()); }
    let runtime = shared
        .runtime
        .lock()
        .map_err(|_| "Media engine state is unavailable.".to_string())?;
    let paused_at_end = runtime.playback_state() == PlaybackState::Paused
        && runtime.media_info().and_then(|info| info.duration_micros)
            .is_some_and(|end| end > 0 && runtime.position().as_micros() >= end);
    if paused_at_end || shared.finished.load(Ordering::Acquire) {
        rewind(shared, &runtime)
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

pub fn seek_media(shared: &Shared, seconds: f64) -> Result<(), String> {
    if shared.sequence.send(Command::Seek(seconds)) { return Ok(()); }
    let micros = (seconds * 1_000_000.0).round() as i64;
    if micros < 0 {
        return Err("Seek position cannot be negative.".to_string());
    }
    let runtime = shared
        .runtime
        .lock()
        .map_err(|_| "Media engine state is unavailable.".to_string())?;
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
pub fn seek_relative(shared: &Shared, delta_micros: i64, frames: Option<i64>) -> Result<(), String> {
    let command = frames.map_or(Command::Relative(delta_micros as f64 / 1_000_000.0), Command::Step);
    if shared.sequence.send(command) { return Ok(()); }
    let runtime = shared
        .runtime
        .lock()
        .map_err(|_| "Media engine state is unavailable.".to_string())?;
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
    let mut target = runtime.position().as_micros() + delta;
    if let Some(duration) = info.duration_micros {
        target = target.min(duration);
    }
    runtime
        .seek(MediaTime::from_micros(target.max(0)), playing)
        .map_err(|error| format!("Could not seek: {error}"))
}

pub fn set_muted(shared: &Shared, muted: bool) -> Result<(), String> {
    shared
        .runtime
        .lock()
        .map_err(|_| "Media engine state is unavailable.".to_string())?
        .set_muted(muted)
        .map_err(|error| format!("Could not change mute state: {error}"))
}

pub fn set_volume(shared: &Shared, volume: f32, persist: bool) -> Result<(), String> {
    if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
        return Err("Volume must be between 0 and 1.".to_string());
    }
    if persist {
        shared.settings.update(|settings| settings.volume = volume);
        shared.bump_settings();
    }
    shared
        .runtime
        .lock()
        .map_err(|_| "Media engine state is unavailable.".to_string())?
        .set_volume(volume)
        .map_err(|error| format!("Could not change volume: {error}"))
}

pub fn set_playback_speed(shared: &Shared, rate: f32) -> Result<(), String> {
    if !rate.is_finite() || !(0.25..=4.0).contains(&rate) {
        return Err("Speed must be between 0.25x and 4x.".to_string());
    }
    let changed = (shared.settings.get().playback_speed - rate).abs() > 0.001;
    shared.settings.update(|settings| settings.playback_speed = rate);
    shared.bump_settings();
    shared
        .runtime
        .lock()
        .map_err(|_| "Media engine state is unavailable.".to_string())?
        .set_playback_rate(rate)
        .map_err(|error| format!("Could not change playback speed: {error}"))?;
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

pub struct TrackList {
    pub audio: Vec<TrackEntry>,
    pub subtitles: Vec<TrackEntry>,
}

/// The audio and subtitle tracks of the current source, with the active ones
/// marked.
pub fn track_list(shared: &Shared) -> TrackList {
    let kind = shared.current_kind();
    let subtitles_enabled =
        shared.subtitles_enabled.load(Ordering::Acquire) && kind == MediaKind::Video;
    let mut list = TrackList { audio: Vec::new(), subtitles: Vec::new() };
    let Ok(runtime) = shared.runtime.lock() else {
        return list;
    };
    let Some(info) = runtime.media_info() else {
        return list;
    };
    let selection = runtime.stream_selection().unwrap_or_default();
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
    list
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
    let hwnd = shared.hwnd();
    if hwnd == 0 {
        return Ok(());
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
    shared.wake();
    Ok(())
}

pub fn exit_fullscreen(shared: &Shared) {
    if crate::window_frame::fullscreen_layout() {
        let _ = toggle_fullscreen(shared);
    }
}

// ----- window chrome -----

/// The corner preference last applied, as a `DWM_WINDOW_CORNER_PREFERENCE`
/// raw value, or -1 before the first frame.
static CORNER_PREF: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Applies the Windows 11 window look: rounded corners, and a dark system
/// menu when the app is dark. Called once, when the window is created.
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
static LAST_CORNER_APPLY: Mutex<u128> = Mutex::new(0);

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
        now - *last < 2_000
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
pub fn is_window_active(shared: &Shared) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let hwnd = shared.hwnd();
    hwnd != 0 && unsafe { GetForegroundWindow() == HWND(hwnd as *mut _) }
}

/// Read the actual window style so external changes are reflected in the pin.
pub fn pinned(shared: &Shared) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, WS_EX_TOPMOST};
    let hwnd = shared.hwnd();
    hwnd != 0 && unsafe { GetWindowLongPtrW(HWND(hwnd as *mut _), GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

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

pub fn minimize_window(shared: &Shared) {
    let hwnd = shared.hwnd();
    if hwnd != 0 {
        unsafe {
            let _ = ShowWindow(HWND(hwnd as *mut _), SW_MINIMIZE);
        }
    }
}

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

pub fn is_zoomed(shared: &Shared) -> bool {
    let hwnd = shared.hwnd();
    hwnd != 0
        && unsafe { windows::Win32::UI::WindowsAndMessaging::IsZoomed(HWND(hwnd as *mut _)) }
            .as_bool()
}

/// Brings the player window to the front when a second launch asks for it.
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
pub fn pick_video(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        if let Some(path) = media_file_dialog("Open media").pick_file() {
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
    // Match and publish under the same source lock as load_source.
    let Ok(current) = shared.source.lock() else { return };
    if *current != info.source_uri {
        // A newer load is already in flight; this probe is stale.
        return;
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
            && shared.current_source() == info.source_uri
        {
            // The normal play command still works when no prime is available.
            let _ = runtime.prime_video();
        }
        shared.notify(
            match kind {
                MediaKind::Video => "Video loaded",
                MediaKind::Audio => "Audio loaded",
                MediaKind::Image => "Image loaded",
            },
            Some(crate::library::file_name(&info.source_uri)),
        );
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

    std::thread::spawn(move || {
        while let Ok(event) = events.recv() {
            if shared.sequence.active() { continue; }
            match event {
                PlaybackEvent::LoadFailed { source, message } => {
                    shared.toast(
                        ToastIcon::Warning,
                        format!("Could not open {}", crate::library::file_name(&source)),
                        Some(message),
                    );
                    // The demuxer never opened the file, so the player still
                    // shows the previous source; the provisional kind
                    // `open_source` announced for the failed file would now
                    // describe nothing on screen. Restore the kind of the
                    // last source that actually probed.
                    if shared
                        .source
                        .lock()
                        .map(|current| *current == source)
                        .unwrap_or(false)
                    {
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
                    shared.wake();
                }
                PlaybackEvent::Ended => {
                    // Ended only means the demuxer hit EOF; queued media
                    // keeps playing, so the time pump pauses once the clock
                    // stops.
                    shared.demux_eof.store(true, Ordering::Release);
                }
                _ => {}
            }
        }
    });
}

fn spawn_time_pump(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        let mut last_position = -1.0_f64;
        let mut still_ticks = 0;
        let mut delay = Duration::from_millis(250);
        loop {
            std::thread::sleep(delay);
            delay = Duration::from_millis(250);
            if shared.sequence.active() { continue; }
            let mut advance_from = None;
            let time_changed = {
                // A seek holds the lock while it flushes; skip that tick.
                let Ok(runtime) = shared.runtime.try_lock() else {
                    continue;
                };
                // Until the fresh probe lands, `media_info` still describes
                // the previous file — its duration must not flash on the new
                // source's timeline.
                let current = shared.current_source();
                let probe = runtime.media_info().filter(|info| info.source_uri == current);
                let time = probe.as_ref().map(|info| PlayerTime {
                    position: runtime.position().as_micros() as f64 / 1_000_000.0,
                    duration: info.duration_micros.unwrap_or(0) as f64 / 1_000_000.0,
                });
                // Registered library videos keep their resume position in the
                // central store; everything else is ignored there.
                if let (Some(info), Some(time)) = (probe.as_ref(), time.as_ref()) {
                    shared.library.record_progress(&info.source_uri, time.position, time.duration);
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
            // Automatic advance is silent at the end of the folder. Only
            // an explicit Next command should report a missing neighbour.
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
            }
            if time_changed {
                shared.wake();
            }
        }
    });
}

/// Mirrors the engine's active subtitle cue into shared state on change.
fn spawn_subtitle_pump(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        let mut last_key: Option<(i64, i64, String)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(80));
            if shared.sequence.active() { continue; }
            let payload = {
                let Ok(runtime) = shared.runtime.try_lock() else {
                    continue;
                };
                let cue = if shared.subtitles_enabled.load(Ordering::Acquire)
                    && shared.current_kind() == MediaKind::Video
                {
                    runtime.active_subtitle()
                } else {
                    None
                };
                let key = cue
                    .as_ref()
                    .map(|cue| (cue.start_micros, cue.end_micros, cue.text.clone()));
                if key == last_key {
                    continue;
                }
                last_key = key;
                let (video_width, video_height) = runtime
                    .media_info()
                    .and_then(|info| info.video.map(|video| (video.width, video.height)))
                    .unwrap_or((0, 0));
                cue.map(|cue| Cue {
                    text: cue.text,
                    bitmap: cue.bitmap.map(|bitmap| CueBitmap {
                        rgba: bitmap.rgba,
                        width: bitmap.width,
                        height: bitmap.height,
                        x: bitmap.x,
                        y: bitmap.y,
                    }),
                    video_width,
                    video_height,
                })
            };
            if let Ok(mut slot) = shared.cue.lock() {
                *slot = payload;
            }
            shared.wake();
        }
    });
}

/// Decodes scrubber-hover thumbnails off the UI thread. One thumbnailer per
/// source; frames are memoized in buckets by the thumbnailer itself.
fn spawn_preview_worker(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        let mut thumbnailer: Option<(String, crate::thumbnail::Thumbnailer)> = None;
        while let Some((source, seconds)) = shared.preview.wait_for_request() {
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

    fn wait_until(condition: impl Fn() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < Duration::from_secs(5), "Transport timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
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
