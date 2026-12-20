//! The dot-matrix audio visualizer shown while an audio track plays.
use crate::audio_meter::Spectrum;
use crate::state::Shared;
use rust_glass::prelude::*;
use std::{sync::Arc, time::Duration};

const WIDTH: f32 = 560.0;
const DOT: f32 = 4.0;
const SPAN: f32 = 26.0;

const IDLE: [f32; crate::audio_meter::BANDS] = [0.0; crate::audio_meter::BANDS];

#[derive(Default)]
pub struct Visualizer {
    spectrum: Option<Box<Spectrum>>,
    next_tick: f64,
}

impl Visualizer {
    /// Samples the engine's output monitor while an audio track plays.
    pub fn sync(
        &mut self,
        ctx: &mut Context,
        shared: &Arc<Shared>,
        audio: bool,
        playing: bool,
    ) {
        let active = audio && playing;
        if !active {
            if let Ok(mut monitor) = shared.monitor.lock() {
                monitor.enable(false);
            }
            self.spectrum = None;
            return;
        }
        let Ok(mut monitor) = shared.monitor.lock() else {
            return;
        };
        if monitor.sample_rate() == 0 {
            return;
        }
        if self.spectrum.is_none() {
            monitor.enable(true);
            self.spectrum = Some(Box::default());
            self.next_tick = ctx.time;
        }
        if ctx.time >= self.next_tick {
            self.spectrum
                .as_mut()
                .unwrap()
                .update(&mut monitor, ctx.theme.reduce_motion, ctx.time);
            self.next_tick = ctx.time
                + if ctx.theme.reduce_motion {
                    0.1
                } else {
                    1.0 / 60.0
                };
        }
        ctx.request_repaint_after(Duration::from_secs_f64(self.next_tick - ctx.time));
    }

    pub fn draw(&self, ctx: &mut Context, area: Rect) {
        let layer = ctx.layer(Id::new("visualizer"), Order::Content);
        let levels = self
            .spectrum
            .as_ref()
            .map(|spectrum| spectrum.levels)
            .unwrap_or(IDLE);
        let count = levels.len() as f32;
        let span = WIDTH.min(area.width() * 0.6);
        let step = (span - DOT) / (count - 1.0).max(1.0);
        let total = DOT + step * (count - 1.0);
        let start_x = area.center().x - total * 0.5;
        let cy = area.center().y;
        let mut painter = ctx.painter(layer, Rect::EVERYTHING);
        for (index, level) in levels.iter().enumerate() {
            let h = DOT + level * SPAN;
            let x = start_x + step * index as f32;
            let r = Rect::from_center_size(vec2(x + DOT * 0.5, cy), vec2(DOT, h));
            painter.fill(r, Corner::Circular(DOT), Color::gray(0.92).alpha(0.9));
        }
    }
}
