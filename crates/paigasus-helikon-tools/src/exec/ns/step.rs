//! The names of the setup steps and the error that a failed step gives.

use std::fmt;
use std::io;

use serde::{Deserialize, Serialize};

/// A step of the namespace sandbox setup or of the in-sandbox probe checks.
///
/// The `Display` form is the snake_case name of the variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SandboxStep {
    /// The init process did not send a valid `Hello` frame.
    InitHello,
    /// Making the user namespace.
    UserNamespace,
    /// Writing the uid and gid maps.
    IdMap,
    /// Setting the host name.
    Hostname,
    /// Making the mount propagation private.
    MountPropagation,
    /// Binding the new root.
    RootBind,
    /// Making the new root read-only.
    RootReadOnly,
    /// Binding the workspace.
    WorkspaceBind,
    /// Binding a read-only file.
    FileBind,
    /// Mounting `/tmp`.
    Tmp,
    /// Making `/dev`.
    Dev,
    /// Mounting `/proc`.
    Proc,
    /// Calling `pivot_root`.
    PivotRoot,
    /// Detaching the old root.
    DetachOldRoot,
    /// Bringing the loopback interface up.
    Loopback,
    /// Making the relay listener.
    Listener,
    /// Closing the extra file descriptors.
    CloseFds,
    /// Dropping the capabilities.
    DropCaps,
    /// Setting `no_new_privs`.
    NoNewPrivs,
    /// Applying the Landlock rules.
    Landlock,
    /// Installing the seccomp filter.
    Seccomp,
    /// Passing the listener file descriptor to the worker.
    FdHandoff,
    /// Waiting for the `Go` byte.
    Go,
    /// The init process ended before it reported.
    InitExited,
    /// A frame on the control socket was not valid.
    Protocol,
    /// Check: only the loopback interface is up.
    CheckLoopbackOnly,
    /// Check: a public address is unreachable.
    CheckPublicUnreachable,
    /// Check: a connect to another local port is denied.
    CheckOtherPortDenied,
    /// Check: the outer path is hidden.
    CheckOuterPathHidden,
    /// Check: the root is read-only.
    CheckRootReadOnly,
    /// Check: Landlock denies a write to a device.
    CheckLandlockFs,
    /// Check: a new user namespace through `clone` is denied.
    CheckCloneNewuserDenied,
    /// Check: a new user namespace through `unshare` is denied.
    CheckUnshareDenied,
    /// Check: `clone3` gives `ENOSYS`.
    CheckClone3Enosys,
    /// Check: the relay returns the bytes that it gets.
    CheckRelayRoundTrip,
    /// Check: the shell starts and exits with 0.
    CheckExec,
}

impl SandboxStep {
    /// The snake_case name of the step.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::InitHello => "init_hello",
            Self::UserNamespace => "user_namespace",
            Self::IdMap => "id_map",
            Self::Hostname => "hostname",
            Self::MountPropagation => "mount_propagation",
            Self::RootBind => "root_bind",
            Self::RootReadOnly => "root_read_only",
            Self::WorkspaceBind => "workspace_bind",
            Self::FileBind => "file_bind",
            Self::Tmp => "tmp",
            Self::Dev => "dev",
            Self::Proc => "proc",
            Self::PivotRoot => "pivot_root",
            Self::DetachOldRoot => "detach_old_root",
            Self::Loopback => "loopback",
            Self::Listener => "listener",
            Self::CloseFds => "close_fds",
            Self::DropCaps => "drop_caps",
            Self::NoNewPrivs => "no_new_privs",
            Self::Landlock => "landlock",
            Self::Seccomp => "seccomp",
            Self::FdHandoff => "fd_handoff",
            Self::Go => "go",
            Self::InitExited => "init_exited",
            Self::Protocol => "protocol",
            Self::CheckLoopbackOnly => "check_loopback_only",
            Self::CheckPublicUnreachable => "check_public_unreachable",
            Self::CheckOtherPortDenied => "check_other_port_denied",
            Self::CheckOuterPathHidden => "check_outer_path_hidden",
            Self::CheckRootReadOnly => "check_root_read_only",
            Self::CheckLandlockFs => "check_landlock_fs",
            Self::CheckCloneNewuserDenied => "check_clone_newuser_denied",
            Self::CheckUnshareDenied => "check_unshare_denied",
            Self::CheckClone3Enosys => "check_clone3_enosys",
            Self::CheckRelayRoundTrip => "check_relay_round_trip",
            Self::CheckExec => "check_exec",
        }
    }
}

impl fmt::Display for SandboxStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The error that `run()` gives when the namespace setup fails.
///
/// `Display` shows only the step. The `detail` can hold host paths, so the
/// backend logs it and does not show it to the model.
#[derive(Debug, thiserror::Error)]
#[error("namespace sandbox setup failed at {step}")]
#[non_exhaustive]
pub struct NamespaceSetupError {
    /// The step that failed.
    pub step: SandboxStep,
    /// The OS error number, if the failure came from a system call.
    pub errno: Option<i32>,
    /// A description for the log. It can hold host paths.
    pub detail: String,
}

/// A step failure inside the init process, before it becomes a frame or an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StepError {
    pub(crate) step: SandboxStep,
    pub(crate) errno: Option<i32>,
    pub(crate) detail: String,
}

impl StepError {
    /// A failure without an OS error number.
    pub(crate) fn new(step: SandboxStep, detail: impl Into<String>) -> Self {
        Self {
            step,
            errno: None,
            detail: detail.into(),
        }
    }

    /// A failure that takes the error number from `io::Error::last_os_error()`.
    pub(crate) fn os(step: SandboxStep, detail: impl Into<String>) -> Self {
        Self {
            step,
            errno: io::Error::last_os_error().raw_os_error(),
            detail: detail.into(),
        }
    }
}

impl From<StepError> for NamespaceSetupError {
    fn from(e: StepError) -> Self {
        Self {
            step: e.step,
            errno: e.errno,
            detail: e.detail,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_display_is_snake_case() {
        assert_eq!(
            SandboxStep::MountPropagation.to_string(),
            "mount_propagation"
        );
        assert_eq!(
            SandboxStep::CheckClone3Enosys.to_string(),
            "check_clone3_enosys"
        );
    }

    #[test]
    fn step_display_matches_serde_name() {
        let all = [
            SandboxStep::InitHello,
            SandboxStep::UserNamespace,
            SandboxStep::IdMap,
            SandboxStep::Hostname,
            SandboxStep::MountPropagation,
            SandboxStep::RootBind,
            SandboxStep::RootReadOnly,
            SandboxStep::WorkspaceBind,
            SandboxStep::FileBind,
            SandboxStep::Tmp,
            SandboxStep::Dev,
            SandboxStep::Proc,
            SandboxStep::PivotRoot,
            SandboxStep::DetachOldRoot,
            SandboxStep::Loopback,
            SandboxStep::Listener,
            SandboxStep::CloseFds,
            SandboxStep::DropCaps,
            SandboxStep::NoNewPrivs,
            SandboxStep::Landlock,
            SandboxStep::Seccomp,
            SandboxStep::FdHandoff,
            SandboxStep::Go,
            SandboxStep::InitExited,
            SandboxStep::Protocol,
            SandboxStep::CheckLoopbackOnly,
            SandboxStep::CheckPublicUnreachable,
            SandboxStep::CheckOtherPortDenied,
            SandboxStep::CheckOuterPathHidden,
            SandboxStep::CheckRootReadOnly,
            SandboxStep::CheckLandlockFs,
            SandboxStep::CheckCloneNewuserDenied,
            SandboxStep::CheckUnshareDenied,
            SandboxStep::CheckClone3Enosys,
            SandboxStep::CheckRelayRoundTrip,
            SandboxStep::CheckExec,
        ];
        // The array has every variant: each index is the number of its variant, up to the last.
        assert_eq!(all.len(), SandboxStep::CheckExec as usize + 1);
        for (i, s) in all.into_iter().enumerate() {
            assert_eq!(s as usize, i, "{s}");
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(json, format!("\"{s}\""));
        }
    }

    #[test]
    fn setup_error_display_shows_only_step() {
        let e = NamespaceSetupError {
            step: SandboxStep::RootBind,
            errno: Some(13),
            detail: "/secret/path".into(),
        };
        let text = e.to_string();
        assert!(text.contains("root_bind"), "{text}");
        assert!(!text.contains("/secret/path"), "{text}");
        assert!(!text.contains("13"), "{text}");
    }
}
