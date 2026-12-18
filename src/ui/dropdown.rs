//! A field-styled picker that opens a popup list, like a native select.

use rust_glass::accessibility::Role;
use rust_glass::prelude::*;

/// Shows `value` in a field of `width`; clicking opens a popup listing
/// `options` with `selected` marked. Returns the index chosen this frame.
pub fn select(
    ui: &mut Ui,
    id: Id,
    value: &str,
    width: f32,
    options: &[String],
    selected: Option<usize>,
) -> Option<usize> {
    let st = TextStyle::new(13.0).weight(Weight::Medium);
    let label = crate::ui::ellipsize(ui.ctx, value, &st, width - 42.0);
    let layout = ui.layout_text(&label, &st);
    let r = ui.allocate_response(vec2(width, 32.0), Sense::Click);
    ui.ctx.focusable(r.id);
    if let Some(node) = ui.access(r.id, Role::Button, r.rect) {
        node.label(value);
    }
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let dark = ui.surface.darkness() > 0.5;
    let fill = if dark {
        Color::black(0.28)
    } else {
        Color::black(0.05)
    };
    let text_color = ui.surface.text_color();
    let separator = ui.surface.separator_color();
    let glyph = text_color.fade(0.6);
    let mut p = ui.painter();
    p.fill(r.rect, 8.0, fill);
    p.stroke(r.rect, 8.0, 0.5, separator);
    p.text(
        vec2(r.rect.min.x + 12.0, r.rect.center().y - layout.size.y * 0.5),
        &layout,
        text_color,
    );
    p.icon(
        vec2(r.rect.max.x - 18.0, r.rect.center().y),
        12.0,
        Icon::ChevronsUpDown,
        glyph,
    );
    if r.clicked {
        ui.ctx.toggle_popup(id);
    }
    let mut chosen = None;
    ui.focus_ring(r.id, r.rect, 8.0);
    popup(ui.ctx, id, r.rect, width.max(300.0), |ui| {
        let mut rows = |ui: &mut Ui| {
            for (index, option) in options.iter().enumerate() {
                if row(ui, option, selected == Some(index)) {
                    chosen = Some(index);
                    ui.ctx.set_popup(id, false);
                }
            }
        };
        if options.len() > 6 {
            ScrollArea::new().height(166.0).show(ui, rows);
        } else {
            rows(ui);
        }
    });
    chosen
}

/// One selectable popup row.
fn row(ui: &mut Ui, label: &str, selected: bool) -> bool {
    let st = TextStyle::new(12.5).weight(if selected {
        Weight::Semibold
    } else {
        Weight::Medium
    });
    let label = crate::ui::ellipsize(ui.ctx, label, &st, (ui.available_width() - 24.0).max(24.0));
    let r = ui.allocate_response(vec2(ui.available_width(), 26.0), Sense::Press);
    ui.ctx.focusable(r.id);
    if let Some(node) = ui.access(r.id, Role::Tab, r.rect) {
        node.label(&label).selected(selected);
    }
    if r.hovered && !selected {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui
        .ctx
        .animate_bool(r.id.with("h"), r.hovered && !selected, Tuning::SNAP);
    let fill = if selected {
        ui.ctx.theme.accent
    } else {
        ui.surface.fill_color().fade(hover * 0.6)
    };
    let text_color = if selected {
        Color::WHITE
    } else {
        ui.surface.text_color().fade(0.85)
    };
    let layout = ui.layout_text(&label, &st);
    let mut p = ui.painter();
    p.fill(r.rect, 6.0, fill);
    p.text(
        vec2(r.rect.min.x + 12.0, r.rect.center().y - layout.size.y * 0.5),
        &layout,
        text_color,
    );
    ui.focus_ring(r.id, r.rect, 6.0);
    r.clicked
}
