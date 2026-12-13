//! The pluggable [`ExecutionBackend`] that [`crate::BashTool`] runs against, and
//! the shared types describing a backend's *containment* (distinct from the
//! runner's *approval* policy and from resource-capping).

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use paigasus_helikon_core::ToolError;

mod host;
pub use host::{HostBackend, HostBackendBuilder};

#[cfg(windows)]
mod job_object;
#[cfg(windows)]
use job_object::JobObject;

#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod os_sandbox;
#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use os_sandbox::{OsSandboxBackend, OsSandboxBackendBuilder, OsSandboxError};

#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod ns;

#[cfg(all(feature = "os-sandbox", target_os = "macos"))]
mod os_sandbox_seatbelt;
#[cfg(all(feature = "os-sandbox", target_os = "macos"))]
pub use os_sandbox_seatbelt::{OsSandboxBackend, OsSandboxBackendBuilder, OsSandboxError};

#[cfg(feature = "microvm")]
mod forkd;
#[cfg(feature = "microvm")]
/// forkd microVM backend types.
pub use forkd::{ForkdBackend, ForkdBackendBuilder, ForkdError, ReconcileReport};

/// Default wall-clock timeout for a command (matches the SMA-328 `BashTool`).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Default per-stream output cap, in bytes (1 MiB).
pub const DEFAULT_MAX_OUTPUT: usize = 1 << 20;

/// Environment variable names a child process receives when the caller does not
/// override the allowlist with [`HostBackendBuilder::env_allowlist`].
///
/// The list is platform-specific, because a minimal-but-working environment is:
///
/// - **unix:** `PATH`, `HOME`
/// - **Windows:** `PATH`, `SystemRoot`, `PATHEXT`, `TEMP`, `TMP`, `USERPROFILE`,
///   `APPDATA`, `LOCALAPPDATA`
///
/// Both lists are spelled out because docs.rs renders only the Linux build, so a
/// Windows reader would otherwise see the unix arm and nothing else.
///
/// `env_allowlist` *replaces* this list rather than extending it. To keep the
/// platform defaults and add your own name:
///
/// ```
/// use paigasus_helikon_tools::DEFAULT_ENV_ALLOWLIST;
///
/// let names: Vec<&str> =
///     DEFAULT_ENV_ALLOWLIST.iter().copied().chain(["MY_VAR"]).collect();
/// assert!(names.contains(&"PATH"));
/// assert!(names.contains(&"MY_VAR"));
/// ```
#[cfg(unix)]
pub const DEFAULT_ENV_ALLOWLIST: &[&str] = &["PATH", "HOME"];

/// Environment variable names a child process receives when the caller does not
/// override the allowlist.
///
/// The list is platform-specific, because a minimal-but-working environment is:
///
/// - **unix:** `PATH`, `HOME`
/// - **Windows:** `PATH`, `SystemRoot`, `PATHEXT`, `TEMP`, `TMP`, `USERPROFILE`,
///   `APPDATA`, `LOCALAPPDATA`
///
/// Both lists are spelled out here (rather than one arm pointing at the other)
/// because docs.rs renders only the Linux build, so a Windows reader building
/// this crate's rustdoc locally would otherwise follow a pointer to an arm that
/// does not exist on this target.
#[cfg(windows)]
pub const DEFAULT_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "SystemRoot",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
];

/// A backend that runs one shell command under some containment tier.
///
/// Object-safe and not generic over the agent context, so one value is shared as
/// `Arc<dyn ExecutionBackend>` across agents of any context type. Swapping the
/// backend needs no change to [`crate::BashTool`] or agent code.
#[async_trait]
pub trait ExecutionBackend: Send + Sync {
    /// Run `req.command` to completion under this backend's containment.
    async fn run(&self, req: ExecRequest) -> Result<ExecOutput, ToolError>;

    /// What this backend actually enforces — surfaced in docs, the model-facing
    /// tool description, and traces. Describes *containment*, not approval.
    fn guarantees(&self) -> SandboxGuarantees;
}

/// A request to run one shell command. `#[non_exhaustive]` so per-call knobs
/// (stdin, env overrides) can be added later without a breaking change.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ExecRequest {
    /// The shell command (`sh -c <command>` on unix, `cmd /C` on Windows).
    pub command: String,
}

impl ExecRequest {
    /// Build a request from a command string.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
        }
    }
}

/// The captured result of one command run. Non-zero exit, timeout, and
/// truncation are *normal results* the model inspects — never errors.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ExecOutput {
    /// Captured stdout (lossy UTF-8, truncated at the backend's output cap).
    pub stdout: String,
    /// Captured stderr (lossy UTF-8, truncated at the backend's output cap).
    pub stderr: String,
    /// Process exit code. Always `None` when [`ExecOutput::timed_out`] is `true`,
    /// and `None` for a process killed by a signal — a killed process has no
    /// meaningful exit code. Implementors of [`ExecutionBackend`] must uphold
    /// this on every platform.
    pub exit_code: Option<i32>,
    /// Whether the command was killed because it exceeded the timeout.
    ///
    /// On unix and Windows a timeout kills the whole spawned subtree, not just
    /// the direct child. On unix the process group gets `SIGSTOP`, then
    /// `SIGKILL`, so that the death of one member cannot wake another member into
    /// user code before that member is also killed. On Windows the Job Object is
    /// terminated. On any other target no subtree mechanism is available and only
    /// the direct child is killed.
    ///
    /// Accepted gaps on unix: a `ptrace` tracer, a waiter that uses
    /// `WUNTRACED`, or a parent's `SIGCHLD` handler (without `SA_NOCLDSTOP`)
    /// sees the stop and can act on it before the `SIGKILL` arrives; on macOS, a
    /// process that a member forks between the two signals is not stopped and can
    /// run until the `SIGKILL` reaches it; a process that leaves the group
    /// (`setpgid`, `setsid`) survives; and if either signal fails for a reason
    /// other than the group being gone, a warning is emitted on the
    /// `paigasus::tools::exec` target (after a failed `SIGKILL`, survivors may
    /// stay stopped or keep running).
    ///
    /// One accepted gap on Windows: a process spawned in the brief window
    /// between the shell starting and its assignment to the job object is not a
    /// member, and survives. Closing it requires APIs that are nightly-only on
    /// stable Rust today.
    ///
    /// A second, degraded-path gap: if the job object cannot be created or its
    /// termination call fails, only the direct child is killed and a warning is
    /// emitted on the `paigasus::tools::exec` target.
    pub timed_out: bool,
    /// Whether either stream was truncated at the output cap.
    pub truncated: bool,
}

impl ExecOutput {
    /// Construct an `ExecOutput` from all fields.
    pub fn new(
        stdout: String,
        stderr: String,
        exit_code: Option<i32>,
        timed_out: bool,
        truncated: bool,
    ) -> Self {
        Self {
            stdout,
            stderr,
            exit_code,
            timed_out,
            truncated,
        }
    }
}

/// The isolation level enforced on one axis (filesystem / network / syscalls).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Isolation {
    /// No OS enforcement — the command has the same access this process does.
    None,
    /// Enforced by an OS kernel mechanism (Landlock / seccomp-bpf).
    OsKernel,
    /// Isolated by a hardware-virtualization (KVM/hypervisor) boundary — a
    /// separate guest kernel. `Virtualized` means the whole machine is isolated,
    /// **not** that any one axis is filtered: a microVM does not filter syscalls
    /// the way `OsKernel` (seccomp) does — the guest issues syscalls to its own
    /// kernel. Stronger overall than `OsKernel`, but read each axis as "behind a
    /// VM boundary," not "restricted by an allowlist."
    Virtualized,
    /// Egress is filtered by an allow/deny **domain** policy at a CONNECT/HTTP
    /// proxy (application layer). `Proxied` is meaningful **only in the layered
    /// deployment**: a per-VM netns default-deny that drops all egress except the
    /// proxy path (and DNS to a vetted resolver). Without that L3/L4 default-deny,
    /// non-proxy-aware clients, DNS (UDP/53), QUIC/HTTP-3 (UDP/443), and raw TCP
    /// **escape** — the proxy never sees them. The backend cannot verify the host's
    /// netns rules, so this tier reflects an operator attestation (see
    /// `ForkdBackendBuilder::enforce_egress`), the same trust model the other tiers
    /// apply to the kernel/hypervisor. Read as "HTTP/S egress is domain-filtered,
    /// given the netns default-deny," not "all packets are blocked."
    Proxied,
}

/// What a backend enforces, surfaced to docs / traces / the tool description.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SandboxGuarantees {
    /// Filesystem containment.
    pub filesystem: Isolation,
    /// Network containment.
    pub network: Isolation,
    /// Syscall containment.
    pub syscalls: Isolation,
    /// Short human label, e.g. `"host (no containment)"`.
    pub label: &'static str,
}

impl SandboxGuarantees {
    /// Construct a `SandboxGuarantees` from all axes.
    pub fn new(
        filesystem: Isolation,
        network: Isolation,
        syscalls: Isolation,
        label: &'static str,
    ) -> Self {
        Self {
            filesystem,
            network,
            syscalls,
            label,
        }
    }
}

/// Resource limits applied to a command via `setrlimit` (unix). Each `None`
/// leaves the inherited limit. See `HostBackend` for the default policy.
///
/// Not `#[non_exhaustive]`: this is user-built config (struct-literal
/// construction from consumer code and integration tests); adding a field later
/// is an accepted 0.x breaking change.
#[derive(Debug, Clone, Default)]
pub struct ResourceLimits {
    /// `RLIMIT_CPU` — CPU seconds.
    pub cpu_seconds: Option<u64>,
    /// `RLIMIT_FSIZE` — max bytes a single file write may reach.
    pub file_size_bytes: Option<u64>,
    /// `RLIMIT_AS` — virtual address-space cap. Approximate; off by default
    /// because it spuriously kills threaded/`mmap`-heavy programs.
    pub address_space_bytes: Option<u64>,
}

/// Internal config every backend shares; consumed by [`spawn_capped`].
pub(crate) struct ExecConfig {
    pub(crate) cwd: PathBuf,
    pub(crate) env_allowlist: Vec<String>,
    pub(crate) timeout: Duration,
    pub(crate) max_output_bytes: usize,
}

use std::process::Stdio;
use tokio::io::AsyncReadExt;

/// Grace period for reaping a killed process and draining its pipes.
const GRACE: Duration = Duration::from_secs(5);

/// Spawn `command` under `cfg`, draining stdout/stderr concurrently, killing the
/// whole process subtree on timeout — a process group on unix, a Job Object on
/// Windows. `prefix`, when non-empty, is prepended as
/// `program [args...]` ahead of `sh -c <command>` (used by the macOS Seatbelt
/// backend to wrap the shell in `sandbox-exec`). `configure_child` runs in the
/// **parent** to install backend-specific `pre_exec` hooks before spawn.
pub(crate) async fn spawn_capped(
    cfg: &ExecConfig,
    prefix: &[OsString],
    command: &str,
    configure_child: impl FnOnce(&mut tokio::process::Command),
) -> Result<ExecOutput, ToolError> {
    let mut cmd = build_command(prefix, command);
    cmd.current_dir(&cfg.cwd)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in &cfg.env_allowlist {
        // `var_os`, not `var`: a value that is not valid Unicode must be passed
        // through, not silently dropped. `Command::env` takes `AsRef<OsStr>`.
        if let Some(val) = std::env::var_os(name) {
            cmd.env(name, val);
        }
    }
    #[cfg(unix)]
    {
        // New process group so a timeout can kill the whole subtree.
        cmd.process_group(0);
    }
    configure_child(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| ToolError::Other(anyhow::anyhow!("failed to spawn shell: {e}")))?;

    #[cfg(unix)]
    let pgid = child.id();

    // Assign as the very next statement after spawn: a grandchild spawned in
    // the window before this lands escapes the job (accepted gap, SMA-613).
    //
    // Held as `Result`, not `Option`: the timeout path below needs the cause of
    // a failed assign, not just the fact that it failed, so an operator seeing
    // "containment degraded" on the timeout warning also sees why.
    #[cfg(windows)]
    let job: Result<JobObject, std::io::Error> = match child.raw_handle() {
        Some(handle) => JobObject::assign(handle).inspect_err(|e| {
            tracing::debug!(
                target: "paigasus::tools::exec",
                error = %e,
                "could not put the child in a job object; a timeout will kill only \
                 the direct child"
            );
        }),
        // `raw_handle()` is `None` once the child has exited — vanishingly rare
        // this soon after spawn, but it degrades the same way.
        None => {
            tracing::debug!(
                target: "paigasus::tools::exec",
                "child had already exited before it could be put in a job object; \
                 a timeout will kill only the direct child"
            );
            Err(std::io::Error::other(
                "child had already exited before it could be put in a job object",
            ))
        }
    };

    let stdout_pipe = child.stdout.take().expect("piped stdout");
    let stderr_pipe = child.stderr.take().expect("piped stderr");

    let cap = cfg.max_output_bytes;
    let out_handle = tokio::spawn(read_capped(stdout_pipe, cap));
    let err_handle = tokio::spawn(read_capped(stderr_pipe, cap));

    let mut timed_out = false;
    let exit_code: Option<i32> = match tokio::time::timeout(cfg.timeout, child.wait()).await {
        Ok(status) => status.map_err(|e| ToolError::Other(e.into()))?.code(),
        Err(_) => {
            timed_out = true;
            #[cfg(unix)]
            {
                if let Some(pid) = pgid {
                    kill_process_group(pid);
                }
            }
            #[cfg(windows)]
            {
                // Any Win32 failure — including a failed terminate — degrades to
                // exactly today's behaviour. Without the `start_kill` fallback a
                // failed terminate would kill *nothing*, not even `cmd.exe`,
                // which is strictly worse than not having the job at all.
                let cause: Option<String> = match job.as_ref() {
                    Ok(j) => j.terminate().err().map(|e| e.to_string()),
                    Err(e) => Some(e.to_string()),
                };
                if let Some(cause) = cause {
                    // `start_kill()` can itself fail, and its error is not one the
                    // caller ever sees: a timed-out run reports `timed_out: true`
                    // and never returns `Err`, per the timeout contract. Record the
                    // outcome instead of dropping it — otherwise the one case where
                    // even the direct child survives is indistinguishable in the log
                    // from the case where only its grandchildren did.
                    let fallback = match child.start_kill() {
                        Ok(()) => "direct child killed".to_owned(),
                        Err(e) => format!("start_kill also failed: {e}"),
                    };
                    tracing::warn!(
                        target: "paigasus::tools::exec",
                        cause = %cause,
                        fallback = %fallback,
                        "job object kill unavailable; processes the child spawned may \
                         have survived the timeout"
                    );
                }
            }
            #[cfg(not(any(unix, windows)))]
            {
                let _ = child.start_kill();
            }
            // Reap the child (bounded by GRACE) but ignore its status: a killed
            // process has no meaningful exit code. On Windows, `TerminateJobObject`
            // and its `start_kill()`/`TerminateProcess` fallback both assign a real
            // exit code; on unix the child can still win the race to exit normally
            // before the group `SIGSTOP`/`SIGKILL` lands. All of those would
            // otherwise contradict the `ExecOutput::exit_code` contract.
            let _ = tokio::time::timeout(GRACE, child.wait()).await;
            None
        }
    };

    let ((stdout, out_trunc), (stderr, err_trunc)) =
        tokio::join!(join_reader(out_handle), join_reader(err_handle));

    Ok(ExecOutput {
        stdout,
        stderr,
        exit_code,
        timed_out,
        truncated: out_trunc || err_trunc,
    })
}

/// Build the platform shell command without yet setting cwd/env. `prefix`, when
/// non-empty, is prepended as `program [args...]` before `sh -c <command>` — used
/// by the macOS Seatbelt backend to wrap the shell in `sandbox-exec`. Empty for
/// the host and Linux backends.
fn build_command(prefix: &[OsString], command: &str) -> tokio::process::Command {
    #[cfg(unix)]
    {
        match prefix.split_first() {
            Some((program, rest)) => {
                let mut c = tokio::process::Command::new(program);
                c.args(rest).arg("sh").arg("-c").arg(command);
                c
            }
            None => {
                let mut c = tokio::process::Command::new("sh");
                c.arg("-c").arg(command);
                c
            }
        }
    }
    #[cfg(windows)]
    {
        // `prefix` is always empty on Windows; bind it to avoid `unused_variables`
        // under `-D warnings` (clippy itself runs on ubuntu only, but
        // `test (windows-latest, stable)` is a required gate and compiles this
        // arm, so an unused-variable warning here would still be visible).
        let _ = prefix;
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/C").arg(command);
        c
    }
}

/// Kill every process in the process group `pgid` on a timeout (SMA-710).
///
/// Stops the group first, then kills it, so that the death of one member cannot
/// wake another member into user code before that member is also killed. A
/// single group `SIGKILL` is not enough on macOS: the kernel signals members
/// one at a time, and a parent woken from `wait4` by a dead child could run its
/// next command before its own `SIGKILL` took effect.
///
/// The two `kill` calls must stay back-to-back and synchronous: never put an
/// `.await`, a lock, or other work between them. No `SIGCONT` is sent: `SIGKILL`
/// terminates a stopped process. A failure of either signal, other than
/// `ESRCH` (the group is gone), is logged as a warning.
#[cfg(unix)]
fn kill_process_group(pgid: u32) {
    // pid < 4_194_304 on supported platforms, so the cast and negation are valid.
    let target = -(pgid as i32);
    // SAFETY: `kill` has no memory-safety preconditions.
    let stop_err =
        (unsafe { libc::kill(target, libc::SIGSTOP) } != 0).then(std::io::Error::last_os_error);
    // SAFETY: as above.
    let kill_err =
        (unsafe { libc::kill(target, libc::SIGKILL) } != 0).then(std::io::Error::last_os_error);

    // ESRCH on the SIGKILL means the group is already gone, so there is nothing
    // to warn about. Any other errno, including EPERM, is not treated as
    // benign: on Linux, EPERM means no member accepted the signal (for example
    // a member changed credentials), so a member can survive; on macOS, EPERM
    // can mean either that only zombies remain or that permission was denied,
    // and the two cannot be told apart here, so a rare harmless warning (a
    // leader that exited but is not yet reaped) is accepted over a silent
    // containment failure. A failed SIGSTOP with a successful SIGKILL means
    // the stop barrier was not established (for example an SELinux policy with
    // separate sigstop/sigkill permissions).
    match kill_err.as_ref() {
        Some(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
        Some(e) => {
            tracing::warn!(
                target: "paigasus::tools::exec",
                error = %e,
                stop_error = ?stop_err.as_ref().map(ToString::to_string),
                pgid,
                "process group SIGKILL failed on timeout; processes of the timed-out \
                 command may have survived, stopped or still running"
            );
        }
        None => {
            if let Some(e) = stop_err.as_ref() {
                if e.raw_os_error() != Some(libc::ESRCH) {
                    tracing::warn!(
                        target: "paigasus::tools::exec",
                        error = %e,
                        pgid,
                        "process group SIGSTOP failed on timeout; a member may have run \
                         user code before the SIGKILL took effect"
                    );
                }
            }
        }
    }
}

async fn join_reader(handle: tokio::task::JoinHandle<(String, bool)>) -> (String, bool) {
    let abort = handle.abort_handle();
    match tokio::time::timeout(GRACE, handle).await {
        Ok(Ok(captured)) => captured,
        _ => {
            abort.abort();
            // Discard partial output on timeout, deliberately. The test
            // `timeout_kills_the_whole_subtree` relies on this: a subtree survivor
            // holds the pipe open, so the empty result is how it detects one
            // (SMA-710). Returning partial output here would silently disable
            // that check.
            (String::new(), false)
        }
    }
}

async fn read_capped<R>(pipe: R, cap: usize) -> (String, bool)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut buf = Vec::new();
    let _ = pipe.take((cap as u64) + 1).read_to_end(&mut buf).await;
    let truncated = buf.len() > cap;
    buf.truncate(cap);
    (String::from_utf8_lossy(&buf).into_owned(), truncated)
}

/// Apply `limits` to the current process via `setrlimit`. Async-signal-safe
/// (only `setrlimit` syscalls, no allocation) so it is callable from `pre_exec`.
#[cfg(unix)]
pub(crate) fn apply_rlimits(limits: &ResourceLimits) -> std::io::Result<()> {
    // SAFETY: setrlimit with a stack-allocated rlimit is async-signal-safe.
    unsafe {
        // The resource arg's type differs per target (`c_int` on macOS/BSD/musl,
        // `__rlimit_resource_t` on Linux glibc), so it is inferred from the
        // platform's `RLIMIT_*` constants rather than fixed to one type.
        let set = |res, val: u64| -> std::io::Result<()> {
            let rl = libc::rlimit {
                rlim_cur: val as libc::rlim_t,
                rlim_max: val as libc::rlim_t,
            };
            if libc::setrlimit(res, &rl) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        };
        if let Some(s) = limits.cpu_seconds {
            set(libc::RLIMIT_CPU, s)?;
        }
        if let Some(b) = limits.file_size_bytes {
            set(libc::RLIMIT_FSIZE, b)?;
        }
        if let Some(b) = limits.address_space_bytes {
            set(libc::RLIMIT_AS, b)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::DEFAULT_ENV_ALLOWLIST;

    /// Exact equality, not `contains`: this is what stops a future change from
    /// quietly adding a credential-bearing name to either platform's default.
    #[test]
    #[cfg(unix)]
    fn unix_default_allowlist_is_unchanged() {
        assert_eq!(
            DEFAULT_ENV_ALLOWLIST,
            ["PATH", "HOME"].as_slice(),
            "SMA-614 must not widen the unix default"
        );
    }

    /// The Windows list must stay the minimum-to-function set the spec argues
    /// for. `COMSPEC`, `windir` and `HOME` were considered and excluded.
    #[test]
    #[cfg(windows)]
    fn windows_default_allowlist_is_the_agreed_set() {
        assert_eq!(
            DEFAULT_ENV_ALLOWLIST,
            [
                "PATH",
                "SystemRoot",
                "PATHEXT",
                "TEMP",
                "TMP",
                "USERPROFILE",
                "APPDATA",
                "LOCALAPPDATA",
            ]
            .as_slice(),
            "SMA-614 pins the Windows default; changing it needs a spec update"
        );
    }
}
