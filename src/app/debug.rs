//! Development-only visual harness.
//!
//! Set `MIRA_SHOT=/path/out.png` (optionally `MIRA_SHOT_STATE=<fixture>`) to
//! render one deterministic UI state with synthetic demo data and save the app
//! framebuffer, then exit. This is used for UI review and the README previews.
//! Normal runs never read these variables and never create fake peers.

use super::*;
use crate::media::MonitorInfo;
use crate::model::{FileMeta, LocalFile, Platform};
use crate::net::{Direction, Transfer, TransferStatus};
use eframe::egui::{self, Color32, ColorImage, Context, Id, Order, Sense, TextureHandle, TextureOptions};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(crate) struct DebugHarness {
    pub screenshot_path: PathBuf,
    pub state: String,
    pub delay: Duration,
    pub started: Instant,
    pub requested: bool,
    pub fake_chrome: bool,
}

impl DebugHarness {
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("MIRA_SHOT")?;
        let state = std::env::var("MIRA_SHOT_STATE").unwrap_or_else(|_| "transfer-empty".into());
        let delay_ms = std::env::var("MIRA_SHOT_DELAY_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(1100)
            .clamp(100, 10_000);
        let fake_chrome = std::env::var("MIRA_SHOT_CHROME")
            .map(|v| v != "0")
            .unwrap_or(true);
        Some(Self {
            screenshot_path: PathBuf::from(path),
            state,
            delay: Duration::from_millis(delay_ms),
            started: Instant::now(),
            requested: false,
            fake_chrome,
        })
    }
}

fn peer(id: &str, name: &str, platform: Platform, ip: &str, sharing: bool) -> Peer {
    Peer {
        id: id.into(),
        name: name.into(),
        platform,
        addr: format!("{ip}:47890").parse().expect("demo address"),
        sharing,
    }
}

fn demo_peers() -> Vec<Peer> {
    vec![
        peer("demo-mac-mini", "书房里的 Mac mini", Platform::Macos, "192.168.1.24", false),
        peer("demo-win", "工作室的 Windows PC", Platform::Windows, "192.168.1.31", false),
        peer("demo-air", "客厅的 MacBook Air", Platform::Macos, "192.168.1.42", false),
    ]
}

fn local(name: &str, dir: &str, size: u64) -> LocalFile {
    let rel_path = if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    };
    LocalFile {
        meta: FileMeta {
            name: name.to_string(),
            rel_path: rel_path.clone(),
            size,
        },
        path: PathBuf::from("/demo").join(rel_path),
    }
}

fn demo_pending() -> Vec<LocalFile> {
    vec![
        local("品牌视觉规范_v3.pdf", "", 8_912_000),
        local("产品演示_4K.mov", "", 246_400_000),
        local("IMG_2481.HEIC", "现场照片", 4_200_000),
        local("窗外夜景.jpg", "现场照片", 3_100_000),
    ]
}

fn meta(name: &str, dir: &str, size: u64) -> FileMeta {
    FileMeta {
        name: name.to_string(),
        rel_path: if dir.is_empty() {
            name.to_string()
        } else {
            format!("{dir}/{name}")
        },
        size,
    }
}

fn demo_remote(ctx: &Context) -> Option<TextureHandle> {
    let bytes = include_bytes!("../../assets/demo-remote.png");
    let img = xcap::image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let image = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
    Some(ctx.load_texture("mira-demo-remote", image, TextureOptions::LINEAR))
}

/// Populate a deterministic state. Called once after construction when the
/// screenshot env var is present.
pub(crate) fn apply_fixture(app: &mut MiraApp, ctx: &Context) {
    let Some(state) = app.debug.as_ref().map(|d| d.state.clone()) else {
        return;
    };
    let monitor = MonitorInfo {
        index: 0,
        name: "MacBook Pro 显示屏".into(),
        width: 3024,
        height: 1986,
        primary: true,
    };

    // Deterministic demo geometry, regardless of the real display setup.
    app.monitors = vec![monitor];
    app.monitor_idx = 0;
    app.monitor_error = None;

    match state.as_str() {
        "transfer-empty" => {
            app.peers = demo_peers();
            select_first(app);
            app.page = Page::Transfer;
        }
        "transfer-files" => {
            app.peers = demo_peers();
            select_first(app);
            app.pending_files = demo_pending();
            app.page = Page::Transfer;
        }
        "transfer-active" => {
            app.peers = demo_peers();
            select_first(app);
            app.page = Page::Transfer;
            app.transfers = demo_transfers(&app.cfg.download_dir);
        }
        "transfer-done" => {
            app.peers = demo_peers();
            select_first(app);
            app.page = Page::Transfer;
            let mut t = demo_transfers(&app.cfg.download_dir);
            t.retain(|x| x.status == TransferStatus::Completed);
            app.transfers = t;
        }
        "transfer-waiting" => {
            app.peers = demo_peers();
            select_first(app);
            app.pending_files = demo_pending();
            let files: Vec<FileMeta> = app.pending_files.iter().map(|f| f.meta.clone()).collect();
            let total = files.iter().map(|f| f.size).sum();
            app.awaiting_send = Some(AwaitingSend {
                files,
                total_bytes: total,
            });
            app.page = Page::Transfer;
        }
        "transfer-incoming" => {
            app.peers = demo_peers();
            select_first(app);
            app.page = Page::Transfer;
            let from = peer("demo-win", "工作室的 Windows PC", Platform::Windows, "192.168.1.31", false);
            let files = vec![
                meta("接口文档_v2.pdf", "", 2_800_000),
                meta("发布演示.mp4", "", 84_000_000),
                meta("设计素材包.zip", "", 126_000_000),
                meta("上线清单.md", "", 12_000),
                meta("二维码.png", "", 320_000),
            ];
            let total_bytes = files.iter().map(|f| f.size).sum();
            app.incoming.push_back(IncomingRequest::Files {
                request_id: 9001,
                from,
                files,
                total_bytes,
            });
        }
        "screen-idle" => {
            let mut peers = demo_peers();
            peers[0].sharing = true;
            app.peers = peers;
            select_first(app);
            app.page = Page::Screen;
        }
        "screen-sharing" => {
            app.peers = demo_peers();
            select_first(app);
            app.page = Page::Screen;
            app.preview_tex = demo_remote(ctx);
            app.preview_seq = 1;
            app.stage = Stage::Sharing {
                monitor_name: "MacBook Pro 显示屏".into(),
                width: 3024,
                height: 1986,
                quality: Quality::Hd,
                viewers: 1,
            };
        }
        "screen-sharing-idle" => {
            app.peers = demo_peers();
            select_first(app);
            app.page = Page::Screen;
            app.preview_tex = demo_remote(ctx);
            app.preview_seq = 1;
            app.stage = Stage::Sharing {
                monitor_name: "MacBook Pro 显示屏".into(),
                width: 3024,
                height: 1986,
                quality: Quality::Hd,
                viewers: 0,
            };
        }
        "screen-waiting" => {
            let mut peers = demo_peers();
            peers[0].sharing = true;
            app.peers = peers;
            select_first(app);
            app.page = Page::Screen;
            app.stage = Stage::WatchWaiting {
                peer_name: "书房里的 Mac mini".into(),
            };
        }
        "screen-watching" => {
            let mut peers = demo_peers();
            peers[0].sharing = true;
            app.peers = peers;
            select_first(app);
            app.page = Page::Screen;
            app.remote_tex = demo_remote(ctx);
            app.remote_size = Some((1600, 1000));
            app.remote_seq = 42;
            let now = Instant::now();
            for i in 0..24 {
                app.watch_frame_times
                    .push_back(now - Duration::from_millis((24 - i) * 33));
            }
            app.stage = Stage::Watching {
                peer_name: "书房里的 Mac mini".into(),
                addr: "192.168.1.24:47890".parse().expect("demo address"),
                started: now - Duration::from_secs(42),
            };
            app.control_enabled = true;
            app.screen_menu_open = false;
        }
        "screen-menu" => {
            let mut peers = demo_peers();
            peers[0].sharing = true;
            peers[2].sharing = true;
            app.peers = peers;
            select_first(app);
            app.page = Page::Screen;
            app.remote_tex = demo_remote(ctx);
            app.remote_size = Some((1600, 1000));
            app.remote_seq = 42;
            let now = Instant::now();
            for i in 0..24 {
                app.watch_frame_times
                    .push_back(now - Duration::from_millis((24 - i) * 33));
            }
            app.stage = Stage::Watching {
                peer_name: "书房里的 Mac mini".into(),
                addr: "192.168.1.24:47890".parse().expect("demo address"),
                started: now - Duration::from_secs(42),
            };
            app.control_enabled = true;
            app.screen_menu_open = true;
        }
        "screen-view-request" => {
            let mut peers = demo_peers();
            peers[0].sharing = true;
            app.peers = peers;
            select_first(app);
            app.page = Page::Screen;
            app.preview_tex = demo_remote(ctx);
            app.preview_seq = 1;
            app.stage = Stage::Sharing {
                monitor_name: "MacBook Pro 显示屏".into(),
                width: 3024,
                height: 1986,
                quality: Quality::Hd,
                viewers: 0,
            };
            let from = peer("demo-mac-mini", "书房里的 Mac mini", Platform::Macos, "192.168.1.24", true);
            app.incoming.push_back(IncomingRequest::View {
                request_id: 9002,
                from,
            });
        }
        "connect-dialog" => {
            app.peers = demo_peers();
            select_first(app);
            app.page = Page::Transfer;
            app.connect = Some(ConnectDialog {
                addr: String::new(),
                error: None,
                focus_pending: false,
            });
        }
        "settings" => {
            app.peers = demo_peers();
            select_first(app);
            app.page = Page::Settings;
            app.name_draft = app.cfg.device_name.clone();
            app.cfg.download_dir = PathBuf::from("/Users/linmo/Downloads/Mira");
        }
        _ => {
            // Unknown fixture: behave like transfer-empty.
            app.peers = demo_peers();
            select_first(app);
            app.page = Page::Transfer;
        }
    }
}

fn select_first(app: &mut MiraApp) {
    app.selected_peer = app.peers.first().map(|p| p.id.clone());
}

fn demo_transfers(download_dir: &std::path::Path) -> Vec<Transfer> {
    let video_files = vec![
        meta("产品演示_4K.mov", "", 246_400_000),
        meta("品牌视觉规范_v3.pdf", "", 8_912_000),
        meta("现场照片.zip", "", 27_500_000),
    ];
    let total = video_files.iter().map(|f| f.size).sum();
    let active = Transfer {
        id: 101,
        direction: Direction::Send,
        peer_name: "书房里的 Mac mini".into(),
        files: video_files,
        total_bytes: total,
        bytes_done: 142_600_000,
        status: TransferStatus::Active,
        current_file: Some("产品演示_4K.mov".into()),
        saved_paths: Vec::new(),
        error: None,
    };
    let received_files = vec![
        meta("季度复盘_2026Q4.pdf", "", 3_400_000),
        meta("经营数据.xlsx", "", 1_200_000),
    ];
    let received_total = received_files.iter().map(|f| f.size).sum();
    let completed = Transfer {
        id: 100,
        direction: Direction::Receive,
        peer_name: "工作室的 Windows PC".into(),
        files: received_files.clone(),
        total_bytes: received_total,
        bytes_done: received_total,
        status: TransferStatus::Completed,
        current_file: None,
        saved_paths: received_files
            .iter()
            .map(|f| download_dir.join(&f.rel_path))
            .collect(),
        error: None,
    };
    vec![active, completed]
}

/// Called at the end of `ui()`: paint screenshot-only traffic lights and fire
/// the framebuffer capture once the fixture has settled.
pub(crate) fn tick(app: &mut MiraApp, ctx: &Context) {
    let Some(d) = app.debug.as_mut() else {
        return;
    };
    let fake_chrome = d.fake_chrome;
    let due = !d.requested && d.started.elapsed() >= d.delay;
    if due {
        d.requested = true;
        let path = d.screenshot_path.clone();
        ctx.request_screenshot(move |image| {
            let w = image.width() as u32;
            let h = image.height() as u32;
            let result = xcap::image::save_buffer(
                &path,
                image.as_raw(),
                w,
                h,
                xcap::image::ColorType::Rgba8,
            );
            let ok = result.is_ok();
            match result {
                Ok(()) => eprintln!("[mira-shot] saved {} ({}x{})", path.display(), w, h),
                Err(e) => eprintln!("[mira-shot] failed to save {}: {e}", path.display()),
            }
            std::process::exit(if ok { 0 } else { 1 });
        });
    }

    if fake_chrome && cfg!(target_os = "macos") {
        // Native traffic lights are drawn by the OS and therefore aren't part
        // of the framebuffer. Mirror them in screenshot fixtures only.
        egui::Area::new(Id::new("mira-shot-chrome"))
            .order(Order::Tooltip)
            .fixed_pos(egui::pos2(14.0, 16.0))
            .interactable(false)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(66.0, 16.0), Sense::hover());
                let p = ui.painter();
                let colors = [
                    Color32::from_rgb(0xFF, 0x5F, 0x57),
                    Color32::from_rgb(0xFE, 0xBC, 0x2E),
                    Color32::from_rgb(0x28, 0xC8, 0x40),
                ];
                for (i, c) in colors.iter().enumerate() {
                    p.circle_filled(
                        egui::pos2(rect.left() + 8.0 + i as f32 * 22.0, rect.center().y),
                        6.2,
                        *c,
                    );
                }
            });
    }
}
