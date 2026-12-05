# SMA-866 Bedrock terminal guard Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The Bedrock `StreamTranslator` gives no item after `Finish`, and only `Usage` after an `Err`.

**Architecture:** One gate at the top of `StreamTranslator::consume()` decides every event after the terminal event. A new `finish_emitted` flag tells `Finish` from `Err`, so that `Usage` still goes out after an `Err` (core contract). `finish()` returns nothing after the terminal event.

**Tech Stack:** Rust, `aws-sdk-bedrockruntime` stream types, `tracing`.

**Spec:** `docs/superpowers/specs/2026-12-05-sma-866-bedrock-terminal-guard-design.md`

## Global Constraints

- Change only `crates/paigasus-helikon-providers-bedrock/src/stream.rs`. No change to `model.rs`, the Anthropic crate, or the core contract text.
- No public API change; `mod stream` is private. No README, mdBook or version edit.
- Log target: `paigasus::bedrock::stream`, level `debug`.
- Commit messages: `<type>(providers): SMA-866 <lowercase subject>`, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Work in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-866` only. Do not run `git checkout`, `git switch`, `git reset`, `git rebase` or `git stash`. Run cargo in the foreground and wait for it to finish.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings`.

## Review Focus

- A text block after a refused tool block (a valid stream): no `TokenDelta` after the `Err`. Pinned in Task 1 (`text_after_refused_tool_call_gives_no_item`).
- `Usage` after the both-tools `Err`: it must still go out. Pinned in Task 1 (`both_tools_err_keeps_usage_*`).
- The existing pinned test `a_refused_tool_call_yields_err_then_usage_and_nothing_else` and the five tests that read `t.terminal_emitted` must pass unchanged.
- A reason buffered before a refused `Err`, then EOF: `finish()` gives nothing. Pinned in Task 1 by the exhaustive test (forbid mode, with `finish()`).
- The normal refused-tool stream (`MessageStop` after the refused block) must not log as malformed. Checked by review of the log message text in Task 1.

---

### Task 1: The terminal gate and its tests

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (struct fields near line 118-124, `consume()` near line 183, the refused-tool branch near line 241-252, the `MessageStop`/`Metadata` arms near line 368-402, `finish()` near line 432, the end of `finish_events()` near line 699, doc comments at lines 3-28, the `StreamTranslator` doc, the `consume()` doc, lines 413-432 and 535-544)
- Test: the `#[cfg(test)] mod tests` in the same file

**Interfaces:**
- Produces (all private to `stream.rs`):
  - field `finish_emitted: bool` on `StreamTranslator` (initial `false`)
  - `fn mark_terminal(&mut self, finished: bool)`: sets `terminal_emitted = true`; sets `finish_emitted = true` only when `finished`; contains `debug_assert!(!self.finish_emitted || self.terminal_emitted)`
  - `fn usage_event(usage: &TokenUsage) -> ModelEvent`: the current `Usage` computation of the `Metadata` arm, moved without change (cache read and cache write added into `input_tokens`, `saturating_add`, `reasoning_tokens: None`)
  - test helper `fn assert_contract(out: &[Result<ModelEvent, ModelError>])`
- Consumes: the existing test helpers `text_delta`, `tool_use_start`, `tool_delta`, `reasoning_delta`, `message_stop`, `metadata`, `content_block_stop`, and `StreamTranslator::new(synthesizing: bool)`, `.forbid_tool_calls(bool)`, `SYNTHESIZED_TOOL_NAME`.

- [ ] **Step 1: Write the contract helper and the failing tests**

`assert_contract` panics (with `{out:?}`) when: more than one `Ok(Finish)`; any item after an `Ok(Finish)`; any item other than `Ok(Usage)` after the first `Err`.

Tests (each feeds the listed events to one translator through `consume()`, collects the output, calls `assert_contract`, then checks the exact shape):

```rust
// plain = StreamTranslator::new(false); forbid = new(false).forbid_tool_calls(true); synth = new(true)
second_message_stop_after_metadata_gives_no_second_finish
    // plain: message_stop(EndTurn), metadata(1,1,None), message_stop(EndTurn) => [Usage, Finish(Stop)]
second_metadata_after_finish_gives_no_usage
    // plain: message_stop(EndTurn), metadata(1,1,None), metadata(2,2,None) => [Usage, Finish(Stop)]
metadata_first_second_metadata_gives_no_usage
    // plain: metadata(1,1,None), message_stop(EndTurn), metadata(2,2,None) => [Usage, Finish(Stop)]
metadata_first_second_message_stop_gives_no_second_finish
    // plain: metadata(1,1,None), message_stop(EndTurn), message_stop(ToolUse) => [Usage, Finish(Stop)]
refused_tool_start_after_finish_gives_no_err
    // forbid: message_stop(EndTurn), metadata(1,1,None), tool_use_start(0,"tu_1","get_balance") => [Usage, Finish(Stop)]
deltas_after_finish_give_no_item
    // plain: message_stop(EndTurn), metadata(1,1,None), text_delta(0,"x"),
    //        tool_use_start(1,"tu_1","search"), tool_delta(1,"{}"), reasoning_delta(2,"r"), content_block_stop(1)
    //        => [Usage, Finish(Stop)]
text_after_refused_tool_call_gives_no_item
    // forbid: tool_use_start(0,"tu_1","get_balance"), text_delta(1,"hi"), content_block_stop(1),
    //         message_stop(ToolUse), metadata(3,4,None) => [Err, Usage]
both_tools_err_keeps_usage_message_stop_first
    // synth: tool_use_start(0,"tu_s",SYNTHESIZED_TOOL_NAME), tool_use_start(1,"tu_r","search"),
    //        message_stop(ToolUse), metadata(1,1,None), metadata(2,2,None) => [Usage, Err, Usage]
    //        and assert!(t.terminal_emitted && !t.finish_emitted)
both_tools_err_keeps_usage_metadata_first
    // synth: the two starts, metadata(1,1,None), message_stop(ToolUse), metadata(2,2,None) => [Usage, Err, Usage]
both_tools_err_then_second_message_stop_gives_no_second_err
    // synth: the two starts, message_stop(ToolUse), metadata(1,1,None), message_stop(ToolUse) => [Usage, Err]
finish_after_terminal_returns_nothing
    // white-box: t = new(false); t.pending_stop_reason = Some(StopReason::EndTurn);
    //            t.terminal_emitted = true; t.finish_emitted = true; assert!(t.finish().is_empty())
every_short_sequence_keeps_the_contract
    // alphabet (fresh value per use): message_stop(EndTurn), message_stop(ToolUse), metadata(1,1,None),
    //   tool_use_start(1,"tu_1","search"), text_delta(0,"x"), tool_delta(1,"{}"), content_block_stop(1)
    // every sequence of length 1..=4 (2800), in each of plain/forbid/synth; feed with consume(),
    // then append t.finish(); assert_contract on the whole output (include the sequence in the panic message)
```

- [ ] **Step 2: Run the tests and record that each one fails on the unchanged code**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib stream::tests 2>&1 | tail -40`
Expected: compile error on `finish_emitted` for the two tests that read it. Comment out the `finish_emitted` lines in those two tests for this run only; then every new test listed in Step 1 FAILS, except the two `both_tools_err_keeps_usage_*` regression pins, which pass on both versions; every existing test passes. Write the list of failing test names into the task report. Put the lines back.

- [ ] **Step 3: Implement the gate**

- Add `finish_emitted` and `mark_terminal`. Replace the two direct `self.terminal_emitted = true` sites (refused-tool branch: `mark_terminal(false)`; end of `finish_events`: `mark_terminal(finish.is_ok())`).
- Move the `Usage` computation into `usage_event`; the `Metadata` arm calls it.
- At the top of `consume()`, before the `match`: when `self.terminal_emitted`:
  - `Metadata` with `!self.finish_emitted`: return `[Ok(usage_event(..))]` when the event has usage, else `[]`. Do not touch `pending_stop_reason`.
  - `Metadata` with `self.finish_emitted`: return `[]`; `debug!` with message "metadata after Finish; usage dropped" and the fields `input_tokens`, `output_tokens`.
  - `MessageStop`: return `[]`; `debug!` with field `stop_reason`. Message "stop after a refused tool call" when `self.refused_tool_call`, else "message stop after the terminal event".
  - `ContentBlockStart`: return `[]`; `debug!` "content block start after the terminal event" with field `index`.
  - every other event: return `[]` with no log.
- Remove the old `terminal_emitted` check in the `ContentBlockStop` arm (the gate covers it).
- `finish()`: return `Vec::new()` first when `self.terminal_emitted`. Keep the `refused_tool_call` early return in `finish_events`.

- [ ] **Step 4: Update the doc comments**

- Module doc (lines 3-28): add that after the terminal event the translator gives no item, except a `Usage` from `Metadata` after an `Err`.
- `StreamTranslator` doc: the deliberate difference from the Anthropic translator (Anthropic drops `Usage` after its `Err` too and does not guard content deltas; Bedrock follows the core contract). Say that a change to match Anthropic needs a new decision.
- `consume()` doc: describe the gate.
- `finish()` doc: it returns an empty `Vec` after the terminal event.
- `finish_events` doc: replace "It sets `terminal_emitted` when ..." with "It calls `mark_terminal` when it returns a non-empty `Vec`."
- Field docs for `terminal_emitted` and `finish_emitted`.

- [ ] **Step 5: Run the crate tests**

Run: `set -o pipefail; cargo test -p paigasus-helikon-providers-bedrock --all-features 2>&1 | grep -E "^test result|FAILED|panicked"`
Expected: every `test result:` line says `0 failed`.

- [ ] **Step 6: Run the gates and commit**

Run: `cargo fmt --all && cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings`
Expected: no output from fmt; clippy ends with `Finished` and no warning.

```bash
git add crates/paigasus-helikon-providers-bedrock/src/stream.rs
git commit -m "fix(providers): SMA-866 give no bedrock stream item after the terminal event

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 2: Full local CI gates

**Files:** none changed, unless a gate fails.

- [ ] **Step 1: Run the workspace gates**

Run, in the worktree, one at a time:
`cargo clippy --workspace --all-features --all-targets -- -D warnings`
`set -o pipefail; cargo test --workspace --all-features 2>&1 | grep -E "^test result|FAILED|panicked"`
`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`
Expected: clippy and doc finish with no warning; every `test result:` line says `0 failed`.

- [ ] **Step 2: Lint the new markdown**

Run: `npx markdownlint-cli2 docs/superpowers/specs/2026-12-05-sma-866-bedrock-terminal-guard-design.md docs/superpowers/plans/2026-12-05-sma-866-bedrock-terminal-guard.md`
Expected: `Linting: 2 file(s)` and `Summary: 0 error(s)`. Fix and commit with `docs(spec): SMA-866 ...` or `docs(plan): SMA-866 ...` if needed.
