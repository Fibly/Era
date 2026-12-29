//! Linux associates MIME types, which can cover several extensions.
use std::{
    collections::{BTreeMap, BTreeSet},
    process::Command,
    sync::OnceLock,
};

const DESKTOP: &str = "studio.moonshift.Era.desktop";
const ENTRY: &str = include_str!("../../packaging/arch/studio.moonshift.Era.desktop");

fn types() -> &'static BTreeMap<String, String> {
    static TYPES: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    TYPES.get_or_init(|| {
        let supported: BTreeSet<_> = ENTRY
            .lines()
            .find_map(|s| s.strip_prefix("MimeType="))
            .unwrap()
            .split(';')
            .collect();
        let mut types = BTreeMap::new();
        let globs = std::fs::read_to_string("/usr/share/mime/globs2").unwrap_or_default();
        for line in globs.lines() {
            let mut fields = line.split(':').skip(1);
            if let (Some(mime), Some(pattern)) = (fields.next(), fields.next())
                && supported.contains(mime)
                && let Some(ext) = pattern.strip_prefix("*.")
                && crate::formats::media_extensions().iter().any(|e| e == ext)
            {
                types
                    .entry(ext.to_owned())
                    .or_insert_with(|| mime.to_owned());
            }
        }
        types
    })
}

pub fn extensions() -> impl Iterator<Item = &'static str> {
    types().keys().map(String::as_str)
}

pub fn current_defaults() -> BTreeSet<&'static str> {
    let mut assigned = BTreeSet::new();
    for mime in types().values().collect::<BTreeSet<_>>() {
        if let Ok(result) = Command::new("xdg-mime")
            .args(["query", "default", mime])
            .output()
            && result.status.success()
            && String::from_utf8_lossy(&result.stdout).trim() == DESKTOP
        {
            assigned.insert(mime);
        }
    }
    extensions()
        .filter(|ext| assigned.contains(&types()[*ext]))
        .collect()
}

pub fn open_settings(selected: &BTreeSet<&str>) -> Result<(), &'static str> {
    let mimes = selected
        .iter()
        .filter_map(|ext| types().get(*ext))
        .collect::<BTreeSet<_>>();
    if !mimes.is_empty()
        && Command::new("xdg-mime")
            .args(["default", DESKTOP])
            .args(mimes)
            .status()
            .is_ok_and(|s| s.success())
    {
        Ok(())
    } else {
        Err("Could not set defaults. Check that Era is installed and xdg-utils is available.")
    }
}
