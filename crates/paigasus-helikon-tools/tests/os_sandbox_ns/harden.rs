//! The restrictions of the sandbox init and the limits of the command.
//!
//! Most tests run one check of `hostile.rs` in the sandbox. The check prints `PASS` or `FAIL`.

use std::os::fd::AsRawFd;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use paigasus_helikon_tools::{ExecOutput, ExecRequest, ResourceLimits};

use crate::e2e::{build, hostile_cmd, need_rootfs, ns_backend, run, run_ok, Backend, PORT};
use crate::fs::run_worker;
use crate::runner::{skip_or_fail, Ctx, Outcome};

/// The line that shows that the checks on the terminal passed.
const PTY_INNER_OK: &str = "PTY-INNER-OK";

/// Run a check with `backend`. It must pass.
#[track_caller]
fn passes_with(ctx: &Ctx, backend: &Backend, check: &str) -> ExecOutput {
    let out =
        run(ctx, backend, &hostile_cmd(ctx, check)).unwrap_or_else(|e| panic!("{check}: {e:?}"));
    assert_eq!(out.exit_code, Some(0), "{check}: {out:?}");
    assert!(out.stdout.starts_with("PASS"), "{check}: {out:?}");
    out
}

/// Run a check with the default settings. It must pass.
#[track_caller]
fn passes(ctx: &Ctx, check: &str) {
    let (builder, _ws) = ns_backend(ctx);
    passes_with(ctx, &build(builder), check);
}

/// Run a check outside the sandbox.
fn outside(check: &str) -> Output {
    Command::new(std::env::current_exe().unwrap())
        .arg("__hostile")
        .args(check.split(' '))
        .output()
        .unwrap()
}

/// Run a check outside the sandbox. It must fail, so the check can see the difference.
#[track_caller]
fn fails_outside(check: &str) -> String {
    let out = outside(check);
    assert_eq!(out.status.code(), Some(1), "{check}: {out:?}");
    let line = String::from_utf8(out.stdout).unwrap();
    assert!(line.starts_with("FAIL"), "{check}: {line}");
    line
}

pub fn harden_netlink_socket_denied(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    fails_outside("netlink");
    passes(ctx, "netlink");
    Outcome::Pass
}

/// `unshare` shows filter A. `clone3` shows filter B, and that B is the later one.
pub fn harden_both_filters_are_active(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    fails_outside("unshare");
    passes(ctx, "unshare");
    // A container runtime can give `ENOSYS` for `clone3` too. Then the check cannot see filter B.
    if outside("clone3").stdout == b"PASS ENOSYS\n" {
        return skip_or_fail(ctx, "clone3 gives ENOSYS also outside the sandbox");
    }
    fails_outside("clone3");
    passes(ctx, "clone3");
    Outcome::Pass
}

pub fn harden_capbset_empty(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    fails_outside("capbset");
    passes(ctx, "capbset");
    Outcome::Pass
}

/// `execve` clears most sets of the command. So PID 1, which calls no `execve`, shows `capset`.
pub fn harden_status_of_command_and_pid1(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    if !has_proc(ctx) {
        return skip_or_fail(ctx, "the sandbox has no /proc");
    }
    // The worker can have a filter already, for example the one of a container runtime.
    let own = std::fs::read_to_string("/proc/self/status").unwrap();
    let own = own.lines().find_map(|l| l.strip_prefix("Seccomp_filters:"));
    let filters = 2 + own.unwrap().trim().parse::<u32>().unwrap();
    for pid in ["self", "1"] {
        passes(ctx, &format!("status {pid} {filters}"));
    }
    Outcome::Pass
}

pub fn has_proc(ctx: &Ctx) -> bool {
    run_ok(ctx, "test -e /proc/self").exit_code == Some(0)
}

/// Whether `max_processes` counts only the processes of the sandbox. Call it after `need_rootfs!`.
fn nproc_scoped(ctx: &Ctx) -> bool {
    ctx.report.get().expect("the report").nproc_scoped
}

pub fn harden_fd_set_exact(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let leaked = std::fs::File::open("/dev/null").unwrap();
    // SAFETY: `F_SETFD` takes an integer, and `leaked` is open.
    assert_eq!(
        unsafe { libc::fcntl(leaked.as_raw_fd(), libc::F_SETFD, 0) },
        0
    );
    // The control: a normal child gets the fd.
    let line = fails_outside("fds");
    assert!(line.contains(&leaked.as_raw_fd().to_string()), "{line}");
    passes(ctx, "fds");
    Outcome::Pass
}

pub fn harden_pid1_not_dumpable(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    if !has_proc(ctx) {
        return skip_or_fail(ctx, "the sandbox has no /proc");
    }
    passes(ctx, "pid1");
    Outcome::Pass
}

pub fn harden_no_fifo_or_socket(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    passes(ctx, "special_files");
    Outcome::Pass
}

/// The Landlock ABI of the kernel. It is negative when there is no Landlock.
fn landlock_abi() -> libc::c_long {
    // `LANDLOCK_CREATE_RULESET_VERSION`
    const VERSION: libc::c_uint = 1;
    let none = std::ptr::null::<u8>();
    // SAFETY: with this flag, the pointer must be null and the call gives only a number.
    unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, none, 0usize, VERSION) }
}

/// Only `/workspace`, `/tmp`, `/dev/null` and `/dev/zero` are writable. The other files here have
/// a writable mount and mode, so only Landlock can refuse them.
pub fn harden_landlock_fs(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    passes(ctx, "write");
    // The normal redirections of a shell.
    let out = run_ok(
        ctx,
        "echo a > /dev/null && echo b >> /dev/null && : > /dev/zero && cat < /dev/null",
    );
    assert_eq!(out.exit_code, Some(0), "{out:?}");
    assert_eq!((&*out.stdout, &*out.stderr), ("", ""));
    // `mv` copies the file when the kernel refuses the move to another directory. `ln` cannot do
    // that, and ABI 1 has no right for it.
    let link = if landlock_abi() >= 2 { "ln" } else { "cp" };
    let command = format!(
        "mkdir /workspace/d && echo a > /workspace/f && mv /workspace/f /workspace/d/f && \
         {link} /workspace/d/f /workspace/g && : > /workspace/g && rm -r /workspace/d"
    );
    let out = run_ok(ctx, &command);
    assert_eq!(out.exit_code, Some(0), "{out:?}");

    // These two open an fd again through `/proc`.
    if !has_proc(ctx) {
        return skip_or_fail(ctx, "the sandbox has no /proc for /dev/stdout");
    }
    let out = run_ok(ctx, "echo out > /dev/stdout && echo err > /dev/stderr");
    assert_eq!(out.exit_code, Some(0), "{out:?}");
    assert_eq!((&*out.stdout, &*out.stderr), ("out\n", "err\n"));
    Outcome::Pass
}

/// The check connects to each port. A refused connection is not enough, because the network
/// namespace is empty. Landlock gives `EACCES`.
pub fn harden_connect_only_to_the_relay(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let abi = landlock_abi();
    if abi < 4 {
        return skip_or_fail(ctx, &format!("Landlock ABI {abi} has no port rule"));
    }
    passes(ctx, &format!("ports {PORT}"));
    Outcome::Pass
}

pub fn harden_rlimits_reach_command(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, ws) = ns_backend(ctx);
    let backend = build(builder.rlimits(ResourceLimits {
        cpu_seconds: Some(77),
        file_size_bytes: Some(1 << 20),
        address_space_bytes: Some(1 << 30),
    }));
    // The unit of `-f` is 512 bytes, and the unit of `-v` is 1024 bytes.
    for kind in ["-S", "-H"] {
        let command = format!("for r in f t v; do ulimit {kind} -$r; done");
        let out = run(ctx, &backend, &command).unwrap();
        assert_eq!(out.stdout, "2048\n77\n1048576\n", "{out:?}");
    }
    let (builder, _other_ws) = ns_backend(ctx);
    let nofile = build(builder.max_open_files(77));
    let out = run(ctx, &nofile, "ulimit -Sn; ulimit -Hn").unwrap();
    assert_eq!(out.stdout, "77\n77\n", "{out:?}");
    let command = "head -c 2097152 /dev/zero > /workspace/big";
    let out = run(ctx, &backend, command).unwrap();
    assert_ne!(out.exit_code, Some(0), "{out:?}");
    assert_eq!(ws.path().join("big").metadata().unwrap().len(), 1 << 20);
    Outcome::Pass
}

pub fn harden_nproc_cap(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    if !nproc_scoped(ctx) {
        return skip_or_fail(ctx, "the kernel counts all processes of the uid");
    }
    let (builder, _ws) = ns_backend(ctx);
    let out = passes_with(ctx, &build(builder.max_processes(64)), "forks");
    let forks: u32 = out
        .stdout
        .trim()
        .strip_prefix("PASS ")
        .unwrap()
        .parse()
        .unwrap();
    // The other processes of the sandbox also count. The processes of the worker do not.
    assert!((56..64).contains(&forks), "{out:?}");
    Outcome::Pass
}

/// Two processes of the sandbox and the shell use the first three places. The number 4 is in the
/// documentation of `max_processes`.
pub fn harden_smallest_nproc_for_a_child(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    if !nproc_scoped(ctx) {
        return skip_or_fail(ctx, "the kernel counts all processes of the uid");
    }
    for limit in 1..=4 {
        let (builder, _ws) = ns_backend(ctx);
        let backend = build(builder.max_processes(limit));
        // The parentheses make a child of the shell.
        let out = run(ctx, &backend, "echo shell; (echo child)").unwrap();
        let want = if limit < 4 {
            "shell\n"
        } else {
            "shell\nchild\n"
        };
        assert_eq!(out.stdout, want, "{limit}: {out:?}");
        assert_eq!(out.exit_code == Some(0), limit == 4, "{limit}: {out:?}");
    }
    Outcome::Pass
}

/// The worker of this test has a hard limit below the default of `max_processes`.
pub fn harden_lower_nproc_limit_of_the_worker(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    run_worker(ctx, "nproc-limit")
}

/// The sub-worker of [`harden_lower_nproc_limit_of_the_worker`].
pub fn nproc_limit_worker(rootfs: &str) -> i32 {
    let ctx = Ctx::new(Some(rootfs.into()), true);
    // SAFETY: all-zero bytes are a valid `rlimit`.
    let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: the pointer is to a valid `rlimit`.
    let rc = unsafe { libc::getrlimit(libc::RLIMIT_NPROC, &raw mut limit) };
    assert_eq!(rc, 0, "getrlimit: {}", std::io::Error::last_os_error());
    // The limit of the worker counts every process of its uid, so stay near 512. The host can have a
    // lower hard limit, and nothing can raise it.
    let inherited = limit.rlim_max;
    let want = inherited.min(500);
    (limit.rlim_cur, limit.rlim_max) = (want, want);
    // SAFETY: the pointer is to a valid `rlimit`.
    let rc = unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &raw const limit) };
    assert_eq!(rc, 0, "setrlimit: {}", std::io::Error::last_os_error());
    // The parentheses make a child of the shell, so this also shows that the limit permits one.
    let command = format!(
        "({}) && echo done",
        hostile_cmd(&ctx, &format!("nproc {want}"))
    );
    let (builder, _ws) = ns_backend(&ctx);
    let why = format!(
        "the inherited hard RLIMIT_NPROC is {inherited}; it must be larger than the number of \
         processes of this uid"
    );
    let out = run(&ctx, &build(builder), &command).unwrap_or_else(|e| panic!("{why}: {e:?}"));
    assert_eq!(out.exit_code, Some(0), "{why}: {out:?}");
    assert_eq!(out.stdout, format!("PASS {want}\ndone\n"), "{out:?}");
    0
}

/// Sandbox A fills the in-flight fd count of the uid. The start of sandbox B must still work.
///
/// The kernel refuses to send an fd to a process when the uid has more fds in flight than the soft
/// `RLIMIT_NOFILE` of the sender. The worker is the sender of the start of B. So the worker needs a
/// soft limit that A can fill, and this is the reason for the sub-worker.
pub fn harden_fd_flood_does_not_stop_another_start(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    run_worker(ctx, "fd-flood")
}

/// The sub-worker of [`harden_fd_flood_does_not_stop_another_start`].
pub fn fd_flood_worker(rootfs: &str) -> i32 {
    /// The soft limit of the worker. It is also the default of `max_open_files`.
    const SOFT: libc::rlim_t = 1024;
    /// The hard limit that the test needs. The init of A raises its own soft limit to it.
    const NEEDED_HARD: libc::rlim_t = 65536;
    let ctx = Ctx::new(Some(rootfs.into()), true);
    // SAFETY: all-zero bytes are a valid `rlimit`.
    let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: the pointer is to a valid `rlimit`.
    let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) };
    assert_eq!(rc, 0, "getrlimit: {}", std::io::Error::last_os_error());
    assert!(
        limit.rlim_max >= NEEDED_HARD,
        "the hard RLIMIT_NOFILE of the test is {}; the test needs {NEEDED_HARD} or more",
        limit.rlim_max
    );
    // The container can give the uid a soft limit of one million. Then B would pass without the
    // fix. So lower the soft limit before the backends exist, and keep the hard limit.
    limit.rlim_cur = SOFT;
    // SAFETY: the pointer is to a valid `rlimit`.
    let rc = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) };
    assert_eq!(rc, 0, "setrlimit: {}", std::io::Error::last_os_error());

    let (builder_a, ws_a) = ns_backend(&ctx);
    let a = build(builder_a.timeout(Duration::from_secs(8)));
    let (builder_b, _ws_b) = ns_backend(&ctx);
    let b = build(builder_b);
    let ready = ws_a.path().join("ready");
    let flood = hostile_cmd(&ctx, "fd-flood /workspace/ready");
    // Set when A has returned. B must end before that: after A ends, the fds are free, and B
    // would pass without the fix.
    let a_done = AtomicBool::new(false);
    let (a_out, (b_out, a_done_at_b_end)) = ctx.rt.block_on(async {
        tokio::join!(
            async {
                let out = a.run(ExecRequest::new(flood)).await;
                a_done.store(true, Ordering::SeqCst);
                out
            },
            async {
                let end = Instant::now() + Duration::from_secs(10);
                while !ready.exists() {
                    assert!(Instant::now() < end, "sandbox A did not fill the fds");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let out = b.run(ExecRequest::new("true")).await;
                (out, a_done.load(Ordering::SeqCst))
            }
        )
    });
    // A runs until its timeout. Its output shows how many fds it sent.
    let a_out = a_out.unwrap_or_else(|e| panic!("sandbox A: {e:?}"));
    assert!(a_out.timed_out, "sandbox A: {a_out:?}");
    assert!(a_out.stdout.starts_with("FLOOD "), "sandbox A: {a_out:?}");
    println!("sandbox A sent: {}", a_out.stdout.trim_end());
    let b_out = b_out.unwrap_or_else(|e| {
        panic!("sandbox B did not start while A holds the fds in flight (fd_handoff): {e:?}")
    });
    assert_eq!(b_out.exit_code, Some(0), "sandbox B: {b_out:?}");
    assert!(
        !a_done_at_b_end,
        "sandbox B ended after sandbox A: the test did not show B starting while A held the fds"
    );
    0
}

/// The worker of this test has a controlling terminal.
pub fn harden_pty_ioctl_and_tty(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let exe = std::env::current_exe().unwrap();
    let result = Command::new("script")
        .args(["-qec", &format!("'{}' __pty_inner", exe.display())])
        .arg("/dev/null")
        .stdin(Stdio::null())
        .output();
    let out = match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return skip_or_fail(ctx, "`script` is not installed");
        }
        result => result.unwrap(),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}: {text}", out.status);
    assert!(text.lines().any(|line| line == PTY_INNER_OK), "{text}");
    Outcome::Pass
}

/// The inner part of [`harden_pty_ioctl_and_tty`], with a terminal from `script`.
pub fn pty_inner() -> i32 {
    // The control: the worker can open its terminal.
    std::fs::File::open("/dev/tty").expect("the worker has no controlling terminal");
    let rootfs = std::env::var_os("HELIKON_TEST_ROOTFS").map(Into::into);
    let ctx = Ctx::new(rootfs, true);
    passes(&ctx, "tty");
    let out = run_ok(&ctx, "echo x > /dev/tty");
    assert_ne!(out.exit_code, Some(0), "{out:?}");
    println!("{PTY_INNER_OK}");
    0
}

/// The exit code that a shell gives for a child that `SIGSYS` killed.
#[cfg(target_arch = "x86_64")]
const KILLED_BY_SIGSYS: i32 = 128 + libc::SIGSYS;

#[cfg(target_arch = "x86_64")]
#[track_caller]
fn dies_by_sigsys(ctx: &Ctx, check: &str) -> Outcome {
    need_rootfs!(ctx);
    let command = format!("{}; echo $?", hostile_cmd(ctx, check));
    let out = run_ok(ctx, &command);
    let code = out.stdout.lines().last();
    assert_eq!(code, Some(&*KILLED_BY_SIGSYS.to_string()), "{out:?}");
    Outcome::Pass
}

#[cfg(target_arch = "x86_64")]
pub fn harden_x32_killed(ctx: &Ctx) -> Outcome {
    dies_by_sigsys(ctx, "x32_getpid")
}

#[cfg(target_arch = "x86_64")]
pub fn harden_int80_killed(ctx: &Ctx) -> Outcome {
    // A kernel with the IA-32 emulation off (`ia32_emulation=0`) has no `int 0x80`. The command
    // then dies by `SIGSEGV` (139) before seccomp, and this test fails.
    dies_by_sigsys(ctx, "int80_getpid")
}

// Not `skip_or_fail`: no setting can make these calls exist on this arch.
#[cfg(target_arch = "aarch64")]
pub fn harden_x32_killed(_ctx: &Ctx) -> Outcome {
    Outcome::Skip("x86_64 only".into())
}

#[cfg(target_arch = "aarch64")]
pub fn harden_int80_killed(_ctx: &Ctx) -> Outcome {
    Outcome::Skip("x86_64 only".into())
}
