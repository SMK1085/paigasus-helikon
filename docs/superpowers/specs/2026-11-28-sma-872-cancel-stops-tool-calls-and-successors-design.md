# SMA-872: where a cancel stops tool calls and workflow successors

Linear: [SMA-872](https://linear.app/smaschek/issue/SMA-872/decide-where-a-cancel-stops-tool-calls-and-workflow-successors)

Follows SMA-869 (PR #408). Spec of that change:
`docs/superpowers/specs/2026-11-28-sma-869-cancel-with-no-finish-design.md`.

## Intent

SMA-869 made the `LlmAgent` loop check the `RunContext` cancel token at fixed
points. Three cases are still open. In each case, work starts or a terminal
event comes after the token fired:

1. The loop checks the token once for each tool batch, not once for each call.
   A cancel during a `PreToolUse` hook or an approval decision does not stop
   that call. The tool then starts with a fired token.
2. A cancel during the tools of the last allowed turn ends the run
   `MaxTurnsExceeded`, not `Cancelled`. A batch that has a deferred call ends
   `RunDeferred`. On a turn that is not the last, the same cancel ends
   `Cancelled` (the `TurnStarted` check catches it). The result depends on the
   turn number.
3. `SequentialAgent`, `LoopAgent`, `ParallelAgent`, `GraphAgent` and
   `SwarmAgent` start the next child after a cancel when the earlier child
   ended with a terminal event. The test
   `cancel_after_every_child_terminal_still_completes` pins this.

## When the gaps occur

`TokioRunner::controlled()` (`runtime-tokio/src/lib.rs:41-95`) is a biased
`select!` with a cancel arm. The stream arm is polled first. The cancel arm
wins only at the first *pending* poll of the agent stream after the token
fires. Then the runner drops the stream. So through a runner, the gaps occur
only when no pending point comes between the cancel and the next step:

- A hook, a permission policy or an approval handler fires the token and
  returns at once.
- A tool fires the run token and then returns a result.
- A `run_streamed` consumer fires the token while it handles an event, and
  then polls again. This is the usual path for a "stop" button.

A caller with no runner (a raw `Agent::run` stream, for example the MCP
server, `mcp/src/server.rs:331-358`) has no cancel arm at all. For that caller
the checks in this spec are the only cancel points.

## The rule

> **A cancel stops each model call, tool call (with its `PreToolUse` hook and
> its authorization), handoff and workflow child that has not started. A tool
> batch that ran while the token fired counts as cut. A terminal event that
> the run already emitted wins over a later cancel.**

The rule does not cover all work. These steps still run after a cancel, as
today: the `OnRunStart` hooks and the input guardrails (before the first
check), `PostToolUse` and redaction of a tool that started, the output
guardrails after `Finish`, the `OnSubagentStop` hooks, and `OnRunComplete`
after a terminal event.

This makes the SMA-421/422 rule ("a terminal event wins over a later cancel",
`effective_interrupt`, `runner.rs:~775`) more exact. That rule stays as it is:
it is about a terminal event that the runner already saw. The new part is that
the loop does not *produce* `MaxTurnsExceeded` or `RunDeferred` after a cut
tool batch.

**Completion signals.** A model turn and a workflow child each give a
completion signal: `Finish`, and the child's terminal event. A tool gives no
such signal. A tool that saw the token can return a cut result that looks
complete. So:

- A cancel during the final *text* turn can still end `Completed`, if the model
  sends `Finish` (SMA-869 goal 12).
- A cancel during the final *tool* batch always ends `Cancelled` (goal 4).
- A cancel after the last workflow child's terminal event does not stop the
  workflow's own terminal event (goal 9).

In each case where a completion signal decides, the run ends with that event
through a runner only if the runner does not see the cancel at a pending poll
first.

## Goals

Each goal has a test. "Ends `Cancelled`" means: the agent stream ends with no
terminal event, and through `TokioRunner` the run returns
`RunError::Cancelled` (`run`) or ends with the synthetic
`RunFailed { "run cancelled" }` (`run_streamed`). A caller with no runner that
uses `RunResultStreaming::collect` gets `Ok` with `StopReason::Completed` and
an old or empty `final_output` (`runner.rs:426`), as for every SMA-869 check.
Today that caller gets `Err(MaxTurnsExceeded)` or `Ok(Deferred)` in the
goal 4 and 5 cases. `AgentAsTool` and the MCP server already guard against
this result.

1. **No tool starts after a cancel in its own pipeline.** If the **run** token
   fired during the `PreToolUse` hook of a call, that call does no
   authorization and its `tool.invoke` does not run. If the run token fired
   during the authorization (a permission policy, an approval handler), its
   `tool.invoke` does not run. The run ends `Cancelled`.
2. **A call that starts after the cancel does nothing.** If the run token
   fired before a call's pipeline starts (for example, a sibling call's hook
   fired it), that call fires no `PreToolUse` hook, does no authorization and
   does not run. This covers calls that *start* after the cancel. Calls that
   already run at the same time (`join_all` with no
   `parallel_tool_call_limit`) are past this check.
3. **The resume path has the same per-call checks.** In `run_resolved_calls`,
   if the run token fired before an approved call is re-checked or invoked,
   the call does not run. The run ends `Cancelled`. The loop yields the
   SMA-869 `NOT_RUN` result for that call ("tool call did not run: the run
   ended before the resume completed", `resume_exec.rs:17-18`), the same text
   as for a cancel before the resume batch.
4. **A cancel during the last allowed tool batch ends `Cancelled`, not
   `MaxTurnsExceeded`.** The run emits no `RunFailed { "max turns ... exceeded" }`.
5. **A cancel during a batch that has a deferred call ends `Cancelled`, not
   `RunDeferred`.** The run emits no `ApprovalRequested` and no `RunDeferred`.
   After the run, the session holds no open deferral (`open_deferrals` is
   empty). The session closes the deferred call with
   `CANCELLED_TOOL_CALL_TEXT`. A host that already acted on the deferral (for
   example an `ApprovalHandler` that returned `Defer` and opened a ticket)
   then gets `RunError::InvalidResume` for a later resolution of that
   `deferral_id`. The book says so.
   For goals 4 and 5: the check is at the end of the batch. A consumer that
   cancels *after* the batch completed, while it handles the batch's
   `ToolOutputItem` or `ApprovalRequested` events, still gets
   `MaxTurnsExceeded` or `RunDeferred`. The batch completed, so this is
   correct. The book says so.
6. **Calls that finished keep their real result.** After a cut batch, the loop
   emits a `ToolOutputItem` with the real result for each call that ran to
   completion. The session stores that real result, but only if the batch
   returns before a runner drops the stream. Otherwise the session closes the
   call with `CANCELLED_TOOL_CALL_TEXT`. On a turn that is not the
   last, this is the behaviour on `main` already: `transition` puts the
   `ToolOutputItem` events before `TurnStarted` (`loop_state.rs:505-527`), so
   they are yielded before the `TurnStarted` check returns. The test for that
   turn is a regression guard. The new part is the last turn and the deferral
   batch, where today `transition` emits the results and then the terminal
   event.
   **Stored-session change (goal 7, not goal 6):** a call that today runs
   after a hook or a sibling fired the token now does not run. The session
   stores `CANCELLED_TOOL_CALL_TEXT` for it in place of a real result. The
   release note names this change.
7. **A skipped call in the normal path is closed as cancelled.** A call that
   did not run because of goals 1-2 gets no `ToolOutputItem` from the loop.
   The session closes it with `CANCELLED_TOOL_CALL_TEXT` (`session.rs:1029`),
   the same text that SMA-869's check before a batch gives today.
8. **A workflow starts no child after a cancel.** `SequentialAgent`,
   `LoopAgent`, `GraphAgent` and `SwarmAgent` check the token before they start
   each child or node, the first one included. `ParallelAgent` checks it
   before each branch. If the token fired, the workflow ends with no terminal
   event (`Cancelled` through a runner). This is true also when the earlier
   child ended with a terminal event.
9. **A workflow's last terminal event needs no check.** After the last child
   ended with a terminal event, the workflow emits its own terminal event with
   no check (`RunCompleted`; for `LoopAgent` after its last iteration,
   `RunFailed { MaxIterationsExceeded }`). Through a runner, the run ends with
   that event only if the runner does not see the cancel at a pending poll
   first, for example during the child's `OnRunComplete` hook or the
   workflow's `OnSubagentStop` hook.
10. **Regression guards.** With no cancel, nothing changes: a batch on the last
    turn still ends `MaxTurnsExceeded`, a batch with a deferral still ends
    `RunDeferred`, and every workflow runs all its children. All SMA-869 tests
    in `cancel_boundaries.rs` and `deferred.rs` still pass.
11. **A tool that cancels its own `ToolContext` token does not end the run.**
    `ToolContext::cancel()` is a child token that all calls of the batch share
    (`context.rs:859`), and `AgentAsTool` uses it as its sub-run's token. The
    per-call checks read the **run** token, so a call that fires only the
    child token does not make its siblings `NotRun`, and the run continues
    with a valid conversation (a result for every tool call).

## Non-goals

- No change to `transition` or `loop_state.rs`. Temporal replay does not
  change.
- No new `AgentEvent` variant (no `AgentEvent::Cancelled`). That breaks the
  public enum, needs `transition`, and changes replay.
- No cancel-aware approval wait or hook (no race of `authorize_detailed` or
  `Interceptors::fire` against the token). Through a runner, the cancel arm
  already ends a run whose stream is pending, so this adds no change in
  behaviour there. A caller with no runner still waits for a pending approval
  handler to return.
- No change to `runtime-temporal`. Its worker runs `call_model_inner` and
  `execute_tool_call` as activities, not the `LlmAgent` loop.
- No change to `effective_interrupt`, `controlled()` or `RunInterrupt`.
- No check inside a running tool. A tool that wants to stop early reads its
  own token, as today.
- No change to the shared child token for each batch (see open questions).
- No usage record for a cut deferral batch. Today the `RunDeferred` arm
  records usage on the run span (`agent.rs:1448-1451`); a cut batch does not.
  This matches the SMA-869 non-goal "no usage record for a cancelled turn".
- No new text for a normal call that did not start. It keeps
  `CANCELLED_TOOL_CALL_TEXT`, the same as SMA-869 check 7 (see open
  questions).

## Approaches

- **A. Inline point checks in `agent.rs`, `resume_exec.rs`, `workflow.rs`,
  `graph.rs` and `swarm.rs` (chosen).** Same pattern as SMA-869: `if
  <run token>.is_cancelled()` and an early exit. No public API change. Sven
  chose this on 2026-11-28.
- **B. Make the approval wait and the hooks cancel-aware** (race them against
  the token). Dropped: through a runner the cancel arm already does this for a
  pending wait, so B adds code for no change in behaviour.
- **C. Add `AgentEvent::Cancelled`.** Dropped: it breaks the public API and
  needs `transition`, which the constraints forbid.

## Design

All new checks read the **run** token: `ctx.cancel()` in the loop body, and
`interceptors.ctx.cancel()` inside `run_tools_concurrent` and
`run_resolved_calls`. They never read `tool_ctx.cancel()` (goal 11).

### 1. Per-call checks in `run_tools_concurrent` (`agent.rs:750-868`)

Add a variant to the private `ConcurrentOutcome` enum (`agent.rs:603`):

```rust
/// The call did not run because the run token fired. It gets no result in
/// the stream; the session closes it as cancelled.
NotRun { call_id: String },
```

In each call's future, three checks against the run token, each returning
`ConcurrentOutcome::NotRun { call_id }`:

- **Check A, at the start of the future**, before the `PreToolUse` hook
  (goal 2).
- **Check A2, after the `PreToolUse` hook** (when it did not deny), before
  `authorize_detailed` (goal 1). So no approval prompt appears for a cancelled
  run.
- **Check B, after authorization returns `Allow` or `Replace`**, inside the
  `Some(t)` arm, just before `invoke_and_finalize` (goal 1). An unknown tool
  keeps its "unknown tool" result.

Each check sees the token only when the check runs. A cancel from another
task after a check passed does not stop the step that follows it. The design
adds no coordination code for this.

A `PreToolUse` deny, a permission deny, an unknown tool and a deferral keep
their current outcome. A deny that happens after the token fired is still a
deny: a real result, and the batch exit then ends the run.

`PostToolUse` and redaction run once `tool.invoke` started, when `tool.invoke`
returns before a runner drops the stream. No check comes between `tool.invoke`
and them.

**Span.** The `tool.execute` span is made in the map closure before the
future runs (`agent.rs:777`). For a `NotRun` call, record
`paigasus.tool.not_run = true` on it, so a trace does not show a tool run
that did not occur. (Builder's call: making the span after check A instead is
also fine, if the result is the same.)

### 2. Per-call checks in `run_resolved_calls` (`resume_exec.rs:50-111`)

Same pattern, on the run token: one check before `recheck_approved` and one
before `invoke_and_finalize` (goal 3). A `ToolResolution::Denied` call still
returns its deny result, because it runs no tool. The not-run outcome carries
the `call_id`. The builder picks its type (for example a small enum) to fit
the current return type.

At the call site (`agent.rs:1190-1222`), a not-run call yields a
`ToolOutputItem` with the `NOT_RUN` text (`resume_exec.rs:17-18`) and gets
the same result in the conversation. This matches the SMA-869 rule for a
cancel before the resume batch. The recorder close for a resumed call with no
result (`session.rs:808-819`) stays only as a fallback.

After `run_resolved_calls` returns and its results are yielded, add a check
on the run token: if it fired, return. (The `TurnStarted` check would also
catch it. The explicit check makes the rule visible and stops the turn's
`Start` transition.)

### 3. The batch exit (`agent.rs:~1627`, in `NextAction::ExecuteTools`)

After `run_tools_concurrent` returns and the `PermissionDenied` events are
yielded, **before** the results are pushed to `conversation`, before
`ctx.deferral_handle().record(...)` and before `tx_input` is built:

```rust
if ctx.cancel().is_cancelled() {
    // A cut batch ends the run as Cancelled. Finished calls keep their real
    // result; skipped and deferred calls are closed by the session.
    for r in &results {
        if let ConcurrentOutcome::Done(o) = r {
            yield AgentEvent::ToolOutputItem { item: Item::ToolResult { ... } };
        }
    }
    return;
}
```

- The `ToolOutputItem` has the same shape that `transition` builds
  (`loop_state.rs:505-513`): `content` is `o.result`, or `[Text e]` on `Err`.
  `o.result` is already the output of `finalize_tool_output`
  (`agent.rs:720-724`), so the bytes are the same as on the normal path. No
  extra redaction step.
- The deferral slot is not written. No `RunDeferred` is emitted, so the
  recorder writes no `ToolDeferred`. The deferred call's `ToolCalled` has no
  close, and `SessionRecorder::drain` closes it with the cancelled text
  (goal 5).
- `OnRunComplete` does not fire, the same as at every other SMA-869 check.
  Its contract is best-effort (`hook.rs:84`).
- **Safeguard.** Because all per-call checks read the run token, and a fired
  token stays fired, a `NotRun` outcome always reaches this exit. If a
  `NotRun` reaches the normal path all the same, the loop gives it a result
  with the `NOT_RUN` text and pushes it to `conversation`, so the next model
  request stays valid. A `debug_assert!` marks the case as a bug.

The `TurnStarted` check stays. It still guards the first turn, the turn after
a resume, and a consumer cancel that comes while the consumer handles the
batch's `ToolOutputItem` events.

### 4. Workflow agents

Each check reads `ctx.cancel()` and returns with no terminal event. Each
child start gets **two** checks, as the SMA-869 handoff does
(`agent.rs:1123-1134`, `1760-1764`): one before the `AgentUpdated` yield, so
no `AgentUpdated` is emitted for a child that does not start, and one after
it, immediately before `agent.run`, for a consumer that cancels on
`AgentUpdated`.

| Agent | Where | Today |
|---|---|---|
| `SequentialAgent` (`workflow.rs:99-257`) | around the `AgentUpdated` yield of each child (`:189-191`) | check only after a child with no terminal (`:236`) |
| `LoopAgent` (`workflow.rs:489-660`) | around the `AgentUpdated` yield of each child, in every iteration (`:588-590`) | check only after a child with no terminal (`:635`) |
| `GraphAgent` (`graph.rs:141-420`) | around the `AgentUpdated` yield of each ready node, before it is pushed to `running` (`:256-275`) | check only at a node's end marker with no terminal (`:303`) |
| `ParallelAgent` (`workflow.rs:270-480`) | in the loop that starts each branch, **after** the duplicate-key validation (`:365-375`), around each branch's start (`:376-379`) | check only after all branches drain (`:441`) |
| `SwarmAgent` (`swarm.rs:296-303`) | around the `AgentUpdated` yield of the entry child | none for the entry child; handoffs have the SMA-869 check |

The existing checks stay. They cover a child that a cancel cut.

`GraphAgent` and `ParallelAgent` with children still running: when the token
fires before the next start, the agent returns at once. It does not wait for
the running children. Through a runner, the drop of the stream drops them.
This is the same as the current `:303` check.

**Empty and invalid workflows.** A workflow with no children emits its
terminal event with no check (`Completed` for `SequentialAgent` and
`ParallelAgent`). A `ParallelAgent` with a duplicate key still ends
`RunFailed`, because the check comes after the validation.

No check before the workflow's own terminal event after the last child
(goal 9).

### 5. Tests

**Test rules (from SMA-869):**

- Fire the **run** token (a clone of the `RunContext` token), not
  `ToolContext::cancel()`, except in the goal 11 test.
- Do not go pending after the cancel. Otherwise the `cancelled()` arm of
  `controlled()` decides, and the test also passes on `main`.
- Each new test must fail on `main` (or with its check removed). The
  implementer mutation-checks each new check: remove it, and at least one
  test must fail.

New tests in `crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs`
(through `TokioRunner`):

- `cancel_in_pre_tool_use_hook_runs_no_tool` (goal 1). A `PreToolUse` hook
  fires the run token. The tool runs 0 times; the approval handler gets 0
  calls.
- `cancel_in_approval_handler_runs_no_tool` (goal 1). An approval handler
  fires the token and returns `Allow`. The tool runs 0 times.
- `cancel_in_first_call_hook_skips_sibling_call` (goal 2). Two calls,
  `parallel_tool_call_limit = 1`; the hook fires on the first call only. The
  second call fires no `PreToolUse`.
- `cancel_during_last_turn_tools_is_cancelled` (goal 4). `max_turns = 1`; a
  tool fires the run token. Not `MaxTurnsExceeded`.
- `cancel_during_deferred_batch_is_cancelled` (goal 5). One call defers, one
  call runs and fires the token. No `RunDeferred`; no open deferral; the
  deferred call is closed with the cancelled text.
- `finished_call_keeps_its_result_after_cancel` (goal 6), in two variants:
  the last turn, and a turn that is not the last. The last-turn variant fails
  on `main`, because it asserts `Cancelled` (today `MaxTurnsExceeded`). The
  other variant is a regression guard: it passes on `main`. Mutation-check:
  removing the yield loop of section 3 makes both fail.
- `skipped_call_is_closed_as_cancelled` (goal 7).
- `tool_cancelling_its_own_token_does_not_end_the_run` (goal 11). A tool
  fires its `ToolContext` token next to a sibling call. The sibling runs, the
  run continues, and the second model request has a result for every tool
  call.
- `consumer_cancel_on_tool_output_skips_the_checkpoint` (`run_streamed`). The
  consumer cancels on a `ToolOutputItem` of a turn that is not the last. The
  turn checkpoint does not run. This keeps a test on the `TurnStarted` check.

Resume path, in `runtime-tokio/tests/deferred.rs`:

- `cancel_in_recheck_runs_no_approved_call` (goal 3). A `PermissionPolicy`
  fires the run token during the re-check (`check` gets `&RunContext`,
  `context.rs:791-794`; the approval handler is not called on the
  `AskPoints::Answered` path). 0 tool calls; the stored result has the
  `NOT_RUN` text.

Workflow tests in `core/tests/workflow_*.rs`, `core/tests/graph.rs` and the
swarm tests (goal 8). In each, a child fires the token and *completes*, so
the new check, not a check at the start of `run`, decides:

- `SequentialAgent`: change `cancel_after_every_child_terminal_still_completes`
  into `cancel_after_child_terminal_starts_no_successor`: `second` does not
  run; no `RunCompleted`.
- `LoopAgent`: child 1 fires the token and emits `RunCompleted`; child 2 and
  iteration 2 do not run.
- `GraphAgent`: node A fires the token and completes; its successor does not
  start; no terminal event.
- `ParallelAgent`: the first branch's start fires the token (through a
  consumer on `AgentUpdated`); the second branch does not start.
- `SwarmAgent`: a pre-fired token starts no entry child.
- A consumer that cancels on `AgentUpdated` starts no child (tests the second
  check).
- One workflow inside a workflow: the inner workflow's cut passes up as no
  terminal event.
- `cancel_after_last_child_terminal_still_completes` (goal 9).

Regression guards (goal 10): the no-cancel cases for `MaxTurnsExceeded`,
`RunDeferred` and a full workflow. Reuse an existing test where one exists.

Existing tests to check:

- `core/tests/workflow_sequential.rs` (`cancelled_child_ends_sequence_with_no_terminal`),
  `core/tests/graph.rs:246,292`, `core/tests/workflow_loop.rs:161`,
  `core/tests/workflow_parallel.rs:168`. They pre-fire the token and expect a
  child to start. For each, decide whether it still tests what its name says.
  If the new check makes it pass for the wrong reason, change it so the token
  fires inside the child (as `MockAgent` does with `ctx.cancel().cancel()`).
- `cancel_between_turns_makes_no_second_model_call` and
  `cancel_between_turns_skips_the_turn_checkpoint`
  (`cancel_boundaries.rs:321-374`) now pass because of the batch exit. Update
  their comments ("Check 2 stops this run" becomes false).

### 6. Docs (same PR)

- `docs/book/src/concepts/agent-loop.md`:
  - The terminal bullet at line ~69: add "before each tool call (and its hook
    and authorization)", "after a tool batch" and "after a resume batch" to the
    list of checks. Add the result for a caller with no runner.
  - The cancellation paragraph at line ~149: state the rule and its scope from
    this spec, and keep the list of steps that still run. Say that
    `MaxTurnsExceeded` and `RunDeferred` win only when no cancel came during
    the batch. Add the completion-signal paragraph (text turn vs tool batch
    vs workflow child). Add the `InvalidResume` result for a deferral that a
    cut batch closed.
- `docs/book/src/concepts/observability-evaluation.md` (lines ~338-351): no
  tool of a batch starts after the cancel; a call that finished keeps its
  real result.
- `docs/book/src/concepts/multi-agent-patterns.md`: a workflow starts no child
  after a cancel. After the last child's terminal event, the workflow's own
  terminal event comes with no check; through a runner it wins only if the
  runner does not see the cancel at a pending poll first.
- Rustdoc on `SequentialAgent`, `LoopAgent`, `ParallelAgent`, `GraphAgent`
  and `SwarmAgent`: update any sentence about cancel.
- `crates/paigasus-helikon-core/README.md`: no change expected (no API
  change). The builder confirms it has no cancel text that becomes false.

### 7. Release

`fix(core)`. This changes behaviour but not the API. release-plz gives core a
patch bump and cascades it. No hand-bumped version. The PR body names the
stored-session change of goal 7.

## Open questions (for Sven)

- **The shared child token for each batch.** `to_tool_context` makes one
  child token for each batch, and its rustdoc says that a tool's `cancel()`
  cancels "only the tool's subtree" (`context.rs:840-843`). In fact it cancels
  every sibling call's token and every `AgentAsTool` sibling's sub-run. This
  spec does not depend on it (goal 11). Proposal: a separate Linear issue
  (one token for each call, or a corrected rustdoc).

## What is left to the builder

- The type of the not-run outcome in `run_resolved_calls`.
- The exact placement of each check, within the positions named above.
- Span handling for a `NotRun` call (section 1).
- Which existing workflow tests need a change (section 5).
