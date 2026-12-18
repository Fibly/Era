//! Rate precedence is scoped to this sequence. Never replace the saved
//! preference with metadata from a file or from a different shot.
use std::io::Read;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Rate {
    pub fps: f64,
    pub origin: String,
}

fn valid(fps: f64) -> Option<f64> {
    (1.0..=240.0).contains(&fps).then_some(fps)
}

fn parse_rate(value: &str) -> Option<f64> {
    let s = value.trim().trim_end_matches("fps").trim();
    if let Some((a, b)) = s.split_once('/') {
        valid(a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?)
    } else {
        valid(s.parse().ok()?)
    }
}

fn is_rate(key: &str) -> bool {
    matches!(
        key.trim()
            .to_ascii_lowercase()
            .replace([' ', '-', '_'], "")
            .as_str(),
        "fps" | "framerate" | "framespersecond"
    )
}

fn json_rate(data: &serde_json::Value) -> Option<f64> {
    let object = data.as_object()?;
    for (key, value) in object {
        if is_rate(key) {
            let rate = value
                .as_f64()
                .and_then(valid)
                .or_else(|| value.as_str().and_then(parse_rate));
            if rate.is_some() {
                return rate;
            }
        }
    }
    ["sequence", "render", "video", "metadata"]
        .iter()
        .find_map(|key| json_rate(object.get(*key)?))
}

fn sidecar(path: &Path) -> Option<f64> {
    // Read only known filenames in the actual frame directory. Bound the
    // read so an unrelated large info file cannot hold up opening a shot.
    let mut text = String::new();
    let file = std::fs::File::open(path).ok()?;
    if file.take(65_537).read_to_string(&mut text).ok()? > 65_536 {
        return None;
    }
    let text = text.trim_start_matches('\u{feff}');
    if path.extension()?.eq_ignore_ascii_case("json") {
        return json_rate(&serde_json::from_str(text).ok()?);
    }
    text.lines().find_map(|line| {
        let (name, value) = line.split_once([':', '='])?;
        if is_rate(name) {
            parse_rate(value)
        } else {
            None
        }
    })
}

fn exr_rate(path: &Path) -> Option<f64> {
    if !path.extension()?.eq_ignore_ascii_case("exr") {
        return None;
    }
    let meta = exr::meta::MetaData::read_from_file(path, false).ok()?;
    meta.headers.iter().find_map(|h| {
        let (n, d) = h.own_attributes.frames_per_second?;
        valid(f64::from(n) / f64::from(d))
    })
}

pub fn detect(path: &Path) -> Option<Rate> {
    let dir = path.parent()?;
    if let Some((prefix, _, suffix)) = super::pattern(path) {
        let name = format!("{prefix}{suffix}");
        let stem = name.trim_matches(['.', '_', '-', ' ']);
        if !stem.is_empty() {
            for ending in ["info.json", "json", "info.txt", "txt"] {
                let origin = format!("{stem}.{ending}");
                if let Some(fps) = sidecar(&dir.join(&origin)) {
                    return Some(Rate { fps, origin });
                }
            }
        }
    }
    if let Some(fps) = exr_rate(path) {
        return Some(Rate {
            fps,
            origin: "EXR header".into(),
        });
    }
    for name in ["sequence.json", "info.json", "sequence.txt", "info.txt"] {
        if let Some(fps) = sidecar(&dir.join(name)) {
            return Some(Rate {
                fps,
                origin: name.into(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overrides_are_scoped_and_invalid_rates_are_ignored() {
        let folder = std::env::temp_dir().join(format!("era-fps-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let frame = folder.join("shot.0100.png");
        let info = folder.join("info.txt");
        let specific = folder.join("shot.json");
        std::fs::write(&info, "Frame Rate: 25 fps").unwrap();
        std::fs::write(&specific, r#"{"render":{"frame_rate":"24000/1001"}}"#).unwrap();
        assert_eq!(detect(&frame).unwrap().fps, 24000.0 / 1001.0);
        assert_eq!(detect(&folder.join("other.0001.png")).unwrap().fps, 25.0);
        std::fs::write(&specific, "{bad json").unwrap();
        assert_eq!(detect(&frame).unwrap().fps, 25.0);
        std::fs::write(&info, "fps: 1/0\nFPS: 0\nfps: NaN\nfps: 9999").unwrap();
        assert!(detect(&frame).is_none());
        std::fs::remove_file(info).unwrap();
        std::fs::remove_file(specific).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }

    #[test]
    fn exr_rational_beats_folder_setting() {
        use exr::prelude::*;
        let dir = std::env::temp_dir().join(format!("era-exr-fps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.0001.exr");
        let mut layer = Layer::new(
            (2, 2),
            LayerAttributes::default(),
            Encoding::FAST_LOSSLESS,
            SpecificChannels::rgb(|_: Vec2<usize>| (0.0f32, 0.5f32, 1.0f32)),
        );
        layer.attributes.frames_per_second = Some((30000, 1001));
        Image::from_layer(layer).write().to_file(&path).unwrap();
        let info = dir.join("info.json");
        std::fs::write(&info, r#"{"fps":25}"#).unwrap();
        let rate = detect(&path).unwrap();
        assert_eq!(rate.fps, 30000.0 / 1001.0);
        assert_eq!(rate.origin, "EXR header");
        std::fs::remove_file(info).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
