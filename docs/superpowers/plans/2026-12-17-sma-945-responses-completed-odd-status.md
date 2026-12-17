# SMA-945 Responses completed odd status Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A `response.completed` event with a status other than `completed` gives `Finish(Length)` (or `ContentFilter` for status `incomplete` with reason `content_filter`), so the agent loop never runs its tool calls.

**Architecture:** A new pure helper `completed_finish` resolves the finish reason of `response.completed`, next to the SMA-880 helper `incomplete_finish`. `terminal_events` takes a resolved `FinishReason` and no longer reads `status` or `has_tool_calls`. Both terminal arms resolve the reason first, then call `terminal_events`.

**Tech Stack:** Rust, `async-openai` 0.43 (`Status`), `tracing`, the crate's `crate::test_tracing` capture.

**Spec:** `docs/superpowers/specs/2026-12-17-sma-945-responses-completed-odd-status-refuses-tool-calls-design.md`

## Global Constraints

- Only `crates/paigasus-helikon-providers-openai` changes (plus the spec and this plan). No core change, no new `FinishReason` variant, no hand version bump.
- Every `tracing` macro carries `target: "paigasus::openai::responses"`.
- `terminal_events` stays the only constructor of `ModelEvent::Usage` and always pushes `Finish` last (SMA-522).
- Order in the `ResponseCompleted` arm: sweep `response.output` → `warn_unresolved_pending()` → `completed_finish(..)` → `terminal_events(..)`.
- The WARN `status` field is the wire name as a `&'static str`: `"failed"`, `"cancelled"`, `"queued"`, `"in_progress"`, `"incomplete"`. The WARN message holds the text `response.completed`.
- Commit prefix `fix(providers-openai): SMA-945 ...`; end each commit with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Stage explicit paths only, never `git add -A`.

## Review Focus

1. Status `completed` after a call that only the `response.output` sweep emits must still give `ToolCalls` (order regression, SMA-562). Guard: existing `added_then_completed_without_deltas_emits_tool_call`; Task 2 Step 4 runs it.
2. A text-only `response.completed` with status `failed` must give `Length`, not `Other` (upgrade note). Guard: Task 1 test `completed_finish_text_only_odd_status_gives_length`.
3. Status `incomplete` with reason `content_filter` on `response.completed` must give `ContentFilter`. Guard: Task 1 test `completed_finish_incomplete_status_uses_incomplete_reason`.
4. A normal `completed` turn must log no WARN (noise on every turn). Guard: Task 1 test `completed_finish_completed_status_does_not_warn`.
5. The sweep table must really emit a `ToolCallDelta` in every row (item status `completed`), or it checks nothing. Guard: Task 2 test asserts the delta per row.

---

### Task 1: `completed_finish` helper

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (new fn after `incomplete_finish`, about line 1280; tests in `mod tests`)

**Interfaces:**
- Produces: `fn completed_finish(status: &Status, reason: Option<&str>, has_tool_calls: bool) -> FinishReason`
  - `Completed` → `ToolCalls` if `has_tool_calls`, else `Stop`; no WARN. `reason` is ignored.
  - `Incomplete` → `incomplete_finish(reason, status)`; plus the WARN.
  - `Failed`, `Cancelled`, `Queued`, `InProgress` → `Length`; plus the WARN.
  - Rustdoc cites SMA-945 and says the event did not end normally, so the mapping fails closed.
- Produces (tests): `fn completed_warns() -> Vec<String>` filter, the same as `incomplete_warns` but matching `response.completed`.

- [ ] **Step 1: Write the failing tests** (in `mod tests`)

```rust
const ODD: [(Status, &str); 5] = [
    (Status::Failed, "failed"),
    (Status::Cancelled, "cancelled"),
    (Status::Queued, "queued"),
    (Status::InProgress, "in_progress"),
    (Status::Incomplete, "incomplete"),
];
// (Status is not Copy; build the array in a fn `odd_statuses()` if a const does not compile.)

#[test]
fn completed_finish_completed_status_keeps_tool_calls_and_stop() {
    assert_eq!(completed_finish(&Status::Completed, None, true), FinishReason::ToolCalls);
    assert_eq!(completed_finish(&Status::Completed, None, false), FinishReason::Stop);
}

#[test]
fn completed_finish_odd_status_with_tool_calls_gives_length() {
    // every ODD status, has_tool_calls = true, reason None → Length
}

#[test]
fn completed_finish_text_only_odd_status_gives_length() {
    // every ODD status, has_tool_calls = false, reason None → Length
}

#[test]
fn completed_finish_incomplete_status_uses_incomplete_reason() {
    assert_eq!(completed_finish(&Status::Incomplete, Some("content_filter"), true), FinishReason::ContentFilter);
    assert_eq!(completed_finish(&Status::Incomplete, Some("max_output_tokens"), true), FinishReason::Length);
    assert_eq!(completed_finish(&Status::Incomplete, None, true), FinishReason::Length);
}

#[test]
fn completed_finish_odd_status_warns_with_the_wire_name() {
    // per ODD row: crate::test_tracing::start(); completed_finish(&s, None, true);
    // let w = completed_warns(); assert_eq!(w.len(), 1); assert!(w[0].contains(wire));
}

#[test]
fn completed_finish_completed_status_does_not_warn() {
    // for has in [true, false]: start(); completed_finish(&Status::Completed, None, has);
    // assert!(completed_warns().is_empty());
}
```

- [ ] **Step 2: Run them, expect a compile failure**

Run: `cargo test -p paigasus-helikon-providers-openai --lib completed_finish`
Expected: FAIL, "cannot find function `completed_finish`".

- [ ] **Step 3: Implement `completed_finish` and `completed_warns`**

The wire name comes from an exhaustive `match` on `Status` (no wildcard), so a new `Status` variant fails the build. Log with `tracing::warn!(target: "paigasus::openai::responses", status = wire, "response.completed with an unexpected status; ...")`. Add `#[allow(dead_code)]` only if clippy needs it before Task 2 wires the helper; Task 2 removes it.

- [ ] **Step 4: Run them, expect PASS**

Run: `cargo test -p paigasus-helikon-providers-openai --lib completed_finish`
Expected: 6 tests pass.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs
git commit -m "fix(providers-openai): SMA-945 add completed_finish for response.completed"
```

### Task 2: wire the arm, narrow `terminal_events`, docs and CHANGELOG

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (`ResponseCompleted` arm ~1157, `ResponseIncomplete` arm ~1175, `terminal_events` ~1310, docs at 358-367, 1129-1156, 1280-1309, tests at 1793-1900)
- Modify: `crates/paigasus-helikon-providers-openai/CHANGELOG.md` (`## [Unreleased]`)

**Interfaces:**
- Consumes: `completed_finish` from Task 1.
- Produces: `fn terminal_events(usage: Option<ResponseUsage>, reason: FinishReason) -> Vec<ModelEvent>`.
- Produces (tests): `fn completed_event_with(status: &str, output_json: &str) -> ResponseStreamEvent`; `completed_event(o)` becomes `completed_event_with("completed", o)`.

- [ ] **Step 1: Write the failing table tests** (in `mod tests`)

```rust
/// SMA-945: an emitted call, then response.completed with an odd status → [Usage, Finish(Length)].
#[test]
fn completed_with_odd_status_after_emitted_call_gives_length() {
    // for status in ["failed","cancelled","queued","in_progress","incomplete"]:
    //   new translator; consume(done_event("fc_1","call_1","get_weather",r#"{"city":"Berlin"}"#))
    //   must contain a ToolCallDelta; then consume(completed_event_with(status, "[]"))
    //   must match [Usage{..}, Finish{reason: Length}]. Collect failures into `bad`, assert empty
    //   (same style as incomplete_with_null_reason_gives_length_for_every_status).
}

/// SMA-945: a call only in response.output, odd status → [ToolCallDelta, Usage, Finish(Length)].
#[test]
fn completed_with_odd_status_sweeps_the_call_and_gives_length() {
    // output_json = one function_call item with "status":"completed" (NOT the response status);
    // events must contain a ToolCallDelta, and end with [Usage{..}, Finish{reason: Length}].
}
```

- [ ] **Step 2: Run them, expect FAIL**

Run: `cargo test -p paigasus-helikon-providers-openai --lib completed_with_odd_status`
Expected: FAIL on `failed`, `cancelled`, `queued`, `in_progress` rows with `Other(..)`.

- [ ] **Step 3: Implement**

- `terminal_events(usage, reason)`: drop `status`, `resolved`, `has_tool_calls` and the status `match`. Rewrite its rustdoc: the caller resolves the reason; keep the SMA-522 invariant paragraph.
- `ResponseCompleted` arm: after the sweep and `warn_unresolved_pending()`, compute `completed_finish(&e.response.status, e.response.incomplete_details.as_ref().map(|d| d.reason.as_str()), !self.emitted_items.is_empty())`, then `terminal_events(e.response.usage, finish)`.
- `ResponseIncomplete` arm: `terminal_events(e.response.usage, resolved)`.
- Remove `#[allow(dead_code)]` from Task 1 if added.
- Existing tests: `terminal_events_maps_cache_write_tokens_to_cache_creation` → `terminal_events(Some(u), FinishReason::Stop)`. Replace `terminal_events_completed_with_tool_calls_maps_to_tool_calls`, `terminal_events_completed_without_tool_calls_maps_to_stop`, `terminal_events_incomplete_reason_ignores_has_tool_calls` and `terminal_events_failed_status_ignores_has_tool_calls`: their cases are covered by Task 1 tests and Step 1 tests; delete them and keep their doc rationale (the `responses_tool_call.txt` evidence) on `completed_finish`'s rustdoc.
- Docs: module doc 358-367 (add: any other status → `Length`, or `incomplete_finish` for `incomplete`, plus a WARN; SMA-945); arm comment 1135-1137 → "iff the status is `completed` and at least one `ToolCallDelta` was emitted"; check 409, 443, 716-722 still read true.
- CHANGELOG `## [Unreleased]`: add one line above the SMA-880 line, and four `SMA-945:` bullets under `### Upgrade notes`, worded as in spec §8 (new `Finish(Length)` vs old `Other(status)`; `ToolCallsNotRun`, Temporal `AgentError::Other` with the same text when the arguments parse; `ToolChoice::None` / no tools now get `ToolCallsNotRun`; a `base_url` server that sends an odd status now fails each turn with a tool call; raw status on the WARN target).

- [ ] **Step 4: Run the crate tests and the order guard**

Run: `cargo test -p paigasus-helikon-providers-openai --all-features`
Expected: all pass, including `added_then_completed_without_deltas_emits_tool_call` and `completed_with_odd_status_*`.

- [ ] **Step 5: Run the CI gates that this change can trip**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-openai --all-features --no-deps
cargo test -p paigasus-helikon-workspace-lints                             # tracing target lint
```
Expected: no output from fmt, no clippy warnings, the doc builds, the lint tests pass.

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs crates/paigasus-helikon-providers-openai/CHANGELOG.md
git commit -m "fix(providers-openai): SMA-945 refuse the tool calls of a completed response with an odd status"
```
