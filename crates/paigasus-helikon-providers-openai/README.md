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
let model = OpenAiModel::chat("gpt-5-mini").build()?;
```

Pass `model` to `LlmAgent::builder::<()>().model(model)`. The provider lives entirely in this one construction line — everything downstream (the `#[tool]` functions, the builder, the run loop) is provider-agnostic. See the [quickstart](https://smk1085.github.io/paigasus-helikon/getting-started/quickstart.html) for a full agent.

## Streaming tool calls

Chat Completions streams a tool call's function name as a per-delta fragment,
and does not guarantee the whole name arrives in the delta carrying the call id.
The translator therefore buffers name fragments and emits `ToolCallDelta.name`
once, on the first delta it can establish the name is complete from — in
practice the delta carrying the first arguments chunk. A tool call that never
carries arguments has its name emitted at end-of-stream, before `Finish`.

## Errors, retries and logging

The crate sends each request once. It does not retry. To retry transient errors, wrap the model in `RetryingModel` from `paigasus-helikon-runtime-tokio` (ADR-10).

HTTP 429 gives `ModelError::RateLimited`. It holds the `Retry-After` value when the server sends whole seconds. Every HTTP 5xx status gives `ModelError::Unavailable`. `RetryingModel` retries both errors.

No log line of this crate holds a response body. An unparseable SSE stream event gives `ModelError::Other`, and its payload never reaches a log line or an error text. The text of this error starts with `malformed openai stream event:`. Three exceptions apply to the Responses API. After the terminal event of the turn, the stream drops an unparseable event and gives no error. Before the terminal event, the stream also drops an unparseable event of a type that this crate does not read.

The third exception covers data that this crate does not read inside an event. An output item, a `response` field or a function-call `caller` of this kind no longer fails the turn. An `output_item.added` or `output_item.done` event for an item that is not a `function_call` is skipped. A malformed `function_call` item still fails the turn.

If the stream dropped such an event and the body ends with no terminal event, the stream gives `ModelError::Other` with the text `openai responses stream ended before a terminal event`. This text has no `malformed openai stream event:` prefix. For each stream, one WARN line lists the dropped type names. It keeps at most eight distinct names for unknown types and eight for malformed types. The count in the line includes all dropped events, so a type that is not in the list can still have been dropped. Each name must match `^[a-z0-9_.]{1,64}$`; another name shows as `invalid`.

The error text and the DEBUG log line of a parse failure can hold two short items from the event. For the Responses API, they hold the event `type` when it matches `^[a-z0-9_.]{1,64}$`; another value shows as `invalid`. They also hold the path of the field that failed. A path segment shows only when it matches `^[a-z_][a-z0-9_]{0,63}$`; another segment shows as `{}`.

For each stream, one WARN line lists the removed item types that async-openai does not know. It keeps at most eight distinct names. The DEBUG line of a removed item can hold the item `type`, with the same pattern and the same `invalid` rule as the event type.

The server's own error message can reach you in two cases. For an HTTP error, the error text can hold the message from the JSON error object. For a Responses `error` or `response.failed` stream event, the error text holds the message of that event, and a WARN log line holds the message of an `error` event.

## Links

- [API reference (docs.rs)](https://docs.rs/paigasus-helikon-providers-openai)
- [Guide & concepts](https://smk1085.github.io/paigasus-helikon/) — see [model providers](https://smk1085.github.io/paigasus-helikon/concepts/model-providers.html)
- [Source & issues](https://github.com/SMK1085/paigasus-helikon)

## License

Licensed under either of [Apache-2.0](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-APACHE) or [MIT](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-MIT), at your option.
