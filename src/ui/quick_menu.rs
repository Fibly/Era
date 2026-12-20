//! The two pill popups: quick settings (speed, toggles, playlist) and the
//! audio/subtitle track picker, both built from compact elements.

use crate::player;
use crate::state::Shared;
use crate::ui::compact;
use crate::ui::{quick_language_id, quick_settings_id};
use rust_glass::prelude::*;
use std::sync::Arc;

/// The quick-settings popup, anchored to the gear button. The playlist sits
/// at the top and the playback controls at the bottom, all inside the
/// popup's padding.
pub fn settings_menu(ctx: &mut Context, shared: &Arc<Shared>, anchor: Rect, open_settings: &mut bool) {
    let speeds = [0.5_f32, 1.0, 1.5, 2.0];
    rust_glass::widgets::popup::popup(ctx, quick_settings_id(), anchor, 302.0, |ui| {
        let settings = shared.settings.get();
        ui.padded(vec2(12.0, 4.0), |ui| {
            if shared.sequence.active() {
                ui.caption("Image sequence");
                ui.secondary("Use , and . to step through frames.");
            } else {
                // Playlist header with the previous and next buttons at its end.
                ui.horizontal(|ui| {
                    ui.caption("Playlist");
                    ui.horizontal_right(|ui| {
                        if crate::ui::ghost_button::show_scaled(ui, Icon::Backward, "Previous", 26.0, 15.0)
                            .clicked()
                        {
                            player::advance_playlist(shared.clone(), -1);
                        }
                        if crate::ui::ghost_button::show_scaled(ui, Icon::Forward, "Next", 26.0, 15.0)
                            .clicked()
                        {
                            player::advance_playlist(shared.clone(), 1);
                        }
                    });
                });
                // A Jellyfin session carries its own queue — the episodes of
                // the series autoplay walks — so it takes the panel's place
                // while one is playing.
                let jellyfin_queue = crate::playback::session_snapshot(shared).and_then(|session| {
                    match session.origin {
                        crate::playback::PlayOrigin::Jellyfin { source_id, .. }
                            if !session.queue.is_empty() =>
                        {
                            Some((source_id, session.queue, session.queue_index))
                        }
                        _ => None,
                    }
                });
                let playlist = shared.playlist.lock().map(|p| p.view()).unwrap_or_default();
                if let Some((source_id, queue, current)) = jellyfin_queue {
                    ScrollArea::new().id("quick-playlist").height(148.0).show(ui, |ui| {
                        let style = TextStyle::new(12.0).weight(Weight::Medium);
                        for (index, item) in queue.iter().enumerate() {
                            let selected = Some(index) == current;
                            let name = if selected {
                                format!("▸ {}", item.title)
                            } else {
                                item.title.clone()
                            };
                            let name =
                                crate::ui::ellipsize(ui.ctx, &name, &style, ui.available_width() - 26.0);
                            if ui
                                .add(rust_glass::widgets::button::Button::new(&name).small().plain())
                                .clicked()
                            {
                                let worker = shared.clone();
                                let item_id = item.item_id.clone();
                                let title = item.title.clone();
                                let source_id = source_id.clone();
                                std::thread::spawn(move || {
                                    let _ = crate::playback::open_request(
                                        &worker,
                                        crate::playback::PlayRequest::jellyfin(
                                            &source_id, &item_id, &title,
                                        ),
                                        None,
                                    );
                                });
                                ui.ctx.set_popup(quick_settings_id(), false);
                            }
                        }
                    });
                } else if playlist.items.is_empty() {
                    ui.secondary("Nothing queued yet");
                } else {
                    ScrollArea::new().id("quick-playlist").height(148.0).show(ui, |ui| {
                        let style = TextStyle::new(12.0).weight(Weight::Medium);
                        for (index, item) in playlist.items.iter().enumerate() {
                            let selected = index == playlist.index;
                            let name = if selected {
                                format!("▸ {}", item.name)
                            } else {
                                item.name.clone()
                            };
                            // Plain buttons size to their label; trim long names
                            // so they end at the padding, not at the popup edge.
                            let name =
                                crate::ui::ellipsize(ui.ctx, &name, &style, ui.available_width() - 26.0);
                            if ui
                                .add(rust_glass::widgets::button::Button::new(&name).small().plain())
                                .clicked()
                            {
                                let worker = shared.clone();
                                std::thread::spawn(move || {
                                    let _ = player::play_playlist_item(&worker, index);
                                });
                                ui.ctx.set_popup(quick_settings_id(), false);
                            }
                        }
                    });
                }
                ui.separator();

                let mut subtitles = settings.subtitles_enabled;
                if compact::toggle(ui, &mut subtitles, "Subtitles").changed() {
                    player::set_subtitles_enabled(shared.clone(), subtitles);
                }
            }
            let mut dynamic = settings.dynamic_fullscreen;
            if compact::toggle(ui, &mut dynamic, "Dynamic fullscreen").changed() {
                player::set_dynamic_fullscreen(shared, dynamic);
            }
            let mut autoplay = settings.autoplay;
            if compact::toggle(ui, &mut autoplay, "Autoplay").changed() {
                player::set_autoplay(shared, autoplay);
            }

            ui.separator();
            // Playback speed sits directly above the primary action.
            ui.caption("Playback speed");
            let speed = settings.playback_speed;
            let mut pick = speeds
                .iter()
                .position(|s| (s - speed).abs() < 0.26)
                .unwrap_or(1);
            if compact::segmented(ui, &mut pick, &["0.5×", "1×", "1.5×", "2×"]).changed() {
                let _ = player::set_playback_speed(shared, speeds[pick]);
            }
            ui.space(4.0);
            let width = ui.available_width();
            if ui
                .add(rust_glass::widgets::button::Button::new("All Settings…").prominent().width(width))
                .clicked()
            {
                *open_settings = true;
                ui.ctx.set_popup(quick_settings_id(), false);
            }
        });
    });
}

/// The track picker popup, anchored to the language button.
pub fn language_menu(ctx: &mut Context, shared: &Arc<Shared>, anchor: Rect) {
    rust_glass::widgets::popup::popup(ctx, quick_language_id(), anchor, 290.0, |ui| {
        let tracks = player::track_list(shared);
        ui.padded(vec2(12.0, 4.0), |ui| {
            ui.caption("Audio");
            if tracks.audio.is_empty() {
                ui.secondary("No audio tracks");
            }
            let mut audio_pick = tracks
                .audio
                .iter()
                .position(|track| track.selected)
                .unwrap_or(usize::MAX);
            for (position, track) in tracks.audio.iter().enumerate() {
                if compact::radio(ui, audio_pick == position, &track.label).clicked() {
                    audio_pick = position;
                    let index = track.index;
                    let worker = shared.clone();
                    std::thread::spawn(move || {
                        if let Err(error) = player::select_audio_track(&worker, index) {
                            worker.set_error(Some(error));
                        }
                    });
                }
            }
            ui.separator();
            ui.caption("Subtitles");
            let mut sub_pick = tracks
                .subtitles
                .iter()
                .position(|track| track.selected)
                .map(|position| position as i64 + 1)
                .unwrap_or(0);
            if compact::radio(ui, sub_pick == 0, "Off").clicked() {
                sub_pick = 0;
                player::set_subtitles_enabled(shared.clone(), false);
            }
            for (position, track) in tracks.subtitles.iter().enumerate() {
                if compact::radio(ui, sub_pick == position as i64 + 1, &track.label).clicked() {
                    sub_pick = position as i64 + 1;
                    let index = track.index;
                    let worker = shared.clone();
                    std::thread::spawn(move || {
                        if let Err(error) = player::select_subtitle_track(&worker, index) {
                            worker.set_error(Some(error));
                        }
                    });
                }
            }
        });
    });
}
