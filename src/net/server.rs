//! TCP accept loop and incoming connection dispatch.
//!
//! Every connection starts with one JSON frame from the client:
//! * `hello`        -> manual-peer handshake (server replies `hello` and adds
//!                    the caller as a persistent manual peer)
//! * `file_offer`   -> incoming file batch (approval + streaming handled in `files`)
//! * `screen_watch` -> incoming viewer request (approval + streaming in `screen`)
//!
//! The accept loop never blocks on a transfer: each connection runs in its own
//! task and long-running work only occupies that task.  A handshake timeout
//! closes silent connections, and a semaphore caps concurrency.

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::OwnedSemaphorePermit;

use crate::model::Peer;
use crate::net::peer::peer_from_hello;
use crate::net::protocol::{read_frame, write_message, Hello, Message};
use crate::net::{files, screen, Engine};

use super::engine::HANDSHAKE_TIMEOUT;

/// Accept incoming connections forever.  Each connection is dispatched to its
/// own task; transient accept errors back off briefly instead of spinning.
pub(crate) async fn accept_loop(engine: Arc<Engine>, listener: TcpListener) {
    loop {
        match listener.accept().await {
            Ok((stream, remote)) => {
                let Ok(permit) = engine.conn_sem.clone().try_acquire_owned() else {
                    // At capacity: drop the connection instead of queueing an
                    // unbounded backlog.  Existing transfers keep working.
                    drop(stream);
                    continue;
                };
                let engine = engine.clone();
                tokio::spawn(async move {
                    let _permit: OwnedSemaphorePermit = permit;
                    handle_connection(engine, stream, remote).await;
                });
            }
            Err(err) => {
                // EMFILE / ENFILE / ECONNABORTED etc.  Do not spin: a short
                // pause lets file descriptors or the accept queue recover.
                let _ = err;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }
}

/// Read the first frame within the handshake timeout and dispatch by message
/// type.  Anything malformed, unknown or late simply closes this connection;
/// other connections and manual/direct peers are unaffected.
async fn handle_connection(engine: Arc<Engine>, mut stream: TcpStream, remote: SocketAddr) {
    let _ = stream.set_nodelay(true);

    let first = match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut stream)).await {
        Ok(Ok(frame)) => frame,
        // Timeout or framing/IO error: close quietly.  `read_frame` rejects
        // bad tags/lengths before allocating, so an attacker cannot make us
        // allocate huge buffers here.
        Ok(Err(_)) | Err(_) => return,
    };
    // The first frame must be JSON; hello/file_offer/screen_watch are all JSON.
    let Ok(message) = first.message() else {
        return;
    };

    match message {
        Message::Hello(hello) => handle_tcp_hello(engine, stream, remote, hello).await,
        Message::FileOffer {
            from,
            files: file_list,
            total_bytes,
        } => {
            files::handle_file_offer(engine, stream, remote, from, file_list, total_bytes).await;
        }
        Message::ScreenWatch { from } => {
            screen::handle_screen_watch(engine, stream, remote, from).await;
        }
        // Unexpected first message (accepts, chunks, unknown types) -> close.
        _ => {}
    }
}

/// TCP `hello`: reply with our own identity, then remember the caller as a
/// persistent manual peer.  The client's source IP plus its advertised TCP
/// port is the address we will reconnect to; this is what makes `AddPeer`
/// symmetric ("tell the server about us so it adds us back").
async fn handle_tcp_hello(
    engine: Arc<Engine>,
    mut stream: TcpStream,
    remote: SocketAddr,
    hello: Hello,
) {
    if !hello.is_valid() {
        return;
    }
    if write_message(&mut stream, &Message::Hello(engine.hello()))
        .await
        .is_err()
    {
        return;
    }

    // A client that claims our own device id is not a new peer (e.g. a
    // self-connect through a manually typed local address).
    if hello.device_id == engine.device_id {
        return;
    }

    let port = if hello.tcp_port != 0 {
        hello.tcp_port
    } else {
        remote.port()
    };
    let addr = SocketAddr::new(remote.ip(), port);
    let peer: Peer = peer_from_hello(&hello, port, addr, remote);
    let changed = engine.peers_lock().upsert_manual(peer);
    engine.emit_peers_if_changed(changed);
}
