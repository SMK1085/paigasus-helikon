# SMA-891 Stream Loop Terminal Guard Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** After a translator sent its terminal event (`Finish` or an `Err`), the Anthropic and Bedrock stream loops give no more `Err` items.

**Architecture:** Each translator gets `gate_stream_error`. The method reads and sets the existing `terminal_emitted` state. Every error arm in each `model.rs` event loop sends its error through the gate and yields it only if the gate returns `Some`.

**Tech Stack:** Rust, `async-stream`, `tokio`, `wiremock`, `reqwest` + `eventsource-stream` (Anthropic), `aws-sdk-bedrockruntime` (Bedrock), `tracing`.

**Spec:** `docs/superpowers/specs/2026-12-05-sma-891-stream-loop-terminal-guard-design.md`

## Global Constraints

- The method signature in both crates: `pub(crate) fn gate_stream_error(&mut self, e: ModelError) -> Option<ModelError>`.
- The gate never calls `finish()` and never flushes a buffered stop reason (the SMA-531 rule).
- Log at `tracing::debug!`, target `paigasus::anthropic::stream` or `paigasus::bedrock::stream`. Fields: the error variant name and the length of the error message. Never the `Display` or `Debug` text of the error.
- Bedrock: the not-terminal path calls `mark_terminal(false)`. `finish_emitted` stays `false`.
- No change to `paigasus-helikon-core`, to the cancellation paths, or to any `Cargo.toml` version.
- Commit format: `fix(providers): SMA-891 <lowercase message>` for code, with the `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>` trailer.
- Before each commit: `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings`.
- Work in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-891`. Never run git commands that move HEAD or change branches.

## Review Focus

1. A transport error before any event (the connection fails at once): the stream must still give `Err`. Covered by the gate-before-terminal unit tests and the raw-TCP control case.
2. A refused or both-tools `Err`, then a transport error: exactly one `Err`. Covered by the unit tests in Tasks 1 and 3.
3. A stray `input_json_delta` after `message_stop`: no `Err`. Covered by a wiremock fixture in Task 2.
4. A reset between `message_delta` and `message_stop`: still `Err` and no `Finish`. The existing test `error_after_buffered_stop_reason_emits_no_finish` must stay green with no change.
5. Bedrock: a refused-tool `Err`, then `Metadata`, then a stream error. `Usage` comes out, and no second `Err`. Covered in Task 3.

---

### Task 1: Anthropic translator gate

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/src/stream.rs` (the `impl MessageTranslator` block, and its `mod tests`)

**Interfaces:**
- Produces: `MessageTranslator::gate_stream_error(&mut self, e: ModelError) -> Option<ModelError>`.

- [ ] **Step 1: Write the failing unit tests** in `mod tests` of `stream.rs`. Use the existing helpers (`message_start`, `text_delta`, `MessageDeltaPayload`, `ContentBlockHead::ToolUse`, `SYNTHESIZED_TOOL_NAME`, `single`):
  - `gate_before_terminal_gives_the_error`: new translator, `message_start`, then `gate_stream_error(ModelError::Transport("reset".into()))` matches `Some(ModelError::Transport(_))`. A second call gives `None`.
  - `gate_after_finish_gives_nothing`: a text turn (`message_start`, a text `content_block_start`, `text_delta`, `content_block_stop`, `message_delta` with `end_turn`, `message_stop`). The last `consume` gives a `Finish`. Then the gate gives `None`.
  - `gate_after_refusal_error_gives_nothing`: as `finish_surfaces_refusal_as_error`, but end with `MessageStop` through `consume` (its result contains `Err(Refused)`). Then the gate gives `None`.
  - `gate_after_both_tools_error_gives_nothing`: as `finish_surfaces_both_tools_error`, but end with `MessageStop` through `consume` (its result contains an `Err`). Then the gate gives `None`.
  - `gate_does_not_flush_a_buffered_stop_reason`: `message_start`, `message_delta` with `end_turn`, then the gate gives `Some(_)`, and then `finish()` is empty.

- [ ] **Step 2: Run the tests and make sure they fail to compile**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib gate_`
Expected: FAIL, `no method named gate_stream_error`.

- [ ] **Step 3: Implement `gate_stream_error`** in `impl MessageTranslator`. If `self.terminal_emitted`: `tracing::debug!` with the target `paigasus::anthropic::stream`, the fields `kind` (the variant name, from a small `match` on `ModelError` or from a private helper) and `len` (the length of `e.to_string()`), and the message "stream error after the terminal event". Then return `None`. Otherwise set `self.terminal_emitted = true` and return `Some(e)`. Add a `///` doc comment: what the method gates, and that it never flushes a buffered stop reason.

- [ ] **Step 4: Run the tests and make sure they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib`
Expected: PASS, all tests.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/stream.rs
git commit -m "fix(providers): SMA-891 add a terminal gate for anthropic stream errors" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 2: Anthropic loop uses the gate, with end-to-end tests

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/src/model.rs` (the two error arms of the event loop in `invoke`; the comment above the `None` arm)
- Modify: `crates/paigasus-helikon-providers-anthropic/src/stream.rs` (the `finish()` doc comment, only where it names the transport-error path)
- Create: `crates/paigasus-helikon-providers-anthropic/tests/fixtures/error_after_message_stop.txt`
- Create: `crates/paigasus-helikon-providers-anthropic/tests/fixtures/stray_delta_after_message_stop.txt`
- Modify: `crates/paigasus-helikon-providers-anthropic/tests/messages_streaming.rs`
- Create: `crates/paigasus-helikon-providers-anthropic/tests/transport_error.rs`

**Interfaces:**
- Consumes: `MessageTranslator::gate_stream_error` from Task 1.

- [ ] **Step 1: Write the two fixtures.** Each one starts with a provenance header in the style of `error_after_message_delta.txt`: "HAND-AUTHORED under SMA-891, not captured from the wire". The header names its source shapes (`text_only.txt` and `stream_error.txt`) and says what the file tests. The body is a complete text turn through `message_stop`, as in `text_only.txt`, with a new id (`msg_891a`, `msg_891b`). Then:
  - `error_after_message_stop.txt`: the `event: error` frame of `stream_error.txt`, byte for byte.
  - `stray_delta_after_message_stop.txt`: one `event: content_block_delta` with `index: 7` and an `input_json_delta` with `partial_json: "{}"`.
  - Check that `.gitattributes` gives these files `text eol=lf` (the existing glob covers `tests/fixtures/*.txt`).

- [ ] **Step 2: Write the failing wiremock tests** in `messages_streaming.rs`. Use `run_stream` and `assert_exactly_one_terminal_finish`:
  - `error_event_after_message_stop_gives_no_err`: no item is `Err`, and the last item is `Ok(Finish { reason: Stop })`.
  - `stray_delta_after_message_stop_gives_no_err`: the same assertions.

- [ ] **Step 3: Write the failing raw-TCP test file** `tests/transport_error.rs`:
  - A helper `async fn serve_cut_body(payload: &'static str) -> String`. It binds `tokio::net::TcpListener` on `127.0.0.1:0`, returns `http://<addr>` as the base URL, and spawns a task. The task accepts one connection, reads until `\r\n\r\n`, parses `content-length` (no case), and reads that many body bytes. Then it writes `HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n` and one chunk, `{len:x}\r\n{payload}\r\n`. Then it calls `shutdown().await` and drops the socket. It never writes `0\r\n\r\n`.
  - A helper that builds the model as `run_stream` does (`common::install_crypto_provider()`, `api_key("sk-test")`, `base_url(..)`) and collects the stream in `tokio::time::timeout(Duration::from_secs(10), ..)`. A timeout is a test failure.
  - `transport_error_after_message_stop_gives_no_err`: the payload is a full text turn through `message_stop` (SSE frames as in `text_only.txt`). No item is `Err`. The last item is `Ok(Finish { reason: Stop })`.
  - `transport_error_before_message_stop_gives_transport_err`: the payload stops after the text delta. The last item matches `Err(ModelError::Transport(_))`. This is the control case: it proves that the server makes a transport error.

- [ ] **Step 4: Run the new tests on the unchanged loop and make sure they fail**

Run these two commands separately. With `&&`, the first expected failure stops the second command.

- `cargo test -p paigasus-helikon-providers-anthropic --test messages_streaming after_message_stop`
- `cargo test -p paigasus-helikon-providers-anthropic --test transport_error`

Expected: the two wiremock tests and `transport_error_after_message_stop_gives_no_err` FAIL with a trailing `Err`. The control case PASSES. If the after-stop raw-TCP test passes here, the server does not make a transport error: stop and report.

- [ ] **Step 5: Change the two error arms in `model.rs`.** The `Some(Err(e))` arm sends `ModelError::Transport(e.to_string())` through `translator.gate_stream_error`. The `Err(e)` arm of `translator.consume(parsed)` sends `e` through it. In both arms: `if let Some(e) = .. { yield Err(e); } return;`. Update the comment that names the transport-error arm, so that it says the gate drops an error after the terminal event.

- [ ] **Step 6: Run all crate tests and make sure they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --all-features`
Expected: PASS. This includes `error_after_buffered_stop_reason_emits_no_finish` with no change.

- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic
git commit -m "fix(providers): SMA-891 give no anthropic stream error after the terminal event" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 3: Bedrock translator gate and loop

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (the `impl StreamTranslator` block; `mod tests`, including `every_short_sequence_keeps_the_contract`)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/model.rs` (the `Err(e)` arm of the event loop in `invoke`)

**Interfaces:**
- Produces: `StreamTranslator::gate_stream_error(&mut self, e: ModelError) -> Option<ModelError>`.

- [ ] **Step 1: Write the failing unit tests** in `mod tests` of `stream.rs`. Use the existing helpers (`message_stop`, `metadata`, `tool_use_start`, `SYNTHESIZED_TOOL_NAME`, `feed`, `assert_contract`):
  - `gate_before_terminal_gives_the_error`: new translator, the gate with `ModelError::Transport("reset".into())` gives `Some(ModelError::Transport(_))`. Then `terminal_emitted` is `true`, `finish_emitted` is `false`, and `finish()` is empty. A second call gives `None`.
  - `gate_after_finish_gives_nothing`: `message_stop(EndTurn)` then `metadata(1, 1, None)` gives `Finish`. Then the gate gives `None`.
  - `gate_after_refused_tool_call_gives_nothing`: with `.forbid_tool_calls(true)`, a tool call (as in `terminal_emitted_is_set_by_refused_tool_call`). Then the gate gives `None`.
  - `gate_after_both_tools_error_gives_nothing`: synthesizing mode, as in `terminal_emitted_is_set_by_both_tools_error`. Then the gate gives `None`.
  - `usage_after_refused_tool_then_gate_gives_nothing`: a refused tool call `Err`, then `metadata(3, 4, None)` gives exactly one `Ok(Usage)`. Then the gate gives `None`, `finish_emitted` is `false`, and `finish()` is empty.

- [ ] **Step 2: Run the tests and make sure they fail to compile**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib -- gate_ usage_after_refused`
Expected: FAIL, `no method named gate_stream_error`.

- [ ] **Step 3: Implement `gate_stream_error`** in `impl StreamTranslator`, with the same rules as Task 1. The target is `paigasus::bedrock::stream`. The not-terminal path calls `self.mark_terminal(false)`. Keep the existing `debug_assert!(!self.finish_emitted || self.terminal_emitted);` line at the top, as `consume` and `finish` have it.

- [ ] **Step 4: Extend `every_short_sequence_keeps_the_contract`.** For each sequence and mode, run two variants on two new translators: the existing one that ends with `t.finish()`, and a new one that ends with `if let Some(e) = t.gate_stream_error(ModelError::Transport("reset".into())) { out.push(Err(e)); }`. Check `assert_contract` on both. Change the total to `2 * 3 * (8 + 64 + 512 + 4096)`.

- [ ] **Step 5: Change the `Err(e)` arm in `model.rs`** to `if let Some(e) = translator.gate_stream_error(map_sdk_error(e)) { yield Err(e); } return;`. Update its comment: the arm also receives in-band service exceptions, and the gate drops an error after the terminal event.

- [ ] **Step 6: Run all crate tests and make sure they pass**

Run: `cargo test -p paigasus-helikon-providers-bedrock --all-features`
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock
git commit -m "fix(providers): SMA-891 give no bedrock stream error after the terminal event" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 4: Workspace gates

- [ ] **Step 1: Run the CI gates locally**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --all-features
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --all-features --no-deps
```
Expected: each command exits 0.

- [ ] **Step 2: Check the diff.** `git diff origin/main --stat` lists only the two provider crates, the spec, and the plan. No `Cargo.toml` version change, no `println!` or `dbg!`.
