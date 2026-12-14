//! Sandboxed filesystem and process tools for the Paigasus Helikon AI SDK.
//!
//! This crate provides agent [`Tool`](paigasus_helikon_core::Tool)s that
//! operate inside a `Sandbox` — a directory opened as an OS-confined
//! capability (`cap-std`), so `ReadTool`, `WriteTool`, and `EditTool`
//! cannot escape it via `..`, absolute paths, or symlinks.
//!
//! # Containment and `BashTool`
//!
//! `BashTool` runs commands through a pluggable [`ExecutionBackend`], so its
//! containment depends on the backend it is given. [`HostBackend`] (the default)
//! is a cwd-pinned shell and **NOT a security boundary** — the `cap-std`
//! containment that jails the filesystem tools does **not** extend to a spawned
//! child process, which can read and write anything this process can (absolute
//! paths, `..`, `~`, and the network). With no
//! [`PermissionPolicy`](paigasus_helikon_core::PermissionPolicy) installed the
//! control layer is permissive, so a host-backed `BashTool` runs **ungated** —
//! pair it with a `PermissionPolicy` or `DenyRule::tool("Bash")`. The
//! `OsSandboxBackend` (behind the `os-sandbox` feature) instead enforces
//! containment at the OS layer — on Linux via Landlock + seccomp (filesystem
//! reads/writes + syscalls + network), on macOS via Seatbelt (`sandbox-exec`;
//! write-only filesystem containment + an all-or-nothing network toggle). Each
//! backend reports what it enforces via [`ExecutionBackend::guarantees`], surfaced
//! in the tool's description.
//!
//! # Namespace mode (Linux)
//!
//! `OsSandboxBackend::namespaced` (feature `os-sandbox`, Linux on x86_64 and aarch64) runs each
//! command in its own user, mount, network, PID, IPC and UTS namespaces. The only way out of the
//! network namespace is a TCP listener on its loopback interface. The host relays each
//! connection to a stream that its `RelayConnector` opens, so the peer of the connector owns the
//! egress policy. This does not cover Unix sockets that have a path: a command can connect to a
//! host socket in the workspace or in the root file system, so the host must put none there.
//!
//! The host must have a synchronous `main` that calls `run_sandbox_init_if_requested` before any
//! thread starts. `probe_namespace_mode` starts a real sandbox and does a list of checks; its
//! documentation also lists what it does not check. The README of this crate has the kernel and
//! pod requirements and the known limits.

mod bash;
mod edit;
mod exec;
#[cfg(any(feature = "web", feature = "microvm"))]
mod net;
mod read;
mod sandbox;
mod write;

#[cfg(feature = "web")]
mod web;

pub use bash::{BashTool, BashToolBuilder};
pub use edit::EditTool;
#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use exec::{
    probe_namespace_mode, NamespaceBuilder, NamespaceProbeParams, NamespaceProbeReport,
    NamespaceSetupError, OsSandboxBackend, OsSandboxBackendBuilder, OsSandboxError, ProbeFailure,
    RelayConnector, SandboxStep,
};
#[cfg(feature = "os-sandbox")]
pub use exec::{run_sandbox_init_if_requested, SANDBOX_INIT_ARG};
pub use exec::{
    ExecOutput, ExecRequest, ExecutionBackend, HostBackend, HostBackendBuilder, Isolation,
    ResourceLimits, SandboxGuarantees, DEFAULT_ENV_ALLOWLIST,
};
/// forkd microVM backend types.
#[cfg(feature = "microvm")]
pub use exec::{ForkdBackend, ForkdBackendBuilder, ForkdError, ReconcileReport};
#[cfg(all(feature = "os-sandbox", target_os = "macos"))]
pub use exec::{OsSandboxBackend, OsSandboxBackendBuilder, OsSandboxError};
pub use read::ReadTool;
pub use sandbox::{Sandbox, SandboxError};
pub use write::WriteTool;

/// Egress-policy-enforcing forward proxy for microVM deployments.
#[cfg(feature = "microvm")]
pub use net::EgressProxy;
/// Shared egress policy and SSRF-guarded networking primitives.
#[cfg(any(feature = "web", feature = "microvm"))]
pub use net::{ip_blocked, EgressPolicy, GuardedResolver};

#[cfg(feature = "web")]
pub use web::{
    BraveBackend, SearchBackend, SearchResult, TavilyBackend, WebFetchTool, WebFetchToolBuilder,
    WebSearchTool, WebSearchToolBuilder,
};
