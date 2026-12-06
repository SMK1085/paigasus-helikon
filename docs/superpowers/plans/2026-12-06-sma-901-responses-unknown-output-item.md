# SMA-901 Unread Responses Output Items Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An output item, a `response` field or a `caller` that the Responses translator does not read no longer fails the turn.

**Architecture:** A pre-pass on the `serde_json::Value` of each Responses SSE event runs between the JSON parse and the typed async-openai parse. It skips an `output_item.*` event whose item is not a `function_call`, removes unread items from `response.output`, keeps only an allowlist of `response` keys, and removes `caller` from `function_call` items. The translator probes each removed item type against `OutputItem` and writes one WARN line for each stream that lists the unknown types.

**Tech Stack:** Rust, serde_json, async-openai 0.43.0 types, tracing, wiremock (tests).

**Spec:** `docs/superpowers/specs/2026-12-06-sma-901-responses-unknown-output-item-design.md`

## Global Constraints

- Crate: `crates/paigasus-helikon-providers-openai`. All paths below are relative to it unless they start with `docs/`.
- No payload text in a log line or an error text. Log only counts and `SafeType` names (`^[a-z0-9_.]{1,64}$`, else `invalid`).
- A removed item or a skipped event never changes `parse_drops`, `dropped_unknown`, `dropped_malformed`, the SMA-896 WARN line or `end_of_stream`.
- `READ_ITEM_TYPES = ["function_call"]`.
- `response` key allowlist: `id`, `object`, `created_at`, `model`, `output`, `status`, `usage`, `incomplete_details`, `error`.
- An item or element with a missing or non-string `type` is never removed.
- New WARN line text: `removed output items of an unknown type`, target `paigasus::openai::responses`, at most `MAX_DROPPED_NAMES` (8) distinct names, written once for each stream.
- Fixtures: hand-made, with a `: Provenance: HAND-AUTHORED under SMA-901, not captured from the wire.` header (follow `CONTRIBUTING.md` → "Wire-format fixtures" and the SMA-896 fixtures), no `data: [DONE]` line, LF line endings.
- Commit format: `<type>(providers-openai): SMA-901 <lowercase subject>`, with the trailer `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Use explicit `git add` paths, never `git add -A`.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-openai --all-features --all-targets -- -D warnings`. Run all commands in the foreground and wait for the result.
- Do not run any git command that moves HEAD or switches branches.

## Review Focus

1. A `response.output_item.added` with an unknown item comes **after** the terminal event. Expected: no output, no `Err`, no SMA-896 WARN. (Task 3 adds the test.)
2. The same unknown item type shows in `.added`, `.done` and `completed` of one stream. Expected: the WARN line names it once. (Task 3.)
3. An unknown item type string that fails the `SafeType` rule (for example `Bad-Type`). Expected: the WARN line shows `invalid`, never the raw string. (Task 3.)
4. A `function_call` item with an unknown `caller` and a malformed `arguments`. Expected: `Err`, because `caller` removal must not hide a broken used item. (Task 2 unit test.)
5. `response` is present but is not an object (for example `null`). Expected: the pre-pass does not panic and the typed parse gives the same `BadShape` as today. (Task 2.)

---

### Task 1: Split `parse_event` into `parse_json` and `parse_value`

**Files:**
- Modify: `src/backend/event.rs` (`SafeType::new` at line 22, `parse_event` at lines 226-262, tests module)

**Interfaces:**
- Produces:
  - `pub(crate) fn parse_json(data: &str) -> Result<serde_json::Value, ParseFailure>` (gives `NotJson { len: data.len() }` on failure)
  - `pub(crate) fn parse_value<T: DeserializeOwned>(value: Value, len: usize) -> Result<T, ParseFailure>` (the current typed step, unchanged)
  - `pub(crate) fn SafeType::new(raw: &str) -> SafeType`
  - `parse_event<T>(data)` keeps its signature and behavior and calls the two new functions.

- [ ] **Step 1: Write the failing tests** in the `event.rs` tests module:

```rust
#[test]
fn parse_json_not_json() {
    assert_eq!(parse_json("{x").unwrap_err(), ParseFailure::NotJson { len: 2 });
}

#[test]
fn parse_value_uses_given_len() {
    let v = parse_json(r#"{"type":"response.sma901_new"}"#).unwrap();
    let f = parse_value::<ResponseStreamEvent>(v, 999).unwrap_err();
    assert!(matches!(f, ParseFailure::UnknownType { len: 999, .. }), "{f:?}");
}

#[test]
fn parse_event_equals_the_two_steps() {
    let data = r#"{"type":"response.output_text.delta","delta":7}"#;
    let a = parse_event::<ResponseStreamEvent>(data).unwrap_err();
    let b = parse_value::<ResponseStreamEvent>(parse_json(data).unwrap(), data.len()).unwrap_err();
    assert_eq!(a, b);
}
```

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-openai --lib backend::event` and expect a compile failure (`parse_json` not found).
- [ ] **Step 3: Implement** the split in `event.rs`. Move the body after the `from_str` call into `parse_value`. Make `SafeType::new` `pub(crate)`. Update the module doc of `parse_value` to say that `len` is the byte length of the original data.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-providers-openai --lib backend::event`. Expected: all tests pass, also the existing ones.
- [ ] **Step 5: Commit** `refactor(providers-openai): SMA-901 split parse_event into a json step and a typed step`.

---

### Task 2: `prune_unread` and `READ_ITEM_TYPES`

**Files:**
- Modify: `src/backend/responses.rs` (new items next to `USED_TYPES` at line 445; tests module)

**Interfaces:**
- Consumes: `SafeType::new` (Task 1).
- Produces:

```rust
/// The output item types that the translator reads. The pre-pass removes
/// every other item. Change this list together with the `OutputItem` matches
/// in `consume_inner` and `emit_call_if_unseen`.
const READ_ITEM_TYPES: [&str; 1] = ["function_call"];

/// The `response` keys that the pre-pass keeps.
const RESPONSE_KEYS: [&str; 9] = [
    "id", "object", "created_at", "model", "output", "status",
    "usage", "incomplete_details", "error",
];

/// The result of `prune_unread`.
#[derive(Debug, PartialEq, Eq)]
enum Prune {
    /// An `output_item.*` event whose item the translator does not read.
    SkipEvent { item_type: SafeType },
    /// The event stays. `removed` has one entry for each removed item.
    Keep { removed: Vec<SafeType> },
}

/// Remove the parts of one Responses event that the translator does not read.
fn prune_unread(value: &mut Value) -> Prune
```

Rules of `prune_unread`, in order (from the spec, "Design → responses.rs"):
1. Event `type` is `response.output_item.added` or `response.output_item.done`, and `item.type` is a string not in `READ_ITEM_TYPES` → `SkipEvent`.
2. `item` is an object whose `type` is in `READ_ITEM_TYPES` → remove its `caller` key.
3. `response` is an object → remove keys not in `RESPONSE_KEYS`; if `output` is an array, remove each element whose `type` is a string not in `READ_ITEM_TYPES` (push `SafeType::new(type)` to `removed`), and remove `caller` from each kept element whose `type` is in `READ_ITEM_TYPES`.
4. A missing or non-string `type` is never removed. Anything that is not an object or an array is left as it is.

- [ ] **Step 1: Write the failing unit tests** in the `responses.rs` tests module, with these names and assertions:
  - `prune_skips_unknown_item_in_added_and_done`: for both event types, `{"type":<t>,"item":{"type":"sma901_new","id":"x"}}` gives `Prune::SkipEvent { item_type }` with `item_type.as_str() == "sma901_new"`.
  - `prune_skips_message_item_in_done`: `item.type == "message"` gives `SkipEvent` (Approach A).
  - `prune_keeps_function_call_item_and_drops_caller`: `.done` with a `function_call` item that has `"caller":{"type":"sma901_new"}` gives `Keep { removed: vec![] }`, and `value["item"].get("caller").is_none()`.
  - `prune_keeps_item_with_missing_or_numeric_type`: `.added` with `item` `{"id":"x"}` and with `{"type":7}` both give `Keep { removed: vec![] }` and leave the value unchanged.
  - `prune_filters_response_output`: `response.output` = `[message, {"type":"sma901_new"}, function_call with caller, {"id":"no_type"}, {"type":7}]` keeps 3 elements: the `function_call` (without `caller`), `{"id":"no_type"}` and `{"type":7}`, in that order. `removed` names `message` and `sma901_new`.
  - `prune_keeps_only_allowlisted_response_keys`: a `response` with all 9 `RESPONSE_KEYS` plus `service_tier`, `reasoning`, `tools`, `text` keeps exactly the 9 keys, with values unchanged.
  - `prune_leaves_other_events_unchanged`: `{"type":"response.output_text.delta","delta":"a"}` and `{"type":"response.completed","response":null}` are unchanged and give `Keep { removed: vec![] }`.
  - `prune_keeps_broken_function_call`: after `prune_unread`, a `.done` with a `function_call` item that has `"caller":{"type":"sma901_new"}` and `"arguments":5` still fails `parse_value::<ResponseStreamEvent>` with `ParseFailure::BadShape`.
  - `read_item_types_match_function_call_tag`: `serde_json::to_value(OutputItem::FunctionCall(<minimal FunctionToolCall>)).unwrap()["type"] == READ_ITEM_TYPES[0]`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-openai --lib prune_ read_item_types` and expect a compile failure.

  > **Correction (local review, 2026-12-06):** `cargo test` accepts only one test-name filter. Run one command for each filter, or run `cargo test -p paigasus-helikon-providers-openai --lib`. Step 4 uses the same command, so the same correction applies there.
- [ ] **Step 3: Implement** `READ_ITEM_TYPES`, `RESPONSE_KEYS`, `Prune` and `prune_unread` in `responses.rs`. Mark them `#[cfg_attr(not(test), allow(dead_code))]` only if clippy needs it before Task 3 wires them in; Task 3 removes that attribute.
- [ ] **Step 4: Run** the same command. Expected: all pass.
- [ ] **Step 5: Commit** `fix(providers-openai): SMA-901 add a pre-pass that removes unread responses items and fields`.

---

### Task 3: Wire the pre-pass into the stream loop and add the unknown-item WARN

**Files:**
- Modify: `src/backend/responses.rs`: the `invoke` loop (lines 103-133), the `use` of `parse_event` (line 25), `ResponsesTranslator` fields and `new()`, `mark_terminal`, `Drop`, the doc comments of `invoke` (lines 33-52) and `ResponsesTranslator` (lines 286-327), and the tests module.

**Interfaces:**
- Consumes: `parse_json`, `parse_value`, `SafeType` (Task 1); `prune_unread`, `Prune` (Task 2).
- Produces:
  - `ResponsesTranslator::note_removed_items(&mut self, types: &[SafeType])`: for each type not seen before in this stream, run the probe `serde_json::from_value::<OutputItem>(json!({"type": t.as_str()}))`; if the error text starts with `unknown variant`, add the name to the unknown list (distinct, at most `MAX_DROPPED_NAMES`). It does not touch `parse_drops` or the SMA-896 lists.
  - A WARN line `removed output items of an unknown type` with a field `unknown_items = ?list`, written once, from `mark_terminal` and from `Drop`, only when the list is not empty.

Loop change: `parse_json(&data)` (a failure goes to `on_parse_failure`) → `prune_unread(&mut value)` → on `SkipEvent { item_type }`: `note_removed_items(&[item_type])`, one DEBUG line, `continue`; on `Keep { removed }`: `note_removed_items(&removed)`, one DEBUG line if `removed` is not empty → `parse_value::<ResponseStreamEvent>(value, data.len())` (a failure goes to `on_parse_failure`) → `consume`. The DEBUG line holds the event type as `SafeType`, `removed = <count>` and, for a skip, `item_type`. It never holds a value.

- [ ] **Step 1: Write the failing tests** in the tests module. Use `run_responses`, `GOOD_DELTA`, `COMPLETED`, `drop_warns`, `assert_canary`, `assert_no_sentinel`. Add a helper `fn unknown_item_warns() -> Vec<String>` like `drop_warns`, filtering on `removed output items of an unknown type`. Add a helper `fn added_unknown(sentinel: &str, t: &str) -> String` that builds a `response.output_item.added` line with `"item":{"type":<t>,"id":"x","secret":<sentinel>}`, and a `completed_with_unknown(sentinel, t)` that is `COMPLETED` with `output` = `[{"type":<t>,"secret":<sentinel>}]`.
  - `unknown_item_then_eof_gives_no_err`: `GOOD_DELTA` + `added_unknown("S1","sma901_new")` + EOF → no `Err`, one `TokenDelta`, `drop_warns()` is empty.
  - `unknown_items_do_not_count_as_drops`: `GOOD_DELTA` + `added_unknown(..)` + `completed_with_unknown(..)` → ends in `Finish`, no `Err`, `drop_warns()` is empty.
  - `unknown_item_warn_names_type_once`: the same type `sma901_new` in `.added`, a `.done` line and `completed` → `unknown_item_warns().len() == 1` and it contains `sma901_new` once.
  - `known_unread_item_gives_no_warn`: a `message` item in `completed.output` → `unknown_item_warns()` is empty.
  - `unsafe_item_type_shows_invalid`: type `Bad-Type` → the WARN contains `invalid` and not `Bad-Type`.
  - `unknown_item_after_terminal_gives_nothing`: `GOOD_DELTA` + `COMPLETED` + `added_unknown(..)` → the last item is `Finish`, no `Err`, `drop_warns()` is empty.
  - `removed_items_leak_no_payload`: `assert_canary().await`, then a stream with `added_unknown("SMA901_SENTINEL_a", ..)` and `completed_with_unknown("SMA901_SENTINEL_b", ..)` → `assert_no_sentinel` for both sentinels.
  - `failed_with_unknown_item_gives_server_message`: a `response.failed` line with `output` = `[{"type":"sma901_new"}]` and `error.message = "upstream model unavailable"` → the final `Err` text equals `upstream model unavailable`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-openai --lib unknown_item known_unread unsafe_item removed_items failed_with_unknown` and expect failures (the turn fails with `malformed openai stream event` today).

  > **Correction (local review, 2026-12-06):** `cargo test` accepts only one test-name filter. Run one command for each filter, or run `cargo test -p paigasus-helikon-providers-openai --lib`.
- [ ] **Step 3: Implement** the loop change, the translator fields (unknown list, seen-types set, warned flag), `note_removed_items`, and the WARN from `mark_terminal` and `Drop`. Drop the non-test `parse_event` import if it is now unused. Update the doc comments of `invoke` and `ResponsesTranslator` to describe the pre-pass and the new WARN line. Remove any `dead_code` attribute from Task 2.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-providers-openai --lib`. Expected: all pass, also the SMA-893 and SMA-896 tests.
- [ ] **Step 5: Commit** `fix(providers-openai): SMA-901 skip unread responses output items in the stream loop`.

---

### Task 4: Fixtures and stream tests

**Files:**
- Create in `tests/fixtures/`: `responses_unknown_item_in_completed.txt`, `responses_unknown_item_in_incomplete.txt`, `responses_unknown_item_in_failed.txt`, `responses_unknown_caller.txt`, `responses_bad_function_call_in_completed.txt`, `responses_bad_function_call_in_done.txt`
- Modify: `tests/responses_streaming.rs` (new `const`s, the `no_responses_fixture_carries_a_done_sentinel` list, new tests)
- Modify: `src/backend/responses.rs` tests module (fixture self-check)

**Interfaces:**
- Consumes: the `run` and `token_texts` helpers in `tests/responses_streaming.rs`.

Fixture contents (the shapes follow `responses_tool_call.txt` and `responses_incomplete_length.txt`; use the unknown type `sma901_new_call`):
1. `..._in_completed.txt`: `output_text.delta` "Hello"; `output_item.added` and `.done` with an item `{"type":"sma901_new_call","id":"x_01","status":"completed"}`; `response.completed` with `"service_tier":"sma901_tier"` and `output` = a `message` item whose content has one part `{"type":"sma901_new_part"}`, the unknown item, and `{"type":"function_call","id":"fc_01","status":"completed","arguments":"{\"city\":\"Berlin\"}","call_id":"call_01","name":"get_weather"}`; usage 10/50/60.
2. `..._in_incomplete.txt`: `output_text.delta` "once"; `response.incomplete` with reason `max_output_tokens`, `output` = `[{"type":"sma901_new_call","id":"x_01"}]`, usage 10/50/60.
3. `..._in_failed.txt`: `response.failed` with `output` = `[{"type":"sma901_new_call","id":"x_01"}]` and `error` `{"code":"server_error","message":"upstream model unavailable"}`.
4. `responses_unknown_caller.txt`: the `function_call` of fixture 1, with `"caller":{"type":"sma901_new_caller"}`, in `.added` (status `in_progress`, empty arguments), one `function_call_arguments.delta` with the whole arguments, `.done`, and `completed`.
5. `responses_bad_function_call_in_completed.txt`: `response.completed` whose `output` has the `function_call` of fixture 1 with `"arguments":5`.
6. `responses_bad_function_call_in_done.txt`: `output_text.delta` "Hello", then `.done` with that malformed `function_call`, then a valid `response.completed`.

- [ ] **Step 1: Write the fixtures and the failing tests** in `tests/responses_streaming.rs`:
  - `unknown_item_in_completed_is_ignored`: no `Err`; `token_texts == ["Hello"]`; exactly one `ToolCallDelta` with `call_id == "call_01"`, `name == Some("get_weather")` and `args_delta == "{\"city\":\"Berlin\"}"`; a `Usage` with input 10 and output 50; the last item is `Finish { reason: FinishReason::ToolCalls }`.
  - `unknown_item_in_incomplete_is_ignored`: no `Err`; `Usage` with input 10 and output 50; the last item is `Finish { reason: FinishReason::Length }`.
  - `unknown_item_in_failed_gives_server_message`: the last item is `Err` with text `upstream model unavailable`, and the text does not start with `malformed openai stream event:`.
  - `unknown_caller_is_ignored`: no `Err`; the arguments reassemble to `{"city":"Berlin"}`; the last item is `Finish { reason: FinishReason::ToolCalls }`.
  - `bad_function_call_in_completed_fails`: the last item is `Err`; its text starts with `malformed openai stream event:` and contains `response.completed`; no `Finish`.
  - `bad_function_call_in_done_fails`: the last item is `Err`; its text starts with `malformed openai stream event:` and contains `response.output_item.done`; no `Finish`.
  - Add the 6 fixtures to the `no_responses_fixture_carries_a_done_sentinel` list.
  - In the `responses.rs` tests module, add `sma901_unknown_lines_do_not_parse_today`: for fixtures 1 to 4, every `data:` line that contains `sma901_new` fails `serde_json::from_str::<ResponseStreamEvent>`, and each fixture has at least one such line.
- [ ] **Step 2: Run the tests.** The fix from Task 3 is already in place, so these tests pass at once. The self-check test proves that tests 1 to 4 fail on the old code: each unknown line fails the plain async-openai parse, and the old loop gives `Err` on a used event that does not parse. Do not use `git stash` (the stash is shared with other sessions). Run: `cargo test -p paigasus-helikon-providers-openai --test responses_streaming` and `cargo test -p paigasus-helikon-providers-openai --lib sma901_unknown_lines`. Expected: all pass.
- [ ] **Step 3: Commit** `test(providers-openai): SMA-901 add fixtures for unread responses output items`.

---

### Task 5: README and CHANGELOG

**Files:**
- Modify: `README.md` (section "Errors, retries and logging", the paragraph that starts "No log line of this crate holds a response body" and the paragraph that starts "The error text and the DEBUG log line")
- Modify: `CHANGELOG.md` (`## [Unreleased]` → `### Fixed`, new first bullet)

Write in ASD-STE100 Simplified Technical English (short sentences, active voice, no idiom), like the text around it.

- [ ] **Step 1: README.** Change "Two exceptions apply to the Responses API." to three exceptions. The third: an event with an output item, a `response` field or a function-call `caller` that this crate does not read no longer fails the turn, and an `output_item.added` or `.done` event for an item that is not a `function_call` is skipped. Add: one WARN line for each stream lists the removed item types that async-openai does not know (at most eight). In the DEBUG paragraph, add that the DEBUG line of a removed item can hold the item `type`, with the same pattern and the same `invalid` rule as the event type.
- [ ] **Step 2: CHANGELOG.** One bullet, first under `### Fixed`: OpenAI Responses: an output item, a `response` field or a function-call `caller` that this crate does not read no longer fails the turn, so a new item type or a new field value from OpenAI no longer fails it. A malformed `function_call` item still fails the turn. One WARN line for each stream lists the item types that are not known.
- [ ] **Step 3: Verify.** Run `npx markdownlint-cli2 crates/paigasus-helikon-providers-openai/README.md crates/paigasus-helikon-providers-openai/CHANGELOG.md` from the repo root and confirm it reports "Linting: 2 file(s)" and 0 errors.
- [ ] **Step 4: Commit** `docs(providers-openai): SMA-901 describe the skip of unread responses output items`.

---

### Final check (after all tasks)

From the worktree root, run:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-openai --all-features
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-openai --all-features --no-deps
```

Expected: every command exits 0.
