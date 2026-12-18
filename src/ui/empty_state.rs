//! The empty state shown before any media is opened: the Era mark on the
//! left, the status text beside it, and an Open media button on the right.

use crate::player;
use crate::state::Shared;
use crate::ui::brand;
use rust_glass::prelude::*;
use std::sync::Arc;

const ROW_WIDTH: f32 = 760.0;
const LOGO_HEIGHT: f32 = 72.0;
const STACK_GAP: f32 = 12.0;

/// Draws the empty state centered in `area`.
pub fn draw(ctx: &mut Context, area: Rect, shared: &Arc<Shared>) {
    let id = Id::new("empty-state");
    let layer = ctx.layer(id, Order::Content);
    let motion = id.with("presence");
    if ctx.try_get::<Spring>(motion).is_none() {
        ctx.set(motion, Spring::new(0.0));
    }
    let presence = ctx.animate_bool(motion, true, Tuning::SMOOTH).clamp(0.0, 1.0);
    if presence <= 0.002 {
        return;
    }

    let mut ui = Ui::new(ctx, layer, id.with("ui"), area);
    ui.opacity = presence;

    let text = "Nothing playing yet";
    let layout = ui.layout_text(text, &TextStyle::new(32.0).weight(Weight::Semibold));
    let logo = brand::logo(ui.ctx);
    let logo_w = LOGO_HEIGHT * brand::aspect();
    let dark = ui.ctx.theme.dark;
    let logo_color = brand::mark_color(dark);
    let text_color = if dark { Color::white(0.92) } else { Color::hex(0x1D1D1D) };

    let button_h = ui.ctx.theme.control_height;
    let stack_h = layout.size.y + STACK_GAP + button_h;
    let row_h = stack_h.max(LOGO_HEIGHT);
    let row_w = (area.width() - 64.0).min(ROW_WIDTH).max(0.0);
    let offset = if ui.ctx.theme.reduce_motion { 0.0 } else { (1.0 - presence) * 10.0 };
    let row = Rect::from_center_size(
        area.center() + vec2(0.0, offset),
        vec2(row_w, row_h),
    );
    let logo_rect = Rect::from_min_size(
        vec2(row.min.x, row.center().y - LOGO_HEIGHT * 0.5),
        vec2(logo_w, LOGO_HEIGHT),
    );
    let stack_top = row.center().y - stack_h * 0.5;
    let text_pos = vec2(row.max.x - layout.size.x, stack_top);

    {
        let mut p = ui.painter();
        p.image(logo_rect, 0.0, logo, rect(0.0, 0.0, 1.0, 1.0), logo_color);
        p.text(text_pos, &layout, text_color);
    }

    let actions = Rect::from_min_size(
        vec2(row.min.x, stack_top + layout.size.y + STACK_GAP),
        vec2(row.width(), button_h),
    );
    ui.in_rect("actions", actions, |ui| {
        ui.horizontal_right(|ui| {
            if ui.add(Button::new("Open media").prominent()).clicked() {
                player::pick_video(shared.clone());
            }
        });
    });
}
