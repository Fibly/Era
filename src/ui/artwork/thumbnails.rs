//! Local and Jellyfin artwork share a bounded decoder. Only the UI owns
//! image handles. No file access, decompression or waiting in a draw call.
use rust_glass::{Waker, prelude::*};
use std::{
    collections::{HashMap, HashSet},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::Duration,
};

const MAX_PENDING: usize = 4;
const UPLOADS_PER_FRAME: usize = 2;
const KEEP_SECONDS: f64 = 20.0;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;

struct Texture {
    id: ImageId,
    width: u32,
    height: u32,
    last_used: f64,
}

type Request = (String, Option<Waker>);
type ResultImage = (String, Option<image::RgbaImage>);

struct Decoder {
    requests: SyncSender<Request>,
    results: Receiver<ResultImage>,
}

impl Decoder {
    fn start() -> Option<Self> {
        let (requests, rx) = mpsc::sync_channel::<Request>(MAX_PENDING);
        let (tx, results) = mpsc::sync_channel(MAX_PENDING);
        std::thread::Builder::new()
            .name("era-artwork".into())
            .spawn(move || {
                for (path, waker) in rx {
                    let image = decode(&path);
                    if tx.send((path, image)).is_err() {
                        break;
                    }
                    if let Some(waker) = waker {
                        waker.wake();
                    }
                }
            })
            .ok()?;
        Some(Self { requests, results })
    }
}

fn decode(path: &str) -> Option<image::RgbaImage> {
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    match image.width().max(image.height()) {
        _ if image.width() == 0 || image.height() == 0 => None,
        0..=2048 => Some(image.into_rgba8()),
        _ => Some(image.thumbnail(2048, 2048).into_rgba8()),
    }
}

#[derive(Default)]
pub(crate) struct Thumbnails {
    images: HashMap<String, Texture>,
    failed: HashMap<String, f64>,
    pending: HashSet<String>,
    decoder: Option<Decoder>,
}

impl Thumbnails {
    pub(crate) fn thumbnail(
        &mut self,
        ctx: &mut Context,
        path: Option<&str>,
    ) -> Option<(ImageId, u32, u32)> {
        let path = path?;
        if let Some(texture) = self.images.get_mut(path) {
            texture.last_used = ctx.time;
            return Some((texture.id, texture.width, texture.height));
        }
        if self.pending.len() == MAX_PENDING
            || self.pending.contains(path)
            || self.failed.contains_key(path)
        {
            return None;
        }
        if self.decoder.is_none() {
            self.decoder = Decoder::start();
        }
        if let Some(decoder) = &self.decoder
            && decoder
                .requests
                .try_send((path.to_owned(), ctx.waker()))
                .is_ok()
        {
            self.pending.insert(path.to_owned());
        } else {
            self.failed.insert(path.to_owned(), ctx.time);
        }
        None
    }

    pub(crate) fn begin_frame(&mut self, ctx: &mut Context) {
        self.failed
            .retain(|_, time| ctx.time - *time < KEEP_SECONDS);
        let Some(decoder) = &self.decoder else { return };
        for _ in 0..UPLOADS_PER_FRAME {
            match decoder.results.try_recv() {
                Ok((path, image)) => {
                    self.pending.remove(&path);
                    if let Some(image) = image {
                        let (width, height) = image.dimensions();
                        let id = ctx.add_image(width, height, image.into_raw());
                        self.images.insert(
                            path,
                            Texture {
                                id,
                                width,
                                height,
                                last_used: ctx.time,
                            },
                        );
                    } else {
                        // A download or thumbnail extraction may still be in progress.
                        self.failed.insert(path, ctx.time);
                    }
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.decoder = None;
                    self.pending.clear();
                    return;
                }
            }
        }
        // Several worker wakeups can be combined into one frame.
        if !self.pending.is_empty() {
            ctx.request_repaint();
        }
    }

    pub(crate) fn end_frame(&mut self, ctx: &mut Context) {
        if !self.pending.is_empty() && ctx.waker().is_none() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        let mut pixels = 0;
        self.images.retain(|_, texture| {
            if ctx.time - texture.last_used > KEEP_SECONDS {
                ctx.remove_image(texture.id);
                return false;
            }
            pixels += u64::from(texture.width) * u64::from(texture.height);
            true
        });
        // Keep visible artwork even if a very large window exceeds the budget.
        if pixels > MAX_PIXELS {
            let mut stale: Vec<_> = self
                .images
                .iter()
                .filter(|(_, texture)| texture.last_used != ctx.time)
                .map(|(path, texture)| (texture.last_used, path.clone()))
                .collect();
            stale.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            for (_, path) in stale {
                if pixels <= MAX_PIXELS {
                    break;
                }
                if let Some(texture) = self.images.remove(&path) {
                    pixels -= u64::from(texture.width) * u64::from(texture.height);
                    ctx.remove_image(texture.id);
                }
            }
        }
    }

    pub(crate) fn clear(&mut self, ctx: &mut Context) {
        if self.decoder.is_some() || !self.images.is_empty() || !self.failed.is_empty() {
            for (_, texture) in self.images.drain() {
                ctx.remove_image(texture.id);
            }
            *self = Self::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_bounded_deduplicated_and_uploaded_in_batches() {
        let mut ctx = Context::new();
        let (requests, jobs) = mpsc::sync_channel(MAX_PENDING);
        let (done, results) = mpsc::sync_channel(MAX_PENDING);
        let mut cache = Thumbnails {
            decoder: Some(Decoder { requests, results }),
            ..Default::default()
        };
        // No worker consumes requests while the UI tries hundreds of cards.
        for i in 0..100 {
            let path = i.to_string();
            assert!(cache.thumbnail(&mut ctx, Some(&path)).is_none());
            assert!(cache.thumbnail(&mut ctx, Some(&path)).is_none());
        }
        assert_eq!(cache.pending.len(), MAX_PENDING);
        for i in 0..MAX_PENDING {
            let (path, _) = jobs.try_recv().unwrap();
            assert_eq!(path, i.to_string());
            let image = (i > 0).then(|| image::RgbaImage::new(3, 2));
            done.try_send((path, image)).unwrap();
        }
        cache.begin_frame(&mut ctx);
        assert_eq!(cache.pending.len(), MAX_PENDING - UPLOADS_PER_FRAME);
        assert!(cache.failed.contains_key("0"));
        let (_, width, height) = cache.thumbnail(&mut ctx, Some("1")).unwrap();
        assert_eq!((width, height), (3, 2));
        cache.begin_frame(&mut ctx);
        assert!(cache.pending.is_empty());
        assert!(cache.thumbnail(&mut ctx, Some("0")).is_none());
        assert!(jobs.try_recv().is_err());
        ctx.time += KEEP_SECONDS + 1.0;
        cache.begin_frame(&mut ctx);
        cache.end_frame(&mut ctx);
        assert!(cache.images.is_empty());
        assert!(cache.thumbnail(&mut ctx, Some("0")).is_none());
        assert_eq!(jobs.try_recv().unwrap().0, "0");
        cache.clear(&mut ctx);
        assert!(cache.pending.is_empty());
    }

    #[test]
    fn background_decoder_handles_missing_and_valid_files() {
        let path = std::env::temp_dir().join(format!("era-thumbnail-{}.png", std::process::id()));
        let decoder = Decoder::start().unwrap();
        let image = image::RgbaImage::from_pixel(13, 7, image::Rgba([35, 72, 4, 255]));
        image.save(&path).unwrap();
        let name = path.to_string_lossy().into_owned();
        decoder.requests.send((name.clone(), None)).unwrap();
        let (key, result) = decoder
            .results
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(key, name);
        assert_eq!(result.unwrap(), image);
        decoder.requests.send((name, None)).unwrap();
        assert!(
            decoder
                .results
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .1
                .is_none()
        );
    }
}
