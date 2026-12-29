//! For a single native-size picture, a CPU Vulkan device would copy the
//! pixels to another CPU buffer and rasterize them back to the desktop.
//! Instead, fill the XRGB window buffer directly. The renderer checks the
//! complete draw list and falls back for any overlays, cropping or scaling.
use rayon::prelude::*;
use rust_glass::{app::SoftwareTarget, winit::window::Window};
use std::{num::NonZeroU32, sync::Arc};

type Surface = softbuffer::Surface<Arc<Window>, Arc<Window>>;

pub struct Software {
    surface: Option<Surface>,
    disabled: bool,
}

impl Default for Software {
    fn default() -> Self {
        Self {
            surface: None,
            disabled: std::env::var_os("ERA_DISABLE_SOFTWARE_PRESENT").is_some(),
        }
    }
}

impl Software {
    pub fn present(&mut self, target: SoftwareTarget<'_>, size: (u32, u32), rgba: &[u8]) -> bool {
        let (width, height) = size;
        let count = width as usize * height as usize;
        if self.disabled || count == 0 || count.checked_mul(4) != Some(rgba.len()) {
            return false;
        }
        match target {
            SoftwareTarget::Xrgb(pixels) => {
                pixels.resize(count, 0);
                write_xrgb(rgba, pixels)
            }
            SoftwareTarget::Window(window) => {
                match self.window_frame(window, width, height, rgba) {
                    Ok(presented) => presented,
                    Err(err) => {
                        eprintln!("Using Vulkan presentation after software output failed: {err}");
                        self.surface = None;
                        self.disabled = true;
                        false
                    }
                }
            }
        }
    }

    fn window_frame(
        &mut self,
        window: &Arc<Window>,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<bool, softbuffer::SoftBufferError> {
        if self.surface.is_none() {
            let context = softbuffer::Context::new(window.clone())?;
            self.surface = Some(Surface::new(&context, window.clone())?);
        }
        let surface = self.surface.as_mut().unwrap();
        surface.resize(
            NonZeroU32::new(width).unwrap(),
            NonZeroU32::new(height).unwrap(),
        )?;
        let mut buffer = surface.buffer_mut()?;
        if !write_xrgb(rgba, &mut buffer) {
            return Ok(false);
        }
        window.pre_present_notify();
        buffer.present()?;
        Ok(true)
    }
}

// Check opacity during the channel reorder. If any pixel has alpha, leave
// the buffer unsubmitted so the regular pipeline can composite it.
fn write_xrgb(src: &[u8], dst: &mut [u32]) -> bool {
    if dst.len().checked_mul(4) != Some(src.len()) {
        return false;
    }
    let convert = |(s, d): (&[u8], &mut [u32])| {
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            // SAFETY: the host supports AVX2. All accesses remain checked.
            return unsafe { pack_avx2(s, d) };
        }
        pack(s, d)
    };
    if dst.len() < 128 * 1024 {
        return convert((src, dst));
    }
    const CHUNK: usize = 16 * 1024;
    src.par_chunks(CHUNK * 4)
        .zip(dst.par_chunks_mut(CHUNK))
        .all(convert)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn pack_avx2(src: &[u8], dst: &mut [u32]) -> bool {
    pack(src, dst)
}

#[inline(always)]
fn pack(src: &[u8], dst: &mut [u32]) -> bool {
    let mut alpha = u32::MAX;
    for (pixel, word) in src.as_chunks::<4>().0.iter().zip(dst) {
        let rgba = u32::from_le_bytes(*pixel);
        alpha &= rgba;
        *word = rgba.swap_bytes() >> 8;
    }
    alpha >> 24 == 255
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_output_checks_opacity_and_packs_every_pixel() {
        for n in [1, 11, 128 * 1024 + 13] {
            let mut rgba = [0x21, 0x43, 0x65, 255].repeat(n);
            let mut output = vec![0u32; n];
            assert!(write_xrgb(&rgba, &mut output));
            assert!(output.iter().all(|&p| p == 0x00214365));
            assert!(pack(&rgba, &mut output));
            assert!(output.iter().all(|&p| p == 0x00214365));
            *rgba.last_mut().unwrap() = 254;
            assert!(!write_xrgb(&rgba, &mut output));
            assert!(!pack(&rgba, &mut output));
            assert!(!write_xrgb(&rgba[1..], &mut output));
        }
    }
}
