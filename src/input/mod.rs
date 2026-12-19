//! Remote control: portable input event types plus OS-specific injection.
//!
//! The viewer's egui layer turns mouse/keyboard activity into [`InputEvent`]s;
//! the network layer sends them over the screen session; the controlled
//! machine applies them to the shared monitor via the platform backend.

pub mod types;

mod common;

pub use types::{InputEvent, KeyCode, Modifiers, MouseButton};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod unsupported;

#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(target_os = "windows")]
use windows as backend;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use unsupported as backend;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputPermission {
    /// Input injection is allowed right now.
    Granted,
    /// The OS needs the user to grant Accessibility / input-monitoring access.
    Denied,
    /// No special permission is required on this platform.
    NotRequired,
}

/// Whether the controlled side can currently inject input.
pub fn permission() -> InputPermission {
    backend::permission()
}

/// Convenience: true when input can be injected (or is not restricted).
pub fn is_available() -> bool {
    !matches!(permission(), InputPermission::Denied)
}

/// Ask the OS for input-control permission (macOS shows the Accessibility
/// prompt and opens the relevant System Settings pane). Safe to call often.
pub fn request_permission() {
    backend::request_permission()
}

/// Platform input injector bound to one shared monitor.
pub struct InputInjector {
    inner: backend::Injector,
}

impl InputInjector {
    /// `monitor_index` is the xcap display index of the monitor being shared.
    /// The injector maps normalized coordinates into that monitor's area.
    pub fn new(monitor_index: usize) -> Result<Self, String> {
        backend::Injector::new(monitor_index).map(|inner| Self { inner })
    }

    /// Apply one event. Errors are user-presentable and non-fatal.
    pub fn apply(&mut self, event: &InputEvent) -> Result<(), String> {
        self.inner.apply(event)
    }
}

#[cfg(test)]
mod tests {
    use super::common::{assert_send, EnvGuard, ENV_LOCK};
    use super::*;

    /// One event of every variant, using values the protocol accepts.
    fn sample_events() -> Vec<InputEvent> {
        vec![
            InputEvent::PointerMove { x: 0.25, y: 0.75 },
            InputEvent::PointerButton {
                x: 0.25,
                y: 0.75,
                button: MouseButton::Left,
                pressed: true,
                modifiers: Modifiers {
                    shift: true,
                    primary: true,
                    alt: true,
                    control: true,
                },
            },
            InputEvent::PointerButton {
                x: 0.25,
                y: 0.75,
                button: MouseButton::Right,
                pressed: false,
                modifiers: Modifiers::default(),
            },
            InputEvent::PointerButton {
                x: 0.4,
                y: 0.6,
                button: MouseButton::Middle,
                pressed: true,
                modifiers: Modifiers::default(),
            },
            InputEvent::Scroll {
                x: 0.5,
                y: 0.5,
                dx: -12.5,
                dy: 80.0,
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
                text: "Hello 世界 😀\nline 2\tend".to_string(),
            },
        ]
    }

    #[test]
    fn public_injector_is_send() {
        // The network layer holds `InputInjector` across `.await` in a
        // multi-threaded tokio task.
        assert_send::<InputInjector>();
    }

    #[test]
    fn public_api_dry_run_is_a_safe_noop() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::set("MIRA_INPUT_DRY_RUN", "1");
        // No Accessibility permission, no display and no real input needed.
        assert!(is_available());
        assert_ne!(permission(), InputPermission::Denied);
        // Must not open System Settings or show a prompt in dry run.
        request_permission();
        // Even an impossible monitor index works in dry run.
        let mut injector = InputInjector::new(usize::MAX).expect("dry-run new must succeed");
        for event in sample_events() {
            injector
                .apply(&event)
                .unwrap_or_else(|err| panic!("dry-run apply failed for {event:?}: {err}"));
        }
        // Repeated events at high rate are cheap no-ops.
        for _ in 0..500 {
            injector
                .apply(&InputEvent::PointerMove { x: 0.5, y: 0.5 })
                .expect("dry-run move");
        }
        // Dropping while a button is logically held (viewer disconnect
        // mid-drag) must be safe and must not touch the OS in dry run.
        let mut mid_drag = InputInjector::new(0).expect("dry-run new(0)");
        mid_drag
            .apply(&InputEvent::PointerButton {
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
                pressed: true,
                modifiers: Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
            })
            .expect("dry-run press");
        drop(mid_drag);

        // Without the environment variable the injector created while it was
        // set still must not inject (its mode was fixed at creation).
        let mut created_in_dry_run = InputInjector::new(0).expect("new while dry-run set");
        drop(_guard);
        created_in_dry_run
            .apply(&InputEvent::PointerMove { x: 0.1, y: 0.1 })
            .expect("injector created in dry run stays a no-op");
    }

    #[test]
    fn permission_is_reported_without_panicking() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Querying permission never prompts, injects or panics; every platform
        // reports one of the three variants.
        let p = permission();
        assert!(matches!(
            p,
            InputPermission::Granted | InputPermission::Denied | InputPermission::NotRequired
        ));
        assert_eq!(is_available(), p != InputPermission::Denied);
    }
}
