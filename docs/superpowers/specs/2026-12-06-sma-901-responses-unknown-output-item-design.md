# SMA-901: ignore unread output items and fields in the Responses stream

Linear: [SMA-901](https://linear.app/smaschek/issue/SMA-901). Crate:
`paigasus-helikon-providers-openai`. Related: SMA-893 (own SSE transport,
`parse_event`, `ParseFailure`), SMA-896 (drop an unknown top-level event type).

## Intent

async-openai 0.43.0 parses each output item into the `OutputItem` enum. The
enum is tagged on `type` and has no catch-all variant. When OpenAI adds an
output item type, each event that carries such an item does not parse. These
events are used events, so the SMA-896 drop does not apply, and the turn fails.
`response.completed` carries the whole `output` array, so one new item type
fails every turn that has it. A text-only turn also fails.

The same failure class has two more sources (found by the spec challenge):

- The `Response` object has fields that the server fills with its own values,
  also when the crate does not send them. Examples: `service_tier`,
  `reasoning.effort`, `text.verbosity`, `truncation`, `prompt_cache_retention`,
  `moderation`. The capture header of `tests/fixtures/responses_tool_call.txt`
  shows these fields on every `response.completed`. async-openai parses them
  into closed enums (`ServiceTierResponses`, `ReasoningEffort`, `Verbosity`,
  `Truncation`, `PromptCacheRetention`, `ModerationInput`/`ModerationOutput`).
  A new value in one of them fails every terminal event.
- `FunctionToolCall.caller` is a closed tagged enum (`direct | program`). A new
  caller kind fails every tool call. The translator does not read it.

The goal: data that the translator does not read must not fail the turn.

## What the translator reads

- From an output item: only `function_call` items, and from them `id`,
  `call_id`, `name`, `arguments` and `status`.
  - `response.output_item.added`: only `OutputItem::FunctionCall` registers an
    item. Every other variant gives no event.
  - `response.output_item.done` and the `response.completed` sweep go through
    `emit_call_if_unseen`. That function returns `None` for every other variant.
- From `response`: `output`, `usage`, `status`, `incomplete_details` and
  `error`. The typed parse also needs the required fields `id`, `object`,
  `created_at` and `model`. All other `Response` fields are `Option`.

## Goals

1. An item whose `type` is a string other than `function_call` does not fail
   the turn. This is true in these places:
   - the `item` of `response.output_item.added` and `response.output_item.done`
   - the `response.output` array of every event (this includes
     `response.completed`, `response.incomplete` and `response.failed`)
2. A field of `response` that the translator does not read and the typed parse
   does not need does not fail the turn.
3. The `caller` field of a `function_call` item does not fail the turn.
4. The rest of the event is handled as today. `usage`, `status`,
   `incomplete_details` and `error` stay intact. A `response.failed` with an
   unknown item gives an `Err` whose text is the server's `error.message`.
5. A malformed `function_call` item still gives `Err` (a `BadShape` parse
   failure of a used event type).
6. An item with a missing or non-string `type` is not removed. It fails as
   today, because it can be a broken `function_call`.
7. An output item of a type that async-openai does not know gives one WARN line
   for each stream. So a drift of the API stays visible, also when a function
   call moves to a new item type.

## Non-goals

- The Chat Completions backend.
- A change to the SMA-896 drop rules, its WARN line or `end_of_stream`.
- `response.content_part.added` and `.done`. They carry `part: OutputContent`,
  a closed enum, but the translator does not use these events. A new
  content-part type is an SMA-896 drop: it gives the SMA-896 WARN line, and
  `end_of_stream` gives an error if the stream ends with no terminal event.
  This stays as it is.
- Closed enums inside the fields that the translator reads (`status`,
  `incomplete_details`, `error`, `usage`). A new `status` value still fails the
  turn. The translator maps `status` to `FinishReason`, so a silent default is
  not correct.

## Anti-goals

- Payload text in a log line or an error text. The pre-pass logs only counts
  and `SafeType` names.
- A removed item or a skipped event that counts as a parse drop. It must not
  make `end_of_stream` give an error, because it cannot be the terminal event.
- A removed item type that disappears with no signal (Goal 7).

## Approaches

Which items to remove (Sven chose A):

- **A. Remove every item whose `type` is a string other than
  `function_call`.** No probe against the enum is necessary to decide. A
  malformed `message` or `reasoning` item also stops failing the turn. The
  translator does not read these items, so this follows the SMA-896 rule
  "drop what the crate does not use".
- **B. Remove only items of an unknown `type`.** Each item type is probed
  against `OutputItem`. A malformed known item that the crate does not use
  still fails the turn. The code is larger, and the user gets no gain.

How to remove them (my call):

- **Pre-pass on the `serde_json::Value` (chosen).** async-openai still parses
  every event, so the crate keeps one source for the event types.
- **Local wrapper types for the events.** These copy async-openai types, which
  then need hand updates. Rejected.

Goals 2 and 3 (found by the spec challenge, my proposal, Sven confirmed them at the
spec gate on 2026-12-06): the same pre-pass also keeps only an allowlist of
`response` keys, and removes `caller` from each kept `function_call` item. The
rejected alternative was a corrected non-goal and a follow-up ticket.

## Design

### `event.rs`

Split `parse_event::<T>(data)` into steps, so that every payload-free failure
is still built in this module:

- `pub(crate) fn parse_json(data: &str) -> Result<Value, ParseFailure>` gives
  `NotJson { len }` on failure.
- `pub(crate) fn parse_value::<T>(value: Value, len: usize)` holds the typed
  step that `parse_event` has today (the `UnknownType` probe and `BadShape`
  with the field path and `locate_field`). `len` is the byte length of the
  original `data` string.
- `parse_event::<T>(data)` calls the two steps. Its behavior does not change.
  The Chat path keeps the call to it. If the Responses path no longer calls
  it, its non-test import in `responses.rs` goes, so `clippy -D warnings`
  stays clean.
- `SafeType::new` becomes `pub(crate)`.

### `responses.rs`

A new const next to `USED_TYPES`:

```rust
/// The output item types that the translator reads. The pre-pass removes
/// every other item. Change this list together with the `OutputItem` matches
/// in `consume_inner` and `emit_call_if_unseen`.
const READ_ITEM_TYPES: [&str; 1] = ["function_call"];
```

A new function `prune_unread(value: &mut Value) -> Prune` runs between
`parse_json` and `parse_value`, in the Responses stream loop only. It applies
these rules in order:

1. If the event `type` is `response.output_item.added` or
   `response.output_item.done`, and `item.type` is a string that is not in
   `READ_ITEM_TYPES`, return `Prune::SkipEvent`. The event needs its `item`, so
   the item cannot be removed alone. The translator gives no event for such an
   item today, so the output does not change.
2. If `item` is an object whose `type` is in `READ_ITEM_TYPES`, remove its
   `caller` key.
3. If `response` is an object:
   - Remove each key that is not in this allowlist: `id`, `object`,
     `created_at`, `model`, `output`, `status`, `usage`, `incomplete_details`,
     `error`.
   - If `output` is an array, remove each element whose `type` is a string not
     in `READ_ITEM_TYPES`. Remove `caller` from each kept element whose `type`
     is in `READ_ITEM_TYPES`.
4. Elements and items with a missing or non-string `type` stay as they are.
5. Return `Prune::Keep` with the count of removed items and the removed item
   type names (each as a `SafeType`).

The rules apply to every event type, also to the types that the translator
does not use. This is harmless and keeps the rules short.

The loop:

- `NotJson` from `parse_json` goes to `on_parse_failure`, as today.
- `SkipEvent` continues with the next event. It does not go to
  `on_parse_failure` or to `consume`. It does not change `parse_drops`, the
  SMA-896 WARN line or `end_of_stream`.
- A failure of `parse_value` goes to `on_parse_failure`, as today.

Each removed or skipped item type goes to the translator, for Goal 7. The
translator probes the type against `OutputItem` with the same probe that
`parse_event` uses for event types:
`serde_json::from_value::<OutputItem>(json!({"type": t}))` with an error text
that starts with `unknown variant`. An unknown type goes into a new list,
distinct, at most `MAX_DROPPED_NAMES` names. The probe is done once for each
distinct type in a stream.

### Logs

- One DEBUG line on target `paigasus::openai::responses` for each event that
  the pre-pass changes. It holds the event type (`SafeType`), the count of
  removed items, and for `SkipEvent` the item type (`SafeType`). It holds no
  payload. Removed `response` keys and `caller` keys are not logged. The implementation writes the line only when an event is skipped or loses an item, because almost every terminal event loses some `response` keys (decided in the final review).
- One WARN line for each stream, when the unknown-item list is not empty:
  `removed output items of an unknown type`, with the list. It is written at
  the same points as the SMA-896 WARN line (`mark_terminal` and `Drop`), once.
  It is a separate line, because the SMA-896 line text says "did not parse".
- The item type is a schema name, like the event type, so it is safe to log
  after the `SafeType` check.

## Tests

### Unit tests in `responses.rs`

For `prune_unread`:

- An unknown item type in `output_item.added` and `.done` gives `SkipEvent`.
- A `function_call` item in `.done` gives `Keep` with 0 removed, and its
  `caller` key is gone.
- `output_item.added` with a missing `item.type` and with a numeric
  `item.type` gives `Keep` with 0 removed.
- `response.output` with `message`, unknown and `function_call` items keeps
  only the `function_call` item.
- An element with no `type` and an element with a numeric `type` stay.
- `response` keys outside the allowlist are removed. The allowlisted keys stay.
- An event with no `response` and no `item` does not change.
- `READ_ITEM_TYPES[0]` equals the `type` of a serialized
  `OutputItem::FunctionCall(..)`.

Stream-level tests with `run_sse` and the test log helpers:

- An unknown item in `output_item.added`, then EOF with no terminal event,
  gives no `Err` (the same as the `text_then_eof_gives_no_err` control).
- After a stream with skipped or removed items and `response.completed`,
  `drop_warns()` is empty.
- The WARN line of Goal 7 holds the unknown type, once, also when the type
  shows in more than one event.
- A sentinel string in a field that is not `type`, in a skipped item and in a
  removed item, is not in any log line (`assert_canary`,
  `assert_no_sentinel`).
- A fixture self-check: each unknown-item line of the new fixtures fails
  `serde_json::from_str::<ResponseStreamEvent>` on its own. So the fixtures
  prove the fix, and a type that async-openai knows cannot slip in.

### Stream tests in `tests/responses_streaming.rs`

Each test has a new hand-made fixture with a provenance header
(`CONTRIBUTING.md` → "Wire-format fixtures"). Each new fixture also goes into
the `[DONE]` sentinel check list. Tests 1 to 4 must fail on the current code.

1. `responses_unknown_item_in_completed.txt`: text deltas, then
   `output_item.added` and `.done` with an item of an unknown type, then
   `response.completed`. Its `output` holds:
   - a `message` item with a content part of an unknown type
   - the unknown item
   - a `function_call` with `id` and `status: "completed"` and no deltas
     before it

   Its `response` also holds `service_tier` with an unknown value. Expected:
   the text, one `ToolCallDelta` from the sweep, `Usage`,
   `Finish { ToolCalls }`, and no `Err`.
2. `responses_unknown_item_in_incomplete.txt`: text, then
   `response.incomplete` with reason `max_output_tokens` and an unknown item in
   `output`. Expected: `Usage` with the fixture counts and `Finish { Length }`.
3. `responses_unknown_item_in_failed.txt`: `response.failed` with an unknown
   item in `output` and an `error.message`. Expected: one `Err` whose text is
   the `error.message`, without the `malformed openai stream event:` prefix.
4. `responses_unknown_caller.txt`: a tool call whose `function_call` items (in
   `.added`, `.done` and `completed`) have a `caller` of an unknown type.
   Expected: the tool call and `Finish { ToolCalls }`.
5. `responses_bad_function_call_in_completed.txt`: `response.completed` with a
   `function_call` item whose `arguments` is a number. Expected: one `Err`
   whose text starts with `malformed openai stream event:` and names
   `response.completed`, and no `Finish`.
6. `responses_bad_function_call_in_done.txt`: `response.output_item.done` with
   the same malformed `function_call`, before the terminal event. Expected:
   one `Err` whose text starts with `malformed openai stream event:` and names
   `response.output_item.done`.

Tests 5 and 6 are controls. They pass on the current code.

## Docs

- `crates/paigasus-helikon-providers-openai/README.md`, section "Errors,
  retries and logging": add a third Responses exception. An event with an
  output item, a `response` field or a `caller` that the crate does not read
  no longer fails. An `output_item.*` event for an item that is not a
  `function_call` is skipped. Name the new WARN line, and say that a DEBUG line
  can hold the item type, with the same pattern as the event type.
- `CHANGELOG.md`: a hand-written bullet under `## [Unreleased]` → `### Fixed`,
  like SMA-893 and SMA-896.
- Doc comments of `invoke` and `ResponsesTranslator`: describe the pre-pass.
- The mdBook does not change. The public API does not change.
- Commit type: `fix(providers-openai)`.

## Left to the builder

- The exact names of `Prune` and its variants, and of the new WARN list field.
- Whether the stream tests use the SMA-896 test helpers as they are.
