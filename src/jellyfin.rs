//! Jellyfin sign-in, API client, and background catalog/progress workers.
//!
//! Network work never runs on the UI thread: browsing reads snapshots stored
//! here, while catalog refreshes, series details, images and playback reports
//! are handed to worker threads. Secrets stay in `sources.json` (DPAPI); this
//! module only reads them through [`JellyfinSource`].

use crate::sources::{
    JellyfinSource, Source, SourcesStore, is_hls_url, normalize_server_url, percent_encode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CLIENT_NAME: &str = "Era";
const TICKS_PER_SECOND: f64 = 10_000_000.0;

#[derive(Debug, Clone)]
pub enum JellyfinError {
    Unauthorized,
    Network(String),
    Server(u16, String),
    Parse(String),
    Config(String),
}

impl JellyfinError {
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Unauthorized)
    }
}

impl std::fmt::Display for JellyfinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => f.write_str("Sign in to this Jellyfin server again."),
            Self::Network(message) => write!(f, "Could not reach the Jellyfin server: {message}"),
            Self::Server(code, message) => {
                if message.is_empty() {
                    write!(f, "Jellyfin returned HTTP {code}.")
                } else {
                    write!(f, "Jellyfin returned HTTP {code}: {message}")
                }
            }
            Self::Parse(message) => write!(f, "Unexpected Jellyfin response: {message}"),
            Self::Config(message) => f.write_str(message),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoginResult {
    pub server_url: String,
    pub server_name: String,
    pub user_id: String,
    pub username: String,
    pub token: String,
}

#[derive(Clone, Debug)]
pub struct PlaybackCandidateSpec {
    pub uri: String,
    pub label: String,
    pub use_cache: bool,
    pub live: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PlaybackPlan {
    pub candidates: Vec<PlaybackCandidateSpec>,
    pub resume: Option<f64>,
    pub media_source_id: Option<String>,
    pub play_session_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct QueueItem {
    pub item_id: String,
    pub title: String,
}

pub struct JellyfinClient {
    source: JellyfinSource,
    base: String,
    agent: ureq::Agent,
}

impl JellyfinClient {
    pub fn from_source(source: &JellyfinSource) -> Result<Self, JellyfinError> {
        let base = normalize_server_url(&source.server_url).map_err(JellyfinError::Config)?;
        let agent = build_agent(source.trust_self_signed)?;
        Ok(Self { source: source.clone(), base, agent })
    }

    pub fn login(
        server_url: &str,
        username: &str,
        password: &str,
        device_id: &str,
        trust_self_signed: bool,
    ) -> Result<LoginResult, JellyfinError> {
        let base = normalize_server_url(server_url).map_err(JellyfinError::Config)?;
        if username.trim().is_empty() {
            return Err(JellyfinError::Config("Enter your Jellyfin username.".into()));
        }
        if password.is_empty() {
            return Err(JellyfinError::Config("Enter your Jellyfin password.".into()));
        }
        if device_id.trim().is_empty() {
            return Err(JellyfinError::Config("The device identifier is missing.".into()));
        }
        let agent = build_agent(trust_self_signed)?;
        let placeholder = JellyfinSource {
            server_url: base.clone(),
            device_id: device_id.to_string(),
            ..Default::default()
        };
        let authorization = media_browser_authorization(&placeholder);
        let url = format!("{base}/Users/AuthenticateByName");
        let response = agent
            .post(&url)
            .set("Authorization", &authorization)
            .set("X-Emby-Authorization", &authorization)
            .set("Accept", "application/json")
            .send_json(json!({ "Username": username.trim(), "Pw": password }));
        let auth: AuthResponse = decode_json(response)?;
        if auth.access_token.is_empty() || auth.user.id.is_empty() {
            return Err(JellyfinError::Parse("sign-in response has no access token".into()));
        }
        let server_name = fetch_public_name(&agent, &base).unwrap_or_default();
        Ok(LoginResult {
            server_url: base,
            server_name,
            user_id: auth.user.id,
            username: if auth.user.name.is_empty() { username.trim().to_string() } else { auth.user.name },
            token: auth.access_token,
        })
    }

    pub fn server_name(&self) -> Result<String, JellyfinError> {
        fetch_public_name(&self.agent, &self.base)
    }

    pub fn auth_headers(&self) -> Vec<(String, String)> {
        vec![
            ("Authorization".to_string(), media_browser_authorization(&self.source)),
            ("X-Emby-Token".to_string(), self.source.token.expose().to_string()),
        ]
    }

    fn get(&self, url: &str) -> ureq::Request {
        self.decorate(self.agent.get(url))
    }

    fn post(&self, url: &str) -> ureq::Request {
        self.decorate(self.agent.post(url))
    }

    fn decorate(&self, request: ureq::Request) -> ureq::Request {
        let token = self.source.token.expose();
        if token.is_empty() {
            request
        } else {
            request
                .set("Authorization", &media_browser_authorization(&self.source))
                .set("X-Emby-Token", token)
        }
    }

    fn views(&self) -> Result<Vec<ApiItem>, JellyfinError> {
        let url = format!("{}/Users/{}/Views", self.base, self.source.user_id);
        let response: ItemsResponse = decode_json(self.get(&url).call())?;
        Ok(response.items)
    }

    fn library_items(&self, parent_id: &str) -> Result<Vec<JfItem>, JellyfinError> {
        let url = format!("{}/Users/{}/Items", self.base, self.source.user_id);
        let response: ItemsResponse = decode_json(
            self.get(&url)
                .query("ParentId", parent_id)
                .query("Recursive", "true")
                .query("IncludeItemTypes", "Series,Movie")
                .query("Fields", ITEM_FIELDS)
                .query("SortBy", "SortName")
                .query("SortOrder", "Ascending")
                .call(),
        )?;
        Ok(response.items.iter().map(map_item).collect())
    }

    fn resume_items(&self) -> Result<Vec<JfItem>, JellyfinError> {
        let url = format!("{}/Users/{}/Items/Resume", self.base, self.source.user_id);
        let response: ItemsResponse = decode_json(
            self.get(&url)
                .query("Limit", "12")
                .query("IncludeItemTypes", "Movie,Episode")
                .query("MediaTypes", "Video")
                .query("Fields", ITEM_FIELDS)
                .call(),
        )?;
        Ok(response.items.iter().map(map_item).collect())
    }

    pub fn fetch_catalog(&self) -> Result<CatalogData, JellyfinError> {
        let server_name = self.server_name().unwrap_or_default();
        let mut libraries = Vec::new();
        for view in self.views()? {
            if view.id.is_empty() {
                continue;
            }
            match self.library_items(&view.id) {
                Ok(items) => libraries.push(JfLibrary { id: view.id, name: view.name, items }),
                Err(error) if error.is_unauthorized() => return Err(error),
                // One unreadable library (for example a music view with no
                // video items) should not hide the rest of the server.
                Err(_) => continue,
            }
        }
        let resume = self.resume_items()?;
        Ok(CatalogData { server_name, libraries, resume })
    }

    fn fetch_episodes(&self, series_id: &str) -> Result<Vec<JfItem>, JellyfinError> {
        let url = format!("{}/Shows/{}/Episodes", self.base, series_id);
        let response: ItemsResponse = decode_json(
            self.get(&url)
                .query("UserId", &self.source.user_id)
                .query("Fields", ITEM_FIELDS)
                .call(),
        )?;
        let mut episodes: Vec<JfItem> = response.items.iter().map(map_item).collect();
        for episode in &mut episodes {
            if episode.series_id.is_none() {
                episode.series_id = Some(series_id.to_string());
            }
        }
        episodes.sort_by_key(|episode| {
            (
                episode.parent_index_number.unwrap_or(0),
                episode.index_number.unwrap_or(0),
                episode.name.to_ascii_lowercase(),
            )
        });
        Ok(episodes)
    }

    pub fn fetch_series_detail(&self, series_id: &str) -> Result<JfSeriesDetail, JellyfinError> {
        let seasons_url = format!("{}/Shows/{}/Seasons", self.base, series_id);
        let seasons_response: ItemsResponse = decode_json(
            self.get(&seasons_url)
                .query("UserId", &self.source.user_id)
                .query("Fields", "Overview,ItemCounts,ImageTags")
                .call(),
        )?;
        let episodes = self.fetch_episodes(series_id)?;

        let mut seasons: Vec<JfSeason> = seasons_response
            .items
            .iter()
            .map(|season| {
                let mapped = map_item(season);
                let index = mapped.index_number.unwrap_or(0);
                JfSeason {
                    id: mapped.id,
                    name: if mapped.name.is_empty() { format!("Season {index}") } else { mapped.name },
                    index,
                    image_tag: mapped.image_tag,
                    image_path: None,
                    episodes: Vec::new(),
                }
            })
            .collect();

        if seasons.is_empty() {
            let mut by_id: HashMap<String, JfSeason> = HashMap::new();
            for episode in &episodes {
                let key = episode
                    .season_id
                    .clone()
                    .or_else(|| episode.season_name.clone())
                    .unwrap_or_else(|| "unknown".to_string());
                let index = episode.parent_index_number.unwrap_or(0);
                by_id.entry(key.clone()).or_insert_with(|| JfSeason {
                    id: key,
                    name: episode
                        .season_name
                        .clone()
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| format!("Season {index}")),
                    index,
                    image_tag: None,
                    image_path: None,
                    episodes: Vec::new(),
                });
            }
            seasons = by_id.into_values().collect();
            seasons.sort_by_key(|season| season.index);
        }

        for season in &mut seasons {
            for episode in &episodes {
                let matches = episode.season_id.as_deref() == Some(season.id.as_str())
                    || episode.season_name.as_deref() == Some(season.name.as_str())
                    || (season.id == "unknown" && episode.season_id.is_none());
                if matches {
                    season.episodes.push(episode.clone());
                }
            }
            season.episodes.sort_by_key(|episode| episode.index_number.unwrap_or(0));
        }
        Ok(JfSeriesDetail { series_id: series_id.to_string(), seasons })
    }

    /// The ordered queue for an item: every episode of its series (or just
    /// the movie itself).
    pub fn queue_for(&self, item_id: &str, fallback_title: &str) -> Vec<QueueItem> {
        let fallback = QueueItem { item_id: item_id.to_string(), title: fallback_title.to_string() };
        let url = format!("{}/Users/{}/Items/{}", self.base, self.source.user_id, item_id);
        let Ok(response) = decode_json::<ApiItem>(self.get(&url).call()) else {
            return vec![fallback];
        };
        let Some(series_id) = response.series_id.clone().filter(|id| !id.is_empty()) else {
            return vec![fallback];
        };
        let Ok(episodes) = self.fetch_episodes(&series_id) else {
            return vec![fallback];
        };
        if episodes.is_empty() {
            return vec![fallback];
        }
        episodes
            .iter()
            .map(|episode| QueueItem {
                item_id: episode.id.clone(),
                title: episode_queue_title(episode),
            })
            .collect()
    }

    pub fn resolve_playback(&self, item_id: &str) -> Result<PlaybackPlan, JellyfinError> {
        let url = format!("{}/Items/{}/PlaybackInfo", self.base, item_id);
        let response = self
            .post(&url)
            .query("UserId", &self.source.user_id)
            .send_json(playback_info_body(&self.source.user_id));
        let info: PlaybackInfoResponse = decode_json(response)?;

        let mut plan = PlaybackPlan {
            play_session_id: if info.play_session_id.is_empty() {
                None
            } else {
                Some(info.play_session_id)
            },
            ..Default::default()
        };

        for media in &info.media_sources {
            let before = plan.candidates.len();
            if media.supports_direct_play || media.supports_direct_stream {
                let direct_url = format!(
                    "{}/Videos/{}/stream?static=true&mediaSourceId={}",
                    self.base,
                    item_id,
                    percent_encode(&media.id)
                );
                plan.candidates.push(PlaybackCandidateSpec {
                    uri: direct_url,
                    label: "direct".to_string(),
                    use_cache: true,
                    live: false,
                });
            }
            if let Some(transcoding) = media.transcoding_url.as_deref() {
                let url = resolve_url(&self.base, transcoding);
                let url = strip_api_key(&url);
                if !url.is_empty() {
                    let protocol = media
                        .transcoding_sub_protocol
                        .as_deref()
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    let hls = protocol == "hls" || is_hls_url(&url);
                    plan.candidates.push(PlaybackCandidateSpec {
                        uri: url,
                        label: if hls { "hls" } else { "transcode" }.to_string(),
                        use_cache: false,
                        live: false,
                    });
                }
            }
            if plan.candidates.len() == before && media.supports_transcoding {
                // Last resort: Jellyfin's main HLS endpoint.
                let url = format!(
                    "{}/Videos/{}/master.m3u8?mediaSourceId={}&videoCodec=h264&audioCodec=aac&transcode=true",
                    self.base,
                    item_id,
                    percent_encode(&media.id)
                );
                plan.candidates.push(PlaybackCandidateSpec {
                    uri: url,
                    label: "hls".to_string(),
                    use_cache: false,
                    live: false,
                });
            }
            if !media.id.is_empty() {
                plan.media_source_id = Some(media.id.clone());
            }
            if let Some(position) = media.user_data.playback_position_ticks
                && position > 50_000_000
                && !media.user_data.played
            {
                plan.resume = Some(position as f64 / TICKS_PER_SECOND);
            }
            if plan.candidates.len() > before {
                break;
            }
        }

        if plan.candidates.is_empty() {
            return Err(JellyfinError::Parse(
                "the server did not offer a direct or HLS stream".to_string(),
            ));
        }
        Ok(plan)
    }

    pub fn fetch_image(&self, item_id: &str, image_type: &str, max_width: u32) -> Result<Vec<u8>, JellyfinError> {
        let url = format!("{}/Items/{}/Images/{}", self.base, item_id, image_type);
        let response = self
            .get(&url)
            .query("maxWidth", &max_width.to_string())
            .query("quality", "90")
            .call();
        let mut reader = match response {
            Ok(response) => response.into_reader(),
            Err(error) => return Err(map_ureq(error)),
        };
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut bytes)
            .map_err(|error| JellyfinError::Network(error.to_string()))?;
        Ok(bytes)
    }

    fn post_no_content(&self, url: &str, body: Option<Value>) -> Result<(), JellyfinError> {
        let request = self.post(url);
        let response = match body {
            Some(body) => request.send_json(body),
            None => request.send_string(""),
        };
        match response {
            Ok(_) => Ok(()),
            Err(error) => Err(map_ureq(error)),
        }
    }

    fn report(&self, path: &str, body: Value) -> Result<(), JellyfinError> {
        let url = format!("{}{}", self.base, path);
        self.post_no_content(&url, Some(body))
    }

    fn mark_played_request(&self, item_id: &str) -> Result<(), JellyfinError> {
        let url = format!("{}/Users/{}/PlayedItems/{}", self.base, self.source.user_id, item_id);
        self.post_no_content(&url, None)
    }

    fn mark_unplayed_request(&self, item_id: &str) -> Result<(), JellyfinError> {
        let url = format!("{}/Users/{}/PlayedItems/{}", self.base, self.source.user_id, item_id);
        let response = self.delete(&url).call();
        match response {
            Ok(_) => Ok(()),
            Err(error) => Err(map_ureq(error)),
        }
    }

    fn delete(&self, url: &str) -> ureq::Request {
        self.decorate(self.agent.delete(url))
    }
}

fn episode_queue_title(episode: &JfItem) -> String {
    match (episode.parent_index_number, episode.index_number) {
        (Some(season), Some(number)) => format!("S{season:02}E{number:02} · {}", episode.name),
        _ => episode.name.clone(),
    }
}

fn playback_info_body(user_id: &str) -> Value {
    // The device profile mirrors what the engine (FFmpeg) can actually play.
    // The subtitle profiles are critical: with an empty list the server
    // assumes no subtitle can be delivered, burns them in, and everything
    // transcodes to HLS — which carries a single audio track and no subtitle
    // streams, so the track menus come up empty.
    json!({
        "UserId": user_id,
        "EnableDirectPlay": true,
        "EnableDirectStream": true,
        "EnableTranscoding": true,
        "AllowVideoStreamCopy": true,
        "AllowAudioStreamCopy": true,
        "AutoOpenLiveStream": false,
        "DeviceProfile": {
            "MaxStreamingBitrate": 140_000_000,
            "DirectPlayProfiles": [{
                "Container": "mkv,mp4,m4v,mov,webm,avi,ts,m2ts,mpegts,flv,wmv,mpg,mpeg,ogv,3gp,asf,divx,mts,m2t,trp,vob",
                "Type": "Video",
                "VideoCodec": "h264,hevc,vp8,vp9,av1,mpeg4,mpeg2video,mpeg1video,vc1,wmv3,h263,theora,mjpeg",
                "AudioCodec": "aac,ac3,eac3,dts,dca,flac,mp3,mp2,opus,vorbis,pcm_s16le,pcm_s24le,pcm_f32le,truehd,alac,wmapro,wmav2"
            }],
            "TranscodingProfiles": [{
                "Container": "ts",
                "Type": "Video",
                "Protocol": "hls",
                "VideoCodec": "h264",
                "AudioCodec": "aac",
                "Context": "Streaming",
                "MaxAudioChannels": "2",
                "MinSegments": 1,
                "BreakOnNonKeyFrames": true
            }],
            "SubtitleProfiles": [
                { "Format": "srt", "Method": "External" },
                { "Format": "srt", "Method": "Embed" },
                { "Format": "subrip", "Method": "External" },
                { "Format": "subrip", "Method": "Embed" },
                { "Format": "ass", "Method": "External" },
                { "Format": "ass", "Method": "Embed" },
                { "Format": "ssa", "Method": "External" },
                { "Format": "ssa", "Method": "Embed" },
                { "Format": "vtt", "Method": "External" },
                { "Format": "vtt", "Method": "Embed" },
                { "Format": "pgssub", "Method": "Embed" },
                { "Format": "pgssub", "Method": "Encode" },
                { "Format": "dvdsub", "Method": "Embed" },
                { "Format": "dvbsub", "Method": "Embed" },
                { "Format": "sub", "Method": "Embed" },
                { "Format": "smi", "Method": "Embed" }
            ]
        }
    })
}

fn media_browser_authorization(source: &JellyfinSource) -> String {
    format!(
        "MediaBrowser Token=\"{}\", Client=\"{}\", Device=\"{}\", DeviceId=\"{}\", Version=\"{}\"",
        source.token.expose(),
        CLIENT_NAME,
        CLIENT_NAME,
        source.device_id,
        env!("CARGO_PKG_VERSION")
    )
}

fn fetch_public_name(agent: &ureq::Agent, base: &str) -> Result<String, JellyfinError> {
    let url = format!("{base}/System/Info/Public");
    let response: PublicInfo = decode_json(agent.get(&url).call())?;
    Ok(response.server_name)
}

fn decode_json<T: serde::de::DeserializeOwned>(
    response: Result<ureq::Response, ureq::Error>,
) -> Result<T, JellyfinError> {
    let response = response.map_err(map_ureq)?;
    response.into_json::<T>().map_err(|error| JellyfinError::Parse(error.to_string()))
}

fn map_ureq(error: ureq::Error) -> JellyfinError {
    match error {
        ureq::Error::Status(401, _) => JellyfinError::Unauthorized,
        ureq::Error::Status(403, response) => JellyfinError::Server(403, response.status_text().to_string()),
        ureq::Error::Status(code, response) => {
            JellyfinError::Server(code, response.status_text().to_string())
        }
        ureq::Error::Transport(transport) => JellyfinError::Network(transport.to_string()),
    }
}

// The ring provider is deliberate (no C toolchain dependency); the
// deprecation notice only complains about missing post-quantum support.
#[allow(deprecated)]
pub fn build_agent(trust_self_signed: bool) -> Result<ureq::Agent, JellyfinError> {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout_read(Duration::from_secs(20))
        .timeout_write(Duration::from_secs(15))
        .timeout(Duration::from_secs(30));
    if trust_self_signed {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(NoCertificateVerification(provider.clone()));
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| JellyfinError::Config(error.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        builder = builder.tls_config(Arc::new(config));
    }
    Ok(builder.build())
}

#[derive(Debug)]
struct NoCertificateVerification(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Resolves a server-provided relative URL against the Jellyfin base URL.
pub fn resolve_url(base: &str, url: &str) -> String {
    let url = url.trim();
    if url.to_ascii_lowercase().starts_with("http://") || url.to_ascii_lowercase().starts_with("https://") {
        return url.to_string();
    }
    let base = base.trim_end_matches('/');
    if url.starts_with('/') {
        format!("{base}{url}")
    } else {
        format!("{base}/{url}")
    }
}

/// Removes Jellyfin's `api_key` query parameter so credentials travel in
/// headers and never end up in sanitized event URIs or logs.
pub fn strip_api_key(url: &str) -> String {
    let Some((path, rest)) = url.split_once('?') else {
        return url.to_string();
    };
    let (query, fragment) = match rest.split_once('#') {
        Some((query, fragment)) => (query, Some(fragment)),
        None => (rest, None),
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("");
            !key.eq_ignore_ascii_case("api_key") && !key.eq_ignore_ascii_case("apikey")
        })
        .collect();
    let mut result = path.to_string();
    if !kept.is_empty() {
        result.push('?');
        result.push_str(&kept.join("&"));
    }
    if let Some(fragment) = fragment {
        result.push('#');
        result.push_str(fragment);
    }
    result
}

// ----- API response shapes -----

const ITEM_FIELDS: &str =
    "Overview,ProductionYear,RunTimeTicks,ImageTags,BackdropImageTags,UserData,SeriesId,SeriesName,SeasonId,SeasonName,IndexNumber,ParentIndexNumber";

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct AuthResponse {
    access_token: String,
    user: AuthUser,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct AuthUser {
    id: String,
    name: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct PublicInfo {
    server_name: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct ItemsResponse {
    items: Vec<ApiItem>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct ApiUserData {
    playback_position_ticks: Option<i64>,
    played: bool,
    played_percentage: Option<f64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct ApiMediaSource {
    id: String,
    name: String,
    path: String,
    container: String,
    supports_direct_play: bool,
    supports_direct_stream: bool,
    supports_transcoding: bool,
    transcoding_url: Option<String>,
    transcoding_sub_protocol: Option<String>,
    user_data: ApiUserData,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct PlaybackInfoResponse {
    media_sources: Vec<ApiMediaSource>,
    play_session_id: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct ApiItem {
    id: String,
    name: String,
    #[serde(rename = "Type")]
    item_type: String,
    overview: Option<String>,
    production_year: Option<i32>,
    run_time_ticks: Option<i64>,
    image_tags: HashMap<String, String>,
    backdrop_image_tags: Vec<String>,
    user_data: ApiUserData,
    series_id: Option<String>,
    series_name: Option<String>,
    season_id: Option<String>,
    season_name: Option<String>,
    index_number: Option<i32>,
    parent_index_number: Option<i32>,
}

#[derive(Clone, Debug, Default)]
pub struct CatalogData {
    pub server_name: String,
    pub libraries: Vec<JfLibrary>,
    pub resume: Vec<JfItem>,
}

// ----- stored catalog shapes -----

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct JfUserData {
    pub position_seconds: f64,
    pub played: bool,
    pub played_percentage: Option<f64>,
}

impl JfUserData {
    pub fn progress_fraction(&self, runtime_seconds: f64) -> f32 {
        if self.played {
            return 1.0;
        }
        if runtime_seconds > 0.0 {
            return (self.position_seconds / runtime_seconds).clamp(0.0, 1.0) as f32;
        }
        self.played_percentage.unwrap_or(0.0).clamp(0.0, 1.0) as f32
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JfItem {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub overview: Option<String>,
    pub year: Option<i32>,
    pub runtime_seconds: f64,
    pub image_tag: Option<String>,
    pub image_path: Option<String>,
    pub user_data: JfUserData,
    pub series_id: Option<String>,
    pub series_name: Option<String>,
    pub season_id: Option<String>,
    pub season_name: Option<String>,
    pub index_number: Option<i32>,
    pub parent_index_number: Option<i32>,
}

impl JfItem {
    pub fn is_series(&self) -> bool {
        self.kind.eq_ignore_ascii_case("Series")
    }

    pub fn is_episode(&self) -> bool {
        self.kind.eq_ignore_ascii_case("Episode")
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JfLibrary {
    pub id: String,
    pub name: String,
    pub items: Vec<JfItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum JellyfinStatus {
    #[default]
    Offline,
    Loading,
    Ready,
    NeedsAuth,
    Error(String),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JellyfinSnapshot {
    pub source_id: String,
    pub server_name: String,
    pub libraries: Vec<JfLibrary>,
    pub resume: Vec<JfItem>,
    pub status: JellyfinStatus,
    pub updated: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JfSeason {
    pub id: String,
    pub name: String,
    pub index: i32,
    pub image_tag: Option<String>,
    pub image_path: Option<String>,
    pub episodes: Vec<JfItem>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JfSeriesDetail {
    pub series_id: String,
    pub seasons: Vec<JfSeason>,
}

#[derive(Clone, Debug)]
pub enum DetailState {
    Loading,
    Ready(Arc<JfSeriesDetail>),
    Failed(String),
}

fn map_item(item: &ApiItem) -> JfItem {
    let ticks = item.run_time_ticks.unwrap_or(0).max(0);
    JfItem {
        id: item.id.clone(),
        name: item.name.clone(),
        kind: item.item_type.clone(),
        overview: item.overview.clone().filter(|text| !text.trim().is_empty()),
        year: item.production_year,
        runtime_seconds: ticks as f64 / TICKS_PER_SECOND,
        image_tag: item.image_tags.get("Primary").cloned().filter(|tag| !tag.is_empty()),
        image_path: None,
        user_data: JfUserData {
            position_seconds: item.user_data.playback_position_ticks.unwrap_or(0).max(0) as f64
                / TICKS_PER_SECOND,
            played: item.user_data.played,
            played_percentage: item.user_data.played_percentage,
        },
        series_id: item.series_id.clone().filter(|id| !id.is_empty()),
        series_name: item.series_name.clone().filter(|name| !name.is_empty()),
        season_id: item.season_id.clone().filter(|id| !id.is_empty()),
        season_name: item.season_name.clone().filter(|name| !name.is_empty()),
        index_number: item.index_number,
        parent_index_number: item.parent_index_number,
    }
}

// ----- background workers -----

enum CatalogJob {
    Refresh { source: Source },
    FetchSeries { source_id: String, series_id: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProgressKind {
    Started,
    Progress,
    Stopped,
    MarkPlayed,
    MarkUnplayed,
}

struct ProgressJob {
    source_id: String,
    source: JellyfinSource,
    kind: ProgressKind,
    item_id: String,
    media_source_id: Option<String>,
    play_session_id: Option<String>,
    position_seconds: f64,
    paused: bool,
    direct_play: bool,
}

struct ImageJob {
    source_id: String,
    item_id: String,
    image_type: String,
    image_tag: String,
}

struct Inner {
    data_dir: Option<PathBuf>,
    sources: SourcesStore,
    state: Mutex<State>,
    version: AtomicU64,
    waker: Mutex<Option<rust_glass::Waker>>,
    catalog_tx: Sender<CatalogJob>,
    progress_tx: Sender<ProgressJob>,
    image_tx: Sender<ImageJob>,
}

#[derive(Default)]
struct State {
    snapshots: HashMap<String, Arc<JellyfinSnapshot>>,
    details: HashMap<String, DetailState>,
    detail_failed: HashMap<String, Instant>,
    images_requested: HashSet<String>,
}

#[derive(Clone)]
pub struct JellyfinStore {
    inner: Arc<Inner>,
}

impl JellyfinStore {
    pub fn new(data_dir: Option<PathBuf>, sources: SourcesStore) -> Self {
        let (catalog_tx, catalog_rx) = mpsc::channel::<CatalogJob>();
        let (progress_tx, progress_rx) = mpsc::channel::<ProgressJob>();
        let (image_tx, image_rx) = mpsc::channel::<ImageJob>();
        let inner = Arc::new(Inner {
            data_dir: data_dir.clone(),
            sources: sources.clone(),
            state: Mutex::new(State::default()),
            version: AtomicU64::new(0),
            waker: Mutex::new(None),
            catalog_tx,
            progress_tx,
            image_tx,
        });

        // Load any cached snapshots so browsing works offline immediately.
        let mut snapshots = HashMap::new();
        for source in sources.snapshot() {
            if source.is_jellyfin()
                && let Some(snapshot) = load_snapshot(data_dir.as_deref(), &source.id)
            {
                snapshots.insert(source.id.clone(), Arc::new(snapshot));
            }
        }
        if let Ok(mut state) = inner.state.lock() {
            state.snapshots = snapshots;
        }

        {
            let inner = Arc::downgrade(&inner);
            std::thread::Builder::new()
                .name("era-jellyfin-catalog".into())
                .spawn(move || catalog_worker(inner, catalog_rx))
                .ok();
        }
        {
            let inner = Arc::downgrade(&inner);
            std::thread::Builder::new()
                .name("era-jellyfin-images".into())
                .spawn(move || image_worker(inner, image_rx))
                .ok();
        }
        {
            let inner = Arc::downgrade(&inner);
            std::thread::Builder::new()
                .name("era-jellyfin-progress".into())
                .spawn(move || progress_worker(inner, progress_rx))
                .ok();
        }

        let store = Self { inner };
        store.refresh_all();
        store
    }

    pub fn set_waker(&self, waker: rust_glass::Waker) {
        if let Ok(mut slot) = self.inner.waker.lock() {
            *slot = Some(waker);
        }
    }

    fn bump(&self) {
        self.inner.version.fetch_add(1, Ordering::Release);
        self.inner.wake();
    }

    pub fn refresh_all(&self) {
        for source in self.inner.sources.snapshot() {
            if source.is_jellyfin() {
                self.refresh(&source);
            }
        }
    }

    pub fn refresh(&self, source: &Source) {
        let Some(jellyfin) = source.jellyfin() else { return };
        let server_name = jellyfin.server_name.clone();
        {
            let Ok(mut state) = self.inner.state.lock() else { return };
            let snapshot = state
                .snapshots
                .entry(source.id.clone())
                .or_insert_with(|| Arc::new(JellyfinSnapshot {
                    source_id: source.id.clone(),
                    server_name: server_name.clone(),
                    ..Default::default()
                }));
            let snapshot = Arc::make_mut(snapshot);
            if snapshot.server_name.is_empty() {
                snapshot.server_name = server_name;
            }
            snapshot.status = JellyfinStatus::Loading;
        }
        self.bump();
        let _ = self.inner.catalog_tx.send(CatalogJob::Refresh { source: source.clone() });
    }

    pub fn snapshot(&self, source_id: &str) -> Option<Arc<JellyfinSnapshot>> {
        self.inner
            .state
            .lock()
            .ok()
            .and_then(|state| state.snapshots.get(source_id).cloned())
    }

    pub fn detail(&self, source_id: &str, series_id: &str) -> Option<DetailState> {
        let key = detail_key(source_id, series_id);
        self.inner.state.lock().ok().and_then(|state| state.details.get(&key).cloned())
    }

    pub fn forget(&self, source_id: &str) {
        let prefix = format!("{source_id}:");
        if let Ok(mut state) = self.inner.state.lock() {
            state.snapshots.remove(source_id);
            state.details.retain(|key, _| !key.starts_with(&prefix));
            state.detail_failed.retain(|key, _| !key.starts_with(&prefix));
            state.images_requested.retain(|key| !key.starts_with(&prefix));
        }
        if let Some(dir) = source_dir(self.inner.data_dir.as_deref(), source_id) {
            let _ = std::fs::remove_dir_all(dir);
        }
        self.bump();
    }

    pub fn request_detail(&self, source_id: &str, series_id: &str) {
        let key = detail_key(source_id, series_id);
        {
            let Ok(mut state) = self.inner.state.lock() else { return };
            // Called by the page on every draw. Never re-read cache files,
            // retry a failed server every frame, or queue a duplicate fetch.
            match state.details.get(&key) {
                Some(DetailState::Ready(_) | DetailState::Loading) => return,
                Some(DetailState::Failed(_)) if state.detail_failed.get(&key)
                    .is_some_and(|when| when.elapsed() < Duration::from_secs(30)) => return,
                _ => {}
            }
            state.detail_failed.remove(&key);
            state.details.insert(key.clone(), DetailState::Loading);
        }
        self.bump();
        if self.inner.catalog_tx.send(CatalogJob::FetchSeries {
            source_id: source_id.to_string(),
            series_id: series_id.to_string(),
        }).is_err() {
            set_detail_failure(&self.inner, &key, "Catalog worker is unavailable".into());
        }
    }

    /// The ordered queue for an item: every episode of its series (or just
    /// the item itself for a movie). The live catalog is preferred; when the
    /// series episodes cannot be fetched, the cached series detail stands
    /// in, so the queue — and autoplay with it — survives a brief server
    /// hiccup at the moment an episode is opened.
    pub fn queue_for(&self, source_id: &str, item_id: &str, fallback_title: &str) -> Vec<QueueItem> {
        let client = self
            .inner
            .sources
            .get(source_id)
            .filter(|source| source.is_jellyfin())
            .and_then(|source| {
                let jellyfin = source.jellyfin()?;
                JellyfinClient::from_source(jellyfin).ok()
            });
        if let Some(client) = client {
            let queue = client.queue_for(item_id, fallback_title);
            // A single entry means the series episodes could not be fetched
            // live; the cached detail may still know them.
            if queue.len() > 1 {
                return queue;
            }
        }
        if let Some(queue) = self.cached_queue(source_id, item_id) {
            return queue;
        }
        vec![QueueItem { item_id: item_id.to_string(), title: fallback_title.to_string() }]
    }

    /// The queue built from a cached series detail that contains `item_id`.
    fn cached_queue(&self, source_id: &str, item_id: &str) -> Option<Vec<QueueItem>> {
        let state = self.inner.state.lock().ok()?;
        let prefix = format!("{source_id}:");
        for (key, detail) in state.details.iter() {
            if !key.starts_with(&prefix) {
                continue;
            }
            let DetailState::Ready(detail) = detail else { continue };
            let contains = detail
                .seasons
                .iter()
                .any(|season| season.episodes.iter().any(|episode| episode.id == item_id));
            if !contains {
                continue;
            }
            return Some(
                detail
                    .seasons
                    .iter()
                    .flat_map(|season| season.episodes.iter())
                    .map(|episode| QueueItem {
                        item_id: episode.id.clone(),
                        title: episode_queue_title(episode),
                    })
                    .collect(),
            );
        }
        None
    }

    fn request_images_for_snapshot(&self, source_id: &str, snapshot: &JellyfinSnapshot) {
        let mut jobs = Vec::new();
        {
            let Ok(mut state) = self.inner.state.lock() else { return };
            for item in snapshot.resume.iter().chain(
                snapshot.libraries.iter().flat_map(|library| library.items.iter()),
            ) {
                let Some(tag) = item.image_tag.as_deref().filter(|tag| !tag.is_empty()) else {
                    continue;
                };
                if item.image_path.as_deref().is_some_and(|path| Path::new(path).is_file()) {
                    continue;
                }
                let key = format!("{source_id}:{}:Primary:{tag}", item.id);
                if state.images_requested.insert(key) {
                    jobs.push(ImageJob {
                        source_id: source_id.to_string(),
                        item_id: item.id.clone(),
                        image_type: "Primary".to_string(),
                        image_tag: tag.to_string(),
                    });
                }
            }
        }
        for job in jobs {
            let _ = self.inner.image_tx.send(job);
        }
    }

    fn request_images_for_detail(&self, source_id: &str, detail: &JfSeriesDetail) {
        let mut jobs = Vec::new();
        {
            let Ok(mut state) = self.inner.state.lock() else { return };
            for season in &detail.seasons {
                if let Some(tag) = season.image_tag.as_deref().filter(|tag| !tag.is_empty())
                    && !season.image_path.as_deref().is_some_and(|path| Path::new(path).is_file())
                {
                    let key = format!("{source_id}:{}:Primary:{tag}", season.id);
                    if state.images_requested.insert(key) {
                        jobs.push(ImageJob {
                            source_id: source_id.to_string(),
                            item_id: season.id.clone(),
                            image_type: "Primary".to_string(),
                            image_tag: tag.to_string(),
                        });
                    }
                }
                for episode in &season.episodes {
                    let Some(tag) = episode.image_tag.as_deref().filter(|tag| !tag.is_empty()) else {
                        continue;
                    };
                    if episode.image_path.as_deref().is_some_and(|path| Path::new(path).is_file()) {
                        continue;
                    }
                    let key = format!("{source_id}:{}:Primary:{tag}", episode.id);
                    if state.images_requested.insert(key) {
                        jobs.push(ImageJob {
                            source_id: source_id.to_string(),
                            item_id: episode.id.clone(),
                            image_type: "Primary".to_string(),
                            image_tag: tag.to_string(),
                        });
                    }
                }
            }
        }
        for job in jobs {
            let _ = self.inner.image_tx.send(job);
        }
    }

    pub fn report_started(
        &self,
        source_id: &str,
        item_id: &str,
        media_source_id: Option<&str>,
        play_session_id: Option<&str>,
        position_seconds: f64,
        direct_play: bool,
    ) {
        self.enqueue_progress(
            source_id,
            ProgressKind::Started,
            item_id,
            media_source_id,
            play_session_id,
            position_seconds,
            false,
            direct_play,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn report_progress(
        &self,
        source_id: &str,
        item_id: &str,
        media_source_id: Option<&str>,
        play_session_id: Option<&str>,
        position_seconds: f64,
        paused: bool,
        direct_play: bool,
    ) {
        self.enqueue_progress(
            source_id,
            ProgressKind::Progress,
            item_id,
            media_source_id,
            play_session_id,
            position_seconds,
            paused,
            direct_play,
        );
    }

    pub fn report_stopped(
        &self,
        source_id: &str,
        item_id: &str,
        media_source_id: Option<&str>,
        play_session_id: Option<&str>,
        position_seconds: f64,
    ) {
        self.enqueue_progress(
            source_id,
            ProgressKind::Stopped,
            item_id,
            media_source_id,
            play_session_id,
            position_seconds,
            true,
            true,
        );
        self.apply_local_progress(source_id, item_id, Some(position_seconds.max(0.0)), None);
    }

    pub fn mark_played(&self, source_id: &str, item_id: &str) {
        self.enqueue_progress(
            source_id,
            ProgressKind::MarkPlayed,
            item_id,
            None,
            None,
            0.0,
            false,
            true,
        );
        self.apply_local_progress(source_id, item_id, Some(0.0), Some(true));
    }

    pub fn mark_unplayed(&self, source_id: &str, item_id: &str) {
        self.enqueue_progress(
            source_id,
            ProgressKind::MarkUnplayed,
            item_id,
            None,
            None,
            0.0,
            false,
            true,
        );
        self.apply_local_progress(source_id, item_id, None, Some(false));
    }

    /// Keeps the cached snapshot/detail in step with progress reports so the
    /// browse pages update immediately instead of waiting for a full refresh.
    fn apply_local_progress(
        &self,
        source_id: &str,
        item_id: &str,
        position: Option<f64>,
        played: Option<bool>,
    ) {
        let mut snapshot_saved = None;
        let mut details_saved = Vec::new();
        if let Ok(mut state) = self.inner.state.lock() {
            if let Some(snapshot) = state.snapshots.get_mut(source_id) {
                let mut changed = false;
                let data = Arc::make_mut(snapshot);
                for item in data.resume.iter_mut().chain(
                    data
                        .libraries
                        .iter_mut()
                        .flat_map(|library| library.items.iter_mut()),
                ) {
                    if item.id != item_id {
                        continue;
                    }
                    if let Some(position) = position
                        && item.user_data.position_seconds != position
                    {
                        item.user_data.position_seconds = position;
                        changed = true;
                    }
                    if let Some(played) = played
                        && item.user_data.played != played
                    {
                        item.user_data.played = played;
                        if played {
                            item.user_data.position_seconds = 0.0;
                        }
                        changed = true;
                    }
                }
                if played == Some(true) {
                    let before = data.resume.len();
                    data.resume.retain(|item| item.id != item_id);
                    changed |= data.resume.len() != before;
                }
                if changed {
                    snapshot_saved = Some(snapshot.clone());
                }
            }
            let prefix = format!("{source_id}:");
            for (key, detail_state) in state.details.iter_mut() {
                if !key.starts_with(&prefix) {
                    continue;
                }
                if let DetailState::Ready(detail) = detail_state
                    && detail.seasons.iter().any(|s| s.episodes.iter().any(|item| item.id == item_id))
                {
                    let mut changed = false;
                    for season in &mut Arc::make_mut(detail).seasons {
                        for episode in &mut season.episodes {
                            if episode.id != item_id {
                                continue;
                            }
                            if let Some(position) = position
                                && episode.user_data.position_seconds != position
                            {
                                episode.user_data.position_seconds = position;
                                changed = true;
                            }
                            if let Some(played) = played
                                && episode.user_data.played != played
                            {
                                episode.user_data.played = played;
                                if played {
                                    episode.user_data.position_seconds = 0.0;
                                }
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        details_saved.push(detail.clone());
                    }
                }
            }
        }
        let mut changed = false;
        if let Some(snapshot) = snapshot_saved {
            save_snapshot(self.inner.data_dir.as_deref(), &snapshot);
            changed = true;
        }
        for detail in details_saved {
            save_detail(self.inner.data_dir.as_deref(), source_id, &detail);
            changed = true;
        }
        if changed {
            self.bump();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_progress(
        &self,
        source_id: &str,
        kind: ProgressKind,
        item_id: &str,
        media_source_id: Option<&str>,
        play_session_id: Option<&str>,
        position_seconds: f64,
        paused: bool,
        direct_play: bool,
    ) {
        let Some(source) = self.inner.sources.get(source_id) else { return };
        let Some(jellyfin) = source.jellyfin() else { return };
        let _ = self.inner.progress_tx.send(ProgressJob {
            source_id: source_id.to_string(),
            source: jellyfin.clone(),
            kind,
            item_id: item_id.to_string(),
            media_source_id: media_source_id.map(str::to_string),
            play_session_id: play_session_id.map(str::to_string),
            position_seconds,
            paused,
            direct_play,
        });
    }
}

impl Inner {
    fn wake(&self) {
        if let Ok(slot) = self.waker.lock()
            && let Some(waker) = slot.as_ref()
        {
            waker.wake();
        }
    }

    fn set_snapshot(&self, source_id: &str, snapshot: Arc<JellyfinSnapshot>) {
        if let Ok(mut state) = self.state.lock() {
            state.snapshots.insert(source_id.to_string(), snapshot);
        }
        self.version.fetch_add(1, Ordering::Release);
        self.wake();
    }

    fn set_status(&self, source_id: &str, status: JellyfinStatus) {
        if let Ok(mut state) = self.state.lock() {
            let snapshot = state
                .snapshots
                .entry(source_id.to_string())
                .or_insert_with(|| Arc::new(JellyfinSnapshot {
                    source_id: source_id.to_string(),
                    ..Default::default()
                }));
            Arc::make_mut(snapshot).status = status;
        }
        self.version.fetch_add(1, Ordering::Release);
        self.wake();
    }

    fn set_image(&self, source_id: &str, item_id: &str, path: &str) {
        let mut snapshot_changed = false;
        let mut detail_changed: Option<String> = None;
        if let Ok(mut state) = self.state.lock() {
            if let Some(snapshot) = state.snapshots.get_mut(source_id) {
                let snapshot = Arc::make_mut(snapshot);
                for item in snapshot.resume.iter_mut().chain(
                    snapshot
                        .libraries
                        .iter_mut()
                        .flat_map(|library| library.items.iter_mut()),
                ) {
                    if item.id == item_id && item.image_path.as_deref() != Some(path) {
                        item.image_path = Some(path.to_string());
                        snapshot_changed = true;
                    }
                }
            }
            let prefix = format!("{source_id}:");
            for (key, detail) in state.details.iter_mut() {
                if !key.starts_with(&prefix) {
                    continue;
                }
                if let DetailState::Ready(detail) = detail
                    && detail.seasons.iter().any(|s| s.id == item_id || s.episodes.iter().any(|item| item.id == item_id))
                {
                    let mut changed = false;
                    for season in &mut Arc::make_mut(detail).seasons {
                        if season.id == item_id && season.image_path.as_deref() != Some(path) {
                            season.image_path = Some(path.to_string());
                            changed = true;
                        }
                        for episode in &mut season.episodes {
                            if episode.id == item_id && episode.image_path.as_deref() != Some(path) {
                                episode.image_path = Some(path.to_string());
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        detail_changed = Some(detail.series_id.clone());
                    }
                }
            }
        }
        if snapshot_changed {
            let snapshot = self.state.lock().ok().and_then(|state| state.snapshots.get(source_id).cloned());
            if let Some(snapshot) = snapshot {
                save_snapshot(self.data_dir.as_deref(), &snapshot);
            }
        }
        if let Some(series_id) = detail_changed {
            let detail = self
                .state
                .lock()
                .ok()
                .and_then(|state| state.details.get(&detail_key(source_id, &series_id)).cloned());
            if let Some(DetailState::Ready(detail)) = detail {
                save_detail(self.data_dir.as_deref(), source_id, &detail);
            }
        }
        self.version.fetch_add(1, Ordering::Release);
        self.wake();
    }
}

// Idle workers must not keep their own channel senders (or a catalog)
// alive after the last store is dropped.
fn catalog_worker(store: Weak<Inner>, receiver: mpsc::Receiver<CatalogJob>) {
    while let Ok(job) = receiver.recv() {
        let Some(inner) = store.upgrade() else { break };
        match job {
            CatalogJob::Refresh { source } => refresh_catalog(&inner, &source),
            CatalogJob::FetchSeries { source_id, series_id } => fetch_series(&inner, &source_id, &series_id),
        }
    }
}

fn refresh_catalog(inner: &Arc<Inner>, source: &Source) {
    let Some(jellyfin) = source.jellyfin() else { return };
    let client = match JellyfinClient::from_source(jellyfin) {
        Ok(client) => client,
        Err(error) => {
            inner.set_status(&source.id, JellyfinStatus::Error(error.to_string()));
            return;
        }
    };
    match client.fetch_catalog() {
        Ok(data) => {
            let old_images = images_from_snapshot(inner, &source.id);
            let mut snapshot = JellyfinSnapshot {
                source_id: source.id.clone(),
                server_name: if data.server_name.is_empty() {
                    jellyfin.server_name.clone()
                } else {
                    data.server_name.clone()
                },
                libraries: data.libraries,
                resume: data.resume,
                status: JellyfinStatus::Ready,
                updated: unix_seconds(),
            };
            inherit_images(&mut snapshot, &old_images);
            if !snapshot.server_name.is_empty() {
                inner.sources.set_jellyfin_server_name(&source.id, &snapshot.server_name);
            }
            save_snapshot(inner.data_dir.as_deref(), &snapshot);
            let snapshot = Arc::new(snapshot);
            inner.set_snapshot(&source.id, snapshot.clone());
            let store = JellyfinStore { inner: inner.clone() };
            store.request_images_for_snapshot(&source.id, &snapshot);
        }
        Err(error) => {
            let status = if error.is_unauthorized() {
                JellyfinStatus::NeedsAuth
            } else {
                JellyfinStatus::Error(error.to_string())
            };
            inner.set_status(&source.id, status);
        }
    }
}

fn fetch_series(inner: &Arc<Inner>, source_id: &str, series_id: &str) {
    let key = detail_key(source_id, series_id);
    let cached = load_detail(inner.data_dir.as_deref(), source_id, series_id);
    {
        let Ok(mut state) = inner.state.lock() else { return };
        if !matches!(state.details.get(&key), Some(DetailState::Loading)) {
            return; // The source was removed while the read was in flight.
        }
        if let Some(cached) = cached {
            state.details.insert(key.clone(), DetailState::Ready(Arc::new(cached)));
            drop(state);
            inner.version.fetch_add(1, Ordering::Release);
            inner.wake();
        }
    }
    let source = inner.sources.get(source_id);
    let Some(jellyfin) = source.as_ref().and_then(Source::jellyfin) else {
        set_detail_failure(inner, &key, "Jellyfin source is unavailable".into());
        return;
    };
    let client = match JellyfinClient::from_source(jellyfin) {
        Ok(client) => client,
        Err(error) => {
            set_detail_failure(inner, &key, error.to_string());
            return;
        }
    };
    match client.fetch_series_detail(series_id) {
        Ok(mut detail) => {
            // Carry over any already known image paths.
            if let Ok(state) = inner.state.lock()
                && let Some(DetailState::Ready(old)) = state.details.get(&key)
            {
                let mut paths = HashMap::new();
                for season in &old.seasons {
                    if let Some(path) = &season.image_path {
                        paths.insert(season.id.clone(), path.clone());
                    }
                    for episode in &season.episodes {
                        if let Some(path) = &episode.image_path {
                            paths.insert(episode.id.clone(), path.clone());
                        }
                    }
                }
                for season in &mut detail.seasons {
                    if season.image_path.is_none() {
                        season.image_path = paths.get(&season.id).cloned();
                    }
                    for episode in &mut season.episodes {
                        if episode.image_path.is_none() {
                            episode.image_path = paths.get(&episode.id).cloned();
                        }
                    }
                }
            }
            let detail = Arc::new(detail);
            if let Ok(mut state) = inner.state.lock() {
                let Some(slot) = state.details.get_mut(&key) else { return };
                *slot = DetailState::Ready(detail.clone());
            }
            save_detail(inner.data_dir.as_deref(), source_id, &detail);
            inner.version.fetch_add(1, Ordering::Release);
            inner.wake();
            let store = JellyfinStore { inner: inner.clone() };
            store.request_images_for_detail(source_id, &detail);
        }
        Err(error) => {
            set_detail_failure(inner, &key, error.to_string());
        }
    }
}

fn set_detail_failure(inner: &Arc<Inner>, key: &str, message: String) {
    if let Ok(mut state) = inner.state.lock()
        && matches!(state.details.get(key), Some(DetailState::Loading))
    {
        state.details.insert(key.to_string(), DetailState::Failed(message));
        state.detail_failed.insert(key.to_string(), Instant::now());
        inner.version.fetch_add(1, Ordering::Release);
        drop(state);
        inner.wake();
    }
}

fn image_worker(store: Weak<Inner>, receiver: mpsc::Receiver<ImageJob>) {
    while let Ok(job) = receiver.recv() {
        let Some(inner) = store.upgrade() else { break };
        let Some(source) = inner.sources.get(&job.source_id) else { continue };
        let Some(jellyfin) = source.jellyfin() else { continue };
        let Some(data_dir) = inner.data_dir.as_deref() else { continue };
        let Ok(client) = JellyfinClient::from_source(jellyfin) else { continue };
        let Ok(bytes) = client.fetch_image(&job.item_id, &job.image_type, 480) else { continue };
        let Ok(format) = image::guess_format(&bytes) else { continue };
        let Some(extension) = format.extensions_str().first().copied() else { continue };
        let directory = data_dir.join("jellyfin").join(safe_component(&job.source_id)).join("images");
        if std::fs::create_dir_all(&directory).is_err() {
            continue;
        }
        let filename = format!(
            "{}-{}-{}.{}",
            safe_component(&job.item_id),
            safe_component(&job.image_type.to_ascii_lowercase()),
            safe_component(&job.image_tag),
            extension
        );
        let path = directory.join(filename);
        let temp = path.with_extension(format!("{extension}.tmp"));
        if std::fs::write(&temp, &bytes).is_err() {
            continue;
        }
        if std::fs::rename(&temp, &path).is_err() {
            let _ = std::fs::remove_file(&temp);
            continue;
        }
        if let Some(path) = path.to_str() {
            inner.set_image(&job.source_id, &job.item_id, path);
        }
    }
}

fn progress_worker(store: Weak<Inner>, receiver: mpsc::Receiver<ProgressJob>) {
    while let Ok(job) = receiver.recv() {
        let Ok(client) = JellyfinClient::from_source(&job.source) else { continue };
        let ticks = (job.position_seconds.max(0.0) * TICKS_PER_SECOND).round() as i64;
        let result = match job.kind {
            ProgressKind::MarkPlayed => client.mark_played_request(&job.item_id),
            ProgressKind::MarkUnplayed => client.mark_unplayed_request(&job.item_id),
            ProgressKind::Started | ProgressKind::Progress | ProgressKind::Stopped => {
                let path = match job.kind {
                    ProgressKind::Started => "/Sessions/Playing",
                    ProgressKind::Progress => "/Sessions/Playing/Progress",
                    ProgressKind::Stopped => "/Sessions/Playing/Stopped",
                    ProgressKind::MarkPlayed | ProgressKind::MarkUnplayed => unreachable!(),
                };
                let mut body = json!({
                    "ItemId": job.item_id,
                    "PositionTicks": ticks,
                    "IsPaused": job.paused,
                    "IsMuted": false,
                    "PlayMethod": if job.direct_play { "DirectPlay" } else { "Transcode" },
                    "CanSeek": true,
                });
                if let Some(id) = &job.media_source_id {
                    body["MediaSourceId"] = json!(id);
                }
                if let Some(id) = &job.play_session_id {
                    body["PlaySessionId"] = json!(id);
                }
                client.report(path, body)
            }
        };
        if let Err(error) = result
            && error.is_unauthorized()
            && let Some(inner) = store.upgrade()
        {
            inner.set_status(&job.source_id, JellyfinStatus::NeedsAuth);
        }
    }
}

fn detail_key(source_id: &str, series_id: &str) -> String {
    format!("{source_id}:{series_id}")
}

fn images_from_snapshot(inner: &Arc<Inner>, source_id: &str) -> HashMap<String, String> {
    let mut images = HashMap::new();
    if let Ok(state) = inner.state.lock()
        && let Some(snapshot) = state.snapshots.get(source_id)
    {
        for item in snapshot
            .resume
            .iter()
            .chain(snapshot.libraries.iter().flat_map(|library| library.items.iter()))
        {
            if let Some(path) = &item.image_path {
                images.insert(item.id.clone(), path.clone());
            }
        }
    }
    images
}

fn inherit_images(snapshot: &mut JellyfinSnapshot, images: &HashMap<String, String>) {
    for item in snapshot
        .resume
        .iter_mut()
        .chain(snapshot.libraries.iter_mut().flat_map(|library| library.items.iter_mut()))
    {
        if item.image_path.is_none() {
            item.image_path = images.get(&item.id).cloned().filter(|path| Path::new(path).is_file());
        }
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(0)
}

pub fn safe_component(text: &str) -> String {
    let safe: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if safe.is_empty() { "x".to_string() } else { safe }
}

fn source_dir(data_dir: Option<&Path>, source_id: &str) -> Option<PathBuf> {
    data_dir.map(|dir| dir.join("jellyfin").join(safe_component(source_id)))
}

fn save_snapshot(data_dir: Option<&Path>, snapshot: &JellyfinSnapshot) {
    let Some(dir) = source_dir(data_dir, &snapshot.source_id) else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    // load_snapshot always resets status to Offline.
    let Ok(text) = serde_json::to_vec_pretty(snapshot) else { return };
    let path = dir.join("catalog.json");
    let temp = dir.join("catalog.json.tmp");
    if std::fs::write(&temp, text).is_ok() {
        let _ = std::fs::rename(&temp, &path);
    }
}

fn load_snapshot(data_dir: Option<&Path>, source_id: &str) -> Option<JellyfinSnapshot> {
    let dir = source_dir(data_dir, source_id)?;
    let text = std::fs::read_to_string(dir.join("catalog.json")).ok()?;
    let mut snapshot: JellyfinSnapshot = serde_json::from_str(&text).ok()?;
    snapshot.source_id = source_id.to_string();
    snapshot.status = JellyfinStatus::Offline;
    Some(snapshot)
}

fn save_detail(data_dir: Option<&Path>, source_id: &str, detail: &JfSeriesDetail) {
    let Some(dir) = source_dir(data_dir, source_id) else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(text) = serde_json::to_string_pretty(detail) else { return };
    let name = format!("series-{}.json", safe_component(&detail.series_id));
    let path = dir.join(&name);
    let temp = dir.join(format!("{name}.tmp"));
    if std::fs::write(&temp, text).is_ok() {
        let _ = std::fs::rename(&temp, &path);
    }
}

fn load_detail(data_dir: Option<&Path>, source_id: &str, series_id: &str) -> Option<JfSeriesDetail> {
    let dir = source_dir(data_dir, source_id)?;
    let name = format!("series-{}.json", safe_component(series_id));
    let text = std::fs::read_to_string(dir.join(name)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Creates a fresh device id for a new Jellyfin sign-in.
pub fn new_device_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("era-{nanos:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_api_key_but_keeps_other_parameters() {
        assert_eq!(
            strip_api_key("https://jf.local/videos/1/master.m3u8?api_key=secret&MediaSourceId=abc&tag=1"),
            "https://jf.local/videos/1/master.m3u8?MediaSourceId=abc&tag=1"
        );
        assert_eq!(
            strip_api_key("https://jf.local/videos/1/master.m3u8?api_key=secret"),
            "https://jf.local/videos/1/master.m3u8"
        );
        assert_eq!(strip_api_key("https://jf.local/plain"), "https://jf.local/plain");
    }

    #[test]
    fn resolves_relative_urls() {
        assert_eq!(
            resolve_url("http://jf.local:8096", "/videos/1/master.m3u8?x=1"),
            "http://jf.local:8096/videos/1/master.m3u8?x=1"
        );
        assert_eq!(
            resolve_url("http://jf.local:8096/", "videos/1/master.m3u8"),
            "http://jf.local:8096/videos/1/master.m3u8"
        );
        assert_eq!(
            resolve_url("http://jf.local", "https://cdn.example/x.m3u8"),
            "https://cdn.example/x.m3u8"
        );
    }

    #[test]
    fn maps_item_fields_and_resume() {
        let item: ApiItem = serde_json::from_value(json!({
            "Id": "abc",
            "Name": "Pilot",
            "Type": "Episode",
            "RunTimeTicks": 3000000000i64,
            "ImageTags": {"Primary": "tag"},
            "UserData": {"PlaybackPositionTicks": 600000000i64, "Played": false},
            "SeriesId": "s1",
            "IndexNumber": 1,
            "ParentIndexNumber": 2
        }))
        .unwrap();
        let mapped = map_item(&item);
        assert_eq!(mapped.runtime_seconds, 300.0);
        assert_eq!(mapped.user_data.position_seconds, 60.0);
        assert!(mapped.is_episode());
    }

    fn episode_item(id: &str, index: i32) -> JfItem {
        JfItem {
            id: id.to_string(),
            name: format!("Episode {index}"),
            kind: "Episode".to_string(),
            index_number: Some(index),
            parent_index_number: Some(1),
            ..Default::default()
        }
    }

    /// One read of each cached view as used by the series page. No
    /// network, disk, painting or server credentials are involved.
    #[test]
    #[ignore = "Run with --release and --nocapture"]
    fn measure_browsing_snapshot() {
        let store = JellyfinStore::new(None, SourcesStore::load(None));
        let mut state = store.inner.state.lock().unwrap();
        let items = (1..=10_000).map(|i| episode_item(&format!("e{i}"), i)).collect();
        state.snapshots.insert("jf1".into(), JellyfinSnapshot {
            libraries: vec![JfLibrary { items, ..Default::default() }],
            ..Default::default()
        }.into());
        state.details.insert(detail_key("jf1", "s1"), DetailState::Ready(JfSeriesDetail {
            series_id: "s1".into(),
            seasons: vec![JfSeason {
                episodes: (1..=1_000).map(|i| episode_item(&format!("e{i}"), i)).collect(),
                ..Default::default()
            }],
        }.into()));
        drop(state);
        let mut times = Vec::new();
        for i in 0..60 {
            let start = std::time::Instant::now();
            let catalog = store.snapshot("jf1").unwrap();
            let Some(DetailState::Ready(series)) = store.detail("jf1", "s1") else {
                panic!("missing cached episodes");
            };
            assert_eq!(catalog.libraries[0].items[9999].id, "e10000");
            assert_eq!(series.seasons[0].episodes[999].id, "e1000");
            drop((catalog, series));
            if i >= 10 {
                times.push(start.elapsed().as_secs_f64() * 1000.0);
            }
        }
        times.sort_by(f64::total_cmp);
        eprintln!("Catalog + detail snapshot median {:.6} ms, p95 {:.6} ms", times[24], times[47]);
    }

    #[test]
    fn snapshots_share_storage_and_keep_their_contents_when_the_store_changes() {
        let store = JellyfinStore::new(None, SourcesStore::load(None));
        let item = episode_item("e1", 1);
        store.inner.set_snapshot("jf", Arc::new(JellyfinSnapshot {
            resume: vec![item.clone()],
            libraries: vec![JfLibrary { items: vec![item.clone()], ..Default::default() }],
            ..Default::default()
        }));
        store.inner.state.lock().unwrap().details.insert(detail_key("jf", "s1"),
            DetailState::Ready(Arc::new(JfSeriesDetail {
                series_id: "s1".into(),
                seasons: vec![JfSeason { episodes: vec![item], ..Default::default() }],
            })));
        let snapshot = || store.snapshot("jf").unwrap();
        let episodes = || match store.detail("jf", "s1").unwrap() {
            DetailState::Ready(data) => data,
            _ => panic!("expected cached detail"),
        };
        let old = snapshot();
        let series = episodes();
        assert!(Arc::ptr_eq(&old, &snapshot()));
        assert!(Arc::ptr_eq(&series, &episodes()));
        store.inner.set_image("jf", "e1", "new.png");
        store.mark_played("jf", "e1");
        assert_eq!(old.resume.len(), 1);
        assert!(old.resume[0].image_path.is_none());
        assert!(!series.seasons[0].episodes[0].user_data.played);
        assert!(snapshot().resume.is_empty());
        assert!(snapshot().libraries[0].items[0].user_data.played);
        assert_eq!(episodes().seasons[0].episodes[0].image_path.as_deref(), Some("new.png"));
        assert!(episodes().seasons[0].episodes[0].user_data.played);
        store.forget("jf");
        assert!(store.detail("jf", "s1").is_none());
        assert!(store.snapshot("jf").is_none());
    }

    #[test]
    fn offline_detail_loads_once_and_failures_are_throttled() {
        let dir = std::env::temp_dir().join(format!("era-jf-detail-{}", std::process::id()));
        let store = JellyfinStore::new(Some(dir.clone()), SourcesStore::load(None));
        save_detail(Some(&dir), "jf", &JfSeriesDetail { series_id: "cached".into(), seasons: vec![] });
        store.request_detail("jf", "cached");
        store.request_detail("jf", "missing");
        let start = Instant::now();
        while !matches!(store.detail("jf", "missing"), Some(DetailState::Failed(_))) {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(store.detail("jf", "cached"), Some(DetailState::Ready(_))));
        let version = store.inner.version.load(Ordering::Acquire);
        for _ in 0..100 {
            store.request_detail("jf", "cached");
            store.request_detail("jf", "missing");
        }
        assert_eq!(store.inner.version.load(Ordering::Acquire), version);
        let weak = Arc::downgrade(&store.inner);
        drop(store);
        while weak.upgrade().is_some() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn queue_falls_back_to_the_cached_series_detail() {
        let store = JellyfinStore::new(None, SourcesStore::load(None));
        {
            let mut state = store.inner.state.lock().unwrap();
            state.details.insert(
                detail_key("jf1", "s1"),
                DetailState::Ready(JfSeriesDetail {
                    series_id: "s1".to_string(),
                    seasons: vec![JfSeason {
                        id: "se1".to_string(),
                        name: "Season 1".to_string(),
                        index: 1,
                        episodes: vec![episode_item("e1", 1), episode_item("e2", 2)],
                        ..Default::default()
                    }],
                }.into()),
            );
        }
        // The source does not exist, so the live fetch is skipped and the
        // cached detail answers with the full ordered queue.
        let queue = store.queue_for("jf1", "e2", "S01E02 · Two");
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[0].item_id, "e1");
        assert_eq!(queue[1].item_id, "e2");
        // An episode no cached detail knows falls back to the item itself.
        let queue = store.queue_for("jf1", "m1", "Movie");
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].item_id, "m1");
        assert_eq!(queue[0].title, "Movie");
    }
}
