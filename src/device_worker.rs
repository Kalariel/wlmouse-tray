//! Background thread reading the battery through `wlmouse-core` and pushing
//! [`TrayState`] updates to the tray.
//!
//! The pieces are split so that the state logic is testable without I/O:
//!
//! - [`Connector`] finds and opens the mouse. [`RealMouse`] goes through
//!   `/dev/hidrawN`; [`SimulatedMouse`] wraps `wlmouse_core`'s
//!   [`MouseSimulado`], which implements the same `Transport` trait as the
//!   real hidraw node, so both yield a plain [`Device`].
//! - [`poll_once`] does one open → `bateria()` → close cycle and classifies
//!   the outcome as a [`Poll`].
//! - [`next_state`] is the pure transition `(previous state, poll) → state`.
//! - [`Worker`] runs the loop on its own thread and stops promptly when asked.
//!
//! The device is never kept open between polls: the official configurator
//! (`wlmouse-app`) talks over the same feature report, which has no sequence
//! number, so holding it would only widen the window for collisions.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wlmouse_core::device::{Device, Erro, Res, Tempos};
use wlmouse_core::protocol::Frame;
use wlmouse_core::simulado::MouseSimulado;
use wlmouse_core::transport::{self, Ligacao, Transport};

use crate::icon::IconState;
use crate::tray::{TrayHandle, TrayState};

/// Delay between two battery reads while the mouse is found.
// TODO(config): read from the config file.
pub const POLL_INTERVAL: Duration = Duration::from_secs(30);

/// Delay between two discovery attempts while no mouse is found. Discovery
/// only scans `/sys/class/hidraw`, so this stays cheap.
pub const DISCOVERY_RETRY: Duration = Duration::from_secs(1);

/// Loop delays of a [`Worker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// After a poll that found the device (awake, asleep or failing).
    pub poll: Duration,
    /// After a poll that found no device.
    pub retry: Duration,
}

impl Timing {
    pub const DEFAULT: Timing = Timing {
        poll: POLL_INTERVAL,
        retry: DISCOVERY_RETRY,
    };
}

/// Outcome of one poll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Poll {
    /// The mouse answered.
    Battery { level: u8, charging: bool },
    /// The receiver answered but the mouse did not (`A0`): it is asleep.
    Asleep,
    /// No receiver / cable found, or it went away during the command.
    Absent,
    /// Anything else (refused command, I/O or permission error...). Treated
    /// as transient: the displayed state is kept. Holds a French message.
    Failed(String),
}

/// Pure state transition: what the tray should show after `poll`, given
/// what it showed before.
pub fn next_state(prev: TrayState, poll: &Poll) -> TrayState {
    let device = match *poll {
        Poll::Battery { level, charging } => IconState::Present {
            level: Some(level.min(100)),
            charging,
            asleep: false,
        },
        Poll::Asleep => IconState::Present {
            // Keep the last level read; a sleeping mouse is not charging
            // (on the cable it does not sleep).
            level: match prev.device {
                IconState::Present { level, .. } => level,
                IconState::Disconnected => None,
            },
            charging: false,
            asleep: true,
        },
        Poll::Absent => IconState::Disconnected,
        Poll::Failed(_) => prev.device,
    };
    TrayState { device }
}

/// Maps the result of `Device::bateria()` to a [`Poll`].
pub fn classify(result: Res<(u8, bool)>) -> Poll {
    match result {
        Ok((level, charging)) => Poll::Battery { level, charging },
        Err(Erro::MouseAusente) => Poll::Asleep,
        Err(e) if e.desconectou() => Poll::Absent,
        Err(e) => Poll::Failed(format!("lecture de la batterie : {e}")),
    }
}

/// How the worker reaches the mouse.
pub trait Connector: Send + 'static {
    /// Looks for the mouse and opens it. `Ok(None)` when nothing is plugged
    /// in. The returned device is dropped (closed) right after the poll.
    fn connect(&mut self) -> io::Result<Option<Device>>;
}

/// The real mouse, through its vendor command interface on `/dev/hidrawN`
/// (cable preferred over the receiver, as `transport::procurar` sorts them).
pub struct RealMouse;

impl Connector for RealMouse {
    fn connect(&mut self) -> io::Result<Option<Device>> {
        let Some(found) = transport::procurar().into_iter().next() else {
            return Ok(None);
        };
        Device::open(&found.caminho, found.ligacao).map(Some)
    }
}

/// `wlmouse_core`'s simulated mouse, plus an "unplugged" switch the
/// simulator itself does not have. Clones share the same mouse and switch.
#[derive(Clone)]
pub struct SimulatedMouse {
    pub mouse: MouseSimulado,
    plugged: Arc<AtomicBool>,
    /// Overrides the retry delays of the opened [`Device`] (tests use short
    /// ones so "asleep" does not cost half a second).
    pub tempos: Option<Tempos>,
}

impl Default for SimulatedMouse {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulatedMouse {
    /// A plugged-in simulated mouse (82 %, not charging, awake).
    pub fn new() -> Self {
        SimulatedMouse {
            mouse: MouseSimulado::new(),
            plugged: Arc::new(AtomicBool::new(true)),
            tempos: None,
        }
    }

    /// Plugs or unplugs the simulated receiver. While unplugged, discovery
    /// finds nothing and an already open device fails like a removed one.
    pub fn set_plugged(&self, plugged: bool) {
        self.plugged.store(plugged, Ordering::SeqCst);
    }

    /// Sets what the simulated mouse reports.
    pub fn set_battery(&self, level: u8, charging: bool, asleep: bool) {
        let mut st = self.mouse.st.lock().unwrap_or_else(|e| e.into_inner());
        st.bateria = (level, charging);
        st.dormindo = asleep;
    }
}

impl Connector for SimulatedMouse {
    fn connect(&mut self) -> io::Result<Option<Device>> {
        if !self.plugged.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let link = SimulatedLink {
            mouse: self.mouse.clone(),
            plugged: Arc::clone(&self.plugged),
        };
        let mut device = Device::new(Box::new(link), Ligacao::Receptor8k);
        if let Some(tempos) = self.tempos {
            device.tempos = tempos;
        }
        Ok(Some(device))
    }
}

/// Transport of an opened [`SimulatedMouse`]: fails with `BrokenPipe` (what
/// the real hidraw transport reports on ENODEV) once unplugged.
struct SimulatedLink {
    mouse: MouseSimulado,
    plugged: Arc<AtomicBool>,
}

impl SimulatedLink {
    fn check(&self) -> io::Result<()> {
        if self.plugged.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "receptor simulé débranché",
            ))
        }
    }
}

impl Transport for SimulatedLink {
    fn set_feature(&mut self, f: &Frame) -> io::Result<()> {
        self.check()?;
        self.mouse.set_feature(f)
    }

    fn get_feature(&mut self) -> io::Result<Vec<u8>> {
        self.check()?;
        self.mouse.get_feature()
    }

    fn describe(&self) -> String {
        self.mouse.describe()
    }
}

/// One poll: discover and open, read the battery once, close.
pub fn poll_once(connector: &mut dyn Connector) -> Poll {
    let mut device = match connector.connect() {
        Ok(Some(device)) => device,
        // Nothing found, or the node vanished between discovery and open.
        Ok(None) => return Poll::Absent,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Poll::Absent,
        Err(e) => return Poll::Failed(format!("ouverture de la souris : {e}")),
    };
    let result = device.bateria();
    drop(device);
    classify(result)
}

/// Where the worker sends states. Returns `false` once the receiver is gone,
/// which stops the worker.
pub trait StateSink: Send + 'static {
    fn push(&self, state: TrayState) -> bool;
}

impl StateSink for TrayHandle {
    fn push(&self, state: TrayState) -> bool {
        self.set_state(state)
    }
}

impl StateSink for Sender<TrayState> {
    fn push(&self, state: TrayState) -> bool {
        self.send(state).is_ok()
    }
}

/// The running worker thread.
pub struct Worker {
    stop: Sender<()>,
    thread: JoinHandle<()>,
}

impl Worker {
    /// Starts polling at once. `initial` is what the sink currently shows:
    /// only changes are pushed.
    pub fn spawn(
        connector: impl Connector,
        sink: impl StateSink,
        initial: TrayState,
        timing: Timing,
    ) -> io::Result<Worker> {
        let (stop, stop_rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("device-worker".to_owned())
            .spawn(move || run(connector, sink, initial, timing, stop_rx))?;
        Ok(Worker { stop, thread })
    }

    /// Asks the worker to stop and waits for it. A poll in progress finishes
    /// first (at most ~0.5 s, the "asleep" timeout of `wlmouse-core`).
    pub fn stop(self) {
        let _ = self.stop.send(());
        if self.thread.join().is_err() {
            eprintln!("wlmouse-tray : le fil de lecture de la souris a paniqué");
        }
    }
}

fn run(
    mut connector: impl Connector,
    sink: impl StateSink,
    initial: TrayState,
    timing: Timing,
    stop: mpsc::Receiver<()>,
) {
    let mut state = initial;
    let mut last_error: Option<String> = None;
    loop {
        // TODO(round 6): before touching the device, take an exclusive flock
        // on $XDG_RUNTIME_DIR/wlmouse.lock (shared with wlmouse-app) for the
        // duration of the command, and skip the poll entirely (keeping
        // `state`) while a `wlmouse-app` process is running.
        let poll = poll_once(&mut connector);

        // Report each distinct failure once, not every poll.
        match &poll {
            Poll::Failed(msg) => {
                if last_error.as_deref() != Some(msg.as_str()) {
                    eprintln!("wlmouse-tray : {msg}");
                    last_error = Some(msg.clone());
                }
            }
            _ => last_error = None,
        }

        let next = next_state(state, &poll);
        if next != state {
            if !sink.push(next) {
                return;
            }
            state = next;
        }

        let wait = if poll == Poll::Absent {
            timing.retry
        } else {
            timing.poll
        };
        // TODO(round 5): while the mouse is present, listen passively on its
        // input interface (`wlmouse_core::entrada::procurar(..).eventos`,
        // `Leitor::open` / `ler`, report ID 4: 0x03 battery [3]=% [4]==1
        // charging, 0x06 connected/asleep, 0x02 profile, 0x01/0x04 DPI) and
        // fold those events through `next_state` here, keeping this poll as
        // a slow fallback. The wait must stay interruptible by `stop`.
        match stop.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => {}
            // Stop requested, or the Worker was dropped.
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn present(level: Option<u8>, charging: bool, asleep: bool) -> TrayState {
        TrayState {
            device: IconState::Present {
                level,
                charging,
                asleep,
            },
        }
    }

    const DISCONNECTED: TrayState = TrayState {
        device: IconState::Disconnected,
    };

    /// Simulated mouse with short timeouts: "asleep" answers in ~40 ms.
    fn sim() -> SimulatedMouse {
        let mut sim = SimulatedMouse::new();
        sim.tempos = Some(Tempos {
            espera: Duration::from_millis(20),
            tentativas: 2,
            intervalo: Duration::from_micros(50),
        });
        sim
    }

    #[test]
    fn next_state_transitions() {
        let ok = Poll::Battery {
            level: 78,
            charging: true,
        };
        assert_eq!(
            next_state(TrayState::UNKNOWN, &ok),
            present(Some(78), true, false)
        );
        assert_eq!(
            next_state(DISCONNECTED, &ok),
            present(Some(78), true, false)
        );
        // Asleep keeps the last level, drops charging.
        assert_eq!(
            next_state(present(Some(78), true, false), &Poll::Asleep),
            present(Some(78), false, true)
        );
        assert_eq!(
            next_state(DISCONNECTED, &Poll::Asleep),
            present(None, false, true)
        );
        assert_eq!(
            next_state(present(Some(78), false, false), &Poll::Absent),
            DISCONNECTED
        );
        // Failures keep whatever was shown.
        let failed = Poll::Failed("x".to_owned());
        for prev in [
            TrayState::UNKNOWN,
            DISCONNECTED,
            present(Some(5), false, true),
        ] {
            assert_eq!(next_state(prev, &failed), prev);
        }
        // Out-of-range levels are clamped.
        assert_eq!(
            next_state(
                DISCONNECTED,
                &Poll::Battery {
                    level: 150,
                    charging: false
                }
            ),
            present(Some(100), false, false)
        );
    }

    #[test]
    fn classify_maps_driver_errors() {
        assert_eq!(
            classify(Ok((42, false))),
            Poll::Battery {
                level: 42,
                charging: false
            }
        );
        assert_eq!(classify(Err(Erro::MouseAusente)), Poll::Asleep);
        assert_eq!(classify(Err(Erro::Desconectado)), Poll::Absent);
        assert_eq!(
            classify(Err(Erro::Io(io::Error::from(io::ErrorKind::BrokenPipe)))),
            Poll::Absent
        );
        assert!(matches!(
            classify(Err(Erro::Recusado(0xA3))),
            Poll::Failed(_)
        ));
        assert!(matches!(
            classify(Err(Erro::Io(io::Error::from(
                io::ErrorKind::PermissionDenied
            )))),
            Poll::Failed(_)
        ));
    }

    #[test]
    fn simulated_ok_asleep_unplugged_replugged() {
        let mut sim = sim();
        let mut state = TrayState::UNKNOWN;
        let mut step = |sim: &mut SimulatedMouse| {
            state = next_state(state, &poll_once(sim));
            state
        };

        // Default simulated mouse: 82 %, not charging.
        assert_eq!(step(&mut sim), present(Some(82), false, false));

        sim.set_battery(60, true, false);
        assert_eq!(step(&mut sim), present(Some(60), true, false));

        sim.set_battery(60, false, true);
        assert_eq!(step(&mut sim), present(Some(60), false, true));

        sim.set_plugged(false);
        assert_eq!(step(&mut sim), DISCONNECTED);
        assert_eq!(step(&mut sim), DISCONNECTED);

        // Plugged back while still asleep: level unknown until it wakes.
        sim.set_plugged(true);
        assert_eq!(step(&mut sim), present(None, false, true));

        sim.set_battery(59, false, false);
        assert_eq!(step(&mut sim), present(Some(59), false, false));
    }

    #[test]
    fn simulated_unplug_during_command_is_absent() {
        let mut sim = sim();
        let mut device = sim.connect().unwrap().expect("plugged");
        sim.set_plugged(false);
        let poll = classify(device.bateria());
        assert_eq!(poll, Poll::Absent);
        assert!(sim.connect().unwrap().is_none());
    }

    /// Receives the next pushed state, failing the test after 5 s.
    fn recv(rx: &mpsc::Receiver<TrayState>) -> TrayState {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("worker pushed no state")
    }

    #[test]
    fn worker_pushes_changes_and_reconnects() {
        let sim = sim();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            poll: Duration::from_millis(10),
            retry: Duration::from_millis(10),
        };
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, timing).unwrap();

        assert_eq!(recv(&rx), present(Some(82), false, false));
        sim.set_battery(82, false, true);
        assert_eq!(recv(&rx), present(Some(82), false, true));
        sim.set_plugged(false);
        assert_eq!(recv(&rx), DISCONNECTED);
        sim.set_battery(40, true, false);
        sim.set_plugged(true);
        assert_eq!(recv(&rx), present(Some(40), true, false));

        // Unchanged polls push nothing.
        thread::sleep(Duration::from_millis(50));
        assert!(rx.try_recv().is_err());

        worker.stop();
    }

    #[test]
    fn worker_stops_promptly_during_a_long_wait() {
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            poll: Duration::from_secs(3600),
            retry: Duration::from_secs(3600),
        };
        let worker = Worker::spawn(sim(), tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));

        let t0 = Instant::now();
        worker.stop();
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn worker_ends_when_the_sink_is_gone() {
        let sim = sim();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            poll: Duration::from_millis(10),
            retry: Duration::from_millis(10),
        };
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        drop(rx);
        // The next change cannot be delivered: the thread returns by itself.
        sim.set_plugged(false);
        let t0 = Instant::now();
        while !worker.thread.is_finished() {
            assert!(t0.elapsed() < Duration::from_secs(5), "worker kept running");
            thread::sleep(Duration::from_millis(5));
        }
        worker.stop();
    }
}
