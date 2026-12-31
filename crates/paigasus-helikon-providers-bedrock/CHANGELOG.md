# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.5.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.17...paigasus-helikon-providers-bedrock-v0.5.18) - 2026-12-31

### Fixed

- *(providers)* SMA-949 refuse a permanent bedrock credential failure at once ([#561](https://github.com/SMK1085/paigasus-helikon/pull/561))

### Fixed

- *(providers)* SMA-949: a credential failure that the AWS SDK reports as permanent, or as a configuration error, now gives `ModelError::Refused`. Before, it gave `ModelError::Transport`, and `RetryingModel` retried it for nothing. Examples are a denied assume role, an expired SSO session and a broken AWS configuration file.

### Upgrade notes

- If your code matches `ModelError::Transport` for these credential failures, match `ModelError::Refused` too.
- A few temporary failures also give `Refused`, because the AWS SDK reports them as permanent or as a configuration error. An example is a role that was changed seconds ago. `RetryingModel` no longer retries them. The crate README lists them.
- Missing credentials and most network errors to the credential source still give `Transport`. The crate README lists the exceptions.

## [0.5.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.16...paigasus-helikon-providers-bedrock-v0.5.17) - 2026-12-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.15...paigasus-helikon-providers-bedrock-v0.5.16) - 2026-12-28

### Fixed

- *(providers)* SMA-955 let the last identity decide the expired token result ([#545](https://github.com/SMK1085/paigasus-helikon/pull/545))
- *(providers)* SMA-960 end a bedrock placeholder tool call as malformed output ([#543](https://github.com/SMK1085/paigasus-helikon/pull/543))

### Fixed

- *(providers)* SMA-955: `ExpiredToken` and `ExpiredTokenException` now map by the credentials of the last request of a send. Before, an expired refreshable credential in an earlier SDK attempt decided the result.

### Upgrade notes

- For a client with an identity cache, two sequences in one send change from `ModelError::Transport` to `ModelError::Other`. In both, the SDK first sends an expired refreshable credential, and Bedrock rejects all requests as expired.
  - The credential source then gives a static key, for example from a custom provider that changes its source.
  - The credential source then gives a new refreshable credential that is not expired.
- `RetryingModel` does not retry `Other`. A send that starts with one of these credentials already gave `Other`.

## [0.5.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.14...paigasus-helikon-providers-bedrock-v0.5.15) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.13...paigasus-helikon-providers-bedrock-v0.5.14) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.12...paigasus-helikon-providers-bedrock-v0.5.13) - 2026-12-25

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.11...paigasus-helikon-providers-bedrock-v0.5.12) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.10...paigasus-helikon-providers-bedrock-v0.5.11) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))
- *(providers)* SMA-948 do not resend an expired bedrock credential after its rejection ([#521](https://github.com/SMK1085/paigasus-helikon/pull/521))
- *(providers)* SMA-836 let text and mixed messages join an open tool round ([#507](https://github.com/SMK1085/paigasus-helikon/pull/507))
- *(core)* SMA-967 continue a resumed run after an assistant message ([#506](https://github.com/SMK1085/paigasus-helikon/pull/506))

### Other

- *(providers)* SMA-978 record the drop_block probe for a joined thinking block ([#514](https://github.com/SMK1085/paigasus-helikon/pull/514))

### Fixed

- *(providers)* SMA-948: a model handle does not send an expired AWS credential again after Bedrock rejected it. The clones of the handle do not send it again. This applies to refreshable credentials and a client with an identity cache.

### Upgrade notes

- This change applies to refreshable credentials that are already expired and a client with an identity cache. Static keys, environment variables, `credential_process` and a client without an identity cache do not change.
- For such a client, during an outage of the credential source, one call now sends 1 request with the rejected credential. Before, it sent up to 9 requests with the default `RetryPolicy`. Later calls on the handle send none. A forced tool choice on an Anthropic model can add one request.
- When the provider stops a send, the call gives this error text: `bedrock: the request was not sent. Bedrock already rejected the cached credentials as expired, and the credential cache has no new ones yet`
- With behavior version `v2026_12_14` and the default SDK retries, this includes the first call, which sends one request before the refusal. That text does not contain `ExpiredTokenException`. The code stays in the error when the rejection is the last response that the SDK gets.
- The error stays `ModelError::Transport`, so `RetryingModel` retries it.
- Separate handles have separate records. Each handle sends one request. Reuse a handle or its clones.
- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.5.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.9...paigasus-helikon-providers-bedrock-v0.5.10) - 2026-12-19

### Fixed

- *(core)* SMA-956 end the finalizing turn with a user message ([#501](https://github.com/SMK1085/paigasus-helikon/pull/501))

## [0.5.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.8...paigasus-helikon-providers-bedrock-v0.5.9) - 2026-12-18

### Fixed

- *(providers)* SMA-847 send tool_choice none with the bedrock native json schema anchor ([#492](https://github.com/SMK1085/paigasus-helikon/pull/492))

## [0.5.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.7...paigasus-helikon-providers-bedrock-v0.5.8) - 2026-12-16

### Fixed

- *(providers)* SMA-947 map an expired token from stale refreshable credentials to transport ([#486](https://github.com/SMK1085/paigasus-helikon/pull/486))
- *(providers)* SMA-943 classify bedrock error frames and undecodable stream exceptions ([#484](https://github.com/SMK1085/paigasus-helikon/pull/484))
- *(providers)* SMA-936 move bedrock to aws-config behavior version v2026_12_14 ([#476](https://github.com/SMK1085/paigasus-helikon/pull/476))
- *(providers)* SMA-940 map bedrock stream exceptions by their exception-type header ([#479](https://github.com/SMK1085/paigasus-helikon/pull/479))

### Other

- *(providers)* SMA-946 loop the bedrock live tests over extra tool calls ([#483](https://github.com/SMK1085/paigasus-helikon/pull/483))
- *(providers)* SMA-936 add the bedrock upgrade notes for v2026_12_14 ([#481](https://github.com/SMK1085/paigasus-helikon/pull/481))

### Fixed

- A stream exception whose payload has no error code now maps by its `:exception-type` header. Before, it gave `Other`.
- For IMDS, `ExpiredToken` or `ExpiredTokenException` during a credential source outage changes from `Other` to `Transport`. `RetryingModel` retries it. For other refreshable sources, the result stays `Transport`. Bedrock now gets the rejected requests. This is up to 9 with the default `RetryPolicy`.

### Upgrade notes

- A stream exception that gave `Other` now maps by its `:exception-type` header. Code that matched `Other` for these errors must change.
- Throttling gives `RateLimited`. Service unavailable, internal server and model stream error give `Unavailable`.
- A validation error about the context length gives `ContextLengthExceeded`. Access denied gives `Refused` or `QuotaExceeded`.
- `RetryingModel` now retries an in-stream `throttlingException`, `serviceUnavailableException`, `internalServerException` or `modelStreamErrorException`. It retries only when the error comes before the first `ModelEvent`. This can send more requests.
- `from_env` and `from_env_with_region` now use AWS SDK behavior version `v2026_12_14`. This version turns on a new identity cache. An `SdkConfig` or client that you pass keeps its own behavior version. `BehaviorVersion::latest()` is now `v2026_12_14`, so users of `latest()` also get the new cache.
- The new cache applies to IMDS, the ECS/container endpoint, SSO, web identity and assume role. It does not apply to environment variables, static keys or `credential_process`. For these sources, the cache refreshes the credentials 5, 15 or 60 minutes before they expire. Before, the refresh started about 10 seconds before expiry.
- When a refresh fails for a temporary reason, the SDK continues to use the cached credentials, also after they expire. Bedrock can then reject them with `ExpiredToken` or `ExpiredTokenException`. The provider returns `ModelError::Transport`, and `RetryingModel` retries it. The error can continue for up to about 90 seconds after the source is available again.
- When a refresh fails permanently, for example a denied assume role, the request fails at once, also when the cached credentials are still valid. Because the refresh now starts up to 60 minutes before expiry, this failure can come earlier than before.
- When Bedrock returns `ExpiredToken` or `ExpiredTokenException`, the SDK now asks the source for new credentials and retries. Expired static session keys therefore cause up to 3 requests.
- If you build an `SdkConfig` with `v2026_12_14` and also set `IdentityCache::lazy()` or `no_cache()`, the IMDS protection of earlier versions does not apply.
- The minimum versions are now `aws-config` 1.15.0 and `aws-sdk-bedrockruntime` 1.161.0.
- For IMDS, `ExpiredToken` and `ExpiredTokenException` change from `Other` to `Transport` when the SDK sent refreshable credentials that were already expired. Code that matched `Other` for this error must change. With version 0.5.7, the other refreshable sources (SSO, ECS/container, assume role, web identity) already gave `Transport`.
- `RetryingModel` now sends more requests in this case. With the default policy, one call can send up to 9 requests. With version 0.5.7, these sources failed at identity resolution and Bedrock got no request.
- The default `RetryPolicy` is too short for the 60 to 90 second backoff of the cache. Use a longer `RetryPolicy` to bridge such an outage.
- `aws-credential-types` is now a normal dependency. The minimum `aws-smithy-runtime-api` is now 1.23.0.

## [0.5.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.6...paigasus-helikon-providers-bedrock-v0.5.7) - 2026-12-13

### Fixed

- *(providers)* SMA-915 map bedrock and gemini billing errors to quota exceeded ([#469](https://github.com/SMK1085/paigasus-helikon/pull/469))

### Fixed

- Map an `AccessDeniedException` whose text contains `INVALID_PAYMENT_INSTRUMENT` to `QuotaExceeded`.

### Upgrade notes

- Code that matched `Refused` for this error must now match `QuotaExceeded`. The message text is not verified on the wire.

## [0.5.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.5...paigasus-helikon-providers-bedrock-v0.5.6) - 2026-12-13

### Fixed

- *(providers)* SMA-935 allow the deprecated aws-config behavior version v2026_11_17 ([#466](https://github.com/SMK1085/paigasus-helikon/pull/466))
- *(providers)* SMA-848 use native structured output on anthropic and close native output schemas on anthropic and bedrock ([#464](https://github.com/SMK1085/paigasus-helikon/pull/464))
- *(providers)* SMA-914 map account-limit errors to quota exceeded and stop retrying them ([#465](https://github.com/SMK1085/paigasus-helikon/pull/465))

## [0.5.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.4...paigasus-helikon-providers-bedrock-v0.5.5) - 2026-12-08

### Other

- *(providers)* SMA-906 correct the tracing cause text and harden the openai and litellm captures ([#456](https://github.com/SMK1085/paigasus-helikon/pull/456))

## [0.5.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.3...paigasus-helikon-providers-bedrock-v0.5.4) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))
- *(providers)* SMA-904 capture the bedrock anchor warn with one process-global subscriber ([#451](https://github.com/SMK1085/paigasus-helikon/pull/451))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.5.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.2...paigasus-helikon-providers-bedrock-v0.5.3) - 2026-12-06

### Fixed

- *(providers)* SMA-865 give {} for a blank structured-output call in anthropic and bedrock ([#440](https://github.com/SMK1085/paigasus-helikon/pull/440))

### Other

- *(providers)* SMA-564 give finish() one shape rule across the stream translators ([#441](https://github.com/SMK1085/paigasus-helikon/pull/441))

## [0.5.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.1...paigasus-helikon-providers-bedrock-v0.5.2) - 2026-12-05

### Fixed

- *(providers)* SMA-881 map nova 1 argument names back to their declared names ([#432](https://github.com/SMK1085/paigasus-helikon/pull/432))
- *(providers)* SMA-891 give no stream error after the terminal event in anthropic and bedrock ([#435](https://github.com/SMK1085/paigasus-helikon/pull/435))
- *(providers)* SMA-866 give no bedrock stream item after the terminal event ([#431](https://github.com/SMK1085/paigasus-helikon/pull/431))

## [0.5.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.5.0...paigasus-helikon-providers-bedrock-v0.5.1) - 2026-12-04

### Fixed

- *(providers)* SMA-877 map nova 1 tool names back to their declared names ([#419](https://github.com/SMK1085/paigasus-helikon/pull/419))
- *(providers)* SMA-878 report tool_calls when bedrock ends a tool call with end_turn ([#420](https://github.com/SMK1085/paigasus-helikon/pull/420))

### Upgrade notes

- `end_turn` after a real tool block now maps to `FinishReason::ToolCalls` (was `Stop`), outside structured-output synthesis. Devstral 2 ends every forced tool call with `end_turn` (SMA-878). The loop ran these tool calls before too.
- A tool block that sent no input and no block stop, followed by `end_turn` outside structured-output synthesis, now runs with `{}` arguments. Before, the stream dropped it with no message.
- In structured-output synthesis, `end_turn` still maps to `Stop`, and `stop_sequence` still maps to `Stop` everywhere.

## [0.5.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.4.0...paigasus-helikon-providers-bedrock-v0.5.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Fixed

- `input_tokens` now includes cache reads and cache writes, as the core `TokenUsage` contract says. `cache_creation_input_tokens` now reports Bedrock `cacheWriteInputTokens`.

### Upgrade notes

Breaking release. Requires paigasus-helikon-core 0.9. `input_tokens` now includes cache reads and cache writes. Code that added `cached_input_tokens` to `input_tokens` now counts the cache reads twice: use `input_tokens` alone.

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.13...paigasus-helikon-providers-bedrock-v0.4.0) - 2026-11-30

### Fixed

- *(providers)* SMA-846 send claude reasoning blocks back on bedrock ([#418](https://github.com/SMK1085/paigasus-helikon/pull/418))

### Other

- *(facade)* [**breaking**] SMA-846 move the facade to bedrock 0.4 ([#423](https://github.com/SMK1085/paigasus-helikon/pull/423))

### Upgrade notes

- `BuildError` has a new variant with fields, `ThinkingBudgetNotBelowMaxTokens { budget_tokens, max_output_tokens }`. A cast of a `BuildError` value to an integer (`as isize`) no longer compiles. Use a `match` instead.
- If your `Cargo.toml` also requires `paigasus-helikon`, change it to `0.11`.

## [0.3.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.12...paigasus-helikon-providers-bedrock-v0.3.13) - 2026-11-29

### Fixed

- *(providers)* SMA-876 rename the bedrock structured-output tool so nova keeps its name ([#416](https://github.com/SMK1085/paigasus-helikon/pull/416))

## [0.3.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.11...paigasus-helikon-providers-bedrock-v0.3.12) - 2026-11-29

### Other

- *(providers)* SMA-873 record the live probes of the malformed-output stop reasons ([#414](https://github.com/SMK1085/paigasus-helikon/pull/414))

## [0.3.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.10...paigasus-helikon-providers-bedrock-v0.3.11) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.9...paigasus-helikon-providers-bedrock-v0.3.10) - 2026-11-28

### Fixed

- *(core)* SMA-870 fail a model turn that ends with malformed output ([#410](https://github.com/SMK1085/paigasus-helikon/pull/410))

### Upgrade notes

- `malformed_tool_use` and `malformed_model_output` now map to `FinishReason::MalformedOutput` with the raw value (was `Other`).
- A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`. A turn with no tool call now fails with `AgentError::MalformedModelTurn`. Before, the loop ran the tool calls, or the run ended as a success.
- On the structured-output finalizing turn, the loop sends the repair turn instead of a failure, if the tool call arguments of the turn parse. A turn with a tool call whose arguments do not parse gets no repair: the local driver reports `AgentError::ToolCallsNotRun`, and on Temporal the `call_model` activity fails.
- On Temporal, upgrade every worker before new runs start. An old workflow worker cannot decode a `MalformedOutput` result, so the run fails with a `Payload conversion failed` error. See the `paigasus-helikon-core` 0.8.7 upgrade notes.
- Requires `paigasus-helikon-core` 0.8.7.

## [0.3.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.8...paigasus-helikon-providers-bedrock-v0.3.9) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.7...paigasus-helikon-providers-bedrock-v0.3.8) - 2026-11-28

### Fixed

- *(core)* SMA-864 do not run tool calls from a cut or filtered model turn ([#406](https://github.com/SMK1085/paigasus-helikon/pull/406))

### Upgrade notes

- `model_context_window_exceeded` now maps to `FinishReason::Length` (was `Other`). A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`.

## [0.3.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.6...paigasus-helikon-providers-bedrock-v0.3.7) - 2026-11-26

### Fixed

- *(providers)* SMA-863 emit a tool call delta for a tool call with no input delta ([#402](https://github.com/SMK1085/paigasus-helikon/pull/402))
- *(providers)* SMA-850 replace the retired claude 3.x model ids ([#399](https://github.com/SMK1085/paigasus-helikon/pull/399))

## [0.3.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.5...paigasus-helikon-providers-bedrock-v0.3.6) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.4...paigasus-helikon-providers-bedrock-v0.3.5) - 2026-11-22

### Other

- *(providers)* SMA-567 extend the stream conformance suite to reasoning, parallel and zero-argument tool calls ([#392](https://github.com/SMK1085/paigasus-helikon/pull/392))

## [0.3.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.3...paigasus-helikon-providers-bedrock-v0.3.4) - 2026-11-22

### Added

- *(providers)* SMA-844 send the native memory tool type through bedrock ([#390](https://github.com/SMK1085/paigasus-helikon/pull/390))

## [0.3.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.2...paigasus-helikon-providers-bedrock-v0.3.3) - 2026-11-22

### Added

- *(providers)* SMA-837 add a family override to the bedrock builder ([#383](https://github.com/SMK1085/paigasus-helikon/pull/383))

### Fixed

- *(providers)* SMA-833 send a valid tool history when tool_choice is none ([#386](https://github.com/SMK1085/paigasus-helikon/pull/386))

## [0.3.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.1...paigasus-helikon-providers-bedrock-v0.3.2) - 2026-11-21

### Fixed

- *(providers)* SMA-839 send native structured output to bedrock models that reject a forced tool choice ([#379](https://github.com/SMK1085/paigasus-helikon/pull/379))

## [0.3.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.3.0...paigasus-helikon-providers-bedrock-v0.3.1) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.2.0...paigasus-helikon-providers-bedrock-v0.3.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Fixed

- *(providers)* SMA-827 round trip gemini thought signatures through a provider data part ([#373](https://github.com/SMK1085/paigasus-helikon/pull/373))

### Upgrade notes

- Requires `paigasus-helikon-core` 0.8 (`ToolDef` is now `#[non_exhaustive]`; see the core CHANGELOG).

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.11...paigasus-helikon-providers-bedrock-v0.2.0) - 2026-11-21

### Breaking changes

- This version replaces `0.1.11`. Version `0.1.11` requires `paigasus-helikon-core` 0.7, but it was released as a patch, so `cargo update` gave it to users who stay on core 0.6. Version `0.1.11` is yanked. This version also contains the fix below, which `0.1.11` does not have.
- This version requires `paigasus-helikon-core` 0.7. If you stay on core 0.6, use `0.1.10`, the last version for core 0.6. A requirement cannot select a version below its minimum, so if your requirement is higher than `0.1.10` (for example a requirement that `cargo add` wrote for a yanked version), change it to `"0.1.10"` first, then run `cargo update`.
- If you already use core 0.7, change your requirement on `paigasus-helikon-providers-bedrock` to `"0.2"`. If you do not, and your requirement allows the core 0.6 versions (for example `"0.1"`), `cargo update` moves you back to the core 0.6 build after the yank, and your build has two copies of core.

### Fixed

- *(providers)* SMA-832 detect the bedrock family behind global, jp, au, ca and in prefixes and in ARNs ([#370](https://github.com/SMK1085/paigasus-helikon/pull/370))

## [0.1.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.10...paigasus-helikon-providers-bedrock-v0.1.11) - 2026-11-20

### Fixed

- *(providers)* SMA-824 drop blank text blocks and keep tool rounds in order in bedrock ([#365](https://github.com/SMK1085/paigasus-helikon/pull/365))

## [0.1.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.9...paigasus-helikon-providers-bedrock-v0.1.10) - 2026-11-20

### Added

- *(core)* SMA-804 add a turn-boundary checkpoint to runcontext ([#346](https://github.com/SMK1085/paigasus-helikon/pull/346))

### Fixed

- *(providers)* SMA-817 move bedrock to aws-config behavior version v2026_11_17 ([#347](https://github.com/SMK1085/paigasus-helikon/pull/347))

## [0.1.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.8...paigasus-helikon-providers-bedrock-v0.1.9) - 2026-11-12

### Fixed

- *(providers)* SMA-766 move bedrock to aws-config behaviorversion v2026_11_10 ([#335](https://github.com/SMK1085/paigasus-helikon/pull/335))

## [0.1.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.7...paigasus-helikon-providers-bedrock-v0.1.8) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.6...paigasus-helikon-providers-bedrock-v0.1.7) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.5...paigasus-helikon-providers-bedrock-v0.1.6) - 2026-08-22

### Fixed

- *(providers)* SMA-533 add a cross-provider stream conformance suite and fix the responses finish reason ([#211](https://github.com/SMK1085/paigasus-helikon/pull/211))

## [0.1.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.4...paigasus-helikon-providers-bedrock-v0.1.5) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.3...paigasus-helikon-providers-bedrock-v0.1.4) - 2026-08-14

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.2...paigasus-helikon-providers-bedrock-v0.1.3) - 2026-07-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.1...paigasus-helikon-providers-bedrock-v0.1.2) - 2026-07-07

### Added

- *(evals)* SMA-333 add evals crate, cli subcommands, and swarm/graph agents ([#138](https://github.com/SMK1085/paigasus-helikon/pull/138))

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-bedrock-v0.1.0...paigasus-helikon-providers-bedrock-v0.1.1) - 2026-06-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-providers-bedrock-v0.1.0) - 2026-06-25

### Added

- *(providers-bedrock)* SMA-329 initial Amazon Bedrock Converse provider — `BedrockModel`, `BedrockModelBuilder`, `BuildError`, `ModelFamily`, family-gated structured output via forced-tool synthesis, `rewrite_tool_schema`/`Ruleset` tool-input schema rewriter, streaming via `ConverseStream`, and `from_env` constructor for the standard AWS credential chain
