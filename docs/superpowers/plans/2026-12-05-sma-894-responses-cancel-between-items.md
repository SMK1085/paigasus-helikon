# SMA-894 cancel check before each batched yield: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** After a cancel, the OpenAI Responses and Chat streams give no more
items, also inside one batch of items.

**Architecture:** Approach A of the spec. Put
`if cancel.is_cancelled() { return; }` before each `yield Ok(ev)` inside a
`for` loop over a batch. One site in `backend/responses.rs`, two sites in
`backend/chat.rs`. No translator change.

**Tech Stack:** Rust, `async_stream::stream!`, tokio, wiremock (tests).

**Spec:** `docs/superpowers/specs/2026-12-05-sma-894-responses-cancel-between-items-design.md`

## Global Constraints

- Keep the diff small and local to the yield sites. SMA-893 rebases on this
  branch.
- No check before the `yield Err(..)` sites (spec, "Anti-goals").
- No `Cargo.toml` change, no version bump, no CHANGELOG edit, no README or
  mdBook edit.
- Hand-authored test bodies carry a provenance comment (CONTRIBUTING.md,
  "Wire-format fixtures", rule 3 and rule 5).
- Commit type: `fix(providers-openai): SMA-894 ...`.

## Review Focus

1. An uncancelled stream must still end with exactly one `Finish`. The
   existing tests `uncancelled_stream_emits_exactly_one_finish` and
   `responses_streaming.rs` pin this; they must stay green.
2. A cancel before the first item of a batch gives nothing from that batch.
   The check runs before each yield, the first one included.
3. A test can pass for the wrong reason if the item that triggers the cancel
   is missing. Each test asserts the trigger item as a control.

---

### Task 1: Responses loop and its test

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs`
  (`invoke`, the `Ok(events)` arm around line 88, and the doc comment around
  lines 34-40)
- Test: `crates/paigasus-helikon-providers-openai/tests/cancellation.rs`

- [ ] **Step 1: Write the failing test** `responses_cancel_on_usage_yields_no_finish`.
  Serve `include_str!("fixtures/responses_tool_call.txt")` on
  `POST /responses` (wiremock, as `responses_streaming.rs::run` does). Build
  with `OpenAiModel::responses("gpt-5")`. Read items with `next()`; on the
  first `Ok(ModelEvent::Usage { .. })` call `cancel.cancel()` and stop
  reading. Then:
  - `assert!(saw_usage)` (control);
  - `assert!(s.next().await.is_none(), ...)` with the item in the message;
  - no `Finish` was received at any point.
  Doc comment: SMA-894; `response.completed` gives `[Usage, Finish]`; before
  the fix the next item is `Finish`.
- [ ] **Step 2: Run it and see it fail.**
  `cargo test -p paigasus-helikon-providers-openai --all-features --test cancellation responses_cancel_on_usage`
  Expected: FAIL, the next item is `Finish`.
- [ ] **Step 3: Add the check** before `yield Ok(ev)` in the `for ev in events`
  loop, with the comment
  `// No item after cancellation, so no Finish after cancel (SMA-894).`
  Extend the `invoke` doc comment: the token is also checked before each item
  the loop yields, so no item follows a cancel, also inside one event.
- [ ] **Step 4: Run the test again.** Expected: PASS.
- [ ] **Step 5: Commit** both files (explicit paths).

### Task 2: Chat loop, its two tests, and the stale test comment

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/chat.rs`
  (`invoke`: the `for ev in translator.finish()` loop around line 81, the
  `for ev in translator.consume(chunk)` loop around line 91, and the `invoke`
  doc comment)
- Test: `crates/paigasus-helikon-providers-openai/tests/cancellation.rs`

- [ ] **Step 1: Write the failing test** `chat_cancel_on_flushed_tool_name_yields_no_finish`.
  Inline body on `POST /chat/completions`, `OpenAiModel::chat("gpt-4o")`:
  1. a chunk whose delta has `tool_calls: [{index: 0, id: "call_1", type: "function", function: {name: "get_current_time"}}]` (no `arguments` key);
  2. a chunk with `delta: {}` and `finish_reason: "tool_calls"`;
  3. a chunk with `choices: []` and `usage` (prompt 1, completion 1, total 2);
  4. `data: [DONE]`.
  Provenance comment: HAND-AUTHORED. The delta with no `arguments` comes from
  the vendored `FunctionCallStream.arguments: Option<String>` (async-openai
  0.43, `src/types/chat/chat_.rs`). The chunk order and the `choices: []`
  usage form come from the capture
  `tests/provider-stream-conformance/fixtures/openai_chat/zero_arg_tool_call.raw`.
  api.openai.com does not send this tool-call shape (it sends `"{}"`).
  Read items; record whether `Usage` came. On the `ToolCallDelta` with
  `name: Some(_)`: `assert!(saw_usage, "name must come from finish()")`,
  then `cancel.cancel()`. Then assert `next()` is `None` and no `Finish` was
  received.
- [ ] **Step 2: Write the failing test** `chat_cancel_inside_one_chunk_yields_nothing_more`.
  Inline body: one chunk with `choices: [{index: 0, delta: {content: "hi"}}]`
  and `usage` in the same chunk, then `data: [DONE]`. Provenance comment:
  HAND-AUTHORED; `choices` and `usage` in one chunk is permitted by the
  vendored `CreateChatCompletionStreamResponse`. On `TokenDelta`, cancel.
  Assert `next()` is `None` and no `Usage` was received. (There is no
  `finish_reason`, so no `Finish` exists in either case.)
- [ ] **Step 3: Run both and see them fail.**
  `cargo test -p paigasus-helikon-providers-openai --all-features --test cancellation chat_cancel`
  Expected: both FAIL (`Finish`, then `Usage`, is the next item).
- [ ] **Step 4: Add the check** before `yield Ok(ev)` in both Chat batch
  loops, with the same comment. Extend the `invoke` doc comment the same way
  as in Task 1.
- [ ] **Step 5: Update the doc comment** of
  `uncancelled_stream_emits_exactly_one_finish` (around lines 86-95). Remove
  the claim that a cancel after the finish chunk but before EOF is
  unreachable. Say that a cancel from the consumer side on `Usage` reaches it
  deterministically, and that the `select!` cancel arm keeps `Finish` out
  then (no `finish()` call).
- [ ] **Step 6: Run the crate tests.**
  `cargo test -p paigasus-helikon-providers-openai --all-features`
  Expected: all PASS.
- [ ] **Step 7: Mutation check (not committed).** Remove each of the three
  new checks one at a time and run the cancellation tests. Each removal must
  fail exactly its matching test. Restore each line after.
- [ ] **Step 8: Commit** both files (explicit paths).

### Task 3: Gates

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-features --all-targets -- -D warnings`
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`
- [ ] `cargo test -p provider-stream-conformance --all-features` (or the
  package name in `tests/provider-stream-conformance/Cargo.toml`); expected
  unchanged.
- [ ] `git status --short` shows no stray file.
