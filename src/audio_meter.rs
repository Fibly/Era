//! A window of actual output frames. No capture device or analysis thread.
use media_playback_engine::audio::OutputMonitor;
use std::f32::consts::TAU;

const N: usize = 2048;
pub const BANDS: usize = 30;

pub struct Spectrum {
    samples: Vec<[f32; 2]>,
    window: Vec<f32>,
    scratch: Vec<[f32; 2]>,
    reference_db: f32,
    last_tick: Option<f64>,
    last_audio: f64,
    pub levels: [f32; BANDS],
}

impl Default for Spectrum {
    fn default() -> Self {
        Self {
            samples: vec![[0.0; 2]; N],
            window: (0..N)
                .map(|i| 0.5 - 0.5 * (TAU * i as f32 / N as f32).cos())
                .collect(),
            scratch: vec![[0.0; 2]; N],
            reference_db: -42.0,
            last_tick: None,
            last_audio: 0.0,
            levels: [0.0; BANDS],
        }
    }
}

impl Spectrum {
    pub fn update(&mut self, monitor: &mut OutputMonitor, reduced_motion: bool, now: f64) {
        let elapsed = self
            .last_tick
            .map_or(1.0 / 60.0, |last| (now - last).max(0.0) as f32);
        let mut received = false;
        // Keep only the newest window, even if the UI missed several ticks.
        for _ in 0..4 {
            let count = monitor.read(&mut self.scratch);
            if count == 0 {
                break;
            }
            received = true;
            self.samples.rotate_left(count);
            self.samples[N - count..].copy_from_slice(&self.scratch[..count]);
            if count < N {
                break;
            }
        }
        let targets = if received {
            self.last_audio = now;
            self.analyze(monitor.sample_rate(), elapsed)
        } else if now - self.last_audio < 0.05 {
            // A paint between device callbacks should not create a false trough.
            return;
        } else {
            self.samples.fill([0.0; 2]);
            [0.0; BANDS]
        };
        self.last_tick = Some(now);
        self.smooth(targets, elapsed, reduced_motion);
    }

    fn smooth(&mut self, targets: [f32; BANDS], elapsed: f32, reduced: bool) {
        // Timed envelopes keep the same response across display refresh rates.
        let attack = 1.0 - (-elapsed / if reduced { 0.22 } else { 0.009 }).exp();
        let release = 1.0 - (-elapsed / if reduced { 0.28 } else { 0.085 }).exp();
        for (level, target) in self.levels.iter_mut().zip(targets) {
            *level += (target - *level) * if target > *level { attack } else { release };
            if *level < 0.001 {
                *level = 0.0;
            }
        }
    }

    fn analyze(&mut self, rate: u32, elapsed: f32) -> [f32; BANDS] {
        let mut bands = [0.0_f32; BANDS];
        if rate == 0 {
            return bands;
        }
        // One complex FFT packs left and right. Summing mirrored bin
        // energies cancels cross terms, preserving even out-of-phase stereo.
        for (i, &[left, right]) in self.samples.iter().enumerate() {
            let j = i.reverse_bits() >> (usize::BITS - N.ilog2());
            self.scratch[j] = [left * self.window[i], right * self.window[i]];
        }
        for stage in 1..=N.ilog2() {
            let size = 1 << stage;
            let (sin, cos) = (-TAU / size as f32).sin_cos();
            for block in self.scratch.chunks_exact_mut(size) {
                let (low, high) = block.split_at_mut(size / 2);
                let (mut re, mut im) = (1.0, 0.0);
                for (a, b) in low.iter_mut().zip(high) {
                    let x = re * b[0] - im * b[1];
                    let y = im * b[0] + re * b[1];
                    *b = [a[0] - x, a[1] - y];
                    *a = [a[0] + x, a[1] + y];
                    (re, im) = (re * cos - im * sin, im * cos + re * sin);
                }
            }
        }
        let power = |[x, y]: [f32; 2]| x * x + y * y;
        let mut bin = 1;
        let ceiling = 18000.0_f32.min(rate as f32 * 0.5);
        for (i, level) in bands.iter_mut().enumerate() {
            let f = (i + 1) as f32 / BANDS as f32;
            let upper = 120.0 * ((1.0 + ceiling / 120.0).powf(f) - 1.0);
            let end = (upper * N as f32 / rate as f32).ceil() as usize;
            let mut energy = 0.0;
            // Reserve a bin for each low band when FFT resolution is
            // coarser than the logarithmic spacing.
            let end = end.max(bin + 1).min(N / 2);
            while bin < end {
                energy += power(self.scratch[bin]) + power(self.scratch[N - bin]);
                bin += 1;
            }
            *level = 10.0 * (energy * 4.0 / (N * N) as f32).max(1e-9).log10();
        }
        // The monitor is post-volume. Follow the loudest band with a slow
        // 10 dB/s recovery, preserving relative levels across the spectrum.
        // Limit the gain so silence and background noise stay at rest.
        let peak = bands.iter().copied().fold(-42.0_f32, f32::max);
        self.reference_db = peak.max(self.reference_db - 10.0 * elapsed);
        for band in &mut bands {
            let normalized = ((*band - self.reference_db + 36.0) / 38.0).clamp(0.0, 1.0);
            *band = normalized * normalized;
        }
        bands
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_and_opposite_phase_stereo_are_distinct() {
        let mut spectrum = Spectrum::default();
        assert_eq!(spectrum.analyze(48000, 0.02), [0.0; BANDS]);
        for (hz, expected) in [(94.0, 2), (1000.0, 13), (8000.0, 25)] {
            for (i, sample) in spectrum.samples.iter_mut().enumerate() {
                let v = 0.2 * (TAU * hz * i as f32 / 48000.0).sin();
                *sample = [v, -v];
            }
            let bands = spectrum.analyze(48000, 0.02);
            let peak = (0..BANDS)
                .max_by(|&a, &b| bands[a].total_cmp(&bands[b]))
                .unwrap();
            assert!(
                peak.abs_diff(expected) <= 1 && bands[peak] > 0.7,
                "{bands:?}"
            );
        }
    }

    #[test]
    fn quiet_notes_register_but_noise_does_not() {
        let mut s = Spectrum::default();
        for (i, sample) in s.samples.iter_mut().enumerate() {
            *sample = [0.01 * (TAU * 440.0 * i as f32 / 48000.0).sin(); 2];
        }
        let levels = s.analyze(48000, 0.02);
        assert!(levels.iter().any(|&v| v > 0.75));
        s.samples.fill([0.00001; 2]);
        assert_eq!(s.analyze(48000, 0.02), [0.0; BANDS]);
    }

    #[test]
    fn short_hit_attacks_fast_and_decays_by_elapsed_time() {
        let mut s = Spectrum::default();
        s.smooth([1.0; BANDS], 1.0 / 60.0, false);
        assert!(s.levels[0] > 0.8);
        let mut slower = Spectrum::default();
        slower.smooth([1.0; BANDS], 1.0 / 60.0, true);
        assert!(slower.levels[0] < 0.1);
        slower.levels = s.levels;
        for _ in 0..12 {
            s.smooth([0.0; BANDS], 1.0 / 60.0, false);
        }
        slower.smooth([0.0; BANDS], 0.2, false);
        assert!((slower.levels[0] - s.levels[0]).abs() < 0.0001);
        assert!(s.levels[0] < 0.1);
    }
}
