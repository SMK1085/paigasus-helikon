# SMA-902 In-band Stream Errors Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An in-band error in an OpenAI Chat stream, a Responses `error` or `response.failed` event, and a LiteLLM mid-stream error frame give the same `ModelError` variant as the HTTP error path.

**Architecture:** One shared classifier in `providers-openai/src/error.rs` (`classify_api_error`) takes an `ErrorOrigin` and the `code`/`type`/`message` strings. A status is derived from an in-band object by `inband_status`. The Chat loop detects an `error` object on the parsed `Value` before the typed parse. The Responses arms call the same classifier. The LiteLLM crate takes its mid-stream status from `error.code`.

**Tech Stack:** Rust, `serde_json::Value`, `reqwest::StatusCode`, `tracing`, wiremock tests.

**Spec:** `docs/superpowers/specs/2026-12-08-sma-902-openai-chat-inband-error-design.md`

## Global Constraints

- No log line holds a server message, a raw event, or a server `type`/`code` string (spec goal 3).
- No HTTP error result changes. The existing tests of `src/error.rs` and `src/backend/transport.rs` stay unchanged and green.
- All new items are `pub(crate)` or private. No public API change.
- `Other` texts: HTTP `openai api error [{status}]: {message}` (unchanged); stream with status `openai stream error [{status}]: {message}`; stream with no status `openai stream error: {message}`. `{status}` is the `Display` of `reqwest::StatusCode` (`400 Bad Request`).
- Commit format `<type>(<scope>): SMA-902 <lowercase message>`. Scopes (from `.versionrc`): `providers-openai`, `providers` (for the LiteLLM crate: `providers-litellm` is not allowed), `spec`, `plan`. End each commit message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Run `cargo fmt --all` and `cargo clippy --workspace --all-features --all-targets -- -D warnings` before each commit.
- Do not run `git checkout`, `git switch`, `git reset`, `git stash` or `git merge`. Stage files by explicit path. Never `git add -A`.
- Work in the foreground. Do not end a task while a cargo command still runs.
- Wire fixtures follow CONTRIBUTING.md "Wire-format fixtures" (label, edits, `:` header).

## Review Focus

1. A healthy Chat chunk with `"error": null`, `"error": ""` or `"error": false` must parse normally and give `Finish`. Pinned in Task 3 (cases 8 and 9 plus a `false` case).
2. An in-band error object with an unknown `type` and `code` must not leak those strings into the error text or a `paigasus::` log line. Pinned in Task 3 (case 2 and log test 3).
3. A Responses `error` event after the terminal event must still be dropped, with no `Err`. Pinned in Task 4 (step 1, existing `late error` and `responses_failed_after_completed` tests run unchanged).
4. An in-band 4xx code that is not 401/403/429 (for example `"404"`) must give `Other` with the status, not `Refused`. Pinned in Task 2 (parity row `code: "404"`).
5. A LiteLLM frame with a `code` that is a number (not a string) must keep the 500 default. Pinned in Task 5 (`status_from_code` non-string case).

---

### Task 1: Shared classifier and status table (`src/error.rs`)

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/error.rs`
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (the inline match in `gate_stream_error`, about lines 819-830)

**Interfaces:**
- Produces:
  - `pub(crate) enum ErrorOrigin { Http(reqwest::StatusCode), Stream(Option<reqwest::StatusCode>) }`
  - `pub(crate) fn classify_api_error(origin: ErrorOrigin, code: Option<&str>, ty: Option<&str>, message: &str, retry_after_ms: Option<u64>) -> ModelError`
  - `pub(crate) fn inband_status(code: Option<&str>, ty: Option<&str>) -> Option<reqwest::StatusCode>`
  - `pub(crate) fn model_error_kind(e: &ModelError) -> &'static str` (names: `unavailable`, `rate_limited`, `context_length_exceeded`, `refused`, `rejected`, `transport`, `other`, wildcard `unknown`)
  - `map_api_error_response` keeps its signature.

- [ ] **Step 1: Write failing unit tests in `src/error.rs` `mod tests`**

```rust
#[test]
fn inband_status_table() {
    use reqwest::StatusCode as S;
    let s = |c: Option<&str>, t: Option<&str>| inband_status(c, t);
    assert_eq!(s(Some("429"), None), Some(S::TOO_MANY_REQUESTS));
    assert_eq!(s(Some("500"), Some("throttling_error")), Some(S::INTERNAL_SERVER_ERROR)); // rule 1 wins
    assert_eq!(s(Some("400"), None), Some(S::BAD_REQUEST));
    assert_eq!(s(Some("599"), None).map(|x| x.as_u16()), Some(599));
    for bad in ["600", "399", "099", "4290", "4a9", "", " 429"] {
        assert_eq!(s(Some(bad), None), None, "{bad}");
    }
    assert_eq!(s(Some("rate_limit_exceeded"), None), Some(S::TOO_MANY_REQUESTS));
    assert_eq!(s(Some("insufficient_quota"), None), Some(S::TOO_MANY_REQUESTS));
    assert_eq!(s(None, Some("throttling_error")), Some(S::TOO_MANY_REQUESTS));
    assert_eq!(s(Some("invalid_api_key"), None), Some(S::UNAUTHORIZED));
    assert_eq!(s(None, Some("authentication_error")), Some(S::UNAUTHORIZED));
    assert_eq!(s(Some("server_error"), None), Some(S::INTERNAL_SERVER_ERROR));
    assert_eq!(s(None, Some("server_error")), Some(S::INTERNAL_SERVER_ERROR));
    assert_eq!(s(None, Some("internal_server_error")), Some(S::INTERNAL_SERVER_ERROR));
    assert_eq!(s(None, Some("rate_limit_error")), None); // not in the table (spec non-goal)
    assert_eq!(s(Some("teapot"), Some("weird")), None);
    assert_eq!(s(None, None), None);
}

#[test]
fn stream_without_status() {
    let c = |code, ty, m| classify_api_error(ErrorOrigin::Stream(None), code, ty, m, None);
    assert!(matches!(c(Some("context_length_exceeded"), None, "m"), ModelError::ContextLengthExceeded));
    assert!(matches!(c(None, Some("content_filter"), "blocked"), ModelError::Refused { reason } if reason == "blocked"));
    let e = c(Some("teapot"), Some("weird"), "m");
    assert!(matches!(e, ModelError::Other(_)));
    assert_eq!(e.to_string(), "openai stream error: m");
}

#[test]
fn stream_with_status_text_and_order() {
    let c = |st: u16, code, ty| classify_api_error(
        ErrorOrigin::Stream(Some(reqwest::StatusCode::from_u16(st).unwrap())), code, ty, "m", None);
    assert_eq!(c(400, Some("400"), None).to_string(), "openai stream error [400 Bad Request]: m");
    // status rules come before body rules
    assert!(matches!(c(500, Some("500"), Some("content_filter")), ModelError::Unavailable));
    assert!(matches!(c(429, Some("429"), Some("content_filter")), ModelError::RateLimited { retry_after_ms: None }));
    assert!(matches!(c(500, Some("context_length_exceeded"), None), ModelError::Unavailable));
    assert!(matches!(c(401, Some("401"), None), ModelError::Refused { reason } if reason == "m"));
}

#[test]
fn model_error_kind_names() {
    assert_eq!(model_error_kind(&ModelError::Unavailable), "unavailable");
    assert_eq!(model_error_kind(&ModelError::RateLimited { retry_after_ms: None }), "rate_limited");
    assert_eq!(model_error_kind(&ModelError::ContextLengthExceeded), "context_length_exceeded");
    assert_eq!(model_error_kind(&ModelError::Other(anyhow::anyhow!("x"))), "other");
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --lib error::tests`
Expected: compile error (`inband_status`, `classify_api_error`, `ErrorOrigin`, `model_error_kind` not found).

- [ ] **Step 3: Implement in `src/error.rs`**

Rule order in `classify_api_error` (spec "Shared classifier"): status 5xx → `Unavailable`; status 429 → `RateLimited { retry_after_ms }`; `code == "context_length_exceeded"` → `ContextLengthExceeded`; `ty == "content_filter"` → `Refused { reason: message }`; status 401/403 → `Refused`; else `Other` with the text from Global Constraints. `map_api_error_response` calls `classify_api_error(ErrorOrigin::Http(resp.status_code), api.code.as_deref(), api.r#type.as_deref(), &api.message, retry_after_ms)`. `inband_status` follows the spec table exactly (rule 1: exactly 3 ASCII digits, 400..=599). Update the module doc and the doc of `map_api_error_response` for the new order. Replace the inline match in `gate_stream_error` with `model_error_kind(&e)`.

- [ ] **Step 4: Run the crate tests**

Run: `cargo test -p paigasus-helikon-providers-openai`
Expected: all pass, including the unchanged existing `maps_*` tests.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/src/error.rs crates/paigasus-helikon-providers-openai/src/backend/responses.rs
git commit -m "refactor(providers-openai): SMA-902 share one api error classifier for http and stream errors"
```

---

### Task 2: Tolerant read of an in-band error object, and the parity table

**Files:**
- Create: `crates/paigasus-helikon-providers-openai/src/backend/inband.rs`
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/mod.rs` (add `pub(crate) mod inband;`)

**Interfaces:**
- Consumes: Task 1 `classify_api_error`, `inband_status`, `ErrorOrigin`; `transport::map_error_status(status, &HeaderMap, &[u8]) -> ModelError` (exists).
- Produces: `pub(crate) fn map_inband_error(error: &serde_json::Map<String, serde_json::Value>) -> ModelError`. Reads `message` (`as_str`, else `""`), `type` (`as_str`), `code` (`as_str`, else `as_u64` as a decimal string). Ignores other keys. Never fails.

- [ ] **Step 1: Write failing tests in `inband.rs` `mod tests`**

- `tolerant_read`: integer `code: 401` → `Refused { reason: "m" }`; integer `code: 400` → `Other` whose text contains `[400 Bad Request]`; `message: 7` with `code: "401"` → `Refused { reason: "" }`; `type: 5, code: null, param: {}` → `Other` with text `openai stream error: m`; `{}` → `Other` with text `openai stream error: `; unknown keys (`provider_specific_fields`, `object`) are ignored.
- `parity_with_http_path`: a table of `E` JSON strings. For each row: `status = inband_status(code, type)` must be `Some(S)`; then `std::mem::discriminant(&map_inband_error(E))` equals `std::mem::discriminant(&map_error_status(S, &HeaderMap::new(), format!("{{\"error\":{E}}}").as_bytes()))`. Each `E` has a string `message` and string-or-null `code`/`type`/`param`. Rows:
  - `{"message":"m","code":"429"}`, `"500"`, `"503"`, `"401"`, `"403"`, `"400"`, `"404"`
  - `{"message":"m","type":"content_filter","code":"500"}` (both `Unavailable`)
  - `{"message":"m","type":"content_filter","code":"429"}` (both `RateLimited`)
  - `{"message":"m","type":"server_error","code":"context_length_exceeded"}` (both `Unavailable`)
  - `{"message":"m","type":"throttling_error","code":null}` (both `RateLimited`)
  - `{"message":"m","type":"authentication_error","code":null}` (both `Refused`)
  - `{"message":"m","type":"invalid_request_error","param":"messages","code":"400"}` (both `Other`)
  - Also assert the expected variant name per row with `model_error_kind`, so a row cannot pass with both sides wrong.

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --lib backend::inband`
Expected: compile error (`map_inband_error` not found).

- [ ] **Step 3: Implement `map_inband_error`** with `classify_api_error(ErrorOrigin::Stream(inband_status(code, ty)), code, ty, message, None)`. Module doc: cite spec decision 3 and that this read is more tolerant than `WrappedError` on purpose.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p paigasus-helikon-providers-openai --lib backend::inband`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/src/backend/inband.rs crates/paigasus-helikon-providers-openai/src/backend/mod.rs
git commit -m "fix(providers-openai): SMA-902 read an in-band error object tolerantly and classify it"
```

---

### Task 3: Chat loop detection, fixture, and Chat tests

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/chat.rs` (`invoke`, about lines 94-117; `mod tests` SMA-893 block about lines 2078-2182)
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/test_support.rs` (new helper)
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/chat_litellm_inband_error_rate_limit.txt`
- Modify: `crates/paigasus-helikon-providers-openai/tests/chat_streaming.rs`

**Interfaces:**
- Consumes: Task 2 `map_inband_error`, Task 1 `model_error_kind`; `event::{parse_json, parse_value, ParseFailure}`.
- Produces: `pub(crate) fn assert_no_sentinel_in_logs(sentinel: &str)` in `test_support.rs` (checks `test_tracing::captured_with_debug()` only); `pub(crate) fn assert_not_in_paigasus_logs(needle: &str)` (checks only lines whose target starts with `paigasus::`).

- [ ] **Step 1: Create the fixture.** Copy the raw bytes from `/private/tmp/claude-501/s/383208808746/scratchpad/sma902/up_mid_ratelimit.body` (SHA-256 `e6beff9893b395279021055d31e9b8f76b5daa71f5befc32f94b248d64b7686f`; the same bytes are in the spec, "Wire evidence"). Put a `:` comment header first. Label CAPTURED from a LiteLLM proxy; endpoint `POST /v1/chat/completions` (stream); LiteLLM 1.112.3, image `ghcr.io/berriai/litellm:main-stable` digest `sha256:316c6ca078b508527a05db43293262aef49b13b1e018259c7628bfc9f5c25799`; date 2026-12-08; the upstream frames were synthetic, the bytes that LiteLLM sent are real; the raw SHA-256; Removed: nothing; Added: the `:` header; Changed: nothing. Follow the header style of `tests/fixtures/chat_text_usage_trailing.txt`. Verify the body after the header byte for byte: `tail -n 8 <fixture> | shasum -a 256` must give the raw SHA-256 (adjust the line count if the header layout differs; the check is that the bytes after the header equal the raw file).

- [ ] **Step 2: Write failing wiremock tests in `tests/chat_streaming.rs`** (inline bodies are HAND-AUTHORED; each names its source in a comment):
  1. `inband_rate_limit_from_litellm_capture`: fixture → `[Ok(TokenDelta{text:"Hel"}), Ok(TokenDelta{text:"lo"}), Err(RateLimited{retry_after_ms:None})]`, exactly 3 items.
  2. `inband_unknown_error_is_other_without_type_or_code`: `{"error":{"message":"m","type":"sma902_unknown_type","code":"sma902_unknown_code"}}` → last item `Err(Other)`; text starts with `openai stream error:`; text does not contain `malformed openai stream event`, `sma902_unknown_type`, `sma902_unknown_code`.
  3. `inband_server_error_is_unavailable`: `{"error":{"message":"m","type":"server_error","param":null,"code":null}}` → `Unavailable`.
  4. `inband_integer_code_400_is_other_with_status`: `{"error":{"message":"m","type":"BadRequestError","code":400}}` → `Other`, text contains `[400 Bad Request]`.
  5. `inband_integer_code_429_is_rate_limited`.
  6. `inband_401_is_refused`: `code: "401"` → `Refused { reason: "m" }`.
  7. `inband_context_length_exceeded`: `{"error":{"message":"too long","type":"invalid_request_error","code":"context_length_exceeded"}}` → `ContextLengthExceeded`.
  8. `null_error_key_on_healthy_chunk_finishes`: a content chunk with `"error":null`, a finish chunk, `[DONE]` → all `Ok`, last is `Finish`.
  9. `non_object_error_key_on_healthy_chunk_finishes`: same with `"error":"x"`, and a second run with `"error":false`.
  10. `error_object_wins_over_choices`: a chunk with a content delta and `"error":{"message":"m","code":"500"}` → only `Err(Unavailable)`; no `TokenDelta`.
  11. `inband_error_after_finish_chunk_has_no_finish`: content, finish chunk, error frame → last is `Err`; no `Finish` anywhere.

- [ ] **Step 3: Change and add the log tests in `src/backend/chat.rs` `mod tests`** (after the SMA-893 tests; each calls `test_tracing::start()` and `assert_canary().await`):
  1. Rename `error_object_chunk_gives_err_without_payload` to `error_object_without_status_is_other_and_message_not_logged`. New assertions: last item `Err(Other)`; `last_err_text` starts with `openai stream error:`; `assert_no_sentinel_in_logs("SMA893_SENTINEL_c2")`. Add a comment: the message is in the error text by design (SMA-902 spec goal 2).
  2. `inband_message_not_logged`: run a rate-limit error (`code: "429"`) and an unknown error, each with message `SMA902_SENTINEL_MSG` → `assert_no_sentinel_in_logs("SMA902_SENTINEL_MSG")`.
  3. `inband_type_and_code_not_logged`: `{"error":{"message":"m","type":"sma902_type_sentinel","code":"sma902_code_sentinel"}}` → `assert_not_in_paigasus_logs` for both strings. Also assert that a `paigasus::openai::chat` line with `api_error` and `other` exists.

- [ ] **Step 4: Run and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --test chat_streaming && cargo test -p paigasus-helikon-providers-openai --lib backend::chat`
Expected: cases 1-7, 10, 11 and the log tests fail (`malformed openai stream event`). Cases 8 and 9 already pass. Note which fail; the PR records this mutation check.

- [ ] **Step 5: Implement in `invoke`.** Replace `parse_event::<CreateChatCompletionStreamResponse>(&data).map_err(ParseFailure::without_event_type)` with: `parse_json(&data)`; if `value.get("error")` is `Some(Value::Object(map))` → `let e = map_inband_error(map)`, one `tracing::debug!(target: "paigasus::openai::chat", kind = "api_error", variant = model_error_kind(&e), "in-band stream error")`, `yield Err(e); return;`; else `parse_value::<CreateChatCompletionStreamResponse>(value, data.len()).map_err(ParseFailure::without_event_type)` and the existing match. Update the doc of `invoke`.

- [ ] **Step 6: Run the tests**

Run: `cargo test -p paigasus-helikon-providers-openai`
Expected: all pass.

- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/src/backend/chat.rs crates/paigasus-helikon-providers-openai/src/backend/test_support.rs crates/paigasus-helikon-providers-openai/tests/chat_streaming.rs crates/paigasus-helikon-providers-openai/tests/fixtures/chat_litellm_inband_error_rate_limit.txt
git commit -m "fix(providers-openai): SMA-902 map an in-band chat stream error to its api error type"
```

---

### Task 4: Responses `error` and `response.failed` events

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (`consume_inner` arms `ResponseFailed` and `ResponseError`, about lines 1195-1214; tests near lines 3466-3469 and the log tests block)
- Modify: `crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs`

**Interfaces:**
- Consumes: Task 1 `classify_api_error`, `inband_status`, `ErrorOrigin`, `model_error_kind`.

- [ ] **Step 1: Write failing tests**
  - `tests/responses_streaming.rs`: `failed_server_error_is_unavailable`: `run(FAILED)` → exactly one `Err(Unavailable)`, last item.
  - `src/backend/responses.rs` `mod tests` (use `run_responses`; bodies HAND-AUTHORED after async-openai 0.43 `ResponseErrorEvent`/`ResponseError`, say so in a comment):
    - `error_event_rate_limit`: `{"type":"error","sequence_number":1,"code":"rate_limit_exceeded","message":"m","param":null}` → `RateLimited { retry_after_ms: None }`.
    - `error_event_without_code_is_other`: `code: null` → `Other`, text `openai stream error: m`.
    - `failed_unknown_code_is_other_without_code`: `response.failed` with `"error":{"code":"invalid_prompt","message":"m"}` → `Other`; text starts with `openai stream error:`; does not contain `invalid_prompt`.
    - `failed_without_error_object`: `response.failed` with no `error` → `Other` with text exactly `response.failed with no error details`.
    - `error_event_message_and_code_not_logged`: `test_tracing::start()`, `assert_canary().await`; message `SMA902_SENTINEL_RESP`, code `sma902_resp_code` → `assert_no_sentinel_in_logs("SMA902_SENTINEL_RESP")`, `assert_not_in_paigasus_logs("sma902_resp_code")`.
  - Update the existing test at about line 3466-3469 (`server_error`, `upstream model unavailable`): it now expects `Err(Unavailable)`. Change only the assertion, and add a comment `// SMA-902: code server_error now maps to Unavailable.`

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --test responses_streaming && cargo test -p paigasus-helikon-providers-openai --lib backend::responses`
Expected: the new tests fail (they get `Other` with the plain message).

- [ ] **Step 3: Implement.** `ResponseError(e)`: `classify_api_error(ErrorOrigin::Stream(inband_status(e.code.as_deref(), None)), e.code.as_deref(), None, &e.message, None)`. `ResponseFailed(e)`: with `Some(err)`, get the code string with `serde_json::to_value(&err.code).ok()` and `as_str()`, then classify with `err.r#type.as_deref()`; with `None`, keep `Other("response.failed with no error details")`. Both arms write one `tracing::warn!(target: "paigasus::openai::responses", kind = "api_error", variant = model_error_kind(&e), "Responses API error event")` with no message and no code. Remove the old WARN fields `code` and `message`.

- [ ] **Step 4: Run all crate tests**

Run: `cargo test -p paigasus-helikon-providers-openai`
Expected: all pass. The after-terminal tests (`responses_failed_after_completed.txt`, the `late error` case) pass with no change.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs
git commit -m "fix(providers-openai): SMA-902 map responses error and response.failed events to their api error type"
```

---

### Task 5: LiteLLM mid-stream status from `code`

**Files:**
- Modify: `crates/paigasus-helikon-providers-litellm/src/model.rs` (mid-stream check, about line 188)
- Create: `crates/paigasus-helikon-providers-litellm/tests/fixtures/inband_error_rate_limit.txt`
- Modify: `crates/paigasus-helikon-providers-litellm/tests/streaming.rs`

**Interfaces:**
- Produces: `fn status_from_code(error: &serde_json::Value) -> u16` (private, in `src/model.rs` or `src/error.rs` of the litellm crate): `error.get("code").and_then(Value::as_str)`; exactly 3 ASCII digits in 400..=599 → that number; else `500`.

- [ ] **Step 1: Write failing tests**
  - Unit `status_from_code_cases`: `"429"`→429, `"500"`→500, `"400"`→400, `"600"`→500, `"399"`→500, `"4290"`→500, `"abc"`→500, no `code`→500, `code: 429` (number)→500.
  - Fixture `inband_error_rate_limit.txt`: the same captured bytes as Task 3 step 1, with a `:` header of the same content; this crate's `.gitattributes` rule covers `tests/fixtures/*.txt`.
  - `tests/streaming.rs` `inband_rate_limit_frame_is_rate_limited`: `run(include_str!("fixtures/inband_error_rate_limit.txt"))` → the two content events, then `Err(RateLimited { retry_after_ms: None })`. Check how `run` handles fixture `:` comment lines first (`events_for` in the same file reads fixtures); use the same helper the other fixtures use.
  - `inband_500_frame_is_unavailable` and `inband_frame_without_code_is_unavailable` (inline, HAND-AUTHORED from the capture key set).

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p paigasus-helikon-providers-litellm`
Expected: `status_from_code` missing; the rate-limit stream test gets `Unavailable`.

- [ ] **Step 3: Implement.** In the mid-stream check, pass `status_from_code(err)` in place of the literal `500` to `error_from_body`. Update the comment above the check: cite the SMA-902 capture (LiteLLM 1.112.3), replace "Unverified".

- [ ] **Step 4: Run the tests**

Run: `cargo test -p paigasus-helikon-providers-litellm`
Expected: all pass, including `null_error_field_alongside_choices_is_not_fatal`.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-litellm/src/model.rs crates/paigasus-helikon-providers-litellm/tests/streaming.rs crates/paigasus-helikon-providers-litellm/tests/fixtures/inband_error_rate_limit.txt
git commit -m "fix(providers): SMA-902 take the status of a mid-stream error frame from its code"
```

---

### Task 6: Docs, CHANGELOGs, and all gates

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/README.md` (line 49 paragraph; near line 37 retry text)
- Modify: `docs/book/src/concepts/model-providers.md` (OpenAI paragraph at line 131; the LiteLLM section if it names error variants)
- Modify: `crates/paigasus-helikon-providers-openai/CHANGELOG.md`, `crates/paigasus-helikon-providers-litellm/CHANGELOG.md` (`## [Unreleased]`)

- [ ] **Step 1: Write the docs** in Simplified Technical English (short sentences, active voice). Facts to state, from the spec "Docs": a Chat in-band error object, a Responses `error` event and a Responses `response.failed` event give the same variant as an HTTP error with the same code; their `Other` text starts with `openai stream error`; `RetryingModel` does not retry an in-band error that comes after content (link "Retrying transient errors" in the book); the WARN line of a Responses `error` event no longer holds the message. Change line 49 from "two cases" to the correct list. One CHANGELOG bullet per crate.

- [ ] **Step 2: Run every gate**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
npx markdownlint-cli2 crates/paigasus-helikon-providers-openai/README.md docs/book/src/concepts/model-providers.md
mdbook build docs/book
```

Expected: all exit 0. markdownlint prints `Linting: 2 files` and `0 issues` (in a `.claude/worktrees/*` checkout, pass explicit paths).

- [ ] **Step 3: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/README.md crates/paigasus-helikon-providers-openai/CHANGELOG.md crates/paigasus-helikon-providers-litellm/CHANGELOG.md docs/book/src/concepts/model-providers.md
git commit -m "docs(providers-openai): SMA-902 document how in-band stream errors map"
```
