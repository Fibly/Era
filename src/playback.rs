//! Source-aware playback sessions.
//!
//! A session remembers where the current stream came from, its transport
//! headers, fallback candidates, resume position and whether progress should
//! be reported back to Jellyfin. Local files keep the original folder
//! playlist behavior; custom streams and Jellyfin items carry their own queue
//! and never leak credentials into event URIs.

use crate::formats::{self, MediaKind};
use crate::jellyfin::{JellyfinClient, QueueItem};
use crate::library::file_name;
use crate::sources::{StreamKind, is_hls_url, validate_http_url};
use crate::state::{Shared, ToastIcon};
use media_playback_engine::{
    core::MediaTime,
    demuxer::{MediaSource, SourceOptions},
};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

static GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayOrigin {
    Local,
    Custom { source_id: String },
    Jellyfin { source_id: String, item_id: String },
}

#[derive(Clone, Debug)]
pub enum PlayRequest {
    Local { source: String },
    Custom { source_id: String, title: String },
    Jellyfin { source_id: String, item_id: String, title: String },
}

impl PlayRequest {
    pub fn local(source: &str) -> Self {
        Self::Local { source: source.to_string() }
    }

    pub fn custom(source_id: &str, title: &str) -> Self {
        Self::Custom { source_id: source_id.to_string(), title: title.to_string() }
    }

    pub fn jellyfin(source_id: &str, item_id: &str, title: &str) -> Self {
        Self::Jellyfin {
            source_id: source_id.to_string(),
            item_id: item_id.to_string(),
            title: title.to_string(),
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::Local { source } => file_name(source),
            Self::Custom { title, .. } | Self::Jellyfin { title, .. } => title.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlaybackCandidate {
    pub uri: String,
    pub label: String,
    pub use_cache: bool,
    pub headers: Vec<(String, String)>,
    pub user_agent: Option<String>,
    pub insecure_tls: bool,
    pub live: bool,
}

#[derive(Clone, Debug)]
pub struct ProgressTarget {
    pub source_id: String,
    pub item_id: String,
    pub media_source_id: Option<String>,
    pub play_session_id: Option<String>,
    pub direct_play: bool,
}

#[derive(Clone, Debug)]
pub struct PlaybackSession {
    pub generation: u64,
    pub key: String,
    pub title: String,
    pub origin: PlayOrigin,
    pub event_uri: String,
    pub candidates: Vec<PlaybackCandidate>,
    pub candidate_index: usize,
    pub queue: Arc<[QueueItem]>,
    pub queue_index: Option<usize>,
    pub report: Option<ProgressTarget>,
    pub resume: Option<f64>,
    pub live: bool,
    pub started_reported: bool,
    pub last_report_at: Option<Instant>,
    pub last_position: f64,
    pub last_paused: bool,
}

struct Resolved {
    key: String,
    title: String,
    origin: PlayOrigin,
    candidates: Vec<PlaybackCandidate>,
    queue: Vec<QueueItem>,
    queue_index: Option<usize>,
    report: Option<ProgressTarget>,
    resume: Option<f64>,
    live: bool,
}

/// Strips query and fragment from a remote URI, matching the engine's event
/// sanitization. Local paths are returned unchanged.
pub fn event_uri(uri: &str) -> String {
    if is_remote(uri) {
        uri.split(['?', '#']).next().unwrap_or(uri).to_string()
    } else {
        uri.to_string()
    }
}

pub fn is_remote(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn safe_key(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

pub fn matches_current(shared: &Shared, uri: &str) -> bool {
    if let Ok(session) = shared.playback.lock()
        && let Some(session) = session.as_ref()
    {
        return session.event_uri == uri;
    }
    shared.current_source() == uri
}

pub fn current_event_uri(shared: &Shared) -> String {
    if let Ok(session) = shared.playback.lock()
        && let Some(session) = session.as_ref()
    {
        return session.event_uri.clone();
    }
    shared.current_source()
}

pub fn current_title(shared: &Shared) -> Option<String> {
    shared
        .playback
        .lock()
        .ok()
        .and_then(|session| session.as_ref().map(|session| session.title.clone()))
}

/// The quick menu only needs the episode queue, not a copy of every
/// transport candidate and its headers.
pub struct QueueView {
    pub source: String,
    pub items: Arc<[QueueItem]>,
    pub current: Option<usize>,
}

pub fn jellyfin_queue(shared: &Shared) -> Option<QueueView> {
    let session = shared.playback.lock().ok()?;
    let session = session.as_ref()?;
    let PlayOrigin::Jellyfin { source_id, .. } = &session.origin else { return None };
    (!session.queue.is_empty()).then(|| QueueView {
        source: source_id.clone(),
        items: session.queue.clone(),
        current: session.queue_index,
    })
}

pub fn session_snapshot(shared: &Shared) -> Option<PlaybackSession> {
    shared.playback.lock().ok().and_then(|session| session.clone())
}

pub fn is_custom(shared: &Shared) -> bool {
    shared
        .playback
        .lock()
        .ok()
        .and_then(|session| {
            session
                .as_ref()
                .map(|session| matches!(session.origin, PlayOrigin::Custom { .. }))
        })
        .unwrap_or(false)
}

pub fn is_jellyfin(shared: &Shared) -> bool {
    shared
        .playback
        .lock()
        .ok()
        .and_then(|session| {
            session
                .as_ref()
                .map(|session| matches!(session.origin, PlayOrigin::Jellyfin { .. }))
        })
        .unwrap_or(false)
}

fn resolve(shared: &Shared, request: &PlayRequest) -> Result<Resolved, String> {
    match request {
        PlayRequest::Local { source } => {
            if source.trim().is_empty() {
                return Err("Choose a media source first.".to_string());
            }
            let title = file_name(source);
            Ok(Resolved {
                key: source.clone(),
                title,
                origin: PlayOrigin::Local,
                candidates: vec![PlaybackCandidate {
                    uri: source.clone(),
                    label: "local".to_string(),
                    use_cache: false,
                    headers: Vec::new(),
                    user_agent: None,
                    insecure_tls: false,
                    live: false,
                }],
                queue: Vec::new(),
                queue_index: None,
                report: None,
                resume: shared.library.resume_seconds(source),
                live: false,
            })
        }
        PlayRequest::Custom { source_id, title } => {
            let source = shared
                .sources
                .get(source_id)
                .ok_or_else(|| "This stream source no longer exists.".to_string())?;
            let Some(custom) = source.custom() else {
                return Err("This source is not a custom stream.".to_string());
            };
            let url = validate_http_url(&custom.url)?;
            let use_cache = match custom.stream_kind {
                StreamKind::Hls => false,
                StreamKind::Direct => true,
                StreamKind::Auto => !is_hls_url(&url),
            };
            let headers = custom
                .headers
                .iter()
                .filter(|header| header.value.is_valid())
                .map(|header| (header.name.clone(), header.value.expose().to_string()))
                .collect();
            let user_agent = custom
                .user_agent
                .clone()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
            Ok(Resolved {
                key: format!("custom:{}", safe_key(source_id)),
                title: if title.trim().is_empty() { source.name.clone() } else { title.clone() },
                origin: PlayOrigin::Custom { source_id: source_id.clone() },
                candidates: vec![PlaybackCandidate {
                    uri: url,
                    label: "stream".to_string(),
                    use_cache,
                    headers,
                    user_agent,
                    insecure_tls: false,
                    live: false,
                }],
                queue: Vec::new(),
                queue_index: None,
                report: None,
                resume: None,
                live: false,
            })
        }
        PlayRequest::Jellyfin { source_id, item_id, title } => {
            let source = shared
                .sources
                .get(source_id)
                .ok_or_else(|| "This Jellyfin source no longer exists.".to_string())?;
            let Some(jellyfin) = source.jellyfin() else {
                return Err("This source is not a Jellyfin server.".to_string());
            };
            if !jellyfin.has_token() {
                return Err("Sign in to this Jellyfin server again.".to_string());
            }
            let client = JellyfinClient::from_source(jellyfin).map_err(|error| error.to_string())?;
            let mut plan = client.resolve_playback(item_id).map_err(|error| error.to_string())?;
            // PlaybackInfo responses frequently omit UserData for the
            // requesting user, so the server's position alone is not enough.
            // The cached catalog snapshot is what the resume row displays;
            // fall back to it before starting from zero.
            if plan.resume.is_none() {
                plan.resume =
                    snapshot_resume(shared.jellyfin.snapshot(source_id).as_deref(), item_id);
            }
            let auth = client.auth_headers();
            let candidates: Vec<PlaybackCandidate> = plan
                .candidates
                .into_iter()
                .map(|candidate| PlaybackCandidate {
                    uri: candidate.uri,
                    label: candidate.label,
                    use_cache: candidate.use_cache,
                    headers: auth.clone(),
                    user_agent: Some(format!("Era/{}", env!("CARGO_PKG_VERSION"))),
                    insecure_tls: jellyfin.trust_self_signed,
                    live: candidate.live,
                })
                .collect();
            let queue = shared.jellyfin.queue_for(source_id, item_id, title);
            let queue_index = queue.iter().position(|item| &item.item_id == item_id);
            let direct_play = candidates.first().is_some_and(|candidate| candidate.label == "direct");
            let report = ProgressTarget {
                source_id: source_id.clone(),
                item_id: item_id.clone(),
                media_source_id: plan.media_source_id.clone(),
                play_session_id: plan.play_session_id.clone(),
                direct_play,
            };
            let key = format!(
                "jellyfin:{}:{}:{}",
                safe_key(source_id),
                safe_key(item_id),
                safe_key(plan.media_source_id.as_deref().unwrap_or("default"))
            );
            let live = !candidates.is_empty() && candidates.iter().all(|candidate| candidate.live);
            Ok(Resolved {
                key,
                title: if title.trim().is_empty() { source.name.clone() } else { title.clone() },
                origin: PlayOrigin::Jellyfin {
                    source_id: source_id.clone(),
                    item_id: item_id.clone(),
                },
                candidates,
                queue,
                queue_index,
                report: Some(report),
                resume: plan.resume,
                live,
            })
        }
    }
}

/// The saved resume position for `item_id` from a catalog snapshot, used
/// when the server's PlaybackInfo does not carry UserData. Played items and
/// positions under five seconds never resume.
fn snapshot_resume(
    snapshot: Option<&crate::jellyfin::JellyfinSnapshot>,
    item_id: &str,
) -> Option<f64> {
    let snapshot = snapshot?;
    snapshot
        .resume
        .iter()
        .chain(
            snapshot
                .libraries
                .iter()
                .flat_map(|library| library.items.iter()),
        )
        .find(|item| item.id == item_id)
        .filter(|item| !item.user_data.played && item.user_data.position_seconds > 5.0)
        .map(|item| item.user_data.position_seconds)
}

fn stop_previous_report(shared: &Shared, new_generation: u64) {
    let previous = shared.playback.lock().ok().and_then(|slot| slot.clone());
    if let Some(previous) = previous
        && previous.generation != new_generation
        && previous.last_report_at.is_some()
        && let Some(report) = &previous.report
    {
        shared.jellyfin.report_stopped(
            &report.source_id,
            &report.item_id,
            report.media_source_id.as_deref(),
            report.play_session_id.as_deref(),
            previous.last_position,
        );
    }
}

/// Resolves and starts any source: a local file, a custom stream, or a
/// Jellyfin item. Load failures surface as a toast (the player keeps showing
/// the previous picture), matching the original local-file behavior.
pub fn open_request(
    shared: &Arc<Shared>,
    request: PlayRequest,
    window: Option<std::sync::mpsc::Receiver<()>>,
) -> Result<(), String> {
    if let PlayRequest::Local { source } = &request {
        // A supported numbered image opens as an image sequence; a lone EXR
        // keeps its sequence player for color management. Ordinary single
        // images fall through to the normal load path.
        let path = Path::new(source);
        let mut scan = crate::sequence::detect(shared, path);
        if let Some((id, frames)) = scan.as_mut()
            && (frames.len() > 1 || formats::extension(source).as_deref() == Some("exr"))
        {
            if let Some(ready) = window
                && ready.recv().is_err()
            {
                return Ok(());
            }
            crate::sequence::open(shared, path, std::mem::take(frames), *id);
            return Ok(());
        }
        if scan.is_some_and(|(id, _)| shared.sequence.generation() != id) {
            return Ok(());
        }
    }

    let switch = shared.sequence.switching.lock().map_err(|_| "Cannot switch source")?;
    let startup = window.is_some();
    let switch_is_local = matches!(request, PlayRequest::Local { .. });

    let resolved = match resolve(shared, &request) {
        Ok(resolved) => resolved,
        Err(error) => {
            let title = request.title();
            shared.toast(ToastIcon::Warning, format!("Could not open {title}"), Some(error));
            drop(switch);
            return Ok(());
        }
    };

    // Diagnostic honesty: a transcoded (HLS) stream carries only the audio
    // track the server picked and no subtitle streams, so say why track
    // switching is limited for this item.
    if matches!(resolved.origin, PlayOrigin::Jellyfin { .. })
        && resolved
            .candidates
            .first()
            .is_some_and(|candidate| candidate.label != "direct")
    {
        shared.notify(
            "Playing via a transcoded stream",
            Some("The server is transcoding this item; audio and subtitle switching is limited.".to_string()),
        );
    }

    let generation = GENERATION.fetch_add(1, Ordering::AcqRel);
    let first = resolved
        .candidates
        .first()
        .ok_or_else(|| "No playable stream was found.".to_string())?;
    let first_event = event_uri(&first.uri);
    let resume = resolved.resume;
    let session = PlaybackSession {
        generation,
        key: resolved.key,
        title: resolved.title,
        origin: resolved.origin,
        event_uri: first_event,
        candidates: resolved.candidates,
        candidate_index: 0,
        queue: resolved.queue.into(),
        queue_index: resolved.queue_index,
        report: resolved.report,
        resume,
        live: resolved.live,
        started_reported: false,
        last_report_at: None,
        last_position: 0.0,
        last_paused: false,
    };

    stop_previous_report(shared, generation);
    shared.buffering.store(false, Ordering::Release);
    shared.prime_on_probe.store(startup && switch_is_local, Ordering::Release);
    if let Ok(mut slot) = shared.playback.lock() {
        *slot = Some(session.clone());
    }
    let result = start_candidate(shared, &session, window, resume);
    let id = shared.sequence.generation();
    drop(switch);
    if result.is_ok() && switch_is_local && shared.current_source() == session.event_uri {
        crate::library::Playlist::update(shared, &session.event_uri, id);
        shared.wake();
    }
    result
}

fn start_candidate(
    shared: &Arc<Shared>,
    session: &PlaybackSession,
    window: Option<std::sync::mpsc::Receiver<()>>,
    resume: Option<f64>,
) -> Result<(), String> {
    let Some(candidate) = session.candidates.get(session.candidate_index) else {
        return Err("No playable stream was found.".to_string());
    };
    let startup = window.is_some();
    let settings = shared.settings.get();
    if let Err(error) = load_candidate(shared, session, candidate) {
        shared.toast(
            ToastIcon::Warning,
            format!("Could not open {}", session.title),
            Some(error),
        );
        return Ok(());
    }
    if let Some(ready) = window
        && ready.recv().is_err()
    {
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
        if kind != MediaKind::Image {
            let keep_first_frame = startup
                && resume.is_none()
                && shared.probed_source.lock().is_ok_and(|path| *path == session.event_uri)
                && runtime
                    .media_info()
                    .is_some_and(|info| crate::player::starts_at_zero(&info, &session.event_uri));
            if !keep_first_frame {
                let seconds = resume.unwrap_or(0.0).max(0.0);
                let target = MediaTime::from_micros((seconds * 1_000_000.0) as i64);
                runtime
                    .seek(target, true)
                    .map_err(|error| format!("Could not seek: {error}"))?;
            }
            if let Some(resume) = resume {
                shared.notify("Resumed", Some(crate::ui::format_time(resume)));
            }
        }
    }
    shared.set_error(None);
    shared.wake();
    Ok(())
}

fn load_candidate(
    shared: &Shared,
    session: &PlaybackSession,
    candidate: &PlaybackCandidate,
) -> Result<(), String> {
    let remote = is_remote(&candidate.uri);
    if !remote {
        if !Path::new(&candidate.uri).is_file() {
            return Err(format!("Media file does not exist: {}", candidate.uri));
        }
        // The mov demuxer opens HEIF containers, but this build cannot
        // assemble a tiled HEIC image: refuse it honestly.
        if matches!(formats::extension(&candidate.uri).as_deref(), Some("heic") | Some("heif")) {
            return Err(
                "HEIC images are not supported by this build; convert the photo to JPG or PNG."
                    .to_string(),
            );
        }
    } else if !validate_http_url(&candidate.uri).is_ok() {
        return Err("The stream URL is not a valid http(s) URL.".to_string());
    }

    let mut options = SourceOptions::default();
    if remote {
        options = options
            .with_timeout(Duration::from_secs(10))
            .with_reconnect(true);
        for (name, value) in &candidate.headers {
            options = options.with_header(name.clone(), value.clone());
        }
        if let Some(user_agent) = &candidate.user_agent {
            options = options.with_user_agent(user_agent.clone());
        }
        if candidate.insecure_tls {
            options = options.with_option("tls_verify", "0");
        }
        if candidate.use_cache
            && !is_hls_url(&candidate.uri)
            && let Some(cache) = &shared.source_cache
        {
            options = options.with_cache(cache.clone(), Some(session.key.clone()));
        }
    }
    let media = MediaSource::new(candidate.uri.clone()).with_options(options);

    shared.sequence.stop();
    let runtime = shared
        .runtime
        .lock()
        .map_err(|_| "Media engine state is unavailable.".to_string())?;
    let mut current = shared
        .source
        .lock()
        .map_err(|_| "Media source is unavailable.".to_string())?;
    runtime
        .load(media)
        .map_err(|error| format!("Could not load the media source: {error}"))?;
    shared.finished.store(false, Ordering::Release);
    shared.demux_eof.store(false, Ordering::Release);
    if let Ok(mut probed) = shared.probed_source.lock() {
        probed.clear();
    }
    if let Ok(mut subtitles) = shared.subtitles.lock() {
        *subtitles = Default::default();
    }
    let kind = formats::classify(&session.event_uri, None);
    if let Ok(mut provisional) = shared.kind.lock() {
        *provisional = kind;
    }
    if kind == MediaKind::Audio {
        shared.slot.take();
        shared.video.clear(&|| shared.wake());
    }
    *current = candidate.uri.clone();
    Ok(())
}

/// Advances to the next fallback candidate. Returns false when there is none,
/// letting the caller show the normal load-failure toast.
pub fn on_load_failed(shared: &Arc<Shared>, failed_uri: &str) -> bool {
    let next = {
        let Ok(mut slot) = shared.playback.lock() else { return false };
        let Some(session) = slot.as_mut() else { return false };
        if session.event_uri != failed_uri {
            return false;
        }
        if session.candidate_index + 1 >= session.candidates.len() {
            return false;
        }
        session.candidate_index += 1;
        let candidate = &session.candidates[session.candidate_index];
        session.event_uri = event_uri(&candidate.uri);
        if let Some(report) = session.report.as_mut() {
            report.direct_play = candidate.label == "direct";
        }
        session.last_report_at = None;
        session.last_paused = false;
        let resume = if session.last_position > 1.0 {
            Some(session.last_position)
        } else {
            session.resume
        };
        (session.clone(), resume)
    };
    let (session, resume) = next;
    shared.prime_on_probe.store(false, Ordering::Release);
    let worker = shared.clone();
    std::thread::spawn(move || {
        if let Err(error) = start_candidate(&worker, &session, None, resume) {
            worker.set_error(Some(error));
        }
    });
    true
}

/// Falls back when a direct stream stalls while buffering. Only applies when
/// another candidate exists and playback has already been probed.
pub fn fallback_on_stall(shared: &Arc<Shared>) -> bool {
    let Some(session) = session_snapshot(shared) else { return false };
    if session.candidate_index + 1 >= session.candidates.len() {
        return false;
    }
    on_load_failed(shared, &session.event_uri)
}

pub fn on_first_probe(shared: &Shared) {
    let report = {
        let Ok(mut slot) = shared.playback.lock() else { return };
        let Some(session) = slot.as_mut() else { return };
        if !matches!(session.origin, PlayOrigin::Jellyfin { .. }) {
            return;
        }
        if session.started_reported {
            return;
        }
        let Some(report) = session.report.as_ref() else { return };
        session.started_reported = true;
        session.last_report_at = Some(Instant::now());
        session.last_position = session.resume.unwrap_or(0.0);
        session.last_paused = false;
        report.clone()
    };
    let Some(session) = session_snapshot(shared) else { return };
    shared.jellyfin.report_started(
        &report.source_id,
        &report.item_id,
        report.media_source_id.as_deref(),
        report.play_session_id.as_deref(),
        session.resume.unwrap_or(0.0),
        report.direct_play,
    );
}

pub fn on_state_changed(shared: &Shared, playing: bool) {
    let report = {
        let Ok(mut slot) = shared.playback.lock() else { return };
        let Some(session) = slot.as_mut() else { return };
        let Some(report) = session.report.clone() else { return };
        let paused = !playing;
        if session.last_paused == paused || session.last_report_at.is_none() {
            return;
        }
        session.last_paused = paused;
        session.last_report_at = Some(Instant::now());
        (report, session.last_position, paused)
    };
    shared.jellyfin.report_progress(
        &report.0.source_id,
        &report.0.item_id,
        report.0.media_source_id.as_deref(),
        report.0.play_session_id.as_deref(),
        report.1,
        report.2,
        report.0.direct_play,
    );
}

pub fn on_time_tick(shared: &Shared, uri: &str, position: f64, duration: f64, playing: bool) {
    let job = {
        let Ok(mut slot) = shared.playback.lock() else { return };
        let Some(session) = slot.as_mut() else { return };
        // A source switch may have completed after the time pump released
        // the engine. Never attribute its tick to the newly loaded source.
        if session.event_uri != uri {
            return;
        }
        match &session.origin {
            PlayOrigin::Local => {
                drop(slot);
                shared.library.record_progress(uri, position, duration);
                return;
            }
            PlayOrigin::Custom { .. } => return,
            PlayOrigin::Jellyfin { .. } => {}
        }
        let Some(report) = session.report.clone() else { return };
        session.last_position = position;
        let paused = !playing;
        let now = Instant::now();
        let due = session
            .last_report_at
            .map(|last| now.duration_since(last) >= Duration::from_secs(10))
            .unwrap_or(true);
        let pause_changed = session.last_paused != paused;
        if !due && !pause_changed {
            return;
        }
        session.last_paused = paused;
        session.last_report_at = Some(now);
        (report, position, paused)
    };
    shared.jellyfin.report_progress(
        &job.0.source_id,
        &job.0.item_id,
        job.0.media_source_id.as_deref(),
        job.0.play_session_id.as_deref(),
        job.1,
        job.2,
        job.0.direct_play,
    );
}

pub fn on_finished(shared: &Shared, position: f64) {
    let report = {
        let Ok(mut slot) = shared.playback.lock() else { return };
        let Some(session) = slot.as_mut() else { return };
        session.last_position = position;
        if session.live {
            return;
        }
        let Some(report) = session.report.clone() else { return };
        session.last_report_at = Some(Instant::now());
        session.last_paused = true;
        report
    };
    shared.jellyfin.report_progress(
        &report.source_id,
        &report.item_id,
        report.media_source_id.as_deref(),
        report.play_session_id.as_deref(),
        position,
        true,
        report.direct_play,
    );
    shared.jellyfin.mark_played(&report.source_id, &report.item_id);
}

pub fn on_shutdown(shared: &Shared) {
    let Some(session) = session_snapshot(shared) else { return };
    if session.last_report_at.is_none() {
        return;
    }
    if let Some(report) = &session.report {
        shared.jellyfin.report_stopped(
            &report.source_id,
            &report.item_id,
            report.media_source_id.as_deref(),
            report.play_session_id.as_deref(),
            session.last_position,
        );
    }
}

/// The next request for `delta` in the current queue, if any.
pub fn advance_request(shared: &Shared, delta: i64) -> Option<PlayRequest> {
    let session = session_snapshot(shared)?;
    match &session.origin {
        PlayOrigin::Local => {
            let playlist = shared.playlist.lock().ok()?;
            let target = playlist.neighbour(delta)?;
            Some(PlayRequest::local(&target))
        }
        PlayOrigin::Custom { .. } => None,
        PlayOrigin::Jellyfin { source_id, .. } => {
            let current = session.queue_index?;
            let next = current as i64 + delta;
            if next < 0 || next as usize >= session.queue.len() {
                return None;
            }
            let item = &session.queue[next as usize];
            Some(PlayRequest::jellyfin(source_id, &item.item_id, &item.title))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(uri: &str, label: &str) -> PlaybackCandidate {
        PlaybackCandidate {
            uri: uri.to_string(),
            label: label.to_string(),
            use_cache: false,
            headers: Vec::new(),
            user_agent: None,
            insecure_tls: false,
            live: false,
        }
    }

    fn session(origin: PlayOrigin, event_uri: &str, candidates: Vec<PlaybackCandidate>) -> PlaybackSession {
        PlaybackSession {
            generation: 1,
            key: "test".to_string(),
            title: "Test".to_string(),
            origin,
            event_uri: event_uri.to_string(),
            candidates,
            candidate_index: 0,
            queue: Arc::default(),
            queue_index: None,
            report: None,
            resume: None,
            live: false,
            started_reported: false,
            last_report_at: None,
            last_position: 0.0,
            last_paused: false,
        }
    }

    #[test]
    fn remote_event_uris_drop_query_and_fragment() {
        assert_eq!(
            event_uri("https://jf.local/videos/1/stream?static=true&tag=2#frag"),
            "https://jf.local/videos/1/stream"
        );
        assert_eq!(event_uri(r"C:\Movies\a.mkv"), r"C:\Movies\a.mkv");
        assert!(is_remote("HTTPS://jf.local/x"));
        assert!(!is_remote("C:\\x.mkv"));
        assert!(!is_remote("file://server/x.mkv"));
    }

    #[test]
    fn request_titles_use_filenames_for_local_files() {
        assert_eq!(
            PlayRequest::local("C:/Movies/Frieren - 01.mkv").title(),
            "Frieren - 01.mkv"
        );
        assert_eq!(
            PlayRequest::custom("s1", "News feed").title(),
            "News feed"
        );
        assert_eq!(
            PlayRequest::jellyfin("s1", "i1", "S01E01 · Pilot").title(),
            "S01E01 · Pilot"
        );
    }

    #[test]
    fn matching_falls_back_to_source_then_session() {
        let shared = Shared::new(None);
        *shared.source.lock().unwrap() = r"C:\Movies\a.mkv".to_string();
        // No session yet: the raw current source decides.
        assert!(matches_current(&shared, r"C:\Movies\a.mkv"));
        assert!(!matches_current(&shared, "https://jf.local/videos/1/stream"));
        // With a session, only the (sanitized) event URI matches.
        let session = session(
            PlayOrigin::Custom { source_id: "s1".to_string() },
            "https://jf.local/videos/1/stream",
            vec![candidate("https://jf.local/videos/1/stream?static=true", "stream")],
        );
        *shared.playback.lock().unwrap() = Some(session);
        assert!(matches_current(&shared, "https://jf.local/videos/1/stream"));
        // The raw URI with its query must not match the sanitized one.
        assert!(!matches_current(&shared, "https://jf.local/videos/1/stream?static=true"));
        assert_eq!(
            current_event_uri(&shared),
            "https://jf.local/videos/1/stream"
        );
        assert_eq!(current_title(&shared).as_deref(), Some("Test"));
        assert!(is_custom(&shared));
        assert!(!is_jellyfin(&shared));
    }

    #[test]
    fn jellyfin_queue_advances_and_stops_at_the_edges() {
        let shared = Shared::new(None);
        let mut test_session = session(
            PlayOrigin::Jellyfin {
                source_id: "jf1".to_string(),
                item_id: "e2".to_string(),
            },
            "https://jf.local/videos/e2/stream",
            Vec::new(),
        );
        test_session.queue = vec![
            QueueItem { item_id: "e1".to_string(), title: "S01E01 · Pilot".to_string() },
            QueueItem { item_id: "e2".to_string(), title: "S01E02 · Two".to_string() },
            QueueItem { item_id: "e3".to_string(), title: "S01E03 · Three".to_string() },
        ].into();
        test_session.queue_index = Some(1);
        *shared.playback.lock().unwrap() = Some(test_session);

        match advance_request(&shared, 1) {
            Some(PlayRequest::Jellyfin { source_id, item_id, .. }) => {
                assert_eq!(source_id, "jf1");
                assert_eq!(item_id, "e3");
            }
            other => panic!("expected the next episode, got {other:?}"),
        }
        match advance_request(&shared, -1) {
            Some(PlayRequest::Jellyfin { item_id, .. }) => assert_eq!(item_id, "e1"),
            other => panic!("expected the previous episode, got {other:?}"),
        }
        // Two steps from the middle has no episode; neither has -2.
        assert!(advance_request(&shared, 2).is_none());
        assert!(advance_request(&shared, -2).is_none());
    }

    #[test]
    fn custom_streams_never_queue_and_locals_need_a_playlist() {
        let shared = Shared::new(None);
        let custom = session(
            PlayOrigin::Custom { source_id: "s1".to_string() },
            "https://stream.example/live.m3u8",
            Vec::new(),
        );
        *shared.playback.lock().unwrap() = Some(custom);
        assert!(advance_request(&shared, 1).is_none());

        // A local session without a focused playlist has no neighbours.
        let local = session(PlayOrigin::Local, r"C:\Movies\a.mkv", Vec::new());
        *shared.playback.lock().unwrap() = Some(local);
        assert!(advance_request(&shared, 1).is_none());
        assert!(advance_request(&shared, -1).is_none());
    }

    #[test]
    fn load_failures_only_fall_back_for_the_current_session() {
        let shared = Arc::new(Shared::new(None));
        let test_session = session(
            PlayOrigin::Jellyfin {
                source_id: "jf1".to_string(),
                item_id: "i1".to_string(),
            },
            "https://jf.local/videos/1/stream",
            vec![candidate("https://jf.local/videos/1/stream", "direct")],
        );
        *shared.playback.lock().unwrap() = Some(test_session);

        // A failure reported for another source must not touch the session.
        assert!(!on_load_failed(&shared, "https://other.example/x"));
        let after = session_snapshot(&shared).unwrap();
        assert_eq!(after.candidate_index, 0);

        // No further candidate: no fallback, session unchanged.
        assert!(!fallback_on_stall(&shared));
        assert!(!on_load_failed(&shared, "https://jf.local/videos/1/stream"));
        assert_eq!(session_snapshot(&shared).unwrap().candidate_index, 0);
    }

    #[test]
    fn jellyfin_start_is_reported_once_per_session() {
        let shared = Shared::new(None);
        let mut test_session = session(
            PlayOrigin::Jellyfin {
                source_id: "missing".to_string(),
                item_id: "i1".to_string(),
            },
            "https://jf.local/videos/1/stream",
            Vec::new(),
        );
        test_session.report = Some(ProgressTarget {
            source_id: "missing".to_string(),
            item_id: "i1".to_string(),
            media_source_id: None,
            play_session_id: None,
            direct_play: true,
        });
        *shared.playback.lock().unwrap() = Some(test_session);
        on_first_probe(&shared);
        let after = session_snapshot(&shared).unwrap();
        assert!(after.started_reported);
        assert!(after.last_report_at.is_some());
        // A second probe (for example after a fallback) must not re-report.
        on_first_probe(&shared);
        assert!(session_snapshot(&shared).unwrap().started_reported);
    }

    fn catalog_item(item_id: &str, position_seconds: f64, played: bool) -> crate::jellyfin::JfItem {
        crate::jellyfin::JfItem {
            id: item_id.to_string(),
            name: "Episode".to_string(),
            kind: "Episode".to_string(),
            overview: None,
            year: None,
            runtime_seconds: 1800.0,
            image_tag: None,
            image_path: None,
            user_data: crate::jellyfin::JfUserData {
                position_seconds,
                played,
                played_percentage: None,
            },
            series_id: None,
            series_name: None,
            season_id: None,
            season_name: None,
            index_number: None,
            parent_index_number: None,
        }
    }

    #[test]
    fn snapshot_resume_falls_back_to_the_cached_position() {
        let mut snapshot = crate::jellyfin::JellyfinSnapshot::default();
        snapshot.resume = vec![catalog_item("e1", 600.0, false)];
        // In the resume row, in a library, played, barely started, missing.
        assert_eq!(snapshot_resume(Some(&snapshot), "e1"), Some(600.0));

        let mut library_snapshot = crate::jellyfin::JellyfinSnapshot::default();
        library_snapshot.libraries.push(crate::jellyfin::JfLibrary {
            id: "lib".to_string(),
            name: "Shows".to_string(),
            items: vec![catalog_item("e2", 90.5, false)],
        });
        assert_eq!(snapshot_resume(Some(&library_snapshot), "e2"), Some(90.5));

        let mut played = crate::jellyfin::JellyfinSnapshot::default();
        played.resume = vec![catalog_item("e3", 600.0, true)];
        assert_eq!(snapshot_resume(Some(&played), "e3"), None);

        let mut fresh = crate::jellyfin::JellyfinSnapshot::default();
        fresh.resume = vec![catalog_item("e4", 2.0, false)];
        assert_eq!(snapshot_resume(Some(&fresh), "e4"), None);

        assert_eq!(snapshot_resume(Some(&snapshot), "missing"), None);
        assert_eq!(snapshot_resume(None, "e1"), None);
    }
}


