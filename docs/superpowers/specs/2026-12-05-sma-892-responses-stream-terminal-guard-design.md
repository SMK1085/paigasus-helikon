# SMA-892: no stream item after the terminal event (OpenAI Responses)

Linear: [SMA-892](https://linear.app/smaschek/issue/SMA-892). Related: SMA-891
(the same bug in the Anthropic and Bedrock stream loops, PR #435). Its design
is `docs/superpowers/specs/2026-12-05-sma-891-stream-loop-terminal-guard-design.md`.

## Intent

The core contract (`Model::invoke` docs, `paigasus-helikon-core/src/model.rs`)
says that nothing follows `Finish`, and that only `Usage` follows an `Err`.

The OpenAI Responses stream loop (`invoke` in
`crates/paigasus-helikon-providers-openai/src/backend/responses.rs`) keeps
reading after the translator sends `Finish`. It has no check for a terminal
event:

- A transport error after `Finish` gives `[.., Finish, Err]`.
- An in-band `response.failed` or `error` event after `Finish` gives `Err`.
- An SSE event that async-openai cannot parse gives `Err` (async-openai maps
  it to `OpenAIError::JSONDeserialize`, which arrives on the same
  `Some(Err(e))` arm as a transport error).
- Any other event after `Finish` goes through to the consumer, for example a
  `TokenDelta` or a second `Usage` + `Finish` pair.

The agent loop reads the model stream to its end, so a late `Err` makes it
yield `RunFailed` for a turn that was complete.

async-openai 0.43 reads the SSE stream until `[DONE]` or the end of the body
(`stream_mapped_raw_events` in its `client.rs`). The Responses API sends no
`[DONE]` (SMA-585). So every event after `response.completed` reaches the
translator.

## Goals

- After a terminal event, the stream gives no more items. The terminal events
  are:
  - `Finish`, from `response.completed` or `response.incomplete`;
  - `Err`, from `response.failed` or `error` (today the loop returns after
    this `Err`, so nothing follows it).
- After the terminal event:
  - a transport or parse error from async-openai gives no item. A debug log
    line records it, and the loop continues to read. After a transport
    error, async-openai has stopped, so the stream then ends;
  - an in-band `response.failed` or `error` event gives no item. A debug log
    line records it, and the loop continues to read;
  - every other event gives no item. A debug log line records it, and the
    loop continues to read.
- Before the terminal event, every error gives `Err`, as today.
- A test for each case.

## Non-goals

- OpenAI Chat. It sends `Finish` only at the end of the stream and then
  returns (SMA-891 checked this).
- No change to `paigasus-helikon-core` or to the agent loop.
- No change to the cancellation paths.
- No change to what the translator emits before the terminal event.

## Anti-goals

- A complete turn must not lose its `Finish`, its `Usage` or its tool calls.
- An error before the terminal event must not disappear. A dropped real error
  would make a cut response look complete.
- The debug log must not contain the error text or raw payload. The text of a
  `JSONDeserialize` error can contain payload bytes. The log records the
  error variant names and the length of the message, as SMA-891 does. For a
  dropped event, it records only the event type. No test can check this,
  because `src/test_tracing.rs` captures WARN and above only, by design. Code
  review verifies the log content.

## Known limitation (not fixed here)

async-openai logs the full raw payload at ERROR level on every parse failure
(`map_deserialization_error` in its `error.rs`:
`tracing::error!("failed deserialization of: {}", json_content)`). This
happens before our gate sees the error, and before or after the terminal
event. So an unparseable event after `Finish` gives a complete turn and also
an ERROR log line with the raw event, which can contain model output. This
change does not make that log line, and it cannot stop it. A follow-up ticket
tracks it.

## Approaches

1. **A terminal flag in the translator, with a gate method (recommended).**
   `ResponsesTranslator` gets a `terminal_emitted: bool`. `consume()` sets it
   when it returns the terminal pair or a terminal `Err`. At its start,
   `consume()` drops every event when the flag is set. A new method,
   `gate_stream_error(e) -> Option<ModelError>`, handles the
   `Some(Err(e))` arm of the loop, as in SMA-891. The rule sits next to the
   translator state, and unit tests cover it without a network. The loop
   continues to read the body to its end, so hyper can return the HTTP/1.1
   connection to the pool.
2. **Return from the loop right after the terminal event.** This is the
   simplest fix that the ticket names. It also covers all four cases. But the
   body is then not read to its end. On HTTP/1.1 (a proxy, or a `base_url`
   over plain http), hyper then cannot return the connection to the pool, and
   the next turn needs a new connection. On HTTP/2, which reqwest uses by
   default with api.openai.com, only one stream is reset, so the cost is
   small there. SMA-891 rejected this approach, and the two loops should
   follow one rule. No test checks the read-to-end property; it is a reason
   for the choice, not a tested guarantee.
3. **One contract guard in core.** A stream adapter in `paigasus-helikon-core`
   for all providers. SMA-891 rejected it: it bumps every dependent crate and
   hides translator bugs.

Approach 1 follows the SMA-891 decision (Sven picked it on 2026-12-05 for the
Anthropic and Bedrock loops). It is the recommended approach here. Sven
approves the approach at the spec gate.

## Design

### Translator (`backend/responses.rs`)

- Add the field `terminal_emitted: bool` to `ResponsesTranslator`, `false` in
  `new()`. Its doc comment says what sets it and what it gates.
- `consume()` becomes a thin wrapper around the existing match, which moves
  into a private method (for example `consume_inner`):
  - At the start: if `terminal_emitted` is `true`, log at debug level with
    the event type (`event.event_type()`, the same as the existing
    "unhandled" arm) and return `Ok(vec![])`. This covers an in-band
    `response.failed` or `error` after the terminal event. These events are
    logged at debug level, not at the warn level that the `error` arm uses
    today.
  - Then it calls the inner match. If the result is `Err`, or is `Ok` and
    contains a `ModelEvent::Finish`, it sets `terminal_emitted = true`. The
    flag follows from the output, so no arm has to set it by hand, and a new
    arm that calls `terminal_events` is covered.
- New method:

  ```rust
  /// Gate an error from the stream loop against the terminal event.
  pub(crate) fn gate_stream_error(&mut self, e: ModelError, source: &'static str) -> Option<ModelError>
  ```

  - `source` names the `OpenAIError` variant the error came from
    (`stream_error`, `json_deserialize`, `reqwest`, ...). The loop computes it
    from the `OpenAIError` before `map_openai_error` consumes it. Without it, a
    late parse error and a late in-band error both log as `other`, and a new
    OpenAI event type, the most likely real cause, cannot be seen.
  - If `terminal_emitted` is `true`: log at debug level and return `None`. The
    log line has `source`, the `ModelError` variant name (`transport`,
    `other`, ...) and the length of the message. It does not have the
    `Display` or `Debug` text.
  - Otherwise: set `terminal_emitted = true` and return `Some(e)`.
- Log target for both new log lines: `paigasus::openai::responses`, the
  existing target of this file.

### Loop (`invoke`)

- `Some(Err(e))`: compute `source` from `e`, then
  `match translator.gate_stream_error(map_openai_error(e), source) { Some(e) => { yield Err(e); return; } None => continue }`.
  When the gate gives `None`, the loop continues to read. After a
  `StreamError`, async-openai has already stopped its read loop, so the next
  poll gives `None` and the stream ends. After a `JSONDeserialize`,
  async-openai keeps reading, so `continue` reads a healthy body to its end
  instead of dropping it.
- `translator.consume(event)` → `Err(e)`: no change. `consume()` returns `Err`
  only when no terminal event was emitted before, because the check at its
  start returns `Ok(vec![])` after a terminal event. It yields the `Err` and
  returns, as today.
- `None` and the cancellation arms: no change.

### Docs

- The doc comment of `ResponsesTranslator` lists the event mapping. Add a
  line: after the terminal event (`Finish` or `Err`), every event is dropped
  with a debug log, and the loop gates a stream error through
  `gate_stream_error`.
- Update the doc comment of `consume()` (it says it returns an error if the
  server emits a failure) and the doc comment of `invoke`.
- No mdBook and no README change: the public API does not change. The
  behaviour change is that the stream no longer gives an item after its
  terminal event, which the contract already promised. This is a conscious
  call.
- The crate gets a patch bump through release-plz. No hand bump.

### Tests

The first new end-to-end test must fail on the current code before the fix.

- Unit tests (`backend/responses.rs`, `mod tests`):
  - `gate_stream_error` before any terminal event gives `Some`. A second call
    gives `None`.
  - After `response.completed`, the gate gives `None`.
  - After `response.incomplete`, the gate gives `None`.
  - After `response.failed` (the `Err` of `consume()`), the gate gives `None`.
  - After an `error` event (the `Err` of `consume()`), the gate gives `None`.
  - After `response.completed`, `consume()` returns `Ok(vec![])` for a
    `response.output_text.delta`, a `response.failed`, an `error` event and a
    second `response.completed`.
  - After `response.incomplete`, `consume()` returns `Ok(vec![])` for a
    `response.output_text.delta`.
  - After a gate result of `Some`, `consume()` returns `Ok(vec![])` for a
    `response.output_text.delta`.
  - A fixture-shape test: for each new fixture, read it with `include_str!`
    and check that each `data:` line parses to the intended
    `ResponseStreamEvent` variant. The one exception is the line with the
    unknown `type` in the unknown-event fixture: the test checks that this
    line does not parse. `ResponseStreamEvent` has no catch-all
    variant, so a fixture line that does not match the vendored type becomes
    `JSONDeserialize` on the `Some(Err)` arm. The end-to-end test would then
    pass through the gate and not through the `consume()` check it claims to
    test. (For example, `ResponseErrorEvent` requires `sequence_number`.)
- End-to-end tests with wiremock (`tests/responses_streaming.rs`), with new
  hand-made fixtures:
  - A text turn through `response.completed`, then `response.failed`. The
    stream ends with `Finish` and has no `Err`.
  - A text turn through `response.completed`, then an `error` event. Same
    assertion.
  - A text turn through `response.completed`, then a
    `response.output_text.delta`. The stream ends with the one `Finish` and
    has no `TokenDelta` after it.
  - A text turn through `response.completed`, then an event with an unknown
    `type`. This tests the parse path on purpose: the event becomes
    `JSONDeserialize` and goes through the gate. The stream ends with
    `Finish` and has no `Err`.
  - Add the new fixtures to `no_responses_fixture_carries_a_done_sentinel`.
  - Fixture provenance headers follow `CONTRIBUTING.md` → "Wire-format
    fixtures": hand-made protocol-violation fixtures, as
    `responses_failed.txt` is. Copy each shape field by field from the
    existing fixtures and the vendored async-openai types.
    `.gitattributes` line 15 already pins
    `crates/paigasus-helikon-providers-openai/tests/fixtures/*.txt` to LF.
- End-to-end tests with a raw TCP server (new file,
  `tests/responses_transport_error.rs`). wiremock cannot cut a body. Copy the
  helper from `providers-anthropic/tests/transport_error.rs`: it reads the
  whole request, writes one chunk of a chunked `text/event-stream` response,
  then calls `shutdown()` with no final `0\r\n\r\n` chunk. Each case runs in
  `tokio::time::timeout`. Do not copy `mod common` or
  `install_crypto_provider()`: the OpenAI tests do not need them. The inline
  SSE payload gets a provenance doc comment (CONTRIBUTING rule 5).
  - Case 1: the payload is a text turn through `response.completed`. The
    stream ends with `Finish` and has no `Err`. Exactly one `Finish`.
  - Case 2 (the control case): the payload stops before `response.completed`.
    The stream ends with `Err(ModelError::Transport(_))` after the text
    delta. This proves that the server really makes a transport error.

## Follow-ups (not in this change)

- async-openai logs the raw payload at ERROR on a parse failure (see "Known
  limitation").
- The loop does not check `cancel` between the yields of one `consume()`
  result. A cancel between `Usage` and `Finish` still yields `Finish`.
- A "clean stop, then abort" scenario in `tests/provider-stream-conformance`
  would guard every provider against this bug class.
- An unknown event type before the terminal event fails the whole turn,
  because `ResponseStreamEvent` has no catch-all variant.

## Left to the builder

- The exact debug log message text.
- The names of the new tests and fixtures.
- Whether the variant-name mapping of the gate is a small private helper
  function.
