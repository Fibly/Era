//! Zoom only changes the texture coordinates. Decoding and uploads stay unchanged.
use rust_glass::input::Key;
use rust_glass::prelude::*;

// rust-glass converts a wheel line into 56 logical points. Preserve fractional
// lines from touchpads, with four lines per doubling.
const POINTS_PER_LINE: f32 = 56.0;

#[derive(Default)]
pub struct Zoom {
    generation: u64,
    steps: f32,
    // Translation as a fraction of the viewport, so resizing keeps the same focus.
    offset: Vec2,
    drag_from: Option<Vec2>,
    feedback: Option<(f64, String)>,
}

impl Zoom {
    pub fn reset_on_open(&mut self, generation: u64) {
        if generation != self.generation {
            *self = Self {
                generation,
                ..Self::default()
            };
        }
    }

    pub fn scale(&self) -> f32 {
        (self.steps / 4.0).exp2()
    }

    pub fn cancel_pan(&mut self) {
        self.drag_from = None;
    }

    #[cfg(test)]
    pub fn offset(&self) -> Vec2 {
        self.offset
    }

    fn pan(&mut self, ctx: &mut Context, area: Rect, fit: Rect, controls: Rect) {
        let input = &ctx.input;
        if self.steps <= 0.0 || !input.focused {
            self.cancel_pan();
            return;
        }
        // A cropped axis fills the viewport. A smaller axis stays centered.
        let picture = Rect::from_center_size(area.center(), fit.size() * self.scale());
        let draggable = |p| area.contains(p) && picture.contains(p) && !controls.contains(p);
        if input.pressed {
            self.drag_from = draggable(input.press_origin).then_some(input.press_origin);
        }
        // Use the actual press point so a move batched with the press doesn't
        // jump the picture. Apply the final movement even on a release frame.
        if let (Some(last), Some(pointer)) = (self.drag_from, input.pointer) {
            let delta = pointer - last;
            self.offset += vec2(delta.x / area.width(), delta.y / area.height());
            self.drag_from = Some(pointer);
        }
        if !input.down || input.pointer.is_none() {
            self.cancel_pan();
        }
        if self.drag_from.is_some() || (!input.down && input.pointer.is_some_and(draggable)) {
            ctx.cursor = rust_glass::context::Cursor::Grab;
        }
    }

    pub fn update(&mut self, ctx: &mut Context, area: Rect, fit: Rect, controls: Rect) {
        if !area.is_positive() {
            return;
        }
        self.pan(ctx, area, fit, controls);
        let input = &mut ctx.input;
        // Windows can deliver a wheel event before the first cursor move.
        let pointer = input.pointer.unwrap_or_else(|| area.center());
        let reset = input.take_key(Key::Char('0'));
        let plus = input.take_key(Key::Char('+')) || input.take_key(Key::Char('='));
        let minus = input.take_key(Key::Char('-'));
        let (steps, anchor) = if reset {
            (0.0, area.center())
        } else if plus || minus {
            (self.steps + if plus { 1.0 } else { -1.0 }, area.center())
        } else if input.scroll.y != 0.0
            // A native control can consume mouse-up. Only a real picture
            // drag owns the wheel here. The player guards its sliders.
            && self.drag_from.is_none()
            && area.contains(pointer)
            && !controls.contains(pointer)
        {
            let lines = std::mem::take(&mut input.scroll.y) / POINTS_PER_LINE;
            (self.steps + lines, pointer)
        } else {
            return;
        };
        self.cancel_pan();
        self.set_steps(steps, anchor, area);
        let text = if self.steps == 0.0 {
            "Fit".to_owned()
        } else {
            format!("{:.0}%", self.scale() * 100.0)
        };
        self.feedback = Some((ctx.time, text));
    }

    fn set_steps(&mut self, steps: f32, anchor: Vec2, area: Rect) {
        let old = self.scale();
        self.steps = steps.clamp(-8.0, 12.0);
        let relative = anchor - area.center();
        let focus = vec2(relative.x / area.width(), relative.y / area.height());
        self.offset = if self.steps <= 0.0 {
            Vec2::ZERO
        } else {
            focus + (self.offset - focus) * (self.scale() / old)
        };
    }

    pub(super) fn crop(&mut self, fit: Rect, area: Rect) -> (Rect, Rect) {
        if self.steps == 0.0 {
            return (fit, rect(0.0, 0.0, 1.0, 1.0));
        }
        let size = fit.size() * self.scale();
        // Never pan a picture past an edge or shift an axis that still fits.
        let shift = |offset: f32, picture: f32, viewport: f32| {
            let limit = ((picture - viewport) * 0.5).max(0.0);
            (offset * viewport).clamp(-limit, limit)
        };
        let center = fit.center()
            + vec2(
                shift(self.offset.x, size.x, area.width()),
                shift(self.offset.y, size.y, area.height()),
            );
        let applied = center - fit.center();
        self.offset = vec2(applied.x / area.width(), applied.y / area.height());
        let picture = Rect::from_center_size(center, size);
        let visible = picture.intersect(area);
        let uv = |p: Vec2| {
            vec2(
                (p.x - picture.min.x) / size.x,
                (p.y - picture.min.y) / size.y,
            )
        };
        (
            visible,
            Rect {
                min: uv(visible.min),
                max: uv(visible.max),
            },
        )
    }

    pub fn draw_feedback(&mut self, ctx: &mut Context, area: Rect, toast_height: f32) {
        let Some((start, text)) = &self.feedback else {
            return;
        };
        let age = (ctx.time - start) as f32;
        if age >= 0.9 {
            self.feedback = None;
            return;
        }
        let style = TextStyle::new(15.0).weight(Weight::Semibold);
        let label = ctx.text.layout(text, &style);
        let id = Id::new("zoom-feedback");
        let row = ctx.animate(id.with("row"), toast_height, Tuning::SMOOTH);
        let center = vec2(area.center().x, area.min.y + row + 37.0);
        let badge = Rect::from_center_size(center, label.size + vec2(32.0, 14.0));
        let layer = ctx.layer(id, Order::Content);
        if age < 0.65 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f32(0.65 - age));
        } else {
            ctx.request_repaint();
        }
        let mut painter = ctx.painter(layer, area);
        painter.opacity = ((0.9 - age) / 0.25).min(1.0);
        painter.fill(badge, badge.height() * 0.5, Color::BLACK.alpha(0.65));
        painter.text(center - label.size * 0.5, &label, Color::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_anchors_the_pointer_and_stays_in_bounds() {
        let mut zoom = Zoom::default();
        let area = rect(0.0, 40.0, 800.0, 400.0);
        let anchor = vec2(200.0, 340.0);
        zoom.set_steps(4.0, anchor, area);
        let (visible, uv) = zoom.crop(area, area);
        assert_eq!(visible, area);
        assert_eq!(uv, rect(0.125, 0.375, 0.5, 0.5));

        zoom.set_steps(100.0, area.center(), area);
        assert_eq!(zoom.scale(), 8.0);
        let portrait = Rect::from_center_size(area.center(), vec2(50.0, 400.0));
        let (visible, uv) = zoom.crop(portrait, area);
        assert_eq!(visible.center(), area.center());
        assert_eq!(uv.width(), 1.0);
        zoom.set_steps(-100.0, anchor, area);
        assert_eq!(zoom.scale(), 0.25);
        let (visible, uv) = zoom.crop(area, area);
        assert_eq!(visible.center(), area.center());
        assert_eq!(uv, rect(0.0, 0.0, 1.0, 1.0));
    }
}
