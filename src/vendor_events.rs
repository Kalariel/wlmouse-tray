//! Decoding of the mouse's spontaneous notifications: input reports with ID 4
//! on the vendor "events" interface (`wlmouse_core::entrada::procurar(..)
//! .eventos`). Layout as decoded by `wlmouse_core::session` (`notificacao`):
//!
//! | byte 1 | meaning            | payload                                  |
//! |--------|--------------------|------------------------------------------|
//! | `0x01` | DPI stage (button) | `[2]` = stage, 1-based                   |
//! | `0x02` | active profile     | `[2]` = profile, 1-based (1..=`PERFIS`)  |
//! | `0x03` | battery            | `[3]` = level %, `[4] == 1` charging     |
//! | `0x04` | DPI stage          | `[3]` = stage, 1-based                   |
//! | `0x06` | link               | `[2] == 0` asleep / gone, else connected |
//!
//! Byte 0 is the report ID. Everything here is pure, so it is tested with
//! synthetic buffers.

use wlmouse_core::model::PERFIS;

use crate::device_worker::Poll;

/// Report ID of the vendor notifications.
pub const REPORT_ID: u8 = 4;

/// One decoded notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Battery level (1..=100) and charging flag.
    Battery { level: u8, charging: bool },
    /// The mouse fell asleep (`awake == false`) or is connected again.
    Link { awake: bool },
    /// Active profile, 1-based as sent.
    Profile(u8),
    /// Active DPI stage, 1-based as sent.
    DpiStage(u8),
    /// Any other notification (a setting changed...), by its code (byte 1).
    Other(u8),
}

/// Decodes one input report. `None` when it is not a vendor notification
/// (other report IDs share the interface: media keys, keyboard macros) or
/// is too short to carry a code.
pub fn decode(report: &[u8]) -> Option<Event> {
    if report.len() < 2 || report[0] != REPORT_ID {
        return None;
    }
    let at = |i: usize| report.get(i).copied().unwrap_or(0);
    Some(match at(1) {
        // A zero level is what upstream ignores too: not a real reading.
        0x03 if at(3) > 0 => Event::Battery {
            level: at(3).min(100),
            charging: at(4) == 1,
        },
        0x06 => Event::Link { awake: at(2) != 0 },
        // 1-based: 0 is not a profile / stage. Upstream ignores stage 0 and
        // clamps the profile to 1..=PERFIS; a profile 0 is dropped here
        // rather than guessed as profile 1.
        0x02 if at(2) > 0 => Event::Profile(at(2).min(PERFIS as u8)),
        0x01 if at(2) > 0 => Event::DpiStage(at(2)),
        0x04 if at(3) > 0 => Event::DpiStage(at(3)),
        code => Event::Other(code),
    })
}

impl Event {
    /// What the event says about the battery / link, in the same terms as a
    /// poll, for [`crate::device_worker::next_state`]. `None` for events that
    /// do not change the tray (profile, DPI, settings).
    pub fn reading(&self) -> Option<Poll> {
        match *self {
            Event::Battery { level, charging } => Some(Poll::Battery { level, charging }),
            Event::Link { awake: false } => Some(Poll::Asleep),
            Event::Link { awake: true } => Some(Poll::Woke),
            Event::Profile(_) | Event::DpiStage(_) | Event::Other(_) => None,
        }
    }
}

/// What the tray does not show yet but a future menu will (profile, DPI),
/// as last notified by the mouse. `None` until a notification arrives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseInfo {
    /// Active profile, 1-based.
    pub profile: Option<u8>,
    /// Active DPI stage, 1-based.
    pub dpi_stage: Option<u8>,
}

impl MouseInfo {
    /// Nothing notified yet.
    pub const NONE: MouseInfo = MouseInfo {
        profile: None,
        dpi_stage: None,
    };

    /// Folds `event` in. Returns whether anything changed.
    pub fn apply(&mut self, event: &Event) -> bool {
        let before = *self;
        match *event {
            Event::Profile(p) => {
                self.profile = Some(p);
                // Each profile has its own DPI stages: unknown until told.
                if before.profile != Some(p) {
                    self.dpi_stage = None;
                }
            }
            Event::DpiStage(s) => self.dpi_stage = Some(s),
            Event::Battery { .. } | Event::Link { .. } | Event::Other(_) => {}
        }
        *self != before
    }
}

/// `report` as hex bytes, for the debug log.
pub fn hex(report: &[u8]) -> String {
    let mut out = String::with_capacity(report.len() * 3);
    for (i, b) in report.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 9-byte report ID 4 (ID + 8 data bytes, as in the descriptor).
    fn report(bytes: &[u8]) -> Vec<u8> {
        let mut r = vec![0u8; 9];
        r[0] = REPORT_ID;
        r[1..=bytes.len()].copy_from_slice(bytes);
        r
    }

    #[test]
    fn decodes_battery() {
        assert_eq!(
            decode(&report(&[0x03, 0x00, 93, 0x01])),
            Some(Event::Battery {
                level: 93,
                charging: true
            })
        );
        assert_eq!(
            decode(&report(&[0x03, 0x00, 96, 0x00])),
            Some(Event::Battery {
                level: 96,
                charging: false
            })
        );
        // Only 1 means charging; levels are clamped; 0 is not a reading.
        assert_eq!(
            decode(&report(&[0x03, 0x00, 150, 0x02])),
            Some(Event::Battery {
                level: 100,
                charging: false
            })
        );
        assert_eq!(
            decode(&report(&[0x03, 0x00, 0, 0x01])),
            Some(Event::Other(0x03))
        );
        // Short report: missing bytes read as 0.
        assert_eq!(decode(&[REPORT_ID, 0x03]), Some(Event::Other(0x03)));
    }

    #[test]
    fn decodes_link_profile_dpi() {
        assert_eq!(
            decode(&report(&[0x06, 0x00])),
            Some(Event::Link { awake: false })
        );
        assert_eq!(
            decode(&report(&[0x06, 0x01])),
            Some(Event::Link { awake: true })
        );
        assert_eq!(decode(&report(&[0x02, 0x03])), Some(Event::Profile(3)));
        assert_eq!(decode(&report(&[0x01, 0x02])), Some(Event::DpiStage(2)));
        assert_eq!(
            decode(&report(&[0x04, 0x09, 0x05])),
            Some(Event::DpiStage(5))
        );
        assert_eq!(decode(&report(&[0x22, 0x01])), Some(Event::Other(0x22)));
    }

    #[test]
    fn zero_profile_or_stage_is_not_one() {
        assert_eq!(decode(&report(&[0x02, 0x00])), Some(Event::Other(0x02)));
        assert_eq!(decode(&report(&[0x01, 0x00])), Some(Event::Other(0x01)));
        assert_eq!(
            decode(&report(&[0x04, 0x09, 0x00])),
            Some(Event::Other(0x04))
        );
        // Profiles past the last one are clamped, as upstream does.
        assert_eq!(
            decode(&report(&[0x02, 0x09])),
            Some(Event::Profile(PERFIS as u8))
        );
        // So nothing reaches the menu info.
        let mut info = MouseInfo::NONE;
        for r in [[0x02, 0x00], [0x01, 0x00]] {
            assert!(!info.apply(&decode(&report(&r)).unwrap()));
        }
        assert_eq!(info, MouseInfo::NONE);
    }

    #[test]
    fn ignores_other_reports() {
        // Consumer control (ID 1), keyboard (ID 3), too short, empty.
        assert_eq!(decode(&[0x01, 0xe9, 0x00]), None);
        assert_eq!(decode(&[0x03, 0x00, 0x00, 0x04]), None);
        assert_eq!(decode(&[REPORT_ID]), None);
        assert_eq!(decode(&[]), None);
    }

    #[test]
    fn readings() {
        let battery = Event::Battery {
            level: 50,
            charging: true,
        };
        assert_eq!(
            battery.reading(),
            Some(Poll::Battery {
                level: 50,
                charging: true
            })
        );
        assert_eq!(Event::Link { awake: false }.reading(), Some(Poll::Asleep));
        assert_eq!(Event::Link { awake: true }.reading(), Some(Poll::Woke));
        assert_eq!(Event::Profile(1).reading(), None);
        assert_eq!(Event::DpiStage(1).reading(), None);
        assert_eq!(Event::Other(0x22).reading(), None);
    }

    #[test]
    fn mouse_info() {
        let mut info = MouseInfo::default();
        assert!(info.apply(&Event::DpiStage(2)));
        assert!(!info.apply(&Event::DpiStage(2)));
        assert!(info.apply(&Event::Profile(1)));
        assert_eq!(
            info,
            MouseInfo {
                profile: Some(1),
                dpi_stage: None
            }
        );
        assert!(info.apply(&Event::DpiStage(4)));
        // Same profile again keeps the stage.
        assert!(!info.apply(&Event::Profile(1)));
        assert_eq!(info.dpi_stage, Some(4));
        assert!(!info.apply(&Event::Link { awake: true }));
    }

    #[test]
    fn hex_dump() {
        assert_eq!(hex(&[0x04, 0x03, 0x00, 0x5d]), "04 03 00 5d");
        assert_eq!(hex(&[]), "");
    }
}
