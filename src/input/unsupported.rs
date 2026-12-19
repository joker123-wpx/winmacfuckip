//! Fallback backend for operating systems without a native injector.
//!
//! Remote control is unavailable here, but `MIRA_INPUT_DRY_RUN=1` still works
//! so network/automation tests can exercise the session without real input.

use super::common::dry_run;
use super::types::InputEvent;
use super::InputPermission;

pub(crate) struct Injector {
    dry_run: bool,
}

impl Injector {
    pub fn new(_monitor_index: usize) -> Result<Self, String> {
        if dry_run() {
            Ok(Self { dry_run: true })
        } else {
            Err("当前系统暂不支持远程控制".to_string())
        }
    }

    pub fn apply(&mut self, _event: &InputEvent) -> Result<(), String> {
        if self.dry_run || dry_run() {
            Ok(())
        } else {
            Err("当前系统暂不支持远程控制".to_string())
        }
    }
}

pub(crate) fn permission() -> InputPermission {
    if dry_run() {
        InputPermission::Granted
    } else {
        InputPermission::Denied
    }
}

pub(crate) fn request_permission() {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::common::{assert_send, EnvGuard, ENV_LOCK};
    use crate::input::types::{KeyCode, Modifiers, MouseButton};

    #[test]
    fn injector_is_send() {
        assert_send::<Injector>();
        assert_send::<crate::input::InputInjector>();
    }

    #[test]
    fn dry_run_is_a_noop() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::set("MIRA_INPUT_DRY_RUN", "1");
        assert_eq!(permission(), InputPermission::Granted);
        let mut injector = Injector::new(0).expect("dry-run new");
        for event in [
            InputEvent::PointerMove { x: 0.5, y: 0.5 },
            InputEvent::PointerButton {
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
                pressed: true,
                modifiers: Modifiers::default(),
            },
            InputEvent::Scroll {
                x: 0.5,
                y: 0.5,
                dx: 0.0,
                dy: 40.0,
            },
            InputEvent::KeyTap {
                key: KeyCode::Enter,
                modifiers: Modifiers::default(),
            },
            InputEvent::Text {
                text: "hi".to_string(),
            },
        ] {
            injector.apply(&event).expect("dry-run apply");
        }
    }
}
