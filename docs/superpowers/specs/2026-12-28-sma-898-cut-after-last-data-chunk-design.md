# SMA-898: a cut after the last data chunk completes the turn

Linear: [SMA-898](https://linear.app/smaschek/issue/SMA-898). Related designs in
this folder: SMA-531 (`2026-08-16-sma-531-…`), SMA-891 (`2026-12-05-sma-891-…`)
and SMA-895 (`2026-12-05-sma-895-…`, section "Observation").

## Intent

Gemini, OpenAI Chat and LiteLLM give `Finish` only at the end of the stream. If
the connection drops after the last data chunk, but before the end of the body
or `[DONE]`, the stream gives `Err` and no `Finish`. The agent loop then ends a
complete turn as `RunFailed`. The turn must complete instead. A cut that loses
content must still give `Err`.

## Decision for each provider

The stop reason alone is not a safe signal. The signal is a stop reason, plus
usage on the same chunk or on a later chunk, with no content after the stop
reason.

| Provider | Decision | Evidence from captured wire traffic | Other evidence |
| --- | --- | --- | --- |
| OpenAI Chat | Complete the turn after stop reason and usage | `tests/provider-stream-conformance/fixtures/openai_chat/zero_arg_tool_call.raw` (`api.openai.com`): stop reason, usage chunk, `[DONE]`. One capture, a tool-call turn. | The OpenAI SDK docs say that one additional chunk with the usage comes before `[DONE]`, and that an interrupted stream can lose it. |
| LiteLLM | The same rule | `fixtures/litellm/zero_arg_tool_call.raw` and `reasoning_parallel_tools.raw` (LiteLLM 1.98.0): stop reason, usage chunk, `[DONE]` | LiteLLM issue 56865 reports tool-call deltas after `finish_reason: "stop"`. So the stop reason alone is not enough. |
| Gemini | The same rule, except for `CONTINUATION` | The probe below: 81 of 81 turns. Also the three earlier captures. | No vendor guarantee found. No public trace found with content after `finishReason`. |

### The Gemini probe (2026-12-28)

Script: `docs/superpowers/probes/2026-12-28-sma-898-gemini-last-chunk-probe.py`.
Results: `2026-12-28-sma-898-gemini-last-chunk-summary.jsonl`, next to it. Sven
ran it against the Developer API.

- Models: `gemini-3.8-flash`, `gemini-3.6-flash`, `gemini-3.1-pro-preview`.
- Cases, three runs each: short text, long text, `MAX_TOKENS`, thoughts, JSON
  schema, Google Search, code execution, one tool call, text with tools.
- All 81 turns gave HTTP 200. In all 81, `finishReason` was on the last chunk,
  the same chunk had `usageMetadata`, and nothing followed it. The grounding
  data was on that chunk too.
- The body ended at most 0.0094 s after the script first saw `finishReason`
  (median 0.0023 s). If the last chunk and the end arrive in one read, the real
  gap can be longer. Chat and LiteLLM were not measured.

**Limits of the evidence.** Captures cannot prove "always". The probe did not
measure Vertex AI, a safety stop, or `CONTINUATION`. The rule applies to Vertex
because both transports use one driver and one chunk format. That is an
assumption, not a measurement.

## The rule

Each of the three translators keeps one state with four values. It starts at
`Open`.

- `Open`: no stop reason yet.
- `StopSeen`: a stop reason came, but no usage with it or after it.
- `Complete`: the turn is complete if the body is cut now.
- `Spoiled`: data came that contradicts a complete turn. It never changes again.

For each data chunk, the first row that matches applies:

| # | Data chunk | New state |
| --- | --- | --- |
| 1 | Skipped because it cannot be parsed (LiteLLM, Gemini), in every state; or has a stop reason that is not usable (LiteLLM, Gemini), in state `StopSeen` or `Complete` | `Spoiled` |
| 2 | Has a non-null `error` value that the driver ignores (Chat: a value that is not an object) | `Spoiled` |
| 3 | Has the Gemini stop reason `CONTINUATION` | `Spoiled` |
| 4 | Has content, in state `StopSeen` or `Complete` (also if the chunk repeats a stop reason) | `Spoiled` |
| 5 | Has a usable stop reason and usable usage | `Complete` |
| 6 | Has a usable stop reason, no usable usage, in state `Open` | `StopSeen` |
| 7 | Has usable usage, in state `StopSeen` | `Complete` |
| 8 | Anything else | no change |

- **Content** is non-empty text, non-empty reasoning, a tool-call delta, a
  `functionCall`, a Gemini part with neither `text` nor `functionCall`, or a
  non-empty Chat `refusal`. Content on the first chunk with a stop reason is a
  part of the complete turn.
- **A usable stop reason** is not blank and not `FINISH_REASON_UNSPECIFIED`.
  A later reason that is not usable replaces the buffered one, so a cut after it
  stays an error. (Added after Gate 1, from the local review.)
- **A skipped chunk** can hold content that the turn lost. Thus a cut stays an
  error, also if the skip came before the stop reason. A clean end does not
  change. (Extended to state `Open` after Gate 1, from the local review.)
- **Usable usage** has at least one token count that is not zero.
- Usage before the stop reason does not count.
- The state changes only the result of a cut. The buffered stop reason and the
  result of a clean end do not change.

On a **transport error** of the response body:

- `Complete`: do what the driver does at a clean end of the stream. Flush
  `translator.finish()`, with the cancel check before each item, and give no
  `Err`. Log one WARN line: "response body cut after a complete turn". Its
  target is `paigasus::gemini::sse`, `paigasus::openai::chat` or
  `paigasus::litellm::sse`. It has a fixed kind label (`timeout`, `decode`,
  `body` or `other`). It has no response content, no URL and no error text.
- Any other state: `Err(Transport)` and no `Finish`, as today.

These cases do not change:

- An error object that the server sends in the stream gives `Err`, also after a
  stop reason and usage.
- An `EventStreamError` that is not `Transport` gives `Err`.
  `eventsource-stream` reports invalid UTF-8 only at a clean end of the body.
- A clean end of the body, `[DONE]`, and cancellation.
- A Chat chunk that cannot be parsed gives `Err`, as today.

A client-side read timeout is a transport error, so the rule applies to it.

## Goals and non-goals

- Goal: the rule above in the Gemini, OpenAI Chat and LiteLLM drivers.
- Non-goal: Anthropic, Bedrock and OpenAI Responses. The ticket covers three
  providers only, and SMA-891 keeps `Err` for a cut before the terminal event on
  purpose. This is a scope decision. Anthropic's `message_delta` also has the
  stop reason and usage, so the same rule could apply there. That needs its own
  ticket and its own evidence.
- For the three providers in scope, this change replaces the SMA-531 rule that
  an error always wins over a buffered stop reason.
- Non-goal: a code change to `paigasus-helikon-core`. The contract forbids
  `Finish` after a mid-stream error. A cut after a complete turn is not
  mid-stream, and the stream gives no `Err`. The `Model::invoke` docs say this.
  (Sven added the doc edit after the review. It releases core and its
  dependents.)
- Anti-goal: a cut response must not look complete.

## Accepted risks

- **Azure asynchronous content filter** (Chat backend through a proxy). Filter
  annotations can come after the stop reason. A cut can hide a late filter
  result. Annotation chunks do not change the state, so this risk stays.
- **A server that sends a stop reason and usage on every chunk.** A cut directly
  after the first such chunk gives a wrong `Finish`. The next content chunk sets
  `Spoiled`, so only that one position is affected. No capture shows such a
  server. The probe excludes it for the three Gemini models.
- **A server that sends usage on every chunk and content after the stop
  reason.** A cut between the two loses that content without an `Err`. LiteLLM
  issue 56865 reports the late content, but not usage on every chunk.
- **Bytes of an unfinished SSE event.** If the cut falls inside a late event,
  `eventsource-stream` gives only a transport error, so the driver does not see
  the part that arrived. In state `Complete` the result is `Finish`. This is
  also what makes a cut inside `data: [DONE]` complete the turn. A test pins it.
  To find these bytes, each driver needs its own reader in front of the SSE
  parser. That cost is too high for this case.
- **Vertex AI and Gemini safety stops** were not measured.
- **A server that sends no usage.** The turn never becomes complete on a cut.
  The result is `Err`, as today.

## Approaches

1. Chat and LiteLLM only; Gemini keeps `Err`. Smallest risk, but a complete
   Gemini turn can still fail.
2. **All three providers, after a Gemini probe. Chosen by Sven on 2026-12-28.**
   The probe found no counter-example.
3. No driver change; record the decision only.

## Design

### Drivers

- `providers-gemini/src/stream.rs`, `providers-litellm/src/stream.rs` and
  `providers-openai/src/backend/chat.rs`: the translator holds the state, sets
  it in `consume`, and has a method that reads it. LiteLLM and Gemini also get a
  method for a skipped chunk.
- `model.rs` (Gemini, LiteLLM): in the `Some(Err(e))` arm, only
  `EventStreamError::Transport` can complete the turn.
- `providers-openai/src/backend/transport.rs`: `SseStream` maps both error kinds
  to `ModelError::Transport` today, so the Chat loop cannot tell them apart.
  The stream must carry the difference. The Responses backend uses the same
  stream and must keep its behavior.
- Correct the comments that become false: `end_of_stream` in the Gemini
  `model.rs`, the module docs and the `finish` docs in the LiteLLM `stream.rs`,
  and the "single end-of-stream site" comment in `chat.rs`.
- The error values and the log lines of the Responses backend stay identical.
- There is no shared crate for the three translators. Each gets its own small
  copy, as for the other stream guards.

### Conformance suite (`tests/provider-stream-conformance`)

- **New scenario `ErrorBeforeEndSentinel`**, after `ErrorAfterTerminalEvent`:
  a complete turn through the last data chunk, then the body is cut before the
  end sentinel. `openai/chat` and `litellm` serve the `CleanStop` chunks
  without `[DONE]`, with `Ending::Abort`, and expect one `Finish(Stop)` and no
  `Err`. It uses the in-band floors of `ErrorAfterTerminalEvent`. For this
  scenario, `None` as the declared reason always fails. It never selects the
  end-of-body floors. A unit test pins that.
- Add the scenario to `Scenario::ALL`, `expects_stop_reason`, the token-delta
  floor, the "no `Err`" exclusion, the fakes and the fake subjects.
- The other four subjects decline it in `DECLINED`, each with its true reason:
  - `gemini`: "the wire has no end sentinel; the last data chunk is the terminal
    event";
  - `openai/responses`: "the terminal event is the last data event";
  - `anthropic`: "a cut before `message_stop` is `ErrorAfterStopReason`";
  - `bedrock`: "the wire has no end sentinel after `metadata`".
- **Guard tests.** A clean end and a cut now give the same events. So each of
  the two subjects gets a guard test for the new script: `Ending::Abort`, no
  gate, and the `CleanStop` chunks without the `[DONE]` frame. Add this to the
  "Adding a subject" doc. The Gemini guard test for `ErrorAfterTerminalEvent`
  now compares with `TruncatedAfterStopReason`.
- **`ErrorAfterTerminalEvent`:** Gemini now declares `Some(Stop)`. Its terminal
  event is the chunk with `finishReason` and usage. The script does not change.
- **`END_OF_BODY_TERMINATION` becomes empty.** The table and its checks stay, so
  that a future subject still needs a reviewed row.
- **`ErrorAfterStopReason`:** its Gemini script has usage on the stop chunk, so
  the result is now `Finish`. Gemini declines it: "stop reason and usage are on
  the same chunk, which completes the turn". Chat and LiteLLM still serve it
  and still give `Err`. For Gemini, only a crate test then covers a stop
  reason with no usage.
- The `[DONE]` scripts of Chat and LiteLLM stay in `ErrorAfterTerminalEvent`.
  They guard against a loop that reads past `[DONE]` (SMA-895, Gate 1).
- Update the module docs that describe Gemini as end-of-body termination, and
  the guard tests that compare the scripts.

### Release

Commit type `fix(providers)`. No public API changes, but callers see `Finish`
where they saw `Err`, so the PR has upgrade notes. They say that the Gemini rule
"an error after a `finishReason` fails the run" still holds for an error that the
server sends.

Add one sentence to `docs/book/src/concepts/model-providers.md`, after "or after
a mid-stream error": a transport error after a complete turn can be treated as
the end of the stream, and the stream then gives `Finish` and no `Err`. The
`Model::invoke` doc comment in core has the same rule.

## Tests

**Crate tests**, in each of the three crates. One helper serves the bytes and
closes the socket with no final chunk, as `serve_cut_body` in
`providers-openai/tests/responses_transport_error.rs` does. Every row uses it,
except where it says "clean end".

| Bytes, then a cut | Expected |
| --- | --- |
| Content only (control: it proves that the server makes a transport error) | `Err(Transport)`, no `Finish` |
| Stop reason and usage | `Usage`, one `Finish`, no `Err`, and the WARN line with no URL and no error text |
| Tool call with no arguments, stop reason and usage | the named call, `Finish(ToolCalls)` |
| Stop reason, no usage | `Err`, no `Finish` |
| Stop reason and usage, then an error object | `Err`, no `Finish` |
| Stop reason and usage, then a part of an event | `Finish` (the accepted risk) |
| Stop reason and usage, then invalid UTF-8, clean end | `Err`, no `Finish` |

Cancel test (Chat and LiteLLM): a tool call with no arguments, stop reason and
usage, then a cut. The flush gives a `ToolCallDelta` and a `Finish`. The test
cancels when it gets the flushed `ToolCallDelta`, and no item may follow. The
Gemini flush has one item, so this test cannot exist there.

**Translator unit tests** for the state, one for each table row, and these
sequences:

- stop and usage, content → `Spoiled`; then usage only → still `Spoiled`; then a
  new stop with usage → still `Spoiled`;
- the same with reasoning (LiteLLM), a refusal (Chat) and an unknown part
  (Gemini) as the content;
- usage, then a stop with no usage → `StopSeen`;
- stop, then the same stop with usage and no content (the OpenRouter form) →
  `Complete`;
- blank stop with usage → `Open`; stop with `"usage": {}` → `StopSeen`;
- Gemini: `CONTINUATION`, then usage only → `Spoiled`; `STOP` with usage, then
  `CONTINUATION` → `Spoiled`.

**Mutation checks**, recorded in the PR body:

- Remove the rule: `ErrorBeforeEndSentinel` fails for Chat and LiteLLM, and
  `ErrorAfterTerminalEvent` fails for Gemini.
- Change the rule to "stop reason only": `ErrorAfterStopReason` fails for Chat
  and LiteLLM, and the "stop reason, no usage" crate test fails for Gemini.
- Remove the cancel check on the new arm: the cancel test fails.

## Left to the builder

- The names of the state, the methods and the tests.
- How `SseStream` carries the error kind.
