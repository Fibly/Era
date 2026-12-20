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
    cover: T,
    backdrop: T,
}

fn load_art(path: &Path) -> Option<Artwork<image::RgbaImage>> {
    if !path.is_file() {
        return None;
    }
    let input = ffmpeg_next::format::input(path).ok()?;
    let stream = input.streams().find(|s| {
        s.disposition()
            .contains(ffmpeg_next::format::stream::Disposition::ATTACHED_PIC)
    })?;
    // FFmpeg owns this packet for the lifetime of the open input. Decode
    // before either the stream or input goes out of scope.
    let bytes = unsafe {
        let packet = &(*stream.as_ptr()).attached_pic;
        if packet.data.is_null() || !(1..=16 * 1024 * 1024).contains(&packet.size) {
            return None;
        }
        std::slice::from_raw_parts(packet.data, packet.size as usize)
    };
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let tags = input.metadata();
    let audio = input.streams().best(ffmpeg_next::media::Type::Audio);
    let tag = |key: &str| {
        let clean = |s: &str| {
            let value: String = s
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(256)
                .collect();
            (!value.is_empty()).then_some(value)
        };
        tags.get(key)
            .and_then(clean)
            .or_else(|| audio.as_ref()?.metadata().get(key).and_then(clean))
    };
    let title = tag("title").unwrap_or_else(|| {
        path.file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    });
    let artist = tag("artist")
        .or_else(|| tag("album_artist"))
        .map(|s| format!("by {s}"));
    let cover = decoded.thumbnail(640, 640);
    let backdrop = cover.thumbnail(144, 144).blur(10.0).into_rgba8();
    Some(Artwork {
        title,
        artist,
        cover: cover.into_rgba8(),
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
                ctx.remove_image(old.cover.id);
                ctx.remove_image(old.backdrop.id);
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
                cover: Texture::upload(ctx, a.cover),
                backdrop: Texture::upload(ctx, a.backdrop),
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
            ctx.request_repaint_after(Duration::from_millis(50));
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
        let accent = ctx.theme.accent;
        let solid = ctx.theme.increase_contrast || ctx.theme.reduce_transparency;
        let mut painter = ctx.painter(layer, area);
        if let Some(art) = self
            .art
            .as_ref()
            .filter(|_| self.layout != AudioLayout::Cover)
        {
            let bg = &art.backdrop;
            painter.image(area, 0.0, bg.id, bg.uv(area), Color::WHITE);
            painter.fill(area, 0.0, Color::black(if solid { 0.75 } else { 0.47 }));
        } else {
            let top = Color::hex(0x171923).lerp(accent, 0.11);
            let bottom = Color::hex(0x090a0f).lerp(accent, 0.035);
            painter.gradient(area, 0.0, top, bottom, vec2(0.0, 1.0));
        }

        let center = area.center();
        let bars = if let Some(art) = self
            .art
            .as_ref()
            .filter(|_| self.layout != AudioLayout::Backdrop)
        {
            let side = (area.width() * 0.225).min(area.height() * 0.42).min(310.0);
            let left = center.x - side * 1.56;
            let cover = rect(left, center.y - side * 0.5, side, side);
            let radius = side * 0.145;
            painter.shadow(
                cover.translate(vec2(0.0, side * 0.04)),
                radius,
                side * 0.11,
                Color::black(0.38),
            );
            painter.image(
                cover,
                radius,
                art.cover.id,
                art.cover.uv(cover),
                Color::WHITE,
            );
            painter.stroke(cover, radius, 1.0, Color::white(0.26));

            let x = cover.max.x + side * 0.18;
            let available = (area.max.x - x - 32.0).min(side * 2.18);
            let title = TextStyle::new(side * 0.192).weight(Weight::Bold);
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
            if let Some(artist) = &art.artist {
                let style = TextStyle::new(side * 0.099).weight(Weight::Medium);
                let artist = crate::ui::ellipsize(ctx, artist, &style, available);
                let byline = ctx.text.layout(&artist, &style);
                ctx.painter(layer, area).text(
                    vec2(x, top + label.size.y + side * 0.01),
                    &byline,
                    Color::white(0.84),
                );
            }
            rect(x, cover.min.y + side * 0.54, side * 1.66, side * 0.38)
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
    let mut glass = ctx.theme.clear.scaled(width / 32.0);
    glass.rim = 1.0;
    glass.rim_base = 0.65;
    glass.inner_glow = 0.38;
    glass.blur = 0.5;
    glass.shadow_radius = width * 0.32;
    glass.shadow_y = 1.5;
    glass.tint = Some(Color::white(0.31));
    let mut painter = ctx.painter(layer, area);
    // Keep each signed-distance calculation local to a few adjacent bars.
    const GROUP_SIZE: usize = 5;
    for (group, amplitudes) in levels.chunks(GROUP_SIZE).enumerate() {
        let mut shapes = Vec::with_capacity(if solid { 0 } else { amplitudes.len() });
        for (index, &amplitude) in amplitudes.iter().enumerate() {
            let x = bars.min.x + (group * GROUP_SIZE + index) as f32 * step + step * 0.5;
            let size = vec2(width, width + amplitude * (bars.height() - width));
            let bar = Rect::from_center_size(vec2(x, bars.center().y), size);
            if solid {
                painter.fill(bar, Corner::Capsule, Color::WHITE);
            } else {
                shapes.push(rust_glass::GlassShape::new(bar, Corner::Capsule));
            }
        }
        if !shapes.is_empty() {
            painter.glass(&Glass::group(shapes, glass).fuse(0.0));
        }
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
