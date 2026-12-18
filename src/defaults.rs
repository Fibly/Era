//! Per-user Windows file associations. Register Era as an available handler.
//! Only the Windows Default apps UI can confirm the user's choices.

use crate::formats;
use std::collections::BTreeSet;
use windows::{
    Win32::{
        System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW},
        UI::{
            Shell::{
                ASSOCF_NONE, ASSOCSTR_PROGID, AssocQueryStringW, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
                SHChangeNotify, ShellExecuteW,
            },
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{HSTRING, PCWSTR, PWSTR, w},
};

const PROG_ID: &str = "Moonshift.Era.Media";
const CAPABILITIES: &str = r"Software\Moonshift\Era\Capabilities";

pub fn extensions() -> impl Iterator<Item = &'static str> {
    formats::media_extensions()
        .iter()
        .map(String::as_str)
        .filter(|ext| {
            !matches!(*ext, "heic" | "heif")
                && !ext.is_empty()
                && ext.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

pub fn current_defaults() -> BTreeSet<&'static str> {
    extensions()
        .filter(|ext| {
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let result = unsafe {
                AssocQueryStringW(
                    ASSOCF_NONE,
                    ASSOCSTR_PROGID,
                    &HSTRING::from(format!(".{ext}")),
                    PCWSTR::null(),
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                )
            };
            if result != windows::core::HRESULT(0) || len == 0 {
                return false;
            }
            let id = String::from_utf16_lossy(&buf[..len as usize - 1]);
            id.eq_ignore_ascii_case(PROG_ID) || id.eq_ignore_ascii_case(r"Applications\era.exe")
        })
        .collect()
}

fn registration(exe: &str, selected: &BTreeSet<&str>) -> Vec<(String, String, String)> {
    let class = format!(r"Software\Classes\{PROG_ID}");
    let icon = format!(r#""{exe}",0"#);
    let mut entries = vec![
        (class.clone(), "".into(), "Era media file".into()),
        (format!(r"{class}\DefaultIcon"), "".into(), icon.clone()),
        (
            format!(r"{class}\shell\open\command"),
            "".into(),
            format!(r#""{exe}" "%1""#),
        ),
        (
            format!(r"{class}\Application"),
            "ApplicationName".into(),
            "Era".into(),
        ),
        (CAPABILITIES.into(), "ApplicationName".into(), "Era".into()),
        (
            CAPABILITIES.into(),
            "ApplicationDescription".into(),
            "Play video, audio and images in Era".into(),
        ),
        (CAPABILITIES.into(), "ApplicationIcon".into(), icon),
    ];
    // Only advertise requested formats. Never replace an extension's default
    // value or unregister formats the user selected on a previous visit.
    for ext in extensions().filter(|ext| selected.contains(ext)) {
        entries.push((
            format!(r"{CAPABILITIES}\FileAssociations"),
            format!(".{ext}"),
            PROG_ID.into(),
        ));
        entries.push((
            format!(r"Software\Classes\.{ext}\OpenWithProgids"),
            PROG_ID.into(),
            String::new(),
        ));
    }
    entries.push((
        r"Software\RegisteredApplications".into(),
        "Era".into(),
        CAPABILITIES.into(),
    ));
    entries
}

pub fn open_settings(selected: &BTreeSet<&str>) -> Result<(), &'static str> {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .ok_or("Couldn’t locate Era. Reopen the app and try again.")?;
    for (key, name, value) in registration(&exe, selected) {
        let value = HSTRING::from(value);
        // The UTF-16 string, including its terminator, lives through the call.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                &HSTRING::from(name),
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                ((value.len() + 1) * 2) as u32,
            )
            .ok()
            .map_err(|_| "Windows couldn’t register Era. Check permissions and retry.")?;
        }
    }
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        for uri in [
            w!("ms-settings:defaultapps?registeredAppUser=Era"),
            w!("ms-settings:defaultapps"),
        ] {
            let result = ShellExecuteW(None, w!("open"), uri, None, None, SW_SHOWNORMAL);
            if result.0 as isize > 32 {
                return Ok(());
            }
        }
    }
    Err("Open Windows Settings → Apps → Default apps and find Era.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advertises_only_requested_media_without_setting_defaults() {
        let entries = registration(
            r"C:\My Apps\Era\era.exe",
            &BTreeSet::from(["mp4", "mp3", "png", "heic", "srt", r"bad\key"]),
        );
        let files: BTreeSet<_> = entries
            .iter()
            .filter(|(k, _, _)| k.ends_with(r"\FileAssociations"))
            .map(|(_, name, _)| name.as_str())
            .collect();
        assert_eq!(files, BTreeSet::from([".mp3", ".mp4", ".png"]));
        assert!(
            entries
                .iter()
                .any(|(_, _, v)| v == r#""C:\My Apps\Era\era.exe" "%1""#)
        );
        for (key, name, _) in entries {
            assert!(!key.contains("UserChoice"));
            if key.starts_with(r"Software\Classes\.") {
                assert!(key.ends_with(r"\OpenWithProgids"));
                assert_eq!(name, PROG_ID);
            }
        }
    }
}
