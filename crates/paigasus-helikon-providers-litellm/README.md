# paigasus-helikon-providers-litellm

LiteLLM proxy provider for the [Paigasus Helikon](https://github.com/SMK1085/paigasus-helikon) AI SDK — a Rust SDK for building AI agents. `LiteLlmModel` implements [`paigasus-helikon-core`](https://crates.io/crates/paigasus-helikon-core)'s `Model` trait against a [LiteLLM](https://docs.litellm.ai) proxy's OpenAI-compatible Chat Completions endpoint, adding LiteLLM's own router and observability fields.

## Install

```bash
cargo add paigasus-helikon-providers-litellm
```

Most users enable the `litellm` feature on the [`paigasus-helikon`](https://crates.io/crates/paigasus-helikon) facade instead, which re-exports this crate as `paigasus_helikon::litellm`.

```bash
cargo add paigasus-helikon --features litellm
```

## Example

```ignore
use paigasus_helikon_providers_litellm::LiteLlmModel;

let model = LiteLlmModel::chat("claude-sonnet-4")   // your proxy's alias
    .base_url("http://litellm:4000")                 // required
    .api_key(std::env::var("LITELLM_API_KEY")?)      // optional
    .fallbacks(["gpt-5.4-mini"])
    .num_retries(2)
    .tags(["team:research"])
    .metadata("trace_id", "run-7f3a")
    .build()?;
```

Pass `model` to `LlmAgent::builder::<()>().model(model)`. Everything downstream (the `#[tool]` functions, the builder, the run loop) is provider-agnostic.

## When to use this instead of the OpenAI provider

`OpenAiModel::base_url()` can also point at a LiteLLM proxy, and is the better
choice when the proxy simply fronts OpenAI models. Reach for this crate when
you need LiteLLM's router fallbacks and retries, spend/trace metadata,
reasoning streaming from non-OpenAI backends, or arbitrary operator-chosen
model aliases.

## `base_url` is required

There is no default. An unset base URL is a build error rather than a silent
attempt at `localhost:4000`. It may also come from `LITELLM_API_BASE` (or
`LITELLM_PROXY_API_BASE`).

Both `http://host:4000` and `http://host:4000/v1` work. If your gateway is
mounted somewhere the `/v1` heuristic gets wrong, override the whole path with
`.chat_completions_path()`.

Pass the proxy's **base** URL, not a full endpoint: `normalise_endpoint`
appends the chat-completions path unconditionally, so pasting
`http://host/v1/chat/completions` produces
`.../v1/chat/completions/v1/chat/completions` — a loud 404 at request time,
not silent breakage, but worth knowing before you hit it.

## Capabilities are your declaration

A LiteLLM alias (`prod-fast`, `team-a/gpt`) carries no information the SDK can
act on, so the model defaults to a conservative `streaming + tools` capability
set. Declare what the backend actually supports:

```ignore
use paigasus_helikon_core::ModelCapabilities;

let model = LiteLlmModel::chat("prod-fast")
    .base_url("http://litellm:4000")
    .with_capabilities(
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_vision()
            .with_structured_output(),
    )
    .build()?;
```

`streaming` is always forced on — this provider has no non-streaming path.

## Authentication is optional

Self-hosted LiteLLM often runs without a `master_key` inside a cluster. If no
key is configured, no `Authorization` header is sent. Empty or whitespace-only
keys are treated as absent rather than sent as a `Bearer` header with an empty
credential.

## Retries multiply

`.num_retries(n)` is a **server-side** retry count, and LiteLLM composes it
with `.fallbacks()` under router semantics this crate does not implement or
model. Wrapping the model in a client-side retry decorator multiplies with
both: each client attempt re-runs the entire server-side retry-and-fallback
chain, so the total upstream call count grows multiplicatively with client
attempts. Treat server-side and client-side retry as mutually exclusive unless
you have measured the composition against your own proxy configuration.

## Escape hatches

Not every LiteLLM parameter is modelled. `.extra_body()` merges arbitrary JSON
into the request root and `.header()` adds arbitrary request headers, so you
are never blocked waiting on a release:

```ignore
let model = LiteLlmModel::chat("prod-fast")
    .base_url("http://litellm:4000")
    .extra_body(serde_json::json!({"guardrails": ["pii-check"]}))
    .header("x-litellm-timeout", "30")
    .build()?;
```

Keys the provider computes per-request (`model`, `messages`, `stream`,
`tools`, `temperature`, …) are rejected at build time rather than silently
dropped. Do not put secrets in `extra_body`: its contents flow through the
same request path as the rest of the payload, so they can be captured by a
tracing subscriber or HTTP logging middleware, and can land in your own
recorded test fixtures or request logs.

## Live suite

`tests/live.rs` checks the provider against a real LiteLLM proxy. Its tests are
`#[ignore]`d, and the `litellm-it` CI job runs them. The proxy config in
`tests/fixtures/litellm-it-config.yaml` has only mock deployments, so no
provider API key is necessary. From the repository root, start the proxy:

```bash
docker run -d --name litellm -p 127.0.0.1:4000:4000 \
  -e LITELLM_LOCAL_MODEL_COST_MAP=True \
  -v "$PWD/crates/paigasus-helikon-providers-litellm/tests/fixtures/litellm-it-config.yaml:/app/config.yaml:ro" \
  ghcr.io/berriai/litellm:main-stable@sha256:3da50b8ad7c69c7188b1da1bde3c42f0b60d87abdf4d931a374e916dfc041c31 \
  --config /app/config.yaml --port 4000
```

Wait until `http://127.0.0.1:4000/health/liveliness` answers, then run the
suite. The key is the dummy master key from the config.

```bash
LITELLM_API_BASE=http://127.0.0.1:4000 \
LITELLM_API_KEY=sk-litellm-it-not-a-secret \
HELIKON_REQUIRE_LITELLM=1 \
  cargo test -p paigasus-helikon-providers-litellm --test live -- --include-ignored
```

Without `LITELLM_API_BASE`, each test prints a skip message and passes.
`HELIKON_REQUIRE_LITELLM=1` turns that skip into a failure.

Only `live_streaming_turn_ends_with_finish_after_usage` works against an
arbitrary proxy; set `LITELLM_TEST_MODEL` to one of its model names and run
that test by name. The other tests need the deployments of the fixture config.

```bash
LITELLM_API_BASE=https://litellm.example.com \
LITELLM_API_KEY=<your proxy key> \
LITELLM_TEST_MODEL=<a model name on that proxy> \
HELIKON_REQUIRE_LITELLM=1 \
  cargo test -p paigasus-helikon-providers-litellm --test live live_streaming_turn_ends_with_finish_after_usage -- --ignored
```

The mock deployments cannot cover streaming tool-call `index`, reasoning
fields or mid-stream error frames.

## Limitations

- Chat Completions only. No Responses backend; `previous_response_id` is ignored.
- Always streams.
- `n > 1` is unsupported — only the first choice is read.
- A backend that emits per-chunk *delta* usage (rather than cumulative
  snapshots) will under-count tokens.
- **Tool-call names are buffered until complete.** LiteLLM passes a backend's
  function-name fragments through verbatim rather than reassembling them, so the
  translator buffers them and emits `ToolCallDelta.name` once, on the first
  delta it can establish the name is complete from. One shape is not
  recoverable: a backend that emits a further name fragment *after* arguments
  have already begun. That fragment is dropped and logged at `warn`, because the
  name-carrying event has already been yielded downstream.
- **A blank tool-call `id` becomes the call's identity once anything is
  emitted under it.** LiteLLM backends may send `"id": ""` on a call's first
  delta and a real id later. If nothing has been emitted yet, the real id
  replaces the blank one and the call arrives under it. Once *any*
  `ToolCallDelta` has gone out under `""` — a name flushed by a bare
  completion-signal delta counts, arguments are not required — the real id is
  discarded and logged at `warn`, and the whole call is delivered under
  `call_id: ""`. Upgrading after the fact would split one call across two
  ids, tearing either the name or the arguments away from the id that carries
  the rest, and a split is invisible to a consumer while the `warn` makes the
  blank one diagnosable. The cost is real: a blank `call_id` is not
  submittable, parallel blank-id calls merge, and if the merged arguments do
  not parse the turn fails at the accumulator.
- **A budget error or an upstream account limit gives `QuotaExceeded`.** A
  spent LiteLLM virtual key gives an error of type `budget_exceeded`, with an
  HTTP status from 400 to 499 (LiteLLM 1.112.3 sends 422). An upstream
  provider can also report an account limit in
  `error.provider_specific_fields.code`: `insufficient_quota`,
  `billing_not_active` or `billing_hard_limit_reached`. Both map to
  `ModelError::QuotaExceeded`, for an HTTP error and for an in-band error
  frame. A retry cannot clear these errors, so the retry policy does not
  retry them. A plain 429 stays `RateLimited`.
- **An error body has a time limit and a size limit.** The adapter reads up to
  16 KiB of an error body, for up to 2 s. This also applies to a 5xx and to a
  2xx reply that is not SSE, because the body can name an account limit. If the
  body is late, too large or fails to read, the status gives the error. The
  text of `Refused` or `Other` then names the status and the reason
  (`timeout`, `too_large` or `read_error`), and keeps the content type and the
  call id. A 429 gives
  `RateLimited` with the `Retry-After` value. A 401 or 403 gives `Refused`. A
  500, 502, 503 or 504 gives `Unavailable`. Any other status gives `Other`,
  also a 2xx that is not SSE. A cancel during the read ends the stream with no
  item.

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

- [API reference (docs.rs)](https://docs.rs/paigasus-helikon-providers-litellm)
- [Guide & concepts](https://smk1085.github.io/paigasus-helikon/) — see [model providers](https://smk1085.github.io/paigasus-helikon/concepts/model-providers.html)
- [Source & issues](https://github.com/SMK1085/paigasus-helikon)

## License

Licensed under either of [Apache-2.0](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-APACHE) or [MIT](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-MIT), at your option.
