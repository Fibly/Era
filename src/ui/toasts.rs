//! Toasts: short messages that drop in below the title bar, so they never
//! cover it. Era draws its own because the built-in toasts always appear at
//! the very top of the window.

use rust_glass::prelude::*;

/// How long a toast stays fully shown, and how long it takes to leave.
const SHOW: f64 = 2.6;
const OUT: f64 = 0.4;
/// Vertical distance between stacked toasts.
const ROW: f32 = 54.0;

/// One toast waiting to be shown.
pub struct Toast {
    pub text: String,
    pub icon: Option<Icon>,
    born: Option<f64>,
    key: u64,
}

impl Toast {
    pub fn new(icon: Option<Icon>, text: impl Into<String>) -> Self {
        Self { text: text.into(), icon, born: None, key: 0 }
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
        t.key = Id::new(("era-toast", born.to_bits(), i)).0;
        let age = now - born;
        let show = age < SHOW;
        let k = ctx.animate_bool(Id::new(t.key), show, Tuning::new(0.46, 0.70));
        if k < 0.01 && !show {
            continue;
        }
        let measure = ctx.measure(&t.text, 14.0, Weight::Semibold);
        let iw = if t.icon.is_some() { 28.0 } else { 0.0 };
        let full = vec2(measure.x + iw + 40.0, 46.0);
        // Grows out of a small drop below the title bar.
        let size = vec2(lerp(46.0, full.x, k), lerp(34.0, full.y, (k * 1.1).min(1.1)));
        let cy = top + 14.0 + ROW * i as f32 + 23.0 - (1.0 - k) * 18.0;
        let r = Rect::from_center_size(vec2(screen.center().x, cy), size.max(Vec2::splat(8.0)));
        let (text, icon) = (t.text.clone(), t.icon);
        Panel::new(t.key, r)
            .corner(Corner::Capsule)
            .padding(0.0)
            .adaptive()
            .order(Order::Toast)
            .show(ctx, |ui| {
                let c = ui.surface.text_color().fade(k);
                let layout = ui.layout_text(&text, &TextStyle::new(14.0).weight(Weight::Semibold));
                let mut p = ui.painter();
                if let Some(icon) = icon {
                    p.icon(vec2(r.min.x + 20.0, r.center().y), 19.0, icon, c);
                }
                p.text(vec2(r.min.x + 20.0 + iw, r.center().y - layout.size.y * 0.5), &layout, c);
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
