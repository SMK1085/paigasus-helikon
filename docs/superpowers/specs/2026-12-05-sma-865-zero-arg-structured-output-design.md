# SMA-865: a zero-argument structured-output call gives `{}`, not empty text

Linear: [SMA-865](https://linear.app/smaschek/issue/SMA-865)

## Intent

The Anthropic and Bedrock providers make structured output with a
synthesized tool. The Anthropic name is `__paigasus_structured_output__`
(`providers-anthropic/src/translate/response_format.rs`,
`SYNTHESIZED_TOOL_NAME`). The Bedrock name is `paigasus_structured_output`
(`providers-bedrock/src/translate/tools.rs`, `SYNTHESIZED_TOOL_NAME`); the
Bedrock `LEGACY_SYNTHESIZED_TOOL_NAME` is only reserved and is not matched in
the stream. Use the constants, not literal names.

The input deltas of that tool go out as `ModelEvent::TokenDelta`. The SMA-860
captures show that a tool call with input `{}` streams one `""` input delta,
on Anthropic and on Bedrock. So for a structured-output call with input `{}`,
the final text is empty. Core validation fails, core sends one repair turn,
and the run then fails with `AgentError::InvalidStructuredOutput`. This
happens even when the schema accepts `{}`.

A schema that accepts `{}` is realistic. A struct with only `Option` fields
gets a schema with no `required` list. `ResponseFormat::JsonObject` accepts
any object.

The problem is derived from the zero-argument tool-call captures. No capture
of the synthesized path shows it.

## Goals

- When the model calls the synthesized tool with an empty input, the turn
  ends normally, and no other text came in the turn, the structured-output
  text is `{}`.
- The rule applies on Anthropic, on the Bedrock direct path, and on the
  Bedrock held path (the Nova 1 argument-name restore, SMA-881).
- Tests pin the rule for each of those three paths, at the provider-event
  level and end to end through core.

## Non-goals

- No change to core. Core keeps its current rule: blank *tool-call*
  arguments become `{}` (`crates/paigasus-helikon-core/src/model.rs`).
  Blank structured-output text stays a failure in core.
- No change to OpenAI, Gemini or other providers. Their native structured
  output does not use a synthesized tool.
- **Not verified, out of scope:** LiteLLM sends `response_format` to the
  proxy, and the proxy can make its own tool when it routes to Anthropic or
  Bedrock. Whether the proxy then returns empty text for `{}` is not known.
- No new capture. The issue says the problem is derived, and the existing
  zero-argument captures are the evidence.

## Anti-goals

- A truncated or failed structured-output turn must not become a valid `{}`.
  Empty text on a stream that was cut, on `max_tokens`, on a content filter,
  on a stop sequence, or on an error must stay a failure.
- A real empty response from a provider must not be hidden.
- The fix must never add `{}` after real text. A turn that parses today must
  parse in the same way after the change.

## Approaches

1. **Provider rule (chosen).** Each provider emits `TokenDelta { "{}" }` when
   a synthesized block closed and the turn sent no other text. The rule
   applies only where an empty tool input means `{}` by protocol. It has the
   same placement as the SMA-863 rule for zero-delta tool calls.
2. **Core rule.** Core treats blank structured-output text as `{}` in
   `loop_state.rs` and in `collect_typed` in `runner.rs`. This is one place
   for all providers. It was rejected: on providers with native structured
   output an empty response is a real fault, and with a permissive schema
   this rule changes the fault into a silent success.
3. **Both.** Rejected. It has the cost of approach 2 and adds nothing that
   approach 1 does not give for Anthropic and Bedrock.

Sven picked approach 1 on 2026-12-05.

## Design

### Definitions

- **Blank text:** text `s` for which `s.trim().is_empty()` is true. Core uses
  the same rule for tool arguments and for validation.
- **Text sent:** a translator fact that becomes `true` when any `TokenDelta`
  with non-blank text goes out in this stream. It is set at **every** site
  that emits a `TokenDelta`, from any block: text blocks, synthesized deltas
  before or after a block stop, and the synthesized return of `flush_held`.
- **Synthesized block closed:** a translator fact that becomes `true` when a
  block stop arrives for the index of a synthesized block. It becomes `false` again when a new synthesized block starts. So a restarted synthesized block with no block stop gives no `{}`.

### Condition

A provider emits `ModelEvent::TokenDelta { text: "{}" }` once, directly before
the terminal `Finish`, only when all of these are true:

1. **Synthesized block closed** is `true`.
2. **Text sent** is `false`.
3. The terminal event is `Finish { reason: Stop }`.
4. The raw stop reason is a normal end of the turn: `tool_use` or `end_turn`
   on Anthropic, `StopReason::ToolUse` or `StopReason::EndTurn` on Bedrock.
   A `stop_sequence` also maps to `Stop`, but it can cut a block, so it gives
   no `{}`.
5. No real tool fired in the turn. This applies to both providers. The
   text would follow a real tool call, so it would be wrong.

The decision is made only in the terminal function: `terminal_events` on
Anthropic, `finish_events` on Bedrock. It is never made at the block stop,
and blankness is never inferred from the return value of `flush_held`.

Why condition 2 looks at the whole turn: on the Bedrock native path the
request declares the anchor tool with no tool choice, next to `outputConfig`.
So JSON text and a blank anchor call can come in one turn. A check on the
synthesized block alone would give `{"a":1}{}`, which fails to parse. Two
synthesized calls in one turn are covered by the same check.

Why condition 3 and 4 (my call, confirmed by the spec challenge): on both
providers the stop reason arrives after the block stop. Core does not stop a
text-only structured turn on `Length` or `ContentFilter` (the Finalizing arm
in `loop_state.rs` rejects only `MalformedOutput`). So this guard is the only
protection against the first anti-goal.

**Decision: a synthesized block with no block stop gives no `{}`**, even when
the turn ends with `tool_use`. This is stricter than the real-tool safety net
(which names a block with no stop under `ToolCalls`) and than the held path
(which sends the held text of a block with no stop). A missing block stop is
a protocol fault, and an empty structured output is the less safe guess.

**Decision: a start input rule on Anthropic only.** On Anthropic, the
synthesized block can carry a non-empty object in `input` at
`content_block_start`. If it does, and no non-blank delta came, the text is
that start input. Otherwise the text is `{}`. Bedrock ConverseStream block
starts carry no input. So Bedrock always gives `{}`.

### Anthropic (`crates/paigasus-helikon-providers-anthropic/src/stream.rs`)

- Keep both facts in `MessageTranslator`, not in `BlockState`. `stop_block`
  removes the block state, so a flag in `BlockState` is lost at the stop.
- Set **text sent** in the `TextDelta` arm and in the `is_synth` branch of the
  `InputJsonDelta` arm.
- Set **synthesized block closed** in `stop_block` (or before it) when the
  index is the synthesized index. Note that `stop_block` returns early after
  the terminal event; a stop after the terminal event is not relevant.
- In `terminal_events`, push the `{}` delta before the result when the
  condition is true. `terminal_events` is the only caller of
  `finish_or_error`, and it runs from `message_stop` and from `finish()`.

### Bedrock (`crates/paigasus-helikon-providers-bedrock/src/stream.rs`)

- Keep both facts in the translator.
- Set **text sent** in the `ContentBlockDelta::Text` arm, in the `is_synth`
  branch of the `ContentBlockDelta::ToolUse` arm, and in `flush_held` where it
  returns a synthesized `TokenDelta`.
- Set **synthesized block closed** in the `ContentBlockStop` arm when the
  index is `synthesized_block_index`. A repeated block stop changes nothing,
  because the decision uses **text sent**, not the flush result.
- In `finish_events`, push the `{}` delta before the result when the
  condition is true. `finish_events` makes every `Finish`. It has three
  callers: `MessageStop` after `Metadata`, `Metadata`, and `finish()`.
- The native path (`outputConfig`) sends text blocks. A synthesized block on
  the native path (the model called the anchor) gets the same rule, and
  condition 2 protects the text that `outputConfig` already sent.

### Logging

Each provider writes one `tracing::debug!` line when it emits the `{}`
delta, under its existing target (`paigasus::anthropic::stream`,
`paigasus::bedrock::stream`).

### Doc comments to update

These comments describe the old event sequence. Update them in the same PR:

- Anthropic `stream.rs`: the `MessageTranslator` doc (about lines 57-62).
- Bedrock `stream.rs`: the module ordering doc (lines 3-32), the translator
  doc on synthesis (about lines 104-112), the `flush_held` doc (about lines
  713-720), and the `finish_events` doc (about lines 797-807).

## Tests

### Existing tests that change on purpose

- Anthropic `synthesized_tool_without_delta_emits_no_tool_call_delta` asserts
  that no `TokenDelta` comes. Invert it: it must now assert one
  `TokenDelta { "{}" }` directly before `Finish { Stop }`, and still no
  `ToolCallDelta`. This is not a regression.
- Its Bedrock twin (about line 2615) must also assert the `{}`.
- The Bedrock property test `every_short_sequence_keeps_the_contract` gets
  `content_block_stop(0)` for the synthesized block in its alphabet, and its
  count assertion changes to match.

### New unit tests

Each test asserts that exactly one `{}` comes directly before `Finish`, or
that no `{}` comes.

Anthropic:

- One `""` synthesized delta, block stop, `tool_use`, `message_stop`: one `{}`.
  Use the shape of
  `tests/provider-stream-conformance/fixtures/anthropic/zero_arg_tool_call.raw`.
- Same, with `end_turn`: one `{}`.
- Same, with `max_tokens`: no `{}`, `Finish { Length }`.
- Same, with `stop_sequence`: no `{}`, `Finish { Stop }`.
- Synthesized block with real input: no extra delta.
- Synthesized block with no block stop, then `tool_use`: no `{}`.
- EOF after `message_delta("tool_use")` with no `message_stop` (`finish()`):
  one `{}`, then `Finish { Stop }`.
- A text block with non-blank text, then a blank synthesized block, then
  `end_turn`: no `{}`.

Bedrock:

- Direct path, one `""` delta (the shape of
  `fixtures/bedrock/zero_arg_tool_call.raw`), block stop, `ToolUse`: one `{}`.
- Direct path, no delta: one `{}`.
- Held path (an argument-name map for the synthesized tool), one `""` delta:
  one `{}`.
- Held path, one non-blank delta, then two block stops: no `{}`.
- A non-blank synthesized delta after the block stop: no `{}`.
- `MaxTokens`: no `{}`.
- `GuardrailIntervened`: no `{}`.
- `StopSequence`: no `{}`.
- `MessageStop(ToolUse)`, then `finish()` with no `Metadata`: one `{}`.
- `Metadata` before `MessageStop`: one `{}`.
- Stream with no `MessageStop` (`finish()` with no stop reason): no `{}`.
- Native path: a text block with JSON, then a blank anchor call, then
  `EndTurn`: no `{}`.

### End-to-end tests (required)

The bug is visible only in core, so these tests are required:

- Anthropic: extend `crates/paigasus-helikon-providers-anthropic/tests/structured_output.rs`
  (it runs `AnthropicModel::invoke` against wiremock with a synthesized SSE
  body). Send a blank synthesized body. Feed the events into core and check
  that a struct with only `Option` fields parses, for example through
  `ModelTurnAccumulator` and `OutputType::from_schema`, or through `LlmAgent`
  and `collect_typed`.
- Bedrock: the same through `run_args_replay` with `structured: true` in
  `tests/provider-stream-conformance/tests/conformance.rs`, or a provider
  test harness of the same kind.

The builder picks the cheapest core entry point that proves the parse.

## Docs and release

- The change is a bug fix inside two provider crates, with no public API
  change. The builder checks `docs/book/src` for a page on structured output
  on Anthropic or Bedrock and updates it only if it states the old behaviour.
  The crate READMEs need no change (no public surface changes).
- Each touched provider crate gets a patch bump from release-plz. No hand
  bump.

## Left to the builder

- The names of the two new translator fields.
- The core entry point for the end-to-end tests.
