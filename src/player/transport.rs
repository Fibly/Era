//! Keep synchronous Photon commands off the window thread. One worker per
//! active player waits on a bounded wake channel. A drag or key repeat can
//! replace pending work even while another operation holds the engine lock.
use super::{Command, EngineRuntime, Shared};
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, SyncSender},
};

#[derive(Debug)]
pub enum Action {
    Toggle,
    Seek(f64, Arc<AtomicBool>),
    Relative(i64),
    Step(i64),
    Mute(bool),
    Volume(f32),
    Speed(f32),
}

impl Action {
    fn sequence(&self) -> Option<Command> {
        Some(match self {
            Self::Toggle => Command::Toggle,
            Self::Seek(seconds, _) => Command::Seek(*seconds),
            Self::Relative(us) => Command::Relative(*us as f64 / 1_000_000.0),
            Self::Step(n) => Command::Step(*n),
            _ => return None,
        })
    }

    fn run(&self, shared: &Shared, runtime: &EngineRuntime) -> Result<(), String> {
        match *self {
            Self::Toggle => super::toggle(shared, runtime),
            Self::Relative(us) => super::seek_relative(shared, runtime, us, None),
            Self::Step(n) => super::seek_relative(shared, runtime, 0, Some(n)),
            Self::Seek(seconds, _) => {
                super::seek(shared, runtime, seconds)?;
                if let Ok(mut time) = shared.time.lock() {
                    time.position = seconds;
                }
                Ok(())
            }
            Self::Mute(muted) => runtime.set_muted(muted).map_err(|err| err.to_string()),
            Self::Volume(level) => runtime.set_volume(level).map_err(|err| err.to_string()),
            Self::Speed(speed) => runtime
                .set_playback_rate(speed)
                .map_err(|err| err.to_string()),
        }
    }
}

// Completion also releases a pending thumb when its request was superseded,
// rejected, or made obsolete by a source change.
impl Drop for Action {
    fn drop(&mut self) {
        if let Self::Seek(_, done) = self {
            done.store(true, Ordering::Release);
        }
    }
}

#[derive(Default)]
pub struct Transport(Mutex<Queue>);

#[derive(Default)]
struct Queue {
    pending: VecDeque<Action>,
    generation: u64,
    wake: Option<SyncSender<()>>,
    closed: bool,
}

impl Queue {
    fn enqueue(&mut self, generation: u64, action: Action) -> bool {
        if self.generation != generation {
            self.pending.clear();
            self.generation = generation;
        }
        // Do not cross a toggle, a change of direction (end clamping matters)
        // or a different kind of command.
        match (self.pending.back_mut(), &action) {
            (Some(Action::Seek(..)), Action::Seek(..))
            | (Some(Action::Volume(_)), Action::Volume(_))
            | (Some(Action::Mute(_)), Action::Mute(_))
            | (Some(Action::Speed(_)), Action::Speed(_)) => {
                self.pending.pop_back();
            }
            (Some(Action::Relative(a)), Action::Relative(b))
            | (Some(Action::Step(a)), Action::Step(b))
                if a.signum() == b.signum() =>
            {
                *a = a.saturating_add(*b);
                return true;
            }
            _ => {}
        }
        if self.pending.len() >= 64 {
            return false;
        }
        self.pending.push_back(action);
        true
    }
}

impl Transport {
    pub fn close(&self) {
        if let Ok(mut queue) = self.0.lock() {
            queue.closed = true;
            queue.pending.clear();
            queue.wake.take();
        }
    }
}

pub fn submit(shared: &Arc<Shared>, action: Action) -> bool {
    let generation = shared.sequence.generation();
    // The image sequence already has its own nonblocking command queue.
    if action
        .sequence()
        .is_some_and(|command| shared.sequence.send(command))
    {
        return true;
    }
    let Ok(mut queue) = shared.transport.0.lock() else {
        return false;
    };
    if queue.closed || generation != shared.sequence.generation() {
        return false;
    }
    if queue.wake.is_none() {
        let (tx, rx) = mpsc::sync_channel(1);
        let weak = Arc::downgrade(shared);
        if std::thread::Builder::new()
            .name("era-transport".into())
            .spawn(move || worker(weak, rx))
            .is_err()
        {
            return false;
        }
        queue.wake = Some(tx);
    }
    if !queue.enqueue(generation, action) {
        return false;
    }
    // A full channel already has a wake pending.
    if let Some(wake) = &queue.wake
        && let Err(mpsc::TrySendError::Disconnected(())) = wake.try_send(())
    {
        queue.pending.clear();
        queue.wake = None;
        return false;
    }
    true
}

fn worker(weak: Weak<Shared>, rx: mpsc::Receiver<()>) {
    while rx.recv().is_ok() {
        let Some(shared) = weak.upgrade() else { return };
        loop {
            // Take the command only when the engine is ready. Never wait for
            // the engine while holding the lock used by the window thread.
            let Ok(runtime) = shared.runtime.lock() else {
                return;
            };
            let action = {
                let Ok(mut queue) = shared.transport.0.lock() else {
                    return;
                };
                if queue.generation != shared.sequence.generation() {
                    queue.pending.clear();
                }
                let Some(action) = queue.pending.pop_front() else {
                    break;
                };
                action
            };
            let result = action.run(&shared, &runtime);
            drop(runtime);
            drop(action);
            if let Err(error) = result
                && !shared.current_source().is_empty()
            {
                shared.set_error(Some(error));
            }
            shared.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn coalescing_preserves_order_direction_and_source() {
        let mut queue = Queue::default();
        for _ in 0..1000 {
            assert!(queue.enqueue(1, Action::Relative(5_000_000)));
        }
        for action in [
            Action::Relative(-1),
            Action::Toggle,
            Action::Step(-1),
            Action::Step(-2),
        ] {
            assert!(queue.enqueue(1, action));
        }
        assert!(matches!(
            queue.pending.make_contiguous(),
            [
                Action::Relative(5_000_000_000),
                Action::Relative(-1),
                Action::Toggle,
                Action::Step(-3)
            ]
        ));
        assert!(queue.enqueue(2, Action::Toggle));
        assert_eq!(queue.pending.len(), 1);
        for _ in 1..64 {
            assert!(queue.enqueue(2, Action::Toggle));
        }
        let done = Arc::new(AtomicBool::new(false));
        assert!(!queue.enqueue(2, Action::Seek(2.0, done.clone())));
        assert!(done.load(Ordering::Acquire));
    }

    #[test]
    fn blocked_engine_does_not_block_input_or_apply_stale_work() {
        let shared = Arc::new(Shared::new(None));
        let lock = shared.runtime.lock().unwrap();
        let sender = shared.clone();
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let old = Arc::new(AtomicBool::new(false));
            let latest = Arc::new(AtomicBool::new(false));
            assert!(submit(&sender, Action::Seek(1.0, old.clone())));
            assert!(submit(&sender, Action::Seek(2.0, latest.clone())));
            for i in 0..1000 {
                assert!(submit(&sender, Action::Volume(i as f32 / 1000.0)));
            }
            tx.send((old, latest)).unwrap();
        });
        let (old, latest) = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        thread.join().unwrap();
        assert!(old.load(Ordering::Acquire));
        assert!(!latest.load(Ordering::Acquire));
        assert_eq!(shared.transport.0.lock().unwrap().pending.len(), 2);
        shared.sequence.stop();
        drop(lock);
        let start = Instant::now();
        while !latest.load(Ordering::Acquire) {
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::yield_now();
        }
        assert_eq!(shared.time.lock().unwrap().position, 0.0);
        assert!(shared.error.lock().unwrap().is_none());
        crate::player::shutdown(&shared);
        assert!(!submit(&shared, Action::Toggle));
    }
}

#[cfg(test)]
mod playback_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "Requires ERA_BENCH_VIDEO and FFmpeg"]
    fn seek_burst_selects_last_target_and_preserves_pause_order() {
        let file = std::env::var("ERA_BENCH_VIDEO").unwrap();
        let shared = Arc::new(Shared::new(None));
        crate::player::open_source(&shared, &file).unwrap();
        let start = Instant::now();
        while shared.runtime.lock().unwrap().media_info().is_none() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        let runtime = shared.runtime.lock().unwrap();
        assert_eq!(
            runtime.playback_state(),
            crate::player::PlaybackState::Playing
        );
        assert!(submit(&shared, Action::Toggle));
        let mut done = Vec::new();
        for n in 1..=100 {
            let flag = Arc::new(AtomicBool::new(false));
            assert!(submit(&shared, Action::Seek(n as f64 * 0.01, flag.clone())));
            done.push(flag);
        }
        assert!(done[..99].iter().all(|f| f.load(Ordering::Acquire)));
        assert!(!done[99].load(Ordering::Acquire));
        drop(runtime);
        while !done[99].load(Ordering::Acquire) {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(2));
        }
        let runtime = shared.runtime.lock().unwrap();
        assert_eq!(
            runtime.playback_state(),
            crate::player::PlaybackState::Paused
        );
        assert!((runtime.position().as_micros() - 1_000_000).abs() < 100_000);
        assert_eq!(shared.time.lock().unwrap().position, 1.0);
        drop(runtime);
        crate::player::shutdown(&shared);
    }
}
