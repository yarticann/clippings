//! AMOLED-black foundations with restrained neutral surfaces and a user-selected accent.
pub const BACKGROUND: u32 = 0x000000;
pub const RAIL: u32 = 0x080808;
pub const SIDEBAR: u32 = 0x0c0c0c;
pub const SURFACE: u32 = 0x121212;
pub const RAISED: u32 = 0x1c1c1c;
pub const BORDER: u32 = 0x292929;
pub const BORDER_STRONG: u32 = 0x383838;
pub const SELECTED: u32 = 0x29212f;
pub const LAVENDER: u32 = 0xf3d9ff;
pub const HIGHLIGHT: u32 = 0xd1aff2;
pub const PURPLE: u32 = 0x9560cf;
pub const PRIMARY: u32 = 0x702bb0;
pub const TEXT: u32 = 0xf4edf9;
pub const SECONDARY: u32 = 0xd0c4dd;
pub const MUTED: u32 = 0xad9cbd;
pub const SUBTLE: u32 = 0x9889a8;
pub const ERROR: u32 = 0xffa7ad;
pub const WARNING: u32 = 0xffcf83;
pub const WHITE: u32 = 0xffffff;

use crate::theme::ResolvedTheme;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static LIGHT: AtomicBool = AtomicBool::new(false);
static CURRENT_ACCENT: AtomicU32 = AtomicU32::new(PURPLE);

pub fn set_theme(theme: ResolvedTheme) {
    LIGHT.store(theme == ResolvedTheme::Light, Ordering::Relaxed);
}

pub fn set_accent(value: u32) {
    CURRENT_ACCENT.store(value, Ordering::Relaxed);
}

/// Button and control glyphs stay neutral for consistent contrast in either theme.
pub fn button_icon() -> u32 {
    if LIGHT.load(Ordering::Relaxed) {
        0x000000
    } else {
        WHITE
    }
}

pub fn color(value: u32) -> u32 {
    let theme = if LIGHT.load(Ordering::Relaxed) {
        ResolvedTheme::Light
    } else {
        ResolvedTheme::Dark
    };
    let accent = CURRENT_ACCENT.load(Ordering::Relaxed);
    match value {
        // Every semantic accent token resolves from the user's current selection,
        // in both themes (including active icons, labels, and primary controls).
        PRIMARY | PURPLE | LAVENDER | HIGHLIGHT => {
            if theme == ResolvedTheme::Light {
                let channel = |shift: u32| (((accent >> shift) & 255) * 65 / 100) << shift;
                channel(16) | channel(8) | channel(0)
            } else {
                accent
            }
        }
        // Selected/pressed surfaces are a tint of the same accent in either theme.
        SELECTED => {
            let base = if theme == ResolvedTheme::Light {
                255
            } else {
                24
            };
            let mix = if theme == ResolvedTheme::Light {
                22
            } else {
                30
            };
            let blend = |shift: u32| {
                let channel = (accent >> shift) & 255;
                ((channel * mix + base * (100 - mix)) / 100) << shift
            };
            blend(16) | blend(8) | blend(0)
        }
        _ => color_for(theme, value),
    }
}

pub fn color_for(theme: ResolvedTheme, value: u32) -> u32 {
    if theme == ResolvedTheme::Dark {
        return value;
    }
    match value {
        BACKGROUND => 0xf5f0f8,
        RAIL => 0xe9e1f0,
        SIDEBAR => 0xeee7f3,
        SURFACE => 0xfdf9ff,
        RAISED => 0xe7ddef,
        BORDER => 0xd3c6dd,
        BORDER_STRONG => 0xb4a2c3,
        SELECTED => 0xdbc7ee,
        LAVENDER | HIGHLIGHT => 0x643593,
        PURPLE => 0x7032a7,
        PRIMARY => 0x702bb0,
        TEXT => 0x25182f,
        SECONDARY => 0x40314e,
        MUTED => 0x584763,
        SUBTLE => 0x675575,
        ERROR => 0xa52a40,
        WARNING => 0x805000,
        _ => value,
    }
}

pub fn accent(value: u32) -> u32 {
    if !LIGHT.load(Ordering::Relaxed) {
        return value;
    }
    let channel = |shift: u32| (((value >> shift) & 255u32) * 65u32 / 100u32) << shift;
    channel(16) | channel(8) | channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn light_and_dark_have_distinct_readable_surfaces() {
        assert_eq!(color_for(ResolvedTheme::Dark, BACKGROUND), BACKGROUND);
        assert_ne!(color_for(ResolvedTheme::Light, BACKGROUND), BACKGROUND);
        assert_ne!(
            color_for(ResolvedTheme::Light, TEXT),
            color_for(ResolvedTheme::Light, SURFACE)
        );
    }
}
