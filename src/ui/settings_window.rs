//! The settings overlay: a glass panel with a macOS-style sidebar of icon
//! tiles and scrolling panes (Playback, Audio & Subtitles, Subtitle Style,
//! Appearance, Image Sequences, Default Player, Updates) grouped in cards
//! with headers above them.

use crate::player;
use crate::state::Shared;
use crate::ui::compact::{self, SettingsRow};
use rust_glass::accessibility::Role;
use rust_glass::prelude::*;
use std::sync::Arc;

mod default_player;
mod sequences;
pub use default_player::DefaultPlayer;
pub const DEFAULT_PLAYER: usize = 5;

#[derive(Default)]
pub struct SequencePanel {
    options: sequences::Sequences,
}

#[derive(Default)]
pub struct MetadataPanel {
    loaded: bool,
    tmdb: String,
    omdb: String,
}

impl MetadataPanel {
    fn sync(&mut self, shared: &Shared) {
        if self.loaded {
            return;
        }
        let settings = shared.settings.get();
        self.tmdb = settings.metadata.tmdb_api_key.expose().to_string();
        self.omdb = settings.metadata.omdb_api_key.expose().to_string();
        self.loaded = true;
    }

    fn draw(&mut self, ui: &mut Ui, shared: &Arc<Shared>) {
        self.sync(shared);
        group(ui, "Online metadata", |ui| {
            let mut enabled = shared.settings.get().metadata.enabled;
            SettingsRow::new("Fetch posters, ratings, cast and episode details").show(ui, |ui| {
                if compact::switch(ui, &mut enabled).changed() {
                    shared.settings.update(|settings| settings.metadata.enabled = enabled);
                    shared.library.online_wake.wake();
                    shared.bump_settings();
                }
            });
            ui.secondary(
                "Era looks up local library titles in TMDB and OMDb. Local file probing and thumbnails keep working when this is off.",
            );
        });
        let custom_tmdb = shared.settings.get().metadata.tmdb_api_key.is_valid();
        group(ui, "TMDB", |ui| {
            ui.secondary("The Movie Database supplies posters, backdrops, cast photos, overviews and episode details.");
            let width = ui.available_width();
            let hint = if custom_tmdb {
                "API key (v3) or read access token (v4)"
            } else {
                "Built-in TMDB access active; paste a key to override"
            };
            let response = ui.add(
                TextEdit::new(&mut self.tmdb)
                    .hint(hint)
                    .password()
                    .width(width),
            );
            if response.changed() {
                let key = crate::sources::Secret::new(self.tmdb.trim());
                shared.settings.update(|settings| settings.metadata.tmdb_api_key = key);
                shared.library.online_wake.wake();
                shared.bump_settings();
            }
            if custom_tmdb {
                ui.caption("Using your TMDB key. It is stored encrypted on this device.");
            } else {
                ui.caption("Built-in TMDB key active. Your key overrides it and is stored encrypted.");
            }
        });
        group(ui, "OMDb", |ui| {
            ui.secondary("OMDb adds IMDb, Rotten Tomatoes and Metacritic ratings.");
            let width = ui.available_width();
            let response = ui.add(
                TextEdit::new(&mut self.omdb)
                    .hint("OMDb API key")
                    .password()
                    .width(width),
            );
            if response.changed() {
                let key = crate::sources::Secret::new(self.omdb.trim());
                shared.settings.update(|settings| settings.metadata.omdb_api_key = key);
                shared.library.online_wake.wake();
                shared.bump_settings();
            }
            ui.caption("OMDb API keys are stored encrypted on this device.");
        });
        group(ui, "Refresh", |ui| {
            let settings = shared.settings.get();
            let enabled = settings.metadata.enabled;
            let has_tmdb = settings.metadata.tmdb_api_key.is_valid()
                || crate::metadata::has_builtin_tmdb_key();
            let has_omdb = settings.metadata.omdb_api_key.is_valid();
            let has_key = has_tmdb || has_omdb;
            if ui
                .add_enabled(enabled && has_key, |ui| ui.add(Button::new("Fetch missing metadata")))
                .clicked()
            {
                shared.library.retry_metadata(has_tmdb, has_omdb);
                shared.notify("Fetching missing metadata", None);
            }
            if !enabled {
                ui.caption("Enable online metadata first.");
            } else if !has_key {
                ui.caption("Add a TMDB or OMDb key first.");
            }
            ui.secondary("Retries titles and episodes that did not match, including after adding a key.");
            ui.secondary(crate::metadata::TMDB_ATTRIBUTION);
        });
    }
}

impl SequencePanel {
    pub fn sync(&mut self, shared: &Shared) {
        self.options.sync(shared);
    }

    pub fn quick_sequence(&mut self, ctx: &mut Context, anchor: Rect, shared: &Arc<Shared>) {
        let id = crate::ui::sequence_settings_id();
        if !shared.sequence.active() && ctx.popup_open(id) {
            ctx.set_popup(id, false);
        }
        popup(ctx, id, anchor, 454.0, |ui| {
            ui.padded(vec2(8.0, 4.0), |ui| {
                self.options.draw(ui, shared, None);
            });
        });
    }
}

use crate::ui::app_icon::AppIcon;

pub struct Preferences {
    icon: AppIcon,
}

impl Preferences {
    pub fn new(shared: &Shared) -> Self {
        Self { icon: AppIcon::new(shared) }
    }

    pub fn sync(&mut self, ctx: &mut Context, shared: &Arc<Shared>) {
        self.icon.sync(ctx, shared);
    }
}
const WIDTH: f32 = 720.0;
const HEIGHT: f32 = 520.0;
const SIDEBAR_WIDTH: f32 = 200.0;

/// Draws the settings overlay when `open`; clicking outside closes it.
pub fn draw(ctx: &mut Context, screen: Rect, shared: &Arc<Shared>, open: &mut bool, pane: &mut usize,
    panel: &mut SequencePanel, preferences: &mut Preferences, defaults: &mut DefaultPlayer,
    metadata: &mut MetadataPanel) {
    // Scrim catches clicks outside the panel and closes the window.
    let scrim = ctx.layer(Id::new("settings-scrim"), Order::Window);
    ctx.painter(scrim, Rect::EVERYTHING)
        .fill(screen, 0.0, Color::BLACK.alpha(0.45));
    let block = ctx.interact(
        Id::new("settings-scrim.block"),
        screen,
        Rect::EVERYTHING,
        scrim,
        Sense::Click,
    );
    if block.clicked {
        *open = false;
        return;
    }

    let width = WIDTH.min(screen.width() - 40.0);
    let height = HEIGHT.min(screen.height() - 40.0);
    let rect = Rect::from_center_size(screen.center(), vec2(width, height));
    let shared = shared.clone();
    // Modal order: above the scrim's Window layer, so the panel is neither
    // darkened by it nor blocked by it.
    Panel::new("settings-panel", rect)
        .corner(20.0)
        .padding(0.0)
        .order(Order::Modal)
        .show(ctx, |ui| {
        let full = Rect { min: ui.max_rect.min, max: ui.max_rect.max };
        // The modal background is nearly opaque, so the video behind does
        // not tint it.
        let dark = ui.surface.darkness() > 0.5;
        let background = if dark { Color::hex(0x1E1E1E) } else { Color::hex(0xF2F2F2) };
        ui.painter().fill(full, 20.0, background.alpha(0.97));
        let close_hit = Rect::from_center_size(
            vec2(full.max.x - 24.0, full.min.y + 24.0),
            vec2(28.0, 28.0),
        );
        // A rounded sidebar embedded with outer padding, like macOS.
        let inset = 8.0;
        let sidebar = Rect::from_min_size(
            full.min + vec2(inset, inset),
            vec2(SIDEBAR_WIDTH, full.height() - inset * 2.0),
        );
        let content = Rect::from_min_size(
            vec2(full.min.x + inset + SIDEBAR_WIDTH, full.min.y),
            vec2(full.width() - inset - SIDEBAR_WIDTH, full.height()),
        );
        let side_fill = if dark { Color::black(0.22) } else { Color::black(0.035) };
        let separator = ui.surface.separator_color();
        ui.painter().fill(sidebar, 18.0, side_fill);
        ui.painter().stroke(sidebar, 18.0, 0.5, separator);
        let heading_h = 64.0;
        let pane_names = [
            (Icon::Sliders, "Playback"),
            (Icon::Music, "Audio & Subtitles"),
            (Icon::Palette, "Subtitle Style"),
            (Icon::Layers, "Appearance"),
            (Icon::Photo, "Image Sequences"),
            (Icon::Play, "Default Player"),
            (Icon::Info, "Metadata"),
            (Icon::Download, "Updates"),
        ];
        ui.in_rect("sidebar", sidebar, |ui| {
            let list_rect = Rect::from_min_size(
                sidebar.min + vec2(8.0, 12.0),
                vec2(sidebar.width() - 16.0, sidebar.height() - 24.0),
            );
            ui.in_rect("nav", list_rect, |ui| {
                sidebar_nav(ui, pane, &pane_names);
            });
        });
        ui.in_rect("content", content, |ui| {
            let heading = Rect::from_min_size(
                content.min + vec2(24.0, 20.0),
                vec2(content.width() - 100.0, 32.0),
            );
            let st = TextStyle::new(19.0).weight(Weight::Bold);
            let title = if *pane == DEFAULT_PLAYER { "Set as default media player" } else { pane_names[*pane].1 };
            let layout = ui.layout_text(title, &st);
            let color = ui.surface.text_color();
            ui.painter().text(heading.min, &layout, color);
            let body = Rect::from_min_size(
                vec2(content.min.x + 24.0, content.min.y + heading_h),
                vec2(content.width() - 48.0, content.height() - heading_h - 16.0),
            );
            ui.in_rect(("pane", *pane), body, |ui| {
                if *pane == DEFAULT_PLAYER {
                    defaults.draw(ui);
                    return;
                }
                ScrollArea::new().id("settings-scroll").show(ui, |ui| match *pane {
                    0 => playback_pane(ui, &shared),
                    1 => tracks_pane(ui, &shared),
                    2 => subtitle_style_pane(ui, &shared),
                    3 => ui.padded(vec2(12.0, 0.0), |ui| {
                        appearance_pane(ui, &shared, &mut preferences.icon);
                    }),
                    4 => panel.options.draw(ui, &shared, Some(open)),
                    6 => metadata.draw(ui, &shared),
                    _ => updates_pane(ui, &shared),
                });
            });
        });
        // Close button above everything in the panel.
        let close = ui.interact(ui.make_id("settings-close"), close_hit, Sense::Click);
        ui.ctx.focusable(close.id);
        if let Some(node) = ui.access(close.id, Role::Button, close_hit) {
            node.label("Close settings");
        }
        ui.focus_ring(close.id, close_hit, Corner::Capsule);
        if close.hovered {
            let fill = ui.surface.fill_color().fade(1.4);
            ui.painter().fill(close_hit, Corner::Capsule, fill);
        }
        let color = ui.surface.text_color();
        ui.painter().icon(close_hit.center(), 13.0, Icon::Close, color);
        if close.clicked {
            *open = false;
        }
    });
}

/// A macOS-style sidebar: gray gradient icon tiles next to labels, with the
/// selected row filled in the accent color.
fn sidebar_nav(ui: &mut Ui, selected: &mut usize, items: &[(Icon, &str)]) {
    let w = ui.available_width();
    let dark = ui.surface.darkness() > 0.5;
    for (i, (icon, label)) in items.iter().enumerate() {
        let r = ui.allocate_response(vec2(w, 34.0), Sense::Press);
        ui.ctx.focusable(r.id);
        if let Some(n) = ui.access(r.id, Role::Tab, r.rect) {
            n.label(*label).selected(i == *selected);
        }
        if r.hovered {
            ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        }
        let on = i == *selected;
        let hover = ui.ctx.animate_bool(r.id.with("h"), r.hovered && !on, Tuning::SNAP);
        let fill =
            if on { ui.ctx.theme.accent } else { ui.surface.fill_color().fade(hover * 0.7) };
        let st = TextStyle::new(13.0).weight(if on { Weight::Semibold } else { Weight::Medium });
        let l = ui.layout_text(label, &st);
        let tc = if on { Color::WHITE } else { ui.surface.text_color() };
        let (tile_top, tile_bottom, glyph) = if dark {
            (Color::hex(0x5A5A5E), Color::hex(0x2C2C2E), Color::WHITE)
        } else {
            (Color::hex(0xEAEAEC), Color::hex(0xBEC0C4), Color::gray(0.28))
        };
        let mut p = ui.painter();
        p.fill(r.rect, 7.0, fill);
        // A small tile with a large glyph, like the macOS sidebar.
        let tile =
            Rect::from_center_size(vec2(r.rect.min.x + 18.0, r.rect.center().y), Vec2::splat(20.0));
        p.gradient(tile, 6.0, tile_top, tile_bottom, vec2(0.0, 1.0));
        p.icon(tile.center(), 15.0, *icon, glyph);
        p.text(vec2(r.rect.min.x + 36.0, r.rect.center().y - l.size.y * 0.5), &l, tc);
        ui.focus_ring(r.id, r.rect, 7.0);
        if r.clicked && i != *selected {
            *selected = i;
            ui.ctx.request_relayout();
        }
    }
}

fn card_fill(surface: Surface) -> Color {
    if surface.is_glass() {
        surface.fill_color()
    } else if surface.darkness() > 0.5 {
        Color::gray(0.13).alpha(0.88)
    } else {
        Color::white(0.86)
    }
}

/// A macOS-style group: a bold header above a tight rounded card.
fn group(ui: &mut Ui, title: &str, f: impl FnOnce(&mut Ui)) {
    let st = TextStyle::new(13.0).weight(Weight::Semibold);
    ui.styled_text(title, st, ui.surface.text_color());
    // On glass, the popup itself is the surface: no nested card.
    if ui.surface.is_glass() {
        f(ui);
        return;
    }
    // The card height is remembered from the last frame, like the compact
    // rows do, so the fill can be drawn before the content.
    let id = ui.next_id();
    #[derive(Clone, Copy, Default)]
    struct H(f32);
    let prev: Option<H> = ui.ctx.try_get(id);
    if prev.is_none() {
        ui.ctx.request_relayout();
    }
    let w = ui.available_width();
    let start = ui.cursor + vec2(0.0, ui.spacing);
    let h = prev.map_or(80.0, |h| h.0);
    let fill = card_fill(ui.surface);
    ui.painter().fill(Rect::from_min_size(start, vec2(w, h)), 10.0, fill);
    let inner = Rect::from_min_size(
        start + vec2(16.0, 12.0),
        vec2((w - 32.0).max(0.0), (h - 24.0).max(0.0)),
    );
    let (_, used) = ui.in_rect_sized(id.with("card"), inner, f);
    let total = used.y + 24.0;
    if (total - h).abs() > 0.5 {
        // The content changed size; run again before it is shown.
        ui.ctx.request_relayout();
    }
    ui.ctx.set(id, H(total));
    ui.allocate(vec2(w, total));
}

fn playback_pane(ui: &mut Ui, shared: &Arc<Shared>) {
    group(ui, "Speed", |ui| {
        let speeds = [0.5_f32, 1.0, 1.5, 2.0];
        let speed = shared.settings.get().playback_speed;
        let mut pick = speeds
            .iter()
            .position(|s| (s - speed).abs() < 0.26)
            .unwrap_or(1);
        if compact::segmented(ui, &mut pick, &["0.5×", "1×", "1.5×", "2×"]).changed() {
            let _ = player::set_playback_speed(shared, speeds[pick]);
        }
        let mut fine = speed;
        // Applying the speed shows a toast, so commit only when the thumb
        // is let go, not on every frame of the drag.
        let fine_slider = compact::slider(ui, &mut fine, 0.25..=4.0);
        if fine_slider.released || (fine_slider.changed && !fine_slider.held) {
            let _ = player::set_playback_speed(shared, fine);
        }
    });
    group(ui, "Playback", |ui| {
        let mut autoplay = shared.settings.get().autoplay;
        SettingsRow::new("Autoplay next video").show(ui, |ui| {
            if compact::switch(ui, &mut autoplay).changed() {
                player::set_autoplay(shared, autoplay);
            }
        });
        ui.separator();
        let mut dynamic = shared.settings.get().dynamic_fullscreen;
        SettingsRow::new("Dynamic fullscreen (hide the title bar at this size)").show(ui, |ui| {
            if compact::switch(ui, &mut dynamic).changed() {
                player::set_dynamic_fullscreen(shared, dynamic);
            }
        });
    });
}

fn tracks_pane(ui: &mut Ui, shared: &Arc<Shared>) {
    let tracks = super::quick_menu::track_list(ui.ctx, shared);
    group(ui, "Audio", |ui| {
        if tracks.audio.is_empty() {
            ui.secondary("Open a video to see its audio tracks.");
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
                    let _ = player::select_audio_track(&worker, index);
                });
            }
        }
    });
    group(ui, "Subtitles", |ui| {
        let mut enabled = shared.settings.get().subtitles_enabled;
        SettingsRow::new("Show subtitles").show(ui, |ui| {
            if compact::switch(ui, &mut enabled).changed() {
                player::set_subtitles_enabled(shared.clone(), enabled);
            }
        });
        ui.separator();
        if tracks.subtitles.is_empty() {
            ui.secondary("No subtitle tracks in this video.");
        }
        let mut sub_pick = tracks
            .subtitles
            .iter()
            .position(|track| track.selected)
            .map(|position| position as i64 + 1)
            .unwrap_or(0);
        for (position, track) in tracks.subtitles.iter().enumerate() {
            if compact::radio(ui, sub_pick == position as i64 + 1, &track.label).clicked() {
                sub_pick = position as i64 + 1;
                let index = track.index;
                let worker = shared.clone();
                std::thread::spawn(move || {
                    let _ = player::select_subtitle_track(&worker, index);
                });
            }
        }
    });
    group(ui, "Memory", |ui| {
        ui.secondary(
            "Era remembers the audio and subtitle tracks you pick for each series.",
        );
        if ui.button("Forget remembered tracks").clicked() {
            player::forget_track_memory(shared);
        }
    });
}

fn subtitle_style_pane(ui: &mut Ui, shared: &Arc<Shared>) {
    group(ui, "Text", |ui| {
        let mut style = shared.settings.get().subtitle_style;
        let mut scale = style.size_scale as f32;
        ui.horizontal(|ui| {
            ui.label("Size");
            if compact::slider(ui, &mut scale, 0.5..=2.0).changed() {
                style.size_scale = scale as f64;
                commit_style(shared, style.clone());
            }
        });
        ui.separator();
        let mut bold = style.bold;
        if compact::toggle(ui, &mut bold, "Bold").changed() {
            style.bold = bold;
            commit_style(shared, style.clone());
        }
        ui.separator();
        let mut outline = style.outline;
        if compact::toggle(ui, &mut outline, "Outline").changed() {
            style.outline = outline;
            commit_style(shared, style.clone());
        }
    });
    group(ui, "Colors", |ui| {
        let mut style = shared.settings.get().subtitle_style;
        let mut text_color =
            crate::settings::SubtitleStyle::parse_color(&style.text_color).unwrap_or(Color::WHITE);
        SettingsRow::new("Text color").show(ui, |ui| {
            if color_swatch(ui, &mut text_color) {
                style.text_color = crate::settings::SubtitleStyle::write_color(text_color);
                commit_style(shared, style.clone());
            }
        });
        ui.separator();
        let mut bg_color = crate::settings::SubtitleStyle::parse_color(&style.background_color)
            .unwrap_or(Color::BLACK);
        SettingsRow::new("Background color").show(ui, |ui| {
            if color_swatch(ui, &mut bg_color) {
                style.background_color = crate::settings::SubtitleStyle::write_color(bg_color);
                commit_style(shared, style.clone());
            }
        });
        ui.separator();
        let mut opacity = style.background_opacity as f32;
        ui.horizontal(|ui| {
            ui.label("Background opacity");
            if compact::slider(ui, &mut opacity, 0.0..=1.0).changed() {
                style.background_opacity = opacity as f64;
                commit_style(shared, style.clone());
            }
        });
    });
    group(ui, "Position", |ui| {
        let mut style = shared.settings.get().subtitle_style;
        let mut offset = style.bottom_offset as f32;
        ui.horizontal(|ui| {
            ui.label("Distance from the bottom");
            if compact::slider(ui, &mut offset, 20.0..=400.0).changed() {
                style.bottom_offset = offset as f64;
                commit_style(shared, style.clone());
            }
        });
    });
}

fn commit_style(shared: &Arc<Shared>, style: crate::settings::SubtitleStyle) {
    shared.settings.update(|settings| settings.subtitle_style = style);
    shared.bump_settings();
}

fn appearance_pane(ui: &mut Ui, shared: &Arc<Shared>, icon: &mut AppIcon) {
    group(ui, "Personalization", |ui| {
        SettingsRow::new("Accent color").show(ui, |ui| {
            ui.horizontal(|ui| {
                let mut color = Color::hex(shared.settings.get().glass.accent);
                let changed = color_swatch(ui, &mut color);
                let reset = ui.add(Button::new("Reset").small()).clicked();
                if reset || changed {
                    let accent = if reset { Color::BLUE } else { color };
                    shared.settings.update(|settings| settings.glass.accent = accent.to_hex());
                    shared.bump_settings();
                }
            });
        });
        ui.separator();
        SettingsRow::new("App icon").show(ui, |ui| {
            ui.horizontal(|ui| {
                let (image, aspect, tint) = crate::ui::brand::logo(ui.ctx);
                let bounds = ui.allocate(vec2(24.0 * aspect, 24.0));
                ui.painter().image(bounds, 0.0, image, rect(0.0, 0.0, 1.0, 1.0), tint);
                ui.add_enabled(!icon.busy(), |ui| {
                    if ui.add(Button::new("Choose…").small()).clicked() {
                        icon.choose(shared);
                    }
                });
                ui.add_enabled(icon.custom() && !icon.busy(), |ui| {
                    if ui.add(Button::new("Reset").small()).clicked() {
                        icon.reset(ui.ctx, shared);
                    }
                });
            });
        });
    });
    group(ui, "Audio visualizer", |ui| {
        use crate::settings::AudioLayout;
        SettingsRow::new("Album artwork").show(ui, |ui| {
            let layout = shared.settings.get().audio_layout;
            let labels = AudioLayout::ALL.map(|option| option.label().to_owned());
            let index = AudioLayout::ALL.iter().position(|option| *option == layout);
            let id = ui.make_id("audio-layout");
            if let Some(i) = crate::ui::dropdown::select(ui, id, layout.label(), 205.0, &labels, index) {
                shared.settings.update(|s| s.audio_layout = AudioLayout::ALL[i]);
                shared.bump_settings();
            }
        });
        ui.caption("Tracks without embedded artwork show bars only.");
    });
    group(ui, "Window", |ui| {
        if player::supports_pin() {
            let mut pinned = player::pinned(shared);
            SettingsRow::new("Keep on top").show(ui, |ui| {
                if compact::switch(ui, &mut pinned).changed() {
                    player::set_pinned(shared, pinned);
                }
            });
            ui.separator();
        }
        let mut dark = shared.settings.get().glass.dark;
        SettingsRow::new("Dark appearance").show(ui, |ui| {
            if compact::switch(ui, &mut dark).changed() {
                shared.settings.update(|settings| settings.glass.dark = dark);
                shared.bump_settings();
            }
        });
        ui.separator();
        let mut tint = shared.settings.get().glass.glass_tint;
        ui.horizontal(|ui| {
            ui.label("Glass tint");
            if compact::slider(ui, &mut tint, 0.0..=1.0).changed() {
                shared.settings.update(|settings| settings.glass.glass_tint = tint);
                shared.bump_settings();
            }
        });
    });
    group(ui, "Accessibility", |ui| {
        let mut transparency = shared.settings.get().glass.reduce_transparency;
        SettingsRow::new("Reduce transparency").show(ui, |ui| {
            if compact::switch(ui, &mut transparency).changed() {
                shared.settings.update(|settings| settings.glass.reduce_transparency = transparency);
                shared.bump_settings();
            }
        });
        ui.separator();
        let mut motion = shared.settings.get().glass.reduce_motion;
        SettingsRow::new("Reduce motion").show(ui, |ui| {
            if compact::switch(ui, &mut motion).changed() {
                shared.settings.update(|settings| settings.glass.reduce_motion = motion);
                shared.bump_settings();
            }
        });
        ui.separator();
        let mut contrast = shared.settings.get().glass.increase_contrast;
        SettingsRow::new("Increase contrast").show(ui, |ui| {
            if compact::switch(ui, &mut contrast).changed() {
                shared.settings.update(|settings| settings.glass.increase_contrast = contrast);
                shared.bump_settings();
            }
        });
    });
}

#[cfg(target_os = "linux")]
fn updates_pane(ui: &mut Ui, _shared: &Arc<Shared>) {
    group(ui, "Updates", |ui| {
        ui.secondary(&format!("Current version: {}", env!("CARGO_PKG_VERSION")));
        ui.label("Update moonshift-era-bin with your AUR helper or install the latest Arch package with pacman -U.");
        if ui.button("Open releases").clicked() {
            let _ = std::process::Command::new("xdg-open")
                .arg("https://github.com/moonshift-studio/Era/releases/latest").spawn();
        }
    });
}

#[cfg(windows)]
fn updates_pane(ui: &mut Ui, shared: &Arc<Shared>) {
    group(ui, "Updates", |ui| {
        ui.secondary(&format!("Current version: {}", crate::updates::CURRENT_VERSION));
        let status = shared.update.lock().ok().and_then(|slot| slot.clone());
        let install_state = shared
            .update_state
            .lock()
            .map(|slot| slot.clone())
            .unwrap_or_default();
        match (&status, &install_state) {
            (_, crate::updates::InstallState::Downloading { downloaded, total }) => {
                ui.secondary(&match total {
                    Some(total) if *total > 0 => format!(
                        "Downloading the update… {:.0}%",
                        (*downloaded as f64 / *total as f64) * 100.0
                    ),
                    _ => format!("Downloading the update… {:.1} MB", *downloaded as f64 / 1_048_576.0),
                });
            }
            (_, crate::updates::InstallState::Installing) => {
                ui.secondary("Installing… Era will restart when it finishes.");
            }
            (Some(status), crate::updates::InstallState::Idle) if status.available => {
                ui.strong(&format!(
                    "Era {} is available",
                    status.version.clone().unwrap_or_default()
                ));
                if let Some(notes) = &status.notes {
                    ui.secondary(notes);
                }
                if ui.prominent_button("Install and restart").clicked() {
                    crate::updates::install(shared.clone());
                }
                if ui.button("Open the releases page").clicked() {
                    crate::updates::open_release_page();
                }
            }
            (Some(_), _) => {
                ui.label("Era is up to date");
            }
            (None, _) => {
                ui.secondary("Updates have not been checked yet.");
            }
        }
        if install_state == crate::updates::InstallState::Idle && ui.button("Check now").clicked() {
            let worker = shared.clone();
            std::thread::spawn(move || match crate::updates::check() {
                Ok(status) => {
                    if status.available {
                        worker.toast(
                            crate::state::ToastIcon::Info,
                            format!("Era {} is available", status.version.clone().unwrap_or_default()),
                            None,
                        );
                    } else {
                        worker.notify("Era is up to date", None);
                    }
                    if let Ok(mut slot) = worker.update.lock() {
                        *slot = Some(status);
                    }
                    worker.wake();
                }
                Err(error) => worker
                    .toast(crate::state::ToastIcon::Warning, "Update check failed", Some(error)),
            });
        }
    });
}

/// A color swatch that opens a picker with a saturation and value pad, a hue
/// bar and editable R, G and B values. Returns true when the color changed.
fn color_swatch(ui: &mut Ui, color: &mut Color) -> bool {
    let before = color.to_hex();
    let r = ui.allocate_response(vec2(46.0, 26.0), Sense::Click);
    ui.ctx.focusable(r.id);
    if let Some(n) = ui.access(r.id, Role::ColorWell, r.rect) {
        n.value(format!("#{:06X}", before));
    }
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    if r.clicked {
        ui.ctx.toggle_popup(r.id);
    }
    let separator = ui.surface.separator_color();
    let mut p = ui.painter();
    p.fill(r.rect, 6.0, *color);
    p.stroke(r.rect, 6.0, 1.0, separator);
    ui.focus_ring(r.id, r.rect, 6.0);
    // The hue is remembered so dragging the pad does not spin the wheel.
    #[derive(Clone, Copy, Default)]
    struct Hue {
        h: f32,
        hex: u32,
    }
    let mut hs: Hue = ui.ctx.get(r.id);
    if hs.hex != before {
        let (h, s, _) = color.to_hsv();
        if s > 0.01 {
            hs.h = h;
        }
    }
    let color = &mut *color;
    popup(ui.ctx, r.id, r.rect, 264.0, |ui| {
        let width = ui.available_width();
        let (_, mut s, mut v) = color.to_hsv();
        let pad = ui.allocate_response(vec2(width, 140.0), Sense::Drag);
        if pad.held && let Some(pointer) = pad.pointer {
            s = ((pointer.x - pad.rect.min.x) / pad.rect.width()).clamp(0.0, 1.0);
            v = 1.0 - ((pointer.y - pad.rect.min.y) / pad.rect.height()).clamp(0.0, 1.0);
        }
        let base = Color::from_hsv(hs.h, 1.0, 1.0);
        let dot = pad.rect.min + vec2(s * pad.rect.width(), (1.0 - v) * pad.rect.height());
        let lift = ui.ctx.animate_bool(pad.id, pad.held, Tuning::PRESS);
        let lens = ui.ctx.theme.lens;
        let mut p = ui.painter();
        p.fill(pad.rect, 14.0, base);
        p.gradient(pad.rect, 14.0, Color::WHITE, Color::white(0.0), vec2(1.0, 0.0));
        p.gradient(pad.rect, 14.0, Color::black(0.0), Color::BLACK, vec2(0.0, 1.0));
        let d = Rect::from_center_size(dot, Vec2::splat(20.0 + 14.0 * lift));
        p.stroke(d, Corner::Capsule, 2.0, Color::white(0.95));
        p.glass(&Glass::new(d, Corner::Capsule, lens));

        let bar = ui.allocate_response(vec2(width, 22.0), Sense::Drag);
        if bar.held && let Some(pointer) = bar.pointer {
            hs.h =
                ((pointer.x - bar.rect.min.x - 8.0) / (bar.rect.width() - 16.0)).clamp(0.0, 0.999);
        }
        let lift = ui.ctx.animate_bool(bar.id, bar.held, Tuning::PRESS);
        let mut p = ui.painter();
        let track = bar.rect.shrink2(vec2(0.0, 6.0));
        let segments = 6;
        let mask = p.add_mask(track, Corner::Capsule, false, Default::default());
        p.with_mask(mask, |p| {
            for i in 0..segments {
                let w = track.width() / segments as f32;
                let seg = Rect::from_min_size(
                    track.min + vec2(w * i as f32, 0.0),
                    vec2(w + 0.5, track.height()),
                );
                let a = Color::from_hsv(i as f32 / segments as f32, 0.95, 1.0);
                let b = Color::from_hsv((i + 1) as f32 / segments as f32, 0.95, 1.0);
                p.gradient(seg, 0.0, a, b, vec2(1.0, 0.0));
            }
        });
        let x = bar.rect.min.x + 8.0 + hs.h * (bar.rect.width() - 16.0);
        let d = Rect::from_center_size(
            vec2(x, bar.rect.center().y),
            vec2(26.0 + 8.0 * lift, 20.0 + 8.0 * lift),
        );
        p.glass(&Glass::new(d, Corner::Capsule, lens));
        if pad.held || bar.held {
            *color = Color::from_hsv(hs.h, s, v);
        }
        // The values in a divided list, like macOS.
        let mut rr = color.r * 255.0;
        let mut gg = color.g * 255.0;
        let mut bb = color.b * 255.0;
        ui.separator();
        SettingsRow::new("Red").show(ui, |ui| {
            ui.add(DragValue::new(&mut rr).range(0.0..=255.0).speed(1.0).decimals(0));
        });
        ui.separator();
        SettingsRow::new("Green").show(ui, |ui| {
            ui.add(DragValue::new(&mut gg).range(0.0..=255.0).speed(1.0).decimals(0));
        });
        ui.separator();
        SettingsRow::new("Blue").show(ui, |ui| {
            ui.add(DragValue::new(&mut bb).range(0.0..=255.0).speed(1.0).decimals(0));
        });
        if rr.round() != (color.r * 255.0).round()
            || gg.round() != (color.g * 255.0).round()
            || bb.round() != (color.b * 255.0).round()
        {
            *color = Color::rgb(
                rr.clamp(0.0, 255.0) / 255.0,
                gg.clamp(0.0, 255.0) / 255.0,
                bb.clamp(0.0, 255.0) / 255.0,
            );
        }
        ui.separator();
        SettingsRow::new("Hex").show(ui, |ui| {
            let value = format!("#{:06X}", color.to_hex());
            let layout = ui.layout_text(&value, &TextStyle::new(13.0).weight(Weight::Medium));
            let bounds = ui.allocate(vec2(layout.size.x, 32.0));
            let position = bounds.center() - layout.size * 0.5;
            let ink = ui.surface.text_color();
            ui.painter().text(position, &layout, ink);
        });
    });
    hs.hex = color.to_hex();
    ui.ctx.set(r.id, hs);
    before != color.to_hex()
}
