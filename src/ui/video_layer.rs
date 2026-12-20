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
                #[cfg(era_stream_uploads)]
                let id = ctx.add_stream_image(
                    frame.width, frame.height, frame.rgba, inbox.recycled.clone(),
                );
                #[cfg(not(era_stream_uploads))]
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

#[cfg(all(test, era_stream_uploads))]
mod tests {
    use super::*;
    use crate::state::VideoFrame;
    use rust_glass::app::{App, FrameInfo};
    use rust_glass::headless::Headless;

    #[derive(Default)]
    struct Stream {
        inbox: VideoInbox,
        layer: VideoLayer,
    }

    impl App for Stream {
        fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
            self.layer.sync(ctx, &self.inbox);
        }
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
