# SMA-891: no stream error after the terminal event (Anthropic, Bedrock)

Linear: [SMA-891](https://linear.app/smaschek/issue/SMA-891). Related: SMA-866
(the same guard inside the Bedrock translator) and SMA-892 (the same gap in
OpenAI Responses, filed from this work).

## Intent

The core contract (`Model::invoke` docs, `paigasus-helikon-core/src/model.rs`)
says that nothing follows `Finish`, and that only `Usage` follows an `Err`.

The Anthropic and Bedrock stream loops keep reading after the translator sends
its terminal event. When the event stream then fails, the loop yields `Err`
with no check. The stream gives `[.., Finish, Err]`, or a second `Err` after a
terminal `Err`. The agent loop (`core/src/agent.rs`, the `Err(e)` arm of the
model stream read) yields `RunFailed` for it, although the turn was complete.

After the translator has sent its terminal event, a connection reset must not
fail the run. This applies **only after the terminal event**. See "Kept on
purpose" below.

## Goals

- After a terminal event (`Finish` or an `Err`), an error from the event loop
  gives no item. A debug log line records it, and the stream ends.
- This applies to every error source in the loop:
  - a transport or stream error from the event stream;
  - Anthropic: an `Err` from `MessageTranslator::consume()` (an in-band SSE
    `error` event, or a translator error such as an `input_json_delta` for an
    index with no open `tool_use` block);
  - Bedrock: an in-band service exception on the event stream (it arrives as
    `SdkError::ServiceError` through `recv()`).
- Before the terminal event, every such error gives `Err`, as today.
- The same rule in the Anthropic and the Bedrock stream loops, with tests.

## Non-goals

- OpenAI Responses has the same gap. SMA-892 tracks it.
- OpenAI Chat and LiteLLM do not have the gap. They send `Finish` only at a
  clean end of stream (or `[DONE]`) and then return. Gemini does not break the
  contract either, but it shows a related symptom: it sends `Finish` only at a
  clean end of stream, so a reset after its last chunk still gives `Err`. That
  is the "Kept on purpose" rule below, not this bug.
- Content deltas (`TokenDelta`, `ToolCallDelta`) after `Finish` in the
  Anthropic translator. The `stream.rs` docs record them as a known, deliberate
  gap. This change does not touch them.
- No change to `paigasus-helikon-core` or to the agent loop.
- No change to the cancellation paths.

## Kept on purpose

A reset in the window between the stop reason and the terminal event still
gives `Err` and no `Finish`:

- Anthropic: between `message_delta` (stop reason) and `message_stop`.
- Bedrock: between `MessageStop` and `Metadata`.

This is the SMA-531 rule: an error wins over a buffered stop reason. The test
`error_after_buffered_stop_reason_emits_no_finish`
(`providers-anthropic/tests/messages_streaming.rs`) pins it. The new gate
**must not** flush a buffered stop reason (it must not call `finish()`).

## Anti-goals

- A complete turn must not lose its `Finish` or its tool calls.
- An error before the terminal event must not disappear. A dropped real error
  would make a cut response look complete.
- In Bedrock, a `Metadata` event after a terminal `Err` must still give its
  `Usage` (SMA-866). The loop must keep reading after an `Err` item that
  `consume()` gives (a refused tool call, the both-tools error). The `Err` arm
  of `recv()` still returns: after an in-band service exception the SDK ends
  the receiver, so no event follows, and after a transport error the body is
  broken.
- The debug log must not contain raw payload bytes. The crates already forbid
  raw payload in logs.

## Approaches

1. **A gate method on each translator (chosen).** Each translator gets one
   method that takes the error. After a terminal event, it logs at debug level
   and returns `None`. Otherwise it records the terminal event and returns
   `Some(error)`. The loop yields the error if there is one, then returns. The
   rule sits next to the existing `terminal_emitted` logic, and unit tests can
   cover it without a network.
2. **A read-only getter, with the rule in each loop.** This is smaller, but only
   an end-to-end test can cover the rule. For Bedrock, that needs a fake AWS
   event stream.
3. **One contract guard in core.** A stream adapter that drops every item the
   contract forbids, for all providers. It changes `paigasus-helikon-core`,
   which bumps every dependent crate. It also hides translator bugs that the
   SMA-866 tests now find. Too large for this bug.
4. **Stop reading right after the terminal event.** Rejected for two reasons.
   The body is then not read to its end, so hyper cannot return the HTTP/1.1
   connection to the pool, and the next turn needs a new TLS handshake. And
   Bedrock must keep reading after an `Err` item from `consume()` to get the
   `Usage` of `Metadata`.

Sven picked approach 1 on 2026-12-05.

## Design

### The method (both translators)

```rust
/// Gate an error from the stream loop.
pub(crate) fn gate_stream_error(&mut self, e: ModelError) -> Option<ModelError>
```

- If `terminal_emitted` is `true`: log at debug level and return `None`. The
  log line has the error variant name (`Transport`, `Rejected`, ...) and the
  length of its message. It does not have the `Display` or `Debug` text of the
  error, because that text can contain raw frame bytes (Bedrock `RawMessage`
  in `map_sdk_error`'s `{err:?}`, Anthropic `EventStreamError::Parser`).
- Otherwise: record the terminal event and return `Some(e)`. Anthropic sets
  `terminal_emitted = true`. Bedrock calls `mark_terminal(false)`, so
  `finish_emitted` stays `false`.
- It never calls `finish()` and never flushes a buffered stop reason.

Log targets: `paigasus::anthropic::stream` and `paigasus::bedrock::stream`.
The level is debug, as the ticket says. (A warn level for dropped in-band service exceptions was considered and not
taken: the ticket asks for debug, and after the terminal event the turn is
complete, so the error has no effect on the run.)

### Anthropic (`crates/paigasus-helikon-providers-anthropic`)

- `stream.rs`: add `gate_stream_error` to `MessageTranslator`.
- `model.rs`, both error arms of the event loop go through the gate:
  - `Some(Err(e))` (transport):
    `if let Some(e) = translator.gate_stream_error(ModelError::Transport(e.to_string())) { yield Err(e); } return;`
  - `translator.consume(parsed)` → `Err(e)`:
    `if let Some(e) = translator.gate_stream_error(e) { yield Err(e); } return;`
- `consume()` itself does not change. The one gate in `model.rs` covers the
  in-band `error` event, the translator errors, and any `consume()` error that
  is added later.

### Bedrock (`crates/paigasus-helikon-providers-bedrock`)

- `stream.rs`: add `gate_stream_error` to `StreamTranslator`.
- `model.rs`, the `Err(e)` arm of the event loop:
  `if let Some(e) = translator.gate_stream_error(map_sdk_error(e)) { yield Err(e); } return;`
- `consume()` returns its errors as items in a `Vec` and already gates them
  (SMA-866). It does not change.

### Tests

The first new test of each crate must fail on the current code before the fix.

- Anthropic unit tests (`stream.rs`):
  - The gate before any terminal event gives `Some`.
  - After `Finish` (a text turn through `message_stop`), it gives `None`.
  - After the `refusal` stop reason `Err`, it gives `None`.
  - After the both-tools `Err` (synthesizing mode), it gives `None`.
  - After a gated error that gave `Some`, a second call gives `None`.
- Anthropic end-to-end tests (wiremock, `tests/messages_streaming.rs`):
  - A new fixture: a text turn through `message_stop`, then an `event: error`.
    The stream ends with `Finish` and has no `Err`.
  - A new fixture: a text turn through `message_stop`, then an
    `input_json_delta` at an index with no open block. The stream ends with
    `Finish` and has no `Err`.
  - Fixture provenance headers follow `CONTRIBUTING.md` → "Wire-format
    fixtures". These are hand-made protocol-violation fixtures, as the
    existing `error_after_message_delta.txt` is. The `.gitattributes` LF rule
    covers them.
- Anthropic end-to-end test (raw TCP, transport error):
  - One helper, `tokio::net::TcpListener` on `127.0.0.1:0`. It accepts one
    connection and reads the request until `\r\n\r\n`. It parses
    `content-length` and reads that many body bytes. Then it writes
    `HTTP/1.1 200 OK`, `content-type: text/event-stream`,
    `transfer-encoding: chunked`, and one chunk with the payload. Then it calls
    `shutdown()` (FIN) and drops the socket, with no final `0\r\n\r\n` chunk.
    Reading the full request first avoids an RST, which on Windows can drop
    unread response bytes.
  - Case 1: the payload is a full text turn through `message_stop`. The stream
    must end with `Finish` and have no `Err`.
  - Case 2 (the control case): the payload stops before `message_stop`. The
    stream must end with `Err(ModelError::Transport(_))`. This proves that the
    server really makes a transport error.
  - Wrap each case in `tokio::time::timeout`, so a framing mistake cannot hang
    CI.
- Bedrock unit tests (`stream.rs`):
  - The gate before any terminal event gives `Some`, and then
    `finish_emitted` is `false` and `finish()` is empty.
  - After `Finish`, it gives `None`.
  - After the refused-tool-call `Err`, it gives `None`.
  - After the both-tools `Err`, it gives `None`.
  - Refused-tool `Err`, then `Metadata` (gives `Usage`), then the gate gives
    `None`. `finish_emitted` stays `false`, and `finish()` is empty.
  - Extend `every_short_sequence_keeps_the_contract`: also end each sequence
    with `gate_stream_error(..)` and check the contract on the result. Update
    the hard-coded total of that test.
- No end-to-end test for Bedrock. The loop arm has no logic other than the
  method call.

### Docs

- Update the doc comments of the touched loop arms, and of `finish()` where
  they name the transport-error path.
- No mdBook and no README change: the public API does not change. The
  behaviour change is that a stream no longer gives an `Err` after its
  terminal event, which the contract already promised.
- Each crate gets a patch bump through release-plz. No hand bump.

## Left to the builder

- The exact debug log message text.
- The names of the new tests and fixtures.
