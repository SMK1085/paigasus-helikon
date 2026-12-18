# SMA-961 LiteLLM Batch Capture Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Serve `CancelOnItem`, `ReasoningCleanStop` and
`ParallelToolCallCleanStop` for the `litellm` conformance subject from one
committed capture, and remove its three `UNCAPTURED` rows.

**Architecture:** Test-crate change only (`tests/provider-stream-conformance`).
The `litellm` module includes the raw capture and splits it into SSE frames. The
three scenarios send the same frames; only `CancelOnItem` has a gate. The pinned
tables and the subject change together, because the suite compares them in both
directions.

**Tech Stack:** Rust, tokio tests, the suite's `PacedServer`.

**Spec:** `docs/superpowers/specs/2026-12-18-sma-961-litellm-batch-capture-design.md`

## Global Constraints

- Work only in
  `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-961`. Do
  not checkout, switch, reset, rebase or stash.
- No change to `crates/**`. The mutation check edits one file there temporarily
  and restores it before any commit.
- The fixture files are committed already (`5e266c08`). Do not edit them.
- Commit subject: `test(providers): SMA-961 <lowercase verb> ...`. Commit messages
  do not name any other `SMA-` issue. End each message with
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Comments use short, plain sentences. Comments in code can cite SMA-858, SMA-859
  and SMA-899.
- Stage explicit paths only. Never `git add -A`.
- If a result differs from the spec, stop and report. Do not adjust the gate, the
  trigger or a floor to get a green test.

## Review Focus

- A later edit to the raw file or to the splitter: the structure test fails (Task 1, test 1).
- A trigger or gate that is not on the batch chunk: the gate test fails (Task 1, test 2).
- A stop reason in front of the gate: the marker test fails (Task 1, test 3).
- A Windows checkout: `.gitattributes` marks `*.raw` as binary, and the size assertion in test 1 finds a change.
- The loop gives an item after a cancel inside the batch: `conforms` fails (Task 1, mutation check).

---

### Task 1: Serve the three scenarios from the capture

**Files:**

- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (the
  `litellm` module and its module doc, about lines 2410-3138)
- Modify: `tests/provider-stream-conformance/src/declines.rs` (`UNCAPTURED`,
  `UNCAPTURED_SCENARIOS`)

**Interfaces:**

- Consumes: `CancelTrigger::FirstNamedToolCall`, `Channel::{Reasoning, Tool}`,
  `ExpectedCall { name, args }`, `Ending::Clean`, and the module's `contains`,
  `script`, `TOOL_NAME` (`"get_weather"`) and `FINISH_REASON_MARKER`.
- Produces, all private to `mod litellm`:
  - `const REASONING_PARALLEL_RAW: &[u8]`, an `include_bytes!` of
    `../fixtures/litellm/reasoning_parallel_tools.raw`
  - `fn captured_frames(raw: &[u8]) -> Vec<Vec<u8>>`, which splits after each
    `\n\n` and keeps the delimiter in the frame
  - `const REASONING_PARALLEL_CALLS: &[ExpectedCall]`: `get_weather` with
    `{"city": "Berlin"}`, then `get_weather` with `{"city": "Paris"}`

- [ ] **Step 1: Write the three failing guard tests in `mod litellm`**

```rust
#[test]
fn reasoning_parallel_script_is_the_capture() {
    assert_eq!(REASONING_PARALLEL_RAW.len(), 26452);
    for scenario in [
        Scenario::CancelOnItem,
        Scenario::ReasoningCleanStop,
        Scenario::ParallelToolCallCleanStop,
    ] {
        let script = script(scenario).expect("served");
        assert_eq!(script.ending, Ending::Clean);
        assert_eq!(script.chunks.concat(), REASONING_PARALLEL_RAW);
        assert_eq!(script.chunks.len(), 137);
        for chunk in &script.chunks {
            assert!(chunk.starts_with(b"data: "));
            let first_blank = chunk.windows(2).position(|w| w == b"\n\n");
            assert_eq!(first_blank, Some(chunk.len() - 2));
        }
        for chunk in &script.chunks[..133] {
            assert!(contains(chunk, b"\"reasoning_content\":\""));
        }
        assert_eq!(script.chunks[136], b"data: [DONE]\n\n");
    }
}

#[test]
fn cancel_on_item_script_gates_after_the_trigger_chunk() {
    let gated = script(Scenario::CancelOnItem).expect("served");
    let i = gated
        .chunks
        .iter()
        .position(|c| contains(c, b"\"tool_calls\""))
        .expect("the trigger's chunk is in the script");
    assert_eq!(gated.gate_after, Some(i + 1));
    assert!(contains(&gated.chunks[i], b"Berlin"));
    assert!(contains(&gated.chunks[i], b"Paris"));
}

#[test]
fn captured_stop_reason_is_behind_the_gate() {
    let gated = script(Scenario::CancelOnItem).expect("served");
    let at: Vec<usize> = gated
        .chunks
        .iter()
        .enumerate()
        .filter(|(_, c)| contains(c, FINISH_REASON_MARKER))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(at, [134]);
}
```

The doc comment of the first test carries the provenance, in the form of
`zero_arg_script_is_the_capture_byte_for_byte`: every row of the spec's table
"The capture", the request file and the config file, then "Removed: nothing.
Added: nothing. Changed: nothing." It also says: the subject requests the model
`prod-fast` and sends no `seed`; the suite does not read the request body; the
SHA-256 is a record and no test checks it.

- [ ] **Step 2: Run the tests to see the failure**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance litellm`
Expected: a compile error, because `REASONING_PARALLEL_RAW` does not exist.

- [ ] **Step 3: Change the `litellm` subject**

- Add the three items of "Produces".
- `script`: the three scenarios send `captured_frames(REASONING_PARALLEL_RAW)`
  with `Ending::Clean`. `gate_after` is the literal `Some(134)` for
  `CancelOnItem` and `None` for the other two.
- `request`: for the three scenarios, send the tool and the user message of
  `reasoning_parallel_tools.request.json`, with no `tool_choice`.
- `fixture_finish_reason`: `Some(FinishReason::Stop)` for `ReasoningCleanStop` and
  `ParallelToolCallCleanStop`; `None` for `CancelOnItem`. The comment says that
  the wire sends `stop` after the calls, and that core permits tool calls with
  `Stop` (`FinishReason::Stop` in `crates/paigasus-helikon-core/src/model.rs`).
- `fixture_channel_order`: `Some(&[Channel::Reasoning, Channel::Tool])` for
  `ReasoningCleanStop`, `None` for every other scenario.
- `fixture_calls`: `REASONING_PARALLEL_CALLS` for the two clean-stop scenarios.
- `cancel_trigger`: `Some(CancelTrigger::FirstNamedToolCall)`. The comment says
  that the trigger is the Berlin call and the follower is the Paris call of the
  same chunk.
- `stream`: remove the three `Outcome::Uncaptured` returns. Keep the
  `ThinkingToolCallCleanStop` decline.

- [ ] **Step 4: Run the suite to see the stale rows**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance`
Expected: the three guard tests pass. `litellm::conforms` fails, because the
three pinned `UNCAPTURED` rows are stale.

- [ ] **Step 5: Change `src/declines.rs`**

- Remove the `litellm` rows for `ReasoningCleanStop`, `ParallelToolCallCleanStop`
  and `CancelOnItem` from `UNCAPTURED`, and the comment above the `CancelOnItem`
  row. Correct the comments above the other two groups if they are now false.
- Remove `Scenario::CancelOnItem` from `UNCAPTURED_SCENARIOS`.
- Add no `KNOWN_GAPS` row.

- [ ] **Step 6: Run the suite**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance`
Expected: PASS, 0 failed.

- [ ] **Step 7: Correct the comments of the `litellm` module**

- Module doc, provenance list: add the new capture (LiteLLM 1.98.0 over Ollama
  0.40.24, 2026-12-18) and the three scenarios that send it. Correct "The one
  exception is the last bullet". Say that the capture has reasoning and then tool
  calls, so this subject covers no text run after reasoning. Correct "this subject
  serves only `Stop` and `ToolCalls`" and the `canonicalize` section only if they
  are now false.
- Item comments: correct each one that says "not served", "no capture" or "no
  claim" for the three scenarios, in `script`, `request`,
  `fixture_finish_reason`, `fixture_channel_order`, `cancel_trigger` and `stream`.

- [ ] **Step 8: Do the mutation check**

In `crates/paigasus-helikon-providers-litellm/src/model.rs`, remove the
`if cancel.is_cancelled() { return; }` block in the loop over
`translator.consume(chunk)` (line 222).

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance litellm::conforms`
Expected: FAIL with `EventAfterCancel` for `CancelOnItem`. Save the failure text
for the report.

Restore: `git restore crates/paigasus-helikon-providers-litellm/src/model.rs`.
Run `git status --short crates` and expect no output. Run the suite again and
expect PASS.

- [ ] **Step 9: Format, lint and commit**

Run: `cargo fmt --all` and
`cargo clippy -p paigasus-helikon-provider-stream-conformance --all-targets -- -D warnings`
Expected: no warnings.

```bash
git add tests/provider-stream-conformance/tests/conformance.rs tests/provider-stream-conformance/src/declines.rs
git commit -m "test(providers): SMA-961 serve cancel-on-item for litellm from a capture"
```

### Task 2: Correct the harness docs

**Files:**

- Modify: `tests/provider-stream-conformance/src/lib.rs`
- Modify: `tests/provider-stream-conformance/src/server.rs` (about line 265)

**Interfaces:** comments only. No code changes.

- [ ] **Step 1: Edit the comments**

- `Scenario::ReasoningCleanStop`: "Reasoning, then optional text, then one or more
  complete tool calls, then a stop reason. The stop reason can be a natural stop.
  `fixture_channel_order` declares the runs. Provider-neutral: any reasoning
  channel serves it."
- `Scenario::ParallelToolCallCleanStop`: "Two or more complete tool calls, then a
  stop reason. The stop reason can be a natural stop."
- Crate doc, after the SMA-958 paragraph: cite the SMA-961 design, which records
  the capture that serves `CancelOnItem`, `ReasoningCleanStop` and
  `ParallelToolCallCleanStop` for `litellm`.
- `PARALLEL_UNCAPTURED`: it is the pair of every subject but `gemini` and
  `litellm`.
- `server.rs`, `script_frames`: the statement about "orders of magnitude smaller"
  is true only for the abort fixtures. The largest fixture is a 26 KB litellm
  capture, and no `Ending::Abort` script sends it.
- Search both files for other statements about `litellm`, `CancelOnItem` or these
  two scenarios that are now false, and correct them.

- [ ] **Step 2: Verify**

Run: `cargo fmt --all -- --check`,
`cargo test -p paigasus-helikon-provider-stream-conformance` and
`RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-provider-stream-conformance --no-deps`
Expected: all pass.

- [ ] **Step 3: Commit**

```bash
git add tests/provider-stream-conformance/src/lib.rs tests/provider-stream-conformance/src/server.rs
git commit -m "test(providers): SMA-961 correct the harness docs for the litellm capture"
```
