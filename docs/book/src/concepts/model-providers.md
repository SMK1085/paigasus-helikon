# Model Providers

Every LLM in Helikon sits behind one trait: `Model`, from `paigasus-helikon-core`.
There are no per-provider traits. Capability differences (streaming, tool calling,
structured output, vision, prompt caching, …) are surfaced through a flag struct,
`ModelCapabilities`, rather than split interfaces. The adapters that ship today are
`OpenAiModel`, `AnthropicModel`, `BedrockModel`, `GeminiModel`, and
`LiteLlmModel`. Switching between them is a single line.

## The `Model` trait

```rust
use async_trait::async_trait;
use futures_core::stream::BoxStream;
use paigasus_helikon::core::{
    CancellationToken, Model, ModelCapabilities, ModelError, ModelEvent, ModelRequest,
};

#[async_trait]
pub trait Model: Send + Sync {
    async fn invoke(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError>;

    fn capabilities(&self) -> ModelCapabilities;

    fn provider(&self) -> &str; // GenAI `gen_ai.provider.name`, e.g. "openai"
    fn model(&self) -> &str;    // GenAI `gen_ai.request.model`, e.g. "gpt-6-luna"
}
```

`invoke` and `capabilities` are the only methods an implementor must define.
`provider` and `model` are provided methods with defaults (`"unknown"` and `""`
respectively); the shipped adapters override them so traces carry the real
provider and model id.

`invoke` takes a `ModelRequest` and returns a stream of `ModelEvent`s. The
agent loop drives this trait; you rarely call `invoke` yourself — you hand a
`Model` to an `LlmAgent` and let the loop run it.

### Carrier types

These live in `paigasus_helikon::core` (re-exported from
`paigasus-helikon-core`) and cross the model boundary:

- `ModelRequest` — the request envelope: accumulated `messages`, the `tools`
  the model may call this turn, and a `ModelSettings` of provider-tuning knobs.
- `ModelSettings` — `temperature`, `top_p`, `max_output_tokens`, a `tool_choice`
  (`ToolChoice`), a `response_format` (`ResponseFormat`), a per-request `cache` hint (`CacheHint`), and OpenAI Responses'
  `previous_response_id`.
  The agent loop enforces `ToolChoice::None`; see [The agent loop](./agent-loop.md).
- `ResponseFormat` — `Text`, `JsonObject`, or `JsonSchema { name, schema, strict }`.
  Used to request structured output; see [Structured Output](./structured-output-builder.md).
- `ModelEvent` — the streaming union: `TokenDelta`, `ReasoningDelta`,
  `ToolCallDelta`, `ProviderData` (opaque data that one translator owns, for
  example a Gemini thought signature; see
  [Core Primitives](./core-primitives.md)), `Usage { input_tokens, output_tokens, cached_input_tokens,
  cache_creation_input_tokens, reasoning_tokens }`, and the terminal `Finish { reason }` (a `FinishReason`).
  `input_tokens` counts every prompt token, cached tokens included.
  `cached_input_tokens` (cache reads) and `cache_creation_input_tokens` (cache writes) are parts of
  `input_tokens`. The uncached part is
  `input_tokens − cached_input_tokens − cache_creation_input_tokens`.
  `cache_creation_input_tokens` is `None` when the provider does not report cache writes.
  **Contract clarification:** implementations MUST emit `Finish` at
  end-of-stream when a stop reason was observed, and MUST NOT emit it on
  truncation with no stop reason observed, on cancellation, or after a
  mid-stream error.
  A provider can treat a transport error after a complete turn as the end of the
  stream. The stream then gives `Finish` and no `Err`. Gemini, OpenAI Chat and
  LiteLLM do this when a stop reason and usage arrived and no content followed.
  Gemini and LiteLLM give the `Err` if they skipped a chunk that they could not
  read.
  An `Err` item is also terminal: after an `Err`, implementations MUST NOT
  yield any item other than `Usage` snapshots for the same response.
  After the `CancellationToken` fires, the stream MUST NOT yield any item: no
  `Ok` event (`Usage` and `Finish` included) and no `Err`. The `Usage`
  exception after an `Err` does not apply after a cancel. Only a `poll_next`
  call that was in progress when the token fired can still return its item.
  Implementations MUST end the stream when the token fires, also when the
  provider has no cancel operation. A stream that waits for the provider MUST
  wake and end, so a token check only before each yield is not sufficient.
  The `Finish` and cancellation rules restate `Model::invoke`'s existing public
  contract here, where third-party implementors will look for them.
  When the provider reports malformed output or a bad tool call, a custom
  `Model` emits `Finish` with `FinishReason::MalformedOutput(raw)`. The `raw`
  value is the stop reason string of the provider.
  For a turn with tool calls, a custom `Model` can report
  `FinishReason::ToolCalls`, or the variant that matches the provider's raw
  stop value (for example `Stop` or `Other(raw)`). The loop does not depend on
  it. A cut turn must be `FinishReason::Length` or `FinishReason::ContentFilter`.
- `ModelCapabilities` — the per-instance capability flags below.
- `ModelError` — `Unavailable`, `RateLimited`, `QuotaExceeded` (an account
  limit: no credit, a billing problem, or a spend or budget cap; not retried),
  `ContextLengthExceeded`, `Refused`, `Rejected` (a non-retryable HTTP 4xx, with
  the status), `Transport`, `Other`. The loop does **not** auto-retry on these.

`ModelRequest`, `ModelSettings`, `ModelEvent`, `ModelCapabilities`,
`ResponseFormat`, `ToolChoice`, `FinishReason`, and `ModelError` are all
`#[non_exhaustive]`, so new fields and variants are additive.

### `ModelCapabilities`

A `Copy` flag struct, stable per `Model` instance, that tells the loop what the
provider can do: `streaming`, `tools`, `parallel_tool_calls`,
`structured_output`, `server_managed_state`, `reasoning`, `vision`, `audio`,
`prompt_caching`. Construct from `empty()` (or `default()`) with chained const
builders:

```rust
use paigasus_helikon::core::ModelCapabilities;

let caps = ModelCapabilities::empty()
    .with_streaming()
    .with_tools()
    .with_structured_output();
```

## The shipped adapters

The provider adapters below ship today. All are published on crates.io and reached
through the facade behind a feature flag. Each exposes a `Model` implementation
plus a builder.

### OpenAI — `paigasus-helikon-providers-openai`

Reached as `paigasus_helikon::openai::OpenAiModel` behind the `openai` feature
(alias `providers-openai`). Covers the Chat Completions and Responses APIs. The
builder reads `OPENAI_API_KEY` from the environment.

```rust
use paigasus_helikon::openai::OpenAiModel;

let model = OpenAiModel::responses("gpt-6-luna").build()?;
```

`OpenAiModel::responses(id)` selects the Responses API.
`OpenAiModel::chat(id)` selects Chat Completions. Each call returns an
`OpenAiModelBuilder`. The `build()` method yields a
`Result<OpenAiModel, BuildError>`.

- GPT-6 models need the Responses API for tool calls. The exceptions are `gpt-6-luna` and `gpt-6-sol`: they accept tools on Chat Completions with the reasoning effort `none`. The `gpt-5.6` models also need the effort `none` for tools there. See [Reasoning effort](#reasoning-effort).
- Use `chat(id)` with `base_url` for an OpenAI-compatible server. Such a server often serves only Chat Completions. `Debug` output, build errors and transport errors do not show a base URL that you set. A message that the server sends is passed on unchanged.
- `provider()` returns `"openai"`, and traces record it as `gen_ai.provider.name`. For another server, set `.provider_name("openai_compatible")` on the builder. The name is a part of the origin of stored reasoning and `phase`: it decides if they go back to the model. Keep it the same for a stored history.
- The Responses API stores responses by default. To turn this off, call `store(false)` on the builder. See [Stored responses and reasoning](#stored-responses-and-reasoning).

On Chat Completions, the adapter sends `ModelSettings.max_output_tokens` as `max_tokens`. OpenAI reasoning models refuse `max_tokens` on Chat Completions. For such a model, set `.output_limit_field(OutputLimitField::MaxCompletionTokens)` on the builder. The adapter then sends `max_completion_tokens`. The Responses API ignores this option and always uses `max_output_tokens`.

The adapter sends each request once and does not retry. The one exception is a refused reasoning item on the Responses API (see [Stored responses and reasoning](#stored-responses-and-reasoning)). HTTP 429 gives `RateLimited`, with the `Retry-After` value when the server sends whole seconds. The codes `insufficient_quota`, `billing_not_active` and `billing_hard_limit_reached` (in `code` or in `type`) and HTTP 402 give `QuotaExceeded`. This applies on the HTTP path and on both streams.

| Answer | `ModelError` |
| --- | --- |
| HTTP 400, 401, 403, 404 or 413 | `Rejected { status, error_type, message }` |
| HTTP 429 | `RateLimited` |
| HTTP 5xx | `Unavailable` |
| An in-band error with the type `api_error` | `Unavailable` |

The account-limit, context-length and content-filter rules run before the `Rejected` row. `RetryingModel` does not retry `Rejected`.

For every error status except 5xx, the adapter reads up to 16 KiB of the body for up to 2 seconds to find the code. If the body is late, too large or fails to read, a 429 gives `RateLimited` and a 402 gives `QuotaExceeded`. A 400, 401, 403, 404 or 413 gives `Rejected` with an empty type, and the message names why the body was not read. A malformed body of these statuses also gives `Rejected` with an empty type. Any other status gives `Other`, and the text names the status and the reason.

Every HTTP 5xx status gives `Unavailable`. To retry these errors, wrap the model in `RetryingModel`. See [Retrying transient errors](#retrying-transient-errors).

An error object inside a Chat stream, a Responses `error` event and a Responses `response.failed` event give the same `ModelError` variant as an HTTP error with the same code, with two differences. Where an HTTP 400, 401, 403, 404 or 413 gives `Rejected`, an in-band 401 or 403 code gives `Refused` and an in-band 400, 404 or 413 code gives `Other`. An in-band error with the type `api_error` gives `Unavailable`, also with a 400, 401, 403, 404 or 413 code. An HTTP answer with that type maps by its status. The Chat stream, the Responses `error` event and the HTTP path read the error object in a tolerant way. They read an integer `code` and a missing `message`. A Responses `error` event can have the fields in the event itself or in an `error` object, and it needs no `sequence_number`. The code `upstream-error` gives `Unavailable` (the Paigasus gateway sends it when its upstream stream fails). The `response.failed` event is a typed event. Its error object needs a string `code` and a string `message`. An event that does not fit gives `Other` from the parse failure, with no code mapping.

Their `Other` text starts with `openai stream error`. The exception is a `response.failed` event with no error object. Its text is `response.failed with no error details`. `RetryingModel` retries such an error only when it is the first item of the stream. It does not retry one that comes after content. See [Retrying transient errors](#retrying-transient-errors).

OpenAI does not use provider tool types. It sends the generic schema for every tool. See [Provider tool types](./tools.md#provider-tool-types).

#### Reasoning effort

`reasoning_effort` on the builder sets how much the model reasons before it answers:

```rust
use paigasus_helikon::openai::{OpenAiModel, ReasoningEffort};

let model = OpenAiModel::chat("gpt-6-luna")
    .reasoning_effort(ReasoningEffort::None)
    .build()?;
```

The levels are `none`, `minimal`, `low`, `medium`, `high`, `xhigh` and `max`. Chat Completions gets the level in the `reasoning_effort` field. The Responses API gets it in the `reasoning.effort` field. By default, the adapter sends no effort field.

A model accepts only some levels. OpenAI refuses the others with HTTP 400.

- An agent with the effort `none` runs without reasoning. For reasoning with tools, use the Responses API.
- With a level other than `none`, GPT-6 models refuse `temperature` and `top_p`. This also applies if you set no effort and the default of the model is not `none`. The adapter does not remove them.
- The effort applies to the model instance, not to one request. For two efforts, build two models.
- On Chat Completions, `capabilities().tools` is `true` for `gpt-6-luna`, `gpt-6-sol`, `gpt-5.6`, `gpt-5.6-sol`, `gpt-5.6-terra` and `gpt-5.6-luna` only with the effort `none`. The adapter compares the full id. For another id of these models, set the effort `none` and also use `with_capabilities`. The adapter sends the tools also if the flag is off. OpenAI then refuses a request that breaks the rule for the model.
- To send `max_output_tokens` to a GPT-6 model on Chat Completions, set `OutputLimitField::MaxCompletionTokens`.

#### Stored responses and reasoning

The Responses API stores each response by default. The adapter sends no `store` field if you do not set one. `store(false)` on the builder sends `store: false`. On the Responses backend, it also asks for the encrypted reasoning (`include: ["reasoning.encrypted_content"]`). `store(true)` sends `store: true` and no `include`. On Chat Completions, the value goes into the `store` field of that API.

`ModelSettings.previous_response_id` needs a stored response. Do not use it with a response from a model that has `store(false)`. For a request with `previous_response_id`, the adapter does not use the `ProviderData` parts, because OpenAI has the items.

The Responses backend sends the reasoning of earlier turns back to the model. It does this also if you do not set `store`. A response with reasoning items, or with a message `phase`, gives one `ContentPart::ProviderData` part with the key `PROVIDER_DATA_KEY` (`"openai_responses"`). The part holds the reasoning items, the order of the output items, the `phase` of each message and the exact `arguments` string of each call. The next request uses that order. It sends the `phase` of a message only if the model has the same provider name as the model that made the response. The model name does not matter for `phase`. It sends a reasoning item only if all of these are true:

- The model has the same provider name and the same model name as the model that made the response.
- With `store(false)`, the item has `encrypted_content`.
- The output item that followed the reasoning item is also in the request. A malformed item, and a function call that did not complete, keep their position and are not sent. So the reasoning before them also stays out.

A host must keep the `ProviderData` parts in the stored history, and must not change them. It must also keep the order of the items, because the tool calls of a response must directly follow their assistant message. The shape of the `data` is private.

The histories of OpenAI Responses models now hold `provider_data` parts. A reader with a core version that does not know this part fails. See [the rollback note](./core-primitives.md#concrete-carrier-and-implementation-types).

The adapter sends one request a second time, with no reasoning items, in two cases:

- The answer is HTTP 400 with the code `invalid_encrypted_content`, and the request had a reasoning item.
- The answer is HTTP 400, 404 or 422 with any code, and the request had a reasoning item without `encrypted_content`. A server that is not OpenAI can return such an item and then refuse it. A 404 is also the expected answer if OpenAI deleted the stored response. An answer with these statuses for a different reason also gives a second request. For example, a refused reasoning effort can cause it.

The adapter writes one WARN line with no vendor text. If the second request also fails, you get its error. There is no third request. The refused item stays in your history, so each later request of that history with the same model and settings is also sent two times, and the model does not get the earlier reasoning. To stop this, remove every part with `provider == PROVIDER_DATA_KEY` from the stored history.

OpenAI can also remove reasoning items from a request and give no error. From GPT-6.2 on, this can occur if the history before a reasoning item changed. The model loses that reasoning. When OpenAI reports removed input items, the adapter writes one INFO line with `removed_items` and the model name.

### Anthropic — `paigasus-helikon-providers-anthropic`

Reached as `paigasus_helikon::anthropic::AnthropicModel` behind the `anthropic`
feature. Covers the Messages API. The builder reads `ANTHROPIC_API_KEY` from the
environment, and the crate also exports the Anthropic-specific settings types
`CacheStrategy`, `ExtendedThinking` and `Effort`.

`CacheStrategy` on the model instance is the default cache setting. Set
`ModelSettings.cache` to a `CacheHint` to override it for one request. A
`CacheHint` holds `CacheBreakpoints` (the system prompt, the last message, or
the end of `messages[0..=i]`) and a `CacheTtl` (`FiveMinutes` or `OneHour`). A
provider without prompt-cache markers ignores the hint.

On Anthropic, the hint replaces `CacheStrategy` for that request: only the
breakpoints of the hint get a `cache_control` marker. The `system` breakpoint
marks the last system block, or the last tool when there is no system text.
`after_message = Some(i)` marks the last wire block of `messages[0..=i]`. An
index past the end sets no marker. `last_message` marks the last block of the
last message. When `after_message = i` falls inside one model response, the marked prefix can also hold that response's later `tool_use` blocks, because the blocks of one response keep the response order. A thinking block never carries a marker. Two breakpoints on one
block give one marker, so a request has at most three markers. `OneHour` sends
`"ttl": "1h"` on every marker and needs no beta header.

```rust
use paigasus_helikon::anthropic::AnthropicModel;

let model = AnthropicModel::messages("claude-sonnet-4-6").build()?;
```

`AnthropicModel::messages(id)` returns an `AnthropicModelBuilder`; `build()`
yields a `Result<AnthropicModel, BuildError>`.

Claude 3.x models are not supported. A model id that the crate does not know reports a conservative capability set (streaming and tools). Use `.with_capabilities()` on the builder to set other values.

The default feature `rustls-aws-lc` uses the aws-lc rustls provider, and the facade feature `anthropic` uses it. A host that needs `rustls-no-provider` must not enable the facade feature `anthropic`, because it turns on `rustls-aws-lc`, and a direct dependency with `default-features = false` cannot turn it off again (Cargo features only add). A host that needs `rustls-no-provider` depends on `paigasus-helikon-providers-anthropic` directly, with `default-features = false, features = ["rustls-no-provider"]`. The host must then install a rustls `CryptoProvider` as the process default before `build()` (for example `rustls::crypto::ring::default_provider().install_default()`), or pass its own client with `http_client`. The ring example needs a direct host dependency, `rustls = { version = "0.23", default-features = false, features = ["ring", "std"] }`, and `default-features = false` keeps aws-lc out. Otherwise `build()` returns `BuildError::NoCryptoProvider`. With both TLS features off, `build()` always needs `http_client`. `build()` does not trim the key. A key with a byte that a header cannot hold, for example a trailing newline, gives `BuildError::InvalidAuthCredential`.

An `invalid_request_error` whose message contains `prompt is too long` gives `ContextLengthExceeded`. The quota rules in the next paragraph are checked before it.

The error type `billing_error`, at any status and also in the stream, gives `QuotaExceeded`. An `invalid_request_error`, at any status and also in the stream, whose message contains `credit balance is too low` or `reached your specified API usage limits` also gives `QuotaExceeded`. HTTP 402 with no error type gives `QuotaExceeded` too.

Otherwise the adapter maps HTTP 400, 401, 403, 404 and 413 to `ModelError::Rejected { status, error_type, message }`. It maps `rate_limit_error`, and any other HTTP 429 that no other rule matches, to `RateLimited` with the `retry-after` value, and `overloaded_error` at any status and HTTP 500 to 504 and 529 to `Unavailable`. The stop reason `refusal` gives `Refused`. `RetryingModel` does not retry `Rejected` or `QuotaExceeded`.

The adapter reads up to 16 KiB of an error body, for up to 2 seconds, also for a 5xx. If the body is late, too large or fails to read, the status gives the error. The text of `Rejected`, `QuotaExceeded` or `Other` then names the status and the reason. A 400, 401, 403, 404 or 413 gives `Rejected` with an empty type. A 429 gives `RateLimited` with the `retry-after` value. A 402 gives `QuotaExceeded`. A 500 to 504 or 529 gives `Unavailable`. Any other status gives `Other`. A body that is not read never starts the fallback to native output.

Some Claude models reject a forced tool choice. These are the models with `claude-sonnet-5-5`, `claude-opus-5-5` or `claude-fable-5-2` in the id. The API also rejects a forced choice when `ExtendedThinking::Enabled` is on. `Adaptive` does not. On these handles, the adapter sends `ResponseFormat::JsonSchema` as native output (`output_config.format`). It sends no hidden tool and no forced `tool_choice`.

Another model can also reject the forced choice. The API then gives an HTTP 400 `invalid_request_error` that contains `type "tool" and "any" are not supported`. The adapter sends one second request with native output. The handle then uses native output for later requests.

The fallback has a cost. N concurrent first requests on a new handle can each get one rejection. A host that builds a new handle for each request pays one extra round trip on every request.

- `JsonObject` degrades to text on the native path. The adapter omits `ToolChoice::Required` and `ToolChoice::Tool` with a warning.
- `ToolChoice::Required` with no tools and no structured format is a local error. `ToolChoice::Tool` that names no tool of the request is a local error. `JsonSchema` or `JsonObject` with `ToolChoice::Tool` is a local error on every path.
- The adapter closes every object (`additionalProperties: false`), merges `allOf`, and keeps or inlines `$ref`. A schema that has no closed form gives an early error before any request. This applies to a map, a recursive type, a tuple and a `serde_json::Value` field. It also applies to a type that nests too deeply (the keyword is `size`, with a pointer). The message starts with `the output schema has no form that native structured output accepts:`. These types still work on the forced path.
- The API does not enforce the removed schema limits. The closed schema also rejects a value with an undeclared property. The agent loop only deserializes the result.
- The API has grammar limits: 16 properties with a union type (`Option<T>` counts), 24 optional properties, the grammar size and 10 000 subschemas. It returns its own HTTP 400 when you go over one. A flattened enum copies the parent fields into each variant. The adapter also inlines a struct at each use when its reference has an annotation beside it, for example a field with a doc comment. Each copy counts toward the limits.

For the full rules, see the crate README.

Anthropic uses provider tool types. If a tool declares an `anthropic` type, the adapter sends the typed entry, for example `{"type": "memory_20250818", "name": "memory"}`, with no description and no input schema. To turn this off, call `native_tool_types(false)` on the builder. The adapter then sends the generic schema. See [Provider tool types](./tools.md#provider-tool-types).

Anthropic thinking blocks round trip through provider data. The stream keeps each `thinking` and `redacted_thinking` block as a `ContentPart::ProviderData` part with the key `PROVIDER_DATA_KEY` (`"anthropic"`). The next request sends the eligible blocks back unchanged, and only with `Adaptive` or `Enabled`. The shape of the `data` is private.

- The beta `interleaved-thinking-2025-05-14` has an effect only on models with manual interleaving, with `ExtendedThinking::Enabled`. These models are Claude Haiku 4.5, Opus 4.5 and Sonnet 4.5. On Claude Sonnet 4.6 the beta also works, but Anthropic deprecated it there. Claude Opus 4.6 has no manual interleaving. Add `.beta("interleaved-thinking-2025-05-14")` to let the model think again after a tool result. `Adaptive` interleaves by itself.
- With `ExtendedThinking::Disabled` (the default), the provider sends no thinking block back. On a model that thinks by default, for example `claude-sonnet-5-5`, set `ExtendedThinking::Adaptive` to keep the reasoning between tool calls. The provider then also sends `drop_block`.
- `claude-sonnet-5-5` needs `ExtendedThinking::Adaptive`.
- With `ExtendedThinking::Adaptive`, the provider sends `block_binding.prefix_mismatch_behavior = "drop_block"` and the beta header `thinking-binding-controls-2026-08-01`. If the history before a thinking block changed, the API drops that block and every later thinking block. The model loses that reasoning. The request does not fail. Examples are a hand-off with other `system` text or tools, and an edit of an earlier message.
- With `ExtendedThinking::Enabled`, the provider sends no binding. Use `Enabled` only on models that do not run the prefix check, for example `claude-haiku-4-5`. Claude Opus 4.7 and later, Sonnet 5 and later, Haiku 5.5 and Fable reject `Enabled`.
- The default sends no effort, and the model uses its own default. On some models, for example `claude-sonnet-5-5` with the default `medium`, adaptive thinking can skip thinking on a short task. A higher effort makes thinking more likely. In a test, `claude-sonnet-5-5` skipped thinking on a short tool task at `medium` and at `high`, and it thought at `max`. To set the effort, call `.effort(Effort::Max)` on the builder. The provider then sends `output_config: { effort: "max" }`. Some models reject this field, so set it only for a model that supports effort.
- Measured on Claude Sonnet 4.5 and Opus 4.5 with `Enabled { budget_tokens: 2048 }`, each round sent about 100 more input tokens without the beta header, and about 250 to 300 with it.
- If Anthropic rejects one block, each later request of the session fails. To recover, remove every part with `provider == PROVIDER_DATA_KEY` from the stored history.
- The thinking text is stored two times. A host that removes `Reasoning` must also remove these parts. If a host removes these parts, the SDK cannot send the thinking blocks back.

### Bedrock — `paigasus-helikon-providers-bedrock`

Reached as `paigasus_helikon::bedrock::BedrockModel` behind the `bedrock`
feature. Covers the **Converse streaming API** — tool use and multi-turn
conversations across Anthropic Claude, Amazon Nova, Amazon Titan, Meta Llama,
Mistral, and Cohere model families hosted on AWS Bedrock. Structured output
uses forced-tool synthesis on Anthropic Claude, Amazon Nova, and Mistral. It
uses native output on Claude Sonnet 5.5 and Opus 5.5. Titan, Llama, and Cohere
degrade to plain text responses.

> **Disambiguation:** this is the Bedrock *Converse model provider*. It is
> distinct from `paigasus-helikon-runtime-agentcore`, which is the Bedrock
> *AgentCore runtime* host — a separate crate implementing the AgentCore
> container contract; see [Runtimes](./runtimes.md).

#### Construction

The simplest path loads AWS configuration from the standard credential chain:

```rust,ignore
use paigasus_helikon::bedrock::BedrockModel;

let model = BedrockModel::from_env("global.anthropic.claude-sonnet-5-5").await?;
```

The example uses a cross-region inference profile id (`global.`). In `us-east-1`, current Claude models on Bedrock need an inference profile id in place of a bare `anthropic.` id. Claude 3.x models are not supported.

`from_env` is `async` because it may fetch IMDS or SSO tokens. The credential
chain is **lazy** — auth failures surface at `invoke()` time, not here.

For explicit configuration, use the synchronous builder:

```rust,ignore
use aws_config::BehaviorVersion;
use paigasus_helikon::bedrock::BedrockModel;

let sdk_cfg = aws_config::defaults(BehaviorVersion::v2026_12_14())
    .region(aws_config::Region::new("us-east-1"))
    .load()
    .await;

let model = BedrockModel::converse("amazon.nova-pro-v1:0")
    .sdk_config(&sdk_cfg)
    .build()?;
```

`BedrockModel::converse(id)` returns a `BedrockModelBuilder`; `build()` yields a
`Result<BedrockModel, BuildError>`. You can also inject a pre-constructed
`aws_sdk_bedrockruntime::Client` via `.client(c)` for full control.

#### Family-gated structured output

The `bedrock` provider detects the model family from the Bedrock model ID. For
families that support Bedrock's forced-tool-choice — `Anthropic`, `AmazonNova`,
and `Mistral` — `ResponseFormat::JsonSchema` is synthesized as a hidden tool
call: the model is forced to invoke an internal reserved tool whose input schema
is the user-supplied JSON Schema, and the result is returned as a structured
JSON response. For other families (`AmazonTitan`, `Llama`, `Cohere`, `Unknown`)
a `JsonSchema` format degrades silently to a text response.

Claude Sonnet 5.5 and Opus 5.5 reject a forced tool choice. For these two
models, the provider sends the `JsonSchema` as native output
(`outputConfig.textFormat`). Another Anthropic model can also reject the forced
choice. The provider then sends one native request, which is a different request.
After that, the `BedrockModel` handle and its clones use native output. Only a
`ValidationException` with one of the two known rejection texts, from a request
that sent a forced choice, changes the handle. A request that fails locally does
not reach Bedrock and does not change the handle. For example, `JsonSchema`
together with `ToolChoice::Tool` fails locally on a forced-choice handle.

On a finalizing turn after a tool round, the provider adds a hidden anchor
tool, because Bedrock needs a tool configuration for that history. For
`JsonSchema`, the request also sends `tool_choice: none` in
`additionalModelRequestFields`, so the model must not call the anchor. If the
model calls a tool in spite of this, the turn ends with
`FinishReason::MalformedOutput`, and the stream gives no text from that call.
On a finalizing turn, an agent loop then sends one repair turn. If the model
calls a tool on the repair turn, the run fails. On a turn that is not a
finalizing turn, the run fails. For `JsonObject`, the anchor has no tool
choice, and its text is not constrained.

The provider rewrites the schema first, because Bedrock rejects an open object.
It closes every object with `additionalProperties: false` and gives it `type:
"object"`. It merges `allOf` and copies the fields of a flattened parent into
each variant. It changes `oneOf` to `anyOf`, and it removes keywords that Bedrock
does not accept, such as numeric limits.

A schema that has no closed form gives an early error before any request. This
applies to a map with a string or integer key, a recursive type, a tuple and a
`serde_json::Value` field. The message starts with `the output schema has no
form that native structured output accepts:`. The same types still work on the
forced path. A map with a unit-enum key and `[T; N]` work, but the length of
`[T; N]` is not enforced.

A schema that nests too deeply gives the early error `size`, with a pointer to
the node where the limit applies. The limit depends on the shape. A debug build
accepts about 21 levels of documented struct fields, about 16 levels in a
tagged-enum variant, and JSON nesting up to 128. Make the output type smaller or
less deeply nested.

The closed schema does not enforce the removed limits. It rejects a value with a
property that the schema does not declare. It also accepts a value that matches
more than one `oneOf` branch. The agent loop only checks that the result
deserializes into the output type. Bedrock has grammar limits: 16 properties
with a union type (`Option<T>` counts), 24 optional properties, the grammar
size and 10 000 subschemas. Probes gave the same limits on the direct
Anthropic API (2026-12-11) and on Bedrock (2026-12-12). Bedrock returns a
`ValidationException` when you go over one. A flattened enum copies the parent fields into each variant. The
provider also inlines a struct at each use when its reference has an annotation
beside it, for example a field with a doc comment. Each copy counts toward the
limits.

`JsonObject` degrades to text on this path. The provider omits `ToolChoice::Required` and `ToolChoice::Tool` with a
warning. `ToolChoice::Tool` with an undefined name is still an error. For the full rules, see the crate README.

In a live test, Nova Pro, Lite and Micro returned a tool name without its leading underscores. The provider maps it back to the declared name. The provider applies the same map to Nova Premier. Nova Premier is not tested.

Two tool names that are equal without their leading underscores fail at request build. The provider also maps top-level argument names back, in tool calls and in structured output. For the limits, see the [crate README](https://docs.rs/paigasus-helikon-providers-bedrock).

Family detection reads the first segment of the model ID. If the first segment
is not a provider name, detection reads the second segment. This skips a
geographic prefix. The known prefixes are `us.`, `eu.`, `apac.`, `jp.`, `au.`,
`ca.`, `in.` and `global.`. A future prefix works too. For example,
`global.anthropic.claude-sonnet-5-5` is identified as `Anthropic`.

For an ARN, detection uses the resource ID, which is the text after the last
`/`. An opaque ARN, such as an application inference profile ARN, gives
`Unknown`.

#### Opaque model IDs

Some model IDs do not name the model. Examples are application inference
profile ARNs, provisioned-throughput ARNs and custom-model ARNs. Detection
gives `Unknown` for these IDs. Use `BedrockModelBuilder::family` to set the
family yourself.

```rust,ignore
use paigasus_helikon::bedrock::{BedrockModel, ModelFamily};

let model = BedrockModel::converse(arn)
    .sdk_config(&sdk_cfg)
    .family(ModelFamily::Anthropic)
    .build()?;
```

The override has the full effect of a detected family. It sets the default
capabilities and the request translation. It also controls how the provider
sends `ToolChoice`, and which requests fail locally. These local failures apply to `ResponseFormat::JsonSchema` or
`JsonObject` with `ToolChoice::Tool` or `ToolChoice::None`. They also apply to
`ToolChoice::Tool` with an undefined name. `ToolChoice::Required` fails locally
when the request has no tools and no `JsonSchema` or `JsonObject` format. Each
of these formats adds a synthesized tool. The `from_env` constructor cannot take the override. Use the
builder.

The `.capabilities(...)` method changes only the flags that `capabilities()`
reports. It does not change the request. The `.capabilities(...)` value wins
over the defaults of the family.

Set the family of the model that the profile uses.

The static rule for Claude Sonnet 5.5 and Opus 5.5 reads the model ID. An opaque
ARN does not contain the model name, so the rule does not apply. A profile on
one of these models works as follows. The first structured-output request sends
a forced tool choice. Bedrock rejects it once. After one rejection, the handle
uses native output. On the native path, the provider omits
`ToolChoice::Required` and `ToolChoice::Tool` and logs a warning.

A request that fails locally does not change the handle. If several first
requests run at the same time on one handle, Bedrock rejects each of them. A new
handle sends the rejected request again. Build one handle and clone it. This
recovery is not verified live for application inference profiles.

AWS documents that, when the request has no `thinking` field, Claude 5 models (for example Sonnet 5.5) can think adaptively at their default effort. In the probe of 2026-11-29, Sonnet 5.5 with no `thinking` field did not think on a short task (3 of 3 tries). With `ExtendedThinking::Disabled` (the default), the provider sends no `thinking` field and does not send reasoning blocks back. To keep reasoning between tool calls, call `extended_thinking` on the builder with `Adaptive` (with an effort) or `Enabled`.

The provider then sends the keys `thinking`, `output_config` and `anthropic_beta` in `additionalModelRequestFields`. Reasoning and redacted blocks round trip through provider data. For all settings, the stream of a Claude handle keeps each block as a `ContentPart::ProviderData` part with the key `PROVIDER_DATA_KEY` (`"bedrock"`). The next request sends the blocks back unchanged, and only with `Enabled` or `Adaptive`. The shape of the `data` is private.

- The probe found that Sonnet 5.5 accepts `Adaptive` and `effort` (`Enabled` gives HTTP 400). Sonnet 4.6 and Opus 4.6 accept `Adaptive`. Haiku 4.5 accepts `Enabled` and gives HTTP 400 for `effort`. For another combination, the API error comes back unchanged.
- `Adaptive` sends `block_binding` with `drop_block` and the beta `thinking-binding-controls-2026-08-01`. `Enabled` sends no binding.
- Add `anthropic_beta("interleaved-thinking-2025-05-14")` to let the model think again after a tool result. The probe saw this only on Haiku 4.5, with `Enabled` and the beta. On Sonnet 5.5, `Adaptive` with `Effort::Max` gave reasoning in the first turn, and the probe did not show reasoning after a tool result.
- If you set a thinking, effort or beta value on a model that is not in the Claude family, `build()` returns `BuildError::NotAnthropicFamily`. With `Enabled`, `max_output_tokens_default` must be greater than `budget_tokens`, or `build()` returns `BuildError::ThinkingBudgetNotBelowMaxTokens`.
- With thinking on, the handle uses the native path from the first request. The crate omits `ToolChoice::Required` and `ToolChoice::Tool` with a notice, and `JsonObject` degrades to text.
- The blocks add input tokens: about 50 for each round on Sonnet 5.5, 110 to 160 on Haiku 4.5, and about 300 with the interleaved beta. 34 redacted blocks cost about 140 billed tokens, but the session estimate counts about 4,000.
- If Bedrock rejects one block, each later request fails. To recover, remove every part with `provider == PROVIDER_DATA_KEY` from the stored history. The thinking text is stored two times, so a host that removes `Reasoning` must also remove these parts. Data under `"anthropic"` is not sent to Bedrock, and the reverse.

#### Tool-input schema rewriter

For tool input schemas, Bedrock's Converse API validator rejects JSON Schemas
containing `$ref`/`$defs`, `oneOf`/`anyOf`/`allOf`, or meta-keywords such as
`$schema`, `format`, and `examples`. The crate exposes `rewrite_tool_schema(schema, Ruleset::Strict)`,
which runs automatically on every tool spec before the request is sent:

- `$ref` references are inlined recursively (cycles and excessive depth are
  terminated with a permissive `{"type": "object"}`).
- `oneOf`/`anyOf`/`allOf` combinators (e.g. serde-generated tagged enums) are
  collapsed into a flat `object` whose `properties` union the variants' fields
  and whose shared tag key becomes an `enum` of variant names.
- Unsupported meta-keywords are stripped.

This means schemars-derived schemas for tagged enums and generic structs pass
Bedrock's validator without any manual schema adjustment.

#### Throttling and quotas

`ThrottlingException` gives `RateLimited`. `RetryingModel` retries it. `ServiceQuotaExceededException` is not mapped, so it gives `Other`. `RetryingModel` does not retry it.

`AccessDeniedException` with the text `INVALID_PAYMENT_INSTRUMENT` gives `QuotaExceeded`. Each other `AccessDeniedException` gives `Refused`. `RetryingModel` retries neither.

This mapping applies when the request is sent and in the stream. A stream exception uses its `:exception-type` header when the payload has no error code. `RetryingModel` retries a stream exception only when it comes before the first `ModelEvent`, because Bedrock's `messageStart` gives none. A stream exception has no `retry_after_ms`. A stream frame with `:message-type: error` uses its `:error-code` and `:error-message`. A modeled exception whose payload fails to decode uses its `:exception-type` header. The message comes from the string `message`, `Message` or `errorMessage` member. If none exists, the message is the payload text, at most 4096 bytes. A stream exception with no string message follows the same rule. For these two frame kinds, only eight codes are classified: `ThrottlingException`, `ServiceUnavailableException`, `ModelNotReadyException`, `InternalServerException`, `ModelStreamErrorException`, `ModelTimeoutException`, `AccessDeniedException` and `ValidationException`. Each other code, for example `ServiceQuotaExceededException`, and a missing code give `Transport`. `RetryingModel` retries `Transport`.

#### Credentials and TLS

The provider uses the standard AWS credential chain via `aws-config`
(environment variables, `~/.aws/credentials`, SSO, IMDS, ECS task role, …) and
the `aws-lc-rs` TLS backend — the same crypto provider the workspace already
uses via `reqwest`/`async-openai`. Do not enable the AWS SDK `ring` feature
alongside this crate; a second `CryptoProvider` panics.

`from_env` uses the AWS SDK behavior version `v2026_12_14`. If a credential
refresh fails temporarily, the SDK continues to use the cached credentials and
tries the refresh again later. This applies to IMDS, the ECS/container endpoint,
SSO, web identity and assume role. It does not apply to environment
variables, static keys or `credential_process`. If Bedrock rejects credentials
as expired, the SDK asks the credential source for new credentials and
retries the request. The retry uses new credentials only if the source gives
them. For refreshable credentials that are already expired, the provider stops
the retry if the cache has no new credentials. See
[credential refresh](https://docs.aws.amazon.com/sdkref/latest/guide/feature-credential-refresh.html)
in the AWS reference.

- **Expired token:** the SDK can send refreshable credentials that are already expired. This happens after a failed refresh, or when the source gives expired credentials. Bedrock then rejects them with `ExpiredToken` or `ExpiredTokenException`. The provider returns `ModelError::Transport`, and `RetryingModel` retries it. With the older behavior version, SSO, the ECS/container endpoint, assume role and web identity also gave `Transport`. Before, IMDS gave `Other`. The `Transport` error can continue for up to about 90 seconds after the source is available again. After Bedrock rejects such a credential, the model handle and its clones do not send it again. They return `Transport` without a request until the credential cache gets a new access key. If the credential source then reports `NonRecoverable` or `SourceExpired`, they return `Refused`. For `InvalidConfiguration`, they continue to return `Transport`. Reuse the handle or its clones, because each separate handle sends one request. Parallel calls can each send one request before the first rejection arrives. A late rejection from a parallel call can, in rare cases, cause one more request.
- Static keys, environment variables and `credential_process` still give `ModelError::Other` for this rejection. `RetryingModel` does not retry `Other`. One send can use more than one credential, for example when a custom provider changes its source. If the last request ends with this rejection, the credential of that request decides the result.
- A client from `aws_sdk_bedrockruntime::Config::builder()` does not detect this case. A hand-built `SdkConfig` without an identity cache does not detect it either. For these clients the error stays `Other`, and they send the rejected credentials again. To fix this, set the identity cache on the config builder. This needs the `aws-runtime` crate. The cache is the same one that `aws-config` sets for `v2026_12_14`. Do not use `IdentityCache::lazy()` or `no_cache()`.

  ```rust,ignore
  let config = aws_sdk_bedrockruntime::Config::builder()
      .identity_cache(aws_runtime::static_stability::StaticStabilityCache::builder().build())
      // ... other settings
      .build();
  ```

- The default `RetryPolicy` waits at most about 1.5 seconds in total. The cache does not call the source again for 60 to 90 seconds. The default policy thus does not bridge such an outage. To bridge it, use a longer policy:

  ```rust,ignore
  let policy = RetryPolicy::new()
      .max_attempts(6)
      .base_delay(Duration::from_secs(5))
      .max_delay(Duration::from_secs(60))
      .jitter(false);
  let model = RetryingModel::new(model, policy);
  ```

  The waits are 5, 10, 20, 40 and 60 seconds, 135 seconds in total. This bridges an outage that ends within about 75 seconds after the call starts, not an outage of 135 seconds. With jitter on, the waits can be too short. Without jitter, parallel callers also retry at the same time after throttling. You can also use more attempts. The policy also applies to throttling, 5xx errors and other `Transport` errors.
- These counts apply to refreshable credentials that are already expired and a client with an identity cache, as from `from_env`. While the cache gives the same credential, one call sends 1 request with it, with any retry policy. Later calls on the handle send none. A forced tool choice on an Anthropic model can add one request.
- **Permanent credential failure:** the provider returns `ModelError::Refused` when the SDK raises `NonRecoverable`, `SourceExpired` or `InvalidConfiguration`. Examples are a denied assume role, an expired SSO session and a broken `~/.aws/config`. `RetryingModel` does not retry `Refused`. The failed credential load sends no request to Bedrock. For `SourceExpired` and `InvalidConfiguration`, you get no error while the cache can still use its cached credentials.
  - These failures stay `ModelError::Transport`: no credentials found, most network errors to the credential source, and a failed `credential_process`. A broken profile gives its real error one time. Each later call on that client gives `Transport`. After you correct the file, build a new model.
  - Some temporary failures also give `Refused`. A longer `RetryPolicy` does not bridge them. Make a new call later. Examples are:
    - a role that you changed some seconds ago;
    - an EC2 role that is not ready (`AssumeRoleUnauthorizedAccess`);
    - an ECS token file with invalid characters;
    - a network outage or a server error while the SDK refreshes an expired SSO session;
    - a temporary file error in the token cache of an `sso_session` profile.
  - A failed DNS lookup of the ECS credential URI also gives `Refused`. The client keeps this result, so build a new model.
  - STS `InvalidIdentityToken` for web identity gives `Refused`. STS can possibly give this code for a short time. We did not verify this.
- The SDK starts a refresh up to 60 minutes before the credentials expire. If
  the SDK reports `NonRecoverable`, for example because of a denied assume
  role, requests fail at once with `ModelError::Refused`. This also occurs when
  the cached credentials are still valid.
- If static session keys expire, the source gives the same keys again. The SDK
  thus sends the rejected request up to 3 times.
- If you build your own `SdkConfig` with `v2026_12_14`, do not set
  `IdentityCache::lazy()` or `no_cache()` with IMDS credentials. These caches
  do not protect you during an IMDS outage.

> Model ids are illustrative — swap them for any model your account can reach
> if the provider rejects the id.

Bedrock uses provider tool types for Claude models. It sends the typed entry for a tool that declares a `memory_*` type for the `anthropic` provider. Other models and other types get the generic schema. Call `native_tool_types(false)` on the builder to send the generic schema for every tool. With the typed memory tool and a `JsonSchema` response format, a Claude model on the native output path (for example Claude Sonnet 5.5) can write a memory note before it answers. The turn then ends with a tool call and no JSON answer. The agent loop runs the call and sends the next turn. After a tool round with only typed tools, the request also has a placeholder tool. If the model calls the placeholder, the turn ends with `FinishReason::MalformedOutput` and the run fails. See [Provider tool types](./tools.md#provider-tool-types).

### Gemini — `paigasus-helikon-providers-gemini`

Reached as `paigasus_helikon::gemini::GeminiModel` behind the `gemini` feature.
Covers the **Gemini streaming API** — tool use, structured output, and
multi-turn conversations against Google's Gemini model family. Structured output
is **native** (`responseSchema`) — the provider does not use forced-tool synthesis.

> **Note:** Gemini rejects requests that combine structured output with active
> function calling. If your `ModelRequest` sets a `ResponseFormat::JsonObject`
> or `ResponseFormat::JsonSchema` while `tools` is non-empty **or** `tool_choice`
> is anything other than `None`, the provider returns a conflict error before
> sending.

#### Transports

Gemini 1.x and 2.x models are not supported. A model id that the crate does not know reports a conservative capability set (streaming and tools). Use `.with_capabilities()` on the builder to set other values.

Two transports are available:

**Developer API** — authenticates with an API key from the environment:

```rust
use paigasus_helikon::gemini::GeminiModel;

// Reads GEMINI_API_KEY or GOOGLE_API_KEY.
let model = GeminiModel::from_env("gemini-3.8-flash")?;
```

Or explicitly via the builder:

```rust
use paigasus_helikon::gemini::GeminiModel;

let model = GeminiModel::developer("gemini-3.8-flash")
    .api_key("your-api-key")
    .build()?;
```

**Vertex AI** — authenticates with a bearer token or `TokenProvider`:

```rust,ignore
use paigasus_helikon::gemini::GeminiModel;

// vertex-adc feature: reads GOOGLE_CLOUD_PROJECT + GOOGLE_CLOUD_LOCATION (default: "global").
// ADC credentials are discovered from the gcloud credential chain.
let model = GeminiModel::vertex_from_env("gemini-3.8-flash").await?;
```

Or with an explicit static bearer token:

```rust
use paigasus_helikon::gemini::GeminiModel;

let model = GeminiModel::vertex("gemini-3.8-flash", "my-project", "global")
    .bearer_token("ya29.your-token")
    .build()?;
```

Enable the `vertex-adc` feature for Application Default Credentials via `gcp_auth`. First, find the gemini version that the facade resolves:

```bash
cargo tree -i paigasus-helikon-providers-gemini
```

Then add the direct dependency at that version:

```bash
cargo add paigasus-helikon-providers-gemini@<version> --features vertex-adc
```

The direct gemini dependency must resolve to the same version as the gemini crate that the facade uses. If the versions differ, Cargo builds two copies. Then the facade path `paigasus_helikon::gemini::GeminiModel` does not get the `vertex-adc` feature. Run `cargo tree -d` to see a duplicate.

#### JSON-Schema sanitizer

A JSON-Schema sanitizer runs automatically on every schema passed to
`responseSchema`. It inlines `$ref` references, converts `[T, "null"]` type
arrays to `nullable: true`, replaces `const` with single-item `enum`, renames
`oneOf` to `anyOf`, strips unsupported keywords (`$schema`,
`additionalProperties`, `unevaluatedProperties`, `patternProperties`,
`examples`, `default`, `$defs`/`definitions`), and drops `format` values Gemini
doesn't recognize for their type (keeping e.g. `enum`/`date-time`). Schemars-
derived schemas for typical Rust structs and enums pass without manual adjustment.

#### Limitations

Remote-URL images, audio parts, and non-text tool-result parts are silently
dropped during request translation. Reasoning streaming (`ModelEvent::ReasoningDelta`)
is not yet emitted by this provider.

Tool loops work. Gemini returns a `thoughtSignature` with a tool call and
rejects the next request if the signature is missing. The provider keeps each
signature as `ContentPart::ProviderData` (key `PROVIDER_DATA_KEY`, value
`"gemini"`) and sends it back on its own call. It also restores the call order
that Gemini returned. A signature from another model id or another API counts
as not valid. When no call in a model content of the current turn has a valid
signature, the provider puts the documented dummy value
`skip_thought_signature_validator` on each call of that content. A request that
ends with a model turn gets a `user` text turn "Continue." appended, because
Gemini rejects such a request. Gemini 1.x and 2.x models are not supported.
These limits apply:

- Vertex signatures are not live-tested.
- The dummy value is live-tested only on `gemini-3.8-flash` (Developer API).
  It is not tested on Vertex.
- Text-level signatures are not sent back.

Gemini bills signatures as input tokens, so provider data adds to the prompt
size.

> Model ids are examples. Use any model that your account can reach. Vertex model availability differs by region.

HTTP 429 `RESOURCE_EXHAUSTED` stays `RateLimited`, also when the cause is a quota. An error with the reason `BILLING_DISABLED` gives `QuotaExceeded`, on the HTTP path and in the stream. An `error` object in an HTTP 200 stream gives the same variant as the same error on the HTTP path. No `Finish` event follows it. The adapter reads up to 16 KiB of an error body, for up to 2 seconds, also for a 5xx. If the body is late, too large or fails to read, the status gives the error. The text of `Refused` or `Other` then names the status and the reason. A 429 gives `RateLimited` with the `Retry-After` value. A 401 or 403 gives `Refused`. A 500, 502, 503 or 504 gives `Unavailable`. Any other status gives `Other`. Gemini does not use provider tool types. It sends the generic schema for every tool. See [Provider tool types](./tools.md#provider-tool-types).

### LiteLLM — `paigasus-helikon-providers-litellm`

Reached as `paigasus_helikon::litellm::LiteLlmModel` behind the `litellm`
feature. Talks to a [LiteLLM](https://docs.litellm.ai) proxy over its
OpenAI-compatible Chat Completions endpoint, adding LiteLLM's own router and
observability fields (fallbacks, retries, tags, metadata).

#### When to use this instead of the OpenAI provider

`OpenAiModel::base_url()` can also point at a LiteLLM proxy, and is the better
choice when the proxy simply fronts OpenAI models. Reach for `litellm` when you
need LiteLLM's router fallbacks and retries, spend/trace metadata, reasoning
streaming from non-OpenAI backends, or arbitrary operator-chosen model aliases.

#### `base_url` is required

There is no default — an unset base URL is a build error. It may also come
from `LITELLM_API_BASE` (or `LITELLM_PROXY_API_BASE`).

```rust,ignore
use paigasus_helikon::litellm::LiteLlmModel;

let model = LiteLlmModel::chat("claude-sonnet-4") // your proxy's alias
    .base_url("http://litellm:4000")
    .build()?;
```

#### Capabilities are your declaration

A LiteLLM alias (`prod-fast`, `team-a/gpt`) carries no information the SDK can
act on, so the model defaults to a conservative `streaming + tools` capability
set. Declare what the backend actually supports with `.with_capabilities()`:

```rust,ignore
use paigasus_helikon::core::ModelCapabilities;
use paigasus_helikon::litellm::LiteLlmModel;

let model = LiteLlmModel::chat("prod-fast")
    .base_url("http://litellm:4000")
    .with_capabilities(
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_vision(),
    )
    .build()?;
```

`streaming` is always forced on — this provider has no non-streaming path.

> Model ids are illustrative — swap them for whatever alias your proxy operator
> configured.

A budget error gives `QuotaExceeded`. This is an error whose type contains `budget`, with any 4xx status. An upstream account-limit code in `error.provider_specific_fields.code` also gives `QuotaExceeded`, also when the error comes in the stream with the code "500". The adapter reads up to 16 KiB of an error body, for up to 2 seconds. This also applies to a 5xx and to a 2xx reply that is not SSE. If the body is late, too large or fails to read, the status gives the error. The text of `Refused` or `Other` then names the status and the reason, and keeps the content type and the call id. A 429 gives `RateLimited` with the `Retry-After` value. A 401 or 403 gives `Refused`. A 500, 502, 503 or 504 gives `Unavailable`. Any other status gives `Other`, also a 2xx that is not SSE. LiteLLM does not use provider tool types. It sends the generic schema for every tool. See [Provider tool types](./tools.md#provider-tool-types).

## Switching providers is one line

Because all adapters implement the same `Model` trait, the *only* code that
changes between providers is the construction line. Everything downstream — the
agent, its tools, the run context, the streamed result — is identical. Compare
the two budgeting-assistant examples (`budget_assistant_openai.rs` and
`budget_assistant_anthropic.rs`); the agent, the `#[tool]` functions, and the
run are byte-for-byte the same, and the diff is one line:

```rust,ignore
// OpenAI
let model = OpenAiModel::responses("gpt-6-luna").build()?;

// Anthropic — same agent, same tools, same run
let model = AnthropicModel::messages("claude-sonnet-4-6").build()?;

// Bedrock (async construction — loads the AWS credential chain)
let model = BedrockModel::from_env("global.anthropic.claude-sonnet-5-5").await?;

// Gemini Developer API
let model = GeminiModel::from_env("gemini-3.8-flash")?;

// LiteLLM proxy — alias is whatever the proxy operator configured
let model = LiteLlmModel::chat("claude-sonnet-4")
    .base_url("http://litellm:4000")
    .build()?;
```

```rust
let agent = LlmAgent::builder::<()>()
    .name("budget-assistant")
    .model(model) // ← the only thing that differs is how `model` was built
    .instructions("You are a budgeting assistant. ...")
    .tools(tools![lookup_spending, budget_status])
    .build();
```

`.model(model)` accepts anything that implements `Model`, so your own adapter
slots in the same way — implement `invoke` and `capabilities` on a type and the
loop will drive it.

## Enabling the providers

```bash
cargo add paigasus-helikon --features openai,macros
# or, for Anthropic:
# cargo add paigasus-helikon --features anthropic,macros
# or, for Bedrock:
# cargo add paigasus-helikon --features bedrock,macros
# or, for Gemini:
# cargo add paigasus-helikon --features gemini,macros
# or, for LiteLLM:
# cargo add paigasus-helikon --features litellm,macros
```

Feature names are kebab-case (`openai`, `anthropic`); the `pub use` aliases are
snake_case (`openai`, `anthropic`, `providers_openai`). See
[Workspace Layout](../getting-started/workspace-layout.md) for the full feature
map and [Crates](../reference/crates.md) for the published crate list.

## Retrying transient errors

Provider calls can fail transiently — rate limits (`RateLimited`), `503`s
(`Unavailable`), or dropped connections (`Transport`). Per ADR-10 the agent loop
never auto-retries; retry is an opt-in composition-layer concern.

`paigasus-helikon-runtime-tokio` provides a `RetryingModel<M>` decorator: it
wraps any `Model` and retries those transient variants with exponential backoff
and jitter. It is configured by **wrapping the model** (not via `RunConfig`),
and is disabled unless you wrap.

```rust,ignore
use std::time::Duration;
use paigasus_helikon_runtime_tokio::{RetryPolicy, RetryingModel};

let policy = RetryPolicy::new()
    .max_attempts(4)
    .base_delay(Duration::from_millis(250));
let resilient = RetryingModel::new(model, policy);
```

Retry covers *connection establishment*: a retryable error that arrives before
any content has streamed is retried; once tokens or tool-call deltas have been
emitted, a later error is surfaced rather than retried (output can't be
un-emitted). `RateLimited { retry_after_ms }` waits at least the provider's
hint, and backoff sleeps abort promptly on run cancellation.

`RetryingModel` does not retry `QuotaExceeded`. A retry cannot fix an account limit. A Temporal caller gets this error as `AgentError::Other` text.
