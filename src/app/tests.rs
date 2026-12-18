use super::*;
use std::time::Instant;

#[test]
#[ignore = "Set ERA_BENCH_VIDEO to a short local video and run in a fresh process"]
fn measure_first_picture() {
    let path = std::env::var("ERA_BENCH_VIDEO").expect("Provide a local test video");
    assert!(std::path::Path::new(&path).is_file());
    let shared = Arc::new(Shared::new(None));
    player::spawn_pumps(shared.clone());
    crate::video::spawn_convert_thread(shared.clone());
    let start = Instant::now();
    player::open_source(&shared, &path).unwrap();
    let load = start.elapsed();
    while shared.video.take().0.is_none() {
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
    player::spawn_pumps(shared.clone());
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
    player::spawn_pumps(shared.clone());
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
    while shared.video.take().0.is_none() {
        assert!(start.elapsed() < Duration::from_secs(10), "No first frame");
        std::thread::sleep(Duration::from_millis(1));
    }
    let first = start.elapsed();
    open.join().unwrap();
    player::shutdown(&shared);
    eprintln!("window ready to first RGBA {first:?}");
}
