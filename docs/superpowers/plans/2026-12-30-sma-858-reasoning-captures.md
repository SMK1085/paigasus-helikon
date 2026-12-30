# SMA-858 Reasoning Captures Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `bedrock` and `openai/responses` serve `ReasoningCleanStop` from committed captures, and the `UNCAPTURED` table becomes empty.

**Architecture:** Each subject module in `tests/conformance.rs` reads its `.raw` file with `include_bytes!` and sends each frame unchanged. A guard test per capture holds the provenance and the exact shape. The pinned tables and the harness mocks change with the subject that they describe.

**Tech Stack:** Rust, `tokio`, `aws-smithy-eventstream`, `serde_json`. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-30-sma-858-reasoning-captures-design.md`

## Global Constraints

- The captures are committed already (`955eb897`). Never edit a `.raw` file.
- Change no production crate, and no test or fixture of a production crate.
- If a scenario fails on the captured bytes, stop and report. Do not change the capture or a translator.
- Write comments and docs in ASD-STE100 Simplified Technical English: short sentences, active voice, no idiom.
- Decline and uncaptured reasons are literal strings, copied by hand. `encodes_stop_reason` stays measured from the bytes.
- Commit type: `test(providers): SMA-858 ...`, or `docs(docs): SMA-858 ...` for the runbook. End each commit message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Stage files by explicit path. Never use `git add -A`. Never move HEAD, change the branch, stash or push.
- Run cargo in the foreground and wait for the result.
- Work only in `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-858`. `conformance.rs`, `lib.rs`, `declines.rs` and `server.rs` are in `tests/provider-stream-conformance/`. Line numbers are from before the change.

## Review Focus

1. A capture whose reasoning deltas are all empty: the guard test must fail, because the harness floor accepts it (Tasks 1 and 2, the "not blank" assertion).
2. A translator that drops reasoning: `conforms` must fail (Task 4, mutation).
3. A translator that changes the call arguments: `conforms` must fail with `ToolCallsMismatch` (Task 4, mutation).
4. A later pair with no capture: an empty `UNCAPTURED` table must still reject an unpinned `Uncaptured` outcome (existing test `an_unpinned_uncaptured_pair_fails`, plus Task 1 Step 4).
5. A Windows checkout that changes line endings: `.gitattributes` marks `*.raw` as binary, and the byte-count assertions fail if it does not (Tasks 1 and 2).

---

### Task 1: `bedrock` serves `ReasoningCleanStop`

**Files:**

- Modify: `tests/conformance.rs` (module `bedrock` and its module doc)
- Modify: `src/declines.rs:149-164` (the `bedrock` row only)
- Modify: `src/lib.rs:2104-2160` and `src/lib.rs:3487-3525`

**Interfaces:**

- Consumes: `split_frames(&[u8]) -> Vec<Vec<u8>>`, `decode_frames`, `event_types(&[Vec<u8>]) -> Vec<String>`, `contains`, `MESSAGE_STOP_EVENT_TYPE`, `TOOL_NAME`, all in scope in the module.
- Produces: a top-level helper in `tests/conformance.rs`, next to `assert_calls_in_sequence`: `fn runs<T: PartialEq>(items: impl IntoIterator<Item = T>) -> Vec<(T, usize)>`. It gives each run of equal neighbours and its length.

- [ ] **Step 1: Write the failing guard test.** Add `const REASONING_RAW: &[u8] = include_bytes!("../fixtures/bedrock/reasoning_text_tool_call.raw");`, the helper `runs`, and this test after `parallel_script_is_the_capture`:

```rust
#[test]
fn reasoning_script_is_the_capture() {
    assert_eq!(REASONING_RAW.len(), 12608);
    let script = script(Scenario::ReasoningCleanStop).expect("served");
    assert_eq!(script.ending, Ending::Clean);
    assert_eq!(script.gate_after, None);
    assert_eq!(script.chunks.len(), 49);
    assert_eq!(script.chunks.concat(), REASONING_RAW);

    let types = event_types(&script.chunks);
    assert_eq!(
        runs(types.iter().map(String::as_str)),
        [
            ("messageStart", 1),
            // 29 reasoning text deltas and one signature delta.
            ("contentBlockDelta", 30),
            ("contentBlockStop", 1),
            ("contentBlockDelta", 8),
            ("contentBlockStop", 1),
            ("contentBlockStart", 1),
            ("contentBlockDelta", 4),
            ("contentBlockStop", 1),
            ("messageStop", 1),
            ("metadata", 1),
        ]
    );
    let stops = script
        .chunks
        .iter()
        .filter(|c| contains(c, MESSAGE_STOP_EVENT_TYPE.as_bytes()))
        .count();
    assert_eq!(stops, 1);

    let payloads: Vec<serde_json::Value> = decode_frames(REASONING_RAW)
        .iter()
        .map(|(_, p)| serde_json::from_slice(p).expect("each payload is JSON"))
        .collect();
    let mut blocks: Vec<u64> = payloads
        .iter()
        .filter_map(|p| p["contentBlockIndex"].as_u64())
        .collect();
    blocks.dedup();
    assert_eq!(blocks, [0, 1, 2]);

    let reasoning: Vec<&str> = payloads
        .iter()
        .filter_map(|p| p["delta"]["reasoningContent"]["text"].as_str())
        .collect();
    assert_eq!(reasoning.len(), 29);
    assert!(!reasoning.concat().trim().is_empty());
}
```

- [ ] **Step 2: Run it.** `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance bedrock::reasoning_script_is_the_capture`. Expected: FAIL, panic `served` (the script is `None`).

- [ ] **Step 3: Serve the scenario in the `bedrock` module.**
  - `script`: `Scenario::ReasoningCleanStop => (split_frames(REASONING_RAW), None, Ending::Clean)`.
  - `stream`: remove the `Uncaptured` arm.
  - `fixture_finish_reason`: `Some(FinishReason::ToolCalls)`.
  - `fixture_channel_order`: `Some(&[Channel::Reasoning, Channel::Text, Channel::Tool])` for this scenario, `None` for the others. Replace the "makes no claim" comment.
  - `fixture_calls`: a new `const REASONING_CALLS: &[ExpectedCall]` with one call, `TOOL_NAME` and `r#"{"city": "Berlin"}"#`.
  - `request`: the user message of `fixtures/bedrock/reasoning_text_tool_call.request.json` verbatim, and the same tool as the parallel arm. Add a comment: the request does not set the reasoning options, because the script is fixed and the suite does not read the request body.

- [ ] **Step 4: Change the pinned data in the same commit.**
  - `declines.rs`: remove the `bedrock` row of `UNCAPTURED`. The `openai/responses` row stays until Task 2. Correct the comment above the rows.
  - `lib.rs`: remove `BEDROCK_UNCAPTURED` and the `uncaptured` half of the tuple in `Subject::conforming`, with its part of the `unserved` chain and of the docs. Set `uncaptured: &[]`.
  - `lib.rs`, `a_declined_outcome_for_an_uncaptured_pair_fails`: add `pinned_uncaptured: &[(Scenario::ReasoningCleanStop, "no captured reasoning stream")]`, and call `conforms_with_pinned(&subject)` in place of `assert_conforms(&subject)`. The `declines` list must match the real `bedrock` declines plus the wrong one. Keep both message assertions.

- [ ] **Step 5: Write the provenance and correct the docs.**
  - The doc of the guard test has the form of `parallel_script_is_the_capture`. Take each value from the `bedrock` column of spec §4: CAPTURED, endpoint, inference profile, 2026-12-30 11:05:13 UTC, the botocore script `docs/superpowers/probes/2026-12-15-sma-944-bedrock-stream-capture.py`, request file, 12608 bytes, SHA-256, "No test checks the SHA-256", findings 1 to 4, and "Removed: nothing. Added: nothing. Changed: nothing."
  - Say why the "not blank" assertion exists: the floor accepts an empty `ReasoningDelta`.
  - Read the full module doc (112-175) and correct each statement that is now false. Known places: "Two captured streams", the captured-scenario list, the event orders, the `.raw` paragraph. In the module: 179-180, 475-487, 576-580, 767-769, 806-809, 816-821, 969-973.

- [ ] **Step 6: Run the full crate.** `cargo test -p paigasus-helikon-provider-stream-conformance`. Expected: all tests pass. Then `cargo fmt --all -- --check` and `cargo clippy -p paigasus-helikon-provider-stream-conformance --all-targets --all-features -- -D warnings`. Expected: exit 0.

- [ ] **Step 7: Commit** `conformance.rs`, `declines.rs` and `lib.rs`: `test(providers): SMA-858 serve a bedrock reasoning stream from a capture`.

### Task 2: `openai/responses` serves `ReasoningCleanStop`

**Files:**

- Modify: `tests/conformance.rs` (module `openai_responses` and its module doc)
- Modify: `src/declines.rs:142-164` and `src/declines.rs:213-216`

**Interfaces:**

- Consumes: `runs` from Task 1, `captured_frames(&[u8]) -> Vec<Vec<u8>>`, `captured_json(&[u8]) -> Option<Value>`, `COMPLETED_MARKER`, `contains`.
- Produces: `UNCAPTURED` and `UNCAPTURED_SCENARIOS` equal to `&[]`.

- [ ] **Step 1: Write the failing guard test.** Add `const REASONING_RAW: &[u8] = include_bytes!("../fixtures/openai_responses/reasoning_tool_call.raw");` and:

```rust
#[test]
fn reasoning_script_is_the_capture() {
    assert_eq!(REASONING_RAW.len(), 36455);
    let script = script(Scenario::ReasoningCleanStop).expect("served");
    assert_eq!(script.ending, Ending::Clean);
    assert_eq!(script.gate_after, None);
    assert_eq!(script.chunks.len(), 87);
    assert_eq!(script.chunks.concat(), REASONING_RAW);

    let events: Vec<serde_json::Value> = script
        .chunks
        .iter()
        .map(|c| captured_json(c).expect("this wire has no [DONE]"))
        .collect();
    assert_eq!(
        runs(events.iter().map(|e| e["type"].as_str().expect("a type"))),
        [
            ("response.created", 1),
            ("response.in_progress", 1),
            ("response.output_item.added", 1),
            ("response.reasoning_summary_part.added", 1),
            ("response.reasoning_summary_text.delta", 66),
            ("response.reasoning_summary_text.done", 1),
            ("response.reasoning_summary_part.done", 1),
            ("response.output_item.done", 1),
            ("response.output_item.added", 1),
            ("response.function_call_arguments.delta", 10),
            ("response.function_call_arguments.done", 1),
            ("response.output_item.done", 1),
            ("response.completed", 1),
        ]
    );
    let stops = script
        .chunks
        .iter()
        .filter(|c| contains(c, COMPLETED_MARKER))
        .count();
    assert_eq!(stops, 1);

    let mut items: Vec<u64> = events
        .iter()
        .filter_map(|e| e["output_index"].as_u64())
        .collect();
    items.dedup();
    assert_eq!(items, [0, 1]);

    let reasoning: String = events
        .iter()
        .filter(|e| e["type"] == "response.reasoning_summary_text.delta")
        .map(|e| e["delta"].as_str().expect("a text delta"))
        .collect();
    assert!(!reasoning.trim().is_empty());
}
```

- [ ] **Step 2: Run it.** `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance openai_responses::reasoning_script_is_the_capture`. Expected: FAIL, panic `served`.

- [ ] **Step 3: Serve the scenario in the `openai_responses` module.**
  - `script`: `(captured_frames(REASONING_RAW), None, Ending::Clean)`.
  - `stream`: remove the `Uncaptured` arm.
  - `fixture_finish_reason`: `Some(FinishReason::ToolCalls)`.
  - `fixture_channel_order`: `Some(&[Channel::Reasoning, Channel::Tool])` for this scenario, `None` for the others. Its comment says that the recording has no text, so this subject covers no text run after reasoning.
  - `fixture_calls`: a new `const REASONING_CALLS` with one call, `TOOL_NAME` and `r#"{"city":"Lima","unit":"c"}"#`.
  - `request`: message `What is the weather in Lima?`. Tool: `TOOL_NAME`, `Get the weather for a city.`, schema `{"type":"object","properties":{"city":{"type":"string"},"unit":{"type":"string","enum":["c","f"]}},"required":["city","unit"],"additionalProperties":false}`. A comment says three things: the message is not from the recording, which does not have it; the recorded request also offered `read_file`; the request does not set the reasoning options, because the suite does not read the request body.

- [ ] **Step 4: Empty the table.**
  - `UNCAPTURED: ... = &[];`. Extend its doc: "No pair is uncaptured now: each subject serves or declines each scenario. The table stays, so that a new pair without a capture needs a reviewed row." Do not say that each pair has a capture.
  - `UNCAPTURED_SCENARIOS: &[Scenario] = &[];`. Its doc says that a new row also needs an edit here.

- [ ] **Step 5: Write the provenance and correct the docs.**
  - The doc of the guard test uses the `openai/responses` column of spec §4: CAPTURED, endpoint, `gpt-6.1-sol`, 2026-11-14 15:40:20 UTC (from `created_at`), 36455 bytes, SHA-256, "No test checks the SHA-256". "Request: not recorded", then what `response.created` shows: the tools `read_file` and `get_weather`, effort `medium`, summary `detailed`. Origin: the SMA-769 recording in the paigasus-core repository, also committed with a comment header as `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_reasoning_then_call_recorded.txt`; `cmp` found the bytes identical on 2026-12-30. "Removed: nothing. Added: nothing. Changed: nothing."
  - Read the full module doc and correct each false statement. Known places: "Fixture provenance", 6100-6103, 6180, 6418-6425 ("uncaptured"), 6576-6582, 6691-6698, 6702-6705, and the doc of `scan_finds_only_the_terminal_event`.

- [ ] **Step 6: Run the full crate, fmt and clippy** with the commands of Task 1 Step 6. Expected: all pass, exit 0.

- [ ] **Step 7: Commit** `conformance.rs` and `declines.rs`: `test(providers): SMA-858 serve a responses reasoning stream from a capture`.

### Task 3: Remaining docs

**Files:**

- Modify: `src/lib.rs` (crate doc, after the SMA-859 entry)
- Modify: `src/server.rs:266-268`
- Modify: `tests/conformance.rs` (module `gemini`, about 5511-5516 and 5844)
- Modify: `docs/runbooks/bedrock-live-capture.md`

- [ ] **Step 1: Crate doc.** Cite the SMA-858 design. It records the captures that serve `ReasoningCleanStop` for `bedrock` and `openai/responses`.
- [ ] **Step 2: `server.rs`.** The largest fixture is now the 36 KB `openai_responses` reasoning capture. No abort script sends it. Keep the 64 KB argument.
- [ ] **Step 3: `gemini`.** Remove "uncaptured" from the two comments. `gemini` declines only.
- [ ] **Step 4: Runbook.**
  - "Before you commit a capture", step 1: a hit in a frame checksum of a binary capture is allowed, if a search of the decoded payloads has no hit.
  - "Prior rounds", new entry **SMA-858 (2026-12-30)**: the script captured `reasoning_text_tool_call.raw`. `thinking.type: enabled` gave HTTP 400 on `eu.anthropic.claude-haiku-5-5`. Adaptive thinking with a simple prompt gave no reasoning (2 of 2). Adaptive thinking with `display: summarized`, effort `max` and a puzzle prompt gave reasoning (2 of 2). No run separates the effort from the prompt. Link the probe folder.
- [ ] **Step 5: Search.** `grep -rn -i 'uncaptured\|SMA-858\|no captured' tests/provider-stream-conformance/src tests/provider-stream-conformance/tests`. Read each hit. Expected: no statement says that a pair is uncaptured now.
- [ ] **Step 6: Verify.** The commands of Task 1 Step 6, then `npx --no-install markdownlint-cli2 docs/runbooks/bedrock-live-capture.md` with a line "Linting: N files" where N is 1 or more. Expected: 0 issues.
- [ ] **Step 7: Commit** in two commits: `test(providers): SMA-858 correct the capture comments` and `docs(docs): SMA-858 record the bedrock reasoning capture in the runbook`.

### Task 4: Mutation checks and CI gates (no commit)

**Files:** temporary edits only. Revert each edit with a targeted reverse edit, then confirm that `git status --short` is empty.

- [ ] **Step 1: Declared call.** For each subject, change the city in `REASONING_CALLS` to `Rome` and run its `conforms` test. Expected: FAIL with `ToolCallsMismatch`. Revert.
- [ ] **Step 2: Dropped reasoning.** In `crates/paigasus-helikon-providers-bedrock/src/stream.rs:561`, do not push the `ReasoningDelta`. In `crates/paigasus-helikon-providers-openai/src/backend/responses.rs:1476`, return an empty list. Run each `conforms` test. Expected: FAIL for `ReasoningCleanStop`. Revert.
- [ ] **Step 3: Record** the exact failure line of the four runs for the PR body.
- [ ] **Step 4: Run the CI gate list** of `CLAUDE.md` in the foreground. Expected: exit 0 for each command.
