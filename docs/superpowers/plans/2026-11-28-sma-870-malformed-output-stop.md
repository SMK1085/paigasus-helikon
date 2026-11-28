# SMA-870 Malformed-Output Stop Reason Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A provider stop reason that reports malformed output becomes `FinishReason::MalformedOutput(raw)`, and the loop never runs that turn's tool calls and never accepts that turn as the final answer.

**Architecture:** Core gets one `FinishReason` variant and one `AgentError` variant. The pure `transition` function gets one `CallingModel` arm and one validation rule in `Finalizing` / `RepairingOutput`; the local driver gets one extra match arm. Bedrock, Gemini and LiteLLM map their raw values to the new variant. Temporal gets tests only.

**Tech Stack:** Rust (MSRV 1.94), serde, thiserror, `aws-sdk-bedrockruntime`, tokio tests, release-plz.

**Spec:** `docs/superpowers/specs/2026-11-28-sma-870-malformed-tool-call-stop-design.md` (approved 2026-11-28). Read it before any task.

## Global Constraints

- Worktree: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-870`, branch `feature/sma-870-decide-the-loop-rule-for-a-malformed-tool`. Run every command from there (`cd "$WT" || exit 1`). Never run `git checkout`, `switch`, `reset`, `stash`, `merge` or `rebase`.
- Work synchronously in the foreground. Do not end a task until every command has a final status.
- Variant: `FinishReason::MalformedOutput(String)`; serde form `{"MalformedOutput":"<raw>"}`.
- Error: `AgentError::MalformedModelTurn { finish_reason: FinishReason }`, `#[non_exhaustive]`, text exactly: `the model turn ended with {finish_reason:?} and held no complete tool call, so the run failed`.
- Validation text in `Finalizing` / `RepairingOutput`, exactly: `the provider reported malformed output ({raw})`.
- Synthetic test note, exactly: `SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870)`.
- Commit format: `<type>(<scope>): SMA-870 <lowercase subject>`. Scopes: `core`, `providers`, `runtime-temporal`, `docs`, `release`. Never `providers-bedrock` / `providers-gemini`. End each message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Never `git add -A` (`.env` is not ignored). Add explicit paths.
- Before each commit: `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings` for every crate the task touched.

## Review Focus

1. **Bedrock structured-output synthesis + `malformed_tool_use`.** With `synthesizing = true`, the stop must give `Finish(MalformedOutput)`, not `Err` and not `Finish(Stop)`, so the loop can repair. Test in Task 4.
2. **A malformed turn's tool call must not be stored in the session.** The SMA-864 cut-call session test has a malformed twin. Test in Task 3.
3. **`Finalizing` turn with both a tool call and `MalformedOutput`.** The malformed message comes first in `schema_errors`, then the tool-call message. Test in Task 2.
4. **Max-turns precedence.** At `turn >= max_turns`, `MaxTurnsExceeded` still wins over the new arm. Test in Task 2.
5. **Gemini malformed stop with no content parts.** A chunk with only `finishReason` must give `Finish(MalformedOutput)` and no `ToolCallDelta`. Covered by the Task 4 table test (it sends a chunk with no content).

---

### Task 1: Core API — the variant and the error

**Files:**
- Modify: `crates/paigasus-helikon-core/src/model.rs:353-366` (`FinishReason`)
- Modify: `crates/paigasus-helikon-core/src/agent.rs:1860-1875` (`AgentError`, the `ToolCallsNotRun` doc)
- Create: `crates/paigasus-helikon-core/tests/malformed_output.rs`

**Interfaces:**
- Produces: `FinishReason::MalformedOutput(String)`; `AgentError::MalformedModelTurn { finish_reason: FinishReason }`.

- [ ] **Step 1: Write the failing tests** in `tests/malformed_output.rs`:

```rust
#[test]
fn malformed_output_serde_form_is_externally_tagged() {
    let r = FinishReason::MalformedOutput("x".into());
    let j = serde_json::to_value(&r).unwrap();
    assert_eq!(j, serde_json::json!({"MalformedOutput": "x"}));
    assert_eq!(serde_json::from_value::<FinishReason>(j).unwrap(), r);
}

#[test]
fn malformed_model_turn_display_text() {
    let e = AgentError::MalformedModelTurn {
        finish_reason: FinishReason::MalformedOutput("malformed_tool_use".into()),
    };
    assert_eq!(
        e.to_string(),
        "the model turn ended with MalformedOutput(\"malformed_tool_use\") and held no complete tool call, so the run failed"
    );
}
```

If `AgentError::MalformedModelTurn` cannot be built outside the crate because of `#[non_exhaustive]`, move the Display test into the `#[cfg(test)]` module of `agent.rs` (next to the `err(..)` tests at about line 2293) and keep only the serde test here.

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-core --test malformed_output`. Expected: compile error (no variant).
- [ ] **Step 3: Implement.** Add the variant after `ContentFilter`, with the doc comment from spec §4.1. Add `MalformedModelTurn` before `Other` in `AgentError`, with the doc comment and `#[error(..)]` from spec §4.2 and the text in Global Constraints. Extend the `ToolCallsNotRun` doc comment: "(`Length`, `ContentFilter`, `MalformedOutput`, or a stream with no `Finish`)". In the `MalformedOutput` doc, add one line: "To detect every malformed failure, match both `ToolCallsNotRun { finish_reason: Some(MalformedOutput(_)), .. }` and `MalformedModelTurn`."
- [ ] **Step 4: Run** the same command. Expected: PASS. Then `cargo build --workspace --all-features` — expected: builds (no exhaustive match breaks).
- [ ] **Step 5: Commit** `feat(core): SMA-870 add finish reason malformed output and the malformed model turn error`.

### Task 2: Core loop rule in `transition`

**Files:**
- Modify: `crates/paigasus-helikon-core/src/loop_state.rs` (new arm near line 287; validation at about lines 546-576 and 616-644)
- Test: `crates/paigasus-helikon-core/tests/transition_unit.rs` (append after line 975; reuse `respond`, `assert_not_run`, `call_item`, `cut_turn_text`)

**Interfaces:**
- Consumes: Task 1 variants.

- [ ] **Step 1: Write the failing tests** (`malformed()` = `FinishReason::MalformedOutput("malformed_tool_use".into())`):
  - `malformed_with_tool_call_fails_without_running_it`: `respond(vec![call_item("1","search")], malformed(), &[])` → `assert_not_run(&o, malformed(), &["search"])`.
  - `malformed_with_handoff_only_fails_without_handoff`: handoff def as in `length_with_text_and_handoff_fails_without_handoff`, items `[call_item("c1","transfer_to_budgeting_specialist")]` → `assert_not_run(.., &["transfer_to_budgeting_specialist"])`; no `ApplyingHandoff`.
  - `malformed_text_only_fails_with_malformed_model_turn`: items `[cut_turn_text()]` → `next_state` is `Failed(AgentError::MalformedModelTurn { finish_reason })` with `finish_reason == malformed()`; `events == [MessageOutput, RunFailed]`; `next_action` is `Terminate`; `conversation_appends` empty.
  - `malformed_no_items_fails_with_malformed_model_turn`: items `[]` → same state; `events == [RunFailed]`.
  - `malformed_at_max_turns_reports_max_turns`: state `CallingModel { turn: max_turns, .. }` → `Failed(MaxTurnsExceeded(_))`.
  - `finalizing_malformed_valid_json_goes_to_repair`: build the `Finalizing` state with `output: Some(&OutputType::from_schema::<Answer>())` as at line 455; items = one assistant message whose text is valid `Answer` JSON; `malformed()` → `next_state` is `RepairingOutput { .. }`, an `AgentEvent::RepairStarted { attempt: 1 }` is in `events`, no `RunCompleted`.
  - `finalizing_malformed_with_tool_call_lists_both_errors`: items = valid JSON message + a tool call → `RepairingOutput`; read the repair instruction from the `CallModel` request (or the events) and assert the malformed text `the provider reported malformed output (malformed_tool_use)` comes before `model called a tool on the constrained finalizing turn`.
  - `repairing_malformed_valid_json_fails_invalid_structured_output`: `RepairingOutput` state, valid JSON text, `malformed()` → `Failed(AgentError::InvalidStructuredOutput { schema_errors, .. })` with `schema_errors[0] == "the provider reported malformed output (malformed_tool_use)"`; events contain `StructuredOutputFailed`, then `RunFailed`.
  - `other_missing_thought_signature_with_tool_call_still_executes`: `Other("MISSING_THOUGHT_SIGNATURE")` + a call → `ExecutingTools`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-core --test transition_unit` (cargo takes one name filter, so run the whole target). Expected: the new tests FAIL (the tool runs / the run completes).
- [ ] **Step 3: Implement.**
  - New arm `(LoopState::CallingModel { .. }, TransitionInput::ModelResponse { items, finish_reason: reason @ FinishReason::MalformedOutput(_), .. })`, placed directly before the SMA-864 arm (after the max-turns and `Start` arms). Pattern names `CallingModel`, no wildcard. With a tool call: same outcome as the SMA-864 arm (`ToolCallsNotRun { finish_reason: Some(reason), tool_names }`). Without: `Failed(MalformedModelTurn { finish_reason: reason })`. Events: `MessageOutput` per assistant message, then `RunFailed { error: err.to_string() }`; `Terminate`; no appends. You may extract a shared helper with the SMA-864 arm.
  - In the `Finalizing` and `RepairingOutput` arms, bind `finish_reason` instead of `..`. Build `schema_errors` as: the malformed text first (if `MalformedOutput(raw)`), then the existing tool-call text (if a tool call), then — only if both are absent — `validate_terminal(out, &content)`. Everything after the `validation` value stays as is.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-core`. Expected: all PASS (old SMA-864 and structured-output tests too).
- [ ] **Step 5: Commit** `fix(core): SMA-870 fail a model turn that ends with malformed output`.

### Task 3: Core local driver

**Files:**
- Modify: `crates/paigasus-helikon-core/src/agent.rs:1526-1532` (the `not_run` match)
- Test: `crates/paigasus-helikon-core/tests/tool_calls_not_run.rs` (reuse `cut_call`, `agent_for`, `run_error`)

- [ ] **Step 1: Write the failing tests** (each with a `// SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870)` comment):
  - `malformed_turn_with_valid_args_runs_no_tool`: `cut_call(r#"{"q":"x"}"#, MalformedOutput("malformed_tool_use"))` → `tool.invocations().is_empty()`; err is `RunError::Agent(AgentError::ToolCallsNotRun { finish_reason: Some(FinishReason::MalformedOutput(_)), .. })`. This is the acceptance test; it passes after Task 2.
  - `malformed_turn_with_partial_json_reports_not_run`: `cut_call(r#"{"q":"#, ..)` → same error shape, not `AgentError::Other`. Fails before Step 3.
  - `malformed_text_turn_fails_with_malformed_model_turn`: script `[TokenDelta{"hi"}, Finish{MalformedOutput("MALFORMED_RESPONSE")}]` → `RunError::Agent(AgentError::MalformedModelTurn { .. })`.
  - `malformed_call_is_not_recorded_in_the_session`: copy `cut_call_is_not_recorded_in_the_session` (line 112) with the malformed reason and valid args; assert no `ToolCall` item in the session.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-core --test tool_calls_not_run malformed`. Expected: `malformed_turn_with_partial_json_reports_not_run` FAILS (gets `Other`).
- [ ] **Step 3: Implement.** Change the match to `crate::FinishReason::Length | crate::FinishReason::ContentFilter | crate::FinishReason::MalformedOutput(_)`. Update the comment above it to name `MalformedOutput`.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-core`. Expected: PASS.
- [ ] **Step 5: Commit** `fix(core): SMA-870 report not-run tool calls for a malformed turn with broken args`.

### Task 4: Provider mappings

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs:376-422` and the test at about line 834
- Modify: `crates/paigasus-helikon-providers-gemini/src/stream.rs:98-119` and the sweep test at about line 264
- Modify: `crates/paigasus-helikon-providers-gemini/src/live_round_trip.rs:126` (comment only)
- Modify: `crates/paigasus-helikon-providers-litellm/src/stream.rs:745-755` and the test at about line 1015

**Interfaces:**
- Consumes: `FinishReason::MalformedOutput(String)`.

- [ ] **Step 1: Write the failing tests** (each carries the SYNTHETIC note):
  - Bedrock: rename `malformed_stop_reasons_stay_other` to `malformed_stop_reasons_map_to_malformed_output`; expect `FinishReason::MalformedOutput(raw)` for both `MalformedModelOutput` and `MalformedToolUse`.
  - Bedrock: `malformed_tool_use_after_tool_block_keeps_tool_delta`: `tool_use_start(0,"tu1","search")`, `tool_delta(0,"{\"q\":\"x\"}")`, `content_block_stop(0)`, `message_stop(StopReason::MalformedToolUse)`, `metadata(..)` → output holds a `ToolCallDelta` for `tu1` and ends with `Finish { reason: MalformedOutput("malformed_tool_use") }`.
  - Bedrock: `synthesizing_malformed_tool_use_is_malformed_output`: `run(true, ..)` with the synthesized tool block (as in `synthesizing_mode_remaps_synthesized_tool_input_to_token_delta`) and `message_stop(StopReason::MalformedToolUse)` → last event is `Ok(Finish { reason: MalformedOutput("malformed_tool_use") })`.
  - Gemini: in `finish_reason_sweep_maps_cut_and_filtered_values`, replace the `MALFORMED_FUNCTION_CALL` row with `MalformedOutput`, and add rows `UNEXPECTED_TOOL_CALL`, `TOO_MANY_TOOL_CALLS`, `MALFORMED_RESPONSE` → `MalformedOutput(raw)`, and `MISSING_THOUGHT_SIGNATURE` → `Other(raw)`. Update its doc comment.
  - Gemini: `malformed_function_call_with_function_call_part`: one chunk with a `functionCall` part and `"finishReason":"MALFORMED_FUNCTION_CALL"` → `consume` yields a `ToolCallDelta`; `finish()` yields `Finish { reason: MalformedOutput("MALFORMED_FUNCTION_CALL") }` (not `ToolCalls`).
  - LiteLLM: add rows `("malformed_tool_use", MalformedOutput(..))`, `("malformed_model_output", MalformedOutput(..))` to `finish_reasons_map_leniently`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-bedrock -p paigasus-helikon-providers-gemini -p paigasus-helikon-providers-litellm --lib`. Expected: the new rows FAIL.
- [ ] **Step 3: Implement.**
  - Bedrock `finish_events`: arm `StopReason::MalformedToolUse | StopReason::MalformedModelOutput => Ok(Finish { reason: MalformedOutput(reason.as_str().to_owned()) })` before `other`. Do not extend the unnamed-block safety net. Comment: SMA-870, spec §6.
  - Gemini `finish()`: arm `"MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" | "TOO_MANY_TOOL_CALLS" | "MALFORMED_RESPONSE" => FinishReason::MalformedOutput(other.to_owned())`. The `STOP` arms stay first. Comment: `MISSING_THOUGHT_SIGNATURE` stays `Other` (a request error on our side).
  - LiteLLM: arm `"malformed_tool_use" | "malformed_model_output" => MalformedOutput(raw)`, with the comment "Bedrock raw values; LiteLLM pass-through not verified (SMA-870)".
  - `live_round_trip.rs:126`: replace the `MALFORMED_FUNCTION_CALL` example of `Other` with `LANGUAGE`, and name `MalformedOutput` in the list.
- [ ] **Step 4: Run** the Step 2 command, then `cargo test -p paigasus-helikon-providers-bedrock -p paigasus-helikon-providers-gemini -p paigasus-helikon-providers-litellm`. Expected: PASS.
- [ ] **Step 5: Commit** `fix(providers): SMA-870 map malformed-output stop reasons to the new finish reason`.

### Task 5: Temporal tests (no code change)

**Files:**
- Test: `crates/paigasus-helikon-runtime-temporal/src/payloads.rs` (test module, after line 112)
- Test: `crates/paigasus-helikon-runtime-temporal/src/driver.rs` (after `length_turn_with_tool_call_finishes_failed_without_tools`, line 675)

- [ ] **Step 1: Write the tests.**
  - `malformed_tool_use_old_other_value_still_decodes_as_other` (replay pin): serialize `ModelTurnResult(ModelTurn::new(vec![], TokenUsage::default(), FinishReason::Other("malformed_tool_use".into())))`, check the JSON holds `{"Other":"malformed_tool_use"}`, decode it back, assert `finish_reason == Other("malformed_tool_use")`. Doc: "An old history holds `Other`; a serde alias to `MalformedOutput` would change replay (SMA-870 §8)."
  - `model_turn_result_malformed_output_roundtrips`: same with `MalformedOutput("x")`; JSON holds `{"MalformedOutput":"x"}`.
  - `malformed_turn_with_tool_call_finishes_failed_without_tools`: copy the Length test at line 675 with `FinishReason::MalformedOutput("malformed_tool_use".into())`; assert `Finished(AgentFailed(Other { message }))`, `message` contains `not run` and `MalformedOutput`; never `ExecuteTools`.
  - `malformed_text_turn_finishes_failed`: same, items = one assistant message; `message` contains `held no complete tool call`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-runtime-temporal --lib malformed` (the replay pin is named `malformed_tool_use_old_other_value_still_decodes_as_other`, so the filter runs it). Expected: PASS (Tasks 1-2 already did the work). If a test fails, stop and report: the spec says no Temporal code change.
- [ ] **Step 3: Commit** `test(runtime-temporal): SMA-870 pin replay and failure of a malformed-output turn`.

### Task 6: Docs

**Files:**
- Modify: `docs/book/src/concepts/agent-loop.md:51`
- Modify: `docs/book/src/concepts/structured-output-builder.md:120-132`
- Modify: `docs/book/src/concepts/model-providers.md:55-78`
- Check: `crates/paigasus-helikon-{core,providers-bedrock,providers-gemini,providers-litellm}/README.md`

- [ ] **Step 1: Edit.** agent-loop: after the SMA-864 paragraph, one paragraph: a turn that ends with `FinishReason::MalformedOutput` never runs its tool calls; with calls it fails with `ToolCallsNotRun`, without calls it fails with `MalformedModelTurn`; match both to detect it. structured-output-builder: one sentence that a finalizing turn with `MalformedOutput` counts as a failed validation and goes to the repair turn. model-providers: one sentence that a custom `Model` emits `MalformedOutput(raw)` when the provider reports malformed output or a bad tool call. All text in ASD-STE100 Simplified Technical English.
- [ ] **Step 2: Check** the four READMEs with `grep -n "FinishReason\|Other(" <file>`. If none lists finish reasons, change nothing and say so in the task report.
- [ ] **Step 3: Run** `npx markdownlint-cli2` and `mdbook build docs/book` (if `mdbook` is installed; else report it skipped). Expected: clean.
- [ ] **Step 4: Commit** `docs(docs): SMA-870 document the malformed-output rule`.

### Task 7: Release bumps, CHANGELOGs and the full gate

**Files:**
- Modify: `crates/paigasus-helikon-core/Cargo.toml:4` (`0.8.5` → `0.8.6`), root `Cargo.toml:194` pin (`0.8.5` → `0.8.6`)
- Modify: `crates/paigasus-helikon/Cargo.toml:4` (`0.10.1` → `0.10.2`) and its self-pin in root `Cargo.toml:193`
- Modify: CHANGELOGs of core, facade, providers-bedrock, providers-gemini, providers-litellm, runtime-temporal
- Modify: `Cargo.lock`

This task is release work: use Opus (CLAUDE.md "Model routing").

- [ ] **Step 1: Bump** the versions and pins listed above. Read `docs/runbooks/release-ascend.md` and Task 9 of `docs/superpowers/plans/2026-11-27-sma-868-anthropic-rustls-no-provider.md` first, and follow the same shape.
- [ ] **Step 2: CHANGELOGs.**
  - core: a dated section `## [0.8.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.5...paigasus-helikon-core-v0.8.6) - <today>` below `## [Unreleased]`, with `### Added` (variant, error), `### Fixed` (loop rule, structured-output repair path) and `### Upgrade notes` with every point of spec §8.
  - facade: `## [0.10.2](..compare paigasus-helikon-v0.10.1...paigasus-helikon-v0.10.2) - <today>` with `### Other` (core 0.8.6).
  - Bedrock, Gemini, LiteLLM, runtime-temporal: `### Upgrade notes` under `## [Unreleased]`, with the provider-relevant points of §8 (runtime-temporal gets all of §8, including the old-worker payload-conversion failure and the reassembly path).
- [ ] **Step 3: Run** `cargo update -w` and `git diff Cargo.lock`. Expected: only the `paigasus-helikon-core` and `paigasus-helikon` version lines change.
- [ ] **Step 4: Run every CI gate** from CLAUDE.md "Common commands": `cargo fmt --all -- --check`; `cargo clippy --workspace --all-features --all-targets -- -D warnings`; `cargo test --workspace --all-features`; `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`; `npx markdownlint-cli2`; `bash scripts/check-markdownlint-config.sh`; `bash scripts/check-cargo-profile-env-sync.sh`; `bash scripts/check-release-gaps-selftest.sh`; `bash scripts/check-breaking-cascade-selftest.sh`; `bash scripts/check-breaking-cascade.sh`; doc coverage if the pinned nightly is installed. Expected: every gate passes; the cascade script reports no breaking bump. Report any gate that you could not run.
- [ ] **Step 5: Commit** `chore(release): SMA-870 bump core to 0.8.6 and the facade to 0.10.2`.
