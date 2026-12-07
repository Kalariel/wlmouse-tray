//! wlmouse-tray: battery level of a WLMOUSE Beast Max mouse in the system tray.

mod config;
mod demo;
mod device_worker;
mod events;
mod icon;
mod notify;
mod tray;
mod vendor_events;

use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};

use device_worker::{RealMouse, SimulatedMouse, Timing, Worker};
use tray::{TrayHandle, TrayState};

const USAGE: &str = "\
Usage : wlmouse-tray [--demo | --simulado | --hidraw]

  --demo         fait défiler des états fictifs toutes les 2 s
  --simulado     lit une souris simulée dont l'état change toutes les 2 s
  --hidraw       suit la vraie souris (expérimental) : écoute ses
                 notifications, l'interroge au démarrage puis après 5 min
                 sans nouvelles ; aucune commande pendant que wlmouse-app
                 tourne
  -h, --help     affiche cette aide
  -V, --version  affiche la version

Sans option, l'icône affiche un niveau inconnu.
WLMOUSE_TRAY_DEBUG=1 journalise les notifications brutes sur stderr.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// No device access yet: "unknown" level.
    Idle,
    Demo,
    Simulado,
    Hidraw,
}

fn main() -> ExitCode {
    let mut mode = Mode::Idle;
    for arg in std::env::args().skip(1) {
        let requested = match arg.as_str() {
            "--demo" => Mode::Demo,
            "--simulado" => Mode::Simulado,
            "--hidraw" => Mode::Hidraw,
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
        if mode != Mode::Idle && mode != requested {
            eprintln!("wlmouse-tray : --demo, --simulado et --hidraw s'excluent\n\n{USAGE}");
            return ExitCode::from(2);
        }
        mode = requested;
    }

    let initial = match mode {
        Mode::Demo => demo::STATES[0],
        _ => TrayState::UNKNOWN,
    };

    let (quit_tx, quit_rx) = mpsc::channel();
    let tray = match TrayHandle::spawn(initial, quit_tx) {
        Ok(tray) => tray,
        Err(e) => {
            eprintln!("wlmouse-tray : impossible de créer l'icône de notification : {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut sim = None;
    let worker = match mode {
        Mode::Simulado => {
            let mouse = SimulatedMouse::with_events();
            demo::apply(&demo::SIM_SCENARIO[0], &mouse);
            let worker = Worker::spawn(mouse.clone(), tray.clone(), initial, demo::SIM_TIMING);
            sim = Some(mouse);
            Some(worker)
        }
        Mode::Hidraw => Some(Worker::spawn(
            RealMouse,
            tray.clone(),
            initial,
            Timing::DEFAULT,
        )),
        Mode::Idle | Mode::Demo => None,
    };
    let worker = match worker.transpose() {
        Ok(worker) => worker,
        Err(e) => {
            eprintln!("wlmouse-tray : impossible de lancer la lecture de la souris : {e}");
            tray.shutdown();
            return ExitCode::FAILURE;
        }
    };

    let mut step = 0;
    let mut tick = || match mode {
        Mode::Demo => {
            step = (step + 1) % demo::STATES.len();
            tray.set_state(demo::STATES[step])
        }
        Mode::Simulado => {
            step = (step + 1) % demo::SIM_SCENARIO.len();
            if let Some(sim) = &sim {
                demo::apply(&demo::SIM_SCENARIO[step], sim);
            }
            true
        }
        Mode::Idle | Mode::Hidraw => true,
    };
    let ticking = matches!(mode, Mode::Demo | Mode::Simulado);
    wait_for_quit(&quit_rx, ticking, &mut tick);

    if let Some(worker) = worker {
        worker.stop();
    }
    tray.shutdown();
    ExitCode::SUCCESS
}

/// Blocks until "Quitter" is picked or the tray is gone. When `ticking`,
/// calls `tick` every [`demo::STEP`] meanwhile; `tick` returning `false`
/// (tray stopped) ends the wait too.
fn wait_for_quit(quit: &Receiver<()>, ticking: bool, tick: &mut dyn FnMut() -> bool) {
    if !ticking {
        // Ok: "Quitter"; Err: the tray (and its sender) is gone.
        let _ = quit.recv();
        return;
    }
    loop {
        match quit.recv_timeout(demo::STEP) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                if !tick() {
                    return;
                }
            }
        }
    }
}
