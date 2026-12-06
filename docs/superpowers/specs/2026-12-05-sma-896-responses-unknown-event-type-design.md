# SMA-896: an unknown Responses event type must not fail the turn

Linear: [SMA-896](https://linear.app/smaschek/issue/SMA-896). Blocked by
SMA-893. Related: SMA-892 (the terminal guard, PR #438), SMA-894 (a cancel
check in the same `invoke` loop), SMA-897 (the `middleware` / `Boxed`
compile hazard).

Status: approved at Gate 1 (2026-12-06), checked against the merged SMA-893
code (PR #444, commit 2487b118). See "Check against the merged SMA-893 code".

## Intent

async-openai 0.43.0 parses each Responses SSE event into
`ResponseStreamEvent`. The enum is internally tagged on `type` and has no
catch-all variant. Today an event with a `type` that the enum does not know
fails the parse. Before the terminal event, the turn then ends as
`RunFailed`. So a new, harmless event type from OpenAI can fail every turn
until we update async-openai.

SMA-893 replaces the async-openai stream with our own SSE transport and an
event parse helper. On a parse failure, the helper gives a typed
`ParseFailure`: `NotJson`, `UnknownType { event_type, len }` or
`BadShape { event_type, path, len }`. In the SMA-893 design, the Responses
loop sends every `ParseFailure` to `gate_stream_error`. So an unknown type
still fails the turn before the terminal event.

This change adds the rule that decides which parse failures the Responses
loop drops, and what it does at the end of the stream after a drop.

## Evidence: does OpenAI send types that async-openai does not know?

Method: a comparison of the type strings, done on 2026-12-05.

- async-openai 0.43.0: the `ResponseStreamEvent` enum has 59 variants, each
  with a `#[serde(rename = "...")]` type string.
- OpenAI: `src/resources/responses/responses.ts` in `openai/openai-node`,
  `master`, last change 2026-12-04. This file is generated from the OpenAI
  API specification. Its `ResponseStreamEvent` union (the SSE events) has 59
  members.
- Result: the 59 SSE type strings are the same in both. The node SDK has five
  more type strings: `response.steer`, `response.steer.accepted`,
  `response.steer.pending`, `response.steer.failed` and `response.create`.
  These are in the WebSocket unions (`ResponsesServerEvent` and the client
  events), not in the SSE union.

Conclusion: on 2026-12-05 we found no SSE event type that OpenAI documents
and async-openai 0.43.0 does not know. The bug is a risk, not an observed
failure. OpenAI adds event types over time, and the steer events show that
new types appear.

Limits of this evidence: it compares SDK source, not captured traffic. We
have no capture with an unknown type. The fixtures in this change are
hand-made and say so in their provenance header.

## Decisions (decided by Sven at Gate 1, 2026-12-06)

- The stream design is the SMA-893 design (own SSE transport, `ParseFailure`).
  No `byot`. SMA-893 merges first, and this change goes on top.
- "Known type" in the second acceptance criterion means a type that the
  translator uses (option A, 11 types).
- The end-of-stream `Err` applies only after a dropped event.
- One capped WARN line for each stream lists the dropped types.
- A Linear issue tracks shape drift inside used events (see "Follow-ups").

## Goals

- Before the terminal event, an event that does not parse is dropped, and
  the loop continues, when its `type` is a JSON string that is not one of
  the 11 used types. This one rule applies to `UnknownType` and to
  `BadShape`. It does not depend on how SMA-893 tells the two apart.
- A debug log line records each drop. It has the event type and no payload.
- A parse failure of a used type still gives `Err`. The same for `NotJson`,
  a missing `type` and a `type` that is not a JSON string.
- If one or more events were dropped, and the body ends with no terminal
  event, the stream gives `Err`.
- One WARN line for each stream lists the dropped types, if there were drops.
- After the terminal event, SMA-892 holds: nothing gives an item.
- A test for each case.

## Non-goals

- The Chat backend. It has no event `type` tag.
- The SSE transport, the `ParseFailure` type, the log rules for parse
  failures and the `stream: true` field. SMA-893 owns them.
- Shape drift inside an event that the translator uses. Example: a new
  `OutputItem` type in `response.output_item.added` or in the `output` array
  of `response.completed`. Such an event still fails the turn. A separate
  Linear issue tracks it.
- No change to `paigasus-helikon-core`, to the agent loop or to the
  cancellation paths.
- An event with an unknown type that is not valid JSON (`NotJson`, for
  example a lone surrogate escape) still fails the turn. Its type cannot be
  read. This is an accepted limit that follows from the SMA-893 decision on
  `NotJson`.

## Anti-goals

- A dropped real error makes a cut response look complete. So a parse
  failure of a used type must still give `Err`, and so must the end of a
  stream that dropped an event and has no terminal event.
- No log line and no error text contains the payload or a field value. The
  only value from the event is its type, through SMA-893's `SafeType`
  (`^[a-z0-9_.]{1,64}$`, else `invalid`).
- No change to the stream for a stream with no dropped event.

## Approaches considered

1. **On top of SMA-893: match on `ParseFailure` in the Responses loop
   (decided).** A small change. It uses the typed failure that SMA-893
   gives, and it needs no new dependency or feature.
2. **`byot`: read the stream as `serde_json::Value` through async-openai.**
   This was the first recommendation of this spec. Sven decided against it.
   Reasons:
   - The `byot` Cargo feature also changes the typed methods of
     async-openai. With `byot` on, `create_stream` no longer sets
     `stream: true` (`cfg(not(feature = "byot"))` in `responses_.rs`,
     `chat.rs`, `completion.rs`, `image.rs`; also the checks in `audio` and
     `embedding.rs`). Cargo unifies features. So a user's own typed
     `create_stream` call in the same build gets one JSON body, finds no SSE
     event, and ends as an empty stream with no error.
   - async-openai still parses the text to `Value`, so a `data:` line that
     is not JSON is still logged raw at ERROR level.
3. **Keep the async-openai stream and classify the `JSONDeserialize`
   error.** The raw ERROR line stays. SMA-893 removes this path.
4. **Upstream: a catch-all variant in async-openai.** The lead time is
   unknown. It does not replace a local fix.

### Which types are "used"

A private const list in `backend/responses.rs`, next to `consume_inner`. It
holds the 11 types that have a match arm there:
`response.output_text.delta`, `response.refusal.delta`,
`response.reasoning_summary_text.delta`, `response.reasoning_text.delta`,
`response.output_item.added`, `response.output_item.done`,
`response.function_call_arguments.delta`, `response.completed`,
`response.incomplete`, `response.failed`, `error`.

An event of a type that async-openai knows and the translator does not use
carries no data for the turn. So its drop cannot cut the response. This is
not true for an unknown type: its meaning is not known. It can be a new
terminal or failure event. The end-of-stream rule closes that gap.

## Design

### Translator (`backend/responses.rs`)

**The list is the only gate.** At the start of `consume_inner`, if
`!USED_TYPES.contains(&event.event_type())`, write the existing debug line
("unhandled Responses API event") and return `Ok(vec![])`. So an arm with no
list entry is dead code, and the behaviour test of that arm fails. The
`other =>` arm stays as a fallback. A comment on the list says this.

**What SMA-896 needs from `ParseFailure`.** Whether `type` was a JSON
string, and its `SafeType`. The merged code gives exactly that: in
`parse_event` (`backend/event.rs`), `event_type` is `Some(SafeType)` only
when `type` is a JSON string. A missing or non-string `type` gives
`BadShape { event_type: None, .. }`. `UnknownType` is made only from a
string `type`. A string that fails the `SafeType` pattern gives the value
`invalid`. It is still a string that is not a used type (all 11 used types
match the pattern), so it is droppable. No new field is necessary.

New state in `ResponsesTranslator`:

- `parse_drops: usize`: the number of events that `on_parse_failure`
  dropped (step 2 below). Nothing else changes it. The `other =>` arm and
  the new list gate drop events that parsed; they do not count.
- `dropped_unknown` and `dropped_malformed`: the distinct `SafeType` values
  of the drops, each at most 8. `UnknownType` goes to the first,
  `BadShape` to the second.
- `drop_warned: bool`.

A pure function `decide(&self, &ParseFailure) -> Action`, with `Action` one
of `AfterTerminal`, `Drop` or `Error`:

1. `terminal_emitted` is set: `AfterTerminal`.
2. `type` is a JSON string and not in `USED_TYPES`: `Drop`.
3. Else: `Error`.

`on_parse_failure(&mut self, f: ParseFailure) -> Option<ModelError>` calls
`decide` and writes exactly one debug line for each call. Fields: `kind`
(`not_json`, `unknown_type`, `bad_shape`), `event_type` (`SafeType`),
`len`, and `action`. The loop writes no debug line of its own for a parse
failure, and this path does not use the logging branch of
`gate_stream_error`. Then:

- `AfterTerminal`: return `None` (SMA-892).
- `Drop`: count the drop, record the type, return `None`.
- `Error`: call `mark_terminal()` and return `Some(f.to_model_error())`.

`end_of_stream(&mut self) -> Option<ModelError>`: if `terminal_emitted` is
not set and `parse_drops > 0`, call `mark_terminal()` and return
`Some(ModelError::Other(..))` with a fixed text, for example "openai
responses stream ended before a terminal event". Else return `None`. The
kind is `Other`, not `Transport`: `RetryPolicy::is_retryable` retries a
`Transport` error that is the first item of the stream
(`paigasus-helikon-runtime-tokio/src/retry.rs`). Here every attempt fails
the same way and OpenAI bills each one. The conformance contract permits an
`Err` with no `Finish`. Both kinds of drop (unknown and malformed) count:
both are events of unknown effect, and the `Err` is the safe result.

**`mark_terminal()`** is the one place where `terminal_emitted` changes
from false to true. `consume`, `gate_stream_error`, `on_parse_failure` and
`end_of_stream` all call it. When `parse_drops > 0` and `drop_warned` is not
set, it writes one WARN line on target `paigasus::openai::responses` and
sets `drop_warned`. Fields: `dropped` (the count), `unknown` and
`malformed` (the recorded types, each at most 8). Message, for example:
"dropped stream events that did not parse". No payload.

`impl Drop for ResponsesTranslator` writes the same WARN line if
`parse_drops > 0` and `drop_warned` is not set. This covers a cancel and a
consumer that drops the stream early.

The doc comment of `terminal_emitted` names all four callers of
`mark_terminal()`.

### Loop (`invoke`)

Relative to the SMA-893 design:

- `Some(Ok(data))` with `Err(f)` from `parse_event`: SMA-893 writes its debug
  line and calls `gate_stream_error`. This change calls
  `translator.on_parse_failure(f)` instead, and removes the loop's debug
  line. `Some(err)`: yield it and return. `None`: continue.
- The `cancel.is_cancelled()` check before each batched `yield Ok(ev)`
  (PR #442) stays. The `None` arm keeps `warn_unresolved_pending()`, and
  calls `end_of_stream()` after it.
- `None` (end of body): `warn_unresolved_pending()`, then `if let Some(e) =
  translator.end_of_stream() { yield Err(e); }`, then return.
- No other arm changes.

### Docs

- The doc comment of `ResponsesTranslator` gets a paragraph on the drop
  rule, the list of used types and the end-of-stream rule. A comment on the
  list and on the `other =>` arm says that the two must change together.
- `CHANGELOG.md` of the crate: a hand-written `### Fixed` line under
  `## [Unreleased]`. release-plz writes only the commit subject.
- The provenance header of `tests/fixtures/responses_unknown_after_completed.txt`
  and the doc comment of its test in `tests/responses_streaming.rs`: check
  them against the SMA-893 text, and correct them if they describe the old
  path.
- SMA-893 test case 6 (`response.created`, an unknown type, then the end of
  the body) changes. Its new expectation: one `Err` from `end_of_stream`
  (`Other`, the fixed text), and no sentinel in any captured WARN-or-above
  line. That now includes the new drop WARN line. The checks on the
  `UnknownType` error text move to a unit test of the `ParseFailure`
  `Display`, because no stream gives that text after this change.
- Crate README: the paragraph on parse failures (added by SMA-893) gets the
  second Responses exception, the end-of-stream error text and the WARN
  line. The final review found that the first version of this spec missed
  it. mdBook: no change, because the book does not describe event parsing.

## Tests

The first new end-to-end test must fail on the code of SMA-893 before this
change.

Unit tests (`backend/responses.rs`). The existing test helper
`parse_event(raw) -> ResponseStreamEvent` hides the SMA-893 function of the
same name. Rename the helper, for example to `event_from_json`.

- `decide` before the terminal event:
  - `UnknownType` with a valid type, and with `event_type` `invalid` from a
    string type: `Drop`.
  - `BadShape` of a known but unused type (for example
    `response.content_part.added`): `Drop`.
  - `BadShape` of a used type (for example `response.output_text.delta`):
    `Error`.
  - `NotJson`, a missing `type`, a non-string `type`: `Error`.
- `decide` after `response.completed`: `AfterTerminal` for every kind.
- `on_parse_failure` with `Drop`, then a text delta: the delta still gives
  `TokenDelta`. With `Error`: `Some(Err)`, and a later `consume` gives
  `Ok(vec![])`.
- A table test over the 11 used types: the SMA-893 `parse_event` of
  `{"type": t, "sequence_number": 1}` fails, and `decide` gives `Error`. It
  uses no serde error text.
- An omission check: one event for each `consume_inner` arm, and the list
  contains `ev.event_type()`. This is a second check only. The list gate at
  the start of `consume_inner` is the main guard.
- `end_of_stream`: after a drop and no terminal event, `Some(Err(Other))`.
  With no drop, `None`. After a terminal event, `None`. After a drop of a
  known but unused type only, also `Some(Err)`.
- The WARN line (`src/test_tracing.rs` captures WARN), exactly one line in
  each case:
  - drops, then `response.completed`, then `end_of_stream`;
  - drops, then `gate_stream_error(Transport)`;
  - drops, then `Error` from `on_parse_failure`, then `end_of_stream`;
  - drops, then the translator is dropped with no terminal event.
  The line holds the unknown and the malformed types in separate fields,
  and the count. With more than 8 distinct types, a field holds 8 types and
  the count is complete. With no drop, no WARN line. Put a marker string in
  the payload of each dropped event, and check that no captured line
  contains it.
- One lib-level `#[tokio::test]` (current-thread) with wiremock runs the
  first end-to-end case below through the real `invoke` loop and checks
  that there is exactly one WARN line. The tests in `tests/` cannot see
  `test_tracing`.

End-to-end tests with wiremock (`tests/responses_streaming.rs`), with new
hand-made fixtures:

- Text delta, unknown type, text delta, `response.completed`. Both
  `TokenDelta`s, then `Usage` and `Finish`, and no `Err`. This test fails
  before this change.
- Text delta, malformed `response.output_text.delta` (no `delta`),
  `response.completed`. The stream ends with `Err` and has no `Finish`. This
  control case proves that a real error still ends the turn.
- Text delta, malformed known-but-unused event, `response.completed`. The
  stream ends with `Finish` and has no `Err`.
- Text delta, unknown type, then the body ends with no terminal event. The
  stream ends with `Err(Other)`. Control: text delta, then the body ends, with no
  drop. The stream ends with no `Err`, as today.
- Add the new fixtures to `no_responses_fixture_carries_a_done_sentinel`.
- Each fixture has a provenance header (`CONTRIBUTING.md`, "Wire-format
  fixtures"): hand-made, with shapes copied from the existing fixtures and
  the async-openai types.

## Check against the merged SMA-893 code (2026-12-06)

Changes to this spec after the check:

- The `ParseFailure` classifier gives the distinction that this spec needs
  (see "What SMA-896 needs from `ParseFailure`"). The branch "the builder
  adds a field" is void.
- `src/test_tracing.rs` now has `captured_with_debug()`, and
  `backend/test_support.rs` has `run_sse`, `assert_canary` and
  `assert_no_sentinel`. So the debug lines can be tested now. Add a test:
  one drop gives exactly one debug line from `on_parse_failure` with
  `action` `dropped`, and no sentinel in any line.
- SMA-893 test case 6 is the lib test
  `unknown_type_before_terminal_gives_err_without_payload` in
  `backend/responses.rs`. Its new expectation is the one in "Docs". Its
  checks on the `UnknownType` text move to a `Display` unit test in
  `backend/event.rs`, if that module does not have one yet.
- The doc comment of `invoke` ("skipping it is SMA-896") and the doc
  comment of `ParseFailure` ("SMA-896 matches `UnknownType`") change to the
  type-string rule.
- `consume` sets `terminal_emitted` in two places, and `gate_stream_error`
  in one. All three go through `mark_terminal()`.
- The `None` arm calls `warn_unresolved_pending()` (SMA-893). It stays.
- The ErrorAfterTerminalEvent conformance scenario (PR #443) must keep
  passing.

Release: this change is not breaking. No public type, function or feature
changes, and no `Cargo.toml` changes. A stream that gave `Err` for an
unknown type now continues. A stream that dropped an event and has no
terminal event gives `Err(Other)`, where today it gives an `Err` earlier.
The commit type is `fix`. PR #444 already gives the crate a minor bump.

## Relation to the sibling tickets

- SMA-893: this change depends on its transport, `parse_event` and
  `ParseFailure`. It changes the `Some(Ok)` failure branch and the `None`
  arm of the Responses `invoke` loop. If SMA-893 changes the names or
  variants of `ParseFailure`, this spec follows them.
- SMA-894: it edits the same `invoke` loop (a cancel check between yields).
  Whichever PR merges later needs a small rebase.
- SMA-895: no shared files.

## Follow-ups (not in this change)

- Shape drift inside used events: SMA-901.
- An upstream issue or PR at async-openai for a catch-all variant.

## Open questions

- Q1. SMA-893's classifier: the second challenger expects (from the serde
  source, not from a run) that `serde_path_to_error` gives the root path for
  every error inside an internally tagged event. Then SMA-893 case 7 (path
  `delta`) fails, and a "path is `type`" classifier is not reliable. This
  spec does not depend on the classifier (see "What SMA-896 needs from
  `ParseFailure`"). SMA-893 must confirm it. Recommended: the SMA-893
  builder runs that check first.
- If SMA-893 changes its `ParseFailure` design before it merges, this spec
  needs a short update.

## Left to the builder

- The method names and the exact log and error texts, inside the rules
  above.
- The names of the tests and fixtures.

## Spec challenge (2026-12-06, on the revised spec)

Verdict of the Opus challenger: approve with changes, no blocker. Folded in:

- The const list is now the only gate in `consume_inner`, so a new arm with
  no list entry fails its own test.
- One `mark_terminal()` writes the WARN line, so the transport-error path
  is covered; `Drop` covers a cancel.
- One debug line for each parse failure, from `on_parse_failure`, with a
  pure `decide` function for tests.
- The new expectation for SMA-893 test case 6.
- One drop rule on the type string, independent of the SMA-893 classifier.
- The end-of-stream error kind is `Other`, so `RetryingModel` does not retry
  it.
- Separate `unknown` and `malformed` fields in the WARN line; the counter
  `parse_drops`; a lib-level WARN test through `invoke`; the renamed test
  helper; the `NotJson` limit; the SMA-901 reference.

Not folded in: putting the dropped types into the end-of-stream error text.
The WARN line already has them, and the error text stays fixed.
