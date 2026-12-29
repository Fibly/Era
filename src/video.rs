//! Converts engine video frames into RGBA textures for the rust-glass UI.
//!
//! The engine hands the newest decoded frame to a [`LatestFrameSlot`]; this
//! thread requests owned RGBA pixels from the engine and publishes them to
//! the shared inbox. The UI uploads it as an image texture, so glass controls
//! bend and blur the actual picture behind them.

use crate::state::{Shared, VideoFrame};
#[cfg(target_os = "linux")]
pub use crate::window_frame::window_frame_fit;
use media_playback_engine::renderer::convert::{ChannelOrder, RgbaConfig, RgbaConverter};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
#[cfg(windows)]
use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, IsZoomed, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER},
};

/// Never upload more than this many pixels per row; 4K frames are downscaled
/// before they reach the texture, which the GPU scales back up when drawn.
const MAX_UPLOAD_WIDTH: u32 = 1920;

/// Wakes the conversion thread when the engine produces a frame.
#[derive(Default)]
pub struct FrameWake {
    pending: Mutex<bool>,
    ready: Condvar,
}

impl FrameWake {
    pub fn wake(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        *pending = true;
        self.ready.notify_one();
    }

    fn wait(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        while !*pending {
            pending = self
                .ready
                .wait(pending)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *pending = false;
    }
}

/// Starts the conversion thread.
pub fn spawn_convert_thread(shared: Arc<Shared>) {
    let _ = std::thread::Builder::new()
        .name("era-video-convert".to_string())
        .spawn(move || run(&shared));
}

fn run(shared: &Shared) {
    let mut converter: Option<RgbaConverter> = None;
    let mut last_display = None;
    let mut cleared_for_audio = false;

    loop {
        shared.frame_wake.wait();
        // Let Photon replace the pending frame while the library covers it.
        if shared.library_open.load(std::sync::atomic::Ordering::Acquire) {
            continue;
        }
        // Only the newest frame matters; older ones are dropped.
        let Some(frame) = shared.slot.take() else {
            continue;
        };
        if shared.sequence.active() {
            continue;
        }
        let generation = shared.sequence.generation();
        if shared.current_kind() == crate::state::MediaKind::Audio {
            // Hidden surfaces drop frames, so an audio track never leaves the
            // previous video behind.
            if !cleared_for_audio {
                cleared_for_audio = true;
                shared.video.clear(&|| shared.wake());
            }
            continue;
        }
        cleared_for_audio = false;
        let (num, den) = frame.sample_aspect_ratio;
        let sar = if num > 0 && den > 0 { f64::from(num) / f64::from(den) } else { 1.0 };
        let display_width = (f64::from(frame.width) * sar).round().max(1.0);
        let display_height = f64::from(frame.height).max(1.0);

        let out_width = display_width.min(f64::from(MAX_UPLOAD_WIDTH));
        let out_height = (out_width * display_height / display_width).round().max(1.0);
        let (out_width, out_height) = (out_width as u32, out_height as u32);

        if converter.as_ref().is_none_or(|c| c.size() != (out_width, out_height)) {
            converter = RgbaConverter::new(RgbaConfig {
                width: out_width,
                height: out_height,
                channel_order: ChannelOrder::Rgba,
                ..RgbaConfig::default()
            })
            .ok();
        }
        let Some(converter) = converter.as_mut() else { continue };
        #[cfg(any(target_os = "linux", era_stream_uploads))]
        if let Some(pixels) = shared.video.take_pixels() {
            converter.recycle_buffer(pixels);
        }
        let rgba = match converter.convert_owned(&frame) {
            Ok(rgba) => rgba,
            Err(error) => {
                shared.set_error(Some(format!("Could not convert a video frame: {error}")));
                continue;
            }
        };
        if generation != shared.sequence.generation() || shared.sequence.active() {
            #[cfg(any(target_os = "linux", era_stream_uploads))]
            converter.recycle_buffer(rgba);
            continue;
        }
        let frame = VideoFrame { rgba, width: out_width, height: out_height };
        shared.video.push(frame, &|| shared.wake());

        // The window follows the video's aspect once per size change.
        let size = (display_width, display_height);
        // A sequence may have changed the window while this worker slept.
        let display = (shared.sequence.last_fit(), size);
        if last_display != Some(display) {
            last_display = Some(display);
            if let Ok(mut pending) = shared.pending_fit.lock() {
                *pending = Some(size);
            }
            shared.wake();
        }
    }
}

/// Resizes the window so its video area matches the video's aspect ratio and
/// locks later drags to it.
#[cfg(windows)]
pub fn window_frame_fit(shared: &Shared, width: f64, height: f64) {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return;
    }
    crate::window_frame::set_aspect(width / height);
    let hwnd = shared.hwnd();
    if hwnd == 0 {
        return;
    }
    let hwnd = HWND(hwnd as *mut _);
    unsafe {
        if IsZoomed(hwnd).as_bool() || crate::window_frame::fullscreen_layout() {
            return;
        }
        let mut client = RECT::default();
        let mut window = RECT::default();
        if GetClientRect(hwnd, &mut client).is_err() || GetWindowRect(hwnd, &mut window).is_err() {
            return;
        }
        let scale = crate::state::scale_from_bits(shared.scale_bits.load(std::sync::atomic::Ordering::Relaxed));
        let title = (crate::window_frame::TITLE_BAR_HEIGHT * scale).round();
        let aspect = width / height;
        let current_width = (client.right - client.left) as f64;
        let mut new_width = current_width;
        let mut new_height = (new_width / aspect).round() + title;
        let mut info = windows::Win32::Graphics::Gdi::MONITORINFO {
            cbSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32,
            ..Default::default()
        };
        if windows::Win32::Graphics::Gdi::GetMonitorInfoW(
            windows::Win32::Graphics::Gdi::MonitorFromWindow(hwnd, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST),
            &mut info,
        )
        .as_bool()
        {
            let monitor = info.rcWork;
            let limit_width = f64::from(monitor.right - monitor.left) * 0.95;
            let limit_height = f64::from(monitor.bottom - monitor.top) * 0.9;
            if new_height > limit_height {
                new_height = limit_height;
                new_width = ((new_height - title) * aspect).round();
            }
            if new_width > limit_width {
                new_width = limit_width;
                new_height = (new_width / aspect).round() + title;
            }
        }
        // Convert client size to window size with the current border chrome.
        let chrome_w = (window.right - window.left) - (client.right - client.left);
        let chrome_h = (window.bottom - window.top) - (client.bottom - client.top);
        let window_width = new_width.round() as i32 + chrome_w;
        let window_height = new_height.round() as i32 + chrome_h;
        let _ = SetWindowPos(
            hwnd,
            None,
            window.left,
            window.top,
            window_width.max(1),
            window_height.max(1),
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

#[cfg(era_stream_uploads)]
pub mod first_picture;
