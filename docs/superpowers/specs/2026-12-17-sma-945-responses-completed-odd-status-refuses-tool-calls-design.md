# SMA-945: a `response.completed` with an odd status never runs its tool calls

Status: design (short form), approved 2026-12-17; revised after the spec
challenge on 2026-12-17.
Linear: SMA-945. Follow-up of SMA-880 (spec
`2026-12-15-sma-880-responses-incomplete-refuses-tool-calls-design.md`, §4).
Related: SMA-864, SMA-878.

## 1. Intent

The OpenAI Responses backend maps a `response.completed` event to a `Finish`
reason from `response.status`. Today `failed`, `cancelled`, `queued` and
`in_progress` give `Other(status)`. The agent loop runs tool calls under
`Other(_)`. It refuses them only under `Length`, `ContentFilter` and
`MalformedOutput(_)`. So a response that did not end normally can still run
its tool calls.

The ticket's acceptance criterion is: "`response.completed` with a status
other than `completed` never lets its tool calls run."

## 2. What the code does today

File: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs`.

- The `ResponseCompleted` arm first sweeps `response.output` and emits each
  function call that was not emitted yet (SMA-562). Then it calls
  `terminal_events(usage, status, None, !emitted_items.is_empty())`.
- `terminal_events` with `resolved: None` maps the status:

| `status` | Today | Tool calls run today? | New |
|---|---|---|---|
| `completed`, tool call emitted | `ToolCalls` | yes (correct) | `ToolCalls` |
| `completed`, no tool call | `Stop` | n/a | `Stop` |
| `incomplete` | `Length` | no | `incomplete_finish(reason)`: `ContentFilter` for `content_filter`, else `Length`; plus WARN |
| `failed` | `Other("failed")` | **yes** | `Length` + WARN |
| `cancelled` | `Other("cancelled")` | **yes** | `Length` + WARN |
| `queued` | `Other("queued")` | **yes** | `Length` + WARN |
| `in_progress` | `Other("in_progress")` | **yes** | `Length` + WARN |

**This spec replaces the SMA-864 §10.1 row for status `failed`, `cancelled`,
`queued`, `in_progress` on `response.completed`**
(`2026-11-26-sma-864-no-tool-calls-after-length-design.md`, the row that
gives `Other`). The "New" column is the decision for each status.

- The `ResponseIncomplete` arm already passes `Some(incomplete_finish(..))`
  (SMA-880). Only the `ResponseCompleted` arm uses the status mapping.
- `async-openai` 0.43 `Status` has exactly these six values. An unknown
  status string fails the parse, and the stream ends with `Err`. That fails
  closed and is not in scope.

### 2.1 Does OpenAI send these statuses on `response.completed`?

Checked 2026-12-17 in the `openai-python` types
(`response_completed_event.py`, `response_status.py`,
`response_stream_event.py`) and the background-mode guide
(`https://developers.openai.com/api/docs/guides/background`):

- `response.completed` is documented only as "Emitted when the model response
  is complete." The docs do not say which `status` it can carry.
- A failure has its own event, `response.failed`. An incomplete response has
  `response.incomplete`. No `response.cancelled` stream event exists.
- Cancel works only for background responses. The docs do not say what a
  streaming connection receives on cancel.

So no documented path sends `response.completed` with a non-`completed`
status, and none excludes it. The fix fails closed either way.

The crate also targets OpenAI-compatible servers through `base_url`
(`builder.rs:72` names LiteLLM, vLLM and Azure-via-proxy). Nobody has checked
what status such a server puts on `response.completed`. If a server sends
status `incomplete` on every cut turn, the new WARN fires on each such turn.
If a server sends an odd status on a normal turn, each such turn with a tool
call now fails. Both outcomes fail closed. §8 states the second one in the
upgrade note.

## 3. Goals

- G1. A `response.completed` event with a status other than `completed` never
  gives a `Finish` reason under which the loop runs tool calls. This holds
  for every tool call: one emitted before the terminal event, and one that
  only the `response.output` sweep emits.
- G2. A test pins each of the five non-`completed` statuses with an emitted
  tool call.
- G3. An operator can see the unexpected status through a WARN log line.

## 4. Non-goals

- No new `FinishReason` variant, and no change to core, `AgentError` or the
  loop rule (SMA-878 spec §7, SMA-880 spec §4).
- No change to `status: completed`: `ToolCalls` when a call was emitted, else
  `Stop`.
- No change to the `ResponseIncomplete`, `ResponseFailed` or `error` arms.
- The `response.output` sweep still runs for every status. A swept call is
  emitted as a `ToolCallDelta`, and the loop then refuses it under `Length`.
  Dropping it instead would hide what the API described (SMA-562 §4.5).
- No change to the Chat Completions backend or other providers.
- No change to a text-only turn's loop result: SMA-880 spec §2.1 records that
  a text-only turn under `Length` and under `Other(_)` gives the same result.
  This means the text of a `failed` or `cancelled` response still becomes the
  final output, as on `main` today (`loop_state.rs:524-536`). Only the WARN
  shows the problem. This is on purpose: the ticket scope is tool calls, and
  approach 2 (§5) is the rejected alternative.
- An item-status path of the same kind stays open. A call whose arguments
  came through `function_call_arguments.delta` is in `emitted_items`
  (`responses.rs:1094`). If its later `output_item.done` or sweep entry has
  item status `incomplete` or `in_progress`, `emit_call_if_unseen` skips it
  (`responses.rs:740-748`), but a response with status `completed` still
  gives `ToolCalls`. Cut arguments usually fail the JSON parse, so the risk is
  low. Out of scope for SMA-945; follow-up SMA-957.

## 5. Approaches

1. **Every non-`completed` status → `Length`, with a WARN (chosen).** It is
   the same rule as SMA-880 for `response.incomplete`. The loop already
   refuses tool calls under `Length`. A text-only turn keeps its result.
   Cost: as in SMA-880, `Length` gets a second meaning, and the raw status
   is only in the WARN line.
2. **`failed` and `cancelled` → `Err(ModelError)`, like `response.failed`.**
   Rejected. A text-only turn that today ends normally would fail the run.
3. **New variant, for example `Incomplete(String)`.** Rejected for the same
   reason as SMA-880 approach 3.
4. **`MalformedOutput(status)`.** Rejected. The meaning is wrong, and a
   text-only turn would fail with `MalformedModelTurn`.

## 6. Design

- Add a pure helper next to `incomplete_finish`:
  `fn completed_finish(status: &Status, has_tool_calls: bool) -> FinishReason`.
  - `Completed` → `ToolCalls` if `has_tool_calls`, else `Stop`.
  - `Failed`, `Cancelled`, `Queued`, `InProgress` → `Length`.
  - `Incomplete` → `incomplete_finish(reason, &status)`, with `reason` from
    `response.incomplete_details` (the pre-pass keeps it,
    `responses.rs:541`). So `content_filter` stays `ContentFilter`, as on
    `response.incomplete`, and every other reason gives `Length`. This is my
    call: it keeps one rule for both events. The helper therefore also takes
    `reason: Option<&str>`.
  - Every non-`completed` status logs one `tracing::warn!` on target
    `paigasus::openai::responses` with the field `status` set to the wire
    name as a `&'static str` (`"failed"`, `"cancelled"`, `"queued"`,
    `"in_progress"`, `"incomplete"`), from a small exhaustive `match`. The
    message is fixed text that holds `response.completed`, for example
    "response.completed with an unexpected status; reporting the resolved
    reason". The value comes from a closed set, so it is safe to log.
    `Incomplete` also gets this WARN. Today it gives `Length` with no WARN.
    On `response.completed` this status is unexpected too.
  - The parameter keeps the name `has_tool_calls`, so the comments at
    `responses.rs:409`, `443` and `716-722` stay correct.
- **Order in the `ResponseCompleted` arm** (must not change): first the
  `response.output` sweep, then `warn_unresolved_pending()`, then
  `completed_finish(&status, reason, !self.emitted_items.is_empty())`, then
  `terminal_events(usage, finish)`. If `completed_finish` ran before the
  sweep, a call that only the sweep emits would give `Stop` and not
  `ToolCalls` (the SMA-562 bug).
  `added_then_completed_without_deltas_emits_tool_call` guards this order.
- `terminal_events` takes the resolved `FinishReason` and no longer takes
  `status` or `has_tool_calls`. Both arms resolve the reason first
  (`completed_finish` or `incomplete_finish`). The status-based `match` in
  `terminal_events` goes away. `terminal_events` stays the only constructor
  of `Usage` and keeps the `Usage`-then-`Finish` invariant (SMA-522).
- Docs that change: the module doc line for `response.completed` (lines
  358-367), the `terminal_events` doc (lines 1280-1309), the
  `ResponseCompleted` arm comment (lines 1129-1156; reword "`Finish {
  ToolCalls }` iff at least one `ToolCallDelta` was emitted" at 1135-1137 to
  "iff the status is `completed` and at least one `ToolCallDelta` was
  emitted"), and the test doc comments at lines 1819-1828 and 1861-1864.

## 7. Tests

- Add a helper `completed_event_with(status, output_json)`. The existing
  `completed_event` hard-codes `"status":"completed"` (`responses.rs:2071`)
  and can call the new helper.
- Unit (table test through `ResponsesTranslator::consume`): for each of the
  five non-`completed` statuses, a tool call emitted by `output_item.done`,
  then a `response.completed` with that status and an empty `output`, gives
  `[Usage, Finish(Length)]`. The `failed`, `cancelled`, `queued` and
  `in_progress` rows fail on `main` with `Other(..)`.
- Unit (table test through `consume`): the same five statuses with the call
  only in `response.output` (no earlier event). The result is a
  `ToolCallDelta`, then `Usage`, then `Finish(Length)`. The `function_call`
  item has `"status":"completed"`, whatever the response status:
  `emit_call_if_unseen` skips an item with any other status
  (`responses.rs:740-748`), and the row would then test nothing. Each row
  also asserts that the `ToolCallDelta` is present.
- Unit (text-only): `completed_finish(&s, None, false)` is `Length` for each
  of the five statuses. This pins the text-only half of the upgrade note.
- Unit: `completed_finish(&Incomplete, Some("content_filter"), true)` is
  `ContentFilter`, and `Some("max_output_tokens")` and `None` give `Length`.
- Unit: `completed_finish(&Completed, true)` is `ToolCalls`, and
  `completed_finish(&Completed, false)` is `Stop`. The existing tests
  `terminal_events_completed_with_tool_calls_maps_to_tool_calls` and
  `terminal_events_completed_without_tool_calls_maps_to_stop` move to this
  helper, or keep their names and call it.
- Replace `terminal_events_failed_status_ignores_has_tool_calls` (it pins
  `Other("failed")`). Its replacement is the first table test.
  `terminal_events_incomplete_reason_ignores_has_tool_calls` loses its
  premise, because `terminal_events` no longer takes `has_tool_calls`; remove
  or rewrite it.
- Log tests (`crate::test_tracing`, SMA-893 style), with a new filter
  `completed_warns()` that matches WARN lines holding `response.completed`
  (the existing `incomplete_warns()` matches `response.incomplete`): each
  non-`completed` status gives one WARN that holds its wire name
  (`in_progress`, not `InProgress`); `completed` with and without a tool call
  gives no WARN.
- `terminal_events_maps_cache_write_tokens_to_cache_creation`
  (`responses.rs:1796`, `1809`) calls the old signature. It changes to the
  new one, for example `terminal_events(Some(u), FinishReason::Stop)`. Other
  existing tests for `status: completed` and the stream fixtures stay green
  with no change.
- No new stream fixture. The translator is the only code that reads the
  status, and the `consume` tests cover it. A hand-authored fixture would
  show no wire evidence, because no capture of this shape exists.
- Core already pins that `Length` refuses tool calls. No new core test.

## 8. Release

- Only `paigasus-helikon-providers-openai` changes. release-plz gives it a
  patch bump and the facade cascade. No hand bump, no breaking change.
- CHANGELOG under `## [Unreleased]`: a `### Fixed` line and an
  `### Upgrade notes` entry. The note says that `response.completed` with a
  status other than `completed` now gives `Finish(Length)` (before:
  `Other(status)`), that such a turn with a tool call now fails with
  `AgentError::ToolCallsNotRun` (`AgentError::Other` with the same text on
  the Temporal runtime, when the tool call arguments parse), and that the raw
  status is on the WARN target `paigasus::openai::responses`. It also says:
  an agent with `ToolChoice::None` or with no tools now gets
  `ToolCallsNotRun` for such a turn, not `ToolCallsForbidden` or
  `ToolCallsWithoutTools`; and a `base_url` server that sends
  `response.completed` with a status other than `completed` now fails each
  turn that has a tool call.
- Temporal: `transition` does not change. A replay uses the recorded
  `Other(..)`. A new worker records `Length`.
- Book and README: the Responses `FinishReason` mapping is not documented in
  `docs/book/src` or the crate README (checked 2026-12-17). Conscious call:
  no book or README edit.
- PR title: `fix(providers-openai): SMA-945 refuse the tool calls of a
  completed response with an odd status`.

## 9. Left to the builder

- The exact WARN text (it must hold `response.completed`).
- Whether the existing `terminal_events_completed_*` tests are renamed.
