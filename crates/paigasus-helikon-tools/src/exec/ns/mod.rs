//! The namespace mode of the OS sandbox (SMA-920).

pub(crate) mod channel;
pub(crate) mod init;
mod probe;
pub(crate) mod protocol;
pub(crate) mod relay;
pub(crate) mod seccomp;
pub(crate) mod step;
pub(crate) mod syscalls;

use std::ffi::{CString, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use paigasus_helikon_core::ToolError;
use tokio::sync::Semaphore;

use super::os_sandbox::{add_fixed_env, probe_landlock};
use super::sandbox_init::{started_as_init, SANDBOX_INIT_ARG};
use super::{
    spawn_prepared, ExecConfig, ExecOutput, ExecRequest, ExecutionBackend, GroupMode, Isolation,
    OsSandboxError, ResourceLimits, SandboxGuarantees, SpawnHooks, DEFAULT_MAX_OUTPUT,
    DEFAULT_TIMEOUT, STOP_LIMIT,
};
use crate::sandbox::Sandbox;
use channel::{check_listener_fd, os_error, WorkerChannel};
use protocol::{InitConfig, InitMsg, Ready, RlimitsWire, PROTOCOL};
use relay::{start_relay, RelayHandle, RelaySettings, WarnLimiter};
use step::StepError;

pub use probe::{probe_namespace_mode, NamespaceProbeParams, NamespaceProbeReport, ProbeFailure};
pub use relay::RelayConnector;
pub use step::{NamespaceSetupError, SandboxStep};

/// The default init program: the executable of this process.
const SELF_EXE: &str = "/proc/self/exe";
/// The directories that `rootfs_dir` must have.
const MOUNT_POINTS: [&str; 4] = ["workspace", "tmp", "dev", "proc"];
/// The largest value of `max_relay_connections`.
const MAX_RELAY_CONNECTIONS: usize = 1024;
/// The largest value of `tmp_size_bytes`. The kernel rounds the size up to whole pages. Near
/// `u64::MAX` the sum wraps to 0 pages, and 0 means no limit.
pub(crate) const MAX_TMP_SIZE: u64 = i64::MAX as u64;
/// The longest command, in bytes. `execve` refuses a longer string (`MAX_ARG_STRLEN`, which also
/// counts the NUL byte).
const MAX_COMMAND_LEN: usize = 131_071;

/// The checked settings that a run sends to the init or uses for the relay.
pub(crate) struct NsSettings {
    /// The canonical path of the new root.
    pub(crate) rootfs_dir: PathBuf,
    /// The canonical path of the workspace.
    pub(crate) workspace: PathBuf,
    /// The canonical sources, and the destinations as the caller gave them.
    pub(crate) file_binds: Vec<(PathBuf, PathBuf)>,
    /// The whole environment of the command. It goes only into the `Config` frame.
    pub(crate) fixed_env: Vec<(OsString, OsString)>,
    pub(crate) tmp_size_bytes: u64,
    pub(crate) listener_port: u16,
    pub(crate) max_relay_connections: usize,
    pub(crate) relay: RelaySettings,
    pub(crate) max_processes: u64,
    pub(crate) max_open_files: u64,
    pub(crate) limits: ResourceLimits,
    /// [`SELF_EXE`] or a canonical path.
    pub(crate) init_program: PathBuf,
}

/// Builder for the namespace mode of the OS sandbox.
///
/// Make one with [`OsSandboxBackend::namespaced`](super::OsSandboxBackend::namespaced).
/// Only [`connector`](Self::connector) is required.
pub struct NamespaceBuilder {
    workspace: Sandbox,
    rootfs_dir: PathBuf,
    connector: Option<Arc<dyn RelayConnector>>,
    fixed_env: Vec<(OsString, OsString)>,
    file_binds: Vec<(PathBuf, PathBuf)>,
    tmp_size_bytes: u64,
    listener_port: u16,
    max_relay_connections: usize,
    relay_idle_timeout: Duration,
    max_processes: u64,
    max_open_files: u64,
    timeout: Duration,
    max_output_bytes: usize,
    limits: ResourceLimits,
    init_program: PathBuf,
}

impl NamespaceBuilder {
    pub(super) fn new(workspace: Sandbox, rootfs_dir: PathBuf) -> Self {
        Self {
            workspace,
            rootfs_dir,
            connector: None,
            fixed_env: Vec::new(),
            file_binds: Vec::new(),
            tmp_size_bytes: 256 << 20,
            listener_port: 3128,
            max_relay_connections: 64,
            relay_idle_timeout: RelaySettings::default().idle,
            max_processes: 512,
            max_open_files: 1024,
            timeout: DEFAULT_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT,
            limits: ResourceLimits::default(),
            init_program: PathBuf::from(SELF_EXE),
        }
    }

    /// The connector that opens the host side of each relayed connection.
    ///
    /// Required. There is no default.
    pub fn connector(mut self, connector: Arc<dyn RelayConnector>) -> Self {
        self.connector = Some(connector);
        self
    }

    /// The environment variables of the command (default: none).
    ///
    /// The command gets only these variables. Nothing comes from the environment of
    /// this process, so set a `PATH` with paths inside the sandbox.
    ///
    /// A second call adds to the first. The last value of a name wins.
    ///
    /// A name must not be empty and must not contain `=`. No name and no value can contain a NUL
    /// byte.
    pub fn fixed_env<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        add_fixed_env(&mut self.fixed_env, vars);
        self
    }

    /// Show the host file `src` read-only at the path `dst` in the sandbox (default: none).
    ///
    /// `src` must be a regular file outside `rootfs_dir`. `dst` must already exist as a
    /// regular file in `rootfs_dir`, and no part of it can be a symlink or `..`. Each call adds
    /// one file.
    ///
    /// `src` must not be in the workspace, because a command could change the file. `dst` must
    /// not be in `/workspace`, `/tmp`, `/dev` or `/proc`, because a later mount hides it.
    pub fn bind_ro_file(mut self, src: impl Into<PathBuf>, dst: impl Into<PathBuf>) -> Self {
        self.file_binds.push((src.into(), dst.into()));
        self
    }

    /// The size of the `tmpfs` at `/tmp`, in bytes (default 256 MiB, minimum 1, maximum
    /// `i64::MAX`).
    ///
    /// The kernel rounds the size up to a whole page. So with pages of 4096 bytes, the value 4097
    /// permits 8192 bytes.
    ///
    /// Each command gets a new, empty `/tmp`.
    pub fn tmp_size_bytes(mut self, n: u64) -> Self {
        self.tmp_size_bytes = n;
        self
    }

    /// The port of the relay listener on `127.0.0.1` in the sandbox (default 3128).
    ///
    /// The range is 1 to 65535.
    pub fn listener_port(mut self, port: u16) -> Self {
        self.listener_port = port;
        self
    }

    /// The most relayed connections at one time (default 64, range 1 to 1024).
    ///
    /// All runs of one backend share this limit.
    pub fn max_relay_connections(mut self, n: usize) -> Self {
        self.max_relay_connections = n;
        self
    }

    /// Close a relayed connection after this time without data (default 60 s).
    ///
    /// The value must be more than zero.
    pub fn relay_idle_timeout(mut self, timeout: Duration) -> Self {
        self.relay_idle_timeout = timeout;
        self
    }

    /// The most processes and threads of the command, as `RLIMIT_NPROC` (default 512,
    /// minimum 1). If the worker has a lower hard limit, the command gets that one.
    ///
    /// Two processes of the sandbox itself and the shell of the command share this limit. So the
    /// command can start its first child process only with a value of 4 or more.
    ///
    /// Before Linux 5.14, the kernel also counts the other processes of the worker's uid.
    ///
    /// The soft `RLIMIT_NPROC` of the worker is a second limit. From Linux 5.16, the kernel
    /// compares it with the number of all processes and threads of the worker's uid, also those of
    /// other sandboxes. So the command can fail to start a process below `max_processes`.
    pub fn max_processes(mut self, n: u64) -> Self {
        self.max_processes = n;
        self
    }

    /// The most open files of the command, as `RLIMIT_NOFILE` (default 1024, minimum 16). If the
    /// worker has a lower hard limit, the command gets that one.
    ///
    /// The command gets this value as its soft and its hard limit. The init raises its own soft
    /// limit to its hard limit before `fd_handoff`. So the protection of other sandboxes with the
    /// same uid needs a hard limit of the worker well above this value. For the default, use
    /// 65536 or more.
    ///
    /// The count of fds in flight of an ended command can stay up for a short time. The kernel
    /// frees socket cycles later. The limit does not cover inotify instances, pipe pages, epoll
    /// watches, POSIX message queue bytes, other host code that sends fds, commands that use
    /// `SCM_RIGHTS` themselves, and commands of other backends with the same uid. Run those under
    /// another uid.
    ///
    /// The sandbox itself and the shell of the command use some of the first fds. So a command
    /// that opens many files needs a value above its own count.
    ///
    /// Before this limit existed, a command had the `RLIMIT_NOFILE` of the worker. To keep a
    /// larger number, set it here. This is a breaking change of the default behavior.
    pub fn max_open_files(mut self, n: u64) -> Self {
        self.max_open_files = n;
        self
    }

    /// Wall-clock timeout for the sandbox setup and the command together (default 30 s).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Truncate captured stdout and stderr to this many bytes each (default 1 MiB).
    pub fn max_output_bytes(mut self, n: usize) -> Self {
        self.max_output_bytes = n;
        self
    }

    /// Resource limits for the command (default: the limits of this process).
    pub fn rlimits(mut self, limits: ResourceLimits) -> Self {
        self.limits = limits;
        self
    }

    /// The program that sets up the sandbox (default `/proc/self/exe`, the executable of
    /// this process).
    ///
    /// It must be an executable file outside `rootfs_dir`. It must not be in the workspace,
    /// because a command could replace it, and the next run would start the replacement outside
    /// the sandbox. Both rules also apply to the default.
    ///
    /// The backend starts the program with [`SANDBOX_INIT_ARG`] as its only argument. The
    /// program must call
    /// [`run_sandbox_init_if_requested`](crate::run_sandbox_init_if_requested) first in `main`.
    /// It starts in `/` with an empty environment. If it does not make the call, it runs outside
    /// the sandbox as an ordinary program, and each command fails at the step `init_hello`.
    ///
    /// The backend refuses to start a sandbox from a process that has this argument. So a host
    /// without the call does not start copies of itself without end. A custom init program that
    /// removes the argument, for example a wrapper script, defeats this guard. It must pass the
    /// argument on.
    pub fn init_program(mut self, path: impl Into<PathBuf>) -> Self {
        self.init_program = path.into();
        self
    }

    /// Finish building. It starts no process and makes no namespace.
    ///
    /// # Errors
    ///
    /// [`OsSandboxError::Config`] when one of these rules is broken:
    ///
    /// - A connector is set.
    /// - Each number and time is in the range that its method states.
    /// - Each `fixed_env` name is not empty and contains no `=`. No name and no value contains a
    ///   NUL byte.
    /// - `rootfs_dir` is an absolute path to a directory, and it is not `/`.
    /// - `rootfs_dir` does not equal or contain the workspace, a `bind_ro_file` source or
    ///   the init program. Symlinks are resolved before this check.
    /// - `rootfs_dir`, the init program and each `bind_ro_file` source are not in the
    ///   workspace, because a command could change them for the next run. Symlinks are resolved
    ///   before this check.
    /// - `rootfs_dir` has the directories `workspace`, `tmp`, `dev` and `proc`, and a
    ///   regular file for each `bind_ro_file` destination. No part of these paths is a
    ///   symlink or leaves `rootfs_dir`.
    /// - No `bind_ro_file` destination contains `..`.
    /// - No `bind_ro_file` destination is in `/workspace`, `/tmp`, `/dev` or `/proc`, because a
    ///   later mount hides it.
    /// - Each `bind_ro_file` source is a regular file.
    /// - The init program is an executable file. If the executable of this process was deleted,
    ///   the default init program is refused.
    /// - This process does not run as uid 0.
    ///
    /// [`OsSandboxError::Unsupported`] when the kernel cannot enforce Landlock.
    pub fn build(self) -> Result<Arc<dyn ExecutionBackend>, OsSandboxError> {
        let backend = self.into_backend()?;
        // Last, so that a kernel without Landlock does not hide a configuration error.
        probe_landlock()?;
        Ok(Arc::new(backend))
    }

    /// Check all [`OsSandboxError::Config`] rules and make the backend.
    fn into_backend(self) -> Result<NamespacedBackend, OsSandboxError> {
        let Some(connector) = self.connector else {
            return refuse("a connector is required");
        };
        if self.tmp_size_bytes == 0 {
            return refuse("tmp_size_bytes must be more than 0");
        }
        if self.tmp_size_bytes > MAX_TMP_SIZE {
            return refuse(format!("tmp_size_bytes must be at most {MAX_TMP_SIZE}"));
        }
        if !(1..=MAX_RELAY_CONNECTIONS).contains(&self.max_relay_connections) {
            return refuse(format!(
                "max_relay_connections must be in 1..={MAX_RELAY_CONNECTIONS}"
            ));
        }
        if self.relay_idle_timeout.is_zero() {
            return refuse("relay_idle_timeout must be more than 0");
        }
        if self.listener_port == 0 {
            return refuse("listener_port must not be 0");
        }
        if self.max_processes == 0 {
            return refuse("max_processes must be more than 0");
        }
        if self.max_open_files < 16 {
            return refuse("max_open_files must be at least 16");
        }
        check_fixed_env(&self.fixed_env)?;

        if !self.rootfs_dir.is_absolute() {
            return refuse("rootfs_dir must be an absolute path");
        }
        let rootfs_dir = resolve("rootfs_dir", &self.rootfs_dir)?;
        if rootfs_dir == Path::new("/") {
            return refuse("rootfs_dir must not be `/`");
        }
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
            .open(&rootfs_dir)
            .or_else(|e| refuse(format!("rootfs_dir must be a directory: {e}")))?;

        let mut file_binds = Vec::with_capacity(self.file_binds.len());
        for (src, dst) in self.file_binds {
            let src = resolve("a bind_ro_file source", &src)?;
            if !src.is_file() {
                return refuse(format!(
                    "a bind_ro_file source must be a regular file: {}",
                    src.display()
                ));
            }
            file_binds.push((src, dst));
        }

        let init_real = check_init_program(&self.init_program)?;
        // The init starts in `/` and not in the working directory of this process, so a
        // relative path must not stay relative. Keep `SELF_EXE`: it stays correct if the file on disk is
        // replaced after this check.
        let init_program = if self.init_program == Path::new(SELF_EXE) {
            self.init_program
        } else {
            init_real.clone()
        };

        check_overlaps(&rootfs_dir, self.workspace.root(), &file_binds, &init_real)?;
        check_mount_points(root.as_fd(), &file_binds)?;

        if runs_as_root() {
            return refuse("the process must not run as uid 0");
        }

        Ok(NamespacedBackend {
            cfg: ExecConfig {
                // Not the workspace: a command can write files there, and the init starts
                // outside the sandbox. Stage 2 goes to `/workspace` for the command.
                cwd: PathBuf::from("/"),
                // The init must start with an empty environment. The variables of the
                // command are in `settings`.
                env_allowlist: Vec::new(),
                fixed_env: Vec::new(),
                timeout: self.timeout,
                max_output_bytes: self.max_output_bytes,
            },
            permits: Arc::new(Semaphore::new(self.max_relay_connections)),
            warns: Arc::new(WarnLimiter::new()),
            connector,
            settings: NsSettings {
                rootfs_dir,
                workspace: self.workspace.root().to_path_buf(),
                file_binds,
                fixed_env: self.fixed_env,
                tmp_size_bytes: self.tmp_size_bytes,
                listener_port: self.listener_port,
                max_relay_connections: self.max_relay_connections,
                relay: RelaySettings {
                    idle: self.relay_idle_timeout,
                    ..RelaySettings::default()
                },
                max_processes: self.max_processes,
                max_open_files: self.max_open_files,
                limits: self.limits,
                init_program,
            },
        })
    }
}

/// Give the [`OsSandboxError::Config`] error for a broken rule.
fn refuse<T>(rule: impl Into<String>) -> Result<T, OsSandboxError> {
    Err(OsSandboxError::Config(rule.into()))
}

/// Check that each variable gives one correct `name=value` string for `execve`.
///
/// The error shows no value. It also shows only the part of a name before a `=`, because a caller
/// can put the whole `name=value` in the name.
fn check_fixed_env(vars: &[(OsString, OsString)]) -> Result<(), OsSandboxError> {
    for (name, value) in vars {
        if name.is_empty() {
            return refuse("a fixed_env name must not be empty");
        }
        let bytes = name.as_bytes();
        if let Some(end) = bytes.iter().position(|b| *b == b'=') {
            let start = String::from_utf8_lossy(&bytes[..end]);
            return refuse(format!(
                "the fixed_env name that starts with `{}` must not contain `=`",
                start.escape_debug()
            ));
        }
        if has_nul(name) || has_nul(value) {
            return refuse(format!(
                "the fixed_env variable `{}` must not contain a NUL byte",
                name.to_string_lossy().escape_debug()
            ));
        }
    }
    Ok(())
}

fn has_nul(s: &OsString) -> bool {
    s.as_bytes().contains(&0)
}

/// Whether this process runs as uid 0. Root is exempt from `RLIMIT_NPROC`.
fn runs_as_root() -> bool {
    // SAFETY: `getuid` and `geteuid` have no preconditions.
    unsafe { libc::getuid() == 0 || libc::geteuid() == 0 }
}

/// Check that the init program is an executable file. It gives the canonical path.
fn check_init_program(program: &Path) -> Result<PathBuf, OsSandboxError> {
    let real = resolve("the init program", program)?;
    if !real.is_file() {
        return refuse("the init program must be a regular file");
    }
    if let Err(e) = check_executable(&real) {
        return refuse(format!("the init program must be executable: {e}"));
    }
    Ok(real)
}

/// Resolve all symlinks of `path`. `what` names the setting in the error.
fn resolve(what: &str, path: &Path) -> Result<PathBuf, OsSandboxError> {
    path.canonicalize().or_else(|e| {
        refuse(format!(
            "{what} cannot be resolved: {}: {e}",
            path.display()
        ))
    })
}

/// Check that `rootfs_dir` holds no outer file, and that the workspace holds no trusted file.
///
/// All paths are canonical.
fn check_overlaps(
    rootfs_dir: &Path,
    workspace: &Path,
    file_binds: &[(PathBuf, PathBuf)],
    init_program: &Path,
) -> Result<(), OsSandboxError> {
    let sources = || {
        file_binds
            .iter()
            .map(|(src, _)| ("a bind_ro_file source", src.as_path()))
    };
    let outside = [("the workspace", workspace)]
        .into_iter()
        .chain(sources())
        .chain([("the init program", init_program)]);
    for (what, path) in outside {
        if path.starts_with(rootfs_dir) {
            return refuse(format!("rootfs_dir must not equal or contain {what}"));
        }
    }

    // A command can write in the workspace. It must not change what the next run uses.
    let trusted = [
        ("rootfs_dir", rootfs_dir),
        ("the init program", init_program),
    ]
    .into_iter()
    .chain(sources());
    for (what, path) in trusted {
        if path.starts_with(workspace) {
            return refuse(format!("{what} must not be in the workspace"));
        }
    }
    Ok(())
}

/// Check the fixed mount points and the destination of each bind below `root`.
fn check_mount_points(
    root: BorrowedFd<'_>,
    file_binds: &[(PathBuf, PathBuf)],
) -> Result<(), OsSandboxError> {
    for dir in MOUNT_POINTS {
        check_mount_point(root, "mount point", Path::new(dir), true)?;
    }
    for (_, dst) in file_binds {
        let bad = |why: &str| {
            refuse(format!(
                "bind_ro_file destination `{}` {why}",
                dst.display()
            ))
        };
        if dst.components().any(|part| part == Component::ParentDir) {
            return bad("must not contain `..`");
        }
        let real = without_dots(dst);
        if let Some(dir) = MOUNT_POINTS.iter().find(|dir| real.starts_with(dir)) {
            return bad(&format!("must not be in `/{dir}`"));
        }
        check_mount_point(root, "bind_ro_file destination", dst, false)?;
    }
    Ok(())
}

/// Remove the leading `/` and all `.` components of a sandbox path without `..`.
fn without_dots(path: &Path) -> PathBuf {
    path.components()
        .filter(|part| matches!(part, Component::Normal(_)))
        .collect()
}

/// Check that this process can execute the file at `path`.
fn check_executable(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `path` is a valid C string that lives during the call.
    if unsafe { libc::access(path.as_ptr(), libc::X_OK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Open the sandbox path `path` below `root`. A leading `/` means `root`.
///
/// It fails with `ELOOP` for a symlink in any part of the path, and with `EXDEV` for a path
/// that leaves `root`.
pub(crate) fn open_beneath(
    root: BorrowedFd<'_>,
    path: &Path,
    flags: libc::c_int,
) -> io::Result<OwnedFd> {
    // `RESOLVE_BENEATH` refuses an absolute path.
    let path = path.strip_prefix("/").unwrap_or(path);
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `open_how` has only integer fields, so all zeros is a valid value.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS;
    // SAFETY: `root` is an open fd, `path` is a valid C string and `how` is a valid
    // `open_how` of the given size. All of them live during the call.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            &how as *const libc::open_how,
            std::mem::size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call gave a new fd that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
}

/// Check that `path` exists below `root` with the right type.
fn check_mount_point(
    root: BorrowedFd<'_>,
    what: &str,
    path: &Path,
    want_dir: bool,
) -> Result<(), OsSandboxError> {
    let bad = |why: &str| refuse(format!("{what} `{}` {why}", path.display()));
    let meta = match open_beneath(root, path, libc::O_PATH).and_then(|fd| File::from(fd).metadata())
    {
        Ok(meta) => meta,
        Err(e) => {
            return match e.raw_os_error() {
                Some(libc::ELOOP) => bad("must not contain a symlink"),
                Some(libc::EXDEV) => bad("must be inside rootfs_dir"),
                Some(libc::ENOENT) => bad("does not exist in rootfs_dir"),
                _ => bad(&format!("cannot be opened: {e}")),
            }
        }
    };
    if want_dir && !meta.is_dir() {
        return bad("must be a directory");
    }
    if !want_dir && !meta.is_file() {
        return bad("must be a regular file");
    }
    Ok(())
}

/// The execution backend of the namespace mode.
pub(crate) struct NamespacedBackend {
    /// For the init process, so both environment lists are empty.
    cfg: ExecConfig,
    settings: NsSettings,
    /// One permit for each relayed connection, shared by all runs.
    permits: Arc<Semaphore>,
    /// The rate limit of the relay warnings, shared by all runs.
    warns: Arc<WarnLimiter>,
    connector: Arc<dyn RelayConnector>,
}

#[async_trait]
impl ExecutionBackend for NamespacedBackend {
    async fn run(&self, req: ExecRequest) -> Result<ExecOutput, ToolError> {
        // step 1
        self.check_request(&req.command)?;
        // `init_config` sets no probe. Only `probe.rs` does.
        self.run_init(self.init_config(&req.command), &mut None)
            .await
    }

    fn guarantees(&self) -> SandboxGuarantees {
        SandboxGuarantees {
            filesystem: Isolation::OsKernel,
            network: Isolation::Proxied,
            syscalls: Isolation::OsKernel,
            label: "os-sandbox (namespaces+landlock+seccomp, proxied)",
        }
    }
}

impl NamespacedBackend {
    /// Steps 2 to 8: start the init with `config`, and wait for its end.
    ///
    /// `ready` gets the report of the init about the complete sandbox, also when the run fails
    /// after it.
    async fn run_init(
        &self,
        config: InitConfig,
        ready: &mut Option<Ready>,
    ) -> Result<ExecOutput, ToolError> {
        // The entry function never returns in an init. So the call is missing in `main`, and this
        // copy of the host is outside the sandbox. Without this check it starts a further copy,
        // and that one does the same.
        if started_as_init() {
            return Err(log_error(StepError::new(
                SandboxStep::InitHello,
                "this process was started as the sandbox init, so it cannot start a sandbox: the \
                 call of `run_sandbox_init_if_requested()` is missing at the start of `main`",
            )));
        }
        // step 2
        let mut hooks = RunHooks::new(self, config).map_err(log_error)?;
        // step 3
        let high = hooks.child_fds.as_ref().expect("a new value has the fds");
        let high = high
            .dup_high()
            .map_err(|e| log_error(os_error(SandboxStep::InitHello, "F_DUPFD_CLOEXEC", &e)))?;
        let mut init = tokio::process::Command::new(&self.settings.init_program);
        init.arg(SANDBOX_INIT_ARG);
        let out = spawn_prepared(&self.cfg, init, GroupMode::NewSession, &mut hooks, |cmd| {
            // SAFETY: the hook runs in the forked child before `exec`. It calls only `dup2`,
            // which is async-signal-safe, and reads `errno`. It does not allocate or lock.
            unsafe {
                cmd.pre_exec(move || high.install());
            }
        })
        .await;
        *ready = hooks.ready;
        out
    }

    /// Refuse what `execve` in the sandbox cannot take.
    fn check_request(&self, command: &str) -> Result<(), ToolError> {
        let denied = |reason: String| Err(ToolError::Denied { reason });
        if command.len() > MAX_COMMAND_LEN {
            return denied(format!(
                "the command is longer than {MAX_COMMAND_LEN} bytes"
            ));
        }
        if command.contains('\0') {
            return denied("the command has a NUL byte".into());
        }
        // `build()` refuses this already. The init also checks it.
        if let Some((name, _)) = self
            .settings
            .fixed_env
            .iter()
            .find(|(name, value)| has_nul(name) || has_nul(value))
        {
            return Err(ToolError::Other(anyhow::anyhow!(
                "the fixed environment variable {name:?} has a NUL byte"
            )));
        }
        Ok(())
    }

    /// The configuration frame for one command.
    fn init_config(&self, command: &str) -> InitConfig {
        let bytes = |path: &Path| path.as_os_str().as_bytes().to_vec();
        let s = &self.settings;
        InitConfig {
            protocol: PROTOCOL,
            command: command.as_bytes().to_vec(),
            fixed_env: s
                .fixed_env
                .iter()
                .map(|(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec()))
                .collect(),
            rootfs_dir: bytes(&s.rootfs_dir),
            workspace: bytes(&s.workspace),
            file_binds: s
                .file_binds
                .iter()
                .map(|(src, dst)| (bytes(src), bytes(dst)))
                .collect(),
            tmp_size_bytes: s.tmp_size_bytes,
            listener_port: s.listener_port,
            // `build()` limits the value to 1024.
            max_relay_connections: s.max_relay_connections as u32,
            max_processes: s.max_processes,
            max_open_files: s.max_open_files,
            rlimits: RlimitsWire {
                cpu_seconds: s.limits.cpu_seconds,
                file_size_bytes: s.limits.file_size_bytes,
                address_space_bytes: s.limits.address_space_bytes,
            },
            // The kernel checks an id map against the effective ids.
            // SAFETY: both calls have no preconditions.
            outer_uid: unsafe { libc::geteuid() },
            // SAFETY: as above.
            outer_gid: unsafe { libc::getegid() },
            probe: None,
        }
    }
}

/// Log a setup failure, and make the error for the caller. Only the log has the detail.
fn log_error(e: StepError) -> ToolError {
    log_step(&e);
    ToolError::Other(anyhow::Error::new(NamespaceSetupError::from(e)))
}

/// Log a failed step with its detail.
fn log_step(e: &StepError) {
    tracing::warn!(
        target: "paigasus::tools::exec",
        step = %e.step,
        errno = ?e.errno,
        detail = %e.detail,
        "the namespace sandbox setup failed"
    );
}

/// Duplicate `fd` to the lowest free number from 10, with close-on-exec.
///
/// The init uses the fixed numbers 3 to 5. So a later `dup2` or `dup3` to one of them cannot
/// close this copy.
pub(crate) fn dup_high(fd: &OwnedFd) -> io::Result<OwnedFd> {
    // SAFETY: `F_DUPFD_CLOEXEC` takes an integer.
    let new = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
    if new < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call gave a new fd that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(new) })
}

/// Make two connected fds with `make`. It gets a place for both, and returns 0 for success.
pub(crate) fn fd_pair(
    make: impl FnOnce(*mut libc::c_int) -> libc::c_int,
) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    if make(fds.as_mut_ptr()) != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call gave two new fds that nothing else owns.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// The two fds that the init gets from the worker.
struct ChildFds {
    /// The init end of the control socket. It is a blocking socket.
    control: OwnedFd,
    /// The read end of the lifeline pipe.
    lifeline: OwnedFd,
}

impl ChildFds {
    fn dup_high(&self) -> io::Result<Self> {
        Ok(Self {
            control: dup_high(&self.control)?,
            lifeline: dup_high(&self.lifeline)?,
        })
    }

    /// Put the fds at the numbers that the init uses, without close-on-exec.
    ///
    /// `self` must come from [`dup_high`](Self::dup_high). Then no source is also a target.
    /// The function is async-signal-safe.
    fn install(&self) -> io::Result<()> {
        for (from, to) in [
            (&self.control, init::CONTROL_FD),
            (&self.lifeline, init::LIFELINE_FD),
        ] {
            // SAFETY: `dup2` has no memory-safety preconditions. This is the forked child before
            // `exec`, so no Rust value there uses the old fd of the number again.
            if unsafe { libc::dup2(from.as_raw_fd(), to) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

/// The worker side of one run. A drop stops the relay and closes the lifeline.
struct RunHooks<'a> {
    backend: &'a NamespacedBackend,
    config: InitConfig,
    /// The originals of the init's fds, until the spawn is done. They keep the numbers 3 and 4
    /// in use, so that the spawn itself does not use these numbers.
    child_fds: Option<ChildFds>,
    /// The worker end of the control socket, until the setup starts.
    control: Option<OwnedFd>,
    /// The worker end of the lifeline. Nobody writes to it. When the last copy closes, stage 1
    /// kills PID 1, waits until PID 1 is reaped, and exits. `begin_stop` closes it on a timeout.
    /// A drop of these hooks closes it on all other paths.
    lifeline: Option<OwnedFd>,
    relay: Option<RelayHandle>,
    /// The report of the init. It is set only when the whole setup is complete.
    ready: Option<Ready>,
    /// The step that the setup reached.
    reached: SandboxStep,
}

impl<'a> RunHooks<'a> {
    fn new(backend: &'a NamespacedBackend, config: InitConfig) -> Result<Self, StepError> {
        let failed =
            |what: &'static str| move |e: io::Error| os_error(SandboxStep::InitHello, what, &e);
        let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
        // SAFETY: `fd_pair` gives a place for two fds.
        let (control, init_control) =
            fd_pair(|fds| unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, fds) })
                .map_err(failed("socketpair"))?;
        // SAFETY: as above.
        let (init_lifeline, lifeline) = fd_pair(|fds| unsafe { libc::pipe2(fds, libc::O_CLOEXEC) })
            .map_err(failed("lifeline pipe"))?;
        Ok(Self {
            backend,
            config,
            child_fds: Some(ChildFds {
                control: init_control,
                lifeline: init_lifeline,
            }),
            control: Some(control),
            lifeline: Some(lifeline),
            relay: None,
            ready: None,
            reached: SandboxStep::InitHello,
        })
    }

    /// Steps 5 to 7: the frames, the check of the listener, and the relay.
    async fn set_up(&mut self) -> Result<(), StepError> {
        let control = self.control.take().expect("the setup runs one time");
        let mut channel = WorkerChannel::new(control)?;
        channel.recv_hello().await?;

        self.reached = SandboxStep::Protocol;
        if let Err(e) = channel.send_config(&self.config).await {
            // The init can fail before it reads the whole frame. Its report is in the socket then.
            if e.step == SandboxStep::InitExited {
                if let Ok((InitMsg::Failed(failed), _)) = channel.recv_init_msg().await {
                    return Err(failed.into());
                }
            }
            return Err(e);
        }

        self.reached = SandboxStep::InitExited;
        let (ready, listener) = match channel.recv_init_msg().await? {
            (InitMsg::Ready(ready), Some(listener)) => (ready, listener),
            (InitMsg::Failed(failed), _) => return Err(failed.into()),
            (InitMsg::Ready(_), None) => {
                return Err(StepError::new(SandboxStep::FdHandoff, "no listener fd"))
            }
        };
        let settings = &self.backend.settings;
        check_listener_fd(&listener, settings.listener_port)?;

        // Before `Go`, so that the command never runs after a failure here.
        let relay = start_relay(
            listener,
            self.backend.permits.clone(),
            self.backend.warns.clone(),
            self.backend.connector.clone(),
            settings.relay,
        )
        .map_err(|e| os_error(SandboxStep::FdHandoff, "cannot start the relay", &e))?;

        // The command starts after this byte, so everything that can fail comes before it. An
        // error drops `relay`, which stops it.
        self.reached = SandboxStep::Go;
        channel.send_go().await?;
        drop(channel);
        self.ready = Some(ready);
        self.relay = Some(relay);
        Ok(())
    }
}

#[async_trait]
impl SpawnHooks for RunHooks<'_> {
    fn spawn_failed(&mut self, error: io::Error) -> ToolError {
        log_error(os_error(
            SandboxStep::InitHello,
            "cannot start the init program",
            &error,
        ))
    }

    async fn after_spawn(&mut self) -> Result<(), ToolError> {
        // While this process holds a copy, the control socket never gives EOF.
        self.child_fds = None;
        self.set_up().await.map_err(log_error)
    }

    fn setup_timed_out(&mut self) -> ToolError {
        let detail = match self.reached {
            SandboxStep::InitHello => "the deadline passed before the init program said Hello",
            // The init sends no progress, so the worker does not know its step.
            SandboxStep::InitExited => {
                "the deadline passed while the init was building the sandbox"
            }
            _ => "the deadline passed during the setup",
        };
        log_error(StepError::new(self.reached, detail))
    }

    fn begin_stop(&mut self) -> Option<Duration> {
        // Stage 1 sees the closed lifeline. It exits only after the last process of the sandbox
        // is gone.
        self.lifeline = None;
        Some(STOP_LIMIT)
    }

    fn after_wait(&mut self) {
        // step 8
        if let Some(relay) = self.relay.take() {
            relay.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::net::{Shutdown, TcpListener};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::OsSandboxBackend;
    use super::channel::InitChannel;
    use super::protocol::{Failed, Hello, Ready};
    use super::*;

    /// A rootfs that obeys all rules, with a workspace and a bind source next to it.
    struct Fixture {
        tmp: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let f = Self {
                tmp: tempfile::tempdir().unwrap(),
            };
            for dir in MOUNT_POINTS.iter().chain(&["helper"]) {
                fs::create_dir_all(f.rootfs().join(dir)).unwrap();
            }
            fs::write(f.rootfs().join("helper/ca.pem"), "").unwrap();
            fs::create_dir(f.path("ws")).unwrap();
            fs::write(f.path("ca.pem"), "pem").unwrap();
            f
        }

        fn path(&self, name: &str) -> PathBuf {
            self.tmp.path().join(name)
        }

        fn rootfs(&self) -> PathBuf {
            self.path("rootfs")
        }

        /// An executable script at `path` that writes the file `marker` in its own directory.
        fn script(&self, path: &Path) {
            fs::write(path, "#!/bin/sh\necho x > \"${0%/*}/marker\"\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn builder_at(&self, workspace: &Path, rootfs: impl Into<PathBuf>) -> NamespaceBuilder {
            OsSandboxBackend::namespaced(Sandbox::open(workspace).unwrap(), rootfs)
                .connector(Arc::new(|| async { Err(io::Error::other("not used")) }))
        }

        /// A builder that obeys all rules, with one bind.
        fn builder(&self) -> NamespaceBuilder {
            self.builder_at(&self.path("ws"), self.rootfs())
                .bind_ro_file(self.path("ca.pem"), "/helper/ca.pem")
        }
    }

    fn is_root() -> bool {
        // SAFETY: `geteuid` has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }

    /// The positive tests need a uid that is not 0. Returns true if the caller should return.
    fn skip_as_root() -> bool {
        if is_root() {
            eprintln!("SKIP: the namespace builder refuses uid 0");
        }
        is_root()
    }

    /// `build()` must give a `Config` error whose text contains `rule`.
    #[track_caller]
    fn refused(builder: NamespaceBuilder, rule: &str) {
        match builder.build() {
            Err(OsSandboxError::Config(msg)) => {
                assert!(msg.contains(rule), "`{msg}` does not contain `{rule}`");
            }
            Err(e) => panic!("expected a Config error with `{rule}`, got: {e}"),
            Ok(_) => panic!("expected a Config error with `{rule}`, got a backend"),
        }
    }

    #[test]
    fn no_connector_is_refused() {
        let f = Fixture::new();
        let ws = Sandbox::open(f.path("ws")).unwrap();
        refused(
            OsSandboxBackend::namespaced(ws, f.rootfs()),
            "a connector is required",
        );
    }

    #[test]
    fn numbers_out_of_range_are_refused() {
        let f = Fixture::new();
        for size in [0, MAX_TMP_SIZE + 1, u64::MAX] {
            refused(f.builder().tmp_size_bytes(size), "tmp_size_bytes");
        }
        refused(
            f.builder().max_relay_connections(0),
            "max_relay_connections",
        );
        refused(
            f.builder().max_relay_connections(1025),
            "max_relay_connections",
        );
        refused(
            f.builder().relay_idle_timeout(Duration::ZERO),
            "relay_idle_timeout",
        );
        refused(f.builder().listener_port(0), "listener_port");
        refused(f.builder().max_processes(0), "max_processes");
        refused(
            f.builder().max_open_files(15),
            "max_open_files must be at least 16",
        );
    }

    /// `execve` takes one string `name=value` for each variable.
    #[test]
    fn bad_fixed_env_is_refused() {
        let f = Fixture::new();
        for (name, value, rule) in [
            ("A", "a\0b", "`A` must not contain a NUL byte"),
            ("A\0B", "b", "must not contain a NUL byte"),
            ("", "a", "must not be empty"),
            ("=", "a", "must not contain `=`"),
            ("A=", "a", "must not contain `=`"),
            ("A=hidden", "a", "starts with `A` must not contain `=`"),
            ("A=hidden\0", "a", "starts with `A` must not contain `=`"),
        ] {
            refused(f.builder().fixed_env([("B", "b"), (name, value)]), rule);
        }
        // A caller can put the whole `name=value` in the name. The value can be a secret.
        for (name, value) in [("A=hidden", ""), ("A", "hidden\0")] {
            let built = f.builder().fixed_env([(name, value)]).build();
            let e = built.err().expect("a Config error");
            assert!(!e.to_string().contains("hidden"), "{e}");
        }
    }

    #[test]
    fn unusual_fixed_env_is_accepted() {
        if skip_as_root() {
            return;
        }
        let not_utf8 = OsString::from_vec(vec![0xff, 0xfe]);
        let vars: [(OsString, OsString); 4] = [
            ("A".into(), "b=c".into()),
            ("EMPTY".into(), "".into()),
            ("B".into(), not_utf8.clone()),
            (not_utf8, "b".into()),
        ];
        let b = Fixture::new()
            .builder()
            .fixed_env(vars.clone())
            .into_backend();
        let b = b.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.settings.fixed_env, vars);
    }

    /// The second barrier: a bad variable that `build()` did not see starts no process.
    #[tokio::test]
    async fn run_refuses_a_nul_byte_in_the_fixed_env() {
        if skip_as_root() {
            return;
        }
        let f = Fixture::new();
        let init = f.path("init");
        f.script(&init);
        let backend = f.builder().init_program(&init).into_backend();
        let mut backend = backend.unwrap_or_else(|e| panic!("{e}"));
        for (name, value) in [("A", "a\0b"), ("A\0B", "b")] {
            backend.settings.fixed_env = vec![(name.into(), value.into())];
            let e = backend.run(ExecRequest::new("true")).await.unwrap_err();
            assert!(format!("{e:?}").contains("has a NUL byte"), "{e:?}");
        }
        assert!(!f.path("marker").exists(), "the init program ran");
        // The control: without the bad variable, the same script runs.
        // The kernel refuses to start it while a child of another test thread has its file open for
        // writing, so try again.
        backend.settings.fixed_env.clear();
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while !f.path("marker").exists() {
            assert!(std::time::Instant::now() < end, "the script did not run");
            backend.run(ExecRequest::new("true")).await.unwrap_err();
        }
    }

    #[test]
    fn numbers_at_the_limits_are_accepted() {
        if skip_as_root() {
            return;
        }
        let f = Fixture::new();
        for (n, size) in [(1, 1), (1024, MAX_TMP_SIZE)] {
            let b = f
                .builder()
                .tmp_size_bytes(size)
                .max_relay_connections(n)
                .relay_idle_timeout(Duration::from_nanos(1))
                .listener_port(1)
                .max_processes(1)
                .max_open_files(16)
                .into_backend()
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(b.permits.available_permits(), n);
        }
    }

    #[test]
    fn max_open_files_defaults_to_1024() {
        if skip_as_root() {
            return;
        }
        let f = Fixture::new();
        let backend = f.builder().into_backend().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(backend.init_config("true").max_open_files, 1024);
    }

    #[test]
    fn relative_rootfs_is_refused() {
        let f = Fixture::new();
        // This path leads to the valid rootfs, so only the rule can refuse it.
        let up = "../".repeat(std::env::current_dir().unwrap().components().count() - 1);
        let rel = PathBuf::from(up).join(f.rootfs().strip_prefix("/").unwrap());
        assert!(rel.join("workspace").is_dir());
        refused(f.builder_at(&f.path("ws"), rel), "must be an absolute path");
    }

    #[test]
    fn rootfs_that_is_not_a_directory_is_refused() {
        let f = Fixture::new();
        let ws = f.path("ws");
        refused(
            f.builder_at(&ws, f.path("missing")),
            "rootfs_dir cannot be resolved",
        );
        refused(
            f.builder_at(&ws, f.path("ca.pem")),
            "rootfs_dir must be a directory",
        );
    }

    #[test]
    fn root_directory_as_rootfs_is_refused() {
        let f = Fixture::new();
        symlink("/", f.path("slash")).unwrap();
        for rootfs in [PathBuf::from("/"), f.path("slash")] {
            refused(
                f.builder_at(&f.path("ws"), rootfs),
                "rootfs_dir must not be `/`",
            );
        }
    }

    #[test]
    fn rootfs_with_the_workspace_is_refused() {
        let f = Fixture::new();
        let rule = "must not equal or contain the workspace";
        symlink(f.rootfs(), f.path("link")).unwrap();
        for workspace in [f.rootfs(), f.rootfs().join("helper")] {
            for rootfs in [f.rootfs(), f.path("link")] {
                refused(f.builder_at(&workspace, rootfs), rule);
            }
        }
    }

    #[test]
    fn rootfs_with_a_bind_source_is_refused() {
        let f = Fixture::new();
        let rule = "must not equal or contain a bind_ro_file source";
        let inside = f.rootfs().join("helper/key.pem");
        fs::write(&inside, "").unwrap();
        symlink(&inside, f.path("key-link.pem")).unwrap();
        symlink(f.rootfs(), f.path("link")).unwrap();
        for source in [inside, f.path("key-link.pem")] {
            for rootfs in [f.rootfs(), f.path("link")] {
                refused(
                    f.builder_at(&f.path("ws"), rootfs)
                        .bind_ro_file(&source, "/helper/ca.pem"),
                    rule,
                );
            }
        }
    }

    #[test]
    fn rootfs_with_the_init_program_is_refused() {
        let f = Fixture::new();
        let rule = "must not equal or contain the init program";
        let inside = f.rootfs().join("helper/init");
        f.script(&inside);
        symlink(&inside, f.path("init-link")).unwrap();
        symlink(f.rootfs(), f.path("link")).unwrap();
        for init in [inside, f.path("init-link")] {
            for rootfs in [f.rootfs(), f.path("link")] {
                refused(
                    f.builder_at(&f.path("ws"), rootfs).init_program(&init),
                    rule,
                );
            }
        }
    }

    #[test]
    fn missing_mount_points_are_refused() {
        for dir in MOUNT_POINTS {
            let f = Fixture::new();
            fs::remove_dir(f.rootfs().join(dir)).unwrap();
            refused(
                f.builder(),
                &format!("mount point `{dir}` does not exist in rootfs_dir"),
            );
        }
    }

    #[test]
    fn mount_points_of_the_wrong_type_are_refused() {
        for dir in MOUNT_POINTS {
            let f = Fixture::new();
            let path = f.rootfs().join(dir);
            fs::remove_dir(&path).unwrap();
            fs::write(&path, "").unwrap();
            refused(
                f.builder(),
                &format!("mount point `{dir}` must be a directory"),
            );
        }
    }

    #[test]
    fn symlinked_mount_points_are_refused() {
        for dir in MOUNT_POINTS {
            let f = Fixture::new();
            let path = f.rootfs().join(dir);
            fs::remove_dir(&path).unwrap();
            // The target is inside the rootfs, so only the symlink rule can refuse it.
            symlink("helper", &path).unwrap();
            refused(
                f.builder(),
                &format!("mount point `{dir}` must not contain a symlink"),
            );
        }
    }

    #[test]
    fn bad_bind_destinations_are_refused() {
        let f = Fixture::new();
        symlink("ca.pem", f.rootfs().join("helper/link.pem")).unwrap();
        symlink("helper", f.rootfs().join("helper-link")).unwrap();
        for (dst, rule) in [
            ("/helper/missing.pem", "does not exist in rootfs_dir"),
            ("/helper", "must be a regular file"),
            ("/", "does not exist in rootfs_dir"),
            // Symlinks whose target is inside the rootfs.
            ("/helper/link.pem", "must not contain a symlink"),
            ("/helper-link/ca.pem", "must not contain a symlink"),
            // The file `ca.pem` next to the rootfs exists.
            ("/../ca.pem", "must not contain `..`"),
            ("../ca.pem", "must not contain `..`"),
            ("/helper/../../ca.pem", "must not contain `..`"),
            // These lead to the valid file `/helper/ca.pem`.
            ("/tmp/../helper/ca.pem", "must not contain `..`"),
            ("/helper/../helper/ca.pem", "must not contain `..`"),
        ] {
            refused(
                f.builder().bind_ro_file(f.path("ca.pem"), dst),
                &format!("bind_ro_file destination `{dst}` {rule}"),
            );
        }
        assert!(f.rootfs().join("../ca.pem").is_file());
    }

    #[test]
    fn bad_bind_sources_are_refused() {
        let f = Fixture::new();
        refused(
            f.builder()
                .bind_ro_file(f.path("missing.pem"), "/helper/ca.pem"),
            "bind_ro_file source cannot be resolved",
        );
        refused(
            f.builder().bind_ro_file(f.path("ws"), "/helper/ca.pem"),
            "bind_ro_file source must be a regular file",
        );
    }

    #[test]
    fn bad_init_programs_are_refused() {
        let f = Fixture::new();
        refused(
            f.builder().init_program(f.path("missing")),
            "the init program cannot be resolved",
        );
        // A directory has the `x` permission, so only the file rule can refuse it.
        refused(
            f.builder().init_program(f.path("ws")),
            "the init program must be a regular file",
        );
        refused(
            f.builder().init_program(f.path("ca.pem")),
            "the init program must be executable",
        );
    }

    #[test]
    fn init_program_in_the_workspace_is_refused() {
        let f = Fixture::new();
        let rule = "the init program must not be in the workspace";
        let inside = f.path("ws/init");
        f.script(&inside);
        symlink(&inside, f.path("init-link")).unwrap();
        refused(f.builder().init_program(&inside), rule);
        refused(f.builder().init_program(f.path("init-link")), rule);
    }

    /// The default init program is the test binary, so its directory is the workspace.
    #[test]
    fn default_init_program_in_the_workspace_is_refused() {
        let f = Fixture::new();
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        refused(
            f.builder_at(exe.parent().unwrap(), f.rootfs()),
            "the init program must not be in the workspace",
        );
    }

    /// Starts a copy of the test binary that deletes itself and then calls `build()`.
    #[test]
    fn deleted_executable_is_refused() {
        const CHILD: &str = "HELIKON_TEST_DELETED_EXE";
        let f = Fixture::new();
        if std::env::var_os(CHILD).is_some() {
            fs::remove_file(std::env::current_exe().unwrap()).unwrap();
            refused(f.builder(), "the init program cannot be resolved");
            return;
        }
        let copy = f.path("test-copy");
        fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        // Other test threads fork. Until its `exec`, such a child holds the fd with which
        // `copy` was written, and the kernel refuses to start a file that is open for writing.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let out = loop {
            let out = std::process::Command::new(&copy)
                .args(["--exact", "exec::ns::tests::deleted_executable_is_refused"])
                .env(CHILD, "1")
                .output();
            match out {
                Err(e)
                    if e.kind() == io::ErrorKind::ExecutableFileBusy
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                out => break out.unwrap(),
            }
        };
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{text}");
        assert!(text.contains("1 passed"), "the child ran no test: {text}");
        assert!(!copy.exists(), "the child must delete its executable");
    }

    #[test]
    fn rootfs_in_the_workspace_is_refused() {
        let f = Fixture::new();
        let rule = "rootfs_dir must not be in the workspace";
        let inside = f.path("ws/rootfs");
        fs::rename(f.rootfs(), &inside).unwrap();
        symlink(&inside, f.path("link")).unwrap();
        refused(f.builder_at(&f.path("ws"), &inside), rule);
        refused(f.builder_at(&f.path("ws"), f.path("link")), rule);
    }

    #[test]
    fn bind_source_in_the_workspace_is_refused() {
        let f = Fixture::new();
        let rule = "a bind_ro_file source must not be in the workspace";
        let inside = f.path("ws/ca.pem");
        fs::write(&inside, "").unwrap();
        symlink(&inside, f.path("ca-link.pem")).unwrap();
        for source in [inside, f.path("ca-link.pem")] {
            refused(f.builder().bind_ro_file(source, "/helper/ca.pem"), rule);
        }
    }

    #[test]
    fn bind_destinations_below_a_mount_point_are_refused() {
        let f = Fixture::new();
        for dir in MOUNT_POINTS {
            // The file exists, so only the rule can refuse it.
            fs::write(f.rootfs().join(dir).join("x"), "").unwrap();
            for dst in [
                format!("/{dir}"),
                format!("/{dir}/x"),
                format!("{dir}/x"),
                format!("/./{dir}/x"),
            ] {
                refused(
                    f.builder().bind_ro_file(f.path("ca.pem"), &dst),
                    &format!("destination `{dst}` must not be in `/{dir}`"),
                );
            }
        }
    }

    /// A sibling with the same name prefix is not inside.
    #[test]
    fn names_with_the_same_prefix_are_accepted() {
        if skip_as_root() {
            return;
        }
        let f = Fixture::new();
        for name in ["rootfs/tmpfile", "rootfs/devices", "ws-ca.pem"] {
            fs::write(f.path(name), "").unwrap();
        }
        f.script(&f.path("ws-init"));
        fs::rename(f.rootfs(), f.path("ws-rootfs")).unwrap();
        f.builder_at(&f.path("ws"), f.path("ws-rootfs"))
            .init_program(f.path("ws-init"))
            .bind_ro_file(f.path("ws-ca.pem"), "/tmpfile")
            .bind_ro_file(f.path("ws-ca.pem"), "/devices")
            .bind_ro_file(f.path("ws-ca.pem"), "/./helper/ca.pem")
            .into_backend()
            .unwrap_or_else(|e| panic!("{e}"));
    }

    /// Runs only in the separate root run of the test binary.
    #[test]
    fn build_refuses_root() {
        if !is_root() {
            eprintln!("SKIP: build_refuses_root needs uid 0");
            return;
        }
        refused(Fixture::new().builder(), "uid 0");
    }

    #[test]
    fn guarantees_are_proxied() {
        if skip_as_root() {
            return;
        }
        let b = Fixture::new().builder().into_backend();
        let g = b.unwrap_or_else(|e| panic!("{e}")).guarantees();
        assert_eq!(g.filesystem, Isolation::OsKernel);
        assert_eq!(g.network, Isolation::Proxied);
        assert_eq!(g.syscalls, Isolation::OsKernel);
        assert_eq!(g.label, "os-sandbox (namespaces+landlock+seccomp, proxied)");
    }

    #[test]
    fn build_starts_no_process() {
        if skip_as_root() {
            return;
        }
        let f = Fixture::new();
        let init = f.path("init");
        f.script(&init);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let built = f
            .builder()
            .init_program(&init)
            .connector(Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                async { Err(io::Error::other("not used")) }
            }))
            .build();
        // A kernel without Landlock is not a failure of this test.
        assert!(!matches!(built, Err(OsSandboxError::Config(_))));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!f.path("marker").exists(), "build() started the init");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        // The control: the same script does write the marker.
        assert!(std::process::Command::new(&init)
            .status()
            .unwrap()
            .success());
        assert!(f.path("marker").exists());
    }

    /// A fixed `LD_PRELOAD` must not reach the init, so it goes only into the settings.
    #[test]
    fn init_gets_no_env() {
        if skip_as_root() {
            return;
        }
        let b = Fixture::new()
            .builder()
            .fixed_env([("LD_PRELOAD", "/x.so"), ("A", "1")])
            .fixed_env([("A", "2")])
            .into_backend()
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(b.cfg.env_allowlist.is_empty());
        assert!(b.cfg.fixed_env.is_empty());
        let want: Vec<(OsString, OsString)> = vec![
            ("LD_PRELOAD".into(), "/x.so".into()),
            ("A".into(), "2".into()),
        ];
        assert_eq!(b.settings.fixed_env, want);
    }

    /// The worker side of a run, and the init end of its control socket.
    fn hooks(backend: &NamespacedBackend) -> (RunHooks<'_>, InitChannel) {
        let hooks = RunHooks::new(backend, backend.init_config("true")).unwrap();
        let control = &hooks.child_fds.as_ref().unwrap().control;
        let init = InitChannel::new(control.try_clone().unwrap());
        (hooks, init)
    }

    #[track_caller]
    fn setup_error(error: ToolError) -> NamespaceSetupError {
        let ToolError::Other(e) = error else {
            panic!("not a setup error: {error}");
        };
        e.downcast().unwrap()
    }

    fn ready() -> InitMsg {
        InitMsg::Ready(Ready {
            proc_available: false,
            landlock_abi: 0,
            tcp_port_rule: false,
            nproc_scoped: false,
        })
    }

    /// The command starts after `Go`. So the init must not get it for a wrong listener.
    #[tokio::test]
    async fn only_a_checked_listener_gets_go() {
        if skip_as_root() {
            return;
        }
        let right = TcpListener::bind("127.0.0.1:0").unwrap();
        let wrong = TcpListener::bind("127.0.0.1:0").unwrap();
        let backend = Fixture::new()
            .builder()
            .listener_port(right.local_addr().unwrap().port())
            .into_backend()
            .unwrap_or_else(|e| panic!("{e}"));
        for (listener, accepted) in [(right, true), (wrong, false)] {
            let (mut hooks, mut init) = hooks(&backend);
            let init = std::thread::spawn(move || {
                init.send(&Hello::current(), None).unwrap();
                init.recv_config().unwrap();
                init.send(&ready(), Some(listener.as_fd())).unwrap();
                init.recv_go().is_ok()
            });
            let result = hooks.after_spawn().await;
            assert_eq!(hooks.relay.is_some(), accepted);
            // The probe shows these facts only for a complete setup.
            assert_eq!(hooks.ready.is_some(), accepted);
            assert_eq!(init.join().unwrap(), accepted, "the Go byte");
            match result {
                Ok(()) => assert!(accepted),
                Err(e) => assert_eq!(setup_error(e).step, SandboxStep::FdHandoff),
            }
        }
    }

    /// The relay starts before `Go`. If the init cannot take `Go`, the listener must close.
    #[tokio::test]
    async fn a_failed_go_stops_the_relay() {
        if skip_as_root() {
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let backend = Fixture::new()
            .builder()
            .listener_port(addr.port())
            .into_backend()
            .unwrap_or_else(|e| panic!("{e}"));
        let (mut hooks, mut init) = hooks(&backend);
        let control = &hooks.child_fds.as_ref().unwrap().control;
        let socket = UnixStream::from(control.try_clone().unwrap());
        let init = std::thread::spawn(move || {
            init.send(&Hello::current(), None).unwrap();
            init.recv_config().unwrap();
            // From here, a send of the worker gives `EPIPE`.
            socket.shutdown(Shutdown::Read).unwrap();
            init.send(&ready(), Some(listener.as_fd())).unwrap();
        });
        let error = hooks.after_spawn().await.unwrap_err();
        init.join().unwrap();
        let error = setup_error(error);
        assert!(error.detail.contains("Go byte"), "{error:?}");
        assert!(hooks.relay.is_none());
        assert!(hooks.ready.is_none(), "the setup did not complete");
        // The runtime stops the relay soon after the drop.
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while std::net::TcpStream::connect(addr).is_ok() {
            assert!(std::time::Instant::now() < end, "the listener is open");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The init can fail and end before it reads the configuration. Its report must not be lost.
    #[tokio::test]
    async fn an_early_failure_keeps_its_step() {
        if skip_as_root() {
            return;
        }
        let backend = Fixture::new().builder().into_backend();
        let backend = backend.unwrap_or_else(|e| panic!("{e}"));
        let (mut hooks, mut init) = hooks(&backend);
        init.send(&Hello::current(), None).unwrap();
        let failed = Failed::from(StepError::new(SandboxStep::Tmp, "early"));
        init.send(&InitMsg::Failed(failed), None).unwrap();
        drop(init);
        let error = hooks.after_spawn().await.unwrap_err();
        assert_eq!(setup_error(error).step, SandboxStep::Tmp);
    }

    /// The error of a deadline names the step that the setup reached.
    #[tokio::test]
    async fn a_deadline_names_the_reached_step() {
        if skip_as_root() {
            return;
        }
        let backend = Fixture::new().builder().into_backend();
        let backend = backend.unwrap_or_else(|e| panic!("{e}"));
        for (with_hello, step, detail) in [
            (
                false,
                SandboxStep::InitHello,
                "before the init program said Hello",
            ),
            (
                true,
                SandboxStep::InitExited,
                "while the init was building the sandbox",
            ),
        ] {
            let (mut hooks, mut init) = hooks(&backend);
            if with_hello {
                init.send(&Hello::current(), None).unwrap();
            }
            let limit = Duration::from_millis(500);
            tokio::time::timeout(limit, hooks.after_spawn())
                .await
                .expect_err("the init does not answer");
            let e = setup_error(hooks.setup_timed_out());
            assert_eq!(e.step, step);
            assert!(e.detail.contains(detail), "{e:?}");
        }
    }

    /// The init starts in `/`, so a relative path must not stay relative. A symlink must not
    /// change after the check.
    #[test]
    fn settings_hold_canonical_paths() {
        if skip_as_root() {
            return;
        }
        let f = Fixture::new();
        f.script(&f.path("init"));
        for (link, target) in [("r", "rootfs"), ("c", "ca.pem"), ("i", "init")] {
            symlink(f.path(target), f.path(link)).unwrap();
        }
        let b = f
            .builder_at(&f.path("ws"), f.path("r"))
            .bind_ro_file(f.path("c"), "/helper/ca.pem")
            .init_program(f.path("i"))
            .into_backend()
            .unwrap_or_else(|e| panic!("{e}"));
        let real = |name: &str| f.path(name).canonicalize().unwrap();
        assert_eq!(b.settings.rootfs_dir, real("rootfs"));
        assert_eq!(
            b.settings.file_binds,
            [(real("ca.pem"), PathBuf::from("/helper/ca.pem"))]
        );
        assert_eq!(b.settings.init_program, real("init"));

        let b = f.builder().into_backend().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.settings.init_program, Path::new(SELF_EXE));
    }
}
