# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.2.7...paigasus-helikon-macros-v0.2.8) - 2026-12-24

### Fixed

- *(providers-openai)* in-band api_error rule, tolerant 4xx read, provider name, url redaction ([#530](https://github.com/SMK1085/paigasus-helikon/pull/530))

## [0.2.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.2.6...paigasus-helikon-macros-v0.2.7) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))

### Upgrade notes

- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.2.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.2.5...paigasus-helikon-macros-v0.2.6) - 2026-11-12

### Other

- *(deps)* SMA-763 ignore rustsec-2026-0459 until sqlx allows libsqlite3-sys 0.39 ([#334](https://github.com/SMK1085/paigasus-helikon/pull/334))

## [0.2.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.2.4...paigasus-helikon-macros-v0.2.5) - 2026-09-05

### Other

- *(docs)* SMA-574 drop the hand-maintained version column from the crate roster ([#231](https://github.com/SMK1085/paigasus-helikon/pull/231))

## [0.2.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.2.3...paigasus-helikon-macros-v0.2.4) - 2026-08-04

### Other

- *(deps)* bump syn to 3, jsonschema to 0.49, base64 to 0.23 ([#168](https://github.com/SMK1085/paigasus-helikon/pull/168))

## [0.2.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.2.2...paigasus-helikon-macros-v0.2.3) - 2026-06-16

### Other

- *(repo)* SMA-424 refresh crate READMEs to match the shipped surface ([#93](https://github.com/SMK1085/paigasus-helikon/pull/93))

## [0.2.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.2.1...paigasus-helikon-macros-v0.2.2) - 2026-06-08

### Added

- *(core)* SMA-326 add guardrails, hooks & permission policy ([#71](https://github.com/SMK1085/paigasus-helikon/pull/71))

## [0.2.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.2.0...paigasus-helikon-macros-v0.2.1) - 2026-06-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.1.4...paigasus-helikon-macros-v0.2.0) - 2026-06-04

### Added

- *(core)* [**breaking**] SMA-324 add multi-agent handoff + AgentAsTool ([#61](https://github.com/SMK1085/paigasus-helikon/pull/61))

## [0.1.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.1.3...paigasus-helikon-macros-v0.1.4) - 2026-06-01

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.1.2...paigasus-helikon-macros-v0.1.3) - 2026-05-31

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.1.1...paigasus-helikon-macros-v0.1.2) - 2026-05-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-macros-v0.1.0...paigasus-helikon-macros-v0.1.1) - 2026-05-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-macros-v0.1.0) - 2026-05-22

### Added

- *(macros)* SMA-315 add #[tool] proc-macro and tools! companion macro ([#24](https://github.com/SMK1085/paigasus-helikon/pull/24))
- *(macros)* SMA-304 add paigasus-helikon-macros proc-macro stub

### Other

- *(release)* SMA-350 unblock release-plz for macros and migrate to client-id ([#25](https://github.com/SMK1085/paigasus-helikon/pull/25))
- release v0.0.0 ([#6](https://github.com/SMK1085/paigasus-helikon/pull/6))
- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))

## [0.0.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-macros-v0.0.0) - 2026-05-17

### Added

- *(macros)* SMA-304 add paigasus-helikon-macros proc-macro stub

### Other

- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
