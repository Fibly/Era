//! The library page: a full-page browse view over the player with a
//! settings-style sidebar showing the series tree. The content drills in
//! with Apple-style back chevrons: home, a series, then a season, and
//! every played item carries a progress bar along its thumbnail.

use crate::media_library::{EntryKind, EntryView, ItemCard, LibraryView, SeriesView};
use crate::metadata::Ratings;
use crate::state::Shared;
use crate::ui::split_button::{Glyph, SplitButton};
use crate::ui::{artwork, dropdown, ellipsize, sheet, strip};
use rust_glass::accessibility::Role;
use rust_glass::prelude::*;
use rust_glass::widgets::button::Button;
use std::collections::HashSet;
use std::sync::Arc;

const CARD_GAP: f32 = 14.0;
/// Title and detail lines under the thumbnail.
const LABEL_H: f32 = 48.0;
/// Sidebar width and the page's outer margin.
const SIDEBAR_W: f32 = 212.0;
const MARGIN: f32 = 12.0;
const HEADER_H: f32 = 64.0;

/// The thumbnail height for a card of `width`, at 16:9.
fn thumb_h(card_w: f32) -> f32 {
    card_w * 9.0 / 16.0
}

/// The card width that fits the space at hand: about four cards across a
/// row, within comfortable bounds, so the grid follows the window size.
fn fit_card_width(available: f32) -> f32 {
    ((available - CARD_GAP * 3.0) / 4.0).clamp(224.0, 336.0)
}

/// The watched fraction of a progress entry, for the thumbnail strips.
fn progress_fraction(progress: Option<crate::media_library::Progress>) -> f32 {
    match progress {
        Some(progress) if progress.finished => 1.0,
        Some(progress) if progress.duration > 0.0 => {
            (progress.position / progress.duration).clamp(0.0, 1.0) as f32
        }
        _ => 0.0,
    }
}

/// Where in the library tree the page currently is.
#[derive(Clone, PartialEq, Default)]
pub enum Nav {
    #[default]
    Home,
    Continue,
    Series(String),
    Season { series: String, entry: String },
    Jellyfin(crate::ui::jellyfin_page::View),
    Custom { source: String },
}

/// What the page did this frame, for the app to act on.
pub enum Action {
    Play(String),
    /// Pick a folder of episodes for a season.
    PickSeasonFolder { series: Option<String> },
    /// Pick a single video file for a movie.
    PickMovieFile { series: Option<String> },
    Add { series: Option<String>, new_name: String, kind: EntryKind, path: String },
    CancelAdd,
    RenameSeries { id: String, name: String },
    CancelRename,
    RemoveSeries(String),
    RemoveEntry { series: String, entry: String },
    /// Rescan a season folder for added or removed video files.
    RefreshEntry { series: String, entry: String },
    /// Drag-reordered seasons and movies of a series, by entry id.
    ReorderEntries { series: String, order: Vec<String> },
    /// Open the Add source picker.
    AddSource,
    EditSource(String),
    RemoveSource(String),
    RefreshSource(String),
    PlayCustom { source: String, title: String },
    PlayJellyfin { source: String, item_id: String, title: String },
    MarkJellyfinPlayed { source: String, item_id: String },
    MarkJellyfinUnplayed { source: String, item_id: String },
}

/// State that outlives a single frame.
#[derive(Default)]
pub struct LibraryUi {
    thumbnails: artwork::Thumbnails,
    /// The series context while the "season or movie?" choice is open.
    pick_kind: Option<Option<String>>,
    add: Option<AddSheet>,
    /// The series being renamed and the name typed so far.
    rename: Option<(String, String)>,
    nav: Nav,
    /// Series whose seasons are folded away in the sidebar tree.
    collapsed: HashSet<String>,
    /// Jellyfin servers whose libraries are folded away in the sidebar tree.
    collapsed_sources: HashSet<String>,
    source_sheet: crate::ui::source_sheet::SourceSheet,
}

/// The folder-pending add sheet. The kind was already chosen up front: a
/// season is a folder of episodes, a movie is a single video file.
pub struct AddSheet {
    pub folder: String,
    pub series: Option<String>,
    pub new_name: String,
    pub kind: EntryKind,
}

impl LibraryUi {
    pub fn release_images(&mut self, ctx: &mut Context) {
        self.thumbnails.clear(ctx);
    }

    /// Opens the season-or-movie choice for a series context.
    pub fn begin_pick(&mut self, series: Option<String>) {
        self.pick_kind = Some(series);
    }

    pub fn close_pick(&mut self) {
        self.pick_kind = None;
    }

    pub fn pick_open(&self) -> bool {
        self.pick_kind.is_some()
    }

    /// Opens the add sheet for a path the user just picked. `series` is the
    /// context or matched series; `suggested` is the inferred name for a
    /// new one.
    pub fn begin_add(
        &mut self,
        path: String,
        series: Option<String>,
        suggested: String,
        kind: EntryKind,
    ) {
        self.add = Some(AddSheet { folder: path, series, new_name: suggested, kind });
    }

    pub fn close_add(&mut self) {
        self.add = None;
    }

    pub fn add_open(&self) -> bool {
        self.add.is_some()
    }

    /// Opens the rename sheet for a series.
    pub fn begin_rename(&mut self, id: String, current: String) {
        self.rename = Some((id, current));
    }

    pub fn close_rename(&mut self) {
        self.rename = None;
    }

    pub fn rename_open(&self) -> bool {
        self.rename.is_some()
    }

    pub fn begin_source_add(&mut self) {
        self.source_sheet.begin_add();
    }

    pub fn begin_source_edit(&mut self, source: &crate::sources::Source) {
        self.source_sheet.begin_edit(source);
    }

    pub fn source_open(&self) -> bool {
        self.source_sheet.is_open()
    }

    pub fn close_source(&mut self) {
        self.source_sheet.close();
    }

    /// Falls back to the top when the open series or season was removed.
    fn heal(&mut self, view: &LibraryView) {
        let alive = |series: &str, entry: Option<&str>| {
            view.series.iter().any(|s| {
                s.id == series
                    && entry
                        .map(|entry| s.entries.iter().any(|e| e.id == entry))
                        .unwrap_or(true)
            })
        };
        match &self.nav {
            Nav::Series(id) if !alive(id, None) => self.nav = Nav::Home,
            Nav::Season { series, entry } if !alive(series, Some(entry)) => self.nav = Nav::Home,
            _ => {}
        }
    }

    fn heal_sources(&mut self, shared: &Shared) {
        match &self.nav {
            Nav::Jellyfin(view) if shared.sources.get(view.source()).is_none() => {
                self.nav = Nav::Home;
            }
            Nav::Custom { source } if shared.sources.get(source).is_none() => {
                self.nav = Nav::Home;
            }
            _ => {}
        }
    }
}

/// Draws the page over `area` (everything below the title bar).
pub fn draw(
    ctx: &mut Context,
    area: Rect,
    shared: &Arc<Shared>,
    view: &LibraryView,
    continue_cards: &[ItemCard],
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
) {
    state.thumbnails.begin_frame(ctx);
    state.heal(view);
    state.heal_sources(shared);
    let dark = ctx.theme.dark;
    let background = if dark { Color::hex(0x181818) } else { Color::hex(0xF6F6F6) };
    let id = Id::new("library.page");
    let layer = ctx.layer(id, Order::Window);
    ctx.painter(layer, area).fill(area, 0.0, background);
    // Blocks hover on whatever is underneath, like a real page.
    ctx.interact(id.with("block"), area, Rect::EVERYTHING, layer, Sense::Hover);

    let sidebar = Rect::from_min_size(
        area.min + vec2(MARGIN, MARGIN),
        vec2(SIDEBAR_W, area.height() - MARGIN * 2.0),
    );
    let content = Rect::from_min_size(
        vec2(sidebar.max.x + 16.0, area.min.y + MARGIN),
        vec2(
            (area.max.x - sidebar.max.x - 16.0 - MARGIN).max(200.0),
            area.height() - MARGIN * 2.0,
        ),
    );
    {
        let mut ui = Ui::new(ctx, layer, id.with("side"), sidebar);
        sidebar_tree(&mut ui, sidebar, shared, view, state, actions);
    }
    {
        let mut ui = Ui::new(ctx, layer, id.with("content"), content);
        content_view(&mut ui, content, shared, view, continue_cards, state, actions);
    }

    // The season-or-movie choice, then the add sheet it leads to.
    if state.pick_kind.is_some() {
        kind_sheet(ctx, area, &state.pick_kind.clone().unwrap_or_default(), state, actions);
    }
    if let Some(add) = state.add.as_mut() {
        add_sheet(ctx, area, view, add, actions);
    }
    if let Some((id, name)) = state.rename.as_mut() {
        rename_sheet(ctx, area, id.clone(), name, actions);
    }
    state.source_sheet.draw(ctx, area, shared);

    state.thumbnails.end_frame(ctx);
}

/// The settings-style sidebar: fixed destinations, then the local films
/// tree, with a source bar at the bottom for future backends (Jellyfin and
/// other protocols). Right-clicking a series opens a menu to manage it.
fn sidebar_tree(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    view: &LibraryView,
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
) {
    let dark = ui.surface.darkness() > 0.5;
    let fill = if dark { Color::black(0.22) } else { Color::black(0.035) };
    let separator = ui.surface.separator_color();
    ui.painter().fill(rect, 12.0, fill);
    ui.painter().stroke(rect, 12.0, 0.5, separator);
    let menu_id = Id::new("library.series-menu");
    let source_menu_id = Id::new("library.source-menu");
    let bar_h = 42.0;
    let list = Rect::from_min_size(
        rect.min + vec2(8.0, 8.0),
        vec2(rect.width() - 16.0, (rect.height() - 16.0 - bar_h).max(0.0)),
    );
    let bar = Rect::from_min_size(vec2(rect.min.x + 8.0, list.max.y), vec2(rect.width() - 16.0, bar_h));
    ui.in_rect("library.sidebar.list", list, |ui| {
        ScrollArea::new().id("library.sidebar").show(ui, |ui| {
            if nav_tile(ui, Icon::Home, "Browse", state.nav == Nav::Home) {
                state.nav = Nav::Home;
            }
            if nav_tile(ui, Icon::Play, "Continue watching", state.nav == Nav::Continue) {
                state.nav = Nav::Continue;
            }
            ui.space(10.0);
            ui.caption("LOCAL FILMS");
            if view.series.is_empty() {
                ui.secondary("Nothing here yet.");
            }
            for series in &view.series {
                let selected = match &state.nav {
                    Nav::Series(id) | Nav::Season { series: id, .. } => id == &series.id,
                    _ => false,
                };
                let expanded = !state.collapsed.contains(&series.id);
                ui.space(2.0);
                // The same icon-tile row the sources use, so both sections
                // of the tree read alike.
                let (navigated, toggled, menu_at) =
                    source_row(ui, Icon::Folder, &series.name, selected, Some(expanded));
                if let Some(pos) = menu_at {
                    ui.ctx.set(
                        menu_id.with("state"),
                        MenuState { series: series.id.clone(), pos },
                    );
                    ui.ctx.set_popup(menu_id, true);
                }
                if toggled {
                    if expanded {
                        state.collapsed.insert(series.id.clone());
                    } else {
                        state.collapsed.remove(&series.id);
                    }
                }
                if navigated {
                    state.collapsed.remove(&series.id);
                    state.nav = Nav::Series(series.id.clone());
                }
                if expanded {
                    season_rows(ui, series, state, actions);
                }
            }
            ui.space(12.0);
            ui.caption("SOURCES");
            let sources = shared.sources.snapshot();
            if sources.is_empty() {
                ui.secondary("No servers or streams yet.");
            }
            for source in &sources {
                match &source.kind {
                    crate::sources::SourceKind::Jellyfin(_) => {
                        let selected = matches!(
                            &state.nav,
                            Nav::Jellyfin(view) if view.source() == source.id
                        );
                        let expanded = !state.collapsed_sources.contains(&source.id);
                        ui.space(2.0);
                        let (navigated, toggled, menu_at) = source_row(
                            ui,
                            Icon::Layers,
                            &source.name,
                            selected,
                            Some(expanded),
                        );
                        if let Some(pos) = menu_at {
                            ui.ctx.set(
                                source_menu_id.with("state"),
                                SourceMenuState { source: source.id.clone(), pos },
                            );
                            ui.ctx.set_popup(source_menu_id, true);
                        }
                        if toggled {
                            if expanded {
                                state.collapsed_sources.insert(source.id.clone());
                            } else {
                                state.collapsed_sources.remove(&source.id);
                            }
                        }
                        if navigated {
                            state.collapsed_sources.remove(&source.id);
                            state.nav = Nav::Jellyfin(crate::ui::jellyfin_page::View::Server {
                                source: source.id.clone(),
                            });
                        }
                        if expanded
                            && let Some(snapshot) = shared.jellyfin.snapshot(&source.id)
                        {
                            for library in &snapshot.libraries {
                                let selected = matches!(
                                    &state.nav,
                                    Nav::Jellyfin(crate::ui::jellyfin_page::View::Library { source: s, library: l })
                                        if s == &source.id && l == &library.id
                                );
                                if nav_row(ui, SEASON_INDENT, &library.name, selected, None).0 {
                                    state.nav = Nav::Jellyfin(
                                        crate::ui::jellyfin_page::View::Library {
                                            source: source.id.clone(),
                                            library: library.id.clone(),
                                        },
                                    );
                                }
                            }
                        }
                    }
                    crate::sources::SourceKind::Custom(_) => {
                        let selected = matches!(
                            &state.nav,
                            Nav::Custom { source: id } if id == &source.id
                        );
                        ui.space(2.0);
                        let (navigated, _, menu_at) =
                            source_row(ui, Icon::Link, &source.name, selected, None);
                        if let Some(pos) = menu_at {
                            ui.ctx.set(
                                source_menu_id.with("state"),
                                SourceMenuState { source: source.id.clone(), pos },
                            );
                            ui.ctx.set_popup(source_menu_id, true);
                        }
                        if navigated {
                            state.nav = Nav::Custom { source: source.id.clone() };
                            actions.push(Action::PlayCustom {
                                source: source.id.clone(),
                                title: source.name.clone(),
                            });
                        }
                    }
                }
            }
            ui.space(12.0);
        });
    });
    // The source bar at the bottom: a placeholder for future backends like
    // Jellyfin servers and other protocol types.
    let zone = Rect::from_center_size(bar.center(), vec2(bar.width(), 34.0));
    ui.in_rect("library.add-source", zone, |ui| {
        if ui.add(Button::new("Add source").plain().width(zone.width())).clicked() {
            actions.push(Action::AddSource);
        }
    });
    series_menu(ui, view, state, menu_id, actions);
    source_menu(ui, shared, state, source_menu_id, actions);
}

/// What a source's context menu operates on, remembered between frames.
#[derive(Clone, Default)]
struct SourceMenuState {
    source: String,
    pos: Vec2,
}

/// The right-click menu of a sidebar source row: editing, refreshing or
/// removing the saved server or stream. The rows match the series menu's
/// tree styling.
fn source_menu(
    ui: &mut Ui,
    shared: &Arc<Shared>,
    _state: &mut LibraryUi,
    menu_id: Id,
    actions: &mut Vec<Action>,
) {
    let menu: SourceMenuState = ui.ctx.get(menu_id.with("state"));
    let is_jellyfin = shared
        .sources
        .get(&menu.source)
        .is_some_and(|source| source.is_jellyfin());
    let anchor = Rect::from_min_size(menu.pos, vec2(1.0, 1.0));
    popup(ui.ctx, menu_id, anchor, 210.0, |ui| {
        if nav_row(ui, 0.0, "Edit source", false, None).0 {
            actions.push(Action::EditSource(menu.source.clone()));
            ui.ctx.set_popup(menu_id, false);
        }
        if is_jellyfin
            && nav_row(ui, 0.0, "Refresh", false, None).0
        {
            actions.push(Action::RefreshSource(menu.source.clone()));
            ui.ctx.set_popup(menu_id, false);
        }
        if nav_row(ui, 0.0, "Remove source", false, None).0 {
            actions.push(Action::RemoveSource(menu.source.clone()));
            ui.ctx.set_popup(menu_id, false);
        }
    });
}

/// A sidebar row with an icon tile, like the fixed destinations, plus an
/// optional disclosure chevron: used for the sources and for the local
/// series, whose seasons nest beneath them like a server's libraries.
#[allow(clippy::type_complexity)]
fn source_row(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    selected: bool,
    expanded: Option<bool>,
) -> (bool, bool, Option<Vec2>) {
    const ROW: f32 = 30.0;
    let r = ui.allocate_response(vec2(ui.available_width(), ROW), Sense::Press);
    ui.ctx.focusable(r.id);
    if let Some(node) = ui.access(r.id, Role::Tab, r.rect) {
        node.label(label).selected(selected);
    }
    if r.hovered && !selected {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let chevron = expanded.map(|_| {
        Rect::from_center_size(
            vec2(r.rect.max.x - 14.0, r.rect.center().y),
            vec2(18.0, ROW),
        )
    });
    let chev = chevron.map(|hit| ui.interact(r.id.with("disclose"), hit, Sense::Click));
    if chev.as_ref().map(|chev| chev.hovered).unwrap_or(false) {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui.ctx.animate_bool(r.id.with("h"), r.hovered && !selected, Tuning::SNAP);
    let fill =
        if selected { ui.ctx.theme.accent } else { ui.surface.fill_color().fade(hover * 0.6) };
    let dark = ui.surface.darkness() > 0.5;
    let (tile_top, tile_bottom, glyph) = if dark {
        (Color::hex(0x5A5A5E), Color::hex(0x2C2C2E), Color::WHITE)
    } else {
        (Color::hex(0xEAEAEC), Color::hex(0xBEC0C4), Color::gray(0.28))
    };
    let text_color = if selected { Color::WHITE } else { ui.surface.text_color() };
    let st = TextStyle::new(12.5).weight(if selected { Weight::Semibold } else { Weight::Medium });
    let max_text =
        r.rect.width() - 48.0 - if expanded.is_some() { 18.0 } else { 0.0 };
    let label = ellipsize(ui.ctx, label, &st, max_text.max(24.0));
    let layout = ui.layout_text(&label, &st);
    let mut p = ui.painter();
    p.fill(r.rect, 7.0, fill);
    let tile =
        Rect::from_center_size(vec2(r.rect.min.x + 16.0, r.rect.center().y), Vec2::splat(20.0));
    p.gradient(tile, 6.0, tile_top, tile_bottom, vec2(0.0, 1.0));
    p.icon(tile.center(), 13.0, icon, glyph);
    p.text(
        vec2(tile.max.x + 8.0, r.rect.center().y - layout.size.y * 0.5),
        &layout,
        text_color,
    );
    if let Some(hit) = chevron {
        let open = expanded.unwrap_or(false);
        ui.painter().icon(
            hit.center(),
            10.0,
            if open { Icon::ChevronDown } else { Icon::ChevronRight },
            text_color.fade(0.6),
        );
    }
    ui.focus_ring(r.id, r.rect, 7.0);
    let toggled = chev.map(|chev| chev.clicked).unwrap_or(false);
    let menu_at = r.secondary_clicked.then_some(r.pointer).flatten();
    (r.clicked, toggled, menu_at)
}

/// What a series' context menu operates on, remembered between frames.
#[derive(Clone, Default)]
struct MenuState {
    series: String,
    pos: Vec2,
}

/// The right-click menu of the sidebar's series rows: renaming the series
/// or removing it and any of its folders.
fn series_menu(
    ui: &mut Ui,
    view: &LibraryView,
    state: &mut LibraryUi,
    menu_id: Id,
    actions: &mut Vec<Action>,
) {
    // The popup also owns its closing animation.
    let menu: MenuState = ui.ctx.get(menu_id.with("state"));
    let anchor = Rect::from_min_size(menu.pos, vec2(1.0, 1.0));
    popup(ui.ctx, menu_id, anchor, 220.0, |ui| {
        if nav_row(ui, 0.0, "Rename series", false, None).0 {
            if let Some(series) = view.series.iter().find(|series| series.id == menu.series) {
                state.begin_rename(series.id.clone(), series.name.clone());
            }
            ui.ctx.set_popup(menu_id, false);
        }
        if nav_row(ui, 0.0, "Remove series", false, None).0 {
            actions.push(Action::RemoveSeries(menu.series.clone()));
            ui.ctx.set_popup(menu_id, false);
        }
        if let Some(series) = view.series.iter().find(|series| series.id == menu.series) {
            for entry in &series.entries {
                if nav_row(ui, 0.0, &format!("Remove {}", entry.name), false, None).0 {
                    actions.push(Action::RemoveEntry {
                        series: menu.series.clone(),
                        entry: entry.id.clone(),
                    });
                    ui.ctx.set_popup(menu_id, false);
                }
            }
        }
    });
}

/// The small modal for giving a series a new name.
fn rename_sheet(
    ctx: &mut Context,
    area: Rect,
    id: String,
    name: &mut String,
    actions: &mut Vec<Action>,
) {
    // The two closures share the editable name through a cell.
    let name = std::cell::RefCell::new(name);
    let dismissed = sheet::with_footer(
        ctx,
        area,
        "library-rename",
        420.0,
        200.0,
        "Rename series",
        |ui| {
            let width = ui.available_width();
            ui.add(TextEdit::new(&mut name.borrow_mut()).hint("Series name").width(width));
        },
        |ui| {
            ui.horizontal_right(|ui| {
                if ui.button("Cancel").clicked() {
                    actions.push(Action::CancelRename);
                }
                ui.space(8.0);
                if ui.prominent_button("Rename").clicked() {
                    actions.push(Action::RenameSeries {
                        id: id.clone(),
                        name: name.borrow().clone(),
                    });
                }
            });
        },
    );
    if dismissed {
        actions.push(Action::CancelRename);
    }
}

/// A sidebar destination with an icon tile, like the settings window's.
fn nav_tile(ui: &mut Ui, icon: Icon, label: &str, selected: bool) -> bool {
    let r = ui.allocate_response(vec2(ui.available_width(), 34.0), Sense::Press);
    ui.ctx.focusable(r.id);
    if let Some(node) = ui.access(r.id, Role::Tab, r.rect) {
        node.label(label).selected(selected);
    }
    if r.hovered && !selected {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui.ctx.animate_bool(r.id.with("h"), r.hovered && !selected, Tuning::SNAP);
    let fill =
        if selected { ui.ctx.theme.accent } else { ui.surface.fill_color().fade(hover * 0.7) };
    let dark = ui.surface.darkness() > 0.5;
    let (tile_top, tile_bottom, glyph) = if dark {
        (Color::hex(0x5A5A5E), Color::hex(0x2C2C2E), Color::WHITE)
    } else {
        (Color::hex(0xEAEAEC), Color::hex(0xBEC0C4), Color::gray(0.28))
    };
    let text_color = if selected { Color::WHITE } else { ui.surface.text_color() };
    let st = TextStyle::new(13.0).weight(if selected { Weight::Semibold } else { Weight::Medium });
    let label = ellipsize(ui.ctx, label, &st, (ui.available_width() - 46.0).max(24.0));
    let layout = ui.layout_text(&label, &st);
    let mut p = ui.painter();
    p.fill(r.rect, 7.0, fill);
    let tile =
        Rect::from_center_size(vec2(r.rect.min.x + 18.0, r.rect.center().y), Vec2::splat(20.0));
    p.gradient(tile, 6.0, tile_top, tile_bottom, vec2(0.0, 1.0));
    p.icon(tile.center(), 15.0, icon, glyph);
    p.text(vec2(r.rect.min.x + 36.0, r.rect.center().y - layout.size.y * 0.5), &layout, text_color);
    ui.focus_ring(r.id, r.rect, 7.0);
    r.clicked
}

const ROW_H: f32 = 26.0;
/// Sidebar indent of a season row under its series.
const SEASON_INDENT: f32 = 30.0;

/// A row of the tree; `indent` nests seasons under their series. A series
/// row carries a disclosure chevron that folds its seasons away. Returns
/// whether the row was clicked, the chevron was toggled, and where a
/// right-click asked for the row's context menu.
#[allow(clippy::type_complexity)]
fn nav_row(
    ui: &mut Ui,
    indent: f32,
    label: &str,
    selected: bool,
    expanded: Option<bool>,
) -> (bool, bool, Option<Vec2>) {
    let r = ui.allocate_response(vec2(ui.available_width(), ROW_H), Sense::Press);
    ui.ctx.focusable(r.id);
    if let Some(node) = ui.access(r.id, Role::Tab, r.rect) {
        node.label(label).selected(selected);
    }
    if r.hovered && !selected {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let chevron = expanded.map(|_| {
        Rect::from_center_size(
            vec2(r.rect.min.x + 10.0 + indent, r.rect.center().y),
            vec2(18.0, ROW_H),
        )
    });
    let chev = chevron.map(|hit| ui.interact(r.id.with("disclose"), hit, Sense::Click));
    if chev.as_ref().map(|chev| chev.hovered).unwrap_or(false) {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    paint_nav_row(ui, r.id, r.rect, indent, label, selected, r.hovered, expanded);
    ui.focus_ring(r.id, r.rect, 6.0);
    let toggled = chev.map(|chev| chev.clicked).unwrap_or(false);
    let menu_at = r.secondary_clicked.then_some(r.pointer).flatten();
    (r.clicked, toggled, menu_at)
}

/// Paints the fill, label and optional disclosure chevron of a tree row.
#[allow(clippy::too_many_arguments)]
fn paint_nav_row(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    indent: f32,
    label: &str,
    selected: bool,
    hovered: bool,
    expanded: Option<bool>,
) {
    let hover = ui.ctx.animate_bool(id.with("h"), hovered && !selected, Tuning::SNAP);
    let fill =
        if selected { ui.ctx.theme.accent } else { ui.surface.fill_color().fade(hover * 0.6) };
    let text_color = if selected { Color::WHITE } else { ui.surface.text_color().fade(0.85) };
    let st = TextStyle::new(12.5).weight(if selected { Weight::Semibold } else { Weight::Medium });
    // Long titles must never leak out of the sidebar.
    let max_text = rect.width() - 24.0 - indent - if expanded.is_some() { 18.0 } else { 0.0 };
    let label = ellipsize(ui.ctx, label, &st, max_text.max(24.0));
    let layout = ui.layout_text(&label, &st);
    let text_x = rect.min.x + 12.0 + indent + if expanded.is_some() { 18.0 } else { 0.0 };
    let mut p = ui.painter();
    p.fill(rect, 6.0, fill);
    if let Some(expanded) = expanded {
        let chevron = Rect::from_center_size(
            vec2(rect.min.x + 10.0 + indent, rect.center().y),
            vec2(18.0, ROW_H),
        );
        let glyph = if expanded { Icon::ChevronDown } else { Icon::ChevronRight };
        p.icon(chevron.center(), 12.0, glyph, text_color);
    }
    p.text(vec2(text_x, rect.center().y - layout.size.y * 0.5), &layout, text_color);
}

/// Which series' seasons are being dragged and from where.
#[derive(Clone)]
struct SeasonDrag {
    list: Id,
    from: usize,
}

/// Where a reordered season list makes room for the dragged row.
#[derive(Clone, Copy, Default)]
struct SeasonReorderState {
    active: bool,
    slot: usize,
    height: f32,
}

fn season_selected(nav: &Nav, series_id: &str, entry_id: &str) -> bool {
    matches!(nav, Nav::Season { series, entry } if series == series_id && entry == entry_id)
}

/// The season rows of one expanded series. Rows can be dragged up and down
/// to reorder the seasons; the others open a gap and slide aside.
fn season_rows(
    ui: &mut Ui,
    series: &SeriesView,
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
) {
    let list = Id::new(("library.seasons", &series.id));
    let state_id = list.with("state");
    let gap_id = |slot: usize| list.with(("gap", slot));
    let entries = &series.entries;
    let dragged = ui
        .ctx
        .dragged::<SeasonDrag>()
        .filter(|drag| drag.list == list && drag.from < entries.len())
        .map(|drag| drag.from);
    let mut reorder: SeasonReorderState = ui.ctx.get(state_id);

    let Some(from) = dragged else {
        if reorder.active {
            // The drag ended without a drop: the row is back in its place,
            // which its gap was holding.
            for slot in 0..=entries.len() {
                ui.ctx.set(gap_id(slot), Spring::new(0.0));
            }
            ui.ctx.set(state_id, SeasonReorderState::default());
        }
        for (index, entry) in entries.iter().enumerate() {
            season_row(ui, &series.id, list, index, entry, state);
        }
        return;
    };

    if !reorder.active {
        // Open a gap where the row was, at once, so nothing moves yet.
        let height = ui.ctx.drag_rect().map_or(0.0, |rect| rect.height()) + ui.spacing;
        reorder = SeasonReorderState { active: true, slot: from, height };
        ui.ctx.set(gap_id(from), Spring::new(height));
    }

    // Lay out the other rows with an animated gap before each, and remember
    // where their resting centers are.
    let mut centers = Vec::with_capacity(entries.len());
    let mut area = Rect::NOTHING;
    let mut gaps = 0.0;
    let mut slot = 0;
    for (index, entry) in entries.iter().enumerate() {
        if index == from {
            // The dragged row takes no space here. It is still drawn hidden,
            // because its drag source draws the lifted copy under the pointer.
            let rest = Rect::from_min_size(ui.next_pos(), vec2(ui.available_width(), 1.0e5));
            let id = list.with(("row", entry.id.as_str()));
            let selected = season_selected(&state.nav, &series.id, &entry.id);
            let payload = SeasonDrag { list, from: index };
            ui.in_rect(("dragged", index), rest, |ui| {
                ui.opacity = 0.0;
                ui.drag_source_id(id, payload, |ui| {
                    season_row_visual(ui, id, &entry.name, selected);
                });
            });
            continue;
        }
        let gap = ui
            .ctx
            .animate(gap_id(slot), if reorder.slot == slot { reorder.height } else { 0.0 }, Tuning::SMOOTH)
            .max(0.0);
        if gap > 0.25 {
            ui.space(gap);
        }
        gaps += gap;
        let r = season_row(ui, &series.id, list, index, entry, state);
        let below_dragged = if index > from { reorder.height } else { 0.0 };
        centers.push(r.rect.center().y - gaps + below_dragged);
        area = area.union(r.rect);
        slot += 1;
    }
    let gap = ui
        .ctx
        .animate(gap_id(slot), if reorder.slot == slot { reorder.height } else { 0.0 }, Tuning::SMOOTH)
        .max(0.0);
    if gap > 0.25 {
        ui.space(gap);
    }

    // The row lands before the first one whose center is below its own.
    // Outside the list it goes back to where it came from.
    let reach = area.expand2(vec2(48.0, 28.0 + reorder.height));
    let target = match (ui.ctx.drag_rect(), ui.ctx.input.pointer) {
        (Some(lifted), Some(pointer)) if reach.contains(pointer) => {
            centers.iter().filter(|&&center| center < lifted.center().y).count()
        }
        _ => from,
    };
    reorder.slot = target;
    ui.ctx.set(state_id, reorder);

    if ui.ctx.take_drop::<SeasonDrag>(reach).is_some() {
        let mut order: Vec<_> = entries.iter().map(|entry| entry.id.clone()).collect();
        let entry = order.remove(from);
        order.insert(target.min(order.len()), entry);
        // The row now fills the gap that was open for it.
        for slot in 0..=entries.len() {
            ui.ctx.set(gap_id(slot), Spring::new(0.0));
        }
        ui.ctx.set(state_id, SeasonReorderState::default());
        actions.push(Action::ReorderEntries {
            series: series.id.clone(),
            order,
        });
    }
}

/// One draggable season row; returns its drag source response.
fn season_row(
    ui: &mut Ui,
    series_id: &str,
    list: Id,
    index: usize,
    entry: &EntryView,
    state: &mut LibraryUi,
) -> Response {
    let id = list.with(("row", entry.id.as_str()));
    let selected = season_selected(&state.nav, series_id, &entry.id);
    let payload = SeasonDrag { list, from: index };
    let r = ui.drag_source_id(id, payload, |ui| {
        season_row_visual(ui, id, &entry.name, selected);
    });
    if r.pressed && !selected {
        state.nav = Nav::Season { series: series_id.to_string(), entry: entry.id.clone() };
    }
    ui.ctx.focusable(r.id);
    if let Some(node) = ui.access(r.id, Role::Tab, r.rect) {
        node.label(&entry.name).selected(selected);
    }
    ui.focus_ring(r.id, r.rect, 6.0);
    r
}

/// Draws a season row's content in the current `Ui`.
fn season_row_visual(ui: &mut Ui, id: Id, label: &str, selected: bool) {
    let rect = ui.allocate(vec2(ui.available_width(), ROW_H));
    let hovered = ui.ctx.input.pointer.is_some_and(|pointer| rect.contains(pointer));
    paint_nav_row(ui, id, rect, SEASON_INDENT, label, selected, hovered, None);
}

/// The content for the current place in the tree.
fn content_view(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    view: &LibraryView,
    continue_cards: &[ItemCard],
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
) {
    match state.nav.clone() {
        Nav::Home => home_view(ui, rect, shared, view, continue_cards, state, actions),
        Nav::Continue => continue_view(ui, rect, shared, continue_cards, state, actions),
        Nav::Series(id) => match view.series.iter().find(|s| s.id == id) {
            Some(series) => series_view(ui, rect, shared, series, state, actions),
            None => state.nav = Nav::Home,
        },
        Nav::Season { series, entry } => match view.series.iter().find(|s| s.id == series) {
            Some(series) => match series.entries.iter().find(|e| e.id == entry) {
                Some(entry) => season_view(ui, rect, shared, series, entry, state, actions),
                None => state.nav = Nav::Series(series.id.clone()),
            },
            None => state.nav = Nav::Home,
        },
        Nav::Jellyfin(view) => {
            let mut jactions = Vec::new();
            crate::ui::jellyfin_page::draw(
                ui,
                rect,
                shared,
                &view,
                &mut state.thumbnails,
                &mut jactions,
            );
            for action in jactions {
                match action {
                    crate::ui::jellyfin_page::Action::OpenServer { source } => {
                        state.nav = Nav::Jellyfin(crate::ui::jellyfin_page::View::Server { source });
                        ui.ctx.request_relayout();
                    }
                    crate::ui::jellyfin_page::Action::OpenLibrary { source, library } => {
                        state.nav = Nav::Jellyfin(crate::ui::jellyfin_page::View::Library {
                            source,
                            library,
                        });
                        ui.ctx.request_relayout();
                    }
                    crate::ui::jellyfin_page::Action::OpenSeries { source, series } => {
                        state.nav = Nav::Jellyfin(crate::ui::jellyfin_page::View::Series {
                            source,
                            series,
                        });
                        ui.ctx.request_relayout();
                    }
                    crate::ui::jellyfin_page::Action::OpenSeason { source, series, season } => {
                        state.nav = Nav::Jellyfin(crate::ui::jellyfin_page::View::Season {
                            source,
                            series,
                            season,
                        });
                        ui.ctx.request_relayout();
                    }
                    crate::ui::jellyfin_page::Action::OpenMovie { source, library, movie } => {
                        state.nav = Nav::Jellyfin(crate::ui::jellyfin_page::View::Movie {
                            source,
                            library,
                            movie,
                        });
                        ui.ctx.request_relayout();
                    }
                    crate::ui::jellyfin_page::Action::Play { source, item_id, title } => {
                        actions.push(Action::PlayJellyfin { source, item_id, title });
                    }
                    crate::ui::jellyfin_page::Action::MarkPlayed { source, item_id } => {
                        actions.push(Action::MarkJellyfinPlayed { source, item_id });
                    }
                    crate::ui::jellyfin_page::Action::MarkUnplayed { source, item_id } => {
                        actions.push(Action::MarkJellyfinUnplayed { source, item_id });
                    }
                    crate::ui::jellyfin_page::Action::Refresh { source } => {
                        actions.push(Action::RefreshSource(source));
                    }
                    crate::ui::jellyfin_page::Action::Edit { source } => {
                        actions.push(Action::EditSource(source));
                    }
                    crate::ui::jellyfin_page::Action::Remove { source } => {
                        actions.push(Action::RemoveSource(source));
                    }
                }
            }
        }
        Nav::Custom { source } => custom_source_view(ui, rect, shared, &source, actions),
    }
}

/// A saved custom stream: a single page with the same edit/remove controls
/// as a Jellyfin server, plus a large play button.
fn custom_source_view(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    source_id: &str,
    actions: &mut Vec<Action>,
) {
    let Some(source) = shared.sources.get(source_id) else {
        ui.secondary("This source no longer exists.");
        return;
    };
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER_H));
    let title_style = TextStyle::new(21.0).weight(Weight::Bold);
    let title_layout = ui.layout_text(&source.name, &title_style);
    let text_color = ui.surface.text_color();
    ui.in_rect("custom.header", header, |ui| {
        let y = header.min.y + (HEADER_H - title_layout.size.y) * 0.5;
        ui.painter().text(vec2(header.min.x, y), &title_layout, text_color);
        let controls = Rect::from_min_size(
            vec2(header.max.x - 240.0, y + (title_layout.size.y - 38.0) * 0.5),
            vec2(240.0, 38.0),
        );
        ui.in_rect("custom.header.actions", controls, |ui| {
            ui.horizontal_right(|ui| {
                if ui.add(Button::new("Play").icon(Icon::Play)).clicked() {
                    actions.push(Action::PlayCustom {
                        source: source.id.clone(),
                        title: source.name.clone(),
                    });
                }
                ui.space(6.0);
                // The + button: one control that parts into the stream's
                // actions.
                let drops = [
                    (Glyph::Icon(Icon::Pencil), Color::ORANGE),
                    (Glyph::Icon(Icon::Trash), Color::RED),
                ];
                match SplitButton::new(Icon::Plus, &drops).show(ui) {
                    Some(0) => actions.push(Action::EditSource(source.id.clone())),
                    Some(1) => actions.push(Action::RemoveSource(source.id.clone())),
                    _ => {}
                }
            });
        });
    });
    let body = below(rect, HEADER_H);
    ui.in_rect("custom.body", body, |ui| {
        if let Some(custom) = source.custom() {
            ui.secondary(&format!("Stream type · {}", custom.stream_kind.label()));
            ui.space(8.0);
            ui.secondary(&format!(
                "{} header{} configured with this stream.",
                custom.headers.len(),
                if custom.headers.len() == 1 { "" } else { "s" }
            ));
            ui.space(8.0);
            ui.secondary("Play from the sidebar or the Play button above.");
        }
    });
}

/// Home: the continue row and the series grid.
fn home_view(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    view: &LibraryView,
    continue_cards: &[ItemCard],
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
) {
    page_header(
        ui,
        rect,
        state,
        None,
        "Library",
        HeaderControls { add: Some(None), ..HeaderControls::default() },
        actions,
    );
    let body = below(rect, HEADER_H);
    ui.in_rect("home.body", body, |ui| {
        let has_sources = shared.sources.snapshot().iter().any(|source| source.is_jellyfin());
        if view.series.is_empty() && !has_sources {
            empty_state(ui, state);
            return;
        }
        ScrollArea::new().id("library.scroll").show(ui, |ui| {
            if !continue_cards.is_empty() {
                ui.strong("Continue watching");
                ui.space(8.0);
                let card_w = fit_card_width(ui.available_width());
                card_row(ui, state, continue_cards, "library.continue", card_w, actions, |card| {
                    shared.library.progress_for(&card.path)
                });
                ui.space(14.0);
            }
            if !view.series.is_empty() {
                ui.strong("Local films");
                ui.space(8.0);
                let card_w = fit_card_width(ui.available_width());
                for chunk in view.series.chunks(per_row(ui, card_w)) {
                    ui.horizontal(|ui| {
                        for series in chunk {
                            show_series_card(ui, state, series, card_w);
                            ui.space(CARD_GAP);
                        }
                    });
                    ui.space(6.0);
                }
            }
            jellyfin_sections(ui, shared, state, actions, true);
            ui.space(24.0);
        });
    });
}

/// True when any Jellyfin server has items in progress, so the continue
/// page has something to show even without local progress.
fn jellyfin_has_resume(shared: &Arc<Shared>) -> bool {
    shared
        .sources
        .snapshot()
        .iter()
        .filter(|source| source.is_jellyfin())
        .any(|source| {
            shared
                .jellyfin
                .snapshot(&source.id)
                .is_some_and(|snapshot| !snapshot.resume.is_empty())
        })
}

/// One section per Jellyfin server: its resume items as thumbnail cards and,
/// on the home page, its libraries as wide tiles. Clicking a card plays the
/// item or drills into the series.
fn jellyfin_sections(
    ui: &mut Ui,
    shared: &Arc<Shared>,
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
    include_libraries: bool,
) {
    for source in shared
        .sources
        .snapshot()
        .into_iter()
        .filter(|source| source.is_jellyfin())
    {
        let Some(snapshot) = shared.jellyfin.snapshot(&source.id) else { continue };
        if snapshot.libraries.is_empty() && snapshot.resume.is_empty() {
            continue;
        }
        ui.space(14.0);
        // The section carries the source's own name, the same label the
        // sidebar shows, so renaming a source follows it everywhere.
        ui.strong(&source.name);
        ui.space(8.0);
        if !snapshot.resume.is_empty() {
            let card_w = fit_card_width(ui.available_width());
            for chunk in snapshot.resume.chunks(per_row(ui, card_w)) {
                ui.horizontal(|ui| {
                    for item in chunk {
                        let clicked = crate::ui::jellyfin_page::item_card(
                            ui,
                            &mut state.thumbnails,
                            item,
                            card_w,
                        );
                        if clicked {
                            if item.is_series() {
                                state.nav = Nav::Jellyfin(
                                    crate::ui::jellyfin_page::View::Series {
                                        source: source.id.clone(),
                                        series: item.id.clone(),
                                    },
                                );
                                ui.ctx.request_relayout();
                            } else {
                                actions.push(Action::PlayJellyfin {
                                    source: source.id.clone(),
                                    item_id: item.id.clone(),
                                    title: item.name.clone(),
                                });
                            }
                        }
                        ui.space(CARD_GAP);
                    }
                });
                ui.space(6.0);
            }
        }
        if include_libraries && !snapshot.libraries.is_empty() {
            ui.space(4.0);
            let card_w = crate::ui::jellyfin_page::library_card_width(ui.available_width());
            for chunk in snapshot.libraries.chunks(per_row(ui, card_w)) {
                ui.horizontal(|ui| {
                    for library in chunk {
                        if crate::ui::jellyfin_page::library_card(
                            ui,
                            &mut state.thumbnails,
                            library,
                            card_w,
                        ) {
                            state.nav = Nav::Jellyfin(crate::ui::jellyfin_page::View::Library {
                                source: source.id.clone(),
                                library: library.id.clone(),
                            });
                            ui.ctx.request_relayout();
                        }
                        ui.space(CARD_GAP);
                    }
                });
                ui.space(8.0);
            }
        }
    }
}

/// Continue watching as a wrapping grid of cards.
fn continue_view(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    continue_cards: &[ItemCard],
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
) {
    page_header(
        ui,
        rect,
        state,
        None,
        "Continue watching",
        HeaderControls::default(),
        actions,
    );
    let body = below(rect, HEADER_H);
    ui.in_rect("continue.body", body, |ui| {
        if continue_cards.is_empty() && !jellyfin_has_resume(shared) {
            ui.secondary("Nothing in progress. Play something from your library.");
            return;
        }
        ScrollArea::new().id("library.continue-scroll").show(ui, |ui| {
            if !continue_cards.is_empty() {
                let card_w = fit_card_width(ui.available_width());
                for chunk in continue_cards.chunks(per_row(ui, card_w)) {
                    ui.horizontal(|ui| {
                        for card in chunk {
                            show_card(
                                ui,
                                state,
                                card,
                                card_w,
                                shared.library.progress_for(&card.path),
                                actions,
                            );
                            ui.space(CARD_GAP);
                        }
                    });
                    ui.space(6.0);
                }
                ui.space(14.0);
            }
            jellyfin_sections(ui, shared, state, actions, false);
            ui.space(24.0);
        });
    });
}

/// One series, in the shape of a streaming service: a full-width hero of
/// the first episode's art fading into the page, the title and details over
/// the fade, a resume button, the cast and crew, then the folders.
fn series_view(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    series: &SeriesView,
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
) {
    let dark = ui.surface.darkness() > 0.5;
    let background = if dark { Color::hex(0x181818) } else { Color::hex(0xF6F6F6) };
    let movie_only = series.seasons == 0
        && series.movies == 1
        && series.entries.len() == 1
        && series.entries[0].kind == EntryKind::Movie;
    // The hero grows with the width so the cover crop stays the same shape
    // at every window size, but never takes more than about half of the
    // page height — a wide, short window must not swallow the content.
    let hero_h = (rect.width() * 0.385)
        .clamp(260.0, 520.0)
        .min((rect.height() * 0.55).max(260.0));
    let hero = Rect::from_min_size(rect.min, vec2(rect.width(), hero_h));
    let placeholder = if dark { Color::white(0.05) } else { Color::black(0.05) };

    // Everything is measured and interacted with before any painting, so
    // the painters never overlap the ui borrow.
    let texture = state.thumbnails.thumbnail(ui.ctx, series.thumb.as_deref());
    let title_st = TextStyle::new(28.0).weight(Weight::Bold);
    let title_layout = ui.layout_text(&series.name, &title_st);
    let meta_st = TextStyle::new(12.5).weight(Weight::Medium);
    let meta = meta_line(series);
    let meta = ellipsize(ui.ctx, &meta, &meta_st, rect.width() - 68.0);
    let meta_layout = ui.layout_text(&meta, &meta_st);
    let pill_st = TextStyle::new(13.5).weight(Weight::Semibold);
    let float_st = TextStyle::new(12.5).weight(Weight::Medium);
    let back_layout = ui.layout_text("Library", &float_st);
    let add_layout = ui.layout_text("Add a film", &float_st);
    let target = shared.library.resume_target(&series.id);
    let resume_label = match &target {
        Some((_, position, true)) => format!("Resume {}", crate::ui::format_time(*position)),
        _ => "Play".to_string(),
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
    let back = ui.interact(ui.make_id("series.back"), back_hit, Sense::Click);
    if let Some(node) = ui.access(back.id, Role::Button, back_hit) {
        node.label("Back to Library");
    }
    if back.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let add_hit = Rect::from_min_size(
        vec2(hero.max.x - 18.0 - 96.0, hero.min.y + 15.0),
        vec2(96.0, 30.0),
    );
    let add = ui.interact(ui.make_id("series.add"), add_hit, Sense::Click);
    if let Some(node) = ui.access(add.id, Role::Button, add_hit) {
        node.label("Add a film");
    }
    if add.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let pad = 34.0;
    let resume = ui.interact(ui.make_id("series.resume"), pill, Sense::Click);
    if let Some(node) = ui.access(resume.id, Role::Button, pill) {
        node.label("Resume");
    }
    if resume.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let lift = ui.ctx.animate_bool(resume.id.with("h"), resume.hovered, Tuning::SNAP);

    if back.clicked {
        state.nav = Nav::Home;
        ui.ctx.request_relayout();
    }
    if add.clicked {
        state.begin_pick(Some(series.id.clone()));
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
    p.fill(add_hit, Corner::Capsule, scrim);
    p.icon(vec2(add_hit.min.x + 16.0, add_hit.center().y), 11.0, Icon::Plus, Color::WHITE);
    p.text(
        vec2(add_hit.min.x + 26.0, add_hit.center().y - add_layout.size.y * 0.5),
        &add_layout,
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
    p.fill(pill, 19.0, Color::WHITE.alpha((0.9 + 0.1 * lift).min(1.0)));
    p.text_centered(pill, &resume_layout, Color::hex(0x141414), 1.0);
    if resume.clicked && let Some((path, _, _)) = target {
        actions.push(Action::Play(path));
    }
    // The scrolled content below the hero: cast, then the folders.
    let list = Rect::from_min_size(
        vec2(rect.min.x, hero.max.y),
        vec2(rect.width(), (rect.height() - hero_h).max(0.0)),
    );
    ui.in_rect("series.list", list, |ui| {
        ScrollArea::new().id("library.series-scroll").show(ui, |ui| {
            if !series.ratings.is_empty() {
                rating_chips(ui, &series.ratings);
                ui.space(10.0);
            }
            if let Some(tagline) = series.tagline.as_deref().map(str::trim).filter(|tagline| !tagline.is_empty()) {
                ui.secondary(&format!("“{tagline}”"));
                ui.space(6.0);
            }
            if let Some(overview) = series.overview.as_deref().map(str::trim).filter(|overview| !overview.is_empty()) {
                ui.secondary(overview);
                ui.space(12.0);
            }
            let mut people: Vec<(&str, Option<&str>, Option<&str>)> = Vec::new();
            for person in series.cast.iter().chain(series.creators.iter()) {
                if people.len() >= 16 || people.iter().any(|(name, _, _)| *name == person.name.as_str()) {
                    continue;
                }
                people.push((
                    person.name.as_str(),
                    person.character.as_deref().or(person.role.as_deref()),
                    person.photo.as_deref(),
                ));
            }
            if !people.is_empty() {
                ui.strong("Cast and Crew");
                ui.space(10.0);
                ScrollArea::horizontal().id("library.cast").height(112.0).show(ui, |ui| {
                    for (name, subtitle, photo) in &people {
                        avatar_tile(ui, state, name, *subtitle, *photo);
                        ui.space(12.0);
                    }
                });
                ui.space(12.0);
            } else if !series.contributors.is_empty() {
                ui.strong("Cast and Crew");
                ui.space(10.0);
                ScrollArea::horizontal().id("library.cast").height(112.0).show(ui, |ui| {
                    for name in &series.contributors {
                        avatar_tile(ui, state, name, None, None);
                        ui.space(12.0);
                    }
                });
                ui.space(12.0);
            }
            if movie_only {
                ui.space(16.0);
                return;
            }
            if series.entries.is_empty() {
                ui.secondary("This series has no folders yet. Add one with the button above.");
                return;
            }
            let card_w = fit_card_width(ui.available_width());
            for entry in &series.entries {
                let st = TextStyle::new(14.0).weight(Weight::Semibold);
                ui.styled_text(&entry.name, st, ui.surface.text_color());
                if !entry.ratings.is_empty() {
                    ui.space(6.0);
                    rating_chips(ui, &entry.ratings);
                }
                if let Some(overview) = entry.overview.as_deref().map(str::trim).filter(|overview| !overview.is_empty())
                    && entry.kind == EntryKind::Movie
                {
                    ui.space(4.0);
                    ui.secondary(overview);
                }
                ui.space(6.0);
                // Each row keeps its own scroll position.
                ui.scope_id(Id::new(entry.id.as_str()), |ui| {
                    card_row(ui, state, &entry.items, "library.row", card_w, actions, |card| {
                        shared.library.progress_for(&card.path)
                    });
                });
                ui.space(10.0);
            }
            ui.space(16.0);
        });
    });
}

/// The details line under a hero title.
fn meta_line(series: &SeriesView) -> String {
    let mut parts = Vec::new();
    let single_movie = series.seasons == 0 && series.movies == 1 && series.entries.len() == 1;
    if let Some(year) = series.year {
        match series.end_year {
            Some(end) if end > year => parts.push(format!("{year}–{end}")),
            _ => parts.push(year.to_string()),
        }
    }
    if let Some(rating) = series.content_rating.as_deref().filter(|rating| !rating.trim().is_empty()) {
        parts.push(rating.to_string());
    }
    if let Some(rating) = best_rating(&series.ratings) {
        parts.push(format!("★ {rating:.1}"));
    }
    if single_movie {
        if series.movies > 0 {
            parts.push("1 movie".into());
        }
    } else {
        if series.episodes > 0 {
            parts.push(if series.episodes == 1 { "1 episode".into() } else { format!("{} episodes", series.episodes) });
        }
        if series.movies > 0 {
            parts.push(if series.movies == 1 { "1 movie".into() } else { format!("{} movies", series.movies) });
        }
    }
    if series.runtime > 0.0 {
        if single_movie {
            parts.push(format!("{} min", (series.runtime / 60.0).round() as i64));
        } else {
            let total = series.runtime as i64;
            let hours = total / 3600;
            let minutes = (total % 3600) / 60;
            parts.push(if hours > 0 { format!("{hours} hr {minutes} min") } else { format!("{minutes} min") });
        }
    }
    if !series.resolution.is_empty() {
        parts.push(series.resolution.clone());
    }
    parts.extend(series.genres.iter().cloned());
    parts.join("  ·  ")
}

fn best_rating(ratings: &Ratings) -> Option<f64> {
    ratings.imdb.or(ratings.tmdb)
}

fn rating_chips(ui: &mut Ui, ratings: &Ratings) {
    let mut chips: Vec<(String, Color, Color)> = Vec::new();
    if let Some(score) = ratings.imdb {
        chips.push((format!("IMDb {score:.1}"), Color::hex(0xF5C518), Color::hex(0x171717)));
    }
    if let Some(score) = ratings.tmdb {
        chips.push((format!("TMDB {score:.1}"), Color::hex(0x01B4E4), Color::WHITE));
    }
    if let Some(score) = ratings.rotten_tomatoes {
        chips.push((format!("RT {score}%"), Color::hex(0xFA320A), Color::WHITE));
    }
    if let Some(score) = ratings.metacritic {
        chips.push((format!("Meta {score}"), Color::hex(0x66CC33), Color::WHITE));
    }
    if chips.is_empty() {
        return;
    }
    let st = TextStyle::new(11.5).weight(Weight::Semibold);
    let layouts: Vec<_> = chips
        .into_iter()
        .map(|(label, background, foreground)| (ui.layout_text(&label, &st), background, foreground))
        .collect();
    let pad = 10.0;
    let gap = 8.0;
    let width = layouts.iter().map(|(layout, _, _)| layout.size.x + pad * 2.0).sum::<f32>()
        + gap * (layouts.len().saturating_sub(1)) as f32;
    let rect = ui.allocate(vec2(width, 26.0));
    let mut p = ui.painter();
    let mut x = rect.min.x;
    for (layout, background, foreground) in &layouts {
        let w = layout.size.x + pad * 2.0;
        let chip = Rect::from_min_size(vec2(x, rect.min.y + 1.0), vec2(w, 24.0));
        p.fill(chip, Corner::Capsule, *background);
        p.text_centered(chip, layout, *foreground, 1.0);
        x += w + gap;
    }
}

/// One cast or crew chip: a photo when available, otherwise an initial
/// monogram, with the name and role beneath.
fn avatar_tile(ui: &mut Ui, state: &mut LibraryUi, name: &str, subtitle: Option<&str>, photo: Option<&str>) {
    const SIZE: f32 = 56.0;
    const TILE_W: f32 = 92.0;
    const LABEL: f32 = 42.0;
    let response = ui.allocate_response(vec2(TILE_W, SIZE + LABEL), Sense::Hover);
    let circle = Rect::from_center_size(
        vec2(response.rect.center().x, response.rect.min.y + SIZE * 0.5),
        Vec2::splat(SIZE),
    );
    let initials: String = name
        .split_whitespace()
        .take(2)
        .filter_map(|word| word.chars().next())
        .flat_map(|c| c.to_uppercase())
        .collect();
    let st = TextStyle::new(18.0).weight(Weight::Semibold);
    let layout = ui.layout_text(&initials, &st);
    let image = photo
        .map(|photo| photo.to_string())
        .and_then(|photo| state.thumbnails.thumbnail(ui.ctx, Some(&photo)));
    let name_st = TextStyle::new(10.5);
    let short = ellipsize(ui.ctx, name, &name_st, TILE_W);
    let name_layout = ui.layout_text(&short, &name_st);
    let sub_st = TextStyle::new(9.5);
    let subtitle = subtitle.map(str::trim).filter(|subtitle| !subtitle.is_empty());
    let sub_short = subtitle.map(|subtitle| ellipsize(ui.ctx, subtitle, &sub_st, TILE_W));
    let sub_layout = sub_short.as_deref().map(|subtitle| ui.layout_text(subtitle, &sub_st));
    let text_color = ui.surface.text_color();
    let faded = text_color.fade(0.6);
    let dim = text_color.fade(0.45);
    let accent = ui.ctx.theme.accent;
    let mut p = ui.painter();
    if let Some((image, width, height)) = image {
        let mask = p.add_mask(circle, Corner::Capsule, false, Default::default());
        p.with_mask(mask, |p| {
            p.image(circle, 0.0, image, artwork::cover_uv(width, height, circle), Color::WHITE);
        });
    } else {
        p.gradient(circle, Corner::Capsule, accent.fade(0.75), accent.fade(0.45), vec2(0.0, 1.0));
        p.text_centered(circle, &layout, Color::WHITE, 1.0);
    }
    p.text_centered(
        Rect::from_min_size(
            vec2(response.rect.center().x - TILE_W * 0.5, circle.max.y + 4.0),
            vec2(TILE_W, 14.0),
        ),
        &name_layout,
        faded,
        1.0,
    );
    if let Some(layout) = &sub_layout {
        p.text_centered(
            Rect::from_min_size(
                vec2(response.rect.center().x - TILE_W * 0.5, circle.max.y + 17.0),
                vec2(TILE_W, 12.0),
            ),
            layout,
            dim,
            1.0,
        );
    }
}

fn entry_meta_line(entry: &EntryView) -> String {
    let mut parts = Vec::new();
    if let Some(year) = entry.year {
        parts.push(year.to_string());
    }
    if let Some(runtime) = entry.runtime
        && runtime > 0.0
    {
        parts.push(format!("{} min", (runtime / 60.0).round() as i64));
    }
    if let Some(rating) = entry.content_rating.as_deref().filter(|rating| !rating.trim().is_empty()) {
        parts.push(rating.to_string());
    }
    parts.extend(entry.genres.iter().take(4).cloned());
    parts.join("  ·  ")
}

/// One season or movie folder, as a list of episode rows.
fn season_view(
    ui: &mut Ui,
    rect: Rect,
    shared: &Arc<Shared>,
    series: &SeriesView,
    entry: &EntryView,
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
) {
    page_header(
        ui,
        rect,
        state,
        Some((&series.name, Nav::Series(series.id.clone()))),
        &entry.name,
        HeaderControls {
            refresh: Some((series.id.clone(), entry.id.clone())),
            ..HeaderControls::default()
        },
        actions,
    );
    let body = below(rect, HEADER_H);
    ui.in_rect("season.body", body, |ui| {
        if entry.items.is_empty() {
            ui.secondary("This folder has no video files.");
            return;
        }
        ScrollArea::new().id("library.season-scroll").show(ui, |ui| {
            if !entry.ratings.is_empty() {
                rating_chips(ui, &entry.ratings);
                ui.space(10.0);
            }
            let meta = entry_meta_line(entry);
            if !meta.is_empty() {
                ui.secondary(&meta);
                ui.space(6.0);
            }
            if let Some(tagline) = entry.tagline.as_deref().map(str::trim).filter(|tagline| !tagline.is_empty()) {
                ui.secondary(&format!("“{tagline}”"));
                ui.space(6.0);
            }
            if let Some(overview) = entry.overview.as_deref().map(str::trim).filter(|overview| !overview.is_empty()) {
                ui.secondary(overview);
                ui.space(12.0);
            }
            let scope = ui.make_id(("episodes", &entry.id));
            super::episode_list::show(
                ui, scope, entry.revision, entry.items.len(),
                |i| episode_height(&entry.items[i]),
                |ui, position, response| episode_row(
                    ui, state, &entry.items[position], position, response,
                    entry.kind == EntryKind::Season, &shared.library, actions,
                ),
            );
            ui.space(16.0);
        });
    });
}

/// The buttons shown at the right of a content header.
#[derive(Default)]
struct HeaderControls {
    /// Outer `Some` shows the add button; the inner one is the series the
    /// folder joins, or none for a brand-new series.
    add: Option<Option<String>>,
    /// Shows a Refresh button that rescans this season folder.
    refresh: Option<(String, String)>,
}

/// The content header: an Apple-style back chevron, the title, and optional
/// controls on the right. Series are managed from the sidebar's right-click
/// menu instead of a header button.
fn page_header(
    ui: &mut Ui,
    rect: Rect,
    state: &mut LibraryUi,
    back: Option<(&str, Nav)>,
    title: &str,
    controls: HeaderControls,
    actions: &mut Vec<Action>,
) {
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER_H));
    let title_style = TextStyle::new(21.0).weight(Weight::Bold);
    let title_layout = ui.layout_text(title, &title_style);
    let text_color = ui.surface.text_color();
    ui.in_rect("library.header", header, |ui| {
        // Without a back row the title sits centered in the header; with
        // one, the chevron row takes the top and the title moves down.
        let y = if back.is_some() {
            header.min.y + 30.0
        } else {
            header.min.y + (HEADER_H - title_layout.size.y) * 0.5
        };
        let title_center = y + title_layout.size.y * 0.5;
        if let Some((label, target)) = back
            && back_button(ui, label)
        {
            state.nav = target;
            ui.ctx.request_relayout();
        }
        ui.painter().text(vec2(header.min.x, y), &title_layout, text_color);
        if let Some(series) = &controls.add {
            let button_rect = Rect::from_center_size(
                vec2(header.max.x - 66.0, title_center),
                vec2(132.0, 32.0),
            );
            let series = series.clone();
            ui.in_rect("library.header.add", button_rect, move |ui| {
                if ui.add(Button::new("Add a film").icon(Icon::Plus)).clicked() {
                    state.begin_pick(series);
                }
            });
        }
        if let Some((series, entry)) = &controls.refresh {
            let button_rect = Rect::from_center_size(
                vec2(header.max.x - 48.0, title_center),
                vec2(96.0, 32.0),
            );
            let series = series.clone();
            let entry = entry.clone();
            ui.in_rect("library.header.refresh", button_rect, move |ui| {
                if ui.add(Button::new("Refresh")).clicked() {
                    actions.push(Action::RefreshEntry { series, entry });
                }
            });
        }
    });
}

/// A small capsule with a left chevron and the destination's name.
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

/// Everything under the fixed header.
fn below(rect: Rect, header_h: f32) -> Rect {
    Rect::from_min_size(
        vec2(rect.min.x, rect.min.y + header_h),
        vec2(rect.width(), (rect.height() - header_h).max(0.0)),
    )
}

/// The centered hint shown before anything is registered.
fn empty_state(ui: &mut Ui, state: &mut LibraryUi) {
    ui.space(140.0);
    ui.vertical(ui.available_width(), |ui| {
        ui.horizontal_centered(|ui| {
            ui.strong("Your library is empty");
        });
        ui.space(4.0);
        ui.horizontal_centered(|ui| {
            ui.secondary("Add a folder of episodes as a season, or a movie.");
        });
        ui.space(16.0);
        ui.horizontal_centered(|ui| {
            if ui.add(Button::new("Add a film").prominent().icon(Icon::Plus)).clicked() {
                state.begin_pick(None);
            }
        });
    });
}

/// A horizontal row of item cards: slid by dragging, paged with the end
/// arrows. The generic strip lives in `ui::strip`; this only renders cards.
fn card_row(
    ui: &mut Ui,
    state: &mut LibraryUi,
    cards: &[ItemCard],
    scroll_id: &'static str,
    card_w: f32,
    actions: &mut Vec<Action>,
    progress: impl Fn(&ItemCard) -> Option<crate::media_library::Progress>,
) {
    let row_h = thumb_h(card_w) + LABEL_H;
    strip::hstrip(ui, scroll_id, cards.len(), card_w, CARD_GAP, row_h, |ui, index| {
        show_card(
            ui,
            state,
            &cards[index],
            card_w,
            progress(&cards[index]),
            actions,
        );
    });
}

fn per_row(ui: &mut Ui, card_w: f32) -> usize {
    (((ui.available_width() + CARD_GAP) / (card_w + CARD_GAP)).floor() as usize).max(1)
}

/// One thumbnail card: picture, progress bar at its bottom edge, title and
/// detail beneath. Clicking plays the file and closes the page. Holding and
/// moving is a row drag, so a wander past the click slop never plays.
fn show_card(
    ui: &mut Ui,
    state: &mut LibraryUi,
    card: &ItemCard,
    card_w: f32,
    progress: Option<crate::media_library::Progress>,
    actions: &mut Vec<Action>,
) {
    let thumb_h = thumb_h(card_w);
    let response = ui.allocate_response(vec2(card_w, thumb_h + LABEL_H), Sense::Click);
    if let Some(node) = ui.access(response.id, Role::Button, response.rect) {
        node.label(&card.title);
    }
    ui.ctx.focusable(response.id);
    if !response.clicked && !response.held && !response.released && !response.rect.expand(10.0).intersects(&ui.clip) {
        return;
    }
    if response.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let grow = 1.0 + 0.05 * ui.ctx.animate_bool(response.id.with("hover"), response.hovered, Tuning::SNAP);
    let thumb = Rect::from_center_size(
        response.rect.center() - vec2(0.0, LABEL_H * 0.5),
        vec2(card_w * grow, thumb_h * grow),
    );
    let title_style = TextStyle::new(13.0).weight(Weight::Medium);
    let detail_style = TextStyle::new(11.5);
    let title = ellipsize(ui.ctx, &card.title, &title_style, card_w);
    let detail = ellipsize(ui.ctx, &card.detail, &detail_style, card_w);
    let title_layout = ui.layout_text(&title, &title_style);
    let detail_layout = ui.layout_text(&detail, &detail_style);
    let image = state.thumbnails.thumbnail(ui.ctx, card.thumb.as_deref());
    let fraction = progress_fraction(progress);

    let dark = ui.surface.darkness() > 0.5;
    let placeholder = if dark { Color::white(0.07) } else { Color::black(0.06) };
    let text_color = ui.surface.text_color();
    let dim_color = text_color.fade(0.35);
    let faded = text_color.fade(0.6);
    let accent = ui.ctx.theme.accent;
    let mut p = ui.painter();
    p.fill(thumb, 8.0, placeholder);
    if let Some((image, width, height)) = image {
        p.image(thumb, 8.0, image, artwork::cover_uv(width, height, thumb), Color::WHITE);
    } else {
        p.icon(thumb.center(), 26.0, Icon::Photo, dim_color);
    }
    artwork::progress_strip(&mut p, thumb, fraction, accent);
    p.text(
        vec2(response.rect.min.x, response.rect.min.y + thumb_h + 7.0),
        &title_layout,
        text_color,
    );
    p.text(
        vec2(response.rect.min.x, response.rect.min.y + thumb_h + 27.0),
        &detail_layout,
        faded,
    );
    if strip::clicked(ui, &response) {
        actions.push(Action::Play(card.path.clone()));
    }
}

/// A series card for the home grid: the series' first thumbnail, its name
/// and a count summary. Clicking drills in.
fn show_series_card(ui: &mut Ui, state: &mut LibraryUi, series: &SeriesView, card_w: f32) {
    let thumb_h = thumb_h(card_w);
    let response = ui.allocate_response(vec2(card_w, thumb_h + LABEL_H), Sense::Click);
    if let Some(node) = ui.access(response.id, Role::Button, response.rect) {
        node.label(&series.name);
    }
    ui.ctx.focusable(response.id);
    if !response.clicked && !response.rect.expand(10.0).intersects(&ui.clip) {
        return;
    }
    if response.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let grow = 1.0 + 0.05 * ui.ctx.animate_bool(response.id.with("hover"), response.hovered, Tuning::SNAP);
    let thumb = Rect::from_center_size(
        response.rect.center() - vec2(0.0, LABEL_H * 0.5),
        vec2(card_w * grow, thumb_h * grow),
    );
    let title_style = TextStyle::new(13.0).weight(Weight::Medium);
    let detail_style = TextStyle::new(11.5);
    let caption = counts_text(series);
    let title = ellipsize(ui.ctx, &series.name, &title_style, card_w);
    let detail = ellipsize(ui.ctx, &caption, &detail_style, card_w);
    let title_layout = ui.layout_text(&title, &title_style);
    let detail_layout = ui.layout_text(&detail, &detail_style);
    let image = state.thumbnails.thumbnail(ui.ctx, series.thumb.as_deref());

    let dark = ui.surface.darkness() > 0.5;
    let placeholder = if dark { Color::white(0.07) } else { Color::black(0.06) };
    let text_color = ui.surface.text_color();
    let dim_color = text_color.fade(0.35);
    let faded = text_color.fade(0.6);
    let mut p = ui.painter();
    p.fill(thumb, 8.0, placeholder);
    if let Some((image, width, height)) = image {
        p.image(thumb, 8.0, image, artwork::cover_uv(width, height, thumb), Color::WHITE);
    } else {
        p.icon(thumb.center(), 26.0, Icon::Layers, dim_color);
    }
    p.text(
        vec2(response.rect.min.x, response.rect.min.y + thumb_h + 7.0),
        &title_layout,
        text_color,
    );
    p.text(
        vec2(response.rect.min.x, response.rect.min.y + thumb_h + 27.0),
        &detail_layout,
        faded,
    );
    if response.clicked {
        state.collapsed.remove(&series.id);
        state.nav = Nav::Series(series.id.clone());
        ui.ctx.request_relayout();
    }
}

fn episode_height(card: &ItemCard) -> f32 {
    if card.overview.as_deref().is_some_and(|s| !s.trim().is_empty()) { 128.0 } else { 106.0 }
}

/// One row in a season: small thumbnail with its progress bar, the episode
/// number and title, the detail line and an optional overview. Clicking plays
/// the file.
#[allow(clippy::too_many_arguments)]
fn episode_row(
    ui: &mut Ui,
    state: &mut LibraryUi,
    card: &ItemCard,
    position: usize,
    response: Response,
    numbered: bool,
    library: &crate::media_library::LibraryStore,
    actions: &mut Vec<Action>,
) {
    const THUMB_W: f32 = 160.0;
    const ROW_THUMB_H: f32 = 90.0;
    let overview = card.overview.as_deref().map(str::trim).filter(|overview| !overview.is_empty());
    let row_h = episode_height(card);
    let width = ui.available_width();
    if let Some(node) = ui.access(response.id, Role::Button, response.rect) {
        node.label(&card.title);
    }
    ui.ctx.focusable(response.id);
    // Keep layout, keyboard focus and screen-reader actions for every row.
    if !response.clicked && !response.rect.intersects(&ui.clip) {
        return;
    }
    let progress = library.progress_for(&card.path);
    if response.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui.ctx.animate_bool(response.id.with("hover"), response.hovered, Tuning::SNAP);
    let thumb = Rect::from_min_size(
        response.rect.min + vec2(6.0, (row_h - ROW_THUMB_H) * 0.5),
        vec2(THUMB_W, ROW_THUMB_H),
    );
    let title_style = TextStyle::new(13.0).weight(Weight::Medium);
    let detail_style = TextStyle::new(11.5);
    let text_w = (width - THUMB_W - 44.0).max(0.0);
    let display_title = if numbered {
        let number = card.episode_number.unwrap_or(position as i32 + 1);
        format!("{number}. {}", card.title)
    } else {
        card.title.clone()
    };
    let title = ellipsize(ui.ctx, &display_title, &title_style, text_w);
    let detail = ellipsize(ui.ctx, &card.detail, &detail_style, text_w);
    let overview_short = overview.map(|overview| ellipsize(ui.ctx, overview, &detail_style, text_w));
    let title_layout = ui.layout_text(&title, &title_style);
    let detail_layout = ui.layout_text(&detail, &detail_style);
    let overview_layout = overview_short.as_deref().map(|overview| ui.layout_text(overview, &detail_style));
    let image = state.thumbnails.thumbnail(ui.ctx, card.thumb.as_deref());

    let dark = ui.surface.darkness() > 0.5;
    // Apple-style alternating rows.
    let zebra = if position.is_multiple_of(2) {
        if dark { Color::white(0.032) } else { Color::black(0.032) }
    } else {
        Color::white(0.0)
    };
    let hover_fill = if dark { Color::white(0.045) } else { Color::black(0.04) };
    let placeholder = if dark { Color::white(0.07) } else { Color::black(0.06) };
    let text_color = ui.surface.text_color();
    let dim_color = text_color.fade(0.35);
    let faded = text_color.fade(0.6);
    let overview_color = text_color.fade(0.55);
    let accent = ui.ctx.theme.accent;
    let mut p = ui.painter();
    p.fill(response.rect, 8.0, zebra);
    p.fill(response.rect, 8.0, hover_fill.fade(hover));
    p.fill(thumb, 6.0, placeholder);
    if let Some((image, width, height)) = image {
        p.image(thumb, 6.0, image, artwork::cover_uv(width, height, thumb), Color::WHITE);
    } else {
        p.icon(thumb.center(), 22.0, Icon::Photo, dim_color);
    }
    artwork::progress_strip(&mut p, thumb, progress_fraction(progress), accent);
    let text_x = thumb.max.x + 16.0;
    let top = if overview.is_some() {
        response.rect.min.y + 16.0
    } else {
        response.rect.min.y + 24.0
    };
    p.text(vec2(text_x, top), &title_layout, text_color);
    p.text(vec2(text_x, top + 20.0), &detail_layout, faded);
    if let Some(layout) = &overview_layout {
        p.text(vec2(text_x, top + 40.0), layout, overview_color);
    }
    if response.clicked {
        actions.push(Action::Play(card.path.clone()));
    }
}

fn counts_text(series: &SeriesView) -> String {
    let mut parts = Vec::new();
    let single_movie = series.seasons == 0 && series.movies == 1 && series.entries.len() == 1;
    if single_movie {
        if let Some(year) = series.year {
            parts.push(year.to_string());
        }
        if let Some(rating) = best_rating(&series.ratings) {
            parts.push(format!("★ {rating:.1}"));
        }
        if parts.is_empty() {
            parts.push("1 movie".to_string());
        }
        return parts.join(" \u{b7} ");
    }
    if series.seasons > 0 {
        parts.push(if series.seasons == 1 {
            "1 season".to_string()
        } else {
            format!("{} seasons", series.seasons)
        });
    }
    if series.movies > 0 {
        parts.push(if series.movies == 1 {
            "1 movie".to_string()
        } else {
            format!("{} movies", series.movies)
        });
    }
    if series.episodes > 0 {
        parts.push(format!("{} episodes", series.episodes));
    }
    parts.join(" \u{b7} ")
}

/// The first step of adding: choose whether the new content is a season
/// (a folder of episodes) or a movie (a single video file). The file or
/// folder dialog only opens once the kind is known.
fn kind_sheet(
    ctx: &mut Context,
    area: Rect,
    series: &Option<String>,
    state: &mut LibraryUi,
    actions: &mut Vec<Action>,
) {
    let dismissed = sheet::show(
        ctx,
        area,
        "library-pick",
        440.0,
        290.0,
        "Add to Library",
        |ui| {
            ui.secondary("What are you adding?");
            ui.space(12.0);
            if kind_tile(ui, Id::new("library-pick.season"), Icon::Folder, "Season", "A folder of episodes") {
                actions.push(Action::PickSeasonFolder { series: series.clone() });
                state.close_pick();
            }
            ui.space(8.0);
            if kind_tile(ui, Id::new("library-pick.movie"), Icon::Play, "Movie", "A single video file") {
                actions.push(Action::PickMovieFile { series: series.clone() });
                state.close_pick();
            }
        },
    );
    if dismissed {
        state.close_pick();
    }
}

/// One choice tile: an icon tile, the kind's name and what it expects.
fn kind_tile(ui: &mut Ui, id: Id, icon: Icon, label: &str, caption: &str) -> bool {
    let r = ui.allocate_response(vec2(ui.available_width(), 64.0), Sense::Click);
    let hit = ui.interact(id, r.rect, Sense::Click);
    ui.ctx.focusable(id);
    if let Some(node) = ui.access(id, Role::Button, r.rect) {
        node.label(label);
    }
    if hit.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui.ctx.animate_bool(id.with("h"), hit.hovered, Tuning::SNAP);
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
    let label_st = TextStyle::new(13.5).weight(Weight::Semibold);
    let label_layout = ui.layout_text(label, &label_st);
    let caption_st = TextStyle::new(11.5);
    let caption_layout = ui.layout_text(caption, &caption_st);
    let mut p = ui.painter();
    p.fill(r.rect, 10.0, fill);
    let tile = Rect::from_center_size(
        vec2(r.rect.min.x + 30.0, r.rect.center().y),
        Vec2::splat(36.0),
    );
    p.gradient(tile, 8.0, tile_top, tile_bottom, vec2(0.0, 1.0));
    p.icon(tile.center(), 17.0, icon, glyph);
    p.text(
        vec2(r.rect.min.x + 58.0, r.rect.center().y - label_layout.size.y - 2.0),
        &label_layout,
        text_color,
    );
    p.text(
        vec2(r.rect.min.x + 58.0, r.rect.center().y + 2.0),
        &caption_layout,
        text_color.fade(0.6),
    );
    ui.focus_ring(id, r.rect, 10.0);
    hit.clicked
}

/// The modal that turns a picked folder or file into a season or a movie. A
/// series dropdown picks the destination: it starts on the series the add
/// was opened from, or on a matching registered series name, and offers a
/// new series otherwise. The buttons sit pinned to the bottom of the panel.
fn add_sheet(
    ctx: &mut Context,
    area: Rect,
    view: &LibraryView,
    add: &mut AddSheet,
    actions: &mut Vec<Action>,
) {
    // The two closures share the sheet through a cell.
    let add = std::cell::RefCell::new(add);
    let dismissed = sheet::with_footer(
        ctx,
        area,
        "library-add",
        480.0,
        300.0,
        "Add to Library",
        |ui| {
            let add = &mut *add.borrow_mut();
            let kind_word = match add.kind {
                EntryKind::Season => "Season folder",
                EntryKind::Movie => "Movie file",
            };
            let width = ui.available_width();
            let folder = ellipsize(ui.ctx, &add.folder, &TextStyle::new(12.0), width);
            ui.caption(&format!("{kind_word} \u{b7} {folder}"));
            ui.space(14.0);
            // Every control spans the sheet's width, so their edges line up.
            let mut options: Vec<String> =
                view.series.iter().map(|series| series.name.clone()).collect();
            options.push("New series\u{2026}".to_string());
            let selected = add.series.as_ref().and_then(|id| {
                view.series.iter().position(|series| &series.id == id)
            });
            let value = match &add.series {
                Some(id) => view
                    .series
                    .iter()
                    .find(|series| &series.id == id)
                    .map(|series| series.name.clone())
                    .unwrap_or_else(|| "Series".to_string()),
                None => "New series\u{2026}".to_string(),
            };
            if let Some(pick) = dropdown::select(
                ui,
                Id::new("library-add.series"),
                &value,
                width,
                &options,
                selected.or_else(|| Some(options.len() - 1)),
            ) {
                add.series = if pick < view.series.len() {
                    Some(view.series[pick].id.clone())
                } else {
                    None
                };
            }
            if add.series.is_none() {
                ui.space(8.0);
                ui.add(TextEdit::new(&mut add.new_name).hint("Series name").width(width));
            }
        },
        |ui| {
            let add = &*add.borrow();
            ui.horizontal_right(|ui| {
                if ui.button("Cancel").clicked() {
                    actions.push(Action::CancelAdd);
                }
                ui.space(8.0);
                if ui.prominent_button("Add to Library").clicked() {
                    actions.push(Action::Add {
                        series: add.series.clone(),
                        new_name: add.new_name.clone(),
                        kind: add.kind,
                        path: add.folder.clone(),
                    });
                }
            });
        },
    );
    if dismissed {
        actions.push(Action::CancelAdd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Run with --release and --nocapture"]
    fn measure_episode_scroll() {
        use rust_glass::input::Event;
        use std::time::Instant;
        let shared = Arc::new(Shared::new(None));
        let mut ui = LibraryUi {
            nav: Nav::Season { series: "show".into(), entry: "season".into() },
            ..Default::default()
        };
        let cards = (0..10_000).map(|i| ItemCard {
            path: format!("videos/movie-{i}.mp4"),
            title: format!("Episode {i}"),
            detail: "45 minutes · 1080p".into(),
            overview: (i % 2 == 1).then(|| format!("A description of episode {i}.")),
            episode_number: None,
            thumb: None,
        }).collect();
        let view = LibraryView {
            series: vec![SeriesView {
                id: "show".into(),
                name: "Example".into(),
                entries: vec![EntryView {
                    id: "season".into(),
                    name: "Episodes".into(),
                    kind: EntryKind::Season,
                    items: cards,
                    ..Default::default()
                }],
                ..Default::default()
            }],
        };
        let mut ctx = Context::new();
        let mut actions = Vec::new();
        let mut times = Vec::new();
        for i in 0..60 {
            let events = [Event::PointerMoved(vec2(800.0, 330.0)), Event::Scroll(vec2(0.0, -93.0))];
            let start = Instant::now();
            ctx.begin_frame(vec2(1280.0, 800.0), 1.0, i as f64 / 60.0, &events);
            let area = ctx.screen;
            draw(&mut ctx, area, &shared, &view, &[], &mut ui, &mut actions);
            ctx.end_frame();
            if i >= 10 {
                times.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            assert!(actions.is_empty());
            assert!(matches!(ui.nav, Nav::Season { .. }));
        }
        times.sort_by(f64::total_cmp);
        eprintln!("10,000 episodes, UI median {:.4} ms, p95 {:.4} ms", times[24], times[47]);
        crate::player::shutdown(&shared);
    }

    #[test]
    fn sheets_render_without_actions() {
        let mut ctx = Context::new();
        for t in 0..8_i32 {
            ctx.begin_frame(vec2(1200.0, 800.0), 1.0, t as f64 / 60.0, &[]);
            let area = rect(0.0,0.0, 1200.0, 800.0);
            let mut actions = Vec::new();
            let mut add = AddSheet {
                folder: r"C:\Shows\Frieren\Season 2".to_string(),
                series: None,
                new_name: "Frieren".to_string(),
                kind: EntryKind::Season,
            };
            add_sheet(&mut ctx, area, &LibraryView::default(), &mut add, &mut actions);
            let mut name = "Frieren".to_string();
            rename_sheet(&mut ctx, area, "id".to_string(), &mut name, &mut actions);
            let mut state = LibraryUi::default();
            kind_sheet(&mut ctx, area, &None, &mut state, &mut actions);
            assert!(actions.is_empty());
            ctx.end_frame();
        }
    }
}




