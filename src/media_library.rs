//! The media library: series made of season and movie folders, with file
//! metadata, thumbnails and resume positions.
//!
//! Everything persists in one `library.json`: the series tree and a progress
//! entry per registered file, so "continue where you left off" never writes
//! sidecar files next to the user's videos. Thumbnails are extracted to a
//! cache directory managed here as well.

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How a folder added to a series behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EntryKind {
    /// A folder of episode files played in order.
    #[default]
    Season,
    /// A folder whose files make up one movie.
    Movie,
}

/// One registered video file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MediaItem {
    pub path: String,
    /// Display name: the container title tag once probed, the file stem —
    /// with the folder's shared prefix trimmed — until then.
    pub name: String,
    /// Duration in seconds, 0 until the probe reports it.
    #[serde(default)]
    pub duration: f64,
    /// Source video resolution; 0 until probed.
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    /// Genre tags from the container metadata.
    #[serde(default)]
    pub genres: Vec<String>,
    /// Author and contributor names from the container metadata.
    #[serde(default)]
    pub contributors: Vec<String>,
    /// Absolute path of the cached thumbnail, when one was extracted.
    #[serde(default)]
    pub thumb: Option<String>,
    /// File modification time the thumbnail was extracted from.
    #[serde(default)]
    pub thumb_mtime: Option<u64>,
    /// True once metadata was probed at least once.
    #[serde(default)]
    pub probed: bool,
}

/// A folder inside a series: one season of episodes, or a movie.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub kind: EntryKind,
    pub folder: String,
    pub name: String,
    pub items: Vec<MediaItem>,
}

/// The parent of seasons and movies.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Series {
    pub id: String,
    pub name: String,
    pub entries: Vec<Entry>,
}

/// Where a registered video was left off.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Progress {
    pub position: f64,
    pub duration: f64,
    pub updated: u64,
    pub finished: bool,
}

/// Persistence layout version; older files migrate on load.
const SCHEMA_VERSION: u32 = 2;

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    series: Vec<Series>,
    /// Resume positions keyed by file path; entries for files that left the
    /// library are harmless and simply ignored.
    #[serde(default)]
    progress: BTreeMap<String, Progress>,
}

/// Which series a new folder lands in.
pub enum SeriesTarget {
    Existing(String),
    New(String),
}

/// A snapshot row for the library page.
#[derive(Clone, Debug)]
pub struct ItemCard {
    pub path: String,
    pub title: String,
    pub detail: String,
    pub thumb: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct EntryView {
    pub id: String,
    pub name: String,
    pub items: Vec<ItemCard>,
}

#[derive(Clone, Debug, Default)]
pub struct SeriesView {
    pub id: String,
    pub name: String,
    /// The first thumbnail in the series, for its grid card and hero.
    pub thumb: Option<String>,
    pub seasons: usize,
    pub movies: usize,
    pub episodes: usize,
    /// Total runtime of every registered file, in seconds.
    pub runtime: f64,
    /// The best resolution among the files, as a label like "1080p".
    pub resolution: String,
    /// Genre tags across the files, in order of first appearance.
    pub genres: Vec<String>,
    /// Contributor names across the files, in order of first appearance.
    pub contributors: Vec<String>,
    pub entries: Vec<EntryView>,
}

#[derive(Clone, Debug, Default)]
pub struct LibraryView {
    pub series: Vec<SeriesView>,
}

/// A file waiting for its metadata and thumbnail.
pub struct ProbeTask {
    pub path: String,
    pub mtime: Option<u64>,
}

/// True past this point in the runtime a video counts as finished.
const FINISHED_RATIO: f64 = 0.96;
/// Positions earlier than this always restart from the beginning.
const MIN_RESUME_SECONDS: f64 = 5.0;
/// Progress saves are debounced to at most one per interval.
const SAVE_DEBOUNCE_MILLIS: u128 = 2_000;
/// How many card candidates "Continue watching" offers.
pub const CONTINUE_LIMIT: usize = 20;

/// Container metadata keys that name contributors, in the order they are
/// reported into the card details.
const CONTRIBUTOR_KEYS: &[&str] = &[
    "artist",
    "album_artist",
    "albumartist",
    "author",
    "composer",
    "performer",
    "director",
    "writer",
    "producer",
];

pub struct LibraryStore {
    path: Option<PathBuf>,
    thumbs_dir: Option<PathBuf>,
    state: Mutex<Saved>,
    last_save: Mutex<u128>,
    pending_progress: AtomicBool,
    version: AtomicU64,
}

impl LibraryStore {
    pub fn load(data_dir: Option<&Path>) -> Self {
        let path = data_dir.map(|dir| dir.join("library.json"));
        let thumbs_dir = data_dir.map(|dir| dir.join("library").join("thumbs"));
        let mut saved: Saved = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        // Thumbnails extracted by older schemas are smaller than the hero
        // art wants; drop them so they are re-extracted at full width.
        let changed = saved.version < SCHEMA_VERSION;
        if changed {
            for item in saved
                .series
                .iter_mut()
                .flat_map(|series| series.entries.iter_mut())
                .flat_map(|entry| entry.items.iter_mut())
            {
                item.thumb = None;
                item.thumb_mtime = None;
            }
        }
        saved.version = SCHEMA_VERSION;
        let store = Self {
            path,
            thumbs_dir,
            state: Mutex::new(saved),
            last_save: Mutex::new(0),
            pending_progress: AtomicBool::new(false),
            version: AtomicU64::new(0),
        };
        if changed {
            store.save();
        }
        store
    }

    /// Directory reads can block for seconds on a network drive. Scan outside
    /// the library lock, then merge only folders that are still registered.
    fn refresh_folders(&self) {
        let folders: Vec<_> = {
            let Ok(state) = self.state.lock() else { return };
            state.series.iter().flat_map(|series| &series.entries)
                .filter(|entry| entry.kind == EntryKind::Season)
                .map(|entry| (entry.id.clone(), entry.folder.clone())).collect()
        };
        let mut changed = false;
        for (id, folder) in folders {
            let files = scan_folder(Path::new(&folder));
            let Ok(mut state) = self.state.lock() else { return };
            if let Some(entry) = state.series.iter_mut().flat_map(|series| &mut series.entries)
                .find(|entry| entry.id == id && entry.folder == folder) {
                changed |= merge_scan(entry, files);
            }
        }
        if changed {
            self.bump();
            self.save();
        }
    }

    /// Bumped on every change the library page redraws for.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    fn bump(&self) {
        self.version.fetch_add(1, Ordering::Release);
    }

    /// The whole tree as the page draws it, without progress (queried live).
    pub fn view(&self) -> LibraryView {
        let state = self.state.lock().ok();
        let Some(state) = state else { return LibraryView::default() };
        LibraryView {
            series: state
                .series
                .iter()
                .map(|series| {
                    let items: Vec<&MediaItem> = series
                        .entries
                        .iter()
                        .flat_map(|entry| entry.items.iter())
                        .collect();
                    let thumb = items.iter().find_map(|item| item.thumb.clone());
                    let seasons = series.entries.iter().filter(|e| e.kind == EntryKind::Season).count();
                    let movies = series.entries.iter().filter(|e| e.kind == EntryKind::Movie).count();
                    let episodes = series
                        .entries
                        .iter()
                        .filter(|e| e.kind == EntryKind::Season)
                        .map(|e| e.items.len())
                        .sum();
                    let runtime = items.iter().map(|item| item.duration).sum();
                    let best_height = items.iter().map(|item| item.height).max().unwrap_or(0);
                    let resolution = match best_height {
                        height if height >= 2160 => "4K".to_string(),
                        height if height >= 1440 => "1440p".to_string(),
                        height if height >= 1080 => "1080p".to_string(),
                        height if height >= 720 => "720p".to_string(),
                        height if height > 0 => format!("{height}p"),
                        _ => String::new(),
                    };
                    let mut genres: Vec<String> = Vec::new();
                    let mut contributors: Vec<String> = Vec::new();
                    for item in &items {
                        for genre in &item.genres {
                            if genres.len() < 4 && !genres.contains(genre) {
                                genres.push(genre.clone());
                            }
                        }
                        for name in &item.contributors {
                            if contributors.len() < 12 && !contributors.contains(name) {
                                contributors.push(name.clone());
                            }
                        }
                    }
                    SeriesView {
                        id: series.id.clone(),
                        name: series.name.clone(),
                        thumb,
                        seasons,
                        movies,
                        episodes,
                        runtime,
                        resolution,
                        genres,
                        contributors,
                        entries: series
                            .entries
                            .iter()
                            .map(|entry| EntryView {
                                id: entry.id.clone(),
                                name: entry.name.clone(),
                                items: entry
                                    .items
                                    .iter()
                                    .enumerate()
                                    .map(|(position, item)| ItemCard {
                                        path: item.path.clone(),
                                        title: item.name.clone(),
                                        detail: card_detail(entry, item, position),
                                        thumb: item.thumb.clone(),
                                    })
                                    .collect(),
                            })
                            .collect(),
                    }
                })
                .collect(),
        }
    }

    /// Adds a season folder or a movie to a series. A season points at a
    /// folder of episodes; a movie may be a folder or — the usual case — a
    /// single video file. A path already registered somewhere is refreshed
    /// instead of duplicated.
    pub fn add_folder(&self, target: &SeriesTarget, kind: EntryKind, path: &str) -> Result<(), String> {
        let path_buf = PathBuf::from(path);
        let mut state = self.state.lock().map_err(|_| "Library is unavailable")?;
        let entry = match kind {
            EntryKind::Movie if path_buf.is_file() => {
                if crate::formats::classify(path, None) != crate::formats::MediaKind::Video {
                    return Err(format!("Not a video file: {path}"));
                }
                let name = file_stem(path);
                Entry {
                    id: fresh_id(),
                    kind,
                    folder: path.to_string(),
                    name: name.clone(),
                    items: vec![MediaItem {
                        name,
                        path: path.to_string(),
                        duration: 0.0,
                        width: 0,
                        height: 0,
                        genres: Vec::new(),
                        contributors: Vec::new(),
                        thumb: None,
                        thumb_mtime: None,
                        probed: false,
                    }],
                }
            }
            _ => {
                if !path_buf.is_dir() {
                    return Err(format!("Not a folder: {path}"));
                }
                let display = crate::library::file_name(path);
                let entry_name = match kind {
                    EntryKind::Movie => display.clone(),
                    EntryKind::Season => {
                        if display.to_ascii_lowercase().contains("season")
                            || display.to_ascii_lowercase().contains("special")
                        {
                            display.clone()
                        } else {
                            next_season_name(&state.series, target)
                        }
                    }
                };
                Entry {
                    id: fresh_id(),
                    kind,
                    folder: path.to_string(),
                    name: entry_name,
                    items: scan_folder(&path_buf),
                }
            }
        };
        // Refreshing an existing path keeps it where it is.
        for series in &mut state.series {
            for entry in &mut series.entries {
                if paths_equal(&entry.folder, path) {
                    entry.kind = kind;
                    rescan(entry);
                    self.bump();
                    drop(state);
                    self.save();
                    return Ok(());
                }
            }
        }
        match target {
            SeriesTarget::Existing(id) => {
                let series = state
                    .series
                    .iter_mut()
                    .find(|series| series.id == *id)
                    .ok_or("That series no longer exists")?;
                series.entries.push(entry);
            }
            SeriesTarget::New(name) => {
                let name = name.trim();
                if name.is_empty() {
                    return Err("Give the series a name first.".to_string());
                }
                state.series.push(Series {
                    id: fresh_id(),
                    name: name.to_string(),
                    entries: vec![entry],
                });
            }
        }
        self.bump();
        drop(state);
        self.save();
        Ok(())
    }

    /// Gives a series a new name.
    pub fn rename_series(&self, id: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let renamed = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            match state.series.iter_mut().find(|series| series.id == id) {
                Some(series) if series.name != name => {
                    series.name = name.to_string();
                    true
                }
                _ => false,
            }
        };
        if renamed {
            self.bump();
            self.save();
        }
    }

    /// The episode to offer for a series: the first one in progress, else
    /// the first unwatched one, else the first file for a rewatch. Returns
    /// `(path, position, resuming)`.
    pub fn resume_target(&self, series_id: &str) -> Option<(String, f64, bool)> {
        let state = self.state.lock().ok()?;
        let series = state.series.iter().find(|series| series.id == series_id)?;
        let mut fresh: Option<String> = None;
        for entry in &series.entries {
            for item in &entry.items {
                match state.progress.get(&item.path) {
                    Some(progress)
                        if !progress.finished
                            && progress.position >= MIN_RESUME_SECONDS
                            && (progress.duration <= 0.0
                                || progress.position < progress.duration * FINISHED_RATIO) =>
                    {
                        return Some((item.path.clone(), progress.position, true));
                    }
                    Some(_) => {}
                    None if fresh.is_none() => fresh = Some(item.path.clone()),
                    None => {}
                }
            }
        }
        let path = fresh.or_else(|| {
            series
                .entries
                .iter()
                .flat_map(|entry| entry.items.iter())
                .next()
                .map(|item| item.path.clone())
        })?;
        Some((path, 0.0, false))
    }

    pub fn remove_series(&self, id: &str) {
        let thumbs = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let mut thumbs = Vec::new();
            if let Some(position) = state.series.iter().position(|series| series.id == id) {
                let series = state.series.remove(position);
                thumbs = series
                    .entries
                    .iter()
                    .flat_map(|entry| entry.items.iter())
                    .filter_map(|item| item.thumb.clone())
                    .collect();
            }
            thumbs
        };
        // Bump and save even when no thumbnails existed: skipping the save
        // used to resurrect the series after a restart.
        for thumb in thumbs {
            let _ = std::fs::remove_file(thumb);
        }
        self.bump();
        self.save();
    }

    /// Reorders a series' seasons and movies to match `order` (entry ids).
    /// Ids not listed keep their relative order after the listed ones.
    pub fn reorder_entries(&self, series_id: &str, order: &[String]) {
        let changed = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let Some(series) = state.series.iter_mut().find(|series| series.id == series_id) else {
                return;
            };
            let old: Vec<String> = series.entries.iter().map(|entry| entry.id.clone()).collect();
            let mut remaining = std::mem::take(&mut series.entries);
            let mut reordered = Vec::with_capacity(remaining.len());
            for id in order {
                if let Some(position) = remaining.iter().position(|entry| &entry.id == id) {
                    reordered.push(remaining.remove(position));
                }
            }
            reordered.append(&mut remaining);
            let new: Vec<String> = reordered.iter().map(|entry| entry.id.clone()).collect();
            let changed = old != new;
            series.entries = reordered;
            changed
        };
        if changed {
            self.bump();
            self.save();
        }
    }

    pub fn remove_entry(&self, series_id: &str, entry_id: &str) {
        let thumbs = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let mut thumbs = Vec::new();
            if let Some(series) = state.series.iter_mut().find(|series| series.id == series_id)
                && let Some(position) = series.entries.iter().position(|entry| entry.id == entry_id)
            {
                let entry = series.entries.remove(position);
                thumbs = entry.items.iter().filter_map(|item| item.thumb.clone()).collect();
            }
            thumbs
        };
        for thumb in thumbs {
            let _ = std::fs::remove_file(thumb);
        }
        self.bump();
        self.save();
    }

    /// Records where a registered video stopped. Unregistered files are
    /// ignored so ordinary "open file" playback stays sidecar-free.
    pub fn record_progress(&self, path: &str, position: f64, duration: f64) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if !state.series.iter().any(|series| {
            series.entries.iter().any(|entry| entry.items.iter().any(|item| item.path == path))
        }) {
            return;
        }
        let finished = duration > 0.0 && position >= duration * FINISHED_RATIO;
        let now = unix_seconds();
        let entry = state.progress.entry(path.to_string()).or_default();
        if entry.position == position && entry.duration == duration && entry.finished == finished {
            return;
        }
        self.pending_progress.store(true, Ordering::Release);
        let changed = entry.finished != finished
            || (entry.position - position).abs() > 0.25
            || now.saturating_sub(entry.updated) >= 5;
        *entry = Progress { position, duration, updated: now, finished };
        drop(state);
        let last_save = self.last_save.lock().map(|slot| *slot).unwrap_or(0);
        let save_due = now_millis().saturating_sub(last_save) > SAVE_DEBOUNCE_MILLIS;
        if changed && (save_due || finished) {
            self.save();
        }
    }

    /// The stored progress of a registered video, for the thumbnail bars.
    pub fn progress_for(&self, path: &str) -> Option<Progress> {
        self.state
            .lock()
            .ok()?
            .progress
            .get(path)
            .filter(|progress| progress.position > 0.0 || progress.finished)
            .copied()
    }

    /// Where to start a registered video: the stored position, unless it is
    /// effectively at the start or the video was already finished.
    pub fn resume_seconds(&self, path: &str) -> Option<f64> {
        let progress = self.progress_for(path)?;
        if progress.finished || progress.position < MIN_RESUME_SECONDS {
            return None;
        }
        if progress.duration > 0.0 && progress.position >= progress.duration * FINISHED_RATIO {
            return None;
        }
        Some(progress.position)
    }

    /// Videos to offer in the "Continue watching" row, newest activity first.
    pub fn continue_watching(&self, limit: usize) -> Vec<ItemCard> {
        let Ok(state) = self.state.lock() else {
            return Vec::new();
        };
        let mut candidates: Vec<(u64, ItemCard)> = Vec::new();
        for series in &state.series {
            for entry in &series.entries {
                for item in &entry.items {
                    let Some(progress) = state.progress.get(&item.path) else {
                        continue;
                    };
                    if progress.finished
                        || progress.position < MIN_RESUME_SECONDS
                        || (progress.duration > 0.0
                            && progress.position >= progress.duration * FINISHED_RATIO)
                    {
                        continue;
                    }
                    candidates.push((
                        progress.updated,
                        ItemCard {
                            path: item.path.clone(),
                            title: item.name.clone(),
                            detail: series.name.clone(),
                            thumb: item.thumb.clone(),
                        },
                    ));
                }
            }
        }
        candidates.sort_by_key(|(updated, _)| std::cmp::Reverse(*updated));
        candidates.truncate(limit);
        candidates.into_iter().map(|(_, card)| card).collect()
    }

    /// The next file that needs a probe.
    fn next_probe(&self, attempts: &HashMap<String, (u8, Instant)>) -> Option<ProbeTask> {
        let state = self.state.lock().ok()?;
        for series in &state.series {
            for entry in &series.entries {
                for item in &entry.items {
                    if let Some((count, last)) = attempts.get(&item.path)
                        && (*count >= 4 || last.elapsed() < PROBE_RETRY)
                    {
                        continue;
                    }
                    let mtime = file_mtime(&item.path);
                    let thumb_current = match (&item.thumb, mtime) {
                        (Some(thumb), Some(mtime)) => {
                            Path::new(thumb).is_file() && item.thumb_mtime == Some(mtime)
                        }
                        _ => false,
                    };
                    if !item.probed || !thumb_current {
                        return Some(ProbeTask { path: item.path.clone(), mtime });
                    }
                }
            }
        }
        None
    }

    /// Applies a finished probe. `thumb` is the saved thumbnail path.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_probe(
        &self,
        path: &str,
        duration: f64,
        title: Option<String>,
        contributors: Vec<String>,
        genres: Vec<String>,
        resolution: (u32, u32),
        thumb: Option<String>,
        mtime: Option<u64>,
    ) {
        {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let Some(item) = state
                .series
                .iter_mut()
                .flat_map(|series| series.entries.iter_mut())
                .flat_map(|entry| entry.items.iter_mut())
                .find(|item| item.path == path)
            else {
                return;
            };
            item.probed = true;
            if duration > 0.0 {
                item.duration = duration;
            }
            if resolution.0 > 0 {
                item.width = resolution.0;
            }
            if resolution.1 > 0 {
                item.height = resolution.1;
            }
            if !genres.is_empty() {
                item.genres = genres;
            }
            if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
                item.name = title.trim().to_string();
            }
            if !contributors.is_empty() {
                item.contributors = contributors;
            }
            if thumb.is_some() {
                item.thumb = thumb;
                item.thumb_mtime = mtime;
            }
        }
        self.bump();
        self.save();
    }

    /// Forces a pending progress write, called when playback changes hands.
    pub fn flush(&self) {
        if self.pending_progress.load(Ordering::Acquire) {
            self.save();
        }
    }

    fn save(&self) {
        if let Ok(mut slot) = self.last_save.lock() {
            *slot = now_millis();
        }
        let Some(path) = &self.path else {
            return;
        };
        let Ok(state) = self.state.lock() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(text) = serde_json::to_string_pretty(&*state) else {
            return;
        };
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, text).is_ok() {
            if std::fs::rename(&temp, path).is_ok() {
                self.pending_progress.store(false, Ordering::Release);
            }
        }
    }

    /// Finds a registered series by name, for matching a new folder's
    /// parent folder to the series it probably belongs to.
    pub fn series_id_by_name(&self, name: &str) -> Option<String> {
        let name = name.trim().to_lowercase();
        if name.is_empty() {
            return None;
        }
        self.state
            .lock()
            .ok()?
            .series
            .iter()
            .find(|series| series.name.trim().to_lowercase() == name)
            .map(|series| series.id.clone())
    }

    /// Where a new thumbnail for `path` is cached.
    pub fn thumb_path(&self, path: &str) -> Option<String> {
        let dir = self.thumbs_dir.as_ref()?;
        let _ = std::fs::create_dir_all(dir);
        let hash = {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            path.hash(&mut hasher);
            hasher.finish()
        };
        Some(dir.join(format!("{hash:016x}.png")).to_string_lossy().into_owned())
    }
}

/// Merges the entry's folder contents into its items: keeps the known order,
/// appends new files, drops vanished ones. Unprobed items take the freshly
/// trimmed names. Movie entries keep the exact files they were added with,
/// so a single-file movie never grows into its neighbor's folder.
/// Returns true when anything changed.
fn rescan(entry: &mut Entry) -> bool {
    if entry.kind == EntryKind::Movie {
        return false;
    }
    merge_scan(entry, scan_folder(Path::new(&entry.folder)))
}

fn merge_scan(entry: &mut Entry, scanned: Vec<MediaItem>) -> bool {
    if scanned.is_empty() && entry.items.is_empty() {
        return false;
    }
    let known: BTreeMap<String, MediaItem> =
        entry.items.drain(..).map(|item| (item.path.clone(), item)).collect();
    let mut items = Vec::with_capacity(scanned.len());
    let mut changed = scanned.len() != known.len();
    for item in scanned {
        match known.get(&item.path) {
            Some(existing) => {
                let mut existing = existing.clone();
                if !existing.probed && existing.name != item.name {
                    existing.name = item.name;
                    changed = true;
                }
                items.push(existing);
            }
            None => {
                changed = true;
                items.push(item);
            }
        }
    }
    entry.items = items;
    changed
}

/// Characters that may separate a series prefix from an episode number.
const SEPARATORS: &[char] = &[' ', '-', '_', '.', ':', '(', '[', '~'];

/// Removes the prefix every file in a folder shares, so episode titles
/// become "01", "02" instead of "Frieren - 01", "Frieren - 02". The cut
/// backs up to a separator so words are never split, and it is skipped when
/// any title would end up empty.
fn trim_common_prefix(names: &[String]) -> Vec<String> {
    if names.len() < 2 {
        return names.to_vec();
    }
    let common_length = |a: &str, b: &str| -> usize {
        a.chars()
            .zip(b.chars())
            .take_while(|(x, y)| {
                x.to_lowercase().eq(y.to_lowercase())
            })
            .count()
    };
    let mut common = names
        .windows(2)
        .map(|pair| common_length(&pair[0], &pair[1]))
        .min()
        .unwrap_or(0);
    let first: Vec<char> = names[0].chars().collect();
    let separator_at = |index: usize| first.get(index).is_some_and(|c| SEPARATORS.contains(c));
    while common > 0 && !separator_at(common - 1) {
        common -= 1;
    }
    while common > 0 && separator_at(common - 1) {
        common -= 1;
    }
    if common == 0 {
        return names.to_vec();
    }
    let trimmed: Vec<String> = names
        .iter()
        .map(|name| {
            name.chars()
                .skip(common)
                .collect::<String>()
                .trim_start_matches(|c| SEPARATORS.contains(&c))
                .to_string()
        })
        .collect();
    if trimmed.iter().any(|name| name.is_empty()) {
        return names.to_vec();
    }
    trimmed
}

/// The video files of a folder, in natural order, with shared prefixes
/// trimmed from their names.
fn scan_folder(folder: &Path) -> Vec<MediaItem> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            crate::formats::is_media_file(path)
                && crate::formats::classify(&path.to_string_lossy(), None)
                    == crate::formats::MediaKind::Video
        })
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    files.sort_by(|a, b| crate::library::natural_cmp(&file_stem(a), &file_stem(b)));
    let stems: Vec<String> = files.iter().map(|path| file_stem(path)).collect();
    let names = trim_common_prefix(&stems);
    files
        .into_iter()
        .zip(names)
        .map(|(path, name)| MediaItem {
            name,
            path,
            duration: 0.0,
            width: 0,
            height: 0,
            genres: Vec::new(),
            contributors: Vec::new(),
            thumb: None,
            thumb_mtime: None,
            probed: false,
        })
        .collect()
}

fn card_detail(entry: &Entry, item: &MediaItem, position: usize) -> String {
    let mut parts = Vec::new();
    match entry.kind {
        EntryKind::Season => parts.push(format!("Episode {}", position + 1)),
        EntryKind::Movie => {
            if !item.contributors.is_empty() {
                parts.push(item.contributors.join(", "));
            }
        }
    }
    if item.duration > 0.0 {
        parts.push(crate::ui::format_time(item.duration));
    }
    parts.join(" · ")
}

fn next_season_name(series: &[Series], target: &SeriesTarget) -> String {
    let count = match target {
        SeriesTarget::Existing(id) => series
            .iter()
            .find(|series| series.id == *id)
            .map(|series| series.entries.iter().filter(|entry| entry.kind == EntryKind::Season).count())
            .unwrap_or(0),
        SeriesTarget::New(_) => 0,
    };
    format!("Season {}", count + 1)
}

fn paths_equal(a: &str, b: &str) -> bool {
    Path::new(a).to_string_lossy().to_lowercase() == Path::new(b).to_string_lossy().to_lowercase()
}

fn file_stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn file_mtime(path: &str) -> Option<u64> {
    std::fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs())
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

fn fresh_id() -> String {
    use std::sync::atomic::AtomicU64;
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0);
    format!("{}-{:04}", nanos, COUNTER.fetch_add(1, Ordering::Relaxed))
}

const PROBE_RETRY: Duration = Duration::from_secs(30);

/// Extract metadata and thumbnails one file at a time. A failed file
/// cools down independently so it cannot block the rest of the library.
pub fn spawn_metadata_worker(shared: std::sync::Arc<crate::state::Shared>) {
    use ffmpeg_next as ffmpeg;
    std::thread::spawn(move || {
        let _ = ffmpeg::init();
        // Failed files are retried on a cooldown a few times per session
        // before being left for the next launch, so a transiently busy or
        // slow file still gets its art without stalling the queue.
        shared.library.refresh_folders();
        let mut attempts = HashMap::new();
        let mut idle: Option<(u64, Instant)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(400));
            // Check the in-memory version frequently, but don't stat every
            // video and thumbnail on disk each tick once the queue is empty.
            let version = shared.library.version();
            if let Some((seen, since)) = idle
                && seen == version && since.elapsed() < PROBE_RETRY
            {
                continue;
            }
            let Some(task) = shared.library.next_probe(&attempts) else {
                idle = Some((version, Instant::now()));
                continue;
            };
            idle = None;
            let attempt = attempts.entry(task.path.clone()).or_insert((0, Instant::now()));
            *attempt = (attempt.0 + 1, Instant::now());
            let mtime = task.mtime;
            // The metadata pass opens the container alone, so a file the
            // video decoder cannot handle still contributes its title and
            // contributors.
            match ffmpeg::format::input(&task.path) {
                Err(error) => {
                    eprintln!("[library] could not probe {}: {error}", task.path);
                    shared.library.apply_probe(
                        &task.path,
                        0.0,
                        None,
                        Vec::new(),
                        Vec::new(),
                        (0, 0),
                        None,
                        None,
                    );
                }
                Ok(input) => {
                    let duration = match input.duration() {
                        micros if micros > 0 => micros as f64 / 1_000_000.0,
                        _ => 0.0,
                    };
                    let mut tags: Vec<(String, String)> = (&input.metadata())
                        .into_iter()
                        .map(|(key, value)| (key.to_string(), value.to_string()))
                        .collect();
                    if let Some(stream) = input.streams().best(ffmpeg::media::Type::Video) {
                        tags.extend(
                            (&stream.metadata())
                                .into_iter()
                                .map(|(key, value)| (key.to_string(), value.to_string())),
                        );
                    }
                    // The container's own title wins; the video stream's is
                    // the fallback.
                    let title = tags
                        .iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case("title"))
                        .map(|(_, value)| value.to_string());
                    let mut genres = Vec::new();
                    for (key, value) in &tags {
                        if key.eq_ignore_ascii_case("genre") {
                            for genre in value.split(',') {
                                let genre = genre.trim();
                                if !genre.is_empty() && !genres.contains(&genre.to_string()) {
                                    genres.push(genre.to_string());
                                }
                            }
                        }
                    }
                    let resolution = input.streams().best(ffmpeg::media::Type::Video).and_then(
                        |stream| {
                            ffmpeg::codec::context::Context::from_parameters(stream.parameters())
                                .and_then(|context| context.decoder().video())
                                .ok()
                                .map(|video| (video.width(), video.height()))
                        },
                    );
                    let (width, height) = resolution.unwrap_or((0, 0));
                    let mut contributors = Vec::new();
                    for (key, value) in &tags {
                        if CONTRIBUTOR_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
                            for name in value.split(';').flat_map(|name| name.split(" / ")) {
                                let name = name.trim();
                                if !name.is_empty() && !contributors.contains(&name.to_string()) {
                                    contributors.push(name.to_string());
                                }
                            }
                        }
                    }
                    contributors.truncate(6);
                    // Not every file carries usable cover art; grab a real
                    // frame instead, walking a few spots before giving up.
                    let mut thumb = None;
                    let mut frame_error = String::new();
                    // Library art is extracted wide so the series hero stays
                    // crisp when it is blown up across the page.
                    match crate::thumbnail::Thumbnailer::open(&task.path).map(|t| t.with_width(640))
                    {
                        Err(error) => frame_error = error,
                        Ok(mut thumbnailer) => {
                            let total = if duration > 0.0 { duration } else { thumbnailer.duration() };
                            if total > 0.0 {
                                for fraction in [0.08, 0.3, 0.55, 0.8] {
                                    if let Ok(frame) = thumbnailer.frame_at(total * fraction) {
                                        thumb = save_png(
                                            shared.library.thumb_path(&task.path).as_deref(),
                                            &frame,
                                        );
                                        if thumb.is_some() {
                                            break;
                                        }
                                    }
                                }
                            }
                            if thumb.is_none() {
                                for at in [5.0, 30.0, 120.0, 300.0] {
                                    if total > 0.0 && at >= total {
                                        break;
                                    }
                                    if let Ok(frame) = thumbnailer.frame_at(at) {
                                        thumb = save_png(
                                            shared.library.thumb_path(&task.path).as_deref(),
                                            &frame,
                                        );
                                        if thumb.is_some() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if thumb.is_none() {
                        if frame_error.is_empty() {
                            eprintln!("[library] no thumbnail for {} (metadata saved)", task.path);
                        } else {
                            eprintln!("[library] no thumbnail for {}: {frame_error}", task.path);
                        }
                    }
                    shared.library.apply_probe(
                        &task.path,
                        duration,
                        title,
                        contributors,
                        genres,
                        (width, height),
                        thumb,
                        mtime,
                    );
                    shared.wake();
                }
            }
        }
    });
}

fn save_png(target: Option<&str>, frame: &crate::thumbnail::PreviewFrame) -> Option<String> {
    let target = target?;
    let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())?;
    // The temp name's extension is not PNG, so the format must be given.
    let temp = PathBuf::from(target).with_extension("png.tmp");
    image.save_with_format(&temp, image::ImageFormat::Png).ok()?;
    std::fs::rename(&temp, target).ok()?;
    Some(target.to_string())
}

/// Words that name generic media buckets rather than a series; a parent
/// folder made only of these does not become the series name.
const BUCKET_WORDS: &[&str] = &[
    "shows", "show", "movies", "movie", "films", "film", "tv", "series", "anime", "videos",
    "video", "media", "library", "collection", "collections", "seasons",
];

/// True when every word of a folder name is a generic bucket word, so
/// "Shows & movies" reads as a container and not a title.
fn is_generic_bucket(name: &str) -> bool {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    !words.is_empty()
        && words
            .iter()
            .all(|word| BUCKET_WORDS.contains(&word.to_lowercase().as_str()))
}

/// The series name a folder suggests: its parent folder's title, unless the
/// parent is a generic bucket like "Shows & movies", in which case the
/// folder's own name is the best guess.
pub fn infer_series_name(folder: &str) -> String {
    let own = crate::library::file_name(folder);
    let parent = Path::new(folder)
        .parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned());
    match parent {
        Some(name) if !is_generic_bucket(&name) => name,
        _ => own,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("era-library-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path, name: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, b"x").unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn the_series_name_infers_from_the_parent_folder() {
        assert_eq!(infer_series_name(r"C:\TV\Frieren\Season 1"), "Frieren");
        // A generic bucket parent falls back to the folder's own name.
        assert_eq!(infer_series_name(r"C:\Media\Shows & movies\Film 2023"), "Film 2023");
        assert_eq!(infer_series_name(r"C:\Media\TV\Show"), "Show");
        assert_eq!(infer_series_name(r"C:\Media\Movies\Heat"), "Heat");
    }

    #[test]
    fn probe_cooldown_does_not_block_other_files() {
        let store = LibraryStore::load(None);
        let dir = temp_dir("probe");
        let first = touch(&dir, "Ep 1.mkv");
        let second = touch(&dir, "Ep 2.mkv");
        store.add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, dir.to_str().unwrap())
            .unwrap();
        let mut attempts = HashMap::from([(first.clone(), (1, Instant::now()))]);
        assert_eq!(store.next_probe(&attempts).unwrap().path, second);
        attempts.insert(second, (4, Instant::now() - PROBE_RETRY));
        assert!(store.next_probe(&attempts).is_none());
        attempts.insert(first.clone(), (1, Instant::now() - PROBE_RETRY));
        assert_eq!(store.next_probe(&attempts).unwrap().path, first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_scan_keeps_saved_progress_and_picks_up_new_files() {
        let dir = temp_dir("refresh");
        let first = touch(&dir, "Ep 1.mkv");
        let store = LibraryStore::load(Some(&dir));
        store.add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, dir.to_str().unwrap()).unwrap();
        store.record_progress(&first, 60.0, 600.0);
        store.flush();
        assert!(!store.pending_progress.load(Ordering::Acquire));
        touch(&dir, "Ep 2.mkv");
        let loaded = LibraryStore::load(Some(&dir));
        assert_eq!(loaded.state.lock().unwrap().series[0].entries[0].items.len(), 1);
        loaded.refresh_folders();
        assert_eq!(loaded.state.lock().unwrap().series[0].entries[0].items.len(), 2);
        assert_eq!(loaded.resume_seconds(&first), Some(60.0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scan_orders_episodes_naturally_and_skips_sidecars() {
        let dir = temp_dir("scan");
        touch(&dir, "note.srt");
        touch(&dir, "Frieren - Episode 10.mkv");
        touch(&dir, "Frieren - Episode 2.mkv");
        touch(&dir, "Frieren - Episode 1.mkv");
        let items = scan_folder(&dir);
        // Natural order, and the prefix every file shares is trimmed.
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["1", "2", "10"]);
        assert_eq!(
            trim_common_prefix(&["Frieren - 01".to_string(), "Frieren - 02".to_string()]),
            ["01".to_string(), "02".to_string()]
        );
        // A single file is never trimmed, and an empty remainder cancels it.
        assert_eq!(
            trim_common_prefix(&["Film".to_string()]),
            ["Film".to_string()]
        );
        assert_eq!(
            trim_common_prefix(&["Show 1".to_string(), "Show".to_string()]),
            ["Show 1".to_string(), "Show".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folders_become_entries_and_progress_stays_registered_only() {
        let store = LibraryStore::load(None);
        let dir = temp_dir("entries");
        let episode = touch(&dir, "Ep 1.mkv");
        store
            .add_folder(&SeriesTarget::New("Frieren".into()), EntryKind::Season, dir.to_str().unwrap())
            .unwrap();
        assert_eq!(store.view().series.len(), 1);
        // Unregistered paths never record progress.
        store.record_progress(r"C:\Elsewhere\film.mkv", 100.0, 1000.0);
        assert_eq!(store.progress_for(r"C:\Elsewhere\film.mkv"), None);
        // Registered paths do, and resume picks a mid-video position up.
        store.record_progress(&episode, 300.0, 1000.0);
        assert_eq!(store.resume_seconds(&episode), Some(300.0));
        // A finished watch restarts from the beginning.
        store.record_progress(&episode, 1000.0, 1000.0);
        assert_eq!(store.resume_seconds(&episode), None);
        assert_eq!(store.continue_watching(10).len(), 0);
        // Nearly nothing watched also restarts.
        store.record_progress(&episode, 2.0, 1000.0);
        assert_eq!(store.resume_seconds(&episode), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rescans_merge_new_and_missing_files() {
        let store = LibraryStore::load(None);
        let dir = temp_dir("rescan");
        touch(&dir, "Ep 1.mkv");
        store
            .add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, dir.to_str().unwrap())
            .unwrap();
        touch(&dir, "Ep 2.mkv");
        {
            let mut guard = store.state.lock().unwrap();
            let entry = &mut guard.series[0].entries[0];
            assert!(rescan(entry));
            assert_eq!(entry.items.len(), 2);
        }
        let series_id = store.view().series[0].id.clone();
        let entry_id = store.view().series[0].entries[0].id.clone();
        store.remove_entry(&series_id, &entry_id);
        assert!(store.view().series[0].entries.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entries_can_be_reordered() {
        let store = LibraryStore::load(None);
        let root = temp_dir("reorder");
        let first = root.join("Season 1");
        let second = root.join("Season 2");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        touch(&first, "Ep 1.mkv");
        touch(&second, "Ep 1.mkv");
        store
            .add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, first.to_str().unwrap())
            .unwrap();
        let series_id = store.view().series[0].id.clone();
        store
            .add_folder(
                &SeriesTarget::Existing(series_id.clone()),
                EntryKind::Season,
                second.to_str().unwrap(),
            )
            .unwrap();
        let before: Vec<String> =
            store.view().series[0].entries.iter().map(|entry| entry.id.clone()).collect();
        let reversed: Vec<String> = before.iter().rev().cloned().collect();
        store.reorder_entries(&series_id, &reversed);
        let after: Vec<String> =
            store.view().series[0].entries.iter().map(|entry| entry.id.clone()).collect();
        assert_eq!(after, reversed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_same_folder_is_not_registered_twice() {
        let store = LibraryStore::load(None);
        let dir = temp_dir("dedupe");
        touch(&dir, "Film.mkv");
        let folder = dir.to_str().unwrap().to_string();
        store
            .add_folder(&SeriesTarget::New("Films".into()), EntryKind::Movie, &folder)
            .unwrap();
        store
            .add_folder(&SeriesTarget::New("Other".into()), EntryKind::Movie, &folder)
            .unwrap();
        assert_eq!(store.view().series.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
