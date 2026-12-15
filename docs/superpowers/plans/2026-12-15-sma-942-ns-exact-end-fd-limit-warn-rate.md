# SMA-942 namespace mode: exact end, fd limit, warning rate — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close three weak points of the Linux namespace sandbox: `run()` returns only after the sandbox is dead on a timeout, one command cannot stop the `fd_handoff` of another sandbox, and relay warnings have a rate limit.

**Architecture:** A new `SpawnHooks::begin_stop` hook lets the namespace backend close the lifeline on a timeout; stage 1 then kills and reaps PID 1, and the worker waits a bounded `STOP_LIMIT` before the old group kill. The init raises its soft `RLIMIT_NOFILE` to its hard limit, and the command gets `max_open_files` (default 1024) as soft and hard limit. A per-backend token bucket gates all relay warnings and a `Drop` summary reports the suppressed count.

**Tech Stack:** Rust (MSRV 1.94), tokio, libc, serde_json wire protocol, the harness-free `os_sandbox_ns` test binary.

**Spec:** `docs/superpowers/specs/2026-12-15-sma-942-ns-exact-end-fd-limit-warn-rate-design.md` — read it before every task. Section numbers below (§n) refer to it.

## Global Constraints

- All code paths are relative to `crates/paigasus-helikon-tools/`. Source: `src/exec/`. Namespace tests: `tests/os_sandbox_ns/`.
- `src/exec/ns/` is compiled only for `feature = "os-sandbox"`, `target_os = "linux"`, x86_64/aarch64. Its unit tests and all namespace tests run **only in the Linux Docker container** of Task 0. `src/exec/mod.rs` unix unit tests also run on macOS.
- The namespace tests and the unit tests must run as uid 1001 (`setpriv`), never as root: `build()` refuses root.
- Init code after `fork` stays async-signal-safe; the command child allocates nothing (spec §9).
- `GroupMode::NewSession` keeps "only `SIGKILL`, no `SIGSTOP`".
- Values pinned by the spec: `STOP_LIMIT` = 2 s (raise only on measurement, §5.4); `max_open_files` default 1024, minimum 16; `PROTOCOL` 1 → 2; limiter burst 10, refill 1 per 60 s; all logs on target `paigasus::tools::exec`.
- A restriction counts only when a negative control proves it. Negative-control runs are local, one-time, not committed. Record every result (counts, times, kernel) in `docs/superpowers/plans/2026-12-15-sma-942-results.md` (created in Task 0, committed with the docs task) so the PR body can quote it.
- If a 20-of-20 negative control cannot be reached, **stop and report to the user**. Do not add a delay for tests to production code. Do not lower the threshold.
- Commits: `<type>(tools): SMA-942 <lowercase verb> ...`. Docs-only: `docs(tools)`, `docs(book)`, `docs(specs)`. The final PR title is `feat(tools)!: SMA-942 ...` (spec §6.5). Do not bump any version by hand.
- Every implementer works synchronously in the foreground and does not end until each command reached its terminal status. Never run `git checkout`, `git switch`, `git reset`, `git stash` or any HEAD-moving command. Use worktree-absolute paths.
- Before each commit: `cargo fmt --all` and, in the container, the clippy command of Task 0.

## Review Focus

1. **A command that ends normally before the deadline** — `begin_stop` must never run, and the result is exactly as today. Pinned by the Task 4 test `begin_stop_not_called_on_normal_exit`.
2. **A dead worker (lifeline closes without a timeout)** — the sandbox still ends, and stage 1 writes nothing to stderr. Pinned by the existing `e2e_worker_death_kills_sandbox` plus the Task 5 stderr check.
3. **`max_open_files` above the worker's hard limit** — the command silently gets the hard limit. Pinned by the Task 2 unit test `child_nofile_is_capped_by_the_hard_limit`.
4. **Two concurrent commands on one backend with a failing connector** — they share one limiter; the first relay drop takes the count, the second writes no duplicate summary. Pinned by the Task 1 test `two_relays_share_one_limiter`.
5. **A deadline during the setup (before `Go`)** — the old group kill stays, `begin_stop` is not called. Pinned by the Task 4 test `begin_stop_not_called_when_setup_times_out`.

---

## File map

| Path | Change | Task |
|---|---|---|
| `src/exec/ns/relay.rs` | `WarnLimiter`, `relay_warn!` helper, summary in `Drop for RelayHandle`, `start_relay` takes the limiter | 1 |
| `src/exec/ns/mod.rs` | backend holds `Arc<WarnLimiter>`; `max_open_files` builder + check + `InitConfig`; `RunHooks.lifeline: Option<OwnedFd>`, `begin_stop` impl | 1, 2, 5 |
| `src/exec/ns/protocol.rs` | `InitConfig.max_open_files`, `PROTOCOL = 2` | 2 |
| `src/exec/ns/init/stage1.rs` | NOFILE raise after `recv_config`; reap in `kill_and_exit`; no `say` on the lifeline branch | 2, 5 |
| `src/exec/ns/init/harden.rs` | `apply_child_limits` sets NOFILE | 2 |
| `src/exec/ns/init/stage2.rs` | pass `max_open_files` to `apply_child_limits` | 2 |
| `src/exec/mod.rs` | `SpawnHooks::begin_stop`, `STOP_LIMIT`, the stop branch, rustdoc of `ExecOutput::timed_out` and `kill_process_group` | 4, 6 |
| `tests/os_sandbox_ns/{main.rs,hostile.rs,harden.rs,e2e.rs}` | flooder check, fd sub-worker test, ulimit asserts, exact-end test | 2, 3, 5 |
| `README.md` (tools), `docs/book/src/concepts/tools.md`, SMA-920 spec §15, `crates/paigasus-helikon/CHANGELOG.md`, `crates/paigasus-helikon-tools/CHANGELOG.md` | docs | 6 |

---

### Task 0: Linux test environment and baseline

**Files:** Create `docs/superpowers/plans/2026-12-15-sma-942-results.md` (a results log; headings per task).

- [ ] **Step 1: Write the container script** to `/private/tmp/claude-501/s/466552614019/scratchpad/ns-test.sh` (not committed). It is the SMA-920 recipe (`docs/superpowers/plans/2026-12-13-sma-920-namespace-mode.md`, "Run the Linux tests"), run from the worktree root:

```bash
#!/usr/bin/env bash
# usage: ns-test.sh [lib-filter] [ns-filter]   (empty filter = all)
set -euo pipefail
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-942-ns-exact-end
docker run --rm --privileged -v "$PWD":/src -w /src \
  -v helikon-ns-cargo:/usr/local/cargo/registry -v helikon-ns942-target:/src/target \
  -e RUSTUP_TOOLCHAIN=1.100.0 -e LIBF="${1:-}" -e NSF="${2:-}" \
  rust:1.100.0-bookworm bash -euo pipefail -c '
    rustup component add clippy >/dev/null 2>&1
    cargo clippy -p paigasus-helikon-tools --all-features --all-targets -- -D warnings
    cargo test -p paigasus-helikon-tools --all-features --lib --no-run 2>&1 | tee /tmp/lib.log
    lib=$(sed -n "s/.*Executable .*(\(.*\))$/\1/p" /tmp/lib.log); chmod -R o+rX target
    (cd crates/paigasus-helikon-tools && setpriv --reuid=1001 --regid=1001 --clear-groups "$lib" $LIBF)
    bash scripts/make-test-rootfs.sh /rootfs 1001
    cargo test -p paigasus-helikon-tools --all-features --test os_sandbox_ns --no-run 2>&1 | tee /tmp/b.log
    bin=$(sed -n "s/.*Executable .*(\(.*\))$/\1/p" /tmp/b.log); chmod -R o+rX target
    setpriv --reuid=1001 --regid=1001 --clear-groups \
      env HELIKON_TEST_ROOTFS=/rootfs HELIKON_REQUIRE_NAMESPACES=1 "$bin" $NSF'
```

- [ ] **Step 2: Run the baseline:** `bash /private/tmp/claude-501/s/466552614019/scratchpad/ns-test.sh`. Expected: clippy clean, all lib tests pass, the ns runner reports every test PASS (no SKIP, no FAIL). Record the kernel (`uname -r` in the container), the soft/hard `ulimit -n` of uid 1001 in the container, and the pass counts in the results log. If a test fails on the untouched branch, stop and report.

---

### Task 1: Warning rate limit (spec §7)

**Files:** Modify `src/exec/ns/relay.rs`, `src/exec/ns/mod.rs` (backend field + `start_relay` call + `RelaySettings` untouched).

**Interfaces:**
- Produces: `pub(crate) struct WarnLimiter` with `pub(crate) fn new() -> Self`, `pub(crate) fn admit(&self) -> Option<u64>`, `pub(crate) fn take_suppressed(&self) -> u64`; constants `WARN_BURST: u32 = 10`, `WARN_REFILL: Duration = 60 s`. `start_relay(listener, permits, warns: Arc<WarnLimiter>, connector, settings)` (and `start_with` likewise). A macro `relay_warn!(limiter, field = value, ..., "message")` that calls `admit()` and, on `Some(n)`, `tracing::warn!(target: "paigasus::tools::exec", suppressed = n, ...)`.
- Test-only: `#[cfg(test)]` counter of written warnings inside `WarnLimiter` (`fn written(&self) -> u64`) — counts `admit()` results that were `Some`.

- [ ] **Step 1: Write the failing unit tests in `relay.rs` `mod tests`:**
  - `limiter_burst_then_suppress` (`#[tokio::test(start_paused = true)]`): 10 × `admit()` → `Some(0)`; 11th and 12th → `None`; `tokio::time::advance(60 s)`; next → `Some(2)`; next → `None`; `take_suppressed()` → 1; again → 0.
  - `limiter_take_suppressed_resets_the_next_report` (paused): exhaust burst, 3 × `None`, `take_suppressed()` → 3, advance 60 s, `admit()` → `Some(0)`.
  - `many_connector_failures_write_a_limited_number` (real time, `#[tokio::test]`): a connector that always returns `Err`, 100 client connections each awaited until closed (`assert_closes`), then `eventually` all 100 are processed (`written() + suppressed == 100` where suppressed is read with a test accessor that does not reset). Assert `written() <= WARN_BURST as u64 + 1 + elapsed_secs / 60`, and `written() + suppressed == 100`.
  - `relay_drop_takes_the_suppressed_count`: same setup with 20 failures; `handle.stop()`; assert the limiter's open count is 0 afterwards and the summary path ran (test counter `summaries()` == 1).
  - `two_relays_share_one_limiter`: two relays on one `Arc<WarnLimiter>`, 15 failures each; drop both; `summaries()` == 1 total (the second drop finds 0 and writes nothing); `written() + 20 == 30` counted over both before the drops.
  - `relay_warns_only_through_the_helper`: `let src = include_str!("relay.rs");` strip the `#[cfg(test)] mod tests` part (split at `\nmod tests {`), assert that `tracing::warn!` occurs exactly twice in the rest (once in the macro, once in the summary).
- [ ] **Step 2: Run** `bash …/ns-test.sh relay` (lib filter). Expected: compile errors / FAIL (no `WarnLimiter`).
- [ ] **Step 3: Implement** `WarnLimiter` (one `std::sync::Mutex` over `{ tokens: f64 or u32 + last refill: tokio::time::Instant, suppressed: u64 }`; refill whole tokens per elapsed `WARN_REFILL`, capped at the burst), the `relay_warn!` macro, and route all five `warn!` sites of `relay.rs` through it (spec §7.2). Add `warns: Arc<WarnLimiter>` to `RelayHandle`; in `Drop for RelayHandle`, after aborting, `let n = warns.take_suppressed(); if n > 0 { tracing::warn!(target: "paigasus::tools::exec", suppressed = n, "relay warnings were suppressed by the rate limit") }`. `stop()` keeps consuming the handle, so the drop runs. In `ns/mod.rs`: field `warns: Arc<WarnLimiter>` next to `permits` (built in `build()`), passed in `set_up` to `start_relay`.
- [ ] **Step 4: Run** `bash …/ns-test.sh relay`. Expected: all relay tests PASS, clippy clean.
- [ ] **Step 5: Negative control (not committed):** temporarily make `admit()` always return `Some(0)`; run step 4; expect `many_connector_failures_write_a_limited_number` FAIL; revert; record in the results log.
- [ ] **Step 6: Run the full container script** (no filters). Expected: all PASS.
- [ ] **Step 7: Commit** `feat(tools): SMA-942 limit the rate of relay warnings`.

---

### Task 2: The fd limit — init raise and command limit (spec §6.1, §6.2)

**Files:** Modify `src/exec/ns/protocol.rs`, `src/exec/ns/mod.rs`, `src/exec/ns/init/stage1.rs`, `src/exec/ns/init/harden.rs`, `src/exec/ns/init/stage2.rs`, `tests/os_sandbox_ns/harden.rs`.

**Interfaces:**
- Produces: `InitConfig.max_open_files: u64` (after `max_processes`); `PROTOCOL: u32 = 2`; `NamespaceBuilder::max_open_files(mut self, n: u64) -> Self` (pub, documented like `max_processes`, including "if the worker has a lower hard limit, the command gets that one" and the upgrade note of §6.5); `Settings.max_open_files: u64`; `apply_child_limits(rlimits: &RlimitsWire, max_processes: u64, max_open_files: u64)`.
- Consumes: nothing from Task 1.

- [ ] **Step 1: Write the failing tests:**
  - `ns/mod.rs`: extend `numbers_out_of_range_are_refused` with `max_open_files(15)` → refused with the text `max_open_files must be at least 16`; extend `numbers_at_the_limits_are_accepted` with `max_open_files(16)`; a test `max_open_files_defaults_to_1024` (the built `InitConfig` has 1024).
  - `ns/init/harden.rs` (next to the `RLIMIT_NPROC` test, same fork pattern): `child_nofile_is_soft_and_hard` — after `apply_child_limits(&default, 512, 64)`, `getrlimit(RLIMIT_NOFILE)` == (64, 64); `child_nofile_is_capped_by_the_hard_limit` — set own hard NOFILE to 200 first, then `apply_child_limits(.., 512, 4096)` → (200, 200).
  - `protocol.rs`: the sample `InitConfig` round-trips with `max_open_files`; a frame with `protocol: 1` is refused (existing check, add the case).
  - `tests/os_sandbox_ns/harden.rs` `harden_rlimits_reach_command`: the command also runs `ulimit -Sn; ulimit -Hn`; with `max_open_files(77)` on the builder, assert both lines are `77`.
- [ ] **Step 2: Run** `bash …/ns-test.sh "" harden_rlimits` and the lib filters `nofile`, `numbers_`, `protocol`. Expected: FAIL.
- [ ] **Step 3: Implement.** `grep -rn "InitConfig {" src tests` and add the field everywhere. Stage 1: in `run()` after `prepare` returned the config and before `status_pipe`/`fork`, call a new `fn raise_nofile() -> Result<(), StepError>` (soft := hard via `getrlimit`/`setrlimit`; error `StepError::os(SandboxStep::UserNamespace, "raise RLIMIT_NOFILE")`), on error `fail(&mut channel, e)`. `apply_child_limits` sets `RLIMIT_NOFILE` soft = hard = `max_open_files.min(current hard)` before `apply_rlimits`, with `cannot_start("RLIMIT_NOFILE", …)` on failure. `stage2.rs:326` passes `config.max_open_files`.
- [ ] **Step 4: Run** the full container script. Expected: all PASS.
- [ ] **Step 5: Commit** `feat(tools)!: SMA-942 give the command a limit of open files`. Body: the upgrade note of spec §6.5 (default 1024; use `max_open_files` for more).

---

### Task 3: The fd-handoff test with negative controls (spec §6.4)

**Files:** Modify `tests/os_sandbox_ns/hostile.rs` (new check `fd-flood`), `tests/os_sandbox_ns/harden.rs` (test + sub-worker), `tests/os_sandbox_ns/main.rs` (register test; `__worker` dispatch name), `tests/os_sandbox_ns/e2e.rs` only if `worker_main` needs a new arm.

**Interfaces:**
- Consumes: `max_open_files` (Task 2). Existing: `hostile_cmd(ctx, check)`, `run_worker(ctx, name)`, `e2e::worker_main`, `ns_backend`, `build`, `run`.
- Produces: test `harden_fd_flood_does_not_stop_another_start` (worker name `fd-flood`), sub-worker `fd_flood_worker(rootfs: &str) -> i32`, hostile check `fd-flood <ready-file>`.

- [ ] **Step 1: Write the hostile check `fd-flood <ready-file>`:** open `/dev/null`; loop over new `AF_UNIX SOCK_STREAM` socketpairs, `sendmsg` 253 copies with `SCM_RIGHTS` and `MSG_DONTWAIT` until `ETOOMANYREFS` (on `EAGAIN` keep the pair, take a new one); print `FLOOD <sent>`; create the ready file; sleep until killed. Any other errno → print `FAIL <errno>` and exit 1.
- [ ] **Step 2: Write the sub-worker** (model: `nproc_limit_worker`): read NOFILE; assert hard ≥ 65536 with message "the hard RLIMIT_NOFILE of the test is <n>; the test needs 65536 or more"; set soft = 1024; build backend A (default `max_open_files`) and backend B on separate workspaces; start A's run (`fd-flood /workspace/ready`) on the runtime; poll the host path of A's workspace for `ready` (10 s limit); then run B with `true` and assert `exit_code == Some(0)` (error message names `fd_handoff` if it fails); then let A time out (A gets `.timeout(…)` of a few seconds). Return 0.
- [ ] **Step 3: Register and run** `bash …/ns-test.sh "" harden_fd_flood`. Expected: PASS.
- [ ] **Step 4: Negative control 1 (not committed):** remove the `raise_nofile()` call; run step 3; expect FAIL with `fd_handoff` in the error; revert.
- [ ] **Step 5: Negative control 2 (not committed):** in `apply_child_limits` skip the NOFILE line; make the flooder raise its soft limit to its hard limit first; run step 3 **alone**; expect FAIL at `fd_handoff`; revert both. Record both results and the flooder's `FLOOD <sent>` values in the results log.
- [ ] **Step 6: Run** the full container script. Expected: all PASS.
- [ ] **Step 7: Commit** `test(tools): SMA-942 prove that a flood of fds does not stop another sandbox`.

---

### Task 4: `begin_stop` in `spawn_prepared` (spec §5.2, §5.4)

**Files:** Modify `src/exec/mod.rs` (trait, constant, timeout branch, tests).

**Interfaces:**
- Produces: `SpawnHooks::begin_stop(&mut self) -> Option<Duration>` with default `None` (doc: "Called once on a deadline after a complete setup. `Some(limit)`: the hook has asked the child to end; the run waits up to `limit` before the group kill."); `pub(crate) const STOP_LIMIT: Duration = Duration::from_secs(2);` (doc: why 2 s, spec §5.4).
- Behavior in the timeout branch, before `kill_process_group`: if `setup_done` and `hooks.begin_stop()` is `Some(limit)`, `tokio::time::timeout(limit, child.wait())`; if reaped → disarm the guard, skip the kill and the `GRACE` reap; else `tracing::warn!(target: "paigasus::tools::exec", limit = ?limit, "the sandbox did not end within the stop limit; processes of the sandbox may still run")` then the existing kill + `GRACE` path. `after_spawn` failures (`Ok(Err(_))`) never call `begin_stop`.

- [ ] **Step 1: Write the failing tests** (unix, in `mod.rs` tests; extend `TestHooks` with `stop: Option<(Duration, Box<dyn FnMut() + Send>)>` and a `begin_stops: usize` counter, or a separate `StopHooks` struct):
  - `begin_stop_not_called_on_normal_exit`: command `true`, `Then::Finish`; assert `begin_stops == 0`.
  - `begin_stop_not_called_when_setup_times_out`: `Then::Pend`, short timeout; assert the error is `setup_timed_out` and `begin_stops == 0`.
  - `begin_stop_child_that_ends_in_time_is_not_group_killed`: `GroupMode::NewSession`, command `trap '' TERM; sleep 1000 & echo $! > pid; wait` style where the hook's closure kills only the direct child (`kill(pid_of_shell, SIGKILL)`); the background `sleep` must still be alive after the run (proves no group kill), then the test kills it. Assert `timed_out`, `begin_stops == 1`.
  - `begin_stop_child_that_does_not_end_is_group_killed`: hook returns `Some(100 ms)` and does nothing; assert `timed_out`, the run took ≥ 100 ms, and the `SLEEPER` child is gone (`gone_within`).
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-tools --all-features --lib begin_stop` on macOS and in the container (lib filter `begin_stop`). Expected: FAIL.
- [ ] **Step 3: Implement** as in Interfaces.
- [ ] **Step 4: Run** both again plus `cargo test -p paigasus-helikon-tools --all-features --lib exec::` on macOS. Expected: PASS; no other test changes.
- [ ] **Step 5: Commit** `feat(tools): SMA-942 let a backend end its child before the group kill`.

---

### Task 5: Exact end in the namespace mode (spec §5.2, §5.3, §5.5)

**Files:** Modify `src/exec/ns/mod.rs` (`RunHooks`), `src/exec/ns/init/stage1.rs`, `tests/os_sandbox_ns/e2e.rs`, `tests/os_sandbox_ns/main.rs`.

**Interfaces:**
- Consumes: `SpawnHooks::begin_stop`, `STOP_LIMIT` (Task 4).
- Produces: `RunHooks.lifeline: Option<OwnedFd>`; `begin_stop` takes and drops it, returns `Some(STOP_LIMIT)`. Test `e2e_timeout_returns_after_the_last_process`.

- [ ] **Step 1: Write the failing e2e test `e2e_timeout_returns_after_the_last_process`:** backend with `.timeout(3 s)`; command starts `N` background markers `(<own_sleep marker> >/dev/null 2>&1 &)` (N chosen in step 4, start with 300) and then `sleep 100`. Concurrently (tokio::join!) the test waits until `N` sandbox processes with the marker exist (`in_sandbox`), then records each host `(pid, starttime)` (field 22 of `/proc/<pid>/stat`, parsed after the last `)`). When `run()` returns: one pass over the records, no retry, no sleep: `assert!` that none of `/proc/<pid>/stat` exists with the same starttime (zombies count). Also assert `out.timed_out` and `out.stderr.is_empty()`.
- [ ] **Step 2: Run** `bash …/ns-test.sh "" e2e_timeout_returns` 20 times before the fix (loop in the script call). Expected: FAIL in 20 of 20. If not 20/20: raise `N` (≤ 480) and/or have each marker touch a 32 MiB buffer (a hostile check `hold-mem <MiB> <marker>` instead of `own_sleep`), re-measure; if still not 20/20, **stop and report** (Global Constraints). Record N, the widening and the count.
- [ ] **Step 3: Implement.** `RunHooks`: field change and `begin_stop`. Stage 1: `kill_and_exit` kills, then `let _ = wait_for(stage2);`, then exits; the lifeline branch calls a variant that writes no `say` line (A2); the `pidfd_open failed` and `poll failed` branches keep their `say`. Update the doc comments of the lifeline field and of `supervise`.
- [ ] **Step 4: Run** the test 20 times. Expected: PASS 20 of 20.
- [ ] **Step 5: Negative control 2 (not committed):** remove the `wait_for` in `kill_and_exit`; run 20 times; expect FAIL 20 of 20; revert. Negative control for A2: re-add the `say` on the lifeline branch; run `e2e_group_signals_do_not_stop_the_cleanup` and the new test; expect FAIL (non-empty stderr); revert. Record all counts.
- [ ] **Step 6: Measure the teardown (spec §5.4), not committed:** a scratch variant of the test that logs the time from the deadline to the return of `run()` for (a) 480 sleeping processes, (b) 8 processes each holding 512 MiB touched (or what the container allows; record it), (c) a 200 MiB file in `/tmp`. Expected: each well below 2 s. If not, raise `STOP_LIMIT` to the measured maximum × 3, rounded up to whole seconds, and record why.
- [ ] **Step 7: Run** the full container script. Expected: all PASS, including `e2e_worker_death_kills_sandbox`, `e2e_stage1_death_kills_sandbox` and `e2e_group_signals_do_not_stop_the_cleanup`.
- [ ] **Step 8: Commit** `fix(tools): SMA-942 wait for the end of the sandbox after a timeout`.

---

### Task 6: Documentation (spec §8, §6.5)

**Files:** Modify `crates/paigasus-helikon-tools/README.md`, `docs/book/src/concepts/tools.md`, `src/exec/mod.rs` (rustdoc of `ExecOutput::timed_out`, `kill_process_group`), `src/exec/ns/mod.rs` (rustdoc of `max_open_files`, the lifeline field — if not done in Tasks 2/5), `docs/superpowers/specs/2026-12-13-sma-920-namespace-mode-design.md` (§15 only), `crates/paigasus-helikon/CHANGELOG.md` and `crates/paigasus-helikon-tools/CHANGELOG.md` (under `## [Unreleased]`, create the heading if missing), `docs/superpowers/plans/2026-12-15-sma-942-results.md`.

- [ ] **Step 1: Edit the README "Known limits"** (the three bullets near lines 154-158) and the builder documentation, exactly as spec §8 lists; add the upgrade note (§6.5). Write in ASD-STE100 style like the surrounding text.
- [ ] **Step 2: Edit the book** (`tools.md` near lines 509-523) with the same facts.
- [ ] **Step 3: Edit the rustdoc** items of spec §8.
- [ ] **Step 4: Add SMA-920 §15 entries** (timeout, fd limit, warning rate), each marked "SMA-942", and mark the two old entries as changed by SMA-942. Do not touch §1-§14.
- [ ] **Step 5: Add the upgrade note** under `## [Unreleased]` in both CHANGELOGs: "Breaking: the namespace mode gives each command at most 1024 open files by default (soft and hard). Use `NamespaceBuilder::max_open_files` to raise it."
- [ ] **Step 6: Verify:** `npx markdownlint-cli2 crates/paigasus-helikon-tools/README.md docs/book/src/concepts/tools.md crates/paigasus-helikon/CHANGELOG.md crates/paigasus-helikon-tools/CHANGELOG.md` → "0 issues" with "Linting: 4 files"; `mdbook build docs/book` → no warning (install not required if CI-only: then state that it was not run); `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-tools --all-features --no-deps` → clean.
- [ ] **Step 7: Commit** `docs(tools): SMA-942 describe the exact end, the fd limit and the warning rate`.

---

### Task 7: Final gates

- [ ] **Step 1:** On macOS: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`, `bash scripts/check-breaking-cascade.sh` (expect its PR-only notice or a pass). Expected: all exit 0.
- [ ] **Step 2:** Full container script once more. Expected: all PASS.
- [ ] **Step 3:** `git diff origin/main --stat` matches the file map; no debug code (`grep -rn "dbg!\|eprintln!" ` in the diff).
