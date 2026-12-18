//! Route a second launch to the running player. The event belongs to the
//! visible session, so a replacement player can start during GPU cleanup.
use crate::{data_dir, player, state::Shared};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use windows::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0},
    System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject},
};

const EVENT: &str = "Local\\EraOpenMedia";
const REQUEST: &str = "era-open-request.txt";

fn claim(name: &str) -> windows::core::Result<(OwnedHandle, bool)> {
    let name = windows::core::HSTRING::from(name);
    // Take ownership of the one handle returned by CreateEventW. Opening
    // the same named event a second time would keep it alive after close.
    unsafe {
        let event = CreateEventW(None, false, false, &name)?;
        let primary = GetLastError() != ERROR_ALREADY_EXISTS;
        Ok((OwnedHandle::from_raw_handle(event.0), primary))
    }
}

pub enum Launch {
    Forwarded,
    Start(Option<OwnedHandle>),
}

pub fn launch(source: &str) -> Launch {
    let Ok((event, primary)) = claim(EVENT) else {
        return Launch::Start(None);
    };
    if primary {
        return Launch::Start(Some(event));
    }
    if let Some(dir) = data_dir()
        && std::fs::create_dir_all(&dir).is_ok()
        && std::fs::write(dir.join(REQUEST), source).is_ok()
        && unsafe { SetEvent(HANDLE(event.as_raw_handle())) }.is_ok()
    {
        return Launch::Forwarded;
    }
    Launch::Start(None)
}

pub struct Watcher {
    event: Arc<OwnedHandle>,
    closing: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Watcher {
    pub fn start(event: OwnedHandle, shared: &Arc<Shared>) -> Self {
        let shared = Arc::downgrade(shared);
        Self::listen(event, move || {
            // Never hold up the event listener on a slow folder or codec.
            let Some(shared) = shared.upgrade() else {
                return;
            };
            thread::spawn(move || {
                let Some(path) =
                    data_dir().and_then(|dir| std::fs::read_to_string(dir.join(REQUEST)).ok())
                else {
                    return;
                };
                let path = path.trim();
                if path.is_empty() {
                    shared.show_request.store(true, Ordering::Release);
                    shared.wake();
                } else {
                    let _ = player::open_source(&shared, path);
                }
            });
        })
    }

    fn listen(event: OwnedHandle, on_request: impl Fn() + Send + 'static) -> Self {
        let event = Arc::new(event);
        let closing = Arc::new(AtomicBool::new(false));
        let handle = event.clone();
        let stop = closing.clone();
        let thread = thread::spawn(move || {
            while unsafe { WaitForSingleObject(HANDLE(handle.as_raw_handle()), INFINITE) }
                == WAIT_OBJECT_0
            {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                on_request();
            }
        });
        Self {
            event,
            closing,
            thread,
        }
    }

    pub fn stop(self) {
        self.closing.store(true, Ordering::Release);
        if unsafe { SetEvent(HANDLE(self.event.as_raw_handle())) }.is_ok() {
            let _ = self.thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_releases_the_name_without_forwarding_a_phantom_open() {
        let name = format!("Local\\EraTest-{}", std::process::id());
        let (event, primary) = claim(&name).unwrap();
        assert!(primary);
        let (tx, rx) = std::sync::mpsc::channel();
        let watcher = Watcher::listen(event, move || tx.send(()).unwrap());
        let (other, primary) = claim(&name).unwrap();
        assert!(!primary);
        unsafe { SetEvent(HANDLE(other.as_raw_handle())) }.unwrap();
        drop(other);
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        watcher.stop();
        assert!(rx.try_recv().is_err());
        assert!(claim(&name).unwrap().1);
    }
}
