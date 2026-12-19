//! Jellyfin browsing: server overview, libraries, series details and seasons.
//! The page reads cached snapshots from `JellyfinStore`; network refreshes and
//! detail fetches happen in the store's background workers.

use crate::jellyfin::{DetailState, JfItem, JellyfinSnapshot, JellyfinStatus};
use crate::state::Shared;
use crate::ui::{artwork, ellipsize};
use rust_glass::accessibility::Role;
use rust_glass::prelude::*;
use rust_glass::widgets::button::Button;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const CARD_GAP: f32 = 14.0;
const LABEL_H: f32 = 48.0;
const HEADER_H: f32 = 64.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Server { source: String },
    Library { source: String, library: String },
    Series { source: String, series: String },
    Season { source: String, series: String, season: String },
}

impl View {
    pub fn source(&self) -> &str {
        match self {
            Self::Server { source }
            | Self::Library { source, .. }
            | Self::Series { source, .. }
            | Self::Season { source, .. } => source,
        }
    }
}

pub enum Action {
    OpenServer { source: String },
    OpenLibrary { source: String, library: String },
    OpenSeries { source: String, series: String },
    OpenSeason { source: String, series: String, season: String },
    Play { source: String, item_id: String, title: String },
    MarkPlayed { source: String, item_id: String },
    MarkUnplayed { source: String, item_id: String },
    Refresh { source: String },
    Edit { source: String },
    Remove { source: String },
}

struct CachedThumb {
    id: ImageId,
    width: u32,
    height: u32,
    last_used: f64,
}

#[derive(Default)]
pub struct JellyfinUi {
    images: HashMap<String, CachedThumb>,
    failed: HashSet<String>,
}

impl JellyfinUi {
    fn thumbnail(&mut self, ctx: &mut Context, path: Option<&str>) -> Option<(ImageId, u32, u32)> {
        let path = path?;
        if let Some(thumb) = self.images.get_mut(path) {
            thumb.last_used = ctx.time;
            return Some((thumb.id, thumb.width, thumb.height));
        }
        if self.failed.contains(path) {
            return None;
        }
        let Ok(decoded) = image::open(path).map(|image| image.to_rgba8()) else {
            self.failed.insert(path.to_string());
            return None;
        };
        let (width, height) = decoded.dimensions();
        if width == 0 || height == 0 {
            self.failed.insert(path.to_string());
            return None;
        }
        let id = ctx.add_image(width, height, decoded.into_raw());
        self.images.insert(
            path.to_string(),
            CachedThumb { id, width, height, last_used: ctx.time },
        );
        Some((id, width, height))
    }

    fn prune(&mut self, ctx: &mut Context) {
        let stale: Vec<String> = self
            .images
            .iter()
            .filter(|(_, thumb)| ctx.time - thumb.last_used > 20.0)
            .map(|(path, _)| path.clone())
            .collect();
        for path in stale {
            if let Some(thumb) = self.images.remove(&path) {
                ctx.remove_image(thumb.id);
            }
        }
    }
}

pub fn draw(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    view: &View,
    state: &mut JellyfinUi,
    actions: &mut Vec<Action>,
) {
    let source_name = shared
        .sources
        .get(view.source())
        .map(|source| source.name.clone())
        .unwrap_or_else(|| "Jellyfin".to_string());
    let snapshot = shared.jellyfin.snapshot(view.source());
    match view {
        View::Server { source } => server_view(
            ui,
            rect,
            shared,
            source,
            &source_name,
            snapshot.as_ref(),
            state,
            actions,
        ),
        View::Library { source, library } => library_view(
            ui,
            rect,
            source,
            library,
            &source_name,
            snapshot.as_ref(),
            state,
            actions,
        ),
        View::Series { source, series } => {
            shared.jellyfin.request_detail(source, series);
            series_view(ui, rect, shared, source, series, state, actions);
        }
        View::Season { source, series, season } => {
            shared.jellyfin.request_detail(source, series);
            season_view(ui, rect, shared, source, series, season, state, actions);
        }
    }
    state.prune(ui.ctx);
    episode_menu(ui, episode_menu_id(), actions);
}

/// Right-click menu state for an episode row, remembered between frames.
#[derive(Clone, Default)]
struct EpisodeMenuState {
    source: String,
    item_id: String,
    pos: Vec2,
}

fn episode_menu_id() -> Id {
    Id::new("jellyfin.episode-menu")
}

/// The context menu of an episode row: mark it played or unplayed.
fn episode_menu(ui: &mut Ui, menu_id: Id, actions: &mut Vec<Action>) {
    let menu: EpisodeMenuState = ui.ctx.get(menu_id.with("state"));
    let anchor = Rect::from_min_size(menu.pos, vec2(1.0, 1.0));
    popup(ui.ctx, menu_id, anchor, 210.0, |ui| {
        if ui
            .add(Button::new("Mark as played").plain().width(ui.available_width()))
            .clicked()
        {
            actions.push(Action::MarkPlayed {
                source: menu.source.clone(),
                item_id: menu.item_id.clone(),
            });
            ui.ctx.set_popup(menu_id, false);
        }
        if ui
            .add(Button::new("Mark as unplayed").plain().width(ui.available_width()))
            .clicked()
        {
            actions.push(Action::MarkUnplayed {
                source: menu.source.clone(),
                item_id: menu.item_id.clone(),
            });
            ui.ctx.set_popup(menu_id, false);
        }
    });
}

fn page_header(
    ui: &mut Ui,
    rect: Rect,
    back: Option<&str>,
    title: &str,
    actions: impl FnOnce(&mut Ui),
) -> bool {
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER_H));
    let title_style = TextStyle::new(21.0).weight(Weight::Bold);
    let title_layout = ui.layout_text(title, &title_style);
    let text_color = ui.surface.text_color();
    let mut back_clicked = false;
    ui.in_rect("jellyfin.header", header, |ui| {
        let y = if back.is_some() {
            header.min.y + 30.0
        } else {
            header.min.y + (HEADER_H - title_layout.size.y) * 0.5
        };
        let title_center = y + title_layout.size.y * 0.5;
        if let Some(label) = back
            && back_button(ui, label)
        {
            back_clicked = true;
        }
        let available = Rect {
            min: vec2(header.min.x, y),
            max: vec2(header.max.x - 360.0, y + 32.0),
        };
        let title = ellipsize(ui.ctx, title, &title_style, available.width().max(60.0));
        let layout = ui.layout_text(&title, &title_style);
        ui.painter().text(vec2(header.min.x, y), &layout, text_color);
        let controls = Rect::from_min_size(
            vec2(header.max.x - 340.0, title_center - 16.0),
            vec2(340.0, 32.0),
        );
        ui.in_rect("jellyfin.header.actions", controls, actions);
    });
    back_clicked
}

fn back_button(ui: &mut Ui, label: &str) -> bool {
    let st = TextStyle::new(12.5).weight(Weight::Medium);
    let layout = ui.layout_text(label, &st);
    let width = 34.0 + layout.size.x;
    let r = ui.allocate_response(vec2(width, 24.0), Sense::Click);
    ui.ctx.focusable(r.id);
    if let Some(node) = ui.access(r.id, Role::Button, r.rect) {
        node.label(format!("Back to {label}"));
    }
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui.ctx.animate_bool(r.id.with("h"), r.hovered, Tuning::SNAP);
    let color = ui.surface.text_color().fade(0.75);
    let fill = ui.surface.fill_color().fade(hover * 0.8);
    let mut p = ui.painter();
    p.fill(r.rect, Corner::Capsule, fill);
    p.icon(vec2(r.rect.min.x + 12.0, r.rect.center().y), 11.0, Icon::ChevronLeft, color);
    p.text(
        vec2(r.rect.min.x + 22.0, r.rect.center().y - layout.size.y * 0.5),
        &layout,
        color,
    );
    r.clicked
}

fn body_rect(rect: Rect) -> Rect {
    Rect::from_min_size(
        vec2(rect.min.x, rect.min.y + HEADER_H),
        vec2(rect.width(), (rect.height() - HEADER_H).max(0.0)),
    )
}

#[allow(clippy::too_many_arguments)]
fn server_view(
    ui: &mut Ui,
    rect: Rect,
    _shared: &Arc<Shared>,
    source: &str,
    source_name: &str,
    snapshot: Option<&JellyfinSnapshot>,
    state: &mut JellyfinUi,
    actions: &mut Vec<Action>,
) {
    let title = snapshot
        .map(|snapshot| snapshot.server_name.clone())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| source_name.to_string());
    let _ = page_header(ui, rect, None, &title, |ui| {
        ui.horizontal_right(|ui| {
            if ui.add(Button::new("Refresh").small()).clicked() {
                actions.push(Action::Refresh { source: source.to_string() });
            }
            ui.space(6.0);
            if ui.add(Button::new("Edit").small()).clicked() {
                actions.push(Action::Edit { source: source.to_string() });
            }
            ui.space(6.0);
            if ui.add(Button::new("Remove").small()).clicked() {
                actions.push(Action::Remove { source: source.to_string() });
            }
        });
    });
    let body = body_rect(rect);
    ui.in_rect("jellyfin.server.body", body, |ui| {
        ScrollArea::new().id("jellyfin.server.scroll").show(ui, |ui| {
            let Some(snapshot) = snapshot else {
                ui.secondary("Waiting for the first sync…");
                return;
            };
            match &snapshot.status {
                JellyfinStatus::NeedsAuth => {
                    ui.secondary("This server needs you to sign in again. Use Edit to reconnect.");
                    ui.space(10.0);
                    return;
                }
                JellyfinStatus::Error(error) => {
                    ui.secondary(&format!("Could not sync: {error}"));
                    ui.space(10.0);
                }
                JellyfinStatus::Loading if snapshot.libraries.is_empty() && snapshot.resume.is_empty() => {
                    ui.secondary("Loading your Jellyfin library…");
                    return;
                }
                JellyfinStatus::Offline if snapshot.libraries.is_empty() && snapshot.resume.is_empty() => {
                    ui.secondary("Not synced yet. Choose Refresh once the server is reachable.");
                    ui.space(10.0);
                }
                _ => {}
            }
            if !snapshot.resume.is_empty() {
                ui.strong("Continue watching");
                ui.space(8.0);
                let card_w = fit_card_width(ui.available_width());
                for chunk in snapshot.resume.chunks(per_row(ui, card_w)) {
                    ui.horizontal(|ui| {
                        for item in chunk {
                            if item_card(ui, state, item, card_w) {
                                actions.push(play_action(source, item));
                            }
                            ui.space(CARD_GAP);
                        }
                    });
                    ui.space(6.0);
                }
                ui.space(14.0);
            }
            ui.strong("Libraries");
            ui.space(8.0);
            if snapshot.libraries.is_empty() {
                ui.secondary("No movie or TV libraries were found on this server.");
            }
            for chunk in snapshot.libraries.chunks(per_row(ui, 260.0)) {
                ui.horizontal(|ui| {
                    for library in chunk {
                        if library_card(ui, state, library, 260.0) {
                            actions.push(Action::OpenLibrary {
                                source: source.to_string(),
                                library: library.id.clone(),
                            });
                        }
                        ui.space(CARD_GAP);
                    }
                });
                ui.space(10.0);
            }
            ui.space(24.0);
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn library_view(
    ui: &mut Ui,
    rect: Rect,
    source: &str,
    library_id: &str,
    source_name: &str,
    snapshot: Option<&JellyfinSnapshot>,
    state: &mut JellyfinUi,
    actions: &mut Vec<Action>,
) {
    let library = snapshot.and_then(|snapshot| {
        snapshot.libraries.iter().find(|library| library.id == library_id)
    });
    let title = library.map(|library| library.name.as_str()).unwrap_or("Library");
    let back_label = source_name.to_string();
    let back_clicked = page_header(ui, rect, Some(&back_label), title, |_| {});
    if back_clicked {
        actions.push(Action::OpenServer { source: source.to_string() });
    }
    if let Some(library) = library {
        let body = body_rect(rect);
        ui.in_rect("jellyfin.library.body", body, |ui| {
            ScrollArea::new().id("jellyfin.library.scroll").show(ui, |ui| {
                if library.items.is_empty() {
                    ui.secondary("Nothing in this library yet.");
                    return;
                }
                let card_w = fit_card_width(ui.available_width());
                for chunk in library.items.chunks(per_row(ui, card_w)) {
                    ui.horizontal(|ui| {
                        for item in chunk {
                            if item_card(ui, state, item, card_w) {
                                if item.is_series() {
                                    actions.push(Action::OpenSeries {
                                        source: source.to_string(),
                                        series: item.id.clone(),
                                    });
                                } else {
                                    actions.push(play_action(source, item));
                                }
                            }
                            ui.space(CARD_GAP);
                        }
                    });
                    ui.space(6.0);
                }
                ui.space(24.0);
            });
        });
    } else {
        // Header back click is handled by the app via the back label below.
        let body = body_rect(rect);
        ui.in_rect("jellyfin.library.missing", body, |ui| {
            ui.secondary("This library is no longer in the cached snapshot.");
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn series_view(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    source: &str,
    series_id: &str,
    state: &mut JellyfinUi,
    actions: &mut Vec<Action>,
) {
    let detail = shared.jellyfin.detail(source, series_id);
    let title = match &detail {
        Some(DetailState::Ready(_)) => shared
            .jellyfin
            .snapshot(source)
            .and_then(|snapshot| {
                snapshot
                    .libraries
                    .iter()
                    .flat_map(|library| library.items.iter())
                    .find(|item| item.id == series_id)
                    .map(|item| item.name.clone())
            })
            .unwrap_or_else(|| "Series".to_string()),
        _ => "Series".to_string(),
    };
    let back_clicked = page_header(ui, rect, Some("Server"), &title, |ui| {
        ui.horizontal_right(|ui| {
            if ui.add(Button::new("Refresh").small()).clicked() {
                actions.push(Action::Refresh { source: source.to_string() });
            }
        });
    });
    if back_clicked {
        actions.push(Action::OpenServer { source: source.to_string() });
    }
    let body = body_rect(rect);
    ui.in_rect("jellyfin.series.body", body, |ui| {
        ScrollArea::new().id("jellyfin.series.scroll").show(ui, |ui| match detail {
            Some(DetailState::Ready(detail)) => {
                if detail.seasons.is_empty() {
                    ui.secondary("No episodes are listed for this series.");
                }
                for season in &detail.seasons {
                    ui.horizontal(|ui| {
                        if ui.add(Button::new(&season.name).plain().small()).clicked() {
                            actions.push(Action::OpenSeason {
                                source: source.to_string(),
                                series: series_id.to_string(),
                                season: season.id.clone(),
                            });
                        }
                        if season.index > 0 {
                            ui.secondary(&format!("{} episodes", season.episodes.len()));
                        }
                    });
                    ui.space(4.0);
                    for (index, episode) in season.episodes.iter().enumerate() {
                        episode_row(ui, state, episode, index, source, actions);
                    }
                    ui.space(14.0);
                }
                ui.space(16.0);
            }
            Some(DetailState::Failed(error)) => {
                ui.secondary(&format!("Could not load this series: {error}"));
            }
            _ => {
                ui.secondary("Loading episodes…");
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn season_view(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    source: &str,
    series_id: &str,
    season_id: &str,
    state: &mut JellyfinUi,
    actions: &mut Vec<Action>,
) {
    let detail = shared.jellyfin.detail(source, series_id);
    let season = match &detail {
        Some(DetailState::Ready(detail)) => {
            detail.seasons.iter().find(|season| season.id == season_id)
        }
        _ => None,
    };
    let title = season.map(|season| season.name.as_str()).unwrap_or("Season");
    let back_clicked = page_header(ui, rect, Some("Series"), title, |ui| {
        ui.horizontal_right(|ui| {
            if ui.add(Button::new("Refresh").small()).clicked() {
                actions.push(Action::Refresh { source: source.to_string() });
            }
        });
    });
    if back_clicked {
        actions.push(Action::OpenSeries {
            source: source.to_string(),
            series: series_id.to_string(),
        });
    }
    let body = body_rect(rect);
    ui.in_rect("jellyfin.season.body", body, |ui| {
        ScrollArea::new().id("jellyfin.season.scroll").show(ui, |ui| {
            let Some(season) = season else {
                ui.secondary("Loading episodes…");
                return;
            };
            for (index, episode) in season.episodes.iter().enumerate() {
                episode_row(ui, state, episode, index, source, actions);
            }
            ui.space(24.0);
        });
    });
}

fn play_action(source: &str, item: &JfItem) -> Action {
    Action::Play {
        source: source.to_string(),
        item_id: item.id.clone(),
        title: item.name.clone(),
    }
}

fn episode_row(
    ui: &mut Ui,
    state: &mut JellyfinUi,
    episode: &JfItem,
    index: usize,
    source: &str,
    actions: &mut Vec<Action>,
) {
    let full_width = ui.available_width();
    let row_w = full_width.max(180.0);
    let r = ui.allocate_response(vec2(row_w, 86.0), Sense::Press);
    if let Some(node) = ui.access(r.id, Role::Button, r.rect) {
        node.label(&episode.name);
    }
    ui.ctx.focusable(r.id);
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui.ctx.animate_bool(r.id.with("h"), r.hovered, Tuning::SNAP);
    let dark = ui.surface.darkness() > 0.5;
    let zebra = if index.is_multiple_of(2) {
        if dark { Color::white(0.032) } else { Color::black(0.032) }
    } else {
        Color::white(0.0)
    };
    let hover_fill = if dark { Color::white(0.045) } else { Color::black(0.04) };
    let text_color = ui.surface.text_color();
    let faded = text_color.fade(0.6);
    let dim = text_color.fade(0.35);
    let placeholder = if dark { Color::white(0.07) } else { Color::black(0.06) };
    let accent = ui.ctx.theme.accent;
    let thumb = Rect::from_min_size(
        r.rect.min + vec2(6.0, (86.0 - 66.0) * 0.5),
        vec2(118.0, 66.0),
    );
    let title_style = TextStyle::new(13.0).weight(Weight::Medium);
    let detail_style = TextStyle::new(11.5);
    let label = if episode.index_number.unwrap_or(0) > 0 {
        format!("{} · {}", episode.episode_label(), episode.name)
    } else {
        episode.name.clone()
    };
    let meta = episode_meta(episode);
    let text_w = (row_w - 142.0).max(80.0);
    let title = ellipsize(ui.ctx, &label, &title_style, text_w);
    let detail = ellipsize(ui.ctx, &meta, &detail_style, text_w);
    let title_layout = ui.layout_text(&title, &title_style);
    let detail_layout = ui.layout_text(&detail, &detail_style);
    let image = state.thumbnail(ui.ctx, episode.image_path.as_deref());
    let fraction = if episode.user_data.played {
        1.0
    } else {
        episode.user_data.progress_fraction(episode.runtime_seconds)
    };
    let mut p = ui.painter();
    p.fill(r.rect, 8.0, zebra);
    p.fill(r.rect, 8.0, hover_fill.fade(hover));
    p.fill(thumb, 6.0, placeholder);
    if let Some((id, width, height)) = image {
        p.image(thumb, 6.0, id, artwork::cover_uv(width, height, thumb), Color::WHITE);
    } else {
        p.icon(thumb.center(), 20.0, Icon::Play, dim);
    }
    artwork::progress_strip(&mut p, thumb, fraction, accent);
    p.text(
        vec2(thumb.max.x + 14.0, r.rect.min.y + 18.0),
        &title_layout,
        text_color,
    );
    p.text(
        vec2(thumb.max.x + 14.0, r.rect.min.y + 38.0),
        &detail_layout,
        faded,
    );
    if let Some(overview) = &episode.overview {
        let overview = ellipsize(ui.ctx, overview, &TextStyle::new(11.0), text_w);
        let layout = ui.layout_text(&overview, &TextStyle::new(11.0));
        ui.painter().text(
            vec2(thumb.max.x + 14.0, r.rect.min.y + 56.0),
            &layout,
            dim,
        );
    }
    // Right-click opens the played-state menu instead of an always-visible
    // button, keeping the row clean.
    if let Some(pos) = r.secondary_clicked.then_some(r.pointer).flatten() {
        ui.ctx.set(
            episode_menu_id().with("state"),
            EpisodeMenuState {
                source: source.to_string(),
                item_id: episode.id.clone(),
                pos,
            },
        );
        ui.ctx.set_popup(episode_menu_id(), true);
    }
    if r.clicked {
        actions.push(play_action(source, episode));
    }
}

fn episode_meta(episode: &JfItem) -> String {
    let mut parts = Vec::new();
    if episode.runtime_seconds > 0.0 {
        let minutes = (episode.runtime_seconds / 60.0).round() as i64;
        parts.push(format!("{minutes} min"));
    }
    if episode.user_data.played {
        parts.push("Played".to_string());
    } else if episode.user_data.position_seconds > 5.0 {
        parts.push(format!(
            "Resume at {}",
            crate::ui::format_time(episode.user_data.position_seconds)
        ));
    }
    if parts.is_empty()
        && let Some(overview) = &episode.overview
    {
        parts.push(ellipsize_text(overview, 78));
    }
    parts.join(" · ")
}

fn ellipsize_text(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let chunk: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{chunk}…")
    } else {
        chunk
    }
}

/// One thumbnail card for a Jellyfin item; also used by the library page's
/// home and continue-watching sections. Returns true when clicked.
#[allow(clippy::too_many_arguments)]
pub(crate) fn item_card(ui: &mut Ui, state: &mut JellyfinUi, item: &JfItem, card_w: f32) -> bool {
    let thumb_h = card_w * 9.0 / 16.0;
    let r = ui.allocate_response(vec2(card_w, thumb_h + LABEL_H), Sense::Click);
    if let Some(node) = ui.access(r.id, Role::Button, r.rect) {
        node.label(&item.name);
    }
    ui.ctx.focusable(r.id);
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let grow = 1.0 + 0.05 * ui.ctx.animate_bool(r.id.with("hover"), r.hovered, Tuning::SNAP);
    let thumb = Rect::from_center_size(
        r.rect.center() - vec2(0.0, LABEL_H * 0.5),
        vec2(card_w * grow, thumb_h * grow),
    );
    let title_style = TextStyle::new(13.0).weight(Weight::Medium);
    let detail_style = TextStyle::new(11.5);
    let detail_text = card_detail(item);
    let title = ellipsize(ui.ctx, &item.name, &title_style, card_w);
    let detail = ellipsize(ui.ctx, &detail_text, &detail_style, card_w);
    let title_layout = ui.layout_text(&title, &title_style);
    let detail_layout = ui.layout_text(&detail, &detail_style);
    let image = state.thumbnail(ui.ctx, item.image_path.as_deref());
    let dark = ui.surface.darkness() > 0.5;
    let placeholder = if dark { Color::white(0.07) } else { Color::black(0.06) };
    let text_color = ui.surface.text_color();
    let dim = text_color.fade(0.35);
    let faded = text_color.fade(0.6);
    let accent = ui.ctx.theme.accent;
    let fraction = if item.user_data.played {
        1.0
    } else {
        item.user_data.progress_fraction(item.runtime_seconds)
    };
    let mut p = ui.painter();
    p.fill(thumb, 8.0, placeholder);
    if let Some((id, width, height)) = image {
        p.image(thumb, 8.0, id, artwork::cover_uv(width, height, thumb), Color::WHITE);
    } else {
        p.icon(
            thumb.center(),
            26.0,
            if item.is_series() { Icon::Layers } else { Icon::Play },
            dim,
        );
    }
    artwork::progress_strip(&mut p, thumb, fraction, accent);
    p.text(
        vec2(r.rect.min.x, r.rect.min.y + thumb_h + 7.0),
        &title_layout,
        text_color,
    );
    p.text(
        vec2(r.rect.min.x, r.rect.min.y + thumb_h + 27.0),
        &detail_layout,
        faded,
    );
    r.clicked
}

fn card_detail(item: &JfItem) -> String {
    let mut parts = Vec::new();
    if item.is_series() {
        parts.push("Series".to_string());
    }
    if let Some(year) = item.year {
        parts.push(year.to_string());
    }
    if item.runtime_seconds > 0.0 && !item.is_series() {
        let minutes = (item.runtime_seconds / 60.0).round() as i64;
        parts.push(format!("{minutes} min"));
    }
    if item.user_data.played {
        parts.push("Played".to_string());
    } else if item.user_data.position_seconds > 5.0 {
        parts.push(format!(
            "Resume at {}",
            crate::ui::format_time(item.user_data.position_seconds)
        ));
    }
    if parts.is_empty() {
        parts.push(if item.is_episode() {
            item.series_name.clone().unwrap_or_default()
        } else {
            item.kind.clone()
        });
    }
    parts.join(" · ")
}

/// A wide tile for a server library with a thumbnail taken from its first
/// downloaded item poster; also used by the library page's home section.
/// Returns true when clicked.
pub(crate) fn library_card(
    ui: &mut Ui,
    state: &mut JellyfinUi,
    library: &crate::jellyfin::JfLibrary,
    width: f32,
) -> bool {
    let r = ui.allocate_response(vec2(width, 86.0), Sense::Click);
    if let Some(node) = ui.access(r.id, Role::Button, r.rect) {
        node.label(&library.name);
    }
    ui.ctx.focusable(r.id);
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui.ctx.animate_bool(r.id.with("h"), r.hovered, Tuning::SNAP);
    let dark = ui.surface.darkness() > 0.5;
    let fill = if dark {
        Color::white(0.05 + 0.05 * hover)
    } else {
        Color::black(0.04 + 0.03 * hover)
    };
    let (tile_top, tile_bottom, glyph) = if dark {
        (Color::hex(0x5A5A5E), Color::hex(0x2C2C2E), Color::WHITE)
    } else {
        (Color::hex(0xEAEAEC), Color::hex(0xBEC0C4), Color::gray(0.28))
    };
    let text_color = ui.surface.text_color();
    let placeholder = if dark { Color::white(0.07) } else { Color::black(0.06) };
    let thumb = Rect::from_min_size(r.rect.min + vec2(6.0, 6.0), vec2(112.0, 74.0));
    // The first item that has a downloaded poster stands in for the library.
    let image = library
        .items
        .iter()
        .find_map(|item| item.image_path.as_deref())
        .and_then(|path| state.thumbnail(ui.ctx, Some(path)));
    let label_st = TextStyle::new(13.5).weight(Weight::Semibold);
    let text_w = (width - thumb.width() - 30.0).max(60.0);
    let label = ellipsize(ui.ctx, &library.name, &label_st, text_w);
    let label_layout = ui.layout_text(&label, &label_st);
    let caption = format!("{} items", library.items.len());
    let caption_layout = ui.layout_text(&caption, &TextStyle::new(11.5));
    let mut p = ui.painter();
    p.fill(r.rect, 10.0, fill);
    p.fill(thumb, 8.0, placeholder);
    if let Some((id, img_w, img_h)) = image {
        p.image(thumb, 8.0, id, artwork::cover_uv(img_w, img_h, thumb), Color::WHITE);
    } else {
        p.gradient(thumb, 8.0, tile_top, tile_bottom, vec2(0.0, 1.0));
        p.icon(thumb.center(), 20.0, Icon::Layers, glyph);
    }
    let text_x = thumb.max.x + 14.0;
    p.text(
        vec2(text_x, r.rect.center().y - label_layout.size.y - 2.0),
        &label_layout,
        text_color,
    );
    p.text(
        vec2(text_x, r.rect.center().y + 2.0),
        &caption_layout,
        text_color.fade(0.6),
    );
    r.clicked
}

fn fit_card_width(available: f32) -> f32 {
    ((available - CARD_GAP * 3.0) / 4.0).clamp(160.0, 300.0)
}

fn per_row(ui: &mut Ui, card_w: f32) -> usize {
    (((ui.available_width() + CARD_GAP) / (card_w + CARD_GAP)).floor() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jellyfin::JfUserData;

    fn episode(index: i32, watched: bool) -> JfItem {
        JfItem {
            id: format!("ep{index}"),
            name: format!("Episode {index}"),
            kind: "Episode".to_string(),
            overview: Some("A short overview of the episode.".to_string()),
            year: Some(2024),
            runtime_seconds: 1420.0,
            image_tag: None,
            image_path: None,
            user_data: JfUserData {
                position_seconds: if watched { 0.0 } else { 300.0 },
                played: watched,
                played_percentage: None,
            },
            series_id: Some("series".to_string()),
            series_name: Some("Frieren".to_string()),
            season_id: Some("season".to_string()),
            season_name: Some("Season 1".to_string()),
            index_number: Some(index),
            parent_index_number: Some(1),
        }
    }

    #[test]
    fn cards_and_rows_render_without_actions() {
        let mut ctx = Context::new();
        for t in 0..8_i32 {
            ctx.begin_frame(vec2(1200.0, 800.0), 1.0, t as f64 / 60.0, &[]);
            let area = rect(0.0, 0.0, 1200.0, 800.0);
            let layer = ctx.layer(Id::new("jellyfin.test"), Order::Background);
            let mut state = JellyfinUi::default();
            let mut actions = Vec::new();
            {
                let mut ui = Ui::new(&mut ctx, layer, Id::new("jellyfin.test.ui"), area);
                let movie = episode(1, false);
            assert!(!item_card(&mut ui, &mut state, &movie, 280.0));
            let library = crate::jellyfin::JfLibrary {
                id: "lib".to_string(),
                name: "Movies".to_string(),
                items: vec![episode(1, false)],
            };
            assert!(!library_card(&mut ui, &mut state, &library, 260.0));
                episode_row(&mut ui, &mut state, &episode(2, true), 0, "jf1", &mut actions);
            }
            assert!(actions.is_empty());
            ctx.end_frame();
        }
    }
}

