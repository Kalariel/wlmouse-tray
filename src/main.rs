//! wlmouse-tray: battery level of a WLMOUSE Beast Max mouse in the system tray.

mod config;
mod demo;
mod device_worker;
mod events;
mod icon;
mod notify;
mod tray;

use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};

use tray::{TrayHandle, TrayState};

const USAGE: &str = "\
Usage : wlmouse-tray [--demo]

  --demo         fait défiler des états fictifs toutes les 2 s
  -h, --help     affiche cette aide
  -V, --version  affiche la version";

fn main() -> ExitCode {
    let mut demo = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--demo" => demo = true,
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
        }
    }

    let states: &[TrayState] = if demo {
        &demo::STATES
    } else {
        // The device is not wired yet: show "unknown" until the worker exists.
        &[TrayState::UNKNOWN]
    };

    let (quit_tx, quit_rx) = mpsc::channel();
    let tray = match TrayHandle::spawn(states[0], quit_tx) {
        Ok(tray) => tray,
        Err(e) => {
            eprintln!("wlmouse-tray : impossible de créer l'icône de notification : {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut step = 0;
    loop {
        match quit_rx.recv_timeout(demo::STEP) {
            // "Quitter" picked, or the tray (and its sender) is gone.
            Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if states.len() > 1 {
                    step = (step + 1) % states.len();
                    if !tray.set_state(states[step]) {
                        break;
                    }
                }
            }
        }
    }

    tray.shutdown();
    ExitCode::SUCCESS
}
