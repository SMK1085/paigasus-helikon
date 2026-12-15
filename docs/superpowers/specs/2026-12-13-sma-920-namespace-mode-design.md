# SMA-920 — `OsSandboxBackend` namespace mode: a private network namespace, `pivot_root` and a listener relay

- **Linear:** SMA-920
- **Date:** 2026-12-13
- **Status:** Approved at Gate 1, 2026-12-13. Revision 2 (revision 1 was challenged, verdict:
  needs rework; revision 2 folds in every finding, §14). The answers to §13 are recorded there.
- **Changes during implementation:** §15. Where §15 differs from the text of §1 to §14, §15 is
  correct.
- **Source:** the paigasus-core credential egress proxy design, section 9.1 (also 9.2, 10.2,
  11.3, 11.4). Requirements 1 to 10 (§4) come from that section and from the issue. Where I
  found a real defect, I flag it in §3.1 and do not change the requirement silently.
- **ADR:** Helikon ADR-14 (Notion, "Tool sandboxing: pluggable ExecutionBackend; containment is
  orthogonal to approval"). This design keeps decisions 1 and 2. It narrows the consequence
  "Helikon owns the egress allow/deny policy": in namespace mode Helikon owns the
  **containment** (only loopback, one relayed listener), and the host owns the **policy** (the
  peer of the connector). Decided (Q4, §13): a one-line amendment to ADR-14 records this.

Notation: "my call" marks a decision I made without a stated requirement, with one line of reason.

## 1. Intent

The paigasus-core agent host will run the `Bash` tool for untrusted, prompt-injectable agents.
Each run must reach the network **only** through a credential-injecting egress proxy (a sidecar
in core). Today the Linux `OsSandboxBackend` has Landlock, a short seccomp deny-list and an
all-or-nothing network switch (`exec/os_sandbox.rs`). That cannot force traffic through a proxy:
Landlock limits TCP ports, not addresses, and seccomp cannot see `connect` destinations.

Namespace mode gives each command its own user, mount, network, PID, IPC and UTS namespaces. The
network namespace has only `lo`. The only way out is one TCP listener on `127.0.0.1:<port>`
inside that namespace. The worker (the host process, outside the sandbox) holds that listener
and relays each accepted connection to a stream that the host gives it. No process inside the
sandbox can reach any other address, any file of the worker, or any socket of the worker.

Helikon stays policy-free: it does not know about the sidecar, run registration or credentials.
It gets a **connector** (an async function that returns a connected `UnixStream`) from the host.

## 2. Goals, non-goals, anti-goals

### Goals

- G1. A namespace mode for the Linux `OsSandboxBackend` that meets requirements 1 to 9 (§4).
- G2. An init entry function that a host binary calls first in a **synchronous** `main`
  (requirement 5).
- G3. An async probe that runs the real init sequence and reports the first failed step and
  whether `/proc` is available (requirement 8).
- G4. `guarantees().network == Isolation::Proxied` in namespace mode (requirement 9).
- G5. A release of `paigasus-helikon-tools` and of the `paigasus-helikon` facade (requirement
  10), through the normal release-plz flow.
- G6. Each restriction has a Linux CI test that fails when the restriction is removed (§10.4).

### Non-goals

- N1. No egress policy in Helikon for this mode: no domain list, no TLS, no CA handling. The host
  supplies a CA bundle as an ordinary read-only file bind.
- N2. No cgroup. The only process cap is `RLIMIT_NPROC` in the user namespace of the command
  (§6, `max_processes`); memory and CPU use count against the pod (§12 R1).
- N3. No macOS or Windows namespace mode. The Seatbelt backend does not change.
- N4. No change to the existing Landlock-only mode, except the new `fixed_env` builder method
  (requirement 7), which both modes get.
- N5. No `/dev/shm`, no `/dev/pts`, no `/sys`. Tools that need them fail in the sandbox.
- N6. No state between commands except `/workspace`. `/tmp` is new for each command, and
  background jobs die when the command ends (PID 1 exits).
- N7. No UDP or DNS relay. Only TCP to the listener leaves the sandbox.

### Anti-goals (the design fails, even if it works, if one of these is true)

- A1. A process in the sandbox can open a TCP or UDP flow to any address other than the
  listener, or can reach any socket, file or terminal of the worker.
- A2. A setup step fails and the command still runs (fail-open). Every setup failure stops the
  command, and `run` returns an error.
- A3. A multi-threaded process does non-async-signal-safe work between `fork` and `exec`.
- A4. A test of a restriction passes when the restriction is removed.
- A5. Any fd other than 0, 1 and 2 reaches the command.
- A6. A sandbox outlives the `run()` call that started it (worker crash, future drop, timeout).

## 3. Constraints

- **Platform.** All new code is under `cfg(all(feature = "os-sandbox", target_os = "linux",
  any(target_arch = "x86_64", target_arch = "aarch64")))`, the gate of `exec/os_sandbox.rs`. The
  init entry function (§9.2) is the one exception: it compiles under `feature = "os-sandbox"` on
  every OS, so a host `main` needs no `cfg`.
- **Kernel floor: 5.13** (Landlock ABI 1, already the floor of this backend). That also gives
  `close_range` (5.9), `openat2` (5.6), `mount_setattr` (5.12), `pidfd_open` (5.3) and
  `pivot_root(".", ".")`.
- **Kernel features and fallbacks:**

  | Feature | Needed for | If missing |
  |---|---|---|
  | Unprivileged user namespaces | everything | fail closed; step `user_namespace` |
  | `kernel.apparmor_restrict_unprivileged_userns=0` (Ubuntu 23.10+) | caps inside the new user namespace | `unshare` succeeds, the first call that needs a capability gets `EPERM`; step `id_map` or `hostname` (corrected, §15) |
  | `user.max_user_namespaces > 0` (Bottlerocket) | `unshare` | fail closed; step `user_namespace` |
  | A new `proc` mount (`mount_too_revealing`) | `/proc` in the sandbox | continue without `/proc`; `proc_available = false` |
  | Landlock ABI ≥ 1 | filesystem rules | fail closed; step `landlock` |
  | Landlock ABI ≥ 4 | TCP connect rule | skip the rule; `tcp_port_rule = false` (Q7) |
  | Kernel ≥ 5.14 (ucounts `RLIMIT_NPROC` per user namespace) | `max_processes` counts only the sandbox; the limit of the worker can also apply (§15) | the limit counts every process of the outer uid; `nproc_scoped = false` |
  | `seccomp` filter mode | the syscall filter | fail closed; step `seccomp` |

- **Unprivileged user namespaces** are a deployment requirement. Core's runbook covers the pod
  (a `Localhost` seccomp profile and AppArmor). Helikon documents the kernel side in the crate
  README and the book.
- **Worker uid.** `build()` and the probe refuse a worker that runs as uid 0. My call: root is
  exempt from `RLIMIT_NPROC`, and a root-owned workspace makes every escape worse.
- **Host `main`.** The entry function must run before any thread starts. `#[tokio::main]` starts
  the runtime before the body runs, so it is incompatible: the host uses a sync `main` that calls
  the entry function and then builds its runtime. Core's agent-host `main` is sync already.
- **Dependencies.** No new crate. `libc` 0.2, `landlock` 0.4 (0.4.8 in the lock file; `AccessNet`
  and ABI up to V9), `seccompiler` 0.5 (0.5.0), `serde_json`, and the tokio features `net` and
  `io-util` (added to the `os-sandbox` feature). `cargo deny` sees no new crate and no new
  licence. My call: no `nix`/`rustix`/`caps` crate — `libc` covers every call, and a new crate is
  a new supply-chain edge in a security path.
- **Workspace rules.** MSRV 1.94; workspace inheritance; `missing_docs` on every new public item.
- **Multi-threaded worker.** The worker runs tokio. So the namespace work happens in a freshly
  executed, single-threaded process (the init), never in a `pre_exec` hook (A3).

### 3.1 Defects I found in the requirements (flagged, not silently changed)

- **D1. Landlock "read-only `/`" breaks writes to `/dev/null`.** Requirement 5 gives Landlock
  read-write only on `/workspace` and `/tmp`. Landlock checks `open(O_WRONLY)` on a character
  device as `WriteFile`, so `> /dev/null` fails with `EACCES`. Decided (Q1): `WriteFile` only on
  `/dev/null` and `/dev/zero`; **not** on `/dev/tty` (§6, B2 class).
- **D2. "Only `lo` exists" can be false on a normal host.** With the `ipip`, `sit`, `ip6_tunnel`
  or `ip_gre` modules loaded, the kernel adds `tunl0`, `sit0`, `ip6tnl0` or `gre0` (down, no
  address) to every new network namespace. Decided (Q2): "only `lo`" means "`lo` is up, no other
  interface is up, no other interface has an address". The probe asserts that and lists the down
  devices.
- **D3. The `/proc` mount must happen before `pivot_root`.** The kernel accepts a new `proc` mount
  in a user namespace only if a fully visible `proc` is already in the mount namespace
  (`mount_too_revealing`). After the old root is detached, none is left. An ordering fact.
- **D4. `PR_SET_DUMPABLE 0` must come after the id-map writes.** Requirement 5 lists dumpable
  first. A non-dumpable process's `/proc/self/{setgroups,uid_map,gid_map}` are owned by the
  global root, which the new user namespace does not map, so the writes get `EACCES` on every
  host. runc's `nsexec` resets dumpable around the same write. Order here: `unshare` → maps →
  dumpable 0 → fork. **The first plan task measures this with a small test** before any other
  code.
- **D5. `close_range(3, ~0)` applies to the command, not to PID 1.** PID 1 must keep the status
  pipe until the command ends. The command child calls `close_range(3, ~0U, 0)` right before
  `execve`, so the command sees exactly fds 0, 1, 2. PID 1 closes every other fd.

## 4. Requirements (binding, from the issue)

1. New user, mount, network, PID, IPC and UTS namespaces for each command. Inside, uid and gid
   1000, mapped to the outer uid and gid of the worker. `setgroups` denied.
2. Mounts: `MS_REC|MS_PRIVATE` first. The root filesystem directory read-only as the new root;
   the run workspace read-write at `/workspace`; the CA bundle read-only; `tmpfs` at `/tmp` with
   `size=` (default 256 MiB); a minimal `/dev` (`null`, `zero`, `random`, `urandom`, `tty`).
   `pivot_root`, then `umount2(old_root, MNT_DETACH)`. Nothing else from the outer filesystem.
3. A new `proc` for the new PID namespace; if refused, continue without; never bind the
   container's `/proc`.
4. Only `lo`, up. The init makes a TCP listener on `127.0.0.1:<port>` (no `SO_REUSEPORT`) and
   sends its fd to the worker over a socket pair (`SCM_RIGHTS`). The worker accepts and relays to
   a host connector. Exactly one fd, refuse `MSG_CTRUNC`, check `SO_ACCEPTCONN`, `AF_INET`,
   `SOCK_STREAM`, close the socket pair after the fd. A cap on relayed connections; no accept at
   the cap. Idle connections close after 60 s. The listener closes when the command ends. No
   forwarder process in the sandbox.
5. Init: empty env; PID 1 of the new PID namespace; `PR_SET_DUMPABLE 0`; `close_range(3, ~0)`;
   drop all capability sets; `no_new_privs`; Landlock; seccomp; start the command and reap
   children. The init is the host binary executed again with `__helikon-sandbox-init`.
6. A seccomp allow-list (§7.3).
7. Fixed env vars for each backend (a new builder method). The host builds one backend for each
   run.
8. The probe (§8).
9. `guarantees().network == Isolation::Proxied`.
10. A new release of `paigasus-helikon-tools` and the facade.

## 5. Approaches

### 5.1 How the namespaces are made

| Approach | Tradeoffs | Decision |
|---|---|---|
| **(a) Spawn the init (re-exec of the host binary) through the shared spawn path; the init calls `unshare(all six)`, writes its own id maps, then `fork`s; the child is PID 1** | Reuses `spawn_capped` (timeout kill, output caps, `env_clear`). All namespace work runs single-threaded after `exec`, so ordinary Rust is safe. Costs one extra process (stage 1) outside the PID namespace. | **Recommended** |
| (b) Raw `clone(CLONE_NEW*)` from the worker, then `exec` the init in the child | Saves one process. But the child is a copy of a multi-threaded process; tokio's `Child` cannot track it, so timeout, reaping and capture must be rewritten around a pidfd. | Rejected: more unsafe code, no security gain |
| (c) Wrap `bubblewrap` | Mature. But an outside binary in the image, a raw BPF blob anyway, and the fd relay is still ours. | Rejected |

### 5.2 Where the relay runs

| Approach | Tradeoffs | Decision |
|---|---|---|
| **(i) Tokio tasks in the worker** | The fd becomes a `tokio::net::TcpListener`; one accept task; one task per connection; a `Semaphore` for the cap; cancel by dropping a `JoinSet`. | **Recommended** |
| (ii) A dedicated OS thread | Independent of the host runtime, but the connector is `async`, so it needs a runtime anyway. | Rejected |
| (iii) A forwarder in the sandbox | Forbidden by requirement 4. | Rejected |

### 5.3 How the new root is built

| Approach | Tradeoffs | Decision |
|---|---|---|
| **(α) Bind `rootfs_dir` onto itself (`MS_BIND \| MS_REC`), then make the whole tree read-only with `mount_setattr(AT_RECURSIVE)`; the mount points must exist in the image** | One root mount; sub-mounts of the image are read-only too. The image must contain the mount points; `build()` checks them. | **Recommended** (my call: fewest mounts; core owns the default image) |
| (β) A `tmpfs` root with a bind for each top-level entry of `rootfs_dir` | Works with any image, but a file bind inside `/etc` still needs a mount point in the read-only `/etc`, and it adds one mount per entry. | Rejected |

## 6. The init sequence

**Worker, in `run()`** (all of it inside one `tokio::time::timeout(cfg.timeout)`; my call: one
deadline for the user):

1. Reject before spawn: a command with a NUL byte or longer than `MAX_ARG_STRLEN - 1` (131071
   bytes; `execve` would get `E2BIG`); a fixed-env name or value with a NUL byte.
2. `socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC)` (control). `pipe2(O_CLOEXEC)` (lifeline: the
   worker keeps the write end; it closes only when the worker process dies or the run ends).
3. Spawn `<init_program> __helikon-sandbox-init` through the shared spawn path (§9.4): empty
   environment, stdin `/dev/null`, stdout and stderr piped. In namespace mode the `pre_exec` hook
   calls `setsid()` and **no** `process_group(0)` is set: the sandbox gets a new session with no
   controlling terminal, and `pgid == pid`, so `kill_process_group` still works. The hook also
   moves the control end to fd 3 and the lifeline read end to fd 4 (async-signal-safe `dup2`; if
   the fd already has the target number, clear `FD_CLOEXEC` with `fcntl` instead, because `dup2`
   to itself does nothing).
4. A **drop guard** owns the child from here: on any early return, error or future drop it sends
   `SIGKILL` to the process group and closes the lifeline (A6).
5. Read the stage 1 `Hello` frame (magic and protocol version); then write one `Config` frame
   (§6.3). A host binary that forgot the entry function never sends `Hello`; the worker fails at
   step `init_hello` when the deadline or EOF arrives.
6. Read frames until `Ready` (with the listener fd) or `Failed`, or EOF (step `init_exited`).
7. On `Ready`: check the fd (§7.1). Pass → send the one-byte `Go` frame, close the control socket,
   start the relay (§7.2). Fail → kill the group (the command never started).
8. Wait for the init to exit. Then stop the relay: drop the listener, abort every connection task.

**Stage 1 (outside the new PID namespace, single-threaded):**

1. Exit 125 with one stderr line if `getauxval(AT_SECURE) != 0` (a setuid or file-capability host
   binary), if `argv[1]` is not `__helikon-sandbox-init`, or if fd 3 is not an `AF_UNIX`
   `SOCK_STREAM` socket.
2. `setrlimit(RLIMIT_CORE, 0)`. Send `Hello`. Read `Config`; refuse another protocol version.
3. `unshare(CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEWNET | CLONE_NEWIPC | CLONE_NEWUTS |
   CLONE_NEWPID)`. `EINVAL` usually means a thread was started before the entry function; the
   detail says so.
4. Write `deny` to `/proc/self/setgroups`, then `1000 <outer uid> 1` to `uid_map` and
   `1000 <outer gid> 1` to `gid_map` (outer ids from the config, checked against its own ids).
5. `prctl(PR_SET_DUMPABLE, 0)` (D4).
6. `pipe2(O_CLOEXEC)` (status); `fork()`. The child is stage 2 and PID 1.
7. Close its copies of fd 3 and the status write end. `pidfd_open(stage2)`. **No**
   `PR_SET_PDEATHSIG` in stage 1: it fires when the spawning worker **thread** exits, and tokio
   blocking threads exit while the command runs.
8. `poll` the lifeline (fd 4) and the pidfd. Lifeline EOF (the worker is gone) → `SIGKILL` stage 2,
   then exit. Stage 2 exits → read the status record.
9. Validate the record: `kind` 0 with code 0..=255 → `exit(code)`; `kind` 1 with signal 1..=64,
   not `SIGSTOP`, `SIGTSTP`, `SIGTTIN` or `SIGTTOU` → reset the handler and `raise(sig)` (the
   worker sees `exit_code = None`, as the `ExecOutput` contract needs). Anything else → exit 125.
   No record (PID 1 was killed) → `raise(SIGKILL)`.

**Stage 2 (PID 1 of the new PID namespace).** The order, and why:

| # | Step | Why here |
|---|---|---|
| 1 | Close the status pipe read end. `prctl(PR_SET_PDEATHSIG, SIGKILL)`. Write one start byte to the status pipe (`SIGPIPE` ignored); `EPIPE` → stage 1 is gone → exit | Stage 1 is single-threaded, so `PDEATHSIG` is exact here. The read end must be closed first, or the `EPIPE` check can never fire. `getppid()` is 0 for PID 1, so it cannot be used |
| 2 | `sethostname("sandbox")` | UTS namespace; my call: the pod hostname names the worker |
| 3 | `mount(NULL, "/", NULL, MS_REC \| MS_PRIVATE)` | Requirement 2: before any other mount |
| 4 | Bind `rootfs_dir` onto itself (`MS_BIND \| MS_REC`). **Then** open `rootfs_fd` (`O_PATH \| O_DIRECTORY \| O_NOFOLLOW`). Then `mount_setattr(rootfs_fd, "", AT_EMPTY_PATH \| AT_RECURSIVE, MOUNT_ATTR_RDONLY \| MOUNT_ATTR_NOSUID \| MOUNT_ATTR_NODEV)` | An fd opened before the bind refers to the lower mount; mounts made through it would land under the bind. The recursive attribute makes the image **and its own sub-mounts** read-only; it runs before steps 5 to 10, so the writable mounts added later are not touched |
| 5 | Open each mount target with `openat2(rootfs_fd, path, RESOLVE_BENEATH \| RESOLVE_NO_SYMLINKS)` and mount onto `/proc/self/fd/<n>` | A symlink in the image cannot redirect a mount to an outer path |
| 6 | Workspace read-write at `/workspace` (`MS_NOSUID \| MS_NODEV`) | Requirement 2 |
| 7 | Each `bind_ro_file`: bind, then remount `MS_RDONLY \| MS_NOSUID \| MS_NODEV` | Requirement 2, core §9.2 |
| 8 | `tmpfs` at `/tmp`: `size=<tmp_size_bytes>,nr_inodes=<n>,mode=1777`, `MS_NOSUID \| MS_NODEV`; `n = max(1024, tmp_size_bytes / 16 KiB)` | Requirement 2; my call: an inode cap stops a million empty files from using kernel memory outside `size=` |
| 9 | `tmpfs` at `/dev` (`size=64k,mode=0755`, `MS_NOSUID \| MS_NOEXEC`); empty files `null`, `zero`, `random`, `urandom`, `tty`; bind the outer device nodes onto them; symlinks `fd`, `stdin`, `stdout`, `stderr` to `/proc/self/fd…`; remount the `/dev` tmpfs read-only | `mknod` is not allowed in a user namespace. My call: the symlinks are not outer binds. `/dev/tty` gives `ENXIO`, because the session has no controlling terminal (worker step 3) |
| 10 | New `proc` at `/proc` (`MS_NOSUID \| MS_NODEV \| MS_NOEXEC`). `EPERM`/`EACCES` → `proc_available = false`, continue | Requirement 3; before the pivot (D3) |
| 11 | Check with `fstatvfs(rootfs_fd)` that `ST_RDONLY` is set | Fail closed if step 4's attribute did not apply |
| 12 | `fchdir(rootfs_fd)`; `pivot_root(".", ".")`; `umount2(".", MNT_DETACH)`; `chdir("/")` | Requirement 2; the `"."`/`"."` form needs no `old_root` directory in the read-only image |
| 13 | Bring `lo` up: `ioctl(SIOCGIFFLAGS/SIOCSIFFLAGS)` on an `AF_INET` socket | Requirement 4; no netlink |
| 14 | Listener: `socket(AF_INET, SOCK_STREAM \| SOCK_CLOEXEC)`, no `SO_REUSEPORT`, `bind(127.0.0.1:<port>)`, `listen(backlog = max_relay_connections)` | Requirement 4 |
| 15 | `chdir("/workspace")` | The command's working directory |
| 16 | Arrange fds with `dup3(.., O_CLOEXEC)`: control → 3, listener → 4, status write end → 5; `close_range(6, ~0U, 0)` | Every kept fd is `CLOEXEC`; D5 |
| 17 | Drop capabilities: `PR_CAPBSET_DROP` for 0..=last (probe with `PR_CAPBSET_READ` until `EINVAL`; `/proc` may be absent); `PR_CAP_AMBIENT_CLEAR_ALL`; `capset` with zero effective, permitted, inheritable | Requirement 5. Bounding first: it needs `CAP_SETPCAP`, which `capset` removes |
| 18 | `prctl(PR_SET_NO_NEW_PRIVS, 1)` | Requirement 5 |
| 19 | Landlock (§6.1) | Requirement 5 |
| 20 | Seccomp: install filter A, then filter B (§7.3). **The order is load-bearing** | Requirement 6; last, because it forbids `mount` |
| 21 | Send `Ready` with the listener fd (§6.3); close fd 4 | My call: `Ready` means "the sandbox is complete"; one frame reports success or the failed step |
| 22 | Wait for the one-byte `Go` frame on fd 3; then close fd 3. EOF or any other byte → exit 125 | The command starts only after the worker accepted the fd (worker step 7) |
| 23 | `fork`; the child resets signal dispositions and the mask, sets `RLIMIT_NPROC = max_processes` and the `ResourceLimits` with `setrlimit`, calls `close_range(3, ~0U, 0)`, then `execve("/bin/sh", ["sh", "-c", cmd], fixed_env)`. If `fork` or `execve` fails: one line on stderr, `_exit(127)` | Requirement 5. Rlimits in the command child, not in PID 1 (PID 1 must not be limited by the command's `RLIMIT_CPU`) |
| 24 | PID 1 loop: `waitpid(-1)`, reap every child; when the command child ends, write the status record to fd 5 and `_exit` | When PID 1 exits, the kernel kills every process in the namespace |

A failure in a stage 2 step before 21 sends `Failed { step, errno, detail }` and exits 125. Stage 1
also reports its own steps. The worker turns `Failed` into `Err(ToolError::Other(..))` that wraps
a typed `NamespaceSetupError` (§9.1).

**Timeout.** Unchanged: `SIGSTOP` then `SIGKILL` to the process group (`pgid` = stage 1). Stage 1
and PID 1 are in it. `SIGKILL` to PID 1 kills the whole PID namespace, also processes that left
the group. If stage 1 dies first, `PDEATHSIG` kills PID 1.

### 6.1 Landlock in namespace mode

- `CompatLevel::BestEffort` above the ABI 1 floor, but **fail closed** unless the status is
  `FullyEnforced` for the rights that the detected ABI supports.
- Handled: `AccessFs::from_all(abi)`. Rules:
  - `/`: `from_read` (read file, read dir, execute).
  - `/workspace` and `/tmp`: every right **except** `MakeFifo`, `MakeSock`, `MakeChar` and
    `MakeBlock`. A FIFO in `/workspace` would block the worker's `Read` tool (`read.rs:77`).
  - `/dev/null` and `/dev/zero`: `WriteFile` only (D1, Q1). Nothing for `/dev/tty`.
- ABI ≥ 4: handle `AccessNet::ConnectTcp`; one rule `NetPort(listener_port, ConnectTcp)`.
  `BindTcp` is not handled. My call: a local server inside the sandbox harms nothing.
- The rules are built after the pivot, so the paths are the sandbox paths.

### 6.2 Exit status record

Stage 2 writes `[kind: u8, value: i32]`: `kind 0` = exit code, `kind 1` = signal. Stage 1
validates it (stage 1 step 9).

### 6.3 Frames on the control socket

`u32` big-endian length, then a UTF-8 JSON body, at most 4 MiB. The worker reads with `recvmsg`
and `MSG_CMSG_CLOEXEC` only.

- Init → worker, first: `Hello { magic: "helikon-sandbox-init", protocol: 1 }`.
- Worker → init, once: `Config { protocol: 1, command, fixed_env, rootfs_dir, workspace,
  file_binds, tmp_size_bytes, listener_port, max_relay_connections, max_processes, rlimits,
  outer_uid, outer_gid, probe: Option<ProbeParams> }`. Paths and env names and values are
  **byte arrays** (`Vec<u8>`), never lossy strings, so non-UTF-8 values pass unchanged.
- Init → worker, once: `Ready { proc_available, landlock_abi, tcp_port_rule, nproc_scoped }`
  with the listener fd on the **first byte** of the frame, or `Failed { step, errno, detail }`.
- Worker → init, once: `Go` (one byte, not JSON).
- A control message on another byte, on another frame, or of another type is a protocol error:
  the worker closes every fd it received and fails the command (step `protocol`).

## 7. The relay and the seccomp policy

### 7.1 Receiving the listener fd

Threat model: the init is our code, and these checks are defence in depth against an init bug or
a wrong host binary, not against code in the sandbox (no command runs before `Go`). The worker
accepts the fd only if all of these hold, else it closes every received fd and fails at step
`fd_handoff`:

- `recvmsg` flags have no `MSG_CTRUNC`; exactly one `cmsghdr`, `SOL_SOCKET`/`SCM_RIGHTS`,
  `cmsg_len == CMSG_LEN(sizeof(int))`.
- `SO_ACCEPTCONN == 1`, `SO_DOMAIN == AF_INET`, `SO_TYPE == SOCK_STREAM`,
  `SO_PROTOCOL == IPPROTO_TCP`, `SO_REUSEPORT == 0`.
- `getsockname` is `127.0.0.1:<listener_port>`.

Then the worker sends `Go`, closes the control socket (requirement 4), sets the fd
non-blocking and puts it in a `tokio::io::unix::AsyncFd` (§7.2).

### 7.2 Relay rules

- **Connector.** `Arc<dyn RelayConnector>` (§9.1). One `connect()` for each accepted connection,
  bounded by 10 s (my call: a hung sidecar must not hold a slot). On error or timeout the inbound
  connection closes and a `warn` goes to target `paigasus::tools::exec`.
- **Cap.** One `tokio::sync::Semaphore` with `max_relay_connections` permits for each
  **backend** (one backend for each run), shared by all commands of that backend; a backend can
  run two commands at once (Q6). A permit counts only a **relayed connection**: an idle accept
  loop holds no permit (Q6). The listener is a non-blocking socket in a
  `tokio::io::unix::AsyncFd`. The loop is: wait until the listener is readable (no permit held);
  take a permit; then a non-blocking `accept` through `try_io`. `WouldBlock` (another wake-up took
  the connection, or a spurious wake-up) → give the permit back and wait again. So at the cap the
  loop does not accept, and new connections wait in the kernel backlog. While a loop waits for a
  permit, it holds none.
- **Cost.** Each relayed connection uses 2 worker fds (the accepted TCP socket and the
  `UnixStream`). On `EMFILE`/`ENFILE` the accept loop backs off for 100 ms and does not spin.
- **Rate.** No connect-rate limit: at most `max_relay_connections` connections are open at once,
  and the peer (the sidecar) has its own limits. Documented as a residual (§12 R8).
- **Idle timeout.** A connection closes when no byte moves in either direction for
  `relay_idle_timeout` (default 60 s). A small copy loop sets one deadline that covers both reads
  and **blocked writes** (a peer that stops reading also counts as idle). Half-close is forwarded.
- **End.** When the init exits, the worker drops the listener and aborts the `JoinSet`. Each task
  holds its permit, so the permits return.

### 7.3 Seccomp: two stacked filters

`seccompiler` 0.5 has one match action for each filter, and it already kills on a non-native
`arch` (`build_arch_validation_sequence` returns `SECCOMP_RET_KILL_PROCESS`). x32 shares
`AUDIT_ARCH_X86_64`, so `seccompiler` cannot express "kill on `nr >= 0x40000000`". The kernel
runs every filter and keeps the most restrictive action (`KILL_PROCESS` > `ERRNO` > `ALLOW`). For
two `ERRNO` results the **last-installed** filter wins, and its `SECCOMP_RET_DATA` (the errno) is
returned. So B must be installed **after** A; this order is load-bearing.

- **Filter A (`seccompiler`, the allow-list).** Mismatch `Errno(EPERM)`, match `Allow`, native
  arch. Rules:
  - The moby default syscalls that have **no** capability gate, for this arch, minus the denied
    set. My call: the capability-gated groups are left out; the sandbox has no capability.
  - `clone`: only when `arg0 & CLONE_NEW_MASK == 0` (`MaskedEq`); the mask is `CLONE_NEWNS |
    CLONE_NEWUTS | CLONE_NEWIPC | CLONE_NEWUSER | CLONE_NEWPID | CLONE_NEWNET | CLONE_NEWCGROUP |
    CLONE_NEWTIME`. The flags are `arg0` on both arches.
  - `clone3` is **not** in A (A gives `EPERM`; B overrides with `ENOSYS`).
  - `socket`: `AF_UNIX` with type (`arg1 & 0xf`) `SOCK_STREAM`, `SOCK_DGRAM` or `SOCK_SEQPACKET`
    and protocol 0; `AF_INET`/`AF_INET6` with `SOCK_STREAM` and protocol 0 or `IPPROTO_TCP`, or
    `SOCK_DGRAM` and protocol 0 or `IPPROTO_UDP`. My call: `SOCK_SEQPACKET` for `AF_UNIX` only;
    some tools use it locally and it cannot leave the namespace.
  - `ioctl`: allowed unless `arg1` (compared as `Dword`, the low 32 bits) is `TIOCSTI` or
    `TIOCLINUX`.
  - `personality`: the moby argument values only.
  - **Denied (never in the list):** `unshare`, `setns`, `mount`, `umount2`, `pivot_root`,
    `chroot`, `open_tree`, `move_mount`, `fsopen`, `fsconfig`, `fsmount`, `fspick`,
    `mount_setattr`, `io_uring_setup`, `io_uring_enter`, `io_uring_register`,
    `process_vm_readv`, `process_vm_writev`, `pidfd_getfd`, `userfaultfd`, `keyctl`, `add_key`,
    `request_key`, `bpf`, `perf_event_open`, `ptrace`, `kexec_load`, `kexec_file_load`.
- **Filter B (hand-assembled, about 10 BPF instructions).** Load `arch`; not native → kill. Load
  `nr`; on x86_64 `nr >= 0x40000000` → `KILL_PROCESS`; `nr == SYS_clone3` → `ERRNO(ENOSYS)`;
  `nr > MAX_KNOWN_NR` (the highest number in A's table) → `ERRNO(ENOSYS)`, so a syscall newer
  than the table gets the answer that libc fallbacks expect; else `ALLOW`.
- **The list as code.** A `const` table built by a macro over `libc::SYS_*` names, with
  x86_64-only and aarch64-only sub-lists. A vendored copy of the moby profile names (provenance
  header: upstream commit and date) is in `tests/fixtures/`. A unit test checks: table = moby
  unconditional set − denied set, for each arch; no denied name is in the table.
- Both filters are compiled in stage 2 before step 17 (a fresh single-threaded process).

## 8. The probe

`probe_namespace_mode(params) -> NamespaceProbeReport` is a free function. It runs the real path:
the same spawn, the same stages, steps 1 to 22, with `Config.probe` set. It does not use a host
connector: the relay goes to an internal echo stream, so the host can probe at startup. The
scratch workspace and the canary are new temporary entries that the probe deletes; the canary is
a file in the **parent directory of the scratch workspace** (an outer path close to a bound one).

Instead of step 23's command, PID 1 runs these checks **in the final restricted state**, then
ends with a real `execve("/bin/sh", ["sh", "-c", "exit 0"])` in a child, so the image's shell
and the exec path are proven too:

| Step | Check | Pass |
|---|---|---|
| `check_loopback_only` | `SIOCGIFNAME` over index 1..=64; `SIOCGIFFLAGS` and `SIOCGIFADDR` on each | `lo` up; no other interface up or with an address (D2) |
| `check_public_unreachable` | non-blocking `connect(192.0.2.1:<port>)`, 2 s deadline | `ENETUNREACH` |
| `check_other_port_denied` | ABI ≥ 4 only: `connect(127.0.0.1:<other>)`, `other = port + 1`, or `port - 1` when `port == 65535` | `EACCES` |
| `check_outer_path_hidden` | `stat(<canary>)` | `ENOENT` |
| `check_root_read_only` | `open("/probe-<nonce>", O_CREAT \| O_WRONLY)` | exactly `EROFS` |
| `check_landlock_fs` | `open("/dev/urandom", O_WRONLY)` (the mount allows it) | `EACCES` |
| `check_clone_newuser_denied` | raw `clone(CLONE_NEWUSER \| SIGCHLD)`; a 0 return in the child → `_exit(0)` | `EPERM` |
| `check_unshare_denied` | `unshare(CLONE_NEWUSER)` (no caps needed, so only seccomp can stop it) | `EPERM` |
| `check_clone3_enosys` | raw `clone3` with a zeroed `clone_args`; a 0 return → `_exit(0)` | `ENOSYS` |
| `check_relay_round_trip` | connect to `127.0.0.1:<port>`, send a 16-byte nonce, read it back | same bytes |
| `check_exec` | child `execve("/bin/sh", ["sh","-c","exit 0"])` | exit 0 |

PID 1 writes the result as one JSON line on its stdout, which the worker already captures. The
first failure ends the probe. My call: the control socket keeps the same life as in a normal run.

```rust
#[non_exhaustive]
pub struct NamespaceProbeParams { pub rootfs_dir: PathBuf, pub init_program: Option<PathBuf>,
                                  pub listener_port: u16 }   // NamespaceProbeParams::new(rootfs_dir)

#[non_exhaustive]
pub struct NamespaceProbeReport {
    pub outcome: Result<(), ProbeFailure>,  // Ok, or the first failed step
    pub proc_available: Option<bool>,       // None if the probe failed before the /proc step
    pub landlock_abi: Option<u8>,
    pub tcp_port_rule: bool,                // Landlock ABI >= 4
    pub nproc_scoped: bool,                 // kernel >= 5.14
    pub down_interfaces: Vec<String>,       // D2
}

#[non_exhaustive]
pub struct ProbeFailure { pub step: SandboxStep, pub errno: Option<i32>, pub detail: String }
```

## 9. Public API

All in `paigasus_helikon_tools` (crate root, next to `OsSandboxBackend`), so in the facade as
`paigasus_helikon::tools::…` with the existing `tools-os-sandbox` feature.

### 9.1 Types

```rust
// Linux, x86_64/aarch64, feature os-sandbox.
impl OsSandboxBackend {
    pub fn namespaced(workspace: Sandbox, rootfs_dir: impl Into<PathBuf>) -> NamespaceBuilder;
}

impl NamespaceBuilder {
    pub fn connector(self, c: Arc<dyn RelayConnector>) -> Self;     // required for build()
    pub fn fixed_env<I, K, V>(self, vars: I) -> Self                // requirement 7
        where I: IntoIterator<Item = (K, V)>, K: Into<OsString>, V: Into<OsString>;
    pub fn bind_ro_file(self, src: impl Into<PathBuf>, dst: impl Into<PathBuf>) -> Self;
    pub fn tmp_size_bytes(self, n: u64) -> Self;                    // default 256 MiB
    pub fn listener_port(self, port: u16) -> Self;                  // default 3128
    pub fn max_relay_connections(self, n: usize) -> Self;           // default 64, 1..=1024
    pub fn relay_idle_timeout(self, d: Duration) -> Self;           // default 60 s
    pub fn max_processes(self, n: u64) -> Self;                     // default 512, RLIMIT_NPROC
    pub fn timeout(self, d: Duration) -> Self;                      // as today
    pub fn max_output_bytes(self, n: usize) -> Self;                // as today
    pub fn rlimits(self, l: ResourceLimits) -> Self;                // as today
    pub fn init_program(self, path: impl Into<PathBuf>) -> Self;    // default /proc/self/exe
    pub fn build(self) -> Result<Arc<dyn ExecutionBackend>, OsSandboxError>;
}

pub async fn probe_namespace_mode(params: NamespaceProbeParams) -> NamespaceProbeReport;

pub trait RelayConnector: Send + Sync + 'static {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<tokio::net::UnixStream>> + Send>>;
}
// blanket impl for Fn() -> impl Future<Output = io::Result<UnixStream>> + Send + 'static

#[non_exhaustive] pub enum SandboxStep { /* snake_case Display: init_hello, user_namespace,
    id_map, mount_propagation, root_bind, root_read_only, workspace_bind, file_bind, tmp, dev,
    proc, pivot_root, detach_old_root, loopback, listener, close_fds, drop_caps, no_new_privs,
    landlock, seccomp, fd_handoff, go, init_exited, protocol, and the check_* steps of §8 */ }

/// Inside ToolError::Other when setup fails in run(). Display shows the step only.
#[derive(Debug, thiserror::Error)]
#[error("namespace sandbox setup failed at {step}")]
#[non_exhaustive]
pub struct NamespaceSetupError { pub step: SandboxStep, pub errno: Option<i32>, pub detail: String }

// OsSandboxError (already #[non_exhaustive]) gains Config(String).
// The Landlock-mode builder gets fixed_env too (requirement 7).
```

- **What the model sees.** `Display` of `NamespaceSetupError` is only the step name. The backend
  logs `detail` and `errno` at `warn` on `paigasus::tools::exec`; it may hold host paths.
- **`max_processes` is a builder method, not a `ResourceLimits` field.** `ResourceLimits` is not
  `#[non_exhaustive]` (`exec/mod.rs:263`), so a new field would break struct-literal users.
- **Fixed env.** Landlock mode: set after the allowlist vars, and they override. Namespace mode:
  the command gets **only** the fixed vars; there is no `env_allowlist`. My call: an outer
  `PATH` names outer paths, and an outer value is a leak path.
- **guarantees()**: `filesystem: OsKernel`, `network: Proxied`, `syscalls: OsKernel`,
  `label: "os-sandbox (namespaces+landlock+seccomp, proxied)"`.
- **`Isolation::Proxied` doc.** Add: in namespace mode the L3/L4 default-deny is enforced by the
  backend (a private network namespace with only `lo`); the domain policy is the connector peer's,
  which Helikon cannot verify. Decided (Q4): no new `Isolation` variant now. The rustdoc, the
  tools README and the book state the difference between a **backend-enforced** network namespace
  (this mode) and forkd's **operator-attested** one.
- **Concurrency.** `run()` may be called concurrently on one backend (Q6: parallel tool calls);
  each call has its own namespaces and listener, and all share the backend's semaphore. An idle
  accept loop holds no permit (§7.2).

### 9.2 The init entry function

```rust
pub const SANDBOX_INIT_ARG: &str = "__helikon-sandbox-init";

/// Call this first in a synchronous `main`, before any thread or runtime starts.
/// If argv[1] is SANDBOX_INIT_ARG, it runs the sandbox init and never returns.
/// Otherwise it returns at once. Off Linux, if the argument is present, it exits 125.
pub fn run_sandbox_init_if_requested();
```

Compiled under `feature = "os-sandbox"` on every OS. Anyone can start the host binary with the
argument, but the init runs with the caller's rights, refuses a setuid start (`AT_SECURE`), and
needs a valid control socket on fd 3, so it gives no new power.

### 9.3 `build()` checks (fail closed, `OsSandboxError::Config` or `Unsupported`)

- `connector` is set; the worker uid is not 0.
- `rootfs_dir` is absolute, an existing directory, **not `/`**, and does not equal or contain the
  workspace, a `bind_ro_file` source or the init program (compared after `canonicalize`). The
  README says: put no socket and no run data under `rootfs_dir`.
- Every mount point exists in `rootfs_dir` with the right type, resolved with
  `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`: directories `workspace`, `tmp`, `dev`, `proc`; a regular
  file for each `bind_ro_file` destination; each source is a regular file.
- `tmp_size_bytes > 0`; `max_relay_connections` in 1..=1024; `relay_idle_timeout > 0`;
  `listener_port != 0`; `max_processes > 0`; the init program is an executable file.
- Landlock ABI ≥ 1 (the existing `probe_landlock`).
- `build()` starts no namespace. My call: it is sync and runs once per run; the host probes once
  at startup.

### 9.4 Internal change

`spawn_capped` gets a variant that takes a pre-built `tokio::process::Command` (no `sh -c`), a
flag for `setsid` instead of `process_group(0)`, a hook after spawn (frames and relay, inside the
same timeout as the wait), and a hook after the wait (stop the relay). The drop guard (worker
step 4) lives in this variant. The host and Landlock backends keep their behaviour. Not public.

## 10. Test strategy

### 10.1 Unit tests (every Linux leg, no namespaces needed)

- The seccomp table against the vendored moby fixture (§7.3). A small BPF interpreter in the test
  runs A and B together with the kernel's combine rule: arch mismatch → kill;
  `0x40000000 | SYS_getpid` → kill on x86_64; `SYS_clone3` → A says `EPERM`, B says `ENOSYS`,
  result `ENOSYS`; a number above `MAX_KNOWN_NR` → `ENOSYS`; `ioctl(TIOCSTI)` → `EPERM`;
  `ioctl(0xffffffff00000000 | TIOCSTI)` → `EPERM` (the `Dword` compare); `SYS_read` → allow.
- Frames: encode, decode, the 4 MiB limit, a stray control message, a wrong protocol version.
- The fd check (§7.1) with real sockets: a listening TCP socket passes; UDP, a non-listening TCP
  socket, an `AF_INET6` listener, an `SO_REUSEPORT` listener, two fds and a truncated control
  buffer each fail, and no received fd stays open.
- The relay over a plain host `TcpListener`: the cap, idle close (also with a peer that stops
  reading), connector error, half-close, `EMFILE` back-off, stop. Two accept loops share one
  semaphore of size 1: with both loops idle, a connection to either listener is relayed at once
  (an idle accept loop holds no permit, Q6).
- The status-record validation of stage 1 (every invalid kind, code and signal).
- `build()` checks: each `Config` error case, including `rootfs_dir = "/"` and overlaps.

### 10.2 Linux integration tests (namespaces)

- `crates/paigasus-helikon-tools/tests/os_sandbox_ns.rs` with `harness = false` and
  `required-features = ["os-sandbox"]`. Its `main` calls `run_sandbox_init_if_requested()` first,
  then dispatches `__hostile <check>` (the hostile helper), then runs the tests with a small
  runner. My call: this gives the test a host binary that can be the init, used as a host would.
- **First test (plan task 1, D4):** a minimal `unshare` + map write + dumpable order test that
  fails with the revision 1 order and passes with the new one.
- **Root filesystem.** `scripts/make-test-rootfs.sh` (CI, `sudo`) makes a directory with read-only
  binds of the host's `/usr` and `/etc`, the merged-usr symlinks (`bin`, `sbin`, `lib`, `lib64`),
  empty `workspace`, `tmp`, `dev`, `proc`, a writable `helper/` directory and a CA target file.
  The tests copy their executable to `helper/hostile`. The path is in `HELIKON_TEST_ROOTFS`.
- **Skip rule.** Without `HELIKON_TEST_ROOTFS`, or when the probe fails at `user_namespace` or
  `mount_propagation`, the tests print `SKIP: …`. With `HELIKON_REQUIRE_NAMESPACES=1` they fail
  instead, and they also require `tcp_port_rule = true` and `nproc_scoped = true`.
- **Tests:** the probe passes with `proc_available = true`; output, exit code and `timed_out`
  follow the `ExecOutput` contract; a signal death gives `exit_code = None`; a timeout kills a
  background `sleep` that called `setsid`; dropping the `run()` future kills the sandbox (A6); a
  file written in `/workspace` is visible outside with the worker's uid; `/tmp` is empty at the
  start of each command and full at `tmp_size_bytes`; the env is exactly the fixed env; `id`
  prints uid and gid 1000 (supplementary groups show as 65534); the hostile helper does a TCP
  round trip through the relay to a test connector.

### 10.3 CI

- The ubuntu legs of the `test` job get, guarded by `runner.os == 'Linux'`:
  `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`,
  `sudo scripts/make-test-rootfs.sh "$RUNNER_TEMP/rootfs"`, and a **separate step**
  `cargo test -p paigasus-helikon-tools --all-features --test os_sandbox_ns` with
  `HELIKON_REQUIRE_NAMESPACES=1` and `HELIKON_TEST_ROOTFS`. Neither env name starts with `CARGO_`
  or `RUST`, so the rust-cache key and `check-cargo-profile-env-sync.sh` are not affected.
  Decided (Q3).
- **Masked `/proc` case.** In the same leg: find the binary with
  `cargo test -p paigasus-helikon-tools --all-features --test os_sandbox_ns --no-run
  --message-format=json | jq -r 'select(.target.name == "os_sandbox_ns" and .executable)
  | .executable'`, then run it in `docker run --rm --security-opt seccomp=unconfined
  --security-opt apparmor=unconfined --user 1001 -v <binary>:/t:ro -v "$RUNNER_TEMP/rootfs:/r"
  ubuntu:24.04 /t --probe-only` (same glibc as the runner; Docker binds are recursive, so the
  rootfs sub-mounts come too). It asserts `proc_available = false` and `outcome = Ok`.
- **aarch64.** A new, path-filtered (`crates/paigasus-helikon-tools/**`), **non-required** job on
  `ubuntu-24.04-arm` runs the same namespace step. It is the only check of the aarch64 table.

### 10.4 Negative controls (each must make the named test fail; the builder runs all of them before the PR and lists the results in it)

| Mutation | Test that must fail |
|---|---|
| Remove `umount2(".", MNT_DETACH)` | the mount-set test: `/proc/self/mountinfo` (when `/proc` exists) must equal exactly the expected set (the fixed mounts plus the image's own sub-mounts, which the test reads from the outer mountinfo); and `check_outer_path_hidden` |
| Remove `CLONE_NEWNET` from `unshare` | `check_loopback_only`, `check_public_unreachable` |
| Remove `CLONE_NEWIPC` | hostile `shmget(<key>)` of a SysV segment that the test made outside: must give `ENOENT` |
| Remove `CLONE_NEWUTS` | hostile `uname -n` must print `sandbox`, not the outer hostname |
| Remove the `clone` flag condition | `check_clone_newuser_denied` |
| Add `unshare` to the list | `check_unshare_denied` |
| Remove the `clone3` rule from B | `check_clone3_enosys` (gets `EPERM`) |
| Install B before A | `check_clone3_enosys` (A's `EPERM` wins the tie) |
| Remove the x32 rule from B | hostile `x32_getpid`: expects death by `SIGSYS`, gets `EPERM` |
| Remove the `socket` family condition | hostile `socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE)` succeeds |
| Remove the `ioctl` condition, or the `setsid` | hostile on a pty: the test runs under `script -qc` so the worker has a controlling terminal; `open("/dev/tty")` must give `ENXIO`, and `ioctl(0, TIOCSTI)` on the pty must give `EPERM` |
| Remove the Landlock net rule | `check_other_port_denied` (gets `ECONNREFUSED`) |
| Remove the Landlock fs rules | `check_landlock_fs` |
| Remove `mount_setattr` from step 4 | `check_root_read_only` against a writable sub-mount of the test image (a `tmpfs` that the rootfs script mounts at `helper/rw`) |
| Remove the capability drop | hostile `prctl(PR_CAPBSET_READ, CAP_SYS_ADMIN)` must return 0 |
| Remove the command child's `close_range` or a `CLOEXEC` | hostile fd scan: the open set must be exactly {0, 1, 2}; the test also leaks a non-`CLOEXEC` fd into the spawn on purpose |
| Remove `PR_SET_DUMPABLE 0` | hostile `readlink("/proc/1/exe")` and `opendir("/proc/1/fd")` must give `EACCES` (only when `/proc` exists; Yama blocks `/proc/1/mem` anyway, so it is not used) |
| Remove `max_processes` | hostile fork loop must get `EAGAIN` below 600 processes |
| Skip the §7.1 fd checks | unit tests in §10.1 |
| Remove the relay cap | the `max+1` relay test |
| Pass the outer env | the fixed-env test |
| Remove the drop guard | the future-drop test |
| `int 0x80` (x86_64) | hostile `int80_getpid` dies by `SIGSYS`. Built into `seccompiler`; no mutation, so this proves the behaviour only |

Known gaps (no test can make them bite on an unprivileged worker; stated in the PR):
`MS_REC|MS_PRIVATE` (a mount namespace owned by a less privileged user namespace already gets
slave mounts) and `PR_SET_NO_NEW_PRIVS` (`seccompiler::apply_filter` also sets it).

### 10.5 macOS development machines

The namespace code and its tests compile out on macOS; `cargo test` there proves only that
`run_sandbox_init_if_requested` compiles and returns. To run the Linux tests locally, use a Linux
container (`--security-opt seccomp=unconfined --security-opt apparmor=unconfined`; make the root
filesystem as root, run `cargo test` as a non-root uid). Docker Desktop's VM kernel may not have
Landlock in its LSM list; then the tests skip loudly. I did not measure this.

## 11. Docs and release

- **Docs in the same PR:** the tools `README.md` (namespace mode, the entry function and the sync
  `main` rule, kernel and pod requirements, "no socket or run data under `rootfs_dir`"),
  `docs/book/src/concepts/tools.md` (the new tier, what `Proxied` means here, backend-enforced
  against operator-attested, Q4), and the `Isolation::Proxied` rustdoc. The ADR-14 amendment
  (Q4) is one line in Notion: "In namespace mode Helikon owns the containment; the host owns the
  egress policy". The facade `README.md` only if its feature table changes (it
  should not).
- **Version.** All changes are additive: new types, a new builder, a new variant on a
  `#[non_exhaustive]` enum, new tokio features under `os-sandbox`. No hand bump. Commits use
  `feat(tools): SMA-920 …`. After the merge, release-plz opens the release PR; merging it
  publishes `paigasus-helikon-tools` (expected 0.5.7) and the facade (expected 0.13.6, cascade).
  The builder checks the release PR's CI and both crates.io versions and reports them for core.
- **For core's bump:** between facade 0.12.0 and 0.13.5 the only user-facing change is 0.13.0:
  `providers-openai` reads SSE without async-openai and no longer retries 429/5xx inside the
  client. Core uses `runtime-tokio` and Anthropic only, so it is probably not affected; core
  confirms.

## 12. Risks and residuals

- R1. **No cgroup.** `max_processes` caps processes per command (on ≥ 5.14 counted only inside
  the command's user namespace). The soft `RLIMIT_NPROC` of the worker is a second limit for all
  processes of its uid (§15). Memory (including `/tmp` tmpfs pages, which are charged to the
  pod's memory cgroup, so N concurrent commands can use N × `tmp_size_bytes`) and CPU count
  against the pod (core R6).
- R2. **Stage 1 is outside the PID namespace and has no seccomp.** It is not visible by pid, not
  dumpable, runs no user input, and holds only fds 3 and 4 and the status pipe. It shares the
  process group and session with the sandbox, so a command can `kill(0, sig)` and stop or kill
  stage 1; the result is only that its own run ends (a signal death, or a timeout).
- R3. **The allow-list is large** (the moby default). A kernel bug in an allowed syscall is an
  escape, the same exposure as a default Docker container.
- R4. **Kernel tunnel devices** may exist, down, in the namespace (D2). Decided (Q2): core nodes
  set `net.core.fb_tunnels_only_for_init_net=2` (core work, not Helikon work).
- R5. **No `/proc`** in normal containers: tools that read `/proc` fail; `/dev/stdin` dangles.
- R6. **Landlock ABI < 4:** no port rule. Containment still holds (only `lo`); a process can still
  connect to another listener that it opened inside the sandbox. Decided (Q7): core logs a
  warning, records a metric and continues. Helikon only reports `tcp_port_rule`.
- R7. **The image must have the mount points**; a wrong image fails at `build()`.
- R8. **The connector is trusted** and there is no connect-rate limit; Helikon forwards bytes
  without inspection. The policy and rate limits are the peer's.
- R9. **aarch64 compat** (`AUDIT_ARCH_ARM`) is killed by the arch check; only the non-required arm
  job tests aarch64 at all.
- R10. **No Unix sockets or FIFOs** can be made in `/workspace` or `/tmp` (§6.1). Tools that need
  a socket file (for example `ssh-agent`, `tmux`) fail.

## 13. Decisions (Gate 1, 2026-12-13)

The human approved revision 2 at Gate 1 on 2026-12-13 and answered every open question. Each
answer below is a decision; the sections named in brackets carry it.

- **Q1 (D1). Decided: yes.** Landlock gives `WriteFile` on `/dev/null` and `/dev/zero`. No write
  right on `/dev/tty`. [§3.1 D1, §6.1]
- **Q2 (D2). Decided: yes.** "Only `lo`" means: `lo` is up, no other interface is up, and no other
  interface has an address. Core nodes should set `net.core.fb_tunnels_only_for_init_net=2`, so
  that new namespaces get no tunnel devices. That is a note for core, not Helikon work. [§3.1 D2,
  §8, R4]
- **Q3. Decided: yes.** The namespace tests run in the existing Ubuntu `test` legs: the `sysctl`
  and `sudo` rootfs steps guarded by `runner.os == 'Linux'`, a separate `--test os_sandbox_ns`
  step with `HELIKON_REQUIRE_NAMESPACES=1`, and the Docker masked-`/proc` step. No new required
  job. [§10.3]
- **Q4. Decided: yes, with no new variant.** ADR-14 gets a one-line amendment: in namespace mode
  Helikon owns the containment, and the host owns the egress policy. No new `Isolation` variant
  now. The docs state the difference between a backend-enforced network namespace (this mode)
  and an operator-attested one (forkd). [§9.1, §11]
- **Q5. Decided: yes.** Core gives the `Read`, `Write` and `Edit` tools the same per-run workspace
  as `Bash`. So the §6.1 rule (no FIFO, socket or device node in `/workspace` or `/tmp`) is
  required, and the cap-std jail is the only guard for those three tools. [§6.1, R10]
- **Q6. Decided: yes.** A backend can run two commands at once (parallel tool calls). The
  semaphore caps the relayed connections for the whole backend (one backend for each run). An
  idle accept loop must not hold a permit. [§7.2, §9.1]
- **Q7. Decided.** When the probe reports `tcp_port_rule = false`, core logs a warning, records a
  metric and continues. Helikon only reports the value. [R6]

## 14. Challenge log

Revision 1 was challenged on 2026-12-13 (verdict: needs rework). Revision 2 folds in every
finding:

- B1 → D4, the stage 1 order, plan task 1. B2 → `setsid`, the `ioctl` rule, no `/dev/tty` write,
  the pty test.
- M1 → D5, `dup3(O_CLOEXEC)`, `close_range` in the command child, status validation. M2 →
  `mount_setattr(AT_RECURSIVE)`, the `rootfs_dir` checks. M3 → open after the bind, `EROFS` only,
  `check_landlock_fs`. M4 → drop guard, lifeline and pidfd, `Go`, one timeout. M5 → the corrected
  and new controls in §10.4. M6 → `clone3` out of A, the load-bearing order, the tie rule. M7 →
  `max_processes`, uid 0 refused.
- m1 to m17 → §7.3 (m1, m2), §6 step 23 (m3, m13), §6 step 1 (m4), worker step 3 (m5), §3 and
  §6.3 and §9.2 (m6), §7.1 (m7), §7.2 (m8), §6 step 8 and R1 (m9), §6.1 (m10), R2 (m11), §8
  (m12, m15), §9.1 (m14), §10.3 (m16), N6 and §6.3 and worker step 1 (m17).
- Rejected: none. One refinement, my call: m2 also allows `SOCK_SEQPACKET` for `AF_UNIX`
  (local only).

## 15. Changes during implementation

This section lists where the code differs from §1 to §14. The text of those sections is not
changed. File names are below `crates/paigasus-helikon-tools/`.

- **Hidden outer path (§8, §10.4).** `check_outer_path_hidden` checks two paths: the canary
  path and the same path below `/..`. Both must give `ENOENT`. Without `umount2`, the old root is
  on top of the new root, and only `/..` goes there. So the check of §8 alone cannot fail.
  [`src/exec/ns/init/checks.rs`]
- **`setsid()` in the command child (§6 step 23, R2).** The command child calls `setsid()` after
  the `fork`, before it resets the signals. If the call fails, the child exits with 127. The
  command then has its own session and process group. So `kill(0, sig)` does not reach stage 1 or
  PID 1. This replaces the last sentence of R2. The reason is A6: a command could stop stage 1
  with `SIGSTOP`, and a stopped stage 1 does not see that the worker is gone. The tests are
  `e2e_command_cannot_signal_stage1` and `e2e_group_signals_do_not_stop_the_cleanup`.
  [`src/exec/ns/init/stage2.rs`]
- **Workspace rules (§9.3).** `build()` has more `Config` rules. `rootfs_dir`, the init program
  and each `bind_ro_file` source must not be in the workspace, because a command could change
  them for the next run. A `bind_ro_file` destination must not contain `..`, and must not be in
  `/workspace`, `/tmp`, `/dev` or `/proc`, because a later mount hides it. The path checks do not
  find a hard link or a second bind mount in the workspace. This is true for the init program,
  `rootfs_dir`, the files in it and the bind sources. The README says so. [`src/exec/ns/mod.rs`]
- **`Hostname` step (§9.1).** `SandboxStep::Hostname` (`hostname`) is the step of `sethostname`
  (stage 2 step 2). [`src/exec/ns/step.rs`]
- **Control socket pair (§6 worker step 2).** The worker makes the pair as §6 says. Only the
  worker end becomes non-blocking. The init end stays a blocking socket, because the init has no
  runtime. [`src/exec/ns/mod.rs`, `src/exec/ns/channel.rs`]
- **`socketpair` in filter A (§7.3).** The moby profile has an argument rule for `socketpair`, and
  §7.3 has no rule for it. Filter A allows it for `AF_UNIX` with the same types and protocol 0 as
  `socket`. [`src/exec/ns/seccomp.rs`]
- **`mount_setattr` in place of a remount (§6 steps 6, 7 and 9).** The workspace bind, the file
  binds and the read-only flag of `/dev` use `mount_setattr` with only `attr_set`. It adds flags.
  A remount replaces the flags, and gets `EPERM` when it leaves out a locked flag of the source
  mount, for example `noexec`. [`src/exec/ns/init/mounts.rs`]
- **Scope of the drop guard (§6 worker step 4, §9.4).** The guard is armed only in
  `GroupMode::NewSession`, which only the namespace mode uses. A dropped `run()` future of the
  host backend or the Landlock backend does not kill the command, as before.
  [`src/exec/mod.rs`]
- **The relay starts before `Go` (§6 worker step 7).** The worker checks the fd, starts the relay,
  and then sends `Go`. So a relay that cannot start is a setup failure, and the command never
  runs. [`src/exec/ns/mod.rs`]
- **Process limit (§6 step 23).** `RLIMIT_NPROC` is `min(max_processes, hard limit)`. With a lower
  hard limit in the worker, the value of step 23 gives exit code 127 for each command. The
  `ResourceLimits` values stay strict: a value above the hard limit gives exit code 127.
  [`src/exec/ns/init/harden.rs`]
- **First failed step under AppArmor (§3).** Stage 2 calls `sethostname` before the first mount, and
  both need `CAP_SYS_ADMIN`. So the first failed step is `id_map` or `hostname`, not
  `mount_propagation`. Nobody measured this on a restricted host. The skip rule of the tests has
  all three steps. [`src/exec/ns/init/stage2.rs`]
- **Guard against a missing entry call (§6, §9.2).** `run()` and the probe fail before any spawn
  when the first argument of this process is `SANDBOX_INIT_ARG`. The step is `init_hello`. Such a
  process is a copy of a host without the entry call. Without the guard, each copy can start a
  further copy in a new session, and the copies continue without end. The test is
  `e2e_missing_entry_makes_no_chain`. A custom init program that removes the argument defeats the
  guard. [`src/exec/ns/mod.rs`, `src/exec/sandbox_init.rs`]
- **Text of an EOF before the hello (§9.1).** When the init closes the control socket before its
  hello, the detail of `init_hello` names a missing `run_sandbox_init_if_requested()` call as a
  possible cause. It does not say that this is the only cause. The test is
  `e2e_missing_entry_fails_at_init_hello`. [`src/exec/ns/channel.rs`]
- **Working directory of the init (§6 worker step 3).** The init starts in `/`, not in the
  workspace. A command can write files in the workspace, and the init starts outside the sandbox. A
  host without the entry call could read such a file, for example `.env`. Stage 2 goes to
  `/workspace` for the command, as before. [`src/exec/ns/mod.rs`]
- **No `SIGSTOP` in this mode (§6 "Timeout").** `GroupMode::NewSession` sends only `SIGKILL` to the
  group. All other modes send `SIGSTOP` and then `SIGKILL`, as before. If the worker dies between
  the two signals, stage 1 stays stopped and does not end the sandbox. The stop is not necessary
  here: PID 1 dies with stage 1, and the kernel then ends the PID namespace. No test can show the
  window between the two signals. [`src/exec/mod.rs`]
- **End of a run after a timeout (§2 A6). Changed by SMA-942, see the entry "Exact end after a timeout (SMA-942)" below.** `run()` waits for stage 1 and for the output pipes, not
  for the last process of the sandbox. The kernel kills these processes a short time later. The
  README lists this as a known limit.
- **Limits for each uid (§12 R1). Changed by SMA-942, see the entry "File descriptor limit (SMA-942)" below.** The kernel counts file descriptors in flight on Unix sockets,
  inotify instances and pipe pages for each uid. The command shares them with the worker. This is
  not measured. The README lists this as a known limit.
- **Unix sockets with a path (§1, A1).** The claim of §1, "any socket of the worker", and A1 do not
  cover a Unix socket that a host process made in the workspace or in `rootfs_dir`. A command can
  connect to it, and this connection does not use the relay. `build()` does not look for such
  sockets. The host must put none there. The README and the book say so.
- **Data at the end of a command (§6 worker step 8, §7.2).** The worker stops the relay when the
  init ends, and aborts each connection task. Bytes that the relay did not forward yet are lost,
  although the exit code is 0. This is the design of step 8. So a command must wait for the answer
  of its peer before it ends. HTTP clients do that. The README and the book list this as a known
  limit. [`src/exec/ns/mod.rs`, `src/exec/ns/relay.rs`]
- **Fixed variables (§6 worker step 1, §9.3).** `build()` gives `Config` for a name or a value with a
  NUL byte, for an empty name and for a name with `=`. The NUL checks in `run()` and in the init
  stay as a second barrier. [`src/exec/ns/mod.rs`]
- **Limits of `check_loopback_only` (§8).** The check finds IPv4 addresses only, and only the interface
  numbers 1 to 64. `SIOCGIFADDR` has no IPv6 form. A complete list and the IPv6 addresses need
  netlink, which filter A refuses, or `/proc`, which can be absent. The checks run after the
  filters. Each new network namespace counts from 1. The public documentation states both limits.
  [`src/exec/ns/init/checks.rs`]
- **Probe report (§8).** `proc_available` and the other facts of the setup are unknown for each
  failure before the worker sent `Go`, not only for a failure before the `/proc` step.
  `check_root_read_only` also tries `/helper/rw`, if it is a
  directory. Another image can have a file at `/helper/rw` or at `/helper`, and the probe ignores
  it. Only the test image has this writable sub-mount. [`src/exec/ns/probe.rs`,
  `src/exec/ns/init/checks.rs`]
- **Name of the moby list (§7.3).** The file is `tests/fixtures/moby-seccomp-unconditional.list`. The
  workspace lint for wire-format fixtures reads each `.txt` file there and needs another header.
- **Time limit of the probe (§8).** The whole probe has a limit of 30 s (`DEFAULT_TIMEOUT`). §8
  names no limit. `check_public_unreachable` does not wait: each result other than `ENETUNREACH`
  fails at once. [`src/exec/ns/probe.rs`]
- **CI commands (§10).** The `test` job does not run `cargo test -p … --test os_sandbox_ns`. Both `-p`
  and `--test` select other dependency features and build about 100 crates again. One step finds the
  binary of the workspace build, and the test steps run it. [`.github/workflows/ci.yml`]
- **Shared process limit (§6 step 23).** The kernel also counts stage 1, PID 1 and the shell for
  `max_processes`. Measured: the shell can make its first child only with a value of 4 or more. The
  test is `harden_smallest_nproc_for_a_child`. [`src/exec/ns/mod.rs`]
- **Process limit of the worker (§3, §12 R1).** `nproc_scoped = true` is about `max_processes` only.
  `create_user_ns` stores the soft `RLIMIT_NPROC` of the creator in the new user namespace. From
  Linux 5.16 (and in 5.15.y), each `fork` compares it with the count of the uid in the parent
  namespace (`is_rlimit_overlimit` in `kernel/ucount.c`). So other processes of the worker's uid can
  stop a `fork` in the sandbox. Linux 5.14 compares it only with the count of the sandbox. Measured
  on 7.0.14. [`src/exec/ns/mod.rs`, `src/exec/ns/probe.rs`, README]
- **Character device 0:0 (§6.1, §13 Q5).** Linux after v7.0 (and kernels with the backport) guards
  this number, a whiteout of overlayfs, with `MakeFile` and not with `MakeChar`. It needs no
  capability, so a command can make such a node in `/workspace` or `/tmp`. This does not weaken the
  containment: the number has no driver. An open in the worker fails at once with `ENXIO`, and it
  does not block. The kernel still refuses each other device node. The tests use the number 1:3.
  Do not use the workspace as a layer of an overlayfs: there, a whiteout hides a file of a lower
  layer. [`src/exec/ns/init/harden.rs`, `tests/os_sandbox_ns/hostile.rs`]
- **Negative call numbers on x86_64 (§7.3).** The x32 rule has no upper end, so filter B also kills
  for a negative number, for example -1. The kernel itself gives `ENOSYS`. This fails closed, and we
  keep it. The test is `x32_is_killed`. [`src/exec/ns/seccomp.rs`]
- **Largest `/tmp` size (§9.3).** `build()` and the init refuse a `tmp_size_bytes` above `i64::MAX`.
  Near `u64::MAX`, the kernel rounds the size up to 0 pages, and 0 means no limit. The kernel
  rounds each other size up to a whole page.
  [`src/exec/ns/mod.rs`, `src/exec/ns/init/mounts.rs`]
- **Mount at `proc` in the image (§6 step 10).** When the kernel refuses a new `/proc` and
  `rootfs_dir` has a mount at `proc`, the setup fails at the step `proc`. Without this check, the
  command sees that mount, which can show the processes of the host. The test is
  `fs_proc_mount_of_the_image_is_refused`. [`src/exec/ns/init/mounts.rs`]
- **musl (§6 stage 2).** The request type of `ioctl` is `c_int` in musl, so the calls use `as _`. No
  CI job compiles this code for musl. [`src/exec/ns/init/stage2.rs`]
- **Exact end after a timeout (SMA-942).** After a timeout, the worker closes the lifeline, and
  stage 1 kills PID 1 and reaps it. The kernel frees PID 1 only after all other processes of the
  namespace are gone, so `run()` returns after the last process. If stage 1 does not end within
  `STOP_LIMIT` (2 s), the worker writes a `warn` and uses the group `SIGKILL`. A dropped run future
  and a process in uninterruptible sleep stay as limits. When the worker dies, stage 1 waits until
  the last process is gone. [`src/exec/mod.rs`, `src/exec/ns/mod.rs`, `src/exec/ns/init/`]
- **File descriptor limit (SMA-942).** `NamespaceBuilder::max_open_files` (default 1024, minimum 16)
  sets the soft and hard `RLIMIT_NOFILE` of the command. The init raises its soft limit to its hard
  limit before `fd_handoff`. This is a breaking change of the default. The protection needs a hard
  limit of the worker well above the value. Inotify instances, pipe pages, epoll watches, message
  queue bytes, other host code that sends fds, commands that use `SCM_RIGHTS` and other backends
  with the same uid are not covered. [`src/exec/ns/mod.rs`, `src/exec/ns/init/`]
- **Warning rate limit (SMA-942).** All relay warnings share one limiter for each backend: a burst of
  10, then 1 for each 60 s. Each written warning has the field `suppressed`. When a relay ends, one
  summary `warn` gives the number of suppressed warnings. The task review found that a count that
  arrives in a short window at the very end of a relay can be lost. So the sentence "That is not
  possible today" in the SMA-942 design (§7.3) is too strong. [`src/exec/ns/relay.rs`]

Corrections to §10.4:

- **`MS_REC|MS_PRIVATE` is not a known gap.** The test `fs_mounts_are_private_below_shared_ones`
  makes the outer mounts shared, and fails when step 3 is removed.
- **The x32 mutation gives `ENOSYS`, not `EPERM`.** Without the x32 rule, the number is above
  `MAX_KNOWN_NR`, so filter B gives `ENOSYS`.
- `PR_SET_NO_NEW_PRIVS` stays a known gap: no test fails when step 18 is removed.
