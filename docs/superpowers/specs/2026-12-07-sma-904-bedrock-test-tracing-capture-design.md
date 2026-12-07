# SMA-904: a process-global tracing capture for the bedrock tests

## Intent

The test `stream::tests::native_anchor_call_warns_once_and_still_emits_text`
in `paigasus-helikon-providers-bedrock` failed one time on the required
`test (windows-latest, stable)` leg (release PR #437, run 47665282683,
attempt 1). The captured log was empty. A re-run passed with no change.

The openai and litellm crates had the same defect (SMA-619). Their fix is a
crate-wide `test_tracing.rs`. This change applies the same fix to bedrock.

## Root cause

This text comes from the source of `tracing` 0.1.44 and `tracing-core`
0.1.36, the versions in `Cargo.lock`. It corrects the cause text in the
ticket and in the openai and litellm module docs, which say that any
unsubscribed first hit caches `Interest::never()`.

- Before any `Dispatch` exists, the global max level is `OFF`
  (`tracing-core/src/metadata.rs:245`). A `warn!` then does not register its
  callsite at all. So an unsubscribed first hit before the capture test does
  not cause the failure.
- The capture test calls `with_default`, which calls `Dispatch::new`.
  `Dispatch::new` registers the dispatcher and rebuilds the interest of every
  registered callsite (`tracing-core/src/dispatcher.rs:472-481`). It also
  raises the max level. So a cached `never` from before is repaired when the
  capture scope opens.
- The failure window is this: a sibling test on another thread reaches the
  callsite for the **first** time after the capture test's `Dispatch::new`
  and before the capture test reaches its `warn!`. Only one dispatcher is
  live, so the registration uses the `JustOne` rebuilder. That rebuilder asks
  the default dispatcher of the **sibling's** thread
  (`tracing-core/src/callsite.rs:316-320`, `544-566`). That default is the
  no-op dispatcher, so the callsite caches `Interest::never()`. The capture
  test's `warn!` is then skipped.
- The sibling in this crate is `native_text_then_blank_anchor_gives_no_braces`
  (`src/stream.rs`, about line 4007). It drives the native path into the
  anchor and reaches the same `warn!`.

## Goals

- No bedrock test uses `with_default` to capture logs for an assertion.
- A deterministic test proves the fix: it fails on every run with the old
  `with_default` capture and passes on every run with the new helper.
- The bedrock lib suite passes 200 unfiltered runs in a loop with no failure
  of a tracing test.

## Non-goals

- No change to production code. The `warn!` in `src/stream.rs` stays as it is.
- No change to `tests/live.rs`. Its `try_init` is in an `#[ignore]` live test,
  in a separate test binary, and no assertion reads its output.
- No shared test-support crate for the three provider crates. Each crate keeps
  its own copy, as openai and litellm do now.
- No change to the openai and litellm copies, and no audit of the scoped
  subscribers in `crates/paigasus-helikon-core/tests/workflow_tracing.rs` and
  `crates/paigasus-helikon/tests/otel_spans.rs`. A Linear follow-up covers
  both (see "Follow-up").

## Anti-goals

- Do not return `Interest::sometimes()` from the capture and call
  `rebuild_interest_cache()` in each test while a scoped subscriber is in
  use. SMA-619 measured that this only reduces the failure rate (35 in 200
  for litellm). A rebuild in every `start()` is allowed, because the
  subscriber is global there.
- Do not add a second `set_global_default` call in the crate. A process has
  one global default. A second call fails, and its test then asserts against
  an empty buffer.

## Current state (recon)

- One log capture exists in the crate: `run_anchor_captured` in
  `src/stream.rs`. It uses a `fmt` subscriber that writes to a shared
  `Capture` buffer inside `with_default`. Two tests use it:
  `native_anchor_call_warns_once_and_still_emits_text` and
  `forced_anchor_call_does_not_warn`.
- The ticket also names `src/translate/mod.rs`. That file has no capture. The
  grep hits there are a local variable named `cfg_with_default`.
- No lib test calls `set_global_default`, `try_init`, `init` or `set_default`.
- `consume` runs on the test thread, with no spawned thread and no runtime.
  So a thread-local buffer is sound for these tests.
- `tracing-subscriber` is already a dev-dependency through the workspace pin,
  with the `fmt` and `env-filter` features. `fmt` enables the `registry`
  feature, which the helper needs. No `Cargo.toml` change is necessary.
- Local baseline on the unfixed code (macOS, default `--test-threads`): 0
  failures in 200 unfiltered runs of the lib suite (602 tests passed in each
  run). So a loop alone cannot tell fixed code from unfixed code.

## Approaches

1. **Copy the litellm helper, with small hardening (chosen).** litellm's
   `test_tracing.rs` records WARN and above into a thread-local buffer, under
   one process-global subscriber that is installed one time and never
   removed. The ticket asks for this form. The bedrock tests need only WARN
   events. The hardening is listed in the design, step 1.
2. **Copy the openai helper.** It also records DEBUG events, for the SMA-893
   payload tests. Bedrock has no such test, so the extra API is unused code.
3. **Keep `with_default` and pre-register the callsite.** A registration
   still races the sibling's first registration. Rejected.

## Design

1. Add `crates/paigasus-helikon-providers-bedrock/src/test_tracing.rs`. It is
   the litellm helper with these differences:
   - The module docs give the root cause above, with the window, the sibling
     test, and the `tracing-core` version. They name SMA-904 and the CI run.
   - In `start()`, after the `call_once` and before the dispatcher assertion,
     call `tracing::callsite::rebuild_interest_cache()` on every call.
     Reason: a sibling that registers the callsite before the global install
     can store `never`. After the install, the default dispatcher of every
     thread is the capture, so each rebuild computes the correct interest. A
     stale store can only land between a test's own rebuild and its own
     `warn!`, at most at the start of the process, and the next `start()`
     repairs it. This is not the anti-goal: the subscriber is global, so a
     rebuild cannot compute `never` for an enabled level. The PR #451 review
     led the repo owner to choose a rebuild in every `start()` (2026-12-07).
     The docs record that the bedrock copy is different from the openai and
     litellm copies.
   - `start()` asserts that the default dispatcher on the calling thread is
     the capture (`tracing::dispatcher::get_default(|d| d.is::<Layered<WarnCapture,
     Registry>>())`). If the install is lost, every capture test fails, the
     negative test too.
   - `on_event` uses `CAPTURED.try_with` and ignores the error, so a WARN on a
     thread that is being torn down cannot panic.
   - The docs state the same-thread rule: a test must emit the asserted
     events on its own thread. An async test uses the default current-thread
     `#[tokio::test]`.
   - The module exposes `start()` and `captured()` as `pub(crate)`.
     `targets()` is left out if no test uses it, so no `dead_code` warning
     occurs.
2. Declare it in `src/lib.rs` as `#[cfg(test)] mod test_tracing;`, in
   alphabetical order with the other modules.
3. In `src/stream.rs`, remove the `Capture` writer and its `MakeWriter`
   implementation. `run_anchor_captured` calls `test_tracing::start()`, runs
   the events, and returns the text deltas and `test_tracing::captured()`.
4. The assertions keep their meaning. Each assertion message prints the
   captured vector.
   - Native path: exactly one WARN-or-above event. Its target is
     `paigasus::bedrock::stream`, and its fields contain
     `structured-output anchor`. The text deltas are unchanged.
   - Forced path: no WARN-or-above event. The text deltas are unchanged.
5. Add one regression test,
   `anchor_warn_is_captured_after_another_thread_registers_it`. It calls
   `test_tracing::start()`, drives the native anchor events on a
   `std::thread::spawn` thread and joins it, then drives the same events on
   the test thread. It asserts exactly one captured event on the test thread.
   When it runs alone (`--exact`), the spawned thread is the first to reach
   the callsite, which is the failure window from the root cause. In the full
   suite it still passes; it is then a normal check.

## Verification

All commands run from the worktree.

- **Deterministic proof (primary).** Run the new regression test alone:
  `<lib test binary> --exact stream::tests::anchor_warn_is_captured_after_another_thread_registers_it`.
  It passes. Then make a temporary copy of the test that uses the old
  `with_default` capture in place of `start()`, and run that copy alone with
  `--exact`. It must fail on every run (try 20 runs). Remove the copy. Record
  both results in the PR body.
- **Mutation checks.**
  - Remove the `warn!` in `src/stream.rs`. The native test and the regression
    test fail. The forced test passes.
  - Remove `self.native &&` from the condition of that `warn!`. The forced
    test fails.
  - Restore the code after each mutation.
- **Loop (secondary).** Build with
  `cargo test -p paigasus-helikon-providers-bedrock --lib --no-run`. Run the
  printed executable 200 times with **no filter** and the default
  `--test-threads`. The acceptance is zero failures of a tracing test.
- **Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace
  --all-features --all-targets -- -D warnings`, and `cargo test -p
  paigasus-helikon-providers-bedrock`.
- Only macOS runs locally. The single failure on Windows CI is the only
  Windows signal; the PR body says so.

## Release and documentation

- This is a test-only change. The mdBook and the crate README need no edit,
  because no public surface changes.
- The commit type is `test(providers)`. The `.versionrc` scope allowlist has
  no `providers-bedrock` scope; earlier bedrock commits also used
  `providers`. The spec commit uses `docs(spec)`. release-plz attributes bumps
  by file path, so the change to `src/` can still give the bedrock crate a
  patch bump and a facade cascade. That is harmless and needs no action.

## Follow-up

File one Linear issue in the `Paigasus Helikon` project:

- Correct the cause text in the openai and litellm `test_tracing.rs` docs,
  and consider the same install-time rebuild and dispatcher assertion there.
- Check whether `crates/paigasus-helikon-core/tests/workflow_tracing.rs` and
  `crates/paigasus-helikon/tests/otel_spans.rs` have the same window: a test
  in the same binary that first reaches an asserted callsite while a scoped
  capture is the only live dispatcher.

## Left to the builder

- The exact wording of the adapted module docs.
