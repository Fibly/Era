//! A window of actual output frames. No capture device or analysis thread.
use media_playback_engine::audio::OutputMonitor;
use std::f32::consts::TAU;

const N: usize = 2048;
pub const BANDS: usize = 30;

pub struct Spectrum {
    samples: Vec<[f32; 2]>,
    window: Vec<f32>,
    scratch: Vec<[f32; 2]>,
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
            levels: [0.0; BANDS],
        }
    }
}

impl Spectrum {
    pub fn update(&mut self, monitor: &mut OutputMonitor, reduced_motion: bool) {
        // Keep the latest window even after a slow UI frame.
        for _ in 0..4 {
            let count = monitor.read(&mut self.scratch);
            if count == 0 {
                break;
            }
            self.samples.rotate_left(count);
            self.samples[N - count..].copy_from_slice(&self.scratch[..count]);
            if count < N {
                break;
            }
        }
        let targets = self.analyze(monitor.sample_rate());
        for (level, target) in self.levels.iter_mut().zip(targets) {
            let gain = if reduced_motion {
                0.32
            } else if target > *level {
                0.72
            } else {
                0.22
            };
            *level += (target - *level) * gain;
        }
    }

    fn analyze(&mut self, rate: u32) -> [f32; BANDS] {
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
            // Logarithmic amplitude, with a floor at -66 dB.
            let db = 10.0 * (energy * 4.0 / (N * N) as f32).max(1e-9).log10();
            *level = ((db + 66.0) / 60.0).clamp(0.0, 1.0);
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
        assert_eq!(spectrum.analyze(48000), [0.0; BANDS]);
        for (hz, expected) in [(94.0, 2), (1000.0, 13), (8000.0, 25)] {
            for (i, sample) in spectrum.samples.iter_mut().enumerate() {
                let v = 0.2 * (TAU * hz * i as f32 / 48000.0).sin();
                *sample = [v, -v];
            }
            let bands = spectrum.analyze(48000);
            let peak = (0..BANDS)
                .max_by(|&a, &b| bands[a].total_cmp(&bands[b]))
                .unwrap();
            assert!(
                peak.abs_diff(expected) <= 1 && bands[peak] > 0.7,
                "{bands:?}"
            );
        }
    }
}
