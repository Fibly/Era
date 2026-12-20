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

/// Some Windows drivers initialize Direct3D synchronously inside Vulkan
/// swapchain creation. Overlap this work with adapter and pipeline setup
/// only once the native video picture is on screen.
#[derive(Default)]
pub struct PresentationWarmup {
    ready: Option<std::sync::mpsc::Sender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl PresentationWarmup {
    pub fn start(&mut self, hwnd: isize) {
        use windows::Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*};

        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW, WM_CLOSE};

        // Showing and painting the first picture can queue a close before
        // winit regains control. Let winit handle it without loading another driver.
        let mut message = MSG::default();
        let window = HWND(hwnd as *mut _);
        if unsafe { PeekMessageW(&mut message, window, WM_CLOSE, WM_CLOSE, PM_NOREMOVE) }.as_bool()
        {
            return;
        }
        let (ready, handoff) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("era-presentation".into())
            .spawn(move || {
                let mut device = None;
                // Use the default hardware adapter without creating a swapchain
                // or changing the adapter selected by the renderer.
                let result = unsafe {
                    D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_HARDWARE,
                        None,
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        None,
                    )
                };
                if result.is_ok() {
                    // Keep the driver resident until the renderer takes over.
                    // Dropping the sender also cancels this wait on early close.
                    let _ = handoff.recv();
                }
            });
        if let Ok(worker) = worker {
            self.ready = Some(ready);
            self.worker = Some(worker);
        }
    }

    pub fn release(&mut self) {
        self.ready.take();
    }
}

impl Drop for PresentationWarmup {
    fn drop(&mut self) {
        self.release();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
