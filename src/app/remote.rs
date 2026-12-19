//! Viewer-side remote control: turns egui mouse/keyboard input over the remote
//! image into portable input events, and sends them over the active watch
//! session. The controlled machine injects them via `crate::input`.

use super::MiraApp;
use crate::input::{InputEvent, KeyCode, Modifiers, MouseButton};
use crate::net::NetCommand;
use eframe::egui::{self, Context, CursorIcon, Event, Key, PointerButton, Pos2, Rect};

/// egui modifiers -> portable modifiers. On macOS Command is the primary
/// shortcut modifier; elsewhere Ctrl is. This makes Cmd+C from a Mac become
/// Ctrl+C on Windows, and Ctrl+C from Windows become Cmd+C on macOS.
pub(crate) fn portable_modifiers(m: egui::Modifiers) -> Modifiers {
    if cfg!(target_os = "macos") {
        Modifiers {
            shift: m.shift,
            primary: m.mac_cmd || m.command,
            alt: m.alt,
            control: m.ctrl,
        }
    } else {
        Modifiers {
            shift: m.shift,
            primary: m.ctrl || m.command,
            alt: m.alt,
            control: m.ctrl,
        }
    }
}

fn has_shortcut_mods(m: Modifiers) -> bool {
    m.primary || m.alt || m.control
}

fn normalize(pos: Pos2, rect: Rect) -> (f32, f32) {
    let x = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
    let y = ((pos.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
    (x, y)
}

fn button_index(b: PointerButton) -> Option<usize> {
    match b {
        PointerButton::Primary => Some(0),
        PointerButton::Secondary => Some(1),
        PointerButton::Middle => Some(2),
        _ => None,
    }
}

fn button_for_index(idx: usize) -> MouseButton {
    match idx {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        _ => MouseButton::Middle,
    }
}

/// Keys that produce text through `Event::Text`. In normal typing we forward
/// the text (layout/IME independent); for shortcuts with Ctrl/Alt/Cmd held we
/// instead send a KeyTap so Ctrl+C, Cmd+Z etc. work.
fn is_text_key(key: Key) -> bool {
    matches!(
        key,
        Key::A
            | Key::B
            | Key::C
            | Key::D
            | Key::E
            | Key::F
            | Key::G
            | Key::H
            | Key::I
            | Key::J
            | Key::K
            | Key::L
            | Key::M
            | Key::N
            | Key::O
            | Key::P
            | Key::Q
            | Key::R
            | Key::S
            | Key::T
            | Key::U
            | Key::V
            | Key::W
            | Key::X
            | Key::Y
            | Key::Z
            | Key::Num0
            | Key::Num1
            | Key::Num2
            | Key::Num3
            | Key::Num4
            | Key::Num5
            | Key::Num6
            | Key::Num7
            | Key::Num8
            | Key::Num9
            | Key::Space
            | Key::Minus
            | Key::Equals
            | Key::Plus
            | Key::OpenBracket
            | Key::CloseBracket
            | Key::OpenCurlyBracket
            | Key::CloseCurlyBracket
            | Key::Backslash
            | Key::Pipe
            | Key::Semicolon
            | Key::Colon
            | Key::Quote
            | Key::Comma
            | Key::Period
            | Key::Slash
            | Key::Questionmark
            | Key::Backtick
            | Key::Exclamationmark
    )
}

#[allow(clippy::manual_range_patterns)]
fn map_key(key: Key) -> Option<KeyCode> {
    use KeyCode as K;
    Some(match key {
        Key::A => K::A,
        Key::B => K::B,
        Key::C => K::C,
        Key::D => K::D,
        Key::E => K::E,
        Key::F => K::F,
        Key::G => K::G,
        Key::H => K::H,
        Key::I => K::I,
        Key::J => K::J,
        Key::K => K::K,
        Key::L => K::L,
        Key::M => K::M,
        Key::N => K::N,
        Key::O => K::O,
        Key::P => K::P,
        Key::Q => K::Q,
        Key::R => K::R,
        Key::S => K::S,
        Key::T => K::T,
        Key::U => K::U,
        Key::V => K::V,
        Key::W => K::W,
        Key::X => K::X,
        Key::Y => K::Y,
        Key::Z => K::Z,
        Key::Num0 => K::Num0,
        Key::Num1 => K::Num1,
        Key::Num2 => K::Num2,
        Key::Num3 => K::Num3,
        Key::Num4 => K::Num4,
        Key::Num5 => K::Num5,
        Key::Num6 => K::Num6,
        Key::Num7 => K::Num7,
        Key::Num8 => K::Num8,
        Key::Num9 => K::Num9,
        Key::F1 => K::F1,
        Key::F2 => K::F2,
        Key::F3 => K::F3,
        Key::F4 => K::F4,
        Key::F5 => K::F5,
        Key::F6 => K::F6,
        Key::F7 => K::F7,
        Key::F8 => K::F8,
        Key::F9 => K::F9,
        Key::F10 => K::F10,
        Key::F11 => K::F11,
        Key::F12 => K::F12,
        Key::Escape => K::Escape,
        Key::Tab => K::Tab,
        Key::Backspace => K::Backspace,
        Key::Enter => K::Enter,
        Key::Space => K::Space,
        Key::Delete => K::Delete,
        Key::Insert => K::Insert,
        Key::Home => K::Home,
        Key::End => K::End,
        Key::PageUp => K::PageUp,
        Key::PageDown => K::PageDown,
        Key::ArrowUp => K::ArrowUp,
        Key::ArrowDown => K::ArrowDown,
        Key::ArrowLeft => K::ArrowLeft,
        Key::ArrowRight => K::ArrowRight,
        Key::Minus => K::Minus,
        Key::Equals | Key::Plus => K::Equal,
        Key::OpenBracket | Key::OpenCurlyBracket => K::LeftBracket,
        Key::CloseBracket | Key::CloseCurlyBracket => K::RightBracket,
        Key::Backslash | Key::Pipe => K::Backslash,
        Key::Semicolon | Key::Colon => K::Semicolon,
        Key::Quote => K::Quote,
        Key::Comma => K::Comma,
        Key::Period => K::Period,
        Key::Slash | Key::Questionmark => K::Slash,
        Key::Backtick => K::Backtick,
        Key::Exclamationmark => K::Num1,
        Key::CapsLock => K::CapsLock,
        Key::PrintScreen => K::PrintScreen,
        Key::ScrollLock => K::ScrollLock,
        Key::Pause => K::Pause,
        Key::Menu => K::ContextMenu,
        _ => return None,
    })
}

impl MiraApp {
    /// Release any remote mouse buttons still held (viewer side) before leaving
    /// a session, switching control off or opening an overlay. This avoids a
    /// stuck button on the remote desktop if the release event was missed.
    pub(crate) fn release_remote_buttons(&mut self) {
        if !self.remote_buttons.iter().any(|b| *b) {
            return;
        }
        let (x, y) = self.last_remote_pointer.unwrap_or((0.5, 0.5));
        let mut events = Vec::new();
        for (idx, down) in self.remote_buttons.iter_mut().enumerate() {
            if *down {
                *down = false;
                events.push(InputEvent::PointerButton {
                    x,
                    y,
                    button: button_for_index(idx),
                    pressed: false,
                    modifiers: Modifiers::default(),
                });
            }
        }
        if !events.is_empty() {
            self.net.command(NetCommand::SendInput { events });
        }
    }

    /// Capture mouse/keyboard activity for the remote screen and send it in one
    /// batch for this frame. `target` is the on-screen rectangle of the remote
    /// image; coordinates are normalized to it, so letterboxing is handled.
    pub(crate) fn handle_remote_input(&mut self, ctx: &Context, target: Rect) {
        if self.debug.is_some() {
            return;
        }
        let focused = ctx.input(|i| i.focused);
        let control_active = self.control_enabled
            && focused
            && !self.screen_menu_open
            && self.incoming.is_empty()
            && self.connect.is_none();
        if !control_active {
            if self.remote_buttons.iter().any(|b| *b) {
                self.release_remote_buttons();
            }
            self.suppress_remote_keys_once = false;
            return;
        }
        if target.width() < 8.0 || target.height() < 8.0 {
            return;
        }

        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let inside = pointer.is_some_and(|p| target.contains(p));
        let suppress_keys = std::mem::take(&mut self.suppress_remote_keys_once);
        let suppress_pointer = std::mem::take(&mut self.suppress_remote_pointer_once);
        let events = ctx.input(|i| i.events.clone());
        let current_mods = portable_modifiers(ctx.input(|i| i.modifiers));
        let mut batch: Vec<InputEvent> = Vec::new();

        for ev in &events {
            match ev {
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => {
                    if suppress_pointer {
                        continue;
                    }
                    let Some(idx) = button_index(*button) else {
                        continue;
                    };
                    let norm = normalize(*pos, target);
                    if *pressed {
                        if !inside {
                            continue;
                        }
                        self.remote_buttons[idx] = true;
                        self.last_remote_pointer = Some(norm);
                        batch.push(InputEvent::PointerButton {
                            x: norm.0,
                            y: norm.1,
                            button: button_for_index(idx),
                            pressed: true,
                            modifiers: portable_modifiers(*modifiers),
                        });
                    } else if self.remote_buttons[idx] {
                        // Always let the release through, even if the pointer
                        // has drifted outside the image while dragging.
                        self.remote_buttons[idx] = false;
                        self.last_remote_pointer = Some(norm);
                        batch.push(InputEvent::PointerButton {
                            x: norm.0,
                            y: norm.1,
                            button: button_for_index(idx),
                            pressed: false,
                            modifiers: portable_modifiers(*modifiers),
                        });
                    }
                }
                Event::Key {
                    key,
                    pressed,
                    modifiers,
                    ..
                } => {
                    if !*pressed || suppress_keys {
                        continue;
                    }
                    let Some(code) = map_key(*key) else {
                        continue;
                    };
                    let mods = portable_modifiers(*modifiers);
                    // Plain typing arrives as Event::Text, which is layout and
                    // IME aware. Key taps are for named keys and shortcuts.
                    if is_text_key(*key) && !has_shortcut_mods(mods) {
                        continue;
                    }
                    batch.push(InputEvent::KeyTap {
                        key: code,
                        modifiers: mods,
                    });
                }
                Event::Text(text) => {
                    if suppress_keys || has_shortcut_mods(current_mods) {
                        continue;
                    }
                    // Enter/Tab/Backspace are sent as named KeyTaps above.
                    let clean: String = text
                        .chars()
                        .filter(|c| !matches!(c, '\r' | '\n' | '\t' | '\u{7f}'))
                        .take(4096)
                        .collect();
                    if !clean.is_empty() {
                        batch.push(InputEvent::Text { text: clean });
                    }
                }
                _ => {}
            }
        }

        // Pointer moves are sampled from the latest position every frame. While
        // a button is held we keep sending clamped coordinates even outside the
        // image so drag-selection and resizing reach the screen edges.
        let any_down = self.remote_buttons.iter().any(|b| *b);
        if let Some(p) = pointer {
            if !suppress_pointer && (inside || any_down) {
                let norm = normalize(p, target);
                let changed = self
                    .last_remote_pointer
                    .map(|(lx, ly)| (lx - norm.0).abs() > 0.0004 || (ly - norm.1).abs() > 0.0004)
                    .unwrap_or(true);
                if changed {
                    self.last_remote_pointer = Some(norm);
                    batch.push(InputEvent::PointerMove {
                        x: norm.0,
                        y: norm.1,
                    });
                }
            }
        }

        // Wheel / trackpad scrolling. egui's positive delta means the content
        // should move down/right, which matches our "positive dy = scroll up".
        let scroll = ctx.input(|i| i.smooth_scroll_delta);
        if !suppress_pointer
            && (scroll.x.abs() > 0.05 || scroll.y.abs() > 0.05)
            && (inside || any_down)
        {
            let (x, y) = self.last_remote_pointer.unwrap_or((0.5, 0.5));
            batch.push(InputEvent::Scroll {
                x,
                y,
                dx: scroll.x.clamp(-600.0, 600.0),
                dy: scroll.y.clamp(-600.0, 600.0),
            });
        }

        if inside && !suppress_pointer {
            // Hide the local system pointer; the stage paints a crisp lime
            // marker at the real pointer position so clicks feel immediate.
            ctx.set_cursor_icon(CursorIcon::None);
        }

        if !batch.is_empty() {
            self.net.command(NetCommand::SendInput { events: batch });
        }
    }
}
