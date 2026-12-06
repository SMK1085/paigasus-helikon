# SMA-871 tool_choice None loop guard Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** When the agent's `model_settings.tool_choice` is `Some(ToolChoice::None)`, no tool call or handoff call of a model turn runs, and the run fails with the new `AgentError::ToolCallsForbidden`.

**Architecture:** One new arm in the pure `transition()` function in `crates/paigasus-helikon-core/src/loop_state.rs`, placed after the `MalformedOutput` and `Length`/`ContentFilter` arms and before the fan-out arm. It reuses `fail_turn`. Both drivers (local `agent.rs`, Temporal `driver.rs`) call `transition()`, so no driver code changes. No provider code changes.

**Tech Stack:** Rust 1.94 MSRV, `thiserror`, tokio tests, mdBook.

**Spec:** `docs/superpowers/specs/2026-12-05-sma-871-no-tool-call-under-tool-choice-none-design.md`

## Global Constraints

- Worktree root: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-871`. Use absolute paths under it for every Write/Edit. `cd "$WT" || exit 1` before shell commands.
- Never run git commands that move HEAD or switch branches (`checkout`, `switch`, `reset`, `rebase`, `stash`). Stage files by explicit path; never `git add -A` or `git add .`.
- Commit messages: `<type>(<scope>): SMA-871 <lowercase subject>`, ending with the line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Scopes used here: `core`, `runtime-temporal`, `docs` (the allowlist in `.versionrc` has no `book` scope).
- Before each commit run `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings` for the touched crate.
- Work synchronously in the foreground. Do not background cargo runs. Do not end a task until the commands reached a terminal status.
- Error `Display` text, exact: `tool_choice is ToolChoice::None, but the model called tools, so the tool calls were not run: {names}` where `{names}` is `crate::model::cap_names(tool_names)`.
- Prose in docs and CHANGELOG uses ASD-STE100 Simplified Technical English (short sentences, active voice, no idiom).
- The rule reads `ctx.model_settings.tool_choice`; compare with `== Some(ToolChoice::None)` (`ToolChoice` derives `PartialEq`).

## Review Focus

- A Gemini-shaped turn: a tool call with `FinishReason::Stop` (not `ToolCalls`) under `ToolChoice::None` must fail. Test in Task 1 and Task 2.
- A handoff call under `ToolChoice::None` must not give `NextAction::Handoff`. Test in Task 1.
- A turn with text and a tool call: the text still goes out as `MessageOutput` before `RunFailed`. Test in Task 1 and Task 2.
- `tool_choice` unset (`Option::None`) must not trigger the rule; an unknown tool call then still gets the `unknown tool: x` result. Test in Task 1 and Task 2.
- A refused call must not be stored in the session as `ToolCalled`. Test in Task 2.

---

### Task 1: The guard arm and the error variant

**Files:**
- Modify: `crates/paigasus-helikon-core/src/agent.rs` (add the variant to `AgentError`, after `MalformedModelTurn`, about line 2033)
- Modify: `crates/paigasus-helikon-core/src/loop_state.rs` (new arm after the `Length`/`ContentFilter` arm, about line 344; doc of `TransitionCtx.model_settings`, about line 196)
- Modify: `crates/paigasus-helikon-core/src/model.rs` (doc of `ToolChoice::None`, about line 605)
- Test: `crates/paigasus-helikon-core/tests/transition_unit.rs`

**Interfaces:**
- Produces: `AgentError::ToolCallsForbidden { tool_names: Vec<String> }`, `#[non_exhaustive]` variant, field doc "Names of the tool calls the loop did not run.", variant doc per spec §4. Re-exported through the existing `AgentError` export.

- [ ] **Step 1: Write the failing tests in `transition_unit.rs`**

Add a helper `fn none_settings() -> ModelSettings` that returns `ModelSettings::new()` with `tool_choice = Some(ToolChoice::None)` (add `ToolChoice` to the import). State for all: `LoopState::CallingModel { turn: 0, usage: TokenUsage::default() }`. Tests:

- `tool_choice_none_fails_a_tool_call_turn`: items = assistant text "x" + `Item::ToolCall { call_id: "c1", name: "search", args: json!({}) }`, `FinishReason::ToolCalls`. Assert `next_state` matches `LoopState::Failed(AgentError::ToolCallsForbidden { ref tool_names, .. })` with `tool_names == ["search"]`; `next_action` matches `NextAction::Terminate`; events are exactly `[MessageOutput, RunFailed]` in that order; `RunFailed.error` contains `"ToolChoice::None"` and `"search"`; no event is `ToolCallItem`.
- `tool_choice_none_fails_a_stop_turn_with_a_tool_call`: same, `FinishReason::Stop`, no text item; events are exactly `[RunFailed]`.
- `tool_choice_none_blocks_a_handoff_call`: ctx with `handoffs` holding one `HandoffDef` (follow the existing handoff tests in this file for construction) and a tool call to its `tool_name`. Assert `Failed(ToolCallsForbidden { .. })` and `NextAction::Terminate` (not `Handoff`).
- `tool_choice_none_keeps_tool_calls_not_run_for_a_length_turn`: tool call + `FinishReason::Length` → `Failed(AgentError::ToolCallsNotRun { .. })`.
- `tool_choice_none_text_turn_completes`: text only, `FinishReason::Stop` → `LoopState::Done { .. }` (match how `model_response_without_tool_calls_terminates` asserts done).
- `tool_choice_none_text_turn_with_output_type_finalizes`: text only, ctx `output: Some(&OutputType::from_schema::<Answer>())` → `LoopState::Finalizing { .. }`.
- `unset_and_auto_tool_choice_still_execute_tools`: for `tool_choice` in `[None, Some(ToolChoice::Auto)]`, a tool-call turn → `LoopState::ExecutingTools { .. }`.
- `call_model_request_carries_ctx_tool_choice`: for `TransitionInput::Start` with `none_settings()`, the `NextAction::CallModel { request }` has `request.model_settings.tool_choice == Some(ToolChoice::None)`; also for the request built after a `ToolResults` input (follow the existing tool-results test for that input shape) with `Some(ToolChoice::Auto)`.

- [ ] **Step 2: Run and confirm the new tests fail**

Run: `cargo test -p paigasus-helikon-core --test transition_unit tool_choice`
Expected: compile error "no variant named `ToolCallsForbidden`".

- [ ] **Step 3: Add the variant in `agent.rs`**

Use `#[error("tool_choice is ToolChoice::None, but the model called tools, so the tool calls were not run: {}", crate::model::cap_names(.tool_names))]`.

- [ ] **Step 4: Add the arm in `loop_state.rs`**

Pattern: `(LoopState::CallingModel { .. }, TransitionInput::ModelResponse { items, .. }) if ctx.model_settings.tool_choice == Some(ToolChoice::None) && items.iter().any(|i| matches!(i, Item::ToolCall { .. }))`, body `fail_turn(&items, AgentError::ToolCallsForbidden { tool_names: tool_call_names(&items) })`. Comment above the arm: the rule, that it blocks handoff calls too (one unit), and the invariant (the request for this turn was built from `ctx.model_settings`; a per-turn override must keep the two equal). Place it directly after the `Length`/`ContentFilter` arm.

- [ ] **Step 5: Update the rustdoc**

`ToolChoice::None`: add "The agent loop enforces this: a model turn with a tool call fails the run with `AgentError::ToolCallsForbidden`." (intra-doc link `[`crate::AgentError::ToolCallsForbidden`]`). `TransitionCtx.model_settings`: add that it also drives the `ToolChoice::None` rule, so a driver must pass the settings it built the request with.

- [ ] **Step 6: Run the tests**

Run: `cargo test -p paigasus-helikon-core --test transition_unit` then `cargo test -p paigasus-helikon-core`
Expected: all PASS.

- [ ] **Step 7: Lint, docs and commit**

Run: `cargo fmt --all`, `cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps`. All clean.

```bash
git add crates/paigasus-helikon-core/src/agent.rs crates/paigasus-helikon-core/src/loop_state.rs crates/paigasus-helikon-core/src/model.rs crates/paigasus-helikon-core/tests/transition_unit.rs
git commit -m "fix(core): SMA-871 fail the run when the model calls a tool under tool_choice none"
```

### Task 2: End-to-end tests through `LlmAgent`

**Files:**
- Create: `crates/paigasus-helikon-core/tests/tool_choice_none.rs`

**Interfaces:**
- Consumes: `AgentError::ToolCallsForbidden { tool_names }` (Task 1). Test helpers from `tests/common/mod.rs` (`MockModel::with_scripts`, `MockTool::new`, its call counter as used in `tests/tool_calls_not_run.rs`).

Follow `tests/tool_calls_not_run.rs` for structure (`#[path = "common/mod.rs"] mod common;`, `agent_for`, `run_error`). The agent builder gets `.model_settings(s)` with `s.tool_choice = Some(ToolChoice::None)`. The script is `ToolCallDelta { call_id: "c1", name: Some("search"), args_delta: "{}" }` + `Finish { reason: FinishReason::Stop }`.

- [ ] **Step 1: Write the tests**

- `registered_tool_does_not_run_under_tool_choice_none`: the run error is `RunError` wrapping `AgentError::ToolCallsForbidden { tool_names }` with `["search"]` (match how `run_error` results are inspected in `tool_calls_not_run.rs`); the `MockTool` call count is 0.
- `events_end_with_run_failed_and_no_tool_call_item`: script with a `TextDelta` "x" before the call. Collect events: no `ToolCallItem`, last event is `RunFailed`, a `MessageOutput` comes before it, a `ModelUsage` (if the mock emits usage; else skip that check and note it) comes before `MessageOutput`.
- `refused_call_is_not_recorded_in_the_session`: copy `cut_call_is_not_recorded_in_the_session`, with the `ToolChoice::None` agent and the Stop script. Same assertions (a `UserMessage` exists; no `ToolCalled`/`ToolReturned`).
- `unknown_tool_without_tools_does_not_run_and_continues`: an agent with no tools and `tool_choice` unset; scripts: turn 1 = call to `x` + `Finish(ToolCalls)`, turn 2 = text "done" + `Finish(Stop)`. The run succeeds; the second model request (from `MockModel`'s recorded requests, if the mock records them; else assert the run completes with output "done") holds a `ToolResult` whose content contains `unknown tool: x`.

- [ ] **Step 2: Run the tests**

Run: `cargo test -p paigasus-helikon-core --test tool_choice_none`
Expected: all PASS (Task 1 already holds the guard). A red test here means the guard misses a driver path: stop and report, do not change the test.

- [ ] **Step 3: Mutation check**

Temporarily change the arm's guard in `loop_state.rs` to `false &&`. Run the same command. Expected: `registered_tool_does_not_run_under_tool_choice_none`, `events_end_with_run_failed_and_no_tool_call_item` and `refused_call_is_not_recorded_in_the_session` FAIL. Revert the change and confirm `git diff crates/paigasus-helikon-core/src/loop_state.rs` is empty.

- [ ] **Step 4: Lint and commit**

```bash
git add crates/paigasus-helikon-core/tests/tool_choice_none.rs
git commit -m "test(core): SMA-871 prove a tool call under tool_choice none does not run"
```

### Task 3: Temporal driver test

**Files:**
- Modify: `crates/paigasus-helikon-runtime-temporal/src/driver.rs` (tests module, after `length_turn_with_tool_call_finishes_failed_without_tools`, about line 702)

- [ ] **Step 1: Write the test `tool_choice_none_turn_with_tool_call_finishes_failed_without_tools`**

Copy `length_turn_with_tool_call_finishes_failed_without_tools`. The plan is `plan_no_tools()` with `model_settings.tool_choice = Some(ToolChoice::None)`; the turn's reason is `FinishReason::Stop`. Assert `DriverEffect::Finished` (no `ExecuteTools`), status `AgentFailed(ErrorKindPayload::Other { message })`, `message` contains `"ToolChoice::None"` and `"search"`.

- [ ] **Step 2: Run**

Run: `cargo test -p paigasus-helikon-runtime-temporal --lib tool_choice_none`
Expected: PASS. Mutation check as in Task 2 Step 3 (expect FAIL with the guard disabled), then revert.

- [ ] **Step 3: Lint and commit**

Run `cargo clippy -p paigasus-helikon-runtime-temporal --all-features --all-targets -- -D warnings`.

```bash
git add crates/paigasus-helikon-runtime-temporal/src/driver.rs
git commit -m "test(runtime-temporal): SMA-871 pin the tool_choice none guard in the durable driver"
```

### Task 4: Book and upgrade notes

**Files:**
- Modify: `docs/book/src/concepts/agent-loop.md` (new paragraph after the `MalformedOutput` paragraph, line 55)
- Modify: `docs/book/src/concepts/model-providers.md` (one line, only if the page describes `ToolChoice::None` or `tool_choice`; otherwise no change, and say so in the report)
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md` (`### Upgrade notes` under `## [Unreleased]`)
- Modify: `crates/paigasus-helikon-runtime-temporal/CHANGELOG.md` (`### Upgrade notes` under `## [Unreleased]`)

- [ ] **Step 1: Book paragraph**

Content (STE, follow the style of line 55): the rule; the error `AgentError::ToolCallsForbidden`; that a handoff call does not run either; the five error shapes of spec §4 ("To detect a refused call, match these errors: …"); that a streaming client can already have received the tool call deltas before `RunFailed`.

- [ ] **Step 2: CHANGELOG upgrade notes**

Follow the SMA-864 format (commit `a6733273`, core CHANGELOG). Core: replay-breaking for an in-flight Temporal run with a `ToolChoice::None` turn that holds a tool call (not Bedrock runs); drain or blue-green; the behaviour change (before: the tool ran, or an unknown name got `unknown tool` and the run continued; now: `ToolCallsForbidden`); Bedrock keeps `AgentError::Model(ModelError::Other(..))`; on Temporal the error arrives as `AgentError::Other` with the same text. Temporal CHANGELOG: the replay break and the `AgentError::Other` shape, with a pointer to "Upgrade Discipline and Determinism".

- [ ] **Step 3: Verify**

Run: `mdbook build docs/book` (clean, linkcheck passes) and `npx markdownlint-cli2 docs/book/src/concepts/agent-loop.md docs/book/src/concepts/model-providers.md crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-runtime-temporal/CHANGELOG.md` (confirm "Linting: N files" with N > 0, 0 errors).

- [ ] **Step 4: Commit**

```bash
git add docs/book/src/concepts/agent-loop.md crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-runtime-temporal/CHANGELOG.md   # plus model-providers.md if changed
git commit -m "docs(docs): SMA-871 document the tool_choice none guard and its upgrade notes"
```

### Final check (after all tasks)

Run the CI gates from `CLAUDE.md` for the touched crates: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test -p paigasus-helikon-core -p paigasus-helikon-runtime-temporal --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`, `bash scripts/check-breaking-cascade.sh` if it runs locally.
