//! Folder playlists and remembered audio/subtitle choices.
//!
//! The playlist is inferred from the folder a video was opened from. Track
//! choices are remembered per "series": when a new video's name, folder and
//! track layout resemble one the user configured before, the same languages
//! are selected again.

use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub struct PlaylistItem {
    pub path: String,
    pub name: String,
}

impl PlaylistItem {
    fn new(path: String) -> Self {
        Self { name: file_name(&path), path }
    }
}

/// The UI holds an inexpensive immutable snapshot while it draws. Opening a
/// different file in the same folder only moves the cursor.
#[derive(Clone, Default)]
pub struct Playlist {
    pub items: Arc<[PlaylistItem]>,
    pub index: usize,
}

impl Playlist {
    /// Scan and sort on the caller's worker, without blocking the controls.
    /// A slower scan for a previous source must never replace the new list.
    pub fn update(shared: &crate::state::Shared, source: &str, generation: u64) {
        let Ok(mut next) = shared.playlist.lock().map(|p| p.clone()) else { return };
        next.focus(source);
        if let Ok(mut current) = shared.playlist.lock()
            && shared.sequence.generation() == generation
        {
            std::mem::swap(&mut *current, &mut next);
        }
        // Drop the previous, potentially large list outside the mutex.
    }

    pub fn focus(&mut self, source: &str) {
        if let Some(position) = self.items.iter().position(|item| item.path == source) {
            self.index = position;
            return;
        }
        let mut items = Vec::new();
        if let Some(folder) = Path::new(source).parent().filter(|_| Path::new(source).is_file())
            && let Ok(entries) = std::fs::read_dir(folder)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if crate::formats::is_media_file(&path)
                    && entry.file_type().is_ok_and(|ty| ty.is_file() || (ty.is_symlink() && path.is_file()))
                {
                    items.push(PlaylistItem::new(path.to_string_lossy().into_owned()));
                }
            }
        }
        items.sort_by_cached_key(|item| natural_key(&item.name));
        if let Some(index) = items.iter().position(|item| item.path == source) {
            self.items = items.into();
            self.index = index;
        } else {
            self.items = Arc::from([PlaylistItem::new(source.to_string())]);
            self.index = 0;
        }
    }

    pub fn at(&self, index: usize) -> Option<String> {
        self.items.get(index).map(|item| item.path.clone())
    }

    pub fn neighbour(&self, delta: i64) -> Option<String> {
        self.at(self.index.checked_add_signed(delta.try_into().ok()?)?)
    }
}

pub fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

/// Precompute one sortable key per file. Significant digit length sorts
/// arbitrarily long numbers correctly without integer parsing.
fn natural_key(text: &str) -> Vec<(u8, usize, String)> {
    let mut runs: Vec<(u8, usize, String)> = Vec::new();
    for character in text.to_lowercase().chars() {
        let digit = character.is_ascii_digit();
        if let Some((kind, _, run)) = runs.last_mut() && (*kind == 1) == digit {
            run.push(character);
        } else {
            let kind = if digit { 1 } else if character < '0' { 0 } else { 2 };
            runs.push((kind, 0, character.to_string()));
        }
    }
    for (kind, length, run) in &mut runs {
        if *kind == 1 {
            let zeros = run.len() - run.trim_start_matches('0').len();
            run.drain(..zeros);
            *length = run.len();
        }
    }
    runs
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    natural_key(a).cmp(&natural_key(b))
}

/// Identifies a track by the metadata that stays stable between episodes.
#[derive(Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct TrackSig {
    pub language: Option<String>,
    pub title: Option<String>,
}

impl TrackSig {
    pub fn new(language: Option<String>, title: Option<String>) -> Self {
        let clean = |value: Option<String>| {
            value
                .map(|value| value.trim().to_lowercase())
                .filter(|value| !value.is_empty())
        };
        Self {
            language: clean(language),
            title: clean(title),
        }
    }

    fn similar(&self, other: &Self) -> bool {
        self.language == other.language && self.title == other.title
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Profile {
    pub name_key: String,
    pub folder: String,
    pub audio_layout: Vec<TrackSig>,
    pub subtitle_layout: Vec<TrackSig>,
    pub audio: Option<TrackSig>,
    pub subtitle: Option<TrackSig>,
    pub subtitles_on: bool,
    pub updated: u64,
}

/// What to select in a newly opened video.
#[derive(Default, Clone)]
pub struct Inferred {
    pub audio: Option<usize>,
    pub subtitle: Option<usize>,
    pub subtitles_on: Option<bool>,
}

const MAX_PROFILES: usize = 60;
const MATCH_THRESHOLD: f64 = 0.55;

pub struct ProfileStore {
    path: Option<std::path::PathBuf>,
    profiles: Mutex<Vec<Profile>>,
}

impl ProfileStore {
    pub fn load(data_dir: Option<&Path>) -> Self {
        let path: Option<PathBuf> = data_dir.map(|dir| dir.join("profiles.json"));
        let profiles = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            path,
            profiles: Mutex::new(profiles),
        }
    }

    pub fn forget_all(&self) {
        if let Ok(mut profiles) = self.profiles.lock() {
            profiles.clear();
            self.save(&profiles);
        }
    }

    /// Remembers the tracks the user is using for this kind of video.
    pub fn remember(&self, source: &str, mut profile: Profile) {
        profile.name_key = name_key(source);
        profile.folder = folder_key(source);
        profile.updated = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let Ok(mut profiles) = self.profiles.lock() else {
            return;
        };
        // One profile per series: same name in the same folder.
        profiles.retain(|existing| {
            !(existing.name_key == profile.name_key && existing.folder == profile.folder)
        });
        profiles.push(profile);
        profiles.sort_by(|a, b| b.updated.cmp(&a.updated));
        profiles.truncate(MAX_PROFILES);
        self.save(&profiles);
    }

    /// Picks the remembered profile that best resembles this video and maps it
    /// onto the video's own track list. Returns the matched series name too.
    pub fn infer(
        &self,
        source: &str,
        audio_tracks: &[(usize, TrackSig)],
        subtitle_tracks: &[(usize, TrackSig)],
    ) -> Option<(Inferred, String)> {
        let key = name_key(source);
        let folder = folder_key(source);
        let audio_layout: Vec<TrackSig> = audio_tracks.iter().map(|(_, sig)| sig.clone()).collect();
        let subtitle_layout: Vec<TrackSig> =
            subtitle_tracks.iter().map(|(_, sig)| sig.clone()).collect();
        let profiles = self.profiles.lock().ok()?;
        let (best, score) = profiles
            .iter()
            .map(|profile| {
                let name = token_overlap(&profile.name_key, &key);
                let same_folder = if profile.folder == folder { 1.0 } else { 0.0 };
                let layout = (layout_similarity(&profile.audio_layout, &audio_layout)
                    + layout_similarity(&profile.subtitle_layout, &subtitle_layout))
                    / 2.0;
                (profile, 0.5 * name + 0.25 * same_folder + 0.25 * layout)
            })
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal))?;
        if score < MATCH_THRESHOLD {
            return None;
        }
        let inferred = Inferred {
            audio: best.audio.as_ref().and_then(|wanted| {
                pick(wanted, &best.audio_layout, audio_tracks)
            }),
            subtitle: best.subtitle.as_ref().and_then(|wanted| {
                pick(wanted, &best.subtitle_layout, subtitle_tracks)
            }),
            subtitles_on: Some(best.subtitles_on),
        };
        Some((inferred, best.name_key.clone()))
    }

    fn save(&self, profiles: &[Profile]) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(text) = serde_json::to_string_pretty(profiles) else {
            return;
        };
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, text).is_ok() {
            let _ = std::fs::rename(&temp, path);
        }
    }
}

/// Finds the stream matching a remembered track: exact metadata first, then
/// language alone, then the same position when the track lists line up.
fn pick(wanted: &TrackSig, old_layout: &[TrackSig], tracks: &[(usize, TrackSig)]) -> Option<usize> {
    tracks
        .iter()
        .find(|(_, sig)| sig.similar(wanted))
        .or_else(|| {
            tracks
                .iter()
                .find(|(_, sig)| wanted.language.is_some() && sig.language == wanted.language)
        })
        .or_else(|| {
            if old_layout.len() == tracks.len() {
                old_layout
                    .iter()
                    .position(|sig| sig.similar(wanted))
                    .and_then(|position| tracks.get(position))
            } else {
                None
            }
        })
        .map(|(index, _)| *index)
}

fn layout_similarity(a: &[TrackSig], b: &[TrackSig]) -> f64 {
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 1.0;
    }
    let matching = a.iter().zip(b.iter()).filter(|(x, y)| x.similar(y)).count();
    matching as f64 / longest as f64
}

fn token_overlap(a: &str, b: &str) -> f64 {
    let left: HashSet<&str> = a.split_whitespace().collect();
    let right: HashSet<&str> = b.split_whitespace().collect();
    let union = left.union(&right).count();
    if union == 0 {
        return 0.0;
    }
    left.intersection(&right).count() as f64 / union as f64
}

fn folder_key(source: &str) -> String {
    Path::new(source)
        .parent()
        .map(|folder| {
            let path = folder.to_string_lossy();
            if cfg!(windows) { path.to_lowercase() } else { path.into_owned() }
        })
        .unwrap_or_default()
}

/// The video's title with episode numbers, release tags and resolutions
/// removed, so every episode of a series reduces to the same words.
pub fn name_key(source: &str) -> String {
    let stem = Path::new(source)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut cleaned = String::new();
    let mut depth = 0;
    for character in stem.chars() {
        match character {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = (depth - 1).max(0),
            _ if depth > 0 => {}
            _ if character.is_alphanumeric() => cleaned.push(character),
            _ => cleaned.push(' '),
        }
    }
    cleaned
        .split_whitespace()
        .filter(|token| !is_noise(token))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_noise(token: &str) -> bool {
    const TAGS: &[&str] = &[
        "x264", "x265", "h264", "h265", "hevc", "avc", "aac", "flac", "ac3", "dts", "web",
        "webrip", "webdl", "bluray", "bdrip", "brrip", "hdtv", "dvdrip", "10bit", "8bit", "dual",
        "audio", "multi", "subs", "sub", "eng", "end", "final", "episode", "ep", "uhd", "hdr",
        "remux", "proper", "repack", "dl",
    ];
    if TAGS.contains(&token) {
        return true;
    }
    let digits = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    if digits(token) {
        return true;
    }
    // 1080p, 720p, 4k
    if let Some(number) = token.strip_suffix('p').or_else(|| token.strip_suffix('k')) {
        if digits(number) {
            return true;
        }
    }
    // e12, ep12, s01e12, 1x12
    let after_season = token
        .strip_prefix('s')
        .and_then(|rest| {
            let end = rest.find(|c: char| !c.is_ascii_digit())?;
            (end > 0).then(|| &rest[end..])
        })
        .unwrap_or(token);
    if let Some(rest) = after_season
        .strip_prefix("ep")
        .or_else(|| after_season.strip_prefix('e'))
    {
        if digits(rest) {
            return true;
        }
    }
    if let Some((season, episode)) = token.split_once('x') {
        if digits(season) && digits(episode) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_snapshots_share_rows_and_keep_their_own_selection() {
        let mut playlist = Playlist {
            items: Arc::from([
                PlaylistItem::new("folder/ep 1.mkv".into()),
                PlaylistItem::new("folder/ep 2.mkv".into()),
            ]),
            index: 0,
        };
        let before = playlist.clone();
        playlist.focus("folder/ep 2.mkv");
        assert!(Arc::ptr_eq(&before.items, &playlist.items));
        assert_eq!(playlist.index, 1);
        assert_eq!(before.index, 0);
        assert_eq!(before.neighbour(1), playlist.at(1));
        assert_eq!(playlist.neighbour(-1), before.at(0));
        assert_eq!(playlist.neighbour(i64::MAX), None);
        assert_eq!(playlist.neighbour(1), None);
        playlist.focus("different.mkv");
        assert_eq!(playlist.items[0].name, "different.mkv");
        assert_eq!(before.items.len(), 2);
    }

    #[test]
    fn a_late_folder_scan_cannot_replace_a_newer_playlist() {
        let shared = crate::state::Shared::new(None);
        let old = shared.sequence.generation();
        shared.sequence.stop();
        Playlist::update(&shared, "new.mkv", shared.sequence.generation());
        Playlist::update(&shared, "old.mkv", old);
        assert_eq!(shared.playlist.lock().unwrap().at(0).as_deref(), Some("new.mkv"));
        crate::player::shutdown(&shared);
    }

    #[test]
    fn episodes_of_one_series_share_a_key() {
        let a = name_key("C:/Anime/[Group] Frieren - 03 [1080p][x265].mkv");
        let b = name_key("C:/Anime/[Group] Frieren - 12 [1080p][x265].mkv");
        let c = name_key("C:/Shows/Show.Name.S02E05.720p.WEB-DL.mp4");
        assert_eq!(a, b);
        assert_eq!(a, "frieren");
        assert_eq!(c, "show name");
    }

    #[test]
    fn natural_order_handles_numbers() {
        assert_eq!(natural_cmp("ep 2.mkv", "ep 10.mkv"), Ordering::Less);
    }

    #[test]
    fn dissimilar_video_gets_no_inference() {
        let sig = |lang: &str| TrackSig::new(Some(lang.to_string()), None);
        let store = ProfileStore { path: None, profiles: Mutex::new(Vec::new()) };
        store.remember(
            "C:\\Anime\\Frieren 01.mkv",
            Profile {
                name_key: String::new(),
                folder: String::new(),
                audio_layout: vec![sig("jpn"), sig("eng")],
                subtitle_layout: vec![sig("eng")],
                audio: Some(sig("jpn")),
                subtitle: Some(sig("eng")),
                subtitles_on: true,
                updated: 0,
            },
        );
        let audio = vec![(1, sig("eng")), (2, sig("jpn"))];
        let subs = vec![(3, sig("eng"))];
        let (found, _) = store.infer("C:\\Anime\\Frieren 02.mkv", &audio, &subs).unwrap();
        assert_eq!(found.audio, Some(2));
        assert_eq!(found.subtitle, Some(3));
        assert!(store.infer("C:\\Movies\\Other Film.mkv", &audio, &subs).is_none());
    }
}
