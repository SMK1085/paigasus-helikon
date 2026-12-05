# SMA-879: does the Anthropic API end a tool call with `end_turn`?

Linear: [SMA-879](https://linear.app/smaschek/issue/SMA-879). Related: SMA-878
(`2026-11-29-sma-878-tool-call-under-stop-design.md`), SMA-848, SMA-870.

## 1. Intent

SMA-878 found that Bedrock devstral ends a forced tool call with `end_turn`.
The Anthropic stream (`crates/paigasus-helikon-providers-anthropic/src/stream.rs`)
has the same shape as the old Bedrock code. Two rules run only when the stop is
`tool_use`:

1. the safety net in `terminal_events` that names a tool block that sent no
   name (no input delta and no block stop) before `Finish(ToolCalls)`;
2. in structured-output synthesis, the error in `finish_or_error` when a real
   tool fired (`synthesizing_output && other_tool_fired`). The error text says
   "both", but the condition is true also when the synthesized tool did not
   fire.

`end_turn` maps to `Finish(Stop)`. The ticket asks for a probe. If the API
sends `end_turn` after a tool block, the stream must treat it like `tool_use`
on the non-synthesis path, as SMA-878 did for Bedrock. If it does not, a
comment in `stream.rs` records the result.

## 2. Evidence: the probe (2026-12-05)

Script: `docs/superpowers/probes/2026-12-05-sma-879-anthropic-end-turn-probe.sh`.
It sends raw HTTP, not requests built by `AnthropicModel`: streaming
`POST https://api.anthropic.com/v1/messages`, `anthropic-version: 2023-06-01`,
one tool per request, `max_tokens: 512`, one user turn ("What is the weather in
Berlin right now? Use the tool."). Three repeats per case. The tools:

- `get_weather`: `{city: string}`, required `city`. The `any` and `auto` cases
  use only this tool.
- `final_answer`: `{city: string, summary: string}`, both required. It stands
  in for the synthesized structured-output tool, with a different name and
  description.

| Model | forced `get_weather` | forced `final_answer` | `any` | `auto` |
|---|---|---|---|---|
| `claude-haiku-5-5` | `tool_use` 3/3 | `tool_use` 3/3 | `tool_use` 3/3 | `tool_use` 3/3 |
| `claude-sonnet-4-6` | `tool_use` 3/3 | `tool_use` 3/3 | `tool_use` 3/3 | `tool_use` 3/3 (one stream: text, then the tool block) |
| `claude-haiku-4-5` | `tool_use` 3/3 | `tool_use` 3/3 | `tool_use` 3/3 | `tool_use` 3/3 |
| `claude-sonnet-5-5` | HTTP 400 | HTTP 400 | HTTP 400 | `tool_use` 3/3 |
| `claude-opus-5-5` | HTTP 400 | HTTP 400 | HTTP 400 | `tool_use` 3/3 |

Result: every stream with a tool block ended with `tool_use`, 42 of 42. No
stream ended with `end_turn` after a tool block. In all 42 streams, the first
`input_json_delta` of the tool block was empty (`""`). That delta names the
call (`stream.rs`, the `InputJsonDelta` arm), so rule 1's case (no input delta)
did not occur.

The HTTP 400 is `invalid_request_error`: `tool_choice: type "tool" and "any"
are not supported for this model.` That is SMA-848, a separate bug. The
evidence is on SMA-848. On those two models `auto` is the only tool choice that
the API accepts, and the probe covered it.

Committed captures add more evidence. Each one ends a tool block with
`tool_use`:

- `crates/paigasus-helikon-providers-anthropic/tests/fixtures/thinking_text_tool_use.txt`
  (thinking enabled);
- `empty_thinking_tool_use.txt` (`claude-sonnet-5-5`);
- `redacted_thinking_tool_use.txt`;
- `tests/provider-stream-conformance/fixtures/anthropic/zero_arg_tool_call.raw`
  (`claude-haiku-5-5`, forced `tool_choice`).

**Limits.** The result is valid only for the first-party API and the Claude
models above. The probe did not cover:

- proxies and other endpoints that use the Messages format through
  `AnthropicModelBuilder::base_url` and `bearer`. Such an endpoint can serve a
  non-Claude model, and SMA-878 found this shape on a non-Claude model;
- requests built by `AnthropicModel`: the reserved synthesized tool name and
  description, cache markers, `output_config.effort`;
- a `tool_use` / `tool_result` history, or a request that ends with an
  assistant message;
- native typed tools (`memory_20250818`, `bash_20250124`);
- parallel tool calls.

Three runs per cell find only a systematic behaviour. For a random per-stream
rate, 0 of 42 gives a 95% upper bound of about 7%.

## 3. Approaches

- **A. A comment only (chosen).** The ticket's "does not" branch. The code
  keeps its behaviour.
- **B. Copy the SMA-878 Bedrock rule anyway, as a defence.** Rejected: no
  capture shows the shape on the first-party API, and the ticket states the
  branch for this result. The cost of not doing it is small. If the shape does
  appear, the core still runs a named tool call under `Stop` (SMA-878 §5). A
  call is named when it got an input delta or a block stop. On the
  non-synthesis path, only an unclosed block with no input delta loses its
  call, and no captured Anthropic stream has that shape.
- **C. A test that pins `end_turn` after a tool block → `Finish(Stop)`.**
  Rejected: the AC asks only for a comment. (A later normalization would change
  such a test on purpose, as SMA-878 did; that is not the reason.)

Proxies are out of scope: this ticket and its AC are about the Anthropic API.
The comment states that proxies were not probed (decided at Gate 1, §8).

## 4. Change

One comment in `stream.rs`, at the `"end_turn" | "stop_sequence"` arm of
`finish_or_error`. It records:

- that `end_turn` after a tool block is not normalized to `ToolCalls` here,
  unlike Bedrock (SMA-878);
- the probe: the date, the first-party API, the models, the tool choices,
  42 of 42 `tool_use`, and the script path; and that proxies and compatible
  endpoints were not probed;
- what happens if the shape appears:
  - non-synthesis: a named tool call still runs, because the core decides by
    the items (SMA-878 §5). The safety net does not run, so an unclosed block
    with no input delta is dropped with no message;
  - synthesis driven by `LlmAgent`: the request declares no real tools, so no
    real tool block can occur;
  - synthesis with a caller-set `response_format` and real tools: under
    `tool_use` a real tool call gives the error; under `end_turn` the call goes
    to the core as a `ToolCallDelta` with `Finish(Stop)`, and the
    `CallingModel` turn runs it;
- that `stop_sequence` stays `Stop` on purpose, because a stop sequence can cut
  a tool input (as in SMA-878);
- when to probe again: a new model family, the fix for SMA-848, or support
  for a proxy. A capture of the shape is the trigger to copy the SMA-878 rule.

No code change, no test change. The comment names tickets and the probe
script, not the spec path.

## 5. Non-goals

- SMA-848 (forced `tool_choice` rejected by Sonnet 5.5 and Opus 5.5).
- No change to the Bedrock, core or other provider code.
- No mdBook or README edit: the change is an internal comment with no public
  behaviour change. This is a conscious call.

## 6. Release

- Commits: `docs(spec)`, `docs(plan)` and `docs(providers-anthropic)`. The probe
  script goes in with the spec commit.
- PR title: `docs(providers-anthropic): SMA-879 record that every probed
  anthropic tool call ended with tool_use`.
- The comment is in a packaged source file. So release-plz gives
  `paigasus-helikon-providers-anthropic` a patch bump, with cascade patch bumps
  of the facade, `paigasus-helikon-cli` and `paigasus-helikon-runtime-agentcore`.
  No hand bump. No breaking change.

## 7. Left to the builder

- The exact wording of the comment, inside §4.

## 8. Decided at Gate 1

- Proxies are out of scope. The comment states that proxies and compatible
  endpoints were not probed. No `tracing::debug!` is added (Sven, 2026-12-05).
