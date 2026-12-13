# SMA-939 Bounded Error Body Read in Three Adapters Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Put a 2 s and a 16 KiB limit on the read of every error body in the Anthropic, Gemini and LiteLLM adapters, map the error from the status when the read stops, and let a cancel stop the read.

**Architecture:** Each crate gets a private `src/error_body.rs` with the reader of the OpenAI adapter. The reader returns the stop reason as its error. The classifier of each crate takes `Result<&[u8], &'static str>` and gives the result of the status for `Err`.

**Tech Stack:** Rust (MSRV 1.94), reqwest, tokio, serde_json, wiremock.

**Spec:** `docs/superpowers/specs/2026-12-13-sma-939-bounded-error-body-adapters-design.md`. Read it with this plan.

## Global Constraints

- Worktree: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-939-error-body-limits`. Use worktree-absolute paths for every file write. Below, `anthropic/`, `gemini/`, `litellm/` and `openai/` mean `crates/paigasus-helikon-providers-<name>/`.
- **Git safety:** never run `git checkout`, `switch`, `reset`, `rebase`, `stash`, `merge` or `push`. Only `git add <explicit paths>` and `git commit`. Never `git add -A`.
- Work synchronously in the foreground. Do not end a task while a `cargo` command still runs.
- No version bump in any `Cargo.toml`. No new dependency, also no dev-dependency. No public API change. Do not change the OpenAI crate, except the one comment in Task 1.
- Commit scope: `providers-anthropic` for Anthropic, `providers` for Gemini and LiteLLM (`.versionrc` has no scope for them). Format: `fix(<scope>): SMA-939 <lowercase verb> ...`, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Before each commit: `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings`.
- Limits: `ERROR_BODY_TIMEOUT = Duration::from_secs(2)`, `ERROR_BODY_MAX_BYTES = 16 * 1024`.
- Stop reasons (exact): `timeout`, `too_large`, `read_error`.
- Text T (exact): `error body not read (http {status}, {reason})`, with the numeric status.
- A 5xx body is read too. A partial body is dropped. No body text in a log line.
- A hand-authored test body needs a provenance comment (`CONTRIBUTING.md`, "Wire-format fixtures"). See the head of `openai/tests/error_body_limit_wire.rs`.
- Comments, docs and CHANGELOG use ASD-STE100 Simplified Technical English.

## Review Focus

1. **A slow SSE stream:** the 2 s limit must not cut a healthy 2xx stream whose first event is late. Test: Task 3 `slow_sse_stream_is_not_cut`.
2. **A stalled 429 with `Retry-After`:** the caller still gets the wait time. Tests: `stalled_429_keeps_retry_after` in Tasks 1, 2 and 3.
3. **A large page with no `content-length`** (chunked): the size limit still stops it. Tests: `chunked_body_over_the_limit_stops` in Tasks 1, 2 and 3.
4. **A body that arrives slowly but never stops:** the limit is for the whole read. Tests: `trickled_400_body_stops_at_the_time_limit` in Tasks 1, 2 and 3.
5. **A billing error in a 5xx body:** it must stay `QuotaExceeded`. Tests: `billing_error_in_a_5xx_body_is_quota_exceeded` in Tasks 1, 2 and 3.

## The reader (the same in Tasks 1, 2 and 3)

`src/error_body.rs`, declared as `mod error_body;` in `src/lib.rs`:

```rust
pub(crate) async fn read_limited_body(response: reqwest::Response) -> Result<Vec<u8>, &'static str>
/// Text T.
pub(crate) fn not_read_text(status: u16, reason: &str) -> String
```

Copy `read_limited_body` and the two constants, with their docs, from `openai/src/backend/transport.rs`. Change only the log target and the words in the docs that are specific to OpenAI. The module doc names the other three copies and says that a change of a limit must go to all four.

## The wire tests (the same names in Tasks 1, 2 and 3)

`tests/error_body_limit_wire.rs` in each crate, with helpers in `tests/common/mod.rs`. Copy the helpers `request`, `first_item`, `accept_request`, `padded_json_body` from `openai/tests/common/mod.rs`, and `stall_server_signalled`, `timed_error`, the trickle server, the cut server and the cancel test from `openai/tests/error_body_limit_wire.rs`. Adapt the model builder and the bodies. `stall_server` also takes extra header lines. Each task gives the expected variants.

| Test | Server | Assertion |
|---|---|---|
| `stalled_bodies_map_from_the_status` | stall at 400, 403, 503 | the variant of the task, text contains `error body not read (http S, timeout)` if the variant has a text, under 10 s |
| `stalled_429_keeps_retry_after` | stall at 429, header `retry-after: 7` | `RateLimited { retry_after_ms: Some(7000) }` |
| `trickled_400_body_stops_at_the_time_limit` | one byte each 500 ms | the 400 variant, text contains `timeout` |
| `cut_400_body_names_read_error` | closes in the middle of the body | the 400 variant, text contains `read_error` |
| `body_over_the_limit_gives_the_status_result` | special body, 16 385 bytes | the variant of the task, text contains `too_large` |
| `body_at_the_limit_keeps_its_variant` (control) | special body, 16 384 bytes | the special variant |
| `chunked_body_over_the_limit_stops` | status 400, `transfer-encoding: chunked`, 1 KiB chunks with no end until the client closes | the 400 variant, text contains `too_large`, under 10 s |
| `billing_error_in_a_5xx_body_is_quota_exceeded` (control) | complete 500 body | `QuotaExceeded` |
| `cancel_stops_a_stalled_body_read` | stall at 400, cancel 200 ms after the server signal | the stream ends with no item |

---

### Task 1: Anthropic

**Files:**
- Create: `anthropic/src/error_body.rs`, `anthropic/tests/error_body_limit_wire.rs`
- Modify: `anthropic/src/lib.rs`, `anthropic/src/model.rs` (`post_once`), `anthropic/src/error.rs`, `anthropic/tests/common/mod.rs`
- Modify (comment only): `openai/src/backend/transport.rs`, the doc of `read_limited_body`: name the three copies `src/error_body.rs` in the Anthropic, Gemini and LiteLLM crates.

**Interfaces:**
- Produces, in `error.rs`: `pub(crate) fn failure_from_body(status: u16, body: Result<&[u8], &'static str>, retry_after_ms: Option<u64>) -> SendFailure`
- Log target of the reader: `paigasus::anthropic::http`.

- [ ] **Step 1: Write the failing unit tests in `error.rs`**

  - `http_429_without_a_known_type_is_rate_limited`: `map_error_type(Some(429), ty, "x", Some(5000))` for `ty` in `["", "throttling_error"]` gives `RateLimited { retry_after_ms: Some(5000) }`.
  - `http_402_without_a_type_is_quota_exceeded`: `map_error_type(Some(402), "", "pay", None)` gives `QuotaExceeded` with `pay`. With message `""` the message is `anthropic http 402 payment required`.
  - `unread_body_maps_from_the_status`: for `failure_from_body(S, Err("timeout"), Some(7000))`, with T the text for S:

  | S | Result |
  |---|---|
  | 400, 401, 403, 404, 413 | `Rejected { status: S, error_type: "", message: T }` |
  | 402 | `QuotaExceeded { message: T }` |
  | 429 | `RateLimited { retry_after_ms: Some(7000) }` |
  | 500, 501, 502, 503, 504, 529 | `Unavailable` |
  | 304, 409, 422, 505 | `Other`, text contains T |

    Each result has `forced_choice_rejected == false`.
  - `read_body_keeps_its_mapping`: `failure_from_body(400, Ok(body), None)` with the `FORCED_TEXT` message has `forced_choice_rejected == true`. A non-JSON 401 body `<html>denied</html>` gives `Rejected` with that text and an empty type.

- [ ] **Step 2: Write the wire tests**

  The table above, with these values. 400 and 403: `Rejected` with the status and an empty type. 503: `Unavailable`. Special body: 400 `invalid_request_error` with `Your credit balance is too low to access the Anthropic API.` Special variant: `QuotaExceeded`. Over the limit: `Rejected { status: 400, .. }`. Billing body: `{"type":"error","error":{"type":"billing_error","message":"no credit"}}`. The cancel test is a control here. Call `common::install_crypto_provider()` before each build.

  Two more tests use a JSON-schema request with model `claude-sonnet-4-6` and `REJECTION_BODY`, as in `tests/forced_choice_fallback.rs`:
  - `oversize_rejection_sends_no_second_request`: the rejection padded to 16 385 bytes. Gives `Rejected` with `too_large`, and the server receives exactly 1 request.
  - `stalled_second_body_after_a_rejection_is_bounded`: a raw server sends the complete rejection with `connection: close` and closes, then accepts a second connection and stalls a 403. Gives `Rejected { status: 403, .. }` with `timeout` in under 10 s, and 2 accepted connections.

- [ ] **Step 3: Run the tests. They must fail**

  `cargo test -p paigasus-helikon-providers-anthropic --all-features`. The unit tests do not compile before `failure_from_body` exists. To prove the wire tests, run `cargo test -p paigasus-helikon-providers-anthropic --test error_body_limit_wire` on the old `src/`. Expected: all fail except the three controls. Record the output in the report.

- [ ] **Step 4: Implement**

  Add the reader. Move the body code of `post_once` to `failure_from_body`. In `map_error_type`, add the two rules of spec section 5.4 after the type rules: `(Some(429), _)` and `(Some(402), "")`. Update the module doc of `error.rs` and the doc of `map_error_type`. The test `http_402_409_422_with_auth_error_type_map_to_other` must pass unchanged.

- [ ] **Step 5: Run the tests, fmt and clippy. All pass. Commit**

  `fix(providers-anthropic): SMA-939 limit the read of every error body`

---

### Task 2: Gemini

**Files:**
- Create: `gemini/src/error_body.rs`, `gemini/tests/common/mod.rs`, `gemini/tests/error_body_limit_wire.rs`
- Modify: `gemini/src/lib.rs`, `gemini/src/model.rs` (the `!status.is_success()` branch), `gemini/src/error.rs`

**Interfaces:**
- Produces: `pub(crate) fn classify_http(status: u16, body: Result<&[u8], &'static str>, retry_after_ms: Option<u64>) -> ModelError`
- Log target of the reader: `paigasus::gemini::http`.

- [ ] **Step 1: Write the failing unit test `unread_body_maps_from_the_status` in `error.rs`**

  `classify_http(S, Err("timeout"), Some(7000))`, with T the text for S:

  | S | Result |
  |---|---|
  | 400 | `Other`, text exactly `gemini http 400: error body not read (timeout)` |
  | 401, 403 | `Refused { reason: T }` |
  | 429 | `RateLimited { retry_after_ms: Some(7000) }` |
  | 500, 502, 503, 504 | `Unavailable` |
  | 304, 402, 404, 413, 501, 529 | `Other`, text contains T |

  Change the existing calls of `classify_http` to `Ok(..)`. Change no assertion.

- [ ] **Step 2: Write the wire tests**

  The table above, with these values. 400: `Other`. Its text has no `http 400,` part, so assert the exact text with the reason. 403: `Refused`. 503: `Unavailable`. Special body: 403 `PERMISSION_DENIED` with an `ErrorInfo` entry `BILLING_DISABLED`, domain `googleapis.com` (shape as in the tests of `error.rs`). Special variant: `QuotaExceeded`. Over the limit: `Refused`. Billing body: the same object at 500.

- [ ] **Step 3: Run the wire tests on the old `src/`. All fail except the two controls. Record the output**

  `cargo test -p paigasus-helikon-providers-gemini --test error_body_limit_wire`

- [ ] **Step 4: Implement**

  Add the reader. In `model.rs`, read the body in a `tokio::select!` with `biased` and `_ = cancel.cancelled() => return` first. In `classify_http`, `Err(r)` at 400 gives the text above. Each other status goes to `classify` with text T, no status field and no details. Update the doc of `classify_http`.

- [ ] **Step 5: Run `cargo test -p paigasus-helikon-providers-gemini --all-features`, fmt and clippy. All pass. Commit**

  `fix(providers): SMA-939 limit the read of every gemini error body`

---

### Task 3: LiteLLM

**Files:**
- Create: `litellm/src/error_body.rs`, `litellm/tests/common/mod.rs`, `litellm/tests/error_body_limit_wire.rs`
- Modify: `litellm/src/lib.rs`, `litellm/src/model.rs` (the `!status.is_success() || !is_sse` branch, `error_from_body`, the in-band call), `litellm/src/error.rs` (docs of `is_parsed_error_message` only)

**Interfaces:**
- Produces: `error_from_body(status: u16, body: Result<&[u8], &'static str>, retry_after_ms: Option<u64>, call_id: &str, content_type: &str) -> ModelError`
- The reader here is `read_limited_body(response: reqwest::Response, call_id: &str)`. The DEBUG line has the extra field `call_id = %call_id`. Log target: `paigasus::litellm::http`.

- [ ] **Step 1: Write the failing unit test `unread_body_maps_from_the_status` in `model.rs`**

  `error_from_body(S, Err("timeout"), Some(7000), "call-1", "text/html")`. M is `{T} (content-type: text/html) (x-litellm-call-id: call-1)`:

  | S | Result |
  |---|---|
  | 401, 403 | `Refused { reason: M }` |
  | 429 | `RateLimited { retry_after_ms: Some(7000) }` |
  | 500, 502, 503, 504 | `Unavailable` |
  | 200, 304, 400, 402, 404, 413, 422, 501, 529 | `Other`, text exactly `litellm http {S}: {M}` |

  With an empty content type the text has `(content-type: none)`. Change the existing calls to `Ok(..)`. Change no assertion.

- [ ] **Step 2: Write the wire tests**

  The table above, with these values. 400: `Other`. 403: `Refused`. 503: `Unavailable`. Special body: 400 `{"error":{"message":"litellm.ContextWindowExceededError: too long","type":null,"param":null,"code":"400"}}`. Special variant: `ContextLengthExceeded`. Over the limit: `Other`. Billing body at 500: `error.provider_specific_fields.code` is `insufficient_quota`.

  Two more tests:
  - `stalled_200_that_is_not_sse_gives_other`: stall at 200 with `application/json`. Gives `Other` with `error body not read (http 200, timeout)` and `application/json`, under 10 s.
  - `slow_sse_stream_is_not_cut` (control): a 200 `text/event-stream` head, a pause of 3 s, then one text chunk and `[DONE]`. The stream gives the text delta and a `Finish`, with no `Err`.

- [ ] **Step 3: Run the wire tests on the old `src/`. All fail except the three controls. Record the output**

  `cargo test -p paigasus-helikon-providers-litellm --test error_body_limit_wire`

- [ ] **Step 4: Implement**

  Add the reader. Read the body in a `tokio::select!` as in Gemini. On `Err(r)`, `error_from_body` uses text T in place of the truncated body, with no code, no type, no upstream code and `is_parsed_error_message = false`. Update the docs of `error_from_body` and `is_parsed_error_message`.

- [ ] **Step 5: Run `cargo test -p paigasus-helikon-providers-litellm --all-features`, fmt and clippy. All pass. Commit**

  `fix(providers): SMA-939 limit the read of every litellm error body`

---

### Task 4: Documents

**Files:**
- Modify: `anthropic/README.md`, `gemini/README.md`, `litellm/README.md`, `docs/book/src/concepts/model-providers.md`
- Modify: `anthropic/CHANGELOG.md`, `gemini/CHANGELOG.md`, `litellm/CHANGELOG.md` (`[Unreleased]`)

- [ ] **Step 1: README and mdBook**

  In each README error section and in the provider's section of the mdBook, say: the adapter reads up to 16 KiB of an error body, for up to 2 s, also for a 5xx. If the body is late, too large or fails to read, the status gives the error. If the variant has a text, the text names the reason. Then give the results of spec table 5.3 for that provider in one or two sentences. LiteLLM also names the 2xx that is not SSE.

  Anthropic: change the README table row `rate_limit_error` to `rate_limit_error`, or HTTP 429 with any other type that is not in this table. Add HTTP 402 with no type to the `QuotaExceeded` row. Make the same change in the mdBook sentence "It maps HTTP 429 (`rate_limit_error`)".

- [ ] **Step 2: CHANGELOG**

  In each `[Unreleased]`: one `### Fixed` entry and `### Upgrade notes` from spec section 5.6. Anthropic: items 1 to 5. Gemini: items 1, 2 and 4. LiteLLM: items 1, 2 and 4. Give only the facts of that crate.

- [ ] **Step 3: Verify and commit**

  `npx markdownlint-cli2 crates/paigasus-helikon-providers-{anthropic,gemini,litellm}/README.md docs/book/src/concepts/model-providers.md` (inside this worktree the default globs lint 0 files, so check `Linting: N files` and the summary; if the summary says 0 files, copy the files outside `.claude` and lint there with the repo config). Then `mdbook build docs/book`, if `mdbook` is installed.

  `docs(providers): SMA-939 document the limits of the error body read`
