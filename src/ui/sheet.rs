//! Settings-style modal dialogs for the library page: a dimmed scrim behind
//! a centered, nearly opaque card with a heading, a close button and an
//! optional button footer.

use rust_glass::accessibility::Role;
use rust_glass::prelude::*;

/// Horizontal padding of the card's content.
const PAD_X: f32 = 24.0;
/// Height of the heading band, from the top edge to the body.
const HEADING_H: f32 = 64.0;
/// Height of the button footer, hairline included.
const FOOTER_H: f32 = 56.0;

/// Shows a centered modal without a footer. Returns true when the user
/// dismissed it by clicking the scrim or the close button.
pub fn show(
    ctx: &mut Context,
    area: Rect,
    id: &'static str,
    width: f32,
    height: f32,
    title: &str,
    content: impl FnOnce(&mut Ui),
) -> bool {
    modal(ctx, area, id, width, height, title, content, None::<fn(&mut Ui)>)
}

/// Like [`show`], with buttons pinned to the bottom of the card above a
/// hairline.
pub fn with_footer(
    ctx: &mut Context,
    area: Rect,
    id: &'static str,
    width: f32,
    height: f32,
    title: &str,
    content: impl FnOnce(&mut Ui),
    footer: impl FnOnce(&mut Ui),
) -> bool {
    modal(ctx, area, id, width, height, title, content, Some(footer))
}

fn modal(
    ctx: &mut Context,
    area: Rect,
    id: &'static str,
    width: f32,
    height: f32,
    title: &str,
    content: impl FnOnce(&mut Ui),
    footer: Option<impl FnOnce(&mut Ui)>,
) -> bool {
    // Scrim catches clicks outside the card and closes the modal.
    let scrim = ctx.layer(Id::new((id, "scrim")), Order::Window);
    ctx.painter(scrim, Rect::EVERYTHING)
        .fill(area, 0.0, Color::BLACK.alpha(0.45));
    let block = ctx.interact(
        Id::new((id, "scrim-block")),
        area,
        Rect::EVERYTHING,
        scrim,
        Sense::Click,
    );
    if block.clicked {
        return true;
    }

    let width = width.min(area.width() - 40.0);
    let height = height.min(area.height() - 40.0);
    let rect = Rect::from_center_size(area.center(), vec2(width, height));
    let mut dismissed = false;
    // Modal order: above the scrim's Window layer, so the card is neither
    // darkened by it nor blocked by it.
    Panel::new(id, rect)
        .corner(20.0)
        .padding(0.0)
        .order(Order::Modal)
        .show(ctx, |ui| {
            let full = Rect { min: ui.max_rect.min, max: ui.max_rect.max };
            // The modal background is nearly opaque, so the page behind does
            // not tint it.
            let dark = ui.surface.darkness() > 0.5;
            let background = if dark { Color::hex(0x1E1E1E) } else { Color::hex(0xF2F2F2) };
            ui.painter().fill(full, 20.0, background.alpha(0.97));

            let heading = Rect::from_min_size(
                full.min + vec2(PAD_X, 20.0),
                vec2(full.width() - 100.0, 32.0),
            );
            let st = TextStyle::new(19.0).weight(Weight::Bold);
            let layout = ui.layout_text(title, &st);
            let color = ui.surface.text_color();
            let text_y = heading.min.y + (heading.height() - layout.size.y) * 0.5;
            ui.painter().text(vec2(heading.min.x, text_y), &layout, color);

            let footer_h = if footer.is_some() { FOOTER_H } else { 0.0 };
            let body = Rect::from_min_size(
                full.min + vec2(PAD_X, HEADING_H),
                vec2(
                    full.width() - PAD_X * 2.0,
                    (full.height() - HEADING_H - footer_h - 16.0).max(0.0),
                ),
            );
            ui.in_rect("body", body, |ui| {
                // The default 10 point inter-widget gap bloats small forms.
                ui.spacing = 4.0;
                content(ui);
            });

            if let Some(footer) = footer {
                let footer_rect = Rect::from_min_size(
                    vec2(full.min.x, full.max.y - footer_h),
                    vec2(full.width(), footer_h),
                );
                let separator = ui.surface.separator_color();
                let mut p = ui.painter();
                p.stroke(
                    Rect::from_min_size(footer_rect.min, vec2(footer_rect.width(), 1.0)),
                    0.0,
                    1.0,
                    separator,
                );
                ui.in_rect("footer", footer_rect.shrink2(vec2(PAD_X, 12.0)), |ui| {
                    footer(ui);
                });
            }

            // Close button above everything in the card.
            let close_hit = Rect::from_center_size(
                vec2(full.max.x - 24.0, full.min.y + 24.0),
                vec2(28.0, 28.0),
            );
            let close = ui.interact(ui.make_id("close"), close_hit, Sense::Click);
            ui.ctx.focusable(close.id);
            if let Some(node) = ui.access(close.id, Role::Button, close_hit) {
                node.label("Close");
            }
            ui.focus_ring(close.id, close_hit, Corner::Capsule);
            if close.hovered {
                let fill = ui.surface.fill_color().fade(1.4);
                ui.painter().fill(close_hit, Corner::Capsule, fill);
            }
            let color = ui.surface.text_color();
            ui.painter().icon(close_hit.center(), 13.0, Icon::Close, color);
            if close.clicked {
                dismissed = true;
            }
        });
    dismissed
}
