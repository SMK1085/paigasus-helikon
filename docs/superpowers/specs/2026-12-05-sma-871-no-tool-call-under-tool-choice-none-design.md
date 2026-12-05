# SMA-871: a tool call does not run when the request forbade tool calls

Status: draft, revised after the spec challenge. Linear: SMA-871. Follows the
SMA-870 non-goal "Gemini tool calls when tools are off".

## 1. Problem

Gemini can send a real `functionCall` part with `finishReason: STOP` when the
request offered no tool for it. Captures in SMA-870 (2026-11-28) showed this
with `gemini-3.8-flash`, `gemini-3.5-flash-lite` and `gemini-3.1-pro-preview`
in two cases:

- The request declared no tools, but the history held an earlier
  `functionCall`.
- The request declared tools and set `functionCallingConfig.mode` to `NONE`
  (`ToolChoice::None`).

The Gemini translator maps `STOP` with a function call to
`FinishReason::ToolCalls` (`providers-gemini/src/stream.rs:103`), and the loop
runs the call.

## 2. What the code does today

- The loop makes each normal turn's request with `turn_tools(ctx)`: the
  agent's tools plus the handoff transfer tools. The finalizing and repair
  turns send no tools. Their arms already refuse a tool call
  (`loop_state.rs` about lines 592-598 and 669-675), and `constrained_settings`
  clears `tool_choice`.
- **No tools declared.** A call to a name that is not a registered tool does
  not run. The local driver (`agent.rs`) and the durable runners
  (`tool_exec.rs`) send `unknown tool: <name>` back to the model as a tool
  result, and the run continues. No tool runs. The call still goes through the
  `PreToolUse` hook and the permission pipeline, and a model that repeats the
  call uses one turn each time, up to `max_turns`. In practice, the "no tools
  declared, call in the history" shape is the finalizing or repair turn,
  where a call becomes a repair and then `InvalidStructuredOutput`.
- **`ToolChoice::None`.** The tool is registered, so the loop runs it. This is
  the bug. Core never compares a call with `tool_choice`.
- Bedrock refuses such a call in its stream translator (SMA-833,
  `forbid_tool_calls`) with `ModelError::Other`. The Anthropic, OpenAI,
  OpenAI Responses, LiteLLM and Gemini providers have no check.

## 3. Decision

**The check is in core, in the pure `transition()` function
(`loop_state.rs`).** The rule is provider-neutral: *when the agent's
`model_settings.tool_choice` is `Some(ToolChoice::None)`, no tool call and no
handoff call of a model turn runs, and the run fails.*

Reasons:

- The loop decides what runs. Only two drivers exist, and both call
  `transition()` for a complete turn: the local driver (`agent.rs` about line
  1272) and the Temporal driver (`runtime-temporal/src/driver.rs` about line
  200). No other runtime crate has its own loop.
- `TransitionCtx` already carries `model_settings`, so the check needs no new
  plumbing.
- One rule covers every provider that does not refuse the call itself, also a
  future provider and a custom `Model` that ignores `none`.
- This follows the SMA-864 and SMA-870 guards: a turn whose tool calls must
  not run fails the run, as one unit.

Sven chose this place (approach A) over a Gemini-only check (approach B).

### Approaches considered (place)

- **A. Core check (chosen).** As above. No provider changes.
- **B. Gemini translator check.** Copy the Bedrock `forbid_tool_calls` flag
  into the Gemini `StreamTranslator`. Smaller, with a precedent, but every
  other provider that ignores `none` can still run the tool. Rejected.
- **C. Both.** No extra safety over A, because A covers Gemini. Rejected.

### Behaviour choice: fail the run (my call)

Two other choices were considered:

- Drop the calls and finish with the turn's text. Rejected: the run would end
  as a success although the model did something the request forbade, and the
  turn can have no text.
- Send a synthetic "tool calls are off" tool result and continue, as the
  unknown-tool path does. Rejected: the model already ignored `none` once, so
  it can repeat the call until `max_turns`. Each repeat fires hooks and the
  permission pipeline for a call that must not run.

Failing the run matches Bedrock (its stream error fails the run) and the
SMA-864 and SMA-870 guards. The acceptance criterion asks only that the call
does not run; failing is the strictest form of that.

### Invariant the rule depends on

The arm reads `ctx.model_settings`, not the request that was sent. Today the
two are equal: the loop builds each `CallingModel` request from
`ctx.model_settings.clone()` (`loop_state.rs` about lines 289 and 551), both
drivers pass a fixed value for the run, no hook can rewrite the request, and
`RunConfig` has no settings. Handoff targets and `AgentAsTool` sub-agents run
with their own settings and their own loop. A future per-turn settings
override must keep this rule true. A comment at the arm and a unit test
(§5) pin this.

## 4. Behaviour

- A new arm in `transition()`: state `CallingModel`, input `ModelResponse`
  with at least one `Item::ToolCall`, and
  `ctx.model_settings.tool_choice == Some(ToolChoice::None)`.
- Arm order: `MalformedOutput`, then `Length`/`ContentFilter`, then this arm,
  then the fan-out arm. A cut or malformed turn keeps `ToolCallsNotRun`,
  because its arguments can be incomplete and that error says why. (my call)
- The arm calls `fail_turn(&items, err)`. The assistant text of the turn goes
  out as `MessageOutput` events, then `RunFailed`. No `ToolCallItem` event,
  no `ExecuteTools` action, no `Handoff` action.
- The finish reason does not matter. The arm applies to `ToolCalls`, `Stop`,
  `Other` and every other value that reaches it.
- A turn with no tool call under `ToolChoice::None` is not affected: it ends
  as `Done`, or goes to `Finalizing` when the agent has an output type.
- The error is a new variant (my call):

  ```rust
  /// The agent set `tool_choice` to `ToolChoice::None`, but the model turn
  /// held tool calls. The loop did not run them and failed the run.
  #[error("tool_choice is ToolChoice::None, but the model called tools, so the tool calls were not run: {}", crate::model::cap_names(.tool_names))]
  #[non_exhaustive]
  ToolCallsForbidden {
      /// Names of the tool calls the loop did not run.
      tool_names: Vec<String>,
  },
  ```

  `AgentError` is `#[non_exhaustive]` and no workspace crate matches it
  exhaustively, so the variant is additive. Rejected alternatives: reuse
  `ToolCallsNotRun` as is (its text "the model turn ended with ToolCalls"
  hides the reason), or add a `cause` field to `ToolCallsNotRun` (callers
  then need a second match level, and its `finish_reason` field means
  something else here).

### Error shapes a caller can get under `ToolChoice::None`

The book and the upgrade notes list all of them:

1. Most providers, complete turn: `AgentError::ToolCallsForbidden`.
2. Bedrock: `AgentError::Model(ModelError::Other(..))` with the text "the
   model called a tool, but tool_choice is None". Bedrock refuses in the
   stream, so the core arm never sees the turn. For Bedrock the stream
   refusal is the guard, not a second guard. It stays (non-goal, §7).
3. A `Length`, `ContentFilter` or `MalformedOutput` turn:
   `AgentError::ToolCallsNotRun`.
4. A stream with no `Finish`, tool arguments that are not complete JSON, or
   ambiguous calls: `acc.finish()` fails before `transition()`. The run fails
   with `ToolCallsNotRun { finish_reason: None, .. }` or `AgentError::Other`.
5. Temporal: shape 1 arrives as `AgentError::Other` with the same text
   (`runtime-temporal/src/error.rs` wildcard arm).

In all shapes, no tool call runs.

### Changes to existing behaviour

- An agent that sets `Some(ToolChoice::None)` and has a model that calls a
  tool: before, the tool ran (registered name) or the model got
  `unknown tool: <name>` and the run continued (unregistered name). Now the
  run fails with `ToolCallsForbidden` in both cases.
- With `tool_choice` unset or any other value, nothing changes, also for an
  unknown tool name.
- Streaming clients already saw the forbidden call. Gemini emits a
  `ToolCallDelta` for each `functionCall`, and the driver forwards it (AG-UI
  sends a TOOL_CALL_START/ARGS/END span, then RUN_ERROR). SMA-864 and SMA-870
  behave the same way.

## 5. Tests

`transition_unit.rs`:

- A `ModelResponse` with a tool call and `Some(ToolChoice::None)` gives
  `LoopState::Failed(AgentError::ToolCallsForbidden { .. })`,
  `NextAction::Terminate`, events `MessageOutput` (if text) then `RunFailed`,
  and no `ToolCallItem`. Cases: `FinishReason::ToolCalls`,
  `FinishReason::Stop` (the Gemini shape), and a handoff call (no
  `NextAction::Handoff`).
- `Length` with a tool call and `Some(ToolChoice::None)` gives
  `ToolCallsNotRun` (pins the arm order).
- A turn with no tool call and `Some(ToolChoice::None)` gives `Done`, and with
  an output type goes to `Finalizing`.
- The same tool-call input with `tool_choice` unset and with `Some(Auto)`
  still fans out to `ExecutingTools`.
- Invariant: for each `CallingModel` request that `transition()` builds,
  `request.model_settings.tool_choice == ctx.model_settings.tool_choice`.

End to end through `Agent` with a scripted model:

- A registered tool that counts its calls, `Some(ToolChoice::None)`, a
  scripted call with `FinishReason::Stop`: the run fails with
  `ToolCallsForbidden`, and the counter stays at zero. This is the test the
  acceptance criteria ask for.
- Event order: `ModelUsage`, then `MessageOutput`, then `RunFailed`, with no
  `ToolCallItem`.
- With a session: the session stores no `tool_called` event for the refused
  call (like `cut_call_is_not_recorded_in_the_session` in
  `tests/tool_calls_not_run.rs`).
- "No tools declared": an agent with no tools, `tool_choice` unset, a scripted
  call to `x`. The call does not run, and the model gets the
  `unknown tool: x` result. This records the unchanged behaviour.

Temporal (`runtime-temporal/src/driver.rs` tests), like
`length_turn_with_tool_call_finishes_failed_without_tools`:

- A `ToolChoice::None` turn with a tool call finishes with `AgentFailed`
  (`Other`, with the new text) and no `ExecuteTools`.

## 6. Documentation

- `docs/book/src/concepts/agent-loop.md`: a paragraph after the
  `MalformedOutput` paragraph. It states the rule, names
  `ToolCallsForbidden`, lists the error shapes of §4 ("to detect a refused
  call, match these errors"), and says that streaming clients can already
  have seen the call.
- `docs/book/src/concepts/model-providers.md`: one line, if the page
  describes `ToolChoice::None` (builder checks).
- Rustdoc:
  - `ToolChoice::None` (`model.rs` about line 605): the loop enforces it; a
    tool call fails the run with `ToolCallsForbidden`.
  - `TransitionCtx.model_settings` (`loop_state.rs` about line 196): it drives
    the `ToolChoice::None` rule, so a custom driver must pass the settings it
    built the request with.
  - A comment at the new arm about the invariant of §3.
- `crates/paigasus-helikon-core/README.md`: no change (it lists no
  `AgentError` variants).
- Provider READMEs: no change (no provider surface changes).

## 7. Non-goals

- `ToolChoice::Tool { name }` with a call to a different offered tool. The
  providers force the named tool; no capture shows a violation.
- A call to a tool that is registered but not in the request's tools. Today
  the request always holds every registered tool, so this cannot occur.
- Calls approved in an earlier run and resumed (`run_resolved_calls`, about
  `agent.rs:1233`). They run before the first `transition()` and the rule does
  not apply to them. They were made before the resume, and a user approved
  them.
- Removing the Bedrock stream refusal so that Bedrock gives the typed core
  error. Possible follow-up; it would change Bedrock's error shape again.
- A `tracing::warn!` that names the provider or model that ignored `none`.
  The `RunFailed` event and the run span already carry the error text.
- A new live Gemini capture. The SMA-870 spec §2 records the behaviour, and
  the core test does not depend on the wire shape.

## 8. Rollout, Temporal and release

- The change is **replay-breaking** for a Temporal run in progress that has a
  `ToolChoice::None` turn with a tool call and that already scheduled the
  tool activity. On replay, `transition()` now fails the run at that turn, so
  Temporal reports a non-determinism error. Bedrock runs are not affected,
  because Bedrock never gives such a turn to the loop.
- Before the upgrade, drain the in-flight runs, or use a blue-green task
  queue (see "Upgrade Discipline and Determinism" in the
  `paigasus-helikon-runtime-temporal` crate docs).
- Add "Upgrade notes" to `crates/paigasus-helikon-core/CHANGELOG.md` and
  `crates/paigasus-helikon-runtime-temporal/CHANGELOG.md`, as SMA-864 did
  (PR #406). They cover the behaviour change of §4, the replay break, and the
  error shapes (Temporal: `AgentError::Other` with the same text).
- Commit type `fix(core)`. release-plz gives core a patch bump and the facade
  cascade; the temporal CHANGELOG edit gives that crate a patch bump. The new
  variant is additive, so no breaking cascade applies.
