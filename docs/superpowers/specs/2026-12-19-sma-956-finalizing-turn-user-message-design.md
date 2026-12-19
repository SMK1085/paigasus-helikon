# SMA-956: the finalizing turn ends with a user message

- Issue: SMA-956
- Related: SMA-847 (anchor with `tool_choice: none`), SMA-839 (native structured output), SMA-819 and SMA-824 (earlier prefill probes), SMA-909 (handoffs and the first turn)
- Approach approved by Sven on 2026-12-19: fix in core

## 1. Problem

An agent with an output type makes one more model call, the finalizing turn,
after the model answers in text. Core appends the answer of the model to the
conversation before the transition. The finalizing request then ends with an
assistant message. Newer Claude models reject that as a prefill, and the run
fails. Devstral 2 on Bedrock rejects it too.

The Gemini provider already has a workaround. Its translator adds a user turn
"Continue." when the last turn is a model turn. So Gemini does not fail.

## 2. Reproduction (2026-12-19, code of `main` at 6155c30b)

A full `LlmAgent` run with one tool and an output type. "Tool round" means that
the model called the tool first.

| Provider | Model | Tool round | No tool round |
|---|---|---|---|
| Bedrock, `eu-central-1` | Sonnet 5.5 | 2 of 2 failed | 2 of 2 failed |
| Bedrock, `eu-central-1` | Opus 5.5 | 2 of 2 failed | 2 of 2 failed |
| Bedrock, `eu-central-1` | Haiku 4.5 | 2 of 2 passed | 2 of 2 passed |
| Bedrock, `eu-central-1` | Devstral 2 | 5 of 5 failed | 5 of 5 failed |
| Bedrock, `eu-central-1` | Nova Lite | 20 of 20 passed | 19 of 20 passed |
| Anthropic API | Sonnet 4.6, Sonnet 5.5, Opus 5.5 | 1 of 1 failed, each | 1 of 1 failed, each |
| Anthropic API | Haiku 4.5 | 1 of 1 passed | 1 of 1 passed |

Each Claude failure has the same text: "This model does not support assistant
message prefill. The conversation must end with a user message." Devstral 2
says: "Cannot set `add_generation_prompt` to True when the last message is from
the assistant." So the problem is not limited to Bedrock or to Claude.

Nova Lite accepts the old request. One of its runs in this table, and one in an
earlier run of 2, needed a repair turn: the finalizing turn gave `{}`. The live
test counts a repair as a failure.

Pixtral Large cannot run this agent. Bedrock refuses tools in streaming mode
for it.

## 3. Goals and limits

Goals:

- On the finalizing turn after a text answer, the last conversation turn is a
  user message, for all providers and for the local and Temporal drivers. An
  `OnTurnStart` hook can still add a `System` item after it. Claude and Gemini
  move that item to the system field.
- The answer of the model stays in the context of the finalizing turn.

Out of scope:

- A request that a caller builds with an assistant message at the end. The
  providers still send it as it is (`caller_prefill_is_sent`).
- An agent run whose input ends with an assistant message. This concerns every
  first model call, not only a finalizing turn. The `Start` to `Finalizing` arm
  does not change.
- `Runner::resume` after a finalizing call that failed. The answer is in the
  session, but the finalizing message is not. So the first request of the
  resumed run ends with an assistant message, and the affected models reject
  it. This is the same on `main`. It also applies to sessions that already
  failed because of this issue. The workaround is a run with a new user
  message. The upgrade notes say this. A follow-up issue records it, if Sven
  agrees.

## 4. Approaches

- **A. Append a user message in core (chosen).** One change fixes all providers
  and both drivers. The repair turn already uses the same pattern. Cost: the
  finalizing request changes for each model and has a few more input tokens.
- **B. Append the message in each provider.** Rejected. Each provider needs a
  list of the models that reject a prefill. A provider cannot tell a finalizing
  turn from a prefill that the caller wants. Gemini has a simple form of this
  approach, because it rejects each trailing model turn.
- **C. Remove the answer of the model from the finalizing request.** Rejected.
  The model loses its own answer and can give a different result.

## 5. Design

### 5.1 Transition

Only the `CallingModel` arm for a response with no tool call changes, and only
when `ctx.output` is `Some` (`crates/paigasus-helikon-core/src/loop_state.rs`):

1. Build the finalizing message from the name of the output type.
2. Push it on the messages of the finalizing request.
3. Return it in `conversation_appends`, as the repair arm does. A repair turn
   then sees: answer, finalizing message, invalid output, repair message.
   Without this step, the repair request would hold two assistant messages in
   sequence.

The message is appended in each case, also when the model gave an empty answer.
Then the request has a user text directly after a tool result. Bedrock and
Anthropic put both in one user message. Gemini keeps two user contents. OpenAI
and LiteLLM send a tool message and then a user message. Live checks of that
shape on Bedrock with a structured format passed on Nova Lite (3 of 3) and
Devstral 2 (5 of 5). Claude passed it in SMA-847 (shape A).

### 5.2 Text

```text
Give your final answer as a JSON value that matches the `{name}` schema. Reply with ONLY the JSON value — no prose, no code fences.
```

The wording follows the repair message. Both the native path and the forced-tool
path get it. The repair turn already sends a similar text on both paths.

### 5.3 Effects

- **Sessions and events.** The message is not an event, so it is not stored in
  a session and no client sees it. The repair message has the same behavior.
- **Temporal.** `DurableDriver` applies `conversation_appends`. The number and
  the order of the activities do not change. Temporal does not compare activity
  inputs on replay, so the change is not replay-breaking.
- **Custom drivers.** A driver must apply `conversation_appends`. This is
  already the contract.
- **Reasoning blocks.** The Anthropic and Bedrock translators do not send
  reasoning blocks in an assistant message at the end of the request. The
  answer is no longer at the end, so its reasoning blocks are now sent on the
  finalizing turn. The repair turn already has this shape. Section 6 covers it
  with offline tests and with live runs that report if the answer had a
  reasoning block.
- **Gemini.** The finalizing request now ends with the finalizing message and
  not with "Continue.". The "Continue." rule stays for callers that send a
  trailing model turn.
- **Anthropic prompt cache.** `CacheStrategy::LastTurn` now marks the
  finalizing message. The session does not store it, so a later run of the same
  session cannot read that cache entry. This comes from the code. It is not
  measured.
- **Models that accepted the old request.** They get one more user message. A
  model that treated the answer as a prefill no longer continues that answer.

### 5.4 Documentation

- `docs/book/src/concepts/agent-loop.md` and
  `docs/book/src/concepts/structured-output-builder.md`: one description of the
  finalizing message. It says that the message gives only the name of the schema.
- `docs/book/src/concepts/model-providers.md`: check the "Continue." text of the
  Gemini section.
- Comments: `conversation_appends` and the finalizing arm in `loop_state.rs`,
  and `TRAILING_MODEL_TURN_PROMPT` in the Gemini translator, which names the
  core finalizing request as its reason.
- `crates/paigasus-helikon-core/CHANGELOG.md`: upgrade notes under
  `[Unreleased]`, as SMA-909 did.
- No README change: no public API, feature or crate changes.
- No version bump by hand: release-plz makes the patch release.

## 6. Tests

Unit tests, core (`tests/transition_unit.rs`, `tests/structured_output.rs`):

- After a text answer, the finalizing request is the conversation plus one user
  message that names the schema. The test uses a real conversation and compares
  the full message list. `conversation_appends` holds the same message.
- With an empty answer after a tool result, the request still ends with the
  finalizing message.
- A full run whose finalizing output is invalid sends a repair request that ends
  with: answer, finalizing message, invalid output, repair message. The
  finalizing message occurs one time.
- An `OnTurnStart` injection on the finalizing turn comes after the finalizing
  message, and the last conversation turn is still that user message.
- The `Start` to `Finalizing` arm appends nothing.
- Without an output type, nothing is appended.

Unit test, Temporal (`src/driver.rs`): the finalizing request after a text turn
ends with the finalizing message.

Unit tests, translators:

- Anthropic and Bedrock: `[user, call, result, answer with reasoning,
  finalizing message]` sends the reasoning blocks of the answer in order.
- Gemini: the same shape without reasoning gives no "Continue." turn. The old
  test `finalizing_shape_ends_with_user_turn_and_keeps_signature` gets a name
  for a caller history that ends with a model turn.

Live tests, ignored (already written; they gave the results in section 2):

- `agent_with_output_type_after_tool_round` and
  `agent_with_output_type_without_tool_round` (Bedrock).
- `agent_with_output_type_finalizes` (Anthropic API).

After the fix, run them on the models of section 2. Run Nova Lite 20 times and
compare the rate with the table. Also run with extended thinking: adaptive on
Sonnet 5.5 and Opus 5.5, enabled on Haiku 4.5. For this, the Anthropic test gets
a thinking switch and a larger token limit. Both tests print if the text answer
had a reasoning block. A run without one does not count as proof for reasoning
replay. The prompt for these runs must need some reasoning.

Gemini and OpenAI get a live run only if Sven permits the use of their keys. If
not, the PR and the upgrade notes say "not tested live". Record all results in
the PR body.

## 7. SMA-847 probe on the new shape

SMA-847 asked for a new run of variant VN on the history shape that this issue
sets. The probe file now has shape F: user, tool call, tool result, answer,
finalizing message with the text of section 5.2. Results (2026-12-19,
`eu-central-1`):

| Model | Thinking | Anchor calls | Errors | Invalid JSON |
|---|---|---|---|---|
| Sonnet 5.5 | off | 0 / 60 | 0 | 0 |
| Opus 5.5 | off | 0 / 60 | 0 | 0 |
| Sonnet 5.5 | adaptive | 0 / 20 | 0 | 0 |
| Opus 5.5 | adaptive | 0 / 20 | 0 | 0 |
| Haiku 4.5 | enabled, 1024 | 0 / 60 | 0 | 0 |

`tool_choice: none` stays correct for the new shape. The limits of the SMA-847
probe apply here too: it calls `converse`, not `converse_stream`, and its
history has no reasoning blocks. The live agent tests cover both.

## 8. Live results with the fix (2026-12-19)

Each run is a full `LlmAgent` run. A needed repair turn counts as a failure.
Half of the runs in each row have a tool round and half have none. The Gemini
test is the exception: it covers only the case after a tool round.

| Provider | Model | Thinking | Passed |
|---|---|---|---|
| Bedrock | Sonnet 5.5 | off | 10 of 10 |
| Bedrock | Opus 5.5 | off | 10 of 10 |
| Bedrock | Haiku 4.5 | off | 10 of 10 |
| Bedrock | Devstral 2 | off | 10 of 10 |
| Bedrock | Nova Lite | off | 40 of 40 |
| Bedrock | Sonnet 5.5 | adaptive | 10 of 10 |
| Bedrock | Opus 5.5 | adaptive | 10 of 10 |
| Bedrock | Haiku 4.5 | enabled | 10 of 10 |
| Anthropic API | Haiku 4.5, Sonnet 4.6, Sonnet 5.5, Opus 5.5 | off | 2 of 2, each |
| Anthropic API | Sonnet 5.5, Opus 5.5 | adaptive | 4 of 4, each |
| Anthropic API | Haiku 4.5 | enabled | 2 of 2 |
| OpenAI Chat | gpt-4o-mini | - | 6 of 6 |
| Gemini | default of `tests/live.rs` | - | 3 of 3 |
| OpenAI Responses | gpt-4o-mini | - | 0 of 6 |

Reasoning replay on the finalizing turn: the runs without a tool round had a
reasoning block in the answer on Opus 5.5 and Haiku 4.5, on both providers. All
of them passed. Sonnet 5.5 gave no reasoning block in any run, so it is not
proved for that model. The runs show that the API accepts the request. They do
not show that the model got the reasoning: with `Adaptive`, the API can drop the
blocks, because the finalizing turn has no agent tools.

OpenAI Responses fails in the same way on the code of `main` (0 of 4). The
cause is not the finalizing message. `backend/responses.rs` parses the request
into `async-openai` types, and these types require `id`, `status` and
`annotations` on an assistant text. So this backend rejects each history that
holds an assistant text, before it sends the request. A direct `curl` request
to `/v1/responses` with the same assistant item got a complete answer, so the
API accepts the shape. The committed test covers only Chat. The Responses
numbers come from a first version of that test. This is a separate defect and is out of scope here.
