# SMA-1139 Bedrock `ThinkingToolCallCleanStop` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The `bedrock` conformance subject serves `ThinkingToolCallCleanStop` from the committed reasoning capture.

**Architecture:** Test-only change in the never-published crate `paigasus-helikon-provider-stream-conformance`. The harness floor does not change. The pinned `DECLINED` table, the subject arms and the harness mocks change together, because the suite compares them in both directions.

**Tech Stack:** Rust, tokio tests.

**Spec:** `docs/superpowers/specs/2026-12-30-sma-1139-bedrock-thinking-tool-call-design.md`

## Global Constraints

- No change under `crates/`. No change to a fixture.
- All changed comments and messages use Simplified Technical English: short sentences, active voice.
- The strings in `DECLINED`, in `tests/conformance.rs` and in the `src/lib.rs` mocks are equal, byte for byte.
- Commit type and scope: `test(providers): SMA-1139 ...`.

## Review Focus

1. The capture loses its signature delta: `reasoning_script_is_the_capture` fails with a direct message (Task 1, step 1).
2. A later edit splits the shared script arm: the same test checks both scenarios (Task 1, step 1).
3. The translator drops the call-scoped event or the signature: `bedrock::conforms` fails (Task 2).

## Files

- `tests/provider-stream-conformance/src/declines.rs`: rows, comment, table doc.
- `tests/provider-stream-conformance/src/lib.rs`: scenario doc, `Outcome::Declined` doc, panic text, crate doc, mocks.
- `tests/provider-stream-conformance/tests/conformance.rs`: `bedrock` arms, the four other subjects, comments.

### Task 1: Serve the scenario and correct the declines

- [ ] **Step 1: Write the failing test.** In `bedrock::reasoning_script_is_the_capture`, run the script checks (ending, gate, chunk count, joined bytes) for each of
  `[Scenario::ThinkingToolCallCleanStop, Scenario::ReasoningCleanStop]`, with the scenario in each assert message. Add after the reasoning-text asserts:

```rust
let signatures: Vec<&str> = payloads
    .iter()
    .filter_map(|p| p["delta"]["reasoningContent"]["signature"].as_str())
    .collect();
assert_eq!(signatures.len(), 1);
assert!(!signatures[0].trim().is_empty());
```

- [ ] **Step 2: Run it.** `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance bedrock::reasoning_script`. Expected: FAIL on `expect("served")`.
- [ ] **Step 3: Change the `bedrock` subject** as in spec §5.2: one `script` arm for both scenarios, the `request` condition for both, `fixture_finish_reason` gives `ToolCalls`, and no `Declined` arm in `stream`. Correct each `bedrock` comment that lists the scenarios of the capture.
- [ ] **Step 4: Change `declines.rs`** as in spec §5.3: remove the `bedrock` row, use the new comment and the four new reasons, and widen the doc of `DECLINED`.
- [ ] **Step 5: Change the four other subjects** in `tests/conformance.rs`. The `Declined` arms use the reasons of spec §5.3. The `script` comments become `// Declined — see the reason in `stream`.` Give the `openai_responses` module doc the new reason. Where a subject then has two adjacent arms with the same reason, join them.
- [ ] **Step 6: Change `src/lib.rs`.** The scenario doc is the text of spec §5.1. Widen the doc of `Outcome::Declined` and the "unexpected decline" panic text (spec §5.3). Cite this design in the crate doc, after SMA-858. In the mocks, `THINKING_DECLINE` is the `openai/chat` decline with its new reason. Remove it from `BEDROCK_DECLINES` and from the three `bedrock` tests in spec §5.3. Use it in `an_uncaptured_outcome_for_a_declined_pair_fails` in place of the copied string.
- [ ] **Step 7: Verify.** All of these pass:
  - `cargo test -p paigasus-helikon-provider-stream-conformance`
  - `cargo fmt --all -- --check`
  - `cargo clippy -p paigasus-helikon-provider-stream-conformance --all-targets --all-features -- -D warnings`
  - `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-provider-stream-conformance --no-deps`
  - `grep -rnE "anthropic thinking block|serves an$" tests/provider-stream-conformance` gives no result.
  - `git diff --stat -- crates` gives no result.
- [ ] **Step 8: Commit** the three files: `test(providers): SMA-1139 serve the bedrock thinking tool call from the capture`.

### Task 2: Mutation check

- [ ] **Step 1:** On the committed code, apply each mutation alone, run `bedrock::conforms`, and restore `crates/` after each one.
  - M1: `.keep_reasoning(false)` in `crates/paigasus-helikon-providers-bedrock/src/model.rs`.
  - M3: `into_event(None)` at both `BedrockData::ToolUse` sites in `src/stream.rs`.
  - M4: do not add `sig` to `state.signature` in `src/stream.rs`.
- [ ] **Step 2:** Each run fails in `bedrock / ThinkingToolCallCleanStop` with `no call-scoped ProviderData`. Record the results in the PR body. `git status --short` is empty at the end.
