# SMA-908 Repeated Unknown Tool Calls Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fail a run with `AgentError::UnknownToolCallsRepeated` when the model calls only unknown tools on 3 turns in sequence.

**Architecture:** A pure helper in `loop_state.rs` counts the turns with only unknown calls from `ctx.conversation` (earlier turns judged by their recorded `unknown tool: <name>` result, the current turn judged against `ctx.tools`/`ctx.handoffs`). A new arm in `transition_inner` fails the turn with `fail_turn` when the count reaches 3. No public type changes, except one additive `AgentError` variant.

**Tech Stack:** Rust (edition from workspace, MSRV 1.94), `thiserror`, tokio tests, Temporal `DurableDriver` unit tests.

**Spec:** `docs/superpowers/specs/2026-12-08-sma-908-repeated-unknown-tool-calls-design.md`

## Global Constraints

- The limit is 3, in a private `const UNKNOWN_TOOL_TURN_LIMIT: u32 = 3;` in `loop_state.rs`.
- Do not change `LoopState`, `TransitionCtx`, `RunConfig` or the Temporal `WorkflowInput`. Core gets only a patch bump.
- Public rustdoc writes "3" in prose. It must not intra-doc-link `UNKNOWN_TOOL_TURN_LIMIT` (private; fails the `-D warnings` docs gate).
- The unknown-tool result text is exactly `unknown tool: <name>` (one `ContentPart::Text`). Do not change it.
- Commit format: `<type>(<scope>): SMA-908 <lowercase subject>`. Scopes must come from `.versionrc` (`core`, `runtime-temporal`, `docs`, `spec`, `plan`, ...).
- Before each commit with Rust changes: `cargo fmt --all` and `cargo clippy --workspace --all-features --all-targets -- -D warnings`.
- Stage files with explicit paths. Never `git add -A` (`.env` is not ignored).
- Work in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-908`. Do not run git commands that move HEAD or change branches. Run cargo in the foreground and wait for it to finish.
- Do not invert the assertion of an existing test. If an existing test breaks, change its script so that it still checks what it checked before.

## Review Focus

1. A conversation that does not hold the current turn (a custom driver that breaks the contract): the rule must fail open (fan-out). Pinned in Task 1 (`unknown_turns_empty_conversation_fans_out`).
2. A tool that was renamed between turns (earlier call name not in the current tool set, with a normal result): must not count. Pinned in Task 1 (`unknown_turns_renamed_tool_with_real_result_is_known`).
3. An earlier call with no `ToolResult` (deferred call): counts as known. Pinned in Task 1 (`unknown_turns_call_without_result_is_known`).
4. Session history from an earlier run that ended in unknown calls, followed by a new `UserMessage`: the count starts again. Pinned in Task 1 (`unknown_turns_user_message_resets`).
5. A tool whose real result text happens to be `unknown tool: <other name>`: must not count, because the name in the text must equal the call's own name. Pinned in Task 1 (`unknown_turns_result_text_must_name_the_call`).

---

### Task 1: The count, the fail arm and the error variant (core)

**Files:**
- Modify: `crates/paigasus-helikon-core/src/agent.rs` (the `AgentError` enum, next to `ToolCallsWithoutTools`, about line 2036)
- Modify: `crates/paigasus-helikon-core/src/loop_state.rs` (constant, helper, new arm, rustdoc of `TransitionCtx::tools` and `TransitionCtx::conversation`)
- Test: `crates/paigasus-helikon-core/tests/transition_unit.rs`

**Interfaces:**
- Produces: `AgentError::UnknownToolCallsRepeated { turns: u32, tool_names: Vec<String> }` (`#[non_exhaustive]` variant). Display text:
  `the model called only unknown tools on {turns} turns in sequence, so the run stopped and the last tool calls were not run: {cap_names(tool_names)}`
- Produces (private): `fn unknown_only_turns(items: &[Item], ctx: &TransitionCtx<'_>) -> u32` in `loop_state.rs`. Returns 0 when `items` has no `ToolCall` or any call in `items` is known; else 1 + the number of earlier all-unknown segments, capped at `UNKNOWN_TOOL_TURN_LIMIT`.

- [ ] **Step 1: Add test helpers and the failing tests to `transition_unit.rs`**

Helpers (test-only, in this file):

```rust
fn call(id: &str, name: &str) -> Item // Item::ToolCall { call_id, name, args: json!({}) }
fn result(id: &str, text: &str) -> Item // Item::ToolResult { call_id, content: vec![Text { text }] }
/// One earlier turn with only the unknown call `name`: [ToolCall, ToolResult("unknown tool: <name>")].
fn unknown_round(id: &str, name: &str) -> Vec<Item>
/// One earlier turn with a call to the registered tool `search` and a normal result.
fn known_round(id: &str) -> Vec<Item>
fn user(text: &str) -> Item
/// A CallingModel state at `turn`, and a `ModelResponse` input with `items` and `finish`.
fn respond_items(items: Vec<Item>, finish: FinishReason) -> TransitionInput
```

Each test builds `conversation = [user("go"), <earlier rounds...>, <current items...>]` and calls `transition` on `LoopState::CallingModel { turn: <n>, .. }` with `ctx_with(16, &conversation, &settings)` (tool `search` registered). The current items are `vec![call("cN", "x")]` unless stated.

Tests and assertions:

- `unknown_turns_third_turn_fails`: earlier = `unknown_round("c1","x")`, `unknown_round("c2","x")`; current = assistant text `"hm"` + `call("c3","x")`. Assert `next_state` is `Failed(AgentError::UnknownToolCallsRepeated { turns: 3, ref tool_names, .. })` with `tool_names == ["x"]`; `next_action` is `Terminate`; events are exactly `[ModelUsage, MessageOutput, RunFailed]`; no `ToolCallItem`.
- `unknown_turns_second_turn_fans_out`: one earlier unknown round → `ExecutingTools`.
- `unknown_turns_known_call_resets`: earlier unknown, unknown; current `call("c3","search")` → `ExecutingTools`.
- `unknown_turns_mixed_turn_fans_out`: earlier unknown, unknown; current `call("c3","search")` + `call("c4","x")` → `ExecutingTools`.
- `unknown_turns_known_round_in_between_resets`: earlier unknown, unknown, `known_round`, unknown; current `x` → `ExecutingTools` (count 2).
- `unknown_turns_user_message_resets`: earlier unknown, unknown, `user("again")`; current `x` → `ExecutingTools`.
- `unknown_turns_injected_user_after_results_resets`: earlier unknown, unknown, `user("inject")`, unknown; current `x` → `ExecutingTools` (count 2).
- `unknown_turns_system_item_in_counted_segment_stops_walk`: earlier `unknown_round`, then `Item::System{..}`, `call("c2","x")`, `result("c2","unknown tool: x")`; current `x`. The System item sits in the segment of the second round, so that segment counts and the walk stops: count 2 → `ExecutingTools`.
- `unknown_turns_assistant_text_after_call_still_counts`: earlier rounds each as `[call, AssistantMessage "after", result]`; current `x` → `Failed(UnknownToolCallsRepeated { turns: 3, .. })`.
- `unknown_turns_renamed_tool_with_real_result_is_known`: earlier `[call("c1","old"), result("c1","42")]`, unknown; current `x` → `ExecutingTools`.
- `unknown_turns_call_without_result_is_known`: earlier `[call("c1","x")]` with no result, then unknown round; current `x` → `ExecutingTools`.
- `unknown_turns_result_text_must_name_the_call`: earlier `[call("c1","x"), result("c1","unknown tool: y")]`, unknown; current `x` → `ExecutingTools`.
- `unknown_turns_resume_layout_fans_out`: `user("go")`, `known_round("c1")` (spliced resolved result), no new input, unknown; current `x` → `ExecutingTools`.
- `unknown_turns_empty_input_continuation_fails`: history `user("go")`, unknown, unknown, no new input; current `x` → `Failed(UnknownToolCallsRepeated { turns: 3, .. })`.
- `unknown_turns_empty_conversation_fans_out`: `conversation = vec![]`, current `x` → `ExecutingTools`. Also with a conversation of only earlier rounds (current items not appended): two earlier unknown rounds, conversation ends with a `ToolResult` → `ExecutingTools`.
- `unknown_turns_all_finish_reasons_fail`: the third-turn case with `FinishReason::Stop`, `FinishReason::ToolCalls` and `FinishReason::Other(..)` (use an existing `Other` value from this file) all fail with `UnknownToolCallsRepeated`.
- `unknown_turns_handoffs_only_agent_fails`: `TransitionCtx { tools: &[], handoffs: &[HandoffDef for "transfer_to_b"], .. }`; three unknown-only turns → `UnknownToolCallsRepeated`.
- `unknown_turns_handoff_call_wins`: same handoff ctx with one tool; earlier unknown, unknown; current `call("c3","transfer_to_b")` + `call("c4","x")` → `ApplyingHandoff`.
- `unknown_turns_arm_order`: three-turn conversation, but (a) no tools and no handoffs → `ToolCallsWithoutTools`; (b) `tool_choice = Some(ToolChoice::None)` → `ToolCallsForbidden`; (c) `FinishReason::Length` → `ToolCallsNotRun`.
- `unknown_turns_beats_max_turns_three`: `ctx_with(3, ..)`, state `turn: 2`, three-turn conversation → `UnknownToolCallsRepeated`, not `MaxTurnsExceeded`.

Follow the existing construction of `HandoffDef` and `FinishReason::Other` in this file.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-core --test transition_unit unknown_turns`
Expected: compile error, because `AgentError::UnknownToolCallsRepeated` does not exist.

- [ ] **Step 3: Add the error variant in `agent.rs`**

Add the variant from the Interfaces block, after `ToolCallsWithoutTools`, with this doc comment: "The model called only unknown tools on 3 turns in sequence. The loop fails the run and does not run the tool calls of the last turn." Field docs: `turns` = "The number of turns in sequence with only unknown tool calls."; `tool_names` = "The names of the unknown tool calls of the last turn." Use `#[error("the model called only unknown tools on {turns} turns in sequence, so the run stopped and the last tool calls were not run: {}", crate::model::cap_names(.tool_names))]`.

- [ ] **Step 4: Add the constant, the helper and the arm in `loop_state.rs`**

Constant and helper near `tool_call_names` (about line 818). The helper follows spec section 5.2:

```text
unknown_only_turns(items, ctx):
  current calls = ToolCall items in `items`
  if none, or any name is in ctx.tools (ToolDef name) or ctx.handoffs (tool_name): return 0
  count = 1
  conv = ctx.conversation
  trailing = the items after the last ToolResult in conv: that is the current turn
             (on the first turn of a run it also holds the history and the new input)
  if trailing is empty (contract violation): return 1
  if trailing holds a UserMessage or System: return 1
  strip the trailing segment
  results = map call_id -> content of ToolResult items in conv
  walk the earlier segments (split on groups of consecutive ToolResult items) from the end:
    if count == LIMIT: stop
    calls = ToolCall items in the segment
    if calls is empty: stop
    if any call is known: stop
        (known = NOT (results[call_id] is exactly one Text == "unknown tool: {name}"))
    count += 1
    if the segment holds a UserMessage or System: stop
  return min(count, LIMIT)
```

If the conversation holds no `ToolResult` at all, there is no earlier segment: return 1. If the conversation does not end with the current turn (its last item is a `ToolResult`), the "trailing segment" is empty; treat that as a contract violation and return 1 (fail open).

New arm in `transition_inner`, directly after the `ToolCallsWithoutTools` arm and before the fan-out arm:

```rust
(LoopState::CallingModel { .. }, TransitionInput::ModelResponse { items, .. })
    if unknown_only_turns(&items, ctx) >= UNKNOWN_TOOL_TURN_LIMIT =>
{
    let err = AgentError::UnknownToolCallsRepeated {
        turns: UNKNOWN_TOOL_TURN_LIMIT,
        tool_names: tool_call_names(&items),
    };
    fail_turn(&items, err)
}
```

Put a comment above the arm that states the invariant: the driver appends the current turn before `transition()` and keeps the `ToolResult` items with the executors' text.

- [ ] **Step 5: Update the rustdoc of `TransitionCtx::tools` and `TransitionCtx::conversation`**

Add to both: `transition()` reads the earlier tool turns in `conversation` to count turns with only unknown tool calls; after 3 such turns in sequence the run fails with [`AgentError::UnknownToolCallsRepeated`]. The driver must append the current turn's items before it calls `transition()` and keep the `ToolResult` items (with the executors' `unknown tool: <name>` text) in the conversation.

- [ ] **Step 6: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-core --test transition_unit`
Expected: all tests pass, the new `unknown_turns_*` tests included.

- [ ] **Step 7: Run the core suite**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: all tests pass. If an existing test breaks, apply the Global Constraints rule (change its script, do not invert).

- [ ] **Step 8: fmt, clippy, commit**

```bash
cargo fmt --all
cargo clippy --workspace --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-core/src/agent.rs crates/paigasus-helikon-core/src/loop_state.rs crates/paigasus-helikon-core/tests/transition_unit.rs
git commit -m "fix(core): SMA-908 fail a run after three turns with only unknown tool calls"
```

---

### Task 2: Local driver end-to-end tests (core)

**Files:**
- Create: `crates/paigasus-helikon-core/tests/unknown_tool_repeated.rs`

**Interfaces:**
- Consumes: `AgentError::UnknownToolCallsRepeated { turns, tool_names }` from Task 1. Test utilities `common::{MockModel, MockTool}` (`#[path = "common/mod.rs"] mod common;`), and the patterns in `crates/paigasus-helikon-core/tests/unknown_tool.rs` (agent built with `LlmAgent::builder::<()>().name("root").shared_model(MockModel::with_scripts(..))`, `RunResultStreaming::with_failure`, `SessionRecorder`).

- [ ] **Step 1: Write the tests**

The agent has one `MockTool` named `search`. Script helpers: `call_named(id, name) -> Vec<ModelEvent>` (a `ToolCallDelta` + `Finish { reason: Stop }`) and `answer(text)`. Mark each test `// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.`

- `repeated_unknown_calls_fail_after_three_turns`: 4 scripts `x`,`x`,`x`,`x`. Assert the error is `RunError::Agent(AgentError::UnknownToolCallsRepeated { turns: 3, tool_names, .. })` with `tool_names == ["x"]`; the mock model was called exactly 3 times (use the call counter that `MockModel` exposes, or the remaining-scripts count: 1 left); the events hold exactly 2 `ToolOutputItem` whose text is `unknown tool: x`; the last event is `RunFailed`.
- `repeated_unknown_calls_are_not_recorded_for_the_third_turn`: same script, with a `MemorySession` and `SessionRecorder` (as `unknown_tool.rs`, about lines 88-120). Assert the log holds exactly 2 `ToolCalled` and 2 `ToolReturned` events and holds the user message.
- `corrected_name_completes`: scripts `x`, `x`, `search`, `answer("done")`. Assert the run completes with final text `done`.

- [ ] **Step 2: Run the tests**

Run: `cargo test -p paigasus-helikon-core --test unknown_tool_repeated`
Expected: all 3 pass.

- [ ] **Step 3: Mutation-check**

1. Set `UNKNOWN_TOOL_TURN_LIMIT` to 2. Run the test file: `corrected_name_completes` and `repeated_unknown_calls_fail_after_three_turns` must fail. Restore 3.
2. Disable the new arm (change its guard to `false`). Run the test file: `repeated_unknown_calls_fail_after_three_turns` must fail with an error that is not `UnknownToolCallsRepeated`. Restore.
3. Make the helper skip the "known call → stop" check. Run `cargo test -p paigasus-helikon-core --test transition_unit unknown_turns_known_round_in_between_resets`: it must fail. Restore.

Report each mutant result. Confirm with `git diff --stat` that only the new test file is changed after you restore.

- [ ] **Step 4: Commit**

```bash
cargo fmt --all
git add crates/paigasus-helikon-core/tests/unknown_tool_repeated.rs
git commit -m "test(core): SMA-908 cover repeated unknown tool calls in the local driver"
```

---

### Task 3: Temporal driver tests and determinism docs (runtime-temporal)

**Files:**
- Modify: `crates/paigasus-helikon-runtime-temporal/src/driver.rs` (test module; next to `tool_choice_none_turn_with_tool_call_finishes_failed_without_tools`, about line 751)
- Modify: `crates/paigasus-helikon-runtime-temporal/src/lib.rs` ("Upgrade Discipline and Determinism", about lines 330-345)

**Interfaces:**
- Consumes: the Task 1 behaviour; test helpers `plan_with_tool()`, `input(..)`, `user(..)`, `usage(..)`, `model_text_turn(..)`, `DurableDriver::{next_effect, apply_instructions, apply_model, apply_tools}`, `ModelTurnResult(ModelTurn::new(items, usage, finish))`, `ToolCallOutcome`, `RunStatusPayload::AgentFailed(ErrorKindPayload::Other { message })`.

- [ ] **Step 1: Write the tests**

- `repeated_unknown_tool_calls_finish_failed_after_three_turns`: `plan_with_tool()`. Loop 3 times: `apply_model` with one `Item::ToolCall { call_id: "c<i>", name: "x", .. }`. On turns 1 and 2, `next_effect()` must be `ExecuteTools(calls)`; then `apply_tools(vec![ToolCallOutcome { call_id, result: Err("unknown tool: x".into()) }])` and expect `CallModel`. Count the `ExecuteTools` effects: exactly 2. After the third `apply_model`, `next_effect()` must be `Finished(o)` with `AgentFailed(Other { message })`, and `message` contains `only unknown tools on 3 turns` and `x`.
- `corrected_tool_name_completes`: turns `x`, `x`, then `search` (`apply_tools` with `Ok(..)`), then `model_text_turn("done")` → `Finished` with a completed status (match the success status that the existing tests use).

- [ ] **Step 2: Run the tests**

Run: `cargo test -p paigasus-helikon-runtime-temporal --all-features --lib driver`
Expected: pass.

- [ ] **Step 3: Update the determinism docs in `lib.rs`**

Add to "Upgrade Discipline and Determinism": the set of registered tool names, MCP tool names included, is part of the replay surface. Before you rename or remove a tool, drain the in-flight runs or use a blue-green task queue. Keep the existing style of that section.

- [ ] **Step 4: Docs gate and commit**

```bash
cargo fmt --all
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-runtime-temporal --all-features --no-deps
git add crates/paigasus-helikon-runtime-temporal/src/driver.rs crates/paigasus-helikon-runtime-temporal/src/lib.rs
git commit -m "test(runtime-temporal): SMA-908 cover repeated unknown tool calls in the durable driver"
```

---

### Task 4: CHANGELOGs, book, full gates

**Files:**
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md`
- Modify: `crates/paigasus-helikon-runtime-temporal/CHANGELOG.md`
- Modify: `docs/book/src/concepts/agent-loop.md` (about lines 55 and 68)
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md` (about line 347)

**Interfaces:**
- Consumes: the error text and behaviour from Task 1.

- [ ] **Step 1: Add "Upgrade notes" to both CHANGELOGs**

Use the format of the SMA-903 entries in the same files (look at the top `Unreleased` section or the latest entry; release-plz owns the versioned headers, so put the notes where SMA-903 put them). Cover every item of spec section 7: the new error and the limit of 3; what counts and what resets the count (new input, a handoff, a checkpoint `Inject`, a turn with a known call); a continuation with no new input continues the count; the affected agents (any agent with tools or handoffs, a handoffs-only agent, `AgentAsTool` sub-agent, workflow child, `SwarmAgent` member); streaming (`ToolCallDelta`, AG-UI `TOOL_CALL_START`/`ARGS`/`END` then `RUN_ERROR`); the custom-driver contract (fails open); the replay break; the tool-set replay note; Temporal error shape `AgentError::Other`.

- [ ] **Step 2: Update the book**

- `agent-loop.md` about line 55: after "the run continues", add that the run fails with `UnknownToolCallsRepeated` after 3 turns in sequence with only unknown tool calls, and what resets the count.
- `agent-loop.md` about line 68: add `UnknownToolCallsRepeated` to the list of errors that arrive on Temporal as `Other`.
- `permissions-guardrails-hooks.md` about line 347: add that the run fails after 3 such turns in sequence.

- [ ] **Step 3: Check the core README**

Read `crates/paigasus-helikon-core/README.md`. If it describes the unknown-tool recovery, add the limit. Else make no change, and say so in the report.

- [ ] **Step 4: Run every gate**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
npx markdownlint-cli2 docs/superpowers/specs/2026-12-08-sma-908-repeated-unknown-tool-calls-design.md docs/superpowers/plans/2026-12-08-sma-908-repeated-unknown-tool-calls.md docs/book/src/concepts/agent-loop.md docs/book/src/concepts/permissions-guardrails-hooks.md crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-runtime-temporal/CHANGELOG.md
mdbook build docs/book
```

Expected: all pass. markdownlint must report "Linting: 6 file(s)" (in a worktree, a glob lints 0 files). The `sessions-it` and Temporal live tests may skip without services; that is expected.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-runtime-temporal/CHANGELOG.md docs/book/src/concepts/agent-loop.md docs/book/src/concepts/permissions-guardrails-hooks.md
git commit -m "docs(core): SMA-908 add upgrade notes and book text for repeated unknown tool calls"
```

(If the README changed, add it to the same commit.)
