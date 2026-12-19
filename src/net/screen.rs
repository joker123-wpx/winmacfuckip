//! Screen sharing: local capture -> approved viewers, and watching a remote
//! peer's share.
//!
//! Capture itself lives in [`crate::media`]; this module only:
//! * starts the capture worker on a blocking thread, publishes frames into the
//!   local preview `watch` channel and wakes viewer tasks (latest frame only),
//! * asks the user before letting a remote peer watch (`IncomingViewRequest`),
//! * streams the latest JPEG as binary frames to each approved viewer,
//! * while streaming, reads `Message::Input` batches from each viewer and
//!   applies them to the shared monitor through [`crate::input::InputInjector`]
//!   (remote control; injection errors are reported once per viewer session as
//!   a friendly Notice and never stop the stream),
//! * runs the watcher side: TCP `screen_watch` handshake, then publishes each
//!   received JPEG into the `remote_frame` watch channel (width/height 0; the
//!   UI codec infers dimensions from the JPEG), and forwards queued
//!   `NetCommand::SendInput` events to the sharer as `Message::Input` batches.
//!
//! No JPEG decoding happens here.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::io::AsyncWrite;
use tokio::net::TcpStream;
use tokio::sync::watch;

use crate::input::{InputEvent, InputInjector};
use crate::media::{CaptureHandle, MonitorInfo, Quality, ScreenFrame};
use crate::model::Peer;
use crate::net::discovery;
use crate::net::protocol::{
    friendly_frame_error, friendly_io_error, read_frame, validate_input_events, write_binary,
    write_message, FrameError, Message, MAX_INPUT_EVENTS_PER_BATCH, MAX_JSON_LEN, TAG_BINARY,
};
use crate::net::{Engine, NetEvent, NoticeKind, ShareEvent, WatchEvent};

use super::engine::{
    ShareInfo, ViewerCtl, ACCEPT_WAIT_TIMEOUT, APPROVAL_TIMEOUT, CONNECT_TIMEOUT,
    FRAME_WRITE_TIMEOUT, HANDSHAKE_TIMEOUT, INPUT_SEND_TIMEOUT, MAX_VIEWERS, WATCH_FRAME_TIMEOUT,
};

/// After a local sharing/name change: broadcast over UDP immediately and wake
/// the manual-peer refresh loop so manual peers learn about it right away.
fn announce_change(engine: &Arc<Engine>) {
    discovery::trigger_broadcast(engine);
    engine.refresh_notify.notify_one();
}

// ---------------------------------------------------------------------------
// Remote control: bounded input queue + viewer -> sharer routing
// ---------------------------------------------------------------------------

/// Maximum queued events awaiting transmission (across any number of
/// `SendInput` calls).  Bounds memory and worst-case input latency.
const MAX_QUEUED_INPUT_EVENTS: usize = 512;
/// Headroom reserved for the `{"type":"input","events":[...]}` wrapper when
/// packing events into one JSON frame.
const INPUT_FRAME_HEADROOM: usize = 512;

/// Bounded per-watch-session queue of remote-control events.  The viewer UI
/// pushes batches via `NetCommand::SendInput`; the active `run_watch` task
/// drains them and writes `Message::Input` frames to the sharer.
///
/// * Capacity is [`MAX_QUEUED_INPUT_EVENTS`] events; when full the *oldest*
///   events are dropped (latest input wins — a stalled link can never grow an
///   unbounded backlog or delay the mouse for seconds).
/// * A new `Watch` creates a brand-new queue, and `StopWatching` / terminal
///   watch events drop the state's reference, so stale events can never be
///   forwarded to a different session.
pub(crate) struct InputQueue {
    events: StdMutex<VecDeque<InputEvent>>,
    notify: tokio::sync::Notify,
}

impl InputQueue {
    fn new() -> Self {
        Self {
            events: StdMutex::new(VecDeque::new()),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// Push validated events, dropping the oldest if the queue is full.
    fn push_events(&self, events: Vec<InputEvent>) {
        if events.is_empty() {
            return;
        }
        {
            let mut queue = self
                .events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for event in events {
                while queue.len() >= MAX_QUEUED_INPUT_EVENTS {
                    queue.pop_front();
                }
                queue.push_back(event);
            }
        }
        self.notify.notify_one();
    }

    /// Take the next batch to send: at most `MAX_INPUT_EVENTS_PER_BATCH`
    /// events and serialized size within the JSON frame limit.  Events that do
    /// not fit stay queued (in order) for the next call.
    fn take_batch(&self) -> Vec<InputEvent> {
        let mut queue = self
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut batch: Vec<InputEvent> = Vec::new();
        let mut size = INPUT_FRAME_HEADROOM;
        while batch.len() < MAX_INPUT_EVENTS_PER_BATCH {
            let Some(front) = queue.front() else {
                break;
            };
            let event_size = serde_json::to_vec(front)
                .map(|encoded| encoded.len() + 1) // comma between events
                .unwrap_or(usize::MAX);
            if size.saturating_add(event_size) > MAX_JSON_LEN {
                break;
            }
            let Some(event) = queue.pop_front() else {
                break;
            };
            size += event_size;
            batch.push(event);
        }
        // Defensive: a single validated event is always far below the frame
        // limit, but never leave events stuck at the queue head if that ever
        // changes — send one so the loop makes progress.
        if batch.is_empty() {
            if let Some(event) = queue.pop_front() {
                batch.push(event);
            }
        }
        batch
    }

    async fn notified(&self) {
        self.notify.notified().await;
    }
}

/// Friendly one-per-session Notice text for an injection failure: includes the
/// underlying error and how to grant control permission.
fn injection_failure_text(viewer: &str, error: &str) -> String {
    format!(
        "来自 {viewer} 的远程控制未能生效：{error}。请在共享端允许 Mira 控制此电脑（macOS：系统设置 → 隐私与安全性 → 辅助功能；Windows：确认未被安全软件拦截），然后重新发起观看；画面共享不受影响。"
    )
}

/// `NetCommand::SendInput`: validate and enqueue events for the *current* watch
/// session.  Ignored when nobody is watching (or before the peer accepted, so
/// no stale input can reach a new session).  Invalid events are dropped with a
/// single friendly Notice instead of being sent on the wire.
pub(crate) fn route_input(engine: &Engine, events: Vec<InputEvent>) {
    if events.is_empty() {
        return;
    }
    // Only sessions that are actually watching (peer accepted) own a queue.
    let queue = {
        let watch = engine.watch_lock();
        watch.input.clone()
    };
    let Some(queue) = queue else {
        return;
    };
    // Validate per wire batch (<=256 events) before queuing; larger local calls
    // are split into several wire batches by the watcher task.
    for chunk in events.chunks(MAX_INPUT_EVENTS_PER_BATCH) {
        if let Err(reason) = validate_input_events(chunk) {
            engine.notice(
                NoticeKind::Error,
                format!("未能发送远程控制操作：{reason}"),
            );
            return;
        }
    }
    queue.push_events(events);
}

/// Tear down the current share session: bump epoch (invalidating an in-flight
/// start and pending approvals), stop capture, signal all viewers, clear the
/// preview.  Emits `Viewers(0)` under the share lock when viewers were present
/// (so the count can never race a later insert).  Returns `(was_active,
/// old_viewer_count)` for the caller's `Stopped` emission.
fn teardown(engine: &Arc<Engine>) -> (bool, usize) {
    let (was_active, viewer_count, capture) = {
        let mut share = engine.share_lock();
        share.epoch = share.epoch.wrapping_add(1);
        let was_active = share.active;
        share.active = false;
        share.info = None;
        share.live.store(false, Ordering::Relaxed);
        share.live = Arc::new(AtomicBool::new(false));
        let viewers = std::mem::take(&mut share.viewers);
        let count = viewers.len();
        for (_, ctl) in viewers {
            let _ = ctl.stop.send(true);
        }
        if count > 0 {
            engine.emit(NetEvent::Share(ShareEvent::Viewers(0)));
        }
        (was_active, count, share.capture.take())
    };
    // Join the capture worker outside the lock so viewer cleanup and approval
    // handlers are never blocked while a frame is being finished.
    if let Some(capture) = capture {
        capture.stop();
    }
    engine.preview_tx.send_replace(None);
    (was_active, viewer_count)
}

/// `NetCommand::StopSharing`: stop capture, close viewer connections, clear
/// preview, emit `Stopped`, set our sharing flag false, broadcast immediately.
/// Idempotent and also safe while a `StartSharing` task is still starting.
pub(crate) fn stop_sharing(engine: &Arc<Engine>) {
    let _ = teardown(engine);
    engine.emit(NetEvent::Share(ShareEvent::Stopped));
    announce_change(engine);
}

fn is_epoch_current(engine: &Engine, epoch: u64) -> bool {
    engine.share_lock().epoch == epoch
}

/// Wait briefly for the first captured frame to learn its real dimensions
/// (only used when monitor metadata has no size).
async fn first_frame_dims(engine: &Engine) -> (u32, u32) {
    let mut rx = engine.preview_tx.subscribe();
    let current = rx.borrow_and_update().clone();
    if let Some(frame) = current {
        if frame.width > 0 && frame.height > 0 {
            return (frame.width, frame.height);
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
    loop {
        match tokio::time::timeout_at(deadline, rx.changed()).await {
            Ok(Ok(())) => {
                let frame = rx.borrow_and_update().clone();
                if let Some(frame) = frame {
                    if frame.width > 0 && frame.height > 0 {
                        return (frame.width, frame.height);
                    }
                }
            }
            _ => return (0, 0),
        }
    }
}

fn clean_media_message(message: &str) -> String {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        "未知错误".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `NetCommand::StartSharing`: start capture on a blocking thread, emit
/// `Started` on success or `Failed(friendly Chinese)` on error (leaving the
/// engine idle), set our advertised sharing flag and broadcast immediately.
///
/// A previous session is replaced (its viewers are closed; `Stopped` is emitted
/// when it was active).  Epoch checks make a late `StopSharing` win over an
/// in-flight start.
pub(crate) async fn start_sharing(
    engine: Arc<Engine>,
    monitor_index: usize,
    quality: Quality,
    fps: u32,
) {
    let fps = fps.clamp(1, 60);

    // Replace any existing share / in-flight start.
    let (was_active, _old_viewers) = teardown(&engine);
    if was_active {
        engine.emit(NetEvent::Share(ShareEvent::Stopped));
        announce_change(&engine);
    }

    let (epoch, live) = {
        let mut share = engine.share_lock();
        share.epoch = share.epoch.wrapping_add(1);
        let live = Arc::new(AtomicBool::new(true));
        share.live = live.clone();
        (share.epoch, live)
    };

    // `list_monitors` + `start_capture` probe the screen synchronously and may
    // take a while (permission checks, first frame), so run them off the async
    // workers.  The first frame is delivered on this thread; our callback only
    // publishes into the watch channel (waking viewers) when the session is
    // still live.
    let preview_for_cb = engine.preview_tx.clone();
    let live_for_cb = live.clone();
    let join = tokio::task::spawn_blocking(move || -> Result<(CaptureHandle, Option<MonitorInfo>), String> {
        let monitors = crate::media::list_monitors().unwrap_or_default();
        let monitor = monitors.iter().find(|m| m.index == monitor_index).cloned();
        if !monitors.is_empty() && monitor.is_none() {
            return Err("未找到所选显示器，可能已被断开，请刷新后重试".to_string());
        }
        let handle = crate::media::start_capture(
            monitor_index,
            quality,
            fps,
            move |frame: ScreenFrame| {
                if live_for_cb.load(Ordering::Relaxed) {
                    preview_for_cb.send_replace(Some(frame));
                }
            },
        )
        .map_err(|msg| format!("无法开始屏幕共享：{}", clean_media_message(&msg)))?;
        Ok((handle, monitor))
    })
    .await;

    let (handle, monitor) = match join {
        Ok(Ok(value)) => value,
        Ok(Err(message)) => {
            live.store(false, Ordering::Relaxed);
            if is_epoch_current(&engine, epoch) {
                engine.emit(NetEvent::Share(ShareEvent::Failed(message)));
            }
            return;
        }
        Err(err) => {
            live.store(false, Ordering::Relaxed);
            if is_epoch_current(&engine, epoch) {
                engine.emit(NetEvent::Share(ShareEvent::Failed(format!(
                    "无法开始屏幕共享：捕获线程异常（{err}）"
                ))));
            }
            return;
        }
    };

    let mut handle_opt = Some(handle);

    // Width/height: prefer monitor metadata; fall back to the first frame.
    let (width, height) = match &monitor {
        Some(m) if m.width > 0 && m.height > 0 => (m.width, m.height),
        _ => first_frame_dims(&engine).await,
    };
    let monitor_name = monitor
        .as_ref()
        .map(|m| m.name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("显示器 {}", monitor_index + 1));
    let info = ShareInfo {
        monitor_name,
        width,
        height,
        quality,
        fps,
        monitor_index,
    };

    // Commit only if this start is still the current epoch; otherwise a
    // StopSharing (or newer StartSharing) raced us and we discard the capture.
    let mut accepted = false;
    {
        let mut share = engine.share_lock();
        if share.epoch == epoch {
            share.capture = handle_opt.take();
            share.active = true;
            share.info = Some(info.clone());
            share.live = live.clone();
            accepted = true;
        }
    }
    if !accepted {
        live.store(false, Ordering::Relaxed);
        if let Some(handle) = handle_opt.take() {
            handle.stop();
        }
        return;
    }

    engine.emit(NetEvent::Share(ShareEvent::Started {
        monitor_name: info.monitor_name.clone(),
        width: info.width,
        height: info.height,
        quality: info.quality,
    }));
    announce_change(&engine);
}

// ---------------------------------------------------------------------------
// Sharing side: incoming `screen_watch` -> approval -> stream latest frames
// ---------------------------------------------------------------------------

async fn send_reject<W: AsyncWrite + Unpin>(stream: &mut W, reason: &str) {
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        write_message(
            stream,
            &Message::ScreenReject {
                reason: Some(reason.to_string()),
            },
        ),
    )
    .await;
}

/// Send one JPEG frame as a binary frame, bounded by a write timeout so a
/// stalled viewer cannot pin a task (or the watch channel) forever.
async fn send_frame<W: AsyncWrite + Unpin>(stream: &mut W, frame: &ScreenFrame) -> bool {
    matches!(
        tokio::time::timeout(FRAME_WRITE_TIMEOUT, write_binary(stream, &frame.jpeg)).await,
        Ok(Ok(()))
    )
}

/// Remove a viewer and emit the new count while holding the share lock (this
/// keeps `Viewers(n)` events consistent with the map even when `StopSharing`
/// clears the map concurrently).
fn cleanup_viewer(engine: &Engine, viewer_id: u64) {
    let mut share = engine.share_lock();
    if share.viewers.remove(&viewer_id).is_some() {
        let count = share.viewers.len();
        engine.emit(NetEvent::Share(ShareEvent::Viewers(count)));
    }
}

/// Entry point for an incoming `screen_watch` frame (connection's first frame).
/// Rejects immediately when not sharing / at capacity; otherwise asks the UI
/// (`IncomingViewRequest`, up to 60 s), then streams the latest captured frame
/// to the viewer until it disconnects, the share stops, or a write fails.
pub(crate) async fn handle_screen_watch(
    engine: Arc<Engine>,
    mut stream: TcpStream,
    remote: SocketAddr,
    from: super::protocol::FromInfo,
) {
    let _ = stream.set_nodelay(true);

    if !from.is_valid() {
        send_reject(&mut stream, "对方设备信息无效").await;
        return;
    }
    let peer = engine.peer_for_from(&from, remote);

    let (active, epoch, viewer_count) = {
        let share = engine.share_lock();
        (share.active, share.epoch, share.viewers.len())
    };
    if !active {
        send_reject(&mut stream, "对方当前没有开启屏幕共享").await;
        return;
    }
    if viewer_count >= MAX_VIEWERS {
        send_reject(
            &mut stream,
            &format!("观看人数已达上限（最多 {MAX_VIEWERS} 人）"),
        )
        .await;
        return;
    }

    // Ask the local user.  The request id is also unique across file/watch.
    let (request_id, rx) = engine.register_request();
    engine.emit(NetEvent::IncomingViewRequest {
        request_id,
        from: peer.clone(),
    });
    match engine.await_response(request_id, rx, APPROVAL_TIMEOUT).await {
        Some(true) => {}
        Some(false) => {
            send_reject(&mut stream, "对方已拒绝观看").await;
            return;
        }
        None => {
            send_reject(&mut stream, "对方未在限定时间内确认").await;
            engine.emit(NetEvent::Notice {
                kind: NoticeKind::Info,
                text: format!("来自 {} 的观看请求已超时，已自动拒绝", peer.name),
            });
            return;
        }
    }

    // Subscribe BEFORE registering the viewer so no frame published between
    // accept and the first loop iteration can be missed.
    let mut frames_rx = engine.preview_tx.subscribe();
    let (stop_tx, mut stop_rx) = watch::channel(false);

    let registered: Option<(u64, ShareInfo)> = {
        let mut share = engine.share_lock();
        // Re-check under the lock: the session may have stopped or been
        // restarted while the user was deciding.
        if share.active && share.epoch == epoch && share.viewers.len() < MAX_VIEWERS {
            share.next_viewer = share.next_viewer.wrapping_add(1);
            let viewer_id = share.next_viewer;
            share.viewers.insert(viewer_id, ViewerCtl { stop: stop_tx });
            let info = share.info.clone().unwrap_or(ShareInfo {
                monitor_name: String::new(),
                width: 0,
                height: 0,
                quality: Quality::Smooth,
                fps: 0,
                monitor_index: 0,
            });
            let count = share.viewers.len();
            engine.emit(NetEvent::Share(ShareEvent::Viewers(count)));
            Some((viewer_id, info))
        } else {
            None
        }
    };
    let Some((viewer_id, info)) = registered else {
        send_reject(&mut stream, "屏幕共享已结束或观看人数已满，请重试").await;
        return;
    };

    // Tell the watcher the stream parameters, then start with the latest frame
    // already available (if any) before waiting for changes.
    let accept = Message::ScreenAccept {
        width: info.width,
        height: info.height,
        fps: info.fps,
    };
    let accept_ok = matches!(
        tokio::time::timeout(Duration::from_secs(10), write_message(&mut stream, &accept)).await,
        Ok(Ok(()))
    );
    if !accept_ok {
        cleanup_viewer(&engine, viewer_id);
        return;
    }

    // Split the connection: the main loop keeps writing JPEG frames / control
    // messages, while a separate reader task receives `input` batches from the
    // viewer and applies them (via `InputInjector`) without blocking frame
    // sending.  JPEG sending is unaffected if the viewer only reads (sends no
    // input) or half-closes its write side (the reader sees EOF and simply
    // ends; the write half stays usable).
    let monitor_index = info.monitor_index;
    let (read_half, mut write_half) = stream.into_split();

    let initial = frames_rx.borrow_and_update().clone();
    if let Some(frame) = initial {
        if !frame.jpeg.is_empty() && !send_frame(&mut write_half, &frame).await {
            cleanup_viewer(&engine, viewer_id);
            return;
        }
    }

    // ---- viewer -> sharer remote-control reader (one task per viewer) ----
    let reader_engine = engine.clone();
    let reader_peer_name = peer.name.clone();
    let reader_stop_rx = stop_rx.clone();
    let reader = tokio::spawn(async move {
        let mut read_half = read_half;
        let mut stop_rx = reader_stop_rx;
        // Created lazily on the first *valid* input batch so a read-only viewer
        // never triggers permission checks or injector setup.
        let mut injector: Option<InputInjector> = None;
        let mut injector_unavailable = false;
        let mut injection_error_reported = false;
        let mut invalid_batch_reported = false;
        loop {
            let frame = tokio::select! {
                biased;
                _ = stop_rx.changed() => break,
                result = read_frame(&mut read_half) => match result {
                    Ok(frame) => frame,
                    // Viewer closed its write side / disconnected / broke the
                    // framing: this only ends the input reader.  Frame sending
                    // continues until the write side actually fails.
                    Err(_) => break,
                },
            };
            // Only JSON `input` messages are meaningful from a viewer; ignore
            // anything else (including stray binary frames) but keep reading.
            if frame.tag == TAG_BINARY {
                continue;
            }
            let events = match frame.message() {
                Ok(Message::Input { events }) => events,
                Ok(_) => continue,
                Err(err) => {
                    if !invalid_batch_reported {
                        invalid_batch_reported = true;
                        reader_engine.notice(
                            NoticeKind::Error,
                            format!(
                                "已忽略来自 {} 的无效远程控制数据：{}",
                                reader_peer_name, err
                            ),
                        );
                    }
                    continue;
                }
            };
            if let Err(reason) = validate_input_events(&events) {
                if !invalid_batch_reported {
                    invalid_batch_reported = true;
                    reader_engine.notice(
                        NoticeKind::Error,
                        format!(
                            "已忽略来自 {} 的无效远程控制数据：{}",
                            reader_peer_name, reason
                        ),
                    );
                }
                continue;
            }
            if events.is_empty() || injector_unavailable {
                continue;
            }
            if injector.is_none() {
                match InputInjector::new(monitor_index) {
                    Ok(new_injector) => injector = Some(new_injector),
                    Err(err) => {
                        // One friendly Notice per viewer session; keep streaming
                        // and skip further injection attempts for this viewer.
                        injector_unavailable = true;
                        if !injection_error_reported {
                            injection_error_reported = true;
                            reader_engine.notice(
                                NoticeKind::Error,
                                injection_failure_text(&reader_peer_name, &err),
                            );
                        }
                        continue;
                    }
                }
            }
            if let Some(injector) = injector.as_mut() {
                for event in &events {
                    if let Err(err) = injector.apply(event) {
                        // Report once per viewer session; keep the stream alive
                        // and keep trying (the error may be transient).
                        if !injection_error_reported {
                            injection_error_reported = true;
                            reader_engine.notice(
                                NoticeKind::Error,
                                injection_failure_text(&reader_peer_name, &err),
                            );
                        }
                    }
                }
            }
        }
    });

    // Coalescing: the watch channel only ever holds the latest frame, so a slow
    // viewer receives the newest image, never an unbounded backlog.
    loop {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => {
                // Share stopped / restarted / replaced: tell the watcher why
                // before closing (best effort, short timeout).
                let _ = tokio::time::timeout(
                    Duration::from_millis(600),
                    write_message(
                        &mut write_half,
                        &Message::ScreenStop { reason: Some("对方已停止屏幕共享".to_string()) },
                    ),
                )
                .await;
                break;
            }
            changed = frames_rx.changed() => {
                match changed {
                    Ok(()) => {
                        let frame = frames_rx.borrow_and_update().clone();
                        if let Some(frame) = frame {
                            if !frame.jpeg.is_empty() && !send_frame(&mut write_half, &frame).await {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }

    // Stop the input reader promptly even if the viewer is still connected
    // (e.g. we left the loop because a frame write failed), then release the
    // viewer slot.  Aborting a pending `read_frame` is safe: the half is dropped.
    reader.abort();
    let _ = reader.await;
    cleanup_viewer(&engine, viewer_id);
}

// ---------------------------------------------------------------------------
// Watching side: screen_watch -> ScreenAccept -> publish JPEG frames
// ---------------------------------------------------------------------------

/// Begin watching: emit `Started` and install the input queue for this session
/// atomically under the watch lock (so `SendInput` only starts forwarding once
/// the peer accepted, and a stop/replace cannot interleave).  Returns false
/// (emitting/installing nothing) when this task was superseded.
fn watch_emit_started(
    engine: &Engine,
    epoch: u64,
    event: WatchEvent,
    input: Arc<InputQueue>,
) -> bool {
    let mut watch = engine.watch_lock();
    if watch.epoch != epoch || !watch.active {
        return false;
    }
    watch.input = Some(input);
    engine.emit(NetEvent::Watch(event));
    true
}

/// Emit a terminal `WatchEvent` (Rejected/Failed/Ended), mark the session
/// inactive, drop the cancel handle and clear the remote frame — all under the
/// watch lock.  Returns false (emitting nothing) when this task was superseded
/// by `StopWatching` or a newer `Watch`.
fn watch_finish(engine: &Engine, epoch: u64, event: WatchEvent) -> bool {
    let mut watch = engine.watch_lock();
    if watch.epoch != epoch || !watch.active {
        return false;
    }
    watch.active = false;
    watch.cancel = None;
    watch.input = None;
    engine.remote_tx.send_replace(None);
    engine.emit(NetEvent::Watch(event));
    true
}

/// Publish a received frame into the remote watch channel (latest only) unless
/// the session is stale.  The lock makes this atomic with `StopWatching`'s
/// clear, so a late frame can never resurrect the image after a stop.
fn watch_publish(engine: &Engine, epoch: u64, frame: ScreenFrame) -> bool {
    let watch = engine.watch_lock();
    if watch.epoch != epoch || !watch.active {
        return false;
    }
    engine.remote_tx.send_replace(Some(frame));
    true
}

/// `NetCommand::Watch`: replace any previous watcher, clear the old remote
/// frame, and start a new watcher task.
pub(crate) fn start_watch(engine: Arc<Engine>, peer: Peer) {
    let (epoch, stop_rx) = {
        let mut watch = engine.watch_lock();
        watch.epoch = watch.epoch.wrapping_add(1);
        let epoch = watch.epoch;
        watch.active = true;
        watch.peer_name = peer.name.clone();
        if let Some(old) = watch.cancel.take() {
            let _ = old.send(true);
        }
        let (tx, rx) = watch::channel(false);
        watch.cancel = Some(tx);
        // Drop the previous session's input queue: queued events for the old
        // peer must never be forwarded to the new one.
        watch.input = None;
        engine.remote_tx.send_replace(None);
        (epoch, rx)
    };
    tokio::spawn(async move {
        run_watch(engine, peer, epoch, stop_rx).await;
    });
}

/// `NetCommand::StopWatching`: cancel the watcher (it exits silently), clear the
/// remote frame and emit `Ended { reason: None }`.  Emitted under the watch
/// lock so it cannot interleave with a terminal event from the task.
pub(crate) fn stop_watching(engine: &Arc<Engine>) {
    let mut watch = engine.watch_lock();
    watch.epoch = watch.epoch.wrapping_add(1);
    watch.active = false;
    if let Some(old) = watch.cancel.take() {
        let _ = old.send(true);
    }
    watch.input = None;
    let peer_name = watch.peer_name.clone();
    engine.remote_tx.send_replace(None);
    engine.emit(NetEvent::Watch(WatchEvent::Ended {
        peer_name,
        reason: None,
    }));
}

/// The watcher state machine.  Emits exactly one terminal `WatchEvent`
/// (Rejected / Failed / Ended) unless superseded or stopped via `StopWatching`
/// (in which case `StopWatching` already emitted `Ended` and this task is
/// silent).  A `Started` event is emitted as soon as the peer accepts.
async fn run_watch(
    engine: Arc<Engine>,
    peer: Peer,
    epoch: u64,
    mut stop_rx: watch::Receiver<bool>,
) {
    let peer_name = peer.name.clone();
    // Fresh bounded queue for this watch session only.  It stays detached from
    // the engine state until the peer accepts (`watch_emit_started`), so input
    // sent before/when not watching is never forwarded; a new Watch creates a
    // new queue and clears the old one, so stale input cannot reach a new peer.
    let input_queue = Arc::new(InputQueue::new());

    // ---- connect (15 s timeout), cancellable ----
    let connect_result = tokio::select! {
        biased;
        _ = stop_rx.changed() => return,
        result = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(peer.addr)) => result,
    };
    let mut stream = match connect_result {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            watch_finish(
                &engine,
                epoch,
                WatchEvent::Failed {
                    peer_name: peer_name.clone(),
                    message: format!("无法连接到对方设备：{}", friendly_io_error(&err)),
                },
            );
            return;
        }
        Err(_) => {
            watch_finish(
                &engine,
                epoch,
                WatchEvent::Failed {
                    peer_name: peer_name.clone(),
                    message: "连接对方设备超时，请确认对方在线且防火墙允许 Mira 通信".to_string(),
                },
            );
            return;
        }
    };
    let _ = stream.set_nodelay(true);

    // ---- send screen_watch ----
    let watch_request = Message::ScreenWatch {
        from: engine.from_info(),
    };
    let send_result = tokio::select! {
        biased;
        _ = stop_rx.changed() => return,
        result = tokio::time::timeout(HANDSHAKE_TIMEOUT, write_message(&mut stream, &watch_request)) => result,
    };
    match send_result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            watch_finish(
                &engine,
                epoch,
                WatchEvent::Failed {
                    peer_name: peer_name.clone(),
                    message: format!("发送观看请求失败：{}", friendly_frame_error(&err)),
                },
            );
            return;
        }
        Err(_) => {
            watch_finish(
                &engine,
                epoch,
                WatchEvent::Failed {
                    peer_name: peer_name.clone(),
                    message: "发送观看请求超时".to_string(),
                },
            );
            return;
        }
    }

    // ---- wait for screen_accept / screen_reject (peer may wait 60 s for user) ----
    let reply = tokio::select! {
        biased;
        _ = stop_rx.changed() => return,
        result = tokio::time::timeout(ACCEPT_WAIT_TIMEOUT, read_frame(&mut stream)) => result,
    };
    let frame = match reply {
        Ok(Ok(frame)) => frame,
        Ok(Err(err)) => {
            watch_finish(
                &engine,
                epoch,
                WatchEvent::Failed {
                    peer_name: peer_name.clone(),
                    message: format!("等待对方响应时连接中断：{}", friendly_frame_error(&err)),
                },
            );
            return;
        }
        Err(_) => {
            watch_finish(
                &engine,
                epoch,
                WatchEvent::Failed {
                    peer_name: peer_name.clone(),
                    message: "等待对方确认观看超时".to_string(),
                },
            );
            return;
        }
    };
    match frame.message() {
        Ok(Message::ScreenAccept {
            width: _,
            height: _,
            fps: _,
        }) => {
            let started = watch_emit_started(
                &engine,
                epoch,
                WatchEvent::Started {
                    peer_id: peer.id.clone(),
                    peer_name: peer_name.clone(),
                    addr: peer.addr,
                },
                input_queue.clone(),
            );
            if !started {
                return;
            }
        }
        Ok(Message::ScreenReject { reason }) => {
            watch_finish(
                &engine,
                epoch,
                WatchEvent::Rejected {
                    peer_name: peer_name.clone(),
                    message: reason.unwrap_or_else(|| "对方拒绝了观看请求".to_string()),
                },
            );
            return;
        }
        Ok(_) => {
            watch_finish(
                &engine,
                epoch,
                WatchEvent::Failed {
                    peer_name: peer_name.clone(),
                    message: "对方返回了意外的响应".to_string(),
                },
            );
            return;
        }
        Err(err) => {
            watch_finish(
                &engine,
                epoch,
                WatchEvent::Failed {
                    peer_name: peer_name.clone(),
                    message: format!("对方返回了无效的响应：{err}"),
                },
            );
            return;
        }
    }

    // ---- bidirectional loop: receive JPEG frames + forward queued input ----
    let mut seq: u64 = 0;
    loop {
        // Never forward queued input after a stop / supersede was requested.
        if *stop_rx.borrow() {
            return;
        }

        // 1. Forward queued remote-control input first.  The queue is bounded
        //    (oldest events dropped when full) and `take_batch` respects both
        //    the 256-event limit and the JSON frame limit, so a slow link can
        //    never build an unbounded backlog.
        let batch = input_queue.take_batch();
        if !batch.is_empty() {
            // Bind the message outside the select so the future borrows a
            // value that lives for the whole statement.
            let input_message = Message::Input { events: batch };
            let send_result = tokio::select! {
                biased;
                _ = stop_rx.changed() => return,
                result = tokio::time::timeout(
                    INPUT_SEND_TIMEOUT,
                    write_message(&mut stream, &input_message),
                ) => result,
            };
            match send_result {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    // A failed control write means the session is broken; end
                    // the watch gracefully (Ended, not Failed), clearing state.
                    watch_finish(
                        &engine,
                        epoch,
                        WatchEvent::Ended {
                            peer_name: peer_name.clone(),
                            reason: Some(format!(
                                "与对方的连接中断，无法发送远程控制操作：{}",
                                friendly_frame_error(&err)
                            )),
                        },
                    );
                    return;
                }
                Err(_) => {
                    watch_finish(
                        &engine,
                        epoch,
                        WatchEvent::Ended {
                            peer_name: peer_name.clone(),
                            reason: Some("发送远程控制操作超时，观看已结束".to_string()),
                        },
                    );
                    return;
                }
            }
            // Loop back: re-check stop and drain any input queued meanwhile
            // before reading frames.
            continue;
        }

        // 2. Wait for a screen frame, newly queued input, or a stop.  This wait
        //    is unbiased so continuous input cannot starve frames (and vice
        //    versa).  After any branch the loop top re-checks stop and drains
        //    queued input, so a Notify permit consumed by a non-chosen select
        //    branch can never strand events.
        let (kind, read_result) = tokio::select! {
            _ = stop_rx.changed() => (0u8, None),
            _ = input_queue.notified() => (1u8, None),
            result = tokio::time::timeout(WATCH_FRAME_TIMEOUT, read_frame(&mut stream)) => (2u8, Some(result)),
        };
        if kind != 2 {
            if kind == 1 {
                continue;
            }
            return;
        }
        let read_result = read_result.expect("frame branch carries a result");
        let frame = match read_result {
            Ok(Ok(frame)) => frame,
            Ok(Err(err)) => {
                let reason = match &err {
                    FrameError::Io(io)
                        if matches!(
                            io.kind(),
                            std::io::ErrorKind::UnexpectedEof
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::BrokenPipe
                        ) =>
                    {
                        None
                    }
                    FrameError::Io(io) => Some(format!(
                        "与对方的连接中断：{}",
                        friendly_io_error(io)
                    )),
                    FrameError::Protocol(msg) => Some(format!("画面数据无效：{msg}")),
                };
                watch_finish(
                    &engine,
                    epoch,
                    WatchEvent::Ended {
                        peer_name: peer_name.clone(),
                        reason,
                    },
                );
                return;
            }
            Err(_) => {
                watch_finish(
                    &engine,
                    epoch,
                    WatchEvent::Ended {
                        peer_name: peer_name.clone(),
                        reason: Some("长时间未收到对方画面".to_string()),
                    },
                );
                return;
            }
        };

        if frame.tag == TAG_BINARY {
            if frame.payload.is_empty() {
                continue;
            }
            seq = seq.wrapping_add(1);
            // Remote frames carry no dimensions: the UI codec infers them from
            // the JPEG bytes (width/height 0 by contract).
            let screen = ScreenFrame {
                seq,
                width: 0,
                height: 0,
                jpeg: frame.payload,
                captured_at: std::time::Instant::now(),
            };
            if !watch_publish(&engine, epoch, screen) {
                return;
            }
            continue;
        }

        match frame.message() {
            Ok(Message::ScreenStop { reason }) => {
                watch_finish(
                    &engine,
                    epoch,
                    WatchEvent::Ended {
                        peer_name: peer_name.clone(),
                        reason: Some(
                            reason.unwrap_or_else(|| "对方已停止屏幕共享".to_string()),
                        ),
                    },
                );
                return;
            }
            Ok(_) => {
                watch_finish(
                    &engine,
                    epoch,
                    WatchEvent::Ended {
                        peer_name: peer_name.clone(),
                        reason: Some("对方结束了屏幕共享".to_string()),
                    },
                );
                return;
            }
            Err(err) => {
                watch_finish(
                    &engine,
                    epoch,
                    WatchEvent::Ended {
                        peer_name: peer_name.clone(),
                        reason: Some(format!("画面数据无效：{err}")),
                    },
                );
                return;
            }
        }
    }
}
