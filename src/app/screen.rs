use super::chrome::CONTENT_PAD;
use super::{MiraApp, Stage, ToastKind, TARGET_FPS};
use crate::icons::{self, Icon};
use crate::media::Quality;
use crate::model::Peer;
use crate::theme::*;
use crate::widgets::{
    self, fit_rect, ghost_button, hairline, icon_button, primary_button, pulsing_dots,
    secondary_button, segmented, spinner, stage_button,
};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, Context, CursorIcon, Id, Rect, Sense, Stroke, Ui,
};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StageAction {
    None,
    Stop,
    ToggleFullscreen,
    CopyAddress,
}

impl MiraApp {
    // =====================================================================
    // Idle screen page
    // =====================================================================

    pub(super) fn draw_screen_page(&mut self, ui: &mut Ui, ctx: &Context, main: Rect) {
        let painter = ui.painter().clone();
        let x0 = main.left() + CONTENT_PAD;
        let x1 = main.right() - CONTENT_PAD;
        let w = (x1 - x0).max(300.0);
        let top = self.page_top();
        self.draw_page_header(
            &painter,
            x0,
            x1,
            top,
            "屏幕共享",
            "高清直连，观看并直接操作对方电脑。",
        );
        let drag_right = if cfg!(target_os = "macos") {
            main.right() - 12.0
        } else {
            main.right() - 136.0
        };
        self.drag_region(
            ui,
            ctx,
            Rect::from_min_max(
                pos2(main.left(), main.top()),
                pos2(drag_right, main.top() + 36.0),
            ),
            Id::new("screen-drag"),
        );

        let content_top = top + 88.0;
        let gap = 40.0;
        let right_w = (w * 0.36).clamp(286.0, 340.0);
        let left_w = w - gap - right_w;
        let rx = x0 + left_w + gap;
        let bottom = main.bottom() - 28.0;

        // ---------- left: screen poster + settings --------------------------
        let has_monitor = self.monitors.iter().any(|m| m.index == self.monitor_idx);
        let tile_h = (left_w * 0.56).clamp(196.0, 320.0);
        let tile = Rect::from_min_size(pos2(x0, content_top), vec2(left_w, tile_h));
        let mut y = tile.bottom() + 22.0;

        if has_monitor {
            self.draw_screen_poster(&painter, tile);

            if self.monitors.len() > 1 {
                self.draw_monitor_picker(ui, ctx, x0, left_w, y);
                y += 38.0 + 12.0;
            }

            // quality row
            paint_text(
                &painter,
                pos2(x0, y + 19.0),
                Align2::LEFT_CENTER,
                "画质",
                12.5,
                medium(),
                MUTED,
            );
            let seg_w = (left_w - 52.0).clamp(240.0, 348.0);
            let seg_rect = Rect::from_min_size(pos2(x0 + 52.0, y), vec2(seg_w, 38.0));
            let labels = ["流畅 720p", "高清 1080p", "原画 原始"];
            let selected = Quality::ALL
                .iter()
                .position(|q| *q == self.quality)
                .unwrap_or(1);
            if let Some(idx) = segmented(ui, Id::new("quality-seg"), seg_rect, &labels, selected) {
                self.quality = Quality::ALL[idx];
            }
            y += 38.0 + 16.0;

            // CTA row
            let btn = Rect::from_min_size(pos2(x0, y), vec2(156.0, 46.0));
            let (label, icon, enabled) = if self.share_starting {
                ("正在准备…", None, false)
            } else {
                ("开始共享", Some((Icon::ArrowRight, false)), true)
            };
            let resp = primary_button(ui, Id::new("start-share"), btn, label, icon, enabled);
            if resp.clicked() {
                self.start_share();
            }
            let hint = if self.cfg.confirm_view {
                "远程控制前需经你确认"
            } else {
                "附近设备可直接控制"
            };
            let hx = btn.right() + 14.0;
            let icon_w = 15.0 + 6.0;
            if hx + icon_w + text_width(&painter, hint, 12.0, regular()) <= x1 + 2.0 {
                icons::paint_centered(
                    &painter,
                    if self.cfg.confirm_view { Icon::Lock } else { Icon::Eye },
                    pos2(hx + 7.5, btn.center().y),
                    14.0,
                    MUTED,
                    1.5,
                );
                paint_text(
                    &painter,
                    pos2(hx + icon_w, btn.center().y),
                    Align2::LEFT_CENTER,
                    hint,
                    12.0,
                    regular(),
                    MUTED,
                );
            }
        } else {
            // Permission / no-monitor state, still useful rather than a dead end.
            painter.rect_filled(tile, 18, Color32::from_rgb(0xEC, 0xEB, 0xE3));
            let c = tile.center();
            let tile_icon = Rect::from_center_size(pos2(c.x, c.y - 30.0), vec2(48.0, 48.0));
            painter.rect_filled(tile_icon, 14, FIELD);
            icons::paint_centered(&painter, Icon::Warning, tile_icon.center(), 22.0, MUTED, 1.7);
            paint_text(
                &painter,
                pos2(c.x, c.y + 10.0),
                Align2::CENTER_TOP,
                "无法读取屏幕",
                16.0,
                semibold(),
                TEXT,
            );
            let msg = self
                .monitor_error
                .clone()
                .unwrap_or_else(|| "请在系统设置中允许 Mira 录制屏幕。".into());
            let msg = fit_text(&painter, &msg, 12.5, regular(), left_w - 36.0);
            paint_text(
                &painter,
                pos2(c.x, c.y + 38.0),
                Align2::CENTER_TOP,
                &msg,
                12.5,
                regular(),
                MUTED,
            );
            let b = Rect::from_min_size(pos2(x0, tile.bottom() + 24.0), vec2(116.0, 42.0));
            let retry = secondary_button(ui, Id::new("retry-monitors"), b, "重新检测", None, true);
            if retry.clicked() {
                self.load_monitors();
            }
            paint_text(
                &painter,
                pos2(b.right() + 14.0, b.center().y),
                Align2::LEFT_CENTER,
                "首次使用会请求屏幕录制权限",
                12.0,
                regular(),
                MUTED,
            );
            let _ = y;
        }

        // ---------- right: nearby devices ------------------------------------
        self.draw_nearby_peers(ui, ctx, rx, content_top, right_w, bottom);
    }

    fn draw_screen_poster(&self, painter: &egui::Painter, tile: Rect) {
        painter.rect_filled(tile, 18, Color32::from_rgb(0x1A, 0x1F, 0x19));
        painter.rect_stroke(
            tile,
            18,
            Stroke::new(1.0, Color32::from_rgb(0x2C, 0x33, 0x2A)),
            egui::StrokeKind::Inside,
        );

        // Top-left caption.
        let cap_x = tile.left() + 22.0;
        let cap_y = tile.top() + 24.0;
        painter.circle_filled(pos2(cap_x + 3.0, cap_y), 3.0, LIME);
        paint_text(
            painter,
            pos2(cap_x + 13.0, cap_y),
            Align2::LEFT_CENTER,
            "屏幕预览",
            11.5,
            medium(),
            STAGE_MUTED,
        );

        // Abstract desktop window in the middle — flat shapes, no gradients.
        let win = Rect::from_center_size(
            pos2(tile.center().x, tile.center().y - 14.0),
            vec2(tile.width() * 0.62, tile.height() * 0.48),
        );
        painter.rect_filled(win, 12, Color32::from_rgb(0x24, 0x2B, 0x23));
        painter.rect_stroke(
            win,
            12,
            Stroke::new(1.0, Color32::from_rgb(0x3B, 0x46, 0x38)),
            egui::StrokeKind::Inside,
        );

        // window chrome dots
        for (i, color) in [
            Color32::from_rgb(0x4B, 0x57, 0x49),
            Color32::from_rgb(0x4B, 0x57, 0x49),
            LIME,
        ]
        .iter()
        .enumerate()
        {
            painter.circle_filled(
                pos2(win.left() + 14.0 + i as f32 * 9.0, win.top() + 10.0),
                2.1,
                *color,
            );
        }

        // mini sidebar
        let sb = Rect::from_min_max(
            pos2(win.left() + 8.0, win.top() + 22.0),
            pos2(win.left() + 8.0 + win.width() * 0.23, win.bottom() - 8.0),
        );
        painter.rect_filled(sb, 5, Color32::from_rgb(0x2B, 0x34, 0x2B));
        let bar_col = Color32::from_rgb(0x44, 0x50, 0x42);
        for i in 0..3 {
            let bw = sb.width() * if i == 0 { 0.62 } else { 0.5 };
            let b = Rect::from_min_size(
                pos2(sb.left() + 5.0, sb.top() + 7.0 + i as f32 * 9.0),
                vec2(bw, 3.0),
            );
            painter.rect_filled(b, 1.5, if i == 0 { LIME } else { bar_col });
        }

        // mini main content
        let cx = sb.right() + win.width() * 0.07;
        let cw = win.right() - 10.0 - cx;
        let pill = Rect::from_min_size(
            pos2(cx, win.top() + 26.0),
            vec2((cw * 0.34).max(18.0), 7.0),
        );
        painter.rect_filled(pill, 3.5, LIME);
        for i in 0..3 {
            let frac = [0.92, 0.72, 0.55][i];
            let by = win.top() + 42.0 + i as f32 * 10.0;
            if by + 3.0 < win.bottom() - 6.0 {
                painter.rect_filled(
                    Rect::from_min_size(pos2(cx, by), vec2(cw * frac, 3.5)),
                    1.75,
                    Color32::from_rgb(0x44, 0x50, 0x42),
                );
            }
        }

        // Bottom metadata.
        let m = self
            .monitors
            .iter()
            .find(|m| m.index == self.monitor_idx)
            .or_else(|| self.monitors.first());
        let (name, dims) = match m {
            Some(m) => (m.name.clone(), format!("{} × {}  ·  就绪", m.width, m.height)),
            None => ("未选择显示器".to_string(), "—".to_string()),
        };
        let name = fit_text(painter, &name, 14.5, semibold(), tile.width() - 44.0);
        paint_text(
            painter,
            pos2(tile.left() + 22.0, tile.bottom() - 48.0),
            Align2::LEFT_TOP,
            &name,
            14.5,
            semibold(),
            STAGE_TEXT,
        );
        paint_text(
            painter,
            pos2(tile.left() + 22.0, tile.bottom() - 25.0),
            Align2::LEFT_TOP,
            &dims,
            11.5,
            regular(),
            STAGE_MUTED,
        );
    }

    fn draw_monitor_picker(&mut self, ui: &mut Ui, ctx: &Context, x0: f32, left_w: f32, y: f32) {
        let painter = ui.painter().clone();
        paint_text(
            &painter,
            pos2(x0, y + 16.0),
            Align2::LEFT_CENTER,
            "显示器",
            12.0,
            medium(),
            MUTED,
        );
        let mut cursor = x0 + 50.0;
        let limit = x0 + left_w;
        let mut choose: Option<usize> = None;
        let monitors = self.monitors.clone();
        let selected = self.monitor_idx;
        for m in monitors {
            let w_target = (limit - cursor).max(0.0);
            if w_target < 52.0 {
                break;
            }
            let label = fit_text(&painter, &m.name, 12.0, medium(), (w_target.min(168.0)) - 22.0);
            let cw = (text_width(&painter, &label, 12.0, medium()) + 24.0).min(w_target);
            let rect = Rect::from_min_size(pos2(cursor, y), vec2(cw, 32.0));
            let resp = ui.interact(rect, Id::new(("monitor-pick", m.index)), Sense::click());
            let is_sel = m.index == selected;
            if resp.hovered() && !is_sel {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
                painter.rect_filled(rect, 9, SURFACE);
            }
            if is_sel {
                painter.rect_filled(rect, 9, INK);
            }
            paint_text(
                &painter,
                rect.center(),
                Align2::CENTER_CENTER,
                &label,
                12.0,
                if is_sel { semibold() } else { medium() },
                if is_sel { Color32::from_rgb(0xF5, 0xF5, 0xEE) } else { MUTED },
            );
            if resp.clicked() && !is_sel {
                choose = Some(m.index);
            }
            cursor += cw + 6.0;
        }
        if let Some(idx) = choose {
            self.monitor_idx = idx;
        }
    }

    fn draw_nearby_peers(
        &mut self,
        ui: &mut Ui,
        ctx: &Context,
        rx: f32,
        top: f32,
        right_w: f32,
        bottom: f32,
    ) {
        let painter = ui.painter().clone();
        paint_text(
            &painter,
            pos2(rx, top + 8.0),
            Align2::LEFT_CENTER,
            "附近设备",
            14.0,
            semibold(),
            TEXT,
        );
        let add_rect = Rect::from_min_size(pos2(rx + right_w - 88.0, top - 6.0), vec2(88.0, 30.0));
        let add = ghost_button(
            ui,
            Id::new("add-device-screen"),
            add_rect,
            "添加设备",
            Some((Icon::Plus, true)),
            TEXT,
            true,
        );
        if add.clicked() {
            self.open_connect_dialog();
        }

        paint_text(
            &painter,
            pos2(rx, top + 31.0),
            Align2::LEFT_TOP,
            "对方开始共享后，点击控制",
            12.0,
            regular(),
            MUTED,
        );

        let rows_top = top + 58.0;
        let rows_bottom = bottom;
        if self.peers.is_empty() {
            let area = Rect::from_min_max(pos2(rx, rows_top), pos2(rx + right_w, rows_bottom));
            let cy = (area.center().y - 18.0).max(area.top() + 84.0).min(area.bottom() - 80.0);
            let tile = Rect::from_center_size(pos2(area.center().x, cy - 46.0), vec2(48.0, 48.0));
            painter.rect_filled(tile, 14, SURFACE);
            icons::paint_centered(&painter, Icon::Screen, tile.center(), 22.0, MUTED, 1.6);
            paint_text(
                &painter,
                pos2(area.center().x, cy + 12.0),
                Align2::CENTER_TOP,
                "还没有附近设备",
                14.0,
                medium(),
                TEXT,
            );
            paint_text(
                &painter,
                pos2(area.center().x, cy + 37.0),
                Align2::CENTER_TOP,
                "在同一 Wi-Fi 下打开 Mira，或手动添加地址。",
                12.0,
                regular(),
                MUTED,
            );
            return;
        }

        let rows_rect = Rect::from_min_max(pos2(rx, rows_top), pos2(rx + right_w, rows_bottom));
        if rows_rect.height() < 24.0 {
            return;
        }
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(rows_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("mira-peers-scroll")
                    .auto_shrink([false, false])
                    .max_height(rows_rect.height())
                    .scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                    )
                    .show(ui, |ui| {
                        ui.set_width(right_w);
                        let mut watch_peer: Option<Peer> = None;
                        let peers = self.peers.clone();
                        for (i, peer) in peers.iter().enumerate() {
                            let (row, _) = ui.allocate_exact_size(vec2(right_w, 68.0), Sense::hover());
                            let painter = ui.painter().clone();
                            if i == 0 {
                                hairline(&painter, row.left(), row.right(), row.top() + 0.5, LINE);
                            }
                            let tile = Rect::from_min_size(
                                pos2(row.left(), row.top() + 15.0),
                                vec2(38.0, 38.0),
                            );
                            painter.rect_filled(tile, 11, SURFACE);
                            icons::paint_centered(
                                &painter,
                                match peer.platform {
                                    crate::model::Platform::Macos => Icon::Laptop,
                                    crate::model::Platform::Windows => Icon::Windows,
                                    _ => Icon::Screen,
                                },
                                tile.center(),
                                19.0,
                                INK,
                                1.6,
                            );
                            let name = fit_text(&painter, &peer.name, 14.0, semibold(), right_w - 50.0 - 86.0);
                            paint_text(
                                &painter,
                                pos2(row.left() + 50.0, row.top() + 14.0),
                                Align2::LEFT_TOP,
                                &name,
                                14.0,
                                semibold(),
                                TEXT,
                            );
                            let dot = if peer.sharing { GREEN } else { FAINT };
                            painter.circle_filled(pos2(row.left() + 54.0, row.top() + 42.0), 2.8, dot);
                            let sub = if peer.sharing {
                                "正在共享 · 可远程控制"
                            } else {
                                "未共享屏幕"
                            };
                            paint_text(
                                &painter,
                                pos2(row.left() + 63.0, row.top() + 42.0),
                                Align2::LEFT_CENTER,
                                sub,
                                11.5,
                                regular(),
                                if peer.sharing { GREEN } else { MUTED },
                            );

                            let btn = Rect::from_min_size(
                                pos2(row.right() - 76.0, row.center().y - 16.0),
                                vec2(76.0, 32.0),
                            );
                            let view = secondary_button(
                                ui,
                                Id::new(("watch-peer", &peer.id)),
                                btn,
                                "控制",
                                Some((Icon::Play, true)),
                                true,
                            );
                            let view = view.on_hover_text(if peer.sharing {
                                format!("观看并直接操作 {} 的电脑", peer.name)
                            } else {
                                format!("{} 尚未开始共享，点击可重试", peer.name)
                            });
                            if view.clicked() {
                                watch_peer = Some(peer.clone());
                            }
                            hairline(&painter, row.left(), row.right(), row.bottom() - 0.5, LINE_SOFT);
                        }
                        if let Some(p) = watch_peer {
                            self.start_watch(p);
                        }
                    });
            },
        );
    }

    // =====================================================================
    // Immersive stage: sharing or watching
    // =====================================================================

    pub(super) fn draw_stage(&mut self, ui: &mut Ui, ctx: &Context, full: Rect) {
        let stage = self.stage.clone();
        let Some(mut action) = self.draw_stage_inner(ui, ctx, full, &stage) else {
            return;
        };
        if action == StageAction::CopyAddress {
            ctx.copy_text(self.local_addr());
            self.toast("本机地址已复制", ToastKind::Ok);
            action = StageAction::None;
        }
        match action {
            StageAction::Stop => self.stop_stage(ctx),
            StageAction::ToggleFullscreen => {
                let on = !self.fullscreen;
                self.set_fullscreen(ctx, on);
            }
            _ => {}
        }
    }

    fn draw_stage_inner(
        &mut self,
        ui: &mut Ui,
        ctx: &Context,
        full: Rect,
        stage: &Stage,
    ) -> Option<StageAction> {
        let painter = ui.painter().clone();
        painter.rect_filled(full, 0.0, STAGE_BG);
        let is_mac = cfg!(target_os = "macos");
        let fullscreen = self.fullscreen;
        let left = if is_mac && !fullscreen { 92.0 } else { 32.0 };
        let control_reserve = if fullscreen {
            0.0
        } else if is_mac {
            0.0
        } else {
            138.0
        };
        let right = full.right() - 32.0 - control_reserve;
        let bar_top = 20.0;
        let bar_h = 36.0;
        let bar_cy = bar_top + bar_h / 2.0;
        let now = ctx.input(|i| i.time);

        // Close the screen switcher on a click outside it. The toggle button
        // itself is excluded so its own click can toggle the menu closed.
        if self.screen_menu_open {
            let click = ctx.input(|i| {
                if i.pointer.any_click() {
                    i.pointer.interact_pos()
                } else {
                    None
                }
            });
            if let Some(pos) = click {
                if !self.screen_menu_rect.contains(pos)
                    && !self.screen_menu_button_rect.contains(pos)
                {
                    self.screen_menu_open = false;
                    self.screen_menu_rect = Rect::NOTHING;
                    // The click that dismisses the switcher must not fall through
                    // onto the remote desktop and click there.
                    self.suppress_remote_pointer_once = true;
                    self.suppress_remote_keys_once = true;
                }
            }
        }

        let mut action = StageAction::None;

        // Back/leave button (shared by all stage modes).
        let back_rect = Rect::from_min_size(pos2(left, bar_top), vec2(bar_h, bar_h));
        let back = icon_button(
            ui,
            Id::new("stage-back"),
            back_rect,
            Icon::ArrowLeft,
            STAGE_TEXT,
            STAGE_SURFACE,
            STAGE_SURFACE_HOVER,
            Some(STAGE_LINE),
            true,
        );
        let back = back.on_hover_text(match stage {
            Stage::Sharing { .. } => "停止共享并返回",
            _ => "断开并返回",
        });
        if back.clicked() {
            action = StageAction::Stop;
        }

        let title_x = left + bar_h + 14.0;
        let mut title_end = title_x;
        let mut drag_right_limit = right - 20.0;

        match stage {
            Stage::Sharing { quality, viewers, .. } => {
                let t = paint_text(
                    &painter,
                    pos2(title_x, bar_cy),
                    Align2::LEFT_CENTER,
                    "正在共享",
                    15.5,
                    semibold(),
                    STAGE_TEXT,
                );
                title_end = t.right();
                let status = if *viewers == 0 {
                    "等待远程连接".to_string()
                } else if *viewers == 1 {
                    "1 人正在观看 · 允许控制".to_string()
                } else {
                    format!("{viewers} 人正在观看 · 允许控制")
                };
                let sx = title_end + 16.0;
                let dot_color = if *viewers == 0 { STAGE_FAINT } else { GREEN_STAGE };
                painter.circle_filled(pos2(sx, bar_cy), 3.2, dot_color);
                paint_text(
                    &painter,
                    pos2(sx + 10.0, bar_cy),
                    Align2::LEFT_CENTER,
                    &status,
                    12.5,
                    regular(),
                    STAGE_MUTED,
                );
                title_end = sx + 10.0 + text_width(&painter, &status, 12.5, regular());

                // right: quality chip + stop
                let stop_rect = Rect::from_min_size(pos2(right - 112.0, bar_top), vec2(112.0, bar_h));
                let stop = stage_button(
                    ui,
                    Id::new("stage-stop-share"),
                    stop_rect,
                    "停止共享",
                    Some((Icon::Stop, true)),
                    true,
                    false,
                );
                if stop.clicked() {
                    action = StageAction::Stop;
                }
                let chip = format!("{} · {} fps", quality.label(), TARGET_FPS);
                let cw = text_width(&painter, &chip, 12.0, medium()) + 24.0;
                let cr = Rect::from_min_size(
                    pos2(stop_rect.left() - 10.0 - cw, bar_top + 4.0),
                    vec2(cw, 28.0),
                );
                painter.rect_filled(cr, 8, STAGE_SURFACE);
                paint_text(
                    &painter,
                    cr.center(),
                    Align2::CENTER_CENTER,
                    &chip,
                    12.0,
                    medium(),
                    STAGE_MUTED,
                );
                drag_right_limit = cr.left() - 12.0;

                // On macOS the controlled machine must grant Accessibility.
                // A quiet amber reminder sits next to the status until granted.
                let permission_denied = self.debug.is_none()
                    && crate::input::permission() == crate::input::InputPermission::Denied;
                if permission_denied {
                    let avail = (cr.left() - 22.0 - (title_end + 22.0) - 76.0).max(0.0);
                    if avail > 56.0 {
                        let wx = title_end + 22.0;
                        painter.circle_filled(pos2(wx + 3.0, bar_cy), 3.0, AMBER);
                        let full_msg = "未开启辅助功能权限，对方无法控制";
                        let label = fit_text(&painter, full_msg, 12.0, regular(), avail);
                        let tw = text_width(&painter, &label, 12.0, regular());
                        paint_text(
                            &painter,
                            pos2(wx + 12.0, bar_cy),
                            Align2::LEFT_CENTER,
                            &label,
                            12.0,
                            regular(),
                            Color32::from_rgb(0xE6, 0xC3, 0x82),
                        );
                        let gr = Rect::from_min_size(
                            pos2(wx + 22.0 + tw, bar_top + 4.0),
                            vec2(64.0, 28.0),
                        );
                        let go = stage_button(
                            ui,
                            Id::new("stage-open-permission"),
                            gr,
                            "去开启",
                            None,
                            true,
                            false,
                        );
                        if go.clicked() {
                            crate::input::request_permission();
                            self.toast(
                                "请在 系统设置 → 隐私与安全性 → 辅助功能 中允许 Mira，然后重试",
                                ToastKind::Info,
                            );
                        }
                        title_end = gr.right();
                    }
                }
            }
            Stage::WatchWaiting { peer_name } => {
                let t = paint_text(
                    &painter,
                    pos2(title_x, bar_cy),
                    Align2::LEFT_CENTER,
                    "准备控制",
                    15.5,
                    semibold(),
                    STAGE_TEXT,
                );
                title_end = t.right();
                let cancel_rect = Rect::from_min_size(pos2(right - 88.0, bar_top), vec2(88.0, bar_h));
                let mut nx = title_end + 12.0;
                painter.circle_filled(pos2(nx + 2.0, bar_cy), 1.7, STAGE_FAINT);
                nx += 12.0;
                let peer = fit_text(
                    &painter,
                    peer_name,
                    13.0,
                    regular(),
                    (cancel_rect.left() - 18.0 - nx).max(40.0),
                );
                let p = paint_text(
                    &painter,
                    pos2(nx, bar_cy),
                    Align2::LEFT_CENTER,
                    &peer,
                    13.0,
                    regular(),
                    STAGE_MUTED,
                );
                title_end = p.right();
                drag_right_limit = cancel_rect.left() - 12.0;
                let cancel = stage_button(
                    ui,
                    Id::new("stage-cancel-watch"),
                    cancel_rect,
                    "取消",
                    Some((Icon::Close, true)),
                    true,
                    false,
                );
                if cancel.clicked() {
                    action = StageAction::Stop;
                }
            }
            Stage::Watching { peer_name, .. } => {
                // Right-hand controls, laid out from the right edge.
                let disconnect_rect = Rect::from_min_size(pos2(right - 88.0, bar_top), vec2(88.0, bar_h));
                let fs_rect = Rect::from_min_size(
                    pos2(disconnect_rect.left() - 8.0 - bar_h, bar_top),
                    vec2(bar_h, bar_h),
                );
                let control_rect = Rect::from_min_size(
                    pos2(fs_rect.left() - 8.0 - 98.0, bar_top),
                    vec2(98.0, bar_h),
                );
                let menu_btn_rect = Rect::from_min_size(
                    pos2(control_rect.left() - 8.0 - 118.0, bar_top),
                    vec2(118.0, bar_h),
                );
                self.screen_menu_button_rect = menu_btn_rect;
                drag_right_limit = menu_btn_rect.left() - 12.0;

                let prefix = if self.control_enabled {
                    "正在控制"
                } else {
                    "正在观看"
                };
                let label = format!("{prefix} · {peer_name}");
                let max_w = (menu_btn_rect.left() - 18.0 - title_x).max(100.0);
                let label = fit_text(&painter, &label, 15.5, semibold(), max_w);
                let t = paint_text(
                    &painter,
                    pos2(title_x, bar_cy),
                    Align2::LEFT_CENTER,
                    &label,
                    15.5,
                    semibold(),
                    STAGE_TEXT,
                );
                title_end = t.right();

                // 1) screen switcher
                let menu = stage_button(
                    ui,
                    Id::new("stage-screen-menu"),
                    menu_btn_rect,
                    "切换屏幕",
                    Some((Icon::ChevronDown, false)),
                    true,
                    false,
                );
                if menu.clicked() {
                    self.screen_menu_open = !self.screen_menu_open;
                    if self.screen_menu_open {
                        self.release_remote_buttons();
                    } else {
                        self.screen_menu_rect = Rect::NOTHING;
                    }
                }
                let menu = menu.on_hover_text("在本机与其它正在共享的设备之间切换");

                // 2) control on/off pill (status + toggle in one flat control)
                let ctrl = ui.interact(
                    control_rect,
                    Id::new("stage-control-toggle"),
                    Sense::click(),
                );
                if ctrl.hovered() {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                let ctrl_bg = if ctrl.hovered() {
                    STAGE_SURFACE_HOVER
                } else {
                    STAGE_SURFACE
                };
                painter.rect_filled(control_rect, 11, ctrl_bg);
                painter.rect_stroke(
                    control_rect,
                    11,
                    Stroke::new(1.0, if self.control_enabled { Color32::from_rgb(0x4A, 0x5C, 0x38) } else { STAGE_LINE }),
                    egui::StrokeKind::Inside,
                );
                painter.circle_filled(
                    pos2(control_rect.left() + 15.0, bar_cy),
                    3.4,
                    if self.control_enabled { LIME } else { STAGE_FAINT },
                );
                paint_text(
                    &painter,
                    pos2(control_rect.left() + 25.0, bar_cy),
                    Align2::LEFT_CENTER,
                    if self.control_enabled { "控制中" } else { "仅观看" },
                    12.5,
                    medium(),
                    if self.control_enabled { STAGE_TEXT } else { STAGE_MUTED },
                );
                let ctrl = ctrl.on_hover_text(if self.control_enabled {
                    "正在控制对方：点击切回仅观看"
                } else {
                    "仅观看：点击开启远程控制"
                });
                if ctrl.clicked() {
                    self.control_enabled = !self.control_enabled;
                    self.last_remote_pointer = None;
                    if !self.control_enabled {
                        self.release_remote_buttons();
                    }
                }
                let _ = menu;

                // 3) fullscreen
                let fs = icon_button(
                    ui,
                    Id::new("stage-fullscreen"),
                    fs_rect,
                    if fullscreen { Icon::Collapse } else { Icon::Fullscreen },
                    STAGE_TEXT,
                    STAGE_SURFACE,
                    STAGE_SURFACE_HOVER,
                    Some(STAGE_LINE),
                    true,
                );
                let fs = fs.on_hover_text(if fullscreen {
                    "退出全屏 (Esc)"
                } else {
                    "全屏观看 (F11)"
                });
                if fs.clicked() {
                    action = StageAction::ToggleFullscreen;
                }

                // 4) disconnect
                let disc = stage_button(
                    ui,
                    Id::new("stage-disconnect"),
                    disconnect_rect,
                    "断开",
                    Some((Icon::Close, true)),
                    true,
                    false,
                );
                if disc.clicked() {
                    action = StageAction::Stop;
                }
            }
            Stage::None => {}
        }

        // Draggable empty space between the title and the right-hand controls.
        if !fullscreen {
            let drag_left = (title_end + 24.0).max(left + bar_h + 14.0);
            self.drag_region(
                ui,
                ctx,
                Rect::from_min_max(
                    pos2(drag_left, 8.0),
                    pos2(drag_right_limit.max(drag_left + 1.0), 48.0),
                ),
                Id::new("stage-drag"),
            );
        }

        // ---------- content ---------------------------------------------------
        let area_top = 76.0;
        let area_bottom = full.bottom() - 46.0;
        match stage {
            Stage::Sharing {
                monitor_name,
                width: _,
                height: _,
                quality,
                viewers: _,
            } => {
                let bounds = Rect::from_min_max(
                    pos2(32.0, area_top),
                    pos2(full.right() - 32.0, area_bottom),
                );
                if let Some(tex) = &self.preview_tex {
                    let ts = tex.size_vec2();
                    let target = fit_rect(ts, bounds);
                    egui::Image::new(egui::load::SizedTexture::new(tex.id(), target.size()))
                        .corner_radius(egui::CornerRadius::same(12))
                        .paint_at(ui, target);
                    painter.rect_stroke(
                        target,
                        12,
                        Stroke::new(1.0, STAGE_LINE),
                        egui::StrokeKind::Inside,
                    );
                } else {
                    let c = bounds.center();
                    spinner(&painter, pos2(c.x, c.y - 14.0), 13.0, STAGE_MUTED, 2.0, now);
                    paint_text(
                        &painter,
                        pos2(c.x, c.y + 18.0),
                        Align2::CENTER_CENTER,
                        "正在准备屏幕画面…",
                        13.5,
                        regular(),
                        STAGE_MUTED,
                    );
                }
                // quiet metadata at the bottom
                let meta = format!("{monitor_name}  ·  {} {}", quality.label(), quality.detail());
                let meta = fit_text(&painter, &meta, 12.0, regular(), full.width() - 360.0);
                paint_text(
                    &painter,
                    pos2(32.0, full.bottom() - 26.0),
                    Align2::LEFT_CENTER,
                    &meta,
                    12.0,
                    regular(),
                    STAGE_MUTED,
                );
                // address, click to copy
                let addr = self.local_addr();
                let aw = text_width(&painter, &addr, 12.0, mono());
                let copy_rect = Rect::from_center_size(
                    pos2(full.right() - 32.0 - 12.0, full.bottom() - 26.0),
                    vec2(24.0, 24.0),
                );
                let copy = icon_button(
                    ui,
                    Id::new("stage-copy-addr"),
                    copy_rect,
                    Icon::Copy,
                    STAGE_MUTED,
                    Color32::TRANSPARENT,
                    STAGE_SURFACE,
                    None,
                    true,
                );
                if copy.hovered() {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                if copy.clicked() {
                    action = StageAction::CopyAddress;
                }
                paint_text(
                    &painter,
                    pos2(copy_rect.left() - 6.0, full.bottom() - 26.0),
                    Align2::RIGHT_CENTER,
                    &addr,
                    12.0,
                    mono(),
                    STAGE_MUTED,
                );
                paint_text(
                    &painter,
                    pos2(copy_rect.left() - 12.0 - aw - 10.0, full.bottom() - 26.0),
                    Align2::RIGHT_CENTER,
                    "本机地址",
                    11.5,
                    regular(),
                    STAGE_FAINT,
                );
            }
            Stage::WatchWaiting { peer_name } => {
                let c = pos2(full.center().x, full.center().y - 6.0);
                let tile = Rect::from_center_size(pos2(c.x, c.y - 66.0), vec2(76.0, 76.0));
                painter.rect_filled(tile, 22, STAGE_SURFACE);
                painter.rect_stroke(
                    tile,
                    22,
                    Stroke::new(1.0, STAGE_LINE),
                    egui::StrokeKind::Inside,
                );
                icons::paint_centered(&painter, Icon::Screen, tile.center(), 32.0, STAGE_MUTED, 1.7);
                let title = format!("等待 {peer_name} 允许控制");
                let title = fit_text(&painter, &title, 22.0, semibold(), full.width() - 120.0);
                paint_text(
                    &painter,
                    pos2(c.x, c.y + 14.0),
                    Align2::CENTER_CENTER,
                    &title,
                    22.0,
                    semibold(),
                    STAGE_TEXT,
                );
                paint_text(
                    &painter,
                    pos2(c.x, c.y + 50.0),
                    Align2::CENTER_CENTER,
                    "对方同意后，屏幕会立刻出现在这里，你可以直接操作",
                    13.0,
                    regular(),
                    STAGE_MUTED,
                );
                pulsing_dots(&painter, pos2(c.x, c.y + 90.0), LIME, now);
                let cancel_rect = Rect::from_center_size(pos2(c.x, c.y + 140.0), vec2(110.0, 38.0));
                let cancel = stage_button(
                    ui,
                    Id::new("stage-cancel-waiting"),
                    cancel_rect,
                    "取消请求",
                    None,
                    true,
                    false,
                );
                if cancel.clicked() {
                    action = StageAction::Stop;
                }
            }
            Stage::Watching { .. } => {
                let bounds = Rect::from_min_max(
                    pos2(24.0, area_top),
                    pos2(full.right() - 24.0, area_bottom),
                );
                if let Some(tex) = &self.remote_tex {
                    let ts = tex.resolution_vec2();
                    let target = fit_rect(ts, bounds);
                    egui::Image::new(egui::load::SizedTexture::new(tex.id(), target.size()))
                        .corner_radius(egui::CornerRadius::same(10))
                        .paint_at(ui, target);
                    painter.rect_stroke(
                        target,
                        10,
                        Stroke::new(1.0, STAGE_LINE),
                        egui::StrokeKind::Inside,
                    );
                    self.view_rect = Some(target);

                    // Forward this frame's mouse/keyboard activity to the
                    // controlled machine. It also hides the local cursor and
                    // releases held buttons when control is turned off.
                    self.handle_remote_input(ctx, target);

                    // The local pointer marker is painted last so it sits above
                    // the video; it makes control feel immediate even before
                    // the remote cursor appears in the next frame.
                    let cursor_visible = self.control_enabled
                        && !self.screen_menu_open
                        && self.incoming.is_empty()
                        && self.connect.is_none();
                    if cursor_visible {
                        if let Some(pos) = ctx.input(|i| i.pointer.latest_pos()) {
                            if target.contains(pos) {
                                painter.circle_filled(pos, 7.0, LIME);
                                painter.circle_stroke(
                                    pos,
                                    7.0,
                                    Stroke::new(1.8, Color32::from_rgb(0x10, 0x14, 0x0E)),
                                );
                                painter.circle_filled(pos, 1.8, Color32::from_rgb(0x10, 0x14, 0x0E));
                            }
                        }
                    }
                } else {
                    self.view_rect = None;
                    let c = bounds.center();
                    spinner(&painter, pos2(c.x, c.y - 14.0), 13.0, STAGE_MUTED, 2.0, now);
                    paint_text(
                        &painter,
                        pos2(c.x, c.y + 18.0),
                        Align2::CENTER_CENTER,
                        if let Some(err) = &self.remote_error {
                            err.as_str()
                        } else {
                            "已连接，等待第一帧画面…"
                        },
                        13.5,
                        regular(),
                        STAGE_MUTED,
                    );
                }

                // Bottom-left live stats (measured from actual decoded frames).
                let fps = self.measured_fps();
                let mut bits: Vec<String> = Vec::new();
                bits.push(if self.control_enabled {
                    "控制中".to_string()
                } else {
                    "仅观看".to_string()
                });
                if let Some((w, h)) = self.remote_size {
                    bits.push(format!("{w} × {h}"));
                }
                if let Some(fps) = fps {
                    bits.push(format!("{fps} fps"));
                }
                let stats = bits.join("  ·  ");
                painter.circle_filled(
                    pos2(38.0, full.bottom() - 26.0),
                    3.2,
                    if self.control_enabled { LIME } else { STAGE_FAINT },
                );
                paint_text(
                    &painter,
                    pos2(48.0, full.bottom() - 26.0),
                    Align2::LEFT_CENTER,
                    &stats,
                    12.0,
                    medium(),
                    STAGE_MUTED,
                );
                if fullscreen {
                    paint_text(
                        &painter,
                        pos2(full.right() - 32.0, full.bottom() - 26.0),
                        Align2::RIGHT_CENTER,
                        "Esc 退出全屏",
                        11.5,
                        regular(),
                        STAGE_FAINT,
                    );
                } else if !self.control_enabled {
                    paint_text(
                        &painter,
                        pos2(full.right() - 32.0, full.bottom() - 26.0),
                        Align2::RIGHT_CENTER,
                        "已切回仅观看 · 关闭本地鼠标输入",
                        11.5,
                        regular(),
                        STAGE_FAINT,
                    );
                }
            }
            Stage::None => {}
        }

        if self.screen_menu_open && matches!(stage, Stage::Watching { .. }) {
            self.draw_screen_switcher(ctx, full, bar_top + bar_h + 10.0, right);
        }

        // Native-feeling Windows/Linux window controls on top of the dark stage
        // (macOS keeps its real traffic lights throughout).
        if !fullscreen {
            self.draw_window_controls(ui, ctx, full, true);
            self.draw_resize_edges(ui, ctx, full);
        }

        Some(action)
    }

    /// Top-bar screen switcher. Lets the viewer jump between the local screen
    /// and any peer that is currently sharing, without leaving the stage.
    fn draw_screen_switcher(&mut self, ctx: &Context, full: Rect, y: f32, right: f32) {
        let menu_w = 304.0;
        let x = (right - menu_w).clamp(full.left() + 16.0, (full.right() - menu_w - 16.0).max(full.left() + 16.0));
        let peers = self.peers.clone();
        let current = self.current_watch_peer();
        let mut choice: Option<MenuChoice> = None;

        let area = egui::Area::new(Id::new("mira-screen-switcher"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos2(x, y))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(STAGE_SURFACE)
                    .corner_radius(egui::CornerRadius::same(14))
                    .inner_margin(egui::Margin::same(8))
                    .stroke(Stroke::new(1.0, STAGE_LINE))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 12],
                        blur: 34,
                        spread: 0,
                        color: Color32::from_black_alpha(95),
                    })
                    .show(ui, |ui| {
                        ui.set_width(288.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if menu_row(
                            ui,
                            Icon::Laptop,
                            "本机屏幕",
                            "退出远程画面，回到本机",
                            false,
                            true,
                        ) {
                            choice = Some(MenuChoice::Local);
                        }

                        let (r, _) = ui.allocate_exact_size(vec2(288.0, 27.0), Sense::hover());
                        let p = ui.painter().clone();
                        hairline(&p, r.left() + 10.0, r.right() - 10.0, r.top() + 1.0, STAGE_LINE);
                        paint_text(
                            &p,
                            pos2(r.left() + 12.0, r.center().y + 3.0),
                            Align2::LEFT_CENTER,
                            "正在共享的设备",
                            11.0,
                            medium(),
                            STAGE_FAINT,
                        );

                        let shared: Vec<Peer> = peers.into_iter().filter(|p| p.sharing).collect();
                        if shared.is_empty() {
                            let (r, _) = ui.allocate_exact_size(vec2(288.0, 46.0), Sense::hover());
                            paint_text(
                                ui.painter(),
                                pos2(r.left() + 12.0, r.center().y),
                                Align2::LEFT_CENTER,
                                "暂无正在共享的设备",
                                12.5,
                                regular(),
                                STAGE_MUTED,
                            );
                        }
                        for peer in shared {
                            let selected = current.as_deref() == Some(peer.name.as_str());
                            let icon = match peer.platform {
                                crate::model::Platform::Macos => Icon::Laptop,
                                crate::model::Platform::Windows => Icon::Windows,
                                _ => Icon::Screen,
                            };
                            let subtitle = if selected {
                                "当前画面"
                            } else {
                                "切换并继续远程控制"
                            };
                            if menu_row(ui, icon, &peer.name, subtitle, selected, true) {
                                if selected {
                                    choice = Some(MenuChoice::Close);
                                } else {
                                    choice = Some(MenuChoice::Peer(peer));
                                }
                            }
                        }

                        let (r, _) = ui.allocate_exact_size(vec2(288.0, 30.0), Sense::hover());
                        paint_text(
                            ui.painter(),
                            pos2(r.left() + 12.0, r.center().y),
                            Align2::LEFT_CENTER,
                            "对方开始共享后，会出现在这里",
                            11.0,
                            regular(),
                            STAGE_FAINT,
                        );
                    });
            });
        self.screen_menu_rect = area.response.rect;

        match choice {
            Some(MenuChoice::Local) => self.stop_stage(ctx),
            Some(MenuChoice::Peer(p)) => {
                self.screen_menu_open = false;
                self.screen_menu_rect = Rect::NOTHING;
                self.start_watch(p);
            }
            Some(MenuChoice::Close) => {
                self.screen_menu_open = false;
                self.screen_menu_rect = Rect::NOTHING;
            }
            None => {}
        }
    }

    pub(crate) fn measured_fps(&self) -> Option<u32> {
        if self.watch_frame_times.len() < 2 {
            return None;
        }
        let first = *self.watch_frame_times.front()?;
        let last = *self.watch_frame_times.back()?;
        let secs = last.duration_since(first).as_secs_f32();
        if secs <= 0.05 {
            return None;
        }
        let count = self.watch_frame_times.len().saturating_sub(1) as f32;
        Some((count / secs).round().clamp(0.0, 120.0) as u32)
    }

    pub(crate) fn stage_started(&self) -> Option<Instant> {
        match &self.stage {
            Stage::Watching { started, .. } => Some(*started),
            _ => None,
        }
    }
}


enum MenuChoice {
    Local,
    Peer(Peer),
    Close,
}

/// One dark popup row for the top-bar screen switcher.
fn menu_row(
    ui: &mut Ui,
    icon: Icon,
    title: &str,
    subtitle: &str,
    selected: bool,
    enabled: bool,
) -> bool {
    let w = ui.available_width().max(200.0);
    let (rect, resp) = ui.allocate_exact_size(
        vec2(w, 46.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let hovered = enabled && resp.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let p = ui.painter().clone();
    if hovered {
        p.rect_filled(rect, 9, STAGE_SURFACE_HOVER);
    }
    if selected {
        p.rect_filled(rect, 9, Color32::from_rgb(0x29, 0x32, 0x27));
    }
    let icon_color = if selected {
        LIME
    } else if enabled {
        STAGE_TEXT
    } else {
        STAGE_FAINT
    };
    icons::paint_centered(
        &p,
        icon,
        pos2(rect.left() + 22.0, rect.center().y),
        18.0,
        icon_color,
        1.6,
    );
    let title = fit_text(
        &p,
        title,
        13.5,
        if selected { semibold() } else { medium() },
        w - 44.0 - 30.0,
    );
    paint_text(
        &p,
        pos2(rect.left() + 44.0, rect.top() + 14.0),
        Align2::LEFT_CENTER,
        &title,
        13.5,
        if selected { semibold() } else { medium() },
        if enabled { STAGE_TEXT } else { STAGE_FAINT },
    );
    let subtitle = fit_text(&p, subtitle, 11.0, regular(), w - 44.0 - 30.0);
    paint_text(
        &p,
        pos2(rect.left() + 44.0, rect.top() + 32.0),
        Align2::LEFT_CENTER,
        &subtitle,
        11.0,
        regular(),
        STAGE_MUTED,
    );
    if selected {
        icons::paint_centered(
            &p,
            Icon::Check,
            pos2(rect.right() - 18.0, rect.center().y),
            15.0,
            LIME,
            1.8,
        );
    } else if enabled {
        icons::paint_centered(
            &p,
            Icon::ChevronRight,
            pos2(rect.right() - 18.0, rect.center().y),
            14.0,
            STAGE_FAINT,
            1.6,
        );
    }
    resp.clicked()
}
