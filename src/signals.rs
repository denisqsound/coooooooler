//! Turns termination signals into a readable file descriptor.
//!
//! Both the app and the helper have to hand the fans back to macOS before they
//! go away. Almost nothing is allowed inside a signal handler, so the handler
//! only writes one byte to a pipe and the regular code reacts to it.

use anyhow::{Context, Result};
use std::{
    os::fd::RawFd,
    sync::atomic::{AtomicI32, Ordering},
};

static WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn forward_to_pipe(_signal: libc::c_int) {
    let fd = WRITE_FD.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    // SAFETY: `write` is async-signal-safe, and errno is restored so that the
    // interrupted code never sees a value it did not cause.
    unsafe {
        let errno = libc::__error();
        let saved = *errno;
        libc::write(fd, b"x".as_ptr().cast(), 1);
        *errno = saved;
    }
}

/// Installs handlers for SIGTERM, SIGINT and SIGHUP and returns a descriptor
/// that becomes readable once one of them arrives. Call it once per process.
pub fn termination_fd() -> Result<RawFd> {
    let mut fds = [0; 2];
    // SAFETY: `fds` is a valid array of two descriptors.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("failed to create signal pipe");
    }
    for fd in fds {
        // Child processes such as osascript must not inherit the pipe.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    WRITE_FD.store(fds[1], Ordering::Relaxed);

    let handler: extern "C" fn(libc::c_int) = forward_to_pipe;
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only performs async-signal-safe work.
        if unsafe { libc::signal(signal, handler as libc::sighandler_t) } == libc::SIG_ERR {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("failed to install handler for signal {signal}"));
        }
    }

    Ok(fds[0])
}

/// Blocks until a termination signal arrives.
pub fn wait_for_termination(fd: RawFd) {
    let mut byte = 0_u8;
    loop {
        // SAFETY: reads one byte into a valid buffer.
        let read = unsafe { libc::read(fd, (&raw mut byte).cast(), 1) };
        if read >= 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return;
        }
    }
}
