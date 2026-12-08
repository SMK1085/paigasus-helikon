# SMA-909 Output Type + Handoffs + No Tools Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An agent with an output type, handoffs and no tools gets a normal first turn with its transfer tools, not a direct finalizing turn.

**Architecture:** One guard change in the `Start` arm of `transition_inner`. Pure-function tests pin the new transitions, and one `LlmAgent` test proves the handoff runs end to end. Docs and the core CHANGELOG get the behaviour change.

**Tech Stack:** Rust (edition from workspace), tokio tests, `paigasus-helikon-core`.

**Spec:** `docs/superpowers/specs/2026-12-08-sma-909-output-type-handoffs-no-tools-design.md`

## Global Constraints

- Commit format: `<type>(<scope>): SMA-909 <lowercase message>`. Use `fix(core)` for code, `docs(book)` / `docs(core)` for docs, `docs(spec)` / `docs(plan)` for the design artifacts. Check `.versionrc` for the scope allowlist.
- Do not edit the released `## [0.9.4]` CHANGELOG section. Write only under `## [Unreleased]`.
- No public API change. No version bump by hand (release-plz does the patch bump).
- Write all prose (docs, CHANGELOG, comments) in ASD-STE100 Simplified Technical English: short sentences, active voice, one idea per sentence.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings`.
- Git safety: never run `git checkout`, `git switch`, `git reset`, `git stash` or any command that moves HEAD or a branch. Work synchronously in the foreground; do not background long cargo runs.
- Stage files by explicit path. Never `git add -A` or `git add .`.

## Review Focus

1. A handoff target with the same output type: `collect_typed::<T>()` must return the target's value — Task 1, Step 5 test.
2. `max_turns = 1` with the new two-call path: the run must not fail with `MaxTurnsExceeded` — Task 1, test 4.
3. Caller `tool_choice` on the first turn: it must reach the model unchanged (before, `constrained_settings` cleared it) — Task 1, test 1.
4. An agent with no handoffs must keep the one-call shortcut — Task 1, test 5.
5. Temporal must not change — Task 2, Step 3 (optional test extension).

---

### Task 1: Fix the `Start` guard, with transition and end-to-end tests

**Files:**
- Modify: `crates/paigasus-helikon-core/src/loop_state.rs` (`Start` arm guard at ~line 277; `ToolCallsWithoutTools` arm comment at ~lines 367-371)
- Test: `crates/paigasus-helikon-core/tests/transition_unit.rs` (new tests near `output_type_without_tools_starts_finalizing`, ~line 1618)
- Test: `crates/paigasus-helikon-core/tests/handoff.rs` (new test after `triage_routes_to_budgeting_not_investing`)

**Interfaces:**
- Consumes: existing `transition`, `TransitionCtx { tools, model_settings, max_turns, conversation, output, handoffs }`, `HandoffDef { tool_name, target, description }`, `OutputType::from_schema::<Answer>()`, helpers `call_item`, `assert_matches!` in `transition_unit.rs`; `MockModel::with_scripts`, `transfer_turn`, `text_turn`, `ctx()` in `handoff.rs`; `LlmAgentBuilder::output_type::<T>()`; `RunResultStreaming::collect_typed::<T>()`.
- Produces: nothing new for later tasks.

Use one `HandoffDef` in all new transition tests:
`tool_name: "transfer_to_budgeting_specialist"`, `target: "budgeting specialist"`, `description: "Handles budgeting."`. A small local helper `fn budgeting_handoff() -> Vec<HandoffDef>` is fine.

- [ ] **Step 1: Write the failing transition tests in `transition_unit.rs`**

1. `output_type_with_handoff_and_no_tools_starts_normal_turn`: `tools: &[]`, `output: Some(&OutputType::from_schema::<Answer>())`, `handoffs: &budgeting_handoff()`, settings with `tool_choice = Some(ToolChoice::Auto)`, state `CallingModel { turn: 0 }`, input `Start`. Assert:
   - `outcome.next_state` matches `LoopState::CallingModel { turn: 0, .. }`
   - `outcome.next_action` is `NextAction::CallModel { request }` where `request.tools.len() == 1`, `request.tools[0].name == "transfer_to_budgeting_specialist"`, `request.model_settings.tool_choice == Some(ToolChoice::Auto)` (use `matches!` if `ToolChoice` lacks `PartialEq`), `request.model_settings.response_format.is_none()`
   - events contain `AgentEvent::TurnStarted { turn: 0 }`
2. `output_type_with_handoff_text_turn_then_finalizes`: same ctx, state `CallingModel { turn: 0 }`, input `ModelResponse { items: vec![assistant text "ok"], finish_reason: FinishReason::Stop, usage: default }`. Assert `next_state` matches `Finalizing { turn: 1, .. }`, request `tools.is_empty()`, and `response_format` matches `Some(ResponseFormat::JsonSchema { strict: true, .. })`.
3. `output_type_with_handoff_transfer_call_applies_handoff`: same ctx, input `ModelResponse { items: vec![call_item("c1", "transfer_to_budgeting_specialist")], finish_reason: FinishReason::ToolCalls, .. }`. Assert `next_state` matches `LoopState::ApplyingHandoff { target, .. }` with `target == "budgeting specialist"`, and `next_action` matches `NextAction::Handoff`.
4. `output_type_with_handoff_max_turns_one_still_finalizes`: same as test 2 but `max_turns: 1`. Assert `next_state` matches `Finalizing { turn: 1, .. }` (not `Failed`).
5. Extend `output_type_without_tools_starts_finalizing`: also assert the `CallModel` request has `tools.is_empty()` and `response_format` matches `Some(ResponseFormat::JsonSchema { .. })`.

Check field names of `ToolDef` (`name`), `ModelRequest` and `ApplyingHandoff` in `src/` before writing the assertions.

- [ ] **Step 2: Run the tests and see tests 1 fail**

Run: `cargo test -p paigasus-helikon-core --test transition_unit output_type_with`
Expected: `output_type_with_handoff_and_no_tools_starts_normal_turn` FAILS (state is `Finalizing`). Tests 2-4 already pass (they cover existing arms and pin them). Test 5 passes.

- [ ] **Step 3: Write the failing end-to-end test in `handoff.rs`**

`output_type_triage_without_tools_hands_off`: define `#[derive(serde::Deserialize, schemars::JsonSchema, Debug, PartialEq)] struct Answer { value: u32 }` (check that `handoff.rs` can use `serde` and `schemars` as dev-dependencies; `collect_typed.rs` already does).
- Target `budgeting`: `.name("budgeting specialist")`, `.description("Handles budgeting questions.")`, `.output_type::<Answer>()`, no tools, no handoffs, model script `vec![text_turn("{\"value\":7}")]` (the target starts with its finalizing turn, so one turn).
- `triage`: `.name("triage")`, `.output_type::<Answer>()`, `.handoff(budgeting)`, no tools, model script `vec![transfer_turn("transfer_to_budgeting_specialist")]`.
- Run with `AgentInput::from_user_text("How do I budget?")`, collect with `RunResultStreaming::new(stream).collect_typed::<Answer>()`.
- Assert `result.final_output == Answer { value: 7 }`, and `result.events` holds `AgentEvent::HandoffItem { from, to }` with `from == "triage"` and `to == "budgeting specialist"`.

If the builder's typestate makes `.output_type` before `.handoff` awkward, use the order that compiles.

- [ ] **Step 4: Run it and see it fail**

Run: `cargo test -p paigasus-helikon-core --test handoff output_type_triage_without_tools_hands_off`
Expected: FAIL (no handoff; the transfer call arrives on the finalizing turn and the run fails or the script is exhausted).

- [ ] **Step 5: Implement the fix in `loop_state.rs`**

Change the `Start` arm guard from `Some(out) if ctx.tools.is_empty()` to `Some(out) if ctx.tools.is_empty() && ctx.handoffs.is_empty()`. Update the comment on the `ToolCallsWithoutTools` arm: replace "An agent with an output type and no tools never reaches this arm: its `Start` goes to `Finalizing`." with "An agent with an output type, no tools and no handoffs never reaches this arm: its `Start` goes to `Finalizing`."

- [ ] **Step 6: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-core --test transition_unit --test handoff`
Expected: all PASS.

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: all PASS (no other test relied on the old shortcut).

- [ ] **Step 7: fmt, clippy, commit**

```bash
cargo fmt --all
cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-core/src/loop_state.rs crates/paigasus-helikon-core/tests/transition_unit.rs crates/paigasus-helikon-core/tests/handoff.rs
git commit -m "fix(core): SMA-909 offer handoffs on the first turn of an agent with an output type and no tools"
```

---

### Task 2: Docs, CHANGELOG upgrade notes, Temporal check

**Files:**
- Modify: `docs/book/src/concepts/agent-loop.md` (lines ~49 and ~55)
- Modify: `docs/book/src/concepts/structured-output-builder.md` (the finalizing-turn section, ~lines 119-130)
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md` (under `## [Unreleased]`, line 8)
- Optional test: `crates/paigasus-helikon-runtime-temporal/src/driver.rs` (`conversation_appends_are_applied`, ~line 625)

**Interfaces:**
- Consumes: the behaviour from Task 1.
- Produces: nothing.

- [ ] **Step 1: Update `agent-loop.md`**

- Line ~49, after "With an `output_type` configured, the loop adds a `Finalizing` … turn before `Done`.": add "An agent with an output type, no tools and no handoffs starts with the finalizing turn. An agent with handoffs first gets a normal turn with its transfer tools, as an agent with tools does."
- Line ~55: change "An agent with tools does not fail in this way." to "An agent with tools or handoffs does not fail in this way." Remove "An agent with an output type and no tools does not change."

- [ ] **Step 2: Update `structured-output-builder.md`**

In the finalizing-turn section, add: "After a handoff, the answer of the target agent is the final output of the run. The output type of the parent does not apply. `collect_typed::<T>()` fails if the target has no output type or a different one. Use `collect()`, or give each target the same output type."

- [ ] **Step 3 (optional): Pin the Temporal path**

In `conversation_appends_are_applied`, replace `assert_matches!(d.next_effect(), DriverEffect::CallModel(_));` on the finalizing turn with a match that asserts `request.tools.is_empty()` and `request.model_settings.response_format.is_some()`. Skip this step if the request is not reachable in a few lines.
Run: `cargo test -p paigasus-helikon-runtime-temporal --lib conversation_appends_are_applied` → PASS.

- [ ] **Step 4: Write the CHANGELOG upgrade notes**

Under `## [Unreleased]` in `crates/paigasus-helikon-core/CHANGELOG.md`, add `### Upgrade notes` with these points (STE, one idea per bullet):
- An agent with an output type, handoffs and no tools now gets a normal first turn with its transfer tools. Before, it went directly to the finalizing turn and could never hand off. This corrects the 0.9.4 note "An agent with an output type and no tools does not change. It starts with the finalizing turn." That note is true only for an agent with no handoffs.
- Such an agent now makes two model calls when it does not hand off. The finalizing turn moves from turn 0 to turn 1. There is one more `MessageOutput`, `ModelUsage`, `agent.turn` span and `gen_ai.chat` span. `OnTurnStart` fires two times. A hook that acts on a turn number can now trigger.
- With `max_turns = 1`, the run still succeeds with two calls. A call to an unknown tool on turn 0 now fails with `MaxTurnsExceeded`. Before, it went to the repair turn.
- A caller `ToolChoice` now reaches the first turn. With `ToolChoice::Required` or `ToolChoice::Tool(..)`, every run hands off. With `ToolChoice::None`, the first turn is an extra call with no handoff.
- After a handoff, the target's answer is the final output. The parent's output type does not apply. `collect_typed::<T>()` fails if the target has no output type or a different one.
- These agents change too, when they have an output type and no tools: `SwarmAgent` members (a member can now hand off, so another member can give the answer), `AgentAsTool` sub-agents, workflow children and graph nodes.
- The change is not replay-breaking on `paigasus-helikon-runtime-temporal`, because that runtime refuses handoffs. A custom durable driver that passes handoffs to `TransitionCtx` gets a different `Start` result for a run in progress. Drain such runs before the upgrade.

- [ ] **Step 5: Verify docs build and lint**

Run: `npx markdownlint-cli2 docs/book/src/concepts/agent-loop.md docs/book/src/concepts/structured-output-builder.md crates/paigasus-helikon-core/CHANGELOG.md` → confirm "Linting: 3 file(s)" and 0 errors.
Run: `mdbook build docs/book` (if `mdbook` is installed) → no errors.

- [ ] **Step 6: Commit**

```bash
git add docs/book/src/concepts/agent-loop.md docs/book/src/concepts/structured-output-builder.md crates/paigasus-helikon-core/CHANGELOG.md
# add driver.rs only if Step 3 was done
git commit -m "docs(core): SMA-909 document the first turn of an agent with an output type and handoffs"
```
