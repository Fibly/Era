//! Reusable UI components for Era's rust-glass interface.
//!
//! Each module is a self-contained element or overlay that takes the state
//! it needs as parameters and returns what happened, so both the player and
//! any future Moonshift glass app can reuse them.

use rust_glass::prelude::*;

pub mod app_icon;
pub mod artwork;
pub mod brand;
pub mod compact;
pub mod dropdown;
pub mod empty_state;
mod episode_list;
pub mod ghost_button;
pub mod icons;
pub mod jellyfin_page;
pub mod library_page;
pub mod pill;
pub mod quick_menu;
pub mod seek_preview;
pub mod settings_window;
pub mod sheet;
pub mod skip_indicator;
pub mod source_sheet;
pub mod split_button;
pub mod strip;
pub mod subtitles;
pub mod title_bar;
pub mod toasts;
pub mod video_layer;
pub mod visualizer;

/// Truncates `text` with an ellipsis so it fits `max_width` points in
/// `style`. Uses a proportional first cut, then shrinks until it fits.
pub fn ellipsize(ctx: &mut Context, text: &str, style: &TextStyle, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if ctx.text.layout(text, style).size.x <= max_width {
        return text.to_string();
    }
    let average = ctx.text.layout("n", style).size.x.max(0.5);
    let mut keep = ((max_width / average) as usize).saturating_sub(1).max(1);
    loop {
        let candidate: String = text.chars().take(keep).collect();
        let with_ellipsis = format!("{candidate}…");
        if ctx.text.layout(&with_ellipsis, style).size.x <= max_width || keep == 0 {
            return with_ellipsis;
        }
        keep -= 1;
    }
}

/// Stable ids for the two pill popups, shared by the pill and the menus.
pub fn quick_settings_id() -> Id {
    Id::new("quick.settings")
}

pub fn quick_language_id() -> Id {
    Id::new("quick.language")
}

pub fn sequence_settings_id() -> Id {
    Id::new("quick.sequence")
}

/// Formats seconds as `mm:ss` or `h:mm:ss`.
pub fn format_time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "00:00".to_string();
    }
    let total = seconds.floor() as i64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let remainder = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{remainder:02}")
    } else {
        format!("{minutes:02}:{remainder:02}")
    }
}
