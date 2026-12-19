//! Portable input events shared by the viewer UI, the wire protocol and the
//! OS-specific injector on the controlled machine.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Modifiers {
    #[serde(default)]
    pub shift: bool,
    /// The platform's main shortcut modifier: Command on macOS, Ctrl on Windows.
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub alt: bool,
    /// The secondary Ctrl modifier (on macOS this is separate from Command).
    #[serde(default)]
    pub control: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KeyCode {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Escape,
    Tab,
    Backspace,
    Enter,
    Space,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Minus,
    Equal,
    LeftBracket,
    RightBracket,
    Backslash,
    Semicolon,
    Quote,
    Comma,
    Period,
    Slash,
    Backtick,
    CapsLock,
    PrintScreen,
    ScrollLock,
    Pause,
    ContextMenu,
}

/// One normalized remote input event. Coordinates are in `0.0..=1.0` relative
/// to the shared monitor's top-left corner, so monitor size and DPI do not
/// matter on the wire.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    /// Move the remote pointer without pressing a button.
    PointerMove { x: f32, y: f32 },
    /// Move to (x, y) and press or release a button. Keep press/release pairs
    /// matched; a lost release must not leave the remote mouse stuck down.
    PointerButton {
        x: f32,
        y: f32,
        button: MouseButton,
        pressed: bool,
        #[serde(default)]
        modifiers: Modifiers,
    },
    /// Mouse wheel / trackpad scroll. Positive `dy` scrolls up, positive `dx`
    /// scrolls right; units are screen-independent wheel points.
    Scroll { x: f32, y: f32, dx: f32, dy: f32 },
    /// A complete key press (down + up) with modifiers held for its duration.
    /// Repeats are sent as separate taps.
    KeyTap {
        key: KeyCode,
        #[serde(default)]
        modifiers: Modifiers,
    },
    /// Literal text to type (Unicode). Used for ordinary typing and IME input
    /// so text renders correctly regardless of the remote keyboard layout.
    Text { text: String },
}

impl InputEvent {
    pub fn is_pointer(&self) -> bool {
        matches!(
            self,
            InputEvent::PointerMove { .. }
                | InputEvent::PointerButton { .. }
                | InputEvent::Scroll { .. }
        )
    }
}
