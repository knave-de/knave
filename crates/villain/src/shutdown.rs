//! Graceful signal delivery for the compositor event loop.

use std::{
    fs::File,
    io::{self, Read},
    os::fd::FromRawFd,
    sync::atomic::{AtomicBool, AtomicI32, Ordering},
};

use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic};

use crate::state::Villain;

static SIGNAL_WRITE_FD: AtomicI32 = AtomicI32::new(-1);
static SIGCHLD_INSTALLED: AtomicBool = AtomicBool::new(false);
static CHILD_EXITED: AtomicBool = AtomicBool::new(true);

/// Returns true when a child process may have exited since the last reap, or
/// when `SIGCHLD` handling is not installed (e.g., direct unit tests).
pub(crate) fn take_child_exited() -> bool {
    if !SIGCHLD_INSTALLED.load(Ordering::Acquire) {
        return true;
    }
    CHILD_EXITED.swap(false, Ordering::AcqRel)
}

/// Wake calloop from SIGINT/SIGTERM (stopping the loop) and SIGCHLD (reaping
/// exited children without polling `waitpid` on every event-loop wakeup).
pub fn install(
    event_loop: &mut EventLoop<'static, Villain>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut fds = [-1; 2];
    let result = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
    if result != 0 {
        return Err(io::Error::last_os_error().into());
    }

    SIGNAL_WRITE_FD.store(fds[1], Ordering::SeqCst);
    CHILD_EXITED.store(true, Ordering::Release);
    SIGCHLD_INSTALLED.store(true, Ordering::Release);
    install_handler(libc::SIGINT);
    install_handler(libc::SIGTERM);
    install_sigchld_handler();

    let read_end = unsafe { File::from_raw_fd(fds[0]) };
    let result = event_loop.handle().insert_source(
        Generic::new(read_end, Interest::READ, Mode::Level),
        |_, source, state| {
            let mut bytes = [0_u8; 32];
            let mut stop = false;
            loop {
                match unsafe { source.get_mut() }.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(n) => {
                        for &byte in &bytes[..n] {
                            if byte == libc::SIGCHLD as u8 {
                                CHILD_EXITED.store(true, Ordering::Release);
                            } else {
                                stop = true;
                            }
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
            if stop {
                state.loop_signal.stop();
                Ok(PostAction::Remove)
            } else {
                Ok(PostAction::Continue)
            }
        },
    );
    if let Err(error) = result {
        reset();
        return Err(error.into());
    }
    Ok(())
}

/// Restore defaults and close the signal-pipe writer after the event loop exits.
pub fn reset() {
    SIGCHLD_INSTALLED.store(false, Ordering::Release);
    CHILD_EXITED.store(true, Ordering::Release);
    let fd = SIGNAL_WRITE_FD.swap(-1, Ordering::SeqCst);
    if fd >= 0 {
        unsafe {
            libc::close(fd);
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGCHLD, libc::SIG_DFL);
        }
    }
}

fn install_handler(signal: libc::c_int) {
    unsafe {
        libc::signal(signal, request_shutdown as *const () as libc::sighandler_t);
    }
}

fn install_sigchld_handler() {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_sigchld as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART | libc::SA_NOCLDSTOP;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut());
    }
}

extern "C" fn on_sigchld(_signal: libc::c_int) {
    CHILD_EXITED.store(true, Ordering::Release);
    let fd = SIGNAL_WRITE_FD.load(Ordering::SeqCst);
    if fd < 0 {
        return;
    }
    let byte = [libc::SIGCHLD as u8];
    unsafe {
        #[cfg(target_os = "linux")]
        let saved_errno = *libc::__errno_location();
        let _ = libc::write(fd, byte.as_ptr().cast(), byte.len());
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = saved_errno;
        }
    }
}

extern "C" fn request_shutdown(signal: libc::c_int) {
    let fd = SIGNAL_WRITE_FD.load(Ordering::SeqCst);
    if fd < 0 {
        return;
    }
    let byte = [signal as u8];
    unsafe {
        let _ = libc::write(fd, byte.as_ptr().cast(), byte.len());
    }
}
