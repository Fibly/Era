//! Window long lists without losing their scroll extent, tab order or
//! accessibility nodes. Local episode rows can have two different heights.
use rust_glass::prelude::*;
use std::sync::Arc;

struct Layout {
    revision: u64,
    gap: f32,
    ids: Vec<Id>,
    offsets: Vec<f32>,
}

impl Layout {
    fn new(
        scope: Id,
        revision: u64,
        count: usize,
        gap: f32,
        height: impl Fn(usize) -> f32,
    ) -> Self {
        let mut offsets = Vec::with_capacity(count + 1);
        offsets.push(0.0);
        let ids = (0..count)
            .map(|i| {
                offsets.push(offsets[i] + height(i) + gap);
                scope.with(i)
            })
            .collect();
        Self {
            revision,
            gap,
            ids,
            offsets,
        }
    }

    fn reserve(&self, ui: &mut Ui, from: usize, to: usize) {
        if from < to {
            let extent = self.offsets[to] - self.offsets[from] - ui.spacing;
            ui.allocate(vec2(ui.available_width(), extent));
        }
    }
}

/// Each visible row allocates its own widget with the supplied stable ID.
/// Skipped rows still take keyboard focus. Draw a focused row even when
/// clipped so the scroll area can reveal it and the user can activate it.
pub(super) fn show(
    ui: &mut Ui,
    scope: Id,
    revision: u64,
    count: usize,
    extra_gap: f32,
    height: impl Fn(usize) -> f32,
    mut draw: impl FnMut(&mut Ui, usize, Id),
) {
    let key = scope.with("rows");
    let gap = ui.spacing + extra_gap;
    let layout = ui
        .ctx
        .try_get::<Arc<Layout>>(key)
        .filter(|rows| rows.ids.len() == count && rows.revision == revision && rows.gap == gap)
        .unwrap_or_else(|| {
            let rows = Arc::new(Layout::new(scope, revision, count, gap, height));
            ui.ctx.set(key, rows.clone());
            rows
        });

    let top = ui.next_pos().y;
    let clip = ui.clip.expand(1.0);
    let first = layout.offsets[1..].partition_point(|end| top + end < clip.min.y);
    let last = layout.offsets[..count].partition_point(|start| top + start <= clip.max.y);
    // A pointer release can target the previous frame's hit list.
    let hits = scope.with("visible");
    let previous = if ui.ctx.input.released || ui.ctx.input.secondary_clicked {
        ui.ctx.try_get::<(usize, usize)>(hits).unwrap_or_default()
    } else {
        (0, 0)
    };
    ui.ctx.set(hits, (first, last));
    let (first, last) = if ui.ctx.accessibility() {
        (0, count)
    } else {
        (first, last.max(first))
    };
    let mut draw_one = |ui: &mut Ui, index: usize| {
        draw(ui, index, layout.ids[index]);
        ui.space(extra_gap);
    };
    let skip = |ui: &mut Ui, from: usize, to: usize, draw_one: &mut dyn FnMut(&mut Ui, usize)| {
        let mut start = from;
        for index in from..to {
            let id = layout.ids[index];
            if ui.ctx.shows_focus(id) || (previous.0..previous.1).contains(&index) {
                layout.reserve(ui, start, index);
                draw_one(ui, index);
                start = index + 1;
            } else if ui.enabled {
                ui.ctx.focusable(id);
            }
        }
        layout.reserve(ui, start, to);
    };
    skip(ui, 0, first, &mut draw_one);
    for i in first..last {
        draw_one(ui, i);
    }
    skip(ui, last, count, &mut draw_one);
}

pub(super) fn episodes(
    ui: &mut Ui,
    scope: Id,
    revision: u64,
    count: usize,
    height: impl Fn(usize) -> f32,
    mut draw: impl FnMut(&mut Ui, usize, Response),
) {
    show(ui, scope, revision, count, 6.0, &height, |ui, i, id| {
        let rect = ui.allocate(vec2(ui.available_width(), height(i)));
        let response = ui.interact(id, rect, Sense::Click);
        draw(ui, i, response);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::input::{Event, Key};

    #[test]
    fn a_changed_row_height_invalidates_offsets_even_if_the_count_is_unchanged() {
        let mut ctx = Context::new();
        let scope = Id::new("changing season");
        for revision in 0..=2 {
            ctx.begin_frame(vec2(640.0, 100.0), 1.0, revision as f64 / 60.0, &[]);
            let layer = ctx.layer(scope, Order::Background);
            let clip = ctx.screen;
            let area = clip.translate(vec2(0.0, -5000.0));
            let mut ui = Ui::new(&mut ctx, layer, scope, area);
            ui.clip = clip;
            ui.spacing = 4.0;
            let mut rows = vec![];
            let count = if revision == 2 { 0 } else { 1000 };
            let height = if revision == 0 { 90.0 } else { 115.0 };
            episodes(
                &mut ui,
                scope,
                revision,
                count,
                |_| height,
                |_, i, response| rows.push((i, response.rect.min.y)),
            );
            if count == 0 {
                assert!(rows.is_empty());
            } else {
                let expected = if revision == 0 { 50 } else { 40 };
                assert!(rows.contains(&(expected, 0.0)), "{rows:?}");
                assert!(rows.len() <= 3);
                assert_eq!(ui.used().height(), count as f32 * (height + 10.0) - 4.0);
            }
            ctx.end_frame();
        }
    }

    #[test]
    fn clipped_rows_preserve_variable_height_focus_and_accessibility() {
        let mut ctx = Context::new();
        let scope = Id::new("season");
        let mut clicked = None;
        for frame in 0..6 {
            let events = match frame {
                1..=3 => vec![Event::Key(Key::Tab)],
                4 => vec![Event::Key(Key::Enter)],
                _ => vec![],
            };
            ctx.set_accessibility(frame == 5);
            ctx.begin_frame(vec2(800.0, 100.0), 1.0, frame as f64 / 60.0, &events);
            let area = ctx.screen;
            let layer = ctx.layer(scope, Order::Background);
            let mut ui = Ui::new(&mut ctx, layer, scope, area);
            ui.clip = area;
            ui.spacing = 4.0;
            let mut rows = Vec::new();
            episodes(
                &mut ui,
                scope,
                0,
                100,
                |i| if i % 2 == 0 { 106.0 } else { 128.0 },
                |ui, i, response| {
                    ui.ctx.focusable(response.id);
                    rows.push(i);
                    if response.clicked {
                        clicked = Some(i);
                    }
                    if i == 2 {
                        assert_eq!(response.rect.min.y, 254.0);
                    }
                },
            );
            assert_eq!(ui.used().height(), 100.0 * (117.0 + 6.0 + 4.0) - 4.0);
            if frame == 0 {
                assert_eq!(rows, [0]);
            }
            if frame == 5 {
                assert_eq!(rows.len(), 100);
            }
            ctx.end_frame();
        }
        assert_eq!(clicked, Some(2));
    }
}
