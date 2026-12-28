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
  (median 0.0023 s). So this cut is rare.

**Limits of the evidence.** Captures cannot prove "always". The probe did not
measure Vertex AI, a safety stop, or `CONTINUATION`. The rule applies to Vertex
because both transports use one driver and one chunk format. That is an
assumption, not a measurement.

## The rule

Each of the three translators keeps one state: "the turn is complete if the
body is cut now". It starts as false.

| Data chunk | Effect |
| --- | --- |
| Has a stop reason and usage | true |
| Has a stop reason and no usage | false, until a chunk with usage comes |
| Has usage, no content, after a stop reason | true |
| Has content and no stop reason, after a stop reason | false, until a new stop reason comes |
| Cannot be parsed and is skipped (LiteLLM, Gemini), after a stop reason | the same as content |
| Anything else (for example an annotation-only chunk) | no change |

"Content" is non-empty text, non-empty reasoning, a tool-call delta, or a Gemini
`functionCall`. Content on the chunk that has the stop reason is a part of the
complete turn. `CONTINUATION` (Gemini) never gives true, because the vendor says
that the generation is not complete.

On a **transport error** of the response body:

- State true: do what the driver does at a clean end of the stream. Flush
  `translator.finish()`, with the cancel check before each item, and give no
  `Err`. Log one WARN line that says that the body was cut after a complete
  turn. The line has no response content, no URL and no error text.
- State false: `Err(Transport)` and no `Finish`, as today.

These cases do not change:

- An error that the server sends in the stream gives `Err`, also after a stop
  reason and usage.
- An SSE or UTF-8 decoding error gives `Err`. Bytes arrived after the last
  chunk, so the last chunk was not the end.
- A clean end of the body, `[DONE]`, and cancellation.
- A Chat chunk that cannot be parsed gives `Err`, as today.

A client-side read timeout is a transport error, so the rule applies to it.

## Goals and non-goals

- Goal: the rule above in the Gemini, OpenAI Chat and LiteLLM drivers.
- Non-goal: Anthropic, Bedrock and OpenAI Responses. They have an in-band
  terminal event. SMA-891 keeps `Err` for a cut before that event, on purpose.
- Non-goal: a change to `paigasus-helikon-core`. The contract forbids `Finish`
  after a mid-stream error. A cut after a complete turn is not mid-stream, and
  the stream gives no `Err`. A doc edit in core would release every crate.
- Anti-goal: a cut response must not look complete.

## Accepted risks

- **Azure asynchronous content filter** (Chat backend through a proxy). Filter
  annotations can come after the stop reason. A cut can hide a late filter
  result. Annotation chunks do not change the state, so this risk stays.
- **A server that sends usage on every chunk.** The stop chunk then has usage,
  so a cut before a final usage chunk completes the turn with the usage of the
  stop chunk. That value can be slightly old.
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
- There is no shared crate for the three translators. Each gets its own small
  copy, as for the other stream guards.

### Conformance suite (`tests/provider-stream-conformance`)

- **New scenario `ErrorBeforeEndSentinel`**, after `ErrorAfterTerminalEvent`:
  a complete turn through the last data chunk, then the body is cut before the
  end sentinel. `openai/chat` and `litellm` serve the `CleanStop` chunks
  without `[DONE]`, with `Ending::Abort`, and expect one `Finish(Stop)` and no
  `Err`. It uses the in-band floors of `ErrorAfterTerminalEvent`.
- The other four subjects decline it in `DECLINED`: "the wire has no end
  sentinel after the last data chunk".
- **`ErrorAfterTerminalEvent`:** Gemini now declares `Some(Stop)`. Its terminal
  event is the chunk with `finishReason` and usage. The script does not change.
- **`END_OF_BODY_TERMINATION` becomes empty.** The table and its checks stay, so
  that a future subject still needs a reviewed row.
- **`ErrorAfterStopReason`:** its Gemini script has usage on the stop chunk, so
  the result is now `Finish`. Gemini declines it: "stop reason and usage are on
  the same chunk, which completes the turn". Chat and LiteLLM still serve it
  and still give `Err`.
- The `[DONE]` scripts of Chat and LiteLLM stay in `ErrorAfterTerminalEvent`.
  They guard against a loop that reads past `[DONE]` (SMA-895, Gate 1).
- Update the module docs that describe Gemini as end-of-body termination, and
  the guard tests that compare the scripts.

### Release

Commit type `fix(providers)`. No public API changes. The mdBook and the crate
READMEs do not describe this behavior, so they do not change.

## Tests

In each of the three crates, a local server sends the bytes and then cuts the
body without a clean end:

- stop reason and usage, then a cut: `Usage`, `Finish`, no `Err`;
- the same for a tool-call turn: the call is complete and the reason is
  `ToolCalls`;
- stop reason with no usage, then a cut: `Err`, no `Finish`;
- content only, then a cut: `Err`, no `Finish`;
- content after the stop reason, then usage, then a cut: `Err`, no `Finish`;
- stop reason and usage, then an in-band error: `Err`, no `Finish`;
- stop reason and usage, then invalid UTF-8: `Err`, no `Finish`;
- cancel after the last chunk, then a cut: no item.

For one crate only:

- Gemini: `CONTINUATION` with usage, then a cut: `Err`.
- Gemini and LiteLLM: a skipped chunk after the stop reason and usage, then a
  cut: `Err`.
- Chat and LiteLLM: a second chunk that repeats the stop reason with usage (the
  OpenRouter form), then a cut: `Finish`.

Mutation checks, recorded in the PR body: with the rule removed, the new
scenario fails for Chat and LiteLLM, and `ErrorAfterTerminalEvent` fails for
Gemini. With the rule changed to "stop reason only", `ErrorAfterStopReason`
fails for Chat and LiteLLM.

## Left to the builder

- The names of the state, the methods and the tests.
- How `SseStream` carries the error kind.
