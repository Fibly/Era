//! Era — a glass media player rendered with rust-glass.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio_meter;
#[cfg_attr(target_os = "linux", path = "linux/defaults.rs")]
mod defaults;
mod dialogs;
mod formats;
#[cfg_attr(target_os = "linux", path = "linux/instance.rs")]
mod instance;
mod jellyfin;
mod library;
mod media_library;
mod metadata;
mod ui;
mod playback;
mod player;
mod sequence;
mod settings;
#[cfg(target_os = "linux")]
#[path = "linux/software.rs"]
mod software;
mod sources;
mod state;
mod thumbnail;
#[cfg(windows)]
mod updates;
mod video;
#[cfg_attr(target_os = "linux", path = "linux/window_frame.rs")]
mod window_frame;

use state::Shared;
use std::sync::Arc;

#[cfg(windows)]
fn data_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("APPDATA").map(|base| std::path::PathBuf::from(base).join("studio.moonshift.era"))
}

#[cfg(target_os = "linux")]
fn xdg(variable: &str, fallback: &str) -> Option<std::path::PathBuf> {
    use std::{env, path::PathBuf};
    env::var_os(variable).map(PathBuf::from).filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(PathBuf::from)
            .filter(|p| p.is_absolute()).map(|p| p.join(fallback)))
        .map(|base| base.join("studio.moonshift.era"))
}

#[cfg(target_os = "linux")]
fn data_dir() -> Option<std::path::PathBuf> {
    xdg("XDG_DATA_HOME", ".local/share")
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

fn main() {
    let arg = media_arg(&std::env::args().collect::<Vec<_>>());
    #[cfg(target_os = "linux")]
    let arg = arg.and_then(|path| std::path::absolute(path).ok())
        .map(|path| path.to_string_lossy().into_owned());
    let instance::Launch::Start(event) = instance::launch(arg.as_deref().unwrap_or("")) else {
        return;
    };

    let shared = Arc::new(Shared::new(data_dir()));
    // Subscribe before a fast local file can finish probing.
    player::spawn_media_event_pump(shared.clone());
    video::spawn_convert_thread(shared.clone());
    // Probe alongside graphics startup. Only visual media needs to wait
    // for a surface before starting its playback clock.
    let mut app = app::EraApp::new(shared.clone());
    if let Some(source) = arg {
        let ready = (formats::classify(&source, None) != formats::MediaKind::Audio)
            .then(|| app.startup_signal());
        let worker = shared.clone();
        std::thread::spawn(move || {
            if let Err(error) = player::open_when_ready(&worker, &source, ready) {
                worker.set_error(Some(error));
            }
        });
    }
    if let Some(event) = event {
        *shared.watcher.lock().unwrap() = Some(instance::Watcher::start(event, &shared));
    }

    let options = rust_glass::Options {
        title: "Era".into(),
        size: (1180.0, 760.0),
        min_size: (760.0, 520.0),
        icon: ui::brand::window_icon(),
        ..Default::default()
    };
    // Let media probing and the window thread get a head start on the
    // Windows DLL loader before Vulkan discovers the installed drivers.
    #[cfg(era_stream_uploads)]
    let graphics = rust_glass::app::GraphicsStartup::begin();
    #[cfg(era_stream_uploads)]
    let result = rust_glass::app::run_prepared(options, app, graphics);
    #[cfg(not(era_stream_uploads))]
    let result = rust_glass::run(options, app);
    if let Err(error) = result {
        eprintln!("Era exited with an error: {error}");
        player::finish_shutdown(&shared);
        std::process::exit(1);
    }
    player::finish_shutdown(&shared);
}
