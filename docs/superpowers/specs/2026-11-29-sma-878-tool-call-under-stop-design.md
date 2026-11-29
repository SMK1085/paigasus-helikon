# SMA-878: a tool call that ends with `Stop`

Linear: [SMA-878](https://linear.app/smaschek/issue/SMA-878). Related: SMA-870
(`2026-11-28-sma-870-malformed-tool-call-stop-design.md`), SMA-876
(`2026-11-29-sma-876-nova-structured-output-tool-name-design.md`), SMA-864
(`2026-11-26-sma-864-no-tool-calls-after-length-design.md`).

## 1. Intent

On 2026-11-29 the SMA-876 probe sent a forced tool call to
`mistral.devstral-2-123b` (ConverseStream, `eu-central-1`). The model sent a
correct `toolUse` block with valid JSON input, and then `stopReason: end_turn`.
The Bedrock stream maps `end_turn` to `Finish { Stop }`.

The ticket asks for a decision: what does the agent loop do with a tool call
that ends with `Finish { Stop }`? A test must show the behaviour.

## 2. What the code does today (HEAD `18f606da`)

### 2.1 Core

- The `CallingModel` tool-call arm in
  `crates/paigasus-helikon-core/src/loop_state.rs` (about line 334) checks only
  whether the items hold an `Item::ToolCall`. It ignores `finish_reason`. So a
  valid tool call under `Stop` runs.
- Arms that come before it: the max-turns arm (about line 240), then
  `MalformedOutput` (SMA-870), then `Length | ContentFilter` (SMA-864). These
  never run tool calls.
- On the structured-output `Finalizing` and `RepairingOutput` turns, a tool
  call is a validation failure under any finish reason
  (`loop_state.rs` about lines 576-582 and 653-659).
- Unit tests already exist: `stop_with_tool_call_still_executes`,
  `other_function_call_with_tool_call_still_executes` and
  `other_missing_thought_signature_with_tool_call_still_executes`
  (`tests/transition_unit.rs` about lines 962, 968, 1065, from SMA-864 and
  SMA-870). They assert only the `ExecutingTools` state. No test covers a
  handoff under `Stop`, and no end-to-end test runs a tool under `Stop`.
  (`reassembly_error_under_stop_keeps_other` in `tests/tool_calls_not_run.rs`
  covers only invalid arguments under `Stop`.)
- `build_items` (`src/model.rs` about line 686) changes blank arguments to
  `{}`. So a tool call with no argument delta parses and runs with `{}`.

### 2.2 Providers

- **Gemini** maps `STOP` after a `functionCall` part to `ToolCalls`
  (`providers-gemini/src/stream.rs`, `saw_function_call`).
- **OpenAI Responses** maps `completed` with a tool call to `ToolCalls`.
- **OpenAI Chat** and **LiteLLM** pass the raw value through. LiteLLM maps
  `"stop"` to `Stop` with or without tool calls
  (`providers-litellm/src/stream.rs` about line 747).
- **Anthropic** maps `end_turn` to `Stop`. Its safety net (about lines
  417-457) and its both-tools check (about lines 472-486) run only under
  `tool_use`, as in Bedrock.
- **Bedrock**: `finish_events` (`providers-bedrock/src/stream.rs` about line
  381) maps `EndTurn | StopSequence` to `Stop` without a check. Three rules run
  only under `ToolUse`:
  1. the safety net that names a tool block that sent no name (no input delta
     and no block stop) before `Finish(ToolCalls)`;
  2. in structured-output synthesis, the error when the model called a real
     tool instead of the synthesized tool (SMA-876);
  3. in synthesis, the error when the model called both tools.

  Under `end_turn` today:
  - Rule 1: an open tool block with no input delta emits **nothing**, because
    `emit_unnamed` runs only at the block stop or under `ToolCalls`
    (`stream.rs` about lines 150 and 447-479). The call is dropped with no
    message, and the turn can complete with no output. This shape is
    hand-authored (SMA-863); no capture shows it.
  - Rules 2 and 3: the real tool call reaches the core as a `ToolCallDelta`
    under `Stop`. The core `Finalizing` check then sends the run to the repair
    turn, and the repair turn can succeed.

## 3. Evidence

- SMA-870 (2026-11-28, about 46 Bedrock calls, devstral included, tool choice
  `any`, `auto` and forced): every stream with a tool call ended with
  `tool_use`.
- SMA-876 (2026-11-29, one devstral call of the structured-output tool,
  forced): `end_turn` after a valid `toolUse` block. Not committed.
- SMA-878 probe (2026-11-29, 18 devstral calls, ConverseStream,
  `eu-central-1`, one tool per request). Every call returned one tool block
  with valid JSON input. The stop value depends on the tool choice:

  | Tool choice | Calls | `stopReason` |
  |---|---|---|
  | forced (`toolChoice.tool`) | 7 (4 `get_weather`, 3 structured-output tool) | `end_turn` in 7 of 7 |
  | `any` | 7 (4 `get_weather`, 3 structured-output tool) | `tool_use` in 7 of 7 |
  | `auto` | 4 (`get_weather`) | `tool_use` in 4 of 4 |

  The captures stay in the session scratchpad and are not committed.
- The SMA-870 summary says that every Bedrock stream with a tool call ended
  with `tool_use`. It does not say which tool choices it sent to devstral, so
  it does not contradict this result.

Conclusion: devstral ends a **forced** tool call with `end_turn`, every time
in this sample. So the SDK sees `end_turn` on every devstral turn with a forced
tool choice: in Bedrock structured-output synthesis (which forces the
synthesized tool, `translate/response_format.rs` about line 114) and when a
caller sets `ToolChoice::Tool` and the model policy keeps it (`policy.rs`
about line 99 omits it for some models). A rule must be correct for both stop
values.

## 4. Approaches

- **A. A core test and docs only.** Pin "the items decide" with a test and
  write it down. Bedrock does not change. Rejected: rule 1 in §2.2 stays off
  under `end_turn`, so a tool call can be dropped with no message.
- **B. A, and Bedrock normalizes the stop (chosen by Sven, 2026-11-29).**
  Bedrock treats `end_turn` after a real tool block like `tool_use` on the
  non-synthesis path. This matches Gemini and OpenAI Responses. No core API
  change.
- **C. The core accumulator rewrites `Stop` to `ToolCalls` when the items hold
  a tool call.** Rejected: rules 1-3 are in the provider, so a core change
  cannot fix them. A dropped call never reaches the core.

## 5. Decision: on a `CallingModel` turn, the items decide

On a `CallingModel` turn, the loop runs the tool calls when the items hold a
tool call and the finish reason is `Stop` or `ToolCalls`. `Length`,
`ContentFilter` and `MalformedOutput(_)` never run them. On the
structured-output finalizing and repair turns, a tool call is a validation
failure under any finish reason. The max-turns limit comes first in every case.

Reasons:

- A provider's stop value is not proof of anything. SMA-870 saw invalid
  arguments under `tool_use`; this ticket saw valid arguments under `end_turn`.
  The accumulator checks the arguments; the finish reason does not.
- To refuse the calls under `Stop` would break a valid devstral turn, and it
  would end that run as a failure although the model did what we asked.
- A provider must map a cut turn to `Length` (or `ContentFilter`), not to
  `Stop`. That is the provider's contract, and §5 depends on it.

`Other(_)` is not part of the stated rule. Today the loop runs tool calls under
`Other(_)` too, and the existing tests pin that for `function_call` and
`MISSING_THOUGHT_SIGNATURE`. This spec does not change it. But some `Other`
values can mean a cut turn (for example OpenAI Responses `incomplete` with an
unknown reason, `responses.rs` about lines 776-781). That gets its own
follow-up (§7).

This is the current behaviour. The change makes it a stated rule with tests.

## 6. Changes

### 6.1 Core (tests and docs, no code change)

- `tests/transition_unit.rs`: extend `stop_with_tool_call_still_executes` to
  assert `NextAction::ExecuteTools { calls }` with that call, and the
  `ToolCallItem` event. Add a handoff-under-`Stop` case that asserts
  `ApplyingHandoff`.
- A **new** test file for the end-to-end test with the local driver and
  `MockModel` (the module doc of `tool_calls_not_run.rs` is about calls that do
  not run). Script 1: a `ToolCallDelta` with valid arguments, then
  `Finish { Stop }`. Script 2: text, then `Finish { Stop }`. Assert that
  `MockTool::invocations()` holds one call with those arguments, and that the
  run completes with the text of script 2. This is the acceptance test.
- The doc comments of `FinishReason::Stop` and `FinishReason::ToolCalls`
  (`src/model.rs` about line 355): state the §5 rule, with the structured-output
  exception. Write: "A `Model` can report `ToolCalls` or the provider's raw
  value. The loop does not depend on it."

### 6.2 Bedrock (`providers-bedrock/src/stream.rs`, `finish_events`)

- When the stop is `EndTurn`, `!self.synthesizing` and `self.real_tool_fired`,
  take the `ToolUse` path: `Finish(ToolCalls)`, with the safety net.
- **Synthesis does not change (my call, from the spec challenge).** Under
  `end_turn` in synthesis, the stream keeps `Finish(Stop)`. A real tool call
  goes to the core as a `ToolCallDelta`, and the core repair turn stays.
  Reason: to take the `ToolUse` path here would change a run that repairs
  today into a hard `AgentError::Model` failure. SMA-870 rejected its Approach
  E for the same reason. The cost: the SMA-876 error text does not appear
  under `end_turn`; the repair error says "model called a tool on the
  constrained finalizing turn".
- **`StopSequence` does not change (my call, from the spec challenge).** It
  stays `Stop`. Reason: no capture shows a tool call under `stop_sequence`, and
  a stop sequence can cut a tool input. With the safety net, an open block
  would become a `{}` call that runs (§2.1). A valid named tool call under
  `stop_sequence` still runs through §5.
- With no real tool block, `EndTurn` stays `Stop`.
- Emit one `tracing::debug!` (target `paigasus::bedrock::stream`) with the raw
  stop value when the emitted reason differs from the old mapping.
- Add the raw stop value as a field to the safety-net `warn!` (about line 473,
  "terminal tool_use with an unclosed block ..."), because it now also fires
  under `end_turn`. Update the `StreamTranslator` doc (about lines 71-78), the
  `finish_events` doc (about lines 373-380) and the module doc, which name only
  `tool_use`.
- Tests: run the existing `tool_use` tests for `ToolUse` and `EndTurn` where
  the state applies (a table or a loop over the stop value). Examples:
  `parallel_tool_calls_emit_correct_call_ids`,
  `net_names_unclosed_block_on_finish` (the EOF flush), the `Metadata`-before-
  `MessageStop` case, and the `forbid_tool_calls` tests (they must still give
  `[Err, Usage]` and no `Finish`). New cases:
  1. synthesis, only the synthesized block + `EndTurn` → `TokenDelta`, then
     `Finish(Stop)` (the SMA-876 probe shape);
  2. synthesis, a real tool only + `EndTurn` → `ToolCallDelta`, then
     `Finish(Stop)` (pins "no change");
  3. synthesis, both tools + `EndTurn` → the synthesized `TokenDelta`, the real
     `ToolCallDelta`, then `Finish(Stop)`;
  4. a named tool block + `StopSequence` → `ToolCallDelta`, then `Finish(Stop)`
     (pins "no change");
  5. text only + `EndTurn` → `Finish(Stop)`.

  Provenance (`CONTRIBUTING.md` → "Wire-format fixtures"): case 1 is
  "SYNTHETIC, shape from the SMA-876 devstral capture of 2026-11-29 (not
  committed)". Every other case is "HAND-AUTHORED: the existing `tool_use`
  test with the stop value changed".

### 6.3 Docs

- `docs/book/src/concepts/agent-loop.md`: before the SMA-864 paragraph (about
  line 51), one paragraph with the §5 rule.
- `docs/book/src/concepts/model-providers.md` (about line 59): one sentence: a
  custom `Model` can report `ToolCalls` or the raw value; the loop does not
  depend on it; a cut turn must be `Length`.
- Bedrock README: check for a stop-reason list. If there is none, no edit.

## 7. Non-goals and follow-ups

- **Anthropic** has the same `tool_use`-only safety net and both-tools check
  (§2.2). It does not change here: no capture shows this shape on the
  Anthropic API, and Claude on Bedrock uses the Bedrock translator. Follow-up:
  a Linear issue.
- **LiteLLM** maps `"stop"` to `Stop` with tool calls. The loop handles that
  through §5. No change.
- **OpenAI Chat** does not change, for the same reason.
- **OpenAI Responses** `incomplete` with an unknown reason maps to `Other` and
  its tool calls run. Follow-up: a Linear issue.
- No new `FinishReason` variant and no `AgentError` change.
- No change to the evals script vocabulary.

## 8. Release and rollout

- Core: tests and doc comments only. Core has no `include`/`exclude`, so the
  new test files and the doc edits are in the package. release-plz gives core a
  patch bump and cascades it to every dependent. No hand bump: no crate uses
  new core API.
- Bedrock: release-plz patch bump. Add `### Upgrade notes` under
  `## [Unreleased]` in the Bedrock CHANGELOG, as SMA-864 and SMA-870 did: on
  the non-synthesis path, `end_turn` after a real tool block now gives
  `Finish(ToolCalls)`; an open tool block with no input delta now runs with
  `{}` arguments, where before it was dropped with no message.
- No breaking change, so the breaking cascade does not apply.
- Temporal: `transition` does not change. The Bedrock change is in the
  activity. An old history replays with the recorded value. A new activity
  worker sends `ToolCalls` where an old one sent `Stop`; for a turn with named
  tool calls, both run the same tools. The one difference is the dropped open
  block: an old worker drops it, a new one runs it with `{}`. Because
  synthesis does not change, no structured-output run changes.
- PR title: `fix(providers): SMA-878 run bedrock tool calls that end with
  end_turn` (lowercase after the ticket number). The branch commits use
  `fix(providers)`, `test(core)`, `docs(core)`, `docs(docs)`, `docs(spec)` and
  `docs(plan)`; these scopes are in the `.versionrc` allowlist (`book` is not).

## 9. Verification before the merge

Send one live tool-call request through the real `BedrockModel` with
`mistral.devstral-2-123b` (`eu-central-1`). Record the raw stop value and the
emitted `Finish` value in the PR body. This is separate from the §3 probe.

## 10. Left to the builder

- The exact test names, and the name of the new end-to-end test file.
- Whether the Bedrock change is a guard arm or a shared helper with the
  `ToolUse` arm.
- How the existing `tool_use` tests are run for two stop values.
- The wording of the doc comments and the book paragraph, inside §5.
