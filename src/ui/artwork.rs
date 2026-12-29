//! Artwork geometry and overlays shared by cards and hero banners.

mod thumbnails;
pub(crate) use thumbnails::Thumbnails;

use rust_glass::paint::Painter;
use rust_glass::prelude::*;

/// The sub-rectangle of a texture that fills `bounds` without distortion,
/// cropped from the center like CSS `object-fit: cover`.
///
/// The returned rect is a normalized UV window; it is built with
/// `from_min_size` because the `rect()` helper takes x, y, width, height.
pub fn cover_uv(width: u32, height: u32, bounds: Rect) -> Rect {
    let image_aspect = width as f32 / height.max(1) as f32;
    let rect_aspect = bounds.width() / bounds.height().max(1.0);
    if image_aspect > rect_aspect {
        let kept = rect_aspect / image_aspect;
        Rect::from_min_size(vec2((1.0 - kept) * 0.5, 0.0), vec2(kept, 1.0))
    } else {
        let kept = image_aspect / rect_aspect;
        Rect::from_min_size(vec2(0.0, (1.0 - kept) * 0.5), vec2(1.0, kept))
    }
}

/// The watched portion as a strip along the full bottom edge of the art.
/// Nothing is drawn for `fraction` of zero or less.
pub fn progress_strip(p: &mut Painter, art: Rect, fraction: f32, accent: Color) {
    if fraction <= 0.0 {
        return;
    }
    let fraction = fraction.clamp(0.0, 1.0);
    let track = Rect::from_min_size(
        vec2(art.min.x, art.max.y - 4.0),
        vec2(art.width(), 4.0),
    );
    p.fill(track, Corner::Capsule, Color::black(0.55));
    let fill = Rect::from_min_size(track.min, vec2(track.width() * fraction, 4.0));
    p.fill(fill, Corner::Capsule, accent);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::app::{App, FrameInfo};
    use rust_glass::headless::Headless;

    /// Renders a checkerboard through the same image path the hero uses and
    /// measures the on-screen cell size along both axes: a correct cover
    /// fill scales both axes equally, a stretched one does not.
    struct ProbeApp {
        image: Option<ImageId>,
        frames: u32,
    }

    impl App for ProbeApp {

        fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
            // Headless never calls `setup`, so the texture is built here.
            let image = *self.image.get_or_insert_with(|| {
                let (width, height) = (640u32, 360u32);
                let cell = 25u32;
                let mut rgba = vec![0u8; (width * height * 4) as usize];
                for y in 0..height {
                    for x in 0..width {
                        let value =
                            if ((x / cell) + (y / cell)) % 2 == 0 { 255u8 } else { 0u8 };
                        let index = ((y * width + x) * 4) as usize;
                        rgba[index] = value;
                        rgba[index + 1] = value;
                        rgba[index + 2] = value;
                        rgba[index + 3] = 255;
                    }
                }
                ctx.add_image(width, height, rgba)
            });
            eprintln!("update frame {}", self.frames);
            ctx.background().fill(rect(0.0, 0.0, 1000.0, 300.0), 0.0, Color::hex(0x0000FF));
            let layer = ctx.layer(Id::new("cover-probe"), Order::Content);
            let bounds = Rect::from_min_size(vec2(50.0, 50.0), vec2(900.0, 200.0));
            ctx.painter(layer, bounds).image(
                bounds,
                0.0,
                image,
                cover_uv(640, 360, bounds),
                Color::WHITE,
            );
            // The texture uploads land between frames; keep drawing for a
            // few frames so a settled frame shows the checker.
            self.frames += 1;
            if self.frames < 12 {
                ctx.request_repaint();
            }
        }
    }

    /// The average distance between checker transitions along a scanline.
    fn cell_spacing(
        sample: &impl Fn(u32, u32) -> u8,
        fixed: u32,
        from: u32,
        to: u32,
        vertical: bool,
    ) -> f32 {
        let at = |position: u32| {
            if vertical { sample(fixed, position) } else { sample(position, fixed) }
        };
        let mut positions: Vec<f32> = Vec::new();
        let mut previous = at(from);
        for position in from + 1..to {
            let value = at(position);
            if (value > 128) != (previous > 128) {
                positions.push(position as f32);
                previous = value;
            }
        }
        if positions.len() < 2 {
            return 0.0;
        }
        let span = positions.last().unwrap() - positions.first().unwrap();
        span / (positions.len() - 1) as f32
    }

    #[test]
    fn cover_fill_is_never_stretched() {
        let Ok(mut head) = Headless::new(1000, 300, 1.0) else {
            eprintln!("no graphics adapter available; the render probe is skipped");
            return;
        };
        head.set_full_redraw(true);
        let mut app = ProbeApp { image: None, frames: 0 };
        head.settle(&mut app, 1.0);
        let pixels = head.pixels();
        // A 400x300 checker (25px cells) covering a 900x200 rect scales both
        // axes by 2.25, so the on-screen cells must be square (56.25px).
        let stride = (1000u32 * 4) as usize;
        let sample = |x: u32, y: u32| pixels[(y as usize) * stride + (x as usize) * 4];
        let across = cell_spacing(&sample, 150, 50, 950, false);
        let down = cell_spacing(&sample, 500, 50, 250, true);
        eprintln!("across={} down={}", across, down);
        assert!(across > 0.0 && down > 0.0, "the checker did not render");
        assert!(
            (across - down).abs() < 4.0,
            "the cover fill is stretched: cells measure {across}px across but {down}px down"
        );
    }
}
