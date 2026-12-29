//! Audio artwork is decoded once per track. Only bar heights change per tick.
use crate::{audio_meter::Spectrum, settings::AudioLayout, state::Shared};
use rust_glass::prelude::*;
use std::{
    io::Cursor,
    path::Path,
    sync::{Arc, mpsc},
    time::Duration,
};

struct Artwork<T> {
    title: String,
    artist: Option<String>,
    cover: Option<T>,
    backdrop: Option<T>,
}

fn decode_cover<R: std::io::BufRead + std::io::Seek>(
    reader: image::ImageReader<R>,
) -> Option<image::RgbaImage> {
    let mut reader = reader.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    Some(decoded.thumbnail(640, 640).into_rgba8())
}

fn make_backdrop(cover: &image::RgbaImage) -> image::RgbaImage {
    image::DynamicImage::ImageRgba8(cover.clone())
        .thumbnail(144, 144)
        .blur(10.0)
        .into_rgba8()
}

fn load_sidecar_cover(path: &Path) -> Option<image::RgbaImage> {
    let folder = path.parent()?;
    let stem = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let file = entry.path();
        if !file.is_file() {
            continue;
        }
        let extension = file
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase);
        if !matches!(extension.as_deref(), Some("jpg" | "jpeg" | "png" | "webp" | "bmp")) {
            continue;
        }
        let name = file
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let priority = if name == stem {
            0
        } else {
            match name.as_str() {
                "cover" | "folder" | "front" => 1,
                "album" | "albumart" | "artwork" => 2,
                _ => continue,
            }
        };
        candidates.push((priority, file));
    }
    candidates.sort_by_key(|(priority, _)| *priority);
    candidates
        .into_iter()
        .find_map(|(_, file)| decode_cover(image::ImageReader::open(file).ok()?))
}

fn clean_tag(value: &str) -> Option<String> {
    let value: String = value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect();
    (!value.is_empty()).then_some(value)
}

fn path_title(path: &Path) -> String {
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim()
        .to_owned();
    if stem.is_empty() {
        "Unknown track".to_owned()
    } else {
        stem
    }
}

fn load_art(path: &Path) -> Option<Artwork<image::RgbaImage>> {
    if !path.is_file() {
        return None;
    }
    let Ok(input) = ffmpeg_next::format::input(path) else {
        let cover = load_sidecar_cover(path);
        let backdrop = cover.as_ref().map(make_backdrop);
        return Some(Artwork {
            title: path_title(path),
            artist: Some("by Unknown artist".to_owned()),
            cover,
            backdrop,
        });
    };
    let embedded = input
        .streams()
        .find(|s| {
            s.disposition()
                .contains(ffmpeg_next::format::stream::Disposition::ATTACHED_PIC)
        })
        .and_then(|stream| {
            // FFmpeg owns this packet for the lifetime of the open input. Decode
            // before either the stream or input goes out of scope.
            let bytes = unsafe {
                let packet = &(*stream.as_ptr()).attached_pic;
                if packet.data.is_null() || !(1..=16 * 1024 * 1024).contains(&packet.size) {
                    return None;
                }
                std::slice::from_raw_parts(packet.data, packet.size as usize)
            };
            decode_cover(image::ImageReader::new(Cursor::new(bytes)))
        });
    let tags = input.metadata();
    let audio = input.streams().best(ffmpeg_next::media::Type::Audio);
    let tag = |key: &str| {
        tags.get(key)
            .and_then(clean_tag)
            .or_else(|| audio.as_ref()?.metadata().get(key).and_then(clean_tag))
    };
    let title = tag("title").unwrap_or_else(|| path_title(path));
    let artist = tag("artist")
        .or_else(|| tag("album_artist"))
        .unwrap_or_else(|| "Unknown artist".to_owned());
    let cover = embedded.or_else(|| load_sidecar_cover(path));
    let backdrop = cover.as_ref().map(make_backdrop);
    Some(Artwork {
        title,
        artist: Some(format!("by {artist}")),
        cover,
        backdrop,
    })
}

struct Texture {
    id: ImageId,
    width: u32,
    height: u32,
}

impl Texture {
    fn upload(ctx: &mut Context, image: image::RgbaImage) -> Self {
        let (width, height) = image.dimensions();
        Self {
            id: ctx.add_image(width, height, image.into_raw()),
            width,
            height,
        }
    }

    fn uv(&self, bounds: Rect) -> Rect {
        super::artwork::cover_uv(self.width, self.height, bounds)
    }
}

#[derive(Default)]
pub struct Visualizer {
    source: String,
    layout: AudioLayout,
    pending: Option<mpsc::Receiver<Option<Artwork<image::RgbaImage>>>>,
    art: Option<Artwork<Texture>>,
    spectrum: Option<Box<Spectrum>>,
    next_tick: f64,
}

impl Visualizer {
    pub fn sync(
        &mut self,
        ctx: &mut Context,
        shared: &Arc<Shared>,
        audio: Option<&str>,
        layout: AudioLayout,
        playing: bool,
    ) {
        let source = audio.unwrap_or_default();
        let changed = source != self.source;
        let bars = layout == AudioLayout::Bars;
        if changed || bars != (self.layout == AudioLayout::Bars) {
            self.source = source.to_owned();
            // Dropping the receiver prevents late art replacing a newer track.
            self.pending = None;
            if let Some(old) = self.art.take() {
                if let Some(cover) = old.cover {
                    ctx.remove_image(cover.id);
                }
                if let Some(backdrop) = old.backdrop {
                    ctx.remove_image(backdrop.id);
                }
            }
            if !source.is_empty() && !bars {
                let path = self.source.clone();
                let (tx, rx) = mpsc::channel();
                self.pending = Some(rx);
                let shared = Arc::downgrade(shared);
                std::thread::spawn(move || {
                    if tx.send(load_art(Path::new(&path))).is_ok()
                        && let Some(shared) = shared.upgrade()
                    {
                        shared.wake();
                    }
                });
            }
        }
        self.layout = layout;
        if let Some(rx) = &self.pending
            && let Ok(art) = rx.try_recv()
        {
            self.pending = None;
            self.art = art.map(|a| Artwork {
                title: a.title,
                artist: a.artist,
                cover: a.cover.map(|cover| Texture::upload(ctx, cover)),
                backdrop: a.backdrop.map(|backdrop| Texture::upload(ctx, backdrop)),
            });
        }
        let active = audio.is_some() && playing;
        if !active && self.spectrum.is_none() {
            return;
        }
        let Ok(mut monitor) = shared.monitor.lock() else {
            return;
        };
        if changed || !active {
            monitor.enable(false);
            self.spectrum = None;
        }
        if !active {
            return;
        }
        if monitor.sample_rate() == 0 {
            // The device is unavailable for this engine. No samples can
            // arrive, so stop scheduling the spectrum animation.
            monitor.enable(false);
            self.spectrum = None;
            return;
        }
        let spectrum = self.spectrum.get_or_insert_with(|| {
            monitor.enable(true);
            self.next_tick = ctx.time;
            Box::default()
        });
        if ctx.time >= self.next_tick {
            spectrum.update(&mut monitor, ctx.theme.reduce_motion, ctx.time);
            self.next_tick = ctx.time
                + if ctx.theme.reduce_motion {
                    0.1
                } else {
                    1.0 / 60.0
                };
        }
        ctx.request_repaint_after(Duration::from_secs_f64(self.next_tick - ctx.time));
    }

    pub fn draw(&self, ctx: &mut Context, area: Rect) {
        if !area.is_positive() {
            return;
        }
        let layer = ctx.layer(Id::new("visualizer"), Order::Content);
        let solid = ctx.theme.increase_contrast || ctx.theme.reduce_transparency;
        let mut painter = ctx.painter(layer, area);
        if let Some(backdrop) = self
            .art
            .as_ref()
            .filter(|_| self.layout != AudioLayout::Cover)
            .and_then(|art| art.backdrop.as_ref())
        {
            painter.image(area, 0.0, backdrop.id, backdrop.uv(area), Color::WHITE);
            painter.fill(area, 0.0, Color::black(if solid { 0.75 } else { 0.47 }));
        } else {
            painter.fill(area, 0.0, Color::BLACK);
        }

        let center = area.center();
        let bars = if let Some(art) = self
            .art
            .as_ref()
            .filter(|_| self.layout != AudioLayout::Backdrop)
        {
            let side = (area.width() * 0.225).min(area.height() * 0.42).min(310.0);
            let gap = side * 0.3;
            let wave_width = side * 1.66;
            let left = center.x - (side + gap + wave_width) * 0.5;
            let cover = rect(left, center.y - side * 0.5, side, side);
            let radius = side * 0.145;
            painter.shadow(
                cover.translate(vec2(0.0, side * 0.04)),
                radius,
                side * 0.11,
                Color::black(0.38),
            );
            if let Some(cover_texture) = &art.cover {
                painter.image(
                    cover,
                    radius,
                    cover_texture.id,
                    cover_texture.uv(cover),
                    Color::WHITE,
                );
            } else {
                painter.fill(cover, radius, Color::hex(0x24262d));
                painter.icon(cover.center(), side * 0.3, Icon::Music, Color::white(0.55));
            }
            painter.stroke(cover, radius, 1.0, Color::white(0.26));

            let x = cover.max.x + gap;
            let available = (area.max.x - x - 32.0).min(side * 2.18).max(0.0);
            let title = TextStyle::new(side * 0.21).weight(Weight::Bold);
            let title_text = crate::ui::ellipsize(ctx, &art.title, &title, available);
            let label = ctx.text.layout(&title_text, &title);
            let top = cover.min.y
                + if art.artist.is_some() {
                    side * 0.045
                } else {
                    side * 0.13
                };
            ctx.painter(layer, area)
                .text(vec2(x, top), &label, Color::WHITE);
            let mut stack_bottom = top + label.size.y;
            if let Some(artist) = &art.artist {
                let style = TextStyle::new(side * 0.105).weight(Weight::Medium);
                let artist = crate::ui::ellipsize(ctx, artist, &style, available);
                let byline = ctx.text.layout(&artist, &style);
                let artist_top = stack_bottom + side * 0.015;
                ctx.painter(layer, area).text(
                    vec2(x, artist_top),
                    &byline,
                    Color::white(0.84),
                );
                stack_bottom = artist_top + byline.size.y;
            }
            let wave_top = stack_bottom + side * 0.12;
            rect(x, wave_top, wave_width.min(available), side * 0.3)
        } else {
            let width = (area.width() * 0.66).min(660.0);
            Rect::from_center_size(center, vec2(width, (area.height() * 0.32).min(185.0)))
        };
        let levels = self.spectrum.as_ref().map(|s| s.levels).unwrap_or_default();
        draw_spectrum(ctx, layer, area, bars, levels, solid);
    }
}

fn draw_spectrum(
    ctx: &mut Context,
    layer: usize,
    area: Rect,
    bars: Rect,
    levels: [f32; crate::audio_meter::BANDS],
    solid: bool,
) {
    let step = bars.width() / levels.len() as f32;
    let width = step * 0.61;
    let gray = Color::gray(if solid { 0.92 } else { 0.8 });
    let mut painter = ctx.painter(layer, area);
    for (index, &amplitude) in levels.iter().enumerate() {
        let x = bars.min.x + index as f32 * step + step * 0.5;
        let size = vec2(width, width + amplitude * (bars.height() - width));
        let bar = Rect::from_center_size(vec2(x, bars.center().y), size);
        painter.fill(bar, Corner::Capsule, gray);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::headless::Headless;
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    #[test]
    #[ignore = "Requires ERA_TEST_ART, an audio device and graphics adapter"]
    fn embedded_art_and_live_spectrum() {
        let path = std::env::var("ERA_TEST_ART").unwrap();
        assert!(load_art(Path::new(&path)).is_some());
        for (width, height) in [(760, 520), (1280, 800)] {
            let shared = Arc::new(Shared::new(None));
            shared.settings.update(|s| s.volume = 0.06);
            crate::player::spawn_media_event_pump(shared.clone());
            crate::player::open_source(&shared, &path).unwrap();
            let mut app = crate::app::EraApp::new(shared.clone());
            let mut head = Headless::new(width, height, 1.0).unwrap();
            for layout in AudioLayout::ALL {
                shared.settings.update(|s| s.audio_layout = layout);
                shared.bump_settings();
                let start = Instant::now();
                loop {
                    head.step(&mut app, 1.0 / 60.0, &[]);
                    let visualizer = &app.visualizer;
                    if start.elapsed() >= Duration::from_millis(300)
                        && visualizer.art.is_some() == (layout != AudioLayout::Bars)
                        && visualizer
                            .spectrum
                            .as_ref()
                            .is_some_and(|s| s.levels.iter().any(|v| *v > 0.15))
                    {
                        break;
                    }
                    assert!(start.elapsed() < Duration::from_secs(5), "No art or output");
                    std::thread::sleep(Duration::from_millis(16));
                }
                assert!(
                    shared
                        .runtime
                        .lock()
                        .unwrap()
                        .media_info()
                        .unwrap()
                        .video
                        .is_none()
                );
                if let Ok(dir) = std::env::var("ERA_TEST_CAPTURE") {
                    let path =
                        Path::new(&dir).join(format!("audio-{width}-{}.rgba", layout as usize));
                    std::fs::write(path, head.pixels()).unwrap();
                }
            }
            crate::player::toggle_playback(&shared).unwrap();
            let start = Instant::now();
            while shared.playing.load(Ordering::Acquire) {
                assert!(start.elapsed() < Duration::from_secs(2));
                std::thread::yield_now();
            }
            head.step(&mut app, 0.1, &[]);
            assert!(!shared.playing.load(Ordering::Acquire));
            assert!(app.visualizer.spectrum.is_none());
            crate::player::shutdown(&shared);
        }
    }
}
