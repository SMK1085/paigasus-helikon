# SMA-903: a call to an unregistered tool

Status: approved by Sven on 2026-12-08. Linear: SMA-903. Related: SMA-871 (PR #439).

## 1. Intent

A model can call a tool that the agent did not register. Gemini does this
when the request declares no tools: it sends a real `functionCall` with
`finishReason: STOP`. Today such a call does not run, but:

- It goes through the `PreToolUse` hook and the permission pipeline. A hook
  or a permission rule sees a call for a tool that does not exist. In the
  local driver, an `AskUser` decision can show the user an approval prompt
  for that tool. For example, the built-in `Bash` guard asks for approval on
  `rm -rf /` (`context.rs`, about lines 728-760). Only `Defer` has a guard
  today (`agent.rs`, about line 851).
- A model that repeats the call uses one turn each time, until the run fails
  with `MaxTurnsExceeded`.

## 2. Decisions

These answer the three questions of the ticket.

1. **The run fails only when the agent has no tools and no handoffs**, so
   `turn_tools(ctx)` is empty and the request carried no tools. An agent
   that has tools keeps the current recovery: the model gets the result
   `unknown tool: <name>` and can correct the name on the next turn. (Sven
   chose option B on 2026-12-07.)
2. **An unregistered call skips the `PreToolUse` hook and the permission
   check** when the run continues. It goes directly to the result
   `unknown tool: <name>`. No approval prompt and no `PermissionDenied`
   event occur for it.
3. **The places of the checks.**
   - The fail rule goes in the pure `transition()` function
     (`crates/paigasus-helikon-core/src/loop_state.rs`), like the SMA-871
     guard. Both drivers call `transition()` for a complete turn: the local
     driver (`agent.rs`, about line 1272) and the Temporal driver
     (`runtime-temporal/src/driver.rs`, about line 200). Both pass the same
     tool set that they execute (local: `agent.rs` about lines 930-944;
     Temporal: `worker.rs` about lines 396-413). Temporal refuses handoffs at
     registration. So the two drivers behave the same.
   - The skip goes in both tool executors: the local fan-out in `agent.rs`
     (about lines 784-885) and `execute_tool_call` in `tool_exec.rs`, which
     the Temporal activity uses. The skip is not in `transition()`: a filter
     there would remove the tool activity for agents with tools and break
     Temporal replay for them.

## 3. Approaches that were considered

- **A. Fail on every unregistered call.** Rejected. It removes the recovery
  for a model with tools that makes a mistake in a tool name. It changes the
  behaviour of many more agents and breaks replay for more Temporal runs.
- **B. Fail only when the agent has no tools and no handoffs, and skip the
  hook and the permission check for an unknown call.** Chosen. It stops the
  Gemini case and keeps the recovery.
- **C. Never fail; only skip the hook and the permission check.** Rejected.
  The `MaxTurnsExceeded` loop stays.

## 4. Behaviour

### 4.1 The fail rule (`transition()`)

A new arm in `transition_inner`, in the `CallingModel` state, for a
`ModelResponse` that holds at least one `Item::ToolCall`, when
`ctx.tools.is_empty() && ctx.handoffs.is_empty()`:

- The loop runs no tool call and fails the run with a new error
  `AgentError::ToolCallsWithoutTools { tool_names }`. The arm uses
  `fail_turn`, as the SMA-871 arm does. So the turn emits `ModelUsage`, the
  `MessageOutput` events of the turn, and one `RunFailed` event. It emits no
  `ToolCallItem`.
- The arm comes **after** the `MalformedOutput`, `Length`/`ContentFilter`
  and `ToolChoice::None` arms, and **before** the tool fan-out arm. So:
  - A cut or malformed turn keeps `ToolCallsNotRun` or
    `MalformedModelTurn`.
  - An agent with `ToolChoice::None` and no tools keeps
    `ToolCallsForbidden`. That error tells the user more.
- The finalizing and repair turns are in other states (`Finalizing`,
  `RepairingOutput`). Their behaviour does not change.
- An agent with an output type and no tools never reaches the new arm. Its
  `Start` arm goes directly to `Finalizing` (`loop_state.rs`, about lines
  270-286). It keeps the current behaviour: a tool call becomes one repair
  turn, then `InvalidStructuredOutput` (or `ToolCallsNotRun` / `Other` when
  the driver cannot reassemble the call).
- `finish_reason` does not matter (`Stop` or `ToolCalls`), as in SMA-871.

The new variant. The text describes the agent, not the request, because a
provider can add a placeholder tool to the wire request (Bedrock adds
`paigasus_structured_output` when the history holds a tool round):

```rust
/// The agent has no tools and no handoffs, but the model turn held a tool
/// call. The loop fails the run and does not run the tool calls.
#[error("the agent has no tools and no handoffs, but the model called tools, so the tool calls were not run: {}", crate::model::cap_names(.tool_names))]
#[non_exhaustive]
ToolCallsWithoutTools {
    /// Names of the tool calls the loop did not run.
    tool_names: Vec<String>,
},
```

`AgentError` is `#[non_exhaustive]` and already has field variants, and no
crate matches it exhaustively. So the new variant is an additive change.

**The public driver contract changes.** Before, `TransitionCtx::tools` and
`TransitionCtx::handoffs` only built the request. Now an empty `tools` and
an empty `handoffs` make every tool turn fail. Add rustdoc to
`TransitionCtx::tools`, `TransitionCtx::handoffs` and
`AgentPlan::tool_defs` (`runtime-temporal/src/driver.rs`, about lines
76-77), as SMA-871 did for `model_settings`. The rustdoc says: pass the same
tool set that the driver executes. Put a comment at the new arm that states
this invariant.

### 4.2 The skip (both executors)

- **Local driver (`agent.rs` fan-out).** After the first cancel check and
  before the `PreToolUse` hook: if `tool` is `None`, return the result
  `unknown tool: <name>`, and set `otel.status_code = ERROR` on the span.
  The hook, `authorize_detailed`, and the approval handler do not run. The
  `Defer` guard for `tool.is_none()` (about lines 851-859) and the `None`
  arm after the permission check (about lines 882-885) can no longer be
  reached. Remove them.
- **Durable executor (`tool_exec.rs`, `execute_tool_call`).** Before
  `authorize_tool`: if the tool is not found, return
  `unknown tool: <name>` and no event. Update the doc comment (about lines
  48-52), which now says that an unknown tool runs the authorize step first.
  Also update the doc comment of `invoke_tool_inner`
  (`runtime-temporal/src/activities.rs`, about lines 114-123) if its text
  no longer agrees.

A call to a registered tool does not change.

### 4.3 Out of scope

- Resumed approved calls that run before `transition()`
  (`run_resolved_calls`, about `agent.rs:1233`). An approval exists only for
  a registered tool, because the `Defer` path refuses an unknown tool, and
  `recheck_approved` denies a missing tool (`resume_exec.rs`, about lines
  32-34).
- Any provider-side refusal (as Bedrock does for SMA-833).
- Agents with tools whose model repeats an unknown name. They can still
  reach `MaxTurnsExceeded`. This is the cost of option B. Follow-up: SMA-908.
- A new span field for unknown calls (for example `paigasus.tool.unknown`).
  The span keeps `otel.status_code = ERROR`, and the `ToolOutputItem` keeps
  the text `unknown tool: <name>`.
- A shared tool-resolve helper for the two executors.
- The `Start` arm checks only `ctx.tools.is_empty()`. So an agent with an
  output type, handoffs and no tools never offers its handoffs. This is a
  separate defect. Follow-up: SMA-909.

## 5. Tests

**Rule for the existing tests.** The change breaks existing tests whose
context or agent has no tools but whose model calls a tool. Move each test
to a context or agent that has at least one tool, and keep what each test
checks. **Do not invert an assertion.** Some of these tests are the
regression guards of SMA-870, SMA-871 and SMA-878.

| File | Tests | Change |
|------|-------|--------|
| `crates/paigasus-helikon-core/tests/transition_unit.rs` | `model_response_with_tool_calls_fans_out`, `usage_accumulates_across_turns`, `stop_with_tool_call_still_executes` (SMA-878), `other_function_call_with_tool_call_still_executes`, `other_missing_thought_signature_with_tool_call_still_executes`, `unset_and_auto_tool_choice_still_execute_tools` (SMA-871) | Give the helpers `ctx_with`, `respond` and `respond_with` a context with one `ToolDef` (a parameter or a static one-tool context). |
| `crates/paigasus-helikon-runtime-temporal/src/driver.rs` (tests) | `tool_roundtrip_appends_in_call_order`, `handoff_terminates_with_unsupported_error`, `max_turns_exceeded_maps_to_typed_error`, `interrupt_returns_partial_events` | Add a `plan_with_tool()` helper and use it. |
| `crates/paigasus-helikon-core/tests/deferred_calls.rs` | `unknown_tool_is_not_deferred` | Give the agent one tool. The test then pins the new skip. |
| `crates/paigasus-helikon-core/tests/tool_exec.rs` | `deferred_denial_keeps_the_prompt_without_redaction` | Register a `pay` `MockTool`. |
| `crates/paigasus-helikon-core/tests/tool_choice_none.rs` | `unknown_tool_without_tools_does_not_run_and_continues` | Replace it (see below). |

The builder runs the full workspace test suite to find any test that this
list misses, and applies the same rule to it.

**New tests.**

- `tool_choice_none.rs` (or a new file): an agent with no tools whose model
  calls a tool. The run fails with `ToolCallsWithoutTools { tool_names:
  ["x"] }`, a `RunFailed` event is emitted, no `ToolOutputItem` is emitted,
  the model is called once, and the session stores no `ToolCalled` (copy the
  pattern of `tool_choice_none.rs`, about lines 116-148). This is the test
  that the acceptance criteria ask for.
- An agent with one tool whose model calls an unknown name `Bash` with
  `rm -rf /`. The run continues, the result is `unknown tool: Bash`, the
  `PreToolUse` hook does not fire, the permission policy is not asked, and
  a counting `ApprovalHandler` is not called. Copy the pattern of
  `runtime-tokio/tests/cancel_boundaries.rs` (about lines 956-1006).
  Mutation-check the test against the current code: it must fail there.
- `tests/transition_unit.rs` (`loop_state.rs` has no test module):
  - No tools and no handoffs, a tool call with `Stop`, and a tool call with
    `ToolCalls`: `Failed(ToolCallsWithoutTools)`, and the events are
    `ModelUsage`, `MessageOutput`, `RunFailed`, with no `ToolCallItem`.
  - Handoffs only, and an unknown call: the fan-out arm, not the new arm.
  - `ToolChoice::None` with no tools: `ToolCallsForbidden`.
  - `Length` and `MalformedOutput` with a tool call and no tools:
    `ToolCallsNotRun`.
  - An output type with no tools: `Start` goes to `Finalizing`, so the new
    arm is not reached.
- `tests/tool_exec.rs`: `execute_tool_call` with an unknown tool and a
  deny-all policy gives `unknown tool: x` and no `PermissionDenied` event.
- Temporal (mandatory): a `driver.rs` test where an agent with no tools gets
  a tool call and the workflow finishes failed with no tool activity. Use
  `tool_choice_none_turn_with_tool_call_finishes_failed_without_tools`
  (about lines 705-734) as the template.

## 6. Rollout, Temporal and release

- **Replay.** The `transition()` change is replay-breaking for a Temporal run
  in progress whose agent has no tools, and that already scheduled a tool
  activity for an unknown call. On replay, `transition()` now fails the run
  at that turn, so Temporal reports a non-determinism error. Before the
  upgrade, drain the in-flight runs, or use a blue-green task queue (see
  "Upgrade Discipline and Determinism" in the
  `paigasus-helikon-runtime-temporal` crate docs).
- The executor change is **not** replay-breaking. Temporal records the
  activity result, and a replay does not run the activity again. On
  Temporal, `invoke_tool_inner` already drops the `PermissionDenied` event.
  So for a new activity, only the result text can change: from
  `permission denied: ...` to `unknown tool: <name>`.
- On Temporal, `ToolCallsWithoutTools` arrives as `AgentError::Other` with
  the same text, as `ToolCallsForbidden` does.
- Add "Upgrade notes" to `crates/paigasus-helikon-core/CHANGELOG.md` and
  `crates/paigasus-helikon-runtime-temporal/CHANGELOG.md`. They cover:
  - The new error, and the agents that now fail: an agent with no tools and
    no handoffs, also an `AgentAsTool` sub-agent (the parent sees a tool
    error), a workflow child, a single-member `SwarmAgent`, and an agent
    whose `ToolSource`s resolve to zero tools. An agent with an output type
    and no tools does not change.
  - For an unknown call: no `PreToolUse` hook, no permission check, no
    approval prompt and no `PermissionDenied` event. A `PreToolUse` deny
    reason does not reach the model for an unknown name.
  - `execute_tool_call` no longer runs the authorize step for an unknown
    tool.
  - Custom drivers and `DurableDriver` users must pass the same tool set to
    `TransitionCtx` / `AgentPlan::tool_defs` that they execute.
  - Streaming clients already got `ToolCallDelta` before `RunFailed`. On
    AG-UI they see `TOOL_CALL_START`/`ARGS`/`END`, then `RUN_ERROR`.
  - The replay break and the Temporal error shape.
- Update the book:
  - `docs/book/src/concepts/agent-loop.md`, about line 51 ("If the turn holds
    a tool call ... the loop runs the tool call"): add the no-tools case.
  - The same file, about lines 57-63: add the new error and its Temporal
    shape next to the `ToolCallsForbidden` list.
  - `docs/book/src/concepts/permissions-guardrails-hooks.md`, about lines
    340-345 ("How they compose"): a call to an unknown tool skips the hook,
    the permission check and the approval.
- Commit type `fix(core)`. release-plz gives core a patch bump and the facade
  cascade. The new variant is additive, so no breaking cascade applies.

## 7. Left to the builder

- The exact text of the CHANGELOG and book entries.
- The names of the new tests.
- The form of the one-tool test helpers.

## 8. Spec challenge (2026-12-07)

The spec challenger (Opus) gave "approve with changes" and no blocker.

Folded in: the list of 12 existing tests and the "do not invert" rule; the
public driver contract (rustdoc and upgrade note); the error text that
describes the agent; the output-type case; more transition tests (arm order,
event shape, both finish reasons, session check); a mandatory Temporal test;
the approval-handler assertion; `execute_tool_call` in the upgrade notes;
the correct Temporal event statement; the affected agent kinds and
streaming in the upgrade notes; the exact book places.

Not acted on:

- A new span field `paigasus.tool.unknown`. Optional; the span already has
  `otel.status_code = ERROR`. Out of scope.
- A shared resolve helper for the two executors. Optional; the two
  executors have different hook and event handling.

Questions for Sven:

1. A sub-agent (`AgentAsTool`), a workflow child or a single-member swarm
   with no tools now fails on a call to an unknown tool, where it recovered
   before. Is this in scope as intended? **Answer (Sven, 2026-12-08): yes,
   accept the change.** A sub-agent failure reaches the parent as a tool
   error, and the parent run continues. A failed child fails a
   `SequentialAgent` or `LoopAgent`. A `ParallelAgent` lets the other
   branches complete, then fails.
2. Should the `Start`-arm defect (an output-typed agent with handoffs and no
   tools never offers its handoffs) go into a separate Linear issue?
   **Answer (Sven, 2026-12-08): yes.** SMA-909 tracks it. SMA-908 tracks
   the repeated unknown calls of an agent with tools.
