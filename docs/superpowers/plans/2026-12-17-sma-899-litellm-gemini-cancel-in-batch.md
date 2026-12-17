# SMA-899 cancel check inside a batch: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The LiteLLM and Gemini streams give no item after a cancel, also inside one batch.

**Architecture:** Add `if cancel.is_cancelled() { return; }` as the first
statement of each `for` loop that yields translator output, in both
`model.rs` files. Prove each LiteLLM check with a crate-level test, and the
Gemini `consume` check with a crate-level test plus the conformance suite,
after the gemini `KNOWN_GAPS` row goes.

**Tech Stack:** Rust, `async-stream`, `tokio`, `wiremock`, `futures-util`.

**Spec:** `docs/superpowers/specs/2026-12-17-sma-899-litellm-gemini-cancel-in-batch-design.md`

## Global Constraints

- Commit and PR scope: `fix(providers): SMA-899 …` for code, `test(providers)`
  for test-only commits. Not `providers-litellm` or `providers-gemini`.
- No hand version bump. No translator change. No core change (SMA-959).
- Each check has this comment above it:
  `// No item after cancellation, also inside one batch (SMA-899).`
- Each hand-made wire body has a provenance header (CONTRIBUTING.md,
  "Wire-format fixtures") with the sources that the spec names.
- No new `tracing` macro. (Each one needs a `target:`.)
- Work synchronously, in the foreground. Do not end a step until its command
  has a terminal status.
- Do not run `git checkout`, `git switch`, `git reset`, `git stash` or any
  command that moves HEAD or the branch. Work only in the worktree
  `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-899`.

## Review Focus

1. A name-only body where the name is released in `consume`: the cancel test
   then passes with no fix. Pinned by the `Usage`-before-name assertion and the
   exact-sequence control (Task 1).
2. A test 3 body that keeps a `[DONE]` line by mistake: it never reaches the
   `None` arm. Pinned by the per-line mutation check (Task 1, Step 6).
3. A gemini `CancelOnItem` failure with another violation after the fix: stop
   and report, no new row (Task 2, Step 6).
4. An `Err` item that is the sole item of a Gemini batch: still yielded when no
   cancel fired. Covered by the existing `gemini_streaming.rs` error tests,
   which must stay green (Task 2, Step 5).
5. An uncancelled stream: it still gives every item and exactly one `Finish`.
   Covered by the control tests and the existing `streaming.rs` suites.

---

### Task 1: LiteLLM — cancel check in the three batch loops

**Files:**
- Modify: `crates/paigasus-helikon-providers-litellm/src/model.rs` (the three
  `for ev in …` loops in the stream loop, near lines 164, 173, 208)
- Modify: `crates/paigasus-helikon-providers-litellm/tests/cancellation.rs`

**Interfaces:**
- Consumes: `LiteLlmModel::chat("prod-fast").base_url(uri).build()`, `Model::invoke(req, cancel)`.
- Produces: nothing that Task 2 uses.

- [ ] **Step 1: Update the module doc and add the bodies and tests**

Replace the module doc (lines 1-5). The new doc says: the first test cancels
before the response; the SMA-899 tests cancel from the consumer side when a
given item arrives, so they cut a batch with no timing dependence.

Add a `serve(body: &'static str) -> MockServer` helper (POST, 200,
`set_body_raw(body, "text/event-stream")`) and a `request() -> ModelRequest`
helper with one user message `"hi"`.

Add three `const` bodies, each with a provenance comment per the spec
("Provenance of the LiteLLM bodies"). Envelope: `"id":"x"`, `"created":1`,
`"model":"prod-fast"`, `"object":"chat.completion.chunk"`.

- `CONTENT_AND_USAGE_BODY`: one chunk with
  `"choices":[{"index":0,"delta":{"content":"hi"}}]` and
  `"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}`, then
  `data: [DONE]`.
- `NAME_ONLY_DONE_BODY`: (a) a chunk with
  `"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"get_current_time"}}]}`
  — no `arguments` key; (b) a chunk with `"delta":{}` and
  `"finish_reason":"tool_calls"`; (c) a chunk with
  `"choices":[{"index":0,"delta":{}}]` and the usage object above;
  (d) `data: [DONE]`.
- `NAME_ONLY_EOF_BODY`: (a), (b), (c) of the body above, with no `[DONE]` line.

Tests (names fixed):

```rust
#[tokio::test]
async fn cancel_inside_one_chunk_yields_nothing_more()
// first item must be Ok(TokenDelta { text == "hi" }); cancel; s.next() is None.

#[tokio::test]
async fn cancel_on_name_flushed_at_done_yields_no_finish()
#[tokio::test]
async fn cancel_on_name_flushed_at_end_of_body_yields_no_finish()
// Both: loop over items. Usage → saw_usage = true. ToolCallDelta { name: Some(_), .. }
// → assert!(saw_usage, "the name must be flushed by finish(), after Usage");
//   saw_name = true; cancel; break. Finish → panic. Then assert!(saw_name)
//   and assert!(s.next().await.is_none()).
// Share the body of these two in one async helper that takes the body.

#[tokio::test]
async fn uncancelled_bodies_give_the_items_that_the_cancel_tests_cut()
// CONTENT_AND_USAGE_BODY → exactly [TokenDelta, Usage].
// NAME_ONLY_DONE_BODY and NAME_ONLY_EOF_BODY → exactly
//   [Usage, ToolCallDelta { name: Some(_), .. }, Finish { reason: FinishReason::ToolCalls }].
```

Model the tests on the SMA-894 tests in
`crates/paigasus-helikon-providers-openai/tests/cancellation.rs`.

- [ ] **Step 2: Run the tests on the old code**

Run: `cargo test -p paigasus-helikon-providers-litellm --test cancellation`
Expected: the control test passes. The three cancel tests FAIL: test 1 gets
`Some(Ok(Usage))`, tests 2 and 3 get `Some(Ok(Finish))`. If the control test
fails, stop: the body does not have the shape that the spec says. Report it.

- [ ] **Step 3: Add the three checks in `model.rs`**

Put the comment and `if cancel.is_cancelled() { return; }` as the first
statement in each of the three loops (`None` arm, `[DONE]` arm,
`translator.consume(chunk)`). Reformat the one-line loops to multi-line.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p paigasus-helikon-providers-litellm`
Expected: all PASS.

- [ ] **Step 5: Per-line mutation check**

Remove one check at a time, run
`cargo test -p paigasus-helikon-providers-litellm --test cancellation`, and
restore the check. Expected:
- `consume` check removed → only `cancel_inside_one_chunk_yields_nothing_more` fails;
- `[DONE]` check removed → only `cancel_on_name_flushed_at_done_yields_no_finish` fails;
- `None` check removed → only `cancel_on_name_flushed_at_end_of_body_yields_no_finish` fails.

Record the three results (test names and pass/fail) in the report. After the
last run, confirm with `git diff --stat` that `model.rs` has all three checks.

- [ ] **Step 6: Format, lint, commit**

Run: `cargo fmt --all` and
`cargo clippy -p paigasus-helikon-providers-litellm --all-features --all-targets -- -D warnings`
Expected: no diff after fmt is applied, no clippy warning.

```bash
git add crates/paigasus-helikon-providers-litellm/src/model.rs crates/paigasus-helikon-providers-litellm/tests/cancellation.rs
git commit -m "fix(providers): SMA-899 stop the litellm stream inside a batch on cancel"
```

---

### Task 2: Gemini — cancel check, crate test, conformance row

**Files:**
- Modify: `crates/paigasus-helikon-providers-gemini/src/model.rs` (the three
  `for ev in …` loops, near lines 149, 155, 177)
- Create: `crates/paigasus-helikon-providers-gemini/tests/cancellation.rs`
- Modify: `tests/provider-stream-conformance/src/declines.rs` (`KNOWN_GAPS`)
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (the comment
  on the gemini `Scenario::CancelOnItem` arm, near line 4803)

**Interfaces:**
- Consumes: `GeminiModel::developer("gemini-3.8-flash").api_key("k").base_url(uri).build()`.
- Produces: nothing.

- [ ] **Step 1: Write the Gemini crate test**

New file with a module doc that names SMA-899 and the consumer-side cancel.
It serves `include_str!("fixtures/parallel_signed.sse")` (CAPTURED, SMA-827;
the doc points to that file's header for provenance). Tests:

```rust
#[tokio::test]
async fn cancel_inside_one_chunk_yields_nothing_more()
// first item must be Ok(ToolCallDelta { name: Some(n), .. }) with n == "search";
// cancel; s.next() is None.

#[tokio::test]
async fn uncancelled_capture_gives_the_items_that_the_cancel_test_cuts()
// with no cancel, the first three items are exactly
// [ToolCallDelta, ProviderData, Usage].
```

- [ ] **Step 2: Run on the old code**

Run: `cargo test -p paigasus-helikon-providers-gemini --test cancellation`
Expected: the control passes; the cancel test FAILS with `Some(Ok(ProviderData { .. }))`.

- [ ] **Step 3: Add the three checks in `model.rs`**

Same comment and check as Task 1, first statement in each loop. In the
`consume` loop the check goes before `let is_err = ev.is_err();`.

- [ ] **Step 4: Remove the `KNOWN_GAPS` row and fix the comment**

`KNOWN_GAPS` becomes `&[]`. Keep its doc comment and type. In
`conformance.rs`, replace "The gemini loop has no cancel check in its batch
loop (SMA-899), so a known gap pins the result." with a sentence that says the
gemini loop checks the token before each batched yield (SMA-899), so the
scenario must pass with no followers.

- [ ] **Step 5: Run the tests**

Run: `cargo test -p paigasus-helikon-providers-gemini` and
`cargo test -p paigasus-helikon-provider-stream-conformance`
Expected: all PASS. If gemini `CancelOnItem` fails with any violation, STOP
and report. Do not add a row.

- [ ] **Step 6: Mutation check for the Gemini `consume` check**

Remove only the `consume` check. Run the two commands of Step 5. Expected:
`cancel_inside_one_chunk_yields_nothing_more` fails, and the conformance
`gemini::conforms` test fails with a report that names `EventAfterCancel` for
`CancelOnItem` (no row pins it now). Record both outputs (the relevant lines).
Restore the check and confirm with `git diff` that it is back.

The "before" state for the PR body is the removed `KNOWN_GAPS` row (it pinned
`EventAfterCancel` on the old code) plus this Step 6 output.

- [ ] **Step 7: Format, lint, commit**

Run: `cargo fmt --all` and
`cargo clippy -p paigasus-helikon-providers-gemini -p paigasus-helikon-provider-stream-conformance --all-features --all-targets -- -D warnings`
Expected: clean.

```bash
git add crates/paigasus-helikon-providers-gemini/src/model.rs crates/paigasus-helikon-providers-gemini/tests/cancellation.rs tests/provider-stream-conformance/src/declines.rs tests/provider-stream-conformance/tests/conformance.rs
git commit -m "fix(providers): SMA-899 stop the gemini stream inside a batch on cancel"
```

---

### Task 3: Full gates

- [ ] **Step 1: Run the CI gates that this change can affect**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-litellm -p paigasus-helikon-providers-gemini -p paigasus-helikon-provider-stream-conformance --all-features
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-litellm -p paigasus-helikon-providers-gemini --all-features --no-deps
bash scripts/check-book-sync.sh
npx markdownlint-cli2 docs/superpowers/specs/2026-12-17-sma-899-litellm-gemini-cancel-in-batch-design.md docs/superpowers/plans/2026-12-17-sma-899-litellm-gemini-cancel-in-batch.md
```

Expected: every command exits 0. markdownlint prints "Linting: 2 file(s)".
Also run the workspace lints package: `cargo test -p paigasus-helikon-workspace-lints`.
Expected: PASS.
