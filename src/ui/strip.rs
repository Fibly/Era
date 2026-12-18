//! Horizontal thumbnail strips: drag anywhere to slide, arrow buttons at
//! the ends to page, and a click slop so a drag never reads as a click.

use rust_glass::accessibility::Role;
use rust_glass::prelude::*;
use rust_glass::widgets::scroll::{scroll_offset, set_scroll_offset};

/// How far a press may travel before it counts as a drag instead of a click.
pub const CLICK_SLOP: f32 = 8.0;

/// Lays `count` items side by side in a horizontally scrolling row that can
/// be slid by holding anywhere on it and paged with end arrows that appear
/// only when their side has more to show. `render` draws item `index` at
/// the layout cursor.
pub fn hstrip(
    ui: &mut Ui,
    id: &'static str,
    count: usize,
    item_w: f32,
    gap: f32,
    height: f32,
    mut render: impl FnMut(&mut Ui, usize),
) {
    let view_w = ui.available_width();
    let row_rect = Rect::from_min_size(ui.next_pos(), vec2(view_w, height));
    let content_w = (count as f32 * (item_w + gap) - gap).max(0.0);
    let max_x = (content_w - view_w).max(0.0);
    ScrollArea::horizontal().id(id).height(height).show(ui, |ui| {
        for index in 0..count {
            render(ui, index);
            ui.space(gap);
        }
    });
    // Holding anywhere on the row slides it with the pointer, except over
    // the scroll bar's strip along the bottom edge.
    let input = &ui.ctx.input;
    if input.down
        && row_rect.contains(input.press_origin)
        && input.press_origin.y < row_rect.max.y - 18.0
    {
        let dx = input.delta.x;
        if dx != 0.0 {
            let current = scroll_offset(ui, id).x;
            set_scroll_offset(ui, id, vec2(current - dx, 0.0));
        }
    }
    let target = scroll_offset(ui, id).x;
    let base = ui.make_id(id);
    if target > 1.0 {
        arrow(ui, base.with("left"), row_rect, true, id, item_w);
    }
    if target < max_x - 1.0 {
        arrow(ui, base.with("right"), row_rect, false, id, item_w);
    }
}

/// A floating chevron button at one end of a strip.
fn arrow(ui: &mut Ui, id: Id, row_rect: Rect, at_left: bool, scroll_id: &'static str, item_w: f32) {
    let size = 36.0;
    let center = vec2(
        if at_left { row_rect.min.x + 8.0 + size * 0.5 } else { row_rect.max.x - 8.0 - size * 0.5 },
        row_rect.min.y + row_rect.height() * 0.35,
    );
    let rect = Rect::from_center_size(center, Vec2::splat(size));
    let r = ui.interact(id, rect, Sense::Click);
    if let Some(node) = ui.access(id, Role::Button, rect) {
        node.label(if at_left { "Scroll left" } else { "Scroll right" });
    }
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let dark = ui.surface.darkness() > 0.5;
    let fill = if dark { Color::white(0.16) } else { Color::WHITE };
    let color = ui.surface.text_color();
    let separator = ui.surface.separator_color();
    let mut p = ui.painter();
    p.fill(rect, Corner::Capsule, fill);
    p.stroke(rect, Corner::Capsule, 0.5, separator);
    p.icon(center, 17.0, if at_left { Icon::ChevronLeft } else { Icon::ChevronRight }, color);
    if r.clicked {
        let page = (row_rect.width() - item_w * 0.5).max(item_w);
        let current = scroll_offset(ui, scroll_id).x;
        let target = if at_left { current - page } else { current + page };
        set_scroll_offset(ui, scroll_id, vec2(target, 0.0));
    }
}

/// How far the pointer has traveled while held on `response`, across
/// frames. Call it every frame for the widget; a press that slid past the
/// slop is a drag, and its release must not act as a click.
pub fn travel(ui: &mut Ui, response: &Response) -> f32 {
    #[derive(Clone, Copy, Default)]
    struct Travel(f32);
    let mut travel: Travel = ui.ctx.get(response.id);
    if response.pressed {
        travel.0 = 0.0;
    }
    if response.held {
        travel.0 += response.delta.x.abs() + response.delta.y.abs();
    }
    ui.ctx.set(response.id, travel);
    travel.0
}
