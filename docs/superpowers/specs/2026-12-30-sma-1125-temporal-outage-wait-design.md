# SMA-1125: the Temporal runner waits again after a server outage

Date: 2026-12-30. Status: approved.

## Problem

`TemporalRunner` waits for a workflow with one `WorkflowHandle::get_result` call. If this call fails
with an RPC error, the runner reports a failed run. The workflow can still run and can complete. The
session then holds only the user message. A caller who runs the agent again can run its tools twice.
The error has no workflow id. `run` and `run_streamed` share this wait (`live.rs`, `await_run`).

A throwaway test reproduced this on a dev server (CLI 1.11.0) with `temporalio-client` 1.0.0:

| Outage | `get_result` with default options |
| --- | --- |
| 3 s restart, 3 s after the start of the wait | continues |
| 3 s restart (SIGINT or SIGKILL), 15 s after the start of the wait | fails at once: `Unknown`, "transport error" |
| Frozen server, open connection | fails after 40 s (15 to 45 s are possible): `Unavailable`, `KeepAliveTimedOut` |

`is_workflow_outcome()` was `false` for each failure. A second `get_result` got the correct end of the
workflow each time. The cause: the SDK gives each RPC 10 s for its retries, and this time starts at the
start of the RPC. A long poll that is older than 10 s gets no retry.

## Goals

- An outage shorter than the limit does not change the result, the stream or the session of a run.
- The limit applies to one outage, not to the full run.
- At the limit, the caller gets a specific error type with the workflow id and the run id.

## Non-goals

- To continue a run after the limit. SMA-1145 does this.
- An RPC error of `start_workflow`. The server can have started the workflow in that case too. The
  behavior there does not change.
- A typed `Cancelled` or `Timeout` error from `collect` on a stream. The new slot in core permits it, but
  it changes existing behavior.

## Approaches

- **A. Longer SDK retry options for `get_result`.** Approximately ten lines, and it passed the
  reproduction. But the limit starts at the start of the poll, and the SDK does not retry
  `DeadlineExceeded` or `Unauthenticated`.
- **B. A wait loop in the runner.** Limit for each outage, own error classes, tests without a server. More code.
- **C. Status polls in place of the long poll.** Rejected: more load, and each result is late.

Sven selected **B**.

## Design

### The wait loop

`await_run` waits with a new function in place of `run.result()`, inside the same `select!`. The cancel
request and the live polls thus continue and keep their state. A result still has priority over them.

1. Wait for the result. An outcome or an ended workflow ends the loop.
2. An **unreadable** result ends the loop with `RunOutcomeUnknown`.
3. Each other error starts an outage, if none is open. The outage clock starts at this error.
4. Before the first probe of an outage there is no pause. Before each later probe there is a pause: 1 s,
   then two times longer each time, up to 10 s. Each run multiplies its pauses by one random factor from
   0.8 to 1.2, so that many runs do not probe at the same moment. The pause counter belongs to the
   outage. A successful probe does not set it back.
5. Probe the server. After a failure, go to step 4. After a success, go to step 1.
6. The loop ends with `RunOutcomeUnknown` when the clock reaches the limit during step 4 or 5. The pause
   or the probe in progress is then dropped.

**The end of an outage.** A successful probe does not close the outage. The outage is closed if the
subsequent wait lasts 10 s or more. The loop examines this when that wait fails. If it fails earlier, the
old clock and the old pause counter continue. Without this rule, a server that answers the probe but
refuses each long poll causes an endless loop.

**No limit for the sum of outages.** If each wait lasts 10 s or more, for example behind a proxy that cuts
each long poll after 15 s, the loop continues until the workflow ends. The server answers the probes, so
this is correct.

**The limit does not stop a wait in progress.** After a successful probe, the loop examines the limit
only if the wait fails. The loop can thus end up to 10 s after the limit.

**Few SDK retries.** Each wait uses three tries with no time limit (`max_retries(3)`,
`max_elapsed_time(None)`). The SDK then hides a short connection loss, also for an old poll, and it uses
its longer pauses for `ResourceExhausted`. Three fast failures need less than 4 s, so they do not close the
outage. The default options need more than 10 s for `ResourceExhausted` and would close it. The limit is now
also correct if the connection has unlimited retries.

**The probe.** It calls `describe` for the same workflow run, with no SDK retries. A `tokio` timeout of 5 s
covers the full call, because the RPC timeout of the SDK does not cover the TCP connect. The call uses the
client interceptors, as `get_result` does. The loop does not use its content. A reply that the SDK cannot
decode is also a success, because the server answered.

`describe` is a different RPC from the one of `get_result`. The server gives both the same access level
(read-only, namespace). A custom authorizer that permits only the history call makes each probe fail. The
run then ends at the limit of an outage.

A history request is not a good probe, for two reasons:

- With the `CloseEvent` filter, the server (1.33.0) holds the request for 20 s while the workflow runs. Each
  probe would time out. The live tests found this fault in the first version.
- With all event types, the first page can be very large, because each model payload holds the full
  conversation. The SDK has no option for the page size.

### Error classes

| `WorkflowGetResultError` | Class | Effect |
| --- | --- | --- |
| `is_workflow_outcome()` is true | ended | the error of today, `temporal workflow failed: …` |
| `PayloadConversion`, `Other`, a future variant | unreadable | the loop ends at once |
| `NotFound` | not found | the loop ends after 30 s of `NotFound` |
| `Rpc` with any code | transient | the loop ends at the limit |

- **Refusals are transient.** An ingress without a backend answers HTTP 404 or 403, and `tonic` maps these to
  `Unimplemented` and `PermissionDenied`. An expired token can give `PermissionDenied` too. The disadvantage:
  a role that never had the permission to read the history gets its error at the limit and not at once.
- **`NotFound`** can be a short state of a server that starts. The 30 s start at the first `NotFound`, and the
  loop ends at the first `NotFound` after them. A transient error or the end of the outage clears this time.
  A successful probe does not.
- **Probe errors** (`WorkflowInteractionError`) have the same classes. A probe timeout is transient.

The rule for the caller is: if the runner did not read how the workflow ended, the error is
`RunOutcomeUnknown`. This includes `NotFound` and `PayloadConversion`. The workflow does not run then, but
its tools can have run.

### What the caller gets

A new public type in `error.rs`:

- `RunOutcomeUnknown`: a `thiserror` type, `#[non_exhaustive]`, with private fields.
- Accessors: `workflow_id() -> &str`, `run_id() -> Option<&str>`, `reason() -> OutcomeUnknownReason`.
- `OutcomeUnknownReason`: a `#[non_exhaustive]` enum with `LimitReached`, `NotFound` and `Unreadable`.
- Text: `the outcome of the temporal run is unknown; workflow <id>, run <id>: <last error>`.
- `from_run_error(&RunError) -> Option<&Self>` and `from_agent_error(&AgentError) -> Option<&Self>` find it
  in the places below. `from_run_error` also looks inside `RunError::Agent`, because `?` on the result of
  `collect_typed` gives this form.

| Call | Error |
| --- | --- |
| `run` | `RunError::Other`, downcast to the type |
| `run_streamed`, then `collect` | `RunError::Other`, downcast to the type |
| `run_streamed`, then `collect_typed` | `AgentError::Other`, downcast to the type |
| the raw stream | one `RunFailed` with the text, which holds the ids. The type is not available. |

### The error slot in core

`FailureSlot` holds only an `AgentError`, so `collect` would report an unknown outcome as "agent failed".
`paigasus-helikon-core` thus gets a second optional slot, like `SessionWriteSlot`:

- `RunErrorSlot` with `new()` and `set(RunError)`.
- `RunResultStreaming::with_run_error(self, RunErrorSlot) -> Self`.
- `collect` returns the recorded error unchanged. `collect_typed` returns it as an `AgentError`: the inner
  error of `Agent`, `SessionWrite` and `Other`, and `AgentError::Other` with the `RunError` for the rest.
- The slot is read only after a `RunFailed` event. The order is: lost session write, run error, agent
  failure, `InvalidStructuredOutput` from its event (`collect_typed` only), text of the event.

`seal_events` puts each `RunError::Other` in this slot. The variant and the text of `collect` for the
existing infrastructure errors do not change. Cancel and timeout set no slot, as today. The change in core
only adds API.

### What the session gets

At the limit, the runner finalizes the session as for an infrastructure error today: it holds only the
user message. Live events that the stream already gave are not in the session. The runner does not
cancel the workflow.

### Cancel and timeout during an outage

- A fired cancel token does not end the wait early. The runner cannot know if the server got the request.
  At the limit, the error is `RunOutcomeUnknown`, not `Cancelled`.
- **A refused cancel request is tried again.** Before this change, one code such as `PermissionDenied`
  stopped the requests for good. The run now continues after an outage, so a lost request would let a
  cancelled run complete. `send_cancel` thus stops only after a period of permanent codes. This period is
  the outage limit, but not less than 30 s. A transient error clears this time.
- A refused query stops the live polls, as today. The other events then arrive at the end of the run, and
  the content of the stream is the same.
- `RunConfig::timeout` is a timer in the workflow. A call can thus return later than this timeout: by the
  time to the first error, the outage limit and up to 10 s, for each outage.

### Configuration

`TemporalRunnerConfig::with_outage_limit(Duration)`. The default is 5 minutes. `Duration::ZERO` turns
the loop off: one wait with the retry options of the connection, and `RunOutcomeUnknown` for each error that
is not an ended workflow. A transient error then has the reason `LimitReached`. A very large value must not cause a panic.

### Logs

All logs have the target `paigasus::runtime_temporal::live`.

- `debug` for the first error of an outage. A short connection loss is usual and must not give a warning.
- One warning for each outage at its second failure (probe or wait), with the ids and the error.
- `debug` for each later failure.
- One `info` at the first successful probe of an outage with a warning.
- One warning for each run at its fifth outage, because short outages give no warning.
- One warning when the loop ends with `RunOutcomeUnknown`. A dropped stream has no reader of the error.

## Tests

**Unit tests with the fake run and paused time (`live.rs`, `runner.rs`, `error.rs`)**

- A transient error, then an outcome: the result, the stream events and the session agree with a run
  without an outage. The test asserts the number and the times of the probes.
- Two outages in one run, each shorter than the limit, but together longer: the run succeeds.
- The limit ends the loop at the exact time during a pause and during a probe that hangs.
- Successful probes with waits that fail after 0 s and after 9.9 s: the loop ends at the limit, or up to
  10 s later. The test asserts a maximum number of probes. Waits that fail after 10 s close the outage.
- The limit passes during a wait after a successful probe: the run succeeds.
- `NotFound` for a short time, then a success and an outcome: the run succeeds. `NotFound` for 30 s ends the
  loop with this reason. `PermissionDenied` for 2 minutes, then an outcome: the run succeeds.
- The first probe hangs and the next one succeeds: the second probe is at 6 s, and the run succeeds.
- An unreadable result ends the loop at once. An ended workflow keeps the error of today. Neither probes.
- Zero limit: no probe. Largest `Duration`: no panic during an open outage.
- A cancel in an outage with one refused request, then a success: the run ends as cancelled.
- Refused cancel requests for 40 s in an outage, then a success: the run ends as cancelled.
- A cancel before an outage: one cancel request with one id. A query in progress does not start again.
- The class of each error code.
- The two helper functions find the type after `run`, `collect`, `collect_typed` and a buffered stream. They
  return `None` for other errors. The session holds only the user message.
- Each test for an endless loop has an outer timeout, so that wrong code fails and does not hang.

**Core tests:** the slot in `collect` and `collect_typed` for each inner error, the order of the slots, a slot
without `RunFailed`, and an empty slot.

**SDK tests without a server (`runner.rs`)**

These use `CallbackBasedGrpcService` of the SDK as the server, and `prost` as a new dev-dependency to decode
the requests.

- The probe sends one `describe` request with the correct ids. A reply that the SDK cannot decode is a success.
- A server that answers the probe and refuses each long poll with `ResourceExhausted`: the loop ends at a
  short limit. This test fails if the wait keeps the default SDK retries.
- Limit zero: the first long poll gives `Unavailable`, the second succeeds, and the run succeeds.

**Live tests (`temporal_live.rs`)**

A small TCP proxy in the test sits between the runner and the shared dev server. It can close all
connections and refuse new ones, or keep them open and stop the data. The worker connects directly. The
tests thus do not restart the shared server, and they also run in the `temporal-it` job.

- Outage of 3 s that starts 12 s after the start of the wait, for `run` and `run_streamed`: the run
  succeeds, and the session holds the full turn. Both fail on the code of today.
- A run that is longer than the limit survives a short outage. This proves that a probe succeeds while the
  workflow runs.
- The same with a silent proxy and a shorter keep-alive of the client. The interval is more than 10 s,
  because the server closes a connection with more frequent pings.
- Limit of 2 s and no recovery: the error has the ids. A direct client then finds the workflow by these
  ids, and it still runs.

- The first outage test also runs with a host name. The SDK uses a load-balanced channel for host names, but
  not for `localhost` and IP addresses. `localhost.` with a final dot should select that channel. The
  builder must confirm this. If it does not work in CI, do this test manually one time.

## Documentation

- Crate docs: a new section "Server Outages". Correct the sentence in "When live delivery fails" about a
  wait that fails while the workflow still runs.
- The doc comments of `run_streamed` and of the `runner.rs` module, the crate README, and
  `docs/book/src/concepts/runtimes.md`.
- The doc comments of `collect` and `collect_typed` in core.
- Recommend `ConnectionOptions::connect_timeout`. Without it, the probes can wait for an old connect attempt.
- Upgrade notes: an HTTP host holds its session lock for the longer wait, and the `RunFailed` text that it
  sends to clients now holds the workflow id and the run id.
- Upgrade notes: `run` can wait more than 5 minutes longer than before. An outer timeout that drops the
  future also loses the session write and the ids. The limit starts at the first error. A silent server
  gives this error after up to 135 s, because each of the three SDK tries can last 45 s. Without
  keep-alive it is up to 70 s, because the SDK does not try again after its own timeout. If the network drops
  all packets, the later tries also wait for the TCP connect, up to the timeout of the operating system.
  `connect_timeout` limits this time.
- State there: do not start a new run after `RunOutcomeUnknown` before you examine the workflow.

## Release

No version change by hand. Both crates are already released, and release-plz publishes core first
(`docs/runbooks/release-ascend.md`).

## Left to the builder

Names of private items, and how the ids get from the workflow handle to the error.

## Review findings that are not in this design

- **"Message too large" errors stay transient.** The SDK knows three message texts for them. The server
  limits make such an outcome rare, and the outage limit ends the wait.
- **`Unauthenticated` stays permanent for live queries.** A change affects only the time of the events, not
  their content.
- **A codec that fails in the same outage gives `Unreadable` at once.** This is as today, and the caller gets
  the ids.
- **No access to the typed error for raw streams.** The text holds the ids. An accessor can come later.
- **`RunOutcomeUnknown` does not tell if the server got a cancel request.** The runner cannot always know it.
