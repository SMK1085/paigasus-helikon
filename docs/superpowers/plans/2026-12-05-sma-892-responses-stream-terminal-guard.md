# SMA-892 Responses stream terminal guard Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The OpenAI Responses stream gives no item after its terminal event (`Finish` or `Err`).

**Architecture:** `ResponsesTranslator` gets a `terminal_emitted` flag that `consume()` sets from its own output. After the flag is set, `consume()` drops every event, and a new `gate_stream_error` method drops every error from async-openai. The `invoke` loop sends its `Some(Err)` arm through the gate and continues to read when the gate gives `None`.

**Tech Stack:** Rust, async-openai 0.43.0, async-stream, tokio, wiremock, tracing.

**Spec:** `docs/superpowers/specs/2026-12-05-sma-892-responses-stream-terminal-guard-design.md`

## Global Constraints

- Only crate touched: `crates/paigasus-helikon-providers-openai`. No change to `paigasus-helikon-core`, the agent loop, or the cancellation arms.
- No hand version bump, no CHANGELOG edit, no mdBook or README edit (release-plz gives a patch bump).
- Log target for every new log line: `paigasus::openai::responses`. Level: `debug`.
- A new log line never contains the `Display` or `Debug` text of an error or any payload. It may contain: event type, `source` (the `OpenAIError` variant name), the `ModelError` variant name, and the message length.
- Before the terminal event, every error gives `Err`, as today.
- Fixtures: hand-made, with a `: Provenance: HAND-AUTHORED under SMA-892 ...` header in the style of `tests/fixtures/responses_failed.txt`. No `data: [DONE]` line. Each shape copies the existing fixtures and the vendored async-openai types field by field.
- Commit format: `<type>(providers-openai): SMA-892 <lowercase message>`, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Stage explicit paths, never `git add -A`.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-openai --all-features --all-targets -- -D warnings`.

## Review Focus

1. A late in-band event whose fixture line does not parse goes through the gate, not through the `consume()` check. Task 1 pins this with a fixture-shape unit test.
2. A `response.incomplete` turn, then a late event: no item after `Finish`. Task 1 unit test `consume_after_incomplete_drops_events`.
3. A transport error before `response.completed` must still give `Err(Transport)`. Task 2 control case `transport_error_before_completed_gives_transport_err`.
4. A turn with a tool call, then a late `error`: the `Finish { ToolCalls }` and the `ToolCallDelta` stay, and no `Err` follows. Task 1 unit test `consume_after_tool_call_completed_drops_error`.
5. A late parse error must not end the stream before a later clean end (the loop continues). Task 2 wiremock test `unknown_event_after_completed_gives_no_err` puts a valid but late `response.output_text.delta` after the unknown event, and asserts that nothing follows `Finish`.

---

### Task 1: Terminal flag in `consume()`

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (struct `ResponsesTranslator` ~281, `new()` ~340, `consume()` ~484, struct doc ~245-270, `mod tests`)
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_failed_after_completed.txt`
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_error_after_completed.txt`
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_delta_after_completed.txt`
- Test: `crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs`

**Interfaces:**
- Produces: field `terminal_emitted: bool` on `ResponsesTranslator` (private, `false` in `new()`). `pub(crate) fn consume(&mut self, event: ResponseStreamEvent) -> Result<Vec<ModelEvent>, ModelError>` keeps its signature. The old match body moves to a private `fn consume_inner(&mut self, event: ResponseStreamEvent) -> Result<Vec<ModelEvent>, ModelError>`.

- [ ] **Step 1: Write the three fixtures.** Each one: a `response.output_text.delta` (`"delta":"Hello"`, `sequence_number` 1), a `response.completed` (`sequence_number` 2, `"output":[]`, the `usage` object of `responses_incomplete_length.txt`, `"status":"completed"`), then the late event at `sequence_number` 3:
  - `responses_failed_after_completed.txt`: the `response.failed` line of `responses_failed.txt`.
  - `responses_error_after_completed.txt`: `{"type":"error","sequence_number":3,"code":"server_error","message":"late error","param":null}`.
  - `responses_delta_after_completed.txt`: a `response.output_text.delta` with `"delta":"late"`.
  The header says these are protocol-violation fixtures for SMA-892: no capture shows an event after `response.completed`.

- [ ] **Step 2: Write the failing end-to-end tests** in `tests/responses_streaming.rs`. Add the three `const`s and add them to `no_responses_fixture_carries_a_done_sentinel`.

```rust
#[tokio::test]
async fn failed_after_completed_gives_no_err() {
    let events = run(FAILED_AFTER_COMPLETED).await;
    assert!(!events.iter().any(|r| r.is_err()), "no Err may follow Finish: {events:#?}");
    assert!(matches!(events.last(), Some(Ok(ModelEvent::Finish { reason: FinishReason::Stop }))), "{events:#?}");
}
// error_after_completed_gives_no_err: same assertions on ERROR_AFTER_COMPLETED.
// delta_after_completed_gives_nothing_after_finish: DELTA_AFTER_COMPLETED,
//   last item is Finish(Stop), exactly one Finish, exactly one TokenDelta (text "Hello").
```

- [ ] **Step 3: Run them and see them fail.**
Run: `cargo test -p paigasus-helikon-providers-openai --test responses_streaming after_completed`
Expected: 3 FAIL (a trailing `Err` or a `TokenDelta` after `Finish`).

- [ ] **Step 4: Write the unit tests** in `mod tests` of `responses.rs`. Use `completed_event("[]")`. Build other events with `serde_json::from_str::<ResponseStreamEvent>` from the fixture JSON shapes.
  - `consume_after_completed_drops_events`: after `completed_event("[]")`, `consume()` gives `Ok(vec![])` for a text delta, a `response.failed`, an `error` and a second `completed_event("[]")`.
  - `consume_after_incomplete_drops_events`: after a `response.incomplete` (the shape in `responses_incomplete_length.txt`), `consume()` gives `Ok(vec![])` for a text delta.
  - `consume_after_failed_drops_events`: the first `response.failed` gives `Err`. A later text delta gives `Ok(vec![])`.
  - `consume_after_error_event_drops_events`: the same, with an `error` event first.
  - `consume_after_tool_call_completed_drops_error`: `added_event("fc_1","call_1","search")`, `delta_event("fc_1","{}")`, a completed event whose output holds that call (use the shape of `added_then_completed_without_deltas_emits_tool_call`). The output ends with `Finish { reason: FinishReason::ToolCalls }`. A later `error` gives `Ok(vec![])`.
  - `new_fixtures_parse_to_intended_variants`: for each new fixture of this task, `include_str!("../../tests/fixtures/<name>.txt")`, parse each line that starts with `data: ` as `ResponseStreamEvent`, and assert the list of `event_type()` values equals the intended list (for example `["response.output_text.delta", "response.completed", "error"]`).

- [ ] **Step 5: Implement.** Add the field. Split `consume()` into the wrapper and `consume_inner`. The wrapper: when `terminal_emitted`, log `tracing::debug!(target: "paigasus::openai::responses", event_type = event.event_type(), "event after the terminal event")` and return `Ok(vec![])`. Otherwise call `consume_inner`. Set the flag when the result is `Err`, or is `Ok` and contains a `ModelEvent::Finish { .. }`. Update the struct doc (add a bullet: after the terminal event, every event is dropped with a debug log) and the doc of `consume()`.

- [ ] **Step 6: Run the tests.**
Run: `cargo test -p paigasus-helikon-providers-openai`
Expected: all PASS, including the 3 end-to-end tests of Step 2 and the 6 unit tests.

- [ ] **Step 7: Commit.**
```bash
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs crates/paigasus-helikon-providers-openai/tests/fixtures/responses_*_after_completed.txt
git commit -m "fix(providers-openai): SMA-892 drop responses events after the terminal event"
```

### Task 2: Gate the stream errors in the loop

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (`invoke` loop ~63-89 and its doc ~28-36, new method on `ResponsesTranslator`, `mod tests`)
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_unknown_after_completed.txt`
- Create: `crates/paigasus-helikon-providers-openai/tests/responses_transport_error.rs`
- Test: `crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs`

**Interfaces:**
- Consumes: `terminal_emitted` from Task 1.
- Produces: `pub(crate) fn gate_stream_error(&mut self, e: ModelError, source: &'static str) -> Option<ModelError>` on `ResponsesTranslator`, and a private free function `fn openai_error_source(e: &async_openai::error::OpenAIError) -> &'static str` that returns the snake_case variant name (`reqwest`, `api_error`, `json_deserialize`, `file_save_error`, `file_read_error`, `stream_error`, `boxed`, `invalid_argument`, and `unknown` for anything else).

- [ ] **Step 1: Write the unknown-type fixture.** `responses_unknown_after_completed.txt`: the delta and completed lines of Task 1, then `{"type":"response.sma892_unknown","sequence_number":3}`, then a valid `response.output_text.delta` with `"delta":"late"` at `sequence_number` 4. The header says the third line is unknown on purpose.

- [ ] **Step 2: Write the failing wiremock test** `unknown_event_after_completed_gives_no_err` in `tests/responses_streaming.rs`: no `Err`, the last item is `Finish(Stop)`, exactly one `TokenDelta`. Add the fixture to the `[DONE]` test. Add a unit-test assertion (extend `new_fixtures_parse_to_intended_variants` or add a sibling) that the third `data:` line of this fixture does NOT parse as `ResponseStreamEvent` and the others do.

- [ ] **Step 3: Write the TCP tests** in `tests/responses_transport_error.rs`. Copy `serve_cut_body` from `crates/paigasus-helikon-providers-anthropic/tests/transport_error.rs`, without `mod common` and `install_crypto_provider()`. The model is `OpenAiModel::responses("gpt-5").api_key("sk-test").base_url(url).build()`. Inline payloads `TURN_START` (the text delta line) and `TURN_END` (the `response.completed` line), with a doc comment that names Task 1's fixtures as their source.
  - `transport_error_after_completed_gives_no_err`: payload `TURN_START + TURN_END`. No `Err`, the last item is `Finish(Stop)`, exactly one `Finish`.
  - `transport_error_before_completed_gives_transport_err`: payload `TURN_START`. A `TokenDelta` "Hello" comes first, and the last item is `Err(ModelError::Transport(_))`.
  Both run inside `tokio::time::timeout(Duration::from_secs(10), ..)`.

- [ ] **Step 4: Run them and see the right ones fail.**
Run: `cargo test -p paigasus-helikon-providers-openai --test responses_transport_error --test responses_streaming`
Expected: `transport_error_after_completed_gives_no_err` and `unknown_event_after_completed_gives_no_err` FAIL. `transport_error_before_completed_gives_transport_err` PASSES (the control case).

- [ ] **Step 5: Write the gate unit tests** in `mod tests`:
  - `gate_before_terminal_gives_error_once`: a fresh translator gives `Some(ModelError::Transport(_))`, then a second call gives `None`.
  - `gate_after_completed_gives_none`, `gate_after_incomplete_gives_none`, `gate_after_failed_gives_none`, `gate_after_error_event_gives_none`.
  - `gate_some_then_consume_drops_events`: after a gate result of `Some`, `consume()` gives `Ok(vec![])` for a text delta.

- [ ] **Step 6: Implement.** `gate_stream_error`: when `terminal_emitted`, log at debug level with fields `source`, `kind` (the `ModelError` variant name, as the match in `crates/paigasus-helikon-providers-anthropic/src/stream.rs` `gate_stream_error`) and `len = e.to_string().len()`, then return `None`. Otherwise set the flag and return `Some(e)`. In `invoke`, the `Some(Err(e))` arm becomes:

```rust
Some(Err(e)) => {
    let source = openai_error_source(&e);
    match translator.gate_stream_error(map_openai_error(e), source) {
        Some(e) => {
            yield Err(e);
            return;
        }
        None => continue,
    }
}
```

  Update the doc of `invoke` and the struct doc (the loop gates a stream error through `gate_stream_error`).

- [ ] **Step 7: Run the crate tests.**
Run: `cargo test -p paigasus-helikon-providers-openai`
Expected: all PASS.

- [ ] **Step 8: Run the CI gates for the crate.**
Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-features --all-targets -- -D warnings && RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-openai --all-features --no-deps`
Expected: no output from fmt, no warnings.

- [ ] **Step 9: Commit.**
```bash
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs crates/paigasus-helikon-providers-openai/tests/responses_transport_error.rs crates/paigasus-helikon-providers-openai/tests/fixtures/responses_unknown_after_completed.txt
git commit -m "fix(providers-openai): SMA-892 give no responses stream error after the terminal event"
```
