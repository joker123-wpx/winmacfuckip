//! OS-independent helpers shared by the macOS and Windows input backends.
//!
//! Everything in this module is pure (no FFI, no OS calls, no sleeping), so it
//! can be unit-tested on any host without ever moving the real mouse or typing
//! on the real keyboard.

use super::types::Modifiers;

/// Hard cap on the number of characters processed for one `InputEvent::Text`.
/// Matches the protocol-level limit (`net::protocol::MAX_INPUT_TEXT_CHARS`).
pub(crate) const MAX_TEXT_CHARS: usize = 4096;

/// egui reports wheel input in points, with a default of 40 points per wheel
/// line (`InputOptions::line_scroll_speed` on native). One notch therefore
/// becomes exactly one wheel line on both operating systems.
pub(crate) const SCROLL_POINTS_PER_LINE: f32 = 40.0;

/// Upper bound on wheel lines emitted for a single `Scroll` event. Keeps a
/// hostile/buggy delta (e.g. `1e30`) from turning into a huge scroll jump or an
/// overflowing integer conversion.
const MAX_SCROLL_LINES_PER_EVENT: f32 = 50.0;

/// Portable modifier bits (see [`Modifiers`]). Backends translate these to
/// their native keys/flags. (Windows maps the portable flags directly.)
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MOD_SHIFT: u8 = 1 << 0;
/// `Modifiers::primary`: Command on macOS, Ctrl on Windows.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MOD_PRIMARY: u8 = 1 << 1;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MOD_ALT: u8 = 1 << 2;
/// `Modifiers::control`: Ctrl on macOS (separate from Command) and also Ctrl
/// on Windows (where it aliases `primary`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MOD_CONTROL: u8 = 1 << 3;

/// Convert portable modifiers into a compact bit set.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn modifier_bits(m: &Modifiers) -> u8 {
    let mut bits = 0u8;
    if m.shift {
        bits |= MOD_SHIFT;
    }
    if m.primary {
        bits |= MOD_PRIMARY;
    }
    if m.alt {
        bits |= MOD_ALT;
    }
    if m.control {
        bits |= MOD_CONTROL;
    }
    bits
}

/// True when automation/dry-run mode is active (`MIRA_INPUT_DRY_RUN=1`).
///
/// In dry-run mode no monitor is looked up and no OS input is ever generated,
/// so the network layer can be exercised on headless machines or while a human
/// is using the computer.
pub(crate) fn dry_run() -> bool {
    std::env::var_os("MIRA_INPUT_DRY_RUN").is_some_and(|value| value.to_str() == Some("1"))
}

/// Geometry of the shared monitor in the coordinate space used by the OS
/// injection API: global display points on macOS (origin at the primary
/// display's top-left; secondary displays may have negative origins) and
/// physical pixels on Windows (virtual-screen coordinates, also possibly
/// negative).
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MonitorGeometry {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl MonitorGeometry {
    /// Build from xcap's `x()/y()/width()/height()`. Returns `None` for a
    /// degenerate (zero-sized) monitor, which can never be mapped sensibly.
    pub(crate) fn new(x: i32, y: i32, width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            x: f64::from(x),
            y: f64::from(y),
            width: f64::from(width),
            height: f64::from(height),
        })
    }

    /// Map normalized `0.0..=1.0` coordinates (relative to the monitor's
    /// top-left corner) to OS coordinates. Both axes are clamped to `[0, 1]`
    /// and rounded to whole units; `(1.0, 1.0)` lands on the monitor's last
    /// addressable coordinate, not one past its edge. Non-finite inputs
    /// (NaN / ±infinity) are clamped to the top-left / nearest edge instead of
    /// panicking or producing an invalid coordinate.
    pub(crate) fn map_normalized(&self, nx: f32, ny: f32) -> (f64, f64) {
        let nx = unit_clamped(nx);
        let ny = unit_clamped(ny);
        let span_x = (self.width - 1.0).max(0.0);
        let span_y = (self.height - 1.0).max(0.0);
        (
            (self.x + nx * span_x).round(),
            (self.y + ny * span_y).round(),
        )
    }
}

fn unit_clamped(value: f32) -> f64 {
    if value.is_nan() {
        0.0
    } else {
        f64::from(value).clamp(0.0, 1.0)
    }
}

/// Converts egui-style scroll deltas in points into whole wheel lines.
///
/// Positive `dy` means scroll up and positive `dx` means scroll right (the
/// portable convention frozen in [`super::types::InputEvent::Scroll`]). Deltas
/// smaller than one line (trackpad / smooth scrolling) accumulate across calls
/// so slow scrolling is not lost, and each axis keeps its own remainder.
/// Non-finite inputs are ignored and huge inputs are clamped; this never
/// panics.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ScrollAccumulator {
    acc_x: f32,
    acc_y: f32,
}

impl ScrollAccumulator {
    /// Feed one event's deltas; returns whole lines to emit for `(x, y)`,
    /// positive = right / up. The remainder is kept for the next call.
    pub(crate) fn push(&mut self, dx: f32, dy: f32) -> (i32, i32) {
        let (lines_x, rest_x) = split_axis(self.acc_x, dx);
        let (lines_y, rest_y) = split_axis(self.acc_y, dy);
        self.acc_x = rest_x;
        self.acc_y = rest_y;
        (lines_x, lines_y)
    }
}

fn split_axis(acc: f32, delta: f32) -> (i32, f32) {
    let delta = if delta.is_finite() { delta } else { 0.0 };
    let total = (acc + delta / SCROLL_POINTS_PER_LINE)
        .clamp(-MAX_SCROLL_LINES_PER_EVENT, MAX_SCROLL_LINES_PER_EVENT);
    let whole = total.trunc();
    let rest = (total - whole).clamp(-1.0, 1.0);
    // `whole` is integral and within ±50, so the cast cannot overflow.
    (whole as i32, rest)
}

/// One piece of literal text after newline/tab/control handling.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextSegment<'a> {
    /// Printable text to inject as Unicode characters (never contains control
    /// characters, `\n`, `\r` or `\t`).
    Text(&'a str),
    /// A line break; backends send a real Enter/Return key press.
    Enter,
    /// A tab character; backends send a real Tab key press.
    Tab,
}

/// Split literal text into injectable segments.
///
/// * `\n`, `\r\n` and lone `\r` each become a single [`TextSegment::Enter`]
///   (a real Return key press, not a literal control character).
/// * `\t` becomes a real Tab key press.
/// * Other control characters (NUL, ESC, DEL, C0/C1 controls) are dropped: they
///   must never reach the remote application as raw characters.
/// * At most [`MAX_TEXT_CHARS`] input characters are processed; everything
///   after the cap is ignored.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
pub(crate) fn text_segments(text: &str) -> Vec<TextSegment<'_>> {
    let mut out: Vec<TextSegment<'_>> = Vec::new();
    let mut start: Option<usize> = None;
    let mut end = 0usize;
    let mut consumed = 0usize;
    let mut chars = text.char_indices().peekable();

    while consumed < MAX_TEXT_CHARS {
        let Some((idx, ch)) = chars.next() else {
            break;
        };
        consumed += 1;
        end = idx + ch.len_utf8();
        match ch {
            '\r' => {
                flush_text(&mut out, text, &mut start, idx);
                // Treat CRLF as one line break.
                if let Some(&(_, '\n')) = chars.peek() {
                    chars.next();
                    end = idx + 2;
                }
                out.push(TextSegment::Enter);
            }
            '\n' => {
                flush_text(&mut out, text, &mut start, idx);
                out.push(TextSegment::Enter);
            }
            '\t' => {
                flush_text(&mut out, text, &mut start, idx);
                out.push(TextSegment::Tab);
            }
            c if c.is_control() => {
                // Drop the control character; surrounding text stays intact.
                flush_text(&mut out, text, &mut start, idx);
            }
            _ => {
                if start.is_none() {
                    start = Some(idx);
                }
            }
        }
    }
    flush_text(&mut out, text, &mut start, end);
    out
}

fn flush_text<'a>(
    out: &mut Vec<TextSegment<'a>>,
    text: &'a str,
    start: &mut Option<usize>,
    end: usize,
) {
    if let Some(s) = start.take() {
        if s < end {
            out.push(TextSegment::Text(&text[s..end]));
        }
    }
}

/// Split `s` into chunks of at most `max_units` UTF-16 code units each.
///
/// Used for `CGEventKeyboardSetUnicodeString`, which truncates longer strings
/// (20 units is the documented-safe size). With `max_units >= 2` a surrogate
/// pair is never split across chunks. Returns an empty vector for an empty
/// string.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn utf16_chunks(s: &str, max_units: usize) -> Vec<Vec<u16>> {
    let mut out: Vec<Vec<u16>> = Vec::new();
    if max_units == 0 {
        return out;
    }
    let mut cur: Vec<u16> = Vec::with_capacity(max_units.min(64));
    let mut buf = [0u16; 2];
    for ch in s.chars() {
        let units = ch.encode_utf16(&mut buf);
        if !cur.is_empty() && cur.len() + units.len() > max_units {
            out.push(std::mem::take(&mut cur));
            cur.reserve(max_units.min(64));
        }
        for &unit in units.iter() {
            if cur.len() >= max_units {
                out.push(std::mem::take(&mut cur));
                cur.reserve(max_units.min(64));
            }
            cur.push(unit);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------------------
// Test support shared by the backend test modules
// ---------------------------------------------------------------------------

/// Serializes tests that read or mutate `MIRA_INPUT_DRY_RUN` (the environment
/// is process-global while Rust tests run in parallel).
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Sets an environment variable and restores the previous value on drop.
#[cfg(test)]
pub(crate) struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

#[cfg(test)]
impl EnvGuard {
    pub(crate) fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

#[cfg(test)]
impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// Compile-time proof that a type can be held across `.await` points in a
/// multi-threaded tokio task.
#[cfg(test)]
pub(crate) fn assert_send<T: Send>() {}

/// Every [`KeyCode`] variant, so backend tests can prove full mapping coverage.
#[cfg(test)]
pub(crate) const ALL_KEYCODES: &[KeyCode] = &[
    KeyCode::A, KeyCode::B, KeyCode::C, KeyCode::D, KeyCode::E, KeyCode::F, KeyCode::G,
    KeyCode::H, KeyCode::I, KeyCode::J, KeyCode::K, KeyCode::L, KeyCode::M, KeyCode::N,
    KeyCode::O, KeyCode::P, KeyCode::Q, KeyCode::R, KeyCode::S, KeyCode::T, KeyCode::U,
    KeyCode::V, KeyCode::W, KeyCode::X, KeyCode::Y, KeyCode::Z, KeyCode::Num0, KeyCode::Num1,
    KeyCode::Num2, KeyCode::Num3, KeyCode::Num4, KeyCode::Num5, KeyCode::Num6, KeyCode::Num7,
    KeyCode::Num8, KeyCode::Num9, KeyCode::F1, KeyCode::F2, KeyCode::F3, KeyCode::F4, KeyCode::F5,
    KeyCode::F6, KeyCode::F7, KeyCode::F8, KeyCode::F9, KeyCode::F10, KeyCode::F11, KeyCode::F12,
    KeyCode::Escape, KeyCode::Tab, KeyCode::Backspace, KeyCode::Enter, KeyCode::Space,
    KeyCode::Delete, KeyCode::Insert, KeyCode::Home, KeyCode::End, KeyCode::PageUp,
    KeyCode::PageDown, KeyCode::ArrowUp, KeyCode::ArrowDown, KeyCode::ArrowLeft,
    KeyCode::ArrowRight, KeyCode::Minus, KeyCode::Equal, KeyCode::LeftBracket,
    KeyCode::RightBracket, KeyCode::Backslash, KeyCode::Semicolon, KeyCode::Quote,
    KeyCode::Comma, KeyCode::Period, KeyCode::Slash, KeyCode::Backtick, KeyCode::CapsLock,
    KeyCode::PrintScreen, KeyCode::ScrollLock, KeyCode::Pause, KeyCode::ContextMenu,
];

#[cfg(test)]
use super::types::KeyCode;

#[cfg(test)]
mod tests {
    use super::*;

    fn full_modifiers() -> Modifiers {
        Modifiers {
            shift: true,
            primary: true,
            alt: true,
            control: true,
        }
    }

    #[test]
    fn modifier_bits_map_each_portable_flag() {
        let none = Modifiers::default();
        assert_eq!(modifier_bits(&none), 0);

        let only = |m: Modifiers| modifier_bits(&m);
        assert_eq!(
            only(Modifiers { shift: true, ..none }),
            MOD_SHIFT
        );
        assert_eq!(
            only(Modifiers { primary: true, ..none }),
            MOD_PRIMARY
        );
        assert_eq!(only(Modifiers { alt: true, ..none }), MOD_ALT);
        assert_eq!(
            only(Modifiers { control: true, ..none }),
            MOD_CONTROL
        );
        assert_eq!(
            modifier_bits(&full_modifiers()),
            MOD_SHIFT | MOD_PRIMARY | MOD_ALT | MOD_CONTROL
        );
        // Each portable flag owns a distinct bit; primary and control stay
        // separate here (only Windows aliases them, in its own mapping).
        assert_eq!(
            [MOD_SHIFT, MOD_PRIMARY, MOD_ALT, MOD_CONTROL]
                .iter()
                .fold(0u8, |a, b| a | b),
            0b1111
        );
    }

    #[test]
    fn geometry_maps_normalized_coordinates_into_monitor() {
        // Primary display at the origin, 1512x982 points (Retina logical size).
        let g = MonitorGeometry::new(0, 0, 1512, 982).unwrap();
        assert_eq!(g.map_normalized(0.0, 0.0), (0.0, 0.0));
        assert_eq!(g.map_normalized(1.0, 1.0), (1511.0, 981.0));
        assert_eq!(g.map_normalized(0.5, 0.5), (756.0, 491.0));
        assert_eq!(g.map_normalized(0.25, 0.75), (378.0, 736.0));

        // Secondary display to the left of the primary: negative origin.
        let left = MonitorGeometry::new(-1920, -180, 1920, 1080).unwrap();
        assert_eq!(left.map_normalized(0.0, 0.0), (-1920.0, -180.0));
        assert_eq!(left.map_normalized(1.0, 1.0), (-1.0, 899.0));
        // -1920 + 0.5 * (1920 - 1) = -960.5; round half away from zero gives -961.
        assert_eq!(left.map_normalized(0.5, 0.5), (-961.0, 360.0));
        assert_eq!(left.map_normalized(0.0, 1.0), (-1920.0, 899.0));

        // Display below/right of the primary (mixed signs).
        let right = MonitorGeometry::new(1512, -900, 2560, 1440).unwrap();
        assert_eq!(right.map_normalized(0.0, 0.0), (1512.0, -900.0));
        assert_eq!(right.map_normalized(1.0, 1.0), (4071.0, 539.0));
        let p = right.map_normalized(0.5, 0.5);
        assert!(p.0 >= 1512.0 && p.0 <= 4071.0);
        assert!(p.1 >= -900.0 && p.1 <= 539.0);
    }

    #[test]
    fn geometry_clamps_out_of_range_and_non_finite_inputs() {
        let g = MonitorGeometry::new(100, 200, 1920, 1080).unwrap();
        let tl = (100.0, 200.0);
        let br = (2019.0, 1279.0);
        // Out-of-range values clamp to the monitor instead of leaving it.
        assert_eq!(g.map_normalized(-3.0, 2.0), (tl.0, br.1));
        assert_eq!(g.map_normalized(1.5, 0.0), (br.0, tl.1));
        assert_eq!(g.map_normalized(2.0, 9.0), br);
        assert_eq!(g.map_normalized(-0.0001, 1.0001), (tl.0, br.1));
        // NaN and infinities never panic and stay inside the monitor.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for bad_y in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let (x, y) = g.map_normalized(bad, bad_y);
                assert!((tl.0..=br.0).contains(&x), "x={x} for {bad:?}");
                assert!((tl.1..=br.1).contains(&y), "y={y} for {bad_y:?}");
                assert!(x.is_finite() && y.is_finite());
            }
        }
        assert_eq!(g.map_normalized(f32::NAN, f32::NAN), tl);
        assert_eq!(g.map_normalized(f32::INFINITY, f32::NEG_INFINITY), (br.0, tl.1));
        // A 1x1 monitor collapses to its single coordinate.
        let tiny = MonitorGeometry::new(-5, 7, 1, 1).unwrap();
        assert_eq!(tiny.map_normalized(0.0, 0.0), (-5.0, 7.0));
        assert_eq!(tiny.map_normalized(1.0, 1.0), (-5.0, 7.0));
        assert_eq!(tiny.map_normalized(0.5, 0.5), (-5.0, 7.0));
        // Zero-sized monitors are rejected.
        assert!(MonitorGeometry::new(0, 0, 0, 1080).is_none());
        assert!(MonitorGeometry::new(0, 0, 1920, 0).is_none());
    }

    #[test]
    fn scroll_maps_positive_to_up_and_right_in_whole_lines() {
        let mut s = ScrollAccumulator::default();
        // One wheel notch = 40 points = one line.
        assert_eq!(s.push(0.0, 40.0), (0, 1));
        assert_eq!(s.push(0.0, -40.0), (0, -1));
        assert_eq!(s.push(40.0, 0.0), (1, 0));
        assert_eq!(s.push(-40.0, 0.0), (-1, 0));
        assert_eq!(s.push(80.0, 120.0), (2, 3));
        assert_eq!(s.push(-120.0, -80.0), (-3, -2));
    }

    #[test]
    fn scroll_accumulates_fractions_and_keeps_axes_independent() {
        let mut s = ScrollAccumulator::default();
        // 20 points = half a line: nothing yet, remainder is kept.
        assert_eq!(s.push(0.0, 20.0), (0, 0));
        assert_eq!(s.push(0.0, 20.0), (0, 1));
        // The previous event's remainder is gone, so the next half line is kept.
        assert_eq!(s.push(0.0, 20.0), (0, 0));
        assert_eq!(s.push(0.0, 19.0), (0, 0));
        assert_eq!(s.push(0.0, 1.0), (0, 1));
        // Horizontal accumulation does not disturb vertical remainder.
        assert_eq!(s.push(30.0, 0.0), (0, 0));
        assert_eq!(s.push(10.0, 0.0), (1, 0));
        assert_eq!(s.push(0.0, 20.0), (0, 0));
        assert_eq!(s.push(0.0, 20.0), (0, 1));
        // Reversing direction nets against the remainder.
        assert_eq!(s.push(0.0, -20.0), (0, 0));
        assert_eq!(s.push(0.0, 20.0), (0, 0));
    }

    #[test]
    fn scroll_never_panics_on_odd_values() {
        let mut s = ScrollAccumulator::default();
        for bad in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            f32::MIN,
            1e30,
            -1e30,
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
            0.0,
            -0.0,
            0.1,
            -0.1,
        ] {
            let (x, y) = s.push(bad, bad);
            assert!(x.abs() <= 50, "x={x} for {bad:?}");
            assert!(y.abs() <= 50, "y={y} for {bad:?}");
            let (x, y) = s.push(bad, -bad);
            assert!(x.abs() <= 50, "x={x} for {bad:?}");
            assert!(y.abs() <= 50, "y={y} for {bad:?}");
        }
        // Non-finite deltas contribute nothing at all.
        let mut clean = ScrollAccumulator::default();
        assert_eq!(clean.push(f32::NAN, f32::INFINITY), (0, 0));
        assert_eq!(clean.push(0.0, 40.0), (0, 1));
        // Huge finite deltas are capped rather than overflowing.
        let mut huge = ScrollAccumulator::default();
        assert_eq!(huge.push(1e30, 1e30), (50, 50));
        assert_eq!(huge.push(-1e30, -1e30), (-50, -50));
        // A large value followed by a small one must not have left a giant
        // residual behind.
        assert_eq!(huge.push(0.0, 0.0), (0, 0));
    }

    #[test]
    fn text_segments_keep_unicode_and_turn_newlines_into_enter() {
        assert_eq!(text_segments(""), Vec::<TextSegment<'_>>::new());
        assert_eq!(
            text_segments("hello"),
            vec![TextSegment::Text("hello")]
        );
        assert_eq!(
            text_segments("你好，世界！"),
            vec![TextSegment::Text("你好，世界！")]
        );
        assert_eq!(
            text_segments("emoji 😀👍🏽 ok"),
            vec![TextSegment::Text("emoji 😀👍🏽 ok")]
        );
        assert_eq!(
            text_segments("a\nb"),
            vec![
                TextSegment::Text("a"),
                TextSegment::Enter,
                TextSegment::Text("b")
            ]
        );
        // CRLF is a single Enter, lone CR too.
        assert_eq!(
            text_segments("a\r\nb\rc"),
            vec![
                TextSegment::Text("a"),
                TextSegment::Enter,
                TextSegment::Text("b"),
                TextSegment::Enter,
                TextSegment::Text("c")
            ]
        );
        assert_eq!(
            text_segments("\n\n"),
            vec![TextSegment::Enter, TextSegment::Enter]
        );
        assert_eq!(
            text_segments("\r\n\r\n"),
            vec![TextSegment::Enter, TextSegment::Enter]
        );
        assert_eq!(
            text_segments("line1\nline2\n"),
            vec![
                TextSegment::Text("line1"),
                TextSegment::Enter,
                TextSegment::Text("line2"),
                TextSegment::Enter
            ]
        );
        // Tabs become real Tab key presses.
        assert_eq!(
            text_segments("a\tb"),
            vec![
                TextSegment::Text("a"),
                TextSegment::Tab,
                TextSegment::Text("b")
            ]
        );
    }

    #[test]
    fn text_segments_drop_control_characters_without_losing_neighbours() {
        assert_eq!(
            text_segments("a\0b\u{1b}c\u{7f}d"),
            vec![
                TextSegment::Text("a"),
                TextSegment::Text("b"),
                TextSegment::Text("c"),
                TextSegment::Text("d")
            ]
        );
        assert_eq!(text_segments("\0\u{1b}\u{7f}"), Vec::<TextSegment<'_>>::new());
        // No Text segment may ever contain a control character.
        for seg in text_segments("ok\0\u{1}\t\u{1b}\n\u{7f}end") {
            if let TextSegment::Text(s) = seg {
                assert!(!s.chars().any(char::is_control), "control char in {s:?}");
            }
        }
    }

    #[test]
    fn text_is_capped_at_max_chars_without_breaking_unicode() {
        let ascii = "a".repeat(MAX_TEXT_CHARS + 100);
        let segs = text_segments(&ascii);
        assert_eq!(segs.len(), 1);
        let TextSegment::Text(s) = segs[0] else {
            panic!("expected text segment");
        };
        assert_eq!(s.chars().count(), MAX_TEXT_CHARS);
        assert_eq!(s.len(), MAX_TEXT_CHARS);

        // Multi-byte and astral characters count as one char each; the slice
        // must stay on a UTF-8 boundary.
        let mixed: String = "你😀a".repeat(MAX_TEXT_CHARS);
        let segs = text_segments(&mixed);
        let total: usize = segs
            .iter()
            .map(|seg| match seg {
                TextSegment::Text(s) => s.chars().count(),
                _ => 0,
            })
            .sum();
        assert_eq!(total, MAX_TEXT_CHARS);
        for seg in segs {
            if let TextSegment::Text(s) = seg {
                assert!(s.chars().all(|c| c == '你' || c == '😀' || c == 'a'));
            }
        }

        // The cap also applies when special characters are interleaved.
        let with_newlines = "ab\n".repeat(MAX_TEXT_CHARS);
        let segs = text_segments(&with_newlines);
        let chars: usize = segs
            .iter()
            .map(|seg| match seg {
                TextSegment::Text(s) => s.chars().count(),
                TextSegment::Enter | TextSegment::Tab => 1,
            })
            .sum();
        assert!(chars <= MAX_TEXT_CHARS);
        assert!(chars >= MAX_TEXT_CHARS - 2);
    }

    #[test]
    fn utf16_chunks_respect_limit_and_surrogate_pairs() {
        assert!(utf16_chunks("", 20).is_empty());
        let ascii = "abcdefghijklmnopqrstuvwxyz0123456789";
        let chunks = utf16_chunks(ascii, 20);
        assert_eq!(chunks.len(), 2);
        assert!(chunks.iter().all(|c| c.len() <= 20));
        let joined: Vec<u16> = chunks.iter().flatten().copied().collect();
        assert_eq!(String::from_utf16(&joined).unwrap(), ascii);

        // Emoji are two UTF-16 units and must never be split from their
        // partner, even when the 20-unit boundary falls right on them.
        let emoji = "😀".repeat(25);
        let chunks = utf16_chunks(&emoji, 20);
        assert!(chunks.iter().all(|c| c.len() <= 20 && c.len() % 2 == 0));
        let joined: Vec<u16> = chunks.iter().flatten().copied().collect();
        assert_eq!(String::from_utf16(&joined).unwrap(), emoji);
        assert_eq!(chunks[0].len(), 20);

        // Mixed CJK (1 unit) + emoji (2 units).
        let mixed = format!("你好😀{}", "测试abc😀".repeat(10));
        let chunks = utf16_chunks(&mixed, 20);
        assert!(chunks.iter().all(|c| c.len() <= 20));
        let joined: Vec<u16> = chunks.iter().flatten().copied().collect();
        assert_eq!(String::from_utf16(&joined).unwrap(), mixed);
        // Each chunk must itself be valid UTF-16 (no dangling surrogate).
        for chunk in &chunks {
            assert!(String::from_utf16(chunk).is_ok(), "split surrogate pair");
        }
    }

    #[test]
    fn all_keycodes_list_is_complete() {
        // 26 letters + 10 digits + 12 F-keys + 11 navigation/edit + 4 arrows
        // + 11 punctuation + 5 lock/system keys = 79.
        assert_eq!(ALL_KEYCODES.len(), 79);
        let mut seen = std::collections::HashSet::new();
        for key in ALL_KEYCODES {
            assert!(seen.insert(format!("{key:?}")), "duplicate {key:?}");
        }
        assert_eq!(seen.len(), 79);
    }

    #[test]
    fn dry_run_flag_recognises_only_explicit_one() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::set("MIRA_INPUT_DRY_RUN", "1");
        assert!(dry_run());
        drop(_guard);
        let _guard = EnvGuard::set("MIRA_INPUT_DRY_RUN", "0");
        assert!(!dry_run());
        drop(_guard);
        let _guard = EnvGuard::set("MIRA_INPUT_DRY_RUN", "true");
        assert!(!dry_run());
    }
}
