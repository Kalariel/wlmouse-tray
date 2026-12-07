//! The user's settings file, `$XDG_CONFIG_HOME/wlmouse-tray/config`
//! (failing that `~/.config/wlmouse-tray/config`).
//!
//! Plain text, one `key=value` per line; blank lines and lines starting
//! with `#` are ignored, as are unknown keys. Only key so far:
//!
//! ```text
//! # auto (follows LANGUAGE, LC_ALL, LC_MESSAGES, LANG), en or fr
//! lang=auto
//! ```
//!
//! Read once at startup; written (atomically) when the language is picked
//! in the menu, keeping the other lines as they are.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::i18n::LangChoice;

/// The settings read from the file. Missing or invalid values are the
/// defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub lang: LangChoice,
}

/// Where the file lives, given the environment lookup `get`: under
/// `XDG_CONFIG_HOME` if set to an absolute path, else under `HOME/.config`.
/// `None` without either.
pub fn path(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let dir = get("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            get("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|home| home.join(".config"))
        })?;
    Some(dir.join("wlmouse-tray").join("config"))
}

/// [`path`] from the process environment.
pub fn path_from_env() -> Option<PathBuf> {
    path(|name| std::env::var_os(name))
}

/// Parses the file's text. Returns the settings and a warning per line
/// that could not be understood (the default is kept for its key).
pub fn parse(text: &str) -> (Config, Vec<String>) {
    let mut config = Config::default();
    let mut warnings = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            warnings.push(format!("ligne {} ignorée (pas de « = ») : {line}", n + 1));
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key == "lang" {
            match LangChoice::parse(value) {
                Some(choice) => config.lang = choice,
                None => {
                    config.lang = LangChoice::Auto;
                    warnings.push(format!(
                        "ligne {} : lang={value} invalide (auto, en ou fr), auto retenu",
                        n + 1
                    ));
                }
            }
        }
    }
    (config, warnings)
}

/// Reads the file at `path`. A missing file gives the defaults silently;
/// an unreadable one gives them with a warning in `log`.
pub fn load(path: &Path, log: &mut dyn FnMut(String)) -> Config {
    match fs::read_to_string(path) {
        Ok(text) => {
            let (config, warnings) = parse(&text);
            for w in warnings {
                log(format!("{} : {w}", path.display()));
            }
            config
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Config::default(),
        Err(e) => {
            log(format!(
                "lecture de {} impossible ({e}) : réglages par défaut",
                path.display()
            ));
            Config::default()
        }
    }
}

/// `text` with its `lang` set to `choice`: the first `lang=` line is
/// replaced, later ones dropped, other lines kept; appended if absent.
fn with_lang(text: &str, choice: LangChoice) -> String {
    let wanted = format!("lang={}", choice.as_str());
    let mut out = String::new();
    let mut done = false;
    for line in text.lines() {
        let is_lang = line
            .split_once('=')
            .is_some_and(|(k, _)| k.trim() == "lang" && !line.trim_start().starts_with('#'));
        if is_lang {
            if !done {
                out.push_str(&wanted);
                out.push('\n');
                done = true;
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !done {
        out.push_str(&wanted);
        out.push('\n');
    }
    out
}

/// Records `choice` in the file at `path`, creating its directory if
/// needed. The new content goes to a temporary file in the same directory,
/// renamed over the old one, so a crash leaves either version whole.
///
/// If `path` is a symlink, the file it points to is the one replaced (the
/// link stays). The existing file's permissions carry over to the new one.
pub fn save_lang(path: &Path, choice: LangChoice) -> io::Result<()> {
    let is_link = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let target = if is_link {
        fs::canonicalize(path)?
    } else {
        path.to_path_buf()
    };
    let dir = target
        .parent()
        .ok_or_else(|| io::Error::other("pas de dossier parent"))?;
    fs::create_dir_all(dir)?;
    let old = match fs::read_to_string(&target) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let perms = match fs::metadata(&target) {
        Ok(meta) => Some(meta.permissions()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut tmp_name = target.file_name().unwrap_or_default().to_owned();
    tmp_name.push(format!(".tmp.{}", std::process::id()));
    let tmp = dir.join(tmp_name);
    let written = (|| {
        let mut f = fs::File::create(&tmp)?;
        if let Some(perms) = perms {
            f.set_permissions(perms)?;
        }
        f.write_all(with_lang(&old, choice).as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, &target)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`path`] with only `vars` set.
    fn path_with(vars: &[(&str, &str)]) -> Option<PathBuf> {
        path(|name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| OsString::from(v))
        })
    }

    #[test]
    fn path_follows_xdg_then_home() {
        assert_eq!(
            path_with(&[("XDG_CONFIG_HOME", "/x/cfg"), ("HOME", "/home/u")]),
            Some(PathBuf::from("/x/cfg/wlmouse-tray/config"))
        );
        // Empty or relative XDG_CONFIG_HOME: ignored, like unset.
        let home = Some(PathBuf::from("/home/u/.config/wlmouse-tray/config"));
        for xdg in ["", "rel/cfg"] {
            assert_eq!(
                path_with(&[("XDG_CONFIG_HOME", xdg), ("HOME", "/home/u")]),
                home
            );
        }
        assert_eq!(path_with(&[("HOME", "/home/u")]), home);
        assert_eq!(path_with(&[]), None);
    }

    #[test]
    fn parse_valid_values() {
        for (text, lang) in [
            ("lang=auto\n", LangChoice::Auto),
            ("lang=en", LangChoice::En),
            ("  lang = fr  \n", LangChoice::Fr),
            ("lang=FR\n", LangChoice::Fr),
            ("", LangChoice::Auto),
        ] {
            assert_eq!(parse(text), (Config { lang }, vec![]), "{text:?}");
        }
    }

    #[test]
    fn parse_skips_comments_blanks_and_unknown_keys() {
        let text = "# settings\n\n  # lang=en\ncolor=blue\nlang=fr\nfuture.key = 3\n";
        assert_eq!(
            parse(text),
            (
                Config {
                    lang: LangChoice::Fr
                },
                vec![]
            )
        );
    }

    #[test]
    fn parse_invalid_lang_is_auto_with_a_warning() {
        let (config, warnings) = parse("lang=de\n");
        assert_eq!(config.lang, LangChoice::Auto);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("lang=de"), "{warnings:?}");
        // A line without '=' is reported and skipped.
        let (config, warnings) = parse("garbage\nlang=en\n");
        assert_eq!(config.lang, LangChoice::En);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn with_lang_keeps_other_lines() {
        assert_eq!(with_lang("", LangChoice::Fr), "lang=fr\n");
        assert_eq!(
            with_lang("# c\nlang=en\nx=1\nlang=fr\n", LangChoice::Auto),
            "# c\nlang=auto\nx=1\n"
        );
        assert_eq!(with_lang("x=1", LangChoice::En), "x=1\nlang=en\n");
    }

    #[test]
    fn save_then_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("wlmouse-tray-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // Directory created on the first save.
        let file = dir.join("wlmouse-tray").join("config");
        let mut logs = Vec::new();
        let mut log = |m: String| logs.push(m);
        assert_eq!(load(&file, &mut log), Config::default());
        for choice in [LangChoice::Fr, LangChoice::En, LangChoice::Auto] {
            save_lang(&file, choice).unwrap();
            assert_eq!(load(&file, &mut log).lang, choice);
        }
        fs::write(&file, "# mine\nother=1\nlang=en\n").unwrap();
        save_lang(&file, LangChoice::Fr).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "# mine\nother=1\nlang=fr\n"
        );
        // No temporary file left behind.
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
        assert!(logs.is_empty(), "{logs:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_keeps_symlink_and_permissions() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir =
            std::env::temp_dir().join(format!("wlmouse-tray-config-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let real_dir = dir.join("dotfiles");
        fs::create_dir_all(&real_dir).unwrap();
        let real = real_dir.join("config");
        fs::write(&real, "# mine\nlang=en\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let link_dir = dir.join("wlmouse-tray");
        fs::create_dir_all(&link_dir).unwrap();
        let link = link_dir.join("config");
        symlink(&real, &link).unwrap();

        save_lang(&link, LangChoice::Fr).unwrap();

        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&link).unwrap(), real);
        assert_eq!(fs::read_to_string(&real).unwrap(), "# mine\nlang=fr\n");
        let mode = fs::metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // No temporary file left in either directory.
        assert_eq!(fs::read_dir(&real_dir).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&link_dir).unwrap().count(), 1);

        // A plain file keeps its permissions too.
        let plain = dir.join("plain");
        fs::write(&plain, "lang=fr\n").unwrap();
        fs::set_permissions(&plain, fs::Permissions::from_mode(0o640)).unwrap();
        save_lang(&plain, LangChoice::En).unwrap();
        assert_eq!(fs::read_to_string(&plain).unwrap(), "lang=en\n");
        let mode = fs::metadata(&plain).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);

        fs::remove_dir_all(&dir).unwrap();
    }
}
