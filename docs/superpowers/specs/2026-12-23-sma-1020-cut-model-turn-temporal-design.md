# SMA-1020: a cancelled model activity must not report a cut turn as a success

Status: approved on 2026-12-23.

## Intent

`call_model_inner` (`crates/paigasus-helikon-runtime-temporal/src/activities.rs`)
drains the model stream and then calls `acc.finish()`. `finish()` gives `Ok` for a
stream with no items, and for a text-only stream with no `Finish`. The
`Model::invoke` contract (SMA-959) says that a stream ends with no `Finish` and no
`Err` after a cancel. So a cancelled activity can report an empty or cut turn as a
success. If the workflow continues, it accepts that turn as the model's answer.

## Evidence

Read in the pinned sources: `temporalio-sdk` 1.0.0, `temporalio-sdk-core` 0.9.0, and
the Temporal server at v1.32.3 (local CLI) and v1.31.2 (CLI 1.8.2, used in CI). The
live tests below reproduced the defect on v1.32.3 before the fix. After a pause and
after a reset, the run completed with the cut text.

Core cancels an activity for six reasons:

| Reason | Trigger | Result reaches the server? | Can cause the defect today? |
|---|---|---|---|
| `Cancelled` | the workflow or the server asks for a cancel | yes | no: this workflow never cancels only the activity |
| `NotFound` | a heartbeat finds that the server dropped the attempt | no, core discards it | no |
| `TimedOut` | the local timer of core fires | no, core discards it | no |
| `WorkerShutdown` | a grace period ends | yes | no: this crate sets no grace period |
| `Paused` | an operator pauses the activity | yes | **yes** |
| `Reset` | an operator resets the activity | yes | **yes**, at attempt 1 |

So the defect needs two conditions: `heartbeat_interval` is set, and an operator pauses
or resets the running model activity. Heartbeats are off by default. In the default
configuration no path to the defect is known.

A reset sets the attempt counter to 1. If the running attempt is number 2 or later, its
token no longer agrees with the counter. The server then answers `NotFound`, and core
discards the result. The heartbeat timeout ends that attempt. This change cannot
improve that case.

Three facts decide the design:

1. **The SDK hides the reason.** `temporalio-sdk/src/lib.rs` matches
   `Variant::Cancel(_)` and only fires the token. `ActivityContext` has
   `is_cancelled()` and no reason.
2. **The server refuses `Cancelled` when nobody asked for a cancel.**
   `RespondActivityTaskCanceled` returns `ErrActivityTaskNotCancelRequested` if
   `ai.CancelRequested` is false. This is the case for `Paused` and `Reset`. Core only
   logs a warning. The attempt then stays open until a timeout ends it. The Python SDK
   avoids this: it reports a retryable `ApplicationError` for a pause and for a reset.
3. **A retryable failure is correct for each reason.**
   - `Paused`: `RetryActivity` keeps the activity and increments the attempt. It does
     this before it checks the attempt limit. A new attempt starts after the unpause.
   - `Reset`: a new attempt starts if the retry policy permits a second attempt.
   - `WorkerShutdown`: core itself changes `Cancelled` into a retryable failure.
   - Cancel requested: `RetryActivity` returns `RETRY_STATE_CANCEL_REQUESTED` and does
     not retry.

## Goals

- A model activity whose token fired before `Finish` never reports a success.
- After a pause or a reset at attempt 1, the attempt ends at once, and Temporal can run
  the model call again.
- A turn that gave `Finish` counts as before, also when the token fired later.
- A run whose full workflow is cancelled still ends as `RunError::Cancelled`.

## Non-goals

- `invoke_tool`. A cancelled tool call returns its outcome as data, so the model can see
  a false tool failure after a pause or a reset. That is a different contract.
  SMA-1021 tracks it.
- A text-only stream that ends with no `Finish` and **no** cancel. It stays a success,
  as in core.
- A grace period on the worker.
- Any change to `ErrorKindPayload`. It is a public exhaustive enum, so a new variant
  is a breaking change.

## Approaches

**A. Return a retryable application failure (chosen).** One result is correct for
each cancel reason. Cost: if a future workflow cancels only the activity, history
shows `ActivityTaskFailed` and not `ActivityTaskCanceled`. The workflow of this crate
never does that.

**B. Return `ActivityError::Cancelled` (the possible fix in the issue).** It has the
usual meaning in Temporal. But the server refuses it for a pause and a reset, so the
attempt hangs until the heartbeat timeout or `start_to_close`.

**C. Choose between A and B from the cancel reason.** This is the Python behavior. It
is not possible, because the Rust SDK does not give the reason to the activity.

## Design

### Classification

`call_model_inner` keeps a clone of the token. It returns a crate-private error:

```rust
pub(crate) enum CallModelError {
    /// The token fired before the turn gave `Finish`.
    Interrupted,
    /// The model call or the turn failed.
    Failed(ErrorKindPayload),
}
```

| Result of the model call | Token fired | `Finish` seen | Return value |
|---|---|---|---|
| `invoke` returns `Err` | no | - | `Failed(Model)`, as today |
| `invoke` returns `Err` | yes | - | `Interrupted` |
| stream gives `Err` | no | any | `Failed(Model)`, as today |
| stream gives `Err` | yes | no | `Interrupted` |
| stream gives `Err` | yes | yes | `Failed(Model)`, as today |
| stream ends | no | any | result of `finish()`, as today |
| stream ends | yes | no | `Interrupted`, before `finish()` runs |
| stream ends | yes | yes | result of `finish()`, as today |

`Finish` is the terminal event, so only a model that breaks the contract can reach the
row "stream gives `Err`, yes, yes". The turn is then not reliable, and today's result
stays.

The last row differs from core. Core drops a `finish()` error after a cancel. Here, a
turn with `Finish` is complete, so its broken tool arguments are a real failure. A
retry would hide it.

A real model error can occur at the same time as a cancel. Then the activity reports
`Interrupted`, and the next attempt reports the real error. SMA-869 accepted the same
risk in core.

### Mapping to Temporal

`TypedRuntime::call_model` maps `Failed(kind)` through `error_kind_to_activity_error`,
with no change. It maps `Interrupted` to an `ApplicationFailure` with:

- `non_retryable: false`;
- the type name `ModelCallInterrupted`, from one named constant. A user can put this
  name in `RetryPolicyConfig::non_retryable_error_types`, so it is documented and must
  not change;
- the category `Benign`, so that an operator action does not count in the
  activity-failure metric of core;
- a plain message that says that the activity was cancelled before the turn was
  complete.

It also writes one `tracing::info!` line with an explicit `target:`.

If the retry policy permits no more attempts, `extract_error_kind` cannot parse the
message as JSON. It returns `ErrorKindPayload::Model` with that message, and the run
fails. This is correct: no complete turn exists. The visible case is a reset with
`maximum_attempts: 1`. Today such a run continues with a cut turn.

ADR-10 does not change. It forbids a retry of a model error. An interrupted attempt is
an infrastructure event, as a worker crash is.

### Replay and mixed fleets

Only the activity result changes. The workflow code, its commands and the payload
types stay the same. Old histories replay, and mixed fleets work.

## Tests

**Tests of `TypedRuntime::call_model`** with a registry, a test model and a token. Its
signature does not change, so these tests compile before the fix and must fail there.
They also cover the mapping, which no required CI gate covers otherwise. The test model
ends its stream when the token fires, and gives no item after that.

- cancel before any item: retryable `ModelCallInterrupted`;
- cancel after some text: the same;
- cancel after a partial tool call: the same;
- `invoke` returns `Err` after a cancel: the same;
- stream gives `Err` after a cancel: the same;
- `Finish`, then a cancel: success with the full turn. This test passes before the fix.

**Tests of `call_model_inner`:** the two cases that the issue names (no items, some
items) return `Interrupted`. The two existing error tests change only their pattern, to
`CallModelError::Failed(ErrorKindPayload::Model { .. })`.

**Live tests** in `tests/temporal_live.rs`:

- **New, reset.** Attempt 1 gives some text and then waits for the token. The test sends
  `ResetActivity` for the running activity. Attempt 2 gives a full turn.
  - The heartbeat interval is 5 s, so the timeout is 10 s and core sends each 8 s. A
    1 s interval leaves a margin of only 0.4 s, and a timeout could then hide the
    defect. `model_start_to_close` is 60 s.
  - The run must return the text of attempt 2 only.
  - The `ActivityTaskStarted` event of the model activity must have a `last_failure` of
    type `ModelCallInterrupted`. This proves that no timeout started attempt 2.
  - Before the fix, the run must return the cut text. If it does not, stop and correct
    the evidence above.
- **New, pause.** The same model with `maximum_attempts: 1`. The test pauses the activity,
  waits for the state `Paused`, and unpauses it. The run must return the text of
  attempt 2. The server gives no `last_failure` in the history after an unpause. So the
  test reads the failure type from the pending activity while it is paused.
- **New, reset with `maximum_attempts: 1`.** The run must fail, with one model call.
- **Changed, workflow cancel.** `BlockUntilCancelModel` gives `Finish` after the cancel,
  which the contract forbids. It must end with no item. The test
  `cancel_returns_cancelled_and_persists_partial` also sets heartbeats, and keeps the
  worker alive until the model stream ends. The run must still end as
  `RunError::Cancelled`.

The live tests run locally with the installed `temporal` CLI and in the signal-only
`temporal-it` job.

## Documentation

- The rustdoc of `call_model_inner`.
- The comment in `race_loop` that calls a heartbeat timeout after a cancel "moot". That
  is false for a pause and a reset.
- `src/lib.rs`, "Heartbeats": an activity sees a pause or a reset only when heartbeats
  are on.
- `src/lib.rs`, "Crash-retry vs error-retry": an interrupted model call is retried
  under `model_retry_policy`, with the type name `ModelCallInterrupted`. A reset with
  `maximum_attempts: 1` fails the run.
- The same statement in the crate `README.md` ("Retry Semantics") and in
  `docs/book/src/concepts/runtimes.md`.

## Release

One `fix(runtime-temporal)` commit. No public API changes, no hand-bumped version, and
no new `core` API: `ModelTurnAccumulator::finish_seen` is already released.
