# SMA-904 bedrock test tracing capture Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the per-test `with_default` log capture in the bedrock crate with one process-global capture, so the anchor `warn!` test cannot lose its event to a thread race.

**Architecture:** A `#[cfg(test)]` module `test_tracing` in the bedrock crate installs one global `tracing` subscriber (a `Registry` with one capture `Layer`) one time, and never removes it. Each thread has its own buffer. The two anchor tests in `src/stream.rs` use it, and one new regression test forces the race window.

**Tech Stack:** Rust, `tracing` 0.1.44, `tracing-core` 0.1.36, `tracing-subscriber` 0.3 (dev-dependency, already present).

**Spec:** `docs/superpowers/specs/2026-12-07-sma-904-bedrock-test-tracing-capture-design.md`

## Global Constraints

- No change to production code. The `warn!` in `src/stream.rs` (about line 341) stays as it is.
- No `Cargo.toml` change. `tracing-subscriber = { workspace = true }` is already a bedrock dev-dependency.
- Exactly one `set_global_default` call in the crate, inside `test_tracing::start()`.
- Do not return `Interest::sometimes()` and do not call `rebuild_interest_cache()` in a test body. `start()` calls it on every call, after the install `call_once` and before the dispatcher assertion.
- Commit scope is `providers` (`providers-bedrock` is not in `.versionrc`). Commit type for code is `test`.
- Work synchronously in the foreground. Do not end a step while a cargo command still runs.
- Git: no `checkout`, `switch`, `reset`, `rebase`, `stash` or branch moves. Work only in `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-904`. Use `git add` with explicit paths only.
- Commits are signed through 1Password. If a commit fails with "failed to fill whole buffer", stop and report; do not bypass signing.

## Review Focus

- A lost global install: the forced-path test (a negative assertion) must not pass when the capture is not installed. Pinned by the dispatcher assertion in `start()` (Task 1, step 3) and the mutation in Task 2.
- A warning emitted on a thread other than the test thread: it goes to that thread's buffer. Pinned by the regression test in Task 1, which also asserts that the spawned thread's event does not appear in the test thread's buffer.
- A WARN during thread teardown: `on_event` must not panic. Pinned by the use of `try_with` (code review; no test can create the teardown order without code in the crate that warns at teardown).
- A filtered loop that excludes the sibling test: Task 2 runs the loop with no filter.
- A future `debug!`/`info!` near the anchor: `captured()` returns WARN and above only, so it does not change the counts.

---

### Task 1: The global capture helper and the migrated anchor tests

**Files:**
- Create: `crates/paigasus-helikon-providers-bedrock/src/test_tracing.rs`
- Modify: `crates/paigasus-helikon-providers-bedrock/src/lib.rs:67-68` (add the module declaration between `mod stream;` and `mod translate;`)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs:1973-2047` (the `Capture` writer, `run_anchor_captured`, and the two anchor tests)
- Reference (read, do not change): `crates/paigasus-helikon-providers-litellm/src/test_tracing.rs`

**Interfaces:**
- Produces, in `test_tracing` (all `pub(crate)`, `#[cfg(test)]` through the module declaration):
  - `fn start()` — installs the capture one time per process, asserts it is the active dispatcher on the calling thread, clears this thread's buffer.
  - `fn captured() -> Vec<(String, String)>` — `(target, rendered fields)` of every WARN-or-above event on this thread since `start()`.
- Produces, in `stream::tests`:
  - `fn drive_anchor(native: bool) -> Vec<String>` — runs the six anchor events through a new `StreamTranslator::new(true)` (with `.native(true)` when `native`) and returns the `TokenDelta` texts. No capture logic.
  - `fn run_anchor_captured(native: bool) -> (Vec<String>, Vec<(String, String)>)` — `test_tracing::start()`, then `drive_anchor(native)`, then `test_tracing::captured()`.

- [ ] **Step 1: Write the regression test (it does not compile yet)**

In `stream::tests`, add:

```rust
/// SMA-904: another thread reaches the anchor `warn!` first. With a scoped
/// `with_default` capture this cached `Interest::never()` and the test
/// thread captured nothing. Run alone with `--exact` to force that order.
#[test]
fn anchor_warn_is_captured_after_another_thread_registers_it() {
    test_tracing::start();
    let other = std::thread::spawn(|| drive_anchor(true)).join().unwrap();
    assert_eq!(other, vec!["{\"answer\":", "42}"]);
    let texts = drive_anchor(true);
    let events = test_tracing::captured();
    assert_eq!(texts, vec!["{\"answer\":", "42}"]);
    assert_eq!(events.len(), 1, "captured: {events:?}");
    assert_eq!(events[0].0, "paigasus::bedrock::stream", "captured: {events:?}");
    assert!(events[0].1.contains("structured-output anchor"), "captured: {events:?}");
}
```

Also change the two anchor tests to the new return type:

```rust
#[test]
fn native_anchor_call_warns_once_and_still_emits_text() {
    let (texts, events) = run_anchor_captured(true);
    assert_eq!(texts, vec!["{\"answer\":", "42}"]);
    assert_eq!(events.len(), 1, "captured: {events:?}");
    assert_eq!(events[0].0, "paigasus::bedrock::stream", "captured: {events:?}");
    assert!(events[0].1.contains("structured-output anchor"), "captured: {events:?}");
}

#[test]
fn forced_anchor_call_does_not_warn() {
    let (texts, events) = run_anchor_captured(false);
    assert_eq!(texts, vec!["{\"answer\":", "42}"]);
    assert!(events.is_empty(), "captured: {events:?}");
}
```

Keep the existing doc comments of the two tests.

- [ ] **Step 2: Confirm it does not compile**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib --no-run`
Expected: FAIL with unresolved `test_tracing` and `drive_anchor`.

- [ ] **Step 3: Create `src/test_tracing.rs`**

Start from the litellm file (same `thread_local!` buffer of `(String, String)`, `FieldSink`, `WarnCapture` layer that is enabled for WARN and above, `static INSTALL: Once`). The differences:

- `on_event` pushes with `CAPTURED.try_with(..)` and ignores the `Err` (thread teardown).
- In `start()`, after the `INSTALL.call_once` block and before the dispatcher assertion, call `tracing::callsite::rebuild_interest_cache();` on every call.
- After the `call_once`, `start()` asserts:

  ```rust
  assert!(
      tracing::dispatcher::get_default(|d| d.is::<Layered<WarnCapture, Registry>>()),
      "test_tracing: the capture is not the active subscriber; another global default was installed first",
  );
  ```

  (`tracing_subscriber::layer::Layered`, `tracing_subscriber::Registry`.)
- No `targets()` function (no caller; avoids `dead_code`).
- Module docs, in the same plain style as the spec, cover: why one shared global (spec "Root cause", with the `tracing-core` 0.1.36 file:line references, the window, the sibling test `native_text_then_blank_anchor_gives_no_braces`, SMA-904, CI run 47665282683); why the install-time rebuild, and that a window of nanoseconds one time per process remains; that this copy is different from the openai and litellm copies; why only one global per crate; the same-thread rule (assert only on events emitted on the test thread; use the default current-thread `#[tokio::test]`); that the dispatcher assertion makes a negative test fail when the install is lost.

- [ ] **Step 4: Declare the module and rewrite the capture helpers**

In `src/lib.rs`, add `#[cfg(test)]` + `mod test_tracing;` after `mod stream;`. In `src/stream.rs` tests, delete `Capture`, its `std::io::Write` impl and its `MakeWriter` impl. Split `run_anchor_captured` into `drive_anchor` and the new `run_anchor_captured` per the Interfaces block. Add `use crate::test_tracing;` to the tests module if it is not reachable as `crate::test_tracing` in the calls.

- [ ] **Step 5: Run the three tests**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib anchor`
Expected: PASS, including `anchor_warn_is_captured_after_another_thread_registers_it`, `native_anchor_call_warns_once_and_still_emits_text`, `forced_anchor_call_does_not_warn`.

- [ ] **Step 6: Run the regression test alone, 20 times**

Run (zsh): `BIN=$(cargo test -p paigasus-helikon-providers-bedrock --lib --no-run 2>&1 | sed -n 's/.*(\(target[^)]*\)).*/\1/p'); for i in $(seq 1 20); do $BIN --exact stream::tests::anchor_warn_is_captured_after_another_thread_registers_it -q || echo FAIL; done`
Expected: no `FAIL` line.

- [ ] **Step 7: Prove the old capture fails this test shape**

Add a temporary test `tmp_old_capture_shape` in `stream::tests` that builds the old subscriber (`tracing_subscriber::fmt().with_writer(<a Vec<u8> buffer behind Arc<Mutex<_>>>).with_ansi(false).finish()`), and inside `tracing::subscriber::with_default(sub, || { std::thread::spawn(|| drive_anchor(true)).join().unwrap(); drive_anchor(true) })` drives the events, then asserts the buffer contains `WARN` once. Run it alone 20 times as in step 6.
Expected: it FAILS on every run (empty buffer). Record the count (for example `20/20 failed`) in the task report. Then delete the temporary test completely and rebuild.

- [ ] **Step 8: Format, lint, full crate test**

Run: `cargo fmt --all && cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings && cargo test -p paigasus-helikon-providers-bedrock`
Expected: no diff left by fmt after a second `cargo fmt --all -- --check`, no clippy warning, all tests pass (the live tests stay ignored).

- [ ] **Step 9: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/src/test_tracing.rs crates/paigasus-helikon-providers-bedrock/src/lib.rs crates/paigasus-helikon-providers-bedrock/src/stream.rs
git commit -m "test(providers): SMA-904 capture the bedrock anchor warn with one process-global subscriber

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 2: Mutation checks, the 200-run loop, and the full gates

**Files:**
- Temporary only: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (the `warn!` condition at about line 340). Restore it after each mutation; `git diff` must be empty at the end of the task.

**Interfaces:**
- Consumes: the tests from Task 1. Produces no code.

- [ ] **Step 1: Mutation A — remove the `warn!`**

Delete the `tracing::warn!(...)` call inside `if self.native && self.synthesized_block_index.is_none() { .. }`. Run `cargo test -p paigasus-helikon-providers-bedrock --lib anchor`.
Expected: `native_anchor_call_warns_once_and_still_emits_text` and `anchor_warn_is_captured_after_another_thread_registers_it` FAIL; `forced_anchor_call_does_not_warn` PASSES. Restore the code by undoing the edit by hand (no `git checkout`), then confirm that `git diff --stat` is empty.

- [ ] **Step 2: Mutation B — warn on the forced path too**

Change the condition to `if self.synthesized_block_index.is_none()` (remove `self.native &&`). Run the same command.
Expected: `forced_anchor_call_does_not_warn` FAILS. Undo the edit; `git diff --stat` is empty.

- [ ] **Step 3: The 200-run loop, no filter**

Run (zsh): `BIN=$(cargo test -p paigasus-helikon-providers-bedrock --lib --no-run 2>&1 | sed -n 's/.*(\(target[^)]*\)).*/\1/p'); BIN="$PWD/$BIN"; cd crates/paigasus-helikon-providers-bedrock || exit 1; fails=0; for i in $(seq 1 200); do $BIN -q > /dev/null 2>&1 || fails=$((fails+1)); done; echo "failures: $fails / 200"`
Expected: `failures: 0 / 200`. Use no test-name filter. If any run fails, rerun that run with output and report the failing test names.

- [ ] **Step 4: The full CI gate set for this change**

Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-features --all-targets -- -D warnings && RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --all-features --no-deps`
Expected: all pass.

- [ ] **Step 5: Report**

Report: the step 7 count from Task 1, the mutation results, the loop count, and the gate results. No commit (no file changed).
