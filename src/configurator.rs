//! The official configurator, `wlmouse-app`: found in `PATH` for the
//! "Ouvrir le configurateur" menu entry, and launched detached from it.
//!
//! The lookup runs each time the menu is built (a `stat` per `PATH`
//! entry), on the `PATH` the daemon started with: installing or removing
//! the app shows or hides the entry without a restart. The app is started
//! without a shell, in its own process group, with a thread waiting for
//! it so that it never lingers as a zombie. While it runs the device worker
//! sends nothing to the mouse ([`crate::device_worker::APP_PROCESS`]).
//!
//! Under systemd (the user unit in `contrib/`), a child started directly
//! would belong to the service's cgroup and be killed when the service
//! stops or restarts. The app is then started through
//! `systemd-run --user --scope`, which moves itself into a new transient
//! scope and execs the app there (same PID: the waiting thread still reaps
//! the app itself). Without `systemd-run`, or if it cannot be started, the
//! app is started directly, as outside systemd.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use crate::device_worker::APP_PROCESS;

/// The first executable regular file named `name` in the directories of
/// `path` (a `PATH` value). Relative and empty entries are skipped: they
/// would depend on the daemon's working directory.
pub fn find_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    // `metadata` follows symlinks: a link to the binary counts.
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// `wlmouse-app` in `path`, if any.
pub fn find(path: &OsStr) -> Option<PathBuf> {
    find_in(path, APP_PROCESS)
}

/// Set by systemd in the environment of the processes of a unit: the
/// daemon runs as a service.
const SYSTEMD_ENV: &str = "INVOCATION_ID";

/// Starts a command in a transient scope of the user's service manager.
const SYSTEMD_RUN: &str = "systemd-run";

/// The command line starting `program`: through `systemd_run` (already
/// looked up) in a scope of its own when the daemon runs `under_systemd`,
/// otherwise `program` alone. `program` is an absolute path (from
/// [`find`]): `systemd-run` would look a bare name up in the service
/// manager's `PATH`.
pub fn command_line(
    program: &Path,
    under_systemd: bool,
    systemd_run: Option<&Path>,
) -> Vec<OsString> {
    match systemd_run.filter(|_| under_systemd) {
        Some(systemd_run) => vec![
            systemd_run.into(),
            "--user".into(),
            "--scope".into(),
            // Unloaded once the app has exited, even after a failure.
            "--collect".into(),
            "--quiet".into(),
            "--".into(),
            program.into(),
        ],
        None => vec![program.into()],
    }
}

/// Starts `program` without waiting for it, out of the service's cgroup
/// when the daemon runs under systemd (see the module documentation).
/// Its standard input and output are closed, its errors go to the daemon's
/// (the journal). A thread reaps it when it exits.
pub fn launch(program: &Path) -> io::Result<()> {
    let under_systemd = std::env::var_os(SYSTEMD_ENV).is_some_and(|v| !v.is_empty());
    launch_from(
        program,
        under_systemd,
        &std::env::var_os("PATH").unwrap_or_default(),
    )
}

/// [`launch`], `under_systemd` or not, looking `systemd-run` up in `path`.
fn launch_from(program: &Path, under_systemd: bool, path: &OsStr) -> io::Result<()> {
    if !under_systemd {
        return spawn_reaped(&command_line(program, false, None));
    }
    let Some(systemd_run) = find_in(path, SYSTEMD_RUN) else {
        eprintln!(
            "wlmouse-tray : {SYSTEMD_RUN} introuvable dans le PATH : {} lancé \
             directement, il s'arrêtera avec le service",
            program.display()
        );
        return spawn_reaped(&command_line(program, false, None));
    };
    match spawn_reaped(&command_line(program, true, Some(&systemd_run))) {
        Ok(()) => Ok(()),
        Err(e) => {
            eprintln!(
                "wlmouse-tray : lancement de {} impossible ({e}) : {} lancé \
                 directement, il s'arrêtera avec le service",
                systemd_run.display(),
                program.display()
            );
            spawn_reaped(&command_line(program, false, None))
        }
    }
}

/// Spawns `argv` (non-empty, no shell) and reaps it from a thread.
fn spawn_reaped(argv: &[OsString]) -> io::Result<()> {
    let (program, args) = argv.split_first().expect("empty command line");
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Not tied to the daemon's terminal (Ctrl-C when run by hand).
        .process_group(0)
        .spawn()?;
    // The app's path, last in both forms of the command line.
    let name = argv[argv.len() - 1].to_string_lossy().into_owned();
    thread::Builder::new()
        .name("configurator-wait".to_owned())
        .spawn(move || match child.wait() {
            Ok(status) if !status.success() => {
                eprintln!("wlmouse-tray : {name} s'est terminé : {status}");
            }
            Ok(_) => {}
            Err(e) => eprintln!("wlmouse-tray : attente de {name} : {e}"),
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wlmouse-tray-configurator-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file(path: &Path, mode: u32) {
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn join(dirs: &[&Path]) -> OsString {
        std::env::join_paths(dirs).unwrap()
    }

    #[test]
    fn finds_the_first_executable_in_path() {
        let root = temp_dir("lookup");
        let (empty, plain, dir_named, exec, later) = (
            root.join("empty"),
            root.join("plain"),
            root.join("dir"),
            root.join("exec"),
            root.join("later"),
        );
        for d in [&empty, &plain, &dir_named, &exec, &later] {
            fs::create_dir(d).unwrap();
        }
        // Not executable, a directory of that name: skipped.
        file(&plain.join(APP_PROCESS), 0o644);
        fs::create_dir(dir_named.join(APP_PROCESS)).unwrap();
        file(&exec.join(APP_PROCESS), 0o755);
        file(&later.join(APP_PROCESS), 0o755);

        let path = join(&[&empty, &plain, &dir_named, &exec, &later]);
        assert_eq!(find(&path), Some(exec.join(APP_PROCESS)));
        assert_eq!(find(&join(&[&empty, &plain, &dir_named])), None);
        assert_eq!(find(OsStr::new("")), None);
        // A symlink to an executable counts.
        let link = root.join("link");
        fs::create_dir(&link).unwrap();
        std::os::unix::fs::symlink(exec.join(APP_PROCESS), link.join(APP_PROCESS)).unwrap();
        assert_eq!(find(&join(&[&link])), Some(link.join(APP_PROCESS)));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn relative_entries_are_skipped() {
        let root = temp_dir("relative");
        file(&root.join(APP_PROCESS), 0o755);
        // Found through its absolute path only.
        assert_eq!(find(root.as_os_str()), Some(root.join(APP_PROCESS)));
        assert_eq!(find_in(OsStr::new("."), "sh"), None);
        assert_eq!(find_in(OsStr::new("::"), "sh"), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn launch_starts_without_waiting() {
        let root = temp_dir("launch");
        let marker = root.join("ran");
        let script = root.join("app");
        fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let wait_for_marker = || {
            let t0 = std::time::Instant::now();
            while !marker.exists() {
                assert!(t0.elapsed().as_secs() < 5, "never ran");
                thread::sleep(std::time::Duration::from_millis(10));
            }
            fs::remove_file(&marker).unwrap();
        };
        // Outside systemd, whatever the environment of the tests.
        launch_from(&script, false, OsStr::new("")).unwrap();
        wait_for_marker();
        // Under systemd without `systemd-run` in PATH: started directly.
        launch_from(&script, true, OsStr::new("")).unwrap();
        wait_for_marker();
        assert!(launch_from(&root.join("missing"), false, OsStr::new("")).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn command_line_uses_a_scope_under_systemd_only() {
        let app = Path::new("/home/u/.local/bin/wlmouse-app");
        let run = Path::new("/usr/bin/systemd-run");
        let direct: Vec<OsString> = vec![app.into()];
        assert_eq!(command_line(app, false, None), direct);
        // Not under systemd: never through systemd-run.
        assert_eq!(command_line(app, false, Some(run)), direct);
        // Under systemd without systemd-run: direct.
        assert_eq!(command_line(app, true, None), direct);
        let scoped: Vec<OsString> = [
            "/usr/bin/systemd-run",
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--",
            "/home/u/.local/bin/wlmouse-app",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(command_line(app, true, Some(run)), scoped);
    }
}
