# SMA-896 Unknown Responses event type Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The OpenAI Responses stream drops an event that does not parse
when its `type` is a string that the translator does not use, instead of
failing the turn.

**Architecture:** All rules live in `ResponsesTranslator`
(`backend/responses.rs`): a const list of the 11 used types gates
`consume_inner`; a pure `decide` function classifies each `ParseFailure`;
`on_parse_failure` and `end_of_stream` act on it; one `mark_terminal()`
sets the terminal flag and writes the one WARN line. The `invoke` loop only
calls these methods.

**Tech Stack:** Rust, tokio, tracing, wiremock, async-openai 0.43 types.

**Spec:** `docs/superpowers/specs/2026-12-05-sma-896-responses-unknown-event-type-design.md`

## Global Constraints

- Crate: `crates/paigasus-helikon-providers-openai` only. No `Cargo.toml` change.
- No payload, no serde error text, no field value in any log line or error
  text. The only value from the event is its type, as `SafeType`.
- Log target: `paigasus::openai::responses`.
- The SMA-892 terminal guard stays: after the terminal event, nothing gives
  an item.
- The `cancel.is_cancelled()` check before each batched `yield Ok(ev)` stays.
- The `None` arm keeps `translator.warn_unresolved_pending()`.
- The end-of-stream error is `ModelError::Other`, not `Transport`.
- WARN cap: at most 8 types in each of the `unknown` and `malformed` fields.
- Hand-made fixtures carry a provenance header (`CONTRIBUTING.md`,
  "Wire-format fixtures") and no `data: [DONE]` line.
- Commit format: `<type>(providers-openai): SMA-896 <lowercase subject>`,
  signed, with the line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Work in the foreground. Never run a git command that moves HEAD or a
  branch. Use the Edit tool, not `sed -i`. Stage explicit paths only.

## Review Focus

- A used event that does not parse before the terminal event must still end
  the turn with `Err` (the AC2 safety rule). Pinned in Task 2 by the table
  test over all 11 types and in Task 4 by the control fixture.
- A stream whose body ends right after a dropped event, with no terminal
  event, must give `Err(Other)`. Pinned in Tasks 2 and 4.
- A body error (`Some(Err)`) after a drop must still give one WARN line.
  Pinned in Task 2.
- A new arm in `consume_inner` with no list entry must not silently drop a
  malformed event. Pinned in Task 1 by the list gate.
- An event type string from the server (long, odd characters) must never
  reach a log line raw. `SafeType` already does this; Task 2 tests the
  `invalid` case.

---

### Task 1: The used-type list gates `consume_inner`

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs`

**Interfaces:**
- Produces: `const USED_TYPES: [&str; 11]` (module-private) in
  `backend/responses.rs`, with exactly these strings:
  `response.output_text.delta`, `response.refusal.delta`,
  `response.reasoning_summary_text.delta`, `response.reasoning_text.delta`,
  `response.output_item.added`, `response.output_item.done`,
  `response.function_call_arguments.delta`, `response.completed`,
  `response.incomplete`, `response.failed`, `error`.

- [ ] **Step 1: Write the tests** (in `mod tests` of `responses.rs`)

  - `used_types_cover_every_arm`: build one event for each of the 11
    `consume_inner` arms (use the existing helpers `text_delta_event`,
    `delta_event`, `added_event`, `done_event`, `completed_event("[]")`,
    `incomplete_event`, `failed_event`, `error_event`; build the refusal,
    reasoning-summary and reasoning-text deltas with the existing JSON
    helper). Assert `USED_TYPES.contains(&ev.event_type())` for each, and
    assert that the 11 event types are distinct.
  - `unused_type_is_dropped_by_list_gate`: a `response.content_part.added`
    event built from JSON. `consume` gives `Ok(vec![])`, and a later text
    delta still gives `TokenDelta`.

  First rename the existing test helper `fn parse_event(raw: &str) ->
  ResponseStreamEvent` (line ~2164) to `event_from_json`, and update its
  callers, so it does not hide `crate::backend::event::parse_event`.

- [ ] **Step 2: Run the tests**

  Run: `cargo test -p paigasus-helikon-providers-openai --lib used_types`
  Expected: compile error (`USED_TYPES` not defined).

- [ ] **Step 3: Implement**

  Add `USED_TYPES` next to `consume_inner`. At the start of
  `consume_inner`, if `!USED_TYPES.contains(&event.event_type())`, write the
  existing debug line ("unhandled Responses API event", field
  `event_type`) and return `Ok(vec![])`. Keep the `other =>` arm as a
  fallback. A doc comment on the list says: the list is the only gate; an
  arm with no list entry is dead code; change both together.

- [ ] **Step 4: Run the crate's lib tests**

  Run: `cargo test -p paigasus-helikon-providers-openai --all-features --lib`
  Expected: all pass.

- [ ] **Step 5: Commit**

  `refactor(providers-openai): SMA-896 gate the responses translator on a list of used types`

### Task 2: `decide`, `on_parse_failure`, `end_of_stream` and the WARN line

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/event.rs`
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs`

**Interfaces:**
- Consumes: `USED_TYPES` (Task 1); `ParseFailure`, `SafeType` from
  `backend/event.rs`.
- Produces in `event.rs`:
  - `impl SafeType { pub(crate) fn as_str(&self) -> &str }`
  - `impl ParseFailure { pub(crate) fn event_type(&self) -> Option<&SafeType> }`
    (`NotJson` → `None`, `UnknownType` → `Some`, `BadShape` → its field).
- Produces in `responses.rs` (all `pub(crate)` on `ResponsesTranslator`
  unless noted):
  - `enum ParseAction { AfterTerminal, Drop, Error }` (module-private,
    `Debug, PartialEq, Eq`)
  - `fn decide(&self, f: &ParseFailure) -> ParseAction`
  - `fn on_parse_failure(&mut self, f: ParseFailure) -> Option<ModelError>`
  - `fn end_of_stream(&mut self) -> Option<ModelError>`
  - private `fn mark_terminal(&mut self)`
  - new fields: `parse_drops: usize`, `dropped_unknown: Vec<String>`,
    `dropped_malformed: Vec<String>`, `drop_warned: bool`
  - `impl Drop for ResponsesTranslator`

Rules (from the spec, section "Translator"):

- `decide`: `terminal_emitted` → `AfterTerminal`; else `event_type()` is
  `Some(t)` and `!USED_TYPES.contains(&t.as_str())` → `Drop`; else `Error`.
- `on_parse_failure` writes exactly one `tracing::debug!` per call with the
  fields `kind = f.kind()`, `event_type` (the `SafeType` or `"none"`),
  `len`, `action` (`"after_terminal"`, `"dropped"` or `"error"`). Then:
  `AfterTerminal` → `None`; `Drop` → `parse_drops += 1`, push the type
  string to `dropped_unknown` (for `UnknownType`) or `dropped_malformed`
  (for `BadShape`) if it is not already there and the list has fewer than
  8 entries, return `None`; `Error` → `mark_terminal()`, return
  `Some(f.to_model_error())`. It does not call `gate_stream_error`.
- `end_of_stream`: if `!terminal_emitted && parse_drops > 0`:
  `mark_terminal()`, return
  `Some(ModelError::Other(anyhow!("openai responses stream ended before a terminal event")))`.
  Else `None`.
- `mark_terminal`: if already terminal, return. Set `terminal_emitted`. If
  `parse_drops > 0 && !drop_warned`, write the WARN line and set
  `drop_warned`.
- WARN line: `tracing::warn!(target: "paigasus::openai::responses",
  dropped = parse_drops, unknown = ?dropped_unknown, malformed =
  ?dropped_malformed, "dropped stream events that did not parse")`. Put it
  in one private helper used by `mark_terminal` and `Drop`.
- `consume` (both places) and `gate_stream_error` (pass-through branch)
  call `mark_terminal()` instead of setting the flag.
- `Drop`: if `parse_drops > 0 && !drop_warned`, write the WARN line.
- Update the doc comment of `terminal_emitted`: `consume`,
  `gate_stream_error`, `on_parse_failure` and `end_of_stream` all set it
  through `mark_terminal()`.

- [ ] **Step 1: Write the tests** (in `mod tests` of `responses.rs`; build
  each `ParseFailure` with `crate::backend::event::parse_event::<ResponseStreamEvent>(json).unwrap_err()`)

  - `decide_unknown_type_is_drop`: `{"type":"response.sma896_new","x":1}` → `Drop`.
  - `decide_unknown_invalid_string_type_is_drop`: `{"type":"Response.NEW"}`
    → `UnknownType` with `invalid`, `decide` → `Drop`.
  - `decide_bad_shape_unused_type_is_drop`: `{"type":"response.content_part.added","sequence_number":1}` → `Drop`.
  - `decide_bad_shape_used_type_is_error`: a `response.output_text.delta`
    with `"delta":7` → `Error`.
  - `decide_not_json_missing_and_non_string_type_are_error`: `"{"`,
    `{"sequence_number":1}`, `{"type":5}`, `{"type":null}`, `[]` → `Error`.
  - `decide_after_terminal_is_after_terminal`: after `consume(completed_event("[]"))`,
    each failure above → `AfterTerminal`.
  - `every_used_type_with_bad_shape_is_error`: for each `t` in
    `USED_TYPES`, `parse_event` of `{"type": t, "sequence_number": 1}`
    fails and `decide` gives `Error`.
  - `drop_then_delta_still_translates`: `on_parse_failure(unknown)` → `None`;
    `consume(text_delta_event())` → one `TokenDelta`.
  - `error_then_consume_gives_nothing`: `on_parse_failure(bad used)` →
    `Some(Err)`; `consume(text_delta_event())` → `Ok(vec![])`.
  - `end_of_stream_cases`: after a drop and no terminal → `Some(Other)`
    whose text is the fixed text; with no drop → `None`; after a drop and
    `response.completed` → `None`; after a drop of an unused known type
    only → `Some`.
  - WARN tests (use `test_tracing::start()` and count lines in
    `test_tracing::captured()` with target `paigasus::openai::responses`
    and message "dropped stream events that did not parse"), each exactly
    one line:
    - two drops (one unknown, one unused bad shape), then
      `response.completed`, then `end_of_stream()` → one line; it holds
      both type names and `dropped=2`;
    - drop, then `gate_stream_error(ModelError::Transport("x".into()), "transport")` → one line;
    - drop, then `on_parse_failure(bad used)`, then `end_of_stream()` → one line;
    - drop, then the translator goes out of scope with no terminal event → one line;
    - 10 distinct unknown types → one line with 8 names in `unknown` and `dropped=10`;
    - no drop, then `response.completed` → no line.
  - `drop_debug_line_has_no_sentinel`: `test_tracing::start()`; drop an
    unknown event whose payload has `SMA896_SENTINEL_d1`; exactly one line
    in `captured_with_debug()` has `action` `dropped`, and no line contains
    the sentinel.

- [ ] **Step 2: Run the tests**

  Run: `cargo test -p paigasus-helikon-providers-openai --all-features --lib`
  Expected: compile errors (the new methods do not exist).

- [ ] **Step 3: Implement** the interfaces and rules above.

- [ ] **Step 4: Run the tests**

  Same command. Expected: all pass.

- [ ] **Step 5: Commit**

  `fix(providers-openai): SMA-896 decide which responses parse failures to drop`

### Task 3: Wire the loop, and update the SMA-893 lib tests and docs

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (`invoke`, its doc comment, `mod tests`)
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/event.rs` (the `ParseFailure` doc comment)

**Interfaces:**
- Consumes: `on_parse_failure`, `end_of_stream` (Task 2).

- [ ] **Step 1: Change the lib tests**

  - `unknown_type_before_terminal_gives_err_without_payload` (body:
    `CREATED` + unknown event, then end) becomes
    `unknown_type_then_end_gives_end_of_stream_err_without_payload`: the
    last item is `Err`; its text is the fixed end-of-stream text; no
    sentinel (`assert_no_sentinel`); exactly one WARN drop line. The
    `UnknownType` text checks are already in `event.rs`
    (`responses_unknown_type`); do not copy them.
  - New `unknown_type_before_completed_is_dropped_through_invoke`: body
    `GOOD_DELTA` + unknown event (sentinel `SMA896_SENTINEL_r1`) +
    `COMPLETED`; items are `TokenDelta`, `Usage`, `Finish`, no `Err`; no
    sentinel; exactly one WARN drop line. Call `assert_canary()` first, as
    the neighbouring tests do.
  - `bad_delta_before_terminal_gives_err_without_payload` stays as it is
    (a used type still gives `Err`).

- [ ] **Step 2: Run the tests**

  Run: `cargo test -p paigasus-helikon-providers-openai --all-features --lib`
  Expected: the two tests above fail.

- [ ] **Step 3: Implement**

  In `invoke`: on `Err(f)` from `parse_event`, remove the loop's
  `tracing::debug!` and the `gate_stream_error` call; call
  `translator.on_parse_failure(f)`; `Some(e)` → `yield Err(e); return;`,
  `None` → `continue`. In the `None` arm: keep `warn_unresolved_pending()`,
  then `if let Some(e) = translator.end_of_stream() { yield Err(e); }`, then
  `return`. Do not change the cancel checks or the `Some(Err(e))` arm.
  Update the `invoke` doc comment (replace "Before the terminal event an
  unknown event type is an error (skipping it is SMA-896)" with the drop
  rule and the end-of-stream rule) and the `ParseFailure` doc comment
  ("SMA-896 matches `UnknownType`..." → the Responses loop drops a failure
  whose type is a string that the translator does not use).

- [ ] **Step 4: Run the tests**

  Same command. Expected: all pass.

- [ ] **Step 5: Commit**

  `fix(providers-openai): SMA-896 drop an unused responses event type in the stream loop`

### Task 4: End-to-end fixtures, CHANGELOG

**Files:**
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_unknown_before_completed.txt`
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_bad_used_before_completed.txt`
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_bad_unused_before_completed.txt`
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_unknown_then_eof.txt`
- Create: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_text_then_eof.txt`
- Modify: `crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs`
- Modify: `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_unknown_after_completed.txt` (header only)
- Modify: `crates/paigasus-helikon-providers-openai/CHANGELOG.md`

Fixture content (copy event shapes from `responses_unknown_after_completed.txt`):

| Fixture | Data lines |
|---|---|
| `unknown_before_completed` | delta "Hello", `{"type":"response.sma896_unknown","sequence_number":2}`, delta " world", `response.completed` |
| `bad_used_before_completed` | delta "Hello", `response.output_text.delta` with no `delta` field, `response.completed` |
| `bad_unused_before_completed` | delta "Hello", `{"type":"response.content_part.added","sequence_number":2}`, `response.completed` |
| `unknown_then_eof` | delta "Hello", the unknown event; then the body ends |
| `text_then_eof` | delta "Hello"; then the body ends |

- [ ] **Step 1: Write the fixtures and the tests**

  Each fixture has a provenance header: hand-authored under SMA-896, not
  captured; shapes from the async-openai `ResponseStreamEvent` types; what
  the protocol violation is; no `[DONE]` line. Tests in
  `responses_streaming.rs` (use the existing `run`):
  - `unknown_event_before_completed_is_dropped`: tokens `["Hello", " world"]`, last item `Finish`, no `Err`.
  - `malformed_used_event_before_completed_fails`: last item `Err`, no `Finish`.
  - `malformed_unused_event_before_completed_is_dropped`: last item `Finish`, no `Err`.
  - `unknown_event_then_eof_fails`: last item `Err`, no `Finish`.
  - `text_then_eof_gives_no_err` (control): no `Err`, one `TokenDelta`.
  - Add the five fixtures to `no_responses_fixture_carries_a_done_sentinel`.
  - Update the header of `responses_unknown_after_completed.txt` and the
    doc comment of `unknown_event_after_completed_gives_no_err` (they say
    async-openai makes a stream error; now the terminal guard in
    `on_parse_failure` drops it).

- [ ] **Step 2: Run the tests**

  Run: `cargo test -p paigasus-helikon-providers-openai --all-features --test responses_streaming`
  Expected: all pass (Tasks 1-3 are in). The red-first proof for the drop
  path is Task 3 Step 2 (the same behaviour through `invoke`). Do not
  check out another commit to prove it again.

- [ ] **Step 3: CHANGELOG**

  Under `## [Unreleased]` → `### Fixed` in the crate's `CHANGELOG.md`, add:
  "OpenAI Responses: an SSE event whose type the translator does not use is
  dropped when it does not parse, so a new event type from OpenAI no longer
  fails the turn. A malformed event of a used type still fails it. A stream
  that dropped such an event and ends with no terminal event gives an
  error. One WARN line for each stream lists the dropped types."

- [ ] **Step 4: Run the crate tests and the conformance suite**

  Run: `cargo test -p paigasus-helikon-providers-openai --all-features`
  and `cargo test -p provider-stream-conformance --all-features` (find the
  exact package name in `tests/provider-stream-conformance/Cargo.toml`).
  Expected: all pass, including the ErrorAfterTerminalEvent scenario.

- [ ] **Step 5: Commit**

  `test(providers-openai): SMA-896 add responses fixtures for dropped and failed events`
