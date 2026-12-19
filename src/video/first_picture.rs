//! Show the paused first picture while Vulkan prepares its swapchain.
//! The renderer takes over the same pixels when it is ready to play.
use super::{Shared, VideoFrame, window_frame_fit};
use rust_glass::winit::window::Window;
use windows::Win32::{Foundation::HWND, Graphics::Gdi::*};

/// Suppress only the native opening transition. Restore it at GPU handoff.
pub struct Opening(isize);

impl Drop for Opening {
    fn drop(&mut self) {
        transitions(HWND(self.0 as *mut _), false);
    }
}

pub fn paint(shared: &Shared, window: &Window, picture: &VideoFrame) -> Option<Opening> {
    let (width, height) = (picture.width as i32, picture.height as i32);
    let hwnd = HWND(shared.hwnd() as *mut _);
    if hwnd.0.is_null()
        || width <= 0
        || height <= 0
        || (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?
            != picture.rgba.len()
    {
        return None;
    }
    shared.scale_bits.store(
        window.scale_factor().to_bits(),
        std::sync::atomic::Ordering::Release,
    );
    let (w, h) = shared
        .pending_fit
        .lock()
        .ok()?
        .take()
        .unwrap_or((width as f64, height as f64));
    window_frame_fit(shared, w, h);
    let size = window.inner_size();
    let title = (crate::window_frame::TITLE_BAR_HEIGHT * window.scale_factor()).round() as i32;
    // The V4 masks describe top-down RGBA directly, avoiding a full-frame
    // clone and channel swap just for the native blit.
    let info = BITMAPV4HEADER {
        bV4Size: std::mem::size_of::<BITMAPV4HEADER>() as u32,
        bV4Width: width,
        bV4Height: -height,
        bV4Planes: 1,
        bV4BitCount: 32,
        bV4V4Compression: BI_BITFIELDS,
        bV4RedMask: 0xff,
        bV4GreenMask: 0xff00,
        bV4BlueMask: 0xff0000,
        bV4AlphaMask: 0xff000000,
        ..Default::default()
    };
    // StretchDIBits reads the header size to select its bitmap layout.
    // The checked buffer and header stay borrowed until the call returns.
    unsafe {
        let dc = GetDC(hwnd);
        if dc.0.is_null() {
            return None;
        }
        transitions(hwnd, true);
        window.set_visible(true);
        let mode = SetStretchBltMode(dc, HALFTONE);
        let _ = PatBlt(dc, 0, 0, size.width as i32, title, BLACKNESS);
        let lines = StretchDIBits(
            dc,
            0,
            title,
            size.width as i32,
            size.height as i32 - title,
            0,
            0,
            width,
            height,
            Some(picture.rgba.as_ptr().cast()),
            std::ptr::from_ref(&info).cast(),
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        SetStretchBltMode(dc, STRETCH_BLT_MODE(mode));
        ReleaseDC(hwnd, dc);
        if lines <= 0 {
            window.set_visible(false);
            transitions(hwnd, false);
            return None;
        }
    }
    Some(Opening(hwnd.0 as isize))
}

fn transitions(hwnd: HWND, disabled: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
    let disabled = i32::from(disabled);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            std::ptr::from_ref(&disabled).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}
