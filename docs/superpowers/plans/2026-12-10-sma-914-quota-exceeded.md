# SMA-914 QuotaExceeded Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add `ModelError::QuotaExceeded { message }` and map every account-limit error of OpenAI, Anthropic and LiteLLM to it, so that `RetryingModel` does not retry it.

**Architecture:** One new core variant. `RetryingModel` needs no production change, because its transient set is an allow-list. Each provider gets a rule in its existing classifier, which both its HTTP path and its stream path call. The OpenAI HTTP path reads a 429 or 402 body with a 2 s and 16 KiB limit.

**Tech Stack:** Rust (MSRV 1.94), reqwest, tokio, serde_json, wiremock, LiteLLM 1.112.x in Docker for the captures.

**Spec:** `docs/superpowers/specs/2026-12-10-sma-914-quota-exceeded-design.md`. Read it with this plan.

## Global Constraints

- Worktree: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-914`, branch `feature/sma-914-openai-do-not-retry-an-insufficient_quota`. Use worktree-absolute paths for every file write.
- **Git safety:** never run `git checkout`, `switch`, `reset`, `rebase`, `stash` or `merge`. Only `git add <explicit paths>` and `git commit`. Never `git add -A` (`.env` is not ignored).
- Work synchronously in the foreground. Do not end a task while a `cargo` command still runs.
- No version bumps in any `Cargo.toml` (spec 6.9). Every CHANGELOG entry goes under `## [Unreleased]`, after the existing entries.
- Release type is `fix` (Sven, gate 1). Commit scopes must be in `.versionrc`: `core`, `runtime-tokio`, `providers-openai`, `providers-anthropic`, `providers` (LiteLLM, Bedrock, Gemini), `docs`, `plan`.
- Commit format: `<type>(<scope>): SMA-914 <lowercase verb> ...`, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Before each commit: `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings` for each touched crate.
- No rule may match status 429 alone (spec section 4).
- No response body in any log line.
- User-facing text (docs, CHANGELOG) is in ASD-STE100 Simplified Technical English: short sentences, active voice, one idea per sentence.
- Every new rule and limit needs a test that fails when the rule or limit is removed. Each task's report states which mutation it checked.
- The account-limit codes (exact strings): `insufficient_quota`, `billing_not_active`, `billing_hard_limit_reached`.
- OpenAI limits: `QUOTA_BODY_TIMEOUT = Duration::from_secs(2)`, `QUOTA_BODY_MAX_BYTES = 16 * 1024`.

## Review Focus

1. **A real 429 whose message says "quota"** (OpenAI "Rate limit reached … tokens per min (TPM) … quota", LiteLLM the same through the proxy) must stay `RateLimited`. Tests: Task 3 step 1 (`rate_limit_message_with_quota_word_stays_rate_limited`) and Task 7 step 1 (`rate_limit_message_with_quota_word_stays_rate_limited`).
2. **A 429 with an empty body or no body** must stay `RateLimited` with its `Retry-After`. Test: Task 4 step 1 (`empty_429_body_keeps_retry_after`).
3. **A 429 quota body that arrives in many small chunks** within 2 s must be read whole, not cut at the first chunk. Test: Task 4 step 1 (`chunked_quota_body_is_read_whole`).
4. **The 16 KiB boundary:** a body of exactly 16 384 bytes is read; one more byte gives the fallback. Test: Task 4 step 1 (`body_at_limit_is_read_and_one_byte_more_is_not`).
5. **A `Retry-After` header on a quota error** must not cause a retry. Test: Task 4 step 5 (`insufficient_quota_is_not_retried_by_retrying_model` sends `Retry-After: 1`).

---

### Task 1: Core variant

**Files:**

- Modify: `crates/paigasus-helikon-core/src/model.rs` (the `ModelError` doc at about line 660, the `Refused` doc at about line 689, the enum at about line 672, tests at about line 1392)
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md`

**Interfaces:**

- Produces: `ModelError::QuotaExceeded { message: String }`, Display `"quota exceeded: {message}"`.

- [ ] **Step 1: Write the failing test** `quota_exceeded_display` next to the existing `Display` test:

```rust
let e = ModelError::QuotaExceeded { message: "You exceeded your current quota".into() };
assert_eq!(e.to_string(), "quota exceeded: You exceeded your current quota");
```

- [ ] **Step 2: Run it.** `cargo test -p paigasus-helikon-core quota_exceeded_display`. Expected: compile error, no variant `QuotaExceeded`.
- [ ] **Step 3: Add the variant** after `Rejected`, with the doc text from spec 6.1 exactly. Change the enum doc to "`Rejected` and `QuotaExceeded` are not transient: `RetryingModel` does not retry them." Change the `Refused` doc to "(content policy, bad credentials, …)".
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-core` and `cargo build --workspace --all-features`. Expected: PASS. Every `match` on `ModelError` in other crates already has a `_` arm (the enum is `#[non_exhaustive]`), so the workspace builds.
- [ ] **Step 5: CHANGELOG.** Under `## [Unreleased]`, add `### Added` (after the existing `### Upgrade notes`): "SMA-914 add `ModelError::QuotaExceeded { message }` for an account-limit error: no credit, a billing problem, or a spend or budget cap. `RetryingModel` does not retry it. A quota that resets on a time window stays `RateLimited`. A Temporal caller gets this error as `AgentError::Other` text."
- [ ] **Step 6: Commit** `feat(core): SMA-914 add the quota exceeded model error`.

### Task 2: runtime-tokio does not retry `QuotaExceeded`

**Files:**

- Modify: `crates/paigasus-helikon-runtime-tokio/src/retry.rs` (`is_retryable` doc at line 78, tests: `clone_err` at line 405, `Resp` at line 385, `ScriptModel::invoke` at line 441)
- Modify: `crates/paigasus-helikon-runtime-tokio/README.md` (line 37)

**Interfaces:**

- Consumes: `ModelError::QuotaExceeded { message }` (Task 1).
- Produces (test-only): `Resp::InvokeErr(ModelError)`: `ScriptModel::invoke` returns `Err(e)` instead of a stream.

- [ ] **Step 1: Write the failing tests.**
  - In `non_retryable_variants_never_retry`, add `QuotaExceeded { message: "x".into() }` and `Rejected { status: 400, error_type: "t".into(), message: "m".into() }`.
  - `quota_exceeded_first_item_is_not_retried`: script `[ErrFirst(QuotaExceeded{message:"q"}), Ok]`, policy `zero_backoff()`. Assert `calls() == 1` and the drained items are exactly `[Err(QuotaExceeded{message:"q"})]` (match the variant and the message).
  - `quota_exceeded_from_invoke_is_not_retried`: script `[InvokeErr(QuotaExceeded{message:"q"}), Ok]`. Assert `calls() == 1` and the caller gets `Err(QuotaExceeded{message:"q"})` as the first stream item.
  - `unavailable_from_invoke_is_retried` (control for the new mode): script `[InvokeErr(Unavailable), Ok]`. Assert `calls() == 2` and the stream ends with `Finish`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-runtime-tokio`. Expected: compile error (`InvokeErr` missing), and after you add only the enum arm, the message assertion fails because `clone_err` gives `Other("unknown variant")`.
- [ ] **Step 3: Implement (test code only).** Add the `Resp::InvokeErr` variant, its `Clone` arm and its `invoke` arm. Add `clone_err` arms for `Rejected` and `QuotaExceeded`. Update the `is_retryable` doc to "Never `ContextLengthExceeded`, `Refused`, `Rejected`, `QuotaExceeded`, `Other`."
- [ ] **Step 4: Run** the crate tests. Expected: PASS. Mutation check: add `| ModelError::QuotaExceeded { .. }` to `is_retryable`; both quota tests must fail. Remove it again.
- [ ] **Step 5: README** line 37: after the transient list, add "It does not retry `Rejected` or `QuotaExceeded`."
- [ ] **Step 6: Commit** `test(runtime-tokio): SMA-914 pin that quota exceeded is not retried`.

### Task 3: OpenAI classifier

**Files:**

- Modify: `crates/paigasus-helikon-providers-openai/src/error.rs`
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/inband.rs`

**Interfaces:**

- Consumes: Task 1.
- Produces:
  - `pub(crate) const ACCOUNT_LIMIT_CODES: &[&str] = &["insufficient_quota", "billing_not_active", "billing_hard_limit_reached"];`
  - `pub(crate) struct ErrorFields { pub code: Option<String>, pub ty: Option<String>, pub message: String }`
  - `pub(crate) fn read_error_fields(error: &serde_json::Map<String, serde_json::Value>) -> ErrorFields`: the tolerant read that `map_inband_error` does today (`code` as a string or a `u64` as a decimal string, `type` as a string, a non-string `message` as `""`). Move it from `inband.rs`; `map_inband_error` calls it.
  - `classify_api_error` rule 2 (spec 6.3): after 5xx, before 429, `code` or `ty` in `ACCOUNT_LIMIT_CODES`, or status 402 → `QuotaExceeded { message }`.
  - `inband_status`: `billing_not_active` → 429, `billing_hard_limit_reached` → 400. `insufficient_quota` stays 429.
  - `model_error_kind`: `QuotaExceeded { .. } => "quota_exceeded"`.

- [ ] **Step 1: Write the failing tests** in `error.rs` tests:
  - `account_limit_codes_give_quota_exceeded`: for each code in `ACCOUNT_LIMIT_CODES`, at HTTP 429 and at HTTP 400, as `code` only and as `type` only → `QuotaExceeded { message }` with the message kept.
  - `status_402_gives_quota_exceeded`: HTTP 402, no code → `QuotaExceeded`. Stream `Some(402)` → `QuotaExceeded`.
  - `server_error_wins_over_quota_code`: HTTP 503 with `code = insufficient_quota` → `Unavailable`.
  - `rate_limit_message_with_quota_word_stays_rate_limited`: HTTP 429, code `rate_limit_exceeded`, message `"Rate limit reached for gpt-4o on tokens per min (TPM): Limit 30000. Your quota resets soon."` → `RateLimited`.
  - `inband_status` rows for the two new codes; `model_error_kind_names` row for `quota_exceeded`.
  - In `inband.rs` `parity_with_http_path`, add the five rows of spec 6.3 with expected `"quota_exceeded"`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-openai --lib`. Expected: FAIL (`ACCOUNT_LIMIT_CODES` missing; after that, the parity rows fail on the HTTP side because `map_error_status` still short-circuits 429. That is fixed in step 4).
- [ ] **Step 3: Implement** the Produces items. Update the module doc and the `classify_api_error` doc to the new rule list.
- [ ] **Step 4: Make the parity rows pass.** In `src/backend/transport.rs` `map_error_status`, for status 429 and 402: parse `body` as `serde_json::Value`. If it has an `error` object, call `classify_api_error(ErrorOrigin::Http(status), …, retry_after_ms)` with `read_error_fields`. If not, return `RateLimited { retry_after_ms }` for 429 and `QuotaExceeded { message: "openai http 402 payment required".into() }` for 402. Other statuses keep the `WrappedError` path. (Task 4 adds the body read; here only the mapping changes.) Update the `map_error_status` doc and the doc of `a_429_is_rate_limited_for_any_body`.
- [ ] **Step 5: Run** the lib tests. Expected: PASS, with every existing parity row and `Other` text unchanged. Mutation checks: move rule 2 after the 429 rule (the 429 rows fail); delete the `402` part (the 402 tests fail).
- [ ] **Step 6: Commit** `fix(providers-openai): SMA-914 map account-limit errors to quota exceeded`.

### Task 4: OpenAI 429 body read and wire tests

**Files:**

- Modify: `crates/paigasus-helikon-providers-openai/src/backend/transport.rs`
- Create: `crates/paigasus-helikon-providers-openai/tests/quota_wire.rs`
- Modify: `crates/paigasus-helikon-providers-openai/tests/chat_streaming.rs`, `tests/responses_streaming.rs`
- Modify: `crates/paigasus-helikon-providers-openai/Cargo.toml` (dev-dependency)
- Modify: `crates/paigasus-helikon-providers-openai/README.md` (lines 37 and 49), `CHANGELOG.md`

**Interfaces:**

- Consumes: Task 3 (`map_error_status` with 429/402 handling).
- Produces: `const QUOTA_BODY_TIMEOUT: Duration`, `const QUOTA_BODY_MAX_BYTES: usize`, and `async fn read_limited_body(response: reqwest::Response) -> Vec<u8>` in `transport.rs`: it reads with `response.chunk()` inside one `tokio::time::timeout(QUOTA_BODY_TIMEOUT, …)` for the whole read. It returns an empty `Vec` on a timeout, on a read error, or when the total passes `QUOTA_BODY_MAX_BYTES`. Each of these three cases logs one DEBUG line with `reason` (`"timeout"`, `"read_error"`, `"too_large"`) and `bytes` (the count read so far). No body text.

- [ ] **Step 1: Write the failing tests** in `tests/quota_wire.rs` (use `OpenAiModel::chat("gpt-4o").api_key("sk-test").base_url(…)` as in `tests/chat_wire.rs`; read the first stream item):
  - `quota_429_gives_quota_exceeded`: 429 body `{"error":{"message":"You exceeded your current quota","type":"insufficient_quota","param":null,"code":"insufficient_quota"}}` → `QuotaExceeded`, message `"You exceeded your current quota"`.
  - `billing_not_active_429_gives_quota_exceeded`.
  - `integer_code_quota_429_gives_quota_exceeded`: `"code": 429, "type": "insufficient_quota"` → `QuotaExceeded`.
  - `rate_limit_429_keeps_retry_after`: `rate_limit_exceeded`, `Retry-After: 3` → `RateLimited { retry_after_ms: Some(3000) }`.
  - `non_json_429_is_rate_limited` and `empty_429_body_keeps_retry_after` (`Retry-After: 5`, empty body → `Some(5000)`).
  - `body_at_limit_is_read_and_one_byte_more_is_not`: a valid quota object padded with spaces inside the JSON to exactly 16 384 bytes → `QuotaExceeded`; padded to 16 385 bytes → `RateLimited`.
  - `chunked_quota_body_is_read_whole`: raw `TcpListener` (copy the request-head read of `tests/responses_transport_error.rs`). Send the status line and headers with `transfer-encoding: chunked`, then the quota JSON in 1-byte to 8-byte chunks with a 10 ms sleep between chunks (total well under 2 s), then `0\r\n\r\n` → `QuotaExceeded`.
  - `stalled_quota_body_falls_back_fast`: raw `TcpListener`. Send the headers with `content-length: 4096`, then the first 40 bytes of the quota JSON, then hold the socket open for 30 s. Assert `RateLimited` and `elapsed < Duration::from_secs(10)`.
  - `payment_required_402_gives_quota_exceeded`: 402 body `{"error":{"message":"Insufficient credits","code":402}}` → `QuotaExceeded`, message `"Insufficient credits"`. And 402 with a non-JSON body → `QuotaExceeded { message: "openai http 402 payment required" }`.
  - In `chat_streaming.rs`: `inband_insufficient_quota_is_quota_exceeded` (HAND-AUTHORED after the key set of `chat_litellm_inband_error_rate_limit.txt`, as the existing `inband_401_is_refused`). In `responses_streaming.rs`: the same for an `error` event with code `insufficient_quota`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-openai --test quota_wire`. Expected: the 429 quota tests and the chunked test FAIL (`post_sse` does not read a 429 body). The stall test passes for the wrong reason today; it must still pass after step 3.
- [ ] **Step 3: Implement** `read_limited_body` and the constants (each with a doc comment that gives the reason: the stall guard and the cost limit). In `post_sse`, a 5xx keeps the early return; a 429 calls `read_limited_body` and passes the bytes to `map_error_status`. A 402 uses the existing unlimited 4xx read (SMA-916 covers it). Update the stall-guard comment.
- [ ] **Step 4: Run** the crate tests. Expected: PASS. Mutation checks: remove the timeout (the stall test hangs past 10 s and fails); remove the size check (the 16 385-byte case fails); read only the first chunk (the chunked test fails).
- [ ] **Step 5: End-to-end tests** in `tests/quota_wire.rs`. Add the dev-dependency `paigasus-helikon-runtime-tokio = { workspace = true }` (the Anthropic crate does the same). Use `RetryPolicy::new().max_attempts(3).base_delay(Duration::from_millis(1)).jitter(false)`.
  - `insufficient_quota_is_not_retried_by_retrying_model`: 429 quota body with `Retry-After: 1`, `.expect(1)` → first item `QuotaExceeded`.
  - `rate_limit_is_retried_by_retrying_model` (control): 429 `rate_limit_exceeded`, `Retry-After: 0`, `.expect(3)` → `RateLimited`.
- [ ] **Step 6: Run** them. Expected: PASS. `cargo build -p paigasus-helikon-providers-openai --lib` must also pass.
- [ ] **Step 7: Docs.** README line 37: "HTTP 429 gives `RateLimited` … unless the body names an account limit." Add: "The codes `insufficient_quota`, `billing_not_active` and `billing_hard_limit_reached`, and HTTP 402, give `ModelError::QuotaExceeded`. `RetryingModel` does not retry it. The adapter reads up to 16 KiB of a 429 body for up to 2 s. If the body is late or too large, the result is `RateLimited`." README line 49: add the quota codes and remove `insufficient_quota` from the "give the variant of their status" list. CHANGELOG `## [Unreleased]`: `### Fixed` and `### Upgrade notes` per spec 6.10, after the SMA-902 entry. Also state the limit from spec 9: through a LiteLLM `base_url`, an upstream quota error stays `RateLimited`; use the LiteLLM crate.
- [ ] **Step 8: Commit** `fix(providers-openai): SMA-914 read a limited 429 body to find quota errors`.

### Task 5: Anthropic

**Files:**

- Modify: `crates/paigasus-helikon-providers-anthropic/src/error.rs` (`map_error_type` at line 29, module doc lines 1 to 21, test at about line 171)
- Modify: `crates/paigasus-helikon-providers-anthropic/src/stream.rs` (kind match at about line 490), `src/lib.rs` (line 45)
- Modify: `crates/paigasus-helikon-providers-anthropic/tests/messages_wire.rs`, and the in-stream error test file (find it with `git grep -n "overloaded_error" crates/paigasus-helikon-providers-anthropic/tests`)
- Modify: `crates/paigasus-helikon-providers-anthropic/README.md` (lines 45 to 51), `CHANGELOG.md`

**Interfaces:**

- Consumes: Task 1.
- Produces: `map_error_type` order per spec 6.4. Phrases (match on `message.to_ascii_lowercase()`): `"credit balance is too low"`, `"reached your specified api usage limits"`.

- [ ] **Step 1: Write the failing tests** in `src/error.rs`:
  - `billing_error_gives_quota_exceeded_at_any_status`: `Some(429)`, `Some(402)`, `Some(500)`, `None` with `billing_error` → `QuotaExceeded`, message kept. Replaces `http_429_billing_error_maps_to_rate_limited_with_retry_after`.
  - `credit_balance_too_low_gives_quota_exceeded`: `Some(400)`, `invalid_request_error`, `"Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits."`.
  - `usage_limits_reached_gives_quota_exceeded`: `Some(400)`, `invalid_request_error`, `"You have reached your specified API usage limits. You will regain access on 2027-01-01 at 00:00 UTC."`.
  - `rate_limit_error_mentioning_credit_stays_rate_limited`: `Some(429)`, `rate_limit_error`, `"credit balance is too low"` → `RateLimited`.
  - In `src/stream.rs` tests: a kind-name test with `QuotaExceeded` → `"quota_exceeded"` and one existing variant.
  - In `tests/messages_wire.rs`: rename `http_429_billing_error_keeps_retry_after` to `http_429_billing_error_is_quota_exceeded`, assert `QuotaExceeded`. Add `billing_error_is_not_retried_by_retrying_model` (`expect(1)`, after the existing `rejected_is_not_retried_by_retrying_model`). Add an in-stream `billing_error` event test → `QuotaExceeded` (follow the existing in-stream `overloaded_error` test).
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-anthropic`. Expected: FAIL.
- [ ] **Step 3: Implement** the new order. Add the kind-name arm. Update the module doc, `lib.rs` line 45 and the `map_error_type` doc.
- [ ] **Step 4: Run.** Expected: PASS. Mutation checks: restore `(Some(429), "billing_error")` only (the 402, 500 and `None` cases fail); put rule 4 after the `prompt is too long` rule only if that changes a result (it must not; record it).
- [ ] **Step 5: Docs.** README table: add a `QuotaExceeded` row ("`billing_error` at any status; HTTP 400 `invalid_request_error` with "credit balance is too low" or "reached your specified API usage limits""); remove `billing_error` from the 429 row; fix the "(checked first)" wording so that it stays true. CHANGELOG `### Fixed` and `### Upgrade notes` per spec 6.10 and the section 7 rows.
- [ ] **Step 6: Commit** `fix(providers-anthropic): SMA-914 map billing and credit errors to quota exceeded`.

### Task 6: Capture the LiteLLM shapes

**Files:**

- Create: `crates/paigasus-helikon-providers-litellm/tests/fixtures/http_upstream_insufficient_quota.txt`
- Create: `crates/paigasus-helikon-providers-litellm/tests/fixtures/inband_error_insufficient_quota.txt`
- Create: `crates/paigasus-helikon-providers-litellm/tests/fixtures/http_budget_exceeded.txt`
- Work files (not committed): the session scratchpad, `/private/tmp/claude-501/s/809911906973/scratchpad/sma914/`

**Interfaces:**

- Produces: three CAPTURED fixtures with a `:` provenance header (style of `tests/fixtures/inband_error_rate_limit.txt`), plus a short note for Task 7 with the exact `error` object of each capture (keys, `code`, `type`, `provider_specific_fields`, HTTP status).

- [ ] **Step 1: Set up.** Copy `config.yaml` and `fake_upstream.py` from `/private/tmp/claude-501/s/383208808746/scratchpad/sma902/` into the new scratchpad folder. In `fake_upstream.py`, add `"http429quota": (429, err("You exceeded your current quota, please check your plan and billing details.", "insufficient_quota", "insufficient_quota"))` to `HTTP` and `"mid_quota": err(<same message>, "insufficient_quota", "insufficient_quota")` to `MID`. In `config.yaml`, add model groups `up-http429quota` and `up-mid_quota` (copy `up-http429`, `num_retries: 0`).
- [ ] **Step 2: Budget setup.** A key budget needs the LiteLLM database. Start `postgres:16` in Docker, set `DATABASE_URL` for the proxy, start the proxy with the image `ghcr.io/berriai/litellm:main-stable` (record its digest), create a virtual key with `POST /key/generate` and `{"max_budget": 0}`, and send one request with that key to `up-ok`. If the budget error does not appear with `max_budget: 0`, use `0.0000001` and send two requests. Use only the scratchpad folder; run Python with `-I`.
- [ ] **Step 3: Capture** with `curl -sS -D <hdr> -o <body>` (non-stream for the HTTP cases, `"stream": true` for `up-mid_quota`): `up-http429quota`, `up-mid_quota`, and the budget request. Record the status line of each.
- [ ] **Step 4: Write the fixtures.** Header: CAPTURED, LiteLLM version and image digest, endpoint, date, that the upstream was synthetic, the raw SHA-256, and Removed/Added/Changed. For an HTTP capture, the body after the header is the raw response body; put the status in the header. Check the bytes after the header against the raw SHA-256. `.gitattributes` already pins `crates/paigasus-helikon-providers-litellm/tests/fixtures/*.txt` to LF; confirm with `git check-attr eol -- <fixture>`.
- [ ] **Step 5: Stop the containers** that this task started (by their container IDs only).
- [ ] **Step 6: Report** the three `error` objects and statuses. If a capture fails after two attempts, stop and report; do not write a hand-made fixture labeled CAPTURED.
- [ ] **Step 7: Commit** `test(providers): SMA-914 capture litellm quota and budget errors`.

### Task 7: LiteLLM classifier

**Files:**

- Modify: `crates/paigasus-helikon-providers-litellm/src/error.rs` (`is_budget_exhaustion` at line 50, `classify` at line 69, tests at line 192)
- Modify: `crates/paigasus-helikon-providers-litellm/src/model.rs` (`error_from_body` at line 341)
- Modify: `crates/paigasus-helikon-providers-litellm/tests/litellm_wire.rs`, `tests/streaming.rs`
- Modify: `crates/paigasus-helikon-providers-litellm/README.md`, `CHANGELOG.md`

**Interfaces:**

- Consumes: Task 1; Task 6's captured shapes.
- Produces: `classify(status: u16, code: Option<&str>, err_type: Option<&str>, upstream_code: Option<&str>, message: &str, is_parsed_error_message: bool, retry_after_ms: Option<u64>) -> ModelError`. `upstream_code` is `error.provider_specific_fields.code` as a string. `const ACCOUNT_LIMIT_CODES` with the three codes from the Global Constraints.

The rules below assume the shapes in spec 6.5. **If Task 6 shows other shapes, follow the captures**, keep the intent (account limit → `QuotaExceeded`, no rule on status 429 alone), and record the difference in the task report.

- [ ] **Step 1: Write the failing tests.**
  - `src/error.rs`: `upstream_account_limit_code_gives_quota_exceeded` (each code, at 429); `budget_type_gives_quota_exceeded_at_any_4xx` (type `budget_exceeded` at 400 and 429); `budget_message_only_counts_when_parsed` (message "Budget has been exceeded" with `is_parsed_error_message = false` at 400 → not `QuotaExceeded`); `rate_limit_message_with_quota_word_stays_rate_limited` (429, upstream code `rate_limit_exceeded`, message with "quota" → `RateLimited`). Rename `budget_exhaustion_429_is_refused_not_rate_limited` to `budget_exhaustion_429_is_quota_exceeded`.
  - `tests/litellm_wire.rs`: `http_upstream_insufficient_quota_from_capture` and `http_budget_exceeded_from_capture` (serve the fixture body with its captured status) → `QuotaExceeded`.
  - `tests/streaming.rs`: `inband_insufficient_quota_from_capture` → content deltas, then `Err(QuotaExceeded)`.
  - The existing `inband_rate_limit_from_litellm_capture` must still give `RateLimited`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-litellm`. Expected: FAIL.
- [ ] **Step 3: Implement.** `error_from_body` reads `provider_specific_fields.code` (a string only) and passes it. In `classify`, after the context-overflow check: `upstream_code` in `ACCOUNT_LIMIT_CODES` → `QuotaExceeded`; a budget signal at 400..=499 → `QuotaExceeded`. Gate the message part of `is_budget_exhaustion` on `is_parsed_error_message`. Update every test call of `classify` for the new parameter. Update the module doc and the `classify` doc.
- [ ] **Step 4: Run.** Expected: PASS. Mutation check: gate the upstream rule on `status == 400` (the 429 capture test fails).
- [ ] **Step 5: Docs.** README: add one paragraph on the error mapping that names `QuotaExceeded` for a budget error and an upstream account-limit code. CHANGELOG `### Fixed` and `### Upgrade notes` per spec 6.10.
- [ ] **Step 6: Commit** `fix(providers): SMA-914 map litellm budget and upstream quota errors to quota exceeded`.

### Task 8: Remaining docs and full verification

**Files:**

- Modify: `docs/book/src/concepts/model-providers.md` (variant list about line 85, OpenAI about line 131, Anthropic about line 172, "Retrying transient errors" about line 606; add LiteLLM, Bedrock and Gemini sentences)
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md`, `crates/paigasus-helikon-providers-gemini/README.md`
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (kind match at about line 584) and its tests

- [ ] **Step 1: Bedrock kind name.** Add `QuotaExceeded { .. } => "quota_exceeded"` to the kind match. Add a name test for it. Run `cargo test -p paigasus-helikon-providers-bedrock`. Commit `fix(providers): SMA-914 name quota exceeded in the bedrock stream log`.
- [ ] **Step 2: Book.** Variant list: add "`QuotaExceeded` (an account limit: no credit, a billing problem, or a spend or budget cap; not retried)". OpenAI and Anthropic paragraphs: the new rules. Add one sentence each: LiteLLM (budget and upstream account-limit codes give `QuotaExceeded`); Bedrock (`ThrottlingException` and `ServiceQuotaExceededException` are time-based quotas and are not `QuotaExceeded`); Gemini (429 `RESOURCE_EXHAUSTED` stays `RateLimited`, also for a quota). Retry section: `RetryingModel` does not retry `QuotaExceeded`; a Temporal caller gets it as `AgentError::Other` text.
- [ ] **Step 3: READMEs** for Bedrock and Gemini: the same one sentence as the book.
- [ ] **Step 4: Verify docs.** `mdbook build docs/book` (clean). `npx markdownlint-cli2 --no-globs <each changed .md>` and confirm the output names the files it linted.
- [ ] **Step 5: Commit** `docs(docs): SMA-914 document quota exceeded across providers`.
- [ ] **Step 6: Full gates** (from CLAUDE.md), each must pass:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-features --all-targets -- -D warnings`
  - `cargo test --workspace --all-features`
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`
  - `DOC_COVERAGE_THRESHOLD=80 NIGHTLY_CHANNEL=nightly-2026-05-01 bash scripts/check-doc-coverage.sh`
  - `bash scripts/check-breaking-cascade.sh` (expected: no breaking bump)
- [ ] **Step 7: Diff check.** `git diff origin/main --stat`: no `Cargo.toml` `version` line changed, no debug code, every CHANGELOG entry under `## [Unreleased]`.
