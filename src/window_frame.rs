//! Aspect-ratio-locked resize drags, implemented as a Win32 subclass on the
//! player window. Framework-agnostic: it only reshapes the rect the user is
//! dragging so the video area keeps its aspect.

use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{DefSubclassProc, SetWindowSubclass},
        WindowsAndMessaging::{
            GetClientRect, GetWindowRect, IsZoomed, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT,
            HTLEFT, HTTOPLEFT, HTRIGHT, HTTOP, HTTOPRIGHT, WM_NCHITTEST, WM_SIZING,
        },
    },
};

pub const TITLE_BAR_HEIGHT: f64 = 32.0;

/// Width of the invisible resize border of a borderless window.
const RESIZE_BORDER: f64 = 8.0;

const SUBCLASS_ID: usize = 0x4552_4131;
const WMSZ_LEFT: u32 = 1;
const WMSZ_RIGHT: u32 = 2;
const WMSZ_TOP: u32 = 3;
const WMSZ_TOPLEFT: u32 = 4;
const WMSZ_TOPRIGHT: u32 = 5;
const WMSZ_BOTTOM: u32 = 6;

static ASPECT_BITS: AtomicU64 = AtomicU64::new(0);

pub fn set_aspect(aspect: f64) {
    ASPECT_BITS.store(aspect.to_bits(), Ordering::Relaxed);
}

static FULLSCREEN: AtomicBool = AtomicBool::new(false);

/// Fullscreen hides the title bar, so the video takes the whole client area.
pub fn set_fullscreen_layout(fullscreen: bool) {
    FULLSCREEN.store(fullscreen, Ordering::Relaxed);
}

pub fn visible_title_height() -> f64 {
    if FULLSCREEN.load(Ordering::Relaxed) {
        0.0
    } else {
        TITLE_BAR_HEIGHT
    }
}

pub fn fullscreen_layout() -> bool {
    FULLSCREEN.load(Ordering::Relaxed)
}

fn aspect() -> Option<f64> {
    let aspect = f64::from_bits(ASPECT_BITS.load(Ordering::Relaxed));
    (aspect.is_finite() && aspect > 0.0).then_some(aspect)
}

/// Adjusts a window rect being dragged so its video area keeps `aspect`.
/// `chrome_*` is everything that is not video: borders plus the title bar.
fn constrain(rect: &mut RECT, edge: u32, aspect: f64, chrome_w: i32, chrome_h: i32) {
    let content_w = (rect.right - rect.left - chrome_w).max(1);
    let content_h = (rect.bottom - rect.top - chrome_h).max(1);
    let height_for_width = (content_w as f64 / aspect).round() as i32 + chrome_h;
    let width_for_height = (content_h as f64 * aspect).round() as i32 + chrome_w;

    match edge {
        WMSZ_LEFT | WMSZ_RIGHT => rect.bottom = rect.top + height_for_width,
        WMSZ_TOP | WMSZ_BOTTOM => rect.right = rect.left + width_for_height,
        _ => {
            // A corner follows whichever dimension the user dragged further.
            if content_h as f64 > content_w as f64 / aspect {
                if matches!(edge, WMSZ_TOPLEFT | 7) {
                    rect.left = rect.right - width_for_height;
                } else {
                    rect.right = rect.left + width_for_height;
                }
            } else if matches!(edge, WMSZ_TOPLEFT | WMSZ_TOPRIGHT) {
                rect.top = rect.bottom - height_for_width;
            } else {
                rect.bottom = rect.top + height_for_width;
            }
        }
    }
}

unsafe extern "system" fn frame_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    _ref_data: usize,
) -> LRESULT {
    if message == WM_NCHITTEST {
        unsafe {
            // Floating windows get system resize borders; maximized and
            // fullscreen windows do not.
            if !FULLSCREEN.load(Ordering::Relaxed) && !IsZoomed(hwnd).as_bool()
                && let Some(code) = resize_hit(hwnd, lparam)
            {
                return LRESULT(code as isize);
            }
        }
    }
    if message == WM_SIZING {
        unsafe {
            let sizing = &mut *(lparam.0 as *mut RECT);
            if let Some(aspect) = aspect() {
                let mut window = RECT::default();
                let mut client = RECT::default();
                if GetWindowRect(hwnd, &mut window).is_ok() && GetClientRect(hwnd, &mut client).is_ok()
                {
                    let scale = GetDpiForWindow(hwnd) as f64 / 96.0;
                    let title = (visible_title_height() * scale).round() as i32;
                    let chrome_w = (window.right - window.left) - (client.right - client.left);
                    let chrome_h = (window.bottom - window.top) - (client.bottom - client.top) + title;
                    constrain(sizing, wparam.0 as u32, aspect, chrome_w, chrome_h);
                }
            }
            return LRESULT(1);
        }
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Returns the resize hit-test code for the window border the cursor is
/// over, in screen coordinates from `lparam`. `None` when the cursor is not
/// on one of the eight border zones.
unsafe fn resize_hit(hwnd: HWND, lparam: LPARAM) -> Option<u32> {
    let mut window = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut window).ok()?;
        let scale = GetDpiForWindow(hwnd) as f64 / 96.0;
        let border = (RESIZE_BORDER * scale).round() as i32;
        let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        if x < window.left || x >= window.right || y < window.top || y >= window.bottom {
            return None;
        }
        let left = x - window.left < border;
        let right = window.right - x <= border;
        let top = y - window.top < border;
        let bottom = window.bottom - y <= border;
        Some(match (left, right, top, bottom) {
            (true, _, true, _) => HTTOPLEFT,
            (_, true, true, _) => HTTOPRIGHT,
            (true, _, _, true) => HTBOTTOMLEFT,
            (_, true, _, true) => HTBOTTOMRIGHT,
            (true, ..) => HTLEFT,
            (_, true, ..) => HTRIGHT,
            (_, _, true, _) => HTTOP,
            (_, _, _, true) => HTBOTTOM,
            _ => return None,
        })
    }
}

pub fn install_aspect_lock(hwnd: isize) -> Result<(), String> {
    unsafe {
        SetWindowSubclass(HWND(hwnd as *mut _), Some(frame_proc), SUBCLASS_ID, 0)
            .ok()
            .map_err(|error| format!("Could not subclass the player window: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(width: i32, height: i32) -> RECT {
        RECT {
            left: 100,
            top: 100,
            right: 100 + width,
            bottom: 100 + height,
        }
    }

    #[test]
    fn side_edges_derive_height_from_width() {
        let mut dragged = rect(1600, 500);
        constrain(&mut dragged, WMSZ_RIGHT, 16.0 / 9.0, 0, 32);
        assert_eq!(dragged.bottom - dragged.top, 900 + 32);
    }

    #[test]
    fn vertical_edges_derive_width_from_video_height() {
        let mut dragged = rect(500, 932);
        constrain(&mut dragged, WMSZ_BOTTOM, 16.0 / 9.0, 0, 32);
        assert_eq!(dragged.right - dragged.left, 1600);
    }

    #[test]
    fn top_corners_keep_the_bottom_edge_fixed() {
        let mut dragged = rect(1600, 500);
        constrain(&mut dragged, WMSZ_TOPRIGHT, 16.0 / 9.0, 0, 32);
        assert_eq!(dragged.bottom, 600);
        assert_eq!(dragged.bottom - dragged.top, 932);
    }
}
