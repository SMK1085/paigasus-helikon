# paigasus-helikon-providers-openai

The OpenAI model adapter for the [Paigasus Helikon](https://github.com/SMK1085/paigasus-helikon) AI SDK — a Rust SDK for building AI agents. `OpenAiModel` implements [`paigasus-helikon-core`](https://crates.io/crates/paigasus-helikon-core)'s `Model` trait over OpenAI's Chat Completions and Responses APIs.

## Install

```bash
cargo add paigasus-helikon-providers-openai
```

Most users enable the `openai` feature on the [`paigasus-helikon`](https://crates.io/crates/paigasus-helikon) facade instead, which re-exports this crate as `paigasus_helikon::openai`.

## Example

```rust
use paigasus_helikon_providers_openai::OpenAiModel;

// Reads the API key from the OPENAI_API_KEY environment variable.
let model = OpenAiModel::responses("gpt-6-luna").build()?;
```

Pass `model` to `LlmAgent::builder::<()>().model(model)`. The provider lives entirely in this one construction line — everything downstream (the `#[tool]` functions, the builder, the run loop) is provider-agnostic. See the [quickstart](https://smk1085.github.io/paigasus-helikon/getting-started/quickstart.html) for a full agent.

## Models and APIs

Use `OpenAiModel::responses(id)` for the Responses API. Use `OpenAiModel::chat(id)` for Chat Completions.

- GPT-6 models need the Responses API for tool calls. The exceptions are `gpt-6-luna` and `gpt-6-sol`: they accept tools on Chat Completions with the reasoning effort `none`. The `gpt-5.6` models also need the effort `none` for tools there. See [Reasoning effort](#reasoning-effort).
- Use `chat(id)` with `base_url` for an OpenAI-compatible server. Such a server often serves only Chat Completions. `Debug` output, build errors and transport errors do not show a base URL that you set. A message that the server sends is passed on unchanged.
- `provider()` returns `"openai"`, and traces record it as `gen_ai.provider.name`. For another server, set `.provider_name("openai_compatible")` on the builder. The name is a part of the origin of stored reasoning and `phase`: it decides if they go back to the model. Keep it the same for a stored history.
- The Responses API stores responses by default. To turn this off, call `store(false)` on the builder. See [Stored responses and reasoning](#stored-responses-and-reasoning).

On Chat Completions, the adapter sends `ModelSettings.max_output_tokens` as `max_tokens`. OpenAI reasoning models refuse `max_tokens` on Chat Completions. For such a model, set `.output_limit_field(OutputLimitField::MaxCompletionTokens)` on the builder. The adapter then sends `max_completion_tokens`. The Responses API ignores this option and always uses `max_output_tokens`.

## Reasoning effort

`reasoning_effort` on the builder sets how much the model reasons before it answers:

```rust
use paigasus_helikon_providers_openai::{OpenAiModel, ReasoningEffort};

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

## Stored responses and reasoning

The Responses API stores each response by default. The adapter sends no `store` field if you do not set one. `store(false)` on the builder sends `store: false`. On the Responses backend, it also asks for the encrypted reasoning (`include: ["reasoning.encrypted_content"]`). `store(true)` sends `store: true` and no `include`. On Chat Completions, the value goes into the `store` field of that API.

`ModelSettings.previous_response_id` needs a stored response. Do not use it with a response from a model that has `store(false)`. For a request with `previous_response_id`, the adapter does not use the `ProviderData` parts, because OpenAI has the items.

The Responses backend sends the reasoning of earlier turns back to the model. It does this also if you do not set `store`. A response with reasoning items, or with a message `phase`, gives one `ContentPart::ProviderData` part with the key `PROVIDER_DATA_KEY` (`"openai_responses"`). The part holds the reasoning items, the order of the output items, the `phase` of each message and the exact `arguments` string of each call. The next request uses that order. It sends the `phase` of a message only if the model has the same provider name as the model that made the response. The model name does not matter for `phase`. It sends a reasoning item only if all of these are true:

- The model has the same provider name and the same model name as the model that made the response.
- With `store(false)`, the item has `encrypted_content`.
- The output item that followed the reasoning item is also in the request. A malformed item, and a function call that did not complete, keep their position and are not sent. So the reasoning before them also stays out.

A host must keep the `ProviderData` parts in the stored history, and must not change them. It must also keep the order of the items, because the tool calls of a response must directly follow their assistant message. The shape of the `data` is private.

The histories of OpenAI Responses models now hold `provider_data` parts. A reader with a core version that does not know this part fails. See [the rollback note](https://smk1085.github.io/paigasus-helikon/concepts/core-primitives.html#concrete-carrier-and-implementation-types).

The adapter sends one request a second time, with no reasoning items, in two cases:

- The answer is HTTP 400 with the code `invalid_encrypted_content`, and the request had a reasoning item.
- The answer is HTTP 400, 404 or 422 with any code, and the request had a reasoning item without `encrypted_content`. A server that is not OpenAI can return such an item and then refuse it. A 404 is also the expected answer if OpenAI deleted the stored response. An answer with these statuses for a different reason also gives a second request. For example, a refused reasoning effort can cause it.

The adapter writes one WARN line with no vendor text. If the second request also fails, you get its error. There is no third request. The refused item stays in your history, so each later request of that history with the same model and settings is also sent two times, and the model does not get the earlier reasoning. To stop this, remove every part with `provider == PROVIDER_DATA_KEY` from the stored history.

OpenAI can also remove reasoning items from a request and give no error. From GPT-6.2 on, this can occur if the history before a reasoning item changed. The model loses that reasoning. When OpenAI reports removed input items, the adapter writes one INFO line with `removed_items` and the model name.

## Streaming tool calls

Chat Completions streams a tool call's function name as a per-delta fragment,
and does not guarantee the whole name arrives in the delta carrying the call id.
The translator therefore buffers name fragments and emits `ToolCallDelta.name`
once, on the first delta it can establish the name is complete from — in
practice the delta carrying the first arguments chunk. A tool call that never
carries arguments has its name emitted at end-of-stream, before `Finish`.

## Errors, retries and logging

The crate sends each request once and does not retry. The one exception is a refused reasoning item on the Responses API (see [Stored responses and reasoning](#stored-responses-and-reasoning)). To retry transient errors, wrap the model in `RetryingModel` from `paigasus-helikon-runtime-tokio` (ADR-10).

| Answer | `ModelError` |
| --- | --- |
| HTTP 400, 401, 403, 404 or 413 | `Rejected { status, error_type, message }` |
| HTTP 429 | `RateLimited` |
| HTTP 5xx | `Unavailable` |
| An in-band error with the type `api_error` | `Unavailable` |

The account-limit, context-length and content-filter rules run before the `Rejected` row. `RetryingModel` does not retry `Rejected`.

A 429 that names an account limit does not give `RateLimited`. `RateLimited` holds the `Retry-After` value when the server sends whole seconds. `RetryingModel` retries `RateLimited` and `Unavailable`.

The codes `insufficient_quota`, `billing_not_active` and `billing_hard_limit_reached`, and HTTP 402, give `ModelError::QuotaExceeded`. `RetryingModel` does not retry it.

The adapter reads up to 16 KiB of the body of every error status except 5xx, for up to 2 s. If the body is late, too large or fails to read, a 429 gives `RateLimited` and a 402 gives `QuotaExceeded`. A 400, 401, 403, 404 or 413 gives `Rejected` with an empty type, and the message names why the body was not read. A malformed body of these statuses also gives `Rejected` with an empty type. Any other status gives `Other`, and the text names the status and the reason. Through a LiteLLM `base_url`, an upstream quota error gives `RateLimited` for an HTTP 429 and `Unavailable` for an in-stream error. `RetryingModel` retries both. For a LiteLLM proxy, use `paigasus-helikon-providers-litellm`.

No log line of this crate holds a response body. An unparseable SSE stream event gives `ModelError::Other`, and its payload never reaches a log line or an error text. The text of this error starts with `malformed openai stream event:`. Three exceptions apply to the Responses API. After the terminal event of the turn, the stream drops an unparseable event and gives no error. Before the terminal event, the stream also drops an unparseable event of a type that this crate does not read.

The third exception covers data that this crate does not read inside an event. An output item, a `response` field or a function-call `caller` of this kind no longer fails the turn. An `output_item.added` or `output_item.done` event for an item that is not a `function_call` is skipped. A malformed `function_call` item still fails the turn.

If the stream dropped such an event and the body ends with no terminal event, the stream gives `ModelError::Other` with the text `openai responses stream ended before a terminal event`. This text has no `malformed openai stream event:` prefix. For each stream, one WARN line lists the dropped type names. It keeps at most eight distinct names for unknown types and eight for malformed types. The count in the line includes all dropped events, so a type that is not in the list can still have been dropped. Each name must match `^[a-z0-9_.]{1,64}$`; another name shows as `invalid`.

The error text and the DEBUG log line of a parse failure can hold two short items from the event. For the Responses API, they hold the event `type` when it matches `^[a-z0-9_.]{1,64}$`; another value shows as `invalid`. They also hold the path of the field that failed. A path segment shows only when it matches `^[a-z_][a-z0-9_]{0,63}$`; another segment shows as `{}`.

For each stream, one WARN line lists the removed item types that async-openai does not know. It keeps at most eight distinct names. The DEBUG line of a removed item can hold the item `type`, with the same pattern and the same `invalid` rule as the event type.

A Chat stream chunk can carry an in-band `{"error": {...}}` object. A Responses stream can carry an `error` event or a `response.failed` event. Each of these gives the same `ModelError` variant as an HTTP error with the same code, with two exceptions, for a `Rejected` status and for the type `api_error`. Where an HTTP 400, 401, 403, 404 or 413 gives `Rejected`, an in-band error gives the variant that this paragraph names. The Chat stream, the Responses `error` event and the HTTP path read the error object in a tolerant way. They read an integer `code` and a missing `message`. A Responses `error` event can have the fields in the event itself or in an `error` object, and it needs no `sequence_number`. The `response.failed` event is a typed event. Its error object needs a string `code` and a string `message`. An event that does not fit gives `Other` from the parse failure, with no code mapping. A 5xx code gives `Unavailable`. An account-limit code (`insufficient_quota`, `billing_not_active` or `billing_hard_limit_reached`, in `code` or `type`) gives `QuotaExceeded`. A 429 code gives `RateLimited` with no `retry_after_ms`. The type `api_error` gives `Unavailable` in a stream only. An HTTP answer with that type maps by its status. Any other 401 or 403 code gives `Refused`, with or without a type. The code `context_length_exceeded` gives `ContextLengthExceeded`, and the type `content_filter` gives `Refused`. A 3-digit code from 400 to 599 is the status. These known codes give the variant of their status: `rate_limit_exceeded`, `invalid_api_key`, `server_error` and `upstream-error` (the Paigasus gateway sends it when its upstream stream fails). These known types do the same: `throttling_error`, `authentication_error`, `server_error` and `internal_server_error`. Anything else gives `Other`.

The `Other` text of these errors starts with `openai stream error`. The exception is a `response.failed` event with no error object. Its text is `response.failed with no error details`. It holds the server message, as the HTTP `Other` text does. It never holds the type or the code string. An `"error"` key on a Chat chunk that is not a JSON object, for example `null` or a string, does not fail the turn.

`RetryingModel` retries only an error that is the first item of the stream. It does not retry an in-band error that comes after content. It forwards that error to the caller.

The server's own error message can reach you in two cases. For an HTTP error, the error text can hold the message from the JSON error object. For an in-band stream error, the error text holds the message of that error. The WARN log line of a Responses `error` or `response.failed` event holds only the kind and the variant. It never holds the message or the code.

## Framework marker

The HTTP client that the provider builds sends `User-Agent: paigasus-helikon/<version>`.
This is a hint for tools, not proof. The version is the version of
`paigasus-helikon-core`. An HTTP proxy gets the header too, on the `CONNECT` request. A client that you pass with `http_client` keeps its
own value.

`markers::disable()` turns all markers off. Call it before you build the model. The function
is in `paigasus-helikon-core`:

- If your app depends only on this crate, run `cargo add paigasus-helikon-core`. Use a
  version that is compatible with the version that this crate uses, so that Cargo builds one
  copy of core. Then call `paigasus_helikon_core::markers::disable()`.
- If your app uses the `paigasus-helikon` facade, call
  `paigasus_helikon::core::markers::disable()`.

## Links

- [API reference (docs.rs)](https://docs.rs/paigasus-helikon-providers-openai)
- [Guide & concepts](https://smk1085.github.io/paigasus-helikon/) — see [model providers](https://smk1085.github.io/paigasus-helikon/concepts/model-providers.html)
- [Source & issues](https://github.com/SMK1085/paigasus-helikon)

## License

Licensed under either of [Apache-2.0](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-APACHE) or [MIT](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-MIT), at your option.
