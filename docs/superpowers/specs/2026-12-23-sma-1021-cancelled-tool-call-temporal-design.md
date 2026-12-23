# SMA-1021: a cancelled tool activity must not give the model a false tool failure

Status: draft, approach A selected by Sven on 2026-12-23.

## Intent

An operator can pause or reset a running `invoke_tool` activity. If heartbeats are on,
the cancel token fires, and a tool that obeys it returns an error.
`execute_tool_call` changes the error into a `ToolCallOutcome`, and the activity
reports a success. The model then sees a tool failure that is not real, and Temporal
does not run the call again.

This is the tool side of SMA-1020. The evidence about pause, reset, the hidden cancel
reason and the refused `ActivityError::Cancelled` is in
`2026-12-23-sma-1020-cut-model-turn-temporal-design.md` and applies here.

## New evidence

- **A pause skips the attempt limit.** In server v1.32.3, `RetryActivity`
  (`service/history/workflow/mutable_state_impl.go`) handles `ai.Paused` before it
  computes the next attempt from `maximum_attempts`. It checks
  `IsRetryableFailure` before both. So a retryable failure runs the tool again after
  an unpause, also with `maximum_attempts: 1`. A non-retryable failure closes the
  activity, also when it is paused.
- **The activity knows its retry policy.** `ActivityInfo::retry_policy` in
  `temporalio-sdk` 1.0.0 is `Option<RetryPolicy>`.
- **The cancel does not cause a denial from an approval handler.** `ApprovalHandler::decide` does not
  receive the token.
- **The docs are wrong about one attempt.** `src/lib.rs` says that a crashed tool with
  one attempt fails the run. `execute_tools` in `src/workflow.rs` changes each activity
  failure into a tool result, `tool activity failed: …`, and the run continues.
- `Tool` implementations that return an error on cancel exist in this repository: the
  MCP client tool and agent-as-tool.

## Goals

- A tool error that arrives after the token fired is never reported as a success.
- After a pause or a reset, Temporal runs the tool call again, if the tool permits more
  than one attempt.
- With `maximum_attempts: 1`, a pause or a reset never causes a second run of the tool
  if its first run ended with an error after the cancel.
- A tool call that returned `Ok` counts, also when the token fired first.
- A cancel of the full workflow behaves as today.

## Non-goals

- A tool that ignores the token. It runs to its end, and its result follows the rules
  below. If it exceeds the heartbeat timeout, the server starts the usual timeout path.
- A tool that returns `Ok` with a cut result after a cancel. The activity cannot detect
  this.
- A reset of attempt 2 or later. The server discards its result (see SMA-1020).
- A change to the model activity, to `core`, or to a public type.

## Approaches

**A. Retry, but obey the opt-out (selected).** An error after the cancel is a retryable
failure. With `maximum_attempts: 1` it is non-retryable. Tool authors already have
this rule for a crash: make the tool idempotent, or permit one attempt. Cost: the side
effects of a tool that is not idempotent can occur twice.

**B. Always retry.** This is the SMA-1020 rule with no change. It is simpler, but a
pause then runs a tool twice although its policy permits one attempt.

**C. Never retry.** The model gets a result that says that the call was cancelled. No
tool runs twice, but the activity completes, so a pause and a reset lose their effect.

## Design

### Classification

`invoke_tool_inner` keeps a clone of the token. It returns
`Result<ToolCallOutcome, ToolCallInterrupted>`, where the crate-private
`ToolCallInterrupted` carries the text of the tool error.

| Result of the call | Token fired | Return value |
|---|---|---|
| `Ok` | any | the outcome, as today |
| error | no | the outcome, as today |
| permission denied | any | the outcome, as today |
| other error | yes | `ToolCallInterrupted` |

- `execute_tool_call` gives a `PermissionDenied` event for each denial. The presence of
  the event identifies the denial. The tool did not run, so the denial is a real
  answer.
- An unknown tool returns at the first poll. `race_loop` polls the work before the
  cancel, so the token cannot have fired. It needs no special case.
- For the same reason, an error that is ready before the token fires is reported as
  today.
- A real tool error can arrive after the cancel. The activity cannot know the cause, so
  it reports `ToolCallInterrupted`. The next attempt shows the error if it occurs again.

### Mapping to Temporal

The activity reads `ctx.info().retry_policy`. `single_attempt` is true if
`maximum_attempts` is 1. The activity gives this flag to `TypedRuntime::invoke_tool`,
which maps `ToolCallInterrupted` to an `ApplicationFailure` with:

- the type name `ToolCallInterrupted`, from one named constant. It is documented and
  must not change, because users can put it in
  `RetryPolicyConfig::non_retryable_error_types`;
- `non_retryable` equal to `single_attempt`;
- the category `Benign`;
- the message `the tool call was cancelled before it gave a result, and it can have run
  in part: <tool error>`.

It writes one `tracing::info!` line with an explicit `target:`.

The tool error text is in the message because the model gets this message when no retry
occurs. The text enters the history today too, in the outcome, so this adds no new
exposure.

### Result for the run

| Case | `maximum_attempts` | Result |
|---|---|---|
| pause, then unpause | not 1 | the tool runs again |
| pause | 1 | the activity closes at once, and the model gets the message |
| reset of attempt 1 | not 1 | the tool runs again |
| reset of attempt 1 | 1 | the activity closes at once, and the model gets the message |
| any, with `ToolCallInterrupted` in `non_retryable_error_types` | any | as for 1 |

When the activity closes, `execute_tools` gives the model
`tool activity failed: the tool call was cancelled …`. This code does not change. The
run continues.

A pause uses one attempt. With `maximum_attempts: N` and N greater than 1, a pause of
the last attempt still permits one more run. This is accepted: such a policy already
says that the tool can run more than once.

### Replay and mixed fleets

Only the activity result changes. Workflow code, commands and payload types stay the
same, so old histories replay and mixed fleets work.

## Tests

**Unit tests** of `TypedRuntime::invoke_tool` with a test tool and a token. No required
CI gate runs the live tests, so these cover each row of the classification table:

- error after the cancel: retryable, type `ToolCallInterrupted`, category `Benign`, and
  the message contains the tool error;
- the same with `single_attempt`: non-retryable;
- `Ok` after the cancel: the outcome;
- error with no cancel: the outcome, also with `single_attempt`;
- denial after the cancel: the outcome with `permission denied`.

A small pure function computes `single_attempt` from the optional policy. Its test
covers no policy, 0, 1 and 2.

**Live tests** in `tests/temporal_live.rs`, with a tool that blocks until the cancel in
its first call, returns an error, and returns `Ok` in each later call:

- reset: the run completes, the tool ran twice, the model saw only the real result, and
  the last failure of the tool activity has the type `ToolCallInterrupted`;
- pause and unpause: the same. The test reads the failure type while the activity is
  paused;
- pause with one attempt: the tool ran once, the run completes, and the model saw the
  cancelled message;
- reset with one attempt: the same;
- cancel of the full workflow during the tool call: the run ends as
  `RunError::Cancelled`, and the tool ran once.

The reset test must fail before the fix, with the false tool failure in the model
request. If it does not, stop and correct the evidence. The helper `CutTurnRun` is
generalized for tool activities instead of copied.

## Documentation

- `src/lib.rs`: "Tool errors", "Crash-retry vs error-retry", "Tool idempotency under
  crash-retry" and "Heartbeats". Correct the claim that one attempt fails the run, and
  the name `max_attempts` to `maximum_attempts`.
- Rustdoc of `invoke_tool_inner` and of `tool_retry_policy`.
- The comment in `race_loop` also applies to a tool.
- The crate `README.md` ("Retry Semantics") and
  `docs/book/src/concepts/runtimes.md`: the same rule and the same corrections.

## Release

One `fix(runtime-temporal)` commit. No public API changes, no hand-bumped version, and
no new `core` API.
