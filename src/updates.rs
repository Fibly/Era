//! Self-updating against the release manifest the deploy workflow publishes
//! (`latest.json` on GitHub releases).
//!
//! Era is a native app now, so the old tauri-plugin-updater flow is
//! reimplemented here on the same manifest, keys and installer: the check
//! reads `latest.json`, the install downloads the signed setup exe, verifies
//! its minisign signature against the embedded public key, and hands control
//! to the deploy installer, which stops Era, swaps the files and relaunches.

use base64::Engine as _;
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

use crate::state::Shared;

const MANIFEST_URL: &str =
    "https://github.com/moonshift-studio/Era/releases/latest/download/latest.json";
const RELEASES_URL: &str = "https://github.com/moonshift-studio/Era/releases/latest";

/// The minisign public key matching the `TAURI_SIGNING_PRIVATE_KEY` the
/// release workflow signs release artifacts with
/// (packaging/keys/Era-update.key.pub, managed by deploy's setup-signing).
const UPDATE_PUBLIC_KEY: &str =
    "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEY4MDY3MEE4RTdFQTRDMjcKUldRblRPcm5xSEFHK1BUQzFHWVRRK2huMTRvc1Nialg4QlV2NDBEYW5QTjVwOFN4QUg2NUxDOG4K";

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct UpdateStatus {
    pub available: bool,
    pub version: Option<String>,
    pub notes: Option<String>,
    /// Where to download the signed installer from, once an update exists.
    pub download: Option<UpdateDownload>,
}

#[derive(Clone)]
pub struct UpdateDownload {
    pub url: String,
    pub signature: String,
}

/// Progress of an in-flight update install, shown in the Updates pane.
#[derive(Clone, Default, PartialEq)]
pub enum InstallState {
    #[default]
    Idle,
    Downloading {
        downloaded: u64,
        total: Option<u64>,
    },
    /// The installer is running; Era exits while it swaps the files.
    Installing,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    platforms: Option<ManifestPlatforms>,
}

#[derive(Deserialize)]
struct ManifestPlatforms {
    #[serde(rename = "windows-x86_64")]
    windows: Option<ManifestPlatform>,
}

#[derive(Deserialize)]
struct ManifestPlatform {
    url: String,
    signature: String,
}

/// One check against the update manifest. Shared by the settings button and
/// the silent startup check.
pub fn check() -> Result<UpdateStatus, String> {
    let response = ureq::get(MANIFEST_URL)
        .timeout(Duration::from_secs(15))
        .call()
        .map_err(|error| format!("update check failed: {error}"))?;
    let manifest: Manifest = response
        .into_json()
        .map_err(|error| format!("could not read the update manifest: {error}"))?;
    let download = manifest
        .platforms
        .and_then(|platforms| platforms.windows)
        .map(|platform| UpdateDownload {
            url: platform.url,
            signature: platform.signature,
        });
    Ok(UpdateStatus {
        available: manifest.version.trim() != CURRENT_VERSION,
        version: Some(manifest.version),
        notes: manifest.notes,
        download,
    })
}

/// Downloads and verifies the update on a background thread, then hands
/// control to the deploy installer. Failures surface as a toast and reset
/// [`InstallState`]; success ends this process (the installer relaunches Era).
pub fn install(shared: Arc<Shared>) {
    let busy = shared
        .update_state
        .lock()
        .map(|state| !matches!(*state, InstallState::Idle))
        .unwrap_or(true);
    if busy {
        return;
    }
    let status = shared.update.lock().ok().and_then(|slot| slot.clone());
    std::thread::spawn(move || {
        let result = match status.filter(|status| status.available && status.download.is_some()) {
            Some(status) => install_download(&shared, status),
            None => Err("no update is available".to_string()),
        };
        if let Err(error) = result {
            set_install_state(&shared, InstallState::Idle);
            shared.toast(crate::state::ToastIcon::Warning, "Update failed", Some(error));
        }
    });
}

fn set_install_state(shared: &Shared, state: InstallState) {
    if let Ok(mut slot) = shared.update_state.lock() {
        *slot = state;
    }
    shared.wake();
}

fn install_download(shared: &Shared, status: UpdateStatus) -> Result<(), String> {
    let download = status.download.expect("install filters for a download");
    let version = status.version.clone().unwrap_or_else(|| "update".to_string());
    set_install_state(
        shared,
        InstallState::Downloading {
            downloaded: 0,
            total: None,
        },
    );

    let temp_dir = std::env::temp_dir().join("Era-update");
    std::fs::create_dir_all(&temp_dir)
        .map_err(|error| format!("could not create the update folder: {error}"))?;
    let installer_path = temp_dir.join(format!("Era_{version}_x64-setup.exe"));

    // Stream the download so the Updates pane can show progress; ureq follows
    // the GitHub release redirect to the asset CDN. Only the connection and
    // individual reads are time-boxed, not the whole transfer.
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .build();
    let response = agent
        .get(&download.url)
        .call()
        .map_err(|error| format!("could not download the update: {error}"))?;
    let total = response
        .header("Content-Length")
        .and_then(|length| length.parse::<u64>().ok());
    write_installer(&installer_path, response.into_reader(), shared, total)
        .map_err(|error| format!("could not download the update: {error}"))?;

    // Only a file signed with the updater key may run.
    let bytes = std::fs::read(&installer_path)
        .map_err(|error| format!("could not read the downloaded update: {error}"))?;
    verify_signature(&bytes, &download.signature)?;

    set_install_state(shared, InstallState::Installing);
    shared.notify(
        format!("Installing Era {version}"),
        Some("Era will restart when the update finishes.".to_string()),
    );

    // The deploy installer takes over from here: /UPDATE swaps the files, /P
    // shows its passive progress pill and /R relaunches Era afterwards.
    std::process::Command::new(&installer_path)
        .args(["/UPDATE", "/P", "/R"])
        .spawn()
        .map_err(|error| format!("could not start the installer: {error}"))?;
    std::thread::sleep(Duration::from_millis(500));
    std::process::exit(0);
}

fn write_installer(
    path: &std::path::Path,
    mut reader: impl Read,
    shared: &Shared,
    total: Option<u64>,
) -> Result<(), String> {
    let file = std::fs::File::create(path)
        .map_err(|error| format!("could not create the update file: {error}"))?;
    let mut writer = std::io::BufWriter::new(file);
    let mut buffer = [0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| format!("download interrupted: {error}"))?;
        if read == 0 {
            break;
        }
        writer
            .write_all(&buffer[..read])
            .map_err(|error| format!("could not write the update file: {error}"))?;
        downloaded += read as u64;
        set_install_state(
            shared,
            InstallState::Downloading { downloaded, total },
        );
    }
    writer
        .flush()
        .map_err(|error| format!("could not write the update file: {error}"))?;
    Ok(())
}

fn verify_signature(bytes: &[u8], signature: &str) -> Result<(), String> {
    verify_with_key(bytes, signature, UPDATE_PUBLIC_KEY)
}

/// Unwraps a base64-encoded minisign blob (the format `tauri signer` writes
/// into the tauri.conf.json pubkey and the update manifest's signature
/// field) into its minisign file text.
fn decode_updater_blob(value: &str) -> Result<String, String> {
    let encoded: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.as_bytes())
        .map_err(|error| format!("bad updater data: {error}"))?;
    String::from_utf8(decoded).map_err(|_| "bad updater data: not valid UTF-8".to_string())
}

fn verify_with_key(bytes: &[u8], signature: &str, public_key: &str) -> Result<(), String> {
    let public_key = PublicKey::decode(&decode_updater_blob(public_key)?)
        .map_err(|error| format!("bad updater public key: {error}"))?;
    let signature = Signature::decode(&decode_updater_blob(signature)?)
        .map_err(|error| format!("bad updater signature: {error}"))?;
    // Legacy (non pre-hashed) Ed25519 is what `tauri signer sign` produces.
    public_key
        .verify(bytes, &signature, true)
        .map_err(|_| "the downloaded update failed signature verification".to_string())
}

/// Opens the releases page in the browser (fallback when an in-place update
/// cannot run, e.g. from a dev build with no installed previous version).
pub fn open_release_page() {
    let _ = std::process::Command::new("explorer").arg(RELEASES_URL).spawn();
}

/// The silent check a while after boot; failures are swallowed.
pub fn spawn_startup_check(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(30));
        if let Ok(status) = check() {
            if status.available {
                let title = format!("Era {} is available", status.version.clone().unwrap_or_default());
                shared.toast(
                    crate::state::ToastIcon::Info,
                    title,
                    Some("Open Settings → Updates to install it.".to_string()),
                );
            }
            if let Ok(mut slot) = shared.update.lock() {
                *slot = Some(status);
            }
            shared.wake();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // A throwaway keypair generated with `tauri signer generate`; the
    // fixture below is what `tauri signer sign` writes into the update
    // manifest's signature field for this payload. If the tauri signer
    // output format or the minisign-verify API ever drifts, this catches it.
    const TEST_PUBLIC_KEY: &str =
        "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDUwRDRBNTRGMTczMjcyQ0IKUldUTGNqSVhUNlhVVUMyVWZ5bDNPUDRERzlQaEZ4a0U2YmdZVk05NzFyT3FYTXFucUhqcDRFMWUK";
    const TEST_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUTGNqSVhUNlhVVU9vVEc0NDBTZ2JDbWxoWEFXSk5MbHgvSC93SmFDQzF4V21icmhObEUrd3ROdTVUSFhJSzl1UkpESW1jM2x5OTB1QzZUOVVHeXg0anRYaXoxRUZaeXdNPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3Mzk3Mjg3CWZpbGU6ZHVtbXkuYmluCmthcTRMQmlLMEhzQm1FK3M3OWJzakFDQlBEaGRQQXkvTjd2NWt4cExMU1g5NUtSaCtIN0xPOVloWWRLYnVuS2s1c1I2S2pjOExKdGthQWtoT1JZK0JRPT0K";
    const TEST_PAYLOAD: &[u8] = b"era update payload fixture";

    #[test]
    fn accepts_a_tauri_signer_signature() {
        verify_with_key(TEST_PAYLOAD, TEST_SIGNATURE, TEST_PUBLIC_KEY).unwrap();
    }

    #[test]
    fn embedded_public_key_parses() {
        let text = decode_updater_blob(UPDATE_PUBLIC_KEY).unwrap();
        PublicKey::decode(&text).unwrap();
    }

    #[test]
    fn rejects_a_tampered_payload() {
        assert!(verify_with_key(b"tampered", TEST_SIGNATURE, TEST_PUBLIC_KEY).is_err());
        assert!(verify_with_key(TEST_PAYLOAD, TEST_SIGNATURE, UPDATE_PUBLIC_KEY).is_err());
    }
}
