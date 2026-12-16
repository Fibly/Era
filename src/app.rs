//! The rust-glass App: reads shared state, handles shortcuts, and hands the
//! frame to the reusable components in `ui/`. All custom elements live in
//! their own modules; this file only orchestrates.

use crate::player;
use crate::settings::GlassSettings;
use crate::state::{MediaKind, PlayerTime, Shared, ToastIcon};
use crate::ui::{empty_state, pill, quick_menu, seek_preview, settings_window, subtitles, title_bar, toasts, video_layer, visualizer};
use rust_glass::input::Key;
use rust_glass::prelude::*;
use rust_glass::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

/// How long the controls stay on screen after the pointer stops moving.
const CONTROLS_IDLE: f64 = 3.0;

pub struct EraApp {
    shared: Arc<Shared>,
    video: video_layer::VideoLayer,
    subtitle_ui: subtitles::SubtitleUi,
    preview_ui: seek_preview::PreviewUi,
    pill: pill::PillState,
    settings_open: bool,
    settings_pane: usize,
    last_move: f64,
    controls_visible: bool,
    settings_seen: u64,
    kind: MediaKind,
    playing: bool,
    time: PlayerTime,
    title: String,
    error: Option<String>,
    cue: Option<crate::state::Cue>,
    levels: [f32; 24],
    toasts: Vec<toasts::Toast>,
    settings: crate::settings::Settings,
}

impl EraApp {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            video: video_layer::VideoLayer::default(),
            subtitle_ui: subtitles::SubtitleUi::default(),
            preview_ui: seek_preview::PreviewUi::default(),
            pill: pill::PillState::default(),
            settings_open: false,
            settings_pane: 0,
            last_move: 0.0,
            controls_visible: true,
            settings_seen: 0,
            kind: MediaKind::Video,
            playing: false,
            time: PlayerTime::default(),
            title: String::new(),
            error: None,
            cue: None,
            levels: [0.0; 24],
            toasts: Vec::new(),
            settings: crate::settings::Settings::default(),
        }
    }

    fn sync_settings(&mut self) {
        let version = self.shared.settings_version.load(Ordering::Acquire);
        if version != self.settings_seen {
            self.settings_seen = version;
            self.settings = self.shared.settings.get();
        }
    }

    fn open_media(&self, source: &str) {
        let shared = self.shared.clone();
        let source = source.to_string();
        std::thread::spawn(move || {
            if let Err(error) = player::open_source(&shared, &source) {
                shared.set_error(Some(error));
            }
        });
    }

    /// Space toggles playback like the native key pump did; the other
    /// shortcuts mirror the old web UI.
    fn handle_media_keys(&mut self, ctx: &mut Context) {
        if ctx.input.take_key(Key::Space) {
            let _ = player::toggle_playback(&self.shared);
        }
        // Arrow keys seek unless the timeline slider owns them.
        if !self.pill.timeline_focused {
            let left = ctx.input.key(Key::Left);
            let right = ctx.input.key(Key::Right);
            if left || right {
                let _ = player::seek_relative(&self.shared, if right { 5_000_000 } else { -5_000_000 }, None);
            }
        }
        if ctx.input.take_key(Key::Char(',')) {
            let _ = player::seek_relative(&self.shared, 0, Some(-1));
        }
        if ctx.input.take_key(Key::Char('.')) {
            let _ = player::seek_relative(&self.shared, 0, Some(1));
        }
        if ctx.input.take_key(Key::Char('n')) {
            player::advance_playlist(self.shared.clone(), 1);
        }
        if ctx.input.take_key(Key::Char('p')) {
            player::advance_playlist(self.shared.clone(), -1);
        }
    }

    /// The picture, the audio visualizer and the empty-state hint. Returns
    /// the video area and the letterboxed fit rect.
    fn draw_backdrop(&mut self, ctx: &mut Context, video_area: Rect) -> Rect {
        let fit;
        {
            let empty = self.kind != MediaKind::Audio
                && self.title.is_empty()
                && !self.video.has_picture();
            let backdrop = if empty && !ctx.theme.dark {
                Color::hex(0xF3F3F3)
            } else {
                Color::BLACK
            };
            let mut painter = ctx.background();
            painter.fill(video_area.expand(64.0), 0.0, backdrop);
            fit = if self.kind == MediaKind::Audio {
                Rect::NOTHING
            } else {
                self.video.draw(&mut painter, video_area)
            };
        };
        if self.kind == MediaKind::Audio {
            visualizer::draw(ctx, video_area, &self.levels);
            return fit;
        }
        if self.video.has_picture() {
            return fit;
        }
        if self.title.is_empty() {
            empty_state::draw(ctx, video_area, &self.shared);
        }
        fit
    }
}

impl App for EraApp {
    fn setup(&mut self, ctx: &mut Context) {
        if let Some(waker) = ctx.waker() {
            self.shared.store_waker(waker);
        }
        ctx.theme.dark = true;
        ctx.clear_color = Color::BLACK;
    }

    fn window_created(&mut self, window: &rust_glass::winit::window::Window) {
        window.set_decorations(false);
        if let Ok(handle) = window.window_handle() {
            if let RawWindowHandle::Win32(win) = handle.as_raw() {
                let hwnd = win.hwnd.get() as isize;
                self.shared.hwnd.store(hwnd as i64, Ordering::Release);
                if let Err(error) = crate::window_frame::install_aspect_lock(hwnd) {
                    eprintln!("{error}");
                }
                player::apply_win11_chrome(&self.shared);
            }
        }
    }

    fn file_dropped(&mut self, _ctx: &mut Context, path: &std::path::Path) {
        if crate::formats::is_media_file(path) {
            self.open_media(&path.to_string_lossy());
        }
    }

    fn close_requested(&mut self, _ctx: &mut Context) -> bool {
        true
    }

    fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
        self.shared.scale_bits.store(
            f64::to_bits(f64::from(ctx.pixels_per_point)),
            Ordering::Release,
        );
        if self.shared.show_request.swap(false, Ordering::Acquire) {
            player::focus_window(&self.shared);
        }
        player::sync_window_chrome(&self.shared);

        // Theme follows the glass settings every frame.
        let glass: GlassSettings = self.settings.glass.clone();
        ctx.theme.dark = glass.dark;
        ctx.theme.glass_tint = glass.glass_tint;
        ctx.theme.reduce_transparency = glass.reduce_transparency;
        ctx.theme.reduce_motion = glass.reduce_motion;
        ctx.theme.increase_contrast = glass.increase_contrast;

        for toast in self.shared.take_toasts() {
            let icon = match toast.icon {
                ToastIcon::Info => Icon::Info,
                ToastIcon::Warning => Icon::Warning,
            };
            let text = match toast.description {
                Some(description) if !description.is_empty() => {
                    format!("{} — {}", toast.title, description)
                }
                _ => toast.title,
            };
            self.toasts.push(toasts::Toast::new(Some(icon), text));
        }

        self.video.sync(ctx, &self.shared.video);

        // Snapshot the shared state this frame draws from.
        self.kind = self.shared.current_kind();
        if self.kind == MediaKind::Audio {
            self.video.clear(ctx);
        }
        self.playing = self.shared.playing.load(Ordering::Acquire);
        self.time = self.shared.time.lock().map(|time| *time).unwrap_or_default();
        let source = self.shared.current_source();
        self.title = crate::library::file_name(&source);
        self.error = self.shared.error.lock().ok().and_then(|error| error.clone());
        self.cue = self.shared.cue.lock().ok().and_then(|cue| cue.clone());
        self.levels = self.shared.levels.lock().map(|levels| *levels).unwrap_or([0.0; 24]);
        self.sync_settings();

        self.handle_media_keys(ctx);

        let screen = ctx.screen;
        let fullscreen_layout = crate::window_frame::fullscreen_layout();
        let title_h = if fullscreen_layout { 0.0 } else { title_bar::HEIGHT };
        let video_area = Rect { min: vec2(0.0, title_h), max: vec2(screen.max.x, screen.max.y) };

        let fit = self.draw_backdrop(ctx, video_area);
        self.subtitle_ui.draw(
            ctx,
            &self.cue,
            &self.settings.subtitle_style,
            self.shared.subtitles_enabled.load(Ordering::Acquire) && self.kind == MediaKind::Video,
            video_area,
            fit,
        );
        if title_h > 0.0 {
            title_bar::draw(ctx, screen, &self.shared, &self.title);
        }
        self.draw_error_strip(ctx, screen, title_h);
        toasts::draw(ctx, screen, title_h, &mut self.toasts);

        // Controls visibility: pointer movement, the pill, or an open menu.
        if ctx.input.delta.length() > 0.5 {
            self.last_move = ctx.time;
        }
        let pointer = ctx.input.pointer;
        let over_pill = pointer.is_some_and(|p| self.pill.rect.contains(p));
        let quick_open =
            ctx.popup_open(crate::ui::quick_settings_id()) || ctx.popup_open(crate::ui::quick_language_id());
        let recent = ctx.time - self.last_move < CONTROLS_IDLE;
        let visible = self.pill.wants_visibility(
            pointer.is_some(),
            over_pill,
            quick_open,
            recent,
            self.pill.scrub.is_some(),
        );
        self.controls_visible = visible;
        pill::draw(
            ctx,
            screen,
            &self.shared,
            &mut self.pill,
            self.kind,
            self.playing,
            self.time.position,
            self.time.duration,
            &self.title,
            visible,
        );

        if ctx.popup_open(crate::ui::quick_settings_id()) {
            // Anchor just above the pill so the popup never covers it.
            let mut anchor = self.pill.gear_rect;
            let clear = self.pill.rect.min.y - 8.0;
            anchor.min.y = clear.min(anchor.min.y);
            anchor.max.y = clear.min(anchor.max.y);
            quick_menu::settings_menu(ctx, &self.shared, anchor, &mut self.settings_open);
        }
        if ctx.popup_open(crate::ui::quick_language_id()) {
            let mut anchor = self.pill.lang_rect;
            let clear = self.pill.rect.min.y - 8.0;
            anchor.min.y = clear.min(anchor.min.y);
            anchor.max.y = clear.min(anchor.max.y);
            quick_menu::language_menu(ctx, &self.shared, anchor);
        }

        if self.pill.preview_active && let Some(frame) = self.shared.preview.peek() {
            self.preview_ui.draw(ctx, self.pill.slider_rect, frame.seconds, &frame);
        }

        if self.settings_open {
            settings_window::draw(ctx, screen, &self.shared, &mut self.settings_open, &mut self.settings_pane);
        }

        // Escape closes the settings overlay, then leaves dynamic fullscreen.
        let escape = ctx.input.take_key(Key::Escape);
        if escape && self.settings_open {
            self.settings_open = false;
        } else if escape {
            player::exit_fullscreen(&self.shared);
        }

        // Keep frames coming while the controls can hide on their own.
        if self.controls_visible && !self.playing {
            let since_move = ctx.time - self.last_move;
            let remaining = (CONTROLS_IDLE - since_move).max(0.05);
            ctx.request_repaint_after(Duration::from_secs_f64(remaining));
        }
        if self.pill.preview_active {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }
}

impl EraApp {
    fn draw_error_strip(&mut self, ctx: &mut Context, screen: Rect, title_h: f32) {
        let Some(error) = self.error.clone() else {
            return;
        };
        let id = Id::new("error-strip");
        let measure = ctx.measure(&error, 13.0, Weight::Medium);
        let width = (screen.width() - 48.0).min(640.0);
        let height = (measure.y + 20.0).max(40.0);
        let rect = Rect::from_center_size(
            vec2(screen.center().x, title_h + 14.0 + height * 0.5),
            vec2(width, height),
        );
        let layer = ctx.layer(id, Order::Bar);
        let mut ui = Ui::new(ctx, layer, id, rect);
        let text_color = Color::hex(0xFFC9C5);
        let layout = ui.layout_text(&error, &TextStyle::new(13.0));
        let mut p = ui.painter();
        p.fill(rect, 10.0, Color::hex(0x5A1E22).alpha(0.92));
        p.stroke(rect, 10.0, 1.0, Color::hex(0xFF6B64).alpha(0.55));
        p.text_centered(rect.shrink2(vec2(40.0, 6.0)), &layout, text_color, 1.0);
        let close_hit = Rect::from_center_size(vec2(rect.max.x - 22.0, rect.center().y), vec2(24.0, 24.0));
        let close = ui.interact(id.with("close"), close_hit, Sense::Click);
        ui.painter().icon(close_hit.center(), 13.0, Icon::Close, text_color);
        if close.clicked {
            self.shared.set_error(None);
        }
    }
}
