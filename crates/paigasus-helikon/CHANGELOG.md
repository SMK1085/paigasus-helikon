# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.16.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.16.0...paigasus-helikon-v0.16.1) - 2027-01-02

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal

## [0.16.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.15.0...paigasus-helikon-v0.16.0) - 2026-12-31

### Added

- *(runtime-temporal)* [**breaking**] SMA-459 deliver live events from run_streamed ([#564](https://github.com/SMK1085/paigasus-helikon/pull/564))

### Upgrade notes

- **Breaking** (`runtime-temporal`): `run_streamed` returns before the run ends, and the stream gives the events while the workflow runs. Read the stream to its end before you use the result or the session.
- **Breaking** (`runtime-temporal`): the run continues after you drop the stream, and it can write the session after the drop. Cancel the token of the `RunContext` to stop the run. Your process must stay alive until the run ends, or the session gets no write. As before, a failed session write is only logged.
- **Breaking** (`runtime-temporal`): a `timeout` around the `run_streamed` call no longer limits the run. Use `RunConfig::timeout`.
- By default, each `run_streamed` call of the `runtime-temporal` runner now sends queries to the Temporal server during the run. The first query goes after 250 ms. The interval doubles while no new events arrive, up to 2 s. New events set it back to 250 ms, and a full page causes the next query at once. `TemporalRunnerConfig::with_live_poll_interval` with longer intervals reduces the queries. `TemporalRunnerConfig::without_live_events` stops them.
- `TemporalRunnerConfig::without_live_events()` restores the earlier behavior of the `runtime-temporal` runner.
- (`runtime-temporal`) While workers of different versions run together, a stream can have a gap or a duplicate if the workers record different events. The session still agrees with the workflow outcome. Use `TemporalRunnerConfig::without_live_events` during the upgrade if you need the buffered stream.

## [0.15.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.11...paigasus-helikon-v0.15.0) - 2026-12-29

### Added

- *(facade)* SMA-1055 name the framework and its version with markers ([#558](https://github.com/SMK1085/paigasus-helikon/pull/558))
- *(runtime-agentcore)* [**breaking**] SMA-1066 speak AG-UI 1.0 and serve it outside AgentCore ([#554](https://github.com/SMK1085/paigasus-helikon/pull/554))

### Fixed

- *(runtime-agentcore)* [**breaking**] SMA-1068 wrap each a2a stream frame in a json-rpc response ([#551](https://github.com/SMK1085/paigasus-helikon/pull/551))

### Upgrade notes

- **Breaking** (`runtime-agentcore` with A2A): each SSE frame of `message/stream` and `tasks/resubscribe` is now a JSON-RPC 2.0 response. A client that reads the bare event must read the `result` member of each frame.
- **Breaking** (`runtime-agentcore` with AG-UI): the server speaks AG-UI 1.0. `REASONING_*` events replace `THINKING_*`, a refused request on `/invocations` gets an HTTP error with a JSON body, and some requests that ran before are refused. The changelog of `runtime-agentcore` has the full list.

## [0.14.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.10...paigasus-helikon-v0.14.11) - 2026-12-28

### Other

- updated the following local packages: paigasus-helikon-providers-bedrock, paigasus-helikon-providers-openai

## [0.14.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.9...paigasus-helikon-v0.14.10) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-tools, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite

## [0.14.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.8...paigasus-helikon-v0.14.9) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.14.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.7...paigasus-helikon-v0.14.8) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-tools, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite

## [0.14.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.6...paigasus-helikon-v0.14.7) - 2026-12-25

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-tools, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite

## [0.14.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.5...paigasus-helikon-v0.14.6) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-macros, paigasus-helikon-providers-openai, paigasus-helikon-runtime-temporal, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.14.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.4...paigasus-helikon-v0.14.5) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.14.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.3...paigasus-helikon-v0.14.4) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))

### Upgrade notes

- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.14.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.2...paigasus-helikon-v0.14.3) - 2026-12-21

### Fixed

- *(providers-openai)* SMA-962 move examples, docs and cli off the retired openai models ([#508](https://github.com/SMK1085/paigasus-helikon/pull/508))

## [0.14.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.1...paigasus-helikon-v0.14.2) - 2026-12-19

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-openai, paigasus-helikon-runtime-temporal, paigasus-helikon-tools, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-litellm, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite

## [0.14.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.14.0...paigasus-helikon-v0.14.1) - 2026-12-18

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-sessions-sqlite, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-tools

## [0.14.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.13.7...paigasus-helikon-v0.14.0) - 2026-12-16

### Added

- *(tools)* [**breaking**] SMA-942 end the namespace sandbox exactly, limit open files and rate-limit relay warnings ([#482](https://github.com/SMK1085/paigasus-helikon/pull/482))

### Changed

- Breaking: the namespace mode gives each command at most 1024 open files by default (soft and hard). Use `NamespaceBuilder::max_open_files` to raise it.

## [0.13.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.13.6...paigasus-helikon-v0.13.7) - 2026-12-14

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-tools, paigasus-helikon-runtime-agentcore

## [0.13.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.13.5...paigasus-helikon-v0.13.6) - 2026-12-13

### Other

- updated the following local packages: paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-openai

## [0.13.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.13.4...paigasus-helikon-v0.13.5) - 2026-12-13

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-temporal, paigasus-helikon-tools, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite

## [0.13.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.13.3...paigasus-helikon-v0.13.4) - 2026-12-08

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-temporal, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-gemini, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.13.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.13.2...paigasus-helikon-v0.13.3) - 2026-12-07

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-agentcore

## [0.13.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.13.1...paigasus-helikon-v0.13.2) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.13.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.13.0...paigasus-helikon-v0.13.1) - 2026-12-07

### Other

- updated the following local packages: paigasus-helikon-evals, paigasus-helikon-providers-openai, paigasus-helikon-tools

## [0.13.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.12.2...paigasus-helikon-v0.13.0) - 2026-12-06

### Fixed

- *(providers-openai)* [**breaking**] SMA-893 read the sse streams without async-openai so no raw payload is logged ([#444](https://github.com/SMK1085/paigasus-helikon/pull/444))

### Changed

- **Upgrade note, `openai` feature:** In 0.5.x and before of `paigasus-helikon-providers-openai`, async-openai retried 429, 5xx and connect errors up to 3 times inside the client. Now the first failure reaches you. HTTP 429 gives `RateLimited` (with the `Retry-After` value when the server sends whole seconds). Every HTTP 5xx status gives `Unavailable`. Wrap the model in `RetryingModel` to retry these errors.

## [0.12.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.12.1...paigasus-helikon-v0.12.2) - 2026-12-05

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-runtime-agentcore

## [0.12.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.12.0...paigasus-helikon-v0.12.1) - 2026-12-04

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-bedrock, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.12.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.11.0...paigasus-helikon-v0.12.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Upgrade notes

Requires paigasus-helikon-core 0.9, which is a breaking release. No change to the facade API. See the core, providers-anthropic and providers-bedrock notes.

## [0.11.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.10.7...paigasus-helikon-v0.11.0) - 2026-11-30

### Other

- *(facade)* [**breaking**] SMA-846 move the facade to bedrock 0.4 ([#423](https://github.com/SMK1085/paigasus-helikon/pull/423))

### Upgrade notes

- The `bedrock` feature re-exports `paigasus-helikon-providers-bedrock` 0.4. Its types are new types. The facade's own API does not change.
- Change your `paigasus-helikon` requirement to `0.11`.
- If your `Cargo.toml` also requires `paigasus-helikon-providers-bedrock` directly, change it to `0.4`. Run `cargo tree -d` to find two copies of one crate.

## [0.10.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.10.6...paigasus-helikon-v0.10.7) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-providers-bedrock

## [0.10.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.10.5...paigasus-helikon-v0.10.6) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.10.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.10.4...paigasus-helikon-v0.10.5) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.10.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.10.3...paigasus-helikon-v0.10.4) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-runtime-temporal

## [0.10.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.10.2...paigasus-helikon-v0.10.3) - 2026-11-28

### Other

- *(release)* SMA-870 move to `paigasus-helikon-core` 0.8.7. Core adds `FinishReason::MalformedOutput` and `AgentError::MalformedModelTurn`. The facade's own API does not change. Read the core 0.8.7 upgrade notes.

## [0.10.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.10.1...paigasus-helikon-v0.10.2) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.10.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.10.0...paigasus-helikon-v0.10.1) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-runtime-temporal, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.10.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.9.7...paigasus-helikon-v0.10.0) - 2026-11-27

### Other

- *(release)* SMA-868 move to `paigasus-helikon-providers-anthropic` 0.4 and `paigasus-helikon-runtime-agentcore` 0.5
- [**breaking**] The `anthropic` feature re-exports `paigasus-helikon-providers-anthropic` 0.4, and the `runtime-agentcore` feature re-exports `paigasus-helikon-runtime-agentcore` 0.5. Their types are new types. The facade's own API does not change.

### Upgrade notes

- Change your `paigasus-helikon` requirement to `0.10`.
- Read the `paigasus-helikon-providers-anthropic` 0.4.0 upgrade notes.
- If your `Cargo.toml` also requires other `paigasus-helikon-*` crates directly, move them to the versions that this release uses. Run `cargo tree -d` to find two copies of one crate.

## [0.9.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.9.6...paigasus-helikon-v0.9.7) - 2026-11-26

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-runtime-agentcore

## [0.9.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.9.5...paigasus-helikon-v0.9.6) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.9.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.9.4...paigasus-helikon-v0.9.5) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-evals, paigasus-helikon-providers-bedrock, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-sqlite, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-redis, paigasus-helikon-tools

## [0.9.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.9.3...paigasus-helikon-v0.9.4) - 2026-11-22

### Added

- *(providers)* SMA-844 send the native memory tool type through bedrock ([#390](https://github.com/SMK1085/paigasus-helikon/pull/390))

### Other

- *(providers)* SMA-845 state the provenance of wire-format fixtures ([#384](https://github.com/SMK1085/paigasus-helikon/pull/384))

## [0.9.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.9.2...paigasus-helikon-v0.9.3) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-runtime-agentcore

## [0.9.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.9.1...paigasus-helikon-v0.9.2) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-providers-bedrock, paigasus-helikon-providers-openai

## [0.9.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.9.0...paigasus-helikon-v0.9.1) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-litellm, paigasus-helikon-runtime-temporal, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.9.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.8.0...paigasus-helikon-v0.9.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Upgrade notes

- Build a `ToolDef` with `ToolDef::new` or `ToolDef::from_tool`. A struct literal and exhaustive destructuring no longer compile, because `ToolDef` is now `#[non_exhaustive]`.
- Upgrade `paigasus-helikon-core`, `paigasus-helikon` and the direct sibling dependencies together. Run `cargo tree -d` to check that the build has one copy of core.
- A tool wrapper must forward `Tool::provider_types`.
- The JSON of a `ToolDef` with no provider types does not change.

## [0.8.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.7.1...paigasus-helikon-v0.8.0) - 2026-11-21

### Other

- Moves to the new breaking versions of the other `paigasus-helikon-*` crates, which replace the patch versions that releases 0.7.0 and 0.7.1 used. Versions 0.7.0 and 0.7.1 are yanked.
- [**breaking**] Each re-exported crate is a new major version (for example `paigasus-helikon-providers-openai` 0.2 → 0.3), so its types are different types. For this reason the facade also gets a breaking version. The facade's own API is the same as in 0.7.1.

### Upgrade notes

- Change your `paigasus-helikon` requirement to `0.8`. Use it with `paigasus-helikon-core` 0.7.
- If your `Cargo.toml` also requires other `paigasus-helikon-*` crates directly, move them to the new versions that this release uses. Run `cargo tree -d` to find two copies of one crate.

## [0.7.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.7.0...paigasus-helikon-v0.7.1) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-agentcore

## [0.7.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.14...paigasus-helikon-v0.7.0) - 2026-11-20

### Other

- *(deps)* [**breaking**] SMA-831 upgrade jiff to 1 ([#367](https://github.com/SMK1085/paigasus-helikon/pull/367))

### Upgrade notes

- This release requires `jiff` 1. The `ts` fields of `SessionEvent` and the return value of `SessionEvent::ts()` now have the type `jiff::Timestamp` from jiff 1. A `Timestamp` from jiff 0.2 is a different type.
- If your code passes a `Timestamp` into a `SessionEvent`, or uses the value from `ts()` with jiff code, change your `jiff` requirement to `1`. Read the [jiff 1.0 changelog](https://github.com/BurntSushi/jiff/blob/master/CHANGELOG.md) for the APIs that jiff renamed.
- If your code uses only the constructors that set `ts` to the current time (for example `SessionEvent::user_message`) and does not read `ts`, it needs no change.
- Upgrade `paigasus-helikon-core` to 0.7 and `paigasus-helikon` to 0.8 together (0.7.0 is yanked; see 0.8.0).
- Each other `paigasus-helikon-*` library crate has a new breaking version that requires core 0.7 (see 0.8.0). If your `Cargo.toml` requires `paigasus-helikon-core` 0.6 directly, change it to `0.7`, and move the other crates to their new versions. Two copies of core in one build cause errors such as "trait not implemented". Run `cargo tree -d` to find the copies.
- The JSON format of a stored `SessionEvent` does not change. Session rows that an earlier version wrote stay readable.

## [0.6.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.13...paigasus-helikon-v0.6.14) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-evals, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-sqlite

## [0.6.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.12...paigasus-helikon-v0.6.13) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-agentcore

## [0.6.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.11...paigasus-helikon-v0.6.12) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-sqlite, paigasus-helikon-mcp, paigasus-helikon-providers-litellm, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-tools

## [0.6.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.10...paigasus-helikon-v0.6.11) - 2026-11-16

### Other

- updated the following local packages: paigasus-helikon-evals

## [0.6.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.9...paigasus-helikon-v0.6.10) - 2026-11-12

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-macros, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.6.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.8...paigasus-helikon-v0.6.9) - 2026-11-07

### Other

- updated the following local packages: paigasus-helikon-tools

## [0.6.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.7...paigasus-helikon-v0.6.8) - 2026-10-30

### Other

- updated the following local packages: paigasus-helikon-evals

## [0.6.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.6...paigasus-helikon-v0.6.7) - 2026-10-01

### Other

- update Cargo.toml dependencies

## [0.6.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.5...paigasus-helikon-v0.6.6) - 2026-09-27

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.6.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.4...paigasus-helikon-v0.6.5) - 2026-09-27

### Other

- updated the following local packages: paigasus-helikon-tools

## [0.6.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.3...paigasus-helikon-v0.6.4) - 2026-09-27

### Other

- updated the following local packages: paigasus-helikon-runtime-temporal

## [0.6.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.2...paigasus-helikon-v0.6.3) - 2026-09-25

### Other

- updated the following local packages: paigasus-helikon-runtime-temporal

## [0.6.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.1...paigasus-helikon-v0.6.2) - 2026-09-22

### Other

- updated the following local packages: paigasus-helikon-evals

## [0.6.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.6.0...paigasus-helikon-v0.6.1) - 2026-09-17

### Other

- updated the following local packages: paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-openai, paigasus-helikon-runtime-agentcore

## [0.6.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.24...paigasus-helikon-v0.6.0) - 2026-09-07

### Changed

- **[breaking]** *(deps)* SMA-622 the `runtime-temporal` feature now re-exports
  `paigasus-helikon-runtime-temporal` 0.5.0, which moved the `temporalio-*` family from
  0.7 to 1.0.0 / `temporalio-sdk-core` 0.9.0. Because that crate exposes
  `temporalio_client::Client` in its public API, the break propagates through this
  facade's re-export (`pub use paigasus_helikon_runtime_temporal as runtime_temporal`):
  users of the `runtime-temporal` feature must move to `temporalio-client` 1.x.
  Users who do not enable `runtime-temporal` are unaffected.

## [0.5.24](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.23...paigasus-helikon-v0.5.24) - 2026-09-07

### Other

- updated the following local packages: paigasus-helikon-evals, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai

## [0.5.23](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.22...paigasus-helikon-v0.5.23) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.5.22](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.21...paigasus-helikon-v0.5.22) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai

## [0.5.21](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.20...paigasus-helikon-v0.5.21) - 2026-09-05

### Other

- updated the following local packages: paigasus-helikon-tools

## [0.5.20](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.19...paigasus-helikon-v0.5.20) - 2026-09-05

### Other

- updated the following local packages: paigasus-helikon-tools

## [0.5.19](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.18...paigasus-helikon-v0.5.19) - 2026-09-05

### Other

- updated the following local packages: paigasus-helikon-tools

## [0.5.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.17...paigasus-helikon-v0.5.18) - 2026-09-05

### Other

- updated the following local packages: paigasus-helikon-macros, paigasus-helikon-tools

## [0.5.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.16...paigasus-helikon-v0.5.17) - 2026-09-02

### Other

- updated the following local packages: paigasus-helikon-evals

## [0.5.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.15...paigasus-helikon-v0.5.16) - 2026-08-29

### Other

- updated the following local packages: paigasus-helikon-evals

## [0.5.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.14...paigasus-helikon-v0.5.15) - 2026-08-23

### Other

- updated the following local packages: paigasus-helikon-providers-litellm, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-temporal, paigasus-helikon-tools, paigasus-helikon-runtime-agentcore

## [0.5.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.13...paigasus-helikon-v0.5.14) - 2026-08-23

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.5.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.12...paigasus-helikon-v0.5.13) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.5.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.11...paigasus-helikon-v0.5.12) - 2026-08-22

### Fixed

- *(evals)* SMA-563 terminate the mockmodel stream on cancellation ([#214](https://github.com/SMK1085/paigasus-helikon/pull/214))

## [0.5.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.10...paigasus-helikon-v0.5.11) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-openai, paigasus-helikon-tools, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-gemini, paigasus-helikon-providers-litellm, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite

## [0.5.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.9...paigasus-helikon-v0.5.10) - 2026-08-20

### Other

- updated the following local packages: paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai

## [0.5.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.8...paigasus-helikon-v0.5.9) - 2026-08-18

### Other

- updated the following local packages: paigasus-helikon-runtime-temporal

## [0.5.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.7...paigasus-helikon-v0.5.8) - 2026-08-18

### Other

- updated the following local packages: paigasus-helikon-providers-litellm, paigasus-helikon-providers-openai

## [0.5.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.6...paigasus-helikon-v0.5.7) - 2026-08-17

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-agentcore

## [0.5.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.5...paigasus-helikon-v0.5.6) - 2026-08-17

### Added

- *(providers)* SMA-451 add litellm proxy model provider ([#199](https://github.com/SMK1085/paigasus-helikon/pull/199))

## [0.5.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.4...paigasus-helikon-v0.5.5) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.5.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.3...paigasus-helikon-v0.5.4) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-runtime-temporal, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-openai, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.5.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.2...paigasus-helikon-v0.5.3) - 2026-08-14

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-temporal, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-openai, paigasus-helikon-runtime-agentcore, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.5.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.1...paigasus-helikon-v0.5.2) - 2026-08-13

### Other

- updated the following local packages: paigasus-helikon-runtime-agentcore

## [0.5.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.5.0...paigasus-helikon-v0.5.1) - 2026-08-07

### Other

- updated the following local packages: paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal

## [0.5.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.26...paigasus-helikon-v0.5.0) - 2026-08-07

### Added

- *(runtime-temporal)* [**breaking**] SMA-484 remove the pre-envelope activity-input decode arms ([#180](https://github.com/SMK1085/paigasus-helikon/pull/180))

### Upgrade notes

- **`runtime-temporal` feature: the bundled `paigasus-helikon-runtime-temporal` contains a wire-breaking change** (SMA-484 — activity inputs are envelope-only). Despite arriving here as a routine dependency bump, upgrading a Temporal worker fleet from a release built against `paigasus-helikon-runtime-temporal` 0.2.0 or 0.2.1 requires a stop at 0.2.2 and a drain of in-flight runs (0.1.x cannot use that bridge and must drain outright). See that crate's CHANGELOG for the full upgrade notes. The facade release that bundles `runtime-temporal` 0.2.2 is `paigasus-helikon` 0.4.26 — pin `paigasus-helikon = "=0.4.26"` for the bridge hop.

## [0.4.26](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.25...paigasus-helikon-v0.4.26) - 2026-08-07

### Other

- updated the following local packages: paigasus-helikon-runtime-actix, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal

## [0.4.25](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.24...paigasus-helikon-v0.4.25) - 2026-08-04

### Added

- *(runtime)* SMA-343 add actix-web REST/SSE/WebSocket agent server ([#173](https://github.com/SMK1085/paigasus-helikon/pull/173))

## [0.4.24](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.23...paigasus-helikon-v0.4.24) - 2026-08-04

### Other

- update Cargo.toml dependencies

## [0.4.23](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.22...paigasus-helikon-v0.4.23) - 2026-07-18

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-openai, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.4.22](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.21...paigasus-helikon-v0.4.22) - 2026-07-13

### Other

- updated the following local packages: paigasus-helikon-evals, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore

## [0.4.21](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.20...paigasus-helikon-v0.4.21) - 2026-07-12

### Other

- updated the following local packages: paigasus-helikon-mcp, paigasus-helikon-runtime-agentcore

## [0.4.20](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.19...paigasus-helikon-v0.4.20) - 2026-07-09

### Other

- updated the following local packages: paigasus-helikon-runtime-temporal

## [0.4.19](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.18...paigasus-helikon-v0.4.19) - 2026-07-07

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-bedrock, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-gemini, paigasus-helikon-providers-openai, paigasus-helikon-runtime-axum, paigasus-helikon-runtime-agentcore, paigasus-helikon-runtime-temporal, paigasus-helikon-sessions-postgres, paigasus-helikon-sessions-redis, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.4.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.17...paigasus-helikon-v0.4.18) - 2026-07-06

### Other

- republish with the ascended `paigasus-helikon-evals` 0.1.0 requirement so the
  `evals` feature resolves the real crate instead of the 0.0.0 name-claim stub
  (same-PR manual sibling bump defeats the release-plz dependency cascade;
  see CLAUDE.md's second-order ascend caveat)

## [0.4.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.16...paigasus-helikon-v0.4.17) - 2026-07-06

### Added

- *(facade)* SMA-332 lift stage-1 gates for runtime-temporal and runtime-agentcore; the `runtime-temporal` and `runtime-agentcore` features now reach real implementations (paigasus-helikon-runtime-temporal 0.1.0, paigasus-helikon-runtime-agentcore 0.1.0)

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-mcp

## [0.4.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.15...paigasus-helikon-v0.4.16) - 2026-07-05

### Other

- updated the following local packages: paigasus-helikon-sessions-sqlite

## [0.4.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.14...paigasus-helikon-v0.4.15) - 2026-07-01

### Other

- updated the following local packages: paigasus-helikon-runtime-axum

## [0.4.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.13...paigasus-helikon-v0.4.14) - 2026-06-30

### Added

- *(runtime-axum)* SMA-331 lift stage-1 gates for runtime-axum; the `runtime-axum` feature now reaches the real HTTP/SSE/WebSocket AgentServer implementation (paigasus-helikon-runtime-axum 0.1.0)

## [0.4.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.12...paigasus-helikon-v0.4.13) - 2026-06-29

### Added

- *(sessions)* SMA-330 add Postgres and Redis production session backends ([#126](https://github.com/SMK1085/paigasus-helikon/pull/126))

## [0.4.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.11...paigasus-helikon-v0.4.12) - 2026-06-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-sessions-sqlite, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-bedrock, paigasus-helikon-providers-gemini, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-tools

## [0.4.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.10...paigasus-helikon-v0.4.11) - 2026-06-27

### Added

- *(providers)* SMA-449 add Google Gemini model provider ([#122](https://github.com/SMK1085/paigasus-helikon/pull/122))

## [0.4.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.9...paigasus-helikon-v0.4.10) - 2026-06-25

### Added

- *(providers)* SMA-329 add Amazon Bedrock Converse provider ([#120](https://github.com/SMK1085/paigasus-helikon/pull/120))

## [0.4.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.8...paigasus-helikon-v0.4.9) - 2026-06-24

### Other

- updated the following local packages: paigasus-helikon-tools

## [0.4.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.7...paigasus-helikon-v0.4.8) - 2026-06-23

### Added

- *(tools)* SMA-437 enforce forkd microVM egress + add live-KVM validation harness ([#114](https://github.com/SMK1085/paigasus-helikon/pull/114))

### Other

- *(facade)* SMA-410 re-export the new core tool-source API; track core 0.5.11 / mcp 0.1.11

## [0.4.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.5...paigasus-helikon-v0.4.6) - 2026-06-21

### Added

- *(tools)* SMA-416 add forkd microVM ExecutionBackend skeleton + spike note ([#107](https://github.com/SMK1085/paigasus-helikon/pull/107))

## [0.4.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.4...paigasus-helikon-v0.4.5) - 2026-06-20

### Added

- *(core)* SMA-403 add runcontext ephemeral constructor and dependency setters ([#105](https://github.com/SMK1085/paigasus-helikon/pull/105))

## [0.4.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.3...paigasus-helikon-v0.4.4) - 2026-06-20

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.4.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.2...paigasus-helikon-v0.4.3) - 2026-06-18

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-tools, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-sessions-sqlite

## [0.4.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.1...paigasus-helikon-v0.4.2) - 2026-06-17

### Other

- updated the following local packages: paigasus-helikon-tools

## [0.4.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.4.0...paigasus-helikon-v0.4.1) - 2026-06-17

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.14...paigasus-helikon-v0.4.0) - 2026-06-17

### Added

- *(tools)* [**breaking**] SMA-413 add pluggable ExecutionBackend with Host and OS-sandbox backends ([#95](https://github.com/SMK1085/paigasus-helikon/pull/95))

## [0.3.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.13...paigasus-helikon-v0.3.14) - 2026-06-16

### Other

- *(repo)* SMA-424 refresh crate READMEs to match the shipped surface ([#93](https://github.com/SMK1085/paigasus-helikon/pull/93))

## [0.3.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.12...paigasus-helikon-v0.3.13) - 2026-06-16

### Other

- updated the following local packages: paigasus-helikon-mcp

## [0.3.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.11...paigasus-helikon-v0.3.12) - 2026-06-16

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.3.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.10...paigasus-helikon-v0.3.11) - 2026-06-16

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.3.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.9...paigasus-helikon-v0.3.10) - 2026-06-15

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-sessions-sqlite, paigasus-helikon-tools

## [0.3.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.8...paigasus-helikon-v0.3.9) - 2026-06-14

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-tools, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-sessions-sqlite

## [0.3.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.7...paigasus-helikon-v0.3.8) - 2026-06-14

### Other

- updated the following local packages: paigasus-helikon-tools

## [0.3.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.6...paigasus-helikon-v0.3.7) - 2026-06-14

### Added

- *(tools)* SMA-412 add WebFetch + WebSearch network tools ([#76](https://github.com/SMK1085/paigasus-helikon/pull/76))

## [0.3.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.5...paigasus-helikon-v0.3.6) - 2026-06-13

### Other

- Track `paigasus-helikon-tools` 0.1.0 (the `tools` feature now resolves to the
  real sandboxed Read/Write/Edit/Bash implementation); track
  `paigasus-helikon-core` 0.5.1 (SMA-328).

## [0.3.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.4...paigasus-helikon-v0.3.5) - 2026-06-10

### Other

- Re-publish with `paigasus-helikon-mcp = ^0.1.0` so the `mcp` feature
  resolves to the real implementation (SMA-327).

## [0.3.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.3...paigasus-helikon-v0.3.4) - 2026-06-08

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-macros, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-sessions-sqlite

## [0.3.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.2...paigasus-helikon-v0.3.3) - 2026-06-04

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-macros, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-sessions-sqlite

## [0.3.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.1...paigasus-helikon-v0.3.2) - 2026-06-04

### Other

- *(deps)* bump opentelemetry 0.27->0.32 and migrate to the 0.32 SDK API ([#65](https://github.com/SMK1085/paigasus-helikon/pull/65))

## [0.3.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.3.0...paigasus-helikon-v0.3.1) - 2026-06-04

### Other

- updated the following local packages: paigasus-helikon-sessions-sqlite

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.2.4...paigasus-helikon-v0.3.0) - 2026-06-04

### Added

- *(core)* [**breaking**] SMA-324 add multi-agent handoff + AgentAsTool ([#61](https://github.com/SMK1085/paigasus-helikon/pull/61))

## [0.2.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.2.3...paigasus-helikon-v0.2.4) - 2026-06-02

### Other

- *(facade)* SMA-323 add side-by-side parity examples + dispatch benchmark ([#57](https://github.com/SMK1085/paigasus-helikon/pull/57))

## [0.2.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.2.2...paigasus-helikon-v0.2.3) - 2026-06-01

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-macros, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-sessions-sqlite

## [0.2.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.2.1...paigasus-helikon-v0.2.2) - 2026-05-31

### Added

- *(core)* SMA-322 emit opentelemetry genai-semconv spans ([#51](https://github.com/SMK1085/paigasus-helikon/pull/51))

## [0.2.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.2.0...paigasus-helikon-v0.2.1) - 2026-05-30

### Other

- Re-release to refresh feature-gated dependency requirements. The facade now requires `paigasus-helikon-core` `^0.2.3` and `paigasus-helikon-runtime-tokio` `^0.1.1`, so the SMA-346 structured-`AgentError`-at-the-runner-boundary surface is reachable through the facade's `runtime-tokio` feature. No facade source changes; the prior 0.2.0 publish predated the runtime-tokio `0.0.0`→`0.1.x` ascent and still requested the `^0.0.0` stub.

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.1.1...paigasus-helikon-v0.2.0) - 2026-05-29

### Added

- *(core)* [**breaking**] SMA-320 honor output_type<T> with structured validation and one-shot repair ([#43](https://github.com/SMK1085/paigasus-helikon/pull/43))

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-v0.1.0...paigasus-helikon-v0.1.1) - 2026-05-28

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-macros, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-sessions-sqlite

## [0.1.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-v0.1.0) - 2026-05-22

### Added

- *(facade)* SMA-304 add paigasus-helikon facade with feature-gated re-exports

### Other

- *(release)* SMA-347 escape release-plz 0.0.0 trap for core and facade ([#22](https://github.com/SMK1085/paigasus-helikon/pull/22))
- *(workspace)* SMA-335 enforce Conventional Commits (CI + PR title + local hook) ([#12](https://github.com/SMK1085/paigasus-helikon/pull/12))
- release v0.0.0 ([#6](https://github.com/SMK1085/paigasus-helikon/pull/6))
- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
- *(readme)* SMA-304 clarify pre-release version in install snippet

## [0.0.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-v0.0.0) - 2026-05-17

### Added

- *(facade)* SMA-304 add paigasus-helikon facade with feature-gated re-exports

### Other

- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
- *(readme)* SMA-304 clarify pre-release version in install snippet
