# SMA-903 Unregistered Tool Call Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An agent with no tools and no handoffs fails the run at the first tool call (`AgentError::ToolCallsWithoutTools`). A call to an unregistered tool skips the `PreToolUse` hook, the permission check and the approval in both executors.

**Architecture:** The fail rule is a new arm in the pure `transition_inner` (`loop_state.rs`), so the local driver and the Temporal driver share it. The skip is an early return in the two executors: the local fan-out in `agent.rs` and `execute_tool_call` in `tool_exec.rs` (used by the Temporal activity).

**Tech Stack:** Rust workspace, `tokio` tests, `thiserror`.

**Spec:** `docs/superpowers/specs/2026-12-07-sma-903-unregistered-tool-call-design.md`. Read §4, §5 and §6 before each task.

## Global Constraints

- Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-903`. Use absolute paths. Do not run `git checkout`, `git switch`, `git reset`, `git stash` or any command that moves HEAD or a branch.
- Work synchronously in the foreground. Do not end a step before the cargo command has a final result.
- Error text, verbatim: `the agent has no tools and no handoffs, but the model called tools, so the tool calls were not run: {}` with `crate::model::cap_names(.tool_names)`.
- Unknown-call result text, unchanged: `unknown tool: <name>`.
- **Do not invert an assertion in an existing test.** Move a test that breaks to a context or agent with one tool, and keep what it checks.
- Before each commit: `cargo fmt --all` and `cargo clippy --workspace --all-features --all-targets -- -D warnings`.
- Commit messages: `<type>(<scope>): SMA-903 <lowercase subject>`, with the trailer `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Allowed scopes here: `core`, `runtime-temporal`, `book`. Code commits use `fix`, test-only commits `test`, docs `docs`.
- Stage files by explicit path. Never `git add -A` (`.env` is not ignored).
- User-facing text (CHANGELOG, book, rustdoc) uses ASD-STE100 Simplified Technical English: short sentences, active voice, one idea per sentence.

## Review Focus

1. A `ToolChoice::None` agent with no tools must still give `ToolCallsForbidden`, not the new error (arm order).
2. A `Length` or `MalformedOutput` turn with a tool call and no tools must still give `ToolCallsNotRun` (arm order).
3. An agent with only handoffs and an unknown call must reach the fan-out, not fail (the predicate checks both `tools` and `handoffs`).
4. An agent with an output type and no tools must still start with `Finalizing` (the new arm is not reached).
5. The local skip must come after the first cancel check, so a cancelled run still reports the call as not run. No new test pins this; the Task 3 reviewer checks the order in the code.

Task 1 holds the tests for lines 1-4.

---

### Task 1: The fail rule in core

**Files:**
- Modify: `crates/paigasus-helikon-core/src/agent.rs` (`AgentError`, after `ToolCallsForbidden`, about line 2040)
- Modify: `crates/paigasus-helikon-core/src/loop_state.rs` (`TransitionCtx` fields about lines 193-212; new arm after the `ToolChoice::None` arm, about line 360)
- Test: `crates/paigasus-helikon-core/tests/transition_unit.rs`
- Test: create `crates/paigasus-helikon-core/tests/unknown_tool.rs`
- Test: `crates/paigasus-helikon-core/tests/tool_choice_none.rs` (remove one test)
- Test: `crates/paigasus-helikon-core/tests/deferred_calls.rs` (`unknown_tool_is_not_deferred`)

**Interfaces:**
- Produces: `AgentError::ToolCallsWithoutTools { tool_names: Vec<String> }` (`#[non_exhaustive]` variant; the enum is already `#[non_exhaustive]`). Task 2 matches its text on Temporal.

- [ ] **Step 1: Move the existing transition tests to a one-tool context**

In `transition_unit.rs`, add one helper and use it in `ctx_with`, `respond` and `respond_with` as `tools`:

```rust
/// One registered tool, so a tool call reaches the fan-out (SMA-903).
fn one_tool() -> &'static [ToolDef] {
    static TOOLS: std::sync::OnceLock<Vec<ToolDef>> = std::sync::OnceLock::new();
    TOOLS.get_or_init(|| vec![ToolDef::new("search", "test tool", serde_json::json!({}))])
}
```

Then check every other `TransitionCtx { tools: &[], ... }` literal in the file. Where the test gives a tool call to a `CallingModel` state and expects `ExecuteTools` or a handoff, use `one_tool()`. Keep `&[]` where the test checks the `Start` arm with an output type.

- [ ] **Step 2: Add the failing transition tests**

Add a helper `respond_no_tools(settings, items, finish_reason, handoffs, output)`, the same as `respond_with` but with `tools: &[]`. Then add:

```rust
// --- SMA-903: a tool call from an agent with no tools and no handoffs. ---

fn assert_without_tools(outcome: &TransitionOutcome, names: &[&str]) {
    match &outcome.next_state {
        LoopState::Failed(AgentError::ToolCallsWithoutTools { tool_names, .. }) => {
            assert_eq!(tool_names, names);
        }
        other => panic!("expected ToolCallsWithoutTools, got {other:?}"),
    }
    assert_matches!(outcome.next_action, NextAction::Terminate);
    assert!(outcome.events.iter().any(|e| matches!(e, AgentEvent::ModelUsage { .. })));
    assert!(!outcome.events.iter().any(|e| matches!(e, AgentEvent::ToolCallItem { .. })));
    assert_matches!(outcome.events.last(), Some(AgentEvent::RunFailed { .. }));
}

#[test]
fn no_tools_tool_call_fails_for_stop_and_tool_calls() {
    for reason in [FinishReason::Stop, FinishReason::ToolCalls] {
        let outcome = respond_no_tools(&ModelSettings::new(),
            vec![cut_turn_text(), call_item("c1", "x")], reason, &[], None);
        assert_without_tools(&outcome, &["x"]);
        assert!(outcome.events.iter().any(|e| matches!(e, AgentEvent::MessageOutput { .. })));
    }
}

#[test]
fn handoffs_only_unknown_call_still_fans_out() { /* handoffs = one HandoffDef whose tool_name != "x"; expect LoopState::ExecutingTools */ }

#[test]
fn tool_choice_none_without_tools_keeps_forbidden() { /* none_settings(), no tools; assert_forbidden(&outcome, &["x"]) */ }

#[test]
fn cut_or_malformed_turn_without_tools_keeps_not_run() { /* Length and MalformedOutput("x".into()); use assert_not_run */ }

#[test]
fn output_type_without_tools_starts_finalizing() { /* Start input, tools &[], output Some(OutputType::from_schema::<Answer>()); expect LoopState::Finalizing */ }
```

Use the helpers that already exist in the file (`cut_turn_text`, `call_item`, `assert_not_run`, `assert_forbidden`, `none_settings`). Build the `HandoffDef` the way the existing handoff tests in this file build one.

- [ ] **Step 3: Run the new tests and confirm that they fail**

Run: `cargo test -p paigasus-helikon-core --test transition_unit`
Expected: does not compile (`ToolCallsWithoutTools` is not a variant). The moved tests from Step 1 compile and pass when you temporarily comment out the new tests.

- [ ] **Step 4: Add the variant and the arm**

- `AgentError::ToolCallsWithoutTools`, with the rustdoc and the `#[error(...)]` text of spec §4.1, verbatim.
- In `transition_inner`, after the `ToolChoice::None` arm and before the fan-out arm: state `LoopState::CallingModel { .. }`, input `TransitionInput::ModelResponse { items, .. }`, guard `ctx.tools.is_empty() && ctx.handoffs.is_empty() && items.iter().any(|i| matches!(i, Item::ToolCall { .. }))`. Body: `fail_turn(&items, AgentError::ToolCallsWithoutTools { tool_names: tool_call_names(&items) })`.
- Comment above the arm: the invariant that a driver passes the same tool set to `TransitionCtx` that it executes, and that an agent with an output type and no tools never reaches this arm (its `Start` goes to `Finalizing`).
- Rustdoc on `TransitionCtx::tools` and `TransitionCtx::handoffs`: pass the same tools and handoffs that the driver executes. When both are empty, a model turn with a tool call fails the run with `AgentError::ToolCallsWithoutTools`.

- [ ] **Step 5: Run the transition tests**

Run: `cargo test -p paigasus-helikon-core --test transition_unit`
Expected: PASS, all tests.

- [ ] **Step 6: Replace the end-to-end test**

Remove `unknown_tool_without_tools_does_not_run_and_continues` from `tool_choice_none.rs`. Create `tests/unknown_tool.rs` (header `//! SMA-903 — calls to unregistered tools.`, `#[path = "common/mod.rs"] mod common;`) with:

- `no_tools_agent_fails_on_a_tool_call`: an agent with no tools, `MockModel::with_scripts` holding **one** script (a `ToolCallDelta` for `x`, then `Finish { reason: Stop }`). Collect with `RunResultStreaming::with_failure` as `run_error` in `tool_choice_none.rs` does. Assert `RunError::Agent(AgentError::ToolCallsWithoutTools { tool_names, .. })` with `tool_names == ["x"]`. A second model call would fail with "no more scripted responses", so the single script proves one model call.
- `no_tools_agent_emits_run_failed_and_no_tool_output`: the same agent, collect the events. Assert the last event is `RunFailed`, and no `ToolCallItem` and no `ToolOutputItem` is present.
- `no_tools_refused_call_is_not_recorded_in_the_session`: copy `refused_call_is_not_recorded_in_the_session` from `tool_choice_none.rs` (lines 116-148) with the no-tools agent.

Mark each test with `// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.`

- [ ] **Step 7: Move `unknown_tool_is_not_deferred` to an agent with one tool**

In `deferred_calls.rs`, add `.shared_tool(MockTool::new("b", serde_json::json!({"ok": "b"})) as Arc<dyn Tool<()>>)` (or the file's own pattern) to the agent. Keep all assertions.

- [ ] **Step 8: Run the core suite**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: PASS. If another test fails because its agent or context has no tools, apply the Global Constraints rule to it and list it in the commit message.

- [ ] **Step 9: Commit**

```bash
git add crates/paigasus-helikon-core/src/agent.rs crates/paigasus-helikon-core/src/loop_state.rs crates/paigasus-helikon-core/tests/transition_unit.rs crates/paigasus-helikon-core/tests/unknown_tool.rs crates/paigasus-helikon-core/tests/tool_choice_none.rs crates/paigasus-helikon-core/tests/deferred_calls.rs
git commit -m "fix(core): SMA-903 fail the run when an agent with no tools gets a tool call"
```

Note: after this commit, four `runtime-temporal` driver tests fail until Task 2.

### Task 2: Temporal parity

**Files:**
- Modify: `crates/paigasus-helikon-runtime-temporal/src/driver.rs` (`AgentPlan::tool_defs` rustdoc, about lines 76-77; tests module)

**Interfaces:**
- Consumes: `AgentError::ToolCallsWithoutTools` (Task 1). On Temporal it arrives as `ErrorKindPayload::Other { message }` with the Task 1 text.

- [ ] **Step 1: Add `plan_with_tool()` and move the four tests**

Next to `plan_no_tools()`, add `plan_with_tool()` with `tool_defs: vec![ToolDef::new("search", "test tool", serde_json::json!({}))]`. Use it in `tool_roundtrip_appends_in_call_order`, `handoff_terminates_with_unsupported_error`, `max_turns_exceeded_maps_to_typed_error` and `interrupt_returns_partial_events`. Keep all assertions.

- [ ] **Step 2: Add the parity test**

`no_tools_turn_with_tool_call_finishes_failed_without_tools`: copy `tool_choice_none_turn_with_tool_call_finishes_failed_without_tools` (about lines 705-734) with `plan_no_tools()` and default `model_settings`. Assert `DriverEffect::Finished` (no `ExecuteTools`), `AgentFailed(ErrorKindPayload::Other { message })`, `message.contains("no tools and no handoffs")` and `message.contains("search")`.

- [ ] **Step 3: Rustdoc on `AgentPlan::tool_defs`**

State that the field must hold the same tools that the worker executes. When it is empty, a model turn with a tool call fails the run.

- [ ] **Step 4: Run the Temporal crate tests**

Run: `cargo test -p paigasus-helikon-runtime-temporal --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-runtime-temporal/src/driver.rs
git commit -m "test(runtime-temporal): SMA-903 pin the no-tools failure in the durable driver"
```

### Task 3: The skip in the local executor

**Files:**
- Modify: `crates/paigasus-helikon-core/src/agent.rs` (fan-out, about lines 784-885)
- Test: `crates/paigasus-helikon-core/tests/unknown_tool.rs`

**Interfaces:**
- Consumes: none. Produces: none.

- [ ] **Step 1: Write the failing test**

In `unknown_tool.rs`, add `unknown_call_skips_hook_permission_and_approval`:

- An agent with one `MockTool` `search`, and an agent-level hook that counts `HookEvent::PreToolUse` (build the agent as `tests/hooks.rs` does, lines 30-60).
- Model scripts: turn 1 = a `ToolCallDelta` for `Bash` with args `{"command": "rm -rf /"}` and `Finish { reason: ToolCalls }`; turn 2 = text `done` and `Finish { reason: Stop }`.
- `RunContext::ephemeral(())` with `.with_permission_policy(Arc::new(AskAll))` (a policy that counts `check` calls and returns `AskUser`) and `.with_approval_handler(CountingApproval)`. Copy `AskAll` and `CountingApproval` from `crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs` (lines 955-1006) and add a counter to `AskAll`.
- Assert: no `RunFailed`; a `ToolOutputItem` with `unknown tool: Bash`; a `MessageOutput` with `done`; hook count `0`; policy count `0`; approval count `0`; `search` has no invocations.

- [ ] **Step 2: Run it and confirm that it fails**

Run: `cargo test -p paigasus-helikon-core --test unknown_tool unknown_call_skips_hook_permission_and_approval`
Expected: FAIL (hook count 1 and policy count 1 on the current code).

- [ ] **Step 3: Add the early return**

In the per-call `async move` block, after the first `run_cancel.is_cancelled()` check and before the `PreToolUse` hook, add `let Some(tool) = tool else { ... };`. The `else` branch records `otel.status_code = "ERROR"` on the current span and returns `ConcurrentOutcome::Done(ToolCallOutcome { call_id, result: Err(format!("unknown tool: {name}")) })`. After this line, `tool` is the resolved tool, not an `Option`. Then remove the `tool.is_none()` guard in the `Defer` arm, and replace the final `match tool { Some(t) => ..., None => ... }` with the `Some` body only. Do not use `unreachable!` or `expect`. `effect` can then come from `tool.effect()` directly.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-core/src/agent.rs crates/paigasus-helikon-core/tests/unknown_tool.rs
git commit -m "fix(core): SMA-903 skip the hook and the permission check for an unknown tool"
```

### Task 4: The skip in `execute_tool_call`

**Files:**
- Modify: `crates/paigasus-helikon-core/src/tool_exec.rs` (lines 45-110)
- Modify: `crates/paigasus-helikon-runtime-temporal/src/activities.rs` (doc comment of `invoke_tool_inner`, about lines 114-123, only if its text no longer agrees)
- Test: `crates/paigasus-helikon-core/tests/tool_exec.rs`

- [ ] **Step 1: Write the failing test and move one test**

- Add `unknown_tool_skips_the_permission_check`: `noop_run_context::<()>().with_permission_policy(Arc::new(DenyAll))` (a local policy that returns `Deny { reason: "no".into() }`), no tools, call `pay`. Assert `outcome.result == Err("unknown tool: pay".to_owned())` and `event.is_none()`.
- In `deferred_denial_keeps_the_prompt_without_redaction`, register `MockTool::new("pay", serde_json::json!({}))` in `tools`. Keep the assertions.

- [ ] **Step 2: Run it and confirm that it fails**

Run: `cargo test -p paigasus-helikon-core --test tool_exec`
Expected: `unknown_tool_skips_the_permission_check` FAILS (result is `permission denied: no`, event is `Some`).

- [ ] **Step 3: Move the unknown-tool return before `authorize_tool`**

Resolve the tool first; on `None` return `(ToolCallOutcome { call_id, result: Err(format!("unknown tool: {}", call.name)) }, None)`. Then the effect is `tool.effect()` with no `SideEffect` fallback. Rewrite the doc comment (lines 48-52): an unknown tool name returns `unknown tool: {name}` at once, with no authorize step and no event.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p paigasus-helikon-core --test tool_exec && cargo test -p paigasus-helikon-runtime-temporal --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-core/src/tool_exec.rs crates/paigasus-helikon-core/tests/tool_exec.rs crates/paigasus-helikon-runtime-temporal/src/activities.rs
git commit -m "fix(core): SMA-903 skip the authorize step for an unknown tool in execute_tool_call"
```

(Leave `activities.rs` out of `git add` if you did not change it.)

### Task 5: CHANGELOGs and book

**Files:**
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md` (the `Unreleased` section; copy the structure of the SMA-871 entry near line 31)
- Modify: `crates/paigasus-helikon-runtime-temporal/CHANGELOG.md` (the same; SMA-871 entry near line 31)
- Modify: `docs/book/src/concepts/agent-loop.md` (about line 51, and the error list about lines 57-63)
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md` ("How they compose", about lines 340-345)

- [ ] **Step 1: Write the entries**

Cover every item of spec §6 "Upgrade notes" in the core CHANGELOG, as "Fixed" plus "Upgrade notes". The temporal CHANGELOG covers the replay break, the drain or blue-green advice, the `AgentError::Other` shape, and the result-text change for a new activity. The book gets: the no-tools case and the new error with its Temporal shape in `agent-loop.md`; one sentence in "How they compose" that a call to an unknown tool skips the hook, the permission check and the approval.

- [ ] **Step 2: Verify the docs**

Run: `npx markdownlint-cli2 crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-runtime-temporal/CHANGELOG.md docs/book/src/concepts/agent-loop.md docs/book/src/concepts/permissions-guardrails-hooks.md` (confirm "Linting: 4 file(s)") and `mdbook build docs/book`.
Expected: no errors.

- [ ] **Step 3: Commit**

```bash
git add crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-runtime-temporal/CHANGELOG.md docs/book/src/concepts/agent-loop.md docs/book/src/concepts/permissions-guardrails-hooks.md
git commit -m "docs(core): SMA-903 add upgrade notes and book text for unregistered tool calls"
```

### Final verification

- [ ] Run the CI gates from `CLAUDE.md`: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`, and `bash scripts/check-breaking-cascade.sh`. Expected: all pass.
- [ ] `git log --oneline origin/main..HEAD` shows the spec, plan and five task commits, all with the `SMA-903` prefix.
