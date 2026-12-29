use ffmpeg_next as ffmpeg;
use ffmpeg::{
    codec, format, media,
    software::scaling::{context::Context as Scaler, flag::Flags},
    util::frame::video::Video,
    Rational, Rescale,
};

/// Preview thumbnails are decoded this wide (height follows the video).
const PREVIEW_WIDTH: u32 = 320;
/// Frames decoded after a keyframe seek before settling for the latest one.
/// Seeks land on a keyframe, so reaching the requested time means decoding
/// the rest of its GOP; the cap only bounds pathological streams.
const MAX_FRAMES_AFTER_SEEK: usize = 512;
/// Cached thumbnails are bucketed to this many milliseconds (rounded to the
/// nearest bucket, so the preview stays within half a bucket of the point
/// a click would seek to).
const CACHE_BUCKET_MS: i64 = 250;
const CACHE_LIMIT: usize = 400;

#[derive(Clone)]
pub struct PreviewFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Decodes single frames from its own demuxer, independent of playback, so
/// hovering the scrubber never disturbs the playing stream.
pub struct Thumbnailer {
    input: format::context::Input,
    stream_index: usize,
    time_base: Rational,
    start_micros: i64,
    duration_micros: Option<i64>,
    /// Width extracted frames are scaled to; height follows the video.
    preview_width: u32,
    decoder: ffmpeg::decoder::Video,
    scaler: Option<(Scaler, (format::Pixel, u32, u32))>,
    cache: std::collections::HashMap<i64, PreviewFrame>,
}

// The swscale context has no thread affinity; every use goes through the
// state's mutex, so moving the whole decoder between threads is sound.
unsafe impl Send for Thumbnailer {}

impl Thumbnailer {
    pub fn open(source: &str) -> Result<Self, String> {
        media_playback_engine::init_ffmpeg().map_err(|error| error.to_string())?;
        let input = format::input(source).map_err(|error| format!("open failed: {error}"))?;
        let (stream_index, time_base, parameters) = {
            let stream = input
                .streams()
                .best(media::Type::Video)
                .ok_or("the file has no video stream")?;
            (stream.index(), stream.time_base(), stream.parameters())
        };
        let decoder = codec::context::Context::from_parameters(parameters)
            .and_then(|context| context.decoder().video())
            .map_err(|error| format!("decoder failed: {error}"))?;
        let start_micros = unsafe { (*input.as_ptr()).start_time }.max(0);
        let duration_micros = match input.duration() {
            duration if duration > 0 => Some(duration),
            _ => None,
        };
        Ok(Self {
            input,
            stream_index,
            time_base,
            start_micros,
            duration_micros,
            preview_width: PREVIEW_WIDTH,
            decoder,
            scaler: None,
            cache: std::collections::HashMap::new(),
        })
    }

    /// Extracts at a different width; library thumbnails use a wider one so
    /// blown-up hero art stays crisp.
    pub fn with_width(mut self, width: u32) -> Self {
        self.preview_width = width.max(2);
        self
    }

    /// The container duration in seconds, when known.
    pub fn duration(&self) -> f64 {
        self.duration_micros
            .map(|micros| micros as f64 / 1_000_000.0)
            .unwrap_or(0.0)
    }

    /// The frame at (or just after) `seconds`.
    ///
    /// The seek lands on the keyframe at or before the target and decoding
    /// continues until the frame's pts reaches it, matching how a click seek
    /// plays out, so the preview shows the frame the seek will land on.
    pub fn frame_at(&mut self, seconds: f64) -> Result<PreviewFrame, String> {
        let bucket = ((seconds.max(0.0) * 1000.0) as i64 + CACHE_BUCKET_MS / 2)
            / CACHE_BUCKET_MS;
        if let Some(frame) = self.cache.get(&bucket) {
            return Ok(frame.clone());
        }
        let frame = self.decode_at(bucket as f64 * CACHE_BUCKET_MS as f64 / 1000.0)?;
        if self.cache.len() >= CACHE_LIMIT {
            self.cache.clear();
        }
        self.cache.insert(bucket, frame.clone());
        Ok(frame)
    }

    fn decode_at(&mut self, seconds: f64) -> Result<PreviewFrame, String> {
        let target_micros = (seconds.max(0.0) * 1_000_000.0) as i64;
        // The engine treats scrubber seconds as absolute container
        // timestamps (clamped to the stream start), so the preview must use
        // the same convention or it would show a different moment than the
        // click lands on for containers with a nonzero start time.
        let seek_to = target_micros.max(self.start_micros);
        self.input
            .seek(seek_to, ..seek_to)
            .map_err(|error| format!("seek failed: {error}"))?;
        self.decoder.flush();
        let target_pts = seek_to.rescale(Rational::new(1, 1_000_000), self.time_base);

        let mut decoded = Video::empty();
        let mut have_frame = false;
        let mut count = 0;
        'read: for (stream, packet) in self.input.packets() {
            if stream.index() != self.stream_index {
                continue;
            }
            if self.decoder.send_packet(&packet).is_err() {
                continue;
            }
            while self.decoder.receive_frame(&mut decoded).is_ok() {
                have_frame = true;
                count += 1;
                let pts = decoded.pts().unwrap_or(i64::MAX);
                if pts >= target_pts || count >= MAX_FRAMES_AFTER_SEEK {
                    break 'read;
                }
            }
        }
        if !have_frame {
            return Err("no frame could be decoded".to_string());
        }
        self.scale(&decoded)
    }

    fn scale(&mut self, frame: &Video) -> Result<PreviewFrame, String> {
        // swscale aborts the process on pixel formats without a descriptor;
        // skip those frames instead of crashing the player.
        if frame.format().descriptor().is_none() || frame.width() == 0 || frame.height() == 0 {
            return Err("the frame's pixel format cannot be scaled".to_string());
        }
        let key = (frame.format(), frame.width(), frame.height());
        let out_width = (self.preview_width.min(frame.width().max(2))) & !1;
        let out_height = ((out_width as u64 * frame.height() as u64 / frame.width().max(1) as u64) as u32).max(2) & !1;
        if self.scaler.as_ref().map(|(_, cached)| *cached != key).unwrap_or(true) {
            let scaler = Scaler::get(
                frame.format(),
                frame.width(),
                frame.height(),
                format::Pixel::RGBA,
                out_width,
                out_height,
                Flags::FAST_BILINEAR,
            )
            .map_err(|error| format!("scaler failed: {error}"))?;
            self.scaler = Some((scaler, key));
        }
        let (scaler, _) = self.scaler.as_mut().ok_or("scaler unavailable")?;
        let mut out = Video::empty();
        scaler
            .run(frame, &mut out)
            .map_err(|error| format!("scale failed: {error}"))?;

        let stride = out.stride(0);
        let row = out_width as usize * 4;
        let data = out.data(0);
        let mut rgba = Vec::with_capacity(row * out_height as usize);
        for y in 0..out_height as usize {
            rgba.extend_from_slice(&data[y * stride..y * stride + row]);
        }
        Ok(PreviewFrame {
            rgba,
            width: out_width,
            height: out_height,
        })
    }
}
