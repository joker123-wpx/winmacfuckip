//! Screen capture and JPEG codec for Mira.
//!
//! # Design
//!
//! * [`list_monitors`] wraps `xcap::Monitor::all()` and reports physical pixel
//!   dimensions (on Retina displays `Monitor::width()` is in points, so the
//!   scale factor is applied on macOS; on Windows `width()` is already in
//!   physical pixels).
//! * [`start_capture`] validates the monitor and probes one capture on the
//!   calling thread so that permission / hardware failures are returned as a
//!   friendly `Err` instead of silently producing no frames.  It then spawns a
//!   dedicated `mira-capture` worker thread which polls
//!   `Monitor::capture_image()` at the requested rate (xcap's ScreenCaptureKit
//!   `VideoRecorder` is TCC-denied in this app's environment, the one-shot
//!   display capture API works and is fast enough for HD sharing).
//!   While the worker captures the next frame, the previous one is resized and
//!   JPEG-encoded on a short-lived `mira-capture-encode` helper thread, so the
//!   steady-state frame period is `max(capture, resize + encode)`; the box
//!   filter and the RGBA->RGB conversion are also row-parallel across up to 5
//!   helper threads.  `on_frame` is always called from the `mira-capture`
//!   thread, never while holding a lock.
//! * Every captured frame is downscaled with a separable area / box filter
//!   (RGB only, RGBA is never upscaled), compared against the previous frame,
//!   and only JPEG-encoded when it changed.  When the screen is static a
//!   cached "heartbeat" frame is re-sent roughly once per second so late
//!   viewers and the UI keep a live picture.  Chroma sampling: 4:4:4 for
//!   Smooth and Original; 4:2:2 for the real-time HD tier (see
//!   [`sampling_factor`] for the measured rationale).
//! * [`decode_jpeg`] uses `zune-jpeg` and always returns tightly packed RGBA.
//!
//! The public API in this module is frozen: the network and UI layers are
//! written against it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use xcap::image::RgbaImage;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

// ---------------------------------------------------------------------------
// Tunables
// ---------------------------------------------------------------------------

/// Capture rates are clamped to this range; `fps` of 0 behaves like [`MIN_FPS`].
const MIN_FPS: u32 = 5;
const MAX_FPS: u32 = 60;
/// Re-send the last encoded frame at least this often while the screen is static.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
/// Back-off between capture retries after a failure (permission revoked, display
/// hot-unplugged, ...).  Never spin hot on errors.
const ERROR_BACKOFF: Duration = Duration::from_millis(500);
/// Rate limit for repeated capture error logs written to stderr.
const ERROR_LOG_INTERVAL: Duration = Duration::from_secs(5);
/// Stop flag polling granularity while sleeping.
const SLEEP_SLICE: Duration = Duration::from_millis(5);

// ---------------------------------------------------------------------------
// Public data types
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Smooth,
    Hd,
    Original,
}

impl Quality {
    pub const ALL: [Quality; 3] = [Quality::Smooth, Quality::Hd, Quality::Original];

    /// Short label shown in the quality picker.
    pub fn label(self) -> &'static str {
        match self {
            Quality::Smooth => "流畅",
            Quality::Hd => "高清",
            Quality::Original => "原画",
        }
    }

    /// Secondary description shown under the label.
    pub fn detail(self) -> &'static str {
        match self {
            Quality::Smooth => "720p",
            Quality::Hd => "1080p",
            Quality::Original => "原始分辨率",
        }
    }

    /// Maximum encoded frame width in pixels (`None` = keep the source size).
    pub fn max_width(self) -> Option<u32> {
        match self {
            Quality::Smooth => Some(1280),
            Quality::Hd => Some(1920),
            Quality::Original => None,
        }
    }

    /// JPEG quality (1-100) for this tier.
    pub fn jpeg_quality(self) -> u8 {
        match self {
            Quality::Smooth => 82,
            Quality::Hd => 88,
            Quality::Original => 90,
        }
    }
}

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    /// Zero-based index in the list returned by [`list_monitors`] (and in
    /// xcap's monitor order); pass it to [`start_capture`].
    pub index: usize,
    pub name: String,
    /// Physical pixels of the captured image (not logical points).
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

#[derive(Clone, Debug)]
pub struct ScreenFrame {
    /// Monotonically increasing sequence number, starts at 1 for each capture.
    pub seq: u64,
    /// Actual encoded JPEG pixel dimensions.
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
    pub captured_at: Instant,
}

#[derive(Clone, Debug)]
pub struct DecodedFrame {
    pub width: usize,
    pub height: usize,
    /// Tightly packed RGBA, exactly `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

// ---------------------------------------------------------------------------
// Monitor listing
// ---------------------------------------------------------------------------

/// List the active monitors in xcap's deterministic order.
///
/// An empty list is returned as `Ok(vec![])`; callers that need to start a
/// capture will get a friendly error from [`start_capture`] in that case.
pub fn list_monitors() -> Result<Vec<MonitorInfo>, String> {
    let monitors = xcap::Monitor::all()
        .map_err(|err| format!("无法读取屏幕：请检查系统设置中的屏幕录制权限（{err}）"))?;
    let count = monitors.len();
    let mut out = Vec::with_capacity(count);
    for (index, monitor) in monitors.iter().enumerate() {
        let (width, height) = monitor_physical_size(monitor);
        out.push(MonitorInfo {
            index,
            name: monitor_display_name(monitor, index, count),
            width,
            height,
            primary: monitor.is_primary().unwrap_or(index == 0),
        });
    }
    Ok(out)
}

/// Physical pixel size of the image `Monitor::capture_image()` returns.
///
/// On macOS `CGDisplayBounds` (and therefore `Monitor::width()`) is expressed
/// in points; `capture_image()` returns the backing pixel buffer, so multiply
/// by the display scale factor.  On Windows `dmPelsWidth/dmPelsHeight` are
/// already physical pixels and the DPI scale factor must not be applied.
fn monitor_physical_size(monitor: &xcap::Monitor) -> (u32, u32) {
    let width = monitor.width().unwrap_or(0);
    let height = monitor.height().unwrap_or(0);
    #[cfg(target_os = "macos")]
    {
        if let Ok(scale) = monitor.scale_factor() {
            if scale.is_finite() && scale > 0.0 && (scale - 1.0).abs() > 0.001 {
                let w = (width as f64 * scale as f64).round().max(0.0) as u32;
                let h = (height as f64 * scale as f64).round().max(0.0) as u32;
                return (w, h);
            }
        }
    }
    (width, height)
}

/// Friendly, concise monitor name.  `Display #<model>` / `Unknown Monitor <id>`
/// are only used as a last resort; if nothing useful is available we fall back
/// to a localized generic name rather than exposing an opaque OS id.
fn monitor_display_name(monitor: &xcap::Monitor, index: usize, count: usize) -> String {
    let friendly = monitor
        .friendly_name()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.starts_with("Unknown Monitor"));
    if let Some(name) = friendly {
        return name;
    }
    let raw = monitor
        .name()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match raw {
        Some(name) if !name.starts_with("Display #") => name,
        _ if count <= 1 => "内置显示器".to_string(),
        _ if index == 0 => "主显示器".to_string(),
        _ => format!("显示器 {}", index + 1),
    }
}

// ---------------------------------------------------------------------------
// JPEG decoding
// ---------------------------------------------------------------------------

/// Decode a captured JPEG frame into tightly packed RGBA.
///
/// Uses `zune-jpeg` and asks it to convert any supported input (YCbCr, RGB,
/// grayscale, CMYK/YCCK) to 4-channel RGBA.  Safe to call from the UI thread;
/// a 1920-wide HD frame decodes in well under a frame time on Apple Silicon.
pub fn decode_jpeg(frame: &ScreenFrame) -> Result<DecodedFrame, String> {
    if frame.jpeg.is_empty() {
        return Err("JPEG 数据为空，无法解码".into());
    }
    decode_jpeg_bytes(&frame.jpeg, Some((frame.width, frame.height)))
}

/// Decode raw JPEG bytes to RGBA.  `expected_dims` is checked against the
/// decoded image when provided (the sender fills these in from the encoder).
fn decode_jpeg_bytes(
    jpeg: &[u8],
    expected_dims: Option<(u32, u32)>,
) -> Result<DecodedFrame, String> {
    if jpeg.is_empty() {
        return Err("JPEG 数据为空，无法解码".into());
    }
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    let pixels = decoder
        .decode()
        .map_err(|err| format!("JPEG 解码失败：{err}"))?;
    let info = decoder
        .info()
        .ok_or_else(|| "JPEG 解码失败：缺少图像尺寸信息".to_string())?;
    let width = info.width as usize;
    let height = info.height as usize;
    if width == 0 || height == 0 {
        return Err("JPEG 解码失败：图像尺寸为 0".into());
    }
    if let Some((ew, eh)) = expected_dims {
        if ew != 0 && eh != 0 && (width != ew as usize || height != eh as usize) {
            return Err(format!(
                "JPEG 解码尺寸与帧信息不一致（帧信息 {ew}×{eh}，实际 {width}×{height}）"
            ));
        }
    }
    let expected_len = width
        .checked_mul(height)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("JPEG 尺寸过大，无法解码：{width}×{height}"))?;
    if pixels.len() < expected_len {
        return Err(format!(
            "JPEG 解码结果不完整：期望 {expected_len} 字节，实际 {} 字节",
            pixels.len()
        ));
    }
    let mut rgba = pixels;
    // Some decoders pad the last row / MCU; make the result tightly packed.
    if rgba.len() != expected_len {
        rgba.truncate(expected_len);
    }
    Ok(DecodedFrame {
        width,
        height,
        rgba,
    })
}

// ---------------------------------------------------------------------------
// Capture handle
// ---------------------------------------------------------------------------

/// Handle to a running capture worker.  Dropping it stops the worker; call
/// [`CaptureHandle::stop`] to stop and wait explicitly.
pub struct CaptureHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl CaptureHandle {
    /// Signal the worker to stop and wait for it to finish.  After this returns
    /// no further `on_frame` callbacks are made.
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// Whether the worker thread is still alive.  Becomes `false` once the
    /// worker has ended (stopped, dropped, or because it could not continue).
    pub fn is_running(&self) -> bool {
        self.join.as_ref().is_some_and(|handle| !handle.is_finished())
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Start capture
// ---------------------------------------------------------------------------

/// Start capturing `monitor_index` (the `index` from [`list_monitors`]) at up
/// to `fps` clamped to 5..=60, invoking `on_frame` on the capture worker thread
/// for the first frame, every changed frame, and at least once per second
/// while the screen is static.
///
/// The first capture is performed synchronously on this thread so that missing
/// screen-recording permission or a vanished monitor is reported as `Err`
/// instead of starting a silent, permanently empty share.
pub fn start_capture(
    monitor_index: usize,
    quality: Quality,
    fps: u32,
    on_frame: impl Fn(ScreenFrame) + Send + 'static,
) -> Result<CaptureHandle, String> {
    let monitors = xcap::Monitor::all()
        .map_err(|err| format!("无法读取屏幕：请检查系统设置中的屏幕录制权限（{err}）"))?;
    if monitors.is_empty() {
        return Err("无法读取屏幕：未找到可用显示器。请检查系统设置中的屏幕录制权限后重试。".into());
    }
    let Some(probe_monitor) = monitors.get(monitor_index) else {
        return Err(format!(
            "显示器序号 {} 无效：当前共 {} 台显示器，请刷新显示器列表后重试。",
            monitor_index + 1,
            monitors.len()
        ));
    };

    // Probe once on the caller thread.  Retry a single time for transient
    // glitches (display wake-up, resolution change) before reporting failure.
    let probe_started = Instant::now();
    let first_image = match probe_monitor.capture_image() {
        Ok(image) => image,
        Err(first_err) => {
            thread::sleep(Duration::from_millis(120));
            match probe_monitor.capture_image() {
                Ok(image) => image,
                Err(second_err) => return Err(capture_failure_message(&second_err, &first_err)),
            }
        }
    };
    let first_capture_ms = probe_started.elapsed().as_secs_f64() * 1000.0;
    // `xcap::Monitor` is not `Send` on every platform (Windows holds an
    // HMONITOR), so the worker re-lists monitors itself and only the already
    // captured RGBA image is moved into the thread.
    drop(monitors);

    let stop = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop);
    let join = thread::Builder::new()
        .name("mira-capture".into())
        .spawn(move || {
            capture_worker(
                monitor_index,
                quality,
                fps,
                stop_worker,
                on_frame,
                first_image,
                first_capture_ms,
            );
        })
        .map_err(|err| format!("无法启动屏幕捕获线程：{err}"))?;

    Ok(CaptureHandle {
        stop,
        join: Some(join),
    })
}

fn capture_failure_message(err: &xcap::XCapError, first_err: &xcap::XCapError) -> String {
    let raw = err.to_string();
    let first = first_err.to_string();
    let combined = format!("{raw} {first}");
    if looks_like_permission_error(&combined) {
        format!(
            "无法捕获屏幕：缺少屏幕录制权限。请在“系统设置 → 隐私与安全性 → 屏幕录制”中允许 Mira，然后重新开始共享。（{raw}）"
        )
    } else {
        format!("无法捕获屏幕：{raw}。请确认显示器可用，并检查屏幕录制权限后重试。")
    }
}

fn looks_like_permission_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("tcc")
        || lower.contains("permission")
        || lower.contains("denied")
        || lower.contains("not authorized")
        || lower.contains("screen recording")
        || message.contains("权限")
        || message.contains("拒绝")
        || message.contains("授权")
}

// ---------------------------------------------------------------------------
// Capture worker
// ---------------------------------------------------------------------------

fn clamp_fps(fps: u32) -> u32 {
    fps.clamp(MIN_FPS, MAX_FPS)
}

fn trace_enabled() -> bool {
    std::env::var_os("MIRA_CAPTURE_TRACE")
        .map(|value| value.to_string_lossy() != "0")
        .unwrap_or(false)
}

/// Acquire a fresh `xcap::Monitor` for `monitor_index` on the calling thread.
fn acquire_monitor(monitor_index: usize) -> Result<xcap::Monitor, String> {
    let mut monitors = xcap::Monitor::all().map_err(|err| format!("无法读取显示器列表：{err}"))?;
    if monitor_index >= monitors.len() {
        return Err(format!(
            "显示器 {} 已不可用（当前共 {} 台显示器），等待重新连接",
            monitor_index + 1,
            monitors.len()
        ));
    }
    Ok(monitors.swap_remove(monitor_index))
}

/// How long to wait before the next capture retry after an error.
fn backoff_for(consecutive_errors: u32) -> Duration {
    // 500 ms, 1 s, then 2 s (capped); keeps retries gentle if permission is
    // revoked or a display is unplugged while never busy-looping.
    match consecutive_errors {
        0 | 1 => ERROR_BACKOFF,
        2 => Duration::from_secs(1),
        _ => Duration::from_secs(2),
    }
}

fn sleep_interruptible(stop: &AtomicBool, duration: Duration) {
    let deadline = Instant::now() + duration;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        thread::sleep((deadline - now).min(SLEEP_SLICE));
    }
}

/// Logs capture errors with rate limiting so a revoked permission does not
/// flood stderr at 2 lines per second forever.
struct ErrorLog {
    last_log: Option<Instant>,
    suppressed: u32,
}

impl ErrorLog {
    fn new() -> Self {
        Self {
            last_log: None,
            suppressed: 0,
        }
    }

    fn log(&mut self, message: &str) {
        let now = Instant::now();
        let due = self
            .last_log
            .map(|t| now.duration_since(t) >= ERROR_LOG_INTERVAL)
            .unwrap_or(true);
        if due {
            if self.suppressed > 0 {
                eprintln!(
                    "[mira-capture] {message}（期间另有 {} 次重试失败未重复打印）",
                    self.suppressed
                );
                self.suppressed = 0;
            } else {
                eprintln!("[mira-capture] {message}");
            }
            self.last_log = Some(now);
        } else {
            self.suppressed = self.suppressed.saturating_add(1);
        }
    }
}

/// Holds the current monitor handle together with retry bookkeeping for the
/// capture worker.  `xcap::Monitor` is created, used and dropped on the worker
/// thread only (it is not `Send` on every platform).
struct CaptureSource {
    monitor_index: usize,
    monitor: Option<xcap::Monitor>,
    error_log: ErrorLog,
    consecutive_errors: u32,
}

impl CaptureSource {
    fn new(monitor_index: usize) -> Self {
        Self {
            monitor_index,
            monitor: None,
            error_log: ErrorLog::new(),
            consecutive_errors: 0,
        }
    }

    /// Capture one frame.  On failure the error is logged (rate limited) and
    /// the back-off the caller should sleep before the next attempt is
    /// returned; the worker never busy-loops on a broken display/permission.
    fn capture(&mut self) -> Result<RgbaImage, Duration> {
        if self.monitor.is_none() {
            match acquire_monitor(self.monitor_index) {
                Ok(found) => self.monitor = Some(found),
                Err(message) => return Err(self.note(message, false)),
            }
        }
        let result = match self.monitor.as_ref() {
            Some(active) => active.capture_image(),
            None => return Err(ERROR_BACKOFF),
        };
        match result {
            Ok(image) => {
                self.consecutive_errors = 0;
                Ok(image)
            }
            Err(err) => {
                let message = format!("屏幕捕获失败（将自动重试）：{err}");
                Err(self.note(message, true))
            }
        }
    }

    fn note(&mut self, message: String, capture_failed: bool) -> Duration {
        self.consecutive_errors = self.consecutive_errors.saturating_add(1);
        self.error_log.log(&message);
        if capture_failed && self.consecutive_errors >= 3 {
            // Re-list displays: the display may have been reconfigured or
            // hot-unplugged, so the cached handle can be stale.
            self.monitor = None;
        }
        backoff_for(self.consecutive_errors)
    }
}

/// Result handed back by the per-frame encoder thread: the processor is
/// returned so all of its reusable buffers survive to the next frame.
type EncodeResult = (FrameProcessor, Result<ProcessOutcome, String>);

/// Hand one captured image to a short-lived encoder thread.  The thread owns
/// the `FrameProcessor` for the duration of the resize + JPEG encode, which is
/// what lets the capture worker poll the next frame at the same time.
fn spawn_encoder(processor: FrameProcessor, image: RgbaImage) -> std::io::Result<JoinHandle<EncodeResult>> {
    thread::Builder::new()
        .name("mira-capture-encode".into())
        .spawn(move || {
            let mut processor = processor;
            let result = processor.process(&image);
            drop(image); // release the (up to 24 MB) RGBA capture before sending the result
            (processor, result)
        })
}

/// Capture worker.  It polls `capture_image()` at the target fps and overlaps
/// that capture with the previous frame's downscale+encode on a helper thread,
/// so the steady-state frame period is `max(capture, resize + encode)` instead
/// of their sum.  `on_frame` is always invoked from this thread (never while
/// holding a lock) for the first frame, every changed frame, and a cached
/// heartbeat roughly once per second while the screen is static.
fn capture_worker(
    monitor_index: usize,
    quality: Quality,
    fps: u32,
    stop: Arc<AtomicBool>,
    on_frame: impl Fn(ScreenFrame) + Send + 'static,
    first_image: RgbaImage,
    first_capture_ms: f64,
) {
    let fps = clamp_fps(fps);
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    // Compare against a slightly earlier threshold so the *gap between emitted
    // heartbeat frames* stays at or below ~1 s (we only check once per loop
    // iteration, which itself takes up to one frame interval).
    let heartbeat_threshold = HEARTBEAT_INTERVAL
        .saturating_sub(interval)
        .max(Duration::from_millis(250));
    let trace = trace_enabled();
    let mut source = CaptureSource::new(monitor_index);
    let mut processor_slot: Option<FrameProcessor> = Some(FrameProcessor::new(quality));
    let mut emitter = FrameEmitter::new();
    let mut pending_image: Option<(RgbaImage, f64)> = Some((first_image, first_capture_ms));
    let mut last_emit: Option<Instant> = None;
    let mut process_errors: u32 = 0;
    let mut process_error_log = ErrorLog::new();

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let frame_started = Instant::now();

        // --- 1. The image to process this iteration.  Normally it was already
        //        captured during the previous iteration while the encoder was
        //        busy; on the first frame it is the preflight capture.
        let (image, capture_ms) = match pending_image.take() {
            Some(pair) => pair,
            None => {
                let capture_started = Instant::now();
                match source.capture() {
                    Ok(image) => (
                        image,
                        capture_started.elapsed().as_secs_f64() * 1000.0,
                    ),
                    Err(backoff) => {
                        sleep_interruptible(&stop, backoff);
                        continue;
                    }
                }
            }
        };

        // --- 2. Hand the image to the encoder thread; it owns the processor
        //        while the heavy resize + JPEG encode runs in parallel.
        let processor = match processor_slot.take() {
            Some(processor) => processor,
            None => FrameProcessor::new(quality),
        };
        let job = spawn_encoder(processor, image);

        // --- 3. While the encoder works, capture the NEXT frame on this
        //        worker thread.  This is what overlaps capture with encoding.
        let mut next_pending: Option<(RgbaImage, f64)> = None;
        let mut next_backoff: Option<Duration> = None;
        if !stop.load(Ordering::Relaxed) {
            let capture_started = Instant::now();
            match source.capture() {
                Ok(image) => {
                    next_pending = Some((
                        image,
                        capture_started.elapsed().as_secs_f64() * 1000.0,
                    ));
                }
                Err(backoff) => next_backoff = Some(backoff),
            }
        }

        // --- 4. Wait for the encoder thread and take the processor back.
        let (returned_processor, outcome) = match job {
            Ok(handle) => match handle.join() {
                Ok(value) => value,
                Err(_) => {
                    eprintln!("[mira-capture] 编码线程异常退出，停止屏幕捕获");
                    break;
                }
            },
            Err(err) => {
                // Thread creation failed (very unusual, e.g. process thread
                // limit): rebuild a fresh processor next time, keep the freshly
                // captured image, back off and retry.
                eprintln!("[mira-capture] 无法启动编码线程（{err}），稍后重试");
                processor_slot = Some(FrameProcessor::new(quality));
                pending_image = next_pending;
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                sleep_interruptible(&stop, backoff_for(2));
                continue;
            }
        };
        processor_slot = Some(returned_processor);
        pending_image = next_pending;

        // --- 5. Emit the frame, unless stop was requested while we were busy.
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match outcome {
            Ok(ProcessOutcome::Changed {
                jpeg,
                width,
                height,
                resize_time,
                encode_time,
            }) => {
                process_errors = 0;
                let frame = emitter.emit(jpeg, width, height);
                let seq = frame.seq;
                let bytes = frame.jpeg.len();
                on_frame(frame);
                last_emit = Some(Instant::now());
                if trace {
                    eprintln!(
                        "[mira-capture] seq={seq} capture={capture_ms:.1}ms resize={:.1}ms encode={:.1}ms work={:.1}ms bytes={bytes} dims={width}x{height} changed",
                        resize_time.as_secs_f64() * 1000.0,
                        encode_time.as_secs_f64() * 1000.0,
                        (resize_time + encode_time).as_secs_f64() * 1000.0,
                    );
                }
            }
            Ok(ProcessOutcome::Unchanged { resize_time }) => {
                process_errors = 0;
                let heartbeat_due = last_emit
                    .map(|t| t.elapsed() >= heartbeat_threshold)
                    .unwrap_or(true);
                if heartbeat_due {
                    if let Some(frame) = emitter.heartbeat() {
                        let seq = frame.seq;
                        let bytes = frame.jpeg.len();
                        let (width, height) = (frame.width, frame.height);
                        on_frame(frame);
                        last_emit = Some(Instant::now());
                        if trace {
                            eprintln!(
                                "[mira-capture] seq={seq} capture={capture_ms:.1}ms resize={:.1}ms encode=0.0ms work={:.1}ms bytes={bytes} dims={width}x{height} heartbeat",
                                resize_time.as_secs_f64() * 1000.0,
                                resize_time.as_secs_f64() * 1000.0,
                            );
                        }
                    }
                } else if trace {
                    eprintln!(
                        "[mira-capture] capture={capture_ms:.1}ms resize={:.1}ms unchanged",
                        resize_time.as_secs_f64() * 1000.0,
                    );
                }
            }
            Err(message) => {
                process_errors = process_errors.saturating_add(1);
                process_error_log.log(&message);
                if let Some(backoff) = next_backoff {
                    sleep_interruptible(&stop, backoff);
                } else {
                    sleep_interruptible(&stop, backoff_for(process_errors));
                }
                continue;
            }
        }

        // Capture-ahead failed: wait its back-off before trying again.
        if let Some(backoff) = next_backoff {
            sleep_interruptible(&stop, backoff);
            continue;
        }

        // --- 6. Pace to the target fps.  If we are behind, go straight on.
        let elapsed = frame_started.elapsed();
        if elapsed < interval {
            sleep_interruptible(&stop, interval - elapsed);
        }
    }
}

// ---------------------------------------------------------------------------
// Per-frame processing: downscale, change detection, JPEG encode
// ---------------------------------------------------------------------------

enum ProcessOutcome {
    Changed {
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
        resize_time: Duration,
        encode_time: Duration,
    },
    Unchanged {
        resize_time: Duration,
    },
}

/// Worker-owned sequence counter and last-JPEG cache.
///
/// `seq` starts at 1 and increases by exactly one for every emitted frame
/// (changed frames and static-screen heartbeats alike).  Heartbeats re-send the
/// exact last JPEG bytes rather than re-encoding the identical screen.
struct FrameEmitter {
    seq: u64,
    last_jpeg: Vec<u8>,
    last_dims: (u32, u32),
}

impl FrameEmitter {
    fn new() -> Self {
        Self {
            seq: 0,
            last_jpeg: Vec::new(),
            last_dims: (0, 0),
        }
    }

    /// Build the next frame for freshly encoded JPEG bytes.
    fn emit(&mut self, jpeg: Vec<u8>, width: u32, height: u32) -> ScreenFrame {
        self.seq += 1;
        self.last_jpeg = jpeg.clone();
        self.last_dims = (width, height);
        ScreenFrame {
            seq: self.seq,
            width,
            height,
            jpeg,
            captured_at: Instant::now(),
        }
    }

    /// Re-send the last encoded JPEG with a fresh seq/timestamp.  `None` before
    /// the first frame has been encoded.
    fn heartbeat(&mut self) -> Option<ScreenFrame> {
        if self.last_jpeg.is_empty() || self.last_dims == (0, 0) {
            return None;
        }
        self.seq += 1;
        let (width, height) = self.last_dims;
        Some(ScreenFrame {
            seq: self.seq,
            width,
            height,
            jpeg: self.last_jpeg.clone(),
            captured_at: Instant::now(),
        })
    }
}

/// Stateful frame pipeline.  It is moved into the per-frame encoder thread and
/// handed back afterwards, so the buffer allocations are reused across frames.
/// No globals are involved: several captures can run concurrently, each with
/// independent buffers.
struct FrameProcessor {
    quality: Quality,
    /// Set while downscaling is required; `None` when encoding source size as-is.
    scaler: Option<Scaler>,
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    /// Reusable horizontal-pass buffer (RGB, values scaled by 256 for precision).
    temp: Vec<u16>,
    /// Current RGBA->RGB frame.  Swapped with `prev_rgb` after each encode so
    /// both allocations are reused instead of copied every frame.
    rgb: Vec<u8>,
    prev_rgb: Vec<u8>,
    has_prev: bool,
}

impl FrameProcessor {
    fn new(quality: Quality) -> Self {
        Self {
            quality,
            scaler: None,
            src_dims: (0, 0),
            dst_dims: (0, 0),
            temp: Vec::new(),
            rgb: Vec::new(),
            prev_rgb: Vec::new(),
            has_prev: false,
        }
    }

    /// Recompute the scaling plan when the source geometry changes.
    fn prepare(&mut self, src_w: u32, src_h: u32) -> Result<(), String> {
        if (src_w, src_h) == self.src_dims && self.dst_dims != (0, 0) {
            return Ok(());
        }
        let (dst_w, dst_h) = fit_dimensions(src_w, src_h, self.quality.max_width());
        if dst_w == 0 || dst_h == 0 {
            return Err(format!("无法处理空图像：{src_w}×{src_h}"));
        }
        if dst_w > u16::MAX as u32 || dst_h > u16::MAX as u32 {
            return Err(format!(
                "图像尺寸过大：{dst_w}×{dst_h}，JPEG 最大支持 65535×65535"
            ));
        }
        let downscaling = (dst_w, dst_h) != (src_w, src_h);
        self.scaler = if downscaling {
            Some(Scaler::new(
                src_w as usize,
                src_h as usize,
                dst_w as usize,
                dst_h as usize,
            ))
        } else {
            None
        };
        self.src_dims = (src_w, src_h);
        self.dst_dims = (dst_w, dst_h);
        // Geometry changed (e.g. display resolution switched): force the next
        // frame to be emitted even if its pixels resemble the previous one.
        self.has_prev = false;
        self.prev_rgb.clear();
        Ok(())
    }

    fn process(&mut self, image: &RgbaImage) -> Result<ProcessOutcome, String> {
        let (src_w, src_h) = (image.width(), image.height());
        self.prepare(src_w, src_h)?;
        let (dst_w, dst_h) = self.dst_dims;
        let raw = image.as_raw();
        let expected = (src_w as usize)
            .checked_mul(src_h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| format!("捕获图像尺寸过大：{src_w}×{src_h}"))?;
        if raw.len() < expected {
            return Err(format!(
                "捕获图像数据不完整：期望 {expected} 字节，实际 {} 字节",
                raw.len()
            ));
        }

        let resize_started = Instant::now();
        match &self.scaler {
            Some(scaler) => scaler.run(&raw[..expected], &mut self.temp, &mut self.rgb),
            None => rgba_to_rgb(&raw[..expected], &mut self.rgb),
        }
        let resize_time = resize_started.elapsed();

        if self.has_prev && self.rgb == self.prev_rgb {
            return Ok(ProcessOutcome::Unchanged { resize_time });
        }

        let encode_started = Instant::now();
        let jpeg = encode_rgb_to_jpeg(&self.rgb, dst_w, dst_h, self.quality)?;
        let encode_time = encode_started.elapsed();

        // Current frame becomes the reference; the old reference buffer is
        // reused as scratch for the next RGBA->RGB pass.
        std::mem::swap(&mut self.prev_rgb, &mut self.rgb);
        self.has_prev = true;

        Ok(ProcessOutcome::Changed {
            jpeg,
            width: dst_w,
            height: dst_h,
            resize_time,
            encode_time,
        })
    }
}

/// Target dimensions for a frame: never upscale, cap width at `max_width`, and
/// derive height with floor division to preserve the aspect ratio.
fn fit_dimensions(src_w: u32, src_h: u32, max_width: Option<u32>) -> (u32, u32) {
    let Some(max_w) = max_width else {
        return (src_w, src_h);
    };
    if src_w == 0 || src_h == 0 || src_w <= max_w {
        return (src_w, src_h);
    }
    let dst_w = max_w.max(1);
    let dst_h = (((src_h as u64) * (dst_w as u64)) / (src_w as u64)).max(1) as u32;
    (dst_w, dst_h)
}

fn sampling_factor(quality: Quality) -> SamplingFactor {
    match quality {
        // Full 4:4:4 at 720p and native resolution.  At Smooth the resize +
        // encode still fits inside the capture time (measured ~15 ms work vs
        // ~24 ms capture), and Original is encode-bound anyway; so coloured
        // text and UI chrome stay crisp for ~15-20% more bytes than 4:2:0.
        Quality::Smooth | Quality::Original => SamplingFactor::F_1_1,
        // HD is the real-time tier: 4:2:2 keeps full horizontal chroma
        // resolution while encoding in ~19 ms (vs ~27 ms for 4:4:4), leaving
        // ~10 ms of headroom in a 30 fps budget (measured 29.5 fps at
        // 1920x1260 on the M5 Pro test machine).
        Quality::Hd => SamplingFactor::F_2_1,
    }
}

fn encode_rgb_to_jpeg(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: Quality,
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err(format!("无法编码空图像：{width}×{height}"));
    }
    if width > u16::MAX as u32 || height > u16::MAX as u32 {
        return Err(format!(
            "图像尺寸过大：{width}×{height}，JPEG 最大支持 65535×65535"
        ));
    }
    let expected = width as usize * height as usize * 3;
    if rgb.len() < expected {
        return Err(format!(
            "JPEG 编码输入不完整：期望 {expected} 字节，实际 {} 字节",
            rgb.len()
        ));
    }
    let mut out = Vec::with_capacity(expected / 8);
    let mut encoder = Encoder::new(&mut out, quality.jpeg_quality());
    encoder.set_sampling_factor(sampling_factor(quality));
    encoder
        .encode(&rgb[..expected], width as u16, height as u16, ColorType::Rgb)
        .map_err(|err| format!("JPEG 编码失败：{err}"))?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// RGBA -> RGB and area / box downscaler
// ---------------------------------------------------------------------------

/// Maximum number of helper threads for data-parallel pixel work.  The
/// capture worker and the encoder thread are already running while the scaler
/// works, so this is deliberately modest: 5 (the performance cores of an
/// Apple Silicon M5 Pro) or fewer; `available_parallelism` caps it on smaller
/// machines.  Set `MIRA_RESIZE_THREADS` (1..=8) to override for experiments.
fn resize_worker_threads() -> usize {
    if let Ok(value) = std::env::var("MIRA_RESIZE_THREADS") {
        if let Ok(threads) = value.parse::<usize>() {
            return threads.clamp(1, 8);
        }
    }
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 5)
}

/// Thread count worth using for a scaling job of this size.  Tiny frames stay
/// on the calling thread (thread spawn would cost more than it saves).
fn resize_threads_for(src_h: usize, dst_h: usize, dst_w: usize) -> usize {
    let work = dst_w.saturating_mul(src_h.saturating_add(dst_h));
    if work < 600_000 {
        1
    } else {
        resize_worker_threads()
    }
}

/// Convert tightly packed RGBA to tightly packed RGB, ignoring alpha (screen
/// capture is opaque).  The output buffer is reused across frames; large
/// (Original-tier) frames are converted in parallel by up to 5 threads.
fn rgba_to_rgb(src: &[u8], out: &mut Vec<u8>) {
    let pixels = src.len() / 4;
    let target_len = pixels * 3;
    if out.len() != target_len {
        out.resize(target_len, 0);
    }
    let threads = if pixels >= 400_000 {
        resize_worker_threads()
    } else {
        1
    };
    if threads <= 1 {
        rgba_to_rgb_slice(src, out);
        return;
    }
    let chunk_pixels = pixels.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (src_chunk, out_chunk) in src
            .chunks(chunk_pixels * 4)
            .zip(out.chunks_mut(chunk_pixels * 3))
        {
            handles.push(scope.spawn(move || rgba_to_rgb_slice(src_chunk, out_chunk)));
        }
        for handle in handles {
            handle.join().expect("rgba->rgb worker panicked");
        }
    });
}

fn rgba_to_rgb_slice(src: &[u8], out: &mut [u8]) {
    for (dst, px) in out.chunks_exact_mut(3).zip(src.chunks_exact(4)) {
        dst[0] = px[0];
        dst[1] = px[1];
        dst[2] = px[2];
    }
}

/// Normalized integer weights for one axis of the separable box filter.
///
/// Destination pixel `i` covers the source interval
/// `[i * src / dst, (i + 1) * src / dst)`.  Each overlapping source pixel gets
/// a weight proportional to its overlap; weights are stored with denominator
/// 256 and always sum to exactly 256.
struct AxisWeights {
    /// First source index covered by each destination pixel.
    starts: Vec<u32>,
    /// `offsets[i]..offsets[i + 1]` is destination pixel `i`'s slice in `weights`.
    offsets: Vec<u32>,
    weights: Vec<u16>,
}

impl AxisWeights {
    fn new(src: usize, dst: usize) -> Self {
        debug_assert!(src >= dst && dst > 0 && src > 0, "weights require downscaling");
        let mut starts = Vec::with_capacity(dst);
        let mut offsets = Vec::with_capacity(dst + 1);
        let mut weights: Vec<u16> = Vec::with_capacity(dst * 4);
        offsets.push(0);

        let scale = src as f64 / dst as f64;
        for i in 0..dst {
            let start = i as f64 * scale;
            let end = (i + 1) as f64 * scale;
            let first = (start.floor() as usize).min(src - 1);
            let last = (end.ceil() as usize).clamp(first + 1, src);
            let count = last - first;

            let mut raw = Vec::with_capacity(count);
            let mut total = 0.0f64;
            for j in first..last {
                let lo = start.max(j as f64);
                let hi = end.min((j + 1) as f64);
                let overlap = (hi - lo).max(0.0);
                raw.push(overlap);
                total += overlap;
            }

            let mut ints: Vec<u16> = if total > 0.0 {
                raw.iter()
                    .map(|value| ((value / total) * 256.0).round() as u16)
                    .collect()
            } else {
                // Degenerate interval (should not happen); sample nearest.
                let mut v = vec![0u16; count];
                v[count / 2] = 256;
                v
            };
            let sum: i32 = ints.iter().map(|&v| v as i32).sum();
            let diff = 256 - sum;
            if diff != 0 {
                // Absorb the rounding residue into the largest weight so the
                // sum is exactly 256 (required for the fixed-point shifts).
                let largest = ints
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, &v)| v)
                    .map(|(idx, _)| idx)
                    .unwrap_or(0);
                ints[largest] = (ints[largest] as i32 + diff).max(0) as u16;
            }

            starts.push(first as u32);
            weights.extend_from_slice(&ints);
            offsets.push(weights.len() as u32);
        }

        Self {
            starts,
            offsets,
            weights,
        }
    }

    #[inline]
    fn span(&self, i: usize) -> (usize, &[u16]) {
        let start = self.starts[i] as usize;
        let a = self.offsets[i] as usize;
        let b = self.offsets[i + 1] as usize;
        (start, &self.weights[a..b])
    }
}

/// Separable area / box downscaler from RGBA to RGB.
///
/// The horizontal pass averages horizontally-overlapping source pixels into a
/// `u16` buffer scaled by 256 (so sub-level precision survives); the vertical
/// pass averages those rows and rounds once into the final RGB bytes.  Every
/// destination pixel is the area-weighted mean of the source pixels it covers,
/// which keeps small text crisp and avoids nearest-neighbour aliasing.
///
/// Both passes are embarrassingly parallel over rows; at HD/Original sizes the
/// rows are split across up to `resize_worker_threads()` scoped threads, which
/// brings the HD downscale from ~26 ms to a few ms on an M5 Pro.  Small frames
/// run single-threaded (see [`resize_threads_for`]).
struct Scaler {
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    x_weights: AxisWeights,
    y_weights: AxisWeights,
    /// Thread count chosen at construction for this geometry.
    threads: usize,
}

impl Scaler {
    fn new(src_w: usize, src_h: usize, dst_w: usize, dst_h: usize) -> Self {
        Self {
            src_w,
            src_h,
            dst_w,
            dst_h,
            x_weights: AxisWeights::new(src_w, dst_w),
            y_weights: AxisWeights::new(src_h, dst_h),
            threads: resize_threads_for(src_h, dst_h, dst_w),
        }
    }

    fn run(&self, src: &[u8], temp: &mut Vec<u16>, out: &mut Vec<u8>) {
        self.run_with_threads(src, temp, out, self.threads);
    }

    /// Run the two passes with an explicit thread budget (`threads = 1` is the
    /// plain sequential path; both paths produce byte-identical output).
    fn run_with_threads(
        &self,
        src: &[u8],
        temp: &mut Vec<u16>,
        out: &mut Vec<u8>,
        threads: usize,
    ) {
        debug_assert_eq!(src.len(), self.src_w * self.src_h * 4);
        let row_stride = self.dst_w * 3;

        // Reuse the allocations; every byte is overwritten by the two passes,
        // so there is no need to zero-fill entire megabyte buffers per frame.
        let temp_len = row_stride * self.src_h;
        if temp.len() != temp_len {
            temp.resize(temp_len, 0);
        }
        let out_len = row_stride * self.dst_h;
        if out.len() != out_len {
            out.resize(out_len, 0);
        }

        let threads = threads.max(1);
        if threads <= 1 || self.src_h <= 1 || self.dst_h <= 1 {
            self.horizontal_rows(src, temp, 0, self.src_h);
            self.vertical_rows(temp, out, 0, self.dst_h);
            return;
        }

        // Horizontal pass: RGBA rows -> u16 RGB rows (average * 256).
        let h_threads = threads.min(self.src_h);
        let rows_per = self.src_h.div_ceil(h_threads).max(1);
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            let mut first_row = 0usize;
            for chunk in temp.chunks_mut(rows_per * row_stride) {
                let rows = chunk.len() / row_stride;
                let start_row = first_row;
                first_row += rows;
                let this = self;
                handles.push(scope.spawn(move || {
                    this.horizontal_rows(src, chunk, start_row, rows)
                }));
            }
            for handle in handles {
                handle.join().expect("resize horizontal worker panicked");
            }
        });

        // Vertical pass: average u16 rows -> rounded RGB bytes.
        let v_threads = threads.min(self.dst_h);
        let rows_per = self.dst_h.div_ceil(v_threads).max(1);
        let temp_slice: &[u16] = temp.as_slice();
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            let mut first_row = 0usize;
            for chunk in out.chunks_mut(rows_per * row_stride) {
                let rows = chunk.len() / row_stride;
                let start_row = first_row;
                first_row += rows;
                let this = self;
                handles.push(scope.spawn(move || {
                    this.vertical_rows(temp_slice, chunk, start_row, rows)
                }));
            }
            for handle in handles {
                handle.join().expect("resize vertical worker panicked");
            }
        });
    }

    /// Horizontal box pass for `rows` source rows starting at `start_row`.
    fn horizontal_rows(
        &self,
        src: &[u8],
        temp_chunk: &mut [u16],
        start_row: usize,
        rows: usize,
    ) {
        let row_stride = self.dst_w * 3;
        let src_stride = self.src_w * 4;
        for local_y in 0..rows {
            let y = start_row + local_y;
            let src_row = &src[y * src_stride..(y + 1) * src_stride];
            let dst_row = &mut temp_chunk[local_y * row_stride..(local_y + 1) * row_stride];
            for (x, dst) in dst_row.chunks_exact_mut(3).enumerate() {
                let (first, ws) = self.x_weights.span(x);
                // Source pointer walks forward one RGBA pixel per weight; every
                // span covers at least one in-bounds source pixel.
                let mut px = &src_row[first * 4..];
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                for &weight in ws {
                    let weight = weight as u32;
                    r += weight * px[0] as u32;
                    g += weight * px[1] as u32;
                    b += weight * px[2] as u32;
                    px = &px[4..];
                }
                dst[0] = r as u16;
                dst[1] = g as u16;
                dst[2] = b as u16;
            }
        }
    }

    /// Vertical box pass for `rows` destination rows starting at `start_row`.
    fn vertical_rows(
        &self,
        temp: &[u16],
        out_chunk: &mut [u8],
        start_row: usize,
        rows: usize,
    ) {
        let row_stride = self.dst_w * 3;
        for local_y in 0..rows {
            let y = start_row + local_y;
            let (first, ws) = self.y_weights.span(y);
            let dst_row = &mut out_chunk[local_y * row_stride..(local_y + 1) * row_stride];
            for (x, dst) in dst_row.chunks_exact_mut(3).enumerate() {
                let mut idx = first * row_stride + x * 3;
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                for &weight in ws {
                    let weight = weight as u32;
                    r += weight * temp[idx] as u32;
                    g += weight * temp[idx + 1] as u32;
                    b += weight * temp[idx + 2] as u32;
                    idx += row_stride;
                }
                dst[0] = ((r + 32768) >> 16) as u8;
                dst[1] = ((g + 32768) >> 16) as u8;
                dst[2] = ((b + 32768) >> 16) as u8;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests (all synthetic; none require screen-recording permission)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba_from_fn(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&f(x, y));
            }
        }
        data
    }

    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len());
        let sum: u64 = a
            .iter()
            .zip(b)
            .map(|(&x, &y)| x.abs_diff(y) as u64)
            .sum();
        sum as f64 / a.len().max(1) as f64
    }

    #[test]
    fn quality_contract_is_stable() {
        assert_eq!(
            Quality::ALL,
            [Quality::Smooth, Quality::Hd, Quality::Original]
        );
        assert_eq!(Quality::Smooth.label(), "流畅");
        assert_eq!(Quality::Hd.label(), "高清");
        assert_eq!(Quality::Original.label(), "原画");
        assert_eq!(Quality::Smooth.detail(), "720p");
        assert_eq!(Quality::Hd.detail(), "1080p");
        assert_eq!(Quality::Original.detail(), "原始分辨率");
        assert_eq!(Quality::Smooth.max_width(), Some(1280));
        assert_eq!(Quality::Hd.max_width(), Some(1920));
        assert_eq!(Quality::Original.max_width(), None);
        for quality in Quality::ALL {
            let q = quality.jpeg_quality();
            assert!((80..=95).contains(&q), "jpeg quality out of range: {q}");
        }
        assert!(Quality::Smooth.jpeg_quality() < Quality::Hd.jpeg_quality());
        assert!(Quality::Hd.jpeg_quality() <= Quality::Original.jpeg_quality());
    }

    #[test]
    fn fps_is_clamped_to_a_sane_range() {
        assert_eq!(clamp_fps(0), MIN_FPS);
        assert_eq!(clamp_fps(1), MIN_FPS);
        assert_eq!(clamp_fps(5), 5);
        assert_eq!(clamp_fps(30), 30);
        assert_eq!(clamp_fps(60), 60);
        assert_eq!(clamp_fps(61), MAX_FPS);
        assert_eq!(clamp_fps(1000), MAX_FPS);
    }

    #[test]
    fn public_types_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        fn assert_send<T: Send>() {}
        assert_send_sync::<Quality>();
        assert_send_sync::<ScreenFrame>();
        assert_send_sync::<CaptureHandle>();
        assert_send::<MonitorInfo>();
        assert_send::<DecodedFrame>();
    }

    #[test]
    fn fit_dimensions_preserves_aspect_and_never_upscales() {
        // 3024x1986 Retina display: floor heights.
        assert_eq!(fit_dimensions(3024, 1986, Some(1920)), (1920, 1260));
        assert_eq!(fit_dimensions(3024, 1986, Some(1280)), (1280, 840));
        assert_eq!(fit_dimensions(3024, 1986, None), (3024, 1986));
        // Smaller than the cap: unchanged (never upscale).
        assert_eq!(fit_dimensions(800, 600, Some(1920)), (800, 600));
        assert_eq!(fit_dimensions(1920, 1080, Some(1920)), (1920, 1080));
        // Portrait and odd aspect ratios.
        assert_eq!(fit_dimensions(1080, 1920, Some(1920)), (1080, 1920));
        assert_eq!(fit_dimensions(2160, 3840, Some(1920)), (1920, 3413));
        assert_eq!(fit_dimensions(1920, 1200, Some(1920)), (1920, 1200));
        // Extremely thin frames: height never collapses to zero.
        assert_eq!(fit_dimensions(4000, 1, Some(1920)), (1920, 1));
        assert_eq!(fit_dimensions(1, 4000, Some(1920)), (1, 4000));
        // Empty input stays empty (caller treats it as an error later).
        assert_eq!(fit_dimensions(0, 0, Some(1920)), (0, 0));
        assert_eq!(fit_dimensions(4000, 0, Some(1920)), (4000, 0));
    }

    #[test]
    fn axis_weights_sum_to_256_and_cover_the_axis() {
        for (src, dst) in [
            (3024usize, 1920usize),
            (1986, 1260),
            (3024, 1280),
            (1986, 840),
            (7, 3),
            (100, 99),
        ] {
            let weights = AxisWeights::new(src, dst);
            assert_eq!(weights.starts.len(), dst);
            let mut covered = vec![false; src];
            for i in 0..dst {
                let (first, ws) = weights.span(i);
                assert!(!ws.is_empty(), "empty span for dst {i}");
                assert_eq!(ws.iter().map(|&w| w as u32).sum::<u32>(), 256);
                let last = first + ws.len();
                assert!(last <= src, "span out of bounds");
                for (k, &w) in ws.iter().enumerate() {
                    if w > 0 {
                        covered[first + k] = true;
                    }
                }
                assert_eq!(first, weights.starts[i] as usize);
            }
            assert!(covered.iter().all(|&c| c), "src {src} -> dst {dst} left gaps");
            // Spans are monotonically ordered.  Adjacent destination pixels
            // may share a source pixel when the scale is fractional, so a
            // span starts at or before where the previous one ended, and must
            // reach at least as far.
            let mut end = 0;
            let mut prev_first = 0;
            for i in 0..dst {
                let (first, ws) = weights.span(i);
                assert!(first >= prev_first, "span starts went backwards");
                assert!(first <= end, "span gap before dst {i}");
                assert!(first + ws.len() >= end, "span order went backwards");
                prev_first = first;
                end = end.max(first + ws.len());
            }
            assert_eq!(end, src);
        }
    }

    #[test]
    fn rgba_to_rgb_drops_alpha_and_packs_tightly() {
        let src = rgba_from_fn(3, 2, |x, y| [x as u8 * 10, y as u8 * 20, 7, 255]);
        let mut out = Vec::new();
        rgba_to_rgb(&src, &mut out);
        assert_eq!(out, vec![0, 0, 7, 10, 0, 7, 20, 0, 7, 0, 20, 7, 10, 20, 7, 20, 20, 7]);
    }

    #[test]
    fn downscale_of_constant_color_is_exact() {
        let src = rgba_from_fn(37, 23, |_, _| [10, 20, 30, 255]);
        let scaler = Scaler::new(37, 23, 20, 12);
        let mut temp = Vec::new();
        let mut out = Vec::new();
        scaler.run(&src, &mut temp, &mut out);
        assert_eq!(out.len(), 20 * 12 * 3);
        assert!(out.chunks_exact(3).all(|p| p == [10, 20, 30]));
    }

    #[test]
    fn box_filter_averages_2x2_blocks_instead_of_point_sampling() {
        // 4x4: R = x * 16, G = y * 16, B = 255 - x * 16, alpha 255.  A box
        // filter down to 2x2 must produce the mean of each 2x2 source block:
        // R = 8 or 40, G = 8 or 40, B = 247 or 215.
        let src = rgba_from_fn(4, 4, |x, y| {
            [(x * 16) as u8, (y * 16) as u8, (255 - x * 16) as u8, 255]
        });
        let scaler = Scaler::new(4, 4, 2, 2);
        let mut temp = Vec::new();
        let mut out = Vec::new();
        scaler.run(&src, &mut temp, &mut out);
        let expected = [
            [8u8, 8, 247],
            [40, 8, 215],
            [8, 40, 247],
            [40, 40, 215],
        ];
        for (px, exp) in out.chunks_exact(3).zip(expected) {
            for (got, want) in px.iter().zip(exp) {
                assert!(
                    (*got as i32 - want as i32).abs() <= 1,
                    "got {px:?}, want {exp:?}"
                );
            }
        }
    }

    #[test]
    fn box_filter_beats_point_sampling_on_a_fine_checkerboard() {
        // 8x8 one-pixel checkerboard of black/white downscaled to 2x2 must be
        // mid-gray everywhere (a nearest-neighbour filter would give pure
        // black or white).  A box filter averages the 4x4 block to 127/128.
        let src = rgba_from_fn(8, 8, |x, y| {
            let v = if (x + y) % 2 == 0 { 255 } else { 0 };
            [v, v, v, 255]
        });
        let scaler = Scaler::new(8, 8, 2, 2);
        let mut temp = Vec::new();
        let mut out = Vec::new();
        scaler.run(&src, &mut temp, &mut out);
        for px in out.chunks_exact(3) {
            for &v in px {
                assert!((126..=129).contains(&v), "checkerboard average was {v}");
            }
        }
    }

    #[test]
    fn box_filter_keeps_a_one_pixel_dark_line_visible() {
        // A 1 px black vertical line on white, downscaled by 2: the line still
        // darkens its destination column substantially (box averages, no
        // dropping half the pixels).  Values are 127/128 for that column.
        let src = rgba_from_fn(64, 8, |x, _| {
            let v = if x == 31 { 0 } else { 255 };
            [v, v, v, 255]
        });
        let scaler = Scaler::new(64, 8, 32, 4);
        let mut temp = Vec::new();
        let mut out = Vec::new();
        scaler.run(&src, &mut temp, &mut out);
        let col15 = out[(15 * 3) as usize] as i32;
        let col16 = out[(16 * 3) as usize] as i32;
        assert!(col15 < 160 || col16 < 160, "dark line vanished: {col15}, {col16}");
        assert!(col15 >= 120 && col16 >= 120, "unexpectedly black: {col15}, {col16}");
    }

    #[test]
    fn downscale_keeps_average_brightness_of_a_gradient() {
        // 300x200 gradient -> 150x100 (exact 2x2 box).  Global mean must match
        // and the ramp must stay monotonic left-to-right.
        let (w, h) = (300u32, 200u32);
        let src = rgba_from_fn(w, h, |x, y| {
            [(x * 255 / (w - 1)) as u8, (y * 255 / (h - 1)) as u8, 128, 255]
        });
        let scaler = Scaler::new(w as usize, h as usize, 150, 100);
        let mut temp = Vec::new();
        let mut out = Vec::new();
        scaler.run(&src, &mut temp, &mut out);
        assert_eq!(out.len(), 150 * 100 * 3);
        let src_mean: f64 = src.chunks_exact(4).map(|p| p[0] as f64).sum::<f64>() / (w * h) as f64;
        let out_mean: f64 = out.chunks_exact(3).map(|p| p[0] as f64).sum::<f64>() / (150 * 100) as f64;
        assert!((src_mean - out_mean).abs() < 1.0, "{src_mean} vs {out_mean}");
        // Horizontal ramp is monotonic along the middle row.
        let row = &out[(50 * 150 * 3) as usize..(51 * 150 * 3) as usize];
        let reds: Vec<u8> = row.chunks_exact(3).map(|p| p[0]).collect();
        assert!(reds.windows(2).all(|w| w[0] <= w[1]), "ramp not monotonic");
        assert!(reds.last().unwrap() - reds[0] > 200);
    }

    #[test]
    fn hd_downscale_of_the_retina_display_size_is_well_formed() {
        // Exercises the real geometry (3024x1986 -> 1920x1260) once: bounds,
        // output size and aspect ratio.
        let (w, h) = (3024u32, 1986u32);
        let src = rgba_from_fn(w, h, |x, y| {
            [(x / 12) as u8, (y / 8) as u8, ((x + y) / 24) as u8, 255]
        });
        let (dw, dh) = fit_dimensions(w, h, Quality::Hd.max_width());
        assert_eq!((dw, dh), (1920, 1260));
        let scaler = Scaler::new(w as usize, h as usize, dw as usize, dh as usize);
        let mut temp = Vec::new();
        let mut out = Vec::new();
        scaler.run(&src, &mut temp, &mut out);
        assert_eq!(out.len(), (dw * dh * 3) as usize);
        assert!(out.chunks_exact(3).any(|p| p != [0, 0, 0]));
        // Aspect ratio is preserved to within one pixel.
        let src_ratio = w as f64 / h as f64;
        let dst_ratio = dw as f64 / dh as f64;
        assert!((src_ratio - dst_ratio).abs() < 0.002, "{src_ratio} vs {dst_ratio}");
    }

    #[test]
    fn jpeg_roundtrip_all_qualities() {
        // Low-saturation synthetic UI-ish image (text-like bars + gradient) so
        // that even 4:2:0 stays well within tolerance.
        let (w, h) = (320u32, 200u32);
        let src = rgba_from_fn(w, h, |x, y| {
            let checker = if ((x / 10) + (y / 10)) % 2 == 0 { 18 } else { 0 };
            let text_bar = if (y % 23) < 3 && x > 20 && x < 300 && (x / 7 + y / 23) % 5 != 0 {
                60
            } else {
                0
            };
            let r = (200 - (x / 4) as i32 + checker).clamp(0, 255) as u8;
            let g = (205 - (y / 4) as i32 + checker).clamp(0, 255) as u8;
            let b = (210 - ((x + y) / 8) as i32 - text_bar).clamp(0, 255) as u8;
            [r, g, b, 255]
        });

        for quality in Quality::ALL {
            let mut processor = FrameProcessor::new(quality);
            let image = RgbaImage::from_raw(w, h, src.clone()).expect("image buffer");
            let outcome = processor.process(&image).expect("encode works");
            let (jpeg, width, height) = match outcome {
                ProcessOutcome::Changed {
                    jpeg,
                    width,
                    height,
                    ..
                } => (jpeg, width, height),
                ProcessOutcome::Unchanged { .. } => panic!("first frame must be Changed"),
            };
            // 320 <= every cap, so no downscale and no upscale.
            assert_eq!((width, height), (w, h));
            assert!(jpeg.starts_with(&[0xFF, 0xD8]), "JPEG SOI missing");
            assert!(jpeg.len() > 2000, "suspiciously small JPEG: {}", jpeg.len());
            let jpeg_len = jpeg.len();

            let mut emitter = FrameEmitter::new();
            let frame = emitter.emit(jpeg, width, height);
            assert_eq!(frame.seq, 1);
            let decoded = decode_jpeg(&frame).expect("roundtrip decode");
            assert_eq!((decoded.width, decoded.height), (w as usize, h as usize));
            assert_eq!(decoded.rgba.len(), (w * h * 4) as usize);
            // Compare decoded RGB with the source RGB.
            let expected_rgb: Vec<u8> = src
                .chunks_exact(4)
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            let decoded_rgb: Vec<u8> = decoded
                .rgba
                .chunks_exact(4)
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            let mean = mean_abs_diff(&expected_rgb, &decoded_rgb);
            assert!(
                mean < 4.0,
                "{quality:?}: mean abs diff {mean:.2} too high ({} bytes)",
                jpeg_len
            );
            // Alpha is always opaque.
            assert!(decoded.rgba.chunks_exact(4).all(|p| p[3] == 255));
        }
    }

    #[test]
    fn change_detection_heartbeat_and_seq_are_consistent() {
        let (w, h) = (96u32, 64u32);
        let first = rgba_from_fn(w, h, |x, y| [x as u8, y as u8, 100, 255]);
        let mut changed = first.clone();
        changed[(10 * w as usize + 10) * 4] ^= 0xFF;

        let mut processor = FrameProcessor::new(Quality::Hd);
        let mut emitter = FrameEmitter::new();
        let img1 = RgbaImage::from_raw(w, h, first.clone()).unwrap();
        let out1 = processor.process(&img1).unwrap();
        let (jpeg, fw, fh) = match out1 {
            ProcessOutcome::Changed {
                jpeg,
                width,
                height,
                ..
            } => (jpeg, width, height),
            _ => panic!("first frame should be Changed"),
        };
        let frame1 = emitter.emit(jpeg, fw, fh);
        assert_eq!(frame1.seq, 1);
        assert_eq!((frame1.width, frame1.height), (w, h));
        assert!(frame1.jpeg.len() > 500);

        // Identical frame: skipped, nothing new to build.
        let img2 = RgbaImage::from_raw(w, h, first.clone()).unwrap();
        assert!(matches!(
            processor.process(&img2).unwrap(),
            ProcessOutcome::Unchanged { .. }
        ));

        // Heartbeat reuses the exact last JPEG bytes and keeps seq increasing.
        let beat = emitter.heartbeat().unwrap();
        assert_eq!(beat.seq, 2);
        assert_eq!(beat.jpeg, frame1.jpeg);
        assert_eq!((beat.width, beat.height), (w, h));

        // A one-pixel change is detected and encoded again.
        let img3 = RgbaImage::from_raw(w, h, changed.clone()).unwrap();
        match processor.process(&img3).unwrap() {
            ProcessOutcome::Changed {
                jpeg,
                width,
                height,
                ..
            } => {
                let frame3 = emitter.emit(jpeg, width, height);
                assert_eq!(frame3.seq, 3);
                assert_ne!(frame3.jpeg, frame1.jpeg);
            }
            _ => panic!("changed frame should be re-encoded"),
        }

        // Re-processing the same changed pixels → Unchanged again.
        let img4 = RgbaImage::from_raw(w, h, changed).unwrap();
        assert!(matches!(
            processor.process(&img4).unwrap(),
            ProcessOutcome::Unchanged { .. }
        ));
    }

    #[test]
    fn downward_resize_happens_for_hd_and_smooth_but_not_for_original() {
        // A 2400x1200 synthetic frame (larger than the HD cap) is actually
        // downscaled for Smooth/HD and kept at source size for Original.
        let (w, h) = (2400u32, 1200u32);
        let src = rgba_from_fn(w, h, |x, y| [(x / 10) as u8, (y / 5) as u8, 80, 255]);
        let image = RgbaImage::from_raw(w, h, src).unwrap();
        let expectations = [
            (Quality::Smooth, (1280u32, 640u32)),
            (Quality::Hd, (1920, 960)),
            (Quality::Original, (2400, 1200)),
        ];
        for (quality, dims) in expectations {
            let mut processor = FrameProcessor::new(quality);
            let outcome = processor.process(&image).unwrap();
            let (jpeg, width, height) = match outcome {
                ProcessOutcome::Changed {
                    jpeg,
                    width,
                    height,
                    ..
                } => (jpeg, width, height),
                _ => panic!("first frame should be Changed"),
            };
            assert_eq!((width, height), dims, "{quality:?}");
            let mut emitter = FrameEmitter::new();
            let frame = emitter.emit(jpeg, width, height);
            let decoded = decode_jpeg(&frame).unwrap();
            assert_eq!((decoded.width as u32, decoded.height as u32), dims);
        }
    }

    #[test]
    fn decode_jpeg_reports_chinese_errors_for_bad_input() {
        let empty = ScreenFrame {
            seq: 1,
            width: 10,
            height: 10,
            jpeg: Vec::new(),
            captured_at: Instant::now(),
        };
        let err = decode_jpeg(&empty).unwrap_err();
        assert!(err.contains("JPEG"), "unexpected error: {err}");

        let garbage = ScreenFrame {
            seq: 2,
            width: 10,
            height: 10,
            jpeg: vec![0x00, 0x11, 0x22, 0x33, 0xFF],
            captured_at: Instant::now(),
        };
        let err = decode_jpeg(&garbage).unwrap_err();
        assert!(err.contains("JPEG"), "unexpected error: {err}");

        // Valid JPEG but the declared frame dimensions do not match.
        let src = rgba_from_fn(64, 32, |x, _| [x as u8, 0, 0, 255]);
        let mut out = Vec::new();
        let encoder = Encoder::new(&mut out, 85);
        encoder
            .encode(&src, 64, 32, ColorType::Rgb)
            .expect("test jpeg");
        let wrong = ScreenFrame {
            seq: 3,
            width: 64,
            height: 31,
            jpeg: out,
            captured_at: Instant::now(),
        };
        let err = decode_jpeg(&wrong).unwrap_err();
        assert!(err.contains("尺寸"), "unexpected error: {err}");
    }

    #[test]
    fn decode_jpeg_handles_grayscale_and_cmyk_sources_as_rgba() {
        let (w, h) = (48u16, 24u16);
        let gray: Vec<u8> = (0..w as usize * h as usize)
            .map(|i| (i * 255 / (w as usize * h as usize - 1)) as u8)
            .collect();
        let mut gray_jpeg = Vec::new();
        let encoder = Encoder::new(&mut gray_jpeg, 90);
        encoder
            .encode(&gray, w, h, ColorType::Luma)
            .expect("luma jpeg");
        let frame = ScreenFrame {
            seq: 1,
            width: w as u32,
            height: h as u32,
            jpeg: gray_jpeg,
            captured_at: Instant::now(),
        };
        let decoded = decode_jpeg(&frame).expect("grayscale decode");
        assert_eq!(decoded.rgba.len(), w as usize * h as usize * 4);
        // Grayscale: R == G == B and alpha opaque; the ramp is preserved.
        assert!(decoded.rgba.chunks_exact(4).all(|p| p[0] == p[1] && p[1] == p[2] && p[3] == 255));
        assert!(decoded.rgba[0] < 8);
        assert!(decoded.rgba[(w as usize * h as usize - 1) * 4] > 247);

        // 4-channel CMYK input: zune-jpeg converts it to RGBA, tight packing
        // and opaque alpha must hold regardless of the colour values.
        let cmyk: Vec<u8> = (0..w as usize * h as usize)
            .flat_map(|i| {
                let v = (i % 251) as u8;
                [v, v.wrapping_add(30), v.wrapping_add(60), 20]
            })
            .collect();
        let mut cmyk_jpeg = Vec::new();
        let encoder = Encoder::new(&mut cmyk_jpeg, 85);
        encoder
            .encode(&cmyk, w, h, ColorType::Cmyk)
            .expect("cmyk jpeg");
        let frame = ScreenFrame {
            seq: 2,
            width: w as u32,
            height: h as u32,
            jpeg: cmyk_jpeg,
            captured_at: Instant::now(),
        };
        let decoded = decode_jpeg(&frame).expect("cmyk decode");
        assert_eq!(decoded.rgba.len(), w as usize * h as usize * 4);
        assert!(decoded.rgba.chunks_exact(4).all(|p| p[3] == 255));
    }

    #[test]
    fn decode_output_is_tightly_packed_for_odd_dimensions() {
        for (w, h) in [(17u16, 13u16), (1, 1), (31, 9)] {
            let rgb: Vec<u8> = (0..w as usize * h as usize * 3)
                .map(|i| (i * 37 % 256) as u8)
                .collect();
            let mut jpeg = Vec::new();
            let encoder = Encoder::new(&mut jpeg, 88);
            encoder.encode(&rgb, w, h, ColorType::Rgb).expect("jpeg");
            let frame = ScreenFrame {
                seq: 1,
                width: w as u32,
                height: h as u32,
                jpeg,
                captured_at: Instant::now(),
            };
            let decoded = decode_jpeg(&frame).expect("decode odd frame");
            assert_eq!(decoded.width, w as usize);
            assert_eq!(decoded.height, h as usize);
            assert_eq!(decoded.rgba.len(), w as usize * h as usize * 4);
        }
    }

    #[test]
    fn decode_jpeg_accepts_unknown_frame_dimensions_from_the_header() {
        // The net layer publishes remote frames as ScreenFrame { width: 0,
        // height: 0, jpeg, .. } because only JPEG bytes travel on the wire.
        // Zero dimensions mean "unknown": the size must come from the JPEG
        // header, and only two non-zero, mismatching dimensions are an error.
        let (w, h) = (64u16, 32u16);
        let rgb: Vec<u8> = (0..w as usize * h as usize * 3)
            .map(|i| (i * 29 % 256) as u8)
            .collect();
        let mut jpeg = Vec::new();
        let encoder = Encoder::new(&mut jpeg, 88);
        encoder.encode(&rgb, w, h, ColorType::Rgb).expect("test jpeg");

        for (declared_w, declared_h) in [(0u32, 0u32), (0, 999), (999, 0)] {
            let frame = ScreenFrame {
                seq: 1,
                width: declared_w,
                height: declared_h,
                jpeg: jpeg.clone(),
                captured_at: Instant::now(),
            };
            let decoded = decode_jpeg(&frame).expect("unknown dims decode from header");
            assert_eq!((decoded.width, decoded.height), (w as usize, h as usize));
            assert_eq!(decoded.rgba.len(), w as usize * h as usize * 4);
        }

        // Both declared and non-zero, but wrong: reject.
        let wrong = ScreenFrame {
            seq: 2,
            width: w as u32,
            height: h as u32 + 1,
            jpeg,
            captured_at: Instant::now(),
        };
        assert!(decode_jpeg(&wrong).is_err());
    }

    #[test]
    fn parallel_scaler_matches_sequential_output_byte_for_byte() {
        // 640x400 -> 384x240 (the HD aspect ratio) with a pattern that has
        // both gradients and sharp edges.  The row-split parallel path must be
        // bit-identical to the single-threaded path for every thread count.
        let (sw, sh) = (640u32, 400u32);
        let (dw, dh) = (384u32, 240u32);
        let src = rgba_from_fn(sw, sh, |x, y| {
            let stripe = if (x / 7 + y / 11) % 3 == 0 { 60 } else { 0 };
            let r = ((x * 255 / (sw - 1)).min(200) + stripe).min(255) as u8;
            let g = (y * 255 / (sh - 1)) as u8;
            let b = if (x + y) % 17 < 2 { 250 } else { 30 };
            [r, g, b, 255]
        });
        let scaler = Scaler::new(sw as usize, sh as usize, dw as usize, dh as usize);
        let mut seq_temp = Vec::new();
        let mut seq_out = Vec::new();
        scaler.run_with_threads(&src, &mut seq_temp, &mut seq_out, 1);
        assert_eq!(seq_out.len(), (dw * dh * 3) as usize);
        assert!(seq_out.iter().any(|&v| v != seq_out[0]));

        for threads in [2usize, 3, 4, 8] {
            let mut temp = Vec::new();
            let mut out = Vec::new();
            scaler.run_with_threads(&src, &mut temp, &mut out, threads);
            assert_eq!(out, seq_out, "parallel output differs (threads={threads})");
            assert_eq!(temp, seq_temp, "parallel temp differs (threads={threads})");
        }
    }

    #[test]
    fn rgba_to_rgb_parallel_slices_match_the_sequential_conversion() {
        // Directly exercise the chunked converter used by the Original tier.
        let pixels = 20_003usize; // odd count, last chunk is short
        let src: Vec<u8> = (0..pixels * 4).map(|i| (i * 13 % 251) as u8).collect();
        let mut expected = vec![0u8; pixels * 3];
        rgba_to_rgb_slice(&src, &mut expected);
        for chunk_pixels in [pixels.div_ceil(2), pixels.div_ceil(3), pixels.div_ceil(4)] {
            let mut out = vec![0u8; pixels * 3];
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for (src_chunk, out_chunk) in src
                    .chunks(chunk_pixels * 4)
                    .zip(out.chunks_mut(chunk_pixels * 3))
                {
                    handles.push(scope.spawn(move || rgba_to_rgb_slice(src_chunk, out_chunk)));
                }
                for handle in handles {
                    handle.join().unwrap();
                }
            });
            assert_eq!(out, expected, "chunk_pixels={chunk_pixels}");
        }
    }
}
