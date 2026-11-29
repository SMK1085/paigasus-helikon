# SMA-878 tool call under `Stop` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Pin the core rule "on a `CallingModel` turn, the items decide" with tests and docs, and make the Bedrock stream report `Finish(ToolCalls)` when `end_turn` follows a real tool block outside structured-output synthesis.

**Architecture:** Core gets no code change: two transition tests, one new end-to-end test file, doc comments and two book paragraphs. Bedrock changes one arm of `StreamTranslator::finish_events`, so the `ToolUse` path (and its safety net) also runs for `EndTurn` when `!synthesizing && real_tool_fired`.

**Tech Stack:** Rust 1.94 MSRV workspace, tokio tests, `aws-sdk-bedrockruntime` `StopReason` values.

**Spec:** `docs/superpowers/specs/2026-11-29-sma-878-tool-call-under-stop-design.md`

## Global Constraints

- No core API change and no hand version bump (spec §8). Do not edit any `Cargo.toml` version.
- `StopSequence` stays `Finish(Stop)` in every state (spec §6.2).
- In synthesis (`synthesizing == true`), `EndTurn` stays `Finish(Stop)` in every case (spec §6.2).
- Commit messages: `<type>(<scope>): SMA-878 <lowercase message>`. Allowed scopes here: `core`, `providers`, `docs`, `spec`, `plan`. `book` and `providers-bedrock` are **not** allowed.
- Every hand-written Bedrock test carries a provenance doc line: `HAND-AUTHORED: ...` or `SYNTHETIC: ...` (`CONTRIBUTING.md` → "Wire-format fixtures").
- Do not run git commands that move `HEAD` or switch branches. Stage files by explicit path, never `git add -A` (the repo has untracked `.env`).
- Work synchronously in the foreground. Do not end a task while a cargo command still runs.
- Before each commit: `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings` for the crate you touched.

## Review Focus

1. **A named tool block, then `end_turn`, then EOF with no `Metadata`.** The `finish()` flush must also give `Finish(ToolCalls)`. Test: Task 2, `end_turn_after_tool_block_on_finish_gives_tool_calls`.
2. **`forbid_tool_calls` + a tool block + `end_turn`.** It must still give `[Err, Usage]` and no `Finish`. Test: Task 2, `forbid_tool_calls_end_turn_yields_err_then_usage`.
3. **`Metadata` before `MessageStop(EndTurn)` with a tool block.** `Finish(ToolCalls)` comes on `MessageStop`. Test: Task 2, `end_turn_after_tool_block_metadata_first_gives_tool_calls`.
4. **Two parallel tool calls under `Stop` in the core loop.** Both run. Test: Task 1, `stop_turn_runs_parallel_tool_calls`.
5. **A handoff call under `Stop`.** It routes to `ApplyingHandoff`. Test: Task 1, `stop_with_handoff_call_routes_to_applying_handoff`.

---

### Task 1: Core — pin "the items decide" (tests and docs)

**Files:**
- Modify: `crates/paigasus-helikon-core/tests/transition_unit.rs:961-965` (extend `stop_with_tool_call_still_executes`, add one handoff test after it)
- Create: `crates/paigasus-helikon-core/tests/tool_calls_under_stop.rs`
- Modify: `crates/paigasus-helikon-core/src/model.rs:356-361` (doc comments of `FinishReason::Stop` and `FinishReason::ToolCalls`)
- Modify: `docs/book/src/concepts/agent-loop.md:51` (new paragraph before it)
- Modify: `docs/book/src/concepts/model-providers.md` (after the `MalformedOutput` sentence, about line 74)

**Interfaces:**
- Consumes: `respond(items, finish_reason, handoffs)`, `call_item(call_id, name)` in `transition_unit.rs`; `MockModel::with_scripts(Vec<Vec<ModelEvent>>)`, `MockTool::new(name, output)`, `MockTool::invocations() -> Vec<(serde_json::Value, Instant)>`, `noop_run_context::<()>()` in `tests/common/mod.rs`.
- Produces: nothing that Task 2 uses.

These tests pin existing behaviour, so they pass on the first run. The mutation step proves that they test the rule.

- [ ] **Step 1: Extend `stop_with_tool_call_still_executes`**

Keep the name. After the existing `assert_matches!`, add:

```rust
match &outcome.next_action {
    NextAction::ExecuteTools { calls } => {
        assert_eq!(calls.len(), 1);
        // `calls` is `Vec<ToolCallRequest>` (`loop_state.rs:90`).
        assert_eq!(calls[0].call_id, "1");
        assert_eq!(calls[0].name, "search");
    }
    other => panic!("expected ExecuteTools, got {other:?}"),
}
assert!(outcome.events.iter().any(|e| matches!(
    e,
    AgentEvent::ToolCallItem { item: Item::ToolCall { call_id, .. } } if call_id == "1"
)));
```

- [ ] **Step 2: Add `stop_with_handoff_call_routes_to_applying_handoff`**

Directly after the test from Step 1. Use one `HandoffDef { tool_name: "transfer_to_budgeting_specialist", target: "budgeting specialist", description: "Handles budgeting." }` and `respond(vec![call_item("c1", "transfer_to_budgeting_specialist")], FinishReason::Stop, &defs)`. Assert:

```rust
assert!(matches!(outcome.next_action, NextAction::Handoff));
assert_matches!(&outcome.next_state, LoopState::ApplyingHandoff { target, .. } if target == "budgeting specialist");
```

- [ ] **Step 3: Create `tests/tool_calls_under_stop.rs`**

Module doc: `//! SMA-878 — on a CallingModel turn the items decide: a complete tool call runs when the turn ends with FinishReason::Stop.` Use `#[path = "common/mod.rs"] mod common;` as `tool_calls_not_run.rs` does. Build the agent as `agent_for` in `tool_calls_not_run.rs` does, but with two scripts.

Test `stop_turn_runs_its_tool_call` (acceptance test):
- Script 1: `ToolCallDelta { call_id: "c1", name: Some("search"), args_delta: r#"{"q":"rust"}"# }`, then `Finish { reason: Stop }`.
- Script 2: `TokenDelta { text: "done" }`, then `Finish { reason: Stop }`.
- Run with `noop_run_context::<()>()` and `AgentInput::from_user_text("hi")`, collect with `RunResultStreaming::new(stream).collect().await`.
- Assert: `result.final_output == "done"`; `tool.invocations().len() == 1`; `tool.invocations()[0].0 == serde_json::json!({"q": "rust"})`; the last event is `AgentEvent::RunCompleted { .. }`.

Test `stop_turn_runs_parallel_tool_calls` (Review Focus 4):
- Script 1: two `ToolCallDelta`s, `c1` with `{"q":"a"}` and `c2` with `{"q":"b"}`, both name `search`, then `Finish { reason: Stop }`.
- Script 2: as above.
- Assert: `tool.invocations().len() == 2`; the set of argument values is `{"q":"a"}` and `{"q":"b"}` (compare sorted, the order is concurrent); `final_output == "done"`.

- [ ] **Step 4: Run the new and changed tests**

Run: `cargo test -p paigasus-helikon-core --test tool_calls_under_stop --test transition_unit`
Expected: PASS, every test.

- [ ] **Step 5: Mutation check (do not commit it)**

First run `git status --short crates/paigasus-helikon-core/src/loop_state.rs`. It must print nothing; if the file has edits, commit or save them before you continue, because the revert below restores the whole file.

In `crates/paigasus-helikon-core/src/loop_state.rs`, on the `CallingModel` tool-call arm guard (about line 334, `if items.iter().any(|i| matches!(i, Item::ToolCall { .. }))`), add `&& matches!(finish_reason, FinishReason::ToolCalls)` (bind `finish_reason` in the pattern). Run the Step 4 command.
Expected: FAIL in `stop_with_tool_call_still_executes`, `stop_with_handoff_call_routes_to_applying_handoff`, `stop_turn_runs_its_tool_call`, `stop_turn_runs_parallel_tool_calls`.
Then revert: `git checkout -- crates/paigasus-helikon-core/src/loop_state.rs` and confirm `git diff --stat` shows no `loop_state.rs`.

- [ ] **Step 6: Doc comments in `src/model.rs`**

`Stop`: say it is a natural stop, and that on a `CallingModel` turn the loop still runs the turn's tool calls under `Stop` ("the items decide"). `ToolCalls`: say that a `Model` can report `ToolCalls` or the provider's raw value for a turn with tool calls, and the loop does not depend on it. Name the exceptions: `Length`, `ContentFilter` and `MalformedOutput` never run tool calls; on the structured-output finalizing and repair turns a tool call is a validation failure under any finish reason. Use prose, no intra-doc links to private items.

- [ ] **Step 7: Book paragraphs**

`agent-loop.md`, new paragraph before line 51 (the SMA-864 paragraph): "On a `CallingModel` turn, the items decide. If the turn holds a tool call and ends with `FinishReason::Stop` or `FinishReason::ToolCalls`, the loop runs the tool call. Some models end a tool call with a natural stop, for example Devstral on Bedrock with a forced tool choice. The exceptions follow." Keep each sentence ≤ 25 words (STE).

`model-providers.md`, after the `MalformedOutput` sentence: "For a turn with tool calls, a custom `Model` can report `FinishReason::ToolCalls` or the provider's raw value. The loop does not depend on it. A cut turn must be `FinishReason::Length`."

- [ ] **Step 8: Verify docs and lint**

Run: `cargo fmt --all && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings && RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps && npx markdownlint-cli2 docs/book/src/concepts/agent-loop.md docs/book/src/concepts/model-providers.md`
Expected: all exit 0.

- [ ] **Step 9: Commit (two commits)**

```bash
git add crates/paigasus-helikon-core/tests/transition_unit.rs crates/paigasus-helikon-core/tests/tool_calls_under_stop.rs
git commit -m "test(core): SMA-878 pin that a tool call under stop runs"
git add crates/paigasus-helikon-core/src/model.rs docs/book/src/concepts/agent-loop.md docs/book/src/concepts/model-providers.md
git commit -m "docs(core): SMA-878 state that the items decide on a calling-model turn"
```

(Each message ends with the `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>` trailer.)

---

### Task 2: Bedrock — `end_turn` after a real tool block gives `Finish(ToolCalls)`

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` — `finish_events` (about lines 373-415), the safety-net `warn!` (about line 473), the module doc (lines 1-26), the `StreamTranslator` doc (about lines 71-78); tests in the same file's `mod tests`.
- Modify: `crates/paigasus-helikon-providers-bedrock/CHANGELOG.md` (`## [Unreleased]`)

**Interfaces:**
- Consumes: test helpers in `stream.rs` `mod tests`: `run(synthesizing, events)`, `tool_use_start(idx, id, name)`, `tool_delta(idx, partial)`, `text_delta(idx, text)`, `content_block_stop(idx)`, `message_start()`, `message_stop(StopReason)`, `metadata(input, output, cached)`, `tool_deltas(&out)`, `assert_named_delta(&ev, id, tool)`, `assert_finish_tool_calls(&ev)`; `StreamTranslator::new(synthesizing)`, `.forbid_tool_calls(bool)`, `.consume(ev)`, `.finish()`.
- Produces: no new public API.

- [ ] **Step 1: Write the failing tests**

Add these tests to `mod tests`. Doc line on each: `HAND-AUTHORED: the existing <name> test with the stop value changed to end_turn (SMA-878).` unless stated otherwise.

1. `end_turn_after_tool_block_gives_tool_calls` — copy of `parallel_tool_calls_emit_correct_call_ids` with `message_stop(StopReason::EndTurn)`. Same assertions (4 deltas, call ids, last event `Finish(ToolCalls)`).
2. `end_turn_after_tool_block_metadata_first_gives_tool_calls` — one block `tool_use_start(0, "tu_1", "get_weather")`, `tool_delta(0, r#"{"city":"Berlin"}"#)`, `content_block_stop(0)`, `metadata(10, 5, None)`, `message_stop(StopReason::EndTurn)`. Assert the last event is `Finish(ToolCalls)` (`assert_finish_tool_calls`).
3. `end_turn_after_tool_block_on_finish_gives_tool_calls` — copy of `net_names_unclosed_block_on_finish` with `EndTurn`: `consume` gives nothing; `finish()` gives `[named delta tu_1/get_current_time, Finish(ToolCalls)]`.
4. `net_names_unclosed_block_under_end_turn` — copy of `net_names_unclosed_block_metadata_after_message_stop` with `EndTurn`: 3 events, `Usage`, named delta, `Finish(ToolCalls)`.
5. `forbid_tool_calls_end_turn_yields_err_then_usage` — copy of `forbid_tool_calls_turns_a_tool_use_into_an_error` with `EndTurn`. Same assertions (2 events, `Err` containing `tool_choice is None`, then `Usage`, no `Finish`, no `ToolCallDelta`).
6. `synthesizing_end_turn_with_only_synthesized_block_stays_stop` — doc: `SYNTHETIC: shape from the SMA-876 devstral capture of 2026-11-29 (forced structured-output tool, end_turn; not committed).` Events as in `synthesizing_mode_remaps_synthesized_tool_input_to_token_delta` but with `EndTurn`; `run(true, ..)`. Assert: `TokenDelta`s carry the input, no `ToolCallDelta`, last event `Finish(Stop)`.
7. `synthesizing_end_turn_with_real_tool_stays_stop` — `run(true, ..)` with one real block `tool_use_start(0, "tu_1", "get_weather")`, `tool_delta(0, "{}")`, `content_block_stop(0)`, `message_stop(EndTurn)`, `metadata(1, 1, None)`. Assert: no `Err`; one `ToolCallDelta` named `get_weather`; last event `Finish(Stop)`.
8. `synthesizing_end_turn_with_both_tools_stays_stop` — as 7, plus a synthesized block at index 1 (`tool_use_start(1, "tu_2", SYNTHESIZED_TOOL_NAME)`, `tool_delta(1, r#"{"a":1}"#)`). Assert: no `Err`; a `TokenDelta` with `{"a":1}`; one `ToolCallDelta` named `get_weather`; last event `Finish(Stop)`.
9. `stop_sequence_after_tool_block_stays_stop` — one named block with input and block stop, `message_stop(StopReason::StopSequence)`, metadata. Assert: one `ToolCallDelta`; last event `Finish(Stop)`.
10. `stop_sequence_unclosed_block_emits_no_name` — copy of `net_does_not_fire_for_other_stop_reasons` with `StopSequence`. Assert `tool_deltas(&out).is_empty()`.

Also change the existing `net_does_not_fire_for_other_stop_reasons`: replace `StopReason::EndTurn` with `StopReason::MaxTokens` and change its doc line "with the stop reason set to end_turn" to "with the stop reason set to max_tokens". (Under `end_turn` the net now fires, which test 4 pins.)

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib stream::tests`
Expected: FAIL in tests 1, 2, 3, 4 (they get `Finish(Stop)` or no named delta). Tests 5-10 and the changed `net_does_not_fire_for_other_stop_reasons` PASS.

- [ ] **Step 3: Implement the `EndTurn` rule in `finish_events`**

Split the `StopReason::EndTurn | StopReason::StopSequence` arm. `EndTurn` with `!self.synthesizing && self.real_tool_fired` takes the same result as the non-synthesis `ToolUse` branch (`Finish(ToolCalls)`), so the existing safety-net block after the match runs. Every other `EndTurn` and every `StopSequence` stay `Finish(Stop)`. When the rule changes the result, emit:

```rust
tracing::debug!(
    target: "paigasus::bedrock::stream",
    stop_reason = reason.as_str(),
    "stop after a real tool block; reporting tool_calls (SMA-878)",
);
```

Add `stop_reason = <raw value>` as a field to the safety-net `warn!`, and change its text from "terminal tool_use with an unclosed block that sent no name; emitting its name" to "terminal stop with an unclosed tool block that sent no name; emitting its name". Keep the raw value available there (capture `reason.as_str()` before the match consumes `reason`, or match on `&reason`).

Update the docs: the `finish_events` doc says that `Finish(ToolCalls)` also comes from `end_turn` after a real tool block outside synthesis. The `StreamTranslator` "Synthesizing mode" doc says that in synthesis `end_turn` stays `Stop`, and a real tool call then reaches the core, which sends the repair turn. The module doc's safety-net sentence says "tool blocks that never got a name, when the terminal is `Finish(ToolCalls)`".

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p paigasus-helikon-providers-bedrock`
Expected: PASS, every test (the `live` tests are `#[ignore]`).

- [ ] **Step 5: CHANGELOG upgrade notes**

Under `## [Unreleased]` in `crates/paigasus-helikon-providers-bedrock/CHANGELOG.md`, add:

```markdown
### Upgrade notes

- `end_turn` after a real tool block now maps to `FinishReason::ToolCalls` (was `Stop`), outside structured-output synthesis. Devstral 2 ends every forced tool call with `end_turn` (SMA-878). The loop ran these tool calls before too.
- A tool block that sent no input and no block stop, followed by `end_turn`, now runs with `{}` arguments. Before, the stream dropped it with no message.
- In structured-output synthesis, `end_turn` still maps to `Stop`, and `stop_sequence` still maps to `Stop` everywhere.
```

The Bedrock README has no stop-reason list (checked during planning), so it needs no edit.

- [ ] **Step 6: Lint**

Run: `cargo fmt --all && cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings && RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --all-features --no-deps && npx markdownlint-cli2 crates/paigasus-helikon-providers-bedrock/CHANGELOG.md`
Expected: all exit 0.

- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/src/stream.rs crates/paigasus-helikon-providers-bedrock/CHANGELOG.md
git commit -m "fix(providers): SMA-878 report tool_calls when bedrock ends a tool call with end_turn"
```

---

### Task 3: Live verification and the full gate

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/tests/live.rs` (one new `#[ignore]` test, and one run line in the module doc)

**Interfaces:**
- Consumes: `skip_if_missing_env()`, `user(s)`, `ping_tool()` in `live.rs`; `BedrockModel::from_env(model_id)`; `ToolChoice::Tool { name }` in core.

- [ ] **Step 1: Add `forced_tool_call_reports_tool_calls`**

`#[tokio::test] #[ignore]`. Request: `messages = vec![user("Ping example.com. Use the tool.")]`, `tools = vec![ping_tool()]`, `model_settings.tool_choice = Some(ToolChoice::Tool { name: "ping".into() })`, `max_output_tokens = Some(256)`. Collect the stream. Assert: no `Err`; at least one `ToolCallDelta` with `name == Some("ping")`; the last `Finish` has `reason == FinishReason::ToolCalls`. Print the finish reason with `eprintln!("[live] finish: {reason:?}")`. A passing assert alone does not show the raw stop value, because `tool_use` also gives `Finish(ToolCalls)`. So the test also installs a `tracing_subscriber` filtered to `paigasus::bedrock::stream=debug` (test writer, `try_init()`), which prints the stream's `debug!` line with `stop_reason="end_turn"` when the rule applies. Record both lines in the PR body (spec §9). (Added in the final-review fix wave.)

Add to the module doc:

```text
//! ## Forced tool call under end_turn (SMA-878)
//!
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=eu-central-1 \
//! BEDROCK_MODEL_ID=mistral.devstral-2-123b \
//! cargo test -p paigasus-helikon-providers-bedrock --test live forced_tool_call_reports_tool_calls \
//!   -- --ignored --nocapture
```

- [ ] **Step 2: Run it live**

Run the command from Step 1. If the AWS SDK cannot read the SSO token, export short-term credentials into the command's environment only: `eval "$(aws configure export-credentials --profile maip-dev-admin --format env)"`, then run without `AWS_PROFILE`. Never print the credentials.
Expected: PASS, and the output shows `[live] finish: ToolCalls`. Record the result for the PR body. If the AWS login is not available, stop and report; do not mark the step done.

- [ ] **Step 3: Full CI gate (local)**

Run, in order:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
npx markdownlint-cli2
bash scripts/check-breaking-cascade.sh
mdbook build docs/book
```
Expected: every command exits 0. (`check-breaking-cascade.sh` needs the PR base; if it says it runs only on a PR, record that.)

- [ ] **Step 4: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/tests/live.rs
git commit -m "test(providers): SMA-878 add a live forced tool call check"
```
