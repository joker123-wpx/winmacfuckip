//! Mira — lightweight LAN file transfer and HD screen sharing for macOS + Windows.

use anyhow::{Context, Result};
use eframe::egui;
use mira::app::MiraApp;
use mira::config::parse_args;
use mira::net::{NetConfig, NetHandle};
use std::process::ExitCode;

fn main() -> ExitCode {
    match real_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Mira 无法启动：{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn real_main() -> Result<()> {
    let opts = match parse_args(std::env::args().skip(1)) {
        Ok(o) => o,
        Err(msg) if msg.is_empty() => {
            print!("{}", mira::config::usage());
            return Ok(());
        }
        Err(msg) if msg.starts_with("mira ") => {
            println!("{msg}");
            return Ok(());
        }
        Err(msg) => anyhow::bail!("{msg}"),
    };

    let download_dir = opts.config.ensure_download_dir();
    let net_cfg = NetConfig {
        device_id: opts.config.device_id.clone(),
        device_name: opts.config.device_name.clone(),
        tcp_port: opts.tcp_port,
        udp_port: opts.udp_port,
        download_dir,
        initial_peers: opts.initial_peers.clone(),
        enable_discovery: opts.enable_discovery,
    };
    let net = NetHandle::start(net_cfg).context("无法启动局域网服务（请检查端口是否被占用）")?;

    let icon = load_icon().unwrap_or_else(|e| {
        eprintln!("[mira] app icon unavailable: {e}");
        egui::IconData::default()
    });

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Mira")
        .with_app_id("app.mira.desktop")
        .with_inner_size([1220.0, 790.0])
        .with_min_inner_size([1060.0, 680.0])
        .with_icon(icon)
        .with_drag_and_drop(true);

    if cfg!(target_os = "macos") {
        // Native traffic lights + shadow + resize, but our content owns the
        // full window behind them. The dark sidebar gives the lights a home.
        viewport = viewport
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
            .with_titlebar_buttons_shown(true)
            .with_resizable(true);
    } else {
        // Windows/Linux: borderless with custom controls drawn in chrome.rs.
        viewport = viewport
            .with_decorations(false)
            .with_resizable(true)
            .with_has_shadow(true);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "Mira",
        native_options,
        Box::new(move |cc| Ok(Box::new(MiraApp::new(cc, opts, net)))),
    )
    .map_err(|e| anyhow::anyhow!("无法创建桌面窗口：{e}"))
}

fn load_icon() -> Result<egui::IconData> {
    let bytes = include_bytes!("../assets/icon-256.png");
    let img = xcap::image::load_from_memory(bytes)
        .context("解析图标")?
        .to_rgba8();
    let (width, height) = img.dimensions();
    Ok(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}
