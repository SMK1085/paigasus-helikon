# SMA-880 Incomplete Responses Turn Refuses Its Tool Calls — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A `response.incomplete` event in the OpenAI Responses backend never gives a `Finish` reason under which the agent loop runs tool calls.

**Architecture:** A pure helper `incomplete_finish` resolves the `FinishReason` of a `response.incomplete` event from its reason and status, per the spec §2.1 table, and logs a `SafeType` WARN for an unexpected value. `terminal_events` takes the resolved reason instead of the raw reason string and stays the sole `Usage` constructor. Only `paigasus-helikon-providers-openai` changes.

**Tech Stack:** Rust, `async-openai` 0.43 (`ResponseStreamEvent`, `Status`), `tracing`, the crate's `test_tracing` capture, `wiremock` stream tests.

**Spec:** `docs/superpowers/specs/2026-12-15-sma-880-responses-incomplete-refuses-tool-calls-design.md`

## Global Constraints

- Mapping (spec §2.1): `content_filter` → `ContentFilter`. Every other `Some(reason)`, and `None` with any `status`, → `Length`.
- WARN only for a `Some(reason)` other than `max_output_tokens`/`content_filter`, and for `None` with a status other than `incomplete`. Target `paigasus::openai::responses`. The raw reason goes through `SafeType::new` (`src/backend/event.rs`); never slice the raw string.
- `terminal_events` stays the only constructor of `ModelEvent::Usage`, and it emits `Usage` then `Finish` (SMA-522).
- The `ResponseCompleted` arm behaviour does not change (SMA-945 owns it).
- No change to core, to `FinishReason`, or to any other crate. No hand version bump.
- Commits: `fix(providers-openai)`, `test(providers-openai)`, `docs(providers-openai)`, `docs(plan)`. Each commit message ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Never `git add -A`; add explicit paths.
- Work synchronously in the foreground. Do not end a step until the command reaches a terminal status.
- Do not run any git command that moves HEAD or changes branches (`checkout`, `switch`, `reset`, `rebase`, `merge`).

## Review Focus

- A reason with upper-case letters, spaces or control characters (for example `"SMA880_SENTINEL Not Safe"`): WARN holds `invalid`, never the raw text. Pinned in Task 2.
- An empty reason string `""`: maps to `Length`, and the WARN holds `invalid` (fails the `{1,64}` rule) with no panic. Pinned in Task 1 (mapping) and Task 2 (log).
- A reason longer than 64 bytes that holds multi-byte UTF-8: no panic, WARN holds `invalid`. Pinned in Task 2.
- `response.incomplete` after a tool call that only `output_item.added` registered (never emitted): still `Length`, and no `ToolCallDelta` appears. Pinned in Task 1.
- A text-only incomplete turn with an unknown reason: `TokenDelta`s pass through unchanged, final `Finish(Length)`. Pinned in Task 3 (stream test asserts the text delta too).

---

### Task 1: Resolve the finish reason of `response.incomplete` with `incomplete_finish`

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (the `ResponseIncomplete` arm about lines 1170-1184, `terminal_events` about lines 1247-1320, the module doc about lines 368-371, the `item_to_call` field doc about lines 434-441)
- Test: the `#[cfg(test)] mod tests` in the same file

**Interfaces:**
- Produces: `fn incomplete_finish(reason: Option<&str>, status: Status) -> FinishReason` (private, in `responses.rs`; take `&Status` instead if `Status` is not `Copy`). Task 2 adds the WARN inside it.
- Produces: `terminal_events(usage: Option<ResponseUsage>, status: Status, resolved: Option<FinishReason>, has_tool_calls: bool) -> Vec<ModelEvent>`. When `resolved` is `Some(r)`, the `Finish` reason is `r`; when `None`, the existing status mapping applies unchanged.
- Produces (test helper): `fn incomplete_event_with(status: &str, details: &str) -> ResponseStreamEvent`, where `details` is raw JSON for `incomplete_details` (`"null"` or `r#"{"reason":"x"}"#`). Built like `incomplete_event()` with `event_from_json`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn incomplete_finish_maps_every_reason_per_spec() {
    for (reason, want) in [
        ("max_output_tokens", FinishReason::Length),
        ("content_filter", FinishReason::ContentFilter),
        ("max_messages", FinishReason::Length),
        ("steered", FinishReason::Length),
        ("some_future_reason", FinishReason::Length),
        ("", FinishReason::Length),
    ] {
        assert_eq!(incomplete_finish(Some(reason), Status::Incomplete), want, "reason {reason:?}");
    }
}

/// G1 for every status: a null reason after an EMITTED tool call gives
/// Length. On main, `completed` gives ToolCalls and `failed` gives
/// Other("failed").
#[test]
fn incomplete_with_null_reason_gives_length_for_every_status() {
    for status in ["completed", "failed", "in_progress", "cancelled", "queued", "incomplete"] {
        let mut t = ResponsesTranslator::new();
        let first = t.consume(done_event("fc_1", "call_1", "get_weather", r#"{"city":"Berlin"}"#)).unwrap();
        assert!(first.iter().any(|e| matches!(e, ModelEvent::ToolCallDelta { .. })), "status {status}: tool call not emitted");
        let evs = t.consume(incomplete_event_with(status, "null")).unwrap();
        assert!(
            matches!(evs.as_slice(), [ModelEvent::Usage { .. }, ModelEvent::Finish { reason: FinishReason::Length }]),
            "status {status}: got {evs:?}"
        );
    }
}

#[test]
fn incomplete_with_unknown_reason_after_tool_call_gives_length() {
    let mut t = ResponsesTranslator::new();
    t.consume(done_event("fc_1", "call_1", "get_weather", r#"{"city":"Berlin"}"#)).unwrap();
    let evs = t.consume(incomplete_event_with("incomplete", r#"{"reason":"some_future_reason"}"#)).unwrap();
    assert!(matches!(evs.last(), Some(ModelEvent::Finish { reason: FinishReason::Length })), "got {evs:?}");
}

/// Review Focus: a call registered only by output_item.added, never emitted.
#[test]
fn incomplete_with_unknown_reason_after_added_only_gives_length_and_no_delta() {
    let mut t = ResponsesTranslator::new();
    let first = t.consume(added_event("fc_1", "call_1", "get_weather")).unwrap();
    let evs = t.consume(incomplete_event_with("incomplete", r#"{"reason":"some_future_reason"}"#)).unwrap();
    assert!(!first.iter().chain(evs.iter()).any(|e| matches!(e, ModelEvent::ToolCallDelta { .. })));
    assert!(matches!(evs.last(), Some(ModelEvent::Finish { reason: FinishReason::Length })), "got {evs:?}");
}
```

Use the JSON status strings that `async_openai::types::responses::Status` deserializes from; check its `serde` attributes and fix a string if one does not parse.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --lib incomplete_`
Expected: a compile error (`incomplete_finish` not found). After a stub `incomplete_finish` that returns `Other`, the `completed`/`failed`/unknown-reason tests fail.

- [ ] **Step 3: Implement**

- Add `incomplete_finish` per the Global Constraints mapping. `status` does not change the result in this task; Task 2 uses it for the log.
- Change `terminal_events` to the `resolved: Option<FinishReason>` signature. Remove the `incomplete_reason` string match from it.
- The `ResponseIncomplete` arm: `terminal_events(usage, status, Some(incomplete_finish(reason, status)), false)`. It no longer reads `item_to_call` (`has_tool_calls` is unused when `resolved` is `Some`).
- The `ResponseCompleted` arm passes `None` for `resolved`. Its result must not change.
- Update the existing tests that call `terminal_events` with a `&str` reason. Move `terminal_events_incomplete_reason_ignores_has_tool_calls` onto the new signature (pass `Some(FinishReason::Length)`, `has_tool_calls: true`, expect `Length`), and fix its doc. `terminal_events_failed_status_ignores_has_tool_calls` keeps its assertion (that is the completed-arm path, SMA-945); fix only its doc if it names the incomplete arm.
- Update every doc listed in spec §6 "Docs that change": the module doc, the `item_to_call` field doc, the `terminal_events` doc, the test doc at about lines 1675-1677, and the assertion message at about lines 1873-1878. They must state the §2.1 mapping and must not say that the incomplete arm reads `item_to_call`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-providers-openai`
Expected: all pass, including the existing `incomplete_max_output_tokens_maps_to_finish_length`, `incomplete_content_filter_maps_to_finish_content_filter` and `incomplete_then_eof_warns_once`.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs
git commit -m "fix(providers-openai): SMA-880 give Length for every incomplete response except content_filter"
```

---

### Task 2: WARN with a `SafeType` reason for an unexpected incomplete value

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (`incomplete_finish`)
- Test: same file, tests module (use the existing `orphan_warns()` helper or a filter on the same target)

**Interfaces:**
- Consumes: `incomplete_finish` and `incomplete_event_with` from Task 1.
- Produces: no new names.

- [ ] **Step 1: Write the failing tests**

```rust
fn incomplete_warns() -> Vec<String> {
    crate::test_tracing::captured()
        .into_iter()
        .filter(|(t, f)| t == "paigasus::openai::responses" && f.contains("response.incomplete"))
        .map(|(_, f)| f)
        .collect()
}

#[test]
fn incomplete_unknown_reason_warns_with_the_reason() {
    crate::test_tracing::start();
    incomplete_finish(Some("some_future_reason"), Status::Incomplete);
    let w = incomplete_warns();
    assert_eq!(w.len(), 1, "got {w:?}");
    assert!(w[0].contains("some_future_reason"), "got {w:?}");
}

#[test]
fn incomplete_unsafe_reason_warns_invalid_not_the_text() {
    crate::test_tracing::start();
    let long_utf8 = "ü".repeat(40); // 80 bytes, multi-byte
    for raw in ["SMA880_SENTINEL Not Safe", "", long_utf8.as_str()] {
        crate::test_tracing::start();
        incomplete_finish(Some(raw), Status::Incomplete);
        let w = incomplete_warns();
        assert_eq!(w.len(), 1, "raw {raw:?}: got {w:?}");
        assert!(w[0].contains("invalid"), "raw {raw:?}: got {w:?}");
        assert!(!w[0].contains("SMA880_SENTINEL") && !w[0].contains('ü'), "raw {raw:?}: got {w:?}");
    }
}

#[test]
fn incomplete_null_reason_with_odd_status_warns_with_the_status() {
    crate::test_tracing::start();
    incomplete_finish(None, Status::Failed);
    let w = incomplete_warns();
    assert_eq!(w.len(), 1, "got {w:?}");
    assert!(w[0].to_lowercase().contains("failed"), "got {w:?}");
}

#[test]
fn incomplete_expected_values_do_not_warn() {
    for (reason, status) in [
        (Some("max_output_tokens"), Status::Incomplete),
        (Some("content_filter"), Status::Incomplete),
        (None, Status::Incomplete),
    ] {
        crate::test_tracing::start();
        incomplete_finish(reason, status);
        assert!(incomplete_warns().is_empty(), "{reason:?}: got {:?}", incomplete_warns());
    }
}
```

The WARN message must contain the text `response.incomplete` so `incomplete_warns()` finds it, for example `"response.incomplete with an unexpected reason; reporting Length"`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --lib incomplete_`
Expected: the three WARN tests fail with `got []`; `incomplete_expected_values_do_not_warn` passes.

- [ ] **Step 3: Implement**

In `incomplete_finish`, add `tracing::warn!(target: "paigasus::openai::responses", reason = %SafeType::new(raw), "...")` for an unexpected `Some(raw)`, and `tracing::warn!(target: "paigasus::openai::responses", status = ?status, "...")` for `None` with a status other than `Status::Incomplete`. `SafeType` needs `Display`; if it has none, log `reason = SafeType::new(raw).as_str()`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-providers-openai`
Expected: all pass. `incomplete_then_eof_warns_once` still counts one orphan warn (its reason is `max_output_tokens`, so no new WARN).

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs
git commit -m "fix(providers-openai): SMA-880 log an unexpected incomplete reason through SafeType"
```

---

### Task 3: Stream fixture, stream test and CHANGELOG

**Files:**
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_incomplete_unknown_reason.txt`
- Modify: `crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs` (const list near line 16, `no_responses_fixture_carries_a_done_sentinel` near line 51, a new test near the `incomplete_*` tests near line 192)
- Modify: `crates/paigasus-helikon-providers-openai/CHANGELOG.md` (`## [Unreleased]`)

**Interfaces:**
- Consumes: the Task 1 behaviour only.

- [ ] **Step 1: Write the fixture**

Header lines start with `: ` (SSE comment), as in `responses_incomplete_length.txt`. The header says: `Provenance: HAND-AUTHORED under SMA-880, not captured from the wire.` It names `responses_tool_call.txt` (CAPTURED, 2026-08-20) as the source of the `function_call` events and `responses_incomplete_length.txt` as the source of the `response.incomplete` shape, and says the reason value `some_future_reason` is invented to stand for a reason this SDK does not know. Body, in this order, no `event:` lines, no `data: [DONE]`:
1. `response.output_text.delta` with delta `"checking"` (item `msg_01`);
2. `response.output_item.added` for a `function_call` item `fc_01`, `call_id` `call_01`, name `get_weather`, status `in_progress`, arguments `""`;
3. `response.function_call_arguments.delta` for `fc_01` with `{"city":"Berlin"}`;
4. `response.output_item.done` for the same item with status `completed` and the full arguments;
5. `response.incomplete` with `"status":"incomplete"`, `"incomplete_details":{"reason":"some_future_reason"}` and the usage block from `responses_incomplete_length.txt`.

Copy the field shapes for events 2-4 from `responses_tool_call.txt`, minus the `obfuscation` field.

- [ ] **Step 2: Write the stream test and add the fixture to the guard list**

```rust
const UNKNOWN_REASON: &str = include_str!("fixtures/responses_incomplete_unknown_reason.txt");

#[tokio::test]
async fn incomplete_unknown_reason_with_tool_call_maps_to_finish_length() {
    let events: Vec<_> = run(UNKNOWN_REASON).await.into_iter().map(|r| r.unwrap()).collect();
    assert!(events.iter().any(|e| matches!(e, ModelEvent::TokenDelta { text } if text == "checking")), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, ModelEvent::ToolCallDelta { name: Some(n), .. } if n == "get_weather")), "{events:?}");
    assert!(matches!(events.last(), Some(ModelEvent::Finish { reason: FinishReason::Length })), "{events:?}");
}
```

Adjust the `ToolCallDelta` pattern to the real field types of `ModelEvent::ToolCallDelta` in core. Add `("responses_incomplete_unknown_reason.txt", UNKNOWN_REASON)` to the list in `no_responses_fixture_carries_a_done_sentinel`.

- [ ] **Step 3: Run the stream tests**

Run: `cargo test -p paigasus-helikon-providers-openai --test responses_streaming`
Expected: all pass. (The behaviour came in Task 1, so this test passes at once. To prove it pins the bug, temporarily change `incomplete_finish`'s fallback to `Other`, see the test fail, and revert. Do not commit that change.)

- [ ] **Step 4: Write the CHANGELOG entry**

Under `## [Unreleased]` add `### Fixed` with one line, and `### Upgrade notes` with the three points of spec §8: the new mapping (and the old `Other(..)`, or `ToolCalls`/`Stop` for a null reason with status `completed`); that such a turn with a tool call now fails with `AgentError::ToolCallsNotRun` (`AgentError::Other` with the same text on the Temporal runtime); and that the raw reason is on WARN target `paigasus::openai::responses`. Follow the format of earlier `### Upgrade notes` entries in this CHANGELOG or in the Bedrock CHANGELOG.

- [ ] **Step 5: Run the full gates for the crate and the workspace lint gates**

Run each, in the worktree root:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-openai --all-features
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-openai --all-features --no-deps
```
Expected: each exits 0.

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/tests/fixtures/responses_incomplete_unknown_reason.txt \
        crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs \
        crates/paigasus-helikon-providers-openai/CHANGELOG.md
git commit -m "test(providers-openai): SMA-880 pin an unknown incomplete reason with a tool call in a stream"
```
