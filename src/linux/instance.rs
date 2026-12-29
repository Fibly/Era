//! One datagram per launch, in a private directory. A file lock serializes
//! startup and distinguishes a crashed listener from an active instance.
use crate::{formats, player, state::Shared};
use std::{
    fs::{self, File},
    io,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::UnixDatagram,
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub enum Launch {
    Forwarded,
    Start(Option<Listener>),
}

pub struct Listener {
    socket: UnixDatagram,
    path: PathBuf,
    _lock: File,
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub fn launch(source: &str) -> Launch {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("moonshift-era"))
        .or_else(|| crate::data_dir().map(|p| p.join("run")));
    dir.and_then(|dir| claim(&dir, source).ok())
        .unwrap_or(Launch::Start(None))
}

fn claim(dir: &Path, source: &str) -> io::Result<Launch> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    if fs::symlink_metadata(dir)?.permissions().mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))?;
    let path = dir.join("open.sock");
    for _ in 0..20 {
        match lock.try_lock() {
            Ok(()) => {
                if path.exists() {
                    fs::remove_file(&path)?;
                }
                let socket = UnixDatagram::bind(&path)?;
                return Ok(Launch::Start(Some(Listener {
                    socket,
                    path,
                    _lock: lock,
                })));
            }
            Err(fs::TryLockError::WouldBlock) => {
                let client = UnixDatagram::unbound()?;
                client.set_nonblocking(true)?;
                if client.send_to(source.as_bytes(), &path).is_ok() {
                    return Ok(Launch::Forwarded);
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

pub struct Watcher {
    closing: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    wake: UnixDatagram,
}

impl Watcher {
    pub fn start(listener: Listener, shared: &Arc<Shared>) -> Self {
        let shared = Arc::downgrade(shared);
        let closing = Arc::new(AtomicBool::new(false));
        let stop = closing.clone();
        let wake = UnixDatagram::unbound().expect("create shutdown socket");
        wake.connect(&listener.path)
            .expect("connect shutdown socket");
        let thread = thread::spawn(move || {
            let mut bytes = [0; 8192];
            while let Ok(n) = listener.socket.recv(&mut bytes) {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let Some(shared) = shared.upgrade() else {
                    break;
                };
                let Ok(path) = std::str::from_utf8(&bytes[..n]) else {
                    continue;
                };
                shared.show_request.store(true, Ordering::Release);
                shared.wake();
                if Path::new(path).is_absolute()
                    && Path::new(path).is_file()
                    && formats::is_media_file(Path::new(path))
                {
                    let path = path.to_owned();
                    thread::spawn(move || {
                        if let Err(e) = player::open_source(&shared, &path) {
                            shared.set_error(Some(e));
                        }
                    });
                }
            }
        });
        Self {
            closing,
            thread,
            wake,
        }
    }
    pub fn stop(self) {
        self.closing.store(true, Ordering::Release);
        let _ = self.wake.send(&[]);
        let _ = self.thread.join();
    }
}

#[test]
fn forwards_paths_and_recovers_after_shutdown() {
    let dir = std::env::temp_dir().join(format!("era-instance-{}", std::process::id()));
    let Launch::Start(Some(first)) = claim(&dir, "").unwrap() else {
        panic!()
    };
    let path = "/tmp/An Episode 世界.mkv";
    assert!(matches!(claim(&dir, path).unwrap(), Launch::Forwarded));
    let mut buf = [0; 256];
    first
        .socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let n = first.socket.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], path.as_bytes());
    drop(first);
    assert!(matches!(claim(&dir, "").unwrap(), Launch::Start(Some(_))));
    fs::remove_dir_all(dir).unwrap();
}
