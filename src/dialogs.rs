//! Open native pickers on the caller's worker thread.
use rfd::FileDialog;
use std::path::PathBuf;

fn choose(dialog: FileDialog, pick: fn(FileDialog) -> Option<PathBuf>) -> Option<PathBuf> {
    // The portal needs the actual parent to keep the picker above floating
    // windows. rfd only stores raw handles. Keep the window alive through
    // the synchronous call, including Wayland surface export and cleanup.
    #[cfg(target_os = "linux")]
    let parent = crate::window_frame::window()?;
    #[cfg(target_os = "linux")]
    let dialog = dialog.set_parent(parent.as_ref());
    pick(dialog)
}

pub fn pick_file(dialog: FileDialog) -> Option<PathBuf> {
    choose(dialog, FileDialog::pick_file)
}

pub fn pick_folder(dialog: FileDialog) -> Option<PathBuf> {
    choose(dialog, FileDialog::pick_folder)
}
