//! Advisory lock on the mouse's command channel, shared by every program
//! that sends commands to the mouse: an exclusive `flock(2)` on
//! `$XDG_RUNTIME_DIR/wlmouse.lock`, held for the duration of one command.
//!
//! The vendor feature report has no sequence number, so two programs talking
//! to the mouse at once can read each other's answers. The lock serialises
//! cooperating programs (several `wlmouse-tray` instances, scripts...). The
//! official `wlmouse-app` does not take it, hence the separate `/proc` check
//! in [`crate::device_worker`].
//!
//! The lock is only ever *tried* (`LOCK_NB`): when it is busy the caller
//! skips its command and retries later, so the worker never blocks on it.
//! `flock` comes straight from `libc` (already in the dependency graph
//! through `ksni`/`zbus`) rather than a lock crate: one call, no new code
//! to audit. The lock goes away with the file descriptor, so a crashed
//! holder cannot leave it stuck.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// File name of the lock, in the runtime directory.
pub const FILE_NAME: &str = "wlmouse.lock";

/// Where the lock lives: `$XDG_RUNTIME_DIR/wlmouse.lock`; without
/// `XDG_RUNTIME_DIR` (cron, `su`...), `/run/user/<uid>/wlmouse.lock` when
/// that directory exists (what the variable normally points to, so the lock
/// is still shared), else `<temp dir>/wlmouse-<uid>.lock`.
pub fn default_path() -> PathBuf {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    path_for(
        std::env::var_os("XDG_RUNTIME_DIR"),
        uid,
        Path::new("/run/user"),
        &std::env::temp_dir(),
    )
}

/// [`default_path`] with its inputs injected (tested).
fn path_for(xdg_runtime_dir: Option<OsString>, uid: u32, run_user: &Path, tmp: &Path) -> PathBuf {
    if let Some(dir) = xdg_runtime_dir.filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join(FILE_NAME);
    }
    let per_user = run_user.join(uid.to_string());
    if per_user.is_dir() {
        per_user.join(FILE_NAME)
    } else {
        tmp.join(format!("wlmouse-{uid}.lock"))
    }
}

/// The lock file, opened on demand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandLock {
    pub path: PathBuf,
}

/// Held lock: released when dropped (right after the command).
#[derive(Debug)]
pub struct LockGuard {
    file: File,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        // Closing the file releases it too; unlock explicitly anyway so the
        // release does not depend on no other handle sharing the descriptor.
        // SAFETY: the descriptor is owned by `self.file`, still open.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl CommandLock {
    pub fn new(path: impl Into<PathBuf>) -> CommandLock {
        CommandLock { path: path.into() }
    }

    /// Tries to take the lock without waiting. `Ok(None)` when another
    /// handle holds it; an error when the file cannot be opened or locked.
    pub fn try_acquire(&self) -> io::Result<Option<LockGuard>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)?;
        // SAFETY: plain syscall on a descriptor owned by `file`.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(LockGuard { file }));
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            // EINTR: treat as busy, the caller retries shortly anyway.
            Some(libc::EWOULDBLOCK) | Some(libc::EINTR) => Ok(None),
            _ => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wlmouse-tray-lock-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn exclusive_until_dropped() {
        let dir = temp_dir("excl");
        let lock = CommandLock::new(dir.join(FILE_NAME));
        let held = lock.try_acquire().unwrap().expect("free at first");
        // flock locks belong to the open file description: a second open in
        // the same process conflicts like another process would.
        assert!(lock.try_acquire().unwrap().is_none());
        drop(held);
        let again = lock.try_acquire().unwrap();
        assert!(again.is_some());
        drop(again);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unopenable_path_is_an_error() {
        let dir = temp_dir("err");
        let lock = CommandLock::new(dir.join("missing").join(FILE_NAME));
        assert!(lock.try_acquire().is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn path_choice() {
        let dir = temp_dir("path");
        let run_user = dir.join("run-user");
        let tmp = dir.join("tmp");
        assert_eq!(
            path_for(Some("/xdg".into()), 1000, &run_user, &tmp),
            PathBuf::from("/xdg/wlmouse.lock")
        );
        // Unset or empty: /run/user/<uid> if present...
        fs::create_dir_all(run_user.join("1000")).unwrap();
        assert_eq!(
            path_for(None, 1000, &run_user, &tmp),
            run_user.join("1000").join(FILE_NAME)
        );
        assert_eq!(
            path_for(Some("".into()), 1000, &run_user, &tmp),
            run_user.join("1000").join(FILE_NAME)
        );
        // ...else a per-user file in the temp dir.
        assert_eq!(
            path_for(None, 1001, &run_user, &tmp),
            tmp.join("wlmouse-1001.lock")
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
