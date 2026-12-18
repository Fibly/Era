//! Modal sheets: centered panels that hug their content.
//!
//! The measured content height is remembered between frames and the panel
//! is sized to it, seeded with an analytic estimate for the first frame, so
//! buttons never spill out of the card.

use rust_glass::prelude::*;

/// The padding around a sheet's content.
const PAD_Y: f32 = 22.0;
/// The height of a sheet's button footer, hairline included.
const FOOTER_H: f32 = 54.0;

/// Shows a centered modal panel of `width` that hugs its content. `seed` is
/// the first frame's guess of the content height.
pub fn show(
    ctx: &mut Context,
    area: Rect,
    id: &'static str,
    width: f32,
    seed: f32,
    content: impl FnOnce(&mut Ui),
) {
    let height_id = Id::new((id, "content-height"));
    let prev: Option<f32> = ctx.try_get(height_id);
    let height = prev.map(|content| (content + PAD_Y * 2.0).max(160.0)).unwrap_or(seed);
    let rect =
        Rect::from_center_size(area.center(), vec2(width, height)).clamp_inside(area.shrink(20.0));
    Panel::new(id, rect)
        .corner(16.0)
        .padding(0.0)
        .order(Order::Modal)
        .show(ctx, |ui| {
            paint_background(ui, full_rect(ui));
            let (_, used) = ui.scope(|ui| {
                // The default 10 point inter-widget gap bloats small forms.
                ui.spacing = 4.0;
                ui.padded(vec2(26.0, PAD_Y), content);
            });
            if prev.map(|h| (h - used.height()).abs() > 0.5).unwrap_or(true) {
                ui.ctx.request_relayout();
            }
            ui.ctx.set(height_id, used.height());
        });
}

/// Like [`show`], with the buttons pinned to the bottom of the panel above
/// a hairline, no matter how tall the content is.
pub fn with_footer(
    ctx: &mut Context,
    area: Rect,
    id: &'static str,
    width: f32,
    seed: f32,
    content: impl FnOnce(&mut Ui),
    footer: impl FnOnce(&mut Ui),
) {
    let height_id = Id::new((id, "content-height"));
    let prev: Option<f32> = ctx.try_get(height_id);
    let height = prev
        .map(|content| (PAD_Y + content + 6.0 + FOOTER_H).max(190.0))
        .unwrap_or(seed);
    let rect =
        Rect::from_center_size(area.center(), vec2(width, height)).clamp_inside(area.shrink(20.0));
    Panel::new(id, rect)
        .corner(16.0)
        .padding(0.0)
        .order(Order::Modal)
        .show(ctx, |ui| {
            let full = full_rect(ui);
            paint_background(ui, full);
            let (_, used) = ui.scope(|ui| {
                ui.spacing = 4.0;
                ui.padded(vec2(26.0, PAD_Y), content);
            });
            if prev.map(|h| (h - used.height()).abs() > 0.5).unwrap_or(true) {
                ui.ctx.request_relayout();
            }
            ui.ctx.set(height_id, used.height());
            // The footer hugs the bottom edge, on top of a hairline.
            let footer_rect = Rect::from_min_size(
                vec2(full.min.x, full.max.y - FOOTER_H),
                vec2(full.width(), FOOTER_H),
            );
            let separator = ui.surface.separator_color();
            let mut p = ui.painter();
            p.stroke(
                Rect::from_min_size(footer_rect.min, vec2(footer_rect.width(), 1.0)),
                0.0,
                1.0,
                separator,
            );
            ui.in_rect((id, "footer"), footer_rect.shrink2(vec2(26.0, 10.0)), |ui| {
                footer(ui);
            });
        });
}

fn full_rect(ui: &Ui) -> Rect {
    Rect { min: ui.max_rect.min, max: ui.max_rect.max }
}

fn paint_background(ui: &mut Ui, full: Rect) {
    let dark = ui.surface.darkness() > 0.5;
    let background = if dark { Color::hex(0x1E1E1E) } else { Color::hex(0xF2F2F2) };
    ui.painter().fill(full, 16.0, background.alpha(0.97));
}
