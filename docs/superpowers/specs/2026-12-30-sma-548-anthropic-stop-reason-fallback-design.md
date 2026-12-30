# SMA-548: pin the unknown stop reason and plain `stop_sequence` of the Anthropic translator

- **Linear:** SMA-548
- **Date:** 2026-12-30
- **Branch:** `feature/sma-548-anthropic-finish_or_error-three-stop-reason`
- **Base:** `main` at `f36404708`

## 1. Intent

`MessageTranslator::finish_or_error` in
`crates/paigasus-helikon-providers-anthropic/src/stream.rs` maps a wire
`stop_reason` to the terminal event. The last arm maps each unknown reason to
`Finish { reason: FinishReason::Other(reason) }`. This arm runs when Anthropic
adds a stop reason. It also handles the documented value `pause_turn` today (see
section 7). No test in the crate makes an assertion on it. This work adds that
assertion. It also adds one `stop_sequence` assertion outside synthesis mode.

## 2. The ticket is partly out of date

SMA-548 lists three rows with no assertion. Later work closed two of them. The
state on `main` at `f36404708` is:

| `stop_reason` | Result | Assertion on `main` |
| --- | --- | --- |
| `stop_sequence` | `Finish{Stop}` | `empty_synthesized_delta_with_stop_sequence_gives_no_braces` |
| `max_tokens` | `Finish{Length}` | `block_stop_with_max_tokens_gives_named_call_then_length`, `empty_synthesized_delta_with_max_tokens_gives_no_braces`, `net_does_not_fire_for_other_stop_reasons` |
| `model_context_window_exceeded` | `Finish{Length}` | `model_context_window_exceeded_maps_to_length` |
| *all other values* | `Finish{Other(reason)}` | **none** |

All of these assertions use the inline `message_stop` path. The ticket text is
"no assertion anywhere in the crate, on either emission path", so one assertion
on one path closes a row. With that rule, one row stays open: the fallback.

The `stop_sequence` assertion is real but narrow. Its one test uses
`MessageTranslator::new(true)`, which is synthesis mode. No test asserts
`stop_sequence` outside synthesis mode or after a real tool block. The comment
in `finish_or_error` says that a later change can copy the SMA-878 rule into
this arm, and that `stop_sequence` must stay `Stop` then. In Bedrock that rule
applies only outside synthesis and after a real tool block. If a later copy
includes `stop_sequence` by mistake, no Anthropic test fails today.

`FinishReason::Other` occurs one time in the crate, in the production arm
(`stream.rs:626`). No test names it.

## 3. Goals, non-goals, anti-goals

**Goals**

- G1. A test asserts that an unknown stop reason gives
  `Finish { reason: FinishReason::Other(s) }` on the inline `message_stop` path.
  `s` is the wire string, byte for byte.
- G2. A test asserts the same result on the `finish()` clean-EOF path.
- G3. A test asserts that `stop_sequence` after a closed real tool block gives
  `Finish { reason: FinishReason::Stop }` outside synthesis mode.
- G4. A mutation check shows that each new test fails when its arm changes. The
  PR body records the result. The mutations are not committed.

**Non-goals**

- No change to production code.
- No new fixture and no integration test. The ticket excludes them.
- No new test for `max_tokens`. Section 2 shows that it has assertions in the
  two modes.
- No `finish()`-path tests for `stop_sequence` or `max_tokens`. `finish()` has
  no branch on the reason.
- No change to the `pause_turn` decision. See section 7.

**Anti-goals**

- A test that calls `finish_or_error` directly. That test does not show that an
  emission path sends the event.
- A test that uses a real stop reason as the "unknown" value. If a later change
  gives that reason its own arm, the test fails for the wrong cause.

## 4. Approaches

- **A (selected). Two tests for the fallback, one for each emission path, and
  one `stop_sequence` test outside synthesis mode.** Each test drives the
  translator through `consume` or `finish()`, as the adjacent tests do. The
  fallback is the only row with no assertion on either path, so this work pins
  it on the two paths. The second fallback test is cheap. It keeps the
  assertion if a later change gives `finish()` its own handling of the reason.
- **B. A plus `finish()`-path tests for `stop_sequence` and `max_tokens`.** These
  rows have an assertion on the inline path already, and `finish()` has no
  branch on the reason. The `finish()` path has tests for `end_turn`,
  `tool_use`, `refusal` and the two-tools error. Not selected.
- **C. One table test of all rows through `finish_or_error`.** It repeats the
  assertions of section 2 and skips the emission paths. Not selected.

## 5. Design

Add three `#[test]` functions to `mod tests` in `stream.rs`. Each one has a
`/// HAND-AUTHORED:` doc comment, as the adjacent hand-built tests have. For the
fallback tests the comment says that the stop reason is invented.

Use one string for the unknown reason, for example
`"Reason_From_A_Later_API_Version"`. It must not be a value that the Messages
API documents. It has mixed case, so a fallback that changes the case of the
string fails the tests.

**Test 1, inline path** (`unknown_stop_reason_maps_to_other_verbatim`):

1. Make `MessageTranslator::new(false)`.
2. Consume `message_start`, then a `MessageDelta` with the unknown reason, then
   `AnthropicEvent::MessageStop`.
3. Assert that the last event is `Finish { reason }` and that
   `reason == FinishReason::Other(<the string>)`. Use `assert_eq!`, not
   `matches!` with a wildcard, so the string is compared.

**Test 2, clean-EOF path** (`finish_flushes_unknown_stop_reason_as_other`):

1. Make `MessageTranslator::new(false)`.
2. Consume `message_start`, then a `MessageDelta` with the unknown reason. Send
   no `MessageStop`.
3. Assert that `single(t.finish())` is `Ok(Finish { reason })` with
   `reason == FinishReason::Other(<the string>)`.

**Test 3, `stop_sequence` outside synthesis**
(`stop_sequence_after_tool_block_stays_stop`):

1. Make `MessageTranslator::new(false)`.
2. Run `message_start`, `start(0, tool_head(..))`, `stop(0)`,
   `message_delta("stop_sequence")` and `AnthropicEvent::MessageStop`. This is
   the shape of `block_stop_with_max_tokens_gives_named_call_then_length` with
   a different stop reason.
3. Assert that there is one named call delta and that the last event is
   `Finish { reason: FinishReason::Stop }`.

The tests use the existing helpers `message_start`, `single`, `message_delta`,
`run`, `start`, `stop`, `tool_head` and `call_deltas`. They add no helper.

## 6. Verification

- `cargo test -p paigasus-helikon-providers-anthropic --lib stream::tests`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-features --all-targets -- -D warnings`
- Mutation check, run by hand and then reverted:
  - M1: change the fallback arm to give `FinishReason::Stop`. Tests 1 and 2
    must fail.
  - M2: change the fallback arm to give `FinishReason::Other(String::new())`.
    Tests 1 and 2 must fail. This shows that the string is compared.
  - M3: change the fallback arm to give
    `FinishReason::Other(other.to_lowercase())`. Tests 1 and 2 must fail.
  - M4: move `"stop_sequence"` from the `end_turn` arm to the `tool_use` arm.
    Test 3 must fail with `ToolCalls`. The existing synthesis-mode test must
    stay green, which shows the gap that test 3 closes.

## 7. Notes

- **Release effect.** The tests are in `src/stream.rs`, a packaged file.
  release-plz assigns a bump by file path. It is possible that the next release
  PR gives `paigasus-helikon-providers-anthropic` a patch bump and bumps the
  facade with it. This is the same effect as other `test(providers)` commits and
  needs no manual version change.
- **`pause_turn`.** The Messages API documents `pause_turn` for long server-tool
  turns. It takes the fallback and becomes `Other("pause_turn")`. This is a
  recorded decision: see the stop-reason table in
  `docs/superpowers/specs/2026-11-26-sma-864-no-tool-calls-after-length-design.md`.
  This work does not change that decision and adds no test with that value.
- **Docs.** No public API changes. The mdBook and the crate README need no edit.

## 8. Left to the builder

- The exact test names and the exact unknown string.
- The use of `run` or direct `consume` calls in test 1.
- The position of the tests in `mod tests`, next to related tests.
