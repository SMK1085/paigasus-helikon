# SMA-865 zero-argument structured output Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A structured-output call on Anthropic or Bedrock whose synthesized tool gets an empty input gives the text `{}`, not empty text.

**Architecture:** Each provider stream translator keeps two facts: "synthesized block closed" and "text sent". Its terminal function (`terminal_events` on Anthropic, `finish_events` on Bedrock) emits one `TokenDelta { "{}" }` directly before `Finish { Stop }` when the condition in the spec holds. Core does not change.

**Tech Stack:** Rust, `paigasus-helikon-providers-anthropic`, `paigasus-helikon-providers-bedrock`, the `provider-stream-conformance` test crate, wiremock.

**Spec:** `docs/superpowers/specs/2026-12-05-sma-865-zero-arg-structured-output-design.md`

## Global Constraints

- No change in `crates/paigasus-helikon-core`.
- No hand version bump in any `Cargo.toml`. release-plz makes the patch bumps.
- Blank text means `s.trim().is_empty()`.
- The emitted text is exactly `"{}"`, once, directly before `Finish { reason: FinishReason::Stop }`.
- Raw stop reasons that permit the `{}`: Anthropic `"tool_use"` and `"end_turn"`; Bedrock `StopReason::ToolUse` and `StopReason::EndTurn`. Never `stop_sequence` / `StopReason::StopSequence`.
- Use the `SYNTHESIZED_TOOL_NAME` constant of each crate. Never a literal name in production code.
- Every new hand-made wire shape in a test gets a `/// HAND-AUTHORED: ...` doc line that names the capture it derives from, as the existing tests do.
- Commit format: `<type>(<scope>): SMA-865 <message>`, lowercase subject, scopes `providers-anthropic`, `providers-bedrock`, `providers`, `conformance` or `plan`. End each message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Before each commit: `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings`.
- Work synchronously in the foreground. Do not end a task while a cargo command still runs.
- Do not run `git checkout`, `git switch`, `git reset`, `git stash` or any command that moves `HEAD` or a branch. Use only `git add <explicit paths>` and `git commit`.

## Review Focus

1. A text block with JSON and a blank synthesized block in the same turn (Bedrock native path). Expected: the text stays as it is, no `{}`. Pinned in Task 2 (`native_text_then_blank_anchor_gives_no_braces`) and Task 1 (`text_then_blank_synthesized_gives_no_braces`).
2. A late non-blank synthesized delta after the block stop. Expected: no `{}`. Pinned in Task 1 and Task 2.
3. A repeated block stop on the held path after non-blank input. Expected: no `{}`. Pinned in Task 2.
4. EOF after the stop reason but with no `message_stop` / no `Metadata`. Expected: one `{}`. Pinned in Task 1 and Task 2.
5. A whitespace-only synthesized delta (`" "`). Expected: one `{}` (whitespace is blank). Pinned in Task 1 (`whitespace_synthesized_delta_gives_braces`).

---

### Task 1: Anthropic translator rule

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/src/stream.rs` (struct `MessageTranslator` near line 63, `new` near 81, `TextDelta` and `InputJsonDelta` arms near 183-240, `stop_block` near 302, `terminal_events` near 471, doc comment near 57-62, test module)

**Interfaces:**
- Consumes: nothing.
- Produces: no public API. Two private fields on `MessageTranslator`: `synthesized_closed: bool` and `text_sent: bool`.

- [ ] **Step 1: Invert the existing test and write the new failing tests**

In the test module, change `synthesized_tool_without_delta_emits_no_tool_call_delta` (near line 1733). Rename it to `synthesized_tool_without_delta_gives_braces`. Keep `assert!(call_deltas(&events).is_empty())`. Replace the "no `TokenDelta`" assertion with: the events end with `[TokenDelta { text: "{}" }, Finish { reason: Stop }]`, and exactly one `TokenDelta` is in the events.

Add a test helper:

```rust
/// The texts of all `TokenDelta` events, in order.
fn token_texts(events: &[ModelEvent]) -> Vec<String>
```

Add these tests. All use `MessageTranslator::new(true)`, `message_start(5, None, None)`, `start(0, tool_head("tu_s", SYNTHESIZED_TOOL_NAME))`, `json_delta`, `text_delta`, `stop`, `message_delta`, `AnthropicEvent::MessageStop`, and the existing `run` helper. Each gets a `/// HAND-AUTHORED:` line that derives it from `tests/provider-stream-conformance/fixtures/anthropic/zero_arg_tool_call.raw` with the tool renamed to the synthesized tool.

| Test name | Events after `message_start` and `start(0, synth)` | Assertion |
|---|---|---|
| `empty_synthesized_delta_gives_braces` | `json_delta(0, "")`, `stop(0)`, `message_delta("tool_use")`, `MessageStop` | `token_texts == ["", "{}"]`; last two events are `TokenDelta{"{}"}`, `Finish{Stop}` |
| `whitespace_synthesized_delta_gives_braces` | `json_delta(0, " ")`, `stop(0)`, `message_delta("tool_use")`, `MessageStop` | `token_texts == [" ", "{}"]` |
| `empty_synthesized_delta_with_end_turn_gives_braces` | `json_delta(0, "")`, `stop(0)`, `message_delta("end_turn")`, `MessageStop` | `token_texts == ["", "{}"]`; last is `Finish{Stop}` |
| `empty_synthesized_delta_with_max_tokens_gives_no_braces` | `json_delta(0, "")`, `stop(0)`, `message_delta("max_tokens")`, `MessageStop` | `token_texts == [""]`; last is `Finish{Length}` |
| `empty_synthesized_delta_with_stop_sequence_gives_no_braces` | `json_delta(0, "")`, `stop(0)`, `message_delta("stop_sequence")`, `MessageStop` | `token_texts == [""]`; last is `Finish{Stop}` |
| `synthesized_input_gives_no_braces` | `json_delta(0, "{\"a\":1}")`, `stop(0)`, `message_delta("tool_use")`, `MessageStop` | `token_texts == ["{\"a\":1}"]` |
| `synthesized_without_block_stop_gives_no_braces` | `json_delta(0, "")`, `message_delta("tool_use")`, `MessageStop` | `token_texts == [""]`; last is `Finish{Stop}` |
| `late_synthesized_delta_gives_no_braces` | `json_delta(0, "")`, `stop(0)`, `json_delta(0, "{\"a\":1}")`, `message_delta("tool_use")`, `MessageStop` | no `"{}"` in `token_texts` |
| `text_then_blank_synthesized_gives_no_braces` | (text block at index 0 first, synth at index 1) `start(0, <text head>)`, `text_delta(0, "{\"a\":1}")`, `stop(0)`, `start(1, synth)`, `json_delta(1, "")`, `stop(1)`, `message_delta("end_turn")`, `MessageStop` | no `"{}"` in `token_texts` |
| `blank_synthesized_eof_without_message_stop_gives_braces` | `json_delta(0, "")`, `stop(0)`, `message_delta("tool_use")`, then `t.finish()` | the events of `run` plus `finish()` end with `TokenDelta{"{}"}`, `Finish{Stop}`; exactly one `"{}"` |

For `text_then_blank_synthesized_gives_no_braces`, use the text-block head that the existing `text_delta_emits_token_delta` test uses (near line 696). This test has its own event order, so it starts the synthesized block at index 1, not with the shared prefix.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib stream::tests -- braces`
Expected: FAIL for every test that expects `"{}"`. The `no_braces` tests can pass already.

- [ ] **Step 3: Implement the rule**

- Add `synthesized_closed: bool` and `text_sent: bool` to `MessageTranslator`, `false` in `new`. Each gets a `///` doc line.
- Set `text_sent = true` when a `TokenDelta` with non-blank text is pushed: in the `TextDelta` arm and in the `is_synth` branch of the `InputJsonDelta` arm.
- Set `synthesized_closed = true` in the `ContentBlockStop` handling when `Some(index) == self.synthesized_tool_index` and the terminal event was not emitted. Put it in `stop_block` after the `terminal_emitted` early return, before `self.blocks.remove`.
- Set `synthesized_closed = false` in the `ContentBlockHead::ToolUse` arm where `synthesized_tool_index` is set, so a restarted synthesized block must close again (CodeRabbit local review).
- In `terminal_events(&mut self, reason: &str)`: after `let result = self.finish_or_error(reason);`, if `self.synthesized_closed && !self.text_sent && matches!(reason, "tool_use" | "end_turn") && matches!(result, Ok(ModelEvent::Finish { reason: FinishReason::Stop }))`, then write one `tracing::debug!(target: "paigasus::anthropic::stream", "synthesized block closed with blank input; emitting {{}}")` and push `Ok(ModelEvent::TokenDelta { text: "{}".to_owned() })` to `out` directly before `out.push(result)`.
- Update the `MessageTranslator` doc comment (near lines 57-62): add one sentence that a closed synthesized block with blank input, in a turn with no other text, gives the text `{}` before `Finish(Stop)` (SMA-865).

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic`
Expected: PASS, all tests.

- [ ] **Step 5: fmt, clippy, commit**

```bash
cargo fmt --all
cargo clippy -p paigasus-helikon-providers-anthropic --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-providers-anthropic/src/stream.rs
git commit -m "fix(providers-anthropic): SMA-865 give {} for a blank structured-output call"
```

---

### Task 2: Bedrock translator rule

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (module doc lines 3-32, translator doc near 104-112, struct near 138-175, `new` near 177, `ContentBlockStop` arm near 281, `ContentBlockDelta::Text` and `ToolUse` arms near 387-420, `flush_held` near 713-760, `finish_events` near 797-880, test module)

**Interfaces:**
- Consumes: nothing.
- Produces: no public API. Two private fields on `StreamTranslator`: `synthesized_closed: bool` and `text_sent: bool`.

- [ ] **Step 1: Change the existing tests and write the new failing tests**

Change `synthesized_tool_without_delta_emits_no_tool_call_delta` (near line 2615): rename it to `synthesized_tool_without_delta_gives_braces`. Keep the "no `ToolCallDelta`" assertion. Add: exactly one `TokenDelta`, its text is `"{}"`, and it is directly before the last event `Finish{Stop}`.

Change `every_short_sequence_keeps_the_contract` (near line 3457): add `content_block_stop(0)` to the alphabet. The alphabet then has 9 items. Change the count assertion to `assert_eq!(total, 2 * 3 * (9 + 81 + 729 + 6561));`. If the test then fails for a reason other than the count, stop and report it; do not weaken the contract checks.

Add a helper (unless an equal one exists in the module):

```rust
/// The texts of all `Ok(TokenDelta)` events, in order.
fn token_texts(out: &[Result<ModelEvent, ModelError>]) -> Vec<String>
```

Add these tests. They use `run(synthesizing, events)`, `held_translator(true)` for the held path, `message_start()`, `tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME)`, `tool_delta`, `text_delta`, `content_block_stop`, `message_stop`, `metadata(10, 5, None)`. For a held-translator test, drive it in the same way the existing `held_block_*` tests do. Each gets a `/// HAND-AUTHORED:` line that derives it from `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw` with the tool renamed to the synthesized anchor.

| Test name | Events after `message_start()` and `tool_use_start(0, synth)` | Assertion |
|---|---|---|
| `empty_synthesized_delta_gives_braces` | `tool_delta(0, "")`, `content_block_stop(0)`, `message_stop(ToolUse)`, `metadata` | `token_texts == ["", "{}"]`; `{}` directly before last `Finish{Stop}` |
| `held_empty_synthesized_delta_gives_braces` (held translator) | `tool_delta(0, "")`, `content_block_stop(0)`, `message_stop(ToolUse)`, `metadata` | `token_texts == ["{}"]`; last is `Finish{Stop}` |
| `held_synthesized_input_with_repeated_stop_gives_no_braces` (held translator) | `tool_delta(0, "{\"id\":\"a\"}")`, `content_block_stop(0)`, `content_block_stop(0)`, `message_stop(ToolUse)`, `metadata` | no `"{}"` in `token_texts`; one non-blank text |
| `late_synthesized_delta_gives_no_braces` | `tool_delta(0, "")`, `content_block_stop(0)`, `tool_delta(0, "{\"a\":1}")`, `message_stop(ToolUse)`, `metadata` | no `"{}"` in `token_texts` |
| `blank_synthesized_with_max_tokens_gives_no_braces` | `tool_delta(0, "")`, `content_block_stop(0)`, `message_stop(MaxTokens)`, `metadata` | no `"{}"`; last is `Finish{Length}` |
| `blank_synthesized_with_guardrail_gives_no_braces` | same with `message_stop(GuardrailIntervened)` | no `"{}"`; last is `Finish{ContentFilter}` |
| `blank_synthesized_with_stop_sequence_gives_no_braces` | same with `message_stop(StopSequence)` | no `"{}"`; last is `Finish{Stop}` |
| `blank_synthesized_with_end_turn_gives_braces` | same with `message_stop(EndTurn)` | `token_texts == ["", "{}"]`; last is `Finish{Stop}` |
| `blank_synthesized_metadata_first_gives_braces` | `tool_delta(0, "")`, `content_block_stop(0)`, `metadata`, `message_stop(ToolUse)` | exactly one `"{}"`, directly before last `Finish{Stop}` |
| `blank_synthesized_finish_without_metadata_gives_braces` | `tool_delta(0, "")`, `content_block_stop(0)`, `message_stop(ToolUse)`, then `t.finish()` | the joined output ends with `TokenDelta{"{}"}`, `Finish{Stop}` |
| `blank_synthesized_without_message_stop_gives_no_braces` | `tool_delta(0, "")`, `content_block_stop(0)`, then `t.finish()` | no `"{}"`; no `Finish` |
| `native_text_then_blank_anchor_gives_no_braces` | translator `StreamTranslator::new(true).native(true)`: `text_delta(0, "{\"a\":1}")`, `content_block_stop(0)`, `tool_use_start(1, "tu_s", SYNTHESIZED_TOOL_NAME)`, `tool_delta(1, "")`, `content_block_stop(1)`, `message_stop(EndTurn)`, `metadata` | `token_texts` joined is `{"a":1}`; no `"{}"` |

For the tests that call `t.finish()`, build the translator by hand (`StreamTranslator::new(true)`), call `consume` for each event, then append `finish()`. The `run` helper near line 1094 shows the pattern.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib stream::tests -- braces`
Expected: FAIL for every test that expects `"{}"`.

- [ ] **Step 3: Implement the rule**

- Add `synthesized_closed: bool` and `text_sent: bool` to `StreamTranslator`, `false` in `new`. Each gets a `///` doc line.
- Set `text_sent = true` for each pushed `TokenDelta` with non-blank text: the `ContentBlockDelta::Text` arm, the `is_synth` branch of the `ContentBlockDelta::ToolUse` arm, and the synthesized return in `flush_held` (only when the returned text is non-blank).
- In the `ContentBlockStop` arm, set `synthesized_closed = true` when `Some(idx) == self.synthesized_block_index`. Do not use the return value of `flush_held` for this.
- Set `synthesized_closed = false` in the `ContentBlockStart::ToolUse` arm where `synthesized_block_index` is set, so a restarted synthesized block must close again (CodeRabbit local review).
- In `finish_events(&mut self, reason: StopReason)`: keep the raw reason before the `match`. After `finish` is computed, if `self.synthesized_closed && !self.text_sent && matches!(raw, StopReason::ToolUse | StopReason::EndTurn) && matches!(finish, Ok(ModelEvent::Finish { reason: FinishReason::Stop }))`, write one `tracing::debug!(target: "paigasus::bedrock::stream", ...)` line and push `Ok(ModelEvent::TokenDelta { text: "{}".to_owned() })` directly before the `Finish` push. Read the rest of `finish_events` first: the held flush and the safety net must stay before the `{}`, and the `{}` must be the last event before `Finish`.
- Update the doc comments: module ordering doc (lines 3-32), translator synthesis doc (near 104-112), `flush_held` doc (near 713-720: it no longer is the only source of a synthesized text), `finish_events` doc (near 797-807). Each gets one sentence on the SMA-865 rule.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-providers-bedrock`
Expected: PASS, all tests.

- [ ] **Step 5: fmt, clippy, commit**

```bash
cargo fmt --all
cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-providers-bedrock/src/stream.rs
git commit -m "fix(providers-bedrock): SMA-865 give {} for a blank structured-output call"
```

---

### Task 3: End-to-end tests through a core parse

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/tests/structured_output.rs`
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (Bedrock module, near `run_args_replay` line 1326 and the `nova_2_lite_captures_keep_underscore_names` test near 1517)

**Interfaces:**
- Consumes: the Task 1 and Task 2 behaviour (the `{}` delta).
- Produces: nothing.

The core parse is the one that `collect_typed` in `crates/paigasus-helikon-core/src/runner.rs` (near line 590) does: `serde_json::from_str::<T>(final_text.trim())`. Build `final_text` with `paigasus_helikon_core::ModelTurnAccumulator`: `new("t")`, `observe(&event)` for each event, `finish()`, then join the `ContentPart::Text` parts of the `Item::AssistantMessage` items. Each test file defines:

```rust
#[derive(serde::Deserialize, Debug, PartialEq, Default)]
struct AllOptional {
    a: Option<String>,
    b: Option<i64>,
}
```

Check that `serde` with `derive` is a dev-dependency of each crate. If not, assert `serde_json::from_str::<serde_json::Value>(text.trim()) == Ok(json!({}))` and that it is an object, and say so in the test doc.

- [ ] **Step 1: Write the Anthropic test**

Add `fn blank_synth_tool_use_stream() -> String`: the body of `synth_tool_use_stream()` with one `input_json_delta` whose `partial_json` is `""`. Doc it `/// HAND-AUTHORED: derived from tests/provider-stream-conformance/fixtures/anthropic/zero_arg_tool_call.raw with the tool renamed to the synthesized tool.`

Add `#[tokio::test] async fn blank_synthesized_call_parses_as_empty_object()`: serve the body with `CapturingResponder`, invoke with `ResponseFormat::JsonSchema` in the same way as the existing test in the file, collect the events, build `final_text`, and assert `serde_json::from_str::<AllOptional>(final_text.trim()).unwrap() == AllOptional::default()` and that the last event is `Finish { reason: FinishReason::Stop }`.

- [ ] **Step 2: Write the Bedrock test**

Add `async fn run_frames_replay(model_id: &str, frames: Vec<Vec<u8>>, request_fixture: &str, structured: bool) -> Vec<ModelEvent>` by moving the body of `run_args_replay` into it; `run_args_replay` then calls it with `decode_frames(raw).iter().map(|(e, p)| frame_raw(e, p)).collect()`. Do not change the behaviour of `run_args_replay`.

Add `#[tokio::test] async fn blank_synthesized_call_parses_as_empty_object()`: decode `ZERO_ARG_RAW`, and in each payload replace the bytes `"get_current_time"` with `"paigasus_structured_output"` (use the provider crate's `SYNTHESIZED_TOOL_NAME` if the test crate can import it; otherwise a literal with a comment that names the constant). Re-encode with `frame_raw`. Call `run_frames_replay` with the model id that the existing Bedrock zero-arg scenario uses, the request fixture `fixtures/bedrock/zero_arg_tool_call.request.json` (its schema `{"type":"object","properties":{}}` accepts `{}`), and `structured: true`. Assert the same parse as in Step 1 and the last event `Finish{Stop}`. Doc it `/// HAND-AUTHORED: the CAPTURED zero_arg_tool_call.raw with the tool renamed to the synthesized anchor.`

- [ ] **Step 3: Run the tests**

Run: `cargo test -p paigasus-helikon-providers-anthropic --test structured_output` and `cargo test -p provider-stream-conformance` (use the package name from `tests/provider-stream-conformance/Cargo.toml`).
Expected: PASS. To prove that the tests see the fix, temporarily comment out the `{}` push in one provider, run its test, see FAIL, and restore the line. Do not commit the temporary change.

- [ ] **Step 4: Book check**

Run: `grep -rn -i "structured" docs/book/src | grep -i -E "anthropic|bedrock|empty|\{\}"`. If a page states that blank structured output fails on these providers, fix that sentence. Else change nothing and say so in the report.

- [ ] **Step 5: fmt, clippy, commit**

```bash
cargo fmt --all
cargo clippy --workspace --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-providers-anthropic/tests/structured_output.rs tests/provider-stream-conformance/tests/conformance.rs
git commit -m "test(providers): SMA-865 parse a blank structured-output call end to end"
```

---

### Final check (after all tasks)

Run each CI gate that this change can affect:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
```

Expected: all pass.
