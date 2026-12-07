# SMA-897: providers-openai compiles with async-openai's `middleware` feature

Status: draft, revised after the spec challenge. Size: a small change.

## Intent

`paigasus-helikon-providers-openai` must compile when a user's build turns on
the `middleware` feature of `async-openai` (directly, or through `full`).
Cargo unifies features across the build. The user cannot turn the feature off
for our crate only, so today the user cannot use both crates together.

## Current state

- `async-openai` 0.43.0 adds `OpenAIError::Boxed(Box<dyn Error + Send + Sync>)`
  under `#[cfg(feature = "middleware")]`. `full` includes `middleware`.
- `src/error.rs` `map_openai_error` matches every `OpenAIError` variant with no
  wildcard arm. It is the only `OpenAIError` match in the workspace. Only this
  crate depends on `async-openai` directly.
- Reproduced on `main` (0022b459):
  `cargo check -p paigasus-helikon-providers-openai --features async-openai/middleware`
  fails with `E0004: non-exhaustive patterns: OpenAIError::Boxed(_) not covered`
  at `src/error.rs:31`.
- The ticket also names `openai_error_source` in `src/backend/responses.rs`.
  SMA-893 (#444) removed it.
- Since SMA-893 the crate sends requests with its own `reqwest` transport. It
  does not call the `async-openai` client. `map_openai_error` has one
  production call site: `src/backend/transport.rs` `map_error_status`. That
  call always wraps the value in `OpenAIError::ApiError` and passes it in. So
  the six other arms (`Reqwest`, `JSONDeserialize`, `StreamError`,
  `InvalidArgument`, `FileSaveError`, `FileReadError`) have no production
  path. The SMA-893 spec kept them only "for exhaustiveness (see SMA-897)".

## Goals

- The crate compiles with and without `async-openai/middleware`.
- A required CI gate fails if a later change brings back an exhaustive
  `OpenAIError` match.

## Non-goals

- No support for async-openai's tower middleware in our transport.
- No change to the mapping of an HTTP error response (the live path).
- No public API change. No hand-bumped version. The commit type is
  `fix(providers-openai)`, so release-plz gives a patch bump and cascades.

## Approaches

1. **Wildcard arm** `#[allow(unreachable_patterns)] other => Other(...)` in
   the existing match. Rejected: it keeps six dead arms and their tests, keeps
   a dependency on a foreign enum with feature-gated variants, and formats the
   `Display` of an unknown value into the error text.
2. **Wildcard arm + a new CI step** with
   `--features async-openai/middleware`. Rejected for the same reasons, plus
   a `ci.yml` change.
3. **Match `Boxed` by name.** Not possible: our crate cannot test a feature of
   another crate with `#[cfg]`.
4. **Delete the `OpenAIError` match (pick).** `map_error_status` calls
   `map_api_error_response` directly. `map_openai_error` and its dead arms go
   away. No code in the crate names `OpenAIError`, so the crate compiles with
   any async-openai feature set. This is the smallest correct change, and it
   removes code.

## Design

- `src/error.rs`:
  - Delete `map_openai_error`.
  - Make `map_api_error_response` `pub(crate)`. Keep its logic unchanged.
    Its signature stays `(ApiErrorResponse, Option<u64>) -> ModelError`.
  - Update the module doc comment: the module maps an OpenAI HTTP error
    object, not an `OpenAIError`.
  - Delete the tests of the dead arms (`maps_json_deserialize_to_other`,
    `maps_stream_error_to_transport`). Rewrite the other tests to call
    `map_api_error_response` with the same inputs and the same assertions.
- `src/backend/transport.rs` `map_error_status`: call
  `map_api_error_response(ApiErrorResponse { status_code, api_error }, retry_after_ms)`.
  Remove the `OpenAIError` import.
- Regression guard (Goal 2), decided at Gate 1: a CI step, **not** a
  dev-dependency. A dev-dependency would make the `docs` job lose its cache hit
  for async-openai on each run (the `clippy` writer would build async-openai
  with `middleware`, and `docs` without).
  - Add one step to the required `build-no-default-features` job in
    `.github/workflows/ci.yml`:
    `cargo check -p paigasus-helikon-providers-openai --all-targets --features async-openai/middleware`,
    with a comment that names SMA-897. That job already holds the
    feature-combination guards and has its own cache key, so the shared
    `metadata` cache of `clippy` and `docs` does not change.
  - A reintroduced exhaustive `OpenAIError` match then fails this step with
    E0004.
  - The build **without** `middleware` stays covered by every other job.
  - Add the step to the `build-no-default-features` description in
    `docs/runbooks/ci-architecture.md`.
- Facts on publishing and supply chain: no manifest change, so no publish,
  `Cargo.lock`, `deny`, `audit` or semver-checks effect. `middleware` adds no
  package, because `_api` already pulls `tower`. The step needs no new crate
  download.
- Commit types: `fix(providers-openai)` for the code, `ci(workflows)` for the
  CI step (verify against `.versionrc`).
- No book or README edit: no user-facing API or usage changes. Deliberate.

## Accepted trade-offs

- The `build-no-default-features` job gets one more `cargo check`. It adds
  async-openai with `middleware` (check mode) to that job's own cache entry.

## Left to the builder

- Run `cargo check -p paigasus-helikon-providers-openai --all-targets --features async-openai/full`
  once and record the result in the PR body. Do not use `full` in the CI
  step (it adds `tokio-tungstenite` 0.28 and other packages).
- Confirm that the new CI command fails on `main` (E0004) and passes on the
  branch.
- Confirm that `git grep OpenAIError crates/` finds no match in code.
