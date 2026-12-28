# SMA-859 Parallel Tool-Call Captures Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Four conformance subjects serve `ParallelToolCallCleanStop`, and two serve `ToolCallCleanStop`, from committed captures.

**Architecture:** Each script reads a committed `.raw` file with `include_bytes!`, splits it into wire frames, and sends the frames unchanged. One task per subject, in sequence, because all tasks edit the same files. Each task removes its own `UNCAPTURED` row, because the suite checks the table against the served scenarios in both directions.

**Tech Stack:** Rust, `serde_json`, `aws-smithy-eventstream`, the suite crate `paigasus-helikon-provider-stream-conformance`.

**Spec:** `docs/superpowers/specs/2026-12-28-sma-859-parallel-tool-call-captures-design.md`

## Global Constraints

- Change only `tests/provider-stream-conformance/`. No permanent change to a crate under `crates/`, and no edit to a file in `fixtures/`.
- The captures are already committed. Their provenance values are in the table of spec §4. Copy them from there.
- **If a scenario fails on the captured bytes, stop and report. Do not change the capture, the translator or the check.**
- Comments use short, plain sentences in the style of the file.
- Do not name another open Linear issue in a commit message. SMA-859 only.
- Commit messages: `test(providers): SMA-859 <lowercase verb> ...`, with the trailer `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. `git add` with explicit paths.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-provider-stream-conformance --all-targets --all-features -- -D warnings`.
- Run cargo in the foreground. Do not move `HEAD` or change the branch.

Shared names: `T` is `tests/provider-stream-conformance/tests/conformance.rs`, `L` is `.../src/lib.rs`, `D` is `.../src/declines.rs`, `E` is `.../src/eventstream.rs`. `TEST` is `cargo test -p paigasus-helikon-provider-stream-conformance`. Line numbers are those of commit `21c8a3675`.

The request values of the captures, for each `request()`:

- Tool: `get_weather`, description `Get the current weather for a city.`, schema `{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}`. No tool choice.
- Single message: `What is the weather in Berlin?`
- Parallel message: `Get the weather in Berlin and the weather in Paris. Call the tool for both cities in one turn.`

## Review Focus

- A Bedrock body that ends inside a frame, or has a changed byte: `split_frames` panics and returns no partial list (Task 1).
- A checkout that changes line endings: the byte count of each guard test fails (each task).
- `response.completed` repeats both calls: the sequence check must read the top-level `output_index` only (Task 4).
- `openai_chat::fixture_calls` and `bedrock::fixture_calls` have a `_ => &[]` arm: a missing entry compiles. The mutation step of each task proves that the comparison runs.
- An SSE frame with no JSON (`[DONE]`): the sequence check skips it and does not panic (Task 3).

---

### Task 1: Frame helpers and the `bedrock` parallel capture

**Files:** Modify `E`, `T` (module `bedrock`, helper of `litellm` at 2751-2764), `D`, `L`.

**Interfaces — produces:**
- `E`: `pub fn split_frames(raw: &[u8]) -> Vec<Vec<u8>>`
- `T`, top level: `fn captured_frames(raw: &[u8]) -> Vec<Vec<u8>>` (moved from `litellm`, body unchanged)
- `T`, top level: `fn assert_calls_in_sequence(indexes: &[u64])`

- [ ] **Step 1: Write the failing `split_frames` tests in `E`**

```rust
#[test]
fn split_frames_returns_the_original_bytes_of_each_frame() {
    let (a, b) = (frame_raw("messageStart", b"{}"), frame_raw("messageStop", b"{\"x\":1}"));
    assert_eq!(split_frames(&[a.clone(), b.clone()].concat()), vec![a, b]);
}

#[test]
#[should_panic(expected = "the input ends inside a frame")]
fn split_frames_rejects_a_cut_frame() {
    let bytes = frame_raw("messageStart", b"{}");
    split_frames(&bytes[..bytes.len() - 1]);
}

#[test]
#[should_panic(expected = "captured bytes should decode as eventstream frames")]
fn split_frames_rejects_a_changed_byte() {
    let mut bytes = frame_raw("messageStart", b"{}");
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    split_frames(&bytes);
}
```

- [ ] **Step 2: Run** `TEST split_frames`. Expected: a compile error, `split_frames` not found.
- [ ] **Step 3: Implement `split_frames`.** Use `MessageFrameDecoder` as `decode_frames` does, with the same two panic messages. Slice the input by the cursor movement of each decoded frame. Name `split_frames` in the module doc (first lines and lines 13-15) as the way to serve a captured body with its original headers and CRCs.
- [ ] **Step 4: Run** `TEST split_frames`. Expected: 3 passed.
- [ ] **Step 5: Move `captured_frames` to the top level of `T`**, near the imports. Add there:

```rust
/// Panic unless the frames of call 0 all come before the frames of call 1.
///
/// This records that the capture has no interleaved arguments.
fn assert_calls_in_sequence(indexes: &[u64]) {
    let mut runs = indexes.to_vec();
    runs.dedup();
    assert_eq!(runs, [0, 1], "call index of each frame: {indexes:?}");
}
```

- [ ] **Step 6: Write the failing guard test `parallel_script_is_the_capture` in `bedrock`.** Constant: `PARALLEL_RAW`. Its doc comment is the provenance record of spec §5.4. Assertions:
  - `PARALLEL_RAW.len() == 3082`; `script(ParallelToolCallCleanStop)` is `Some`, with `Ending::Clean`, `gate_after == None` and 15 chunks; `chunks.concat() == PARALLEL_RAW`.
  - The event types from `event_types(&script.chunks)` are, in order: `messageStart`; `contentBlockStart`, 4 × `contentBlockDelta`, `contentBlockStop`; the same six again; `messageStop`; `metadata`.
  - Exactly one chunk contains `MESSAGE_STOP_EVENT_TYPE`.
  - `assert_calls_in_sequence` over the `contentBlockIndex` of each `decode_frames` payload that has one.
- [ ] **Step 7: Run** `TEST bedrock::parallel`. Expected: FAIL, because the script is `None`.
- [ ] **Step 8: Serve the scenario.** `script`: `split_frames(PARALLEL_RAW)`. `fixture_finish_reason`: `Some(ToolCalls)`. `fixture_calls`: `PARALLEL_CALLS`, two `ExpectedCall`s with name `get_weather` and args `{"city": "Berlin"}`, then `{"city": "Paris"}`. `request`: the parallel request above. `stream`: remove the `Uncaptured` arm.
- [ ] **Step 9: Update the tables.** `D`: remove the `bedrock` parallel row. `L`: remove `PARALLEL_UNCAPTURED` from `BEDROCK_UNCAPTURED` (2074), and make the override at 3384 `uncaptured: &[]`.
- [ ] **Step 10: Correct the comments** of `bedrock`: 70-80, 94-97, 103-107, 117-121, 406-410, and each other statement in the module that there is one captured scenario. Read the module doc in full.
- [ ] **Step 11: Run** `TEST`. Expected: all pass.
- [ ] **Step 12: Mutations, each reverted.** (a) `PARALLEL_CALLS`: Paris to Rome. Expected: `bedrock::conforms` fails with `ToolCallsMismatch`. (b) In `crates/paigasus-helikon-providers-bedrock/src/stream.rs`, make the tool input delta use the block entry of index 0 for each block. Expected: `bedrock::conforms` fails. Record both outputs in the report. `git diff --stat crates/` must be empty after.
- [ ] **Step 13: Commit** `test(providers): SMA-859 serve the bedrock parallel tool-call capture`.

---

### Task 2: The two `anthropic` captures

**Files:** Modify `T` (module `anthropic`), `D`, `L`.

**Interfaces — consumes:** `captured_frames`, `assert_calls_in_sequence` (Task 1). **Produces, at the top level of `T`:** `fn captured_json(frame: &[u8]) -> Option<serde_json::Value>`. It returns the JSON of the frame's `data:` line, and `None` for `[DONE]`. It panics on other text that is not JSON.

- [ ] **Step 1: Write the failing guard tests in `anthropic`**, with provenance doc comments. Constants: `SINGLE_RAW`, `PARALLEL_RAW`. Both tests check `Ending::Clean`, `gate_after == None`, the joined bytes, and exactly one chunk with `STOP_REASON_MARKER`.
  - `single_tool_call_script_is_the_capture`: `ToolCallCleanStop`, 1794 bytes, 10 chunks.
  - `parallel_script_is_the_capture`: `ParallelToolCallCleanStop`, 2637 bytes, 16 chunks, and `assert_calls_in_sequence` over the top-level `index` of each frame whose `type` starts with `content_block_`.
- [ ] **Step 2: Run** `TEST anthropic::`. Expected: both new tests fail.
- [ ] **Step 3: Serve both scenarios** with `captured_frames`. `fixture_finish_reason`: `ToolCalls`. `fixture_calls`: `SINGLE_CALLS` (one call, `{"city": "Berlin"}`) and `PARALLEL_CALLS` (Berlin, Paris). `stream`: remove the `Uncaptured` arm. `request`: split the shared tool arm, so that `ToolCallCleanStop` and `ParallelToolCallCleanStop` send the captured requests and `ThinkingToolCallCleanStop` does not change.
- [ ] **Step 4: Remove `tool_use_start` and `input_json_delta`.** `scan_finds_only_a_populated_stop_reason` uses `tool_use_start_at(0, ..)` and `input_json_delta_at(0, ..)`. Move the useful doc text to the `_at` forms. `tool_use_start_at` cites `thinking_text_tool_use.txt` line 141 and says that it drops `caller`.
- [ ] **Step 5: Update the tables.** `D`: remove the `anthropic` parallel row. `L`: 2105 becomes `&[]`.
- [ ] **Step 6: Correct the comments** of `anthropic`: 3312-3320, 3365-3373, 3477-3490, 3513-3525, 3737-3739, 3995-4001, 4143-4149, 4167-4168, 4230 and 4473-4474. No comment cites `parallel_tool_use.txt` or `tool_use_then_continuation.txt` as a source. Read the module doc in full.
- [ ] **Step 7: Run** `TEST`. Expected: all pass.
- [ ] **Step 8: Mutations, each reverted.** (a) Berlin to Rome in `SINGLE_CALLS`; (b) Paris to Rome in `PARALLEL_CALLS`. Expected: `ToolCallsMismatch`. (c) In `crates/paigasus-helikon-providers-anthropic/src/stream.rs`, make the `InputJsonDelta` arm use block 0 for each block. Expected: `anthropic::conforms` fails. Record the outputs. `git diff --stat crates/` must be empty after.
- [ ] **Step 9: Commit** `test(providers): SMA-859 serve the anthropic tool-call captures`.

---

### Task 3: The two `openai/chat` captures

**Files:** Modify `T` (module `openai_chat`), `D`, `L`.

**Interfaces — consumes:** `captured_frames`, `assert_calls_in_sequence` (Task 1), `captured_json` (Task 2).

- [ ] **Step 1: Write the failing guard tests in `openai_chat`**, in the form of Task 2 with `FINISH_REASON_MARKER`. The last chunk of each is `b"data: [DONE]\n\n"`.
  - `single_tool_call_script_is_the_capture`: 2998 bytes, 9 chunks.
  - `parallel_script_is_the_capture`: 4723 bytes, 14 chunks, and `assert_calls_in_sequence` over `choices[0].delta.tool_calls[0].index`. Do not read `choices[0].index`.
- [ ] **Step 2: Run** `TEST openai_chat::`. Expected: both new tests fail.
- [ ] **Step 3: Serve both scenarios** with `captured_frames`. `fixture_finish_reason`: `ToolCalls`. `fixture_calls`: `SINGLE_CALLS` with `{"city":"Berlin"}` (no space), and `PARALLEL_CALLS` with `{"city": "Berlin"}` and `{"city": "Paris"}`. `request`: the captured requests; `FragmentedToolName` keeps its own. `stream`: remove the `Uncaptured` arm.
- [ ] **Step 4: Keep `tool_call_start` and `tool_call_args`** for `FragmentedToolName`, with their citation of `tool_call_stream_fragmented_name.txt`. Remove the mention of `chat_parallel_tool_calls.txt` (1979). Do not cite the new captures there.
- [ ] **Step 5: Update the tables.** `D`: remove the `openai/chat` parallel row. `L`: 2098 becomes `&[]`; remove `PARALLEL_UNCAPTURED` from the override at 2708.
- [ ] **Step 6: Correct the comments** of `openai_chat`: 1734-1738, 1751-1754, 1800-1805, 2027-2029 and 2313-2314. Read the module doc in full.
- [ ] **Step 7: Run** `TEST`. Expected: all pass.
- [ ] **Step 8: Mutations, each reverted.** (a) and (b) as in Task 2. (c) In `crates/paigasus-helikon-providers-openai/src/backend/chat.rs`, make each tool-call delta use index 0. Expected: `openai_chat::conforms` fails. Record the outputs. `git diff --stat crates/` must be empty after.
- [ ] **Step 9: Commit** `test(providers): SMA-859 serve the openai chat tool-call captures`.

---

### Task 4: The `openai/responses` capture and the shared docs

**Files:** Modify `T` (module `openai_responses`), `D`, `L`.

**Interfaces — consumes:** `captured_frames`, `assert_calls_in_sequence`, `captured_json`.

- [ ] **Step 1: Write the failing guard test `parallel_script_is_the_capture` in `openai_responses`**, in the form of Task 2 with `COMPLETED_MARKER`: 7526 bytes, 11 chunks, and `assert_calls_in_sequence` over the top-level `output_index`. Also assert that the last chunk has no top-level `output_index` and contains both `Berlin` and `Paris`.
- [ ] **Step 2: Run** `TEST openai_responses::`. Expected: the new test fails.
- [ ] **Step 3: Serve the scenario** with `captured_frames`. `fixture_finish_reason`: `ToolCalls`. `fixture_calls`: `PARALLEL_CALLS` with `{"city": "Berlin"}` and `{"city": "Paris"}`. `request`: the parallel request. `stream`: remove the `Uncaptured` arm.
- [ ] **Step 4: Finish the tables.** `D`: remove the last parallel row and the comment above the four rows, and remove `ParallelToolCallCleanStop` from `UNCAPTURED_SCENARIOS`. `L`: remove the constant `PARALLEL_UNCAPTURED` and its last use (2678).
- [ ] **Step 5: Correct the docs.**
  - `L`, `fixture_calls` (396-403): another scenario can declare its calls, and the floor then compares them.
  - `L`, `Scenario::ParallelToolCallCleanStop`: in each served capture the calls come one after the other, or whole in one chunk. No capture has interleaved arguments (SMA-859 design, §4).
  - `L`, crate doc: cite the SMA-859 design after the SMA-961 entry.
  - `T`, `openai_responses`: the "Fixture provenance" section, the `frame` doc, and 5925-5928. The reasoning scenario stays uncaptured.
- [ ] **Step 6: Search.** `grep -rn "SMA-859\|parallel_tool_use.txt\|tool_use_then_continuation.txt\|chat_parallel_tool_calls.txt\|PARALLEL_UNCAPTURED" tests/provider-stream-conformance/{src,tests}`. Expected: only provenance text and the design citation that this plan adds.
- [ ] **Step 7: Run** `TEST`. Expected: all pass.
- [ ] **Step 8: Mutations, each reverted.** (a) Paris to Rome. Expected: `ToolCallsMismatch`. (b) In `crates/paigasus-helikon-providers-openai/src/backend/responses.rs`, make each argument delta use the first registered call. Expected: `openai_responses::conforms` fails. Record the outputs. `git diff --stat crates/` must be empty after.
- [ ] **Step 9: Commit** `test(providers): SMA-859 serve the openai responses parallel capture`.

---

### Task 5: Full gates (coordinator)

- [ ] **Step 1: Run the CI gate list** of `CLAUDE.md` → "Common commands". The change touches no public API, so `check-doc-coverage.sh` can stay with CI.
- [ ] **Step 2: Confirm the scope.** `git diff --stat origin/main -- crates/` is empty.
