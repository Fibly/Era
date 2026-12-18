//! Opt-in Windows integration checks. No access to the user's settings,
//! default file associations or window is needed.
use super::*;
use rust_glass::headless::Headless;
use rust_glass::input::Event;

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
        for (y, pane) in [
            (189.0, 3),
            (232.0, 4),
            (276.0, 5),
        ] {
            let position = vec2(110.0, y) + offset;
            for event in [
                Event::PointerMoved(position),
                Event::PointerDown,
                Event::PointerUp,
            ] {
                head.step(&mut app, 1.0 / 60.0, &[event]);
            }
            head.settle(&mut app, 0.25);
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
