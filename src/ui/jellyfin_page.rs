//! Jellyfin browsing: server overview, libraries, series details and seasons.
//! The page reads cached snapshots from `JellyfinStore`; network refreshes and
//! detail fetches happen in the store's background workers.

use crate::jellyfin::{DetailState, JfItem, JfSeason, JfSeriesDetail, JellyfinSnapshot, JellyfinStatus};
use crate::state::Shared;
use crate::ui::{artwork, ellipsize, strip};
use crate::ui::split_button::{Glyph, SplitButton};
use rust_glass::accessibility::Role;
use rust_glass::prelude::*;
use rust_glass::widgets::button::Button;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const CARD_GAP: f32 = 14.0;
const LABEL_H: f32 = 48.0;
const HEADER_H: f32 = 64.0;

/// The thumbnail height for a card of `width`, at 16:9.
fn thumb_h(card_w: f32) -> f32 {
    card_w * 9.0 / 16.0
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Server { source: String },
    Library { source: String, library: String },
    Series { source: String, series: String },
    Season { source: String, series: String, season: String },
    Movie { source: String, library: String, movie: String },
}

impl View {
    pub fn source(&self) -> &str {
        match self {
            Self::Server { source }
            | Self::Library { source, .. }
            | Self::Series { source, .. }
            | Self::Season { source, .. }
            | Self::Movie { source, .. } => source,
        }
    }
}

pub enum Action {
    OpenServer { source: String },
    OpenLibrary { source: String, library: String },
    OpenSeries { source: String, series: String },
    OpenSeason { source: String, series: String, season: String },
    OpenMovie { source: String, library: String, movie: String },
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
        View::Movie { source, library, movie } => {
            movie_view(ui, rect, shared, source, library, movie, state, actions);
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
            vec2(header.max.x - 240.0, title_center - 19.0),
            vec2(240.0, 38.0),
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
    // The page carries the source's own name, the same label the sidebar
    // and the browse tab show, so renaming a source follows it everywhere.
    let title = source_name.to_string();
    let _ = page_header(ui, rect, None, &title, |ui| {
        ui.horizontal_right(|ui| {
            // The + button: one control that parts into the server's actions.
            let drops = [
                (Glyph::Reload, Color::BLUE),
                (Glyph::Icon(Icon::Pencil), Color::ORANGE),
                (Glyph::Icon(Icon::Trash), Color::RED),
            ];
            match SplitButton::new(Icon::Plus, &drops).show(ui) {
                Some(0) => actions.push(Action::Refresh { source: source.to_string() }),
                Some(1) => actions.push(Action::Edit { source: source.to_string() }),
                Some(2) => actions.push(Action::Remove { source: source.to_string() }),
                _ => {}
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
            let card_w = library_card_width(ui.available_width());
            for chunk in snapshot.libraries.chunks(per_row(ui, card_w)) {
                ui.horizontal(|ui| {
                    for library in chunk {
                        if library_card(ui, state, library, card_w) {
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
                                    actions.push(Action::OpenMovie {
                                        source: source.to_string(),
                                        library: library_id.to_string(),
                                        movie: item.id.clone(),
                                    });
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

/// One series, in the shape of the local library's series page: a
/// full-width hero of the artwork fading into the page, the title and
/// details over the fade, a resume pill, then the seasons and their
/// episodes.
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
    let snapshot = shared.jellyfin.snapshot(source);
    let item = snapshot.as_ref().and_then(|snapshot| {
        snapshot
            .libraries
            .iter()
            .flat_map(|library| library.items.iter())
            .find(|item| item.id == series_id)
    });
    let dark = ui.surface.darkness() > 0.5;
    let background = if dark { Color::hex(0x181818) } else { Color::hex(0xF6F6F6) };
    // The hero grows with the width so the cover crop stays the same shape
    // at every window size, but never takes more than about half of the
    // page height — a wide, short window must not swallow the content.
    let hero_h = (rect.width() * 0.385)
        .clamp(260.0, 520.0)
        .min((rect.height() * 0.55).max(260.0));
    let hero = Rect::from_min_size(rect.min, vec2(rect.width(), hero_h));
    let placeholder = if dark { Color::white(0.05) } else { Color::black(0.05) };

    // The hero shows the first episode's art once the detail is in, with
    // the series poster standing in until then.
    let hero_image = match &detail {
        Some(DetailState::Ready(detail)) => detail
            .seasons
            .iter()
            .flat_map(|season| season.episodes.iter())
            .find_map(|episode| episode.image_path.clone()),
        _ => None,
    }
    .or_else(|| item.and_then(|item| item.image_path.clone()));
    let texture = hero_image.and_then(|path| state.thumbnail(ui.ctx, Some(&path)));
    let title_st = TextStyle::new(28.0).weight(Weight::Bold);
    let title = item.map(|item| item.name.clone()).unwrap_or_else(|| "Series".to_string());
    let title_layout = ui.layout_text(&title, &title_st);
    let meta_st = TextStyle::new(12.5).weight(Weight::Medium);
    let meta = match &detail {
        Some(DetailState::Ready(detail)) => series_meta(item, detail),
        _ => item
            .and_then(|item| item.year.map(|year| year.to_string()))
            .unwrap_or_default(),
    };
    let meta = ellipsize(ui.ctx, &meta, &meta_st, rect.width() - 68.0);
    let meta_layout = ui.layout_text(&meta, &meta_st);
    let pill_st = TextStyle::new(13.5).weight(Weight::Semibold);
    let float_st = TextStyle::new(12.5).weight(Weight::Medium);
    let back_layout = ui.layout_text("Server", &float_st);
    let refresh_layout = ui.layout_text("Refresh", &float_st);
    let target = match &detail {
        Some(DetailState::Ready(detail)) => series_resume_target(detail),
        _ => None,
    };
    let resume_label = match &target {
        Some((episode, true)) => {
            format!("Resume {}", crate::ui::format_time(episode.user_data.position_seconds))
        }
        Some(_) => "Play".to_string(),
        None => String::new(),
    };
    let resume_layout = ui.layout_text(&resume_label, &pill_st);

    // The text block is laid out from the bottom edge with explicit gaps so
    // nothing ever touches.
    let pad = 34.0;
    let pill_h = 38.0;
    let pill_y = hero.max.y - 18.0 - pill_h;
    let pill = Rect::from_min_size(vec2(hero.min.x + pad, pill_y), vec2(196.0, pill_h));
    let meta_y = pill_y - 10.0 - meta_layout.size.y;
    let title_y = meta_y - 12.0 - title_layout.size.y;

    // Floating controls over the art, inset by the padding.
    let back_hit = Rect::from_min_size(hero.min + vec2(18.0, 15.0), vec2(84.0, 30.0));
    let back = ui.interact(ui.make_id("jellyfin.series.back"), back_hit, Sense::Click);
    if let Some(node) = ui.access(back.id, Role::Button, back_hit) {
        node.label("Back to Server");
    }
    if back.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    // The chip hugs its label: even padding on both ends, no trailing gap.
    let refresh_w = 32.0 + refresh_layout.size.x;
    let refresh_hit = Rect::from_min_size(
        vec2(hero.max.x - 18.0 - refresh_w, hero.min.y + 15.0),
        vec2(refresh_w, 30.0),
    );
    let refresh = ui.interact(ui.make_id("jellyfin.series.refresh"), refresh_hit, Sense::Click);
    if let Some(node) = ui.access(refresh.id, Role::Button, refresh_hit) {
        node.label("Refresh");
    }
    if refresh.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let resume = target.is_some().then(|| {
        let r = ui.interact(ui.make_id("jellyfin.series.resume"), pill, Sense::Click);
        if let Some(node) = ui.access(r.id, Role::Button, pill) {
            node.label(&resume_label);
        }
        ui.ctx.focusable(r.id);
        if r.hovered {
            ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
        }
        r
    });
    let lift = resume
        .as_ref()
        .map_or(0.0, |resume| ui.ctx.animate_bool(resume.id.with("h"), resume.hovered, Tuning::SNAP));
    if back.clicked {
        actions.push(Action::OpenServer { source: source.to_string() });
    }
    if refresh.clicked {
        actions.push(Action::Refresh { source: source.to_string() });
    }
    if let (Some(resume), Some((episode, _))) = (resume.as_ref(), target.as_ref())
        && resume.clicked
    {
        actions.push(play_action(source, episode));
    }

    let scrim = Color::BLACK.alpha(0.45);
    let fade_h = (hero.height() * 0.65).min(260.0);
    let fade = Rect::from_min_size(
        vec2(hero.min.x, hero.max.y - fade_h),
        vec2(hero.width(), fade_h),
    );
    let mut p = ui.painter();
    p.fill(hero, 0.0, placeholder);
    // The art fills the banner's width at its own aspect ratio; the
    // overflow past the banner's capped height is cropped, never stretched.
    if let Some((image, width, height)) = &texture {
        p.image(hero, 0.0, *image, artwork::cover_uv(*width, *height, hero), Color::WHITE);
    } else {
        p.icon(hero.center(), 44.0, Icon::Layers, Color::WHITE.fade(0.3));
    }
    // The fade that the title, details and buttons sit on.
    p.gradient(fade, 0.0, Color::BLACK.alpha(0.0), Color::BLACK.alpha(0.6), vec2(0.0, 1.0));
    p.gradient(fade, 0.0, Color::BLACK.alpha(0.0), background, vec2(0.0, 1.0));
    // Floating controls over the art.
    p.fill(back_hit, Corner::Capsule, scrim);
    p.icon(vec2(back_hit.min.x + 16.0, back_hit.center().y), 12.0, Icon::ChevronLeft, Color::WHITE);
    p.text(
        vec2(back_hit.min.x + 26.0, back_hit.center().y - back_layout.size.y * 0.5),
        &back_layout,
        Color::WHITE,
    );
    p.fill(refresh_hit, Corner::Capsule, scrim);
    p.text(
        vec2(refresh_hit.min.x + 16.0, refresh_hit.center().y - refresh_layout.size.y * 0.5),
        &refresh_layout,
        Color::WHITE,
    );
    // Title and details over the fade.
    p.text(vec2(hero.min.x + pad, title_y), &title_layout, Color::WHITE);
    p.text(
        vec2(hero.min.x + pad, title_y + title_layout.size.y + 8.0),
        &meta_layout,
        Color::WHITE.fade(0.8),
    );
    // The resume pill.
    if target.is_some() {
        p.fill(pill, 19.0, Color::WHITE.alpha((0.9 + 0.1 * lift).min(1.0)));
        p.text_centered(pill, &resume_layout, Color::hex(0x141414), 1.0);
    }
    // The scrolled content below the hero: the seasons and their episodes.
    let list = Rect::from_min_size(
        vec2(rect.min.x, hero.max.y),
        vec2(rect.width(), (rect.height() - hero_h).max(0.0)),
    );
    ui.in_rect("jellyfin.series.body", list, |ui| {
        ScrollArea::new().id("jellyfin.series.scroll").show(ui, |ui| match detail {
            Some(DetailState::Ready(detail)) => {
                if detail.seasons.is_empty() {
                    ui.secondary("No episodes are listed for this series.");
                }
                let card_w = fit_card_width(ui.available_width());
                for season in &detail.seasons {
                    // The season's name opens its own page, where the
                    // episodes line up vertically.
                    if season_header(ui, season) {
                        actions.push(Action::OpenSeason {
                            source: source.to_string(),
                            series: series_id.to_string(),
                            season: season.id.clone(),
                        });
                    }
                    ui.space(6.0);
                    // The episodes slide sideways, one strip per season.
                    ui.scope_id(Id::new(("jellyfin.season", season.id.as_str())), |ui| {
                        strip::hstrip(
                            ui,
                            "jellyfin.episodes",
                            season.episodes.len(),
                            card_w,
                            CARD_GAP,
                            thumb_h(card_w),
                            |ui, index| {
                                if item_card(ui, state, &season.episodes[index], card_w) {
                                    actions.push(play_action(source, &season.episodes[index]));
                                }
                            },
                        );
                    });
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

/// The season's name above its strip of episode cards. Clicking opens the
/// season's own page, where the episodes line up vertically.
fn season_header(ui: &mut Ui, season: &JfSeason) -> bool {
    let st = TextStyle::new(14.0).weight(Weight::Semibold);
    let count = if season.index > 0 {
        format!("{} episodes", season.episodes.len())
    } else {
        String::new()
    };
    let name = ellipsize(ui.ctx, &season.name, &st, (ui.available_width() - 150.0).max(60.0));
    let name_layout = ui.layout_text(&name, &st);
    let count_layout = ui.layout_text(&count, &TextStyle::new(11.5));
    let r = ui.allocate_response(vec2(ui.available_width(), 28.0), Sense::Click);
    if let Some(node) = ui.access(r.id, Role::Button, r.rect) {
        node.label(&season.name);
    }
    ui.ctx.focusable(r.id);
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui.ctx.animate_bool(r.id.with("h"), r.hovered, Tuning::SNAP);
    let fill = ui.surface.fill_color().fade(hover * 0.5);
    let text_color = ui.surface.text_color();
    let mut p = ui.painter();
    p.fill(r.rect, 6.0, fill);
    p.text(
        vec2(r.rect.min.x + 4.0, r.rect.center().y - name_layout.size.y * 0.5),
        &name_layout,
        text_color,
    );
    if !count.is_empty() {
        p.text(
            vec2(
                r.rect.min.x + 4.0 + name_layout.size.x + 10.0,
                r.rect.center().y - count_layout.size.y * 0.5,
            ),
            &count_layout,
            text_color.fade(0.6),
        );
    }
    r.clicked
}

/// The details line under a hero title: year, season and episode counts.
fn series_meta(item: Option<&JfItem>, detail: &JfSeriesDetail) -> String {
    let mut parts = Vec::new();
    if let Some(year) = item.and_then(|item| item.year) {
        parts.push(year.to_string());
    }
    let seasons = detail.seasons.len();
    if seasons > 0 {
        parts.push(if seasons == 1 { "1 season".into() } else { format!("{seasons} seasons") });
    }
    let episodes: usize = detail.seasons.iter().map(|season| season.episodes.len()).sum();
    if episodes > 0 {
        parts.push(if episodes == 1 { "1 episode".into() } else { format!("{episodes} episodes") });
    }
    parts.join("  ·  ")
}

/// The episode to offer for a series: the first one in progress, else the
/// first unwatched one, else the first episode for a rewatch. Returns the
/// episode and whether it is being resumed.
fn series_resume_target(detail: &JfSeriesDetail) -> Option<(&JfItem, bool)> {
    let episodes = || detail.seasons.iter().flat_map(|season| season.episodes.iter());
    for episode in episodes() {
        let data = &episode.user_data;
        let in_progress = !data.played
            && data.position_seconds >= 5.0
            && (episode.runtime_seconds <= 0.0
                || data.position_seconds < episode.runtime_seconds * 0.96);
        if in_progress {
            return Some((episode, true));
        }
    }
    for episode in episodes() {
        if !episode.user_data.played {
            return Some((episode, false));
        }
    }
    episodes().next().map(|episode| (episode, false))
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
    let back_clicked = page_header(ui, rect, Some("Series"), title, |_| {});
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
                ui.space(6.0);
            }
            ui.space(24.0);
        });
    });
}

/// One movie, in the shape of the local library's series page: a hero of
/// the artwork fading into the page, the title and details over the fade,
/// a play or resume pill, then the overview.
#[allow(clippy::too_many_arguments)]
fn movie_view(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    source: &str,
    library_id: &str,
    movie_id: &str,
    state: &mut JellyfinUi,
    actions: &mut Vec<Action>,
) {
    let snapshot = shared.jellyfin.snapshot(source);
    let item = snapshot.as_ref().and_then(|snapshot| {
        snapshot
            .libraries
            .iter()
            .find(|library| library.id == library_id)
            .and_then(|library| library.items.iter().find(|item| item.id == movie_id))
            .or_else(|| snapshot.resume.iter().find(|item| item.id == movie_id))
    });
    let Some(item) = item else {
        if page_header(ui, rect, Some("Server"), "Movie", |_| {}) {
            actions.push(Action::OpenServer { source: source.to_string() });
        }
        let body = body_rect(rect);
        ui.in_rect("jellyfin.movie.missing", body, |ui| {
            ui.secondary("This movie is no longer in the cached snapshot.");
        });
        return;
    };
    let dark = ui.surface.darkness() > 0.5;
    let background = if dark { Color::hex(0x181818) } else { Color::hex(0xF6F6F6) };
    // The hero grows with the width so the cover crop stays the same shape
    // at every window size, but never takes more than about half of the
    // page height — a wide, short window must not swallow the content.
    let hero_h = (rect.width() * 0.385)
        .clamp(260.0, 520.0)
        .min((rect.height() * 0.55).max(260.0));
    let hero = Rect::from_min_size(rect.min, vec2(rect.width(), hero_h));
    let placeholder = if dark { Color::white(0.05) } else { Color::black(0.05) };

    let texture = item.image_path.as_deref().and_then(|path| state.thumbnail(ui.ctx, Some(path)));
    let title_st = TextStyle::new(28.0).weight(Weight::Bold);
    let title_layout = ui.layout_text(&item.name, &title_st);
    let meta_st = TextStyle::new(12.5).weight(Weight::Medium);
    let meta = movie_meta(item);
    let meta = ellipsize(ui.ctx, &meta, &meta_st, rect.width() - 68.0);
    let meta_layout = ui.layout_text(&meta, &meta_st);
    let pill_st = TextStyle::new(13.5).weight(Weight::Semibold);
    let float_st = TextStyle::new(12.5).weight(Weight::Medium);
    let back_layout = ui.layout_text("Library", &float_st);
    let data = &item.user_data;
    let resuming = !data.played
        && data.position_seconds >= 5.0
        && (item.runtime_seconds <= 0.0 || data.position_seconds < item.runtime_seconds * 0.96);
    let resume_label = if resuming {
        format!("Resume {}", crate::ui::format_time(data.position_seconds))
    } else {
        "Play".to_string()
    };
    let resume_layout = ui.layout_text(&resume_label, &pill_st);

    // The text block is laid out from the bottom edge with explicit gaps so
    // nothing ever touches.
    let pad = 34.0;
    let pill_h = 38.0;
    let pill_y = hero.max.y - 18.0 - pill_h;
    let pill = Rect::from_min_size(vec2(hero.min.x + pad, pill_y), vec2(196.0, pill_h));
    let meta_y = pill_y - 10.0 - meta_layout.size.y;
    let title_y = meta_y - 12.0 - title_layout.size.y;

    // Floating controls over the art, inset by the padding.
    let back_hit = Rect::from_min_size(hero.min + vec2(18.0, 15.0), vec2(84.0, 30.0));
    let back = ui.interact(ui.make_id("jellyfin.movie.back"), back_hit, Sense::Click);
    if let Some(node) = ui.access(back.id, Role::Button, back_hit) {
        node.label("Back to Library");
    }
    if back.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let resume = ui.interact(ui.make_id("jellyfin.movie.resume"), pill, Sense::Click);
    if let Some(node) = ui.access(resume.id, Role::Button, pill) {
        node.label(&resume_label);
    }
    ui.ctx.focusable(resume.id);
    if resume.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let lift = ui.ctx.animate_bool(resume.id.with("h"), resume.hovered, Tuning::SNAP);
    if back.clicked {
        actions.push(Action::OpenLibrary {
            source: source.to_string(),
            library: library_id.to_string(),
        });
    }
    if resume.clicked {
        actions.push(play_action(source, item));
    }

    let scrim = Color::BLACK.alpha(0.45);
    let fade_h = (hero.height() * 0.65).min(260.0);
    let fade = Rect::from_min_size(
        vec2(hero.min.x, hero.max.y - fade_h),
        vec2(hero.width(), fade_h),
    );
    let mut p = ui.painter();
    p.fill(hero, 0.0, placeholder);
    // The art fills the banner's width at its own aspect ratio; the
    // overflow past the banner's capped height is cropped, never stretched.
    if let Some((image, width, height)) = &texture {
        p.image(hero, 0.0, *image, artwork::cover_uv(*width, *height, hero), Color::WHITE);
    } else {
        p.icon(hero.center(), 44.0, Icon::Play, Color::WHITE.fade(0.3));
    }
    // The fade that the title, details and buttons sit on.
    p.gradient(fade, 0.0, Color::BLACK.alpha(0.0), Color::BLACK.alpha(0.6), vec2(0.0, 1.0));
    p.gradient(fade, 0.0, Color::BLACK.alpha(0.0), background, vec2(0.0, 1.0));
    // Floating controls over the art.
    p.fill(back_hit, Corner::Capsule, scrim);
    p.icon(vec2(back_hit.min.x + 16.0, back_hit.center().y), 12.0, Icon::ChevronLeft, Color::WHITE);
    p.text(
        vec2(back_hit.min.x + 26.0, back_hit.center().y - back_layout.size.y * 0.5),
        &back_layout,
        Color::WHITE,
    );
    // Title and details over the fade.
    p.text(vec2(hero.min.x + pad, title_y), &title_layout, Color::WHITE);
    p.text(
        vec2(hero.min.x + pad, title_y + title_layout.size.y + 8.0),
        &meta_layout,
        Color::WHITE.fade(0.8),
    );
    // The play or resume pill.
    p.fill(pill, 19.0, Color::WHITE.alpha((0.9 + 0.1 * lift).min(1.0)));
    p.text_centered(pill, &resume_layout, Color::hex(0x141414), 1.0);
    // The overview under the hero, in a readable column.
    let body = Rect::from_min_size(
        vec2(rect.min.x, hero.max.y),
        vec2(rect.width(), (rect.height() - hero_h).max(0.0)),
    );
    ui.in_rect("jellyfin.movie.body", body, |ui| {
        ScrollArea::new().id("jellyfin.movie.scroll").show(ui, |ui| {
            if let Some(overview) = &item.overview {
                ui.space(16.0);
                ui.with_max_width(720.0, |ui| {
                    ui.label(overview);
                });
            }
            ui.space(24.0);
        });
    });
}

/// The details line under a movie hero title: year and runtime.
fn movie_meta(item: &JfItem) -> String {
    let mut parts = Vec::new();
    if let Some(year) = item.year {
        parts.push(year.to_string());
    }
    if item.runtime_seconds > 0.0 {
        let minutes = (item.runtime_seconds / 60.0).round() as i64;
        parts.push(format!("{minutes} min"));
    }
    parts.join("  ·  ")
}

fn play_action(source: &str, item: &JfItem) -> Action {
    Action::Play {
        source: source.to_string(),
        item_id: item.id.clone(),
        title: item.name.clone(),
    }
}

/// One row in a season, matching the local library's episode rows: a wide
/// thumbnail with its progress bar, the episode number and title, and the
/// detail line. Clicking plays the episode.
fn episode_row(
    ui: &mut Ui,
    state: &mut JellyfinUi,
    episode: &JfItem,
    index: usize,
    source: &str,
    actions: &mut Vec<Action>,
) {
    const THUMB_W: f32 = 160.0;
    const ROW_THUMB_H: f32 = 90.0;
    const ROW_H: f32 = 106.0;
    let width = ui.available_width();
    let r = ui.allocate_response(vec2(width, ROW_H), Sense::Click);
    if let Some(node) = ui.access(r.id, Role::Button, r.rect) {
        node.label(&episode.name);
    }
    ui.ctx.focusable(r.id);
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui.ctx.animate_bool(r.id.with("h"), r.hovered, Tuning::SNAP);
    let dark = ui.surface.darkness() > 0.5;
    // Apple-style alternating rows.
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
        r.rect.min + vec2(6.0, (ROW_H - ROW_THUMB_H) * 0.5),
        vec2(THUMB_W, ROW_THUMB_H),
    );
    let title_style = TextStyle::new(13.0).weight(Weight::Medium);
    let detail_style = TextStyle::new(11.5);
    let number = episode.index_number.filter(|number| *number > 0).unwrap_or(index as i32 + 1);
    let label = format!("{number}. {}", episode.name);
    let meta = episode_meta(episode);
    let text_w = (width - THUMB_W - 44.0).max(80.0);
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
        p.icon(thumb.center(), 22.0, Icon::Play, dim);
    }
    artwork::progress_strip(&mut p, thumb, fraction, accent);
    p.text(
        vec2(thumb.max.x + 16.0, r.rect.min.y + 22.0),
        &title_layout,
        text_color,
    );
    p.text(
        vec2(thumb.max.x + 16.0, r.rect.min.y + 44.0),
        &detail_layout,
        faded,
    );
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
/// home and continue-watching sections and by the series page's episode
/// strips. Returns true when clicked.
pub(crate) fn item_card(ui: &mut Ui, state: &mut JellyfinUi, item: &JfItem, card_w: f32) -> bool {
    let thumb_h = thumb_h(card_w);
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
    strip::clicked(ui, &r)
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

/// A card for a server library: the first downloaded poster fills the card,
/// with the library's name and item count on a fade over the art. Clicking
/// opens the library; also used by the library page's home section. Returns
/// true when clicked.
pub(crate) fn library_card(
    ui: &mut Ui,
    state: &mut JellyfinUi,
    library: &crate::jellyfin::JfLibrary,
    card_w: f32,
) -> bool {
    let thumb_h = thumb_h(card_w);
    let r = ui.allocate_response(vec2(card_w, thumb_h), Sense::Click);
    if let Some(node) = ui.access(r.id, Role::Button, r.rect) {
        node.label(&library.name);
    }
    ui.ctx.focusable(r.id);
    if r.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let grow = 1.0 + 0.05 * ui.ctx.animate_bool(r.id.with("hover"), r.hovered, Tuning::SNAP);
    let thumb = Rect::from_center_size(r.rect.center(), vec2(card_w * grow, thumb_h * grow));
    // The first item that has a downloaded poster stands in for the library.
    let image = library
        .items
        .iter()
        .find_map(|item| item.image_path.as_deref())
        .and_then(|path| state.thumbnail(ui.ctx, Some(path)));
    let dark = ui.surface.darkness() > 0.5;
    let placeholder = if dark { Color::white(0.07) } else { Color::black(0.06) };
    let (tile_top, tile_bottom, glyph) = if dark {
        (Color::hex(0x5A5A5E), Color::hex(0x2C2C2E), Color::WHITE)
    } else {
        (Color::hex(0xEAEAEC), Color::hex(0xBEC0C4), Color::gray(0.28))
    };
    let name_st = TextStyle::new(20.0).weight(Weight::Semibold);
    let caption_st = TextStyle::new(13.5);
    let name = ellipsize(ui.ctx, &library.name, &name_st, card_w - 20.0);
    let name_layout = ui.layout_text(&name, &name_st);
    let caption = format!("{} items", library.items.len());
    let caption_layout = ui.layout_text(&caption, &caption_st);
    let mut p = ui.painter();
    p.fill(thumb, 8.0, placeholder);
    if let Some((id, img_w, img_h)) = image {
        p.image(thumb, 8.0, id, artwork::cover_uv(img_w, img_h, thumb), Color::WHITE);
    } else {
        p.gradient(thumb, 8.0, tile_top, tile_bottom, vec2(0.0, 1.0));
        p.icon(thumb.center(), 30.0, Icon::Layers, glyph);
    }
    // The text sits on a fade over the lower edge of the art; both scale
    // with the image as it grows under the pointer.
    let caption_y = thumb.max.y - 10.0 - caption_layout.size.y;
    let name_y = caption_y - 4.0 - name_layout.size.y;
    let scrim_top = (name_y - 10.0).max(thumb.min.y);
    let scrim = Rect::from_min_size(
        vec2(thumb.min.x, scrim_top),
        vec2(thumb.width(), thumb.max.y - scrim_top),
    );
    p.gradient(scrim, 8.0, Color::BLACK.alpha(0.0), Color::BLACK.alpha(0.55), vec2(0.0, 1.0));
    p.text(vec2(thumb.min.x + 10.0, name_y), &name_layout, Color::WHITE);
    p.text(vec2(thumb.min.x + 10.0, caption_y), &caption_layout, Color::WHITE.fade(0.75));
    r.clicked
}

/// The card width that fits the space at hand: about four cards across a
/// row, within comfortable bounds, so the grid follows the window size.
fn fit_card_width(available: f32) -> f32 {
    ((available - CARD_GAP * 3.0) / 4.0).clamp(160.0, 300.0)
}

/// The wider card width for a library card: about three across a row, so
/// the artwork has room to carry the tile on its own.
pub(crate) fn library_card_width(available: f32) -> f32 {
    ((available - CARD_GAP * 2.0) / 3.0).clamp(300.0, 520.0)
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

