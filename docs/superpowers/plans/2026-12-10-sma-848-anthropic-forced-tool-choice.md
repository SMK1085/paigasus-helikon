# SMA-848 Anthropic forced tool_choice — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The Anthropic provider never sends a forced `tool_choice` where the API rejects it, and gives structured output through native `output_config.format` there.

**Architecture:** A per-handle `ForcedChoicePolicy` selects `OutputPath::ForcedTool` (today's body) or `OutputPath::Native`. `build_body` takes the path. `invoke` builds the first body and, when it carries a forced choice, the native body too; `send_with_fallback` sends the first and, on the exact rejection, records it and sends the native body once. The stream translator mode comes from the body that was sent.

**Tech Stack:** Rust (MSRV 1.94), `serde_json`, `reqwest`, `tokio`, `async-stream`, `tracing`; tests with `wiremock`, `insta`.

**Spec:** `docs/superpowers/specs/2026-12-10-sma-848-anthropic-forced-tool-choice-design.md` (approved). Section numbers below (§) refer to it.

## Global Constraints

- All work is in `crates/paigasus-helikon-providers-anthropic` plus docs. No other crate changes. No new dependency, no new dev-dependency.
- Do not bump any version by hand (§7.8). Commit type `fix(providers)` for code, `docs(book)` / `docs(providers)` for docs, `test(providers)` for test-only commits. Every commit ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- On `OutputPath::ForcedTool` the body is byte-identical to today. Existing snapshot files under `src/translate/snapshots/` must not change (§5).
- Rule A matches (lowercased `contains`): `claude-sonnet-5-5`, `claude-opus-5-5`, `claude-fable-5-2` (§7.3).
- Rule B classifier: status `400`, error type `invalid_request_error`, message contains `type "tool" and "any" are not supported` (§7.4).
- `manual_thinking` is `true` only for `ExtendedThinking::Enabled { .. }` (§7.2).
- Native format JSON: `{"type": "json_schema", "schema": <native_output_schema(schema)>}` under `output_config.format`; merged with `output_config.effort` in one object (§7.5).
- Native-path guard error texts (copied from Bedrock): `ToolChoice::Required requires at least one tool to be defined` and `ToolChoice::Tool references tool {name:?} which is not defined in the tool list`.
- Every `pub(crate)` item gets a `///` doc comment; no intra-doc link from a `pub` item to a private one.
- Simplified Technical English in docs and comments.
- Gates before each commit: `cargo fmt --all`, `cargo clippy -p paigasus-helikon-providers-anthropic --all-features --all-targets -- -D warnings`, `cargo test -p paigasus-helikon-providers-anthropic --all-features`. Work in the foreground; do not end a task until the commands have a final status.
- Git safety: never `checkout`, `switch`, `reset`, `stash` or `rebase`. Stage explicit paths only (never `git add -A`; `.env` is not ignored).

## Review Focus

1. A native answer that calls a user tool after a rule-B fallback must give a tool call, not the "both tools" error — the translator must use the sent body's `synthesizing_output` (Task 5).
2. A request with no `JsonSchema`/`JsonObject`/`Required`/`Tool` must produce a byte-equal body on both paths, also with cache strategy and `Adaptive` thinking (Task 3).
3. A native-body build error (for example `Required` with no tools) must not fail the first request on a handle that never falls back (Task 4).
4. A cancel after the first 400 and before or during the second send must end the stream with no event (Task 5).
5. Concurrent first requests on one handle: each may fall back, but only one `warn!` (Task 1 two-thread test, Task 4).

---

### Task 1: Policy and rule A

**Files:**

- Create: `src/policy.rs`
- Modify: `src/lib.rs` (add `mod policy;`)

**Interfaces:**

- Produces:
  - `pub(crate) enum OutputPath { ForcedTool, Native }` (`Debug, Clone, Copy, PartialEq, Eq`)
  - `pub(crate) enum NativeNotice { RequiredOmitted, ToolOmitted, JsonObjectAsText }` (same derives; used as array index)
  - `pub(crate) fn rejects_forced_tool_choice(model_id: &str) -> bool`
  - `pub(crate) struct ForcedChoicePolicy` with fields `rejects_static: bool, manual_thinking: bool, learned: AtomicBool, warned: [AtomicBool; 3]`
  - `ForcedChoicePolicy::new(model_id: &str, manual_thinking: bool) -> Self`
  - `#[cfg(test)] ForcedChoicePolicy::without_static_rule(manual_thinking: bool) -> Self`
  - `fn path(&self) -> OutputPath`, `fn record_rejection(&self) -> bool`, `fn first_notice(&self, n: NativeNotice) -> bool`, `fn notice_text(&self, n: NativeNotice) -> &'static str`, `fn note(&self, n: NativeNotice, model_id: &str)` (all `pub(crate)`)

- [ ] **Step 1: Write the failing tests** in `src/policy.rs` `#[cfg(test)] mod tests`:
  - `rejects_forced_tool_choice_matches_known_models`: `true` for `claude-sonnet-5-5`, `claude-opus-5-5`, `claude-fable-5-2`, `claude-sonnet-5-5-20261101`, `CLAUDE-OPUS-5-5`, `us.anthropic.claude-sonnet-5-5`, `anthropic/claude-opus-5-5`, `claude-fable-5-2@20261101`.
  - `rejects_forced_tool_choice_skips_other_models`: `false` for `claude-sonnet-5`, `claude-opus-5`, `claude-haiku-5-5`, `claude-fable-5`, `claude-fable-5-1`, `claude-sonnet-4-6`, `""`.
  - `path_for_each_input`: all 8 combinations of (rejects_static, manual_thinking, learned) — `Native` iff any is true.
  - `record_rejection_true_only_once` and `record_rejection_once_across_two_threads` (two `std::thread` with a `Barrier`, exactly one `true`).
  - `first_notice_once_per_kind`.
  - `notice_text_names_thinking_when_manual`: with `manual_thinking`, `RequiredOmitted`/`ToolOmitted` text contains `thinking`; without, it contains `rejects a forced tool choice`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-anthropic policy::` — expect compile failure.
- [ ] **Step 3: Implement `src/policy.rs`.** Model it on `crates/paigasus-helikon-providers-bedrock/src/policy.rs` without `family`. Notice texts (exact):
  - RequiredOmitted + thinking: `ToolChoice::Required is omitted: manual extended thinking is on, and the API rejects a forced tool choice with it`
  - ToolOmitted + thinking: `ToolChoice::Tool is omitted: manual extended thinking is on, and the API rejects a forced tool choice with it`
  - RequiredOmitted: `ToolChoice::Required is omitted: this model rejects a forced tool choice`
  - ToolOmitted: `ToolChoice::Tool is omitted: this model rejects a forced tool choice`
  - JsonObjectAsText: `ResponseFormat::JsonObject degrades to text: native output cannot express a free-form object`
  - `note` logs with `tracing::warn!(target: "paigasus::anthropic::translate", model_id = %model_id, "{text}")`.
- [ ] **Step 4: Run** the tests — PASS. Run the gates.
- [ ] **Step 5: Commit** `fix(providers): SMA-848 add the forced-choice policy and the static model rule` (paths: `src/policy.rs`, `src/lib.rs`).

### Task 2: Native output schema (copy)

**Files:**

- Create: `src/translate/native_schema.rs` (copy of `crates/paigasus-helikon-providers-bedrock/src/translate/native_schema.rs`, with its tests)
- Modify: `src/translate/mod.rs` (add `pub(crate) mod native_schema;`)

**Interfaces:**

- Produces: `pub(crate) fn native_output_schema(schema: &serde_json::Value) -> serde_json::Value`

- [ ] **Step 1: Copy the file** byte for byte. Change only docs and comments: "Bedrock" → "the direct Anthropic API", and add one module-doc line: `Copied from crates/paigasus-helikon-providers-bedrock/src/translate/native_schema.rs (SMA-848). Check a fix in one copy against the other.` Keep `REMOVED_KEYWORDS` unchanged, including `if`/`then`/`else` (§7.6).
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-anthropic native_schema::` — PASS (the copied tests). Fix only imports if a path differs.
- [ ] **Step 3: Gates, then commit** `fix(providers): SMA-848 copy the native output schema rewrite`. (`#[allow(dead_code)]` is not allowed; if clippy reports the function unused before Task 3, combine this commit with Task 3.)

### Task 3: `build_body` takes the output path

**Files:**

- Modify: `src/translate/mod.rs` (`PreparedRequest`, `build_body`, tests)
- Modify: `src/translate/response_format.rs` (module doc; native helpers)
- Modify: `src/model.rs`, `src/live_round_trip.rs` (pass `OutputPath::ForcedTool` at the existing call sites; Task 5 changes `model.rs` properly)

**Interfaces:**

- Consumes: `OutputPath`, `NativeNotice` (Task 1); `native_output_schema` (Task 2)
- Produces:
  - `pub(crate) fn build_body(cfg: &Config, req: &ModelRequest, path: OutputPath) -> Result<PreparedRequest, ModelError>`
  - `PreparedRequest { body: Value, synthesizing_output: bool, notices: Vec<NativeNotice> }`
  - `impl PreparedRequest { pub(crate) fn has_forced_tool_choice(&self) -> bool }` — `true` iff `body["tool_choice"]["type"]` is `"any"` or `"tool"`

- [ ] **Step 1: Write the failing tests** in `src/translate/mod.rs` tests. Use a `cfg_for(model: &str, thinking: ExtendedThinking)` helper next to `cfg()`. Native tests call `build_body(&cfg, &req, OutputPath::Native)`. A helper `assert_no_forced(&body)` asserts `body["tool_choice"]["type"]` is not `"any"`/`"tool"` and no tool in `body["tools"]` has name `__paigasus_structured_output__`.
  - `native_json_schema_sends_output_config_format`: `body["output_config"] == {"format": {"type":"json_schema","schema": native_output_schema(&schema)}}`, `synthesizing_output == false`, no `tools` key, `assert_no_forced`.
  - `native_json_schema_with_tool_history_has_no_anchor`: messages with `ToolCall`/`ToolResult` items, no tools → no `tools` key.
  - `native_json_object_degrades_to_text`: no `output_config`, notices `== [JsonObjectAsText]`.
  - `native_required_with_tools_is_omitted`: no `tool_choice`, notices `[RequiredOmitted]`.
  - `native_required_with_json_schema_and_no_tools_is_omitted`: OK, `[RequiredOmitted]`.
  - `native_required_without_tools_errors`: `Err(ModelError::Other)` with text `ToolChoice::Required requires at least one tool to be defined`.
  - `native_tool_choice_tool_known_is_omitted` (notices `[ToolOmitted]`) and `native_tool_choice_tool_unknown_errors` (text contains `which is not defined in the tool list`).
  - `native_auto_and_none_pass_through`: `tool_choice` `{"type":"auto"}` / `{"type":"none"}`, also with no tools.
  - `native_conflict_still_errors`: `JsonSchema` + `ToolChoice::Tool` → same `Err` as on `ForcedTool`.
  - `native_user_tools_plus_json_schema`: user tools present, no synthesized tool, `output_config.format` present.
  - `native_effort_merges_with_format`: cfg with `.effort(Effort::High)` → `output_config == {"format": {...}, "effort": "high"}`.
  - `native_and_forced_bodies_are_byte_equal_without_forcing_inputs`: for each of {plain text; user tools + `Auto`; `None`; `CacheStrategy::SystemAndTools` + tools; `ExtendedThinking::Adaptive` + history}, `serde_json::to_string` of both bodies is equal and both have empty notices.
  - `forced_path_is_unchanged_for_sonnet_5_and_haiku_5_5`: `JsonSchema` on `claude-sonnet-5` and `claude-haiku-5-5` (`ForcedTool`) has the synthesized tool and `tool_choice == {"type":"tool","name":"__paigasus_structured_output__"}`.
  - Native cache tests modelled on `structured_output_tool_takes_marker_and_typed_entry_unchanged`: `native_cache_marker_goes_to_last_user_tool`; `native_cache_no_tools_has_no_tools_marker`; `native_cache_respects_four_marker_limit`.
  - `has_forced_tool_choice_detects_any_and_tool` (true for `any`/`tool`, false for `auto`/`none`/absent).
- [ ] **Step 2: Run** — compile failure (signature).
- [ ] **Step 3: Implement.** Add the `path` parameter; update every existing caller (28 sites in `src/translate/mod.rs` tests, `src/model.rs`, `src/live_round_trip.rs`) to pass `OutputPath::ForcedTool`. On `Native`: skip `synthesize_for_response_format`; set `output_config.format` for `JsonSchema`; map `ToolChoice` per §7.5 with the guards from Global Constraints (check `Tool { name }` against `req.tools` names); push notices; merge `effort` into the same `output_config` object. `validate_tool_names` and `validate_conflict` run first on both paths. Update the `response_format.rs` module doc to say that synthesis is the `ForcedTool` path only.
- [ ] **Step 4: Run** the tests and `cargo insta test -p paigasus-helikon-providers-anthropic --check` (expect no pending snapshot) — PASS. Gates.
- [ ] **Step 5: Commit** `fix(providers): SMA-848 build a native structured-output body without a forced choice`.

### Task 4: Classifier and `send_with_fallback`

**Files:**

- Create: `src/fallback.rs`
- Modify: `src/error.rs` (classifier), `src/lib.rs` (`mod fallback;`)

**Interfaces:**

- Consumes: `ForcedChoicePolicy` (Task 1), `PreparedRequest` (Task 3)
- Produces:
  - `pub(crate) fn is_forced_choice_rejection(status: u16, error_type: &str, message: &str) -> bool` in `src/error.rs`
  - `pub(crate) struct SendFailure { pub(crate) error: ModelError, pub(crate) forced_choice_rejected: bool }` in `src/error.rs`
  - `pub(crate) struct Sent<T> { pub(crate) output: T, pub(crate) synthesizing_output: bool }`
  - `pub(crate) async fn send_with_fallback<T, S, Fut>(policy: &ForcedChoicePolicy, model_id: &str, first: PreparedRequest, native: Option<Result<PreparedRequest, ModelError>>, send: S) -> Result<Sent<T>, ModelError> where S: FnMut(Value) -> Fut, Fut: Future<Output = Result<T, SendFailure>>`

- [ ] **Step 1: Write the failing tests.**
  - `src/error.rs`: `forced_choice_rejection_matches_exact_text` (status 400, `invalid_request_error`, message `tool_choice: type "tool" and "any" are not supported for this model.`); `forced_choice_rejection_skips_near_misses`: the thinking text `Thinking may not be enabled when tool_choice forces tool use.`, `output_config.format.schema: Schema type 'oneOf' is not supported`, status 401 with the exact text, type `api_error` with the exact text.
  - `src/fallback.rs` with a fake `send` that pops scripted results from a `VecDeque` and records the bodies it got:
    - `first_success_returns_first_synthesizing`
    - `rejection_sends_native_once_and_sets_flag` (2 sends, second body has `output_config.format`, `policy.path() == Native` after)
    - `fallback_returns_synthesizing_of_the_sent_request` (first `true`, native `false` → `Sent.synthesizing_output == false`)
    - `other_failure_does_not_fall_back` (`forced_choice_rejected: false` → 1 send, error returned)
    - `no_native_body_does_not_fall_back` (`native: None`, rejected → 1 send, error returned)
    - `native_build_error_is_returned_only_on_fallback` (`native: Some(Err(..))`: first success → `Ok`; first rejected → that `Err`)
    - `second_rejection_is_returned` (both rejected → 2 sends, `ModelError::Rejected`)
    - `notices_logged_only_for_sent_body` (use `first_notice` to check which kinds are already taken)
- [ ] **Step 2: Run** — compile failure.
- [ ] **Step 3: Implement.** Model on the Bedrock `fallback.rs` (module doc with the ADR-10 reasoning, §7.4). Note the first body's notices before sending; on fallback call `record_rejection()` and, when it returns `true`, `tracing::warn!(target: "paigasus::anthropic::model", model_id = %model_id, "the model rejected a forced tool choice; native structured output is now in use for this handle")`; then note the native notices and send once.
- [ ] **Step 4: Run** — PASS. Gates.
- [ ] **Step 5: Commit** `fix(providers): SMA-848 send the native body once when the api rejects a forced choice`.

### Task 5: Wire the policy and the fallback into `invoke`

**Files:**

- Modify: `src/model.rs`, `src/builder.rs` (only if `from_config` needs the thinking flag from `Config`)
- Create: `tests/forced_choice_fallback.rs`
- Modify: `tests/cancellation.rs`

**Interfaces:**

- Consumes: Tasks 1, 3, 4.
- Produces: `AnthropicModel { cfg: Config, policy: Arc<ForcedChoicePolicy> }`; `from_config` builds the policy with `ForcedChoicePolicy::new(&cfg.model_id, matches!(cfg.extended_thinking, ExtendedThinking::Enabled { .. }))`. Add `#[cfg(test)] pub(crate) fn from_config_without_static_rule(cfg: Config) -> Self` for Task 6.

- [ ] **Step 1: Write the failing integration tests** in `tests/forced_choice_fallback.rs` (wiremock; model `claude-sonnet-4-6`, `.api_key("sk-test").base_url(server.uri())`; first response 400 JSON `{"type":"error","error":{"type":"invalid_request_error","message":"tool_choice: type \"tool\" and \"any\" are not supported for this model."}}`; second response SSE text JSON — a HAND-AUTHORED fixture with a provenance comment per `CONTRIBUTING.md` "Wire-format fixtures", built from `fixtures/text_only.txt` with the text `{"name":"Ada"}`). Use `Mock::up_to_n_times(1)` with mount order to script the two answers.
  - `rule_b_falls_back_to_native_once`: `JsonSchema` request → events are `TokenDelta`s whose text joins to `{"name":"Ada"}`, then `Finish(Stop)`; `server.received_requests()` has 2; the second body has `output_config.format` and no `tool_choice` of type `any`/`tool`; both carry the same `x-api-key` and `anthropic-version` headers.
  - `rule_b_second_invoke_goes_native_at_once`: after the first test flow, a second `invoke` on the same handle sends 1 request, native.
  - `native_answer_with_user_tool_gives_tool_call`: request with a user tool + `JsonSchema`; first 400, second SSE with a `tool_use` block for the user tool and `stop_reason: tool_use` → `ToolCallDelta` events for the user tool and `Finish(ToolCalls)`, no `Err`.
  - `other_400_does_not_fall_back`: 400 with `invalid_request_error` and another message → 1 request, `Err(ModelError::Rejected { status: 400, .. })`.
  - `sonnet_5_5_never_sends_forced_choice`: model `claude-sonnet-5-5`, `JsonSchema` → 1 request, native body.
  - `tests/cancellation.rs` `cancel_after_rejection_before_native_send_emits_nothing`: first mock 400 immediately; second mock delayed 5 s; cancel after 50 ms; stream ends with no item.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-anthropic --test forced_choice_fallback --test cancellation` — FAIL.
- [ ] **Step 3: Implement in `invoke`.** Build `first = build_body(&cfg, &req, policy.path())?`; `native = first.has_forced_tool_choice().then(|| build_body(&cfg, &req, OutputPath::Native))`; drop `request` afterwards. Inside `stream!`, a `send` closure posts the body with the cloned headers and URL; on a non-success status it reads the body once, parses `error.type`/`error.message` (keep today's parse logic), and returns `SendFailure { error: map_error_type(..), forced_choice_rejected: is_forced_choice_rejection(..) }`; a transport error gives `ModelError::Transport`. Wrap the whole `send_with_fallback(...)` future in one `tokio::select! { biased; _ = cancel.cancelled() => return, r = fut => r }`. Construct `MessageTranslator::new(sent.synthesizing_output)`. The rest of the stream loop is unchanged.
- [ ] **Step 4: Run** the new tests and the full crate tests — PASS. Gates.
- [ ] **Step 5: Commit** `fix(providers): SMA-848 select the output path per handle and fall back on a forced-choice rejection`.

### Task 6: Live tests (manual, `#[ignore]`)

**Files:**

- Modify: `src/live_round_trip.rs`

**Interfaces:**

- Consumes: `AnthropicModel::from_config_without_static_rule` (Task 5), `is_forced_choice_rejection` (Task 4).

- [ ] **Step 1: Add the tests** (each `#[tokio::test] #[ignore]`, name prefix `live_`, skip with a message when `has_key()` is `false`). Structured-output tests run twice: `Adaptive` + `Effort::Max`, and `Disabled`. Assert that the joined `TokenDelta` text parses into the output struct.
  - `live_forced_choice_canary`: raw `reqwest` POST (like `count_dropped`): forced `any` to `claude-sonnet-5-5` → `is_forced_choice_rejection(..) == true`; forced `any` + `thinking: {"type":"enabled","budget_tokens":1024}` to `claude-haiku-4-5` → 400 whose message contains `Thinking may not be enabled when tool_choice forces tool use.`
  - `live_structured_output_native_models`: `claude-sonnet-5-5`, `claude-opus-5-5`, `claude-fable-5-2`.
  - `live_structured_output_manual_thinking`: `claude-haiku-4-5` with `Enabled { budget_tokens: 1024 }` (native) — single configuration.
  - `live_structured_output_forced_path`: `claude-sonnet-5`.
  - `live_finalizing_turn_native`: history with `ToolCall`/`ToolResult`, `tools` empty, `JsonSchema`, `claude-sonnet-5-5`.
  - `live_schemars_type_native`: a `#[derive(Deserialize)]` struct with `u32`, `u8`, a nested struct, `Option<Enum>`, `Option<Struct>`, `f64`, a `#[serde(default)]` field. `schemars` is not a dependency of this crate and the plan adds none, so write the schema by hand in the shape that `schemars` 1.x emits for this struct (`format` `uint32`/`uint8`/`double`, `minimum`/`maximum` on the integers, `anyOf` with `null` for the options, `$defs` + `$ref`, `default`), with a comment that says so.
  - `live_rule_b_learns`: `from_config_without_static_rule` on `claude-sonnet-5-5`, `JsonSchema` → valid JSON and `policy.path() == Native` after.
- [ ] **Step 2: Compile only:** `cargo test -p paigasus-helikon-providers-anthropic --all-features --no-run` — OK. The tests stay ignored in CI; Sven runs them: `ANTHROPIC_API_KEY=... cargo test -p paigasus-helikon-providers-anthropic -- --ignored live_`.
- [ ] **Step 3: Gates, commit** `test(providers): SMA-848 add live tests for native structured output`.

### Task 7: Docs

**Files:**

- Modify: `crates/paigasus-helikon-providers-anthropic/README.md`, `src/lib.rs` (`# Errors`, effort note), `src/stream.rs` (the SMA-848 comment in `finish_or_error`), `docs/book/src/concepts/model-providers.md` (Anthropic section), `docs/book/src/concepts/structured-output-builder.md:155`

- [ ] **Step 1: Write the README section** "Structured output and forced tool choice" with every fact listed in §8 first bullet. Keep install snippets as they are.
- [ ] **Step 2: Update `src/lib.rs`**: `# Errors` — an HTTP 400 with the forced-choice rejection starts one native request instead of `Rejected`; effort note — `output_config` can also hold `format`.
- [ ] **Step 3: Update the `src/stream.rs` comment**: remove "for the SMA-848 fix" from the probe-again list and say that the SMA-848 probes covered native output (`text` only, `end_turn`).
- [ ] **Step 4: mdBook**: in `model-providers.md` add one paragraph after the error-mapping paragraph of the Anthropic section, in the style of the Bedrock "Claude Sonnet 5.5 and Opus 5.5 reject a forced tool choice" paragraph; in `structured-output-builder.md` replace "Anthropic uses schemas as-is" with the forced/native split.
- [ ] **Step 5: Verify**: `mdbook build docs/book` (clean, linkcheck on) and `npx markdownlint-cli2 crates/paigasus-helikon-providers-anthropic/README.md docs/book/src/concepts/model-providers.md docs/book/src/concepts/structured-output-builder.md docs/superpowers/specs/2026-12-10-sma-848-anthropic-forced-tool-choice-design.md docs/superpowers/plans/2026-12-10-sma-848-anthropic-forced-tool-choice.md` — confirm "Linting: 5 file(s)" and 0 errors (in a `.claude/worktrees/*` checkout, explicit paths are required). `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-anthropic --all-features --no-deps` — clean.
- [ ] **Step 6: Commit** `docs(providers): SMA-848 document native structured output and the forced-choice fallback`.

### Final check (after Task 7)

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-features --all-targets -- -D warnings`
- [ ] `cargo test --workspace --all-features`
- [ ] `cargo build -p paigasus-helikon-providers-anthropic`
- [ ] `cargo build --workspace --no-default-features`
- [ ] `git diff origin/main --stat` lists only the files of this plan.
