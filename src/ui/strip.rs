//! Horizontal thumbnail strips: drag anywhere to slide, arrow buttons at
//! the ends to page, and a click slop so a drag never reads as a click.

use rust_glass::accessibility::Role;
use rust_glass::prelude::*;
use rust_glass::widgets::scroll::{scroll_offset, set_scroll_offset};

/// How far a press may travel before it counts as a drag instead of a click.
const CLICK_SLOP: f32 = 8.0;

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
    let base = ui.make_id(id);
    let drag_id = base.with("row-drag");
    let mut drag: RowDrag = ui.ctx.get(drag_id);
    let input = &ui.ctx.input;
    if input.pressed {
        let mut hit = row_rect.intersect(ui.clip);
        hit.max.y = hit.max.y.min(row_rect.max.y - 18.0);
        drag = RowDrag::begin(hit, input.press_origin);
    }
    if (input.down || input.released) && let Some(pointer) = input.pointer {
        let dx = drag.advance(pointer.x);
        if dx != 0.0 {
            let next = (scroll_offset(ui, id).x - dx).clamp(0.0, max_x);
            set_scroll_offset(ui, id, vec2(next, 0.0));
        }
    }
    if !ui.ctx.input.down {
        drag = RowDrag::default();
    }
    ui.ctx.set(drag_id, drag);
    ScrollArea::horizontal().id(id).height(height).show(ui, |ui| {
        for index in 0..count {
            render(ui, index);
            ui.space(gap);
        }
    });
    let target = scroll_offset(ui, id).x;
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
    if clicked(ui, &r) {
        let page = (row_rect.width() - item_w * 0.5).max(item_w);
        let current = scroll_offset(ui, scroll_id).x;
        let target = if at_left { current - page } else { current + page };
        set_scroll_offset(ui, scroll_id, vec2(target, 0.0));
    }
}

/// Measure from the press itself. A frame's delta can also include the
/// movement that brought the pointer to the card before the press.
#[derive(Default, Clone, Copy)]
struct RowDrag {
    last_x: Option<f32>,
    dragging: bool,
}

impl RowDrag {
    fn begin(hit: Rect, origin: Vec2) -> Self {
        Self { last_x: hit.contains(origin).then_some(origin.x), dragging: false }
    }

    fn advance(&mut self, x: f32) -> f32 {
        let Some(last) = self.last_x else { return 0.0 };
        let dx = x - last;
        if !self.dragging && dx.abs() <= CLICK_SLOP {
            return 0.0;
        }
        self.dragging = true;
        self.last_x = Some(x);
        dx
    }
}

/// Track the farthest excursion, including the release frame. Returning to
/// the card after a drag must not start playback. Small tremors don't add up.
pub fn clicked(ui: &mut Ui, response: &Response) -> bool {
    if !response.held && !response.released {
        return response.clicked;
    }
    let id = response.id.with("dragged");
    let previously_dragged: bool = ui.ctx.get(id);
    let dragged = (!response.pressed && previously_dragged)
        || response.pointer.is_some_and(|p| (p - ui.ctx.input.press_origin).length() > CLICK_SLOP);
    ui.ctx.set(id, dragged);
    response.clicked && !dragged && ui.ctx.input.focused
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::input::Event;

    #[test]
    fn row_starts_at_the_press_and_tracks_reversals_outside() {
        let bounds = rect(0.0, 0.0, 100.0, 75.0);
        let mut drag = RowDrag::begin(bounds, vec2(80.0, 30.0));
        assert_eq!(drag.advance(80.0), 0.0);
        assert_eq!(drag.advance(84.0), 0.0);
        assert_eq!(drag.advance(68.0), -12.0);
        assert_eq!(drag.advance(70.0), 2.0);
        assert_eq!(drag.advance(110.0), 40.0);
        let mut outside = RowDrag::begin(bounds, vec2(80.0, 100.0));
        assert_eq!(outside.advance(30.0), 0.0);
    }

    #[test]
    fn moving_to_a_card_is_not_dragging_it() {
        let mut ctx = Context::new();
        let mut time = 0.0;
        let mut frame = |events: &[Event]| {
            time += 1.0 / 60.0;
            ctx.begin_frame(vec2(300.0, 200.0), 1.0, time, events);
            let id = Id::new("cards");
            let layer = ctx.layer(id, Order::Bar);
            let screen = ctx.screen;
            let mut ui = Ui::new(&mut ctx, layer, id, screen);
            let response = ui.allocate_response(vec2(180.0, 100.0), Sense::Click);
            let click = clicked(&mut ui, &response);
            ctx.end_frame();
            click
        };
        let at = |x| Event::PointerMoved(vec2(x, 32.0));
        frame(&[Event::Focus(true), at(240.0)]);
        frame(&[at(50.0), Event::PointerDown]);
        for x in [52.0, 48.0, 52.0, 48.0] { frame(&[at(x)]); }
        assert!(frame(&[Event::PointerUp]));
        frame(&[Event::PointerDown]);
        frame(&[at(90.0)]);
        assert!(!frame(&[at(48.0), Event::PointerUp]));
        frame(&[Event::PointerDown]);
        assert!(!frame(&[at(75.0), Event::PointerUp]));
        frame(&[Event::PointerDown]);
        assert!(!frame(&[at(240.0), Event::PointerUp]));
    }
}
