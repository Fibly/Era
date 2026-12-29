//! The video layer: swaps engine frames into an uploaded texture and draws
//! them letterboxed into the video area, so glass bends the real picture.

use crate::state::{VideoInbox, VideoUpdate};
use rust_glass::paint::Painter;
use rust_glass::prelude::*;

mod zoom;
use zoom::Zoom;

/// Texture state for the newest video frame.
#[derive(Default)]
pub struct VideoLayer {
    image: Option<ImageId>,
    /// Texture size in pixels; decides the letterboxed draw rect.
    size: Vec2,
    pub zoom: Zoom,
}

impl VideoLayer {
    /// Uploads the newest frame from `inbox`, replacing the old texture.
    /// Returns `true` when a new texture arrived.
    pub fn sync(&mut self, ctx: &mut Context, inbox: &VideoInbox) -> bool {
        match inbox.take() {
            None => false,
            Some(VideoUpdate::Show(frame)) => {
                #[cfg(any(target_os = "linux", era_stream_uploads))]
                let id = ctx.add_stream_image(
                    frame.width, frame.height, frame.rgba, inbox.recycled.clone(),
                );
                #[cfg(not(any(target_os = "linux", era_stream_uploads)))]
                let id = ctx.add_image(frame.width, frame.height, frame.rgba);
                if let Some(old) = self.image.take() {
                    ctx.remove_image(old);
                }
                self.image = Some(id);
                self.size = vec2(frame.width.max(1) as f32, frame.height.max(1) as f32);
                true
            }
            Some(VideoUpdate::Clear) => {
                // Frames are dropped while audio plays; clear the picture.
                if let Some(old) = self.image.take() {
                    ctx.remove_image(old);
                }
                true
            }
        }
    }

    /// Drops the uploaded picture without waiting for a new frame.
    pub fn clear(&mut self, ctx: &mut Context) {
        if let Some(old) = self.image.take() {
            ctx.remove_image(old);
        }
    }

    pub fn has_picture(&self) -> bool {
        self.image.is_some()
    }

    /// The fitted frame also anchors subtitles while the picture is cropped.
    pub fn fit(&self, area: Rect) -> Rect {
        if self.image.is_none() {
            return Rect::NOTHING;
        }
        let texture_ratio = self.size.x / self.size.y.max(1.0);
        let area_ratio = area.width() / area.height().max(1.0);
        if texture_ratio > area_ratio {
            let h = area.width() / texture_ratio;
            Rect::from_center_size(area.center(), vec2(area.width(), h))
        } else {
            let w = area.height() * texture_ratio;
            Rect::from_center_size(area.center(), vec2(w, area.height()))
        }
    }

    pub fn draw(&mut self, painter: &mut Painter, area: Rect, fit: Rect) {
        if let Some(image) = self.image && fit.is_positive() {
            let (destination, uv) = self.zoom.crop(fit, area);
            painter.image(destination, 0.0, image, uv, Color::WHITE);
        }
    }
}

#[cfg(all(test, any(target_os = "linux", era_stream_uploads)))]
mod tests {
    use super::*;
    use crate::state::VideoFrame;
    use rust_glass::app::{App, FrameInfo};
    use rust_glass::headless::Headless;

    #[derive(Default)]
    struct Stream {
        inbox: VideoInbox,
        layer: VideoLayer,
        draw: bool,
    }

    impl App for Stream {
        fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
            self.layer.sync(ctx, &self.inbox);
            if self.draw {
                let area = ctx.screen;
                let fit = self.layer.fit(area);
                let mut painter = ctx.background();
                painter.fill(area.expand(64.0), 0.0, Color::BLACK);
                self.layer.draw(&mut painter, area, fit);
            }
        }
    }

    /// Include queue completion to measure the full cost of a frame upload.
    /// Report timings separately from correctness to avoid machine-specific limits.
    #[test]
    #[ignore = "Run optimized on a Vulkan adapter"]
    fn measure_1080p_uploads() {
        let mut head = Headless::new(128, 128, 1.0).unwrap();
        let mut stream = Stream::default();
        let mut samples = Vec::new();
        let mut reused = 0;
        for i in 0..110 {
            let start = std::time::Instant::now();
            let mut rgba = if let Some(pixels) = stream.inbox.take_pixels() {
                reused += 1;
                pixels
            } else {
                vec![0; 1920 * 1080 * 4]
            };
            rgba.fill(i);
            stream.inbox.push(VideoFrame { width: 1920, height: 1080, rgba }, &|| {});
            head.step(&mut stream, 1.0 / 60.0, &[]);
            if i >= 10 {
                samples.push(start.elapsed());
            }
        }
        samples.sort_unstable();
        eprintln!("{}: 1080p upload median {:?}, p95 {:?}, {reused}/109 buffers reused",
            head.describe(), samples[49], samples[94]);
        assert_eq!(reused, 109);
    }

    #[test]
    #[ignore = "Requires a graphics adapter"]
    fn replaces_resizes_and_clears_the_rendered_picture() {
        let mut head = Headless::new(128, 128, 1.0).unwrap();
        let mut stream = Stream { draw: true, ..Default::default() };
        // Cross the GPU mip threshold in both directions and reuse a texture.
        for (width, height, color) in [
            (64, 64, [255, 0, 0, 255]),
            (512, 256, [0, 255, 0, 255]),
            (512, 256, [0, 0, 255, 255]),
            (65, 33, [255, 255, 255, 255]),
        ] {
            let rgba = color.repeat((width * height) as usize);
            stream.inbox.push(VideoFrame { width, height, rgba }, &|| {});
            head.step(&mut stream, 1.0 / 60.0, &[]);
            let center = (64 * 128 + 64) * 4;
            assert_eq!(&head.pixels()[center..center + 4], &color);
        }
        stream.inbox.clear(&|| {});
        head.step(&mut stream, 1.0 / 60.0, &[]);
        let pixels = head.pixels();
        assert!(pixels.chunks_exact(4).all(|p| p == [0, 0, 0, 255]));
    }

    #[test]
    #[ignore = "Requires a graphics adapter"]
    fn returns_only_completed_or_superseded_pixels() {
        let mut head = Headless::new(128, 128, 1.0).unwrap();
        let mut stream = Stream::default();
        let frame = |rgba| VideoFrame { width: 512, height: 256, rgba };
        let mut pixels = vec![0; 512 * 256 * 4];
        let original = pixels.as_ptr();
        for value in [17, 79] {
            pixels.fill(value);
            stream.inbox.push(frame(pixels), &|| {});
            assert!(stream.inbox.take_pixels().is_none());
            head.step(&mut stream, 1.0 / 24.0, &[]);
            pixels = stream.inbox.take_pixels().unwrap();
            assert_eq!(pixels.as_ptr(), original);
            assert!(pixels.iter().all(|&p| p == value));
        }
        stream.inbox.push(frame(pixels), &|| {});
        stream.inbox.push(frame(vec![1; 512 * 256 * 4]), &|| {});
        let superseded = stream.inbox.take_pixels().unwrap();
        assert_eq!(superseded.as_ptr(), original);
        assert!(stream.inbox.take_pixels().is_none());
    }
}
