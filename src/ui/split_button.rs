//! A compact + button that parts into tinted drops. The drops open to the
//! left of the main button, so the control can sit against the right edge
//! of a header and grow into the page.

use rust_glass::accessibility::Role;
use rust_glass::paint::Painter;
use rust_glass::prelude::*;
use rust_glass::widgets::press::PressEffect;

/// Diameter of the main button and of each drop.
const D: f32 = 38.0;
/// Space between drops once they have parted.
const GAP: f32 = 10.0;

/// The glyph on a drop: a built-in icon, or the reload arrow the built-in
/// set does not have.
#[derive(Clone, Copy, PartialEq)]
pub enum Glyph {
    /// One of rust-glass's built in icons.
    Icon(Icon),
    /// A clockwise reload arrow, drawn here.
    Reload,
}

impl Glyph {
    /// The glyph's name, for screen readers.
    fn name(self) -> &'static str {
        match self {
            Self::Icon(icon) => icon.name(),
            Self::Reload => "Reload",
        }
    }
}

/// A small `+` button: one fused glass surface whose tinted drops part to
/// the left when pressed and merge again when closed.
pub struct SplitButton<'a> {
    icon: Icon,
    items: &'a [(Glyph, Color)],
}

impl<'a> SplitButton<'a> {
    /// Creates a button showing `icon` that splits into one tinted drop per
    /// item, opening to the left.
    pub fn new(icon: Icon, items: &'a [(Glyph, Color)]) -> Self {
        Self { icon, items }
    }

    /// Shows the button and returns the index of the item that was clicked.
    pub fn show(self, ui: &mut Ui) -> Option<usize> {
        let n = self.items.len();
        let rect = ui.allocate(vec2(D + (D + GAP) * n as f32, D));
        let id = ui.next_id();
        let mut open: bool = ui.ctx.get(id);
        // The main button sits at the right end; the drops part leftward.
        let home = Rect::from_min_size(vec2(rect.max.x - D, rect.min.y), Vec2::splat(D));
        let main = ui.interact(id.with("main"), home, Sense::Click);
        if main.clicked {
            open = !open;
        }
        if let Some(node) = ui.access(main.id, Role::Button, home) {
            node.label(self.icon.name()).expanded(open);
        }
        if main.hovered {
            ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        }
        ui.ctx.set(id, open);
        let gel = PressEffect::update(ui.ctx, &main, 1.0);
        let mut clicked = None;
        let mut shapes = vec![GlassShape::new(gel.rect, Corner::Capsule)];
        let mut faces = Vec::new();
        let (mut lead, mut tail) = (0.0f32, 1.0f32);
        for (i, item) in self.items.iter().enumerate() {
            // Each drop leaves a little later than the one before.
            let t = ui.ctx.animate(
                id.with(("drop", i)),
                open as u32 as f32,
                Tuning::new(0.40 + 0.055 * i as f32, 0.72),
            );
            lead = lead.max(t.clamp(0.0, 1.0));
            tail = tail.min(t.clamp(0.0, 1.0));
            let size = D * (0.45 + 0.55 * t.clamp(0.0, 1.0));
            let center = vec2(
                home.center().x - (D + GAP) * (i + 1) as f32 * t,
                home.center().y,
            );
            let r = Rect::from_center_size(center, Vec2::splat(size));
            let hit = if open { r } else { Rect::NOTHING };
            let res =
                ui.interact(id.with(("item", i)), hit, if open { Sense::Click } else { Sense::Hover });
            if open && let Some(node) = ui.access(res.id, Role::Button, r) {
                node.label(item.0.name());
            }
            if open && res.hovered {
                ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
            }
            let g = PressEffect::update(ui.ctx, &res, if open { 1.0 } else { 0.0 });
            if res.clicked {
                clicked = Some(i);
                ui.ctx.set(id, false);
            }
            shapes.push(
                GlassShape::new(g.rect, Corner::Capsule)
                    .tint(Some(item.1.alpha(0.62 * t.clamp(0.0, 1.0)))),
            );
            faces.push((g, item.0, t));
        }
        // The pull between drops exists only while they are in motion: none
        // while they sit inside the main one, none once they have parted.
        let part = rust_glass::geometry::smoothstep(0.55, 0.96, tail);
        let fuse = 16.0 * rust_glass::geometry::smoothstep(0.0, 0.25, lead) * (1.0 - part);
        let m = ui.ctx.theme.regular;
        let mut glass = Glass::group(shapes, m).fuse(fuse);
        let a = ui.ctx.prepare_glass(id, &mut glass, true);
        glass.brightness = 0.02 * gel.amount.max(0.0);
        glass.glow = faces
            .iter()
            .filter_map(|f| f.0.glow)
            .chain(gel.glow)
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let color = a.surface().text_color();
        let t = ui.ctx.animate(id.with("rot"), open as u32 as f32, Tuning::BOUNCY);
        let mut p = ui.painter();
        p.glass(&glass);
        let c = gel.rect.center();
        // Plus that turns into a cross.
        let a0 = t * std::f32::consts::FRAC_PI_4;
        if self.icon == Icon::Plus {
            for k in 0..2 {
                let a = a0 + k as f32 * std::f32::consts::FRAC_PI_2;
                let v = vec2(a.cos(), a.sin()) * 6.5 * gel.scale;
                p.line(c - v, c + v, 2.2, color);
            }
        } else {
            p.icon(c, 17.0 * gel.scale, self.icon, color);
        }
        for (g, glyph, t) in &faces {
            let k = ((t - 0.35) / 0.5).clamp(0.0, 1.0);
            let color = Color::white(k);
            let size = 15.0 * g.scale * (0.6 + 0.4 * k);
            match glyph {
                Glyph::Icon(icon) => p.icon(g.rect.center(), size, *icon, color),
                Glyph::Reload => draw_reload(&mut p, g.rect.center(), size, color),
            }
        }
        clicked
    }
}

/// Draws a reload arrow — a clockwise arc with an arrowhead at its end —
/// in the style of the built-in icon set, which has no reload glyph.
fn draw_reload(p: &mut Painter, center: Vec2, size: f32, color: Color) {
    let radius = size * 0.36;
    let width = (size * 0.08).max(1.0);
    // The empty part of the ring sits across the top.
    let gap = 1.15;
    let start = -std::f32::consts::FRAC_PI_2 + gap * 0.5;
    let sweep = std::f32::consts::TAU - gap;
    p.arc(center, radius, width, start, sweep, color, color);
    // The arrowhead sits at the end of the sweep, pointing along it.
    let end = start + sweep;
    let tip = vec2(center.x + radius * end.cos(), center.y + radius * end.sin());
    let tangent = vec2(-end.sin(), end.cos());
    let back = vec2(-tangent.x, -tangent.y);
    let head = size * 0.22;
    let spread = 0.6;
    let rotate = |v: Vec2, a: f32| vec2(v.x * a.cos() - v.y * a.sin(), v.x * a.sin() + v.y * a.cos());
    p.line(tip, tip + rotate(back, spread) * head, width, color);
    p.line(tip, tip + rotate(back, -spread) * head, width, color);
}
