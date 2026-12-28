# SMA-957: a Responses tool call whose item does not complete fails the turn

Status: design (short form). Approach and design approved 2026-12-27;
revised after the spec challenge on 2026-12-27. Scope extended by Sven on
2026-12-27: a cut call that was never emitted is included (§2.2).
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
as `{}` (`crates/paigasus-helikon-core/src/model.rs`). So the tool runs with no
arguments.

### 2.1 Does OpenAI send these statuses?

Checked 2026-12-27. The `openai-python` type `ResponseFunctionToolCall` has an
optional `status` of `in_progress`, `completed` or `incomplete`. Its text gives
no condition for each value. The types of `response.output_item.done` and
`response.function_call_arguments.done` say nothing about it. The first half of
the function-calling guide does not name an item status. The second half was
read only as a summary. No recorded fixture in this crate shows such an item in
`output_item.done` or in `response.completed`. So this fix is a safety measure.
No failure was observed.

### 2.2 A cut call that was never emitted

If no delta of a cut item was emitted, the translator drops the call with a debug
log:

- With no other call, the reason is `Stop`. The run ends as a success, possibly
  with no text.
- With a complete parallel call, the reason is `ToolCalls`. That call runs, and
  the cut call is lost.

`Length` alone does not correct the first case. The loop refuses a `Length` turn
only when the turn holds a tool call. A `Length` turn with no tool call ends as a
success (`crates/paigasus-helikon-core/src/loop_state.rs`). So the translator
must also emit the call.

## 3. Goals

- G1. When a `response.completed` turn holds a tool call whose item did not
  complete, the loop runs no tool call of that turn, and the run fails. This
  holds for a call that was emitted and for a call that was not.
- G2. Tests pin `incomplete` and `in_progress`, each on `output_item.done` and
  on a `response.output` entry, after streamed argument deltas.
- G3. An operator can see the cause in one WARN line.

## 4. Non-goals

- No new `FinishReason` variant, and no change to core or to the loop rule.
- A call with streamed deltas, no `output_item.done` and no entry in
  `response.output` still gives `ToolCalls`. It has no end status.
- An unknown item status, for example `"failed"`, stays a parse failure of a
  used event. The stream ends with `Err`, so the call does not run.
- No change to the persisted layout (SMA-980). `Capture` keeps the
  `output_item.done` entry. If that entry has a wrong `in_progress` and the call
  runs, the layout holds `Other` for the call, as on `main`.
- No change to the `response.incomplete`, `response.failed` or `error` arms. A
  cut call that was never emitted stays dropped on `response.incomplete`. That
  event already gives `Length` or `ContentFilter`, so the consumer can see the
  cut. `incomplete_with_unknown_reason_after_added_only_gives_length_and_no_delta`
  pins it.
- A **complete** call whose entry has no `id` and that streamed no delta stays
  dropped (SMA-562 §4.2).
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
`(id, call_id, name, arguments, status)` in arrival order, before each early
return that follows the item-type check. It resolves nothing at that time, because
`output_item.added` can arrive later.

An absent status is not recorded. `response.output_item.added` records nothing,
because its normal status is `in_progress`.

### 6.2 Match

The check at the end takes each emitted item (`item.id` in `emitted_items`, with
its `call_id` from `item_to_call`). A record matches an emitted item in one of
two ways:

- **Exact:** the record's `id` is the `item.id`.
- **By `call_id`:** the record has no `id`, or its `id` is not in
  `item_to_call`, and the `call_id` is equal and not blank. A blank `call_id` is
  not an identity, so such a record is its own call.

| Record | Match | Effect on the emitted item |
|---|---|---|
| `incomplete`, `in_progress` | exact or by `call_id` | cut |
| `completed` | exact | not cut |
| `completed` | by `call_id`, one emitted item has this `call_id` | not cut |
| `completed` | by `call_id`, any other case | no change |

The last effect counts.

A cut record that matches no emitted item is a **dropped cut call**. A later
`completed` record with the same `id` always emits the item, so that call is no
longer dropped. A `completed` record with no `id` does not emit the item, so the
call stays a dropped cut call, and the turn fails.

Results of these rules:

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

### 6.3 Terminal rule

The `ResponseCompleted` arm does these steps in this order:

1. The `response.output` sweep, as today.
2. For each dropped cut call, emit one `ToolCallDelta`. The name and the status
   come from its last record. The arguments are the last non-empty arguments of
   its records. The `id` is the last present `id` of its records. If no record
   has arguments, use the buffered deltas of that `id`. Emit one delta for each
   non-blank `call_id`, and for a blank `call_id` one for each `id`. Emit none
   if an emitted item already has this non-blank `call_id`. The name goes
   through `claim_name`. The call still counts as cut.
3. `warn_unresolved_pending()`, then `completed_finish`, as today.
4. If the response status is `completed` and there is a cut emitted item or a
   dropped cut call, the reason becomes `Length`. The reason for any other
   response status stays.
5. The layout event, `Usage` and `Finish`, as today.

The delta is emitted only at the end. If `output_item.done` emitted it, a later
`completed` entry could not replace the cut arguments.

SMA-562 §4.3 did not emit such a call, because cut arguments made the full turn
fail with a parse error. That failure is now the goal. Under `Length` the local
runner gives `AgentError::ToolCallsNotRun`, also when the arguments do not parse
(SMA-864). **This spec replaces SMA-562 §4.3 for the terminal event.** An
`output_item.done` with a cut status still emits nothing.

The behaviour of `completed_finish` does not change.

### 6.4 Log

The change to `Length` writes one WARN on the target
`paigasus::openai::responses`. It holds the number of cut calls, emitted or
dropped, and their distinct statuses in a fixed order. The statuses come from a
closed set. The line holds no `item_id`, `call_id`, tool name or argument text.

### 6.5 Docs in the code

Update the struct doc (the `output_item.done` and `response.completed` entries),
the docs of `emit_call_if_unseen` and `completed_finish`, and the comment in the
`ResponseCompleted` arm that says "`Finish { ToolCalls }` iff the status is
`completed` and at least one `ToolCallDelta` was emitted". Also correct the
comment in `entry_of` (`src/translate/layout.rs`) that says "core does not get
the call". That is false for a streamed call, and now also for a dropped cut call.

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
6. Dropped cut calls. Each gives a `ToolCallDelta` for the cut call, then
   `Length`. Rows, for both statuses:
   - only the cut call, on `output_item.done` with `[]`;
   - only the cut call, on `response.output`;
   - the same call on both: exactly one `ToolCallDelta`;
   - an entry with no `id`;
   - a complete parallel call: both calls have a `ToolCallDelta`;
   - cut arguments that are not valid JSON are emitted with no change.
7. `output_item.added`, a cut `output_item.done`, then the delta, then `[]`:
   `Length`.
8. `output_item.added`, one empty delta, a cut `output_item.done`, then `[]`:
   `Length`.
9. `output_item.done` with `in_progress` and no deltas, then a
   `response.output` entry with no status and full arguments: one
   `ToolCallDelta`, then `Length`.
10. Logs: a cut turn writes one WARN with the status, and without the
    arguments. A normal tool-call turn writes none.

The tests `completed_skips_incomplete_output_item` and
`completed_skips_in_progress_output_item` pin the old rule: no delta, and `Stop`.
They change to the new rule. `incomplete_status_item_is_not_emitted` stays: it
reads only the `output_item.done` event. All stream fixtures stay green with no
change. No new stream fixture: no capture of this shape exists. No new core test:
`crates/paigasus-helikon-core/tests/tool_calls_not_run.rs` already pins that
`Length` refuses complete and cut tool calls.

## 8. Release

- Only `paigasus-helikon-providers-openai` changes. release-plz gives a patch
  bump and the facade cascade. No hand bump, no breaking change.
- CHANGELOG, `## [Unreleased]`: a `### Fixed` line and an `### Upgrade notes`
  entry in the form of the SMA-945 notes. The notes say:
  - A `completed` response with a tool call whose item ends `incomplete` or
    `in_progress` now gives `Finish(Length)`. Before, it gave `ToolCalls` or
    `Stop`.
  - Such a call now always gives a `ToolCallDelta`. Before, a call that streamed
    no arguments was dropped, and the run could end as a success. Its arguments
    can be cut JSON.
  - The turn fails with `AgentError::ToolCallsNotRun`, also when other calls of
    the turn are complete, and also when the arguments do not parse (before:
    `AgentError::Other`). On the Temporal runtime it fails with
    `AgentError::Other` and the same text, when the arguments parse.
  - An agent with `ToolChoice::None` or with no tools now gets
    `ToolCallsNotRun` for such a turn, not `ToolCallsForbidden` or
    `ToolCallsWithoutTools`.
  - An OpenAI-compatible server (`base_url`) that sends only a status other than
    `completed` when an item ends now fails each turn with a tool call.
  - The status is on the WARN target `paigasus::openai::responses`.
- Book and README: no edit. They do not describe this mapping.
- PR title: `fix(providers-openai): SMA-957 refuse a tool call whose item did
  not complete`.

## 9. Left to the builder

- The exact WARN text and field names.
- The names of the helpers.
