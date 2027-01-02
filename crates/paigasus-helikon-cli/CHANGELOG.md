# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.86](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.85...paigasus-helikon-cli-v0.1.86) - 2027-01-02

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.85](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.84...paigasus-helikon-cli-v0.1.85) - 2026-12-31

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-evals, paigasus-helikon-mcp

## [0.1.84](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.83...paigasus-helikon-cli-v0.1.84) - 2026-12-29

### Other

- update Cargo.lock dependencies

## [0.1.83](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.82...paigasus-helikon-cli-v0.1.83) - 2026-12-28

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.82](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.81...paigasus-helikon-cli-v0.1.82) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.81](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.80...paigasus-helikon-cli-v0.1.81) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.80](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.79...paigasus-helikon-cli-v0.1.80) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.79](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.78...paigasus-helikon-cli-v0.1.79) - 2026-12-25

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.78](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.77...paigasus-helikon-cli-v0.1.78) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic

## [0.1.77](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.76...paigasus-helikon-cli-v0.1.77) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.76](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.75...paigasus-helikon-cli-v0.1.76) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))

### Upgrade notes

- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.1.75](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.74...paigasus-helikon-cli-v0.1.75) - 2026-12-21

### Fixed

- *(providers-openai)* SMA-962 move examples, docs and cli off the retired openai models ([#508](https://github.com/SMK1085/paigasus-helikon/pull/508))

### Upgrade notes

- SMA-962: `provider = "openai"` now uses the OpenAI Responses API (`/responses`). Before, it used Chat Completions. A server set with `OPENAI_BASE_URL` must serve `/responses`. A server that serves only Chat Completions no longer works.
- SMA-962: the CLI does not set `store`. OpenAI therefore stores the CLI responses, because the API default for `store` is `true`.

## [0.1.74](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.73...paigasus-helikon-cli-v0.1.74) - 2026-12-19

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp

## [0.1.73](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.72...paigasus-helikon-cli-v0.1.73) - 2026-12-18

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic

## [0.1.72](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.71...paigasus-helikon-cli-v0.1.72) - 2026-12-16

### Other

- update Cargo.lock dependencies

## [0.1.71](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.70...paigasus-helikon-cli-v0.1.71) - 2026-12-14

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.70](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.69...paigasus-helikon-cli-v0.1.70) - 2026-12-13

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.69](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.68...paigasus-helikon-cli-v0.1.69) - 2026-12-13

### Other

- update Cargo.lock dependencies

## [0.1.68](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.67...paigasus-helikon-cli-v0.1.68) - 2026-12-08

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic

## [0.1.67](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.66...paigasus-helikon-cli-v0.1.67) - 2026-12-07

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.1.66](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.65...paigasus-helikon-cli-v0.1.66) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.1.65](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.64...paigasus-helikon-cli-v0.1.65) - 2026-12-07

### Other

- update Cargo.lock dependencies

## [0.1.64](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.63...paigasus-helikon-cli-v0.1.64) - 2026-12-06

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai, paigasus-helikon-evals, paigasus-helikon-mcp

## [0.1.63](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.62...paigasus-helikon-cli-v0.1.63) - 2026-12-05

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.1.62](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.61...paigasus-helikon-cli-v0.1.62) - 2026-12-04

### Other

- update Cargo.lock dependencies

## [0.1.61](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.60...paigasus-helikon-cli-v0.1.61) - 2026-11-30

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.60](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.59...paigasus-helikon-cli-v0.1.60) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.59](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.58...paigasus-helikon-cli-v0.1.59) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.58](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.57...paigasus-helikon-cli-v0.1.58) - 2026-11-28

### Other

- update Cargo.lock dependencies

## [0.1.57](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.56...paigasus-helikon-cli-v0.1.57) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.56](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.55...paigasus-helikon-cli-v0.1.56) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-providers-anthropic, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-openai

## [0.1.55](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.54...paigasus-helikon-cli-v0.1.55) - 2026-11-27

### Other

- *(release)* SMA-868 move to `paigasus-helikon-providers-anthropic` 0.4.0 and `paigasus-helikon-core` 0.8.4

## [0.1.54](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.53...paigasus-helikon-cli-v0.1.54) - 2026-11-26

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.1.53](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.52...paigasus-helikon-cli-v0.1.53) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-openai

## [0.1.52](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.51...paigasus-helikon-cli-v0.1.52) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-evals, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.51](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.50...paigasus-helikon-cli-v0.1.51) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.50](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.49...paigasus-helikon-cli-v0.1.50) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.1.49](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.48...paigasus-helikon-cli-v0.1.49) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.48](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.47...paigasus-helikon-cli-v0.1.48) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.47](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.46...paigasus-helikon-cli-v0.1.47) - 2026-11-21

### Fixed

- *(providers)* SMA-827 round trip gemini thought signatures through a provider data part ([#373](https://github.com/SMK1085/paigasus-helikon/pull/373))

## [0.1.46](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.45...paigasus-helikon-cli-v0.1.46) - 2026-11-21

### Other

- Moves to the new breaking versions of the `paigasus-helikon-*` library crates. Versions 0.1.44 and 0.1.45 need versions that are now yanked, so they install only with `cargo install --locked`.

## [0.1.45](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.44...paigasus-helikon-cli-v0.1.45) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.1.44](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.43...paigasus-helikon-cli-v0.1.44) - 2026-11-20

### Other

- update Cargo.lock dependencies

## [0.1.43](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.42...paigasus-helikon-cli-v0.1.43) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-evals

## [0.1.42](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.41...paigasus-helikon-cli-v0.1.42) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.1.41](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.40...paigasus-helikon-cli-v0.1.41) - 2026-11-20

### Added

- *(core)* SMA-804 add a turn-boundary checkpoint to runcontext ([#346](https://github.com/SMK1085/paigasus-helikon/pull/346))

## [0.1.40](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.39...paigasus-helikon-cli-v0.1.40) - 2026-11-16

### Other

- update Cargo.lock dependencies

## [0.1.39](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.38...paigasus-helikon-cli-v0.1.39) - 2026-11-12

### Other

- update Cargo.lock dependencies

## [0.1.38](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.37...paigasus-helikon-cli-v0.1.38) - 2026-11-07

### Other

- update Cargo.lock dependencies

## [0.1.37](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.36...paigasus-helikon-cli-v0.1.37) - 2026-10-30

### Other

- update Cargo.lock dependencies

## [0.1.36](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.35...paigasus-helikon-cli-v0.1.36) - 2026-10-24

### Other

- update Cargo.lock dependencies

## [0.1.35](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.34...paigasus-helikon-cli-v0.1.35) - 2026-10-16

### Other

- update Cargo.lock dependencies

## [0.1.34](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.33...paigasus-helikon-cli-v0.1.34) - 2026-10-13

### Other

- update Cargo.lock dependencies

## [0.1.33](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.32...paigasus-helikon-cli-v0.1.33) - 2026-10-01

### Other

- update Cargo.lock dependencies

## [0.1.32](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.31...paigasus-helikon-cli-v0.1.32) - 2026-09-27

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.31](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.30...paigasus-helikon-cli-v0.1.31) - 2026-09-26

### Other

- update Cargo.lock dependencies

## [0.1.30](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.29...paigasus-helikon-cli-v0.1.30) - 2026-09-22

### Other

- updated the following local packages: paigasus-helikon-evals

## [0.1.29](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.28...paigasus-helikon-cli-v0.1.29) - 2026-09-17

### Other

- update Cargo.lock dependencies

## [0.1.28](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.27...paigasus-helikon-cli-v0.1.28) - 2026-09-09

### Other

- update Cargo.lock dependencies

## [0.1.27](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.26...paigasus-helikon-cli-v0.1.27) - 2026-09-07

### Other

- update Cargo.lock dependencies

## [0.1.26](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.25...paigasus-helikon-cli-v0.1.26) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic

## [0.1.25](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.24...paigasus-helikon-cli-v0.1.25) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.24](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.23...paigasus-helikon-cli-v0.1.24) - 2026-09-05

### Other

- update Cargo.lock dependencies

## [0.1.23](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.22...paigasus-helikon-cli-v0.1.23) - 2026-09-05

### Other

- update Cargo.lock dependencies

## [0.1.22](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.21...paigasus-helikon-cli-v0.1.22) - 2026-09-02

### Other

- update Cargo.lock dependencies

## [0.1.21](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.20...paigasus-helikon-cli-v0.1.21) - 2026-08-29

### Other

- update Cargo.lock dependencies

## [0.1.20](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.19...paigasus-helikon-cli-v0.1.20) - 2026-08-23

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.19](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.18...paigasus-helikon-cli-v0.1.19) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.17...paigasus-helikon-cli-v0.1.18) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-runtime-tokio, paigasus-helikon-evals

## [0.1.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.16...paigasus-helikon-cli-v0.1.17) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-openai, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic

## [0.1.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.15...paigasus-helikon-cli-v0.1.16) - 2026-08-20

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.14...paigasus-helikon-cli-v0.1.15) - 2026-08-18

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.13...paigasus-helikon-cli-v0.1.14) - 2026-08-17

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.1.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.12...paigasus-helikon-cli-v0.1.13) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-providers-openai

## [0.1.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.11...paigasus-helikon-cli-v0.1.12) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.10...paigasus-helikon-cli-v0.1.11) - 2026-08-14

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.9...paigasus-helikon-cli-v0.1.10) - 2026-08-13

### Other

- update Cargo.lock dependencies

## [0.1.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.8...paigasus-helikon-cli-v0.1.9) - 2026-08-07

### Other

- update Cargo.lock dependencies

## [0.1.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.7...paigasus-helikon-cli-v0.1.8) - 2026-08-07

### Other

- update Cargo.lock dependencies

## [0.1.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.6...paigasus-helikon-cli-v0.1.7) - 2026-08-04

### Other

- update Cargo.lock dependencies

## [0.1.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.5...paigasus-helikon-cli-v0.1.6) - 2026-07-18

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.1.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.4...paigasus-helikon-cli-v0.1.5) - 2026-07-18

### Other

- update Cargo.lock dependencies

## [0.1.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.3...paigasus-helikon-cli-v0.1.4) - 2026-07-13

### Other

- update Cargo.lock dependencies

## [0.1.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.2...paigasus-helikon-cli-v0.1.3) - 2026-07-12

### Other

- update Cargo.lock dependencies

## [0.1.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.1...paigasus-helikon-cli-v0.1.2) - 2026-07-09

### Other

- update Cargo.lock dependencies

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-cli-v0.1.0...paigasus-helikon-cli-v0.1.1) - 2026-07-07

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-evals, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-providers-openai

## [0.0.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-cli-v0.0.0) - 2026-05-17

### Added

- *(cli)* SMA-304 add cli crate with helikon and paigasus-helikon binaries

### Other

- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
