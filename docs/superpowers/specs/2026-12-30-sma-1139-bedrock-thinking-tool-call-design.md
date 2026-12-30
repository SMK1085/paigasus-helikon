# SMA-1139: serve `ThinkingToolCallCleanStop` for `bedrock`

- **Linear:** SMA-1139 (follow-up of SMA-858)
- **Date:** 2026-12-30
- **Branch:** `feature/sma-1139-serve-thinkingtoolcallcleanstop-for-the`
- **Base:** the branch of PR #566. The capture and its test exist only there.

## 1. Intent

The Bedrock translator keeps the signature of a Claude reasoning block and the
position of each tool call as `ProviderData`. If the translator stops sending the
call-scoped event, the conformance suite stays green today. This work closes that
gap with the capture that PR #566 adds.

## 2. Goals, non-goals, anti-goals

**Goals**

- G1. `bedrock` serves `ThinkingToolCallCleanStop` from
  `fixtures/bedrock/reasoning_text_tool_call.raw`, byte for byte.
- G2. The `DECLINED` row of `bedrock` for this scenario is removed.
- G3. The scenario doc and each remaining `DECLINED` reason are true.
- G4. A mutation check shows that the test fails when the translator does not send
  the call-scoped `ProviderData`.

**Non-goals**

- No change to a production crate. A change there makes release-plz release it.
- No new capture, no new scenario and no new floor in the harness.
- No service of this scenario for `gemini`, `litellm`, `openai/chat` or
  `openai/responses`.
- No check of the signature value or of the replay. The stream and replay tests of
  the provider crate cover both.

**Anti-goal:** a changed translator or a changed capture to make the test pass.

## 3. What was measured

A temporary change served the capture for this scenario. It is removed again.

| Translator | Result of `bedrock::conforms` |
| --- | --- |
| Not changed | Passes. |
| M1: `keep_reasoning(false)` in `model.rs` | Fails: `no call-scoped ProviderData`. |
| M2: no position record at the block stop | Passes. The end-of-turn path in `stream.rs` sends the record before `Finish`. |
| M3: both position records have no `call_id` | Fails: `no call-scoped ProviderData`. |

M2 is not a gap for this issue. The event still goes out, only later. The core
contract does not set its position.

SMA-567 rejected this scenario for `bedrock`, `litellm` and `openai/responses`,
because their streams never sent a call-scoped `ProviderData`. That is no longer
true for `bedrock`.

## 4. Approaches

- **A. Widen the scenario, and serve it from the capture (recommended).** The
  harness needs no change, because the floor already asks only for a call-scoped
  `ProviderData`. The other four `DECLINED` reasons need new text, because "the
  scenario serves an anthropic thinking block" becomes false.
- **B. Keep the scenario specific to the Anthropic Messages wire.** Only the
  `bedrock` reason changes. It is the smallest change, but the gap in §1 stays.
- **C. Add an optional `ProviderData` floor to `ReasoningCleanStop`.** This needs a
  new method on `StreamUnderTest` that all six subjects must implement. It gives the
  same check as A for more code.

## 5. Design

### 5.1 Scenario doc (`src/lib.rs`)

The new meaning of `ThinkingToolCallCleanStop`: a signed reasoning block, then
optional text, then one complete tool call, then a tool-use stop reason. The
translator must send a `ProviderData` that is scoped to the call. The floor and
`expects_stop_reason` do not change.

### 5.2 The `bedrock` subject (`tests/conformance.rs`)

- `script`: one arm serves `ThinkingToolCallCleanStop | ReasoningCleanStop`, so the
  two scripts cannot become different.
- `request`: both scenarios use the message and the tool of the capture.
- `fixture_finish_reason`: `Some(FinishReason::ToolCalls)`.
- `stream`: remove the `Declined` arm.
- `fixture_calls` and `fixture_channel_order`: no change. `ReasoningCleanStop`
  compares the calls and the order for the same bytes.
- `reasoning_script_is_the_capture`: also assert that the reasoning block has one
  signature delta that is not blank. Without it, "signed" has no evidence.
- Correct the comments that name the scenarios of the capture: the module doc, the
  docs of `script`, `REASONING_RAW` and `reasoning_script_is_the_capture`.

### 5.3 `DECLINED` (`src/declines.rs`)

Remove the `bedrock` row. Replace the comment and the four remaining reasons:

| Subject | New reason | Evidence |
| --- | --- | --- |
| `gemini` | ``the wire signs the `functionCall` part, not a reasoning block`` | `thoughtSignature` is a sibling of `functionCall` in the captures. |
| `litellm`, `openai/chat`, `openai/responses` | ``the translator sends no call-scoped `ProviderData` `` (without the last space) | LiteLLM and Chat send no `ProviderData`. Responses sends one per response, with `call_id: None`. |

`gemini` does send a call-scoped `ProviderData` for each tool call. Its
`ToolCallCleanStop` run already gives assertion 8 an event to check.

The reasons are copied by hand in `tests/conformance.rs` and in the harness tests of
`src/lib.rs` (`THINKING_DECLINE`, `BEDROCK_DECLINES`,
`an_uncaptured_outcome_for_a_declined_pair_fails`). Change them in the same commit.

### 5.4 Docs

- `src/lib.rs` crate doc: cite this design.
- No mdBook edit and no README edit. The change is internal to a crate that is never
  published.

## 6. Tests

1. `cargo test -p paigasus-helikon-provider-stream-conformance` passes.
2. Repeat M1 and M3 on the final code. Each must fail in
   `bedrock / ThinkingToolCallCleanStop`. Remove each mutation. Write the results in
   the PR body.
3. `cargo fmt`, clippy and the docs gate pass.

## 7. Delivery

PR #566 is open. All its checks are green, and it needs an approval. This branch
starts at its head. After #566 merges as a squash, rebase only the commits of this
issue onto `main` (`git rebase --onto origin/main 1a0506fd`). Do not merge `main` into
the branch. Open the PR against `main` after that, so that its diff has only this
work. Commit type: `test(providers)`.
