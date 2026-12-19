//! UDP broadcast discovery and TCP `hello` based manual peers.
//!
//! Discovery: every 1.5 s a bare-JSON `Hello` is broadcast to
//! 255.255.255.255 and each IPv4 interface's subnet broadcast address on the
//! configured UDP port.  Receivers learn "source IP + advertised tcp_port" and
//! expire non-manual peers after 6 s of silence.  UDP is completely disabled
//! when `NetConfig::enable_discovery` is false.
//!
//! Manual peers: `AddPeer` performs a short TCP `hello` exchange, adds the peer
//! as persistent, and every 2 s (or immediately after a local name/sharing
//! change) the same exchange is repeated so manual peers stay usable when UDP
//! discovery is blocked.  Receiving a TCP `hello` teaches the server about the
//! caller too, so "add peer" is symmetric.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpStream, UdpSocket};

use crate::model::Peer;
use crate::net::peer::{parse_peer_addr, peer_from_hello};
use crate::net::protocol::{
    friendly_frame_error, friendly_io_error, read_frame, write_message, Hello, Message,
    DEFAULT_TCP_PORT,
};
use crate::net::{Engine, NoticeKind};

use super::engine::{
    CONNECT_TIMEOUT, DISCOVERY_INTERVAL, HANDSHAKE_TIMEOUT, MANUAL_REFRESH_INTERVAL,
    MANUAL_REFRESH_TIMEOUT,
};

/// Bind the UDP discovery socket on `port` (0 = ephemeral, used by tests).
///
/// Sets `SO_REUSEADDR` and, on Unix where available, `SO_REUSEPORT` so that
/// two Mira instances on one machine can both listen on 47890.  `SO_BROADCAST`
/// is enabled for sending the hello broadcasts.  The socket is returned in
/// non-blocking mode, ready for `tokio::net::UdpSocket::from_std`.
pub(crate) fn bind_udp_socket(port: u16) -> std::io::Result<std::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};

    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    // socket2 gates `set_reuse_port` behind its "all" feature (enabled in
    // Cargo.toml) and supports it on Unix-like targets only; Windows falls
    // back to SO_REUSEADDR above, which also permits multiple binds for UDP.
    #[cfg(all(
        unix,
        not(any(
            target_os = "solaris",
            target_os = "illumos",
            target_os = "cygwin",
            target_os = "nuttx",
            target_os = "wasi"
        ))
    ))]
    {
        socket.set_reuse_port(true)?;
    }
    socket.set_broadcast(true)?;
    let bind_addr: SocketAddr = SocketAddr::from(([0, 0, 0, 0], port));
    socket.bind(&bind_addr.into())?;
    socket.set_nonblocking(true)?;
    let std_sock: std::net::UdpSocket = socket.into();
    Ok(std_sock)
}

/// Broadcast destinations for hello packets: the limited broadcast address plus
/// every usable IPv4 interface's subnet broadcast address.
pub(crate) fn broadcast_targets(port: u16) -> Vec<SocketAddr> {
    let mut out = vec![SocketAddr::from(([255, 255, 255, 255], port))];
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            let if_addrs::IfAddr::V4(v4) = iface.addr else {
                continue;
            };
            // Skip loopback, unassigned, and point-to-point /31 /32 addresses
            // whose "broadcast" is the peer itself.
            if v4.is_loopback() || v4.ip.is_unspecified() || v4.prefixlen >= 31 {
                continue;
            }
            let bcast = v4.broadcast.unwrap_or_else(|| {
                let ip = u32::from(v4.ip);
                let mask = u32::from(v4.netmask);
                Ipv4Addr::from(ip | !mask)
            });
            if bcast.is_unspecified()
                || bcast.is_loopback()
                || bcast.is_multicast()
                || bcast == v4.ip
            {
                continue;
            }
            out.push(SocketAddr::from((bcast, port)));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Send one discovery hello now (no-op when discovery is disabled).
pub(crate) async fn broadcast_now(engine: &Engine) {
    let Some(sock) = engine.udp_socket.as_ref() else {
        return;
    };
    let hello = engine.hello();
    let Ok(payload) = serde_json::to_vec(&hello) else {
        return;
    };
    for target in broadcast_targets(engine.udp_port) {
        // A missing route on one interface must not stop the others.
        let _ = sock.send_to(&payload, target).await;
    }
}

/// Fire-and-forget broadcast for command handlers (sharing / name changes).
pub(crate) fn trigger_broadcast(engine: &Arc<Engine>) {
    if engine.udp_socket.is_none() {
        return;
    }
    let engine = engine.clone();
    tokio::spawn(async move {
        broadcast_now(&engine).await;
    });
}

/// Process one received UDP datagram.  Invalid JSON / other apps / our own
/// broadcast / foreign magic are silently ignored.
fn handle_udp_packet(engine: &Engine, data: &[u8], src: SocketAddr) {
    if data.is_empty() || data.len() > 64 * 1024 {
        return;
    }
    let Ok(hello) = serde_json::from_slice::<Hello>(data) else {
        return;
    };
    if !hello.is_valid() || hello.device_id == engine.device_id {
        return;
    }
    let addr = SocketAddr::new(src.ip(), hello.tcp_port);
    let peer = peer_from_hello(&hello, hello.tcp_port, addr, src);
    let changed = engine.peers_lock().upsert_discovered(peer);
    engine.emit_peers_if_changed(changed);
}

/// Broadcast loop + receive loop on the shared UDP socket.
pub(crate) async fn discovery_loop(engine: Arc<Engine>, sock: Arc<UdpSocket>) {
    let mut tick = tokio::time::interval(DISCOVERY_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut buf = vec![0u8; 65535];
    loop {
        tokio::select! {
            _ = tick.tick() => {
                broadcast_now(&engine).await;
            }
            received = sock.recv_from(&mut buf) => {
                match received {
                    Ok((len, src)) => handle_udp_packet(&engine, &buf[..len], src),
                    Err(_) => {
                        // Transient error (e.g. ICMP port unreachable surfaced on
                        // some platforms): pause briefly instead of spinning.
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }
        }
    }
}

/// One `hello` exchange over a fresh TCP connection.  Returns the peer as
/// described by its reply.  Errors are concise Chinese text.
async fn hello_exchange(engine: &Engine, target: SocketAddr) -> Result<Peer, String> {
    let mut stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target))
        .await
        .map_err(|_| "连接超时".to_string())?
        .map_err(|err| friendly_io_error(&err))?;
    let _ = stream.set_nodelay(true);

    write_message(&mut stream, &Message::Hello(engine.hello()))
        .await
        .map_err(|err| format!("发送握手失败：{}", friendly_frame_error(&err)))?;

    let frame = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut stream))
        .await
        .map_err(|_| "等待对方握手响应超时".to_string())?
        .map_err(|err| format!("读取握手响应失败：{}", friendly_frame_error(&err)))?;

    let hello = match frame.message() {
        Ok(Message::Hello(hello)) => hello,
        Ok(_) => return Err("对方返回了意外的响应".to_string()),
        Err(err) => return Err(format!("无法解析对方响应：{err}")),
    };
    if !hello.is_valid() {
        return Err("对方返回了无效的握手信息".to_string());
    }
    let port = if hello.tcp_port != 0 {
        hello.tcp_port
    } else {
        target.port()
    };
    let addr = SocketAddr::new(target.ip(), port);
    Ok(peer_from_hello(&hello, port, addr, target))
}

/// Refresh one manual peer in the background (silent on failure — persistent
/// manual peers are kept and retried next cycle).
async fn refresh_one(engine: Arc<Engine>, addr: SocketAddr) {
    let result = tokio::time::timeout(MANUAL_REFRESH_TIMEOUT, hello_exchange(&engine, addr)).await;
    let Ok(Ok(peer)) = result else {
        return;
    };
    if peer.id == engine.device_id {
        return;
    }
    let changed = engine.peers_lock().upsert_manual(peer);
    engine.emit_peers_if_changed(changed);
}

/// Refresh every manual peer now (spawns one short-lived task per peer so a
/// single unreachable peer cannot delay the others).
pub(crate) async fn refresh_manual_peers_now(engine: &Arc<Engine>) {
    let targets = engine.peers_lock().manual_peers();
    for peer in targets {
        let engine = engine.clone();
        tokio::spawn(async move {
            refresh_one(engine, peer.addr).await;
        });
    }
}

/// Loop that keeps manual peers fresh: every 2 s or immediately after
/// `refresh_notify` is signalled (StartSharing / StopSharing / UpdateName /
/// manual peer added).
pub(crate) async fn manual_refresh_loop(engine: Arc<Engine>) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(MANUAL_REFRESH_INTERVAL) => {}
            _ = engine.refresh_notify.notified() => {}
        }
        refresh_manual_peers_now(&engine).await;
    }
}

/// `NetCommand::AddPeer` handler: parse, connect, exchange hello, add as a
/// persistent manual peer and emit `Peers`.  Failures produce a concise
/// Chinese `Notice { Error }`.
pub(crate) async fn add_peer(engine: Arc<Engine>, raw: String) {
    let Some(addr) = parse_peer_addr(&raw, DEFAULT_TCP_PORT) else {
        engine.notice(
            NoticeKind::Error,
            format!(
                "无法识别的设备地址“{}”。请输入 IP 或 IP:端口，例如 192.168.1.20:47890",
                raw.trim()
            ),
        );
        return;
    };

    // Outer guard on top of the per-step timeouts (connect 15 s + hello 15 s).
    let result = tokio::time::timeout(CONNECT_TIMEOUT + HANDSHAKE_TIMEOUT, hello_exchange(&engine, addr))
        .await;
    match result {
        Ok(Ok(peer)) => {
            if peer.id == engine.device_id {
                engine.notice(NoticeKind::Error, "不能添加本机设备：该地址就是当前设备。");
                return;
            }
            let changed = engine.peers_lock().upsert_manual(peer);
            let _ = changed;
            // Always emit on a successful explicit AddPeer so the UI can rely
            // on a Peers event as confirmation (also covers "already known").
            engine.emit_peers();
        }
        Ok(Err(message)) => {
            engine.notice(
                NoticeKind::Error,
                format!("无法连接到设备 {addr}：{message}"),
            );
        }
        Err(_) => {
            engine.notice(
                NoticeKind::Error,
                format!("无法连接到设备 {addr}：连接或握手超时"),
            );
        }
    }
}
