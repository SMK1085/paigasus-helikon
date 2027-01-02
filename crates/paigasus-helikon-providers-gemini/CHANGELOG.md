# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.17...paigasus-helikon-providers-gemini-v0.4.18) - 2027-01-02

### Fixed

- *(providers)* SMA-1170 keep the base url out of provider errors and debug output ([#580](https://github.com/SMK1085/paigasus-helikon/pull/580))

### Upgrade notes

- `BuildError::InvalidBaseUrl` now carries the parse failure and no part of the rejected URL. Before, it carried the URL as given. The `Debug` output of `GeminiModelBuilder` now shows a base URL as `<redacted>`. The `Debug` output of `GeminiModel` now shows any base URL as `<redacted>`. A `Transport` error from a failed request now holds no URL and names the kind of failure.

## [0.4.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.16...paigasus-helikon-providers-gemini-v0.4.17) - 2026-12-31

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.15...paigasus-helikon-providers-gemini-v0.4.16) - 2026-12-29

### Added

- *(facade)* SMA-1055 name the framework and its version with markers ([#558](https://github.com/SMK1085/paigasus-helikon/pull/558))

### Fixed

- *(providers)* SMA-1115 do not panic on a byte order mark at the start of a stream ([#560](https://github.com/SMK1085/paigasus-helikon/pull/560))
- *(providers)* SMA-898 complete a turn when the body is cut after the last data chunk ([#557](https://github.com/SMK1085/paigasus-helikon/pull/557))

## [0.4.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.14...paigasus-helikon-providers-gemini-v0.4.15) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.13...paigasus-helikon-providers-gemini-v0.4.14) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.12...paigasus-helikon-providers-gemini-v0.4.13) - 2026-12-25

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.11...paigasus-helikon-providers-gemini-v0.4.12) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.10...paigasus-helikon-providers-gemini-v0.4.11) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))
- *(core)* SMA-967 continue a resumed run after an assistant message ([#506](https://github.com/SMK1085/paigasus-helikon/pull/506))

### Upgrade notes

- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.4.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.9...paigasus-helikon-providers-gemini-v0.4.10) - 2026-12-19

### Fixed

- *(core)* SMA-956 end the finalizing turn with a user message ([#501](https://github.com/SMK1085/paigasus-helikon/pull/501))

## [0.4.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.8...paigasus-helikon-providers-gemini-v0.4.9) - 2026-12-18

### Fixed

- *(providers)* SMA-899 give no stream item after a cancel inside one batch in litellm and gemini ([#495](https://github.com/SMK1085/paigasus-helikon/pull/495))

## [0.4.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.7...paigasus-helikon-providers-gemini-v0.4.8) - 2026-12-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.6...paigasus-helikon-providers-gemini-v0.4.7) - 2026-12-14

### Fixed

- *(providers)* SMA-939 limit the read of every error body in three adapters ([#471](https://github.com/SMK1085/paigasus-helikon/pull/471))

### Fixed

- SMA-939 read an HTTP error body with a 2 s time limit and a 16 KiB size limit, also for a 5xx. Before, a stalled or large body held the call. If the read stops, the error comes from the status. The text of `Refused` or `Other` names the reason: `timeout`, `too_large` or `read_error`. No body text reaches a log line. A late body adds up to 2 s to each attempt. A cancel during the read ends the stream with no item.

### Upgrade notes

- SMA-939: a body of more than 16 KiB, or one that takes more than 2 s, loses its message, status and details. An error with `BILLING_DISABLED` then gives `Refused` at a 401 or 403, `RateLimited` at a 429, and `Unavailable` at a 500, 502, 503 or 504. `RetryingModel` retries the last two. A 400 with a context-length message gives `Other`, not `ContextLengthExceeded`.
- SMA-939: a body read that failed gave an empty message. The text now names the status and the reason. The variant does not change.
- SMA-939: a body that was too large or late gave its text in the error. The error now holds the status and the reason only.

## [0.4.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.5...paigasus-helikon-providers-gemini-v0.4.6) - 2026-12-13

### Fixed

- *(providers)* SMA-915 map bedrock and gemini billing errors to quota exceeded ([#469](https://github.com/SMK1085/paigasus-helikon/pull/469))

### Fixed

- Map an error with the reason `BILLING_DISABLED` to `QuotaExceeded`.
- Stop dropping an `error` object in an HTTP 200 stream. It now gives the same variant as the same error on the HTTP path.

### Upgrade notes

- Code that matched `Refused` for a billing error must now match `QuotaExceeded`.
- A stream with an `error` object after partial text now gives an `Err`. Before, it ended with no error.
- An error object without a `message` now gives its JSON text as the message. Before, the message was empty.
- An error after a `finishReason` now fails the run. No `Finish` follows it.
- `RetryingModel` now retries an in-stream 429, 500, 502, 503 or 504 if the error is the first stream item. It does not retry other 5xx codes.
- The billing error shapes are not verified on the wire.

## [0.4.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.4...paigasus-helikon-providers-gemini-v0.4.5) - 2026-12-13

### Fixed

- *(providers)* SMA-914 map account-limit errors to quota exceeded and stop retrying them ([#465](https://github.com/SMK1085/paigasus-helikon/pull/465))

## [0.4.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.3...paigasus-helikon-providers-gemini-v0.4.4) - 2026-12-08

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.2...paigasus-helikon-providers-gemini-v0.4.3) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.4.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.1...paigasus-helikon-providers-gemini-v0.4.2) - 2026-12-06

### Other

- *(providers)* SMA-564 give finish() one shape rule across the stream translators ([#441](https://github.com/SMK1085/paigasus-helikon/pull/441))

## [0.4.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.4.0...paigasus-helikon-providers-gemini-v0.4.1) - 2026-12-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.10...paigasus-helikon-providers-gemini-v0.4.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Upgrade notes

Requires paigasus-helikon-core 0.9. No change to this crate's API.

## [0.3.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.9...paigasus-helikon-providers-gemini-v0.3.10) - 2026-11-29

### Other

- *(providers)* SMA-873 record the live probes of the malformed-output stop reasons ([#414](https://github.com/SMK1085/paigasus-helikon/pull/414))

## [0.3.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.8...paigasus-helikon-providers-gemini-v0.3.9) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.7...paigasus-helikon-providers-gemini-v0.3.8) - 2026-11-28

### Fixed

- *(core)* SMA-870 fail a model turn that ends with malformed output ([#410](https://github.com/SMK1085/paigasus-helikon/pull/410))

### Upgrade notes

- `MALFORMED_FUNCTION_CALL`, `UNEXPECTED_TOOL_CALL`, `TOO_MANY_TOOL_CALLS` and `MALFORMED_RESPONSE` now map to `FinishReason::MalformedOutput` with the raw value (was `Other`).
- `MISSING_THOUGHT_SIGNATURE` stays `FinishReason::Other`.
- A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`. A turn with no tool call now fails with `AgentError::MalformedModelTurn`. Before, the loop ran the tool calls, or the run ended as a success.
- On the structured-output finalizing turn, the loop sends the repair turn instead of a failure, if the tool call arguments of the turn parse. A turn with a tool call whose arguments do not parse gets no repair: the local driver reports `AgentError::ToolCallsNotRun`, and on Temporal the `call_model` activity fails.
- On Temporal, upgrade every worker before new runs start. An old workflow worker cannot decode a `MalformedOutput` result, so the run fails with a `Payload conversion failed` error. See the `paigasus-helikon-core` 0.8.7 upgrade notes.
- Requires `paigasus-helikon-core` 0.8.7.

## [0.3.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.6...paigasus-helikon-providers-gemini-v0.3.7) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.5...paigasus-helikon-providers-gemini-v0.3.6) - 2026-11-28

### Fixed

- *(core)* SMA-864 do not run tool calls from a cut or filtered model turn ([#406](https://github.com/SMK1085/paigasus-helikon/pull/406))

### Upgrade notes

- `CONTINUATION` now maps to `FinishReason::Length` (was `Other`). A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`.
- `IMAGE_SAFETY` now maps to `FinishReason::ContentFilter` (was `Other`). A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`.
- `IMAGE_PROHIBITED_CONTENT` now maps to `FinishReason::ContentFilter` (was `Other`). A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`.
- `IMAGE_RECITATION` now maps to `FinishReason::ContentFilter` (was `Other`). A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`.
- `ESCALATION` now maps to `FinishReason::ContentFilter` (was `Other`). A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`.

## [0.3.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.4...paigasus-helikon-providers-gemini-v0.3.5) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.3...paigasus-helikon-providers-gemini-v0.3.4) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.2...paigasus-helikon-providers-gemini-v0.3.3) - 2026-11-22

### Other

- *(providers)* SMA-845 state the provenance of wire-format fixtures ([#384](https://github.com/SMK1085/paigasus-helikon/pull/384))

## [0.3.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.1...paigasus-helikon-providers-gemini-v0.3.2) - 2026-11-22

### Fixed

- *(providers)* SMA-565 remove the retired gemini 1.x and 2.x model ids ([#388](https://github.com/SMK1085/paigasus-helikon/pull/388))

### Upgrade notes

- Gemini 1.x and 2.x models are not supported. The Developer API no longer serves them to new users.
- A request for any model id now gets the Gemini 3 request shape. When no call in a model content of the current turn has a valid signature, the request carries the dummy thought signature. A request that ends with a model turn gets a "Continue." user turn.
- `gemini-3.8-flash` reports the full capability set. `gemini-2.5-*` and `gemini-2.0-*` ids now report the conservative set.
- If you still call a Gemini 2.x model, stay on 0.3.1.

## [0.3.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.3.0...paigasus-helikon-providers-gemini-v0.3.1) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.2.0...paigasus-helikon-providers-gemini-v0.3.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Fixed

- *(providers)* SMA-830 build the gemini live test tool def with the constructor ([#377](https://github.com/SMK1085/paigasus-helikon/pull/377))
- *(providers)* SMA-827 round trip gemini thought signatures through a provider data part ([#373](https://github.com/SMK1085/paigasus-helikon/pull/373))

### Upgrade notes

- Requires `paigasus-helikon-core` 0.8 (`ToolDef` is now `#[non_exhaustive]`; see the core CHANGELOG).

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.11...paigasus-helikon-providers-gemini-v0.2.0) - 2026-11-21

### Breaking changes

- This version replaces `0.1.11`. Version `0.1.11` requires `paigasus-helikon-core` 0.7, but it was released as a patch, so `cargo update` gave it to users who stay on core 0.6. Version `0.1.11` is yanked. The content of this version is the same as `0.1.11`.
- This version requires `paigasus-helikon-core` 0.7. If you stay on core 0.6, use `0.1.10`, the last version for core 0.6. A requirement cannot select a version below its minimum, so if your requirement is higher than `0.1.10` (for example a requirement that `cargo add` wrote for a yanked version), change it to `"0.1.10"` first, then run `cargo update`.
- If you already use core 0.7, change your requirement on `paigasus-helikon-providers-gemini` to `"0.2"`. If you do not, and your requirement allows the core 0.6 versions (for example `"0.1"`), `cargo update` moves you back to the core 0.6 build after the yank, and your build has two copies of core.

## [0.1.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.10...paigasus-helikon-providers-gemini-v0.1.11) - 2026-11-20

### Fixed

- *(providers)* SMA-820 name gemini tool results from their own call and reject a result before its call ([#364](https://github.com/SMK1085/paigasus-helikon/pull/364))

## [0.1.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.9...paigasus-helikon-providers-gemini-v0.1.10) - 2026-11-20

### Added

- *(core)* SMA-804 add a turn-boundary checkpoint to runcontext ([#346](https://github.com/SMK1085/paigasus-helikon/pull/346))

## [0.1.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.8...paigasus-helikon-providers-gemini-v0.1.9) - 2026-11-12

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.7...paigasus-helikon-providers-gemini-v0.1.8) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.6...paigasus-helikon-providers-gemini-v0.1.7) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.5...paigasus-helikon-providers-gemini-v0.1.6) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.4...paigasus-helikon-providers-gemini-v0.1.5) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.3...paigasus-helikon-providers-gemini-v0.1.4) - 2026-08-14

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.2...paigasus-helikon-providers-gemini-v0.1.3) - 2026-07-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.1...paigasus-helikon-providers-gemini-v0.1.2) - 2026-07-07

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-gemini-v0.1.0...paigasus-helikon-providers-gemini-v0.1.1) - 2026-06-29

### Other

- updated the following local packages: paigasus-helikon-core
