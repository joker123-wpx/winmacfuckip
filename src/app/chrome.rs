use super::{MiraApp, Page};
use crate::icons::{self, Icon};
use crate::theme::*;
use crate::widgets::{self, hairline};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, Context, CursorIcon, FontId, Id, Rect, Sense, Stroke, Ui,
    ViewportCommand,
};

pub(crate) const SIDEBAR_W: f32 = 228.0;
pub(crate) const CONTENT_PAD: f32 = 44.0;

impl MiraApp {
    pub(super) fn draw_shell(&mut self, ui: &mut Ui, ctx: &Context, full: Rect) {
        let painter = ui.painter().clone();
        painter.rect_filled(full, 0.0, PAPER);
        let side = Rect::from_min_max(full.min, pos2(full.left() + SIDEBAR_W, full.bottom()));
        painter.rect_filled(side, 0.0, SIDEBAR);
        self.draw_sidebar(ui, side);

        let main = Rect::from_min_max(pos2(side.right(), full.top()), full.max);
        match self.page {
            Page::Transfer => self.draw_transfer_page(ui, ctx, main),
            Page::Screen => self.draw_screen_page(ui, ctx, main),
            Page::Settings => self.draw_settings_page(ui, ctx, main),
        }

        self.draw_window_controls(ui, ctx, full, false);
        self.draw_resize_edges(ui, ctx, full);
    }

    fn draw_sidebar(&mut self, ui: &mut Ui, side: Rect) {
        let painter = ui.painter().clone();
        let is_mac = cfg!(target_os = "macos");
        let top_inset = if is_mac { 48.0 } else { 58.0 };

        // Brand mark: a lime tile with a low, geometric "m".
        let mark = Rect::from_min_size(pos2(side.left() + 26.0, side.top() + top_inset), vec2(30.0, 30.0));
        painter.rect_filled(mark, 9, LIME);
        paint_text(
            &painter,
            mark.center() + vec2(0.0, -1.0),
            Align2::CENTER_CENTER,
            "m",
            22.0,
            bold(),
            LIME_INK,
        );
        paint_text(
            &painter,
            pos2(mark.right() + 9.0, mark.center().y - 1.0),
            Align2::LEFT_CENTER,
            "mira",
            27.0,
            bold(),
            SIDEBAR_TEXT,
        );

        // Navigation.
        let nav = [
            (Page::Transfer, "传输", Icon::Swap),
            (Page::Screen, "屏幕", Icon::Screen),
            (Page::Settings, "设置", Icon::Sliders),
        ];
        let mut y = mark.bottom() + 42.0;
        for (i, (page, label, icon)) in nav.iter().enumerate() {
            let rect = Rect::from_min_size(pos2(side.left() + 14.0, y), vec2(SIDEBAR_W - 28.0, 44.0));
            let id = Id::new(("nav-item", i));
            let resp = ui.interact(rect, id, Sense::click());
            let selected = self.page == *page;
            let hovered = resp.hovered();
            if hovered && !selected {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                painter.rect_filled(rect, 11, SIDEBAR_HOVER);
            }
            if selected {
                painter.rect_filled(rect, 11, SIDEBAR_SELECTED);
            }
            let icon_color = if selected { LIME } else { SIDEBAR_MUTED };
            icons::paint_centered(
                &painter,
                *icon,
                pos2(rect.left() + 27.0, rect.center().y),
                18.0,
                icon_color,
                1.7,
            );
            paint_text(
                &painter,
                pos2(rect.left() + 50.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                14.0,
                if selected { semibold() } else { medium() },
                if selected { SIDEBAR_TEXT } else { SIDEBAR_MUTED },
            );
            if resp.clicked() && !selected {
                self.page = *page;
                self.connect = None;
            }
            y += 48.0;
        }

        // Local identity, pinned to the bottom with a hairline above.
        let base = side.bottom() - 94.0;
        hairline(&painter, side.left() + 26.0, side.right() - 26.0, base, SIDEBAR_LINE);
        let dot = pos2(side.left() + 30.5, base + 25.0);
        painter.circle_filled(dot, 3.2, LIME);
        paint_text(
            &painter,
            pos2(side.left() + 41.0, base + 25.0),
            Align2::LEFT_CENTER,
            "本机 · 在线",
            11.5,
            medium(),
            SIDEBAR_MUTED,
        );
        let name = fit_text(
            &painter,
            &self.cfg.device_name,
            14.0,
            semibold(),
            SIDEBAR_W - 52.0,
        );
        paint_text(
            &painter,
            pos2(side.left() + 26.0, base + 43.0),
            Align2::LEFT_TOP,
            &name,
            14.0,
            semibold(),
            SIDEBAR_TEXT,
        );
        let addr = format!("{}:{}", self.net.local_ip(), self.net.tcp_port());
        paint_text(
            &painter,
            pos2(side.left() + 26.0, base + 66.0),
            Align2::LEFT_TOP,
            &addr,
            11.5,
            mono(),
            SIDEBAR_FAINT,
        );
        let _ = is_mac;
    }

    /// Page title, one-line subtitle and a quiet LAN status on the right.
    pub(crate) fn draw_page_header(
        &self,
        painter: &egui::Painter,
        x0: f32,
        x1: f32,
        top: f32,
        title: &str,
        subtitle: &str,
    ) {
        paint_text(painter, pos2(x0, top), Align2::LEFT_TOP, title, 34.0, semibold(), TEXT);
        paint_text(
            painter,
            pos2(x0, top + 48.0),
            Align2::LEFT_TOP,
            subtitle,
            13.5,
            regular(),
            MUTED,
        );
        let n = self.peers.len();
        let status = if n == 0 {
            "等待设备加入".to_string()
        } else {
            format!("{n} 台设备在线")
        };
        let sw = text_width(painter, &status, 12.5, medium());
        let sx = x1 - sw;
        paint_text(
            painter,
            pos2(sx, top + 16.0),
            Align2::LEFT_CENTER,
            &status,
            12.5,
            medium(),
            MUTED,
        );
        let dot_color = if n == 0 { FAINT } else { GREEN };
        painter.circle_filled(pos2(sx - 11.0, top + 16.0), 3.0, dot_color);
    }

    pub(crate) fn page_top(&self) -> f32 {
        if cfg!(target_os = "macos") {
            46.0
        } else {
            58.0
        }
    }

    /// Make an otherwise-empty region draggable. Used on the top chrome and in
    /// the immersive screen stage. No interactive controls should overlap it.
    pub(crate) fn drag_region(&self, ui: &mut Ui, ctx: &Context, rect: Rect, id: Id) {
        if rect.width() <= 4.0 || rect.height() <= 4.0 {
            return;
        }
        let resp = ui.interact(rect, id, Sense::click_and_drag());
        if resp.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if resp.double_clicked() {
            let maxed = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maxed));
        }
    }

    pub(super) fn draw_window_controls(&self, ui: &mut Ui, ctx: &Context, full: Rect, dark: bool) {
        if cfg!(target_os = "macos") {
            return;
        }
        let painter = ui.painter().clone();
        let maxed = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let btn = vec2(38.0, 28.0);
        let top = full.top() + 8.0;
        let close = Rect::from_min_size(pos2(full.right() - 12.0 - btn.x, top), btn);
        let maxi = Rect::from_min_size(pos2(close.left() - btn.x - 2.0, top), btn);
        let mini = Rect::from_min_size(pos2(maxi.left() - btn.x - 2.0, top), btn);
        let base_fg = if dark { STAGE_MUTED } else { MUTED };
        let hover_bg = if dark { STAGE_SURFACE_HOVER } else { SURFACE };
        let hover_fg = if dark { STAGE_TEXT } else { TEXT };

        for (rect, icon, id, is_close) in [
            (mini, Icon::Minus, "win-min", false),
            (maxi, if maxed { Icon::Restore } else { Icon::Square }, "win-max", false),
            (close, Icon::Close, "win-close", true),
        ] {
            let resp = ui.interact(rect, Id::new(id), Sense::click());
            let hovered = resp.hovered();
            if hovered {
                let bg = if is_close { DANGER } else { hover_bg };
                painter.rect_filled(rect, 8, bg);
            }
            icons::paint_centered(
                &painter,
                icon,
                rect.center(),
                15.0,
                if hovered && is_close {
                    Color32::WHITE
                } else if hovered {
                    hover_fg
                } else {
                    base_fg
                },
                1.5,
            );
            if resp.clicked() {
                match id {
                    "win-min" => {
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                    }
                    "win-max" => {
                        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maxed));
                    }
                    _ => {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                }
            }
        }
    }

    pub(super) fn draw_resize_edges(&self, ui: &mut Ui, ctx: &Context, full: Rect) {
        if cfg!(target_os = "macos") {
            return;
        }
        let t = 5.0;
        let z = t;
        let zones: [(Rect, egui::ResizeDirection, &str); 8] = [
            (Rect::from_min_max(full.left_top(), pos2(full.left() + z, full.top() + z)), egui::ResizeDirection::NorthWest, "nw"),
            (Rect::from_min_max(pos2(full.left() + z, full.top()), pos2(full.right() - z, full.top() + t)), egui::ResizeDirection::North, "n"),
            (Rect::from_min_max(pos2(full.right() - z, full.top()), full.right_top()), egui::ResizeDirection::NorthEast, "ne"),
            (Rect::from_min_max(pos2(full.right() - t, full.top() + z), pos2(full.right(), full.bottom() - z)), egui::ResizeDirection::East, "e"),
            (Rect::from_min_max(pos2(full.right() - z, full.bottom() - z), full.right_bottom()), egui::ResizeDirection::SouthEast, "se"),
            (Rect::from_min_max(pos2(full.left() + z, full.bottom() - t), pos2(full.right() - z, full.bottom())), egui::ResizeDirection::South, "s"),
            (Rect::from_min_max(full.left_bottom(), pos2(full.left() + z, full.bottom() - z)), egui::ResizeDirection::SouthWest, "sw"),
            (Rect::from_min_max(pos2(full.left(), full.top() + z), pos2(full.left() + t, full.bottom() - z)), egui::ResizeDirection::West, "w"),
        ];
        for (rect, dir, name) in zones {
            let resp = ui.interact(rect, Id::new(("resize-edge", name)), Sense::click_and_drag());
            if resp.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
            }
        }
    }
}
