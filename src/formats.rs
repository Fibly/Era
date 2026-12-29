//! The media extensions the linked FFmpeg build can demux, and what kind of
//! media a source is.
//!
//! The playback engine keeps no format allowlist of its own — it delegates
//! container support entirely to FFmpeg (see the engine's `docs/formats.md`).
//! The honest answer to "what can this player open" is therefore whatever the
//! compiled-in demuxers advertise. This module reads that list straight from
//! FFmpeg at runtime, so the file picker and folder playlist track the engine
//! instead of a hand-maintained set that silently hides playable formats.
//!
//! A few demuxers (still images, WAV/AIFF/CAF/DSF audio) probe their formats
//! without advertising extensions, so their extensions are added explicitly.

use media_playback_engine::events::MediaInfo;
use std::{
    collections::BTreeSet,
    ffi::{c_void, CStr},
    path::Path,
    sync::OnceLock,
};

/// Demuxer-declared extensions that are not standalone playable media:
/// subtitle sidecars, metadata, and stream playlists. FFmpeg can demux these,
/// but a folder's `.srt` files should never join the episode playlist.
const SIDECAR_EXTENSIONS: &[&str] = &[
    "srt", "ass", "ssa", "vtt", "webvtt", "sub", "ttml", "smi", "sami", "scc", "lrc", "mpl2",
    "pjs", "stl", "jss", "txt", "js", "xml", "m3u8", "mpd", "mcc", "idx", "sup",
];

/// Still-image extensions. The `image2` demuxer probes these formats instead of
/// advertising them in its `AVInputFormat::extensions` field, so they have to
/// be added explicitly or the runtime walk would miss PNG/JPEG/etc.
///
/// HEIC/HEIF are deliberately absent: this build's FFmpeg opens the container
/// through the mov demuxer, but a tiled HEIC image only exposes its grid tiles
/// as separate streams, so the engine would render a single 512x512 tile
/// instead of the photo. `open_source` rejects them with an honest error.
const IMAGE_EXTENSIONS: &[&str] = &[
    "apng", "avif", "bmp", "cri", "cur", "dds", "dib", "dpx", "exr", "fits", "gem", "gif", "hdr",
    "ico", "im1", "im8", "im24", "j2c", "j2k", "jfif", "jls", "jp2", "jpe", "jpeg", "jpg", "jxl",
    "jxs", "ktx", "ljpg", "mng", "mpo", "pam", "pbm", "pcx", "pfm", "pgm", "pgmyuv", "pgx", "phm",
    "photocd", "pictor", "pix", "png", "pnm", "ppm", "psd", "qdraw", "qoi", "ras", "rs", "rw2",
    "sgi", "sun", "sunras", "svg", "tga", "tif", "tiff", "vbn", "wbmp", "webp", "xbm", "xface",
    "xpm", "xwd",
];

/// Audio-only extensions. Several audio demuxers (WAV, AIFF, CAF, DSF) probe
/// rather than advertise extensions, so they are listed here too.
const AUDIO_EXTENSIONS: &[&str] = &[
    "aa", "aa3", "aac", "aax", "ac3", "ac4", "aea", "afc", "aif", "aifc", "aiff", "alac", "amr",
    "ape", "apl", "apac", "aptx", "aptxhd", "ast", "au", "awb", "bcstm", "bfstm", "binka", "bonk",
    "brstm", "c2", "caf", "daud", "dff", "dfpwm", "dsf", "dss", "dts", "dtshd", "dtsma", "eac3",
    "ec3", "f4a", "flac", "fsb", "g722", "g723_1", "g726", "g728", "g729", "genh", "gsm", "hca",
    "ircam", "lc3", "m2a", "m4a", "m4b", "m4p", "mac", "mca", "mka", "mlp", "mp2", "mp3", "mpa",
    "mpc", "msbc", "oga", "oma", "omg", "opus", "qoa", "ra", "rco", "sbc", "sf", "shn",
    "sln", "snd", "spx", "tak", "tco", "thd", "truehd", "tta", "vag", "vqf", "vql", "vqe", "w64",
    "wa", "wav", "wave", "way", "weba", "wma", "wv", "xvag",
];

/// Video/container extensions whose demuxers probe their format without
/// advertising extensions (MPEG-TS, ASF/WMV, RealMedia, MPEG-PS, MXF, …).
/// Without these the runtime walk alone would hide some of the engine's most
/// common video formats.
const PROBE_ONLY_VIDEO_EXTENSIONS: &[&str] = &[
    "asf", "avs", "dnxhd", "drc", "evo", "gxf", "h263", "ivf", "lxf", "m1v", "m2p", "m2t", "m2ts",
    "m2v", "mpe", "mpeg", "mpg", "mts", "mxf", "nsv", "ogm", "ogv", "pva", "rm", "rmvb", "roq",
    "swf", "thp", "ts", "vc1", "vob", "wmv", "wtv",
];

/// The broad category of a loaded source, used to pick the controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Audio,
    Image,
}

/// Every extension the linked FFmpeg can demux, plus the probe-only image,
/// audio, and video formats above, lowercased, de-duplicated, sorted, and
/// filtered down to standalone playable media. Cached: the demuxer registry
/// never changes at runtime.
pub fn media_extensions() -> &'static [String] {
    static EXTENSIONS: OnceLock<Vec<String>> = OnceLock::new();
    EXTENSIONS.get_or_init(|| {
        let mut extensions = BTreeSet::new();
        for extension in IMAGE_EXTENSIONS
            .iter()
            .chain(AUDIO_EXTENSIONS.iter())
            .chain(PROBE_ONLY_VIDEO_EXTENSIONS.iter())
        {
            extensions.insert((*extension).to_string());
        }
        // Formats are auto-registered in modern FFmpeg, but init is cheap and
        // idempotent, so ask for it before walking the registry.
        let _ = media_playback_engine::init_ffmpeg();
        unsafe {
            let mut iterator: *mut c_void = std::ptr::null_mut();
            loop {
                let format = ffmpeg_next::ffi::av_demuxer_iterate(&mut iterator);
                if format.is_null() {
                    break;
                }
                let list = (*format).extensions;
                if list.is_null() {
                    continue;
                }
                if let Ok(text) = CStr::from_ptr(list).to_str() {
                    for extension in text.split(',') {
                        let extension = extension.trim().to_ascii_lowercase();
                        if extension.is_empty() || SIDECAR_EXTENSIONS.contains(&extension.as_str())
                        {
                            continue;
                        }
                        extensions.insert(extension);
                    }
                }
            }
        }
        extensions.into_iter().collect()
    })
}

/// The everyday formats that lead each picker filter, so the dialog shows
/// mp4/jpg/mp3 before the long tail. Entries that the linked build does not
/// support are simply skipped when the filter lists are built.
pub const COMMON_VIDEO_EXTENSIONS: &[&str] =
    &["mp4", "mkv", "mov", "avi", "webm", "wmv", "flv", "m4v", "mpg", "ts", "3gp"];
pub const COMMON_AUDIO_EXTENSIONS: &[&str] =
    &["mp3", "m4a", "wav", "flac", "aac", "opus", "wma", "aiff", "mka", "oga"];
pub const COMMON_IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "tiff", "svg", "ico", "avif", "psd",
];

/// True when `extension` belongs to the still-image category. Only the
/// probe-only list decides statically; registry formats stay uncategorized so
/// ambiguous containers keep their runtime classification.
pub fn is_image_extension(extension: &str) -> bool {
    IMAGE_EXTENSIONS.contains(&extension)
}

/// True when `extension` belongs to the audio-only category.
pub fn is_audio_extension(extension: &str) -> bool {
    AUDIO_EXTENSIONS.contains(&extension)
}

/// The lowercased extension of `source`, when it has one. Remote URLs are
/// parsed from their path only, so query strings and fragments never hide or
/// fake an extension.
pub fn extension(source: &str) -> Option<String> {
    let lower = source.to_ascii_lowercase();
    let path = if lower.starts_with("http://") || lower.starts_with("https://") {
        source.split(['?', '#']).next().unwrap_or(source)
    } else {
        source
    };
    Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
}

/// True when `path`'s extension is one the engine can play (a supported media
/// container, not a subtitle/metadata sidecar). Used for folder playlists.
pub fn is_media_file(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    let extension = extension.to_ascii_lowercase();
    media_extensions()
        .binary_search_by(|candidate| candidate.as_str().cmp(extension.as_str()))
        .is_ok()
}

/// Classifies a loaded source as a video, an audio track, or a still image.
///
/// Image and audio extensions decide outright (a JPEG or MP3 may still expose
/// a video stream internally — cover art or a single decoded frame). Sources
/// with no video stream but an audio stream are otherwise audio, so audio-only
/// `.ogg`/`.webm`/`.mkv`/`.mp4` containers classify correctly.
pub fn classify(source: &str, info: Option<&MediaInfo>) -> MediaKind {
    if let Some(extension) = extension(source) {
        if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
            return MediaKind::Image;
        }
        if AUDIO_EXTENSIONS.contains(&extension.as_str()) {
            return MediaKind::Audio;
        }
    }
    match info {
        Some(info) if info.video.is_none() && info.audio.is_some() => MediaKind::Audio,
        _ => MediaKind::Video,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_playback_engine::{
        core::StreamKind,
        events::{AudioStreamInfo, MediaInfo, StreamInfo, VideoStreamInfo},
    };

    fn info(video: bool, audio: bool) -> MediaInfo {
        let mut streams = Vec::new();
        if video {
            streams.push(StreamInfo {
                stream_index: 0,
                kind: StreamKind::Video,
                codec: None,
                language: None,
                title: None,
            });
        }
        if audio {
            streams.push(StreamInfo {
                stream_index: 1,
                kind: StreamKind::Audio,
                codec: None,
                language: None,
                title: None,
            });
        }
        MediaInfo {
            source_uri: "memory://sample".to_string(),
            duration_micros: None,
            start_time_micros: None,
            video_start_micros: None,
            video: video.then(|| VideoStreamInfo {
                stream_index: 0,
                codec: None,
                width: 16,
                height: 16,
                frame_rate: None,
            }),
            audio: audio.then(|| AudioStreamInfo {
                stream_index: 1,
                codec: None,
                sample_rate: 48_000,
                channels: 2,
            }),
            streams,
            variants: Vec::new(),
            active_variant: None,
        }
    }

    #[test]
    fn extensions_decide_images_and_audio_without_a_probe() {
        // The engine's load is asynchronous: `open_source` classifies before
        // the fresh probe lands, so the extension lists alone must resolve
        // the everyday kinds — a stale probe of the previous file must never
        // reach this call.
        assert_eq!(classify(r"C:\Photos\a.webp", None), MediaKind::Image);
        assert_eq!(classify(r"C:\Music\b.mp3", None), MediaKind::Audio);
        assert_eq!(classify(r"C:\Videos\c.mp4", None), MediaKind::Video);
    }

    #[test]
    fn fresh_probe_refines_container_kinds() {
        // Audio-only containers without an audio extension classify by their
        // streams once the demuxer's probe arrives.
        assert_eq!(
            classify(r"C:\Music\d.ogg", Some(&info(false, true))),
            MediaKind::Audio
        );
        assert_eq!(
            classify(r"C:\Videos\e.mkv", Some(&info(true, true))),
            MediaKind::Video
        );
        assert_eq!(classify(r"C:\Videos\f.avi", None), MediaKind::Video);
    }

    #[test]
    fn heic_is_not_offered_as_a_supported_image() {
        // The linked FFmpeg demuxes HEIF containers but cannot assemble a
        // tiled image, so HEIC must stay out of the picker and playlists.
        assert!(!is_image_extension("heic"));
        assert!(!is_image_extension("heif"));
        assert!(is_image_extension("webp"));
        assert!(is_image_extension("avif"));
    }

    #[test]
    fn only_simple_probed_videos_can_skip_the_initial_seek() {
        use crate::player::starts_at_zero;
        let path = "memory://sample";
        let mut media = info(true, true);
        assert!(starts_at_zero(&media, path));
        assert!(!starts_at_zero(&media, "memory://previous"));
        assert!(!starts_at_zero(&info(false, true), path));
        media.start_time_micros = Some(100);
        assert!(!starts_at_zero(&media, path));
        media.start_time_micros = None;
        media.video_start_micros = Some(500);
        assert!(!starts_at_zero(&media, path));
        media.video_start_micros = None;
        media.streams.push(media.streams[1].clone());
        assert!(!starts_at_zero(&media, path));
        media.streams[2].kind = StreamKind::Subtitle;
        assert!(!starts_at_zero(&media, path));
    }
}
