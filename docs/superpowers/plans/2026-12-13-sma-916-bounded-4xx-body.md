# SMA-916 Bounded Error Body Read Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Put the 2 s and 16 KiB limits of SMA-914 on the read of every OpenAI error body, and map the error from the status when a limit stops the read.

**Architecture:** `post_sse` gets one read path for every status that is not 2xx or 5xx. `read_limited_body` returns the stop reason as its error, and `map_error_status` uses it for the fallback text. 401 and 403 join 429 and 402 in the tolerant read of the `error` object.

**Tech Stack:** Rust (MSRV 1.94), reqwest, tokio, serde_json, wiremock.

**Spec:** `docs/superpowers/specs/2026-12-13-sma-916-bounded-4xx-body-design.md`. Read it with this plan.

## Global Constraints

- Worktree: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-916-error-body-limit`. Use worktree-absolute paths for every file write. Below, `openai/` means `crates/paigasus-helikon-providers-openai/`.
- **Git safety:** never run `git checkout`, `switch`, `reset`, `rebase`, `stash` or `merge`. Only `git add <explicit paths>` and `git commit`. Never `git add -A`.
- Work synchronously in the foreground. Do not end a task while a `cargo` command still runs.
- No version bump in any `Cargo.toml`. No new dependency. No public API change.
- Commit format: `<type>(<scope>): SMA-916 <lowercase verb> ...`, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-openai --all-features --all-targets -- -D warnings`.
- Limits: `ERROR_BODY_TIMEOUT = Duration::from_secs(2)`, `ERROR_BODY_MAX_BYTES = 16 * 1024`.
- Stop reasons (exact): `timeout`, `too_large`, `read_error`.
- No response body text in a log line. No body text in an error text, unless it is the `message` of a parsed `error` object.
- A 5xx maps from the status alone, with no body read.
- Comments, docs and CHANGELOG use ASD-STE100 Simplified Technical English.

## Review Focus

1. **A body that arrives slowly but never stops** (one byte each 500 ms): the limit is for the whole read, so the call ends in about 2 s. Test: Task 2 `trickled_400_body_stops_at_the_time_limit`.
2. **A cancel during a stalled body read:** the stream ends at once with no item. Test: Task 2 `cancel_stops_a_stalled_body_read`.
3. **The Responses backend:** it uses the same transport and must have the same limits. Test: Task 2 `stalled_400_on_the_responses_api`.
4. **`RetryingModel` with a 400 whose body is cut:** one request, not three. Test: Task 2 `cut_400_body_is_not_retried`.
5. **A 401 with an empty body or with `{"error":"text"}`:** `Refused` with text A, not `Other`. Test: Task 2 `status_401_and_403_give_refused`.

---

### Task 1: Shared raw-socket test helpers

**Files:**

- Create: `openai/tests/common/mod.rs`
- Modify: `openai/tests/quota_wire.rs`, `openai/tests/responses_transport_error.rs`

**Interfaces (produces, all `pub`, in `tests/common/mod.rs`, file starts with a `//!` doc and `#![allow(dead_code)]`):**

- `fn request() -> ModelRequest` (moved from `quota_wire.rs`)
- `async fn first_item<M: Model>(model: &M) -> Result<ModelEvent, ModelError>` (moved)
- `async fn accept_request(listener: &TcpListener) -> TcpStream` (moved; it now borrows the listener, so that one server can accept more than one connection)
- `fn padded_json_body(body: &str, len: usize) -> Vec<u8>` (from `padded_quota_body`; `body` ends with `}`; spaces go before that last `}`)

- [ ] **Step 1:** Move the helpers. Both files get `mod common;` and use the shared copies. In `responses_transport_error.rs`, replace only the request read inside `serve_cut_body` and the inline `ModelRequest` in `collect`. Change no assertion and no test name.
- [ ] **Step 2:** Run `cargo test -p paigasus-helikon-providers-openai --test quota_wire --test responses_transport_error`. Expected: PASS, with the same number of tests as before the move (record both counts).
- [ ] **Step 3:** Run fmt and clippy (Global Constraints). Commit: `test(providers-openai): SMA-916 share the raw socket test helpers`.

### Task 2: One bounded read for every error status

**Files:**

- Modify: `openai/src/backend/transport.rs`, `openai/src/backend/inband.rs` (parity test argument only), `openai/src/error.rs` (docs only, if a sentence becomes false)
- Create: `openai/tests/error_body_limit_wire.rs`

**Interfaces:**

- Consumes: the Task 1 helpers.
- Produces:
  - `async fn read_limited_body(response: reqwest::Response) -> Result<Vec<u8>, &'static str>`
  - `pub(crate) fn map_error_status(status: StatusCode, headers: &HeaderMap, body: Result<&[u8], &'static str>) -> ModelError`

- [ ] **Step 1: Write the wire tests** in `tests/error_body_limit_wire.rs`. The module doc says HAND-AUTHORED, as in `quota_wire.rs`. Stall servers send `content-length: 4096` and 40 body bytes, then hold the socket for 30 s. Each stall test has an outer limit of 20 s and asserts `elapsed < 10 s`.

| Test | Server | Assertion |
|---|---|---|
| `stalled_400_body_gives_other` | stall, 400 | `Other`, text is `openai error response body not read (status 400 Bad Request, timeout)` |
| `stalled_401_and_403_bodies_give_refused` | stall | `Refused`, reason is `openai http 401 Unauthorized: error body not read (timeout)`, and the same form with `403 Forbidden` |
| `stalled_400_on_the_responses_api` | stall, `OpenAiModel::responses` | as the first row |
| `trickled_400_body_stops_at_the_time_limit` | 400, `content-length: 4096`, one byte each 500 ms until the write fails or 30 s pass | as the first row |
| `cut_400_body_gives_other` | 400, 40 of 4096 bytes, then shutdown | `Other`, text contains `read_error` |
| `cut_400_body_is_not_retried` | as above, accept loop with an `AtomicUsize` counter, `RetryingModel` with 3 attempts and 1 ms base delay | `Other`, counter is 1 |
| `body_over_the_limit_loses_its_code` | wiremock 400, `context_length_exceeded` object padded to 16 385 bytes | `Other`, text contains `too_large` |
| `body_at_the_limit_keeps_its_code` (control) | the same at 16 384 bytes | `ContextLengthExceeded` |
| `chunked_400_body_keeps_its_code` (control) | chunked, small chunks with 10 ms between them | `ContextLengthExceeded` |
| `cancel_stops_a_stalled_body_read` | stall, 400; cancel the token 300 ms after `invoke` starts | the stream ends with no item, in less than 1.5 s |

- [ ] **Step 2:** Run `cargo test -p paigasus-helikon-providers-openai --test error_body_limit_wire`. Expected on the old code: the first seven rows FAIL; the two controls and the cancel test PASS. Record the result. If another test passes or fails, stop and find the cause.
- [ ] **Step 3: Write the unit tests** in `transport.rs`:
  - `stopped_read_gives_other_with_the_reason`: `Err("timeout")` for 304, 400, 404, 413, 422 → `Other`; the text contains `body not read`, the status number and `timeout`, and not `malformed`.
  - `stopped_read_keeps_429_and_402`: 429 with `Retry-After: 7` → `RateLimited { Some(7000) }`; 402 → `QuotaExceeded` with `openai http 402 payment required`.
  - `status_401_and_403_give_refused`, for both statuses: `Err("too_large")` → text B. `Ok(b"")`, `Ok(b"<html>SMA916_SENTINEL</html>")` and `Ok(br#"{"error":"text"}"#)` → text A with the byte count and no sentinel. `{"error":{"message":"No credentials","code":401}}` → `Refused` with reason `No credentials`. `{"error":{"message":"m","code":403,"type":"insufficient_quota"}}` → `QuotaExceeded { "m" }`.
  - `stopped_read_logs_the_status_and_no_body`: use `crate::test_tracing` as the tests in `backend/test_support.rs` do. A wiremock 400 with a sentinel body over 16 KiB gives one `error body not read` DEBUG line with `status` 400 and `reason` `too_large`. No captured line holds the sentinel.
- [ ] **Step 4: Implement.**
  - Rename the two constants (Global Constraints) and correct their docs, because they are no longer only for a 429.
  - `post_sse`: 5xx returns `ModelError::Unavailable` before any read. Every other non-2xx status uses `read_limited_body` and then `map_error_status`.
  - `read_limited_body`: the DEBUG line gets the field `status` (the number). Keep the target and the message.
  - `map_error_status`: 429, 402, 401 and 403 use the tolerant branch. Fallback texts for 401 and 403, where `S` is the `StatusCode` display: text A `openai http S: no openai error object (N bytes)`, text B `openai http S: error body not read (R)`. Other statuses: `Ok` keeps the strict parse and the "malformed" text; `Err(R)` gives `openai error response body not read (status S, R)`.
  - Existing call sites pass `Ok(..)`. Correct the docs of `post_sse`, `map_error_status` and `a_429_is_rate_limited_for_any_body`.
- [ ] **Step 5:** Run `cargo test -p paigasus-helikon-providers-openai --all-features`. Expected: PASS, including the unchanged assertions in `quota_wire.rs` and the parity test in `inband.rs`.
- [ ] **Step 6: Mutation check.** One at a time, then restore each: (a) `ERROR_BODY_TIMEOUT` = 60 s, (b) `>` to `>=` in the size check, (c) remove 401 and 403 from the tolerant branch. Each must fail at least one test. Report which.
- [ ] **Step 7:** Run fmt, clippy and `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-openai --all-features --no-deps`. Commit: `fix(providers-openai): SMA-916 limit the read of every error body`.

### Task 3: Documents

**Files:**

- Modify: `openai/README.md`, `openai/CHANGELOG.md` (`## [Unreleased]`), `docs/book/src/concepts/model-providers.md`

**Interfaces:** Consumes the behavior and the exact texts of Task 2.

- [ ] **Step 1:** README and the book, the paragraph about the 16 KiB read: it now covers every error status except 5xx. Give the fallback for 429, 402, 401 and 403, and for another status. Keep the LiteLLM sentences in the README paragraph.
- [ ] **Step 2:** README and the book, the sentence `The HTTP path does the same for status 429 and 402.`: name 429, 402, 401 and 403. The next sentence (`For another status ... Other`) stays.
- [ ] **Step 3:** CHANGELOG under `[Unreleased]`: `### Fixed` with one entry, and `### Upgrade notes` with one entry for each of the three items of spec section 5.4. The first entry names 408, 409 and 425.
- [ ] **Step 4:** Run `npx markdownlint-cli2 crates/paigasus-helikon-providers-openai/README.md docs/book/src/concepts/model-providers.md` (run `npm ci` first if it is not installed; confirm that the `Linting:` count is not 0) and `mdbook build docs/book`. Expected: no issue and no warning.
- [ ] **Step 5:** Commit: `docs(providers-openai): SMA-916 describe the error body limits`.
