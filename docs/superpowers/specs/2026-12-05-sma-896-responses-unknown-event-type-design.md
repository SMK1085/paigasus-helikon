# SMA-896: an unknown Responses event type must not fail the turn

Linear: [SMA-896](https://linear.app/smaschek/issue/SMA-896). Related:
SMA-892 (the terminal guard, PR #438, spec
`docs/superpowers/specs/2026-12-05-sma-892-responses-stream-terminal-guard-design.md`),
SMA-893 (async-openai logs the raw event at ERROR level), SMA-894 (a cancel
check between yields, same `invoke` loop).

Status: draft for Gate 1. Items marked "recommended, pending Gate 1" need a
decision from Sven.

## Intent

async-openai 0.43.0 parses each Responses SSE event into
`ResponseStreamEvent` (`src/types/responses/stream.rs`). The enum is
internally tagged on `type` and has no catch-all variant. An event with a
`type` that the enum does not know fails the parse. async-openai then calls
`map_deserialization_error` (`src/error.rs`). That function logs the full raw
event at ERROR level and returns `OpenAIError::JSONDeserialize`.

The error arrives in `invoke`
(`crates/paigasus-helikon-providers-openai/src/backend/responses.rs`) on the
`Some(Err(e))` arm. Before the terminal event, `gate_stream_error` passes it
through, and the turn ends as `RunFailed`. At that point the loop cannot tell
an unknown type from a malformed event of a known type. Both arrive as the
same `JSONDeserialize` error.

So a new, harmless event type from OpenAI can fail every turn until we update
async-openai. After the terminal event, SMA-892 already drops the error. This
change is about the events before the terminal event.

## Evidence: does OpenAI send types that async-openai does not know?

Method: a comparison of the type strings, done on 2026-12-05.

- async-openai 0.43.0: the `ResponseStreamEvent` enum has 59 variants, each
  with a `#[serde(rename = "...")]` type string.
- OpenAI: `src/resources/responses/responses.ts` in `openai/openai-node`,
  `master`, last change 2026-12-04. This file is generated from the OpenAI API
  specification. Its `ResponseStreamEvent` union (the SSE events) has 59
  members.
- Result: the 59 SSE type strings are the same in both. The node SDK has five
  more type strings: `response.steer`, `response.steer.accepted`,
  `response.steer.pending`, `response.steer.failed` and `response.create`.
  These are in the WebSocket unions (`ResponsesServerEvent` and the client
  events), not in the SSE union.

Conclusion: on 2026-12-05 we found no SSE event type that OpenAI documents and
async-openai 0.43.0 does not know. The bug is a risk, not an observed failure.
The risk is real: OpenAI adds event types over time, and async-openai follows
some weeks later. The steer events show that new types appear. If OpenAI
brings them to SSE, async-openai 0.43.0 fails every such turn.

Limits of this evidence: it compares the SDK source, not captured traffic. We
have no capture with an unknown type. The fixtures in this change are
hand-made and say so in their provenance header.

## Goals

- An SSE event whose `type` is valid JSON text, before the terminal event,
  and that the translator does not use, gives no item. The loop continues.
  This covers:
  - a `type` that async-openai does not know;
  - a `type` that async-openai knows but the translator does not use, when
    the event does not parse (recommended, pending Gate 1; see "Open
    questions", Q1).
- A debug log line records the dropped event. It contains the event type and
  no payload.
- A malformed event of a type that the translator uses still gives `Err`.
  The turn ends as today.
- If the stream drops one or more events after a failed parse, and the body
  then ends with no terminal event, the stream gives `Err` (see "End of
  stream after a drop"). A dropped event of unknown meaning must not make a
  cut response look complete.
- An event that is not valid JSON still gives `Err` before the terminal
  event, as today.
- For the Responses backend, a valid-JSON event that does not parse no longer
  makes async-openai write the raw event to the log (part of SMA-893, see
  "Overlap with SMA-893").
- A test for each case.

## Non-goals

- The OpenAI Chat backend. It has no event `type` tag. SMA-893 covers its log
  line.
- Shape drift inside an event that the translator uses. Example: a new
  `OutputItem` type in `response.output_item.added` or in the `output` array
  of `response.completed`. `OutputItem` has no catch-all variant either, so
  such an event still fails the turn. See "Follow-ups".
- A change to async-openai upstream.
- No change to `paigasus-helikon-core`, to the agent loop or to the
  cancellation paths.

## Anti-goals

- A dropped real error makes a cut response look complete. So every parse
  failure of an event type that the translator uses must still give `Err`.
- The new log lines must not contain the payload, the serde error text or the
  model output. The serde error text can contain a value from the payload
  (for example `invalid type: string "..."`).
- A request must not lose `stream: true` (see "The byot side effect").
- SMA-892 must stay true: after the terminal event, nothing gives an item.

## Approaches

1. **A `serde_json::Value` stream (byot), then a typed parse in this crate
   (recommended, pending Gate 1).** Turn on the `byot` feature of
   async-openai. Call `create_stream_byot` with `R = serde_json::Value`.
   async-openai then parses each event only to `Value`. That parse fails only
   on text that is not JSON. This crate parses the `Value` to
   `ResponseStreamEvent` and decides what to do on a failure, with the
   `type` field in hand.
   - It fixes this ticket.
   - It also stops the async-openai ERROR line for every valid-JSON event on
     the Responses backend. That is the Responses half of SMA-893.
   - Costs: the `byot` feature has a side effect (next section). Each event
     is parsed twice (text to `Value`, `Value` to the typed event). The
     events are small, and the network is much slower, so the cost is small.
2. **Keep the typed stream; classify the `JSONDeserialize` error.** The
   error carries the raw event text (`JSONDeserialize(e, body)`). On that
   arm, parse `body` to `Value` and read `type`. Drop the event when the
   translator does not use the type.
   - No new feature. A smaller diff.
   - async-openai still writes the raw event at ERROR level, before our
     code runs. SMA-893 then needs approach 1 anyway, so the code changes
     twice.
3. **Upstream: a catch-all variant in async-openai.** Ask async-openai to
   add `#[serde(other)]`-style handling, or to log without the payload.
   - The lead time is unknown, and we cannot control it. It can run in
     parallel to approach 1, but it does not replace it.

4. **Read the SSE stream with reqwest and eventsource-stream directly.**
   async-openai's `Config` (`url`, `headers`, `query`) and
   `Client::config()` are public, and so are `WrappedError` and
   `ApiErrorResponse`. This crate could send the request and read the SSE
   frames itself.
   - No global feature change, so no side effect for users.
   - It also removes the residual ERROR line for text that is not JSON.
   - Costs: this crate then owns the HTTP error mapping and the SSE frame
     rules (`keepalive`, `[DONE]`, SSE errors), and it loses the executor of
     async-openai (a custom `http_client`, middleware). The Chat backend
     would need the same work for SMA-893. This is a larger change with more
     new code to test.

Recommendation: approach 1. It fixes this ticket and the Responses half of
SMA-893 with one change to the loop. Approach 2 would change the same lines
again for SMA-893.

### Which events are "known"?

Two ways to decide, after a parse to `ResponseStreamEvent` fails:

- **A. Known = a type that the translator uses (recommended, pending Gate
  1).** A const list in `backend/responses.rs` of the 11 types with a match
  arm in `consume_inner`: `response.output_text.delta`,
  `response.refusal.delta`, `response.reasoning_summary_text.delta`,
  `response.reasoning_text.delta`, `response.output_item.added`,
  `response.output_item.done`, `response.function_call_arguments.delta`,
  `response.completed`, `response.incomplete`, `response.failed`, `error`.
  A parse failure of one of these types gives `Err`. A parse failure of any
  other type drops the event.
- **B. Known = a type that async-openai knows.** This needs a list of the 59
  async-openai types. The list goes out of date at each async-openai update,
  and nothing makes it fail. The other way to get it, a match on the serde
  error text `unknown variant`, depends on a message format.

Option A needs no knowledge of async-openai's list. An event of a type that
async-openai knows and the translator does not use carries no data for the
turn. So its drop cannot cut the response. This is not true for an unknown
type: its meaning is not known. It can be a new terminal or failure event.
The rule in "End of stream after a drop" closes that gap. Option A also covers shape drift in an unused event, for
example a new field value in a `response.web_search_call.*` event. That is
the same class of bug as this ticket.

Option A reads the ticket's second acceptance criterion ("a malformed event
of a known type still gives `Err`") as "known to the translator". Sven
decides this at Gate 1 (Q1).

## The byot side effect

The `byot` feature changes the typed methods of async-openai too. In
async-openai 0.43.0, `Responses::create_stream` sets `request.stream =
Some(true)` only under `#[cfg(not(feature = "byot"))]`
(`src/responses/responses_.rs`, line 60). The `_byot` copy has the same body,
so it does not set `stream` either. `Chat::create_stream` and `Chat::create`
have the same `cfg` (`src/chat.rs`, lines 46 and 79).

`byot` also removes these `cfg(not(feature = "byot"))` blocks in
async-openai 0.43.0:

- `completion.rs` lines 41 and 74: `Completions::create_stream` no longer
  sets `stream: true`, and `Completions::create` no longer rejects it.
- `image.rs` lines 52 and 97: the streaming image generate and edit calls
  no longer set `stream`.
- `audio/speech.rs` line 48 and `audio/transcriptions.rs` line 54: no
  stream checks.
- `embedding.rs` lines 38 and 61: no checks of the base64 encoding format.

Consequences:

1. **This crate.** The Responses `build_request` does not set `stream` today.
   It relies on `create_stream`. With `byot` on, the request goes out with no
   `stream` field, and the server answers with one JSON body, not SSE. So
   `build_request` must set `body.stream = Some(true)`. The Chat
   `build_request` already sets `stream(true)`.
   This is also a fix for a bug that exists today: Cargo unifies features. If
   any crate in a user's build turns on `async-openai/byot`, the current code
   sends Responses requests without `stream`.
2. **Users who also use async-openai directly.** Cargo unifies features in
   the user's build. After this change, their own calls to the typed
   `create_stream` no longer set `stream: true`, and the typed `Chat::create`
   no longer rejects `stream: true`. Code that relies on that behaviour
   changes. The same applies to every method in the list above. For example,
   a streaming `Completions::create_stream` call without `stream: true` gets
   one JSON body, eventsource finds no SSE event, and the stream ends empty
   with no error. The effect applies only when the user's async-openai
   resolves to the same 0.43.x version as ours. This is a change in a
   dependency feature, not in our public API. Sven decides at Gate 1 whether
   it is acceptable (Q2).
3. **Rollback.** If a later change removes `byot` again, the behaviour of the
   user's async-openai changes back. That removal needs the same upgrade
   note.

A wiremock test cannot see a missing `stream` field, because the mock serves
the fixture to any body. So a wire test must check that the request body has
`"stream": true` (see "Tests").

## Design

### `Cargo.toml` (`paigasus-helikon-providers-openai`)

Add `byot` to the async-openai features:
`features = ["chat-completion", "responses", "byot"]`. The workspace pin does
not change. `async-openai-macros` 0.3.0 is already in `Cargo.lock`.

### `build_request`

Set `stream: Some(true)` in the `CreateResponse` value. Update the module doc
comment: it says today that `create_stream` sets `stream: true`.

### Translator

Add a method, for example `consume_value(&mut self, value: serde_json::Value)
-> Result<Vec<ModelEvent>, ModelError>`. In this order:

1. If `terminal_emitted` is set, drop the event with the SMA-892 debug log
   line. Do not parse it. (A malformed event after the terminal event gives
   no item, as SMA-892 requires.)
2. Read `type` with `value.get("type").and_then(Value::as_str)`. Copy it to
   an owned `String` before the parse consumes `value`.
3. `serde_json::from_value::<ResponseStreamEvent>(value)`:
   - `Ok(event)`: call `self.consume(event)`, as the loop does today. All
     current behaviour stays the same, including the debug log for a known
     but unused type.
   - `Err(e)` and the type is in the list of used types (option A): set
     `terminal_emitted` and return `Err(ModelError::Other(anyhow!("malformed
     openai response: {e}")))`. This is the same text that
     `map_openai_error` makes from `JSONDeserialize` today. It goes into the
     error value only, never into a log line.
   - `Err(e)` and the type is not in the list: drop the event with a debug
     log line, and add one to a `dropped_unparsed` counter. The log field
     is the type string. It comes from the server, so log it with Debug
     escapes (`?`) and cut it to 64 characters. No error text, no payload.
   - `Err(e)` and there is no `type`, `type` is not a string, or the value is
     not a JSON object: give `Err`, as in the "used type" case. We cannot
     tell what the event was, and this is the behaviour today.

The existing typed `consume` stays. All existing unit tests call it and do
not change.

The list of used types is a private const next to `consume_inner`. A comment
on the list and on the `other =>` arm says that the two must change
together. Two unit tests guard the list (see "Tests"). Neither uses the text
of a serde error.

### End of stream after a drop

Today, an unknown event before the terminal event gives `Err`, and the turn
fails. After this change, the event is dropped. If the body then ends with
no terminal event, the loop reaches `None => return`, and the stream ends
with no `Finish` and no `Err`. Core accepts a text-only turn with no
`Finish` as a normal `Stop` turn (`no_finish_text_only_still_stop` in
`paigasus-helikon-core/src/model.rs`). So the dropped event could have been
a new failure event, and the cut turn would look complete. That is a
regression from `main`.

Rule (recommended, pending Gate 1, Q5): in the `None` arm, if
`terminal_emitted` is not set and `dropped_unparsed` is above zero, yield
`Err(ModelError::Transport(..))` with a fixed message, for example "stream
ended before a terminal event". Then return. The conformance contract
permits an `Err` with no `Finish`. A translator method (for example
`end_of_stream() -> Option<ModelError>`) holds the rule, so a unit test can
cover it.

A wider rule is possible: `Err` for every Responses stream that ends with no
terminal event, also when nothing was dropped. That closes a gap that exists
today for a clean cut of the body. But it can change the behaviour for
OpenAI-compatible servers behind `base_url`. This spec does not do it (Q5).

### Loop (`invoke`)

- Call `responses_client.create_stream_byot::<_, serde_json::Value>(body)`
  (the builder confirms the exact generic call).
- The stream items are `Result<Value, OpenAIError>`.
- `Some(Ok(value))` calls `translator.consume_value(value)`. The rest of the
  arm does not change.
- `None` asks the translator for the end-of-stream rule above.
- `Some(Err(e))` does not change. It now gets transport errors, SSE errors
  (`StreamError::EventStream`), and `JSONDeserialize` only for text that is
  not JSON.

What stays the same: async-openai still handles the SSE frame in
`stream_mapped_raw_events` (`src/client.rs`, line 827). It still skips
`keepalive` events, stops on `[DONE]`, and maps an SSE error to
`StreamError::EventStream`. The byot path uses the same function. Only the
parse closure is different. So `gate_stream_error` and the SMA-892 rules keep
working.

### Docs

- The doc comment of `ResponsesTranslator` gets a paragraph on the drop rule
  and the list of used types.
- The doc comment of `invoke` says that the stream is read as `Value`.
- CHANGELOG: release-plz writes only the commit subject. So the PR adds a
  hand-written entry under `## [Unreleased]` in
  `crates/paigasus-helikon-providers-openai/CHANGELOG.md`: a `### Fixed`
  line, and a `### Upgrade notes` paragraph with the full list of `byot`
  side effects from "The byot side effect".
- Existing texts that become false: the provenance header of
  `tests/fixtures/responses_unknown_after_completed.txt` (lines 4-7) and the
  doc comment in `tests/responses_streaming.rs` (lines 388-389). Both say
  that the unknown line goes through the gate. After this change, the
  terminal check of `consume_value` drops it. Update both.
- mdBook and crate README: no change. No public API changes. The book page
  `docs/book/src/concepts/model-providers.md` does not describe event
  parsing. This is a conscious decision, not a skipped step.

## Tests

The first new end-to-end test must fail on the current code before the fix.

Unit tests (`backend/responses.rs`, `mod tests`):

- `consume_value` with an unknown `type` before the terminal event gives
  `Ok(vec![])`. A text delta after it still gives `TokenDelta`.
- `consume_value` with a malformed `response.output_text.delta` (no `delta`
  field) gives `Err`. A later `consume_value` gives `Ok(vec![])`.
- `consume_value` with a malformed `response.completed` gives `Err`.
- `consume_value` with a malformed event of a known but unused type (for
  example `response.content_part.added` with no `part`) gives `Ok(vec![])`
  (option A).
- `consume_value` with no `type` field gives `Err`. The same for
  `{"type": 5}`, `{"type": null}`, `[]`, `"x"` and `123`.
- A table test over all 11 used types: `consume_value(json!({"type": t,
  "sequence_number": 1}))` gives `Err` and sets the terminal flag. If an
  entry is missing from the list, this test fails.
- An omission test: build one event for each `consume_inner` arm (the
  module has most of the helpers) and check that the list contains
  `ev.event_type()`. `EventType::event_type()` gives the static type string,
  so the test uses no error text. If someone adds an arm but not the list
  entry, this test fails.
- The end-of-stream rule: after a dropped unknown event and no terminal
  event, `end_of_stream()` gives `Some(Err)`. With no drop, it gives `None`.
  After a terminal event, it gives `None`.
- `consume_value` after `response.completed` gives `Ok(vec![])` for an
  unknown type and for a malformed `response.output_text.delta`.
- The list check described in "Translator".

End-to-end tests with wiremock (`tests/responses_streaming.rs`), with new
hand-made fixtures:

- Text delta, unknown type, text delta, `response.completed`. The stream has
  both `TokenDelta`s, then `Usage` and `Finish`, and no `Err`. This test
  fails on the current code.
- Text delta, malformed `response.output_text.delta`, `response.completed`.
  The stream ends with `Err` and has no `Finish`. This is the control case:
  it proves that a real error still ends the turn.
- Text delta, malformed known-but-unused event, `response.completed`. The
  stream ends with `Finish` and has no `Err` (option A).
- `response.completed`, then a `data:` line that is not JSON. The stream ends
  with `Finish` and has no `Err`. This keeps the SMA-892 coverage of a parse
  error on the gate path. Since this change, the existing
  `responses_unknown_after_completed.txt` test goes through the terminal
  check of `consume_value`, not through the gate.
- A `data:` line that is not JSON before `response.completed`. The stream
  ends with `Err`, as today.
- Text delta, unknown type, then the body ends with no terminal event. The
  stream ends with `Err` (the end-of-stream rule). Control: text delta, then
  the body ends, with no drop. The stream ends with no `Err`, as today.
- Add the new fixtures to `no_responses_fixture_carries_a_done_sentinel`.
- Each fixture has a provenance header (`CONTRIBUTING.md`, "Wire-format
  fixtures"): hand-made, with shapes copied from the existing fixtures and
  the async-openai types. `.gitattributes` already pins the fixture folder
  to LF.

Wire test (`tests/responses_wire.rs`): the request body has `stream` set to
`true`. Use `wiremock::matchers::body_partial_json(json!({"stream": true}))`,
so that the mock does not answer a request without it. (serde_json writes
`"stream":true` with no space, so a text match is fragile.) This test must fail if `build_request` does not set `stream`.

Log test for the SMA-893 part (in `backend/responses.rs`, because
`src/test_tracing.rs` is private to the crate and captures WARN and above):

- `test_tracing::captured()` gives `(target, fields)` and no level. So put a
  unique marker string in the payload of the unknown event.
- Serve the unknown-type fixture with wiremock and read the whole stream. No
  captured line contains the marker.
- Control case: serve a fixture with a `data:` line that is not JSON and
  contains the marker. A captured line contains the marker (the
  async-openai ERROR line). Without this control, the first test could pass
  because the capture does not see the line.
- Caveat for the builder: `test_tracing` buffers per thread. async-openai
  reads the SSE stream in a `tokio::spawn` task. The test must use the
  current-thread runtime (the `#[tokio::test]` default), so that the task
  runs on the test thread. The control case shows whether this holds.

The debug log lines cannot be checked by a test, because `test_tracing`
captures WARN and above by design. Code review checks that they contain no
payload, as in SMA-892.

## Overlap with SMA-893

SMA-893: async-openai writes the raw event at ERROR level when it cannot
parse it. It covers the Chat and the Responses backend, before and after the
terminal event.

This change fixes, for the Responses backend:

- every event that is valid JSON, before and after the terminal event. The
  parse to the typed event moves into this crate, and this crate logs no
  payload.

This change does not fix:

- Responses: a `data:` line that is not JSON. async-openai still fails the
  parse to `Value` and writes the line at ERROR level. This needs a cut or
  corrupt SSE frame, which is rare, but it can contain model output.
- Chat: all of it. The Chat backend can use the same byot approach
  (`Chat::create_stream_byot` exists in 0.43.0). Chat events have no `type`
  tag, so only the log line changes there, not the error behaviour.
- Other async-openai log lines with raw text: `read_error_response` logs the
  body of a 5xx answer at WARN (`Server error: {status} - {message}`), and a
  non-JSON 4xx error body goes through `map_deserialization_error`. These are
  outside both tickets as written. SMA-893 can decide on them.

Recommended build order (pending Gate 1, Q3): SMA-896 first. It turns on
`byot`, sets `stream: true` and moves the Responses parse into this crate.
SMA-893 then becomes smaller: the Chat backend with the same pattern, the
non-JSON residual (an upstream change or a docs note on the
`async_openai::error` target), and the 5xx WARN line if Sven wants it. One
combined PR is also possible, but it mixes a behaviour fix with a log fix in
two backends.

## Overlap with SMA-894 and SMA-895

- SMA-894 (a cancel check between yields) edits the `Some(Ok(..))` arm of
  the same `invoke` loop. This change replaces the call in that arm
  (`consume` becomes `consume_value`). The yield loop stays. Whichever PR
  merges second needs a small rebase of a few lines. No order is required.
- SMA-895 edits `tests/provider-stream-conformance` only. No file overlap.

## Follow-ups (not in this change)

- Shape drift in an event that the translator uses: a new `OutputItem` type
  in `response.output_item.added`, `response.output_item.done` or the
  `output` array of `response.completed` still fails the turn. The terminal
  event carries the whole `output` array, so one unknown item type there
  fails every turn that has it. This is a larger risk than an unknown event
  type. Not filed; see Q4.
- A compile hazard that exists today: with `async-openai/middleware` (also
  in its `full` feature) in a user's build, `OpenAIError` gets a `Boxed`
  variant. `map_openai_error` (`src/error.rs`) and `openai_error_source`
  (`backend/responses.rs`) have no arm for it and no wildcard, so this crate
  does not compile in such a build. Not filed; see Q6.
- Observability: a dropped event logs at debug level only. A new event type
  that carries content gives a short answer with `Finish(Stop)` and no log
  line at the default level. One WARN line per stream, at the terminal
  event, with the dropped type names (capped, no payload), would show it.
  The ticket asks for debug level, so this spec does not add it (Q7).
- An upstream issue or PR at async-openai: a catch-all variant, and a log
  line without payload in `map_deserialization_error`.

## Open questions (for Gate 1)

- **Q1.** Does "known" in the second acceptance criterion mean "used by the
  translator" (option A) or "known to async-openai" (option B)? Recommended:
  option A. A dropped unused event cannot cut the response, and option A
  needs no list that goes out of date.
- **Q2.** Is the `byot` side effect acceptable for users who also call
  async-openai directly? Recommended: yes, with a note in the commit body and
  the CHANGELOG. SMA-893 needs `byot` for the Chat backend anyway.
- **Q3.** One combined change with SMA-893, or SMA-896 first? Recommended:
  SMA-896 first, then a smaller SMA-893.
- **Q4.** File a Linear ticket for shape drift inside used events (see
  "Follow-ups")? Recommended: yes.
- **Q5.** How wide is the end-of-stream rule? Recommended: `Err` only after
  a dropped event that did not parse. The wider rule (every stream with no
  terminal event) can be a separate ticket.
- **Q6.** File a Linear ticket for the `middleware` / `Boxed` compile
  hazard? Recommended: yes.
- **Q7.** Add one WARN line per stream that lists the dropped unknown types?
  Recommended: yes, capped at a few names, no payload. It changes the
  ticket's "debug log" wording, so Sven decides.
- **Q8.** Update SMA-893 in Linear to say that its Responses half (valid
  JSON) is done here? Recommended: yes, after Gate 1.

## Left to the builder

- The method name (`consume_value` or another) and the exact log texts.
- The names of the tests and fixtures.
- The exact generic call of `create_stream_byot`.

## Spec challenge (2026-12-05)

Verdict of the Opus challenger: approve with changes. Folded in:

- BLOCKER: a dropped unknown event can make a cut response look complete.
  Added "End of stream after a drop" and its tests.
- MAJOR: the full list of `byot` side effects; a hand-written CHANGELOG
  entry, because release-plz writes only the commit subject; two list
  guards that use no serde error text.
- MINOR: a marker-based log test, a `body_partial_json` wire matcher, two
  texts that become false, a capped and escaped log field, no
  `e.classify()`, a rollback note, the edge-case tests, and the
  `middleware` compile hazard as a follow-up.
- Questions: the direct reqwest approach (now approach 4, not
  recommended), the end-of-stream scope (Q5), a WARN line (Q7), the SMA-893
  update (Q8).

Not folded in: keeping the server's `message` in the `Err` for a malformed
`error` event. It is an improvement, not part of this bug. The builder can
add it.
