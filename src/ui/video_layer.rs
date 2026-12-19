//! The video layer: swaps engine frames into an uploaded texture and draws
//! them letterboxed into the video area, so glass bends the real picture.

use crate::state::{VideoInbox, VideoUpdate};
use rust_glass::paint::Painter;
use rust_glass::prelude::*;

/// Texture state for the newest video frame.
#[derive(Default)]
pub struct VideoLayer {
    image: Option<ImageId>,
    /// Texture size in pixels; decides the letterboxed draw rect.
    size: Vec2,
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

    /// Draws the picture letterboxed into `area` and returns the rectangle
    /// it actually covers (for subtitle alignment).
    pub fn draw(&self, painter: &mut Painter, area: Rect) -> Rect {
        let Some(image) = self.image else {
            return Rect::NOTHING;
        };
        let texture_ratio = self.size.x / self.size.y.max(1.0);
        let area_ratio = area.width() / area.height().max(1.0);
        let fit = if texture_ratio > area_ratio {
            let h = area.width() / texture_ratio;
            Rect::from_center_size(area.center(), vec2(area.width(), h))
        } else {
            let w = area.height() * texture_ratio;
            Rect::from_center_size(area.center(), vec2(w, area.height()))
        };
        painter.image(fit, 0.0, image, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
        fit
    }
}
