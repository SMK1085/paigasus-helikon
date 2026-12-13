# SMA-915 Billing Errors as QuotaExceeded Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Bedrock `INVALID_PAYMENT_INSTRUMENT` and Gemini `BILLING_DISABLED` give `ModelError::QuotaExceeded`, and Gemini in-stream errors reach the caller.

**Architecture:** One guarded arm in the Bedrock `classify`. In the Gemini crate, `error.rs` owns all reading of a Google `error` object, and the HTTP path and the stream path both call it.

**Tech Stack:** Rust, serde_json, eventsource-stream, wiremock.

**Spec:** `docs/superpowers/specs/2026-12-13-sma-915-billing-quota-exceeded-design.md`

## Global Constraints

- Work only in the worktree `.claude/worktrees/sma-915-billing-quota`. Do not run a git command that moves HEAD or changes the branch.
- No version bump, no core change, no retry change, no new dependency.
- Gemini 429 `RESOURCE_EXHAUSTED` stays `RateLimited`. Never match Gemini message text for billing.
- Every hand-made wire body has a comment with `HAND-AUTHORED, not captured` and the source of the shape.
- Comments, docs and CHANGELOG text use Simplified Technical English: short sentences, active voice, no idiom.
- A doc comment on a `pub` item must not link to a private item.
- Commit messages: `fix(providers): SMA-915 ...`, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Stage explicit paths, never `git add -A`.

## Review Focus

- `error.code` is a string (`"503"`): the adapter uses `status`, so `UNAVAILABLE` gives `Unavailable` (Task 3).
- `error.code` is out of range (`200`): the adapter uses `status` (Task 3).
- `details` is `null`, an object, or has entries that are not objects: no panic, normal mapping (Task 2).
- `error` is `{}`: the caller gets an `Err`, not silence (Task 3).
- The HTTP error body is JSON with no `error` key: the mapping by status is as before (Task 2).

---

### Task 1: Bedrock billing rule

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/error.rs` (doc table, `classify`, tests)
- Modify: `crates/paigasus-helikon-providers-bedrock/{README.md,CHANGELOG.md}`
- Modify: `docs/book/src/concepts/model-providers.md` ("Throttling and quotas")

**Interfaces:** No signature changes.

- [ ] **Step 1: Write the failing tests** in `error.rs`. Use this constant, with a HAND-AUTHORED comment that names the ticket as the source and says that the full message is not verified:

```rust
const BILLING_MSG: &str =
    "Model access is denied due to INVALID_PAYMENT_INSTRUMENT: a valid payment instrument must be provided.";
```

  - `invalid_payment_instrument_maps_to_quota_exceeded`: `classify(Some("AccessDeniedException"), Some(403), BILLING_MSG, None)` is `QuotaExceeded { message }` with `message == BILLING_MSG`.
  - `invalid_payment_instrument_needs_the_access_denied_code`: the same text with `ValidationException` and with `None` is `Other`.
  - `send_error_invalid_payment_instrument_maps_to_quota_exceeded`: `map_sdk_http_error(service_error("AccessDeniedException", BILLING_MSG, 403))` is `QuotaExceeded`.
  - `stream_error_invalid_payment_instrument_needs_a_code`: `map_sdk_error` on an `SdkError::service_error(meta, ())` with the code gives `QuotaExceeded`; with only the message it gives `Other`. Its comment says that the SDK reads a stream code only from the payload.
  - The existing `Refused` test for `"no access"` stays as it is.

- [ ] **Step 2:** Run `cargo test -p paigasus-helikon-providers-bedrock --lib error::`. Expected: the three `QuotaExceeded` tests fail with `Refused`.
- [ ] **Step 3:** Add a guarded arm before the `AccessDeniedException` arm: `message.contains("INVALID_PAYMENT_INSTRUMENT")` gives `QuotaExceeded { message: message.to_owned() }`. Add a row to the doc table.
- [ ] **Step 4:** Run the same command. Expected: all pass.
- [ ] **Step 5: Docs.**
  - README and book, at the end of the throttling paragraph: "`AccessDeniedException` with the text `INVALID_PAYMENT_INSTRUMENT` gives `QuotaExceeded`. Each other `AccessDeniedException` gives `Refused`. `RetryingModel` retries neither." Change "Neither error gives `QuotaExceeded`." only if it becomes unclear.
  - CHANGELOG under `## [Unreleased]`: `### Fixed` (the new mapping) and `### Upgrade notes` (code that matched `Refused` for this error must match `QuotaExceeded`; the text is not verified on the wire).
- [ ] **Step 6:** Run `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings`, then commit.

### Task 2: Gemini classification on the HTTP path

**Files:**
- Modify: `crates/paigasus-helikon-providers-gemini/src/error.rs`, `src/model.rs` (the `!status.is_success()` block)
- Test: `src/error.rs`, `tests/gemini_wire.rs`

**Interfaces:**
- Produces, in `error.rs`:

```rust
pub(crate) fn classify(
    status: Option<u16>,
    status_field: Option<&str>,
    message: &str,
    details: Option<&serde_json::Value>,
    retry_after_ms: Option<u64>,
) -> ModelError;

/// Map a non-2xx HTTP response body.
pub(crate) fn classify_http(status: u16, body: &[u8], retry_after_ms: Option<u64>) -> ModelError;

/// The `status`, `message` and `details` of a Google `error` object.
struct ErrorFields<'a> { status: Option<&'a str>, message: Cow<'a, str>, details: Option<&'a Value> }
fn error_fields(error: &Value) -> ErrorFields<'_>;
```

- `error_fields`: an empty `status` is `None`. If there is no string `message`, the message is the JSON text of `error`.
- `classify_http`: a body that is not JSON keeps the raw body (lossy UTF-8) as the message. A JSON body with no `error` key keeps an empty message, as today.
- `classify` with `status: None` gives `Other` with the text `gemini stream error {status_field}: {message}`.

- [ ] **Step 1: Write the failing tests.** Put the HAND-AUTHORED source (`google/api/error_reason.proto`, the `BILLING_DISABLED` comment) on the shared helper that builds `[{"@type":"type.googleapis.com/google.rpc.Help","links":[]},{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":REASON,"domain":DOMAIN,"metadata":{"consumer":"projects/123","service":"aiplatform.googleapis.com"}}]`.
  - `billing_disabled_maps_to_quota_exceeded`: status 403 and status 429 both give `QuotaExceeded` with the message.
  - `other_reason_or_domain_stays_refused`: reason `SERVICE_DISABLED`, and domain `example.com`, give `Refused` at 403.
  - `odd_details_are_ignored`: `null`, `{}`, `"x"`, `[1, null, "x"]` and the bare `ErrorInfo` object (not in an array) give `Refused` at 403.
  - `quota_failure_429_stays_rate_limited`: details `[{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[]}]`.
  - `http_body_that_is_not_json_keeps_the_raw_text`: `classify_http(403, b"<html>no</html>", None)` is `Refused` with that text.
  - `http_body_without_an_error_key_maps_by_status`: `{}` at 503 is `Unavailable`, at 403 is `Refused` with an empty reason.
  - In `gemini_wire.rs`, `http_403_billing_disabled_maps_to_quota_exceeded`: the full body over wiremock gives `QuotaExceeded` as the first and only item.
- [ ] **Step 2:** Run `cargo test -p paigasus-helikon-providers-gemini`. Expected: it does not compile (new signatures).
- [ ] **Step 3:** Implement. The billing check runs before the status match. `model.rs` calls only `classify_http`. Adapt the existing `classify` tests to the new signature without a change to what they assert.
- [ ] **Step 4:** Run the same command. Expected: all pass. Remove the billing check for a moment and confirm that the billing tests fail, then restore it.
- [ ] **Step 5:** `cargo fmt --all`, clippy for the crate as in Task 1, then commit.

### Task 3: Gemini in-stream errors

**Files:**
- Modify: `crates/paigasus-helikon-providers-gemini/src/{error.rs,sse.rs,stream.rs,model.rs}`
- Test: `src/error.rs`, `tests/gemini_streaming.rs`
- Modify: `crates/paigasus-helikon-providers-gemini/{README.md,CHANGELOG.md}`, `docs/book/src/concepts/model-providers.md` (the Gemini quota paragraph)

**Interfaces:**
- Consumes: `classify`, `classify_http`, `error_fields` from Task 2.
- Produces: `pub(crate) fn classify_in_stream(error: &serde_json::Value) -> ModelError` in `error.rs`; `GeminiChunk.error: Option<serde_json::Value>` with `#[serde(default)]`.

Status for `classify_in_stream`: `error.code` if it is an integer from 400 to 599. Otherwise from `error.status`: `INVALID_ARGUMENT` 400, `UNAUTHENTICATED` 401, `PERMISSION_DENIED` 403, `RESOURCE_EXHAUSTED` 429, `INTERNAL` 500, `UNAVAILABLE` 503, `DEADLINE_EXCEEDED` 504. Otherwise `None`. `retry_after_ms` is `None`.

- [ ] **Step 1: Write the failing unit tests** in `error.rs`.
  - `in_stream_status_comes_from_code_then_status`, a table: `{"code":503}` → `Unavailable`; `{"code":"503","status":"UNAVAILABLE"}` → `Unavailable`; `{"code":200,"status":"RESOURCE_EXHAUSTED"}` → `RateLimited { None }`; each of the seven statuses with no `code` → its HTTP variant; `{"status":"ABORTED","message":"m"}` → `Other` whose text contains `ABORTED` and `m`.
  - `in_stream_error_without_fields_is_other`: `{}` and `"boom"` → `Other`; the text for `"boom"` contains `boom`.
  - `http_and_stream_paths_agree`: for the bodies 400 context overflow, 401, 403, 403 billing, 429, 500, 503 and 404, `classify_http(code, body, None)` and `classify_in_stream(&body["error"])` have the same `std::mem::discriminant`.
- [ ] **Step 2: Write the failing wire tests** in `gemini_streaming.rs`, with `run(...)`. Source comment for the 503 event: the Discourse report `https://meta.discourse.org/t/413854`, which does not name the endpoint. The billing event is a synthetic combination of two shapes; say so.
  - `in_stream_error_after_a_finish_reason_gives_no_finish`: a chunk with text `a` and `finishReason: "STOP"`, then `data: {"error":{"code":503,"message":"This model is currently experiencing high demand.","status":"UNAVAILABLE"}}`. Assert `evs.len() == 2`: `TokenDelta "a"`, then `Err(Unavailable)`.
  - `in_stream_429_is_the_first_item`: `evs.len() == 1` and `Err(RateLimited { retry_after_ms: None })`.
  - `in_stream_billing_disabled_maps_to_quota_exceeded`: one item, `QuotaExceeded`.
  - `in_stream_error_ignores_other_fields_of_the_chunk`: an error chunk that also has a valid candidate text gives only the `Err`.
  - `in_stream_error_survives_a_bad_sibling_field`: `{"candidates":null,"error":{...503...}}` gives one `Err(Unavailable)`.
  - `null_error_is_no_error`: `{"error":null,"candidates":[...text a, STOP...]}` gives the text and `Finish`.
- [ ] **Step 3:** Run `cargo test -p paigasus-helikon-providers-gemini`. Expected: compile failure, or failures because the error is dropped.
- [ ] **Step 4: Implement.**
  - `consume` checks `error` before `prompt_feedback` and returns one `Err`.
  - In `model.rs`, when `GeminiChunk` does not parse, parse the event as `Value`. If it has a non-null `error`, yield `classify_in_stream` and return. Otherwise keep the current `warn` and `continue`.
  - At both normal ends (`None` and `[DONE]`), if `translator.finish()` is empty, log `tracing::warn!(target: "paigasus::gemini::sse", "stream ended without a finishReason")`. No response content in the log.
- [ ] **Step 5:** Run the same command. Expected: all pass. Then run `cargo test -p provider-stream-conformance` (check the package name in `tests/provider-stream-conformance/Cargo.toml`). Expected: all pass with no edit to that suite.
- [ ] **Step 6: Docs.**
  - README "Quota errors" (rename to "Error mapping") and the book paragraph: 429 stays `RateLimited`; an error with the reason `BILLING_DISABLED` gives `QuotaExceeded`, on the HTTP path and in the stream; an `error` object in an HTTP 200 stream gives the same variant as the same error on the HTTP path, and no `Finish` follows.
  - CHANGELOG under `## [Unreleased]`, `### Fixed` (billing mapping; in-stream errors are no longer dropped) and `### Upgrade notes`: match `QuotaExceeded` in place of `Refused`; a stream that ended with partial text and no error can now give an `Err`; an error after a `finishReason` now fails the run; an in-stream 429 or 5xx as the first item is now retried by `RetryingModel`; the billing shapes are not verified on the wire.
- [ ] **Step 7:** `cargo fmt --all`, clippy for the crate, then commit.

### Task 4: Full verification (coordinator, no new code)

- [ ] Run the gates from CLAUDE.md: `fmt --check`, `clippy` (workspace), `test` (workspace, all features), `doc` with `-D warnings`, doc coverage, `npx markdownlint-cli2` with explicit paths, `mdbook build docs/book`. Expected: exit code 0 for each.
- [ ] Check that `git diff origin/main --stat` lists only the files in this plan, the spec and the plan.
