//! wlmouse-tray: battery level of a WLMOUSE Beast Max mouse in the system tray.

mod config;
mod device_worker;
mod events;
#[allow(dead_code)] // wired into the tray in a later round
mod icon;
mod notify;
mod tray;

fn main() {
    println!("wlmouse-tray {}", env!("CARGO_PKG_VERSION"));
}
