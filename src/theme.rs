//! Visual language: warm paper, deep forest, a single lime accent.
//! Everything is flat — whitespace and hairlines do the grouping.

use eframe::egui::{
    self, Color32, Context, FontData, FontDefinitions, FontFamily, FontId, Painter, Pos2, Rect,
    Stroke, TextStyle, Visuals,
};
use std::sync::Arc;

// ---- surfaces -------------------------------------------------------------
pub const PAPER: Color32 = Color32::from_rgb(0xF4, 0xF3, 0xEE);
pub const SIDEBAR: Color32 = Color32::from_rgb(0x1C, 0x20, 0x1B);
pub const SIDEBAR_SELECTED: Color32 = Color32::from_rgb(0x2B, 0x31, 0x29);
pub const SIDEBAR_HOVER: Color32 = Color32::from_rgb(0x24, 0x29, 0x22);
pub const SIDEBAR_LINE: Color32 = Color32::from_rgb(0x30, 0x36, 0x2E);
pub const SIDEBAR_TEXT: Color32 = Color32::from_rgb(0xF2, 0xF3, 0xEA);
pub const SIDEBAR_MUTED: Color32 = Color32::from_rgb(0x96, 0x9E, 0x92);
pub const SIDEBAR_FAINT: Color32 = Color32::from_rgb(0x6C, 0x75, 0x69);

pub const SURFACE: Color32 = Color32::from_rgb(0xEC, 0xEB, 0xE4);
pub const SURFACE_HOVER: Color32 = Color32::from_rgb(0xE6, 0xEA, 0xDD);
pub const FIELD: Color32 = Color32::from_rgb(0xFB, 0xFA, 0xF6);
pub const WHITE: Color32 = Color32::WHITE;

// ---- type -----------------------------------------------------------------
pub const INK: Color32 = Color32::from_rgb(0x1C, 0x20, 0x1B);
pub const TEXT: Color32 = INK;
pub const MUTED: Color32 = Color32::from_rgb(0x6D, 0x72, 0x6A);
pub const FAINT: Color32 = Color32::from_rgb(0x99, 0x9C, 0x94);
pub const LINE: Color32 = Color32::from_rgb(0xDC, 0xDA, 0xD1);
pub const LINE_SOFT: Color32 = Color32::from_rgb(0xE8, 0xE6, 0xDE);

// ---- accents & status ------------------------------------------------------
pub const LIME: Color32 = Color32::from_rgb(0xC8, 0xF1, 0x6C);
pub const LIME_HOVER: Color32 = Color32::from_rgb(0xD5, 0xF9, 0x82);
pub const LIME_SOFT: Color32 = Color32::from_rgb(0xE9, 0xF3, 0xCF);
pub const LIME_INK: Color32 = Color32::from_rgb(0x1E, 0x28, 0x13);
pub const GREEN: Color32 = Color32::from_rgb(0x4F, 0x96, 0x5C);
pub const GREEN_STAGE: Color32 = Color32::from_rgb(0xB7, 0xEC, 0x70);
pub const BLUE: Color32 = Color32::from_rgb(0x54, 0x7D, 0xB8);
pub const AMBER: Color32 = Color32::from_rgb(0xC2, 0x8A, 0x36);
pub const VIOLET: Color32 = Color32::from_rgb(0x86, 0x6A, 0xBD);
pub const DANGER: Color32 = Color32::from_rgb(0xC3, 0x51, 0x40);
pub const DANGER_SOFT: Color32 = Color32::from_rgb(0xF7, 0xE5, 0xE0);

// ---- stage (screen sharing / viewing) --------------------------------------
pub const STAGE_BG: Color32 = Color32::from_rgb(0x0F, 0x12, 0x0E);
pub const STAGE_SURFACE: Color32 = Color32::from_rgb(0x1C, 0x21, 0x1B);
pub const STAGE_SURFACE_HOVER: Color32 = Color32::from_rgb(0x27, 0x2D, 0x26);
pub const STAGE_LINE: Color32 = Color32::from_rgb(0x2D, 0x34, 0x2C);
pub const STAGE_TEXT: Color32 = Color32::from_rgb(0xF2, 0xF3, 0xEB);
pub const STAGE_MUTED: Color32 = Color32::from_rgb(0x99, 0xA0, 0x94);
pub const STAGE_FAINT: Color32 = Color32::from_rgb(0x6D, 0x75, 0x6A);

// ---- fonts -----------------------------------------------------------------
pub const FAM_REGULAR: &str = "mira-regular";
pub const FAM_MEDIUM: &str = "mira-medium";
pub const FAM_SEMIBOLD: &str = "mira-semibold";
pub const FAM_BOLD: &str = "mira-bold";

pub fn regular() -> FontFamily {
    FontFamily::Name(FAM_REGULAR.into())
}
pub fn medium() -> FontFamily {
    FontFamily::Name(FAM_MEDIUM.into())
}
pub fn semibold() -> FontFamily {
    FontFamily::Name(FAM_SEMIBOLD.into())
}
pub fn bold() -> FontFamily {
    FontFamily::Name(FAM_BOLD.into())
}
pub fn mono() -> FontFamily {
    FontFamily::Monospace
}

pub fn font(size: f32, family: FontFamily) -> FontId {
    FontId::new(size, family)
}

/// Install Manrope for the Latin UI, with the system's CJK fallback supplied
/// on demand by eframe's `system_fonts` feature.
pub fn install(ctx: &Context) {
    let mut fonts = FontDefinitions::default();

    let base_chain = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mono_chain = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    let faces: [(&str, &[u8]); 4] = [
        (FAM_REGULAR, include_bytes!("../assets/fonts/Manrope-Regular.ttf")),
        (FAM_MEDIUM, include_bytes!("../assets/fonts/Manrope-Medium.ttf")),
        (FAM_SEMIBOLD, include_bytes!("../assets/fonts/Manrope-SemiBold.ttf")),
        (FAM_BOLD, include_bytes!("../assets/fonts/Manrope-Bold.ttf")),
    ];
    for (name, bytes) in faces {
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }

    // Custom weight families all fall back to the same body chain for glyphs
    // Manrope does not cover (CJK, symbols, emoji).
    for (name, _family) in [
        (FAM_REGULAR, regular()),
        (FAM_MEDIUM, medium()),
        (FAM_SEMIBOLD, semibold()),
        (FAM_BOLD, bold()),
    ] {
        let mut chain = vec![name.to_owned()];
        chain.extend(base_chain.iter().cloned());
        fonts.families.insert(FontFamily::Name(name.into()), chain);
    }
    // Default proportional = Manrope Regular.
    let mut proportional = vec![FAM_REGULAR.to_owned()];
    proportional.extend(base_chain);
    fonts.families.insert(FontFamily::Proportional, proportional);
    fonts.families.insert(FontFamily::Monospace, mono_chain);

    ctx.set_fonts(fonts);

    ctx.options_mut(|o| o.theme_preference = egui::ThemePreference::Light);
    let mut style = (*ctx.style_of(egui::Theme::Light)).clone();
    style.text_styles = [
        (TextStyle::Body, font(14.0, regular())),
        (TextStyle::Button, font(14.0, medium())),
        (TextStyle::Small, font(12.0, regular())),
        (TextStyle::Monospace, font(12.5, mono())),
        (TextStyle::Heading, font(28.0, semibold())),
    ]
    .into();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 8.0);
    style.spacing.window_margin = egui::Margin::same(20);
    style.animation_time = 0.12;

    // Thin scrollbars that stay out of the way.
    style.spacing.scroll.floating = true;
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.floating_width = 3.0;
    style.spacing.scroll.bar_inner_margin = 3.0;
    style.spacing.scroll.bar_outer_margin = 2.0;
    style.spacing.scroll.floating_allocated_width = 2.0;

    let mut visuals = Visuals::light();
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = PAPER;
    visuals.window_fill = FIELD;
    visuals.window_stroke = Stroke::new(1.0, LINE);
    visuals.window_corner_radius = egui::CornerRadius::same(14);
    visuals.menu_corner_radius = egui::CornerRadius::same(10);
    visuals.window_shadow = egui::epaint::Shadow {
        offset: [0, 10],
        blur: 30,
        spread: 0,
        color: Color32::from_black_alpha(48),
    };
    visuals.popup_shadow = visuals.window_shadow;
    visuals.extreme_bg_color = FIELD;
    visuals.faint_bg_color = Color32::from_rgb(0xF0, 0xEF, 0xE9);
    visuals.text_edit_bg_color = Some(FIELD);
    visuals.selection.bg_fill = Color32::from_rgb(0xD9, 0xEC, 0xAF);
    visuals.selection.stroke = Stroke::new(1.0, TEXT);
    visuals.hyperlink_color = TEXT;
    visuals.error_fg_color = DANGER;
    visuals.warn_fg_color = AMBER;
    visuals.widgets.noninteractive.bg_fill = SURFACE;
    visuals.widgets.noninteractive.weak_bg_fill = SURFACE;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    visuals.widgets.inactive.bg_fill = SURFACE;
    visuals.widgets.inactive.weak_bg_fill = SURFACE;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.2, TEXT);
    visuals.widgets.hovered.bg_fill = SURFACE_HOVER;
    visuals.widgets.hovered.weak_bg_fill = SURFACE_HOVER;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.4, TEXT);
    visuals.widgets.active.bg_fill = LIME_SOFT;
    visuals.widgets.active.weak_bg_fill = LIME_SOFT;
    visuals.widgets.active.fg_stroke = Stroke::new(1.4, TEXT);
    visuals.widgets.open.bg_fill = SURFACE;
    visuals.widgets.open.fg_stroke = Stroke::new(1.2, TEXT);
    style.visuals = visuals;

    ctx.set_style_of(egui::Theme::Light, style.clone());
    ctx.set_style_of(egui::Theme::Dark, style);
}

// ---- text helpers ----------------------------------------------------------

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x2FA1F
        )
    })
}

fn is_heavy(family: &FontFamily) -> bool {
    matches!(family, FontFamily::Name(n) if n.as_ref() == FAM_SEMIBOLD || n.as_ref() == FAM_BOLD)
}

/// Paint a single line. For CJK set in a semibold/bold family, the system
/// fallback face has only one weight; a sub-pixel double strike gives the
/// heading a proper medium-bold voice without shipping a 40 MB font.
#[allow(clippy::too_many_arguments)]
pub fn paint_text(
    painter: &Painter,
    pos: Pos2,
    align: egui::Align2,
    text: &str,
    size: f32,
    family: FontFamily,
    color: Color32,
) -> Rect {
    let font_id = FontId::new(size, family.clone());
    let galley = painter.layout_no_wrap(text.to_owned(), font_id, color);
    let rect = align.anchor_size(pos, galley.size());
    if is_heavy(&family) && has_cjk(text) {
        painter.galley(rect.min + egui::vec2(0.45, 0.0), galley.clone(), color);
    }
    painter.galley(rect.min, galley, color);
    rect
}

/// Single-line label, left aligned at `pos`, with optional truncation.
pub fn label(
    painter: &Painter,
    pos: Pos2,
    text: &str,
    size: f32,
    family: FontFamily,
    color: Color32,
) -> Rect {
    paint_text(painter, pos, egui::Align2::LEFT_TOP, text, size, family, color)
}

pub fn text_width(painter: &Painter, text: &str, size: f32, family: FontFamily) -> f32 {
    painter
        .layout_no_wrap(text.to_owned(), FontId::new(size, family), Color32::WHITE)
        .size()
        .x
}

/// Truncate a single line with an ellipsis so it fits `max_width`.
pub fn fit_text(painter: &Painter, text: &str, size: f32, family: FontFamily, max_width: f32) -> String {
    if max_width <= 4.0 {
        return String::new();
    }
    let font_id = FontId::new(size, family.clone());
    let full = painter.layout_no_wrap(text.to_owned(), font_id.clone(), Color32::WHITE);
    if full.size().x <= max_width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        let w = painter
            .layout_no_wrap(candidate, font_id.clone(), Color32::WHITE)
            .size()
            .x;
        if w <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

/// Word-wrap helper that returns a laid-out galley painted at `pos`.
#[allow(clippy::too_many_arguments)]
pub fn paint_wrapped(
    painter: &Painter,
    pos: Pos2,
    text: &str,
    size: f32,
    family: FontFamily,
    color: Color32,
    wrap_width: f32,
) -> Rect {
    let galley = painter.layout(text.to_owned(), FontId::new(size, family), color, wrap_width);
    let rect = Rect::from_min_size(pos, galley.size());
    painter.galley(pos, galley, color);
    rect
}
