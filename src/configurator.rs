//! The official configurator, `wlmouse-app`: found in `PATH` for the
//! "Open configurator" menu entry, and launched detached from it.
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
//!
//! `systemd-run` asks the service manager for the scope before it execs
//! the app: the waiting thread tells the caller once the app shows up in
//! `/proc`, so that the worker finds it running on its next reading.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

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

/// Whether the daemon runs as a systemd service (`INVOCATION_ID` set).
pub fn under_systemd() -> bool {
    std::env::var_os(SYSTEMD_ENV).is_some_and(|v| !v.is_empty())
}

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

/// How long the waiting thread waits for the app to show up in `/proc`
/// before calling `on_visible` anyway.
const VISIBLE_TIMEOUT: Duration = Duration::from_secs(2);

/// How often the waiting thread looks at the child meanwhile.
const VISIBLE_POLL: Duration = Duration::from_millis(20);

/// Starts `program` without waiting for it, out of the service's cgroup
/// when the daemon runs under systemd (see the module documentation).
/// Its standard input and output are closed, its errors go to the daemon's
/// (the journal). A thread reaps it when it exits.
///
/// That thread first calls `on_visible` once the started process shows up
/// in `/proc` as `program` (its `comm`), the way the device worker looks
/// for the app: through `systemd-run`, `spawn` returns before the app has
/// been exec'd. It calls it anyway if the process exits first or after
/// [`VISIBLE_TIMEOUT`].
///
/// `under_systemd` comes from [`under_systemd`] and `path` is the
/// daemon's `PATH`, searched for `systemd-run`: both are parameters so the
/// tests do not depend on how they are run.
pub fn launch_from(
    program: &Path,
    under_systemd: bool,
    path: &OsStr,
    on_visible: impl FnOnce() + Send + 'static,
) -> io::Result<()> {
    let direct = || command_line(program, false, None);
    if !under_systemd {
        return spawn_reaped(&direct(), on_visible);
    }
    let Some(systemd_run) = find_in(path, SYSTEMD_RUN) else {
        eprintln!(
            "wlmouse-tray : {SYSTEMD_RUN} introuvable dans le PATH : {} lancé \
             directement, il s'arrêtera avec le service",
            program.display()
        );
        return spawn_reaped(&direct(), on_visible);
    };
    let scoped = command_line(program, true, Some(&systemd_run));
    match spawn(&scoped) {
        Ok(child) => reap(child, &scoped, on_visible),
        Err(e) => {
            eprintln!(
                "wlmouse-tray : lancement de {} impossible ({e}) : {} lancé \
                 directement, il s'arrêtera avec le service",
                systemd_run.display(),
                program.display()
            );
            spawn_reaped(&direct(), on_visible)
        }
    }
}

/// Spawns `argv` (non-empty, no shell) and reaps it from a thread.
fn spawn_reaped(argv: &[OsString], on_visible: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let child = spawn(argv)?;
    reap(child, argv, on_visible)
}

/// Spawns `argv` (non-empty, no shell), detached from the daemon's
/// terminal.
fn spawn(argv: &[OsString]) -> io::Result<Child> {
    let (program, args) = argv.split_first().expect("empty command line");
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Not tied to the daemon's terminal (Ctrl-C when run by hand).
        .process_group(0)
        .spawn()
}

/// Waits for `child`, started from `argv`, from a thread: first until it
/// runs the app (the last element of `argv`), then calls `on_visible`,
/// then reaps it.
fn reap(
    mut child: Child,
    argv: &[OsString],
    on_visible: impl FnOnce() + Send + 'static,
) -> io::Result<()> {
    let app = PathBuf::from(&argv[argv.len() - 1]);
    let starter = (argv.len() > 1).then(|| argv[0].to_string_lossy().into_owned());
    let app_name = app.display().to_string();
    let spawned = thread::Builder::new()
        .name("configurator-wait".to_owned())
        .spawn(move || {
            let seen = wait_visible(&mut child, &comm_of(&app), VISIBLE_TIMEOUT);
            on_visible();
            let status = match seen {
                Visible::Exited(status) => Ok(status),
                Visible::Seen | Visible::TimedOut => child.wait(),
            };
            match status {
                Ok(status) if !status.success() => {
                    eprintln!(
                        "wlmouse-tray : {}",
                        exit_message(starter.as_deref(), &app, &status)
                    );
                }
                Ok(_) => {}
                Err(e) => eprintln!("wlmouse-tray : attente de {} : {e}", app.display()),
            }
        });
    if let Err(e) = spawned {
        // The app runs anyway: only its reaping and the refresh are lost.
        eprintln!(
            "wlmouse-tray : thread d'attente de {app_name} impossible ({e}) : l'application \
             tourne mais ne sera pas récupérée à sa sortie et le menu ne sera \
             pas rafraîchi"
        );
    }
    Ok(())
}

/// The log line for a started command that exited with `status`: names
/// the program actually started (`starter`, `systemd-run`) when the app
/// went through it, since it may have failed before running the app.
fn exit_message(starter: Option<&str>, app: &Path, status: &impl std::fmt::Display) -> String {
    match starter {
        Some(starter) => format!(
            "{starter} (lançant {}) s'est terminé : {status}",
            app.display()
        ),
        None => format!("{} s'est terminé : {status}", app.display()),
    }
}

/// What [`wait_visible`] saw.
#[derive(Debug)]
enum Visible {
    /// The child runs `comm`.
    Seen,
    /// The child exited first.
    Exited(ExitStatus),
    /// Neither, within the time limit.
    TimedOut,
}

/// The `comm` the kernel gives a process exec'd from `program`: its file
/// name, cut to 15 bytes.
fn comm_of(program: &Path) -> Vec<u8> {
    let name = program.file_name().unwrap_or_default().as_bytes();
    name[..name.len().min(15)].to_vec()
}

/// Waits until `child` runs a program whose `comm` is `comm`, until it
/// exits (reaped: its status is returned), or `timeout`.
fn wait_visible(child: &mut Child, comm: &[u8], timeout: Duration) -> Visible {
    let comm_path = PathBuf::from(format!("/proc/{}/comm", child.id()));
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Visible::Exited(status),
            Ok(None) => {}
            // Cannot tell: let the final `wait` report it.
            Err(_) => return Visible::TimedOut,
        }
        if fs::read(&comm_path).is_ok_and(|c| c.strip_suffix(b"\n").unwrap_or(&c) == comm) {
            return Visible::Seen;
        }
        if t0.elapsed() >= timeout {
            return Visible::TimedOut;
        }
        thread::sleep(VISIBLE_POLL);
    }
}

/// Writes an executable file at `path` holding `contents`, for the tests.
///
/// Written by a child process, never by this one: while this process has
/// a file open for writing, a child forked meanwhile by another thread
/// (tests run in parallel, and `Command::spawn` forks) inherits that
/// descriptor until it execs, and executing the file in that window fails
/// with "Text file busy" (`ETXTBSY`). The descriptors of a child are not
/// inherited by the children of this process.
#[cfg(test)]
pub(crate) fn write_executable(path: &Path, contents: &str) {
    let status = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg(contents)
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success(), "cannot write {}", path.display());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_worker::process_running;
    use std::sync::mpsc;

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

    fn script(path: &Path, body: &str) {
        write_executable(path, &format!("#!/bin/sh\n{body}"));
    }

    fn wait_for(marker: &Path) {
        let t0 = Instant::now();
        while !marker.exists() {
            assert!(t0.elapsed().as_secs() < 5, "never ran");
            thread::sleep(Duration::from_millis(10));
        }
        fs::remove_file(marker).unwrap();
    }

    /// An `on_visible` that reports on the returned channel.
    fn notifier() -> (impl FnOnce() + Send + 'static, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        (
            move || {
                let _ = tx.send(());
            },
            rx,
        )
    }

    const NOTIFIED: Duration = Duration::from_secs(5);

    #[test]
    fn launch_starts_without_waiting() {
        let root = temp_dir("launch");
        let marker = root.join("ran");
        let app = root.join("app");
        script(&app, &format!("touch '{}'\n", marker.display()));
        // Outside systemd, whatever the environment of the tests.
        let (on_visible, visible) = notifier();
        launch_from(&app, false, OsStr::new(""), on_visible).unwrap();
        wait_for(&marker);
        visible.recv_timeout(NOTIFIED).unwrap();
        // Under systemd without `systemd-run` in PATH: started directly.
        let (on_visible, visible) = notifier();
        launch_from(&app, true, OsStr::new(""), on_visible).unwrap();
        wait_for(&marker);
        visible.recv_timeout(NOTIFIED).unwrap();
        assert!(launch_from(&root.join("missing"), false, OsStr::new(""), || {}).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn scoped_launch_notifies_once_the_app_runs() {
        let root = temp_dir("scoped");
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let (args, stop) = (root.join("args"), root.join("stop"));
        // A fake `systemd-run`: records its arguments, takes its time (the
        // real one makes a D-Bus call), then execs the app (its last
        // argument) in the same process.
        script(
            &bin.join(SYSTEMD_RUN),
            &format!(
                "echo \"$@\" > '{}'\nsleep 0.3\nfor a; do last=$a; done\nexec \"$last\"\n",
                args.display()
            ),
        );
        // A `comm` of its own (at most 15 bytes), running until told to stop.
        let name = format!("fa{}", std::process::id());
        let app = root.join(&name);
        script(
            &app,
            &format!(
                "i=0\nwhile [ ! -e '{}' ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done\n",
                stop.display()
            ),
        );
        let (tx, seen) = mpsc::channel();
        let probe = name.clone();
        launch_from(&app, true, bin.as_os_str(), move || {
            let _ = tx.send(process_running(Path::new("/proc"), &probe));
        })
        .unwrap();
        // Notified only once the app shows up the way the worker looks for it.
        assert!(
            seen.recv_timeout(NOTIFIED).unwrap(),
            "{name} not running yet"
        );
        assert_eq!(
            fs::read_to_string(&args).unwrap(),
            format!("--user --scope --collect --quiet -- {}\n", app.display())
        );
        fs::write(&stop, "").unwrap();
        let t0 = Instant::now();
        while process_running(Path::new("/proc"), &name) {
            assert!(t0.elapsed().as_secs() < 5, "{name} never stopped");
            thread::sleep(Duration::from_millis(10));
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn scoped_launch_falls_back_to_a_direct_start() {
        let root = temp_dir("fallback");
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        // Executable, but cannot be started: its interpreter is missing.
        let run = bin.join(SYSTEMD_RUN);
        write_executable(&run, "#!/nonexistent/interpreter\n");
        let marker = root.join("ran");
        let app = root.join("app");
        script(&app, &format!("touch '{}'\n", marker.display()));
        let (on_visible, visible) = notifier();
        launch_from(&app, true, bin.as_os_str(), on_visible).unwrap();
        wait_for(&marker);
        visible.recv_timeout(NOTIFIED).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn wait_visible_sees_the_comm_an_exit_or_the_time_limit() {
        let sleeper = || Command::new("sleep").arg("5").spawn().unwrap();
        let mut child = sleeper();
        assert!(matches!(
            wait_visible(&mut child, b"sleep", NOTIFIED),
            Visible::Seen
        ));
        child.kill().unwrap();
        child.wait().unwrap();

        let mut child = sleeper();
        let t0 = Instant::now();
        assert!(matches!(
            wait_visible(&mut child, b"wlmouse-app", Duration::from_millis(100)),
            Visible::TimedOut
        ));
        assert!(t0.elapsed() >= Duration::from_millis(100));
        child.kill().unwrap();
        child.wait().unwrap();

        let mut child = Command::new("sh").args(["-c", "exit 3"]).spawn().unwrap();
        match wait_visible(&mut child, b"wlmouse-app", NOTIFIED) {
            Visible::Exited(status) => assert_eq!(status.code(), Some(3)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn comm_is_the_file_name_cut_to_15_bytes() {
        assert_eq!(comm_of(Path::new("/usr/bin/wlmouse-app")), b"wlmouse-app");
        assert_eq!(
            comm_of(Path::new("/opt/a-very-long-program-name")),
            b"a-very-long-pro"
        );
    }

    #[test]
    fn exit_message_names_the_program_started() {
        let app = Path::new("/home/u/.local/bin/wlmouse-app");
        assert_eq!(
            exit_message(Some("/usr/bin/systemd-run"), app, &"exit status: 1"),
            "/usr/bin/systemd-run (lançant /home/u/.local/bin/wlmouse-app) \
             s'est terminé : exit status: 1"
        );
        assert_eq!(
            exit_message(None, app, &"exit status: 1"),
            "/home/u/.local/bin/wlmouse-app s'est terminé : exit status: 1"
        );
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
