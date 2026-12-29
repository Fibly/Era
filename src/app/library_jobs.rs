//! Serialize user edits, filesystem work and view construction on demand.
//! The previous snapshot stays interactive while a slow directory is read.
use crate::{
    media_library::{CONTINUE_LIMIT, ItemCard, LibraryView, ProgressView},
    state::{Shared, ToastIcon},
    ui::library_page::LibraryUi,
};
use rust_glass::Context;
use std::{
    sync::{Arc, mpsc},
    thread::JoinHandle,
    time::Duration,
};

type Job = Box<dyn FnOnce(&Shared) + Send>;

struct Snapshot {
    version: (u64, u64),
    tree: Option<LibraryView>,
    cards: Vec<ItemCard>,
    progress: ProgressView,
}

#[derive(Default)]
pub(super) struct LibraryJobs {
    sender: Option<mpsc::Sender<Job>>,
    worker: Option<JoinHandle<()>>,
    pending: Option<mpsc::Receiver<Snapshot>>,
    seen: Option<(u64, u64)>,
    next_refresh: f64,
}

impl LibraryJobs {
    pub fn submit(
        &mut self,
        shared: &Arc<Shared>,
        work: impl FnOnce(&Shared) + Send + 'static,
    ) -> bool {
        if self.sender.is_none() {
            let (tx, rx) = mpsc::channel::<Job>();
            let shared = shared.clone();
            self.worker = std::thread::Builder::new()
                .name("era-library".into())
                .spawn(move || {
                    for task in rx {
                        task(&shared);
                        shared.wake();
                    }
                })
                .ok();
            self.sender = Some(tx);
        }
        if self
            .sender
            .as_ref()
            .is_some_and(|tx| tx.send(Box::new(work)).is_ok())
        {
            true
        } else {
            self.sender = None;
            shared.toast(ToastIcon::Warning, "Library worker is unavailable", None);
            false
        }
    }

    pub fn refresh(
        &mut self,
        shared: &Arc<Shared>,
        ctx: &mut Context,
        ui: &mut LibraryUi,
        view: &mut LibraryView,
        cards: &mut Vec<ItemCard>,
    ) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(update) => {
                    if let Some(tree) = update.tree {
                        *view = tree;
                    }
                    *cards = update.cards;
                    ui.progress = update.progress;
                    ui.loading = false;
                    self.seen = Some(update.version);
                    self.next_refresh = ctx.time + super::LIBRARY_REFRESH;
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if ctx.waker().is_none() {
                        ctx.request_repaint_after(Duration::from_millis(16));
                    }
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
            }
        }

        let version = (shared.library.version(), shared.library.progress_version());
        let tree_changed = self.seen.is_none_or(|old| old.0 != version.0);
        if !tree_changed {
            if self.seen == Some(version) {
                return;
            }
            if ctx.time < self.next_refresh {
                ctx.request_repaint_after(Duration::from_secs_f64(self.next_refresh - ctx.time));
                return;
            }
        }
        let (tx, rx) = mpsc::channel();
        if self.submit(shared, move |shared| {
            let library = &shared.library;
            let _ = tx.send(Snapshot {
                version,
                tree: tree_changed.then(|| library.view()),
                cards: library.continue_watching(CONTINUE_LIMIT),
                progress: library.progress_view(),
            });
        }) {
            self.pending = Some(rx);
            ui.loading = self.seen.is_none();
            if ctx.waker().is_none() {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }
    }
}

impl Drop for LibraryJobs {
    fn drop(&mut self) {
        // User edits already accepted by the app must finish before exit.
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_library::{EntryKind, SeriesTarget};
    use std::time::Instant;

    #[test]
    fn edits_run_in_order_while_refresh_keeps_the_previous_page_usable() {
        let dir = std::env::temp_dir().join(format!("era-browser-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Episode 1.mp4");
        std::fs::write(&file, b"fixture").unwrap();
        let path = file.to_string_lossy().into_owned();
        let folder = dir.to_string_lossy().into_owned();
        let shared = Arc::new(Shared::new(None));
        shared
            .library
            .add_folder(
                &SeriesTarget::New("Before".into()),
                EntryKind::Season,
                &folder,
            )
            .unwrap();
        let mut ctx = Context::new();
        let mut jobs = LibraryJobs::default();
        let mut ui = LibraryUi::default();
        let mut view = LibraryView::default();
        let mut cards = vec![];

        let refresh = |jobs: &mut LibraryJobs,
                       ctx: &mut Context,
                       ui: &mut LibraryUi,
                       view: &mut LibraryView,
                       cards: &mut Vec<ItemCard>| {
            let start = Instant::now();
            loop {
                jobs.refresh(&shared, ctx, ui, view, cards);
                if jobs.pending.is_none() {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        refresh(&mut jobs, &mut ctx, &mut ui, &mut view, &mut cards);
        let id = view.series[0].id.clone();
        assert!(cards.is_empty());
        assert_eq!(ui.progress.targets[&id], (path.clone(), 0.0, false));

        let (release, gate) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let copy = id.clone();
        assert!(jobs.submit(&shared, move |shared| {
            ready.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(10)).unwrap();
            shared.library.rename_series(&copy, "After");
        }));
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        shared.library.record_progress(&path, 32.0, 100.0);
        ctx.time += 3.0;
        for _ in 0..100 {
            jobs.refresh(&shared, &mut ctx, &mut ui, &mut view, &mut cards);
            assert_eq!(view.series[0].name, "Before");
        }
        assert!(jobs.pending.is_some());
        release.send(()).unwrap();
        refresh(&mut jobs, &mut ctx, &mut ui, &mut view, &mut cards);
        assert_eq!(view.series[0].name, "After");
        assert_eq!(cards[0].path, path);
        assert_eq!(ui.progress.targets[&id], (path, 32.0, true));
        assert!(jobs.submit(&shared, move |shared| shared.library.remove_series(&id)));
        drop(jobs);
        assert!(shared.library.view().series.is_empty());
        crate::player::shutdown(&shared);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
