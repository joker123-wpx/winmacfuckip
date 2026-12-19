//! Mira desktop shell: state, event loop and feature orchestration.
//! Painting lives in the small sibling modules (transfer / screen / settings /
//! dialogs / chrome) so each surface stays easy to read and tune.

mod chrome;
mod debug;
mod dialogs;
mod remote;
mod screen;
mod settings;
mod transfer;

use crate::config::{Config, LaunchOptions};
use crate::media::{self, MonitorInfo, Quality};
use crate::model::{collect_files, human_size, FileMeta, LocalFile, Peer};
use crate::net::{
    Direction, NetCommand, NetEvent, NetHandle, NoticeKind, ShareEvent, Transfer, TransferStatus,
    WatchEvent,
};
use crate::theme;
use eframe::egui::{
    self, Context, Key, TextureHandle, TextureOptions, ViewportCommand,
};
use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(crate) const MAX_PENDING_FILES: usize = 2000;
pub(crate) const TARGET_FPS: u32 = 30;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Page {
    Transfer,
    Screen,
    Settings,
}

#[derive(Clone, Debug)]
pub(crate) enum Stage {
    None,
    Sharing {
        monitor_name: String,
        width: u32,
        height: u32,
        quality: Quality,
        viewers: usize,
    },
    WatchWaiting {
        peer_name: String,
    },
    Watching {
        peer_name: String,
        addr: SocketAddr,
        started: Instant,
    },
}

impl Stage {
    pub(crate) fn is_active(&self) -> bool {
        !matches!(self, Stage::None)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AwaitingSend {
    pub files: Vec<FileMeta>,
    pub total_bytes: u64,
}

#[derive(Clone, Debug)]
pub(crate) enum IncomingRequest {
    Files {
        request_id: u64,
        from: Peer,
        files: Vec<FileMeta>,
        total_bytes: u64,
    },
    View {
        request_id: u64,
        from: Peer,
    },
}

impl IncomingRequest {
    pub(crate) fn request_id(&self) -> u64 {
        match self {
            IncomingRequest::Files { request_id, .. } | IncomingRequest::View { request_id, .. } => {
                *request_id
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ConnectDialog {
    pub addr: String,
    pub error: Option<String>,
    pub focus_pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastKind {
    Info,
    Ok,
    Error,
}

#[derive(Clone, Debug)]
pub(crate) struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub until: Instant,
}

pub struct MiraApp {
    pub(crate) net: NetHandle,
    pub(crate) cfg: Config,
    pub(crate) cfg_path: PathBuf,
    pub(crate) page: Page,
    pub(crate) peers: Vec<Peer>,
    pub(crate) selected_peer: Option<String>,
    pub(crate) pending_files: Vec<LocalFile>,
    pub(crate) transfers: Vec<Transfer>,
    pub(crate) awaiting_send: Option<AwaitingSend>,
    pub(crate) incoming: VecDeque<IncomingRequest>,
    pub(crate) connect: Option<ConnectDialog>,
    pub(crate) stage: Stage,
    pub(crate) share_starting: bool,
    pub(crate) monitors: Vec<MonitorInfo>,
    pub(crate) monitor_error: Option<String>,
    pub(crate) monitor_idx: usize,
    pub(crate) quality: Quality,
    pub(crate) preview_tex: Option<TextureHandle>,
    pub(crate) preview_seq: u64,
    pub(crate) remote_tex: Option<TextureHandle>,
    pub(crate) remote_seq: u64,
    pub(crate) remote_size: Option<(u32, u32)>,
    pub(crate) remote_error: Option<String>,
    pub(crate) watch_frame_times: VecDeque<Instant>,
    pub(crate) fullscreen: bool,
    pub(crate) toast: Option<Toast>,
    pub(crate) name_draft: String,
    pub(crate) control_enabled: bool,
    pub(crate) screen_menu_open: bool,
    pub(crate) screen_menu_rect: egui::Rect,
    pub(crate) screen_menu_button_rect: egui::Rect,
    pub(crate) view_rect: Option<egui::Rect>,
    pub(crate) remote_buttons: [bool; 3],
    pub(crate) last_remote_pointer: Option<(f32, f32)>,
    pub(crate) suppress_remote_keys_once: bool,
    pub(crate) suppress_remote_pointer_once: bool,
    pub(crate) debug: Option<debug::DebugHarness>,
}

impl MiraApp {
    pub fn new(cc: &eframe::CreationContext<'_>, opts: LaunchOptions, net: NetHandle) -> Self {
        theme::install(&cc.egui_ctx);
        let mut app = Self {
            net,
            cfg: opts.config,
            cfg_path: opts.config_path,
            page: Page::Transfer,
            peers: Vec::new(),
            selected_peer: None,
            pending_files: Vec::new(),
            transfers: Vec::new(),
            awaiting_send: None,
            incoming: VecDeque::new(),
            connect: None,
            stage: Stage::None,
            share_starting: false,
            monitors: Vec::new(),
            monitor_error: None,
            monitor_idx: 0,
            quality: Quality::Hd,
            preview_tex: None,
            preview_seq: 0,
            remote_tex: None,
            remote_seq: 0,
            remote_size: None,
            remote_error: None,
            watch_frame_times: VecDeque::new(),
            fullscreen: false,
            toast: None,
            name_draft: String::new(),
            control_enabled: true,
            screen_menu_open: false,
            screen_menu_rect: egui::Rect::NOTHING,
            screen_menu_button_rect: egui::Rect::NOTHING,
            view_rect: None,
            remote_buttons: [false; 3],
            last_remote_pointer: None,
            suppress_remote_keys_once: false,
            suppress_remote_pointer_once: false,
            debug: debug::DebugHarness::from_env(),
        };
        app.name_draft = app.cfg.device_name.clone();
        app.load_monitors();
        let _ = app.cfg.ensure_download_dir();
        if app.debug.is_some() {
            debug::apply_fixture(&mut app, &cc.egui_ctx);
        }
        app
    }

    // ---- small shared helpers ------------------------------------------------

    pub(crate) fn toast(&mut self, text: impl Into<String>, kind: ToastKind) {
        self.toast = Some(Toast {
            text: text.into(),
            kind,
            until: Instant::now() + Duration::from_millis(3400),
        });
    }

    pub(crate) fn selected_peer(&self) -> Option<&Peer> {
        let id = self.selected_peer.as_deref()?;
        self.peers.iter().find(|p| p.id == id)
    }

    pub(crate) fn local_addr(&self) -> String {
        format!("{}:{}", self.net.local_ip(), self.net.tcp_port())
    }

    pub(crate) fn pending_total(&self) -> u64 {
        self.pending_files.iter().map(|f| f.meta.size).sum()
    }

    pub(crate) fn persist_config(&mut self) {
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            self.toast(format!("保存设置失败：{e}"), ToastKind::Error);
        }
    }

    pub(crate) fn load_monitors(&mut self) {
        match media::list_monitors() {
            Ok(list) if list.is_empty() => {
                self.monitors.clear();
                self.monitor_error = Some("没有检测到可共享的显示器".into());
            }
            Ok(list) => {
                let primary = list
                    .iter()
                    .find(|m| m.primary)
                    .map(|m| m.index)
                    .unwrap_or(list[0].index);
                self.monitors = list;
                self.monitor_error = None;
                if !self.monitors.iter().any(|m| m.index == self.monitor_idx) {
                    self.monitor_idx = primary;
                }
            }
            Err(e) => {
                self.monitors.clear();
                self.monitor_error = Some(e);
            }
        }
    }

    pub(crate) fn open_download_dir(&mut self) {
        let dir = self.cfg.ensure_download_dir();
        if let Err(e) = open::that(&dir) {
            self.toast(format!("无法打开保存位置：{e}"), ToastKind::Error);
        }
    }

    pub(crate) fn clear_finished_transfers(&mut self) {
        self.transfers.retain(|t| t.status == TransferStatus::Active);
    }

    pub(crate) fn apply_name(&mut self) {
        let name: String = self.name_draft.trim().chars().take(40).collect();
        if name.is_empty() {
            self.toast("设备名称不能为空", ToastKind::Error);
            self.name_draft = self.cfg.device_name.clone();
            return;
        }
        if name == self.cfg.device_name {
            self.name_draft = name;
            return;
        }
        self.cfg.device_name = name.clone();
        self.name_draft = name.clone();
        self.persist_config();
        self.net.command(NetCommand::UpdateName { name });
        self.toast("设备名称已更新", ToastKind::Ok);
    }

    // ---- actions ---------------------------------------------------------------

    pub(crate) fn add_paths(&mut self, paths: Vec<PathBuf>) {
        if self.awaiting_send.is_some() {
            self.toast("请先等待当前发送请求完成", ToastKind::Info);
            return;
        }
        if self.stage.is_active() {
            return;
        }
        let found = collect_files(&paths);
        if found.is_empty() {
            self.toast("没有可发送的文件", ToastKind::Error);
            return;
        }
        let mut seen: HashSet<PathBuf> = self.pending_files.iter().map(|f| f.path.clone()).collect();
        let mut added = 0usize;
        let mut limited = false;
        for f in found {
            if self.pending_files.len() >= MAX_PENDING_FILES {
                limited = true;
                break;
            }
            if seen.insert(f.path.clone()) {
                self.pending_files.push(f);
                added += 1;
            }
        }
        if added > 0 {
            self.page = Page::Transfer;
            self.connect = None;
        } else if !limited {
            self.toast("这些文件已经在列表里了", ToastKind::Info);
        }
        if limited {
            self.toast(format!("一次最多添加 {MAX_PENDING_FILES} 个文件"), ToastKind::Info);
        }
    }

    pub(crate) fn remove_pending(&mut self, index: usize) {
        if self.awaiting_send.is_some() {
            return;
        }
        if index < self.pending_files.len() {
            self.pending_files.remove(index);
        }
    }

    pub(crate) fn clear_pending(&mut self) {
        if self.awaiting_send.is_some() {
            return;
        }
        self.pending_files.clear();
    }

    pub(crate) fn send_files(&mut self) {
        if self.awaiting_send.is_some() {
            return;
        }
        let Some(peer) = self.selected_peer().cloned() else {
            self.toast("请先选择要发送到的设备", ToastKind::Info);
            return;
        };
        if self.pending_files.is_empty() {
            return;
        }
        let files = self.pending_files.clone();
        let metas: Vec<FileMeta> = files.iter().map(|f| f.meta.clone()).collect();
        let total_bytes = files.iter().map(|f| f.meta.size).sum();
        self.awaiting_send = Some(AwaitingSend {
            files: metas,
            total_bytes,
        });
        self.net.command(NetCommand::SendFiles {
            to: peer.addr,
            files,
        });
        self.toast(format!("已向 {} 发送请求，等待接收…", peer.name), ToastKind::Info);
    }

    pub(crate) fn start_watch(&mut self, peer: Peer) {
        // A new Watch replaces the current one, so switching screens from the
        // top bar is just another Watch: the network cancels the old session.
        if self.share_starting || matches!(self.stage, Stage::Sharing { .. }) {
            return;
        }
        self.release_remote_buttons();
        self.screen_menu_open = false;
        self.screen_menu_rect = egui::Rect::NOTHING;
        self.control_enabled = true;
        self.stage = Stage::WatchWaiting {
            peer_name: peer.name.clone(),
        };
        self.remote_tex = None;
        self.remote_seq = 0;
        self.remote_size = None;
        self.remote_error = None;
        self.view_rect = None;
        self.remote_buttons = [false; 3];
        self.last_remote_pointer = None;
        self.watch_frame_times.clear();
        self.net.command(NetCommand::Watch { peer });
    }

    pub(crate) fn start_share(&mut self) {
        if self.share_starting || self.stage.is_active() {
            return;
        }
        if self.monitors.is_empty() {
            self.load_monitors();
            if self.monitors.is_empty() {
                self.toast(
                    self.monitor_error
                        .clone()
                        .unwrap_or_else(|| "无法读取屏幕，请检查屏幕录制权限".into()),
                    ToastKind::Error,
                );
                return;
            }
        }
        self.share_starting = true;
        self.net.command(NetCommand::StartSharing {
            monitor_index: self.monitor_idx,
            quality: self.quality,
            fps: TARGET_FPS,
        });
        if crate::input::permission() == crate::input::InputPermission::Denied {
            // Remote control is the point of sharing on this Mac; ask for the
            // Accessibility permission once, right when sharing starts.
            crate::input::request_permission();
            self.toast(
                "若要允许对方远程控制，请在 系统设置 → 隐私与安全性 → 辅助功能 中开启 Mira",
                ToastKind::Info,
            );
        }
    }

    pub(crate) fn set_fullscreen(&mut self, ctx: &Context, on: bool) {
        if self.fullscreen == on {
            return;
        }
        self.fullscreen = on;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(on));
    }

    /// Leave the immersive screen stage immediately and tell the network.
    pub(crate) fn stop_stage(&mut self, ctx: &Context) {
        let was_sharing = matches!(self.stage, Stage::Sharing { .. });
        let was_watching = matches!(self.stage, Stage::WatchWaiting { .. } | Stage::Watching { .. });
        if was_watching {
            self.release_remote_buttons();
        }
        self.stage = Stage::None;
        self.share_starting = false;
        self.screen_menu_open = false;
        self.screen_menu_rect = egui::Rect::NOTHING;
        self.view_rect = None;
        self.remote_buttons = [false; 3];
        self.last_remote_pointer = None;
        if was_sharing {
            self.net.command(NetCommand::StopSharing);
            self.preview_tex = None;
            self.preview_seq = 0;
        }
        if was_watching {
            self.net.command(NetCommand::StopWatching);
            self.remote_tex = None;
            self.remote_seq = 0;
            self.remote_size = None;
            self.remote_error = None;
            self.watch_frame_times.clear();
        }
        if self.fullscreen {
            self.set_fullscreen(ctx, false);
        }
    }

    pub(crate) fn respond_incoming(&mut self, accept: bool) {
        let Some(req) = self.incoming.pop_front() else {
            return;
        };
        let request_id = req.request_id();
        self.net.command(NetCommand::Respond { request_id, accept });
        match req {
            IncomingRequest::Files { .. } => {
                if accept {
                    self.page = Page::Transfer;
                } else {
                    self.toast("已拒绝文件请求", ToastKind::Info);
                }
            }
            IncomingRequest::View { .. } => {
                if accept {
                    self.toast("已允许对方远程控制", ToastKind::Ok);
                } else {
                    self.toast("已拒绝远程控制请求", ToastKind::Info);
                }
            }
        }
    }

    pub(crate) fn open_connect_dialog(&mut self) {
        self.connect = Some(ConnectDialog {
            addr: String::new(),
            error: None,
            focus_pending: true,
        });
    }

    pub(crate) fn submit_connect(&mut self) {
        let Some(dialog) = self.connect.take() else {
            return;
        };
        let addr = dialog.addr.trim().to_string();
        if addr.is_empty() {
            self.connect = Some(ConnectDialog {
                addr,
                error: Some("请输入另一台电脑上显示的地址".into()),
                focus_pending: true,
            });
            return;
        }
        self.net.command(NetCommand::AddPeer { addr });
        self.toast("正在连接设备…", ToastKind::Info);
    }

    // ---- network event handling ------------------------------------------------

    fn reconcile_selection(&mut self) {
        let still_there = self
            .selected_peer
            .as_deref()
            .is_some_and(|id| self.peers.iter().any(|p| p.id == id));
        if !still_there {
            self.selected_peer = self.peers.first().map(|p| p.id.clone());
        }
    }

    fn handle_net_event(&mut self, ctx: &Context, ev: NetEvent) {
        match ev {
            NetEvent::Peers(list) => {
                self.peers = list;
                self.reconcile_selection();
            }
            NetEvent::IncomingFileOffer {
                request_id,
                from,
                files,
                total_bytes,
            } => {
                if !self.cfg.confirm_files {
                    self.net
                        .command(NetCommand::Respond { request_id, accept: true });
                } else {
                    self.incoming.push_back(IncomingRequest::Files {
                        request_id,
                        from,
                        files,
                        total_bytes,
                    });
                }
            }
            NetEvent::IncomingViewRequest { request_id, from } => {
                if !self.cfg.confirm_view {
                    self.net
                        .command(NetCommand::Respond { request_id, accept: true });
                } else {
                    self.incoming
                        .push_back(IncomingRequest::View { request_id, from });
                }
            }
            NetEvent::Transfer(t) => self.handle_transfer_event(t),
            NetEvent::Share(ev) => match ev {
                ShareEvent::Started {
                    monitor_name,
                    width,
                    height,
                    quality,
                } => {
                    self.share_starting = false;
                    self.preview_tex = None;
                    self.preview_seq = 0;
                    self.stage = Stage::Sharing {
                        monitor_name,
                        width,
                        height,
                        quality,
                        viewers: 0,
                    };
                }
                ShareEvent::Failed(msg) => {
                    self.share_starting = false;
                    self.toast(msg, ToastKind::Error);
                }
                ShareEvent::Viewers(n) => {
                    if let Stage::Sharing { viewers, .. } = &mut self.stage {
                        *viewers = n;
                    }
                }
                ShareEvent::Stopped => {
                    self.share_starting = false;
                    if matches!(self.stage, Stage::Sharing { .. }) {
                        self.stage = Stage::None;
                    }
                    self.preview_tex = None;
                    self.preview_seq = 0;
                }
            },
            NetEvent::Watch(ev) => match ev {
                WatchEvent::Started {
                    peer_id: _,
                    peer_name,
                    addr,
                } => {
                    let expected = match &self.stage {
                        Stage::WatchWaiting { peer_name } => Some(peer_name.clone()),
                        Stage::Watching { peer_name, .. } => Some(peer_name.clone()),
                        _ => None,
                    };
                    // Ignore a late Started from a session we already replaced.
                    if expected.as_deref() == Some(peer_name.as_str()) {
                        self.remote_tex = None;
                        self.remote_seq = 0;
                        self.remote_size = None;
                        self.remote_error = None;
                        self.watch_frame_times.clear();
                        self.stage = Stage::Watching {
                            peer_name,
                            addr,
                            started: Instant::now(),
                        };
                    }
                }
                WatchEvent::Rejected { peer_name, message } => {
                    if self.current_watch_peer().as_deref() == Some(peer_name.as_str()) {
                        self.clear_watch_state(ctx);
                        self.toast(message, ToastKind::Error);
                    }
                }
                WatchEvent::Failed { peer_name, message } => {
                    if self.current_watch_peer().as_deref() == Some(peer_name.as_str()) {
                        self.clear_watch_state(ctx);
                        self.toast(format!("无法连接 {peer_name}：{message}"), ToastKind::Error);
                    }
                }
                WatchEvent::Ended { peer_name, reason } => {
                    // When the user switches screens, the old session's Ended
                    // can arrive after the new WatchWaiting/Watching is set.
                    // Only the session that matches the current stage ends UI.
                    if self.current_watch_peer().as_deref() == Some(peer_name.as_str()) {
                        self.clear_watch_state(ctx);
                        if let Some(reason) = reason {
                            if !reason.trim().is_empty() {
                                self.toast(reason, ToastKind::Info);
                            }
                        }
                    }
                }
            },
            NetEvent::Notice { kind, text } => {
                let tk = match kind {
                    NoticeKind::Info => ToastKind::Info,
                    NoticeKind::Error => ToastKind::Error,
                };
                self.toast(text, tk);
            }
        }
    }

    pub(crate) fn current_watch_peer(&self) -> Option<String> {
        match &self.stage {
            Stage::WatchWaiting { peer_name } | Stage::Watching { peer_name, .. } => {
                Some(peer_name.clone())
            }
            _ => None,
        }
    }

    /// Reset local watch UI state without touching the network (the session has
    /// already ended or is being replaced).
    fn clear_watch_state(&mut self, ctx: &Context) {
        self.stage = Stage::None;
        self.remote_tex = None;
        self.remote_seq = 0;
        self.remote_size = None;
        self.remote_error = None;
        self.watch_frame_times.clear();
        self.screen_menu_open = false;
        self.screen_menu_rect = egui::Rect::NOTHING;
        self.view_rect = None;
        self.remote_buttons = [false; 3];
        self.last_remote_pointer = None;
        if self.fullscreen {
            self.set_fullscreen(ctx, false);
        }
    }

    fn handle_transfer_event(&mut self, t: Transfer) {
        // The sender-side awaiting state is keyed by the exact file list: the
        // UI holds the queue until the remote side accepts, so a decline keeps
        // the files ready for another try.
        if t.direction == Direction::Send {
            let matches_awaiting = self
                .awaiting_send
                .as_ref()
                .is_some_and(|aw| aw.files == t.files);
            if matches_awaiting {
                match t.status {
                    TransferStatus::Active | TransferStatus::Completed => {
                        self.awaiting_send = None;
                        self.pending_files.clear();
                    }
                    TransferStatus::Declined => {
                        self.awaiting_send = None;
                        self.toast(
                            t.error
                                .clone()
                                .filter(|e| !e.trim().is_empty())
                                .unwrap_or_else(|| format!("{} 拒绝了文件请求", t.peer_name)),
                            ToastKind::Info,
                        );
                        return;
                    }
                    TransferStatus::Failed | TransferStatus::Canceled => {
                        self.awaiting_send = None;
                        let msg = t
                            .error
                            .clone()
                            .filter(|e| !e.trim().is_empty())
                            .unwrap_or_else(|| "文件发送失败".into());
                        self.toast(msg, ToastKind::Error);
                        return;
                    }
                }
            }
        }

        let previous_status = self
            .transfers
            .iter()
            .find(|x| x.id == t.id)
            .map(|x| x.status);
        if let Some(pos) = self.transfers.iter().position(|x| x.id == t.id) {
            self.transfers[pos] = t.clone();
        } else {
            self.transfers.insert(0, t.clone());
        }

        if previous_status != Some(TransferStatus::Completed) {
            match (t.direction, t.status) {
                (Direction::Send, TransferStatus::Completed) => {
                    self.toast(format!("已发送到 {}", t.peer_name), ToastKind::Ok);
                }
                (Direction::Receive, TransferStatus::Completed) => {
                    let n = t.files.len();
                    let name = t.files.first().map(|f| f.name.clone()).unwrap_or_default();
                    let text = if n == 1 {
                        format!("已收到「{}」", short_label(&name, 24))
                    } else {
                        format!("已收到 {n} 个文件")
                    };
                    self.toast(text, ToastKind::Ok);
                }
                (Direction::Receive, TransferStatus::Failed) => {
                    if let Some(err) = &t.error {
                        self.toast(format!("接收失败：{err}"), ToastKind::Error);
                    }
                }
                _ => {}
            }
        }

        // Keep the session history bounded: a handful of recent completed rows
        // is plenty; active transfers are never dropped.
        if self.transfers.len() > 24 {
            let mut keep: Vec<Transfer> = Vec::new();
            let mut finished_kept = 0usize;
            for tr in self.transfers.drain(..) {
                if tr.status == TransferStatus::Active || finished_kept < 12 {
                    if tr.status != TransferStatus::Active {
                        finished_kept += 1;
                    }
                    keep.push(tr);
                }
            }
            self.transfers = keep;
        }
    }

    fn poll_net(&mut self, ctx: &Context) {
        while let Some(ev) = self.net.try_recv() {
            self.handle_net_event(ctx, ev);
        }
    }

    fn handle_dropped_files(&mut self, ctx: &Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        if self.connect.is_some() || !self.incoming.is_empty() {
            return;
        }
        if self.stage.is_active() {
            return;
        }
        self.add_paths(dropped);
    }

    fn handle_shortcuts(&mut self, ctx: &Context) {
        let (escape, f11) = ctx.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::F11)));
        if escape && !self.incoming.is_empty() {
            self.respond_incoming(false);
            return;
        }
        if escape && self.connect.is_some() {
            self.connect = None;
            return;
        }
        if f11 && matches!(self.stage, Stage::Watching { .. } | Stage::Sharing { .. }) {
            let on = !self.fullscreen;
            self.set_fullscreen(ctx, on);
            self.suppress_remote_keys_once = true;
            return;
        }
        if !escape {
            return;
        }
        match self.stage.clone() {
            Stage::Watching { .. } => {
                if self.screen_menu_open {
                    self.screen_menu_open = false;
                    self.screen_menu_rect = egui::Rect::NOTHING;
                    self.suppress_remote_keys_once = true;
                } else if self.fullscreen {
                    self.set_fullscreen(ctx, false);
                    self.suppress_remote_keys_once = true;
                } else if !self.control_enabled {
                    self.stop_stage(ctx);
                }
                // While controlling in windowed mode, Escape goes to the remote
                // computer (see remote::handle_remote_input).
            }
            Stage::Sharing { .. } | Stage::WatchWaiting { .. } => {
                if self.screen_menu_open {
                    self.screen_menu_open = false;
                    self.screen_menu_rect = egui::Rect::NOTHING;
                } else if self.fullscreen {
                    self.set_fullscreen(ctx, false);
                } else {
                    self.stop_stage(ctx);
                }
            }
            Stage::None => {
                if self.fullscreen {
                    self.set_fullscreen(ctx, false);
                }
            }
        }
    }

    fn update_texture(&mut self, ctx: &Context, preview: bool, decoded: media::DecodedFrame) {
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [decoded.width, decoded.height],
            &decoded.rgba,
        );
        let opts = TextureOptions::LINEAR;
        let slot = if preview {
            &mut self.preview_tex
        } else {
            &mut self.remote_tex
        };
        match slot {
            Some(tex) => tex.set(image, opts),
            None => {
                *slot = Some(ctx.load_texture(
                    if preview { "mira-preview" } else { "mira-remote" },
                    image,
                    opts,
                ));
            }
        }
    }

    fn poll_frames(&mut self, ctx: &Context) {
        if matches!(self.stage, Stage::Sharing { .. }) {
            if let Some(frame) = self.net.preview_frame() {
                if frame.seq != self.preview_seq {
                    self.preview_seq = frame.seq;
                    if let Ok(decoded) = media::decode_jpeg(&frame) {
                        self.update_texture(ctx, true, decoded);
                    }
                }
            }
        }
        if matches!(self.stage, Stage::Watching { .. }) {
            if let Some(frame) = self.net.remote_frame() {
                if frame.seq != self.remote_seq {
                    self.remote_seq = frame.seq;
                    match media::decode_jpeg(&frame) {
                        Ok(decoded) => {
                            self.remote_error = None;
                            self.remote_size = Some((decoded.width as u32, decoded.height as u32));
                            self.watch_frame_times.push_back(Instant::now());
                            while self.watch_frame_times.len() > 30 {
                                self.watch_frame_times.pop_front();
                            }
                            self.update_texture(ctx, false, decoded);
                        }
                        Err(e) => {
                            self.remote_error = Some(e);
                        }
                    }
                }
            }
        }
    }

    fn sync_window_title(&mut self, ctx: &Context) {
        // Keep the native window title useful in Mission Control / window lists.
        let title = format!("Mira · {}", self.cfg.device_name);
        if ctx.input(|i| i.viewport().title.as_deref() != Some(title.as_str())) {
            ctx.send_viewport_cmd(ViewportCommand::Title(title));
        }
    }
}

fn short_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

impl eframe::App for MiraApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [
            theme::PAPER.r() as f32 / 255.0,
            theme::PAPER.g() as f32 / 255.0,
            theme::PAPER.b() as f32 / 255.0,
            1.0,
        ]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.sync_window_title(&ctx);
        self.poll_net(&ctx);
        self.handle_dropped_files(&ctx);
        self.handle_shortcuts(&ctx);
        self.poll_frames(&ctx);

        // Events arrive over channels, so wake the UI regularly. Animations
        // and video need a faster cadence than an idle page.
        let mut repaint = Duration::from_millis(50);
        if self.stage.is_active() || self.share_starting || self.awaiting_send.is_some() {
            repaint = repaint.min(Duration::from_millis(16));
        }
        let now = Instant::now();
        if let Some(t) = &self.toast {
            if now >= t.until {
                self.toast = None;
            } else {
                repaint = repaint.min((t.until - now).max(Duration::from_millis(16)));
            }
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(theme::PAPER))
            .show(ui, |ui| {
                let full = ui.max_rect();
                if self.stage.is_active() {
                    self.draw_stage(ui, &ctx, full);
                } else {
                    self.draw_shell(ui, &ctx, full);
                }
            });

        self.draw_dialogs(&ctx);
        self.draw_toast(&ctx);
        debug::tick(self, &ctx);
        ctx.request_repaint_after(repaint);
    }
}
