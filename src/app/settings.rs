use super::chrome::CONTENT_PAD;
use super::{MiraApp, ToastKind};
use crate::icons::{self, Icon};
use crate::theme::*;
use crate::widgets::{hairline, primary_button, secondary_button, toggle};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, Context, FontId, Id, Rect, Response, Stroke, Ui,
};

impl MiraApp {
    pub(super) fn draw_settings_page(&mut self, ui: &mut Ui, ctx: &Context, main: Rect) {
        let painter = ui.painter().clone();
        let x0 = main.left() + CONTENT_PAD;
        let x1 = main.right() - CONTENT_PAD;
        let w = (x1 - x0).max(360.0);
        let top = self.page_top();
        self.draw_page_header(&painter, x0, x1, top, "设置", "设备名称、接收偏好与保存位置。");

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
            Id::new("settings-drag"),
        );

        let label_w = 236.0_f32.min((w * 0.34).max(190.0));
        let cx = x0 + label_w;
        let control_w = (x1 - cx).max(260.0);
        let field_w = (control_w - 100.0).clamp(180.0, 340.0);
        let row_h = 58.0;
        let mut y = top + 88.0;

        // ---- Device ---------------------------------------------------------
        paint_group_label(&painter, x0, y, "设备");
        y += 28.0;
        let name_row = Rect::from_min_size(pos2(x0, y), vec2(w, 62.0));
        draw_row_label(
            &painter,
            x0,
            name_row.top(),
            "设备名称",
            "显示在附近设备的列表里",
            label_w - 20.0,
        );
        let input_rect = Rect::from_min_size(pos2(cx, name_row.top() + 2.0), vec2(field_w, 42.0));
        let name_input = text_field(
            ui,
            Id::new("device-name-input"),
            input_rect,
            &mut self.name_draft,
            "给这台电脑起个名字",
            40,
            false,
        );
        if name_input.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.apply_name();
        }
        let trimmed = self.name_draft.trim();
        let can_save = !trimmed.is_empty() && trimmed != self.cfg.device_name;
        let save_rect = Rect::from_min_size(
            pos2(input_rect.right() + 8.0, input_rect.top()),
            vec2(84.0, 42.0),
        );
        let save = primary_button(ui, Id::new("save-name"), save_rect, "保存", None, can_save);
        if save.clicked() {
            self.apply_name();
        }
        y += 62.0;
        hairline(&painter, x0, x1, y, LINE);
        y += 22.0;

        // ---- Receiving -------------------------------------------------------
        paint_group_label(&painter, x0, y, "接收");
        y += 28.0;

        let r1 = Rect::from_min_size(pos2(x0, y), vec2(w, row_h));
        draw_row_label(
            &painter,
            x0,
            r1.top() + 2.0,
            "接收文件前确认",
            "收到文件请求时，先询问再保存",
            label_w - 20.0,
        );
        let tg1 = Rect::from_min_size(pos2(cx, r1.top() + 7.0), vec2(42.0, 24.0));
        let t1 = toggle(ui, Id::new("toggle-confirm-files"), tg1, self.cfg.confirm_files);
        if t1.clicked() {
            self.cfg.confirm_files = !self.cfg.confirm_files;
            self.persist_config();
        }
        y += row_h;

        let r2 = Rect::from_min_size(pos2(x0, y), vec2(w, row_h));
        draw_row_label(
            &painter,
            x0,
            r2.top() + 2.0,
            "远程控制前确认",
            "有人请求控制你的电脑时，先询问再放行",
            label_w - 20.0,
        );
        let tg2 = Rect::from_min_size(pos2(cx, r2.top() + 7.0), vec2(42.0, 24.0));
        let t2 = toggle(ui, Id::new("toggle-confirm-view"), tg2, self.cfg.confirm_view);
        if t2.clicked() {
            self.cfg.confirm_view = !self.cfg.confirm_view;
            self.persist_config();
        }
        y += row_h + 4.0;
        hairline(&painter, x0, x1, y, LINE);
        y += 22.0;

        // ---- Storage & connection -------------------------------------------
        paint_group_label(&painter, x0, y, "保存与连接");
        y += 28.0;

        let r3 = Rect::from_min_size(pos2(x0, y), vec2(w, 62.0));
        draw_row_label(
            &painter,
            x0,
            r3.top() + 2.0,
            "保存位置",
            "接收的文件保存在这个文件夹",
            label_w - 20.0,
        );
        let path_rect = Rect::from_min_size(pos2(cx, r3.top() + 2.0), vec2(field_w, 42.0));
        painter.rect_filled(path_rect, 11, SURFACE);
        let path_str = self.cfg.download_dir.to_string_lossy().replace('\\', "/");
        let shown = fit_text(&painter, &path_str, 12.0, regular(), path_rect.width() - 24.0);
        paint_text(
            &painter,
            pos2(path_rect.left() + 12.0, path_rect.center().y),
            Align2::LEFT_CENTER,
            &shown,
            12.0,
            regular(),
            MUTED,
        );
        let open_rect = Rect::from_min_size(
            pos2(path_rect.right() + 8.0, path_rect.top()),
            vec2(108.0, 42.0),
        );
        let open = secondary_button(
            ui,
            Id::new("open-download-dir"),
            open_rect,
            "打开文件夹",
            Some((Icon::Folder, true)),
            true,
        );
        if open.clicked() {
            self.open_download_dir();
        }
        y += 62.0;

        let r4 = Rect::from_min_size(pos2(x0, y), vec2(w, 58.0));
        draw_row_label(
            &painter,
            x0,
            r4.top() + 2.0,
            "本机地址",
            "其它电脑可手动添加这个地址",
            label_w - 20.0,
        );
        let addr = self.local_addr();
        let addr_rect = Rect::from_min_size(pos2(cx, r4.top() + 2.0), vec2(field_w, 42.0));
        painter.rect_filled(addr_rect, 11, SURFACE);
        paint_text(
            &painter,
            pos2(addr_rect.left() + 12.0, addr_rect.center().y),
            Align2::LEFT_CENTER,
            &addr,
            12.5,
            mono(),
            TEXT,
        );
        let copy_rect = Rect::from_min_size(
            pos2(addr_rect.right() + 8.0, addr_rect.top()),
            vec2(84.0, 42.0),
        );
        let copy = secondary_button(
            ui,
            Id::new("copy-address-settings"),
            copy_rect,
            "复制",
            Some((Icon::Copy, true)),
            true,
        );
        if copy.clicked() {
            ctx.copy_text(addr.clone());
            self.toast("本机地址已复制", ToastKind::Ok);
        }
        y += 58.0 + 6.0;
        hairline(&painter, x0, x1, y, LINE);
        y += 22.0;

        // ---- About -----------------------------------------------------------
        let ver = env!("CARGO_PKG_VERSION");
        let about = format!("Mira {ver}  ·  局域网直连，无云端中转");
        paint_text(
            &painter,
            pos2(x0, y),
            Align2::LEFT_TOP,
            &about,
            12.0,
            regular(),
            FAINT,
        );
        paint_text(
            &painter,
            pos2(x1, y),
            Align2::RIGHT_TOP,
            "Apache-2.0",
            12.0,
            regular(),
            FAINT,
        );
    }
}

fn paint_group_label(painter: &egui::Painter, x: f32, y: f32, text: &str) {
    painter.circle_filled(pos2(x + 3.0, y + 11.0), 2.8, GREEN);
    paint_text(
        painter,
        pos2(x + 13.0, y + 11.0),
        Align2::LEFT_CENTER,
        text,
        12.5,
        semibold(),
        MUTED,
    );
}

fn draw_row_label(painter: &egui::Painter, x: f32, y: f32, title: &str, desc: &str, max_w: f32) {
    paint_text(painter, pos2(x, y), Align2::LEFT_TOP, title, 14.0, medium(), TEXT);
    let desc = fit_text(painter, desc, 11.5, regular(), max_w);
    paint_text(
        painter,
        pos2(x, y + 24.0),
        Align2::LEFT_TOP,
        &desc,
        11.5,
        regular(),
        MUTED,
    );
}

/// A flat, 42px text field with a custom focus ring. Built on egui's TextEdit
/// so IME input (Chinese, Japanese, emoji) works properly.
fn text_field(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    text: &mut String,
    hint: &str,
    limit: usize,
    mono_font: bool,
) -> Response {
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 11, FIELD);
    let edit = egui::TextEdit::singleline(text)
        .id(id)
        .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(12, 10)))
        .font(FontId::new(14.0, if mono_font { mono() } else { regular() }))
        .text_color(TEXT)
        .hint_text(egui::RichText::new(hint).color(FAINT).size(13.0))
        .char_limit(limit)
        .desired_width((rect.width() - 24.0).max(40.0));
    let resp = ui.put(rect, edit);
    let focused = resp.has_focus();
    painter.rect_stroke(
        rect,
        11,
        Stroke::new(if focused { 1.3 } else { 1.0 }, if focused { INK } else { LINE }),
        egui::StrokeKind::Inside,
    );
    resp
}

#[allow(dead_code)]
fn _icons_used(_: Icon) {}
