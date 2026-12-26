// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! One running app per data directory. Two would sign in to each account
//! twice with the same XMPP resource and push each other off the server
//! every second, and would write the same stores at once.
//!
//! The first instance holds a lock on a file in the data directory. On Unix
//! it also listens on a socket there, on Windows for an event named after it,
//! through which a later launch asks it to show its window before exiting.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

const LOCK_FILE: &str = "instance.lock";
#[cfg(unix)]
const SOCKET_FILE: &str = "instance.sock";
/// What a later launch writes to the socket.
#[cfg(unix)]
const SHOW: &[u8] = b"show\n";

/// Whether this process may run.
pub enum Instance {
    /// This is the only instance. Keep it for as long as the app runs.
    First(Guard),
    /// Another instance runs on this data directory and was asked to show
    /// its window.
    Running,
}

/// Holds the lock. Each time a later launch asks, `shown` receives `()`.
pub struct Guard {
    _lock: Option<File>,
    pub shown: async_channel::Receiver<()>,
}

/// Claims the data directory at `root`, or asks the instance that holds it
/// to show its window. When locking is impossible this process runs anyway.
pub fn claim(root: &Path) -> Instance {
    let (shown_tx, shown) = async_channel::unbounded();
    let lock = match OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(LOCK_FILE))
    {
        Ok(file) => file,
        Err(e) => {
            log::warn!("cannot open the instance lock: {e}");
            return Instance::First(Guard { _lock: None, shown });
        }
    };
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            if let Err(e) = ask_to_show(root) {
                log::warn!("cannot reach the running instance: {e}");
            }
            return Instance::Running;
        }
        Err(TryLockError::Error(e)) => {
            log::warn!("cannot lock the data directory: {e}");
            return Instance::First(Guard { _lock: None, shown });
        }
    }
    if let Err(e) = listen(root, shown_tx) {
        log::warn!("later launches cannot show this window: {e}");
    }
    Instance::First(Guard {
        _lock: Some(lock),
        shown,
    })
}

#[cfg(unix)]
fn ask_to_show(root: &Path) -> io::Result<()> {
    use std::io::Write as _;
    std::os::unix::net::UnixStream::connect(root.join(SOCKET_FILE))?.write_all(SHOW)
}

/// The event's name: every data directory has its own, in this user's
/// session.
#[cfg(windows)]
fn event_name(root: &Path) -> windows::core::HSTRING {
    use std::hash::{Hash as _, Hasher as _};
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let mut hasher = std::hash::DefaultHasher::new();
    root.hash(&mut hasher);
    format!(
        r"Local\{}.show.{:016x}",
        caelum_core::app().id,
        hasher.finish()
    )
    .into()
}

#[cfg(windows)]
fn ask_to_show(root: &Path) -> io::Result<()> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

    // SAFETY: the handle is this function's, and closed once.
    unsafe {
        // The user started this process, which may so let the other one come
        // to the front.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let event = OpenEventW(EVENT_MODIFY_STATE, false, &event_name(root))?;
        let set = SetEvent(event);
        let _ = CloseHandle(event);
        Ok(set?)
    }
}

#[cfg(not(any(unix, windows)))]
fn ask_to_show(_root: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not on this platform",
    ))
}

/// Answers later launches from a thread of its own. Only the lock holder
/// gets here, so a socket left there was left by a run that ended.
#[cfg(unix)]
fn listen(root: &Path, shown: async_channel::Sender<()>) -> io::Result<()> {
    use std::io::Read as _;
    use std::os::unix::net::UnixListener;

    let path = root.join(SOCKET_FILE);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(&path)?;
    std::thread::Builder::new()
        .name("caelum-instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let mut asked = Vec::new();
                // A launch writes a few bytes and closes; don't let a stuck
                // one hold the thread.
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(1)));
                let _ = (&stream).take(64).read_to_end(&mut asked);
                if asked == SHOW && shown.send_blocking(()).is_err() {
                    return;
                }
            }
        })?;
    Ok(())
}

/// Answers later launches from a thread of its own.
#[cfg(windows)]
fn listen(root: &Path, shown: async_channel::Sender<()>) -> io::Result<()> {
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

    // SAFETY: the handle stays open, for the thread, until the process ends.
    let event = unsafe { CreateEventW(None, false, false, &event_name(root))? }.0 as usize;
    std::thread::Builder::new()
        .name("caelum-instance".into())
        .spawn(move || {
            let event = HANDLE(event as *mut std::ffi::c_void);
            // SAFETY: as above.
            while unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 {
                if shown.send_blocking(()).is_err() {
                    return;
                }
            }
        })?;
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn listen(_root: &Path, _shown: async_channel::Sender<()>) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_claim_asks_the_first_to_show() {
        let root = std::env::temp_dir().join(format!("caelum-instance-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let Instance::First(guard) = claim(&root) else {
            panic!("the first claim must win");
        };
        assert!(matches!(claim(&root), Instance::Running));
        #[cfg(any(unix, windows))]
        assert_eq!(guard.shown.recv_blocking(), Ok(()));
        drop(guard);
        // Once the first ends, a new launch runs. Another test in this
        // process may have forked to spawn a process while the lock was
        // open; the child keeps the lock until it execs, so allow a moment.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while !matches!(claim(&root), Instance::First(_)) {
            assert!(
                std::time::Instant::now() < deadline,
                "the lock outlived the first instance"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
