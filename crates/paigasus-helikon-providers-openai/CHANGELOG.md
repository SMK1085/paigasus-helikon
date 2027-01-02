# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.21](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.20...paigasus-helikon-providers-openai-v0.6.21) - 2027-01-02

### Fixed

- *(providers)* SMA-1170 keep the base url out of provider errors and debug output ([#580](https://github.com/SMK1085/paigasus-helikon/pull/580))

### Upgrade notes

- `BuildError::InvalidBaseUrl` now carries the parse failure and no part of the rejected URL. Before, it carried the URL with only the user name and password removed. The `Debug` output of `OpenAiModelBuilder` now shows a base URL as `<redacted>`. The `Debug` output of `OpenAiModel` now shows a base URL other than the default as `<redacted>`. A `Transport` error from a failed request now holds no URL and names the kind of failure. This replaces the base-URL note of 0.6.13, which removed only the user name and password.

## [0.6.20](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.19...paigasus-helikon-providers-openai-v0.6.20) - 2026-12-31

### Added

- *(providers-openai)* SMA-981 add a reasoning effort option and the current models ([#563](https://github.com/SMK1085/paigasus-helikon/pull/563))

## [0.6.19](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.18...paigasus-helikon-providers-openai-v0.6.19) - 2026-12-29

### Added

- *(facade)* SMA-1055 name the framework and its version with markers ([#558](https://github.com/SMK1085/paigasus-helikon/pull/558))

### Fixed

- *(providers)* SMA-1115 do not panic on a byte order mark at the start of a stream ([#560](https://github.com/SMK1085/paigasus-helikon/pull/560))
- *(providers)* SMA-898 complete a turn when the body is cut after the last data chunk ([#557](https://github.com/SMK1085/paigasus-helikon/pull/557))

## [0.6.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.17...paigasus-helikon-providers-openai-v0.6.18) - 2026-12-28

### Fixed

- *(providers-openai)* SMA-957 refuse a tool call whose item did not complete ([#546](https://github.com/SMK1085/paigasus-helikon/pull/546))

### Fixed

- SMA-957 end a `completed` response with `FinishReason::Length` when a tool call item ends with status `incomplete` or `in_progress`, so the loop runs no tool call of that turn.

### Upgrade notes

- SMA-957: a `response.completed` turn with status `completed` and a tool call whose item ends `incomplete` or `in_progress` now gives `Finish(Length)`. Before, it gave `ToolCalls` or `Stop`.
- SMA-957: such a call now always gives a `ToolCallDelta`. Before, a call that streamed no arguments was dropped, and the run could end as a success. The arguments can be cut JSON. This is also true for a `response.completed` turn with any other response status. Its finish reason does not change.
- SMA-957: such a turn now fails with `AgentError::ToolCallsNotRun`, also when the other calls of the turn are complete, and also when the arguments do not parse. On the Temporal runtime it fails with `AgentError::Other` and the same text, when the arguments parse. An agent with `ToolChoice::None` or with no tools now gets `ToolCallsNotRun` for such a turn, not `ToolCallsForbidden` or `ToolCallsWithoutTools`. A finalizing turn for an output type is different. If its tool call arguments parse, the loop can send one repair turn, and the run can complete. A tool call on the repair turn fails the run with `AgentError::InvalidStructuredOutput`, if its arguments parse. See "agent-loop" in the book.
- SMA-957: an OpenAI-compatible server (`base_url`) that sends only a status other than `completed` when an item ends now fails each turn that has a tool call.
- SMA-957: the status is on the WARN target `paigasus::openai::responses`.

## [0.6.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.16...paigasus-helikon-providers-openai-v0.6.17) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.6.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.15...paigasus-helikon-providers-openai-v0.6.16) - 2026-12-26

### Added

- *(providers-openai)* SMA-983 add store and send reasoning items back ([#538](https://github.com/SMK1085/paigasus-helikon/pull/538))

## [0.6.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.14...paigasus-helikon-providers-openai-v0.6.15) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.6.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.13...paigasus-helikon-providers-openai-v0.6.14) - 2026-12-25

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio

## [0.6.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.12...paigasus-helikon-providers-openai-v0.6.13) - 2026-12-24

### Fixed

- *(providers-openai)* in-band api_error rule, tolerant 4xx read, provider name, url redaction ([#530](https://github.com/SMK1085/paigasus-helikon/pull/530))

### Upgrade notes

- An HTTP answer with the error type `api_error` now maps by its status. Before, a status such as 405, 408, 409 or 422 gave `ModelError::Unavailable`, and `RetryingModel` retried it. It now gives `Other`, and `RetryingModel` does not retry it. An error inside a stream with this type still gives `Unavailable`. This replaces the `api_error` note of 0.6.12 for HTTP answers.
- A 4xx error object with an integer `code` or with no `message` now maps by its fields. Before, a status other than 401, 402, 403 and 429 read such an object as malformed. It can now give `ContextLengthExceeded`, `QuotaExceeded`, `Refused`, `Rejected` with the error type, or `Other` with the server message. With no `message`, the error text names the status and says that the object has no message.
- `OpenAiModelBuilder::provider_name` sets the name that `Model::provider` returns, and that traces record as `gen_ai.provider.name`. The default is `"openai"`.
- The user name and password of a `base_url` now show as `<redacted>` in the `Debug` output of the builder and the model, in `BuildError::InvalidBaseUrl` and in the text of a `Transport` error.

## [0.6.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.11...paigasus-helikon-providers-openai-v0.6.12) - 2026-12-24

### Fixed

- *(providers-openai)* SMA-1028 align error classes, add max_completion_tokens, redact builder debug ([#528](https://github.com/SMK1085/paigasus-helikon/pull/528))

### Upgrade notes

- SMA-1028: an HTTP 401 or 403 now gives `ModelError::Rejected`. Before, it gave `Refused`. A `match` on `Refused` for bad credentials must also read `Rejected`.
- SMA-1028: an HTTP 400, 404 or 413 now gives `ModelError::Rejected`. Before, it gave `Other`.
- SMA-1028: `RetryingModel` does not retry `Rejected`. The account-limit, context-length and content-filter results do not change. An error inside a stream keeps `Refused` or `Other` for these codes.
- SMA-1028: an error with the type `api_error` that none of these rules matches now gives `Unavailable`, and `RetryingModel` retries it.

## [0.6.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.10...paigasus-helikon-providers-openai-v0.6.11) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))

### Upgrade notes

- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.6.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.9...paigasus-helikon-providers-openai-v0.6.10) - 2026-12-21

### Fixed

- *(providers-openai)* SMA-962 move examples, docs and cli off the retired openai models ([#508](https://github.com/SMK1085/paigasus-helikon/pull/508))

### Upgrade notes

- SMA-962: `capabilities()` for the retired ids `gpt-5`, `o1`, `o1-mini`, `o3`, `o3-mini` and `gpt-3.5-turbo` now returns the conservative defaults.
- SMA-962: `OpenAiModel::chat("gpt-6-…")` no longer reports `tools` or parallel tool calls. With this adapter, GPT-6 models need the Responses API for tool calls. Use `OpenAiModel::responses(id)`.

## [0.6.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.8...paigasus-helikon-providers-openai-v0.6.9) - 2026-12-19

### Fixed

- *(providers-openai)* SMA-968 send assistant text to responses as a string ([#503](https://github.com/SMK1085/paigasus-helikon/pull/503))
- *(core)* SMA-956 end the finalizing turn with a user message ([#501](https://github.com/SMK1085/paigasus-helikon/pull/501))

### Upgrade notes

- SMA-968: `OpenAiModel::responses` now accepts a history that holds an assistant text. Before, each such request failed with `data did not match any variant of untagged enum InputItem` and did not reach OpenAI. This stopped the second turn of a session and the finalizing turn of an agent with an output type.
- SMA-968: the Responses backend sends an assistant text as one string. It joins more than one text part with a newline, as the Chat backend does. It sends no message for an empty text.

## [0.6.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.7...paigasus-helikon-providers-openai-v0.6.8) - 2026-12-18

### Fixed

- *(providers-openai)* SMA-945 refuse the tool calls of a completed response with an odd status ([#491](https://github.com/SMK1085/paigasus-helikon/pull/491))

### Fixed

- SMA-945 map `response.completed` with a status other than `completed` to `FinishReason::Length` (or `ContentFilter` for status `incomplete` with reason `content_filter`), so a response that did not end normally never runs its tool calls.

### Upgrade notes

- SMA-945: `response.completed` with status `failed`, `cancelled`, `queued` or `in_progress` now gives `Finish(Length)`. Before, it gave `Other(status)`. With status `incomplete`, it now uses the `response.incomplete` rule: `ContentFilter` for reason `content_filter`, else `Length`.
- SMA-945: such a turn with a tool call now fails with `AgentError::ToolCallsNotRun`. On the Temporal runtime it fails with `AgentError::Other` and the same text, when the tool call arguments parse. An agent with `ToolChoice::None` or with no tools now gets `ToolCallsNotRun` for such a turn, not `ToolCallsForbidden` or `ToolCallsWithoutTools`.
- SMA-945: an OpenAI-compatible server (`base_url`) that sends `response.completed` with a status other than `completed` now fails each turn that has a tool call.
- SMA-945: the raw status is on the WARN target `paigasus::openai::responses`.

## [0.6.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.6...paigasus-helikon-providers-openai-v0.6.7) - 2026-12-16

### Fixed

- *(providers-openai)* SMA-880 refuse the tool calls of every incomplete response ([#477](https://github.com/SMK1085/paigasus-helikon/pull/477))

### Fixed

- SMA-880 map every `response.incomplete` reason except `content_filter` to `FinishReason::Length`, so a turn that the model cut off never runs its partial tool calls.

### Upgrade notes

- SMA-880: `response.incomplete` with a reason other than `max_output_tokens` and `content_filter`, or with no reason, now gives `Finish(Length)`. Before, it gave `Other(..)`, or `ToolCalls` or `Stop` for a null reason with status `completed`.
- SMA-880: such a turn with a tool call now fails with `AgentError::ToolCallsNotRun`. On the Temporal runtime it fails with `AgentError::Other` and the same text.
- SMA-880: the raw reason is on the WARN target `paigasus::openai::responses`.

## [0.6.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.5...paigasus-helikon-providers-openai-v0.6.6) - 2026-12-14

### Fixed

- *(providers)* SMA-939 limit the read of every error body in three adapters ([#471](https://github.com/SMK1085/paigasus-helikon/pull/471))

## [0.6.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.4...paigasus-helikon-providers-openai-v0.6.5) - 2026-12-13

### Fixed

- *(providers-openai)* SMA-916 limit the read of every error body ([#468](https://github.com/SMK1085/paigasus-helikon/pull/468))

### Fixed

- SMA-916 read the body of every HTTP error status except 5xx with a 2 s time limit and a 16 KiB size limit. Before, a stalled or large body of a 400, 401, 403 or similar status held the call. If the read stops, the error comes from the status. A 401 or 403 gives `Refused`. A 429 and a 402 do not change. Any other status gives `Other`. The text of `Refused` and `Other` names the reason: `timeout`, `too_large` or `read_error`. No body text reaches a log line. A late body adds up to 2 s to each attempt.

### Upgrade notes

- SMA-916: a body read that fails gave `Transport`, and `RetryingModel` retried it. It now gives the error of the status, and `RetryingModel` retries only a 429. A 408, 409 or 425 with a failed body read loses a retry that could succeed.
- SMA-916: a body of more than 16 KiB, or one that takes more than 2 s, loses its message and its code. A 400 with `context_length_exceeded`, `content_filter` or an account-limit code then gives `Other`.
- SMA-916: a 401 or 403 with no `error` object gave `Other`. It now gives `Refused`. A 401 or 403 with an integer `code` now gives the result of the classifier, and not `Other`.

## [0.6.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.3...paigasus-helikon-providers-openai-v0.6.4) - 2026-12-13

### Fixed

- *(providers)* SMA-914 map account-limit errors to quota exceeded and stop retrying them ([#465](https://github.com/SMK1085/paigasus-helikon/pull/465))
- *(providers)* SMA-902 map in-band stream errors to their api error type ([#461](https://github.com/SMK1085/paigasus-helikon/pull/461))

### Fixed

- SMA-902 map an in-band Chat stream error, a Responses `error` event and a Responses `response.failed` event to the `ModelError` variant of the same HTTP error code. Their `Other` text starts with `openai stream error` and holds the server message. The WARN line of a Responses `error` event no longer holds the message or the code. A non-object `"error"` key on a Chat chunk no longer fails the turn.
- SMA-914 map the account-limit codes `insufficient_quota`, `billing_not_active` and `billing_hard_limit_reached` to `ModelError::QuotaExceeded`. This applies on the HTTP path and on the Chat and Responses stream paths. The crate matches the code in `code` or in `type`. HTTP 402 also gives `QuotaExceeded`. `RetryingModel` does not retry this error. Before, a quota error gave `RateLimited` and `RetryingModel` retried it.
- SMA-914 read the body of an HTTP 429 or 402 response. The crate reads up to 16 KiB for up to 2 s. If the body is late, too large or fails to read, a 429 gives `RateLimited`, as before, and a 402 gives `QuotaExceeded`. A late body adds up to 2 s to each attempt. No body text reaches a log line.

### Upgrade notes

- SMA-914: if your code matches `ModelError::RateLimited` to find a quota error, match `ModelError::QuotaExceeded` now. The same applies to code that matches `Other` for `billing_hard_limit_reached` or for HTTP 402.
- SMA-914: an in-stream `billing_not_active` gave `Other`. It now gives `QuotaExceeded`.
- SMA-914: through a LiteLLM `base_url`, an upstream quota error gives `RateLimited` for an HTTP 429 and `Unavailable` for an in-stream error. `RetryingModel` retries both. For a LiteLLM proxy, use `paigasus-helikon-providers-litellm`.

## [0.6.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.2...paigasus-helikon-providers-openai-v0.6.3) - 2026-12-08

### Other

- *(providers)* SMA-906 correct the tracing cause text and harden the openai and litellm captures ([#456](https://github.com/SMK1085/paigasus-helikon/pull/456))

## [0.6.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.1...paigasus-helikon-providers-openai-v0.6.2) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.6.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.6.0...paigasus-helikon-providers-openai-v0.6.1) - 2026-12-07

### Fixed

- *(providers-openai)* SMA-897 compile with the async-openai middleware feature ([#447](https://github.com/SMK1085/paigasus-helikon/pull/447))
- *(providers-openai)* SMA-901 ignore unread output items and fields in the responses stream ([#446](https://github.com/SMK1085/paigasus-helikon/pull/446))

## [0.6.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.5.1...paigasus-helikon-providers-openai-v0.6.0) - 2026-12-06

### Fixed

- *(providers-openai)* SMA-896 drop an unparseable responses event of a type the crate does not read ([#445](https://github.com/SMK1085/paigasus-helikon/pull/445))
- *(providers-openai)* [**breaking**] SMA-893 read the sse streams without async-openai so no raw payload is logged ([#444](https://github.com/SMK1085/paigasus-helikon/pull/444))
- *(providers-openai)* SMA-894 give no stream item after a cancel inside one batch ([#442](https://github.com/SMK1085/paigasus-helikon/pull/442))
- *(providers-openai)* SMA-892 give no responses stream item after the terminal event ([#438](https://github.com/SMK1085/paigasus-helikon/pull/438))
- *(providers)* map cache-write tokens in the litellm and openai chat backends ([#436](https://github.com/SMK1085/paigasus-helikon/pull/436))

### Other

- *(providers)* SMA-564 give finish() one shape rule across the stream translators ([#441](https://github.com/SMK1085/paigasus-helikon/pull/441))

### Changed

- **Breaking:** The crate no longer retries a failed request. In 0.5.x and before, async-openai retried 429, 5xx and connect errors up to 3 times inside the client. Now the first failure reaches you. HTTP 429 gives `RateLimited` (with the `Retry-After` value when the server sends whole seconds). Every HTTP 5xx status gives `Unavailable`. Wrap the model in `RetryingModel` to retry these errors.
- HTTP 500, 501 and 505 and above now give `Unavailable` instead of `Other`. The text of a transport error in the middle of a stream no longer has the `EventStream error:` prefix.

### Fixed

- OpenAI Responses: an output item, a `response` field or a function-call `caller` that this crate does not read no longer fails the turn. A new item type, or a new value in a field that this crate does not read, no longer fails it. A malformed `function_call` item still fails the turn. One WARN line for each stream lists the item types that are not known.
- OpenAI Responses: an SSE event of an event type that this crate does not read is dropped when it does not parse, so a new event type from OpenAI no longer fails the turn. A malformed event of a type that the crate reads still fails it. A stream that dropped such an event and ends with no terminal event gives `ModelError::Other`. The end-of-stream error has its own text, without the `malformed openai stream event:` prefix. One WARN line for each stream lists the dropped types.
- An unparseable SSE stream event no longer puts its raw payload into a log line or an error text. Before, async-openai logged the full event at ERROR. An unparseable event that fails the turn now gives `ModelError::Other` with the prefix `malformed openai stream event:`. The error text holds only the event type (Responses API) and the field path, each limited to a safe pattern. For the Responses API, some events are dropped and give no error. See the previous bullet for these exceptions.
- An HTTP 429 gives `RateLimited` for any response body, also for an empty or non-JSON body.
- Map `prompt_tokens_details.cache_write_tokens` to the cache-write count in `Usage` for Chat Completions. Before, the count was always `None`.

## [0.5.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.5.0...paigasus-helikon-providers-openai-v0.5.1) - 2026-12-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.5.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.9...paigasus-helikon-providers-openai-v0.5.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Upgrade notes

Requires paigasus-helikon-core 0.9. No change to this crate's API.

## [0.4.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.8...paigasus-helikon-providers-openai-v0.4.9) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.7...paigasus-helikon-providers-openai-v0.4.8) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.6...paigasus-helikon-providers-openai-v0.4.7) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.5...paigasus-helikon-providers-openai-v0.4.6) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.4...paigasus-helikon-providers-openai-v0.4.5) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.3...paigasus-helikon-providers-openai-v0.4.4) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.2...paigasus-helikon-providers-openai-v0.4.3) - 2026-11-22

### Other

- *(providers)* SMA-845 state the provenance of wire-format fixtures ([#384](https://github.com/SMK1085/paigasus-helikon/pull/384))

## [0.4.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.1...paigasus-helikon-providers-openai-v0.4.2) - 2026-11-21

### Other

- *(providers)* SMA-585 drop the done sentinel from responses fixtures ([#381](https://github.com/SMK1085/paigasus-helikon/pull/381))

## [0.4.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.4.0...paigasus-helikon-providers-openai-v0.4.1) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.3.0...paigasus-helikon-providers-openai-v0.4.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Fixed

- *(providers)* SMA-827 round trip gemini thought signatures through a provider data part ([#373](https://github.com/SMK1085/paigasus-helikon/pull/373))

### Upgrade notes

- Requires `paigasus-helikon-core` 0.8 (`ToolDef` is now `#[non_exhaustive]`; see the core CHANGELOG).

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.34...paigasus-helikon-providers-openai-v0.3.0) - 2026-11-21

### Breaking changes

- This version replaces `0.2.34`. Version `0.2.34` requires `paigasus-helikon-core` 0.7, but it was released as a patch, so `cargo update` gave it to users who stay on core 0.6. Version `0.2.34` is yanked. The content of this version is the same as `0.2.34`.
- This version requires `paigasus-helikon-core` 0.7. If you stay on core 0.6, use `0.2.33`, the last version for core 0.6. A requirement cannot select a version below its minimum, so if your requirement is higher than `0.2.33` (for example a requirement that `cargo add` wrote for a yanked version), change it to `"0.2.33"` first, then run `cargo update`.
- If you already use core 0.7, change your requirement on `paigasus-helikon-providers-openai` to `"0.3"`. If you do not, and your requirement allows the core 0.6 versions (for example `"0.2"`), `cargo update` moves you back to the core 0.6 build after the yank, and your build has two copies of core.

## [0.2.34](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.33...paigasus-helikon-providers-openai-v0.2.34) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.33](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.32...paigasus-helikon-providers-openai-v0.2.33) - 2026-11-20

### Added

- *(core)* SMA-804 add a turn-boundary checkpoint to runcontext ([#346](https://github.com/SMK1085/paigasus-helikon/pull/346))

## [0.2.32](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.31...paigasus-helikon-providers-openai-v0.2.32) - 2026-11-12

### Other

- update Cargo.toml dependencies

## [0.2.31](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.30...paigasus-helikon-providers-openai-v0.2.31) - 2026-09-27

### Fixed

- *(providers-openai)* SMA-617 gate responses tool-call names on the call_id ([#277](https://github.com/SMK1085/paigasus-helikon/pull/277))

## [0.2.30](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.29...paigasus-helikon-providers-openai-v0.2.30) - 2026-09-17

### Other

- *(deps)* bump async-openai and jsonschema, adapt to the 0.42 API ([#262](https://github.com/SMK1085/paigasus-helikon/pull/262))

## [0.2.29](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.28...paigasus-helikon-providers-openai-v0.2.29) - 2026-09-07

### Fixed

- *(providers)* SMA-619 stop litellm splitting a call across two call_ids ([#249](https://github.com/SMK1085/paigasus-helikon/pull/249))

## [0.2.28](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.27...paigasus-helikon-providers-openai-v0.2.28) - 2026-09-06

### Fixed

- *(providers)* SMA-616 stop litellm dropping a blank-id call's name ([#243](https://github.com/SMK1085/paigasus-helikon/pull/243))

## [0.2.27](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.26...paigasus-helikon-providers-openai-v0.2.27) - 2026-09-06

### Fixed

- *(providers-openai)* SMA-566 alias tool-call indexes onto the owning call_id ([#240](https://github.com/SMK1085/paigasus-helikon/pull/240))

## [0.2.26](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.25...paigasus-helikon-providers-openai-v0.2.26) - 2026-08-23

### Fixed

- *(providers-openai)* SMA-562 reconcile responses tool calls the translator never emitted ([#218](https://github.com/SMK1085/paigasus-helikon/pull/218))

## [0.2.25](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.24...paigasus-helikon-providers-openai-v0.2.25) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.24](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.23...paigasus-helikon-providers-openai-v0.2.24) - 2026-08-22

### Fixed

- *(providers)* SMA-533 add a cross-provider stream conformance suite and fix the responses finish reason ([#211](https://github.com/SMK1085/paigasus-helikon/pull/211))

## [0.2.23](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.22...paigasus-helikon-providers-openai-v0.2.23) - 2026-08-20

### Fixed

- *(providers)* SMA-543 route chat-translator warnings to their declared tracing target ([#209](https://github.com/SMK1085/paigasus-helikon/pull/209))
- *(providers)* SMA-550 canonicalize litellm tool-call correlation on the resolved call_id ([#208](https://github.com/SMK1085/paigasus-helikon/pull/208))

## [0.2.22](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.21...paigasus-helikon-providers-openai-v0.2.22) - 2026-08-18

### Fixed

- *(providers)* SMA-547 defer streaming tool-call names until they are complete ([#204](https://github.com/SMK1085/paigasus-helikon/pull/204))

## [0.2.21](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.20...paigasus-helikon-providers-openai-v0.2.21) - 2026-08-16

### Fixed

- *(providers-openai)* SMA-522 emit finish as the terminal stream event ([#197](https://github.com/SMK1085/paigasus-helikon/pull/197))

## [0.2.20](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.19...paigasus-helikon-providers-openai-v0.2.20) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.19](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.18...paigasus-helikon-providers-openai-v0.2.19) - 2026-08-14

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.17...paigasus-helikon-providers-openai-v0.2.18) - 2026-07-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.16...paigasus-helikon-providers-openai-v0.2.17) - 2026-07-07

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.15...paigasus-helikon-providers-openai-v0.2.16) - 2026-06-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.14...paigasus-helikon-providers-openai-v0.2.15) - 2026-06-21

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.13...paigasus-helikon-providers-openai-v0.2.14) - 2026-06-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.12...paigasus-helikon-providers-openai-v0.2.13) - 2026-06-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.11...paigasus-helikon-providers-openai-v0.2.12) - 2026-06-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.10...paigasus-helikon-providers-openai-v0.2.11) - 2026-06-17

### Added

- *(runtime-tokio)* SMA-393 add RetryingModel retry decorator for transient errors ([#97](https://github.com/SMK1085/paigasus-helikon/pull/97))

## [0.2.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.9...paigasus-helikon-providers-openai-v0.2.10) - 2026-06-16

### Other

- *(repo)* SMA-424 refresh crate READMEs to match the shipped surface ([#93](https://github.com/SMK1085/paigasus-helikon/pull/93))

## [0.2.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.8...paigasus-helikon-providers-openai-v0.2.9) - 2026-06-16

### Other

- update Cargo.toml dependencies

## [0.2.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.7...paigasus-helikon-providers-openai-v0.2.8) - 2026-06-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.6...paigasus-helikon-providers-openai-v0.2.7) - 2026-06-15

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.5...paigasus-helikon-providers-openai-v0.2.6) - 2026-06-14

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.4...paigasus-helikon-providers-openai-v0.2.5) - 2026-06-08

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.3...paigasus-helikon-providers-openai-v0.2.4) - 2026-06-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.2...paigasus-helikon-providers-openai-v0.2.3) - 2026-06-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.1...paigasus-helikon-providers-openai-v0.2.2) - 2026-06-01

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.2.0...paigasus-helikon-providers-openai-v0.2.1) - 2026-05-31

### Added

- *(core)* SMA-322 emit opentelemetry genai-semconv spans ([#51](https://github.com/SMK1085/paigasus-helikon/pull/51))

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.1.1...paigasus-helikon-providers-openai-v0.2.0) - 2026-05-29

### Added

- *(core)* [**breaking**] SMA-320 honor output_type<T> with structured validation and one-shot repair ([#43](https://github.com/SMK1085/paigasus-helikon/pull/43))

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-openai-v0.1.0...paigasus-helikon-providers-openai-v0.1.1) - 2026-05-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-providers-openai-v0.1.0) - 2026-05-26

### Added

- *(providers-openai)* SMA-316 add OpenAiModel for Chat Completions + Responses ([#30](https://github.com/SMK1085/paigasus-helikon/pull/30))
- *(providers)* SMA-304 add openai and anthropic provider stubs

### Other

- *(release)* SMA-372 escape release-plz 0.0.0 trap for providers-openai ([#31](https://github.com/SMK1085/paigasus-helikon/pull/31))
- release v0.0.0 ([#6](https://github.com/SMK1085/paigasus-helikon/pull/6))
- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))

## [0.0.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-providers-openai-v0.0.0) - 2026-05-17

### Added

- *(providers)* SMA-304 add openai and anthropic provider stubs

### Other

- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
