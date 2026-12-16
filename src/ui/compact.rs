//! Compact variants of the built-in elements: radios, switches, sliders and
//! segments at a smaller scale, plus a slimmer settings row, for menus and
//! settings lists where the default control size is oversized.

use rust_glass::accessibility::Role;
use rust_glass::prelude::*;

/// The scale compact elements use relative to the theme defaults.
pub const SCALE: f32 = 0.78;

/// A small radio: a 16 pt ring with a dot, in a 22 pt tall hit area.
pub struct Radio {
    selected: bool,
    label: String,
}

impl Radio {
    pub fn new(selected: bool, label: impl Into<String>) -> Self {
        Self { selected, label: label.into() }
    }
}

impl Widget for Radio {
    fn ui(self, ui: &mut Ui) -> Response {
        let b = 16.0;
        let st = TextStyle::new(ui.ctx.theme.body_size);
        let layout = ui.layout_text(&self.label, &st);
        let r = ui.allocate_response(vec2(b + 8.0 + layout.size.x, 22.0), Sense::Click);
        ui.ctx.focusable(r.id);
        if let Some(n) = ui.access(r.id, Role::RadioButton, r.rect) {
            n.label(&self.label).toggled(self.selected);
        }
        if r.hovered && ui.enabled {
            ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        }
        let ring = Rect::from_center_size(
            vec2(r.rect.min.x + b * 0.5, r.rect.center().y),
            Vec2::splat(b),
        );
        let t = ui.ctx.animate_bool(r.id.with("on"), self.selected, Tuning::new(0.34, 0.55));
        let accent = ui.ctx.theme.accent;
        let ring_color = ui.surface.strong_fill_color();
        let label_color = ui.surface.text_color();
        let mut p = ui.painter();
        p.stroke(ring, Corner::Circular(b), 1.6, ring_color);
        if t > 0.01 {
            p.fill(ring, Corner::Circular(b), accent.fade(t));
            let dot = Rect::from_center_size(ring.center(), Vec2::splat((6.0 * t).max(0.0)));
            p.fill(dot, Corner::Circular(8.0), Color::WHITE);
        }
        p.text(
            vec2(r.rect.min.x + b + 8.0, r.rect.center().y - layout.size.y * 0.5),
            &layout,
            label_color,
        );
        ui.focus_ring(r.id, ring, Corner::Capsule);
        r
    }
}

/// A compact radio row.
pub fn radio(ui: &mut Ui, selected: bool, label: &str) -> Response {
    ui.add(Radio::new(selected, label))
}

/// A compact switch, for use inside a settings row.
pub fn switch(ui: &mut Ui, on: &mut bool) -> Response {
    ui.add(Toggle::new(on).scale(SCALE))
}

/// A compact labeled switch.
pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    ui.add(Toggle::new(on).label(label).scale(SCALE))
}

/// A compact slider, for settings lists.
pub fn slider(ui: &mut Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>) -> Response {
    ui.add(Slider::new(value, range).scale(SCALE))
}

/// A compact segmented control that spans the available width.
pub fn segmented(ui: &mut Ui, selected: &mut usize, labels: &[&str]) -> Response {
    let width = ui.available_width();
    ui.add(Segmented::new(selected, labels).scale(SCALE).width(width))
}

/// A slimmer settings row: title on the left, controls on the right.
pub struct SettingsRow<'a> {
    title: &'a str,
}

impl<'a> SettingsRow<'a> {
    pub fn new(title: &'a str) -> Self {
        Self { title }
    }

    /// Shows the row with the controls drawn at its end.
    pub fn show(self, ui: &mut Ui, trailing: impl FnOnce(&mut Ui)) {
        let w = ui.available_width();
        let r = ui.allocate(vec2(w, 32.0));
        let st = TextStyle::new(ui.ctx.theme.body_size);
        let layout = ui.layout_text(self.title, &st);
        let color = ui.surface.text_color();
        ui.painter().text(
            vec2(r.min.x, r.center().y - layout.size.y * 0.5),
            &layout,
            color,
        );
        let left = r.min.x + layout.size.x + 16.0;
        let id = ui.make_id(("compact-row", self.title));
        if let Some(n) = ui.access(id.with("title"), Role::Label, r) {
            n.label(self.title);
        }
        // Right aligned by remembering last frame's width.
        #[derive(Clone, Copy, Default)]
        struct Width(f32);
        let prev: Option<Width> = ui.ctx.try_get(id);
        if prev.is_none() {
            ui.ctx.request_relayout();
        }
        let tw = prev.map_or(0.0, |w| w.0);
        let tr = Rect { min: vec2((r.max.x - tw).max(left), r.min.y), max: r.max };
        // Lay the controls out at the right end and remember their width for
        // the next frame. The scope measures the controls because `in_rect`
        // layouts do not report their use upward.
        let (_, used) = ui.in_rect_sized(id, tr, |ui| {
            let (_, rect) = ui.scope_id(id.with("trail"), trailing);
            rect.size()
        });
        ui.ctx.set(id, Width(used.x));
    }
}
