# SMA-957: a streamed Responses tool call whose item does not complete never runs

Status: design (short form). Approach and design approved 2026-12-27.
Linear: SMA-957. Follow-up of SMA-945 (spec
`2026-12-17-sma-945-responses-completed-odd-status-refuses-tool-calls-design.md`,
§4). Related: SMA-562, SMA-617, SMA-864, SMA-880.

## 1. Intent

SMA-880 and SMA-945 refuse the tool calls of a **response** that did not end
normally. This spec does the same for a tool call **item** that did not end
normally, inside a response with status `completed`.

## 2. What the code does today

File: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs`.

- The first `ToolCallDelta` of an item puts its `item.id` in `emitted_items`.
- `emit_call_if_unseen` reads `output_item.done` and each `response.output`
  entry of `response.completed`. If the item status is `incomplete` or
  `in_progress`, it writes a debug log and returns `None`.
- `completed_finish` then gives `ToolCalls`, because `emitted_items` is not
  empty. The loop runs the call with the arguments it received.

Cut arguments usually fail the JSON parse, and the turn then fails. A cut that
ends on a valid JSON value runs.

### 2.1 Does OpenAI send these statuses?

Checked 2026-12-27. The `openai-python` type `ResponseFunctionToolCall` has an
optional `status` of `in_progress`, `completed` or `incomplete`. Its text gives
no condition for each value. The types of `response.output_item.done` and
`response.function_call_arguments.done` say nothing about it. The first half of
the function-calling guide does not name an item status. The second half was
read only as a summary. No recorded fixture in this crate shows such an item in
`output_item.done` or in `response.completed`. So this fix is a safety measure.
No failure was observed.

## 3. Goals

- G1. When a tool call was emitted and its item did not complete, the turn's
  `Finish` reason is one under which the loop refuses tool calls.
- G2. Tests pin `incomplete` and `in_progress`, each on `output_item.done` and
  on a `response.output` entry, after streamed argument deltas.
- G3. An operator can see the cause in one WARN line.

## 4. Non-goals

- No new `FinishReason` variant, and no change to core or to the loop rule.
- No change to a call with a non-`completed` item status that was never
  emitted. It is dropped as today. A turn with only such a call gives `Stop`,
  and complete parallel calls still run. The dropped call does not run, so the
  acceptance criterion holds.
- No change to the `response.incomplete`, `response.failed` or `error` arms.
- No change to other backends or providers.

## 5. Approaches

1. **`Finish(Length)` for the turn, with a WARN (chosen, Sven, 2026-12-27).**
   The loop already refuses tool calls under `Length`. SMA-880 and SMA-945 use
   the same value. Cost: the complete parallel calls of the turn are refused
   too, and the turn fails with `AgentError::ToolCallsNotRun`.
2. **`MalformedOutput(status)`.** Rejected. The model output is cut, not
   malformed. The two earlier tickets rejected it also.
3. **Remove only the cut call.** Rejected. Its deltas are already sent, and no
   `ModelEvent` takes a delta back.

## 6. Design

### 6.1 State

`ResponsesTranslator` gets one new field:
`cut_items: HashMap<String, &'static str>`. It maps an `item.id` to the wire
name of its last explicit status, `"incomplete"` or `"in_progress"`.

### 6.2 Record rule

`emit_call_if_unseen` records the status of each `function_call` item that it
reads, before each early return that follows the item-type check:

| Item status | Item has `id` | Effect on `cut_items` |
|---|---|---|
| `incomplete`, `in_progress` | yes | insert the `id` |
| `incomplete`, `in_progress` | no | insert each `item_id` in `item_to_call` that has this `call_id` |
| `completed` | yes | remove the `id` |
| `completed` | no | no change |
| absent | any | no change |

- The last explicit status counts. If `output_item.done` says `in_progress` and
  the later `response.output` entry says `completed`, the call runs. This keeps
  a `base_url` server working that puts a wrong status on `output_item.done`.
  Nobody has checked whether such a server exists.
- An entry with no `id` can only add a mark. It cannot remove one, because
  `call_id` does not identify one item (SMA-617).
- `response.output_item.added` records nothing. Its normal status is
  `in_progress`.

### 6.3 Finish rule

In the `ResponseCompleted` arm, after the `response.output` sweep and after
`completed_finish`: if the reason is `ToolCalls` and an `item.id` is in both
`cut_items` and `emitted_items`, the reason becomes `Length`. All other reasons
stay. The check runs after the sweep, so a delta that arrives after the
`output_item.done` of its item is covered too.

`completed_finish` does not change.

### 6.4 Log

The change to `Length` writes one WARN on the target
`paigasus::openai::responses`. It holds the number of cut calls that were
emitted, and their distinct statuses in a fixed order. The statuses come from a
closed set. The line holds no `item_id`, `call_id`, tool name or argument text.

### 6.5 Docs in the code

Update the struct doc (the `output_item.done` and `response.completed`
entries), the `emit_call_if_unseen` doc, and the comment in the
`ResponseCompleted` arm that says "`Finish { ToolCalls }` iff the status is
`completed` and at least one `ToolCallDelta` was emitted".

## 7. Tests

All are unit tests through `ResponsesTranslator::consume`. "Streamed" means
`output_item.added` and then deltas that make valid JSON, so the arguments
alone cannot stop the call.

1. Table: `incomplete` and `in_progress`, each on `output_item.done`, on
   `response.output`, and on both. Streamed call, response status `completed`.
   The result is `[Usage, Finish(Length)]`. All rows fail on `main`.
2. `output_item.done` with a cut status, then `response.output` as `[]`:
   `Length`.
3. `output_item.done` with `in_progress`, then a `response.output` entry with
   `completed`: `ToolCalls`.
4. `output_item.done` with `incomplete`, then a `response.output` entry with no
   status: `Length`.
5. `response.output` entry with a cut status and no `id`: `Length`.
6. Two parallel streamed calls, one cut: `Length`.
7. A cut item that was never emitted, plus a complete call: `ToolCalls`, and
   only the complete call has a `ToolCallDelta`. This pins the non-goal in §4.
8. `output_item.done` with a cut status before any delta, then a delta:
   `Length`.
9. Logs: a cut turn writes one WARN with the status, and without the
   arguments. A normal tool-call turn writes none.

The tests `completed_skips_incomplete_output_item`,
`completed_skips_in_progress_output_item` and all stream fixtures stay green
with no change. No new stream fixture: no capture of this shape exists. No new
core test: core already pins that `Length` refuses tool calls.

## 8. Release

- Only `paigasus-helikon-providers-openai` changes. release-plz gives a patch
  bump and the facade cascade. No hand bump, no breaking change.
- CHANGELOG, `## [Unreleased]`: a `### Fixed` line and an `### Upgrade notes`
  entry. The note says: a `completed` response with an emitted tool call whose
  item ends `incomplete` or `in_progress` now gives `Finish(Length)` (before:
  `ToolCalls`); the turn fails with `AgentError::ToolCallsNotRun`, also when
  other calls of the turn are complete; the status is on the WARN target
  `paigasus::openai::responses`.
- Book and README: no edit. They do not describe this mapping.
- PR title: `fix(providers-openai): SMA-957 refuse a streamed tool call whose
  item did not complete`.

## 9. Left to the builder

- The exact WARN text and field names.
- The names of the helpers.
