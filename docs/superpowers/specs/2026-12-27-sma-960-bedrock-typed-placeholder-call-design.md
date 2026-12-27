# SMA-960: Bedrock: end a call to the placeholder tool as `MalformedOutput`

- Linear: [SMA-960](https://linear.app/smaschek/issue/SMA-960)
- Related: SMA-847 (anchor with `tool_choice: none`, PR #492), SMA-844 (typed memory tool), SMA-833 (`ToolChoice::None`), SMA-881 (Nova name restore), SMA-946 (memory loop in the live test)
- Crate: `paigasus-helikon-providers-bedrock`
- Replaces: the decision in SMA-844 section 5.7 that a placeholder call is a normal tool call

## 1. Problem

Bedrock needs a non-empty `toolConfig` when the history holds tool blocks. If
a request sends only typed tools (`memory_*`) after a tool round, the provider
adds a placeholder tool with the reserved name `paigasus_structured_output`.
The request sends no `tool_choice: none`, so the model can call the
placeholder. The stream translator then reports a normal tool call. Core
answers it with `unknown tool: paigasus_structured_output`.

## 2. Goal and non-goals

Goal: a call to the placeholder never reaches core as a tool call.

Non-goals:

- The request does not change.
- The anchor rule of SMA-847 does not change.
- The `ToolChoice::None` error of SMA-833 does not change.
- Structured-output synthesis (`synthesizing = true`) does not change.
- Core does not change.

## 3. Approaches

- **A. The ticket proposal:** send `tool_choice: none` with the placeholder,
  and end a placeholder call as `MalformedOutput`. Rejected. `none` forbids all
  tools, so the model can no longer call `memory` after the first tool round.
  The README documents these calls. SMA-847 could use `none` because its
  request has no user tool.
- **B. Change only the response:** end the turn as `MalformedOutput`.
  **Sven picked this approach on 2026-12-27.** It is small, and `memory` calls
  still work. Cost: a run that recovers today fails (section 5).
- **C. Remove only the placeholder call:** run the other calls of the turn, and
  use `MalformedOutput` only when no other call remains. Fewer runs fail, but
  the stream code is more complex, and a turn with text and a placeholder call
  needs its own rule.

The ticket asks for a live probe of `tool_choice: none` with typed tools.
Approach B does not send that combination, so this design needs no such probe.
SMA-844 shows that Sonnet 4.6 (probe p20) and Sonnet 5.5 (live test, PR #390)
accept it without `outputConfig`. There is no result with `outputConfig`, and
none for Opus 5.5.

## 4. Design

### 4.1 Rule

In `StreamTranslator`, a `toolUse` block start is a placeholder call when all of
these conditions are true:

1. `anchor_tool_choice_none` is `false`. Otherwise the anchor rule applies first.
2. `synthesizing` is `false`. Otherwise the block is structured output.
3. `forbid_tool_calls` is `false`. Otherwise the existing error applies.
4. The name, **after** `tool_names.restore_tool`, is `SYNTHESIZED_TOOL_NAME`.

Condition 4 uses the restored name because Nova 1 can return a tool name without
its leading underscores. A user tool `_paigasus_structured_output` is legal, and
it must stay a normal tool call.

The check needs no new flag from the request side. `partition_tools` rejects
the reserved name for a user tool on each path where conditions 1 to 3 are true.
The rule thus covers each request that sends the placeholder: the native path
with and without a structured format, and the forced-tool path.

The rule also applies when a model invents this name on a request without the
placeholder. A possible source is an old session that holds a placeholder call.
Today core answers such a call as an unknown tool, and the model continues. A
flag through `PreparedConverse` and `Sent` could keep that recovery, but it adds
more code than the case justifies. Sven accepted this on 2026-12-27.

### 4.2 Effect

- The placeholder block gives no `ToolCallDelta` and no text.
- Text and tool calls that start after the placeholder call are dropped.
- Output that went out before the placeholder call stays out. The stream cannot
  recall it.
- A tool block that started before the placeholder call keeps its normal output
  if more of its deltas arrive.
- Reasoning deltas and reasoning records still go out.
- The turn ends with `Usage`, then
  `Finish(MalformedOutput("tool_use of the placeholder 'paigasus_structured_output'"))`,
  for every stop reason.
- At that `Finish`, a tool block that sent no name yet is dropped, and held
  Nova input is dropped.
- Without a `MessageStop`, there is no `Finish`, as today.

This differs from the anchor rule in one way: there, no real tool block can
exist before the violation. Here a `memory` block can.

Each dropped `toolUse` start also removes the entry of its index from `blocks`.
Otherwise, a placeholder that reuses the index of a `memory` block would send
its input under the `memory` call ID.

The text does not say "under tool_choice none", because the request did not
send that choice. The anchor text stays byte-identical.

### 4.3 Code

`src/stream.rs` only. `anchor_violation: Option<String>` holds a tool name
today. It becomes `violation: Option<String>` and holds the full raw reason, so
that both rules share the drop logic and the finish logic.
`anchor_text_drop_logged` becomes `violation_text_drop_logged`, and its log text
becomes neutral. After a violation, each later `toolUse` start returns early.
The new `debug!` line has the target `paigasus::bedrock::stream`.

## 5. Behavior change

| Turn | Before | After |
|---|---|---|
| Only a placeholder call | Core answers `unknown tool`; the model tries again. The run fails after 3 such turns in sequence. | The run fails with `MalformedModelTurn`. |
| Text, then a placeholder call | As above. | The run fails with `MalformedModelTurn`. The text stays in the session. |
| `memory` call that sent its name, then a placeholder call | Core runs `memory` and answers `unknown tool`. | The run fails with `ToolCallsNotRun`. `memory` does not run. |
| Placeholder call, then `memory` call | As above. | The run fails with `MalformedModelTurn`. `memory` does not run. |
| Invented call to the reserved name, no placeholder in the request | Core answers `unknown tool`. | The run fails as above. |
| Direct `Model::invoke` caller, placeholder call | The turn ends with `ToolCalls`. | The turn ends with `MalformedOutput`. The caller must check the finish reason. |
| Only `memory` calls | Normal tool round. | No change. |

On the Temporal runtime, both errors arrive as `AgentError::Other`.
Core sends no tools on finalizing and repair turns, so the typed branch does not
occur there, and no repair turn follows.

Frequency: SMA-946 measured this branch on Sonnet 5.5 (typed `memory`,
placeholder, `JsonSchema`). It saw no placeholder call in 40 first rounds and 9
second rounds. The rate is not known for Opus 5.5, or for
`ToolChoice::Required`, which is the most likely trigger.

A caller can prevent the placeholder with `native_tool_types(false)`, or with
one generic tool beside the typed tool.

## 6. Tests

New unit tests in `src/stream.rs`. Each one fails on the code of today:

- `placeholder_call_without_synthesis_is_a_normal_tool_call` is replaced. The
  same events now give `Usage`, then `MalformedOutput`, and no `ToolCallDelta`.
- A `memory` call before the placeholder: its deltas stay, the end is
  `MalformedOutput`.
- A `memory` block that is still open at the placeholder call, with and without
  a sent name.
- A placeholder that reuses the index of a `memory` block: no placeholder input
  goes out under the `memory` call ID.
- A `memory` call and text after the placeholder: both are dropped.
- Stop reasons `end_turn` and `max_tokens`, and metadata before the message
  stop: the end is `MalformedOutput`.
- End of stream without a `MessageStop`: no `Finish` and no `ToolCallDelta`.
- `every_short_sequence_keeps_the_contract`, mode 0: no `ToolCallDelta` has the
  call ID of the reserved-name block.

Regression tests, which pass before and after the change:

- `forbid_tool_calls` with a placeholder call: still the existing error.
- A Nova map from the reserved name to `_paigasus_structured_output`: still a
  normal tool call.
- The anchor tests and
  `typed_memory_call_with_structured_native_request_finishes_with_tool_calls`
  keep their assertions.

Wiring tests in `src/model.rs`: get `Sent` from `send_with_fallback` with a fake
send, then call `translator_for`. A test that fills `Sent` by hand does not test
the wiring. Two requests, each with a typed tool and a tool round:

- Native path, Sonnet 5.5, `JsonSchema`. A placeholder call ends with
  `MalformedOutput`. A `memory` call ends with `ToolCalls`.
- Forced path, Sonnet 4.6, `ToolChoice::Required`. A placeholder call ends with
  `MalformedOutput`.

`classify_turn` in `tests/live.rs`: keep the name check as a regression guard.
Change its text and its two `should_panic` tests from "SMA-844 section 5.7" to
SMA-960. Add a test with `MalformedOutput` for a turn without a call and for a
turn with a `memory` call. Both must panic.

Live tests in `eu-central-1`. They are regression checks, because nothing makes
the model call the placeholder. The unit tests prove the rule.

- `live_typed_memory_native_structured_after_round`: 10 runs on Sonnet 5.5 and
  10 runs on Opus 5.5.
- `live_typed_memory_two_turns`: 1 run each on Sonnet 5.5, Opus 5.5 and
  Sonnet 4.6. Sonnet 4.6 uses the forced path.

## 7. Documents

- `README.md` of the crate, "Provider tool types":
  - Replace the text about the unknown tool with the new behavior, its effect on
    a run, and the two ways to prevent the placeholder.
  - Correct the loop for direct `Model::invoke` callers. It says to continue
    "until a turn has no tool call". A malformed turn would then look like an
    answer. New rule: run the calls and continue only on `ToolCalls`, and use the
    text as the answer only on `Stop`. On `MalformedOutput`, run no call and do
    not use the text.
- `docs/book/src/concepts/model-providers.md`, Bedrock typed memory paragraph:
  correct the sentence that says the loop continues "until the model answers".
- The `fix` commit and the PR title state the behavior change, because they
  become the CHANGELOG entry.
- The rustdoc of `StreamTranslator` and `finish_events`.

## 8. Acceptance criteria

- A placeholder call on the typed branch never reaches core as a tool call.
- Unit tests cover the typed branch with a structured format and a tool round.
- The live tests of section 6 pass on Sonnet 5.5 and Opus 5.5.
