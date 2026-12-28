# SMA-957 Cut Responses Tool Call Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A `completed` Responses turn that holds a tool call whose item did not complete ends with `Finish(Length)`, so the loop runs no tool call of that turn.

**Architecture:** `ResponsesTranslator` records the status of each `function_call` item that ends. The `ResponseCompleted` arm resolves the records after the `response.output` sweep. Task 1 covers calls that were emitted. Task 2 also emits and refuses calls that were never emitted.

**Tech Stack:** Rust, `async-openai` 0.43 Responses types, `tracing`.

**Spec:** `docs/superpowers/specs/2026-12-27-sma-957-responses-cut-item-refuses-tool-calls-design.md`

## Global Constraints

- `P` = `crates/paigasus-helikon-providers-openai`. Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-957`.
- Product code changes only in `P/src/backend/responses.rs`. `P/src/translate/layout.rs` gets a comment change only. No change in core, no `Cargo.toml` change, no version bump, no new fixture.
- `completed_finish`, `incomplete_finish` and the `ResponseIncomplete` arm keep their behaviour.
- "Cut status" = `OutputStatus::Incomplete` or `OutputStatus::InProgress`. Wire names: `incomplete`, `in_progress`.
- The WARN has `target: "paigasus::openai::responses"`. It holds a count and wire names only: no `item_id`, `call_id`, tool name or argument text. Its message must not contain `response.completed` or `response.incomplete`, because the test filters `completed_warns()` and `incomplete_warns()` match on that text.
- All comments and documents use short, active Simplified Technical English sentences.
- Public and private docs must pass `RUSTDOCFLAGS="-D warnings"`.
- Commit subject: `<type>(providers-openai): SMA-957 <lowercase verb> ...`, type `fix`, `test` or `docs`. End each message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. Use explicit paths with `git add`.
- Do not move HEAD, switch branches, stash or push. If a commit fails on the 1Password signature, stop and report it.
- Run each command in the foreground until it ends.

## Review Focus

- A dropped cut call, then a `completed` entry with no `id` for the same `call_id`: the turn gives `Length`. The delta that step 2 of the terminal rule emits must not let that entry clear the cut (Task 2).
- Two dropped cut calls with a blank `call_id` and different `id`s: two deltas, not one merged call (Task 2).
- A dropped cut call with empty item arguments and buffered deltas: the delta holds the buffer, and no orphan WARN is logged (Task 2).
- A cut call in a response with status `incomplete` and reason `content_filter`: the reason stays `ContentFilter`, and the item WARN is not logged (Task 2).
- Text before a cut call: the `TokenDelta` stays, and the turn gives `Length` (Task 1).

---

### Task 1: Refuse a cut call that was emitted

**Files:**

- Modify: `P/src/backend/responses.rs` (struct `ResponsesTranslator`, `new()`, `emit_call_if_unseen`, the `ResponseCompleted` arm, docs)
- Modify: `P/src/translate/layout.rs` (comment in `entry_of`)
- Test: the `tests` module of `P/src/backend/responses.rs`

**Interfaces:**

- Consumes: `emitted_items: HashSet<String>`, `item_to_call: HashMap<String, (String, String)>` (`item_id` → `(call_id, name)`), `completed_finish`.
- Produces, for Task 2:
  - `struct CallEnd { id: Option<String>, call_id: String, status: OutputStatus }` and the field `call_ends: Vec<CallEnd>` in arrival order.
  - `fn cut_status_name(status: OutputStatus) -> Option<&'static str>`: `None` for `Completed`.
  - `fn cut_emitted(&self) -> Vec<&'static str>`: one wire name for each cut emitted item.
  - `fn warn_cut_calls(cuts: &[&'static str])`: one WARN with the count and the distinct names, sorted.
  - Test helpers `item_with(id: Option<&str>, call_id: &str, status: Option<OutputStatus>, arguments: &str) -> OutputItem` (name `get_weather`), `done_with(item: OutputItem) -> ResponseStreamEvent`, `output_json(items: &[OutputItem]) -> String` (`serde_json::to_string`), `cut_call_warns() -> Vec<String>`.

- [ ] **Step 1: Write the failing tests**

Add the helpers above. A "streamed" call is `added_event("fc_1", "call_1", "get_weather")`, then `delta_event("fc_1", r#"{"city":"Berlin"}"#)`. In each table, collect the failing rows and assert once, as `completed_with_odd_status_after_emitted_call_gives_length` does. Run each table for both cut statuses.

| Test | Events after the streamed call | Assertion |
|---|---|---|
| `streamed_cut_call_gives_length` | five rows, `done` / `output`: cut / `[]`; cut / same cut status; none / cut; `Completed` / cut; cut / status `None` | the events of `completed` are exactly `[Usage, Finish(Length)]` |
| `later_completed_entry_clears_a_cut` | cut `done`, then an `output` entry with `Completed`; one row with `id` `fc_1`, one with `id` `None` | last event `Finish(ToolCalls)`, no new `ToolCallDelta` |
| `cut_entry_matches_by_call_id` | rows: `output` entry with a cut status and `id` `None`; cut `done` with `id` `fc_X` and `call_id` `call_1`, then `[]` | `Finish(Length)` |
| `cut_done_without_id_before_added_gives_length` | no streamed call. `delta_event`, cut `done` with `id` `None`, `added_event`, then `[]` | the `added_event` gives one `ToolCallDelta`; last event `Finish(Length)` |
| `shared_call_id_is_not_cleared_without_an_id` | also stream `fc_2` with `call_1`; cut `done` for `fc_1`; `output` entry `id` `None`, `call_1`, `Completed` | `Finish(Length)` |
| `one_cut_parallel_call_refuses_the_turn` | also stream `fc_2` with `call_2`; cut `done` for `fc_1`, `Completed` `done` for `fc_2`; `[]` | `Finish(Length)` |
| `delta_after_cut_done_gives_length` | no streamed call. `added_event`, cut `done`, `delta_event`, `[]` | the delta gives one `ToolCallDelta`; `Finish(Length)` |
| `empty_delta_then_cut_done_gives_length` | no streamed call. `added_event`, `delta_event("fc_1", "")`, cut `done`, `[]` | `Finish(Length)` |
| `swept_entry_without_status_does_not_clear_a_cut` | no streamed call. `InProgress` `done` for `fc_1`, then an `output` entry `fc_1` with status `None` and full arguments | exactly one `ToolCallDelta` with the full arguments, then `Finish(Length)` |
| `text_before_a_cut_call_is_kept` | a `response.output_text.delta` event before the streamed call; cut `done`; `[]` | the text event gives its `TokenDelta`; `Finish(Length)` |
| `cut_call_warns_once_without_arguments` | cut `done`, `[]`, after `crate::test_tracing::start()` | `cut_call_warns()` has one line; it contains the wire name and not `Berlin`, `fc_1`, `call_1` or `get_weather`; `completed_warns()` is empty |
| `complete_call_logs_no_cut_warn` | `Completed` `done`, `[]` | `cut_call_warns()` is empty |

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --all-features --lib backend::responses`
Expected: every new `Length` test fails with `Finish { reason: ToolCalls }`, and `cut_call_warns_once_without_arguments` fails with no line. `later_completed_entry_clears_a_cut` and `complete_call_logs_no_cut_warn` pass, because they pin behaviour that must stay.

- [ ] **Step 3: Record the item status**

In `emit_call_if_unseen`, directly after the `OutputItem::FunctionCall` check and before the `id` check, push a `CallEnd` when `fc.status` is `Some(_)`. Record nothing for `None`. `output_item.added` records nothing.

- [ ] **Step 4: Implement `cut_emitted`**

For each `item_id` in `emitted_items`, take its `call_id` from `item_to_call` and go through `call_ends` in order. The last effect counts:

```text
exact   = record.id == Some(item_id)
by_call = (record.id is None, or record.id is not in item_to_call)
          and record.call_id == call_id
cut status and (exact or by_call)                     -> cut(status)
Completed and exact                                   -> not cut
Completed and by_call and call_id is not blank
  and exactly one emitted item has this call_id       -> not cut
otherwise                                             -> no change
```

- [ ] **Step 5: Use it in the `ResponseCompleted` arm**

After `completed_finish`: if the response status is `Status::Completed` and `cut_emitted()` is not empty, call `warn_cut_calls` and set the reason to `FinishReason::Length`. Keep the order: sweep, `warn_unresolved_pending`, `completed_finish`, this check, `layout_event`, `terminal_events`.

- [ ] **Step 6: Update the docs in the code**

- Struct doc: the `response.output_item.done` and `response.completed` entries.
- Docs of `emit_call_if_unseen` (it now records the status) and `completed_finish` (the caller can replace `ToolCalls` with `Length` for a cut item).
- The `ResponseCompleted` comment: `Finish { ToolCalls }` iff the status is `completed`, at least one `ToolCallDelta` was emitted, and no tool call item is cut.
- `entry_of` in `P/src/translate/layout.rs`: replace "core does not get the call" with a statement that the arguments can be cut off and that such a call does not run.

- [ ] **Step 7: Run the tests and the lints**

Run: `cargo test -p paigasus-helikon-providers-openai --all-features && cargo fmt --all -- --check && cargo clippy -p paigasus-helikon-providers-openai --all-features --all-targets -- -D warnings`
Expected: all pass. No existing test changes in this task.

- [ ] **Step 8: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs crates/paigasus-helikon-providers-openai/src/translate/layout.rs
git commit -m "fix(providers-openai): SMA-957 refuse a streamed tool call whose item is cut"
```

---

### Task 2: Emit and refuse a cut call that was never emitted

**Files:**

- Modify: `P/src/backend/responses.rs`
- Modify: `P/CHANGELOG.md` (`## [Unreleased]`)
- Test: the `tests` module of `P/src/backend/responses.rs`

**Interfaces:**

- Consumes: everything that Task 1 produces, `claim_name(&mut self, item_id: &str, call_id: &str, name: &str) -> Option<String>`, `pending_args: HashMap<String, String>`.
- Produces: `CallEnd` gets `name: String` and `arguments: String`. `fn emit_dropped_cuts(&mut self) -> (Vec<ModelEvent>, Vec<&'static str>)`: the deltas, and one wire name for each dropped cut call.

- [ ] **Step 1: Write the failing tests**

No call is streamed, unless the row says so. Run the first test for both cut statuses. The cut arguments are `{"cit` (not valid JSON).

| Test | Events | Assertion |
|---|---|---|
| `dropped_cut_call_is_emitted_and_refused` | rows: cut `done` with `[]`; cut entry only in `output`; the same cut call in both; cut entry in `output` with `id` `None` | the events of `completed` are exactly `[ToolCallDelta { call_id: "call_1", name: Some("get_weather"), args_delta: "{\"cit" }, Usage, Finish(Length)]` |
| `dropped_cut_call_refuses_a_complete_parallel_call` | `Completed` `done` for `fc_2` / `call_2`; cut `done` for `fc_1` / `call_1`; `[]` | each call has one `ToolCallDelta`; `Finish(Length)` |
| `completed_entry_without_id_does_not_clear_a_dropped_cut` | cut `done` for `fc_1`; `output` entry `id` `None`, `call_1`, `Completed` | one `ToolCallDelta`; `Finish(Length)` |
| `blank_call_ids_of_dropped_cuts_are_not_merged` | cut `done` for `fc_1` and for `fc_2`, both with `call_id` `""`; `[]` | two `ToolCallDelta`s, both with a name; `Finish(Length)` |
| `dropped_cut_call_uses_the_buffered_deltas` | `delta_event("fc_1", "{\"cit")` with no `added`; cut `done` for `fc_1` with empty arguments; `[]` | `args_delta` is `{"cit`; `orphan_warns()` holds only the cut-call line |
| `cut_registered_alias_of_an_emitted_call_adds_no_delta` | streamed `fc_1` / `call_1`; `added_event` `fc_2` / `call_1`; cut `done` for `fc_2`; `[]` | no `ToolCallDelta` from `completed`; `Finish(Length)` |
| `dropped_cut_call_keeps_the_reason_of_an_odd_status` | cut `done`; `completed` with status `incomplete` and `incomplete_details.reason` `content_filter`, as `completed_with_incomplete_status_passes_the_reason_through` builds it | one `ToolCallDelta`; `Finish(ContentFilter)`; `cut_call_warns()` is empty |

Change `completed_skips_incomplete_output_item` and `completed_skips_in_progress_output_item` to the new rule. Rename them to `completed_emits_and_refuses_incomplete_output_item` and `completed_emits_and_refuses_in_progress_output_item`. They now assert one `ToolCallDelta` for `call_1` and `Finish(Length)`. Replace their doc comments. `incomplete_status_item_is_not_emitted` keeps its assertions.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --all-features --lib backend::responses`
Expected: the new and the renamed tests fail with no `ToolCallDelta` for the cut call, or with `Stop` or `ToolCalls`.

- [ ] **Step 3: Implement `emit_dropped_cuts`**

A record is dropped when it has a cut status and matches no emitted item, by the match rule of Task 1. Group the dropped records by `call_id`, or by `id` when the `call_id` is blank. A blank record with no `id` is its own group. The last record of a group gives the status, name and arguments. Keep the order of first arrival.

For each group:

- If an emitted item has the same non-blank `call_id`, emit no delta. The group still counts.
- Else emit one `ToolCallDelta`. If the arguments are empty, take the `pending_args` buffer of its `id`. Remove that buffer in all cases. The name comes from `claim_name`.
- If the record has an `id`, add it to `emitted_items` and `item_to_call`. Update the `emitted_items` doc: a dropped cut call with no `id` is the one delta with no entry.

- [ ] **Step 4: Use it in the `ResponseCompleted` arm**

The order is fixed: sweep; `cut_emitted()`; `emit_dropped_cuts()`; `warn_unresolved_pending()`; `completed_finish`; then, for `Status::Completed` with at least one name in the two lists together, one `warn_cut_calls` call and `Length`; `layout_event`; `terminal_events`. Call `cut_emitted()` before `emit_dropped_cuts()`, because the second one changes `emitted_items`, and a `completed` record with no `id` could then clear the cut. The deltas go out for every response status.

- [ ] **Step 5: Update the docs in the code**

- Struct doc and `emit_call_if_unseen` doc: `output_item.done` emits nothing for a cut item, and `response.completed` emits it and gives `Length`.
- Field docs of `item_to_call` and `pending_args`, the `completed_finish` doc and the `ResponseCompleted` comment, where they say that such an item is never emitted.

- [ ] **Step 6: Add the CHANGELOG entry**

Under `## [Unreleased]`, in the form of the SMA-945 entry in the same file:

```markdown
### Fixed

- SMA-957 end a `completed` response with `FinishReason::Length` when a tool call item ends with status `incomplete` or `in_progress`, so the loop runs no tool call of that turn.

### Upgrade notes

- SMA-957: a `response.completed` turn with a tool call whose item ends `incomplete` or `in_progress` now gives `Finish(Length)`. Before, it gave `ToolCalls` or `Stop`.
- SMA-957: such a call now always gives a `ToolCallDelta`. Before, a call that streamed no arguments was dropped, and the run could end as a success. The arguments can be cut JSON.
- SMA-957: such a turn now fails with `AgentError::ToolCallsNotRun`, also when the other calls of the turn are complete, and also when the arguments do not parse. On the Temporal runtime it fails with `AgentError::Other` and the same text, when the arguments parse. An agent with `ToolChoice::None` or with no tools now gets `ToolCallsNotRun` for such a turn, not `ToolCallsForbidden` or `ToolCallsWithoutTools`.
- SMA-957: an OpenAI-compatible server (`base_url`) that sends only a status other than `completed` when an item ends now fails each turn that has a tool call.
- SMA-957: the status is on the WARN target `paigasus::openai::responses`.
```

- [ ] **Step 7: Run the full gates**

Run each one:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-openai --all-features
cargo test -p paigasus-helikon-workspace-lints
cargo test -p paigasus-helikon-provider-stream-conformance --all-features
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-openai --all-features --no-deps --document-private-items
```

Expected: all pass. If `--document-private-items` fails on `main` too, run it without that flag and report that.

- [ ] **Step 8: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs crates/paigasus-helikon-providers-openai/CHANGELOG.md
git commit -m "fix(providers-openai): SMA-957 emit and refuse a cut tool call that streamed nothing"
```
