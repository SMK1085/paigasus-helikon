# SMA-1170 Base URL Redaction Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** No text that the Anthropic, Gemini, OpenAI or LiteLLM provider makes (build error, `Debug`, `Transport` error) contains any part of a caller-supplied base URL.

**Architecture:** Each crate gets the same three rules with its own private code: a fixed-text `InvalidBaseUrl` reason, `<redacted>` in `Debug`, and one `transport_error` helper that strips the URL from a `reqwest::Error` and adds a fixed category text. No shared crate, no public API change.

**Tech Stack:** Rust, `reqwest` 0.13, `url`, `thiserror`, `tokio` tests.

**Spec:** `docs/superpowers/specs/2027-01-01-sma-1170-base-url-redaction-design.md` — read it before a task; it holds the reasons and the current behaviour.

## Global Constraints

- No part of a caller-supplied URL in any output. No partial redactor (no "userinfo only", no "host only").
- The variant type stays `InvalidBaseUrl(String)`. No new public item, no new dependency, no version edit in any `Cargo.toml`.
- Each crate keeps its `#[error]` prefix: `invalid base URL:` (Anthropic, OpenAI), `base_url is not a valid URL:` (Gemini). LiteLLM's `InvalidBaseUrl` and builder `Debug` do not change.
- No change to which base URLs `build()` accepts.
- Do not edit any `sse_body.rs`. The four copies must stay byte-identical.
- The redaction text is exactly `<redacted>`.
- The helper in every crate has this signature and these category texts, word for word:

  ```rust
  /// Make a `Transport` error from a reqwest error. The text holds no URL.
  pub(crate) fn transport_error(e: reqwest::Error) -> ModelError
  ```

  Text: `e.without_url()` with `Display`, then, when a category applies, `": "` and the category. Read the category before `without_url()` consumes `e`.

  | Check, in this order | Category |
  | -- | -- |
  | `is_builder()` | `the request could not be built; if base_url is set, check that it starts with http:// or https://` |
  | `is_timeout()` | `timeout` |
  | `is_connect()` | `connection error` |
  | none | nothing appended |

- Test URLs carry the marker `SECRET` in userinfo, path and query, and the host `secret-host.example`. Assertions compare lowercase: `!out.to_lowercase().contains("secret")`.
- Commit format: `fix(providers-<name>): SMA-1170 <lowercase message>`, ending with the line `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`.
- Write each test first and watch it fail before the code change (except where a step says the test passes already).

## Review Focus

1. A base URL with no scheme (`localhost:4000`) builds and fails on the first request: the error must name the cause through the category text. Pinned by the builder-error case in each crate's send-error test.
2. A refused connection to an `http://` URL with a token in the path: the text must hold no path. Pinned by the refused-connection case in each crate.
3. OpenAI base URL from `OPENAI_BASE_URL`, with `base_url()` never called: model `Debug` must redact it. Pinned in Task 3.
4. A base URL equal to the default with a trailing slash or other difference: it is not a byte-for-byte match, so it prints `<redacted>`. Pinned in Tasks 1 and 3 with `<default>/`.
5. The "cut after a complete turn" rule reads the kind of a body error: it must keep working after the `map_err`. Pinned by the existing cut-body tests, which each task runs.

---

### Task 1: Anthropic

**Files:**

- Modify: `crates/paigasus-helikon-providers-anthropic/src/builder.rs`, `src/model.rs`, `src/error.rs`, `src/lib.rs` (crate doc), `README.md`, `CHANGELOG.md`

**Interfaces:**

- Produces: `crate::error::transport_error(e: reqwest::Error) -> ModelError` (crate-private).

- [ ] **Step 1: Failing tests in `src/builder.rs` `mod tests`**

  Use `crate::test_support::install_crypto_provider()` and `.api_key("sk-test")` as the neighbouring tests do. `VALID = "http://SECRET-user:SECRET-pw@secret-host.example:4000/SECRET-path?key=SECRET-q"`, `BAD` = the same with port `notaport`.

  - `invalid_base_url_error_has_no_part_of_the_url`: build with `BAD`; the error matches `BuildError::InvalidBaseUrl(_)`; `format!("{err} {err:?}")` lowercase has no `secret`; `err.to_string()` starts with `invalid base URL: `.
  - `debug_of_builder_redacts_the_base_url`: builder with `VALID`; `Debug` has no `secret` and contains `<redacted>`.
  - `debug_of_config_redacts_a_custom_base_url`: `build_config()` with `VALID`; same assertions. Then build an `AnthropicModel` (`.build()`) and assert the same on the model.
  - `debug_of_config_shows_the_default_base_url`: no `base_url`; `Debug` contains `https://api.anthropic.com` and no `<redacted>` for that field. A second builder with `base_url("https://api.anthropic.com/")` gives `<redacted>` and no `api.anthropic.com`.

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-anthropic --lib builder::tests` — the four new tests fail.

- [ ] **Step 3: Implement in `src/builder.rs`**

  - `InvalidBaseUrl`: carry `url::ParseError`'s `Display` text (`Url::parse(&base_url).map_err(|e| BuildError::InvalidBaseUrl(e.to_string()))`). Update the variant doc: the text is the parse failure and holds no part of the URL.
  - Builder `Debug`: keep the derive; change the field type to a private newtype `struct BaseUrl(String)` whose `Debug` writes `"<redacted>"` (as a quoted string, so the field shows `Some("<redacted>")`).
  - `Config` `Debug`: hand-written impl; every field prints as the derive did, except `base_url`, which prints the value only when it equals `DEFAULT_BASE_URL` and `<redacted>` otherwise.

- [ ] **Step 4: Run** the same command — all pass.

- [ ] **Step 5: Failing tests for the helper and the send error**

  In `src/error.rs` tests:

  - `transport_error_has_no_url_and_names_a_builder_error` (`#[tokio::test]`): make a `reqwest::Error` with `reqwest::Client::new().post("user:SECRET@secret-host.example:4000/v1").send().await.unwrap_err()`; the helper's text has no `secret` (lowercase), no `for url`, and contains `check that it starts with http:// or https://`.
  - `transport_error_names_a_connection_error`: bind `std::net::TcpListener` on `127.0.0.1:0`, take the port, drop the listener, POST to `http://127.0.0.1:<port>/SECRET-path`; the text has no `secret`, no `for url`, no `127.0.0.1`, and contains `connection error`.

  In `src/model.rs` tests (or where the crate tests `invoke`; follow `transport_error_has_no_base_url_password` in `crates/paigasus-helikon-providers-openai/src/builder.rs` as the template):

  - `transport_error_from_invoke_has_no_base_url`: build with `base_url("user:SECRET@secret-host.example:4000/v1")`, invoke once with a default `ModelRequest`, take the error from `invoke` or from the first stream item; it matches `ModelError::Transport(_)`; `format!("{err} {err:?}")` lowercase has no `secret`.

- [ ] **Step 6: Run** `cargo test -p paigasus-helikon-providers-anthropic --lib` — the new tests fail (the helper does not exist; compile error is the expected failure).

- [ ] **Step 7: Implement**

  - `transport_error` in `src/error.rs` per Global Constraints.
  - `src/model.rs` `post_once`: the send error uses `transport_error(e)`.
  - `src/model.rs`: where the SSE stream is created from the response, use `response.bytes_stream().map_err(reqwest::Error::without_url)` (defence in depth; add `futures_util::TryStreamExt` if needed). Leave the body error's text as it is.

- [ ] **Step 8: Run** `cargo test -p paigasus-helikon-providers-anthropic` — all pass, including the existing cut-body tests.

- [ ] **Step 9: Docs**

  - `CHANGELOG.md`, under `## [Unreleased]`, add `### Upgrade notes` with one bullet that states four points: `BuildError::InvalidBaseUrl` now carries the parse failure and no part of the rejected URL (before, it carried the URL as given); the `Debug` output of `AnthropicModelBuilder` shows a base URL as `<redacted>`; the `Debug` output of `AnthropicModel` shows a base URL other than the default as `<redacted>`; a `Transport` error from a failed request holds no URL and names the kind of failure. Style: the LiteLLM note in `crates/paigasus-helikon-providers-litellm/CHANGELOG.md`.
  - `README.md` line with "`Debug` writes `<redacted>` for the key" and the matching sentence in the `src/lib.rs` crate doc: add one sentence that `Debug` and errors also never show a base URL that the caller set.

- [ ] **Step 10: Gates and commit**

  Run: `cargo fmt --all -- --check && cargo clippy -p paigasus-helikon-providers-anthropic --all-features --all-targets -- -D warnings && npx markdownlint-cli2` — clean. Commit.

### Task 2: Gemini

**Files:**

- Modify: `crates/paigasus-helikon-providers-gemini/src/builder.rs`, `src/model.rs`, `src/error.rs`, `CHANGELOG.md`

**Interfaces:**

- Produces: `crate::error::transport_error(e: reqwest::Error) -> ModelError`.

Same shape as Task 1, with these differences:

- [ ] **Step 1: Failing tests in `src/builder.rs` tests** (use `GeminiModel::developer("gemini-2.5-flash").api_key("k")`, or the model id the neighbouring tests use)

  - `invalid_base_url_error_has_no_part_of_the_url`: as Task 1; the text starts with `base_url is not a valid URL: `.
  - `debug_of_builder_redacts_the_base_url`: `Debug` has no `secret`, contains `base_url: Some("<redacted>")`.
  - `debug_of_model_redacts_the_base_url`: built model; no `secret`, contains `<redacted>`.
  - `debug_of_model_without_base_url_shows_none`: contains `base_url: None`.

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-gemini --lib builder::tests` — the first three fail (the fourth may pass already).

- [ ] **Step 3: Implement in `src/builder.rs`**

  - `InvalidBaseUrl` carries the `url::ParseError` text; update the doc.
  - Builder `Debug` (hand-written already): `.field("base_url", &self.base_url.as_ref().map(|_| "<redacted>"))`.
  - `Config`: replace `derive(Debug)` with a hand-written impl that prints `base_url` the same way and all other fields as before.

- [ ] **Step 4: Run** — pass.

- [ ] **Step 5–8: Helper, send error, stream strip** — as Task 1 Steps 5–8, in `src/error.rs` and `src/model.rs`. The send error is the `Err(e) => { yield Err(ModelError::Transport(e.to_string())); return; }` arm. The invoke test builds a Developer model with `base_url("user:SECRET@secret-host.example:4000")`. Run `cargo test -p paigasus-helikon-providers-gemini` — all pass.

- [ ] **Step 9: `CHANGELOG.md`** — the four-point upgrade note, with `GeminiModelBuilder` and `GeminiModel`; the model shows any base URL as `<redacted>` (Gemini has no stored default). No README edit.

- [ ] **Step 10: Gates and commit** — as Task 1 with `-p paigasus-helikon-providers-gemini`.

### Task 3: OpenAI

**Files:**

- Modify: `crates/paigasus-helikon-providers-openai/src/builder.rs`, `src/model.rs`, `src/backend/transport.rs`, `README.md`, `CHANGELOG.md`

**Interfaces:**

- Changes: `transport_error(e: reqwest::Error, url: &str)` in `src/backend/transport.rs` becomes `transport_error(e: reqwest::Error) -> ModelError`.

- [ ] **Step 1: Change and add tests in `src/builder.rs` tests**

  - `debug_of_builder_and_model_has_no_base_url_password`: use `VALID` from Task 1; replace the two `contains("localhost:4000/v1")` assertions with: no `secret` (lowercase) and contains `<redacted>`.
  - `invalid_base_url_error_has_no_password`: add `BAD` to the list; replace `contains("<redacted>@")` on the error with: no `secret` (lowercase), and `err.to_string()` starts with `invalid base URL: `. Add `"secret-host.example"`-free assertion by using hosts with the marker in the new entry only.
  - `transport_error_has_no_base_url_password`: URL `user:SECRET@secret-host.example:4000/v1`; replace the last assertion with: no `secret` (lowercase) and contains `check that it starts with http:// or https://`.
  - New `debug_of_model_shows_the_default_base_url`: `.base_url(async_openai::config::OPENAI_API_BASE)`; model `Debug` contains `https://api.openai.com/v1`. A second model with that constant plus `/` shows `<redacted>` and no `api.openai.com`.
  - New `debug_of_model_redacts_a_base_url_from_the_config`: build through the crate-internal `OpenAiModel::new` (read its signature in `src/model.rs`) with `OpenAIConfig::new().with_api_base(VALID)`; `Debug` has no `secret`, contains `<redacted>`.
  - Delete `redact_userinfo_keeps_a_url_without_userinfo` and `redact_userinfo_reads_a_scheme_only_at_the_start`.
  - In `src/backend/transport.rs` tests: the two helper tests of Task 1 Step 5.

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-openai --lib` — the changed and new tests fail.

- [ ] **Step 3: Implement**

  - `BaseUrl`'s `Debug` writes `"<redacted>"` always; update its doc.
  - `InvalidBaseUrl` carries the `url::ParseError` text; update the variant doc (no more "holds `<redacted>` in place of a user name").
  - `OpenAiModel`'s `Debug`: `base` is `config.api_base()` when it equals `async_openai::config::OPENAI_API_BASE`, else `<redacted>`; pass it through `with_api_base` as today. Update the doc comment.
  - `transport_error` per Global Constraints; update its two call sites and doc.
  - Delete `redact_userinfo` and its imports.

- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-providers-openai` — all pass.

- [ ] **Step 5: Docs**

  - `CHANGELOG.md`: the four-point upgrade note with `OpenAiModelBuilder` and `OpenAiModel`, plus: "This replaces the base-URL note of 0.6.13, which removed only the user name and password."
  - `README.md` line 29 (the `chat(id)` with `base_url` bullet): add one sentence that `Debug` output and error text never show a base URL that the caller set.

- [ ] **Step 6: Gates and commit** — as Task 1 with `-p paigasus-helikon-providers-openai`.

### Task 4: LiteLLM

**Files:**

- Modify: `crates/paigasus-helikon-providers-litellm/src/builder.rs`, `src/model.rs`, `src/error.rs`, `CHANGELOG.md`

**Interfaces:**

- Produces: `crate::error::transport_error(e: reqwest::Error) -> ModelError`.

- [ ] **Step 1: Change and add tests**

  - `src/builder.rs` `debug_output_redacts_endpoint_userinfo_and_extra_body_values`: replace the "a valid endpoint must stay readable" assertion with: `Debug` contains `endpoint: "<redacted>"` and does not contain the endpoint's host or path. Put a `SECRET-path` segment in that test's base URL and assert no `secret` (lowercase).
  - Delete `redact_endpoint_fails_closed`.
  - `src/error.rs`: the two helper tests of Task 1 Step 5.
  - `src/model.rs` tests: `transport_error_from_invoke_has_no_base_url` against `http://127.0.0.1:<dropped port>/SECRET-path` (LiteLLM rejects a non-http scheme at build, so use the refused-connection case); `Transport`, no `secret`, no `127.0.0.1`, contains `connection error`. Set `.api_key("k")` so the test reads no `LITELLM_*` variable.

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-litellm --lib` — fail.

- [ ] **Step 3: Implement**

  - `Config`'s `Debug`: `.field("endpoint", &"<redacted>")`. Delete `redact_endpoint` and its doc.
  - `transport_error` in `src/error.rs`; use it for the send error in `src/model.rs`; add the `map_err(reqwest::Error::without_url)` strip where the SSE stream is created.

- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-providers-litellm` — all pass.

- [ ] **Step 5: `CHANGELOG.md`** — extend the existing `[Unreleased]` upgrade note (keep its text) with: the `Debug` output of `LiteLlmModel` now shows the endpoint as `<redacted>` (before, it showed the endpoint without the user name and password); a `Transport` error from a failed request holds no URL and names the kind of failure.

- [ ] **Step 6: Gates and commit** — as Task 1 with `-p paigasus-helikon-providers-litellm`.

### Task 5: Workspace gates

- [ ] **Step 1: Run**, all must be clean:

  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-features --all-targets -- -D warnings
  cargo test --workspace --all-features
  RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
  npx markdownlint-cli2
  bash scripts/check-book-sync.sh
  ```

  `cargo test --workspace` includes `tests/provider-stream-conformance` (`the_copies_are_the_same`), which proves no `sse_body.rs` changed.

- [ ] **Step 2:** `git grep -n "redact_userinfo\|redact_endpoint" crates/` prints nothing. Fix any leftover and commit.
