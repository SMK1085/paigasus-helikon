//! Commands that run in the sandbox through the public API.

use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use paigasus_helikon_core::ToolError;
use paigasus_helikon_tools::{
    probe_namespace_mode, ExecOutput, ExecRequest, ExecutionBackend, NamespaceBuilder,
    NamespaceProbeParams, NamespaceSetupError, OsSandboxBackend, OsSandboxError, Sandbox,
    SandboxStep, SANDBOX_INIT_ARG,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use crate::harden::has_proc;
use crate::hostile;
use crate::runner::{skip_or_fail, Ctx, Outcome};

/// The `PATH` in the sandbox.
const PATH: &str = "/usr/bin:/bin";
/// The port of the relay listener.
pub const PORT: u16 = 3128;

/// Return from the test when there is no root filesystem, or when the host has no namespaces.
macro_rules! need_rootfs {
    ($ctx:expr) => {
        if let Some(reason) = crate::probe::unavailable($ctx) {
            return skip_or_fail($ctx, &reason);
        }
    };
}
pub(crate) use need_rootfs;

/// The shell command that runs one hostile check in the sandbox.
///
/// The first call copies this test binary to `helper/hostile` in the root filesystem. Two test runs
/// can use one root filesystem, so each copy starts with its own name.
pub fn hostile_cmd(ctx: &Ctx, check: &str) -> String {
    static COPY: OnceLock<()> = OnceLock::new();
    COPY.get_or_init(|| {
        let helper = ctx.rootfs.as_ref().expect("a rootfs").join("helper");
        // The kernel does not start a file that is open for writing, so keep no open file.
        let new = tempfile::NamedTempFile::new_in(&helper).unwrap();
        let new = new.into_temp_path();
        std::fs::copy(std::env::current_exe().unwrap(), &new).expect("copy the test binary");
        new.persist(helper.join("hostile")).unwrap();
    });
    format!("/helper/hostile __hostile {check}")
}

/// A builder with a new workspace and a connector whose peer returns all bytes.
///
/// The caller keeps the `TempDir`.
pub fn ns_backend(ctx: &Ctx) -> (NamespaceBuilder, TempDir) {
    let ws = tempfile::tempdir().unwrap();
    let builder = OsSandboxBackend::namespaced(
        Sandbox::open(ws.path()).unwrap(),
        ctx.rootfs.as_ref().expect("a rootfs"),
    )
    .connector(Arc::new(|| async {
        let (ours, theirs) = UnixStream::pair()?;
        tokio::spawn(echo(theirs));
        Ok(ours)
    }))
    .fixed_env([("PATH", PATH)]);
    (builder, ws)
}

async fn echo(mut stream: UnixStream) {
    let mut buf = [0u8; 1024];
    while let Ok(n @ 1..) = stream.read(&mut buf).await {
        if stream.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

pub type Backend = Arc<dyn ExecutionBackend>;

pub fn build(builder: NamespaceBuilder) -> Backend {
    builder.build().unwrap_or_else(|e| panic!("build: {e}"))
}

pub fn run(ctx: &Ctx, backend: &Backend, command: &str) -> Result<ExecOutput, ToolError> {
    ctx.rt.block_on(backend.run(ExecRequest::new(command)))
}

/// Run `command` with the default settings. The setup must succeed.
#[track_caller]
pub fn run_ok(ctx: &Ctx, command: &str) -> ExecOutput {
    let (builder, _ws) = ns_backend(ctx);
    run(ctx, &build(builder), command).unwrap_or_else(|e| panic!("run: {e:?}"))
}

/// Run a hostile check with the default settings. It must exit with 0.
#[track_caller]
fn hostile_ok(ctx: &Ctx, check: &str) -> String {
    let out = run_ok(ctx, &hostile_cmd(ctx, check));
    assert_eq!(out.exit_code, Some(0), "{out:?}");
    out.stdout
}

/// The setup error of a failed run. Its text must show only the step.
#[track_caller]
pub fn setup_error(result: Result<ExecOutput, ToolError>) -> NamespaceSetupError {
    match result {
        Err(ToolError::Other(e)) => {
            let text = format!("{e:#}");
            let e: NamespaceSetupError = e.downcast().expect("a NamespaceSetupError");
            assert_eq!(
                text,
                format!("namespace sandbox setup failed at {}", e.step)
            );
            e
        }
        other => panic!("expected a setup error, got {other:?}"),
    }
}

/// Write an executable script outside the workspace.
pub fn script(dir: &TempDir, body: &str) -> PathBuf {
    let path = dir.path().join("init");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A `sleep` command whose command line contains the pid of this process. So a scan does not find
/// a process of another test run. The number of digits is fixed, so no such line contains another.
pub fn own_sleep(seconds: u32) -> String {
    sleep_of(std::process::id(), seconds)
}

fn sleep_of(pid: u32, seconds: u32) -> String {
    format!("sleep {seconds}.{pid:010}")
}

/// A child process that a drop kills and reaps.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The live processes as `(pid, command line)`.
fn processes() -> Vec<(i32, String)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        // A process can end during the scan. A zombie has an empty command line.
        if let Ok(raw) = std::fs::read(entry.path().join("cmdline")) {
            let line = String::from_utf8_lossy(&raw).replace('\0', " ");
            if !line.is_empty() {
                found.push((pid, line));
            }
        }
    }
    found
}

/// The live processes with `text` in the command line.
fn matching(text: &str) -> Vec<(i32, String)> {
    let mut found = processes();
    found.retain(|(_, line)| line.contains(text));
    found
}

/// The value of one line in `/proc/<pid>/status`.
fn status_line(pid: i32, name: &str) -> Option<String> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix(name))?;
    Some(line.trim().to_owned())
}

/// Whether the process is in a PID namespace below the one of this test. It then has two pids.
fn in_sandbox(pid: i32) -> bool {
    status_line(pid, "NSpid:").is_some_and(|pids| pids.split_whitespace().count() > 1)
}

/// Wait until a live process fulfils `test`. Without this, a test that expects "no process" also
/// passes when the command never ran.
pub async fn wait_for(what: &str, test: impl Fn(i32, &str) -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !processes().iter().any(|(pid, line)| test(*pid, line)) {
        assert!(Instant::now() < end, "`{what}`: no such process");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait until a process in a sandbox has exactly this command line. So neither a process of the
/// test nor the `sh -c` around the command can match.
pub async fn wait_for_command(command_line: &str) {
    wait_for(command_line, |pid, line| {
        line.trim_end() == command_line && in_sandbox(pid)
    })
    .await;
}

/// No process may have `text` in its command line within 2 s.
#[track_caller]
pub fn assert_gone(text: &str) {
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        let left = matching(text);
        if left.is_empty() {
            return;
        }
        assert!(Instant::now() < end, "still alive: {left:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn parent_of(pid: i32) -> Option<i32> {
    status_line(pid, "PPid:")?.parse().ok()
}

fn kill(pid: i32) {
    // SAFETY: `kill` has no memory-safety preconditions.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
}

pub fn e2e_exit_code_and_output(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let out = run_ok(ctx, "echo out; echo err >&2; exit 7");
    assert_eq!(out.stdout, "out\n");
    assert_eq!(out.stderr, "err\n");
    assert_eq!(out.exit_code, Some(7));
    assert!(!out.timed_out);
    Outcome::Pass
}

pub fn e2e_signal_death_has_no_exit_code(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    for signal in ["KILL", "TERM", "SEGV", "PIPE"] {
        let out = run_ok(ctx, &format!("echo before; kill -{signal} $$"));
        assert_eq!(out.stdout, "before\n", "{signal}");
        assert_eq!(out.exit_code, None, "{signal}");
        assert!(!out.timed_out, "{signal}");
    }
    Outcome::Pass
}

pub fn e2e_timeout_kills_setsid_background(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.timeout(Duration::from_secs(3)));
    let sleep = own_sleep(1000);
    let req = ExecRequest::new(format!("setsid {sleep} & {sleep}"));
    let (out, ()) = ctx
        .rt
        .block_on(async { tokio::join!(backend.run(req), wait_for_command(&sleep)) });
    let out = out.unwrap_or_else(|e| panic!("run: {e:?}"));
    assert!(out.timed_out);
    assert_eq!(out.exit_code, None);
    assert_gone(&sleep);
    Outcome::Pass
}

/// The number of background processes in `e2e_timeout_returns_after_the_last_process`. Each one
/// touches `MARKER_MIB` MiB. More processes and more memory make the teardown slower, so the
/// window without the exact end is wider. The values were found by measurement (SMA-942, SMA-952).
///
/// The load must also stay small for a GitHub runner with 4 vCPUs. With 32 MiB each (5 GiB in
/// all), the runner of the 1.94 leg was too slow: the scan waited seconds and `run()` took up to
/// 10.7 s. With 16 MiB each, both negative controls still fail 20 of 20 (SMA-952). With 4 or
/// 8 MiB, a control passed in some runs. More markers need more processes than `max_processes`
/// (512) of the sandbox permits with some margin.
const MARKERS: usize = 160;
/// The memory of each background process, in MiB.
const MARKER_MIB: usize = 16;
/// The file in the workspace that gets the stderr of the markers.
const MARKER_ERRORS_FILE: &str = "marker-errors";
/// `MARKER_ERRORS_FILE` as the sandbox sees it.
const MARKER_ERRORS: &str = "/workspace/marker-errors";

/// The start time of a process (field 22 of `/proc/<pid>/stat`), or `None` when no such pid
/// exists. A zombie also has a start time. The command name can contain `)`, so the parse starts
/// after the last `)`.
fn start_time(pid: i32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(')')?;
    // The text after `)` starts with field 3.
    fields.split_whitespace().nth(22 - 3).map(str::to_owned)
}

/// The command name (field 2 of `/proc/<pid>/stat`) and the start time (field 22) of a process,
/// or `None` for a zombie (state `Z`, field 3). A zombie marker is not alive.
///
/// A read of `/proc/<pid>/stat` takes no lock on the memory of the process. A read of `cmdline`
/// does, and on a busy runner it waited up to 2 s while the markers touched their memory (SMA-952).
fn comm_and_start(pid: i32) -> Option<(String, String)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let open = stat.find('(')?;
    // The command name can contain `)`, so it ends at the last `)`.
    let (head, fields) = stat.rsplit_once(')')?;
    let comm = head.get(open + 1..)?.to_owned();
    // The text after `)` starts with field 3.
    let mut fields = fields.split_whitespace();
    if fields.next()? == "Z" {
        return None;
    }
    let start = fields.nth(22 - 4)?.to_owned();
    Some((comm, start))
}

/// Wait until `count` sandbox processes have the command name `comm`. Give each host pid with its
/// start time.
///
/// Stop with `Err` and a report when `run_done` is set or after 30 s. The caller then shows the
/// result of `run()`, which the wait must not hide.
async fn record_markers(
    comm: &str,
    count: usize,
    run_done: &AtomicBool,
) -> Result<Vec<(i32, String)>, String> {
    let begin = Instant::now();
    let end = begin + Duration::from_secs(30);
    // The most markers that one scan found.
    let mut most_found = 0;
    // When the scans happened, relative to `begin`. A gap shows that the wait got no time.
    let mut scans: Vec<Duration> = Vec::new();
    // The command names of the sandbox processes of the scan with the most of them.
    let mut most: Vec<String> = Vec::new();
    let mut longest_scan = Duration::ZERO;
    loop {
        scans.push(begin.elapsed());
        let scan_begin = Instant::now();
        // Read the flag before the scan: a marker that the scan finds then started before the end
        // of `run()`.
        let done = run_done.load(Ordering::SeqCst);
        let mut sandboxed: Vec<(i32, String, String)> = Vec::new();
        for entry in std::fs::read_dir("/proc").unwrap().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            if let Some((name, start)) = comm_and_start(pid) {
                if in_sandbox(pid) {
                    sandboxed.push((pid, name, start));
                }
            }
        }
        longest_scan = longest_scan.max(scan_begin.elapsed());
        if sandboxed.len() > most.len() {
            most = sandboxed.iter().map(|(_, name, _)| name.clone()).collect();
        }
        let found: Vec<(i32, String)> = sandboxed
            .into_iter()
            .filter(|(_, name, _)| name == comm)
            .map(|(pid, _, start)| (pid, start))
            .collect();
        if found.len() >= count {
            return Ok(found);
        }
        most_found = most_found.max(found.len());
        if done || Instant::now() >= end {
            let gap = scans
                .windows(2)
                .map(|w| w[1] - w[0])
                .max()
                .unwrap_or_default();
            most.sort();
            most.dedup();
            return Err(format!(
                "only {most_found} of {count} markers were alive at one time, {} in the last scan; \
                 {} scans, the last at {:?}, the largest gap \
                 {gap:?}, the longest scan {longest_scan:?}; the command names in the scan with \
                 the most sandbox processes: {most:?}",
                found.len(),
                scans.len(),
                scans.last().copied().unwrap_or_default(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The fallback of the backend: after this time, the group kill runs. This is the `STOP_LIMIT` of
/// the backend (2 s). The test checks that `run()` returns before the fallback.
const STOP_LIMIT: Duration = Duration::from_secs(2);
/// The memory that `e2e_timeout_returns_after_the_last_process` needs, in KiB. The markers touch
/// 2.5 GiB (`MARKERS` x `MARKER_MIB`). The test asks for 1 GiB more.
const MEM_NEEDED_KIB: u64 = (MARKERS * MARKER_MIB + 1024) as u64 * 1024;

/// The load of the host: `/proc/loadavg`, the number of CPUs, and the five processes outside the
/// sandbox with the most CPU time (user and system, in clock ticks) with their command names.
///
/// Only `/proc/<pid>/stat` is read, so the report cannot block on the memory lock of a process.
fn host_load() -> String {
    let loadavg = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    let cpus = std::thread::available_parallelism().map_or(0, std::num::NonZero::get);
    let mut busy: Vec<(u64, i32, String)> = std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| !in_sandbox(*pid))
        .filter_map(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let open = stat.find('(')?;
            let (head, fields) = stat.rsplit_once(')')?;
            let comm = head.get(open + 1..)?.to_owned();
            // The text after `)` starts with field 3; utime is field 14 and stime is field 15.
            let mut fields = fields.split_whitespace().skip(14 - 3);
            let utime: u64 = fields.next()?.parse().ok()?;
            let stime: u64 = fields.next()?.parse().ok()?;
            Some((utime + stime, pid, comm))
        })
        .collect();
    busy.sort_unstable_by(|a, b| b.cmp(a));
    busy.truncate(5);
    format!(
        "loadavg {}, {cpus} CPUs, the busiest processes: {busy:?}",
        loadavg.trim()
    )
}

/// The `MemAvailable` value of `/proc/meminfo`, in KiB.
fn mem_available_kib() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find(|l| l.starts_with("MemAvailable:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// After a timeout, `run()` returns only when no process of the sandbox exists, also no zombie.
pub fn e2e_timeout_returns_after_the_last_process(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    // An out-of-memory kill on a small runner must not look like a sandbox bug. Too little memory
    // skips the test, or fails it with a clear message when the run requires namespaces.
    if let Some(available) = mem_available_kib() {
        if available < MEM_NEEDED_KIB {
            return skip_or_fail(
                ctx,
                &format!(
                    "the test needs {} MiB of free memory; MemAvailable is {} MiB",
                    MEM_NEEDED_KIB / 1024,
                    available / 1024
                ),
            );
        }
    }
    let (builder, ws) = ns_backend(ctx);
    // The deadline counts from the spawn. The setup, the execs and the memory touches must end
    // before it, also on a runner with 4 vCPUs. The window of the test opens after the deadline,
    // so a longer timeout does not change what the test proves. On the GitHub runner of the 1.94
    // leg, the start of all markers took from 0.95 s to more than 6 s (SMA-952), so the timeout
    // is 20 s.
    let timeout = Duration::from_secs(20);
    let backend = build(builder.timeout(timeout));
    // The markers start through a symlink to the hostile helper. Its name is the command name of
    // each marker, and the pid of this process makes it unique. The scan then needs only
    // `/proc/<pid>/stat`.
    hostile_cmd(ctx, "hold-mem");
    let comm = format!("hm{}", std::process::id());
    let link = ctx
        .rootfs
        .as_ref()
        .expect("a rootfs")
        .join("helper")
        .join(&comm);
    match std::os::unix::fs::symlink("hostile", &link) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            panic!("make {}: {e}", link.display())
        }
        _ => {}
    }
    let marker = format!("/helper/{comm} __hostile hold-mem {MARKER_MIB}");
    // The markers do not hold the output pipes, so the end of the pipes does not wait for them.
    // Their errors go to a file in the workspace, so a failure can show them (SMA-952). Each
    // marker is one process: the limit of the sandbox (`max_processes`, 512) must hold them all.
    let command = format!(
        "i=0; while [ $i -lt {MARKERS} ]; do ({marker} >/dev/null 2>>{MARKER_ERRORS} &); \
         i=$((i+1)); done; sleep 100"
    );
    let run_done = AtomicBool::new(false);
    let begin = Instant::now();
    let (out, recorded) = ctx.rt.block_on(async {
        tokio::join!(
            async {
                let out = backend.run(ExecRequest::new(command)).await;
                run_done.store(true, Ordering::SeqCst);
                (out, begin.elapsed())
            },
            async {
                let recorded = record_markers(&comm, MARKERS, &run_done).await;
                if recorded.is_ok() {
                    println!(
                        "all {MARKERS} markers found {:?} after the spawn",
                        begin.elapsed()
                    );
                }
                recorded
            }
        )
    });
    let (out, elapsed) = out;
    let recorded = recorded.unwrap_or_else(|report| {
        // All markers usually give the same error, so the first lines are enough.
        let errors = match std::fs::read_to_string(ws.path().join(MARKER_ERRORS_FILE)) {
            Ok(text) => {
                let lines: Vec<&str> = text.lines().collect();
                format!(
                    "{} lines, first: {:?}",
                    lines.len(),
                    &lines[..lines.len().min(5)]
                )
            }
            Err(e) => format!("no file: {e}"),
        };
        panic!(
            "{report}; run() gave {out:?} after {elapsed:?}; \
             MemAvailable is {:?} KiB; {}; the marker errors: {errors}",
            mem_available_kib(),
            host_load()
        )
    });
    // One pass, with no retry and no sleep: each marker must be gone when `run()` returns.
    let left: Vec<_> = recorded
        .iter()
        .filter(|(pid, time)| start_time(*pid).as_ref() == Some(time))
        .collect();
    let out = out.unwrap_or_else(|e| panic!("run: {e:?}"));
    assert!(
        left.is_empty(),
        "{} of {} markers exist after run() returned: {left:?}",
        left.len(),
        recorded.len()
    );
    // The group kill after the stop limit also ends the sandbox. Only the time shows that the
    // exact end did its work, and the fallback did not.
    assert!(
        elapsed < timeout + STOP_LIMIT,
        "run() took {elapsed:?}; the 2 s fallback (stop limit) probably ran, not the exact end"
    );
    assert!(out.timed_out, "{out:?}");
    assert_eq!(out.exit_code, None, "{out:?}");
    assert_eq!(out.stderr, "", "{out:?}");
    Outcome::Pass
}

pub fn e2e_future_drop_kills_sandbox(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder);
    let sleep = own_sleep(1500);
    let req = ExecRequest::new(format!("setsid {sleep} & {sleep}"));
    ctx.rt.block_on(async {
        tokio::select! {
            out = backend.run(req) => {
                panic!("the command must still run: {out:?}")
            }
            () = async {
                wait_for_command(&sleep).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            } => {}
        }
    });
    assert_gone(&sleep);
    Outcome::Pass
}

pub fn e2e_id_is_1000(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    assert_eq!(run_ok(ctx, "id -u; id -g").stdout, "1000\n1000\n");
    Outcome::Pass
}

pub fn e2e_uts_hostname(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    assert_ne!(hostile::nodename(), "sandbox");
    assert_eq!(hostile_ok(ctx, "uname"), "sandbox\n");
    // The step changed only the name in the sandbox.
    assert_ne!(hostile::nodename(), "sandbox");
    Outcome::Pass
}

/// A SysV segment that a drop removes.
struct Segment(libc::c_int);

impl Drop for Segment {
    fn drop(&mut self) {
        // SAFETY: `IPC_RMID` does not use the buffer argument.
        unsafe { libc::shmctl(self.0, libc::IPC_RMID, std::ptr::null_mut()) };
    }
}

pub fn e2e_ipc_isolated(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let key = 0x4845_0000 | (std::process::id() as libc::key_t & 0xffff);
    // SAFETY: `shmget` has no memory-safety preconditions.
    let id = unsafe { libc::shmget(key, 4096, libc::IPC_CREAT | libc::IPC_EXCL | 0o600) };
    assert!(id >= 0, "shmget: {}", std::io::Error::last_os_error());
    let _segment = Segment(id);
    // The control: outside the sandbox, the same check finds the segment.
    let outside = Command::new(std::env::current_exe().unwrap())
        .args(["__hostile", "shmget", &key.to_string()])
        .output()
        .unwrap();
    assert_eq!(outside.status.code(), Some(1), "{outside:?}");
    assert_eq!(hostile_ok(ctx, &format!("shmget {key}")), "ENOENT\n");
    Outcome::Pass
}

/// The command cannot signal a process of the worker, and its parent is PID 1.
pub fn e2e_pid_isolated(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let target = KillOnDrop(Command::new("sleep").arg("1700").spawn().unwrap());
    let pid = target.0.id();
    let check = format!("echo $PPID; kill -0 {pid}");
    // The control: outside the sandbox, the same command finds the process.
    let outside = Command::new("sh").args(["-c", &check]).output().unwrap();
    let (builder, _ws) = ns_backend(ctx);
    let out = run(ctx, &build(builder), &check);
    drop(target);
    assert_eq!(outside.status.code(), Some(0), "{outside:?}");
    let out = out.unwrap_or_else(|e| panic!("run: {e:?}"));
    assert_ne!(out.exit_code, Some(0), "found {pid}: {out:?}");
    assert!(out.stderr.contains("No such process"), "{out:?}");
    assert_eq!(out.stdout, "1\n", "{out:?}");
    Outcome::Pass
}

pub fn e2e_fixed_env_exact(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    if !has_proc(ctx) {
        return skip_or_fail(ctx, "the sandbox has no /proc");
    }
    assert!(std::env::vars_os().next().is_some());
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.fixed_env([("HELIKON_A", "a b"), ("EMPTY", "")]));
    // `env` is not exact, because `dash` adds `PWD`.
    let out = run(ctx, &backend, r"tr '\0' '\n' < /proc/$$/environ").unwrap();
    assert_eq!(
        out.stdout,
        format!("PATH={PATH}\nHELIKON_A=a b\nEMPTY=\n"),
        "{out:?}"
    );
    Outcome::Pass
}

pub fn e2e_fixed_env_non_utf8_passes(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, _ws) = ns_backend(ctx);
    let value = std::ffi::OsString::from_vec(vec![0xff, 0xfe]);
    let backend = build(builder.fixed_env([("HELIKON_B", value)]));
    let out = run(ctx, &backend, r#"printf %s "$HELIKON_B" | od -An -tx1"#).unwrap();
    assert_eq!(out.stdout.trim(), "ff fe", "{out:?}");
    Outcome::Pass
}

pub fn e2e_relay_round_trip(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    assert_eq!(hostile_ok(ctx, &format!("relay {PORT}")), "relay ok\n");
    Outcome::Pass
}

/// A part of the error of a worker whose init ended before its hello.
const MISSING_ENTRY: &str =
    "a possible cause is a missing call of `run_sandbox_init_if_requested()`";

pub fn e2e_missing_entry_fails_at_init_hello(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.init_program("/bin/true"));
    let start = Instant::now();
    let e = setup_error(run(ctx, &backend, "echo no"));
    assert_eq!(e.step, SandboxStep::InitHello, "{e:?}");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "the worker got no EOF"
    );
    assert!(e.detail.contains(MISSING_ENTRY), "{e:?}");
    Outcome::Pass
}

/// The file name of the copy of this binary that is a host without the entry call.
const NO_ENTRY: &str = "no-entry-host";
/// The most processes that one start of [`NO_ENTRY`] can make. The correct number is 2.
const MAX_COPIES: usize = 4;

/// The `main` of [`NO_ENTRY`]. It gives `None` in each other process.
///
/// The files next to the program are its arguments, because a copy gets only the init argument and
/// an empty environment.
pub fn no_entry_main() -> Option<i32> {
    let exe = std::env::current_exe().ok()?;
    if exe.file_name()? != NO_ENTRY {
        return None;
    }
    // Two limits, so that a chain of copies ends also when the backend does not stop it.
    // SAFETY: `alarm` has no preconditions. Its signal ends this process.
    unsafe { libc::alarm(20) };
    let dir = exe.parent().unwrap();
    let log = |line: &str| {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(dir.join("log"))
            .unwrap();
        std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
    };
    log("start");
    let starts = std::fs::read_to_string(dir.join("log")).unwrap();
    if starts.lines().filter(|l| *l == "start").count() >= MAX_COPIES {
        return Some(3);
    }

    let rootfs = PathBuf::from(std::fs::read_to_string(dir.join("rootfs")).unwrap());
    let ctx = Ctx::new(Some(rootfs.clone()), true);
    let (step, detail) = if dir.join("probe").exists() {
        let report = ctx
            .rt
            .block_on(probe_namespace_mode(NamespaceProbeParams::new(rootfs)));
        let e = report.outcome.unwrap_err();
        (e.step, e.detail)
    } else {
        let (builder, _ws) = ns_backend(&ctx);
        let e = setup_error(run(&ctx, &build(builder), "echo no"));
        (e.step, e.detail)
    };
    log(&format!("{step}: {detail}"));
    Some(1)
}

/// A host without the entry call gets an error, and its copy does not start a further copy.
pub fn e2e_missing_entry_makes_no_chain(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    for mode in ["run", "probe"] {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join(NO_ENTRY);
        std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let rootfs = ctx.rootfs.as_ref().unwrap().to_str().unwrap();
        std::fs::write(dir.path().join("rootfs"), rootfs).unwrap();
        std::fs::write(dir.path().join(mode), "").unwrap();

        let out = Command::new(&program).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{mode}: {out:?}");
        // The command line of a copy starts with `/proc/self/exe`, so look for the executable.
        let alive = |pid: &i32| {
            std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|exe| exe == program)
        };
        let end = Instant::now() + Duration::from_secs(2);
        while processes().iter().any(|(pid, _)| alive(pid)) {
            assert!(Instant::now() < end, "{mode}: a copy is still alive");
            std::thread::sleep(Duration::from_millis(20));
        }
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        let lines: Vec<_> = log.lines().collect();
        // The host, its one copy, the error of the copy, and the error of the host.
        assert_eq!(lines.len(), 4, "{mode}: {log}");
        assert_eq!(lines[..2], ["start", "start"], "{mode}: {log}");
        assert!(lines[2].starts_with("init_hello: "), "{mode}: {log}");
        assert!(
            lines[2].contains("`run_sandbox_init_if_requested()` is missing"),
            "{mode}: {log}"
        );
        assert!(lines[3].starts_with("init_hello: "), "{mode}: {log}");
        assert!(lines[3].contains(MISSING_ENTRY), "{mode}: {log}");
    }
    Outcome::Pass
}

pub fn e2e_hanging_init_fails_at_init_hello(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let dir = tempfile::tempdir().unwrap();
    let (builder, _ws) = ns_backend(ctx);
    let sleep = own_sleep(60);
    let backend = build(
        builder
            .init_program(script(&dir, &sleep))
            .timeout(Duration::from_secs(1)),
    );
    let (result, ()) = ctx.rt.block_on(async {
        tokio::join!(
            backend.run(ExecRequest::new("echo no")),
            // The init program is a host process, so it is not in a sandbox.
            wait_for(&sleep, |_, line| line.trim_end() == sleep)
        )
    });
    let e = setup_error(result);
    assert_eq!(e.step, SandboxStep::InitHello, "{e:?}");
    assert_gone(&sleep);
    Outcome::Pass
}

/// The init program can go away after `build()`.
pub fn e2e_failed_spawn_is_a_setup_error(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let dir = tempfile::tempdir().unwrap();
    let (builder, _ws) = ns_backend(ctx);
    let init = script(&dir, "exit 0");
    let backend = build(builder.init_program(&init));
    std::fs::remove_file(&init).unwrap();
    let e = setup_error(run(ctx, &backend, "echo no"));
    assert_eq!(e.step, SandboxStep::InitHello, "{e:?}");
    assert_eq!(e.errno, Some(libc::ENOENT), "{e:?}");
    Outcome::Pass
}

pub fn e2e_bad_command_is_refused_before_spawn(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let init = script(&dir, r#"echo x > "${0%/*}/marker""#);
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.init_program(&init));
    let long = "a".repeat(131_072);
    for command in ["echo a\0b", long.as_str()] {
        let refused = run(ctx, &backend, command);
        assert!(matches!(refused, Err(ToolError::Denied { .. })));
    }
    // `build()` refuses a bad variable. A unit test shows that `run()` also refuses it.
    for (name, value) in [("HELIKON_A", "a\0b"), ("HELIKON\0A", "a")] {
        let (builder, _ws) = ns_backend(ctx);
        let built = builder.fixed_env([(name, value)]).build();
        assert!(matches!(built, Err(OsSandboxError::Config(_))));
    }
    assert!(!marker.exists(), "the init program ran");
    // The control: a valid command starts the same script.
    assert!(run(ctx, &backend, "echo no").is_err());
    assert!(marker.exists());

    // The longest permitted command runs.
    let command = format!("exit 5 #{}", "a".repeat(131_071 - 8));
    assert_eq!(command.len(), 131_071);
    assert_eq!(run_ok(ctx, &command).exit_code, Some(5));
    Outcome::Pass
}

pub fn e2e_entry_refuses_a_direct_start(_ctx: &Ctx) -> Outcome {
    let datagram = UnixDatagram::unbound().unwrap();
    for with_wrong_socket in [false, true] {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.arg(SANDBOX_INIT_ARG);
        let fd = datagram.as_raw_fd();
        // SAFETY: the hook calls only `dup2` and `close`, which are async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                if with_wrong_socket {
                    // The source can be fd 3 already, and then `dup2` keeps its close-on-exec
                    // flag. So go through another number.
                    if libc::dup2(fd, 20) < 0 || libc::dup2(20, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(stderr.contains("fd 3"), "{stderr}");
    }
    Outcome::Pass
}

pub fn e2e_thread_before_entry_reports_user_namespace(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let dir = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let init = script(
        &dir,
        &format!("exec '{}' \"$1\" --thread-first", exe.display()),
    );
    let (builder, ws) = ns_backend(ctx);
    let marker = ws.path().join("ran");
    let backend = build(builder.init_program(init));
    let e = setup_error(run(ctx, &backend, "echo x > /workspace/ran"));
    assert_eq!(e.step, SandboxStep::UserNamespace, "{e:?}");
    assert_eq!(e.errno, Some(libc::EINVAL), "{e:?}");
    let want = "unshare EINVAL: a thread started before run_sandbox_init_if_requested";
    assert!(e.detail.contains(want), "{e:?}");
    assert!(!marker.exists(), "the command ran");
    Outcome::Pass
}

/// The first command holds an idle relay. It must not take the one permit.
pub fn e2e_concurrent_runs_share_one_permit(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, ws) = ns_backend(ctx);
    let backend = build(builder.max_relay_connections(1));
    let first = "echo x > /workspace/started; sleep 8";
    let started = ws.path().join("started");
    let round_trip = hostile_cmd(ctx, &format!("relay {PORT}"));
    let (a, (b, took)) = ctx.rt.block_on(async {
        tokio::join!(backend.run(ExecRequest::new(first)), async {
            // The relay starts before the command. So after the file exists, the relay is idle for
            // almost 8 s.
            let end = Instant::now() + Duration::from_secs(20);
            while !started.exists() {
                assert!(Instant::now() < end, "the first command did not start");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let start = Instant::now();
            let b = backend.run(ExecRequest::new(round_trip)).await;
            (b, start.elapsed())
        })
    });
    assert_eq!(a.unwrap().exit_code, Some(0));
    let b = b.unwrap();
    assert_eq!(b.exit_code, Some(0), "{b:?}");
    assert!(
        took < Duration::from_secs(6),
        "the idle relay held the permit"
    );
    Outcome::Pass
}

/// A sub-worker that runs one command. A test kills it.
///
/// `key` selects the command. The command must not be an argument: a scan for the processes of
/// the command would then also find the sub-worker.
pub fn worker_main(rootfs: &str, key: &str) -> i32 {
    if let Some(code) = crate::probe::worker(rootfs, key) {
        return code;
    }
    let sleep = own_sleep(9999);
    let command = match key {
        "submount" => return crate::fs::submount_worker(rootfs),
        "shared-mounts" => return crate::fs::shared_mounts_worker(rootfs),
        "image-proc" => return crate::fs::image_proc_worker(rootfs),
        "nproc-limit" => return crate::harden::nproc_limit_worker(rootfs),
        "fd-flood" => return crate::harden::fd_flood_worker(rootfs),
        "sleep" => sleep,
        "stop-group" => format!("setsid {sleep} & kill -STOP 0; {sleep}"),
        _ => panic!("unknown key `{key}`"),
    };
    let ctx = Ctx::new(Some(PathBuf::from(rootfs)), true);
    let out = run_ok(&ctx, &command);
    eprintln!("the sub-worker ended: {out:?}");
    1
}

/// Start a sub-worker. It gives also the `sleep` command that the sub-worker runs.
fn start_worker(ctx: &Ctx, key: &str) -> (KillOnDrop, String) {
    let worker = Command::new(std::env::current_exe().unwrap())
        .arg("__worker")
        .arg(ctx.rootfs.as_ref().unwrap())
        .arg(key)
        .spawn()
        .unwrap();
    let sleep = sleep_of(worker.id(), 9999);
    (KillOnDrop(worker), sleep)
}

pub fn e2e_worker_death_kills_sandbox(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (worker, sleep) = start_worker(ctx, "sleep");
    ctx.rt.block_on(wait_for_command(&sleep));
    drop(worker);
    assert_gone(&sleep);
    Outcome::Pass
}

/// Wait until a process in a sandbox with `text` in its command line is stopped by a signal.
async fn wait_for_stopped(text: &str) {
    wait_for(text, |pid, line| {
        line.contains(text)
            && in_sandbox(pid)
            && status_line(pid, "State:").is_some_and(|s| s.starts_with('T'))
    })
    .await;
    // The same `kill` call signals the whole group. Give every member time to stop.
    tokio::time::sleep(Duration::from_millis(200)).await;
}

/// A stopped stage 1 does not see that the worker is gone.
pub fn e2e_command_cannot_signal_stage1(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (worker, sleep) = start_worker(ctx, "stop-group");
    ctx.rt.block_on(wait_for_stopped(&sleep));
    drop(worker);
    assert_gone(&sleep);
    Outcome::Pass
}

/// A command that signals its group, or all processes that it sees, cannot outlive the run.
pub fn e2e_group_signals_do_not_stop_the_cleanup(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let sleep = own_sleep(1600);
    for signal in ["-STOP 0", "-STOP -1"] {
        let command = format!("setsid {sleep} & sleep 0.2; kill {signal}; {sleep}");
        let (builder, _ws) = ns_backend(ctx);
        let backend = build(builder.timeout(Duration::from_secs(2)));
        let (out, ()) = ctx.rt.block_on(async {
            tokio::join!(
                backend.run(ExecRequest::new(&command)),
                wait_for_stopped(&sleep)
            )
        });
        let out = out.unwrap_or_else(|e| panic!("{signal}: {e:?}"));
        assert!(out.timed_out, "{signal}: {out:?}");
        assert_eq!(out.exit_code, None, "{signal}");
        assert_eq!(out.stderr, "", "{signal}");
        assert_gone(&sleep);

        let (builder, _ws) = ns_backend(ctx);
        let backend = build(builder);
        ctx.rt.block_on(async {
            tokio::select! {
                out = backend.run(ExecRequest::new(&command)) => {
                    panic!("{signal}: the command must still run: {out:?}")
                }
                () = wait_for_stopped(&sleep) => {}
            }
        });
        assert_gone(&sleep);
    }

    // The shell is in the group, so this is a signal death of the command. The output stays.
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder);
    let command = format!("echo before; setsid {sleep} & sleep 1; kill -KILL 0; echo after");
    let (out, ()) = ctx.rt.block_on(async {
        tokio::join!(
            backend.run(ExecRequest::new(command)),
            wait_for_command(&sleep)
        )
    });
    let out = out.unwrap_or_else(|e| panic!("run: {e:?}"));
    assert_eq!(out.stdout, "before\n", "{out:?}");
    assert_eq!(out.stderr, "", "{out:?}");
    assert_eq!(out.exit_code, None, "{out:?}");
    assert!(!out.timed_out, "{out:?}");
    assert_gone(&sleep);
    Outcome::Pass
}

/// The pid of stage 1: the init process whose parent is this process.
fn stage1_pid() -> i32 {
    let me = std::process::id() as i32;
    let mut inits = matching(SANDBOX_INIT_ARG);
    inits.retain(|(pid, _)| parent_of(*pid) == Some(me));
    match inits[..] {
        [(pid, _)] => pid,
        _ => panic!("expected one stage 1 process: {inits:?}"),
    }
}

pub fn e2e_stage1_death_kills_sandbox(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder);
    let sleep = own_sleep(9999);
    let (out, ()) = ctx.rt.block_on(async {
        tokio::join!(backend.run(ExecRequest::new(&sleep)), async {
            wait_for_command(&sleep).await;
            kill(stage1_pid());
        })
    });
    let out = out.unwrap();
    assert_eq!(out.exit_code, None);
    assert!(!out.timed_out);
    assert_gone(&sleep);
    Outcome::Pass
}

pub fn e2e_background_job_does_not_hold_run(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder);
    let start = Instant::now();
    let sleep = own_sleep(100);
    let command = format!("{sleep} & sleep 1; echo done");
    // The shell waits for 1 s, so that the test can see the background job.
    let (out, ()) = ctx.rt.block_on(async {
        tokio::join!(
            backend.run(ExecRequest::new(command)),
            wait_for_command(&sleep)
        )
    });
    let out = out.unwrap_or_else(|e| panic!("run: {e:?}"));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(out.stdout, "done\n");
    assert_eq!(out.exit_code, Some(0));
    assert_gone(&sleep);
    Outcome::Pass
}

/// The command must get only fds 0, 1 and 2.
pub fn e2e_command_gets_three_fds(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    if !has_proc(ctx) {
        return skip_or_fail(ctx, "the sandbox has no /proc");
    }
    // `ls` opens the directory itself. That fd gets the lowest free number, 3.
    let out = run_ok(ctx, "ls /proc/self/fd");
    assert_eq!(out.stdout, "0\n1\n2\n3\n", "{out:?}");
    Outcome::Pass
}
