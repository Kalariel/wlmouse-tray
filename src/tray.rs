//! StatusNotifierItem tray (ksni, blocking API).
//!
//! [`BeastTray`] is the ksni model: it holds the current [`TrayState`] and the
//! icon pixmaps rendered from it. [`TrayHandle`] is what the rest of the
//! program keeps: [`TrayHandle::set_state`] pushes a new state (from the demo
//! loop or the device worker) and ksni signals the changed properties to the
//! tray host. A left click on the icon asks the device worker for a battery
//! reading ([`TrayHandle::set_refresher`]); a right click opens the menu.

use std::sync::mpsc::Sender;

use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Category, Icon, Status, ToolTip};

use crate::device_worker::Refresher;
use crate::icon::{self, IconState};
use crate::mouse_settings::MouseSettings;

/// Name shown as the item title and in the tooltip / menu.
pub const DEVICE_NAME: &str = "Beast Max";

/// Pixmap sizes published in `IconPixmap`. The host (Plasma builds a `QIcon`
/// from the list) may pick the closest size for the panel and its scale factor,
/// so several sizes keep the digits crisp instead of being rescaled.
pub const ICON_SIZES: [u32; 6] = [16, 22, 24, 32, 48, 64];

/// Everything the tray displays. The device worker builds one of these per
/// poll or event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayState {
    pub device: IconState,
    /// Profile, DPI and polling settings, as last read from the mouse (and
    /// followed through its DPI notifications). `None` until read, when the
    /// read failed, and once the mouse is gone. Not shown yet (future menu).
    pub settings: Option<MouseSettings>,
}

impl TrayState {
    /// Mouse assumed present, level never read.
    pub const UNKNOWN: TrayState = TrayState {
        device: IconState::Present {
            level: None,
            charging: false,
            asleep: false,
        },
        settings: None,
    };

    /// Short French description of the state, without the device name
    /// (e.g. "78 %", "42 % — en charge", "souris non détectée").
    pub fn summary(&self) -> String {
        match self.device {
            IconState::Disconnected => "souris non détectée".to_owned(),
            IconState::Present {
                level,
                charging,
                asleep,
            } => {
                let pct = level.map(|l| format!("{} %", l.min(100)));
                let mut s = match (asleep, &pct) {
                    (true, Some(p)) => format!("en veille (dernier niveau {p})"),
                    (true, None) => "en veille (niveau inconnu)".to_owned(),
                    (false, Some(p)) => p.clone(),
                    (false, None) => "niveau inconnu".to_owned(),
                };
                if charging {
                    s.push_str(" — en charge");
                }
                s
            }
        }
    }

    /// One-line status with the device name, used as tooltip title and as
    /// the menu info line (e.g. "Beast Max — 78 %").
    pub fn status_line(&self) -> String {
        format!("{DEVICE_NAME} — {}", self.summary())
    }

    /// True when the battery is low and not charging. Asleep counts too: the
    /// battery does not recharge while the mouse sleeps.
    pub fn needs_attention(&self) -> bool {
        matches!(
            self.device,
            IconState::Present {
                level: Some(l),
                charging: false,
                ..
            } if l < icon::RED_BELOW
        )
    }
}

/// The ksni tray model.
pub struct BeastTray {
    state: TrayState,
    /// Pixmaps for `state`, rendered once per state change (the host may
    /// query `IconPixmap` many times).
    icons: Vec<Icon>,
    /// Signalled when the user picks "Quitter"; the main thread then shuts
    /// the service down.
    quit: Sender<()>,
    /// Asks the device worker for a reading on left click. `None` until the
    /// worker runs, and in demo mode: the click does nothing.
    refresh: Option<Refresher>,
}

impl BeastTray {
    pub fn new(state: TrayState, quit: Sender<()>) -> Self {
        BeastTray {
            icons: render_icons(&state.device),
            state,
            quit,
            refresh: None,
        }
    }

    /// Replaces the state, re-rendering the icons only if it changed.
    pub fn set_state(&mut self, state: TrayState) {
        if state.device != self.state.device {
            self.icons = render_icons(&state.device);
        }
        self.state = state;
    }
}

/// Renders `state` at every size of [`ICON_SIZES`], in ksni's ARGB32 layout.
pub fn render_icons(state: &IconState) -> Vec<Icon> {
    ICON_SIZES
        .iter()
        .map(|&size| {
            let pix = icon::render(state, size);
            Icon {
                width: pix.width as i32,
                height: pix.height as i32,
                data: pix.to_argb32(),
            }
        })
        .collect()
}

impl ksni::Tray for BeastTray {
    // Left click refreshes the battery (`activate`); the menu stays on the
    // right click.
    const MENU_ON_ACTIVATE: bool = false;

    fn id(&self) -> String {
        env!("CARGO_PKG_NAME").to_owned()
    }

    fn title(&self) -> String {
        DEVICE_NAME.to_owned()
    }

    fn category(&self) -> Category {
        Category::Hardware
    }

    fn status(&self) -> Status {
        if self.state.needs_attention() {
            Status::NeedsAttention
        } else {
            Status::Active
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icons.clone()
    }

    // Hosts may swap to the attention icon under NeedsAttention: keep showing
    // the percentage.
    fn attention_icon_pixmap(&self) -> Vec<Icon> {
        self.icons.clone()
    }

    // No feedback of its own: the icon shows the reading when it comes.
    fn activate(&mut self, _x: i32, _y: i32) {
        if let Some(refresh) = &self.refresh {
            refresh.refresh();
        }
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.state.status_line(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: self.state.status_line(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            // Future items go here: profil, DPI, polling, "Ouvrir le
            // configurateur" (followed by their own separator).
            StandardItem {
                label: "Quitter".to_owned(),
                icon_name: "application-exit".to_owned(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.quit.send(());
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Owner side of the running tray service. Clones drive the same service.
#[derive(Clone)]
pub struct TrayHandle {
    handle: ksni::blocking::Handle<BeastTray>,
}

impl TrayHandle {
    /// Registers the item on the session bus. Fails if D-Bus is
    /// unavailable. A missing StatusNotifierWatcher is not an error: at login
    /// the daemon may start before Plasma's panel, so ksni waits for the
    /// watcher to appear and registers then (`assume_sni_available`).
    pub fn spawn(state: TrayState, quit: Sender<()>) -> Result<Self, ksni::Error> {
        let handle = BeastTray::new(state, quit)
            .assume_sni_available(true)
            .spawn()?;
        Ok(TrayHandle { handle })
    }

    /// Pushes a new state to the tray. Returns `false` if the tray service
    /// has stopped.
    pub fn set_state(&self, state: TrayState) -> bool {
        self.handle
            .update(|tray: &mut BeastTray| tray.set_state(state))
            .is_some()
    }

    /// Makes a left click on the icon ask `refresher` for a reading.
    /// Returns `false` if the tray service has stopped.
    pub fn set_refresher(&self, refresher: Refresher) -> bool {
        self.handle
            .update(|tray: &mut BeastTray| tray.refresh = Some(refresher))
            .is_some()
    }

    /// Unregisters the item and waits for the service to stop.
    pub fn shutdown(self) {
        self.handle.shutdown().wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;
    use std::sync::mpsc;

    fn present(level: Option<u8>, charging: bool, asleep: bool) -> TrayState {
        TrayState {
            device: IconState::Present {
                level,
                charging,
                asleep,
            },
            settings: None,
        }
    }

    #[test]
    fn summaries_are_french() {
        assert_eq!(present(Some(78), false, false).summary(), "78 %");
        assert_eq!(present(Some(42), true, false).summary(), "42 % — en charge");
        assert_eq!(
            present(Some(42), false, true).summary(),
            "en veille (dernier niveau 42 %)"
        );
        assert_eq!(
            present(None, false, true).summary(),
            "en veille (niveau inconnu)"
        );
        assert_eq!(TrayState::UNKNOWN.summary(), "niveau inconnu");
        assert_eq!(
            present(None, true, false).summary(),
            "niveau inconnu — en charge"
        );
        assert_eq!(
            TrayState {
                device: IconState::Disconnected,
                settings: None,
            }
            .summary(),
            "souris non détectée"
        );
        assert_eq!(present(Some(150), false, false).summary(), "100 %");
    }

    #[test]
    fn status_line_has_device_name() {
        assert_eq!(
            present(Some(78), false, false).status_line(),
            "Beast Max — 78 %"
        );
    }

    #[test]
    fn needs_attention_only_when_low_and_not_charging() {
        assert!(present(Some(19), false, false).needs_attention());
        assert!(present(Some(5), false, true).needs_attention());
        assert!(!present(Some(20), false, false).needs_attention());
        assert!(!present(Some(5), true, false).needs_attention());
        assert!(!present(None, false, false).needs_attention());
        assert!(!TrayState {
            device: IconState::Disconnected,
            settings: None,
        }
        .needs_attention());
    }

    #[test]
    fn icons_cover_all_sizes_in_argb32() {
        let icons = render_icons(&IconState::Disconnected);
        assert_eq!(icons.len(), ICON_SIZES.len());
        for (icon, &size) in icons.iter().zip(&ICON_SIZES) {
            assert_eq!((icon.width, icon.height), (size as i32, size as i32));
            assert_eq!(icon.data.len(), (size * size * 4) as usize);
            // Top-left pixel: transparent, alpha first (ARGB).
            assert_eq!(icon.data[0], 0, "corner alpha at {size} px");
        }
    }

    #[test]
    fn set_state_rerenders_icons() {
        let (tx, _rx) = mpsc::channel();
        let mut tray = BeastTray::new(TrayState::UNKNOWN, tx);
        let before = tray.icon_pixmap();
        let low = present(Some(5), false, false);
        tray.set_state(low.clone());
        assert_eq!(tray.state, low);
        assert_ne!(tray.icon_pixmap()[0].data, before[0].data);
        assert_eq!(tray.status(), Status::NeedsAttention);
        assert_eq!(tray.tool_tip().title, "Beast Max — 5 %");
    }

    #[test]
    fn left_click_asks_for_a_refresh() {
        use crate::device_worker::Command;
        let (tx, _quit) = mpsc::channel();
        let mut tray = BeastTray::new(TrayState::UNKNOWN, tx);
        const { assert!(!BeastTray::MENU_ON_ACTIVATE) };
        // No worker yet (or demo mode): nothing to do.
        tray.activate(0, 0);
        let (refresh_tx, refresh_rx) = mpsc::channel();
        tray.refresh = Some(Refresher::new(refresh_tx));
        tray.activate(0, 0);
        assert!(matches!(refresh_rx.try_recv(), Ok(Command::Refresh(_))));
        assert!(refresh_rx.try_recv().is_err());
    }

    #[test]
    fn menu_is_info_separator_quit() {
        let (tx, rx) = mpsc::channel();
        let mut tray = BeastTray::new(present(Some(78), false, false), tx);
        let menu = tray.menu();
        assert_eq!(menu.len(), 3);
        match &menu[0] {
            MenuItem::Standard(item) => {
                assert_eq!(item.label, "Beast Max — 78 %");
                assert!(!item.enabled);
            }
            other => panic!("unexpected first item: {other:?}"),
        }
        assert!(matches!(menu[1], MenuItem::Separator));
        match &menu[2] {
            MenuItem::Standard(item) => {
                assert_eq!(item.label, "Quitter");
                (item.activate)(&mut tray);
            }
            other => panic!("unexpected last item: {other:?}"),
        }
        assert!(rx.try_recv().is_ok());
    }
}
