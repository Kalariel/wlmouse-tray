//! The mouse settings the tray menu will show and change: active profile and
//! profile names, DPI stages of the active profile, polling rate.
//!
//! [`read`] gets them through `wlmouse-core` on an already open [`Device`],
//! inside the device worker's guarded command (lock held, `wlmouse-app` not
//! running, `min_gap` respected). [`Change`] writes one of them the same way,
//! as picked in the tray menu: the active DPI stage, the active profile or
//! the polling rate. The DPI table itself is never written (`gravar_dpi`
//! rewrites the whole table).

use wlmouse_core::device::{Device, Res};
use wlmouse_core::model::{polling_cod, polling_hz, PERFIS};
use wlmouse_core::ops::Chave;
use wlmouse_core::transport::Ligacao;

/// What the tray knows of the mouse settings, as last read (or notified).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MouseSettings {
    /// Active profile, 0-based (`0..PERFIS`; the mouse numbers them 1..=3).
    pub profile: usize,
    /// Name of each profile, empty when it has none (the factory names are
    /// UTF-16, which `wlmouse-core` reports as empty, like the official
    /// site does).
    pub profile_names: [String; PERFIS],
    /// DPI stages of the active profile, as (X, Y).
    pub dpi_stages: Vec<(u16, u16)>,
    /// Active stage, 0-based index into `dpi_stages`.
    pub dpi_active: usize,
    /// Polling rate of the active profile, in Hz.
    pub polling_hz: u16,
    /// Whether the link offers rates above 1000 Hz: only through the 4K/8K
    /// receiver, as `wlmouse-app` decides it (by link type, no command).
    pub high_polling: bool,
    /// The mouse notified a profile change that is not read yet: `profile`
    /// is the new one, but `dpi_stages`, `dpi_active` and `polling_hz` are
    /// still those of the previous profile. Never set by [`read`].
    pub stale: bool,
}

/// Polling rates offered on every link, in Hz.
pub const POLLING_RATES: [u16; 4] = [125, 250, 500, 1000];

/// Rates offered on top of [`POLLING_RATES`] through the receiver. The 4K
/// and 8K receivers share a USB ID: all are offered, the mouse refuses what
/// its receiver does not support.
pub const HIGH_POLLING_RATES: [u16; 3] = [2000, 4000, 8000];

/// How much [`read`] re-reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Active profile, its DPI stages and polling rate (4 exchanges). The
    /// profile names are kept from the previous reading, if any.
    Active,
    /// Same, plus the three profile names (3 more exchanges).
    All,
}

/// Number of feature-report exchanges [`read`] makes when everything
/// answers: active profile 1, DPI table 1 + active stage 1, polling 1, plus
/// one per profile name when they are read.
#[cfg(test)]
pub const fn exchanges(names: bool) -> usize {
    4 + if names { PERFIS } else { 0 }
}

/// Reads the settings on `device` (opened on `link`). The profile names come
/// from `names` when given, otherwise they are read too.
pub fn read(
    device: &mut Device,
    link: Ligacao,
    names: Option<&[String; PERFIS]>,
) -> Res<MouseSettings> {
    let profile = device.perfil_ativo()?;
    let (dpi_stages, dpi_active) = device.ler_dpi(profile)?;
    let polling = polling_hz(device.ler_chave(profile, Chave::Polling)?);
    let profile_names = match names {
        Some(names) => names.clone(),
        None => {
            let mut names: [String; PERFIS] = Default::default();
            for (p, name) in names.iter_mut().enumerate() {
                *name = device.nome_perfil(p)?;
            }
            names
        }
    };
    Ok(MouseSettings {
        profile,
        profile_names,
        dpi_stages,
        dpi_active,
        polling_hz: polling,
        high_polling: link == Ligacao::Receptor8k,
        stale: false,
    })
}

/// One setting to change, as picked in the tray menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Active DPI stage of the active profile: 0-based index into
    /// [`MouseSettings::dpi_stages`], and its (X, Y) when it was picked. A
    /// table changed meanwhile (another program) no longer fits.
    DpiStage(usize, (u16, u16)),
    /// Active profile, 0-based.
    Profile(usize),
    /// Polling rate of the active profile, in Hz.
    Polling(u16),
}

impl Change {
    /// Whether `self` and `other` change the same setting: a newer change
    /// replaces a pending one of the same kind.
    pub fn same_kind(&self, other: &Change) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    /// Whether `self` can be applied to `settings`: a stage of the known
    /// table with the value it was picked with, an existing profile, a rate
    /// offered on this link, and not a DPI stage or rate while the table
    /// belongs to another profile.
    pub fn fits(&self, settings: &MouseSettings) -> bool {
        match *self {
            Change::DpiStage(i, dpi) => !settings.stale && settings.dpi_stages.get(i) == Some(&dpi),
            Change::Profile(p) => p < PERFIS,
            Change::Polling(hz) => !settings.stale && settings.polling_rates().contains(&hz),
        }
    }

    /// Whether `settings` already say what `self` would set.
    pub fn is_set(&self, settings: &MouseSettings) -> bool {
        match *self {
            Change::DpiStage(i, _) => !settings.stale && settings.dpi_active == i,
            Change::Profile(p) => settings.profile == p,
            Change::Polling(hz) => !settings.stale && settings.polling_hz == hz,
        }
    }

    /// Sends `self` to the mouse, on the active profile of `settings`.
    /// `Ok` once the mouse acknowledged it; a refusal or a busy status is
    /// an error (`wlmouse-core` checks the status of the answer).
    pub fn write(&self, device: &mut Device, settings: &MouseSettings) -> Res<()> {
        let p = settings.profile;
        match *self {
            Change::DpiStage(i, _) => {
                // 1-based on the wire, 1..=ESTAGIOS_MAX: `fits` bounds it.
                let stage = u8::try_from(i + 1).unwrap_or(u8::MAX);
                device.gravar_chave(p, Chave::DpiAtivo, stage)
            }
            Change::Profile(p) => device.ativar_perfil(p),
            Change::Polling(hz) => {
                let code = polling_cod(hz).ok_or_else(|| {
                    wlmouse_core::device::Erro::Conferencia(format!("{hz} Hz inconnu"))
                })?;
                device.gravar_chave(p, Chave::Polling, code)
            }
        }
    }

    /// `settings` once the mouse acknowledged a DPI stage or polling rate.
    /// A profile change needs a reading instead: its stages and rate are
    /// not known from the acknowledgement.
    pub fn acked(&self, settings: &MouseSettings) -> MouseSettings {
        let mut next = settings.clone();
        match *self {
            Change::DpiStage(i, _) => next.dpi_active = i,
            Change::Polling(hz) => next.polling_hz = hz,
            Change::Profile(p) => {
                next.profile = p;
                next.stale = true;
            }
        }
        next
    }

    /// French description, for the log ("palier DPI 3", "profil 2",
    /// "polling 1000 Hz").
    pub fn describe(&self) -> String {
        match *self {
            Change::DpiStage(i, _) => format!("palier DPI {}", i + 1),
            Change::Profile(p) => format!("profil {}", p + 1),
            Change::Polling(hz) => format!("polling {hz} Hz"),
        }
    }
}

impl MouseSettings {
    /// Folds in a DPI stage notified by the mouse (1-based, as sent), with
    /// its (X, Y) when the notification carries them. Returns `false` when
    /// it does not match the known table (another stage count or value, or
    /// a table of the previous profile): the settings must be read again.
    pub fn set_dpi_stage(&mut self, stage: u8, dpi: Option<(u16, u16)>) -> bool {
        let Some(index) = usize::from(stage).checked_sub(1) else {
            return false;
        };
        let Some(&known) = self.dpi_stages.get(index) else {
            return false;
        };
        if self.stale || dpi.is_some_and(|dpi| dpi != known) {
            return false;
        }
        self.dpi_active = index;
        true
    }

    /// Polling rates the menu offers on this link, in Hz.
    pub fn polling_rates(&self) -> Vec<u16> {
        let mut rates = POLLING_RATES.to_vec();
        if self.high_polling {
            rates.extend(HIGH_POLLING_RATES);
        }
        rates
    }

    /// One-line summary for the debug log.
    pub fn describe(&self) -> String {
        let stages: Vec<String> = self
            .dpi_stages
            .iter()
            .enumerate()
            .map(|(i, &(x, y))| {
                let mark = if i == self.dpi_active { "*" } else { "" };
                if x == y {
                    format!("{mark}{x}")
                } else {
                    format!("{mark}{x}×{y}")
                }
            })
            .collect();
        format!(
            "profil {} {:?}, DPI [{}], {} Hz{}",
            self.profile + 1,
            self.profile_names,
            stages.join(" "),
            self.polling_hz,
            if self.high_polling {
                " (jusqu'à 8000)"
            } else {
                ""
            }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_worker::{Connector, SimulatedMouse};
    use wlmouse_core::simulado::MouseSimulado;

    fn device(sim: &SimulatedMouse) -> Device {
        let mut sim = sim.clone();
        let found = sim.find().expect("plugged");
        sim.open(&found).unwrap()
    }

    fn sent(mouse: &MouseSimulado) -> usize {
        mouse.st.lock().unwrap().recebidos.len()
    }

    #[test]
    fn reads_the_simulated_defaults() {
        let sim = SimulatedMouse::new();
        let mut d = device(&sim);
        let s = read(&mut d, Ligacao::Receptor8k, None).unwrap();
        assert_eq!(
            s,
            MouseSettings {
                profile: 0,
                profile_names: Default::default(),
                dpi_stages: [400, 800, 1600, 3200, 6400].map(|v| (v, v)).to_vec(),
                dpi_active: 2,
                polling_hz: 1000,
                high_polling: true,
                stale: false,
            }
        );
        assert_eq!(sent(&sim.mouse), exchanges(true));
    }

    #[test]
    fn known_names_are_not_read_again() {
        let sim = SimulatedMouse::new();
        let mut d = device(&sim);
        let names = ["A".to_owned(), String::new(), "C".to_owned()];
        let s = read(&mut d, Ligacao::Cabo, Some(&names)).unwrap();
        assert_eq!(s.profile_names, names);
        assert_eq!(sent(&sim.mouse), exchanges(false));
        // Through the cable: up to 1000 Hz.
        assert!(!s.high_polling);
    }

    #[test]
    fn dpi_stage_events_stay_in_the_table() {
        let mut s = MouseSettings {
            dpi_stages: vec![(400, 400), (800, 600)],
            ..Default::default()
        };
        assert!(s.set_dpi_stage(2, None));
        assert_eq!(s.dpi_active, 1);
        assert!(!s.set_dpi_stage(0, None));
        assert!(!s.set_dpi_stage(3, None));
        assert_eq!(s.dpi_active, 1);
        // With its value: it must match the table.
        assert!(s.set_dpi_stage(1, Some((400, 400))));
        assert_eq!(s.dpi_active, 0);
        assert!(!s.set_dpi_stage(2, Some((800, 800))));
        assert!(s.set_dpi_stage(2, Some((800, 600))));
        // The table of another profile: nothing matches.
        s.stale = true;
        assert!(!s.set_dpi_stage(1, None));
        s.stale = false;
        assert_eq!(
            s.describe(),
            "profil 1 [\"\", \"\", \"\"], DPI [400 *800×600], 0 Hz"
        );
    }

    #[test]
    fn changes_fit_the_settings() {
        let mut s = MouseSettings {
            dpi_stages: vec![(400, 400), (800, 800)],
            dpi_active: 1,
            polling_hz: 1000,
            ..Default::default()
        };
        assert!(Change::DpiStage(0, (400, 400)).fits(&s));
        assert!(!Change::DpiStage(2, (400, 400)).fits(&s));
        // The table changed since the menu showed it: dropped.
        assert!(!Change::DpiStage(0, (800, 800)).fits(&s));
        assert!(Change::DpiStage(1, (800, 800)).is_set(&s));
        assert!(Change::Profile(2).fits(&s));
        assert!(!Change::Profile(PERFIS).fits(&s));
        assert!(Change::Profile(0).is_set(&s));
        // Above 1000 Hz only through the receiver.
        assert!(Change::Polling(500).fits(&s));
        assert!(!Change::Polling(8000).fits(&s));
        assert!(!Change::Polling(300).fits(&s));
        s.high_polling = true;
        assert!(Change::Polling(8000).fits(&s));
        assert_eq!(s.polling_rates(), [125, 250, 500, 1000, 2000, 4000, 8000]);
        // Stale table: only a profile change goes.
        s.stale = true;
        assert!(!Change::DpiStage(0, (400, 400)).fits(&s));
        assert!(!Change::Polling(500).fits(&s));
        assert!(!Change::Polling(1000).is_set(&s));
        assert!(Change::Profile(1).fits(&s));
        assert!(Change::DpiStage(0, (400, 400)).same_kind(&Change::DpiStage(1, (800, 800))));
        assert!(!Change::DpiStage(0, (400, 400)).same_kind(&Change::Profile(0)));
    }

    #[test]
    fn writes_go_to_the_active_profile() {
        let sim = SimulatedMouse::new();
        let mut d = device(&sim);
        let mut s = read(&mut d, Ligacao::Receptor8k, None).unwrap();
        s.profile = 1;
        Change::DpiStage(4, (6400, 6400)).write(&mut d, &s).unwrap();
        Change::Polling(8000).write(&mut d, &s).unwrap();
        assert_eq!(d.ler_chave(1, Chave::DpiAtivo).unwrap(), 5);
        assert_eq!(d.ler_chave(1, Chave::Polling).unwrap(), 0x80);
        // Profile 1 untouched.
        assert_eq!(d.ler_chave(0, Chave::DpiAtivo).unwrap(), 3);
        Change::Profile(2).write(&mut d, &s).unwrap();
        assert_eq!(d.perfil_ativo().unwrap(), 2);
        let acked = Change::Polling(8000).acked(&s);
        assert_eq!(acked.polling_hz, 8000);
        assert_eq!(Change::DpiStage(4, (6400, 6400)).acked(&s).dpi_active, 4);
        let switched = Change::Profile(2).acked(&s);
        assert_eq!((switched.profile, switched.stale), (2, true));
    }
}
