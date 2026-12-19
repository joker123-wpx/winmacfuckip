//! Shared engine state, startup wiring and the command loop.
//!
//! `Engine` is the single `Arc` shared by all async tasks (accept loop,
//! discovery, manual refresh, transfers, screen viewers and watchers).  It
//! holds the peer table, pending approval requests, share/watch state and the
//! event + frame channels the UI reads from.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch, Notify, Semaphore};

use crate::media::{CaptureHandle, Quality, ScreenFrame};
use crate::model::{Peer, Platform};

use super::peer::{clean_device_name, detect_local_ip, PeerTable};
use super::protocol::{
    friendly_io_error, FromInfo, Hello, PROTOCOL_MAGIC, PROTOCOL_VERSION,
};
use super::{
    discovery, files, screen, server, NetCommand, NetConfig, NetEvent, NoticeKind,
};

// ---- timeouts (all generous enough for a LAN, short enough to fail visibly) ----

/// Time allowed to accept a TCP connection and deliver its first frame.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// Time allowed for the TCP connect of a manual hello / outgoing transfer.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a user has to answer an incoming file offer or view request.
pub(crate) const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);
/// The peer waiting for our approval waits slightly longer than we do, so its
/// own timeout/reject message wins the race.
pub(crate) const ACCEPT_WAIT_TIMEOUT: Duration = Duration::from_secs(75);
/// Maximum silence while streaming file chunks / waiting for the next file
/// control frame before the transfer is declared failed.
pub(crate) const TRANSFER_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// How long the sender waits for `batch_done` after sending `batch_end`
/// (the receiver may still be flushing + syncing the last file to disk).
pub(crate) const BATCH_DONE_TIMEOUT: Duration = Duration::from_secs(180);
/// How long a watcher waits for the next screen frame before ending.
pub(crate) const WATCH_FRAME_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout for writing one screen frame to a viewer.
pub(crate) const FRAME_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
/// Manual peers re-exchange `hello` this often (also triggered immediately on
/// local name/sharing changes) so they work when UDP discovery is blocked.
pub(crate) const MANUAL_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// Per-peer timeout for a background manual hello refresh.
pub(crate) const MANUAL_REFRESH_TIMEOUT: Duration = Duration::from_millis(2500);
/// UDP discovery broadcast period.
pub(crate) const DISCOVERY_INTERVAL: Duration = Duration::from_millis(1500);
/// Progress events are throttled to roughly this interval.
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);
/// Maximum simultaneous viewers of one share.
pub(crate) const MAX_VIEWERS: usize = 8;
/// Maximum simultaneous TCP connections handled (incoming offers, viewers,
/// hello probes).  Excess connections are dropped rather than queued.
pub(crate) const MAX_CONNECTIONS: usize = 256;
/// Timeout for writing one `input` message to the share server while watching.
pub(crate) const INPUT_SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// Info about the currently running local share.
#[derive(Clone, Debug)]
pub(crate) struct ShareInfo {
    pub monitor_name: String,
    pub width: u32,
    pub height: u32,
    pub quality: Quality,
    pub fps: u32,
    /// xcap display index passed to `StartSharing`; the input injector maps
    /// normalized coordinates into this monitor's area.
    pub monitor_index: usize,
}

/// Stop signal for one viewer connection.
#[derive(Debug)]
pub(crate) struct ViewerCtl {
    pub stop: watch::Sender<bool>,
}

pub(crate) struct ShareState {
    pub active: bool,
    /// Bumped whenever a share session starts or stops; in-flight start tasks
    /// and pending approvals compare this to detect that they became stale.
    pub epoch: u64,
    pub info: Option<ShareInfo>,
    /// Set false on stop so late capture callbacks don't publish frames.
    pub live: Arc<AtomicBool>,
    pub capture: Option<CaptureHandle>,
    pub viewers: HashMap<u64, ViewerCtl>,
    pub next_viewer: u64,
}

impl Default for ShareState {
    fn default() -> Self {
        Self {
            active: false,
            epoch: 0,
            info: None,
            live: Arc::new(AtomicBool::new(false)),
            capture: None,
            viewers: HashMap::new(),
            next_viewer: 0,
        }
    }
}

#[derive(Default)]
pub(crate) struct WatchState {
    pub active: bool,
    pub epoch: u64,
    pub peer_name: String,
    pub cancel: Option<watch::Sender<bool>>,
    /// Bounded queue of remote-control events for the *current* watch session;
    /// `None` until the peer accepted (so input is only forwarded while
    /// watching) and cleared on stop/replace/terminal event so stale input can
    /// never leak into a new session.  `screen::route_input` pushes into it and
    /// the active `run_watch` task drains it.
    pub input: Option<Arc<screen::InputQueue>>,
}

/// All mutable state shared by the network tasks.
pub(crate) struct Engine {
    pub device_id: String,
    pub name: StdMutex<String>,
    pub platform: Platform,
    pub tcp_port: u16,
    pub udp_port: u16,
    pub download_dir: PathBuf,
    pub events_tx: mpsc::UnboundedSender<NetEvent>,
    pub peers: StdMutex<PeerTable>,
    pub pending: StdMutex<HashMap<u64, oneshot::Sender<bool>>>,
    pub next_id: AtomicU64,
    pub share: StdMutex<ShareState>,
    pub watch: StdMutex<WatchState>,
    pub preview_tx: watch::Sender<Option<ScreenFrame>>,
    pub remote_tx: watch::Sender<Option<ScreenFrame>>,
    pub udp_socket: Option<Arc<tokio::net::UdpSocket>>,
    pub refresh_notify: Notify,
    /// Destination paths reserved by in-flight incoming batches (lowercased
    /// keys, so case-insensitive filesystems never collide either).
    pub reserved_paths: Arc<StdMutex<HashSet<PathBuf>>>,
    pub conn_sem: Arc<Semaphore>,
}

impl Engine {
    // Poison-safe lock helpers: a panicked task must not take the whole app
    // down; the data protected here is simple state that is safe to reuse.
    pub(crate) fn name_lock(&self) -> MutexGuard<'_, String> {
        self.name.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub(crate) fn peers_lock(&self) -> MutexGuard<'_, PeerTable> {
        self.peers.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub(crate) fn pending_lock(&self) -> MutexGuard<'_, HashMap<u64, oneshot::Sender<bool>>> {
        self.pending.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub(crate) fn share_lock(&self) -> MutexGuard<'_, ShareState> {
        self.share.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub(crate) fn watch_lock(&self) -> MutexGuard<'_, WatchState> {
        self.watch.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn emit(&self, event: NetEvent) {
        // Unbounded channel: never blocks a network task; only fails when the
        // UI handle (and therefore the app) is gone.
        let _ = self.events_tx.send(event);
    }

    pub(crate) fn notice(&self, kind: NoticeKind, text: impl Into<String>) {
        self.emit(NetEvent::Notice {
            kind,
            text: text.into(),
        });
    }

    pub(crate) fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn name(&self) -> String {
        self.name_lock().clone()
    }

    pub(crate) fn is_sharing(&self) -> bool {
        self.share_lock().active
    }

    pub(crate) fn from_info(&self) -> FromInfo {
        FromInfo {
            device_id: self.device_id.clone(),
            name: self.name(),
            platform: self.platform,
            tcp_port: self.tcp_port,
        }
    }

    /// Current hello payload (also used for UDP discovery broadcasts, so it
    /// always reflects the latest local name and sharing state).
    pub(crate) fn hello(&self) -> Hello {
        Hello {
            magic: PROTOCOL_MAGIC.to_string(),
            version: PROTOCOL_VERSION,
            device_id: self.device_id.clone(),
            name: self.name(),
            platform: self.platform,
            tcp_port: self.tcp_port,
            udp_port: self.udp_port,
            sharing: self.is_sharing(),
        }
    }

    pub(crate) fn emit_peers(&self) {
        let peers = self.peers_lock().snapshot();
        self.emit(NetEvent::Peers(peers));
    }

    pub(crate) fn emit_peers_if_changed(&self, changed: bool) {
        if changed {
            self.emit_peers();
        }
    }

    pub(crate) fn peer_for_from(&self, from: &FromInfo, remote: SocketAddr) -> Peer {
        let table = self.peers_lock();
        super::peer::peer_from_info(&table, from, remote)
    }

    pub(crate) fn peer_name_for_addr(&self, addr: SocketAddr) -> String {
        self.peers_lock()
            .name_for_addr(addr)
            .unwrap_or_else(|| addr.ip().to_string())
    }

    /// Register an approval request and return its id plus the oneshot the
    /// connection task awaits.  `NetCommand::Respond` completes it.
    pub(crate) fn register_request(&self) -> (u64, oneshot::Receiver<bool>) {
        let id = self.next_id();
        let (tx, rx) = oneshot::channel();
        self.pending_lock().insert(id, tx);
        (id, rx)
    }

    /// Wait for `Respond` up to `timeout`.  `None` = declined by timeout or the
    /// response channel was dropped (engine shutting down).
    pub(crate) async fn await_response(
        &self,
        request_id: u64,
        rx: oneshot::Receiver<bool>,
        timeout: Duration,
    ) -> Option<bool> {
        let mut rx = rx;
        match tokio::time::timeout(timeout, &mut rx).await {
            Ok(Ok(accept)) => Some(accept),
            Ok(Err(_)) => None,
            Err(_) => {
                // If Respond removed the sender just before the timer fired,
                // the answer may already be waiting in the channel; honor it
                // instead of racing the user.
                let still_pending = self.pending_lock().remove(&request_id);
                if still_pending.is_none() {
                    if let Ok(accept) = rx.try_recv() {
                        return Some(accept);
                    }
                }
                None
            }
        }
    }

    /// Complete a pending approval request.  Unknown / expired ids are ignored.
    pub(crate) fn respond(&self, request_id: u64, accept: bool) {
        if let Some(tx) = self.pending_lock().remove(&request_id) {
            let _ = tx.send(accept);
        }
    }

    pub(crate) async fn update_name(self: &Arc<Self>, raw: String) {
        let Some(cleaned) = clean_device_name(&raw) else {
            self.notice(NoticeKind::Error, "设备名称不能为空");
            return;
        };
        *self.name_lock() = cleaned;
        // Peers learn about the new name immediately: UDP broadcast now and a
        // manual hello refresh on the next loop turn.
        self.refresh_notify.notify_one();
        discovery::broadcast_now(self).await;
    }

}

/// The pieces handed from startup to `NetHandle`.
pub(crate) struct Started {
    pub cmd_tx: mpsc::UnboundedSender<NetCommand>,
    pub event_rx: mpsc::UnboundedReceiver<NetEvent>,
    pub tcp_port: u16,
    pub udp_port: u16,
    pub local_ip: String,
    pub preview_rx: watch::Receiver<Option<ScreenFrame>>,
    pub remote_rx: watch::Receiver<Option<ScreenFrame>>,
    pub engine: Arc<Engine>,
}

/// Bind the TCP listener on the preferred port, falling back to the next 20
/// ports.  `0` lets the OS pick an ephemeral port.
///
/// Deliberately **no** `SO_REUSEADDR` here: on macOS/BSD it lets a wildcard
/// `0.0.0.0:P` bind succeed while another process is already listening on
/// `127.0.0.1:P` (and makes the OS hand out `P` to a `port 0` bind even though
/// a loopback listener owns it).  That would defeat "occupied -> try +1" and
/// let our listener steal/collide with a specific-address listener.  Without
/// it a live listener on any address makes the bind fail and we move to the
/// next port; a TIME_WAIT conflict after restart also simply moves to +1.
fn bind_tcp_listener(preferred: u16) -> anyhow::Result<(std::net::TcpListener, u16)> {
    use socket2::{Domain, Protocol, Socket, Type};

    let candidates: Vec<u16> = if preferred == 0 {
        vec![0]
    } else {
        (0..=20u16)
            .filter_map(|offset| preferred.checked_add(offset))
            .filter(|port| *port != 0)
            .collect()
    };

    let mut last_err: Option<std::io::Error> = None;
    for port in candidates {
        let attempt = (|| -> std::io::Result<std::net::TcpListener> {
            let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
            let bind_addr: SocketAddr = SocketAddr::from(([0, 0, 0, 0], port));
            socket.bind(&bind_addr.into())?;
            socket.listen(1024)?;
            socket.set_nonblocking(true)?;
            let listener: std::net::TcpListener = socket.into();
            Ok(listener)
        })();
        match attempt {
            Ok(listener) => {
                let actual = listener.local_addr()?.port();
                return Ok((listener, actual));
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(anyhow::anyhow!(
        "无法监听 TCP 端口（已尝试 {preferred} 起的 20 个端口）：{}",
        last_err
            .map(|e| friendly_io_error(&e))
            .unwrap_or_else(|| "没有可用端口".to_string())
    ))
}

/// Build the engine, bind sockets, spawn all tasks and return the handle
/// pieces plus the owned runtime (the caller stores it in `NetHandle`).
pub(crate) fn start_engine(config: NetConfig) -> anyhow::Result<(Started, tokio::runtime::Runtime)> {
    let NetConfig {
        device_id,
        device_name,
        tcp_port: preferred_tcp,
        udp_port: preferred_udp,
        download_dir,
        initial_peers,
        enable_discovery,
    } = config;

    std::fs::create_dir_all(&download_dir).map_err(|err| {
        anyhow::anyhow!(
            "无法创建下载目录 {}：{}",
            download_dir.display(),
            friendly_io_error(&err)
        )
    })?;

    let device_id: String = if device_id.trim().is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else {
        device_id.trim().chars().take(128).collect()
    };
    let device_name = clean_device_name(&device_name).unwrap_or_else(|| "Mira 用户".to_string());
    let platform = Platform::current();
    let local_ip = detect_local_ip();

    let (tcp_listener, tcp_port) = bind_tcp_listener(preferred_tcp)?;

    // UDP discovery socket: failures are non-fatal (manual peers still work).
    let mut udp_notice: Option<String> = None;
    let mut udp_std: Option<std::net::UdpSocket> = None;
    let mut udp_port: u16 = 0;
    if enable_discovery {
        match discovery::bind_udp_socket(preferred_udp) {
            Ok(sock) => {
                udp_port = sock
                    .local_addr()
                    .map(|addr| addr.port())
                    .unwrap_or(preferred_udp);
                udp_std = Some(sock);
            }
            Err(err) => {
                udp_notice = Some(format!(
                    "UDP 发现端口 {} 不可用（{}），已关闭自动发现；仍可手动添加设备。",
                    preferred_udp,
                    friendly_io_error(&err)
                ));
            }
        }
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("mira-net")
        .enable_all()
        .build()
        .map_err(|err| anyhow::anyhow!("无法启动网络运行时：{err}"))?;

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<NetCommand>();
    let (events_tx, event_rx) = mpsc::unbounded_channel::<NetEvent>();
    let (preview_tx, preview_rx) = watch::channel::<Option<ScreenFrame>>(None);
    let (remote_tx, remote_rx) = watch::channel::<Option<ScreenFrame>>(None);

    // Register sockets with the runtime reactor before building the engine.
    let (listener, udp_socket) = {
        let _enter = runtime.enter();
        let listener = tokio::net::TcpListener::from_std(tcp_listener)
            .map_err(|err| anyhow::anyhow!("无法监听 TCP 端口 {tcp_port}：{err}"))?;
        let udp_socket = match udp_std {
            Some(std_sock) => Some(Arc::new(
                tokio::net::UdpSocket::from_std(std_sock)
                    .map_err(|err| anyhow::anyhow!("无法初始化 UDP 发现：{err}"))?,
            )),
            None => None,
        };
        (listener, udp_socket)
    };

    let engine = Arc::new(Engine {
        device_id,
        name: StdMutex::new(device_name),
        platform,
        tcp_port,
        udp_port,
        download_dir,
        events_tx,
        peers: StdMutex::new(PeerTable::new()),
        pending: StdMutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
        share: StdMutex::new(ShareState::default()),
        watch: StdMutex::new(WatchState::default()),
        preview_tx,
        remote_tx,
        udp_socket: udp_socket.clone(),
        refresh_notify: Notify::new(),
        reserved_paths: Arc::new(StdMutex::new(HashSet::new())),
        conn_sem: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
    });

    // ---- spawn the long-lived tasks (all die with the runtime) ----
    {
        let engine = engine.clone();
        runtime.spawn(run_command_loop(engine, cmd_rx));
    }
    {
        let engine = engine.clone();
        runtime.spawn(server::accept_loop(engine, listener));
    }
    if let Some(sock) = udp_socket {
        let engine = engine.clone();
        runtime.spawn(discovery::discovery_loop(engine, sock));
    }
    {
        let engine = engine.clone();
        runtime.spawn(discovery::manual_refresh_loop(engine));
    }
    {
        let engine = engine.clone();
        runtime.spawn(peer_maintenance_loop(engine));
    }
    for raw in initial_peers {
        let engine = engine.clone();
        runtime.spawn(async move {
            discovery::add_peer(engine, raw).await;
        });
    }
    if let Some(text) = udp_notice {
        engine.notice(NoticeKind::Error, text);
    }

    Ok((
        Started {
            cmd_tx,
            event_rx,
            tcp_port,
            udp_port,
            local_ip,
            preview_rx,
            remote_rx,
            engine,
        },
        runtime,
    ))
}

/// Consume `NetCommand`s until the `NetHandle` (and with it the command
/// sender) is dropped.  Long-running work is spawned so approvals and new
/// connections are never blocked by an active transfer, capture start or
/// manual hello.
async fn run_command_loop(engine: Arc<Engine>, mut cmd_rx: mpsc::UnboundedReceiver<NetCommand>) {
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            NetCommand::SendFiles { to, files } => {
                let engine = engine.clone();
                tokio::spawn(async move {
                    files::send_files(engine, to, files).await;
                });
            }
            NetCommand::AddPeer { addr } => {
                let engine = engine.clone();
                tokio::spawn(async move {
                    discovery::add_peer(engine, addr).await;
                });
            }
            NetCommand::UpdateName { name } => {
                let engine = engine.clone();
                tokio::spawn(async move {
                    engine.update_name(name).await;
                });
            }
            NetCommand::StartSharing {
                monitor_index,
                quality,
                fps,
            } => {
                let engine = engine.clone();
                tokio::spawn(async move {
                    screen::start_sharing(engine, monitor_index, quality, fps).await;
                });
            }
            NetCommand::StopSharing => {
                screen::stop_sharing(&engine);
            }
            NetCommand::Watch { peer } => {
                screen::start_watch(engine.clone(), peer);
            }
            NetCommand::StopWatching => {
                screen::stop_watching(&engine);
            }
            NetCommand::Respond {
                request_id,
                accept,
            } => {
                engine.respond(request_id, accept);
            }
            NetCommand::SendInput { events } => {
                // Routed to the currently active watch task's bounded queue;
                // ignored when nobody is watching (or before the peer accepted).
                screen::route_input(&engine, events);
            }
        }
    }
}

/// Periodically drop discovered peers whose UDP hello has been silent for 6 s.
/// Manual peers are unaffected.
async fn peer_maintenance_loop(engine: Arc<Engine>) {
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let changed = engine.peers_lock().expire();
        engine.emit_peers_if_changed(changed);
    }
}
