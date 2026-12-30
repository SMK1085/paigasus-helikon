# SMA-459: live event streaming for `TemporalRunner` — design

Status: approved by Sven on 2026-12-29.

## Intent

`TemporalRunner::run_streamed` is buffered. It waits for the end of the workflow and then replays the
recorded `AgentEvent`s. A consumer sees no progress during a durable run. This change delivers the
semantic events while the workflow runs.

## Goals

- `run_streamed` returns a stream that yields semantic events during the run.
- The stream has the same events, in the same order, as the buffered stream. There are no gaps and no
  duplicates. The exception is a mixed fleet whose workers record different events (see "Key fact").
- These semantics stay: the buffered fallback, the `RunResultStreaming::with_failure` wiring, the
  canonical interrupt text and the terminal-wins rule.
- A failure of live delivery never fails a run and never delays its result.

## Non-goals

- Raw deltas (`TokenDelta`, `ReasoningDelta`, `ToolCallDelta`). They still do not cross the activity
  boundary.
- One event per finished tool. The tool results of one turn arrive together, after the slowest tool.
  This is the behavior of `core::transition`, and a change to it would affect replay.
- A new connection to a run that is already in flight (attach by workflow id).
- A public client-side trait for a custom event transport.

## Approaches

| | Mechanism | Trade-off |
|---|---|---|
| **A. Polled query (selected)** | The runner polls a workflow query with a cursor. | No history growth and no new infrastructure. It adds poll delay and worker load. |
| B. Long-poll update | The workflow answers an update when new events exist. | Lower delay. Each answer goes into history and uses the payload budget. |
| C. Activity-side sink | The worker sends events to an external channel. | Only this option can carry token deltas. It needs a public trait, infrastructure and duplicate handling. |

Sven selected A on 2026-12-29. Turn-level progress is sufficient.

One more option was rejected: a long poll on the workflow history. Each `ActivityTaskScheduled` event
holds the full conversation, so the client would download data that grows quadratically. The client
also does not have the `AgentPlan` that it needs to rebuild the events.

## Key fact

`DurableDriver::events` only grows, and `DurableRunOutcome::events` is a copy of it. Thus the events
from a query are a prefix of the events in the outcome of the same workflow run, **if the same worker
code answers both**. The outcome stays the authority. Live delivery only shows a part of it earlier.

The condition can fail during a rolling deploy. Temporal checks commands on replay, not events. A new
worker that emits one more event per turn replays an old history with no error. This occurred in
0.8.0 with `ModelUsage`. Thus the session never uses the streamed events (see below).

## Design

### Workflow side (`workflow.rs`, `driver.rs`, `payloads.rs`)

- `DurableAgentWorkflow` gets a field `events: Vec<AgentEvent>`.
- `run_effects` copies the new driver events into this field after each `driver.next_effect()`,
  before it awaits an activity. It uses `ctx.state_mut`. `DurableDriver` gets a `pub(crate)` accessor
  `events(&self) -> &[AgentEvent]`.
- A new query handler `live_events` takes `LiveEventsQuery { offset: u64 }` and returns
  `LiveEventsPage { events: Vec<AgentEvent>, has_more: bool }`. The types are `pub(crate)` and use
  named fields, so later fields can be added.
- `offset` is the number of events that the client already has.
- `has_more` is true only if one more non-terminal event exists before the first terminal event.
- A page holds at most 1 MiB of serialized events. It always holds at least one event, if one exists
  after the offset. An `offset` value past the end gives an empty page.
- The page never holds a terminal event (`AgentEvent::is_terminal`). It stops before the first one.
  The terminal event comes only from the outcome.

**Replay.** The handler and the state copy make no workflow command, so the command sequence does not
change. Old histories replay on a new worker, and the reverse is also true. A query writes nothing to
history. A test proves this: it replays a history that the current code recorded.

**Memory.** A worker holds the event log two times per cached workflow (driver and workflow field).

**Security.** The query shows the same events that the outcome and the activity payloads already
hold. Redaction occurs before that point. There is no new exposure.

### Client side (`runner.rs`, new private module `live.rs`)

`run_streamed` does these steps:

1. In the caller's future: reject a deferred resume and load the session. Errors here stay an outer
   `Err`, as today.
2. Start a detached task (`tokio::spawn`, in the current tracing span) and return the stream.

The detached task does these steps:

1. Start the workflow. If the cancel token fires during the start, finish the start and then cancel.
2. Wait for the result. At the same time, handle the cancel and poll the query.
3. Send each new live event to the consumer. Do not record it in the session.
4. When the outcome arrives, record all of `outcome.events`, as today, and finalize the session.
5. Set the `FailureSlot`. Then send `outcome.events[sent..]` and the terminal event.

The session write thus occurs before the consumer can see the terminal event, as in `TokioRunner`.
Before the stream ends, the task releases the recorder and the session, then the `RunContext`. At the
end of the stream, the runner holds no reference to the session or the context, also after a failure.
The session content is the same as today in every case. If there is no outcome (infrastructure
failure), the session gets only the user message, as today.

Before step 5, the task compares the serialized sent events with the start of `outcome.events`. On a
difference, it logs one warning. The stream still sends `outcome.events[sent..]`. It can then have a
duplicate or a gap, but the session is correct.

The channel is unbounded. The log of one run is its limit, and a slow consumer must not delay the
session write.

**The wait loop.** `run` and `run_streamed` share one loop. `run` gives it no query, so it does not
poll. The loop uses `biased` selection with the result first. The cancel RPC becomes its own branch:
it does not block the result. If it fails, the loop logs a warning and tries again after 1 s. Today a
failed cancel RPC is lost. That is more serious for a detached task, so this change fixes it for both
methods. Polls continue after a cancel request, until the result arrives.

All cancel tries of one run use one request id. The retries stop on a permanent answer: `NotFound`,
`AlreadyExists`, `PermissionDenied`, `Unimplemented` or `InvalidArgument`. The loop then logs one
warning and continues to wait for the result. All other codes are tried again, also `Unauthenticated`,
because a token can be renewed.

### Poll schedule

- The first poll occurs after the minimum interval, 250 ms by default.
- A poll with no new events doubles the interval, up to the maximum, 2 s by default.
- A poll with new events resets the interval to the minimum. A page that has events
  and `has_more` causes an immediate next poll.
- One query RPC has a 5 s timeout and no SDK retry. Only one query is in flight at a time.
- The result always wins. A pending query is dropped when the result arrives.

### Query errors

| Error | Action |
|---|---|
| `NotFound`, `Rejected` | Stop polling. The run is at its end. Log at debug level. |
| `PermissionDenied`, `Unauthenticated`, `Unimplemented`, `PayloadConversion` | Stop polling. Log one warning. |
| `InvalidArgument` (the worker failed the query) | Stop after 3 in sequence, with one warning. Before that, treat it as the row below. |
| Every other error (timeout, `Unavailable`, ...) | Double the interval and continue. Log at debug level. |

After a stop, the other events arrive at the end of the run (buffered fallback).

A worker with an older version has no handler, and the server reports its failure as
`InvalidArgument`. The limit of 3 lets live delivery survive a mixed fleet and a query that arrives
before the first workflow task. The first live test confirms the real codes, for the local server
(1.33) and the CI server (CLI 1.8.2). The query uses `QueryRejectCondition::NotOpen`, so a closed
workflow gives `Rejected` and not a replay.

### End states

| Case | Result |
|---|---|
| Completed | The remaining events, which end with `RunCompleted`. |
| Agent failure | The slot holds the typed error. The log already ends with `RunFailed`. |
| Cancel or timeout | The canonical interrupt frame, unless the log ends with a terminal event. |
| Infrastructure failure (start failure, terminated workflow) | The stream ends with one `RunFailed`. The session gets only the user message, as today. |
| The wait for the result fails, but the workflow still runs | The same as an infrastructure failure. This weakness exists today, and this change does not fix it (see "Follow-up"). |
| Outcome shorter than the sent events (not expected) | Log a warning. Send only the terminal event. |
| The task stops with no terminal event (panic, runtime shutdown) | The stream adds one `RunFailed`, so `collect` never returns `Ok` for a cut run. The session write can be lost. |

The rules reuse `synthetic_terminal_event` and `append_synthetic_terminal`.

### A dropped stream

The run continues. The task stops the polls, waits for the result and writes the session. To stop the
run, fire the cancel token. The HTTP runtimes already do this with a `DropGuard`. Two limits go into
the docs:

- The process must stay alive until the run ends. If it stops, the workflow completes, but the
  session gets no write.
- The run can still write to the session after the drop. The rule "one writer per session" still
  applies. Only a drain to the end of the stream tells the host that the write is done.

`TokioRunner` differs: a dropped stream stops its run. Here the run is durable, and today a dropped
stream loses nothing. A drop thus does not request a cancel.

### Configuration (`TemporalRunnerConfig`)

- `with_live_poll_interval(min, max)`: `min` has a floor of 50 ms. `max` is at least `min`.
- `without_live_events()`: `run_streamed` uses the old path exactly. It returns only after the end
  of the run and the session write.

Live delivery is on by default. The new field is private, as `ctx_seed` is.

## Compatibility

`run_streamed` now returns before the run ends. Code that depends on "the run is complete and stored
when `run_streamed` returns" must use `without_live_events()` or drain the stream. The trait never
gave this guarantee, but the crate docs did. A `timeout` around the `run_streamed` call also no longer
limits the run. Use `RunConfig::timeout`. No public type or signature changes in a breaking way.

**Release class.** The change removes a documented guarantee, and it is on by default. The
PR thus uses `feat(runtime-temporal)!:`, and the crate and the facade get a breaking bump (the
cascade check needs both). Both CHANGELOGs get an `### Upgrade notes` entry with the three points:
the return time, the write after a drop and the `timeout`.

| Client | Worker | Result |
|---|---|---|
| new | new | live |
| new | old | buffered; one warning after 3 failed queries, none in a shorter run |
| old | new | buffered, as today |
| new | mixed | live, or buffered after 3 failed queries in sequence; a gap or a duplicate is possible if the workers record different events |

## Tests

**Unit tests, no server.** The task loop takes its result future and its query function as
parameters, so tests use fakes and paused tokio time (`test-util` as a dev feature).

- Order and no duplicates, for a result that arrives before, between and after polls.
- The result is not delayed by a query that never returns.
- Each row of the error table, and each row of the end-state table.
- The session is written before the terminal event is visible.
- A dropped stream stops the polls, and the session is still written.
- The interval growth and reset.
- A sent list that is not a prefix of the outcome: one warning, and a correct session.
- A cancel RPC that never returns, and one that fails first.
- The page function: offset, size limit, one large event, no terminal event, `has_more`.
- The configuration limits.

**Live tests (`temporal_live.rs`).**

- An event arrives while a tool is still blocked. The buffered path fails this test.
- The live event list equals the list from a run with `without_live_events()`.
- A worker crash in the middle of a tool call gives no duplicate event.
- A dropped stream still gives a stored session.
- A cancel after a streamed `ToolCallItem` ends the stream with `run cancelled`.
- A terminated workflow ends the stream with `RunFailed`, and the next run on the session works.
- A query before a worker runs: start the run, then start the worker. Events still arrive live.
- The existing test `streamed_model_failure_collects_the_typed_agent_error` still passes.

**Replay test.** Record one history with the code before this change. Replay it with the new code
through the SDK `WorkflowReplayer`. This needs no server.

The first implementation task is the live query test. No query was run against a server during the
design, so this test proves the SDK behavior before the other work starts.

## Documentation

- Crate docs: a new "Live events" section with the granularity limit, the cost, the drop semantics
  and the version table. Each poll is a query, and a worker must answer it. If the workflow is not in
  the worker cache, the worker replays its history first.
- "Upgrade Discipline and Determinism" in `lib.rs`: event log changes and a mixed fleet.
- The `run_streamed` doc comment, the module docs of `runner.rs`, the crate README and
  `docs/book/src/concepts/runtimes.md`.

## Follow-up (not in this change)

`get_result` can fail on a long server outage while the workflow still runs. The runner then reports a
failed run. This affects `run` and `run_streamed` today. SMA-1125 tracks it.

## Left to the builder

The names of private items, the split between `runner.rs` and `live.rs`, and the channel type.
