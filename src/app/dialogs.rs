use super::transfer::paint_file_badge;
use super::{IncomingRequest, MiraApp, ToastKind};
use crate::icons::{self, Icon};
use crate::model::{human_size, FileMeta};
use crate::theme::*;
use crate::widgets::{ghost_button, hairline, icon_button, primary_button, secondary_button};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, Context, FontId, Id, Margin, Rect, Sense, Stroke, Ui,
};

impl MiraApp {
    pub(super) fn draw_dialogs(&mut self, ctx: &Context) {
        if self.connect.is_some() {
            self.draw_connect_dialog(ctx);
        }
        if let Some(req) = self.incoming.front().cloned() {
            self.draw_incoming_dialog(ctx, req);
        }
    }

    fn modal_frame() -> egui::Frame {
        egui::Frame::new()
            .fill(FIELD)
            .corner_radius(egui::CornerRadius::same(18))
            .inner_margin(Margin::same(26))
            .stroke(Stroke::new(1.0, LINE))
            .shadow(egui::epaint::Shadow {
                offset: [0, 14],
                blur: 40,
                spread: 0,
                color: Color32::from_black_alpha(80),
            })
    }

    fn backdrop() -> Color32 {
        Color32::from_rgba_unmultiplied(12, 15, 11, 150)
    }

    // ---- add device by IP ---------------------------------------------------

    fn draw_connect_dialog(&mut self, ctx: &Context) {
        let Some(mut dialog) = self.connect.take() else {
            return;
        };
        let has_error = dialog.error.is_some();
        let content_w = 404.0_f32;
        let height = if has_error { 262.0 } else { 236.0 };
        let input_id = Id::new("connect-addr-input");
        let mut close = false;
        let mut submit = false;

        let modal = egui::Modal::new(Id::new("mira-connect-modal"))
            .backdrop_color(Self::backdrop())
            .frame(Self::modal_frame())
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(content_w, height), Sense::hover());
                let painter = ui.painter().clone();
                let l = rect.left();
                let t = rect.top();

                // header
                let tile = Rect::from_min_size(pos2(l, t), vec2(38.0, 38.0));
                painter.rect_filled(tile, 11, SURFACE);
                icons::paint_centered(&painter, Icon::Plus, tile.center(), 19.0, INK, 1.9);
                paint_text(
                    &painter,
                    pos2(l + 52.0, t + 1.0),
                    Align2::LEFT_TOP,
                    "添加设备",
                    20.0,
                    semibold(),
                    TEXT,
                );
                paint_text(
                    &painter,
                    pos2(l + 52.0, t + 27.0),
                    Align2::LEFT_TOP,
                    "输入另一台电脑上显示的地址",
                    12.5,
                    regular(),
                    MUTED,
                );
                let xr = Rect::from_min_size(pos2(rect.right() - 32.0, t - 3.0), vec2(32.0, 32.0));
                let xr = icon_button(
                    ui,
                    Id::new("connect-close"),
                    xr,
                    Icon::Close,
                    MUTED,
                    Color32::TRANSPARENT,
                    SURFACE,
                    None,
                    true,
                );
                if xr.clicked() {
                    close = true;
                }

                // address field
                let input_rect = Rect::from_min_size(pos2(l, t + 72.0), vec2(content_w, 42.0));
                painter.rect_filled(input_rect, 11, SURFACE);
                let edit = egui::TextEdit::singleline(&mut dialog.addr)
                    .id(input_id)
                    .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(12, 10)))
                    .font(FontId::new(14.0, mono()))
                    .text_color(TEXT)
                    .hint_text(
                        egui::RichText::new("例如 192.168.1.23:47890")
                            .color(FAINT)
                            .size(13.0)
                            .family(medium()),
                    )
                    .char_limit(64)
                    .desired_width(content_w - 24.0);
                let input = ui.put(input_rect, edit);
                let focused = input.has_focus();
                painter.rect_stroke(
                    input_rect,
                    11,
                    Stroke::new(if focused { 1.3 } else { 1.0 }, if focused { INK } else { LINE }),
                    egui::StrokeKind::Inside,
                );
                if dialog.focus_pending {
                    ui.memory_mut(|m| m.request_focus(input_id));
                    dialog.focus_pending = false;
                }
                if input.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                if input.changed() {
                    dialog.error = None;
                }

                let mut bottom_y = input_rect.bottom() + 14.0;
                if let Some(err) = &dialog.error {
                    paint_text(
                        &painter,
                        pos2(l + 2.0, bottom_y),
                        Align2::LEFT_TOP,
                        err,
                        12.0,
                        regular(),
                        DANGER,
                    );
                    bottom_y += 24.0;
                } else {
                    bottom_y += 2.0;
                }

                // buttons
                let accept_rect = Rect::from_min_size(
                    pos2(rect.right() - 102.0, rect.bottom() - 42.0),
                    vec2(102.0, 42.0),
                );
                let cancel_rect = Rect::from_min_size(
                    pos2(accept_rect.left() - 92.0, rect.bottom() - 42.0),
                    vec2(84.0, 42.0),
                );
                let cancel = secondary_button(
                    ui,
                    Id::new("connect-cancel"),
                    cancel_rect,
                    "取消",
                    None,
                    true,
                );
                if cancel.clicked() {
                    close = true;
                }
                let go = primary_button(
                    ui,
                    Id::new("connect-submit"),
                    accept_rect,
                    "连接",
                    Some((Icon::ArrowRight, false)),
                    true,
                );
                if go.clicked() {
                    submit = true;
                }
                let _ = bottom_y;
            });

        if modal.backdrop_response.clicked() {
            close = true;
        }

        if close {
            self.connect = None;
            return;
        }
        if submit {
            let addr = dialog.addr.trim().to_string();
            if addr.is_empty() {
                dialog.error = Some("请输入另一台电脑上显示的地址".into());
                dialog.focus_pending = true;
                self.connect = Some(dialog);
            } else {
                self.net.command(crate::net::NetCommand::AddPeer { addr });
                self.toast("正在连接设备…", ToastKind::Info);
                self.connect = None;
            }
            return;
        }
        self.connect = Some(dialog);
    }

    // ---- incoming file / watch request --------------------------------------

    fn draw_incoming_dialog(&mut self, ctx: &Context, req: IncomingRequest) {
        let mut decision: Option<bool> = None;

        let modal = egui::Modal::new(Id::new("mira-incoming-modal"))
            .backdrop_color(Self::backdrop())
            .frame(Self::modal_frame())
            .show(ctx, |ui| match req {
                IncomingRequest::Files {
                    request_id: _,
                    from,
                    files,
                    total_bytes,
                } => {
                    self.draw_file_request_content(ui, &from.name, &from.platform.label(), &files, total_bytes, &mut decision);
                }
                IncomingRequest::View { request_id: _, from } => {
                    self.draw_view_request_content(ui, &from.name, from.platform.label(), &mut decision);
                }
            });

        let _ = modal.backdrop_response;
        if let Some(accept) = decision {
            self.respond_incoming(accept);
        }
    }

    fn draw_file_request_content(
        &self,
        ui: &mut Ui,
        from_name: &str,
        platform: &str,
        files: &[FileMeta],
        total_bytes: u64,
        decision: &mut Option<bool>,
    ) {
        let content_w = 440.0_f32;
        let visible = files.len().min(4);
        let more = files.len().saturating_sub(visible);
        let list_h = visible as f32 * 42.0 + if more > 0 { 26.0 } else { 0.0 };
        let height = 40.0 + 16.0 + list_h + 12.0 + 20.0 + 8.0 + 16.0 + 18.0 + 16.0 + 42.0;
        let (rect, _) = ui.allocate_exact_size(vec2(content_w, height), Sense::hover());
        let painter = ui.painter().clone();
        let l = rect.left();
        let t = rect.top();

        // header
        let tile = Rect::from_min_size(pos2(l, t), vec2(38.0, 38.0));
        painter.rect_filled(tile, 11, LIME);
        icons::paint_centered(&painter, Icon::ArrowDown, tile.center(), 20.0, LIME_INK, 2.0);
        paint_text(
            &painter,
            pos2(l + 52.0, t + 1.0),
            Align2::LEFT_TOP,
            "收到文件请求",
            20.0,
            semibold(),
            TEXT,
        );
        let sub = fit_text(
            &painter,
            &format!("来自 {from_name} · {platform}"),
            12.5,
            regular(),
            content_w - 100.0,
        );
        paint_text(
            &painter,
            pos2(l + 52.0, t + 27.0),
            Align2::LEFT_TOP,
            &sub,
            12.5,
            regular(),
            MUTED,
        );
        let xr = Rect::from_min_size(pos2(rect.right() - 32.0, t - 3.0), vec2(32.0, 32.0));
        let xr = icon_button(
            ui,
            Id::new("incoming-close"),
            xr,
            Icon::Close,
            MUTED,
            Color32::TRANSPARENT,
            SURFACE,
            None,
            true,
        );
        if xr.clicked() {
            *decision = Some(false);
        }

        // file list
        let mut row_y = t + 40.0 + 16.0;
        for (i, f) in files.iter().take(4).enumerate() {
            let row = Rect::from_min_size(pos2(l, row_y), vec2(content_w, 42.0));
            paint_file_badge(&painter, pos2(row.left(), row.top() + 3.0), f);
            let name = fit_text(&painter, &f.name, 13.5, medium(), content_w - 46.0 - 86.0);
            paint_text(
                &painter,
                pos2(row.left() + 46.0, row.center().y),
                Align2::LEFT_CENTER,
                &name,
                13.5,
                medium(),
                TEXT,
            );
            paint_text(
                &painter,
                pos2(row.right(), row.center().y),
                Align2::RIGHT_CENTER,
                &human_size(f.size),
                12.0,
                regular(),
                MUTED,
            );
            if i + 1 < visible || more > 0 {
                hairline(&painter, row.left() + 46.0, row.right(), row.bottom(), LINE_SOFT);
            }
            row_y += 42.0;
        }
        if more > 0 {
            paint_text(
                &painter,
                pos2(l + 46.0, row_y + 13.0),
                Align2::LEFT_CENTER,
                &format!("还有 {more} 个文件"),
                12.0,
                regular(),
                MUTED,
            );
            row_y += 26.0;
        }
        row_y += 12.0;

        paint_text(
            &painter,
            pos2(l, row_y),
            Align2::LEFT_TOP,
            &format!("共 {} 个文件 · {}", files.len(), human_size(total_bytes)),
            13.0,
            medium(),
            TEXT,
        );
        paint_text(
            &painter,
            pos2(l, row_y + 23.0),
            Align2::LEFT_TOP,
            &format!("保存到 {}", self.cfg.download_dir.display()),
            11.5,
            regular(),
            FAINT,
        );

        // buttons
        let btn_y = rect.bottom() - 42.0;
        let accept_rect = Rect::from_min_size(pos2(rect.right() - 138.0, btn_y), vec2(138.0, 42.0));
        let reject_rect = Rect::from_min_size(pos2(accept_rect.left() - 94.0, btn_y), vec2(86.0, 42.0));
        let reject = secondary_button(ui, Id::new("incoming-reject"), reject_rect, "拒绝", None, true);
        if reject.clicked() {
            *decision = Some(false);
        }
        let accept_label = if files.len() == 1 {
            "接收文件".to_string()
        } else {
            format!("接收 {} 个文件", files.len())
        };
        let accept = primary_button(
            ui,
            Id::new("incoming-accept"),
            accept_rect,
            &accept_label,
            Some((Icon::Check, true)),
            true,
        );
        if accept.clicked() {
            *decision = Some(true);
        }
    }

    fn draw_view_request_content(
        &self,
        ui: &mut Ui,
        from_name: &str,
        platform: &str,
        decision: &mut Option<bool>,
    ) {
        let content_w = 440.0_f32;
        let height = 40.0 + 18.0 + 56.0 + 22.0 + 42.0;
        let (rect, _) = ui.allocate_exact_size(vec2(content_w, height), Sense::hover());
        let painter = ui.painter().clone();
        let l = rect.left();
        let t = rect.top();

        let tile = Rect::from_min_size(pos2(l, t), vec2(38.0, 38.0));
        painter.rect_filled(tile, 11, LIME);
        icons::paint_centered(&painter, Icon::Eye, tile.center(), 20.0, LIME_INK, 1.9);
        paint_text(
            &painter,
            pos2(l + 52.0, t + 1.0),
            Align2::LEFT_TOP,
            "远程控制请求",
            20.0,
            semibold(),
            TEXT,
        );
        paint_text(
            &painter,
            pos2(l + 52.0, t + 27.0),
            Align2::LEFT_TOP,
            &format!("来自 {from_name} · {platform}"),
            12.5,
            regular(),
            MUTED,
        );
        let xr = Rect::from_min_size(pos2(rect.right() - 32.0, t - 3.0), vec2(32.0, 32.0));
        let xr = icon_button(
            ui,
            Id::new("incoming-view-close"),
            xr,
            Icon::Close,
            MUTED,
            Color32::TRANSPARENT,
            SURFACE,
            None,
            true,
        );
        if xr.clicked() {
            *decision = Some(false);
        }

        // body
        let by = t + 40.0 + 18.0;
        let body_tile = Rect::from_min_size(pos2(l, by), vec2(52.0, 52.0));
        painter.rect_filled(body_tile, 14, SURFACE);
        icons::paint_centered(&painter, Icon::Screen, body_tile.center(), 24.0, MUTED, 1.7);
        let title = fit_text(
            &painter,
            &format!("{from_name} 想远程控制你的电脑"),
            14.0,
            medium(),
            content_w - 66.0,
        );
        paint_text(
            &painter,
            pos2(l + 66.0, by + 8.0),
            Align2::LEFT_TOP,
            &title,
            14.0,
            medium(),
            TEXT,
        );
        paint_text(
            &painter,
            pos2(l + 66.0, by + 31.0),
            Align2::LEFT_TOP,
            "允许后，对方可以移动鼠标、点击和输入；你可随时停止共享",
            12.0,
            regular(),
            MUTED,
        );

        let btn_y = rect.bottom() - 42.0;
        let accept_rect = Rect::from_min_size(pos2(rect.right() - 122.0, btn_y), vec2(122.0, 42.0));
        let reject_rect = Rect::from_min_size(pos2(accept_rect.left() - 94.0, btn_y), vec2(86.0, 42.0));
        let reject = secondary_button(ui, Id::new("incoming-view-reject"), reject_rect, "拒绝", None, true);
        if reject.clicked() {
            *decision = Some(false);
        }
        let accept = primary_button(
            ui,
            Id::new("incoming-view-accept"),
            accept_rect,
            "允许控制",
            Some((Icon::Check, true)),
            true,
        );
        if accept.clicked() {
            *decision = Some(true);
        }
    }

    // ---- toast ----------------------------------------------------------------

    pub(super) fn draw_toast(&self, ctx: &Context) {
        let Some(t) = &self.toast else {
            return;
        };
        let now = std::time::Instant::now();
        if now >= t.until {
            return;
        }
        let dot = match t.kind {
            ToastKind::Ok => LIME,
            ToastKind::Error => Color32::from_rgb(0xFF, 0xA4, 0x95),
            ToastKind::Info => Color32::from_rgb(0xDD, 0xDF, 0xD5),
        };
        let top_offset = if self.stage.is_active() { 80.0 } else { 22.0 };
        egui::Area::new(Id::new("mira-toast"))
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::CENTER_TOP, vec2(0.0, top_offset))
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_max_width(540.0);
                egui::Frame::new()
                    .fill(Color32::from_rgb(0x1B, 0x1F, 0x1A))
                    .corner_radius(egui::CornerRadius::same(11))
                    .inner_margin(Margin::symmetric(14, 9))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(0x34, 0x3B, 0x32)))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(8.0, 18.0), Sense::hover());
                            ui.painter().circle_filled(r.center(), 3.0, dot);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&t.text)
                                        .color(STAGE_TEXT)
                                        .font(FontId::new(13.0, medium())),
                                )
                                .wrap(),
                            );
                        });
                    });
            });
    }
}

#[allow(dead_code)]
fn _unused(_: &Ui, _: &Icon) {}
