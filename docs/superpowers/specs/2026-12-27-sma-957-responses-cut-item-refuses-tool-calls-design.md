# SMA-957: a streamed Responses tool call whose item does not complete never runs

Status: design (short form). Approach and design approved 2026-12-27;
revised after the spec challenge on 2026-12-27.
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

Cut arguments usually fail the JSON parse, and the turn then fails. Two cuts
still run: one that ends on a valid JSON value, and one with only empty deltas.
An empty delta for a registered item is emitted, and core reads blank arguments
as `{}` (`crates/paigasus-helikon-core/src/model.rs`). So the
tool runs with no arguments.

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
  This also means that such a turn ends as a success with no text. That is the
  behaviour on `main`.
- A call with streamed deltas, no `output_item.done` and no entry in
  `response.output` still gives `ToolCalls`. It has no end status.
- An unknown item status, for example `"failed"`, stays a parse failure of a
  used event. The stream ends with `Err`, so the call does not run.
- No change to the persisted layout (SMA-980). `Capture` keeps the
  `output_item.done` entry. If that entry has a wrong `in_progress` and the call
  runs, the layout holds `Other` for the call, as on `main`.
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

### 6.1 Record

`emit_call_if_unseen` reads each `output_item.done` and each `response.output`
entry. For each `function_call` item with an explicit status, it records
`(id, call_id, status)` in arrival order, before each early return that follows
the item-type check. It resolves nothing at that time, because
`output_item.added` can arrive later.

An absent status is not recorded. `response.output_item.added` records nothing,
because its normal status is `in_progress`.

### 6.2 Match

The check at the end takes each emitted item (`item.id` in `emitted_items`, with
its `call_id` from `item_to_call`). A record matches an emitted item in one of
two ways:

- **Exact:** the record's `id` is the `item.id`.
- **By `call_id`:** the record has no `id`, or its `id` is not in
  `item_to_call`, and the `call_id` is equal.

| Record | Match | Effect on the emitted item |
|---|---|---|
| `incomplete`, `in_progress` | exact or by `call_id` | cut |
| `completed` | exact | not cut |
| `completed` | by `call_id`, one emitted item has this non-blank `call_id` | not cut |
| `completed` | by `call_id`, any other case | no change |

The last effect counts. Results of this rule:

- If `output_item.done` says `in_progress` and the later `response.output` entry
  says `completed`, the call runs, with or without an `id` on the entry. This
  keeps a `base_url` server working that puts a wrong status on
  `output_item.done`. Nobody has checked whether such a server exists.
- When two emitted items share a `call_id` (SMA-617), a `completed` record with
  no `id` clears neither. The match is not certain, so the rule fails closed.
- An absent status never clears a cut. For emission, an absent status still
  counts as complete, as today. So a call with `in_progress` on
  `output_item.done` that only the sweep emits, from an entry with no status,
  gives `Length`. On `main` it gives `ToolCalls`. This fails closed on purpose.

### 6.3 Finish rule

In the `ResponseCompleted` arm, after the `response.output` sweep and after
`completed_finish`: if the reason is `ToolCalls` and at least one emitted item is
cut, the reason becomes `Length`. All other reasons stay. The behaviour of
`completed_finish` does not change.

### 6.4 Log

The change to `Length` writes one WARN on the target
`paigasus::openai::responses`. It holds the number of cut calls that were
emitted, and their distinct statuses in a fixed order. The statuses come from a
closed set. The line holds no `item_id`, `call_id`, tool name or argument text.

### 6.5 Docs in the code

Update the struct doc (the `output_item.done` and `response.completed` entries),
the docs of `emit_call_if_unseen` and `completed_finish`, and the comment in the
`ResponseCompleted` arm that says "`Finish { ToolCalls }` iff the status is
`completed` and at least one `ToolCallDelta` was emitted". Also correct the
comment in `entry_of` (`src/translate/layout.rs`) that says "core does not get
the call". That is false for a streamed call.

## 7. Tests

All are unit tests through `ResponsesTranslator::consume`. "Streamed" means
`output_item.added` and then deltas that make valid JSON, so the arguments
alone cannot stop the call.

1. Table, for `incomplete` and `in_progress`. Streamed call, response status
   `completed`. Each row gives `[Usage, Finish(Length)]` and fails on `main`:

   | `output_item.done` | `response.output` |
   |---|---|
   | cut status | `[]` |
   | cut status | entry with the same cut status |
   | none | entry with the cut status |
   | `completed` | entry with the cut status |
   | cut status | entry with no status |

2. `output_item.done` with a cut status, then a `response.output` entry with
   `completed`: `ToolCalls`. One row has the `id` on the entry, one has not.
3. Match by `call_id`, each gives `Length`:
   - a cut entry with no `id`;
   - a cut `output_item.done` with an `id` that was never added;
   - a delta, then a cut `output_item.done` with no `id`, then
     `output_item.added` that flushes the buffer, then `[]`.
4. Two emitted items share one `call_id`, one is cut, and a `completed` entry
   with no `id` follows: `Length`.
5. Two parallel streamed calls, one cut: `Length`.
6. A cut item that was never emitted, plus a complete call: `ToolCalls`, and
   only the complete call has a `ToolCallDelta`. This pins the non-goal in §4.
7. `output_item.added`, a cut `output_item.done`, then the delta, then `[]`:
   `Length`.
8. `output_item.added`, one empty delta, a cut `output_item.done`, then `[]`:
   `Length`.
9. `output_item.done` with `in_progress` and no deltas, then a
   `response.output` entry with no status and full arguments: one
   `ToolCallDelta`, then `Length`.
10. Logs: a cut turn writes one WARN with the status, and without the
    arguments. A normal tool-call turn writes none.

The tests `completed_skips_incomplete_output_item`,
`completed_skips_in_progress_output_item` and all stream fixtures stay green
with no change. No new stream fixture: no capture of this shape exists. No new
core test: core already pins that `Length` refuses tool calls.

## 8. Release

- Only `paigasus-helikon-providers-openai` changes. release-plz gives a patch
  bump and the facade cascade. No hand bump, no breaking change.
- CHANGELOG, `## [Unreleased]`: a `### Fixed` line and an `### Upgrade notes`
  entry in the form of the SMA-945 notes. The notes say:
  - A `completed` response with an emitted tool call whose item ends
    `incomplete` or `in_progress` now gives `Finish(Length)`. Before, it gave
    `ToolCalls`.
  - The turn fails with `AgentError::ToolCallsNotRun`, also when other calls of
    the turn are complete, and also when the arguments do not parse (before:
    `AgentError::Other`). On the Temporal runtime it fails with
    `AgentError::Other` and the same text, when the arguments parse.
  - An agent with `ToolChoice::None` or with no tools now gets
    `ToolCallsNotRun` for such a turn, not `ToolCallsForbidden` or
    `ToolCallsWithoutTools`.
  - An OpenAI-compatible server (`base_url`) that sends only a status other than
    `completed` when an item ends now fails each turn with a streamed tool call.
  - The status is on the WARN target `paigasus::openai::responses`.
- Book and README: no edit. They do not describe this mapping.
- PR title: `fix(providers-openai): SMA-957 refuse a streamed tool call whose
  item did not complete`.

## 9. Left to the builder

- The exact WARN text and field names.
- The names of the helpers.
