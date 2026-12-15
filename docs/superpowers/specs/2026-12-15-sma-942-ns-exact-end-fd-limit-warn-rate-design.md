# SMA-942: namespace mode — exact end after a timeout, file descriptor limit, warning rate limit

- Issue: [SMA-942](https://linear.app/smaschek/issue/SMA-942)
- Related: SMA-920 (the namespace mode), design
  `docs/superpowers/specs/2026-12-13-sma-920-namespace-mode-design.md`
- Crate: `paigasus-helikon-tools`. All source paths are below
  `crates/paigasus-helikon-tools/src/exec/`. Test paths are below
  `crates/paigasus-helikon-tools/tests/os_sandbox_ns/`.

## 1. Intent

The namespace mode of the Linux `OsSandboxBackend` has three known weak points. None of them lets
a command escape from the sandbox. Two of them are in the known limits of the crate README. This
change removes all three, or makes them smaller, and brings the README, the book, the rustdoc and
the SMA-920 design document into line.

1. After a timeout, `run()` can return before the last process of the sandbox is dead. Such a
   process can still write to the workspace, and a delete of the workspace can fail with
   `ENOTEMPTY`.
2. A command can use up the per-uid count of file descriptors in flight on Unix sockets. Another
   sandbox with the same uid then fails at the step `fd_handoff` (denial of service, fail closed).
3. The relay writes one `warn` for each failed or late connector call. While the proxy is down, a
   command can flood the log of the worker.

## 2. Goals, non-goals, anti-goals

Goals:

- G1. After a timeout, in the normal case, no process of the sandbox is alive when `run()`
  returns. A test proves it, and the test fails without the change.
- G2. The file descriptor problem is measured (done, §4). A command in the namespace mode cannot
  stop the start of another namespace sandbox with the same uid. A test proves it, and the test
  fails without the change.
- G3. Many failed connector calls write a limited number of log entries, and the number of
  suppressed entries is visible in the log.
- G4. The crate README, the book page `docs/book/src/concepts/tools.md`, the rustdoc and the
  SMA-920 design document agree with the new behavior.

Non-goals:

- N1. A dropped run future. A `Drop` cannot wait, so the drop guard keeps its group `SIGKILL`.
  The known limit stays for this case only. No caller in the tools crate puts its own timeout
  around `run()`. Core checks cancellation between steps, so a cancelled agent run can still drop
  the future.
- N2. Inotify instances, pipe pages, `fs.epoll.max_user_watches` and POSIX message queue bytes.
  The kernel also counts them for each uid. This change does not cover them. They stay in the
  known limits.
- N3. Other code of the host process that sends fds with `SCM_RIGHTS`, and commands that use
  `SCM_RIGHTS` themselves (for example Python `multiprocessing`). Only the handoff of the sandbox
  itself is protected (§6.3).
- N4. Commands of other backends with the same uid. A command of the Landlock-only mode or of
  `HostBackend` has no `max_open_files`. It can raise its soft limit to the hard limit of the
  worker and then exceed the soft limit of every init. The README says: run such backends under
  another uid.
- N5. One log limit for the whole process. The user chose a limiter for each backend (§3).

Anti-goals (a failure even if the code works):

- A1. A timed-out run that waits without a limit. A process in uninterruptible sleep must not
  hold `run()` for longer than a short fixed time (§5.4).
- A2. A new message in the captured output of the command.
- A3. A weaker sandbox. No step of the setup may be removed or reordered to make room for the
  changes, except the move of the NOFILE raise that §6.1 states.

## 3. Approaches

### Point 1: how the worker tells stage 1 to end the sandbox

- **(1a) Close the lifeline. Chosen by the user.** Stage 1 already polls the lifeline and kills
  PID 1 when the lifeline gives EOF. The new part: stage 1 then reaps PID 1 before it exits. The
  same path runs when the worker dies, so one path covers both cases.
- (1b) Send `SIGTERM` to stage 1, with a handler. Rejected: a second trigger and signal-handler
  code in the init, with no gain for a dead worker.
- (1c) The worker waits for PID 1 itself. Rejected: the worker does not know the host pid of PID 1,
  and PID 1 is not its child.

### Point 2: the open-file limit of the command

- **(A) Default 1024, with a new builder `max_open_files(n)`. Chosen by the user.** This follows
  `max_processes`. 1024 is the usual soft default, so most commands see no change. A command that
  raises its own soft limit above 1024 can now fail (§6.5).
- (B) Default "hard limit of the worker minus a margin". Rejected: the margin must cover the
  overshoot of §4, and the gain is small.
- (C) The worker takes the listener with `pidfd_getfd` instead of `SCM_RIGHTS`. Rejected: it needs
  `PTRACE_MODE_ATTACH` on stage 2, so the init must stay dumpable until the handoff. That weakens
  the hardening of step 5 (SMA-920).

### Point 3: the scope of the warning limiter

- **(3a) One limiter for each backend. Chosen by the user.** It sits next to the connection
  semaphore. Tests stay independent. The log volume is limited for each backend.
- (3b) One limiter for the process. Rejected: a failure of one tenant suppresses the warnings of
  another tenant, and parallel tests interfere.

## 4. The file descriptor measurement (done)

Measured on 2026-12-15 in a Linux container on the dev host: kernel `7.0.14-linuxkit` (aarch64),
hard `RLIMIT_NOFILE` 1048576, `net.unix.max_dgram_qlen` 10. Small C programs ran without
`CAP_SYS_RESOURCE`, outside any namespace, with **a new uid for each case**, so that no count
from an earlier case remains.

- A "flooder" sends batches of 253 copies of `/dev/null` with `SCM_RIGHTS` on stream socketpairs
  and never receives them, until the kernel refuses.
- A "sender" sends one fd on a new socketpair.
- A "counter" finds the count of the uid by a binary search on its own soft limit: a send with
  soft limit L succeeds only when the count is at most L.
- A "parked" flooder starts N threads. Each thread does a blocking `SOCK_DGRAM` `sendmsg` with 253
  fds to its own receiver, whose queue is over `max_dgram_qlen`. So each thread sleeps in the
  kernel after the fd check. Then the main thread frees one slot in each receiver.

| Case | Flooder (soft = hard) | Count of the uid | Sender | Result of the sender |
|------|-----------------------|------------------|--------|----------------------|
| A | 1024 | 1,265 | same uid, soft 1024 | `ETOOMANYREFS` |
| A | 1024 | 1,265 | same uid, soft 65536 | ok |
| A | 1024 | 1,265 | other uid, soft 1024 | ok |
| A, after the flooder ended | — | 0 (at once) | — | — |
| B | 1048576 | 1,048,685 sent | same uid, soft 1048576 | `ETOOMANYREFS` |
| P1 | 1024, 1 parked thread | 253 | — | the thread sent after the release |
| P200 | 1024, 200 parked threads | 1,265 | — | 5 threads sent, 195 got `ETOOMANYREFS` after the release |

Results:

- The problem is real. The kernel compares the per-uid count of fds in flight with the soft
  `RLIMIT_NOFILE` **of the sender**. The flooder stops a little above its own limit: one batch of
  up to 253 passes the check.
- A sender with a higher soft limit succeeds. Both parts of the fix are necessary: the init raises
  its soft limit, and the command gets a hard limit that it cannot raise (case B shows what
  happens without the second part).
- Another uid is not affected.
- **Parked senders do not go past the limit on kernel 7.0.** The spec challenge proposed that
  threads that sleep after the check could each add 253 fds. P1 shows that a thread does park and
  then sends. P200 shows that the kernel checks again when the message is queued: the count
  stopped at 1,265, the same bound as case A. The CI kernels were not measured. The AC 2 test
  (§6.4) runs on them.
- With copies of `/dev/null` (no socket cycles), the count goes to 0 as soon as the flooder ends.
  Fds in flight that form a cycle of sockets are freed later by the garbage collector of the
  kernel. The README says that the count of an ended command can stay up for a short time.

The result goes into the Linear issue as a comment (AC 2).

## 5. Point 1: exact end after a timeout

### 5.1 How it works today

On a timeout, `spawn_prepared` (`mod.rs`) calls `kill_process_group(pgid, GroupMode::NewSession)`.
That sends one `SIGKILL` to the group of stage 1. Stage 1 dies at once, and PID 1 (stage 2, a
member of the same group) also gets the signal. The worker reaps stage 1 (bounded by `GRACE`, 5 s)
and waits for EOF on the output pipes. It does not wait for PID 1. The other processes of the
namespace die later, when the kernel tears down the PID namespace. A background process that does
not hold the output pipes can live a little longer than `run()`.

The kernel fact that the fix uses: when PID 1 of a PID namespace exits, the kernel kills every
other process of the namespace and waits until each of their pids is freed before PID 1 becomes a
zombie (`zap_pid_ns_processes`). So "stage 1 reaped PID 1" means "no process of the sandbox
exists, also no zombie".

### 5.2 The new sequence

1. The deadline arrives after the setup is complete (`setup_done`). This is the case that runs a
   command of the user. A deadline between `setup_done = true` and the first poll of
   `child.wait()` also counts as "setup complete". That is correct: `Go` was sent.
2. `spawn_prepared` calls a new hook, `SpawnHooks::begin_stop(&mut self) -> Option<Duration>`. The
   default implementation returns `None`, and all other backends keep the old path unchanged.
3. `RunHooks` (`ns/mod.rs`) implements it: it drops the worker end of the lifeline and returns
   `STOP_LIMIT`. The field `_lifeline: OwnedFd` becomes `lifeline: Option<OwnedFd>`.
4. Stage 1 (`ns/init/stage1.rs`, `supervise`) sees `POLLHUP` on the lifeline. It sends `SIGKILL`
   to PID 1, reaps PID 1 with `wait_for`, and exits.
5. The worker waits for stage 1 for at most `STOP_LIMIT`. If stage 1 is reaped in time, the run is
   complete. If not, the worker writes one `warn` on `paigasus::tools::exec` ("the sandbox did
   not end within the stop limit; processes of the sandbox may still run"), calls
   `kill_process_group` as today, and then the existing `GRACE` reap.
6. The rest is unchanged: `timed_out: true`, `exit_code: None`, the output pipes drain with the
   existing `join_reader` logic. The exit status of stage 1 is ignored on this path, also when
   stage 1 died early for another reason.

When the setup is not complete (`after_spawn` failed or timed out), no command of the user ran.
The old group kill stays for that case. The decision is in `spawn_prepared`: call `begin_stop`
only when `setup_done` is true.

### 5.3 Changes in stage 1

- The lifeline branch of `supervise` changes from "kill PID 1 and exit" to "kill PID 1, reap it,
  and exit". `kill_and_exit` gets the reap for all its callers (`pidfd_open failed`, `poll
  failed`, the lifeline). A reap of an already-dead PID 1 is fine. `wait_for` already handles
  `EINTR`.
- Today the lifeline branch writes `the worker is gone` to stderr with `say`. Stage 1 inherits the
  stderr pipe of the worker, so on the new timeout path that line would go into the captured
  stderr of the command (anti-goal A2). The lifeline branch must write no line. The two other
  branches keep their lines: they are failures of the init.
- **A dead worker.** When the worker dies, stage 1 now blocks in `waitpid` until the last process
  of the sandbox is gone. In the normal case that takes milliseconds. If a process of the sandbox
  is stuck in uninterruptible sleep, stage 1 waits as long as that process. No new process of the
  user can start in this time, because all of them already have `SIGKILL`. The README says so.

### 5.4 `STOP_LIMIT`

`STOP_LIMIT` is 2 s (my call on the value). The worst case of a timed-out run grows from
`timeout + 2 × GRACE` to `timeout + STOP_LIMIT + 2 × GRACE` (one `GRACE` for the reap, one for
`join_reader`).

The teardown is not only slow for uninterruptible sleep. Many processes, a large resident set
(`exit_mmap`) and a large `/tmp` tmpfs (stage 1 holds the mount namespace, so the tmpfs is freed
during the exit of stage 1) also take time. **The builder measures the teardown on a Linux host**
for about 500 processes and for a few GB of resident memory. If the measured time is not well
below 2 s, the builder raises `STOP_LIMIT` and records the numbers in the PR.

### 5.5 Tests (AC 1)

The end-to-end test (a namespace integration test):

- The command starts background processes that do not hold the output pipes (stdout and stderr go
  to `/dev/null`). Each one has a marker in its command line. Then the command sleeps past a short
  timeout.
- **Detector.** While the markers run, and before the deadline, the test scans `/proc` of the host
  for the markers and records each host pid with its `starttime` (field 22 of
  `/proc/<pid>/stat`). The kernel uid of the sandbox is the uid of the test, so these files are
  readable. Directly after `run()` returns, the test does one check with no retry: no recorded
  (pid, starttime) pair may exist in `/proc` in any state, zombies included. It does not use
  `assert_gone`, because that function polls. This detector matches the kernel guarantee of §5.1.
  A scan of `cmdline` after the run cannot see a process after `exit_mm`, so it is not used as the
  detector.
- **Widening.** The window without the fix is short. The builder widens it by measurement, for
  example with a few hundred marker processes (below the `max_processes` default of 512). The
  widening must keep the teardown well below `STOP_LIMIT`, so that the positive case does not fall
  back to the group kill.
- **Negative controls (required), on a Linux host (the local Docker container or a CI leg):**
  1. `begin_stop` returns `None` for `RunHooks`: the test must fail in 20 of 20 runs.
  2. Stage 1 exits on the lifeline without the reap: the test must fail in 20 of 20 runs.
  3. With the change, the test must pass in 20 of 20 runs.

  Record all counts in the PR. **If 20 of 20 failures cannot be reached**, the builder stops and
  reports the measured numbers to the user. The builder does not add a delay for tests to the
  production code, and does not lower the threshold on its own.
- The existing test `e2e_group_signals_do_not_stop_the_cleanup` (`e2e.rs`) asserts an empty stderr
  after a timeout. It is the negative control for the removed `say` line (A2): with the line, it
  must fail. The builder confirms that once.

Unit tests in `mod.rs` for the new `spawn_prepared` branch, with test hooks that have a
configurable `begin_stop`:

- `begin_stop` is called only after a complete setup.
- A child that ends in time is not group-killed.
- A child that does not end in time is group-killed after the limit, and the `warn` is written.

## 6. Point 2: the file descriptor limit

### 6.1 The init

The init sets its soft `RLIMIT_NOFILE` to its hard limit **after `recv_config` and before the fork
of stage 2** (step 6 in stage 1). Stage 2 inherits the limit, and stage 2 is the process that sends
the listener fd with `SCM_RIGHTS` (`fd_handoff`, `stage2.rs`). No step between the raise and the
send lowers the limit.

The raise is after `Hello`, so a failure goes through `fail()` with a `StepError` (step
`UserNamespace` or a better-fitting existing step, builder's choice) and the worker reports it
correctly. A raise before `Hello` would make a failure look like a missing
`run_sandbox_init_if_requested()`. Raising the soft limit up to the hard limit needs no privilege,
so a failure is not expected.

### 6.2 The command

- New builder method `max_open_files(n: u64)` on the namespace builder, next to `max_processes`.
  Default 1024.
- `build()` refuses a value below 16 (my call: the shell and its first children need some fds).
- When the hard limit of the worker is lower than `n`, the command silently gets the hard limit
  (as `max_processes` does). The rustdoc says so.
- The value goes to the init in `InitConfig` (new field `max_open_files: u64`). The wire format
  changes, so `PROTOCOL` goes from 1 to 2. An init of another version refuses with the existing
  protocol error. The builder greps for hand-built `InitConfig` values in tests and updates them.
- `apply_child_limits` (`ns/init/harden.rs`) sets soft = hard = min(`max_open_files`, the hard
  limit that the process has). This follows the existing `RLIMIT_NPROC` code. The command cannot
  raise it again.
- `ResourceLimits` gets no new field. The limit is a namespace-mode setting, like `max_processes`.

### 6.3 What this guarantees, and what it does not

- The commands of all namespace sandboxes of the uid can together push the count of fds in flight
  only a little above `max_open_files`: one batch of up to 253 for each send that passes the
  check at the same moment. On kernel 7.0, parked senders do not change this (§4, P200). The init
  sends with the hard limit of the worker as its soft limit. So the handoff succeeds while that
  hard limit is well above `max_open_files`. With the default 1024, a worker hard limit of 65536
  or more is enough. Typical hosts have 524288 or 1048576.
- When the hard limit of the worker is low (near `max_open_files`), the protection is weak. The
  README says so. `build()` does not check it (my call: the hard limit can change after `build()`).
- N2, N3 and N4 stay known limits. The README lists them.

### 6.4 Tests (AC 2)

The end-to-end test (a namespace integration test):

- **A sub-worker.** The test runs in a sub-worker with the existing `__worker` pattern
  (`nproc_limit_worker` in `tests/os_sandbox_ns/harden.rs` is the model). The sub-worker sets its
  soft `RLIMIT_NOFILE` to 1024 and keeps the hard limit: this is the systemd shape, 1024:524288.
  Before it starts sandbox A, it asserts that the soft limit is at most 1024 and the hard limit is
  at least 65536. A host with a lower hard limit fails the test with a clear message. Without the
  sub-worker, the CI hosts and Docker give the test process a soft limit of 65536 or more, and the
  control "without the init raise" could not fail.
- **The flooder.** Sandbox A runs the test binary in a flooder mode (the test binary is its own
  helper, see `tests/os_sandbox_ns/main.rs`). It sends copies of `/dev/null` (no socket cycle, so
  the count drops when A ends) until the kernel refuses. Then it writes a ready file in its
  workspace (the pattern of `e2e_concurrent_runs_share_one_permit` in `e2e.rs`) and holds.
- While A holds, the sub-worker starts sandbox B with a trivial command. B must complete with exit
  code 0. Then A ends.
- **Negative controls (required), run one time on a Linux host, not committed:**
  1. Without the init raise: B fails at `fd_handoff`.
  2. Without the command limit: B fails at `fd_handoff`. (Then the flooder can reach about one
     million fds, as in case B of §4. Run it alone, because the count of the uid stays up until
     the flooder ends.)

  Record both results in the PR.
- The flooder holds the count of the uid for the time of the test. Other namespace tests in the
  same binary are not affected: their inits send with the raised soft limit. Tests of other
  backends that send fds do not exist. So the test needs no serial lock.

Other tests:

- `harden_rlimits_reach_command` (`tests/os_sandbox_ns/harden.rs`) also prints `ulimit -Sn` and
  `ulimit -Hn` in the command and asserts both values.
- `numbers_out_of_range_are_refused` gets `max_open_files(15)` (refused).
  `numbers_at_the_limits_are_accepted` gets `max_open_files(16)` (accepted).
- Unit tests in `harden.rs` (next to the existing `RLIMIT_NPROC` test): the command gets soft =
  hard = min(value, hard limit).

### 6.5 Behavior change

Before this change, a command had the NOFILE limits of the worker. The Go runtime and the JVM
raise their soft limit to the hard limit at start. Before, they got the hard limit of the worker;
now they get 1024. A command that needs more must use `max_open_files`. The public API does not
change.

**Decided by the user at GATE 1: this is a breaking change.** Follow
`docs/runbooks/release-ascend.md` → "A breaking change in a crate with dependents":

- The PR title has a `!`: `feat(tools)!: SMA-942 ...`.
- The README of the tools crate gets an upgrade note.
- The CHANGELOG of each direct dependent gets an upgrade note under `## [Unreleased]`. The only
  library crate that depends on `paigasus-helikon-tools` is the facade `paigasus-helikon`. The CLI
  is exempt.
- release-plz then gives a minor bump to the tools crate and to the facade. `scripts/check-breaking-cascade.sh`
  checks this on the release PR. Do not bump versions by hand.

## 7. Point 3: the warning rate limit

### 7.1 The limiter

- A small type in `ns/relay.rs`, for example `WarnLimiter`: a token bucket with a burst of 10 and
  a refill of 1 token for each 60 s. These are constants, not settings.
- It uses `tokio::time::Instant`, so that its unit tests can use paused time.
- API (builder's choice of names): `admit(&self) -> Option<u64>`. `Some(n)` means "write the
  warning, and `n` warnings were suppressed since the last written one". `None` means "suppress
  it", and the limiter counts it. `take_suppressed(&self) -> u64` gives and resets the open count.
  `admit` and `take_suppressed` share one counter, under one lock.
- One `Arc<WarnLimiter>` for each backend, built next to `permits` in `build()`, and given to
  `start_relay` together with the semaphore.

### 7.2 Which warnings

All warnings in `ns/relay.rs` go through one helper (for example a macro or function that calls
`admit` and then `tracing::warn!` with the field `suppressed = n`): the connector error, the
connector timeout, "cannot use an accepted connection", "cannot accept a connection" and "a relay
connection task failed". A command can trigger each of them (directly or through the connector),
and one rule is simpler than a list. The helper is the only place in `relay.rs` that calls
`tracing::warn!`, except the summary of §7.3.

### 7.3 The summary

When a `RelayHandle` drops, its `Drop` implementation calls `take_suppressed`. `stop()` consumes
the handle, so `stop()` and every other drop (a dropped run future, a dropped backend) write the
summary. If the count is more than zero, it writes one `warn` on `paigasus::tools::exec`: the
number of relay warnings that were suppressed. This summary does not go through the limiter. There
is at most one summary for each relay, so the summaries are bounded by the number of runs.

With two commands at the same time on one backend, the first drop takes the count. That is
correct: the count is for the backend. A count that arrives after the last relay of a backend
dropped can still be lost. That is not possible today, because a relay only counts while it runs.

### 7.4 Tests (AC 3)

- Unit tests of `WarnLimiter` with paused time: 10 admits pass, the 11th is suppressed; after 60 s
  one more passes and reports the suppressed count; `take_suppressed` resets the count.
- A relay test with a failing connector and many connections (for example 100), in **real time**
  (paused time can move the clock while the sockets are idle, and refill the bucket). The number
  of written warnings is at most the burst plus the refills of the elapsed time, and the suppressed
  count is the rest. Count the written warnings through the limiter decisions (for example a test
  counter in the limiter), not through a global `tracing` subscriber. The tools crate has no
  capture module, and a global capture has known pitfalls (`docs/runbooks/tracing-test-capture.md`).
- A test that the drop of a `RelayHandle` takes the open count (the summary path).
- A unit test that reads `include_str!("relay.rs")` and asserts that `tracing::warn!` appears only
  in the helper and in the summary. This proves the rule of §7.2.
- **Negative control:** with a limiter that admits everything, the relay test must fail.

## 8. Documentation (AC 4)

- Crate README, "Known limits": rewrite the three bullets.
  - The timeout bullet keeps only the dropped run future and a process in uninterruptible sleep
    (then the fallback `warn` appears), and describes the wait of stage 1 for a dead worker.
  - The per-uid bullet describes the protection of `fd_handoff`, its condition (a worker hard
    limit well above `max_open_files`), that the count of an ended command can stay up for a short
    time, and keeps N2, N3 and N4 as limits.
  - The log bullet describes the rate limit and the summary.
  - Document `max_open_files` where `max_processes` is documented, with the upgrade note of §6.5.
- Book `docs/book/src/concepts/tools.md`: the same points (near lines 509-523 today).
- Rustdoc: `ExecOutput::timed_out` (`mod.rs`, the sentence about the namespace mode and
  `SIGKILL`), the doc comment of `kill_process_group` (`GroupMode::NewSession`), the field doc of
  the lifeline in `RunHooks`, and the new builder method.
- SMA-920 design document: its §15 says that §1 to §14 do not change. So add the SMA-942 changes as
  new entries in §15 (timeout, fd limit, warning rate), and mark the old entries "End of a run
  after a timeout" and "Limits for each uid" as changed by SMA-942. Do not edit §1 to §14.
- `mdbook build docs/book` stays clean.

## 9. Constraints

- The namespace tests run only on Linux (x86_64 and aarch64), with the test rootfs, on the ubuntu
  CI legs and the signal-only `os-sandbox-arm` job. The dev host is macOS. Local Linux runs use a
  Docker container (privileged, so that user namespaces work), as in the measurement of §4.
- The init code in `ns/init/` must stay async-signal-safe where it runs after `fork`, and must not
  allocate in the command child. The new `setrlimit` calls follow the existing patterns.
- `GroupMode::NewSession` keeps "only `SIGKILL`, no `SIGSTOP`" (SMA-920 design).
- A restriction counts only when a negative control proves it.
- Release: the code change touches only `paigasus-helikon-tools`. It adds a public builder method
  and changes no existing public signature. The new default is a breaking behavior change, so the
  PR is a `!` PR with an upgrade note in the facade CHANGELOG (§6.5).

## 10. Left to the builder

- Exact names of the hook, the constant, the limiter and the helper.
- How to widen the window of the AC 1 test, by measurement (§5.5), and the measured teardown time
  (§5.4).
- The exact flooder helper mode in the test binary (§6.4).
- How the relay test counts the written warnings (§7.4), within the rule "no global subscriber".

## 11. Spec challenge: what changed

The builder check (Sonnet) and the spec challenge (Opus) read the first version. The verdict of
the challenge was "approve with changes", with no blocker.

Folded in:

- The bound for point 2: measured again (§4, cases P1 and P200). The claim that parked senders
  pass the limit is false on kernel 7.0. The text now says what was measured and what was not.
- The AC 2 control "without the init raise" could not fail on hosts with a high soft limit: the
  test now runs in a sub-worker with soft 1024 (§6.4).
- The AC 1 detector: (pid, starttime) recorded during the run, one check after the run, zombies
  included (§5.5). A rule for the case that 20 of 20 is not reachable.
- §4 rows: measured again with a new uid for each case.
- A negative control for the reap in stage 1, and the existing empty-stderr test as the control for
  A2 (§5.5).
- `STOP_LIMIT`: measured by the builder, a `warn` on the fallback, the corrected worst-case formula,
  and the case of a dead worker (§5.3, §5.4).
- The summary goes in `Drop for RelayHandle` (§7.3).
- One helper for all relay warnings, with a source test (§7.2, §7.4). Real time for the relay test.
- The limits of the protection: other backends with the same uid, commands that use `SCM_RIGHTS`,
  epoll watches and message queues (N2 to N4).
- The NOFILE raise moved after `recv_config`, so that a failure has a correct error (§6.1).
- The missing docs: rustdoc items and SMA-920 §15 (§8).
- Point 2 test gaps: `ulimit` in the existing rlimit test, range tests, a ready file (§6.4).
- The behavior change of the default limit, with an upgrade note (§6.5).
- Rejected alternative `pidfd_getfd`, with the reason (§3).

From the builder check, settled here: the flooder test needs no serial lock (§6.4); the negative
controls of AC 2 are one-time runs (§6.4); the stop path ignores the exit status of stage 1
(§5.2); a deadline right after `setup_done` counts as complete (§5.2); `PROTOCOL` fixtures (§6.2);
a value above the hard limit is silently lowered (§6.2).

Not acted on:

- "Optional: stage 2 retries the send on `ETOOMANYREFS` until the deadline." Not needed: the raise
  and the command limit close the gap, and a retry would hide a real failure.
- "Add a probe field for the hard NOFILE of the worker." Not now: the hard limit can change after
  `build()`, and the README states the condition. It can be a follow-up issue.
- The kernel versions of the CI legs: not known in advance. The AC 2 test runs on them and is the
  check.
