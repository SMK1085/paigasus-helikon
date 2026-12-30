# SMA-548 Anthropic Stop-Reason Tests Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add three unit tests that pin the unknown stop reason and plain `stop_sequence` of the Anthropic stream translator.

**Architecture:** The tests go into the existing `mod tests` of `stream.rs`. They drive `MessageTranslator` through `consume` and `finish()` with the existing helpers. Production code does not change, so a mutation check replaces the usual failing-test step.

**Tech Stack:** Rust, `cargo test`, the `paigasus-helikon-providers-anthropic` crate.

**Spec:** `docs/superpowers/specs/2026-12-30-sma-548-anthropic-stop-reason-fallback-design.md`

## Global Constraints

- No change to production code. The committed diff of `stream.rs` is inside `mod tests` only.
- No new fixture, no integration test, no new test helper.
- The unknown stop reason is `"Reason_From_A_Later_API_Version"`. It has mixed case and is not a value that the Messages API documents.
- Each new test has a `/// HAND-AUTHORED:` doc comment.
- Compare the `Other` string with `assert_eq!`, not with `matches!` and a wildcard.
- Mutations are never committed. Revert each one with `git checkout -- <file>` only after the tests are committed.
- Commit format: `test(providers): SMA-548 <message>`, with the `Co-Authored-By` trailer.
- Do not run a git command that moves `HEAD` to a different branch.

## Review Focus

- A fallback that changes the string (lowercase, trim, empty): mutations M2 and M3 in Task 1 cover it.
- A later copy of the SMA-878 rule that includes `stop_sequence`: test 3 and mutation M4 cover it.
- A `finish()` path that gets its own handling of the reason: test 2 covers it.
- No other input class applies. The change adds tests only.

---

### Task 1: Add the three tests and run the mutation check

**Files:**

- Modify: `crates/paigasus-helikon-providers-anthropic/src/stream.rs` (`mod tests` only)

**Interfaces:**

- Consumes (all exist in `mod tests`): `message_start(u32, Option<u32>, Option<u32>)`, `message_delta(&str)`, `run(&mut MessageTranslator, Vec<AnthropicEvent>) -> Vec<ModelEvent>`, `single(Vec<Result<ModelEvent, ModelError>>)`, `start(u32, ContentBlockHead)`, `stop(u32)`, `tool_head(&str, &str)`, `call_deltas(&[ModelEvent])`.
- Produces: nothing for other tasks.

- [ ] **Step 1: Add tests 1 and 2 after `finish_surfaces_both_tools_error`**

```rust
    /// HAND-AUTHORED: the stop reason is invented. No Messages API version
    /// documents it. It has mixed case to show that the string is not changed.
    const UNKNOWN_STOP_REASON: &str = "Reason_From_A_Later_API_Version";

    /// HAND-AUTHORED: an invented stop reason on the `message_stop` path.
    #[test]
    fn unknown_stop_reason_maps_to_other_verbatim() {
        let mut t = MessageTranslator::new(false);
        let events = run(
            &mut t,
            vec![
                message_start(5, None, None),
                message_delta(UNKNOWN_STOP_REASON),
                AnthropicEvent::MessageStop,
            ],
        );
        match events.last() {
            Some(ModelEvent::Finish { reason }) => assert_eq!(
                *reason,
                FinishReason::Other(UNKNOWN_STOP_REASON.to_owned())
            ),
            other => panic!("expected Finish::Other, got {other:?}"),
        }
    }

    /// HAND-AUTHORED: an invented stop reason with no `message_stop`, so the
    /// clean-EOF flush sends the terminal event.
    #[test]
    fn finish_flushes_unknown_stop_reason_as_other() {
        let mut t = MessageTranslator::new(false);
        let _ = t.consume(message_start(5, None, None)).unwrap();
        let _ = t.consume(message_delta(UNKNOWN_STOP_REASON)).unwrap();
        match single(t.finish()) {
            Ok(ModelEvent::Finish { reason }) => assert_eq!(
                reason,
                FinishReason::Other(UNKNOWN_STOP_REASON.to_owned())
            ),
            other => panic!("expected Ok(Finish::Other), got {other:?}"),
        }
    }
```

If a helper is defined in a nested scope and is not visible at that position, move the tests next to `block_stop_with_max_tokens_gives_named_call_then_length`. Do not add a helper.

- [ ] **Step 2: Add test 3 after `block_stop_with_max_tokens_gives_named_call_then_length`**

```rust
    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/anthropic/zero_arg_tool_call.raw
    /// (SMA-860) with the one empty input delta removed and the stop reason
    /// changed to `stop_sequence`. Outside synthesis, `stop_sequence` stays
    /// `Stop` after a real tool block.
    #[test]
    fn stop_sequence_after_tool_block_stays_stop() {
        let mut t = MessageTranslator::new(false);
        let events = run(
            &mut t,
            vec![
                message_start(5, None, None),
                start(0, tool_head("tu_1", "get_current_time")),
                stop(0),
                message_delta("stop_sequence"),
                AnthropicEvent::MessageStop,
            ],
        );
        assert_eq!(call_deltas(&events).len(), 1);
        assert!(call_deltas(&events)[0].1.is_some());
        assert!(matches!(
            events.last(),
            Some(ModelEvent::Finish {
                reason: FinishReason::Stop
            })
        ));
    }
```

- [ ] **Step 3: Run the tests and the fast gates**

Run:

```bash
cargo fmt --all
cargo test -p paigasus-helikon-providers-anthropic --lib stream::tests
cargo clippy -p paigasus-helikon-providers-anthropic --all-features --all-targets -- -D warnings
```

Expected: the three new tests pass, no test fails, clippy gives no warning.

- [ ] **Step 4: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/stream.rs
git commit -m "test(providers): SMA-548 pin the unknown stop reason and plain stop_sequence"
```

- [ ] **Step 5: Run the mutation check**

Apply each mutation alone to `finish_or_error`, run
`cargo test -p paigasus-helikon-providers-anthropic --lib stream::tests`, record
the names of the failed tests, then run
`git checkout -- crates/paigasus-helikon-providers-anthropic/src/stream.rs`.

| Mutation | Change | Must fail | Must stay green |
| --- | --- | --- | --- |
| M1 | fallback arm gives `FinishReason::Stop` | tests 1 and 2 | - |
| M2 | fallback arm gives `FinishReason::Other(String::new())` | tests 1 and 2 | - |
| M3 | fallback arm gives `FinishReason::Other(other.to_lowercase())` | tests 1 and 2 | - |
| M4 | move `"stop_sequence"` from the `end_turn` arm to the `tool_use` arm pattern | test 3 | `empty_synthesized_delta_with_stop_sequence_gives_no_braces` |

Expected: each row gives exactly the listed result. Report the full list of
failed tests for each mutation. If a row gives a different result, stop and
report it. Do not change a test to make the row fit.

- [ ] **Step 6: Confirm a clean tree**

Run: `git status --short && git diff HEAD --stat`
Expected: no output.
