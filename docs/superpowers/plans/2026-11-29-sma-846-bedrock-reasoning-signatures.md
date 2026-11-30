# SMA-846 Bedrock Reasoning Round Trip Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The Bedrock provider can turn Claude reasoning on, keeps each `reasoningContent` block of a
Claude response in the SMA-827 carrier, and sends the blocks back unchanged at their response
positions on the next request.

**Architecture:** New typed settings (`ExtendedThinking`, `Effort`, `anthropic_beta`) go into
`Config` and from there, in one place, into `additionalModelRequestFields`. The stream keeps each
reasoning block and the text and `toolUse` positions as `ModelEvent::ProviderData` under the key
`"bedrock"`. The request translator runs the `main` control flow on an internal message list with
slots, checks the merged Anthropic keep rule, strips each failed source and translates again, then
sorts each group and builds the SDK messages.

**Tech Stack:** Rust 1.94 (MSRV), `aws-sdk-bedrockruntime` 1.158.0 (`ReasoningContentBlock`,
`ReasoningTextBlock`, `ReasoningContentBlockDelta`, `ContentBlock::ReasoningContent`,
`aws_smithy_types::Blob`), `serde`/`serde_json`, `base64` 0.23 (workspace), `insta`, `tokio`.

**Spec:** `docs/superpowers/specs/2026-11-29-sma-846-bedrock-reasoning-signatures-design.md`

## Global Constraints

- MSRV is `1.94`. Do not use an API that is newer.
- Workspace inheritance: add a dependency only as `dep = { workspace = true }`. Add only `base64 = { workspace = true }` to `crates/paigasus-helikon-providers-bedrock/Cargo.toml` `[dependencies]`.
- Each task ends with `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-bedrock --all-targets -- -D warnings` clean, and `cargo test -p paigasus-helikon-providers-bedrock` green.
- The doc gate is `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`. A `pub` item's `///` must not link to a `pub(crate)` item.
- `missing_docs` is `warn` under `-D warnings`: every new `pub` item and every new `pub use` needs a `///` comment.
- Commit message: `<type>(<scope>): SMA-846 <lowercase message>`. The `.versionrc` scope allowlist has `providers`, but **not** `providers-bedrock`. Use `fix(providers)` for code, `test(providers)` for test-only commits, `docs(providers)` for docs. `plan` is singular.
- `git add` takes explicit paths only. Never use `git add -A` or `git add .`: `.env` and `.claude/` are not gitignored.
- Never put a signature, redacted bytes, a request, a projection or a block into a log line, an assertion message or live-test output. Log lines hold an index, a block type, a count or a length only.
- Fixtures use fake values only: signatures `SIG_FAKE_1`, `SIG_FAKE_2`; redacted bytes `b"FAKE_REDACTED_1"` (base64 `RkFLRV9SRURBQ1RFRF8x`) and `b"FAKE_REDACTED_2"` (base64 `RkFLRV9SRURBQ1RFRF8y`).
- New public enums are `#[non_exhaustive]`. `BuildError` is already `#[non_exhaustive]` (`src/builder.rs:33`).
- Feature naming does not change (no new Cargo feature).
- The crate `README.md` and the mdBook pages change in the same PR (Task 11). `mdbook build docs/book` must stay clean.
- Do not edit `CHANGELOG.md` or any version. release-plz does the bump.
- Do not run a git command that moves HEAD, switches a branch, stashes or rebases. Commit only on the feature branch `feature/sma-846-bedrock-provider-drops-claude-reasoning`.

**Implementer dispatch note:** each implementer works synchronously in the foreground. Do not put a
`cargo` command in the background. Do not end the task until each `cargo` command reaches a
terminal status (pass or fail) and you read that status.

## Review Focus

These five input classes follow from the spec, but no test that the spec lists covers them. Each
one now has a test in the owning task.

1. **Two sources in one wire assistant message** (two Claude turns coalesce, for example after a dropped tool result): the sort must not compare keys of different groups. Test `two_groups_in_one_wire_message_keep_their_own_order` (Task 7).
2. **Stored data with an out-of-range or negative `index`** (a host edited or migrated the JSON): the part must not parse. Test `index_outside_u32_does_not_parse` (Task 4).
3. **`ToolChoice::None` after a tool round on a thinking handle** (native path, `AnthropicNoneField`): the reasoning blocks pass through `apply_tool_choice_none` unchanged, next to `tool_choice: none` and the thinking keys. Test `tool_choice_none_after_tool_round_keeps_blocks_and_keys` (Task 7).
4. **A `Length` finish after a reasoning block** (the turn has a `block` part and no text or `toolUse`): the next request must equal `main`. Test `length_finish_after_reasoning_builds_as_main` (Task 9).
5. **The streamed Sonnet shape `[reasoning, "\n\n", toolUse]`**: the blank text gets no block, and the group stays by its `toolUse`. Test `whitespace_text_between_reasoning_and_tool_use_is_not_sent` (Task 8).

## Code facts that the tasks depend on

- `request.rs:173-177`: `main` sends each non-blank `ContentPart::Text` as its own block. Core writes one joined `Text` part for a turn (`core/src/model.rs:668-681`). The split (Task 8) applies only when the item has exactly one non-empty `Text` part, as the Anthropic crate (`text_pieces`).
- `request.rs:246-269`: an `Item::ToolCall` goes to `pending_assistant`. The wire message it lands in is known only at the flush. So a `toolUse` slot is set at queue time, and Task 7 clears the slot later in a wire message that holds no reasoning block of its group.
- `stream.rs:349-374`: `emit_unnamed` keeps the `ToolUse` state in `blocks` after the stop. A second stop finds that state again. Task 5 keeps a set of indexes that already have a position.
- `fallback.rs:95` and `model.rs:105` call `build_request` for the fallback request, so code in `build_request` reaches every path.

---

### Task 1: Settings types, builder methods, build errors, Config, capabilities

**Files:**
- Create: `crates/paigasus-helikon-providers-bedrock/src/settings.rs`
- Modify: `crates/paigasus-helikon-providers-bedrock/src/lib.rs` (add `mod settings;`, `pub use settings::{Effort, ExtendedThinking};`)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/builder.rs` (`BuildError` 32-45, `Config` 53-82, `offline_config` 116-128, builder struct 141-172, `build` 286-377, tests)

**Interfaces:**
- Produces (`settings.rs`):
  - `#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)] #[non_exhaustive] pub enum ExtendedThinking { #[default] Disabled, Enabled { budget_tokens: u32 }, Adaptive }`
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] #[non_exhaustive] pub enum Effort { Low, Medium, High, XHigh, Max }` with `pub(crate) fn as_str(self) -> &'static str` (`"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`).
  - `pub(crate) const BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";`
  - `#[derive(Debug, Clone, Default, PartialEq)] pub(crate) struct ReasoningFields { pub(crate) thinking: ExtendedThinking, pub(crate) effort: Option<Effort>, pub(crate) anthropic_beta: Vec<String> }` with `pub(crate) fn is_thinking(&self) -> bool` (`thinking != Disabled`) and `pub(crate) fn is_set(&self) -> bool` (any of the three is set).
- Produces (`builder.rs`):
  - `BuildError::NotAnthropicFamily { family: ModelFamily }`, message `"extended_thinking, effort and anthropic_beta need the Anthropic model family, but the family is {family:?}; for an opaque model id, call BedrockModelBuilder::family(ModelFamily::Anthropic)"`.
  - `BuildError::ThinkingBudgetNotBelowMaxTokens { budget_tokens: u32, max_output_tokens: u32 }`, message `"max_output_tokens_default ({max_output_tokens}) must be greater than the thinking budget_tokens ({budget_tokens})"`.
  - `Config.reasoning: ReasoningFields` (new field).
  - `pub fn extended_thinking(mut self, t: ExtendedThinking) -> Self`, `pub fn effort(mut self, e: Effort) -> Self`, `pub fn anthropic_beta(mut self, flag: impl Into<String>) -> Self` (push only when not in the list yet).

Steps:

- [ ] **Write the failing tests** in `builder.rs` `mod tests` (use the existing `offline_client()` and `build_with` helpers) and in `settings.rs`:
  - `extended_thinking_default_is_disabled`: `assert_eq!(ExtendedThinking::default(), ExtendedThinking::Disabled)`.
  - `effort_wire_strings`: each variant maps to its string above.
  - `reasoning_settings_reach_the_config`: `.extended_thinking(Adaptive).effort(Effort::Max).anthropic_beta("b1")` on `"us.anthropic.claude-sonnet-5-5"` gives `config.reasoning == ReasoningFields { thinking: Adaptive, effort: Some(Max), anthropic_beta: vec!["b1".into()] }`.
  - `repeated_beta_flag_is_kept_once`: `.anthropic_beta("a").anthropic_beta("b").anthropic_beta("a")` gives `vec!["a", "b"]`.
  - `thinking_on_nova_is_not_anthropic_family`: `"amazon.nova-pro-v1:0"` + `Adaptive` gives `Err(BuildError::NotAnthropicFamily { family: ModelFamily::AmazonNova })`. Repeat for `.effort(Effort::Low)` alone and for `.anthropic_beta("x")` alone.
  - `family_override_allows_thinking_in_both_call_orders`: an ARN `"arn:aws:bedrock:us-east-1:000000000000:application-inference-profile/abc"` with `.family(Anthropic).extended_thinking(Adaptive)` and with `.extended_thinking(Adaptive).family(Anthropic)` both build. Without `.family(...)` it gives `NotAnthropicFamily { family: Unknown }`.
  - `family_override_to_mistral_rejects_thinking`: Claude id + `.family(Mistral)` + `Adaptive` gives `NotAnthropicFamily { family: Mistral }`.
  - `budget_not_below_max_output_is_error`: `Enabled { budget_tokens: 2048 }` + `max_output_tokens_default(2048)` gives `ThinkingBudgetNotBelowMaxTokens { budget_tokens: 2048, max_output_tokens: 2048 }`; with `1024` also an error; with `2049` it builds; with no `max_output_tokens_default` it builds.
  - `thinking_turns_on_the_reasoning_capability`: `Adaptive` gives `capabilities().reasoning == true`; `Disabled` with `effort(Max)` gives `false`; an explicit `.capabilities(ModelCapabilities::empty())` with `Adaptive` gives `reasoning == false`.
  - `no_new_setting_keeps_the_config`: a plain build gives `config.reasoning == ReasoningFields::default()`.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock -- builder::tests settings::tests` . Expected: FAIL (compile errors: no `ExtendedThinking`, no methods).
- [ ] **Implement.** Copy the doc text of `ExtendedThinking` and `Effort` from `crates/paigasus-helikon-providers-anthropic/src/settings.rs:25-103` and adapt it: the keys go in `additionalModelRequestFields`; `Adaptive` also sends `block_binding` and the binding flag in `anthropic_beta`; the probed models (Sonnet 5.5: `Adaptive` and effort; Sonnet 4.6 and Opus 4.6: `Adaptive`; Haiku 4.5: `Enabled`, no effort). In `build()`, after the family is resolved (after line 352): (1) if `self.reasoning.is_set() && family != ModelFamily::Anthropic`, return `NotAnthropicFamily { family }`; (2) if `thinking` is `Enabled { budget_tokens }` and `self.max_output_override == Some(n)` with `n <= budget_tokens`, return `ThinkingBudgetNotBelowMaxTokens`; (3) `let default_caps = if self.reasoning.is_thinking() { caps_for(family).with_reasoning() } else { caps_for(family) };`. Write in the `capabilities` and the `extended_thinking` rustdoc that on Bedrock the `reasoning` flag follows the setting, because Claude on Bedrock does not think without it. Document the two errors under `# Errors` of `build`. `offline_config` sets `reasoning: ReasoningFields::default()`. Do not change the `ForcedChoicePolicy::new` call yet (Task 3).
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock` . Expected: PASS (all old tests too).
- [ ] **Commit:** `git add crates/paigasus-helikon-providers-bedrock/src/settings.rs crates/paigasus-helikon-providers-bedrock/src/lib.rs crates/paigasus-helikon-providers-bedrock/src/builder.rs` then `git commit -m "fix(providers): SMA-846 add bedrock thinking, effort and beta settings"`.

---

### Task 2: AdditionalFields keys and the one-place injection

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/additional.rs` (struct 25-31, `to_value` 35-52, tests 67-139)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs` (`build_request` 185-344, tests)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/fallback.rs` (tests only)
- Test snapshots: `crates/paigasus-helikon-providers-bedrock/src/translate/snapshots/` (new files)

**Interfaces:**
- Consumes: `ReasoningFields`, `ExtendedThinking`, `Effort::as_str`, `BINDING_BETA`, `Config.reasoning` (Task 1).
- Produces: `AdditionalFields.reasoning: ReasoningFields` (new field). `build_request(cfg: &Config, req: &ModelRequest, path: OutputPath) -> Result<PreparedConverse, ModelError>` keeps its signature. Its old body moves to `fn build_prepared(cfg: &Config, req: &ModelRequest, path: OutputPath) -> Result<PreparedConverse, ModelError>`. `build_request` calls it and then sets `prepared.additional.reasoning = cfg.reasoning.clone();`. This line is the only place that adds the keys.

Steps:

- [ ] **Write the failing tests** in `additional.rs` (`f(reasoning)` builds `AdditionalFields { reasoning, ..Default::default() }.to_value()`):
  - `disabled_writes_no_reasoning_key`: `ReasoningFields::default()` gives `None`.
  - `enabled_writes_budget`: `Enabled { budget_tokens: 2048 }` gives `json!({"thinking": {"type": "enabled", "budget_tokens": 2048}})`.
  - `adaptive_writes_binding_and_beta`: `Adaptive` gives `json!({"thinking": {"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}, "anthropic_beta": ["thinking-binding-controls-2026-08-01"]})`.
  - `effort_writes_output_config`: for each `Effort` value, `effort: Some(e)` gives `json!({"output_config": {"effort": e.as_str()}})`.
  - `beta_order_then_binding_once`: `Adaptive` + `["interleaved-thinking-2025-05-14", "thinking-binding-controls-2026-08-01"]` gives `"anthropic_beta": ["interleaved-thinking-2025-05-14", "thinking-binding-controls-2026-08-01"]` (binding not repeated). `Adaptive` + `["b"]` gives `["b", "thinking-binding-controls-2026-08-01"]`. `Disabled` + `["b"]` gives only `{"anthropic_beta": ["b"]}`.
  - `reasoning_keys_join_tool_choice`: `tool_choice: Some(AdditionalToolChoice::None)` + `Adaptive` gives one object with both `tool_choice` and `thinking`.
  - `reasoning_never_forces`: `is_forced()` stays `false` for any `reasoning` with `tool_choice: None`.
  - Update the three existing struct literals to `..Default::default()`.
- [ ] **Write the failing path tests** in `translate/mod.rs` `mod tests` (helper `fn reasoning_cfg(id: &str, r: ReasoningFields) -> Config`, which is `make_cfg(id)` with `reasoning` set):
  - `effort_keys_on_forced_path`: `"anthropic.claude-sonnet-4-6"`, `effort: Some(Max)`, `ToolChoice::Required` with one tool, `OutputPath::ForcedTool`: the wire has `toolConfig.toolChoice == {"any": {}}` and `additionalModelRequestFields == {"output_config": {"effort": "max"}}`.
  - `thinking_keys_on_native_path`: `Adaptive`, `ResponseFormat::JsonSchema`, `OutputPath::Native`: the wire has `outputConfig` and `additionalModelRequestFields.thinking.type == "adaptive"`.
  - `thinking_keys_with_anthropic_none_field`: `Adaptive`, `none_after_tool_round()` (existing helper), both paths: `additionalModelRequestFields` holds `tool_choice == {"type": "none"}` and `thinking`.
  - `thinking_keys_with_typed_tools`: `Adaptive`, a `memory` typed tool, `OutputPath::Native`: `additionalModelRequestFields` holds `tools` and `thinking`.
  - `no_setting_gives_main_additional_fields`: for each existing request helper in the module, `make_cfg(id)` gives `p.additional.reasoning == ReasoningFields::default()`.
  - `snap_adaptive_thinking_fields` and `snap_enabled_thinking_with_effort_and_beta`: `insta::assert_json_snapshot!(to_wire_json(&p))` for a plain text request.
- [ ] **Write the failing fallback test** in `fallback.rs`: `effort_keys_survive_the_fallback`: `offline_config(CLAUDE)` with `reasoning.effort = Some(Effort::High)`, `without_static_rule(Anthropic)`, `transaction_request()`, script `[Err(rejected()), Ok(())]`: both wires have `additionalModelRequestFields.output_config == {"effort": "high"}`; `assert_forced(&wires[0])`, `assert_native(&wires[1])`.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock -- additional translate::tests fallback` . Expected: FAIL (no field `reasoning`).
- [ ] **Implement.** In `to_value`, after `tool_choice`: write `thinking` for `Enabled`/`Adaptive` with the exact JSON above; `output_config` when `effort` is `Some`; build the beta list as the caller list in order, then push `BINDING_BETA` when `thinking == Adaptive` and the list does not hold it; write `anthropic_beta` only when the list is not empty. Split `build_request` as in **Interfaces**. Do not touch `apply_tool_choice_none`: the keys are added after it.
- [ ] **Run** `INSTA_UPDATE=always cargo test -p paigasus-helikon-providers-bedrock` , then read each new `.snap` file and check that it holds the expected keys. Run `cargo test -p paigasus-helikon-providers-bedrock` again. Expected: PASS, and no existing snapshot changed (`git status` shows only new `.snap` files).
- [ ] **Commit:** `git add` the three source files and the new snapshot files by name, then `git commit -m "fix(providers): SMA-846 send the bedrock thinking keys on every request path"`.

---

### Task 3: Forced-choice policy with thinking, and the notice text

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/policy.rs` (struct 29-34, `new` 39-44, `path` 71-77, `note` 90-106, tests)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/builder.rs` (the `ForcedChoicePolicy::new` call at line 357)

**Interfaces:**
- Consumes: `ReasoningFields::is_thinking` (Task 1).
- Produces: `ForcedChoicePolicy::new(model_id: &str, family: ModelFamily, thinking: bool) -> Self`; new field `thinking: bool`; `pub(crate) fn notice_text(&self, n: NativeNotice) -> &'static str`. `without_static_rule(family)` keeps `thinking: false`.
- Pinned notice texts with `thinking == true`:
  - `RequiredOmitted`: `"ToolChoice::Required is omitted: extended thinking is on, and the API rejects a forced tool choice with thinking"`
  - `ToolOmitted`: `"ToolChoice::Tool is omitted: extended thinking is on, and the API rejects a forced tool choice with thinking"`
  - `JsonObjectAsText`: the current text, unchanged.
  With `thinking == false` all three texts stay as today (`policy.rs:95-102`).

Steps:

- [ ] **Write the failing tests** in `policy.rs`:
  - `thinking_selects_native_from_the_first_request`: `new("anthropic.claude-haiku-4-5-20251001-v1:0", Anthropic, true).path() == Native`; `new(same, Anthropic, false).path() == ForcedTool`.
  - `thinking_notice_text_names_thinking`: with `thinking == true`, `notice_text(RequiredOmitted)` and `notice_text(ToolOmitted)` equal the pinned strings; `notice_text(JsonObjectAsText)` equals the old text.
  - `static_rule_notice_text_is_unchanged`: `new("global.anthropic.claude-sonnet-5-5", Anthropic, false).notice_text(RequiredOmitted) == "ToolChoice::Required is omitted: this model rejects a forced tool choice"`.
  - Update the existing `new(..)` calls to pass `false`.
- [ ] **Write the failing builder tests** in `builder.rs`:
  - `thinking_handle_uses_native_path`: Haiku 4.5 id + `Enabled { budget_tokens: 2048 }` gives `model.policy.path() == Native`, and a request with `ToolChoice::Required` and one tool gives a wire with no `toolConfig.toolChoice` and `p.notices == [NativeNotice::RequiredOmitted]` (use `build_request(&model.config, &req, model.policy.path())`).
  - `effort_or_beta_alone_keeps_forced_path`: Haiku 4.5 id + `.effort(Low)` gives `ForcedTool`; + `.anthropic_beta("x")` gives `ForcedTool`.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock -- policy builder` . Expected: FAIL (arity of `new`, no `notice_text`).
- [ ] **Implement.** `path()` returns `Native` when `self.thinking || self.rejects_static || learned`. `note()` uses `notice_text`. The builder passes `self.reasoning.is_thinking()`. The debug line at `builder.rs:358-364` says `"extended thinking or the static rule selects native structured output for this model"`. Do not change `fallback.rs`.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock` . Expected: PASS.
- [ ] **Commit:** `git add crates/paigasus-helikon-providers-bedrock/src/policy.rs crates/paigasus-helikon-providers-bedrock/src/builder.rs` then `git commit -m "fix(providers): SMA-846 omit a forced tool choice when bedrock thinking is on"`.

---

### Task 4: Provider-data module (key, serde type, block checks, base64)

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/Cargo.toml` (`base64 = { workspace = true }` in `[dependencies]`)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/lib.rs` (`mod provider_data;`, `pub const PROVIDER_DATA_KEY`)
- Create: `crates/paigasus-helikon-providers-bedrock/src/provider_data.rs`

**Interfaces:**
- Produces (`lib.rs`): `pub const PROVIDER_DATA_KEY: &str = "bedrock";` with rustdoc: a host may filter or remove parts by this key; the `data` shape is private and can change.
- Produces (`provider_data.rs`, model it on `crates/paigasus-helikon-providers-anthropic/src/provider_data.rs`):
  - `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(tag = "type", rename_all = "snake_case")] pub(crate) enum ReasoningBlock { ReasoningText { text: String, signature: String }, Redacted { data: String } }` (`data` is standard base64 with padding).
  - `impl ReasoningBlock`: `pub(crate) fn redacted(bytes: &[u8]) -> Self`; `pub(crate) fn is_valid(&self) -> bool`; `pub(crate) fn type_name(&self) -> &'static str` (`"reasoning_text"`, `"redacted"`); `pub(crate) fn to_content_block(&self) -> Option<ContentBlock>` (rebuilt from the known fields only: `ContentBlock::ReasoningContent(ReasoningContentBlock::ReasoningText(ReasoningTextBlock::builder().text(..).signature(..).build()?))` or `ReasoningContentBlock::RedactedContent(Blob::new(decoded))`; `None` when the build or the decode fails).
  - `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(tag = "kind", rename_all = "snake_case")] pub(crate) enum BedrockData { Block { index: u32, block: ReasoningBlock }, Text { index: u32, bytes: u64 }, ToolUse { index: u32 } }`. No `deny_unknown_fields`. `bytes` is required.
  - `impl BedrockData { pub(crate) fn into_event(self, call_id: Option<String>) -> ModelEvent }`.
  - `pub(crate) fn from_part(part: &ContentPart) -> Option<(BedrockData, Option<&str>)>`: `None` with no log for a part that is not `ProviderData` or has another key; `None` with a debug log (target `paigasus::bedrock::translate`, no serde error text) for a part that does not parse; `None` with a debug log (index and `type_name` only) for a `Block` that fails `is_valid`.
  - `#[cfg(test)] pub(crate) fn part(data: BedrockData, call_id: Option<&str>) -> ContentPart`.
- Block check (`is_valid`): `ReasoningText` needs a non-empty `signature` (an empty `text` is valid). `Redacted` needs a non-empty `data` that decodes with `base64::engine::general_purpose::STANDARD` to at least one byte.

Steps:

- [ ] **Write the failing tests** in `provider_data.rs`:
  - `data_serializes_to_the_documented_shapes`: `Block { index: 0, block: ReasoningText { text: "", signature: "SIG_FAKE_1" } }` gives `json!({"kind":"block","index":0,"block":{"type":"reasoning_text","text":"","signature":"SIG_FAKE_1"}})`; `Block { index: 1, block: ReasoningBlock::redacted(b"FAKE_REDACTED_1") }` gives `{"kind":"block","index":1,"block":{"type":"redacted","data":"RkFLRV9SRURBQ1RFRF8x"}}`; `Text { index: 2, bytes: 5 }` gives `{"kind":"text","index":2,"bytes":5}`; `ToolUse { index: 3 }` gives `{"kind":"tool_use","index":3}`.
  - `text_position_without_bytes_does_not_parse`: `{"kind":"text","index":1}` through `from_part` gives `None`.
  - `unknown_field_still_parses`: `{"kind":"tool_use","index":3,"family":"x"}` parses.
  - `index_outside_u32_does_not_parse` (Review Focus 2): `"index": 4294967296` and `"index": -1` give `None`.
  - `is_valid_needs_a_signature_or_bytes`: an empty signature is not valid; an empty text with a signature is valid; `data: ""` and `data: "@@@"` (not base64) are not valid; `data: "RkFL"` (decodes to `b"FAK"`) is valid.
  - `foreign_key_gives_none`: a part with `provider: "anthropic"` and a valid shape gives `None`.
  - `into_event_uses_the_carrier_key_and_call_id`: `ToolUse { index: 3 }.into_event(Some("t1".into()))` is `ModelEvent::ProviderData { provider: "bedrock", call_id: Some("t1"), .. }`.
  - `to_content_block_rebuilds_known_fields`: `ReasoningText` gives a `ReasoningTextBlock` with `text() == ""` and `signature() == Some("SIG_FAKE_1")`; `redacted(b"FAKE_REDACTED_1")` gives a `Blob` with the bytes `b"FAKE_REDACTED_1"`.
  - `provider_data_key_is_bedrock`: `assert_eq!(crate::PROVIDER_DATA_KEY, "bedrock")`.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock provider_data` . Expected: FAIL (module missing).
- [ ] **Implement** as in **Interfaces**. Mark items that later tasks use and that are unused now with `#[cfg_attr(not(test), allow(dead_code))]` only until Task 5 and Task 7 use them; remove the attribute in the task that first uses each item.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock` . Expected: PASS.
- [ ] **Commit:** `git add crates/paigasus-helikon-providers-bedrock/Cargo.toml crates/paigasus-helikon-providers-bedrock/src/lib.rs crates/paigasus-helikon-providers-bedrock/src/provider_data.rs Cargo.lock` then `git commit -m "fix(providers): SMA-846 add the bedrock provider-data shapes"`.

---

### Task 5: Stream: reasoning state, text state, stop handling, waiting positions, family flag

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (struct 80-104, `consume` 134-333, `finish_events` 376-471, tests; replace `reasoning_signature_delta_is_dropped` at about line 771)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/model.rs` (lines 137-139)

**Interfaces:**
- Consumes: `BedrockData`, `ReasoningBlock` (Task 4).
- Produces: `pub(crate) fn keep_reasoning(mut self, keep: bool) -> Self` on `StreamTranslator` (default `false`). `model.rs` adds `.keep_reasoning(config.family == ModelFamily::Anthropic)`.
- New private state in `StreamTranslator`:
  - `keep_reasoning: bool`;
  - `reasoning: HashMap<i32, ReasoningState>` with `struct ReasoningState { text: String, signature: String, redacted: Vec<u8>, saw_text: bool, saw_redacted: bool }` (`saw_text` is set by a `Text` or a `Signature` delta, also an empty one);
  - `text_bytes: HashMap<i32, u64>`;
  - `positioned: HashSet<i32>` (indexes of `toolUse` blocks that already have a position);
  - `waiting: Vec<ModelEvent>` (position records before the first `block` part);
  - `block_emitted: bool`.

**Algorithm (only when `keep_reasoning`; with it off, the stream is as today):**

1. `ReasoningContent` delta at index `n`: get or create `reasoning[n]`. `Text(t)`: append `t`, set `saw_text`, and still push `ReasoningDelta { text: t }` (also with `keep_reasoning` off). `Signature(s)`: append `s`, set `saw_text`. `RedactedContent(b)`: append `b.as_ref()`, set `saw_redacted`. Other variants: ignore. With `keep_reasoning` off, the `Signature` and `RedactedContent` arms keep their debug lines and record nothing.
2. `ContentBlockDelta::Text(t)` at `n`: push `TokenDelta` as today, and `*text_bytes.entry(n).or_insert(0) += t.len() as u64`. `ContentBlockStart` text arm (`Some(_) | None`): also `text_bytes.entry(n).or_insert(0)`. Synthesized tool input (the `is_synth` arm) adds to no count.
3. `ContentBlockStop` at `n` (after the existing `terminal_emitted` guard): (a) push `emit_unnamed(n)` as today; (b) if `reasoning.remove(&n)` is `Some(s)`: when `saw_text && saw_redacted`, log `index`, not kept; else build `ReasoningBlock::ReasoningText { text, signature }` or `ReasoningBlock::redacted(&redacted)`; when `is_valid()` and `u32::try_from(n)` succeeds, push `BedrockData::Block { index, block }.into_event(None)`, set `block_emitted`, then push and clear every `waiting` record; else debug log (`index`, `block_type`); (c) if `text_bytes.remove(&n)` is `Some(b)`: record `Text { index, bytes: b }`; (d) if `blocks[n]` is `ToolUse { name_emitted: true, synthesized: false, call_id, .. }` and `positioned.insert(n)` is `true`: record `ToolUse { index }` with `Some(call_id)`. To record: with `block_emitted`, push the event; else push it to `waiting`. A negative `n` records nothing (debug log).
4. In `finish_events`, before the terminal event: when `reasoning` is not empty, log the count and the indexes at debug level ("reasoning block with no stop; not kept"). `waiting` is dropped.

Steps:

- [ ] **Write the failing tests** in `stream.rs` `mod tests`. Add helpers `reasoning_signature(idx, s)`, `reasoning_redacted(idx, bytes: &[u8])`, `run_claude(events) -> Vec<Result<ModelEvent, ModelError>>` (`StreamTranslator::new(false).keep_reasoning(true)`), `run_claude_with(t: StreamTranslator, events)` and `data_of(out) -> Vec<(BedrockData, Option<String>)>` (parses each `ProviderData` event with `provider == "bedrock"`). No text block and no reasoning block has a start event in any fixture.
  - `sonnet_shape_keeps_block_text_and_tool_use`: `reasoning_delta(0, "")`, `reasoning_signature(0, "SIG_FAKE_1")`, stop 0, `text_delta(1, "Hi")`, stop 1, `tool_use_start(2, "t1", "lookup")`, `tool_delta(2, "{}")`, stop 2, `message_stop(ToolUse)`, `metadata`: `data_of == [(Block{0, ReasoningText{"", "SIG_FAKE_1"}}, None), (Text{1, 2}, None), (ToolUse{2}, Some("t1"))]`; one `ReasoningDelta { text: "" }`; last event `Finish(ToolCalls)`.
  - `haiku_shape_joins_many_text_deltas`: 25 `reasoning_delta(0, "ab")`, signature, stop, text, `toolUse`: the block text is `"ab".repeat(25)`; 25 `ReasoningDelta` events.
  - `redacted_blocks_then_tool_use`: indexes 0..3 each one `reasoning_redacted(i, b"FAKE_REDACTED_1")` and a stop, then `toolUse` at 3: three `Redacted { data: "RkFLRV9SRURBQ1RFRF8x" }` blocks with indexes 0, 1, 2, then `ToolUse{3}`.
  - `text_around_reasoning_records_two_counts`: text 0 `"A"`, reasoning 1, text 2 `"BC"`: records in order `Block{1}`, `Text{0, 1}`, `Text{2, 2}` (the text-0 record waited).
  - `reasoning_without_signature_writes_nothing`: reasoning text and stop, then text: `data_of` is empty.
  - `reasoning_without_stop_is_not_kept`: reasoning text and signature, no stop, `message_stop`, `metadata`: `data_of` is empty, last event is `Finish`.
  - `mixed_reasoning_and_redacted_is_not_kept`: index 0 gets a signature and a redacted delta: no `Block`.
  - `repeated_stop_adds_nothing`: the Sonnet shape with a second `content_block_stop(2)` and `content_block_stop(1)`: `data_of` equals the Sonnet expectation.
  - `tool_use_without_input_delta_gets_position_after_name`: `tool_use_start(1, "t1", "ping")`, stop 1, after a block at 0: the `ToolCallDelta { name: Some("ping") }` comes before `ProviderData ToolUse{1}`.
  - `no_reasoning_writes_no_provider_data`: text and `toolUse` only, through `run_claude`: no `ProviderData` event; the events equal `run(false, same)`.
  - `interleaved_reasoning_keeps_each_block`: reasoning 0, `toolUse` 1, reasoning 2, `toolUse` 3: `Block{0}`, `ToolUse{1}`, `Block{2}`, `ToolUse{3}`.
  - `synthesized_tool_has_no_position_and_no_count`: `StreamTranslator::new(true).keep_reasoning(true)`, reasoning 0, `tool_use_start(1, "s", SYNTHESIZED_TOOL_NAME)`, `tool_delta(1, "{\"a\":1}")`, stop: only `Block{0}`; no `Text` and no `ToolUse` record.
  - `other_family_keeps_nothing`: the Sonnet shape through `run(false, ..)` (flag off): no `ProviderData`; the `ReasoningDelta` is still there.
  - `stop_after_terminal_is_ignored`: reasoning and signature at 0, `message_stop`, `metadata`, then stop 0: no `Block`.
  - Replace `reasoning_signature_delta_is_dropped` with `signature_delta_alone_emits_no_event_until_stop`: a signature delta alone gives no event (flag on and off).
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock stream::tests` . Expected: FAIL (no `keep_reasoning`).
- [ ] **Implement** the algorithm above. Wire the flag in `model.rs`.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock` . Expected: PASS; all existing stream tests keep their output.
- [ ] **Commit:** `git add crates/paigasus-helikon-providers-bedrock/src/stream.rs crates/paigasus-helikon-providers-bedrock/src/model.rs crates/paigasus-helikon-providers-bedrock/src/provider_data.rs` then `git commit -m "fix(providers): SMA-846 keep claude reasoning blocks in the bedrock stream"`.

---

### Task 6: Translator gate and strip helper

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs` (`build_request`, the `items_to_messages` calls at 232 and 256)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/native.rs` (`build_native` signature, line 57)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/tool_choice_none.rs` (`TextHistory` arm, 121-130)

**Interfaces:**
- Consumes: `ReasoningFields::is_thinking` (Task 1), `PROVIDER_DATA_KEY` (Task 4).
- Produces (`translate/mod.rs`):
  - `pub(crate) fn strip_bedrock_parts(items: &[Item]) -> Vec<Item>`: a copy without the `ProviderData` parts with `provider == PROVIDER_DATA_KEY` in each `Item::AssistantMessage`; every other part and item unchanged (as `providers-anthropic/src/translate/mod.rs:17-36`).
  - `pub(crate) struct History<'a> { items: Cow<'a, [Item]>, replay: bool }` with `pub(crate) fn new(cfg: &Config, items: &'a [Item]) -> Self` (the gate: `replay = cfg.reasoning.is_thinking()`; with `replay == false` the items are `strip_bedrock_parts(items)`) and `pub(crate) fn translate(&self) -> Result<TranslatedMessages, ModelError>`. In this task, `translate` calls `items_to_messages(&self.items)` for both values of `replay`; Task 7 adds the replay branch.
  - `native::build_native(cfg: &Config, req: &ModelRequest, history: &History<'_>) -> Result<PreparedConverse, ModelError>`.
- `build_request` makes `History::new(cfg, &req.messages)` once, before the path split, and passes it to `build_prepared(cfg, req, path, &history)` (Task 2's function gets the new parameter). The three translate sites call `history.translate()?`.

Steps:

- [ ] **Write the failing tests** in `translate/mod.rs` `mod tests`:
  - `strip_removes_only_bedrock_parts`: an assistant item with `Text`, a bedrock part and an `"anthropic"` part keeps `Text` and the `"anthropic"` part; a user item is unchanged.
  - `gate_follows_the_thinking_setting`: `History::new` gives `replay == false` for `Disabled` (also with effort and beta), `true` for `Enabled { budget_tokens: 1024 }` and `Adaptive`.
  - `disabled_with_bedrock_data_gives_main_messages`: a history with bedrock `Block`/`Text`/`ToolUse` parts, `make_cfg(id)` (no setting): `to_wire_json` of `build_request` equals the one for the same items with the parts removed by hand, on both paths.
  - `text_history_never_sees_reasoning`: `apply_tool_choice_none` on Nova with an assistant message that holds a `ContentBlock::ReasoningContent` and a `ToolUse` block (so the history has a tool round) panics in debug (`#[should_panic(expected = "reasoning block on the text-history path")]`, `#[cfg(debug_assertions)]`).
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock translate::tests` . Expected: FAIL (no `strip_bedrock_parts`, no `History`).
- [ ] **Implement.** Add `debug_assert!(!messages.iter().any(|m| m.content().iter().any(|b| matches!(b, ContentBlock::ReasoningContent(_)))), "reasoning block on the text-history path")` at the start of the `TextHistory` arm, with a comment: the build check allows thinking only for Anthropic (`family.rs:117-129`).
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock` . Expected: PASS.
- [ ] **Commit:** `git add crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs crates/paigasus-helikon-providers-bedrock/src/translate/native.rs crates/paigasus-helikon-providers-bedrock/src/translate/tool_choice_none.rs` then `git commit -m "fix(providers): SMA-846 gate the bedrock reasoning replay on the thinking setting"`.

---

### Task 7: Internal message list, keep rule, strip-and-translate-again loop, sort

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/request.rs` (the body of `items_to_messages` 42-313, helpers 315-367, `messages_to_wire_json` 374-430)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs` (`History::translate`, `to_wire_json` 438-467, `#[cfg(test)] mod replay_tests;`)
- Create: `crates/paigasus-helikon-providers-bedrock/src/translate/replay_tests.rs`
- Test snapshots: `crates/paigasus-helikon-providers-bedrock/src/translate/snapshots/` (new files)

**Interfaces:**
- Consumes: `from_part`, `BedrockData`, `ReasoningBlock::to_content_block` (Task 4), `History` (Task 6).
- Produces (`request.rs`):
  - `pub(crate) fn items_to_messages(items: &[Item]) -> Result<TranslatedMessages, ModelError>` (unchanged signature; it runs one pass with no sources).
  - `pub(crate) fn items_to_messages_with_replay(items: &[Item]) -> Result<TranslatedMessages, ModelError>` (the loop below). `History::translate` calls it when `replay` is `true`.
  - Private types (ported from `providers-anthropic/src/translate/request.rs:37-178`, adapted to SDK `ContentBlock`):
    - `#[derive(Clone, Copy)] enum SortKey { At(u64, u8), BeforeFirstToolUse }` with `fn resolve(self, first_tool_use: u64) -> (u64, u8)`. A `toolUse` with no position is `At(u64::MAX, 1)`.
    - `#[derive(Clone, Copy)] struct Slot { group: usize, key: SortKey }`. `group` is the item index of the source `AssistantMessage`.
    - `struct WireBlock { block: ContentBlock, slot: Option<Slot>, pieces: Vec<(SortKey, String)> }` with `is_reasoning()`, `is_tool_use()`, `took_position()` (`slot.key` is `At(i, _)` with `i != u64::MAX`). `pieces` stays empty until Task 8.
    - `struct WireMessage { role: ConversationRole, content: Vec<WireBlock> }`.
    - `struct Source { tool_positions: HashMap<String, VecDeque<u64>>, needs_tool_use: bool }` with `fn tool_key(&mut self, call_id: &str) -> SortKey` (pop in order).
    - `struct Pass { system: Vec<SystemContentBlock>, messages: Vec<WireMessage>, last_user_dropped: bool, sources: HashMap<usize, Source> }`.
    - `fn translate_pass(items: &[Item], replay: bool, stripped: &HashSet<usize>) -> Pass` (no error; the guards run later).
    - `fn failing_groups(pass: &Pass) -> Vec<usize>`.
    - `fn finish_pass(pass: Pass) -> Result<TranslatedMessages, ModelError>` (the two `main` guards of `request.rs:293-310`, then the finalize steps).

**Algorithm.**

`translate_pass` is the `main` control flow of `request.rs:106-291`, unchanged, on `Vec<WireMessage>` (the flush and coalesce helpers, `round_is_answered` and `last_user_dropped` take `WireMessage`). The only changes:

1. A **source** exists for an `AssistantMessage` at item index `i` when `replay`, `i` is not in `stripped`, and at least one of its parts gives `from_part(..) == Some((BedrockData::Block { .. }, _))`. Read each part once with `from_part`. For a source, collect `tool_positions` from its `ToolUse` positions with a call id (a position with no call id: debug log, ignored); `needs_tool_use = !tool_positions.is_empty()`. The text key is `At(index_of_first_Text_position, 1)`, or `BeforeFirstToolUse` when the source has no `Text` position.
2. The blocks of an `AssistantMessage` with a source: first one reasoning block for each valid `Block` part, in part order, with `slot = Some(Slot { group: i, key: At(index, 1) })` (a block whose `to_content_block()` is `None` is skipped with a debug log); then the `main` blocks in part order, where each non-blank `Text` gets the text key and each `ContentPart::ToolUse` gets `source.tool_key(call_id)`. Without a source, the blocks are the `main` blocks with no slot. `ContentPart::Reasoning` is never sent: change its `tracing::warn!` (`request.rs:191-196`) to `tracing::debug!`. Position parts and foreign parts give no block.
3. `current: Option<usize>` is the group of the latest source. An `AssistantMessage` sets it to `Some(i)` when it has a source, else `None`. A `UserMessage` with a part that is not a `ToolResult` sets it to `None`. A `ToolResult` does not change it. An `Item::ToolCall` gets `slot = current.map(|g| Slot { group: g, key: sources[g].tool_key(call_id) })`.
4. Join rule (SMA-834): the `AssistantMessage` blocks join the open round when every block is `toolUse` or reasoning, results are pending, and `!round_is_answered(..)`. The rest of the `AssistantMessage` arm is as on `main`.

`failing_groups(pass)`: for each assistant message `m` at position `p`, for each group `g` with a reasoning block in `m`: `g` fails when `p == messages.len() - 1` (the last message of the request), or when no block `b` in `m` has `b.slot.group == g`, `!b.is_reasoning()`, and (`!sources[g].needs_tool_use` or (`b.is_tool_use() && b.took_position()`)). A wire message with no text and no `toolUse` block fails every group in it. Return the failed groups in ascending order, without repeats.

`items_to_messages_with_replay(items)`:

```text
stripped = {}
loop at most (number of AssistantMessage items + 1) times:
    pass = translate_pass(items, true, &stripped)
    failed = failing_groups(&pass)
    if failed is empty: return finish_pass(pass)
    debug log: count of failed groups and their item indexes (no content)
    stripped.extend(failed)        // only grows, so the loop ends
return finish_pass(translate_pass(items, false, &{}))   // not reachable; equals main
```

`finish_pass` (after the guards), for each wire message: (1) clear the slot of each block whose group has no reasoning block in this message (a `toolUse` that a split moved loses its key there); (2) `expand_pieces` (a no-op until Task 8); (3) `sort_groups`, ported from `providers-anthropic/src/translate/request.rs:620-656`: for each group in first-seen order, take the positions of its blocks, sort those blocks by `key.resolve(first_tool_use)` (stable), where `first_tool_use` is the smallest `took_position` key of a `toolUse` of the group in this message, else `u64::MAX`, and write them back into the same positions; never compare keys of different groups; (4) build each SDK `Message` with `Message::builder().role(..).set_content(Some(blocks)).build()`.

**Test projections:** `to_wire_json` gets `ContentBlock::ReasoningContent(rc)` → `{"reasoningContent": {"reasoningText": {"text": t, "signature": s}}}` or `{"reasoningContent": {"redactedContent": "<base64 of the bytes>"}}`; `messages_to_wire_json` gets `{"type": "reasoning_text", "text": t, "signature": s}` or `{"type": "redacted", "data": "<base64>"}`.

Steps:

- [ ] **Write the failing tests** in `replay_tests.rs`. Helpers: `block(index, sig) -> ContentPart` (a `ReasoningText` with text `""`), `redacted(index, bytes)`, `text_pos(index, bytes)`, `tool_pos(index, call_id)` (all through `provider_data::part`); `replay(items) -> Value` = `messages_to_wire_json(&items_to_messages_with_replay(items)?)`; `main_of(items) -> Value` = `messages_to_wire_json(&items_to_messages(&strip_bedrock_parts(items))?)`. `thinking_cfg(id: &str) -> Config` = `offline_config(id)` with `reasoning.thinking = ExtendedThinking::Adaptive`. Use the item helpers of `request.rs` tests (copy `user`, `assistant`, `call_item`, `res`).
  - `no_bedrock_data_gives_main_messages`: every history of `request.rs` tests that the helpers can rebuild (at least `two_rounds()`, the SMA-824 shapes) gives `replay == main_of`.
  - `blocks_go_back_in_response_order`: `[user, assistant[Text "Hi", block(0,"SIG_FAKE_1"), text_pos(1,2), tool_pos(2,"t1")], call_item("t1"), res("t1"), user "next"]` gives the assistant content `[reasoning_text SIG_FAKE_1, text "Hi", tool_use t1]`.
  - `foreign_provider_data_is_ignored`: an `"anthropic"` part with a valid Anthropic shape: `replay == main_of`, and no warn line (use the `provider_data_dropped_without_warning` pattern at `request.rs:1408`).
  - `malformed_part_and_failed_check_are_skipped`: a bedrock part `{"kind":"block"}` and a `ReasoningText` with an empty signature: `replay == main_of`.
  - `repeated_tool_use_id_takes_positions_in_order`: two `ToolCall` items with id `"t1"` and positions 2 and 4, a block at 3: content `[tool_use t1, reasoning, tool_use t1]` in key order 2, 3, 4.
  - `orphan_position_is_ignored`: `tool_pos(5, "gone")` with no such call, and a call `t1` with position 2: the block is kept by `t1`; no error.
  - `source_with_only_positions_builds_as_main`: `text_pos` and `tool_pos` parts and no `Block`: `replay == main_of`.
  - `join_with_reasoning_item_form` and `join_with_reasoning_tool_use_part_form` (SMA-834): an open round (call `t1`, call `t2`, result `t1`), then an assistant item `[block(0), tool_pos(1,"t3")]` followed by `call_item("t3")`, and the same with a nested `ContentPart::ToolUse t3`: the reasoning and `t3` join the open assistant message; one user message holds the results; the reasoning stays.
  - `hand_off_transcript_with_reasoning_only_item`: an agent hand-off where an assistant item has only `block(0)` and the next item is a user message: `replay == main_of`.
  - `last_assistant_message_keeps_no_reasoning`: a history that ends with `assistant[Text "partial", block(0), text_pos(1,7)]`: `replay == main_of`.
  - `dropped_assistant_between_result_and_user_keeps_one_user_turn_with_reasoning`: the `request.rs:1145` shape, with `block(0)` added to the dropped assistant item (it becomes reasoning-only): `replay == main_of`.
  - `dropped_assistant_inside_open_round_with_reasoning_builds_as_main`: the `request.rs:1124` shape, with `block(0)` added to the dropped item (it joins the open round with no own `toolUse`): `replay == main_of`.
  - `sma824_shapes_keep_reasoning_beside_their_tool_use`: the `request.rs:1166`, `1191` and `1211` shapes, with `block(0, "SIG_FAKE_1")` and `tool_pos(1, <id>)` added to the assistant item that holds the tool use: the result is `main_of` with one `reasoning_text` block inserted just before that tool use, and no other change.
  - `group_without_own_calls_in_joined_message_is_stripped` (the challenger case `[user, A{r_a, t1}, B{text}]`): `[user, A[block(0,"SIG_FAKE_1"), tool_pos(1,"t1")], B[Text "answer"]]` (call `t1` is gone): `replay == main_of` (one assistant message `[text "answer"]`).
  - `strip_loop_over_two_failing_sources`: two reasoning-only items that each fail, and one source that passes: the passing source keeps its reasoning; the two others build as `main`.
  - `two_groups_in_one_wire_message_keep_their_own_order` (Review Focus 1): source A `[Text "a", block(0), text_pos(1,1), tool_pos(2,"t1")]` + call `t1`; then source B `[Text "b", block(0), text_pos(1,1), tool_pos(2,"t2")]` + call `t2` with no result between, then results and a user: one assistant message `[reasoning A, text "a", tool_use t1, reasoning B, text "b", tool_use t2]`; the keys of B (0, 1, 2) do not move a block of A.
  - `tool_choice_none_after_tool_round_keeps_blocks_and_keys` (Review Focus 3): a thinking cfg (`Adaptive`), `ToolChoice::None`, the `blocks_go_back_in_response_order` history, `build_request(.., OutputPath::Native)`: the wire assistant content holds the `reasoningContent` block first; `additionalModelRequestFields` holds `tool_choice == {"type":"none"}` and `thinking`.
  - `snap_replayed_reasoning_blocks` and `snap_replayed_redacted_blocks`: `insta::assert_json_snapshot!(to_wire_json(&build_request(&thinking_cfg, &req, OutputPath::Native)?))`.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock replay_tests` . Expected: FAIL (no `items_to_messages_with_replay`).
- [ ] **Implement** the algorithm. Keep the `items_to_messages` rustdoc and add one for `items_to_messages_with_replay` that names the keep rule and the strip loop.
- [ ] **Run** `INSTA_UPDATE=always cargo test -p paigasus-helikon-providers-bedrock` , read the new `.snap` files (fake values only), then `cargo test -p paigasus-helikon-providers-bedrock` . Expected: PASS; no existing snapshot changed; all `request.rs` tests pass unchanged.
- [ ] **Commit:** `git add` `request.rs`, `mod.rs`, `replay_tests.rs` and the new snapshot files by name, then `git commit -m "fix(providers): SMA-846 send claude reasoning blocks back on bedrock" -m "The blocks add input tokens: about 50 for each round on Sonnet 5.5, 110 to 160 on Haiku 4.5, about 300 with the interleaved beta."` (the spec asks the commit body to state the cost).

---

### Task 8: SMA-854 text pieces with the blank-piece rule

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/request.rs` (new `split_plan`, `text_pieces`, `expand_pieces`; the source build of Task 7)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/replay_tests.rs`

**Interfaces:**
- Consumes: `WireBlock.pieces`, `SortKey`, `Slot`, the source build (Task 7).
- Produces (private): `enum SplitRefusal { NotIncreasing, IndexCollision, SumMismatch, NotCharBoundary, BlankPiece }`; `fn split_plan(text: &str, positions: &[(u32, u64)], other_indexes: &[u32]) -> Result<Vec<(u32, Range<usize>)>, SplitRefusal>`; `fn text_pieces(content: &[ContentPart], positions: &[(u32, u64)], other_indexes: &[u32]) -> Option<Vec<(SortKey, String)>>`; `fn expand_pieces(content: &mut Vec<WireBlock>)`.

**Rules** (port `providers-anthropic/src/translate/request.rs:592-618, 732-983`, with these Bedrock changes):

- `bytes` is never missing, so there is no `MissingBytes`.
- Pieces exist only for a source with a valid `Block` part and two or more `Text` positions, and only when the item has exactly one non-empty `Text` part.
- After `split_plan` succeeds, a blank piece (empty or whitespace-only, `is_blank`) joins the next non-blank piece when no reasoning block lies between them, else the previous one under the same condition; it keeps that piece's key. A text position of zero bytes gives no piece. When neither exists, `BlankPiece`: the message is not splittable and sends one joined text block. (Anthropic drops an empty piece and keeps a whitespace piece; Bedrock never sends either alone. Revised after the local CodeRabbit review.)
- A blank joined text has no text block, so no carrier and no pieces (as `main`).
- The carrier is the text block. `expand_pieces` runs in `finish_pass` step (2), only for a block that still has its slot: it replaces the text block with one `ContentBlock::Text` for each piece, each with `Slot { key: piece_key, ..slot }`. A block with no slot keeps one joined block.
- The debug lines hold the reason, the count of positions and the byte length only.

Steps:

- [ ] **Write the failing tests** in `replay_tests.rs` (and `split_plan` unit tests in `request.rs`):
  - `two_text_blocks_split_around_reasoning`: `[Text "A{}B", text_pos(0,3), block(1,"SIG_FAKE_1"), text_pos(2,1)]` (bytes 3 and 1): content `[text "A{}", reasoning, text "B"]` (keys 0, 1, 2).
  - `sum_mismatch_sends_one_joined_block`: bytes 2 and 1 for `"A{}B"`: content `[text "A{}B", reasoning]` (one joined block with the key 0 of the first position, so it sorts before the block at 1).
  - `cut_inside_a_char_sends_one_joined_block`: `"ä"` (2 bytes) with bytes 1 and 1: content `[text "ä", reasoning]` (one joined block).
  - `blank_piece_sends_one_joined_block`: `"Hi\n\n"` with bytes 2 and 2 (second piece `"\n\n"`): content `[text "Hi\n\n", reasoning]` (one joined block).
  - `empty_piece_sends_one_joined_block`: bytes 0 and 2 for `"Hi"`: content `[text "Hi", reasoning]` (one joined block).
  - `whitespace_text_between_reasoning_and_tool_use_is_not_sent` (Review Focus 5): `[Text "\n\n", block(0,"SIG_FAKE_1"), text_pos(1,2), tool_pos(2,"t1")]` + call `t1` + result + user: content `[reasoning, tool_use t1]`; no text block.
  - `split_needs_one_text_part`: two non-empty `Text` parts: two text blocks, no split.
  - `no_block_no_split`: the two-text history without the `Block` part: `replay == main_of`.
  - `split_plan` units: `NotIncreasing` (indexes 2 then 1), `IndexCollision` (text index equals the block index), `SumMismatch`, `NotCharBoundary`, `BlankPiece`.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock -- replay_tests split_plan` . Expected: FAIL.
- [ ] **Implement** the rules.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock` . Expected: PASS.
- [ ] **Commit:** `git add crates/paigasus-helikon-providers-bedrock/src/translate/request.rs crates/paigasus-helikon-providers-bedrock/src/translate/replay_tests.rs` then `git commit -m "fix(providers): SMA-846 keep the bedrock text blocks around reasoning apart"`.

---

### Task 9: Round-trip and session round-trip tests

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/replay_tests.rs`

**Interfaces:**
- Consumes: `StreamTranslator::keep_reasoning` and the stream test helpers' shapes (Task 5; copy the SDK event builders into `replay_tests.rs` as private helpers), `build_request`, `to_wire_json`, `ModelTurnAccumulator`, `SessionRecorder`, `AgentEvent`, `paigasus_helikon_core::project`.
- Produces: helpers `fn events_of(sdk: Vec<ConverseStreamOutput>) -> Vec<ModelEvent>` (`StreamTranslator::new(false).keep_reasoning(true)`, unwrap each event); `fn items_of(events: &[ModelEvent]) -> Vec<Item>` (`ModelTurnAccumulator::new("root")`, `observe`, `finish()`); `fn turn2_wire(items: &[Item]) -> Value` (`[user q] + items + one ToolResult for each ToolCall + user "next"`, `thinking_cfg("us.anthropic.claude-sonnet-5-5")`, `build_request(.., OutputPath::Native)`, `to_wire_json`); `fn session_messages(items: &[Item]) -> Vec<Item>` (copy of `providers-anthropic/src/translate/mod.rs:1411-1431`).

Steps:

- [ ] **Write the tests** (they fail only if Tasks 5 to 8 have a gap; a test that passes at once is accepted here, because this task checks the joined pipeline):
  - `sonnet_shape_round_trip`: the Task 5 Sonnet events: the turn-2 assistant content is `[reasoningContent {text "", signature "SIG_FAKE_1"}, text "Hi", toolUse t1]`.
  - `haiku_shape_round_trip`: many reasoning text deltas: the `reasoningText.text` equals the joined text.
  - `redacted_round_trip`: three redacted blocks and a `toolUse`: three `redactedContent` blocks with `RkFLRV9SRURBQ1RFRF8x` in index order, then `toolUse`.
  - `interleaved_round_trip`: reasoning 0, `toolUse` 1, reasoning 2, `toolUse` 3: content in that order.
  - `two_text_blocks_round_trip`: text 0 `"A{}"`, reasoning 1, text 2 `"B"`, `toolUse` 3: `[text "A{}", reasoning, text "B", toolUse]`.
  - `length_finish_after_reasoning_builds_as_main` (Review Focus 4): reasoning 0 with a signature and stop, then `message_stop(MaxTokens)`: `items_of` gives one `AssistantMessage` with only provider data; a turn 2 `[user q, that item, user "go on"]` gives the same `messages` as `main_of`.
  - `disabled_handle_round_trip_equals_main`: the Sonnet items with `make_cfg` (no setting): equal to the wire of the items with the bedrock parts removed.
  - `session_projection_round_trip`: for the Sonnet, interleaved and two-text items, the assistant content of `turn2_wire(session_messages(items))` equals the one of `turn2_wire(items)`, and it holds a `reasoningContent` block.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock replay_tests` . Expected: PASS. If a test fails, fix the owning task's code in this task and say so in the commit body.
- [ ] **Commit:** `git add crates/paigasus-helikon-providers-bedrock/src/translate/replay_tests.rs` (and any fixed source file by name), then `git commit -m "test(providers): SMA-846 round trip bedrock reasoning through the accumulator and a session"`.

---

### Task 10: Live tests in `src/` (`#[cfg(test)]`, `#[ignore]`)

**Files:**
- Create: `crates/paigasus-helikon-providers-bedrock/src/live_round_trip.rs`
- Modify: `crates/paigasus-helikon-providers-bedrock/src/lib.rs` (`#[cfg(test)] mod live_round_trip;`)

**Interfaces:**
- Consumes: `BedrockModel::converse`, the new builder methods, `build_request`, `BedrockModel.config` and `.policy`, `from_part`, `BedrockData`, `ReasoningBlock`, `PreparedConverse.messages`.
- Produces (model the file on `crates/paigasus-helikon-providers-anthropic/src/live_round_trip.rs`):
  - Env vars: `BEDROCK_LIVE_SONNET_MODEL_ID` (example `us.anthropic.claude-sonnet-5-5`) and `BEDROCK_LIVE_HAIKU_MODEL_ID` (example `us.anthropic.claude-haiku-4-5-20251001-v1:0`). AWS credentials come from the default chain (`AWS_PROFILE`, `AWS_DEFAULT_REGION`). A test whose variable is not set prints `skipped: set <VAR>` and returns.
  - `async fn make_model(id: &str, thinking: ExtendedThinking, effort: Option<Effort>, beta: Option<&str>) -> BedrockModel` with `.max_output_tokens_default(8000)` (above the 2048 budget; the probe value) and `aws_config::defaults(BehaviorVersion::v2026_11_17()).load().await`.
  - `async fn first_turn(model, req, label) -> ModelTurn`: up to 3 tries until the turn has a `ToolCall` and a `Block` part; else `panic!("turn 1 had no tool call and reasoning block after 3 tries ({label})")`.
  - `fn signatures_in_request(p: &PreparedConverse) -> Vec<String>` and `fn redacted_in_request(p) -> usize` (read the SDK `ContentBlock::ReasoningContent` values; never print them).
  - Constants: the probe's prompt and the two tools `lookup_order` / `lookup_customer`; `REDACT_TRIGGER` (the string at `docs/superpowers/probes/2026-11-29-sma-846-bedrock-reasoning-probe.py:27`); `INTERLEAVED_BETA = "interleaved-thinking-2025-05-14"`.
- Every assertion message holds lengths, counts and booleans only.

Steps:

- [ ] **Write the five tests** (`#[tokio::test] #[ignore]`):
  1. `live_sonnet_adaptive_round_trip`: Sonnet, `Adaptive` + `Effort::Max`. Turn 2 request (`build_request(&model.config, &req2, model.policy.path())`) holds every turn-1 signature; turn 2 ends with `Finish` and no error.
  2. `live_haiku_interleaved_thinks_after_tool_result`: Haiku, `Enabled { budget_tokens: 2048 }` + `INTERLEAVED_BETA`, the two-step task. Turn 2 has a `Block` part again. Failure message: `"turn 2 has no reasoning block; this can be the model's choice (3 of 3 in the probe); a failure of this test alone does not block a merge"`.
  3. `live_haiku_redacted_round_trip`: Haiku, `Enabled { budget_tokens: 2048 }`, the prompt with `REDACT_TRIGGER`. `redacted_in_request(turn 2)` equals the count of turn-1 redacted blocks (at least 1); turn 2 has no error.
  4. `live_agent_loop_sends_signature`: an `LlmAgent` with a real `lookup_order` tool and a `RecordingModel` wrapper (records each `ModelRequest`, delegates to `BedrockModel`); Sonnet `Adaptive` + `Max`. The second recorded request, translated with `build_request`, holds a turn-1 signature; the run completes.
  5. `live_haiku_thinking_with_json_schema`: Haiku, `Enabled { budget_tokens: 2048 }`, `ResponseFormat::JsonSchema`, no tools. The prepared request has `output_config.is_some()` (native `outputConfig`) and no `toolConfig`; the answer text parses as JSON.
- [ ] **Run** `cargo test -p paigasus-helikon-providers-bedrock live_round_trip` . Expected: PASS with 5 ignored (compiles; nothing runs).
- [ ] **Run** `cargo clippy -p paigasus-helikon-providers-bedrock --all-targets -- -D warnings` . Expected: clean.
- [ ] **Commit:** `git add crates/paigasus-helikon-providers-bedrock/src/live_round_trip.rs crates/paigasus-helikon-providers-bedrock/src/lib.rs` then `git commit -m "test(providers): SMA-846 add ignored live tests for the bedrock reasoning round trip"`. The live run is in Task 12.

---

### Task 11: Docs: crate rustdoc, README, mdBook, conformance reason

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/lib.rs` (crate rustdoc: a "Reasoning" section)
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md` (replace line 128; add a `## Reasoning (Claude)` section after `### Provider tool types`)
- Modify: `docs/book/src/concepts/model-providers.md` (Bedrock section, after line 159 block; a paragraph list like the Anthropic one at 147-157)
- Modify: `docs/book/src/concepts/core-primitives.md:37` (add "The Bedrock crate exports `PROVIDER_DATA_KEY` (`"bedrock"`).")
- Modify: `docs/book/src/concepts/sessions.md:276` (Bedrock reasoning blocks add input tokens; the redacted estimate is much too high)
- Modify: `docs/book/src/concepts/agent-loop.md:77` (the provider-data-only message also on Bedrock Sonnet 5.5 with thinking)
- Modify: `tests/provider-stream-conformance/tests/conformance.rs:348-349` (the reason comment)

**Interfaces:** none (docs only). Use the names from Tasks 1-10 exactly: `ExtendedThinking::{Disabled, Enabled { budget_tokens }, Adaptive}`, `Effort`, `anthropic_beta`, `BuildError::NotAnthropicFamily`, `BuildError::ThinkingBudgetNotBelowMaxTokens`, `PROVIDER_DATA_KEY` (`"bedrock"`).

Steps:

- [ ] **Write the README section** with these facts (Simplified Technical English, short sentences):
  - Without a setting, Claude on Bedrock does not think. The settings and their keys in `additionalModelRequestFields`.
  - Probed combinations: Sonnet 5.5: `Adaptive` and effort (`Enabled` gives HTTP 400); Sonnet 4.6 and Opus 4.6: `Adaptive`; Haiku 4.5: `Enabled`, no effort. Another combination gives the API error unchanged.
  - `Adaptive` sends `block_binding` (`drop_block`) and the beta `thinking-binding-controls-2026-08-01`.
  - The interleaved beta: on Sonnet 5.5, `Adaptive` + `Effort::Max` gives reasoning in turn 1; reasoning after a tool result was seen only on Haiku 4.5 with `anthropic_beta("interleaved-thinking-2025-05-14")`.
  - The round trip: blocks go back unchanged with `Enabled` or `Adaptive`; blocks work across `us.*` / `global.*` inference profiles and across models (probe).
  - Forced choice: with thinking on, the handle uses the native path from the first request; `ToolChoice::Required` and `ToolChoice::Tool` are omitted with a notice; `ResponseFormat::JsonObject` degrades to text; the two conflict errors do not apply.
  - `maxTokens`: `max_output_tokens_default` must be greater than `budget_tokens` (build error); with no `maxTokens` the request works; a small per-request value gives the API error.
  - Cost: about 50 input tokens for each round on Sonnet 5.5, 110 to 160 on Haiku 4.5, about 300 with the interleaved beta; 34 redacted blocks cost about 140 billed tokens, but the session estimate counts about 4,000.
  - Recovery and privacy: if Bedrock rejects a block, each later request fails; remove every part with `provider == PROVIDER_DATA_KEY`. The reasoning text is stored two times. Data under `"anthropic"` is not sent to Bedrock, and the reverse.
- [ ] **Write the book edits** as listed in **Files**. In `model-providers.md`, mirror the Anthropic list (147-157) with the Bedrock facts above, in fewer lines.
- [ ] **Update the conformance comment** to: `// Declined — the scenario serves an anthropic thinking block. Bedrock reasoning blocks are covered by the crate's stream and replay tests; the repo holds no captured Bedrock reasoning stream.` Do not add a scenario: the probe's raw captures are not in the repo, so the provenance rule (`CONTRIBUTING.md` → "Wire-format fixtures") cannot be met.
- [ ] **Run** `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --no-deps`, `npx markdownlint-cli2` and `mdbook build docs/book` . Expected: all clean.
- [ ] **Commit:** `git add` the seven files by name, then `git commit -m "docs(providers): SMA-846 document the bedrock reasoning settings and round trip"`.

---

### Task 12: Final verification

**Files:** none changed, unless a gate fails (then fix in the owning file and commit with the owning task's type).

Steps:

- [ ] **Run every CI gate** (from the repo root, in the worktree). Expected: each passes.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo build -p paigasus-helikon-providers-bedrock --no-default-features
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
DOC_COVERAGE_THRESHOLD=80 NIGHTLY_CHANNEL=nightly-2026-05-01 bash scripts/check-doc-coverage.sh
npx markdownlint-cli2
bash scripts/check-markdownlint-config.sh
mdbook build docs/book
bash scripts/check-breaking-cascade.sh
```

- [ ] **Check the credentials** for the live run: `aws sts get-caller-identity --profile maip-dev-admin`. If it fails, stop and ask the user to run `aws sso login --sso-session work`. Do not continue without valid credentials.
- [ ] **Run the live tests:**

```bash
AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 \
  BEDROCK_LIVE_SONNET_MODEL_ID=us.anthropic.claude-sonnet-5-5 \
  BEDROCK_LIVE_HAIKU_MODEL_ID=us.anthropic.claude-haiku-4-5-20251001-v1:0 \
  cargo test -p paigasus-helikon-providers-bedrock live_round_trip -- --ignored --nocapture
```

  Expected: 5 passed. `live_haiku_interleaved_thinks_after_tool_result` alone may fail (model choice); report it, do not hide it. Never report a live test as passed without a real run, and never report a skipped test as passed. Check that the output holds no signature and no redacted bytes.
- [ ] **Self-check against the spec:** Goals 1-5 and the anti-goals; `git diff main --stat` touches only the files in this plan; `git status` shows no `.env`, `.claude/` or `__pycache__` file staged.
- [ ] **Report** each gate result and the live result with the counts. The PR body (Stage 6) states the token cost and the rollback note of the spec ("Docs and release").
