//! End-to-end integration tests for Mira's network backend.
//!
//! Run with:
//! ```text
//! cargo test --test net_integration
//! ```
//!
//! The tests bind loopback / ephemeral ports, use private temp directories and
//! poll with generous timeouts (no fixed long sleeps for protocol steps), so
//! they are safe to run in parallel.  The real-screen-capture test skips
//! itself (with a note) when the media layer cannot start capture in the test
//! environment (e.g. missing screen-recording permission); every other test
//! uses only file transfer or scripted raw TCP peers.
//!
//! Beyond exercising `NetHandle`, several tests act as a raw protocol client
//! using plain `std::net::TcpStream` + the documented framing
//! `[tag: u8][len: u32 BE][payload]` to prove framing, rejection and
//! sanitization behaviour independently of the library's async helpers.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use mira::input::{InputEvent, KeyCode, Modifiers, MouseButton};
use mira::media::Quality;
use mira::model::{FileMeta, LocalFile, Peer, Platform};
use mira::net::protocol::{
    read_frame, write_message, FrameError, FromInfo, Hello, Message, MAX_BINARY_LEN,
    MAX_INPUT_EVENTS_PER_BATCH, MAX_JSON_LEN, PROTOCOL_MAGIC, PROTOCOL_VERSION, TAG_BINARY,
    TAG_JSON,
};
use mira::net::{
    Direction, NetCommand, NetConfig, NetEvent, NetHandle, NoticeKind, ShareEvent, Transfer,
    TransferStatus, WatchEvent,
};

// ---------------------------------------------------------------------------
// Small test harness helpers
// ---------------------------------------------------------------------------

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_unique() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Self-cleaning temp directory under the OS temp dir.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "mira-net-it-{}-{}-{}",
            std::process::id(),
            tag,
            next_unique()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A `NetHandle` plus a growing event log drained by polling.
struct Node {
    handle: NetHandle,
    events: Vec<NetEvent>,
    device_id: String,
}

impl Node {
    fn start(tag: &str, name: &str, dir: &Path, tcp_port: u16) -> Node {
        Self::start_full(
            format!("{tag}-{}", next_unique()),
            name.to_string(),
            dir,
            tcp_port,
            0,
            false,
            Vec::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_full(
        device_id: String,
        device_name: String,
        dir: &Path,
        tcp_port: u16,
        udp_port: u16,
        enable_discovery: bool,
        initial_peers: Vec<String>,
    ) -> Node {
        let config = NetConfig {
            device_id: device_id.clone(),
            device_name,
            tcp_port,
            udp_port,
            download_dir: dir.to_path_buf(),
            initial_peers,
            enable_discovery,
        };
        let handle = NetHandle::start(config).expect("NetHandle::start");
        Node {
            handle,
            events: Vec::new(),
            device_id,
        }
    }

    /// Loopback address of this node's TCP listener.
    fn addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.handle.tcp_port()))
    }

    fn drain(&mut self) {
        while let Some(event) = self.handle.try_recv() {
            self.events.push(event);
        }
    }
}

/// Poll `check` until it returns true or `timeout` elapses.
fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
}

fn last_peers(node: &Node) -> Option<Vec<Peer>> {
    node.events.iter().rev().find_map(|event| match event {
        NetEvent::Peers(peers) => Some(peers.clone()),
        _ => None,
    })
}

fn last_transfer(
    node: &Node,
    direction: Direction,
    status: TransferStatus,
) -> Option<Transfer> {
    node.events.iter().rev().find_map(|event| match event {
        NetEvent::Transfer(transfer)
            if transfer.direction == direction && transfer.status == status =>
        {
            Some(transfer.clone())
        }
        _ => None,
    })
}

fn count_transfers(node: &Node, direction: Direction) -> usize {
    node.events
        .iter()
        .filter(|event| matches!(event, NetEvent::Transfer(t) if t.direction == direction))
        .count()
}

fn has_watch_ended(node: &Node) -> bool {
    node.events
        .iter()
        .any(|event| matches!(event, NetEvent::Watch(WatchEvent::Ended { .. })))
}

fn last_viewers(node: &Node) -> Option<usize> {
    node.events.iter().rev().find_map(|event| match event {
        NetEvent::Share(ShareEvent::Viewers(count)) => Some(*count),
        _ => None,
    })
}

fn watch_events(node: &Node) -> Vec<WatchEvent> {
    node.events
        .iter()
        .filter_map(|event| match event {
            NetEvent::Watch(w) => Some(w.clone()),
            _ => None,
        })
        .collect()
}

/// Recursively list files under `dir` (sorted).
fn walk_files(dir: &Path) -> Vec<PathBuf> {
    fn rec(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    rec(&path, out);
                } else {
                    out.push(path);
                }
            }
        }
    }
    let mut out = Vec::new();
    rec(dir, &mut out);
    out.sort();
    out
}

fn rel_to(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn has_part_files(dir: &Path) -> bool {
    walk_files(dir)
        .iter()
        .any(|path| path.to_string_lossy().ends_with(".mira-part"))
}

/// Deterministic pseudo-random bytes so chunks are not trivially compressible
/// or all-zero.
fn pattern(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2654435761).wrapping_add(0x9e3779b9);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        out.push((state >> 16) as u8);
    }
    out
}

fn write_bytes(path: &Path, data: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create source dir");
    }
    std::fs::write(path, data).expect("write source file");
}

/// Build a `LocalFile` whose on-disk source is `src_root/storage_name` but
/// whose advertised relative path is `rel_path` (lets tests create duplicate
/// or unusual wire names).
fn make_local(src_root: &Path, storage_name: &str, rel_path: &str, data: &[u8]) -> LocalFile {
    let path = src_root.join(storage_name);
    write_bytes(&path, data);
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path).to_string();
    LocalFile {
        meta: FileMeta {
            name,
            rel_path: rel_path.to_string(),
            size: data.len() as u64,
        },
        path,
    }
}

/// Minimal blocking raw protocol client, independent of the async helpers.
struct RawConn {
    stream: TcpStream,
}

impl RawConn {
    fn connect(port: u16) -> RawConn {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("raw TCP connect");
        stream.set_nodelay(true).ok();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("set read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .expect("set write timeout");
        RawConn { stream }
    }

    fn send_frame(&mut self, tag: u8, payload: &[u8]) {
        let mut header = [0u8; 5];
        header[0] = tag;
        header[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        self.stream.write_all(&header).expect("write header");
        self.stream.write_all(payload).expect("write payload");
        self.stream.flush().expect("flush");
    }

    fn send_msg(&mut self, message: &Message) {
        let payload = serde_json::to_vec(message).expect("serialize message");
        self.send_frame(TAG_JSON, &payload);
    }

    fn send_binary(&mut self, payload: &[u8]) {
        self.send_frame(TAG_BINARY, payload);
    }

    /// Read one frame; returns Err on EOF / timeout / malformed header.
    fn read_frame(&mut self) -> std::io::Result<(u8, Vec<u8>)> {
        let mut header = [0u8; 5];
        self.stream.read_exact(&mut header)?;
        let tag = header[0];
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
        let mut payload = vec![0u8; len];
        self.stream.read_exact(&mut payload)?;
        Ok((tag, payload))
    }

    fn read_msg(&mut self) -> Message {
        let (tag, payload) = self.read_frame().expect("read response frame");
        assert_eq!(tag, TAG_JSON, "expected a JSON frame from the server");
        serde_json::from_slice(&payload).expect("parse JSON message")
    }

    /// Wait for the server to close this connection (EOF or reset).
    fn expect_closed(&mut self) {
        let mut buf = [0u8; 1];
        match self.stream.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => panic!("expected close, got {n} byte(s) of extra data"),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                ) => {}
            Err(err) => panic!("expected EOF/reset, got {err}"),
        }
    }
}

fn raw_from() -> FromInfo {
    FromInfo {
        device_id: "raw-peer".to_string(),
        name: "Raw Peer".to_string(),
        platform: Platform::Other,
        tcp_port: 0,
    }
}

fn raw_file(name: &str, rel_path: &str, size: u64) -> FileMeta {
    FileMeta {
        name: name.to_string(),
        rel_path: rel_path.to_string(),
        size,
    }
}

fn chinese_reason(reason: &Option<String>) -> bool {
    match reason {
        Some(reason) => !reason.trim().is_empty() && reason.chars().any(|c| c as u32 >= 0x4e00),
        None => false,
    }
}

// ===========================================================================
// (a) Framing roundtrip + length limits
// ===========================================================================

#[tokio::test]
async fn framing_roundtrip_on_raw_bytes_and_limits() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // --- explicit byte layout: [tag][len BE u32][payload] ---
    let (mut a, mut b) = tokio::io::duplex(64 * 1024);
    write_message(&mut a, &Message::FileBegin { index: 7 })
        .await
        .expect("write JSON frame");
    let mut header = [0u8; 5];
    b.read_exact(&mut header).await.expect("read header");
    assert_eq!(header[0], TAG_JSON);
    let json_len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    assert!(json_len > 0 && json_len < 1024);
    let mut json_payload = vec![0u8; json_len];
    b.read_exact(&mut json_payload).await.unwrap();
    let decoded: Message = serde_json::from_slice(&json_payload).expect("raw JSON parse");
    assert!(matches!(decoded, Message::FileBegin { index: 7 }));

    let binary = vec![0xABu8; 300 * 1024 + 7];
    // Send/read concurrently so the duplex buffer never fills.
    let binary_for_writer = binary.clone();
    let writer = tokio::spawn(async move {
        write_message(&mut a, &Message::BatchEnd).await.unwrap();
        mira::net::protocol::write_binary(&mut a, &binary_for_writer)
            .await
            .unwrap();
        a.flush().await.unwrap();
    });
    let frame = read_frame(&mut b).await.expect("read JSON frame");
    assert_eq!(frame.tag, TAG_JSON);
    assert!(matches!(frame.message().unwrap(), Message::BatchEnd));
    let frame = read_frame(&mut b).await.expect("read binary frame");
    assert_eq!(frame.tag, TAG_BINARY);
    assert_eq!(frame.payload, binary, "binary payload must roundtrip byte-exact");
    writer.await.unwrap();

    // --- bad lengths are rejected BEFORE allocating the payload ---
    // Binary length = 16 MiB + 1, with no payload bytes following.
    let (mut a, mut b) = tokio::io::duplex(64);
    a.write_all(&[TAG_BINARY]).await.unwrap();
    a.write_all(&((MAX_BINARY_LEN as u32) + 1).to_be_bytes())
        .await
        .unwrap();
    let err = tokio::time::timeout(Duration::from_secs(2), read_frame(&mut b))
        .await
        .expect("must fail fast without waiting for a huge payload")
        .expect_err("oversized binary frame must be rejected");
    assert!(matches!(err, FrameError::Protocol(_)), "got {err:?}");
    assert!(err.to_string().contains("超过上限"), "reason: {err}");

    // JSON length = 1 MiB + 1.
    let (mut a, mut b) = tokio::io::duplex(64);
    a.write_all(&[TAG_JSON]).await.unwrap();
    a.write_all(&((MAX_JSON_LEN as u32) + 1).to_be_bytes())
        .await
        .unwrap();
    let err = tokio::time::timeout(Duration::from_secs(2), read_frame(&mut b))
        .await
        .expect("must fail fast")
        .expect_err("oversized JSON frame must be rejected");
    assert!(matches!(err, FrameError::Protocol(_)));

    // Unknown tag.
    let (mut a, mut b) = tokio::io::duplex(64);
    a.write_all(&[9u8, 0, 0, 0, 1, b'x']).await.unwrap();
    let err = read_frame(&mut b).await.expect_err("unknown tag must be rejected");
    assert!(matches!(err, FrameError::Protocol(_)));

    // Empty JSON frame.
    let (mut a, mut b) = tokio::io::duplex(64);
    a.write_all(&[TAG_JSON, 0, 0, 0, 0]).await.unwrap();
    assert!(matches!(
        read_frame(&mut b).await.expect_err("empty JSON must be rejected"),
        FrameError::Protocol(_)
    ));

    // Oversized writes are refused before touching the socket.
    let mut sink: Vec<u8> = Vec::new();
    let too_big = vec![0u8; MAX_BINARY_LEN + 1];
    let err = mira::net::protocol::write_binary(&mut sink, &too_big)
        .await
        .expect_err("oversized binary write must be refused");
    assert!(matches!(err, FrameError::Protocol(_)));
    assert!(sink.is_empty(), "nothing should have been written");
}

// ===========================================================================
// (b) File transfer: multi-file batch, unique names, folder batches
// ===========================================================================

#[test]
fn file_transfer_batch_saves_with_unique_names_and_never_overwrites() {
    let root = TempDir::new("files");
    let download = root.path().join("download");
    let src = root.path().join("src");
    std::fs::create_dir_all(&download).unwrap();
    // Pre-existing destinations that must NOT be overwritten / merged into.
    std::fs::write(download.join("报告.txt"), b"old-report").unwrap();
    std::fs::create_dir_all(download.join("docs")).unwrap();
    std::fs::write(download.join("docs").join("keep.txt"), b"keep me").unwrap();
    std::fs::write(download.join("photo.jpg"), b"old-photo").unwrap();

    // 1.3 MB crosses several 256 KiB chunks; 0-byte file; folder batch (depth 1
    // and depth 2); plain file; and two files with the same wire name.
    let data_report = pattern(1_300_000, 1);
    let data_empty: Vec<u8> = Vec::new();
    let data_a = pattern(4_096, 2);
    let data_b = pattern(300_000, 3);
    let data_photo = pattern(1_000, 4);
    let data_same1 = b"first-same".to_vec();
    let data_same2 = b"second-same!".to_vec();

    let locals = vec![
        make_local(&src, "report.src", "报告.txt", &data_report),
        make_local(&src, "empty.src", "empty.txt", &data_empty),
        make_local(&src, "a.src", "docs/a.md", &data_a),
        make_local(&src, "b.src", "docs/sub/b.bin", &data_b),
        make_local(&src, "photo.src", "photo.jpg", &data_photo),
        make_local(&src, "same1.src", "same.txt", &data_same1),
        make_local(&src, "same2.src", "same.txt", &data_same2),
    ];
    let expected_data = vec![
        data_report.clone(),
        data_empty.clone(),
        data_a.clone(),
        data_b.clone(),
        data_photo.clone(),
        data_same1.clone(),
        data_same2.clone(),
    ];
    let total: u64 = expected_data.iter().map(|d| d.len() as u64).sum();

    let mut sender = Node::start("sender", "Sender Mac", &root.path().join("sender-dl"), 0);
    let mut receiver = Node::start("receiver", "Receiver PC", &download, 0);

    // AddPeer first: this also proves outgoing Transfer.peer_name is resolved
    // from the peers table by target addr (not just an IP string).
    sender.handle.command(NetCommand::AddPeer {
        addr: receiver.addr().to_string(),
    });
    let added = wait_until(Duration::from_secs(10), || {
        sender.drain();
        receiver.drain();
        last_peers(&sender)
            .map(|peers| {
                peers
                    .iter()
                    .any(|p| p.id == receiver.device_id && p.name == "Receiver PC" && p.addr == receiver.addr())
            })
            .unwrap_or(false)
    });
    assert!(added, "AddPeer should add the receiver to the sender's peers");
    // The TCP hello must have taught the receiver about the sender too.
    let learned = wait_until(Duration::from_secs(10), || {
        sender.drain();
        receiver.drain();
        last_peers(&receiver)
            .map(|peers| peers.iter().any(|p| p.id == sender.device_id && p.name == "Sender Mac"))
            .unwrap_or(false)
    });
    assert!(learned, "receiver should learn about the sender from the TCP hello");

    sender.handle.command(NetCommand::SendFiles {
        to: receiver.addr(),
        files: locals.clone(),
    });

    // Auto-respond to the incoming offer once it appears.
    let mut answered = false;
    let done = wait_until(Duration::from_secs(25), || {
        sender.drain();
        receiver.drain();
        if !answered {
            let request = receiver.events.iter().find_map(|event| match event {
                NetEvent::IncomingFileOffer { request_id, .. } => Some(*request_id),
                _ => None,
            });
            if let Some(request_id) = request {
                receiver
                    .handle
                    .command(NetCommand::Respond { request_id, accept: true });
                answered = true;
            }
        }
        last_transfer(&sender, Direction::Send, TransferStatus::Completed).is_some()
            && last_transfer(&receiver, Direction::Receive, TransferStatus::Completed).is_some()
    });
    assert!(
        done,
        "transfer should complete; sender events: {:?}\nreceiver events: {:?}",
        sender.events.len(),
        receiver.events.len()
    );

    // ---- offer event ----
    let offer = receiver
        .events
        .iter()
        .find_map(|event| match event {
            NetEvent::IncomingFileOffer {
                request_id,
                from,
                files,
                total_bytes,
            } => Some((*request_id, from.clone(), files.clone(), *total_bytes)),
            _ => None,
        })
        .expect("receiver must emit IncomingFileOffer");
    assert_eq!(offer.1.id, sender.device_id);
    assert_eq!(offer.1.name, "Sender Mac");
    assert_eq!(offer.2.len(), 7);
    assert_eq!(offer.3, total);
    assert!(offer.0 > 0);

    // ---- sender terminal event ----
    let sent = last_transfer(&sender, Direction::Send, TransferStatus::Completed)
        .expect("sender Completed transfer");
    assert_eq!(sent.peer_name, "Receiver PC", "peer_name resolved by addr");
    assert_eq!(sent.total_bytes, total);
    assert_eq!(sent.bytes_done, total);
    assert!(sent.error.is_none());
    assert!(sent.saved_paths.is_empty(), "sender never populates saved_paths");
    assert!(sent.current_file.is_none());
    // Progress events (Active) with partial bytes must have been emitted.
    let progress: Vec<&Transfer> = sender
        .events
        .iter()
        .filter_map(|event| match event {
            NetEvent::Transfer(t)
                if t.direction == Direction::Send && t.status == TransferStatus::Active =>
            {
                Some(t)
            }
            _ => None,
        })
        .collect();
    assert!(!progress.is_empty(), "sender must emit Active/progress events");
    assert!(progress.iter().any(|t| t.bytes_done > 0 && t.bytes_done <= total));
    // The big file must produce several progress events (not one giant blob).
    assert!(progress.len() >= 3, "expected multiple progress events, got {}", progress.len());

    // ---- receiver terminal event ----
    let received = last_transfer(&receiver, Direction::Receive, TransferStatus::Completed)
        .expect("receiver Completed transfer");
    assert_eq!(received.peer_name, "Sender Mac");
    assert_eq!(received.total_bytes, total);
    assert_eq!(received.bytes_done, total);
    assert_eq!(received.files.len(), 7);
    assert!(received.error.is_none());
    assert!(received.saved_paths.len() == 7, "saved_paths must list all files");
    let saved_rel: Vec<String> = received
        .saved_paths
        .iter()
        .map(|path| rel_to(&download, path))
        .collect();
    assert_eq!(
        saved_rel,
        vec![
            "报告 (1).txt",
            "empty.txt",
            "docs (1)/a.md",
            "docs (1)/sub/b.bin",
            "photo (1).jpg",
            "same.txt",
            "same (1).txt",
        ],
        "unique naming + folder-batch top folder allocation"
    );

    // ---- bytes on disk match, existing files untouched ----
    for (path, data) in received.saved_paths.iter().zip(expected_data.iter()) {
        let actual = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        assert_eq!(&actual, data, "content mismatch for {}", path.display());
    }
    assert_eq!(std::fs::read(download.join("报告.txt")).unwrap(), b"old-report");
    assert_eq!(std::fs::read(download.join("photo.jpg")).unwrap(), b"old-photo");
    assert_eq!(
        std::fs::read(download.join("docs").join("keep.txt")).unwrap(),
        b"keep me"
    );
    // The pre-existing "docs" folder was not merged into: only keep.txt lives there.
    assert_eq!(
        walk_files(&download.join("docs"))
            .iter()
            .map(|p| rel_to(&download.join("docs"), p))
            .collect::<Vec<_>>(),
        vec!["keep.txt"]
    );
    assert!(!has_part_files(&download), "no .mira-part temp files may remain");
    // Top-level downloads: no stray files beyond what we expect.
    let top: HashSet<String> = std::fs::read_dir(&download)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    for expected in [
        "报告.txt",
        "报告 (1).txt",
        "empty.txt",
        "photo.jpg",
        "photo (1).jpg",
        "same.txt",
        "same (1).txt",
        "docs",
        "docs (1)",
    ] {
        assert!(top.contains(expected), "missing top-level entry {expected:?} in {top:?}");
    }
}

// ===========================================================================
// (b2) Rejection: sender gets Declined, nothing saved, handles still work
// ===========================================================================

#[test]
fn declined_offer_reports_declined_and_leaves_handles_usable() {
    let root = TempDir::new("decline");
    let download = root.path().join("download");
    let src = root.path().join("src");
    let data = pattern(100_000, 9);
    let file = make_local(&src, "secret.bin", "secret.bin", &data);

    let mut sender = Node::start("sender", "Sender", &root.path().join("sender-dl"), 0);
    let mut receiver = Node::start("receiver", "Receiver", &download, 0);

    sender.handle.command(NetCommand::SendFiles {
        to: receiver.addr(),
        files: vec![file.clone()],
    });
    let mut answered = false;
    let declined = wait_until(Duration::from_secs(12), || {
        sender.drain();
        receiver.drain();
        if !answered {
            let request = receiver.events.iter().find_map(|event| match event {
                NetEvent::IncomingFileOffer { request_id, .. } => Some(*request_id),
                _ => None,
            });
            if let Some(request_id) = request {
                receiver
                    .handle
                    .command(NetCommand::Respond { request_id, accept: false });
                answered = true;
            }
        }
        last_transfer(&sender, Direction::Send, TransferStatus::Declined).is_some()
    });
    assert!(declined, "sender should observe Declined after the receiver rejects");

    let t = last_transfer(&sender, Direction::Send, TransferStatus::Declined).unwrap();
    assert_eq!(t.peer_name, "127.0.0.1", "unknown addr falls back to IP string");
    assert_eq!(t.status, TransferStatus::Declined);
    assert!(
        t.error.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        "decline should carry a friendly reason"
    );
    // Receiver: no Transfer events at all for a rejected offer, nothing on disk.
    assert_eq!(count_transfers(&receiver, Direction::Receive), 0);
    assert!(!has_part_files(&download));
    assert!(walk_files(&download).is_empty(), "nothing may be saved for a rejected offer");

    // The same handles must keep working afterwards.
    let data2 = pattern(3_000, 10);
    let file2 = make_local(&src, "second.bin", "second.bin", &data2);
    let before_offers = receiver
        .events
        .iter()
        .filter(|e| matches!(e, NetEvent::IncomingFileOffer { .. }))
        .count();
    sender.handle.command(NetCommand::SendFiles {
        to: receiver.addr(),
        files: vec![file2],
    });
    let mut answered2 = false;
    let done = wait_until(Duration::from_secs(15), || {
        sender.drain();
        receiver.drain();
        if !answered2 {
            let request = receiver.events.iter().filter_map(|event| match event {
                NetEvent::IncomingFileOffer { request_id, .. } => Some(*request_id),
                _ => None,
            });
            let all: Vec<u64> = request.collect();
            if all.len() > before_offers {
                receiver
                    .handle
                    .command(NetCommand::Respond { request_id: all[before_offers], accept: true });
                answered2 = true;
            }
        }
        last_transfer(&sender, Direction::Send, TransferStatus::Completed).is_some()
            && last_transfer(&receiver, Direction::Receive, TransferStatus::Completed).is_some()
    });
    assert!(done, "a fresh offer after a rejection must still be accepted and completed");
    let received = last_transfer(&receiver, Direction::Receive, TransferStatus::Completed).unwrap();
    assert_eq!(received.saved_paths.len(), 1);
    assert_eq!(std::fs::read(&received.saved_paths[0]).unwrap(), data2);
    assert!(!has_part_files(&download));
}

// ===========================================================================
// (b3) Traversal / malformed offers are rejected before reaching the UI/disk
// ===========================================================================

#[test]
fn malicious_and_malformed_offers_are_rejected_without_touching_disk() {
    let root = TempDir::new("evil");
    let download = root.path().join("download");
    let mut receiver = Node::start("receiver", "Receiver", &download, 0);
    let port = receiver.handle.tcp_port();

    // --- traversal / malformed rel paths ---
    let bad_paths: Vec<(&str, &str)> = vec![
        ("../escape.txt", "escape.txt"),
        ("/etc/passwd", "passwd"),
        ("a/../../b.txt", "b.txt"),
        ("..\\escape.txt", "escape.txt"),
        ("a\\..\\..\\escape.txt", "escape.txt"),
        ("a//b.txt", "b.txt"),
        ("a/./b.txt", "b.txt"),
        ("dir/", "unknown"),
        ("a/..", "x"),
        ("a/\u{0000}b", "b"),
        ("", "empty"),
    ];
    for (rel_path, name) in bad_paths {
        let mut conn = RawConn::connect(port);
        conn.send_msg(&Message::FileOffer {
            from: raw_from(),
            files: vec![raw_file(name, rel_path, 0)],
            total_bytes: 0,
        });
        match conn.read_msg() {
            Message::FileReject { reason } => {
                assert!(
                    chinese_reason(&reason),
                    "rejection for {rel_path:?} should carry a Chinese reason, got {reason:?}"
                );
            }
            other => panic!("traversal offer {rel_path:?} was not rejected: {other:?}"),
        }
    }

    // --- malformed batch shapes ---
    let malformed: Vec<(Vec<FileMeta>, u64)> = vec![
        (vec![], 1700),                                              // empty list
        (
            (0..2001).map(|i| raw_file(&format!("f{i}"), &format!("f{i}"), 0)).collect(),
            0,
        ),                                                            // count > 2000
        (vec![raw_file("a.txt", "a.txt", 5)], 4),                     // total mismatch
        (vec![raw_file("a.txt", "a.txt", u64::MAX), raw_file("b.txt", "b.txt", 2)], u64::MAX), // overflow
        (vec![raw_file("big.bin", "big.bin", (1u64 << 40) + 1)], (1u64 << 40) + 1), // > 1 TiB total
        (vec![raw_file("   ", "blank.txt", 0)], 0),                   // empty display name
        (
            vec![raw_file("deep", &vec!["d"; 25].join("/"), 0)],
            0,
        ),                                                            // depth > 24
    ];
    for (files, total) in malformed {
        let mut conn = RawConn::connect(port);
        conn.send_msg(&Message::FileOffer {
            from: raw_from(),
            files,
            total_bytes: total,
        });
        match conn.read_msg() {
            Message::FileReject { reason } => {
                assert!(
                    chinese_reason(&reason),
                    "malformed offer should carry a Chinese reason, got {reason:?}"
                );
            }
            other => panic!("malformed offer was not rejected: {other:?}"),
        }
    }

    // No offer reached the UI, no Transfer was emitted, nothing was written
    // anywhere (in particular no ../escape.txt next to the download dir).
    std::thread::sleep(Duration::from_millis(120));
    receiver.drain();
    assert!(
        !receiver
            .events
            .iter()
            .any(|e| matches!(e, NetEvent::IncomingFileOffer { .. })),
        "rejected offers must never be surfaced as IncomingFileOffer"
    );
    assert_eq!(count_transfers(&receiver, Direction::Receive), 0);
    assert!(!root.path().join("escape.txt").exists());
    assert!(!root.path().join("b.txt").exists());
    assert!(walk_files(&download).is_empty());
    assert!(std::path::Path::new("/etc/passwd").exists(), "sanity: /etc/passwd untouched (readable)");
}

#[test]
fn bad_frame_lengths_close_only_that_connection() {
    let root = TempDir::new("badframes");
    let download = root.path().join("download");
    let mut receiver = Node::start("receiver", "Receiver", &download, 0);
    let port = receiver.handle.tcp_port();

    // Oversized binary frame: 16 MiB + 1 declared, no payload sent.  The
    // server must reject by length and close without allocating 16 MiB.
    let mut conn = RawConn::connect(port);
    let mut header = vec![TAG_BINARY];
    header.extend_from_slice(&((MAX_BINARY_LEN as u32) + 1).to_be_bytes());
    conn.stream.write_all(&header).unwrap();
    conn.stream.flush().unwrap();
    conn.expect_closed();

    // Oversized JSON frame: 1 MiB + 1.
    let mut conn = RawConn::connect(port);
    let mut header = vec![TAG_JSON];
    header.extend_from_slice(&((MAX_JSON_LEN as u32) + 1).to_be_bytes());
    conn.stream.write_all(&header).unwrap();
    conn.stream.flush().unwrap();
    conn.expect_closed();

    // Unknown tag.
    let mut conn = RawConn::connect(port);
    conn.stream.write_all(&[55u8, 0, 0, 0, 1, b'x']).unwrap();
    conn.stream.flush().unwrap();
    conn.expect_closed();

    // The server must still accept new connections and speak hello normally.
    let mut conn = RawConn::connect(port);
    conn.send_msg(&Message::Hello(Hello {
        magic: PROTOCOL_MAGIC.to_string(),
        version: PROTOCOL_VERSION,
        device_id: "raw-peer".to_string(),
        name: "Raw Peer".to_string(),
        platform: Platform::Other,
        tcp_port: 50001,
        udp_port: 0,
        sharing: false,
    }));
    match conn.read_msg() {
        Message::Hello(hello) => {
            assert_eq!(hello.magic, PROTOCOL_MAGIC);
            assert_eq!(hello.version, PROTOCOL_VERSION);
            assert_eq!(hello.device_id, receiver.device_id);
            assert_eq!(hello.tcp_port, port);
            assert_eq!(hello.name, "Receiver");
            assert!(!hello.sharing);
        }
        other => panic!("expected hello reply, got {other:?}"),
    }
    drop(conn);

    // The TCP hello made the raw peer a persistent manual peer (server learned
    // about us from our hello).
    let added = wait_until(Duration::from_secs(5), || {
        receiver.drain();
        last_peers(&receiver)
            .map(|peers| {
                peers
                    .iter()
                    .any(|p| p.id == "raw-peer" && p.name == "Raw Peer" && p.addr == "127.0.0.1:50001".parse().unwrap())
            })
            .unwrap_or(false)
    });
    assert!(added, "TCP hello should add the caller as a manual peer; peers: {:?}", last_peers(&receiver));
    assert!(
        !receiver.events.iter().any(|e| matches!(e, NetEvent::IncomingFileOffer { .. })),
        "bad frames must not produce offers"
    );
}

// ===========================================================================
// (b4) Raw-client file upload with Windows-invalid names -> sanitized
// ===========================================================================

#[test]
fn raw_offer_sanitizes_windows_invalid_names_and_saves_file() {
    let root = TempDir::new("sanitize");
    let download = root.path().join("download");
    let mut receiver = Node::start("receiver", "Receiver", &download, 0);
    let port = receiver.handle.tcp_port();

    let payload = b"hello world";
    let mut conn = RawConn::connect(port);
    conn.send_msg(&Message::FileOffer {
        from: raw_from(),
        files: vec![raw_file("bad:name?.txt", "Docs/bad:name?.txt", payload.len() as u64)],
        total_bytes: payload.len() as u64,
    });

    // The UI sees the already-sanitized plan.
    let mut request_id: Option<u64> = None;
    let offer_seen = wait_until(Duration::from_secs(5), || {
        receiver.drain();
        for event in &receiver.events {
            if let NetEvent::IncomingFileOffer { request_id: id, files, total_bytes, .. } = event {
                assert_eq!(files.len(), 1);
                assert_eq!(files[0].name, "bad_name_.txt");
                assert_eq!(files[0].rel_path, "Docs/bad_name_.txt");
                assert_eq!(files[0].size, payload.len() as u64);
                assert_eq!(*total_bytes, payload.len() as u64);
                request_id = Some(*id);
            }
        }
        request_id.is_some()
    });
    assert!(offer_seen, "sanitized offer should be presented to the user");
    receiver.handle.command(NetCommand::Respond {
        request_id: request_id.unwrap(),
        accept: true,
    });

    // Raw receive: file_accept, then stream the file ourselves.
    match conn.read_msg() {
        Message::FileAccept => {}
        other => panic!("expected FileAccept, got {other:?}"),
    }
    conn.send_msg(&Message::FileBegin { index: 0 });
    conn.send_binary(payload);
    conn.send_msg(&Message::FileEnd { index: 0 });
    conn.send_msg(&Message::BatchEnd);
    match conn.read_msg() {
        Message::BatchDone => {}
        other => panic!("expected BatchDone, got {other:?}"),
    }

    let completed = wait_until(Duration::from_secs(5), || {
        receiver.drain();
        last_transfer(&receiver, Direction::Receive, TransferStatus::Completed).is_some()
    });
    assert!(completed);
    let transfer = last_transfer(&receiver, Direction::Receive, TransferStatus::Completed).unwrap();
    assert_eq!(transfer.saved_paths.len(), 1);
    assert_eq!(rel_to(&download, &transfer.saved_paths[0]), "Docs/bad_name_.txt");
    assert_eq!(std::fs::read(&transfer.saved_paths[0]).unwrap(), payload);
    assert!(!has_part_files(&download));
}

// ===========================================================================
// (c) Manual AddPeer handshake, symmetric discovery, refresh, notices
// ===========================================================================

#[test]
fn manual_add_peer_is_symmetric_refreshes_names_and_reports_errors() {
    let root = TempDir::new("manual");
    let mut a = Node::start("a", "Node A", &root.path().join("a-dl"), 0);
    let mut b = Node::start("b", "Node B", &root.path().join("b-dl"), 0);

    // --- AddPeer by "ip:port": A learns B, and B learns A from the TCP hello ---
    a.handle.command(NetCommand::AddPeer {
        addr: b.addr().to_string(),
    });
    let a_knows_b = wait_until(Duration::from_secs(10), || {
        a.drain();
        b.drain();
        last_peers(&a)
            .map(|peers| {
                peers.iter().any(|p| {
                    p.id == b.device_id
                        && p.name == "Node B"
                        && p.addr == b.addr()
                        && p.platform == Platform::current()
                        && !p.sharing
                })
            })
            .unwrap_or(false)
    });
    assert!(a_knows_b, "A should add B as a manual peer; events: {:?}", a.events);
    let b_knows_a = wait_until(Duration::from_secs(10), || {
        a.drain();
        b.drain();
        last_peers(&b)
            .map(|peers| {
                peers.iter().any(|p| {
                    p.id == a.device_id && p.name == "Node A" && p.addr == a.addr()
                })
            })
            .unwrap_or(false)
    });
    assert!(b_knows_a, "B should learn about A from the incoming TCP hello");
    // manual peers are not expiring entities: both tables stay populated
    assert!(last_peers(&a).unwrap().iter().any(|p| p.id == b.device_id));
    assert!(!b.device_id.is_empty() && !a.device_id.is_empty());

    // --- UpdateName propagates to manual peers (immediate refresh trigger) ---
    b.handle.command(NetCommand::UpdateName {
        name: "Node B 新名字".to_string(),
    });
    let renamed_on_a = wait_until(Duration::from_secs(8), || {
        a.drain();
        b.drain();
        last_peers(&a)
            .map(|peers| peers.iter().any(|p| p.id == b.device_id && p.name == "Node B 新名字"))
            .unwrap_or(false)
    });
    assert!(
        renamed_on_a,
        "manual peer refresh should propagate B's new name to A; last peers: {:?}",
        last_peers(&a)
    );
    // B's name change is reflected in B's own next hello (UDP/manual), so A's
    // Peers event keeps the new name even after further refreshes.
    std::thread::sleep(Duration::from_millis(300));
    a.drain();
    assert!(last_peers(&a)
        .unwrap()
        .iter()
        .any(|p| p.id == b.device_id && p.name == "Node B 新名字"));

    // --- AddPeer accepts a bare IP with the default port: parsing failure notice
    // for garbage, and a friendly error for an unreachable address. ---
    a.handle.command(NetCommand::AddPeer {
        addr: "definitely not an address".to_string(),
    });
    let bad_addr_notice = wait_until(Duration::from_secs(5), || {
        a.drain();
        a.events.iter().any(|event| {
            matches!(event, NetEvent::Notice { kind: NoticeKind::Error, text } if text.contains("无法识别"))
        })
    });
    assert!(bad_addr_notice, "invalid AddPeer address must produce an Error notice");

    // Reserve a port with a listener, then drop it so connecting is refused.
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    a.handle.command(NetCommand::AddPeer {
        addr: format!("127.0.0.1:{closed_port}"),
    });
    let unreachable_notice = wait_until(Duration::from_secs(20), || {
        a.drain();
        a.events.iter().any(|event| {
            matches!(event, NetEvent::Notice { kind: NoticeKind::Error, text } if text.contains("无法连接") && text.contains("127.0.0.1"))
        })
    });
    assert!(
        unreachable_notice,
        "unreachable AddPeer must produce a Chinese Error notice; events: {:?}",
        a.events
    );

    // --- initial_peers uses the same path at startup ---
    let mut c = Node::start_full(
        format!("c-{}", next_unique()),
        "Node C".to_string(),
        &root.path().join("c-dl"),
        0,
        0,
        false,
        vec![b.addr().to_string()],
    );
    let c_knows_b = wait_until(Duration::from_secs(10), || {
        c.drain();
        b.drain();
        last_peers(&c)
            .map(|peers| peers.iter().any(|p| p.id == b.device_id))
            .unwrap_or(false)
    });
    assert!(
        c_knows_b,
        "initial_peers should be added via the same hello path at startup; events: {:?}",
        c.events
    );
    // B should also have been told about C.
    let b_knows_c = wait_until(Duration::from_secs(10), || {
        c.drain();
        b.drain();
        last_peers(&b)
            .map(|peers| peers.iter().any(|p| p.id == c.device_id && p.name == "Node C"))
            .unwrap_or(false)
    });
    assert!(b_knows_c, "B should learn about initial_peers client C");
}

#[test]
fn tcp_port_falls_back_when_preferred_is_occupied() {
    let root = TempDir::new("ports");
    // Occupy a port on 0.0.0.0 so the OS refuses it for our listener.  Use a
    // non-ephemeral range (20_000..20_100) that the OS won't auto-assign to
    // the many other concurrent test sockets, otherwise +1..+20 would be
    // jammed with outgoing connection ports.
    let occupied_listener = (20_000u16..20_100)
        .find_map(|port| TcpListener::bind(("0.0.0.0", port)).ok())
        .expect("find a free port to occupy in 20000..20100");
    let occupied = occupied_listener.local_addr().unwrap().port();
    assert!(occupied < 65_000, "occupied port should leave room for +20 fallback");

    let node = Node::start("fallback", "Fallback", &root.path().join("dl"), occupied);
    let actual = node.handle.tcp_port();
    assert_ne!(actual, occupied, "must not report the occupied port");
    assert!(
        actual > occupied && actual <= occupied + 20,
        "expected fallback within +1..+20 of {occupied}, got {actual}"
    );
    // The reported port really is listening.
    let stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], actual)), Duration::from_secs(5))
        .expect("connect to fallback port");
    drop(stream);
    drop(occupied_listener);

    // local_ip() is a parseable address (never empty) and udp_port() is 0 when
    // discovery is disabled.
    let ip: IpAddr = node.handle.local_ip().parse().expect("local_ip must parse as IpAddr");
    assert!(!node.handle.local_ip().is_empty());
    let _ = ip;
    assert_eq!(node.handle.udp_port(), 0);
}

// ===========================================================================
// (d) Screen watch flows against a scripted raw peer (no capture needed)
// ===========================================================================

/// Scripted peer behaviour for `watch_reject_accept_frames_and_remote_stop`.
/// Connection 1: rejects the watch request.  Connection 2: accepts, sends two
/// binary frames, pauses briefly (so the test can observe the latest frame)
/// then sends ScreenStop{reason:None}.
#[test]
fn watch_reject_accept_frames_latest_only_and_remote_stop() {
    let root = TempDir::new("watch1");
    let listener = TcpListener::bind("127.0.0.1:0").expect("scripted listener");
    let server_addr = listener.local_addr().unwrap();
    let expected_viewer_id = {
        // Build the watcher first so the scripted server can verify its hello.
        let node = Node::start("watcher", "Watcher", &root.path().join("dl"), 0);
        node
    };
    let mut watcher = expected_viewer_id;
    let viewer_device_id = watcher.device_id.clone();

    let server = std::thread::Builder::new().name("scripted-watch-server".into()).spawn(move || {
        // --- conn 1: reject ---
        let (stream, _) = listener.accept().expect("accept conn 1");
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut conn = RawConn { stream };
        match conn.read_msg() {
            Message::ScreenWatch { from } => {
                assert_eq!(from.device_id, viewer_device_id);
                assert_eq!(from.name, "Watcher");
            }
            other => panic!("expected ScreenWatch, got {other:?}"),
        }
        conn.send_msg(&Message::ScreenReject {
            reason: Some("现在不方便".to_string()),
        });
        drop(conn);

        // --- conn 2: accept, two frames, then stop ---
        let (stream, _) = listener.accept().expect("accept conn 2");
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut conn = RawConn { stream };
        match conn.read_msg() {
            Message::ScreenWatch { .. } => {}
            other => panic!("expected ScreenWatch, got {other:?}"),
        }
        conn.send_msg(&Message::ScreenAccept {
            width: 1280,
            height: 720,
            fps: 30,
        });
        std::thread::sleep(Duration::from_millis(40));
        conn.send_binary(b"jpeg-frame-1");
        std::thread::sleep(Duration::from_millis(40));
        conn.send_binary(b"jpeg-frame-2");
        // Keep the connection open long enough for the test to observe frame 2
        // as the coalesced latest frame, then announce a remote stop.
        std::thread::sleep(Duration::from_millis(450));
        conn.send_msg(&Message::ScreenStop { reason: None });
        std::thread::sleep(Duration::from_millis(80));
    });

    let peer = Peer {
        id: "scripted-peer-1".to_string(),
        name: "客厅 Mac".to_string(),
        platform: Platform::Macos,
        addr: server_addr,
        sharing: true,
    };

    // --- rejected watch ---
    watcher.handle.command(NetCommand::Watch { peer: peer.clone() });
    let rejected = wait_until(Duration::from_secs(6), || {
        watcher.drain();
        watch_events(&watcher).iter().any(|event| {
            matches!(event, WatchEvent::Rejected { peer_name, message } if peer_name == "客厅 Mac" && message == "现在不方便")
        })
    });
    assert!(rejected, "watch rejection should surface as WatchEvent::Rejected; events: {:?}", watcher.events);
    assert!(watcher.handle.remote_frame().is_none(), "no frame after rejection");

    // --- accepted watch: Started, remote frame (latest), Ended ---
    watcher.handle.command(NetCommand::Watch { peer: peer.clone() });
    let started = wait_until(Duration::from_secs(6), || {
        watcher.drain();
        watch_events(&watcher).iter().any(|event| {
            matches!(event, WatchEvent::Started { peer_id, peer_name, addr } if peer_id == "scripted-peer-1" && peer_name == "客厅 Mac" && *addr == server_addr)
        })
    });
    assert!(started, "watch accept should emit WatchEvent::Started; events: {:?}", watcher.events);

    // The second frame must arrive as the latest remote frame.  Poll until it
    // shows up (frame 1 or 2 may be observed first).
    let mut latest: Option<(Vec<u8>, u32, u32, u64)> = None;
    let saw_latest = wait_until(Duration::from_secs(3), || {
        if let Some(frame) = watcher.handle.remote_frame() {
            if frame.jpeg == b"jpeg-frame-2" {
                latest = Some((frame.jpeg.clone(), frame.width, frame.height, frame.seq));
                return true;
            }
        }
        false
    });
    assert!(
        saw_latest,
        "remote_frame() should hold the coalesced latest JPEG (jpeg-frame-2); got {:?}",
        watcher.handle.remote_frame().map(|f| f.jpeg)
    );
    let (jpeg, width, height, seq) = latest.unwrap();
    assert_eq!(jpeg, b"jpeg-frame-2");
    assert_eq!(width, 0, "remote frames must carry width 0 (UI infers dims from JPEG)");
    assert_eq!(height, 0, "remote frames must carry height 0");
    assert!(seq >= 1, "remote frame sequence should advance");

    // Remote ScreenStop -> Ended with a reason, remote frame cleared.
    let ended = wait_until(Duration::from_secs(5), || {
        watcher.drain();
        watch_events(&watcher).iter().any(|event| matches!(
            event,
            WatchEvent::Ended { peer_name, reason: Some(reason) }
                if peer_name == "客厅 Mac" && !reason.is_empty()
        ))
    });
    assert!(ended, "ScreenStop should emit Ended with a reason; events: {:?}", watcher.events);
    // watch_finish clears the remote frame before emitting Ended.
    assert!(
        watcher.handle.remote_frame().is_none(),
        "remote frame should be cleared after the watch ends"
    );

    server
        .expect("spawn scripted server thread")
        .join()
        .expect("scripted server thread must not panic");
}

/// A scripted peer that accepts and then pushes a numbered frame every 25 ms
/// until its writes fail (the watcher went away) or the bounded loop ends.
fn spawn_frame_pusher(prefix: &'static str) -> (SocketAddr, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("pusher listener");
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::Builder::new()
        .name(format!("pusher-{prefix}"))
        .spawn(move || {
            let (stream, _) = listener.accept().expect("accept watcher");
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut conn = RawConn { stream };
            match conn.read_msg() {
                Message::ScreenWatch { .. } => {}
                other => panic!("pusher {prefix}: expected ScreenWatch, got {other:?}"),
            }
            conn.send_msg(&Message::ScreenAccept {
                width: 640,
                height: 480,
                fps: 25,
            });
            for i in 0..160u32 {
                let payload = format!("{prefix}-{i}").into_bytes();
                let mut header = [0u8; 5];
                header[0] = TAG_BINARY;
                header[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
                if conn.stream.write_all(&header).is_err()
                    || conn.stream.write_all(&payload).is_err()
                    || conn.stream.flush().is_err()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        })
        .expect("spawn pusher thread");
    (addr, handle)
}

#[test]
fn new_watch_replaces_previous_stop_watching_ends_and_failures_report_chinese() {
    let root = TempDir::new("watch2");
    let (addr1, server1) = spawn_frame_pusher("s1");
    let (addr2, server2) = spawn_frame_pusher("s2");
    let mut watcher = Node::start("watcher", "Watcher", &root.path().join("dl"), 0);

    let peer1 = Peer {
        id: "p1".to_string(),
        name: "Peer One".to_string(),
        platform: Platform::Macos,
        addr: addr1,
        sharing: true,
    };
    let peer2 = Peer {
        id: "p2".to_string(),
        name: "Peer Two".to_string(),
        platform: Platform::Other,
        addr: addr2,
        sharing: true,
    };

    // --- first watch starts and receives s1 frames ---
    watcher.handle.command(NetCommand::Watch { peer: peer1.clone() });
    let first_started = wait_until(Duration::from_secs(6), || {
        watcher.drain();
        let started = watch_events(&watcher)
            .iter()
            .any(|event| matches!(event, WatchEvent::Started { peer_id, .. } if peer_id == "p1"));
        let has_frame = watcher
            .handle
            .remote_frame()
            .map(|f| f.jpeg.starts_with(b"s1-"))
            .unwrap_or(false);
        started && has_frame
    });
    assert!(first_started, "first watch should start and receive s1 frames");

    // --- a new Watch replaces the previous one (old task stays silent) ---
    watcher.handle.command(NetCommand::Watch { peer: peer2.clone() });
    let second_started = wait_until(Duration::from_secs(6), || {
        watcher.drain();
        let started = watch_events(&watcher)
            .iter()
            .any(|event| matches!(event, WatchEvent::Started { peer_id, .. } if peer_id == "p2"));
        let has_frame = watcher
            .handle
            .remote_frame()
            .map(|f| f.jpeg.starts_with(b"s2-"))
            .unwrap_or(false);
        started && has_frame
    });
    assert!(
        second_started,
        "second watch should replace the first and receive s2 frames; events: {:#?}",
        watcher.events
    );
    assert!(
        !has_watch_ended(&watcher),
        "the superseded watch task must not emit Ended; events: {:?}",
        watcher.events
    );
    // Sequence numbers restart for a new watch: the first s2 frame is seq 1
    // (some later frame may already be current, so just assert seq >= 1).
    assert!(watcher.handle.remote_frame().unwrap().seq >= 1);

    // --- StopWatching: cancels, clears remote frame, emits Ended { reason: None } ---
    watcher.handle.command(NetCommand::StopWatching);
    let stopped = wait_until(Duration::from_secs(4), || {
        watcher.drain();
        watch_events(&watcher).iter().any(|event| {
            matches!(event, WatchEvent::Ended { peer_name, reason: None } if peer_name == "Peer Two")
        })
    });
    assert!(stopped, "StopWatching must emit Ended {{ peer_name, reason: None }}");
    assert!(
        watcher.handle.remote_frame().is_none(),
        "StopWatching must clear the remote frame"
    );
    let ended_count = watch_events(&watcher)
        .iter()
        .filter(|event| matches!(event, WatchEvent::Ended { .. }))
        .count();
    assert_eq!(ended_count, 1, "exactly one Ended expected from the user stop");

    // --- failure to connect -> Failed with a Chinese message, remote stays empty ---
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let missing = Peer {
        id: "missing-peer".to_string(),
        name: "Missing Peer".to_string(),
        platform: Platform::Other,
        addr: SocketAddr::from(([127, 0, 0, 1], closed_port)),
        sharing: true,
    };
    watcher.handle.command(NetCommand::Watch { peer: missing });
    let failed = wait_until(Duration::from_secs(8), || {
        watcher.drain();
        watch_events(&watcher).iter().any(|event| match event {
            WatchEvent::Failed { peer_name, message } => {
                peer_name == "Missing Peer"
                    && !message.is_empty()
                    && message.chars().any(|c| c as u32 >= 0x4e00)
            }
            _ => false,
        })
    });
    assert!(
        failed,
        "connecting to a closed port should emit WatchEvent::Failed with a Chinese message; events: {:?}",
        watcher.events
    );
    assert!(watcher.handle.remote_frame().is_none());

    // Scripted pushers exit once the watcher's connection is dropped and their
    // next write fails; join so no thread outlives the test.
    server1.join().expect("pusher 1 thread");
    server2.join().expect("pusher 2 thread");
}

// ===========================================================================
// (d2) Real capture roundtrip: StartSharing -> Watch -> StopWatching -> Stop.
// Skipped (with a note) when the media layer cannot capture in this
// environment (e.g. no screen-recording permission in CI/headless runs).
// ===========================================================================

#[test]
fn screen_share_roundtrip_if_capture_is_available() {
    let root = TempDir::new("share");
    let mut host = Node::start("host", "Share Host", &root.path().join("host-dl"), 0);
    let mut viewer = Node::start("viewer", "Share Viewer", &root.path().join("viewer-dl"), 0);

    host.handle.command(NetCommand::StartSharing {
        monitor_index: 0,
        quality: Quality::Smooth,
        fps: 10,
    });

    // Wait for Started or Failed.  Capture start runs on a blocking thread in
    // the engine; up to ~12 s covers first-frame probing on a busy machine.
    let mut started: Option<(String, u32, u32, Quality)> = None;
    let mut failed: Option<String> = None;
    let outcome = wait_until(Duration::from_secs(12), || {
        host.drain();
        for event in &host.events {
            match event {
                NetEvent::Share(ShareEvent::Started {
                    monitor_name,
                    width,
                    height,
                    quality,
                }) => {
                    if started.is_none() {
                        started = Some((monitor_name.clone(), *width, *height, *quality));
                    }
                }
                NetEvent::Share(ShareEvent::Failed(message)) => {
                    if started.is_none() {
                        failed = Some(message.clone());
                    }
                }
                _ => {}
            }
        }
        started.is_some() || failed.is_some()
    });

    let Some((monitor_name, width, height, quality)) = started else {
        eprintln!(
            "[skip] real screen capture unavailable in this environment ({:?}); \
             the scripted screen-watch tests still cover the streaming protocol",
            if outcome { failed } else { Some("capture start timed out".to_string()) }
        );
        // Dropping the handles must not hang even if capture never produced a frame.
        return;
    };
    assert!(!monitor_name.trim().is_empty(), "Started monitor_name must not be empty");
    assert_eq!(quality, Quality::Smooth);
    // width/height come from monitor metadata or the first frame; either way a
    // real display should report non-zero dimensions.
    assert!(width > 0 && height > 0, "Started dims should be non-zero, got {width}x{height}");

    // Local preview: latest captured JPEG with the media layer's real dims.
    let preview_ok = wait_until(Duration::from_secs(5), || {
        host.handle
            .preview_frame()
            .map(|frame| !frame.jpeg.is_empty() && frame.width > 0 && frame.height > 0)
            .unwrap_or(false)
    });
    assert!(preview_ok, "preview_frame() should expose captured JPEG frames while sharing");
    let preview = host.handle.preview_frame().unwrap();
    assert!(!preview.jpeg.is_empty());

    // Host's own hello advertises sharing=true via TCP hello: a fresh AddPeer
    // from the viewer should observe sharing=true on the host's peer entry.
    viewer.handle.command(NetCommand::AddPeer {
        addr: host.addr().to_string(),
    });
    let sharing_seen = wait_until(Duration::from_secs(8), || {
        viewer.drain();
        host.drain();
        last_peers(&viewer)
            .map(|peers| {
                peers
                    .iter()
                    .any(|p| p.id == host.device_id && p.name == "Share Host" && p.sharing)
            })
            .unwrap_or(false)
    });
    assert!(sharing_seen, "peers table should mark the sharing host as sharing=true; peers: {:?}", last_peers(&viewer));

    let host_peer = Peer {
        id: host.device_id.clone(),
        name: "Share Host".to_string(),
        platform: Platform::current(),
        addr: host.addr(),
        sharing: true,
    };
    viewer.handle.command(NetCommand::Watch { peer: host_peer });

    // Host asks for approval; the test is the "user" and accepts.
    let mut answered = false;
    let view_started = wait_until(Duration::from_secs(10), || {
        host.drain();
        viewer.drain();
        if !answered {
            let request = host.events.iter().rev().find_map(|event| match event {
                NetEvent::IncomingViewRequest { request_id, from } => Some((*request_id, from.clone())),
                _ => None,
            });
            if let Some((request_id, from)) = request {
                assert_eq!(from.name, "Share Viewer");
                assert_eq!(from.id, viewer.device_id);
                assert_eq!(from.addr, viewer.addr());
                host.handle.command(NetCommand::Respond { request_id, accept: true });
                answered = true;
            }
        }
        watch_events(&viewer).iter().any(|event| {
            matches!(event, WatchEvent::Started { peer_id, .. } if peer_id == &host.device_id)
        })
    });
    assert!(view_started, "viewer should reach Started after the host accepts");

    // Viewer receives real JPEG frames and the host reports one viewer.
    let got_frame = wait_until(Duration::from_secs(8), || {
        viewer
            .handle
            .remote_frame()
            .map(|frame| !frame.jpeg.is_empty())
            .unwrap_or(false)
    });
    assert!(got_frame, "viewer should receive JPEG frames from the live share");
    let remote = viewer.handle.remote_frame().unwrap();
    assert_eq!(remote.width, 0, "remote frame width must be 0");
    assert_eq!(remote.height, 0, "remote frame height must be 0");
    assert!(!remote.jpeg.is_empty());
    // A JPEG starts with SOI 0xFF 0xD8; sanity-check we're forwarding real JPEG
    // bytes (not text or a truncated header).
    assert!(
        remote.jpeg.len() > 2 && remote.jpeg[0] == 0xFF && remote.jpeg[1] == 0xD8,
        "remote frame payload should be JPEG bytes"
    );

    let host_saw_viewer = wait_until(Duration::from_secs(4), || {
        host.drain();
        host.events.iter().any(|event| {
            matches!(event, NetEvent::Share(ShareEvent::Viewers(1)))
        })
    });
    assert!(host_saw_viewer, "host should emit ShareEvent::Viewers(1)");

    // --- StopWatching: viewer stops; host sees the viewer leave ---
    viewer.handle.command(NetCommand::StopWatching);
    let viewer_stopped = wait_until(Duration::from_secs(4), || {
        viewer.drain();
        watch_events(&viewer).iter().any(|event| {
            matches!(event, WatchEvent::Ended { peer_name, reason: None } if peer_name == "Share Host")
        })
    });
    assert!(viewer_stopped, "StopWatching should emit Ended with reason None");

    let host_saw_leave = wait_until(Duration::from_secs(8), || {
        host.drain();
        host.events.iter().any(|event| {
            matches!(event, NetEvent::Share(ShareEvent::Viewers(0)))
        })
    });
    assert!(
        host_saw_leave,
        "host should emit Viewers(0) once the viewer disconnects; share events: {:?}",
        host.events
    );
    // Frames may still be produced for the local preview (share still active).
    assert!(host.handle.preview_frame().is_some(), "local preview continues while sharing");

    // --- StopSharing: Stopped, no local preview, peers see sharing=false ---
    host.handle.command(NetCommand::StopSharing);
    let host_stopped = wait_until(Duration::from_secs(5), || {
        host.drain();
        host.events.iter().rev().any(|event| {
            matches!(event, NetEvent::Share(ShareEvent::Stopped))
        })
    });
    assert!(host_stopped, "StopSharing should emit ShareEvent::Stopped");
    // Clear preview happens synchronously inside the stop handler; poll briefly
    // in case the event was queued just before it was observed.
    let preview_cleared = wait_until(Duration::from_secs(2), || host.handle.preview_frame().is_none());
    assert!(preview_cleared, "StopSharing must clear preview_frame()");
    // Manual peer refresh should propagate sharing=false to the viewer.
    let sharing_cleared = wait_until(Duration::from_secs(8), || {
        viewer.drain();
        host.drain();
        last_peers(&viewer)
            .map(|peers| {
                peers
                    .iter()
                    .any(|p| p.id == host.device_id && !p.sharing)
            })
            .unwrap_or(false)
    });
    assert!(
        sharing_cleared,
        "manual peers should learn sharing=false after StopSharing; peers: {:?}",
        last_peers(&viewer)
    );
}

// ===========================================================================
// (e) UDP discovery receive path: hello updates, sharing/name changes, expiry
// ===========================================================================

#[test]
fn udp_discovery_receives_hello_updates_peers_and_expires_after_six_seconds() {
    // Pick a free UDP port for the receiver: bind an ephemeral UDP socket, read
    // its port, drop it, then let NetHandle bind that port with SO_REUSEADDR /
    // SO_REUSEPORT for discovery.
    let udp_port = {
        let sock = std::net::UdpSocket::bind("0.0.0.0:0").expect("ephemeral UDP port");
        sock.local_addr().unwrap().port()
    };
    let root = TempDir::new("discovery");
    let mut node = Node::start_full(
        format!("disc-{}", next_unique()),
        "Discovery Node".to_string(),
        &root.path().join("dl"),
        0,
        udp_port,
        true,
        Vec::new(),
    );
    assert_eq!(node.handle.udp_port(), udp_port, "discovery should bind the configured UDP port");

    // Send a raw hello datagram as another Mira would broadcast it (unicast to
    // the bound port: same receive path, no reliance on OS broadcast delivery).
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("raw UDP sender");
    let hello = |name: &str, sharing: bool, tcp_port: u16| Hello {
        magic: PROTOCOL_MAGIC.to_string(),
        version: PROTOCOL_VERSION,
        device_id: "udp-peer-1".to_string(),
        name: name.to_string(),
        platform: Platform::Windows,
        tcp_port,
        udp_port: 47890,
        sharing,
    };
    let send = |hello: &Hello| {
        let payload = serde_json::to_vec(hello).unwrap();
        sender
            .send_to(&payload, ("127.0.0.1", udp_port))
            .expect("send UDP hello");
    };

    send(&hello("客厅 Windows", false, 50123));
    let seen = wait_until(Duration::from_secs(5), || {
        node.drain();
        last_peers(&node)
            .map(|peers| {
                peers.iter().any(|p| {
                    p.id == "udp-peer-1"
                        && p.name == "客厅 Windows"
                        && p.addr == "127.0.0.1:50123".parse().unwrap()
                        && p.platform == Platform::Windows
                        && !p.sharing
                })
            })
            .unwrap_or(false)
    });
    assert!(seen, "UDP hello should add the peer (source IP + advertised TCP port); peers: {:?}", last_peers(&node));

    // A later hello with a new name + sharing=true updates the same peer entry.
    send(&hello("客厅 Windows 改名", true, 50124));
    let updated = wait_until(Duration::from_secs(5), || {
        node.drain();
        last_peers(&node)
            .map(|peers| {
                peers.iter().any(|p| {
                    p.id == "udp-peer-1"
                        && p.name == "客厅 Windows 改名"
                        && p.addr == "127.0.0.1:50124".parse().unwrap()
                        && p.sharing
                })
            })
            .unwrap_or(false)
    });
    assert!(updated, "UDP hello should refresh name/sharing/addr; peers: {:?}", last_peers(&node));

    // Our own device id is ignored even if echoed back.
    let mut own = hello("self", false, 1);
    own.device_id = node.device_id.clone();
    send(&own);

    // Non-hello / garbage UDP packets must be ignored without crashing.
    sender.send_to(b"not json at all", ("127.0.0.1", udp_port)).unwrap();
    sender
        .send_to(br#"{"magic":"other","version":1,"device_id":"x","platform":"other","tcp_port":1}"#, ("127.0.0.1", udp_port))
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    node.drain();
    let peers_after_own = last_peers(&node).unwrap();
    assert!(
        peers_after_own.iter().all(|p| p.id != node.device_id && p.id != "x"),
        "own id and foreign magic must be ignored"
    );

    // After ~6 s of silence the discovered peer expires (Peers event without it).
    let expired = wait_until(Duration::from_secs(9), || {
        node.drain();
        last_peers(&node)
            .map(|peers| peers.iter().all(|p| p.id != "udp-peer-1"))
            .unwrap_or(false)
    });
    assert!(
        expired,
        "discovered peer should expire after ~6 s without hello; last peers: {:?}",
        last_peers(&node)
    );
}


// ===========================================================================
// (f) Outgoing failure: unreachable peer -> Failed with a friendly Chinese error
// ===========================================================================

#[test]
fn send_to_unreachable_peer_fails_with_friendly_chinese_error() {
    let root = TempDir::new("sendfail");
    let mut sender = Node::start("sender", "Sender", &root.path().join("dl"), 0);

    // Pick a free non-ephemeral port, release it, then send there: the OS
    // refuses the connection immediately on loopback.
    let closed_port = (30_000u16..30_100)
        .find_map(|port| {
            let listener = TcpListener::bind(("127.0.0.1", port)).ok()?;
            let port = listener.local_addr().ok()?.port();
            drop(listener);
            Some(port)
        })
        .expect("find a free non-ephemeral port in 30000..30100");

    let file = make_local(&root.path().join("src"), "a.bin", "a.bin", b"hello unreachable peer");
    sender.handle.command(NetCommand::SendFiles {
        to: SocketAddr::from(([127, 0, 0, 1], closed_port)),
        files: vec![file],
    });

    let failed = wait_until(Duration::from_secs(20), || {
        sender.drain();
        last_transfer(&sender, Direction::Send, TransferStatus::Failed).is_some()
    });
    assert!(
        failed,
        "sending to an unreachable peer must emit a Failed transfer; events: {:?}",
        sender.events
    );
    let transfer = last_transfer(&sender, Direction::Send, TransferStatus::Failed).unwrap();
    assert_eq!(transfer.peer_name, "127.0.0.1", "unknown addr falls back to the IP string");
    assert_eq!(transfer.bytes_done, 0);
    assert!(transfer.saved_paths.is_empty());
    assert!(transfer.error.is_some());
    let error = transfer.error.unwrap();
    assert!(
        error.chars().any(|c| c as u32 >= 0x4e00),
        "failure message should be friendly Chinese, got: {error}"
    );
    assert!(
        error.contains("无法连接") || error.contains("连接"),
        "failure message should mention the connection, got: {error}"
    );
    // A failed connection attempt never emits Active/Completed for this send.
    assert!(last_transfer(&sender, Direction::Send, TransferStatus::Active).is_none());
    assert!(last_transfer(&sender, Direction::Send, TransferStatus::Completed).is_none());
}

// ===========================================================================
// (g) Real UDP broadcast discovery between two NetHandles sharing one port
// ===========================================================================

#[test]
fn udp_discovery_broadcast_finds_two_handles_on_the_same_port() {
    // Free UDP port, then both handles bind it with SO_REUSEADDR + SO_REUSEPORT.
    let udp_port = {
        let sock = std::net::UdpSocket::bind("0.0.0.0:0").expect("ephemeral UDP port");
        let port = sock.local_addr().unwrap().port();
        drop(sock);
        port
    };
    let root = TempDir::new("bcast");
    let mut a = Node::start_full(
        format!("bcast-a-{}", next_unique()),
        "Broadcast A".to_string(),
        &root.path().join("a-dl"),
        0,
        udp_port,
        true,
        Vec::new(),
    );
    let mut b = Node::start_full(
        format!("bcast-b-{}", next_unique()),
        "Broadcast B".to_string(),
        &root.path().join("b-dl"),
        0,
        udp_port,
        true,
        Vec::new(),
    );
    assert_eq!(a.handle.udp_port(), udp_port, "A should bind the configured UDP port");
    assert_eq!(b.handle.udp_port(), udp_port, "B should bind the configured UDP port");

    // No AddPeer / initial_peers here: discovery is the only way the two nodes
    // can learn about each other.  Broadcast tick is 1.5 s; allow 8 s.
    let found = wait_until(Duration::from_secs(8), || {
        a.drain();
        b.drain();
        let a_sees_b = last_peers(&a)
            .map(|peers| {
                peers.iter().any(|p| {
                    p.id == b.device_id
                        && p.name == "Broadcast B"
                        && p.addr.port() == b.handle.tcp_port()
                        && p.platform == Platform::current()
                        && !p.sharing
                })
            })
            .unwrap_or(false);
        let b_sees_a = last_peers(&b)
            .map(|peers| {
                peers.iter().any(|p| {
                    p.id == a.device_id
                        && p.name == "Broadcast A"
                        && p.addr.port() == a.handle.tcp_port()
                })
            })
            .unwrap_or(false);
        a_sees_b && b_sees_a
    });
    assert!(
        found,
        "UDP broadcast hello should make both handles discover each other; a peers: {:?}; b peers: {:?}",
        last_peers(&a),
        last_peers(&b)
    );

    // UpdateName broadcasts immediately (no manual peer exists, so only the
    // immediate UDP hello can carry the new name).
    b.handle.command(NetCommand::UpdateName {
        name: "Broadcast B 改名".to_string(),
    });
    let renamed = wait_until(Duration::from_secs(4), || {
        a.drain();
        b.drain();
        last_peers(&a)
            .map(|peers| {
                peers
                    .iter()
                    .any(|p| p.id == b.device_id && p.name == "Broadcast B 改名")
            })
            .unwrap_or(false)
    });
    assert!(
        renamed,
        "UpdateName should reach the discovered peer quickly via UDP broadcast; a peers: {:?}",
        last_peers(&a)
    );
}

// ===========================================================================
// (h) Multiple viewers on one live share (skipped when capture unavailable)
// ===========================================================================

#[test]
fn screen_share_allows_multiple_viewers_if_capture_is_available() {
    let root = TempDir::new("share-multi");
    let mut host = Node::start("host", "Multi Host", &root.path().join("host-dl"), 0);
    host.handle.command(NetCommand::StartSharing {
        monitor_index: 0,
        quality: Quality::Smooth,
        fps: 10,
    });

    let mut failed: Option<String> = None;
    let outcome = wait_until(Duration::from_secs(12), || {
        host.drain();
        if host
            .events
            .iter()
            .any(|event| matches!(event, NetEvent::Share(ShareEvent::Started { .. })))
        {
            return true;
        }
        if let Some(NetEvent::Share(ShareEvent::Failed(message))) = host
            .events
            .iter()
            .rev()
            .find(|event| matches!(event, NetEvent::Share(ShareEvent::Failed(_))))
        {
            failed = Some(message.clone());
            return true;
        }
        false
    });
    let started = host
        .events
        .iter()
        .any(|event| matches!(event, NetEvent::Share(ShareEvent::Started { .. })));
    if !started {
        eprintln!(
            "[skip] multi-viewer real capture unavailable in this environment ({:?})",
            if outcome { failed } else { Some("capture start timed out".to_string()) }
        );
        return;
    }

    let host_peer = Peer {
        id: host.device_id.clone(),
        name: "Multi Host".to_string(),
        platform: Platform::current(),
        addr: host.addr(),
        sharing: true,
    };
    let mut v1 = Node::start("v1", "Viewer One", &root.path().join("v1-dl"), 0);
    let mut v2 = Node::start("v2", "Viewer Two", &root.path().join("v2-dl"), 0);
    v1.handle.command(NetCommand::Watch {
        peer: host_peer.clone(),
    });
    v2.handle.command(NetCommand::Watch { peer: host_peer });

    let mut answered: HashSet<u64> = HashSet::new();
    let both_started = wait_until(Duration::from_secs(12), || {
        host.drain();
        v1.drain();
        v2.drain();
        // The host user accepts every view request from either viewer.
        let pending: Vec<u64> = host
            .events
            .iter()
            .filter_map(|event| match event {
                NetEvent::IncomingViewRequest { request_id, .. }
                    if !answered.contains(request_id) =>
                {
                    Some(*request_id)
                }
                _ => None,
            })
            .collect();
        for request_id in pending {
            host.handle.command(NetCommand::Respond {
                request_id,
                accept: true,
            });
            answered.insert(request_id);
        }
        let v1_started = watch_events(&v1)
            .iter()
            .any(|event| matches!(event, WatchEvent::Started { peer_id, .. } if peer_id == &host.device_id));
        let v2_started = watch_events(&v2)
            .iter()
            .any(|event| matches!(event, WatchEvent::Started { peer_id, .. } if peer_id == &host.device_id));
        let f1 = v1.handle.remote_frame().map(|f| !f.jpeg.is_empty()).unwrap_or(false);
        let f2 = v2.handle.remote_frame().map(|f| !f.jpeg.is_empty()).unwrap_or(false);
        v1_started && v2_started && f1 && f2
    });
    assert!(
        both_started,
        "both viewers should start watching and receive frames; host events: {:?}",
        host.events
    );
    assert_eq!(answered.len(), 2, "host should have approved two view requests");
    assert!(
        host.events
            .iter()
            .any(|event| matches!(event, NetEvent::Share(ShareEvent::Viewers(2)))),
        "host should emit ShareEvent::Viewers(2); share events: {:?}",
        host.events
    );

    // First viewer leaves: host reports 1 remaining viewer.
    v1.handle.command(NetCommand::StopWatching);
    let one_left = wait_until(Duration::from_secs(8), || {
        host.drain();
        v1.drain();
        last_viewers(&host) == Some(1)
    });
    assert!(
        one_left,
        "host should drop to 1 viewer after the first stops; host events: {:?}",
        host.events
    );

    // Second viewer leaves: host reports 0.
    v2.handle.command(NetCommand::StopWatching);
    let none_left = wait_until(Duration::from_secs(8), || {
        host.drain();
        v2.drain();
        last_viewers(&host) == Some(0)
    });
    assert!(
        none_left,
        "host should drop to 0 viewers after the second stops; host events: {:?}",
        host.events
    );
    assert!(wait_until(Duration::from_secs(3), || {
        v1.drain();
        has_watch_ended(&v1)
    }));
    assert!(wait_until(Duration::from_secs(3), || {
        v2.drain();
        has_watch_ended(&v2)
    }));

    host.handle.command(NetCommand::StopSharing);
    assert!(wait_until(Duration::from_secs(5), || {
        host.drain();
        host.events
            .iter()
            .rev()
            .any(|event| matches!(event, NetEvent::Share(ShareEvent::Stopped)))
    }));
    assert!(wait_until(Duration::from_secs(2), || {
        host.handle.preview_frame().is_none()
    }));
}


// ===========================================================================
// Remote control (task-3): viewer -> sharer input channel
// ===========================================================================
//
// Safety: input injection is a no-op in tests.  `ensure_input_dry_run` sets
// `MIRA_INPUT_DRY_RUN=1` in this process before any share can apply input;
// the backend honours it by treating `InputInjector::new/apply` as no-ops.
// Tests never touch the real mouse/keyboard.

/// Make sure the input backend never touches the real mouse/keyboard in tests.
fn ensure_input_dry_run() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::env::set_var("MIRA_INPUT_DRY_RUN", "1");
    });
}

#[derive(Default, Debug)]
struct InputLog {
    events: Vec<InputEvent>,
    batch_sizes: Vec<usize>,
}

/// Scripted watch peer that records every `Message::Input` batch received from
/// the viewer while continuously sending small binary "frames" so the watcher's
/// read loop stays active.  Exits when the watcher disconnects.
fn spawn_input_recording_peer(
    prefix: &'static str,
) -> (SocketAddr, Arc<StdMutex<InputLog>>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("recording listener");
    let addr = listener.local_addr().unwrap();
    let log: Arc<StdMutex<InputLog>> = Arc::new(StdMutex::new(InputLog::default()));
    let log_for_thread = log.clone();
    let handle = std::thread::Builder::new()
        .name(format!("input-peer-{prefix}"))
        .spawn(move || {
            let (stream, _) = listener.accept().expect("accept watcher");
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut conn = RawConn { stream };
            match conn.read_msg() {
                Message::ScreenWatch { .. } => {}
                other => panic!("input-peer {prefix}: expected ScreenWatch, got {other:?}"),
            }
            conn.send_msg(&Message::ScreenAccept {
                width: 640,
                height: 480,
                fps: 25,
            });

            // Reader thread: record input batches independently of frame writes.
            let reader_stream = conn.stream.try_clone().expect("clone stream for input reader");
            reader_stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
            let log_for_reader = log_for_thread.clone();
            let reader = std::thread::spawn(move || {
                let mut reader = RawConn {
                    stream: reader_stream,
                };
                loop {
                    match reader.read_frame() {
                        Ok((TAG_JSON, payload)) => {
                            if let Ok(Message::Input { events }) =
                                serde_json::from_slice::<Message>(&payload)
                            {
                                let mut entry = log_for_reader
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                entry.batch_sizes.push(events.len());
                                entry.events.extend(events);
                            }
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            });

            // Keep frames flowing until the watcher goes away.
            for i in 0..160u32 {
                let payload = format!("{prefix}-frame-{i}").into_bytes();
                let mut header = [0u8; 5];
                header[0] = TAG_BINARY;
                header[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
                if conn.stream.write_all(&header).is_err()
                    || conn.stream.write_all(&payload).is_err()
                    || conn.stream.flush().is_err()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            let _ = conn.stream.shutdown(Shutdown::Both);
            let _ = reader.join();
        })
        .expect("spawn input-recording peer");
    (addr, log, handle)
}

#[test]
fn watch_forwards_input_to_current_session_only_and_respects_limits() {
    ensure_input_dry_run();
    let root = TempDir::new("input-watch");
    let (addr1, log1, server1) = spawn_input_recording_peer("in1");
    let (addr2, log2, server2) = spawn_input_recording_peer("in2");
    let mut watcher = Node::start("watcher", "Watcher", &root.path().join("dl"), 0);

    let peer1 = Peer {
        id: "input-p1".to_string(),
        name: "Input Peer One".to_string(),
        platform: Platform::Macos,
        addr: addr1,
        sharing: true,
    };
    let peer2 = Peer {
        id: "input-p2".to_string(),
        name: "Input Peer Two".to_string(),
        platform: Platform::Other,
        addr: addr2,
        sharing: true,
    };

    // Input before any Watch is silently ignored (no panic / no queue leak).
    watcher.handle.command(NetCommand::SendInput {
        events: vec![InputEvent::PointerMove { x: 0.1, y: 0.1 }],
    });

    // ---- first watch session ----
    watcher.handle.command(NetCommand::Watch { peer: peer1.clone() });
    let started1 = wait_until(Duration::from_secs(6), || {
        watcher.drain();
        watch_events(&watcher)
            .iter()
            .any(|event| matches!(event, WatchEvent::Started { peer_id, .. } if peer_id == "input-p1"))
            && watcher.handle.remote_frame().is_some()
    });
    assert!(started1, "first watch should start and receive frames");

    let events = vec![
        InputEvent::PointerMove { x: 0.25, y: 0.75 },
        InputEvent::PointerButton {
            x: 0.5,
            y: 0.5,
            button: MouseButton::Left,
            pressed: true,
            modifiers: Modifiers::default(),
        },
        InputEvent::PointerButton {
            x: 0.5,
            y: 0.5,
            button: MouseButton::Left,
            pressed: false,
            modifiers: Modifiers::default(),
        },
        InputEvent::Scroll {
            x: 0.5,
            y: 0.5,
            dx: 0.0,
            dy: -2.0,
        },
        InputEvent::KeyTap {
            key: KeyCode::A,
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        },
        InputEvent::Text {
            text: "你好 Mira!".to_string(),
        },
    ];
    watcher.handle.command(NetCommand::SendInput {
        events: events.clone(),
    });
    let got_first = wait_until(Duration::from_secs(6), || {
        log1.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .events
            .len()
            == events.len()
    });
    assert!(
        got_first,
        "scripted peer should receive all input events in order; got {:?}",
        log1.lock().unwrap().events
    );
    {
        let log = log1.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(log.events, events, "events must arrive in order and byte-for-byte");
        assert_eq!(log.batch_sizes, vec![events.len()], "one SendInput call -> one wire batch here");
        assert!(
            log.batch_sizes.iter().all(|n| *n > 0 && *n <= MAX_INPUT_EVENTS_PER_BATCH),
            "wire batch sizes must respect the 256-event limit: {:?}",
            log.batch_sizes
        );
    }

    // Frames keep arriving while input flows.
    let seq_before = watcher.handle.remote_frame().map(|f| f.seq).unwrap_or(0);
    let seq_advanced = wait_until(Duration::from_secs(3), || {
        watcher
            .handle
            .remote_frame()
            .map(|frame| frame.seq > seq_before)
            .unwrap_or(false)
    });
    assert!(seq_advanced, "screen frames should keep arriving while input is forwarded");

    // A >256-event SendInput is chunked into wire batches of <=256 events and
    // delivered completely, in order.
    let many: Vec<InputEvent> = (0..300u32)
        .map(|i| InputEvent::PointerMove {
            x: i as f32 / 300.0,
            y: 0.5,
        })
        .collect();
    watcher.handle.command(NetCommand::SendInput {
        events: many.clone(),
    });
    let got_many = wait_until(Duration::from_secs(8), || {
        log1.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .events
            .len()
            == events.len() + many.len()
    });
    assert!(got_many, "large SendInput should be chunked and fully delivered");
    {
        let log = log1.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(&log.events[events.len()..], &many[..]);
        assert!(
            log.batch_sizes.iter().all(|n| *n > 0 && *n <= MAX_INPUT_EVENTS_PER_BATCH),
            "every wire batch must be 1..=256 events: {:?}",
            log.batch_sizes
        );
        assert!(log.batch_sizes.len() >= 3, "6 + 300 events need at least 3 wire batches: {:?}", log.batch_sizes);
    }

    // Locally invalid input (text over the 4096-char limit) is rejected with a
    // Chinese Error Notice and never put on the wire.
    let before_invalid = log1.lock().unwrap().events.len();
    watcher.handle.command(NetCommand::SendInput {
        events: vec![InputEvent::Text {
            text: "x".repeat(5000),
        }],
    });
    let notice = wait_until(Duration::from_secs(4), || {
        watcher.drain();
        watcher.events.iter().any(|event| {
            matches!(event, NetEvent::Notice { kind: NoticeKind::Error, text }
                if text.contains("远程控制") && text.contains("上限"))
        })
    });
    assert!(
        notice,
        "invalid local input should emit a Chinese Error Notice; events: {:?}",
        watcher.events
    );
    std::thread::sleep(Duration::from_millis(180));
    assert_eq!(
        log1.lock().unwrap().events.len(),
        before_invalid,
        "invalid input must never be sent to the peer"
    );

    // ---- StopWatching: Ended{reason: None}; later input is ignored ----
    watcher.handle.command(NetCommand::StopWatching);
    let stopped = wait_until(Duration::from_secs(4), || {
        watcher.drain();
        watch_events(&watcher).iter().any(|event| {
            matches!(event, WatchEvent::Ended { peer_name, reason: None } if peer_name == "Input Peer One")
        })
    });
    assert!(stopped, "StopWatching should emit Ended with reason None");
    assert!(watcher.handle.remote_frame().is_none());
    watcher.handle.command(NetCommand::SendInput {
        events: vec![InputEvent::PointerMove { x: 0.9, y: 0.9 }],
    });
    std::thread::sleep(Duration::from_millis(220));
    let count_after_stop = log1.lock().unwrap().events.len();
    assert_eq!(
        count_after_stop, before_invalid,
        "input sent after StopWatching must be ignored, not queued"
    );
    server1.join().expect("input peer 1 thread must not panic");

    // ---- second watch session: nothing stale leaks, new input works ----
    watcher.handle.command(NetCommand::Watch { peer: peer2.clone() });
    let started2 = wait_until(Duration::from_secs(6), || {
        watcher.drain();
        watch_events(&watcher)
            .iter()
            .any(|event| matches!(event, WatchEvent::Started { peer_id, .. } if peer_id == "input-p2"))
            && watcher.handle.remote_frame().is_some()
    });
    assert!(started2, "second watch should start and receive frames");
    std::thread::sleep(Duration::from_millis(250));
    assert!(
        log2.lock().unwrap().events.is_empty(),
        "stale input from the previous session must never reach the new peer"
    );
    let fresh = vec![
        InputEvent::PointerMove { x: 0.6, y: 0.4 },
        InputEvent::Text {
            text: "new session".to_string(),
        },
    ];
    watcher.handle.command(NetCommand::SendInput {
        events: fresh.clone(),
    });
    let got_fresh = wait_until(Duration::from_secs(6), || {
        log2.lock().unwrap().events.len() == fresh.len()
    });
    assert!(got_fresh, "new session should receive only its own input");
    assert_eq!(log2.lock().unwrap().events, fresh);

    watcher.handle.command(NetCommand::StopWatching);
    assert!(wait_until(Duration::from_secs(4), || {
        watcher.drain();
        has_watch_ended(&watcher)
    }));
    server2.join().expect("input peer 2 thread must not panic");
}

/// Real capture host + raw TCP viewer: the viewer sends valid and invalid
/// `Message::Input` batches, then half-closes its write side.  Verifies the
/// sharer keeps streaming frames throughout, reports invalid data once, emits
/// at most one injection-failure Notice (none in dry-run), and cleans up.
/// Skipped (with a note) when screen capture is unavailable.
#[test]
fn raw_viewer_input_keeps_live_share_alive_and_half_close_keeps_frames() {
    ensure_input_dry_run();
    let root = TempDir::new("input-share");
    let mut host = Node::start("host", "Controlled Host", &root.path().join("host-dl"), 0);
    host.handle.command(NetCommand::StartSharing {
        monitor_index: 0,
        quality: Quality::Smooth,
        fps: 10,
    });

    let mut failed: Option<String> = None;
    let outcome = wait_until(Duration::from_secs(12), || {
        host.drain();
        if host
            .events
            .iter()
            .any(|event| matches!(event, NetEvent::Share(ShareEvent::Started { .. })))
        {
            return true;
        }
        if let Some(NetEvent::Share(ShareEvent::Failed(message))) = host
            .events
            .iter()
            .rev()
            .find(|event| matches!(event, NetEvent::Share(ShareEvent::Failed(_))))
        {
            failed = Some(message.clone());
            return true;
        }
        false
    });
    let started = host
        .events
        .iter()
        .any(|event| matches!(event, NetEvent::Share(ShareEvent::Started { .. })));
    if !started {
        eprintln!(
            "[skip] raw remote-control test: real capture unavailable in this environment ({:?})",
            if outcome { failed } else { Some("capture start timed out".to_string()) }
        );
        return;
    }
    let host_port = host.handle.tcp_port();

    // Raw viewer thread: ScreenWatch -> ScreenAccept -> input batches ->
    // half-close -> count frames received in each phase.
    let viewer = std::thread::Builder::new()
        .name("raw-control-viewer".to_string())
        .spawn(move || -> (u64, u64, u64) {
            let mut conn = RawConn::connect(host_port);
            conn.send_msg(&Message::ScreenWatch { from: raw_from() });
            match conn.read_msg() {
                Message::ScreenAccept { .. } => {}
                other => panic!("raw viewer expected ScreenAccept, got {other:?}"),
            }

            // Reader thread: count binary frames until ScreenStop / EOF.
            let frames = Arc::new(AtomicU64::new(0));
            let frames_reader = frames.clone();
            let reader_stream = conn.stream.try_clone().expect("clone raw viewer stream");
            // `try_clone` dups the socket, so clear the connect-time read timeout
            // (shared by the dup) for the blocking reader; the writer keeps its
            // own write timeout.
            reader_stream.set_read_timeout(None).ok();
            let reader = std::thread::spawn(move || {
                let mut reader = RawConn {
                    stream: reader_stream,
                };
                loop {
                    match reader.read_frame() {
                        Ok((TAG_BINARY, _payload)) => {
                            frames_reader.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok((TAG_JSON, payload)) => {
                            if let Ok(Message::ScreenStop { .. }) =
                                serde_json::from_slice::<Message>(&payload)
                            {
                                break;
                            }
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            });

            // 1. Valid remote-control batch: PointerMove + KeyTap + Text.
            conn.send_msg(&Message::Input {
                events: vec![
                    InputEvent::PointerMove { x: 0.33, y: 0.66 },
                    InputEvent::KeyTap {
                        key: KeyCode::B,
                        modifiers: Modifiers {
                            primary: true,
                            ..Modifiers::default()
                        },
                    },
                    InputEvent::Text {
                        text: "mira remote".to_string(),
                    },
                ],
            });
            // Windows > 1 s so a static screen's heartbeat frame still lands.
            std::thread::sleep(Duration::from_millis(1500));
            let f1 = frames.load(Ordering::Relaxed);

            // 2. Invalid batches: too many events, then over-long text.  The
            //    sharer must ignore them (report once) and keep streaming.
            let too_many: Vec<InputEvent> = (0..(MAX_INPUT_EVENTS_PER_BATCH + 20))
                .map(|i| InputEvent::PointerMove {
                    x: 0.5,
                    y: (i % 100) as f32 / 100.0,
                })
                .collect();
            conn.send_msg(&Message::Input { events: too_many });
            conn.send_msg(&Message::Input {
                events: vec![InputEvent::Text {
                    text: "z".repeat(5000),
                }],
            });
            std::thread::sleep(Duration::from_millis(1600));
            let f2 = frames.load(Ordering::Relaxed);

            // 3. Half-close the write side (what a read-only viewer effectively
            //    does): the sharer's input reader sees EOF, frames must continue.
            conn.stream
                .shutdown(Shutdown::Write)
                .expect("half-close raw viewer write side");
            std::thread::sleep(Duration::from_millis(1600));
            let f3 = frames.load(Ordering::Relaxed);

            conn.stream.shutdown(Shutdown::Both).ok();
            let _ = reader.join();
            (f1, f2, f3)
        })
        .expect("spawn raw control viewer");

    // Main thread plays the host user: approve the viewer's request by polling
    // the host handle until the raw viewer thread finishes.
    let mut answered: HashSet<u64> = HashSet::new();
    let mut viewer_handle = Some(viewer);
    let mut approved_any = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    let report = loop {
        host.drain();
        let pending: Vec<u64> = host
            .events
            .iter()
            .filter_map(|event| match event {
                NetEvent::IncomingViewRequest { request_id, .. }
                    if !answered.contains(request_id) =>
                {
                    Some(*request_id)
                }
                _ => None,
            })
            .collect();
        for request_id in pending {
            host.handle.command(NetCommand::Respond {
                request_id,
                accept: true,
            });
            answered.insert(request_id);
            approved_any = true;
        }
        if viewer_handle
            .as_ref()
            .map(|handle| handle.is_finished())
            .unwrap_or(false)
        {
            break viewer_handle
                .take()
                .unwrap()
                .join()
                .expect("raw control viewer thread must not panic");
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for raw control viewer (approved={approved_any}); host events: {:?}",
                host.events
            );
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    assert!(approved_any, "host should have received and approved the viewer request");
    let (f1, f2, f3) = report;
    assert!(f1 >= 1, "viewer should receive frames after acceptance (f1={f1})");
    assert!(
        f2 > f1,
        "frames must keep arriving after the valid batch and while invalid input batches are ignored (f1={f1}, f2={f2})"
    );
    assert!(
        f3 > f2,
        "frames must keep arriving after the viewer half-closes its input side (f2={f2}, f3={f3})"
    );

    // Invalid batches are reported at most once (not per event / per batch).
    let saw_invalid_notice = wait_until(Duration::from_secs(5), || {
        host.drain();
        host.events.iter().any(|event| {
            matches!(event, NetEvent::Notice { kind: NoticeKind::Error, text }
                if text.contains("无效远程控制数据"))
        })
    });
    assert!(
        saw_invalid_notice,
        "invalid input batches should be reported with a Chinese Error Notice; notices: {:?}",
        host.events
            .iter()
            .filter(|event| matches!(event, NetEvent::Notice { .. }))
            .collect::<Vec<_>>()
    );
    let invalid_notice_count = host
        .events
        .iter()
        .filter(|event| matches!(event, NetEvent::Notice { text, .. } if text.contains("无效远程控制数据")))
        .count();
    assert_eq!(invalid_notice_count, 1, "exactly ONE invalid-data notice per viewer session (got {invalid_notice_count})");
    let injection_notice_count = host
        .events
        .iter()
        .filter(|event| matches!(event, NetEvent::Notice { text, .. } if text.contains("远程控制未能生效")))
        .count();
    assert!(
        injection_notice_count <= 1,
        "at most ONE injection-failure notice per viewer session (got {injection_notice_count})"
    );

    // Viewer is gone: the host notices and drops to 0 viewers.
    let viewer_left = wait_until(Duration::from_secs(8), || {
        host.drain();
        last_viewers(&host) == Some(0)
    });
    assert!(
        viewer_left,
        "host should emit Viewers(0) after the viewer disconnects; events: {:?}",
        host.events
    );

    host.handle.command(NetCommand::StopSharing);
    let stopped = wait_until(Duration::from_secs(5), || {
        host.drain();
        host.events
            .iter()
            .rev()
            .any(|event| matches!(event, NetEvent::Share(ShareEvent::Stopped)))
    });
    assert!(stopped, "StopSharing should emit Stopped after the control session");
    assert!(wait_until(Duration::from_secs(2), || {
        host.handle.preview_frame().is_none()
    }));
}
