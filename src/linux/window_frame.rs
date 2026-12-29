//! Linux window operations run on the winit event thread. Only hold a
//! strong reference for the duration of an operation or a native dialog.
use crate::state::Shared;
use rust_glass::{
    Context,
    winit::{
        dpi::PhysicalSize,
        raw_window_handle::{HasWindowHandle, RawWindowHandle},
        window::{Fullscreen, Icon, ResizeDirection, Window, WindowLevel},
    },
};
use std::{
    cell::Cell,
    sync::{Arc, OnceLock, Weak},
};

thread_local! {
    static FULLSCREEN: Cell<bool> = const { Cell::new(false) };
    static PINNED: Cell<bool> = const { Cell::new(false) };
}
static WINDOW: OnceLock<Weak<Window>> = OnceLock::new();

pub fn attach(window: &Arc<Window>) {
    window.set_decorations(false);
    let _ = WINDOW.set(Arc::downgrade(window));
}

pub(crate) fn window() -> Option<Arc<Window>> {
    WINDOW.get()?.upgrade()
}

pub fn fullscreen_layout() -> bool {
    FULLSCREEN.get()
}
pub fn set_fullscreen_layout(on: bool) {
    FULLSCREEN.set(on);
}
pub fn set_fullscreen(on: bool) {
    if let Some(w) = window() {
        w.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
    }
}

pub fn is_window_active(_: &Shared) -> bool {
    window().is_some_and(|w| w.has_focus())
}
pub fn is_zoomed(_: &Shared) -> bool {
    window().is_some_and(|w| w.is_maximized())
}

pub fn supports_pin() -> bool {
    window().is_some_and(|w| {
        w.window_handle().is_ok_and(|h| {
            matches!(
                h.as_raw(),
                RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)
            )
        })
    })
}

pub fn pinned(_: &Shared) -> bool {
    PINNED.get()
}
pub fn set_pinned(_: &Shared, on: bool) {
    if supports_pin()
        && let Some(w) = window()
    {
        w.set_window_level(if on {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        });
        PINNED.set(on);
    }
}

pub fn minimize_window(_: &Shared) {
    if let Some(w) = window() {
        w.set_minimized(true);
    }
}
pub fn maximize_window(_: &Shared) {
    if let Some(w) = window() {
        w.set_maximized(!w.is_maximized());
    }
}
pub fn focus_window(_: &Shared) {
    if let Some(w) = window() {
        w.set_minimized(false);
        w.focus_window();
        if !w.has_focus() {
            w.request_user_attention(Some(
                rust_glass::winit::window::UserAttentionType::Informational,
            ));
        }
    }
}
pub fn drag_window(_: &Shared) {
    if let Some(w) = window() {
        let _ = w.drag_window();
    }
}
pub fn icon(bytes: Vec<u8>, width: u32, height: u32) {
    if let Some(w) = window()
        && let Ok(icon) = Icon::from_rgba(bytes, width, height)
    {
        w.set_window_icon(Some(icon));
    }
}

fn edge(x: f32, y: f32, width: f32, height: f32) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    const BORDER: f32 = 5.;
    match (
        x < BORDER,
        x >= width - BORDER,
        y < BORDER,
        y >= height - BORDER,
    ) {
        (true, _, true, _) => Some(NorthWest),
        (true, _, _, true) => Some(SouthWest),
        (_, true, true, _) => Some(NorthEast),
        (_, true, _, true) => Some(SouthEast),
        (true, ..) => Some(West),
        (_, true, ..) => Some(East),
        (_, _, true, _) => Some(North),
        (_, _, _, true) => Some(South),
        _ => None,
    }
}

// Let the compositor perform interactive sizing. Forcing a size during
// every configure event would fight tiling and fractional scaling.
pub fn resize_edges(ctx: &mut Context) {
    if !ctx.input.pressed || fullscreen_layout() {
        return;
    }
    if let Some(p) = ctx.input.pointer
        && let Some(direction) = edge(p.x, p.y, ctx.screen.width(), ctx.screen.height())
        && let Some(w) = window()
        && !w.is_maximized()
        && w.drag_resize_window(direction).is_ok()
    {
        ctx.input.pressed = false;
        ctx.input.down = false;
    }
}

pub fn window_frame_fit(_: &Shared, width: f64, height: f64) {
    let Some(w) = window() else { return };
    let aspect = width / height;
    if !aspect.is_finite() || aspect <= 0. || fullscreen_layout() || w.is_maximized() {
        return;
    }
    let title = crate::ui::title_bar::HEIGHT as f64 * w.scale_factor();
    let mut x = f64::from(w.inner_size().width);
    if let Some(m) = w.current_monitor() {
        x = x
            .min(m.size().width as f64 * 0.95)
            .min((m.size().height as f64 * 0.90 - title) * aspect);
    }
    let _ = w.request_inner_size(PhysicalSize::new(
        x.round() as u32,
        (x / aspect + title).round() as u32,
    ));
}

#[test]
fn edges_leave_the_title_and_video_draggable() {
    assert_eq!(edge(2., 2., 800., 600.), Some(ResizeDirection::NorthWest));
    assert_eq!(edge(799., 300., 800., 600.), Some(ResizeDirection::East));
    assert_eq!(edge(170., 16., 800., 600.), None);
    assert_eq!(edge(400., 300., 800., 600.), None);
}
