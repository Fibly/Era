//! Secret Service stores one random key. Only authenticated ciphertext goes
//! into Era's settings. Never send key material through command arguments.
#[cfg(not(test))]
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};

static WARNING: AtomicBool = AtomicBool::new(false);
static KEY: OnceLock<Option<aead::LessSafeKey>> = OnceLock::new();

pub fn take_keyring_warning() -> bool {
    WARNING.swap(false, Ordering::Relaxed)
}

#[cfg(not(test))]
fn load_key(create: bool) -> Option<[u8; 32]> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let attributes = [
        "application",
        "studio.moonshift.Era",
        "purpose",
        "credentials-v1",
    ];
    let tool = || {
        let mut cmd = Command::new("timeout");
        cmd.args(["10s", "secret-tool"]);
        cmd
    };
    let output = tool()
        .arg("lookup")
        .args(attributes)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if output.status.success() {
        let value = std::str::from_utf8(&output.stdout).ok()?.trim();
        return STANDARD.decode(value).ok()?.try_into().ok();
    }
    // Only create on first save when no entry exists. An inaccessible
    // keyring must never cause an existing key to be replaced.
    if !create || output.status.code() != Some(1) || !output.stderr.is_empty() {
        return None;
    }
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    let mut child = tool()
        .args(["store", "--label=Era media credentials"])
        .args(attributes)
        .stdin(Stdio::piped())
        .spawn()
        .ok()?;
    let written = child
        .stdin
        .take()?
        .write_all(STANDARD.encode(bytes).as_bytes());
    let status = child.wait().ok()?;
    (written.is_ok() && status.success()).then_some(bytes)
}

// Unit tests must never touch the user's desktop keyring.
#[cfg(test)]
fn load_key(_: bool) -> Option<[u8; 32]> {
    Some([7; 32])
}

fn key(create: bool) -> Option<&'static aead::LessSafeKey> {
    let key = KEY.get_or_init(|| {
        let bytes = load_key(create)?;
        Some(aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, &bytes).ok()?,
        ))
    });
    if key.is_none() {
        WARNING.store(true, Ordering::Relaxed);
    }
    key.as_ref()
}

pub(super) fn protect(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut nonce = [0; aead::NONCE_LEN];
    SystemRandom::new().fill(&mut nonce).ok()?;
    let mut encrypted = bytes.to_vec();
    key(true)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut encrypted,
        )
        .ok()?;
    let mut blob = nonce.to_vec();
    blob.extend(encrypted);
    Some(blob)
}

pub(super) fn unprotect(blob: &[u8]) -> Option<Vec<u8>> {
    let (nonce, ciphertext) = blob.split_at_checked(aead::NONCE_LEN)?;
    let mut data = ciphertext.to_vec();
    let plain = key(false)?
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(nonce).ok()?,
            aead::Aad::empty(),
            &mut data,
        )
        .ok()?;
    Some(plain.to_vec())
}

#[test]
fn stored_secrets_use_fresh_nonces_and_detect_corruption() {
    let mut blob = protect(b"test").unwrap();
    assert_ne!(blob, protect(b"test").unwrap());
    assert_eq!(unprotect(&blob).unwrap(), b"test");
    blob[0] ^= 1;
    assert!(unprotect(&blob).is_none());
    assert!(unprotect(&[]).is_none());
}
