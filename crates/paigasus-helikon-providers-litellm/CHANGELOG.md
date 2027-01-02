# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.17...paigasus-helikon-providers-litellm-v0.4.18) - 2027-01-02

### Fixed

- *(providers)* SMA-1170 keep the base url out of provider errors and debug output ([#580](https://github.com/SMK1085/paigasus-helikon/pull/580))
- *(providers)* SMA-544 keep the litellm base url out of build errors and debug output ([#578](https://github.com/SMK1085/paigasus-helikon/pull/578))

### Other

- *(workflows)* SMA-523 add a signal-only litellm-it job ([#579](https://github.com/SMK1085/paigasus-helikon/pull/579))

### Upgrade notes

- `BuildError::InvalidBaseUrl` now carries a fixed reason and no part of the rejected URL. Before, it carried the URL with the user name and password removed where that was possible. The `Debug` output of `LiteLlmModelBuilder` now shows a base URL as `<redacted>`. The `Debug` output of `LiteLlmModel` now shows the endpoint as `<redacted>`. Before, it showed the endpoint without the user name and password. A `Transport` error from a failed request now holds no URL and names the kind of failure.

## [0.4.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.16...paigasus-helikon-providers-litellm-v0.4.17) - 2026-12-31

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.15...paigasus-helikon-providers-litellm-v0.4.16) - 2026-12-29

### Added

- *(facade)* SMA-1055 name the framework and its version with markers ([#558](https://github.com/SMK1085/paigasus-helikon/pull/558))

### Fixed

- *(providers)* SMA-1115 do not panic on a byte order mark at the start of a stream ([#560](https://github.com/SMK1085/paigasus-helikon/pull/560))
- *(providers)* SMA-898 complete a turn when the body is cut after the last data chunk ([#557](https://github.com/SMK1085/paigasus-helikon/pull/557))

## [0.4.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.14...paigasus-helikon-providers-litellm-v0.4.15) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.13...paigasus-helikon-providers-litellm-v0.4.14) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.12...paigasus-helikon-providers-litellm-v0.4.13) - 2026-12-25

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.11...paigasus-helikon-providers-litellm-v0.4.12) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.10...paigasus-helikon-providers-litellm-v0.4.11) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))

### Upgrade notes

- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.4.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.9...paigasus-helikon-providers-litellm-v0.4.10) - 2026-12-21

### Fixed

- *(providers-openai)* SMA-962 move examples, docs and cli off the retired openai models ([#508](https://github.com/SMK1085/paigasus-helikon/pull/508))

## [0.4.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.8...paigasus-helikon-providers-litellm-v0.4.9) - 2026-12-19

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.7...paigasus-helikon-providers-litellm-v0.4.8) - 2026-12-18

### Fixed

- *(providers)* SMA-899 give no stream item after a cancel inside one batch in litellm and gemini ([#495](https://github.com/SMK1085/paigasus-helikon/pull/495))

## [0.4.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.6...paigasus-helikon-providers-litellm-v0.4.7) - 2026-12-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.5...paigasus-helikon-providers-litellm-v0.4.6) - 2026-12-14

### Fixed

- *(providers)* SMA-939 limit the read of every error body in three adapters ([#471](https://github.com/SMK1085/paigasus-helikon/pull/471))

### Fixed

- SMA-939 read an HTTP error body, also of a 5xx and of a 2xx reply that is not SSE, with a 2 s time limit and a 16 KiB size limit. Before, a stalled or large body held the call. If the read stops, the error comes from the status. The text of `Refused` or `Other` names the reason: `timeout`, `too_large` or `read_error`. No body text reaches a log line. A late body adds up to 2 s to each attempt. A cancel during the read ends the stream with no item.

### Upgrade notes

- SMA-939: a body of more than 16 KiB, or one that takes more than 2 s, loses its message, type and code. A budget error, an upstream account-limit code or a context-window error then gives the result of the status. `RetryingModel` retries it at a 429 and at a 5xx that gives `Unavailable`. A 400 gives `Other`, also for the types `content_policy_violation` and `no_db_connection`, which gave `Refused`. A proxy can put a long upstream message in the body, so this risk is highest for LiteLLM.
- SMA-939: a body read that failed gave an empty message. The text now names the status and the reason. The variant does not change.
- SMA-939: a body that was too large or late gave its first 512 bytes in the error. The error now holds the status and the reason, with the content type and the call id.

## [0.4.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.4...paigasus-helikon-providers-litellm-v0.4.5) - 2026-12-13

### Fixed

- *(providers)* SMA-914 map account-limit errors to quota exceeded and stop retrying them ([#465](https://github.com/SMK1085/paigasus-helikon/pull/465))
- *(providers)* SMA-902 map in-band stream errors to their api error type ([#461](https://github.com/SMK1085/paigasus-helikon/pull/461))

### Fixed

- SMA-902 take the status of a mid-stream error frame from its `code` (3 digits, 400 to 599), else 500. A 429 frame now gives `ModelError::RateLimited`. A frame whose `code` is a 5xx other than 500, 502, 503 or 504 (for example `"501"`) now gives `ModelError::Other`, as the LiteLLM HTTP rule does for that status. Before, it gave `ModelError::Unavailable`.
- SMA-914 map a LiteLLM budget error and an upstream account-limit code to `ModelError::QuotaExceeded`. A budget error has a `type` that contains `budget`, at a status from 400 to 499. An account-limit code is `insufficient_quota`, `billing_not_active` or `billing_hard_limit_reached` in `error.provider_specific_fields.code`. The check for these codes runs before the status rules, so it also applies to an in-band error frame with `code` `"500"`. The budget message text counts only when it comes from a parsed `error.message`.

### Upgrade notes

- A budget error gave `ModelError::Refused` (at 401, 403 or 429) or `ModelError::Other` (at another 4xx, for example the 422 that LiteLLM 1.112.3 sends). An upstream account-limit code gave `ModelError::RateLimited` (HTTP 429) or `ModelError::Unavailable` (in-band frame, code 500). The retry policy retried the last two. Now all of these give `ModelError::QuotaExceeded`, and the retry policy does not retry them. If your code matches on these variants for such errors, add a `QuotaExceeded` arm.
- A 429 with a budget phrase only in a non-JSON body gave `ModelError::Refused`, and the retry policy did not retry it. The budget phrase now counts only in a parsed `error.message`. This error now gives `ModelError::RateLimited`, and the retry policy retries it.

## [0.4.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.3...paigasus-helikon-providers-litellm-v0.4.4) - 2026-12-08

### Other

- *(providers)* SMA-906 correct the tracing cause text and harden the openai and litellm captures ([#456](https://github.com/SMK1085/paigasus-helikon/pull/456))

## [0.4.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.2...paigasus-helikon-providers-litellm-v0.4.3) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.4.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.1...paigasus-helikon-providers-litellm-v0.4.2) - 2026-12-06

### Fixed

- *(providers)* map cache-write tokens in the litellm and openai chat backends ([#436](https://github.com/SMK1085/paigasus-helikon/pull/436))

### Other

- *(providers)* SMA-564 give finish() one shape rule across the stream translators ([#441](https://github.com/SMK1085/paigasus-helikon/pull/441))

### Fixed

- Map `cache_creation_input_tokens` and `prompt_tokens_details.cache_write_tokens` to the cache-write count in `Usage`. The top-level field wins when both are present. Before, the count was always `None`.

## [0.4.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.4.0...paigasus-helikon-providers-litellm-v0.4.1) - 2026-12-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.9...paigasus-helikon-providers-litellm-v0.4.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Upgrade notes

Requires paigasus-helikon-core 0.9. No change to this crate's API. `cache_creation_input_tokens` is always `None`.

## [0.3.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.8...paigasus-helikon-providers-litellm-v0.3.9) - 2026-11-29

### Other

- *(providers)* SMA-873 record the live probes of the malformed-output stop reasons ([#414](https://github.com/SMK1085/paigasus-helikon/pull/414))

## [0.3.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.7...paigasus-helikon-providers-litellm-v0.3.8) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.6...paigasus-helikon-providers-litellm-v0.3.7) - 2026-11-28

### Fixed

- *(core)* SMA-870 fail a model turn that ends with malformed output ([#410](https://github.com/SMK1085/paigasus-helikon/pull/410))

### Upgrade notes

- `malformed_tool_use` and `malformed_model_output` now map to `FinishReason::MalformedOutput` with the raw value (was `Other`). We did not verify that LiteLLM sends these values unchanged.
- A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`. A turn with no tool call now fails with `AgentError::MalformedModelTurn`. Before, the loop ran the tool calls, or the run ended as a success.
- On the structured-output finalizing turn, the loop sends the repair turn instead of a failure, if the tool call arguments of the turn parse. A turn with a tool call whose arguments do not parse gets no repair: the local driver reports `AgentError::ToolCallsNotRun`, and on Temporal the `call_model` activity fails.
- On Temporal, upgrade every worker before new runs start. An old workflow worker cannot decode a `MalformedOutput` result, so the run fails with a `Payload conversion failed` error. See the `paigasus-helikon-core` 0.8.7 upgrade notes.
- Requires `paigasus-helikon-core` 0.8.7.

## [0.3.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.5...paigasus-helikon-providers-litellm-v0.3.6) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.4...paigasus-helikon-providers-litellm-v0.3.5) - 2026-11-28

### Fixed

- *(core)* SMA-864 do not run tool calls from a cut or filtered model turn ([#406](https://github.com/SMK1085/paigasus-helikon/pull/406))

### Upgrade notes

- `guardrail_intervened` now maps to `FinishReason::ContentFilter` (was `Other`). A turn with tool calls and this stop reason now fails with `AgentError::ToolCallsNotRun`.

## [0.3.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.3...paigasus-helikon-providers-litellm-v0.3.4) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.2...paigasus-helikon-providers-litellm-v0.3.3) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.3.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.1...paigasus-helikon-providers-litellm-v0.3.2) - 2026-11-22

### Other

- *(providers)* SMA-845 state the provenance of wire-format fixtures ([#384](https://github.com/SMK1085/paigasus-helikon/pull/384))

## [0.3.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.3.0...paigasus-helikon-providers-litellm-v0.3.1) - 2026-11-21

### Fixed

- *(core)* SMA-621 refuse a turn with parallel blank call_id tool calls ([#378](https://github.com/SMK1085/paigasus-helikon/pull/378))

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.2.0...paigasus-helikon-providers-litellm-v0.3.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Fixed

- *(providers)* SMA-827 round trip gemini thought signatures through a provider data part ([#373](https://github.com/SMK1085/paigasus-helikon/pull/373))

### Upgrade notes

- Requires `paigasus-helikon-core` 0.8 (`ToolDef` is now `#[non_exhaustive]`; see the core CHANGELOG).

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.11...paigasus-helikon-providers-litellm-v0.2.0) - 2026-11-21

### Breaking changes

- This version replaces `0.1.11`. Version `0.1.11` requires `paigasus-helikon-core` 0.7, but it was released as a patch, so `cargo update` gave it to users who stay on core 0.6. Version `0.1.11` is yanked. The content of this version is the same as `0.1.11`.
- This version requires `paigasus-helikon-core` 0.7. If you stay on core 0.6, use `0.1.10`, the last version for core 0.6. A requirement cannot select a version below its minimum, so if your requirement is higher than `0.1.10` (for example a requirement that `cargo add` wrote for a yanked version), change it to `"0.1.10"` first, then run `cargo update`.
- If you already use core 0.7, change your requirement on `paigasus-helikon-providers-litellm` to `"0.2"`. If you do not, and your requirement allows the core 0.6 versions (for example `"0.1"`), `cargo update` moves you back to the core 0.6 build after the yank, and your build has two copies of core.

## [0.1.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.10...paigasus-helikon-providers-litellm-v0.1.11) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.9...paigasus-helikon-providers-litellm-v0.1.10) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.8...paigasus-helikon-providers-litellm-v0.1.9) - 2026-11-12

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.7...paigasus-helikon-providers-litellm-v0.1.8) - 2026-09-07

### Fixed

- *(providers)* SMA-619 stop litellm splitting a call across two call_ids ([#249](https://github.com/SMK1085/paigasus-helikon/pull/249))

## [0.1.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.6...paigasus-helikon-providers-litellm-v0.1.7) - 2026-09-06

### Fixed

- *(providers)* SMA-616 stop litellm dropping a blank-id call's name ([#243](https://github.com/SMK1085/paigasus-helikon/pull/243))

## [0.1.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.5...paigasus-helikon-providers-litellm-v0.1.6) - 2026-09-06

### Fixed

- *(providers-openai)* SMA-566 alias tool-call indexes onto the owning call_id ([#240](https://github.com/SMK1085/paigasus-helikon/pull/240))

## [0.1.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.4...paigasus-helikon-providers-litellm-v0.1.5) - 2026-08-23

### Other

- *(workflows)* SMA-581 gate the published markdown surfaces with markdownlint-cli2 ([#220](https://github.com/SMK1085/paigasus-helikon/pull/220))

## [0.1.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.3...paigasus-helikon-providers-litellm-v0.1.4) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.2...paigasus-helikon-providers-litellm-v0.1.3) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.1...paigasus-helikon-providers-litellm-v0.1.2) - 2026-08-20

### Fixed

- *(providers)* SMA-543 route chat-translator warnings to their declared tracing target ([#209](https://github.com/SMK1085/paigasus-helikon/pull/209))
- *(providers)* SMA-550 canonicalize litellm tool-call correlation on the resolved call_id ([#208](https://github.com/SMK1085/paigasus-helikon/pull/208))

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-providers-litellm-v0.1.0...paigasus-helikon-providers-litellm-v0.1.1) - 2026-08-18

### Fixed

- *(providers)* SMA-547 defer streaming tool-call names until they are complete ([#204](https://github.com/SMK1085/paigasus-helikon/pull/204))
