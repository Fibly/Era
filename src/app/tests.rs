//! Opt-in Windows integration checks. No access to the user's settings,
//! default file associations or window is needed.
use super::*;
use rust_glass::headless::Headless;
use rust_glass::input::Event;
use std::time::Instant;

#[test]
#[ignore = "Requires a graphics adapter and a Windows desktop"]
fn picture_zoom_respects_controls_and_file_changes() {
    for (width, height) in [(760, 520), (1280, 800)] {
        let shared = Arc::new(Shared::new(None));
        let mut app = EraApp::new(shared.clone());
        let mut head = Headless::new(width, height, 1.0).unwrap();
        let picture = || crate::state::VideoFrame {
            width: 8,
            height: 4,
            rgba: vec![255; 8 * 4 * 4],
        };
        let wheel = Event::Scroll(vec2(0.0, 56.0));
        shared.video.push(picture(), &|| {});
        let dt = 1.0 / 60.0;
        let center = vec2(width as f32, height as f32) * 0.5;
        head.step(&mut app, dt, &[Event::PointerMoved(center), wheel.clone()]);
        assert!(app.video.zoom.scale() > 1.0);
        head.step(&mut app, dt, &[Event::PointerLeft, Event::Scroll(vec2(0.0, -56.0))]);
        assert_eq!(app.video.zoom.scale(), 1.0);
        head.step(&mut app, dt, &[wheel.clone()]);
        shared.video.push(picture(), &|| {});
        for key in ['+', '=', '+'] {
            head.step(&mut app, dt, &[Event::Key(Key::Char(key))]);
        }
        assert_eq!(app.video.zoom.scale(), 2.0);

        // The native window move loop consumes the release outside rust-glass.
        let caption = vec2(170.0, 16.0);
        head.step(&mut app, dt, &[Event::PointerMoved(caption), Event::PointerDown]);
        head.step(&mut app, dt, &[Event::PointerMoved(center), wheel.clone()]);
        assert!(app.video.zoom.scale() > 2.0);
        head.step(&mut app, dt, &[Event::PointerUp, Event::Scroll(vec2(0.0, -56.0))]);
        assert_eq!(app.video.zoom.scale(), 2.0);

        // A press outside the picture must not suppress subsequent scroll
        // events when another control consumes the button release.
        head.step(&mut app, dt, &[Event::PointerMoved(vec2(26.0, 16.0)), Event::PointerDown]);
        head.step(&mut app, dt, &[Event::PointerMoved(center), wheel.clone()]);
        assert!(app.video.zoom.scale() > 2.0);
        head.step(&mut app, dt, &[Event::Focus(false)]);
        head.step(&mut app, dt, &[Event::Focus(true), Event::Scroll(vec2(0.0, -56.0))]);
        assert_eq!(app.video.zoom.scale(), 2.0);

        let start = center + vec2(15.0, 0.0);
        head.step(&mut app, dt, &[Event::PointerMoved(start), Event::PointerDown]);
        assert_eq!(app.video.zoom.offset(), Vec2::ZERO);
        head.step(&mut app, dt, &[wheel.clone()]);
        assert_eq!(app.video.zoom.scale(), 2.0);
        head.step(&mut app, dt, &[Event::PointerMoved(start + vec2(60.0, -20.0))]);
        let offset = app.video.zoom.offset();
        assert!((offset.x * width as f32 - 60.0).abs() < 0.01);
        assert!(offset.y < 0.0);
        head.step(&mut app, dt, &[Event::PointerMoved(start + vec2(3000.0, 0.0))]);
        assert_eq!(app.video.zoom.offset().x, 0.5);
        head.step(&mut app, dt, &[Event::PointerMoved(start + vec2(2990.0, 0.0)), Event::PointerUp]);
        let released = app.video.zoom.offset();
        assert!(released.x < 0.5);
        head.step(&mut app, dt, &[Event::PointerMoved(center)]);
        assert_eq!(app.video.zoom.offset(), released);
        head.step(&mut app, dt, &[Event::PointerDown, Event::Focus(false)]);
        head.step(&mut app, dt, &[Event::Focus(true), Event::PointerMoved(start)]);
        assert_eq!(app.video.zoom.offset(), released);

        let controls = pill::rect_for(rect(0.0, 0.0, width as f32, height as f32));
        head.step(&mut app, dt, &[Event::PointerMoved(controls.center()), wheel.clone()]);
        assert_eq!(app.video.zoom.scale(), 2.0);
        head.step(&mut app, dt, &[Event::PointerDown]);
        head.step(&mut app, dt, &[Event::PointerMoved(center), Event::PointerUp]);
        assert_eq!(app.video.zoom.offset(), released);
        app.settings_open = true;
        head.step(&mut app, dt, &[Event::PointerMoved(center), wheel, Event::Key(Key::Char('0'))]);
        assert_eq!(app.video.zoom.scale(), 2.0);
        app.settings_open = false;
        head.step(&mut app, dt, &[Event::Key(Key::Char('0'))]);
        assert_eq!(app.video.zoom.scale(), 1.0);
        assert_eq!(app.video.zoom.offset(), Vec2::ZERO);
        head.step(&mut app, dt, &[Event::Key(Key::Char('-'))]);
        assert!(app.video.zoom.scale() < 1.0);
        shared.sequence.stop();
        head.step(&mut app, dt, &[]);
        assert_eq!(app.video.zoom.scale(), 1.0);
        player::shutdown(&shared);
    }
}

#[test]
#[ignore = "Requires a graphics adapter and a Windows desktop"]
fn settings_keyboard_and_toast_lifetime() {
    for (width, height) in [(760, 520), (1280, 800)] {
        let shared = Arc::new(Shared::new(None));
        let mut app = EraApp::new(shared.clone());
        let mut head = Headless::new(width, height, 1.0).unwrap();
        app.settings_open = true;
        app.settings.glass.dark = width == 760;
        head.settle(&mut app, 0.3);
        let offset = vec2(
            (width - 760) as f32 * 0.5,
            if height == 520 { 0.0 } else { 120.0 },
        );
        let click = |head: &mut Headless, app: &mut EraApp, position| {
            for event in [
                Event::PointerMoved(position + offset),
                Event::PointerDown,
                Event::PointerUp,
            ] {
                head.step(app, 1.0 / 60.0, &[event]);
            }
            head.settle(app, 0.25);
        };
        click(&mut head, &mut app, vec2(110.0, 189.0));
        assert_eq!(app.settings_pane, 3);
        click(&mut head, &mut app, vec2(610.0, 248.0));
        if let Ok(dir) = std::env::var("ERA_TEST_CAPTURE") {
            let path = std::path::Path::new(&dir).join(format!("appearance-{width}.rgba"));
            std::fs::write(path, head.pixels()).unwrap();
        }
        click(&mut head, &mut app, vec2(485.0, 338.0));
        assert_eq!(shared.settings.get().audio_layout, crate::settings::AudioLayout::Bars);

        for (y, pane) in [(232.0, 4), (276.0, 5)] {
            click(&mut head, &mut app, vec2(110.0, y));
            assert_eq!(app.settings_pane, pane);
        }
        head.step(&mut app, 1.0 / 60.0, &[Event::Key(Key::Escape)]);
        assert!(!app.settings_open);
        shared.notify("Image loaded", Some("shot.0010.exr".into()));
        head.step(&mut app, 1.0 / 60.0, &[]);
        assert_eq!(app.toasts.len(), 1);
        for _ in 0..185 {
            head.step(&mut app, 1.0 / 60.0, &[]);
        }
        assert!(app.toasts.is_empty());
        player::shutdown(&shared);
    }
}

#[test]
#[ignore = "Set ERA_BENCH_VIDEO to a zero-based local video at least two seconds long"]
fn first_picture_precedes_playback_and_survives_handoff() {
    use crate::state::VideoUpdate;
    use media_playback_engine::engine::PlaybackState;
    let source = std::env::var("ERA_BENCH_VIDEO").unwrap();
    let shared = Arc::new(Shared::new(None));
    player::spawn_media_event_pump(shared.clone());
    // Leave the 250 ms progress worker off to verify the probe itself updates the bar.
    crate::video::spawn_convert_thread(shared.clone());
    let (ready, window) = mpsc::channel();
    let worker = shared.clone();
    let open = std::thread::spawn(move || {
        player::open_when_ready(&worker, &source, Some(window)).unwrap();
    });
    let wait_for_frame = || {
        let start = Instant::now();
        while !matches!(shared.video.take(), Some(VideoUpdate::Show(_))) {
            assert!(start.elapsed() < Duration::from_secs(5), "No video frame");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    wait_for_frame();
    assert!(shared.time.lock().unwrap().duration >= 2.0);
    assert_eq!(
        shared.runtime.lock().unwrap().playback_state(),
        PlaybackState::Paused
    );
    assert!(!shared.playing.load(Ordering::Acquire));
    ready.send(()).unwrap();
    open.join().unwrap();
    wait_for_frame();
    assert_eq!(
        shared.runtime.lock().unwrap().playback_state(),
        PlaybackState::Playing
    );
    player::shutdown(&shared);
}

#[test]
#[ignore = "Set ERA_BENCH_VIDEO to a short local video and run in a fresh process"]
fn measure_first_picture() {
    let path = std::env::var("ERA_BENCH_VIDEO").expect("Provide a local test video");
    assert!(std::path::Path::new(&path).is_file());
    let shared = Arc::new(Shared::new(None));
    player::spawn_media_event_pump(shared.clone());
    player::spawn_background_pumps(shared.clone());
    crate::video::spawn_convert_thread(shared.clone());
    let start = Instant::now();
    player::open_source(&shared, &path).unwrap();
    let load = start.elapsed();
    while !matches!(shared.video.take(), Some(crate::state::VideoUpdate::Show(_))) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "No picture in 10 seconds"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let first = start.elapsed();
    let stop = Instant::now();
    player::shutdown(&shared);
    eprintln!(
        "open {load:?}, first RGBA {first:?}, engine shutdown {:?}",
        stop.elapsed()
    );
}

#[test]
#[ignore = "Set ERA_AUDIO_ONLY_MP4 to an audio-only file with a video container extension"]
fn audio_probe_wins_while_waiting_for_window() {
    let source = std::env::var("ERA_AUDIO_ONLY_MP4").unwrap();
    assert_eq!(crate::formats::classify(&source, None), MediaKind::Video);
    let shared = Arc::new(Shared::new(None));
    player::spawn_media_event_pump(shared.clone());
    player::spawn_background_pumps(shared.clone());
    let (ready, window) = mpsc::channel();
    let worker = shared.clone();
    let open = std::thread::spawn(move || {
        player::open_when_ready(&worker, &source, Some(window)).unwrap();
    });
    let start = Instant::now();
    while shared.current_kind() != MediaKind::Audio {
        assert!(start.elapsed() < Duration::from_secs(5), "No audio probe");
        std::thread::sleep(Duration::from_millis(2));
    }
    ready.send(()).unwrap();
    open.join().unwrap();
    assert_eq!(shared.current_kind(), MediaKind::Audio);
    player::shutdown(&shared);
}

#[test]
#[ignore = "Set ERA_BENCH_VIDEO to a short local video and run in a fresh process"]
fn measure_probed_start() {
    let path = std::env::var("ERA_BENCH_VIDEO").unwrap();
    let shared = Arc::new(Shared::new(None));
    player::spawn_media_event_pump(shared.clone());
    player::spawn_background_pumps(shared.clone());
    crate::video::spawn_convert_thread(shared.clone());
    let (ready, window) = mpsc::channel();
    let worker = shared.clone();
    let source = path.clone();
    let open = std::thread::spawn(move || {
        player::open_when_ready(&worker, &source, Some(window)).unwrap();
    });
    let probe = Instant::now();
    while *shared.probed_source.lock().unwrap() != path {
        assert!(probe.elapsed() < Duration::from_secs(10), "No video probe");
        std::thread::sleep(Duration::from_millis(1));
    }
    let start = Instant::now();
    ready.send(()).unwrap();
    while !matches!(shared.video.take(), Some(crate::state::VideoUpdate::Show(_))) {
        assert!(start.elapsed() < Duration::from_secs(10), "No first frame");
        std::thread::sleep(Duration::from_millis(1));
    }
    let first = start.elapsed();
    open.join().unwrap();
    player::shutdown(&shared);
    eprintln!("window ready to first RGBA {first:?}");
}

#[test]
#[ignore = "Requires a graphics adapter and a Windows desktop"]
fn loop_button_preserves_the_saved_autoplay_preference() {
    for (width, height) in [(760, 520), (1280, 800)] {
        let shared = Arc::new(Shared::new(None));
        *shared.source.lock().unwrap() = "clip.mp4".into();
        let mut app = EraApp::new(shared.clone());
        let mut head = Headless::new(width, height, 1.0).unwrap();
        let x = ((width as f32 - pill::MAX_WIDTH) * 0.5).max(pill::GUTTER) + 164.0;
        let position = vec2(x, height as f32 - 50.0);
        head.step(&mut app, 0.016, &[Event::PointerMoved(position)]);
        head.settle(&mut app, 0.5);
        for enabled in [true, false] {
            for event in [Event::PointerDown, Event::PointerUp] {
                head.step(&mut app, 0.016, &[event]);
            }
            head.settle(&mut app, 0.2);
            assert_eq!(shared.looping.load(Ordering::Acquire), enabled);
            assert!(shared.settings.get().autoplay);
            if enabled && let Ok(dir) = std::env::var("ERA_TEST_CAPTURE") {
                let path = std::path::Path::new(&dir).join(format!("loop-{width}.rgba"));
                std::fs::write(path, head.pixels()).unwrap();
            }
        }
        player::shutdown(&shared);
    }
}

#[test]
#[ignore = "Requires a graphics adapter and a Windows desktop"]
fn hiding_controls_cannot_wake_themselves_under_a_parked_pointer() {
    for (width, height) in [(760, 520), (1280, 800)] {
        let shared = Arc::new(Shared::new(None));
        let mut app = EraApp::new(shared.clone());
        let mut head = Headless::new(width, height, 1.0).unwrap();
        let center = vec2(width as f32 * 0.5, height as f32 - 50.0);
        head.step(&mut app, 0.016, &[Event::PointerMoved(center)]);
        head.settle(&mut app, 0.5);
        assert!(app.controls_visible);
        let speaker = vec2(app.pill.lang_rect.min.x - 38.0, center.y);
        head.step(&mut app, 0.016, &[Event::PointerMoved(speaker)]);
        head.settle(&mut app, 0.5);
        assert!(app.pill.volume_hover);
        if let Ok(dir) = std::env::var("ERA_TEST_CAPTURE") {
            let path = std::path::Path::new(&dir).join(format!("volume-{width}.rgba"));
            std::fs::write(path, head.pixels()).unwrap();
        }
        let below = vec2(center.x, height as f32 - 12.0);
        head.step(&mut app, 0.016, &[Event::PointerMoved(below)]);
        head.step(&mut app, CONTROLS_IDLE + 0.1, &[]);
        for _ in 0..35 {
            head.step(&mut app, 1.0 / 60.0, &[]);
            assert!(!app.controls_visible);
        }
        head.step(&mut app, 0.016, &[Event::PointerMoved(center)]);
        head.settle(&mut app, 0.5);
        assert!(app.controls_visible);
        assert!(!app.pill.volume_hover);
        player::shutdown(&shared);
    }
}

#[cfg(any(target_os = "linux", era_stream_uploads))]
mod render;

#[test]
fn engine_can_restart_without_an_audio_endpoint() {
    // Headless Windows runners often have no default playback device.
    // Exercise real device discovery and the silent FFmpeg fallback too.
    for attempt in 1..=3 {
        eprintln!("Opening media engine {attempt}");
        let mut wiring = player::build_engine();
        eprintln!("Closing media engine {attempt}");
        wiring.runtime.shutdown().unwrap();
    }
}
