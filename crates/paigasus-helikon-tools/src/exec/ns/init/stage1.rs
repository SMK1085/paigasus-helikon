//! Stage 1: the process that the worker starts. It stays outside the new PID namespace.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

use super::super::channel::{os_error, socket_option, InitChannel};
use super::super::fd_pair;
use super::super::protocol::{validate_status, Hello, InitConfig, StatusRecord};
use super::super::step::{SandboxStep, StepError};
use super::{
    close_from, exit, fail, reset_signals, say, stage2, wait_for, CONTROL_FD, FAILED, LIFELINE_FD,
};

/// The uid and the gid of the command.
const INNER_ID: u32 = 1000;
/// The six namespaces of the sandbox.
const NAMESPACES: libc::c_int = libc::CLONE_NEWUSER
    | libc::CLONE_NEWNS
    | libc::CLONE_NEWNET
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWUTS
    | libc::CLONE_NEWPID;

/// Run stage 1. In the forked child, it runs stage 2.
pub(super) fn run() -> ! {
    // step 1
    let (control, lifeline) = match check_start() {
        Ok(fds) => fds,
        Err(why) => {
            say(why);
            exit(FAILED)
        }
    };
    reset_signals();
    // SAFETY: the call changes only the signal state of this process.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };

    let mut channel = InitChannel::new(control);
    // steps 2 to 5
    let config = match prepare(&mut channel) {
        Ok(config) => config,
        Err(e) => fail(&mut channel, e),
    };

    // This process has one thread and no child yet. The command gets its own limit in stage 2.
    if let Err(e) = raise_nofile() {
        fail(&mut channel, e);
    }

    // step 6
    let (status_r, status_w) = match status_pipe() {
        Ok(ends) => ends,
        Err(e) => fail(&mut channel, e),
    };
    // SAFETY: this process has one thread (`unshare` refuses `CLONE_NEWUSER` for more), so the
    // child is a complete copy and no lock is held.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        let e = StepError::os(SandboxStep::UserNamespace, "cannot fork stage 2");
        fail(&mut channel, e);
    }
    if pid == 0 {
        // Stage 2 finds out that stage 1 is gone by `EPIPE`. So it must not hold a read end.
        drop(status_r);
        stage2::run(&config, channel, status_w);
    }

    // step 7. There is no `PR_SET_PDEATHSIG` here: it fires when the worker thread that spawned
    // this process ends, and such a thread can end while the command runs. The lifeline is exact.
    drop(channel);
    drop(status_w);
    supervise(pid, status_r, lifeline)
}

/// Check how this process was started, and take the control socket and the lifeline.
fn check_start() -> Result<(OwnedFd, OwnedFd), String> {
    // SAFETY: `getauxval` has no preconditions.
    if unsafe { libc::getauxval(libc::AT_SECURE) } != 0 {
        return Err("a setuid or file-capability start is refused".into());
    }
    // SAFETY: nothing closes the number during the use. If it is not open, the calls only fail.
    let control = unsafe { BorrowedFd::borrow_raw(CONTROL_FD) };
    let is = |option, want| socket_option(control, option).is_ok_and(|got| got == want);
    if !is(libc::SO_DOMAIN, libc::AF_UNIX) || !is(libc::SO_TYPE, libc::SOCK_STREAM) {
        return Err(
            "fd 3 is not the control socket; only the sandbox backend can start this".into(),
        );
    }
    // SAFETY: `F_GETFD` has no argument, and it only fails for a number that is not open.
    if unsafe { libc::fcntl(LIFELINE_FD, libc::F_GETFD) } < 0 {
        return Err("fd 4 is not the lifeline".into());
    }
    // An fd of the worker without close-on-exec must not stay open in the sandbox.
    close_from(LIFELINE_FD + 1).map_err(|e| format!("cannot close the other fds: {e}"))?;
    // SAFETY: both numbers are open (checked above), and nothing else in this process owns them.
    Ok(unsafe {
        (
            OwnedFd::from_raw_fd(CONTROL_FD),
            OwnedFd::from_raw_fd(LIFELINE_FD),
        )
    })
}

/// Get the configuration, and make the namespaces.
fn prepare(channel: &mut InitChannel) -> Result<InitConfig, StepError> {
    // step 2
    let no_core = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the pointer is to a valid `rlimit`.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &raw const no_core) } != 0 {
        say("cannot set RLIMIT_CORE");
        exit(FAILED);
    }
    channel.send(&Hello::current(), None)?;
    let config = channel.recv_config()?;

    // Before `unshare`: after it, the ids are not mapped and read as 65534.
    // SAFETY: both calls have no preconditions.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    if (uid, gid) != (config.outer_uid, config.outer_gid) {
        return Err(StepError::new(
            SandboxStep::IdMap,
            format!(
                "this process has the ids {uid}:{gid}, and the configuration has {}:{}",
                config.outer_uid, config.outer_gid
            ),
        ));
    }

    // step 3
    // SAFETY: `unshare` changes only this process.
    if unsafe { libc::unshare(NAMESPACES) } != 0 {
        let e = io::Error::last_os_error();
        let detail = if e.raw_os_error() == Some(libc::EINVAL) {
            let threads = std::fs::read_dir("/proc/self/task").map_or(0, Iterator::count);
            format!(
                "unshare EINVAL: a thread started before run_sandbox_init_if_requested \
                 ({threads} threads)"
            )
        } else {
            format!("unshare: {e}")
        };
        return Err(StepError {
            step: SandboxStep::UserNamespace,
            errno: e.raw_os_error(),
            detail,
        });
    }

    // step 4
    write_proc("/proc/self/setgroups", "deny")?;
    write_proc("/proc/self/uid_map", &format!("{INNER_ID} {uid} 1"))?;
    write_proc("/proc/self/gid_map", &format!("{INNER_ID} {gid} 1"))?;

    // step 5. After the maps: the map files of a process that is not dumpable belong to the outer
    // root, so this process could not write them.
    // SAFETY: `PR_SET_DUMPABLE` reads only its integer arguments.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        return Err(StepError::os(SandboxStep::IdMap, "PR_SET_DUMPABLE"));
    }
    Ok(config)
}

/// The kernel takes an id map only as one `write` call.
fn write_proc(path: &str, text: &str) -> Result<(), StepError> {
    OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|e| os_error(SandboxStep::IdMap, path, &e))
}

/// Raise the soft `RLIMIT_NOFILE` to the hard limit, so the relay can hold many connections.
fn raise_nofile() -> Result<(), StepError> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    let os_err = || {
        let e = io::Error::last_os_error();
        os_error(SandboxStep::UserNamespace, "raise RLIMIT_NOFILE", &e)
    };
    // SAFETY: `limit` is a valid buffer.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return Err(os_err());
    }
    limit.rlim_cur = limit.rlim_max;
    // SAFETY: the pointer is to a valid `rlimit`.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) } != 0 {
        return Err(os_err());
    }
    Ok(())
}

/// Make the pipe for the start byte and the status record. It gives the read end first.
fn status_pipe() -> Result<(OwnedFd, OwnedFd), StepError> {
    // SAFETY: `fd_pair` gives a place for two fds.
    fd_pair(|fds| unsafe { libc::pipe2(fds, libc::O_CLOEXEC) })
        .map_err(|e| os_error(SandboxStep::UserNamespace, "status pipe", &e))
}

/// Wait for the end of stage 2 or of the worker, and end in the same way as the command.
///
/// When the lifeline closes, stage 1 kills PID 1 and reaps it before it exits. The kernel frees
/// the pid of each other process of the namespace before PID 1 becomes a zombie. So the exit of
/// stage 1 tells the worker that no process of the sandbox exists. The lifeline branch writes no
/// line: stage 1 shares the stderr pipe of the command, and a timeout is not a failure of the init.
fn supervise(stage2: libc::pid_t, status_r: OwnedFd, lifeline: OwnedFd) -> ! {
    // Stage 2 is not reaped yet, so its pid cannot belong to another process.
    let kill_and_exit = || -> ! {
        // SAFETY: `kill` has no memory-safety preconditions.
        unsafe { libc::kill(stage2, libc::SIGKILL) };
        // An error here means that no child is left to wait for. The exit is correct then too.
        let _ = wait_for(stage2);
        exit(FAILED)
    };
    let fail = |why: &str| -> ! {
        say(why);
        kill_and_exit()
    };

    // SAFETY: the call has only integer arguments.
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, stage2, 0) } as RawFd;
    if pidfd < 0 {
        fail("pidfd_open failed");
    }

    // step 8
    loop {
        // The kernel reports a closed lifeline (`POLLHUP`) without a request.
        let mut fds =
            [(lifeline.as_raw_fd(), 0), (pidfd, libc::POLLIN)].map(|(fd, events)| libc::pollfd {
                fd,
                events,
                revents: 0,
            });
        // SAFETY: the pointer and the length describe `fds`.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            fail("poll failed");
        }
        if fds[1].revents != 0 {
            break;
        }
        if fds[0].revents != 0 {
            // The worker is gone, or it ends the sandbox after a timeout.
            kill_and_exit();
        }
    }

    // step 9
    let Ok((_, wait_status)) = wait_for(stage2) else {
        exit(FAILED)
    };
    // All writers are gone: the kernel ends each process of the namespace before its PID 1.
    let mut bytes = Vec::new();
    let _ = std::fs::File::from(status_r)
        .take(16)
        .read_to_end(&mut bytes);
    match bytes.get(1..) {
        // The first byte is the start byte. A status record follows it.
        Some(record @ [_, ..]) => match validate_status(record) {
            StatusRecord::Exited(code) => exit(code.into()),
            StatusRecord::Signaled(signal) => die_by(signal),
        },
        // Something killed PID 1.
        _ if libc::WIFSIGNALED(wait_status) => die_by(libc::SIGKILL),
        // Stage 2 failed before it had a status.
        _ => exit(FAILED),
    }
}

/// End this process with `signal`, so that the worker sees a signal death.
fn die_by(signal: libc::c_int) -> ! {
    // SAFETY: the calls change only the signal state of this process, and `set` is a valid place
    // for a signal set.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        libc::sigaddset(&raw mut set, signal);
        libc::signal(signal, libc::SIG_DFL);
        libc::sigprocmask(libc::SIG_UNBLOCK, &raw const set, std::ptr::null_mut());
        libc::raise(signal);
    }
    // The default action of some signals is "ignore".
    exit(FAILED)
}
