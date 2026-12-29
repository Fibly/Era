//! The media library: series made of season and movie folders, with file
//! metadata, thumbnails and resume positions.
//!
//! Everything persists in one `library.json`: the series tree and a progress
//! entry per registered file, so "continue where you left off" never writes
//! sidecar files next to the user's videos. Thumbnails are extracted to a
//! cache directory managed here as well.

use crate::metadata::{EpisodeUpdate, MetadataTask, Person, Ratings, SeasonItem, TitleMetadata};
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
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub air_date: Option<String>,
    #[serde(default)]
    pub rating: Option<f64>,
    #[serde(default)]
    pub season_number: Option<i32>,
    #[serde(default)]
    pub episode_number: Option<i32>,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub thumb_online: bool,
}

/// A folder inside a series: one season of episodes, or a movie.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub kind: EntryKind,
    pub folder: String,
    pub name: String,
    pub items: Vec<MediaItem>,
    #[serde(default)]
    pub meta: TitleMetadata,
}

/// The parent of seasons and movies.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Series {
    pub id: String,
    pub name: String,
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub meta: TitleMetadata,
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
    // Cache just the active file and the bounded "Continue watching" row.
    // Neither affects the on-disk format or survives a change to the tree.
    #[serde(skip)]
    registration: Option<(u64, String, usize)>,
    #[serde(skip)]
    recent: Option<Recent>,
}

struct Recent {
    version: u64,
    limit: usize,
    cards: Vec<ItemCard>,
}

impl Progress {
    fn resumable(self) -> bool {
        !self.finished && self.position >= MIN_RESUME_SECONDS
            && (self.duration <= 0.0 || self.position < self.duration * FINISHED_RATIO)
    }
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
    pub overview: Option<String>,
    pub episode_number: Option<i32>,
}

#[derive(Clone, Debug, Default)]
pub struct EntryView {
    pub revision: u64,
    pub id: String,
    pub kind: EntryKind,
    pub name: String,
    pub items: Vec<ItemCard>,
    pub overview: Option<String>,
    pub year: Option<i32>,
    pub runtime: Option<f64>,
    pub genres: Vec<String>,
    pub ratings: Ratings,
    pub tagline: Option<String>,
    pub content_rating: Option<String>,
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
    pub overview: Option<String>,
    pub tagline: Option<String>,
    pub year: Option<i32>,
    pub end_year: Option<i32>,
    pub content_rating: Option<String>,
    pub ratings: Ratings,
    pub cast: Vec<Person>,
    pub creators: Vec<Person>,
}

#[derive(Clone, Debug, Default)]
pub struct LibraryView {
    pub series: Vec<SeriesView>,
}

impl LibraryView {
    /// Finds a registered series by name, for matching a new folder's
    /// parent folder to the series it probably belongs to.
    pub fn series_id_by_name(&self, name: &str) -> Option<String> {
        let name = name.trim().to_lowercase();
        if name.is_empty() {
            return None;
        }
        self.series
            .iter()
            .find(|series| series.name.trim().to_lowercase() == name)
            .map(|series| series.id.clone())
    }
}

/// The progress bars and resume buttons for one browser snapshot.
/// Drawing a card never needs the library mutex.
#[derive(Default)]
pub struct ProgressView {
    pub targets: HashMap<String, (String, f64, bool)>,
    pub positions: BTreeMap<String, Progress>,
}

/// First in-progress episode, then the first unplayed one, then a rewatch.
fn resume_target(series: &Series, positions: &BTreeMap<String, Progress>) -> Option<(String, f64, bool)> {
    let mut fresh = None;
    let mut items = series.entries.iter().flat_map(|entry| &entry.items);
    let first = items.clone().next()?;
    for item in &mut items {
        match positions.get(&item.path) {
            Some(progress) if progress.resumable() => return Some((item.path.clone(), progress.position, true)),
            None if fresh.is_none() => fresh = Some(item),
            _ => {}
        }
    }
    Some((fresh.unwrap_or(first).path.clone(), 0.0, false))
}

/// Resume the current pass after a probe instead of rechecking every
/// earlier file on disk before each new episode.
#[derive(Default)]
struct ProbeCursor {
    series: usize,
    entry: usize,
    item: usize,
}

impl ProbeCursor {
    fn next<'a>(&mut self, state: &'a Saved) -> Option<&'a MediaItem> {
        loop {
            let series = state.series.get(self.series)?;
            if let Some(entry) = series.entries.get(self.entry) {
                if let Some(item) = entry.items.get(self.item) {
                    self.item += 1;
                    return Some(item);
                }
                self.item = 0;
                self.entry += 1;
            } else {
                self.item = 0;
                self.entry = 0;
                self.series += 1;
            }
        }
    }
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
    art_dir: Option<PathBuf>,
    state: Mutex<Saved>,
    last_save: Mutex<u128>,
    saving: Mutex<()>,
    pending_progress: AtomicBool,
    progress_version: AtomicU64,
    pub(crate) probe_wake: crate::state::WorkerSignal,
    pub(crate) online_wake: crate::state::WorkerSignal,
    version: AtomicU64,
}

impl LibraryStore {
    pub fn load(data_dir: Option<&Path>) -> Self {
        let path = data_dir.map(|dir| dir.join("library.json"));
        let thumbs_dir = data_dir.map(|dir| dir.join("library").join("thumbs"));
        let art_dir = data_dir.map(|dir| dir.join("library").join("art"));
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
            art_dir,
            state: Mutex::new(saved),
            last_save: Mutex::new(0),
            saving: Mutex::new(()),
            pending_progress: AtomicBool::new(false),
            progress_version: AtomicU64::new(0),
            probe_wake: Default::default(),
            online_wake: Default::default(),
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
            // A disconnected share is not an empty season.
            let Ok(files) = scan_folder_checked(Path::new(&folder)) else { continue };
            let Ok(mut state) = self.state.lock() else { return };
            if let Some(entry) = state.series.iter_mut().flat_map(|series| &mut series.entries)
                .find(|entry| entry.id == id && entry.folder == folder)
                && merge_scan(entry, files)
            {
                changed = true;
                self.bump();
            }
        }
        if changed {
            self.save();
        }
    }

    /// Rescans one registered season folder, merging newly added files and
    /// dropping files that vanished. The folder is read outside the library
    /// lock so a slow network drive cannot stall the rest of the store, and
    /// an unreadable folder leaves the entry untouched instead of emptying it.
    /// Returns true when the entry changed.
    pub fn refresh_entry(&self, series_id: &str, entry_id: &str) -> Result<bool, String> {
        let folder = {
            let state = self.state.lock().map_err(|_| "Library is unavailable")?;
            let entry = state
                .series
                .iter()
                .find(|series| series.id == series_id)
                .and_then(|series| series.entries.iter().find(|entry| entry.id == entry_id))
                .ok_or("That folder is no longer in the library")?;
            if entry.kind != EntryKind::Season {
                return Ok(false);
            }
            entry.folder.clone()
        };
        let files = scan_folder_checked(Path::new(&folder))
            .map_err(|error| format!("Could not read {folder}: {error}"))?;
        let changed = {
            let mut state = self.state.lock().map_err(|_| "Library is unavailable")?;
            let Some(entry) = state
                .series
                .iter_mut()
                .find(|series| series.id == series_id)
                .and_then(|series| series.entries.iter_mut().find(|entry| entry.id == entry_id))
            else {
                return Ok(false);
            };
            if entry.folder != folder || entry.kind != EntryKind::Season {
                return Ok(false);
            }
            let changed = merge_scan(entry, files);
            if changed {
                self.bump();
            }
            changed
        };
        if changed {
            self.save();
        }
        Ok(changed)
    }

    /// Bumped on every change the library page redraws for.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    fn bump(&self) {
        self.version.fetch_add(1, Ordering::Release);
        self.probe_wake.wake();
        self.online_wake.wake();
    }

    /// Where downloaded online artwork is cached.
    pub fn art_dir(&self) -> Option<PathBuf> {
        self.art_dir.clone()
    }

    /// The whole tree as the page draws it. Progress has a separate revision.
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
                    let seasons = series.entries.iter().filter(|e| e.kind == EntryKind::Season).count();
                    let movies = series.entries.iter().filter(|e| e.kind == EntryKind::Movie).count();
                    let movie_only_meta = if seasons == 0 && movies == 1 && series.entries.len() == 1 {
                        series.entries.first().map(|entry| &entry.meta)
                    } else {
                        None
                    };
                    let meta = movie_only_meta.unwrap_or(&series.meta);
                    let name = meta
                        .title
                        .clone()
                        .filter(|title| !title.trim().is_empty())
                        .unwrap_or_else(|| series.name.clone());
                    let thumb = meta
                        .backdrop
                        .clone()
                        .or_else(|| meta.poster.clone())
                        .or_else(|| items.iter().find_map(|item| item.thumb.clone()));
                    let episodes = series
                        .entries
                        .iter()
                        .filter(|e| e.kind == EntryKind::Season)
                        .map(|e| e.items.len())
                        .sum();
                    let local_runtime: f64 = items.iter().map(|item| item.duration).sum();
                    let runtime = if local_runtime > 0.0 {
                        local_runtime
                    } else {
                        meta.runtime.unwrap_or(0.0)
                    };
                    let best_height = items.iter().map(|item| item.height).max().unwrap_or(0);
                    let resolution = match best_height {
                        height if height >= 2160 => "4K".to_string(),
                        height if height >= 1440 => "1440p".to_string(),
                        height if height >= 1080 => "1080p".to_string(),
                        height if height >= 720 => "720p".to_string(),
                        height if height > 0 => format!("{height}p"),
                        _ => String::new(),
                    };
                    let mut local_genres: Vec<String> = Vec::new();
                    let mut contributors: Vec<String> = Vec::new();
                    for item in &items {
                        for genre in &item.genres {
                            if local_genres.len() < 4 && !local_genres.contains(genre) {
                                local_genres.push(genre.clone());
                            }
                        }
                        for name in &item.contributors {
                            if contributors.len() < 12 && !contributors.contains(name) {
                                contributors.push(name.clone());
                            }
                        }
                    }
                    let genres = if meta.genres.is_empty() {
                        local_genres
                    } else {
                        meta.genres.iter().take(4).cloned().collect()
                    };
                    SeriesView {
                        id: series.id.clone(),
                        name,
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
                            .map(|entry| {
                                let entry_meta = &entry.meta;
                                let entry_name = if entry.kind == EntryKind::Movie {
                                    entry_meta
                                        .title
                                        .clone()
                                        .filter(|title| !title.trim().is_empty())
                                        .unwrap_or_else(|| entry.name.clone())
                                } else {
                                    entry.name.clone()
                                };
                                EntryView {
                                    revision: self.version(),
                                    id: entry.id.clone(),
                                    kind: entry.kind,
                                    name: entry_name,
                                    overview: entry_meta.overview.clone(),
                                    year: entry_meta.year,
                                    runtime: entry_meta.runtime,
                                    genres: entry_meta.genres.clone(),
                                    ratings: entry_meta.ratings.clone(),
                                    tagline: entry_meta.tagline.clone(),
                                    content_rating: entry_meta.content_rating.clone(),
                                    items: entry
                                        .items
                                        .iter()
                                        .enumerate()
                                        .map(|(position, item)| {
                                            let thumb = match entry.kind {
                                                EntryKind::Movie => entry_meta
                                                    .backdrop
                                                    .clone()
                                                    .or_else(|| entry_meta.poster.clone())
                                                    .or_else(|| item.thumb.clone()),
                                                EntryKind::Season => item.thumb.clone(),
                                            };
                                            ItemCard {
                                                path: item.path.clone(),
                                                title: item.name.clone(),
                                                detail: card_detail(entry, item, position),
                                                thumb,
                                                overview: item.overview.clone(),
                                                episode_number: item.episode_number,
                                            }
                                        })
                                        .collect(),
                                }
                            })
                            .collect(),
                        overview: meta.overview.clone(),
                        tagline: meta.tagline.clone(),
                        year: meta.year,
                        end_year: meta.end_year,
                        content_rating: meta.content_rating.clone(),
                        ratings: meta.ratings.clone(),
                        cast: meta.cast.clone(),
                        creators: meta.creators.clone(),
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
        // Build the candidate before taking the tree lock. A slow drive
        // must not block progress, thumbnails or other library readers.
        let mut entry = match kind {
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
                        overview: None,
                        air_date: None,
                        rating: None,
                        season_number: None,
                        episode_number: None,
                        online: false,
                        thumb_online: false,
                    }],
                    meta: TitleMetadata::default(),
                }
            }
            _ => {
                if !path_buf.is_dir() {
                    return Err(format!("Not a folder: {path}"));
                }
                let items = scan_folder_checked(&path_buf)
                    .map_err(|error| format!("Could not read {path}: {error}"))?;
                Entry {
                    id: fresh_id(),
                    kind,
                    folder: path.to_string(),
                    name: crate::library::file_name(path),
                    items,
                    meta: TitleMetadata::default(),
                }
            }
        };
        let mut state = self.state.lock().map_err(|_| "Library is unavailable")?;
        // Refreshing an existing path keeps it where it is. Reuse the scan.
        if let Some(existing) = state.series.iter_mut().flat_map(|series| &mut series.entries)
            .find(|existing| paths_equal(&existing.folder, path))
        {
            existing.kind = kind;
            if kind == EntryKind::Season {
                merge_scan(existing, entry.items);
            }
            self.bump();
            drop(state);
            self.save();
            return Ok(());
        }
        if kind == EntryKind::Season {
            let lower = entry.name.to_ascii_lowercase();
            if !lower.contains("season") && !lower.contains("special") {
                entry.name = next_season_name(&state.series, target);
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
                    meta: TitleMetadata::default(),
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
                    series.meta.fetched = false;
                    series.meta.matched = false;
                    for entry in &mut series.entries {
                        entry.meta.fetched = false;
                        entry.meta.matched = false;
                    }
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

    pub fn progress_version(&self) -> u64 {
        self.progress_version.load(Ordering::Acquire)
    }

    /// Called by the browser worker, never from a paint callback.
    pub fn progress_view(&self) -> ProgressView {
        let Ok(state) = self.state.lock() else { return ProgressView::default() };
        let targets = state.series.iter().filter_map(|series| {
            let target = resume_target(series, &state.progress)?;
            Some((series.id.clone(), target))
        }).collect();
        ProgressView { targets, positions: state.progress.clone() }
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
            self.bump();
            thumbs
        };
        // Bump and save even when no thumbnails existed: skipping the save
        // used to resurrect the series after a restart.
        for thumb in thumbs {
            let _ = std::fs::remove_file(thumb);
        }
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
            self.bump();
            thumbs
        };
        for thumb in thumbs {
            let _ = std::fs::remove_file(thumb);
        }
        self.save();
    }

    /// Records where a registered video stopped. Unregistered files are
    /// ignored so ordinary "open file" playback stays sidecar-free.
    pub fn record_progress(&self, path: &str, position: f64, duration: f64) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let version = self.version();
        let registrations = match &state.registration {
            Some((v, file, count)) if *v == version && file == path => *count,
            _ => {
                let found = state.series.iter().flat_map(|series| &series.entries)
                    .flat_map(|entry| &entry.items).filter(|item| item.path == path).count();
                state.registration = Some((version, path.to_owned(), found));
                found
            }
        };
        if registrations == 0 {
            return;
        }
        let finished = duration > 0.0 && position >= duration * FINISHED_RATIO;
        let now = unix_seconds();
        let next = Progress { position, duration, updated: now, finished };
        let previous = state.progress.get(path).copied().unwrap_or_default();
        if previous.position == position && previous.duration == duration && previous.finished == finished {
            return;
        }
        // Cards hold metadata only. Advancing the most recent item cannot
        // change their order, and the progress bars are always read live.
        if previous.resumable() != next.resumable()
            || (next.resumable() && (now < previous.updated
                || (now > previous.updated && (registrations > 1 || state.recent.as_ref()
                    .and_then(|recent| recent.cards.first()).is_some_and(|card| card.path != path)))))
        {
            state.recent = None;
        }
        if let Some(entry) = state.progress.get_mut(path) {
            *entry = next;
        } else {
            state.progress.insert(path.to_owned(), next);
        }
        self.pending_progress.store(true, Ordering::Release);
        self.progress_version.fetch_add(1, Ordering::Release);
        let changed = previous.finished != finished
            || (previous.position - position).abs() > 0.25
            || now.saturating_sub(previous.updated) >= 5;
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
        progress.resumable().then_some(progress.position)
    }

    /// Videos to offer in the "Continue watching" row, newest activity first.
    pub fn continue_watching(&self, limit: usize) -> Vec<ItemCard> {
        if limit == 0 {
            return Vec::new();
        }
        let Ok(mut state) = self.state.lock() else {
            return Vec::new();
        };
        let version = self.version();
        if let Some(recent) = &state.recent
            && recent.version == version && recent.limit >= limit
        {
            return recent.cards[..limit.min(recent.cards.len())].to_vec();
        }
        // Rank references first. Ties retain the original series/episode
        // order, including when multiple events share the same second.
        let mut candidates = Vec::new();
        for series in &state.series {
            for entry in &series.entries {
                for item in &entry.items {
                    if let Some(progress) = state.progress.get(&item.path)
                        && progress.resumable()
                    {
                        let key = (std::cmp::Reverse(progress.updated), candidates.len());
                        candidates.push((key, item, &series.name));
                    }
                }
            }
        }
        if candidates.len() > limit {
            candidates.select_nth_unstable_by_key(limit, |(key, ..)| *key);
            candidates.truncate(limit);
        }
        candidates.sort_unstable_by_key(|(key, ..)| *key);
        let cards: Vec<_> = candidates.into_iter().map(|(_, item, series)| ItemCard {
            path: item.path.clone(),
            title: item.name.clone(),
            detail: series.clone(),
            thumb: item.thumb.clone(),
            overview: item.overview.clone(),
            episode_number: item.episode_number,
        }).collect();
        if limit <= CONTINUE_LIMIT {
            state.recent = Some(Recent { version, limit, cards: cards.clone() });
        }
        cards
    }

    /// Copy only the fields needed for file checks. Never hold the
    /// library mutex while checking the video or its thumbnail on disk.
    fn next_probe(
        &self,
        cursor: &mut ProbeCursor,
        attempts: &HashMap<String, (u8, Instant)>,
    ) -> Option<ProbeTask> {
        loop {
            let (path, probed, thumb, online, modified) = {
                let state = self.state.lock().ok()?;
                let item = cursor.next(&state)?;
                if let Some((count, last)) = attempts.get(&item.path)
                    && (*count >= 4 || last.elapsed() < PROBE_RETRY)
                {
                    continue;
                }
                (item.path.clone(), item.probed, item.thumb.clone(), item.thumb_online, item.thumb_mtime)
            };
            if probed && online && thumb.as_deref().is_some_and(|p| Path::new(p).is_file()) {
                continue;
            }
            let mtime = file_mtime(&path);
            let current = probed && !online && mtime.is_some() && modified == mtime
                && thumb.as_deref().is_some_and(|p| Path::new(p).is_file());
            if !current {
                return Some(ProbeTask { path, mtime });
            }
        }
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
            if let Some(title) = title.filter(|title| !title.trim().is_empty())
                && !item.online
            {
                item.name = title.trim().to_string();
            }
            if !contributors.is_empty() {
                item.contributors = contributors;
            }
            if thumb.is_some() && !item.thumb_online {
                item.thumb = thumb;
                item.thumb_mtime = mtime;
            }
        }
        self.bump();
        self.save();
    }

    pub fn metadata_tasks(&self) -> Vec<MetadataTask> {
        let Ok(state) = self.state.lock() else {
            return Vec::new();
        };
        let mut tasks = Vec::new();
        for series in &state.series {
            let has_seasons = series.entries.iter().any(|entry| entry.kind == EntryKind::Season);
            if has_seasons && !series.meta.fetched {
                let mut hints = Vec::new();
                for entry in series.entries.iter().filter(|entry| entry.kind == EntryKind::Season) {
                    for hint in path_hints(&entry.folder) {
                        if !hints.contains(&hint) {
                            hints.push(hint);
                        }
                    }
                }
                tasks.push(MetadataTask::Series {
                    series_id: series.id.clone(),
                    name: series.name.clone(),
                    hints,
                });
            }
            let mut season_ordinal = 0;
            for entry in &series.entries {
                match entry.kind {
                    EntryKind::Movie if !entry.meta.fetched => {
                        let path = entry
                            .items
                            .first()
                            .map(|item| item.path.clone())
                            .unwrap_or_else(|| entry.folder.clone());
                        tasks.push(MetadataTask::Movie {
                            series_id: series.id.clone(),
                            entry_id: entry.id.clone(),
                            name: entry.name.clone(),
                            hints: path_hints(&path),
                            path,
                        });
                    }
                    EntryKind::Season => {
                        season_ordinal += 1;
                        if !series.meta.fetched || !series.meta.matched || entry.meta.fetched {
                            continue;
                        }
                        let Some(tmdb_id) = series.meta.tmdb_id else {
                            continue;
                        };
                        let season_number = entry
                            .meta
                            .season_number
                            .or_else(|| crate::metadata::parse_season_number(&entry.name))
                            .or_else(|| {
                                crate::metadata::parse_season_number(&crate::library::file_name(&entry.folder))
                            })
                            .unwrap_or(season_ordinal);
                        let items = entry
                            .items
                            .iter()
                            .map(|item| SeasonItem { path: item.path.clone(), name: item.name.clone() })
                            .collect();
                        tasks.push(MetadataTask::Season {
                            series_id: series.id.clone(),
                            entry_id: entry.id.clone(),
                            tmdb_id,
                            season_number,
                            items,
                        });
                    }
                    EntryKind::Movie => {}
                }
            }
        }
        tasks
    }

    pub fn retry_metadata(&self, has_tmdb: bool, has_omdb: bool) {
        let needs_omdb = |meta: &TitleMetadata| {
            has_omdb
                && meta.source.as_deref() == Some("tmdb")
                && meta.ratings.rotten_tomatoes.is_none()
                && meta.ratings.metacritic.is_none()
        };
        let changed = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let mut changed = false;
            for series in &mut state.series {
                let has_seasons = series.entries.iter().any(|entry| entry.kind == EntryKind::Season);
                let retry_series = series.meta.fetched
                    && (!series.meta.matched
                        || (series.meta.tmdb_id.is_none() && (has_seasons || has_tmdb))
                        || (has_tmdb && needs_omdb(&series.meta)));
                if has_seasons && retry_series {
                    series.meta.fetched = false;
                    series.meta.matched = false;
                    changed = true;
                }
                let series_ready = !retry_series
                    && series.meta.fetched
                    && series.meta.matched
                    && series.meta.tmdb_id.is_some();
                for entry in &mut series.entries {
                    let retry = match entry.kind {
                        EntryKind::Movie => {
                            entry.meta.fetched
                                && (!entry.meta.matched
                                    || (has_tmdb && entry.meta.tmdb_id.is_none())
                                    || (has_tmdb && needs_omdb(&entry.meta)))
                        }
                        EntryKind::Season => {
                            series_ready && entry.meta.fetched && !entry.meta.matched
                        }
                    };
                    if retry {
                        entry.meta.fetched = false;
                        changed = true;
                    }
                }
            }
            changed
        };
        if changed {
            self.bump();
            self.save();
        }
    }

    pub fn apply_series_metadata(&self, series_id: &str, meta: TitleMetadata) {
        let applied = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let Some(series) = state.series.iter_mut().find(|series| series.id == series_id) else {
                return;
            };
            let previous_tmdb = series.meta.tmdb_id;
            let tmdb_changed = previous_tmdb != meta.tmdb_id;
            series.meta = meta;
            let matched_tmdb = series.meta.matched && series.meta.tmdb_id.is_some();
            if !matched_tmdb || tmdb_changed {
                for entry in &mut series.entries {
                    if entry.kind == EntryKind::Season {
                        let season_number = entry.meta.season_number;
                        entry.meta = TitleMetadata {
                            season_number,
                            fetched: !matched_tmdb,
                            ..Default::default()
                        };
                    }
                }
            }
            true
        };
        if applied {
            self.bump();
            self.save();
        }
    }

    pub fn apply_movie_metadata(&self, series_id: &str, entry_id: &str, meta: TitleMetadata) {
        let applied = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let Some(entry) = state
                .series
                .iter_mut()
                .find(|series| series.id == series_id)
                .and_then(|series| series.entries.iter_mut().find(|entry| entry.id == entry_id))
            else {
                return;
            };
            if entry.kind != EntryKind::Movie {
                return;
            }
            entry.meta = meta;
            if entry.meta.matched
                && let Some(title) = entry
                    .meta
                    .title
                    .clone()
                    .filter(|title| !title.trim().is_empty())
            {
                entry.name = title.clone();
                if let Some(item) = entry.items.first_mut() {
                    item.name = title;
                    item.online = true;
                }
            }
            true
        };
        if applied {
            self.bump();
            self.save();
        }
    }

    pub fn apply_season_metadata(
        &self,
        series_id: &str,
        entry_id: &str,
        meta: TitleMetadata,
        updates: BTreeMap<String, EpisodeUpdate>,
    ) {
        let applied = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let Some(entry) = state
                .series
                .iter_mut()
                .find(|series| series.id == series_id)
                .and_then(|series| series.entries.iter_mut().find(|entry| entry.id == entry_id))
            else {
                return;
            };
            if entry.kind != EntryKind::Season {
                return;
            }
            let matched = meta.matched;
            entry.meta = meta;
            let season_number = entry.meta.season_number;
            if matched {
                for item in &mut entry.items {
                    let Some(update) = updates.get(&item.path) else {
                        continue;
                    };
                    item.online = true;
                    if let Some(title) = update.title.clone().filter(|title| !title.trim().is_empty()) {
                        item.name = title;
                    }
                    item.overview = update.overview.clone();
                    item.air_date = update.air_date.clone();
                    item.rating = update.rating;
                    item.episode_number = update.episode_number;
                    item.season_number = season_number;
                    if let Some(still) = &update.still {
                        item.thumb = Some(still.clone());
                        item.thumb_online = true;
                        item.thumb_mtime = None;
                    }
                }
            }
            true
        };
        if applied {
            self.bump();
            self.save();
        }
    }

    /// Forces a pending progress write, called when playback changes hands.
    pub fn flush(&self) {
        // A writer may already have taken the pending snapshot. Wait for
        // its rename before deciding whether a newer tick needs a write.
        let Ok(writer) = self.saving.lock() else { return };
        let pending = self.pending_progress.load(Ordering::Acquire);
        drop(writer);
        if pending {
            self.save();
        }
    }

    fn save(&self) {
        // Only writers share the temporary file. Release the tree before
        // touching the filesystem so readers never wait for disk I/O.
        let Ok(_saving) = self.saving.lock() else { return };
        if let Ok(mut slot) = self.last_save.lock() {
            *slot = now_millis();
        }
        let Some(path) = &self.path else {
            return;
        };
        let Ok(state) = self.state.lock() else { return };
        let Ok(text) = serde_json::to_vec_pretty(&*state) else { return };
        self.pending_progress.store(false, Ordering::Release);
        drop(state);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, text).and_then(|_| std::fs::rename(&temp, path)).is_err() {
            self.pending_progress.store(true, Ordering::Release);
        }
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
#[cfg(test)]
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
    let mut known: HashMap<_, _> = entry.items.drain(..)
        .map(|item| (item.path.clone(), item)).collect();
    let mut membership_changed = scanned.len() != known.len();
    let mut items = Vec::with_capacity(scanned.len());
    let mut changed = membership_changed;
    for item in scanned {
        match known.remove(&item.path) {
            Some(mut existing) => {
                if !existing.probed && existing.name != item.name {
                    existing.name = item.name;
                    changed = true;
                }
                items.push(existing);
            }
            None => {
                membership_changed = true;
                changed = true;
                items.push(item);
            }
        }
    }
    entry.items = items;
    if membership_changed && entry.kind == EntryKind::Season {
        entry.meta.fetched = false;
        entry.meta.matched = false;
    }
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
#[cfg(test)]
fn scan_folder(folder: &Path) -> Vec<MediaItem> {
    scan_folder_checked(folder).unwrap_or_default()
}

/// Report unreadable folders so a failed scan cannot erase the saved entries.
fn scan_folder_checked(folder: &Path) -> std::io::Result<Vec<MediaItem>> {
    let entries = std::fs::read_dir(folder)?;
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
    files.sort_by_cached_key(|path| crate::library::natural_key(&file_stem(path)));
    let stems: Vec<String> = files.iter().map(|path| file_stem(path)).collect();
    let names = trim_common_prefix(&stems);
    Ok(files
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
            overview: None,
            air_date: None,
            rating: None,
            season_number: None,
            episode_number: None,
            online: false,
            thumb_online: false,
        })
        .collect())
}

fn card_detail(entry: &Entry, item: &MediaItem, position: usize) -> String {
    let mut parts = Vec::new();
    match entry.kind {
        EntryKind::Season => {
            let episode = item.episode_number.unwrap_or(position as i32 + 1);
            let season = item.season_number.or(entry.meta.season_number);
            match season {
                Some(0) => parts.push(format!("Special {episode}")),
                Some(season) => parts.push(format!("S{season} E{episode}")),
                None => parts.push(format!("Episode {episode}")),
            }
            if let Some(air_date) = item.air_date.as_deref().filter(|date| !date.is_empty()) {
                parts.push(air_date.to_string());
            }
        }
        EntryKind::Movie => {
            if let Some(year) = entry.meta.year {
                parts.push(year.to_string());
            }
            if !item.contributors.is_empty() {
                parts.push(item.contributors.join(", "));
            } else if !entry.meta.creators.is_empty() {
                let names: Vec<&str> = entry.meta.creators.iter().take(2).map(|person| person.name.as_str()).collect();
                parts.push(names.join(", "));
            }
        }
    }
    if let Some(rating) = item.rating {
        parts.push(format!("★ {rating:.1}"));
    }
    if item.duration > 0.0 {
        parts.push(crate::ui::format_time(item.duration));
    }
    parts.join(" · ")
}

fn path_hints(path: &str) -> Vec<String> {
    let mut hints = Vec::new();
    let path = Path::new(path);
    for part in [path.file_name(), path.parent().and_then(Path::file_name)] {
        if let Some(name) = part.map(|name| name.to_string_lossy().into_owned())
            && !name.is_empty()
            && !hints.contains(&name)
        {
            hints.push(name);
        }
    }
    hints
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
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        Path::new(a) == Path::new(b)
    }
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
        let _ = media_playback_engine::init_ffmpeg();
        // Failed files are retried on a cooldown a few times per session
        // before being left for the next launch, so a transiently busy or
        // slow file still gets its art without stalling the queue.
        shared.library.refresh_folders();
        let mut attempts = HashMap::new();
        let mut cursor = ProbeCursor::default();
        let mut pass_version = shared.library.version();
        let mut delay = Duration::ZERO;
        while shared.library.probe_wake.wait(Some(delay)) {
            // Keep the per-file throttle even during a burst of edits.
            std::thread::sleep(Duration::from_millis(400));
            let version = shared.library.version();
            delay = Duration::ZERO;
            let Some(task) = shared.library.next_probe(&mut cursor, &attempts) else {
                // Folder edits can move an item before the cursor. Give it
                // another pass before idling when the tree has changed.
                cursor = ProbeCursor::default();
                if pass_version == version {
                    delay = PROBE_RETRY;
                }
                pass_version = version;
                continue;
            };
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

    /// Repeated progress updates during playback, with the library open.
    /// No disk writes or FFmpeg work in the timed region.
    #[test]
    #[ignore = "Run with --release and --nocapture"]
    fn measure_library_progress() {
        let store = LibraryStore::load(None);
        let mut items = Vec::new();
        let mut state = store.state.lock().unwrap();
        for i in 0..20_000 {
            let mut item: MediaItem = serde_json::from_str(r#"{"name":"Episode","path":""}"#).unwrap();
            item.path = format!("videos/episode-{i}.mp4");
            if i % 10 == 0 {
                state.progress.insert(item.path.clone(), Progress {
                    position: 20.0, duration: 600.0, updated: i, finished: false,
                });
            }
            items.push(item);
        }
        let last = items.last().unwrap().path.clone();
        state.series.push(Series {
            id: "show".into(), name: "Show".into(), meta: TitleMetadata::default(),
            entries: vec![Entry {
                id: "entry".into(), kind: EntryKind::Season, folder: "videos".into(),
                name: "Episodes".into(), items, meta: TitleMetadata::default(),
            }],
        });
        drop(state);
        let mut update = Vec::new();
        let mut recent = Vec::new();
        for i in 0..60 {
            let start = Instant::now();
            store.record_progress(&last, 100.0 + f64::from(i), 600.0);
            let elapsed = start.elapsed();
            let start = Instant::now();
            let cards = store.continue_watching(CONTINUE_LIMIT);
            if i >= 10 {
                recent.push(start.elapsed().as_secs_f64() * 1000.0);
                update.push(elapsed.as_secs_f64() * 1000.0);
            }
            assert_eq!(cards.len(), CONTINUE_LIMIT);
            assert_eq!(cards[0].path, last);
        }
        for (name, mut times) in [("Progress", update), ("Continue watching", recent)] {
            times.sort_by(f64::total_cmp);
            eprintln!("20,000 items, {name} median {:.6} ms, p95 {:.6} ms", times[24], times[47]);
        }
    }

    #[test]
    fn progress_cache_tracks_membership_order_metadata_and_completion() {
        let dir = temp_dir("progress-cache");
        let store = LibraryStore::load(Some(&dir));
        let first = touch(&dir, "Episode 1.mp4");
        let second = touch(&dir, "Episode 2.mp4");
        store.record_progress(&first, 40.0, 100.0);
        assert!(store.continue_watching(2).is_empty());
        store.add_folder(&SeriesTarget::New("Series".into()), EntryKind::Season, dir.to_str().unwrap()).unwrap();
        store.record_progress(&first, 41.0, 100.0);
        store.record_progress(&second, 42.0, 100.0);
        // Force equal timestamps and check stable tie breaking at the limit.
        for progress in store.state.lock().unwrap().progress.values_mut() {
            progress.updated = 1;
        }
        assert_eq!(store.continue_watching(1)[0].path, first);
        assert_eq!(store.continue_watching(2)[1].path, second);
        assert!(store.continue_watching(0).is_empty());
        store.record_progress(&second, 43.0, 100.0);
        assert_eq!(store.continue_watching(1)[0].path, second);
        let series = store.view().series.remove(0);
        store.rename_series(&series.id, "Renamed");
        assert_eq!(store.continue_watching(1)[0].detail, "Renamed");
        store.record_progress(&second, 99.0, 100.0);
        assert_eq!(store.continue_watching(2).len(), 1);
        store.record_progress(&first, 1.0, 100.0);
        assert!(store.continue_watching(2).is_empty());
        store.record_progress(&first, 48.0, 100.0);
        store.remove_entry(&series.id, &series.entries[0].id);
        store.record_progress(&first, 49.0, 100.0);
        assert_eq!(store.resume_seconds(&first), Some(48.0));
        assert!(store.continue_watching(2).is_empty());
        store.flush();
        let saved = std::fs::read_to_string(dir.join("library.json")).unwrap();
        assert!(!saved.contains("\"registration\"") && !saved.contains("\"recent\""));
        assert_eq!(LibraryStore::load(Some(&dir)).resume_seconds(&first), Some(48.0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unavailable_drive_does_not_empty_the_library() {
        let dir = temp_dir("missing-drive");
        let store = LibraryStore::load(None);
        let file = touch(&dir, "Episode 1.mp4");
        store.add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, dir.to_str().unwrap()).unwrap();
        store.record_progress(&file, 60.0, 500.0);
        std::fs::remove_dir_all(dir).unwrap();
        store.refresh_folders();
        assert_eq!(store.continue_watching(1)[0].path, file);
    }

    #[test]
    fn a_failed_write_can_be_retried_without_another_tick() {
        let dir = temp_dir("retry-progress");
        let file = touch(&dir, "Episode 1.mp4");
        let store = LibraryStore::load(Some(&dir));
        store.add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, dir.to_str().unwrap()).unwrap();
        let blocked = dir.join("library.json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        store.record_progress(&file, 45.0, 120.0);
        store.flush();
        assert!(store.pending_progress.load(Ordering::Acquire));
        std::fs::remove_dir(blocked).unwrap();
        store.flush();
        assert_eq!(LibraryStore::load(Some(&dir)).resume_seconds(&file), Some(45.0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn file_identity_respects_platform_case_rules() {
        assert_eq!(paths_equal("Film.mkv", "film.mkv"), cfg!(windows));
        assert!(paths_equal("Shows/Film.mkv", "Shows/Film.mkv"));
    }

    #[test]
    fn the_series_name_infers_from_the_parent_folder() {
        assert_eq!(infer_series_name("C:/TV/Frieren/Season 1"), "Frieren");
        // A generic bucket parent falls back to the folder's own name.
        assert_eq!(infer_series_name("C:/Media/Shows & movies/Film 2023"), "Film 2023");
        assert_eq!(infer_series_name("C:/Media/TV/Show"), "Show");
        assert_eq!(infer_series_name("C:/Media/Movies/Heat"), "Heat");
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
        assert_eq!(store.next_probe(&mut ProbeCursor::default(), &attempts).unwrap().path, second);
        attempts.insert(second, (4, Instant::now() - PROBE_RETRY));
        assert!(store.next_probe(&mut ProbeCursor::default(), &attempts).is_none());
        attempts.insert(first.clone(), (1, Instant::now() - PROBE_RETRY));
        assert_eq!(store.next_probe(&mut ProbeCursor::default(), &attempts).unwrap().path, first);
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
    fn refreshing_a_season_picks_up_added_and_removed_files() {
        let store = LibraryStore::load(None);
        let dir = temp_dir("refresh-entry");
        let first = touch(&dir, "Ep 1.mkv");
        let second = touch(&dir, "Ep 2.mkv");
        store
            .add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, dir.to_str().unwrap())
            .unwrap();
        let series_id = store.view().series[0].id.clone();
        let entry_id = store.view().series[0].entries[0].id.clone();
        // Nothing changed on disk yet, so a refresh reports no change.
        assert_eq!(store.refresh_entry(&series_id, &entry_id), Ok(false));
        std::fs::remove_file(&first).unwrap();
        let third = touch(&dir, "Ep 3.mkv");
        assert_eq!(store.refresh_entry(&series_id, &entry_id), Ok(true));
        let kept: Vec<String> = store.state.lock().unwrap().series[0].entries[0]
            .items
            .iter()
            .map(|item| item.path.clone())
            .collect();
        assert_eq!(kept, vec![second, third]);
        // A folder that disappeared reports an error instead of emptying the
        // season.
        let _ = std::fs::remove_dir_all(&dir);
        assert!(store.refresh_entry(&series_id, &entry_id).is_err());
        assert_eq!(store.state.lock().unwrap().series[0].entries[0].items.len(), 2);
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

    #[test]
    fn metadata_tasks_and_results_enrich_series_and_episodes() {
        let store = LibraryStore::load(None);
        let root = temp_dir("metadata");
        let season = root.join("Show (2023)").join("Season 1");
        std::fs::create_dir_all(&season).unwrap();
        let first = touch(&season, "Show - 01.mkv");
        let second = touch(&season, "Show - 02.mkv");
        store
            .add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, season.to_str().unwrap())
            .unwrap();
        let series_id = store.view().series[0].id.clone();
        let entry_id = store.view().series[0].entries[0].id.clone();
        let tasks = store.metadata_tasks();
        assert!(tasks.iter().any(|task| matches!(
            task,
            MetadataTask::Series { series_id: id, hints, .. }
                if id == &series_id && hints.iter().any(|hint| hint.contains("Show (2023)"))
        )));
        let still = touch(&root, "still.jpg");
        store.apply_series_metadata(
            &series_id,
            TitleMetadata {
                tmdb_id: Some(42),
                imdb_id: Some("tt1".into()),
                title: Some("Show".into()),
                overview: Some("Overview".into()),
                year: Some(2023),
                end_year: Some(2024),
                content_rating: Some("TV-14".into()),
                genres: vec!["Drama".into()],
                ratings: Ratings { tmdb: Some(8.2), imdb: Some(8.4), ..Default::default() },
                backdrop: Some("backdrop.jpg".into()),
                poster: Some("poster.jpg".into()),
                cast: vec![Person { name: "Actor".into(), character: Some("Hero".into()), ..Default::default() }],
                fetched: true,
                matched: true,
                ..Default::default()
            },
        );
        let view = store.view();
        let series = &view.series[0];
        assert_eq!(series.name, "Show");
        assert_eq!(series.thumb.as_deref(), Some("backdrop.jpg"));
        assert_eq!(series.overview.as_deref(), Some("Overview"));
        assert_eq!(series.end_year, Some(2024));
        assert_eq!(series.cast[0].character.as_deref(), Some("Hero"));
        let season_task = store
            .metadata_tasks()
            .into_iter()
            .find_map(|task| match task {
                MetadataTask::Season { entry_id: id, season_number, items, .. } if id == entry_id => {
                    Some((season_number, items))
                }
                _ => None,
            })
            .expect("season task after series match");
        assert_eq!(season_task.0, 1);
        assert_eq!(season_task.1.len(), 2);
        store.apply_season_metadata(
            &series_id,
            &entry_id,
            TitleMetadata {
                tmdb_id: Some(42),
                season_number: Some(1),
                fetched: true,
                matched: true,
                ..Default::default()
            },
            BTreeMap::from([
                (
                    first.clone(),
                    EpisodeUpdate {
                        title: Some("Pilot".into()),
                        overview: Some("First episode".into()),
                        air_date: Some("2023-01-01".into()),
                        rating: Some(8.5),
                        still: Some(still.clone()),
                        episode_number: Some(1),
                    },
                ),
                (
                    second.clone(),
                    EpisodeUpdate {
                        title: Some("Second".into()),
                        episode_number: Some(2),
                        ..Default::default()
                    },
                ),
            ]),
        );
        let view = store.view();
        let entry = &view.series[0].entries[0];
        assert_eq!(entry.items[0].title, "Pilot");
        assert!(entry.items[0].detail.contains("S1 E1"));
        assert!(entry.items[0].detail.contains("2023-01-01"));
        assert_eq!(entry.items[0].overview.as_deref(), Some("First episode"));
        assert_eq!(entry.items[0].thumb.as_deref(), Some(still.as_str()));
        assert_eq!(entry.items[1].title, "Second");
        assert!(store.metadata_tasks().iter().all(|task| !matches!(task, MetadataTask::Season { .. })));
        store.apply_probe(
            &first,
            1440.0,
            Some("Container title".into()),
            Vec::new(),
            Vec::new(),
            (1920, 1080),
            Some("local.png".into()),
            None,
        );
        let view = store.view();
        let item = &view.series[0].entries[0].items[0];
        assert_eq!(item.title, "Pilot");
        assert_eq!(item.thumb.as_deref(), Some(still.as_str()));
        assert_eq!(view.series[0].resolution, "1080p");
        let loaded = store.state.lock().unwrap();
        let stored = &loaded.series[0].entries[0].items[0];
        assert!(stored.online);
        assert!(stored.thumb_online);
        assert_eq!(stored.duration, 1440.0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn retry_unmatched_metadata_reschedules_series_seasons_and_movies() {
        let store = LibraryStore::load(None);
        let root = temp_dir("retry");
        let season = root.join("Show").join("Season 1");
        std::fs::create_dir_all(&season).unwrap();
        touch(&season, "Ep 1.mkv");
        store
            .add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, season.to_str().unwrap())
            .unwrap();
        let series_id = store.view().series[0].id.clone();
        let entry_id = store.view().series[0].entries[0].id.clone();
        store.apply_series_metadata(
            &series_id,
            TitleMetadata { fetched: true, matched: false, ..Default::default() },
        );
        assert!(store.metadata_tasks().is_empty());
        store.retry_metadata(false, false);
        assert!(store.metadata_tasks().iter().any(|task| matches!(task, MetadataTask::Series { .. })));
        store.apply_series_metadata(
            &series_id,
            TitleMetadata { tmdb_id: Some(7), fetched: true, matched: true, ..Default::default() },
        );
        assert!(store
            .metadata_tasks()
            .iter()
            .any(|task| matches!(task, MetadataTask::Season { season_number: 1, .. })));
        store.apply_season_metadata(
            &series_id,
            &entry_id,
            TitleMetadata {
                tmdb_id: Some(7),
                season_number: Some(1),
                fetched: true,
                matched: false,
                ..Default::default()
            },
            BTreeMap::new(),
        );
        assert!(store.metadata_tasks().is_empty());
        store.retry_metadata(false, false);
        assert!(store
            .metadata_tasks()
            .iter()
            .any(|task| matches!(task, MetadataTask::Season { season_number: 1, .. })));
        let movie_dir = root.join("Film (2010)");
        std::fs::create_dir_all(&movie_dir).unwrap();
        touch(&movie_dir, "Film.mkv");
        store
            .add_folder(&SeriesTarget::New("Film".into()), EntryKind::Movie, movie_dir.to_str().unwrap())
            .unwrap();
        let movie_series_id = store.view().series.iter().find(|series| series.name == "Film").unwrap().id.clone();
        let movie_entry_id = store
            .view()
            .series
            .iter()
            .find(|series| series.id == movie_series_id)
            .unwrap()
            .entries[0]
            .id
            .clone();
        assert!(store
            .metadata_tasks()
            .iter()
            .any(|task| matches!(task, MetadataTask::Movie { entry_id, .. } if entry_id == &movie_entry_id)));
        store.apply_movie_metadata(
            &movie_series_id,
            &movie_entry_id,
            TitleMetadata { fetched: true, matched: false, ..Default::default() },
        );
        assert!(!store
            .metadata_tasks()
            .iter()
            .any(|task| matches!(task, MetadataTask::Movie { entry_id, .. } if entry_id == &movie_entry_id)));
        store.retry_metadata(false, false);
        assert!(store
            .metadata_tasks()
            .iter()
            .any(|task| matches!(task, MetadataTask::Movie { entry_id, .. } if entry_id == &movie_entry_id)));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn retry_metadata_upgrades_movies_when_new_keys_are_available() {
        let store = LibraryStore::load(None);
        let root = temp_dir("retry-upgrade");
        let movie_dir = root.join("Film (2010)");
        std::fs::create_dir_all(&movie_dir).unwrap();
        touch(&movie_dir, "Film.mkv");
        store
            .add_folder(&SeriesTarget::New("Film".into()), EntryKind::Movie, movie_dir.to_str().unwrap())
            .unwrap();
        let series_id = store.view().series[0].id.clone();
        let entry_id = store.view().series[0].entries[0].id.clone();
        let has_movie_task = |store: &LibraryStore| {
            store.metadata_tasks().iter().any(|task| {
                matches!(task, MetadataTask::Movie { entry_id: id, .. } if id == &entry_id)
            })
        };
        store.apply_movie_metadata(
            &series_id,
            &entry_id,
            TitleMetadata {
                tmdb_id: Some(9),
                ratings: Ratings { tmdb: Some(7.5), ..Default::default() },
                fetched: true,
                matched: true,
                source: Some("tmdb".into()),
                ..Default::default()
            },
        );
        assert!(!has_movie_task(&store));
        store.retry_metadata(true, false);
        assert!(!has_movie_task(&store));
        store.retry_metadata(true, true);
        assert!(has_movie_task(&store));
        store.apply_movie_metadata(
            &series_id,
            &entry_id,
            TitleMetadata {
                tmdb_id: Some(9),
                ratings: Ratings { tmdb: Some(7.5), rotten_tomatoes: Some(91), ..Default::default() },
                fetched: true,
                matched: true,
                source: Some("tmdb".into()),
                ..Default::default()
            },
        );
        store.retry_metadata(true, true);
        assert!(!has_movie_task(&store));
        store.apply_movie_metadata(
            &series_id,
            &entry_id,
            TitleMetadata {
                fetched: true,
                matched: true,
                source: Some("omdb".into()),
                ..Default::default()
            },
        );
        store.retry_metadata(false, true);
        assert!(!has_movie_task(&store));
        store.retry_metadata(true, true);
        assert!(has_movie_task(&store));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rescanning_a_changed_season_invalidates_episode_metadata() {
        let store = LibraryStore::load(None);
        let root = temp_dir("season-invalidate");
        let season = root.join("Show").join("Season 1");
        std::fs::create_dir_all(&season).unwrap();
        touch(&season, "Ep 1.mkv");
        store
            .add_folder(&SeriesTarget::New("Show".into()), EntryKind::Season, season.to_str().unwrap())
            .unwrap();
        let series_id = store.view().series[0].id.clone();
        let entry_id = store.view().series[0].entries[0].id.clone();
        store.apply_series_metadata(
            &series_id,
            TitleMetadata { tmdb_id: Some(5), fetched: true, matched: true, ..Default::default() },
        );
        store.apply_season_metadata(
            &series_id,
            &entry_id,
            TitleMetadata {
                tmdb_id: Some(5),
                season_number: Some(1),
                fetched: true,
                matched: true,
                ..Default::default()
            },
            BTreeMap::new(),
        );
        assert!(store.metadata_tasks().iter().all(|task| !matches!(task, MetadataTask::Season { .. })));
        touch(&season, "Ep 2.mkv");
        assert_eq!(store.refresh_entry(&series_id, &entry_id), Ok(true));
        {
            let state = store.state.lock().unwrap();
            let entry = &state.series[0].entries[0];
            assert!(!entry.meta.fetched);
            assert!(!entry.meta.matched);
        }
        assert!(store.metadata_tasks().iter().any(|task| matches!(task, MetadataTask::Season { .. })));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn movie_metadata_enriches_a_single_movie_series() {
        let store = LibraryStore::load(None);
        let root = temp_dir("movie-metadata");
        let folder = root.join("Heat (1995)");
        std::fs::create_dir_all(&folder).unwrap();
        let file = touch(&folder, "Heat.1995.mkv");
        store
            .add_folder(&SeriesTarget::New("Heat".into()), EntryKind::Movie, folder.to_str().unwrap())
            .unwrap();
        let series_id = store.view().series[0].id.clone();
        let entry_id = store.view().series[0].entries[0].id.clone();
        assert!(store
            .metadata_tasks()
            .iter()
            .any(|task| matches!(task, MetadataTask::Movie { entry_id: id, .. } if id == &entry_id)));
        store.apply_movie_metadata(
            &series_id,
            &entry_id,
            TitleMetadata {
                tmdb_id: Some(949),
                title: Some("Heat".into()),
                overview: Some("A crew of thieves.".into()),
                year: Some(1995),
                runtime: Some(10200.0),
                ratings: Ratings { imdb: Some(8.3), rotten_tomatoes: Some(83), ..Default::default() },
                backdrop: Some("heat-backdrop.jpg".into()),
                fetched: true,
                matched: true,
                ..Default::default()
            },
        );
        let view = store.view();
        let series = &view.series[0];
        assert_eq!(series.name, "Heat");
        assert_eq!(series.thumb.as_deref(), Some("heat-backdrop.jpg"));
        assert_eq!(series.overview.as_deref(), Some("A crew of thieves."));
        assert_eq!(series.entries[0].name, "Heat");
        assert_eq!(series.entries[0].items[0].title, "Heat");
        assert_eq!(series.runtime, 10200.0);
        store.apply_probe(
            &file,
            10200.0,
            Some("Container title".into()),
            Vec::new(),
            Vec::new(),
            (1920, 1080),
            None,
            None,
        );
        let view = store.view();
        assert_eq!(view.series[0].entries[0].items[0].title, "Heat");
        let loaded = store.state.lock().unwrap();
        let stored = &loaded.series[0].entries[0].items[0];
        assert!(stored.online);
        assert_eq!(stored.name, "Heat");
        assert_eq!(stored.duration, 10200.0);
        let _ = std::fs::remove_dir_all(root);
    }
}
