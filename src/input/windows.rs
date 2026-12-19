//! Windows input backend: `SendInput` (user32) for mouse, wheel and keyboard,
//! including UTF-16 Unicode text.
//!
//! Why a direct `user32` FFI layer instead of `enigo` 0.6.1:
//! * `enigo`'s `move_mouse` normalizes absolute coordinates to the *primary*
//!   display only (`MOUSEEVENTF_ABSOLUTE` without `MOUSEEVENTF_VIRTUALDESK`),
//!   so moving to a secondary monitor (or a monitor with negative virtual
//!   coordinates) lands on the wrong display. We normalize against the whole
//!   virtual desktop with `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`,
//!   which is what xcap's monitor geometry is expressed in.
//! * We need per-event modifiers on mouse presses (Ctrl-click / Shift-drag)
//!   without enigo's own held-key tracking, and true down/up events.
//! * Avoiding the extra crate keeps the dependency surface unchanged: the
//!   handful of user32/kernel32 functions used here are declared directly.
//!
//! Coordinates: xcap reports Windows monitor bounds in physical pixels
//! (`EnumDisplaySettingsW`: `dmPosition`, `dmPelsWidth/Height`). This module
//! makes sure the process is per-monitor DPI aware (harness GUI toolkits such
//! as eframe/winit normally do this at startup; our call is a harmless no-op
//! then) so `SendInput` and `GetSystemMetrics` use the same physical pixel
//! space. `MIRA_INPUT_DRY_RUN=1` skips everything.
//!
//! Permission: Windows needs no special permission for `SendInput`
//! (`NotRequired`). However, UIPI blocks synthetic input to elevated
//! (Administrator) windows unless Mira is elevated too; `SendInput` then
//! returns 0 and `apply` reports a friendly Chinese error.
//!
//! `Injector` is `Send` (it holds only plain data), so the network task can
//! keep it across `.await` points.

use std::mem::size_of;

use super::common::{self, dry_run, MonitorGeometry, ScrollAccumulator, TextSegment};
use super::types::{InputEvent, KeyCode, Modifiers, MouseButton};
use super::InputPermission;

// ---------------------------------------------------------------------------
// Win32 constants (WinUser.h / WinNls.h)
// ---------------------------------------------------------------------------

const INPUT_MOUSE: u32 = 0;
const INPUT_KEYBOARD: u32 = 1;

const MOUSEEVENTF_MOVE: u32 = 0x0001;
const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
const MOUSEEVENTF_HWHEEL: u32 = 0x0100;
const MOUSEEVENTF_WHEEL: u32 = 0x0800;
const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;

const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
const KEYEVENTF_KEYUP: u32 = 0x0002;
const KEYEVENTF_UNICODE: u32 = 0x0004;

/// One wheel notch (`WHEEL_DELTA`): positive `mouseData` with `MOUSEEVENTF_WHEEL`
/// scrolls up; positive with `MOUSEEVENTF_HWHEEL` scrolls right.
const WHEEL_DELTA: i32 = 120;

const SM_XVIRTUALSCREEN: i32 = 76;
const SM_YVIRTUALSCREEN: i32 = 77;
const SM_CXVIRTUALSCREEN: i32 = 78;
const SM_CYVIRTUALSCREEN: i32 = 79;

const MAPVK_VK_TO_VSC: u32 = 0;

/// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` is `(HANDLE)-4`.
const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;

// Virtual-key codes (WinUser.h).
const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_PAUSE: u16 = 0x13;
const VK_CAPITAL: u16 = 0x14;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_SNAPSHOT: u16 = 0x2C;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;
const VK_APPS: u16 = 0x5D;
const VK_F1: u16 = 0x70;
const VK_F12: u16 = 0x7B;
const VK_NUMLOCK: u16 = 0x90;
const VK_SCROLL: u16 = 0x91;
const VK_LSHIFT: u16 = 0xA0;
const VK_LCONTROL: u16 = 0xA2;
const VK_RCONTROL: u16 = 0xA3;
const VK_LMENU: u16 = 0xA4;
const VK_RMENU: u16 = 0xA5;
const VK_OEM_1: u16 = 0xBA; // ;:
const VK_OEM_PLUS: u16 = 0xBB; // =+
const VK_OEM_COMMA: u16 = 0xBC; // ,<
const VK_OEM_MINUS: u16 = 0xBD; // -_
const VK_OEM_PERIOD: u16 = 0xBE; // .>
const VK_OEM_2: u16 = 0xBF; // /?
const VK_OEM_3: u16 = 0xC0; // `~
const VK_OEM_4: u16 = 0xDB; // [{
const VK_OEM_5: u16 = 0xDC; // \|
const VK_OEM_6: u16 = 0xDD; // ]}
const VK_OEM_7: u16 = 0xDE; // '"
const VK_DIVIDE: u16 = 0x6F;

// ---------------------------------------------------------------------------
// user32 FFI
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct MOUSEINPUT {
    dx: i32,
    dy: i32,
    mouse_data: u32,
    dw_flags: u32,
    time: u32,
    dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct KEYBDINPUT {
    w_vk: u16,
    w_scan: u16,
    dw_flags: u32,
    time: u32,
    dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
union INPUT_DATA {
    mi: MOUSEINPUT,
    ki: KEYBDINPUT,
}

/// Win32 `INPUT`: `{ UINT type; union { MOUSEINPUT mi; KEYBDINPUT ki; ... } }`.
/// The union's alignment (8 on 64-bit) introduces 4 bytes of padding after
/// `type`, giving 40 bytes on x86_64 (asserted in tests).
#[repr(C)]
#[derive(Clone, Copy)]
struct INPUT {
    kind: u32,
    data: INPUT_DATA,
}

const EMPTY_INPUT: INPUT = INPUT {
    kind: 0,
    data: INPUT_DATA {
        mi: MOUSEINPUT {
            dx: 0,
            dy: 0,
            mouse_data: 0,
            dw_flags: 0,
            time: 0,
            dw_extra_info: 0,
        },
    },
};

#[link(name = "user32")]
unsafe extern "system" {
    fn SendInput(c_inputs: u32, p_inputs: *const INPUT, cb_size: i32) -> u32;
    fn MapVirtualKeyW(u_code: u32, u_map_type: u32) -> u32;
    fn GetSystemMetrics(n_index: i32) -> i32;
    fn SetProcessDpiAwarenessContext(value: isize) -> i32;
}

/// Extra info tag put on every injected event (helps debugging with tools
/// that display `dwExtraInfo`; arbitrary non-zero value).
const MIRA_EXTRA_INFO: usize = 0x4D49_5241; // "MIRA"

fn mouse_input(flags: u32, dx: i32, dy: i32, mouse_data: i32) -> INPUT {
    INPUT {
        kind: INPUT_MOUSE,
        data: INPUT_DATA {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouse_data: mouse_data as u32,
                dw_flags: flags,
                time: 0,
                dw_extra_info: MIRA_EXTRA_INFO,
            },
        },
    }
}

fn key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        kind: INPUT_KEYBOARD,
        data: INPUT_DATA {
            ki: KEYBDINPUT {
                w_vk: vk,
                w_scan: scan,
                dw_flags: flags,
                time: 0,
                dw_extra_info: MIRA_EXTRA_INFO,
            },
        },
    }
}

/// Submit one batch of inputs in order. `SendInput` is UIPI-blocked when the
/// foreground window belongs to an elevated process; it then inserts nothing
/// and we report a friendly Chinese error.
fn send_inputs(inputs: &[INPUT]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let count = u32::try_from(inputs.len()).map_err(|_| "输入事件过多".to_string())?;
    let size = i32::try_from(size_of::<INPUT>()).map_err(|_| "输入事件结构过大".to_string())?;
    let sent = unsafe { SendInput(count, inputs.as_ptr(), size) };
    if sent == count {
        Ok(())
    } else {
        let err = std::io::Error::last_os_error();
        Err(format!(
            "Windows 拒绝了远程输入（若前台窗口以管理员身份运行，请同样以管理员身份运行 Mira）：{err}"
        ))
    }
}

// ---------------------------------------------------------------------------
// Permission
// ---------------------------------------------------------------------------

/// Windows never requires a special permission for `SendInput`; UIPI against
/// elevated windows is a runtime limitation, not a grant.
pub(crate) fn permission() -> InputPermission {
    InputPermission::NotRequired
}

/// Nothing to request on Windows (kept for the shared backend interface).
pub(crate) fn request_permission() {}

// ---------------------------------------------------------------------------
// Key mapping
// ---------------------------------------------------------------------------

/// Map every portable [`KeyCode`] to a Windows virtual-key code.
///
/// All 79 variants have a native virtual key: letters are `VK_A..VK_Z`,
/// digits `VK_0..VK_9`, F1–F12 `VK_F1..VK_F12`, OEM punctuation uses
/// `VK_OEM_*`, and `PrintScreen`/`ScrollLock`/`Pause`/`ContextMenu` use
/// `VK_SNAPSHOT`/`VK_SCROLL`/`VK_PAUSE`/`VK_APPS`. Letters are sent as
/// virtual keys (they follow the active layout for shortcuts); literal text is
/// injected as Unicode by `InputEvent::Text`, independent of the layout.
pub(crate) fn virtual_key(key: KeyCode) -> Option<u16> {
    use KeyCode::*;
    Some(match key {
        A => 0x41,
        B => 0x42,
        C => 0x43,
        D => 0x44,
        E => 0x45,
        F => 0x46,
        G => 0x47,
        H => 0x48,
        I => 0x49,
        J => 0x4A,
        K => 0x4B,
        L => 0x4C,
        M => 0x4D,
        N => 0x4E,
        O => 0x4F,
        P => 0x50,
        Q => 0x51,
        R => 0x52,
        S => 0x53,
        T => 0x54,
        U => 0x55,
        V => 0x56,
        W => 0x57,
        X => 0x58,
        Y => 0x59,
        Z => 0x5A,
        Num0 => 0x30,
        Num1 => 0x31,
        Num2 => 0x32,
        Num3 => 0x33,
        Num4 => 0x34,
        Num5 => 0x35,
        Num6 => 0x36,
        Num7 => 0x37,
        Num8 => 0x38,
        Num9 => 0x39,
        F1 => VK_F1,
        F2 => VK_F1 + 1,
        F3 => VK_F1 + 2,
        F4 => VK_F1 + 3,
        F5 => VK_F1 + 4,
        F6 => VK_F1 + 5,
        F7 => VK_F1 + 6,
        F8 => VK_F1 + 7,
        F9 => VK_F1 + 8,
        F10 => VK_F1 + 9,
        F11 => VK_F1 + 10,
        F12 => VK_F12,
        Escape => VK_ESCAPE,
        Tab => VK_TAB,
        Backspace => VK_BACK,
        Enter => VK_RETURN,
        Space => VK_SPACE,
        Delete => VK_DELETE,
        Insert => VK_INSERT,
        Home => VK_HOME,
        End => VK_END,
        PageUp => VK_PRIOR,
        PageDown => VK_NEXT,
        ArrowUp => VK_UP,
        ArrowDown => VK_DOWN,
        ArrowLeft => VK_LEFT,
        ArrowRight => VK_RIGHT,
        Minus => VK_OEM_MINUS,
        Equal => VK_OEM_PLUS,
        LeftBracket => VK_OEM_4,
        RightBracket => VK_OEM_6,
        Backslash => VK_OEM_5,
        Semicolon => VK_OEM_1,
        Quote => VK_OEM_7,
        Comma => VK_OEM_COMMA,
        Period => VK_OEM_PERIOD,
        Slash => VK_OEM_2,
        Backtick => VK_OEM_3,
        CapsLock => VK_CAPITAL,
        PrintScreen => VK_SNAPSHOT,
        ScrollLock => VK_SCROLL,
        Pause => VK_PAUSE,
        ContextMenu => VK_APPS,
    })
}

/// Keys that need `KEYEVENTF_EXTENDEDKEY` (they live on the extended 0xE0
/// scancode page: navigation cluster, arrows, right-side modifiers, etc.).
pub(crate) fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_UP
            | VK_RIGHT
            | VK_DOWN
            | VK_SNAPSHOT
            | VK_APPS
            | VK_NUMLOCK
            | VK_DIVIDE
            | VK_RCONTROL
            | VK_RMENU
    )
}

/// `(scan code, base flag bits)` for a virtual key. Sending both `wVk` and the
/// scan code keeps low-level keyboard hooks and games happy; the base flags
/// carry `KEYEVENTF_EXTENDEDKEY` for extended keys.
fn key_scan(vk: u16) -> (u16, u32) {
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16;
    let flags = if is_extended_vk(vk) {
        KEYEVENTF_EXTENDEDKEY
    } else {
        0
    };
    (scan, flags)
}

fn tap_vk_inputs(vk: u16) -> [INPUT; 2] {
    let (scan, flags) = key_scan(vk);
    [
        key_input(vk, scan, flags),
        key_input(vk, scan, flags | KEYEVENTF_KEYUP),
    ]
}

// ---------------------------------------------------------------------------
// Modifier mapping
// ---------------------------------------------------------------------------

/// Native Windows modifier bits. `primary` and `control` both mean Ctrl on
/// Windows; they are folded into one native bit so a single Ctrl down/up pair
/// is emitted even when both portable flags are set.
const N_SHIFT: u8 = 1 << 0;
const N_CTRL: u8 = 1 << 1;
const N_ALT: u8 = 1 << 2;

/// Map portable modifiers to native Windows modifier bits:
/// shift → Shift, primary → Ctrl, control → Ctrl (same as primary), alt → Alt.
pub(crate) fn native_mods(m: &Modifiers) -> u8 {
    let mut bits = 0u8;
    if m.shift {
        bits |= N_SHIFT;
    }
    if m.primary || m.control {
        bits |= N_CTRL;
    }
    if m.alt {
        bits |= N_ALT;
    }
    bits
}

/// Native modifier keys in press order: `(native bit, virtual key, scan code,
/// base flags)`. Left-side keys are used so the events are unambiguous.
const MOD_KEYS: [(u8, u16, u16, u32); 3] = [
    (N_SHIFT, VK_LSHIFT, 0x2A, 0),
    (N_CTRL, VK_LCONTROL, 0x1D, 0),
    (N_ALT, VK_LMENU, 0x38, 0),
];

// ---------------------------------------------------------------------------
// Mouse helpers (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VirtualScreen {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Convert a physical virtual-desktop pixel position into the 0..=65535
/// normalized absolute coordinates expected by
/// `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`.
///
/// The virtual desktop can start at negative coordinates (monitor left of or
/// above the primary display). `(x, y)` maps to 0 and `(x + width - 1,
/// y + height - 1)` maps to 65535 on each axis. The target is clamped to the
/// virtual desktop first, so the result is always in `0..=65535`.
pub(crate) fn virtual_abs(tx: i32, ty: i32, screen: VirtualScreen) -> (i32, i32) {
    let width = i64::from(screen.width.max(2));
    let height = i64::from(screen.height.max(2));
    let left = i64::from(screen.x);
    let top = i64::from(screen.y);
    let x = i64::from(tx).clamp(left, left + width - 1) - left;
    let y = i64::from(ty).clamp(top, top + height - 1) - top;
    let norm = |offset: i64, span: i64| -> i32 {
        // Round to nearest normalized unit; offset >= 0 so integer division is
        // well-defined and the +span/2 never overflows for real desktops.
        ((offset * 65535 + (span - 1) / 2) / (span - 1)).clamp(0, 65535) as i32
    };
    (norm(x, width), norm(y, height))
}

/// `(down flags, up flags)` for a portable mouse button.
pub(crate) fn button_flags(button: MouseButton, pressed: bool) -> u32 {
    match (button, pressed) {
        (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
        (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
        (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
        (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
        (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
        (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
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

/// Whole wheel lines → `mouseData` for `MOUSEEVENTF_WHEEL` / `MOUSEEVENTF_HWHEEL`.
/// Positive lines mean up (vertical) or right (horizontal), which is exactly
/// Windows' positive `mouseData` direction for both wheel flags.
pub(crate) fn wheel_data(lines: i32) -> i32 {
    lines.clamp(-50, 50) * WHEEL_DELTA
}

// ---------------------------------------------------------------------------
// Injector
// ---------------------------------------------------------------------------

/// Size of one `SendInput` batch for literal text (each UTF-16 code unit needs
/// a down and an up event, so 512 inputs = up to 256 characters per call).
const TEXT_BATCH_INPUTS: usize = 512;

/// Windows injector bound to the shared monitor. Plain data, hence `Send`.
pub(crate) struct Injector {
    dry_run: bool,
    geometry: MonitorGeometry,
    /// Physical-pixel bounds of the whole virtual desktop.
    virtual_screen: VirtualScreen,
    /// Native modifier bits currently held down by us.
    held_mods: u8,
    /// Subset of `held_mods` held because of the active mouse gesture.
    mouse_mods: u8,
    /// Buttons pressed through `PointerButton { pressed: true }` and not yet
    /// released.
    buttons_down: u8,
    scroll: ScrollAccumulator,
    last_pos: Option<(i32, i32)>,
}

impl Injector {
    /// Create an injector for the monitor at xcap index `monitor_index`.
    ///
    /// Never requires any permission (Windows needs none) and never sends
    /// input. With `MIRA_INPUT_DRY_RUN=1` the monitor lookup is skipped too.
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
            virtual_screen: VirtualScreen {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
            held_mods: 0,
            mouse_mods: 0,
            buttons_down: 0,
            scroll: ScrollAccumulator::default(),
            last_pos: None,
        }
    }

    fn new_with(monitor_index: usize, dry_run: bool) -> Result<Self, String> {
        if dry_run {
            return Ok(Self::dry());
        }
        // Make sure coordinates are physical pixels. If the process already has
        // a DPI awareness context (eframe/winit sets per-monitor v2), this call
        // fails harmlessly and the existing context stays in effect.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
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

        let virtual_screen = VirtualScreen {
            x: unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) },
            y: unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) },
            width: unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) },
            height: unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) },
        };
        // Fall back to the shared monitor's own rectangle if the system refuses
        // to report the virtual desktop (e.g. a disconnected session).
        let virtual_screen = if virtual_screen.width >= 2 && virtual_screen.height >= 2 {
            virtual_screen
        } else {
            VirtualScreen {
                x,
                y,
                width: width.max(2) as i32,
                height: height.max(2) as i32,
            }
        };
        Ok(Self {
            dry_run: false,
            geometry,
            virtual_screen,
            held_mods: 0,
            mouse_mods: 0,
            buttons_down: 0,
            scroll: ScrollAccumulator::default(),
            last_pos: None,
        })
    }

    /// Apply one remote event. Errors are short, user-presentable Chinese
    /// strings and never fatal. No sleeps, no blocking; one or two `SendInput`
    /// calls per event.
    pub fn apply(&mut self, event: &InputEvent) -> Result<(), String> {
        if self.dry_run || dry_run() {
            return Ok(());
        }
        match event {
            InputEvent::PointerMove { x, y } => {
                let (tx, ty) = self.map_native(*x, *y);
                self.move_to(tx, ty)
            }
            InputEvent::PointerButton {
                x,
                y,
                button,
                pressed,
                modifiers,
            } => {
                let (tx, ty) = self.map_native(*x, *y);
                self.pointer_button(tx, ty, *button, *pressed, modifiers)
            }
            InputEvent::Scroll { x, y, dx, dy } => {
                let (tx, ty) = self.map_native(*x, *y);
                self.scroll(tx, ty, *dx, *dy)
            }
            InputEvent::KeyTap { key, modifiers } => self.key_tap(*key, modifiers),
            InputEvent::Text { text } => self.text(text),
        }
    }

    /// Normalized coordinates → physical virtual-desktop pixel position inside
    /// the shared monitor.
    fn map_native(&self, nx: f32, ny: f32) -> (i32, i32) {
        let (fx, fy) = self.geometry.map_normalized(nx, ny);
        (fx as i32, fy as i32)
    }

    fn move_input(&self, tx: i32, ty: i32) -> INPUT {
        let (ax, ay) = virtual_abs(tx, ty, self.virtual_screen);
        mouse_input(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ax,
            ay,
            0,
        )
    }

    /// Move the pointer unless it is already known to be exactly at `(tx, ty)`.
    /// Windows tracks button state for `MOUSEEVENTF_MOVE` itself, so the same
    /// absolute move produces a drag while a button is held.
    fn move_to(&mut self, tx: i32, ty: i32) -> Result<(), String> {
        if self.last_pos == Some((tx, ty)) {
            return Ok(());
        }
        send_inputs(&[self.move_input(tx, ty)])?;
        self.last_pos = Some((tx, ty));
        Ok(())
    }

    // ---- modifiers -------------------------------------------------------

    /// Press native modifier bits not already held; returns the bits newly
    /// pressed. On failure any modifier-down that may have been injected is
    /// released again before returning the error.
    fn press_mods(&mut self, bits: u8) -> Result<u8, String> {
        let mut batch = [EMPTY_INPUT; 3];
        let mut n = 0usize;
        let mut added = 0u8;
        for &(bit, vk, scan, ext) in MOD_KEYS.iter() {
            if bits & bit != 0 && self.held_mods & bit == 0 {
                batch[n] = key_input(vk, scan, ext);
                n += 1;
                added |= bit;
            }
        }
        if added == 0 {
            return Ok(0);
        }
        match send_inputs(&batch[..n]) {
            Ok(()) => {
                self.held_mods |= added;
                Ok(added)
            }
            Err(err) => {
                let mut release = [EMPTY_INPUT; 3];
                let mut m = 0usize;
                for &(bit, vk, scan, ext) in MOD_KEYS.iter().rev() {
                    if added & bit != 0 {
                        release[m] = key_input(vk, scan, ext | KEYEVENTF_KEYUP);
                        m += 1;
                    }
                }
                let _ = send_inputs(&release[..m]);
                Err(err)
            }
        }
    }

    /// Release the given native modifier bits that are currently held. State
    /// is cleared even if the `SendInput` call fails, so our bookkeeping never
    /// claims a key is down that we failed to deliver.
    fn release_mods(&mut self, bits: u8) {
        let to_release = bits & self.held_mods;
        if to_release == 0 {
            return;
        }
        let mut batch = [EMPTY_INPUT; 3];
        let mut n = 0usize;
        for &(bit, vk, scan, ext) in MOD_KEYS.iter().rev() {
            if to_release & bit != 0 {
                batch[n] = key_input(vk, scan, ext | KEYEVENTF_KEYUP);
                n += 1;
            }
        }
        self.held_mods &= !to_release;
        let _ = send_inputs(&batch[..n]);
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

    fn key_tap(&mut self, key: KeyCode, modifiers: &Modifiers) -> Result<(), String> {
        let Some(vk) = virtual_key(key) else {
            return Err(format!("Windows 不支持按键 {key:?}"));
        };
        let (scan, ext) = key_scan(vk);
        let extra = native_mods(modifiers);
        // Modifier downs + key down + key up + modifier ups: at most 3+2+3 = 8.
        let mut batch = [EMPTY_INPUT; 10];
        let mut n = 0usize;
        let mut added = 0u8;
        for &(bit, mvk, mscan, mext) in MOD_KEYS.iter() {
            if extra & bit != 0 && self.held_mods & bit == 0 {
                batch[n] = key_input(mvk, mscan, mext);
                n += 1;
                added |= bit;
            }
        }
        batch[n] = key_input(vk, scan, ext);
        n += 1;
        batch[n] = key_input(vk, scan, ext | KEYEVENTF_KEYUP);
        n += 1;
        for &(bit, mvk, mscan, mext) in MOD_KEYS.iter().rev() {
            if added & bit != 0 {
                batch[n] = key_input(mvk, mscan, mext | KEYEVENTF_KEYUP);
                n += 1;
            }
        }
        match send_inputs(&batch[..n]) {
            Ok(()) => Ok(()),
            Err(err) => {
                // A blocked/partial batch may still have delivered a
                // modifier-down; release the key and any added modifiers so
                // nothing can remain stuck.
                let mut release = [EMPTY_INPUT; 5];
                let mut m = 0usize;
                release[m] = key_input(vk, scan, ext | KEYEVENTF_KEYUP);
                m += 1;
                for &(bit, mvk, mscan, mext) in MOD_KEYS.iter().rev() {
                    if added & bit != 0 {
                        release[m] = key_input(mvk, mscan, mext | KEYEVENTF_KEYUP);
                        m += 1;
                    }
                }
                let _ = send_inputs(&release[..m]);
                Err(err)
            }
        }
    }

    fn text(&mut self, text: &str) -> Result<(), String> {
        // `text_segments` caps the input at MAX_TEXT_CHARS and turns newlines
        // and tabs into real Enter/Tab key presses instead of control codes.
        let segments = common::text_segments(text);
        if segments.is_empty() {
            return Ok(());
        }
        let mut inputs: Vec<INPUT> = Vec::with_capacity(64);
        for segment in segments {
            match segment {
                TextSegment::Text(s) => {
                    for ch in s.chars() {
                        let mut buf = [0u16; 2];
                        // UTF-16 code units; surrogate pairs are sent as two
                        // consecutive KEYEVENTF_UNICODE events (down+up each),
                        // which Windows composes into the astral character.
                        for &unit in ch.encode_utf16(&mut buf).iter() {
                            inputs.push(key_input(0, unit, KEYEVENTF_UNICODE));
                            inputs.push(key_input(
                                0,
                                unit,
                                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            ));
                        }
                    }
                }
                TextSegment::Enter => inputs.extend(tap_vk_inputs(VK_RETURN)),
                TextSegment::Tab => inputs.extend(tap_vk_inputs(VK_TAB)),
            }
        }
        for chunk in inputs.chunks(TEXT_BATCH_INPUTS) {
            send_inputs(chunk)?;
        }
        Ok(())
    }

    // ---- mouse -----------------------------------------------------------

    fn pointer_button(
        &mut self,
        tx: i32,
        ty: i32,
        button: MouseButton,
        pressed: bool,
        modifiers: &Modifiers,
    ) -> Result<(), String> {
        let extra = native_mods(modifiers);
        let pos = (tx, ty);
        if pressed {
            // Hold this press's modifiers for the whole gesture (Ctrl-click,
            // Shift-drag, ...). Reconcile with anything an earlier unmatched
            // press left held: release stale bits, press the new ones.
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
            let moved = self.last_pos != Some(pos);
            let mut batch = [EMPTY_INPUT; 2];
            let mut n = 0usize;
            if moved {
                batch[n] = self.move_input(tx, ty);
                n += 1;
            }
            batch[n] = mouse_input(button_flags(button, true), 0, 0, 0);
            n += 1;
            // Move and button-down go out in one SendInput call so the press
            // lands at the intended position without an extra syscall.
            match send_inputs(&batch[..n]) {
                Ok(()) => {
                    if moved {
                        self.last_pos = Some(pos);
                    }
                    self.buttons_down |= button_bit(button);
                    Ok(())
                }
                Err(err) => {
                    self.release_mouse_mods();
                    Err(err)
                }
            }
        } else {
            // The release event should carry the modifiers that accompany it.
            let newly = extra & !self.held_mods;
            let added = match self.press_mods(newly) {
                Ok(added) => added,
                Err(err) => {
                    self.release_mouse_mods();
                    return Err(err);
                }
            };
            let moved = self.last_pos != Some(pos);
            let mut batch = [EMPTY_INPUT; 2];
            let mut n = 0usize;
            if moved {
                batch[n] = self.move_input(tx, ty);
                n += 1;
            }
            batch[n] = mouse_input(button_flags(button, false), 0, 0, 0);
            n += 1;
            let result = send_inputs(&batch[..n]);
            if result.is_ok() && moved {
                self.last_pos = Some(pos);
            }
            // Keep the button marked as held if its up event could not be
            // delivered, so `Drop` retries the release; SendInput is
            // all-or-nothing per call, so a failed call inserted nothing.
            if result.is_ok() {
                self.buttons_down &= !button_bit(button);
            }
            if added != 0 {
                self.release_mods(added);
            }
            // Gesture over: let go of the modifiers held for it.
            self.release_mouse_mods();
            result
        }
    }

    fn scroll(&mut self, tx: i32, ty: i32, dx: f32, dy: f32) -> Result<(), String> {
        let (lines_x, lines_y) = self.scroll.push(dx, dy);
        let moved = self.last_pos != Some((tx, ty));
        let mut batch = [EMPTY_INPUT; 3];
        let mut n = 0usize;
        if moved {
            batch[n] = self.move_input(tx, ty);
            n += 1;
        }
        // Positive dy = up = positive WHEEL data; positive dx = right =
        // positive HWHEEL data. One wheel event per axis at most.
        if lines_y != 0 {
            batch[n] = mouse_input(MOUSEEVENTF_WHEEL, 0, 0, wheel_data(lines_y));
            n += 1;
        }
        if lines_x != 0 {
            batch[n] = mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, wheel_data(lines_x));
            n += 1;
        }
        if n == 0 {
            return Ok(());
        }
        send_inputs(&batch[..n])?;
        if moved {
            self.last_pos = Some((tx, ty));
        }
        Ok(())
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        // A viewer may disconnect or the share may stop mid-drag: release any
        // button still held through PointerButton(pressed=true), plus any
        // gesture modifiers, so the remote desktop is never left with a stuck
        // button or modifier key.
        if self.dry_run || dry_run() {
            return;
        }
        let mut batch = [EMPTY_INPUT; 6];
        let mut n = 0usize;
        if self.buttons_down != 0 {
            for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
                if self.buttons_down & button_bit(button) != 0 {
                    batch[n] = mouse_input(button_flags(button, false), 0, 0, 0);
                    n += 1;
                }
            }
            self.buttons_down = 0;
        }
        for &(bit, vk, scan, ext) in MOD_KEYS.iter().rev() {
            if self.held_mods & bit != 0 {
                batch[n] = key_input(vk, scan, ext | KEYEVENTF_KEYUP);
                n += 1;
            }
        }
        self.held_mods = 0;
        self.mouse_mods = 0;
        if n > 0 {
            let _ = send_inputs(&batch[..n]);
        }
    }
}

fn invalid_monitor_message(monitor_index: usize, count: usize) -> String {
    format!("无效的显示器序号 {monitor_index}：当前只检测到 {count} 台显示器")
}

// ---------------------------------------------------------------------------
// Tests — none of these inject real input (all injection paths use dry-run).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::common::{
        assert_send, modifier_bits, EnvGuard, ALL_KEYCODES, ENV_LOCK, MAX_TEXT_CHARS, MOD_ALT,
        MOD_CONTROL, MOD_PRIMARY, MOD_SHIFT,
    };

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
                    control: true,
                    ..Modifiers::default()
                },
            },
            InputEvent::PointerButton {
                x: 0.1,
                y: 0.2,
                button: MouseButton::Right,
                pressed: false,
                modifiers: Modifiers::default(),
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
    fn input_struct_layout_matches_win32_x64() {
        assert_eq!(size_of::<MOUSEINPUT>(), 32);
        assert_eq!(size_of::<KEYBDINPUT>(), 24);
        assert_eq!(size_of::<INPUT>(), 40);
        assert_eq!(std::mem::align_of::<INPUT>(), 8);
        assert_eq!(std::mem::offset_of!(INPUT, kind), 0);
        assert_eq!(std::mem::offset_of!(INPUT, data), 8);
        assert_eq!(std::mem::offset_of!(MOUSEINPUT, dx), 0);
        assert_eq!(std::mem::offset_of!(MOUSEINPUT, mouse_data), 8);
        assert_eq!(std::mem::offset_of!(MOUSEINPUT, dw_flags), 12);
        assert_eq!(std::mem::offset_of!(MOUSEINPUT, dw_extra_info), 24);
        assert_eq!(std::mem::offset_of!(KEYBDINPUT, w_vk), 0);
        assert_eq!(std::mem::offset_of!(KEYBDINPUT, w_scan), 2);
        assert_eq!(std::mem::offset_of!(KEYBDINPUT, dw_flags), 4);
        assert_eq!(std::mem::offset_of!(KEYBDINPUT, dw_extra_info), 16);
    }

    #[test]
    fn every_keycode_maps_to_a_virtual_key() {
        assert_eq!(ALL_KEYCODES.len(), 79);
        for &key in ALL_KEYCODES {
            assert!(virtual_key(key).is_some(), "{key:?} must map on Windows");
        }
        let vk = |key| virtual_key(key).unwrap();
        assert_eq!(vk(KeyCode::A), 0x41);
        assert_eq!(vk(KeyCode::Z), 0x5A);
        assert_eq!(vk(KeyCode::Num0), 0x30);
        assert_eq!(vk(KeyCode::Num9), 0x39);
        let fkeys: Vec<u16> = [
            KeyCode::F1, KeyCode::F2, KeyCode::F3, KeyCode::F4, KeyCode::F5, KeyCode::F6,
            KeyCode::F7, KeyCode::F8, KeyCode::F9, KeyCode::F10, KeyCode::F11, KeyCode::F12,
        ]
        .into_iter()
        .map(vk)
        .collect();
        assert_eq!(fkeys, (0x70..=0x7Bu16).collect::<Vec<_>>());
        assert_eq!(vk(KeyCode::Escape), 0x1B);
        assert_eq!(vk(KeyCode::Tab), 0x09);
        assert_eq!(vk(KeyCode::Backspace), 0x08);
        assert_eq!(vk(KeyCode::Enter), 0x0D);
        assert_eq!(vk(KeyCode::Space), 0x20);
        assert_eq!(vk(KeyCode::Delete), 0x2E);
        assert_eq!(vk(KeyCode::Insert), 0x2D);
        assert_eq!(vk(KeyCode::Home), 0x24);
        assert_eq!(vk(KeyCode::End), 0x23);
        assert_eq!(vk(KeyCode::PageUp), 0x21);
        assert_eq!(vk(KeyCode::PageDown), 0x22);
        assert_eq!(vk(KeyCode::ArrowUp), 0x26);
        assert_eq!(vk(KeyCode::ArrowDown), 0x28);
        assert_eq!(vk(KeyCode::ArrowLeft), 0x25);
        assert_eq!(vk(KeyCode::ArrowRight), 0x27);
        assert_eq!(vk(KeyCode::Minus), 0xBD);
        assert_eq!(vk(KeyCode::Equal), 0xBB);
        assert_eq!(vk(KeyCode::LeftBracket), 0xDB);
        assert_eq!(vk(KeyCode::RightBracket), 0xDD);
        assert_eq!(vk(KeyCode::Backslash), 0xDC);
        assert_eq!(vk(KeyCode::Semicolon), 0xBA);
        assert_eq!(vk(KeyCode::Quote), 0xDE);
        assert_eq!(vk(KeyCode::Comma), 0xBC);
        assert_eq!(vk(KeyCode::Period), 0xBE);
        assert_eq!(vk(KeyCode::Slash), 0xBF);
        assert_eq!(vk(KeyCode::Backtick), 0xC0);
        assert_eq!(vk(KeyCode::CapsLock), 0x14);
        assert_eq!(vk(KeyCode::PrintScreen), 0x2C);
        assert_eq!(vk(KeyCode::ScrollLock), 0x91);
        assert_eq!(vk(KeyCode::Pause), 0x13);
        assert_eq!(vk(KeyCode::ContextMenu), 0x5D);
    }

    #[test]
    fn extended_keys_are_flagged() {
        for vk in [
            VK_INSERT, VK_DELETE, VK_HOME, VK_END, VK_PRIOR, VK_NEXT, VK_LEFT, VK_UP, VK_RIGHT,
            VK_DOWN, VK_SNAPSHOT, VK_APPS, VK_NUMLOCK, VK_DIVIDE, VK_RCONTROL, VK_RMENU,
        ] {
            assert!(is_extended_vk(vk), "vk {vk:#x} should be extended");
        }
        for vk in [0x41, 0x30, VK_RETURN, VK_SPACE, VK_TAB, VK_BACK, VK_ESCAPE, VK_F1, VK_F12, VK_LSHIFT, VK_LCONTROL, VK_LMENU, VK_OEM_MINUS] {
            assert!(!is_extended_vk(vk), "vk {vk:#x} should not be extended");
        }
    }

    #[test]
    fn modifiers_map_shift_primary_ctrl_alt() {
        // Native bit mapping follows the portable convention: shift → Shift,
        // primary → Ctrl, control → Ctrl (same as primary), alt → Alt.
        assert_eq!(native_mods(&Modifiers::default()), 0);
        let only = |m: Modifiers| native_mods(&m);
        let none = Modifiers::default();
        assert_eq!(only(Modifiers { shift: true, ..none }), N_SHIFT);
        assert_eq!(only(Modifiers { primary: true, ..none }), N_CTRL);
        assert_eq!(only(Modifiers { control: true, ..none }), N_CTRL);
        assert_eq!(only(Modifiers { alt: true, ..none }), N_ALT);
        // primary + control must NOT double-press Ctrl.
        assert_eq!(
            only(Modifiers {
                primary: true,
                control: true,
                ..none
            }),
            N_CTRL
        );
        assert_eq!(
            only(Modifiers {
                shift: true,
                primary: true,
                alt: true,
                control: true
            }),
            N_SHIFT | N_CTRL | N_ALT
        );
        // Portable modifier bits exist for all four flags; Windows mapping
        // aliases primary/control.
        let all = modifier_bits(&Modifiers {
            shift: true,
            primary: true,
            alt: true,
            control: true,
        });
        assert_eq!(all, MOD_SHIFT | MOD_PRIMARY | MOD_ALT | MOD_CONTROL);

        // Native keys: shift → LShift, primary/control → LCtrl, alt → LMenu.
        let key_for = |bit: u8| MOD_KEYS.iter().find(|(b, _, _, _)| *b == bit).copied().unwrap();
        assert_eq!(key_for(N_SHIFT), (N_SHIFT, 0xA0, 0x2A, 0));
        assert_eq!(key_for(N_CTRL), (N_CTRL, 0xA2, 0x1D, 0));
        assert_eq!(key_for(N_ALT), (N_ALT, 0xA4, 0x38, 0));
        // Each native bit maps to exactly one key entry (no duplicate Ctrl).
        assert_eq!(MOD_KEYS.len(), 3);
    }

    #[test]
    fn virtual_abs_maps_single_and_multi_monitor_desktops() {
        // Single 1920x1080 display at the origin.
        let single = VirtualScreen {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(virtual_abs(0, 0, single), (0, 0));
        assert_eq!(virtual_abs(1919, 1079, single), (65535, 65535));
        assert_eq!(virtual_abs(959, 539, single), (32750, 32737));
        // Out-of-range targets clamp into the desktop.
        assert_eq!(virtual_abs(-500, -500, single), (0, 0));
        assert_eq!(virtual_abs(5000, 5000, single), (65535, 65535));

        // Multi-monitor layout: left display (1920x1080, x=-1920) + primary
        // 2560x1440 at (0,0), primary top-aligned, plus one above at y=-200.
        let multi = VirtualScreen {
            x: -1920,
            y: -200,
            width: 4480,
            height: 1640,
        };
        assert_eq!(virtual_abs(-1920, -200, multi), (0, 0));
        assert_eq!(virtual_abs(2559, 1439, multi), (65535, 65535));
        // Primary top-left is no longer (0,0) on the virtual desktop.
        let (px, py) = virtual_abs(0, 0, multi);
        assert!(px > 0 && px < 32768, "primary top-left x={px}");
        assert!(py > 0 && py < 32768, "primary top-left y={py}");
        // Left monitor center is left of the primary's top-left.
        let (lx, ly) = virtual_abs(-960, 340, multi);
        assert!(lx < px, "left monitor center {lx} should be left of {px}");
        assert!(ly > py);
        // A point at the primary's center maps to the middle region.
        let (cx, cy) = virtual_abs(1280, 720, multi);
        assert!(cx > px && cx < 65535);
        assert!(cy > py && cy < 65535);
        // Monotonic in both axes.
        let mut prev = (-1, -1);
        for (tx, ty) in [(-1920, -200), (-1, 0), (0, 0), (1279, 719), (2559, 1439)] {
            let cur = virtual_abs(tx, ty, multi);
            assert!(cur.0 >= prev.0 && cur.1 >= prev.1, "not monotonic: {prev:?} -> {cur:?}");
            prev = cur;
        }
        // Clamping keeps results in 0..=65535.
        for (tx, ty) in [(-99999, -99999), (99999, 99999), (i32::MIN, i32::MAX)] {
            let (x, y) = virtual_abs(tx, ty, multi);
            assert!((0..=65535).contains(&x) && (0..=65535).contains(&y));
        }
    }

    #[test]
    fn mouse_and_wheel_encodings_are_true_down_up_and_signed_wheel() {
        assert_eq!(button_flags(MouseButton::Left, true), MOUSEEVENTF_LEFTDOWN);
        assert_eq!(button_flags(MouseButton::Left, false), MOUSEEVENTF_LEFTUP);
        assert_eq!(button_flags(MouseButton::Right, true), MOUSEEVENTF_RIGHTDOWN);
        assert_eq!(button_flags(MouseButton::Right, false), MOUSEEVENTF_RIGHTUP);
        assert_eq!(button_flags(MouseButton::Middle, true), MOUSEEVENTF_MIDDLEDOWN);
        assert_eq!(button_flags(MouseButton::Middle, false), MOUSEEVENTF_MIDDLEUP);
        // Down and up are distinct flags, never a click shortcut.
        for b in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            assert_ne!(button_flags(b, true), button_flags(b, false));
        }
        assert_eq!(
            [MouseButton::Left, MouseButton::Right, MouseButton::Middle].map(button_bit),
            [B_LEFT, B_RIGHT, B_MIDDLE]
        );

        // Signed wheel data: positive dy = up = +WHEEL_DELTA; positive dx =
        // right = +WHEEL_DELTA on HWHEEL. Negative values survive the u32 field.
        assert_eq!(wheel_data(1), 120);
        assert_eq!(wheel_data(-1), -120);
        assert_eq!(wheel_data(50), 6000);
        assert_eq!(wheel_data(-50), -6000);
        assert_eq!(wheel_data(1000), 6000, "clamped");
        assert_eq!(wheel_data(i32::MIN), -6000, "clamped");

        let m = mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, wheel_data(-2));
        assert_eq!(m.kind, INPUT_MOUSE);
        let mi = unsafe { m.data.mi };
        assert_eq!(mi.dw_flags, MOUSEEVENTF_HWHEEL);
        assert_eq!(mi.mouse_data, (-240i32) as u32);
        assert_eq!(mi.dx, 0);
        assert_eq!(mi.dy, 0);

        let mv = mouse_input(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            1234,
            5678,
            0,
        );
        let mi = unsafe { mv.data.mi };
        assert_eq!(mi.dx, 1234);
        assert_eq!(mi.dy, 5678);
        assert_eq!(mi.dw_flags, 0x0001 | 0x8000 | 0x4000);

        // Unicode key events carry the UTF-16 code unit in wScan, wVk = 0,
        // and the UNICODE flag on both down and up.
        let down = key_input(0, 0x4F60, KEYEVENTF_UNICODE); // '你'
        let up = key_input(0, 0x4F60, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
        let kd = unsafe { down.data.ki };
        let ku = unsafe { up.data.ki };
        assert_eq!(down.kind, INPUT_KEYBOARD);
        assert_eq!(kd.w_vk, 0);
        assert_eq!(kd.w_scan, 0x4F60);
        assert_eq!(kd.dw_flags, KEYEVENTF_UNICODE);
        assert_eq!(ku.w_vk, 0);
        assert_eq!(ku.w_scan, 0x4F60);
        assert_eq!(ku.dw_flags, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
        // Surrogate half for an emoji is also a single Unicode code unit.
        let emoji: Vec<u16> = "😀".encode_utf16().collect();
        assert_eq!(emoji.len(), 2);
        assert_eq!(key_input(0, emoji[0], KEYEVENTF_UNICODE).kind, INPUT_KEYBOARD);
    }

    #[test]
    fn permission_is_not_required_and_never_panics() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(permission(), InputPermission::NotRequired);
        assert!(crate::input::is_available());
        // No-op on Windows; must not prompt or panic.
        request_permission();
    }

    #[test]
    fn dry_run_new_and_apply_never_touch_the_os() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Ensure the variable is set for the whole test even if it was not in
        // the process environment.
        let _guard = EnvGuard::set("MIRA_INPUT_DRY_RUN", "1");
        assert_eq!(permission(), InputPermission::NotRequired);
        assert!(crate::input::is_available());
        request_permission();
        let mut injector = Injector::new(usize::MAX).expect("dry-run new must succeed");
        assert!(injector.dry_run);
        for event in sample_events() {
            injector
                .apply(&event)
                .unwrap_or_else(|err| panic!("dry-run apply failed for {event:?}: {err}"));
        }
        for _ in 0..100 {
            injector
                .apply(&InputEvent::PointerMove { x: f32::NAN, y: -1.0 })
                .expect("dry-run move");
        }
        injector.buttons_down = B_LEFT | B_RIGHT;
        injector.held_mods = N_CTRL;
        drop(injector);
    }

    #[test]
    fn new_resolves_monitor_without_sending_input() {
        // `new` only reads display geometry and virtual-desktop metrics; it
        // never calls SendInput. The test never calls apply, so nothing is
        // injected. Skipped on headless machines with no displays.
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::set("MIRA_INPUT_DRY_RUN", "0");
        let Ok(monitors) = xcap::Monitor::all() else {
            return;
        };
        if monitors.is_empty() {
            return;
        }
        drop(monitors);
        let injector = Injector::new(0).expect("new(0) must resolve the monitor");
        assert!(!injector.dry_run);
        assert!(injector.geometry.width >= 1.0 && injector.geometry.height >= 1.0);
        assert!(injector.virtual_screen.width >= 2 && injector.virtual_screen.height >= 2);
        assert_eq!(injector.buttons_down, 0);
        assert_eq!(injector.held_mods, 0);
        drop(injector);
    }

    #[test]
    fn invalid_monitor_index_is_rejected() {
        // Enumerating displays never injects input or presses keys.
        match Injector::new_with(usize::MAX, false) {
            Ok(_) => panic!("usize::MAX can never be a valid monitor index"),
            Err(err) => {
                assert!(!err.is_empty());
                assert!(err.contains("显示器"), "unexpected error: {err}");
            }
        }
    }

    #[test]
    fn max_text_is_capped_before_building_input_batches() {
        // `text_segments` is the single gate limiting Text to MAX_TEXT_CHARS.
        let huge = "你😀a".repeat(MAX_TEXT_CHARS);
        let segments = common::text_segments(&huge);
        let chars: usize = segments
            .iter()
            .map(|seg| match seg {
                TextSegment::Text(s) => s.chars().count(),
                _ => 0,
            })
            .sum();
        assert_eq!(chars, MAX_TEXT_CHARS);
        // Worst case inputs: 2 UTF-16 units * 2 events per char.
        assert!(chars * 4 <= 4 * MAX_TEXT_CHARS);
    }
}
