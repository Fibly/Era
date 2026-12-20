//! Vector glyphs for controls the built-in icon set does not cover, drawn
//! with the painter at a given center and size.

use rust_glass::paint::Painter;
use rust_glass::prelude::*;

/// Fullscreen: four corner brackets pointing outwards.
pub fn fullscreen(p: &mut Painter, center: Vec2, color: Color) {
    let s = 7.0;
    let arm = 4.5;
    let width = 2.0;
    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let corner = center + vec2(sx * s, sy * s);
        p.line(corner, corner + vec2(-sx * arm, 0.0), width, color);
        p.line(corner, corner + vec2(0.0, -sy * arm), width, color);
    }
}

/// Languages / translation: a crossed glyph under a bar next to an "A".
pub fn languages(p: &mut Painter, center: Vec2, color: Color) {
    let c = center + vec2(-4.5, 0.0);
    // Top bar and its tick.
    p.line(c + vec2(-5.0, -5.0), c + vec2(5.0, -5.0), 1.8, color);
    p.line(c + vec2(-1.5, -8.0), c + vec2(-1.5, -5.0), 1.8, color);
    // The crossed strokes beneath it.
    p.line(c + vec2(-3.5, -2.0), c + vec2(1.5, 6.0), 1.8, color);
    p.line(c + vec2(-3.0, 2.0), c + vec2(-5.5, 6.0), 1.8, color);
    p.line(c + vec2(-5.0, 3.5), c + vec2(1.0, 3.5), 1.8, color);
    // The "A" beside it.
    let a = center + vec2(5.0, 1.0);
    p.line(a + vec2(-2.5, 5.0), a + vec2(0.0, -5.0), 1.8, color);
    p.line(a + vec2(0.0, -5.0), a + vec2(2.5, 5.0), 1.8, color);
    p.line(a + vec2(-1.5, 1.5), a + vec2(1.5, 1.5), 1.8, color);
}

/// Two mirrored return arrows.
pub fn repeat(p: &mut Painter, center: Vec2, color: Color) {
    for sign in [-1.0, 1.0] {
        let point = |x: f32, y: f32| center + vec2(x * sign, y * sign);
        let tip = point(5.0, -5.0);
        for (a, b) in [
            (point(-8.0, 1.0), point(-8.0, -3.0)),
            (point(-8.0, -3.0), point(-6.0, -5.0)),
            (point(-6.0, -5.0), tip),
            (point(2.0, -8.0), tip),
            (point(2.0, -2.0), tip),
        ] {
            p.line(a, b, 1.8, color);
        }
    }
}
