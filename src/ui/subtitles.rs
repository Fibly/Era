//! The subtitle overlay: text cues with the configured style, or bitmap
//! cues positioned inside the video rect.

use crate::settings::SubtitleStyle;
use crate::state::Cue;
use rust_glass::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

/// Bumped by the subtitle pump whenever the cue changes, so bitmap cues are
/// re-uploaded exactly once.
pub static CUE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Texture state for the active bitmap cue.
#[derive(Default)]
pub struct SubtitleUi {
    image: Option<ImageId>,
    seq: u64,
}

impl SubtitleUi {
    /// Draws `cue` over `video_area`. `enabled` mirrors the subtitles
    /// setting; `fit` is the letterboxed video rect.
    pub fn draw(
        &mut self,
        ctx: &mut Context,
        cue: &Option<Cue>,
        style: &SubtitleStyle,
        enabled: bool,
        video_area: Rect,
        fit: Rect,
    ) {
        let Some(cue) = cue else {
            return;
        };
        if !enabled {
            return;
        }
        let layer = ctx.layer(Id::new("subtitles"), Order::Content);
        if let Some(bitmap) = &cue.bitmap {
            let seq = CUE_SEQ.load(Ordering::Acquire);
            if seq != self.seq || self.image.is_none() {
                self.seq = seq;
                if let Some(old) = self.image.take() {
                    ctx.remove_image(old);
                }
                let id = ctx.add_image(bitmap.width, bitmap.height, bitmap.rgba.to_vec());
                self.image = Some(id);
            }
            if cue.video_width > 0 && cue.video_height > 0 && fit.is_positive() {
                let scale_x = fit.width() / cue.video_width as f32;
                let scale_y = fit.height() / cue.video_height as f32;
                let r = Rect::from_min_size(
                    vec2(
                        fit.min.x + bitmap.x as f32 * scale_x,
                        fit.min.y + bitmap.y as f32 * scale_y,
                    ),
                    vec2(bitmap.width as f32 * scale_x, bitmap.height as f32 * scale_y),
                );
                if let Some(image) = self.image {
                    ctx.painter(layer, Rect::EVERYTHING)
                        .image(r, 0.0, image, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
                }
            }
            return;
        }
        if cue.text.trim().is_empty() {
            return;
        }
        let size =
            ((0.026 * video_area.width()).clamp(16.0, 34.0) * style.size_scale as f32).max(10.0);
        let weight = if style.bold { Weight::Bold } else { Weight::Medium };
        let text_style = TextStyle::new(size).weight(weight);
        let layout = ctx.text.layout(&cue.text, &text_style);
        let baseline = video_area.max.y - style.bottom_offset as f32;
        let center_x = video_area.center().x;
        let text_rect = Rect::from_center_size(
            vec2(center_x, baseline - layout.size.y * 0.5),
            layout.size,
        );
        let mut painter = ctx.painter(layer, Rect::EVERYTHING);
        if style.background_opacity > 0.01 {
            let bg = SubtitleStyle::parse_color(&style.background_color)
                .unwrap_or(Color::BLACK)
                .alpha(style.background_opacity as f32);
            painter.fill(text_rect.expand2(vec2(14.0, 7.0)), 6.0, bg);
        }
        let color = SubtitleStyle::parse_color(&style.text_color).unwrap_or(Color::WHITE);
        let at = vec2(center_x - layout.size.x * 0.5, text_rect.min.y);
        if style.outline {
            let dark = Color::BLACK.alpha(0.9);
            for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                painter.text(at + vec2(dx, dy), &layout, dark);
            }
        }
        painter.text(at, &layout, color);
    }
}
