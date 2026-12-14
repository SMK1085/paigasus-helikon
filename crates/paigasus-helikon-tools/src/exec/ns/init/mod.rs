//! The sandbox init: the host binary, started again by the worker.
//!
//! Stage 1 makes the namespaces and then waits outside them. Stage 2 is PID 1 of the new PID
//! namespace. It completes the sandbox, starts the command and reaps the children. Both have one
//! thread, so ordinary Rust is safe here, also after `fork`.

mod checks;
mod harden;
mod mounts;
mod stage1;
mod stage2;

use std::fmt::Display;
use std::io::{self, Write};
use std::os::fd::RawFd;

use super::channel::InitChannel;
use super::protocol::{Failed, InitMsg};
use super::step::StepError;

/// The number of the control socket in the init process.
pub(crate) const CONTROL_FD: RawFd = 3;
/// The number of the lifeline pipe in stage 1. It reads EOF when the worker is gone.
pub(crate) const LIFELINE_FD: RawFd = 4;
/// The exit code of an init that failed.
const FAILED: libc::c_int = 125;

/// Run the init. The caller checked `argv[1]`.
pub(crate) fn main() -> ! {
    exit_on_panic();
    #[cfg(test)]
    tests::panic_on_request();
    stage1::run()
}

/// End the process on a panic, in stage 1, in stage 2 and in the command child.
///
/// Without this, a panic could unwind into the `main` of the host, also in a forked child.
fn exit_on_panic() {
    std::panic::set_hook(Box::new(|info| {
        match info.location() {
            Some(at) => say(format_args!("panic at {at}")),
            None => say("panic"),
        }
        exit(FAILED)
    }));
}

/// End the process at once. The exit handlers of the host do not run.
fn exit(code: libc::c_int) -> ! {
    // SAFETY: `_exit` has no preconditions.
    unsafe { libc::_exit(code) }
}

/// Write one line to stderr. It ignores an error, because stderr can be a closed pipe.
///
/// This allocates nothing itself. It cuts a line that is longer than the buffer.
fn say(line: impl Display) {
    let mut buffer = [0u8; 512];
    let mut rest = &mut buffer[..];
    // The only error is a full buffer.
    let _ = write!(rest, "helikon sandbox init: {line}");
    // Keep a place for the end of the line.
    let free = rest.len().max(1);
    let end = buffer.len() - free;
    buffer[end] = b'\n';
    // SAFETY: the pointer and the length describe the start of `buffer`.
    unsafe { libc::write(libc::STDERR_FILENO, buffer.as_ptr().cast(), end + 1) };
}

/// Tell the worker about a failed step, and exit.
fn fail(channel: &mut InitChannel, error: StepError) -> ! {
    // The worker can be gone. There is nothing else to do then.
    let _ = channel.send(&InitMsg::Failed(Failed::from(error)), None);
    exit(FAILED)
}

/// Set every signal to its default action and unblock all signals.
///
/// A program keeps the ignored and the blocked signals of the process that started it.
fn reset_signals() {
    // SAFETY: the calls change only the signal state of this process. They fail for `SIGKILL`,
    // `SIGSTOP` and the signals that libc keeps for itself, and nobody can change those.
    unsafe {
        for signal in 1..=64 {
            libc::signal(signal, libc::SIG_DFL);
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &raw const none, std::ptr::null_mut());
    }
}

/// Close every fd from `first`. Nothing may own one of them.
fn close_from(first: RawFd) -> io::Result<()> {
    // SAFETY: the call has only integer arguments. The caller owns no fd in the range.
    let rc = unsafe { libc::syscall(libc::SYS_close_range, first, libc::c_uint::MAX, 0) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// `waitpid` without options, again after a signal. It gives the pid and the status.
fn wait_for(pid: libc::pid_t) -> io::Result<(libc::pid_t, libc::c_int)> {
    let mut status = 0;
    loop {
        // SAFETY: `status` is a valid place for the result.
        let got = unsafe { libc::waitpid(pid, &raw mut status, 0) };
        if got >= 0 {
            return Ok((got, status));
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHILD: &str = "HELIKON_TEST_INIT_PANIC";

    /// `main` calls this only in the unit test build.
    pub(super) fn panic_on_request() {
        if std::env::var_os(CHILD).is_some() {
            panic!("a secret");
        }
    }

    /// Starts the test binary again for this one test. The child runs the real `main`, and the
    /// hook that `main` installs must end it.
    #[test]
    fn a_panic_exits_with_125() {
        if std::env::var_os(CHILD).is_some() {
            let _ = std::panic::catch_unwind(|| main());
            exit(0);
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("exec::ns::init::tests::a_panic_exits_with_125")
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.starts_with("helikon sandbox init: panic at "),
            "{stderr}"
        );
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
    }
}
