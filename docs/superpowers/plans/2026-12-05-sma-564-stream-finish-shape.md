# SMA-564 stream translator `finish()` shape — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Apply one rule to the `finish()` return shape of the six stream translators, document the reason at each site, and log every drop of orphan `responses` argument deltas once.

**Architecture:** A flush that cannot fail returns `Vec<ModelEvent>`; a flush that can fail returns `Vec<Result<ModelEvent, ModelError>>`. Only Gemini changes its signature. The `responses` translator keeps no `finish()` and gets a `warn_unresolved_pending()` method that returns `()`.

**Tech Stack:** Rust 2024, `async-stream`, `tracing`, `wiremock` (dev).

**Spec:** `docs/superpowers/specs/2026-12-05-sma-564-stream-finish-shape-design.md`

## Global Constraints

- Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-564`. Do not run any git command that switches branches or moves `HEAD` other than `git commit`.
- Work synchronously, in the foreground. Do not end a step until each command has a terminal result.
- No provider's `ModelEvent` sequence changes. `tests/provider-stream-conformance` must stay green with no edit to it.
- In `crates/paigasus-helikon-providers-gemini/src/model.rs`, add or remove no line. The conformance suite cites its line numbers.
- Do not touch the `Some(Err(e))` arm or the cancel arm of the `responses` driver loop (SMA-892 changes them).
- Do not hand-bump any version or edit any `CHANGELOG.md`. release-plz does that.
- The new `warn!` records only the orphan count, never argument text.
- Before each commit: `cargo fmt --all` and `cargo clippy --workspace --all-features --all-targets -- -D warnings` must be clean.
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Stage explicit paths only; never `git add -A`.

## Review Focus

1. Orphans, then `response.incomplete`, then EOF: exactly one `warn!`, not two. (Task 2 test `incomplete_then_eof_warns_once`.)
2. Orphans, then `response.completed`, then EOF: exactly one `warn!`. (Task 2 test `completed_then_eof_warns_once`.)
3. Orphan deltas that `output_item.added` resolves later: no `warn!` at all. (Task 2 test `resolved_orphans_do_not_warn`.)
4. A truncated stream through the real driver (`invoke`, wiremock body that ends with no terminal event) gives exactly one `warn!` and the same events as before. (Task 2 test `truncated_stream_warns_about_orphans`.)
5. The `warn!` fields never contain the argument text. (Asserted in every Task 2 test that expects a `warn!`.)

---

### Task 1: Gemini `finish()` to `Vec<ModelEvent>`, and the shape doc comments

**Files:**
- Modify: `crates/paigasus-helikon-providers-gemini/src/stream.rs` (`finish` at about line 97, unit tests at about lines 213, 228, 261, 319, 347)
- Modify: `crates/paigasus-helikon-providers-gemini/src/model.rs:150` and `:156` (same-line edits only)
- Modify: `crates/paigasus-helikon-providers-gemini/src/translate/mod.rs:363`
- Modify (doc comments only): `crates/paigasus-helikon-providers-anthropic/src/stream.rs` (`finish`, about line 406-425), `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (`finish`, about line 510-527), `crates/paigasus-helikon-providers-openai/src/backend/chat.rs` (`finish`, about line 507-520), `crates/paigasus-helikon-providers-litellm/src/stream.rs` (`finish`, about line 730-740)

**Interfaces:**
- Produces: `pub(crate) fn finish(&mut self) -> Vec<ModelEvent>` on Gemini's `StreamTranslator`.

- [ ] **Step 1: Change the Gemini signature.** `finish` returns `Vec<ModelEvent>`; its non-empty exit becomes `vec![ModelEvent::Finish { reason: fr }]`. Remove `ModelError` from imports only if it becomes unused.

- [ ] **Step 2: Run the build to see every caller fail.**
Run: `cargo build -p paigasus-helikon-providers-gemini --all-targets 2>&1 | grep -E '^error' | head`
Expected: type errors at `model.rs:150`, `model.rs:156`, and in tests.

- [ ] **Step 3: Fix the callers.**
  - `model.rs:150` and `:156`: `yield ev;` becomes `yield Ok(ev);` on the same line. Confirm with `git diff --stat` that `model.rs` has the same number of insertions and deletions, and `git diff -U0 crates/paigasus-helikon-providers-gemini/src/model.rs` shows only lines 150 and 156.
  - `translate/mod.rs:363`: `events.extend(translator.finish());`
  - `stream.rs` tests: drop the `Ok(...)` wrapper from each `matches!` on `fin[0]`, for example `matches!(&fin[0], ModelEvent::Finish { reason: FinishReason::Stop })`. The `is_empty()` test needs no edit.

- [ ] **Step 4: Write the doc comments.** Each `finish()` doc comment gets a paragraph that states the shape and the reason, in this form:
  - Gemini, OpenAI Chat, LiteLLM: "Returns plain events, not `Result`s: this flush cannot fail. It only releases buffered state and the buffered stop reason. (SMA-564: a translator whose flush can fail returns `Vec<Result<ModelEvent, ModelError>>`.)" Adapt "buffered state" to what each flushes (Chat and LiteLLM: buffered tool names; Gemini: only the stop reason).
  - Anthropic: "Returns `Result`s because the flush can fail: a buffered `refusal` gives `Err(Refused)`, and a synthesized-output turn that also called a real tool gives `Err(Other)`. When an item is `Err`, it is the only item. The driver yields every item with no early return, so this keeps core's rule that only `Usage` follows an `Err`. (SMA-564.)"
  - Bedrock: the same form. The error is `Err(Other)` on a both-tools or wrong-tool violation in synthesized-output mode. Also state "when an item is `Err`, it is the only item".
  Check each claim against the function body before you write it.

- [ ] **Step 5: Run the affected tests and the conformance suite.**
Run: `cargo test -p paigasus-helikon-providers-gemini -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock -p paigasus-helikon-providers-litellm -p paigasus-helikon-providers-openai --all-features && cargo test -p paigasus-helikon-provider-stream-conformance --all-features`
Expected: all pass. `git status --short tests/` shows nothing.

- [ ] **Step 6: Docs gate for the touched crates.**
Run: `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`
Expected: no warnings. (Private intra-doc links from a `pub` item fail this gate; use prose for links to private items.)

- [ ] **Step 7: Commit.**
```bash
git add crates/paigasus-helikon-providers-gemini/src/stream.rs crates/paigasus-helikon-providers-gemini/src/model.rs crates/paigasus-helikon-providers-gemini/src/translate/mod.rs crates/paigasus-helikon-providers-anthropic/src/stream.rs crates/paigasus-helikon-providers-bedrock/src/stream.rs crates/paigasus-helikon-providers-openai/src/backend/chat.rs crates/paigasus-helikon-providers-litellm/src/stream.rs
git commit -m "refactor(providers): SMA-564 give finish() one shape rule across the stream translators"
```

---

### Task 2: `responses` — log every drop of orphan argument deltas once

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (struct doc on `ResponsesTranslator`; new method; `ResponseCompleted` arm about line 655-675; `ResponseIncomplete` arm about line 680; driver `None => return` at line 71; tests module)

**Interfaces:**
- Produces: `pub(crate) fn warn_unresolved_pending(&mut self)` on `ResponsesTranslator`. Logs at most one `warn!` with target `"paigasus::openai::responses"` and field `orphans = <count>`, then clears `pending_args`. Does nothing when `pending_args` is empty.
- Consumes: `crate::test_tracing::{start, captured}` in tests; the existing test helpers `delta_event(item_id, delta)`, `added_event(item_id, call_id, name)` and `completed_event(output_json)`.

- [ ] **Step 1: Write the failing unit tests** in the `tests` module of `responses.rs`. Add one helper, `incomplete_event()`, that deserializes a `response.incomplete` event (copy the JSON line from `tests/fixtures/responses_incomplete_length.txt`). Each test starts with `crate::test_tracing::start();` and filters `captured()` to target `"paigasus::openai::responses"`.
  - `completed_with_orphans_warns_once`: `delta_event("x","SECRET")`, then `completed_event("[]")`. Exactly one captured warn; its fields contain `orphans=1`; fields do not contain `SECRET`.
  - `completed_then_eof_warns_once`: as above, then `t.warn_unresolved_pending()`. Still exactly one warn.
  - `incomplete_then_eof_warns_once`: `delta_event("x","SECRET")`, `incomplete_event()`, then `t.warn_unresolved_pending()`. Exactly one warn with `orphans=1`, no `SECRET`. The events from `incomplete_event()` are the same as without the delta (`Usage`, then `Finish { reason: Length }`).
  - `eof_with_orphans_warns_once`: `delta_event("x","SECRET")`, then `t.warn_unresolved_pending()` twice. Exactly one warn.
  - `resolved_orphans_do_not_warn`: `delta_event("x","a")`, `added_event("x","c1","fn")`, `completed_event("[]")`, `t.warn_unresolved_pending()`. No warn.
  - `no_orphans_no_warn`: `completed_event("[]")`, then `t.warn_unresolved_pending()`. No warn.

- [ ] **Step 2: Run them to see them fail.**
Run: `cargo test -p paigasus-helikon-providers-openai --lib responses -- orphans warns_once no_warn`
Expected: compile error, `warn_unresolved_pending` not found.

- [ ] **Step 3: Implement.**
  - Add `warn_unresolved_pending(&mut self)` as in Interfaces. Message: "argument deltas for item_ids that never resolved were dropped; they are not emitted". Fields: `orphans = self.pending_args.len()` only.
  - `ResponseCompleted` arm: replace the inline `if !self.pending_args.is_empty() { warn!(...) }` block with `self.warn_unresolved_pending();` at the same position (after the `emit_call_if_unseen` sweep).
  - `ResponseIncomplete` arm: call `self.warn_unresolved_pending();` before `terminal_events`.
  - Update the `pending_args` field doc: "Buffers still unresolved at a terminal event or at the end of the stream are logged once by `warn_unresolved_pending` and dropped."

- [ ] **Step 4: Run the unit tests.**
Run: `cargo test -p paigasus-helikon-providers-openai --lib responses`
Expected: all pass, including the existing `empty_orphan_delta_does_not_create_ghost_pending_entry`.

- [ ] **Step 5: Write the failing driver test** `truncated_stream_warns_about_orphans` in the same `tests` module (`#[tokio::test]` with the default current-thread runtime, so the thread-local capture sees the warn). Start a `wiremock::MockServer`, serve a `text/event-stream` body that has `response.created`, one `response.function_call_arguments.delta` for an unregistered `item_id` with delta `SECRET`, and then ends (no terminal event). Build the model as `tests/responses_streaming.rs` does (`OpenAiModel::responses(..).base_url(server.uri())...build()`), call `crate::backend::responses::invoke`, and collect the stream. Assert: no item is `Err`, no item is `Finish`, and exactly one captured warn with `orphans=1` and no `SECRET`.

- [ ] **Step 6: Run it to see it fail.**
Run: `cargo test -p paigasus-helikon-providers-openai --lib truncated_stream_warns_about_orphans`
Expected: FAIL, zero warns captured.

- [ ] **Step 7: Wire the driver.** Change `None => return,` to `None => { translator.warn_unresolved_pending(); return; }`. Touch nothing else in the loop.

- [ ] **Step 8: Write the type doc comment** on `ResponsesTranslator`: why it has no `finish()`, with the two reasons from the spec (Goals, the `ResponsesTranslator` item), and that a stream with no terminal event is a truncation with no `Finish`. It must agree with the "Why this subject declines four scenarios" block in `tests/provider-stream-conformance/tests/conformance.rs`. Do not describe the terminal guard (SMA-892).

- [ ] **Step 9: Run the crate tests and the conformance suite.**
Run: `cargo test -p paigasus-helikon-providers-openai --all-features && cargo test -p paigasus-helikon-provider-stream-conformance --all-features`
Expected: all pass. `git status --short tests/` shows nothing.

- [ ] **Step 10: Commit.**
```bash
git add crates/paigasus-helikon-providers-openai/src/backend/responses.rs
git commit -m "fix(providers-openai): SMA-564 log every drop of orphan responses argument deltas once"
```

---

### Task 3: Full gate run

**Files:** none (verification only).

- [ ] **Step 1: Run every local CI gate from `CLAUDE.md`.**
Run, in order: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`, `bash scripts/check-breaking-cascade.sh`.
Expected: each exits 0. Report the exact exit code of each command, not through a pipe.

- [ ] **Step 2: Check the diff against the spec.**
Run: `git diff origin/main --stat` and `git diff -U0 origin/main -- crates/paigasus-helikon-providers-gemini/src/model.rs`.
Expected: only the files of Tasks 1 and 2 plus the spec and this plan; `model.rs` shows exactly two changed lines (150, 156); no file under `tests/` and no `CHANGELOG.md` or `Cargo.toml` changed.
