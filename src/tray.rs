//! StatusNotifierItem tray (ksni, blocking API).
//!
//! [`BeastTray`] is the ksni model: it holds the current [`TrayState`] and the
//! icon pixmaps rendered from it. [`TrayHandle`] is what the rest of the
//! program keeps: [`TrayHandle::set_state`] pushes a new state (from the demo
//! loop or the device worker) and ksni signals the changed properties to the
//! tray host. A left click on the icon asks the device worker for a battery
//! reading ([`TrayHandle::set_remote`]); a right click opens the menu, whose
//! DPI / profile / polling submenus ask the worker for a change. When
//! `wlmouse-app` is in `PATH`, "Open configurator" launches it. The
//! language submenu switches the interface between the system language,
//! English and French, and saves the choice.
//!
//! The menu always shows the published settings, never what was just
//! picked: the check moves once the mouse has acknowledged the change and
//! the worker has published it (the host re-reads the menu after a click).

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc::Sender;

use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, RadioGroup, RadioItem, StandardItem, SubMenu};
use ksni::{Category, Icon, Status, ToolTip};

use crate::config;
use crate::configurator;
use crate::device_worker::Remote;
use crate::i18n::{Lang, LangChoice, SharedLang, LANGUAGE_MENU};
use crate::icon::{self, IconState};
use crate::mouse_settings::{Change, MouseSettings};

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
    /// read failed, and once the mouse is gone.
    pub settings: Option<MouseSettings>,
    /// Another program owned the command channel at the worker's last
    /// attempt to send a command; `None` once a command went through.
    pub blocked: Option<Blocked>,
}

/// Why no command can be sent to the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// `wlmouse-app` is running.
    App,
    /// Another program holds the command lock.
    Lock,
}

/// One settings submenu, before it becomes ksni items: a radio group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choices {
    pub label: &'static str,
    pub enabled: bool,
    /// Radio items: label, and the change picking it asks for.
    pub options: Vec<(String, Change)>,
    /// Index of the checked item, if any.
    pub checked: Option<usize>,
}

/// Menu label of a DPI stage: "800", or "800×600" when X and Y differ.
pub fn dpi_label((x, y): (u16, u16)) -> String {
    if x == y {
        x.to_string()
    } else {
        format!("{x}×{y}")
    }
}

/// Menu label of profile `p` (0-based): its name, else "Profile N".
pub fn profile_label(settings: &MouseSettings, p: usize, lang: Lang) -> String {
    match settings.profile_names.get(p).map(|n| n.trim()) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => lang.profile_n(p + 1),
    }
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
        blocked: None,
    };

    /// Short description of the state in `lang`, without the device name
    /// (e.g. "78%", "42% — charging", "mouse not detected").
    pub fn summary(&self, lang: Lang) -> String {
        match self.device {
            IconState::Disconnected => lang.not_detected().to_owned(),
            IconState::Present {
                level,
                charging,
                asleep,
            } => {
                let pct = level.map(|l| lang.percent(l.min(100)));
                let mut s = match (asleep, &pct) {
                    (true, Some(p)) => lang.asleep_last(p),
                    (true, None) => lang.asleep_unknown().to_owned(),
                    (false, Some(p)) => p.clone(),
                    (false, None) => lang.unknown_level().to_owned(),
                };
                if charging {
                    s.push_str(lang.charging_suffix());
                }
                s
            }
        }
    }

    /// One-line status with the device name, used as tooltip title and as
    /// the menu info line (e.g. "Beast Max — 78%").
    pub fn status_line(&self, lang: Lang) -> String {
        format!("{DEVICE_NAME} — {}", self.summary(lang))
    }

    /// Whether the settings can be changed now: known, mouse awake, no other
    /// program on the command channel (as far as the worker knows).
    pub fn controllable(&self) -> bool {
        self.settings.is_some()
            && self.blocked.is_none()
            && matches!(self.device, IconState::Present { asleep: false, .. })
    }

    /// The DPI, profile and polling submenus. Greyed out when not
    /// [`controllable`](Self::controllable); DPI and polling also while
    /// the settings are stale (a profile change is being read: their
    /// values belong to the previous profile). The profile submenu then
    /// already shows the new profile, as notified by the mouse.
    pub fn menu_choices(&self, lang: Lang) -> [Choices; 3] {
        let enabled = self.controllable();
        let fresh = enabled && self.settings.as_ref().is_some_and(|s| !s.stale);
        let mut dpi = Choices {
            label: lang.menu_dpi(),
            enabled: fresh,
            options: Vec::new(),
            checked: None,
        };
        let mut profile = Choices {
            label: lang.menu_profile(),
            enabled,
            options: Vec::new(),
            checked: None,
        };
        let mut polling = Choices {
            label: lang.menu_polling(),
            enabled: fresh,
            options: Vec::new(),
            checked: None,
        };
        if let Some(s) = &self.settings {
            dpi.options = s
                .dpi_stages
                .iter()
                .enumerate()
                .map(|(i, &xy)| (dpi_label(xy), Change::DpiStage(i, xy)))
                .collect();
            dpi.checked = (s.dpi_active < s.dpi_stages.len()).then_some(s.dpi_active);
            profile.options = (0..s.profile_names.len())
                .map(|p| (profile_label(s, p, lang), Change::Profile(p)))
                .collect();
            profile.checked = Some(s.profile);
            let rates = s.polling_rates();
            polling.checked = rates.iter().position(|&hz| hz == s.polling_hz);
            polling.options = rates
                .into_iter()
                .map(|hz| (format!("{hz} Hz"), Change::Polling(hz)))
                .collect();
        }
        [dpi, profile, polling]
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
    /// Signalled when the user picks "Quit"; the main thread then shuts
    /// the service down.
    quit: Sender<()>,
    /// Language of the texts, shared with the notification thread.
    lang: SharedLang,
    /// The language setting, as checked in the language submenu.
    lang_choice: LangChoice,
    /// Where a language picked in the menu is saved; `None` (no home
    /// directory, and in tests): not saved.
    config_path: Option<PathBuf>,
    /// Asks the device worker for a reading on left click, and for the
    /// changes picked in the menu. `None` until the worker runs, and in demo
    /// mode: clicks do nothing.
    remote: Option<Remote>,
    /// `PATH` at startup, searched for `wlmouse-app` at each menu build
    /// and for `systemd-run` when launching it.
    path: OsString,
    /// Whether the daemon runs as a systemd service, read at startup: the
    /// configurator is then launched in a scope of its own.
    under_systemd: bool,
}

impl BeastTray {
    /// A tray in `lang`, with the language setting on "Auto" and not
    /// saved.
    pub fn new(state: TrayState, quit: Sender<()>, lang: SharedLang) -> Self {
        BeastTray {
            icons: render_icons(&state.device),
            state,
            quit,
            lang,
            lang_choice: LangChoice::Auto,
            config_path: None,
            remote: None,
            path: std::env::var_os("PATH").unwrap_or_default(),
            under_systemd: configurator::under_systemd(),
        }
    }

    /// Launches the configurator at `program`, then, once the app shows up
    /// in `/proc` (see [`configurator::launch_from`]), asks the worker for a
    /// reading: it finds the app running, greys the menu at once, and reads
    /// again (settings included) once the app has quit. The wait runs off
    /// the menu thread.
    fn open_configurator(&self, program: &std::path::Path) {
        let remote = self.remote.clone();
        let on_visible = move || {
            if let Some(remote) = remote {
                remote.refresh();
            }
        };
        if let Err(e) =
            configurator::launch_from(program, self.under_systemd, &self.path, on_visible)
        {
            eprintln!(
                "wlmouse-tray : lancement de {} impossible : {e}",
                program.display()
            );
        }
    }

    /// Switches the interface to `choice` (picked in the menu) at once, and
    /// saves it. A failed save is logged; the choice still applies until
    /// the daemon stops.
    fn set_lang(&mut self, choice: LangChoice) {
        self.lang_choice = choice;
        self.lang.set(choice.resolve(Lang::from_env));
        let Some(path) = &self.config_path else {
            return;
        };
        if let Err(e) = config::save_lang(path, choice) {
            eprintln!(
                "wlmouse-tray : enregistrement de la langue dans {} impossible : {e}",
                path.display()
            );
        }
    }

    /// Asks the worker for `change` (picked in the menu). The menu keeps
    /// showing the published settings until the worker publishes new ones.
    fn ask(&self, change: Change) {
        if let Some(remote) = &self.remote {
            remote.apply(change);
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
        if let Some(remote) = &self.remote {
            remote.refresh();
        }
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.state.status_line(self.lang.get()),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let lang = self.lang.get();
        let mut menu = vec![
            StandardItem {
                label: self.state.status_line(lang),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
        ];
        menu.extend(self.state.menu_choices(lang).map(submenu));
        if let Some(program) = configurator::find(&self.path) {
            menu.push(
                StandardItem {
                    label: lang.open_configurator().to_owned(),
                    icon_name: "configure".to_owned(),
                    activate: Box::new(move |tray: &mut Self| tray.open_configurator(&program)),
                    ..Default::default()
                }
                .into(),
            );
        }
        menu.push(language_submenu(self.lang_choice, lang));
        menu.push(MenuItem::Separator);
        menu.push(
            StandardItem {
                label: lang.quit().to_owned(),
                icon_name: "application-exit".to_owned(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.quit.send(());
                }),
                ..Default::default()
            }
            .into(),
        );
        menu
    }
}

/// A settings submenu holding one radio group. The checked item is the
/// published value; picking an item only asks the worker for the change.
fn submenu(choices: Choices) -> MenuItem<BeastTray> {
    let (labels, changes): (Vec<String>, Vec<Change>) = choices.options.into_iter().unzip();
    let enabled = choices.enabled;
    SubMenu {
        label: choices.label.to_owned(),
        enabled,
        submenu: vec![RadioGroup {
            // Out of range: nothing checked.
            selected: choices.checked.unwrap_or(usize::MAX),
            select: Box::new(move |tray: &mut BeastTray, i: usize| {
                if let Some(&change) = changes.get(i) {
                    tray.ask(change);
                }
            }),
            options: labels
                .into_iter()
                .map(|label| RadioItem {
                    label,
                    enabled,
                    ..Default::default()
                })
                .collect(),
        }
        .into()],
        ..Default::default()
    }
    .into()
}

/// The language submenu: "Auto", "English", "Français", with `choice`
/// checked. Always enabled.
fn language_submenu(choice: LangChoice, lang: Lang) -> MenuItem<BeastTray> {
    SubMenu {
        label: LANGUAGE_MENU.to_owned(),
        icon_name: "preferences-desktop-locale".to_owned(),
        submenu: vec![RadioGroup {
            selected: LangChoice::ALL
                .iter()
                .position(|&c| c == choice)
                .unwrap_or(usize::MAX),
            select: Box::new(|tray: &mut BeastTray, i: usize| {
                if let Some(&choice) = LangChoice::ALL.get(i) {
                    tray.set_lang(choice);
                }
            }),
            options: LangChoice::ALL
                .iter()
                .map(|c| RadioItem {
                    label: c.label(lang).to_owned(),
                    ..Default::default()
                })
                .collect(),
        }
        .into()],
        ..Default::default()
    }
    .into()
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
    ///
    /// The texts are in `lang`; `lang_choice` is the setting read from
    /// `config_path`, where a language picked in the menu is saved.
    pub fn spawn(
        state: TrayState,
        quit: Sender<()>,
        lang: SharedLang,
        lang_choice: LangChoice,
        config_path: Option<PathBuf>,
    ) -> Result<Self, ksni::Error> {
        let mut tray = BeastTray::new(state, quit, lang);
        tray.lang_choice = lang_choice;
        tray.config_path = config_path;
        let handle = tray.assume_sni_available(true).spawn()?;
        Ok(TrayHandle { handle })
    }

    /// Pushes a new state to the tray. Returns `false` if the tray service
    /// has stopped.
    pub fn set_state(&self, state: TrayState) -> bool {
        self.handle
            .update(|tray: &mut BeastTray| tray.set_state(state))
            .is_some()
    }

    /// Makes a left click on the icon ask `remote` for a reading, and the
    /// menu ask it for changes. Returns `false` if the tray service has
    /// stopped.
    pub fn set_remote(&self, remote: Remote) -> bool {
        self.handle
            .update(|tray: &mut BeastTray| tray.remote = Some(remote))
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
    use crate::i18n::Lang::{En, Fr};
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
            blocked: None,
        }
    }

    #[test]
    fn summaries_in_french() {
        assert_eq!(present(Some(78), false, false).summary(Fr), "78 %");
        assert_eq!(
            present(Some(42), true, false).summary(Fr),
            "42 % — en charge"
        );
        assert_eq!(
            present(Some(42), false, true).summary(Fr),
            "en veille (dernier niveau 42 %)"
        );
        assert_eq!(
            present(None, false, true).summary(Fr),
            "en veille (niveau inconnu)"
        );
        assert_eq!(TrayState::UNKNOWN.summary(Fr), "niveau inconnu");
        assert_eq!(
            present(None, true, false).summary(Fr),
            "niveau inconnu — en charge"
        );
        assert_eq!(
            TrayState {
                device: IconState::Disconnected,
                settings: None,
                blocked: None,
            }
            .summary(Fr),
            "souris non détectée"
        );
        assert_eq!(present(Some(150), false, false).summary(Fr), "100 %");
    }

    #[test]
    fn summaries_in_english() {
        assert_eq!(present(Some(78), false, false).summary(En), "78%");
        assert_eq!(present(Some(42), true, false).summary(En), "42% — charging");
        assert_eq!(
            present(Some(42), false, true).summary(En),
            "asleep (last level 42%)"
        );
        assert_eq!(
            present(None, true, true).summary(En),
            "asleep (level unknown) — charging"
        );
        assert_eq!(TrayState::UNKNOWN.summary(En), "level unknown");
        assert_eq!(
            TrayState {
                device: IconState::Disconnected,
                settings: None,
                blocked: None,
            }
            .summary(En),
            "mouse not detected"
        );
    }

    #[test]
    fn status_line_has_device_name() {
        assert_eq!(
            present(Some(78), false, false).status_line(Fr),
            "Beast Max — 78 %"
        );
        assert_eq!(
            present(Some(78), false, false).status_line(En),
            "Beast Max — 78%"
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
            blocked: None,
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
        let mut tray = BeastTray::new(TrayState::UNKNOWN, tx, SharedLang::new(Fr));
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
        let mut tray = BeastTray::new(TrayState::UNKNOWN, tx, SharedLang::new(Fr));
        const { assert!(!BeastTray::MENU_ON_ACTIVATE) };
        // No worker yet (or demo mode): nothing to do.
        tray.activate(0, 0);
        let (remote_tx, remote_rx) = mpsc::channel();
        tray.remote = Some(Remote::new(remote_tx));
        tray.activate(0, 0);
        assert!(matches!(remote_rx.try_recv(), Ok(Command::Refresh(_))));
        assert!(remote_rx.try_recv().is_err());
    }

    /// Awake at 78 %, on the receiver, with `settings`.
    fn with(settings: MouseSettings) -> TrayState {
        TrayState {
            settings: Some(settings),
            ..present(Some(78), false, false)
        }
    }

    fn settings() -> MouseSettings {
        MouseSettings {
            profile: 1,
            profile_names: [String::new(), "Jeu".to_owned(), " ".to_owned()],
            dpi_stages: vec![(400, 400), (800, 600), (1600, 1600)],
            dpi_active: 1,
            polling_hz: 1000,
            high_polling: true,
            stale: false,
        }
    }

    fn labels(choices: &Choices) -> Vec<&str> {
        choices.options.iter().map(|(l, _)| l.as_str()).collect()
    }

    #[test]
    fn menu_choices_follow_the_settings() {
        let [dpi, profile, polling] = with(settings()).menu_choices(Fr);
        assert_eq!(dpi.label, "DPI");
        assert!(dpi.enabled);
        assert_eq!(labels(&dpi), ["400", "800×600", "1600"]);
        assert_eq!(dpi.checked, Some(1));
        assert_eq!(dpi.options[2].1, Change::DpiStage(2, (1600, 1600)));

        assert_eq!(profile.label, "Profil");
        assert!(profile.enabled);
        // No name (or blank): "Profil N", 1-based.
        assert_eq!(labels(&profile), ["Profil 1", "Jeu", "Profil 3"]);
        assert_eq!(profile.checked, Some(1));
        assert_eq!(profile.options[0].1, Change::Profile(0));

        assert_eq!(polling.label, "Polling");
        assert_eq!(
            labels(&polling),
            ["125 Hz", "250 Hz", "500 Hz", "1000 Hz", "2000 Hz", "4000 Hz", "8000 Hz"]
        );
        assert_eq!(polling.checked, Some(3));
        assert_eq!(polling.options[6].1, Change::Polling(8000));
    }

    #[test]
    fn menu_choices_in_english() {
        let [dpi, profile, polling] = with(settings()).menu_choices(En);
        assert_eq!(dpi.label, "DPI");
        assert_eq!(profile.label, "Profile");
        assert_eq!(labels(&profile), ["Profile 1", "Jeu", "Profile 3"]);
        assert_eq!(polling.label, "Polling rate");
        assert_eq!(labels(&polling)[0], "125 Hz");
    }

    #[test]
    fn high_polling_only_on_the_receiver() {
        let mut s = settings();
        s.high_polling = false;
        s.polling_hz = 500;
        let [_, _, polling] = with(s).menu_choices(Fr);
        assert_eq!(labels(&polling), ["125 Hz", "250 Hz", "500 Hz", "1000 Hz"]);
        assert_eq!(polling.checked, Some(2));
        // A rate the link does not offer: nothing checked.
        let mut s = settings();
        s.high_polling = false;
        s.polling_hz = 8000;
        assert_eq!(with(s).menu_choices(Fr)[2].checked, None);
    }

    #[test]
    fn menu_choices_greyed_when_not_controllable() {
        let greyed = |state: TrayState| state.menu_choices(Fr).iter().all(|c| !c.enabled);
        // Unknown settings: nothing to show either.
        let unknown = present(Some(78), false, false);
        assert!(greyed(unknown.clone()));
        assert!(unknown
            .menu_choices(Fr)
            .iter()
            .all(|c| c.options.is_empty()));
        // Asleep, gone, app running, lock held elsewhere.
        let mut asleep = with(settings());
        asleep.device = present(Some(78), false, true).device;
        assert!(greyed(asleep));
        let mut gone = with(settings());
        gone.device = IconState::Disconnected;
        assert!(greyed(gone));
        for blocked in [Blocked::App, Blocked::Lock] {
            let mut state = with(settings());
            state.blocked = Some(blocked);
            assert!(greyed(state));
        }
        // Stale (profile change being read): DPI and polling only.
        let mut s = settings();
        s.stale = true;
        let [dpi, profile, polling] = with(s).menu_choices(Fr);
        assert!(!dpi.enabled && !polling.enabled);
        assert!(profile.enabled);
    }

    #[test]
    fn menu_layout() {
        let (tx, rx) = mpsc::channel();
        let mut tray = BeastTray::new(with(settings()), tx, SharedLang::new(Fr));
        // No `wlmouse-app` in `PATH`: no configurator entry.
        tray.path = OsString::new();
        let menu = tray.menu();
        assert_eq!(menu.len(), 8);
        match &menu[0] {
            MenuItem::Standard(item) => {
                assert_eq!(item.label, "Beast Max — 78 %");
                assert!(!item.enabled);
            }
            other => panic!("unexpected first item: {other:?}"),
        }
        assert!(matches!(menu[1], MenuItem::Separator));
        let submenus: Vec<&str> = menu[2..5]
            .iter()
            .map(|item| match item {
                MenuItem::SubMenu(sub) => sub.label.as_str(),
                other => panic!("not a submenu: {other:?}"),
            })
            .collect();
        assert_eq!(submenus, ["DPI", "Profil", "Polling"]);
        assert!(matches!(&menu[5], MenuItem::SubMenu(sub) if sub.label == LANGUAGE_MENU));
        assert!(matches!(menu[6], MenuItem::Separator));
        match &menu[7] {
            MenuItem::Standard(item) => {
                assert_eq!(item.label, "Quitter");
                (item.activate)(&mut tray);
            }
            other => panic!("unexpected last item: {other:?}"),
        }
        assert!(rx.try_recv().is_ok());
    }

    /// The radio group of submenu `index` of `tray`'s menu.
    fn pick(tray: &mut BeastTray, index: usize, option: usize) {
        let menu = tray.menu();
        let MenuItem::SubMenu(sub) = &menu[index] else {
            panic!("not a submenu");
        };
        let MenuItem::RadioGroup(group) = &sub.submenu[0] else {
            panic!("not a radio group");
        };
        (group.select)(tray, option);
    }

    #[test]
    fn picking_asks_the_worker_and_keeps_the_check() {
        use crate::device_worker::Command;
        let (tx, _quit) = mpsc::channel();
        let state = with(settings());
        let mut tray = BeastTray::new(state.clone(), tx, SharedLang::new(Fr));
        // Demo mode: nothing to ask.
        pick(&mut tray, 2, 0);
        let (remote_tx, remote_rx) = mpsc::channel();
        tray.remote = Some(Remote::new(remote_tx));
        pick(&mut tray, 2, 0);
        pick(&mut tray, 3, 2);
        pick(&mut tray, 4, 6);
        let sent: Vec<Command> = remote_rx.try_iter().collect();
        assert_eq!(
            sent,
            [
                Command::Apply(Change::DpiStage(0, (400, 400))),
                Command::Apply(Change::Profile(2)),
                Command::Apply(Change::Polling(8000)),
            ]
        );
        // Not optimistic: the state (and so the checks) did not move.
        assert_eq!(tray.state, state);
        let MenuItem::SubMenu(sub) = &tray.menu()[2] else {
            panic!("not a submenu");
        };
        let MenuItem::RadioGroup(group) = &sub.submenu[0] else {
            panic!("not a radio group");
        };
        assert_eq!(group.selected, 1);
    }

    #[test]
    fn configurator_entry_when_the_app_is_in_path() {
        use crate::device_worker::{Command, APP_PROCESS};
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "wlmouse-tray-menu-configurator-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ran = dir.join("ran");
        let app = dir.join(APP_PROCESS);
        std::fs::write(&app, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, _quit) = mpsc::channel();
        let mut tray = BeastTray::new(with(settings()), tx, SharedLang::new(Fr));
        tray.path = dir.clone().into_os_string();
        // Started directly whatever runs the tests (no real systemd-run).
        tray.under_systemd = false;
        let (remote_tx, remote_rx) = mpsc::channel();
        tray.remote = Some(Remote::new(remote_tx));
        let menu = tray.menu();
        assert_eq!(menu.len(), 9);
        // After the submenus, before the language, the separator and "Quit".
        let MenuItem::Standard(item) = &menu[5] else {
            panic!("unexpected item: {:?}", menu[5]);
        };
        assert_eq!(item.label, "Ouvrir le configurateur");
        assert!(matches!(&menu[6], MenuItem::SubMenu(sub) if sub.label == LANGUAGE_MENU));
        assert!(matches!(menu[7], MenuItem::Separator));
        (item.activate)(&mut tray);
        let t0 = std::time::Instant::now();
        while !ran.exists() {
            assert!(t0.elapsed().as_secs() < 5, "configurator never ran");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // The worker is asked to look (and grey the menu), from the waiting
        // thread once the app has shown up or exited.
        assert!(matches!(
            remote_rx.recv_timeout(std::time::Duration::from_secs(5)),
            Ok(Command::Refresh(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Labels of the language submenu of `tray`'s menu, and the checked
    /// index.
    fn language_items(tray: &BeastTray) -> (Vec<String>, usize) {
        let menu = tray.menu();
        let sub = menu
            .iter()
            .find_map(|item| match item {
                MenuItem::SubMenu(sub) if sub.label == LANGUAGE_MENU => Some(sub),
                _ => None,
            })
            .expect("no language submenu");
        let MenuItem::RadioGroup(group) = &sub.submenu[0] else {
            panic!("not a radio group");
        };
        let labels = group.options.iter().map(|o| o.label.clone()).collect();
        (labels, group.selected)
    }

    #[test]
    fn language_submenu_lists_the_choices() {
        let (tx, _quit) = mpsc::channel();
        let mut tray = BeastTray::new(TrayState::UNKNOWN, tx, SharedLang::new(Fr));
        assert_eq!(
            language_items(&tray),
            (
                vec!["Auto (système)".into(), "English".into(), "Français".into()],
                0
            )
        );
        tray.lang.set(En);
        tray.lang_choice = LangChoice::Fr;
        assert_eq!(
            language_items(&tray),
            (
                vec!["Auto (system)".into(), "English".into(), "Français".into()],
                2
            )
        );
    }

    #[test]
    fn picking_a_language_switches_and_saves() {
        let dir =
            std::env::temp_dir().join(format!("wlmouse-tray-menu-language-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("wlmouse-tray").join("config");
        let (tx, _quit) = mpsc::channel();
        let shared = SharedLang::new(Fr);
        let mut tray = BeastTray::new(with(settings()), tx, shared.clone());
        tray.config_path = Some(file.clone());
        tray.path = OsString::new();
        let quit_label = |tray: &BeastTray| match tray.menu().last() {
            Some(MenuItem::Standard(item)) => item.label.clone(),
            other => panic!("unexpected last item: {other:?}"),
        };
        assert_eq!(quit_label(&tray), "Quitter");

        let lang_index = tray.menu().len() - 3;
        pick(&mut tray, lang_index, 1);
        assert_eq!(tray.lang_choice, LangChoice::En);
        // Shared with the notifications, rendered at once.
        assert_eq!(shared.get(), En);
        assert_eq!(quit_label(&tray), "Quit");
        assert_eq!(tray.tool_tip().title, "Beast Max — 78%");
        assert_eq!(language_items(&tray).1, 1);
        let MenuItem::SubMenu(profile) = &tray.menu()[3] else {
            panic!("not a submenu");
        };
        assert_eq!(profile.label, "Profile");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "lang=en\n");

        pick(&mut tray, lang_index, 2);
        assert_eq!(shared.get(), Fr);
        assert_eq!(tray.tool_tip().title, "Beast Max — 78 %");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "lang=fr\n");

        // Auto: whatever the environment says.
        pick(&mut tray, lang_index, 0);
        assert_eq!(tray.lang_choice, LangChoice::Auto);
        assert_eq!(shared.get(), Lang::from_env());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "lang=auto\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
