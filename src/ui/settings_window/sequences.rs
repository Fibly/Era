use super::{SettingsRow, group};
use crate::sequence::{
    Command, Player,
    color::{Menu, Profile},
};
use crate::state::Shared;
use crate::ui::{dropdown, ellipsize};
use rust_glass::prelude::*;
use std::sync::{Arc, mpsc};

struct Loaded {
    profile: Profile,
    menu: Menu,
    error: Option<String>,
}

#[derive(Default)]
pub struct Sequences {
    loaded: Option<Loaded>,
    pending: Option<mpsc::Receiver<Option<Result<Loaded, String>>>>,
    error: Option<String>,
    initialized: bool,
}

impl Sequences {
    // Read the config and verify LUTs on a worker. Keep the last valid
    // transform until the proposed replacement has compiled successfully.
    fn load(&mut self, shared: &Arc<Shared>, profile: Option<Profile>) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let shared = shared.clone();
        std::thread::spawn(move || {
            let selected = profile.or_else(|| {
                rfd::FileDialog::new()
                    .set_title("Choose an OpenColorIO config")
                    .add_filter("OpenColorIO", &["ocio"])
                    .pick_file()
                    .map(|path| Profile {
                        path,
                        ..Default::default()
                    })
            });
            let result = selected.map(|mut profile| {
                let menu = profile.menu()?;
                let error = profile.processor().err();
                Ok(Loaded {
                    profile,
                    menu,
                    error,
                })
            });
            let _ = tx.send(result);
            shared.wake();
        });
    }

    pub fn sync(&mut self, shared: &Shared) {
        let Some(rx) = &self.pending else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.pending = None;
        match result {
            Some(Ok(loaded)) => {
                self.error = loaded.error.clone();
                if self.error.is_none()
                    && shared.settings.get().sequence.profile.as_ref() != Some(&loaded.profile)
                {
                    apply(shared, Some(loaded.profile.clone()));
                }
                self.loaded = Some(loaded);
            }
            Some(Err(error)) => self.error = Some(error),
            None => {}
        }
    }

    pub fn draw(&mut self, ui: &mut Ui, shared: &Arc<Shared>, open: Option<&mut bool>) {
        let settings = shared.settings.get().sequence;
        if !self.initialized {
            self.initialized = true;
            if settings.profile.is_some() {
                self.load(shared, settings.profile.clone());
            }
        }
        group(ui, "Playback", |ui| {
            if shared.sequence.multiframe() {
                SettingsRow::new("Image sequence").show(ui, |ui| {
                    if ui.add(Button::new("View selected image only").small()).clicked() {
                        Player::show_selected(shared);
                        if let Some(open) = open {
                            *open = false;
                        }
                    }
                });
                ui.separator();
            }
            let detected = shared.sequence.rate();
            SettingsRow::new("Frames per second").show(ui, |ui| {
                let mut fps = detected.as_ref().map_or(settings.fps, |rate| rate.fps) as f32;
                if ui
                    .add(
                        DragValue::new(&mut fps)
                            .range(1.0..=240.0)
                            .speed(0.1)
                            .decimals(3),
                    )
                    .changed()
                {
                    if shared.sequence.active() {
                        shared.sequence.set_rate(f64::from(fps));
                    } else {
                        shared.settings.update(|s| s.sequence.fps = f64::from(fps));
                        shared.bump_settings();
                    }
                }
            });
            if let Some(rate) = detected {
                let label = ellipsize(
                    ui.ctx,
                    &rate.origin,
                    &TextStyle::new(13.0),
                    ui.available_width() - 16.0,
                );
                ui.caption(&label);
            }
        });
        group(ui, "OpenColorIO", |ui| {
            let selected = self
                .loaded
                .as_ref()
                .map(|l| &l.profile)
                .or(settings.profile.as_ref());
            let label = selected
                .and_then(|s| s.path.file_name()?.to_str())
                .unwrap_or("No config selected");
            let label = ellipsize(
                ui.ctx,
                label,
                &TextStyle::new(ui.ctx.theme.body_size),
                198.0,
            );
            let can_reset = selected.is_some() || self.error.is_some();
            let mut choose = false;
            let mut reset = false;
            SettingsRow::new(&label).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_enabled(self.pending.is_none(), |ui| {
                        choose = ui.add(Button::new("Choose…").small()).clicked();
                    });
                    ui.add_enabled(can_reset, |ui| {
                        reset = ui.add(Button::new("Clear").small()).clicked();
                    });
                });
            });
            if reset {
                self.pending = None;
                self.loaded = None;
                self.error = None;
                apply(shared, None);
            } else if choose {
                self.load(shared, None);
            }
            if let Some(loaded) = &self.loaded {
                let menu = &loaded.menu;
                let mut profile = loaded.profile.clone();
                ui.separator();
                field(ui, "Input space", &mut profile.input, &menu.spaces);
                ui.separator();
                let previous = profile.display.clone();
                field(ui, "Display", &mut profile.display, &menu.displays);
                if let Some(index) = menu
                    .displays
                    .iter()
                    .position(|name| *name == profile.display)
                {
                    let options = &menu.views[index];
                    if previous != profile.display && !options.contains(&profile.view) {
                        profile.view = options[0].clone();
                    }
                    ui.separator();
                    field(ui, "View", &mut profile.view, options);
                }
                if profile != loaded.profile {
                    self.load(shared, Some(profile));
                }
            } else {
                ui.caption("Without a config, Era displays linear EXR as sRGB.");
            }
            if self.pending.is_some() {
                ui.caption("Reading color settings…");
            } else if let Some(error) = &self.error {
                ui.secondary("Could not apply this config. Check its path and LUTs.");
                let reason = ellipsize(
                    ui.ctx,
                    error,
                    &TextStyle::new(13.0),
                    ui.available_width() - 12.0,
                );
                ui.caption(&reason);
            }
        });
    }
}

fn apply(shared: &Shared, profile: Option<Profile>) {
    shared.settings.update(|s| s.sequence.profile = profile);
    shared.bump_settings();
    shared.sequence.send(Command::Refresh);
}

fn field(ui: &mut Ui, label: &str, current: &mut String, choices: &[String]) {
    SettingsRow::new(label).show(ui, |ui| {
        let selected = choices.iter().position(|s| s == current);
        let id = ui.make_id(("ocio", label));
        if let Some(i) = dropdown::select(ui, id, current, 285.0, choices, selected) {
            current.clone_from(&choices[i]);
        }
    });
}
