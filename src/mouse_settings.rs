//! The mouse settings the tray menu will show and change: active profile and
//! profile names, DPI stages of the active profile, polling rate.
//!
//! [`read`] gets them through `wlmouse-core` on an already open [`Device`],
//! inside the device worker's guarded command (lock held, `wlmouse-app` not
//! running, `min_gap` respected). Reads only: the DPI table is never written
//! from here (`gravar_dpi` rewrites the whole table).

use wlmouse_core::device::{Device, Res};
use wlmouse_core::model::{polling_hz, PERFIS};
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
}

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
    })
}

impl MouseSettings {
    /// Folds in a DPI stage notified by the mouse (1-based, as sent).
    /// Returns `false` when the stage is not in the known table: the
    /// settings must be read again.
    pub fn set_dpi_stage(&mut self, stage: u8) -> bool {
        let Some(index) = usize::from(stage).checked_sub(1) else {
            return false;
        };
        if index >= self.dpi_stages.len() {
            return false;
        }
        self.dpi_active = index;
        true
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
        assert!(s.set_dpi_stage(2));
        assert_eq!(s.dpi_active, 1);
        assert!(!s.set_dpi_stage(0));
        assert!(!s.set_dpi_stage(3));
        assert_eq!(s.dpi_active, 1);
        assert_eq!(
            s.describe(),
            "profil 1 [\"\", \"\", \"\"], DPI [400 *800×600], 0 Hz"
        );
    }
}
