# SMA-1021 Cancelled Tool Call on Temporal: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Temporal tool activity that is cancelled by a pause or a reset is retried, and `maximum_attempts: 1` still stops each second run.

**Architecture:** `invoke_tool_inner` reads the run token and returns `Err(ToolCallInterrupted)` for a tool error after a cancel. `TypedRuntime::invoke_tool` maps it to a retryable `ApplicationFailure`. The retry policy of the tool activity lists the failure type and two timeout types as non-retryable when one attempt is permitted. `race_loop` sends heartbeats until the work ends.

**Tech Stack:** Rust, `temporalio-sdk` / `-client` / `-common` 1.0, tokio, the `temporal` CLI dev server.

**Spec:** `docs/superpowers/specs/2026-12-23-sma-1021-cancelled-tool-call-temporal-design.md`

## Correction during Task 3

A live test showed that the server runs no timeout for a paused activity. The
`TemporalTimeout:*` names have no effect. Task 3 removes them from the code of Task 1, and it
replaces two of its live tests. The spec has the current design. Where a task below
disagrees with the spec, the spec is correct.

## Global Constraints

- Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-1021`. Do not run git commands that move HEAD or a branch. Do not use `git add -A`, `git stash` or `git push`.
- Run long cargo commands in the foreground. Do not end before they finish.
- All paths below are relative to `crates/paigasus-helikon-runtime-temporal/`, unless they start with `docs/`.
- No public API change, no change to `core`, no version bump, no CHANGELOG edit, no new Cargo feature or dependency.
- Exact names: `ToolCallInterrupted`, `TemporalTimeout:Heartbeat`, `TemporalTimeout:StartToClose`.
- Exact message: `the tool call was cancelled and ended with an error; it can have run in part: <tool error>`.
- Each `tracing` macro has `target: "paigasus::runtime_temporal::activities"`.
- Comments and documentation use Simplified Technical English: short sentences, active voice.
- Before each commit, run `cargo fmt --all` and `cargo clippy -p paigasus-helikon-runtime-temporal --all-features --all-targets -- -D warnings`.
- Commit prefix: `fix(runtime-temporal): SMA-1021 …`, `test(runtime-temporal): SMA-1021 …` or `docs(runtime-temporal): SMA-1021 …`. End each message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

- A user already lists `ToolCallInterrupted` with one attempt: no duplicate name (Task 1).
- `maximum_attempts: Some(0)` means no limit: the opt-out must not apply (Task 1).
- A tool cancels its own child token and fails: a normal tool error, no endless retry (Task 1).
- A tool ignores the cancel and succeeds later: its result counts, with one run (Tasks 1 and 3).
- A worker cannot end a paused attempt with one attempt permitted: no second run (Task 3).

---

### Task 1: Classify the cancelled call and keep the opt-out

**Files:**
- Modify: `src/activities.rs` (constant, error type, `invoke_tool_inner`, `TypedRuntime::invoke_tool`, tests)
- Modify: `src/workflow.rs` (`build_activity_config`, tests)

**Interfaces:**
- Produces, in `src/activities.rs`:
  - `pub(crate) const TOOL_CALL_INTERRUPTED_TYPE: &str = "ToolCallInterrupted";`
  - `#[derive(Debug)] pub(crate) struct ToolCallInterrupted { pub(crate) error: String }`
  - `pub(crate) async fn invoke_tool_inner<Ctx>(def, run_ctx, call) -> Result<ToolCallOutcome, ToolCallInterrupted>`
  - `fn tool_call_interrupted_to_activity_error(e: ToolCallInterrupted) -> ActivityError`
- Produces, in `src/workflow.rs`: `fn tool_retry_policy(cfg: &RetryPolicyConfig) -> Option<RetryPolicy>`, used only for `tool_activity_spec`.
- `DurableAgentRuntime::invoke_tool` keeps its signature.

- [ ] **Step 1: Write the failing tests in `src/activities.rs`**

Put them after the `invoke_tool_inner` tests. Add a test tool `CancelTool`, name `"canceltool"`, that fires a token inside `invoke` and then returns a set result:

```rust
struct CancelTool {
    /// The token to fire. `None` fires the token of the tool call itself.
    fire: Option<CancellationToken>,
    result: Mutex<Option<Result<ToolOutput, ToolError>>>,
}
```

Add `runtime_with_tool(tool, posture) -> TypedRuntime<()>`, as `runtime_with` does for a model. Call `TypedRuntime::invoke_tool("agent-1", call, None, run_token)` in these tests:

| Test | Setup | Assertion |
|---|---|---|
| `invoke_tool_error_after_cancel_is_interrupted` | fires the run token, returns `Err(ToolError::Other(anyhow!("boom")))` | `ActivityError::Application`: `!is_non_retryable()`, `type_name() == Some("ToolCallInterrupted")`, category `Benign`, `source_error().to_string()` equals `the tool call was cancelled and ended with an error; it can have run in part: boom` |
| `invoke_tool_ok_after_cancel_is_the_outcome` | fires the run token, returns `Ok` | `Ok(outcome)` with `outcome.result.is_ok()` |
| `invoke_tool_error_without_cancel_is_the_outcome` | a tool that only returns the error `boom` | `Ok(outcome)` with `outcome.result == Err("boom")` |
| `invoke_tool_that_cancels_its_own_token_is_the_outcome` | `fire: None`, returns the error `boom` | the same as the row above |
| `invoke_tool_denied_after_cancel_is_the_outcome` | the run token is cancelled before the call; the posture is `PermissionMode::DontAsk` | `Ok(outcome)`; the error starts with `permission denied` |

- [ ] **Step 2: Write the failing tests in `src/workflow.rs`**

Use the existing `cfg` helper and `build_activity_config`, and read `config.tool_activity_spec.to_options().retry_policy`.

- `one_tool_attempt_makes_cancel_and_timeouts_non_retryable`: tool config with `Some(1)` and `vec!["MyError", "ToolCallInterrupted"]`. The names are exactly `["MyError", "ToolCallInterrupted", "TemporalTimeout:Heartbeat", "TemporalTimeout:StartToClose"]`. The model config also has `Some(1)`, and its list is empty.
- `other_tool_attempt_limits_add_no_names`: for `Some(0)` and `Some(2)`, the list is empty. For the default config, `retry_policy` is `None`.

- [ ] **Step 3: Run the tests and see the correct failures**

Run: `cargo test -p paigasus-helikon-runtime-temporal --lib`
Expected: `invoke_tool_error_after_cancel_is_interrupted` and `one_tool_attempt_makes_cancel_and_timeouts_non_retryable` FAIL on their assertions. The other new tests pass, because they pin behavior that must not change.

- [ ] **Step 4: Implement the classification and the mapping in `src/activities.rs`**

- Return `Err(ToolCallInterrupted { error })` only if the outcome is `Err(error)`, the event is `None`, and `run_ctx.cancel().is_cancelled()`. Read the run token after `execute_tool_call` returns. Do not read the token of `tool_ctx`.
- Build the failure as `call_model_error_to_activity_error` does: retryable, type name from the constant, `Benign`. Write one `tracing::info!` line without the tool error and one `tracing::debug!` line with it.
- Update the rustdoc of `invoke_tool_inner`: the four rows of the classification table, and why a denial counts. Its statement that it "never returns an `Err` of its own" is now false.
- Adapt the two existing `invoke_tool_inner` tests with `.expect("no cancel occurred")`.

- [ ] **Step 5: Implement `tool_retry_policy` in `src/workflow.rs`**

It calls `to_proto_retry_policy`. If `maximum_attempts == 1`, it appends each of the three names that the list does not contain, in the order above. The comment gives the reason: the server permits one more run for each retryable failure of a paused activity, and it does not check the limit.

- [ ] **Step 6: Run the tests**

Run: `cargo test -p paigasus-helikon-runtime-temporal --lib`
Expected: PASS.

- [ ] **Step 7: Commit** `src/activities.rs` and `src/workflow.rs` with `fix(runtime-temporal): SMA-1021 retry a tool call that was cancelled and failed`.

---

### Task 2: Send heartbeats until the work ends

**Files:**
- Modify: `src/activities.rs` (`race_loop`, its rustdoc, tests)

**Interfaces:**
- `race_loop` keeps its signature.

- [ ] **Step 1: Write the failing test `race_loop_heartbeats_after_cancel`**

Use `#[tokio::test(start_paused = true)]` if tokio's `test-util` feature is already active for this crate. If not, use real time, as `race_loop_heartbeats_until_work_done` does. The work sleeps 100 ms, `cancelled` is ready at once, and the interval is 10 ms. Count the heartbeats and the `on_cancel` calls. Assert that the result arrives, that at least 2 heartbeats occurred, and that `on_cancel` ran once.

- [ ] **Step 2: Run it**

Run: `cargo test -p paigasus-helikon-runtime-temporal --lib race_loop`
Expected: the new test FAILS on the heartbeat count. The two existing tests pass.

- [ ] **Step 3: Implement**

In the cancel branch, call `on_cancel` and continue the loop. Disable the branch after that: `on_cancel` is `FnOnce`, and the `cancelled` future must not be polled again after it is complete. Keep the `biased` order. Correct the comment in the branch and the rustdoc of `race_loop` and `race_with_activity_cancellation`: heartbeats continue, and `start_to_close` limits an attempt that never ends.

- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-runtime-temporal --lib`. Expected: PASS.

- [ ] **Step 5: Commit** `src/activities.rs` with `fix(runtime-temporal): SMA-1021 send heartbeats until a cancelled activity ends`.

---

### Task 3: Live tests

**Files:**
- Modify: `tests/temporal_live.rs`

**Interfaces:**
- Consumes: the behavior of Tasks 1 and 2.
- Produces: `OperatorRun`, the generalized `CutTurnRun`. It holds the short activity name (`"call_model"` or `"invoke_tool"`), and `pending_activity()` returns only an activity whose type name ends with it. Move the pause, wait-for-`Paused` and unpause code of the existing pause test into its methods. `last_failure_type_of_model_activity` gets the activity name as a parameter.

- [ ] **Step 1: Generalize the helper with no change to the three SMA-1020 tests' assertions**

- [ ] **Step 2: Add the tools**

- `CancelOnceTool`: the first call touches `entered_path`, waits for `ctx.cancel().cancelled()`, touches `ended_path` and returns the error `cancelled by the token`. Each later call returns `Ok({"ok": true})`. It counts its calls.
- `SlowTool`: touches `entered_path`, ignores the token, sleeps 30 s and returns `Ok({"ok": true})`. It counts its calls.
- `AlwaysBlockTool` gets a call counter and an `entered_path`. Adapt its present user.

- [ ] **Step 3: Add the tests**

Use `scripted_model(Some(<tool>), "done")`, `heartbeat: Some(HEARTBEAT)`, and `tool_start_to_close` of 60 s unless the table says otherwise. "Model saw" means the text of the `Item::ToolResult` in the second request of the `RequestLog`. In each test except the last one, the run completes with `final_output == "done"`.

| Test | Action | Attempts | Assertions |
|---|---|---|---|
| `reset_tool_activity_reruns_the_call` | reset | 5 | 2 calls; the model saw `{"ok":true}` and no `cancelled`; last failure type `ToolCallInterrupted` |
| `paused_tool_activity_reruns_the_call_after_unpause` | pause, wait for `Paused`, unpause | 5 | while paused: 1 call, last failure type `ToolCallInterrupted`; at the end: 2 calls, the model saw `{"ok":true}` |
| `pause_with_one_tool_attempt_does_not_rerun` | pause, no unpause | 1 | 1 call; the model saw `it can have run in part: cancelled by the token` |
| `reset_with_one_tool_attempt_does_not_rerun` | reset | 1 | the same as the row above |
| `paused_tool_that_ignores_the_cancel_keeps_its_result` | `SlowTool`, pause, no unpause | 5 | 1 call; the model saw `{"ok":true}` |
| `pause_with_one_tool_attempt_does_not_rerun_after_a_timeout` | `AlwaysBlockTool`, `tool_start_to_close` 20 s, pause, no unpause | 1 | 1 call; the model saw `tool activity failed` |
| `cancel_during_a_tool_call_returns_cancelled` | cancel the run as `cancel_returns_cancelled_and_persists_partial` does, then wait for `ended_path` before the worker stops | 5 | `Err(RunError::Cancelled)`; 1 call |

- [ ] **Step 4: Start a dev server** in the background, on free ports so that no other server is used:

`temporal server start-dev --headless --port 7239 --http-port 7240`

Stop this process at the end of the task.

- [ ] **Step 5: Prove that the tests find the defect**

Write the base version of the two source files over the current ones:

```bash
B=3137f594; C=crates/paigasus-helikon-runtime-temporal
for f in activities workflow; do git show $B:$C/src/$f.rs > $C/src/$f.rs; done
```

Run: `TEMPORAL_TEST_SERVER=localhost:7239 HELIKON_REQUIRE_TEMPORAL=1 cargo test -p paigasus-helikon-runtime-temporal --test temporal_live -- --test-threads=1 tool`

Expected: `reset_tool_activity_reruns_the_call` FAILS, because the model saw `cancelled by the token` after 1 call. Record the result of each new test. If this test passes, or if a test that must detect a second run (`…_after_a_timeout`, `…_keeps_its_result`) passes, STOP and report it. The evidence in the spec is then wrong.

Restore the files: `git checkout HEAD -- crates/paigasus-helikon-runtime-temporal/src`. Then `git status --short` shows only the test file.

- [ ] **Step 6: Run the full live suite with the fix**

Run the same command without the `tool` filter. Expected: all tests PASS.

- [ ] **Step 7: Commit** `tests/temporal_live.rs` with `test(runtime-temporal): SMA-1021 cover pause and reset of a tool activity`.

---

### Task 4: Documentation

**Files:**
- Modify: `src/lib.rs`, `src/worker.rs`, `README.md`, `docs/book/src/concepts/runtimes.md` (from the repository root)

- [ ] **Step 1: `src/lib.rs`**

- "Tool errors": a tool error after a cancel is the exception. Link to the section below.
- "Crash-retry vs error-retry": add "Interrupted tool calls" after "Interrupted model calls". State the rule, the type name `ToolCallInterrupted`, the triggers, that an `Ok` result and a denial count, that a real error after the cancel also causes a retry, and that a retry repeats the authorization.
- "Tool idempotency under crash-retry": correct `max_attempts` to `maximum_attempts`. With one attempt the run does not fail: the model gets a `tool activity failed: …` result, and the run continues. A pause does not cause a second run. State the two exceptions: a tool that panics while its activity is paused, and a call that a worker of an older version scheduled.
- With more than one attempt, each pause permits one more run.
- "Heartbeats": replace the two sentences "A cancelled tool call is not retried. It returns its outcome to the model as data." State that heartbeats continue after a cancel until the call ends.

- [ ] **Step 2: `src/worker.rs`**

- `RetryPolicyConfig::maximum_attempts`: `Some(1)` disables retries, but a paused model activity can run again after the unpause.
- `tool_retry_policy`: with `Some(1)`, the worker also makes `ToolCallInterrupted` and the heartbeat and start-to-close timeouts non-retryable, so that a pause does not run the tool again. (Corrected: only `ToolCallInterrupted`.)

- [ ] **Step 3: `README.md` ("Retry Semantics") and `docs/book/src/concepts/runtimes.md`**

Give the same rule in short form, and make the same two corrections.

- [ ] **Step 4: Verify**

```bash
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-runtime-temporal --all-features --no-deps
cargo test -p paigasus-helikon-runtime-temporal --doc
mdbook build docs/book
bash scripts/check-book-sync.sh
grep -rn "max_attempts: 1\|run fails instead" crates/paigasus-helikon-runtime-temporal/src crates/paigasus-helikon-runtime-temporal/README.md docs/book/src
```

Expected: the first four commands succeed. The `grep` finds no match. If `mdbook` is not installed, report it.

- [ ] **Step 5: Commit** the four files with `docs(runtime-temporal): SMA-1021 document the rule for cancelled tool calls`.
