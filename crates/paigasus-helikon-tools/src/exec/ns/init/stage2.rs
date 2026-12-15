//! Stage 2: PID 1 of the new PID namespace.

use std::ffi::{CStr, CString, OsStr};
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::super::channel::{os_error, InitChannel};
use super::super::dup_high;
use super::super::protocol::{
    encode_status, Failed, InitConfig, InitMsg, ProbeReply, ProbeWire, Ready,
};
use super::super::seccomp;
use super::super::step::{SandboxStep, StepError};
use super::checks;
use super::harden::{
    apply_child_limits, cannot_start, drop_caps, landlock, no_new_privs, nproc_scoped, CANNOT_START,
};
use super::mounts::build_root;
use super::{close_from, exit, fail, reset_signals, say, wait_for, CONTROL_FD, FAILED};

/// The host name in the sandbox.
const HOSTNAME: &str = "sandbox";
/// The number of the relay listener after step 16.
const LISTENER_FD: RawFd = 4;
/// The number of the status pipe after step 16.
const STATUS_FD: RawFd = 5;

/// Complete the sandbox, run the command and report its status.
///
/// `channel` uses [`CONTROL_FD`]. The caller closed the read end of the status pipe.
pub(super) fn run(config: &InitConfig, mut channel: InitChannel, status_w: OwnedFd) -> ! {
    // step 1. Stage 1 has one thread, so this signal comes exactly when stage 1 ends.
    // SAFETY: `PR_SET_PDEATHSIG` reads only its integer arguments.
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) } != 0 {
        let e = StepError::os(SandboxStep::UserNamespace, "PR_SET_PDEATHSIG");
        fail(&mut channel, e);
    }
    // Stage 1 can be dead already. It has the only read end, so this fails with `EPIPE` then.
    if write_all(&status_w, &[0]).is_err() {
        exit(FAILED);
    }

    let Setup {
        command,
        listener,
        status_w,
        ready,
    } = match complete(config, status_w) {
        Ok(setup) => setup,
        Err(e) => fail(&mut channel, e),
    };

    // step 21
    if let Err(e) = channel.send(&InitMsg::Ready(ready), Some(listener.as_fd())) {
        fail(&mut channel, e);
    }
    drop(listener);

    // step 22. The command starts only after the worker accepted the listener.
    if channel.recv_go().is_err() {
        exit(FAILED);
    }
    drop(channel);

    // All setup steps are done here, for a probe and for a command.
    match &config.probe {
        Some(probe) => run_probe(config, probe, ready.tcp_port_rule, &command, &status_w),
        None => run_command(config, &command, &status_w),
    }
}

/// The result of the steps before `Ready`.
struct Setup {
    command: CommandLine,
    listener: OwnedFd,
    status_w: OwnedFd,
    ready: Ready,
}

/// Steps 2 to 20.
fn complete(config: &InitConfig, status_w: OwnedFd) -> Result<Setup, StepError> {
    // Before `Ready`, so that a bad string is a setup failure.
    let command = CommandLine::new(config)?;
    // step 2
    // SAFETY: the pointer and the length describe `HOSTNAME`.
    if unsafe { libc::sethostname(HOSTNAME.as_ptr().cast(), HOSTNAME.len()) } != 0 {
        return Err(StepError::os(SandboxStep::Hostname, "sethostname"));
    }
    // steps 3 to 12
    let root = build_root(config)?;
    // step 13
    loopback_up()?;
    // step 14
    let listener = listen(config)?;
    // step 15
    std::env::set_current_dir("/workspace")
        .map_err(|e| os_error(SandboxStep::WorkspaceBind, "chdir to the workspace", &e))?;
    // step 16
    let (listener, status_w) = arrange_fds(listener, status_w)
        .map_err(|e| os_error(SandboxStep::CloseFds, "cannot arrange the fds", &e))?;
    // Before the restrictions, so that a filter that does not compile changes nothing.
    let (filter_a, filter_b) = (seccomp::filter_a()?, seccomp::filter_b());
    // step 17
    drop_caps()?;
    // step 18
    no_new_privs()?;
    // step 19
    let rules = landlock(config.listener_port)?;
    // step 20. This is the last one, because it forbids calls that the other steps need.
    seccomp::install(&filter_a, &filter_b)?;
    Ok(Setup {
        command,
        listener,
        status_w,
        ready: Ready {
            proc_available: root.proc_available,
            landlock_abi: rules.abi,
            tcp_port_rule: rules.tcp_port_rule,
            nproc_scoped: nproc_scoped(),
        },
    })
}

/// Bring the interface `lo` up. The kernel then gives it the address 127.0.0.1.
fn loopback_up() -> Result<(), StepError> {
    let step = SandboxStep::Loopback;
    // SAFETY: `socket` has no memory-safety preconditions.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(StepError::os(step, "socket"));
    }
    // SAFETY: the call gave a new fd that nothing else owns.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: all-zero bytes are a valid `ifreq`.
    let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
    for (to, from) in request.ifr_name.iter_mut().zip(b"lo") {
        *to = *from as libc::c_char;
    }
    // The type of the request number is different in musl, hence `as _`.
    // SAFETY: `request` is a valid `ifreq` with a terminated name, and it lives during both
    // calls. After the first call, `ifru_flags` is the active field.
    unsafe {
        if libc::ioctl(
            socket.as_raw_fd(),
            libc::SIOCGIFFLAGS as _,
            &raw mut request,
        ) != 0
        {
            return Err(StepError::os(step, "SIOCGIFFLAGS"));
        }
        request.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
        if libc::ioctl(
            socket.as_raw_fd(),
            libc::SIOCSIFFLAGS as _,
            &raw const request,
        ) != 0
        {
            return Err(StepError::os(step, "SIOCSIFFLAGS"));
        }
    }
    Ok(())
}

/// Make the relay listener on `127.0.0.1`, without `SO_REUSEPORT`.
fn listen(config: &InitConfig) -> Result<OwnedFd, StepError> {
    let step = SandboxStep::Listener;
    // SAFETY: `socket` has no memory-safety preconditions.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(StepError::os(step, "socket"));
    }
    // SAFETY: the call gave a new fd that nothing else owns.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: all-zero bytes are a valid `sockaddr_in`.
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = config.listener_port.to_be();
    addr.sin_addr.s_addr = u32::from(Ipv4Addr::LOCALHOST).to_be();
    let len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: the pointer and the length describe `addr`.
    if unsafe { libc::bind(socket.as_raw_fd(), (&raw const addr).cast(), len) } != 0 {
        return Err(StepError::os(step, "bind"));
    }
    let backlog = libc::c_int::try_from(config.max_relay_connections).unwrap_or(libc::c_int::MAX);
    // SAFETY: `listen` has no memory-safety preconditions.
    if unsafe { libc::listen(socket.as_raw_fd(), backlog) } != 0 {
        return Err(StepError::os(step, "listen"));
    }
    Ok(socket)
}

/// Move the two fds to [`LISTENER_FD`] and [`STATUS_FD`], and close every other fd from 4.
///
/// The control socket has its number already. Every fd that stays gets close-on-exec.
fn arrange_fds(listener: OwnedFd, status_w: OwnedFd) -> io::Result<(OwnedFd, OwnedFd)> {
    // `dup3` refuses equal numbers, so only set the flag.
    // SAFETY: `F_SETFD` takes an integer. The channel owns the open `CONTROL_FD`.
    if unsafe { libc::fcntl(CONTROL_FD, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // A source can have the number of a target. So move both away before the first `dup3`.
    let (high_listener, high_status) = (dup_high(&listener)?, dup_high(&status_w)?);
    drop(listener);
    drop(status_w);
    // `close_from` closes these two, so nothing may own them then.
    for (from, to) in [
        (high_listener.into_raw_fd(), LISTENER_FD),
        (high_status.into_raw_fd(), STATUS_FD),
    ] {
        // SAFETY: `dup3` closes `to`. That is the lifeline of stage 1, whose owner in this copy
        // of the process never runs again, or a number that this function made free.
        if unsafe { libc::dup3(from, to, libc::O_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    close_from(STATUS_FD + 1)?;
    // SAFETY: `dup3` made both fds, and nothing else owns them.
    Ok(unsafe {
        (
            OwnedFd::from_raw_fd(LISTENER_FD),
            OwnedFd::from_raw_fd(STATUS_FD),
        )
    })
}

/// The strings for `execve`.
struct CommandLine {
    command: CString,
    /// The whole environment, as `name=value`.
    env: Vec<CString>,
}

impl CommandLine {
    fn new(config: &InitConfig) -> Result<Self, StepError> {
        let bad = |_| StepError::new(SandboxStep::Protocol, "a command string has a NUL byte");
        let env = config.fixed_env.iter().map(|(name, value)| {
            CString::new([name.as_slice(), b"=", value.as_slice()].concat()).map_err(bad)
        });
        Ok(Self {
            command: CString::new(config.command.as_slice()).map_err(bad)?,
            env: env.collect::<Result<_, _>>()?,
        })
    }

    /// Call `last_step`, and then replace this process with the shell. It returns only an error.
    ///
    /// `last_step` can set a small memory limit, so nothing after it may allocate.
    fn exec(&self, last_step: impl FnOnce()) -> io::Error {
        fn pointers<'a>(strings: impl Iterator<Item = &'a CStr>) -> Vec<*const libc::c_char> {
            strings
                .map(CStr::as_ptr)
                .chain([std::ptr::null()])
                .collect()
        }
        let args = pointers([c"sh", c"-c", &self.command].into_iter());
        let env = pointers(self.env.iter().map(CString::as_c_str));
        last_step();
        // SAFETY: both arrays end with a null pointer, and all strings live during the call.
        unsafe { libc::execve(c"/bin/sh".as_ptr(), args.as_ptr(), env.as_ptr()) };
        io::Error::last_os_error()
    }
}

/// Start the command, reap all children, and write the status record when the command ends.
fn run_command(config: &InitConfig, command: &CommandLine, status_w: &OwnedFd) -> ! {
    // step 23
    let child = start(config, command).unwrap_or_else(|e| {
        say(format_args!("cannot start the command: {e}"));
        finish(status_w, 0, CANNOT_START)
    });
    // step 24
    let Ok(status) = reap_until(child) else {
        exit(FAILED)
    };
    if libc::WIFSIGNALED(status) {
        finish(status_w, 1, libc::WTERMSIG(status));
    }
    finish(status_w, 0, libc::WEXITSTATUS(status))
}

/// Do the checks of the probe, and write the reply to stdout. The command is the last check.
fn run_probe(
    config: &InitConfig,
    probe: &ProbeWire,
    tcp_port_rule: bool,
    command: &CommandLine,
    status_w: &OwnedFd,
) -> ! {
    let reply: ProbeReply = checks::run_all(
        config.listener_port,
        Path::new(OsStr::from_bytes(&probe.canary)),
        tcp_port_rule,
        || start(config, command).and_then(reap_until),
    )
    .map_err(Failed::from);
    let written = serde_json::to_string(&reply)
        .map_err(io::Error::from)
        .and_then(|line| writeln!(io::stdout(), "{line}"));
    if let Err(e) = written {
        say(format_args!("cannot write the probe reply: {e}"));
        exit(FAILED);
    }
    finish(status_w, 0, i32::from(reply.is_err()))
}

/// Start the command in a child process, with its limits.
fn start(config: &InitConfig, command: &CommandLine) -> io::Result<libc::pid_t> {
    // SAFETY: this process has one thread, so the child is a complete copy.
    let child = unsafe { libc::fork() };
    if child < 0 {
        return Err(io::Error::last_os_error());
    }
    if child == 0 {
        // Without its own session, the command shares the process group with stage 1 and can stop
        // it with `kill(0, SIGSTOP)`. A stopped stage 1 does not see that the worker crashed, and
        // the sandbox stays alive.
        // SAFETY: `setsid` has no preconditions.
        if unsafe { libc::setsid() } == -1 {
            cannot_start("setsid", &io::Error::last_os_error());
        }
        reset_signals();
        // This also closes the status pipe of this copy of the process.
        let e = command.exec(|| {
            apply_child_limits(&config.rlimits, config.max_processes, config.max_open_files)
        });
        cannot_start("execve", &e);
    }
    Ok(child)
}

/// Reap all children until `child` ends, and give its wait status.
fn reap_until(child: libc::pid_t) -> io::Result<libc::c_int> {
    loop {
        let (pid, status) = wait_for(-1)?;
        if pid == child {
            return Ok(status);
        }
    }
}

/// Write the status record and end. The kernel then ends every process of the namespace.
fn finish(status_w: &OwnedFd, kind: u8, value: i32) -> ! {
    // Stage 1 can be gone. Nobody needs the record then.
    let _ = write_all(status_w, &encode_status(kind, value));
    exit(0)
}

/// Write a few bytes to the status pipe. A pipe takes them in one piece.
fn write_all(fd: &OwnedFd, bytes: &[u8]) -> io::Result<()> {
    loop {
        // SAFETY: the pointer and the length describe `bytes`.
        let n = unsafe { libc::write(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        if n >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}
