//! Numbered stills use the existing video inbox and transport. One decoder
//! per active sequence prefetches at most one frame and sleeps when paused.
pub mod color;
mod metadata;
use metadata::Rate;

use crate::state::{MediaKind, PlayerTime, Shared, ToastIcon, VideoFrame};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub fps: f64,
    pub profile: Option<color::Profile>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            fps: 24.0,
            profile: None,
        }
    }
}

pub enum Command {
    Toggle,
    Seek(f64),
    Relative(f64),
    Step(i64),
    Refresh,
}

struct Session {
    id: u64,
    count: usize,
    selected: PathBuf,
    tx: mpsc::Sender<Command>,
}

#[derive(Default)]
pub struct Player {
    // A new open invalidates any older scan, including a slow first EXR decode.
    request: AtomicU64,
    // Only a successfully presented sequence changes the last video fit.
    last_fit: AtomicU64,
    pub switching: Mutex<()>,
    current: Mutex<Option<Session>>,
    rate: Mutex<Option<Rate>>,
    pub show_controls: std::sync::atomic::AtomicBool,
}

impl Player {
    /// Hold the session lock only while publishing. A cancelled decoder must
    /// never overwrite a newly selected video's frame, timeline or play state.
    fn publish(&self, id: u64, update: impl FnOnce()) -> bool {
        let Ok(current) = self.current.lock() else {
            return false;
        };
        if current.as_ref().map(|session| session.id) != Some(id) {
            return false;
        }
        update();
        true
    }

    pub fn rate(&self) -> Option<Rate> {
        self.rate.lock().ok()?.clone()
    }

    pub fn set_rate(&self, fps: f64) {
        if let Ok(mut current) = self.rate.lock() {
            *current = Some(Rate {
                fps,
                origin: "This sequence".into(),
            });
        }
        self.send(Command::Refresh);
    }

    pub fn active(&self) -> bool {
        self.current.lock().is_ok_and(|session| session.is_some())
    }

    pub fn multiframe(&self) -> bool {
        self.current
            .lock()
            .is_ok_and(|current| current.as_ref().is_some_and(|session| session.count > 1))
    }

    pub fn last_fit(&self) -> u64 {
        self.last_fit.load(Ordering::Acquire)
    }

    pub fn generation(&self) -> u64 {
        self.request.load(Ordering::Acquire)
    }

    pub fn send(&self, command: Command) -> bool {
        self.current
            .lock()
            .is_ok_and(|session| session.as_ref().is_some_and(|s| s.tx.send(command).is_ok()))
    }

    pub fn stop(&self) {
        self.request.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut session) = self.current.lock() {
            *session = None;
            if let Ok(mut rate) = self.rate.lock() {
                *rate = None;
            }
        }
    }

    pub fn show_selected(shared: &Arc<Shared>) {
        let (selected, id) = {
            let Ok(current) = shared.sequence.current.lock() else { return };
            let Some(session) = current.as_ref() else { return };
            let id = shared.sequence.request.fetch_add(1, Ordering::AcqRel) + 1;
            (session.selected.clone(), id)
        };
        let shared = shared.clone();
        std::thread::spawn(move || open(&shared, &selected, vec![selected.clone()], id));
    }
}

/// Split only the final digit run. Numbers earlier in the stem identify the shot.
fn pattern(path: &Path) -> Option<(&str, u64, &str)> {
    let stem = path.file_stem()?.to_str()?;
    let end = stem.as_bytes().iter().rposition(u8::is_ascii_digit)? + 1;
    let start = stem[..end]
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .len();
    Some((&stem[..start], stem[start..end].parse().ok()?, &stem[end..]))
}

fn discover(path: &Path) -> Result<Vec<PathBuf>, String> {
    let Some((prefix, _, suffix)) = pattern(path) else {
        return Ok(vec![path.to_owned()]);
    };
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut frames = Vec::new();
    for entry in std::fs::read_dir(parent).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let file = entry.path();
        if let Some((other, n, tail)) = pattern(&file)
            && prefix == other
            && suffix == tail
            && file
                .extension()
                .zip(path.extension())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            && entry.file_type().is_ok_and(|ty| ty.is_file())
        {
            frames.push((n, file));
        }
    }
    frames.sort_unstable();
    if frames.is_empty() {
        return Err("No matching frames. Choose a numbered file.".into());
    }
    Ok(frames.into_iter().map(|(_, path)| path).collect())
}

/// Only local stills with frame numbers need directory enumeration.
/// Keep unnumbered EXR files on the color-managed path as well.
pub fn detect(shared: &Shared, path: &Path) -> Option<(u64, Vec<PathBuf>)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "exr" | "png" | "jpg" | "jpeg" | "tif" | "tiff" | "bmp" | "tga" | "webp")
        || (ext != "exr" && pattern(path).is_none())
        || !path.is_file()
    {
        return None;
    }
    let id = shared.sequence.request.fetch_add(1, Ordering::AcqRel) + 1;
    let frames = discover(path).unwrap_or_else(|_| vec![path.to_owned()]);
    Some((id, frames))
}

pub fn open(shared: &Arc<Shared>, path: &Path, frames: Vec<PathBuf>, id: u64) {
    let result = start(shared, path, frames, id);
    if let Err(error) = result
        && shared.sequence.request.load(Ordering::Acquire) == id
    {
        shared.toast(ToastIcon::Warning, "Could not open image", Some(error));
    }
}

fn processor(settings: &Settings) -> Result<Option<ocio::CpuProcessor>, String> {
    settings
        .profile
        .as_ref()
        .map(color::Profile::processor)
        .transpose()
        .map_err(|e| format!("Check Image Sequences → OpenColorIO. {e}"))
}

fn start(shared: &Arc<Shared>, path: &Path, paths: Vec<PathBuf>, id: u64) -> Result<(), String> {
    if shared.sequence.generation() != id {
        return Ok(());
    }
    let mut settings = shared.settings.get().sequence;
    let detected = metadata::detect(&paths[0]);
    if let Some(rate) = &detected {
        settings.fps = rate.fps;
    }
    let transform = processor(&settings)?;
    let first = color::decode(&paths[0], transform.as_ref())?;
    let switch = shared
        .sequence
        .switching
        .lock()
        .map_err(|_| "Cannot switch source")?;
    let (tx, rx) = mpsc::channel();
    {
        let mut current = shared
            .sequence
            .current
            .lock()
            .map_err(|_| "Sequence unavailable")?;
        if shared.sequence.request.load(Ordering::Acquire) != id {
            return Ok(());
        }
        *current = Some(Session {
            id,
            count: paths.len(),
            selected: path.to_owned(),
            tx,
        });
        if let Ok(mut rate) = shared.sequence.rate.lock() {
            *rate = detected;
        }
        shared.sequence.show_controls.store(true, Ordering::Release);
    }
    if let Ok(runtime) = shared.runtime.lock() {
        let _ = runtime.stop();
    }
    shared.slot.take();
    shared.preview.clear();
    shared.set_error(None);
    shared.library_open.store(false, Ordering::Release);
    if let Ok(mut subtitles) = shared.subtitles.lock() {
        *subtitles = Default::default();
    }
    if let Ok(mut kind) = shared.kind.lock() {
        *kind = MediaKind::Video;
    }
    if let Ok(mut fit) = shared.pending_fit.lock() {
        *fit = Some((first.width as f64, first.height as f64));
        shared.sequence.last_fit.store(id, Ordering::Release);
    }
    let count = paths.len();
    let playback = Playback {
        paths,
        index: 0,
        playing: count > 1,
        settings,
        transform,
    };
    playback.present(shared, first);
    shared.notify(
        if count > 1 {
            "Sequence loaded"
        } else {
            "Image loaded"
        },
        Some(if count > 1 {
            format!("{count} frames")
        } else {
            crate::library::file_name(&path.to_string_lossy())
        }),
    );
    let shared = shared.clone();
    let worker = shared.clone();
    std::thread::spawn(move || playback.run(&worker, id, rx));
    drop(switch);
    if count == 1 {
        crate::library::Playlist::update(&shared, &path.to_string_lossy(), id);
        shared.wake();
    } else if let Ok(mut playlist) = shared.playlist.lock()
        && shared.sequence.generation() == id
    {
        *playlist = Default::default();
    }
    Ok(())
}

struct Playback {
    paths: Vec<PathBuf>,
    index: usize,
    playing: bool,
    settings: Settings,
    transform: Option<ocio::CpuProcessor>,
}

impl Playback {
    fn fps(&self) -> f64 {
        self.settings.fps.clamp(1.0, 240.0)
    }

    fn present(&self, shared: &Shared, frame: VideoFrame) {
        if let Ok(mut source) = shared.source.lock() {
            *source = self.paths[self.index].to_string_lossy().into_owned();
        }
        self.publish_time(shared);
        shared.playing.store(self.playing, Ordering::Release);
        shared.video.push(frame, &|| shared.wake());
    }

    fn publish_time(&self, shared: &Shared) {
        if let Ok(mut time) = shared.time.lock() {
            *time = PlayerTime {
                position: self.index as f64 / self.fps(),
                duration: self.paths.len() as f64 / self.fps(),
            };
        }
    }

    fn change(&mut self, command: Command, shared: &Shared) -> Result<bool, String> {
        let last = self.paths.len() - 1;
        let previous = self.index;
        match command {
            Command::Toggle => {
                if !self.playing && self.index == last {
                    self.index = 0;
                }
                self.playing = !self.playing && last > 0;
            }
            Command::Seek(seconds) => {
                self.index = ((seconds * self.fps()).round() as usize).min(last)
            }
            Command::Relative(seconds) => {
                self.index = ((self.index as f64 + seconds * self.fps()).round() as usize).min(last)
            }
            Command::Step(delta) => {
                self.index = self.index.saturating_add_signed(delta as isize).min(last);
                self.playing = false;
            }
            Command::Refresh => {
                let mut settings = shared.settings.get().sequence;
                if let Some(rate) = shared.sequence.rate() {
                    settings.fps = rate.fps;
                }
                let changed = self.settings.profile != settings.profile;
                if changed {
                    self.transform = processor(&settings)?;
                }
                self.settings = settings;
                return Ok(changed);
            }
        }
        Ok(previous != self.index)
    }

    fn publish_state(&self, shared: &Shared, id: u64) -> bool {
        shared.sequence.publish(id, || {
            self.publish_time(shared);
            shared.playing.store(self.playing, Ordering::Release);
            shared.wake();
        })
    }

    fn run(mut self, shared: &Shared, id: u64, rx: mpsc::Receiver<Command>) {
        let mut tick = Instant::now();
        let mut redraw = false;
        let mut pending = None;
        let mut received = None;
        loop {
            // Apply queued steps in order, but only decode the final target.
            // A rate change or pause can keep the existing prefetch.
            let was_playing = self.playing;
            let mut changed = false;
            loop {
                let command = match received.take().map(Ok).unwrap_or_else(|| rx.try_recv()) {
                    Ok(command) => command,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                    Err(mpsc::TryRecvError::Empty) => break,
                };
                changed = true;
                let refresh = matches!(command, Command::Refresh);
                match self.change(command, shared) {
                    Ok(true) => {
                        redraw = true;
                        if refresh {
                            pending = None;
                        }
                    }
                    Ok(false) => {}
                    Err(error) => {
                        self.playing = false;
                        shared.toast(ToastIcon::Warning, "Color transform failed", Some(error));
                    }
                }
            }
            if self.playing && !redraw && self.index + 1 == self.paths.len()
                && !shared.looping.load(Ordering::Acquire)
            {
                self.playing = false;
                changed = true;
            }
            if changed {
                if redraw || !was_playing {
                    tick = Instant::now();
                }
                if !self.publish_state(shared, id) {
                    return;
                }
            }
            if !self.playing && !redraw {
                let Ok(command) = rx.recv() else { return };
                received = Some(command);
                continue;
            }
            let next = if redraw { self.index } else { (self.index + 1) % self.paths.len() };
            if !matches!(pending, Some((index, _)) if index == next) {
                drop(pending.take());
                let frame = color::decode_reusing(
                    &self.paths[next], self.transform.as_ref(), shared.video.take_pixels(),
                );
                pending = Some((next, frame));
            }
            let speed = shared.settings.get().playback_speed.clamp(0.25, 4.0);
            let interval = Duration::from_secs_f64(1.0 / (self.fps() * f64::from(speed)));
            let deadline = if redraw { tick } else { tick + interval };
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(command) => {
                    received = Some(command);
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            redraw = false;
            match pending.take().map(|(_, frame)| frame) {
                Some(Ok(frame)) => {
                    self.index = next;
                    if !shared.sequence.publish(id, || self.present(shared, frame)) {
                        break;
                    }
                    tick = advance_clock(deadline, Instant::now(), interval);
                }
                Some(Err(error)) => {
                    self.playing = false;
                    if !self.publish_state(shared, id) {
                        break;
                    }
                    shared.toast(
                        ToastIcon::Warning,
                        format!(
                            "Cannot decode {}",
                            self.paths[next]
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                        ),
                        Some(error),
                    );
                }
                None => break,
            }
        }
    }
}

// Small scheduler delays must not accumulate. After a long stall, give
// the next frame a full interval instead of racing through the backlog.
fn advance_clock(deadline: Instant, now: Instant, interval: Duration) -> Instant {
    if now.saturating_duration_since(deadline) >= interval {
        now
    } else {
        deadline
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_clock_absorbs_small_delays_and_resets_after_stalls() {
        let deadline = Instant::now();
        let interval = Duration::from_millis(40);
        assert_eq!(
            advance_clock(deadline, deadline + Duration::from_millis(2), interval),
            deadline
        );
        let late = deadline + interval * 3;
        assert_eq!(advance_clock(deadline, late, interval), late);
    }

    #[test]
    fn cancelled_session_cannot_publish() {
        let player = Player::default();
        let (tx, _rx) = mpsc::channel();
        *player.current.lock().unwrap() = Some(Session {
            id: 1,
            count: 2,
            selected: Default::default(),
            tx,
        });
        assert!(player.multiframe());
        player.stop();
        assert!(!player.publish(1, || panic!("stale frame")));
        assert!(!player.active());
    }

    #[test]
    fn transport_clamps_steps_and_restarts_at_the_end() {
        let shared = Shared::new(None);
        let mut playback = Playback {
            paths: vec!["one.png".into(), "two.png".into(), "three.png".into()],
            index: 0,
            playing: true,
            settings: Settings::default(),
            transform: None,
        };
        playback.change(Command::Step(5), &shared).unwrap();
        assert_eq!(playback.index, 2);
        assert!(!playback.playing);
        playback.change(Command::Toggle, &shared).unwrap();
        assert_eq!(playback.index, 0);
        assert!(playback.playing);
        playback.change(Command::Step(-1), &shared).unwrap();
        assert_eq!(playback.index, 0);
        assert!(!playback.playing);
        crate::player::shutdown(&shared);
    }

    #[test]
    fn queued_steps_decode_the_final_target() {
        let shared = Arc::new(Shared::new(None));
        let target = std::env::temp_dir().join(format!("era-target-{}.png", std::process::id()));
        image::RgbaImage::new(2, 2).save(&target).unwrap();
        let playback = Playback {
            paths: vec!["first.png".into(), "unused.png".into(), target.clone()],
            index: 0,
            playing: false,
            settings: Settings::default(),
            transform: None,
        };
        let (tx, rx) = mpsc::channel();
        for _ in 0..100 {
            tx.send(Command::Step(1)).unwrap();
            tx.send(Command::Step(-1)).unwrap();
        }
        tx.send(Command::Step(2)).unwrap();
        *shared.sequence.current.lock().unwrap() = Some(Session {
            id: 1,
            count: 3,
            selected: Default::default(),
            tx,
        });
        let worker = shared.clone();
        let thread = std::thread::spawn(move || playback.run(&worker, 1, rx));
        let start = Instant::now();
        while !matches!(shared.video.take(), Some(crate::state::VideoUpdate::Show(_))) {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
        shared.sequence.stop();
        thread.join().unwrap();
        assert_eq!(shared.current_source(), target.to_string_lossy());
        assert!(shared.toasts.lock().unwrap().is_empty());
        crate::player::shutdown(&shared);
        std::fs::remove_file(target).unwrap();
    }

    #[test]
    fn opening_a_middle_frame_can_return_to_that_exact_image() {
        let shared = Arc::new(Shared::new(None));
        let folder = std::env::temp_dir().join(format!("era-auto-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for n in [1, 2, 3] {
            image::RgbaImage::new(4, 4).save(folder.join(format!("shot.{n}.png"))).unwrap();
        }
        let selected = folder.join("shot.2.png");
        crate::player::open_source(&shared, selected.to_str().unwrap()).unwrap();
        assert!(shared.sequence.multiframe());
        Player::show_selected(&shared);
        let start = Instant::now();
        while shared.sequence.multiframe() || shared.current_source() != selected.to_string_lossy() {
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!shared.playing.load(Ordering::Acquire));
        crate::player::shutdown(&shared);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn numbered_frames_sort_numerically_and_skip_gaps() {
        let folder = std::env::temp_dir().join(format!("era-frames-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let names = [
            "shot2.10.left.EXR",
            "shot2.2.left.exr",
            "shot2.0020.left.exr",
            "shot3.1.left.exr",
            "shot2.1.right.exr",
            "shot2.1.left.png",
        ];
        for name in names {
            std::fs::write(folder.join(name), []).unwrap();
        }
        let frames = discover(&folder.join(names[1])).unwrap();
        assert_eq!(frames, [1, 0, 2].map(|i| folder.join(names[i])));
        for name in names {
            std::fs::remove_file(folder.join(name)).unwrap();
        }
        std::fs::remove_dir(folder).unwrap();
    }
}
