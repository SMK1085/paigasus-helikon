# SMA-1046 Bearer Layer and Health Route Implementation Plan

**Goal:** A developer protects a Helikon agent server with one ready bearer layer, and a probe can check the server with no credential.

**Spec:** SMA-1038 design, part 1, sections 9.4, 10.1 and 17 (repository paigasus-core), and ADR-0034. The gateway sends no principal.

**Architecture:** `BearerAuth` implements the `AuthLayer` trait of each runtime. Its framework-free part is `bearer.rs`, with one equal copy in each runtime crate. The health route is outside the authentication. One test file in `tests/runtime-http-conformance` makes the same assertions against both servers.

## Rules

- An empty value, a missing file and an unset variable are errors when the layer is made. No constructor gives an open server.
- The layer keeps a SHA-256 digest and compares digests with `subtle`. No log line, error or `Debug` output holds the value.
- The layer inserts no `Principal`. A request with `X-Session-Id` gets 403, unless the developer calls `allow_unbound_sessions()`.
- The body of `GET /healthz` is the constant `{"status":"ok"}`.
- The health route is on for a server that Helikon starts, and off for `router()` and `configure()`.
- No version bump by hand. No change in `paigasus-helikon-core`.

## Tasks

- [x] `bearer.rs` with unit tests in both crates; `impl AuthLayer for BearerAuth` in `auth.rs`.
- [x] `handlers/health.rs`; the builder method `health_route(bool)`; `with_health_route` (axum) and `configure_health` (actix) for other apps; the OpenAPI entry.
- [x] `tests/runtime-http-conformance/tests/bearer_and_health.rs`: 401 on each route, no principal, health with and without the layer, log capture at level TRACE, equal copies of `bearer.rs`.
- [x] Example, READMEs, the server page and the new book page "Run a Helikon agent behind the Paigasus gateway".
- [ ] After SMA-1066: the book page serves AG-UI.
