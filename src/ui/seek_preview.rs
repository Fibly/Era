//! The seek preview: a glass bubble above the scrubber showing the frame
//! under the pointer, with its timestamp.

use crate::state::PreviewFrame;
use rust_glass::prelude::*;
use std::sync::Arc;

const WIDTH: f32 = 200.0;
const LABEL: f32 = 26.0;
const GAP: f32 = 12.0;
const MAX_HEIGHT: f32 = 320.0;

/// Texture state for the previewed frame.
#[derive(Default)]
pub struct PreviewUi {
    image: Option<ImageId>,
    loaded: Option<PreviewFrame>,
    anchor: Option<Vec2>,
}

impl PreviewUi {
    /// Keep the last texture at its last position during the exit animation.
    pub fn draw(&mut self, ctx: &mut Context, slider: Rect, frame: Option<PreviewFrame>) {
        let id = Id::new("seek-preview");
        let visible = frame.is_some();
        let presence = ctx
            .animate_bool(id.with("presence"), visible, Tuning::SNAP)
            .clamp(0.0, 1.0);
        if !visible && presence < 0.01 {
            if let Some(old) = self.image.take() {
                ctx.remove_image(old);
            }
            self.loaded = None;
            self.anchor = None;
            return;
        }

        if let Some(frame) = frame {
            // The same timestamp can point to a different file after a track change.
            if self
                .loaded
                .as_ref()
                .is_none_or(|old| !Arc::ptr_eq(&old.rgba, &frame.rgba))
            {
                let texture = ctx.add_image(frame.width, frame.height, frame.rgba.to_vec());
                if let Some(old) = self.image.replace(texture) {
                    ctx.remove_image(old);
                }
                self.loaded = Some(frame);
            }
            let x = ctx.input.pointer.unwrap_or(slider.center()).x;
            self.anchor = Some(vec2(preview_x(slider, x), slider.min.y - GAP));
        }
        let (Some(frame), Some(image_id), Some(anchor)) = (&self.loaded, self.image, self.anchor)
        else {
            return;
        };
        let ratio = frame.height.max(1) as f32 / frame.width.max(1) as f32;
        let width = WIDTH;
        let height = (width * ratio).min(MAX_HEIGHT);
        let size = vec2(width, height + LABEL);
        let center = anchor - vec2(0.0, size.y * 0.5);
        let bubble = Rect::from_center_size(center, size).clamp_inside(ctx.screen.shrink(8.0));
        let layer = ctx.layer(id, Order::Tooltip);
        let mut g = Glass::new(bubble, Corner::Radius(10.0), ctx.theme.thick).presence(presence);
        let surface = ctx.prepare_glass(id, &mut g, false);
        let label = crate::ui::format_time(frame.seconds);
        let layout = ctx
            .text
            .layout(&label, &TextStyle::new(12.0).weight(Weight::Medium));
        let text_color = surface.surface().text_color();
        let mut painter = ctx.painter(layer, Rect::EVERYTHING);
        painter.glass(&g);
        painter.opacity = presence;
        let image_rect = Rect::from_min_size(
            bubble.min + vec2(6.0, 6.0),
            vec2(bubble.width() - 12.0, bubble.height() - LABEL - 6.0),
        );
        painter.image(
            image_rect,
            8.0,
            image_id,
            rect(0.0, 0.0, 1.0, 1.0),
            Color::WHITE,
        );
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

fn preview_x(slider: Rect, pointer: f32) -> f32 {
    if slider.width() <= WIDTH {
        return slider.center().x;
    }
    pointer.clamp(slider.min.x + WIDTH * 0.5, slider.max.x - WIDTH * 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_timeline_centers_the_bubble() {
        assert_eq!(preview_x(rect(20.0, 0.0, 100.0, 30.0), 45.0), 70.0);
        assert_eq!(preview_x(rect(20.0, 0.0, 500.0, 30.0), 45.0), 120.0);
    }
}
