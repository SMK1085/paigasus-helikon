# SMA-960 Placeholder Call as `MalformedOutput` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A model call to the hidden placeholder tool on Bedrock ends the turn as `FinishReason::MalformedOutput` and never reaches core as a tool call.

**Architecture:** `StreamTranslator` gets one more violation rule, by tool name, after the Nova name restore. It shares the state, the drop logic and the finish logic of the anchor rule (SMA-847). The request does not change.

**Tech Stack:** Rust, `aws-sdk-bedrockruntime` stream events, mdBook.

**Spec:** `docs/superpowers/specs/2026-12-27-sma-960-bedrock-typed-placeholder-call-design.md`

## Global Constraints

- `P` = `crates/paigasus-helikon-providers-bedrock`. Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-960`.
- Product code changes only in `P/src/stream.rs`. No request change, no change in core, no `Cargo.toml` change, no version bump, no CHANGELOG edit.
- Placeholder reason, exact: `tool_use of the placeholder 'paigasus_structured_output'`.
- Anchor reason stays byte-identical: `tool_use of '<name>' under tool_choice none`.
- Rule order at a `toolUse` start: violation already set, anchor rule, synthesized block, `forbid_tool_calls`, placeholder rule, real tool.
- Each tracing macro has `target: "paigasus::bedrock::stream"`.
- All comments and documents use short, active Simplified Technical English sentences.
- Commit type `fix(providers-bedrock)`, `test(providers-bedrock)` or `docs(providers-bedrock)`, then `SMA-960 <lowercase verb>`. End each message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. Use explicit paths with `git add`.
- Do not move HEAD, switch branches, stash or push. If a commit fails on the 1Password signature, stop and report it.
- Run each command in the foreground until it ends.

## Review Focus

- A `memory` block still open at the placeholder call, with a late delta: its delta keeps the `memory` call ID, and the end is `MalformedOutput` (Task 1).
- The placeholder reuses the index of a `memory` block: its input does not go out as `memory` arguments (Task 1).
- Valid JSON text, then a placeholder call: the end is `MalformedOutput`, not `Stop` (Task 1).
- Thinking on, with a placeholder call: reasoning still goes out, and no position record appears for the placeholder (Task 1).
- A direct `invoke` caller that follows the README loop: it must not use a malformed turn as the answer (Task 3).

---

### Task 1: The placeholder rule in the stream translator

**Files:**

- Modify: `P/src/stream.rs` (fields near 170, `consume` near 366 and 459, `finish_events` near 900, rustdoc, tests)

**Interfaces:**

- Produces: `StreamTranslator` fields `violation: Option<String>` (the full raw reason) and `violation_text_drop_logged: bool`. They replace `anchor_violation` and `anchor_text_drop_logged`. No signature changes.

- [ ] **Step 1: Write the failing tests**

Add a test helper next to `malformed`:

```rust
/// The finish reason of a placeholder call.
fn placeholder_malformed() -> FinishReason {
    FinishReason::MalformedOutput(
        "tool_use of the placeholder 'paigasus_structured_output'".to_owned(),
    )
}
```

Replace `placeholder_call_without_synthesis_is_a_normal_tool_call` with the first test below, and add the others. All use `StreamTranslator::new(false)` and the existing event helpers. "Placeholder" is a block with the ID `tu_p`, the name `SYNTHESIZED_TOOL_NAME` and the input `{}`. "Memory" is a block with the ID `tu_1`, the name `memory` and the input `{"command":"view"}`. Unless the table says otherwise, each block stops, and the stream ends with `message_stop(ToolUse)` and `metadata(10, 5, None)`. Each test also asserts that no item is `Err`.

| Test | Events | Assertions |
|---|---|---|
| `placeholder_call_is_malformed_output` | placeholder | output is exactly `[Usage, Finish(placeholder_malformed())]` |
| `placeholder_after_memory_keeps_the_memory_deltas` | memory 0, placeholder 1 | `tool_call_names == ["memory"]`; last is `placeholder_malformed()` |
| `placeholder_with_an_open_named_memory_block` | memory start 0 and delta `{"command":`, placeholder 1, delta 0 `"view"}`, stop 0 | the joined args of `tu_1` are `{"command":"view"}`; no delta has the ID `tu_p`; last is `placeholder_malformed()` |
| `placeholder_with_an_open_unnamed_memory_block` | memory start 0 only, no delta and no stop; placeholder 1 | no `ToolCallDelta`; last is `placeholder_malformed()` |
| `placeholder_that_reuses_a_memory_index` | memory 0, then placeholder 0 | exactly one `ToolCallDelta`, with the memory input; last is `placeholder_malformed()` |
| `placeholder_drops_later_text_and_calls` | placeholder 0, text 1 `late`, memory 2 | no `TokenDelta`, no `ToolCallDelta`; last is `placeholder_malformed()` |
| `placeholder_after_text_is_malformed_output` | text 0 `{"a":1}`, placeholder 1 | text is `{"a":1}`; last is `placeholder_malformed()` |
| `placeholder_wins_over_each_stop_reason` | placeholder; loop over `ToolUse`, `EndTurn`, `MaxTokens`, `StopSequence` | last is `placeholder_malformed()` |
| `placeholder_metadata_first_keeps_usage_before_finish` | placeholder, metadata, then message stop | exactly `[Usage, Finish(placeholder_malformed())]` |
| `placeholder_eof_without_message_stop_gives_no_finish` | placeholder, then `finish()` | output is empty |
| `placeholder_keeps_reasoning_and_adds_no_position_record` | `keep_reasoning(true)`; a reasoning block 0 with text and signature, placeholder 1 | a `ReasoningDelta` is present; no `ProviderData` item contains `tu_p`; last is `placeholder_malformed()` |

In `every_short_sequence_keeps_the_contract`, add for `mode == 0`: no `ToolCallDelta` in `out` has `call_id == "tu_s"`.

Add two regression tests. They pass before and after the change:

- `forbid_tool_calls_wins_over_the_placeholder_rule`: `forbid_tool_calls(true)` and a placeholder. The output has one `Err` with `the model called a tool, but tool_choice is None`, and no `Finish`.
- `mapped_user_tool_with_the_restored_name_is_a_normal_call`: `run_mapped(false, &[(SYNTHESIZED_TOOL_NAME, "_paigasus_structured_output")], ..)` with a placeholder. `call_names == ["_paigasus_structured_output"]`, and the finish reason is `ToolCalls`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib stream::`
Expected: each test in the table fails, and so does `every_short_sequence_keeps_the_contract`. The two regression tests pass. If a test in the table passes, report it.

- [ ] **Step 3: Implement the rule in `P/src/stream.rs`**

- Rename the two fields as in Interfaces. The anchor rule now stores its full reason text. `finish_events` puts the stored text in `MalformedOutput` without a change.
- At the top of the `ToolUse` start arm: if `violation` is set, remove `idx` from `blocks` and return `out`.
- Put the placeholder rule after the `forbid_tool_calls` branch and before the real-tool branch. Its condition is `name == SYNTHESIZED_TOOL_NAME`, on the restored name. It removes `idx` from `blocks`, logs one `debug!` with the text `call to the placeholder tool; the turn ends as MalformedOutput`, stores the reason and returns `out`. It does not set `real_tool_fired`.
- Change the log text for dropped text to `text after a tool call that ends the turn as MalformedOutput; dropped`.
- Update the rustdoc. Add a section "Placeholder call" to `StreamTranslator` with the rule, its order, the kept output of earlier blocks and the reason text (SMA-960). Update the field comments and the `finish_events` comment.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-providers-bedrock`
Expected: PASS. No anchor test and no snapshot changed.

- [ ] **Step 5: Check and commit**

Run: `cargo fmt --all && cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings`
Expected: no warning.

```bash
git add crates/paigasus-helikon-providers-bedrock/src/stream.rs
git commit   # fix(providers-bedrock): SMA-960 end a placeholder tool call as malformed output
```

The commit body states the behavior change: a run that recovered through `unknown tool` now fails, and `native_tool_types(false)` or one generic tool prevents the placeholder.

---

### Task 2: Wiring tests and the live-test guard

**Files:**

- Modify: `P/src/model.rs` (test module only)
- Modify: `P/tests/live.rs` (`classify_turn` near 1604, its unit tests near 2069)

**Interfaces:**

- Consumes: the reason text from Global Constraints; `send_with_fallback`, `build_request` and `translator_for` as they are.

- [ ] **Step 1: Write the wiring tests in `P/src/model.rs`**

Add the helper `fn typed_round_translator(model_id: &str, set: impl FnOnce(&mut ModelRequest)) -> StreamTranslator`. It makes `offline_model(model_id)` and a request with the tool `memory` (`ProviderToolType::new("anthropic", "memory_20250818")`) and a history of one user message, one `memory` call and its result. It calls `set`, builds with `build_request(&m.config, &req, m.policy.path())`, and gets `Sent` from `send_with_fallback` with a fake send that returns `Ok(())`. It returns the translator of `translator_for` with the request's tool choice. The fake send also asserts that `to_wire_json` shows exactly one `toolSpec`, with the reserved name. Call `offline_model` outside an async runtime, because it blocks on its own runtime.

- `placeholder_call_on_the_native_typed_request_is_malformed`: `us.anthropic.claude-sonnet-5-5` with a `JsonSchema` format. A placeholder call ends with the placeholder reason and gives no `ToolCallDelta`.
- `memory_call_on_the_native_typed_request_is_a_tool_call`: the same request. A `memory` call ends with `FinishReason::ToolCalls`.
- `placeholder_call_on_the_forced_typed_request_is_malformed`: `us.anthropic.claude-sonnet-4-6` with `ToolChoice::Required`. A placeholder call ends with the placeholder reason.

- [ ] **Step 2: Run the wiring tests**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib model::`
Expected: PASS, because Task 1 is complete. To prove that the tests can fail, make the placeholder condition `false` in `stream.rs`, see the two `is_malformed` tests fail, and restore the line. `git diff --stat` must then not list `stream.rs`.

- [ ] **Step 3: Update `classify_turn` and its tests in `P/tests/live.rs`**

- Keep the name check. Change `see SMA-844 section 5.7` to `see SMA-960`, and change the two `#[should_panic]` strings to `SMA-960`. Add a comment: since SMA-960 the provider ends such a turn as `MalformedOutput`, so this check is a regression guard.
- Add `classify_malformed_turn_without_a_call_panics`: no items, `MalformedOutput(<placeholder reason>)`, `#[should_panic(expected = "must end with Stop")]`.
- Add `classify_malformed_turn_with_a_memory_call_panics`: one `memory` call and the same reason, `#[should_panic(expected = "must end with ToolCalls")]`.

- [ ] **Step 4: Run, check and commit**

Run: `cargo test -p paigasus-helikon-providers-bedrock && cargo fmt --all && cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings`
Expected: PASS and no warning.

```bash
git add crates/paigasus-helikon-providers-bedrock/src/model.rs crates/paigasus-helikon-providers-bedrock/tests/live.rs
git commit   # test(providers-bedrock): SMA-960 pin the placeholder rule on real requests
```

---

### Task 3: README and mdBook

**Files:**

- Modify: `P/README.md:184` and `P/README.md:200`
- Modify: `docs/book/src/concepts/model-providers.md:528`

- [ ] **Step 1: Correct the direct-caller loop at README line 184**

Replace the last sentence of the paragraph with:

> If you call `Model::invoke` directly, check the finish reason of each turn. On `FinishReason::ToolCalls`, run each tool call and send the next turn. On `FinishReason::Stop`, the text is the answer. On `FinishReason::MalformedOutput`, run no tool call and do not use the text.

- [ ] **Step 2: Replace the paragraph at README line 200 with:**

> The model can call the placeholder in spite of its description, most likely with `ToolChoice::Required`. The turn then ends with `FinishReason::MalformedOutput`, and the stream gives no tool call for the placeholder. An agent run fails, and it does not run the other tool calls of that turn. To prevent the placeholder, set `native_tool_types(false)` or add at least one tool without a typed entry.

- [ ] **Step 3: Correct the mdBook paragraph**

Replace "The agent loop runs the call and sends the next turn, until the model answers." with:

> The agent loop runs the call and sends the next turn. After a tool round with only typed tools, the request also has a placeholder tool. If the model calls the placeholder, the turn ends with `FinishReason::MalformedOutput` and the run fails.

- [ ] **Step 4: Check and commit**

Run: `mdbook build docs/book && bash scripts/check-book-sync.sh && npx markdownlint-cli2 crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md`
Expected: no error. The lint output shows `Linting: N files` with N above 0. `grep -n "as an unknown tool" crates/paigasus-helikon-providers-bedrock/README.md` gives no line about the placeholder.

```bash
git add crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md
git commit   # docs(providers-bedrock): SMA-960 describe a placeholder call as malformed output
```

---

### Task 4: Full checks and live tests (the coordinator does this)

- [ ] **Step 1: Workspace checks**

Run: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test --workspace --all-features`, and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`.
Expected: all pass. This includes the workspace lint for tracing targets.

- [ ] **Step 2: Live tests**

Load credentials with `aws configure export-credentials --profile maip-dev-admin --format env`, and do not print them. Use region `eu-central-1` and the environment that the module doc of `P/tests/live.rs` gives. Run with `--ignored --exact --nocapture`:

| Test | Model | Runs |
|---|---|---|
| `live_typed_memory_native_structured_after_round` | Sonnet 5.5 | 10 |
| `live_typed_memory_native_structured_after_round` | Opus 5.5 | 10 |
| `live_typed_memory_two_turns` | Sonnet 5.5, Opus 5.5, Sonnet 4.6 | 1 each |

Expected: each run passes, and the output has no `Skipping` line. Record the counts for the PR body. Report each failure with its text; do not run it again to hide it.
