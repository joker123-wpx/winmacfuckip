//! macOS input backend: CoreGraphics `CGEvent` injection plus the Accessibility
//! (TCC) permission flow.
//!
//! Why a small native FFI layer instead of `enigo` 0.6.1:
//! * `enigo` decides between moved/dragged mouse events from
//!   `NSEvent::pressedMouseButtons()` (physical button state), so a synthetic
//!   press → move → release drag is not reliably delivered as a drag.
//! * `enigo`'s `location()` mixes `NSEvent::mouseLocation()` points with
//!   `CGDisplay::main().pixels_high()` (pixels on Retina), which gives wrong
//!   absolute coordinates on scaled displays.
//! * `enigo` posts an acknowledged-buggy vertical scroll (`wheel1` receives 0)
//!   and cannot attach per-event modifier flags to a mouse press.
//! * We must not sleep between events (high-rate injection) and must never
//!   leave a modifier or mouse button stuck when a step fails or the session
//!   drops mid-drag; that state is easiest to own here.
//!
//! Coordinates: `CGEvent` mouse locations are global display *points* with the
//! origin at the primary display's top-left; secondary displays may start at
//! negative coordinates. xcap's `Monitor::x()/y()/width()/height()` on macOS
//! come from `CGDisplayBounds` and are in the same point space, so normalized
//! coordinates map directly onto the shared monitor.
//!
//! Note: posting events is only permitted after the user grants Accessibility
//! permission (System Settings → Privacy & Security → Accessibility). Event
//! creation works without it; permission is checked in `apply`, never in
//! `new`, so a viewer can still see frames before granting control.

use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use super::common::{
    self, dry_run, modifier_bits, MonitorGeometry, ScrollAccumulator, TextSegment, MOD_ALT,
    MOD_CONTROL, MOD_PRIMARY, MOD_SHIFT,
};
use super::types::{InputEvent, KeyCode, Modifiers, MouseButton};
use super::InputPermission;

// ---------------------------------------------------------------------------
// User-presentable errors
// ---------------------------------------------------------------------------

/// Returned by `apply` while Accessibility permission is missing. Kept short
/// and actionable because the network layer surfaces it as a Notice.
pub(crate) const PERMISSION_DENIED_MESSAGE: &str = "尚未授予辅助功能权限：请在 系统设置 → 隐私与安全性 → 辅助功能 中允许 Mira（或启动它的终端）";

/// System Settings deep link for the Accessibility privacy pane.
const ACCESSIBILITY_PANE_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

fn invalid_monitor_message(monitor_index: usize, count: usize) -> String {
    format!("无效的显示器序号 {monitor_index}：当前只检测到 {count} 台显示器")
}

// ---------------------------------------------------------------------------
// CoreGraphics / ApplicationServices / CoreFoundation FFI
// ---------------------------------------------------------------------------

type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;
type CFDictionaryRef = *const c_void;
type CFAllocatorRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

// Constants from <CoreGraphics/CGEventTypes.h> and <IOKit/hidsystem/IOLLEvent.h>
// (the NX_* values that CGEventType / CGEventFlags are defined in terms of).
const CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
const CG_HID_EVENT_TAP: u32 = 0;
const CG_SCROLL_UNIT_LINE: u32 = 1;

const CG_MOUSE_BUTTON_LEFT: u32 = 0;
const CG_MOUSE_BUTTON_RIGHT: u32 = 1;
const CG_MOUSE_BUTTON_CENTER: u32 = 2;

const EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const EVENT_LEFT_MOUSE_UP: u32 = 2;
const EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const EVENT_RIGHT_MOUSE_UP: u32 = 4;
const EVENT_MOUSE_MOVED: u32 = 5;
const EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
const EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const EVENT_OTHER_MOUSE_UP: u32 = 26;
const EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;

const FIELD_MOUSE_EVENT_NUMBER: u32 = 0;
const FIELD_MOUSE_CLICK_STATE: u32 = 1;
const FIELD_MOUSE_BUTTON_NUMBER: u32 = 3;
const FIELD_MOUSE_DELTA_X: u32 = 4;
const FIELD_MOUSE_DELTA_Y: u32 = 5;

/// `kCGEventFlagMaskShift` | `NX_DEVICELSHIFTKEYMASK` (left Shift).
const FLAG_SHIFT: u64 = 0x0002_0000 | 0x0000_0002;
/// `kCGEventFlagMaskControl` | `NX_DEVICELCTLKEYMASK` (left Control).
const FLAG_CONTROL: u64 = 0x0004_0000 | 0x0000_0001;
/// `kCGEventFlagMaskAlternate` | `NX_DEVICELALTKEYMASK` (left Option).
const FLAG_ALT: u64 = 0x0008_0000 | 0x0000_0020;
/// `kCGEventFlagMaskCommand` | `NX_DEVICELCMDKEYMASK` (left Command).
const FLAG_COMMAND: u64 = 0x0010_0000 | 0x0000_0008;

// A complete key tap (down + up) is synthetic; no sleep is needed because
// CGEventPost enqueues events in order onto the HID event stream.

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceCreate(state_id: i32) -> CGEventSourceRef;
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(
        source: CGEventSourceRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventKeyboardSetUnicodeString(
        event: CGEventRef,
        string_length: usize,
        unicode_string: *const u16,
    );
    fn CGPreflightPostEventAccess() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    static kCFBooleanTrue: *const c_void;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

// ---------------------------------------------------------------------------
// Permission
// ---------------------------------------------------------------------------

/// Pure decision used by [`permission`]: posting input needs the Accessibility
/// TCC grant. `AXIsProcessTrusted` and `CGPreflightPostEventAccess` are two
/// views of that grant; either being true means injection is permitted.
pub(crate) fn permission_from_checks(ax_trusted: bool, post_event_allowed: bool) -> InputPermission {
    if ax_trusted || post_event_allowed {
        InputPermission::Granted
    } else {
        InputPermission::Denied
    }
}

/// Current injection permission. Cheap to call (it is checked on every
/// `apply`, so a grant made while Mira is running takes effect immediately
/// without restarting). Never prompts.
pub(crate) fn permission() -> InputPermission {
    if dry_run() {
        // Dry-run pretends injection is allowed: nothing is ever sent.
        return InputPermission::Granted;
    }
    let ax_trusted = unsafe { AXIsProcessTrusted() };
    let post_event_allowed = unsafe { CGPreflightPostEventAccess() };
    permission_from_checks(ax_trusted, post_event_allowed)
}

/// Prompt for Accessibility access and open the relevant System Settings
/// pane. Only ever called from the UI thread, never from the network task.
///
/// `AXIsProcessTrustedWithOptions` with `kAXTrustedCheckOptionPrompt = true`
/// shows the system prompt; it returns immediately with the current grant
/// state, so this does not block. Opening the pane directly as well means the
/// user can still flip the switch if the prompt was dismissed earlier.
pub(crate) fn request_permission() {
    if permission() == InputPermission::Granted {
        return;
    }
    unsafe {
        let dict = ax_prompt_dictionary();
        if !dict.is_null() {
            let _ = AXIsProcessTrustedWithOptions(dict);
            CFRelease(dict);
        }
    }
    // /usr/bin/open merely hands the URL to LaunchServices and exits; spawning
    // it does not block the UI thread.
    let _ = std::process::Command::new("/usr/bin/open")
        .arg(ACCESSIBILITY_PANE_URL)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// `{ kAXTrustedCheckOptionPrompt: kCFBooleanTrue }` as a +1 CFDictionary.
unsafe fn ax_prompt_dictionary() -> CFDictionaryRef {
    unsafe {
        let key = ptr::addr_of!(kAXTrustedCheckOptionPrompt).cast::<c_void>();
        let value = ptr::addr_of!(kCFBooleanTrue).cast::<c_void>();
        let keys = [key];
        let values = [value];
        CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            ptr::null(),
            ptr::null(),
        )
    }
}

// ---------------------------------------------------------------------------
// Key mapping
// ---------------------------------------------------------------------------

/// A key press on macOS: either one virtual key code or a short chord for PC
/// keys that have no dedicated Mac equivalent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MacKey {
    Code(u16),
    Chord { mods: u8, code: u16 },
}

// Virtual key codes from <Carbon/HIToolbox/Events.h> (ANSI/US layout). KeyTap
// is for shortcuts and physical keys; literal characters (including letters
// under other layouts) are typed through `InputEvent::Text` instead.
const KVK_RETURN: u16 = 0x24;
const KVK_TAB: u16 = 0x30;
const KVK_SPACE: u16 = 0x31;

/// Map every portable [`KeyCode`] to a macOS key press.
///
/// Coverage notes:
/// * `Insert` → Help (0x72), the key at the PC Insert position on Mac
///   keyboards; `Delete` → Forward Delete (0x75); `Backspace` → Delete (0x33).
/// * `PrintScreen` → Cmd+Shift+3, the macOS system screenshot shortcut (Mac
///   keyboards have no Print Screen key).
/// * `Pause` → F15 (0x71), the closest full-size-Mac key.
/// * `ContextMenu` → the dedicated Contextual Menu key (0x6E) that macOS
///   defines for PC keyboards.
/// * `ScrollLock` → `None`: macOS has neither the key nor a system action to
///   substitute, so `apply` returns a short Err naming it.
pub(crate) fn mac_key(key: KeyCode) -> Option<MacKey> {
    use KeyCode::*;
    use MacKey::{Chord, Code};
    Some(match key {
        A => Code(0x00),
        B => Code(0x0B),
        C => Code(0x08),
        D => Code(0x02),
        E => Code(0x0E),
        F => Code(0x03),
        G => Code(0x05),
        H => Code(0x04),
        I => Code(0x22),
        J => Code(0x26),
        K => Code(0x28),
        L => Code(0x25),
        M => Code(0x2E),
        N => Code(0x2D),
        O => Code(0x1F),
        P => Code(0x23),
        Q => Code(0x0C),
        R => Code(0x0F),
        S => Code(0x01),
        T => Code(0x11),
        U => Code(0x20),
        V => Code(0x09),
        W => Code(0x0D),
        X => Code(0x07),
        Y => Code(0x10),
        Z => Code(0x06),
        Num0 => Code(0x1D),
        Num1 => Code(0x12),
        Num2 => Code(0x13),
        Num3 => Code(0x14),
        Num4 => Code(0x15),
        Num5 => Code(0x17),
        Num6 => Code(0x16),
        Num7 => Code(0x1A),
        Num8 => Code(0x1C),
        Num9 => Code(0x19),
        F1 => Code(0x7A),
        F2 => Code(0x78),
        F3 => Code(0x63),
        F4 => Code(0x76),
        F5 => Code(0x60),
        F6 => Code(0x61),
        F7 => Code(0x62),
        F8 => Code(0x64),
        F9 => Code(0x65),
        F10 => Code(0x6D),
        F11 => Code(0x67),
        F12 => Code(0x6F),
        Escape => Code(0x35),
        Tab => Code(KVK_TAB),
        Backspace => Code(0x33),
        Enter => Code(KVK_RETURN),
        Space => Code(KVK_SPACE),
        Delete => Code(0x75),
        Insert => Code(0x72),
        Home => Code(0x73),
        End => Code(0x77),
        PageUp => Code(0x74),
        PageDown => Code(0x79),
        ArrowUp => Code(0x7E),
        ArrowDown => Code(0x7D),
        ArrowLeft => Code(0x7B),
        ArrowRight => Code(0x7C),
        Minus => Code(0x1B),
        Equal => Code(0x18),
        LeftBracket => Code(0x21),
        RightBracket => Code(0x1E),
        Backslash => Code(0x2A),
        Semicolon => Code(0x29),
        Quote => Code(0x27),
        Comma => Code(0x2B),
        Period => Code(0x2F),
        Slash => Code(0x2C),
        Backtick => Code(0x32),
        CapsLock => Code(0x39),
        PrintScreen => Chord {
            mods: MOD_PRIMARY | MOD_SHIFT,
            code: 0x14, // kVK_ANSI_3
        },
        ScrollLock => return None,
        Pause => Code(0x71),     // kVK_F15
        ContextMenu => Code(0x6E), // kVK_ContextualMenu
    })
}

/// Native modifier keys: `(portable bit, virtual key code, event flags)`.
/// Order is press order; releases walk the table in reverse.
const NATIVE_MODS: [(u8, u16, u64); 4] = [
    (MOD_SHIFT, 0x38, FLAG_SHIFT),     // kVK_Shift
    (MOD_CONTROL, 0x3B, FLAG_CONTROL), // kVK_Control
    (MOD_ALT, 0x3A, FLAG_ALT),         // kVK_Option
    (MOD_PRIMARY, 0x37, FLAG_COMMAND), // kVK_Command
];

/// CGEvent flags for the given held portable modifier bits.
pub(crate) fn mod_flags(bits: u8) -> u64 {
    let mut flags = 0u64;
    for &(bit, _, flag) in NATIVE_MODS.iter() {
        if bits & bit != 0 {
            flags |= flag;
        }
    }
    flags
}

/// Modifier key codes held for the given portable modifier bits, in press
/// order. Only needed by tests (injection uses `NATIVE_MODS` directly).
#[cfg(test)]
pub(crate) fn mod_keycodes(bits: u8) -> Vec<u16> {
    NATIVE_MODS
        .iter()
        .filter(|(bit, _, _)| bits & bit != 0)
        .map(|&(_, code, _)| code)
        .collect()
}

// ---------------------------------------------------------------------------
// Scroll / mouse helpers (pure, unit-tested)
// ---------------------------------------------------------------------------

/// Convert whole scroll lines into CoreGraphics `(wheel1, wheel2)` values.
///
/// `lines_x` is positive for "scroll right" and `lines_y` positive for "scroll
/// up" (the portable convention). CoreGraphics `wheel1` (vertical) is positive
/// for scrolling up, but `wheel2` (horizontal) is positive for scrolling
/// LEFT, so a rightward scroll is a negative `wheel2`. Returns `None` when
/// there is nothing to scroll.
pub(crate) fn wheel_axes(lines_x: i32, lines_y: i32) -> Option<(i32, i32)> {
    if lines_x == 0 && lines_y == 0 {
        return None;
    }
    let wheel1 = lines_y.clamp(-32_000, 32_000);
    // Clamp before negating so `i32::MIN` cannot overflow.
    let wheel2 = -lines_x.clamp(-32_000, 32_000);
    Some((wheel1, wheel2))
}

/// `(down event type, up event type, dragged event type, CGMouseButton)`.
pub(crate) fn mouse_event_kinds(button: MouseButton) -> (u32, u32, u32, u32) {
    match button {
        MouseButton::Left => (
            EVENT_LEFT_MOUSE_DOWN,
            EVENT_LEFT_MOUSE_UP,
            EVENT_LEFT_MOUSE_DRAGGED,
            CG_MOUSE_BUTTON_LEFT,
        ),
        MouseButton::Right => (
            EVENT_RIGHT_MOUSE_DOWN,
            EVENT_RIGHT_MOUSE_UP,
            EVENT_RIGHT_MOUSE_DRAGGED,
            CG_MOUSE_BUTTON_RIGHT,
        ),
        MouseButton::Middle => (
            EVENT_OTHER_MOUSE_DOWN,
            EVENT_OTHER_MOUSE_UP,
            EVENT_OTHER_MOUSE_DRAGGED,
            CG_MOUSE_BUTTON_CENTER,
        ),
    }
}

const B_LEFT: u8 = 1 << 0;
const B_RIGHT: u8 = 1 << 1;
const B_MIDDLE: u8 = 1 << 2;

fn button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => B_LEFT,
        MouseButton::Right => B_RIGHT,
        MouseButton::Middle => B_MIDDLE,
    }
}

fn button_index(button: MouseButton) -> usize {
    match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

/// macOS double-click window (seconds) and movement tolerance (points):
/// two presses on the same button within these bounds form a double/triple
/// click, which is reported to apps through `kCGMouseEventClickState`.
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(500);
const DOUBLE_CLICK_DISTANCE: f64 = 4.0;

#[derive(Clone, Copy, Debug, Default)]
struct ClickState {
    last_press: Option<Instant>,
    count: i64,
    x: f64,
    y: f64,
}

/// Advance the click counter for one button press and return the click state
/// to put on the down/up events (1 = single, 2 = double, 3 = triple, wraps).
fn next_click_state(state: &mut ClickState, pos: (f64, f64), now: Instant) -> i64 {
    let repeat = state
        .last_press
        .is_some_and(|last| now.saturating_duration_since(last) <= DOUBLE_CLICK_WINDOW)
        && (pos.0 - state.x).abs() <= DOUBLE_CLICK_DISTANCE
        && (pos.1 - state.y).abs() <= DOUBLE_CLICK_DISTANCE;
    state.count = if repeat {
        (state.count % 3) + 1
    } else {
        1
    };
    state.last_press = Some(now);
    state.x = pos.0;
    state.y = pos.1;
    state.count
}

// ---------------------------------------------------------------------------
// Injector
// ---------------------------------------------------------------------------

/// Platform injector bound to the shared monitor. `Send` so the network layer
/// can keep it across `.await` points in a tokio task (the CGEvent source is
/// stored as a `usize`, and CGEvent posting/releasing is thread-safe).
pub(crate) struct Injector {
    dry_run: bool,
    geometry: MonitorGeometry,
    /// `CGEventSourceRef` stored as `usize` (0 = NULL / default source) so the
    /// struct stays `Send` without an unsafe impl.
    source: usize,
    /// Portable modifier bits currently held down by us.
    mods: u8,
    /// Subset of `mods` held because of the active mouse gesture; released
    /// when the matching button is released (or on Drop).
    mouse_mods: u8,
    /// Buttons pressed through `PointerButton { pressed: true }` and not yet
    /// released (B_LEFT | B_RIGHT | B_MIDDLE).
    buttons_down: u8,
    scroll: ScrollAccumulator,
    last_pos: Option<(f64, f64)>,
    clicks: [ClickState; 3],
    /// Shared `kCGMouseEventNumber` for one press → drags → release sequence,
    /// kept in `1..=i16::MAX` (0 is treated as "no event number" by some apps).
    event_number: i64,
}

impl Injector {
    /// Create an injector for the monitor at xcap index `monitor_index`.
    ///
    /// Deliberately does not require Accessibility permission: the viewer can
    /// still see frames, and `apply` reports the friendly permission error.
    /// With `MIRA_INPUT_DRY_RUN=1` no monitor lookup happens at all.
    pub fn new(monitor_index: usize) -> Result<Self, String> {
        Self::new_with(monitor_index, dry_run())
    }

    fn dry() -> Self {
        Self {
            dry_run: true,
            geometry: MonitorGeometry {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            source: 0,
            mods: 0,
            mouse_mods: 0,
            buttons_down: 0,
            scroll: ScrollAccumulator::default(),
            last_pos: None,
            clicks: [ClickState::default(); 3],
            event_number: 0,
        }
    }

    fn new_with(monitor_index: usize, dry_run: bool) -> Result<Self, String> {
        if dry_run {
            return Ok(Self::dry());
        }
        let monitors = xcap::Monitor::all().map_err(|err| format!("无法读取显示器列表：{err}"))?;
        let count = monitors.len();
        let monitor = monitors
            .get(monitor_index)
            .ok_or_else(|| invalid_monitor_message(monitor_index, count))?;
        let x = monitor
            .x()
            .map_err(|err| format!("无法读取显示器位置：{err}"))?;
        let y = monitor
            .y()
            .map_err(|err| format!("无法读取显示器位置：{err}"))?;
        let width = monitor
            .width()
            .map_err(|err| format!("无法读取显示器尺寸：{err}"))?;
        let height = monitor
            .height()
            .map_err(|err| format!("无法读取显示器尺寸：{err}"))?;
        let geometry = MonitorGeometry::new(x, y, width, height)
            .ok_or_else(|| format!("显示器分辨率无效（{width}×{height}）"))?;
        // A private event source keeps synthetic events independent of the
        // physical keyboard's modifier state. NULL is fine if creation fails.
        let source = unsafe { CGEventSourceCreate(CG_EVENT_SOURCE_STATE_PRIVATE) };
        Ok(Self {
            dry_run: false,
            geometry,
            source: source as usize,
            mods: 0,
            mouse_mods: 0,
            buttons_down: 0,
            scroll: ScrollAccumulator::default(),
            last_pos: None,
            clicks: [ClickState::default(); 3],
            event_number: 0,
        })
    }

    /// Apply one remote event. Errors are short, user-presentable Chinese
    /// strings and never fatal. Safe to call at high rate: no sleeps, no
    /// blocking, minimal allocation.
    pub fn apply(&mut self, event: &InputEvent) -> Result<(), String> {
        if self.dry_run || dry_run() {
            return Ok(());
        }
        // Re-check on every event: the user may grant/revoke Accessibility
        // while the session is live.
        if permission() == InputPermission::Denied {
            return Err(PERMISSION_DENIED_MESSAGE.to_string());
        }
        match event {
            InputEvent::PointerMove { x, y } => {
                let (px, py) = self.geometry.map_normalized(*x, *y);
                self.move_to(px, py)
            }
            InputEvent::PointerButton {
                x,
                y,
                button,
                pressed,
                modifiers,
            } => {
                let (px, py) = self.geometry.map_normalized(*x, *y);
                self.pointer_button(px, py, *button, *pressed, modifiers)
            }
            InputEvent::Scroll { x, y, dx, dy } => {
                let (px, py) = self.geometry.map_normalized(*x, *y);
                self.scroll(px, py, *dx, *dy)
            }
            InputEvent::KeyTap { key, modifiers } => self.key_tap(*key, modifiers),
            InputEvent::Text { text } => self.text(text),
        }
    }

    fn source_ptr(&self) -> CGEventSourceRef {
        self.source as CGEventSourceRef
    }

    fn post(event: CGEventRef) {
        if event.is_null() {
            return;
        }
        unsafe {
            CGEventPost(CG_HID_EVENT_TAP, event);
            // CGEventCreate* returns a +1 reference; posting does not consume it.
            CFRelease(event as *const c_void);
        }
    }

    fn key_event(&self, keycode: u16, down: bool, flags: u64) -> Result<CGEventRef, String> {
        let event = unsafe { CGEventCreateKeyboardEvent(self.source_ptr(), keycode, down) };
        if event.is_null() {
            return Err("无法创建键盘事件".to_string());
        }
        unsafe { CGEventSetFlags(event, flags) };
        Ok(event)
    }

    // ---- modifiers -------------------------------------------------------

    /// Press all modifier bits in `bits` that are not already held. Returns
    /// the bits that were newly pressed. On failure, anything pressed by this
    /// call is released again before returning the error.
    fn press_mods(&mut self, bits: u8) -> Result<u8, String> {
        let mut added = 0u8;
        for &(bit, keycode, _) in NATIVE_MODS.iter() {
            if bits & bit == 0 || self.mods & bit != 0 {
                continue;
            }
            let new_mods = self.mods | bit;
            match self.key_event(keycode, true, mod_flags(new_mods)) {
                Ok(event) => {
                    self.mods = new_mods;
                    added |= bit;
                    Self::post(event);
                }
                Err(err) => {
                    self.release_mods(added);
                    return Err(err);
                }
            }
        }
        Ok(added)
    }

    /// Release the given modifier bits (those actually held). State is always
    /// cleared even if an event cannot be created, so bits are never
    /// reported as held when we could not have pressed them.
    fn release_mods(&mut self, bits: u8) {
        for &(bit, keycode, _) in NATIVE_MODS.iter().rev() {
            if bits & bit != 0 && self.mods & bit != 0 {
                self.mods &= !bit;
                if let Ok(event) = self.key_event(keycode, false, mod_flags(self.mods)) {
                    Self::post(event);
                }
            }
        }
    }

    /// Release modifiers held for the active mouse gesture.
    fn release_mouse_mods(&mut self) {
        let held = self.mouse_mods;
        self.mouse_mods = 0;
        if held != 0 {
            self.release_mods(held);
        }
    }

    // ---- keyboard --------------------------------------------------------

    /// One complete key tap (down then up) for a virtual key code, carrying
    /// the currently held modifier flags on both events.
    fn tap_keycode(&mut self, code: u16) -> Result<(), String> {
        let flags = mod_flags(self.mods);
        let down = self.key_event(code, true, flags)?;
        Self::post(down);
        let up = self.key_event(code, false, flags)?;
        Self::post(up);
        Ok(())
    }

    fn key_tap(&mut self, key: KeyCode, modifiers: &Modifiers) -> Result<(), String> {
        let Some(native) = mac_key(key) else {
            return Err(format!(
                "macOS 不支持按键 {key:?}：该键盘没有对应的按键"
            ));
        };
        let extra = modifier_bits(modifiers);
        let added = self.press_mods(extra)?;
        // The closure result is captured, and every modifier pressed here is
        // released below even if the tap fails, so nothing is left stuck.
        let result = match native {
            MacKey::Code(code) => self.tap_keycode(code),
            MacKey::Chord { mods, code } => match self.press_mods(mods) {
                Ok(added_chord) => {
                    let result = self.tap_keycode(code);
                    self.release_mods(added_chord);
                    result
                }
                Err(err) => Err(err),
            },
        };
        self.release_mods(added);
        result
    }

    fn text(&mut self, text: &str) -> Result<(), String> {
        // `text_segments` enforces the MAX_TEXT_CHARS cap and turns newlines
        // and tabs into real key presses.
        for segment in common::text_segments(text) {
            match segment {
                TextSegment::Enter => self.tap_keycode(KVK_RETURN)?,
                TextSegment::Tab => self.tap_keycode(KVK_TAB)?,
                TextSegment::Text(s) => {
                    // CGEventKeyboardSetUnicodeString truncates to ~20 units,
                    // so post chunks of at most 20 UTF-16 code units. Each
                    // event uses virtual key 0 and carries no modifier flags,
                    // making the text independent of the remote keyboard layout
                    // and of physically held modifiers.
                    for chunk in common::utf16_chunks(s, 20) {
                        let event = self.key_event(0, true, 0)?;
                        unsafe {
                            CGEventKeyboardSetUnicodeString(
                                event,
                                chunk.len(),
                                chunk.as_ptr(),
                            );
                        }
                        Self::post(event);
                    }
                }
            }
        }
        Ok(())
    }

    // ---- mouse -----------------------------------------------------------

    /// Post a mouse-moved / mouse-dragged event to `(px, py)` (already mapped
    /// into global display points) unless the pointer is already known to be
    /// exactly there. While a button is held we emit the matching `*Dragged`
    /// event type so drags work in every app.
    fn move_to(&mut self, px: f64, py: f64) -> Result<(), String> {
        if self.last_pos == Some((px, py)) {
            return Ok(());
        }
        let (event_type, button) = if self.buttons_down & B_LEFT != 0 {
            (EVENT_LEFT_MOUSE_DRAGGED, CG_MOUSE_BUTTON_LEFT)
        } else if self.buttons_down & B_RIGHT != 0 {
            (EVENT_RIGHT_MOUSE_DRAGGED, CG_MOUSE_BUTTON_RIGHT)
        } else if self.buttons_down & B_MIDDLE != 0 {
            (EVENT_OTHER_MOUSE_DRAGGED, CG_MOUSE_BUTTON_CENTER)
        } else {
            (EVENT_MOUSE_MOVED, CG_MOUSE_BUTTON_LEFT)
        };
        let event = unsafe {
            CGEventCreateMouseEvent(
                self.source_ptr(),
                event_type,
                CGPoint { x: px, y: py },
                button,
            )
        };
        if event.is_null() {
            return Err("无法创建鼠标移动事件".to_string());
        }
        let (dx, dy) = match self.last_pos {
            Some((lx, ly)) => ((px - lx).round() as i64, (py - ly).round() as i64),
            None => (0, 0),
        };
        unsafe {
            CGEventSetIntegerValueField(event, FIELD_MOUSE_DELTA_X, dx);
            CGEventSetIntegerValueField(event, FIELD_MOUSE_DELTA_Y, dy);
            if self.buttons_down & B_MIDDLE != 0
                && self.buttons_down & (B_LEFT | B_RIGHT) == 0
            {
                CGEventSetIntegerValueField(event, FIELD_MOUSE_BUTTON_NUMBER, 2);
            }
            // Drag events continue the click sequence started by the press:
            // some apps read the click state / event number on drags too.
            if self.buttons_down != 0 {
                let idx = if self.buttons_down & B_LEFT != 0 {
                    0
                } else if self.buttons_down & B_RIGHT != 0 {
                    1
                } else {
                    2
                };
                CGEventSetIntegerValueField(
                    event,
                    FIELD_MOUSE_EVENT_NUMBER,
                    self.event_number,
                );
                CGEventSetIntegerValueField(
                    event,
                    FIELD_MOUSE_CLICK_STATE,
                    self.clicks[idx].count.max(1),
                );
            }
            CGEventSetFlags(event, mod_flags(self.mods));
        }
        Self::post(event);
        self.last_pos = Some((px, py));
        Ok(())
    }

    /// Post one button down or up event at `pos`, updating the held-button
    /// mask and click-state counter for that button.
    fn post_button(&mut self, button: MouseButton, pressed: bool, pos: (f64, f64)) -> Result<(), String> {
        let idx = button_index(button);
        let click_state = if pressed {
            // Start a new click sequence: one event number shared by this
            // down, its drags and its up (1..=i16::MAX, never 0).
            self.event_number = self.event_number % i64::from(i16::MAX) + 1;
            next_click_state(&mut self.clicks[idx], pos, Instant::now())
        } else {
            self.clicks[idx].count.max(1)
        };
        let (down_type, up_type, _, cg_button) = mouse_event_kinds(button);
        let event_type = if pressed { down_type } else { up_type };
        let event = unsafe {
            CGEventCreateMouseEvent(
                self.source_ptr(),
                event_type,
                CGPoint { x: pos.0, y: pos.1 },
                cg_button,
            )
        };
        if event.is_null() {
            return Err("无法创建鼠标按键事件".to_string());
        }
        unsafe {
            // Click state is always set (1 = single click) and the event number
            // is shared with the matching down/up so clicks are never dropped.
            CGEventSetIntegerValueField(event, FIELD_MOUSE_EVENT_NUMBER, self.event_number);
            CGEventSetIntegerValueField(event, FIELD_MOUSE_CLICK_STATE, click_state);
            if matches!(button, MouseButton::Middle) {
                CGEventSetIntegerValueField(event, FIELD_MOUSE_BUTTON_NUMBER, 2);
            }
            CGEventSetFlags(event, mod_flags(self.mods));
        }
        Self::post(event);
        self.last_pos = Some(pos);
        let bit = button_bit(button);
        if pressed {
            self.buttons_down |= bit;
        } else {
            self.buttons_down &= !bit;
        }
        Ok(())
    }

    fn pointer_button(
        &mut self,
        px: f64,
        py: f64,
        button: MouseButton,
        pressed: bool,
        modifiers: &Modifiers,
    ) -> Result<(), String> {
        let pos = (px, py);
        let extra = modifier_bits(modifiers);
        if pressed {
            // Hold this press's modifiers for the whole gesture (Ctrl-click,
            // Shift-click, Shift-drag, ...). Reconcile with whatever an earlier
            // unmatched press left held: release stale bits, press new ones.
            let stale = self.mouse_mods & !extra;
            if stale != 0 {
                self.mouse_mods &= !stale;
                self.release_mods(stale);
            }
            let newly = extra & !self.mouse_mods;
            if newly != 0 {
                match self.press_mods(newly) {
                    Ok(added) => self.mouse_mods |= added,
                    Err(err) => {
                        self.release_mouse_mods();
                        return Err(err);
                    }
                }
            }
            let result = self
                .move_to(px, py)
                .and_then(|()| self.post_button(button, true, pos));
            if let Err(err) = result {
                // Do not leave gesture modifiers held after a failed press.
                self.release_mouse_mods();
                return Err(err);
            }
            Ok(())
        } else {
            // The release event should carry the modifiers that accompany it.
            let newly = extra & !self.mods;
            let added = match self.press_mods(newly) {
                Ok(added) => added,
                Err(err) => {
                    self.release_mouse_mods();
                    return Err(err);
                }
            };
            let result = self
                .move_to(px, py)
                .and_then(|()| self.post_button(button, false, pos));
            if added != 0 {
                self.release_mods(added);
            }
            // The gesture is over: let go of the modifiers held for it. This
            // also runs when the release could not be delivered.
            self.release_mouse_mods();
            result
        }
    }

    fn scroll(&mut self, px: f64, py: f64, dx: f32, dy: f32) -> Result<(), String> {
        self.move_to(px, py)?;
        let (lines_x, lines_y) = self.scroll.push(dx, dy);
        let Some((wheel1, wheel2)) = wheel_axes(lines_x, lines_y) else {
            return Ok(());
        };
        let event = unsafe {
            CGEventCreateScrollWheelEvent2(
                self.source_ptr(),
                CG_SCROLL_UNIT_LINE,
                2,
                wheel1,
                wheel2,
                0,
            )
        };
        if event.is_null() {
            return Err("无法创建滚轮事件".to_string());
        }
        unsafe { CGEventSetFlags(event, mod_flags(self.mods)) };
        Self::post(event);
        Ok(())
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        // A viewer may disconnect or the share may stop mid-drag: release any
        // button still held through PointerButton(pressed=true), plus gesture
        // modifiers, so the remote desktop is never left with a stuck button.
        if !self.dry_run && !dry_run() {
            let pos = self
                .last_pos
                .unwrap_or_else(|| self.geometry.map_normalized(0.5, 0.5));
            let held_buttons = self.buttons_down;
            for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
                if held_buttons & button_bit(button) != 0 {
                    let _ = self.post_button(button, false, pos);
                }
            }
            self.buttons_down = 0;
            let held = self.mods;
            self.mouse_mods = 0;
            if held != 0 {
                self.release_mods(held);
            }
        }
        if self.source != 0 {
            unsafe { CFRelease(self.source as *const c_void) };
            self.source = 0;
        }
    }
}

// ---------------------------------------------------------------------------
// Tests — none of these inject real input (all injection paths use dry-run).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::common::{assert_send, EnvGuard, ALL_KEYCODES, ENV_LOCK};

    fn sample_events() -> Vec<InputEvent> {
        vec![
            InputEvent::PointerMove { x: 0.25, y: 0.75 },
            InputEvent::PointerButton {
                x: 0.5,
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
                button: MouseButton::Left,
                pressed: false,
                modifiers: Modifiers::default(),
            },
            InputEvent::PointerButton {
                x: 0.1,
                y: 0.2,
                button: MouseButton::Right,
                pressed: true,
                modifiers: Modifiers {
                    primary: true,
                    ..Modifiers::default()
                },
            },
            InputEvent::PointerButton {
                x: 0.1,
                y: 0.2,
                button: MouseButton::Middle,
                pressed: false,
                modifiers: Modifiers::default(),
            },
            InputEvent::Scroll {
                x: 0.5,
                y: 0.5,
                dx: 12.0,
                dy: -80.0,
            },
            InputEvent::KeyTap {
                key: KeyCode::C,
                modifiers: Modifiers {
                    primary: true,
                    ..Modifiers::default()
                },
            },
            InputEvent::KeyTap {
                key: KeyCode::PrintScreen,
                modifiers: Modifiers::default(),
            },
            InputEvent::Text {
                text: "你好，Mira 😀\nsecond line\tend".to_string(),
            },
        ]
    }

    #[test]
    fn injector_and_public_wrapper_are_send() {
        assert_send::<Injector>();
        assert_send::<crate::input::InputInjector>();
    }

    #[test]
    fn every_keycode_maps_except_scroll_lock() {
        assert_eq!(ALL_KEYCODES.len(), 79);
        for &key in ALL_KEYCODES {
            let mapped = mac_key(key);
            if key == KeyCode::ScrollLock {
                assert!(mapped.is_none(), "ScrollLock has no macOS equivalent");
            } else {
                assert!(mapped.is_some(), "{key:?} should map on macOS");
            }
        }
        // Spot-check the physical layout table (US ANSI virtual key codes).
        let code = |key| match mac_key(key) {
            Some(MacKey::Code(c)) => c,
            other => panic!("{key:?} -> {other:?}"),
        };
        assert_eq!(code(KeyCode::A), 0x00);
        assert_eq!(code(KeyCode::S), 0x01);
        assert_eq!(code(KeyCode::Z), 0x06);
        assert_eq!(code(KeyCode::C), 0x08);
        assert_eq!(code(KeyCode::Q), 0x0C);
        assert_eq!(code(KeyCode::W), 0x0D);
        assert_eq!(code(KeyCode::Num1), 0x12);
        assert_eq!(code(KeyCode::Num0), 0x1D);
        assert_eq!(code(KeyCode::Minus), 0x1B);
        assert_eq!(code(KeyCode::Equal), 0x18);
        assert_eq!(code(KeyCode::LeftBracket), 0x21);
        assert_eq!(code(KeyCode::RightBracket), 0x1E);
        assert_eq!(code(KeyCode::Backslash), 0x2A);
        assert_eq!(code(KeyCode::Semicolon), 0x29);
        assert_eq!(code(KeyCode::Quote), 0x27);
        assert_eq!(code(KeyCode::Comma), 0x2B);
        assert_eq!(code(KeyCode::Period), 0x2F);
        assert_eq!(code(KeyCode::Slash), 0x2C);
        assert_eq!(code(KeyCode::Backtick), 0x32);
        assert_eq!(code(KeyCode::Escape), 0x35);
        assert_eq!(code(KeyCode::Tab), 0x30);
        assert_eq!(code(KeyCode::Space), 0x31);
        assert_eq!(code(KeyCode::Backspace), 0x33);
        assert_eq!(code(KeyCode::Enter), 0x24);
        assert_eq!(code(KeyCode::Delete), 0x75);
        assert_eq!(code(KeyCode::Insert), 0x72);
        assert_eq!(code(KeyCode::Home), 0x73);
        assert_eq!(code(KeyCode::End), 0x77);
        assert_eq!(code(KeyCode::PageUp), 0x74);
        assert_eq!(code(KeyCode::PageDown), 0x79);
        assert_eq!(code(KeyCode::ArrowUp), 0x7E);
        assert_eq!(code(KeyCode::ArrowDown), 0x7D);
        assert_eq!(code(KeyCode::ArrowLeft), 0x7B);
        assert_eq!(code(KeyCode::ArrowRight), 0x7C);
        assert_eq!(code(KeyCode::CapsLock), 0x39);
        assert_eq!(code(KeyCode::Pause), 0x71);
        assert_eq!(code(KeyCode::ContextMenu), 0x6E);
        let fkeys: Vec<u16> = [
            KeyCode::F1, KeyCode::F2, KeyCode::F3, KeyCode::F4, KeyCode::F5, KeyCode::F6,
            KeyCode::F7, KeyCode::F8, KeyCode::F9, KeyCode::F10, KeyCode::F11, KeyCode::F12,
        ]
        .into_iter()
        .map(code)
        .collect();
        assert_eq!(
            fkeys,
            vec![0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F]
        );
        // PrintScreen is the macOS screenshot chord Cmd+Shift+3.
        assert_eq!(
            mac_key(KeyCode::PrintScreen),
            Some(MacKey::Chord {
                mods: MOD_PRIMARY | MOD_SHIFT,
                code: 0x14
            })
        );
    }

    #[test]
    fn modifier_flags_and_keycodes_map_per_portable_flag() {
        assert_eq!(mod_flags(0), 0);
        assert!(mod_keycodes(0).is_empty());

        // shift → Shift
        assert_eq!(mod_flags(MOD_SHIFT), FLAG_SHIFT);
        assert_eq!(mod_flags(MOD_SHIFT), 0x0002_0002);
        assert_eq!(mod_keycodes(MOD_SHIFT), vec![0x38]);

        // primary → Command on macOS
        assert_eq!(mod_flags(MOD_PRIMARY), FLAG_COMMAND);
        assert_eq!(mod_flags(MOD_PRIMARY), 0x0010_0008);
        assert_eq!(mod_keycodes(MOD_PRIMARY), vec![0x37]);

        // control → Control, separate from Command
        assert_eq!(mod_flags(MOD_CONTROL), FLAG_CONTROL);
        assert_eq!(mod_flags(MOD_CONTROL), 0x0004_0001);
        assert_eq!(mod_keycodes(MOD_CONTROL), vec![0x3B]);

        // alt → Option
        assert_eq!(mod_flags(MOD_ALT), FLAG_ALT);
        assert_eq!(mod_flags(MOD_ALT), 0x0008_0020);
        assert_eq!(mod_keycodes(MOD_ALT), vec![0x3A]);

        // Combined flags are the OR of the individual bits; all four are
        // distinct macOS keys.
        let all = MOD_SHIFT | MOD_PRIMARY | MOD_ALT | MOD_CONTROL;
        assert_eq!(
            mod_flags(all),
            FLAG_SHIFT | FLAG_COMMAND | FLAG_ALT | FLAG_CONTROL
        );
        let keys = mod_keycodes(all);
        assert_eq!(keys.len(), 4);
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 4, "no duplicate native keys: {keys:?}");

        // Portable Modifiers struct maps through to the same flags.
        let m = Modifiers {
            shift: true,
            primary: true,
            alt: true,
            control: true,
        };
        assert_eq!(mod_flags(modifier_bits(&m)), mod_flags(all));
        assert_eq!(
            mod_flags(modifier_bits(&Modifiers::default())),
            0,
            "no modifiers means no flags"
        );
    }

    #[test]
    fn scroll_lines_map_to_cgevent_wheel_axes() {
        assert_eq!(wheel_axes(0, 0), None);
        // Positive dy = scroll up = positive wheel1.
        assert_eq!(wheel_axes(0, 1), Some((1, 0)));
        assert_eq!(wheel_axes(0, -3), Some((-3, 0)));
        // Positive dx = scroll right = negative wheel2 (CG wheel2 is +left).
        assert_eq!(wheel_axes(1, 0), Some((0, -1)));
        assert_eq!(wheel_axes(-2, 0), Some((0, 2)));
        assert_eq!(wheel_axes(4, -5), Some((-5, -4)));
        // Never overflows for any accumulator output.
        assert_eq!(wheel_axes(50, -50), Some((-50, -50)));
        assert_eq!(wheel_axes(i32::MIN, i32::MAX), Some((32_000, 32_000)));
    }

    #[test]
    fn mouse_buttons_map_to_true_down_up_and_drag_events() {
        assert_eq!(
            mouse_event_kinds(MouseButton::Left),
            (EVENT_LEFT_MOUSE_DOWN, EVENT_LEFT_MOUSE_UP, EVENT_LEFT_MOUSE_DRAGGED, 0)
        );
        assert_eq!(
            mouse_event_kinds(MouseButton::Right),
            (EVENT_RIGHT_MOUSE_DOWN, EVENT_RIGHT_MOUSE_UP, EVENT_RIGHT_MOUSE_DRAGGED, 1)
        );
        assert_eq!(
            mouse_event_kinds(MouseButton::Middle),
            (EVENT_OTHER_MOUSE_DOWN, EVENT_OTHER_MOUSE_UP, EVENT_OTHER_MOUSE_DRAGGED, 2)
        );
        // Down/up are distinct events, never a click shortcut.
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            let (down, up, drag, _) = mouse_event_kinds(button);
            assert_ne!(down, up);
            assert_ne!(down, drag);
            assert_ne!(up, drag);
        }
        assert_eq!(
            [MouseButton::Left, MouseButton::Right, MouseButton::Middle].map(button_bit),
            [B_LEFT, B_RIGHT, B_MIDDLE]
        );
    }

    #[test]
    fn double_click_counter_detects_fast_repeated_presses() {
        let mut st = ClickState::default();
        let t0 = Instant::now();
        assert_eq!(next_click_state(&mut st, (10.0, 10.0), t0), 1);
        // Second press 150 ms later at (almost) the same spot → double click.
        let t1 = t0 + Duration::from_millis(150);
        assert_eq!(next_click_state(&mut st, (11.0, 10.5), t1), 2);
        // Third press soon after → triple click.
        let t2 = t1 + Duration::from_millis(120);
        assert_eq!(next_click_state(&mut st, (10.0, 10.0), t2), 3);
        // Fourth within the window wraps back to a single click.
        let t3 = t2 + Duration::from_millis(120);
        assert_eq!(next_click_state(&mut st, (10.0, 10.0), t3), 1);
        // Slow press resets to single click.
        let t4 = t3 + Duration::from_millis(900);
        assert_eq!(next_click_state(&mut st, (10.0, 10.0), t4), 1);
        // Fast press far away is a single click.
        let t5 = t4 + Duration::from_millis(100);
        assert_eq!(next_click_state(&mut st, (80.0, 90.0), t5), 1);
        // And the next press near that new location is a double click.
        let t6 = t5 + Duration::from_millis(100);
        assert_eq!(next_click_state(&mut st, (81.0, 91.0), t6), 2);
    }

    #[test]
    fn permission_decision_and_error_text() {
        assert_eq!(permission_from_checks(true, true), InputPermission::Granted);
        assert_eq!(permission_from_checks(true, false), InputPermission::Granted);
        assert_eq!(permission_from_checks(false, true), InputPermission::Granted);
        assert_eq!(permission_from_checks(false, false), InputPermission::Denied);
        assert!(PERMISSION_DENIED_MESSAGE.contains("辅助功能权限"));
        assert!(PERMISSION_DENIED_MESSAGE.contains("系统设置"));
        assert!(PERMISSION_DENIED_MESSAGE.contains("隐私与安全性"));
        assert!(ACCESSIBILITY_PANE_URL.contains("Privacy_Accessibility"));
        let msg = invalid_monitor_message(7, 2);
        assert!(msg.contains('7') && msg.contains('2') && msg.contains("显示器"));
    }

    #[test]
    fn permission_is_reported_without_panicking() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Never injects and never prompts: only asks TCC for the current state.
        let p = permission();
        // Visible with `--nocapture`: raw TCC answers for this machine.
        eprintln!(
            "input::permission() = {p:?} (AXIsProcessTrusted={}, CGPreflightPostEventAccess={})",
            unsafe { AXIsProcessTrusted() },
            unsafe { CGPreflightPostEventAccess() }
        );
        assert!(
            matches!(p, InputPermission::Granted | InputPermission::Denied),
            "macOS must report Granted/Denied, got {p:?}"
        );
        // is_available mirrors permission().
        assert_eq!(crate::input::is_available(), p != InputPermission::Denied);
    }

    #[test]
    fn dry_run_new_and_apply_never_touch_the_os() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::set("MIRA_INPUT_DRY_RUN", "1");
        // permission() reports Granted in dry run, even without Accessibility.
        assert_eq!(permission(), InputPermission::Granted);
        assert!(crate::input::is_available());
        // request_permission() is a no-op in dry run (must not open System
        // Settings or show a prompt).
        request_permission();
        // `new` skips the monitor lookup entirely, so even an impossible index
        // succeeds and does not need a display or Accessibility permission.
        let mut injector = Injector::new(usize::MAX).expect("dry-run new must succeed");
        assert!(injector.dry_run);
        assert_eq!(injector.source, 0, "no CGEventSource is created in dry run");
        for event in sample_events() {
            injector
                .apply(&event)
                .unwrap_or_else(|err| panic!("dry-run apply failed for {event:?}: {err}"));
        }
        // Repeats and odd values are harmless too.
        for _ in 0..100 {
            injector
                .apply(&InputEvent::PointerMove { x: f32::NAN, y: -1.0 })
                .expect("dry-run move");
        }
        // Dropping with buttons logically held must not inject or panic.
        injector.buttons_down = B_LEFT | B_MIDDLE;
        injector.mods = MOD_SHIFT;
        drop(injector);
    }

    #[test]
    fn new_resolves_monitor_without_accessibility_permission() {
        // `new` only reads display geometry and creates an event source; it
        // never posts input, so it must succeed even while Accessibility is
        // denied (this test never calls apply). If there is no display at all
        // (headless CI) there is nothing to validate.
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::set("MIRA_INPUT_DRY_RUN", "0");
        let Ok(monitors) = xcap::Monitor::all() else {
            return;
        };
        if monitors.is_empty() {
            return;
        }
        drop(monitors);
        let injector = Injector::new(0).expect("new(0) must not require Accessibility");
        assert!(!injector.dry_run);
        assert!(injector.geometry.width >= 1.0);
        assert!(injector.geometry.height >= 1.0);
        assert!(injector.geometry.x.is_finite() && injector.geometry.y.is_finite());
        // Nothing was pressed, so Drop posts nothing; the event source is
        // simply released.
        assert_eq!(injector.buttons_down, 0);
        assert_eq!(injector.mods, 0);
        drop(injector);
    }

    #[test]
    fn invalid_monitor_index_is_rejected() {
        // Non-dry lookup only enumerates displays; it never injects input.
        // Whether xcap can enumerate here or not, an out-of-range index must
        // produce an Err rather than a panic or a usable injector.
        match Injector::new_with(usize::MAX, false) {
            Ok(_) => panic!("usize::MAX can never be a valid monitor index"),
            Err(err) => {
                assert!(!err.is_empty());
                assert!(err.contains("显示器"), "unexpected error: {err}");
            }
        }
    }

    #[test]
    fn text_cap_and_chunking_do_not_panic_on_large_or_weird_text() {
        // Pure helper checks for the exact text path used by `Injector::text`.
        let huge = "你😀a".repeat(common::MAX_TEXT_CHARS);
        let segments = common::text_segments(&huge);
        let mut total_units = 0usize;
        for seg in segments {
            if let TextSegment::Text(s) = seg {
                for chunk in common::utf16_chunks(s, 20) {
                    assert!(chunk.len() <= 20);
                    total_units += chunk.len();
                }
            }
        }
        assert!(total_units <= common::MAX_TEXT_CHARS * 2);
        for weird in ["\0", "\r\n\r\n", "😀😀😀😀😀😀😀😀😀😀😀", "\t\n\t", "é\u{0301}"] {
            let segments = common::text_segments(weird);
            for seg in segments {
                if let TextSegment::Text(s) = seg {
                    assert!(common::utf16_chunks(s, 20).iter().all(|c| c.len() <= 20));
                }
            }
        }
    }
}
