//! Keep a square copy in Era's data directory so moving the original is safe.
use crate::state::{Shared, ToastIcon};
use image::{ImageFormat, RgbaImage, imageops};
use rust_glass::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
#[cfg(windows)]
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::*,
};
#[cfg(windows)]
use windows::core::HSTRING;

const SIZE: u32 = 256;

fn prepare(source: &Path, destination: &Path) -> Result<RgbaImage, String> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 << 20);
    let mut reader = image::ImageReader::open(source).map_err(|e| e.to_string())?;
    reader.limits(limits);
    let image = reader.decode().map_err(|e| e.to_string())?;
    let icon = image
        .resize(SIZE, SIZE, imageops::FilterType::Lanczos3)
        .into_rgba8();
    let mut square = RgbaImage::new(SIZE, SIZE);
    imageops::replace(
        &mut square,
        &icon,
        ((SIZE - icon.width()) / 2).into(),
        ((SIZE - icon.height()) / 2).into(),
    );
    if let Some(dir) = destination.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let temp = destination.with_extension("ico.tmp");
    square
        .save_with_format(&temp, ImageFormat::Ico)
        .map_err(|e| e.to_string())?;
    std::fs::rename(temp, destination).map_err(|e| e.to_string())?;
    Ok(square)
}

type IconResult = Result<RgbaImage, String>;

#[derive(Default)]
pub struct AppIcon {
    path: Option<PathBuf>,
    pending: Option<mpsc::Receiver<Option<IconResult>>>,
    image: Option<ImageId>,
    // Windows returns the old small and large handles. They belong to winit.
    #[cfg(windows)]
    originals: Option<[isize; 2]>,
    #[cfg(windows)]
    owned: Option<isize>,
}

impl AppIcon {
    pub fn new(shared: &Shared) -> Self {
        let path = shared.settings.icon_path();
        let mut icon = Self::default();
        icon.path = path;
        if let Some(path) = icon.path.as_ref().filter(|p| p.is_file()) {
            let (tx, rx) = mpsc::channel();
            let result = image::open(path)
                .map(|im| im.into_rgba8())
                .map_err(|e| e.to_string());
            let _ = tx.send(Some(result));
            icon.pending = Some(rx);
        }
        icon
    }

    pub fn choose(&mut self, shared: &Arc<Shared>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let shared = shared.clone();
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new()
                .set_title("Choose an Era icon")
                .add_filter("Icons and images", &["ico", "png", "jpg", "jpeg", "webp"]);
            let result = crate::dialogs::pick_file(dialog).map(|source| prepare(&source, &path));
            let _ = tx.send(result);
            shared.wake();
        });
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn custom(&self) -> bool {
        self.image.is_some()
    }

    pub fn sync(&mut self, ctx: &mut Context, shared: &Shared) {
        let Some(rx) = &self.pending else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.pending = None;
        let Some(result) = result else { return };
        match result {
            Ok(image) => {
                #[cfg(target_os = "linux")]
                crate::window_frame::icon(image.clone().into_raw(), image.width(), image.height());
                let id = ctx.add_image(image.width(), image.height(), image.into_raw());
                if let Some(old) = self.image.replace(id) {
                    ctx.remove_image(old);
                }
                ctx.set(Id::new("era.custom-icon"), self.image);
                #[cfg(windows)]
                self.install(shared);
            }
            Err(error) => shared.toast(ToastIcon::Warning, "Could not load icon", Some(error)),
        }
        ctx.request_repaint();
    }

    #[cfg(windows)]
    fn install(&mut self, shared: &Shared) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        let hwnd = HWND(shared.hwnd() as *mut _);
        if hwnd.0.is_null() {
            return;
        }
        // Called on the UI thread. A single handle is shared by both sizes.
        unsafe {
            let Ok(icon) = LoadImageW(
                None,
                &HSTRING::from(path.as_os_str()),
                IMAGE_ICON,
                0,
                0,
                LR_LOADFROMFILE,
            ) else {
                shared.toast(
                    ToastIcon::Warning,
                    "Could not update the Windows icon",
                    None,
                );
                return;
            };
            let handle = icon.0 as isize;
            let previous = set_icons(hwnd, [handle; 2]);
            self.originals.get_or_insert(previous);
            self.release();
            self.owned = Some(handle);
        }
    }

    pub fn reset(&mut self, ctx: &mut Context, shared: &Shared) {
        if let Some(path) = &self.path
            && let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            shared.toast(
                ToastIcon::Warning,
                "Could not reset icon",
                Some(error.to_string()),
            );
            return;
        }
        if let Some(old) = self.image.take() {
            ctx.remove_image(old);
        }
        ctx.set(Id::new("era.custom-icon"), self.image);
        #[cfg(target_os = "linux")]
        if let Some(icon) = crate::ui::brand::window_icon() {
            crate::window_frame::icon(icon.rgba, icon.width, icon.height);
        }
        #[cfg(windows)]
        if let Some(originals) = self.originals.take() {
            set_icons(HWND(shared.hwnd() as *mut _), originals);
            self.release();
        }
        ctx.request_repaint();
    }

    #[cfg(windows)]
    fn release(&mut self) {
        if let Some(icon) = self.owned.take() {
            unsafe {
                let _ = DestroyIcon(HICON(icon as *mut _));
            }
        }
    }
}

#[cfg(windows)]
fn set_icons(hwnd: HWND, handles: [isize; 2]) -> [isize; 2] {
    [ICON_SMALL, ICON_BIG].map(|size| unsafe {
        SendMessageW(
            hwnd,
            WM_SETICON,
            WPARAM(size as usize),
            LPARAM(handles[size as usize]),
        )
        .0
    })
}

#[cfg(windows)]
impl Drop for AppIcon {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn custom_icon_is_padded_and_invalid_replacement_keeps_it() {
        let root = std::env::temp_dir().join(format!("era-icon-{}", std::process::id()));
        let dest = root.join("copy.ico");
        let img = prepare(Path::new("icons/Era.png"), &dest).unwrap();
        assert_eq!(img.dimensions(), (SIZE, SIZE));
        assert!(prepare(Path::new("Cargo.toml"), &dest).is_err());
        assert_eq!(image::open(&dest).unwrap().into_rgba8(), img);
        std::fs::remove_file(dest).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
