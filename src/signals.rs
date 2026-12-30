//! Ending a program in order when it is asked to from outside: by Ctrl-C, by
//! `kill`, or by the terminal it was started from going away, as when the
//! connection to a remote machine is lost. Without this it ends there and then: nothing
//! is put in order, and the last of a recording is lost.

use crate::StopHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static ASKED: AtomicBool = AtomicBool::new(false);

/// Whether the program was asked to end since [`StopHandle::on_signals`].
pub fn asked_to_end() -> bool {
    ASKED.load(Ordering::SeqCst)
}

impl StopHandle {
    /// From now on, asking the program to end stops the runner, so that every
    /// executor finishes what it is at. Asking a second time, in the same way,
    /// ends it at once, should one of them hang.
    ///
    /// Listens to `SIGINT`, `SIGTERM` and `SIGHUP`, for the whole process. Does
    /// nothing on anything but Unix.
    pub fn on_signals(&self) -> std::io::Result<()> {
        const LOOKS_EVERY: Duration = Duration::from_millis(20);
        listen()?;
        let runner = self.clone();
        std::thread::Builder::new()
            .name("signals".to_string())
            .spawn(move || {
                while !runner.is_stopped() {
                    if asked_to_end() {
                        return runner.stop();
                    }
                    std::thread::sleep(LOOKS_EVERY);
                }
            })?;
        Ok(())
    }
}

#[cfg(unix)]
fn listen() -> std::io::Result<()> {
    extern "C" fn asked(_: libc::c_int) {
        ASKED.store(true, Ordering::SeqCst);
    }
    if asked_to_end() {
        return Ok(());
    }
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the action is all zeros but for what is set, which is valid;
        // the handler only stores a flag, which is allowed in one.
        let result = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = asked as extern "C" fn(libc::c_int) as libc::sighandler_t;
            // Once: the next one does what it always did.
            action.sa_flags = libc::SA_RESETHAND | libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut())
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Elsewhere, it ends as it always did.
#[cfg(not(unix))]
fn listen() -> std::io::Result<()> {
    Ok(())
}
