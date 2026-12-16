//! The seek preview: a glass bubble above the scrubber showing the frame
//! under the pointer, with its timestamp.

use rust_glass::prelude::*;

const WIDTH: f32 = 200.0;
const LABEL: f32 = 26.0;
const GAP: f32 = 12.0;
const MAX_HEIGHT: f32 = 320.0;

/// Texture state for the previewed frame.
#[derive(Default)]
pub struct PreviewUi {
    image: Option<ImageId>,
    loaded: Option<f64>,
}

impl PreviewUi {
    /// Draws the bubble for `frame` above `slider`, at the pointer. `seconds`
    /// is the bucket the slider is hovering; a frame for another bucket is
    /// ignored until it arrives.
    pub fn draw(&mut self, ctx: &mut Context, slider: Rect, seconds: f64, frame: &crate::state::PreviewFrame) {
        if (frame.seconds - seconds).abs() > 0.01 || frame.width == 0 {
            return;
        }
        // Upload each decoded frame once.
        if self.loaded != Some(frame.seconds) {
            let id = ctx.add_image(frame.width, frame.height, frame.rgba.to_vec());
            if let Some(old) = self.image.take() {
                ctx.remove_image(old);
            }
            self.image = Some(id);
            self.loaded = Some(frame.seconds);
        }
        let Some(image_id) = self.image else {
            return;
        };
        let ratio = frame.height.max(1) as f32 / frame.width.max(1) as f32;
        let width = WIDTH;
        let height = (width * ratio).min(MAX_HEIGHT);
        let x = ctx
            .input
            .pointer
            .map(|p| p.x)
            .unwrap_or(slider.center().x);
        let size = vec2(width, height + LABEL);
        let center = vec2(
            x.clamp(slider.min.x + size.x * 0.5, slider.max.x - size.x * 0.5),
            slider.min.y - GAP - size.y * 0.5,
        );
        let bubble = Rect::from_center_size(center, size).clamp_inside(ctx.screen.shrink(8.0));
        let presence = ctx.animate_bool(Id::new("preview.presence"), true, Tuning::SMOOTH);
        if presence <= 0.01 {
            return;
        }
        let id = Id::new("seek-preview");
        let layer = ctx.layer(id, Order::Tooltip);
        let mut g = Glass::new(bubble, Corner::Radius(10.0), ctx.theme.thick).presence(presence);
        let surface = ctx.prepare_glass(id, &mut g, false);
        let label = crate::ui::format_time(seconds);
        let layout = ctx.text.layout(&label, &TextStyle::new(12.0).weight(Weight::Medium));
        let text_color = surface.surface().text_color();
        let mut painter = ctx.painter(layer, Rect::EVERYTHING);
        painter.glass(&g);
        painter.opacity = presence;
        let image_rect = Rect::from_min_size(
            bubble.min + vec2(6.0, 6.0),
            vec2(bubble.width() - 12.0, bubble.height() - LABEL - 6.0),
        );
        painter.image(image_rect, 8.0, image_id, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
        painter.text_centered(
            Rect::from_min_size(
                vec2(bubble.min.x, bubble.max.y - LABEL),
                vec2(bubble.width(), LABEL - 6.0),
            ),
            &layout,
            text_color,
            1.0,
        );
    }
}
