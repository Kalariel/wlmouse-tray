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
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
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
        // SAFETY: getuid has no preconditions and cannot fail.
        let file = open_owned(&self.path, unsafe { libc::getuid() })?;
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

/// Opens (creating it `0o600` if needed) the lock file, refusing a symbolic
/// link (`O_NOFOLLOW`) or a file not owned by `uid`.
///
/// This matters for the shared temp-dir fallback: another user could have
/// planted `wlmouse-<uid>.lock` there beforehand, as a symlink (to make us
/// create or lock a file elsewhere) or as a file of theirs (to hold the lock
/// and block our commands). The check is applied to every path: in the
/// runtime directory the file is ours anyway. On refusal the caller's usual
/// "warn once, send without lock" path takes over.
fn open_owned(path: &Path, uid: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    // fstat on the open descriptor: no race with a swap of the path.
    let owner = file.metadata()?.uid();
    if owner != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("appartient à l'uid {owner}, pas à {uid}"),
        ));
    }
    Ok(file)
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
    fn created_private() {
        let dir = temp_dir("mode");
        let path = dir.join(FILE_NAME);
        let lock = CommandLock::new(&path);
        drop(lock.try_acquire().unwrap());
        // The umask can only remove bits from 0o600.
        let mode = fs::metadata(&path).unwrap().mode() & 0o777;
        assert_eq!(mode & !0o600, 0, "mode {mode:o}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn symlink_is_refused() {
        let dir = temp_dir("symlink");
        let target = dir.join("target");
        fs::write(&target, b"").unwrap();
        let link = dir.join(FILE_NAME);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = CommandLock::new(&link).try_acquire().unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP), "{err}");
        // Dangling link: not created through it either.
        fs::remove_file(&target).unwrap();
        assert!(CommandLock::new(&link).try_acquire().is_err());
        assert!(!target.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn foreign_owner_is_refused() {
        let dir = temp_dir("owner");
        let path = dir.join(FILE_NAME);
        // A real chown needs root: pretend we are someone else instead.
        // SAFETY: getuid has no preconditions and cannot fail.
        let me = unsafe { libc::getuid() };
        let err = open_owned(&path, me.wrapping_add(1)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
        assert!(open_owned(&path, me).is_ok());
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
