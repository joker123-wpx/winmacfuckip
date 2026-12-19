//! Real screen-capture probe for Mira's screen media module.
//!
//! Lists the monitors, starts a real capture through the public
//! `mira::media` API for each quality tier, and prints per-frame timings,
//! effective fps, JPEG sizes and decode dimensions.  The last frame of each
//! tier is saved as `/tmp/mira-capture-<tier>.jpg` plus a decoded PNG so the
//! result can be inspected visually.
//!
//! ```text
//! cargo run --example capture_probe -- [options]
//!
//!   --seconds <S>    capture window per quality tier (default 2.0)
//!   --fps <N>        target capture fps (default 30; media clamps to 5..60)
//!   --monitor <N>    zero-based monitor index from the listing (default 0)
//!   --static         do not open the animated test window: measure a static
//!                    screen (change detection skips identical frames, so
//!                    mostly first frame + ~1 s heartbeat are expected)
//!   --bench          run the JPEG sampling / encode / decode microbenchmark
//!                    (4:4:4 vs 4:2:2 vs 4:2:0) and exit
//!   --no-save        do not write sample JPEG/PNG files
//!   --save-dir <D>   output directory for samples (default /tmp)
//!
//! By default a small animated egui window is opened so the captured screen
//! really changes; otherwise the change detector intentionally skips encoding
//! identical frames.  The probe sets `MIRA_CAPTURE_TRACE=1` by default so the
//! worker prints its internal capture / resize / encode breakdown to stderr.
//! ```
//!
//! This example is never part of `cargo test`: it needs a real display and
//! screen-recording permission.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use mira::media::{
    decode_jpeg, list_monitors, start_capture, DecodedFrame, Quality, ScreenFrame,
};
use xcap::image;
use xcap::image::RgbaImage;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Args {
    seconds: f64,
    fps: u32,
    monitor: usize,
    static_mode: bool,
    bench: bool,
    save: bool,
    save_dir: PathBuf,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            seconds: 2.0,
            fps: 30,
            monitor: 0,
            static_mode: false,
            bench: false,
            save: true,
            save_dir: PathBuf::from("/tmp"),
        }
    }
}

const USAGE: &str = "Usage: capture_probe [--seconds S] [--fps N] [--monitor N] [--static] [--bench] [--no-save] [--save-dir DIR] [--help]";

fn parse_args() -> Args {
    let mut args = Args::default();
    let mut argv = std::env::args().skip(1);
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--seconds" => {
                let value = argv.next().unwrap_or_else(|| fail("--seconds needs a value"));
                args.seconds = value
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0 && *v <= 120.0)
                    .unwrap_or_else(|| fail(&format!("invalid --seconds value: {value}")));
            }
            "--fps" => {
                let value = argv.next().unwrap_or_else(|| fail("--fps needs a value"));
                args.fps = value
                    .parse::<u32>()
                    .unwrap_or_else(|_| fail(&format!("invalid --fps value: {value}")));
            }
            "--monitor" => {
                let value = argv.next().unwrap_or_else(|| fail("--monitor needs a value"));
                args.monitor = value
                    .parse::<usize>()
                    .unwrap_or_else(|_| fail(&format!("invalid --monitor value: {value}")));
            }
            "--static" => args.static_mode = true,
            "--bench" => args.bench = true,
            "--no-save" => args.save = false,
            "--save-dir" => {
                let value = argv.next().unwrap_or_else(|| fail("--save-dir needs a value"));
                args.save_dir = PathBuf::from(value);
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => fail(&format!("unknown argument: {other}\n{USAGE}")),
        }
    }
    args
}

fn fail(message: &str) -> ! {
    eprintln!("capture_probe: {message}");
    std::process::exit(2);
}

// ---------------------------------------------------------------------------
// Shared data
// ---------------------------------------------------------------------------

struct Captured {
    seq: u64,
    width: u32,
    height: u32,
    jpeg: Vec<u8>,
    captured_at: Instant,
    received_at: Instant,
}

fn quality_slug(quality: Quality) -> &'static str {
    match quality {
        Quality::Smooth => "smooth",
        Quality::Hd => "hd",
        Quality::Original => "original",
    }
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn main() {
    let args = parse_args();

    if args.bench {
        run_bench(&args);
        return;
    }

    // The worker only prints its per-frame capture/resize/encode breakdown when
    // this is set; default it on for the probe unless the caller chose a value.
    if std::env::var_os("MIRA_CAPTURE_TRACE").is_none() {
        std::env::set_var("MIRA_CAPTURE_TRACE", "1");
    }

    if args.static_mode {
        println!("Mode: static screen (no test window).");
        run_capture_suite(&args);
        return;
    }

    // Animated mode: the egui window runs on the main thread, the probes run on
    // a helper thread so the screen keeps changing while it captures.
    let done = Arc::new(AtomicBool::new(false));
    let background_done = Arc::clone(&done);
    let background_args = args.clone();
    let probe_thread = thread::spawn(move || {
        let _guard = DoneGuard(background_done);
        // Give the test window time to map, paint and settle on screen.
        thread::sleep(Duration::from_millis(900));
        println!("Mode: animated probe window (moving tiles, sweeping bar, text).");
        run_capture_suite(&background_args);
    });

    let ui_done = Arc::clone(&done);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Mira capture probe — animated test pattern")
            .with_inner_size([1120.0, 720.0])
            .with_position([150.0, 100.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "mira-capture-probe",
        options,
        Box::new(move |_cc| {
            Ok(Box::new(AnimApp {
                start: Instant::now(),
                done: ui_done,
            }))
        }),
    );
    if let Err(err) = result {
        eprintln!("animated probe window failed to open: {err}");
    }
    let _ = probe_thread.join();
    println!("\nProbe finished.");
}

/// Sets the close flag even if the probe thread panics, so the UI cannot hang.
struct DoneGuard(Arc<AtomicBool>);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// Animated test window (egui)
// ---------------------------------------------------------------------------

struct AnimApp {
    start: Instant,
    done: Arc<AtomicBool>,
}

impl eframe::App for AnimApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.done.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let t = self.start.elapsed().as_secs_f32();
        egui::CentralPanel::default().show(ui, |ui| {
            let rect = ui.max_rect();
            let painter = ui.painter();
            painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(14, 18, 28));

            // Moving coloured tiles: guarantee that the screen keeps changing.
            let cols = 10;
            let rows = 6;
            for i in 0..cols {
                for j in 0..rows {
                    let fi = i as f32;
                    let fj = j as f32;
                    let phase = t * 2.0 + fi * 0.37 + fj * 0.53;
                    let cx = rect.left()
                        + (fi + 0.5 + 0.40 * phase.sin()) / cols as f32 * rect.width();
                    let cy = rect.top()
                        + (fj + 0.5 + 0.40 * (phase * 1.3).cos()) / rows as f32 * rect.height();
                    let size = 18.0 + 14.0 * (phase * 0.9).sin().abs();
                    let color = egui::Color32::from_rgb(
                        (110.0 + 120.0 * (phase * 1.1).sin().abs()) as u8,
                        (70.0 + 140.0 * (phase * 0.7 + 1.0).sin().abs()) as u8,
                        (150.0 + 100.0 * (phase * 1.7).cos().abs()) as u8,
                    );
                    let tile = egui::Rect::from_center_size(
                        egui::pos2(cx, cy),
                        egui::vec2(size * 1.7, size),
                    );
                    painter.rect_filled(tile, 4.0, color);
                }
            }

            // Header + sweeping bar.
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 24.0, rect.top() + 24.0),
                egui::vec2(rect.width() - 48.0, 52.0),
            );
            painter.rect_filled(bar, 8.0, egui::Color32::from_rgb(24, 28, 40));
            let sweep = (t * 0.65).fract() * (bar.width() - 120.0).max(0.0);
            painter.rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(bar.left() + sweep, bar.top() + 8.0),
                    egui::vec2(100.0, 36.0),
                ),
                6.0,
                egui::Color32::from_rgb(80, 200, 255),
            );

            // Fine text to eyeball crispness at each quality tier.
            painter.text(
                egui::pos2(rect.left() + 32.0, rect.top() + 92.0),
                egui::Align2::LEFT_TOP,
                format!("Mira capture probe — t = {t:.2}s — 1920 高清 0123456789 lil1I|"),
                egui::FontId::monospace(22.0),
                egui::Color32::from_rgb(235, 240, 250),
            );
            painter.text(
                egui::pos2(rect.left() + 32.0, rect.top() + 126.0),
                egui::Align2::LEFT_TOP,
                "The quick brown fox jumps over the lazy dog — 敏捷的棕色狐狸跳过了懒狗。",
                egui::FontId::proportional(20.0),
                egui::Color32::from_rgb(200, 210, 225),
            );
        });
        // Keep animating at display refresh rate.
        ctx.request_repaint();
    }
}

// ---------------------------------------------------------------------------
// Capture suite
// ---------------------------------------------------------------------------

fn run_capture_suite(args: &Args) {
    match list_monitors() {
        Ok(monitors) => {
            println!("Displays detected: {}", monitors.len());
            for info in &monitors {
                println!(
                    "  [{}] {}  {}x{}  primary={}",
                    info.index, info.name, info.width, info.height, info.primary
                );
            }
            if monitors.is_empty() {
                eprintln!("No monitor found; check screen-recording permission.");
                return;
            }
            if args.monitor >= monitors.len() {
                eprintln!(
                    "--monitor {} is out of range (only {} monitor(s) listed)",
                    args.monitor,
                    monitors.len()
                );
                return;
            }
        }
        Err(err) => {
            eprintln!("list_monitors failed: {err}");
            return;
        }
    }
    println!(
        "Target monitor: {}   target fps: {}   window per quality: {:.1}s",
        args.monitor, args.fps, args.seconds
    );

    for quality in Quality::ALL {
        run_one_quality(args, quality);
    }
}

fn run_one_quality(args: &Args, quality: Quality) {
    println!(
        "\n=== {} ({:?}) — quality={}  max_width={:?}  target={} fps  window={:.1}s ===",
        quality.label(),
        quality,
        quality.jpeg_quality(),
        quality.max_width(),
        args.fps,
        args.seconds
    );

    let captured: Arc<Mutex<Vec<Captured>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);

    let started = Instant::now();
    let handle = match start_capture(args.monitor, quality, args.fps, move |frame| {
        let received_at = Instant::now();
        sink.lock().unwrap().push(Captured {
            seq: frame.seq,
            width: frame.width,
            height: frame.height,
            jpeg: frame.jpeg,
            captured_at: frame.captured_at,
            received_at,
        });
    }) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("start_capture failed for {quality:?}: {err}");
            return;
        }
    };

    // Let the capture run for the requested window.
    let window = Duration::from_secs_f64(args.seconds);
    while started.elapsed() < window {
        thread::sleep(Duration::from_millis(10).min(window.saturating_sub(started.elapsed())));
    }
    let was_running_before_stop = handle.is_running();
    let stop_started = Instant::now();
    handle.stop();
    let stop_join_ms = stop_started.elapsed().as_secs_f64() * 1000.0;
    let active_for = started.elapsed().as_secs_f64();

    // The worker (and its callback closure) has ended, so we hold the only Arc.
    let mut frames = match Arc::try_unwrap(captured) {
        Ok(mutex) => mutex.into_inner().unwrap_or_default(),
        Err(shared) => shared
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default(),
    };
    frames.sort_by_key(|frame| frame.seq);

    if frames.is_empty() {
        println!(
            "No frames received in {active_for:.2}s (worker running before stop: {was_running_before_stop})."
        );
        return;
    }

    println!(
        "{:>4} {:>9} {:>9} {:>10} {:>11} {:>9} {:>10}  {}",
        "seq", "t+ms", "gap_ms", "jpeg_KiB", "dims", "decode", "decoded", "note"
    );

    let first_rx = frames[0].received_at;
    let last_rx = frames[frames.len() - 1].received_at;
    let active_span = last_rx.duration_since(first_rx).as_secs_f64();

    let mut prev_rx: Option<Instant> = None;
    let mut prev_jpeg: Option<&[u8]> = None;
    let mut decode_ms_all: Vec<f64> = Vec::new();
    let mut jpeg_sizes: Vec<usize> = Vec::new();
    let mut changed_frames = 0usize;
    let mut repeated_frames = 0usize;
    let mut last_good: Option<(Vec<u8>, DecodedFrame)> = None;
    let mut worst_decode_ms = 0.0f64;

    for frame in &frames {
        let t_ms = frame.received_at.duration_since(first_rx).as_secs_f64() * 1000.0;
        let gap_ms = prev_rx
            .map(|prev| frame.received_at.duration_since(prev).as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        prev_rx = Some(frame.received_at);

        let same_as_prev = prev_jpeg
            .map(|prev| prev == frame.jpeg.as_slice())
            .unwrap_or(false);
        if same_as_prev {
            repeated_frames += 1;
        } else {
            changed_frames += 1;
        }
        prev_jpeg = Some(&frame.jpeg);

        // Decode timing is done after capture, off the capture path, so it
        // cannot steal fps from the worker.
        let screen_frame = ScreenFrame {
            seq: frame.seq,
            width: frame.width,
            height: frame.height,
            jpeg: frame.jpeg.clone(),
            captured_at: frame.captured_at,
        };
        let decode_started = Instant::now();
        let decoded = decode_jpeg(&screen_frame);
        let decode_ms = decode_started.elapsed().as_secs_f64() * 1000.0;
        jpeg_sizes.push(frame.jpeg.len());
        let note = if same_as_prev { "heartbeat (same bytes)" } else { "changed" };
        match decoded {
            Ok(decoded) => {
                let dims_ok = decoded.width == frame.width as usize
                    && decoded.height == frame.height as usize
                    && decoded.rgba.len() == decoded.width * decoded.height * 4;
                decode_ms_all.push(decode_ms);
                worst_decode_ms = worst_decode_ms.max(decode_ms);
                println!(
                    "{:>4} {:>9.1} {:>9.1} {:>10.1} {:>11} {:>7.1}ms {:>5}x{:<5} {}  {}",
                    frame.seq,
                    t_ms,
                    gap_ms,
                    frame.jpeg.len() as f64 / 1024.0,
                    format!("{}x{}", frame.width, frame.height),
                    decode_ms,
                    decoded.width,
                    decoded.height,
                    if dims_ok { "ok" } else { "DIM_MISMATCH" },
                    note
                );
                if dims_ok {
                    last_good = Some((frame.jpeg.clone(), decoded));
                }
            }
            Err(err) => {
                println!(
                    "{:>4} {:>9.1} {:>9.1} {:>10.1} {:>11} {:>7.1}ms {:>10}  {}  DECODE_ERROR: {err}",
                    frame.seq,
                    t_ms,
                    gap_ms,
                    frame.jpeg.len() as f64 / 1024.0,
                    format!("{}x{}", frame.width, frame.height),
                    decode_ms,
                    "-",
                    note
                );
            }
        }
    }

    let n = frames.len();
    let emitted_fps = if n > 1 && active_span > 0.0 {
        (n - 1) as f64 / active_span
    } else {
        0.0
    };
    let mean_fps = n as f64 / active_for.max(1e-6);
    let avg_bytes = jpeg_sizes.iter().sum::<usize>() as f64 / n as f64;
    let min_bytes = jpeg_sizes.iter().copied().min().unwrap_or(0);
    let max_bytes = jpeg_sizes.iter().copied().max().unwrap_or(0);
    let decode_avg = if decode_ms_all.is_empty() {
        0.0
    } else {
        decode_ms_all.iter().sum::<f64>() / decode_ms_all.len() as f64
    };
    let decode_min = decode_ms_all.iter().copied().fold(f64::INFINITY, f64::min);
    let decode_min = if decode_min.is_finite() { decode_min } else { 0.0 };

    println!(
        "summary [{:?}]: frames={n} (changed={changed_frames}, heartbeat={repeated_frames})  active_span={active_span:.2}s  emitted_fps={emitted_fps:.1}  mean_fps={mean_fps:.1}  worker_running_before_stop={was_running_before_stop}  stop_join={stop_join_ms:.2}ms",
        quality
    );
    println!(
        "summary [{:?}]: jpeg avg={:.1} KiB min={:.1} max={:.1}  decode avg={:.2}ms min={:.2}ms worst={:.2}ms  target_fps={}",
        quality,
        avg_bytes / 1024.0,
        min_bytes as f64 / 1024.0,
        max_bytes as f64 / 1024.0,
        decode_avg,
        decode_min,
        worst_decode_ms,
        args.fps
    );
    if args.static_mode && repeated_frames > 0 {
        println!(
            "note: static screen — identical frames are skipped and the cached JPEG is re-sent once per second (heartbeat), which is expected."
        );
    }

    if args.save {
        if let Some((jpeg, decoded)) = last_good {
            save_sample(&args.save_dir, quality, &jpeg, &decoded);
        } else {
            eprintln!("no successfully decoded frame to save for {quality:?}");
        }
    }
}

fn save_sample(dir: &PathBuf, quality: Quality, jpeg: &[u8], decoded: &DecodedFrame) {
    if let Err(err) = std::fs::create_dir_all(dir) {
        eprintln!("could not create {}: {err}", dir.display());
        return;
    }
    let slug = quality_slug(quality);
    let jpg_path = dir.join(format!("mira-capture-{slug}.jpg"));
    match std::fs::write(&jpg_path, jpeg) {
        Ok(()) => println!(
            "saved {} ({} bytes, {}x{})",
            jpg_path.display(),
            jpeg.len(),
            decoded.width,
            decoded.height
        ),
        Err(err) => eprintln!("could not write {}: {err}", jpg_path.display()),
    }
    let png_path = dir.join(format!("mira-capture-{slug}.png"));
    match image::save_buffer(
        &png_path,
        &decoded.rgba,
        decoded.width as u32,
        decoded.height as u32,
        image::ExtendedColorType::Rgba8,
    ) {
        Ok(()) => println!("saved {} (decoded from the JPEG)", png_path.display()),
        Err(err) => eprintln!("could not write {}: {err}", png_path.display()),
    }
}

// ---------------------------------------------------------------------------
// --bench: JPEG sampling / encode / decode microbenchmark
// ---------------------------------------------------------------------------

fn run_bench(args: &Args) {
    println!("== JPEG sampling / encode / decode microbenchmark ==");
    println!(
        "(encode uses the tier's jpeg_quality; resize here uses image::imageops::Triangle just to build the input, the real module uses its own box filter)"
    );

    let mut monitors = match xcap::Monitor::all() {
        Ok(monitors) => monitors,
        Err(err) => {
            eprintln!("xcap::Monitor::all failed: {err}");
            return;
        }
    };
    if args.monitor >= monitors.len() {
        eprintln!("--monitor {} is out of range ({} monitors)", args.monitor, monitors.len());
        return;
    }
    let monitor = monitors.swap_remove(args.monitor);

    // Warm up + measure raw full-resolution capture.
    let mut frame: RgbaImage = match monitor.capture_image() {
        Ok(frame) => frame,
        Err(err) => {
            eprintln!("capture_image failed: {err}");
            return;
        }
    };
    let mut capture_ms = Vec::new();
    for _ in 0..7 {
        let started = Instant::now();
        match monitor.capture_image() {
            Ok(next) => {
                capture_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                frame = next;
            }
            Err(err) => {
                eprintln!("capture_image failed during benchmark: {err}");
                return;
            }
        }
    }
    let (sw, sh) = (frame.width(), frame.height());
    capture_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "raw capture {}x{}: avg {:.1} ms, min {:.1} ms, median {:.1} ms (n={})",
        sw,
        sh,
        capture_ms.iter().sum::<f64>() / capture_ms.len() as f64,
        capture_ms[0],
        capture_ms[capture_ms.len() / 2],
        capture_ms.len()
    );

    // Also time the module's decode on the full-resolution frame path via an
    // encoded JPEG of the size the Original tier would produce.
    let tiers = [
        (Quality::Smooth, fit_local(sw, sh, 1280)),
        (Quality::Hd, fit_local(sw, sh, 1920)),
        (Quality::Original, (sw, sh)),
    ];
    for (quality, (dw, dh)) in tiers {
        let rgb = if (dw, dh) == (sw, sh) {
            rgba_to_rgb_local(frame.as_raw())
        } else {
            let resized = image::imageops::resize(&frame, dw, dh, image::imageops::FilterType::Triangle);
            rgba_to_rgb_local(resized.as_raw())
        };
        println!(
            "\n-- {:?}  {}x{}  q={} --",
            quality,
            dw,
            dh,
            quality.jpeg_quality()
        );
        for (name, sampling) in [
            ("4:4:4", SamplingFactor::F_1_1),
            ("4:2:2", SamplingFactor::F_2_1),
            ("4:2:0", SamplingFactor::F_2_2),
        ] {
            let mut best_encode_ms = f64::INFINITY;
            let mut best_jpeg: Vec<u8> = Vec::new();
            for run in 0..4 {
                let started = Instant::now();
                let mut out = Vec::new();
                let mut encoder = Encoder::new(&mut out, quality.jpeg_quality());
                encoder.set_sampling_factor(sampling);
                if let Err(err) = encoder.encode(&rgb, dw as u16, dh as u16, ColorType::Rgb) {
                    eprintln!("encode failed: {err}");
                    continue;
                }
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                if run > 0 {
                    if ms < best_encode_ms {
                        best_encode_ms = ms;
                        best_jpeg = out;
                    }
                }
            }
            if best_jpeg.is_empty() {
                continue;
            }
            // Decode through the real public API (includes its dimension check).
            let screen_frame = ScreenFrame {
                seq: 1,
                width: dw,
                height: dh,
                jpeg: best_jpeg.clone(),
                captured_at: Instant::now(),
            };
            let mut best_decode_ms = f64::INFINITY;
            let mut decode_ok = false;
            for _ in 0..4 {
                let started = Instant::now();
                match decode_jpeg(&screen_frame) {
                    Ok(decoded) => {
                        let ms = started.elapsed().as_secs_f64() * 1000.0;
                        best_decode_ms = best_decode_ms.min(ms);
                        decode_ok = decoded.width == dw as usize
                            && decoded.height == dh as usize
                            && decoded.rgba.len() == dw as usize * dh as usize * 4;
                    }
                    Err(err) => {
                        eprintln!("decode failed: {err}");
                        break;
                    }
                }
            }
            println!(
                "  {}: encode best {:>6.1} ms   decode best {:>6.1} ms   jpeg {:>7.1} KiB  {}",
                name,
                best_encode_ms,
                best_decode_ms,
                best_jpeg.len() as f64 / 1024.0,
                if decode_ok { "roundtrip ok" } else { "ROUNDTRIP FAILED" }
            );
        }
    }
    println!("\nBenchmark done.");
}

fn fit_local(src_w: u32, src_h: u32, max_width: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || src_w <= max_width {
        return (src_w, src_h);
    }
    (
        max_width,
        (((src_h as u64) * (max_width as u64)) / (src_w as u64)).max(1) as u32,
    )
}

fn rgba_to_rgb_local(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() / 4 * 3);
    for px in src.chunks_exact(4) {
        out.extend_from_slice(&px[..3]);
    }
    out
}
