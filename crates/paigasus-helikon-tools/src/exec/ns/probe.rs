//! The public probe: a real sandbox that does a list of checks from the inside.

use std::ffi::{CString, OsString};
use std::fs::{self, File};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use paigasus_helikon_core::ToolError;
use tokio::net::UnixStream;

use super::super::os_sandbox::probe_landlock;
use super::super::{ExecOutput, OsSandboxError, DEFAULT_TIMEOUT};
use super::channel::os_error;
use super::protocol::{ProbeOutcome, ProbeReply, ProbeWire, Ready};
use super::step::StepError;
use super::{
    check_init_program, log_error, log_step, runs_as_root, NamespaceBuilder, NamespaceSetupError,
    NamespacedBackend, SandboxStep, SELF_EXE,
};
use crate::sandbox::Sandbox;

/// The command of the last check.
const SHELL_CHECK: &str = "exit 0";
/// The most characters of the sandbox's stderr in a failure.
const MAX_STDERR: usize = 1000;

/// The settings of [`probe_namespace_mode`].
///
/// Make one with [`new`](Self::new), and then change the fields.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct NamespaceProbeParams {
    /// The root file system of the sandbox. The rules of [`NamespaceBuilder::build`] apply.
    ///
    /// The system directory for temporary files must not be in it.
    pub rootfs_dir: PathBuf,
    /// The program that sets up the sandbox, as in [`NamespaceBuilder::init_program`].
    ///
    /// `None` is the executable of this process.
    pub init_program: Option<PathBuf>,
    /// The port of the relay listener in the sandbox (default 3128, range 1 to 65535).
    pub listener_port: u16,
}

impl NamespaceProbeParams {
    /// Parameters for `rootfs_dir`, with the default init program and port.
    pub fn new(rootfs_dir: impl Into<PathBuf>) -> Self {
        Self {
            rootfs_dir: rootfs_dir.into(),
            init_program: None,
            listener_port: 3128,
        }
    }
}

/// The result of [`probe_namespace_mode`].
///
/// The fields other than `outcome` are what the setup of the sandbox reports. The probe does not
/// check them. They are known only after the setup is complete, so a probe that fails before that has
/// `None`, `false` and an empty list.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct NamespaceProbeReport {
    /// `Ok` when no setup step reported an error and each check passed, or the first step that
    /// failed.
    ///
    /// [`probe_namespace_mode`] lists the checks, and the restrictions that it does not check.
    pub outcome: Result<(), ProbeFailure>,
    /// Whether a command has its own `/proc`. `None` when the setup did not complete.
    ///
    /// `false` is not a failure: a container runtime that hides parts of `/proc` causes it, and
    /// commands then run without `/proc`.
    pub proc_available: Option<bool>,
    /// The Landlock ABI whose rights the sandbox uses. `None` when the setup did not complete.
    pub landlock_abi: Option<u8>,
    /// Whether Landlock limits TCP `connect` to the relay port (Landlock ABI 4 or later).
    ///
    /// `false` is not a failure. The probe then does not check other ports. It still checks that
    /// a public address has no route.
    pub tcp_port_rule: bool,
    /// Whether [`max_processes`](NamespaceBuilder::max_processes) counts only the sandbox (Linux
    /// 5.14 or later). It comes from the version number of the kernel.
    ///
    /// When it is `false`, the kernel counts all processes of the worker's uid. When it is `true`,
    /// the `RLIMIT_NPROC` of the worker can still be a second limit for all these processes.
    pub nproc_scoped: bool,
    /// The interfaces of the sandbox other than `lo`. The first check found them down and without
    /// an IPv4 address. It does not look for IPv6 addresses.
    ///
    /// The check looks at the interface numbers 1 to 64. The kernel starts at 1 in each new network
    /// namespace.
    ///
    /// The kernel adds such interfaces when a tunnel module is loaded, for example `tunl0`. The list is empty
    /// when the probe failed.
    pub down_interfaces: Vec<String>,
}

/// The first step of a probe that failed.
///
/// `Display` shows only the step.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("namespace sandbox probe failed at {step}")]
#[non_exhaustive]
pub struct ProbeFailure {
    /// The setup step or the check that failed.
    pub step: SandboxStep,
    /// The OS error number, if the failure came from a system call.
    pub errno: Option<i32>,
    /// A description for the log of the operator. It can hold host paths, so do not show it to a
    /// model or to a user.
    pub detail: String,
}

/// Start a real namespace sandbox, and do a list of checks from the inside.
///
/// A host calls this one time at its start, and refuses to run commands when
/// [`outcome`](NamespaceProbeReport::outcome) is an error. It needs no connector. The `main` of the
/// init program must call [`run_sandbox_init_if_requested`](crate::run_sandbox_init_if_requested)
/// first, as for a command.
///
/// The probe uses the same setup as a command of the namespace mode. A setup step that reports an
/// error stops the sandbox, and the probe fails at that step. After the setup, PID 1 of the sandbox
/// does these checks, in this order:
///
/// 1. Only the interface `lo` is up, and no other interface has an IPv4 address. The check looks at
///    the interface numbers 1 to 64.
/// 2. A public address has no route.
/// 3. Landlock refuses a TCP connect to a port next to the relay port (Landlock ABI 4 or later).
/// 4. A host file next to the workspace is not visible.
/// 5. No file can be made in `/`, because the mount is read-only.
/// 6. Landlock refuses a write to a device that has no rule.
/// 7. `clone` and `unshare` cannot make a user namespace, and `clone3` gives `ENOSYS`.
/// 8. Bytes go through the relay and come back.
/// 9. `/bin/sh` of the root file system runs.
///
/// # What the probe does not check
///
/// For all other parts of the sandbox, the probe sees only an error that a setup step reports. It
/// does not check the result from the inside. These are the most important ones:
///
/// - the drop of the capabilities, `no_new_privs` and the dumpable flag
/// - the PID, IPC and UTS namespaces
/// - the limits for processes and for `/tmp`
/// - the seccomp rules for `socket` and `ioctl`
/// - mounts below `rootfs_dir`: the setup makes them read-only too, but the probe tries only `/` and,
///   if it exists, `/helper/rw`, which is a path of the test image of this crate
///
/// The probe also does not use the settings of your backend, for example
/// [`bind_ro_file`](NamespaceBuilder::bind_ro_file), [`fixed_env`](NamespaceBuilder::fixed_env), the
/// limits and the connector. It has its own workspace and the default values.
///
/// # Time limit and scratch directory
///
/// The whole probe has a time limit of 30 s. It makes a scratch directory in
/// [`std::env::temp_dir`], and deletes it at the end, also when the future is dropped. The directory
/// stays there when this process crashes, or when the delete fails. A failed delete gives a warning
/// in the log.
///
/// # Errors
///
/// All failures are in the report, also parameters that are not valid. A process with uid 0 gets a
/// failure at [`SandboxStep::UserNamespace`]. Each failure also goes to the log, at the level
/// `warn` with the target `paigasus::tools::exec`.
///
/// # Panics
///
/// Panics outside a tokio runtime with I/O and time.
pub async fn probe_namespace_mode(params: NamespaceProbeParams) -> NamespaceProbeReport {
    probe_within(params, DEFAULT_TIMEOUT).await
}

async fn probe_within(params: NamespaceProbeParams, timeout: Duration) -> NamespaceProbeReport {
    let mut ready = None;
    let result = run_probe(&params, timeout, &mut ready).await;
    let (outcome, down_interfaces) = match result {
        Ok(passed) => (Ok(()), passed.down_interfaces),
        Err(e) => (Err(failure(e)), Vec::new()),
    };
    NamespaceProbeReport {
        outcome,
        proc_available: ready.map(|r| r.proc_available),
        landlock_abi: ready.map(|r| r.landlock_abi),
        tcp_port_rule: ready.is_some_and(|r| r.tcp_port_rule),
        nproc_scoped: ready.is_some_and(|r| r.nproc_scoped),
        down_interfaces,
    }
}

/// Run the sandbox with the checks. `ready` gets the facts that the init sent.
async fn run_probe(
    params: &NamespaceProbeParams,
    timeout: Duration,
    ready: &mut Option<Ready>,
) -> Result<ProbeOutcome, ToolError> {
    // `scratch` drops after the run, so the sandbox is gone or killed then.
    let (scratch, backend) = prepare(params, timeout).map_err(log_error)?;
    let mut config = backend.init_config(SHELL_CHECK);
    config.probe = Some(ProbeWire {
        canary: scratch.canary().into_os_string().into_vec(),
    });
    let out = backend.run_init(config, ready).await?;
    read_reply(&out).map_err(log_error)
}

/// Check the parameters, and make the scratch directory and the backend.
fn prepare(
    params: &NamespaceProbeParams,
    timeout: Duration,
) -> Result<(Scratch, NamespacedBackend), StepError> {
    if runs_as_root() {
        return Err(StepError::new(
            SandboxStep::UserNamespace,
            "the worker runs as uid 0",
        ));
    }
    if params.listener_port == 0 {
        return Err(StepError::new(
            SandboxStep::Listener,
            "listener_port must not be 0",
        ));
    }
    let at = |step| move |e: OsSandboxError| StepError::new(step, e.to_string());
    let init = params.init_program.as_deref().unwrap_or(SELF_EXE.as_ref());
    // `into_backend` does this check again. Here, the failure gets its own step.
    check_init_program(init).map_err(at(SandboxStep::InitHello))?;

    let step = SandboxStep::WorkspaceBind;
    let scratch =
        Scratch::new().map_err(|e| os_error(step, "cannot make the scratch directory", &e))?;
    let workspace =
        Sandbox::open(scratch.workspace()).map_err(|e| StepError::new(step, e.to_string()))?;
    let backend = NamespaceBuilder::new(workspace, params.rootfs_dir.clone())
        .connector(Arc::new(echo))
        .init_program(init)
        .listener_port(params.listener_port)
        .timeout(timeout)
        .into_backend()
        .map_err(at(SandboxStep::RootBind))?;
    probe_landlock().map_err(at(SandboxStep::Landlock))?;
    Ok((scratch, backend))
}

/// A connector whose peer gives all bytes back.
async fn echo() -> io::Result<UnixStream> {
    let (ours, theirs) = UnixStream::pair()?;
    // The task ends when the relay closes its stream.
    tokio::spawn(async move {
        let (mut read, mut write) = theirs.into_split();
        let _ = tokio::io::copy(&mut read, &mut write).await;
    });
    Ok(ours)
}

/// Get the result of the checks from the output of PID 1.
///
/// The whole stdout must be one reply. So output of the image's shell cannot look like one.
fn read_reply(out: &ExecOutput) -> Result<ProbeOutcome, StepError> {
    let step = SandboxStep::InitExited;
    let mut e = if out.timed_out {
        StepError::new(step, "the deadline passed during the checks")
    } else {
        match serde_json::from_str::<ProbeReply>(&out.stdout) {
            Ok(Ok(outcome)) if out.exit_code == Some(0) => return Ok(outcome),
            Ok(Ok(_)) => StepError::new(
                step,
                format!(
                    "the checks passed, but the init ended with {:?}",
                    out.exit_code
                ),
            ),
            Ok(Err(failed)) => failed.into(),
            Err(e) => StepError::new(
                step,
                format!("no valid reply: {e} (exit code {:?})", out.exit_code),
            ),
        }
    };
    let stderr: String = out.stderr.trim().chars().take(MAX_STDERR).collect();
    if !stderr.is_empty() {
        e.detail.push_str(&format!("; stderr: {stderr}"));
    }
    Err(e)
}

/// The failure for the report. After this, the log has it one time.
fn failure(e: ToolError) -> ProbeFailure {
    let e = match e {
        ToolError::Other(e) => match e.downcast::<NamespaceSetupError>() {
            // `log_error` made this one, so the log has it.
            Ok(e) => {
                return ProbeFailure {
                    step: e.step,
                    errno: e.errno,
                    detail: e.detail,
                }
            }
            // The wait for the init failed. Nothing logged this.
            Err(e) => StepError {
                step: SandboxStep::InitExited,
                errno: e
                    .downcast_ref::<io::Error>()
                    .and_then(io::Error::raw_os_error),
                detail: format!("cannot wait for the init: {e}"),
            },
        },
        e => StepError::new(SandboxStep::InitExited, e.to_string()),
    };
    log_step(&e);
    ProbeFailure {
        step: e.step,
        errno: e.errno,
        detail: e.detail,
    }
}

/// A new directory with the workspace and the canary. A drop deletes it.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new() -> io::Result<Self> {
        // The sandbox must not find the canary, so its path must not have a symlink.
        let template = std::env::temp_dir()
            .canonicalize()?
            .join("helikon-probe-XXXXXX");
        let mut path = CString::new(template.as_os_str().as_bytes())?.into_bytes_with_nul();
        // SAFETY: `path` is a writable C string. The call replaces only the `X` characters.
        if unsafe { libc::mkdtemp(path.as_mut_ptr().cast()) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        path.pop();
        let scratch = Self {
            dir: OsString::from_vec(path).into(),
        };
        fs::create_dir(scratch.workspace())?;
        File::create_new(scratch.canary())?;
        Ok(scratch)
    }

    fn workspace(&self) -> PathBuf {
        self.dir.join("workspace")
    }

    /// The file that the sandbox must not see. It is next to the workspace, which it does see.
    fn canary(&self) -> PathBuf {
        self.dir.join("canary")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.dir) {
            tracing::warn!(
                target: "paigasus::tools::exec",
                error = %e,
                dir = %self.dir.display(),
                "cannot delete the scratch directory of the probe"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::protocol::Failed;
    use super::*;

    fn output(reply: &str) -> ExecOutput {
        ExecOutput {
            stdout: reply.into(),
            stderr: String::new(),
            exit_code: Some(0),
            timed_out: false,
            truncated: false,
        }
    }

    fn line(reply: &ProbeReply) -> String {
        format!("{}\n", serde_json::to_string(reply).unwrap())
    }

    #[test]
    fn only_one_good_reply_passes() {
        let passed = ProbeOutcome {
            down_interfaces: vec!["tunl0".into()],
        };
        let good = line(&Ok(passed.clone()));
        assert_eq!(read_reply(&output(&good)), Ok(passed));

        let failed = line(&Err(Failed {
            step: SandboxStep::CheckLandlockFs,
            errno: Some(5),
            detail: "why".into(),
        }));
        let e = read_reply(&output(&failed)).unwrap_err();
        assert_eq!((e.step, e.errno), (SandboxStep::CheckLandlockFs, Some(5)));
        assert_eq!(e.detail, "why");

        // The shell of the image can print a good line before the true reply.
        let forged = format!("{good}{failed}");
        for bad in ["", "\n", "{}", "noise", &forged, &format!("x{good}")] {
            let e = read_reply(&output(bad)).unwrap_err();
            assert_eq!(e.step, SandboxStep::InitExited, "{bad:?}");
        }
        for exit_code in [None, Some(1), Some(125)] {
            let mut out = output(&good);
            out.exit_code = exit_code;
            let e = read_reply(&out).unwrap_err();
            assert_eq!(e.step, SandboxStep::InitExited, "{exit_code:?}");
        }
        let mut late = output(&good);
        late.timed_out = true;
        let e = read_reply(&late).unwrap_err();
        assert_eq!(e.step, SandboxStep::InitExited);
        assert!(e.detail.contains("deadline"), "{e:?}");
    }

    #[test]
    fn a_failure_has_the_stderr_in_the_detail_only() {
        let mut out = output("");
        out.stderr = "s".repeat(5000);
        let e = failure(log_error(read_reply(&out).unwrap_err()));
        assert!(e.detail.contains("; stderr: sss"), "{e:?}");
        assert!(e.detail.len() < 1200, "{}", e.detail.len());
        assert_eq!(
            e.to_string(),
            "namespace sandbox probe failed at init_exited"
        );
    }

    #[test]
    fn scratch_is_private_and_goes_away() {
        let scratch = Scratch::new().unwrap();
        let dir = scratch.dir.clone();
        let mode = fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert!(scratch.canary().is_file());
        assert!(!scratch.canary().starts_with(scratch.workspace()));
        fs::write(scratch.workspace().join("file"), "x").unwrap();
        drop(scratch);
        assert!(!dir.exists());
    }

    /// Counts the log events.
    struct Counter(AtomicUsize);

    impl tracing::Subscriber for Counter {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, _: &tracing::Event<'_>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn each_failure_has_one_log_event() {
        let counted = |make: fn() -> ToolError| {
            let counter = Arc::new(Counter(AtomicUsize::new(0)));
            let e = tracing::subscriber::with_default(counter.clone(), || failure(make()));
            (e, counter.0.load(Ordering::SeqCst))
        };
        // A setup step and a check: `log_error` made the error.
        let (e, events) =
            counted(|| log_error(StepError::new(SandboxStep::CheckLandlockFs, "why")));
        assert_eq!((e.step, events), (SandboxStep::CheckLandlockFs, 1));

        // The wait for the init failed: `spawn_prepared` gives the plain error.
        let (e, events) =
            counted(|| ToolError::Other(io::Error::from_raw_os_error(libc::ECHILD).into()));
        assert_eq!((e.step, events), (SandboxStep::InitExited, 1));
        assert_eq!(e.errno, Some(libc::ECHILD));
    }

    /// A root directory and an init program that writes its working directory to `cwd`.
    ///
    /// The directory of the script is `"${0%/*}"`. A path in the text of the script would need
    /// quotes.
    fn fixture(then: &str) -> (tempfile::TempDir, NamespaceProbeParams) {
        let tmp = tempfile::tempdir().unwrap();
        let rootfs = tmp.path().join("rootfs");
        for dir in super::super::MOUNT_POINTS {
            fs::create_dir_all(rootfs.join(dir)).unwrap();
        }
        let init = tmp.path().join("init");
        let script = format!("#!/bin/sh\npwd > \"${{0%/*}}/cwd\"\n{then}\n");
        fs::write(&init, script).unwrap();
        fs::set_permissions(&init, fs::Permissions::from_mode(0o755)).unwrap();
        let mut params = NamespaceProbeParams::new(rootfs);
        params.init_program = Some(init);
        (tmp, params)
    }

    /// The scratch directories of all probes in the temporary directory.
    fn scratch_dirs() -> Vec<PathBuf> {
        fs::read_dir(std::env::temp_dir())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().as_bytes();
                name.starts_with(b"helikon-probe-")
            })
            .collect()
    }

    /// Marks the second process of [`a_timeout_deletes_the_scratch`].
    const OWN_TMP: &str = "HELIKON_TEST_OWN_TMP";

    /// The body runs in a second process with its own temporary directory. So no other probe can
    /// make or delete a scratch directory there.
    #[tokio::test]
    async fn a_timeout_deletes_the_scratch() {
        if runs_as_root() {
            eprintln!("SKIP: the probe refuses uid 0");
            return;
        }
        if super::super::super::os_sandbox::skip_without_landlock() {
            return;
        }
        if std::env::var_os(OWN_TMP).is_some() {
            timeout_body().await;
            println!("the body is done");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        // The space shows that the script has the correct quotes.
        let own = tmp.path().join("own tmp");
        fs::create_dir(&own).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("exec::ns::probe::tests::a_timeout_deletes_the_scratch")
            .env("TMPDIR", &own)
            .env(OWN_TMP, "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        // The line shows that the body ran.
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("the body is done\n"), "{stdout}");
    }

    async fn timeout_body() {
        assert_eq!(scratch_dirs(), [] as [PathBuf; 0]);
        // The directory of the script is in the temporary directory.
        let (tmp, params) =
            fixture("ls -d \"${0%/*}\"/../helikon-probe-* > \"${0%/*}/scratch\"\nsleep 60");
        let report = probe_within(params, Duration::from_secs(2)).await;
        let e = report.outcome.unwrap_err();
        assert_eq!(e.step, SandboxStep::InitHello, "{e:?}");
        assert!(e.detail.contains("deadline"), "{e:?}");
        assert_eq!(report.proc_available, None);
        // The init must not start in the workspace: a command can write files there.
        let cwd = fs::read_to_string(tmp.path().join("cwd")).unwrap();
        assert_eq!(cwd, "/\n");
        // The control: the scratch was there during the probe.
        let seen = fs::read_to_string(tmp.path().join("scratch")).unwrap();
        assert_eq!(seen.lines().count(), 1, "{seen:?}");
        assert_eq!(scratch_dirs(), [] as [PathBuf; 0]);
    }

    /// Runs only in the separate root run of the test binary.
    #[tokio::test]
    async fn probe_refuses_root() {
        if !runs_as_root() {
            eprintln!("SKIP: probe_refuses_root needs uid 0");
            return;
        }
        let (tmp, params) = fixture("exit 0");
        let e = probe_namespace_mode(params).await.outcome.unwrap_err();
        assert_eq!(e.step, SandboxStep::UserNamespace);
        assert_eq!(e.detail, "the worker runs as uid 0");
        assert!(!tmp.path().join("cwd").exists(), "the init started");
    }
}
