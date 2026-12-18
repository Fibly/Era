//! Era — a glass media player rendered with rust-glass.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio_meter;
mod formats;
mod library;
mod media_library;
mod ui;
mod player;
mod settings;
mod state;
mod thumbnail;
mod updates;
mod video;
mod window_frame;

use state::Shared;
use std::sync::Arc;
use windows::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, GetLastError, WAIT_OBJECT_0},
    System::Threading::{
        CreateEventW, SetEvent, WaitForSingleObject, INFINITE,
    },
};

/// Signals a running instance that a media file should open. The running
/// instance watches the `EraOpenMedia` event and reads the path from
/// `era-open-request.txt` in the data directory.
const OPEN_EVENT: &str = "Local\\EraOpenMedia";
const OPEN_REQUEST_FILE: &str = "era-open-request.txt";

fn data_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("APPDATA").map(|base| std::path::PathBuf::from(base).join("studio.moonshift.era"))
}

/// Extracts a playable media path from process arguments. "Open with" and
/// double-click launches pass the file as a command-line argument; flag-like
/// arguments and anything that is not a supported media file are ignored.
fn media_arg(argv: &[String]) -> Option<String> {
    argv.iter()
        .skip(1)
        .map(|arg| arg.trim_matches('"').to_string())
        .find(|candidate| {
            if candidate.starts_with('-') {
                return false;
            }
            let path = std::path::Path::new(candidate);
            path.is_file() && formats::is_media_file(path)
        })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// When Era is already running, hands the media path to that instance and
/// returns `true`. Otherwise returns `false` and this process should start.
fn signal_running_instance(source: &str) -> bool {
    unsafe {
        let Ok(event) = CreateEventW(None, false, false, windows::core::PCWSTR(wide(OPEN_EVENT).as_ptr()))
        else {
            return false;
        };
        // A fresh event means no other instance created it.
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return false;
        }
        if let Some(dir) = data_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join(OPEN_REQUEST_FILE), source);
        }
        let _ = SetEvent(event);
        true
    }
}

/// Watches for open requests from second launches.
fn spawn_open_watcher(shared: Arc<Shared>) {
    std::thread::spawn(move || unsafe {
        let event = CreateEventW(None, false, false, windows::core::PCWSTR(wide(OPEN_EVENT).as_ptr()))
            .unwrap_or_default();
        loop {
            if WaitForSingleObject(event, INFINITE) != WAIT_OBJECT_0 {
                return;
            }
            let Some(path) = data_dir()
                .and_then(|dir| std::fs::read_to_string(dir.join(OPEN_REQUEST_FILE)).ok())
            else {
                continue;
            };
            let path = path.trim().to_string();
            if path.is_empty() {
                // A bare second launch just wants the player in front.
                shared.show_request.store(true, std::sync::atomic::Ordering::Release);
                shared.wake();
                continue;
            }
            let _ = player::open_source(&shared, &path);
        }
    });
}

fn main() {
    let arg = media_arg(&std::env::args().collect::<Vec<_>>());
    if signal_running_instance(arg.as_deref().unwrap_or("")) {
        return;
    }

    let shared = Arc::new(Shared::new(data_dir()));
    // Subscribe before a fast local file can finish probing.
    player::spawn_pumps(shared.clone());
    video::spawn_convert_thread(shared.clone());
    // Probe the initial source while rust-glass creates the renderer. Start
    // its playback clock only when the window can show the first picture.
    let mut app = app::EraApp::new(shared.clone());
    if let Some(source) = arg {
        let ready = app.startup_signal();
        let worker = shared.clone();
        std::thread::spawn(move || {
            if let Err(error) = player::open_when_ready(&worker, &source, Some(ready)) {
                worker.set_error(Some(error));
            }
        });
    }
    spawn_open_watcher(shared.clone());

    let options = rust_glass::Options {
        title: "Era".into(),
        size: (1180.0, 760.0),
        min_size: (760.0, 520.0),
        icon: ui::brand::window_icon(),
        ..Default::default()
    };
    if let Err(error) = rust_glass::run(options, app) {
        eprintln!("Era exited with an error: {error}");
    }
    player::finish_shutdown(&shared);
}
