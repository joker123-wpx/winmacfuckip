//! LAN networking backend for Mira.
//!
//! [`NetHandle`] owns a dedicated Tokio runtime and exposes a non-blocking,
//! command-in / event-out interface to the UI:
//!
//! * UDP broadcast discovery (`hello` every 1.5 s, 6 s expiry)
//! * persistent manual peers (TCP `hello` exchange, refreshed every 2 s)
//! * concurrent outgoing / incoming file transfers with per-offer approval,
//!   streaming chunks and atomic `.mira-part` saves
//! * screen sharing: JPEG frames captured via [`crate::media`], streamed to
//!   approved viewers (latest-frame coalescing), and watching a remote share;
//!   while watching, [`NetCommand::SendInput`] forwards remote-control events
//!   (mouse/keyboard/text) to the sharer, which applies them to the shared
//!   monitor via [`crate::input::InputInjector`]
//!
//! The application should construct one `NetHandle` with [`NetHandle::start`],
//! send [`NetCommand`]s via [`NetHandle::command`], poll [`NetHandle::try_recv`]
//! from its event loop, and read [`NetHandle::preview_frame`] /
//! [`NetHandle::remote_frame`] for the latest screen images.
//!
//! Wire format: `[tag: u8][len: u32 big-endian][payload]`; tag 0 = JSON,
//! tag 1 = binary.  See [`protocol`] for the message types and limits.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::runtime::Runtime;
use tokio::sync::{mpsc, watch};

use crate::input::InputEvent;
use crate::media::{Quality, ScreenFrame};
use crate::model::{FileMeta, LocalFile, Peer};

pub mod protocol;

mod discovery;
mod engine;
mod files;
mod peer;
mod screen;
mod server;

pub(crate) use engine::Engine;

/// Configuration for one [`NetHandle`].
#[derive(Clone, Debug)]
pub struct NetConfig {
    pub device_id: String,
    pub device_name: String,
    /// Preferred TCP listening port.  If occupied, the next 20 ports are tried
    /// and the actual port is reported by [`NetHandle::tcp_port`].
    /// `0` asks the OS for any free port.
    pub tcp_port: u16,
    /// UDP port used for broadcast discovery (also the destination port of
    /// our own broadcasts).  Default: 47890.
    pub udp_port: u16,
    /// Directory incoming files are saved into.  Created if missing.
    pub download_dir: PathBuf,
    /// `"ip"` or `"ip:port"` entries added as manual peers at startup.
    pub initial_peers: Vec<String>,
    /// When false, no UDP socket is bound and no discovery traffic is sent.
    pub enable_discovery: bool,
}

/// UI -> network commands.  All variants are non-blocking to send.
#[derive(Clone, Debug)]
pub enum NetCommand {
    SendFiles { to: SocketAddr, files: Vec<LocalFile> },
    /// `"ip"` or `"ip:port"` (default port 47890).  Manual peers are persistent.
    AddPeer { addr: String },
    UpdateName { name: String },
    StartSharing { monitor_index: usize, quality: Quality, fps: u32 },
    StopSharing,
    Watch { peer: Peer },
    StopWatching,
    /// Queue remote-control events for the peer currently being watched (the
    /// viewer's UI calls this once per captured frame).  They are sent to the
    /// sharer as `Message::Input` batches of at most 256 events while watching;
    /// ignored when no watch session is active or the peer has not accepted
    /// yet.  The queue is bounded (512 events, oldest dropped) and replaced on
    /// every new `Watch`, so a slow connection can never grow an unbounded
    /// backlog and stale input never reaches a new session.
    SendInput { events: Vec<InputEvent> },
    /// Answer an `IncomingFileOffer` / `IncomingViewRequest` by its request id.
    Respond { request_id: u64, accept: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Send,
    Receive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferStatus {
    Active,
    Completed,
    Declined,
    Failed,
    Canceled,
}

#[derive(Clone, Debug)]
pub struct Transfer {
    pub id: u64,
    pub direction: Direction,
    pub peer_name: String,
    pub files: Vec<FileMeta>,
    pub total_bytes: u64,
    pub bytes_done: u64,
    pub status: TransferStatus,
    pub current_file: Option<String>,
    /// Receiver only, populated on `Completed`.
    pub saved_paths: Vec<PathBuf>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum ShareEvent {
    Started {
        monitor_name: String,
        width: u32,
        height: u32,
        quality: Quality,
    },
    Failed(String),
    Viewers(usize),
    Stopped,
}

#[derive(Clone, Debug)]
pub enum WatchEvent {
    Started {
        peer_id: String,
        peer_name: String,
        addr: SocketAddr,
    },
    Rejected {
        peer_name: String,
        message: String,
    },
    Failed {
        peer_name: String,
        message: String,
    },
    Ended {
        peer_name: String,
        reason: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Error,
}

/// Network -> UI events.  Delivered in order through an unbounded queue.
#[derive(Clone, Debug)]
pub enum NetEvent {
    Peers(Vec<Peer>),
    IncomingFileOffer {
        request_id: u64,
        from: Peer,
        files: Vec<FileMeta>,
        total_bytes: u64,
    },
    IncomingViewRequest {
        request_id: u64,
        from: Peer,
    },
    Transfer(Transfer),
    Share(ShareEvent),
    Watch(WatchEvent),
    Notice { kind: NoticeKind, text: String },
}

/// Handle to the running network engine.  Dropping it stops capture, closes
/// all connections and shuts the runtime down promptly.
pub struct NetHandle {
    cmd_tx: mpsc::UnboundedSender<NetCommand>,
    event_rx: mpsc::UnboundedReceiver<NetEvent>,
    tcp_port: u16,
    udp_port: u16,
    local_ip: String,
    preview_rx: watch::Receiver<Option<ScreenFrame>>,
    remote_rx: watch::Receiver<Option<ScreenFrame>>,
    engine: Arc<Engine>,
    runtime: Option<Runtime>,
}

impl NetHandle {
    /// Bind sockets, start the Tokio runtime and spawn the network tasks.
    ///
    /// Fails only when the TCP listener cannot be bound, the download directory
    /// cannot be created, or the runtime cannot be started.  Missing UDP
    /// discovery port is reported as a `Notice` and disables discovery.
    pub fn start(config: NetConfig) -> anyhow::Result<NetHandle> {
        let (handle, runtime) = engine::start_engine(config)?;
        Ok(NetHandle {
            cmd_tx: handle.cmd_tx,
            event_rx: handle.event_rx,
            tcp_port: handle.tcp_port,
            udp_port: handle.udp_port,
            local_ip: handle.local_ip,
            preview_rx: handle.preview_rx,
            remote_rx: handle.remote_rx,
            engine: handle.engine,
            runtime: Some(runtime),
        })
    }

    /// Queue a command.  Never blocks; dropped silently if the engine has shut
    /// down.
    pub fn command(&self, cmd: NetCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Non-blocking drain of pending events.  Call in refresh/update loops.
    pub fn try_recv(&mut self) -> Option<NetEvent> {
        self.event_rx.try_recv().ok()
    }

    /// Actual TCP listening port (after auto-fallback).
    pub fn tcp_port(&self) -> u16 {
        self.tcp_port
    }

    /// Actual UDP discovery port, or `0` when discovery is disabled/unavailable.
    pub fn udp_port(&self) -> u16 {
        self.udp_port
    }

    /// Best-effort local IPv4 address to show to the user.
    pub fn local_ip(&self) -> String {
        self.local_ip.clone()
    }

    /// Latest JPEG published by the local capture while sharing.  The frame
    /// carries the media layer's real dimensions.
    pub fn preview_frame(&self) -> Option<ScreenFrame> {
        self.preview_rx.borrow().clone()
    }

    /// Latest JPEG received from the peer being watched.  `width`/`height` are
    /// `0`: the UI codec infers the dimensions from the JPEG bytes.
    pub fn remote_frame(&self) -> Option<ScreenFrame> {
        self.remote_rx.borrow().clone()
    }
}

impl Drop for NetHandle {
    fn drop(&mut self) {
        // Stop the capture worker first so its callback thread cannot touch
        // the preview channel after we tear the runtime down.
        let capture = {
            let mut share = self.engine.share_lock();
            share.live.store(false, std::sync::atomic::Ordering::Relaxed);
            share.capture.take()
        };
        if let Some(capture) = capture {
            capture.stop();
        }
        if let Some(runtime) = self.runtime.take() {
            // Async tasks (viewers, transfers, discovery) are cancelled by the
            // runtime shutdown; blocking file I/O is given a short grace period
            // so dropping the handle never hangs the UI.
            runtime.shutdown_timeout(Duration::from_millis(300));
        }
    }
}
