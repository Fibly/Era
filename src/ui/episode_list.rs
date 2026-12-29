//! Local episodes can have different heights. Preserve the complete tab
//! order and scroll extent while skipping offscreen widget construction.
use rust_glass::prelude::*;
use std::sync::Arc;

const ROW_GAP: f32 = 6.0;

pub(super) fn show(
    ui: &mut Ui,
    scope: Id,
    revision: u64,
    count: usize,
    height: impl Fn(usize) -> f32,
    mut draw: impl FnMut(&mut Ui, usize, Response),
) {
    let keys = scope.with("rows");
    // A metadata refresh can change the height without changing the count.
    let (seen, mut rows): (u64, Arc<[(Id, f32)]>) = ui.ctx.get(keys);
    if seen != revision || rows.len() != count {
        rows = (0..count).map(|i| (scope.with(i), height(i))).collect();
        ui.ctx.set(keys, (revision, rows.clone()));
    }
    let width = ui.available_width();
    let mut top = ui.next_pos().y;
    let mut skipped = 0.0;
    // Pointer release uses the preceding frame's hit test. Keep that
    // interaction even when a simultaneous wheel event moved the row.
    let all = ui.ctx.accessibility() || ui.ctx.input.released || ui.ctx.input.secondary_clicked;
    let clip = ui.clip.expand(1.0);
    for (index, &(id, h)) in rows.iter().enumerate() {
        let stride = h + ROW_GAP + ui.spacing;
        if !all && (top + h < clip.min.y || top > clip.max.y) && !ui.ctx.shows_focus(id) {
            ui.ctx.focusable(id);
            skipped += stride;
        } else {
            if skipped > 0.0 {
                ui.allocate(vec2(width, skipped - ui.spacing));
                skipped = 0.0;
            }
            let rect = ui.allocate(vec2(width, h));
            let response = ui.interact(id, rect, Sense::Click);
            draw(ui, index, response);
            ui.space(ROW_GAP);
        }
        top += stride;
    }
    if skipped > 0.0 {
        ui.allocate(vec2(width, skipped - ui.spacing));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::input::{Event, Key};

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
            show(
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
