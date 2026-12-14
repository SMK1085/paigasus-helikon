//! The checks of the probe. PID 1 runs them in the place of the command, after all setup steps.
//!
//! Each check passes only for the exact result that the restriction gives. Another error is a
//! failure, because something else refused the call then.

use std::ffi::{CStr, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::super::channel::os_error;
use super::super::protocol::ProbeOutcome;
use super::super::step::{SandboxStep, StepError};
use super::exit;

/// An address of TEST-NET-1 (RFC 5737). No host has it.
const PUBLIC: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
/// The highest interface index of [`check_loopback_only`]. Each new network namespace counts from 1,
/// and only the kernel adds interfaces to this one.
const MAX_INTERFACE: libc::c_int = 64;
/// The most time for one read or write of [`check_relay_round_trip`].
const RELAY_TIMEOUT: Duration = Duration::from_secs(10);
/// A directory of the test image with its own writable mount. Other images do not have it.
const SUB_MOUNT: &str = "/helper/rw";

/// Run all checks. The first failure ends them.
///
/// `port` is the port of the relay listener, and `canary` is an outer file. `run_shell` runs
/// `exit 0` in the same way as a command, and gives the wait status.
pub(super) fn run_all(
    port: u16,
    canary: &Path,
    tcp_port_rule: bool,
    run_shell: impl FnOnce() -> io::Result<libc::c_int>,
) -> Result<ProbeOutcome, StepError> {
    let down_interfaces = check_loopback_only()?;
    check_public_unreachable(port)?;
    if tcp_port_rule {
        check_other_port_denied(port)?;
    }
    check_outer_path_hidden(canary)?;
    check_root_read_only()?;
    check_landlock_fs()?;
    check_clone_newuser_denied()?;
    check_unshare_denied()?;
    check_clone3_enosys()?;
    check_relay_round_trip(port)?;
    check_exec(run_shell)?;
    Ok(ProbeOutcome { down_interfaces })
}

/// `lo` is up, and no other interface is up or has an IPv4 address. It gives the other interfaces.
///
/// The index limit and the IPv4 limit are in the public documentation. A complete list and the IPv6
/// addresses need netlink, which the filter refuses here, or `/proc`, which can be absent.
///
/// The kernel adds tunnel devices such as `tunl0` to each new network namespace. They are down.
fn check_loopback_only() -> Result<Vec<String>, StepError> {
    let step = SandboxStep::CheckLoopbackOnly;
    // SAFETY: `socket` has no memory-safety preconditions.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(StepError::os(step, "socket"));
    }
    // SAFETY: the call gave a new fd that nothing else owns.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    let ask = |what: libc::c_ulong, request: &mut libc::ifreq| {
        // SAFETY: `request` is a valid `ifreq`, which each of the three requests reads and writes.
        ok_or_errno(unsafe { libc::ioctl(socket.as_raw_fd(), what as _, &raw mut *request) })
    };

    let mut lo_is_up = false;
    let mut others = Vec::new();
    for index in 1..=MAX_INTERFACE {
        // SAFETY: all-zero bytes are a valid `ifreq`.
        let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
        request.ifr_ifru.ifru_ifindex = index;
        match ask(libc::SIOCGIFNAME, &mut request) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(libc::ENODEV) => continue,
            Err(e) => return Err(os_error(step, "SIOCGIFNAME", &e)),
        }
        // SAFETY: the kernel writes a name with a terminating NUL byte.
        let name = unsafe { CStr::from_ptr(request.ifr_name.as_ptr()) };
        let name = name.to_string_lossy().into_owned();
        ask(libc::SIOCGIFFLAGS, &mut request)
            .map_err(|e| os_error(step, &format!("SIOCGIFFLAGS of {name}"), &e))?;
        // SAFETY: after this request, `ifru_flags` is the active field.
        let flags = libc::c_int::from(unsafe { request.ifr_ifru.ifru_flags });
        let is_up = flags & libc::IFF_UP != 0;
        if name == "lo" {
            lo_is_up = is_up;
            continue;
        }
        if is_up {
            return Err(StepError::new(step, format!("the interface {name} is up")));
        }
        refused(
            step,
            &format!("SIOCGIFADDR of {name}"),
            ask(libc::SIOCGIFADDR, &mut request),
            libc::EADDRNOTAVAIL,
        )?;
        others.push(name);
    }
    if !lo_is_up {
        return Err(StepError::new(step, "the interface lo is not up"));
    }
    Ok(others)
}

/// There is no route to a public address.
///
/// The port is the one that Landlock permits, so that only the missing route can refuse this.
fn check_public_unreachable(port: u16) -> Result<(), StepError> {
    let step = SandboxStep::CheckPublicUnreachable;
    let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    // SAFETY: `socket` has no memory-safety preconditions.
    let fd = unsafe { libc::socket(libc::AF_INET, kind, 0) };
    if fd < 0 {
        return Err(StepError::os(step, "socket"));
    }
    // SAFETY: the call gave a new fd that nothing else owns.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: all-zero bytes are a valid `sockaddr_in`.
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = port.to_be();
    addr.sin_addr.s_addr = u32::from(PUBLIC).to_be();
    let len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // Without a route, the call fails at once. `EINPROGRESS` means that there is a route, and then
    // the answer of the network does not matter. So this never waits.
    // SAFETY: the pointer and the length describe `addr`.
    let rc = unsafe { libc::connect(socket.as_raw_fd(), (&raw const addr).cast(), len) };
    refused(
        step,
        &format!("connect to {PUBLIC}:{port}"),
        ok_or_errno(rc),
        libc::ENETUNREACH,
    )
}

/// Landlock refuses a TCP connect to each port but `port`.
fn check_other_port_denied(port: u16) -> Result<(), StepError> {
    let other = other_port(port);
    refused(
        SandboxStep::CheckOtherPortDenied,
        &format!("connect to 127.0.0.1:{other}"),
        TcpStream::connect((Ipv4Addr::LOCALHOST, other)),
        libc::EACCES,
    )
}

/// A port next to `port`.
fn other_port(port: u16) -> u16 {
    port.checked_add(1).unwrap_or(port - 1)
}

/// An outer file does not exist here. `canary` is an absolute path.
fn check_outer_path_hidden(canary: &Path) -> Result<(), StepError> {
    // An old root that is still mounted is on top of the new root. Only `/..` goes there.
    let above = [OsStr::new("/.."), canary.as_os_str()].map(OsStrExt::as_bytes);
    let above = PathBuf::from(OsStr::from_bytes(&above.concat()));
    for path in [canary, &above] {
        refused(
            SandboxStep::CheckOuterPathHidden,
            &format!("stat `{}`", path.display()),
            fs::symlink_metadata(path),
            libc::ENOENT,
        )?;
    }
    Ok(())
}

/// The root is read-only, and also the sub-mount of the test image. Nothing checks the sub-mounts
/// of other images.
fn check_root_read_only() -> Result<(), StepError> {
    let step = SandboxStep::CheckRootReadOnly;
    let name = format!("probe-{:032x}", u128::from_ne_bytes(nonce(step)?));
    let mut dirs = vec![Path::new("/")];
    if is_dir(step, Path::new(SUB_MOUNT))? {
        dirs.push(Path::new(SUB_MOUNT));
    }
    for dir in dirs {
        let path = dir.join(&name);
        let made = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path);
        if made.is_ok() {
            // Do not leave a file in the image.
            let _ = fs::remove_file(&path);
        }
        // Landlock also refuses this, but with `EACCES`.
        let what = format!("create `{}`", path.display());
        refused(step, &what, made, libc::EROFS)?;
    }
    Ok(())
}

/// Whether `path` is a directory, and not a symlink to one. Another image can have a file at
/// `path` or at its parent.
fn is_dir(step: SandboxStep, path: &Path) -> Result<bool, StepError> {
    match fs::symlink_metadata(path) {
        Ok(found) => Ok(found.is_dir()),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => Ok(false),
        Err(e) => Err(os_error(step, &format!("stat `{}`", path.display()), &e)),
    }
}

/// Landlock refuses a write to a device that has no rule. The mount and the mode permit it.
fn check_landlock_fs() -> Result<(), StepError> {
    refused(
        SandboxStep::CheckLandlockFs,
        "open `/dev/urandom` for writing",
        OpenOptions::new().write(true).open("/dev/urandom"),
        libc::EACCES,
    )
}

/// Filter A refuses `clone` with a namespace flag.
fn check_clone_newuser_denied() -> Result<(), StepError> {
    let flags = (libc::CLONE_NEWUSER | libc::SIGCHLD) as libc::c_ulong;
    let none: libc::c_ulong = 0;
    // SAFETY: without `CLONE_VM` this is a `fork`. This process has one thread, so a child is a
    // complete copy, and it ends at once in `forbidden_fork`.
    let rc = unsafe { libc::syscall(libc::SYS_clone, flags, none, none, none, none) };
    refused(
        SandboxStep::CheckCloneNewuserDenied,
        "clone with CLONE_NEWUSER",
        forbidden_fork(rc),
        libc::EPERM,
    )
}

/// Filter A refuses `unshare`. A new user namespace needs no capability, so nothing else does.
fn check_unshare_denied() -> Result<(), StepError> {
    // SAFETY: `unshare` changes only this process.
    let rc = unsafe { libc::unshare(libc::CLONE_NEWUSER) };
    refused(
        SandboxStep::CheckUnshareDenied,
        "unshare with CLONE_NEWUSER",
        ok_or_errno(rc),
        libc::EPERM,
    )
}

/// Filter B answers `clone3`. A C library uses `clone` then.
fn check_clone3_enosys() -> Result<(), StepError> {
    // `struct clone_args` of the kernel has eleven fields. All zeros is a plain `fork`.
    let args = [0u64; 11];
    // SAFETY: the pointer and the size describe `args`. For the child, see above.
    let rc = unsafe { libc::syscall(libc::SYS_clone3, args.as_ptr(), size_of_val(&args)) };
    refused(
        SandboxStep::CheckClone3Enosys,
        "clone3",
        forbidden_fork(rc),
        libc::ENOSYS,
    )
}

/// The result of a call that must not make a child. A child ends here.
///
/// The parent does not reap it: the check failed, and the namespace ends soon.
fn forbidden_fork(rc: libc::c_long) -> io::Result<()> {
    match rc {
        0 => exit(0),
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The relay gives back the bytes that this process sends.
fn check_relay_round_trip(port: u16) -> Result<(), StepError> {
    let step = SandboxStep::CheckRelayRoundTrip;
    let sent = nonce(step)?;
    let mut got = [0u8; 16];
    let mut exchange = || -> io::Result<()> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let mut stream = TcpStream::connect_timeout(&addr, RELAY_TIMEOUT)?;
        stream.set_write_timeout(Some(RELAY_TIMEOUT))?;
        stream.set_read_timeout(Some(RELAY_TIMEOUT))?;
        stream.write_all(&sent)?;
        stream.read_exact(&mut got)
    };
    exchange().map_err(|e| os_error(step, "the relay", &e))?;
    if got != sent {
        return Err(StepError::new(step, "the relay gave other bytes"));
    }
    Ok(())
}

/// The shell of the image starts, and ends with 0.
fn check_exec(run_shell: impl FnOnce() -> io::Result<libc::c_int>) -> Result<(), StepError> {
    let step = SandboxStep::CheckExec;
    let status = run_shell().map_err(|e| os_error(step, "cannot run the shell", &e))?;
    if libc::WIFSIGNALED(status) {
        let signal = libc::WTERMSIG(status);
        return Err(StepError::new(
            step,
            format!("signal {signal} ended the shell"),
        ));
    }
    match libc::WEXITSTATUS(status) {
        0 => Ok(()),
        code => Err(StepError::new(
            step,
            format!("the shell exited with {code}"),
        )),
    }
}

/// `result` must be the error `errno`. This is the pass condition of each refused call.
fn refused<T>(
    step: SandboxStep,
    what: &str,
    result: io::Result<T>,
    errno: i32,
) -> Result<(), StepError> {
    match result {
        Ok(_) => Err(StepError::new(step, format!("{what} succeeded"))),
        Err(e) if e.raw_os_error() == Some(errno) => Ok(()),
        Err(e) => {
            let want = io::Error::from_raw_os_error(errno);
            Err(os_error(step, &format!("{what}: expected `{want}`"), &e))
        }
    }
}

/// The result of a call that gives -1 for an error.
fn ok_or_errno(rc: libc::c_int) -> io::Result<()> {
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// 16 random bytes.
fn nonce(step: SandboxStep) -> Result<[u8; 16], StepError> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|e| os_error(step, "read `/dev/urandom`", &e))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: SandboxStep = SandboxStep::CheckUnshareDenied;

    #[test]
    fn only_the_exact_errno_passes() {
        let result = |errno| -> io::Result<()> { Err(io::Error::from_raw_os_error(errno)) };
        refused(STEP, "call", result(libc::EPERM), libc::EPERM).unwrap();

        let e = refused(STEP, "call", result(libc::EINVAL), libc::EPERM).unwrap_err();
        assert_eq!(e.step, STEP);
        assert_eq!(e.errno, Some(libc::EINVAL));
        assert!(e.detail.starts_with("call: expected"), "{e:?}");

        let e = refused(STEP, "call", Ok(()), libc::EPERM).unwrap_err();
        assert_eq!((e.step, e.errno), (STEP, None));
        assert_eq!(e.detail, "call succeeded");

        // An error of `std` has no number.
        let timed_out: io::Result<()> = Err(io::ErrorKind::TimedOut.into());
        refused(STEP, "call", timed_out, libc::EPERM).unwrap_err();
    }

    #[test]
    fn only_a_directory_gets_the_extra_check() {
        let dir = tempfile::tempdir().unwrap();
        assert!(is_dir(STEP, dir.path()).unwrap());
        assert!(!is_dir(STEP, &dir.path().join("a/b")).unwrap());

        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        assert!(!is_dir(STEP, &file).unwrap());
        assert!(!is_dir(STEP, &file.join("rw")).unwrap());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        assert!(!is_dir(STEP, &link).unwrap());

        // Another error is not an answer.
        let turn = dir.path().join("turn");
        std::os::unix::fs::symlink(&turn, &turn).unwrap();
        let e = is_dir(STEP, &turn.join("rw")).unwrap_err();
        assert_eq!((e.step, e.errno), (STEP, Some(libc::ELOOP)));
    }

    #[test]
    fn the_other_port_is_a_neighbour() {
        assert_eq!(other_port(1), 2);
        assert_eq!(other_port(3128), 3129);
        assert_eq!(other_port(65534), 65535);
        assert_eq!(other_port(65535), 65534);
    }

    /// Outside a sandbox, these checks must fail.
    #[test]
    fn checks_fail_without_a_sandbox() {
        let canary = tempfile::NamedTempFile::new().unwrap();
        let canary = canary.path().canonicalize().unwrap();
        let e = check_outer_path_hidden(&canary).unwrap_err();
        assert_eq!(e.step, SandboxStep::CheckOuterPathHidden);
        assert!(e.detail.ends_with("succeeded"), "{e:?}");

        let e = check_landlock_fs().unwrap_err();
        assert_eq!(e.step, SandboxStep::CheckLandlockFs);
        assert!(e.detail.ends_with("succeeded"), "{e:?}");
    }

    #[test]
    fn only_exit_code_0_of_the_shell_passes() {
        // The wait status of Linux: the exit code in the second byte, the signal in the first.
        check_exec(|| Ok(0)).unwrap();
        let e = check_exec(|| Ok(127 << 8)).unwrap_err();
        assert_eq!(e.detail, "the shell exited with 127");
        let e = check_exec(|| Ok(libc::SIGSYS)).unwrap_err();
        assert_eq!(e.detail, format!("signal {} ended the shell", libc::SIGSYS));
        let e = check_exec(|| Err(io::Error::from_raw_os_error(libc::EAGAIN))).unwrap_err();
        assert_eq!(
            (e.step, e.errno),
            (SandboxStep::CheckExec, Some(libc::EAGAIN))
        );
    }
}
