//! `--demo`: fake states cycled through the real tray, to check the icon,
//! tooltip and menu without a mouse. `--simulado`: a scripted simulated
//! mouse, read by the real device worker.

use std::time::Duration;

use crate::device_worker::{SimulatedMouse, Timing};
use crate::icon::IconState;
use crate::tray::TrayState;
use crate::vendor_events;

/// Delay between two demo states.
pub const STEP: Duration = Duration::from_secs(2);

const fn present(level: Option<u8>, charging: bool, asleep: bool) -> TrayState {
    TrayState {
        device: IconState::Present {
            level,
            charging,
            asleep,
        },
        settings: None,
        blocked: None,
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
        settings: None,
        blocked: None,
    },
    TrayState::UNKNOWN,
];

/// One step of the `--simulado` scenario: what the simulated mouse reports.
#[derive(Clone, Copy, Debug)]
pub struct SimStep {
    pub plugged: bool,
    pub level: u8,
    pub charging: bool,
    pub asleep: bool,
}

const fn sim(plugged: bool, level: u8, charging: bool, asleep: bool) -> SimStep {
    SimStep {
        plugged,
        level,
        charging,
        asleep,
    }
}

/// `--simulado`: changes applied in turn (every [`STEP`]) to the simulated
/// mouse, looping. The mouse also notifies them on its simulated event
/// interface, so the tray follows at once through the same listener as the
/// real mouse; unplugging and plugging back go through discovery.
pub const SIM_SCENARIO: [SimStep; 6] = [
    sim(true, 82, false, false),
    sim(true, 60, true, false),
    sim(true, 15, false, false),
    sim(true, 15, false, true),
    sim(false, 15, false, false),
    sim(true, 100, true, false),
];

/// Worker delays for `--simulado`: fast enough to follow the scenario.
pub const SIM_TIMING: Timing = Timing {
    poll: Duration::from_secs(1),
    fallback: Duration::from_secs(60),
    retry: Duration::from_secs(1),
    rediscover: Duration::from_secs(1),
    wake: Duration::from_millis(300),
    min_gap: Duration::from_secs(1),
    action_gap: Duration::from_secs(1),
};

/// Applies `step` to the simulated mouse and notifies it as the real mouse
/// would: a link event when falling asleep, a battery event otherwise.
pub fn apply(step: &SimStep, mouse: &SimulatedMouse) {
    mouse.set_battery(step.level, step.charging, step.asleep);
    mouse.set_plugged(step.plugged);
    let id = vendor_events::REPORT_ID;
    if step.asleep {
        mouse.emit(&[id, 0x06, 0, 0, 0, 0, 0, 0, 0]);
    } else {
        mouse.emit(&[id, 0x03, 0, step.level, u8::from(step.charging), 0, 0, 0, 0]);
    }
}
