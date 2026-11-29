# SMA-877 Nova 1 tool-name map-back Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On Bedrock Nova 1 models, a tool call whose name comes back without its leading underscores gets its declared name again, and a tool set that the stripping makes ambiguous fails at request build.

**Architecture:** A model-ID predicate in `family.rs` selects Nova 1. One constructor, `ToolNameRestore::for_request`, checks collisions and builds a stripped→declared map on the forced-tool path of `build_request`. The map travels in `PreparedConverse` → `Sent` → `StreamTranslator`, which applies it after the synthesized exact-match check.

**Tech Stack:** Rust (MSRV 1.94), `aws-sdk-bedrockruntime`, `tokio`, `insta`, the `provider-stream-conformance` test crate.

**Spec:** `docs/superpowers/specs/2026-11-29-sma-877-nova-1-leading-underscore-tool-names-design.md`

## Global Constraints

- Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-877`. Use absolute paths under it. Do not run `git checkout`, `git switch`, `git reset`, `git stash` or any command that moves HEAD or a branch.
- Work synchronously in the foreground. Do not end until each command has a terminal status.
- Commit format: `<type>(<scope>): SMA-877 <lowercase message>`. Scopes: `providers` for the Bedrock crate, `test` or `providers` for the conformance crate, `docs` for docs. End each commit message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Stage explicit paths only (never `git add -A`).
- Run `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings` before each commit.
- No hand-bumped version, no CHANGELOG edit.
- No change to `to_wire_json` output: no insta snapshot may change. If `cargo insta` reports a pending snapshot, stop and report.
- The wire request keeps the declared tool names unchanged everywhere.
- The synthesized exact-match check in the translator runs before the map.
- New text (docs, comments, error messages) uses ASD-STE100 Simplified Technical English.
- Bedrock crate path: `crates/paigasus-helikon-providers-bedrock` (below: `BR/`). Conformance crate: `tests/provider-stream-conformance` (below: `CF/`).

## Review Focus

1. A user tool `_paigasus_structured_output` with `ResponseFormat::JsonSchema` on Nova 1: must still give text and `Finish { Stop }` (as on `main`). Test in Task 5.
2. A zero-argument tool `_get_time` on Nova 1 (no input delta): the name comes out on the block-stop path and on the finish safety net. Test in Task 5.
3. An opaque ARN with `.family(AmazonNova)`: no map and no collision error. Test in Task 4.
4. `ToolChoice::None` with a tool history on Nova 1 and colliding tool names: no collision error (no tools are sent). Test in Task 4.
5. The native fallback path (Anthropic): the `Sent` value carries the map of the request that was actually sent (empty). Test in Task 6.

---

### Task 1: Commit the Nova Pro captures with guard tests

**Files:**
- Create: `CF/fixtures/bedrock/nova_pro_underscore_tool.raw`, `.request.json` (from capture 24)
- Create: `CF/fixtures/bedrock/nova_pro_double_underscore_tool.raw`, `.request.json` (from capture 25)
- Modify: `CF/tests/conformance.rs` (in `mod bedrock`, next to `NOVA_PRO_SO_EVENTS` at ~line 280 and its guard test at ~line 866)

**Interfaces:**
- Produces: `const NOVA_PRO_UNDERSCORE_EVENTS: [(&str, &str); N]`, `NOVA_PRO_UNDERSCORE_RAW`, `NOVA_PRO_UNDERSCORE_REQUEST`, and the same three for `NOVA_PRO_DOUBLE_UNDERSCORE_*`. Task 6 uses them.

- [ ] **Step 1: Copy the captures.** Source dir: `/private/tmp/claude-501/-Users-smaschek-dev-paigasus-paigasus-helikon/763a2291-155a-4289-a9a1-6d931dcd8e26/scratchpad/sma876/out/`. Files `24_eu.amazon.nova-pro-v1_0_x_tool_u_1.raw` / `.request.json` → `nova_pro_underscore_tool.*`; `25_eu.amazon.nova-pro-v1_0_a_u_1.raw` / `.request.json` → `nova_pro_double_underscore_tool.*`. Use `cp -p`. Record for each `.raw`: size (`stat -f %z`), SHA-256 (`shasum -a 256`), and mtime in UTC (`stat -f %Sm -t %Y-%m-%dT%H:%M:%SZ` with `TZ=UTC`). If the source dir is gone, stop and report.
- [ ] **Step 2: Check for secrets.** Decode the frames (`LC_ALL=C tr -c '[:print:]' '\n' < file`) and the request JSON. Expected: only `p` padding, a random `toolUseId`, the tool name, the input, usage, latency. No account ID, ARN, key or token. If anything else is present, stop and report.
- [ ] **Step 3: Write the tables and guard tests.** Copy each payload byte for byte (keep `"p"`). Capture 24 holds `"name":"x_tool"` and input `{"city":"Paris","population":2148271}`. Capture 25 holds `"name":"a__"`. Guard tests, in the pattern of `nova_pro_structured_output_events_are_the_capture_frames`:
  - `nova_pro_underscore_tool_events_are_the_capture_frames`: `decode_frames(NOVA_PRO_UNDERSCORE_RAW) == table`, and the length assertion.
  - `nova_pro_double_underscore_tool_events_are_the_capture_frames`: the same for capture 25.
  - Doc comments record: CAPTURED, Bedrock Runtime `converse-stream`, profile `eu.amazon.nova-pro-v1:0`, region `eu-central-1`, date and UTC time, size, SHA-256, the request file name, the finding (`_x_tool` → `x_tool`; `__a__` → `a__`), that the probe request is not the provider request (tool description `Return the answer.`, no Nova schema rewrite, no inference config), and `.raw` file: Removed: nothing. Added: nothing. Changed: nothing.
- [ ] **Step 4: Run.** `cargo test -p provider-stream-conformance --all-features _events_are_the_capture_frames` (use the package name from `CF/Cargo.toml`). Expected: the new tests PASS.
- [ ] **Step 5: Commit.** `test(providers): SMA-877 add the nova pro leading-underscore tool captures`. Note: `.gitattributes` marks `fixtures/bedrock/**` as binary; this is expected.

### Task 2: The Nova 1 predicate

**Files:**
- Modify: `BR/src/family.rs` (next to `rejects_forced_tool_choice`, ~line 147; tests in `mod tests`)

**Interfaces:**
- Produces: `pub(crate) fn strips_leading_underscores(model_id: &str) -> bool`

- [ ] **Step 1: Write the failing test** `strips_leading_underscores_matches_only_nova_1`:
  - true: `amazon.nova-pro-v1:0`, `eu.amazon.nova-lite-v1:0`, `us.amazon.nova-micro-v1:0`, `apac.amazon.nova-pro-v1:0`, `us-gov.amazon.nova-pro-v1:0`, `us.amazon.nova-premier-v1:0`, `amazon.nova-pro-v1:0:300k`, `amazon.nova-lite-v1:0:24k`, `amazon.nova-micro-v1:0:128k`, `amazon.nova-premier-v1:0:1000k`, `EU.Amazon.Nova-Pro-V1:0`, `arn:aws:bedrock:eu-central-1::foundation-model/amazon.nova-pro-v1:0`.
  - false: `amazon.nova-2-lite-v1:0`, `global.amazon.nova-2-lite-v1:0`, `amazon.nova-sonic-v1:0`, `amazon.nova-canvas-v1:0`, `amazon.nova-pro-v2:0`, `amazon.titan-text-express-v1`, `eu.anthropic.claude-sonnet-4-6`, `arn:aws:bedrock:us-east-1:123456789012:default-prompt-router/amazon.nova:1`, `arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/a1b2c3d4e5f6`, `""`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-bedrock strips_leading_underscores`. Expected: FAIL (function not defined).
- [ ] **Step 3: Implement.** Return false unless `ModelFamily::from_model_id(model_id) == AmazonNova`. Lowercase, take `resource_id`, then the text after the `amazon.` segment (skip one leading segment if the first is not `amazon`). True when it starts with one of `nova-pro-v1`, `nova-lite-v1`, `nova-micro-v1`, `nova-premier-v1`. Doc comment: Nova Pro, Lite, Micro and Premier (v1) remove all leading underscores from a tool name in a tool call (SMA-877 probe; Premier not tested). Reads only the model ID; an opaque ARN gives false.
- [ ] **Step 4: Run** the test. Expected: PASS.
- [ ] **Step 5: Commit.** `fix(providers): SMA-877 detect the nova 1 models that strip leading underscores`.

### Task 3: `ToolNameRestore`

**Files:**
- Create: `BR/src/translate/tool_names.rs`
- Modify: `BR/src/translate/mod.rs` (add `pub(crate) mod tool_names;` next to the other `mod` lines)

**Interfaces:**
- Consumes: `crate::family::strips_leading_underscores`.
- Produces:
  ```rust
  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub(crate) struct ToolNameRestore { /* HashMap<String, String>: stripped -> declared */ }
  impl ToolNameRestore {
      pub(crate) fn for_request<'a>(model_id: &str, names: impl IntoIterator<Item = &'a str>) -> Result<Self, ModelError>;
      pub(crate) fn restore(&self, returned: &str) -> Option<&str>;
      pub(crate) fn is_empty(&self) -> bool;
      #[cfg(test)] pub(crate) fn from_pairs(pairs: &[(&str, &str)]) -> Self; // stripped, declared
  }
  ```

- [ ] **Step 1: Write the failing tests** in the module's `mod tests`:
  - `nova_1_maps_a_leading_underscore_name`: `for_request("eu.amazon.nova-pro-v1:0", ["_x_tool", "plain"])` → `restore("x_tool") == Some("_x_tool")`, `restore("plain") == None`, `restore("_x_tool") == None`.
  - `all_leading_underscores_are_removed_and_trailing_ones_kept`: names `["__a__"]` → `restore("a__") == Some("__a__")`, `restore("_a__") == None`.
  - `collision_names_both_tools_and_the_cause`: names `["x", "_x"]` on Nova Pro → `Err`; message contains `'x'`, `'_x'` and `leading underscores`.
  - `collision_between_two_underscore_forms`: `["_x", "__x"]` → `Err` naming both.
  - `three_colliding_names_give_the_first_pair`: `["a", "_b", "_a", "__a"]` → message names `'a'` and `'_a'`, not `'__a'`.
  - `equal_declared_names_are_not_a_collision`: `["_x", "_x"]` → `Ok`.
  - `not_nova_1_gives_an_empty_map_and_no_error`: `["x", "_x"]` on `global.amazon.nova-2-lite-v1:0`, on `eu.anthropic.claude-sonnet-4-6` and on an opaque application-inference-profile ARN → `Ok(r)` with `r.is_empty()`.
  - `only_underscores_name_maps_from_empty`: `["_"]` → `restore("") == Some("_")`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-bedrock tool_names`. Expected: FAIL (does not compile).
- [ ] **Step 3: Implement.** Stripped form: `name.trim_start_matches('_')`. Iterate names in request order; keep a map stripped → first declared name seen. When a stripped form is already present with a different declared name, return the error with that pair (earlier name first). Error text (exact):
  `"tool names '{a}' and '{b}' are equal without their leading underscores. Nova 1 models remove leading underscores from tool names, so the model cannot tell these tools apart. Rename one of the tools."`
  After the check, keep only entries whose declared name starts with `_`.
- [ ] **Step 4: Run** the tests. Expected: PASS.
- [ ] **Step 5: Commit.** `fix(providers): SMA-877 add the nova 1 tool-name restore map`.

### Task 4: Build the map on the forced-tool path

**Files:**
- Modify: `BR/src/translate/mod.rs` — `PreparedConverse` (~line 36), `build_request` forced path (~line 259 and the `Ok(PreparedConverse { .. })` at ~line 333), the `ToolChoice::None` early return (~line 242).
- Modify: `BR/src/translate/native.rs` (~line 159) — `PreparedConverse` literal.
- Modify: `BR/src/model.rs` (`plain_prepared`, ~line 567) and any other `PreparedConverse { .. }` literal that the compiler names.
- Test: `BR/src/translate/mod.rs` `mod tests`.

**Interfaces:**
- Consumes: `ToolNameRestore::for_request`.
- Produces: field `pub(crate) tool_names: ToolNameRestore` on `PreparedConverse`. Doc: "Maps a tool name that a Nova 1 model returned without its leading underscores back to the declared name. Empty on every other path."

- [ ] **Step 1: Write the failing tests** (use `make_cfg`, `build`, `to_wire_json` as the existing tests do):
  - `nova_1_collision_fails_at_build`: `make_cfg("eu.amazon.nova-pro-v1:0")`, tools `x` and `_x` → `Err`, message contains `leading underscores`.
  - `nova_2_and_claude_accept_the_same_tool_set`: the same tools on `global.amazon.nova-2-lite-v1:0` and `eu.anthropic.claude-haiku-4-5-20251001-v1:0` → `Ok`, `tool_names.is_empty()`.
  - `nova_1_sends_the_declared_name_and_keeps_a_map`: tool `_x_tool` on Nova Pro → wire `toolConfig.tools[0].toolSpec.name == "_x_tool"`, `p.tool_names.restore("x_tool") == Some("_x_tool")`.
  - `nova_1_tool_choice_tool_name_is_unchanged`: tool `_x_tool`, `ToolChoice::Tool { name: "_x_tool" }` → wire `toolConfig.toolChoice.tool.name == "_x_tool"`.
  - `family_override_does_not_change_nova_1_detection`: a `Config` for `amazon.nova-pro-v1:0` with family `Mistral` (use the builder's offline config with `.family(...)`, or set `cfg.family`) and tools `x`, `_x` → `Err`.
  - `opaque_arn_with_nova_override_gets_no_map` (Review Focus 3): opaque application-inference-profile ARN with family `AmazonNova`, tools `x`, `_x` → `Ok`, `tool_names.is_empty()`.
  - `tool_choice_none_with_history_skips_the_collision_check` (Review Focus 4): Nova Pro, tools `x`, `_x`, `ToolChoice::None`, a history with a tool call and a tool result → `Ok`, `tool_names.is_empty()`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-bedrock --all-features translate::tests::nova_1 translate::tests::family_override translate::tests::opaque_arn translate::tests::tool_choice_none_with_history translate::tests::nova_2`. Expected: FAIL.
- [ ] **Step 3: Implement.** Add the field. In `build_request`, right after `partition_tools` on the forced path: `let tool_names = ToolNameRestore::for_request(&cfg.model_id, req.tools.iter().map(|t| t.name.as_str()))?;` and set it in the returned `PreparedConverse`. Every other `PreparedConverse` literal sets `tool_names: ToolNameRestore::default()`. Do not touch `to_wire_json`.
- [ ] **Step 4: Run** the new tests, then `cargo test -p paigasus-helikon-providers-bedrock --all-features`. Expected: all PASS, no pending insta snapshot.
- [ ] **Step 5: Commit.** `fix(providers): SMA-877 reject nova 1 tool names that collide without leading underscores`.

### Task 5: Apply the map in the stream translator

**Files:**
- Modify: `BR/src/stream.rs` — struct field (~line 80), builder method next to `forbid_tool_calls` (~line 129), the `ContentBlockStart::ToolUse` arm (~line 167), the struct doc.
- Test: `BR/src/stream.rs` `mod tests` (use the helpers `tool_use_start`, `tool_delta`, `content_block_stop`, `message_stop`, `metadata`).

**Interfaces:**
- Consumes: `ToolNameRestore` (`restore`, `from_pairs`).
- Produces: `pub(crate) fn tool_names(mut self, map: ToolNameRestore) -> Self` on `StreamTranslator`.

- [ ] **Step 1: Write the failing tests:**
  - `mapped_name_comes_out_as_the_declared_name`: map `{x_tool → _x_tool}`; events start(0,"x_tool"), delta(0,`{"a":1}`), stop(0), message_stop(ToolUse), metadata → a `ToolCallDelta` with `name == Some("_x_tool")` and `Finish { ToolCalls }`.
  - `empty_map_keeps_the_returned_name`: no map, returned `x_tool` → name `x_tool`.
  - `an_exact_declared_name_is_not_mapped`: map `{x_tool → _x_tool}`, returned `_x_tool` → name `_x_tool`.
  - `mapped_zero_argument_tool_on_block_stop` (Review Focus 2): map `{get_time → _get_time}`; start, content_block_stop, message_stop, metadata (no delta) → one `ToolCallDelta` named `_get_time`.
  - `mapped_zero_argument_tool_on_the_finish_safety_net` (Review Focus 2): the same with no content_block_stop → the name `_get_time` comes out before `Finish`.
  - `synthesized_name_wins_over_the_map` (Review Focus 1): `StreamTranslator::new(true)`, map `{paigasus_structured_output → _paigasus_structured_output}`, returned `SYNTHESIZED_TOOL_NAME` with deltas `{"a":` and `1}` → only `TokenDelta`s (`{"a":1}`), no `ToolCallDelta`, `Finish { Stop }`.
  - `synthesis_error_names_the_declared_tool`: `new(true)`, map `{x → _x}`, returned `x`, message_stop(ToolUse) → `Err` whose text contains `'_x'`.
  - Leave `a_renamed_synthesized_tool_is_a_real_tool_and_the_error_names_it` unchanged.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-bedrock stream::tests`. Expected: the new tests FAIL.
- [ ] **Step 3: Implement.** Field `tool_names: ToolNameRestore`. In the arm: compute `synthesized` from the returned name exactly as today. If not synthesized and `self.tool_names.restore(&name)` is `Some(declared)`, emit `tracing::debug!(target: "paigasus::bedrock::stream", returned = %name, declared = %declared, "restored a tool name that the model returned without its leading underscores")` and set `name = declared.to_owned()`. Then the existing `forbid_tool_calls` / real-tool branch and the `BlockState::ToolUse` insert use the restored name. Add one sentence to the struct doc about the map.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-providers-bedrock --all-features`. Expected: all PASS.
- [ ] **Step 5: Commit.** `fix(providers): SMA-877 restore nova 1 tool names in the stream translator`.

### Task 6: Pass the map from the sent request to the translator

**Files:**
- Modify: `BR/src/fallback.rs` — `Sent` (~line 33), both `Ok(Sent { .. })` sites (~lines 71, 102); tests in its `mod tests`.
- Modify: `BR/src/model.rs` — `invoke` (~line 124-139).
- Modify: `CF/tests/conformance.rs` — replay tests next to `nova_pro_structured_output_ends_with_stop_and_json_text`.

**Interfaces:**
- Consumes: `PreparedConverse.tool_names`, `StreamTranslator::tool_names`, Task 1 constants, `build_model_against_id`.
- Produces: field `pub(crate) tool_names: ToolNameRestore` on `Sent<T>`.

- [ ] **Step 1: Write the failing tests:**
  - `fallback.rs`: `sent_carries_the_tool_names_of_the_first_request`: drive with a first request whose `tool_names` is `from_pairs(&[("x", "_x")])` and a send that succeeds → `sent.tool_names.restore("x") == Some("_x")`.
  - `fallback.rs` (Review Focus 5): `fallback_sent_carries_the_tool_names_of_the_native_request`: first request with a non-empty map is rejected (`rejected()`), the rebuild returns a request with an empty map → `sent.tool_names.is_empty()`.
  - `conformance.rs`: `nova_pro_underscore_tool_call_keeps_the_declared_name`: serve `NOVA_PRO_UNDERSCORE_EVENTS` (as the SMA-876 test serves its table), model `eu.amazon.nova-pro-v1:0`, one tool `_x_tool` with the schema from `NOVA_PRO_UNDERSCORE_REQUEST`, `ToolChoice::Tool { name: "_x_tool" }` → no stream error; the `ToolCallDelta` names join to `_x_tool`; the joined args parse to `{"city":"Paris","population":2148271}`; last event `Finish { ToolCalls }`.
  - `conformance.rs`: `nova_2_does_not_restore_the_underscore_tool_name`: the same script with `eu.amazon.nova-2-lite-v1:0` → the name is `x_tool`.
  - `conformance.rs`: `nova_pro_double_underscore_tool_call_keeps_the_declared_name`: `NOVA_PRO_DOUBLE_UNDERSCORE_EVENTS`, tool `__a__` with the schema from its request file → name `__a__`.
  - Each conformance test doc comment states the served-script edit record as in the SMA-876 test (headers re-encoded by `frame_raw`, payload bytes unchanged).
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-bedrock fallback` and the conformance tests by name. Expected: FAIL.
- [ ] **Step 3: Implement.** In both branches of `send_with_fallback`, take the map with `std::mem::take(&mut first.tool_names)` (make `first`/`second` `mut`) before `send`, and put it in `Sent`. In `invoke`, destructure `tool_names` from `Sent` and chain `.tool_names(tool_names)` on the translator.
- [ ] **Step 4: Run** `cargo test --workspace --all-features`. Expected: all PASS.
- [ ] **Step 5: Commit.** `fix(providers): SMA-877 pass the tool-name map to the stream translator`.

### Task 7: Live test (condition for the merge)

**Files:**
- Modify: `BR/tests/live.rs` (after `structured_output_finalizing_turn_after_tool_round`)

- [ ] **Step 1: Write** `#[tokio::test] #[ignore] async fn nova_1_underscore_tool_round_trip()`. Skip (with `eprintln!`) when `skip_if_missing_env()` is `None`. Two tools: `_x_tool` (description "Look up a record by id.", schema `{"type":"object","properties":{"_id":{"type":"string"}},"required":["_id"]}`) and `get_balance` (no-arg). `ToolChoice::Auto`. Prompt: "Look up the record with id abc-1. Use the tool." Turn 1: assert a tool call named `_x_tool` and `FinishReason::ToolCalls`; `eprintln!` the args and whether they contain the key `_id`. Turn 2: append the call (`tool_call` helper, with the real args) and a `tool_result` "Record abc-1: balance 42 USD.", invoke again, assert some text and `FinishReason::Stop`.
- [ ] **Step 2: Compile.** `cargo test -p paigasus-helikon-providers-bedrock --test live --no-run`. Expected: builds.
- [ ] **Step 3: Run live** if credentials work (`aws sts get-caller-identity` succeeds in `eu-central-1`): for each of `eu.amazon.nova-pro-v1:0`, `eu.amazon.nova-lite-v1:0`, `eu.amazon.nova-micro-v1:0`: `AWS_DEFAULT_REGION=eu-central-1 BEDROCK_MODEL_ID=<id> cargo test -p paigasus-helikon-providers-bedrock --test live nova_1_underscore_tool_round_trip -- --ignored --nocapture`. Record pass/fail and the `_id` finding per model. If credentials are missing, record "not run" and report it; do not mark the task done. If any model strips `_id`, stop and report.
- [ ] **Step 4: Commit.** `test(providers): SMA-877 add a live nova 1 underscore tool round trip`.

### Task 8: Docs

**Files:**
- Modify: `BR/README.md` (after the structured-output paragraph at ~line 100, and the override paragraphs at ~lines 88-94)
- Modify: `BR/src/builder.rs` (rustdoc of `BedrockModelBuilder::family`, ~lines 215-224)
- Modify: `docs/book/src/concepts/model-providers.md` (Bedrock section, ~line 159-200)

- [ ] **Step 1: README.** New paragraph: on Nova Pro, Lite, Micro and Premier (v1), the model returns a tool name without its leading underscores. The provider maps such a name back to the declared name. Two tool names that are equal without their leading underscores (for example `x` and `_x`) are rejected at request build. After line 94, in the same pattern: the Nova 1 tool-name map-back reads the model ID; an opaque ARN (an application inference profile, provisioned throughput, a custom Nova model) does not contain the model name, so the map-back does not apply; on such a profile, do not start a tool name with `_`. Also state that the Nova prompt router is not covered.
- [ ] **Step 2: Rustdoc** of `family`: one sentence with the same opaque-ARN limit.
- [ ] **Step 3: mdBook.** One sentence in the Bedrock section about the map-back and the collision error, pointing to the crate README.
- [ ] **Step 4: Verify.** `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --all-features --no-deps`, `npx markdownlint-cli2`, and `mdbook build docs/book` if `mdbook` is installed (else record "not run"). Expected: clean.
- [ ] **Step 5: Commit.** `docs(providers): SMA-877 document the nova 1 tool-name map-back`.

### Final check

- [ ] Run every CI gate from `CLAUDE.md` (fmt, clippy, test, doc, doc-coverage, markdownlint and the scripts). Expected: all pass. `git grep -n "trim_start_matches('_')" crates/paigasus-helikon-providers-bedrock/src` shows only `tool_names.rs`.
