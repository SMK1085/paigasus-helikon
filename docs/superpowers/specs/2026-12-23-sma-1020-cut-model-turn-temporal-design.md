# SMA-1020: a cancelled model activity must not report a cut turn as a success

Status: draft, before GATE 1.

## Intent

`call_model_inner` (`crates/paigasus-helikon-runtime-temporal/src/activities.rs`)
drains the model stream and then calls `acc.finish()`. `finish()` gives `Ok` for a
stream with no items, and for a text-only stream with no `Finish`. The
`Model::invoke` contract (SMA-959) says that a stream ends with no `Finish` and no
`Err` after a cancel. So a cancelled activity can report an empty or cut turn as a
success. If the workflow continues, it accepts that turn as the model's answer.

## Evidence

Read in the pinned sources: `temporalio-sdk` 1.0.0, `temporalio-sdk-core` 0.9.0, and
the `main` branch of `temporalio/temporal` on 2026-12-23. Nobody has reproduced the
defect against a live server yet. The live test below does that.

Core cancels an activity for six reasons. The workflow continues after five of them:

| Reason | Trigger | Workflow continues? |
|---|---|---|
| `Cancelled` | the workflow or the server asks for a cancel; also an oversized heartbeat | not on a workflow cancel |
| `NotFound` | a heartbeat finds that the server dropped the activity | yes, if the attempt timed out |
| `TimedOut` | the local timer of core fires | yes |
| `WorkerShutdown` | a grace period ends; this crate sets none | yes |
| `Paused` | an operator pauses the activity; seen through a heartbeat | yes |
| `Reset` | an operator resets the activity; seen through a heartbeat | yes |

Three facts decide the design:

1. **The SDK hides the reason.** `temporalio-sdk/src/lib.rs` matches
   `Variant::Cancel(_)` and only fires the token. `ActivityContext` has
   `is_cancelled()` and no reason.
2. **The server refuses `Cancelled` when nobody asked for a cancel.**
   `RespondActivityTaskCanceled` returns `ErrActivityTaskNotCancelRequested` if
   `ai.CancelRequested` is false. This is the case for `Paused` and `Reset`. Core only
   logs a warning. The attempt then stays open until a timeout ends it. The Python SDK
   avoids this: it reports a retryable `ApplicationError` for a pause and for a reset.
3. **A retryable failure is correct for each reason.** For `WorkerShutdown`, core
   itself changes `Cancelled` into a retryable `WorkerShutdown` failure. For `Paused`
   and `Reset`, the server keeps the failure and starts a new attempt later. If a
   cancel was requested, `RetryActivity` returns `RETRY_STATE_CANCEL_REQUESTED` and
   does not retry.

## Goals

- A model activity whose token fired before `Finish` never reports a success.
- The attempt ends at once, and Temporal can run the model call again.
- A turn that gave `Finish` counts as before, also when the token fired later.
- A run whose full workflow is cancelled still ends as `RunError::Cancelled`.

## Non-goals

- `invoke_tool`. A cancelled tool call returns its outcome as data. That is a
  different contract.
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
attempt hangs until `start_to_close` (300 s by default) or the heartbeat timeout.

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
- the type name `ModelCallInterrupted`;
- a plain message that says that the activity was cancelled before the turn was
  complete.

If the retry policy permits no more attempts, `extract_error_kind` cannot parse the
message as JSON. It returns `ErrorKindPayload::Model` with that message, and the run
fails. This is correct: no complete turn exists.

ADR-10 does not change. It forbids a retry of a model error. An interrupted attempt is
an infrastructure event, as a worker crash is.

### Replay and mixed fleets

Only the activity result changes. The workflow code, its commands and the payload
types stay the same. Old histories replay, and mixed fleets work.

## Tests

Unit tests for `call_model_inner`. The test model ends its stream when the token
fires, and gives no item after that:

- cancel before any item: `Interrupted`;
- cancel after some text: `Interrupted`;
- cancel after a partial tool call: `Interrupted`, not `Other`;
- `Finish`, then a cancel: success with the full turn;
- `invoke` returns `Err` after a cancel: `Interrupted`;
- stream gives `Err` after a cancel: `Interrupted`;
- the existing tests with no cancel stay green.

One unit test for the mapping: retryable, and the type name is
`ModelCallInterrupted`.

Live tests in `tests/temporal_live.rs`:

- **New:** heartbeats are on. Attempt 1 gives some text and then waits for the token.
  The test sends `ResetActivity` for the running activity. Attempt 2 gives a full
  turn. The run must return the text of attempt 2 only. Before the fix, this test must
  fail with the cut text. If it does not, stop and correct the evidence above.
- **Changed:** `BlockUntilCancelModel` gives `Finish` after the cancel, which the
  contract forbids. It must end with no item. The test
  `cancel_returns_cancelled_and_persists_partial` must still pass.

The live tests run locally with the installed `temporal` CLI (server 1.32.3) and in
the signal-only `temporal-it` job (CLI 1.8.2).

## Documentation

- The rustdoc of `call_model_inner`.
- `src/lib.rs`, "Crash-retry vs error-retry": an interrupted model call is retried
  under `model_retry_policy`.
- The same statement in the crate `README.md` ("Retry Semantics") and in
  `docs/book/src/concepts/runtimes.md`.

## Release

One `fix(runtime-temporal)` commit. No public API changes, no hand-bumped version, and
no new `core` API: `ModelTurnAccumulator::finish_seen` is already released.
