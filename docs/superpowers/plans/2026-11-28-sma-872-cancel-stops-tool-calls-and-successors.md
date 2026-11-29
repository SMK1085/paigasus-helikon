# SMA-872 A Cancel Stops Tool Calls And Successors Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** After the run token fires, no tool call, approved resume call or
workflow child starts, and a cut tool batch ends the run `Cancelled`, not
`MaxTurnsExceeded` or `RunDeferred`.

**Architecture:** Add inline `is_cancelled()` point checks on the **run**
token, with the SMA-869 pattern: per call in `run_tools_concurrent` and
`run_resolved_calls`, one batch exit after the tool batch in the
`ExecuteTools` arm, and two checks around each `AgentUpdated` yield in the
five workflow agents. The runners already turn "no terminal event + token
fired" into `RunError::Cancelled`, so no runner changes.

**Tech Stack:** Rust 2024, tokio, `async_stream`, `tokio_util::CancellationToken`, `tracing`.

**Spec:** `docs/superpowers/specs/2026-11-28-sma-872-cancel-stops-tool-calls-and-successors-design.md`
(read it first; goal numbers below refer to it).

## Global Constraints

- No change to `transition` or `crates/paigasus-helikon-core/src/loop_state.rs`.
- No change in any `paigasus-helikon-runtime-*` `src/` file and no change in `crates/paigasus-helikon-mcp/`.
- No public API change: no new `pub` item, no new `AgentEvent` variant, no changed signature.
- Every new check reads the **run** token: `ctx.cancel()` in the loop body and in the workflow agents, `interceptors.ctx.cancel()` in `run_tools_concurrent` and `run_resolved_calls`. Never `tool_ctx.cancel()` (goal 11).
- Each check is `if <run token>.is_cancelled() { <what the step says>; return; }` (in a call future: `return <not-run outcome>`). No `RunFailed`, no `failure.set`, no `OnRunComplete`.
- Not-run text on the resume path: `"tool call did not run: the run ended before the resume completed"` (`NOT_RUN`, `resume_exec.rs:21`).
- Skipped normal call and deferred call of a cut batch: the session closes them with `CANCELLED_TOOL_CALL_TEXT` = `"tool call did not complete (run cancelled/timed out)"` (`session.rs:1029`). The loop yields no `ToolOutputItem` for them.
- New span field: `paigasus.tool.not_run = true` on the `tool.execute` span of a call that did not run.
- Commit types: `fix(core): SMA-872 …` for code (with its tests), `docs(docs): SMA-872 …` for the book. Both scopes are in `.versionrc`.
- Do not hand-bump a crate version or edit a CHANGELOG. release-plz gives core a patch bump.
- Before each commit: `cargo fmt --all` and `cargo clippy --workspace --all-features --all-targets -- -D warnings`.
- Work in the foreground. Do not background a cargo command. Do not end a task before its test command reports a final status.
- Do not run a git command that moves `HEAD` or a branch, or that touches the stash. Stage by explicit path; never `git add -A` or `git add .`.
- Test rules (spec §5): fire the **run** token (a captured clone of the token given to `with_cancel`, or `ctx.cancel()` inside a hook or a `MockAgent`), never `ToolContext::cancel()` except in the goal 11 test. Never go pending after the cancel. Each new behaviour test fails on the unpatched code, or with its check removed (the mutation step says which).

## Review Focus

1. A `PreToolUse` hook that fires the token **and** denies: the call keeps its real deny result, and the run ends `Cancelled`. Pinned by `deny_after_cancel_keeps_the_deny_result` (Task 2).
2. A resume with one `Approved` and one `Denied` call where the re-check fires the token: the denied call keeps `"permission denied: no"`. Pinned by `cancel_in_recheck_keeps_the_denied_result` (Task 3).
3. A `ParallelAgent` with a duplicate key and a pre-fired token must still end `RunFailed`. Pinned by `duplicate_key_with_prefired_token_still_fails` (Task 4).
4. An empty `SequentialAgent` or `ParallelAgent` with a pre-fired token must still end `RunCompleted` (no check before the terminal). Pinned by `empty_workflows_with_prefired_token_still_complete` (Task 4).
5. A caller with no runner (the MCP server path): a cut last-turn batch must end the raw stream with **no** terminal event, not `RunFailed { "max turns …" }`. Pinned by `cut_last_turn_batch_has_no_terminal_without_a_runner` (Task 1).

## File Structure

| File | Change |
|---|---|
| `crates/paigasus-helikon-core/src/agent.rs` | `ConcurrentOutcome::NotRun`, per-call checks A/A2/B, `paigasus.tool.not_run` span field, batch exit, safeguard arm, post-resume check |
| `crates/paigasus-helikon-core/src/resume_exec.rs` | `NOT_RUN` to `pub(crate)`, `not_run_outcome`, two per-call checks |
| `crates/paigasus-helikon-core/src/workflow.rs` | two start checks in `SequentialAgent`, `LoopAgent`, `ParallelAgent`; hoist the duplicate-key validation; rustdoc |
| `crates/paigasus-helikon-core/src/graph.rs`, `swarm.rs` | two start checks; rustdoc |
| `crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs` | new fixtures and tests for goals 1, 2, 4–7, 11; comment updates |
| `crates/paigasus-helikon-runtime-tokio/tests/deferred.rs` | resume tests (goal 3) |
| `crates/paigasus-helikon-core/tests/common/mod.rs` | `collect_cancel_on_agent_updated`, `agent_updated_names` |
| `crates/paigasus-helikon-core/tests/workflow_sequential.rs`, `workflow_loop.rs`, `workflow_parallel.rs`, `graph.rs`, `swarm.rs` | workflow tests (goals 8, 9); change of pre-fired tests |
| `crates/paigasus-helikon-core/tests/workflow_tracing.rs` | span test for a not-run call |
| `docs/book/src/concepts/agent-loop.md`, `observability-evaluation.md`, `multi-agent-patterns.md` | book text |

---

### Task 1: The batch exit (goals 4, 5, 6)

**Files:**
- Modify: `crates/paigasus-helikon-core/src/agent.rs:1620-1678` (the `NextAction::ExecuteTools` arm)
- Modify: `crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs` (fixtures after line 263; tests at the end; comments at lines 321-323 and 396-397)

**Interfaces:**
- Consumes: `CancelScriptModel`, `Step`, `text_agent`, `run_context_with_cancel`, `run_context_with_session_and_cancel`, `CountingTool`, `CountingCheckpoint`, `tool_call_turn`, `late_text_turn` (all exist); `paigasus_helikon_core::{open_deferrals, SessionEvent, PermissionPolicy, PermissionDecision}`.
- Produces (test fixtures in `cancel_boundaries.rs`, used by Task 2):

```rust
const CANCELLED: &str = "tool call did not complete (run cancelled/timed out)";
impl CountingTool {
    /// A counting tool with this name. `new(cancel)` stays `named("count", cancel)`.
    fn named(name: &str, cancel: Option<CancellationToken>) -> Arc<Self>;
}
/// One model turn with two tool calls: `c0` to `a`, `c1` to `b`, then `Finish(ToolCalls)`.
fn two_call_turn(a: &str, b: &str) -> Vec<Step>;
/// `RunConfig` with `parallel_tool_call_limit = 1`.
fn limit_one() -> RunConfig;
/// `limit_one()` with `max_turns = 1` (set the pub field; `RunConfig` is non_exhaustive).
fn last_turn() -> RunConfig;
/// Defers every call to `pay`; allows the rest.
struct DeferPay;
/// The text of each `ToolReturned` for `call_id` in `events`, in log order.
fn returned_texts(events: &[SessionEvent], call_id: &str) -> Vec<String>;
```

- [ ] **Step 1: Write the tests** in `cancel_boundaries.rs`. Add a `name: String` field to `CountingTool` and return it from `name()`.

  - `cancel_during_last_turn_tools_is_cancelled` (goal 4): model `[tool_call_turn("count")]`, `CountingTool::new(Some(token.clone()))`, `TokioRunner.run(..., last_turn())` → `assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}")`.
  - `cancel_during_last_turn_tools_is_cancelled_streamed`: the same through `run_streamed`, events collected → no `RunFailed { error }` with `error.contains("max turns")`; `events.last()` is `RunFailed { error } if error == "run cancelled"`.
  - `cut_last_turn_batch_has_no_terminal_without_a_runner` (Review Focus 5): `let mut agent = text_agent(...); agent.config.max_turns = 1;` then `agent.run(run_context_with_cancel(token), AgentInput::from_user_text("go")).await.unwrap()` collected raw → `!events.iter().any(AgentEvent::is_terminal)`.
  - `cancel_during_deferred_batch_is_cancelled` (goal 5): model `[two_call_turn("pay", "count")]`; tools `CountingTool::named("pay", None)` and `CountingTool::new(Some(token.clone()))`; ctx = `run_context_with_session_and_cancel(session, token).with_permission_policy(Arc::new(DeferPay)).with_deferred_tool_calls(true)`; `run_streamed(..., limit_one())`. Assert: no `ApprovalRequested`, no `RunDeferred`, last event is `RunFailed { "run cancelled" }`; with `let log = session.events(None).await.unwrap()`: `open_deferrals(&log).is_empty()`, `returned_texts(&log, "c0") == [CANCELLED]`, `returned_texts(&log, "c1")` has one text that is not `CANCELLED` and contains `"ok"`.
  - `finished_call_keeps_its_result_after_cancel_on_last_turn` (goal 6): model `[tool_call_turn("count")]`, cancelling `CountingTool`, `MemorySession`, `run(..., last_turn())` → `Err(Cancelled)`; `returned_texts(&log, "c0")` has one text, not `CANCELLED`, contains `"ok"`.
  - `finished_call_keeps_its_result_after_cancel_on_earlier_turn` (goal 6): the same with `[tool_call_turn("count"), late_text_turn()]` and `RunConfig::default()`; also `model.calls() == 1`.
  - `consumer_cancel_on_tool_output_skips_the_checkpoint`: model `[tool_call_turn("count"), late_text_turn()]`, `CountingTool::new(None)`, a `CountingCheckpoint` on `run_context_with_cancel(token.clone()).with_turn_checkpoint(...)`. Through `run_streamed`, poll the events by hand and call `token.cancel()` when a `ToolOutputItem` arrives (pattern: `cancel_on_handoff_item_starts_no_target`). Assert checkpoint calls `0`, `model.calls() == 1`, last event `RunFailed { "run cancelled" }`.

- [ ] **Step 2: Run the tests on the unpatched code**

  Run: `cargo test -p paigasus-helikon-runtime-tokio --test cancel_boundaries`
  Expected: the three `cancel_during_*` tests, `cut_last_turn_batch_has_no_terminal_without_a_runner` and `finished_call_keeps_its_result_after_cancel_on_last_turn` FAIL (the last one because `main` returns `MaxTurnsExceeded`, not `Cancelled`). `finished_call_keeps_its_result_after_cancel_on_earlier_turn` and `consumer_cancel_on_tool_output_skips_the_checkpoint` PASS (guards). The spec (corrected 2026-11-29) agrees that the `on_earlier_turn` variant passes on `main`. If it fails, stop and report it.

- [ ] **Step 3: Implement the batch exit** in the `ExecuteTools` arm, directly after `for ev in denied { yield ev; }` and before `let mut outcomes`:

```rust
// A cut batch ends the run as Cancelled. Finished calls keep their real
// result; the session closes skipped and deferred calls.
if ctx.cancel().is_cancelled() {
    for r in results {
        if let ConcurrentOutcome::Done(o) = r {
            yield crate::AgentEvent::ToolOutputItem { item: crate::Item::ToolResult {
                call_id: o.call_id,
                content: o.result.unwrap_or_else(|e| vec![crate::ContentPart::Text { text: e }]),
            } };
        }
    }
    return;
}
```

  The deferral slot is not written, and `conversation` and `tx_input` do not change. Keep the check at the start of the arm and the `TurnStarted` check.

- [ ] **Step 4: Update comments.** `cancel_between_turns_makes_no_second_model_call` (line 321) and `cancel_while_a_tool_runs_is_cancelled` (line 396): the batch exit, not check 2 at `TurnStarted`, now stops these runs. Say so in one sentence each.

- [ ] **Step 5: Run the tests.** Same command. Expected: PASS.

- [ ] **Step 6: Mutation checks.** (a) Remove the `for r in results { … }` loop (keep `return`): both `finished_call_keeps_*` tests FAIL. (b) Remove the whole batch exit: the three `cancel_during_*` tests FAIL. (c) Remove the `TurnStarted` check (agent.rs ~1282): `consumer_cancel_on_tool_output_skips_the_checkpoint` FAILS. Restore each and run again: PASS. Report all results.

- [ ] **Step 7: Regression guards (goal 10).** Run `cargo test -p paigasus-helikon-core --test failure_slot` (`max_turns_exceeded_is_recorded_as_structured_error`, `end_to_end_max_turns_collects_as_run_error_agent`) and `cargo test -p paigasus-helikon-runtime-tokio --test deferred` (`deferral_round_trip_stores_raw_args`). Expected: PASS.

- [ ] **Step 8: Commit**

```bash
git add crates/paigasus-helikon-core/src/agent.rs \
  crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs
git commit -m "fix(core): SMA-872 end a cut tool batch as cancelled"
```

---

### Task 2: Per-call checks in the normal path (goals 1, 2, 7, 11)

**Files:**
- Modify: `crates/paigasus-helikon-core/src/agent.rs:601-608` (`ConcurrentOutcome`), `:655-679` (`tool_execute_span`), `:766-860` (the call future), `:1639-1654` (the normal-path match)
- Modify: `crates/paigasus-helikon-core/src/resume_exec.rs:19-21`, `:118-131`
- Modify: `crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs`
- Modify: `crates/paigasus-helikon-core/tests/workflow_tracing.rs` (one test at the end)

**Interfaces:**
- Consumes: Task 1 fixtures; `run_with_limit`, `invoke_and_finalize`; `paigasus_helikon_core::{ApprovalHandler, ApprovalOutcome}`; `run_under_capture` and `CapturedSpan` in `workflow_tracing.rs`.
- Produces:

```rust
// agent.rs
enum ConcurrentOutcome {
    Done(crate::ToolCallOutcome),
    Deferred(crate::PendingToolCall),
    /// The call did not run because the run token fired. It gets no result in
    /// the stream; the session closes it as cancelled.
    NotRun { call_id: String },
}
// resume_exec.rs
pub(crate) const NOT_RUN: &str = "tool call did not run: the run ended before the resume completed";
/// The outcome of a resolved call that did not run: `Ok([Text NOT_RUN])`.
pub(crate) fn not_run_outcome(call_id: String) -> ToolCallOutcome;
```

  `not_run_results` uses `not_run_outcome` for its items, so the bytes stay the same.

- Test fixtures (in `cancel_boundaries.rs`):

```rust
/// Counts `PreToolUse` events. On the first one it fires the run token
/// (`ctx.cancel().cancel()`), and returns `Deny { reason }` when `deny` is set.
struct CancelOnFirstPreToolUse { seen: AtomicUsize, deny: Option<String> }
/// Returns `PermissionDecision::AskUser { prompt: "ok?" }` for every call.
struct AskAll;
/// Counts `decide` calls, fires `cancel` when set, returns `ApprovalOutcome::Allow`.
struct CountingApproval { calls: AtomicUsize, cancel: Option<CancellationToken> }
```

- [ ] **Step 1: Write the tests** in `cancel_boundaries.rs`. Each runs through `TokioRunner.run` and asserts `Err(RunError::Cancelled)`.

  - `cancel_in_pre_tool_use_hook_runs_no_tool` (goal 1): `[tool_call_turn("count")]`, `CountingTool::new(None)`, the hook with `deny: None`, `AskAll`, `CountingApproval { cancel: None }`. Assert `tool.calls() == 0` and `approval.calls == 0`.
  - `cancel_in_approval_handler_runs_no_tool` (goal 1): no hook, `AskAll`, `CountingApproval { cancel: Some(token.clone()) }`. Assert `approval.calls == 1` and `tool.calls() == 0`.
  - `cancel_in_first_call_hook_skips_sibling_call` (goal 2): `two_call_turn("count", "count")`, `limit_one()`, the hook with `deny: None`. Assert `hook.seen == 1` and `tool.calls() == 0`.
  - `skipped_call_is_closed_as_cancelled` (goal 7): `two_call_turn("first", "second")`, `CountingTool::named("first", Some(token.clone()))`, `CountingTool::named("second", None)`, `limit_one()`, `MemorySession`. Assert `second.calls() == 0`, `returned_texts(&log, "c1") == [CANCELLED]`, and `returned_texts(&log, "c0")` is one text that is not `CANCELLED`.
  - `deny_after_cancel_keeps_the_deny_result` (Review Focus 1): `[tool_call_turn("count")]`, the hook with `deny: Some("no".into())`, `MemorySession`. Assert `tool.calls() == 0` and `returned_texts(&log, "c0") == ["blocked by PreToolUse hook: no"]`.
  - `tool_cancelling_its_own_token_does_not_end_the_run` (goal 11): a local `SelfCancelTool` (name `"self_cancel"`) whose `invoke` calls `ctx.cancel().cancel()` on its `ToolContext` and returns `Ok`. Model: `paigasus_helikon_deferral_testkit::RequestLog::with_scripts` with turn 1 = two tool calls (`c0` → `self_cancel`, `c1` → `count`, `Finish(ToolCalls)`) and turn 2 = text `"done"` + `Finish(Stop)`. `limit_one()`, no cancel on the run token. Assert `Ok(r)` with `r.stop_reason == StopReason::Completed` and `r.final_output == "done"`, `count.calls() == 1`, `model.requests().len() == 2`, and `assert_tool_calls_paired(&model.requests()[1].messages)`.

  In `workflow_tracing.rs`, `not_run_call_marks_its_tool_span`: inside `run_under_capture`, run an `LlmAgent` (core `common::MockModel` with one tool-call turn to `common::MockTool::new("t", json!({}))`) on `RunContext::ephemeral(())` with a hook that calls `ctx.cancel().cancel()` on `PreToolUse`, and drain the raw stream. Assert one span named `"tool.execute"` has `fields["paigasus.tool.not_run"] == "true"`.

- [ ] **Step 2: Run the tests on the unpatched code**

  Run: `cargo test -p paigasus-helikon-runtime-tokio --test cancel_boundaries` and `cargo test -p paigasus-helikon-core --test workflow_tracing not_run_call_marks_its_tool_span`
  Expected: the first four tests and the span test FAIL. `deny_after_cancel_keeps_the_deny_result` and `tool_cancelling_its_own_token_does_not_end_the_run` PASS (guards: on `main` the deny result is yielded before the `TurnStarted` check returns).

- [ ] **Step 3: Implement**

  - Add `NotRun { call_id }` to `ConcurrentOutcome`, with the doc comment above.
  - `tool_execute_span`: add `paigasus.tool.not_run = tracing::field::Empty`. Extend its doc comment by one sentence.
  - In the call future (bind `let run_cancel = interceptors.ctx.cancel();` once, before `calls.iter().map`):
    - Check A: first statement of `async move`.
    - Check A2: after `let mut args = pre.replacement.unwrap_or(orig_args);`, before `authorize_detailed`.
    - Check B: in the `Some(t)` arm, before `invoke_and_finalize`. Change the arm to return `NotRun` from the future.
    - Each check: `tracing::Span::current().record("paigasus.tool.not_run", true); return ConcurrentOutcome::NotRun { call_id };`.
  - Normal path (`for r in results`): before the loop, `debug_assert!(results.iter().all(|r| !matches!(r, ConcurrentOutcome::NotRun { .. })), "a NotRun outcome reached the normal tool path");`. Add the arm `ConcurrentOutcome::NotRun { call_id }`: push `Item::ToolResult` with `[Text NOT_RUN]` to `conversation` and `crate::resume_exec::not_run_outcome(call_id)` to `outcomes`.
  - `resume_exec.rs`: make `NOT_RUN` `pub(crate)`, add `not_run_outcome`, use it in `not_run_results`.
  - Fix the `let ConcurrentOutcome::Done(outcome) = &outcomes[0] else` unit test (agent.rs ~2159) only if it stops compiling.

- [ ] **Step 4: Run the tests.** Same commands. Expected: PASS.

- [ ] **Step 5: Mutation checks.** (a) Remove check A: `cancel_in_first_call_hook_skips_sibling_call` FAILS (`skipped_call_is_closed_as_cancelled` still passes, because check A2 also skips the sibling call). (b) Remove check A2: `cancel_in_pre_tool_use_hook_runs_no_tool` FAILS (`approval.calls == 1`). (c) Remove check B: `cancel_in_approval_handler_runs_no_tool` FAILS. (d) Change check A to read `tool_ctx.cancel()`: `tool_cancelling_its_own_token_does_not_end_the_run` FAILS. Restore and run again: PASS. Report all results.

- [ ] **Step 6: Run the core and runtime-tokio suites**

  Run: `cargo test -p paigasus-helikon-core -p paigasus-helikon-runtime-tokio --all-features`
  Expected: PASS. If `trybuild_ui` fails, run it on the unpatched commit too and report whether it also fails there.

- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-core/src/agent.rs crates/paigasus-helikon-core/src/resume_exec.rs \
  crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs \
  crates/paigasus-helikon-core/tests/workflow_tracing.rs
git commit -m "fix(core): SMA-872 start no tool call after a cancel"
```

---

### Task 3: Per-call checks on the resume path (goal 3)

**Files:**
- Modify: `crates/paigasus-helikon-core/src/resume_exec.rs:63-112` (the call future of `run_resolved_calls`)
- Modify: `crates/paigasus-helikon-core/src/agent.rs:1208-1223` (after the resume results are yielded)
- Modify: `crates/paigasus-helikon-runtime-tokio/tests/deferred.rs` (after `prefired_cancel_on_resume_runs_no_approved_call`, line 959)

**Interfaces:**
- Consumes: `not_run_outcome` (Task 2); `deferred_session`, `PayTool`, `pay_agent`, `resolve_all`, `labels`, `open_ids`, `NOT_RUN`, `text_turn`, `RequestLog` in `deferred.rs`.
- Produces (fixture in `deferred.rs`):

```rust
/// Defers `pay` (`Defer { prompt: "pay?" }`). On each `check` it counts and
/// fires the run token (`ctx.cancel().cancel()`).
struct CancelOnCheck { checks: AtomicUsize }
```

  `run_resolved_calls` keeps its return type. A not-run call returns `not_run_outcome(call_id)`, so the call site yields it as a `ToolOutputItem` with the `NOT_RUN` text and puts it in `conversation`.

- [ ] **Step 1: Write the tests.** Both use `deferred_session(&["call_1", "call_2"])`, the resume ctx `RunContext::ephemeral(()).with_session(session.clone()).with_permission_policy(policy.clone()).with_deferred_tool_calls(true)` and `TokioRunner.run(&agent, ctx, input, RunConfig::new().with_parallel_tool_call_limit(NonZeroUsize::new(1).unwrap()))`.

  - `cancel_in_recheck_runs_no_approved_call`: `resolve_all(&session, ToolResolution::Approved)`. Assert `Err(RunError::Cancelled)`, `pay.calls().len() == 0`, `policy.checks == 1`, the last three labels are `[format!("tool_returned(call_1, {NOT_RUN})"), format!("tool_returned(call_2, {NOT_RUN})"), "user_message(next)"]`, and `open_ids(&session).await.is_empty()`.
  - `cancel_in_recheck_keeps_the_denied_result` (Review Focus 2): resolve the first open id `Approved` and the second `Denied { reason: "no" }`. Assert `Err(Cancelled)`, `pay.calls().len() == 0`, the labels hold `tool_returned(call_1, {NOT_RUN})` and `tool_returned(call_2, permission denied: no)`, and `open_ids` is empty.

- [ ] **Step 2: Run them on the unpatched code**

  Run: `cargo test -p paigasus-helikon-runtime-tokio --test deferred cancel_in_recheck`
  Expected: FAIL (`pay.calls().len()` is not 0).

- [ ] **Step 3: Implement**

  - `run_resolved_calls`: bind `let run_cancel = ctx.cancel();` (`ctx` is `interceptors.ctx`). In the `ToolResolution::Approved` arm, before `recheck_approved`: `if run_cancel.is_cancelled() { mark span; return crate::resume_exec::not_run_outcome(call_id.clone()); }`. Before `invoke_and_finalize`: the same. The `Denied` arm stays first and has no check. Mark the span with `paigasus.tool.not_run = true`, as in Task 2.
  - `agent.rs`: after `conversation.splice(results_at..results_at, results);`: `if ctx.cancel().is_cancelled() { return; }` with a one-line comment (it stops the `Start` transition; the `TurnStarted` check is the second guard).

- [ ] **Step 4: Run the deferred suite**

  Run: `cargo test -p paigasus-helikon-runtime-tokio --test deferred`
  Expected: PASS, including `cancelled_resume_closes_the_deferral` and `prefired_cancel_on_resume_runs_no_approved_call`.

- [ ] **Step 5: Mutation checks.** (a) Remove the check before `invoke_and_finalize`: `cancel_in_recheck_runs_no_approved_call` FAILS (`pay` runs). (b) Remove the check before `recheck_approved`: it FAILS (`policy.checks == 2`). (c) Remove the post-resume check in `agent.rs`: no test fails, because the `TurnStarted` check gives the same events. Report this; it is expected (see "Notes for the reviewer"). Restore all and run again: PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-core/src/resume_exec.rs crates/paigasus-helikon-core/src/agent.rs \
  crates/paigasus-helikon-runtime-tokio/tests/deferred.rs
git commit -m "fix(core): SMA-872 run no approved call after a cancel on resume"
```

---

### Task 4: `SequentialAgent`, `LoopAgent`, `ParallelAgent` start no child after a cancel (goals 8, 9)

**Files:**
- Modify: `crates/paigasus-helikon-core/src/workflow.rs` — `SequentialAgent` rustdoc `:92-98` and loop `:185-190`; `ParallelAgent` rustdoc above `:270` and start loop `:357-380`; `LoopAgent` rustdoc above `:489` and loop `:582-587`
- Modify: `crates/paigasus-helikon-core/tests/common/mod.rs` (two helpers at the end)
- Modify: `crates/paigasus-helikon-core/tests/workflow_sequential.rs:159-232`, `workflow_loop.rs:158-185`, `workflow_parallel.rs:165-195`

**Interfaces:**
- Consumes: `MockAgent::new(name, |ctx| …)` (its closure runs inside `Agent::run`), `msg_and_complete`, `assistant_msg`, `AgentEvent::is_terminal`, the `cancelled_ctx()` helper in `workflow_sequential.rs`.
- Produces (in `core/tests/common/mod.rs`):

```rust
/// Drain `stream` with no runner. Fire `token` when the first `AgentUpdated`
/// arrives, then keep polling. Return every event.
pub async fn collect_cancel_on_agent_updated(
    stream: BoxStream<'static, AgentEvent>,
    token: &CancellationToken,
) -> Vec<AgentEvent>;
/// The agent names of the `AgentUpdated` events, in order.
pub fn agent_updated_names(events: &[AgentEvent]) -> Vec<String>;
```

  All tests below drain the raw stream (no runner) and assert `!events.iter().any(AgentEvent::is_terminal)` where they say "no terminal". A counted child increments an `AtomicUsize` in its closure.

- [ ] **Step 1: Write the tests**

  `workflow_sequential.rs`:
  - Replace `cancel_after_every_child_terminal_still_completes` with `cancel_after_child_terminal_starts_no_successor`: `first` fires `ctx.cancel().cancel()` and returns `msg_and_complete("first", "A", 0)`; `second` is counted. Assert `second` ran 0 times, `agent_updated_names(&events) == ["first"]`, no terminal.
  - `cancel_after_last_child_terminal_still_completes` (goal 9): `first` completes; `second` fires the token and completes. Assert `events.last()` is `RunCompleted`.
  - `consumer_cancel_on_agent_updated_starts_no_child`: `first` counted; `collect_cancel_on_agent_updated`. Assert `first` ran 0 times, no terminal.
  - `nested_workflow_cut_passes_up_as_no_terminal`: outer `SequentialAgent` = [inner `SequentialAgent` = [`x` fires + completes, `y` counted], `z` counted]. Assert `y` and `z` ran 0 times, no terminal.
  - `empty_workflows_with_prefired_token_still_complete` (Review Focus 4): an empty `SequentialAgent` and an empty `ParallelAgent` (import it) on `cancelled_ctx()`. Assert each `events.last()` is `RunCompleted`.
  - Change `cancelled_child_ends_sequence_with_no_terminal`: no pre-fired token; `first` completes; `second` fires the token and returns only `assistant_msg("second", "partial")`. Assert no terminal. (The cut child is the last to start, so the existing post-drain check decides.)

  `workflow_loop.rs`:
  - `cancel_after_child_terminal_starts_no_next_child`: `max_iterations` 3, children `c1` (counted, fires + completes) and `c2` (counted). Assert `c1` ran 1 time, `c2` 0 times, `agent_updated_names == ["c1"]`, no terminal.
  - `cancel_after_last_iteration_still_ends_max_iterations` (goal 9): `max_iterations` 1, one child that fires + completes. Assert `events.last()` is `RunFailed { error } if error == AgentError::MaxIterationsExceeded { max: 1 }.to_string()`.
  - `consumer_cancel_on_agent_updated_starts_no_loop_child`: one counted child; assert 0 runs, no terminal.
  - Change `cancelled_child_ends_loop_with_no_terminal`: no pre-fired token; the child fires the token and returns only `assistant_msg`. Keep both asserts.

  `workflow_parallel.rs`:
  - `cancel_in_branch_start_starts_no_next_branch`: branch `a` fires the token in its closure and returns `msg_and_complete`; branch `b` counted. Assert `b` ran 0 times, `agent_updated_names == ["a"]`, no terminal.
  - `consumer_cancel_on_agent_updated_starts_no_branch`: branch `a` counted; assert 0 runs, no terminal.
  - `duplicate_key_with_prefired_token_still_fails` (Review Focus 3): two branches keyed `"dup"`, pre-fired token. Assert `events.last()` is `RunFailed { error } if error == "duplicate parallel branch key: dup"` and `agent_updated_names` is empty.
  - Change `cancelled_branch_ends_parallel_with_no_terminal`: no pre-fired token; `a` returns `msg_and_complete`; `b` (the last branch) fires the token and returns only `assistant_msg`. Assert no terminal.

- [ ] **Step 2: Run them on the unpatched code**

  Run: `cargo test -p paigasus-helikon-core --test workflow_sequential --test workflow_loop --test workflow_parallel`
  Expected: FAIL for `cancel_after_child_terminal_starts_no_successor`, `consumer_cancel_on_agent_updated_starts_no_child`, `nested_workflow_cut_passes_up_as_no_terminal`, `cancel_after_child_terminal_starts_no_next_child`, `consumer_cancel_on_agent_updated_starts_no_loop_child`, `cancel_in_branch_start_starts_no_next_branch`, `consumer_cancel_on_agent_updated_starts_no_branch`, `duplicate_key_with_prefired_token_still_fails` (today `a` gets an `AgentUpdated` before the duplicate is found). The rest PASS (guards and changed tests).

- [ ] **Step 3: Implement.** In each agent, per child start:
  - Check 1: first statement of the per-child loop body, before `ctx.subagent_child()`: `if ctx.cancel().is_cancelled() { return; }`.
  - Check 2: directly after `yield AgentEvent::AgentUpdated { … }`, before `agent.run(…)`: the same.
  - One short comment per pair: no child starts after a cancel; a consumer can cancel while `AgentUpdated` is delivered.
  - `ParallelAgent`: move the duplicate-key validation into its own loop over `branches`, before the start loop, so that it runs before any branch starts and before check 1. Then put the two checks in the start loop.
  - No check before the workflow's own terminal event after the last child, and no check for an empty workflow.
  - Rustdoc: add one sentence to the type-level doc of `SequentialAgent`, `LoopAgent` and `ParallelAgent`: "A cancel stops the next child from starting; the run then ends with no terminal event. After the last child's terminal event, the agent still emits its own terminal event."

- [ ] **Step 4: Run the tests.** Same command. Expected: PASS.

- [ ] **Step 5: Mutation checks.** For each agent: remove check 1 → its `cancel_after_*_starts_no_*` / `cancel_in_branch_start_*` test FAILS (the `agent_updated_names` assert). Remove check 2 → its `consumer_cancel_on_agent_updated_*` test FAILS. Restore and run again: PASS. Report all results.

- [ ] **Step 6: Run the core suite**

  Run: `cargo test -p paigasus-helikon-core --all-features`
  Expected: PASS (see the `trybuild_ui` note in Task 2 Step 6).

- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-core/src/workflow.rs crates/paigasus-helikon-core/tests/common/mod.rs \
  crates/paigasus-helikon-core/tests/workflow_sequential.rs crates/paigasus-helikon-core/tests/workflow_loop.rs \
  crates/paigasus-helikon-core/tests/workflow_parallel.rs
git commit -m "fix(core): SMA-872 start no workflow child after a cancel"
```

---

### Task 5: `GraphAgent` and `SwarmAgent` start no child after a cancel (goal 8)

**Files:**
- Modify: `crates/paigasus-helikon-core/src/graph.rs` — rustdoc above `:141`, ready loop `:253-256`
- Modify: `crates/paigasus-helikon-core/src/swarm.rs` — rustdoc above `:198`, entry start `:297-299`
- Modify: `crates/paigasus-helikon-core/tests/graph.rs:240-330`, `crates/paigasus-helikon-core/tests/swarm.rs` (tests at the end)

**Interfaces:**
- Consumes: `collect_cancel_on_agent_updated`, `agent_updated_names` (Task 4); `common::MockAgent`; `member`, `text_final` in `tests/swarm.rs`.
- Produces (fixture in `tests/swarm.rs`): `struct CountRunStart(Arc<AtomicUsize>)`, a `Hook<()>` that counts `HookEvent::OnRunStart` and returns `HookDecision::Allow`. Swarm members are `LlmAgent`s, which emit nothing before the `TurnStarted` check, so `OnRunStart` is the only sign that the entry started.

- [ ] **Step 1: Write the tests**

  `graph.rs`:
  - `cancel_after_node_terminal_starts_no_successor`: nodes `a` (fires + `msg_and_complete`) → `b` (counted). Assert `b` ran 0 times, `agent_updated_names == ["a"]`, no terminal.
  - `consumer_cancel_on_agent_updated_starts_no_node`: one counted node; assert 0 runs, no terminal.
  - Change `cancelled_node_ends_graph_with_no_terminal`: no pre-fired token; `a` fires the token and returns only `assistant_msg`. Keep both asserts.
  - Change `cancelled_root_stops_graph_before_sibling_successor_starts`: no pre-fired token; `done` fires the token in its closure (after `cut` started). Keep the asserts. Update its comment: the end-marker check of `cut` and the new start check of `succ` both stop `succ`.

  `swarm.rs`:
  - `prefired_cancel_starts_no_entry_member`: `member("a", vec![text_final("x")])`, pre-fired token. Assert `agent_updated_names` is empty and no terminal.
  - `consumer_cancel_on_agent_updated_starts_no_entry_member`: ctx with a `HookRegistry` that holds `CountRunStart`; `collect_cancel_on_agent_updated`. Assert the count is 0 and no terminal.

- [ ] **Step 2: Run them on the unpatched code**

  Run: `cargo test -p paigasus-helikon-core --test graph --test swarm`
  Expected: the four new tests FAIL; the two changed tests PASS.

- [ ] **Step 3: Implement** as in Task 4 Step 3. `GraphAgent`: check 1 is the first statement inside `while let Some(i) = ready.pop_front()`; check 2 follows the `AgentUpdated` yield. The agent returns at once and does not wait for nodes still in `running`. `SwarmAgent`: check 1 before `let child = ctx.subagent_child();`, check 2 after the entry `AgentUpdated`. Rustdoc: the same sentence as Task 4 on `GraphAgent` and `SwarmAgent`.

- [ ] **Step 4: Run the tests.** Same command. Expected: PASS.

- [ ] **Step 5: Mutation checks** as in Task 4 Step 5, with the graph and swarm tests. Report all results.

- [ ] **Step 6: Run the core suite.** `cargo test -p paigasus-helikon-core --all-features`. Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-core/src/graph.rs crates/paigasus-helikon-core/src/swarm.rs \
  crates/paigasus-helikon-core/tests/graph.rs crates/paigasus-helikon-core/tests/swarm.rs
git commit -m "fix(core): SMA-872 start no graph node or swarm member after a cancel"
```

---

### Task 6: Book

**Files:**
- Modify: `docs/book/src/concepts/agent-loop.md:69` and `:149`
- Modify: `docs/book/src/concepts/observability-evaluation.md:348-351`
- Modify: `docs/book/src/concepts/multi-agent-patterns.md` (intro of "Orchestration — Sequential / Parallel / Loop", `:151-159`; one sentence each in "SwarmAgent" `:236` and "GraphAgent" `:276`)
- Check: `crates/paigasus-helikon-core/README.md` (it has no cancel text today; confirm, no change expected)

Write in ASD-STE100 Simplified Technical English, as the pages around it.

- [ ] **Step 1: `agent-loop.md:69`.** Add "before each tool call (and its hook and authorization)", "after a tool batch" and "after a resume batch" to the list of points where the loop ends with no terminal event. Keep the sentence on `RunResultStreaming::collect` with no runner: it returns `Ok` with `StopReason::Completed`.
- [ ] **Step 2: `agent-loop.md:149`.** State the rule of the spec ("The rule") and the list of steps that still run after a cancel. Say that `MaxTurnsExceeded` and `RunDeferred` win only when no cancel came during the batch, and that a consumer that cancels after the batch, while it handles `ToolOutputItem` or `ApprovalRequested`, still gets them. Add the completion-signal paragraph (text turn: `Finish` can win; tool batch: always `Cancelled`; workflow child: its terminal event can win). Add: a deferral that a cut batch closed is not open, so a later resolution of its `deferral_id` gets `RunError::InvalidResume`.
- [ ] **Step 3: `observability-evaluation.md:348-351`.** Add: no tool call of a batch starts after the cancel; a call that finished keeps its real result.
- [ ] **Step 4: `multi-agent-patterns.md`.** A workflow starts no child after a cancel, also when the earlier child ended with a terminal event. After the last child's terminal event, the workflow's own terminal event comes with no check; through a runner it wins only if the runner does not see the cancel at a pending poll first.
- [ ] **Step 5: Verify**

  Run: `mdbook build docs/book` (if `mdbook` is not installed, report it as not run), `npx markdownlint-cli2`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`.
  Expected: all clean.

- [ ] **Step 6: Commit**

```bash
git add docs/book/src/concepts/agent-loop.md docs/book/src/concepts/observability-evaluation.md \
  docs/book/src/concepts/multi-agent-patterns.md
git commit -m "docs(docs): SMA-872 describe where a cancel stops tool calls and workflow children"
```

---

### Task 7: Full verification

No version bump, so `scripts/check-breaking-cascade.sh` is not needed (the `fmt` job runs it in CI all the same).

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-features --all-targets -- -D warnings`
- [ ] `cargo test --workspace --all-features` — report each failure with its output; `trybuild_ui` as in Task 2 Step 6.
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`
- [ ] `DOC_COVERAGE_THRESHOLD=80 NIGHTLY_CHANNEL=nightly-2026-05-01 bash scripts/check-doc-coverage.sh` (only if that toolchain is installed; else report it as not run)
- [ ] `mdbook build docs/book`
- [ ] `npx markdownlint-cli2` and `bash scripts/check-markdownlint-config.sh`
- [ ] `git diff origin/main --stat` lists only the files of this plan, the spec and this plan.

---

## Notes for the reviewer

- **Goal 6, second variant.** `transition` puts the `ToolOutputItem` events before `TurnStarted` (`loop_state.rs:505-527`), and the loop yields them before the `TurnStarted` check returns. So on `main` a finished call of a batch that is not the last already keeps its real result. Task 1 expects `finished_call_keeps_its_result_after_cancel_on_earlier_turn` to pass on `main`. The yield loop of the batch exit keeps that result (mutation step 6a). The spec was corrected on 2026-11-29 to agree. If the test fails on `main`, stop and report it.
- **Post-resume check (Task 3).** It has no observable effect, because the `TurnStarted` check gives the same events. It stays as the spec asks. No test pins it.
- **`ParallelAgent` validation (Task 4).** The duplicate-key validation runs inside the start loop today. The spec wants a duplicate key to fail also with a pre-fired token, so this plan moves the validation into its own loop before the first start. Without a cancel, a duplicate key now fails before the first branch's `AgentUpdated`.
