//! Accord's colour tokens (Material 3 Expressive, dark) and small view helpers.

use gpui::{div, prelude::*, px, rgb, svg, Div, Rgba, SharedString, Svg};

pub const RAIL: u32 = 0x0E1014;
pub const BG: u32 = 0x13161B;
pub const SURFACE: u32 = 0x181C22;
pub const SURFACE_HI: u32 = 0x1F242C;
pub const SURFACE_HIER: u32 = 0x232832;
pub const SELECTED: u32 = 0x272D37;
pub const OUTLINE: u32 = 0x39404D;
pub const ON: u32 = 0xE7E9EE;
pub const ON_VAR: u32 = 0xA7AEBB;
pub const ON_MUTED: u32 = 0x8A92A0;
pub const PRIMARY: u32 = 0xC4B7FF;
pub const ON_PRIMARY: u32 = 0x24185E;
pub const PRIMARY_CONT: u32 = 0x3A2F78;
pub const ON_PRIMARY_CONT: u32 = 0xE6DEFF;
pub const DANGER: u32 = 0xFF8A7A;
pub const ON_DANGER: u32 = 0x2B0B06;
pub const OK: u32 = 0x3DD6A3;
pub const WARN: u32 = 0xFFC266;

/// Network badge colours: (background, foreground).
pub fn network_colors(protocol: &str) -> (u32, u32) {
    match protocol {
        "whatsapp" => (0x1B3A27, 0x7EE2A4),
        "telegram" => (0x12324A, 0x9ED9FF),
        "gmessages" => (0x1A2A44, 0xA8C4FF),
        "signal" => (0x16284A, 0x9DBBFF),
        "instagram" => (0x3A1830, 0xFFB0DA),
        "facebook" => (0x16284A, 0x9DC0FF),
        "discord" => (0x22264A, 0xB9BFFF),
        "slack" => (0x2E1A33, 0xE9B8F0),
        "imessage" => (0x173A2A, 0x92F0B8),
        _ => (0x232832, 0xC9CED8),
    }
}

/// Strong colour of a network (selected rail icon).
pub fn network_accent(protocol: &str) -> (u32, u32) {
    match protocol {
        "whatsapp" => (0x25D366, 0x06351A),
        "telegram" => (0x2AABEE, 0x04263A),
        "gmessages" => (0x5B8DEF, 0x0B1D3F),
        "signal" => (0x3A76F0, 0xFFFFFF),
        _ => (PRIMARY, ON_PRIMARY),
    }
}

pub fn network_letter(protocol: &str, name: &str) -> SharedString {
    match protocol {
        "gmessages" => "G".into(),
        _ => name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
    }
}

/// Deterministic avatar colours from a string (user or room id).
pub fn avatar_colors(seed: &str) -> (u32, u32) {
    const PALETTE: [(u32, u32); 8] = [
        (0x33203A, 0xF0C2FF),
        (0x1E2A3B, 0xB8D4FF),
        (0x3B2A1E, 0xFFD3B0),
        (0x2B3A1E, 0xD2F0A8),
        (0x1A2E44, 0xA8D4FF),
        (0x2D2140, 0xE0C8FF),
        (0x1E3B2B, 0x9BE8B8),
        (0x3A2A12, 0xFFD99A),
    ];
    let h = seed.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    PALETTE[(h as usize) % PALETTE.len()]
}

pub fn initials(name: &str) -> SharedString {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter(|w| w.chars().next().is_some_and(|c| c.is_alphanumeric()))
        .collect();
    let s: String = match words.as_slice() {
        [] => name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
        [one] => one.chars().take(2).collect(),
        [a, b, ..] => format!("{}{}", a.chars().next().unwrap(), b.chars().next().unwrap()),
    };
    s.to_uppercase().into()
}

pub fn c(hex: u32) -> Rgba {
    rgb(hex)
}

/// A round avatar with initials.
pub fn avatar(seed: &str, label: &str, size: f32) -> Div {
    let (bg, fg) = avatar_colors(seed);
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .bg(c(bg))
        .text_color(c(fg))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px((size * 0.36).max(10.)))
        .font_weight(gpui::FontWeight::BOLD)
        .child(initials(label))
}

/// A Lucide icon from the full catalog (`icons/<name>.svg`).
pub fn icon(name: &str, size: f32, color: u32) -> Svg {
    svg().path(SharedString::from(format!("icons/{name}.svg"))).size(px(size)).flex_none().text_color(c(color))
}

/// Unread pill.
pub fn count_pill(text: impl Into<SharedString>, mention: bool) -> Div {
    div()
        .flex_none()
        .h(px(20.))
        .min_w(px(20.))
        .px(px(6.))
        .rounded_full()
        .bg(c(if mention { DANGER } else { PRIMARY }))
        .text_color(c(if mention { ON_DANGER } else { ON_PRIMARY }))
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::EXTRA_BOLD)
        .flex()
        .items_center()
        .justify_center()
        .child(text.into())
}

pub fn section_label(text: impl Into<SharedString>) -> Div {
    div()
        .px(px(10.))
        .pt(px(16.))
        .pb(px(6.))
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(c(ON_MUTED))
        .child(text.into().to_uppercase())
}
