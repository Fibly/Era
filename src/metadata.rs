use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TMDB_BASE: &str = "https://api.themoviedb.org/3";
const IMAGE_BASE: &str = "https://image.tmdb.org/t/p";
const DEFAULT_TMDB_API_KEY: &str = "3c2db4e3945be0d03ba6d5c78148d0f0";
pub const TMDB_ATTRIBUTION: &str =
    "This product uses the TMDB API but is not endorsed or certified by TMDB.";
const USER_AGENT: &str = concat!("Era/", env!("CARGO_PKG_VERSION"));
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_IMAGE_BYTES: u64 = 12 * 1024 * 1024;
const RETRY_AFTER: Duration = Duration::from_secs(20);
const RETRY_LONG: Duration = Duration::from_secs(600);
const MAX_FAILURES: u8 = 4;
const MAX_CAST: usize = 12;
const MAX_CREATORS: usize = 6;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Ratings {
    pub tmdb: Option<f64>,
    pub imdb: Option<f64>,
    pub rotten_tomatoes: Option<u8>,
    pub metacritic: Option<u8>,
}

impl Ratings {
    pub fn is_empty(&self) -> bool {
        self.tmdb.is_none()
            && self.imdb.is_none()
            && self.rotten_tomatoes.is_none()
            && self.metacritic.is_none()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Person {
    pub name: String,
    pub character: Option<String>,
    pub role: Option<String>,
    pub photo: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TitleMetadata {
    pub tmdb_id: Option<u64>,
    pub imdb_id: Option<String>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub tagline: Option<String>,
    pub year: Option<i32>,
    pub end_year: Option<i32>,
    pub content_rating: Option<String>,
    pub runtime: Option<f64>,
    pub genres: Vec<String>,
    pub ratings: Ratings,
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub cast: Vec<Person>,
    pub creators: Vec<Person>,
    pub season_number: Option<i32>,
    pub fetched: bool,
    pub matched: bool,
    pub source: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct EpisodeUpdate {
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub rating: Option<f64>,
    pub still: Option<String>,
    pub episode_number: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct SeasonEpisode {
    pub episode_number: i32,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub rating: Option<f64>,
    pub still: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SeasonFetch {
    pub meta: TitleMetadata,
    pub episodes: Vec<SeasonEpisode>,
}

#[derive(Clone, Debug)]
pub struct SeasonItem {
    pub path: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub enum MetadataTask {
    Series { series_id: String, name: String, hints: Vec<String> },
    Movie {
        series_id: String,
        entry_id: String,
        name: String,
        path: String,
        hints: Vec<String>,
    },
    Season {
        series_id: String,
        entry_id: String,
        tmdb_id: u64,
        season_number: i32,
        items: Vec<SeasonItem>,
    },
}

impl MetadataTask {
    pub fn key(&self) -> String {
        match self {
            Self::Series { series_id, .. } => format!("series:{series_id}"),
            Self::Movie { entry_id, .. } => format!("movie:{entry_id}"),
            Self::Season { entry_id, .. } => format!("season:{entry_id}"),
        }
    }

    fn label(&self) -> &str {
        match self {
            Self::Series { name, .. } | Self::Movie { name, .. } => name,
            Self::Season { season_number, .. } => {
                if *season_number == 0 { "Specials" } else { "Season" }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum TitleKind {
    Series,
    Movie,
}

struct Tmdb {
    key: String,
    bearer: bool,
}

pub fn has_builtin_tmdb_key() -> bool {
    !DEFAULT_TMDB_API_KEY.trim().is_empty()
}

pub fn effective_tmdb_key(configured: &str) -> &str {
    let configured = configured.trim();
    if configured.is_empty() { DEFAULT_TMDB_API_KEY.trim() } else { configured }
}

struct Client<'a> {
    agent: &'a ureq::Agent,
    tmdb: Option<Tmdb>,
    omdb_key: String,
    language: String,
    art_dir: Option<PathBuf>,
}

pub fn spawn_online_metadata_worker(shared: Arc<crate::state::Shared>) {
    std::thread::spawn(move || {
        let Ok(agent) = build_agent() else { return };
        let mut attempts: HashMap<String, (u8, Instant)> = HashMap::new();
        let mut idle = None;
        loop {
            std::thread::sleep(Duration::from_millis(700));
            let metadata = shared.settings.get().metadata;
            if !metadata.enabled {
                continue;
            }
            let tmdb_key = effective_tmdb_key(metadata.tmdb_api_key.expose()).to_string();
            let omdb_key = metadata.omdb_api_key.expose().trim().to_string();
            if tmdb_key.is_empty() && omdb_key.is_empty() {
                continue;
            }
            let config = {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut hasher = DefaultHasher::new();
                tmdb_key.hash(&mut hasher);
                omdb_key.hash(&mut hasher);
                metadata.language.hash(&mut hasher);
                hasher.finish()
            };
            let version = shared.library.version();
            // A stable library with no tasks needs no repeated title or
            // episode parsing. Changes to settings and content bypass this.
            if let Some((seen, previous, since)) = idle
                && (seen, previous) == (version, config)
                && Instant::now().duration_since(since) < RETRY_AFTER
            {
                continue;
            }
            let tasks = shared.library.metadata_tasks();
            let task = pick_task(tasks, !tmdb_key.is_empty(), !omdb_key.is_empty(), config, &attempts);
            let Some(task) = task else {
                idle = Some((version, config, Instant::now()));
                continue;
            };
            idle = None;
            let key = attempt_key(&task, config);
            let (count, _) = attempts.get(&key).copied().unwrap_or((0, Instant::now()));
            attempts.insert(key.clone(), (count.saturating_add(1), Instant::now()));
            let client = Client {
                agent: &agent,
                tmdb: (!tmdb_key.is_empty()).then(|| Tmdb {
                    bearer: is_tmdb_bearer(&tmdb_key),
                    key: tmdb_key.clone(),
                }),
                omdb_key: omdb_key.clone(),
                language: metadata.language.clone(),
                art_dir: shared.library.art_dir(),
            };
            match apply_task(&shared, &client, &task) {
                Ok(()) => {
                    attempts.remove(&key);
                    shared.wake();
                }
                Err(error) => {
                    if count == 0 {
                        eprintln!("[metadata] {}: {error}", task.label());
                    }
                }
            }
        }
    });
}

fn attempt_key(task: &MetadataTask, config: u64) -> String {
    format!("{}:{config:016x}", task.key())
}

fn pick_task(
    tasks: Vec<MetadataTask>,
    has_tmdb: bool,
    has_omdb: bool,
    config: u64,
    attempts: &HashMap<String, (u8, Instant)>,
) -> Option<MetadataTask> {
    tasks.into_iter().find(|task| {
        let available = match task {
            MetadataTask::Season { .. } => has_tmdb,
            MetadataTask::Series { .. } | MetadataTask::Movie { .. } => has_tmdb || has_omdb,
        };
        if !available {
            return false;
        }
        if let Some((count, last)) = attempts.get(&attempt_key(task, config)) {
            let wait = if *count >= MAX_FAILURES { RETRY_LONG } else { RETRY_AFTER };
            if last.elapsed() < wait {
                return false;
            }
        }
        true
    })
}

fn apply_task(
    shared: &Arc<crate::state::Shared>,
    client: &Client<'_>,
    task: &MetadataTask,
) -> Result<(), String> {
    match task {
        MetadataTask::Series { series_id, name, hints } => {
            let (title, year) = title_and_year(name, hints);
            let meta = fetch_title(client, TitleKind::Series, &title, year)?;
            let meta = finish_meta(meta);
            shared.library.apply_series_metadata(series_id, meta);
            Ok(())
        }
        MetadataTask::Movie { series_id, entry_id, name, path, hints } => {
            let (title, year) = title_and_year(path, hints);
            let (title, year) = if title.is_empty() {
                title_and_year(name, hints)
            } else {
                (title, year)
            };
            let meta = fetch_title(client, TitleKind::Movie, &title, year)?;
            let meta = finish_meta(meta);
            shared.library.apply_movie_metadata(series_id, entry_id, meta);
            Ok(())
        }
        MetadataTask::Season { series_id, entry_id, tmdb_id, season_number, items } => {
            let Some(tmdb) = &client.tmdb else {
                return Ok(());
            };
            let season = fetch_season(client, tmdb, *tmdb_id, *season_number)?;
            match season {
                Some(season) => {
                    let updates = map_season_episodes(items, &season.episodes);
                    let mut meta = season.meta;
                    meta.fetched = true;
                    meta.matched = true;
                    shared.library.apply_season_metadata(series_id, entry_id, meta, updates);
                }
                None => {
                    let mut meta = TitleMetadata {
                        tmdb_id: Some(*tmdb_id),
                        season_number: Some(*season_number),
                        fetched: true,
                        matched: false,
                        ..Default::default()
                    };
                    meta.season_number = Some(*season_number);
                    shared.library.apply_season_metadata(
                        series_id,
                        entry_id,
                        meta,
                        BTreeMap::new(),
                    );
                }
            }
            Ok(())
        }
    }
}

fn finish_meta(meta: Option<TitleMetadata>) -> TitleMetadata {
    match meta {
        Some(mut meta) => {
            meta.fetched = true;
            meta.matched = true;
            meta
        }
        None => TitleMetadata { fetched: true, matched: false, ..Default::default() },
    }
}

fn build_agent() -> Result<ureq::Agent, ()> {
    Ok(ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(REQUEST_TIMEOUT)
        .timeout_write(Duration::from_secs(15))
        .timeout(REQUEST_TIMEOUT)
        .user_agent(USER_AGENT)
        .build())
}

fn is_tmdb_bearer(key: &str) -> bool {
    key.starts_with("eyJ") && key.len() > 50
}

impl Client<'_> {
    fn tmdb_get(&self, tmdb: &Tmdb, path: &str, params: &[(&str, &str)]) -> Result<Value, String> {
        let mut url = format!("{TMDB_BASE}{path}");
        let mut separator = '?';
        if !tmdb.bearer {
            url.push_str(&format!("{separator}api_key={}", encode(&tmdb.key)));
            separator = '&';
        }
        for (key, value) in params {
            if value.is_empty() {
                continue;
            }
            url.push_str(&format!("{separator}{key}={}", encode(value)));
            separator = '&';
        }
        let mut request = self.agent.get(&url);
        if tmdb.bearer {
            request = request.set("Authorization", &format!("Bearer {}", tmdb.key));
        }
        let response = request.call().map_err(map_ureq)?;
        response.into_json::<Value>().map_err(|_| "invalid response".to_string())
    }

    fn omdb_get(&self, params: &[(&str, &str)]) -> Result<Option<Value>, String> {
        let mut url = format!("https://www.omdbapi.com/?apikey={}", encode(&self.omdb_key));
        for (key, value) in params {
            if value.is_empty() {
                continue;
            }
            url.push_str(&format!("&{key}={}", encode(value)));
        }
        let response = self.agent.get(&url).call().map_err(map_ureq)?;
        let value = response.into_json::<Value>().map_err(|_| "invalid response".to_string())?;
        if value.get("Response").and_then(Value::as_str) == Some("True") {
            Ok(Some(value))
        } else {
            Ok(None)
        }
    }

    fn save_image(&self, url: &str) -> Option<String> {
        let url = url.trim();
        if url.is_empty() || url.eq_ignore_ascii_case("n/a") {
            return None;
        }
        let dir = self.art_dir.as_ref()?;
        let url = url.replace(' ', "%20");
        let extension = if url.split('?').next().unwrap_or(url.as_str()).to_ascii_lowercase().ends_with(".png") {
            "png"
        } else {
            "jpg"
        };
        let hash = {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            url.hash(&mut hasher);
            hasher.finish()
        };
        let target = dir.join(format!("{hash:016x}.{extension}"));
        if let Ok(metadata) = std::fs::metadata(&target)
            && metadata.len() > 0
        {
            return Some(target.to_string_lossy().into_owned());
        }
        let _ = std::fs::create_dir_all(dir);
        let response = self.agent.get(&url).call().ok()?;
        if let Some(length) = response
            .header("content-length")
            .and_then(|value| value.parse::<u64>().ok())
            && length > MAX_IMAGE_BYTES
        {
            return None;
        }
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_IMAGE_BYTES {
            return None;
        }
        let temp = target.with_extension(format!("{extension}.tmp"));
        std::fs::write(&temp, &bytes).ok()?;
        std::fs::rename(&temp, &target).ok()?;
        Some(target.to_string_lossy().into_owned())
    }

    fn tmdb_image(&self, size: &str, path: &str) -> Option<String> {
        if path.trim().is_empty() {
            return None;
        }
        let url = format!("{IMAGE_BASE}/{size}{}", path.trim());
        self.save_image(&url)
    }

    fn search_tmdb(
        &self,
        tmdb: &Tmdb,
        kind: TitleKind,
        title: &str,
        year: Option<i32>,
    ) -> Result<Option<u64>, String> {
        if title.trim().is_empty() {
            return Ok(None);
        }
        let path = match kind {
            TitleKind::Series => "/search/tv",
            TitleKind::Movie => "/search/movie",
        };
        let value = self.tmdb_get(
            tmdb,
            path,
            &[("query", title), ("language", &self.language), ("include_adult", "false")],
        )?;
        let results = value.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
        Ok(choose_result(&results, title, year, kind))
    }

    fn fetch_tv(
        &self,
        tmdb: &Tmdb,
        title: &str,
        year: Option<i32>,
    ) -> Result<Option<TitleMetadata>, String> {
        let Some(id) = self.search_tmdb(tmdb, TitleKind::Series, title, year)? else {
            return Ok(None);
        };
        let value = self.tmdb_get(
            tmdb,
            &format!("/tv/{id}"),
            &[
                ("language", &self.language),
                ("append_to_response", "aggregate_credits,external_ids,content_ratings,images"),
            ],
        )?;
        let mut art = |size: &str, path: &str| self.tmdb_image(size, path);
        Ok(Some(parse_tmdb_tv(&value, Some(id), &mut art)))
    }

    fn fetch_movie(
        &self,
        tmdb: &Tmdb,
        title: &str,
        year: Option<i32>,
    ) -> Result<Option<TitleMetadata>, String> {
        let Some(id) = self.search_tmdb(tmdb, TitleKind::Movie, title, year)? else {
            return Ok(None);
        };
        let value = self.tmdb_get(
            tmdb,
            &format!("/movie/{id}"),
            &[
                ("language", &self.language),
                ("append_to_response", "credits,external_ids,release_dates,images"),
            ],
        )?;
        let mut art = |size: &str, path: &str| self.tmdb_image(size, path);
        Ok(Some(parse_tmdb_movie(&value, Some(id), &mut art)))
    }

    fn fetch_omdb(
        &self,
        id: Option<&str>,
        title: Option<&str>,
        year: Option<i32>,
        kind: TitleKind,
    ) -> Result<Option<TitleMetadata>, String> {
        if self.omdb_key.is_empty() {
            return Ok(None);
        }
        let response = if let Some(id) = id.filter(|id| !id.is_empty()) {
            self.omdb_get(&[("i", id), ("plot", "short")])?
        } else if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
            let year_text = year.map(|year| year.to_string()).unwrap_or_default();
            let mut response = self.omdb_get(&[
                ("t", title),
                ("y", &year_text),
                ("type", match kind { TitleKind::Series => "series", TitleKind::Movie => "movie" }),
                ("plot", "short"),
            ])?;
            if response.is_none() && !year_text.is_empty() {
                response = self.omdb_get(&[
                    ("t", title),
                    ("type", match kind { TitleKind::Series => "series", TitleKind::Movie => "movie" }),
                    ("plot", "short"),
                ])?;
            }
            response
        } else {
            None
        };
        let Some(value) = response else { return Ok(None) };
        let mut poster = |url: &str| self.save_image(url);
        Ok(parse_omdb(&value, &mut poster))
    }
}

fn map_ureq(error: ureq::Error) -> String {
    match error {
        ureq::Error::Status(code, _) => format!("HTTP {code}"),
        ureq::Error::Transport(_) => "network error".to_string(),
    }
}

fn fetch_title(
    client: &Client<'_>,
    kind: TitleKind,
    title: &str,
    year: Option<i32>,
) -> Result<Option<TitleMetadata>, String> {
    let mut tmdb_error = None;
    let mut tmdb_meta = None;
    if let Some(tmdb) = &client.tmdb {
        let result = match kind {
            TitleKind::Series => client.fetch_tv(tmdb, title, year),
            TitleKind::Movie => client.fetch_movie(tmdb, title, year),
        };
        match result {
            Ok(meta) => tmdb_meta = meta,
            Err(error) => tmdb_error = Some(error),
        }
    }
    let mut omdb_error = None;
    let mut omdb_meta = None;
    if !client.omdb_key.is_empty() {
        let imdb_id = tmdb_meta.as_ref().and_then(|meta| meta.imdb_id.as_deref());
        let result = client.fetch_omdb(
            imdb_id,
            imdb_id.is_none().then_some(title),
            imdb_id.is_none().then_some(year).flatten(),
            kind,
        );
        match result {
            Ok(meta) => omdb_meta = meta,
            Err(error) => omdb_error = Some(error),
        }
    }
    if let Some(mut meta) = tmdb_meta {
        if let Some(omdb) = omdb_meta {
            merge_omdb(&mut meta, omdb);
        }
        return Ok(Some(meta));
    }
    if let Some(meta) = omdb_meta {
        return Ok(Some(meta));
    }
    match (tmdb_error, omdb_error) {
        (Some(tmdb), Some(omdb)) => Err(format!("TMDB: {tmdb}; OMDb: {omdb}")),
        (Some(tmdb), None) if !client.omdb_key.is_empty() => {
            Err(format!("TMDB: {tmdb}; OMDb: no match"))
        }
        (Some(tmdb), None) => Err(format!("TMDB: {tmdb}")),
        (None, Some(omdb)) => Err(format!("OMDb: {omdb}")),
        (None, None) => Ok(None),
    }
}

fn fetch_season(
    client: &Client<'_>,
    tmdb: &Tmdb,
    series_id: u64,
    season_number: i32,
) -> Result<Option<SeasonFetch>, String> {
    let value = match client.tmdb_get(
        tmdb,
        &format!("/tv/{series_id}/season/{season_number}"),
        &[("language", &client.language), ("append_to_response", "credits,external_ids")],
    ) {
        Ok(value) => value,
        Err(error) if error == "HTTP 404" => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut art = |size: &str, path: &str| client.tmdb_image(size, path);
    Ok(Some(parse_tmdb_season(&value, series_id, season_number, &mut art)))
}

fn merge_omdb(meta: &mut TitleMetadata, omdb: TitleMetadata) {
    if meta.imdb_id.is_none() {
        meta.imdb_id = omdb.imdb_id;
    }
    if meta.overview.as_deref().unwrap_or("").trim().is_empty() {
        meta.overview = omdb.overview;
    }
    if meta.year.is_none() {
        meta.year = omdb.year;
    }
    if meta.end_year.is_none() {
        meta.end_year = omdb.end_year;
    }
    if meta.content_rating.is_none() {
        meta.content_rating = omdb.content_rating;
    }
    if meta.runtime.is_none() {
        meta.runtime = omdb.runtime;
    }
    if meta.genres.is_empty() {
        meta.genres = omdb.genres;
    }
    if meta.poster.is_none() {
        meta.poster = omdb.poster;
    }
    if meta.ratings.imdb.is_none() {
        meta.ratings.imdb = omdb.ratings.imdb;
    }
    if meta.ratings.rotten_tomatoes.is_none() {
        meta.ratings.rotten_tomatoes = omdb.ratings.rotten_tomatoes;
    }
    if meta.ratings.metacritic.is_none() {
        meta.ratings.metacritic = omdb.ratings.metacritic;
    }
    if meta.cast.is_empty() {
        meta.cast = omdb.cast;
    }
    if meta.creators.is_empty() {
        meta.creators = omdb.creators;
    }
}

fn choose_result(results: &[Value], query: &str, year: Option<i32>, kind: TitleKind) -> Option<u64> {
    let query_norm = normalize(query);
    if query_norm.is_empty() {
        return None;
    }
    let mut best: Option<(f64, u64)> = None;
    for result in results {
        let Some(id) = result.get("id").and_then(Value::as_u64) else { continue };
        let name = match kind {
            TitleKind::Series => result.get("name").and_then(Value::as_str),
            TitleKind::Movie => result.get("title").and_then(Value::as_str),
        };
        let original = match kind {
            TitleKind::Series => result.get("original_name").and_then(Value::as_str),
            TitleKind::Movie => result.get("original_title").and_then(Value::as_str),
        };
        let date = match kind {
            TitleKind::Series => result.get("first_air_date").and_then(Value::as_str),
            TitleKind::Movie => result.get("release_date").and_then(Value::as_str),
        };
        let popularity = result.get("popularity").and_then(Value::as_f64).unwrap_or(0.0);
        let title_score = [name, original]
            .into_iter()
            .flatten()
            .filter_map(|name| title_similarity(&query_norm, &normalize(name)))
            .fold(0.0_f64, f64::max);
        if title_score <= 0.0 {
            continue;
        }
        let mut score = title_score + popularity.min(40.0) * 0.1;
        if let (Some(wanted), Some(found)) = (year, date.and_then(parse_year)) {
            let difference = (wanted - found).abs();
            score += match difference {
                0 => 30.0,
                1 => 8.0,
                2 => -5.0,
                _ => -35.0,
            };
        }
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, id));
        }
    }
    best.map(|(_, id)| id)
}

fn title_similarity(query: &str, candidate: &str) -> Option<f64> {
    if candidate.is_empty() {
        return None;
    }
    if candidate == query {
        return Some(100.0);
    }
    if candidate.starts_with(query) || query.starts_with(candidate) {
        let ratio = (query.len().min(candidate.len()) as f64) / (query.len().max(candidate.len()) as f64);
        return Some(55.0 + 20.0 * ratio);
    }
    let query_tokens: Vec<&str> = query.split_whitespace().collect();
    let candidate_tokens: HashSet<&str> = candidate.split_whitespace().collect();
    let overlap = query_tokens.iter().filter(|token| candidate_tokens.contains(*token)).count();
    if overlap == 0 {
        return None;
    }
    Some(50.0 * overlap as f64 / query_tokens.len() as f64)
}

fn parse_tmdb_tv(
    value: &Value,
    id: Option<u64>,
    art: &mut dyn FnMut(&str, &str) -> Option<String>,
) -> TitleMetadata {
    let mut meta = TitleMetadata {
        tmdb_id: id.or_else(|| value.get("id").and_then(Value::as_u64)),
        title: text(value, "name"),
        overview: text(value, "overview"),
        tagline: text(value, "tagline"),
        year: text(value, "first_air_date").and_then(|date| parse_year(&date)),
        content_rating: pick_content_rating(value),
        runtime: value
            .get("episode_run_time")
            .and_then(Value::as_array)
            .and_then(|runtimes| runtimes.first())
            .and_then(Value::as_f64)
            .map(|minutes| minutes * 60.0),
        genres: names(value.get("genres")),
        ratings: Ratings {
            tmdb: positive(value.pointer("/vote_average")),
            ..Default::default()
        },
        cast: tmdb_cast(value, art),
        creators: tmdb_creators(value, art),
        fetched: true,
        matched: true,
        source: Some("tmdb".to_string()),
        ..Default::default()
    };
    if let Some(status) = value.get("status").and_then(Value::as_str)
        && matches!(status, "Ended" | "Canceled")
    {
        meta.end_year = text(value, "last_air_date").and_then(|date| parse_year(&date));
    }
    if let Some(path) = text(value, "poster_path") {
        meta.poster = art("w500", &path);
    }
    if let Some(path) = text(value, "backdrop_path") {
        meta.backdrop = art("w1280", &path);
    }
    meta.imdb_id = value
        .pointer("/external_ids/imdb_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    meta
}

fn parse_tmdb_movie(
    value: &Value,
    id: Option<u64>,
    art: &mut dyn FnMut(&str, &str) -> Option<String>,
) -> TitleMetadata {
    let mut meta = TitleMetadata {
        tmdb_id: id.or_else(|| value.get("id").and_then(Value::as_u64)),
        title: text(value, "title").or_else(|| text(value, "original_title")),
        overview: text(value, "overview"),
        tagline: text(value, "tagline"),
        year: text(value, "release_date").and_then(|date| parse_year(&date)),
        content_rating: movie_content_rating(value),
        runtime: value.get("runtime").and_then(Value::as_f64).filter(|m| *m > 0.0).map(|m| m * 60.0),
        genres: names(value.get("genres")),
        ratings: Ratings {
            tmdb: positive(value.pointer("/vote_average")),
            ..Default::default()
        },
        cast: tmdb_movie_cast(value, art),
        creators: tmdb_movie_creators(value, art),
        fetched: true,
        matched: true,
        source: Some("tmdb".to_string()),
        ..Default::default()
    };
    if let Some(path) = text(value, "poster_path") {
        meta.poster = art("w500", &path);
    }
    if let Some(path) = text(value, "backdrop_path") {
        meta.backdrop = art("w1280", &path);
    }
    meta.imdb_id = value
        .pointer("/external_ids/imdb_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    meta
}

fn parse_tmdb_season(
    value: &Value,
    series_id: u64,
    season_number: i32,
    art: &mut dyn FnMut(&str, &str) -> Option<String>,
) -> SeasonFetch {
    let mut meta = TitleMetadata {
        tmdb_id: Some(series_id),
        title: text(value, "name"),
        overview: text(value, "overview"),
        year: text(value, "air_date").and_then(|date| parse_year(&date)),
        season_number: Some(season_number),
        fetched: true,
        matched: true,
        source: Some("tmdb".to_string()),
        ..Default::default()
    };
    if let Some(path) = text(value, "poster_path") {
        meta.poster = art("w500", &path);
    }
    let episodes = value
        .get("episodes")
        .and_then(Value::as_array)
        .map(|episodes| {
            episodes
                .iter()
                .filter_map(|episode| {
                    let number = episode.get("episode_number").and_then(Value::as_i64)? as i32;
                    let still = text(episode, "still_path").and_then(|path| art("w300", &path));
                    Some(SeasonEpisode {
                        episode_number: number,
                        title: text(episode, "name").filter(|name| !name.trim().is_empty()),
                        overview: text(episode, "overview"),
                        air_date: text(episode, "air_date"),
                        rating: positive(episode.get("vote_average")),
                        still,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    SeasonFetch { meta, episodes }
}

fn tmdb_cast(
    value: &Value,
    art: &mut dyn FnMut(&str, &str) -> Option<String>,
) -> Vec<Person> {
    let cast = value
        .pointer("/aggregate_credits/cast")
        .or_else(|| value.pointer("/credits/cast"))
        .and_then(Value::as_array);
    let mut people = Vec::new();
    let mut seen = HashSet::new();
    for person in cast.into_iter().flatten() {
        let Some(name) = person.get("name").and_then(Value::as_str) else { continue };
        if !seen.insert(name.to_string()) {
            continue;
        }
        let character = person
            .pointer("/roles/0/character")
            .or_else(|| person.get("character"))
            .and_then(Value::as_str)
            .filter(|character| !character.trim().is_empty())
            .map(str::to_string);
        let photo = person
            .get("profile_path")
            .and_then(Value::as_str)
            .and_then(|path| art("w185", path));
        people.push(Person { name: name.to_string(), character, role: None, photo });
        if people.len() >= MAX_CAST {
            break;
        }
    }
    people
}

fn tmdb_movie_cast(
    value: &Value,
    art: &mut dyn FnMut(&str, &str) -> Option<String>,
) -> Vec<Person> {
    let cast = value.pointer("/credits/cast").and_then(Value::as_array);
    let mut people = Vec::new();
    let mut seen = HashSet::new();
    for person in cast.into_iter().flatten() {
        let Some(name) = person.get("name").and_then(Value::as_str) else { continue };
        if !seen.insert(name.to_string()) {
            continue;
        }
        let character = person
            .get("character")
            .and_then(Value::as_str)
            .filter(|character| !character.trim().is_empty())
            .map(str::to_string);
        let photo = person
            .get("profile_path")
            .and_then(Value::as_str)
            .and_then(|path| art("w185", path));
        people.push(Person { name: name.to_string(), character, role: None, photo });
        if people.len() >= MAX_CAST {
            break;
        }
    }
    people
}

fn tmdb_creators(
    value: &Value,
    art: &mut dyn FnMut(&str, &str) -> Option<String>,
) -> Vec<Person> {
    let creators = value.get("created_by").and_then(Value::as_array);
    let mut people = Vec::new();
    let mut seen = HashSet::new();
    for person in creators.into_iter().flatten() {
        let Some(name) = person.get("name").and_then(Value::as_str) else { continue };
        if !seen.insert(name.to_string()) {
            continue;
        }
        let photo = person
            .get("profile_path")
            .and_then(Value::as_str)
            .and_then(|path| art("w185", path));
        people.push(Person {
            name: name.to_string(),
            character: None,
            role: Some("Creator".to_string()),
            photo,
        });
        if people.len() >= MAX_CREATORS {
            break;
        }
    }
    people
}

fn tmdb_movie_creators(
    value: &Value,
    art: &mut dyn FnMut(&str, &str) -> Option<String>,
) -> Vec<Person> {
    let crew = value.pointer("/credits/crew").and_then(Value::as_array);
    let mut people = Vec::new();
    let mut seen = HashSet::new();
    for person in crew.into_iter().flatten() {
        let job = person.get("job").and_then(Value::as_str);
        let role = match job {
            Some("Director") => "Director",
            Some("Writer") | Some("Screenplay") => "Writer",
            _ => continue,
        };
        let Some(name) = person.get("name").and_then(Value::as_str) else { continue };
        if !seen.insert((name.to_string(), role)) {
            continue;
        }
        let photo = person
            .get("profile_path")
            .and_then(Value::as_str)
            .and_then(|path| art("w185", path));
        people.push(Person {
            name: name.to_string(),
            character: None,
            role: Some(role.to_string()),
            photo,
        });
        if people.len() >= MAX_CREATORS {
            break;
        }
    }
    people
}

fn parse_omdb(
    value: &Value,
    poster: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<TitleMetadata> {
    if value.get("Response").and_then(Value::as_str) != Some("True") {
        return None;
    }
    let mut meta = TitleMetadata {
        imdb_id: text(value, "imdbID"),
        title: text(value, "Title"),
        overview: text(value, "Plot"),
        year: text(value, "Year").and_then(|year| parse_year(&year)),
        content_rating: text(value, "Rated"),
        runtime: text(value, "Runtime").and_then(|runtime| parse_runtime(&runtime)),
        genres: text(value, "Genre").map(|genres| split_list(&genres)).unwrap_or_default(),
        ratings: parse_omdb_ratings(value),
        cast: text(value, "Actors")
            .map(|actors| {
                split_list(&actors)
                    .into_iter()
                    .take(MAX_CAST)
                    .map(|name| Person {
                        name,
                        character: None,
                        role: Some("Cast".to_string()),
                        photo: None,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        creators: omdb_creators(value),
        fetched: true,
        matched: true,
        source: Some("omdb".to_string()),
        ..Default::default()
    };
    if let Some(year_text) = text(value, "Year") {
        let years: Vec<i32> = year_text.split(|c: char| !c.is_ascii_digit()).filter_map(|part| part.parse().ok()).filter(|year| (1900..=2100).contains(year)).collect();
        if years.len() > 1 {
            meta.end_year = years.last().copied();
        }
    }
    if let Some(url) = text(value, "Poster") {
        meta.poster = poster(&url);
    }
    Some(meta)
}

fn omdb_creators(value: &Value) -> Vec<Person> {
    let mut people = Vec::new();
    let mut seen = HashSet::new();
    for (key, role) in [("Director", "Director"), ("Writer", "Writer")] {
        let Some(names) = text(value, key) else { continue };
        for name in split_list(&names) {
            if seen.insert((name.clone(), role)) {
                people.push(Person {
                    name,
                    character: None,
                    role: Some(role.to_string()),
                    photo: None,
                });
            }
            if people.len() >= MAX_CREATORS {
                return people;
            }
        }
    }
    people
}

fn parse_omdb_ratings(value: &Value) -> Ratings {
    let mut ratings = Ratings::default();
    if let Some(entries) = value.get("Ratings").and_then(Value::as_array) {
        for entry in entries {
            let source = entry.get("Source").and_then(Value::as_str).unwrap_or("");
            let raw = entry.get("Value").and_then(Value::as_str).unwrap_or("");
            match source {
                "Internet Movie Database" => ratings.imdb = parse_score_out_of_ten(raw),
                "Rotten Tomatoes" => ratings.rotten_tomatoes = parse_percent(raw),
                "Metacritic" => ratings.metacritic = parse_percent(raw).or_else(|| parse_score_u8(raw)),
                _ => {}
            }
        }
    }
    if ratings.imdb.is_none() {
        ratings.imdb = text(value, "imdbRating").and_then(|raw| parse_score_out_of_ten(&raw));
    }
    if ratings.metacritic.is_none() {
        ratings.metacritic = text(value, "Metascore").and_then(|raw| parse_score_u8(&raw));
    }
    ratings
}

fn parse_score_out_of_ten(raw: &str) -> Option<f64> {
    let raw = raw.trim().split('/').next()?.trim();
    let score: f64 = raw.parse().ok()?;
    if score > 0.0 && score <= 10.0 {
        Some(score)
    } else if score > 10.0 && score <= 100.0 {
        Some(score / 10.0)
    } else {
        None
    }
}

fn parse_percent(raw: &str) -> Option<u8> {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    let value: u8 = digits.parse().ok()?;
    (value <= 100).then_some(value)
}

fn parse_score_u8(raw: &str) -> Option<u8> {
    let raw = raw.trim().split('/').next()?.trim();
    let value: u8 = raw.parse().ok()?;
    (value <= 100).then_some(value)
}

fn pick_content_rating(value: &Value) -> Option<String> {
    let results = value.pointer("/content_ratings/results").and_then(Value::as_array)?;
    let mut fallback = None;
    for result in results {
        let Some(rating) = result
            .get("rating")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|rating| !rating.is_empty())
        else {
            continue;
        };
        if result.get("iso_3166_1").and_then(Value::as_str) == Some("US") {
            return Some(rating.to_string());
        }
        if fallback.is_none() {
            fallback = Some(rating.to_string());
        }
    }
    fallback
}

fn movie_content_rating(value: &Value) -> Option<String> {
    let results = value.pointer("/release_dates/results").and_then(Value::as_array)?;
    let mut fallback = None;
    for result in results {
        let country = result.get("iso_3166_1").and_then(Value::as_str);
        let entries = result.get("release_dates").and_then(Value::as_array);
        for entry in entries.into_iter().flatten() {
            let Some(rating) = entry.get("certification").and_then(Value::as_str).map(str::trim).filter(|r| !r.is_empty()) else { continue };
            if country == Some("US") {
                return Some(rating.to_string());
            }
            if fallback.is_none() {
                fallback = Some(rating.to_string());
            }
        }
    }
    fallback
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty() && !text.eq_ignore_ascii_case("n/a"))
        .map(str::to_string)
}

fn names(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn positive(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|score| *score > 0.0)
}

fn split_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty() && !item.eq_ignore_ascii_case("n/a"))
        .map(str::to_string)
        .collect()
}

fn parse_runtime(text: &str) -> Option<f64> {
    let mut minutes = 0.0;
    let mut number = String::new();
    let mut unit = String::new();
    for ch in text.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || ch == '.' {
            if !unit.is_empty() {
                minutes += apply_runtime_unit(&number, &unit)?;
                number.clear();
                unit.clear();
            }
            number.push(ch);
        } else if ch.is_ascii_alphabetic() {
            unit.push(ch.to_ascii_lowercase());
        } else if !unit.is_empty() {
            minutes += apply_runtime_unit(&number, &unit)?;
            number.clear();
            unit.clear();
        }
    }
    (minutes > 0.0).then_some(minutes * 60.0)
}

fn apply_runtime_unit(number: &str, unit: &str) -> Option<f64> {
    let value: f64 = number.parse().ok()?;
    if unit.starts_with('h') {
        Some(value * 60.0)
    } else {
        Some(value)
    }
}

fn parse_year(text: &str) -> Option<i32> {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 {
        return None;
    }
    let year: i32 = digits[..4].parse().ok()?;
    (1900..=2100).contains(&year).then_some(year)
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn clean_title_and_year(input: &str) -> (String, Option<i32>) {
    let raw = input.trim();
    let stem = {
        let path = Path::new(raw);
        let extension = path.extension().and_then(|ext| ext.to_str()).map(str::to_ascii_lowercase);
        if raw.contains('\\') || raw.contains('/') {
            path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_else(|| raw.to_string())
        } else if extension.as_deref().is_some_and(|ext| matches!(ext, "mkv" | "mp4" | "avi" | "mov" | "m4v" | "webm" | "ts" | "wmv" | "flv" | "mpg" | "mpeg" | "m2ts")) {
            path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_else(|| raw.to_string())
        } else {
            raw.to_string()
        }
    };
    let mut year = None;
    let mut cleaned = String::new();
    let mut depth = 0usize;
    let mut group = String::new();
    for ch in stem.chars() {
        match ch {
            '(' | '[' => {
                if depth == 0 {
                    group.clear();
                } else {
                    group.push(ch);
                }
                depth += 1;
            }
            ')' | ']' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if year.is_none() {
                        year = parse_year(&group);
                    }
                    cleaned.push(' ');
                } else {
                    group.push(ch);
                }
            }
            _ if depth > 0 => group.push(ch),
            _ => cleaned.push(ch),
        }
    }
    if depth > 0 {
        cleaned.push_str(&group);
    }
    let tokens: Vec<&str> = cleaned
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '&')
        .filter(|token| !token.is_empty())
        .collect();
    let mut cut = tokens.len();
    for (index, token) in tokens.iter().enumerate() {
        if index == 0 || token.len() != 4 || !token.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(value) = token.parse::<i32>() else { continue };
        if (1900..=2035).contains(&value) {
            if year.is_none() {
                year = Some(value);
            }
            cut = index;
            break;
        }
    }
    let mut title_tokens = Vec::new();
    for token in tokens.iter().take(cut) {
        if is_release_tag(&token.to_ascii_lowercase()) {
            break;
        }
        title_tokens.push(*token);
    }
    if title_tokens.is_empty() {
        title_tokens.extend(tokens.iter().take(cut).copied());
    }
    let title = title_tokens.join(" ").trim().to_string();
    (title, year)
}

fn is_release_tag(token: &str) -> bool {
    const TAGS: &[&str] = &[
        "x264", "x265", "h264", "h265", "hevc", "avc", "aac", "flac", "ac3", "eac3", "dts",
        "web", "webrip", "webdl", "web-dl", "bluray", "bdrip", "brrip", "hdtv", "dvdrip",
        "10bit", "8bit", "dual", "audio", "multi", "subs", "sub", "uhd", "hdr", "remux",
        "proper", "repack", "dl", "amzn", "nf", "dsnp", "hmax", "atmos", "truehd", "dv",
    ];
    if TAGS.contains(&token) {
        return true;
    }
    let digits = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    if let Some(number) = token.strip_suffix('p').or_else(|| token.strip_suffix('k')) {
        return digits(number);
    }
    false
}

fn title_and_year(name: &str, hints: &[String]) -> (String, Option<i32>) {
    let (title, mut year) = clean_title_and_year(name);
    if year.is_none() {
        for hint in hints {
            let (_, hinted) = clean_title_and_year(hint);
            if hinted.is_some() {
                year = hinted;
                break;
            }
        }
    }
    (title, year)
}

pub fn parse_season_number(text: &str) -> Option<i32> {
    let lower = text.to_lowercase();
    if lower.contains("special") {
        return Some(0);
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    for (index, token) in tokens.iter().enumerate() {
        if let Some(rest) = token.strip_prefix("season").or_else(|| token.strip_prefix("series")) {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                return rest.parse().ok();
            }
            if let Some(next) = tokens.get(index + 1)
                && next.chars().all(|c| c.is_ascii_digit())
            {
                return next.parse().ok();
            }
        }
        if *token == "season" || *token == "series" {
            if let Some(next) = tokens.get(index + 1)
                && next.chars().all(|c| c.is_ascii_digit())
            {
                return next.parse().ok();
            }
            if index > 0
                && let Some(previous) = leading_number(tokens[index - 1])
            {
                return Some(previous);
            }
        }
        if let Some(rest) = token.strip_suffix("season").or_else(|| token.strip_suffix("series"))
            && let Some(number) = leading_number(rest)
        {
            return Some(number);
        }
        if let Some(rest) = token.strip_prefix('s')
            && !rest.is_empty()
            && rest.len() <= 3
            && rest.chars().all(|c| c.is_ascii_digit())
        {
            return rest.parse().ok();
        }
    }
    None
}

fn leading_number(token: &str) -> Option<i32> {
    let digits: String = token.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

pub fn parse_episode_number(path: &str) -> Option<i32> {
    let stem = Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| path.to_lowercase());
    let tokens: Vec<&str> = stem
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    for (index, token) in tokens.iter().enumerate() {
        if let Some(number) = parse_season_episode_token(token) {
            return Some(number);
        }
        if let Some((season, episode)) = token.split_once('x')
            && !season.is_empty()
            && !episode.is_empty()
            && season.len() <= 3
            && episode.len() <= 4
            && season.chars().all(|c| c.is_ascii_digit())
            && episode.chars().all(|c| c.is_ascii_digit())
        {
            return episode.parse().ok();
        }
        if matches!(*token, "ep" | "e" | "episode")
            && let Some(next) = tokens.get(index + 1)
            && next.len() <= 4
            && next.chars().all(|c| c.is_ascii_digit())
        {
            return next.parse().ok();
        }
        if let Some(rest) = token.strip_prefix("episode").or_else(|| token.strip_prefix("ep"))
            && !rest.is_empty()
            && rest.len() <= 4
            && rest.chars().all(|c| c.is_ascii_digit())
        {
            return rest.parse().ok();
        }
        if let Some(rest) = token.strip_prefix('e')
            && rest.len() <= 4
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit())
        {
            return rest.parse().ok();
        }
    }
    let mut fallback = None;
    for (index, token) in tokens.iter().enumerate() {
        if token.len() > 3 || !token.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(value) = token.parse::<i32>() else { continue };
        if value <= 0 || (index == 0 && tokens.len() == 1) {
            continue;
        }
        if token.len() == 4 && (1900..=2035).contains(&value) {
            continue;
        }
        fallback = Some(value);
    }
    fallback
}

fn parse_season_episode_token(token: &str) -> Option<i32> {
    let chars: Vec<char> = token.chars().collect();
    for index in 0..chars.len() {
        if chars[index] != 's' {
            continue;
        }
        let mut cursor = index + 1;
        let season_start = cursor;
        while cursor < chars.len() && chars[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor == season_start || cursor >= chars.len() || chars[cursor] != 'e' {
            continue;
        }
        cursor += 1;
        let episode_start = cursor;
        while cursor < chars.len() && chars[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor == episode_start {
            continue;
        }
        let episode: String = chars[episode_start..cursor].iter().collect();
        if let Ok(value) = episode.parse::<i32>()
            && value > 0
        {
            return Some(value);
        }
    }
    None
}

pub fn map_season_episodes(
    items: &[SeasonItem],
    episodes: &[SeasonEpisode],
) -> BTreeMap<String, EpisodeUpdate> {
    let mut by_number: HashMap<i32, &SeasonEpisode> = HashMap::new();
    for episode in episodes {
        by_number.entry(episode.episode_number).or_insert(episode);
    }
    let mut assigned: Vec<Option<&SeasonEpisode>> = vec![None; items.len()];
    let mut used = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let parsed = parse_episode_number(&item.path).or_else(|| parse_episode_number(&item.name));
        if let Some(number) = parsed
            && let Some(found) = by_number.get(&number).copied()
            && used.insert(number)
        {
            assigned[index] = Some(found);
        }
    }
    let mut remaining = episodes
        .iter()
        .filter(|episode| !used.contains(&episode.episode_number));
    for slot in &mut assigned {
        if slot.is_none()
            && let Some(found) = remaining.next()
        {
            *slot = Some(found);
        }
    }
    let mut updates = BTreeMap::new();
    for (item, episode) in items.iter().zip(assigned) {
        let Some(episode) = episode else { continue };
        updates.insert(
            item.path.clone(),
            EpisodeUpdate {
                title: episode.title.clone(),
                overview: episode.overview.clone(),
                air_date: episode.air_date.clone(),
                rating: episode.rating,
                still: episode.still.clone(),
                episode_number: Some(episode.episode_number),
            },
        );
    }
    updates
}

fn encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(*byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn titles_and_years_drop_release_noise_but_keep_title_numbers() {
        assert_eq!(clean_title_and_year("Inception.2010.1080p.BluRay.x264"), ("Inception".into(), Some(2010)));
        assert_eq!(clean_title_and_year("Show (2020)"), ("Show".into(), Some(2020)));
        assert_eq!(clean_title_and_year("Blade Runner 2049"), ("Blade Runner 2049".into(), None));
        assert_eq!(clean_title_and_year("2001 A Space Odyssey"), ("2001 A Space Odyssey".into(), None));
        assert_eq!(clean_title_and_year("C:/Movies/Heat (1995)/Heat.1995.mkv"), ("Heat".into(), Some(1995)));
    }

    #[test]
    fn episode_numbers_cover_common_naming_patterns() {
        assert_eq!(parse_episode_number(r"C:\Shows\Show.S02E05.720p.WEB-DL.mp4"), Some(5));
        assert_eq!(parse_episode_number(r"C:\Shows\Show - Episode 10.mkv"), Some(10));
        assert_eq!(parse_episode_number(r"C:\Shows\Frieren - 03 [1080p].mkv"), Some(3));
        assert_eq!(parse_episode_number(r"C:\Shows\Show 1x07.mkv"), Some(7));
        assert_eq!(parse_episode_number(r"C:\Shows\Show - E12.mkv"), Some(12));
        assert_eq!(parse_episode_number(r"C:\Movies\1917.mkv"), None);
    }

    #[test]
    fn season_numbers_come_from_folder_names() {
        assert_eq!(parse_season_number("Season 2"), Some(2));
        assert_eq!(parse_season_number("Frieren S01"), Some(1));
        assert_eq!(parse_season_number("2nd Season"), Some(2));
        assert_eq!(parse_season_number("Specials"), Some(0));
    }

    #[test]
    fn tmdb_tv_json_builds_full_metadata() {
        let value = json!({
            "id": 123,
            "name": "Test Show",
            "overview": "A show.",
            "tagline": "Tag",
            "first_air_date": "2023-04-01",
            "last_air_date": "2024-05-01",
            "status": "Ended",
            "vote_average": 8.25,
            "episode_run_time": [24],
            "genres": [{"name": "Animation"}, {"name": "Drama"}],
            "content_ratings": {"results": [{"iso_3166_1": "US", "rating": "TV-14"}]},
            "created_by": [{"name": "Creator One", "profile_path": "/c.jpg"}],
            "aggregate_credits": {"cast": [{"name": "Actor One", "profile_path": "/a.jpg", "roles": [{"character": "Hero"}]}]},
            "external_ids": {"imdb_id": "tt1234567"},
            "poster_path": "/p.jpg",
            "backdrop_path": "/b.jpg"
        });
        let mut art = |size: &str, path: &str| Some(format!("{size}:{path}"));
        let meta = parse_tmdb_tv(&value, Some(123), &mut art);
        assert_eq!(meta.title.as_deref(), Some("Test Show"));
        assert_eq!(meta.year, Some(2023));
        assert_eq!(meta.end_year, Some(2024));
        assert_eq!(meta.content_rating.as_deref(), Some("TV-14"));
        assert_eq!(meta.genres, vec!["Animation", "Drama"]);
        assert_eq!(meta.ratings.tmdb, Some(8.25));
        assert_eq!(meta.cast[0].name, "Actor One");
        assert_eq!(meta.cast[0].character.as_deref(), Some("Hero"));
        assert_eq!(meta.cast[0].photo.as_deref(), Some("w185:/a.jpg"));
        assert_eq!(meta.creators[0].role.as_deref(), Some("Creator"));
        assert_eq!(meta.imdb_id.as_deref(), Some("tt1234567"));
        assert_eq!(meta.poster.as_deref(), Some("w500:/p.jpg"));
    }

    #[test]
    fn omdb_json_parses_ratings_cast_and_runtime() {
        let value = json!({
            "Response": "True",
            "Title": "Inception",
            "Year": "2010",
            "Rated": "PG-13",
            "Runtime": "148 min",
            "Genre": "Action, Sci-Fi",
            "Director": "Christopher Nolan",
            "Writer": "Christopher Nolan",
            "Actors": "Leonardo DiCaprio, Joseph Gordon-Levitt",
            "Plot": "A thief.",
            "Poster": "https://example.com/poster.jpg",
            "Ratings": [
                {"Source": "Internet Movie Database", "Value": "8.8/10"},
                {"Source": "Rotten Tomatoes", "Value": "87%"},
                {"Source": "Metacritic", "Value": "74/100"}
            ],
            "imdbID": "tt1375666"
        });
        let mut poster = |url: &str| Some(url.replace("https://example.com/", "local:"));
        let meta = parse_omdb(&value, &mut poster).unwrap();
        assert_eq!(meta.title.as_deref(), Some("Inception"));
        assert_eq!(meta.year, Some(2010));
        assert_eq!(meta.runtime, Some(148.0 * 60.0));
        assert_eq!(meta.ratings.imdb, Some(8.8));
        assert_eq!(meta.ratings.rotten_tomatoes, Some(87));
        assert_eq!(meta.ratings.metacritic, Some(74));
        assert_eq!(meta.poster.as_deref(), Some("local:poster.jpg"));
        assert_eq!(meta.cast.len(), 2);
        assert_eq!(meta.creators[0].role.as_deref(), Some("Director"));
    }

    #[test]
    fn built_in_tmdb_key_is_used_until_overridden() {
        assert!(has_builtin_tmdb_key());
        assert_eq!(effective_tmdb_key(""), DEFAULT_TMDB_API_KEY);
        assert_eq!(effective_tmdb_key("   "), DEFAULT_TMDB_API_KEY);
        assert_eq!(effective_tmdb_key(" personal-key "), "personal-key");
    }

    #[test]
    #[ignore = "uses live TMDB API"]
    fn live_tmdb_movie_and_series_lookup() {
        let art_dir = std::env::temp_dir().join(format!("era-tmdb-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&art_dir);
        let agent = build_agent().expect("agent");
        let key = effective_tmdb_key("").to_string();
        let client = Client {
            agent: &agent,
            tmdb: Some(Tmdb { bearer: is_tmdb_bearer(&key), key }),
            omdb_key: String::new(),
            language: "en-US".into(),
            art_dir: Some(art_dir.clone()),
        };
        let movie = fetch_title(&client, TitleKind::Movie, "Heat", Some(1995))
            .expect("movie fetch")
            .expect("movie match");
        assert_eq!(movie.title.as_deref(), Some("Heat"));
        assert_eq!(movie.year, Some(1995));
        assert!(movie.ratings.tmdb.is_some());
        assert!(!movie.cast.is_empty());
        assert!(movie.poster.as_deref().is_some_and(|path| Path::new(path).exists()));
        assert!(movie.backdrop.as_deref().is_some_and(|path| Path::new(path).exists()));

        let series = fetch_title(&client, TitleKind::Series, "Breaking Bad", Some(2008))
            .expect("series fetch")
            .expect("series match");
        assert_eq!(series.title.as_deref(), Some("Breaking Bad"));
        assert!(series.tmdb_id.is_some());
        assert!(!series.cast.is_empty());
        assert!(series.poster.as_deref().is_some_and(|path| Path::new(path).exists()));

        let tmdb = client.tmdb.as_ref().expect("tmdb");
        let season = fetch_season(&client, tmdb, series.tmdb_id.expect("tmdb id"), 1)
            .expect("season fetch")
            .expect("season match");
        assert!(season.episodes.len() >= 7);
        assert!(season.episodes[0].title.as_deref().is_some_and(|title| !title.is_empty()));
        assert!(season.episodes[0].still.as_deref().is_some_and(|path| Path::new(path).exists()));
        let _ = std::fs::remove_dir_all(&art_dir);
    }

    #[test]
    fn season_episodes_map_by_file_numbers_and_fall_back_by_order() {
        let items = vec![
            SeasonItem { path: r"C:\Show\Show - 02.mkv".into(), name: "02".into() },
            SeasonItem { path: r"C:\Show\Show - 01.mkv".into(), name: "01".into() },
            SeasonItem { path: r"C:\Show\Extra.mkv".into(), name: "Extra".into() },
        ];
        let episodes = vec![
            SeasonEpisode { episode_number: 1, title: Some("One".into()), overview: None, air_date: None, rating: Some(8.0), still: Some("one.png".into()) },
            SeasonEpisode { episode_number: 2, title: Some("Two".into()), overview: Some("Second".into()), air_date: Some("2024-01-02".into()), rating: None, still: None },
            SeasonEpisode { episode_number: 3, title: Some("Three".into()), overview: None, air_date: None, rating: None, still: None },
        ];
        let updates = map_season_episodes(&items, &episodes);
        assert_eq!(updates[items[0].path.as_str()].episode_number, Some(2));
        assert_eq!(updates[items[0].path.as_str()].title.as_deref(), Some("Two"));
        assert_eq!(updates[items[1].path.as_str()].episode_number, Some(1));
        assert_eq!(updates[items[2].path.as_str()].episode_number, Some(3));
        assert_eq!(updates[items[2].path.as_str()].title.as_deref(), Some("Three"));
    }
}
