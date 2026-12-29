//! Time complete player frames, including the upload and GPU completion.
//! The decoded picture is prepared outside the timer. No vsync or window.
use super::*;
use crate::state::VideoFrame;

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const BYTES: usize = (WIDTH * HEIGHT * 4) as usize;

/// A moving, opaque image with gradients and high-frequency detail.
fn pattern() -> Vec<u8> {
    let mut pixels = Vec::with_capacity(BYTES + 256 * 4);
    for i in 0..WIDTH * HEIGHT + 256 {
        let (x, y) = (i % WIDTH, i / WIDTH);
        pixels.extend_from_slice(&[x as u8, y as u8, (x ^ y) as u8, 255]);
    }
    pixels
}

#[cfg(any(target_os = "linux", era_stream_uploads))]
#[test]
#[ignore = "needs a graphics adapter"]
fn startup_waits_for_redraw_and_cancels_on_early_close() {
    use std::sync::mpsc::TryRecvError;

    let mut head = Headless::new(760, 520, 1.0).unwrap();
    for close_early in [false, true] {
        let shared = Arc::new(Shared::new(None));
        let mut app = EraApp::new(shared.clone());
        let ready = app.startup_signal();
        app.setup(&mut head.ctx);
        assert_eq!(ready.try_recv(), Err(TryRecvError::Empty));
        if !close_early {
            head.step(&mut app, 0.016, &[]);
            assert_eq!(ready.try_recv(), Ok(()));
            assert_eq!(ready.try_recv(), Err(TryRecvError::Disconnected));
        }
        assert!(app.close_requested(&mut head.ctx));
        assert_eq!(ready.try_recv(), Err(TryRecvError::Disconnected));
        player::finish_shutdown(&shared);
    }
}

#[test]
#[ignore = "Run in release mode on a Vulkan adapter"]
fn measure_1080p_render() {
    let scene = std::env::var("ERA_BENCH_SCENE").unwrap_or_else(|_| "native".into());
    let (w, h) = match scene.as_str() {
        "native" | "subtitles" | "controls" => (WIDTH, HEIGHT),
        "scaled" => (1280, 720),
        "window" => (1280, 800),
        _ => panic!("Unknown scene {scene}"),
    };
    let count = std::env::var("ERA_BENCH_FRAMES").map_or(50, |s| s.parse::<usize>().unwrap());
    assert!(count > 0);
    let shared = Arc::new(Shared::new(None));
    shared.playing.store(true, Ordering::Release);
    *shared.source.lock().unwrap() = "Video.mp4".into();
    shared.time.lock().unwrap().duration = 120.0;
    if scene == "subtitles" {
        shared.subtitles_enabled.store(true, Ordering::Release);
        shared.subtitles.lock().unwrap().active = Some(Arc::new(
            media_playback_engine::events::SubtitleCue::text(
                0, 120_000_000, "The quick brown fox jumps over the lazy dog.",
            ),
        ));
    }
    let mut app = EraApp::new(shared.clone());
    let mut head = Headless::new(w, h, 1.0).unwrap();
    head.ctx.clear_color = Color::BLACK;
    crate::window_frame::set_fullscreen_layout(scene != "window");
    let pixels = pattern();
    let mut elapsed = Vec::with_capacity(count);
    for i in 0..10 + count {
        let offset = (i % 256) * 4;
        let mut rgba = shared.video.take_pixels().unwrap_or_else(|| vec![0; BYTES]);
        rgba.copy_from_slice(&pixels[offset..offset + BYTES]);
        let events = [Event::PointerMoved(vec2(60.0 + (i % 100) as f32, 60.0))];
        let input = if scene == "controls" {
            &events[..]
        } else {
            &[]
        };
        let start = Instant::now();
        shared.video.push(
            VideoFrame {
                width: WIDTH,
                height: HEIGHT,
                rgba,
            },
            &|| {},
        );
        head.step(&mut app, 1.0 / 60.0, input);
        if i >= 10 {
            elapsed.push(start.elapsed());
        }
    }
    assert!(app.video.has_picture());
    assert_eq!(app.controls_visible, scene == "controls");
    elapsed.sort_unstable();
    let ms = |n: usize| elapsed[n].as_secs_f64() * 1000.0;
    eprintln!(
        "{} {scene} {w}x{h}: {count} frames, median {:.3} ms, p95 {:.3} ms",
        head.describe(),
        ms((count - 1) / 2),
        ms((95 * count).div_ceil(100) - 1),
    );
    if let Ok(dir) = std::env::var("ERA_TEST_CAPTURE") {
        std::fs::write(
            std::path::Path::new(&dir).join(format!("{scene}.rgba")),
            head.pixels(),
        )
        .unwrap();
    }
    crate::window_frame::set_fullscreen_layout(false);
    player::shutdown(&shared);
}

/// Measure the UI work done by the player while the playlist popup is open.
/// Use the same title distribution and frame count on both sides of a comparison.
#[test]
#[ignore = "Run in release mode on a Vulkan adapter"]
fn measure_playlist_menu() {
    let count = 10_000;
    let shared = Arc::new(Shared::new(None));
    let folder = std::env::temp_dir().join(format!("era-bench-playlist-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let path = |i| {
        folder.join(format!(
            "A long television series - Episode {i} - Title.mkv"
        ))
    };
    for i in 0..count {
        std::fs::File::create_new(path(i)).unwrap();
    }
    let source = path(0).to_string_lossy().into_owned();
    *shared.source.lock().unwrap() = source.clone();
    let mut playlist = crate::library::Playlist::default();
    playlist.focus(&source);
    std::fs::remove_dir_all(folder).unwrap();
    assert!(playlist.at(count - 1).is_some());
    *shared.playlist.lock().unwrap() = playlist;
    let mut app = EraApp::new(shared.clone());
    let mut head = Headless::new(1280, 800, 1.0).unwrap();
    let id = crate::ui::quick_settings_id();
    let mut ui_ms = Vec::new();
    let mut frame_ms = Vec::new();
    for i in 0..60 {
        if i == 1 {
            head.ctx.set_popup(id, true);
        }
        let start = Instant::now();
        let pos = vec2(900.0 + (i % 10) as f32, 442.0);
        head.step(
            &mut app,
            1.0 / 60.0,
            &[Event::PointerMoved(pos), Event::Scroll(vec2(0.0, -45.0))],
        );
        if i >= 10 {
            frame_ms.push(start.elapsed().as_secs_f32() * 1000.0);
            ui_ms.push(head.info.ui_ms);
            assert!(head.ctx.popup_open(id) && app.controls_visible);
        }
    }
    for (stage, mut results) in [("UI", ui_ms), ("frame", frame_ms)] {
        results.sort_by(f32::total_cmp);
        eprintln!(
            "{count} playlist {stage} median {:.4} ms, p95 {:.4} ms",
            results[24], results[47]
        );
    }
    if let Ok(dir) = std::env::var("ERA_TEST_CAPTURE") {
        std::fs::write(
            std::path::Path::new(&dir).join("playlist.rgba"),
            head.pixels(),
        )
        .unwrap();
    }
    player::shutdown(&shared);
}

#[test]
#[ignore = "Requires a graphics adapter"]
fn native_picture_survives_pause_overlays_transparency_and_clear() {
    let shared = Arc::new(Shared::new(None));
    let mut app = EraApp::new(shared.clone());
    let mut head = Headless::new(640, 360, 1.0).unwrap();
    head.ctx.clear_color = Color::BLACK;
    crate::window_frame::set_fullscreen_layout(true);
    let show = |color: [u8; 4]| {
        shared.video.push(
            VideoFrame {
                width: 640,
                height: 360,
                rgba: color.repeat(640 * 360),
            },
            &|| {},
        );
    };
    for color in [[23, 51, 207, 255], [205, 78, 33, 255]] {
        show(color);
        head.step(&mut app, 0.016, &[]);
        // Native-size opaque output must cover the border, without dithering.
        assert!(head.pixels().as_chunks::<4>().0.iter().all(|p| *p == color));
        head.step(&mut app, 0.016, &[]);
        assert!(head.pixels().as_chunks::<4>().0.iter().all(|p| *p == color));
    }
    // A new image in the UI and a paused frame must still get the right IDs.
    let icon = head.ctx.add_image(1, 1, vec![0xff; 4]);
    head.step(&mut app, 0.016, &[Event::PointerMoved(vec2(35.0, 70.0))]);
    assert!(app.controls_visible);
    let pixels = head.pixels();
    let top = (35 * 640 + 80) * 4;
    for (actual, expected) in pixels[top..top + 4].iter().zip([205, 78, 33, 255]) {
        assert!(actual.abs_diff(expected) <= 1);
    }
    head.ctx.remove_image(icon);
    head.step(&mut app, CONTROLS_IDLE + 1.0, &[Event::PointerLeft]);
    head.settle(&mut app, 1.0);
    show([255, 0, 0, 128]);
    head.step(&mut app, 0.016, &[]);
    let pixels = head.pixels();
    assert_eq!(&pixels[top..top + 4], &[128, 0, 0, 255]);
    show([255, 255, 255, 255]);
    head.step(&mut app, 0.016, &[]);
    shared.video.clear(&|| {});
    head.step(&mut app, 0.016, &[]);
    assert!(!app.video.has_picture());
    assert_ne!(&head.pixels()[top..top + 4], &[255, 255, 255, 255]);
    crate::window_frame::set_fullscreen_layout(false);
    player::shutdown(&shared);
}
