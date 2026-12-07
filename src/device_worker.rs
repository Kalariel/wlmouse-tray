//! Background thread following the mouse through `wlmouse-core` and pushing
//! [`TrayState`] updates to the tray.
//!
//! The pieces are split so that the state logic is testable without I/O:
//!
//! - [`Connector`] finds the mouse ([`Connector::find`], a cheap sysfs scan),
//!   opens its command interface for one poll ([`Connector::open`]) and its
//!   passive event interface ([`Connector::listen`]). [`RealMouse`] goes
//!   through `/dev/hidrawN`; [`SimulatedMouse`] wraps `wlmouse_core`'s
//!   [`MouseSimulado`], which implements the same `Transport` trait as the
//!   real hidraw node, plus a scripted event queue.
//! - [`poll_at`] does one open → `bateria()` → close cycle and classifies the
//!   outcome as a [`Poll`]; [`crate::vendor_events::decode`] turns an event
//!   report into the same [`Poll`] terms.
//! - [`next_state`] is the pure transition `(previous state, poll) → state`.
//! - [`Worker`] runs the loop on its own thread and stops promptly when asked;
//!   a [`Remote`] asks it for a poll as soon as possible (left click on the
//!   tray icon) or for a settings [`Change`] (tray menu).
//!
//! # Listening first, polling as a fallback
//!
//! The mouse notifies battery, sleep and profile/DPI changes on its vendor
//! event interface (input report ID 4). Input reports are copied to every
//! open handle, so listening is passive and safe next to `wlmouse-app`.
//! Commands are not: the feature report has no sequence number. So one
//! thread does both, in a single loop per device ("session"):
//!
//! - poll once when the device is found, then only when no battery event
//!   arrived for [`Timing::fallback`] (5 min), or shortly after the mouse
//!   wakes up ([`Timing::wake`]); after [`Timing::poll`] instead when a
//!   poll found the mouse awake but gave no level (a 0 reading);
//! - in between, a timed read on the event node, in slices of [`STOP_SLICE`]
//!   so that [`Worker::stop`] stays prompt;
//! - every [`Timing::rediscover`], re-run discovery: if it now picks another
//!   interface (cable plugged in next to the receiver) or nothing, the
//!   session ends and the loop starts over.
//!
//! One thread rather than listener + poller threads: both feed the same
//! state and the poll schedule depends on the events, so a single owner
//! avoids locking and ordering questions, at the cost of a 250 ms slice.
//!
//! Without an event interface the session falls back to polling every
//! [`Timing::poll`] (30 s). If reading it fails, the session polls the same
//! way until the next rediscovery check, which tries to listen again.
//!
//! # Commands
//!
//! The command interface is never kept open between polls. Before each
//! poll the worker:
//!
//! - waits until [`Timing::min_gap`] has passed since its last command,
//!   across sessions (an unstable cable / receiver ordering must not turn
//!   into a poll every [`Timing::rediscover`]);
//! - skips it while a `wlmouse-app` process is running (the app does not
//!   take the lock below);
//! - tries the shared [`CommandLock`] (`$XDG_RUNTIME_DIR/wlmouse.lock`)
//!   without waiting: if another program holds it, the poll is retried
//!   after [`Timing::retry`]; otherwise it is held for the command only.
//!
//! A refresh asked through a [`Remote`] (left click) goes through the same
//! guards: it only brings the next poll forward, and as a user action it
//! waits [`Timing::action_gap`] (1 s) after the last command instead of
//! `min_gap`. If a guard holds it back, it stays pending and goes out as
//! soon as the guard clears (end of the gap, `wlmouse-app` closed, lock
//! released; the last two are checked every [`Timing::retry`] meanwhile).
//! Refreshes asked before the end of the last command are already answered
//! by it, and pending ones collapse into a single poll.
//!
//! While a guard holds commands back, it is checked again every
//! [`Timing::retry`] (a `/proc` scan or a `flock`, nothing sent to the
//! mouse), so that the published [`TrayState::blocked`] clears within about
//! a second of the guard clearing. Once `wlmouse-app` has quit, the next
//! command re-reads all the settings: the app may have changed them without
//! any event.
//!
//! # Settings
//!
//! The profile, DPI and polling settings ([`MouseSettings`]) are read in the
//! same guarded command as the battery, right after it and only when it
//! found the mouse awake ([`read_at`]):
//!
//! - everything, profile names included, at the start of a session and on a
//!   refresh ([`Scope::All`]);
//! - the active profile, its DPI stages and polling rate when the mouse
//!   notifies a profile change, or a DPI stage outside the known table
//!   ([`Scope::Active`]); a known stage is applied from the event alone;
//! - everything at the next poll while they are unknown (mouse asleep at
//!   the start of the session, or the last read failed).
//!
//! Other polls (fallback, wake-up) only read the battery. A settings read
//! that fails leaves them unknown (`None`) without touching the battery
//! reading of the same command.
//!
//! A profile event marks the settings stale at once ([`MouseSettings::stale`]:
//! new profile, DPI and polling of the previous one) until the re-read, so
//! that the menu shows the new profile and greys out DPI and polling.
//!
//! # Changes
//!
//! A [`Change`] picked in the menu ([`Remote::apply`]) is a user action: it
//! goes through the same guards as a poll (`wlmouse-app`, lock, one command
//! at a time), but only [`Timing::action_gap`] (1 s) after the last command
//! instead of [`Timing::min_gap`]. Held back by the gap or the lock, it
//! stays pending; a newer change of the same kind replaces it (two DPI
//! clicks: only the last one is sent). While `wlmouse-app` runs, it is
//! dropped instead (and logged): the app may change the settings meanwhile,
//! and the mouse is never touched while it runs. Pending changes go out one
//! per command, in the order asked, each checked first against the
//! published settings (dropped if already in place, if the settings are
//! unknown or stale for it, or if the DPI table changed since the menu
//! showed it).
//!
//! The settings move only once the mouse acknowledged the write: a DPI
//! stage or polling rate is then taken from the change itself, a profile
//! change re-reads the new profile's DPI and polling in the same command. A
//! refused or failed write changes nothing and is logged. The last guard
//! that held a command back is published ([`TrayState::blocked`]) and
//! cleared by the next command that goes out.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wlmouse_core::device::{Device, Erro, Res, Tempos};
use wlmouse_core::entrada::{self, Leitor};
use wlmouse_core::protocol::Frame;
use wlmouse_core::simulado::MouseSimulado;
use wlmouse_core::transport::{self, Ligacao, Transport};

use crate::command_lock::{CommandLock, LockGuard};
use crate::icon::IconState;
use crate::mouse_settings::{self, Change, MouseSettings, Scope};
use crate::tray::{Blocked, TrayHandle, TrayState};
use crate::vendor_events::{self, Event};

/// Environment variable enabling the debug log on stderr (raw event reports,
/// poll results, sessions). Any non-empty value other than `0`.
pub const DEBUG_ENV: &str = "WLMOUSE_TRAY_DEBUG";

/// Name of the official configurator's process: no command is sent to the
/// mouse while it runs.
pub const APP_PROCESS: &str = "wlmouse-app";

/// Longest blocking read on the event node, i.e. the worst-case delay of
/// [`Worker::stop`] while listening.
pub const STOP_SLICE: Duration = Duration::from_millis(250);

/// Hint appended to permission errors on the hidraw nodes.
const PERMISSION_HINT: &str = "vérifier la règle udev des nœuds /dev/hidraw* \
     de la souris et l'appartenance au groupe « users »";

fn debug_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(DEBUG_ENV).is_some_and(|v| !v.is_empty() && v != "0"))
}

fn debug_clock() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// `eprintln!` when [`DEBUG_ENV`] is set, prefixed with seconds since start.
macro_rules! debug {
    ($($arg:tt)*) => {
        if debug_enabled() {
            eprintln!("wlmouse-tray [{:9.3}] {}", debug_clock(), format_args!($($arg)*));
        }
    };
}

/// Loop delays of a [`Worker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// Between two polls when there is no event interface to listen to,
    /// after a poll that failed, and after one that found the mouse awake
    /// without a level.
    pub poll: Duration,
    /// While listening: poll when no battery event arrived for this long.
    pub fallback: Duration,
    /// Between two discovery attempts while no mouse is found. Discovery
    /// only scans `/sys/class/hidraw`, so this stays cheap.
    pub retry: Duration,
    /// While a device is in use: how often to check that discovery still
    /// picks it (cable plugged in or pulled out, receiver removed...).
    pub rediscover: Duration,
    /// Poll this long after the mouse reports waking up, to refresh the
    /// level and charging flag (unless a battery event comes first); also
    /// the delay before re-reading the settings after a profile event.
    pub wake: Duration,
    /// Shortest delay between two commands, even across sessions.
    pub min_gap: Duration,
    /// Same, before a [`Change`] asked from the menu: a user action waits
    /// less than the automatic reads.
    pub action_gap: Duration,
}

impl Timing {
    // TODO(config): read from the config file.
    pub const DEFAULT: Timing = Timing {
        poll: Duration::from_secs(30),
        fallback: Duration::from_secs(5 * 60),
        retry: Duration::from_secs(1),
        rediscover: Duration::from_secs(2),
        wake: Duration::from_secs(1),
        min_gap: Duration::from_secs(5),
        action_gap: Duration::from_secs(1),
    };
}

/// Something learnt about the mouse: the outcome of one poll, or a decoded
/// event (see [`Event::reading`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Poll {
    /// The mouse answered, or sent a battery event.
    Battery { level: u8, charging: bool },
    /// The receiver answered but the mouse did not (`A0`), or the mouse
    /// announced it is going to sleep.
    Asleep,
    /// Event only: the mouse is connected / awake again. Battery unknown
    /// until the next reading.
    Woke,
    /// No receiver / cable found, or it went away during the command.
    Absent,
    /// Anything else (refused command, I/O or permission error...). Treated
    /// as transient: the displayed state is kept. Holds a French message.
    Failed(String),
}

impl Poll {
    /// Whether this is an actual answer from the mouse (vs absent / failed).
    fn answered(&self) -> bool {
        matches!(self, Poll::Battery { .. } | Poll::Asleep | Poll::Woke)
    }
}

/// Pure state transition: what the tray should show after `poll`, given
/// what it showed before.
pub fn next_state(prev: TrayState, poll: &Poll) -> TrayState {
    let (prev_level, prev_charging) = match prev.device {
        IconState::Present {
            level, charging, ..
        } => (level, charging),
        IconState::Disconnected => (None, false),
    };
    let device = match *poll {
        Poll::Battery { level, charging } => IconState::Present {
            level: Some(level.min(100)),
            charging,
            asleep: false,
        },
        Poll::Asleep => IconState::Present {
            // Keep the last level read; a sleeping mouse is not charging
            // (on the cable it does not sleep).
            level: prev_level,
            charging: false,
            asleep: true,
        },
        Poll::Woke => IconState::Present {
            level: prev_level,
            charging: prev_charging,
            asleep: false,
        },
        Poll::Absent => {
            // Settings may change while away.
            return TrayState {
                device: IconState::Disconnected,
                settings: None,
                ..prev
            };
        }
        Poll::Failed(_) => prev.device,
    };
    TrayState { device, ..prev }
}

/// Whether `state` lacks a fresh battery reading: disconnected, asleep, or
/// no level yet. Only then is a wake-up worth a poll.
pub fn level_stale(state: &TrayState) -> bool {
    match state.device {
        IconState::Disconnected => true,
        IconState::Present { level, asleep, .. } => asleep || level.is_none(),
    }
}

/// Maps the result of `Device::bateria()` to a [`Poll`].
///
/// A level of 0 is not a real reading (the mouse reports it e.g. right
/// after waking, and battery events with 0 are ignored for the same
/// reason): the mouse answered, so it is awake, but the shown level and
/// charging flag are kept, as for [`Poll::Woke`]. No 0 % reaches the tray
/// or the low-battery alerts.
pub fn classify(result: Res<(u8, bool)>) -> Poll {
    match result {
        Ok((0, _)) => Poll::Woke,
        Ok((level, charging)) => Poll::Battery { level, charging },
        Err(Erro::MouseAusente) => Poll::Asleep,
        Err(e) if e.desconectou() => Poll::Absent,
        Err(e) => Poll::Failed(format!("lecture de la batterie : {e}")),
    }
}

/// French message for an error opening one of the mouse's nodes, with a
/// hint when it is a permission problem.
fn open_error(what: &str, e: &io::Error) -> String {
    if e.kind() == io::ErrorKind::PermissionDenied {
        format!("ouverture de {what} : {e} ({PERMISSION_HINT})")
    } else {
        format!("ouverture de {what} : {e}")
    }
}

/// The interface discovery picked: the worker keeps using it as long as
/// discovery keeps picking it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Command interface (`/dev/hidrawN` for the real mouse).
    pub path: PathBuf,
    pub link: Ligacao,
}

/// A passive source of input reports (the vendor event interface).
pub trait EventSource: Send {
    /// Waits up to `timeout` for one input report and copies it into `buf`.
    /// `Ok(None)` when nothing came in time; an error (`BrokenPipe` once the
    /// device is gone) means this source is dead.
    fn read(&mut self, timeout: Duration, buf: &mut [u8]) -> io::Result<Option<usize>>;
}

impl EventSource for Leitor {
    fn read(&mut self, timeout: Duration, buf: &mut [u8]) -> io::Result<Option<usize>> {
        self.ler(timeout, buf)
    }
}

/// How the worker reaches the mouse.
pub trait Connector: Send + 'static {
    /// Looks for the mouse without opening anything. `None` when nothing is
    /// plugged in.
    fn find(&mut self) -> Option<Found>;

    /// Opens the command interface found by [`Connector::find`]. The device
    /// is dropped (closed) right after the poll.
    fn open(&mut self, found: &Found) -> io::Result<Device>;

    /// Opens the passive event interface of the same device. `Ok(None)` when
    /// it has none: the worker then polls regularly instead.
    fn listen(&mut self, found: &Found) -> io::Result<Option<Box<dyn EventSource>>>;

    /// Whether another program owns the command channel right now, in which
    /// case no command is sent (listening goes on).
    fn busy(&mut self) -> bool;

    /// The lock to hold while sending a command, if any.
    fn command_lock(&self) -> Option<&CommandLock> {
        None
    }
}

/// The real mouse, through its vendor interfaces on `/dev/hidrawN` (cable
/// preferred over the receiver, as `transport::procurar` sorts them).
pub struct RealMouse {
    pub lock: CommandLock,
}

impl Default for RealMouse {
    /// With the lock at [`crate::command_lock::default_path`].
    fn default() -> RealMouse {
        RealMouse {
            lock: CommandLock::new(crate::command_lock::default_path()),
        }
    }
}

impl Connector for RealMouse {
    fn find(&mut self) -> Option<Found> {
        transport::procurar().into_iter().next().map(|a| Found {
            path: a.caminho,
            link: a.ligacao,
        })
    }

    fn open(&mut self, found: &Found) -> io::Result<Device> {
        Device::open(&found.path, found.link)
    }

    fn listen(&mut self, found: &Found) -> io::Result<Option<Box<dyn EventSource>>> {
        let Some(events) = entrada::procurar(&found.path).eventos else {
            debug!(
                "pas d'interface d'événements à côté de {}",
                found.path.display()
            );
            return Ok(None);
        };
        debug!("écoute des événements sur {}", events.display());
        let reader = Leitor::open(&events)?;
        Ok(Some(Box::new(reader)))
    }

    fn busy(&mut self) -> bool {
        process_running(Path::new("/proc"), APP_PROCESS)
    }

    fn command_lock(&self) -> Option<&CommandLock> {
        Some(&self.lock)
    }
}

/// Whether a process whose `comm` is `name` shows up under `proc_dir`
/// (`/proc`). `comm` is truncated to 15 bytes by the kernel.
pub fn process_running(proc_dir: &Path, name: &str) -> bool {
    let Ok(entries) = fs::read_dir(proc_dir) else {
        return false;
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        })
        .any(|e| {
            fs::read_to_string(e.path().join("comm"))
                .is_ok_and(|comm| comm.trim_end_matches('\n') == name)
        })
}

/// Reports queued by [`SimulatedMouse::emit`], shared with its listeners.
#[derive(Default)]
struct EventQueue {
    reports: Mutex<Vec<Vec<u8>>>,
    ready: Condvar,
    /// The next read fails (then clears it), like a broken event node.
    fail: AtomicBool,
}

/// `wlmouse_core`'s simulated mouse, plus what the simulator itself does
/// not have: an "unplugged" switch, a link type, an optional event
/// interface and a "wlmouse-app is running" switch. Clones share all of it.
#[derive(Clone)]
pub struct SimulatedMouse {
    pub mouse: MouseSimulado,
    plugged: Arc<AtomicBool>,
    link: Arc<Mutex<Ligacao>>,
    busy: Arc<AtomicBool>,
    /// `None`: no event interface, the worker polls.
    events: Option<Arc<EventQueue>>,
    /// Commands (group, write command) the mouse refuses, as a firmware
    /// would refuse a rate its receiver does not support.
    refused: Arc<Mutex<Vec<(u8, u8)>>>,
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
    /// A plugged-in simulated mouse (82 %, not charging, awake) on the
    /// receiver, without event interface.
    pub fn new() -> Self {
        SimulatedMouse {
            mouse: MouseSimulado::new(),
            plugged: Arc::new(AtomicBool::new(true)),
            link: Arc::new(Mutex::new(Ligacao::Receptor8k)),
            busy: Arc::new(AtomicBool::new(false)),
            events: None,
            refused: Arc::default(),
            tempos: None,
        }
    }

    /// Same, with an event interface fed by [`SimulatedMouse::emit`].
    pub fn with_events() -> Self {
        SimulatedMouse {
            events: Some(Arc::default()),
            ..Self::new()
        }
    }

    /// Plugs or unplugs the simulated mouse. While unplugged, discovery
    /// finds nothing, an already open device fails like a removed one and
    /// the event interface reports a hang-up.
    pub fn set_plugged(&self, plugged: bool) {
        self.plugged.store(plugged, Ordering::SeqCst);
        if let Some(q) = &self.events {
            if !plugged {
                lock(&q.reports).clear();
            }
            q.ready.notify_all();
        }
    }

    /// Switches between receiver and cable: discovery then picks another
    /// interface, like plugging the cable next to the receiver.
    #[cfg(test)]
    pub fn set_link(&self, link: Ligacao) {
        *lock(&self.link) = link;
    }

    /// Pretends `wlmouse-app` is running (no commands) or not.
    #[cfg(test)]
    pub fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
    }

    /// Makes the mouse refuse the write `cmd` of `group` (status `A3`).
    #[cfg(test)]
    pub fn refuse(&self, group: u8, cmd: u8) {
        lock(&self.refused).push((group, cmd));
    }

    /// Makes the next read on the event interface fail once, while the
    /// mouse stays plugged in.
    #[cfg(test)]
    pub fn break_events(&self) {
        if let Some(q) = &self.events {
            q.fail.store(true, Ordering::SeqCst);
            q.ready.notify_all();
        }
    }

    /// Whether [`SimulatedMouse::break_events`] has not hit a read yet.
    #[cfg(test)]
    pub fn events_broken(&self) -> bool {
        self.events
            .as_ref()
            .is_some_and(|q| q.fail.load(Ordering::SeqCst))
    }

    /// Sets what the simulated mouse answers to commands.
    pub fn set_battery(&self, level: u8, charging: bool, asleep: bool) {
        let mut st = lock(&self.mouse.st);
        st.bateria = (level, charging);
        st.dormindo = asleep;
    }

    /// Queues an input report on the event interface. Dropped when there is
    /// no event interface or the mouse is unplugged.
    pub fn emit(&self, report: &[u8]) {
        if let Some(q) = &self.events {
            if self.plugged.load(Ordering::SeqCst) {
                lock(&q.reports).push(report.to_vec());
                q.ready.notify_all();
            }
        }
    }

    fn check_plugged(&self) -> io::Result<()> {
        if self.plugged.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "souris simulée débranchée",
            ))
        }
    }
}

/// Locks, ignoring poisoning (the data stays consistent: plain values).
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Connector for SimulatedMouse {
    fn find(&mut self) -> Option<Found> {
        let link = *lock(&self.link);
        self.plugged.load(Ordering::SeqCst).then(|| Found {
            path: PathBuf::from(format!("simulado/{}", link.nome())),
            link,
        })
    }

    fn open(&mut self, found: &Found) -> io::Result<Device> {
        if self.find().as_ref() != Some(found) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let link = SimulatedLink {
            sim: self.clone(),
            refusal: None,
        };
        let mut device = Device::new(Box::new(link), found.link);
        if let Some(tempos) = self.tempos {
            device.tempos = tempos;
        }
        Ok(device)
    }

    fn listen(&mut self, found: &Found) -> io::Result<Option<Box<dyn EventSource>>> {
        if self.find().as_ref() != Some(found) {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(self
            .events
            .is_some()
            .then(|| Box::new(SimulatedEvents { sim: self.clone() }) as Box<dyn EventSource>))
    }

    fn busy(&mut self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }
}

/// Transport of an opened [`SimulatedMouse`]: fails with `BrokenPipe` (what
/// the real hidraw transport reports on ENODEV) once unplugged.
struct SimulatedLink {
    sim: SimulatedMouse,
    /// Answer to the last command when [`SimulatedMouse::refuse`] matched.
    refusal: Option<Vec<u8>>,
}

/// Status of a refused command.
const REFUSED: u8 = 0xA3;

impl Transport for SimulatedLink {
    fn set_feature(&mut self, f: &Frame) -> io::Result<()> {
        self.sim.check_plugged()?;
        let (target, group, cmd) = (f[2], f[4], f[5]);
        let refused = target == wlmouse_core::protocol::alvo::MOUSE
            && lock(&self.sim.refused).contains(&(group, cmd));
        if !refused {
            self.refusal = None;
            return self.sim.mouse.set_feature(f);
        }
        // Laid out as the simulator answers: status, then the echoed header.
        lock(&self.sim.mouse.st).recebidos.push(*f);
        let mut answer = vec![0u8; wlmouse_core::protocol::REPORT + 1];
        answer[1] = REFUSED;
        answer[3..7].copy_from_slice(&f[2..6]);
        self.refusal = Some(answer);
        Ok(())
    }

    fn get_feature(&mut self) -> io::Result<Vec<u8>> {
        self.sim.check_plugged()?;
        match &self.refusal {
            Some(answer) => Ok(answer.clone()),
            None => self.sim.mouse.get_feature(),
        }
    }

    fn describe(&self) -> String {
        self.sim.mouse.describe()
    }
}

/// Event interface of a [`SimulatedMouse`].
struct SimulatedEvents {
    sim: SimulatedMouse,
}

impl EventSource for SimulatedEvents {
    fn read(&mut self, timeout: Duration, buf: &mut [u8]) -> io::Result<Option<usize>> {
        let Some(q) = &self.sim.events else {
            return Ok(None);
        };
        let deadline = Instant::now() + timeout;
        let mut reports = lock(&q.reports);
        loop {
            self.sim.check_plugged()?;
            if q.fail.swap(false, Ordering::SeqCst) {
                return Err(io::Error::other("interface d'événements simulée cassée"));
            }
            if !reports.is_empty() {
                let report = reports.remove(0);
                let n = report.len().min(buf.len());
                buf[..n].copy_from_slice(&report[..n]);
                return Ok(Some(n));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            reports = q
                .ready
                .wait_timeout(reports, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// One poll of the device discovery picked: open, read the battery once,
/// close.
#[cfg(test)]
pub fn poll_at(connector: &mut dyn Connector, found: &Found) -> Poll {
    read_at(connector, found, None, None).poll
}

/// What one command brought back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub poll: Poll,
    /// `None`: not read (not asked, or the mouse is not awake). An error is
    /// a French message.
    pub settings: Option<Result<MouseSettings, String>>,
}

/// One command on the device discovery picked: open, read the battery,
/// then the settings within `scope` if asked and the mouse answered awake,
/// close. Known profile `names` are reused for [`Scope::Active`].
pub fn read_at(
    connector: &mut dyn Connector,
    found: &Found,
    scope: Option<Scope>,
    names: Option<&[String; wlmouse_core::model::PERFIS]>,
) -> Reading {
    let mut device = match connector.open(found) {
        Ok(device) => device,
        // The node vanished between discovery and open.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Reading {
                poll: Poll::Absent,
                settings: None,
            }
        }
        Err(e) => {
            return Reading {
                poll: Poll::Failed(open_error("la souris", &e)),
                settings: None,
            }
        }
    };
    let poll = classify(device.bateria());
    let awake = matches!(poll, Poll::Battery { .. } | Poll::Woke);
    let settings = scope.filter(|_| awake).map(|scope| {
        let names = names.filter(|_| scope == Scope::Active);
        mouse_settings::read(&mut device, found.link, names)
            .map_err(|e| format!("lecture des réglages : {e}"))
    });
    Reading { poll, settings }
}

/// What one [`Change`] brought back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Acknowledged: the settings to publish (read again after a profile
    /// change).
    Done(MouseSettings),
    /// The profile was switched, but reading its settings failed: the new
    /// profile, stale settings. A French message.
    Switched(MouseSettings, String),
    /// Not applied (refused, mouse asleep or gone, I/O error...): the
    /// settings stay. What it says about the mouse, if anything, and a
    /// French message.
    Failed(Option<Poll>, String),
}

/// One command on the device discovery picked: open, write `change` on the
/// active profile of `settings`, read the new profile's settings after a
/// profile change, close.
pub fn change_at(
    connector: &mut dyn Connector,
    found: &Found,
    settings: &MouseSettings,
    change: Change,
) -> Outcome {
    let what = change.describe();
    let mut device = match connector.open(found) {
        Ok(device) => device,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Outcome::Failed(Some(Poll::Absent), format!("{what} : souris introuvable"))
        }
        Err(e) => {
            return Outcome::Failed(None, format!("{what} : {}", open_error("la souris", &e)))
        }
    };
    if let Err(e) = change.write(&mut device, settings) {
        let poll = match &e {
            Erro::MouseAusente => Some(Poll::Asleep),
            e if e.desconectou() => Some(Poll::Absent),
            _ => None,
        };
        return Outcome::Failed(poll, format!("{what} non appliqué : {e}"));
    }
    match change {
        Change::Profile(_) => {
            match mouse_settings::read(&mut device, found.link, Some(&settings.profile_names)) {
                Ok(read) => Outcome::Done(read),
                Err(e) => Outcome::Switched(
                    change.acked(settings),
                    format!("lecture des réglages après le {what} : {e}"),
                ),
            }
        }
        Change::DpiStage(..) | Change::Polling(_) => Outcome::Done(change.acked(settings)),
    }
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

/// What the worker thread is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Return at once (see [`Worker::stop`]).
    Stop,
    /// Poll as soon as the guards allow; the instant is when it was asked.
    Refresh(Instant),
    /// Write a setting as soon as the guards allow (user action).
    Apply(Change),
}

/// Asks a running [`Worker`] for a poll or a settings change as soon as
/// possible. Cheap to clone; a stopped worker ignores it.
#[derive(Clone, Debug)]
pub struct Remote {
    commands: Sender<Command>,
}

impl Remote {
    /// Same channel as a worker's: lets tests see what is sent.
    #[cfg(test)]
    pub fn new(commands: Sender<Command>) -> Remote {
        Remote { commands }
    }

    /// Asks for a battery reading now. Returns at once; repeated calls
    /// before the poll goes out make a single poll.
    pub fn refresh(&self) {
        let _ = self.commands.send(Command::Refresh(Instant::now()));
    }

    /// Asks for `change`. Returns at once; the settings are published once
    /// the mouse acknowledged it, and stay as they are if it refuses.
    pub fn apply(&self, change: Change) {
        let _ = self.commands.send(Command::Apply(change));
    }
}

/// The running worker thread. Dropping it asks the thread to stop without
/// waiting (a [`Remote`] keeps the channel open, so a drop alone would not
/// end it); [`Worker::stop`] also waits.
pub struct Worker {
    commands: Sender<Command>,
    /// `None` once joined by [`Worker::stop`].
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    /// Starts at once. `initial` is what the sink currently shows: only
    /// changes are pushed.
    pub fn spawn(
        connector: impl Connector,
        sink: impl StateSink,
        initial: TrayState,
        timing: Timing,
    ) -> io::Result<Worker> {
        let (commands, commands_rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("device-worker".to_owned())
            .spawn(move || {
                let mut run = Run {
                    connector,
                    sink,
                    state: initial,
                    timing,
                    commands: commands_rx,
                    last_error: None,
                    last_settings_error: None,
                    last_poll: None,
                    last_command: None,
                    refresh_pending: false,
                    settings_wanted: None,
                    actions: Vec::new(),
                    lock_warned: false,
                };
                run.main();
            })?;
        Ok(Worker {
            commands,
            thread: Some(thread),
        })
    }

    /// A handle asking this worker for a poll (left click on the icon) or a
    /// change (tray menu).
    pub fn remote(&self) -> Remote {
        Remote {
            commands: self.commands.clone(),
        }
    }

    /// Asks the worker to stop and waits for it. Takes at most one
    /// [`STOP_SLICE`] while listening, or the end of a poll in progress (at
    /// most ~0.5 s, the "asleep" timeout of `wlmouse-core`).
    pub fn stop(mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                eprintln!("wlmouse-tray : le fil de lecture de la souris a paniqué");
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // After `stop`, the thread is gone: the send fails, harmlessly.
        let _ = self.commands.send(Command::Stop);
    }
}

/// Why a loop iteration ends.
enum Flow {
    /// Stop requested, Worker and its Remotes dropped, or the sink is
    /// gone.
    Quit,
    /// Go on. Returned by a session: discovery no longer picks its device,
    /// start over.
    Continue,
}

/// How a wait on the command channel ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    /// Nothing new.
    Idle,
    /// A refresh or a change was asked: command as soon as the guards
    /// allow.
    Asked,
    /// Stop requested, or every sender dropped.
    Stop,
}

/// State of the worker thread.
struct Run<C, S> {
    connector: C,
    sink: S,
    state: TrayState,
    timing: Timing,
    commands: mpsc::Receiver<Command>,
    /// Last error printed, to report each distinct failure once.
    last_error: Option<String>,
    /// Same, for the settings reads (which come with battery readings that
    /// clear `last_error`).
    last_settings_error: Option<String>,
    /// End of the last battery reading: refreshes asked before are answered.
    last_poll: Option<Instant>,
    /// End of the last command of any kind, for [`Timing::min_gap`] and
    /// [`Timing::action_gap`].
    last_command: Option<Instant>,
    /// Whether the lock file failing to open was reported already.
    lock_warned: bool,
    /// A refresh was asked and no command went out since.
    refresh_pending: bool,
    /// Settings to read at the next command that finds the mouse awake.
    settings_wanted: Option<Scope>,
    /// Changes asked and not sent yet, oldest first, one per kind.
    actions: Vec<Change>,
}

impl<C: Connector, S: StateSink> Run<C, S> {
    fn main(&mut self) {
        loop {
            let flow = match self.connector.find() {
                Some(found) => self.session(&found),
                None => {
                    // Not found: the only case retried every second.
                    // A refresh only brings the next attempt forward (one
                    // sysfs scan per click); it stays pending for the poll
                    // at the start of the next session.
                    let flow = match self.apply(&Poll::Absent) {
                        Flow::Continue => match self.sleep(self.timing.retry) {
                            Wake::Stop => Flow::Quit,
                            Wake::Idle | Wake::Asked => Flow::Continue,
                        },
                        Flow::Quit => Flow::Quit,
                    };
                    // No mouse, no settings: a change asked meanwhile (the
                    // menu was open) is not kept for later.
                    if !self.actions.is_empty() {
                        debug!(
                            "pas de souris : {} changement(s) abandonné(s)",
                            self.actions.len()
                        );
                        self.actions.clear();
                    }
                    flow
                }
            };
            if let Flow::Quit = flow {
                return;
            }
        }
    }

    /// Folds `poll` into the state and pushes it if it changed.
    fn apply(&mut self, poll: &Poll) -> Flow {
        self.apply_reading(Reading {
            poll: poll.clone(),
            settings: None,
        })
    }

    fn push(&mut self, next: TrayState) -> Flow {
        if next != self.state {
            if !self.sink.push(next.clone()) {
                return Flow::Quit;
            }
            self.state = next;
        }
        Flow::Continue
    }

    /// Prints `msg` unless it is the last error printed.
    fn error(&mut self, msg: String) {
        if self.last_error.as_deref() != Some(msg.as_str()) {
            eprintln!("wlmouse-tray : {msg}");
            self.last_error = Some(msg);
        }
    }

    /// Waits `wait`, or less if asked to stop or to refresh.
    fn sleep(&mut self, wait: Duration) -> Wake {
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let wake = match self.commands.recv_timeout(left) {
                Ok(command) => self.take(command),
                Err(RecvTimeoutError::Timeout) => return Wake::Idle,
                Err(RecvTimeoutError::Disconnected) => Wake::Stop,
            };
            if wake != Wake::Idle {
                return wake;
            }
        }
    }

    /// Takes every command already sent, without waiting. A stop wins.
    fn commands(&mut self) -> Wake {
        let mut wake = Wake::Idle;
        loop {
            match self.commands.try_recv() {
                Ok(command) => match self.take(command) {
                    Wake::Stop => return Wake::Stop,
                    Wake::Asked => wake = Wake::Asked,
                    Wake::Idle => {}
                },
                Err(TryRecvError::Empty) => return wake,
                Err(TryRecvError::Disconnected) => return Wake::Stop,
            }
        }
    }

    /// Folds one command in. A refresh asked before the end of the last
    /// reading is answered by it already (double click, click during a
    /// poll): `Idle`. A change replaces a pending one of the same kind.
    fn take(&mut self, command: Command) -> Wake {
        match command {
            Command::Stop => Wake::Stop,
            Command::Refresh(at) => {
                if self.last_poll.is_some_and(|end| at <= end) {
                    debug!("actualisation demandée pendant la dernière lecture : ignorée");
                    return Wake::Idle;
                }
                if !self.refresh_pending {
                    debug!("actualisation demandée");
                    self.refresh_pending = true;
                }
                Wake::Asked
            }
            Command::Apply(change) => {
                debug!("demandé : {}", change.describe());
                self.actions.retain(|pending| !pending.same_kind(&change));
                self.actions.push(change);
                Wake::Asked
            }
        }
    }

    /// Follows `found` until discovery picks something else.
    fn session(&mut self, found: &Found) -> Flow {
        debug!("session : {} ({})", found.path.display(), found.link.nome());
        // Whether to try `listen` again at the next rediscovery check (it
        // failed to open, or reading it failed).
        let mut relisten = false;
        let mut events = match self.connector.listen(found) {
            Ok(events) => events,
            Err(e) => {
                self.error(open_error("l'interface d'événements", &e));
                relisten = true;
                None
            }
        };
        let mut buf = [0u8; 64];
        let mut busy_reported = false;
        let mut lock_busy_reported = false;
        let now = Instant::now();
        let mut next_poll = now;
        // When the first pending change may go out (`action_gap` and the
        // guards still apply).
        let mut next_action = now;
        let mut next_find = now + self.timing.rediscover;
        // Another device, maybe other settings: read them all.
        self.settings_wanted = Some(Scope::All);

        loop {
            let now = Instant::now();
            // A pending change, if it is time and it is still needed.
            let change = if now >= next_action {
                self.next_change()
            } else {
                None
            };
            if change.is_some() || now >= next_poll {
                // A user action (menu change, left click) waits less than
                // the automatic reads.
                let gap = if change.is_some() || self.refresh_pending {
                    self.timing.action_gap
                } else {
                    self.timing.min_gap
                };
                let earliest = self.last_command.map(|t| t + gap);
                if let Some(earliest) = earliest.filter(|&t| t > now) {
                    // Too soon after the last command, maybe from the
                    // previous session.
                    if change.is_some() {
                        next_action = earliest;
                    } else {
                        next_poll = earliest;
                    }
                } else if self.connector.busy() {
                    if !busy_reported {
                        debug!("{APP_PROCESS} en cours : pas de commande, écoute seule");
                        busy_reported = true;
                    }
                    // The app may change the settings meanwhile: a change
                    // is never kept for later (the menu greys out at once).
                    self.drop_changes(&format!("{APP_PROCESS} en cours"));
                    if let Flow::Quit = self.set_blocked(Some(Blocked::App)) {
                        return Flow::Quit;
                    }
                    // Checked again every `retry` (a /proc scan, nothing
                    // sent): the menu comes back soon after the app quits,
                    // and a pending refresh goes out then.
                    next_poll = now + self.timing.retry;
                } else if busy_reported && change.is_some() {
                    // The app just quit, and a change came first: drop it
                    // and read the settings before anything else (below).
                    self.drop_changes(&format!("{APP_PROCESS} à peine fermé"));
                    next_poll = now;
                    continue;
                } else if let Some(guard) = self.take_lock() {
                    if busy_reported {
                        // It may have changed the DPI table, polling rate
                        // or profile without any event.
                        debug!("{APP_PROCESS} fermé : relecture des réglages");
                        self.want_settings(Scope::All);
                        busy_reported = false;
                    }
                    lock_busy_reported = false;
                    let flow = match change {
                        Some(change) => {
                            let flow = self.send_change(found, change, guard);
                            if self.state.device == IconState::Disconnected {
                                // Gone, or about to be: check at once.
                                next_find = now;
                            }
                            if self.settings_wanted.is_some() {
                                // Profile switched, its settings unread:
                                // read them at the next poll (`min_gap`).
                                next_poll = next_poll.min(Instant::now() + self.timing.wake);
                            }
                            flow
                        }
                        None => {
                            let scope = self.settings_scope();
                            let names = self.state.settings.as_ref().map(|s| &s.profile_names);
                            let reading = read_at(&mut self.connector, found, scope, names);
                            drop(guard);
                            self.last_poll = Some(Instant::now());
                            self.last_command = self.last_poll;
                            // Answered (asleep included) or not: no retry for it.
                            self.refresh_pending = false;
                            let poll = reading.poll.clone();
                            debug!("lecture : {poll:?}");
                            let answered = poll.answered();
                            if poll == Poll::Absent {
                                // Gone, or about to be: check at once.
                                next_find = now;
                            }
                            let flow = self.apply_reading(reading);
                            // Awake but no level yet (a 0 reading): no link
                            // event will come to trigger a wake poll, so
                            // retry soon rather than after `fallback`. Not
                            // when asleep: it may stay asleep for hours.
                            let awake_unknown = poll == Poll::Woke && level_stale(&self.state);
                            next_poll = Instant::now()
                                + if answered && events.is_some() && !awake_unknown {
                                    self.timing.fallback
                                } else {
                                    self.timing.poll
                                };
                            flow
                        }
                    };
                    if let Flow::Quit = flow {
                        return Flow::Quit;
                    }
                    if let Flow::Quit = self.set_blocked(None) {
                        return Flow::Quit;
                    }
                } else {
                    if !lock_busy_reported {
                        debug!("verrou des commandes occupé : commande reportée");
                        lock_busy_reported = true;
                    }
                    if let Flow::Quit = self.set_blocked(Some(Blocked::Lock)) {
                        return Flow::Quit;
                    }
                    if change.is_some() {
                        next_action = now + self.timing.retry;
                    } else {
                        next_poll = now + self.timing.retry;
                    }
                }
            }

            if now >= next_find {
                let current = self.connector.find();
                if current.as_ref() != Some(found) {
                    debug!("fin de session, découverte : {current:?}");
                    return Flow::Continue;
                }
                next_find = now + self.timing.rediscover;
                if relisten {
                    match self.connector.listen(found) {
                        Ok(source) => {
                            debug!("écoute rétablie : {}", source.is_some());
                            events = source;
                            relisten = false;
                        }
                        // Already reported once; retried at the next check.
                        Err(e) => debug!("interface d'événements toujours indisponible : {e}"),
                    }
                }
            }

            let mut wake_at = next_poll.min(next_find);
            if !self.actions.is_empty() {
                wake_at = wake_at.min(next_action);
            }
            let timeout = wake_at.saturating_duration_since(Instant::now());
            let Some(source) = events.as_mut() else {
                match self.sleep(timeout) {
                    Wake::Stop => return Flow::Quit,
                    Wake::Asked => self.asked(&mut next_poll, &mut next_action),
                    Wake::Idle => {}
                }
                continue;
            };
            match self.commands() {
                Wake::Stop => return Flow::Quit,
                Wake::Asked => {
                    self.asked(&mut next_poll, &mut next_action);
                    continue;
                }
                Wake::Idle => {}
            }
            match source.read(timeout.min(STOP_SLICE), &mut buf) {
                Ok(None) => {}
                Ok(Some(n)) => {
                    let report = &buf[..n];
                    let event = vendor_events::decode(report);
                    debug!("événement : {} → {event:?}", vendor_events::hex(report));
                    let Some(event) = event else { continue };
                    let now = Instant::now();
                    match event {
                        // A pending refresh or settings read still goes out,
                        // and a guard keeps being checked every `retry`.
                        Event::Battery { .. }
                            if !self.refresh_pending
                                && self.settings_wanted.is_none()
                                && self.state.blocked.is_none() =>
                        {
                            next_poll = now + self.timing.fallback;
                        }
                        // Refresh only what the wake-up leaves unknown: a
                        // link event while awake with a level changes nothing.
                        Event::Link { awake: true } if level_stale(&self.state) => {
                            next_poll = next_poll.min(now + self.timing.wake);
                        }
                        _ => {}
                    }
                    if let Flow::Quit = self.event(&event) {
                        return Flow::Quit;
                    }
                    if self.settings_wanted.is_some()
                        && matches!(event, Event::Profile(_) | Event::DpiStage { .. })
                    {
                        // Let the mouse settle on its new profile first.
                        next_poll = next_poll.min(now + self.timing.wake);
                    }
                }
                Err(e) => {
                    // Unplugged (hang-up) or broken: rediscover now; if the
                    // same device is still picked, poll meanwhile and listen
                    // again at that check.
                    debug!("interface d'événements perdue : {e}");
                    events = None;
                    relisten = true;
                    next_find = Instant::now();
                    next_poll = next_poll.min(Instant::now() + self.timing.poll);
                }
            }
        }
    }

    /// Tries the connector's command lock. `None`: another program holds
    /// it, skip this command. `Some(guard)`: go ahead, releasing `guard`
    /// right after; the guard itself is `None` when there is no lock, or
    /// its file cannot be opened (reported once: the lock is advisory, the
    /// command still goes out).
    fn take_lock(&mut self) -> Option<Option<LockGuard>> {
        let Some(lock) = self.connector.command_lock().cloned() else {
            return Some(None);
        };
        match lock.try_acquire() {
            Ok(Some(guard)) => Some(Some(guard)),
            Ok(None) => None,
            Err(e) => {
                let msg = format!(
                    "verrou {} : {e} (commande envoyée sans verrou)",
                    lock.path.display()
                );
                if self.lock_warned {
                    debug!("{msg}");
                } else {
                    eprintln!("wlmouse-tray : {msg}");
                    self.lock_warned = true;
                }
                Some(None)
            }
        }
    }

    /// What the next command reads besides the battery: what was asked,
    /// everything on a refresh, everything while unknown.
    fn settings_scope(&self) -> Option<Scope> {
        let refresh = self.refresh_pending.then_some(Scope::All);
        let unknown = self.state.settings.is_none().then_some(Scope::All);
        [self.settings_wanted, refresh, unknown]
            .into_iter()
            .flatten()
            .max()
    }

    /// Folds the result of a command into the state, battery and settings
    /// at once (a single push).
    fn apply_reading(&mut self, reading: Reading) -> Flow {
        let poll = reading.poll;
        if let Poll::Failed(msg) = &poll {
            self.error(msg.clone());
        } else if poll.answered() {
            self.last_error = None;
        }
        let mut next = next_state(self.state.clone(), &poll);
        if let Some(settings) = reading.settings {
            // Read, or tried: not asked again until something changes.
            self.settings_wanted = None;
            match settings {
                Ok(settings) => {
                    debug!("réglages : {}", settings.describe());
                    self.last_settings_error = None;
                    next.settings = Some(settings);
                }
                Err(msg) => {
                    self.settings_error(msg);
                    next.settings = None;
                }
            }
        }
        self.push(next)
    }

    /// Prints a settings read error unless it is the last one printed.
    fn settings_error(&mut self, msg: String) {
        if self.last_settings_error.as_deref() != Some(msg.as_str()) {
            eprintln!("wlmouse-tray : {msg}");
            self.last_settings_error = Some(msg);
        }
    }

    /// Publishes which guard held the last command attempt back, if any.
    fn set_blocked(&mut self, blocked: Option<Blocked>) -> Flow {
        if self.state.blocked == blocked {
            return Flow::Continue;
        }
        let next = TrayState {
            blocked,
            ..self.state.clone()
        };
        self.push(next)
    }

    /// A refresh or a change was asked: try at once (the guards still
    /// apply).
    fn asked(&self, next_poll: &mut Instant, next_action: &mut Instant) {
        let now = Instant::now();
        if self.refresh_pending {
            *next_poll = now;
        }
        if !self.actions.is_empty() {
            *next_action = now;
        }
    }

    /// The oldest pending change still worth a command, left pending (it
    /// is taken once a command can go out). Changes that no longer make
    /// sense against the published settings are dropped: unknown settings,
    /// already in place, or not in them (a DPI stage or rate while a
    /// profile change is being read).
    fn next_change(&mut self) -> Option<Change> {
        while let Some(&change) = self.actions.first() {
            let why = match &self.state.settings {
                None => Some("réglages inconnus"),
                Some(s) if !change.fits(s) => Some("hors des réglages connus"),
                Some(s) if change.is_set(s) => Some("déjà en place"),
                Some(_) => None,
            };
            let Some(why) = why else {
                return Some(change);
            };
            debug!("{} : {why}, abandonné", change.describe());
            self.actions.remove(0);
        }
        None
    }

    /// Drops every pending change, logging each with `why`.
    fn drop_changes(&mut self, why: &str) {
        for change in self.actions.drain(..) {
            eprintln!("wlmouse-tray : {} : {why}, abandonné", change.describe());
        }
    }

    /// Sends `change` (the first pending one) under `guard`, and publishes
    /// what the mouse acknowledged.
    fn send_change(&mut self, found: &Found, change: Change, guard: Option<LockGuard>) -> Flow {
        self.actions.retain(|pending| *pending != change);
        let Some(settings) = self.state.settings.clone() else {
            return Flow::Continue;
        };
        let outcome = change_at(&mut self.connector, found, &settings, change);
        drop(guard);
        self.last_command = Some(Instant::now());
        debug!("{} : {outcome:?}", change.describe());
        match outcome {
            Outcome::Done(settings) => {
                // A fresh reading of the new profile, if it was one.
                if matches!(change, Change::Profile(_))
                    && self.settings_wanted == Some(Scope::Active)
                {
                    self.settings_wanted = None;
                }
                self.publish_settings(settings)
            }
            Outcome::Switched(settings, msg) => {
                eprintln!("wlmouse-tray : {msg}");
                self.want_settings(Scope::Active);
                self.publish_settings(settings)
            }
            Outcome::Failed(poll, msg) => {
                // A user action: each failure is worth a line.
                eprintln!("wlmouse-tray : {msg}");
                match poll {
                    Some(poll) => self.apply(&poll),
                    None => Flow::Continue,
                }
            }
        }
    }

    /// Publishes `settings` written to the mouse: it answered, so it is
    /// awake.
    fn publish_settings(&mut self, settings: MouseSettings) -> Flow {
        let mut next = next_state(self.state.clone(), &Poll::Woke);
        next.settings = Some(settings);
        self.push(next)
    }

    /// Folds a decoded event into the state.
    fn event(&mut self, event: &Event) -> Flow {
        if let Some(reading) = event.reading() {
            return self.apply(&reading);
        }
        let mut next = self.state.clone();
        match *event {
            Event::DpiStage { stage, dpi } => {
                let applied = next
                    .settings
                    .as_mut()
                    .is_some_and(|s| s.set_dpi_stage(stage, dpi));
                if applied {
                    debug!("palier DPI {stage}");
                } else {
                    // Unknown settings, table or value: read them. Logged
                    // apart, to spot an event whose (X, Y) never match the
                    // table (other units): a read at every DPI button press.
                    let known = next.settings.as_ref().and_then(|s| {
                        usize::from(stage)
                            .checked_sub(1)
                            .and_then(|i| s.dpi_stages.get(i))
                            .copied()
                    });
                    debug!("palier DPI {stage} {dpi:?} hors des réglages connus ({known:?}) : relecture");
                    self.want_settings(Scope::Active);
                }
            }
            Event::Profile(profile) => {
                let profile = usize::from(profile).saturating_sub(1);
                match next.settings.as_mut() {
                    // Already read (e.g. after switching it from the menu).
                    Some(s) if s.profile == profile && !s.stale => {
                        debug!("profil {} : déjà lu", profile + 1);
                    }
                    // Its DPI stages and polling rate come with it: show
                    // the new profile at once, the rest once read.
                    Some(s) => {
                        s.profile = profile;
                        s.stale = true;
                        self.want_settings(Scope::Active);
                    }
                    None => self.want_settings(Scope::Active),
                }
            }
            Event::Battery { .. } | Event::Link { .. } | Event::Other(_) => {}
        }
        self.push(next)
    }

    fn want_settings(&mut self, scope: Scope) {
        debug!("relecture des réglages demandée : {scope:?}");
        self.settings_wanted = self.settings_wanted.max(Some(scope));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn present(level: Option<u8>, charging: bool, asleep: bool) -> TrayState {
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

    const DISCONNECTED: TrayState = TrayState {
        device: IconState::Disconnected,
        settings: None,
        blocked: None,
    };

    const FAST_TEMPOS: Tempos = Tempos {
        espera: Duration::from_millis(20),
        tentativas: 2,
        intervalo: Duration::from_micros(50),
    };

    /// Simulated mouse with short timeouts: "asleep" answers in ~40 ms.
    fn sim() -> SimulatedMouse {
        let mut sim = SimulatedMouse::new();
        sim.tempos = Some(FAST_TEMPOS);
        sim
    }

    /// Same, with an event interface.
    fn sim_events() -> SimulatedMouse {
        let mut sim = SimulatedMouse::with_events();
        sim.tempos = Some(FAST_TEMPOS);
        sim
    }

    /// Find, then poll: what a worker does at the start of a session.
    fn poll_once(sim: &mut SimulatedMouse) -> Poll {
        match sim.find() {
            Some(found) => poll_at(sim, &found),
            None => Poll::Absent,
        }
    }

    fn battery(level: u8, charging: bool) -> Vec<u8> {
        vec![4, 0x03, 0, level, charging as u8, 0, 0, 0, 0]
    }

    fn link(awake: bool) -> Vec<u8> {
        vec![4, 0x06, awake as u8, 0, 0, 0, 0, 0, 0]
    }

    /// Active profile notification, 1-based.
    fn profile(p: u8) -> Vec<u8> {
        vec![4, 0x02, p, 0, 0, 0, 0, 0, 0]
    }

    /// DPI button: `04 01 <stage> <X BE16> <Y BE16>`, stage 1-based.
    fn dpi(stage: u8, value: u16) -> Vec<u8> {
        let [hi, lo] = value.to_be_bytes();
        vec![4, 0x01, stage, hi, lo, hi, lo, 0, 0]
    }

    const FAST: Timing = Timing {
        poll: Duration::from_millis(10),
        fallback: Duration::from_millis(10),
        retry: Duration::from_millis(10),
        rediscover: Duration::from_millis(10),
        wake: Duration::from_millis(10),
        min_gap: Duration::ZERO,
        action_gap: Duration::ZERO,
    };

    /// Polls only at the start of a session: events must do the rest.
    const EVENTS_ONLY: Timing = Timing {
        poll: Duration::from_secs(3600),
        fallback: Duration::from_secs(3600),
        retry: Duration::from_millis(10),
        rediscover: Duration::from_millis(10),
        wake: Duration::from_secs(3600),
        min_gap: Duration::ZERO,
        action_gap: Duration::ZERO,
    };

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
            assert_eq!(next_state(prev.clone(), &failed), prev);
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
    fn next_state_woke_and_info() {
        // Waking keeps the level, clears asleep.
        assert_eq!(
            next_state(present(Some(40), false, true), &Poll::Woke),
            present(Some(40), false, false)
        );
        assert_eq!(
            next_state(present(Some(40), true, false), &Poll::Woke),
            present(Some(40), true, false)
        );
        assert_eq!(
            next_state(DISCONNECTED, &Poll::Woke),
            present(None, false, false)
        );
        // Settings survive readings, not a disconnection.
        let mut with_settings = present(Some(40), false, false);
        with_settings.settings = Some(MouseSettings {
            profile: 1,
            ..MouseSettings::default()
        });
        let after = next_state(with_settings.clone(), &Poll::Asleep);
        assert_eq!(after.settings, with_settings.settings);
        assert_eq!(next_state(with_settings, &Poll::Absent), DISCONNECTED);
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
        // 0 is not a reading: awake, level unchanged.
        assert_eq!(classify(Ok((0, true))), Poll::Woke);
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
    fn permission_errors_carry_a_hint() {
        let denied = open_error("x", &io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(
            denied.contains("udev") && denied.contains("users"),
            "{denied}"
        );
        let other = open_error("x", &io::Error::from(io::ErrorKind::Other));
        assert!(!other.contains("udev"), "{other}");
    }

    #[test]
    fn finds_processes_by_comm() {
        let dir = std::env::temp_dir().join(format!("wlmouse-tray-proc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (pid, comm) in [("1", "systemd\n"), ("4242", "wlmouse-app\n")] {
            fs::create_dir_all(dir.join(pid)).unwrap();
            fs::write(dir.join(pid).join("comm"), comm).unwrap();
        }
        // Not a pid directory: ignored.
        fs::create_dir_all(dir.join("self")).unwrap();
        fs::write(dir.join("self").join("comm"), "wlmouse-tray\n").unwrap();

        assert!(process_running(&dir, "wlmouse-app"));
        assert!(!process_running(&dir, "wlmouse-tray"));
        assert!(!process_running(&dir, "wlmouse"));
        fs::remove_dir_all(&dir).unwrap();
        assert!(!process_running(&dir, "wlmouse-app"));
    }

    #[test]
    fn simulated_ok_asleep_unplugged_replugged() {
        let mut sim = sim();
        let mut state = TrayState::UNKNOWN;
        let mut step = |sim: &mut SimulatedMouse| {
            state = next_state(state.clone(), &poll_once(sim));
            state.clone()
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
        let found = sim.find().expect("plugged");
        let mut device = sim.open(&found).unwrap();
        sim.set_plugged(false);
        let poll = classify(device.bateria());
        assert_eq!(poll, Poll::Absent);
        assert!(sim.find().is_none());
        assert_eq!(poll_at(&mut sim, &found), Poll::Absent);
    }

    #[test]
    fn simulated_events_hang_up_when_unplugged() {
        let mut sim = sim_events();
        let found = sim.find().unwrap();
        let mut events = sim.listen(&found).unwrap().expect("event interface");
        let mut buf = [0u8; 64];
        assert_eq!(
            events.read(Duration::from_millis(5), &mut buf).unwrap(),
            None
        );
        sim.emit(&battery(50, true));
        assert_eq!(
            events.read(Duration::from_secs(1), &mut buf).unwrap(),
            Some(9)
        );
        assert_eq!(buf[..9], battery(50, true)[..]);
        sim.set_plugged(false);
        let err = events.read(Duration::from_secs(1), &mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        // Without event interface, listening yields nothing.
        let mut plain = super::tests::sim();
        let found = plain.find().unwrap();
        assert!(plain.listen(&found).unwrap().is_none());
    }

    /// Receives the next pushed state, failing the test after 5 s.
    fn recv_full(rx: &mpsc::Receiver<TrayState>) -> TrayState {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("worker pushed no state")
    }

    /// Same, without the settings: for the tests about the battery.
    fn recv(rx: &mpsc::Receiver<TrayState>) -> TrayState {
        TrayState {
            settings: None,
            ..recv_full(rx)
        }
    }

    /// `state`, with `blocked` set.
    fn blocked(state: TrayState, blocked: Blocked) -> TrayState {
        TrayState {
            blocked: Some(blocked),
            ..state
        }
    }

    #[test]
    fn worker_pushes_changes_and_reconnects() {
        let sim = sim();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, FAST).unwrap();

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
    fn worker_follows_events_without_polling() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        // The poll at the start of the session.
        assert_eq!(recv(&rx), present(Some(82), false, false));

        // Commands would now answer something else: only events count.
        sim.set_battery(10, false, false);
        sim.emit(&battery(93, true));
        assert_eq!(recv(&rx), present(Some(93), true, false));
        sim.emit(&link(false));
        assert_eq!(recv(&rx), present(Some(93), false, true));
        sim.emit(&link(true));
        assert_eq!(recv(&rx), present(Some(93), false, false));

        // A known DPI stage lands in the state; other reports are ignored.
        sim.emit(&[1, 0xe9, 0]);
        sim.emit(&dpi(4, 3200));
        let state = recv_full(&rx);
        assert_eq!(state.device, present(Some(93), false, false).device);
        assert_eq!(state.settings.map(|s| s.dpi_active), Some(3));

        // Unplugged: the hang-up ends the session at once.
        sim.set_plugged(false);
        assert_eq!(recv(&rx), DISCONNECTED);
        // Back: a new session polls.
        sim.set_plugged(true);
        assert_eq!(recv(&rx), present(Some(10), false, false));
        worker.stop();
    }

    #[test]
    fn worker_polls_after_wake_and_as_fallback() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            fallback: Duration::from_millis(300),
            wake: Duration::from_millis(50),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));

        // Wake-up: state flips at once, then the refresh poll reads 70 %.
        sim.emit(&link(false));
        assert_eq!(recv(&rx), present(Some(82), false, true));
        sim.set_battery(70, true, false);
        sim.emit(&link(true));
        assert_eq!(recv(&rx), present(Some(82), false, false));
        assert_eq!(recv(&rx), present(Some(70), true, false));

        // No battery event: the fallback poll comes after `fallback`.
        sim.set_battery(65, false, false);
        let t0 = Instant::now();
        assert_eq!(recv(&rx), present(Some(65), false, false));
        assert!(
            t0.elapsed() >= Duration::from_millis(200),
            "{:?}",
            t0.elapsed()
        );
        worker.stop();
    }

    #[test]
    fn worker_skips_commands_while_the_app_runs() {
        let sim = sim_events();
        sim.set_busy(true);
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, FAST).unwrap();
        // No poll: only the reason is pushed, and events still go through.
        assert_eq!(recv(&rx), blocked(TrayState::UNKNOWN, Blocked::App));
        thread::sleep(Duration::from_millis(100));
        assert!(rx.try_recv().is_err());
        sim.emit(&battery(55, false));
        assert_eq!(
            recv(&rx),
            blocked(present(Some(55), false, false), Blocked::App)
        );
        // The app quits: polls resume, then the menu is free again.
        sim.set_battery(54, false, false);
        sim.set_busy(false);
        assert_eq!(
            recv(&rx),
            blocked(present(Some(54), false, false), Blocked::App)
        );
        assert_eq!(recv(&rx), present(Some(54), false, false));
        worker.stop();
    }

    #[test]
    fn worker_follows_the_link_discovery_picks() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        // Cable plugged in next to the receiver: new session, new poll.
        sim.set_battery(83, true, false);
        sim.set_link(Ligacao::Cabo);
        assert_eq!(recv(&rx), present(Some(83), true, false));
        worker.stop();
    }

    #[test]
    fn worker_stops_promptly_during_a_long_wait() {
        for sim in [sim(), sim_events()] {
            let (tx, rx) = mpsc::channel();
            let timing = Timing {
                poll: Duration::from_secs(3600),
                fallback: Duration::from_secs(3600),
                retry: Duration::from_secs(3600),
                rediscover: Duration::from_secs(3600),
                wake: Duration::from_secs(3600),
                min_gap: Duration::ZERO,
                action_gap: Duration::ZERO,
            };
            let worker = Worker::spawn(sim, tx, TrayState::UNKNOWN, timing).unwrap();
            assert_eq!(recv(&rx), present(Some(82), false, false));

            let t0 = Instant::now();
            worker.stop();
            assert!(t0.elapsed() < Duration::from_secs(1));
        }
    }

    #[test]
    fn worker_ends_when_the_sink_is_gone() {
        let sim = sim();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, FAST).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        drop(rx);
        // The next change cannot be delivered: the thread returns by itself.
        sim.set_plugged(false);
        let t0 = Instant::now();
        while !worker.thread.as_ref().is_some_and(|t| t.is_finished()) {
            assert!(t0.elapsed() < Duration::from_secs(5), "worker kept running");
            thread::sleep(Duration::from_millis(5));
        }
        worker.stop();
    }

    #[test]
    fn stale_levels() {
        assert!(level_stale(&DISCONNECTED));
        assert!(level_stale(&TrayState::UNKNOWN));
        assert!(level_stale(&present(Some(40), false, true)));
        assert!(level_stale(&present(None, false, false)));
        assert!(!level_stale(&present(Some(40), true, false)));
    }

    /// A [`SimulatedMouse`] behind the command lock at `lock`, counting the
    /// commands and whether the lock was held while each was sent.
    struct Probe {
        sim: SimulatedMouse,
        lock: CommandLock,
        opens: Arc<std::sync::atomic::AtomicUsize>,
        /// Set when a command was sent while the lock was free.
        unlocked_command: Arc<AtomicBool>,
        /// When each command started.
        opened_at: Arc<Mutex<Vec<Instant>>>,
    }

    impl Probe {
        fn new(sim: &SimulatedMouse, lock: &CommandLock) -> Probe {
            Probe {
                sim: sim.clone(),
                lock: lock.clone(),
                opens: Arc::default(),
                unlocked_command: Arc::default(),
                opened_at: Arc::default(),
            }
        }
    }

    impl Connector for Probe {
        fn find(&mut self) -> Option<Found> {
            self.sim.find()
        }

        fn open(&mut self, found: &Found) -> io::Result<Device> {
            lock(&self.opened_at).push(Instant::now());
            self.opens.fetch_add(1, Ordering::SeqCst);
            // The worker must hold the lock now: taking it must fail.
            if let Ok(Some(_)) = self.lock.try_acquire() {
                self.unlocked_command.store(true, Ordering::SeqCst);
            }
            self.sim.open(found)
        }

        fn listen(&mut self, found: &Found) -> io::Result<Option<Box<dyn EventSource>>> {
            self.sim.listen(found)
        }

        fn busy(&mut self) -> bool {
            self.sim.busy()
        }

        fn command_lock(&self) -> Option<&CommandLock> {
            Some(&self.lock)
        }
    }

    /// A lock file in a fresh temporary directory (never the real path).
    fn temp_lock(name: &str) -> (PathBuf, CommandLock) {
        let dir =
            std::env::temp_dir().join(format!("wlmouse-tray-worker-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let lock = CommandLock::new(dir.join(crate::command_lock::FILE_NAME));
        (dir, lock)
    }

    #[test]
    fn worker_skips_polls_while_the_lock_is_held() {
        let (dir, lock) = temp_lock("busy");
        let held = lock.try_acquire().unwrap().expect("free lock");
        let sim = sim_events();
        let probe = Probe::new(&sim, &lock);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, FAST).unwrap();

        // Held elsewhere: no command at all, retried every `retry`.
        assert_eq!(recv(&rx), blocked(TrayState::UNKNOWN, Blocked::Lock));
        thread::sleep(Duration::from_millis(100));
        assert!(rx.try_recv().is_err());
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        // Events still go through.
        sim.emit(&battery(55, false));
        assert_eq!(
            recv(&rx),
            blocked(present(Some(55), false, false), Blocked::Lock)
        );

        // Released: the retried poll goes out.
        drop(held);
        assert_eq!(
            recv(&rx),
            blocked(present(Some(82), false, false), Blocked::Lock)
        );
        assert_eq!(recv(&rx), present(Some(82), false, false));
        assert!(opens.load(Ordering::SeqCst) >= 1);
        worker.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn worker_holds_the_lock_only_during_the_command() {
        let (dir, lock) = temp_lock("held");
        let sim = sim_events();
        let probe = Probe::new(&sim, &lock);
        let unlocked = probe.unlocked_command.clone();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        assert!(!unlocked.load(Ordering::SeqCst), "command sent unlocked");
        // Now listening: the lock is free again.
        assert!(lock.try_acquire().unwrap().is_some());
        worker.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn worker_polls_anyway_when_the_lock_file_cannot_open() {
        let (dir, _) = temp_lock("noopen");
        let lock = CommandLock::new(dir.join("missing").join("wlmouse.lock"));
        let sim = sim();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(Probe::new(&sim, &lock), tx, TrayState::UNKNOWN, FAST).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        worker.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wake_poll_only_when_the_level_is_stale() {
        let sim = sim_events();
        let lock_dir = temp_lock("wake");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            wake: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        // Awake with a level: a "link up" event is no reason to poll.
        sim.emit(&link(true));
        thread::sleep(Duration::from_millis(150));
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert!(rx.try_recv().is_err());

        // Asleep, then awake: the wake poll refreshes the level.
        sim.emit(&link(false));
        assert_eq!(recv(&rx), present(Some(82), false, true));
        sim.set_battery(70, true, false);
        sim.emit(&link(true));
        assert_eq!(recv(&rx), present(Some(82), false, false));
        assert_eq!(recv(&rx), present(Some(70), true, false));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn worker_listens_again_after_a_read_error() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        // Polls only at session start: without listening again, the battery
        // event below would never be seen.
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));

        sim.break_events();
        let t0 = Instant::now();
        while sim.events_broken() {
            assert!(t0.elapsed() < Duration::from_secs(5), "read error not hit");
            thread::sleep(Duration::from_millis(5));
        }
        sim.emit(&battery(44, false));
        assert_eq!(recv(&rx), present(Some(44), false, false));
        worker.stop();
    }

    #[test]
    fn min_gap_between_polls_across_sessions() {
        let sim = sim_events();
        let lock_dir = temp_lock("gap");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            min_gap: Duration::from_millis(600),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        let t0 = Instant::now();

        // The link flips back and forth: sessions end every `rediscover`
        // (10 ms), but polls stay `min_gap` apart.
        sim.set_battery(83, true, false);
        for i in 0..6 {
            sim.set_link(if i % 2 == 0 {
                Ligacao::Cabo
            } else {
                Ligacao::Receptor8k
            });
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(opens.load(Ordering::SeqCst), 1, "polled too soon");
        assert_eq!(recv(&rx), present(Some(83), true, false));
        assert!(
            t0.elapsed() >= Duration::from_millis(500),
            "{:?}",
            t0.elapsed()
        );
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn worker_polls_soon_when_awake_without_a_level() {
        let sim = sim_events();
        // Awake, but the first reading is 0: no level.
        sim.set_battery(0, false, false);
        let lock_dir = temp_lock("woke");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            poll: Duration::from_millis(300),
            ..EVENTS_ONLY
        };
        let t0 = Instant::now();
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        while opens.load(Ordering::SeqCst) == 0 {
            assert!(t0.elapsed() < Duration::from_secs(5), "no first poll");
            thread::sleep(Duration::from_millis(5));
        }
        // The first command brings the settings, no level.
        assert_eq!(recv(&rx), present(None, false, false));
        sim.set_battery(70, false, false);

        // No link event will come: the next poll is after `poll`, not after
        // `fallback` (1 h).
        assert_eq!(recv(&rx), present(Some(70), false, false));
        assert!(
            t0.elapsed() >= Duration::from_millis(250),
            "{:?}",
            t0.elapsed()
        );
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn worker_keeps_the_fallback_while_asleep() {
        let sim = sim_events();
        sim.set_battery(82, false, true);
        let lock_dir = temp_lock("asleep");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            poll: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(None, false, true));

        // Level unknown too, but asleep: no poll before `fallback` (1 h).
        thread::sleep(Duration::from_millis(200));
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert!(rx.try_recv().is_err());
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    /// Waits until `opens` reaches `n`, failing the test after 5 s.
    fn wait_opens(opens: &std::sync::atomic::AtomicUsize, n: usize) {
        let t0 = Instant::now();
        while opens.load(Ordering::SeqCst) < n {
            assert!(t0.elapsed() < Duration::from_secs(5), "no poll #{n}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn refresh_polls_at_once() {
        let sim = sim_events();
        let lock_dir = temp_lock("refresh");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        // Polls only at session start: the second one is the refresh.
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        sim.set_battery(60, true, false);
        let t0 = Instant::now();
        worker.remote().refresh();
        assert_eq!(recv(&rx), present(Some(60), true, false));
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn refresh_waits_for_action_gap() {
        let sim = sim_events();
        let lock_dir = temp_lock("refresh-gap");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let opened_at = probe.opened_at.clone();
        let (tx, rx) = mpsc::channel();
        // A user action: `action_gap`, not `min_gap`.
        let timing = Timing {
            min_gap: Duration::from_secs(10),
            action_gap: Duration::from_millis(500),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        sim.set_battery(60, false, false);
        worker.remote().refresh();
        // Too soon after the first poll: deferred...
        thread::sleep(Duration::from_millis(200));
        assert_eq!(opens.load(Ordering::SeqCst), 1, "action_gap bypassed");
        // ...not dropped.
        assert_eq!(recv(&rx), present(Some(60), false, false));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        // The gap runs from the end of the first command, which started
        // before it: measured between the two starts, it is a lower bound
        // whatever the scheduling of this thread.
        let at = lock(&opened_at).clone();
        assert!(at[1] - at[0] >= timing.action_gap, "{:?}", at[1] - at[0]);
        assert!(
            at[1] - at[0] < Duration::from_secs(5),
            "{:?}",
            at[1] - at[0]
        );
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn refresh_waits_for_the_app_to_quit() {
        let sim = sim_events();
        let lock_dir = temp_lock("refresh-app");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            retry: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        sim.set_busy(true);
        sim.set_battery(60, false, false);
        worker.remote().refresh();
        assert_eq!(
            recv(&rx),
            blocked(present(Some(82), false, false), Blocked::App)
        );
        thread::sleep(Duration::from_millis(150));
        assert_eq!(
            opens.load(Ordering::SeqCst),
            1,
            "command while the app runs"
        );
        assert!(rx.try_recv().is_err());
        // The app quits: the pending refresh goes out within `retry`, not
        // after `poll` (1 h).
        let t0 = Instant::now();
        sim.set_busy(false);
        assert_eq!(
            recv(&rx),
            blocked(present(Some(60), false, false), Blocked::App)
        );
        assert_eq!(recv(&rx), present(Some(60), false, false));
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn refresh_waits_for_the_lock() {
        let (dir, lock) = temp_lock("refresh-lock");
        let sim = sim_events();
        let probe = Probe::new(&sim, &lock);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        let held = lock.try_acquire().unwrap().expect("free lock");
        sim.set_battery(60, false, false);
        worker.remote().refresh();
        assert_eq!(
            recv(&rx),
            blocked(present(Some(82), false, false), Blocked::Lock)
        );
        thread::sleep(Duration::from_millis(100));
        assert_eq!(opens.load(Ordering::SeqCst), 1, "command under a held lock");
        drop(held);
        assert_eq!(
            recv(&rx),
            blocked(present(Some(60), false, false), Blocked::Lock)
        );
        assert_eq!(recv(&rx), present(Some(60), false, false));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        worker.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refreshes_collapse_into_one_poll() {
        let sim = sim_events();
        let lock_dir = temp_lock("refresh-many");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            action_gap: Duration::from_millis(200),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        sim.set_battery(60, false, false);
        let remote = worker.remote();
        for _ in 0..5 {
            remote.refresh();
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(recv(&rx), present(Some(60), false, false));
        // Well past another `action_gap`: still a single poll.
        thread::sleep(Duration::from_millis(500));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn refresh_of_a_sleeping_mouse_polls_once() {
        let sim = sim_events();
        sim.set_battery(82, false, true);
        let lock_dir = temp_lock("refresh-asleep");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            poll: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(None, false, true));
        worker.remote().refresh();
        wait_opens(&opens, 2);
        // "Asleep" is the answer: no retry for that click.
        thread::sleep(Duration::from_millis(200));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        assert!(rx.try_recv().is_err());
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn refresh_wakes_the_worker_between_polls() {
        // Without event interface: the worker waits in `sleep`.
        let sim = sim();
        let lock_dir = temp_lock("refresh-sleep");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        sim.set_battery(60, false, false);
        worker.remote().refresh();
        assert_eq!(recv(&rx), present(Some(60), false, false));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        // A refresh is not a stop; a stop still is.
        let t0 = Instant::now();
        worker.stop();
        assert!(t0.elapsed() < Duration::from_secs(1));
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn refresh_while_unplugged_retries_discovery() {
        let sim = sim();
        sim.set_plugged(false);
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            retry: Duration::from_secs(3600),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), DISCONNECTED);
        // Still unplugged: one more discovery, nothing changes.
        worker.remote().refresh();
        thread::sleep(Duration::from_millis(50));
        assert!(rx.try_recv().is_err());
        // Plugged back: without the click, the next attempt is 1 h away.
        sim.set_plugged(true);
        worker.remote().refresh();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        let t0 = Instant::now();
        worker.stop();
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn stop_still_stops_with_a_remote_alive() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim, tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        let remote = worker.remote();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        let t0 = Instant::now();
        worker.stop();
        assert!(t0.elapsed() < Duration::from_secs(1));
        // The worker is gone: a late click is harmless.
        remote.refresh();
    }

    #[test]
    fn worker_drop_stops_the_thread_despite_a_remote() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim, tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        let _remote = worker.remote();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        drop(worker);
        // The thread returns, dropping its sink.
        let t0 = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Err(RecvTimeoutError::Disconnected) => break,
                _ => assert!(t0.elapsed() < Duration::from_secs(5), "worker kept running"),
            }
        }
    }

    /// A worker's state, without its thread, to drive [`Run::take`].
    fn run_for(sim: &SimulatedMouse) -> Run<SimulatedMouse, Sender<TrayState>> {
        let (tx, _rx) = mpsc::channel();
        let (_commands_tx, commands) = mpsc::channel();
        Run {
            connector: sim.clone(),
            sink: tx,
            state: TrayState::UNKNOWN,
            timing: EVENTS_ONLY,
            commands,
            last_error: None,
            last_settings_error: None,
            last_poll: None,
            last_command: None,
            lock_warned: false,
            refresh_pending: false,
            settings_wanted: None,
            actions: Vec::new(),
        }
    }

    #[test]
    fn click_during_a_poll_is_answered_by_it() {
        let mut run = run_for(&sim());
        let end = Instant::now();
        run.last_poll = Some(end);
        // Asked while the command ran (or as it ended): nothing more to do.
        let during = end - Duration::from_millis(1);
        assert_eq!(run.take(Command::Refresh(during)), Wake::Idle);
        assert_eq!(run.take(Command::Refresh(end)), Wake::Idle);
        assert!(!run.refresh_pending);
        // Asked after it: a new poll.
        let after = end + Duration::from_millis(1);
        assert_eq!(run.take(Command::Refresh(after)), Wake::Asked);
        assert!(run.refresh_pending);
        assert_eq!(run.take(Command::Stop), Wake::Stop);
    }

    #[test]
    fn battery_event_leaves_a_pending_refresh_alone() {
        let sim = sim_events();
        let lock_dir = temp_lock("refresh-event");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            action_gap: Duration::from_millis(300),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv(&rx), present(Some(82), false, false));
        // Deferred by `action_gap`, then a battery event comes: it would push
        // the next poll to `fallback` (1 h) if nothing was pending.
        sim.set_battery(60, false, false);
        worker.remote().refresh();
        sim.emit(&battery(70, false));
        assert_eq!(recv(&rx), present(Some(70), false, false));
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert_eq!(recv(&rx), present(Some(60), false, false));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    /// Feature reports sent to the simulated mouse so far.
    fn sent(sim: &SimulatedMouse) -> usize {
        lock(&sim.mouse.st).recebidos.len()
    }

    /// Changes a per-profile value of the simulated mouse (`p` 1-based).
    fn set_sim(sim: &SimulatedMouse, group: u8, cmd: u8, p: u8, value: Vec<u8>) {
        lock(&sim.mouse.st).mem.insert((2, group, cmd, p, 0), value);
    }

    /// Settings of the default simulated mouse on its receiver.
    fn sim_settings() -> MouseSettings {
        MouseSettings {
            profile: 0,
            profile_names: Default::default(),
            dpi_stages: [400, 800, 1600, 3200, 6400].map(|v| (v, v)).to_vec(),
            dpi_active: 2,
            polling_hz: 1000,
            high_polling: true,
            stale: false,
        }
    }

    #[test]
    fn settings_are_read_at_session_start() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        // Battery and settings come in a single push.
        let state = recv_full(&rx);
        assert_eq!(state.device, present(Some(82), false, false).device);
        assert_eq!(state.settings, Some(sim_settings()));
        assert_eq!(sent(&sim), 1 + mouse_settings::exchanges(true));
        worker.stop();
    }

    #[test]
    fn settings_wait_for_the_mouse_to_wake() {
        let sim = sim_events();
        sim.set_battery(82, false, true);
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            wake: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv_full(&rx), present(None, false, true));
        sim.set_battery(82, false, false);
        sim.emit(&link(true));
        assert_eq!(recv_full(&rx), present(None, false, false));
        // The wake poll reads them.
        let state = recv_full(&rx);
        assert_eq!(state.device, present(Some(82), false, false).device);
        assert_eq!(state.settings, Some(sim_settings()));
        worker.stop();
    }

    #[test]
    fn refresh_reads_the_settings_again() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        let before = sent(&sim);
        // Changed elsewhere: stage 1, 125 Hz on profile 1.
        set_sim(&sim, 1, 0x02, 1, vec![1]);
        set_sim(&sim, 1, 0x00, 1, vec![0x08]);
        worker.remote().refresh();
        let state = recv_full(&rx);
        let mut expected = sim_settings();
        expected.dpi_active = 0;
        expected.polling_hz = 125;
        assert_eq!(state.settings, Some(expected));
        assert_eq!(sent(&sim) - before, 1 + mouse_settings::exchanges(true));
        worker.stop();
    }

    #[test]
    fn dpi_event_moves_the_stage_without_a_command() {
        let sim = sim_events();
        let lock_dir = temp_lock("dpi-event");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            wake: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));

        sim.emit(&dpi(1, 400));
        let mut expected = sim_settings();
        expected.dpi_active = 0;
        assert_eq!(recv_full(&rx).settings, Some(expected));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        // A stage past the known table (changed elsewhere): read again,
        // names excepted.
        let mut table = vec![6];
        for v in [400u16, 800, 1600, 3200, 6400, 12800] {
            table.extend(v.to_be_bytes().repeat(2));
        }
        set_sim(&sim, 1, 0x01, 1, table);
        set_sim(&sim, 1, 0x02, 1, vec![6]);
        let before = sent(&sim);
        sim.emit(&dpi(6, 12800));
        let state = recv_full(&rx);
        let settings = state.settings.expect("settings");
        assert_eq!(settings.dpi_stages.len(), 6);
        assert_eq!(settings.dpi_active, 5);
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        assert_eq!(sent(&sim) - before, 1 + mouse_settings::exchanges(false));
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn profile_event_reads_the_new_profile() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            wake: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        // Profile 2 (1-based) is now active, at 500 Hz.
        lock(&sim.mouse.st).ativo = 2;
        set_sim(&sim, 1, 0x00, 2, vec![0x02]);
        sim.emit(&profile(2));
        // At once: the new profile, the rest of the previous one (stale).
        let mut stale = sim_settings();
        stale.profile = 1;
        stale.stale = true;
        assert_eq!(recv_full(&rx).settings, Some(stale));
        // Then read.
        let state = recv_full(&rx);
        let mut expected = sim_settings();
        expected.profile = 1;
        expected.polling_hz = 500;
        assert_eq!(state.settings, Some(expected));
        // The same profile notified again: already read, no command.
        let before = sent(&sim);
        sim.emit(&profile(2));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(sent(&sim), before);
        assert!(rx.try_recv().is_err());
        worker.stop();
    }

    #[test]
    fn settings_read_failure_keeps_the_battery() {
        let sim = sim_events();
        // No DPI table on profile 1: the mouse never answers that read.
        let table = lock(&sim.mouse.st).mem.remove(&(2, 1, 0x01, 1, 0)).unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv_full(&rx), present(Some(82), false, false));
        // Refreshing still reads the battery; the settings stay unknown.
        sim.set_battery(60, true, false);
        worker.remote().refresh();
        assert_eq!(recv_full(&rx), present(Some(60), true, false));
        // Back: the next refresh reads them.
        lock(&sim.mouse.st).mem.insert((2, 1, 0x01, 1, 0), table);
        worker.remote().refresh();
        let state = recv_full(&rx);
        assert_eq!(state.device, present(Some(60), true, false).device);
        assert_eq!(state.settings, Some(sim_settings()));
        worker.stop();
    }

    /// Writes sent to the simulated mouse so far: group, command, profile
    /// (1-based) and value.
    fn writes(sim: &SimulatedMouse) -> Vec<[u8; 4]> {
        lock(&sim.mouse.st)
            .recebidos
            .iter()
            .filter(|f| f[2] == 2 && f[5] & 0x80 == 0)
            .map(|f| [f[4], f[5], f[6], f[7]])
            .collect()
    }

    /// Receives states until one satisfies `done`, failing after 5 s.
    fn recv_until(rx: &mpsc::Receiver<TrayState>, done: impl Fn(&TrayState) -> bool) -> TrayState {
        let t0 = Instant::now();
        loop {
            let left = Duration::from_secs(5).saturating_sub(t0.elapsed());
            let state = rx.recv_timeout(left).expect("expected state never pushed");
            if done(&state) {
                return state;
            }
        }
    }

    /// Waits until the simulated mouse got `n` feature reports.
    fn wait_sent(sim: &SimulatedMouse, n: usize) {
        let t0 = Instant::now();
        while sent(sim) < n {
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "{} of {n} sent",
                sent(sim)
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn dpi_change_is_published_after_the_ack() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        let before = sent(&sim);
        worker.remote().apply(Change::DpiStage(0, (400, 400)));
        let mut expected = sim_settings();
        expected.dpi_active = 0;
        assert_eq!(recv_full(&rx).settings, Some(expected));
        // A single exchange, acknowledged: stage 1 (1-based) on profile 1.
        assert_eq!(sent(&sim) - before, 1);
        assert_eq!(writes(&sim), [[1, 0x02, 1, 1]]);
        // The stage already active: no command.
        worker.remote().apply(Change::DpiStage(0, (400, 400)));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(sent(&sim) - before, 1);
        assert!(rx.try_recv().is_err());
        worker.stop();
    }

    #[test]
    fn polling_change_is_published_after_the_ack() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        let before = sent(&sim);
        worker.remote().apply(Change::Polling(8000));
        let mut expected = sim_settings();
        expected.polling_hz = 8000;
        assert_eq!(recv_full(&rx).settings, Some(expected));
        assert_eq!(sent(&sim) - before, 1);
        assert_eq!(writes(&sim), [[1, 0x00, 1, 0x80]]);
        worker.stop();
    }

    #[test]
    fn profile_change_reads_the_new_profile() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        // Profile 3 (1-based): 500 Hz, stage 1.
        set_sim(&sim, 1, 0x00, 3, vec![0x02]);
        set_sim(&sim, 1, 0x02, 3, vec![1]);
        let before = sent(&sim);
        worker.remote().apply(Change::Profile(2));
        let mut expected = sim_settings();
        expected.profile = 2;
        expected.polling_hz = 500;
        expected.dpi_active = 0;
        // Published once read, in one push: never the new profile with the
        // previous one's DPI and polling.
        assert_eq!(recv_full(&rx).settings, Some(expected));
        assert_eq!(writes(&sim), [[0, 0x05, 3, 0]]);
        // Switch, then the active profile, its DPI and polling; names kept.
        assert_eq!(sent(&sim) - before, 1 + mouse_settings::exchanges(false));
        // The mouse notifying the switch: already read, no command.
        sim.emit(&profile(3));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(sent(&sim) - before, 1 + mouse_settings::exchanges(false));
        assert!(rx.try_recv().is_err());
        worker.stop();
    }

    #[test]
    fn own_profile_switch_event_sends_no_command() {
        let sim = sim_events();
        let lock_dir = temp_lock("own-profile");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            wake: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        worker.remote().apply(Change::Profile(1));
        let switched = recv_full(&rx).settings.expect("settings");
        assert_eq!((switched.profile, switched.stale), (1, false));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        // The mouse notifies the switch we made: nothing to send.
        sim.emit(&profile(2));
        thread::sleep(Duration::from_millis(150));
        assert_eq!(
            opens.load(Ordering::SeqCst),
            2,
            "command for our own switch"
        );
        assert!(rx.try_recv().is_err());
        // Events do get through: a switch made on the mouse is read.
        lock(&sim.mouse.st).ativo = 3;
        sim.emit(&profile(3));
        assert!(recv_full(&rx).settings.is_some_and(|s| s.stale));
        let state = recv_full(&rx);
        assert_eq!(
            state.settings.map(|s| (s.profile, s.stale)),
            Some((2, false))
        );
        assert_eq!(opens.load(Ordering::SeqCst), 3);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn profile_switched_but_unread_is_read_again() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            wake: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        // No DPI table on profile 2: the mouse never answers that read.
        let table = lock(&sim.mouse.st).mem.remove(&(2, 1, 0x01, 2, 0)).unwrap();
        worker.remote().apply(Change::Profile(1));
        let mut stale = sim_settings();
        stale.profile = 1;
        stale.stale = true;
        assert_eq!(recv_full(&rx).settings, Some(stale));
        // Back: the re-read comes soon, not after `fallback` (1 h).
        lock(&sim.mouse.st).mem.insert((2, 1, 0x01, 2, 0), table);
        let state = recv_until(&rx, |s| s.settings.as_ref().is_some_and(|s| !s.stale));
        let mut expected = sim_settings();
        expected.profile = 1;
        assert_eq!(state.settings, Some(expected));
        worker.stop();
    }

    #[test]
    fn refused_change_keeps_the_settings() {
        let sim = sim_events();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        // A receiver that does not do 2000 Hz.
        sim.refuse(1, 0x00);
        let before = sent(&sim);
        worker.remote().apply(Change::Polling(2000));
        // Refused at each attempt of `wlmouse-core`, then given up.
        wait_sent(&sim, before + FAST_TEMPOS.tentativas as usize);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(sent(&sim) - before, FAST_TEMPOS.tentativas as usize);
        assert!(rx.try_recv().is_err(), "settings moved without an ack");
        // Not retried, and the next change still goes through.
        worker.remote().apply(Change::DpiStage(4, (6400, 6400)));
        let mut expected = sim_settings();
        expected.dpi_active = 4;
        assert_eq!(recv_full(&rx).settings, Some(expected));
        worker.stop();
    }

    #[test]
    fn changes_wait_action_gap_reads_wait_min_gap() {
        let sim = sim_events();
        let lock_dir = temp_lock("action-gap");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let opened_at = probe.opened_at.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            min_gap: Duration::from_millis(600),
            action_gap: Duration::from_millis(100),
            wake: Duration::from_millis(10),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));

        // A user action: `action_gap` after the last command, not `min_gap`.
        worker.remote().apply(Change::DpiStage(0, (400, 400)));
        assert_eq!(recv_full(&rx).settings.map(|s| s.dpi_active), Some(0));
        let at = lock(&opened_at).clone();
        assert!(at[1] - at[0] >= timing.action_gap, "{:?}", at[1] - at[0]);
        assert!(
            at[1] - at[0] < Duration::from_millis(500),
            "{:?}",
            at[1] - at[0]
        );

        // An automatic read (profile changed on the mouse): `min_gap`.
        lock(&sim.mouse.st).ativo = 2;
        sim.emit(&profile(2));
        assert!(recv_full(&rx).settings.is_some_and(|s| s.stale));
        let state = recv_full(&rx);
        assert_eq!(
            state.settings.map(|s| (s.profile, s.stale)),
            Some((1, false))
        );
        assert_eq!(opens.load(Ordering::SeqCst), 3);
        let at = lock(&opened_at).clone();
        assert!(at[2] - at[1] >= timing.min_gap, "{:?}", at[2] - at[1]);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn changes_are_dropped_while_the_app_runs() {
        let sim = sim_events();
        let lock_dir = temp_lock("action-app");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            retry: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        sim.set_busy(true);
        let remote = worker.remote();
        remote.apply(Change::DpiStage(0, (400, 400)));
        remote.apply(Change::Polling(500));
        // Not sent, the menu told why at once; the settings did not move.
        let state = recv_full(&rx);
        assert_eq!(state.blocked, Some(Blocked::App));
        assert_eq!(state.settings, Some(sim_settings()));
        // A battery event does not delay the next check to `fallback`.
        sim.emit(&battery(70, false));
        assert_eq!(recv_full(&rx).blocked, Some(Blocked::App));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            opens.load(Ordering::SeqCst),
            1,
            "command while the app runs"
        );

        // The app changed the rate, then quits: no write, the settings are
        // read again, and the menu is free within `retry` (not `poll`, 1 h).
        set_sim(&sim, 1, 0x00, 1, vec![0x04]);
        let t0 = Instant::now();
        sim.set_busy(false);
        let state = recv_until(&rx, |s| s.blocked.is_none());
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
        let mut expected = sim_settings();
        expected.polling_hz = 250;
        assert_eq!(state.settings, Some(expected));
        assert_eq!(writes(&sim), Vec::<[u8; 4]>::new());
        thread::sleep(Duration::from_millis(100));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn last_change_of_a_kind_wins_behind_the_lock() {
        let (dir, lock) = temp_lock("action-last");
        let sim = sim_events();
        let probe = Probe::new(&sim, &lock);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        let held = lock.try_acquire().unwrap().expect("free lock");
        let remote = worker.remote();
        remote.apply(Change::DpiStage(0, (400, 400)));
        remote.apply(Change::Polling(500));
        remote.apply(Change::DpiStage(3, (3200, 3200)));
        assert_eq!(recv_full(&rx).blocked, Some(Blocked::Lock));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(opens.load(Ordering::SeqCst), 1, "command under a held lock");
        // Released: the rate, then only the last DPI stage.
        drop(held);
        let mut expected = sim_settings();
        expected.polling_hz = 500;
        expected.dpi_active = 3;
        let state = recv_until(&rx, |s| s.settings.as_ref() == Some(&expected));
        assert_eq!(state.blocked, None);
        assert_eq!(writes(&sim), [[1, 0x00, 1, 0x02], [1, 0x02, 1, 4]]);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(opens.load(Ordering::SeqCst), 3);
        worker.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn change_waits_for_the_lock() {
        let (dir, lock) = temp_lock("action-lock");
        let sim = sim_events();
        let probe = Probe::new(&sim, &lock);
        let opens = probe.opens.clone();
        let unlocked = probe.unlocked_command.clone();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        let held = lock.try_acquire().unwrap().expect("free lock");
        worker.remote().apply(Change::DpiStage(1, (800, 800)));
        assert_eq!(recv_full(&rx).blocked, Some(Blocked::Lock));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(opens.load(Ordering::SeqCst), 1, "command under a held lock");
        drop(held);
        let state = recv_until(&rx, |s| s.blocked.is_none());
        assert_eq!(state.settings.map(|s| s.dpi_active), Some(1));
        assert_eq!(writes(&sim), [[1, 0x02, 1, 2]]);
        assert!(!unlocked.load(Ordering::SeqCst), "command sent unlocked");
        worker.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn asleep_reads_no_settings_and_drops_changes() {
        let sim = sim_events();
        sim.set_battery(82, false, true);
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(sim.clone(), tx, TrayState::UNKNOWN, EVENTS_ONLY).unwrap();
        assert_eq!(recv_full(&rx), present(None, false, true));
        // The battery read only, with its retries: no settings exchange.
        assert_eq!(sent(&sim), FAST_TEMPOS.tentativas as usize);
        // Settings unknown (greyed menu): a late change is dropped.
        worker.remote().apply(Change::DpiStage(0, (400, 400)));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(sent(&sim), FAST_TEMPOS.tentativas as usize);
        assert!(rx.try_recv().is_err());
        worker.stop();
    }

    #[test]
    fn dpi_event_with_another_value_reads_again() {
        let sim = sim_events();
        let lock_dir = temp_lock("dpi-value");
        let probe = Probe::new(&sim, &lock_dir.1);
        let opens = probe.opens.clone();
        let (tx, rx) = mpsc::channel();
        let timing = Timing {
            wake: Duration::from_millis(20),
            ..EVENTS_ONLY
        };
        let worker = Worker::spawn(probe, tx, TrayState::UNKNOWN, timing).unwrap();
        assert_eq!(recv_full(&rx).settings, Some(sim_settings()));
        // Stage 3 at 1600, as known: nothing to do.
        sim.emit(&dpi(3, 1600));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        // Stage 2 is not 800 any more (changed elsewhere): read again.
        let mut table = vec![5];
        for v in [400u16, 900, 1600, 3200, 6400] {
            table.extend(v.to_be_bytes().repeat(2));
        }
        set_sim(&sim, 1, 0x01, 1, table);
        set_sim(&sim, 1, 0x02, 1, vec![2]);
        let before = sent(&sim);
        sim.emit(&dpi(2, 900));
        let settings = recv_full(&rx).settings.expect("settings");
        assert_eq!(settings.dpi_stages[1], (900, 900));
        assert_eq!(settings.dpi_active, 1);
        assert_eq!(sent(&sim) - before, 1 + mouse_settings::exchanges(false));
        worker.stop();
        fs::remove_dir_all(&lock_dir.0).unwrap();
    }

    #[test]
    fn newer_change_replaces_a_pending_one_of_its_kind() {
        let mut run = run_for(&sim());
        assert_eq!(
            run.take(Command::Apply(Change::DpiStage(0, (400, 400)))),
            Wake::Asked
        );
        run.take(Command::Apply(Change::Polling(500)));
        run.take(Command::Apply(Change::DpiStage(2, (1600, 1600))));
        run.take(Command::Apply(Change::Profile(1)));
        assert_eq!(
            run.actions,
            [
                Change::Polling(500),
                Change::DpiStage(2, (1600, 1600)),
                Change::Profile(1)
            ]
        );
    }

    #[test]
    fn settings_errors_do_not_reset_each_other() {
        let mut run = run_for(&sim());
        let reading = || Reading {
            poll: Poll::Battery {
                level: 50,
                charging: false,
            },
            settings: Some(Err("lecture des réglages : x".to_owned())),
        };
        // The battery answer clears `last_error`, not the settings one: the
        // same settings failure is printed once, not at every poll.
        let _ = run.apply_reading(reading());
        let _ = run.apply_reading(reading());
        assert_eq!(run.last_error, None);
        assert_eq!(
            run.last_settings_error.as_deref(),
            Some("lecture des réglages : x")
        );
    }
}
