//! The Add source flow: pick Jellyfin or a custom HTTP stream, fill in the
//! provider form, and sign in / save. The sheet owns its modal state and
//! writes straight to the sources store, never keeping passwords around.

use crate::state::Shared;
use crate::ui::{compact, sheet};
use crate::sources::{
    StreamKind, headers_to_text, is_hls_url, normalize_server_url, parse_headers,
    title_from_url, validate_http_url,
};
use rust_glass::accessibility::Role;
use rust_glass::prelude::*;
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::mpsc;

/// What a modal form did this frame.
enum Outcome {
    Keep,
    Close,
    Back,
}

enum Mode {
    Picker,
    Custom { edit_id: Option<String>, form: CustomForm },
    Jellyfin { edit_id: Option<String>, form: JellyfinForm },
}

struct CustomForm {
    name: String,
    url: String,
    kind: StreamKind,
    user_agent: String,
    headers: String,
    error: Option<String>,
}

struct JellyfinForm {
    name: String,
    server_url: String,
    username: String,
    password: String,
    trust_self_signed: bool,
    error: Option<String>,
    pending: Option<PendingLogin>,
}

struct PendingLogin {
    existing_id: Option<String>,
    name: String,
    device_id: String,
    trust_self_signed: bool,
    receiver: mpsc::Receiver<Result<crate::jellyfin::LoginResult, String>>,
}

/// State that outlives a frame; reset each time the sheet opens.
#[derive(Default)]
pub struct SourceSheet {
    mode: Option<Mode>,
}

impl SourceSheet {
    pub fn begin_add(&mut self) {
        self.mode = Some(Mode::Picker);
    }

    pub fn begin_edit(&mut self, source: &crate::sources::Source) {
        let mode = match &source.kind {
            crate::sources::SourceKind::Custom(custom) => Mode::Custom {
                edit_id: Some(source.id.clone()),
                form: CustomForm {
                    name: source.name.clone(),
                    url: custom.url.clone(),
                    kind: custom.stream_kind,
                    user_agent: custom.user_agent.clone().unwrap_or_default(),
                    headers: headers_to_text(&custom.headers),
                    error: None,
                },
            },
            crate::sources::SourceKind::Jellyfin(jellyfin) => Mode::Jellyfin {
                edit_id: Some(source.id.clone()),
                form: JellyfinForm {
                    name: source.name.clone(),
                    server_url: jellyfin.server_url.clone(),
                    username: jellyfin.username.clone(),
                    password: String::new(),
                    trust_self_signed: jellyfin.trust_self_signed,
                    error: None,
                    pending: None,
                },
            },
        };
        self.mode = Some(mode);
    }

    pub fn is_open(&self) -> bool {
        self.mode.is_some()
    }

    pub fn close(&mut self) {
        self.mode = None;
    }

    fn poll_pending(&mut self, shared: &Shared) {
        let Some(Mode::Jellyfin { form, .. }) = self.mode.as_mut() else { return };
        let Some(pending) = form.pending.as_ref() else { return };
        let result = match pending.receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("The sign-in worker stopped unexpectedly.".to_string())
            }
        };
        let pending = form.pending.take().expect("pending just read");
        match result {
            Ok(login) => {
                let source = shared.sources.update_jellyfin(
                    pending.existing_id.as_deref(),
                    pending.name.clone(),
                    login.server_url.clone(),
                    login.server_name.clone(),
                    login.user_id.clone(),
                    login.username.clone(),
                    pending.device_id.clone(),
                    login.token.clone(),
                    pending.trust_self_signed,
                );
                shared.jellyfin.refresh(&source);
                let label = if pending.existing_id.is_some() {
                    "Jellyfin updated"
                } else {
                    "Jellyfin connected"
                };
                shared.notify(label, Some(login.server_name.clone()));
                self.mode = None;
            }
            Err(error) => {
                form.error = Some(error);
            }
        }
    }

    pub fn draw(&mut self, ctx: &mut Context, area: Rect, shared: &Arc<Shared>) {
        self.poll_pending(shared);
        let Some(mode) = self.mode.take() else { return };
        let (mode, outcome) = match mode {
            Mode::Picker => {
                let (outcome, picked) = draw_picker(ctx, area);
                match picked {
                    Some(Picker::Custom) => {
                        let form = CustomForm {
                            name: String::new(),
                            url: String::new(),
                            kind: StreamKind::Auto,
                            user_agent: String::new(),
                            headers: String::new(),
                            error: None,
                        };
                        (Mode::Custom { edit_id: None, form }, Outcome::Keep)
                    }
                    Some(Picker::Jellyfin) => {
                        let form = JellyfinForm {
                            name: String::new(),
                            server_url: String::new(),
                            username: String::new(),
                            password: String::new(),
                            trust_self_signed: false,
                            error: None,
                            pending: None,
                        };
                        (Mode::Jellyfin { edit_id: None, form }, Outcome::Keep)
                    }
                    None => (Mode::Picker, outcome),
                }
            }
            Mode::Custom { edit_id, mut form } => {
                let outcome = draw_custom(ctx, area, shared, &edit_id, &mut form);
                (Mode::Custom { edit_id, form }, outcome)
            }
            Mode::Jellyfin { edit_id, mut form } => {
                let outcome = draw_jellyfin(ctx, area, shared, &edit_id, &mut form);
                (Mode::Jellyfin { edit_id, form }, outcome)
            }
        };
        let outcome = match &mode {
            Mode::Jellyfin { form, .. } if form.pending.is_some() => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                Outcome::Keep
            }
            _ => outcome,
        };
        self.mode = match outcome {
            Outcome::Keep => Some(mode),
            Outcome::Close => None,
            Outcome::Back => Some(Mode::Picker),
        };
    }
}

#[derive(Clone, Copy)]
enum Picker {
    Jellyfin,
    Custom,
}

fn draw_picker(ctx: &mut Context, area: Rect) -> (Outcome, Option<Picker>) {
    let picked = RefCell::new(None);
    let dismissed = sheet::show(
        ctx,
        area,
        "source-picker",
        480.0,
        330.0,
        "Add source",
        |ui| {
            ui.secondary("Where should Era play from?");
            ui.space(12.0);
            if source_tile(
                ui,
                Id::new("source-picker.jellyfin"),
                Icon::Layers,
                "Jellyfin",
                "Connect to a Jellyfin server",
            ) {
                *picked.borrow_mut() = Some(Picker::Jellyfin);
            }
            ui.space(8.0);
            if source_tile(
                ui,
                Id::new("source-picker.custom"),
                Icon::Link,
                "Custom stream",
                "A direct video or HLS URL",
            ) {
                *picked.borrow_mut() = Some(Picker::Custom);
            }
        },
    );
    let picked = *picked.borrow();
    if picked.is_some() {
        (Outcome::Back, picked)
    } else if dismissed {
        (Outcome::Close, None)
    } else {
        (Outcome::Keep, None)
    }
}

fn source_tile(ui: &mut Ui, id: Id, icon: Icon, label: &str, caption: &str) -> bool {
    let r = ui.allocate_response(vec2(ui.available_width(), 68.0), Sense::Click);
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
    let caption_layout = ui.layout_text(caption, &TextStyle::new(11.5));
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

#[derive(Default)]
struct FormFlags {
    back: bool,
    cancel: bool,
    submit: bool,
}

fn form_footer(ui: &mut Ui, flags: &RefCell<FormFlags>, submit_label: &str) {
    ui.horizontal_right(|ui| {
        if ui.button("Back").clicked() {
            flags.borrow_mut().back = true;
        }
        ui.space(8.0);
        if ui.button("Cancel").clicked() {
            flags.borrow_mut().cancel = true;
        }
        ui.space(8.0);
        if ui.prominent_button(submit_label).clicked() {
            flags.borrow_mut().submit = true;
        }
    });
}

fn field_label(ui: &mut Ui, text: &str) {
    ui.caption(text);
}

fn draw_custom(
    ctx: &mut Context,
    area: Rect,
    shared: &Arc<Shared>,
    edit_id: &Option<String>,
    form: &mut CustomForm,
) -> Outcome {
    let flags = RefCell::new(FormFlags::default());
    let title = if edit_id.is_some() { "Edit stream" } else { "Custom stream" };
    let form_cell = RefCell::new(&mut *form);
    let dismissed = sheet::with_footer(
        ctx,
        area,
        "source-custom",
        520.0,
        520.0,
        title,
        |ui| {
            let form = &mut *form_cell.borrow_mut();
            let width = ui.available_width();
            field_label(ui, "NAME (OPTIONAL)");
            ui.add(TextEdit::new(&mut form.name).hint("Living room feed").width(width));
            ui.space(6.0);
            field_label(ui, "STREAM URL");
            ui.add(
                TextEdit::new(&mut form.url)
                    .hint("https://example.com/video.mp4 or playlist.m3u8")
                    .width(width),
            );
            ui.space(6.0);
            field_label(ui, "STREAM TYPE");
            let mut selected = match form.kind {
                StreamKind::Auto => 0,
                StreamKind::Hls => 1,
                StreamKind::Direct => 2,
            };
            let labels = ["Auto", "HLS", "Direct"];
            if compact::segmented(ui, &mut selected, &labels).changed() {
                form.kind = match selected {
                    1 => StreamKind::Hls,
                    2 => StreamKind::Direct,
                    _ => StreamKind::Auto,
                };
            }
            if form.kind == StreamKind::Auto && !form.url.trim().is_empty() {
                ui.secondary(if is_hls_url(form.url.trim()) {
                    "Detected as an HLS playlist."
                } else {
                    "Treated as a direct video stream."
                });
            }
            ui.space(6.0);
            field_label(ui, "USER AGENT (OPTIONAL)");
            ui.add(TextEdit::new(&mut form.user_agent).hint("Default player user agent").width(width));
            ui.space(6.0);
            field_label(ui, "HEADERS (ONE PER LINE, NAME: VALUE)");
            ui.add(
                TextEdit::new(&mut form.headers)
                    .hint("Authorization: Bearer …")
                    .rows(3)
                    .width(width),
            );
            if let Some(error) = &form.error {
                ui.space(6.0);
                ui.secondary(error);
            }
        },
        |ui| form_footer(ui, &flags, if edit_id.is_some() { "Save" } else { "Add stream" }),
    );
    let flags = flags.into_inner();
    if dismissed || flags.cancel {
        return Outcome::Close;
    }
    if flags.back {
        return Outcome::Back;
    }
    if !flags.submit {
        return Outcome::Keep;
    }
    let url = match validate_http_url(&form.url) {
        Ok(url) => url,
        Err(error) => {
            form.error = Some(error);
            return Outcome::Keep;
        }
    };
    let headers = match parse_headers(&form.headers) {
        Ok(headers) => headers,
        Err(error) => {
            form.error = Some(error);
            return Outcome::Keep;
        }
    };
    let user_agent = Some(form.user_agent.trim().to_string()).filter(|value| !value.is_empty());
    match edit_id {
        Some(id) => {
            if let Err(error) = shared.sources.update_custom(
                id,
                form.name.clone(),
                url,
                form.kind,
                user_agent,
                headers,
            ) {
                form.error = Some(error);
                return Outcome::Keep;
            }
            shared.notify("Stream updated", Some(title_from_url(&form.url)));
        }
        None => {
            let source = shared
                .sources
                .add_custom(form.name.clone(), url, form.kind, user_agent, headers);
            shared.notify("Stream added", Some(source.name.clone()));
        }
    }
    Outcome::Close
}

fn draw_jellyfin(
    ctx: &mut Context,
    area: Rect,
    shared: &Arc<Shared>,
    edit_id: &Option<String>,
    form: &mut JellyfinForm,
) -> Outcome {
    let flags = RefCell::new(FormFlags::default());
    let title = if edit_id.is_some() { "Edit Jellyfin server" } else { "Connect Jellyfin" };
    let pending_label = form.pending.is_some();
    let form_cell = RefCell::new(&mut *form);
    let dismissed = sheet::with_footer(
        ctx,
        area,
        "source-jellyfin",
        520.0,
        470.0,
        title,
        |ui| {
            let form = &mut *form_cell.borrow_mut();
            let width = ui.available_width();
            field_label(ui, "SERVER URL");
            ui.add(
                TextEdit::new(&mut form.server_url)
                    .hint("https://jellyfin.example.com")
                    .width(width),
            );
            ui.space(6.0);
            field_label(ui, "NAME (OPTIONAL)");
            ui.add(TextEdit::new(&mut form.name).hint("Home server").width(width));
            ui.space(6.0);
            field_label(ui, "USERNAME");
            ui.add(TextEdit::new(&mut form.username).hint("Jellyfin username").width(width));
            ui.space(6.0);
            field_label(ui, "PASSWORD");
            ui.add(
                TextEdit::new(&mut form.password)
                    .hint(if edit_id.is_some() {
                        "Leave empty to keep the current sign-in"
                    } else {
                        "Jellyfin password"
                    })
                    .password()
                    .width(width),
            );
            ui.secondary("Passwords are used once to sign in and are never stored.");
            ui.space(8.0);
            compact::toggle(ui, &mut form.trust_self_signed, "Trust self-signed certificate");
            if pending_label {
                ui.space(10.0);
                ui.secondary("Connecting to the server…");
            }
            if let Some(error) = &form.error {
                ui.space(8.0);
                ui.secondary(error);
            }
        },
        |ui| form_footer(ui, &flags, if edit_id.is_some() { "Save" } else { "Connect" }),
    );
    let flags = flags.into_inner();
    if dismissed || flags.cancel {
        return Outcome::Close;
    }
    if flags.back {
        return Outcome::Back;
    }
    if !flags.submit || pending_label {
        return Outcome::Keep;
    }
    let server_url = match normalize_server_url(&form.server_url) {
        Ok(url) => url,
        Err(error) => {
            form.error = Some(error);
            return Outcome::Keep;
        }
    };
    let existing = edit_id
        .as_deref()
        .and_then(|id| shared.sources.get(id))
        .and_then(|source| {
            source
                .jellyfin()
                .map(|jellyfin| (source.id.clone(), jellyfin.clone()))
        });
    let password = form.password.clone();
    if let Some((id, jellyfin)) = existing.clone()
        && password.is_empty()
    {
        if !jellyfin.has_token() {
            form.error = Some("Enter the password to sign in again.".to_string());
            return Outcome::Keep;
        }
        if server_url != jellyfin.server_url {
            form.error = Some("Enter the password after changing the server URL.".to_string());
            return Outcome::Keep;
        }
        shared.sources.update_jellyfin(
            Some(&id),
            form.name.clone(),
            server_url,
            jellyfin.server_name.clone(),
            jellyfin.user_id.clone(),
            if form.username.trim().is_empty() {
                jellyfin.username.clone()
            } else {
                form.username.trim().to_string()
            },
            jellyfin.device_id.clone(),
            jellyfin.token.expose().to_string(),
            form.trust_self_signed,
        );
        shared.notify("Jellyfin updated", None);
        return Outcome::Close;
    }
    if form.username.trim().is_empty() {
        form.error = Some("Enter your Jellyfin username.".to_string());
        return Outcome::Keep;
    }
    if password.is_empty() {
        form.error = Some("Enter your Jellyfin password.".to_string());
        return Outcome::Keep;
    }
    let device_id = existing
        .as_ref()
        .map(|(_, jellyfin)| jellyfin.device_id.clone())
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(crate::jellyfin::new_device_id);
    let username = form.username.trim().to_string();
    let trust = form.trust_self_signed;
    let (sender, receiver) = mpsc::channel();
    let url_for_worker = server_url.clone();
    let device_for_worker = device_id.clone();
    std::thread::spawn(move || {
        let result = crate::jellyfin::JellyfinClient::login(
            &url_for_worker,
            &username,
            &password,
            &device_for_worker,
            trust,
        )
        .map_err(|error| error.to_string());
        let _ = sender.send(result);
    });
    form.password.clear();
    form.error = None;
    form.pending = Some(PendingLogin {
        existing_id: edit_id.clone(),
        name: form.name.clone(),
        device_id,
        trust_self_signed: trust,
        receiver,
    });
    Outcome::Keep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_renders_and_reports_no_default_pick() {
        let mut ctx = Context::new();
        for t in 0..8_i32 {
            ctx.begin_frame(vec2(1200.0, 800.0), 1.0, t as f64 / 60.0, &[]);
            let (outcome, picked) = draw_picker(&mut ctx, rect(0.0, 0.0, 1200.0, 800.0));
            assert!(matches!(outcome, Outcome::Keep));
            assert!(picked.is_none());
            ctx.end_frame();
        }
    }
}

