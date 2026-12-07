//! wlmouse-tray: battery level of a WLMOUSE Beast Max mouse in the system tray.

mod command_lock;
mod configurator;
mod demo;
mod device_worker;
mod icon;
mod mouse_settings;
mod notify;
mod tray;
mod vendor_events;

use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};

use device_worker::{RealMouse, SimulatedMouse, Timing, Worker};
use notify::{AlertingSink, Notifier};
use tray::{TrayHandle, TrayState};

const USAGE: &str = "\
Usage : wlmouse-tray [--demo | --simulado]

Sans option, suit la vraie souris : écoute ses notifications, l'interroge
au démarrage, au réveil puis après 5 min sans nouvelles. Un clic gauche
sur l'icône l'interroge dès que possible ; le clic droit ouvre le menu (DPI,
profil, polling). Aucune commande
pendant que wlmouse-app tourne ni quand le verrou
$XDG_RUNTIME_DIR/wlmouse.lock est pris par un autre programme.

  --demo         fait défiler des états fictifs toutes les 2 s
  --simulado     lit une souris simulée dont l'état change toutes les 2 s
  --hidraw       ancien nom du mode par défaut (accepté, sans effet)
  -h, --help     affiche cette aide
  -V, --version  affiche la version

WLMOUSE_TRAY_DEBUG=1 journalise les notifications brutes sur stderr.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The real mouse (default).
    Real,
    Demo,
    Simulado,
}

fn main() -> ExitCode {
    let mut chosen = None;
    for arg in std::env::args().skip(1) {
        let requested = match arg.as_str() {
            "--demo" => Mode::Demo,
            "--simulado" => Mode::Simulado,
            // Former opt-in for the real mouse, now the default: kept so
            // existing autostart entries keep working.
            "--hidraw" => Mode::Real,
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("wlmouse-tray {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("wlmouse-tray : argument inconnu « {other} »\n\n{USAGE}");
                return ExitCode::from(2);
            }
        };
        if chosen.is_some_and(|m| m != requested) {
            eprintln!("wlmouse-tray : --demo, --simulado et --hidraw s'excluent\n\n{USAGE}");
            return ExitCode::from(2);
        }
        chosen = Some(requested);
    }
    let mode = chosen.unwrap_or(Mode::Real);

    let initial = match mode {
        Mode::Demo => demo::STATES[0].clone(),
        _ => TrayState::UNKNOWN,
    };

    let (quit_tx, quit_rx) = mpsc::channel();
    let tray = match TrayHandle::spawn(initial.clone(), quit_tx) {
        Ok(tray) => tray,
        Err(e) => {
            eprintln!("wlmouse-tray : impossible de créer l'icône de notification : {e}");
            return ExitCode::FAILURE;
        }
    };

    // Low-battery notifications follow the worker's states (real or
    // simulated mouse); the demo only drives the icon.
    let notifier = match mode {
        Mode::Demo => None,
        _ => match Notifier::spawn() {
            Ok(notifier) => Some(notifier),
            Err(e) => {
                eprintln!("wlmouse-tray : impossible de lancer les notifications : {e}");
                tray.shutdown();
                return ExitCode::FAILURE;
            }
        },
    };
    let mut sim = None;
    let worker = match (mode, &notifier) {
        (Mode::Simulado, Some(notifier)) => {
            let mouse = SimulatedMouse::with_events();
            demo::apply(&demo::SIM_SCENARIO[0], &mouse);
            let sink = AlertingSink::new(tray.clone(), notifier);
            let worker = Worker::spawn(mouse.clone(), sink, initial, demo::SIM_TIMING);
            sim = Some(mouse);
            Some(worker)
        }
        (Mode::Real, Some(notifier)) => Some(Worker::spawn(
            RealMouse::default(),
            AlertingSink::new(tray.clone(), notifier),
            initial,
            Timing::DEFAULT,
        )),
        _ => None,
    };
    let worker = match worker.transpose() {
        Ok(worker) => worker,
        Err(e) => {
            eprintln!("wlmouse-tray : impossible de lancer la lecture de la souris : {e}");
            tray.shutdown();
            return ExitCode::FAILURE;
        }
    };
    // Left click → reading, menu → changes. A stopped tray is noticed by
    // `wait_for_quit`.
    if let Some(worker) = &worker {
        tray.set_remote(worker.remote());
    }

    let mut step = 0;
    let mut tick = || match mode {
        Mode::Demo => {
            step = (step + 1) % demo::STATES.len();
            tray.set_state(demo::STATES[step].clone())
        }
        Mode::Simulado => {
            step = (step + 1) % demo::SIM_SCENARIO.len();
            if let Some(sim) = &sim {
                demo::apply(&demo::SIM_SCENARIO[step], sim);
            }
            true
        }
        Mode::Real => true,
    };
    let ticking = matches!(mode, Mode::Demo | Mode::Simulado);
    let quit = wait_for_quit(&quit_rx, ticking, &mut tick);

    if let Some(worker) = worker {
        worker.stop();
    }
    tray.shutdown();
    match quit {
        Quit::Requested => ExitCode::SUCCESS,
        Quit::TrayGone => {
            // Not a clean exit: systemd's Restart=on-failure brings it back.
            eprintln!("wlmouse-tray : l'icône de notification s'est arrêtée");
            ExitCode::FAILURE
        }
    }
}

/// Why [`wait_for_quit`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Quit {
    /// "Quitter" was picked: the only clean exit.
    Requested,
    /// The tray thread is gone (its sender dropped, or it stopped taking
    /// states).
    TrayGone,
}

/// Blocks until "Quitter" is picked or the tray is gone. When `ticking`,
/// calls `tick` every [`demo::STEP`] meanwhile; `tick` returning `false`
/// (tray stopped) ends the wait too.
fn wait_for_quit(quit: &Receiver<()>, ticking: bool, tick: &mut dyn FnMut() -> bool) -> Quit {
    if !ticking {
        // Err: the tray (and its sender) is gone.
        return match quit.recv() {
            Ok(()) => Quit::Requested,
            Err(_) => Quit::TrayGone,
        };
    }
    loop {
        match quit.recv_timeout(demo::STEP) {
            Ok(()) => return Quit::Requested,
            Err(RecvTimeoutError::Disconnected) => return Quit::TrayGone,
            Err(RecvTimeoutError::Timeout) => {
                if !tick() {
                    return Quit::TrayGone;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quitter_is_a_clean_exit() {
        for ticking in [false, true] {
            let (tx, rx) = mpsc::channel();
            tx.send(()).unwrap();
            assert_eq!(wait_for_quit(&rx, ticking, &mut || true), Quit::Requested);
        }
    }

    #[test]
    fn tray_gone_is_a_failure() {
        for ticking in [false, true] {
            let (tx, rx) = mpsc::channel::<()>();
            drop(tx);
            assert_eq!(wait_for_quit(&rx, ticking, &mut || true), Quit::TrayGone);
        }
        // Ticking: the tray refusing a state ends the wait as a failure too.
        let (_tx, rx) = mpsc::channel::<()>();
        assert_eq!(wait_for_quit(&rx, true, &mut || false), Quit::TrayGone);
    }
}
