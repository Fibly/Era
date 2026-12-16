//! Default audio endpoint peak metering for the dot-matrix audio visualizer.

use crate::state::{MediaKind, Shared};
use media_playback_engine::engine::PlaybackState;
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::{
    Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator},
    Media::Audio::Endpoints::IAudioMeterInformation,
    System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED},
};

/// How many dots the visualizer renders.
const BAR_COUNT: usize = 24;

/// The visualizer rests at these levels while nothing plays.
const IDLE_BARS: [f32; BAR_COUNT] = [0.0; BAR_COUNT];

/// Deltas below this are invisible at bar size; skipping them avoids waking
/// the UI every tick with identical payloads.
const LEVEL_EPSILON: f32 = 0.004;

const TICK: Duration = Duration::from_millis(50);

/// Starts the level meter thread. Levels are published only while an audio
/// track is playing; one idle frame settles the bars when playback stops.
pub fn start_monitor(shared: Arc<Shared>) {
    let _ = std::thread::Builder::new()
        .name("era-audio-levels".to_string())
        .spawn(move || run(&shared));
}

fn run(shared: &Shared) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let mut meter: Option<IAudioMeterInformation> = None;
    let mut level = 0.0_f32;
    let mut tick = 0.0_f32;
    let mut last_bars: Option<[f32; BAR_COUNT]> = None;
    let mut idle_settled = false;

    loop {
        let active = shared.current_kind() == MediaKind::Audio && is_playing(shared);
        if !active && level < 0.01 {
            // Fully idle: drop the endpoint meter and sleep until either an
            // audio track opens or playback starts again.
            meter = None;
            if !idle_settled {
                if let Ok(mut bars) = shared.levels.lock() {
                    *bars = IDLE_BARS;
                }
                shared.wake();
                idle_settled = true;
            }
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        idle_settled = false;

        if meter.is_none() {
            meter = init_meter();
        }
        let peak = meter
            .as_ref()
            .and_then(|meter| unsafe { meter.GetPeakValue() }.ok())
            .unwrap_or(0.0);
        let target = if active { peak } else { 0.0 };
        // Fast fall, slow rise keeps the waveform lively but smooth.
        level = target.max(level * 0.86);
        // Raw peaks are perceptually tiny (speech sits around 0.02);
        // compress and boost so the waveform visibly dances.
        let boost = level.clamp(0.0, 1.0).powf(0.45) * 1.35;
        // A tiny hash gives each dot its own noise per tick.
        let noise = |seed: f32| {
            let value = (seed * 12.989_8).sin() * 43758.545_3;
            value - value.floor()
        };
        // Spectrum shaping: left dots carry the low end (loud, slow) and the
        // right dots carry the highs (quiet, fast), so the row reads as an
        // equalizer instead of one wave repeating across the dots.
        let bars: [f32; BAR_COUNT] = std::array::from_fn(|index| {
            let position = index as f32 / (BAR_COUNT - 1) as f32;
            let weight = 1.0 - 0.72 * position;
            let speed = 0.55 + 2.1 * position * position;
            let phase = index as f32 * 2.399_963;
            let wobble = (tick * speed + phase).sin().abs();
            let jitter = noise(index as f32 + tick * 0.37) * 0.25;
            (boost * weight * (0.55 + 0.45 * wobble + jitter)).clamp(0.05, 1.0)
        });
        tick += 1.0;
        if bars_changed(last_bars, bars) {
            if let Ok(mut slot) = shared.levels.lock() {
                *slot = bars;
            }
            shared.wake();
            last_bars = Some(bars);
        }
        std::thread::sleep(TICK);
    }
}

fn is_playing(shared: &Shared) -> bool {
    let Ok(runtime) = shared.runtime.try_lock() else {
        return false;
    };
    runtime.playback_state() == PlaybackState::Playing
}

fn init_meter() -> Option<IAudioMeterInformation> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .ok()?;
        device.Activate(CLSCTX_ALL, None).ok()
    }
}

fn bars_changed(previous: Option<[f32; BAR_COUNT]>, bars: [f32; BAR_COUNT]) -> bool {
    match previous {
        None => true,
        Some(previous) => previous
            .iter()
            .zip(&bars)
            .any(|(old, new)| (old - new).abs() > LEVEL_EPSILON),
    }
}
