//! The dot-matrix audio visualizer shown while an audio track plays.

use rust_glass::prelude::*;

const WIDTH: f32 = 560.0;
const DOT: f32 = 4.0;
const SPAN: f32 = 26.0;

/// Draws one frame of the visualizer from `levels` into `area`.
pub fn draw(ctx: &mut Context, area: Rect, levels: &[f32; 24]) {
    let layer = ctx.layer(Id::new("visualizer"), Order::Content);
    let count = levels.len() as f32;
    let span = WIDTH.min(area.width() * 0.6);
    let step = (span - DOT) / (count - 1.0).max(1.0);
    let total = DOT + step * (count - 1.0);
    let start_x = area.center().x - total * 0.5;
    let cy = area.center().y;
    let mut painter = ctx.painter(layer, Rect::EVERYTHING);
    for (index, level) in levels.iter().enumerate() {
        let h = DOT + level * SPAN;
        let x = start_x + step * index as f32;
        let r = Rect::from_center_size(vec2(x + DOT * 0.5, cy), vec2(DOT, h));
        painter.fill(r, Corner::Circular(DOT), Color::gray(0.92).alpha(0.9));
    }
}
