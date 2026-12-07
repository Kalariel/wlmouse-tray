//! User-facing texts (tray menu, tooltip, notifications, `--help`), in
//! English or French.
//!
//! The language is resolved once at startup from the locale environment
//! ([`Lang::from_env`]) and passed down. Every text is a method of [`Lang`]
//! matching on both languages, so a missing translation does not compile.
//! Journal messages (stderr) are not translated.
//!
//! The user may also pick the language in the tray menu ([`LangChoice`],
//! saved by [`crate::config`]); the running language is then shared with
//! the notification thread through a [`SharedLang`].

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use crate::tray::DEVICE_NAME;

/// Title of the language submenu, in both languages so that it can be
/// found whatever the current one.
pub const LANGUAGE_MENU: &str = "Language / Langue";

/// The language setting: follow the system, or a fixed language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LangChoice {
    /// Resolved from the locale environment ([`Lang::from_env`]).
    #[default]
    Auto,
    En,
    Fr,
}

impl LangChoice {
    /// Every choice, in menu order.
    pub const ALL: [LangChoice; 3] = [LangChoice::Auto, LangChoice::En, LangChoice::Fr];

    /// The language to use; `env` is only called for [`LangChoice::Auto`].
    pub fn resolve(self, env: impl FnOnce() -> Lang) -> Lang {
        match self {
            LangChoice::Auto => env(),
            LangChoice::En => Lang::En,
            LangChoice::Fr => Lang::Fr,
        }
    }

    /// Value in the config file.
    pub fn as_str(self) -> &'static str {
        match self {
            LangChoice::Auto => "auto",
            LangChoice::En => "en",
            LangChoice::Fr => "fr",
        }
    }

    /// Parses a config file value (case-insensitive).
    pub fn parse(value: &str) -> Option<LangChoice> {
        LangChoice::ALL
            .into_iter()
            .find(|c| value.eq_ignore_ascii_case(c.as_str()))
    }

    /// Menu label, shown in `current`: "Auto" is translated, each language
    /// is named in itself.
    pub fn label(self, current: Lang) -> &'static str {
        match (self, current) {
            (LangChoice::Auto, Lang::En) => "Auto (system)",
            (LangChoice::Auto, Lang::Fr) => "Auto (système)",
            (LangChoice::En, _) => "English",
            (LangChoice::Fr, _) => "Français",
        }
    }
}

/// The running language, shared between the tray and the notification
/// thread. Clones share the same value.
#[derive(Clone, Debug, Default)]
pub struct SharedLang(Arc<AtomicU8>);

impl SharedLang {
    pub fn new(lang: Lang) -> Self {
        let shared = SharedLang::default();
        shared.set(lang);
        shared
    }

    pub fn get(&self) -> Lang {
        match self.0.load(Ordering::Relaxed) {
            1 => Lang::Fr,
            _ => Lang::En,
        }
    }

    pub fn set(&self, lang: Lang) {
        let raw = match lang {
            Lang::En => 0,
            Lang::Fr => 1,
        };
        self.0.store(raw, Ordering::Relaxed);
    }
}

/// Language of the interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    /// Default, and for any locale other than French.
    #[default]
    En,
    Fr,
}

impl Lang {
    /// The language of the process environment, see [`Lang::resolve`].
    pub fn from_env() -> Lang {
        Lang::resolve(|name| std::env::var(name).ok())
    }

    /// The language given the locale variables returned by `get`.
    ///
    /// The locale is the first non-empty of `LC_ALL`, `LC_MESSAGES` and
    /// `LANG` (POSIX precedence). As with gettext, when the locale is set
    /// and is not `C`/`POSIX`, the first entry of a non-empty `LANGUAGE`
    /// takes precedence over it; `LC_ALL=C` thus still forces English.
    /// French when the chosen value names French (`fr`, `fr_FR.UTF-8`,
    /// `fr_CA`…), English otherwise.
    pub fn resolve(get: impl Fn(&str) -> Option<String>) -> Lang {
        let non_empty = |name: &str| get(name).filter(|v| !v.is_empty());
        let Some(locale) = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .find_map(non_empty)
        else {
            return Lang::En;
        };
        if is_c_locale(&locale) {
            return Lang::En;
        }
        let chosen = non_empty("LANGUAGE")
            .and_then(|list| list.split(':').find(|e| !e.is_empty()).map(str::to_owned))
            .unwrap_or(locale);
        if names_french(&chosen) {
            Lang::Fr
        } else {
            Lang::En
        }
    }

    /// A battery percentage: "42%" in English, "42 %" in French.
    pub fn percent(self, level: u8) -> String {
        match self {
            Lang::En => format!("{level}%"),
            Lang::Fr => format!("{level} %"),
        }
    }

    pub fn not_detected(self) -> &'static str {
        match self {
            Lang::En => "mouse not detected",
            Lang::Fr => "souris non détectée",
        }
    }

    pub fn unknown_level(self) -> &'static str {
        match self {
            Lang::En => "level unknown",
            Lang::Fr => "niveau inconnu",
        }
    }

    /// Asleep, with the last known level (a [`percent`](Self::percent)).
    pub fn asleep_last(self, percent: &str) -> String {
        match self {
            Lang::En => format!("asleep (last level {percent})"),
            Lang::Fr => format!("en veille (dernier niveau {percent})"),
        }
    }

    pub fn asleep_unknown(self) -> &'static str {
        match self {
            Lang::En => "asleep (level unknown)",
            Lang::Fr => "en veille (niveau inconnu)",
        }
    }

    /// Appended to the status while charging.
    pub fn charging_suffix(self) -> &'static str {
        match self {
            Lang::En => " — charging",
            Lang::Fr => " — en charge",
        }
    }

    pub fn menu_dpi(self) -> &'static str {
        match self {
            Lang::En | Lang::Fr => "DPI",
        }
    }

    pub fn menu_profile(self) -> &'static str {
        match self {
            Lang::En => "Profile",
            Lang::Fr => "Profil",
        }
    }

    pub fn menu_polling(self) -> &'static str {
        match self {
            Lang::En => "Polling rate",
            Lang::Fr => "Polling",
        }
    }

    /// Label of an unnamed profile, `n` 1-based.
    pub fn profile_n(self, n: usize) -> String {
        match self {
            Lang::En => format!("Profile {n}"),
            Lang::Fr => format!("Profil {n}"),
        }
    }

    pub fn open_configurator(self) -> &'static str {
        match self {
            Lang::En => "Open configurator",
            Lang::Fr => "Ouvrir le configurateur",
        }
    }

    pub fn quit(self) -> &'static str {
        match self {
            Lang::En => "Quit",
            Lang::Fr => "Quitter",
        }
    }

    /// Title of a battery notification.
    pub fn battery_summary(self, level: u8) -> String {
        let pct = self.percent(level);
        match self {
            Lang::En => format!("{DEVICE_NAME} mouse: {pct}"),
            Lang::Fr => format!("Souris {DEVICE_NAME} : {pct}"),
        }
    }

    /// Body of the low-battery notification.
    pub fn low_body(self) -> &'static str {
        match self {
            Lang::En => "Remember to plug it in.",
            Lang::Fr => "Pense à la brancher.",
        }
    }

    /// Body of the critical-battery notification.
    pub fn critical_body(self) -> &'static str {
        match self {
            Lang::En => "Battery almost empty: plug it in now.",
            Lang::Fr => "Batterie presque vide : branche-la maintenant.",
        }
    }

    /// `--help` text.
    pub fn usage(self) -> &'static str {
        match self {
            Lang::En => USAGE_EN,
            Lang::Fr => USAGE_FR,
        }
    }

    /// Command-line error for an unknown argument, followed by the usage.
    pub fn unknown_argument(self, arg: &str) -> String {
        match self {
            Lang::En => format!("wlmouse-tray: unknown argument \"{arg}\"\n\n{USAGE_EN}"),
            Lang::Fr => format!("wlmouse-tray : argument inconnu « {arg} »\n\n{USAGE_FR}"),
        }
    }

    /// Command-line error for conflicting modes, followed by the usage.
    pub fn exclusive_modes(self) -> String {
        match self {
            Lang::En => format!(
                "wlmouse-tray: --demo, --simulado and --hidraw are mutually exclusive\n\n{USAGE_EN}"
            ),
            Lang::Fr => {
                format!("wlmouse-tray : --demo, --simulado et --hidraw s'excluent\n\n{USAGE_FR}")
            }
        }
    }
}

/// `C`, `POSIX`, or a variant such as `C.UTF-8`.
fn is_c_locale(value: &str) -> bool {
    let base = value.split(['.', '@']).next().unwrap_or(value);
    base == "C" || base == "POSIX"
}

/// `fr`, alone or followed by a territory, codeset or modifier.
fn names_french(value: &str) -> bool {
    value
        .strip_prefix("fr")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['_', '-', '.', '@']))
}

const USAGE_EN: &str = "\
Usage: wlmouse-tray [--demo | --simulado]

With no option, follows the real mouse: listens to its notifications and
queries it at startup, on wake-up, then after 5 min without news. A left
click on the icon queries it as soon as possible; a right click opens the
menu (DPI, profile, polling rate). No command is sent while wlmouse-app is
running or while the lock $XDG_RUNTIME_DIR/wlmouse.lock is held by another
program.

  --demo         cycles through fake states every 2 s
  --simulado     reads a simulated mouse whose state changes every 2 s
  --hidraw       former name of the default mode (accepted, no effect)
  -h, --help     shows this help
  -V, --version  shows the version

WLMOUSE_TRAY_DEBUG=1 logs the raw notifications on stderr.";

const USAGE_FR: &str = "\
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Resolves with only the given variables set.
    fn lang(vars: &[(&str, &str)]) -> Lang {
        Lang::resolve(|name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_owned())
        })
    }

    #[test]
    fn unset_c_and_posix_are_english() {
        assert_eq!(lang(&[]), Lang::En);
        assert_eq!(lang(&[("LANG", "")]), Lang::En);
        assert_eq!(lang(&[("LANG", "C")]), Lang::En);
        assert_eq!(lang(&[("LANG", "C.UTF-8")]), Lang::En);
        assert_eq!(lang(&[("LANG", "POSIX")]), Lang::En);
    }

    #[test]
    fn french_locales() {
        for value in ["fr", "fr_FR.UTF-8", "fr_CA", "fr_BE.UTF-8@euro", "fr-CH"] {
            assert_eq!(lang(&[("LANG", value)]), Lang::Fr, "{value}");
        }
        for value in ["en_US.UTF-8", "de_DE.UTF-8", "fur_IT", "frx"] {
            assert_eq!(lang(&[("LANG", value)]), Lang::En, "{value}");
        }
    }

    #[test]
    fn posix_precedence() {
        let fr = "fr_FR.UTF-8";
        let en = "en_US.UTF-8";
        assert_eq!(
            lang(&[("LC_ALL", en), ("LC_MESSAGES", fr), ("LANG", fr)]),
            Lang::En
        );
        assert_eq!(lang(&[("LC_MESSAGES", fr), ("LANG", en)]), Lang::Fr);
        assert_eq!(lang(&[("LC_MESSAGES", en), ("LANG", fr)]), Lang::En);
        // Empty means unset: the next one counts.
        assert_eq!(
            lang(&[("LC_ALL", ""), ("LC_MESSAGES", ""), ("LANG", fr)]),
            Lang::Fr
        );
        // `LC_ALL=C` forces English whatever the rest says.
        assert_eq!(lang(&[("LC_ALL", "C"), ("LANG", fr)]), Lang::En);
    }

    #[test]
    fn language_first_entry_wins_over_a_real_locale() {
        let fr = "fr_FR.UTF-8";
        let en = "en_US.UTF-8";
        assert_eq!(lang(&[("LANGUAGE", "fr:en"), ("LANG", en)]), Lang::Fr);
        assert_eq!(lang(&[("LANGUAGE", "en_GB:fr"), ("LANG", fr)]), Lang::En);
        assert_eq!(lang(&[("LANGUAGE", ":fr"), ("LANG", en)]), Lang::Fr);
        assert_eq!(lang(&[("LANGUAGE", ""), ("LANG", fr)]), Lang::Fr);
        // Ignored with a C locale or no locale, as gettext does.
        assert_eq!(lang(&[("LANGUAGE", "fr"), ("LANG", "C")]), Lang::En);
        assert_eq!(lang(&[("LANGUAGE", "fr")]), Lang::En);
        // `LC_ALL=C` beats both `LANGUAGE` and `LANG`.
        assert_eq!(
            lang(&[
                ("LANGUAGE", "fr"),
                ("LC_ALL", "C.UTF-8"),
                ("LANG", "fr_FR.UTF-8")
            ]),
            Lang::En
        );
    }

    #[test]
    fn both_languages_render() {
        assert_eq!(Lang::En.percent(42), "42%");
        assert_eq!(Lang::Fr.percent(42), "42 %");
        assert_eq!(Lang::En.quit(), "Quit");
        assert_eq!(Lang::Fr.quit(), "Quitter");
        assert_eq!(Lang::En.profile_n(2), "Profile 2");
        assert_eq!(Lang::Fr.profile_n(2), "Profil 2");
        assert_eq!(Lang::En.battery_summary(20), "Beast Max mouse: 20%");
        assert_eq!(Lang::Fr.battery_summary(20), "Souris Beast Max : 20 %");
        assert!(Lang::En.usage().starts_with("Usage: wlmouse-tray"));
        assert!(Lang::Fr.usage().contains("affiche cette aide"));
        assert!(Lang::En
            .unknown_argument("-x")
            .contains("unknown argument \"-x\""));
        assert!(Lang::Fr.exclusive_modes().contains("s'excluent"));
        assert_eq!(LangChoice::Auto.label(Lang::En), "Auto (system)");
        assert_eq!(LangChoice::Auto.label(Lang::Fr), "Auto (système)");
        assert_eq!(LangChoice::Fr.label(Lang::En), "Français");
        assert_eq!(LangChoice::En.label(Lang::Fr), "English");
    }

    #[test]
    fn choice_resolution_and_values() {
        assert_eq!(LangChoice::Auto.resolve(|| Lang::Fr), Lang::Fr);
        assert_eq!(LangChoice::En.resolve(|| Lang::Fr), Lang::En);
        assert_eq!(LangChoice::Fr.resolve(|| Lang::En), Lang::Fr);
        for c in LangChoice::ALL {
            assert_eq!(LangChoice::parse(c.as_str()), Some(c));
        }
        assert_eq!(LangChoice::parse("Fr"), Some(LangChoice::Fr));
        assert_eq!(LangChoice::parse("de"), None);
    }

    #[test]
    fn shared_lang_is_shared() {
        let a = SharedLang::new(Lang::Fr);
        let b = a.clone();
        assert_eq!(b.get(), Lang::Fr);
        b.set(Lang::En);
        assert_eq!(a.get(), Lang::En);
    }
}
