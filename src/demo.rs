//! `--demo`: fake states cycled through the real tray, to check the icon,
//! tooltip and menu without a mouse. `--simulado`: a scripted simulated
//! mouse, read by the real device worker.

use std::time::Duration;

use crate::device_worker::{SimulatedMouse, Timing};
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
/// mouse, looping. The device worker polls it like the real one, so the tray
/// follows with up to [`SIM_TIMING`] of delay.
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
    retry: Duration::from_secs(1),
};

/// Applies `step` to the simulated mouse.
pub fn apply(step: &SimStep, mouse: &SimulatedMouse) {
    mouse.set_battery(step.level, step.charging, step.asleep);
    mouse.set_plugged(step.plugged);
}
