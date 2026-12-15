# SMA-940 Bedrock stream exception codes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Bedrock `ConverseStream` exception gives the same `ModelError` variant as the same error at send time, also when its payload has no error code.

**Architecture:** A new `map_stream_error` in the Bedrock crate's private `error` module replaces `map_sdk_error`. When the payload code is absent or empty, it reads the last `:exception-type` header from `RawMessage::Decoded`, normalizes the first character to ASCII uppercase, and sends it to the existing `classify` table. End-to-end tests in the conformance crate serve hand-built exception frames through the real SDK decoder.

**Tech Stack:** Rust, `aws-sdk-bedrockruntime` 1.160.0, `aws-smithy-types` 1.10.0 (`event_stream::{Message, Header, HeaderValue, RawMessage}`), `tracing`.

**Spec:** `docs/superpowers/specs/2026-12-15-sma-940-bedrock-stream-exception-code-design.md`

## Global Constraints

- No change to `classify` or to the send-time path (`map_sdk_http_error`, `send_failure`).
- All new items are `pub(crate)` in the private `error` module. No public API change, no manual version bump.
- The payload code wins over the header. The header is used only when the payload code is `None` or empty after `trim`.
- The same first-character normalization applies to the code from both sources. It works on `char`s, never on byte slices.
- The last `:exception-type` header wins.
- `retry_after_ms` is always `None` on the stream path.
- The debug log records the code, the source (`payload`, `header` or `none`) and the message length, never the message text.
- Test frames are labeled HAND-AUTHORED with their sources (`CONTRIBUTING.md` → "Wire-format fixtures").
- User-facing text (book, README, CHANGELOG, doc comments) is in ASD-STE100 Simplified Technical English.
- Commit prefix `<type>(providers): SMA-940 <lowercase message>`. `providers-bedrock` is not an allowed scope in `.versionrc`.

## Review Focus

- A payload code with surrounding spaces (`" ThrottlingException "`): `trim` is for the emptiness check only; a non-empty code is given to `classify` after normalization. Test: `payload_code_is_trimmed_before_classify` — expect `RateLimited`. (Task 1)
- A header value of exactly one character (`"x"`): normalization must not panic and gives `Other`. Test inside `non_ascii_first_char_does_not_panic` loop. (Task 1)
- An exception after content was emitted: the error still reaches the caller with the mapped variant (no retry). Test: `exception_after_message_start_gives_quota_exceeded` checks the stream yields the error as its last item. (Task 2)
- A future `RawMessage` variant: the `_ => None` arm. No test possible; the reviewer checks the arm exists. (Task 1)
- The stream gate after a terminal event: unchanged; existing tests in `stream.rs` cover it. No new test.

---

### Task 1: `map_stream_error` in the Bedrock error module

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/error.rs` (module doc, replace `map_sdk_error` at lines ~110-140, tests incl. the SMA-915 test `stream_error_invalid_payment_instrument_needs_a_code`)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/model.rs:22` and `:179` (import and call)

**Interfaces:**
- Produces: `pub(crate) fn map_stream_error<E>(err: SdkError<E, aws_smithy_types::event_stream::RawMessage>) -> ModelError where E: ProvideErrorMetadata + std::fmt::Debug`
- Produces (private): `fn exception_type_code(raw: &RawMessage) -> Option<String>` and `fn normalize_code(code: &str) -> String` (first char ASCII-uppercased, rest unchanged).

- [ ] **Step 1: Write the failing unit tests** in `error.rs` `mod tests`, under a `// ── stream exception codes (SMA-940) ──` header. Add a helper:

```rust
fn stream_err(
    payload_code: Option<&str>,
    message: &str,
    headers: Vec<aws_smithy_types::event_stream::Header>,
) -> SdkError<aws_smithy_types::error::ErrorMetadata, RawMessage>
// builds ErrorMetadata (code only when Some), RawMessage::Decoded(Message::new_from_parts(headers, b"{}".to_vec()))
fn exception_type(v: &str) -> Header // Header::new(":exception-type", HeaderValue::String(v.to_owned().into()))
```

Tests and assertions:
- `header_only_maps_each_modeled_exception`: table, payload code `None`:
  `throttlingException`→`RateLimited { retry_after_ms: None }`, `serviceUnavailableException`→`Unavailable`, `internalServerException`→`Unavailable`, `modelStreamErrorException`→`Unavailable`, `validationException` + "Input is too long for requested model."→`ContextLengthExceeded`.
- `header_only_access_denied_maps_to_refused_or_quota`: `accessDeniedException` + "no access"→`Refused { reason: "no access" }`; + `BILLING_MSG`→`QuotaExceeded`.
- `payload_code_wins_over_header`: code `ValidationException`, message "missing field", header `throttlingException` → `Other`.
- `lower_camel_payload_code_is_normalized`: code `throttlingException`, no header → `RateLimited`.
- `empty_payload_code_falls_back_to_header`: code `""` and code `"  "`, header `throttlingException` → `RateLimited`.
- `payload_code_is_trimmed_before_classify`: code `" ThrottlingException "` → `RateLimited`.
- `last_exception_type_header_wins`: headers `[validationException, throttlingException]` → `RateLimited`.
- `non_ascii_first_char_does_not_panic`: for header in `["éxception", "x", "ß"]` → `Other`.
- `unknown_header_names_the_exception`: header `fooException` → `Other` whose `to_string()` contains `FooException`.
- Defensive (doc comment: "The SDK cannot produce this: `parse_response_headers` rejects such a frame before `unmarshall`."): `no_header_gives_other`; `non_string_header_gives_other` (`HeaderValue::Int32(1)`); `invalid_raw_message_gives_other` (`RawMessage::Invalid(None)`).
- `stream_transport_variants_stay_transport`: `SdkError::timeout_error(...)` with `RawMessage` type → `Transport(_)`.
- Change `stream_error_invalid_payment_instrument_needs_a_code`: rename to `stream_error_invalid_payment_instrument_maps_with_or_without_a_payload_code`; payload code `AccessDeniedException` → `QuotaExceeded`; no payload code + header `accessDeniedException` → `QuotaExceeded`; no payload code and no header → `Other`. Update its comment.

- [ ] **Step 2: Run and confirm they fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib error::tests`
Expected: compile error, `map_stream_error` not found.

- [ ] **Step 3: Implement** `map_stream_error`, `exception_type_code`, `normalize_code`; delete `map_sdk_error`; update `model.rs`. In `map_stream_error` for `ServiceError`: pick the code per Global Constraints; emit

```rust
tracing::debug!(code = code.as_deref().unwrap_or(""), source, len = message.len(), "bedrock stream exception");
```

then `classify(code.as_deref(), None, message, None)`. `exception_type_code`: `match raw { RawMessage::Decoded(m) => m.headers().iter().rev().find(|h| h.name().as_str() == ":exception-type").and_then(|h| h.value().as_string().ok()).map(|s| s.as_str()).filter(|s| !s.is_empty()).map(normalize_code), _ => None }`. Update the module doc and the doc comment (the old "`map_sdk_error` wraps it" text; explain the header fallback and why the payload code wins).

- [ ] **Step 4: Run the crate tests and clippy**

Run: `cargo test -p paigasus-helikon-providers-bedrock` and `cargo clippy -p paigasus-helikon-providers-bedrock --all-targets -- -D warnings` and `cargo fmt --all`
Expected: all pass, no warnings.

- [ ] **Step 5: Commit**

`fix(providers): SMA-940 map a stream exception by its exception-type header`

---

### Task 2: End-to-end exception frames in the conformance suite

**Files:**
- Modify: `tests/provider-stream-conformance/src/eventstream.rs` (new `pub fn exception_frame`, new tests, delete the `repro_sma_940` module at the end of the file)

**Interfaces:**
- Consumes: Task 1 behavior through `BedrockModel::invoke`.
- Produces: `pub fn exception_frame(exception_type: &str, payload: &[u8]) -> Vec<u8>` — headers in this order: `:message-type`=`exception`, `:exception-type`=`exception_type`, `:content-type`=`application/json`. Doc comment: HAND-AUTHORED; member names from vendored `aws-sdk-bedrockruntime-1.160.0/src/event_stream_serde.rs`; required headers from `aws-smithy-eventstream-0.61.6/src/smithy.rs` (`parse_response_headers`); a `# Panics` section like `frame_raw`.

- [ ] **Step 1: Write the failing tests** in the existing `mod tests`. A shared async helper `invoke_items(chunks: Vec<Vec<u8>>) -> Vec<Result<ModelEvent, ModelError>>` that serves the chunks (as in `bedrock_reads_hand_built_frames_over_local_http`) and collects every item.
- `exception_frame_headers_are_exactly_the_three_the_decoder_requires`: decode `exception_frame("throttlingException", br#"{"message":"m"}"#)`; assert the three header pairs in order and the payload bytes.
- `exception_as_only_frame_gives_rate_limited_first_and_only`: chunks `[exception_frame("throttlingException", br#"{"message":"slow down"}"#)]`; assert `items.len() == 1` and `items[0]` is `Err(ModelError::RateLimited { retry_after_ms: None })`.
- `exception_after_message_start_gives_quota_exceeded`: chunks `[frame("messageStart", &json!({"role":"assistant"})), exception_frame("accessDeniedException", <message containing INVALID_PAYMENT_INSTRUMENT>)]`; assert the last item is `Err(QuotaExceeded { .. })` and no `Finish` event exists. Label the access-denied frame HAND-AUTHORED, no source shows Bedrock sends it.
- `exception_with_type_in_payload_still_gives_rate_limited`: payload `{"__type":"ThrottlingException","message":"slow down"}` → `RateLimited`.
- `exception_with_non_json_payload_maps_by_header`: `exception_frame("serviceUnavailableException", b"not json")` → `Unavailable`. Comment: the SDK builds an unhandled error with empty metadata, and the header rule gives the mapped variant; this pins that change.

- [ ] **Step 2: Delete the `repro_sma_940` module.**

- [ ] **Step 3: Run**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --lib eventstream`
Expected: all pass. Task 1 is already in place, so these tests pass on the first run. The reproduction showed `Other` for the same frames before Task 1.

- [ ] **Step 4: Commit**

`test(providers): SMA-940 serve bedrock exception frames through the sdk decoder`

---

### Task 3: Book, README and CHANGELOG

**Files:**
- Modify: `docs/book/src/concepts/model-providers.md:411`
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md:274`
- Modify: `crates/paigasus-helikon-providers-bedrock/CHANGELOG.md` (`## [Unreleased]`)

- [ ] **Step 1: Rewrite the paragraph, same text in both files.** Keep the existing first sentences about `ThrottlingException`, `ServiceQuotaExceededException`, `AccessDeniedException`. Replace "This applies when the request is sent. A stream exception without an error code gives `Other`." with sentences that say: the mapping applies when the request is sent and in the stream; a stream exception uses its `:exception-type` header when the payload has no error code; `RetryingModel` retries a stream exception only when it comes before the first event; a stream exception has no `retry_after_ms`; a stream frame with `:message-type: error` gives `Transport`.

- [ ] **Step 2: CHANGELOG** under `## [Unreleased]`:

```markdown
### Fixed

- A stream exception whose payload has no error code now maps by its `:exception-type` header. Before, it gave `Other`.

### Upgrade notes

- A stream exception that gave `Other` now gives `RateLimited` (throttling), `Unavailable` (service unavailable, internal server, model stream error), `ContextLengthExceeded` (a validation error about the context length), `Refused` or `QuotaExceeded` (access denied). Code that matched `Other` for these errors must change.
- `RetryingModel` now retries an in-stream `throttlingException`, `serviceUnavailableException`, `internalServerException` or `modelStreamErrorException` that comes before the first event. This can send more requests.
```

- [ ] **Step 3: Verify**

Run: `npx markdownlint-cli2 docs/book/src/concepts/model-providers.md crates/paigasus-helikon-providers-bedrock/README.md crates/paigasus-helikon-providers-bedrock/CHANGELOG.md` (confirm "Linting: 3 files") and `mdbook build docs/book` if `mdbook` is installed.
Expected: 0 errors.

- [ ] **Step 4: Commit**

`docs(providers): SMA-940 describe the stream exception mapping`

---

### Final gate

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-features --all-targets -- -D warnings`
- [ ] `cargo test -p paigasus-helikon-providers-bedrock -p paigasus-helikon-provider-stream-conformance --all-features`
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --all-features --no-deps`
