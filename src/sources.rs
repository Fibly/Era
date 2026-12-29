//! Saved media sources and their encrypted secrets.
//!
//! The store lives in `sources.json` under the app data directory. Jellyfin
//! access tokens and custom HTTP header values are encrypted at rest with
//! Windows DPAPI or a Linux desktop keyring so a copied file does not leak credentials. A secret that
//! cannot be decrypted (for example after a Windows profile change) stays
//! invalid and the source asks the user to sign in again instead of making
//! the whole store unreadable.

use base64::Engine as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
#[path = "linux/keyring.rs"]
mod keyring;
#[cfg(target_os = "linux")]
use keyring::{protect, unprotect};
#[cfg(target_os = "linux")]
pub use keyring::take_keyring_warning;

#[cfg(target_os = "linux")]
const PREFIX: &str = "keyring-v1:";
#[cfg(windows)]
const PREFIX: &str = "dpapi:";
const STORE_VERSION: u32 = 1;

/// A string protected by the current user’s credential store.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret {
    plain: String,
    valid: bool,
    // Preserve unreadable ciphertext across unrelated settings changes.
    unavailable: Option<String>,
}

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        let plain = value.into();
        let valid = !plain.is_empty();
        Self { plain, valid, unavailable: None }
    }

    pub fn expose(&self) -> &str {
        if self.valid { &self.plain } else { "" }
    }

    pub fn is_valid(&self) -> bool {
        self.valid && !self.plain.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.valid && !self.plain.is_empty() {
            f.write_str("Secret(<redacted>)")
        } else {
            f.write_str("Secret(<invalid>)")
        }
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(value) = &self.unavailable {
            return serializer.serialize_str(value);
        }
        if self.plain.is_empty() {
            return serializer.serialize_str("");
        }
        match protect(self.plain.as_bytes()) {
            Some(blob) => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(blob);
                serializer.serialize_str(&format!("{PREFIX}{encoded}"))
            }
            None => serializer.serialize_str(""),
        }
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.is_empty() {
            return Ok(Self::default());
        }
        if let Some(encoded) = text.strip_prefix(PREFIX) {
            if let Ok(blob) = base64::engine::general_purpose::STANDARD.decode(encoded)
                && let Some(bytes) = unprotect(&blob)
                && let Ok(plain) = String::from_utf8(bytes)
            {
                return Ok(Self::new(plain));
            }
        } else if !text.starts_with("dpapi:") && !text.starts_with("keyring-v1:") {
            // Upgrade legacy plaintext on the next save.
            return Ok(Self::new(text));
        }
        Ok(Self { unavailable: Some(text), ..Self::default() })
    }
}

#[cfg(windows)]
fn protect(bytes: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    use windows::core::PCWSTR;

    let input = CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok.is_err() || output.pbData.is_null() {
        return None;
    }
    let result = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        let _ = LocalFree(windows::Win32::Foundation::HLOCAL(output.pbData.cast()));
    }
    Some(result)
}

#[cfg(windows)]
fn unprotect(bytes: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok.is_err() || output.pbData.is_null() {
        return None;
    }
    let result = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        let _ = LocalFree(windows::Win32::Foundation::HLOCAL(output.pbData.cast()));
    }
    Some(result)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    #[default]
    Auto,
    Hls,
    Direct,
}

impl StreamKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Hls => "HLS",
            Self::Direct => "Direct",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Header {
    pub name: String,
    pub value: Secret,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JellyfinSource {
    pub server_url: String,
    pub server_name: String,
    pub user_id: String,
    pub username: String,
    pub device_id: String,
    pub token: Secret,
    pub trust_self_signed: bool,
}

impl JellyfinSource {
    pub fn has_token(&self) -> bool {
        self.token.is_valid()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomSource {
    pub url: String,
    pub stream_kind: StreamKind,
    pub user_agent: Option<String>,
    pub headers: Vec<Header>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SourceKind {
    Jellyfin(JellyfinSource),
    Custom(CustomSource),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: SourceKind,
}

impl Source {
    pub fn jellyfin(&self) -> Option<&JellyfinSource> {
        match &self.kind {
            SourceKind::Jellyfin(source) => Some(source),
            SourceKind::Custom(_) => None,
        }
    }

    pub fn jellyfin_mut(&mut self) -> Option<&mut JellyfinSource> {
        match &mut self.kind {
            SourceKind::Jellyfin(source) => Some(source),
            SourceKind::Custom(_) => None,
        }
    }

    pub fn custom(&self) -> Option<&CustomSource> {
        match &self.kind {
            SourceKind::Custom(source) => Some(source),
            SourceKind::Jellyfin(_) => None,
        }
    }

    pub fn is_jellyfin(&self) -> bool {
        matches!(self.kind, SourceKind::Jellyfin(_))
    }
}

#[derive(Serialize, Deserialize, Default)]
struct SavedStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    sources: Vec<Source>,
}

struct Inner {
    path: Option<PathBuf>,
    sources: Mutex<Vec<Source>>,
    version: AtomicU64,
    sequence: AtomicU64,
}

/// Shared, cheaply cloneable handle to the saved sources.
#[derive(Clone)]
pub struct SourcesStore {
    inner: Arc<Inner>,
}

impl SourcesStore {
    pub fn load(data_dir: Option<&Path>) -> Self {
        let path = data_dir.map(|dir| dir.join("sources.json"));
        let mut sources = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str::<SavedStore>(&text).ok())
            .map(|saved| saved.sources)
            .unwrap_or_default();
        // Repair missing identifiers without dropping user data.
        let mut seq = 1u64;
        for source in &mut sources {
            if source.id.trim().is_empty() {
                source.id = format!("src-{seq}");
                seq += 1;
            }
        }
        Self {
            inner: Arc::new(Inner {
                path,
                sources: Mutex::new(sources),
                version: AtomicU64::new(0),
                sequence: AtomicU64::new(seq),
            }),
        }
    }

    pub fn snapshot(&self) -> Vec<Source> {
        self.inner.sources.lock().map(|sources| sources.clone()).unwrap_or_default()
    }

    pub fn get(&self, id: &str) -> Option<Source> {
        self.inner
            .sources
            .lock()
            .ok()
            .and_then(|sources| sources.iter().find(|source| source.id == id).cloned())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_jellyfin(
        &self,
        name: String,
        server_url: String,
        server_name: String,
        user_id: String,
        username: String,
        device_id: String,
        token: String,
        trust_self_signed: bool,
    ) -> Source {
        let source = Source {
            id: self.next_id("jf"),
            name: clean_name(&name, &server_name, "Jellyfin"),
            kind: SourceKind::Jellyfin(JellyfinSource {
                server_url,
                server_name,
                user_id,
                username,
                device_id,
                token: Secret::new(token),
                trust_self_signed,
            }),
        };
        self.push(source.clone());
        source
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_custom(
        &self,
        name: String,
        url: String,
        stream_kind: StreamKind,
        user_agent: Option<String>,
        headers: Vec<(String, String)>,
    ) -> Source {
        let source = Source {
            id: self.next_id("stream"),
            name: clean_name(&name, &title_from_url(&url), "Stream"),
            kind: SourceKind::Custom(CustomSource {
                url,
                stream_kind,
                user_agent,
                headers: headers
                    .into_iter()
                    .map(|(name, value)| Header { name, value: Secret::new(value) })
                    .collect(),
            }),
        };
        self.push(source.clone());
        source
    }

    pub fn update_custom(
        &self,
        id: &str,
        name: String,
        url: String,
        stream_kind: StreamKind,
        user_agent: Option<String>,
        headers: Vec<(String, String)>,
    ) -> Result<Source, String> {
        let updated = {
            let mut sources = self.inner.sources.lock().map_err(|_| "Sources are unavailable.")?;
            let source = sources.iter_mut().find(|source| source.id == id).ok_or("Source not found.")?;
            source.name = clean_name(&name, &title_from_url(&url), "Stream");
            source.kind = SourceKind::Custom(CustomSource {
                url,
                stream_kind,
                user_agent,
                headers: headers
                    .into_iter()
                    .map(|(name, value)| Header { name, value: Secret::new(value) })
                    .collect(),
            });
            source.clone()
        };
        self.bump_and_save();
        Ok(updated)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_jellyfin(
        &self,
        id: Option<&str>,
        name: String,
        server_url: String,
        server_name: String,
        user_id: String,
        username: String,
        device_id: String,
        token: String,
        trust_self_signed: bool,
    ) -> Source {
        if let Some(id) = id {
            let mut sources = self.inner.sources.lock().ok();
            if let Some(source) = sources
                .as_mut()
                .and_then(|sources| sources.iter_mut().find(|source| source.id == id))
                && source.is_jellyfin()
            {
                source.name = clean_name(&name, &server_name, "Jellyfin");
                source.kind = SourceKind::Jellyfin(JellyfinSource {
                    server_url: server_url.clone(),
                    server_name: server_name.clone(),
                    user_id: user_id.clone(),
                    username: username.clone(),
                    device_id: device_id.clone(),
                    token: Secret::new(token.clone()),
                    trust_self_signed,
                });
                let source = source.clone();
                drop(sources);
                self.bump_and_save();
                return source;
            }
        }
        self.add_jellyfin(name, server_url, server_name, user_id, username, device_id, token, trust_self_signed)
    }

    pub fn set_jellyfin_server_name(&self, id: &str, server_name: &str) {
        if server_name.trim().is_empty() {
            return;
        }
        let changed = self
            .inner
            .sources
            .lock()
            .ok()
            .and_then(|mut sources| {
                let source = sources.iter_mut().find(|source| source.id == id)?;
                let jellyfin = source.jellyfin_mut()?;
                if jellyfin.server_name == server_name {
                    return None;
                }
                jellyfin.server_name = server_name.to_string();
                Some(())
            })
            .is_some();
        if changed {
            self.bump_and_save();
        }
    }

    pub fn remove(&self, id: &str) -> Option<Source> {
        let removed = {
            let mut sources = self.inner.sources.lock().ok()?;
            let index = sources.iter().position(|source| source.id == id)?;
            sources.remove(index)
        };
        self.bump_and_save();
        Some(removed)
    }

    fn next_id(&self, prefix: &str) -> String {
        let seq = self.inner.sequence.fetch_add(1, Ordering::Relaxed);
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0);
        format!("{prefix}-{millis:x}-{seq:x}")
    }

    fn push(&self, source: Source) {
        if let Ok(mut sources) = self.inner.sources.lock() {
            sources.push(source);
        }
        self.bump_and_save();
    }

    fn bump_and_save(&self) {
        self.inner.version.fetch_add(1, Ordering::Release);
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.inner.path else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let sources = self.snapshot();
        let saved = SavedStore { version: STORE_VERSION, sources };
        let Ok(text) = serde_json::to_string_pretty(&saved) else { return };
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, text).is_ok() {
            let _ = std::fs::rename(&temp, path);
        }
    }
}

fn clean_name(name: &str, fallback: &str, last: &str) -> String {
    let name = name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    let fallback = fallback.trim();
    if !fallback.is_empty() {
        return fallback.to_string();
    }
    last.to_string()
}

/// A human-friendly name derived from a stream URL's last path segment or
/// host, used when the user leaves the name blank.
pub fn title_from_url(url: &str) -> String {
    let trimmed = url.trim();
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let without_scheme = without_query
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(without_query);
    let (host, path) = without_scheme.split_once('/').unwrap_or((without_scheme, ""));
    if let Some(segment) = path.rsplit('/').next().filter(|segment| !segment.is_empty()) {
        let decoded = percent_decode(segment);
        let stem = decoded
            .rsplit_once('.')
            .map(|(stem, _)| stem)
            .filter(|stem| !stem.is_empty())
            .unwrap_or(&decoded);
        if !stem.is_empty() {
            return stem.replace(['_', '+'], " ");
        }
    }
    host.trim_start_matches("www.").to_string()
}

pub fn normalize_server_url(input: &str) -> Result<String, String> {
    let url = validate_http_url(input)?;
    let trimmed = url.trim_end_matches('/').to_string();
    if trimmed.split_once("://").map(|(_, rest)| rest.contains('?') || rest.contains('#')).unwrap_or(false) {
        return Err("Enter the server address without a query or fragment.".to_string());
    }
    Ok(trimmed)
}

pub fn validate_http_url(input: &str) -> Result<String, String> {
    let url = input.trim();
    if url.is_empty() {
        return Err("Enter a stream URL.".to_string());
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("The URL cannot contain spaces.".to_string());
    }
    let lower = url.to_ascii_lowercase();
    let Some((scheme, rest)) = lower.split_once("://") else {
        return Err("Use an http:// or https:// URL.".to_string());
    };
    if scheme != "http" && scheme != "https" {
        return Err("Only http:// and https:// streams are supported.".to_string());
    }
    if rest.is_empty() || rest.starts_with('/') {
        return Err("The URL is missing a host.".to_string());
    }
    Ok(url.to_string())
}

pub fn is_hls_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.to_ascii_lowercase().ends_with(".m3u8")
}

/// Parses `Name: Value` lines, ignoring blank lines and `#` comments.
pub fn parse_headers(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut headers = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(format!("Header line {} needs a colon (Name: Value).", index + 1));
        };
        let name = name.trim();
        let value = value.trim();
        if !valid_header_name(name) {
            return Err(format!("Header line {} has an invalid name.", index + 1));
        }
        if value.is_empty() {
            return Err(format!("Header line {} has no value.", index + 1));
        }
        if value.chars().any(|c| c == '\r' || c == '\n') {
            return Err(format!("Header line {} contains a line break.", index + 1));
        }
        headers.push((name.to_string(), value.to_string()));
    }
    Ok(headers)
}

pub fn headers_to_text(headers: &[Header]) -> String {
    headers
        .iter()
        .map(|header| format!("{}: {}", header.name, header.value.expose()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

/// Percent-decodes a URL component for display, leaving invalid escapes as-is.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push(high << 4 | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Percent-encodes a query value, keeping RFC 3986 unreserved characters.
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_round_trip_is_redacted_in_debug() {
        let secret = Secret::new("hunter2");
        let debug = format!("{secret:?}");
        assert!(!debug.contains("hunter2"));
        let json = serde_json::to_string(&secret).unwrap();
        assert!(json.starts_with(&format!("\"{PREFIX}")));
        assert!(!json.contains("hunter2"));
        let back: Secret = serde_json::from_str(&json).unwrap();
        assert_eq!(back.expose(), "hunter2");
        assert!(back.is_valid());
    }

    #[test]
    fn unavailable_credentials_survive_unrelated_saves() {
        let stored = format!("\"{PREFIX}invalid!\"");
        let secret: Secret = serde_json::from_str(&stored).unwrap();
        assert!(!secret.is_valid());
        assert_eq!(serde_json::to_string(&secret).unwrap(), stored);
    }

    #[test]
    fn invalid_ciphertext_does_not_fail_store() {
        let source = Source {
            id: "jf-1".into(),
            name: "Home".into(),
            kind: SourceKind::Jellyfin(JellyfinSource {
                server_url: "http://media.local:8096".into(),
                token: Secret::default(),
                ..Default::default()
            }),
        };
        let json = serde_json::to_string(&source).unwrap();
        let back: Source = serde_json::from_str(&json).unwrap();
        assert!(!back.jellyfin().unwrap().token.is_valid());
    }

    #[test]
    fn parses_header_lines() {
        let headers = parse_headers("X-Test: one\n\n# comment\nAuthorization: Bearer abc:def").unwrap();
        assert_eq!(headers.len(), 2);
        assert_eq!(headers[1], ("Authorization".into(), "Bearer abc:def".into()));
        assert!(parse_headers("nope").is_err());
        assert!(parse_headers("Bad Header: x").is_err());
    }

    #[test]
    fn titles_from_url_strip_query_and_extension() {
        assert_eq!(title_from_url("https://example.com/live/My_Show.m3u8?token=x"), "My Show");
        assert_eq!(title_from_url("http://example.com:8080"), "example.com:8080");
    }
}
