//! wlmouse-tray: battery level of a WLMOUSE Beast Max mouse in the system tray.

mod config;
mod device_worker;
mod events;
mod icon;
mod notify;
mod tray;

fn main() {
    println!("wlmouse-tray {}", env!("CARGO_PKG_VERSION"));
}
