# OsSandboxBackend namespace mode Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development
> (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use
> checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a namespace mode to the Linux `OsSandboxBackend`: each command runs in its own
user, mount, network, PID, IPC and UTS namespaces, behind `pivot_root`, Landlock and a seccomp
allow-list, and reaches the network only through one listener that the worker relays to a host
connector.

**Architecture:** The worker spawns the host binary again with `__helikon-sandbox-init` through a
new variant of the shared spawn path. Stage 1 (single-threaded, outside the new PID namespace)
does `unshare` and the id maps, then forks stage 2 (PID 1). Stage 2 builds the mounts, the
loopback listener and the restrictions, hands the listener fd to the worker over a socket pair
and runs the command. The worker relays each accepted connection to the host's
`RelayConnector` in tokio tasks, under one semaphore for each backend.

**Tech Stack:** Rust 2024 workspace (MSRV 1.94), `libc` 0.2, `landlock` 0.4 (0.4.8 in the lock
file), `seccompiler` 0.5 (0.5.0), `serde_json`, tokio (`net`, `io-util`), GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-13-sma-920-namespace-mode-design.md` (approved at
Gate 1, 2026-12-13). Read it before every task. Section numbers below (§6, §7.2, …) refer to it.

## Global Constraints

- All new code is under `cfg(all(feature = "os-sandbox", target_os = "linux",
  any(target_arch = "x86_64", target_arch = "aarch64")))`. The one exception is the entry
  function (`SANDBOX_INIT_ARG`, `run_sandbox_init_if_requested`): it compiles under
  `feature = "os-sandbox"` on every OS.
- Kernel floor 5.13. Fall back only as the §3 table says. Every other setup failure is fail
  closed (A2).
- No new crate dependency. No `nix`, `rustix` or `caps`. Add `"tokio/net", "tokio/io-util",
  "tokio/sync"` to the `os-sandbox` feature (`tokio/sync` is for the semaphore; the spec names
  only the first two).
- `libc` 0.2.191 has no `struct mount_attr` and no constant for some new syscalls (for example
  `cachestat` and `futex_wait`). Define the struct (`#[repr(C)]`, four `u64`) in our code, and
  give those numbers as literals with a comment.
- No allocation, lock or other non-async-signal-safe work in a `pre_exec` hook (A3). The init
  is a fresh process, so ordinary Rust is allowed there.
- Exactly fds 0, 1, 2 reach the command (A5). No sandbox outlives its `run()` call (A6).
- Every new public item has a `///` doc comment (`missing_docs` is `warn`; CI uses `-D warnings`).
- The Landlock-only mode does not change, except for the new `fixed_env` builder method (N4).
- `Display` of `NamespaceSetupError` shows only the step. `detail` and `errno` go to
  `tracing::warn!` with target `paigasus::tools::exec`.
- Defaults (§9.1 and §7.2): `tmp_size_bytes` 256 MiB, `listener_port` 3128,
  `max_relay_connections` 64 (range 1..=1024), `relay_idle_timeout` 60 s, `max_processes` 512,
  connector timeout 10 s, `EMFILE` back-off 100 ms, frame limit 4 MiB, protocol version 1, magic
  `"helikon-sandbox-init"`, `/tmp` inodes `max(1024, tmp_size_bytes / 16 KiB)`.
- Commits: `<type>(tools): SMA-920 <lowercase subject>`, lines of 100 characters or fewer, and
  the trailer `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Use `feat` only for
  commits that change shipped code of `paigasus-helikon-tools`. Use `test`, `refactor`, `ci` or
  `docs` otherwise. Never write the Linear key of the core egress-proxy issue anywhere in this
  repo (the coordinator knows which key that is).
- Git: plain separate commands. Never `--no-verify`, `--amend`, `git reset`, `git stash` or
  `git checkout --`. Do not push before Task 14. Do not install host software.
- The branch merges as one PR. Intermediate commits (Tasks 8 and 9) run commands before all
  restrictions exist. Nothing is released between tasks.

### Which tasks need Linux, and how to run them from macOS

The dev machine is macOS (arm64). On macOS, `cargo test`, `cargo clippy` and `cargo doc` compile
the namespace code out. They prove only that the entry function and the cross-platform spawn
change compile and pass. **So each Linux task also runs clippy in the container.** A green macOS
clippy says nothing about the namespace code.

| Task | Needs Linux | Needs namespaces (real kernel, non-root uid) |
|---|---|---|
| 1, 8, 9, 10, 11, 13 | yes | yes |
| 2, 3, 4, 5, 7 | yes (the unit tests are Linux-gated) | no |
| 6 | no (the unix unit tests run on macOS) | no |
| 12, 14, 15 | CI and release only | — |

Run the Linux tests in a disposable Docker container. Docker Desktop is already on the host;
this pulls an image and installs nothing on the host. Docker Desktop on Apple Silicon is
aarch64, so the container exercises the aarch64 seccomp table. x86_64 runs in CI only.

```bash
# From the worktree root. --privileged gives the container CAP_SYS_ADMIN for the rootfs binds
# and turns off Docker's seccomp and /proc masking (the masked case is Task 12's CI step).
# RUSTUP_TOOLCHAIN stops rust-toolchain.toml ("stable") from downloading a toolchain each run.
docker run --rm --privileged \
  -v "$PWD":/src -w /src \
  -v helikon-ns-cargo:/usr/local/cargo/registry -v helikon-ns-target:/src/target \
  -e RUSTUP_TOOLCHAIN=1.100.0 \
  rust:1.100.0-bookworm bash -euo pipefail -c '
    rustup component add clippy
    cargo clippy -p paigasus-helikon-tools --all-features --all-targets -- -D warnings
    cargo test -p paigasus-helikon-tools --all-features --lib --no-run 2>&1 | tee /tmp/lib.log
    lib=$(sed -n "s/.*Executable .*(\(.*\))$/\1/p" /tmp/lib.log); test -x "$lib"
    chmod -R o+rX target
    (cd crates/paigasus-helikon-tools
     setpriv --reuid=1001 --regid=1001 --clear-groups "/src/${lib#/src/}"  # unit tests, not root
     "/src/${lib#/src/}" build_refuses_root)                               # the one root test
    bash scripts/make-test-rootfs.sh /rootfs 1001                        # from Task 8 on
    cargo test -p paigasus-helikon-tools --all-features --test os_sandbox_ns --no-run 2>&1 \
      | tee /tmp/build.log
    bin=$(sed -n "s/.*Executable .*(\(.*\))$/\1/p" /tmp/build.log); test -x "$bin"
    chmod -R o+rX target
    setpriv --reuid=1001 --regid=1001 --clear-groups \
      env HELIKON_TEST_ROOTFS=/rootfs HELIKON_REQUIRE_NAMESPACES=1 "$bin" '
```

- `build()` and the namespace tests refuse uid 0 (§3), so the unit tests and the namespace tests
  run as uid 1001 through `setpriv`. As root, every `build()` gives `Config`, and the negative
  `build()` tests would pass without the rule that they test.
- Before Task 8 there is no rootfs script. Leave out that line and `HELIKON_TEST_ROOTFS`.
- Measured on 2026-12-13 (spec §10.5 left this open): the Docker Desktop kernel is
  7.0.14-linuxkit, its LSM list contains `landlock`, and an unprivileged uid can make all six
  namespaces and mount `/proc`. So keep `HELIKON_REQUIRE_NAMESPACES=1`: a `SKIP` in the container
  is a defect. A new network namespace there also has `tunl0`, `sit0` and other down tunnel
  devices, so the container tests D2 for real.
- CI runs the same binary in the separate `--test os_sandbox_ns` step that Task 12 adds. No
  push is allowed before Task 14, so before that the container is the only Linux run.

### File map

`src/…` and `tests/…` paths are relative to `crates/paigasus-helikon-tools/`.

| Path | Responsibility | Task |
|---|---|---|
| `Cargo.toml` (tools) | the `os-sandbox` feature gets tokio features; `[[test]] os_sandbox_ns` | 1 |
| `tests/os_sandbox_ns/main.rs` | harness-free runner: entry call, `__hostile`, `__d4`, `--probe-only`, test list, skip rule | 1 |
| `tests/os_sandbox_ns/{d4,e2e,fs,harden,probe}.rs` | the namespace tests | 1, 8–11 |
| `tests/os_sandbox_ns/hostile.rs` | the hostile helper checks that run inside the sandbox | 8, 10 |
| `src/exec/ns/mod.rs` | `NamespaceBuilder`, `NamespacedBackend`, `run()` (worker steps), `guarantees()` | 7, 8 |
| `src/exec/ns/step.rs` | `SandboxStep`, `NamespaceSetupError`, internal `StepError` | 2 |
| `src/exec/ns/protocol.rs` | frames, codec, `InitConfig`, the status record and its validation | 2 |
| `src/exec/ns/channel.rs` | control socket I/O with `SCM_RIGHTS`, the §7.1 fd checks | 3 |
| `src/exec/ns/relay.rs` | `RelayConnector`, accept loop, copy loop, `RelayHandle` | 4 |
| `src/exec/ns/syscalls.rs`, `src/exec/ns/seccomp.rs` | the allow-list table, filter A, filter B | 5 |
| `tests/fixtures/moby-seccomp-unconditional.txt` | the vendored moby names, with a provenance header | 5 |
| `src/exec/mod.rs` | `spawn_prepared`, `SpawnHooks`, `GroupMode`, drop guard; `ExecConfig.fixed_env` | 6, 7 |
| `src/exec/os_sandbox.rs` | `OsSandboxError::Config`; the Landlock builder's `fixed_env` | 7 |
| `src/exec/sandbox_init.rs` | `SANDBOX_INIT_ARG`, `run_sandbox_init_if_requested` (all OS) | 8 |
| `src/exec/ns/init/{mod,stage1,stage2}.rs` | the init process | 8 |
| `src/exec/ns/init/mounts.rs` | stage 2 steps 3 to 12 | 9 |
| `src/exec/ns/init/harden.rs` | stage 2 steps 17 to 20; the command child's rlimits and `close_range` | 10 |
| `src/exec/ns/probe.rs`, `src/exec/ns/init/checks.rs` | the public probe and the in-sandbox checks | 11 |
| `src/lib.rs` | public re-exports and crate docs | 7, 8, 11, 14 |
| `scripts/make-test-rootfs.sh` (repo root) | the test root filesystem | 8 |
| `.github/workflows/ci.yml`, `.github/workflows/integration.yml`, `docs/runbooks/ci-architecture.md` | CI | 12 |
| `crates/paigasus-helikon-tools/README.md`, `docs/book/src/concepts/tools.md` | docs | 14 |

### Dead code between tasks

The `pub(crate)` items of Tasks 2 to 5 have no user until later tasks, and every gate uses
`-D warnings`. Task 2 puts `#![allow(dead_code)]` at the top of `src/exec/ns/mod.rs` with the
comment `// removed in Task 11`. Task 11 removes it, and `grep -rn "allow(dead_code)" src/exec/ns`
must then find nothing. `GroupMode::NewSession` is used only by the namespace code, so it keeps a
permanent `cfg_attr(not(<the Linux gate>), allow(dead_code))`.

## Review Focus

The seven failure modes below are the most likely to hurt a user, and no test that the spec
names covers them. Each has a test in the task that owns the code.

1. **A host binary starts a thread before the entry function** (for example a tracing
   subscriber with a writer thread). Expected: `run()` fails at step `user_namespace`, the
   logged detail says that a thread started too early, and the command never runs. Test:
   `e2e_thread_before_entry_reports_user_namespace` (Task 8).
2. **Two `run()` calls at once on one backend** (parallel tool calls, Q6). Expected: both
   commands relay through their own listener. With `max_relay_connections(1)`, an idle accept
   loop does not block the other command's connection. Test:
   `e2e_concurrent_runs_share_one_permit` (Task 8).
3. **The worker process dies during a command** (OOM kill, crash). Expected: the lifeline
   closes, stage 1 kills PID 1, and no sandbox process is left after 2 s. Test:
   `e2e_worker_death_kills_sandbox` (Task 8).
4. **A command leaves a background job that keeps stdout open** (`sleep 100 & echo done`).
   Expected: `run()` returns in less than 5 s with `done` in stdout, because the exit of PID 1
   kills the namespace. Test: `e2e_background_job_does_not_hold_run` (Task 8).
5. **A fixed-env value that is not UTF-8.** Expected: the bytes reach the command unchanged
   (the config carries byte arrays). Test: `e2e_fixed_env_non_utf8_passes` (Task 8).
6. **Only stage 1 dies** (`kill(0, SIGKILL)` by a command is one way, R2). Expected:
   `PR_SET_PDEATHSIG` kills PID 1, and no sandbox process is left. Test:
   `e2e_stage1_death_kills_sandbox` (Task 8).
7. **The init program hangs and never sends `Hello`** (a host binary that forgot the entry
   function and starts its server). Expected: `Err` at step `init_hello` at the deadline, not
   `Ok` with `timed_out`. Test: `e2e_hanging_init_fails_at_init_hello` (Task 8).

## Notes from planning (where the plan differs from the spec text)

- **Relay permit (§7.2, Q6).** Revision 2 took the permit before `accept`, so an idle accept
  loop held a permit. The spec now says: wait until the listener is readable with no permit,
  then take a permit, then a non-blocking `accept` through `try_io`; on `WouldBlock`, give the
  permit back. The human accepted this change. Task 4 implements it.
- **Test path.** The spec names `tests/os_sandbox_ns.rs`. The plan uses
  `tests/os_sandbox_ns/main.rs`, which gives the same test target name, `os_sandbox_ns`.
- **aarch64 job.** The spec says "a new path-filtered job". The plan puts it in
  `integration.yml` with `dorny/paths-filter`, the existing pattern for signal-only jobs, with
  no `rust-cache` (the cache budget).
- **Intermediate commits.** Tasks 8 and 9 run commands before all restrictions exist. This is
  acceptable because the branch merges as one PR.
- **ADR-14 (Q4).** The one-line amendment is done in Notion. No task has work for it.
- **Drop guard scope (§9.4).** The host and Landlock backends must keep their behaviour. Today a
  dropped `run()` future does not kill their command, and a background job outlives a normal
  exit. So the guard is armed only in `GroupMode::NewSession`.
- **`check_outer_path_hidden` (§8, §10.4).** Measured on 2026-12-13 (kernel 7.0.14): without
  `umount2`, `stat("<canary>")` still gives `ENOENT`, but `stat("/../<canary>")` finds the file.
  The old root is stacked on the new root, and only `/..` crosses into it. So the check in the
  spec cannot fail. The plan checks both paths, and both must give `ENOENT`.
- **A `hostname` step.** §9.1 has no step name for stage 2 step 2. The plan adds
  `SandboxStep::Hostname` (`hostname`).
- **AppArmor step (§3).** On a restricted Ubuntu host the first failure can be `id_map` and not
  `mount_propagation`. This is not measured. The skip rule and the README name both.
- **Added mount flags (§6 steps 6, 7 and 9).** The spec says "bind, then remount". A remount
  replaces the flags, and in a user namespace it gets `EPERM` when the source mount has a locked
  flag that the remount leaves out (for example `noexec` on the CA file's `tmpfs`). The plan uses
  `mount_setattr` with `attr_set` only, which adds flags. The resulting flags are the same. The
  kernel floor already includes this call.
- **`socketpair` (§7.3).** The moby profile gives `socketpair` an argument rule, and the spec has
  no rule for it. The plan allows `AF_UNIX` with the same types and protocol 0 as `socket`.
- **Stage 1 fds (R2).** R2 says that stage 1 holds only fds 3 and 4 and the status pipe, but no
  step closes a leaked fd. Stage 1 gets `close_range(5, ~0U, 0)` after its step 1 checks.
- **`check_root_read_only`.** Its negative control needs the writable sub-mount `helper/rw`,
  which exists only in the test image. The check tests `/probe-<nonce>` always and
  `/helper/rw/probe-<nonce>` when that directory exists.

---

### Task 1: Measure the init order on a real kernel (D4) and add the namespace test target

**Files:**
- Modify: `crates/paigasus-helikon-tools/Cargo.toml`
- Create: `tests/os_sandbox_ns/main.rs`, `tests/os_sandbox_ns/d4.rs`

**Interfaces:**
- Produces: the test target `os_sandbox_ns` (`harness = false`, `required-features =
  ["os-sandbox"]`, `path = "tests/os_sandbox_ns/main.rs"`). Its runner API, used by Tasks 8 to 11:
  - `struct Ctx { rootfs: Option<PathBuf>, require: bool, rt: tokio::runtime::Runtime }`
  - `enum Outcome { Pass, Skip(String) }`. A test is `fn(&Ctx) -> Outcome` and panics to fail.
  - `fn skip_or_fail(ctx: &Ctx, reason: &str) -> Outcome` gives `Skip` unless `ctx.require`;
    then it panics with the reason.
  - `const TESTS: &[(&str, fn(&Ctx) -> Outcome)]`, which later tasks extend.
- The runtime is `tokio::runtime::Builder::new_current_thread().enable_all()`, built **after**
  the dispatch. This also proves that the relay works on a current-thread runtime.

- [ ] **Step 1: Add the target and the runner skeleton.** `main()` order: (1) dispatch
  `__d4 <order>` (Task 8 puts `run_sandbox_init_if_requested()` before it; Tasks 8 and 11 add
  `__hostile`, `__worker`, `--thread-first` and `--probe-only`); (2) read `HELIKON_TEST_ROOTFS`
  and `HELIKON_REQUIRE_NAMESPACES == "1"`; (3) build the runtime; (4) run every test whose name
  contains the filter (no filter: all tests). The filter is the first argument that is not a
  flag. Ignore every `-…` flag, and ignore `--skip` **with its value**: the `1.94` CI leg passes
  `-- --skip trybuild_ui` to every test binary, and a runner that reads it as a filter runs zero
  tests and stays green. If a filter matches no test, print `0 tests matched`. Print `test <name>
  ... ok`, `... SKIP: <reason>`
  or `... FAILED`, catch panics with `std::panic::catch_unwind`, and exit 1 if a test failed.
  Off Linux (cfg as in Global Constraints), `main` prints `SKIP: os_sandbox_ns is Linux-only`
  and returns.

- [ ] **Step 2: Write the measuring test `d4_init_order` in `d4.rs`.** It runs
  `std::env::current_exe()` twice as a child, with `__d4 maps-then-dumpable` and
  `__d4 dumpable-then-maps`. The child is single-threaded (a fresh exec that does nothing before
  the dispatch). It calls `unshare(CLONE_NEWUSER)`, then in the given order
  `prctl(PR_SET_DUMPABLE, 0)` and the three writes (`deny` to `/proc/self/setgroups`,
  `1000 <uid> 1` to `uid_map`, `1000 <gid> 1` to `gid_map`). It exits 0 if all writes succeed,
  with the `errno` of the first failed write otherwise, and 77 if `unshare` fails or
  `geteuid() == 0`. The `maps-then-dumpable` child also checks `prctl(PR_GET_DUMPABLE) == 0`.

```rust
fn d4_init_order(ctx: &Ctx) -> Outcome {
    let new = run_child("maps-then-dumpable");
    if new == 77 { return skip_or_fail(ctx, "no unprivileged user namespace, or uid 0"); }
    // The plain `cargo test` step in CI runs before the AppArmor sysctl. Only the required
    // run may turn a restricted host into a failure.
    if new != 0 && !ctx.require { return Outcome::Skip(format!("id map write: errno {new}")); }
    assert_eq!(new, 0, "maps, then dumpable 0, must succeed");
    assert_eq!(run_child("dumpable-then-maps"), libc::EACCES,
               "the revision 1 order (dumpable 0 first) must fail with EACCES");
    Outcome::Pass
}
```

- [ ] **Step 3: Run it on Linux** (the container, without a rootfs). Expected:
  `test d4_init_order ... ok`. **If `dumpable-then-maps` exits 0, stop.** Then D4 is wrong for
  this kernel. Report both exit codes and `uname -r` to the coordinator before any other task.
  Do not change the order without a decision.
- [ ] **Step 4: Run on macOS:** `cargo test -p paigasus-helikon-tools --all-features --test
  os_sandbox_ns`. Expected: the Linux-only `SKIP` line, exit 0.
- [ ] **Step 5: Commit** `test(tools): SMA-920 measure the user namespace map and dumpable order`.

### Task 2: Step names, the setup error, the frames and the status record

**Files:**
- Create: `src/exec/ns/mod.rs` (module declarations only in this task), `src/exec/ns/step.rs`,
  `src/exec/ns/protocol.rs`
- Modify: `src/exec/mod.rs` (declare `mod ns` under the Linux gate)

**Interfaces:**
- Produces (`step.rs`):
  - `pub enum SandboxStep` (`#[non_exhaustive]`; `Debug, Clone, Copy, PartialEq, Eq, Serialize,
    Deserialize`; `rename_all = "snake_case"`). The variants of §9.1 plus `Hostname`, in this order:
    `InitHello, UserNamespace, IdMap, Hostname, MountPropagation, RootBind, RootReadOnly,
    WorkspaceBind,
    FileBind, Tmp, Dev, Proc, PivotRoot, DetachOldRoot, Loopback, Listener, CloseFds, DropCaps,
    NoNewPrivs, Landlock, Seccomp, FdHandoff, Go, InitExited, Protocol`, then the §8 checks
    `CheckLoopbackOnly, CheckPublicUnreachable, CheckOtherPortDenied, CheckOuterPathHidden,
    CheckRootReadOnly, CheckLandlockFs, CheckCloneNewuserDenied, CheckUnshareDenied,
    CheckClone3Enosys, CheckRelayRoundTrip, CheckExec`. `Display` is the snake_case name.
  - `pub struct NamespaceSetupError { pub step, pub errno: Option<i32>, pub detail: String }`,
    exactly as §9.1.
  - `pub(crate) struct StepError { step, errno: Option<i32>, detail: String }` with
    `StepError::os(step, detail) -> Self` (reads the errno of `io::Error::last_os_error()`).
- Produces (`protocol.rs`): `PROTOCOL: u32 = 1`, `MAGIC`, `MAX_FRAME: usize = 4 << 20`;
  `Hello { magic, protocol }`; `InitConfig` with the §6.3 fields (`protocol: u32`,
  `command: Vec<u8>`, `fixed_env: Vec<(Vec<u8>, Vec<u8>)>`, `rootfs_dir: Vec<u8>`,
  `workspace: Vec<u8>`, `file_binds: Vec<(Vec<u8>, Vec<u8>)>`, `tmp_size_bytes: u64`,
  `listener_port: u16`, `max_relay_connections: u32`, `max_processes: u64`,
  `rlimits: RlimitsWire`, `outer_uid: u32`, `outer_gid: u32`, `probe: Option<ProbeWire>`);
  `Ready { proc_available: bool, landlock_abi: u8, tcp_port_rule: bool, nproc_scoped: bool }`;
  `Failed { step, errno, detail }`; `enum InitMsg { Ready(Ready), Failed(Failed) }`;
  `GO: u8 = 0x01`. `fn encode<T: Serialize>(&T) -> Result<Vec<u8>, ProtocolError>` (u32
  big-endian length, then JSON). `fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T,
  ProtocolError>`. `enum StatusRecord { Exited(u8), Signaled(i32) }`;
  `fn encode_status(kind: u8, value: i32) -> [u8; 5]` (value little-endian);
  `fn validate_status(bytes: &[u8]) -> StatusRecord` (anything invalid → `Exited(125)`).
  `ProbeWire` holds the canary path (`Vec<u8>`); Task 11 fills it in.

- [ ] **Step 1: Write the failing unit tests:** `step_display_is_snake_case`
  (`MountPropagation` → `"mount_propagation"`, `CheckClone3Enosys` → `"check_clone3_enosys"`);
  `setup_error_display_shows_only_step` (a detail `"/secret/path"` is not in `to_string()`);
  `frame_round_trip`; `frame_over_4_mib_is_refused` (in encode and in the length check of
  decode); `config_carries_non_utf8_bytes` (`b"\xff\xfe"` survives);
  `wrong_protocol_version_is_refused`; and `status_validation` with this table:

| Record `(kind, value)` | Result |
|---|---|
| `(0, 0)`, `(0, 255)` | `Exited(0)`, `Exited(255)` |
| `(0, 256)`, `(0, -1)` | `Exited(125)` |
| `(1, 9)` | `Signaled(9)` |
| `(1, 0)`, `(1, 65)`, `(1, SIGSTOP)`, `(1, SIGTSTP)`, `(1, SIGTTIN)`, `(1, SIGTTOU)` | `Exited(125)` |
| `(2, 0)`; a 4-byte record | `Exited(125)` |

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-tools --all-features --lib ns::` in the
  container. Expected: FAIL (does not compile).
- [ ] **Step 3: Implement** the types above. An empty read ("no record") is not this function's
  case. Stage 1 handles it (Task 8).
- [ ] **Step 4: Run** the same command. Expected: PASS. Also run
  `cargo clippy --workspace --all-features --all-targets -- -D warnings` on macOS. Expected: no
  warning (the module compiles out there).
- [ ] **Step 5: Commit** `feat(tools): SMA-920 add the namespace sandbox steps and init frames`.

### Task 3: The control channel with fd passing and the listener fd checks

**Files:**
- Create: `src/exec/ns/channel.rs`

**Interfaces:**
- Consumes: the Task 2 codec, `InitMsg`, `GO`, `SandboxStep::{FdHandoff, Protocol}`.
- Produces:
  - `pub(crate) struct WorkerChannel` (worker side; a non-blocking `OwnedFd` in
    `tokio::io::unix::AsyncFd`): `async fn recv_hello(&mut self) -> Result<Hello, StepError>`,
    `async fn send_config(&mut self, &InitConfig) -> Result<(), StepError>`,
    `async fn recv_init_msg(&mut self) -> Result<(InitMsg, Option<OwnedFd>), StepError>`,
    `async fn send_go(&mut self) -> Result<(), StepError>`. Every read uses `recvmsg` with
    `MSG_CMSG_CLOEXEC`. A control message on any byte other than the first byte of a `Ready`
    frame → close every received fd and return `Err` with step `Protocol`.
  - `pub(crate) struct InitChannel` (blocking, on fd 3): `fn send<T: Serialize>(&mut self, &T,
    fd: Option<BorrowedFd>)` (the fd rides on the first byte), `fn recv_config(&mut self)`,
    `fn recv_go(&mut self) -> Result<(), StepError>` (EOF or a byte other than `GO` → `Err`).
  - `pub(crate) fn check_listener_fd(fd: &OwnedFd, port: u16) -> Result<(), StepError>`, the
    §7.1 list: `SO_ACCEPTCONN == 1`, `SO_DOMAIN == AF_INET`, `SO_TYPE == SOCK_STREAM`,
    `SO_PROTOCOL == IPPROTO_TCP`, `SO_REUSEPORT == 0`, `getsockname == 127.0.0.1:<port>`.
  - The cmsg checks of §7.1 (no `MSG_CTRUNC`; exactly one `cmsghdr`, `SOL_SOCKET` and
    `SCM_RIGHTS`; `cmsg_len == CMSG_LEN(sizeof(int))`) live in `recv_init_msg`.

- [ ] **Step 1: Write the failing tests**, with real sockets over a `socketpair`:
  `listener_fd_passes` (a `std::net::TcpListener` on `127.0.0.1:0`, port read back);
  `udp_fd_refused`, `non_listening_tcp_refused`, `inet6_listener_refused`,
  `reuseport_listener_refused`, `wrong_port_refused`; `two_fds_refused` and
  `truncated_cmsg_refused` (a sender that attaches two fds); `fd_on_other_frame_refused` (an fd
  on a `Failed` frame). Each refusal asserts the step (`FdHandoff` or `Protocol`) **and** that no
  received fd stays open. Prove that for each case with a peer, not with a count
  of `/proc/self/fd` (the test threads share one process, so a count is not stable): send the
  write end of a pipe where the type does not matter, and read EOF on the read end; for a
  listening socket, a new `connect` must get `ECONNREFUSED`; for a UDP or other unconnected
  socket, bind its port again.
- [ ] **Step 2: Run** `cargo test … --lib ns::channel` in the container. Expected: FAIL.
- [ ] **Step 3: Implement** with raw `libc::recvmsg` and `libc::sendmsg` and the `CMSG_*`
  helpers of `libc`.
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(tools): SMA-920 pass and check the sandbox listener fd`.

### Task 4: The relay

**Files:**
- Create: `src/exec/ns/relay.rs`

**Interfaces:**
- Produces:
  - `pub trait RelayConnector: Send + Sync + 'static { fn connect(&self) -> Pin<Box<dyn
    Future<Output = io::Result<tokio::net::UnixStream>> + Send>>; }` and the blanket impl for
    `F: Fn() -> Fut + Send + Sync + 'static`, `Fut: Future<Output = io::Result<UnixStream>> +
    Send + 'static` (§9.1).
  - `pub(crate) struct RelaySettings { idle: Duration, connect_timeout: Duration }` (defaults
    60 s and 10 s).
  - `pub(crate) fn start_relay(listener: OwnedFd, permits: Arc<Semaphore>, connector:
    Arc<dyn RelayConnector>, settings: RelaySettings) -> io::Result<RelayHandle>`. It sets
    `O_NONBLOCK`, puts the fd in an `AsyncFd<std::net::TcpListener>` and spawns the accept task.
  - `pub(crate) struct RelayHandle` with `fn stop(self)`: drop the listener and abort every task
    (one `JoinSet`). `Drop` does the same.

- [ ] **Step 1: Write the failing tests** (tokio current-thread runtime; a host
  `std::net::TcpListener` stands in for the sandbox listener; the connector returns one end of a
  `UnixStream::pair()` whose other end is an echo task):
  - `relays_bytes_both_ways`; `half_close_is_forwarded` (the client's `shutdown(Write)` → the
    peer reads EOF, and the peer can still write back).
  - `cap_blocks_accept_at_max` (2 permits, three clients: the connector is called exactly twice
    until one client closes, then a third time).
  - `idle_accept_loop_holds_no_permit` (Q6): two relays share `Semaphore::new(1)`. While both
    are idle, `available_permits() == 1`, and a client of relay B is relayed within 1 s.
  - `idle_connection_closes` (`idle = 200 ms`; no bytes → closed within 1 s);
    `blocked_writer_counts_as_idle` (the peer stops reading; the client writes 8 MiB; the
    connection closes within 1 s after the buffers fill).
  - `connector_error_closes_inbound`; `connector_timeout_closes_inbound` (`connect_timeout =
    100 ms`, a connector that never resolves). In both, the permit returns.
  - `emfile_backs_off`: a `#[cfg(test)]` seam replaces the accept call and returns `EMFILE` five
    times. Assert at most 6 accept calls in 300 ms (no spin), and that the 6th call succeeds.
  - `stop_aborts_connections_and_returns_permits`.
  - `finished_connections_are_reaped`: after 1000 short connections, a `#[cfg(test)]` counter of
    `tasks.len()` never goes above the cap plus one. Without the reaping, a command can grow the
    worker's memory without a limit.
- [ ] **Step 2: Run** `cargo test … --lib ns::relay` in the container. Expected: FAIL.
- [ ] **Step 3: Implement.** The accept loop, as decided in §7.2 (Q6):

```text
loop {
    while tasks.try_join_next().is_some() {}          // a JoinSet keeps finished tasks
    guard  = afd.readable().await                     // no permit held here
    permit = permits.clone().acquire_owned().await
    match guard.try_io(|l| l.get_ref().accept()) {
        Ok(Ok((s, _)))                 => tasks.spawn(conn(s, permit, ..)),
        Ok(Err(e)) if EMFILE | ENFILE  => { drop(permit); sleep(100 ms) }
        Ok(Err(ECONNABORTED | EINTR))  => drop(permit),
        Ok(Err(other))                 => { drop(permit); warn; sleep(100 ms) } // no spin
        Err(_would_block)              => drop(permit),
    }
}
```

  The copy loop is one task for each connection, with one idle deadline that every moved byte
  resets, in either direction, partial writes included. A write that blocks past the deadline
  counts as idle. `std`'s `accept` returns a **blocking** stream: call `set_nonblocking(true)`
  before `TcpStream::from_std`. Log connector errors at `warn` on `paigasus::tools::exec`.
- [ ] **Step 4: Run.** Expected: PASS, and stable over 20 runs
  (`for i in $(seq 20); do cargo test … --lib ns::relay -q || break; done`).
- [ ] **Step 5: Commit** `feat(tools): SMA-920 relay sandbox connections to a host connector`.

### Task 5: The seccomp allow-list (filter A) and the guard filter (filter B)

**Files:**
- Create: `src/exec/ns/syscalls.rs`, `src/exec/ns/seccomp.rs`,
  `tests/fixtures/moby-seccomp-unconditional.txt`

**Interfaces:**
- Produces:
  - `pub(crate) const ALLOWED: &[(&str, i64)]`, built by a macro over `libc::SYS_*` names, with
    `#[cfg(target_arch = "x86_64")]` and `#[cfg(target_arch = "aarch64")]` sub-lists;
    `pub(crate) const DENIED: &[&str]` (the §7.3 list); `pub(crate) const MAX_KNOWN_NR: i64`.
  - `pub(crate) fn filter_a() -> Result<BpfProgram, StepError>` (`seccompiler`; mismatch
    `Errno(EPERM)`, match `Allow`, native arch; the `clone`, `socket`, `ioctl` and `personality`
    argument rules of §7.3; `socketpair` only for `AF_UNIX`, with the `socket` type rule and
    protocol 0; no `clone3`).
  - `pub(crate) fn filter_b() -> BpfProgram` (a hand-assembled `Vec<seccompiler::sock_filter>`
    of about 10 instructions: arch check → `KILL_PROCESS`; on x86_64 `nr >= 0x40000000` →
    `KILL_PROCESS`; `nr == SYS_clone3` → `ERRNO(ENOSYS)`; `nr > MAX_KNOWN_NR` →
    `ERRNO(ENOSYS)`; else `ALLOW`).
  - `pub(crate) fn install(a: &BpfProgram, b: &BpfProgram) -> Result<(), StepError>`:
    `apply_filter(a)`, then `apply_filter(b)`. The order is load-bearing (§7.3). Task 10 uses it.

- [ ] **Step 1: Vendor the fixture.** The source is `seccomp/default.json` in `moby/profiles`
  (the profile moved there from `moby/moby`) at commit
  `a0fa70805f742f7da15b367770d802ea2a86c68b`. List the name of every syscall in an entry with
  `action == "SCMP_ACT_ALLOW"`, no `includes.caps`, no `excludes`, no `args`, and an arch
  condition that is empty or names the arch (`amd64`, `arm64`). Keep `includes.minKernel`
  entries: their three names are all in `DENIED`. Write one section for each arch (`[x86_64]`,
  `[aarch64]`), one name on each line. The profile also names syscalls that do not exist on the
  arch (for example `_llseek` on both, `open` on aarch64). Put those in a second section for each
  arch, `[absent.x86_64]` and `[absent.aarch64]`. Decide "absent" from the kernel's syscall table
  for that arch, **not** from a missing `libc` constant: `cachestat`, `futex_wait`, `statmount`
  and others exist, but `libc` 0.2.191 has no constant for them. The `#` header lines give the
  upstream URL, the commit SHA, its date and the `jq` filter. Download with `curl` into the
  scratchpad, not into the repo.
- [ ] **Step 2: Write the failing unit tests:** `table_equals_moby_minus_denied` (for the
  compiled arch: the `ALLOWED` names plus `ioctl` equal the arch section, minus its absent
  section, minus `DENIED`; `ALLOWED` holds none of the argument-ruled names `clone`, `socket`,
  `socketpair`, `ioctl` and `personality`, and moby lists only `ioctl` of them without arguments;
  read the fixture with `include_str!`); `literal_numbers_are_unique` (no number twice in
  `ALLOWED`, which catches a wrong literal that hits another syscall);
  `no_denied_name_in_table`; `clone3_not_in_table`. Then add a small classic-BPF interpreter,
  `fn run_bpf(prog: &[sock_filter], data: &seccomp_data) -> u32`, and
  `fn combine(results: &[u32]) -> u32` (the kernel rule: the most restrictive action wins; for
  the same action, the **last** filter in the list wins). The cases on `combine([A, B])`:

| Input | Expected |
|---|---|
| a wrong `arch` | `KILL_PROCESS` |
| x86_64 only: `0x40000000 \| SYS_getpid` | `KILL_PROCESS` |
| `SYS_clone3` | `ERRNO(ENOSYS)`; and `combine([B, A])` gives `ERRNO(EPERM)`, which proves the order |
| `MAX_KNOWN_NR + 1` | `ERRNO(ENOSYS)` |
| `ioctl(fd, TIOCSTI)`; `ioctl(fd, 0xffffffff_00000000 \| TIOCSTI)` | `ERRNO(EPERM)` |
| `clone(CLONE_NEWUSER \| SIGCHLD)`; `clone(SIGCHLD)` | `ERRNO(EPERM)`; `ALLOW` |
| `socket(AF_NETLINK, SOCK_RAW, 0)`; `socket(AF_INET, SOCK_STREAM, 0)` | `ERRNO(EPERM)`; `ALLOW` |
| `socketpair(AF_UNIX, SOCK_STREAM, 0)`; `socketpair(AF_INET, SOCK_STREAM, 0)` | `ALLOW`; `ERRNO(EPERM)` |
| `SYS_read` | `ALLOW` |

- [ ] **Step 3: Run** `cargo test … --lib ns::seccomp` in the container. Expected: FAIL.
- [ ] **Step 4: Implement.** Use `SeccompCmpOp::MaskedEq(CLONE_NEW_MASK)` with value 0 on
  `clone` arg0, `SeccompCmpArgLen::Dword` for the `ioctl` request, and `MaskedEq(0xf)` for the
  socket type.
- [ ] **Step 5: Run.** Expected: PASS on aarch64 in the container. Then run the same `--lib
  ns::seccomp` tests for x86_64 in an emulated container (`docker run --platform linux/amd64`,
  with its own `target` volume). These tests only interpret the BPF, so emulation is valid for
  them. It is **not** valid for the tests that install a filter: those run on x86_64 in CI only.
- [ ] **Step 6: Commit** `feat(tools): SMA-920 add the namespace mode seccomp filters`.

### Task 6: A spawn path with hooks, a new-session mode and a drop guard

**Files:**
- Modify: `src/exec/mod.rs` (`spawn_capped` and its helpers)

**Interfaces:**
- Produces:
  - `pub(crate) enum GroupMode { ProcessGroup, NewSession }`. `NewSession` installs a `pre_exec`
    that calls only `setsid()`, and sets no `process_group(0)` (unix only).
  - `#[async_trait] pub(crate) trait SpawnHooks: Send { async fn after_spawn(&mut self) ->
    Result<(), ToolError>; fn setup_timed_out(&mut self) -> ToolError; fn after_wait(&mut
    self); }` and `pub(crate) struct NoHooks`.
  - `pub(crate) async fn spawn_prepared(cfg: &ExecConfig, cmd: tokio::process::Command, group:
    GroupMode, hooks: &mut dyn SpawnHooks, configure: impl FnOnce(&mut Command)) ->
    Result<ExecOutput, ToolError>`. It applies
    `current_dir(&cfg.cwd)`, `env_clear`, then the `cfg` environment, the group mode
    (`process_group(0)` or `setsid`), a null stdin and piped stdout and stderr, spawns, and starts
    the two readers.
    It runs `after_spawn().await` and then `child.wait()` inside **one**
    `tokio::time::timeout(cfg.timeout)`. An `Err` from `after_spawn` → kill the group, reap
    within `GRACE`, return the `Err`. If the deadline arrives while `after_spawn` still runs →
    kill, reap, and return `Err(hooks.setup_timed_out())`. A deadline during the wait keeps
    today's result (`Ok`, `timed_out: true`). It calls `after_wait()` after the wait on every
    path.
  - It drops `cmd` **right after** the spawn. The `pre_exec` closure in `cmd` owns the parent's
    copies of the child's control and lifeline ends. If they stay open, the worker never gets EOF
    and every init failure takes the full timeout.
  - A drop guard, armed only in `GroupMode::NewSession`. Its `Drop` calls
    `kill_process_group(pgid)`. It is disarmed as soon as `child.wait()` returns a status: after
    the reap, the pid can belong to another process. `ProcessGroup` callers get no guard (see
    "Notes from planning").
  - `spawn_capped` keeps its signature. `configure_child` must still run after the environment and
    the process group are set, so `spawn_prepared` takes it as a last parameter,
    `configure: impl FnOnce(&mut Command)`. `spawn_capped` becomes `build_command` plus
    `spawn_prepared(.., GroupMode::ProcessGroup, &mut NoHooks, configure_child)`.

- [ ] **Step 1: Write the failing tests** (unix, so they run on macOS):
  `dropping_run_future_kills_group` (start `sh -c 'sleep 1000 & echo $! > <tmp>/pid; wait'`
  in `NewSession` mode, with a hook whose `after_spawn` waits for the pid file and then pends
  forever; drop the future when the pid file exists; `kill(pid, 0)` gives `ESRCH` within 2 s);
  `host_background_job_outlives_run` (`ProcessGroup`: `sleep 5 >/dev/null 2>&1 & echo $!`; the
  pid is alive after `run()` returns; then the test kills it. Run this one against the code
  **before** the change too: it must pass there, because it pins today's behaviour);
  `spawn_closes_parent_copies` (a `pre_exec` closure owns one end of a socket pair; the hook reads
  EOF on the other end within 1 s after the child exits);
  `setup_deadline_returns_setup_error` (a hook that pends; the result is the `setup_timed_out`
  error); `after_spawn_error_kills_and_returns_err`
  (the hook returns `Err`; the `sleep` is gone; the `Err` comes back);
  `new_session_mode_sets_sid` (a hook gets the child pid from a file that the command writes;
  `libc::getsid(pid) == pid`. Do
  not use `ps -o sid`: macOS `ps` has no such keyword);
  `after_wait_runs_on_timeout`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-tools --all-features --lib exec::` on
  macOS. Expected: FAIL.
- [ ] **Step 3: Implement.** Keep the behaviour of the Windows job-object path unchanged.
- [ ] **Step 4: Run** the new tests and the whole crate suite on macOS (`cargo test -p
  paigasus-helikon-tools --all-features`; `host_backend`, `exec_timeout_portable` and
  `os_sandbox_seatbelt` must stay green), then `--lib` and `--test os_sandbox` in the container.
  The required Windows leg checks Windows in CI.
- [ ] **Step 5: Commit** `refactor(tools): SMA-920 add a spawn path with hooks and a drop guard`.

### Task 7: The namespace builder, its `build()` checks and `fixed_env`

**Files:**
- Modify: `src/exec/ns/mod.rs`, `src/exec/os_sandbox.rs`, `src/exec/mod.rs`,
  `src/exec/host.rs`, `src/exec/os_sandbox_seatbelt.rs`, `src/lib.rs`, `tests/os_sandbox.rs`

**Interfaces:**
- Consumes: Task 4 `RelayConnector`; Task 2 types.
- Produces:
  - `OsSandboxError::Config(String)` with `#[error("OS sandbox configuration: {0}")]`.
  - `ExecConfig.fixed_env: Vec<(OsString, OsString)>`, applied in `spawn_prepared` after the
    allowlist vars, so they override. `HostBackend` and the Seatbelt backend set it empty. The
    namespace backend also sets it **empty**, with an empty allowlist: its fixed env is in
    `NsSettings` and goes only into the `Config` frame, because the init must start with an empty
    environment (requirement 5). A fixed `LD_PRELOAD` must not reach the init.
  - `OsSandboxBackendBuilder::fixed_env<I, K, V>(self, vars: I) -> Self` (the §9.1 signature).
  - `OsSandboxBackend::namespaced(workspace: Sandbox, rootfs_dir: impl Into<PathBuf>) ->
    NamespaceBuilder`, and every `NamespaceBuilder` method of §9.1 with the defaults of Global
    Constraints. `build()` returns `Arc<dyn ExecutionBackend>` backed by
    `pub(crate) struct NamespacedBackend { cfg: ExecConfig, settings: NsSettings, permits:
    Arc<Semaphore>, connector: Arc<dyn RelayConnector> }`, with
    `Semaphore::new(max_relay_connections)` once for each backend.
  - `guarantees()` = `OsKernel`, `Proxied`, `OsKernel`, label
    `"os-sandbox (namespaces+landlock+seccomp, proxied)"`. In this task only, `run()` returns
    `Err(ToolError::Other(..))` "not implemented"; Task 8 replaces it.
  - Re-exports in `src/lib.rs` (Linux gate): `NamespaceBuilder, RelayConnector, SandboxStep,
    NamespaceSetupError`.

- [ ] **Step 1: Write the failing tests.** Unit tests, one for each §9.3 rule, each asserting
  `Err(OsSandboxError::Config(msg))` **and** a substring of `msg` that names the
  rule: no connector; `rootfs_dir` relative, missing, a file, or
  `/`; `rootfs_dir` equal to or containing the workspace, a bind source or the init program
  (also through a symlinked path, so the check must canonicalize); a missing `workspace`, `tmp`,
  `dev` or `proc` directory; a mount point that is a symlink; a bind destination or source that
  is not a regular file; `tmp_size_bytes(0)`; `max_relay_connections(0)` and `(1025)`;
  `relay_idle_timeout(Duration::ZERO)`; `listener_port(0)`; `max_processes(0)`; an init program
  that is not executable. `build_refuses_root` runs only when `geteuid() == 0` (the separate root
  run in the container) and asserts `Config`. Also `guarantees_are_proxied` and
  `build_starts_no_process`, and `init_gets_no_env` (the built `ExecConfig` has an empty allowlist
  and an empty `fixed_env` when the builder has fixed vars). In `tests/os_sandbox.rs`:
  `fixed_env_overrides_allowlist`
  (Landlock mode; allowlist `PATH`; fixed `PATH=/usr/bin:/bin:/x` and `HELIKON_X=1`; `env` prints
  both). The fixed `PATH` must contain the real directories, because `std` finds `sh` through the
  child's `PATH`. Do not change `build_command` to `/bin/sh`: that changes the other backends.
- [ ] **Step 2: Run** `--lib ns::` and `--test os_sandbox` in the container. Expected: FAIL.
- [ ] **Step 3: Implement.** Check the `Config` rules first and `probe_landlock()` last, so a
  kernel without Landlock does not hide a config error. Reuse `probe_landlock` from
  `os_sandbox.rs`. `src/exec/os_sandbox_seatbelt.rs` also builds an `ExecConfig`, so it changes
  too; the macOS builder does not get `fixed_env` (N3). The mount-point checks use
  `openat2(rootfs_fd, …,
  RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` through `libc::syscall(libc::SYS_openat2, …)` with
  `libc::open_how`.
- [ ] **Step 4: Run.** Expected: PASS. `cargo test --all-features` on macOS stays green.
- [ ] **Step 5: Commit** `feat(tools): SMA-920 add the namespace mode builder and fixed env`.

### Task 8: The init (stage 1, the core of stage 2), the worker run loop and the test rootfs

This task makes commands run in the six namespaces, with `lo`, the listener, the relay and the
exit-status path. Mounts are Task 9 and restrictions are Task 10. Until Task 9, a command sees
the stage 1 copy of the outer mounts.

**Files:**
- Create: `src/exec/sandbox_init.rs`, `src/exec/ns/init/{mod,stage1,stage2}.rs`,
  `scripts/make-test-rootfs.sh`, `tests/os_sandbox_ns/{e2e,hostile}.rs`
- Modify: `src/exec/ns/mod.rs` (`run()`), `src/exec/mod.rs`, `src/lib.rs`,
  `tests/os_sandbox_ns/main.rs`

**Interfaces:**
- Consumes: Tasks 2, 3, 4, 6, 7.
- Produces:
  - `pub const SANDBOX_INIT_ARG: &str = "__helikon-sandbox-init";` and
    `pub fn run_sandbox_init_if_requested()` (§9.2), exported under `feature = "os-sandbox"` on
    every OS. Off Linux, with the argument present: one stderr line, then `exit(125)`.
  - `pub(crate) fn init::main() -> !`: stage 1 steps 1 to 9 of §6, in the order that Task 1
    measured. `stage2::run(cfg: &InitConfig, ch: InitChannel, status_w: OwnedFd) -> !` with
    stage 2 steps 1, 2, 13, 14, 15, 16, 21, 22, 23 and 24 of §6. Later tasks add their steps at
    the numbered places; keep a `// step N` comment at each step.
  - `NamespacedBackend::run()`: worker steps 1 to 8 of §6, as a `SpawnHooks` impl
    (`after_spawn`: Hello, Config, Ready or Failed, the fd check, Go, start the relay;
    `after_wait`: stop the relay). `Failed` and every `StepError` become
    `ToolError::Other(anyhow::Error::new(NamespaceSetupError { .. }))`, plus the `warn` log.
  - Test side: `fn hostile_cmd(ctx: &Ctx, check: &str) -> String` (the shell command that runs
    the helper copy; Task 9 changes the path from `<rootfs>/helper/hostile` to
    `/helper/hostile`) and `fn ns_backend(ctx: &Ctx) -> (NamespaceBuilder, TempDir)` (the caller
    keeps the `TempDir`; the
    workspace is a
    tempdir owned by the test uid; the test connector returns a `UnixStream` pair end whose
    other end is an echo task). The tests copy their own executable to `helper/hostile`.
  - `scripts/make-test-rootfs.sh <dir> [owner-uid]` (bash, `set -euo pipefail`, run as root).
    It makes `<dir>` with read-only recursive binds of `/usr` and `/etc`; the merged-usr
    symlinks `bin`, `sbin`, `lib`, `lib64` (only those that are symlinks on the host); empty
    directories `workspace`, `tmp`, `dev`, `proc`; `helper/` owned by `owner-uid` (default
    `$SUDO_UID`); an empty regular file `helper/ca.pem` (the CA bind target); and a `tmpfs` at
    `helper/rw` (for Task 11's `check_root_read_only`). It also mounts a `tmpfs` with
    `noexec,nosuid,nodev,mode=1777` at `<dir>-noexec` (for
    Task 9's `fs_noexec_bind_source`; `build()` refuses a bind source inside the rootfs, and
    Ubuntu's `/dev/shm` is not `noexec`). It prints the directory path.

- [ ] **Step 1: Write the rootfs script** and run it in the container
  (`bash scripts/make-test-rootfs.sh /rootfs 1001; findmnt -R /rootfs`). Expected: the two
  binds and the tmpfs.
- [ ] **Step 2: Write the failing tests** in `e2e.rs` (each starts with the skip rule: no
  `ctx.rootfs` → `skip_or_fail`) and the hostile checks they need in `hostile.rs`
  (`__hostile <check>` prints one line and exits 0 when the result is as expected, 1 otherwise):
  - `e2e_exit_code_and_output` (`echo out; echo err >&2; exit 7` → stdout `out\n`, stderr
    `err\n`, `exit_code == Some(7)`, `timed_out == false`).
  - `e2e_signal_death_has_no_exit_code` (`kill -9 $$` → `exit_code == None`).
  - `e2e_timeout_kills_setsid_background` (`setsid sleep 1000 & sleep 1000`, `timeout(1 s)` →
    `timed_out`; then no process with `sleep 1000` in `/proc/*/cmdline` is left; poll for up to 2 s,
    because the
    kernel can finish the namespace after stage 1 is reaped).
  - `e2e_future_drop_kills_sandbox` (drop the `run()` future after 500 ms; the same scan is
    empty within 2 s).
  - `e2e_id_is_1000` (`id -u; id -g` → `1000` and `1000`).
  - `e2e_uts_hostname` (hostile `uname` prints `sandbox`; the outer hostname is different).
  - `e2e_ipc_isolated` (the test makes a SysV segment outside with `shmget(<key>, 4096,
    IPC_CREAT | 0600)`; hostile `shmget <key>` gets `ENOENT`; the test removes the segment).
  - `e2e_fixed_env_exact` (`tr '\0' '\n' < /proc/$$/environ` equals the fixed env exactly, so the
    fixed env has a
    `PATH`; the outer `HOME` is absent. Do not use `env`: `dash` adds `PWD`).
  - `e2e_relay_round_trip` (hostile `relay <port>` connects to `127.0.0.1:<port>`, sends 16
    random bytes and reads the same bytes back through the test's echo connector).
  - `e2e_missing_entry_fails_at_init_hello` (`init_program("/bin/true")` → step `InitHello`
    within 5 s, with a 30 s timeout. This also proves that the worker gets EOF).
  - `e2e_hanging_init_fails_at_init_hello` (`init_program` is a script that runs `sleep 60`,
    `timeout(1 s)` → `Err` with step `InitHello`, and no `sleep 60` is left).
  - `e2e_bad_command_is_refused_before_spawn` (a NUL byte in the command, a command of 131072
    bytes, and a NUL byte in a fixed-env value each give `Err`; with `init_program` set to a
    script that writes a marker file, no marker exists. A command of 131071 bytes runs).
  - `e2e_entry_refuses_a_direct_start` (start the test binary with `SANDBOX_INIT_ARG` and no
    socket on fd 3 → exit code 125 and one stderr line).
  - The Review Focus tests:
    - `e2e_thread_before_entry_reports_user_namespace`: `init_program` takes only a path, so the
      test writes an executable script, `#!/bin/sh` and `exec <bin> "$1" --thread-first`. When
      `main` sees `--thread-first` in `argv[2]`, it starts a thread before it calls the entry
      function. Expected: `NamespaceSetupError.step == UserNamespace`, and the stage 1
      detail names the thread cause.
    - `e2e_concurrent_runs_share_one_permit`: `max_relay_connections(1)`; two `run()` futures with
      `join!`. Command A runs `sleep 4` and
      makes no connection. Command B starts 1 s later and does a hostile relay round trip. B must
      finish in less than 2 s. (If both only do a round trip, the wrong permit order also passes.)
    - `e2e_worker_death_kills_sandbox`: the test starts its own binary as a sub-worker
      (`__worker <rootfs>`), which runs `sleep 9999.25` in the sandbox. The test sends `SIGKILL`
      to the sub-worker. No process with `9999.25` in its cmdline is left within 2 s.
    - `e2e_stage1_death_kills_sandbox`: the command is `sleep 9999.75`. The test finds stage 1
      (the process with `__helikon-sandbox-init` in its cmdline whose parent is the test process)
      and sends `SIGKILL` to that pid only. No process with `9999.75` is left within 2 s.
    - `e2e_background_job_does_not_hold_run`: `sleep 100 & echo done` returns in less than 5 s
      with `done`.
    - `e2e_fixed_env_non_utf8_passes`: fixed `HELIKON_B=\xff\xfe`;
      `printf %s "$HELIKON_B" | od -An -tx1` shows `ff fe`.
- [ ] **Step 3: Run** the test binary in the container. Expected: FAIL (`run()` is not
  implemented).
- [ ] **Step 4: Implement** the entry function, stage 1, the stage 2 steps listed above, the
  worker run loop, and the runner dispatch (`run_sandbox_init_if_requested()` first in `main`,
  then `__hostile`, `__worker` and `--thread-first`). Details that the spec pins:
  - Worker step 3: the two source fds can have the numbers 3 and 4 in the wrong order, and then
    the first `dup2` destroys the second source. `std`'s own exec-error pipe can also get number 3
    or 4. So: make the socket pair and the lifeline pipe, then copy both child ends to numbers 10
    or higher with `F_DUPFD_CLOEXEC`, and keep the originals open until the spawn returns. Then 3
    and 4 are in use before `std` makes its pipe. In the `pre_exec`, `dup2` the copies to 3 and 4.
    The source and the target are then never equal, so the `fcntl` case of the spec cannot occur.
    Close the originals at the start of `after_spawn`. Use `GroupMode::NewSession`.
  - Stage 1 step 1: after the checks, `close_range(5, ~0U, 0)` (R2).
  - Stage 1 step 3: on `EINVAL` from `unshare`, the detail is
    `"unshare EINVAL: a thread started before run_sandbox_init_if_requested"`.
  - Stage 1 step 7: no `PR_SET_PDEATHSIG` in stage 1. Stage 2 step 1: close the status read
    end, then `PR_SET_PDEATHSIG(SIGKILL)`, then write the start byte with `SIGPIPE` ignored.
  - Stage 1 step 9: an empty status read (PID 1 was killed) → `raise(SIGKILL)`. A signal record
    → set the handler to `SIG_DFL`, unblock the signal, then `raise(sig)`. If `raise` returns
    (the default action of some signals is "ignore"), `exit(125)`.
  - Until Task 9 there is no `/workspace`. Step 15 does `chdir` to the outer workspace path in
    this task, and Task 9 changes it to `/workspace`.
  - Step 16: the control socket already has number 3, and `dup3(3, 3, …)` gives `EINVAL`
    (measured). Set `FD_CLOEXEC` with `fcntl` when the source and the target are equal, and order
    the moves so that no `dup3` destroys a later source.
  - Step 23: the command child resets every signal disposition and the signal mask, then calls
    `execve("/bin/sh", ["sh", "-c", cmd], fixed_env)`. Rlimits and `close_range` come in Task 10.
- [ ] **Step 5: Run** the container suite. Expected: every `e2e_*` and `d4_*` test is `ok`.
- [ ] **Step 6: Commit** `feat(tools): SMA-920 run commands in per-command namespaces with a relay`.

### Task 9: Mounts, `/dev`, `/proc` and `pivot_root` (stage 2 steps 3 to 12)

**Files:**
- Create: `src/exec/ns/init/mounts.rs`, `tests/os_sandbox_ns/fs.rs`
- Modify: `src/exec/ns/init/stage2.rs`, `tests/os_sandbox_ns/e2e.rs` (the `hostile_cmd` path)

**Interfaces:**
- Produces: `pub(crate) fn build_root(cfg: &InitConfig) -> Result<RootReport, StepError>` with
  `pub(crate) struct RootReport { pub proc_available: bool }`. `Ready.proc_available` comes
  from it. Steps 3 to 12 of §6, in that order. Each failure has its own step:
  `MountPropagation, RootBind, RootReadOnly, WorkspaceBind, FileBind, Tmp, Dev, Proc, PivotRoot,
  DetachOldRoot`.

- [ ] **Step 1: Write the failing tests** in `fs.rs`:
  - `fs_mount_set_is_exact` (when `/proc` exists): the set of mount points in the sandbox's
    `/proc/self/mountinfo` equals `{/, /workspace, /tmp, /dev, /dev/null, /dev/zero,
    /dev/random, /dev/urandom, /dev/tty, /proc}`, plus the bind destinations, plus the image's
    own sub-mounts. The test reads those from the outer `/proc/self/mountinfo` under the rootfs
    path and rewrites them to sandbox paths. This is the control for "remove `umount2`".
  - `fs_workspace_write_visible_outside` (`echo hi > /workspace/f` → the outer file exists and
    its owner is the test uid).
  - `fs_tmp_fresh_each_command` (the first command writes `/tmp/x`; the second does not see it);
    `fs_tmp_full_at_size` (`tmp_size_bytes(1 MiB)`;
    `head -c 2097152 /dev/zero > /tmp/big` fails with "No space left").
  - `fs_ca_bind_read_only` (`bind_ro_file(<outer pem>, "/helper/ca.pem")`; a read works;
    `echo x >> /helper/ca.pem` fails with "Read-only file system"; Landlock alone gives
    "Permission denied", so only this text proves the mount flag).
  - `fs_dev_minimal` (`ls /dev` is `fd null random stderr stdin stdout tty urandom zero`;
    `echo x > /dev/null` succeeds; `head -c 4 /dev/urandom | wc -c` prints 4).
  - `fs_setup_failure_never_runs_command` (A2): the rootfs is a tempdir with the four mount
    points; after `build()`, the test removes its `tmp` directory. `run("echo x >
    /workspace/ran")` gives `Err` with step `Tmp`, and the outer file does not exist.
  - `fs_noexec_bind_source` (the bind source is a file on `<rootfs>-noexec`, the `tmpfs` that the
    rootfs script mounts
    beside the rootfs; assert the `noexec` flag with `statvfs` first). The run succeeds. This is the
    control for the `mount_setattr` choice.
  - `fs_outer_path_hidden` (a canary file next to the workspace tempdir: `stat` → not found).
- [ ] **Step 2: Run** in the container. Expected: FAIL.
- [ ] **Step 3: Implement** §6 steps 3 to 12. Pinned details:
  - Open `rootfs_fd` (`O_PATH | O_DIRECTORY | O_NOFOLLOW`) **after** the bind. Then
    `mount_setattr(rootfs_fd, "", AT_EMPTY_PATH | AT_RECURSIVE, MOUNT_ATTR_RDONLY |
    MOUNT_ATTR_NOSUID | MOUNT_ATTR_NODEV)` through `libc::syscall(libc::SYS_mount_setattr, …)`.
  - Open every target with `openat2(rootfs_fd, …, RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` and
    mount onto `/proc/self/fd/<n>`. Remove the leading `/` first: `RESOLVE_BENEATH` refuses an
    absolute path. To set flags on the new mount, open the path **again** after the bind:
    `mount_setattr` on the fd from before the bind gives `EINVAL` (measured).
  - Workspace: a plain `MS_BIND` (not recursive: an outer sub-mount must not come in), then
    `mount_setattr` with `attr_set = NOSUID | NODEV`. A bind ignores the other mount flags, so the
    second call is necessary. If the bind gets `EINVAL`, the detail says that the workspace has
    mounts below it. File binds: `MS_BIND`, then `attr_set = RDONLY | NOSUID | NODEV`.
  - `/tmp`: `size=<n>,nr_inodes=<max(1024, n / 16384)>,mode=1777`, `MS_NOSUID | MS_NODEV`.
  - `/dev`: tmpfs `size=64k,mode=0755`, `MS_NOSUID | MS_NOEXEC`; the five device binds; the four
    symlinks; then `mount_setattr` with `attr_set = RDONLY` on the tmpfs, not recursive.
  - `proc` before the pivot. `EPERM` or `EACCES` → `proc_available = false`, continue.
  - `fstatvfs(rootfs_fd)` must report `ST_RDONLY`. Then `fchdir(rootfs_fd)`,
    `pivot_root(".", ".")`, `umount2(".", MNT_DETACH)`, `chdir("/")`.
- [ ] **Step 4: Run** the whole container suite. Task 8's tests must still pass with the new
  `hostile_cmd` path. Expected: PASS.
- [ ] **Step 5: Commit** `feat(tools): SMA-920 build the sandbox root with pivot_root`.

### Task 10: The restrictions (stage 2 steps 17 to 20) and the command child's limits

**Files:**
- Create: `src/exec/ns/init/harden.rs`, `tests/os_sandbox_ns/harden.rs`
- Modify: `src/exec/ns/init/stage2.rs`, `tests/os_sandbox_ns/hostile.rs`

**Interfaces:**
- Consumes: Task 5 `filter_a`, `filter_b`, `install`. Both filters are compiled in stage 2
  before step 17.
- Produces: `fn drop_caps() -> Result<(), StepError>` (the bounding set first: `PR_CAPBSET_DROP`
  for 0..=last, found with `PR_CAPBSET_READ` until `EINVAL`; then `PR_CAP_AMBIENT_CLEAR_ALL`;
  then `capset` with all sets zero); `fn no_new_privs() -> Result<(), StepError>`;
  `fn landlock(port: u16) -> Result<LandlockReport, StepError>` with
  `LandlockReport { abi: u8, tcp_port_rule: bool }`; and
  `fn apply_child_limits(rlimits: &RlimitsWire, max_processes: u64)`, which the command child
  calls right before `execve`. It sets `RLIMIT_NPROC` and the `ResourceLimits`, then calls
  `close_range(3, ~0U, 0)`; a failure → one stderr line and `_exit(127)`.
  `Ready.landlock_abi`, `tcp_port_rule` and `nproc_scoped` (kernel 5.14 or later, from `uname`)
  come from here.

- [ ] **Step 1: Write the failing tests** in `harden.rs`. Each uses a hostile check that prints
  `PASS` or `FAIL <detail>`:
  - `harden_netlink_socket_denied` (`socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE)` → `EPERM`).
  - `harden_capbset_empty` (`prctl(PR_CAPBSET_READ, CAP_SYS_ADMIN) == 0`).
  - `harden_fd_set_exact` (the open fds are exactly {0, 1, 2}; read `/proc/self/fd`, or probe
    0..1024 with `fcntl(F_GETFD)` when `/proc` is absent). The test leaks a non-`CLOEXEC` fd
    into the spawn on purpose: it opens one in the worker before `run()` and clears
    `FD_CLOEXEC`.
  - `harden_pid1_not_dumpable` (only when `/proc` exists: `readlink("/proc/1/exe")` and
    `opendir("/proc/1/fd")` → `EACCES`).
  - `harden_no_fifo_or_socket` (Q5): `mkfifo` and the `bind` of an `AF_UNIX` socket file, each in
    `/workspace` and in `/tmp`, all get `EACCES`. A regular file in both places works.
  - `harden_rlimits_reach_command` (`rlimits` with `file_size_bytes` 1 MiB; `ulimit -f` in the
    command shows the limit, and a 2 MiB write to `/workspace` fails).
  - `harden_nproc_cap` (`max_processes(64)`; a fork loop gets `EAGAIN` below 600 processes;
    its children exit).
  - `harden_pty_ioctl_and_tty`: the test runs its own binary under
    `script -qec "<bin> __pty_inner" /dev/null`, so the worker has a controlling terminal.
    `main` dispatches `__pty_inner` before the runner. The outer test needs exit code 0 (`-e`)
    **and** the line `PTY-INNER-OK` in the output.
    Inside the sandbox, `open("/dev/tty")` → `ENXIO`, `ioctl(0, TIOCSTI, "x")` →
    `EPERM` (fd 0 is `/dev/null`; without the rule the answer is `ENOTTY`), and `echo x > /dev/tty`
    fails (Q1). If `script` is missing, `skip_or_fail`.
  - x86_64 only (on aarch64 return `Skip` directly, **not** `skip_or_fail`, which would fail the
    container run and the arm job): `harden_x32_killed` (hostile `x32_getpid` runs
    `syscall(0x40000000 |
    SYS_getpid)` with inline asm; the test sees death by `SIGSYS`) and `harden_int80_killed`
    (`int 0x80` getpid → death by `SIGSYS`).
- [ ] **Step 2: Run** in the container. Expected: FAIL.
- [ ] **Step 3: Implement** steps 17 to 20 in the §6 order (caps, `no_new_privs`, Landlock,
  then `seccomp::install(a, b)`) and `apply_child_limits`. Landlock (§6.1): fail closed unless
  the status is `FullyEnforced` for the detected ABI. Detect it with
  `landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)`, and use the highest ABI
  that the crate knows when the kernel reports a newer one. Handled: `AccessFs::from_all(abi)`. `/`
  gets `from_read`. `/workspace` and `/tmp` get every right except `MakeFifo`, `MakeSock`,
  `MakeChar` and `MakeBlock` (Q5 makes this rule required). `/dev/null` and `/dev/zero` get
  `WriteFile` only (Q1). On ABI 4 or later, handle `AccessNet::ConnectTcp` with one
  `NetPort(listener_port, ConnectTcp)` rule.
- [ ] **Step 4: Run** the container suite. Expected: PASS. The x86_64 rows print `SKIP` in the
  aarch64 container; they run in CI.
- [ ] **Step 5: Commit** `feat(tools): SMA-920 drop capabilities and add landlock and seccomp`.

### Task 11: The probe

**Files:**
- Create: `src/exec/ns/probe.rs`, `src/exec/ns/init/checks.rs`, `tests/os_sandbox_ns/probe.rs`
- Modify: `src/exec/ns/init/stage2.rs`, `src/lib.rs`, `tests/os_sandbox_ns/main.rs`

**Interfaces:**
- Produces (public, Linux gate): `NamespaceProbeParams` (`new(rootfs_dir)`, the §8 fields,
  `#[non_exhaustive]`), `NamespaceProbeReport`, `ProbeFailure`, and
  `pub async fn probe_namespace_mode(params: NamespaceProbeParams) -> NamespaceProbeReport`.
  The probe uses a scratch tempdir workspace and a canary file in that tempdir's parent, and
  deletes both. The probe refuses uid 0 before any spawn (§3): `Err` at step `UserNamespace` with
  the detail `"the worker runs as uid 0"`. A unit test for this runs in the root run only.
- `checks::run_all(port: u16, canary: &Path, tcp_port_rule: bool) -> Result<ProbeOutcome,
  StepError>` runs in PID 1
  **after** step 22, in the §8 order, and ends with the `check_exec` child. PID 1 writes one JSON
  line on stdout, and the probe parses it. `down_interfaces` comes from `check_loopback_only`.
- The runner gets `--probe-only`: run the probe against `HELIKON_TEST_ROOTFS`, print the report,
  and exit 0 only if `outcome.is_ok()` and `proc_available == Some(false)` (Task 12's Docker
  step).
- The skip rule becomes complete (§10.2): a probe failure at `UserNamespace`, `IdMap` or
  `MountPropagation` → `skip_or_fail`. With `ctx.require`, also assert `tcp_port_rule` and
  `nproc_scoped`.

- [ ] **Step 1: Write the failing tests:** `probe_passes` (`outcome == Ok`, `proc_available ==
  Some(true)` in the `--privileged` container, `landlock_abi.is_some()`);
  `probe_rootfs_missing_fails` (a nonexistent `rootfs_dir` → `Err` with a setup step, never a
  panic); `probe_report_lists_down_interfaces` (the list does not contain `lo`).
- [ ] **Step 2: Run** in the container. Expected: FAIL.
- [ ] **Step 3: Implement** the 11 checks with the exact pass conditions of the §8 table, in
  its order: `lo` up and no other interface up or with an address; `ENETUNREACH`; `EACCES`; `ENOENT`
  for the canary
  path **and** for `/..` plus the canary path (see "Notes from planning"); exactly `EROFS` on
  `/probe-<nonce>` **and** on `/helper/rw/probe-<nonce>` when that
  directory exists (the test image's writable sub-mount); `EACCES`; `EPERM`; `EPERM`; `ENOSYS`;
  the same 16 bytes; exit 0. `check_other_port_denied` runs only when `tcp_port_rule`;
  `other = port + 1`, or `port - 1` when `port == 65535`.
- [ ] **Step 4:** Remove the `allow(dead_code)` of Task 2. Run the container clippy and suite.
  Expected: no warning, PASS.
- [ ] **Step 5: Commit** `feat(tools): SMA-920 add the namespace mode probe`.

### Task 12: CI

**Files:**
- Modify: `.github/workflows/ci.yml` (the `test` job), `.github/workflows/integration.yml`,
  `docs/runbooks/ci-architecture.md`

- [ ] **Step 1: The ubuntu legs** of `test` get these steps after the existing `cargo test`,
  each with `if: runner.os == 'Linux'` (Q3):

```yaml
      - if: runner.os == 'Linux'
        run: sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0
      - if: runner.os == 'Linux'
        run: sudo bash scripts/make-test-rootfs.sh "$RUNNER_TEMP/rootfs" "$(id -u)"
      - if: runner.os == 'Linux'
        name: os sandbox namespace tests
        env:
          HELIKON_REQUIRE_NAMESPACES: "1"
          HELIKON_TEST_ROOTFS: ${{ runner.temp }}/rootfs
        run: cargo test -p paigasus-helikon-tools --all-features --test os_sandbox_ns
```

  Then the masked-`/proc` step (§10.3): find the binary with `cargo test -p
  paigasus-helikon-tools --all-features --test os_sandbox_ns --no-run --message-format=json |
  jq -r 'select(.target.name == "os_sandbox_ns" and .executable) | .executable'`, then run
  `docker run --rm --security-opt seccomp=unconfined --security-opt apparmor=unconfined
  --user 1001 -v "$bin:/t:ro" -v "$RUNNER_TEMP/rootfs:/r" -e HELIKON_TEST_ROOTFS=/r
  "ubuntu:$(. /etc/os-release; echo "$VERSION_ID")" /t --probe-only`. The image version follows
  the runner, so the glibc stays the same when `ubuntu-latest` moves. If `$bin` is empty, the step
  must fail (`set -euo pipefail` and `test -x "$bin"`). The probe writes nothing under `helper/`, so
  the runner uid
  as its owner is correct.
- [ ] **Step 2: The aarch64 job.** Add `os-sandbox-arm` to `integration.yml`. It is
  signal-only: not in `.github/rulesets/main-protection-checks.json`, and never
  `continue-on-error`. `runs-on: ubuntu-24.04-arm`, `timeout-minutes: 45`. A
  `dorny/paths-filter` step pinned like the existing one, with the filter
  `crates/paigasus-helikon-tools/**`, `scripts/make-test-rootfs.sh`, `Cargo.lock` and
  `.github/workflows/integration.yml`. Copy the event guard, the `decide` step and the step-level
  `if:` of the existing jobs: `paths-filter` has no base on `schedule` and `workflow_dispatch`.
  The toolchain step uses `dtolnay/rust-toolchain` at the
  SHA that `ci.yml` uses, with `toolchain: stable`. Then the three steps of Step 1, plus
  `cargo test -p paigasus-helikon-tools --all-features --lib`. My call: no `rust-cache` (the
  10 GiB budget; a cold build is acceptable for a non-required job). If the job sets any
  `CARGO_*` or `RUST*` env, copy the existing workflow-level values byte for byte.
- [ ] **Step 3: Verify locally:** `bash scripts/check-cargo-profile-env-sync.sh` and
  `bash scripts/check-cargo-profile-env-sync-selftest.sh` exit 0. Both workflow files parse
  (`ruby -ryaml -e 'YAML.load_file(ARGV[0])' <file>`; macOS has a system ruby).
- [ ] **Step 4: Document** both changes in `docs/runbooks/ci-architecture.md`: what each step
  proves; that `os-sandbox-arm` is the only check of the aarch64 table; that the x86_64 rows run
  only in the ubuntu legs.
- [ ] **Step 5: Commit** `ci(tools): SMA-920 run the namespace sandbox tests on linux runners`.
  The first CI verdict comes with the PR push (Task 14). Read it with the Checks API.

### Task 13: The negative-control battery

**Files:** none kept. The results go into the PR body (Task 14).

For each row: apply the mutation in the working tree, rebuild, and run the named test in the
container. A row counts only if the test fails **for the reason in the row**: record the failed
step or assertion, not only the red result. Mark the x86_64-only runtime rows "CI only, not run
locally": CI proves that the test passes, not that the mutation makes it fail. Record "failed as
expected" or
"DID NOT FAIL". Then remove the mutation by editing the file back (never `git checkout --`) and
confirm with `git diff --exit-code`. A mutation must compile, or it proves nothing.

| Mutation (§10.4) | Test that must fail | Test owned by |
|---|---|---|
| Remove `umount2(".", MNT_DETACH)` | `fs_mount_set_is_exact`; `probe_passes` (`check_outer_path_hidden`) | 9, 11 |
| Remove `CLONE_NEWNET`, and also skip step 13. Without the skip, step `loopback` fails first with `EPERM` and the check never runs; record that result too | `probe_passes` (`check_loopback_only`; then, with that check skipped, `check_public_unreachable`) | 11 |
| Remove `CLONE_NEWIPC` | `e2e_ipc_isolated` | 8 |
| Remove `CLONE_NEWUTS`, and also skip stage 2 step 2 (it fails first with `EPERM`) | `e2e_uts_hostname` | 8 |
| Remove the `clone` flag condition | `probe_passes` (`check_clone_newuser_denied`) | 11 |
| Add `unshare` to the list | `probe_passes` (`check_unshare_denied`) | 11 |
| Remove the `clone3` rule from B | `probe_passes` (`check_clone3_enosys`); the `combine` unit row | 11, 5 |
| Install B before A | `probe_passes` (`check_clone3_enosys`) | 11 |
| Remove the x32 rule from B | the x32 row of the `combine` unit test (emulated amd64 container); `harden_x32_killed` (CI only) | 5, 10 |
| Remove the `socket` family condition | `harden_netlink_socket_denied` | 10 |
| Remove the `ioctl` condition, or the `setsid` | `harden_pty_ioctl_and_tty` | 10 |
| Remove the Landlock net rule | `probe_passes` (`check_other_port_denied`) | 11 |
| Remove the Landlock fs rules | `probe_passes` (`check_landlock_fs`) | 11 |
| Remove only `AT_RECURSIVE` from the step 4 `mount_setattr` (without the whole call, step 11 fails first) | `probe_passes` (`check_root_read_only` on `helper/rw`) | 11 |
| Give `/workspace` and `/tmp` every Landlock right | `harden_no_fifo_or_socket` | 10 |
| Do not apply `rlimits` in the command child | `harden_rlimits_reach_command` | 10 |
| Remove `try_join_next` from the accept loop | `finished_connections_are_reaped` | 4 |
| Remove the capability drop | `harden_capbset_empty` | 10 |
| Remove the child's `close_range` **and** the `CLOEXEC` on fd 5, together (each one hides the loss of the other) | `harden_fd_set_exact` | 10 |
| Remove `PR_SET_DUMPABLE 0` | `harden_pid1_not_dumpable` | 10 |
| Remove `max_processes` | `harden_nproc_cap` | 10 |
| Skip the §7.1 fd checks | the Task 3 refusal tests | 3 |
| Remove the relay cap | `cap_blocks_accept_at_max` | 4 |
| Take the permit before `readable()` (Q6) | `idle_accept_loop_holds_no_permit`; `e2e_concurrent_runs_share_one_permit` | 4, 8 |
| Pass the outer env | `e2e_fixed_env_exact` | 8 |
| Remove the drop guard | `dropping_run_future_kills_group` (not `e2e_future_drop_kills_sandbox`: the drop also closes the lifeline, which kills the sandbox) | 6 |
| Remove the lifeline poll in stage 1 | `e2e_worker_death_kills_sandbox` | 8 |
| Remove `PR_SET_PDEATHSIG` in stage 2 | `e2e_stage1_death_kills_sandbox` | 8 |
| Keep `cmd` alive after the spawn | `spawn_closes_parent_copies`; `e2e_missing_entry_fails_at_init_hello` | 6, 8 |
| Ignore the result of the `/tmp` mount step | `fs_setup_failure_never_runs_command` | 9 |
| Use a remount in place of `mount_setattr` for file binds | `fs_noexec_bind_source` | 9 |
| `int 0x80` (no mutation; proves the behaviour only) | `harden_int80_killed` passes (CI only) | 10 |

The known gaps for the PR body (no test can make them bite on an unprivileged worker):
`MS_REC|MS_PRIVATE` and `PR_SET_NO_NEW_PRIVS` (§10.4).

- [ ] **Step 1:** Run every row. Keep the table with a result column in the scratchpad.
- [ ] **Step 2:** If a row says "DID NOT FAIL", fix the test in its owning task's files, commit
  `test(tools): SMA-920 make <test> catch <mutation>`, and run the whole battery again.

### Task 14: Docs, the full gate run and the hand-back for the PR

**Files:**
- Modify: `crates/paigasus-helikon-tools/README.md`, `docs/book/src/concepts/tools.md`,
  `src/exec/mod.rs` (the `Isolation::Proxied` rustdoc), `src/lib.rs` (the crate docs: one
  paragraph on namespace mode)

- [ ] **Step 1: Docs** (§11, Q4). The README gets a "Namespace mode (Linux)" section: the sync
  `main` rule with a code example (`fn main() { run_sandbox_init_if_requested(); let rt = …;
  rt.block_on(real_main()) }`); the kernel and pod requirements (the §3 table, unprivileged user
  namespaces, Ubuntu's `apparmor_restrict_unprivileged_userns`, `max_user_namespaces`); "put no
  socket and no run data under `rootfs_dir`"; the required mount points; the probe; and the
  residuals R1, R5, R6 and R10. The `Isolation::Proxied` rustdoc and the book say that in
  namespace mode the L3/L4 default-deny is **backend-enforced** (a private network namespace
  with only `lo`), and that for forkd it is **operator-attested**. In both, the domain policy
  belongs to the proxy peer. Use plain code text, not an intra-doc link, when an all-platform
  item names a Linux-only type: the link breaks `cargo doc` on macOS. The facade README does not
  change (no feature changes); confirm
  this and say so in the PR.
- [ ] **Step 2: Run every gate** of the repo CLAUDE.md block "To reproduce every CI gate
  locally" on macOS (fmt, clippy, test, doc with `-D warnings`, doc coverage, markdownlint after
  `npm ci`, the script checks), `mdbook build docs/book`. Confirm that
  `markdownlint` prints "Linting: N files" with N above 0. Then run in the container: the full suite
  once more, clippy as above, and
  `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-tools --all-features --no-deps`. The
  container run is the only local check of the Linux docs. Record the result of each command.
- [ ] **Step 3: Commit** `docs(tools): SMA-920 document the os sandbox namespace mode`.
- [ ] **Step 4: Hand back to the coordinator** for the local review and the PR (feature-factory
  stages 5 and 6). The PR body lists: the Task 1 measurement, the Task 13 table, the known gaps,
  the CI results of the ubuntu legs and of `os-sandbox-arm`, and two notes for core (Q2: set
  `net.core.fb_tunnels_only_for_init_net=2` on the nodes; Q7: warn, record a metric and
  continue when `tcp_port_rule = false`). The coordinator asks the human before the push.

### Task 15: Release (after the PR merges)

- [ ] **Step 1:** After the merge, wait for release-plz's `chore: release` PR. Check that it
  bumps `paigasus-helikon-tools` (expected 0.5.6 → 0.5.7) and the facade `paigasus-helikon`
  (expected 0.13.5 → 0.13.6, by the cascade). If release-plz gives other numbers, record them.
  Do not hand-bump: no core API changed, so the hand-bump rules of CLAUDE.md do not apply.
- [ ] **Step 2:** Watch the release PR's CI with the Checks API. An `audit` or `deny` failure
  only on that PR is a new advisory; fix it with a `chore(deps)` pin, as CLAUDE.md says. The
  human decides when to merge it.
- [ ] **Step 3:** After the merge, confirm both versions on crates.io
  (`cargo search paigasus-helikon-tools --limit 1`, `cargo search paigasus-helikon --limit 1`)
  and report them for core's bump, with the facade 0.12.0 → 0.13.x note of §11.
