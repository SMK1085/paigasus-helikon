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
| M4: the signature delta is dropped | Fails: `no call-scoped ProviderData`. |

M2 is not a gap for this issue. The event still goes out, only later. The core
contract does not set its position.

M4 fails because a position record waits until a valid reasoning block goes out, and
a reasoning block is valid only with a signature. So the scenario also detects a
lost signature.

This design reverses decision D4 of SMA-567 for `bedrock`. D4 had two grounds. The
stream never sent a call-scoped `ProviderData`, and the script had no text block.
The first is no longer true. The words "optional text" in §5.1 answer the second.

## 4. Approaches

- **A. Widen the scenario, and serve it from the capture (recommended).** The
  harness needs no change, because the floor already asks only for a call-scoped
  `ProviderData`. The other four `DECLINED` reasons need new text, because "the
  scenario serves an anthropic thinking block" becomes false.
- **B. Keep the scenario specific to the Anthropic Messages wire.** Only the
  `bedrock` reason changes. It is the smallest change, but the gap in §1 stays.
- **C. Add an optional `ProviderData` floor to `ReasoningCleanStop`.** This needs a
  new method on `StreamUnderTest`. It repeats a floor that exists, and
  `ReasoningCleanStop` is then not provider-neutral.

## 5. Design

### 5.1 Scenario doc (`src/lib.rs`)

The new text:

```text
/// A signed reasoning block, then optional text, then one complete tool call,
/// then a tool-use stop reason. The translator must send a `ProviderData` that
/// is scoped to the call. The floor checks that event. It does not check that
/// the script has a signed block: each subject shows that for its own script.
```

The floor and `expects_stop_reason` do not change.

### 5.2 The `bedrock` subject (`tests/conformance.rs`)

- `script`: one arm serves `ThinkingToolCallCleanStop | ReasoningCleanStop`, so the
  two scripts cannot become different.
- `request`: both scenarios use the message and the tool of the capture.
- `fixture_finish_reason`: `Some(FinishReason::ToolCalls)`.
- `stream`: remove the `Declined` arm.
- `fixture_calls` and `fixture_channel_order`: no change. `ReasoningCleanStop`
  compares the calls and the order for the same bytes.
- `reasoning_script_is_the_capture`: also assert that the reasoning block has one
  signature delta that is not blank. M4 shows that the scenario needs the
  signature. The assertion gives a direct diagnosis.
- The same test checks the scripts of both scenarios, so a later split of the shared
  arm cannot pass without a check.
- Correct the comments that name the scenarios of the capture: the module doc, the
  docs of `script`, `REASONING_RAW` and `reasoning_script_is_the_capture`.

### 5.3 `DECLINED` (`src/declines.rs`)

Remove the `bedrock` row. The new comment above the four remaining rows:

```text
// The scenario needs a signed reasoning block and a `ProviderData` that is
// scoped to the tool call. Gemini signs the `functionCall` part, and its
// request enables no thought parts. Chat Completions has no reasoning text. The
// `litellm` translator sends no `ProviderData`. The Responses translator sends
// one for the whole response.
```

The new reasons, as Rust literals:

```rust
// gemini (the text of its `ReasoningCleanStop` row)
"the request never enables thought parts, so none arrive on the wire"
// openai/chat (the text of its `ReasoningCleanStop` row)
"the Chat Completions wire carries no reasoning text"
// litellm
"the translator sends no call-scoped `ProviderData`"
// openai/responses
"the translator sends no call-scoped `ProviderData`"
```

The reasons of `gemini` and `openai/chat` are facts about the wire. The reason of
`litellm` and `openai/responses` is a fact about the translator. Today
`Outcome::Declined` permits only "the wire shape cannot physically occur". So widen
that doc, the panic text for an unexpected decline, and the doc of `DECLINED`: a
decline is for a wire shape that cannot occur, or for a scenario whose required
event the translator does not send by design. This is a change to decision D1 of
SMA-567. `UNCAPTURED` is not correct for the two rows, because a capture alone does
not let these subjects serve the scenario.

**Sites to change in the same commit.** No test fails for most of them.

- `src/lib.rs`: `THINKING_DECLINE` and its doc, `BEDROCK_DECLINES`, and
  `an_uncaptured_outcome_for_a_declined_pair_fails`. Remove `THINKING_DECLINE` from
  each harness test that uses it for a `bedrock` mock, for example
  `a_pinned_decline_that_stopped_happening_fails`,
  `a_drifted_decline_reason_fails` and
  `a_declined_outcome_for_an_uncaptured_pair_fails`. These tests check only a part
  of the panic text, so an extra "unexpected decline" line does not fail them.
- `tests/conformance.rs`: the `Declined` arm and the `script` comment of `gemini`,
  `litellm`, `openai/chat` and `openai/responses`, and the module doc of
  `openai_responses`.

### 5.4 Docs

- `src/lib.rs` crate doc: cite this design.
- No mdBook edit and no README edit. The change is internal to a crate that is never
  published.

## 6. Tests

1. `cargo test -p paigasus-helikon-provider-stream-conformance` passes.
2. Repeat M1, M3 and M4 on the final code. Each must fail in
   `bedrock / ThinkingToolCallCleanStop`. Remove each mutation. Write the results in
   the PR body.
3. A search for `anthropic thinking block` and for `serves an$` in
   `tests/provider-stream-conformance` gives no result.
4. `cargo fmt`, clippy and the docs gate pass.

## 7. Delivery

PR #566 is open. All its checks are green, and it needs an approval. This branch
starts at its head. After #566 merges as a squash, rebase only the commits of this
issue onto `main`: `git rebase --onto origin/main <last #566 commit in this branch>`
(`339a8ccb` today). Do not merge `main` into
the branch. Open the PR against `main` after that, so that its diff has only this
work. Commit type: `test(providers)`.
