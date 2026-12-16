# SMA-943 Bedrock error frame classification Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Classify Bedrock stream `ResponseError`s that carry an `error` frame or an undecodable modeled exception, and give the `ServiceError` arm a payload message when the SDK gives none.

**Architecture:** All mapping changes stay in `crates/paigasus-helikon-providers-bedrock/src/error.rs`: a new `ResponseError` arm in `map_stream_error`, two private helpers, and a message fallback in the `ServiceError` arm. Conformance tests in `tests/provider-stream-conformance` push real frames through the real SDK to prove each routing.

**Tech Stack:** Rust, `aws-sdk-bedrockruntime` 1.161.0, `aws-smithy-types` eventstream `Message`/`Header`, `serde_json`, `tracing`.

**Spec:** `docs/superpowers/specs/2026-12-15-sma-943-bedrock-error-frame-design.md` — read it first; the retry table and the "known codes" list are normative.

## Global Constraints

- Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-943-bedrock-error-frame`. Never run `git checkout`, `git switch`, `git reset`, `git rebase` or `git stash`.
- Work synchronously in the foreground. Do not end until each command has a terminal status.
- Every `tracing` macro needs `target: "paigasus::bedrock::stream"` (workspace lint).
- Known codes (after `normalize_code`): `ThrottlingException`, `ServiceUnavailableException`, `ModelNotReadyException`, `InternalServerException`, `ModelStreamErrorException`, `ModelTimeoutException`, `AccessDeniedException`, `ValidationException`. Any other code on the `ResponseError` arm gives `Transport`.
- Payload message keys, in order: `message`, `Message`, `errorMessage`. Lossy cut limit: 4096 bytes, `from_utf8_lossy` first, then cut at the last char boundary `<= 4096`.
- Billing marker text in tests: reuse `BILLING_MSG` / `INVALID_PAYMENT_INSTRUMENT` as SMA-940 tests do.
- No hand version bump, no CHANGELOG edit (release-plz owns them).
- Commit format: `<type>(<scope>): SMA-943 <lowercase subject>`; scopes `providers` for the crate, `tests` is NOT assumed — check `.versionrc` before using a scope; end each message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Before each commit: `cargo fmt --all` and `cargo clippy -p <touched crates> --all-features --all-targets -- -D warnings`.

## Review Focus

1. A frame with both `:message-type: error` and a later non-string `:message-type` — last header wins, so `Transport` (unit test in Task 1).
2. A huge payload of multibyte chars (e.g. 3000 × `é`) — the cut must never panic and must stay `<= 4096` bytes (Task 1).
3. `Some("")` SDK message on the `ServiceError` arm must stay `""`, not be replaced by the payload (Task 1).
4. `RawMessage::Invalid` on both arms — no panic, `Transport` on `ResponseError`, `""` message on `ServiceError` (Task 1).
5. An `error` frame after `messageStart` must end the stream with the error and no `Finish` (Task 2).

---

### Task 1: Classify `ResponseError` frames and add the `ServiceError` message fallback

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/error.rs` (module doc lines 19-24, `map_stream_error` lines 116-166, new helpers after `exception_type_code`, tests module)

**Interfaces:**
- Consumes: existing `classify`, `exception_type_code`, `normalize_code`.
- Produces (all private to the module):
  - `fn last_string_header<'a>(m: &'a Message, name: &str) -> Option<&'a str>` — last header with `name`; `None` if not a string or blank after trim; returns the trimmed value. Refactor `exception_type_code` to use it (behavior unchanged; SMA-940 tests must stay green).
  - `fn is_known_code(code: &str) -> bool` — the eight known codes.
  - `fn classify_frame(raw: &RawMessage) -> Option<ModelError>` — per spec Design.
  - `fn frame_message(payload: &[u8]) -> String` — per spec Design.

- [ ] **Step 1: Write the failing unit tests** in the `tests` module of `error.rs`. Add a helper `response_err(headers: Vec<Header>, payload: &[u8]) -> SdkError<ErrorMetadata, RawMessage>` that returns `SdkError::response_error("decode failed", RawMessage::Decoded(Message::new_from_parts(headers, payload.to_vec())))`, and a helper `service_err_no_message(headers, payload)` that builds `ErrorMetadata` with no message. Tests (names are suggestions):
  - `error_frame_throttling_gives_rate_limited`: headers `:message-type=error`, `:error-code=ThrottlingException` → `RateLimited { retry_after_ms: None }`.
  - `error_frame_code_is_trimmed_and_normalized`: `:error-code=" throttlingException "` → `RateLimited`.
  - `error_frame_access_denied_gives_refused_or_quota`: with `:error-message="no access"` → `Refused { reason == "no access" }`; with `BILLING_MSG` → `QuotaExceeded`.
  - `error_frame_validation_too_long_gives_context_length` → `ContextLengthExceeded`.
  - `error_frame_unknown_code_stays_transport`: `InternalFailure` and `FooException` → `Transport(_)`.
  - `error_frame_without_usable_code_stays_transport`: no `:error-code`, blank `"  "`, and `HeaderValue::Int32(1)` → `Transport(_)`.
  - `error_frame_without_message_uses_empty`: `AccessDeniedException`, no `:error-message` → `Refused { reason == "" }`.
  - `last_error_code_header_wins`: `[ValidationException, ThrottlingException]` → `RateLimited`.
  - `last_message_type_header_wins`: `[:message-type=error, :message-type=Int32]` + known code → `Transport(_)`.
  - `exception_frame_non_string_message_uses_payload_text`: `:message-type=exception`, `:exception-type=validationException`, payload `{"message":{"t":"Input is too long"}}` → `ContextLengthExceeded`.
  - `exception_frame_string_message_keys`: payloads `{"message":"m"}`, `{"Message":"m"}`, `{"errorMessage":"m"}` with `validationException` → `Other(e)` where `e.to_string()` contains `": m"` and not `{`.
  - `exception_frame_header_wins_over_payload_type`: header `throttlingException`, payload `{"__type":"ValidationException","message":5}` → `RateLimited`.
  - `exception_frame_lossy_cases`: payload `"too long"` (JSON string root) and `"   "` with `validationException` → `ContextLengthExceeded` for the first, `Other` for the second. Comment: unit-only unless the conformance suite proves the SDK routes them here.
  - `frame_message_cuts_at_char_boundary`: `frame_message(&"é".repeat(3000).into_bytes())` has `len() <= 4096` and is valid; a payload of 4095 ASCII bytes + `0xFF` + `"abc"` gives `len() <= 4096`.
  - `exception_frame_without_usable_type_stays_transport`: no `:exception-type` → `Transport(_)`.
  - `other_frames_stay_transport`: `:message-type=event`, missing `:message-type`, `:message-type=Int32`, `:message-type=bogus`, and `RawMessage::Invalid(None)` → `Transport(_)`.
  - `service_error_without_message_uses_payload`: `service_err_no_message([exception_type("accessDeniedException")], br#"{"message":{"x":"<BILLING_MSG>"}}"#)` → `QuotaExceeded`; payload `{}` → `Refused { reason == "{}" }`.
  - `service_error_empty_message_is_kept`: `stream_err(None, "", [exception_type("accessDeniedException")])` (payload `{}`) → `Refused { reason == "" }`.
  - `service_error_invalid_raw_without_message_uses_empty`: `RawMessage::Invalid(None)`, code `AccessDeniedException`, no message → `Refused { reason == "" }`.

- [ ] **Step 2: Run the tests and confirm they fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib error::tests`
Expected: the new tests fail (`Transport` where a classified error is expected, or wrong `Refused` reason); all SMA-940 tests pass.

- [ ] **Step 3: Implement** the four helpers above, the `SdkError::ResponseError(resp)` arm (`classify_frame(resp.raw()).unwrap_or_else(|| ModelError::Transport(format!("{err:?}")))`), and in the `ServiceError` arm use `svc.err().message()` when `Some`, else `frame_message(m.payload())` for `RawMessage::Decoded(m)`, else `""`. Add a `tracing::debug!` in `classify_frame` (target above, fields `message_type`, `code`, `len`, text `"bedrock stream frame error"`). Update the module doc and the `map_stream_error` rustdoc so neither lists `ResponseError` as always transport; describe the new rule in a few lines.

- [ ] **Step 4: Run the tests and confirm they pass**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib`
Expected: all pass.

- [ ] **Step 5: Lint and commit**

Run: `cargo fmt --all && cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings` — expected clean.
Commit `crates/paigasus-helikon-providers-bedrock/src/error.rs` with `fix(providers): SMA-943 classify bedrock error frames and undecodable stream exceptions`.

---

### Task 2: Conformance tests through the real SDK

**Files:**
- Modify: `tests/provider-stream-conformance/src/eventstream.rs` (new helper after `exception_frame`, doc fix on `exception_frame`, new tests in its `tests` module)

**Interfaces:**
- Consumes: Task 1 behavior; existing `exception_frame`, `frame`, `frame_raw`, `invoke_items`.
- Produces: `pub fn error_frame(code: &str, message: &str) -> Vec<u8>` — one complete frame with headers `:message-type=error`, `:error-code=<code>`, `:error-message=<message>` in that order, empty payload. HAND-AUTHORED doc note: names from botocore `eventstream.py` and `parsers.py`; no captured Bedrock stream holds one.

- [ ] **Step 1: Write the failing tests**
  - `error_frame_headers_are_exactly_the_three_names`: decode `error_frame("ThrottlingException", "m")` like the existing pin test does; assert the three `(name, value)` pairs in order.
  - `error_frame_throttling_gives_rate_limited`: `invoke_items(vec![error_frame("ThrottlingException", "slow")])` → exactly one item, `Err(RateLimited { .. })`.
  - `error_frame_after_message_start_gives_quota_exceeded`: `messageStart` frame (as `exception_after_message_start_gives_quota_exceeded` builds it), then `error_frame("AccessDeniedException", <billing text>)` → last item `Err(QuotaExceeded { .. })`, no `Finish`.
  - `error_frame_unknown_code_gives_transport`: `error_frame("InternalFailure", "x")` → one `Err(Transport(_))`.
  - `undecodable_validation_exception_gives_context_length`: `exception_frame("validationException", br#"{"message":{"t":"Input is too long"}}"#)` → one `Err(ContextLengthExceeded)`.
  - `access_denied_with_non_string_message_gives_quota_exceeded`: `exception_frame("accessDeniedException", <{"message":{"x":"…INVALID_PAYMENT_INSTRUMENT…"}}>)` → one `Err(QuotaExceeded { .. })`.
  - `undecodable_event_frame_stays_transport`: `frame_raw("contentBlockDelta", br#"{"contentBlockIndex":"not a number"}"#)` → an `Err(Transport(_))` item. (If the SDK accepts that payload, pick another type mismatch that it rejects and say so in a comment.)

- [ ] **Step 2: Confirm the new behavior tests fail without Task 1** — skip if Task 1 is already committed; instead note in the report that each input gives `Transport` (or `Refused` for the access-denied case) under the pre-change code per the spec's retry table.

- [ ] **Step 3: Implement `error_frame`** and fix the `exception_frame` doc version `1.160.0` → `1.161.0`.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance eventstream`.
Expected: all pass.

- [ ] **Step 5: Lint and commit**

Run fmt and clippy for the conformance package (`-D warnings`). Commit with `test(providers): SMA-943 pin bedrock error frame routing through the sdk`.

---

### Task 3: README and book

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md:278`
- Modify: `docs/book/src/concepts/model-providers.md:415`

- [ ] **Step 1: Replace the two `Transport` sentences** at the end of each paragraph (they are identical) with the new rule, in Simplified Technical English, short sentences:
  - A stream frame with `:message-type: error` uses `:error-code` and `:error-message`.
  - A modeled exception whose payload fails to decode uses its `:exception-type` header.
  - The message comes from the string `message`, `Message` or `errorMessage` member, else from the payload text (at most 4096 bytes). This also applies when a decoded stream exception has no string message.
  - A frame with a missing or unknown code still gives `Transport`, and `RetryingModel` retries `Transport`.
  Keep both copies identical.

- [ ] **Step 2: Verify**

Run: `npx markdownlint-cli2 crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md` — expected "0 error(s)" and "Linting: 2 file(s)". Run `mdbook build docs/book` if `mdbook` is installed; else note it.

- [ ] **Step 3: Commit** with `docs(providers): SMA-943 describe the bedrock error frame mapping`.
