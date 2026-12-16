//! Era's mark, rasterized from the bundled SVG, and the window icon from the
//! bundled PNG.

use rust_glass::prelude::*;
use rust_glass::WindowIcon;
use std::sync::OnceLock;
use zeno::{Fill, Mask, Transform};

const SVG: &str = include_str!("../../icons/Era.svg");
const PNG: &[u8] = include_bytes!("../../icons/Era.png");
const LOGO_HEIGHT: u32 = 384;
/// The original mark is #232323; dark mode uses its inverse.
const MARK: u32 = 0x232323;
const MARK_INVERTED: u32 = 0xFFFFFF - MARK;

struct Texture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

fn texture() -> &'static Texture {
    static TEXTURE: OnceLock<Texture> = OnceLock::new();
    TEXTURE.get_or_init(rasterize)
}

/// Width divided by height of the Era mark.
pub fn aspect() -> f32 {
    let t = texture();
    t.width as f32 / t.height.max(1) as f32
}

/// The Era mark's color for the current appearance: dark in light mode and
/// inverted in dark mode.
pub fn mark_color(dark: bool) -> Color {
    if dark {
        Color::hex(MARK_INVERTED)
    } else {
        Color::hex(MARK)
    }
}

/// The Era mark texture as a white alpha mask; tint it with [`mark_color`].
/// Uploaded once per context.
pub fn logo(ctx: &mut Context) -> ImageId {
    let key = Id::new("era.brand.logo");
    if let Some(image) = ctx.try_get::<ImageId>(key) {
        return image;
    }
    let t = texture();
    let image = ctx.add_image(t.width, t.height, t.rgba.clone());
    ctx.set(key, image);
    image
}

/// The bundled PNG as the window and taskbar icon, scaled to icon sizes.
pub fn window_icon() -> Option<WindowIcon> {
    let decoded = image::load_from_memory_with_format(PNG, image::ImageFormat::Png).ok()?.to_rgba8();
    let (width, height) = decoded.dimensions();
    let target_h = 256;
    if height > target_h {
        let target_w = (width as u64 * target_h as u64 / height.max(1) as u64).max(1) as u32;
        let resized = image::imageops::resize(
            &decoded,
            target_w,
            target_h,
            image::imageops::FilterType::Lanczos3,
        );
        Some(WindowIcon {
            width: target_w,
            height: target_h,
            rgba: resized.into_raw(),
        })
    } else {
        Some(WindowIcon {
            width,
            height,
            rgba: decoded.into_raw(),
        })
    }
}

fn rasterize() -> Texture {
    let Some((view_x, view_y, view_w, view_h)) = view_box() else {
        return Texture { width: 1, height: 1, rgba: vec![0; 4] };
    };
    let height = LOGO_HEIGHT;
    let width = ((height as f32) * view_w / view_h.max(1.0)).round().max(1.0) as u32;
    let transform = Transform::scale(width as f32 / view_w.max(1.0), height as f32 / view_h.max(1.0));
    let mut coverage = vec![0u8; (width * height) as usize];

    if let Some(tag) = element("rect") {
        let num = |name: &str| attr(tag, name).and_then(|v| v.parse::<f32>().ok());
        if let (Some(x), Some(y), Some(w), Some(h)) =
            (num("x"), num("y"), num("width"), num("height"))
        {
            let rx = num("rx").or_else(|| num("ry")).unwrap_or(0.0);
            let ry = num("ry").or_else(|| num("rx")).unwrap_or(rx);
            let d = rounded_rect_path(x - view_x, y - view_y, w, h, rx, ry);
            render(&d, width, height, transform, &mut coverage);
        }
    }
    if let Some(tag) = element("path") {
        if let Some(d) = attr(tag, "d") {
            render(d, width, height, transform, &mut coverage);
        }
    }

    let mut rgba = Vec::with_capacity(coverage.len() * 4);
    for alpha in coverage {
        rgba.extend_from_slice(&[255, 255, 255, alpha]);
    }
    Texture { width, height, rgba }
}

fn render(d: &str, width: u32, height: u32, transform: Transform, out: &mut [u8]) {
    let mut buf = vec![0u8; out.len()];
    Mask::new(d)
        .size(width, height)
        .transform(Some(transform))
        .style(Fill::NonZero)
        .render_into(&mut buf, None);
    for (o, b) in out.iter_mut().zip(&buf) {
        *o = (*o).max(*b);
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) -> String {
    let (x0, x1, x2, x3) = (x, x + rx, x + w - rx, x + w);
    let (y0, y1, y2, y3) = (y, y + ry, y + h - ry, y + h);
    format!(
        "M {x1} {y0} H {x2} A {rx} {ry} 0 0 1 {x3} {y1} V {y2} A {rx} {ry} 0 0 1 {x2} {y3} H {x1} A {rx} {ry} 0 0 1 {x0} {y2} V {y1} A {rx} {ry} 0 0 1 {x1} {y0} Z"
    )
}

fn element(tag: &str) -> Option<&'static str> {
    let open = format!("<{tag}");
    let start = SVG.find(&open)?;
    let end = SVG[start..].find('>')? + start + 1;
    Some(&SVG[start..end])
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let start = tag.find(&key)? + key.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn view_box() -> Option<(f32, f32, f32, f32)> {
    let values: Vec<f32> = attr(SVG, "viewBox")?
        .split_whitespace()
        .filter_map(|part| part.parse().ok())
        .collect();
    match values.as_slice() {
        [x, y, w, h] => Some((*x, *y, *w, *h)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_mark_draws_something() {
        let t = texture();
        let covered = t.rgba.chunks(4).filter(|px| px[3] > 64).count();
        assert!(covered > 1000, "mark is nearly empty ({covered})");
    }
}
