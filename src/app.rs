//! The rust-glass App: reads shared state, handles shortcuts, and hands the
//! frame to the reusable components in `ui/`. All custom elements live in
//! their own modules; this file only orchestrates.

mod library_jobs;

use crate::player;
use crate::player::transport::{Action, submit};
use crate::settings::GlassSettings;
use crate::state::{MediaKind, PlayerTime, Shared, ToastIcon};
use crate::ui::{empty_state, library_page, pill, quick_menu, seek_preview, settings_window, skip_indicator, subtitles, title_bar, toasts, video_layer, visualizer};
use rust_glass::input::Key;
use rust_glass::prelude::*;
#[cfg(windows)]
use rust_glass::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// How long the controls stay on screen after the pointer stops moving.
const CONTROLS_IDLE: f64 = 3.0;

/// How often the library page re-reads the store snapshot while it is open.
const LIBRARY_REFRESH: f64 = 2.0;

pub struct EraApp {
    shared: Arc<Shared>,
    startup: Option<mpsc::Sender<()>>,
    #[cfg(era_stream_uploads)]
    first_paint: Option<crate::video::first_picture::Opening>,
    #[cfg(era_stream_uploads)]
    presentation: crate::video::first_picture::PresentationWarmup,
    #[cfg(target_os = "linux")]
    software: crate::software::Software,
    video: video_layer::VideoLayer,
    subtitle_ui: subtitles::SubtitleUi,
    preview_ui: seek_preview::PreviewUi,
    skip_indicator: skip_indicator::SkipIndicator,
    pill: pill::PillState,
    settings_open: bool,
    settings_pane: usize,
    sequence_panel: settings_window::SequencePanel,
    preferences: settings_window::Preferences,
    defaults: settings_window::DefaultPlayer,
    metadata_panel: settings_window::MetadataPanel,
    last_move: f64,
    controls_visible: bool,
    settings_seen: u64,
    kind: MediaKind,
    playing: bool,
    time: PlayerTime,
    title: String,
    error: Option<String>,
    pub(crate) visualizer: visualizer::Visualizer,
    toasts: Vec<toasts::Toast>,
    settings: crate::settings::Settings,
    library_ui: library_page::LibraryUi,
    library_view: crate::media_library::LibraryView,
    library_cards: Vec<crate::media_library::ItemCard>,
    library_jobs: library_jobs::LibraryJobs,
    folder_pick:
        Option<(Option<String>, crate::media_library::EntryKind, mpsc::Receiver<Option<std::path::PathBuf>>)>,
}

impl EraApp {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self {
            settings: shared.settings.get(),
            preferences: settings_window::Preferences::new(&shared),
            shared,
            startup: None,
            #[cfg(era_stream_uploads)]
            first_paint: None,
            #[cfg(era_stream_uploads)]
            presentation: Default::default(),
            #[cfg(target_os = "linux")]
            software: Default::default(),
            video: video_layer::VideoLayer::default(),
            subtitle_ui: subtitles::SubtitleUi::default(),
            preview_ui: seek_preview::PreviewUi::default(),
            skip_indicator: skip_indicator::SkipIndicator::default(),
            pill: pill::PillState::default(),
            settings_open: false,
            settings_pane: 0,
            sequence_panel: Default::default(),
            defaults: settings_window::DefaultPlayer::default(),
            metadata_panel: settings_window::MetadataPanel::default(),
            last_move: 0.0,
            controls_visible: true,
            settings_seen: 0,
            kind: MediaKind::Video,
            playing: false,
            time: PlayerTime::default(),
            title: String::new(),
            error: None,
            visualizer: Default::default(),
            toasts: Vec::new(),
            library_ui: library_page::LibraryUi::default(),
            library_view: crate::media_library::LibraryView::default(),
            library_cards: Vec::new(),
            library_jobs: Default::default(),
            folder_pick: None,
        }
    }

    pub fn startup_signal(&mut self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        self.startup = Some(tx);
        rx
    }

    fn release_startup(&mut self) {
        if let Some(ready) = self.startup.take() {
            let _ = ready.send(());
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
        self.open_request(crate::playback::PlayRequest::local(source));
    }

    fn open_request(&self, request: crate::playback::PlayRequest) {
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            if let Err(error) = crate::playback::open_request(&shared, request, None) {
                shared.set_error(Some(error));
            }
        });
    }

    /// Space toggles playback like the native key pump did; the other
    /// shortcuts mirror the old web UI.
    fn handle_media_keys(&mut self, ctx: &mut Context) {
        if ctx.input.take_key(Key::Space) {
            submit(&self.shared, Action::Toggle);
        }
        // Arrow keys seek unless the timeline slider owns them.
        if !self.pill.timeline_focused {
            let left = ctx.input.key(Key::Left);
            let right = ctx.input.key(Key::Right);
            if left || right {
                let delta = if right { 1 } else { -1 };
                if submit(&self.shared, Action::Relative(delta * 5_000_000)) {
                    self.skip_indicator.show_seconds(ctx.time, delta * 5);
                }
            }
        }
        if ctx.input.take_key(Key::Char(',')) {
            if submit(&self.shared, Action::Step(-1)) {
                self.skip_indicator.show_frames(ctx.time, -1);
            }
        }
        if ctx.input.take_key(Key::Char('.')) {
            if submit(&self.shared, Action::Step(1)) {
                self.skip_indicator.show_frames(ctx.time, 1);
            }
        }
        if ctx.input.take_key(Key::Char('n')) {
            player::advance_playlist(self.shared.clone(), 1);
        }
        if ctx.input.take_key(Key::Char('p')) {
            player::advance_playlist(self.shared.clone(), -1);
        }
    }

    /// Update the picture and return its fitted rectangle for subtitles.
    fn draw_backdrop(&mut self, ctx: &mut Context, video_area: Rect, menu_open: bool) -> Rect {
        let fit = self.video.fit(video_area);
        // A pending seek may outlive the drag. It doesn't own the viewport.
        let dragging_control = self.pill.scrub.is_some() || self.pill.volume_active;
        if fit.is_positive() && !menu_open && !dragging_control {
            let controls = pill::rect_for(ctx.screen);
            self.video.zoom.update(ctx, video_area, fit, controls);
        } else {
            self.video.zoom.cancel_pan();
        }
        {
            let empty = self.kind != MediaKind::Audio
                && self.title.is_empty()
                && !self.video.has_picture();
            // Nothing playing: the backdrop matches the title bar instead of
            // pure black, so the chrome reads as one surface.
            let backdrop = if empty {
                if ctx.theme.dark { Color::hex(0x202020) } else { Color::hex(0xF3F3F3) }
            } else {
                Color::BLACK
            };
            let needs_fill = ctx.clear_color != backdrop;
            let mut painter = ctx.background();
            if needs_fill {
                painter.fill(video_area.expand(64.0), 0.0, backdrop);
            }
            self.video.draw(&mut painter, video_area, fit);
        };
        if self.kind == MediaKind::Audio {
            self.visualizer.draw(ctx, video_area);
            return fit;
        }
        if self.video.has_picture() {
            return fit;
        }
        if self.title.is_empty() && !self.settings_open {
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
        #[cfg(era_stream_uploads)]
        {
            drop(self.first_paint.take());
            self.presentation.release();
        }
        // The unpatched developer build has no presentation callback.
        #[cfg(not(any(target_os = "linux", era_stream_uploads)))]
        self.release_startup();
        // Folder enumeration, preview workers and update checks are not
        // needed to decode the first picture or create the window.
        player::spawn_background_pumps(self.shared.clone());
        ctx.theme.dark = true;
        ctx.clear_color = Color::BLACK;
    }

    #[cfg(any(target_os = "linux", era_stream_uploads))]
    fn redraw_complete(&mut self) {
        // Shader warmup and the first compositor resize can take hundreds
        // of milliseconds. Keep the primed picture and audio clock paused
        // through the hidden setup frame and the first visible redraw.
        self.release_startup();
    }

    #[cfg(target_os = "linux")]
    fn window_created(&mut self, window: &Arc<rust_glass::winit::window::Window>) {
        crate::window_frame::attach(window);
    }

    #[cfg(target_os = "linux")]
    fn software_frame(&mut self, target: rust_glass::app::SoftwareTarget<'_>, size: (u32, u32), rgba: &[u8]) -> bool {
        self.software.present(target, size, rgba)
    }

    #[cfg(windows)]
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

    #[cfg(era_stream_uploads)]
    fn initial_picture(&mut self, window: &rust_glass::winit::window::Window) -> bool {
        if self.startup.is_none() || self.shared.current_kind() != MediaKind::Video {
            return true;
        }
        let Some(opening) = self.shared.video.with_first_picture(|picture| {
            crate::video::first_picture::paint(&self.shared, window, picture)
        }) else { return false };
        if opening.is_some() {
            self.presentation.start(self.shared.hwnd() as isize);
        }
        self.first_paint = opening;
        true
    }

    fn file_dropped(&mut self, _ctx: &mut Context, path: &std::path::Path) {
        if crate::formats::is_media_file(path) {
            self.open_media(&path.to_string_lossy());
        }
    }

    fn close_requested(&mut self, _ctx: &mut Context) -> bool {
        // Closing during graphics setup must release the waiting opener
        // without starting the playback clock.
        drop(self.startup.take());
        // If the swapchain is in progress, keep its driver loaded until
        // the graphics worker finishes. Dropping the app releases it.
        #[cfg(era_stream_uploads)]
        drop(self.first_paint.take());
        player::begin_shutdown(&self.shared);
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
        #[cfg(windows)]
        player::sync_window_chrome(&self.shared);

        #[cfg(target_os = "linux")]
        {
            crate::window_frame::resize_edges(ctx);
            if crate::sources::take_keyring_warning() {
                self.shared.toast(ToastIcon::Warning, "Desktop keyring unavailable",
                    Some("New credentials will only last for this session.".into()));
            }
        }

        // Theme follows the glass settings every frame.
        self.sync_settings();
        self.preferences.sync(ctx, &self.shared);
        let glass: GlassSettings = self.settings.glass.clone();
        ctx.theme.dark = glass.dark;
        ctx.theme.accent = crate::settings::control_accent(glass.accent);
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

        self.sequence_panel.sync(&self.shared);
        // A local file can decode before the window exists.
        if let Some((width, height)) = self.shared.pending_fit.lock().ok().and_then(|mut fit| fit.take()) {
            crate::video::window_frame_fit(&self.shared, width, height);
        }
        let browsing = self.shared.library_open.load(Ordering::Acquire);
        if !browsing {
            self.library_ui.release_images(ctx);
            self.video.sync(ctx, &self.shared.video);
        }

        // Snapshot the shared state this frame draws from.
        self.kind = self.shared.current_kind();
        if self.kind == MediaKind::Audio {
            self.video.clear(ctx);
        }
        self.playing = self.shared.playing.load(Ordering::Acquire);
        self.time = self.shared.time.lock().map(|time| *time).unwrap_or_default();
        let source = self.shared.current_source();
        self.title = crate::playback::current_title(&self.shared)
            .unwrap_or_else(|| crate::library::file_name(&source));
        self.error = self.shared.error.lock().ok().and_then(|error| error.clone());
        self.visualizer.sync(
            ctx,
            &self.shared,
            (self.kind == MediaKind::Audio).then_some(source.as_str()),
            self.settings.audio_layout,
            self.playing && !browsing,
        );

        // The library page replaces the player surface entirely: no media
        // shortcuts, no controls, no seek previews while browsing.
        if browsing {
            self.video.zoom.cancel_pan();
            self.refresh_library(ctx);
            let screen = ctx.screen;
            let fullscreen_layout = crate::window_frame::fullscreen_layout();
            let title_h = if fullscreen_layout { 0.0 } else { title_bar::HEIGHT };
            let area = Rect { min: vec2(0.0, title_h), max: vec2(screen.max.x, screen.max.y) };
            title_bar::draw(ctx, screen, &self.shared, &self.title);
            self.draw_error_strip(ctx, screen, title_h);
            toasts::draw(ctx, screen, title_h, &mut self.toasts);
            let mut actions = Vec::new();
            library_page::draw(
                ctx,
                area,
                &self.shared,
                &self.library_view,
                &self.library_cards,
                &mut self.library_ui,
                &mut actions,
            );
            self.handle_library_actions(actions);
            if ctx.input.take_key(Key::Escape) {
                if self.library_ui.source_open() {
                    self.library_ui.close_source();
                } else if self.library_ui.pick_open() {
                    self.library_ui.close_pick();
                } else if self.library_ui.add_open() {
                    self.library_ui.close_add();
                } else if self.library_ui.rename_open() {
                    self.library_ui.close_rename();
                } else {
                    self.shared.set_library_open(false);
                }
            }
            // Thumbnails and progress keep arriving while the page is open.
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        }

        if !self.settings_open {
            self.handle_media_keys(ctx);
        }

        let screen = ctx.screen;
        let fullscreen_layout = crate::window_frame::fullscreen_layout();
        let title_h = if fullscreen_layout { 0.0 } else { title_bar::HEIGHT };
        let video_area = Rect { min: vec2(0.0, title_h), max: vec2(screen.max.x, screen.max.y) };

        self.video.zoom.reset_on_open(self.shared.sequence.generation());
        let menu_open = self.settings_open
            || ctx.popup_open(crate::ui::sequence_settings_id())
            || ctx.popup_open(crate::ui::quick_settings_id())
            || ctx.popup_open(crate::ui::quick_language_id());
        let fit = self.draw_backdrop(ctx, video_area, menu_open);
        let subtitles = if self.kind == MediaKind::Video
            && self.shared.subtitles_enabled.load(Ordering::Acquire)
        {
            self.shared.subtitles.lock().map(|state| state.clone()).unwrap_or_default()
        } else {
            Default::default()
        };
        self.subtitle_ui.draw(ctx, &subtitles, &self.settings.subtitle_style, video_area, fit);
        if self.video.has_picture() && !menu_open {
            let toast_height = self.toasts.len() as f32 * toasts::ROW;
            self.video.zoom.draw_feedback(ctx, video_area, toast_height);
        }
        self.skip_indicator.draw(ctx, video_area);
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
        // Sliding past a parked pointer must not reverse the hide animation.
        let over_pill = pointer.is_some_and(|p| pill::rect_for(ctx.screen).contains(p));
        let sequence_popup = crate::ui::sequence_settings_id();
        let opened = self.shared.sequence.show_controls.swap(false, Ordering::AcqRel);
        if opened {
            self.last_move = ctx.time;
            self.pill.scrub = None;
            self.pill.pending_seek = None;
        }
        if !self.settings_open && self.shared.sequence.active() && ctx.input.take_key(Key::Char('c')) {
            ctx.toggle_popup(sequence_popup);
        }
        let quick_open =
            ctx.popup_open(crate::ui::quick_settings_id()) || ctx.popup_open(crate::ui::quick_language_id());
        let recent = ctx.time - self.last_move < CONTROLS_IDLE;
        let visible = !self.settings_open
            && (ctx.popup_open(sequence_popup)
                || self.pill.wants_visibility(
                    pointer.is_some(),
                    over_pill,
                    quick_open,
                    recent,
                    self.pill.timeline_active(),
                ));
        self.controls_visible = visible;
        // Sample the clock on frames we already draw. Keep the last snapshot
        // during a blocking seek and leave sequence timing to its own player.
        if visible && self.playing && !self.shared.sequence.active()
            && let Ok(runtime) = self.shared.runtime.try_lock()
        {
            self.time.position = runtime.position().as_micros() as f64 / 1_000_000.0;
        }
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

        // Always run both popups, even while closed: the popup widget needs
        // to draw its close animation and reset its state before reopening.
        let mut settings_anchor = self.pill.gear_rect;
        let clear = self.pill.rect.min.y - 8.0;
        settings_anchor.min.y = clear.min(settings_anchor.min.y);
        settings_anchor.max.y = clear.min(settings_anchor.max.y);
        quick_menu::settings_menu(ctx, &self.shared, settings_anchor, &mut self.settings_open);

        let mut sequence_anchor = self.pill.sequence_rect;
        sequence_anchor.min.y = clear.min(sequence_anchor.min.y);
        sequence_anchor.max.y = clear.min(sequence_anchor.max.y);
        self.sequence_panel.quick_sequence(ctx, sequence_anchor, &self.shared);

        let mut language_anchor = self.pill.lang_rect;
        language_anchor.min.y = clear.min(language_anchor.min.y);
        language_anchor.max.y = clear.min(language_anchor.max.y);
        quick_menu::language_menu(ctx, &self.shared, language_anchor);

        let preview = if self.pill.preview_active { self.shared.preview.peek() } else { None };
        self.preview_ui.draw(ctx, self.pill.slider_rect, preview);

        if self.settings_open {
            settings_window::draw(ctx, screen, &self.shared, &mut self.settings_open,
                &mut self.settings_pane, &mut self.sequence_panel, &mut self.preferences, &mut self.defaults,
                &mut self.metadata_panel);
        }

        // Escape closes the settings overlay, then leaves dynamic fullscreen.
        let escape = ctx.input.take_key(Key::Escape);
        if escape && self.settings_open {
            self.settings_open = false;
        } else if escape {
            player::exit_fullscreen(&self.shared);
        }

        if !self.settings_open || self.settings_pane != settings_window::DEFAULT_PLAYER {
            self.defaults.leave();
        }

        // Keep frames coming while the controls can hide on their own.
        if self.controls_visible && !self.playing && recent {
            let since_move = ctx.time - self.last_move;
            let remaining = (CONTROLS_IDLE - since_move).max(0.05);
            ctx.request_repaint_after(Duration::from_secs_f64(remaining));
        }
        if self.skip_indicator.active(ctx.time) {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}

impl EraApp {
    /// Re-snapshots the library store when it changed or on a slow timer, so
    /// "Continue watching" keeps up with progress recorded during playback.
    fn refresh_library(&mut self, ctx: &mut Context) {
        self.library_jobs.refresh(
            &self.shared, ctx, &mut self.library_ui, &mut self.library_view, &mut self.library_cards,
        );
        if let Some((series, kind, receiver)) = &self.folder_pick {
            match receiver.try_recv() {
                Ok(Some(path)) => {
                    let path = path.to_string_lossy().into_owned();
                    let context = series.clone();
                    let kind = *kind;
                    self.folder_pick = None;
                    // The parent folder usually names the series — unless it
                    // is a generic bucket like "Shows & movies". A folder
                    // whose inferred name matches a registered series joins
                    // that series.
                    let suggested = crate::media_library::infer_series_name(&path);
                    let series =
                        context.or_else(|| self.library_view.series_id_by_name(&suggested));
                    self.library_ui.begin_add(path, series, suggested, kind);
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => self.folder_pick = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn handle_library_actions(&mut self, actions: Vec<library_page::Action>) {
        for action in actions {
            match action {
                library_page::Action::Play(path) => {
                    self.shared.set_library_open(false);
                    self.open_media(&path);
                }
                library_page::Action::PickSeasonFolder { series } => {
                    let (sender, receiver) = mpsc::channel();
                    self.folder_pick = Some((
                        series.clone(),
                        crate::media_library::EntryKind::Season,
                        receiver,
                    ));
                    let shared = self.shared.clone();
                    std::thread::spawn(move || {
                        let dialog = rfd::FileDialog::new().set_title("Choose a season folder");
                        let picked = crate::dialogs::pick_folder(dialog);
                        let _ = sender.send(picked);
                        shared.wake();
                    });
                }
                library_page::Action::PickMovieFile { series } => {
                    let (sender, receiver) = mpsc::channel();
                    self.folder_pick = Some((
                        series.clone(),
                        crate::media_library::EntryKind::Movie,
                        receiver,
                    ));
                    let shared = self.shared.clone();
                    std::thread::spawn(move || {
                        let dialog = player::media_file_dialog("Choose a movie");
                        let picked = crate::dialogs::pick_file(dialog);
                        let _ = sender.send(picked);
                        shared.wake();
                    });
                }
                library_page::Action::Add { series, new_name, kind, path } => {
                    self.library_jobs.submit(&self.shared, move |shared| {
                        let target = match series {
                            Some(id) => crate::media_library::SeriesTarget::Existing(id),
                            None => crate::media_library::SeriesTarget::New(new_name),
                        };
                        match shared.library.add_folder(&target, kind, &path) {
                            Ok(()) => shared
                                .notify("Added to library", Some(crate::library::file_name(&path))),
                            Err(error) => shared.toast(
                                ToastIcon::Warning,
                                "Could not add to the library",
                                Some(error),
                            ),
                        }
                    });
                    self.library_ui.close_add();
                }
                library_page::Action::CancelAdd => self.library_ui.close_add(),
                library_page::Action::RenameSeries { id, name } => {
                    self.library_jobs.submit(&self.shared, move |shared| {
                        shared.library.rename_series(&id, &name);
                    });
                    self.library_ui.close_rename();
                }
                library_page::Action::CancelRename => self.library_ui.close_rename(),
                library_page::Action::AddSource => {
                    self.library_ui.begin_source_add();
                }
                library_page::Action::EditSource(id) => {
                    if let Some(source) = self.shared.sources.get(&id) {
                        self.library_ui.begin_source_edit(&source);
                    }
                }
                library_page::Action::RemoveSource(id) => {
                    if let Some(source) = self.shared.sources.remove(&id) {
                        self.shared.jellyfin.forget(&id);
                        self.shared.notify("Source removed", Some(source.name));
                    }
                }
                library_page::Action::RefreshSource(id) => {
                    if let Some(source) = self.shared.sources.get(&id) {
                        if source.is_jellyfin() {
                            self.shared.jellyfin.refresh(&source);
                        } else {
                            self.shared.notify("Stream ready", Some(source.name));
                        }
                    }
                }
                library_page::Action::PlayCustom { source, title } => {
                    self.shared.set_library_open(false);
                    self.open_request(crate::playback::PlayRequest::custom(&source, &title));
                }
                library_page::Action::PlayJellyfin { source, item_id, title } => {
                    self.shared.set_library_open(false);
                    self.open_request(crate::playback::PlayRequest::jellyfin(
                        &source, &item_id, &title,
                    ));
                }
                library_page::Action::MarkJellyfinPlayed { source, item_id } => {
                    self.library_jobs.submit(&self.shared, move |shared| {
                        shared.jellyfin.mark_played(&source, &item_id);
                        shared.notify("Marked as played", None);
                    });
                }
                library_page::Action::MarkJellyfinUnplayed { source, item_id } => {
                    self.library_jobs.submit(&self.shared, move |shared| {
                        shared.jellyfin.mark_unplayed(&source, &item_id);
                        shared.notify("Marked as unplayed", None);
                    });
                }
                library_page::Action::RemoveSeries(id) => {
                    self.library_jobs.submit(&self.shared, move |shared| {
                        shared.library.remove_series(&id);
                        shared.notify("Series removed", None);
                    });
                }
                library_page::Action::RemoveEntry { series, entry } => {
                    self.library_jobs.submit(&self.shared, move |shared| {
                        shared.library.remove_entry(&series, &entry);
                        shared.notify("Folder removed", None);
                    });
                }
                library_page::Action::RefreshEntry { series, entry } => {
                    self.library_jobs.submit(&self.shared, move |shared| {
                        match shared.library.refresh_entry(&series, &entry) {
                            Ok(true) => shared.notify("Folder refreshed", None),
                            Ok(false) => shared.notify("Folder already up to date", None),
                            Err(error) => shared.toast(
                                ToastIcon::Warning,
                                "Could not refresh folder",
                                Some(error),
                            ),
                        }
                    });
                }
                library_page::Action::ReorderEntries { series, order } => {
                    self.library_jobs.submit(&self.shared, move |shared| {
                        shared.library.reorder_entries(&series, &order);
                    });
                }
            }
        }
    }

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

#[cfg(test)]
mod tests;
