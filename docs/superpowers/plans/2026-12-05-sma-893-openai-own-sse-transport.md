# SMA-893 own SSE transport for providers-openai: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The OpenAI provider reads its SSE streams itself, so no log line
and no error text holds a raw SSE payload, and the hidden async-openai retry
goes away.

**Architecture:** A new transport module sends the request with `reqwest` and
splits the body into SSE `data:` strings with `eventsource-stream`. A new pure
parse helper turns one `data:` string into a typed async-openai event, or
into a payload-free `ParseFailure`. The Chat and Responses `invoke` loops use
both. async-openai stays for the request and event types and for
`OpenAIConfig`.

**Tech Stack:** Rust, reqwest 0.13, eventsource-stream 0.2, serde_path_to_error
0.1, async-openai 0.43 (types and config only), wiremock, tracing.

**Spec:** `docs/superpowers/specs/2026-12-05-sma-893-openai-stream-parse-error-log-design.md`

## Global Constraints

- Crate: `crates/paigasus-helikon-providers-openai` only, plus docs and the
  facade CHANGELOG. No change in `paigasus-helikon-core`.
- No `byot` feature. No new async-openai feature.
- Dependencies: `eventsource-stream = { workspace = true }`;
  `serde_path_to_error` added to `[workspace.dependencies]` as
  `serde_path_to_error = "0.1"` (0.1.20 is already in `Cargo.lock`); reqwest
  gets `features = ["json", "stream"]` in the crate. No TLS feature change.
- No version hand-bump. The PR title has `!`.
- Error text prefix for a parse failure, exact: `malformed openai stream event:`.
- `SafeType` rule, exact: a Responses `type` is shown only if it matches
  `^[a-z0-9_.]{1,64}$`; otherwise it is `invalid`.
- A path segment that is a map key is shown only if it matches
  `^[a-z_][a-z0-9_]{0,63}$`; otherwise it is `{}`. (serde_path_to_error
  reports struct fields as map keys too, so this rule keeps field names and
  hides other keys. The spec records the same rule under "Path rendering".)
- Log targets stay `paigasus::openai::chat` and `paigasus::openai::responses`.
  A parse failure is logged at `debug` level only, with the `ParseFailure`
  fields only.
- Request parity: method `POST`, URL `config.url(path)`, query
  `config.query()`, headers `config.headers()`, JSON body. Same as
  async-openai `build_request_parts`.
- No retry in the crate (ADR-10).
- Every new log test: current-thread `#[tokio::test]`, `test_tracing::start()`
  first, a canary check, a sentinel check over all captured targets and over
  each `Err` text.
- Subagents: work in the foreground; never background a cargo run; never run
  a git command that moves HEAD or a branch; use the Edit tool, not `sed -i`;
  stage explicit paths only; run `cargo fmt --all` before each commit.
- Commit format: `<type>(providers-openai): SMA-893 <lowercase message>`, body
  ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. The
  commit that switches a backend uses `fix(providers-openai)!:`.

## Review Focus

1. A text delta that holds a multi-byte character split by the server over two
   events: the turn must still work when each event is valid JSON (pinned by
   Task 3 case "valid unicode escape pair parses").
2. A `base_url` with a path (for example `http://host/v1`): the URL must be
   `api_base + path`, as async-openai builds it (pinned in Task 2, wire test
   with a base URL that has a path).
3. A 200 response with a non-SSE body (one JSON object): the stream must end
   with no item and no panic, as today (pinned in Task 2).
4. A body that ends with an unterminated event: no item for it (pinned in
   Task 2).
5. Cancellation while `post_sse` waits for headers: the stream ends with no
   item, as today (existing `tests/cancellation.rs` must stay green; Task 3
   and Task 4 run it).

---

### Task 1: parse helper `ParseFailure` / `parse_event`

**Files:**
- Create: `crates/paigasus-helikon-providers-openai/src/backend/event.rs`
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/mod.rs` (add `pub(crate) mod event;`)
- Modify: root `Cargo.toml` `[workspace.dependencies]` (add `serde_path_to_error = "0.1"`, alphabetical)
- Modify: `crates/paigasus-helikon-providers-openai/Cargo.toml` (add `serde_path_to_error = { workspace = true }`)

**Interfaces:**
- Produces:
  ```rust
  pub(crate) struct SafeType(String);            // Display = the string
  pub(crate) enum ParseFailure {
      NotJson { len: usize },
      UnknownType { event_type: SafeType, len: usize },
      BadShape { event_type: Option<SafeType>, path: String, len: usize },
  }
  impl ParseFailure {
      pub(crate) fn kind(&self) -> &'static str;   // "not_json" | "unknown_type" | "bad_shape"
      pub(crate) fn to_model_error(&self) -> ModelError; // ModelError::Other(anyhow!("{self}"))
  }
  impl std::fmt::Display for ParseFailure;
  pub(crate) fn parse_event<T: serde::de::DeserializeOwned>(data: &str) -> Result<T, ParseFailure>;
  ```
- Doc comments: `ParseFailure` says it never holds a payload value, and that
  SMA-896 matches `UnknownType` to skip an unknown Responses event.

`Display` texts (exact):
- `NotJson`: `malformed openai stream event: not JSON ({len} bytes)`
- `UnknownType`: ``malformed openai stream event: unknown type `{t}` ({len} bytes)``
- `BadShape`: ``malformed openai stream event: bad shape at `{path}` (type `{t}`, {len} bytes)``,
  with `{t}` = `none` when `event_type` is `None`, and `{path}` = `.` when the
  path is empty.

Algorithm (not determined by the signature):
1. `serde_json::from_str::<Value>(data)`; on error → `NotJson { len: data.len() }`.
2. `event_type` = `value.get("type").and_then(Value::as_str).map(SafeType::new)`.
3. `serde_path_to_error::deserialize::<_, T>(&value)` (by reference). On `Ok` return it.
4. On error: if `event_type` is `Some`, probe
   `serde_json::from_value::<T>(json!({"type": <raw type string>}))`. If the
   probe error's `to_string()` starts with `unknown variant` → `UnknownType`.
   Otherwise → `BadShape` with the rendered path. Never keep the inner serde
   message.
5. Path render: `Seq { index }` → `[index]`; `Map { key }` → `.key` if the key
   matches the field-name rule, else `.{}`; `Enum { variant }` → `.variant`
   (same rule); `Unknown` → `.?`. Strip a leading `.`.

- [ ] **Step 1: Write the failing unit tests in `event.rs` `mod tests`**

Use `CreateChatCompletionStreamResponse` and `ResponseStreamEvent` as `T`.
Each input carries a sentinel `SMA893_SENTINEL_<n>`; each test asserts
`!failure.to_string().contains("SMA893_SENTINEL")` and
`!format!("{failure:?}").contains("SMA893_SENTINEL")` besides its own checks.
- `not_json_is_not_json`: `"SMA893_SENTINEL_1 not json"` → `NotJson { len: 25 }`, kind `not_json`.
- `lone_surrogate_is_not_json`: `{"x":"SMA893_SENTINEL_2 \ud83d"}` (a JSON string with a lone escape) → `NotJson`.
- `chat_wrong_type_has_path`: a Chat chunk with `"created":"SMA893_SENTINEL_3"` → `BadShape`, `path == "created"`, `event_type == None`, text starts with `malformed openai stream event:`.
- `chat_nested_path`: a Chat chunk whose `choices[0].delta.content` is `7` → path `choices[0].delta.content`.
- `responses_unknown_type`: `{"type":"response.sma893_unknown","x":"SMA893_SENTINEL_4"}` → `UnknownType`, text contains `response.sma893_unknown`, text does not contain `response.created` (no variant list).
- `responses_bad_shape_known_type`: a `response.output_text.delta` with `"delta":7` and `"item_id":"SMA893_SENTINEL_5"` → `BadShape`, path `delta`, type `response.output_text.delta`.
- `unsafe_type_is_invalid`: `{"type":"Bad Type\nSMA893_SENTINEL_6"}` → `UnknownType` with type text `invalid`.
- `map_key_that_is_not_a_field_name_is_hidden`: a direct unit test of the path renderer with a `Map { key: "SMA893 SENTINEL" }` segment → `{}`. (Build the path through a small `HashMap<String, u32>` target type and an input `{"SMA893 SENTINEL_7": "x"}`.)
- `valid_unicode_escape_pair_parses`: a Chat chunk whose content is `"😀"` → `Ok`, content `"😀"`.
- `valid_events_parse`: one valid Chat chunk and one valid `response.output_text.delta` (copy from existing fixtures) → `Ok`.

- [ ] **Step 2: Run, expect a compile failure (module missing)**

Run: `cargo test -p paigasus-helikon-providers-openai --lib backend::event`
Expected: FAIL (unresolved items).

- [ ] **Step 3: Implement `event.rs` and the dependency lines**

- [ ] **Step 4: Run, expect PASS**

Run: `cargo test -p paigasus-helikon-providers-openai --lib backend::event`
Expected: all tests in `backend::event::tests` pass.

- [ ] **Step 5: Commit** `feat(providers-openai): SMA-893 add a payload-free sse event parser`
  (paths: root `Cargo.toml`, `Cargo.lock`, the crate `Cargo.toml`, `src/backend/mod.rs`, `src/backend/event.rs`).

### Task 2: transport `post_sse`, and `http` + `config` on the model

**Files:**
- Create: `crates/paigasus-helikon-providers-openai/src/backend/transport.rs`
- Modify: `src/backend/mod.rs` (add `pub(crate) mod transport;`)
- Modify: `src/model.rs` (add fields `pub(crate) http: reqwest::Client`, `pub(crate) config: OpenAIConfig`; keep `client` for now, Task 4 removes it)
- Modify: `src/builder.rs` (fill both new fields: the user's `http_client` or `reqwest::Client::new()`, and the built `OpenAIConfig`)
- Modify: crate `Cargo.toml` (`eventsource-stream = { workspace = true }`; reqwest `features = ["json", "stream"]`)

**Interfaces:**
- Produces:
  ```rust
  pub(crate) type SseStream = BoxStream<'static, Result<String, ModelError>>;
  pub(crate) async fn post_sse<B: serde::Serialize>(
      http: reqwest::Client,
      config: OpenAIConfig,
      path: &'static str,
      body: &B,
  ) -> Result<SseStream, ModelError>;
  pub(crate) fn map_error_status(status: reqwest::StatusCode, body: &[u8]) -> ModelError;
  ```
- Consumes: `crate::error::map_openai_error`.

Behaviour (from the spec, "Transport module"):
- Request: `http.post(config.url(path)).query(&config.query()).headers(config.headers()).json(body).send()`. A send error → `ModelError::Transport(e.to_string())`.
- Not 2xx: read bytes (a read error → `Transport`), then `map_error_status`:
  5xx → `ApiErrorResponse { status_code, api_error: ApiError { message: lossy body, r#type: None, param: None, code: None, misalignment: None } }` through `map_openai_error`;
  other → parse `async_openai::error::WrappedError` → `ApiError` through `map_openai_error`; parse failure → `ModelError::Other(anyhow!("malformed openai error response (status {status}, {len} bytes)"))`. No log line holds the body.
- 2xx body: `response.bytes_stream().eventsource()` (`eventsource_stream::Eventsource`). `data == "[DONE]"` ends the stream; `event == "keepalive"` is skipped; else yield `Ok(data)`. An eventsource error → yield `Err(ModelError::Transport(e.to_string()))`, then end.
- No spawned task; the consumer pulls the body.

- [ ] **Step 1: Write the failing tests in `transport.rs` `mod tests` (wiremock)**

Each test builds `reqwest::Client::new()` and an `OpenAIConfig` with
`api_base = server.uri()`, key `sk-test`.
- `sends_the_same_request_as_async_openai`: mock matches `POST /chat/completions`, `header("authorization","Bearer sk-test")`, `header("openai-organization","org-1")`, `header("openai-project","proj-1")`, `header("content-type","application/json")`, `body_json(json!({"a":1}))`, `.expect(1)`; body `data: {"x":1}\n\n`. Expect items `[Ok("{\"x\":1}")]`.
- `base_url_with_a_path_is_kept`: `api_base = format!("{}/v1", server.uri())`, mock path `/v1/responses` → 1 item.
- `done_ends_the_stream_and_keepalive_is_skipped`: body `event: keepalive\ndata: {}\n\ndata: {"a":1}\n\ndata: [DONE]\n\ndata: {"b":2}\n\n` → items `[Ok("{\"a\":1}")]`.
- `unterminated_last_event_gives_no_item`: body `data: {"a":1}\n\ndata: {"b":` → items `[Ok("{\"a\":1}")]`.
- `non_sse_200_body_gives_no_item`: body `{"id":"x"}` with content type `application/json` → items `[]`.
- `status_mapping`: table test of `map_error_status`: 401 + JSON error → `Refused`; 429 + JSON error → `RateLimited`; 503 + any body → `Unavailable`; 400 + body `<html>SMA893_SENTINEL_t</html>` → `Other` whose text does not contain the sentinel and contains `malformed openai error response (status 400`.
- `error_status_is_one_request`: mock 429 with a rate-limit JSON body, `.expect(1)`; `post_sse` returns `Err(RateLimited)`. (Wiremock verifies the count on drop.)

- [ ] **Step 2: Run, expect FAIL** — `cargo test -p paigasus-helikon-providers-openai --lib backend::transport` (unresolved items).
- [ ] **Step 3: Implement `transport.rs`, the model fields and the builder change.**
- [ ] **Step 4: Run, expect PASS** — same command; then `cargo build -p paigasus-helikon-providers-openai` (lib only, no dev-deps) to prove the reqwest features are declared by the crate itself.
- [ ] **Step 5: Commit** `feat(providers-openai): SMA-893 add an own sse transport`.

### Task 3: Chat backend on the own transport, no hidden retry

**Files:**
- Create: `crates/paigasus-helikon-providers-openai/src/backend/test_support.rs` (`#[cfg(test)]`, shared by Task 3 and Task 4)
- Modify: `src/backend/mod.rs` (`#[cfg(test)] mod test_support;`)
- Modify: `src/backend/chat.rs` (`invoke` and its doc; tests in `mod tests`)
- Modify: `tests/chat_wire.rs` (no-retry test)

**Interfaces:**
- Consumes: `post_sse`, `parse_event`, `ParseFailure` (Tasks 1-2).
- Produces (test support):
  ```rust
  pub(crate) async fn run_sse(model: OpenAiModel, server: &MockServer, path: &str, body: &str) -> Vec<Result<ModelEvent, ModelError>>;
  pub(crate) async fn assert_canary();          // spawn a task that logs warn on target "sma893_canary", await it, assert captured() has it
  pub(crate) fn assert_no_sentinel(items: &[Result<ModelEvent, ModelError>], sentinel: &str); // checks captured() over all targets and every Err Display text
  ```
  A doc comment on `run_sse` says why the tests use the current-thread runtime
  (thread-local capture; on the old code async-openai parsed in a spawned task).

- [ ] **Step 1: Write the failing tests (red first, on the old `invoke`)**

In `chat.rs` `mod tests`, each test: `test_tracing::start(); assert_canary().await;`, run, `assert_no_sentinel`, plus:
- `bad_chunk_gives_err_without_payload`: text chunk, then a chunk with `"created":"SMA893_SENTINEL_c1"` → `[Ok(TokenDelta), Err(Other)]`, the `Err` text starts with `malformed openai stream event:` and contains `created`.
- `error_object_chunk_gives_err_without_payload`: text chunk, then `{"error":{"message":"SMA893_SENTINEL_c2"}}` → last item `Err`, prefix as above.
- `bad_chunk_after_finish_reason_still_fails`: text, `finish_reason` chunk, usage chunk, then the c1-style chunk (sentinel `c3`) → last item `Err`, no `Finish`.
- `lone_surrogate_chunk_is_not_json_without_payload`: text, then a chunk with content `"SMA893_SENTINEL_c4 \ud83d"` → `Err`, text contains `not JSON`.
- `non_json_chunk_without_payload`: `data: SMA893_SENTINEL_c5 not json` → `Err`, text contains `not JSON`.
In `tests/chat_wire.rs`:
- `rate_limit_is_not_retried`: 429 + rate-limit JSON body, mock `.expect(1)`; drive the stream to its end; the `MockServer` verifies on drop.

- [ ] **Step 2: Run, expect FAIL** — `cargo test -p paigasus-helikon-providers-openai --lib backend::chat::tests` and `cargo test -p paigasus-helikon-providers-openai --test chat_wire rate_limit_is_not_retried`. Record in the commit body: the async-openai ERROR line with the sentinel was captured, and the 429 mock saw more than 1 request.
- [ ] **Step 3: Switch `chat::invoke` to `post_sse(model.http.clone(), model.config.clone(), "/chat/completions", &body)` and `parse_event::<CreateChatCompletionStreamResponse>`.** On `Err(f)`: `tracing::debug!(target: "paigasus::openai::chat", kind = f.kind(), %f, "unparseable stream event")`, then `yield Err(f.to_model_error()); return;`. Keep the cancel arms and the `None` arm.
- [ ] **Step 4: Run, expect PASS** — the two commands above, then `cargo test -p paigasus-helikon-providers-openai --all-features` (all existing tests, including `tests/cancellation.rs` and `tests/chat_streaming.rs`).
- [ ] **Step 5: Commit** `fix(providers-openai)!: SMA-893 read the chat stream without async-openai` with a `BREAKING CHANGE:` footer: no hidden retry of 429/5xx/connect errors; wrap the model in `RetryingModel`.

### Task 4: Responses backend on the own transport

**Files:**
- Modify: `src/backend/responses.rs` (module doc, `invoke`, `build_request`, `openai_error_source`, tests)
- Modify: `src/model.rs`, `src/builder.rs` (remove the `client` field and its construction)
- Modify: `tests/responses_wire.rs` (`stream: true` check)

**Interfaces:**
- Consumes: `post_sse`, `parse_event`, `ParseFailure`, test support (Tasks 1-3); `ResponsesTranslator::gate_stream_error(e, source: &'static str)` (exists).

- [ ] **Step 1: Write the failing tests (red first)**

In `responses.rs` `mod tests`, with canary and sentinel checks:
- `unknown_type_before_terminal_gives_err_without_payload`: `response.created`, then `{"type":"response.sma893_unknown","x":"SMA893_SENTINEL_r6"}` → last `Err`, text contains `unknown type` and `response.sma893_unknown`, not `response.in_progress`.
- `bad_delta_before_terminal_gives_err_without_payload`: a `response.output_text.delta` with `"delta":7`, `"item_id":"SMA893_SENTINEL_r7"` → `Err`, text contains `bad shape at `delta``.
- `bad_delta_after_terminal_is_dropped`: a text turn through `response.completed`, then the r7-style delta (sentinel `r8`) → last item `Ok(Finish)`, no `Err`.
- `unknown_type_after_terminal_is_dropped`: same with the r6-style event (sentinel `r9`).
- `lone_surrogate_after_terminal_is_dropped`: same with a delta whose text is `"SMA893_SENTINEL_r10 \ud83d"`.
- `build_request_sets_stream_true`: `build_request(..)` output has `stream == Some(true)`.
Copy valid events from `tests/fixtures/responses_*.txt`.
In `tests/responses_wire.rs`: `request_sets_stream_true` with `body_partial_json(json!({"stream": true}))` and `.expect(1)`.

- [ ] **Step 2: Run, expect FAIL** — `cargo test -p paigasus-helikon-providers-openai --lib backend::responses::tests` (the sentinel tests fail; `build_request_sets_stream_true` fails). The wire test passes on the old code (async-openai sets the flag); make it red by doing Step 3's transport switch first without the `build_request` change, run it, see it fail, then add the change. Note this in the commit body.
- [ ] **Step 3: Implement**
  - `build_request`: `stream: Some(true)`. Update the module doc.
  - `invoke`: `post_sse(.., "/responses", &body)`; `Some(Ok(data))` → `parse_event::<ResponseStreamEvent>`; `Err(f)` → debug log on `paigasus::openai::responses` with `kind` and `%f`, then `translator.gate_stream_error(f.to_model_error(), f.kind())` (yield and return on `Some`, `continue` on `None`). `Some(Err(e))` → `gate_stream_error(e, "transport")`. Update the `invoke` doc.
  - Remove `openai_error_source` if unused. Remove `OpenAiModel::client` and its builder code; remove unused imports.
- [ ] **Step 4: Run, expect PASS** — `cargo test -p paigasus-helikon-providers-openai --all-features`, then `cargo test -p paigasus-helikon-provider-stream-conformance --all-features` and `cargo test -p paigasus-helikon --all-features --test openai_litellm_message_parity`.
- [ ] **Step 5: Commit** `fix(providers-openai)!: SMA-893 read the responses stream without async-openai`.

### Task 5: docs, CHANGELOGs, gates

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/README.md` (new section "Errors, retries and logging", before "## Links")
- Modify: `docs/book/src/concepts/model-providers.md` (OpenAI section: one sentence)
- Modify: `crates/paigasus-helikon-providers-openai/CHANGELOG.md` (`## [Unreleased]`: `### Changed` with the breaking change and an upgrade note; `### Fixed` with the payload-free parse errors)
- Modify: `crates/paigasus-helikon/CHANGELOG.md` (`## [Unreleased]`: an upgrade note for the `openai` feature)

Text rules: Simplified Technical English. README section content: the crate
sends each request once and does not retry; wrap the model in `RetryingModel`
from `paigasus-helikon-runtime-tokio` to retry (ADR-10); no log line or error
text of the crate holds a raw response payload; an unparseable stream event
gives `ModelError::Other` with the text prefix `malformed openai stream event:`.
Upgrade note: "In 0.5.x and before, async-openai retried 429, 5xx and
connect errors up to 3 times inside the client. Now the first failure reaches
you. Wrap the model in `RetryingModel` to keep retries." The facade note says
the same for the `openai` feature, without a facade version number.

- [ ] **Step 1: Write the docs and CHANGELOG entries.**
- [ ] **Step 2: Run the gates** (all must pass):
  `cargo fmt --all -- --check`;
  `cargo clippy --workspace --all-features --all-targets -- -D warnings`;
  `cargo test -p paigasus-helikon-providers-openai --all-features`;
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`;
  `mdbook build docs/book` (if `mdbook` is installed; else note it);
  `npx markdownlint-cli2 crates/paigasus-helikon-providers-openai/README.md crates/paigasus-helikon-providers-openai/CHANGELOG.md crates/paigasus-helikon/CHANGELOG.md docs/book/src/concepts/model-providers.md` (confirm "Linting: N files" with N > 0);
  `bash scripts/check-breaking-cascade.sh` (expect a pass: no version changed in the PR).
- [ ] **Step 3: Commit** `docs(providers-openai): SMA-893 document the retry and logging change`.
