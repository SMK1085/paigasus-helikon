# SMA-981: set the reasoning effort for an OpenAI model

Status: approach approved by Sven on 2026-12-29. Spec approval is pending. Linear: SMA-981.
Crate: `paigasus-helikon-providers-openai`.

## 1. Intent

On Chat Completions, `gpt-6-luna` and `gpt-6-sol` accept function tools only with
`reasoning_effort: "none"`. The adapter cannot send this field. So its capability table clears `tools`
for every `gpt-6*` id on the chat backend, and an agent cannot use tools there.

## 2. Goals and limits

Goals:

- A caller can set the reasoning effort for an `OpenAiModel`, on both backends.
- With effort `none`, `gpt-6-luna` and `gpt-6-sol` report `tools` on Chat Completions.
- If the caller sets no effort, the request and the capabilities do not change.

Limits:

- No effort per request. One model instance has one effort.
- No check that a model supports a level. OpenAI refuses a wrong level with HTTP 400.
- No change to the CLI agent file format and no change to `paigasus-helikon-core`.
- No new row in `KNOWN_MODELS`.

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

The pages that we read say nothing about chat tool calls for `gpt-6.2-*` and `gpt-6.3-astra`.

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

The builder and the model keep an `Option<ReasoningEffort>`. `copy_for_stream` also copies it, because
the second request after a refused reasoning item must have the same effort.

### 5.2 Requests

- Chat Completions: `reasoning_effort: "<level>"`.
- Responses: `reasoning: {"effort": "<level>"}`, with no other key in `reasoning`.
- No effort set: neither field is in the body.

The adapter sends `temperature` and `top_p` as the caller set them. It does not remove them, because
a removed setting would give no error to the caller. The docs state F5.

### 5.3 Capabilities

`mask_for_backend` also gets the effort. On the chat backend, a `gpt-6*` id loses `tools` and
`parallel_tool_calls`, unless the effort is `None` and the id is exactly `gpt-6-luna` or `gpt-6-sol`.
For these two, the value from `lookup` stays. `gpt-6-sol` has no table row, so it gets the
conservative defaults, which include `tools`.

- `reasoning` stays off on the chat backend for every effort.
- The Responses backend does not change, also with effort `None`.
- `with_capabilities` still wins over the mask.

Effect on the acceptance criteria: the ticket says that Sol reports no `tools` on chat. Sven decided on
2026-12-29 that `gpt-6-sol` with effort `none` reports `tools` (F1). `gpt-6.1-sol` and `gpt-6.2-sol`
still report no `tools`.

### 5.4 Tests

- Unit: the mask for each `gpt-6*` id of this document, with no effort, with `None` and with `Low`;
  Responses with `None`; the `with_capabilities` priority.
- Wire, on both backends: each level gives its exact string; no effort gives no field. The Responses
  second request has the same effort as the first one.
- Live (`#[ignore]`, needs `OPENAI_API_KEY`): `OpenAiModel::chat("gpt-6-luna")` with `None` does a full
  round trip. It makes the tool call, gets the tool result, and gives a final text. Sven runs this test,
  because the key is not in the agent shell. The PR states whether the test ran.

### 5.5 Documentation

The crate README and `docs/book/src/concepts/model-providers.md` say that GPT-6 models need Responses
for tools. Both get the new rule, an example, F5, and a note that such an agent runs without reasoning.
They also say that a reasoning model on chat needs `OutputLimitField::MaxCompletionTokens` if
`max_output_tokens` is set. The rustdoc of the option and of `mask_for_backend` gets the same rule.

## 6. Release

The change is additive: a new enum and a new builder method. The commit type is `feat`.
