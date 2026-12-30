# SMA-981: reasoning effort and current models for the OpenAI provider

Status: approved by Sven on 2026-12-29. Linear: SMA-981.
Crate: `paigasus-helikon-providers-openai`.

## 1. Intent

On Chat Completions, `gpt-6-luna` and `gpt-6-sol` accept function tools only with
`reasoning_effort: "none"`. The adapter cannot send this field. So OpenAI refuses each chat request
with tools for these models, and the adapter reports no `tools` for every `gpt-6*` id on chat.

The request field is the fix. The capability flag only reports: the adapter and the agent loop send
the tools also when the flag is off.

On 2026-12-29, Sven added a second goal: the capability table must know all the latest models.

## 2. Goals and limits

Goals:

- A caller can set the reasoning effort for an `OpenAiModel`, on both backends.
- With effort `none`, `gpt-6-luna` and `gpt-6-sol` report `tools` on Chat Completions.
- If the caller sets no effort, the request does not change. The capabilities change only for the new
  table rows.
- `KNOWN_MODELS` has a row for each current general model from GPT-5.4 on.

Limits:

- No effort per request. One model instance has one effort.
- No check that a model supports a level. OpenAI refuses a wrong level with HTTP 400.
- No change to the CLI agent file format and no change to `paigasus-helikon-core`.
- No row for `gpt-5.2`, the `pro` and `cyber` models, `gpt-oss-*`, `chat-latest` or a deprecated model.
  They keep the conservative defaults. The existing rows stay (SMA-982 removes the `gpt-4*` rows).

## 3. Facts

Source: the OpenAI docs, read on 2026-12-29.

| Id | Fact | Page |
|---|---|---|
| F1 | GPT-6 Sol and GPT-6 Luna support function calls in Chat Completions only with `reasoning_effort: "none"`. | `guides/latest-model/gpt-6-astra.md` |
| F2 | GPT-6 Astra, GPT-6.1 Sol and GPT-6.1 Terra need Responses for tool calls. Terra accepts `none`, but this does not enable its tools. | same page, `models/gpt-6.1-terra` |
| F3 | The levels are `none`, `minimal`, `low`, `medium`, `high`, `xhigh` and `max`. The model and the API decide which of them are valid. | `guides/reasoning.md` |
| F4 | `gpt-6.2-astra` and `gpt-6.2-sol` refuse `none`. | `guides/reasoning.md` |
| F5 | If the effort is not `none`, the caller must remove `temperature`, `top_p` and `top_logprobs`. | `guides/latest-model/gpt-6-astra.md` |
| F6 | The field is `reasoning_effort` in Chat Completions and `reasoning.effort` in Responses. | same page |
| F7 | `gpt-6.2-astra` and `gpt-6.2-sol` need Responses for tool calls. | the GPT-6.2 guide |
| F8 | The models of section 5.4 have streaming, function calling, structured outputs, image input, prompt caching and reasoning, on Chat Completions and Responses. | the page of each model |
| F9 | `gpt-5.6` is an alias of `gpt-5.6-sol`. | `models/gpt-5.6-sol` |

The pages do not say:

- if `gpt-6.3-astra` can call tools on chat;
- if `gpt-5.6-*` has a restriction for tools on chat. The function calling guide shows
  `gpt-5.6-terra` on chat with reasoning disabled, which can be a sign of one (section 5.5);
- which models support parallel tool calls.

## 4. Approaches

1. **A builder option (chosen by Sven).** The Anthropic and Bedrock builders have `.effort(...)`.
   `Model::capabilities` has no request argument, so only a value on the model can make `tools`
   correct. The cost: a caller that needs two efforts makes two models.
2. **A field in `ModelSettings`.** It permits an effort per request. Rejected: `capabilities()` cannot
   see it, so the model cannot report `tools` correctly.

## 5. Design

### 5.1 Public API

`builder.rs` gets a public enum, which `lib.rs` exports:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReasoningEffort { None, Minimal, Low, Medium, High, XHigh, Max }
```

The spelling `XHigh` agrees with the `Effort` enums of the other providers. The builder gets
`pub fn reasoning_effort(mut self, effort: ReasoningEffort) -> Self`. The last call wins. The
`async-openai` enum is not exported, because its version would then be a part of our public API.

The conversion is a `pub(crate)` method with an exhaustive `match`. It is not a `From` impl, because
that impl would be public and would show the `async-openai` type.

In this document, "effort `none`" is `Some(ReasoningEffort::None)`. "No effort" is an unset option.

The builder and the model keep an `Option<ReasoningEffort>`. The `Debug` output of the model shows it.
`copy_for_stream` also copies it, because the second request after a refused reasoning item must have
the same effort.

### 5.2 Requests

- Chat Completions: `reasoning_effort: "<level>"`.
- Responses: `reasoning: {"effort": "<level>"}`, with no other key in `reasoning`.
- No effort set: neither field is in the body.

The adapter sends `temperature` and `top_p` as the caller set them. It does not remove them, because
a removed setting would give no error to the caller. The docs state F5.

A wrong effort on Responses gives HTTP 400. If the request has a reasoning item with no
`encrypted_content`, the adapter takes this answer for a refused item and sends a second request. The
docs name this case. The code does not change.

### 5.3 Capabilities

`mask_for_backend` also gets the `Option<ReasoningEffort>`. On the chat backend, a `gpt-6*` id loses
`tools` and `parallel_tool_calls`. The one exception: the effort is `Some(ReasoningEffort::None)` and
the id is exactly `gpt-6-luna` or `gpt-6-sol`. Then the values of the table row stay.

- `reasoning` stays off on the chat backend for every effort.
- On Responses nothing changes. `reasoning` stays on with effort `none`, because the flag reports what
  the model can do, not the setting. The Anthropic provider does the same.
- `with_capabilities` still wins over the mask. A caller with another id for Luna or Sol, for example a
  dated id, uses it. The rustdoc says so.
- `gpt-6.3-astra` reports no `tools` on chat, because no page says that they work.

Effect on the acceptance criteria: the ticket says that Sol reports no `tools` on chat. Sven decided on
2026-12-29 that `gpt-6-sol` with effort `none` reports `tools` (F1). `gpt-6.1-sol` and `gpt-6.2-sol`
still report no `tools`. The ticket gets this change before the PR opens.

### 5.4 Model rows

New rows: `gpt-6.2-astra`, `gpt-6.1-sol`, `gpt-6-astra`, `gpt-6-sol`, `gpt-5.6`, `gpt-5.6-sol`,
`gpt-5.6-terra` and `gpt-5.6-luna`. Each has the flags of the `gpt-6-luna` row (F8).

- `parallel_tool_calls` stays off, because no source states it. SMA-962 used the same rule.
- `audio` stays off, also for `gpt-6.3-astra`. That model accepts audio, but our Responses backend drops
  audio parts.

### 5.5 Tests

- Unit: the mask for each `gpt-6*` id of the table, with no effort, with `none` and with `low`;
  Responses with `none`; the `with_capabilities` priority; `Debug` shows the effort; each new row. The
  existing test for `gpt-6-luna` on chat with no effort stays as it is.
- Wire, on both backends: each level gives its exact string; no effort gives no field. The Responses
  second request has the same effort as the first one.
- Live (`#[ignore]`, needs `OPENAI_API_KEY`): a full tool loop on chat with effort `none`, for
  `gpt-6-luna` and for `gpt-6-sol`. The model makes the call, gets the result and gives a final text.
- Live: the same loop on chat for `gpt-5.6-terra` with no effort and with `none`.

Each live test prints one `[live]` line for each model, because a run with no key also reports `ok`.
Sven runs these tests before the PR opens, because the key is not in the agent shell. The PR has the
`[live]` lines. The results decide two points:

- If `gpt-6-sol` fails, it leaves the exception list.
- If `gpt-5.6-terra` fails with no effort but passes with `none`, the `gpt-5.6*` ids get the rule of
  Luna and Sol.

**Result (Sven, 2026-12-30).** With effort `none`, `gpt-6-luna`, `gpt-6-sol` and `gpt-5.6-terra` passed.
With no effort, OpenAI refused `gpt-5.6-terra` with HTTP 400: "On this model, function tools conflict with
the default 'reasoning_effort' in Chat Completions." So Sol stays in the exception list, and the rule of
section 5.3 also applies to `gpt-5.6*`. The exact ids `gpt-5.6`, `gpt-5.6-sol`, `gpt-5.6-terra` and
`gpt-5.6-luna` join the exception list. Only Terra was measured. The other three follow by family.

### 5.6 Documentation

The crate README and `docs/book/src/concepts/model-providers.md` say that GPT-6 models need Responses
for tools. Both get the new rule, an example, F5, and a note that such an agent runs without reasoning.
They also say that a reasoning model on chat needs `OutputLimitField::MaxCompletionTokens` if
`max_output_tokens` is set. The rustdoc of the option, the crate docs in `lib.rs`, the comment above the
GPT rows and the rustdoc of `mask_for_backend` get the same rule. `getting-started/quickstart.md` offers
`OpenAiModel::chat(id)` as a swap for an agent with tools, so it gets a short note with a link.

## 6. Release

The change is additive: a new enum, a new builder method and new table rows. The commit type is `feat`.
