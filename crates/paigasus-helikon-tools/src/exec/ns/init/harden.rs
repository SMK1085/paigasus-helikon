//! The restrictions of PID 1 and of the command: steps 17 to 19 of stage 2, and the limits that
//! only the command gets. Step 20 is `seccomp::install`.

use std::error::Error;
use std::ffi::CStr;
use std::io;
use std::os::fd::RawFd;
use std::path::Path;

use landlock::{
    Access, AccessFs, AccessNet, BitFlags, CompatLevel, Compatible, NetPort, PathBeneath, PathFd,
    Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus, ABI,
};

use super::super::super::{apply_rlimits, ResourceLimits};
use super::super::protocol::RlimitsWire;
use super::super::step::{SandboxStep, StepError};
use super::{close_from, exit, say};

/// The exit code when the command cannot start.
pub(super) const CANNOT_START: libc::c_int = 127;

/// `struct __user_cap_header_struct` of the kernel. `libc` does not have it.
#[repr(C)]
struct CapHeader {
    version: u32,
    pid: libc::c_int,
}

/// `struct __user_cap_data_struct` of the kernel: 32 capabilities of each set.
#[repr(C)]
#[derive(Clone, Copy)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// `_LINUX_CAPABILITY_VERSION_3` of `linux/capability.h`. It takes two [`CapData`].
const CAP_VERSION: u32 = 0x2008_0522;

/// Empty all five capability sets of this process.
pub(super) fn drop_caps() -> Result<(), StepError> {
    let step = SandboxStep::DropCaps;
    // The bounding set comes first: this needs `CAP_SETPCAP`, which `capset` removes. `/proc` can
    // be absent, so the kernel tells the last capability by `EINVAL`.
    for cap in 0.. {
        let cap: libc::c_ulong = cap;
        // SAFETY: the call has only integer arguments.
        if unsafe { libc::prctl(libc::PR_CAPBSET_READ, cap, 0, 0, 0) } < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINVAL) && cap > 0 {
                break;
            }
            return Err(StepError::os(step, format!("PR_CAPBSET_READ {cap}")));
        }
        // SAFETY: as above.
        if unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0) } != 0 {
            return Err(StepError::os(step, format!("PR_CAPBSET_DROP {cap}")));
        }
    }
    let clear = libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong;
    // SAFETY: the call has only integer arguments.
    if unsafe { libc::prctl(libc::PR_CAP_AMBIENT, clear, 0, 0, 0) } != 0 {
        return Err(StepError::os(step, "PR_CAP_AMBIENT_CLEAR_ALL"));
    }
    let header = CapHeader {
        version: CAP_VERSION,
        pid: 0,
    };
    let none = [CapData {
        effective: 0,
        permitted: 0,
        inheritable: 0,
    }; 2];
    // SAFETY: `header` is valid, and its version makes the kernel read two `CapData`.
    if unsafe { libc::syscall(libc::SYS_capset, &raw const header, none.as_ptr()) } != 0 {
        return Err(StepError::os(step, "capset"));
    }
    Ok(())
}

/// Stop every later gain of privileges, for example by a setuid program.
pub(super) fn no_new_privs() -> Result<(), StepError> {
    // SAFETY: the call has only integer arguments.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(StepError::os(
            SandboxStep::NoNewPrivs,
            "PR_SET_NO_NEW_PRIVS",
        ));
    }
    Ok(())
}

/// What [`landlock`] applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LandlockReport {
    /// The ABI whose rights the rules use.
    pub(super) abi: u8,
    /// `connect` is limited to the relay port.
    pub(super) tcp_port_rule: bool,
}

/// Limit the file system access, and limit TCP `connect` to `port`.
///
/// The paths are those of the sandbox, so this must come after the pivot.
pub(super) fn landlock(port: u16) -> Result<LandlockReport, StepError> {
    let writable = ["/workspace", "/tmp"].map(Path::new);
    restrict(detect_abi()?, port, &writable)
}

/// The ABI of the kernel, or the newest one that the crate knows.
fn detect_abi() -> Result<ABI, StepError> {
    /// `LANDLOCK_CREATE_RULESET_VERSION` of `linux/landlock.h`.
    const VERSION: libc::c_uint = 1;
    // SAFETY: with this flag, the pointer must be null and the call gives only a number.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0usize,
            VERSION,
        )
    };
    if abi < 1 {
        return Err(StepError::os(
            SandboxStep::Landlock,
            "the kernel has no Landlock",
        ));
    }
    Ok(ABI::from(i32::try_from(abi).unwrap_or(i32::MAX)))
}

/// Apply the rules of `abi` to this thread. `writable` are the directories for the files of the
/// command.
fn restrict(abi: ABI, port: u16, writable: &[&Path]) -> Result<LandlockReport, StepError> {
    let step = SandboxStep::Landlock;
    let tcp_port_rule = abi >= ABI::V4;
    let status = apply_rules(abi, port, tcp_port_rule, writable).map_err(|e| StepError {
        step,
        errno: os_errno(&*e),
        detail: format!("ABI {abi}: {e}"),
    })?;
    if status != RulesetStatus::FullyEnforced {
        return Err(StepError::new(step, format!("ABI {abi}: {status:?}")));
    }
    Ok(LandlockReport {
        abi: abi as u8,
        tcp_port_rule,
    })
}

fn apply_rules(
    abi: ABI,
    port: u16,
    tcp_port_rule: bool,
    writable: &[&Path],
) -> Result<RulesetStatus, Box<dyn Error>> {
    // A tool of the worker opens files in the workspace, and a FIFO would block it. Without these
    // rights, the command also cannot move such a file there.
    //
    // There is one exception. Linux after v7.0 guards a character device with the number 0:0 (a
    // whiteout of overlayfs) with `MakeFile`, so a command can make one there. It has no driver:
    // an open fails at once, and does not block a tool of the worker.
    let special =
        AccessFs::MakeFifo | AccessFs::MakeSock | AccessFs::MakeChar | AccessFs::MakeBlock;
    let mut rules: Vec<(&Path, BitFlags<AccessFs>)> =
        vec![(Path::new("/"), AccessFs::from_read(abi))];
    rules.extend(
        writable
            .iter()
            .map(|dir| (*dir, AccessFs::from_all(abi) & !special)),
    );
    // For the redirections of a shell. The kernel does not truncate a device, so `O_TRUNC` needs
    // no right. There is no rule for `/dev/tty`.
    for device in ["/dev/null", "/dev/zero"] {
        rules.push((Path::new(device), AccessFs::WriteFile.into()));
    }

    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(abi))?;
    if tcp_port_rule {
        ruleset = ruleset.handle_access(AccessNet::ConnectTcp)?;
    }
    let mut ruleset = ruleset.create()?;
    for (path, access) in rules {
        ruleset = ruleset.add_rule(PathBeneath::new(PathFd::new(path)?, access))?;
    }
    if tcp_port_rule {
        ruleset = ruleset.add_rule(NetPort::new(port, AccessNet::ConnectTcp))?;
    }
    Ok(ruleset.restrict_self()?.ruleset)
}

/// The OS error number in an error or in one of its sources.
fn os_errno(error: &(dyn Error + 'static)) -> Option<i32> {
    let mut next = Some(error);
    while let Some(e) = next {
        if let Some(io) = e.downcast_ref::<io::Error>() {
            return io.raw_os_error();
        }
        next = e.source();
    }
    None
}

/// Whether the kernel counts `RLIMIT_NPROC` for each user namespace (Linux 5.14 or later).
///
/// An older kernel counts every process of the outer uid. A newer one can also apply the limit that
/// the worker had when the namespace was made, see `NamespaceBuilder::max_processes`.
pub(super) fn nproc_scoped() -> bool {
    // SAFETY: `utsname` has only character arrays, so all zeros is a valid value.
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `uts` is a valid buffer for the call.
    if unsafe { libc::uname(&raw mut uts) } != 0 {
        return false;
    }
    // SAFETY: `uname` writes a string with a terminating NUL byte, and `uts` lives long enough.
    let release = unsafe { CStr::from_ptr(uts.release.as_ptr()) };
    release.to_str().is_ok_and(has_scoped_nproc)
}

/// The check of [`nproc_scoped`] for a kernel release such as `5.14.0-427.el9.x86_64`.
fn has_scoped_nproc(release: &str) -> bool {
    let mut numbers = release
        .split(|c: char| !c.is_ascii_digit())
        .map(str::parse::<u32>);
    match (numbers.next(), numbers.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => (major, minor) >= (5, 14),
        _ => false,
    }
}

/// Set the limits of the command, and close every fd from 3. A failure ends the process.
///
/// The command child calls this directly before `execve`. Nothing may own an fd from 3.
pub(super) fn apply_child_limits(rlimits: &RlimitsWire, max_processes: u64, max_open_files: u64) {
    const FIRST: RawFd = libc::STDERR_FILENO + 1;
    let mut nproc = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `nproc` is a valid buffer.
    if unsafe { libc::getrlimit(libc::RLIMIT_NPROC, &raw mut nproc) } != 0 {
        cannot_start("read RLIMIT_NPROC", &io::Error::last_os_error());
    }
    // The worker can have a lower hard limit, and this process cannot raise it. "No limit" is the
    // largest number (`RLIM_INFINITY`), so the minimum is correct for it too.
    let lower = max_processes.min(nproc.rlim_max);
    nproc.rlim_cur = lower;
    nproc.rlim_max = lower;
    // SAFETY: the pointer is to a valid `rlimit`.
    if unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &raw const nproc) } != 0 {
        cannot_start("RLIMIT_NPROC", &io::Error::last_os_error());
    }
    let mut nofile = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `nofile` is a valid buffer.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut nofile) } != 0 {
        cannot_start("read RLIMIT_NOFILE", &io::Error::last_os_error());
    }
    // The hard limit is a cap here too, as for `RLIMIT_NPROC`.
    let lower = max_open_files.min(nofile.rlim_max);
    nofile.rlim_cur = lower;
    nofile.rlim_max = lower;
    // SAFETY: the pointer is to a valid `rlimit`.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const nofile) } != 0 {
        cannot_start("RLIMIT_NOFILE", &io::Error::last_os_error());
    }
    let limits = ResourceLimits {
        cpu_seconds: rlimits.cpu_seconds,
        file_size_bytes: rlimits.file_size_bytes,
        address_space_bytes: rlimits.address_space_bytes,
    };
    if let Err(e) = apply_rlimits(&limits) {
        cannot_start("the resource limits", &e);
    }
    if let Err(e) = close_from(FIRST) {
        cannot_start("close_range", &e);
    }
}

/// End the command child. This needs no allocation, because a limit can stop every allocation.
/// glibc `strerror_r` can try a small `malloc` for its message catalog, and it continues when that
/// fails.
pub(super) fn cannot_start(what: &str, error: &io::Error) -> ! {
    let code = error.raw_os_error().unwrap_or(0);
    // The `Display` of `io::Error` allocates.
    let mut text = [0u8; 128];
    // SAFETY: the pointer and the length describe `text`, and the call writes a terminated string.
    unsafe { libc::strerror_r(code, text.as_mut_ptr().cast(), text.len()) };
    let text = CStr::from_bytes_until_nul(&text).map_or("", |t| t.to_str().unwrap_or(""));
    say(format_args!(
        "cannot start the command: {what}: {text} (os error {code})"
    ));
    exit(CANNOT_START)
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;
    use std::fs::{File, OpenOptions};
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::IntoRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Output};

    use super::*;

    #[test]
    fn nproc_is_scoped_from_5_14() {
        for release in [
            "5.14.0",
            "5.14.0-427.el9.x86_64",
            "5.15-rc1",
            "6.0.1",
            "10.2.0",
        ] {
            assert!(has_scoped_nproc(release), "{release}");
        }
        for release in ["5.13.19", "5.4.0-99-generic", "4.18.0", "", "linux", "5"] {
            assert!(!has_scoped_nproc(release), "{release}");
        }
    }

    /// The result must be `EACCES`, the error of Landlock.
    #[track_caller]
    fn denied<T>(what: &str, result: io::Result<T>) {
        match result {
            Ok(_) => panic!("{what}: no error"),
            Err(e) => assert_eq!(e.raw_os_error(), Some(libc::EACCES), "{what}: {e}"),
        }
    }

    /// A new kernel also takes the rules of an old ABI. So this test shows the rules of each one.
    /// Landlock restricts only the calling thread.
    #[test]
    fn rules_of_each_abi() {
        if super::super::super::super::os_sandbox::skip_without_landlock() {
            return;
        }
        let newest = detect_abi().unwrap() as i32;
        assert!(newest >= 1);
        for number in 1..=newest {
            // This thread removes the directories, because the other one has no right for it.
            let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            std::thread::scope(|scope| {
                let check = || check_rules(ABI::from(number), dir.path(), other.path());
                let result = scope.spawn(check).join();
                result.unwrap_or_else(|_| panic!("ABI {number}"));
            });
        }
    }

    /// `dir` gets the rights of the workspace, and `other` gets no rule.
    fn check_rules(abi: ABI, dir: &Path, other: &Path) {
        let relay = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let (relay_at, server_at) = (relay.local_addr().unwrap(), server.local_addr().unwrap());

        let report = restrict(abi, relay_at.port(), &[dir]).unwrap();
        let tcp_port_rule = abi as u8 >= 4;
        let want = LandlockReport {
            abi: abi as u8,
            tcp_port_rule,
        };
        assert_eq!(report, want);

        // `create` and `truncate` are the flags of `>`.
        let redirect = |path: &Path| {
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)
        };
        for device in ["/dev/null", "/dev/zero"] {
            redirect(Path::new(device)).unwrap();
            File::open(device).unwrap();
        }
        denied("urandom", redirect(Path::new("/dev/urandom")));
        denied("other", redirect(&other.join("file")));

        let path = |name: &str| dir.join(name);
        // The second one truncates a file that exists.
        redirect(&path("file")).unwrap();
        redirect(&path("file")).unwrap();
        std::fs::create_dir(path("sub")).unwrap();
        std::fs::rename(path("file"), path("sub").join("file"))
            // ABI 1 has no right for this, so its kernel always refuses it.
            .unwrap_or_else(|e| {
                assert_eq!((abi, e.kind()), (ABI::V1, io::ErrorKind::CrossesDevices))
            });

        denied("socket", UnixListener::bind(path("socket")));
        // Landlock refuses a device with `EACCES`. The later check for `CAP_MKNOD` gives `EPERM`,
        // so the number of the error shows which of them refused it. The character device is
        // `/dev/null`. The number 0:0 is a whiteout: it needs no capability, and the Landlock right
        // for it depends on the kernel (`MakeChar` up to v7.0, `MakeFile` later).
        for (name, kind, device) in [
            ("fifo", libc::S_IFIFO, 0),
            ("char", libc::S_IFCHR, libc::makedev(1, 3)),
            ("block", libc::S_IFBLK, 0),
        ] {
            let path = CString::new(path(name).as_os_str().as_bytes()).unwrap();
            // SAFETY: the path is a valid C string.
            let rc = unsafe { libc::mknod(path.as_ptr(), kind | 0o600, device) };
            let result = if rc == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            };
            denied(name, result);
        }

        // Both servers accept connections, so only Landlock can refuse one.
        TcpStream::connect(relay_at).unwrap();
        let other_port = TcpStream::connect(server_at);
        if tcp_port_rule {
            denied("other port", other_port);
        } else {
            other_port.unwrap();
        }
    }

    const CHILD: &str = "HELIKON_TEST_CHILD_LIMITS";

    /// Run the test `name` again in its own process, with the variable [`CHILD`].
    ///
    /// The child has the main thread of libtest too. A child branch that removes a resource which
    /// that thread needs must fork first, as `cannot_start_works_without_memory` does.
    fn run_again(name: &str) -> Output {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg(format!("exec::ns::init::harden::tests::{name}"))
            .env(CHILD, "1")
            .output()
            .unwrap()
    }

    fn limit_of(resource: libc::c_int) -> (u64, u64) {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` is a valid buffer.
        assert_eq!(unsafe { libc::getrlimit(resource as _, &raw mut limit) }, 0);
        (limit.rlim_cur, limit.rlim_max)
    }

    /// In the sandbox, each fd has close-on-exec too. So only this test sees `close_range` alone.
    #[test]
    fn child_limits_apply() {
        if std::env::var_os(CHILD).is_some() {
            // SAFETY: `dup2` has no memory-safety preconditions. The copy has no close-on-exec.
            let leaked = unsafe { libc::dup2(File::open("/dev/null").unwrap().into_raw_fd(), 900) };
            assert_eq!(leaked, 900);
            // The host can have a lower hard limit, and nothing can raise it.
            let nproc = limit_of(libc::RLIMIT_NPROC as _).1.min(64);
            let limits = RlimitsWire {
                cpu_seconds: Some(77),
                file_size_bytes: Some(1 << 20),
                address_space_bytes: Some(1 << 40),
            };
            apply_child_limits(&limits, 64, 64);
            assert_eq!(limit_of(libc::RLIMIT_NPROC as _), (nproc, nproc));
            assert_eq!(limit_of(libc::RLIMIT_CPU as _), (77, 77));
            assert_eq!(limit_of(libc::RLIMIT_FSIZE as _), (1 << 20, 1 << 20));
            assert_eq!(limit_of(libc::RLIMIT_AS as _), (1 << 40, 1 << 40));
            // SAFETY: `F_GETFD` has no argument, and it only fails for a closed number.
            let open = (0..1024).filter(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } >= 0);
            assert_eq!(open.collect::<Vec<_>>(), [0, 1, 2]);
            // The harness can own a closed fd, so do not return to it.
            exit(7);
        }
        let out = run_again("child_limits_apply");
        assert_eq!(out.status.code(), Some(7), "{out:?}");
    }

    /// A worker can have a hard limit below `max_processes`, and nothing can raise it.
    #[test]
    fn a_lower_process_limit_of_the_worker_stays() {
        if std::env::var_os(CHILD).is_some() {
            // The host can have a lower hard limit too.
            let max = limit_of(libc::RLIMIT_NPROC as _).1.min(100);
            let hard = libc::rlimit {
                rlim_cur: max.min(90),
                rlim_max: max,
            };
            // SAFETY: the pointer is to a valid `rlimit`.
            assert_eq!(
                unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &raw const hard) },
                0
            );
            for (max_processes, want) in [(512, max), (max, max), (64, max.min(64))] {
                apply_child_limits(&RlimitsWire::default(), max_processes, 64);
                assert_eq!(limit_of(libc::RLIMIT_NPROC as _), (want, want));
            }
            exit(7);
        }
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root can raise the limit
        }
        let out = run_again("a_lower_process_limit_of_the_worker_stays");
        assert_eq!(out.status.code(), Some(7), "{out:?}");
    }

    #[test]
    fn child_nofile_is_soft_and_hard() {
        if std::env::var_os(CHILD).is_some() {
            // The host can have a lower hard limit too.
            let want = 64.min(limit_of(libc::RLIMIT_NOFILE as _).1);
            apply_child_limits(&RlimitsWire::default(), 512, 64);
            assert_eq!(limit_of(libc::RLIMIT_NOFILE as _), (want, want));
            exit(7);
        }
        let out = run_again("child_nofile_is_soft_and_hard");
        assert_eq!(out.status.code(), Some(7), "{out:?}");
    }

    /// A worker can have a hard limit below `max_open_files`, and nothing can raise it.
    #[test]
    fn child_nofile_is_capped_by_the_hard_limit() {
        if std::env::var_os(CHILD).is_some() {
            let hard = libc::rlimit {
                rlim_cur: 200,
                rlim_max: 200,
            };
            // SAFETY: the pointer is to a valid `rlimit`.
            assert_eq!(
                unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const hard) },
                0
            );
            apply_child_limits(&RlimitsWire::default(), 512, 4096);
            assert_eq!(limit_of(libc::RLIMIT_NOFILE as _), (200, 200));
            exit(7);
        }
        let out = run_again("child_nofile_is_capped_by_the_hard_limit");
        assert_eq!(out.status.code(), Some(7), "{out:?}");
    }

    /// The address space limit of the command can stop every allocation.
    #[test]
    fn cannot_start_works_without_memory() {
        if std::env::var_os(CHILD).is_some() {
            // libtest runs the test on a second thread, and its main thread allocates after it
            // starts the test. A forked process has one thread only.
            // SAFETY: glibc makes `malloc` usable in the child of a process that has threads. The
            // forked process calls only libc and the functions of the command child, and it ends
            // with `_exit`.
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0, "{}", io::Error::last_os_error());
            if pid == 0 {
                // A blocked process ends after 30 s, and the test fails.
                // SAFETY: `alarm` has no preconditions.
                unsafe { libc::alarm(30) };
                let limits = RlimitsWire {
                    address_space_bytes: Some(1),
                    ..RlimitsWire::default()
                };
                apply_child_limits(&limits, 64, 64);
                for size in (3..=20).rev().map(|shift| 1 << shift) {
                    // SAFETY: `malloc` has no preconditions. The process ends soon, so it can leak.
                    while !std::hint::black_box(unsafe { libc::malloc(size) }).is_null() {}
                }
                // The cache of the thread has one list for each chunk size in steps of 16 bytes,
                // and `malloc` does not split such a chunk.
                for size in (1..=65).rev().map(|step| 16 * step) {
                    // SAFETY: `malloc` has no preconditions. The process ends soon, so it can leak.
                    while !std::hint::black_box(unsafe { libc::malloc(size) }).is_null() {}
                }
                cannot_start("execve", &io::Error::from_raw_os_error(libc::ENOENT));
            }
            let (_, status) = super::super::wait_for(pid).unwrap();
            if libc::WIFEXITED(status) {
                exit(libc::WEXITSTATUS(status));
            }
            eprintln!("the forked process ended with the wait status {status}");
            exit(99);
        }
        let out = run_again("cannot_start_works_without_memory");
        assert_eq!(out.status.code(), Some(CANNOT_START), "{out:?}");
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "helikon sandbox init: cannot start the command: execve: No such file or directory \
             (os error 2)\n"
        );
    }

    #[test]
    fn a_limit_that_fails_exits_with_127() {
        if std::env::var_os(CHILD).is_some() {
            let limits = |bytes| RlimitsWire {
                file_size_bytes: Some(bytes),
                ..RlimitsWire::default()
            };
            apply_child_limits(&limits(1000), 64, 64);
            // A process without a capability cannot raise a hard limit.
            apply_child_limits(&limits(2000), 64, 64);
            exit(0);
        }
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root has the capability
        }
        let out = run_again("a_limit_that_fails_exits_with_127");
        assert_eq!(out.status.code(), Some(CANNOT_START), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        let want = "helikon sandbox init: cannot start the command: the resource limits: ";
        assert!(stderr.starts_with(want), "{stderr}");
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
    }
}
