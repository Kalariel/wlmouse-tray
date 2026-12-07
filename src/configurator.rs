//! The official configurator, `wlmouse-app`: found in `PATH` for the
//! "Ouvrir le configurateur" menu entry, and launched detached from it.
//!
//! The lookup runs each time the menu is built (a `stat` per `PATH`
//! entry), on the `PATH` the daemon started with: installing or removing
//! the app shows or hides the entry without a restart. The app is started
//! directly (no shell), in its own process group, with a thread waiting for
//! it so that it never lingers as a zombie. While it runs the device worker
//! sends nothing to the mouse ([`crate::device_worker::APP_PROCESS`]).

use std::ffi::OsStr;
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

/// Starts `program` without waiting for it. Its standard input and output
/// are closed, its errors go to the daemon's (the journal). A thread reaps
/// it when it exits.
pub fn launch(program: &Path) -> io::Result<()> {
    let mut child = Command::new(program)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Not tied to the daemon's terminal (Ctrl-C when run by hand).
        .process_group(0)
        .spawn()?;
    let name = program.display().to_string();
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
    use std::ffi::OsString;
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
        launch(&script).unwrap();
        let t0 = std::time::Instant::now();
        while !marker.exists() {
            assert!(t0.elapsed().as_secs() < 5, "never ran");
            thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(launch(&root.join("missing")).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
