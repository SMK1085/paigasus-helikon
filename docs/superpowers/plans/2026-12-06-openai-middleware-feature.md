# SMA-897 providers-openai compiles with async-openai `middleware` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `paigasus-helikon-providers-openai` compiles with async-openai's `middleware` feature, and a required CI gate keeps it that way.

**Architecture:** Delete the exhaustive `OpenAIError` match. `map_error_status` calls `map_api_error_response` directly, so no code names `OpenAIError`. A `cargo check` step in the `build-no-default-features` job compiles the crate with `async-openai/middleware`.

**Tech Stack:** Rust (MSRV 1.94), async-openai 0.43, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-06-openai-middleware-feature-design.md`

## Global Constraints

- No public API change. No version bump in any `Cargo.toml`. No dev-dependency change.
- The mapping of an HTTP error response does not change.
- Commit format `<type>(<scope>): SMA-897 <lowercase subject>`. Scopes: `providers-openai`, `ci`, `spec`, `plan` (all in `.versionrc`).
- Run `cargo fmt --all` and clippy before each commit (the pre-commit hook is a no-op).
- Do not `cd` out of the worktree. Do not run git commands that move HEAD to another branch.

## Review Focus

- A 4xx body that is a valid OpenAI error object: same `ModelError` as before (covered by the rewritten tests and the existing `transport.rs` tests).
- A 4xx body that is not an error object: unchanged `malformed openai error response` path (existing `transport.rs` tests).
- `Retry-After` on a 429: still passed through (existing `transport.rs` tests).
- The crate built without `middleware`: still compiles with no `unused` warning (clippy gate).
- `async-openai/full`: compiles (one manual check, recorded in the PR body).

---

### Task 1: Remove the `OpenAIError` match

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/error.rs` (whole file: module doc, `map_openai_error`, `map_api_error_response`, `mod tests`)
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/transport.rs:8` (import) and `:97-104` (`map_error_status`)

**Interfaces:**
- Produces: `pub(crate) fn map_api_error_response(resp: ApiErrorResponse, retry_after_ms: Option<u64>) -> ModelError` in `src/error.rs` (body unchanged).
- Removes: `map_openai_error`.

- [ ] **Step 1: Confirm the failing check**

Run: `cargo check -p paigasus-helikon-providers-openai --all-targets --features async-openai/middleware`
Expected: FAIL with `E0004: non-exhaustive patterns: OpenAIError::Boxed(_) not covered`.

- [ ] **Step 2: Change `src/error.rs`**

- Delete `map_openai_error`. Make `map_api_error_response` `pub(crate)` and move the mapping list from the old doc comment onto it (drop the `Reqwest` / `StreamError` / `JSONDeserialize` / "Everything else" lines; keep the `ApiError` lines, phrased for an HTTP error object).
- Module doc: it maps an OpenAI HTTP error object (`ApiErrorResponse`) into `ModelError`. Keep the ADR-10 / retry paragraph. Add one sentence: the crate does not match on `OpenAIError`, so it compiles with every async-openai feature set (SMA-897).
- Change the `use` line to `use async_openai::error::ApiErrorResponse;`.
- Tests: `api_response` returns `ApiErrorResponse` (not `OpenAIError`). The seven tests `maps_context_length_exceeded`, `maps_content_filter_to_refused`, `maps_401_to_refused`, `maps_429_to_rate_limited`, `maps_503_to_unavailable`, `maps_500_501_505_to_unavailable`, `maps_generic_api_error_to_other` call `map_api_error_response(e, None)` with the same assertions. Delete `maps_json_deserialize_to_other` and `maps_stream_error_to_transport`.

- [ ] **Step 3: Change `src/backend/transport.rs`**

`map_error_status` calls `map_api_error_response(ApiErrorResponse { status_code: status, api_error: wrapped.error }, retry_after_ms)`. Import line: `use async_openai::error::{ApiErrorResponse, WrappedError};` and import `map_api_error_response` instead of `map_openai_error`.

- [ ] **Step 4: Verify**

Run each; all must pass:
- `cargo check -p paigasus-helikon-providers-openai --all-targets --features async-openai/middleware` → PASS
- `cargo check -p paigasus-helikon-providers-openai --all-targets --features async-openai/full` → record PASS/FAIL for the PR body
- `cargo test -p paigasus-helikon-providers-openai` → PASS
- `cargo clippy -p paigasus-helikon-providers-openai --all-features --all-targets -- -D warnings` → PASS
- `git grep -n OpenAIError crates/` → only doc text or nothing; no code use

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add crates/paigasus-helikon-providers-openai/src/error.rs crates/paigasus-helikon-providers-openai/src/backend/transport.rs
git commit -m "fix(providers-openai): SMA-897 map the http error object directly so no OpenAIError match remains"
```

### Task 2: CI guard and runbook

**Files:**
- Modify: `.github/workflows/ci.yml` (job `build-no-default-features`, after the `providers-anthropic` steps, before the first `Assert` step)
- Modify: `docs/runbooks/ci-architecture.md:11` (the `build-no-default-features` description)

**Interfaces:**
- Consumes: Task 1 (the check passes only after it).

- [ ] **Step 1: Add the step**

```yaml
      # SMA-897: a user's build can turn on async-openai's `middleware` feature
      # (or `full`), which adds the `OpenAIError::Boxed` variant. Cargo unifies
      # features, so an exhaustive `OpenAIError` match in this crate would stop
      # compiling for that user. No other job builds that combination.
      - run: cargo check -p paigasus-helikon-providers-openai --all-targets --features async-openai/middleware
```

- [ ] **Step 2: Update the runbook**

In `docs/runbooks/ci-architecture.md` line 11, inside the `build-no-default-features` parenthesis, after the SMA-822 clause, add: `, and (SMA-897) a `cargo check` of `paigasus-helikon-providers-openai` with async-openai's `middleware` feature, which adds the `OpenAIError::Boxed` variant`.

- [ ] **Step 3: Verify**

- `python3 -c "import yaml,sys; yaml.safe_load(open('.github/workflows/ci.yml'))"` → no error
- `npx markdownlint-cli2 docs/runbooks/ci-architecture.md` → `Linting: 1 file(s)`, 0 errors
- `bash scripts/check-cargo-profile-env-sync.sh` → PASS

- [ ] **Step 4: Commit**

```bash
git add .github/workflows/ci.yml docs/runbooks/ci-architecture.md
git commit -m "ci(ci): SMA-897 check providers-openai with the async-openai middleware feature"
```
