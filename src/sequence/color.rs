//! External OCIO configs only. Keep float values (including highlights over
//! one) until after the display transform. The player surface takes RGBA8.
use crate::state::VideoFrame;
use ocio::{Config, CpuProcessor};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub path: PathBuf,
    pub input: String,
    pub display: String,
    pub view: String,
}

pub struct Menu {
    pub spaces: Vec<String>,
    pub displays: Vec<String>,
    pub views: Vec<Vec<String>>,
}

fn read_config(path: &Path) -> Result<Config, String> {
    let yaml = std::fs::read_to_string(path).map_err(|e| format!("Cannot read config. {e}"))?;
    // Reading the user's YAML directly avoids the library's built-in config registry.
    let mut config = Config::create_from_str(&yaml).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        config.set_working_dir(&dir.to_string_lossy());
    }
    Ok(config)
}

impl Profile {
    pub fn menu(&mut self) -> Result<Menu, String> {
        let config = read_config(&self.path)?;
        let spaces: Vec<_> = (0..config.num_color_spaces())
            .map(|i| config.color_space_name_by_index(i).to_owned())
            .collect();
        let displays: Vec<_> = (0..config.num_displays())
            .map(|i| config.display(i))
            .collect();
        let views: Vec<Vec<_>> = displays
            .iter()
            .map(|display| {
                (0..config.num_views(display))
                    .map(|i| config.view(display, i))
                    .collect()
            })
            .collect();
        if spaces.is_empty() || displays.is_empty() || views.iter().any(Vec::is_empty) {
            return Err("Choose a config with color spaces and display views.".into());
        }
        if self.input.is_empty() {
            let linear = config.role_color_space("scene_linear");
            self.input = spaces
                .iter()
                .find(|s| s.eq_ignore_ascii_case(linear))
                .unwrap_or(&spaces[0])
                .clone();
            self.display = config.default_display();
            self.view = config.default_view(&self.display);
        }
        Ok(Menu {
            spaces,
            displays,
            views,
        })
    }

    pub fn processor(&self) -> Result<CpuProcessor, String> {
        read_config(&self.path)?
            .get_display_view_processor(&self.input, &self.display, &self.view)
            .map(|p| p.default_cpu_processor())
            .map_err(|e| e.to_string())
    }
}

fn srgb(v: f32) -> f32 {
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn byte(v: f32) -> u8 {
    (v * 255.0 + 0.5) as u8
}

pub fn decode(path: &Path, processor: Option<&CpuProcessor>) -> Result<VideoFrame, String> {
    let mut reader = image::ImageReader::open(path).map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    // Keep full detail for 4K and 8K review. Refuse larger surfaces
    // before allocating a float buffer or uploading an oversized texture.
    const MAX_DIMENSION: u32 = 8192;
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    reader.limits(limits);
    let image = reader.decode().map_err(|e| e.to_string())?;
    let (width, height) = (image.width(), image.height());
    let exr = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exr"));
    if !exr && processor.is_none() {
        return Ok(VideoFrame {
            width,
            height,
            rgba: image.into_rgba8().into_raw(),
        });
    }
    let mut pixels = image.into_rgba32f().into_raw();
    let mut rgba = vec![0; pixels.len()];
    const BLOCK: usize = 4096 * 4;
    pixels
        .par_chunks_mut(BLOCK)
        .zip(rgba.par_chunks_mut(BLOCK))
        .for_each(|(src, dst)| {
            if let Some(transform) = processor {
                transform.apply_rgba_slice(src);
            }
            for (input, output) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                for channel in 0..3 {
                    let v = input[channel];
                    output[channel] = byte(if processor.is_some() { v } else { srgb(v) });
                }
                output[3] = byte(input[3]);
            }
        });
    Ok(VideoFrame {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_exr_converts_only_rgb() {
        let path = std::env::temp_dir().join(format!("era-linear-{}.exr", std::process::id()));
        image::Rgba32FImage::from_pixel(2, 2, image::Rgba([0.0, 0.18, 2.0, 0.5]))
            .save(&path)
            .unwrap();
        let frame = decode(&path, None).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(&frame.rgba[..4], &[0, 118, 255, 128]);
    }

    #[test]
    fn oversized_surface_is_rejected_before_upload() {
        let path = std::env::temp_dir().join(format!("era-size-{}.png", std::process::id()));
        image::RgbaImage::new(8193, 1).save(&path).unwrap();
        let result = decode(&path, None);
        std::fs::remove_file(path).unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn missing_profile_is_an_error() {
        assert!(Profile::default().processor().is_err());
    }

    #[test]
    #[ignore = "Set ERA_TEST_OCIO to your external config and optionally ERA_TEST_VIEW"]
    fn external_profile() {
        let mut profile = Profile {
            path: std::env::var_os("ERA_TEST_OCIO").unwrap().into(),
            ..Default::default()
        };
        let menu = profile.menu().unwrap();
        if let Ok(view) = std::env::var("ERA_TEST_VIEW") {
            profile.view = view;
        }
        assert!(menu.spaces.contains(&profile.input));
        let mut pixel = [0.18, 0.5, 2.0, 1.0];
        profile.processor().unwrap().apply_rgba(&mut pixel);
        eprintln!("{profile:?} -> {pixel:?}");
        assert!(pixel.iter().all(|c| c.is_finite()));
        if let Ok(rgb) = std::env::var("ERA_EXPECT_RGB") {
            let expected: Vec<f32> = rgb.split(',').map(|v| v.parse().unwrap()).collect();
            assert_eq!(expected.len(), 3);
            for (a, b) in pixel.iter().zip(expected) {
                assert!((a - b).abs() < 0.0001);
            }
        }
    }
}
