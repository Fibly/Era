//! A transparent icon button: no surface at rest, a soft fill on hover, and
//! a large icon. Used across the control pill and the title bar.

use rust_glass::accessibility::Role;
use rust_glass::paint::Painter;
use rust_glass::prelude::*;

/// Draws a transparent icon button of `size` points with an icon of
/// `icon_size` points.
pub fn show(ui: &mut Ui, icon: Icon, label: &str) -> Response {
    show_scaled(ui, icon, label, 36.0, 20.0)
}

/// The size-parameterized form, for the smaller title bar buttons.
pub fn show_scaled(ui: &mut Ui, icon: Icon, label: &str, size: f32, icon_size: f32) -> Response {
    show_custom(ui, label, size, move |p, center, color| {
        p.icon(center, icon_size, icon, color);
    })
}

/// A transparent button whose glyph is drawn by `draw`, for icons the
/// built-in set does not have.
pub fn show_custom(
    ui: &mut Ui,
    label: &str,
    size: f32,
    draw: impl FnOnce(&mut Painter, Vec2, Color),
) -> Response {
    let rect = ui.allocate_response(vec2(size, size), Sense::Click);
    let id = rect.id;
    if let Some(node) = ui.access(id, Role::Button, rect.rect) {
        node.label(label);
    }
    ui.ctx.focusable(id);
    if rect.hovered && ui.enabled {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        let fill = ui.surface.fill_color().fade(0.9);
        ui.painter().fill(rect.rect, Corner::Capsule, fill);
    }
    let color = ui.surface.text_color().fade(0.9);
    draw(&mut ui.painter(), rect.rect.center(), color);
    rect
}
