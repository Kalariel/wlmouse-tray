//! Low-battery desktop notifications.
//!
//! Three pieces, so that the decision logic is testable without D-Bus:
//!
//! - [`Latch`] is the pure rule "which state deserves a notification": each
//!   threshold ([`LOW`], then [`CRITICAL`]) fires once on the way down and
//!   is re-armed only when the level goes back above [`REARM_ABOVE`], so
//!   neither a level jittering around a threshold nor a flickering charging
//!   flag (loose cable) spams.
//! - [`AlertingSink`] wraps the tray's [`StateSink`]: it runs every state
//!   pushed by the device worker through the latch and hands any alert to
//!   the sender thread over a channel, without waiting.
//! - [`Notifier`] owns that thread, which talks to
//!   `org.freedesktop.Notifications` through `notify-rust` (blocking zbus on
//!   the async-io executor, no tokio). A D-Bus call may take up to the bus
//!   timeout when no notification server answers; that must not delay the
//!   tray, hence the thread. A failure is logged once, then dropped.

use std::cell::Cell;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use notify_rust::{Notification, Urgency};

use crate::device_worker::StateSink;
use crate::i18n::{Lang, SharedLang};
use crate::icon::IconState;
use crate::tray::TrayState;

/// First warning: level at or below this percentage, not charging.
pub const LOW: u8 = 20;
/// Second, critical warning.
pub const CRITICAL: u8 = 10;
/// Both warnings are re-armed once the level is strictly above this: the
/// 5-point gap absorbs readings bouncing around [`LOW`]. Charging alone does
/// not re-arm, so a charging flag flickering at a low level stays quiet.
pub const REARM_ABOVE: u8 = 25;

/// Application name given to the notification server.
const APP_NAME: &str = "wlmouse-tray";
/// Themed icon of the notifications.
const ICON: &str = "input-mouse";

/// A notification to show, with the level that triggered it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alert {
    /// At or below [`LOW`].
    Low(u8),
    /// At or below [`CRITICAL`].
    Critical(u8),
}

impl Alert {
    /// Notification title in `lang`, e.g. "Beast Max mouse: 20%".
    pub fn summary(&self, lang: Lang) -> String {
        let (Alert::Low(level) | Alert::Critical(level)) = *self;
        lang.battery_summary(level.min(100))
    }

    pub fn body(&self, lang: Lang) -> &'static str {
        match self {
            Alert::Low(_) => lang.low_body(),
            Alert::Critical(_) => lang.critical_body(),
        }
    }

    pub fn urgency(&self) -> Urgency {
        match self {
            Alert::Low(_) => Urgency::Normal,
            Alert::Critical(_) => Urgency::Critical,
        }
    }
}

/// Which warnings may still fire. Starts with both armed, so a daemon
/// started below a threshold warns once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Latch {
    low: bool,
    critical: bool,
}

impl Default for Latch {
    fn default() -> Self {
        Latch::ARMED
    }
}

impl Latch {
    pub const ARMED: Latch = Latch {
        low: true,
        critical: true,
    };

    /// Feeds one state; returns the alert to show, if any.
    ///
    /// - Unknown level (including a reported 0, never a real reading) or no
    ///   mouse: ignored (neither fires nor re-arms).
    /// - Level above [`REARM_ABOVE`], charging or not: re-arms both.
    /// - Charging otherwise: never fires, re-arms nothing.
    /// - At or below [`CRITICAL`] while armed: fires [`Alert::Critical`] and
    ///   disarms both (no "low" warning after the critical one).
    /// - At or below [`LOW`] while armed: fires [`Alert::Low`].
    ///
    /// Asleep with a known level counts like awake: the battery does not
    /// recharge while the mouse sleeps.
    pub fn update(&mut self, device: &IconState) -> Option<Alert> {
        let IconState::Present {
            level: Some(level),
            charging,
            ..
        } = *device
        else {
            return None;
        };
        if level == 0 {
            return None;
        }
        if level > REARM_ABOVE {
            *self = Latch::ARMED;
            return None;
        }
        if charging {
            return None;
        }
        if level <= CRITICAL && self.critical {
            self.critical = false;
            self.low = false;
            return Some(Alert::Critical(level));
        }
        if level <= LOW && self.low {
            self.low = false;
            return Some(Alert::Low(level));
        }
        None
    }
}

/// [`StateSink`] that forwards every state to `inner` and queues the
/// alerts the [`Latch`] raises for the [`Notifier`].
pub struct AlertingSink<S> {
    inner: S,
    latch: Cell<Latch>,
    alerts: Sender<Alert>,
}

impl<S: StateSink> AlertingSink<S> {
    pub fn new(inner: S, notifier: &Notifier) -> Self {
        AlertingSink {
            inner,
            latch: Cell::new(Latch::ARMED),
            alerts: notifier.alerts.clone(),
        }
    }
}

impl<S: StateSink> StateSink for AlertingSink<S> {
    fn push(&self, state: TrayState) -> bool {
        let mut latch = self.latch.get();
        if let Some(alert) = latch.update(&state.device) {
            // The notifier thread only goes away with the process; a closed
            // channel just means no notification.
            let _ = self.alerts.send(alert);
        }
        self.latch.set(latch);
        self.inner.push(state)
    }
}

/// Handle on the notification thread. The thread ends when every sender
/// (this handle and the sinks) is dropped; it is not joined, so a D-Bus call
/// stuck at exit cannot delay "Quit".
pub struct Notifier {
    alerts: Sender<Alert>,
}

impl Notifier {
    /// Starts the thread showing notifications through D-Bus, in the
    /// language `lang` holds when each one is shown.
    pub fn spawn(lang: SharedLang) -> std::io::Result<Notifier> {
        Notifier::spawn_with(move |alert, replaces| show(alert, replaces, lang.get()))
    }

    /// [`Notifier::spawn`] with the delivery injected. `deliver` gets the
    /// alert and the id of the previous notification (replaced, so a
    /// critical warning takes the place of the low one) and returns the new
    /// id.
    fn spawn_with(
        deliver: impl FnMut(Alert, Option<u32>) -> Result<u32, String> + Send + 'static,
    ) -> std::io::Result<Notifier> {
        let (alerts, rx) = mpsc::channel();
        thread::Builder::new()
            .name("notifier".to_owned())
            .spawn(move || deliver_all(&rx, deliver, &mut |e| eprintln!("{e}")))?;
        Ok(Notifier { alerts })
    }
}

/// The thread body: delivers alerts until the channel closes. The first
/// failure is passed to `log`, later ones are dropped silently.
fn deliver_all(
    rx: &Receiver<Alert>,
    mut deliver: impl FnMut(Alert, Option<u32>) -> Result<u32, String>,
    log: &mut dyn FnMut(String),
) {
    let mut last_id = None;
    let mut warned = false;
    for alert in rx {
        match deliver(alert, last_id) {
            Ok(id) => last_id = Some(id),
            Err(e) => {
                if !warned {
                    warned = true;
                    log(format!(
                        "wlmouse-tray : impossible d'afficher la notification de batterie \
                         faible ({e}) ; les suivantes seront ignorées sans message"
                    ));
                }
            }
        }
    }
}

/// Shows `alert` in `lang` through `org.freedesktop.Notifications`.
fn show(alert: Alert, replaces: Option<u32>, lang: Lang) -> Result<u32, String> {
    let mut n = Notification::new();
    n.appname(APP_NAME)
        .summary(&alert.summary(lang))
        .body(alert.body(lang))
        .icon(ICON)
        .urgency(alert.urgency());
    if let Some(id) = replaces {
        n.id(id);
    }
    n.show().map(|h| h.id()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn on_battery(level: u8) -> IconState {
        IconState::Present {
            level: Some(level),
            charging: false,
            asleep: false,
        }
    }

    fn charging(level: u8) -> IconState {
        IconState::Present {
            level: Some(level),
            charging: true,
            asleep: false,
        }
    }

    /// Alerts raised by feeding `states` in order to a fresh latch.
    fn run(states: &[IconState]) -> Vec<Option<Alert>> {
        let mut latch = Latch::default();
        states.iter().map(|s| latch.update(s)).collect()
    }

    #[test]
    fn discharge_charge_discharge() {
        use Alert::*;
        let got = run(&[
            on_battery(30),
            on_battery(19),
            on_battery(15),
            on_battery(9),
            on_battery(5),
            charging(9),
            charging(30),
            on_battery(30),
            on_battery(19),
            on_battery(10),
        ]);
        assert_eq!(
            got,
            [
                None,
                Some(Low(19)),
                None,
                Some(Critical(9)),
                None,
                None,
                None,
                None,
                Some(Low(19)),
                Some(Critical(10)),
            ]
        );
    }

    #[test]
    fn exact_thresholds_fire() {
        assert_eq!(run(&[on_battery(20)]), [Some(Alert::Low(20))]);
        assert_eq!(run(&[on_battery(10)]), [Some(Alert::Critical(10))]);
        assert_eq!(
            run(&[on_battery(21), on_battery(11)]),
            [None, Some(Alert::Low(11))]
        );
    }

    #[test]
    fn starting_low_warns_once() {
        assert_eq!(
            run(&[on_battery(8), on_battery(8), on_battery(7)]),
            [Some(Alert::Critical(8)), None, None]
        );
        assert_eq!(
            run(&[on_battery(15), on_battery(16)]),
            [Some(Alert::Low(15)), None]
        );
    }

    #[test]
    fn jitter_below_rearm_does_not_spam() {
        let states: Vec<_> = [20, 21, 20, 21, 25, 20, 19]
            .into_iter()
            .map(on_battery)
            .collect();
        let got = run(&states);
        assert_eq!(got[0], Some(Alert::Low(20)));
        assert!(got[1..].iter().all(Option::is_none), "{got:?}");
        // Above 25 re-arms.
        assert_eq!(
            run(&[on_battery(20), on_battery(26), on_battery(20)]),
            [Some(Alert::Low(20)), None, Some(Alert::Low(20))]
        );
    }

    #[test]
    fn charging_never_fires_and_rearms_only_above_25() {
        assert_eq!(run(&[charging(5), charging(15)]), [None, None]);
        // Loose cable: the charging flag flickers at a critical level.
        assert_eq!(
            run(&[
                on_battery(9),
                charging(9),
                on_battery(9),
                charging(9),
                on_battery(9),
            ]),
            [Some(Alert::Critical(9)), None, None, None, None]
        );
        // Charged past 25 %: both warnings fire again on the way down.
        assert_eq!(
            run(&[on_battery(9), charging(9), charging(30), on_battery(19)]),
            [Some(Alert::Critical(9)), None, None, Some(Alert::Low(19))]
        );
        // Charging to 25 % exactly is not enough.
        assert_eq!(
            run(&[on_battery(19), charging(25), on_battery(19)]),
            [Some(Alert::Low(19)), None, None]
        );
    }

    #[test]
    fn zero_level_is_ignored() {
        assert_eq!(
            run(&[on_battery(0), on_battery(0), on_battery(19)]),
            [None, None, Some(Alert::Low(19))]
        );
        assert_eq!(
            run(&[on_battery(9), on_battery(0), on_battery(9)]),
            [Some(Alert::Critical(9)), None, None]
        );
    }

    #[test]
    fn unknown_level_and_disconnected_are_ignored() {
        let unknown = IconState::Present {
            level: None,
            charging: false,
            asleep: false,
        };
        let unknown_charging = IconState::Present {
            level: None,
            charging: true,
            asleep: false,
        };
        assert_eq!(
            run(&[
                unknown,
                IconState::Disconnected,
                on_battery(19),
                unknown_charging,
                IconState::Disconnected,
                on_battery(19),
            ]),
            [None, None, Some(Alert::Low(19)), None, None, None]
        );
    }

    #[test]
    fn asleep_with_known_level_counts() {
        let asleep = IconState::Present {
            level: Some(18),
            charging: false,
            asleep: true,
        };
        assert_eq!(run(&[asleep, on_battery(18)]), [Some(Alert::Low(18)), None]);
    }

    #[test]
    fn texts_in_both_languages() {
        assert_eq!(Alert::Low(20).summary(Lang::Fr), "Souris Beast Max : 20 %");
        assert_eq!(Alert::Low(20).body(Lang::Fr), "Pense à la brancher.");
        assert_eq!(
            Alert::Critical(9).summary(Lang::Fr),
            "Souris Beast Max : 9 %"
        );
        assert_eq!(Alert::Low(20).summary(Lang::En), "Beast Max mouse: 20%");
        assert_eq!(Alert::Low(20).body(Lang::En), "Remember to plug it in.");
        assert_eq!(
            Alert::Critical(9).body(Lang::En),
            "Battery almost empty: plug it in now."
        );
        assert_eq!(Alert::Low(20).urgency(), Urgency::Normal);
        assert_eq!(Alert::Critical(9).urgency(), Urgency::Critical);
    }

    #[test]
    fn sink_forwards_states_and_queues_alerts() {
        let (alerts, alerts_rx) = mpsc::channel();
        let (states, states_rx) = mpsc::channel();
        let sink = AlertingSink {
            inner: states,
            latch: Cell::new(Latch::ARMED),
            alerts,
        };
        let state = |device| TrayState {
            device,
            ..TrayState::UNKNOWN
        };
        assert!(sink.push(state(on_battery(19))));
        assert!(sink.push(state(on_battery(18))));
        assert_eq!(states_rx.try_iter().count(), 2);
        assert_eq!(alerts_rx.try_iter().collect::<Vec<_>>(), [Alert::Low(19)]);
        // A gone notifier does not stop the tray updates.
        drop(alerts_rx);
        assert!(sink.push(state(on_battery(5))));
    }

    #[test]
    fn delivery_replaces_previous_and_logs_first_failure_only() {
        let (tx, rx) = mpsc::channel();
        for alert in [
            Alert::Low(19),
            Alert::Critical(9),
            Alert::Low(19),
            Alert::Low(18),
        ] {
            tx.send(alert).unwrap();
        }
        drop(tx);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let mut n = 0;
        let mut logs = Vec::new();
        deliver_all(
            &rx,
            move |alert, replaces| {
                seen.lock().unwrap().push((alert, replaces));
                n += 1;
                if n <= 2 {
                    Ok(n * 10)
                } else {
                    Err(format!("échec {n}"))
                }
            },
            &mut |msg| logs.push(msg),
        );
        assert_eq!(
            *calls.lock().unwrap(),
            [
                (Alert::Low(19), None),
                (Alert::Critical(9), Some(10)),
                (Alert::Low(19), Some(20)),
                (Alert::Low(18), Some(20)),
            ]
        );
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains("échec 3"), "{logs:?}");
    }

    #[test]
    fn spawned_notifier_delivers() {
        let (done, done_rx) = mpsc::channel();
        let notifier = Notifier::spawn_with(move |alert, _| {
            done.send(alert).unwrap();
            Ok(1)
        })
        .unwrap();
        let (inner, _states) = mpsc::channel::<TrayState>();
        let sink = AlertingSink::new(inner, &notifier);
        sink.push(TrayState {
            device: on_battery(4),
            ..TrayState::UNKNOWN
        });
        assert_eq!(
            done_rx.recv_timeout(std::time::Duration::from_secs(5)),
            Ok(Alert::Critical(4))
        );
    }

    /// Manual check: shows a real "low" then "critical" notification on the
    /// session bus (`cargo test -- --ignored shows_real_notifications`).
    #[test]
    #[ignore = "shows notifications on the desktop"]
    fn shows_real_notifications() {
        let lang = Lang::from_env();
        let id = show(Alert::Low(20), None, lang).unwrap();
        show(Alert::Critical(9), Some(id), lang).unwrap();
    }
}
