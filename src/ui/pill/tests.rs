use super::*;
use rust_glass::input::Event;

struct Bar {
    ctx: Context,
    shared: Arc<Shared>,
    state: PillState,
    size: Vec2,
    time: f64,
    scale: f32,
}

impl Bar {
    fn new(size: Vec2) -> Self {
        Self {
            ctx: Context::new(),
            shared: Arc::new(Shared::new(None)),
            state: PillState::default(),
            size,
            time: 0.0,
            scale: 1.0,
        }
    }

    fn frame(&mut self, events: &[Event]) {
        self.time += 1.0 / 60.0;
        self.ctx
            .begin_frame(self.size, self.scale, self.time, events);
        let screen = self.ctx.screen;
        draw(
            &mut self.ctx,
            screen,
            &self.shared,
            &mut self.state,
            MediaKind::Video,
            false,
            20.0,
            100.0,
            "Sample video",
            true,
        );
        self.ctx.end_frame();
    }

    fn settle(&mut self) {
        for _ in 0..50 {
            self.frame(&[]);
        }
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        player::shutdown(&self.shared);
    }
}

#[test]
fn volume_animation_keeps_neighbor_buttons_fixed() {
    let mut bar = Bar::new(vec2(760.0, 520.0));
    for size in [vec2(760.0, 520.0), vec2(1280.0, 800.0)] {
        bar.size = size;
        bar.frame(&[Event::PointerLeft]);
        bar.settle();
        let anchor = bar.state.lang_rect;
        let gear = bar.state.gear_rect;
        let speaker = vec2(anchor.min.x - 2.0 * GAP - 18.0, anchor.center().y);
        bar.frame(&[Event::PointerMoved(speaker)]);
        for _ in 0..48 {
            bar.frame(&[]);
            assert!(
                (bar.state.lang_rect.min.x - anchor.min.x).abs() < 0.1,
                "language button moved by {}",
                bar.state.lang_rect.min.x - anchor.min.x
            );
            assert!((bar.state.gear_rect.min.x - gear.min.x).abs() < 0.1);
        }
        assert!(bar.state.volume_hover);
        let track_end = anchor.min.x - GAP;
        bar.frame(&[Event::PointerMoved(vec2(track_end - 0.5, speaker.y))]);
        bar.settle();
        assert!(bar.state.volume_hover);
        bar.frame(&[Event::PointerMoved(vec2(track_end + 2.0, speaker.y))]);
        bar.settle();
        assert!(!bar.state.volume_hover);
    }
}

#[test]
fn speaker_press_survives_expansion_but_focus_loss_cancels_the_click() {
    let mut bar = Bar::new(vec2(760.0, 520.0));
    bar.frame(&[Event::Focus(true)]);
    bar.settle();
    let anchor = bar.state.lang_rect;
    let speaker = vec2(anchor.min.x - 2.0 * GAP - 18.0, anchor.center().y);
    bar.frame(&[Event::PointerMoved(speaker), Event::PointerDown]);
    bar.settle();
    bar.frame(&[Event::PointerUp]);
    assert!(bar.state.muted);
    bar.frame(&[Event::PointerLeft]);
    bar.settle();
    bar.frame(&[Event::PointerMoved(speaker), Event::PointerDown]);
    bar.frame(&[Event::Focus(false)]);
    assert!(bar.state.muted);
}

#[test]
fn volume_drag_can_reverse_and_finish_outside_the_window() {
    let mut bar = Bar::new(vec2(1280.0, 800.0));
    bar.shared.settings.update(|s| s.volume = 0.7);
    bar.frame(&[Event::Focus(true)]);
    bar.settle();
    let anchor = bar.state.lang_rect;
    let speaker = vec2(anchor.min.x - 2.0 * GAP - 18.0, anchor.center().y);
    bar.frame(&[Event::PointerMoved(speaker)]);
    bar.settle();
    let start = vec2(anchor.min.x - GAP - 45.0, speaker.y);
    bar.frame(&[Event::PointerMoved(start), Event::PointerDown]);
    assert!(bar.state.volume_active);
    for delta in [-70.0, 0.0, 30.0, -18.0] {
        bar.frame(&[Event::PointerMoved(start + vec2(delta, 0.0))]);
        let expected = (0.7 + delta / VOLUME_EXPANDED).clamp(0.0, 1.0);
        assert!((bar.state.volume_last - expected).abs() < 0.001);
        assert_eq!(bar.state.muted, expected == 0.0);
        assert_eq!(bar.shared.settings.get().volume, 0.7);
    }
    bar.frame(&[Event::PointerLeft]);
    assert!(
        bar.state
            .wants_visibility(false, false, false, false, false)
    );
    bar.frame(&[Event::Focus(false)]);
    assert!(!bar.state.volume_active);
    assert!(bar.state.volume_drag.is_none());
    assert!((bar.shared.settings.get().volume - 0.5).abs() < 0.001);
}

#[test]
fn menus_and_seeks_keep_the_bar_visible_after_pointer_exit() {
    let state = PillState::default();
    assert!(state.wants_visibility(false, false, true, false, false));
    assert!(state.wants_visibility(false, false, false, false, true));
    assert!(!state.wants_visibility(false, false, false, true, false));
}

#[test]
fn crossing_the_volume_gap_at_fractional_scale_keeps_a_stable_anchor() {
    let mut bar = Bar::new(vec2(761.0, 521.0));
    for scale in [1.25, 1.5, 2.0] {
        bar.scale = scale;
        bar.frame(&[Event::PointerLeft]);
        bar.settle();
        let anchor = bar.state.lang_rect;
        let x = anchor.min.x - GAP;
        let at = |dx| Event::PointerMoved(vec2(x - dx, anchor.center().y));
        for _ in 0..3 {
            bar.frame(&[at(28.0)]);
            for dx in [30.0, 64.0, 97.0, 110.0, 3.0, 1.0] {
                bar.frame(&[at(dx)]);
                assert!(bar.state.volume_hover);
                assert!((bar.state.lang_rect.min.x - anchor.min.x).abs() * scale < 1.01);
            }
            bar.frame(&[at(-3.0)]);
            assert!(!bar.state.volume_hover);
        }
    }
}

#[test]
fn keyboard_toggle_uses_current_menu_state_after_a_pointer_click() {
    use rust_glass::input::Key;
    let mut ctx = Context::new();
    let popup = Id::new("test-popup");
    let mut time = 0.0;
    let mut frame = |events: &[Event]| {
        time += 1.0 / 60.0;
        ctx.begin_frame(vec2(100.0, 100.0), 1.0, time, events);
        let screen = ctx.screen;
        let id = Id::new("test-bar");
        let layer = ctx.layer(id, Order::Bar);
        let mut ui = Ui::new(&mut ctx, layer, id, screen);
        let response = ghost_button::show(&mut ui, Icon::Gear, "Settings");
        toggle_menu_button(&response, &mut ui, popup);
        ctx.end_frame();
        ctx.popup_open(popup)
    };
    frame(&[Event::Focus(true), Event::PointerMoved(vec2(12.0, 12.0))]);
    frame(&[Event::PointerDown]);
    assert!(frame(&[Event::PointerUp]));
    frame(&[Event::Key(Key::Tab)]);
    assert!(!frame(&[Event::Key(Key::Enter)]));
    assert!(frame(&[Event::Key(Key::Enter)]));
}

#[test]
fn a_stationary_press_on_the_muted_track_keeps_the_restore_level() {
    let mut bar = Bar::new(vec2(760.0, 520.0));
    bar.shared.settings.update(|s| s.volume = 0.65);
    bar.state.muted = true;
    bar.frame(&[Event::Focus(true)]);
    bar.settle();
    let anchor = bar.state.lang_rect;
    let speaker = vec2(anchor.min.x - 2.0 * GAP - 18.0, anchor.center().y);
    bar.frame(&[Event::PointerMoved(speaker)]);
    bar.settle();
    bar.frame(&[Event::PointerDown]);
    assert!(bar.state.volume_active);
    bar.frame(&[Event::PointerUp]);
    assert_eq!(bar.shared.settings.get().volume, 0.65);
    assert!(bar.state.muted);
}
