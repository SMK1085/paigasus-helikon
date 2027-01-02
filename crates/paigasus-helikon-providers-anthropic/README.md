# paigasus-helikon-providers-anthropic

The Anthropic model adapter for the [Paigasus Helikon](https://github.com/SMK1085/paigasus-helikon) AI SDK — a Rust SDK for building AI agents. `AnthropicModel` implements [`paigasus-helikon-core`](https://crates.io/crates/paigasus-helikon-core)'s `Model` trait over Anthropic's Messages API, with support for prompt caching (`CacheStrategy`) and extended thinking (`ExtendedThinking`).

## Install

```bash
cargo add paigasus-helikon-providers-anthropic
```

Most users enable the `anthropic` feature on the [`paigasus-helikon`](https://crates.io/crates/paigasus-helikon) facade instead, which re-exports this crate as `paigasus_helikon::anthropic`.

## Example

```rust
use paigasus_helikon_providers_anthropic::AnthropicModel;

// Reads the API key from the ANTHROPIC_API_KEY environment variable.
let model = AnthropicModel::messages("claude-sonnet-4-6").build()?;
```

Pass `model` to `LlmAgent::builder::<()>().model(model)`. The provider lives entirely in this one construction line — everything downstream is provider-agnostic, so the same agent runs against any provider. See the [quickstart](https://smk1085.github.io/paigasus-helikon/getting-started/quickstart.html) for a full agent.

Claude 3.x models are not supported. A model id that the crate does not know reports a conservative capability set (streaming and tools). Use `.with_capabilities()` on the builder to set other values.

## TLS and errors

The default feature `rustls-aws-lc` uses the aws-lc rustls provider, as before. The facade feature `anthropic` uses this default. A host that needs `rustls-no-provider` must not enable the facade feature `anthropic`, because it turns on `rustls-aws-lc`, and a direct dependency with `default-features = false` cannot turn it off again (Cargo features only add).

A host that needs another rustls provider depends on this crate directly:

```bash
cargo add paigasus-helikon-providers-anthropic --no-default-features -F rustls-no-provider
cargo add rustls --no-default-features -F ring,std
```

With `default-features = false, features = ["rustls-no-provider"]`, the crate has no rustls provider. The host must install a rustls `CryptoProvider` as the process default before `build()`, for example `rustls::crypto::ring::default_provider().install_default()`. That call needs the second `cargo add` line above, a direct `rustls` dependency (version 0.23) with the `ring` feature. The flag `--no-default-features` keeps aws-lc out. Or the host passes its own client with `http_client(...)`. Otherwise `build()` returns `BuildError::NoCryptoProvider`. With both TLS features off, `build()` always needs `http_client(...)`. The rule reads only the features of this crate. It applies also when another crate gives `reqwest` a provider.

`build()` checks the API key one time. The key is not trimmed. A key with a byte that an HTTP header cannot hold, for example a trailing newline, gives `BuildError::InvalidAuthCredential`. `Debug` writes `<redacted>` for the key, and the auth header is marked sensitive. `Debug` output, build errors and transport errors also do not show a base URL that you set. A message that the server sends is passed on unchanged.

The adapter maps HTTP errors and stop reasons as follows:

| Source | `ModelError` |
| --- | --- |
| `billing_error` at any status; `invalid_request_error` at any status, also in the stream, with "credit balance is too low" or "reached your specified API usage limits"; HTTP 402 with no type | `QuotaExceeded` |
| `invalid_request_error` with `prompt is too long` | `ContextLengthExceeded` |
| HTTP 400, 401, 403, 404, 413 | `Rejected { status, error_type, message }` |
| `rate_limit_error`, or any other HTTP 429 that no other rule matches | `RateLimited`, with the `retry-after` value |
| `overloaded_error` at any status; HTTP 500 to 504 and 529 | `Unavailable` |
| Stop reason `refusal` | `Refused` |

`RetryingModel` does not retry `Rejected` or `QuotaExceeded`.

The adapter reads up to 16 KiB of an error body, for up to 2 s. This also applies to a 5xx, because a `billing_error` at any status gives `QuotaExceeded`. If the body is late, too large or fails to read, the status gives the error. The text of `Rejected`, `QuotaExceeded` or `Other` then names the status and the reason: `timeout`, `too_large` or `read_error`. A 400, 401, 403, 404 or 413 gives `Rejected` with an empty type. A 429 gives `RateLimited` with the `retry-after` value. A 402 gives `QuotaExceeded`. A 500 to 504 or 529 gives `Unavailable`. Any other status gives `Other`. A body that is not read never starts the fallback to native output, which the next section describes.

## Structured output and forced tool choice

Some Claude models reject a forced `tool_choice`, and the API gives HTTP 400. By default, `ResponseFormat::JsonSchema` uses a hidden tool that the model must call. On a handle that rejects the forced choice, the adapter sends the native field `output_config.format` instead. The native request has no forced `tool_choice` and no hidden tool.

The native path starts in three cases:

- The model id contains `claude-sonnet-5-5`, `claude-opus-5-5` or `claude-fable-5-2`. A dated id or a gateway id also matches. The models `claude-fable-5` and `claude-fable-5-1` were not probed. The runtime fallback covers them.
- The handle uses `ExtendedThinking::Enabled { .. }`. The API rejects a forced choice when manual thinking is on. `ExtendedThinking::Adaptive` does not select the native path.
- The API rejected a forced choice on this handle before. This is the runtime fallback.

The fallback starts only on an HTTP 400 `invalid_request_error` whose message contains `type "tool" and "any" are not supported`. The adapter then sends one second request. The second request has native output. The fallback occurs at most one time for each request. Other errors do not start the fallback.

The handle records the rejection. Later requests on the handle use native output at once. `AnthropicModel` is not `Clone`. A handle that you share through an `Arc` keeps the rejection for all users of the `Arc`.

The fallback has a cost. If N first requests run at the same time on a new handle, each one can get a rejection once. A host that builds a new handle for each request pays one extra round trip on every request. Build one handle and reuse it.

On the native path, the adapter changes these inputs:

- `ResponseFormat::JsonSchema` goes to `output_config.format`. User tools stay callable. The `name` and `strict` values have no effect. If you set an effort, `output_config` holds both `format` and `effort`.
- `ResponseFormat::JsonObject` degrades to text. The core flag `structured_output` has no separate value for it.
- `ToolChoice::Required` and `ToolChoice::Tool` are omitted, and the adapter logs a warning. It logs one warning for each handle and each kind of change. This also applies to a `ToolChoice::Tool` that names a handoff transfer tool. The model can then answer without the handoff.
- `ToolChoice::Required` with no tools and no structured format gives a local error. `ToolChoice::Tool { name }` that names no tool of the request gives a local error.
- `ResponseFormat::JsonSchema` or `JsonObject` together with `ToolChoice::Tool` gives a local error on every path.

The API rejects an open object. The adapter thus rewrites the schema into a closed schema. The closed schema accepts the same values as the input schema, except for the four differences below. It makes these changes:

- It closes every object with `additionalProperties: false`, and gives each object node `type: "object"`.
- It merges `allOf` into one node. It copies the fields of a flattened parent into each variant of a flattened enum.
- It keeps a plain `$ref` to a root definition (`$defs` or `definitions`) when the root is an object. It inlines every other `$ref`.
- It changes `oneOf` to `anyOf`.
- It removes the keywords that the API does not accept. These are `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `multipleOf`, `maxItems`, `uniqueItems`, `minItems` above 1, `not`, `if`, `then` and `else`.

The closed schema differs from the input schema in four ways:

1. The removed limits are not enforced. The length of `[T; N]` is one such limit.
2. When two `oneOf` branches overlap, a value that matches both is accepted.
3. A value with a property that the schema does not declare is rejected. The API requires this.
4. A node with object keywords and no `type` accepts only an object. The API requires this.

The API does not enforce every constraint of the schema. The agent loop does not evaluate the JSON schema. It checks only that the result deserializes into the output type. Add your own validation for a limit that only the schema states. If your code needs exactly one `oneOf` branch to match, validate the result against the original schema.

These output types work on the native path:

| Output type | Native path |
| --- | --- |
| Struct, `Option<T>`, `Vec<T>`, enums (all four serde tags), `#[serde(flatten)]` | Works |
| Map with a unit-enum key | Works |
| `[T; N]` | Works; the length is not enforced |
| `HashMap<String, V>`, `HashMap<u32, V>` | Early error |
| Recursive type | Early error |
| `serde_json::Value` | Early error |
| Tuple | Early error |

A schema that has no closed form gives an early error. The error comes before any request. It is a `ModelError::Other`, and its message starts with `the output schema has no form that native structured output accepts:`. The message then names the keyword, the pointer into the schema and a remedy. The remedy tells you to use another type, for example `Vec<Entry>` with a key field in place of a map. The same types still work on the forced path. A `HashMap` with an integer key gives the keyword `patternProperties`. A tuple gives the keyword `prefixItems` or `items`. A `serde_json::Value` field gives the keyword `schema`. A schema that nests too deeply also gives an early error. The keyword is `size`, and the pointer shows where the limit applies. The limit depends on the shape. A debug build accepts about 21 levels of documented struct fields, about 16 levels in a tagged-enum variant, and JSON nesting up to 128. Make the output type less deeply nested.

The adapter logs two notices with `warn!`, each one time for each handle. The first notice says that the rewrite removed branches that accept no value. The second says that the rewrite closed an object that declares no properties, so it accepts only `{}`. Both notices list the pointers into the input schema.

The API has its own grammar limits. The API counts them over the whole schema, and it returns its own clear HTTP 400 when you go over one. The adapter does not check them.

- 16 properties with a union type. `Option<T>` is a union.
- 24 optional properties.
- The size of the compiled grammar.
- 10 000 subschemas.

A flattened enum copies the fields of the parent into each variant. The adapter also inlines a struct at each use when its reference has an annotation beside it. A field with a doc comment is one such case. Each copy counts toward the limits.

One limit comes from serde, not from the adapter. serde does not support `deny_unknown_fields` together with `flatten`, so a schema for that combination is not reliable.

The request is the same as before on every other handle. This applies to a model outside the list above, with thinking `Disabled` or `Adaptive`, on a handle with no recorded rejection.

## Native tool types

Some Anthropic tools, such as the memory tool, use a typed entry in the request: `{"type": "memory_20250818", "name": "memory"}`. A tool can declare such a type with `Tool::provider_types`. The adapter then sends the typed entry for that tool. It sends no description and no input schema.

```rust,ignore
use paigasus_helikon_core::{ProviderToolType, ToolDef};
use paigasus_helikon_providers_anthropic::PROVIDER_ID;

let def = ToolDef::new("memory", "", serde_json::json!({"type": "object"}))
    .with_provider_types(vec![ProviderToolType::new(PROVIDER_ID, "memory_20250818")]);
```

The adapter merges the `params` of the declared type into the typed entry. It removes `cache_control` and sets `type` and `name` itself. It passes other keys, for example `description`, through unchanged.

To turn this off, call `native_tool_types(false)` on the builder. The adapter then sends the generic entry for every tool. A wrapper tool must forward `provider_types` from the tool it wraps, or the typed entry is lost.

## Extended thinking in a tool loop

The stream keeps each `thinking` and `redacted_thinking` block as a `ContentPart::ProviderData` part with the key `PROVIDER_DATA_KEY`. The next request sends the eligible blocks back unchanged. The rules below say which blocks are eligible, and only `Adaptive` and `Enabled` send them. The shape of the `data` is private to this crate.

A thinking block is sent back only in the same assistant message as a text block or a `tool_use` block of its own response. If its response had `tool_use` blocks, one of them must be in that message. So after a hand-off that removed the tool calls of a response, or when the history lost those calls, the SDK sends no thinking block of that response. At the end of a history, the SDK sends no thinking block in a last assistant message. With `ExtendedThinking::Disabled`, the SDK sends no thinking block at all. The cache never marks a thinking block as a breakpoint. A response with no kept thinking block writes no provider data.

- The beta `interleaved-thinking-2025-05-14` has an effect only on models with manual interleaving, with `ExtendedThinking::Enabled`. These models are Claude Haiku 4.5, Opus 4.5 and Sonnet 4.5. On Claude Sonnet 4.6 the beta also works, but Anthropic deprecated it there. Claude Opus 4.6 has no manual interleaving. Add `.beta("interleaved-thinking-2025-05-14")` to the builder. Then the model can think again after a tool result. `Adaptive` interleaves by itself.
- With `ExtendedThinking::Disabled` (the default), the provider sends no thinking block back. On a model that thinks by default, for example `claude-sonnet-5-5`, set `ExtendedThinking::Adaptive` to keep the reasoning between tool calls. The provider then also sends `drop_block`.
- `claude-sonnet-5-5` needs `ExtendedThinking::Adaptive`.
- With `ExtendedThinking::Adaptive`, the provider sends `block_binding.prefix_mismatch_behavior = "drop_block"` and the beta header `thinking-binding-controls-2026-08-01`. If the history before a thinking block changed, the API drops that block and every later thinking block. The model loses that reasoning. The request does not fail. Examples are a hand-off with other `system` text or tools, and an edit of an earlier message.
- With `ExtendedThinking::Enabled`, the provider sends no binding. Use `Enabled` only on models that do not run the prefix check, for example `claude-haiku-4-5`. Claude Opus 4.7 and later, Sonnet 5 and later, Haiku 5.5 and Fable reject `Enabled`.
- The default sends no effort, and the model uses its own default. On some models, for example `claude-sonnet-5-5` with the default `medium`, adaptive thinking can skip thinking on a short task. A higher effort makes thinking more likely. In a test, `claude-sonnet-5-5` skipped thinking on a short tool task at `medium` and at `high`, and it thought at `max`. To set the effort, call `.effort(Effort::Max)` on the builder. The provider then sends `output_config: { effort: "max" }`. Some models reject this field, so set it only for a model that supports effort. With native structured output, `output_config` can also hold `format`.

**Cost.** Each request sends the eligible thinking blocks of the history again. We measured this on Claude Sonnet 4.5 and Opus 4.5 with `Enabled { budget_tokens: 2048 }`. It added about 100 input tokens to each round without the beta header. It added about 250 to 300 input tokens with the header.

**Recovery.** Anthropic checks each signature. If it rejects one block, each later request of the session fails. To recover, remove every part with `provider == PROVIDER_DATA_KEY` from the stored history.

**Privacy.** The thinking text is stored two times: as a `Reasoning` part and inside the provider data. A host that removes `Reasoning` must also remove the parts with this key. If a host removes these parts, the SDK cannot send the thinking blocks back.

## Prompt caching

`CacheStrategy` on the builder sets the default `cache_control` markers for each request. The default is `CacheStrategy::None`, which sends no marker.

To set the markers for one request, set `ModelSettings.cache` to a `CacheHint`. The hint replaces `CacheStrategy` for that request. The adapter then applies only the hint. A hint with no breakpoints sends no marker. A `CacheHint` has three breakpoints:

| Breakpoint | Marked block |
| --- | --- |
| `system` | The last system block. With no system text, the last tool. The cache prefix starts with the tools, so a system breakpoint also caches the tools. |
| `after_message = Some(i)` | The last block of the wire form of `messages[0..=i]`. A tool result and the next user message share one wire message. Then the `tool_result` block is marked. An item that gives no block (for example a blank message) uses the block before it. An index past the end sets no marker. |
| `last_message` | The last block of the last message. |

When `after_message = i` falls inside one model response, the marked prefix can also hold that response's later `tool_use` blocks, because the blocks of one response keep the response order. It can also hold the blocks of a later assistant message that joined an open tool round. A round is open when some of its results come after that message.

A thinking block never carries a marker. The adapter uses the last other block. Two breakpoints on the same block give one marker. A request has at most three markers, below the Anthropic limit of four.

`CacheTtl::FiveMinutes` sends `{"type": "ephemeral"}`. `CacheTtl::OneHour` sends `{"type": "ephemeral", "ttl": "1h"}` on every marker of the request. The one-hour TTL needs no beta header.

```rust,ignore
use paigasus_helikon_core::{CacheBreakpoints, CacheHint, CacheTtl};

// Cache the system prompt and the stored history (items 0..=7).
let breakpoints = CacheBreakpoints::none().with_system().with_after_message(7);
request.model_settings.cache = Some(CacheHint::new(breakpoints, CacheTtl::OneHour));
```

## Token usage

`input_tokens` includes cache reads and cache writes. Anthropic reports the uncached, cache-read and cache-write counts as three separate fields. The adapter adds them. `cached_input_tokens` is the cache-read part. `cache_creation_input_tokens` is the cache-write part. The uncached part is `input_tokens - cached_input_tokens - cache_creation_input_tokens`.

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

- [API reference (docs.rs)](https://docs.rs/paigasus-helikon-providers-anthropic)
- [Guide & concepts](https://smk1085.github.io/paigasus-helikon/) — see [model providers](https://smk1085.github.io/paigasus-helikon/concepts/model-providers.html)
- [Source & issues](https://github.com/SMK1085/paigasus-helikon)

## License

Licensed under either of [Apache-2.0](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-APACHE) or [MIT](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-MIT), at your option.
