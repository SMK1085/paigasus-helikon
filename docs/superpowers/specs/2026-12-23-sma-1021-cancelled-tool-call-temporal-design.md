# SMA-1021: a cancelled tool activity must not give the model a false tool failure

Status: approved by Sven on 2026-12-23, after the adversarial challenge.

Corrected during the implementation: a live test showed that the server runs no timeout
for a paused activity. The approved version said the opposite, and it added two
`TemporalTimeout:*` names to the one-attempt policy. They have no effect, so this version
does not contain them.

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

Read in Temporal server v1.32.3 and v1.31.2 (used in CI), and in the pinned SDK.

- **A pause skips the attempt limit.** `RetryActivity`
  (`service/history/workflow/mutable_state_impl.go`) checks three things in this order:
  is the failure retryable, is the activity paused, and does `maximum_attempts` permit
  another attempt. So each retryable failure of a paused activity permits one more run,
  also with `maximum_attempts: 1`.
- **A paused activity gets no timeout.** `LoadAndSortActivityTimers`
  (`service/history/workflow/timer_sequence.go`) skips it. After the unpause the timers
  exist again, and the usual attempt limit applies. So a crash or a timeout during a pause
  does not break the one-attempt opt-out. Only a failure that the worker reports can.
  One limit, from the source, not tested: server 1.31.2 does not start a start-to-close
  timer again after the unpause if that timer fired during the pause. 1.32.3 does.
- **The policy can stop that failure.** The first check reads
  `non_retryable_error_types`.
- **Heartbeats stop after a cancel.** `race_loop` awaits the work without a heartbeat. A
  tool that ignores the token, such as `Bash`, thus gets a heartbeat timeout after a
  reset. The server refuses its real result and runs the tool again. The same can occur
  if an operator unpauses the activity while the first run is still in progress. Core
  accepts heartbeats after a cancel, and it ignores a second cancel.
- **An approval handler cannot see the token.** A `PermissionPolicy` can, through
  `RunContext::cancel`.
- **The docs are wrong about one attempt.** `src/lib.rs` says that a crashed tool with
  one attempt fails the run. `execute_tools` in `src/workflow.rs` changes each activity
  failure into a tool result, `tool activity failed: …`, and the run continues.
- `Tool` implementations that return an error on cancel exist in this repository: the
  MCP client tool and agent-as-tool.

## Goals

- A tool error that arrives after the token fired is never reported as a success.
- After a pause or a reset, Temporal runs the tool call again, if the tool permits more
  than one attempt.
- With `maximum_attempts: 1`, a cancelled call does not cause a second run of the tool,
  also when the activity is paused.
- A tool call that returned `Ok` counts, also when the token fired first and the tool
  needed more time than the heartbeat timeout.
- A cancel of the full workflow behaves as today.

## Non-goals

- A tool that returns `Ok` with a cut result after a cancel. The activity cannot detect
  this.
- A reset of attempt 2 or later. The server discards its result (see SMA-1020).
- A permission policy that denies because it saw the cancel. The denial counts. The tool
  did not run, so this is safe.
- A tool that panics while its activity is paused. A paused activity can then run again,
  as today.
- A change to the retry rule of the model activity, to `core`, or to a public type.

## Approaches

**A. Retry, but obey the opt-out (selected).** An error after the cancel is a retryable
failure. With `maximum_attempts: 1` the server must not retry it. Tool authors already have
this rule for a crash: make the tool idempotent, or permit one attempt. Cost: the side
effects of a tool that is not idempotent can occur twice.

**B. Always retry.** This is the SMA-1020 rule with no change. It is simpler, but a
pause then runs a tool twice although its policy permits one attempt.

**C. Never retry.** The model gets a result that says that the call was cancelled. No
tool runs twice, but the activity completes, so a pause and a reset lose their effect.

## Design

### Classification

`invoke_tool_inner` reads the token of the run context, `run_ctx.cancel()`. It does not
read the child token that the tool gets, because a tool can cancel that token itself.
It returns `Result<ToolCallOutcome, ToolCallInterrupted>`, where the crate-private
`ToolCallInterrupted` carries the text of the tool error.

| Result of the call | Token fired | Return value |
|---|---|---|
| `Ok` | any | the outcome, as today |
| error | no | the outcome, as today |
| permission denied | any | the outcome, as today |
| other error | yes | `ToolCallInterrupted` |

- `execute_tool_call` gives a `PermissionDenied` event for each denial. The presence of
  the event identifies the denial.
- An unknown tool returns at the first poll. `race_loop` polls the work before the
  cancel, so the token cannot have fired. It needs no special case.
- For the same reason, an error that is ready before the token fires is reported as
  today.
- A real tool error can arrive after the cancel. The activity cannot know the cause, so
  it reports `ToolCallInterrupted`. The next attempt shows the error if it occurs again.

### Mapping to Temporal

`TypedRuntime::invoke_tool` maps `ToolCallInterrupted` to an `ApplicationFailure` with:

- the type name `ToolCallInterrupted`, from one named constant. It is documented and
  must not change, because users can put it in
  `RetryPolicyConfig::non_retryable_error_types`;
- `non_retryable: false`. The policy decides, as described below;
- the category `Benign`;
- the message `the tool call was cancelled and ended with an error; it can have run in
  part: <tool error>`.

It writes one `tracing::info!` line with an explicit `target:`. The line does not contain
the tool error. A `debug!` line contains it, as for the model.

The tool error is in the message because the model gets this message when no retry
occurs. Today the same text enters the history in the outcome. The exposure is equal if
the client has no payload codec. A codec encodes payloads and not failure messages. This
crate does not support codecs yet, and model errors have the same property.

### The one-attempt opt-out

`build_activity_config` in `src/workflow.rs` makes the retry policy of the tool activity.
If `maximum_attempts` is 1, it adds `ToolCallInterrupted` to
`non_retryable_error_types`, if the user did not.

The server then refuses the retry before it looks at the pause. Without a pause this
changes nothing, because one attempt permits no retry. The model policy does not change.

The rejected alternative reads `ActivityInfo::retry_policy` in the activity and sets the
non-retryable flag there. No required CI gate can test it: the SDK test environment needs
the `ephemeral-server` feature, which this workspace forbids.

### Heartbeats after a cancel

`race_loop` continues to send heartbeats until the work ends. It handles the cancel only
once. `start_to_close` still limits an attempt that never ends. The model activity uses
the same loop, so a model that ends slowly after a reset also gets no false heartbeat
timeout.

### Result for the run

| Case | `maximum_attempts` | Result |
|---|---|---|
| tool returns `Ok` after a pause or a reset | any | the result counts |
| tool error after a pause, then unpause | not 1 | the tool runs again |
| tool error after a pause | 1 | the activity closes, and the model gets the message |
| tool error after a reset of attempt 1 | not 1 | the tool runs again |
| tool error after a reset of attempt 1 | 1 | the activity closes, and the model gets the message |
| timeout or worker crash while paused | 1 | the activity stays paused. After the unpause it closes, and the model gets the timeout message. Server 1.31.2 can leave it open (see "New evidence") |

A user who permits more than one attempt can add `ToolCallInterrupted` to
`non_retryable_error_types`. A cancelled call then has the same result as for 1.

When the activity closes, `execute_tools` gives the model `tool activity failed: …`. This
code does not change. The run continues.

Each pause uses one attempt, and each pause permits one more run if `maximum_attempts` is
greater than 1. This is accepted: such a policy already says that the tool can run more
than once. A retry also runs the authorization again, so an approval handler can get the
same question twice. A crash-retry does this today.

### Replay and mixed fleets

The activity result and the retry policy in the scheduled activity change. The replay
check compares only the id and the type of an activity, so old histories replay. In a
mixed fleet, an old worker can schedule the tool activity without the name. A
pause can then cause a second run with one attempt. This is also true for an activity
that was scheduled before the upgrade.

## Tests

**Unit tests** of `TypedRuntime::invoke_tool` with a test tool and a token. Its signature
does not change, so they compile before the fix. No required CI gate runs the live
tests, so these cover each row of the classification table:

- error after the cancel: retryable, type `ToolCallInterrupted`, category `Benign`, and
  the message contains the tool error. This test must fail before the fix;
- `Ok` after the cancel: the outcome;
- error with no cancel: the outcome;
- the tool cancels its own token and returns an error: the outcome;
- denial after the cancel: the outcome with `permission denied`.

**Unit tests** of `build_activity_config`: with 1, the tool policy has the name
and keeps the names of the user, with no duplicates. With no limit, 0 and 2, it adds
nothing. The model policy never gets them.

**Unit test** of `race_loop`: heartbeats continue after the cancel, and `on_cancel` runs
once.

**Live tests** in `tests/temporal_live.rs`. The heartbeat interval is 5 s, and
`tool_start_to_close` is 60 s, so no timeout can hide the defect. The helper `CutTurnRun`
is generalized. It selects the pending activity by type.

With a tool that waits for the cancel in its first call, returns an error, and returns
`Ok` in each later call:

- reset: the run completes, the tool ran twice, the model saw only the real result, and
  the last failure of the tool activity has the type `ToolCallInterrupted`. Before the
  fix, the model request must contain the false tool failure. If it does not, stop and
  correct the evidence;
- pause and unpause: the same. The test reads the failure type while the activity is
  paused;
- pause with one attempt: with no unpause, the run completes, the tool ran once, and the
  model saw the cancelled message;
- reset with one attempt: the same;
- cancel of the full workflow during the tool call: the run ends as
  `RunError::Cancelled`, and the tool ran once. The worker stays alive until the tool
  ends.

With other tools:

- reset of a tool that ignores the token and returns `Ok` after the heartbeat timeout: the
  tool ran once, and the model saw its result. Before the fix, the tool runs twice;
- pause with one attempt of a tool that never ends, with a short `tool_start_to_close`:
  after that time the activity is still paused at attempt 1. After the unpause it closes,
  the tool ran once, and the run completes.

## Documentation

- `src/lib.rs`: "Tool errors", "Crash-retry vs error-retry", "Tool idempotency under
  crash-retry" and "Heartbeats". Correct the claim that one attempt fails the run, and
  the name `max_attempts` to `maximum_attempts`. State that a retry repeats the
  authorization.
- Rustdoc of `invoke_tool_inner`, `tool_retry_policy`, `race_loop` and
  `RetryPolicyConfig::maximum_attempts`. The last one says that 1 disables retries. For
  a paused model activity this is false.
- The crate `README.md` ("Retry Semantics") and
  `docs/book/src/concepts/runtimes.md`: the same rule and the same corrections.

## Release

One `fix(runtime-temporal)` commit. No public API changes, no hand-bumped version, and
no new `core` API.
