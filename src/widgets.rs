//! Flat, hand-painted controls. No shadows inside the content area, no nested
//! cards: just ink, paper, lime and generous hit targets.

use crate::icons::{self, Icon};
use crate::theme::{self, *};
use eframe::egui::{
    self, pos2, vec2, Color32, CursorIcon, FontFamily, Id, Painter, Pos2, Rect, Response, Sense,
    Shape, Stroke, Ui, Vec2,
};

pub const RADIUS: u8 = 13;

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

struct ButtonPaint<'a> {
    label: &'a str,
    icon: Option<(Icon, bool)>,
    bg: Color32,
    bg_hover: Color32,
    fg: Color32,
    border: Option<Color32>,
    radius: u8,
    weight: FontFamily,
    size: f32,
    icon_size: f32,
}

#[allow(clippy::too_many_arguments)]
fn button(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    enabled: bool,
    p: ButtonPaint<'_>,
) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, id, sense);
    let hovered = enabled && resp.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter().clone();
    let active = hovered && resp.is_pointer_button_down_on();
    let bg = if active {
        lerp_color(p.bg_hover, p.fg, 0.05)
    } else if hovered {
        p.bg_hover
    } else {
        p.bg
    };
    if bg.a() > 0 {
        painter.rect_filled(rect, p.radius, bg);
    }
    if let Some(border) = p.border {
        painter.rect_stroke(
            rect,
            p.radius,
            Stroke::new(1.0, if hovered { p.fg.gamma_multiply(0.55) } else { border }),
            egui::StrokeKind::Inside,
        );
    }

    let text_w = theme::text_width(&painter, p.label, p.size, p.weight.clone());
    let gap = 8.0;
    let icon_w = if p.icon.is_some() { p.icon_size + gap } else { 0.0 };
    let total = text_w + icon_w;
    let start_x = rect.center().x - total / 2.0;
    let cy = rect.center().y;
    let mut tx = start_x;
    let mut ix = start_x;
    if let Some((icon, left)) = p.icon {
        if left {
            icons::paint_centered(
                &painter,
                icon,
                pos2(start_x + p.icon_size / 2.0, cy),
                p.icon_size,
                p.fg,
                1.8,
            );
            tx = start_x + icon_w;
            ix = tx;
        } else {
            tx = start_x;
            ix = start_x + text_w + gap;
        }
    }
    let _ = ix;
    theme::paint_text(
        &painter,
        pos2(tx, cy),
        egui::Align2::LEFT_CENTER,
        p.label,
        p.size,
        p.weight,
        p.fg,
    );
    if let Some((icon, false)) = p.icon {
        icons::paint_centered(
            &painter,
            icon,
            pos2(start_x + text_w + gap + p.icon_size / 2.0, cy),
            p.icon_size,
            p.fg,
            1.9,
        );
    }
    resp
}

/// Lime call-to-action. The primary action on a page should be the only
/// saturated lime fill on that page.
pub fn primary_button(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    label: &str,
    icon: Option<(Icon, bool)>,
    enabled: bool,
) -> Response {
    let (bg, hover, fg) = if enabled {
        (LIME, LIME_HOVER, LIME_INK)
    } else {
        (
            Color32::from_rgb(0xE5, 0xE3, 0xDA),
            Color32::from_rgb(0xE5, 0xE3, 0xDA),
            Color32::from_rgb(0xA7, 0xAA, 0xA1),
        )
    };
    button(
        ui,
        id,
        rect,
        enabled,
        ButtonPaint {
            label,
            icon,
            bg,
            bg_hover: hover,
            fg,
            border: None,
            radius: RADIUS,
            weight: semibold(),
            size: 14.0,
            icon_size: 16.0,
        },
    )
}

/// Quiet outlined button for secondary actions.
#[allow(clippy::too_many_arguments)]
pub fn secondary_button(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    label: &str,
    icon: Option<(Icon, bool)>,
    enabled: bool,
) -> Response {
    let (fg, border) = if enabled {
        (TEXT, LINE)
    } else {
        (FAINT, LINE_SOFT)
    };
    button(
        ui,
        id,
        rect,
        enabled,
        ButtonPaint {
            label,
            icon,
            bg: Color32::TRANSPARENT,
            bg_hover: SURFACE,
            fg,
            border: Some(border),
            radius: 11,
            weight: medium(),
            size: 13.5,
            icon_size: 15.0,
        },
    )
}

/// Text-only button with a soft hover wash (used for low-stakes actions).
#[allow(clippy::too_many_arguments)]
pub fn ghost_button(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    label: &str,
    icon: Option<(Icon, bool)>,
    color: Color32,
    enabled: bool,
) -> Response {
    button(
        ui,
        id,
        rect,
        enabled,
        ButtonPaint {
            label,
            icon,
            bg: Color32::TRANSPARENT,
            bg_hover: SURFACE,
            fg: if enabled { color } else { FAINT },
            border: None,
            radius: 9,
            weight: medium(),
            size: 13.5,
            icon_size: 15.0,
        },
    )
}

/// Dark-surface button for the immersive screen stage.
pub fn stage_button(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    label: &str,
    icon: Option<(Icon, bool)>,
    enabled: bool,
    primary: bool,
) -> Response {
    let paint = if primary {
        ButtonPaint {
            label,
            icon,
            bg: LIME,
            bg_hover: LIME_HOVER,
            fg: LIME_INK,
            border: None,
            radius: 11,
            weight: semibold(),
            size: 13.5,
            icon_size: 15.0,
        }
    } else {
        ButtonPaint {
            label,
            icon,
            bg: STAGE_SURFACE,
            bg_hover: STAGE_SURFACE_HOVER,
            fg: if enabled { STAGE_TEXT } else { STAGE_FAINT },
            border: Some(STAGE_LINE),
            radius: 11,
            weight: medium(),
            size: 13.5,
            icon_size: 15.0,
        }
    };
    button(ui, id, rect, enabled, paint)
}

/// Square icon-only button.
#[allow(clippy::too_many_arguments)]
pub fn icon_button(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    icon: Icon,
    fg: Color32,
    bg: Color32,
    hover_bg: Color32,
    border: Option<Color32>,
    enabled: bool,
) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, id, sense);
    let hovered = enabled && resp.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter().clone();
    let fill = if hovered { hover_bg } else { bg };
    if fill.a() > 0 {
        painter.rect_filled(rect, 10, fill);
    }
    if let Some(b) = border {
        painter.rect_stroke(rect, 10, Stroke::new(1.0, b), egui::StrokeKind::Inside);
    }
    let icon_size = (rect.width().min(rect.height()) * 0.5).clamp(14.0, 20.0);
    icons::paint_centered(
        &painter,
        icon,
        rect.center(),
        icon_size,
        if enabled { fg } else { fg.gamma_multiply(0.45) },
        1.75,
    );
    resp
}

/// Pill switch. `rect` should be roughly 42×24; the whole rect is clickable.
pub fn toggle(ui: &mut Ui, id: Id, rect: Rect, on: bool) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter().clone();
    let t = ui.ctx().animate_bool_with_time(id.with("anim"), on, 0.12);
    let track = if on { INK } else { Color32::from_rgb(0xD8, 0xD6, 0xCD) };
    let h = 24.0_f32.min(rect.height());
    let w = 42.0_f32.min(rect.width());
    let track_rect = Rect::from_center_size(rect.center(), vec2(w, h));
    painter.rect_filled(track_rect, h / 2.0, track);
    let knob_r = h / 2.0 - 3.0;
    let knob_x = egui::lerp((track_rect.left() + h / 2.0)..=(track_rect.right() - h / 2.0), t);
    if t > 0.01 {
        let glow = LIME.gamma_multiply(t);
        let _ = glow;
    }
    painter.circle_filled(pos2(knob_x, track_rect.center().y), knob_r, if on { LIME } else { WHITE });
    resp
}

/// Equal-width segmented control. Returns `Some(index)` when a new option is
/// clicked. Selected segment is ink; the track is a soft neutral.
pub fn segmented(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    labels: &[&str],
    selected: usize,
) -> Option<usize> {
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 11, SURFACE);
    let n = labels.len().max(1);
    let seg_w = rect.width() / n as f32;
    let mut clicked = None;
    for (i, label) in labels.iter().enumerate() {
        let seg = Rect::from_min_max(
            pos2(rect.left() + i as f32 * seg_w + 3.0, rect.top() + 3.0),
            pos2(rect.left() + (i + 1) as f32 * seg_w - 3.0, rect.bottom() - 3.0),
        );
        let r = ui.interact(seg, id.with(i), Sense::click());
        if r.hovered() && i != selected {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            painter.rect_filled(seg, 8, SURFACE_HOVER);
        }
        if i == selected {
            painter.rect_filled(seg, 8, INK);
            theme::paint_text(
                &painter,
                seg.center(),
                egui::Align2::CENTER_CENTER,
                label,
                13.0,
                semibold(),
                Color32::from_rgb(0xF4, 0xF4, 0xEC),
            );
        } else {
            theme::paint_text(
                &painter,
                seg.center(),
                egui::Align2::CENTER_CENTER,
                label,
                13.0,
                medium(),
                MUTED,
            );
        }
        if r.clicked() && i != selected {
            clicked = Some(i);
        }
    }
    clicked
}

pub fn progress_bar(painter: &Painter, rect: Rect, fraction: f32, track: Color32, fill: Color32) {
    let r = (rect.height() / 2.0).min(4.0);
    painter.rect_filled(rect, r, track);
    let f = fraction.clamp(0.0, 1.0);
    if f > 0.0 {
        let w = (rect.width() * f).max(rect.height());
        let fill_rect = Rect::from_min_size(rect.min, vec2(w.min(rect.width()), rect.height()));
        painter.rect_filled(fill_rect, r, fill);
    }
}

/// Rounded rectangle perimeter as points (clockwise from top-left).
pub fn rounded_rect_path(rect: Rect, radius: f32) -> Vec<Pos2> {
    let r = radius.min(rect.width() / 2.0).min(rect.height() / 2.0).max(0.0);
    let mut pts = Vec::new();
    let steps = 6;
    let corners = [
        (pos2(rect.left() + r, rect.top() + r), std::f32::consts::PI, 1.5 * std::f32::consts::PI),
        (pos2(rect.right() - r, rect.top() + r), 1.5 * std::f32::consts::PI, 2.0 * std::f32::consts::PI),
        (pos2(rect.right() - r, rect.bottom() - r), 0.0, 0.5 * std::f32::consts::PI),
        (pos2(rect.left() + r, rect.bottom() - r), 0.5 * std::f32::consts::PI, std::f32::consts::PI),
    ];
    for (c, a0, a1) in corners {
        for i in 0..=steps {
            let a = a0 + (a1 - a0) * i as f32 / steps as f32;
            pts.push(pos2(c.x + r * a.cos(), c.y + r * a.sin()));
        }
    }
    pts
}

pub fn dashed_round_rect(painter: &Painter, rect: Rect, radius: f32, stroke: Stroke, dash: f32, gap: f32) {
    let path = rounded_rect_path(rect, radius);
    painter.extend(Shape::dashed_line(&path, stroke, dash, gap));
}

/// A small rotating arc used while connecting / starting capture.
pub fn spinner(painter: &Painter, center: Pos2, radius: f32, color: Color32, stroke_px: f32, seconds: f64) {
    let start = (seconds * 1.8) as f32 % std::f32::consts::TAU;
    let sweep = 1.7_f32;
    let mut pts = Vec::new();
    for i in 0..=26 {
        let a = start + sweep * i as f32 / 26.0;
        pts.push(pos2(center.x + radius * a.cos(), center.y + radius * a.sin()));
    }
    painter.add(Shape::line(pts, Stroke::new(stroke_px, color)));
}

/// Three softly pulsing dots, for "waiting for approval" states.
pub fn pulsing_dots(painter: &Painter, center: Pos2, color: Color32, seconds: f64) {
    for i in 0..3 {
        let phase = ((seconds * 1.5 + i as f64 * 0.22) % 1.0) as f32;
        let alpha = (0.3 + 0.7 * (phase * std::f32::consts::PI).sin()).clamp(0.0, 1.0);
        let c = color.gamma_multiply(alpha);
        painter.circle_filled(pos2(center.x + (i as f32 - 1.0) * 9.0, center.y), 2.4, c);
    }
}

/// Paint an image texture preserving aspect ratio inside `bounds`, centered.
/// Returns the rectangle the image occupies.
pub fn fit_rect(tex_size: Vec2, bounds: Rect) -> Rect {
    if tex_size.x <= 0.0 || tex_size.y <= 0.0 || bounds.width() <= 0.0 || bounds.height() <= 0.0 {
        return bounds;
    }
    let scale = (bounds.width() / tex_size.x).min(bounds.height() / tex_size.y);
    let size = tex_size * scale;
    Rect::from_center_size(bounds.center(), size)
}

/// A subtle hairline.
pub fn hairline(painter: &Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    painter.line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(1.0, color));
}

/// File-type accent color for the little extension tile.
pub fn file_accent(ext: &str) -> Color32 {
    match ext {
        "PDF" => Color32::from_rgb(0xC9, 0x67, 0x54),
        "PNG" | "JPG" | "JPEG" | "WEBP" | "GIF" | "HEIC" | "SVG" => Color32::from_rgb(0x5D, 0x8F, 0x58),
        "MP4" | "MOV" | "MKV" | "AVI" | "WEBM" => Color32::from_rgb(0x81, 0x6B, 0xB9),
        "ZIP" | "RAR" | "7Z" | "TAR" | "GZ" => Color32::from_rgb(0xBC, 0x8A, 0x3F),
        "DOC" | "DOCX" | "TXT" | "MD" | "RTF" => Color32::from_rgb(0x53, 0x7D, 0xB5),
        "XLS" | "XLSX" | "CSV" | "NUMBERS" => Color32::from_rgb(0x48, 0x8F, 0x6A),
        "PPT" | "PPTX" | "KEY" => Color32::from_rgb(0xCA, 0x7B, 0x4E),
        _ => Color32::from_rgb(0x74, 0x79, 0x6F),
    }
}
