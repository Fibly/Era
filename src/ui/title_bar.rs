//! The custom title bar, drawn the way Windows 11 draws one: a solid dark
//! bar without an outline, a centered title, an icon-only Open button on
//! the left and 46-wide caption controls with 10 point glyphs on the
//! right, with the system hover, pressed and inactive states. Hidden while
//! the window is fullscreen.

use crate::player;
use crate::state::Shared;
use crate::ui::brand;
use rust_glass::paint::Painter;
use rust_glass::prelude::*;
use std::sync::Arc;

/// The height of the standard Windows 11 title bar.
pub const HEIGHT: f32 = 32.0;

/// The caption control width of the system title bar.
const CAPTION_WIDTH: f32 = 46.0;

/// The glyph size of the caption controls.
const GLYPH: f32 = 10.0;

/// Draws the title bar across the top of `screen`.
pub fn draw(ctx: &mut Context, screen: Rect, shared: &Arc<Shared>, title: &str) {
    let strip = rect(0.0, 0.0, screen.width(), HEIGHT);
    let layer = ctx.layer(Id::new("titlebar"), Order::Bar);
    // The solid Windows 11 app background, with no outline.
    let background = if ctx.theme.dark { Color::hex(0x202020) } else { Color::hex(0xF3F3F3) };
    ctx.painter(layer, strip).fill(strip, 0.0, background);
    // Blocks hover on the content below, like a real title bar.
    ctx.interact(Id::new("titlebar.block"), strip, Rect::EVERYTHING, layer, Sense::Hover);
    let shared = shared.clone();
    let mut ui = Ui::new(ctx, layer, Id::new("titlebar.ui"), strip);
    let full = ui.max_rect;
    // The drag region covers everything; buttons drawn later win.
    let drag = ui.interact(ui.id.with("drag"), full, Sense::Drag);
    if drag.pressed {
        player::drag_window(&shared);
    }
    if drag.double_clicked {
        player::maximize_window(&shared);
    }
    let active = player::is_window_active(&shared);
    let dark = ui.surface.darkness() > 0.5;
    // The system caption hover and pressed fills.
    let (hover_fill, pressed_fill) = if dark {
        (Color::white(0.0605), Color::white(0.0341))
    } else {
        (Color::black(0.0578), Color::black(0.0384))
    };
    let glyph = ui.surface.text_color().fade(if active { 0.9 } else { 0.4 });

    // Centered title with the app icon beside it, dimmed like Windows when
    // the window is inactive.
    let title = if title.is_empty() { "Era".to_string() } else { format!("Era — {}", title) };
    let st = TextStyle::new(12.0).weight(Weight::Semibold);
    let title_width = full.width() - 2.0 * (CAPTION_WIDTH * 4.0 + 24.0);
    let title = crate::ui::ellipsize(ui.ctx, &title, &st, title_width.max(1.0));
    let layout = ui.layout_text(&title, &st);
    let fade = if active { 0.9 } else { 0.4 };
    let color = ui.surface.text_color().fade(fade);
    let (logo, aspect, logo_color) = brand::logo(ui.ctx);
    let logo_h = 12.0;
    let logo_w = logo_h * aspect;
    let gap = 6.0;
    let start_x = full.center().x - (logo_w + gap + layout.size.x) * 0.5;
    let logo_rect = Rect::from_min_size(
        vec2(start_x, full.center().y - logo_h * 0.5),
        vec2(logo_w, logo_h),
    );
    let logo_color = logo_color.fade(fade);
    let mut p = ui.painter();
    p.image(logo_rect, 0.0, logo, rect(0.0, 0.0, 1.0, 1.0), logo_color);
    p.text(
        vec2(start_x + logo_w + gap, full.center().y - layout.size.y * 0.5),
        &layout,
        color,
    );

    let close = Rect::from_min_size(
        vec2(full.max.x - CAPTION_WIDTH, full.min.y),
        vec2(CAPTION_WIDTH, HEIGHT),
    );
    let max_button =
        Rect::from_min_size(vec2(close.min.x - CAPTION_WIDTH, full.min.y), vec2(CAPTION_WIDTH, HEIGHT));
    let min_button = Rect::from_min_size(
        vec2(max_button.min.x - CAPTION_WIDTH, full.min.y),
        vec2(CAPTION_WIDTH, HEIGHT),
    );
    let pin = Rect::from_min_size(min_button.min - vec2(CAPTION_WIDTH, 0.0), min_button.size());
    pin_button(&mut ui, &shared, pin, glyph, hover_fill);
    window_button(&mut ui, &shared, min_button, "min", "Minimize", glyph, hover_fill, pressed_fill, {
        move |p, center, color| {
            p.line(center + vec2(-GLYPH * 0.5, 0.0), center + vec2(GLYPH * 0.5, 0.0), 1.0, color);
        }
    });
    let zoomed = player::is_zoomed(&shared);
    let max_label = if zoomed { "Restore down" } else { "Maximize" };
    window_button(&mut ui, &shared, max_button, "max", max_label, glyph, hover_fill, pressed_fill, {
        move |p, center, color| {
            let size = GLYPH;
            if zoomed {
                p.stroke(
                    Rect::from_center_size(center + vec2(-1.5, 1.5), vec2(size, size)),
                    0.0,
                    1.0,
                    color,
                );
            }
            p.stroke(
                Rect::from_center_size(
                    center + vec2(if zoomed { 1.5 } else { 0.0 }, if zoomed { -1.5 } else { 0.0 }),
                    vec2(size, size),
                ),
                0.0,
                1.0,
                color,
            );
        }
    });
    window_button(&mut ui, &shared, close, "close", "Close", glyph, hover_fill, pressed_fill, {
        move |p, center, color| {
            let half = GLYPH * 0.5;
            p.line(center + vec2(-half, -half), center + vec2(half, half), 1.0, color);
            p.line(center + vec2(half, -half), center + vec2(-half, half), 1.0, color);
        }
    });

    // Open button on the left: a plain full-height icon button.
    let open_rect = Rect::from_min_size(vec2(full.min.x + 8.0, full.min.y), vec2(40.0, HEIGHT));
    let open_id = ui.id.with("open");
    let open = ui.interact(open_id, open_rect, Sense::Click);
    let open_label = "Open video";
    if let Some(node) = ui.access(open_id, rust_glass::accessibility::Role::Button, open_rect) {
        node.label(open_label);
    }
    if open.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        ui.painter().fill(open_rect, 0.0, hover_fill);
        rust_glass::widgets::popup::tooltip(ui.ctx, open_id, open_rect, open_label);
    }
    ui.painter().icon(open_rect.center(), 16.0, Icon::Folder, glyph);
    if open.clicked {
        player::pick_video(shared.clone());
    }

    // Library button beside it: same full-height icon button, toggling the
    // library page.
    let library_rect = Rect::from_min_size(
        vec2(open_rect.max.x + 2.0, full.min.y),
        vec2(40.0, HEIGHT),
    );
    let library_id = ui.id.with("library");
    let library = ui.interact(library_id, library_rect, Sense::Click);
    let library_open = shared.library_open.load(std::sync::atomic::Ordering::Acquire);
    let library_label = if library_open { "Close library" } else { "Open library" };
    if let Some(node) = ui.access(library_id, rust_glass::accessibility::Role::Button, library_rect) {
        node.label(library_label);
    }
    if library.hovered || library_open {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        let fill = if library_open {
            ui.surface.fill_color().fade(1.2)
        } else {
            hover_fill
        };
        ui.painter().fill(library_rect, 0.0, fill);
    }
    if library.hovered {
        rust_glass::widgets::popup::tooltip(ui.ctx, library_id, library_rect, library_label);
    }
    ui.painter().icon(library_rect.center(), 15.0, Icon::Grid, glyph);
    let sequence_rect = Rect::from_min_size(library_rect.min + vec2(42.0, 0.0), library_rect.size());
    let sequence_id = ui.id.with("sequence");
    let sequence = ui.interact(sequence_id, sequence_rect, Sense::Click);
    let label = "Open image sequence";
    if let Some(node) = ui.access(sequence_id, rust_glass::accessibility::Role::Button, sequence_rect) {
        node.label(label);
    }
    if sequence.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        ui.painter().fill(sequence_rect, 0.0, hover_fill);
        rust_glass::widgets::popup::tooltip(ui.ctx, sequence_id, sequence_rect, label);
    }
    ui.painter().icon(sequence_rect.center(), 16.0, Icon::Photo, glyph);
    if sequence.clicked {
        crate::sequence::Player::pick(&shared);
    }
    if library.clicked {
        shared.set_library_open(!library_open);
    }
}

/// A caption control in the title bar, with the system hover and pressed
/// states. The close button keeps the system red.
#[allow(clippy::too_many_arguments)]
fn window_button(
    ui: &mut Ui,
    shared: &Arc<Shared>,
    rect: Rect,
    key: &str,
    label: &str,
    glyph: Color,
    hover_fill: Color,
    pressed_fill: Color,
    draw: impl FnOnce(&mut Painter, Vec2, Color),
) {
    let id = ui.id.with(key);
    let r = ui.interact(id, rect, Sense::Click);
    if let Some(node) = ui.access(id, rust_glass::accessibility::Role::Button, rect) {
        node.label(label);
    }
    let danger = key == "close";
    let hover = Color::hex(0xC42B1C);
    let pressed = Color::hex(0xB3271E);
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        ui.painter().fill(rect, 0.0, if danger { hover } else { hover_fill });
    }
    if r.held {
        ui.painter().fill(rect, 0.0, if danger { pressed } else { pressed_fill });
    }
    let color = if danger && r.hovered { Color::WHITE } else { glyph };
    draw(&mut ui.painter(), rect.center(), color);
    if r.clicked {
        match key {
            "min" => player::minimize_window(shared),
            "max" => player::maximize_window(shared),
            _ => {
                player::begin_shutdown(shared);
                ui.ctx.host_commands.push(rust_glass::context::HostCommand::Close);
            }
        }
    }
}

fn pin_button(ui: &mut Ui, shared: &Shared, rect: Rect, glyph: Color, hover: Color) {
    let id = ui.id.with("pin");
    let response = ui.interact(id, rect, Sense::Click);
    let pinned = player::pinned(shared);
    let label = if pinned { "Unpin window" } else { "Keep on top" };
    if let Some(node) = ui.access(id, rust_glass::accessibility::Role::Button, rect) {
        node.label(label);
    }
    if response.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        rust_glass::widgets::popup::tooltip(ui.ctx, id, rect, label);
    }
    if response.clicked {
        player::set_pinned(shared, !pinned);
    }
    let active = ui.ctx.animate_bool(id.with("active"), pinned, Tuning::SNAP).clamp(0.0, 1.0);
    let angle = (1.0 - active) * std::f32::consts::FRAC_PI_4;
    let (sin, cos) = angle.sin_cos();
    let point = |x: f32, y: f32| rect.center() + vec2(x * cos - y * sin, x * sin + y * cos);
    let accent = ui.ctx.theme.accent;
    let mut p = ui.painter();
    if response.hovered {
        p.fill(rect, 0.0, hover);
    }
    p.fill(rect, 0.0, accent.fade(0.16 * active));
    let ink = if pinned { accent } else { glyph };
    p.line(point(-3.5, -6.0), point(3.5, -6.0), 1.3, ink);
    for side in [-1.0, 1.0] {
        p.line(point(2.5 * side, -6.0), point(2.5 * side, -1.0), 1.3, ink);
        p.line(point(2.5 * side, -1.0), point(5.0 * side, 1.5), 1.3, ink);
    }
    p.line(point(-5.0, 1.5), point(5.0, 1.5), 1.3, ink);
    p.line(point(0.0, 1.5), point(0.0, 6.5), 1.3, ink);
}
