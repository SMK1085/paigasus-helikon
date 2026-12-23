# SMA-1020 Cut Model Turn on Temporal: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Temporal model activity that is cancelled before `Finish` returns a retryable failure, not an empty or cut turn.

**Architecture:** `call_model_inner` reads the cancel token and returns a crate-private `CallModelError`. `TypedRuntime::call_model` maps `Interrupted` to a retryable `ApplicationFailure`. The workflow code does not change.

**Tech Stack:** Rust, `temporalio-sdk` / `-client` / `-common` 1.0, tokio, the `temporal` CLI dev server.

**Spec:** `docs/superpowers/specs/2026-12-23-sma-1020-cut-model-turn-temporal-design.md`

## Global Constraints

- Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-1020`. Do not run git commands that move HEAD or a branch. Do not use `git add -A` or `git stash`.
- Run long cargo commands in the foreground. Do not end before they finish.
- No public API change. Do not add a variant to `ErrorKindPayload`.
- No change to `src/workflow.rs` or `src/driver.rs`. No version bump and no CHANGELOG edit.
- Failure type name, exact: `ModelCallInterrupted`. `non_retryable: false`. Category `Benign`.
- Each `tracing` macro has an explicit `target:`. For this file: `paigasus::runtime_temporal::activities`.
- Comments and documentation use Simplified Technical English: short sentences, active voice.
- Commit scope `runtime-temporal`, title `<type>(runtime-temporal): SMA-1020 <lowercase text>`, trailer `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

1. The token fired before `invoke` starts: retryable failure, no success. Test in Task 2.
2. An operator **pauses** and then unpauses the activity: the run ends with the full reply. Live test in Task 1.
3. A reset with `maximum_attempts: 1`: the run fails with a clear message and never returns cut text. Live test in Task 1.
4. A real model error with no cancel stays non-retryable (ADR-10). Test in Task 2.
5. `Finish` with broken tool arguments and then a cancel: a non-retryable failure, not a retry. Test in Task 2.

---

### Task 1: Reproduce the defect on a live server

**Files:**
- Modify: `crates/paigasus-helikon-runtime-temporal/tests/temporal_live.rs`

**Interfaces:**
- Produces: live tests that Task 2 must turn green: `reset_model_activity_reruns_the_turn`, `paused_model_activity_reruns_the_turn_after_unpause`, `reset_with_one_attempt_fails_the_run`.

- [ ] **Step 1: Add worker options.** Add `struct WorkerKnobs { tool_start_to_close: Duration, model_start_to_close: Duration, tool_max_attempts: u32, model_max_attempts: Option<u32>, heartbeat: Option<Duration> }` and `fn start_worker_with(addr, queue, agent, knobs: WorkerKnobs) -> WorkerHandle`. `start_worker` keeps its signature and calls it with `None` for both new fields. Set `.model_retry_policy(..)` and `.heartbeat_interval(..)` only when the option is `Some`.

- [ ] **Step 2: Add `CutThenReplyModel`** with `calls: Arc<AtomicU32>` and `entered_path: PathBuf`. Call 1 creates `entered_path`, gives `TokenDelta { text: "cut " }`, waits for `cancel.cancelled()`, and ends with no more items. Each later call gives `TokenDelta { text: "full reply" }` and `Finish { reason: FinishReason::Stop }`.

- [ ] **Step 3: Write the three tests.** Share one async helper that starts the worker and the run, waits for `entered_path`, and sends the operator request. Set `TemporalRunnerConfig::workflow_id` to a fresh uuid-based id, so that the requests can name the workflow. Send the requests through `Connection::workflow_service()` with `ResetActivityRequest`, `PauseActivityRequest` and `UnpauseActivityRequest`, selected by activity type or `match_all`. If a selector is not possible for a pause, get the activity id from `DescribeWorkflowExecution` (`pending_activities`).

  Values: heartbeat 5 s, `model_start_to_close` 60 s, test timeout 60 s.

  Assertions for `reset_model_activity_reruns_the_turn` (`model_max_attempts: None`):

```rust
let result = result.expect("the run completes");
assert_eq!(result.final_output, "full reply");
assert_eq!(calls.load(Ordering::SeqCst), 2);
// Read the history. This proves that no timeout started attempt 2.
assert_eq!(last_failure_type_of_model_activity(&client, &workflow_id).await.as_deref(),
           Some("ModelCallInterrupted"));
```

  `last_failure_type_of_model_activity` finds the `ActivityTaskStarted` event of the `call_model` activity (match its `scheduled_event_id` to the scheduled event) and returns the `type` of the `ApplicationFailureInfo` in `last_failure`.

  `paused_model_activity_reruns_the_turn_after_unpause`: pause, wait until the pending activity shows no running attempt, assert that `calls` is 1, unpause, then the same assertions as above.

  `reset_with_one_attempt_fails_the_run` (`model_max_attempts: Some(1)`):

```rust
let err = result.expect_err("a cut turn must not complete the run");
assert!(matches!(err, RunError::Agent(_)), "got {err:?}");
assert!(err.to_string().contains("cancelled before the turn was complete"), "got {err}");
assert_eq!(calls.load(Ordering::SeqCst), 1);
```

- [ ] **Step 4: Correct the workflow-cancel test.** `BlockUntilCancelModel` ends with no item after the cancel and creates a new `ended_path` file at that moment. `cancel_returns_cancelled_and_persists_partial` uses `start_worker_with` with heartbeat 5 s and `model_start_to_close` 60 s, and calls `wait_for_file(&ended_path, 30 s)` before `worker.stop()`. Its assertions stay.

- [ ] **Step 5: Run against a dev server on a free port.** Stop only the server that you started, by its process id.

```bash
temporal server start-dev --headless --port 7399 --http-port 0 --db-filename "$SCRATCH/temporal.db" &
TEMPORAL_TEST_SERVER=127.0.0.1:7399 HELIKON_REQUIRE_TEMPORAL=1 \
  cargo test -p paigasus-helikon-runtime-temporal --test temporal_live -- --test-threads=1 --nocapture
```

Expected: the three new tests FAIL. The run in the reset and pause tests returns `"cut "`, and the one-attempt run completes with `"cut "`. `cancel_returns_cancelled_and_persists_partial` and all other tests PASS. **If a new test fails in a different way, or passes, stop and report. Do not change the assertions to agree.** Record the output in the report.

- [ ] **Step 6: Format, lint and commit.**

```bash
cargo fmt --all && cargo clippy -p paigasus-helikon-runtime-temporal --all-targets -- -D warnings
git add crates/paigasus-helikon-runtime-temporal/tests/temporal_live.rs
git commit -m "test(runtime-temporal): SMA-1020 reproduce a cut model turn after an operator reset or pause"
```

---

### Task 2: Return a retryable failure for an interrupted model call

**Files:**
- Modify: `crates/paigasus-helikon-runtime-temporal/src/activities.rs`

**Interfaces:**
- Consumes: the live tests of Task 1.
- Produces: `pub(crate) enum CallModelError { Interrupted, Failed(ErrorKindPayload) }` (derive `Debug`); `call_model_inner(..) -> Result<ModelTurnResult, CallModelError>`; `const MODEL_CALL_INTERRUPTED_TYPE: &str = "ModelCallInterrupted"`; `fn call_model_error_to_activity_error(e: CallModelError) -> ActivityError`.

- [ ] **Step 1: Write the failing tests against `TypedRuntime::call_model`.** Its signature does not change. Add a test model that takes a list of scripted items and an `Option<ModelError>` for `invoke`. It gives the items, fires a clone of the token itself at a set point, and then ends or gives a scripted `Err`. Add `fn runtime_with(model: Arc<dyn Model>) -> TypedRuntime<()>` and:

```rust
fn assert_interrupted(result: Result<ModelTurnResult, ActivityError>) {
    match result.expect_err("a cut turn must not be a success") {
        ActivityError::Application(app) => {
            assert!(!app.is_non_retryable());
            assert_eq!(app.type_name(), Some("ModelCallInterrupted"));
            assert_eq!(app.category(), ApplicationErrorCategory::Benign);
            assert!(app.source_error().to_string()
                .contains("cancelled before the turn was complete"));
        }
        other => panic!("expected ActivityError::Application, got {other:?}"),
    }
}
```

| Test name | Script | Assertion |
|---|---|---|
| `call_model_cancel_before_any_item_is_interrupted` | cancel, end | `assert_interrupted` |
| `call_model_cancel_before_invoke_is_interrupted` | token fired before the call; the model gives an empty stream | `assert_interrupted` |
| `call_model_cancel_after_text_is_interrupted` | text, cancel, end | `assert_interrupted` |
| `call_model_cancel_after_partial_tool_call_is_interrupted` | `ToolCallDelta` with args `{"a":`, cancel, end | `assert_interrupted` |
| `call_model_invoke_error_after_cancel_is_interrupted` | cancel, `invoke` gives `Err(Unavailable)` | `assert_interrupted` |
| `call_model_stream_error_after_cancel_is_interrupted` | text, cancel, `Err(Transport("boom"))` | `assert_interrupted` |
| `call_model_finish_before_cancel_is_a_success` | text `"hello"`, `Finish(Stop)`, cancel, end | `Ok`; one item with text `"hello"`; `FinishReason::Stop` |
| `call_model_broken_args_with_finish_and_cancel_is_non_retryable` | `ToolCallDelta` with args `{"a":`, `Finish(ToolCalls)`, cancel, end | `Application`, `is_non_retryable()` is true |
| `call_model_error_without_cancel_is_non_retryable` | `Err(Transport("boom"))`, no cancel | `Application`, `is_non_retryable()` is true |

- [ ] **Step 2: Run them before the change.**

Run: `cargo test -p paigasus-helikon-runtime-temporal --lib call_model_`
Expected: the six `assert_interrupted` tests FAIL. The last three tests and the existing `call_model_inner_*` tests PASS.

- [ ] **Step 3: Implement.** Keep a clone of the token in `call_model_inner`. The rule: token fired and `Finish` not seen gives `Interrupted`, for an `invoke` error, a stream error, and the end of the stream (check before `acc.finish()`). All other results are as today, inside `Failed`. `TypedRuntime::call_model` maps through `call_model_error_to_activity_error`: `Failed(kind)` goes to `error_kind_to_activity_error` unchanged. `Interrupted` writes one `tracing::info!` line and builds the failure with `ApplicationFailure::builder(..)` and the message `the model call was cancelled before the turn was complete`. Import `ApplicationErrorCategory` from `temporalio_common`. If it is not public there, stop and report.

- [ ] **Step 4: Update the `call_model_inner` tests.** The two error tests match `CallModelError::Failed(ErrorKindPayload::Model { .. })`. Add `call_model_inner_cancel_with_no_items_is_interrupted` and `call_model_inner_cancel_with_some_items_is_interrupted`; each asserts `matches!(err, CallModelError::Interrupted)`.

- [ ] **Step 5: Correct the comments in this file.** The rustdoc of `call_model_inner` gives the rule and the reason for not using `ActivityError::Cancelled` (the server refuses it when no cancel was requested, and the SDK hides the reason). In `race_loop`, the wind-down comment says that a heartbeat timeout is "moot". Say instead that heartbeats stop, so a model that ends slowly after a pause or a reset can cause a heartbeat timeout.

- [ ] **Step 6: Run the unit tests and the live suite** (the command of Task 1, Step 5).

Expected: all unit tests PASS, and all live tests PASS, with the three new ones.

- [ ] **Step 7: Lint and commit.** The workspace-lints package checks the `tracing` target; find its name with `cargo metadata --no-deps --format-version 1` and run its tests.

```bash
cargo fmt --all && cargo clippy --workspace --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-runtime-temporal/src/activities.rs
git commit -m "fix(runtime-temporal): SMA-1020 retry a model call that was cancelled before its finish event"
```

---

### Task 3: Documentation

**Files:**
- Modify: `crates/paigasus-helikon-runtime-temporal/src/lib.rs` ("Crash-retry vs error-retry", "Heartbeats")
- Modify: `crates/paigasus-helikon-runtime-temporal/README.md` ("Retry Semantics")
- Modify: `docs/book/src/concepts/runtimes.md` ("Retry, heartbeats, and payload notes")

- [ ] **Step 1: State these facts in `src/lib.rs`.**
  - A model call that is cancelled before its `Finish` event fails with a retryable failure of type `ModelCallInterrupted`. Temporal runs it again under `model_retry_policy`.
  - This occurs when an operator pauses or resets the activity. An activity sees a pause or a reset only when `heartbeat_interval` is set.
  - A reset with `maximum_attempts: 1` fails the run. To stop the retry, put the type name in `RetryPolicyConfig::non_retryable_error_types`.
  - ADR-10 does not change: a model error is still non-retryable.

- [ ] **Step 2: Put a short form of the same facts in the README and in the book page.** One bullet in the README, two or three sentences in the book.

- [ ] **Step 3: Verify.**

```bash
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-runtime-temporal --all-features --no-deps
npx markdownlint-cli2 --no-globs crates/paigasus-helikon-runtime-temporal/README.md docs/book/src/concepts/runtimes.md
bash scripts/check-book-sync.sh
mdbook build docs/book
```

Expected: no errors. The markdownlint output must say `Linting: 2 files`.

- [ ] **Step 4: Commit.**

```bash
git add crates/paigasus-helikon-runtime-temporal/src/lib.rs crates/paigasus-helikon-runtime-temporal/README.md docs/book/src/concepts/runtimes.md
git commit -m "docs(runtime-temporal): SMA-1020 describe the retry of an interrupted model call"
```
