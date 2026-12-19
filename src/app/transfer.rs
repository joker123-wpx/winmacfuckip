use super::chrome::CONTENT_PAD;
use super::{MiraApp, ToastKind};
use crate::icons::{self, Icon};
use crate::model::{file_ext, human_size, FileMeta, LocalFile};
use crate::net::{Direction, Transfer, TransferStatus};
use crate::theme::*;
use crate::widgets::{
    self, dashed_round_rect, fit_rect, ghost_button, hairline, icon_button, primary_button,
};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, Context, CursorIcon, Id, Rect, Sense, Stroke, Ui,
};

impl MiraApp {
    pub(super) fn draw_transfer_page(&mut self, ui: &mut Ui, ctx: &Context, main: Rect) {
        let painter = ui.painter().clone();
        let x0 = main.left() + CONTENT_PAD;
        let x1 = main.right() - CONTENT_PAD;
        let w = (x1 - x0).max(240.0);
        let top = self.page_top();
        self.draw_page_header(
            &painter,
            x0,
            x1,
            top,
            "传输",
            "点对点直传，文件不离开局域网。",
        );

        // Empty band above the heading is a window drag handle.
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
            Id::new("transfer-drag"),
        );

        let dev_y = top + 86.0;
        self.draw_device_picker(ui, ctx, x0, x1, dev_y);

        let footer_h = 84.0;
        let line_y = main.bottom() - footer_h;
        let scroll_rect = Rect::from_min_max(pos2(x0, dev_y + 58.0), pos2(x1, line_y - 2.0));

        if scroll_rect.height() > 20.0 {
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(scroll_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("mira-transfer-scroll")
                        .auto_shrink([false, false])
                        .max_height(scroll_rect.height())
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show(ui, |ui| {
                            ui.set_width(w);
                            self.transfer_scroll_contents(ui, ctx, w);
                            ui.add_space(22.0);
                        });
                },
            );
        }

        // Pinned footer: summary on the left, the page's single lime CTA on the right.
        hairline(&painter, x0, x1, line_y, LINE);
        let cy = line_y + 42.0;
        let awaiting = self.awaiting_send.is_some();
        let has_files = !self.pending_files.is_empty();
        let has_peer = self.selected_peer().is_some();
        let enabled = has_files && has_peer && !awaiting;
        let left_text = if awaiting {
            "请求已发送，等待对方接收".to_string()
        } else if has_files {
            format!(
                "{} 个文件 · {}",
                self.pending_files.len(),
                human_size(self.pending_total())
            )
        } else {
            format!("本机地址 {}", self.local_addr())
        };
        paint_text(
            &painter,
            pos2(x0, cy),
            Align2::LEFT_CENTER,
            &left_text,
            12.5,
            regular(),
            MUTED,
        );

        let btn = Rect::from_min_size(pos2(x1 - 176.0, cy - 23.0), vec2(176.0, 46.0));
        let icon = if awaiting {
            None
        } else {
            Some((Icon::ArrowRight, false))
        };
        let label = if awaiting { "等待对方接收…" } else { "发送文件" };
        let resp = primary_button(ui, Id::new("send-files"), btn, label, icon, enabled);
        if resp.clicked() {
            self.send_files();
        }
    }

    fn draw_device_picker(&mut self, ui: &mut Ui, ctx: &Context, x0: f32, x1: f32, y: f32) {
        let painter = ui.painter().clone();
        paint_text(
            &painter,
            pos2(x0, y + 18.0),
            Align2::LEFT_CENTER,
            "发送到",
            12.5,
            medium(),
            MUTED,
        );

        let add_w = 92.0;
        let add_rect = Rect::from_min_size(pos2(x1 - add_w, y), vec2(add_w, 36.0));
        let chips_start = x0 + 58.0;
        let chips_limit = add_rect.left() - 10.0;
        let gap = 6.0;

        if self.peers.is_empty() {
            paint_text(
                &painter,
                pos2(chips_start, y + 18.0),
                Align2::LEFT_CENTER,
                "未发现附近设备",
                13.5,
                regular(),
                MUTED,
            );
            let hint = "在同一 Wi-Fi 下打开另一台电脑的 Mira";
            let w_avail = chips_limit - chips_start - 104.0;
            if w_avail > 130.0 {
                let hx = chips_start + 104.0;
                painter.circle_filled(pos2(hx - 9.0, y + 18.0), 1.5, FAINT);
                let hint = fit_text(&painter, hint, 12.0, regular(), w_avail);
                paint_text(
                    &painter,
                    pos2(hx, y + 18.0),
                    Align2::LEFT_CENTER,
                    &hint,
                    12.0,
                    regular(),
                    FAINT,
                );
            }
        } else {
            let fit_width = (chips_limit - chips_start).max(80.0);
            let names: Vec<String> = self
                .peers
                .iter()
                .map(|p| fit_text(&painter, &p.name, 13.5, medium(), 136.0))
                .collect();
            let mut widths: Vec<f32> = self
                .peers
                .iter()
                .zip(names.iter())
                .map(|(_, n)| (text_width(&painter, n, 13.5, medium()) + 43.0).clamp(84.0, 186.0))
                .collect();
            let n = self.peers.len();
            let gap_total = gap * (n.saturating_sub(1)) as f32;
            let total: f32 = widths.iter().sum::<f32>() + gap_total;
            let mut visible = n;
            if total > fit_width && n > 0 {
                let factor = ((fit_width - gap_total).max(40.0)) / total.max(1.0);
                for w in &mut widths {
                    *w = (*w * factor).clamp(70.0, 186.0);
                }
                let mut used = 0.0;
                let mut count = 0usize;
                for w in &widths {
                    let next = used + if count > 0 { gap } else { 0.0 } + w;
                    if next <= fit_width + 0.5 {
                        used = next;
                        count += 1;
                    } else {
                        break;
                    }
                }
                visible = count;
            }

            let mut cursor = chips_start;
            let mut choose: Option<String> = None;
            let selected_id = self.selected_peer.clone();
            for (i, peer) in self.peers.iter().take(visible).enumerate() {
                let cw = widths[i];
                let rect = Rect::from_min_size(pos2(cursor, y), vec2(cw, 36.0));
                let selected = selected_id.as_deref() == Some(peer.id.as_str());
                let resp = ui.interact(rect, Id::new(("peer-chip", &peer.id)), Sense::click());
                let hovered = resp.hovered() && !selected;
                if hovered {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                    painter.rect_filled(rect, 11, SURFACE);
                }
                if selected {
                    painter.rect_filled(rect, 11, INK);
                }
                let dot_color = if selected {
                    LIME
                } else if peer.sharing {
                    GREEN
                } else {
                    FAINT
                };
                painter.circle_filled(pos2(rect.left() + 15.0, rect.center().y), 3.0, dot_color);
                let label = fit_text(&painter, &peer.name, 13.5, if selected { semibold() } else { medium() }, cw - 34.0);
                paint_text(
                    &painter,
                    pos2(rect.left() + 24.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    &label,
                    13.5,
                    if selected { semibold() } else { medium() },
                    if selected {
                        Color32::from_rgb(0xF5, 0xF5, 0xEE)
                    } else {
                        TEXT
                    },
                );
                if resp.clicked() && !selected {
                    choose = Some(peer.id.clone());
                }
                let _ = resp.on_hover_text(format!(
                    "{} · {} · {}",
                    peer.name,
                    peer.platform.label(),
                    peer.addr
                ));
                cursor += cw + gap;
            }
            if let Some(id) = choose {
                self.selected_peer = Some(id);
            }
            if visible < n {
                paint_text(
                    &painter,
                    pos2((cursor + 3.0).min(chips_limit - 22.0), y + 18.0),
                    Align2::LEFT_CENTER,
                    &format!("+{}", n - visible),
                    12.5,
                    medium(),
                    MUTED,
                );
            }
        }

        let add_resp = ghost_button(
            ui,
            Id::new("add-device-inline"),
            add_rect,
            "添加设备",
            Some((Icon::Plus, true)),
            TEXT,
            true,
        );
        if add_resp.clicked() {
            self.open_connect_dialog();
        }
    }

    fn transfer_scroll_contents(&mut self, ui: &mut Ui, ctx: &Context, w: f32) {
        let can_edit = self.awaiting_send.is_none();
        let hover_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let empty = self.pending_files.is_empty();
        let dz_h = if empty { 174.0 } else { 54.0 };
        let dz_rect = {
            let (dz_rect, resp) = ui.allocate_exact_size(
                vec2(w, dz_h),
                if can_edit { Sense::click() } else { Sense::hover() },
            );
            let painter = ui.painter().clone();
            let hovered = resp.hovered() && can_edit;
            if hovered {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            let active = hovered || (hover_files && can_edit && empty) || (hover_files && can_edit);
            if empty {
                let bg = if active {
                    Color32::from_rgb(0xEA, 0xF2, 0xD9)
                } else {
                    Color32::from_rgb(0xEE, 0xED, 0xE7)
                };
                painter.rect_filled(dz_rect, 17, bg);
                let border = if active { GREEN } else { Color32::from_rgb(0xC9, 0xC7, 0xBD) };
                dashed_round_rect(
                    &painter,
                    dz_rect.shrink(0.75),
                    17.0,
                    Stroke::new(1.25, border),
                    6.0,
                    5.0,
                );
                let c = dz_rect.center();
                let tile = Rect::from_center_size(pos2(c.x, c.y - 37.0), vec2(44.0, 44.0));
                painter.rect_filled(tile, 13, if active { LIME } else { FIELD });
                painter.rect_stroke(
                    tile,
                    13,
                    Stroke::new(1.0, if active { LIME } else { LINE }),
                    egui::StrokeKind::Inside,
                );
                icons::paint_centered(&painter, Icon::Plus, tile.center(), 19.0, INK, 1.9);
                paint_text(
                    &painter,
                    pos2(c.x, c.y + 4.0),
                    Align2::CENTER_TOP,
                    "把文件拖到这里",
                    16.0,
                    semibold(),
                    TEXT,
                );
                paint_text(
                    &painter,
                    pos2(c.x, c.y + 30.0),
                    Align2::CENTER_TOP,
                    "或点击选择文件 · 支持多文件与文件夹",
                    12.5,
                    regular(),
                    MUTED,
                );
            } else {
                let bg = if hovered && can_edit {
                    SURFACE_HOVER
                } else {
                    Color32::from_rgb(0xEF, 0xEE, 0xE8)
                };
                painter.rect_filled(dz_rect, 12, bg);
                painter.rect_stroke(
                    dz_rect,
                    12,
                    Stroke::new(1.0, if hovered && can_edit { MUTED } else { LINE }),
                    egui::StrokeKind::Inside,
                );
                let fg = if can_edit { TEXT } else { FAINT };
                icons::paint_centered(
                    &painter,
                    Icon::Plus,
                    pos2(dz_rect.left() + 25.0, dz_rect.center().y),
                    16.0,
                    if can_edit { TEXT } else { FAINT },
                    1.8,
                );
                paint_text(
                    &painter,
                    pos2(dz_rect.left() + 45.0, dz_rect.center().y),
                    Align2::LEFT_CENTER,
                    "继续添加文件或文件夹",
                    13.5,
                    medium(),
                    fg,
                );
                let hint = if can_edit {
                    "点击选择或拖入"
                } else {
                    "等待发送完成后可继续添加"
                };
                paint_text(
                    &painter,
                    pos2(dz_rect.right() - 18.0, dz_rect.center().y),
                    Align2::RIGHT_CENTER,
                    hint,
                    12.0,
                    regular(),
                    FAINT,
                );
            }
            if resp.clicked() && can_edit {
                self.pick_files_dialog();
            }
            dz_rect
        };
        let _ = dz_rect;

        if !self.pending_files.is_empty() {
            ui.add_space(20.0);
            let awaiting = self.awaiting_send.is_some();
            let (hdr, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
            let painter = ui.painter().clone();
            let heading = if awaiting { "等待对方接收" } else { "待发送" };
            let heading_rect = paint_text(
                &painter,
                pos2(hdr.left(), hdr.center().y),
                Align2::LEFT_CENTER,
                heading,
                14.0,
                semibold(),
                TEXT,
            );
            let count_text = format!(
                "{} 个文件 · {}",
                self.pending_files.len(),
                human_size(self.pending_total())
            );
            paint_text(
                &painter,
                pos2(heading_rect.right() + 12.0, hdr.center().y),
                Align2::LEFT_CENTER,
                &count_text,
                12.0,
                regular(),
                MUTED,
            );
            if can_edit {
                let clear_rect = Rect::from_min_size(pos2(hdr.right() - 46.0, hdr.top()), vec2(46.0, 26.0));
                let clr = ghost_button(ui, Id::new("clear-pending"), clear_rect, "清空", None, MUTED, true);
                if clr.clicked() {
                    self.clear_pending();
                }
            }

            let total = self.pending_files.len();
            let mut remove_idx: Option<usize> = None;
            for i in 0..total {
                if i >= self.pending_files.len() {
                    break;
                }
                let (row, _) = ui.allocate_exact_size(vec2(w, 54.0), Sense::hover());
                let painter = ui.painter().clone();
                let file = &self.pending_files[i];
                paint_file_badge(&painter, pos2(row.left(), row.center().y - 18.0), &file.meta);
                let name = fit_text(&painter, &file.meta.name, 14.0, medium(), w - 48.0 - 42.0);
                paint_text(
                    &painter,
                    pos2(row.left() + 48.0, row.top() + 8.0),
                    Align2::LEFT_TOP,
                    &name,
                    14.0,
                    medium(),
                    TEXT,
                );
                let mut sub = human_size(file.meta.size);
                if let Some((dir, _)) = file.meta.rel_path.rsplit_once('/') {
                    if !dir.is_empty() {
                        sub.push_str(" · ");
                        sub.push_str(dir);
                    }
                }
                let sub = fit_text(&painter, &sub, 11.5, regular(), w - 48.0 - 42.0);
                paint_text(
                    &painter,
                    pos2(row.left() + 48.0, row.top() + 28.5),
                    Align2::LEFT_TOP,
                    &sub,
                    11.5,
                    regular(),
                    MUTED,
                );
                let rm = Rect::from_center_size(
                    pos2(row.right() - 18.0, row.center().y),
                    vec2(28.0, 28.0),
                );
                let rr = icon_button(
                    ui,
                    Id::new(("remove-pending", i)),
                    rm,
                    Icon::Close,
                    MUTED,
                    Color32::TRANSPARENT,
                    SURFACE,
                    None,
                    can_edit,
                );
                if rr.clicked() {
                    remove_idx = Some(i);
                }
                hairline(&painter, row.left(), row.right(), row.bottom() - 1.0, LINE_SOFT);
            }
            if let Some(idx) = remove_idx {
                self.remove_pending(idx);
            }
        }

        if !self.transfers.is_empty() {
            ui.add_space(24.0);
            let (hdr, _) = ui.allocate_exact_size(vec2(w, 28.0), Sense::hover());
            let painter = ui.painter().clone();
            paint_text(
                &painter,
                pos2(hdr.left(), hdr.center().y),
                Align2::LEFT_CENTER,
                "传输",
                14.0,
                semibold(),
                TEXT,
            );
            let has_finished = self.transfers.iter().any(|t| t.status != TransferStatus::Active);
            if has_finished {
                let clr_rect = Rect::from_min_size(pos2(hdr.right() - 92.0, hdr.top() - 1.0), vec2(92.0, 28.0));
                let clr = ghost_button(ui, Id::new("clear-transfers"), clr_rect, "清除已完成", None, MUTED, true);
                if clr.clicked() {
                    self.clear_finished_transfers();
                }
            }

            let mut open_dir = false;
            let count = self.transfers.len();
            for i in 0..count {
                if i >= self.transfers.len() {
                    break;
                }
                let (row, _) = ui.allocate_exact_size(vec2(w, 68.0), Sense::hover());
                let painter = ui.painter().clone();
                let t = self.transfers[i].clone();
                let receive = t.direction == Direction::Receive;
                let active = t.status == TransferStatus::Active;

                // direction tile
                let tile = Rect::from_min_size(pos2(row.left(), row.center().y - 17.0), vec2(34.0, 34.0));
                painter.rect_filled(
                    tile,
                    10,
                    if receive { LIME_SOFT } else { SURFACE },
                );
                icons::paint_centered(
                    &painter,
                    if receive { Icon::ArrowDown } else { Icon::ArrowUp },
                    tile.center(),
                    17.0,
                    INK,
                    1.8,
                );

                let tx = row.left() + 48.0;
                let right_pad = 4.0;
                let mut title_max = w - 48.0 - 54.0;

                // right-hand status / action
                if active {
                    let pct = if t.total_bytes > 0 {
                        ((t.bytes_done as f64 / t.total_bytes as f64) * 100.0).round() as u32
                    } else {
                        0
                    };
                    paint_text(
                        &painter,
                        pos2(row.right() - right_pad, row.top() + 17.0),
                        Align2::RIGHT_CENTER,
                        &format!("{pct}%"),
                        13.0,
                        semibold(),
                        TEXT,
                    );
                } else if t.status == TransferStatus::Completed {
                    if receive {
                        title_max = w - 48.0 - 122.0;
                        let ob = Rect::from_min_size(
                            pos2(row.right() - 108.0, row.top() + 7.0),
                            vec2(108.0, 28.0),
                        );
                        let or = ghost_button(
                            ui,
                            Id::new(("open-folder", t.id)),
                            ob,
                            "打开文件夹",
                            Some((Icon::Folder, true)),
                            TEXT,
                            true,
                        );
                        if or.clicked() {
                            open_dir = true;
                        }
                    } else {
                        let sw = text_width(&painter, "已送达", 12.5, medium());
                        paint_text(
                            &painter,
                            pos2(row.right() - right_pad, row.top() + 17.0),
                            Align2::RIGHT_CENTER,
                            "已送达",
                            12.5,
                            medium(),
                            MUTED,
                        );
                        icons::paint_centered(
                            &painter,
                            Icon::Check,
                            pos2(row.right() - right_pad - sw - 11.0, row.top() + 17.0),
                            13.0,
                            GREEN,
                            1.7,
                        );
                        title_max = w - 48.0 - 84.0;
                    }
                } else {
                    let label = match t.status {
                        TransferStatus::Failed => "失败",
                        TransferStatus::Declined => "已拒绝",
                        TransferStatus::Canceled => "已取消",
                        _ => "",
                    };
                    paint_text(
                        &painter,
                        pos2(row.right() - right_pad, row.top() + 17.0),
                        Align2::RIGHT_CENTER,
                        label,
                        12.5,
                        medium(),
                        if t.status == TransferStatus::Failed { DANGER } else { MUTED },
                    );
                    title_max = w - 48.0 - 58.0;
                }

                let title = if receive {
                    format!("来自 {}", t.peer_name)
                } else {
                    format!("发送到 {}", t.peer_name)
                };
                let title = fit_text(&painter, &title, 13.5, semibold(), title_max);
                paint_text(
                    &painter,
                    pos2(tx, row.top() + 8.0),
                    Align2::LEFT_TOP,
                    &title,
                    13.5,
                    semibold(),
                    TEXT,
                );

                let sub = match t.status {
                    TransferStatus::Active => {
                        let cur = t.current_file.clone().unwrap_or_default();
                        let cur = cur.rsplit('/').next().unwrap_or(&cur).to_string();
                        format!(
                            "{} · {} / {}",
                            cur,
                            human_size(t.bytes_done),
                            human_size(t.total_bytes)
                        )
                    }
                    TransferStatus::Completed => {
                        let mut s = format!("{} 个文件 · {}", t.files.len(), human_size(t.total_bytes));
                        if receive {
                            s.push_str(" · 已保存");
                        }
                        s
                    }
                    TransferStatus::Failed => t
                        .error
                        .clone()
                        .filter(|e| !e.trim().is_empty())
                        .unwrap_or_else(|| "传输中断".into()),
                    TransferStatus::Declined => "对方未接收".into(),
                    TransferStatus::Canceled => "传输已取消".into(),
                };
                let sub_color = if t.status == TransferStatus::Failed { DANGER } else { MUTED };
                let sub = fit_text(&painter, &sub, 11.5, regular(), w - 48.0 - 10.0);
                paint_text(
                    &painter,
                    pos2(tx, row.top() + 27.0),
                    Align2::LEFT_TOP,
                    &sub,
                    11.5,
                    regular(),
                    sub_color,
                );

                if active {
                    let bar = Rect::from_min_max(
                        pos2(tx, row.top() + 52.0),
                        pos2(row.right() - right_pad, row.top() + 55.0),
                    );
                    let frac = if t.total_bytes > 0 {
                        t.bytes_done as f32 / t.total_bytes as f32
                    } else {
                        0.0
                    };
                    widgets::progress_bar(&painter, bar, frac, LINE, INK);
                }
                let _ = fit_rect;
                hairline(&painter, row.left(), row.right(), row.bottom() - 1.0, LINE_SOFT);
            }
            if open_dir {
                self.open_download_dir();
            }
        }
    }

    pub(crate) fn pick_files_dialog(&mut self) {
        let mut dialog = rfd::FileDialog::new().set_title("选择要发送的文件");
        if let Some(dir) = self
            .pending_files
            .last()
            .and_then(|f| f.path.parent().map(|p| p.to_path_buf()))
        {
            dialog = dialog.set_directory(dir);
        }
        if let Some(paths) = dialog.pick_files() {
            self.add_paths(paths);
        }
    }
}

/// Small rounded file-type tile: an extension label or a document glyph.
pub(crate) fn paint_file_badge(painter: &egui::Painter, pos: egui::Pos2, meta: &FileMeta) {
    let rect = Rect::from_min_size(pos, vec2(36.0, 36.0));
    let ext = file_ext(&meta.name);
    let accent = widgets::file_accent(&ext);
    let bg = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 26);
    painter.rect_filled(rect, 10, bg);
    if ext.is_empty() {
        let c = widgets::lerp_color(accent, INK, 0.25);
        icons::paint_centered(painter, Icon::File, rect.center(), 18.0, c, 1.6);
    } else {
        let c = widgets::lerp_color(accent, INK, 0.30);
        let label = if ext.len() > 4 { &ext[..4] } else { &ext };
        paint_text(
            painter,
            rect.center() + vec2(0.0, 0.4),
            Align2::CENTER_CENTER,
            label,
            9.5,
            bold(),
            c,
        );
    }
}

/// Keep `LocalFile` in scope for readers: queue rows are rendered from this type.
#[allow(dead_code)]
fn _local_file_marker(_: &LocalFile) {}
