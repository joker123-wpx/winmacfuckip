//! Mira wire protocol: length-prefixed frames and the JSON message types
//! exchanged over TCP (and the hello payload broadcast over UDP).
//!
//! Every TCP frame is `[tag: u8][len: u32 big-endian][payload]`.
//! * tag `0` = JSON (<= 1 MiB)
//! * tag `1` = raw binary, used for file chunks and JPEG screen frames (<= 16 MiB)
//!
//! The JSON messages are internally tagged with `"type"`.  This module is
//! public because the integration tests use it as a raw protocol client, but
//! the application should use [`crate::net::NetHandle`] instead.

use std::fmt;
use std::io;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::input::InputEvent;
use crate::model::{FileMeta, Platform};

pub const PROTOCOL_MAGIC: &str = "mira";
pub const PROTOCOL_VERSION: u32 = 1;

/// Default TCP and UDP port used for manual connections and discovery.
pub const DEFAULT_TCP_PORT: u16 = 47890;
pub const DEFAULT_UDP_PORT: u16 = 47890;

pub const TAG_JSON: u8 = 0;
pub const TAG_BINARY: u8 = 1;

/// Maximum size of a JSON frame payload (1 MiB).
pub const MAX_JSON_LEN: usize = 1024 * 1024;
/// Maximum size of a binary frame payload (16 MiB).
pub const MAX_BINARY_LEN: usize = 16 * 1024 * 1024;
/// File payload chunk size streamed over binary frames (256 KiB).
pub const FILE_CHUNK_SIZE: usize = 256 * 1024;

/// Upper bound on files in a single offer.
pub const MAX_FILES_PER_BATCH: usize = 2000;
/// Upper bound on the summed size of a single offered batch (1 TiB).
pub const MAX_TOTAL_BYTES: u64 = 1 << 40;

/// Maximum remote-control input events in one `input` JSON message.
pub const MAX_INPUT_EVENTS_PER_BATCH: usize = 256;
/// Maximum characters of literal text in one `InputEvent::Text` event.
pub const MAX_INPUT_TEXT_CHARS: usize = 4096;

/// Framing / protocol error.
#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    Protocol(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Io(err) => write!(f, "{err}"),
            FrameError::Protocol(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FrameError::Io(err) => Some(err),
            FrameError::Protocol(_) => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(err: io::Error) -> Self {
        FrameError::Io(err)
    }
}

fn is_eof(err: &FrameError) -> bool {
    match err {
        FrameError::Io(io) => matches!(
            io.kind(),
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
        ),
        FrameError::Protocol(_) => false,
    }
}

impl FrameError {
    /// True when the error simply means "the other side went away / closed".
    pub fn is_eof(&self) -> bool {
        is_eof(self)
    }
}

/// Friendly Chinese text for an I/O error (never leaks raw panic-y details
/// without context).  Used by the transfer / watch / discovery paths.
pub fn friendly_io_error(err: &io::Error) -> String {
    match err.kind() {
        io::ErrorKind::ConnectionRefused => "对方设备未响应（连接被拒绝）".to_string(),
        io::ErrorKind::TimedOut => "连接超时".to_string(),
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted => {
            "连接被对方中断".to_string()
        }
        io::ErrorKind::BrokenPipe => "连接已断开".to_string(),
        io::ErrorKind::UnexpectedEof => "连接已断开".to_string(),
        io::ErrorKind::AddrNotAvailable => "网络地址不可用".to_string(),
        io::ErrorKind::PermissionDenied => "没有访问权限（可能被防火墙拦截）".to_string(),
        io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => {
            "无法访问对方网络".to_string()
        }
        io::ErrorKind::Interrupted => "操作被中断".to_string(),
        io::ErrorKind::StorageFull => "磁盘空间不足".to_string(),
        _ => format!("网络或文件错误（{err}）"),
    }
}

/// Friendly Chinese text for a framing error.
pub fn friendly_frame_error(err: &FrameError) -> String {
    match err {
        FrameError::Io(io) => friendly_io_error(io),
        FrameError::Protocol(msg) => msg.clone(),
    }
}

/// Hello payload.  Used both as the UDP discovery broadcast body (bare JSON
/// object) and as the `hello` TCP message for manual connections.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hello {
    #[serde(default)]
    pub magic: String,
    #[serde(default)]
    pub version: u32,
    pub device_id: String,
    #[serde(default)]
    pub name: String,
    pub platform: Platform,
    pub tcp_port: u16,
    #[serde(default)]
    pub udp_port: u16,
    #[serde(default)]
    pub sharing: bool,
}

impl Hello {
    /// Validate untrusted hello input.
    pub fn is_valid(&self) -> bool {
        self.magic == PROTOCOL_MAGIC
            && self.version == PROTOCOL_VERSION
            && !self.device_id.trim().is_empty()
            && self.device_id.len() <= 128
            && self.tcp_port != 0
    }
}

/// Sender identity carried by `file_offer` / `screen_watch`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FromInfo {
    pub device_id: String,
    pub name: String,
    pub platform: Platform,
    pub tcp_port: u16,
}

impl FromInfo {
    pub fn is_valid(&self) -> bool {
        !self.device_id.trim().is_empty() && self.device_id.len() <= 128
    }
}

/// All TCP JSON messages.  Unknown `type` values deserialize to `Unknown` so
/// that a newer peer does not crash an older one; handlers ignore/close on it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Hello(Hello),
    FileOffer {
        from: FromInfo,
        files: Vec<FileMeta>,
        total_bytes: u64,
    },
    FileAccept,
    FileReject {
        #[serde(default)]
        reason: Option<String>,
    },
    FileBegin {
        index: usize,
    },
    FileEnd {
        index: usize,
    },
    BatchEnd,
    BatchDone,
    ScreenWatch {
        from: FromInfo,
    },
    ScreenAccept {
        width: u32,
        height: u32,
        fps: u32,
    },
    ScreenReject {
        #[serde(default)]
        reason: Option<String>,
    },
    ScreenStop {
        #[serde(default)]
        reason: Option<String>,
    },
    /// Remote-control events from the viewer to the sharer, sent while a
    /// `ScreenWatch` session is active.  At most
    /// [`MAX_INPUT_EVENTS_PER_BATCH`] events per message; the whole message is
    /// still a JSON frame (<= [`MAX_JSON_LEN`]).
    Input {
        events: Vec<InputEvent>,
    },
    #[serde(other)]
    Unknown,
}

/// Validate a batch of remote-control events against the wire limits.
///
/// * at most [`MAX_INPUT_EVENTS_PER_BATCH`] events per message;
/// * pointer/scroll coordinates and scroll deltas must be finite (NaN/inf are
///   rejected; there is no meaningful value for them to inject);
/// * `Text` must be at most [`MAX_INPUT_TEXT_CHARS`] characters.
///
/// The total JSON payload limit is enforced by the framing layer
/// ([`MAX_JSON_LEN`]) before any message is parsed; callers that build a
/// message locally should also make sure the encoded frame fits (the viewer
/// chunks its queue accordingly).  Errors are concise Chinese text suitable
/// for a Notice.
pub fn validate_input_events(events: &[InputEvent]) -> Result<(), String> {
    if events.len() > MAX_INPUT_EVENTS_PER_BATCH {
        return Err(format!(
            "单次最多发送 {MAX_INPUT_EVENTS_PER_BATCH} 个远程控制事件（收到 {} 个）",
            events.len()
        ));
    }
    for event in events {
        let coords: &[(&str, f32)] = match event {
            InputEvent::PointerMove { x, y } => &[("x", *x), ("y", *y)],
            InputEvent::PointerButton { x, y, .. } => &[("x", *x), ("y", *y)],
            InputEvent::Scroll { x, y, dx, dy } => &[("x", *x), ("y", *y), ("dx", *dx), ("dy", *dy)],
            InputEvent::KeyTap { .. } => &[],
            InputEvent::Text { text } => {
                if text.chars().count() > MAX_INPUT_TEXT_CHARS {
                    return Err(format!(
                        "单条文本超过 {MAX_INPUT_TEXT_CHARS} 个字符的上限（收到 {} 个字符）",
                        text.chars().count()
                    ));
                }
                &[]
            }
        };
        for (name, value) in coords {
            if !value.is_finite() {
                return Err(format!("远程控制坐标 {name} 不是有限数值，已拒绝"));
            }
        }
    }
    Ok(())
}

/// A single decoded frame.  `payload` is the raw bytes of the frame body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub tag: u8,
    pub payload: Vec<u8>,
}

impl Frame {
    /// Decode a JSON frame as a typed [`Message`].  Binary frames are rejected
    /// (callers must inspect `tag` first).
    pub fn message(&self) -> Result<Message, FrameError> {
        if self.tag != TAG_JSON {
            return Err(FrameError::Protocol("预期 JSON 消息，但收到二进制帧".into()));
        }
        serde_json::from_slice::<Message>(&self.payload)
            .map_err(|err| FrameError::Protocol(format!("无法解析 JSON 消息：{err}")))
    }

    /// Decode a JSON frame into an arbitrary serde value.
    pub fn json(&self) -> Result<serde_json::Value, FrameError> {
        if self.tag != TAG_JSON {
            return Err(FrameError::Protocol("预期 JSON 帧，但收到其他类型的帧".into()));
        }
        serde_json::from_slice(&self.payload)
            .map_err(|err| FrameError::Protocol(format!("无法解析 JSON：{err}")))
    }

    /// View a binary frame as bytes.
    pub fn binary(&self) -> Result<&[u8], FrameError> {
        if self.tag != TAG_BINARY {
            return Err(FrameError::Protocol("预期二进制帧，但收到 JSON 帧".into()));
        }
        Ok(&self.payload)
    }
}

fn validate_len(tag: u8, len: usize) -> Result<(), FrameError> {
    match tag {
        TAG_JSON => {
            if len == 0 {
                return Err(FrameError::Protocol("JSON 帧长度不能为 0".into()));
            }
            if len > MAX_JSON_LEN {
                return Err(FrameError::Protocol(format!(
                    "JSON 帧长度 {len} 超过上限 {MAX_JSON_LEN} 字节，已拒绝"
                )));
            }
        }
        TAG_BINARY => {
            if len > MAX_BINARY_LEN {
                return Err(FrameError::Protocol(format!(
                    "二进制帧长度 {len} 超过上限 {MAX_BINARY_LEN} 字节，已拒绝"
                )));
            }
        }
        other => {
            return Err(FrameError::Protocol(format!("未知的帧类型 {other}，已拒绝")));
        }
    }
    Ok(())
}

/// Serialize a value to JSON bytes, enforcing the JSON frame size limit.
pub fn encode_json<T: Serialize>(value: &T) -> Result<Vec<u8>, FrameError> {
    let payload = serde_json::to_vec(value)
        .map_err(|err| FrameError::Protocol(format!("无法序列化消息：{err}")))?;
    if payload.len() > MAX_JSON_LEN {
        return Err(FrameError::Protocol(format!(
            "消息过大（{} 字节，超过上限 {MAX_JSON_LEN} 字节）",
            payload.len()
        )));
    }
    Ok(payload)
}

/// Write one frame (`tag` + big-endian u32 length + payload).
pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    tag: u8,
    payload: &[u8],
) -> Result<(), FrameError> {
    validate_len(tag, payload.len())?;
    let len = u32::try_from(payload.len())
        .map_err(|_| FrameError::Protocol("帧长度超出 u32 范围".into()))?;
    let mut header = [0u8; 5];
    header[0] = tag;
    header[1..].copy_from_slice(&len.to_be_bytes());
    writer.write_all(&header).await?;
    writer.write_all(payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Write a binary frame.
pub async fn write_binary<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> Result<(), FrameError> {
    write_frame(writer, TAG_BINARY, payload).await
}

/// Serialize and write a JSON [`Message`].
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Message,
) -> Result<(), FrameError> {
    let payload = encode_json(message)?;
    write_frame(writer, TAG_JSON, &payload).await
}

/// Write a bare JSON value as a JSON frame (used by the UDP hello broadcast
/// test helper / raw clients; TCP handlers use [`write_message`]).
pub async fn write_json_value<W: AsyncWrite + Unpin>(
    writer: &mut W,
    value: &serde_json::Value,
) -> Result<(), FrameError> {
    let payload = encode_json(value)?;
    write_frame(writer, TAG_JSON, &payload).await
}

/// Read one frame, enforcing the tag and length limits *before* allocating the
/// payload buffer so a malicious length cannot exhaust memory.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Frame, FrameError> {
    let mut header = [0u8; 5];
    reader.read_exact(&mut header).await?;
    let tag = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    validate_len(tag, len)?;
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok(Frame { tag, payload })
}

/// Read a frame and decode it as a [`Message`] (JSON frames only).
pub async fn read_message<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Message, FrameError> {
    let frame = read_frame(reader).await?;
    frame.message()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{KeyCode, Modifiers, MouseButton};

    #[test]
    fn hello_validation_requires_magic_and_version() {
        let mut hello = Hello {
            magic: PROTOCOL_MAGIC.into(),
            version: PROTOCOL_VERSION,
            device_id: "abc".into(),
            name: "A".into(),
            platform: Platform::Other,
            tcp_port: 1234,
            udp_port: 0,
            sharing: false,
        };
        assert!(hello.is_valid());
        hello.magic = "other".into();
        assert!(!hello.is_valid());
        hello.magic = PROTOCOL_MAGIC.into();
        hello.version = 999;
        assert!(!hello.is_valid());
        hello.version = PROTOCOL_VERSION;
        hello.tcp_port = 0;
        assert!(!hello.is_valid());
        hello.tcp_port = 1;
        hello.device_id = "  ".into();
        assert!(!hello.is_valid());
    }

    #[tokio::test]
    async fn message_roundtrip_in_memory() {
        let (mut a, mut b) = tokio::io::duplex(128 * 1024);
        let msg = Message::FileOffer {
            from: FromInfo {
                device_id: "dev".into(),
                name: "我的 Mac".into(),
                platform: Platform::Macos,
                tcp_port: 47890,
            },
            files: vec![FileMeta {
                name: "a.txt".into(),
                rel_path: "docs/a.txt".into(),
                size: 5,
            }],
            total_bytes: 5,
        };
        let writer = tokio::spawn(async move {
            write_message(&mut a, &msg).await.unwrap();
            write_binary(&mut a, b"hello").await.unwrap();
        });
        let frame = read_frame(&mut b).await.unwrap();
        assert_eq!(frame.tag, TAG_JSON);
        match frame.message().unwrap() {
            Message::FileOffer { total_bytes, files, .. } => {
                assert_eq!(total_bytes, 5);
                assert_eq!(files[0].rel_path, "docs/a.txt");
            }
            other => panic!("unexpected message: {other:?}"),
        }
        let frame = read_frame(&mut b).await.unwrap();
        assert_eq!(frame.tag, TAG_BINARY);
        assert_eq!(frame.binary().unwrap(), b"hello");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_bad_lengths_and_tags_before_allocating() {
        // Binary length 16 MiB + 1.
        let mut data = vec![TAG_BINARY];
        data.extend_from_slice(&((MAX_BINARY_LEN as u32) + 1).to_be_bytes());
        let mut cur = std::io::Cursor::new(data);
        let err = read_frame(&mut cur).await.unwrap_err();
        assert!(matches!(err, FrameError::Protocol(_)));
        assert!(err.to_string().contains("超过上限"));

        // JSON length 1 MiB + 1.
        let mut data = vec![TAG_JSON];
        data.extend_from_slice(&((MAX_JSON_LEN as u32) + 1).to_be_bytes());
        let mut cur = std::io::Cursor::new(data);
        assert!(matches!(read_frame(&mut cur).await.unwrap_err(), FrameError::Protocol(_)));

        // Unknown frame tag.
        let mut cur = std::io::Cursor::new(vec![7u8, 0, 0, 0, 0]);
        assert!(matches!(read_frame(&mut cur).await.unwrap_err(), FrameError::Protocol(_)));

        // Empty JSON frame.
        let mut cur = std::io::Cursor::new(vec![TAG_JSON, 0, 0, 0, 0]);
        assert!(matches!(read_frame(&mut cur).await.unwrap_err(), FrameError::Protocol(_)));

        // Oversized payload is refused on the write side too.
        let big = vec![0u8; MAX_BINARY_LEN + 1];
        let mut sink = Vec::new();
        assert!(matches!(
            write_binary(&mut sink, &big).await.unwrap_err(),
            FrameError::Protocol(_)
        ));
    }

    #[tokio::test]
    async fn eof_is_an_io_error() {
        let mut cur = std::io::Cursor::new(Vec::<u8>::new());
        let err = read_frame(&mut cur).await.unwrap_err();
        assert!(matches!(err, FrameError::Io(_)));
        assert!(err.is_eof());
    }

    fn sample_input_events() -> Vec<InputEvent> {
        vec![
            InputEvent::PointerMove { x: 0.25, y: 0.75 },
            InputEvent::PointerButton {
                x: 5.0,
                y: 0.5,
                button: MouseButton::Left,
                pressed: true,
                modifiers: Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
            },
            InputEvent::PointerButton {
                x: 0.5,
                y: 0.5,
                button: MouseButton::Right,
                pressed: false,
                modifiers: Modifiers::default(),
            },
            InputEvent::Scroll {
                x: 0.5,
                y: 0.5,
                dx: 0.0,
                dy: -2.5,
            },
            InputEvent::KeyTap {
                key: KeyCode::A,
                modifiers: Modifiers {
                    primary: true,
                    ..Modifiers::default()
                },
            },
            InputEvent::Text {
                text: "你好，Mira!".to_string(),
            },
        ]
    }

    #[test]
    fn input_message_json_roundtrip_and_shape() {
        assert!(validate_input_events(&sample_input_events()).is_ok());
        assert!(validate_input_events(&[]).is_ok());

        let message = Message::Input {
            events: sample_input_events(),
        };
        let json = serde_json::to_value(&message).unwrap();
        assert_eq!(json["type"], "input");
        assert_eq!(json["events"].as_array().unwrap().len(), 6);
        assert_eq!(json["events"][0]["type"], "pointer_move");
        assert_eq!(json["events"][5]["type"], "text");
        assert_eq!(json["events"][1]["button"], "left");
        assert_eq!(json["events"][4]["key"], "a");

        let bytes = encode_json(&message).unwrap();
        let decoded: Message = serde_json::from_slice(&bytes).unwrap();
        match decoded {
            Message::Input { events } => assert_eq!(events, sample_input_events()),
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[test]
    fn input_validation_rejects_bad_batches() {
        // Too many events: 256 is the limit, 257 is rejected.
        let over_limit = vec![InputEvent::PointerMove { x: 0.25, y: 0.5 }; MAX_INPUT_EVENTS_PER_BATCH + 1];
        let result = validate_input_events(&over_limit);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("最多发送"));
        let empty = vec![InputEvent::PointerMove { x: 0.25, y: 0.5 }; MAX_INPUT_EVENTS_PER_BATCH];
        assert!(validate_input_events(&empty).is_ok());

        // Non-finite coordinates / deltas.
        for bad in [
            InputEvent::PointerMove { x: f32::NAN, y: 0.5 },
            InputEvent::PointerMove { x: 0.5, y: f32::INFINITY },
            InputEvent::PointerButton {
                x: f32::NEG_INFINITY,
                y: 0.5,
                button: MouseButton::Middle,
                pressed: true,
                modifiers: Modifiers::default(),
            },
            InputEvent::Scroll {
                x: 0.5,
                y: 0.5,
                dx: 0.0,
                dy: f32::NAN,
            },
            InputEvent::Scroll {
                x: 0.5,
                y: 0.5,
                dx: f32::INFINITY,
                dy: 0.0,
            },
        ] {
            let result = validate_input_events(&[bad]);
            assert!(result.is_err(), "non-finite coordinates must be rejected");
            assert!(result.unwrap_err().contains("有限数值"));
        }

        // Text length limit is in characters, not bytes.
        let at_limit = InputEvent::Text {
            text: "字".repeat(MAX_INPUT_TEXT_CHARS),
        };
        assert!(validate_input_events(&[at_limit]).is_ok());
        let over = InputEvent::Text {
            text: "字".repeat(MAX_INPUT_TEXT_CHARS + 1),
        };
        let result = validate_input_events(&[over]);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("上限"));

        // A valid batch can still be made to exceed the 1 MiB JSON frame limit;
        // the framing writer refuses it (callers chunk around this).
        let huge_text = InputEvent::Text {
            text: "x".repeat(MAX_INPUT_TEXT_CHARS),
        };
        // 260 * 4096 chars (~1.06 MiB of JSON) is over the 1 MiB frame limit
        // even though each event is individually valid.
        let huge = Message::Input {
            events: vec![huge_text; 260],
        };
        let err = encode_json(&huge).unwrap_err();
        assert!(matches!(err, FrameError::Protocol(_)));
        assert!(err.to_string().contains("超过上限"));
    }
}
