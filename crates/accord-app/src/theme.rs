//! Accord's look on top of gpui-kit-material: a dark Material 3 scheme generated from Accord's
//! violet seed, colour *roles* for everything (never stored colours), Material Symbols icons,
//! and a few small builders shared by the views.

use std::time::Duration;

use gpui::{
    div, prelude::*, px, rgb, svg, Animation, AnimationElement, AnimationExt, App, Div, ElementId, Rgba, SharedString,
    Svg, Window,
};
pub use gpui_kit_material::motion::MotionToken;
pub use gpui_kit_material::prelude::ColorRole;
use gpui_kit_material::{
    color::dynamic::{SeedScheme, Variant},
    icons::{Style as SymbolStyle, Symbol},
    motion,
    tokens::typography::TypeRole,
};

/// Accord's brand seed (violet). Material derives every role from it.
pub const SEED: u32 = 0x7B61FF;

/// The Material scheme for an accent seed. TonalSpot keeps the seed's hue (Expressive rotates it).
pub fn scheme_for(seed: u32, dark: bool) -> gpui_kit_material::color::Scheme {
    scheme_with(seed, Variant::TonalSpot, dark)
}

/// A scheme from `seed` in a given Material style (Android's Material You styles map onto these).
pub fn scheme_with(seed: u32, variant: Variant, dark: bool) -> gpui_kit_material::color::Scheme {
    SeedScheme::new(seed).variant(variant).dark(dark).scheme()
}

// ---- motion ------------------------------------------------------------------------------------
//
// Everything that moves follows the Material 3 motion tokens (Expressive scheme): spatial
// tokens for position, size and shape; effects tokens for opacity and colour.

/// Follow `target` on a Material motion token, retargeting smoothly when it changes. `id` must be
/// stable for the thing animating (and unique among things animating in this view).
pub fn tween(id: impl Into<ElementId>, target: f32, token: MotionToken, window: &mut Window, cx: &mut App) -> f32 {
    motion::token_value(id, target, token, window, cx)
}

/// Mix two colours (`t` = 0 gives `a`), for colour transitions driven by a [`tween`].
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0., 1.);
    Rgba { r: lerp(a.r, b.r, t), g: lerp(a.g, b.g, t), b: lerp(a.b, b.b, t), a: lerp(a.a, b.a, t) }
}

/// An M3 hover state layer: `ink` at 8 % (scaled by `amount`) over `base`, which may be
/// transparent.
pub fn state_layer(base: Rgba, ink: Rgba, amount: f32) -> Rgba {
    let a = 0.08 * amount.clamp(0., 1.);
    let out_a = a + base.a * (1. - a);
    if out_a <= 0. {
        return base;
    }
    let ch = |i: f32, b: f32| (i * a + b * base.a * (1. - a)) / out_a;
    Rgba { r: ch(ink.r, base.r), g: ch(ink.g, base.g), b: ch(ink.b, base.b), a: out_a }
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Entrance for an absolutely positioned element (a popup or panel): the same fade and rise,
/// with the rise done by a margin so the element keeps its own position.
pub fn enter_overlay<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    dy: f32,
) -> AnimationElement<E> {
    let spatial = motion::curve(MotionToken::DefaultSpatial);
    let fade = motion::curve(MotionToken::FastEffects);
    let total = spatial.duration().max(fade.duration()).max(Duration::from_millis(1));
    let span = |d: Duration| (d.as_secs_f32() / total.as_secs_f32()).max(1e-3);
    let (ts, tf) = (span(spatial.duration()), span(fade.duration()));
    el.with_animation(id, Animation::new(total), move |el, t| {
        let s = (spatial.ease())((t / ts).min(1.));
        let f = (fade.ease())((t / tf).min(1.)).clamp(0., 1.);
        el.opacity(f).mt(px(dy * (1. - s)))
    })
}

/// Entrance: fade in on the fast-effects token while rising `dy` px into place on the
/// default-spatial token. Plays once per `id`, so give each new piece of content a new id
/// (e.g. include the room or space it shows).
pub fn enter<E: IntoElement + Styled + 'static>(el: E, id: impl Into<ElementId>, dy: f32) -> AnimationElement<E> {
    let spatial = motion::curve(MotionToken::DefaultSpatial);
    let fade = motion::curve(MotionToken::FastEffects);
    let total = spatial.duration().max(fade.duration()).max(Duration::from_millis(1));
    let span = |d: Duration| (d.as_secs_f32() / total.as_secs_f32()).max(1e-3);
    let (ts, tf) = (span(spatial.duration()), span(fade.duration()));
    el.with_animation(id, Animation::new(total), move |el, t| {
        let s = (spatial.ease())((t / ts).min(1.));
        let f = (fade.ease())((t / tf).min(1.)).clamp(0., 1.);
        el.opacity(f).relative().top(px(dy * (1. - s)))
    })
}

/// How long a bottom sheet takes to slide up, and back down once dismissed.
pub const SHEET_ENTER: Duration = Duration::from_millis(220);
pub const SHEET_EXIT: Duration = Duration::from_millis(180);

/// How far up a bottom sheet is (0 = gone, 1 = fully up): it eases out on the way up and, once
/// `closing` is set, eases in on the way back down from wherever it had got to. Asks for the
/// next frame while it moves. The owner drops the sheet once [`sheet_gone`] says so.
pub fn sheet_progress(opened: std::time::Instant, closing: Option<std::time::Instant>, window: &mut Window) -> f32 {
    let ease_out = |x: f32| 1. - (1. - x.clamp(0., 1.)).powi(3);
    let up_at = |at: std::time::Instant| {
        ease_out(at.saturating_duration_since(opened).as_secs_f32() / SHEET_ENTER.as_secs_f32())
    };
    let t = match closing {
        None => up_at(std::time::Instant::now()),
        Some(c) => {
            let x = (c.elapsed().as_secs_f32() / SHEET_EXIT.as_secs_f32()).clamp(0., 1.);
            up_at(c) * (1. - x * x * x)
        }
    };
    if closing.is_some() || t < 1. {
        window.request_animation_frame();
    }
    t
}

/// Whether a dismissed sheet has finished sliding away.
pub fn sheet_gone(closing: Option<std::time::Instant>) -> bool {
    closing.is_some_and(|c| c.elapsed() >= SHEET_EXIT)
}

pub use crate::i18n::tr;

// Surfaces, from the darkest (rail) to the most raised.
pub const RAIL: ColorRole = ColorRole::SURFACE_CONTAINER_LOWEST;
pub const BG: ColorRole = ColorRole::SURFACE;
pub const SURFACE: ColorRole = ColorRole::SURFACE_CONTAINER_LOW;
pub const SURFACE_HI: ColorRole = ColorRole::SURFACE_CONTAINER_HIGH;
pub const SURFACE_HIER: ColorRole = ColorRole::SURFACE_CONTAINER_HIGHEST;
pub const SELECTED: ColorRole = ColorRole::SURFACE_CONTAINER_HIGHEST;
pub const OUTLINE: ColorRole = ColorRole::OUTLINE_VARIANT;
pub const ON: ColorRole = ColorRole::ON_SURFACE;
pub const ON_VAR: ColorRole = ColorRole::ON_SURFACE_VARIANT;
pub const ON_MUTED: ColorRole = ColorRole::OUTLINE;
pub const PRIMARY: ColorRole = ColorRole::PRIMARY;
pub const ON_PRIMARY: ColorRole = ColorRole::ON_PRIMARY;
pub const PRIMARY_CONT: ColorRole = ColorRole::PRIMARY_CONTAINER;
pub const ON_PRIMARY_CONT: ColorRole = ColorRole::ON_PRIMARY_CONTAINER;
pub const DANGER: ColorRole = ColorRole::ERROR;
pub const ON_DANGER: ColorRole = ColorRole::ON_ERROR;
pub const DANGER_CONT: ColorRole = ColorRole::ERROR_CONTAINER;
pub const ON_DANGER_CONT: ColorRole = ColorRole::ON_ERROR_CONTAINER;
pub const OK: ColorRole = ColorRole::SUCCESS;
pub const WARN: ColorRole = ColorRole::WARNING;

/// The current paint of a role.
pub fn c(role: ColorRole) -> Rgba {
    gpui_kit_material::theme::color(role)
}

/// A fixed colour (brand colours of networks and accounts, which are not theme roles).
pub fn hex(rgb_hex: u32) -> Rgba {
    rgb(rgb_hex)
}

/// Apply a Material type role (size, line height, weight).
pub fn typo<E: Styled>(el: E, role: TypeRole) -> E {
    let s = role.scale();
    el.text_size(s.font_size).line_height(s.line_height).font_weight(gpui::FontWeight(s.font_weight as f32))
}

/// Network brand colours: (container, on-container). In the light theme, a pale tint of the
/// brand colour with dark text.
pub fn network_colors(protocol: &str) -> (u32, u32) {
    if !gpui_kit_material::theme::is_dark() {
        let (accent, _) = network_accent(protocol);
        let mixc = |a: u32, b: u32, t: f32| -> u32 {
            let ch = |s: u32| (((a >> s) & 0xFF) as f32 * (1. - t) + ((b >> s) & 0xFF) as f32 * t) as u32;
            (ch(16) << 16) | (ch(8) << 8) | ch(0)
        };
        return (mixc(accent, 0xFFFFFF, 0.75), mixc(accent, 0x000000, 0.55));
    }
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
        _ => (0x2A2D35, 0xC9CED8),
    }
}

/// Strong brand colour of a network (selected rail icon, badges).
pub fn network_accent(protocol: &str) -> (u32, u32) {
    match protocol {
        "whatsapp" => (0x25D366, 0x06351A),
        "telegram" => (0x2AABEE, 0x04263A),
        "gmessages" => (0x5B8DEF, 0x0B1D3F),
        "signal" => (0x3A76F0, 0xFFFFFF),
        "instagram" => (0xE1306C, 0xFFFFFF),
        _ => (0xC4B7FF, 0x24185E),
    }
}

pub fn network_letter(protocol: &str, name: &str) -> SharedString {
    match protocol {
        "gmessages" => "G".into(),
        _ => name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
    }
}

/// Deterministic tonal avatar colours from a string (user or room id): one of the Material
/// container roles, so avatars follow the theme.
pub fn avatar_roles(seed: &str) -> (ColorRole, ColorRole) {
    const ROLES: [(ColorRole, ColorRole); 3] = [
        (ColorRole::PRIMARY_CONTAINER, ColorRole::ON_PRIMARY_CONTAINER),
        (ColorRole::SECONDARY_CONTAINER, ColorRole::ON_SECONDARY_CONTAINER),
        (ColorRole::TERTIARY_CONTAINER, ColorRole::ON_TERTIARY_CONTAINER),
    ];
    let h = seed.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    ROLES[(h as usize) % ROLES.len()]
}

/// Name colour for a sender in the timeline (readable on the surface, varied per person).
pub fn sender_color(seed: &str) -> Rgba {
    const NAMES: [u32; 8] = [0xF0C2FF, 0xB8D4FF, 0xFFD3B0, 0xD2F0A8, 0xA8D4FF, 0xE0C8FF, 0x9BE8B8, 0xFFD99A];
    let h = seed.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    if gpui_kit_material::theme::is_dark() {
        hex(NAMES[(h as usize) % NAMES.len()])
    } else {
        c(ColorRole::PRIMARY)
    }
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

/// A Material-style monogram avatar (round, tonal container).
pub fn avatar(seed: &str, label: &str, size: f32) -> Div {
    let (bg, fg) = avatar_roles(seed);
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .bg(c(bg))
        .text_color(c(fg))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px((size * 0.38).max(10.)))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(initials(label))
}

/// A Material Symbol (Rounded) by its Google name, e.g. `"reply"`, `"edit"`, `"delete"`.
pub fn icon(name: &str, size: f32, role: ColorRole) -> Svg {
    let path = Symbol::named(name)
        .or_else(|| Symbol::named("help"))
        .map(|s| s.icon().style(SymbolStyle::Rounded).asset_path())
        .unwrap_or_default();
    svg().path(SharedString::from(path)).size(px(size)).flex_none().text_color(c(role))
}

/// A Material Symbol as a Material component icon (for IconButton, ListItem, …).
pub fn sym(name: &str) -> gpui_kit_material::icons::Icon {
    let path = Symbol::named(name)
        .or_else(|| Symbol::named("help"))
        .map(|s| s.icon().style(SymbolStyle::Rounded).asset_path())
        .unwrap_or_default();
    gpui_kit_material::icons::Icon::new(path)
}

/// Material large badge (unread count). Mentions use the error colours, like M3 badges.
pub fn count_pill(text: impl Into<SharedString>, mention: bool) -> Div {
    div()
        .flex_none()
        .h(px(16.))
        .min_w(px(16.))
        .px(px(4.))
        .rounded_full()
        .bg(c(if mention { DANGER } else { PRIMARY }))
        .text_color(c(if mention { ON_DANGER } else { ON_PRIMARY }))
        .text_size(px(11.))
        .line_height(px(16.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .flex()
        .items_center()
        .justify_center()
        .child(text.into())
}

/// Material list subheader.
pub fn section_label(text: impl Into<SharedString>) -> Div {
    let text: SharedString = text.into();
    typo(div().px(px(16.)).pt(px(16.)).pb(px(4.)).text_color(c(PRIMARY)), TypeRole::TitleSmall)
        .child(crate::i18n::tr(&text))
}

/// Custom clickable elements made usable without a mouse: in the Tab order (Enter and Space
/// click them), named and given a role for screen readers, and ringed when focused by keyboard.
pub trait Accessible: gpui::StatefulInteractiveElement + Styled + Sized {
    fn accessible(self, role: gpui::Role, label: impl Into<gpui::SharedString>) -> Self {
        self.role(role).aria_label(label).focusable().tab_stop(true).focus_visible(|s| {
            s.shadow(vec![gpui::BoxShadow {
                color: c(PRIMARY).into(),
                offset: gpui::point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(2.),
                inset: false,
            }])
        })
    }
}

impl<E: gpui::StatefulInteractiveElement + Styled> Accessible for E {}

/// True on mobile touch builds (Android), where hover highlights/effects are disabled.
pub const IS_MOBILE: bool = cfg!(target_os = "android");

/// Phone-sized windows show one pane at a time.
pub fn is_compact(window: &gpui::Window) -> bool {
    window.viewport_size().width < px(640.)
}

/// How far past each edge a scrolling list's content goes: (above the top, below the bottom).
pub fn list_overflow(list: &gpui::ListState) -> (f32, f32) {
    let above = f32::from(-list.scroll_px_offset_for_scrollbar().y).max(0.);
    let max = f32::from(list.max_offset_for_scrollbar().y);
    (above, (max - above).max(0.))
}

/// The same for a scrolling div's handle.
pub fn scroll_overflow(handle: &gpui::ScrollHandle) -> (f32, f32) {
    let above = f32::from(-handle.offset().y).max(0.);
    let max = f32::from(handle.max_offset().y);
    (above, (max - above).max(0.))
}

/// Content fading into the background at a scrolling list's top and bottom edges: two gradient
/// overlays in `bg` for a `relative()` container. Each edge's fade grows with how much is hidden
/// past it, so a list at rest at the top has no fade there. They don't take the pointer.
pub fn edge_fades(bg: ColorRole, (above, below): (f32, f32)) -> [gpui::Div; 2] {
    const SIZE: f32 = 28.;
    let fade = |hidden: f32, angle: f32| {
        let solid = c(bg);
        let strength = (hidden / SIZE).clamp(0., 1.);
        let from = Rgba { a: solid.a * strength, ..solid };
        let clear = Rgba { a: 0., ..solid };
        div().absolute().left_0().right_0().h(px(SIZE)).bg(gpui::linear_gradient(
            angle,
            gpui::linear_color_stop(from, 0.),
            gpui::linear_color_stop(clear, 1.),
        ))
    };
    // A gradient's angle points from its first stop to its second: 180° runs top to bottom.
    [fade(above, 180.).top_0(), fade(below, 0.).bottom_0()]
}

/// [`edge_fades`] for a container with rounded corners: clipping is rectangular, so the fades
/// take the container's `radius` themselves rather than spilling past its corners.
pub fn edge_fades_rounded(bg: ColorRole, overflow: (f32, f32), radius: f32) -> [gpui::Div; 2] {
    let [top, bottom] = edge_fades(bg, overflow);
    [top.rounded_t(px(radius)), bottom.rounded_b(px(radius))]
}

/// The monospace family the UI kit found installed (code blocks, recovery keys).
pub fn mono_font(cx: &App) -> SharedString {
    gpui_kit::component::Theme::global(cx).mono_font_family.clone()
}
