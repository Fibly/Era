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
    let cover = decoded.thumbnail(640, 640);
    let backdrop = cover.thumbnail(96, 96).blur(9.0).into_rgba8();
    Some(Artwork {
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

/// Map a bar back into the same center crop used for the backdrop.
/// Gather a slightly wider vertical slice to refract nearby colors.
fn reflection_uv(crop: Rect, area: Rect, bar: Rect) -> Rect {
    let dx = crop.width() / area.width().max(1.0);
    let dy = crop.height() / area.height().max(1.0);
    let center = vec2(
        crop.min.x + (bar.center().x - area.min.x) * dx,
        crop.min.y + (bar.center().y - area.min.y) * dy,
    );
    Rect::from_center_size(center, vec2(bar.width() * dx, bar.height() * dy * 1.5))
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
        if !active || monitor.sample_rate() == 0 {
            return;
        }
        if self.spectrum.is_none() {
            monitor.enable(true);
            self.spectrum = Some(Box::default());
            self.next_tick = ctx.time;
        }
        if ctx.time >= self.next_tick {
            self.spectrum
                .as_mut()
                .unwrap()
                .update(&mut monitor, ctx.theme.reduce_motion);
            self.next_tick = ctx.time
                + if ctx.theme.reduce_motion {
                    0.1
                } else {
                    1.0 / 40.0
                };
        }
        ctx.request_repaint_after(Duration::from_secs_f64(self.next_tick - ctx.time));
    }

    pub fn draw(&self, ctx: &mut Context, area: Rect) {
        let layer = ctx.layer(Id::new("visualizer"), Order::Content);
        let accent = ctx.theme.accent;
        let solid = ctx.theme.increase_contrast || ctx.theme.reduce_transparency;
        let mut painter = ctx.painter(layer, area);
        let center = area.center();
        let span = (area.width() * 0.68).min(660.0);
        let mut baseline = center.y;
        let mut amplitude = (area.height() * 0.31).min(196.0);
        let top = Color::hex(0x151820).lerp(accent, 0.09);
        let bottom = Color::hex(0x07080c).lerp(accent, 0.04);
        painter.gradient(area, 0.0, top, bottom, vec2(0.0, 1.0));
        let mut backdrop = None;
        if let Some(art) = &self.art {
            if self.layout != AudioLayout::Cover {
                let bg = &art.backdrop;
                backdrop = Some((bg.id, bg.uv(area)));
                painter.image(area, 0.0, bg.id, bg.uv(area), Color::WHITE);
                painter.fill(area, 0.0, Color::black(if solid { 0.75 } else { 0.52 }));
            }
            if self.layout != AudioLayout::Backdrop {
                let side = (area.height() * 0.40).min(320.0).min(area.width() * 0.52);
                let bounds =
                    Rect::from_center_size(center - vec2(0.0, side * 0.34), vec2(side, side));
                let radius = side * 0.075;
                painter.shadow(
                    bounds.translate(vec2(0.0, 9.0)),
                    radius,
                    26.0,
                    Color::black(0.4),
                );
                painter.image(
                    bounds,
                    radius,
                    art.cover.id,
                    art.cover.uv(bounds),
                    Color::WHITE,
                );
                painter.stroke(bounds, radius, 1.0, Color::white(0.23));
                amplitude = side * 0.50;
                baseline = bounds.max.y + side * 0.37;
            }
        }
        let levels = self.spectrum.as_ref().map(|s| s.levels).unwrap_or_default();
        let step = span / levels.len() as f32;
        let width = step * 0.61;
        let position = (baseline - area.min.y) / area.height().max(1.0);
        let background = top.lerp(bottom, position);
        let tint = if backdrop.is_some() {
            Color::WHITE
        } else {
            background.lerp(Color::WHITE, 0.74)
        };
        for (i, level) in levels.iter().enumerate() {
            let x = center.x - span * 0.5 + (i as f32 + 0.5) * step;
            let height = width + level * amplitude;
            let bar = Rect::from_center_size(vec2(x, baseline), vec2(width, height));
            if solid {
                painter.fill(bar, Corner::Capsule, tint);
                continue;
            }
            if let Some((image, crop)) = backdrop {
                // Reuse the undimmed, already blurred texture. No GPU
                // readback, per-bar blur or per-frame artwork decoding.
                painter.image(
                    bar,
                    Corner::Capsule,
                    image,
                    reflection_uv(crop, area, bar),
                    Color::white(0.82),
                );
            } else {
                painter.fill(bar, Corner::Capsule, background.lerp(Color::WHITE, 0.14));
            }
            painter.gradient(
                bar,
                Corner::Capsule,
                Color::white(0.78),
                Color::white(0.01),
                vec2(0.18, 1.0),
            );
            // A short reflection at the foot leaves the center translucent.
            let mut foot = bar;
            foot.min.y = bar.max.y - (height * 0.28).max(width).min(height);
            painter.gradient(
                foot,
                Corner::Capsule,
                tint.alpha(0.0),
                tint.alpha(0.75),
                vec2(0.0, 1.0),
            );
            painter.stroke(bar, Corner::Capsule, 1.0, Color::white(0.65));
            let glint = rect(bar.min.x + width * 0.24, bar.min.y + 1.6, width * 0.52, 1.5);
            painter.fill(glint, Corner::Capsule, Color::white(0.88));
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
    fn reflections_follow_the_background_crop() {
        let area = rect(20.0, 40.0, 800.0, 400.0);
        let crop = super::super::artwork::cover_uv(400, 400, area);
        let bar = Rect::from_center_size(vec2(220.0, 240.0), vec2(12.0, 40.0));
        let uv = reflection_uv(crop, area, bar);
        assert!((uv.center().x - 0.25).abs() < 0.001);
        assert!((uv.center().y - 0.5).abs() < 0.001);
        assert!((uv.height() - 0.075).abs() < 0.001);
    }

    #[test]
    #[ignore = "Requires ERA_TEST_ART, an audio device and graphics adapter"]
    fn embedded_art_and_live_spectrum() {
        let path = std::env::var("ERA_TEST_ART").unwrap();
        assert!(load_art(Path::new(&path)).is_some());
        let shared = Arc::new(Shared::new(None));
        shared.settings.update(|s| s.volume = 0.06);
        crate::player::spawn_media_event_pump(shared.clone());
        crate::player::open_source(&shared, &path).unwrap();
        let mut app = crate::app::EraApp::new(shared.clone());
        for (width, height) in [(760, 520), (1280, 800)] {
            let mut head = Headless::new(width, height, 1.0).unwrap();
            for layout in AudioLayout::ALL {
                shared.settings.update(|s| s.audio_layout = layout);
                shared.bump_settings();
                let start = Instant::now();
                loop {
                    head.step(&mut app, 0.033, &[]);
                    let visualizer = &app.visualizer;
                    if visualizer.art.is_some() == (layout != AudioLayout::Bars)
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
                head.settle(&mut app, 0.3);
                if let Ok(dir) = std::env::var("ERA_TEST_CAPTURE") {
                    let path =
                        Path::new(&dir).join(format!("audio-{width}-{}.rgba", layout as usize));
                    std::fs::write(path, head.pixels()).unwrap();
                }
            }
        }
        crate::player::toggle_playback(&shared).unwrap();
        let start = Instant::now();
        while shared.playing.load(Ordering::Acquire) {
            assert!(start.elapsed() < Duration::from_secs(2));
            std::thread::yield_now();
        }
        let mut head = Headless::new(760, 520, 1.0).unwrap();
        head.step(&mut app, 0.1, &[]);
        assert!(!shared.playing.load(Ordering::Acquire));
        assert!(app.visualizer.spectrum.is_none());
        crate::player::shutdown(&shared);
    }
}
