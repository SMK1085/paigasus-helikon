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
#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use ns::{
    probe_namespace_mode, NamespaceBuilder, NamespaceProbeParams, NamespaceProbeReport,
    NamespaceSetupError, ProbeFailure, RelayConnector, SandboxStep,
};

#[cfg(feature = "os-sandbox")]
mod sandbox_init;
#[cfg(feature = "os-sandbox")]
pub use sandbox_init::{run_sandbox_init_if_requested, SANDBOX_INIT_ARG};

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
    /// user code before that member is also killed. The namespace mode of the OS
    /// sandbox on Linux works differently. The worker closes the lifeline, and stage 1
    /// kills PID 1 and reaps it. The kernel frees PID 1 only after all other processes of
    /// the namespace are gone, so `run()` returns after the last process. If stage 1 does
    /// not end within two seconds, the run writes a `warn` and sends `SIGKILL` to the
    /// process group. The remaining limits are a dropped run future (the group `SIGKILL`
    /// only) and a process in uninterruptible sleep.
    /// On Windows the Job Object is terminated. On any other target no subtree
    /// mechanism is available and only the direct child is killed.
    ///
    /// Accepted gaps on unix: a `ptrace` tracer, a waiter that uses
    /// `WUNTRACED`, or a parent's `SIGCHLD` handler (without `SA_NOCLDSTOP`)
    /// sees the stop and can act on it before the `SIGKILL` arrives; on macOS, a
    /// process that a member forks between the two signals is not stopped and can
    /// run until the `SIGKILL` reaches it; a process that leaves the group
    /// (`setpgid`, `setsid`) survives, except in the namespace mode; and if either signal fails for a reason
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
    /// IP egress can leave only through a proxy, and the proxy owns the **domain** policy. The
    /// backend cannot verify that policy, and it reports `Proxied` also when the proxy filters
    /// nothing. What stops all other IP egress (the L3/L4 default-deny) depends on the backend:
    ///
    /// - **Namespace mode of the OS sandbox** (`OsSandboxBackend::namespaced`, Linux):
    ///   **backend-enforced**. Each command has a private network namespace in which only `lo`
    ///   is up. The one way out of the network namespace is a TCP listener that the backend
    ///   relays to the stream of the host's `RelayConnector`. The backend does not inspect the
    ///   bytes, so the domain policy belongs to the peer of the connector. This does not cover
    ///   Unix sockets that have a path: a command can connect to a host socket in the workspace
    ///   or in `rootfs_dir`, so the host must put none there.
    /// - **`ForkdBackend`**: **operator-attested**. An allow/deny domain policy is applied at a
    ///   CONNECT/HTTP proxy (application layer). This is meaningful **only in the layered
    ///   deployment**: a per-VM netns default-deny that drops all egress except the proxy path
    ///   (and DNS to a vetted resolver). Without that L3/L4 default-deny, non-proxy-aware
    ///   clients, DNS (UDP/53), QUIC/HTTP-3 (UDP/443), and raw TCP **escape** — the proxy never
    ///   sees them. The backend cannot verify the host's netns rules (see
    ///   `ForkdBackendBuilder::enforce_egress`). Read it as "HTTP/S egress is domain-filtered,
    ///   given the netns default-deny," not "all packets are blocked."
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
    /// Variables that the child gets in addition to the allowlist. They override it.
    pub(crate) fixed_env: Vec<(OsString, OsString)>,
    pub(crate) timeout: Duration,
    pub(crate) max_output_bytes: usize,
}

use std::process::Stdio;
use tokio::io::AsyncReadExt;

/// Grace period for reaping a killed process and draining its pipes.
const GRACE: Duration = Duration::from_secs(5);

/// How long the run waits for a child that `SpawnHooks::begin_stop` asked to end,
/// before the group kill. The teardown of a sandbox normally takes milliseconds.
/// A longer wait means a stuck process, and then the group kill is the right
/// action. Raise this value only after a measurement.
// Only the Linux namespace backend uses this constant.
#[cfg_attr(
    not(all(
        feature = "os-sandbox",
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )),
    allow(dead_code)
)]
pub(crate) const STOP_LIMIT: Duration = Duration::from_secs(2);

/// How the child is separated from the process group of this process.
#[derive(Debug, Clone, Copy)]
pub(crate) enum GroupMode {
    /// A new process group on unix, and a Job Object on Windows. No drop guard:
    /// a dropped run future does not kill the command.
    ProcessGroup,
    /// A new session with no controlling terminal. A drop guard kills the group
    /// when the run ends before the child is reaped.
    // Only the Linux namespace backend uses this variant.
    #[cfg(unix)]
    #[cfg_attr(
        not(all(
            feature = "os-sandbox",
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )),
        allow(dead_code)
    )]
    NewSession,
}

/// Work that a backend does around the wait for its child.
#[async_trait]
pub(crate) trait SpawnHooks: Send {
    /// Gives the error for a child that cannot start. No other hook runs then.
    fn spawn_failed(&mut self, error: std::io::Error) -> ToolError {
        ToolError::Other(anyhow::anyhow!("failed to spawn shell: {error}"))
    }

    /// Runs after the spawn, under the same deadline as the wait. An error kills
    /// the group, and the run returns that error.
    async fn after_spawn(&mut self) -> Result<(), ToolError>;

    /// Gives the error for a deadline that arrives while `after_spawn` runs. It
    /// runs before `after_wait`.
    fn setup_timed_out(&mut self) -> ToolError;

    /// Called once on a deadline after a complete setup. `Some(limit)`: the hook
    /// has asked the child to end. The run waits up to `limit` before the group
    /// kill. `None`: the run does the group kill at once.
    fn begin_stop(&mut self) -> Option<Duration> {
        None
    }

    /// Runs one time after the wait for the child, on each path that returns. It
    /// does not run when the spawn fails or when the caller drops the future.
    fn after_wait(&mut self);
}

/// Hooks that do nothing.
pub(crate) struct NoHooks;

#[async_trait]
impl SpawnHooks for NoHooks {
    async fn after_spawn(&mut self) -> Result<(), ToolError> {
        Ok(())
    }

    fn setup_timed_out(&mut self) -> ToolError {
        // Not reached: `after_spawn` is always ready, so no deadline can arrive.
        ToolError::Other(anyhow::anyhow!("the command setup timed out"))
    }

    fn after_wait(&mut self) {}
}

/// Kills the process group of a child on drop, unless it is disarmed.
///
/// Disarm it only when `wait()` returned a status. Before that, the child is
/// alive or a zombie, so its pid cannot belong to another process. After that,
/// it can.
#[cfg(unix)]
struct GroupKillGuard {
    pgid: Option<u32>,
}

#[cfg(unix)]
impl GroupKillGuard {
    fn disarm(&mut self) {
        self.pgid = None;
    }
}

#[cfg(unix)]
impl Drop for GroupKillGuard {
    fn drop(&mut self) {
        if let Some(pgid) = self.pgid {
            // Only this mode arms the guard.
            kill_process_group(pgid, GroupMode::NewSession);
        }
    }
}

/// Spawn `command` under `cfg`, draining stdout/stderr concurrently, killing the
/// whole process subtree on timeout — a process group on unix, a Job Object on
/// Windows. `prefix`, when non-empty, is prepended as
/// `program [args...]` ahead of `sh -c <command>` (used by the macOS Seatbelt
/// backend to wrap the shell in `sandbox-exec`). `configure_child` runs in the
/// **parent** to install backend-specific `pre_exec` hooks before spawn.
///
/// A dropped future does not kill the command (see [`GroupMode::ProcessGroup`]).
pub(crate) async fn spawn_capped(
    cfg: &ExecConfig,
    prefix: &[OsString],
    command: &str,
    configure_child: impl FnOnce(&mut tokio::process::Command),
) -> Result<ExecOutput, ToolError> {
    spawn_prepared(
        cfg,
        build_command(prefix, command),
        GroupMode::ProcessGroup,
        &mut NoHooks,
        configure_child,
    )
    .await
}

/// Run the pre-built `cmd` under `cfg`. This is the one spawn path of all local
/// backends.
///
/// It sets the working directory, the environment, the group mode and the
/// standard streams of `cmd`, and then calls `configure` in the **parent**. So a
/// `pre_exec` hook that `configure` adds runs after `setsid`.
///
/// `hooks.after_spawn()` and the wait share one `cfg.timeout`. A deadline during
/// the wait is a normal result with `timed_out: true`. A deadline during
/// `after_spawn` is the error from `hooks.setup_timed_out()`.
pub(crate) async fn spawn_prepared(
    cfg: &ExecConfig,
    mut cmd: tokio::process::Command,
    group: GroupMode,
    hooks: &mut dyn SpawnHooks,
    configure: impl FnOnce(&mut tokio::process::Command),
) -> Result<ExecOutput, ToolError> {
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
    for (name, val) in &cfg.fixed_env {
        cmd.env(name, val);
    }
    match group {
        GroupMode::ProcessGroup => {
            // New process group so a timeout can kill the whole subtree.
            #[cfg(unix)]
            cmd.process_group(0);
        }
        #[cfg(unix)]
        GroupMode::NewSession => {
            // `setsid` also makes a new process group with `pgid == pid`. Do not
            // set `process_group(0)` too: `setsid` fails for a group leader.
            //
            // SAFETY: the hook runs in the forked child before `exec`. It calls
            // only `setsid`, which is async-signal-safe, and reads `errno`. It
            // does not allocate or lock.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
    configure(&mut cmd);

    let mut child = cmd.spawn().map_err(|e| hooks.spawn_failed(e))?;

    #[cfg(unix)]
    let pgid = child.id();
    // Declared after `child`, so it drops first: the drop of `child` can reap the
    // process, and then the pid is free.
    #[cfg(unix)]
    let mut guard = GroupKillGuard {
        pgid: match group {
            GroupMode::ProcessGroup => None,
            GroupMode::NewSession => pgid,
        },
    };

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

    // Close the fds that the `pre_exec` closures own. While this process holds a
    // copy of a child's socket end, the other end never reads EOF.
    drop(cmd);

    let stdout_pipe = child.stdout.take().expect("piped stdout");
    let stderr_pipe = child.stderr.take().expect("piped stderr");

    let cap = cfg.max_output_bytes;
    let out_handle = tokio::spawn(read_capped(stdout_pipe, cap));
    let err_handle = tokio::spawn(read_capped(stderr_pipe, cap));

    let mut setup_done = false;
    let waited = tokio::time::timeout(cfg.timeout, async {
        hooks.after_spawn().await?;
        setup_done = true;
        Ok::<_, ToolError>(child.wait().await)
    })
    .await;

    let mut timed_out = false;
    let result: Result<Option<i32>, ToolError> = match waited {
        Ok(Ok(Ok(status))) => {
            // The child is reaped. No `.await` may come before this line.
            #[cfg(unix)]
            guard.disarm();
            Ok(status.code())
        }
        Ok(Ok(Err(e))) => Err(ToolError::Other(e.into())),
        // The deadline arrived, or `after_spawn` failed.
        Err(_) | Ok(Err(_)) => {
            // Only a deadline after a complete setup asks the hook to stop the
            // child. A failed `after_spawn` never does.
            let mut ended_in_time = false;
            if setup_done && waited.is_err() {
                if let Some(limit) = hooks.begin_stop() {
                    match tokio::time::timeout(limit, child.wait()).await {
                        Ok(Ok(_)) => {
                            // The child is reaped, so its pid can belong to another
                            // process now: the guard must not fire.
                            #[cfg(unix)]
                            guard.disarm();
                            ended_in_time = true;
                        }
                        Ok(Err(e)) => {
                            tracing::warn!(
                                target: "paigasus::tools::exec",
                                error = %e,
                                "the wait for the end of the sandbox failed; processes of \
                                 the sandbox may still run"
                            );
                        }
                        Err(_) => {
                            tracing::warn!(
                                target: "paigasus::tools::exec",
                                limit = ?limit,
                                "the sandbox did not end within the stop limit; processes of \
                                 the sandbox may still run"
                            );
                        }
                    }
                }
            }
            if !ended_in_time {
                #[cfg(unix)]
                {
                    if let Some(pid) = pgid {
                        kill_process_group(pid, group);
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
                let reaped = tokio::time::timeout(GRACE, child.wait()).await;
                #[cfg(unix)]
                if matches!(reaped, Ok(Ok(_))) {
                    guard.disarm();
                }
                #[cfg(not(unix))]
                let _ = reaped;
            }

            match waited {
                Ok(Err(e)) => Err(e),
                _ if setup_done => {
                    timed_out = true;
                    Ok(None)
                }
                _ => Err(hooks.setup_timed_out()),
            }
        }
    };
    hooks.after_wait();
    let exit_code = match result {
        Ok(code) => code,
        Err(e) => {
            // Nobody reads the output of a failed run. A process that left the
            // group can hold the pipes open, so do not wait for EOF.
            out_handle.abort();
            err_handle.abort();
            return Err(e);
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

/// Kill every process in the process group `pgid` on a timeout (SMA-710), after a
/// failed setup, or from [`GroupKillGuard`].
///
/// # `GroupMode::ProcessGroup`
///
/// Stops the group first, then kills it, so that the death of one member cannot
/// wake another member into user code before that member is also killed. A
/// single group `SIGKILL` is not enough on macOS: the kernel signals members
/// one at a time, and a parent woken from `wait4` by a dead child could run its
/// next command before its own `SIGKILL` took effect.
///
/// The two `kill` calls must stay back-to-back and synchronous: never put an
/// `.await`, a lock, or other work between them. No `SIGCONT` is sent: `SIGKILL`
/// terminates a stopped process.
///
/// # `GroupMode::NewSession`
///
/// The stop path comes first. After a timeout, the run closes the lifeline of the
/// sandbox, and stage 1 ends and reaps PID 1. The group `SIGKILL` of this function
/// is the fallback, when stage 1 does not end within `STOP_LIMIT`. It is also the
/// only action of the drop guard, when the run future is dropped.
///
/// The group gets only `SIGKILL`. A stop would add a risk: if this process dies between the
/// two signals, the group leader stays stopped. That leader is stage 1 of the
/// namespace sandbox. It kills the sandbox when this process is gone, and a stopped
/// stage 1 cannot do that. The command is not in this group, so it would continue
/// without a time limit.
///
/// The stop is not necessary, because no member of the group runs a command of the
/// user outside the sandbox:
///
/// - Stage 1 only supervises, and it is the only member that matters. PID 1 of the
///   sandbox has `PR_SET_PDEATHSIG` with `SIGKILL`, so it dies with stage 1. The
///   kernel then kills all processes of the PID namespace.
/// - PID 1 is also a member, so it usually gets the signal directly.
/// - The command child calls `setsid` before `execve`. So it is not a member when the
///   shell runs, and it dies with the PID namespace.
///
/// Before the sandbox exists, the members are the init program and its children. The
/// init program is trusted code of the host, and it gets the command of the user only
/// with the configuration. On Linux, one `kill` call signals all members before a
/// parent can see the death of a child. So a wrapper script cannot continue between
/// the deaths. Outside the tests, only Linux uses this mode.
///
/// # Failures
///
/// A failure of a signal, other than `ESRCH` (the group is gone), is logged as a
/// warning.
#[cfg(unix)]
fn kill_process_group(pgid: u32, mode: GroupMode) {
    // pid < 4_194_304 on supported platforms, so the cast and negation are valid.
    let target = -(pgid as i32);
    let stop_err = match mode {
        // SAFETY: `kill` has no memory-safety preconditions.
        GroupMode::ProcessGroup => {
            (unsafe { libc::kill(target, libc::SIGSTOP) } != 0).then(std::io::Error::last_os_error)
        }
        GroupMode::NewSession => None,
    };
    // SAFETY: `kill` has no memory-safety preconditions.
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

/// Tests of the shared spawn path. They need only a unix `sh`, so they also run
/// on macOS.
#[cfg(all(test, unix))]
mod spawn_tests {
    use std::path::Path;

    use super::*;

    /// Longer than any test runs, so this deadline never fires by accident.
    const LONG: Duration = Duration::from_secs(60);

    fn config(cwd: &Path, timeout: Duration) -> ExecConfig {
        ExecConfig {
            cwd: cwd.to_path_buf(),
            env_allowlist: vec!["PATH".to_owned()],
            fixed_env: Vec::new(),
            timeout,
            max_output_bytes: DEFAULT_MAX_OUTPUT,
        }
    }

    /// Wait until the command wrote a complete line with a pid to `file`.
    async fn read_pid(file: &Path) -> i32 {
        loop {
            if let Ok(text) = std::fs::read_to_string(file) {
                if let Some(line) = text.strip_suffix('\n') {
                    return line.parse().expect("a pid");
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Whether `pid` is a zombie: it ended, but its parent did not reap it.
    #[cfg(target_os = "linux")]
    fn is_zombie(pid: i32) -> bool {
        // The name in the parentheses can contain `)`. The state comes after the last one.
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn is_zombie(_pid: i32) -> bool {
        false
    }

    /// Whether the process `pid` is gone before `limit` ends: `ESRCH`, or a zombie on Linux.
    async fn gone_within(pid: i32, limit: Duration) -> bool {
        let end = std::time::Instant::now() + limit;
        loop {
            // SAFETY: `kill` with signal 0 only checks that the process exists.
            let rc = unsafe { libc::kill(pid, 0) };
            if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                return true;
            }
            // `kill` also succeeds for a zombie. An init that reaps late keeps it for some time.
            if is_zombie(pid) {
                return true;
            }
            if std::time::Instant::now() >= end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn kill_pid(pid: i32) {
        // SAFETY: `kill` has no memory-safety preconditions. The caller passes
        // the pid of a process that the test started and that is alive.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }

    /// The name of the process has a `)`, so a wrong parser does not find the state.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_zombie_counts_as_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let program = tmp.path().join("a) S (b");
        std::os::unix::fs::symlink("/bin/sleep", &program).unwrap();
        let mut child = std::process::Command::new(&program)
            .arg("1000")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        assert!(!gone_within(pid, Duration::ZERO).await, "it still runs");
        kill_pid(pid);
        assert!(gone_within(pid, Duration::from_secs(2)).await);
        // SAFETY: as in `gone_within`. The control: the zombie still exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        child.wait().unwrap();
    }

    /// A background job of a host command continues after a normal exit.
    #[tokio::test]
    async fn host_background_job_outlives_run() {
        let tmp = tempfile::tempdir().unwrap();
        let out = spawn_capped(
            &config(tmp.path(), LONG),
            &[],
            "sleep 1000 >/dev/null 2>&1 & echo $!",
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, Some(0));
        let pid: i32 = out.stdout.trim().parse().unwrap();
        let gone = gone_within(pid, Duration::from_millis(500)).await;
        if !gone {
            kill_pid(pid);
        }
        assert!(!gone, "the run must not kill a background job");
    }

    /// A host command continues when the caller drops the `run()` future.
    #[tokio::test]
    async fn dropping_host_run_future_keeps_command() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = config(tmp.path(), LONG);
        let file = tmp.path().join("pid");
        let mut run = Box::pin(spawn_capped(
            &cfg,
            &[],
            "sleep 1000 >/dev/null 2>&1 & echo $! > pid; wait",
            |_| {},
        ));
        let pid = tokio::select! {
            _ = &mut run => panic!("the command must still run"),
            pid = read_pid(&file) => pid,
        };
        drop(run);
        let gone = gone_within(pid, Duration::from_millis(500)).await;
        if !gone {
            kill_pid(pid);
        }
        assert!(!gone, "a dropped host run must not kill its command");
    }

    /// What `TestHooks::after_spawn` does after it read the pid.
    enum Then {
        Finish,
        Fail,
        Pend,
    }

    struct TestHooks {
        pid_file: PathBuf,
        then: Then,
        /// The pid that the command wrote to `pid_file`.
        pid: Option<i32>,
        after_waits: usize,
        /// Gets the pid when `after_spawn` goes to its last state. No `.await`
        /// comes between the send and that state.
        reached: Option<tokio::sync::oneshot::Sender<i32>>,
        /// The limit that `begin_stop` returns, and what it does first.
        stop: Option<(Duration, Box<dyn FnMut() + Send>)>,
        begin_stops: usize,
    }

    impl TestHooks {
        fn new(dir: &Path, then: Then) -> Self {
            Self {
                pid_file: dir.join("pid"),
                then,
                pid: None,
                after_waits: 0,
                reached: None,
                stop: None,
                begin_stops: 0,
            }
        }
    }

    #[async_trait]
    impl SpawnHooks for TestHooks {
        async fn after_spawn(&mut self) -> Result<(), ToolError> {
            let pid = read_pid(&self.pid_file).await;
            self.pid = Some(pid);
            if let Some(reached) = self.reached.take() {
                let _ = reached.send(pid);
            }
            match self.then {
                Then::Finish => Ok(()),
                Then::Fail => Err(ToolError::Other(anyhow::anyhow!("hook failed"))),
                Then::Pend => std::future::pending().await,
            }
        }

        fn setup_timed_out(&mut self) -> ToolError {
            assert_eq!(self.after_waits, 0, "after_wait must run last");
            ToolError::Other(anyhow::anyhow!("setup timed out"))
        }

        fn begin_stop(&mut self) -> Option<Duration> {
            self.begin_stops += 1;
            self.stop.as_mut().map(|(limit, action)| {
                action();
                *limit
            })
        }

        fn after_wait(&mut self) {
            self.after_waits += 1;
        }
    }

    /// A shell with a child that does not stop without a signal. It writes the
    /// pid of that child to the file `pid`.
    const SLEEPER: &str = "sleep 1000 & echo $! > pid; wait";

    /// The warning of the stop branch.
    const STOP_WARNING: &str = "the sandbox did not end within the stop limit; processes of \
                                the sandbox may still run";

    thread_local! {
        /// The messages of the events that this thread emitted on the target of the run.
        static EVENTS: std::cell::RefCell<Vec<String>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Records each event on the target `paigasus::tools::exec` in `EVENTS`.
    struct Capture;

    struct Message(String);

    impl tracing::field::Visit for Message {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0 = format!("{value:?}");
            }
        }
    }

    impl tracing::Subscriber for Capture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            if event.metadata().target() == "paigasus::tools::exec" {
                let mut message = Message(String::new());
                event.record(&mut message);
                EVENTS.with(|events| events.borrow_mut().push(message.0));
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// Starts the capture and clears the events of this thread.
    ///
    /// The capture is the global subscriber, so every thread has it as its default. A callsite
    /// then cannot cache `never` when a sibling test reaches it first (see
    /// `docs/runbooks/tracing-test-capture.md`). The rebuild repairs a `never` that a thread
    /// cached before the install. The events go to the buffer of the calling thread, so the
    /// test must use the current-thread runtime of `#[tokio::test]`.
    fn start_capture() {
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            tracing::subscriber::set_global_default(Capture).expect("no other global subscriber");
        });
        tracing::callsite::rebuild_interest_cache();
        assert!(
            tracing::dispatcher::get_default(|d| d.is::<Capture>()),
            "the capture must be the default of this thread"
        );
        EVENTS.with(|events| events.borrow_mut().clear());
    }

    /// How many events with the message of the stop warning this thread emitted.
    fn stop_warnings() -> usize {
        EVENTS.with(|events| {
            events
                .borrow()
                .iter()
                .filter(|m| *m == STOP_WARNING)
                .count()
        })
    }

    #[tokio::test]
    async fn begin_stop_not_called_on_normal_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = TestHooks::new(tmp.path(), Then::Finish);
        let out = spawn_prepared(
            &config(tmp.path(), LONG),
            build_command(&[], "echo $$ > pid"),
            GroupMode::NewSession,
            &mut hooks,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert_eq!(hooks.begin_stops, 0);
    }

    #[tokio::test]
    async fn begin_stop_not_called_when_setup_times_out() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = TestHooks::new(tmp.path(), Then::Pend);
        let err = spawn_prepared(
            &config(tmp.path(), Duration::from_millis(300)),
            build_command(&[], SLEEPER),
            GroupMode::NewSession,
            &mut hooks,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("setup timed out"), "{err}");
        assert_eq!(hooks.begin_stops, 0);
        kill_pid(hooks.pid.expect("the hook read the pid"));
    }

    /// Kills a process on drop, so no test leaks it when an assertion fails.
    struct KillOnDrop(Option<i32>);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            if let Some(pid) = self.0 {
                kill_pid(pid);
            }
        }
    }

    /// The hook ends only the shell. The background job is still in the group,
    /// so a group kill would end it. It must stay alive.
    #[tokio::test]
    async fn begin_stop_child_that_ends_in_time_is_not_group_killed() {
        start_capture();
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = TestHooks::new(tmp.path(), Then::Finish);
        let shell_file = tmp.path().join("shell");
        hooks.stop = Some((
            Duration::from_secs(5),
            Box::new(move || {
                let shell: i32 = std::fs::read_to_string(&shell_file)
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                kill_pid(shell);
            }),
        ));
        let out = spawn_prepared(
            &config(tmp.path(), Duration::from_millis(500)),
            build_command(
                &[],
                "sleep 1000 >/dev/null 2>&1 & echo $$ > shell; echo $! > pid; wait",
            ),
            GroupMode::NewSession,
            &mut hooks,
            |_| {},
        )
        .await
        .unwrap();
        let job = KillOnDrop(hooks.pid);
        assert!(out.timed_out);
        assert_eq!(hooks.begin_stops, 1);
        let gone = gone_within(job.0.unwrap(), Duration::from_millis(500)).await;
        assert!(!gone, "no group kill after the child ended in time");
        assert_eq!(
            stop_warnings(),
            0,
            "no warning when the child ended in time"
        );
    }

    #[tokio::test]
    async fn begin_stop_child_that_does_not_end_is_group_killed() {
        start_capture();
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = TestHooks::new(tmp.path(), Then::Finish);
        hooks.stop = Some((Duration::from_millis(100), Box::new(|| {})));
        let start = std::time::Instant::now();
        let out = spawn_prepared(
            &config(tmp.path(), Duration::from_millis(500)),
            build_command(&[], SLEEPER),
            GroupMode::NewSession,
            &mut hooks,
            |_| {},
        )
        .await
        .unwrap();
        let _job = KillOnDrop(hooks.pid);
        assert!(out.timed_out);
        assert_eq!(hooks.begin_stops, 1);
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(600));
        // Without the group kill, the reap waits `GRACE` for a live child. The armed guard
        // would kill the group later, so `gone_within` alone cannot tell the two apart.
        assert!(
            elapsed < GRACE,
            "the run must kill the group at once: {elapsed:?}"
        );
        assert!(gone_within(hooks.pid.unwrap(), Duration::from_secs(2)).await);
        assert_eq!(
            stop_warnings(),
            1,
            "one warning when the child does not end"
        );
    }

    /// Drop the run future in `NewSession` mode when the command runs.
    async fn drop_new_session_run(then: Then) {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = config(tmp.path(), LONG);
        let mut hooks = TestHooks::new(tmp.path(), then);
        let (tx, rx) = tokio::sync::oneshot::channel();
        hooks.reached = Some(tx);
        let mut run = Box::pin(spawn_prepared(
            &cfg,
            build_command(&[], SLEEPER),
            GroupMode::NewSession,
            &mut hooks,
            |_| {},
        ));
        let pid = tokio::select! {
            _ = &mut run => panic!("the command must still run"),
            pid = rx => pid.expect("the hook must send the pid"),
        };
        drop(run);
        let gone = gone_within(pid, Duration::from_secs(2)).await;
        if !gone {
            kill_pid(pid);
        }
        assert!(gone, "a dropped run must kill the group");
    }

    #[tokio::test]
    async fn dropping_run_future_kills_group() {
        drop_new_session_run(Then::Pend).await;
    }

    #[tokio::test]
    async fn dropping_run_future_during_wait_kills_group() {
        drop_new_session_run(Then::Finish).await;
    }

    /// The guard must not send a signal after the reap. The group of the
    /// background job has the number of the reaped leader, so a guard that is
    /// still armed kills the job.
    #[tokio::test]
    async fn guard_is_disarmed_after_a_normal_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let out = spawn_prepared(
            &config(tmp.path(), LONG),
            build_command(&[], "sleep 1000 >/dev/null 2>&1 & echo $!"),
            GroupMode::NewSession,
            &mut NoHooks,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, Some(0));
        let pid: i32 = out.stdout.trim().parse().unwrap();
        let gone = gone_within(pid, Duration::from_millis(500)).await;
        if !gone {
            kill_pid(pid);
        }
        assert!(!gone, "the guard must be disarmed after the reap");
    }

    /// Reads EOF from the socket whose other end only the `pre_exec` closure owns.
    struct EofHooks(std::os::unix::net::UnixStream);

    #[async_trait]
    impl SpawnHooks for EofHooks {
        async fn after_spawn(&mut self) -> Result<(), ToolError> {
            use std::io::Read;
            self.0.set_nonblocking(true).unwrap();
            let end = std::time::Instant::now() + Duration::from_secs(1);
            while std::time::Instant::now() < end {
                match self.0.read(&mut [0u8; 1]) {
                    Ok(0) => return Ok(()),
                    Ok(_) => panic!("nobody writes to this socket"),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => panic!("read failed: {e}"),
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(ToolError::Other(anyhow::anyhow!("no EOF")))
        }

        fn setup_timed_out(&mut self) -> ToolError {
            ToolError::Other(anyhow::anyhow!("setup timed out"))
        }

        fn after_wait(&mut self) {}
    }

    #[tokio::test]
    async fn spawn_closes_parent_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let out = spawn_prepared(
            &config(tmp.path(), LONG),
            build_command(&[], "exit 0"),
            GroupMode::NewSession,
            &mut EofHooks(ours),
            move |cmd| {
                // SAFETY: the hook does nothing. It only owns `theirs`.
                unsafe {
                    cmd.pre_exec(move || {
                        let _owned = &theirs;
                        Ok(())
                    });
                }
            },
        )
        .await
        .expect("the hook must read EOF");
        assert_eq!(out.exit_code, Some(0));
    }

    #[tokio::test]
    async fn setup_deadline_returns_setup_error() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = TestHooks::new(tmp.path(), Then::Pend);
        let err = spawn_prepared(
            &config(tmp.path(), Duration::from_secs(5)),
            build_command(&[], SLEEPER),
            GroupMode::NewSession,
            &mut hooks,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("setup timed out"), "{err}");
        assert_eq!(hooks.after_waits, 1);
        let pid = hooks.pid.expect("the command must have started");
        assert!(gone_within(pid, Duration::from_secs(2)).await);
    }

    /// Uses `ProcessGroup`, which has no guard, so the error path itself must
    /// kill the group.
    #[tokio::test]
    async fn after_spawn_error_kills_and_returns_err() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = TestHooks::new(tmp.path(), Then::Fail);
        let err = tokio::time::timeout(
            Duration::from_secs(20),
            spawn_prepared(
                &config(tmp.path(), LONG),
                build_command(&[], SLEEPER),
                GroupMode::ProcessGroup,
                &mut hooks,
                |_| {},
            ),
        )
        .await
        .expect("the error must not wait for the deadline")
        .unwrap_err();
        assert!(err.to_string().contains("hook failed"), "{err}");
        assert_eq!(hooks.after_waits, 1);
        let pid = hooks.pid.unwrap();
        assert!(gone_within(pid, Duration::from_secs(2)).await);
    }

    /// A process that left the group holds both output pipes open after the kill.
    /// The run must stop its readers, or they live as long as that process.
    #[tokio::test]
    async fn failed_run_stops_the_output_readers() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = TestHooks::new(tmp.path(), Then::Fail);
        let metrics = tokio::runtime::Handle::current().metrics();
        let tasks_before = metrics.num_alive_tasks();
        spawn_prepared(
            &config(tmp.path(), LONG),
            build_command(&[], "sleep 1000"),
            GroupMode::NewSession,
            &mut hooks,
            |cmd| {
                // Not in the shell: `dash` has no job control without a terminal, so it cannot
                // make a process group.
                // SAFETY: the hook makes only system calls, and `execl` gets C strings and a
                // null pointer at the end.
                unsafe {
                    cmd.pre_exec(|| match libc::fork() {
                        -1 => Err(std::io::Error::last_os_error()),
                        0 => {
                            libc::setpgid(0, 0);
                            let script = c"echo $$ > pid; exec sleep 1000".as_ptr();
                            let (sh, c) = (c"sh".as_ptr(), c"-c".as_ptr());
                            let end = std::ptr::null::<libc::c_char>();
                            libc::execl(c"/bin/sh".as_ptr(), sh, c, script, end);
                            libc::_exit(127)
                        }
                        _ => Ok(()),
                    });
                }
            },
        )
        .await
        .unwrap_err();
        let holder = hooks.pid.unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while metrics.num_alive_tasks() > tasks_before && std::time::Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let tasks_after = metrics.num_alive_tasks();
        let holder_gone = gone_within(holder, Duration::ZERO).await;
        if !holder_gone {
            kill_pid(holder);
        }
        assert!(
            !holder_gone,
            "the test needs a process that holds the pipes"
        );
        assert_eq!(tasks_after, tasks_before, "a reader task is still alive");
    }

    /// Asks for the session of the command, then lets the command end.
    struct SessionHooks {
        dir: PathBuf,
        pid_and_sid: Option<(i32, i32)>,
    }

    #[async_trait]
    impl SpawnHooks for SessionHooks {
        async fn after_spawn(&mut self) -> Result<(), ToolError> {
            let pid = read_pid(&self.dir.join("pid")).await;
            // SAFETY: `getsid` has no memory-safety preconditions.
            self.pid_and_sid = Some((pid, unsafe { libc::getsid(pid) }));
            std::fs::write(self.dir.join("go"), "").unwrap();
            Ok(())
        }

        fn setup_timed_out(&mut self) -> ToolError {
            ToolError::Other(anyhow::anyhow!("setup timed out"))
        }

        fn after_wait(&mut self) {}
    }

    #[tokio::test]
    async fn new_session_mode_sets_sid() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = SessionHooks {
            dir: tmp.path().to_path_buf(),
            pid_and_sid: None,
        };
        let out = spawn_prepared(
            &config(tmp.path(), LONG),
            build_command(&[], "echo $$ > pid; while [ ! -e go ]; do sleep 0.05; done"),
            GroupMode::NewSession,
            &mut hooks,
            |cmd| {
                // SAFETY: only `getsid` and `getpid`, which are async-signal-safe.
                unsafe {
                    cmd.pre_exec(|| {
                        // The hooks of `configure` must run after `setsid`.
                        if libc::getsid(0) == libc::getpid() {
                            Ok(())
                        } else {
                            Err(std::io::Error::from_raw_os_error(libc::EPROTO))
                        }
                    });
                }
            },
        )
        .await
        .expect("setsid must run before the hooks of `configure`");
        assert_eq!(out.exit_code, Some(0));
        let (pid, sid) = hooks.pid_and_sid.unwrap();
        assert_eq!(sid, pid, "the command must lead its own session");
    }

    #[tokio::test]
    async fn after_wait_runs_on_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = TestHooks::new(tmp.path(), Then::Finish);
        let out = spawn_prepared(
            &config(tmp.path(), Duration::from_secs(5)),
            build_command(&[], SLEEPER),
            GroupMode::NewSession,
            &mut hooks,
            |_| {},
        )
        .await
        .unwrap();
        assert!(out.timed_out);
        assert_eq!(out.exit_code, None);
        assert_eq!(hooks.after_waits, 1);
        assert!(gone_within(hooks.pid.unwrap(), Duration::from_secs(2)).await);
    }

    #[tokio::test]
    async fn after_wait_runs_on_a_normal_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hooks = TestHooks::new(tmp.path(), Then::Finish);
        let out = spawn_prepared(
            &config(tmp.path(), LONG),
            build_command(&[], "echo $$ > pid; echo out; exit 3"),
            GroupMode::NewSession,
            &mut hooks,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, Some(3));
        assert_eq!(out.stdout, "out\n");
        assert_eq!(hooks.after_waits, 1);
    }
}
