# paigasus-helikon-tools

Sandboxed filesystem and process tools for the [Paigasus Helikon](https://github.com/SMK1085/paigasus-helikon) AI SDK — a Rust SDK for building AI agents. Provides `ReadTool`, `WriteTool`, `EditTool`, and `BashTool`, plus `WebFetchTool` / `WebSearchTool` behind the `web` feature, OS-enforced Bash containment behind the `os-sandbox` feature (Linux: Landlock + seccomp; macOS: Seatbelt), and microVM Bash containment via the forkd Firecracker controller behind the `microvm` feature (portable REST client; experimental — SMA-416/SMA-437).

The filesystem tools operate inside a `Sandbox` — a directory opened as an OS-confined capability (`cap-std`), so they cannot escape it via `..`, absolute paths, or symlinks.

`BashTool` delegates execution to a pluggable `ExecutionBackend`. Use `HostBackend` (default, all platforms) for a cwd-pinned shell with env scrubbing and resource limits, `OsSandboxBackend` (feature `os-sandbox`) for OS-kernel-enforced containment — Linux via Landlock (filesystem) + seccomp-bpf (syscalls and network) with read+write restriction; macOS via Seatbelt (`sandbox-exec`) with **write-only** containment (reads unrestricted) and an all-or-nothing network toggle; on Linux, also a [namespace mode](#namespace-mode-linux-os-sandbox-feature) whose only IP network path is a relay to your proxy — or `ForkdBackend` (feature `microvm`, experimental) for microVM-level containment via the forkd Firecracker controller with optional domain-filtered egress enforcement via `EgressProxy` (SMA-437).

## Namespace mode (Linux, `os-sandbox` feature)

`OsSandboxBackend::namespaced(workspace, rootfs_dir)` runs each command in its own user, mount, network, PID, IPC and UTS namespaces. Use it when a command must reach the network only through a proxy that your host controls. It is available on Linux x86_64 and aarch64.

- **File system:** the command sees `rootfs_dir` read-only as `/`, and the workspace read-write at `/workspace`. `/tmp` is new and empty for each command. `/dev` has only the devices `null`, `zero`, `random`, `urandom` and `tty`, and the symlinks `fd`, `stdin`, `stdout` and `stderr`.
- **Network:** the network namespace has only the interface `lo` up. The only way out of it is a TCP listener in the sandbox, by default on `127.0.0.1:3128` (`listener_port` changes the port). Your host relays each connection to a Unix stream that your `RelayConnector` opens. There is no DNS and no UDP out of the sandbox. This does not cover Unix sockets that have a path. A command can connect to a host socket in the workspace or in `rootfs_dir`, so put none there.
- **System calls:** a seccomp allow-list, no capabilities, and Landlock rules in addition to the mounts.
- **Environment:** the command gets only the `fixed_env` variables. Set a `PATH` with paths in the sandbox.
- **User:** the command has the uid and gid 1000 in the sandbox. Outside, its files have the uid and gid of your process.

`guarantees().network` is `Isolation::Proxied`. In this mode, the backend enforces the L3/L4 default-deny with the private network namespace. For `ForkdBackend`, the same value is an attestation of the operator. In both, the domain policy belongs to the proxy. In namespace mode, the proxy is the peer of your connector. This crate forwards the bytes and does not inspect them.

The backend reports `Proxied` also when the proxy filters nothing. The proxy connects from your pod. So it must refuse loopback, private and cloud metadata addresses. The example below needs a proxy that accepts HTTP `CONNECT` on a Unix socket. The `EgressProxy` of this crate (feature `microvm`) accepts connections only on a `TcpListener`.

### The host `main` must be synchronous

The backend starts your own executable again to set up each sandbox. So call `run_sandbox_init_if_requested()` first in `main`, before a thread starts. `#[tokio::main]` starts threads before the body of `main`, so do not use it. If a thread starts too early, each command fails at the step `user_namespace`.

If the call is missing, the backend starts a second copy of your host **outside the sandbox**, with the rights of your host. That copy runs your `main` as usual. The command does not run, and the run fails at the step `init_hello`. The copy cannot start a sandbox itself: its runs and probes fail before they start a process, so there is no chain of copies.

A program that you set with `init_program` must make the same call first in its `main`.

```rust
use std::sync::Arc;

use paigasus_helikon_tools::{
    probe_namespace_mode, run_sandbox_init_if_requested, BashTool, Isolation,
    NamespaceProbeParams, OsSandboxBackend, Sandbox,
};
use tokio::net::UnixStream;

const ROOTFS: &str = "/opt/sandbox-rootfs";

fn main() -> anyhow::Result<()> {
    // First, before a thread starts. In the init process, this call does not return.
    run_sandbox_init_if_requested();
    let rt = tokio::runtime::Runtime::new()?; // has I/O and time
    rt.block_on(real_main())
}

async fn real_main() -> anyhow::Result<()> {
    // One time at the start of the host.
    let report = probe_namespace_mode(NamespaceProbeParams::new(ROOTFS)).await;
    report.outcome?;

    let backend = OsSandboxBackend::namespaced(Sandbox::open("./workspace")?, ROOTFS)
        // Opens the host side of each connection to 127.0.0.1:3128 in the sandbox.
        .connector(Arc::new(|| UnixStream::connect("/run/egress/proxy.sock")))
        .bind_ro_file("/run/egress/ca.pem", "/etc/egress-ca.pem")
        .fixed_env([
            ("PATH", "/usr/bin:/bin"),
            ("HTTPS_PROXY", "http://127.0.0.1:3128"),
            ("SSL_CERT_FILE", "/etc/egress-ca.pem"),
        ])
        .build()?;
    assert_eq!(backend.guarantees().network, Isolation::Proxied);

    let tool = BashTool::<()>::new(backend);
    // Give `tool` to the agent.
    Ok(())
}
```

The file `/etc/egress-ca.pem` must already exist in the root file system, for example as an empty file. `SSL_CERT_FILE` is for tools that use OpenSSL. Other tools can need another variable.

The tokio runtime must have I/O and time enabled. `Runtime::new()` enables both. With a `runtime::Builder`, call `enable_all()`. Without them, a run or a probe panics.

### Kernel and pod requirements

The minimum kernel is Linux 5.13. The worker is the process that calls `run()`.

| Requirement | If it is missing |
| --- | --- |
| Unprivileged user namespaces | Each command fails at the step `user_namespace`. |
| `user.max_user_namespaces` above 0 (some distributions set 0, for example Bottlerocket) | Each command fails at the step `user_namespace`. |
| `kernel.apparmor_restrict_unprivileged_userns=0`, or an AppArmor profile that permits user namespaces (Ubuntu 23.10 and later) | Each command fails. The first failed step can be `id_map` or `hostname`. |
| A container seccomp and AppArmor profile that permits the setup calls, for example `unshare`, `mount`, `mount_setattr`, `umount2`, `pivot_root` and `sethostname` | Each command fails at the first call that the profile refuses. |
| `/proc`, and the five device nodes above in `/dev`, in the worker's own file system | `build()` or each command fails. |
| A worker uid that is not 0 | `build()` and the probe refuse uid 0. |
| Landlock ABI 1 | `build()` gives `OsSandboxError::Unsupported`. |
| Landlock ABI 4 | Commands run without the TCP port rule. The probe reports `tcp_port_rule = false`. |
| Linux 5.14 | The limit `max_processes` also counts the other processes of the worker's uid. The probe reports `nproc_scoped = false`. See also "The process limit of the worker also applies" below. |
| A worker `/proc` that the container runtime does not mask | Commands run without `/proc`. The probe reports `proc_available = false`. If `rootfs_dir` has a mount at `proc`, each command fails at the step `proc`. |

Only the last three rows let a command run. For each other row, the command does not run, and `build()` or `run()` returns an error. The error text for the model has only the name of the step. The details go to the log, at the level `warn` with the target `paigasus::tools::exec`.

### Rules for the root file system, the workspace and the variables

`build()` checks these rules and gives `OsSandboxError::Config` when one is broken:

- `rootfs_dir` is an absolute path to a directory.
- `rootfs_dir` has the directories `workspace`, `tmp`, `dev` and `proc`. It also has a regular file for the destination of each `bind_ro_file`. No part of these paths is a symlink.
- `rootfs_dir` is not `/`. It does not contain the workspace, a `bind_ro_file` source or the init program.
- The init program, `rootfs_dir` and each `bind_ro_file` source are not in the workspace. A command could change them, and the next run would then use the changed file. The init program is your own executable, unless you set `init_program`.
- A `bind_ro_file` destination does not contain `..`.
- A `bind_ro_file` destination is not in `/workspace`, `/tmp`, `/dev` or `/proc`, because a later mount hides it.
- A `fixed_env` name is not empty and does not contain `=`. No name and no value contains a NUL byte.

`build()` cannot check these points, so you must:

- Put no socket and no run data under `rootfs_dir`. A command can read all files there that the worker's uid or one of its groups can read. It can also connect to a Unix socket there.
- Do not make the init program, `rootfs_dir`, a file in it, or a `bind_ro_file` source available in the workspace by a hard link or by a second bind mount. The path checks do not find these. A command could then change the file for later runs. The next run would start a changed init program outside the sandbox. If possible, make these files not writable for the worker's uid.
- Mount nothing at `proc` in `rootfs_dir`, for example no `proc` of the host. If the kernel refuses a new `/proc` for the sandbox, a command would see that mount. Each command then fails at the step `proc`. This check covers only `proc`. A command can always see a mount at another path in `rootfs_dir`.
- Mount nothing below the workspace directory. With such a mount, each command fails at the step `workspace_bind`.

### The probe

`probe_namespace_mode` starts a real sandbox and does a list of checks from the inside. Call it one time when your host starts, and run no commands when `outcome` is an error. It needs no connector. It has a time limit of 30 s.

It checks these points:

- Only `lo` is up, and no other interface has an IPv4 address. The check looks at the interface numbers 1 to 64, and the kernel starts at 1 in each new network namespace. It does not look for IPv6 addresses.
- A public address has no route.
- Landlock refuses a TCP connect to a port next to the relay port (ABI 4 or later).
- A host file next to the workspace is not visible.
- No file can be made in `/`.
- Landlock refuses a write to a device that has no rule.
- `clone` and `unshare` cannot make a user namespace, and `clone3` gives `ENOSYS`.
- Bytes go through the relay and come back.
- `/bin/sh` of the root file system runs.

**A probe that passes does not prove each restriction.** For all other parts, the probe sees only an error that a setup step reports. It does not check the result from the inside. The most important ones are:

- the drop of the capabilities, `no_new_privs` and the dumpable flag
- the PID, IPC and UTS namespaces
- the limits for processes and for `/tmp`
- the seccomp rules for `socket` and `ioctl`
- mounts below `rootfs_dir`: the setup makes them read-only too, but the probe tries only `/` and, if it is a directory, `/helper/rw`, which is a path of the test image of this crate

The probe also does not use the settings of your backend, for example `bind_ro_file`, `fixed_env`, the limits and the connector. It has its own workspace and the default values. Only `rootfs_dir`, the init program and the listener port come from its parameters.

The probe makes a scratch directory `helikon-probe-*` in the system directory for temporary files, and deletes it at the end. If the worker crashes during a probe, the directory stays there.

### Known limits

- **No cgroup.** `max_processes` limits only the number of processes and threads of a command. Two processes of the sandbox itself and the shell share this limit, so the command can start its first child process only with a value of 4 or more. `max_open_files` limits the open files of a command (see "Kernel limits for each uid" below). Memory and CPU time count against your pod. This includes the files in `/tmp`, so N commands at one time can use N times `tmp_size_bytes`. Set the limits of the pod for this.
- **The process limit of the worker also applies.** On Linux 5.16 and later, and on older kernels with the backport, the soft `RLIMIT_NPROC` of the worker is a second limit. For each new process, the kernel compares it with the number of all processes and threads of the worker's uid. This includes other sandboxes, and other containers in the same user namespace. So a command can fail to start a process (`EAGAIN`) when it has fewer than `max_processes`, also with `nproc_scoped = true`. If the soft limit of the worker is `unlimited`, only `max_processes` applies. `ulimit -Su` in `bash` shows the limit.
- **No default `ResourceLimits`, and no limit on the size of the workspace.** Without `rlimits`, the command has the limits of the worker. A command can fill the file system that holds the workspace. Set `rlimits`, and use a volume with a size limit.
- **Often no `/proc`.** Container runtimes usually mask parts of `/proc`, and the kernel then refuses a new one. Tools that read `/proc` fail. `/dev/fd`, `/dev/stdin`, `/dev/stdout` and `/dev/stderr` are then symlinks to paths that do not exist.
- **Landlock ABI below 4.** There is no TCP port rule. The network namespace still has no route out. But a command can connect to another listener that a process opened in the same sandbox.
- **No new Unix sockets or FIFOs** in `/workspace` or `/tmp`. Tools that need a socket file fail, for example `ssh-agent` and `tmux`. Device nodes are not possible either, with one exception: some kernels (after Linux 7.0, or with the backport) permit a character device with the number 0:0. It has no driver, so an open fails at once.
- **Host sockets in the workspace.** A command can connect to a Unix socket that a host process made in the workspace. Put no host socket there.
- **Data that a command sends just before it ends.** When the command ends, the backend stops the relay and closes all its connections. Bytes that the relay did not forward yet are lost, also when the exit code is 0. A command must wait for the answer of its peer before it ends. HTTP clients do that. A background job also ends with the command.
- **Device `ioctl` from Landlock ABI 5.** An `ioctl` on a device that the command opens itself, for example `/dev/null`, gives `EACCES`. Some tools expect `ENOTTY`.
- **`ResourceLimits` above the hard limit of the worker.** The command cannot start, and the run gives exit code 127. `max_processes` is different: the command gets the lower value of `max_processes` and the hard `RLIMIT_NPROC` of the worker.
- **The end of a run after a timeout.**
  - After a timeout, the worker closes the lifeline. Stage 1 kills PID 1 and reaps it.
  - The kernel frees PID 1 only after all other processes of the sandbox are gone. So `run()` returns after the last process.
  - In the normal case, a delete of the workspace after the run is safe.
  - Stage 1 can fail to end within 2 seconds. Then the worker writes a `warn` ("the sandbox did not end within the stop limit; processes of the sandbox may still run") and kills the process group.
  - A deadline during the setup, before the command starts, uses only the group kill. No command of the user ran at that time.
  - In the other cases, try the delete again. These are the 2 second fallback, a dropped run future, and a process in uninterruptible sleep.
  - When you drop the run future, only a group `SIGKILL` runs. The kernel kills the last processes a short time later.
  - When the worker dies, stage 1 waits until the last process of the sandbox is gone.
- **Kernel limits for each uid, and `max_open_files`.**
  - The command has the kernel uid of the worker. The kernel counts some resources for each uid and not for each sandbox.
  - A command could fill the file descriptors in flight on Unix sockets. Other sandboxes with the same uid then fail at the step `fd_handoff`.
  - `NamespaceBuilder::max_open_files(n)` gives each command a soft and a hard `RLIMIT_NOFILE` of `n`. The default is 1024 and the minimum is 16. A lower hard limit of the worker wins.
  - The init raises its own soft limit to its hard limit before `fd_handoff`. So the protection needs a hard limit of the worker well above `max_open_files`. For the default, use 65536 or more.
  - The count of fds in flight of an ended command can stay up for a short time, because the kernel frees socket cycles later.
  - These resources are not covered:
    - inotify instances
    - pipe pages
    - epoll watches
    - POSIX message queue bytes
    - other host code that sends fds
    - commands that use `SCM_RIGHTS` themselves
    - commands of other backends (Landlock-only mode, `HostBackend`) with the same uid. Run those under another uid.
  - **Upgrade note:** before this release, a command had the `RLIMIT_NOFILE` of the worker. Now each command has at most 1024 open files by default. Use `NamespaceBuilder::max_open_files` to raise it.
- **Host paths in `/proc`.** If the sandbox has `/proc`, `/proc/self/mountinfo` shows the host paths of the workspace, of `rootfs_dir` and of the `bind_ro_file` sources. Put no secret and no tenant name in these paths.
- **A custom init program that removes its argument.** A host without the entry call gets an error and does not start copies of itself without end. This guard looks for `SANDBOX_INIT_ARG` in the first argument. An `init_program` that does not pass the argument on, for example a wrapper script, defeats the guard.
- **Log volume.** All warnings of the relay share one limiter for each backend: a burst of 10, then 1 for each minute. Each written warning has a field `suppressed` with the number of warnings that the limiter held back before it. When a relay ends, one summary `warn` gives the number of warnings that are still suppressed. A count that arrives in a short window at the very end of a relay can be lost, so the summary is a good estimate and not an exact count. A command can still make the log of the worker grow at the rate of the limiter. The summary does not go through the limiter, so each run that ends with suppressed warnings adds one more line.

## microVM egress enforcement (`microvm` feature, SMA-437)

`ForkdBackend` can report `Isolation::Proxied` on the network axis when the layered
egress enforcement is deployed: a per-VM netns default-deny (iptables) that routes
all guest HTTP/S through `EgressProxy`, which enforces an `EgressPolicy` (domain
allow/deny list + SSRF block on resolved IPs).

```rust
use paigasus_helikon_tools::{EgressPolicy, EgressProxy, ForkdBackend, Isolation};
use tokio::net::TcpListener;

// Run the proxy (standalone, or as part of the Docker harness).
let listener = TcpListener::bind("0.0.0.0:8443").await?;
let policy = EgressPolicy::deny_all().allow_domains(["example.com"]);
tokio::spawn(EgressProxy::new(policy.clone()).serve(listener));

// Build the backend — attest the proxy is deployed + probe it for reachability.
let backend = ForkdBackend::builder("https://controller:8889")
    .bearer_token(token)
    .snapshot("helikon")
    .egress_policy(policy)
    .enforce_egress("0.0.0.0:8443")   // fails closed if unreachable
    .build()?;

assert_eq!(backend.guarantees().network, Isolation::Proxied);
```

The `microvm` feature enables `reqwest` and `tokio/net` + `tokio/io-util`
(needed for the async tunnel copy). For the full deployment checklist (Docker harness,
GCP launch, guest-image build, live validation tests) see
`docs/runbooks/forkd-live-validation.md` in the repository.

### microVM GC / reconciliation (SMA-447)

A forked microVM leaks if the controller commits it but the client never learns its
id (a decode error, or a client-side timeout firing *after* the fork commits). To
reap such orphans, build the **concrete** backend with `build_backend()`, then call
`reconcile()` from your own scheduler / shutdown hook:

```rust
use std::sync::Arc;
use paigasus_helikon_tools::{ExecutionBackend, ForkdBackend};

let backend: Arc<ForkdBackend> = Arc::new(
    ForkdBackend::builder("https://controller:8889")
        .bearer_token(token)
        .snapshot("agent-base")
        .reap_age(std::time::Duration::from_secs(600)) // > your longest run + clock skew
        .build_backend()?,
);
let shared: Arc<dyn ExecutionBackend> = backend.clone(); // hand to BashTool

// later, periodically:
let report = backend.reconcile().await?;
// report.scanned / reaped / failed / skipped_unageable
```

`reconcile()` lists `GET /v1/sandboxes`, reaps sandboxes of this backend's
`snapshot` tag strictly older than `reap_age` (default 300s), and is best-effort —
only a failed LIST is an error. **Invariant:** set `reap_age` above your longest
expected run plus any clock skew, or a long legitimate run could be reaped.

> **`HostBackend` is NOT a security boundary.** A command it runs can read and write anything this process can. Pair it with a `PermissionPolicy` (or a `DenyRule::tool("Bash")`) for approval-level control, or use `OsSandboxBackend` for OS-enforced containment.

## Install

```bash
cargo add paigasus-helikon-tools
# with the web tools (WebFetch / WebSearch):
cargo add paigasus-helikon-tools --features web
# with OS-enforced Bash containment (Linux: Landlock + seccomp; macOS: Seatbelt):
cargo add paigasus-helikon-tools --features os-sandbox
# with microVM Bash containment + egress enforcement via forkd/Firecracker (experimental — SMA-437):
cargo add paigasus-helikon-tools --features microvm
```

Most users enable the `tools` feature on the [`paigasus-helikon`](https://crates.io/crates/paigasus-helikon) facade instead (and `tools-web` for the web tools), which re-exports this crate as `paigasus_helikon::tools`.

## Example

```rust
use paigasus_helikon_core::LlmAgent;
use paigasus_helikon_tools::{BashTool, EditTool, HostBackend, ReadTool, Sandbox, WriteTool};

// A directory opened as an OS-confined capability.
let sandbox = Sandbox::open("./workspace")?;

// `model` is any `Model` impl (e.g. from a provider crate).
let agent = LlmAgent::builder::<()>()
    .name("file-agent")
    .model(model)
    .tool(ReadTool::<()>::new(sandbox.clone()))
    .tool(WriteTool::<()>::new(sandbox.clone()))
    .tool(EditTool::<()>::new(sandbox.clone()))
    .tool(BashTool::<()>::new(HostBackend::builder(sandbox).build()))
    .build();
```

Runnable examples live in [`examples/`](https://github.com/SMK1085/paigasus-helikon/tree/main/crates/paigasus-helikon-tools/examples): `explore_sandbox` (FS + Bash, gated by a `PermissionPolicy`), `web_research` (the `web` tools), and `os_sandbox_demo` (OS-sandbox containment demo, Linux + macOS, requires `--features os-sandbox`).

## Safety

`BashTool`'s `deny_commands` and `allow_commands` lists are **operator-aware**: a deny rule blocks a program that appears in any sub-command of a compound or pipelined command string (`&&`, `||`, `;`, `|`, `sudo`, `bash -c`, etc.), and an allow list requires every sub-command's program to be listed. A deny entry also matches a wrapper such as `sudo`. An allow entry `rm` also permits `sudo rm x`. An allow entry `sudo` has no effect.

An allow list also refuses a line that it cannot check. Examples are a command substitution, a here-document, `eval`, an `env` wrapper, a variable assignment such as `FOO=1 make`, `xargs`, `git -c …`, an output redirect into `.git`, `sudo -s` and `unset`. On Windows, it also refuses each line with a quote or a `\`, because `cmd.exe` reads a line in another way. It can refuse a line that runs no other command. The deny list does not refuse a line for this reason. Entries match the exact name, so `sudo` does not match `/usr/bin/sudo`.

The lists are not a sandbox. An allow list does not check other redirect targets, so an entry `echo` permits `echo x > Makefile`. Treat an entry `git` as an entry for any program. Use a sandbox backend as the real boundary.

Separately, the default guard of the agent loop asks before `sudo`, `doas`, `su`, `pkexec` and `run0`.

When `BashTool` runs inside the agent loop, tool output is automatically scrubbed of secret-shaped strings (env vars whose names end in `_API_KEY`, `_TOKEN`, `_SECRET`, etc., plus any values registered with `RunContext::with_extra_secrets`) before the output re-enters the model context. See [Permissions, Guardrails & Hooks](https://smk1085.github.io/paigasus-helikon/concepts/permissions-guardrails-hooks.html) for the full rules and opt-out knobs.

## Links

- [API reference (docs.rs)](https://docs.rs/paigasus-helikon-tools)
- [Guide & concepts](https://smk1085.github.io/paigasus-helikon/) — see [tools](https://smk1085.github.io/paigasus-helikon/concepts/tools.html) and [permissions, guardrails & hooks](https://smk1085.github.io/paigasus-helikon/concepts/permissions-guardrails-hooks.html)
- [Source & issues](https://github.com/SMK1085/paigasus-helikon)

## License

Licensed under either of [Apache-2.0](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-APACHE) or [MIT](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-MIT), at your option.
