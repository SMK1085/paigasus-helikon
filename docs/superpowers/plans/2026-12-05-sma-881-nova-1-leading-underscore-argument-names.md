# SMA-881 Nova 1 argument-name restore Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On Bedrock Nova 1 models, give tool calls and structured output their declared top-level argument names back when the model removes the leading underscores.

**Architecture:** At request build, a per-schema map (`ArgNameRestore`) is built from the final `ToolSpecification`s on Nova 1 only. It travels with the existing tool-name map in a wrapper (`NameRestore`) through `PreparedConverse`, `fallback::Sent` and `StreamTranslator`. The translator holds the input of a call to an affected tool until its block stops (or until the terminal), renames the keys, and sends the input once.

**Tech Stack:** Rust, `aws-sdk-bedrockruntime`, `serde_json` (no `preserve_order`, no `arbitrary_precision`), `tokio` tests.

**Spec:** `docs/superpowers/specs/2026-12-05-sma-881-nova-1-leading-underscore-argument-names-design.md`

## Global Constraints

- Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-881`, branch `feature/sma-881-bedrock-nova-1-removes-leading-underscores`. Use worktree-absolute paths. Guard every `cd` with `|| exit 1`.
- Never run `git checkout`, `git switch`, `git reset`, `git rebase`, `git merge` or `git stash`. Only `git add <explicit paths>` and `git commit`. Never `git add -A` or `git add .`.
- Work synchronously in the foreground. Do not end until each command has its final status.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings` (Task 4 also `-p paigasus-helikon-provider-stream-conformance`).
- Commit messages: `<type>(providers): SMA-881 <lowercase subject>`, ending with the line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Allowed scopes: `providers`, `specs`, `plan`, `docs`.
- All new types and functions are `pub(crate)`. No change to the core crate. No change to the wire request. No version bump.
- Every new public-crate item has a `///` doc comment (workspace `missing_docs`). A `pub` item's doc must not intra-doc-link a `pub(crate)` item.
- Comments and doc text use Simplified Technical English: short sentences, active voice, no idiom.
- The gate is `strips_leading_underscores(model_id)` in `crates/paigasus-helikon-providers-bedrock/src/family.rs`. Do not add a second gate.
- Error text for a collision (exact form, `{label}` filled by the caller):
  `{label}: the top-level argument names '{a}' and '{b}' are equal without their leading underscores. Nova 1 models remove leading underscores from top-level argument names, so the model cannot tell these arguments apart. Rename one of the arguments.`
  `{label}` is `tool '{tool_name}'` for a user tool and `structured-output schema '{format_name}'` for the synthesized tool. `{a}` and `{b}` are in sorted order.

## Review Focus

1. A Nova 1 call whose stream ends with no `ContentBlockStop` under a reason other than `tool_use` (`Length`, `Stop`) — the call must still reach the core. Test: Task 3, `held_block_without_stop_is_flushed_before_length`.
2. A held object that needs no rename — the text must go out byte for byte (no key sort, no `4.50` → `4.5`). Test: Task 1 `restore_returns_none_when_nothing_changes` and Task 3 `held_block_with_no_rename_is_byte_identical`.
3. Parallel calls to the same affected tool with interleaved deltas — each call keeps its own args. Test: Task 3, `interleaved_held_blocks_keep_their_own_args`.
4. A declared `_id` and a returned real extra key `id` with `_id` also present — no overwrite. Test: Task 1, `restore_keeps_key_when_declared_name_present`.
5. A request on a non-Nova-1 model with colliding names (`id`, `_id`) — no error and no hold. Test: Task 1, `not_nova_1_gives_empty_maps_and_no_error`, and Task 4, the Nova 2 Lite replay.

---

### Task 1: `ArgNameRestore` — map build, collision check, rename

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/tool_names.rs` (add the type and its tests in the existing `mod tests`)

**Interfaces:**
- Consumes: `crate::family::strips_leading_underscores(&str) -> bool`; `crate::document::document_to_value(&Document) -> serde_json::Value`; `aws_sdk_bedrockruntime::types::{Tool, ToolSpecification, ToolInputSchema}`; `crate::translate::tools::SYNTHESIZED_TOOL_NAME`.
- Produces:
  - `pub(crate) struct ArgNameRestore` (`Debug, Clone, Default, PartialEq, Eq`), fields private: the declared top-level names (`BTreeSet<String>`), and stripped → declared (`BTreeMap<String, String>`) for declared names that start with `_`.
  - `pub(crate) fn ArgNameRestore::from_schema(label: &str, schema: &serde_json::Value) -> Result<ArgNameRestore, ModelError>` — reads only `schema["properties"]` (an object; anything else gives an empty map). Collision error with the exact text from Global Constraints.
  - `pub(crate) fn ArgNameRestore::is_empty(&self) -> bool` — `true` when no declared name starts with `_`.
  - `pub(crate) fn ArgNameRestore::restore(&self, input: &str) -> Option<String>` — the matching rule of the spec. `None` when the input does not parse, is not an object, or no key was renamed.
  - `pub(crate) fn ArgNameRestore::for_tools(model_id: &str, tools: &[Tool], format_name: Option<&str>) -> Result<HashMap<String, ArgNameRestore>, ModelError>` — empty map when `!strips_leading_underscores(model_id)`. For each `Tool::ToolSpec` with a JSON input schema: label is `structured-output schema '{format_name}'` when the spec name is `SYNTHESIZED_TOOL_NAME` (use `format_name.unwrap_or("json_object")`), else `tool '{name}'`. Insert only non-empty maps, keyed by spec name. Errors propagate.

- [ ] **Step 1: Write the failing tests** (in `tool_names.rs` `mod tests`; compare parsed values with `serde_json::from_str::<Value>`, never strings, except where noted)

```rust
fn args(schema: serde_json::Value) -> ArgNameRestore {
    ArgNameRestore::from_schema("tool 't'", &schema).unwrap()
}
fn props(names: &[&str]) -> serde_json::Value {
    let mut p = serde_json::Map::new();
    for n in names { p.insert((*n).into(), serde_json::json!({"type":"string"})); }
    serde_json::json!({"type":"object","properties":p})
}
fn parsed(s: Option<String>) -> serde_json::Value { serde_json::from_str(&s.expect("renamed")).unwrap() }

#[test] fn restore_renames_a_stripped_top_level_key() {
    assert_eq!(parsed(args(props(&["_id","name"])).restore(r#"{"id":1,"name":"a"}"#)), serde_json::json!({"_id":1,"name":"a"}));
}
#[test] fn restore_keeps_key_when_declared_name_present() {
    assert_eq!(args(props(&["_id"])).restore(r#"{"id":1,"_id":2}"#), None);
}
#[test] fn restore_returns_none_when_nothing_changes() {
    let a = args(props(&["_id","name"]));
    assert_eq!(a.restore(r#"{"name":"a","other":4.50}"#), None);
    assert_eq!(a.restore(r#"{"_id":"x"}"#), None);
}
#[test] fn restore_matches_any_count_of_removed_underscores() {
    assert_eq!(parsed(args(props(&["__x"])).restore(r#"{"x":1}"#)), serde_json::json!({"__x":1}));
    assert_eq!(parsed(args(props(&["__x"])).restore(r#"{"_x":1}"#)), serde_json::json!({"__x":1}));
}
#[test] fn restore_leaves_invalid_json_and_arrays() {
    let a = args(props(&["_id"]));
    assert_eq!(a.restore(r#"{"id":"#), None);
    assert_eq!(a.restore(r#"[{"id":1}]"#), None);
}
#[test] fn restore_renames_only_the_top_level() {
    assert_eq!(parsed(args(props(&["_meta"])).restore(r#"{"meta":{"_k":1,"k":2}}"#)), serde_json::json!({"_meta":{"_k":1,"k":2}}));
}
#[test] fn nested_underscore_names_are_not_in_the_map() {
    let s = serde_json::json!({"type":"object","properties":{"meta":{"type":"object","properties":{"_k":{"type":"string"}}},"tags":{"type":"array","items":{"type":"object","properties":{"_v":{"type":"string"}}}}}});
    assert!(args(s).is_empty());
}
#[test] fn schema_without_properties_gives_empty_map() {
    assert!(args(serde_json::json!({"type":"object"})).is_empty());
}
#[test] fn collision_names_label_both_properties_and_cause() {
    for (names, a, b) in [(["id","_id"], "_id", "id"), (["_x","__x"], "__x", "_x")] {
        let m = ArgNameRestore::from_schema("tool 'lookup'", &props(&names)).unwrap_err().to_string();
        assert!(m.contains("tool 'lookup'"), "{m}");
        assert!(m.contains(&format!("'{a}' and '{b}'")), "{m}");
        assert!(m.contains("Nova 1 models remove leading underscores from top-level argument names"), "{m}");
    }
}
#[test] fn for_tools_labels_the_structured_output_schema() { /* build a Tool::ToolSpec named SYNTHESIZED_TOOL_NAME with props(["id","_id"]), call for_tools(NOVA_PRO, &tools, Some("City")); assert the error contains "structured-output schema 'City'" */ }
#[test] fn for_tools_keys_by_spec_name_and_skips_empty() { /* tools "_x_tool" with props(["_id"]) and "plain" with props(["a"]) on NOVA_PRO: map has key "_x_tool" only */ }
#[test] fn not_nova_1_gives_empty_maps_and_no_error() { /* same colliding tool on "global.amazon.nova-2-lite-v1:0", "eu.anthropic.claude-sonnet-4-6" and an application-inference-profile ARN: Ok(empty) */ }
```

The three tests with a comment body: write them from the comment. Build `Tool::ToolSpec` with `ToolSpecification::builder().name(..).input_schema(ToolInputSchema::Json(crate::document::value_to_document(&schema))).build().unwrap()`.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --all-features --lib tool_names`
Expected: compile error, `ArgNameRestore` not found.

- [ ] **Step 3: Implement `ArgNameRestore`** in `tool_names.rs`

The collision check compares stripped forms of the declared names in sorted order (`BTreeMap` iteration); the first pair found names `{a}` (the name seen first in sorted order) and `{b}`. For `restore`: walk the parsed object's entries in order; for an undeclared key `k`, look up `stripped(k)` in the stripped → declared map; rename when found and the declared name is not a key of the input object. Build the output `Map` by iterating entries and inserting each under its new or old key. Update the module doc (`//!`) to say that the module also restores top-level argument names (SMA-881).

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p paigasus-helikon-providers-bedrock --all-features --lib tool_names`
Expected: all PASS, including the existing `ToolNameRestore` tests.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/src/translate/tool_names.rs
git commit -m "fix(providers): SMA-881 add the nova 1 argument-name map"
```

---

### Task 2: `NameRestore` wrapper and request-build plumbing

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/tool_names.rs` (wrapper type)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs` (`PreparedConverse::tool_names` type, `build_prepared`, tests near line 889)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/native.rs:170` (default value)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/fallback.rs` (`Sent::tool_names` type, tests near lines 406-417)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/model.rs:128-142` (types only)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (field and setter type; call sites of `self.tool_names.restore` become `restore_tool`; test helper near line 1882)

**Interfaces:**
- Consumes: Task 1 `ArgNameRestore`, `ArgNameRestore::for_tools`.
- Produces:
  - `pub(crate) struct NameRestore` (`Debug, Clone, Default, PartialEq, Eq`) with private fields `tools: ToolNameRestore`, `args: HashMap<String, ArgNameRestore>`.
  - `pub(crate) fn NameRestore::new(tools: ToolNameRestore, args: HashMap<String, ArgNameRestore>) -> Self`
  - `pub(crate) fn NameRestore::restore_tool(&self, returned: &str) -> Option<&str>` (delegates to `ToolNameRestore::restore`)
  - `pub(crate) fn NameRestore::args_for(&self, declared_tool: &str) -> Option<&ArgNameRestore>` (only non-empty maps are stored, so `Some` means "hold")
  - `#[cfg(test)] pub(crate) fn NameRestore::from_parts(tools: &[(&str, &str)], args: Vec<(&str, ArgNameRestore)>) -> Self`
  - `PreparedConverse::tool_names`, `fallback::Sent::tool_names` and `StreamTranslator::tool_names(map)` now use `NameRestore`.

- [ ] **Step 1: Write the failing request-build tests** (in `translate/mod.rs` tests, next to the test at line ~889 that asserts `p.tool_names.restore("x_tool")`; reuse that test's request/config helpers)

```rust
#[test] fn nova_1_request_builds_argument_maps_for_tools_and_structured_output() {
    // Nova Pro config; tool "_x_tool" with properties {"_id"}; response_format JsonSchema{name:"Rec", schema with properties {"_id"}}.
    // p.tool_names.args_for("_x_tool").unwrap().restore(r#"{"id":"a"}"#) parses to {"_id":"a"}
    // p.tool_names.args_for(SYNTHESIZED_TOOL_NAME).unwrap().restore(r#"{"id":"a"}"#) parses to {"_id":"a"}
    // p.tool_names.restore_tool("x_tool") == Some("_x_tool")
}
#[test] fn nova_1_root_ref_and_any_of_schemas_are_mapped() {
    // tool A: {"$ref":"#/$defs/R","$defs":{"R":{"type":"object","properties":{"_id":{"type":"string"}}}}}
    // tool B: {"anyOf":[{"type":"object","properties":{"_a":{"type":"string"}}},{"type":"object","properties":{"b":{"type":"string"}}}]}
    // tool C: {"anyOf":[{"type":"object","properties":{"x":{"type":"string"}}}],"properties":{"_s":{"type":"string"}}}
    // A and B: args_for(..) is Some and renames "id" / "a". C: assert whatever the rewritten wire schema holds
    // (read it from p.tool_config) — if "_s" is not on the wire, args_for("C") must not rename "s".
}
#[test] fn nova_1_argument_collision_fails_the_build() {
    // tool "lookup" with properties {"id","_id"} on Nova Pro: build error contains "tool 'lookup'" and "'_id' and 'id'".
    // JsonSchema{name:"Rec"} with properties {"id","_id"}: error contains "structured-output schema 'Rec'".
}
#[test] fn tool_choice_none_and_other_families_have_no_argument_maps() {
    // Nova Pro + ToolChoice::None + tool with {"_id"}: args_for("t") is None.
    // Nova 2 Lite + tool with {"id","_id"}: builds, args_for is None.
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --all-features --lib translate::tests::nova_1`
Expected: compile error (`args_for` / `restore_tool` not found).

- [ ] **Step 3: Implement the wrapper and plumbing**

In `build_prepared` (forced-tool path), after `all_tools` holds the user specs and the synthesized spec and before `assemble_tool_config(all_tools, effective_tc)`, call `ArgNameRestore::for_tools(&cfg.model_id, &all_tools, format_name)?`, where `format_name` is the `name` of `req.model_settings.response_format` when it is `ResponseFormat::JsonSchema`. Then `tool_names: NameRestore::new(tool_names, args)`. The `ToolChoice::None` early return and `native::build_native` use `NameRestore::default()`. Change the types in `fallback.rs`, `model.rs` and `stream.rs`; in `stream.rs` call `self.tool_names.restore_tool(&name)`. Update `fallback.rs` tests to `NameRestore::from_parts(&[("x","_x")], vec![])` and `restore_tool`. Update the `PreparedConverse::tool_names` doc comment to say that it also holds the argument maps.

- [ ] **Step 4: Run the crate tests**

Run: `cargo test -p paigasus-helikon-providers-bedrock --all-features --lib`
Expected: all PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/src/translate/tool_names.rs crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs crates/paigasus-helikon-providers-bedrock/src/translate/native.rs crates/paigasus-helikon-providers-bedrock/src/fallback.rs crates/paigasus-helikon-providers-bedrock/src/model.rs crates/paigasus-helikon-providers-bedrock/src/stream.rs
git commit -m "fix(providers): SMA-881 build the argument maps at request build"
```

---

### Task 3: Hold and restore in `StreamTranslator`

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (`BlockState::ToolUse`, the `ContentBlockStart`/`ContentBlockDelta`/`ContentBlockStop` arms, `finish_events`, `finish`, struct doc; tests in `mod tests`)

**Interfaces:**
- Consumes: Task 2 `NameRestore::args_for(&str) -> Option<&ArgNameRestore>`, `NameRestore::from_parts`; Task 1 `ArgNameRestore::restore`, `ArgNameRestore::from_schema`.
- Produces: no new interface for later tasks. Behavior per the spec sections "Stream translator" and "Terminal paths".

Block state: add to `BlockState::ToolUse` a field `held: Option<Held>` where `struct Held { buf: String, got_delta: bool, flushed: bool }`. `held` is `Some` when `args_for(declared name)` is `Some` (for a synthesized block: `args_for(SYNTHESIZED_TOOL_NAME)`). Add a helper `fn flush_held(&mut self, idx: i32) -> Option<ModelEvent>` that marks the block flushed and returns, for a real block, a `ToolCallDelta { call_id, name: <Some if not emitted>, args_delta: restore(buf).unwrap_or(buf) }` and sets `name_emitted`, and for a synthesized block a `TokenDelta` with the same text (no event when the synthesized buffer is empty). It logs each rename at `debug` on target `paigasus::bedrock::stream` with fields `tool`, and the message `restored top-level argument names that the model returned without their leading underscores`.

Rules to implement (from the spec):
- Delta on a held, unflushed block: append to `buf`, set `got_delta`, emit nothing.
- Delta on a held, flushed block (late delta): emit at once as today (no name for a real block; `TokenDelta` for a synthesized block).
- `ContentBlockStop` on a held block: `flush_held` (a real block with an empty buffer sends the name with empty args, which replaces `emit_unnamed` for it).
- In `finish_events`, before each `Ok(Finish{..})` and after `Usage`: flush, in index order, every held unflushed block that has `got_delta` (real and synthesized). Then the existing net (zero-delta blocks, `Finish(ToolCalls)` only). Not before an `Err` terminal.
- In `finish()` when `pending_stop_reason` is `None` and `terminal_emitted` is false: flush the same set, and return no `Finish`.

- [ ] **Step 1: Write the failing tests** (in `stream.rs` `mod tests`; use the existing helpers `run`, `tool_use_start`, `tool_delta`, `content_block_stop`, `message_stop`, `metadata`, `tool_deltas`; mark each test `/// HAND-AUTHORED: …` as the neighbors do)

Add a helper:

```rust
fn run_held(synth: bool, events: Vec<ConverseStreamOutput>) -> Vec<Result<ModelEvent, ModelError>> {
    let id = ArgNameRestore::from_schema("tool 't'", &serde_json::json!({"type":"object","properties":{"_id":{"type":"string"},"_n":{"type":"number"}}})).unwrap();
    let names = NameRestore::from_parts(&[("x_tool", "_x_tool")], vec![("_x_tool", id.clone()), (SYNTHESIZED_TOOL_NAME, id)]);
    let mut t = StreamTranslator::new(synth).tool_names(names);
    events.into_iter().flat_map(|e| t.consume(e)).collect()
}
```

Tests (name → assertion):
- `held_block_restores_a_key_split_across_deltas`: `tool_use_start(0,"tu_1","x_tool")`, deltas `{"i`, `d":"a`, `bc"}`, stop, `message_stop(ToolUse)`, `metadata`. Exactly one `ToolCallDelta`, name `Some("_x_tool")`, args parse to `{"_id":"abc"}`; last event `Finish(ToolCalls)`.
- `held_block_with_no_rename_is_byte_identical`: deltas `{"_id":"a",` and `"_n":4.50}`. One `ToolCallDelta` whose `args_delta == r#"{"_id":"a","_n":4.50}"#` (string compare here).
- `unheld_block_streams_deltas_at_once`: tool `other` (no map), deltas `{"a":` and `1}` before the stop. Two `ToolCallDelta`s, and the first one comes before the `content_block_stop` input is consumed (drive `consume` by hand and assert after the first delta).
- `interleaved_held_blocks_keep_their_own_args`: blocks 0 and 1, both `x_tool`, deltas interleaved `0:{"id":` `1:{"id":` `0:"a"}` `1:"b"}`, stops 0 then 1. Two `ToolCallDelta`s: call `tu_0` args `{"_id":"a"}`, call `tu_1` args `{"_id":"b"}`.
- `held_and_unheld_blocks_keep_their_timing`: block 0 `other` with delta `{}` before block 1 `x_tool` deltas; the `other` delta is out before block 1 stops; the held delta comes at block 1's stop.
- `held_block_with_zero_deltas_sends_name_with_empty_args`: start, stop. One `ToolCallDelta { name: Some("_x_tool"), args_delta: "" }`.
- `held_block_truncated_under_max_tokens_sends_original_text`: delta `{"id":"ab`, stop, `message_stop(MaxTokens)`, metadata. One `ToolCallDelta` with args `{"id":"ab`; last `Finish(Length)`.
- `late_delta_after_held_flush_goes_out_without_name`: delta `{"id":"a"}`, stop, delta `x`, `message_stop(ToolUse)`, metadata. Two `ToolCallDelta`s: the first named with `{"_id":"a"}`, the second `name: None, args_delta: "x"`.
- `held_block_without_stop_is_flushed_before_tool_calls`: delta `{"id":"a"}`, no stop, `message_stop(ToolUse)`, metadata. One named `ToolCallDelta` with `{"_id":"a"}`, then `Finish(ToolCalls)`.
- `held_block_without_stop_is_flushed_before_length`: as above with `MaxTokens`. One named delta, then `Finish(Length)`.
- `held_zero_delta_block_without_stop_gets_no_net_before_length`: start only, `message_stop(MaxTokens)`, metadata. No `ToolCallDelta`.
- `held_synthesized_block_without_stop_is_flushed_before_stop`: `run_held(true, …)` with `tool_use_start(0,"tu_s",SYNTHESIZED_TOOL_NAME)`, delta `{"id":"a"}`, no stop, `message_stop(ToolUse)`, metadata. One `TokenDelta` whose text parses to `{"_id":"a"}`, then `Finish(Stop)`.
- `held_input_is_flushed_on_eof_without_message_stop`: delta `{"id":"a"}`, no stop, then call `t.finish()`. Output holds one named `ToolCallDelta` with `{"_id":"a"}` and no `Finish`.
- `held_input_is_dropped_on_both_tools_error`: synthesizing; real block `x_tool` delta `{"id":"a"}` with no stop, and a synthesized block; `message_stop(ToolUse)`, metadata. The terminal is `Err`, and no `ToolCallDelta` carries `{"_id":"a"}`.
- `synthesized_block_restores_keys_into_one_token_delta`: synthesizing, deltas `{"i` `d":"a"}`, stop, `message_stop(ToolUse)`, metadata. Exactly one `TokenDelta`, text parses to `{"_id":"a"}`; last `Finish(Stop)`.

- [ ] **Step 2: Run the tests to verify they fail**

Run each of these commands (Cargo accepts one filter per command):

- `cargo test -p paigasus-helikon-providers-bedrock --all-features --lib stream::tests::held`
- `cargo test -p paigasus-helikon-providers-bedrock --all-features --lib stream::tests::synthesized_block_restores`
- `cargo test -p paigasus-helikon-providers-bedrock --all-features --lib stream::tests::interleaved`
- `cargo test -p paigasus-helikon-providers-bedrock --all-features --lib stream::tests::late_delta`
- `cargo test -p paigasus-helikon-providers-bedrock --all-features --lib stream::tests::unheld`

Expected: FAIL (deltas go out at once; keys not restored).

- [ ] **Step 3: Implement the hold and the terminal rules** as listed above. Update the `StreamTranslator` doc comment: a call to a tool with a restored argument name, and such structured output, arrives as one delta at the block stop.

- [ ] **Step 4: Run all crate tests**

Run: `cargo test -p paigasus-helikon-providers-bedrock --all-features`
Expected: all PASS, including `net_does_not_fire_for_other_stop_reasons`, `delta_after_block_stop_carries_no_name` and `parallel_tool_calls_emit_correct_call_ids` unchanged.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/src/stream.rs
git commit -m "fix(providers): SMA-881 restore nova 1 argument names in the stream"
```

---

### Task 4: Captured fixtures and replay tests

**Files:**
- Create: `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_underscore_args_tool.raw` and `.request.json`
- Create: `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_underscore_args_structured.raw` and `.request.json`
- Create: `tests/provider-stream-conformance/fixtures/bedrock/nova_2_lite_underscore_args_tool.raw` and `.request.json`
- Create: `tests/provider-stream-conformance/fixtures/bedrock/nova_2_lite_underscore_args_structured.raw` and `.request.json`
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (new tests next to `nova_pro_underscore_tool_call_keeps_the_declared_name`)

**Interfaces:**
- Consumes: existing `decode_frames(&[u8]) -> Vec<(String, Vec<u8>)>`, `frame_raw(&str, &[u8])`, `PacedServer`, `Script`, `Ending::Clean`, `build_model_against_id(&str, &str)`.
- Produces: nothing for later tasks.

Source dir: `/private/tmp/claude-501/-Users-smaschek-dev-paigasus-paigasus-helikon/e02e22f5-64a1-451f-936c-959d4c505e3f/scratchpad/probe/`. Copy with `cp -p`:
`stream_eu_amazon_nova-pro-v1_0_user.raw` → `nova_pro_underscore_args_tool.raw`; `stream_eu_amazon_nova-pro-v1_0_forced.raw` → `nova_pro_underscore_args_structured.raw`; `stream_eu_amazon_nova-2-lite-v1_0_user.raw` → `nova_2_lite_underscore_args_tool.raw`; `stream_eu_amazon_nova-2-lite-v1_0_forced.raw` → `nova_2_lite_underscore_args_structured.raw`; `req_user.json` → both `*_tool.request.json`; `req_forced.json` → both `*_structured.request.json`. If the source dir is gone, stop and report. Record for each `.raw`: size (`stat -f %z`), SHA-256 (`shasum -a 256`), mtime in UTC (`TZ=UTC stat -f %Sm -t %Y-%m-%dT%H:%M:%SZ`).

The Nova Pro tool capture has 64 events (58 deltas, many of them text). Do not copy its events into a table. Serve every capture from `decode_frames(include_bytes!(..))` re-encoded with `frame_raw`, and add one guard test per capture that asserts the event count, the byte length, and the first and last event types (`sha2` is not a dependency; the SHA-256 goes in the doc comment). Doc comments follow the provenance style of `nova_pro_underscore_tool_events_are_the_capture_frames`: CAPTURED, endpoint URL with `%3A`, botocore SigV4 (via `uv run --no-project --with botocore`), model, `eu-central-1`, date and UTC time, size, SHA-256, request file, the finding, that the probe request is not the provider request (tool description `Record a lookup. Fill every field.`, no Nova schema rewrite, `inferenceConfig.maxTokens` 512), and `.raw` file: Removed: nothing. Added: nothing. Changed: nothing.

Build each request in the test from the `.request.json`: the user message text from it, the tool `lookup_record` (declared as in the request) or `ResponseFormat::JsonSchema { name: "Record", schema: <the request schema>, .. }`.

- [ ] **Step 1: Copy the captures and write the tests**

Tests:
- `nova_pro_underscore_args_captures_are_intact` (guard, one per file or one loop).
- `nova_pro_tool_call_gets_declared_argument_names`: model `eu.amazon.nova-pro-v1:0`, tool capture. The call to `lookup_record` has args that parse to `{"_id":"abc-1","_meta":{"_k":"k1","plain":"p1"},"_tags":[{"_v":"t1"},{"_v":"t2"}],"name__":"Bob"}`; last event `Finish(ToolCalls)`.
- `nova_2_model_id_does_not_restore_argument_names`: the same Nova Pro capture with model id `eu.amazon.nova-2-lite-v1:0`. Args parse with keys `id`, `meta`, `tags`, `name__` (no `_id`).
- `nova_pro_structured_output_gets_declared_property_names`: structured capture, model `eu.amazon.nova-pro-v1:0`. The joined `TokenDelta` text parses to the object above; last event `Finish(Stop)`.
- `nova_2_lite_captures_keep_underscore_names`: both Nova 2 Lite captures with model id `eu.amazon.nova-2-lite-v1:0`; the tool args and the structured text parse to the object above.

- [ ] **Step 2: Run the tests**

Run each of these commands (Cargo accepts one filter per command):

- `cargo test -p paigasus-helikon-provider-stream-conformance --all-features underscore_args`
- `cargo test -p paigasus-helikon-provider-stream-conformance --all-features nova_2_model_id`
- `cargo test -p paigasus-helikon-provider-stream-conformance --all-features nova_pro_tool_call_gets`
- `cargo test -p paigasus-helikon-provider-stream-conformance --all-features nova_pro_structured_output_gets`
- `cargo test -p paigasus-helikon-provider-stream-conformance --all-features nova_2_lite_captures`

Expected: all PASS (Tasks 1-3 are done). To check that the tests have force, temporarily make `NameRestore::args_for` return `None`, run again, and confirm the three Nova Pro restore tests FAIL; then revert that change (do not commit it).

- [ ] **Step 3: Commit**

```bash
git add tests/provider-stream-conformance/fixtures/bedrock/nova_pro_underscore_args_tool.raw tests/provider-stream-conformance/fixtures/bedrock/nova_pro_underscore_args_tool.request.json tests/provider-stream-conformance/fixtures/bedrock/nova_pro_underscore_args_structured.raw tests/provider-stream-conformance/fixtures/bedrock/nova_pro_underscore_args_structured.request.json tests/provider-stream-conformance/fixtures/bedrock/nova_2_lite_underscore_args_tool.raw tests/provider-stream-conformance/fixtures/bedrock/nova_2_lite_underscore_args_tool.request.json tests/provider-stream-conformance/fixtures/bedrock/nova_2_lite_underscore_args_structured.raw tests/provider-stream-conformance/fixtures/bedrock/nova_2_lite_underscore_args_structured.request.json tests/provider-stream-conformance/tests/conformance.rs
git commit -m "test(providers): SMA-881 replay the nova argument-name captures"
```

---

### Task 5: Live tests and documentation

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/tests/live.rs` (`nova_1_underscore_tool_round_trip`; new test near `structured_output_synthesis`)
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md:98-100`
- Modify: `docs/book/src/concepts/model-providers.md:278`

**Interfaces:**
- Consumes: the live helpers in `live.rs` (`skip_if_missing_env`, `user`).
- Produces: nothing.

- [ ] **Step 1: Change the live tests**
  - In `nova_1_underscore_tool_round_trip`, replace the print of `has_id_key` with `assert!(parsed.get("_id").is_some(), "turn 1 args must keep `_id`: {args}")` and `assert!(parsed.get("id").is_none(), …)`. Turn 2 already replays `parsed`.
  - Add `#[ignore]` test `nova_1_underscore_structured_output` in the pattern of `structured_output_synthesis`: `ResponseFormat::JsonSchema { name: "Record", schema: {"type":"object","properties":{"_id":{"type":"string"},"name":{"type":"string"}},"required":["_id","name"]}, .. }`, prompt `Record id abc-1 and name Bob.`. Assert the joined text parses to an object with `_id == "abc-1"` and no `id`, and the finish is `Stop`. It runs on every model (no family skip).
- [ ] **Step 2: Compile the live tests**

Run: `cargo test -p paigasus-helikon-providers-bedrock --all-features --test live --no-run`
Expected: builds with no warnings.

- [ ] **Step 3: Update the docs** (Simplified Technical English)
  - README line 98: replace the two sentences "The provider does not map argument names back. On these models, do not start an argument name with `_`." with: top-level argument names are mapped back, also in structured output; in a probe, nested names in an object and in array items kept their underscores; keys not declared in the top-level `properties` are not restored; a call to a tool with such an argument, and such structured output, arrives as one delta at the end of its block; two top-level names that are equal without their leading underscores fail at request build.
  - README line 100: change "do not start a tool name with `_`" to "do not start a tool name or a top-level argument name with `_`".
  - Book line 278: add one sentence: "The provider also maps top-level argument names back, in tool calls and in structured output."
- [ ] **Step 4: Verify docs**

Run: `npx markdownlint-cli2 crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md` (expect `Linting: 2 files`, 0 issues) and `mdbook build docs/book` if `mdbook` is installed (expect no error).

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/tests/live.rs crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md
git commit -m "docs(providers): SMA-881 document the nova 1 argument-name restore"
```

- [ ] **Step 6: Live run (coordinator, not the implementer — needs AWS credentials)**

```bash
eval "$(aws configure export-credentials --profile maip-dev-admin --format env)"
for m in eu.amazon.nova-pro-v1:0 eu.amazon.nova-lite-v1:0 eu.amazon.nova-micro-v1:0 eu.amazon.nova-2-lite-v1:0; do
  AWS_REGION=eu-central-1 BEDROCK_MODEL_ID="$m" cargo test -p paigasus-helikon-providers-bedrock --all-features --test live -- --ignored --nocapture nova_1_underscore
done
```

`skip_if_missing_env` reads `BEDROCK_MODEL_ID`. Expected: both tests PASS on all four models. Record the result per model for the PR body.

---

## Final verification (coordinator)

Run the full CI gate set from `CLAUDE.md` (fmt, clippy `--workspace --all-features --all-targets -D warnings`, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`, markdownlint, `check-breaking-cascade.sh`).
