//! Toasts: short messages that drop in below the title bar, so they never
//! cover it. Era draws its own because the built-in toasts always appear at
//! the very top of the window.

use rust_glass::prelude::*;

/// How long a toast stays fully shown, and how long it takes to leave.
const SHOW: f64 = 2.6;
const OUT: f64 = 0.4;
/// Vertical distance between stacked toasts.
pub(crate) const ROW: f32 = 54.0;

/// One toast waiting to be shown.
pub struct Toast {
    pub text: String,
    pub icon: Option<Icon>,
    born: Option<f64>,
    key: Option<Id>,
}

impl Toast {
    pub fn new(icon: Option<Icon>, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            icon,
            born: None,
            key: None,
        }
    }
}

/// Draws `list` centered under `top` (the bottom of the title bar).
pub fn draw(ctx: &mut Context, screen: Rect, top: f32, list: &mut Vec<Toast>) {
    let now = ctx.time;
    list.retain(|t| t.born.is_none_or(|born| now - born < SHOW + OUT));
    if list.is_empty() {
        return;
    }
    for (i, t) in list.iter_mut().enumerate() {
        let born = *t.born.get_or_insert(now);
        // Keep the spring when an earlier toast leaves the stack.
        let id = *t
            .key
            .get_or_insert_with(|| Id::new(("era-toast", born.to_bits(), i)));
        let age = now - born;
        let show = age < SHOW;
        // A default spring jumps to its first target. Start at a drop instead.
        let motion = id.with("presence");
        if ctx.try_get::<Spring>(motion).is_none() {
            ctx.set(motion, Spring::new(0.0));
        }
        let presence = ctx
            .animate_bool(motion, show, Tuning::new(0.46, 0.70))
            .clamp(0.0, 1.0);
        let scale = if ctx.theme.reduce_motion {
            1.0
        } else {
            presence
        };
        if presence < 0.01 && !show {
            continue;
        }
        let icon_space = if t.icon.is_some() { 28.0 } else { 0.0 };
        let style = TextStyle::new(14.0).weight(Weight::Semibold);
        let label = crate::ui::ellipsize(ctx, &t.text, &style, screen.width() - icon_space - 72.0);
        let layout = ctx.text.layout(&label, &style);
        let content = layout.size.x + icon_space;
        let size = vec2(lerp(46.0, content + 40.0, scale), lerp(34.0, 46.0, scale));
        let row = ctx.animate(id.with("row"), ROW * i as f32, Tuning::SMOOTH);
        let cy = top + row + 37.0 - (1.0 - scale) * 18.0;
        let r =
            Rect::from_center_size(vec2(screen.center().x, cy), size).snap(ctx.pixels_per_point);
        let layer = ctx.layer(id, Order::Toast);
        let opacity = if ctx.theme.reduce_motion {
            presence
        } else {
            (presence * 4.0).min(1.0)
        };
        let mut glass = Glass::new(r, Corner::Capsule, ctx.theme.thick).presence(opacity);
        let color = ctx
            .prepare_glass(id.with("glass"), &mut glass, true)
            .surface()
            .text_color();
        let mut p = ctx.painter(layer, Rect::EVERYTHING);
        p.glass(&glass);
        // Scale the whole row about the capsule center, including the gap.
        // Anchoring full-size glyphs to the moving left edge makes them spill out.
        let center = r.center();
        let left = -content * 0.5;
        let mask = p.add_mask(r, Corner::Capsule, false, Default::default());
        p.with_mask(mask, |p| {
            let color = color.fade(opacity);
            if let Some(icon) = t.icon {
                p.icon(
                    center + vec2((left + 9.5) * scale, 0.0),
                    19.0 * scale,
                    icon,
                    color,
                );
            }
            let pos = center + vec2(left + icon_space, -layout.size.y * 0.5);
            p.text_scaled(pos, &layout, color, scale, center);
        });
        if show {
            // Wake for the moment the toast starts hiding.
            ctx.request_repaint_after(std::time::Duration::from_secs_f64((SHOW - age).max(0.001)));
        }
    }
}

/// Mixes `a` towards `b` by `t`.
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
