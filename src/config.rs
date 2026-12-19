//! Durable preferences and CLI options.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub device_id: String,
    pub device_name: String,
    pub download_dir: PathBuf,
    /// Ask before accepting an incoming batch of files.
    pub confirm_files: bool,
    /// Ask before letting another device watch this screen while sharing.
    pub confirm_view: bool,
}

fn friendly_hostname() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("scutil")
            .args(["--get", "ComputerName"])
            .output()
        {
            let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !name.is_empty() {
                return name;
            }
        }
    }
    let raw = hostname::get()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "Mira".to_string());
    let raw = raw.trim_end_matches(".local").trim_end_matches(".lan");
    if raw.is_empty() {
        "Mira".to_string()
    } else {
        raw.replace(['-', '_'], " ")
    }
}

impl Default for Config {
    fn default() -> Self {
        let download_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|p| p.to_path_buf()))
            .or_else(|| directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Mira");
        Self {
            device_id: uuid::Uuid::new_v4().to_string(),
            device_name: friendly_hostname(),
            download_dir,
            confirm_files: true,
            confirm_view: true,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Config>(&text) {
                Ok(mut cfg) => {
                    if cfg.device_id.trim().is_empty() {
                        cfg.device_id = uuid::Uuid::new_v4().to_string();
                    }
                    if cfg.device_name.trim().is_empty() {
                        cfg.device_name = friendly_hostname();
                    }
                    cfg
                }
                Err(e) => {
                    eprintln!("[mira] ignoring invalid config at {}: {e}", path.display());
                    Config::default()
                }
            },
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("创建配置目录 {}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("写入 {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("保存 {}", path.display()))?;
        Ok(())
    }

    pub fn ensure_download_dir(&self) -> PathBuf {
        let dir = self.download_dir.clone();
        let _ = std::fs::create_dir_all(&dir);
        dir
    }
}

/// Everything main() resolved from CLI flags and defaults.
#[derive(Clone, Debug)]
pub struct LaunchOptions {
    pub config_path: PathBuf,
    pub config: Config,
    pub tcp_port: u16,
    pub udp_port: u16,
    pub initial_peers: Vec<String>,
    pub enable_discovery: bool,
}

pub const DEFAULT_TCP_PORT: u16 = 47890;
pub const DEFAULT_UDP_PORT: u16 = 47891;

pub fn default_data_dir() -> PathBuf {
    if let Some(dirs) = directories::ProjectDirs::from("app", "Mira", "Mira") {
        // On macOS this becomes ~/Library/Application Support/app.Mira.Mira;
        // prefer a calmer, predictable folder there and in %APPDATA% on Windows.
        let base = dirs.data_dir().to_path_buf();
        if let Some(parent) = base.parent() {
            return parent.join("Mira");
        }
        base
    } else {
        PathBuf::from(".mira")
    }
}

pub fn usage() -> &'static str {
    "Mira — LAN file transfer & HD screen sharing\n\n\
USAGE:\n    mira [OPTIONS]\n\n\
OPTIONS:\n    --name <NAME>          Override this device's display name for this run\n\
    --port <PORT>          Preferred TCP port (default 47890; next free is used if busy)\n\
    --udp-port <PORT>      UDP discovery port (default 47891)\n\
    --peer <IP[:PORT]>     Add a device manually at startup (repeatable)\n\
    --download-dir <DIR>   Where incoming files are saved\n\
    --data-dir <DIR>       Where config.json is stored\n\
    --no-discovery         Disable UDP broadcast discovery (manual peers still work)\n\
    --reset-id             Generate a fresh device id\n\
    -h, --help             Show this help\n\
    -V, --version          Show version\n"
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> std::result::Result<LaunchOptions, String> {
    let mut it = args.into_iter().peekable();
    let mut name: Option<String> = None;
    let mut port = DEFAULT_TCP_PORT;
    let mut udp_port = DEFAULT_UDP_PORT;
    let mut initial_peers = Vec::new();
    let mut download_dir: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut no_discovery = false;
    let mut reset_id = false;

    while let Some(arg) = it.next() {
        let mut take = |flag: &str| -> std::result::Result<String, String> {
            it.next().ok_or_else(|| format!("{flag} 需要一个参数"))
        };
        match arg.as_str() {
            "--name" => {
                let v = take("--name")?;
                if v.trim().is_empty() {
                    return Err("--name 不能为空".into());
                }
                name = Some(v.trim().chars().take(40).collect());
            }
            "--port" => port = take("--port")?.parse::<u16>().map_err(|_| "--port 需要 1–65535 的端口号".to_string())?,
            "--udp-port" => {
                udp_port = take("--udp-port")?.parse::<u16>().map_err(|_| "--udp-port 需要 1–65535 的端口号".to_string())?
            }
            "--peer" => {
                let v = take("--peer")?;
                if !v.trim().is_empty() {
                    initial_peers.push(v.trim().to_string());
                }
            }
            "--download-dir" => download_dir = Some(PathBuf::from(take("--download-dir")?)),
            "--data-dir" => data_dir = Some(PathBuf::from(take("--data-dir")?)),
            "--no-discovery" => no_discovery = true,
            "--reset-id" => reset_id = true,
            "-h" | "--help" => return Err(String::new()),
            "-V" | "--version" => return Err(format!("mira {}", env!("CARGO_PKG_VERSION"))),
            other => return Err(format!("未知参数：{other}\n运行 mira --help 查看用法")),
        }
    }
    if port == 0 || udp_port == 0 {
        return Err("端口号不能为 0".into());
    }

    let data_dir = data_dir.unwrap_or_else(default_data_dir);
    let config_path = data_dir.join("config.json");
    let mut config = Config::load(&config_path);
    if let Some(n) = name {
        config.device_name = n;
    }
    if let Some(d) = download_dir {
        config.download_dir = d;
    }
    if reset_id {
        config.device_id = uuid::Uuid::new_v4().to_string();
    }
    let _ = config.ensure_download_dir();
    let _ = config.save(&config_path);

    Ok(LaunchOptions {
        config_path,
        config,
        tcp_port: port,
        udp_port,
        initial_peers,
        enable_discovery: !no_discovery,
    })
}
