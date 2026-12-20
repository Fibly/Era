//! The bottom control pill: transport, timeline with hover previews,
//! volume, and the right-hand cluster (tracks, settings, fullscreen), all on
//! one adaptive glass capsule that slides in and out.

use crate::player;
use crate::state::{MediaKind, Shared};
use crate::ui::{format_time, ghost_button};
use rust_glass::prelude::*;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

pub const HEIGHT: f32 = 52.0;
pub const BOTTOM: f32 = 24.0;
pub const GUTTER: f32 = 24.0;
pub const MAX_WIDTH: f32 = 900.0;
pub const PAD: f32 = 8.0;
const GAP: f32 = 10.0;
const TIMELINE_SCALE: f32 = 0.8;
const TIMESTAMP_WIDTH: f32 = 44.0;
const FPS_WIDTH: f32 = 124.0;
const VOLUME_EXPANDED: f32 = 90.0;

/// The pill's per-frame interaction state, owned by the app.
#[derive(Default)]
pub struct PillState {
    pub rect: Rect,
    pub slider_rect: Rect,
    pub gear_rect: Rect,
    pub sequence_rect: Rect,
    pub lang_rect: Rect,
    pub scrub: Option<f32>,
    pub pending_seek: Option<PendingSeek>,
    pub muted: bool,
    pub volume_hover: bool,
    pub volume_active: bool,
    /// The drag's starting value and pointer x, so the volume follows the
    /// pointer's movement instead of the slider's animated geometry.
    pub volume_drag: Option<(f32, f32)>,
    /// The most recent value set by the drag, persisted on release even if
    /// the pointer has already left the window.
    pub volume_last: f32,
    pub timeline_focused: bool,
    /// True while the pointer hovers the timeline, so the seek preview shows.
    pub preview_active: bool,
}

/// A seek started on slider release; keeps the timeline at the requested target
/// until the background seek reports back.
pub struct PendingSeek {
    pub target: f32,
    done: Arc<AtomicBool>,
}

impl PillState {
    /// Interactions keep their controls visible even when the pointer leaves.
    pub fn wants_visibility(&self, pointer_inside: bool, pointer_over: bool, quick_open: bool, recent_move: bool, scrubbing: bool) -> bool {
        quick_open || scrubbing || self.volume_active || (pointer_inside && (recent_move || pointer_over))
    }

    pub fn timeline_active(&self) -> bool {
        self.scrub.is_some() || self.pending_seek.is_some()
    }

    fn displayed_time(&self, position: f64) -> f32 {
        self.scrub
            .or_else(|| self.pending_seek.as_ref().map(|seek| seek.target))
            .unwrap_or(position as f32)
    }
}

/// Computes the pill's rectangle for this frame.
pub fn rect_for(screen: Rect) -> Rect {
    let width = (screen.width() - GUTTER * 2.0).min(MAX_WIDTH).max(320.0);
    Rect::from_min_size(
        vec2((screen.width() - width) * 0.5, screen.max.y - BOTTOM - HEIGHT),
        vec2(width, HEIGHT),
    )
}

/// Draws the pill with slide/fade animation and dispatches to the content
/// for the current media kind. Returns the pill rect actually drawn.
pub fn draw(ctx: &mut Context, screen: Rect, shared: &Arc<Shared>, state: &mut PillState, kind: MediaKind, playing: bool, position: f64, duration: f64, title: &str, visible: bool) {
    // Use one spring for both the glass and its contents.
    if !visible || kind == MediaKind::Image || shared.sequence.active() {
        state.volume_hover = false;
        if state.volume_active {
            state.volume_active = false;
            state.volume_drag = None;
            apply_volume(shared, state, state.volume_last);
        }
    }
    let presence = ctx.animate_bool(Id::new("pill.presence"), visible, Tuning::SMOOTH).clamp(0.0, 1.0);
    let offset = if ctx.theme.reduce_motion { 0.0 } else { (1.0 - presence) * (HEIGHT + 12.0) };
    if (presence <= 0.002 || kind == MediaKind::Image) && state.preview_active {
        state.preview_active = false;
        shared.preview.clear();
    }
    if presence <= 0.002 {
        return;
    }
    let rect = rect_for(screen).translate(vec2(0.0, offset)).snap(ctx.pixels_per_point);
    state.rect = rect;
    let id = Id::new("pill");
    let layer = ctx.layer(id, Order::Bar);
    ctx.interact(id.with("block"), rect, Rect::EVERYTHING, layer, Sense::Hover);
    let mut g = Glass::new(rect, Corner::Capsule, ctx.theme.thick).presence(presence);
    let backdrop = ctx.prepare_glass(id, &mut g, true);
    ctx.painter(layer, Rect::EVERYTHING).glass(&g);

    let mut ui = Ui::new(ctx, layer, id.with("ui"), rect.shrink(PAD));
    ui.surface = backdrop.surface();
    ui.opacity = presence;
    ui.spacing = GAP;
    if kind == MediaKind::Image {
        image_controls(&mut ui, shared, state);
    } else {
        media_controls(&mut ui, shared, state, kind, playing, position, duration, title, visible);
    }
}

fn image_controls(ui: &mut Ui, shared: &Arc<Shared>, state: &mut PillState) {
    let playlist = shared.playlist.lock().map(|p| p.view()).unwrap_or_default();
    let has_source = !playlist.items.is_empty();
    ui.horizontal(|ui| {
        ui.add_enabled(has_source, |ui| {
            if ghost_button::show(ui, Icon::ChevronLeft, "Previous image").clicked() {
                player::advance_playlist(shared.clone(), -1);
            }
        });
        // The title takes all the slack; the cluster on the right is
        // measured from the previous frame so the row ends exactly at the
        // padding.
        let name = playlist
            .items
            .get(playlist.index)
            .map(|item| item.name.clone())
            .unwrap_or_else(|| "Image".to_string());
        let cluster = trailing_width(ui, "pill.image-cluster");
        let title_w = (ui.available_width() - GAP - GAP - cluster).max(60.0);
        let title_rect = ui.allocate(vec2(title_w, 36.0));
        let st = TextStyle::new(13.0).weight(Weight::Medium);
        let name = crate::ui::ellipsize(ui.ctx, &name, &st, title_w - 8.0);
        let layout = ui.layout_text(&name, &st);
        let color = ui.surface.text_color();
        ui.painter().text(
            vec2(title_rect.center().x - layout.size.x * 0.5, title_rect.center().y - layout.size.y * 0.5),
            &layout,
            color,
        );
        store_trailing(ui, "pill.image-cluster", 0.0, |ui| {
            ui.add_enabled(has_source, |ui| {
                if ghost_button::show(ui, Icon::ChevronRight, "Next image").clicked() {
                    player::advance_playlist(shared.clone(), 1);
                }
            });
            settings_button(ui, state);
            fullscreen_button(ui, shared);
        });
    });
}

/// Remembered width of a trailing group, shared by the read and store
/// helpers.
#[derive(Clone, Copy, Default)]
struct TrailingWidth(f32);

/// Returns the width of a trailing group as of the previous frame, so a
/// flexible widget before it can fill the rest exactly. Triggers a relayout
/// on the first frame. Pair with [`store_trailing`].
fn trailing_width(ui: &mut Ui, key: &'static str) -> f32 {
    let id = ui.make_id(key);
    let prev: Option<TrailingWidth> = ui.ctx.try_get(id);
    if prev.is_none() {
        ui.ctx.request_relayout();
    }
    prev.map_or(0.0, |w| w.0)
}

/// Lays out a trailing group of widgets at the current position and stores
/// its width for the next frame.
fn store_trailing(ui: &mut Ui, key: &'static str, animated: f32, content: impl FnOnce(&mut Ui)) {
    let id = ui.make_id(key);
    let (_, rect) = ui.scope_id(id.with("scope"), |ui| {
        ui.horizontal(|ui| content(ui));
    });
    let fixed = rect.width() - animated;
    if let Some(TrailingWidth(previous)) = ui.ctx.try_get(id)
        && (previous - fixed).abs() > 0.5
    {
        ui.ctx.request_relayout();
    }
    ui.ctx.set(id, TrailingWidth(fixed));
}

fn media_controls(
    ui: &mut Ui,
    shared: &Arc<Shared>,
    state: &mut PillState,
    kind: MediaKind,
    playing: bool,
    position: f64,
    duration: f64,
    title: &str,
    visible: bool,
) {
    let sequence = shared.sequence.active();
    let multiframe = shared.sequence.multiframe();
    let fps = sequence.then(|| {
        shared.sequence.rate()
            .map_or_else(|| shared.settings.get().sequence.fps, |rate| rate.fps)
            .clamp(1.0, 240.0)
    });
    let step = fps.map_or(0.1, |fps| 1.0 / fps);
    let end = if sequence { (duration - step).max(0.0) } else { duration };
    let position = if state.pending_seek.is_some() && !sequence {
        shared.time.lock().map(|time| time.position).unwrap_or(position)
    } else {
        position
    };
    let seek_finished = state
        .pending_seek
        .as_ref()
        .is_some_and(|pending| pending.done.load(Ordering::Acquire));
    if seek_finished {
        state.pending_seek = None;
    }
    let shown_position = state.displayed_time(position);
    let has_source = !title.is_empty();
    let mut slider_response = None;
    let fullscreen = kind == MediaKind::Video;
    // Measure only the static controls. The slider and the remaining timeline
    // must use the same spring sample, even when the frame rate changes.
    let expanded = ui.ctx.animate_bool(
        Id::new("volume.expand"),
        state.volume_hover || state.volume_active,
        Tuning::SMOOTH,
    );
    let scale = ui.ctx.pixels_per_point;
    let volume_width = if sequence { 0.0 } else {
        (expanded.clamp(0.0, 1.0) * VOLUME_EXPANDED * scale).round() / scale
    };
    let cluster_key = match (sequence, fullscreen) {
        (true, _) => "pill.sequence-cluster",
        (false, true) => "pill.video-cluster",
        _ => "pill.audio-cluster",
    };

    ui.horizontal(|ui| {
        // Transport.
        ui.add_enabled(has_source, |ui| {
            if ghost_button::show(ui, Icon::Backward, if multiframe { "Previous frame" } else { "Previous file" }).clicked() {
                player::advance_playlist(shared.clone(), -1);
            }
        });
        ui.add_enabled(has_source && (!sequence || multiframe), |ui| {
            let icon = if playing { Icon::Pause } else { Icon::Play };
            if ui.add(Button::icon_only(icon).prominent()).clicked() {
                let _ = player::toggle_playback(shared);
            }
        });
        ui.add_enabled(has_source, |ui| {
            if ghost_button::show(ui, Icon::Forward, if multiframe { "Next frame" } else { "Next file" }).clicked() {
                player::advance_playlist(shared.clone(), 1);
            }
        });

        if !sequence || multiframe {
            let looping = shared.looping.load(Ordering::Acquire);
            let accent = ui.ctx.theme.accent;
            let label = if looping { "Disable loop" } else { "Loop current file" };
            let response = ghost_button::show_custom(ui, label, 36.0, |p, center, color| {
                super::icons::repeat(p, center, if looping { accent } else { color });
            });
            if response.hovered {
                rust_glass::widgets::popup::tooltip(ui.ctx, response.id, response.rect, label);
            }
            if response.clicked() {
                shared.looping.store(!looping, Ordering::Release);
                shared.wake();
            }
        }

        // Everything after the timeline — trailing timestamp, volume, tracks,
        // settings and fullscreen — is one measured cluster, so the timeline
        // spans exactly the rest and nothing overflows the padding, even
        // while the volume slider expands.
        draw_timestamp(ui, f64::from(shown_position), fps);
        let cluster = trailing_width(ui, cluster_key) + volume_width;
        let slider_width = (ui.available_width() - GAP - GAP - cluster).max(40.0);

        ui.add_enabled(has_source && end > 0.0, |ui| {
            let mut value = shown_position;
            let response = ui.add(
                Slider::new(&mut value, 0.0..=(end.max(step) as f32))
                    .width(slider_width)
                    .step(step as f32)
                    .scale(TIMELINE_SCALE),
            );
            if response.changed {
                state.scrub = Some(value);
            }
            state.timeline_focused = response.focused;
            state.slider_rect = response.rect;
            let commit = response.released || (response.changed && !response.held);
            if commit && let Some(target) = state.scrub.take() {
                if sequence {
                    let _ = player::seek_media(shared, target.into());
                    return;
                }
                let done = Arc::new(AtomicBool::new(false));
                state.pending_seek = Some(PendingSeek {
                    target,
                    done: done.clone(),
                });
                let worker = shared.clone();
                std::thread::spawn(move || {
                    if player::seek_media(&worker, f64::from(target)).is_ok()
                        && let Ok(mut time) = worker.time.lock()
                    {
                        time.position = f64::from(target);
                    }
                    done.store(true, Ordering::Release);
                    worker.wake();
                });
            }
            slider_response = Some(response);
        });
        store_trailing(ui, cluster_key, volume_width, |ui| {
            draw_timestamp(ui, end, fps);

            if let Some(fps) = fps {
                let rate = format!("{fps:.3}");
                let label = format!("{} fps", rate.trim_end_matches('0').trim_end_matches('.'));
                let id = crate::ui::sequence_settings_id();
                let button = Button::new(&label)
                    .icon(Icon::Palette)
                    .small()
                    .width(FPS_WIDTH)
                    .selected(ui.ctx.popup_open(id));
                let response = ui.add(button);
                state.sequence_rect = response.rect;
                if response.hovered && !ui.ctx.popup_open(id) {
                    rust_glass::widgets::popup::tooltip(ui.ctx, response.id, response.rect, "Frame rate and color settings (C)");
                }
                toggle_menu_button(&response, ui, id);
                settings_button(ui, state);
                fullscreen_button(ui, shared);
                return;
            }
            // Volume: mute button and a slider that expands on hover.
            let volume = shared.settings.get().volume;
            let muted = state.muted || (!state.volume_active && volume <= 0.001);
            let volume_button =
                ghost_button::show(ui, Icon::Volume, if muted { "Unmute" } else { "Mute" });
            if muted {
                let r = volume_button.rect;
                let c = ui.surface.text_color();
                ui.painter().line(
                    vec2(r.min.x + 11.0, r.max.y - 11.0),
                    vec2(r.max.x - 11.0, r.min.y + 11.0),
                    2.0,
                    c,
                );
            }
            // A short click can outlast the expansion that moved the speaker.
            let stationary_release = volume_button.released
                && volume_button.pointer.is_some_and(|p| (p - ui.ctx.input.press_origin).length() < 4.0);
            if ui.ctx.input.focused && (volume_button.clicked() || stationary_release) {
                state.muted = !muted;
                let _ = player::set_muted(shared, state.muted);
                if !state.muted && volume <= 0.001 {
                    apply_volume(shared, state, 0.5);
                }
            }
            let rect = ui.allocate(vec2(volume_width, 28.0));
            let id = Id::new("volume.slider");
            let response = ui.interact(id, rect, Sense::Drag);
            let mut value = if state.volume_active {
                state.volume_last
            } else if state.muted {
                0.0
            } else {
                volume
            };
            let was = value;
            let started_at = state.volume_drag.map(|(start, _)| start);
            // The value tracks the pointer's movement from where the drag
            // began, scaled by the fully expanded width. Mapping against the
            // rect itself would make the value slide while the slider is
            // still expanding under a still pointer.
            if response.pressed && let Some(pointer) = response.pointer {
                state.volume_drag = Some((value, pointer.x));
                state.volume_last = value;
                state.volume_active = true;
            }
            // Read the pointer on the release frame too: the persisted value
            // must be the dragged one, not the pre-drag setting.
            if (response.held || response.released)
                && let (Some((start_value, start_x)), Some(pointer)) =
                    (state.volume_drag, response.pointer)
            {
                value = (start_value + (pointer.x - start_x) / VOLUME_EXPANDED).clamp(0.0, 1.0);
                state.volume_last = value;
            } else if response.released && state.volume_active {
                value = state.volume_last;
            }
            if response.released {
                state.volume_active = false;
                state.volume_drag = None;
            }
            if volume_width > 0.5 {
                draw_volume_track(ui, rect, value);
            }
            if value != was {
                state.muted = value <= 0.001;
                if muted != state.muted {
                    let _ = player::set_muted(shared, state.muted);
                }
                apply_volume(shared, state, value);
            } else if response.released && started_at.is_some_and(|start| start != value) {
                shared.settings.update(|settings| settings.volume = value);
                shared.bump_settings();
            }
            // Once opened, use the final bounds across the gap and both
            // controls. The moving left edge must never close its own slider.
            let mut zone = volume_button.rect.union(rect);
            zone.min.x = rect.max.x - VOLUME_EXPANDED - GAP - volume_button.rect.width();
            let inside = ui.ctx.input.pointer.is_some_and(|point| zone.contains(point));
            let hovered = visible && ui.ctx.input.focused && inside
                && (state.volume_hover || volume_button.hovered || response.hovered);
            if hovered != state.volume_hover {
                state.volume_hover = hovered;
                ui.ctx.request_repaint();
            }

            let language = ghost_button::show_custom(
                ui,
                if kind == MediaKind::Video { "Audio and subtitle tracks" } else { "Audio tracks" },
                36.0,
                crate::ui::icons::languages,
            );
            state.lang_rect = language.rect;
            toggle_menu_button(&language, ui, crate::ui::quick_language_id());
            settings_button(ui, state);
            if fullscreen {
                fullscreen_button(ui, shared);
            }
        });
    });
    update_preview_request(shared, state, if sequence || !visible { None } else { slider_response });
}

fn draw_timestamp(ui: &mut Ui, seconds: f64, fps: Option<f64>) {
    let text = match fps {
        Some(fps) => format!("{}", (seconds * fps).round() as usize + 1),
        None => format_time(seconds),
    };
    let layout = ui.layout_text(&text, &TextStyle::new(12.0));
    let rect = ui.allocate(vec2(TIMESTAMP_WIDTH, layout.size.y));
    let color = ui.surface.text_color().fade(0.75);
    ui.painter().text(rect.min, &layout, color);
}

/// Asks the thumbnail worker for the frame under the pointer.
fn update_preview_request(shared: &Arc<Shared>, state: &mut PillState, response: Option<Response>) {
    let Some(response) = response else {
        if state.preview_active {
            state.preview_active = false;
            shared.preview.clear();
        }
        return;
    };
    let duration = {
        let time = shared.time.lock().map(|time| *time).unwrap_or_default();
        time.duration
    };
    if response.hovered && !response.held && duration > 0.0
        && response.pointer.is_some_and(|p| response.rect.contains(p))
    {
        state.preview_active = true;
        if let Some(pointer) = response.pointer {
            // Match the actual travel of rust-glass's scaled thumb.
            let thumb = 37.0 * TIMELINE_SCALE;
            let t = ((pointer.x - response.rect.min.x - 0.5 * thumb)
                / (response.rect.width() - thumb).max(1.0))
            .clamp(0.0, 1.0);
            let seconds = t * duration as f32;
            let bucket = (seconds as f64 * 4.0).round() / 4.0;
            let source = shared.current_source();
            shared.preview.request(&source, bucket);
        }
    } else if state.preview_active {
        state.preview_active = false;
        shared.preview.clear();
    }
}

fn draw_volume_track(ui: &mut Ui, rect: Rect, value: f32) {
    let track_h = 6.0;
    let track = Rect::from_center_size(rect.center(), vec2(rect.width(), track_h));
    let accent = ui.ctx.theme.accent;
    let strong = ui.surface.strong_fill_color();
    let thumb_color = ui.surface.thumb_color();
    let mut painter = ui.painter();
    painter.opacity *= (rect.width() / 20.0).min(1.0);
    painter.fill(track, Corner::Circular(track_h), strong);
    let fill = Rect {
        min: track.min,
        max: vec2(track.min.x + track.width() * value, track.max.y),
    };
    painter.fill(fill, Corner::Circular(track_h), accent);
    let thumb = Rect::from_center_size(
        vec2(track.min.x + track.width() * value, track.center().y),
        vec2(12.0, 12.0),
    );
    painter.fill(thumb, Corner::Circular(12.0), thumb_color);
}

/// Applies the volume to the engine at once and persists it once the drag
/// has settled.
fn apply_volume(shared: &Arc<Shared>, state: &PillState, value: f32) {
    let value = value.clamp(0.0, 1.0);
    let _ = player::set_volume(shared, value, false);
    if !state.volume_active {
        shared.settings.update(|settings| settings.volume = value);
        shared.bump_settings();
    }
}

fn settings_button(ui: &mut Ui, state: &mut PillState) {
    let response = ghost_button::show(ui, Icon::Gear, "Settings");
    state.gear_rect = response.rect;
    toggle_menu_button(&response, ui, crate::ui::quick_settings_id());
}

/// Toggles the menu `id` from the state it had when the pointer went down on
/// the button. The popup closes on a press outside itself, which is exactly
/// this press when the menu is open — so a plain click toggle would open the
/// menu right back. Remembering the state at press time makes the button a
/// real toggle.
fn toggle_menu_button(response: &Response, ui: &mut Ui, id: Id) {
    if response.pressed {
        ui.ctx.set(response.id, ui.ctx.popup_open(id));
    }
    if response.clicked && ui.ctx.input.focused {
        let was_open = if response.released {
            ui.ctx.get(response.id)
        } else {
            // Keyboard activation has no corresponding pointer press.
            ui.ctx.popup_open(id)
        };
        ui.ctx.set_popup(id, !was_open);
    }
}

fn fullscreen_button(ui: &mut Ui, shared: &Arc<Shared>) {
    if ghost_button::show_custom(ui, "Toggle fullscreen", 36.0, crate::ui::icons::fullscreen)
        .clicked()
    {
        let _ = player::toggle_fullscreen(shared);
    }
}

#[cfg(test)]
mod tests;
