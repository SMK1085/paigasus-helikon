# Tools

A *tool* is a function the model can call mid-run. Tools come in two layers:

1. **Your own tools** — defined against the `Tool` trait, usually via the `#[tool]`
   attribute macro, and registered with the `tools!` macro.
2. **Ready-made sandboxed tools** — filesystem and shell tools shipped in
   `paigasus-helikon-tools` (feature `tools`), plus network tools behind `tools-web`. The facade features `tools-os-sandbox` and `tools-microvm` add the OS-sandbox and microVM containment backends.

For a runnable end-to-end agent, see the [quickstart](../getting-started/quickstart.md).

## The `Tool` trait

`Tool<Ctx>` (in `paigasus_helikon::core`) is object-safe so applications can hold a
heterogeneous registry as `Vec<Arc<dyn Tool<Ctx>>>`. A tool reports its name,
description, and argument schema to the model, and runs in `invoke`:

```rust,ignore
#[async_trait]
pub trait Tool<Ctx>: Send + Sync
where
    Ctx: Send + Sync + 'static,
{
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn schema(&self) -> &serde_json::Value;
    fn output_schema(&self) -> Option<&serde_json::Value> { None }
    fn effect(&self) -> ToolEffect { ToolEffect::SideEffect }
    fn provider_types(&self) -> &[ProviderToolType] { &[] }

    async fn invoke(
        &self,
        ctx: &ToolContext<Ctx>,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError>;
}
```

`effect` returns a `ToolEffect` (`ReadOnly`, `Write`, or the default `SideEffect`).
It drives `PermissionMode` decisions: `Plan` allows only `ReadOnly`, and
`AcceptEdits` auto-approves `Write`. An undeclared tool is treated as
side-effecting, so `Plan` mode blocks it. A successful call returns a `ToolOutput`
whose `content` is the raw JSON the tool produced.

You can implement `Tool` by hand, but for an `async fn` the `#[tool]` macro is the
ergonomic path.

## Defining a tool with `#[tool]`

`#[tool]` (re-exported as `paigasus_helikon::tool` under the `macros` feature) turns
an `async fn` into a value implementing `Tool<Ctx>`. The argument struct derives
`serde::Deserialize` + `schemars::JsonSchema`; the return struct derives
`serde::Serialize` + `schemars::JsonSchema`. The function's `///` doc comment
becomes the tool description shown to the model, and the function name becomes the
tool name.

```rust,ignore
use paigasus_helikon::core::{ToolContext, ToolError};
use paigasus_helikon::{tool, tools};

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct LookupSpendingArgs {
    /// Spending category, e.g. "Dining".
    category: String,
    /// Month in YYYY-MM form.
    month: String,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
struct LookupSpendingOut {
    /// Total spent in the category this month, in dollars.
    total: f64,
    /// Number of transactions.
    count: u32,
}

/// Look up the user's total spending and transaction count for a category in a month.
#[tool]
async fn lookup_spending(
    _ctx: &ToolContext<()>,
    args: LookupSpendingArgs,
) -> Result<LookupSpendingOut, ToolError> {
    let out = match args.category.to_lowercase().as_str() {
        "dining" => LookupSpendingOut { total: 312.40, count: 18 },
        "groceries" => LookupSpendingOut { total: 540.10, count: 9 },
        _ => LookupSpendingOut { total: 0.0, count: 0 },
    };
    Ok(out)
}
```

The full example lives at
`crates/paigasus-helikon/examples/budget_assistant_openai.rs`.

### `ToolContext<Ctx>`

The first parameter is `&ToolContext<Ctx>` — a narrower view of the run's
`RunContext`. `Ctx` is your application context type (`()` when you need none).
`ToolContext` deliberately excludes the session handle so tools cannot bypass the
runner's persistence. It exposes:

- `user_ctx() -> &Arc<Ctx>` — your application context.
- `state() -> &SessionState` — run-scoped state shared across sub-agents.
- `actions() -> &ActionsHandle` — e.g. `ctx.actions().escalate()` to stop an
  enclosing `LoopAgent`.
- `permission_mode() -> PermissionMode` — a tool may branch on this.
- `tracer()`, `cancel()`, `agent_depth()`, `max_agent_depth()`.

### `ToolError`

`invoke` returns `Result<_, ToolError>`. The variants:

- `InvalidArgs { schema_errors }` — arguments did not match the schema. This is the
  one recoverable variant: the runner may feed the errors back to the model once.
- `Denied { reason }` — the tool refused (a safety-boundary violation, e.g. a path
  outside the sandbox, or an unsatisfiable precondition). Not recoverable.
- `Other(anyhow::Error)` — escape hatch for arbitrary failures (`#[from]`, so `?` on
  an `anyhow::Error` works).

## Provider tool types

Some providers define their own tool types. The Anthropic memory tool is one example. The provider expects a typed entry that has a type and a name. The entry has no description and no schema. A tool declares such a type with `Tool::provider_types`.

```rust,ignore
use paigasus_helikon::core::ProviderToolType;
use paigasus_helikon::anthropic::PROVIDER_ID;

fn provider_types(&self) -> &[ProviderToolType] {
    &self.types // for example one entry: ProviderToolType::new(PROVIDER_ID, "memory_20250818")
}
```

`ProviderToolType::new(provider, type_name)` names the provider and the type. Call `with_params` to add extra fields for the typed entry.

A tool can declare at most one entry for each provider. The default is an empty slice, so an existing tool does not change.

A tool wrapper must forward `provider_types` from the tool that it wraps. If the wrapper does not forward it, the typed entry is lost and the provider gets the generic schema.

Anthropic uses this declaration. Bedrock also uses it, for Claude models and `memory_*` types. Both send `{"type": "memory_20250818", "name": "memory"}` for the memory tool. OpenAI, Gemini and LiteLLM send the generic schema. See [Model Providers](./model-providers.md).

## Registering tools with `tools!`

`tools!` (re-exported as `paigasus_helikon::tools` under the `macros` feature) boxes
a comma-separated list of tool values into `Vec<Arc<dyn Tool<Ctx>>>`. Pass the bare
tool values — do **not** pre-wrap with `Arc`. Every tool in one invocation must
implement `Tool<Ctx>` for the *same* `Ctx`.

```rust
let agent = LlmAgent::builder::<()>()
    .name("budget-assistant")
    .model(model)
    .instructions("You are a budgeting assistant. Use the tools …")
    .tools(tools![lookup_spending, budget_status])
    .build();
```

The builder also has a singular `.tool(t)` for registering one tool at a time.

> The `tools` name is overloaded: with the `macros` feature `paigasus_helikon::tools`
> is the `tools!` macro; with the `tools` feature it is the sandboxed-tools crate
> module. They live in different namespaces, so Rust resolves each correctly.

## The ready-made sandboxed toolset (`tools` feature)

`paigasus-helikon-tools` (facade feature `tools`) ships filesystem and shell tools
that an agent can use to inspect and modify a project. The four exported tool types
report these names to the model: `ReadTool` (`"Read"`), `WriteTool` (`"Write"`),
`EditTool` (`"Edit"`), and `BashTool` (`"Bash"`).

```rust,ignore
use paigasus_helikon_tools::{BashTool, EditTool, HostBackend, ReadTool, Sandbox, WriteTool};

let sandbox = Sandbox::open(".")?;

let agent = LlmAgent::builder::<()>()
    .name("sandbox-explorer")
    .model(model)
    .instructions("You can inspect the sandbox with Read/Write/Edit/Bash. …")
    .tool(ReadTool::<()>::new(sandbox.clone()))
    .tool(WriteTool::<()>::new(sandbox.clone()))
    .tool(EditTool::<()>::new(sandbox.clone()))
    .tool(BashTool::<()>::new(HostBackend::builder(sandbox).build()))
    .build();
```

`ReadTool`, `WriteTool`, and `EditTool` take a `Sandbox` via `::new(sandbox)`.
`BashTool` takes an `Arc<dyn ExecutionBackend>` — use `HostBackend::builder(sandbox).build()`
for the default unconfined backend, `OsSandboxBackend::builder(sandbox).build()`
(Linux + macOS, feature `os-sandbox`) for OS-enforced containment,
`OsSandboxBackend::namespaced(sandbox, rootfs_dir)` (Linux, same feature) for the
[namespace mode](#namespace-mode-linux-feature-os-sandbox), or
`ForkdBackend::builder(controller_url).bearer_token(token).snapshot(tag).build()?`
(Linux KVM, feature `microvm`, experimental) for microVM-level isolation — unlike the
other backends it takes a forkd controller URL, not a `Sandbox`; add
`.egress_policy(…).enforce_egress(proxy_endpoint)` to reach `Isolation::Proxied` on the
network axis via `EgressProxy` (see the runbook). `BashToolBuilder` exposes
`allow_commands` and `deny_commands` for command-level filtering. The full example is
`crates/paigasus-helikon-tools/examples/explore_sandbox.rs`.

### Confinement model

A `Sandbox` is a directory opened as an OS-confined capability via `cap-std`
(`Sandbox::open(root)`). `ReadTool` (`ReadOnly`), `WriteTool` (`Write`), and
`EditTool` (`Write`) operate strictly inside it — they cannot escape via `..`,
absolute paths, or symlinks; an attempt yields `ToolError::Denied`.

`BashTool` is different: its containment depends on the `ExecutionBackend` it is
given (see [Containment vs approval](#containment-vs-approval) below). With the
default `HostBackend` it is a **cwd-pinned shell, not a security sandbox** — the
`cap-std` containment does not extend to a spawned child process, so a command can
read and write anything this process can (absolute paths, `..`, `~`, and the
network). Its effect is `SideEffect`, and in `PermissionMode::Default` with no
`PermissionPolicy` installed it runs ungated: gate it with a `PermissionPolicy` or a
`DenyRule::tool("Bash")` (as `explore_sandbox.rs` demonstrates), or use
`OsSandboxBackend` for OS-enforced containment, or `ForkdBackend` (feature
`microvm`, experimental) for microVM-level isolation with optional `Isolation::Proxied`
network enforcement via `EgressProxy`.

## Containment vs approval

`BashTool` separates three independent axes that are often conflated:

- **Containment** — what OS-kernel mechanisms prevent the spawned process from
  accessing resources it was not granted. Enforced by the `ExecutionBackend`.
- **Approval** — whether a human or a `PermissionPolicy` must authorise the call
  before it runs. Enforced by the runner's permission pipeline.
- **Resource-capping** — CPU time, file-size, and address-space limits applied via
  `setrlimit` so a runaway command does not exhaust the host.

These are orthogonal: you can grant full filesystem access (no containment) while
requiring human approval (strict approval), or jail a command to a tmpdir
(containment) and run it without asking (no approval required). Choose each axis
independently.

### Execution backends

`BashTool` delegates execution to a value implementing `ExecutionBackend`. Swap the
backend to change the containment tier without touching any other part of your agent.

#### `ForkdBackend` (Linux KVM; feature `microvm`) — microVM containment, experimental

The strongest containment tier on the filesystem and syscall axes: each command runs
inside a KVM-isolated Firecracker microVM orchestrated by the forkd daemon. The
`ForkdBackend` itself is a portable REST client (no Linux-kernel dependency in the
client crate); the daemon side requires Linux + `/dev/kvm`. Platform availability is
checked at runtime when controller requests are made (for example on `run()`), not
at compile time.

> **Experimental.** The fork → exec → destroy REST flow is implemented and
> mock-tested (SMA-416). Network egress enforcement via `EgressProxy` is now
> implemented (SMA-437) but requires a live deployment — see
> `docs/runbooks/forkd-live-validation.md` in the repository.
> **Do not enable `microvm` in production without completing the deployment
> checklist in the runbook.**

**Network containment — layered model (SMA-437).** The `microvm` network guarantee
now has two states depending on whether the layered egress enforcement is deployed:

- **`Isolation::None` (default)** — no network enforcement is in place. The microVM
  can reach any host the host network allows. This is the state when
  `ForkdBackend::builder(…).build()` is called *without* `.enforce_egress(…)`.
- **`Isolation::Proxied` (enforced)** — all HTTP/S egress is domain-filtered at the
  [`EgressProxy`](https://docs.rs/paigasus-helikon-tools/latest/paigasus_helikon_tools/struct.EgressProxy.html)
  (application layer). Meaningful **only in the layered deployment**: a per-VM netns
  default-deny (iptables) that routes all egress through the proxy, so non-proxy-aware
  clients, UDP/53 DNS, QUIC/HTTP-3, and raw TCP cannot escape. The backend itself
  cannot verify the host's netns rules; this tier reflects an **operator attestation**
  via `.enforce_egress(proxy_endpoint)` (the same trust model the kernel/hypervisor
  tiers use for their respective boundaries). A reachability probe to the proxy is run
  at build time and fails closed if the proxy is unreachable.

To reach `Isolation::Proxied`:

```rust,ignore
// Requires the layered deployment described in the runbook.
let backend = ForkdBackend::builder("https://controller:8889")
    .bearer_token(token)
    .snapshot("helikon")
    .egress_policy(EgressPolicy::deny_all().allow_domains(["example.com"]))
    .enforce_egress("proxy-host:8443")   // attest + probe
    .build()?;

assert_eq!(backend.guarantees().network, Isolation::Proxied);
```

`ForkdBackend::guarantees()` — un-enforced (default):

```rust,ignore
SandboxGuarantees {
    filesystem: Isolation::Virtualized,
    network:    Isolation::None,       // default — deploy EgressProxy to reach Proxied
    syscalls:   Isolation::Virtualized,
    label:      "forkd (firecracker microvm — experimental)",
}
```

`ForkdBackend::guarantees()` — with `.enforce_egress()`:

```rust,ignore
SandboxGuarantees {
    filesystem: Isolation::Virtualized,
    network:    Isolation::Proxied,    // layered netns default-deny + EgressProxy deployed
    syscalls:   Isolation::Virtualized,
    label:      "forkd (firecracker microvm — experimental)",
}
```

**GC / reconciliation (SMA-447).** A fork that commits a microVM on the controller
but whose id the client never learns (a decode error, or a client-side timeout after
commit) leaks that VM — there is no id to `DELETE`. Build the concrete backend with
`build_backend()` (instead of `build()`) and call `reconcile()` from your own
scheduler or shutdown hook: it lists the controller's sandboxes and reaps the ones of
this backend's snapshot tag that are strictly older than `reap_age` (builder option,
default 300s), returning a `ReconcileReport { scanned, reaped, failed,
skipped_unageable }`. Detection is age-only and stateless, so it is safe across
multiple SDK processes sharing one controller — but you **must** set `reap_age` above
your longest expected run plus clock skew, or a still-running command could be reaped.

#### `OsSandboxBackend` (Linux + macOS; feature `os-sandbox`) — recommended for untrusted commands

The strongest containment tier available on the current platform. Built in the parent
process; applied in the child via a `pre_exec` hook. **Fail-closed**: `build()`
returns `Err(OsSandboxError::Unsupported(…))` if the platform cannot enforce the
requested isolation, so a misconfigured host is never silently left unprotected.

```rust,ignore
use paigasus_helikon_tools::{BashTool, OsSandboxBackend, Sandbox};

let sandbox = Sandbox::open("./workspace")?;
// Fail-closed: `build()` errors if the OS cannot enforce the requested isolation,
// so containment is never silently downgraded. Propagate the error rather than
// dropping to an unconfined backend. A caller that genuinely wants a degraded mode
// can match on the error and opt in to `HostBackend` explicitly — but that is a
// deliberate, security-relevant choice, not a default.
let backend = OsSandboxBackend::builder(sandbox).build()?;
let tool = BashTool::<()>::new(backend);
```

What `OsSandboxBackend` enforces varies by platform:

**Linux** (kernel ≥ 5.13; x86_64 or aarch64):

| Axis | Mechanism | Guarantee |
| --- | --- | --- |
| Filesystem | Landlock (LSM, kernel ≥ 5.13) | Read+write only under the sandbox root; read-only for a system path set (`/usr`, `/bin`, `/lib`, …). Attempts to write outside the root fail at the OS layer — not just at the shell level. |
| Network | seccomp-bpf | `socket(AF_INET)` and `socket(AF_INET6)` return `EPERM` by default. `AF_UNIX` (local sockets) is allowed. Pass `.allow_network(true)` to lift the IP egress restriction. |
| Syscalls | seccomp-bpf | A small deny-list of dangerous syscalls (`ptrace`, `mount`, `pivot_root`, `chroot`, `setns`, `unshare`, `kexec_load`, `bpf`, `perf_event_open`) always returns `EPERM`. |
| Resource | `setrlimit` | Configured via `.rlimits(ResourceLimits { … })`; no limit is set by default, so the command has the limits of the parent process. |

This default mode needs no Linux namespaces and no privileged capabilities — the entire
mechanism is unprivileged. The [namespace mode](#namespace-mode-linux-feature-os-sandbox)
below adds namespaces and a proxied network path.

`.fixed_env([(name, value)])` sets variables with a fixed value. They override the
`env_allowlist` variables. This method is Linux only: the macOS builder does not have it.

`OsSandboxBackend::guarantees()` on Linux returns:

```rust,ignore
SandboxGuarantees {
    filesystem: Isolation::OsKernel,
    network:    Isolation::OsKernel,  // or Isolation::None if .allow_network(true)
    syscalls:   Isolation::OsKernel,
    label:      "os-sandbox (landlock+seccomp)",
}
```

**macOS** (any version that ships `/usr/bin/sandbox-exec`):

The macOS backend uses **Seatbelt** (`sandbox-exec`), Apple's sandbox MAC framework.
`sandbox-exec` is Apple-deprecated but ships on every macOS release. The posture is
**write-focused**: filesystem *write* operations are denied outside the sandbox root,
while reads are unrestricted (weaker than Linux's read+write containment). Network is
all-or-nothing: denied by default, which also blocks `AF_UNIX` local sockets; pass
`.allow_network(true)` to permit all socket families. Seatbelt is an operation MAC,
not a syscall filter, so `syscalls` is `None`.

| Axis | Mechanism | Guarantee |
| --- | --- | --- |
| Filesystem | Seatbelt (sandbox-exec) | **Write-only containment**: writes outside the sandbox root are denied at the OS layer; reads are unrestricted. |
| Network | Seatbelt (sandbox-exec) | All sockets denied by default (including `AF_UNIX`). Pass `.allow_network(true)` to allow all outbound traffic. |
| Syscalls | — | No syscall filter; `Isolation::None`. |
| Resource | `setrlimit` | Same as Linux — configured via `.rlimits(ResourceLimits { … })`. |

`OsSandboxBackend::guarantees()` on macOS returns:

```rust,ignore
SandboxGuarantees {
    filesystem: Isolation::OsKernel,   // write-only; reads unrestricted
    network:    Isolation::OsKernel,   // or Isolation::None if .allow_network(true)
    syscalls:   Isolation::None,
    label:      "os-sandbox (seatbelt)",
}
```

> **macOS containment is weaker than Linux.** The `OsKernel` label on the filesystem
> axis means OS-enforced, but only for *writes*. A sandboxed command can still read
> arbitrary files. Use the Linux backend (or a dedicated Linux CI environment) when
> read isolation is required.

**Domain-level network egress filtering** (route outbound traffic through a
policy-enforcing `EgressProxy` rather than blocking at the socket layer) is available
for the `microvm` tier (SMA-437). See `ForkdBackend` and `Isolation::Proxied` above. On
Linux, the namespace mode below sends all IP egress to a proxy of your host.

#### Namespace mode (Linux; feature `os-sandbox`)

`OsSandboxBackend::namespaced(workspace, rootfs_dir)` runs each command in its own user,
mount, network, PID, IPC and UTS namespaces (x86_64 and aarch64, Linux 5.13 or later). The
command sees `rootfs_dir` read-only as `/`, the workspace at `/workspace`, and a new `/tmp`.
Landlock, a seccomp allow-list and the drop of all capabilities apply in addition.

The network namespace has only `lo` up. The only way out of it is a TCP listener in the
sandbox, by default on `127.0.0.1:3128` (`listener_port` changes the port). The host relays
each connection to a Unix stream that its `RelayConnector` opens. The peer of the connector
owns the domain policy. Helikon does not inspect the bytes. This does not cover Unix sockets
that have a path: a command can connect to a host socket in the workspace or in
`rootfs_dir`, so put none there.

The proxy connects from your pod, so it must refuse loopback, private and cloud metadata
addresses. The example needs a proxy that accepts HTTP `CONNECT` on a Unix socket.
`EgressProxy` accepts connections only on a `TcpListener`.

The host must have a synchronous `main`, because the backend starts the host executable
again to set up each sandbox:

```rust,ignore
fn main() -> anyhow::Result<()> {
    run_sandbox_init_if_requested(); // first, before a thread starts; not #[tokio::main]
    let rt = tokio::runtime::Runtime::new()?; // has I/O and time, and both are required
    rt.block_on(real_main())
}

async fn real_main() -> anyhow::Result<()> {
    let report = probe_namespace_mode(NamespaceProbeParams::new("/opt/sandbox-rootfs")).await;
    report.outcome?;

    let workspace = Sandbox::open("./workspace")?;
    let backend = OsSandboxBackend::namespaced(workspace, "/opt/sandbox-rootfs")
        .connector(Arc::new(|| UnixStream::connect("/run/egress/proxy.sock")))
        .fixed_env([("PATH", "/usr/bin:/bin"), ("HTTPS_PROXY", "http://127.0.0.1:3128")])
        .build()?;
    let tool = BashTool::<()>::new(backend);
    Ok(())
}
```

If the call of `run_sandbox_init_if_requested()` is missing, the backend starts a second copy
of the host outside the sandbox, and each command fails at the step `init_hello`. The copy
cannot start a sandbox itself. A program for `init_program` must make the same call first.

The command gets only the `fixed_env` variables. `guarantees()` returns:

```rust,ignore
SandboxGuarantees {
    filesystem: Isolation::OsKernel,
    network:    Isolation::Proxied,   // backend-enforced: a private network namespace
    syscalls:   Isolation::OsKernel,
    label:      "os-sandbox (namespaces+landlock+seccomp, proxied)",
}
```

**Requirements.** The kernel and the pod must permit unprivileged user namespaces, and the
worker must not run as uid 0. Ubuntu also needs
`kernel.apparmor_restrict_unprivileged_userns=0` or an AppArmor profile that permits them.
`rootfs_dir` must have the directories `workspace`, `tmp`, `dev` and `proc`. If a setup step
fails, the command does not run.

**Rules for the paths.** The init program, `rootfs_dir` and the `bind_ro_file` sources must
not be in the workspace, because a command could change them for the next run. A
`bind_ro_file` destination must not be in `/workspace`, `/tmp`, `/dev` or `/proc`, because a
later mount hides it. `build()` checks these paths, but it does not find a hard link or a
second bind mount in the workspace. So do not make the init program, `rootfs_dir`, a file in
it, or a `bind_ro_file` source available there in this way. If possible, make these files not
writable for the worker's uid. Put no socket and no run data under `rootfs_dir`, and mount
nothing at `proc` in it. If the kernel refuses a new `/proc` for the sandbox, such a mount
makes each command fail at the step `proc`.

**The probe.** Call `probe_namespace_mode` at the start of the host, and run no commands when
it fails. It checks the network namespace, the root file system, Landlock, the block on new
user namespaces, the relay and the shell. In the network namespace, it looks at the interface
numbers 1 to 64 and at IPv4 addresses only. It does **not** check these parts from the inside:
the drop of the capabilities, `no_new_privs`, the dumpable flag, the PID, IPC and UTS
namespaces, the limits for processes and `/tmp`, the seccomp rules for `socket` and `ioctl`,
and most mounts below `rootfs_dir`. It also does not use the settings of your backend, for
example the binds, the variables, the limits and the connector. If the worker crashes during
a probe, its scratch directory stays in the directory for temporary files.

**Known limits:**

- There is no cgroup. Memory, `/tmp` files and CPU time count against the pod.
- `ResourceLimits` has no default values in this mode, and nothing limits the size of the
  workspace. Set `rlimits`, and use a volume with a size limit.
- Container runtimes usually mask parts of `/proc`. Commands then have no `/proc`, and
  `/dev/fd`, `/dev/stdin`, `/dev/stdout` and `/dev/stderr` point to nothing.
- Below Landlock ABI 4 there is no TCP port rule. The network namespace still has no route out.
- A command cannot make a Unix socket or a FIFO in `/workspace` or `/tmp`. It can connect to
  a Unix socket that a host process made in the workspace.
- When the command ends, the backend stops the relay and closes all its connections. Bytes that
  the relay did not forward yet are lost, also when the exit code is 0. A command must wait for
  the answer of its peer before it ends. HTTP clients do that.
- From Landlock ABI 5, an `ioctl` on a device that the command opens itself, for example
  `/dev/null`, gives `EACCES`.
- A `ResourceLimits` value above the hard limit of the worker gives exit code 127. For
  `max_processes`, the command gets the lower of the two values.
- Two processes of the sandbox itself and the shell share the limit `max_processes`. The
  command can start its first child process only with a value of 4 or more.
- `max_open_files` limits the open files of a command. See "Kernel limits for each uid" below.
- The soft `RLIMIT_NPROC` of the worker is a second limit on Linux 5.16 and later. The kernel
  compares it with the number of all processes and threads of the worker's uid, also those of
  other sandboxes. So a command can fail to start a process below `max_processes`, also with
  `nproc_scoped = true`.
- The end of a run after a timeout:
  - The worker closes the lifeline. Stage 1 kills PID 1 and reaps it.
  - The kernel frees PID 1 only after all other processes of the sandbox are gone. So `run()`
    returns after the last process.
  - In the normal case, a delete of the workspace after the run is safe.
  - Stage 1 can fail to end within 2 seconds. Then the worker writes a `warn` and kills the
    process group.
  - A deadline during the setup, before the command starts, uses only the group kill. No command
    of the user ran at that time.
  - In the other cases, try the delete again. These are the 2 second fallback, a dropped run
    future, and a process in uninterruptible sleep.
  - When you drop the run future, only a group `SIGKILL` runs. The kernel kills the last
    processes a short time later.
- Kernel limits for each uid, and `max_open_files`:
  - The command has the kernel uid of the worker. The kernel counts some resources for each uid:
    file descriptors in flight on Unix sockets, inotify instances and pipe pages.
  - `NamespaceBuilder::max_open_files(n)` gives each command a soft and a hard `RLIMIT_NOFILE`
    of `n`. The default is 1024 and the minimum is 16. A lower hard limit of the worker wins.
  - The init raises its soft limit to its hard limit before `fd_handoff`. So the protection needs
    a hard limit of the worker well above `max_open_files`. For the default, use 65536 or more.
  - The count of an ended command can stay up for a short time.
  - These resources are not covered:
    - inotify instances
    - pipe pages
    - epoll watches
    - POSIX message queue bytes
    - other host code that sends fds
    - commands that use `SCM_RIGHTS` themselves
    - commands of other backends (Landlock-only mode, `HostBackend`) with the same uid. Run
      those under another uid.
  - Upgrade note: each command now has at most 1024 open files by default. Use `max_open_files`
    to raise it.
- If the sandbox has `/proc`, `/proc/self/mountinfo` shows the host paths of the workspace, of
  `rootfs_dir` and of the `bind_ro_file` sources. Put no secret and no tenant name in them.
- A custom `init_program` must pass `SANDBOX_INIT_ARG` on. If it removes the argument, a host
  without the entry call can start copies of itself without end.
- All warnings of the relay share one limiter for each backend: a burst of 10, then 1 for each
  minute. Each written warning has a field `suppressed`. When a relay ends, one summary `warn`
  gives the number of suppressed warnings. A count that arrives in a short window at the very end
  of a relay can be lost.

The [README of `paigasus-helikon-tools`](https://github.com/SMK1085/paigasus-helikon/blob/main/crates/paigasus-helikon-tools/README.md)
has the full list of requirements and limits.

#### `HostBackend` (all platforms) — default, unconfined

The default backend. Pins the working directory to the sandbox root and scrubs the
environment to a configurable allowlist, but spawned commands have the same OS
access as the parent process.

When a command exceeds its timeout the **whole spawned subtree** is killed on unix
and Windows, not just the shell. On unix the process group gets `SIGSTOP`, then
`SIGKILL`, so that the death of one member cannot wake another member into user
code before that member is also killed. On Windows the Job Object is terminated.
On any other target there is no subtree mechanism and only the direct child is
killed. `ExecOutput::timed_out` is `true` and `exit_code` is `None` on every
platform — a killed process has no meaningful exit code.

Accepted gaps on unix: a `ptrace` tracer, a waiter that uses `WUNTRACED`, or a
parent's `SIGCHLD` handler (without `SA_NOCLDSTOP`) sees the stop and can act on
it before the `SIGKILL` arrives; on macOS, a process that a member forks between
the two signals is not stopped and can run until the `SIGKILL` reaches it; a
process that leaves the group (`setpgid`, `setsid`) survives; and if either
signal fails for a reason other than the group being gone, a warning is
emitted on the `paigasus::tools::exec` target (after a failed `SIGKILL`,
survivors may stay stopped or keep running).

One accepted gap on Windows: a process spawned in the brief window between the
shell starting and its assignment to the job object is not a member of it, and
survives the kill. Closing that window needs Win32 process-attribute APIs that
are nightly-only on stable Rust today. A second, degraded-path gap: if the job
object cannot be created or its termination call fails, only the direct child
is killed and a warning is emitted on the `paigasus::tools::exec` target.

```rust,ignore
use paigasus_helikon_tools::{BashTool, HostBackend, Sandbox};

// Uses the platform default env allowlist.
let backend = HostBackend::builder(Sandbox::open("./workspace")?)
    .timeout(std::time::Duration::from_secs(10))
    .build();
let tool = BashTool::<()>::new(backend);
```

The default allowlist is platform-specific, because a minimal-but-working
environment is: `PATH` and `HOME` on unix; `PATH`, `SystemRoot`, `PATHEXT`,
`TEMP`, `TMP`, `USERPROFILE`, `APPDATA` and `LOCALAPPDATA` on Windows. `HOME` is
commonly absent from native Windows environments, so a unix-shaped list leaves a
Windows child with `PATH`
alone — which can break Winsock initialization and temp-file writes, and makes
`cmd.exe` fall back to its built-in extension list rather than the machine's
`PATHEXT`.

`env_allowlist` **replaces** that default rather than extending it, so keep the
platform names when you add your own:

```rust,ignore
use paigasus_helikon_tools::DEFAULT_ENV_ALLOWLIST;

let backend = HostBackend::builder(Sandbox::open("./workspace")?)
    .env_allowlist(DEFAULT_ENV_ALLOWLIST.iter().copied().chain(["MY_VAR"]))
    .build();
```

`HostBackend::guarantees()` returns:

```rust,ignore
SandboxGuarantees {
    filesystem: Isolation::None,
    network:    Isolation::None,
    syscalls:   Isolation::None,
    label:      "host (no containment)",
}
```

> **`HostBackend` is NOT a security boundary.** A command it runs can read and
> write anything the parent process can. Pair it with a `PermissionPolicy` or a
> `DenyRule::tool("Bash")` for approval-level control, or use `OsSandboxBackend`
> for OS-enforced containment.

### `guarantees()` tiers

`ExecutionBackend::guarantees()` returns a `SandboxGuarantees` struct with an
`Isolation` value on each axis:

- `Isolation::None` — no OS enforcement; the command has the same access as the
  parent process on that axis.
- `Isolation::OsKernel` — enforced by an OS kernel mechanism. The exact mechanism
  and strength depend on the platform: on Linux, Landlock LSM for filesystem and
  seccomp-bpf for network and syscalls (read+write containment); on macOS, Seatbelt
  for filesystem (write-only; reads unrestricted) and network. A violating operation
  returns an OS error — the command cannot bypass it from userspace.
- `Isolation::Virtualized` — enforced by a VM boundary (Firecracker microVM via
  `ForkdBackend`). The command runs inside a KVM guest; host filesystem and syscalls
  are inaccessible by construction. Network is separately gated — see
  `Isolation::Proxied` below.
- `Isolation::Proxied` — IP egress can leave only through a proxy. The domain policy belongs to
  the proxy peer, and the backend cannot verify it. The L3/L4 default-deny is different for
  each backend. In the namespace mode of `OsSandboxBackend` it is **backend-enforced**: a
  private network namespace with only `lo` up. For `ForkdBackend` it is
  **operator-attested**: egress is filtered at a CONNECT/HTTP proxy (`EgressProxy`)
  enforcing a domain allow/deny policy. This is meaningful only in the **layered deployment**:
  a per-VM netns default-deny that forces all guest TCP through the proxy (UDP/QUIC
  cannot reach the proxy and are dropped at L3/L4). Without the netns rules, raw TCP
  and UDP escape. The backend cannot verify the host's netns configuration, so
  `Proxied` is an operator attestation — the same trust model `Virtualized` uses for
  the hypervisor boundary. See `ForkdBackendBuilder::enforce_egress`.

The `label` field is a short human-readable string (`"host (no containment)"` /
`"os-sandbox (landlock+seccomp)"` on Linux /
`"os-sandbox (namespaces+landlock+seccomp, proxied)"` in namespace mode /
`"os-sandbox (seatbelt)"` on macOS /
`"microvm (forkd/firecracker) [skeleton]"`) that `BashTool` surfaces in its tool
description so the model knows what tier it is operating under.

### Network tools (`tools-web` feature)

The facade feature `tools-web` (the tools crate's own `web` feature) adds two
network tools, re-exported from `paigasus_helikon_tools`:

- `WebFetchTool` (name `"WebFetch"`) — fetches an HTTP(S) URL, extracts the main
  article, and returns Markdown. Built via `WebFetchTool::builder()`.
- `WebSearchTool` (name `"WebSearch"`) — runs a query through a swappable
  `SearchBackend`. Built via `WebSearchTool::builder(backend)`; the crate provides
  `BraveBackend` and `TavilyBackend` implementations, with each hit modeled as a
  `SearchResult`.

`WebFetchTool` enforces an optional host allow/deny list **and** a default-on SSRF
guard: it blocks private, loopback, link-local (including the cloud-metadata IP),
CGNAT, and IPv6 ULA addresses, and it re-validates resolved IPs at connect time to
close the DNS-rebinding window. Both web tools report `SideEffect`.

## See also

- [Quickstart](../getting-started/quickstart.md) — a complete first agent.
- [`paigasus-helikon-tools` on docs.rs](https://docs.rs/paigasus-helikon-tools) and
  [`paigasus-helikon-macros`](https://docs.rs/paigasus-helikon-macros).
