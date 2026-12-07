//! `--demo`: fake states cycled through the real tray, to check the icon,
//! tooltip and menu without a mouse.

use std::time::Duration;

use crate::icon::IconState;
use crate::tray::TrayState;

/// Delay between two demo states.
pub const STEP: Duration = Duration::from_secs(2);

const fn present(level: Option<u8>, charging: bool, asleep: bool) -> TrayState {
    TrayState {
        device: IconState::Present {
            level,
            charging,
            asleep,
        },
    }
}

/// States shown in turn, looping.
pub const STATES: [TrayState; 8] = [
    present(Some(78), false, false),
    present(Some(42), true, false),
    present(Some(15), false, false),
    present(Some(5), false, false),
    present(Some(100), true, false),
    present(Some(42), false, true),
    TrayState {
        device: IconState::Disconnected,
    },
    TrayState::UNKNOWN,
];
