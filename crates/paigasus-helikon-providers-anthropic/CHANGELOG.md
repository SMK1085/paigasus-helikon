# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.5.19](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.18...paigasus-helikon-providers-anthropic-v0.5.19) - 2027-01-02

### Fixed

- *(providers)* SMA-1170 keep the base url out of provider errors and debug output ([#580](https://github.com/SMK1085/paigasus-helikon/pull/580))

### Upgrade notes

- `BuildError::InvalidBaseUrl` now carries the parse failure and no part of the rejected URL. Before, it carried the URL as given. The `Debug` output of `AnthropicModelBuilder` now shows a base URL as `<redacted>`. The `Debug` output of `AnthropicModel` now shows a base URL other than the default as `<redacted>`. A `Transport` error from a failed request now holds no URL and names the kind of failure.

## [0.5.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.17...paigasus-helikon-providers-anthropic-v0.5.18) - 2026-12-31

### Other

- *(providers)* SMA-548 pin the unknown stop reason and plain stop_sequence ([#569](https://github.com/SMK1085/paigasus-helikon/pull/569))

## [0.5.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.16...paigasus-helikon-providers-anthropic-v0.5.17) - 2026-12-29

### Added

- *(facade)* SMA-1055 name the framework and its version with markers ([#558](https://github.com/SMK1085/paigasus-helikon/pull/558))

### Fixed

- *(providers)* SMA-1115 do not panic on a byte order mark at the start of a stream ([#560](https://github.com/SMK1085/paigasus-helikon/pull/560))

## [0.5.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.15...paigasus-helikon-providers-anthropic-v0.5.16) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.14...paigasus-helikon-providers-anthropic-v0.5.15) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.13...paigasus-helikon-providers-anthropic-v0.5.14) - 2026-12-25

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.12...paigasus-helikon-providers-anthropic-v0.5.13) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.11...paigasus-helikon-providers-anthropic-v0.5.12) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))
- *(providers)* SMA-836 let text and mixed messages join an open tool round ([#507](https://github.com/SMK1085/paigasus-helikon/pull/507))
- *(core)* SMA-967 continue a resumed run after an assistant message ([#506](https://github.com/SMK1085/paigasus-helikon/pull/506))

### Other

- *(providers)* SMA-978 record the drop_block probe for a joined thinking block ([#514](https://github.com/SMK1085/paigasus-helikon/pull/514))

### Upgrade notes

- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.5.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.10...paigasus-helikon-providers-anthropic-v0.5.11) - 2026-12-19

### Fixed

- *(core)* SMA-956 end the finalizing turn with a user message ([#501](https://github.com/SMK1085/paigasus-helikon/pull/501))

## [0.5.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.9...paigasus-helikon-providers-anthropic-v0.5.10) - 2026-12-18

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.8...paigasus-helikon-providers-anthropic-v0.5.9) - 2026-12-16

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.7...paigasus-helikon-providers-anthropic-v0.5.8) - 2026-12-14

### Fixed

- *(providers)* SMA-939 limit the read of every error body in three adapters ([#471](https://github.com/SMK1085/paigasus-helikon/pull/471))

### Fixed

- SMA-939 read an HTTP error body with a 2 s time limit and a 16 KiB size limit, also for a 5xx. Before, a stalled or large body held the call. If the read stops, the error comes from the status. The text of `Rejected`, `QuotaExceeded` or `Other` names the reason: `timeout`, `too_large` or `read_error`. No body text reaches a log line. A late body adds up to 2 s to each attempt. A 429 with a type that the adapter does not know now gives `RateLimited`. A 402 with no type now gives `QuotaExceeded`.

### Upgrade notes

- SMA-939: a body of more than 16 KiB, or one that takes more than 2 s, loses its message and its type. A `billing_error` then gives the result of the status. `RetryingModel` retries it at a 429 and at a 5xx that gives `Unavailable`. A 400 with a long "prompt is too long" message gives `Rejected`, not `ContextLengthExceeded`.
- SMA-939: a body read that failed gave an empty message. The text now names the status and the reason. The variant does not change, except for a 429 or a 402.
- SMA-939: a 429 with no known `error.type` gave `Other`. It now gives `RateLimited`, and `RetryingModel` retries it. A 402 with no `error.type` gave `Other`. It now gives `QuotaExceeded`. A 402 with a type keeps its result.
- SMA-939: a body that was too large or late gave its text in the error. The error now holds the status and the reason only.
- SMA-939: a 400 forced-choice rejection whose body is not read does not start the fallback to native output. The caller gets `Rejected`, and the handle does not record the rejection.

## [0.5.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.6...paigasus-helikon-providers-anthropic-v0.5.7) - 2026-12-13

### Fixed

- *(providers)* SMA-848 use native structured output on anthropic and close native output schemas on anthropic and bedrock ([#464](https://github.com/SMK1085/paigasus-helikon/pull/464))
- *(providers)* SMA-914 map account-limit errors to quota exceeded and stop retrying them ([#465](https://github.com/SMK1085/paigasus-helikon/pull/465))

### Fixed

- SMA-914 the error type `billing_error` now gives `ModelError::QuotaExceeded` at any HTTP status and in a stream. A 400 `invalid_request_error` with "credit balance is too low" or "reached your specified API usage limits" also gives `QuotaExceeded`. `RetryingModel` does not retry it, and the `retry-after` value is dropped.

### Upgrade notes

- A `billing_error` at HTTP 500 to 504 or 529 gave `Unavailable`, and `RetryingModel` retried it. It now gives `QuotaExceeded`, and `RetryingModel` does not retry it. The type check runs first, at any status.
- A `billing_error` at HTTP 400, 401, 403, 404 or 413 gave `Rejected`. It now gives `QuotaExceeded`.
- A 429 `billing_error` gave `RateLimited`. It now gives `QuotaExceeded`. Match `QuotaExceeded` in your code.
- A 402 `billing_error` gave `Other`. It now gives `QuotaExceeded`. Match `QuotaExceeded` in your code.
- An in-stream `billing_error` gave `Transport`. It now gives `QuotaExceeded`. Match `QuotaExceeded` in your code.
- A 400 "credit balance is too low" gave `Rejected`. It now gives `QuotaExceeded`. Match `QuotaExceeded` in your code.
- A 400 "reached your specified API usage limits" gave `Rejected`. It now gives `QuotaExceeded`. Match `QuotaExceeded` in your code.

## [0.5.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.5...paigasus-helikon-providers-anthropic-v0.5.6) - 2026-12-08

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.4...paigasus-helikon-providers-anthropic-v0.5.5) - 2026-12-07

### Other

- *(providers-anthropic)* SMA-882 add a live cache check across three runs with thinking ([#454](https://github.com/SMK1085/paigasus-helikon/pull/454))

## [0.5.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.3...paigasus-helikon-providers-anthropic-v0.5.4) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.5.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.2...paigasus-helikon-providers-anthropic-v0.5.3) - 2026-12-06

### Fixed

- *(providers)* SMA-865 give {} for a blank structured-output call in anthropic and bedrock ([#440](https://github.com/SMK1085/paigasus-helikon/pull/440))

### Other

- *(providers)* SMA-564 give finish() one shape rule across the stream translators ([#441](https://github.com/SMK1085/paigasus-helikon/pull/441))

## [0.5.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.1...paigasus-helikon-providers-anthropic-v0.5.2) - 2026-12-05

### Fixed

- *(providers)* SMA-891 give no stream error after the terminal event in anthropic and bedrock ([#435](https://github.com/SMK1085/paigasus-helikon/pull/435))

### Other

- *(providers-anthropic)* SMA-879 record that every probed anthropic tool call ended with tool_use ([#433](https://github.com/SMK1085/paigasus-helikon/pull/433))

## [0.5.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.5.0...paigasus-helikon-providers-anthropic-v0.5.1) - 2026-12-04

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.5.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.4.4...paigasus-helikon-providers-anthropic-v0.5.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Upgrade notes

Breaking release, 0.5.0. Requires paigasus-helikon-core 0.9.

- `input_tokens` now includes cache reads and cache writes. Before, it did not. Code that added `cached_input_tokens` to `input_tokens` now counts them twice.
- The adapter reports cache writes in `cache_creation_input_tokens`.
- `ModelSettings.cache` (a `CacheHint`) replaces `CacheStrategy` for one request.

## [0.4.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.4.3...paigasus-helikon-providers-anthropic-v0.4.4) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.4.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.4.2...paigasus-helikon-providers-anthropic-v0.4.3) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.4.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.4.1...paigasus-helikon-providers-anthropic-v0.4.2) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.4.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.4.0...paigasus-helikon-providers-anthropic-v0.4.1) - 2026-11-28

### Fixed

- *(core)* SMA-864 do not run tool calls from a cut or filtered model turn ([#406](https://github.com/SMK1085/paigasus-helikon/pull/406))

### Upgrade notes

- `model_context_window_exceeded` now maps to `FinishReason::Length` (was `Other`). A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`.

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.3.6...paigasus-helikon-providers-anthropic-v0.4.0) - 2026-11-27

### Added

- *(providers-anthropic)* [**breaking**] SMA-868 add a `rustls-no-provider` feature and map http 4xx to `Rejected`
- The features `rustls-aws-lc` and `rustls-no-provider`. `rustls-aws-lc` is the default feature and uses the aws-lc rustls provider, as before. With `rustls-no-provider`, the crate has no rustls provider. The host must install a rustls `CryptoProvider` as the process default before `build()`, or pass its own client with `http_client(...)`.
- `BuildError::NoCryptoProvider`, `BuildError::HttpClient` and `BuildError::InvalidAuthCredential`.
- The client that `build()` makes always uses the rustls backend.

### Fixed

- *(providers)* add rows for the current claude 5 models and fix the haiku 4.5 facts ([#403](https://github.com/SMK1085/paigasus-helikon/pull/403))
- The API key is redacted in the `Debug` text, and the client sends it as a sensitive header.
- A bad API key fails at `build()` with `BuildError::InvalidAuthCredential`. Before, it caused a panic in `invoke()`.

### Upgrade notes

- **Breaking:** an HTTP 401 or 403 now gives `ModelError::Rejected`, not `Refused`. Code that matches `Refused` for an auth failure must match `Rejected { status: 401 | 403, .. }`.
- **Breaking:** an HTTP 400, 404 or 413 now gives `Rejected`, not `Other`. An HTTP 429 with `billing_error` now gives `RateLimited` with the `retry-after` value, not `Other`.
- An HTTP 402, 409 or 422 with an auth error type (`authentication_error` or `permission_error`) now gives `ModelError::Other` (before: `Refused`).
- `BuildError` has three new variants. It is `#[non_exhaustive]`, so a `match` with a wildcard arm still compiles.
- **Breaking:** the new default feature `rustls-aws-lc` selects the TLS backend. With `default-features = false`, the crate selects no TLS backend. Enable `rustls-aws-lc` or `rustls-no-provider`.
- `claude-fable-5-2`, `claude-fable-5-1`, `claude-fable-5`, `claude-opus-5-5`, `claude-opus-5`, `claude-opus-4-8`, `claude-sonnet-5-5` and `claude-sonnet-5` now report streaming, tools, parallel tool calls, structured output, vision, reasoning and prompt caching. Their default `max_tokens` goes from 4096 to 32768. To keep a lower limit, set `max_output_tokens` per request.
- `claude-haiku-4-5` now reports reasoning.
- Claude Opus 4.1 is retired. A `claude-opus-4-1` id now reports the conservative capability set, with a default `max_tokens` of 4096.
- Requires `paigasus-helikon-core` 0.8.4.

## [0.3.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.3.5...paigasus-helikon-providers-anthropic-v0.3.6) - 2026-11-26

### Fixed

- *(providers)* SMA-863 emit a tool call delta for a tool call with no input delta ([#402](https://github.com/SMK1085/paigasus-helikon/pull/402))
- *(providers)* SMA-850 replace the retired claude 3.x model ids ([#399](https://github.com/SMK1085/paigasus-helikon/pull/399))

### Upgrade notes

- Claude 3.x models are not supported. A `claude-3-*` id now reports the conservative capability set (streaming and tools). For a `claude-3-5-*` id, the default `max_tokens` drops from 8192 to 4096. Claude 3 ids already had 4096. If you still call such a model, set `max_output_tokens` per request and `.with_capabilities()` on the builder, or stay on 0.3.5.
- `claude-haiku-5-5` now reports streaming, tools, parallel tool calls, structured output, vision, reasoning and prompt caching, with a default `max_tokens` of 32768.

## [0.3.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.3.4...paigasus-helikon-providers-anthropic-v0.3.5) - 2026-11-22

### Fixed

- *(providers)* SMA-854 send each anthropic text block at its own position ([#393](https://github.com/SMK1085/paigasus-helikon/pull/393))

## [0.3.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.3.3...paigasus-helikon-providers-anthropic-v0.3.4) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.3.2...paigasus-helikon-providers-anthropic-v0.3.3) - 2026-11-22

### Other

- *(providers)* SMA-845 state the provenance of wire-format fixtures ([#384](https://github.com/SMK1085/paigasus-helikon/pull/384))

## [0.3.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.3.1...paigasus-helikon-providers-anthropic-v0.3.2) - 2026-11-22

### Added

- *(providers)* SMA-840 round trip anthropic thinking signatures and add effort ([#387](https://github.com/SMK1085/paigasus-helikon/pull/387))

## [0.3.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.3.0...paigasus-helikon-providers-anthropic-v0.3.1) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.2.0...paigasus-helikon-providers-anthropic-v0.3.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Fixed

- *(providers)* SMA-827 round trip gemini thought signatures through a provider data part ([#373](https://github.com/SMK1085/paigasus-helikon/pull/373))

### Upgrade notes

- Requires `paigasus-helikon-core` 0.8 (`ToolDef` is now `#[non_exhaustive]`; see the core CHANGELOG).
- If a tool declares an `anthropic` provider tool type, the adapter now sends the typed entry, for example `{"type": "memory_20250818", "name": "memory"}`, with no description and no input schema. To send the generic schema instead, call `native_tool_types(false)` on the builder.

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.30...paigasus-helikon-providers-anthropic-v0.2.0) - 2026-11-21

### Breaking changes

- This version replaces `0.1.29` and `0.1.30`. These versions require `paigasus-helikon-core` 0.7, but they were released as patches, so `cargo update` gave them to users who stay on core 0.6. Both versions are yanked. The content of this version is the same as `0.1.30`.
- This version requires `paigasus-helikon-core` 0.7. If you stay on core 0.6, use `0.1.28`, the last version for core 0.6. A requirement cannot select a version below its minimum, so if your requirement is higher than `0.1.28` (for example a requirement that `cargo add` wrote for a yanked version), change it to `"0.1.28"` first, then run `cargo update`.
- If you already use core 0.7, change your requirement on `paigasus-helikon-providers-anthropic` to `"0.2"`. If you do not, and your requirement allows the core 0.6 versions (for example `"0.1"`), `cargo update` moves you back to the core 0.6 build after the yank, and your build has two copies of core.

## [0.1.30](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.29...paigasus-helikon-providers-anthropic-v0.1.30) - 2026-11-20

### Fixed

- *(providers)* SMA-834 let tool-use-only assistant messages join an open anthropic round ([#368](https://github.com/SMK1085/paigasus-helikon/pull/368))

## [0.1.29](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.28...paigasus-helikon-providers-anthropic-v0.1.29) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.28](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.27...paigasus-helikon-providers-anthropic-v0.1.28) - 2026-11-20

### Fixed

- *(providers-anthropic)* SMA-819 drop empty text blocks and keep tool rounds in order ([#353](https://github.com/SMK1085/paigasus-helikon/pull/353))

## [0.1.27](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.26...paigasus-helikon-providers-anthropic-v0.1.27) - 2026-11-20

### Added

- *(core)* SMA-804 add a turn-boundary checkpoint to runcontext ([#346](https://github.com/SMK1085/paigasus-helikon/pull/346))

## [0.1.26](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.25...paigasus-helikon-providers-anthropic-v0.1.26) - 2026-11-12

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.25](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.24...paigasus-helikon-providers-anthropic-v0.1.25) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.24](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.23...paigasus-helikon-providers-anthropic-v0.1.24) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.23](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.22...paigasus-helikon-providers-anthropic-v0.1.23) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.22](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.21...paigasus-helikon-providers-anthropic-v0.1.22) - 2026-08-17

### Fixed

- *(providers-anthropic)* SMA-531 emit finish when a stream body ends before message_stop ([#200](https://github.com/SMK1085/paigasus-helikon/pull/200))

## [0.1.21](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.20...paigasus-helikon-providers-anthropic-v0.1.21) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.20](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.19...paigasus-helikon-providers-anthropic-v0.1.20) - 2026-08-14

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.19](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.18...paigasus-helikon-providers-anthropic-v0.1.19) - 2026-07-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.17...paigasus-helikon-providers-anthropic-v0.1.18) - 2026-07-07

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.16...paigasus-helikon-providers-anthropic-v0.1.17) - 2026-06-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.15...paigasus-helikon-providers-anthropic-v0.1.16) - 2026-06-21

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.14...paigasus-helikon-providers-anthropic-v0.1.15) - 2026-06-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.13...paigasus-helikon-providers-anthropic-v0.1.14) - 2026-06-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.12...paigasus-helikon-providers-anthropic-v0.1.13) - 2026-06-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.11...paigasus-helikon-providers-anthropic-v0.1.12) - 2026-06-17

### Added

- *(runtime-tokio)* SMA-393 add RetryingModel retry decorator for transient errors ([#97](https://github.com/SMK1085/paigasus-helikon/pull/97))

## [0.1.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.10...paigasus-helikon-providers-anthropic-v0.1.11) - 2026-06-16

### Other

- *(repo)* SMA-424 refresh crate READMEs to match the shipped surface ([#93](https://github.com/SMK1085/paigasus-helikon/pull/93))

## [0.1.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.9...paigasus-helikon-providers-anthropic-v0.1.10) - 2026-06-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.8...paigasus-helikon-providers-anthropic-v0.1.9) - 2026-06-15

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.7...paigasus-helikon-providers-anthropic-v0.1.8) - 2026-06-14

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.6...paigasus-helikon-providers-anthropic-v0.1.7) - 2026-06-08

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.5...paigasus-helikon-providers-anthropic-v0.1.6) - 2026-06-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.4...paigasus-helikon-providers-anthropic-v0.1.5) - 2026-06-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.3...paigasus-helikon-providers-anthropic-v0.1.4) - 2026-06-01

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.2...paigasus-helikon-providers-anthropic-v0.1.3) - 2026-05-31

### Added

- *(core)* SMA-322 emit opentelemetry genai-semconv spans ([#51](https://github.com/SMK1085/paigasus-helikon/pull/51))

## [0.1.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.1...paigasus-helikon-providers-anthropic-v0.1.2) - 2026-05-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-anthropic-v0.1.0...paigasus-helikon-providers-anthropic-v0.1.1) - 2026-05-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-providers-anthropic-v0.1.0) - 2026-05-26

### Added

- *(providers-anthropic)* SMA-317 add Anthropic provider with streaming, tools, caching ([#33](https://github.com/SMK1085/paigasus-helikon/pull/33))
- *(providers)* SMA-304 add openai and anthropic provider stubs

### Other

- release v0.0.0 ([#6](https://github.com/SMK1085/paigasus-helikon/pull/6))
- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))

## [0.0.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-providers-anthropic-v0.0.0) - 2026-05-17

### Added

- *(providers)* SMA-304 add openai and anthropic provider stubs

### Other

- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
