use crate::{defaults, formats, ui::compact};
use rust_glass::{prelude::*, widgets::button::Button};
use std::{collections::BTreeSet, sync::mpsc};

type FileTypes = BTreeSet<&'static str>;

#[derive(Default)]
pub struct DefaultPlayer {
    category: usize,
    query: String,
    selected: FileTypes,
    assigned: FileTypes,
    checking: Option<mpsc::Receiver<FileTypes>>,
    focused: bool,
    message: Option<&'static str>,
}

fn matching(category: usize, query: &str) -> Vec<&'static str> {
    let search = query.trim().trim_start_matches('.').to_ascii_lowercase();
    let common = [
        formats::COMMON_VIDEO_EXTENSIONS,
        formats::COMMON_AUDIO_EXTENSIONS,
        formats::COMMON_IMAGE_EXTENSIONS,
    ];
    let mut types: Vec<_> = defaults::extensions()
        .filter(|ext| {
            if !search.is_empty() {
                return ext.contains(&search);
            }
            let image = formats::is_image_extension(ext);
            let audio = formats::is_audio_extension(ext) || *ext == "ogg";
            match category {
                0 => common.iter().any(|list| list.contains(ext)),
                1 => !audio && !image,
                2 => audio,
                _ => image,
            }
        })
        .collect();
    types.sort_by_cached_key(|ext| {
        common
            .iter()
            .flat_map(|list| list.iter())
            .position(|item| item == ext)
            .unwrap_or(usize::MAX)
    });
    types
}

impl DefaultPlayer {
    pub fn leave(&mut self) {
        self.focused = false;
    }

    fn refresh(&mut self, ctx: &Context) {
        if ctx.input.focused && !self.focused {
            let (tx, rx) = mpsc::channel();
            self.checking = Some(rx);
            let wake = ctx.waker();
            std::thread::spawn(move || {
                if tx.send(defaults::current_defaults()).is_ok()
                    && let Some(w) = wake
                {
                    w.wake();
                }
            });
        }
        self.focused = ctx.input.focused;
        if let Some(rx) = &self.checking {
            match rx.try_recv() {
                Ok(found) => {
                    self.selected.retain(|ext| !found.contains(ext));
                    self.assigned = found;
                    self.checking = None;
                    self.message = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.checking = None;
                    self.message = Some("Couldn’t check defaults. Reopen this pane to retry.");
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    pub(super) fn draw(&mut self, ui: &mut Ui) {
        self.refresh(ui.ctx);
        ui.spacing = 9.0;
        #[cfg(windows)]
        ui.label("Pick file types, then choose Era for each one in Windows.");
        #[cfg(target_os = "linux")]
        ui.label("Set Era as default for selected formats. Related extensions share a MIME type.");
        let width = ui.available_width();
        ui.add(
            TextEdit::new(&mut self.query)
                .search()
                .hint("Search all file types, e.g. .mkv")
                .width(width),
        );
        if compact::segmented(
            ui,
            &mut self.category,
            &["Popular", "Video", "Audio", "Images"],
        )
        .changed()
        {
            self.query.clear();
        }
        self.file_grid(ui);
        self.actions(ui);
    }

    fn file_grid(&mut self, ui: &mut Ui) {
        let id = Id::new(("formats", self.category, self.query.as_str()));
        let types = ui
            .ctx
            .try_get::<std::sync::Arc<Vec<&str>>>(id)
            .unwrap_or_else(|| {
                let matches = std::sync::Arc::new(matching(self.category, &self.query));
                ui.ctx.set(id, matches.clone());
                matches
            });
        let row_height = ui.ctx.theme.control_height;
        let gap = 8.0;
        let rows = ((ui.available_height() - 94.0) / (row_height + gap))
            .floor()
            .max(1.0);
        let height = rows * (row_height + gap) - gap;
        let area = ui.allocate(vec2(ui.available_width(), height + 16.0));
        let fill = super::card_fill(ui.surface);
        ui.painter().fill(area, 10.0, fill);
        // A new search starts at the top. Switching categories preserves each scroll position.
        ui.in_rect(id, area.shrink(8.0), |ui| {
            ui.spacing = gap;
            ScrollArea::new().height(height).show(ui, |ui| {
                if types.is_empty() {
                    ui.secondary("No matching file types. Try another extension.");
                }
                let tile = (ui.available_width() - 4.0 * gap) / 4.0;
                for row in types.chunks(4) {
                    ui.horizontal(|ui| {
                        ui.spacing = gap;
                        for &ext in row {
                            self.file_button(ui, ext, tile);
                        }
                    });
                }
            });
        });
    }

    fn file_button(&mut self, ui: &mut Ui, ext: &'static str, width: f32) {
        let assigned = self.assigned.contains(ext);
        let selected = self.selected.contains(ext);
        let label = if assigned {
            format!(".{ext} · Era")
        } else {
            format!(".{ext}")
        };
        let mut button = Button::new(&label)
            .width(width)
            .id(Id::new(("extension", ext)))
            .selected(selected);
        if selected {
            button = button.icon(Icon::Check);
        }
        if ui.add_enabled(!assigned, |ui| ui.add(button)).clicked() {
            if !self.selected.remove(ext) {
                self.selected.insert(ext);
            }
            self.message = None;
        }
    }

    fn actions(&mut self, ui: &mut Ui) {
        ui.separator();
        let count = self.selected.len();
        ui.horizontal(|ui| {
            ui.label(&format!("{count} selected"));
            ui.add_enabled(count > 0, |ui| {
                if ui.add(Button::new("Clear").plain()).clicked() {
                    self.selected.clear();
                    self.message = None;
                }
            });
            ui.spacing = 0.0;
            ui.horizontal_right(|ui| {
                ui.add_enabled(count > 0, |ui| {
                    let label = if cfg!(windows) { "Open Windows Settings" } else { "Set as default" };
                    if ui.prominent_button(label).clicked() {
                        self.message = Some(match defaults::open_settings(&self.selected) {
                            #[cfg(target_os = "linux")]
                            Ok(()) => {
                                self.focused = false;
                                "Checking new defaults…"
                            }
                            #[cfg(windows)]
                            Ok(()) => "In Default apps, find Era and confirm each file type.",
                            Err(error) => error,
                        });
                    }
                });
            });
        });
        if let Some(message) = self.message {
            ui.caption(message);
        } else if self.checking.is_some() {
            ui.caption("Checking defaults…");
        } else {
            ui.caption(&format!(
                "Era is the default for {} file types.",
                self.assigned.len()
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popular_first_and_search_across_categories() {
        assert_eq!(matching(0, "")[0], "mp4");
        assert_eq!(matching(2, "")[0], "mp3");
        assert!(matching(3, "").contains(&"png"));
        assert!(matching(2, " .MKV ").contains(&"mkv"));
        assert!(matching(0, ".heic").is_empty());
    }
}
