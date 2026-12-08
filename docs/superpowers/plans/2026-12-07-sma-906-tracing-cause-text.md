# SMA-906 Tracing Cause Text Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The three provider `test_tracing.rs` copies give the same, correct cause; openai and litellm get the bedrock hardening; a runbook records the mechanism and why core and facade have no window.

**Architecture:** Test-only edits. Each provider crate keeps its own `#[cfg(test)] mod test_tracing`. The cause text is one shared block (below), copied word for word. The full mechanism lives in `docs/runbooks/tracing-test-capture.md`.

**Tech Stack:** Rust, `tracing` 0.1.44, `tracing-core` 0.1.36, `tracing-subscriber` 0.3.23.

**Spec:** `docs/superpowers/specs/2026-12-07-sma-906-tracing-cause-text-design.md`

## Global Constraints

- Worktree: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-906`. Use absolute worktree paths for every edit. Never run a git command that changes HEAD or the branch.
- Do not edit `crates/paigasus-helikon-core/tests/workflow_tracing.rs` or `crates/paigasus-helikon/tests/otel_spans.rs` (an edit there gives core a release and a workspace cascade).
- No library code, public API, mdBook or README change.
- Commit scopes: `test(providers)` for provider files, `docs(docs)` for the runbook, `docs(plan)` / `docs(specs)` for design files. `providers-litellm` and `runbooks` are not allowed scopes.
- Commit message form: `<type>(<scope>): SMA-906 <lowercase subject>`, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Write all prose (doc comments, runbook) in ASD-STE100 Simplified Technical English: short sentences, active voice, one idea per sentence.
- Run `cargo fmt --all` before each commit. Work in the foreground; do not background a cargo run.
- `git add` explicit paths only. Never `git add -A` (`.env` is not ignored).

## Shared cause block (exact copy)

Tasks 1–3 put this block, word for word, into each `test_tracing.rs` module
doc. `<LEVEL>` is `DEBUG` for openai and `WARN` for litellm and bedrock. The
crate history paragraph (`<HISTORY>`) is per crate and given in each task.

```rust
//! **Why one shared, process-global subscriber rather than a
//! `with_default` per test.** A callsite caches one `Interest` for the whole
//! process. A scoped `with_default` capture can lose a race against another
//! test thread. This is the cause, from `tracing` 0.1.44 and `tracing-core`
//! 0.1.36. The full mechanism is in `docs/runbooks/tracing-test-capture.md`.
//!
//! - Before any `Dispatch` exists, the global max level is `OFF`
//!   (`tracing-core/src/metadata.rs:245`). A `warn!` then does not register
//!   its callsite. In that state, an unsubscribed first hit is not the cause.
//! - The first hit after that registers the callsite and computes its
//!   interest. If at most one dispatcher was live at the last
//!   `Dispatch::new`, the `JustOne` rebuilder asks the default dispatcher of
//!   the *calling* thread (`tracing-core/src/callsite.rs:544-549`,
//!   `561-566`). Otherwise the rebuilder asks every live registered
//!   dispatcher, and gives `never` if none is live (`callsite.rs:496-505`).
//! - So the callsite caches `Interest::never()` if the calling thread's own
//!   default is the no-op dispatcher under `JustOne`. The macro then skips
//!   the event on every thread.
//! - `Dispatch::new` rebuilds the interest of every registered callsite
//!   against every live dispatcher (`tracing-core/src/dispatcher.rs:472-481`,
//!   `callsite.rs:484-488`). This repairs an old `never`. It also raises the
//!   max level, and no later step lowers it (`callsite.rs:421`).
//! - The failure window for a scoped capture: the capture is the only live
//!   dispatcher, and a sibling test with no subscriber reaches the callsite
//!   for the first time. The sibling caches `never`, and the capture test
//!   then skips its own `warn!`.
//!
//! <HISTORY>
//!
//! The fix is to install the capture as the process-wide default before any
//! assertion runs, and to never remove it. Then every callsite registers
//! against a subscriber that enables <LEVEL>, and the cache stays correct.
//!
//! **Why `start` rebuilds the interest cache on every call.**
//! `set_global_default` calls `Dispatch::new` before it stores the global
//! (`tracing/src/subscriber.rs:42`, `tracing-core/src/dispatcher.rs:299-327`).
//! A sibling can register a callsite between the two. It then reads the
//! no-op default and caches `never`. `start()` rebuilds the interest cache on
//! every call. After the install, the default dispatcher of every thread is
//! the capture, so each rebuild computes the correct interest from any
//! thread. This repairs a callsite that a thread stored as `never` from a
//! computation made before the install. A test can still lose its own events
//! only if such a stale store lands between its own rebuild and its own
//! `warn!`. That can happen at most at the start of the process, and the next
//! `start()` repairs it.
//!
//! This is not the rejected SMA-619 approach. That approach rebuilt the cache
//! while each test used a scoped (thread-local) subscriber, and it only
//! reduced the litellm failures from 52 to 35 in 200 runs. A rebuild on a
//! thread with no capture computed `never` again. Here the subscriber is
//! global, so a rebuild from a normal test thread cannot compute `never` for
//! an enabled level. Two exceptions remain: a caller whose scoped default is
//! `Dispatch::none()`, and a re-entrant caller
//! (`tracing-core/src/dispatcher.rs:389-397`). No test in this crate does
//! either.
//!
//! **Why only one global per crate.** A process has one global default. A
//! second `set_global_default` fails, and its test then asserts against an
//! empty buffer. Every tracing test in this crate goes through [`start`].
//!
//! **The same-thread rule.** The buffer is thread-local. A test must emit the
//! events it asserts on its own thread. Events from a spawned thread are not
//! in the test's buffer. An async test must use the default current-thread
//! `#[tokio::test]`.
//!
//! **The dispatcher assertion.** [`start`] asserts that the capture is the
//! active dispatcher on the calling thread. If another global default was
//! installed first, every capture test fails. This includes a negative test,
//! which would otherwise pass against an empty buffer.
```

## Review Focus

- A negative test ("no warn") that passes with no capture installed: the assertion in `start()` must panic first. Proved by temporary proof (a), Task 5.
- A callsite cached as `never` before the install: the rebuild in `start()` must repair it. Proved by temporary proof (b), Task 5.
- A capture test run alone with `--exact` after another thread registers the callsite: pinned by the new regression tests (Tasks 1, 2).
- Drift between the three copies: Task 3 Step 3 diffs the shared block across the three files.
- An event emitted while a test thread shuts down: `try_with` must not panic (code-only; no test, matches bedrock).

---

### Task 1: openai capture hardening, cause text and regression test

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/test_tracing.rs`
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/chat.rs` (module `withheld_upgrade_warn`, ~line 1981)

**Interfaces:**
- Consumes: nothing.
- Produces: `pub(crate) fn start()` keeps its signature; it now panics if the capture is not active. `captured()`, `captured_with_debug()`, `targets()` unchanged.

- [ ] **Step 1: Write the regression test** in `withheld_upgrade_warn`, next to the existing test:

```rust
/// SMA-906: another thread reaches the withheld-upgrade `warn!` first. With
/// a scoped `with_default` capture this cached `Interest::never()` and the
/// test thread captured nothing. Run alone with `--exact` to force that order.
#[test]
fn withheld_upgrade_warn_is_captured_after_another_thread_registers_it() {
    test_tracing::start();
    std::thread::spawn(drive_withheld).join().unwrap();
    drive_withheld();
    let withheld: Vec<(String, String)> = test_tracing::captured()
        .into_iter()
        .filter(|(_, f)| f.contains("discarded_id="))
        .collect();
    assert_eq!(withheld.len(), 1, "captured: {withheld:?}");
    assert_eq!(withheld[0].0, "paigasus::openai::chat");
}
```

`drive_withheld()` is a private `fn` in the same module that builds a fresh `ChatTranslator` and drives the first two chunks of the existing test (`make_chunk(0, Some(""), Some("alpha"), Some("{}"))`, `make_chunk(0, Some("c1"), None, Some("[]"))`). The existing test may call it too, or stay as is.

- [ ] **Step 2: Run it alone.** Get the full test path with `cargo test -p paigasus-helikon-providers-openai --lib -- --list | grep withheld_upgrade_warn_is_captured`, then run `cargo test -p paigasus-helikon-providers-openai --lib -- --exact <full path>`. Expected: PASS already (the global capture exists). This is a regression guard, not a red test; record that.

- [ ] **Step 3: Harden `start()` and `on_event`** in `test_tracing.rs`, matching bedrock (`crates/paigasus-helikon-providers-bedrock/src/test_tracing.rs:111-133`):
  - after `INSTALL.call_once(...)`: `tracing::callsite::rebuild_interest_cache();`
  - then `assert!(tracing::dispatcher::get_default(|d| d.is::<Layered<WarnCapture, Registry>>()), "test_tracing: the capture is not the active subscriber; another global default was installed first");`
  - imports: `Layered` from `tracing_subscriber::layer`, `tracing_subscriber::Registry`.
  - `on_event`: `let _ = CAPTURED.try_with(|c| c.borrow_mut().push(...));` with the bedrock comment line.
  - Doc on `start()`: replace the "`set_global_default` is allowed to fail" paragraph with the bedrock `# Panics` section.

- [ ] **Step 4: Replace the module doc** from "**Why one shared, process-global subscriber**" to the end of the module doc with the shared cause block. Keep the SMA-893 DEBUG paragraph (lines 3–6) above it. `<LEVEL>` = `DEBUG`. `<HISTORY>`:

```rust
//! In this crate the capture test is
//! `withheld_upgrade_warn::a_withheld_upgrade_warns_once_naming_the_discarded_id`
//! (SMA-619). Its sibling is
//! `a_real_id_does_not_replace_a_blank_one_after_the_index_emitted`. It
//! reaches the same withheld-upgrade `warn!` with no capture. This copy never
//! failed under measurement. Its litellm twin failed 52 times in 200 runs of
//! that crate's lib suite and turned `test (macos-latest, stable)` red in CI.
//! Fewer tests reach this callsite with no capture here, so the capture test
//! wins the race more often. It is the same race.
```

Before you write it, read `a_real_id_does_not_replace_a_blank_one_after_the_index_emitted` (`backend/chat.rs` ~line 1855) and confirm that it reaches the withheld-upgrade `warn!` without `start()`. If it does not, name the test that does, or write "SMA-619 did not record the sibling".

- [ ] **Step 5: Run the crate's lib tests.** `cargo test -p paigasus-helikon-providers-openai --lib` → all pass. Then `cargo clippy -p paigasus-helikon-providers-openai --all-features --all-targets -- -D warnings` → clean.

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-openai/src/test_tracing.rs crates/paigasus-helikon-providers-openai/src/backend/chat.rs
git commit -m "test(providers): SMA-906 correct the openai capture cause and rebuild the interest cache in start"
```

### Task 2: litellm capture hardening, cause text and regression test

**Files:**
- Modify: `crates/paigasus-helikon-providers-litellm/src/test_tracing.rs`
- Modify: `crates/paigasus-helikon-providers-litellm/src/stream.rs` (module `withheld_upgrade_warn`, ~line 2554)

**Interfaces:**
- Consumes: the shared cause block; Task 1's `start()` shape.
- Produces: same `start()`, `captured()`, `targets()` signatures.

- [ ] **Step 1: Write the regression test** in `withheld_upgrade_warn`, the same as Task 1 Step 1, with the litellm fixture (the first two `tc_chunk(...)` of the existing test), the doc line "SMA-906", and target `"paigasus::litellm::stream"`.
- [ ] **Step 2: Run it** alone with `--exact` (path from `--list`). Expected: PASS; it is a guard.
- [ ] **Step 3: Harden `start()` and `on_event`** exactly as Task 1 Step 3.
- [ ] **Step 4: Replace the module doc** from "**Why one shared, process-global subscriber**" to the end with the shared cause block. Keep line 1 ("Crate-wide WARN-event capture ..."). `<LEVEL>` = `WARN`. `<HISTORY>`:

```rust
//! In this crate the capture test is
//! `withheld_upgrade_warn::a_withheld_upgrade_warns_once_naming_the_discarded_id`
//! in `stream.rs` (SMA-619). Its siblings are
//! `complete_args_on_both_deltas_fail_the_turn_when_withheld` and
//! `withheld_upgrades_make_parallel_blank_calls_fail_loudly`. They reach the
//! same withheld-upgrade `warn!` with no capture. With a scoped capture, the
//! test failed 52 times in 200 runs of this crate's lib suite and turned
//! `test (macos-latest, stable)` red in CI.
```

Confirm by reading that both siblings reach the warn without `start()`.
- [ ] **Step 5: Run** `cargo test -p paigasus-helikon-providers-litellm --lib` and clippy for the crate as in Task 1 Step 5.
- [ ] **Step 6: Commit** with `test(providers): SMA-906 correct the litellm capture cause and rebuild the interest cache in start`.

### Task 3: bedrock cause text in step

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/test_tracing.rs:3-64`

- [ ] **Step 1: Replace the module doc** from "**Why one shared, process-global subscriber**" to the end with the shared cause block. Keep line 1. `<LEVEL>` = `WARN`. `<HISTORY>`:

```rust
//! In this crate the sibling is
//! `native_text_then_blank_anchor_gives_no_braces`. It reaches the same
//! anchor `warn!` as the capture tests. This failed one time on the
//! `test (windows-latest, stable)` leg (CI run 47665282683). The captured
//! log was empty.
```

This removes the stale sentence "This copy is different from the openai and litellm copies ..." and the three too-broad sentences named in the spec.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-bedrock --lib` → pass.
- [ ] **Step 3: Check the three copies are in step.** For each pair of crates, extract the module doc from "**Why one shared" to the end of `//!` lines, drop the `<HISTORY>` paragraph and the `<LEVEL>` word, and `diff`. Expected: no difference. Put the command you used in the task report.
- [ ] **Step 4: Commit** with `test(providers): SMA-906 bring the bedrock capture cause in step with openai and litellm`.

### Task 4: runbook

**Files:**
- Create: `docs/runbooks/tracing-test-capture.md`

- [ ] **Step 1: Write the runbook** with these sections, content from the spec:
  1. `# Tracing test capture` and one paragraph: what the three `test_tracing.rs` modules are, and that this page holds the mechanism.
  2. `## The mechanism`: the spec's "Facts from the source" list with line numbers, and "The cause, in one rule".
  3. `## The two failure windows`: scoped capture; global capture during install.
  4. `## Why the provider crates use one global capture`: install once, rebuild in `start()`, the dispatcher assertion; why the SMA-619 rebuild failed and this one does not, with the two exceptions.
  5. `## Core and facade tracing tests have no window`: the spec's D3 finding for `workflow_tracing.rs` and `otel_spans.rs`, and the two changes that can open the window later.
  6. `## How to prove the hardening`: temporary proofs (a) and (b) from the spec's Verification section, with the warning that (b) poisons the cache and must not be committed.
  7. `## History`: SMA-619, SMA-904 (PR #451), SMA-906.
- [ ] **Step 2: Lint.** `npx markdownlint-cli2 docs/runbooks/tracing-test-capture.md` from the worktree root. Expected: "Linting: N files" with N ≥ 1 and "0 issues". If it lints 0 files (worktree under `.claude/`), copy the file to the scratchpad and lint it there with the repo config, and say so.
- [ ] **Step 3: Commit** with `docs(docs): SMA-906 add the tracing test capture runbook`.

### Task 5: verification, temporary proofs and ticket record (no commit of test code)

- [ ] **Step 1: Gates.** Run and record: `cargo fmt --all -- --check`; `cargo clippy --workspace --all-features --all-targets -- -D warnings`; `cargo test -p paigasus-helikon-core --test workflow_tracing`; `cargo test -p paigasus-helikon --all-features --test otel_spans`. All pass.
- [ ] **Step 2: Stress.** Build each lib test binary once (`cargo test -p <crate> --lib --no-run`), then run the binary 200 times, unfiltered, for openai and litellm. Count failures by exit status of each run, not through a pipe. Expected: 0 of 200 each.
- [ ] **Step 3: Proof (a), per crate.** Add a temporary test that calls `tracing::subscriber::set_global_default(tracing_subscriber::registry()).unwrap()` then `test_tracing::start()`. Run alone with `--exact`. Expected: panic with "the capture is not the active subscriber". Remove the test. `git diff` shows no residue.
- [ ] **Step 4: Proof (b), per crate.** Add a temporary test: `start()`; drive the withheld upgrade once (so the callsite is registered — the rebuild changes only registered callsites); on a spawned thread run `tracing::dispatcher::with_default(&tracing::Dispatch::none(), tracing::callsite::rebuild_interest_cache)` and join; `start()` again; drive the withheld upgrade; assert one captured `discarded_id=` warn. Run alone with `--exact`: PASS. Then remove the rebuild line from `start()`, run again: expect 0 captured (FAIL). Restore the line, remove the test. `git diff` shows no residue.
- [ ] **Step 5: Record.** Post a comment on Linear SMA-906 with the D3 finding (why core and facade have no window), a pointer to the runbook path, and the results of Steps 2–4. Copy the same results into the PR body later.
