//! On-screen skip feedback: plain text and triangles at the left or right
//! edge of the video, fading out after a skip.

use rust_glass::prelude::*;

const EDGE: f32 = 64.0;
const ICON_SIZE: f32 = 22.0;
const GAP: f32 = 10.0;
const FADE_IN: f32 = 0.08;
const HOLD: f32 = 0.55;
const FADE_OUT: f32 = 0.35;

enum SkipKind {
    Seconds,
    Frames,
}

struct Feedback {
    direction: i8,
    text: String,
    born: f64,
    last_skip: f64,
}

#[derive(Default)]
pub struct SkipIndicator {
    feedback: Option<Feedback>,
}

impl SkipIndicator {
    pub fn show_seconds(&mut self, now: f64, delta: i64) {
        self.show(now, delta, SkipKind::Seconds);
    }

    pub fn show_frames(&mut self, now: f64, delta: i64) {
        self.show(now, delta, SkipKind::Frames);
    }

    fn show(&mut self, now: f64, delta: i64, kind: SkipKind) {
        if delta == 0 {
            return;
        }
        let amount = delta.abs();
        let unit = match kind {
            SkipKind::Seconds if amount == 1 => "second",
            SkipKind::Seconds => "seconds",
            SkipKind::Frames if amount == 1 => "frame",
            SkipKind::Frames => "frames",
        };
        // Key repeat should extend a visible indicator, not restart it at zero.
        let direction = delta.signum() as i8;
        let born = self
            .feedback
            .as_ref()
            .filter(|last| last.direction == direction && now - last.last_skip <= f64::from(HOLD))
            .map_or(now, |last| last.born);
        self.feedback = Some(Feedback {
            direction,
            text: format!("{amount} {unit}"),
            born,
            last_skip: now,
        });
    }

    pub fn active(&self, now: f64) -> bool {
        self.feedback
            .as_ref()
            .is_some_and(|feedback| now - feedback.last_skip < f64::from(HOLD + FADE_OUT))
    }

    pub fn draw(&mut self, ctx: &mut Context, area: Rect) {
        let now = ctx.time;
        if self
            .feedback
            .as_ref()
            .is_some_and(|feedback| now - feedback.last_skip >= f64::from(HOLD + FADE_OUT))
        {
            self.feedback = None;
        }
        let Some(feedback) = &self.feedback else {
            return;
        };
        let age = (now - feedback.born) as f32;
        let since_skip = (now - feedback.last_skip) as f32;
        let presence = if age < FADE_IN {
            age / FADE_IN
        } else if since_skip <= HOLD {
            1.0
        } else {
            1.0 - (since_skip - HOLD) / FADE_OUT
        };
        let presence = presence.clamp(0.0, 1.0);
        if presence <= 0.001 {
            return;
        }
        let eased = presence * presence * (3.0 - 2.0 * presence);
        let style = TextStyle::new(17.0).weight(Weight::Semibold);
        let layout = ctx.text.layout(&feedback.text, &style);
        let cy = area.center().y;
        let slide = if ctx.theme.reduce_motion {
            0.0
        } else {
            (1.0 - eased) * 12.0
        };
        let backward = feedback.direction < 0;
        let icon_center_x = if backward {
            area.min.x + EDGE - slide
        } else {
            area.max.x - EDGE + slide
        };
        let icon = if backward {
            Icon::Backward
        } else {
            Icon::Forward
        };
        let text_x = if backward {
            icon_center_x + ICON_SIZE * 0.5 + GAP
        } else {
            icon_center_x - ICON_SIZE * 0.5 - GAP - layout.size.x
        };
        let text_y = cy - layout.size.y * 0.5;
        let layer = ctx.layer(Id::new("skip-indicator"), Order::Content);
        let mut painter = ctx.painter(layer, area);
        painter.opacity = eased;
        let shadow = Color::BLACK.alpha(0.55);
        let color = Color::WHITE;
        painter.icon(vec2(icon_center_x + 1.0, cy + 1.0), ICON_SIZE, icon, shadow);
        painter.icon(vec2(icon_center_x, cy), ICON_SIZE, icon, color);
        painter.text(vec2(text_x + 1.0, text_y + 1.0), &layout, shadow);
        painter.text(vec2(text_x, text_y), &layout, color);
    }
}
