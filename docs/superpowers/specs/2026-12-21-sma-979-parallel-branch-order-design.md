# SMA-979: ParallelAgent keeps the tool round of each branch together

Linear: [SMA-979](https://linear.app/smaschek/issue/SMA-979/parallelagent-records-the-events-of-its-branches-interleaved-so-a)

## Intent

`ParallelAgent` (`crates/paigasus-helikon-core/src/workflow.rs`) merges the
event streams of its branches with `futures::stream::select_all` and yields
each event when it arrives. `SessionRecorder::observe`
(`crates/paigasus-helikon-core/src/session.rs`) appends the events in the same
order. So the stored log can hold this order:

`ToolCalled a1, a2` (branch A), `ToolReturned a1`, an assistant message or a
call of branch B, `ToolReturned a2`.

The same problem occurs one step earlier. One model response yields
`ModelUsage`, then one `MessageOutput` (text, reasoning or provider data),
then each `ToolCallItem` (`loop_state.rs`, `ExecutingTools`). Each event is a
separate `yield`. So a message of branch B can also come between the head
message of A's response and A's calls. The translators attach a call to the
assistant message before it (OpenAI Chat `tool_calls`, Anthropic
`tool_use` under the last assistant message), so A's calls then go under B's
message.

A later run that reads this history mixes two agents in one turn. Since
PR #507 the Anthropic and Bedrock translators accept the open-round shape,
but they put the text of branch B into the turn of branch A. The OpenAI,
LiteLLM and Gemini translators do not have the PR #507 change, so they can
still send a request that the API rejects.

A second form: on a cancel or a timeout, `SessionRecorder::drain` appends the
synthetic cancel result of an unanswered call at the end of the log, after the
events of the other branches.

This change fixes the order at the source. It does not change the
translators.

## Why the fix must be in ParallelAgent

The recorder cannot tell which branch an event comes from:

- `AgentEvent::ToolCallItem` and `AgentEvent::ToolOutputItem` carry no agent
  name.
- Call ids can repeat between branches (two branches with the same model can
  both use `call_0`).

So no reorder in `drain` or in `project()` can be correct from the shape of
the log alone. A repair of that type was already rejected for the SMA-810
handoff results, for the same reason. Only `ParallelAgent` knows the branch
index of each event, because it tags each branch stream before the merge.

## Decisions (Sven, 2026-12-21)

1. **Approach A: a floor in `ParallelAgent`.** One branch at a time can hold
   the floor. While a branch holds the floor, the events of all other
   branches wait in a queue. The live output of the other branches is
   delayed. Sven accepts this.
2. **All events wait**, the raw deltas (`TokenDelta`, `ReasoningDelta`,
   `ToolCallDelta`) included.
3. **Cancel path.** On cancel, `ParallelAgent` flushes its queue with the
   floor rule, and the synthetic cancel result of an unanswered call is
   directly after its round, not at the end of the log.
4. **Scope.** See "Goals" and "Non-goals".

5. **GATE 1 answers (Sven, 2026-12-21, after the first spec challenge).**
   - `GraphAgent` goes to a follow-up ticket,
     [SMA-997](https://linear.app/smaschek/issue/SMA-997).
   - The timeout is fixed in this ticket, in `paigasus-helikon-runtime-tokio`
     (see "Timeout").
   - `ParallelAgent` yields synthetic cancel results in the live stream
     (see "A branch that ends with open calls").

**How decision 3 is done.** Decision 3 asked for a `drain` change: put the
synthetic cancel result directly after its round. The spec challenge showed
that `drain` cannot find the end of a round from the shape of the log. Two
call runs can be adjacent (a branch that ends with an open call, then the
queued round of another branch with no head message), and call ids can
repeat between branches. So `ParallelAgent` closes each open round itself,
when the branch ends, and `drain` does not change. The result is the one that
decision 3 asks for. Sven accepted this on 2026-12-21.

## Terms

- A **response** of a branch: the events of one model response, from its
  `ModelUsage` to the last `ToolOutputItem` that answers one of its calls.
  `LlmAgent` emits these in this order: `ModelUsage`, at most one
  `MessageOutput`, each `ToolCallItem`, then the events of the tool phase
  (`PermissionDenied`, `ToolOutputItem`, and for a handoff `HandoffItem`
  between the transfer calls and the transfer results).
- A **semantic item**: `MessageOutput`, `ToolCallItem`, `ToolOutputItem`,
  `HandoffItem`. These are the events that the recorder stores.
- The branch's **swallowed** events: `ParallelAgent` never yields a branch's
  `RunStarted`, `RunCompleted` or `RunFailed` (`workflow.rs`, the merge
  loop). It still processes them.

## Goals

- G1. In the outer stream, no event of another branch comes between the
  first semantic item of a response of a branch and the last
  `ToolOutputItem` that answers a call of that response.
- G2. The relative order of the events of one branch does not change.
- G3. Each event of each branch that `ParallelAgent` yields today is yielded
  exactly once. The swallowed events stay swallowed. The only added events
  are the synthetic cancel results of "A branch that ends with open
  calls".
- G4. The branches still run at the same time. Only the yield order changes.
  The bookkeeping of `ParallelAgent` (the state write `state[key]`, the
  `OnSubagentStop` hook, the usage sum, `finals`, `terminal_seen`,
  `saw_failure`) still happens when the event arrives, not when it is
  yielded.
- G5. On a cancel or a timeout, the stored log keeps each round together, and the
  finished events of all branches that arrived before the cancel are in the
  stored log.
- G6. The fix also holds for a nested `ParallelAgent` (a branch that is
  itself a `ParallelAgent`), also on a cancel and on a timeout.
- G7. For a single agent (no `ParallelAgent`), the stored log does not
  change, with one exception: on a cancel or a timeout, the events that the
  agent yields at once after the token fires are now stored. Today the runner
  drops them. Example: an `AgentAsTool` that wraps a `ParallelAgent` now gives
  its "sub-agent run was cancelled" result, where today the stored log has
  the synthetic text of `drain`.

## Design

### A synchronous floor component

The floor is a `pub(crate)` state machine with no async code, in a new
module `crates/paigasus-helikon-core/src/branch_floor.rs`:

- `BranchFloor::new(branches: usize)`
- `offer(&mut self, i: usize, ev: AgentEvent, out: &mut Vec<(usize, AgentEvent)>)`:
  take one event of branch `i` in arrival order. Append the events that can
  be yielded now, in order, each with its branch index.
- `end(&mut self, i: usize, out: &mut Vec<(usize, AgentEvent)>)`: the end
  marker of branch `i`.
- `cancel(&mut self, out: &mut Vec<(usize, AgentEvent)>)`: close every open
  round and append everything that is left (see "Cancel").

`ParallelAgent` keeps its bookkeeping on arrival (G4) and then hands the event
to the floor. It yields the events of `out` (without the index). Unit tests
drive the floor with explicit arrival orders, so they do not depend on the
poll order of `select_all`.

**The end marker.** `select_all` does not tell when one stream ends. So each
tagged branch stream is
`s.map(move |ev| (i, Some(ev))).chain(stream::once(future::ready((i, None))))`.
`(i, None)` is the end marker. It is ready at once after the last event of
the branch.

### State

- `floor: Option<usize>`: the branch index that holds the floor.
- `open[i]: Vec<String>`: the call ids of branch `i` with no answer yet, in
  call order. A call id can repeat, so this is a list, not a set.
- `queue[i]: VecDeque<(u64, Entry)>`: the entries of branch `i` that wait,
  each with a global arrival number. An entry is an event, or the end marker.
- `next_seq: u64`: the next arrival number.
- `ended[i]: bool`: the end marker of branch `i` was processed.

### Processing one entry

Each entry goes through one rule, the **process** step. An entry of branch
`i` can be processed when `floor` is `None` or `Some(i)`, and `queue[i]` is
empty (G2). Otherwise it goes to the back of `queue[i]`. Swallowed events and
end markers also go through the queue, so they change the floor in branch
order, not on arrival. The process step does not yield a swallowed event or
an end marker.

The process step for an event `ev` of branch `i`, in this order:

1. Take the floor:
   - `ModelUsage`, `MessageOutput`, `ToolCallItem` or `HandoffItem`: set
     `floor = Some(i)`.
2. Track the calls:
   - `ToolCallItem { Item::ToolCall { call_id, .. } }`: push `call_id` to
     `open[i]`.
   - `ToolOutputItem { Item::ToolResult { call_id, .. } }`: remove the first
     entry equal to `call_id` from `open[i]`. A result with no open call
     changes nothing.
   - `RunDeferred { calls, .. }`: remove the call id of each deferred call
     from `open[i]`.
3. Yield `ev`, unless it is a swallowed event.
4. If `ev` is terminal (`ev.is_terminal()`): append a synthetic result for
   each call in `open[i]` (see "A branch that ends with open calls"), clear
   `open[i]`, and release the floor if `floor == Some(i)`. Stop here.
5. Release the floor, if `floor == Some(i)` and `open[i]` is empty and one of
   these is true:
   - `ev` is a `ToolOutputItem` (the last answer of the response).
   - `ev` is not a semantic item and not `ModelUsage` (for example
     `TurnStarted`, a delta of the next response, or `PermissionDenied` after
     the last answer).

The end marker of branch `i` does step 4 (synthetic results for the open
calls, release) and sets `ended[i] = true`.

A `MessageOutput` with no open calls keeps the floor, because the calls of the
same response can follow. The next event of the branch releases it: a
text-only response releases at the branch's next event (`TurnStarted` or a
terminal event). This adds a short delay for the siblings, and Sven accepts
delays (decision 1).

**After a release**, the floor processes the queued entries. It takes the
branch whose first queued entry has the lowest arrival number, among the
branches that can be processed now, and processes that entry. It repeats
until no queued entry can be processed. This keeps the arrival order where it
can, and it is the same order as a scan from the front of one global queue.

Invariant: an ended branch with no queued entries never holds the floor. Its
end marker is its last entry, and the marker releases the floor.

Example (A's response has a head message and two calls):

| Arrival | Yield today | Yield with the floor |
|---|---|---|
| A `ModelUsage` | A `ModelUsage` | A `ModelUsage` (A takes the floor) |
| A `MessageOutput` | A `MessageOutput` | A `MessageOutput` |
| B `MessageOutput b` | B `MessageOutput b` | (B waits) |
| A `ToolCall a1` | A `ToolCall a1` | A `ToolCall a1` |
| A `ToolCall a2` | A `ToolCall a2` | A `ToolCall a2` |
| B `RunCompleted` | (swallowed) | (B waits) |
| A `ToolResult a1` | A `ToolResult a1` | A `ToolResult a1` |
| A `ToolResult a2` | A `ToolResult a2` | A `ToolResult a2`, floor released, then B `MessageOutput b` (B's `RunCompleted` is processed, not yielded) |

### Event kinds that were checked

| Event or path | Effect on the floor |
|---|---|
| Head `MessageOutput` before the calls | Takes the floor (at `ModelUsage` or at the message). |
| `PermissionDenied` (`agent.rs`, tool phase) | Inside the round; the floor holds. |
| A call that does not run in the normal path | `LlmAgent` emits a "did not run" result; the round closes. |
| A cut batch (cancel before the tools run) | The calls stay open; "A branch that ends with open calls" closes them. |
| Handoff in `LlmAgent` or a `SwarmAgent` branch | Transfer calls, `HandoffItem`, transfer results, then `AgentUpdated { target }`. The floor holds through `HandoffItem` and releases at the last transfer result. The SMA-810 layout stays together. |
| `OnHandoff` deny, `MaxHandoffsExceeded`, depth limit, unknown target | Transfer calls, then `RunFailed` with no result. Step 4 closes the calls and releases the floor at the terminal event. |
| Output guardrail trip, structured-output repair turn | Checked against `agent.rs` and `loop_state.rs` in the second challenge; no early release. |
| `ApprovalRequested` | Only the deferral path emits it, and a branch cannot defer (`context.rs`, `subagent_child` sets `deferred_tool_calls: false`). |
| `UserMessageInjected`, `RunStopped` | An `LlmAgent` branch cannot emit them (a branch has no turn checkpoint). A custom agent can; see "Limits". |
| `RunDeferred` from a custom branch | Removes the deferred calls from `open[i]`. See "Limits". |

### A branch that ends with open calls

When a branch's terminal event or its end marker is processed and `open[i]`
is not empty, the floor yields one synthetic `ToolOutputItem` for each open
call, in call order, before it releases the floor. The text is the existing
cancel text (`CANCELLED_TOOL_CALL_TEXT`, "tool call did not complete (run
cancelled/timed out)"). The constant moves to a place that both `session.rs`
and `branch_floor.rs` can use, with no change to its value.

Thus each round in the outer stream is closed before the floor moves to a
different branch. Today's `drain` (append the synthetic results at the end)
then has nothing to close from a `ParallelAgent`. **`drain` does not
change.**

This replaces the first draft's change to `drain`. That change had to find the
end of a round from the shape of the log, and it failed for two adjacent call
runs and repeated call ids.

### Cancel

The runner drops the agent stream on a cancel. `controlled()` in
`paigasus-helikon-runtime-tokio` polls the stream first, but it breaks as soon
as the stream is `Pending` and the token has fired. A branch that waits in a
tool is `Pending`. So a queue in `ParallelAgent` that is not yielded at once
is lost, and with it the finished messages and tool rounds of the other
branches. Those tools can have side effects.

So the merge loop of `ParallelAgent` waits on two things: `merged.next()` and
the cancel token. It makes one `ctx.cancel().clone().cancelled_owned()`
future before the loop and pins it. It polls `merged.next()` first
(`futures_util::future::select(merged.next(), &mut cancelled)`; core has no
`select_biased!`). So an event that is ready wins over the cancel.

When the cancel wins:

1. **Ready events.** It polls `merged` while events are ready at once (see
   "Ready at once"), and hands each event to the floor with the bookkeeping
   that needs no wait (usage, `finals`, the state write, `terminal_seen`,
   `saw_failure`). It records the branches that need `OnSubagentStop`.
2. **End reached.** If step 1 reaches the end of `merged` (each branch
   ended), the loop leaves through its normal end. The normal end decides the
   result as today: no terminal event if a branch has no terminal event,
   else the aggregate output and the outer terminal event.
3. **Flush.** Else it calls `BranchFloor::cancel()`. This closes the open
   calls of the floor branch with synthetic results, then processes the
   queued entries with the floor rule and with the floor released at each
   branch boundary. Each branch whose round stays open in the queue gets its
   synthetic results directly after its own round.
4. It yields these events with no `.await` in between. Then it fires the
   recorded `OnSubagentStop` hooks as best-effort, and returns with no
   terminal event. The runner can drop the stream while a hook waits, so a
   cancel can skip `OnSubagentStop`.

The `OnSubagentStop` awaits of the normal loop also race the cancel token.
When the token wins during a hook, the hook future is dropped and the loop
goes to the cancel path. Without this, a slow hook leaves the stream
`Pending`, and the runner drops the queue.

Because the yields need no wait, `controlled()` (which polls the stream
first, `biased`) receives all of them before its next check.

Nested: an inner `ParallelAgent` does the same on the same token. The outer
one picks up the inner flush in step 1, because the inner stream is ready
with no wait.

With no runner (a direct `agent.run`), the consumer gets the same events.

### Ready at once

`now_or_never` is not enough on `select_all`. `FuturesUnordered` can return
`Pending` and wake itself while ready tasks stay in its queue (it yields after
two self-wakes or one pass over all tasks). So "poll while ready at once"
means: poll with a waker that records a wake. On `Pending`, poll again if the
waker was woken during that poll. Stop on a `Pending` with no wake, or after
1024 polls in a row with a self-wake (a guard against a stream that always
wakes itself). The same helper is used in `ParallelAgent` (core) and in
`controlled()` (runtime-tokio). Core keeps its own copy; runtime-tokio
uses its own copy or a `#[doc(hidden)]` core helper (the plan decides; no
public API).

### Timeout and in-run cancels

Today, on a timeout, `controlled()` breaks and does not fire any token. So
`ParallelAgent` cannot flush, and its queue is lost. The fix is in the
runner:

1. **Child token.** `TokioRunner::run` and `TokioRunner::run_streamed` give
   the agent a child token of the caller's token:
   `let agent_cancel = cancel.child_token();` and
   `ctx.with_cancel(agent_cancel.clone())`, before `agent.run`.
   `load_unless_cancelled` still uses the caller's token. A cancel of the
   caller's token reaches the agent at once (a child token is cancelled with
   its parent).
2. **In-run cancels keep today's meaning.** Hooks, permission policies and
   turn checkpoints call `ctx.cancel().cancel()`. This now fires only
   `agent_cancel`. So `controlled()` races `agent_cancel.cancelled()` (not
   the caller's token), and checks `agent_cancel.is_cancelled()` at the end
   of the stream. When it sees a cancel of `agent_cancel` that is not its own
   timeout, it also fires the caller's token. Thus the host sees the same
   token state as today after an in-run cancel, and the run result is
   `Cancelled` as today.
3. **Deadline.** At the deadline, `controlled()` commits
   `RunInterrupt::TimedOut`, fires `agent_cancel` (not the caller's token),
   then yields the events that are ready at once. Then it breaks.
4. **Cancel arm.** After it commits `Cancelled`, the cancel arm also yields
   the events that are ready at once, then breaks.
5. **Terminal event in the drain.** A terminal event that the drain yields
   wins over the interrupt, as a terminal event in the same poll does today
   (SMA-421, `effective_interrupt`). The run then ends with that terminal
   event. The `Runner::run` docs (`runner.rs`) change: "a terminal event that
   the agent yields with no wait after the deadline also wins".

These existing tests must pass with no change (they use in-run cancels):
`cancel_between_turns_makes_no_second_model_call`,
`cancel_between_turns_skips_the_turn_checkpoint`,
`cancel_in_turn_start_hook_makes_no_model_call`, the three
`CancelOnFirstPreToolUse` tests (`tests/cancel_boundaries.rs`),
`cancel_in_recheck_runs_no_approved_call` (`tests/deferred.rs`),
`terminal_then_late_cancel_reports_completed` (`tests/run_control.rs`), and
the `CancelOnRunCompleteHook` test in `tests/run_streamed.rs`.

The events from the drain go through the recorder as usual. So the stored
session holds the flush of `ParallelAgent`.

The Temporal runtime needs no change: `TemporalRunner` never calls
`Agent::run`; the agent runs in its durable agent-loop workflow on the
worker (confirmed by the second challenge, `runtime-temporal/src/runner.rs`).

### Observability

`tracing::debug!(target: "paigasus::core::workflow", ...)` when the floor
moves to a different branch with a non-empty queue, and at the cancel flush,
with the queue length. No new span.

## Invariants that stay true

- The aggregate output (`final_output`, the sorted-key JSON message) and the
  outer `RunCompleted` or `RunFailed` come last, as today. At that point the
  queue is empty (each branch ended, and each end marker released the
  floor). A `debug_assert!` checks this.
- The `AgentUpdated` events that `ParallelAgent` emits before it starts each
  branch are not branch events. They are yielded at once, as today.
- `ParallelAgent` still rejects a resume, and the depth and duplicate-key
  checks do not change.
- The documented terminal rule of `ParallelAgent` on a cancel does not
  change (cancel step 2).
- No public type changes. No new `AgentEvent` variant.
- Attribution of an assistant message uses its `agent: Some(..)` field, which
  `LlmAgent` always sets. The recorder's `current_agent` is not a branch
  attribution, today or after this change.

## Behaviour changes to document

- The live output of a branch can wait while another branch holds the floor.
  A nested `ParallelAgent` can hold the outer floor longer: it swallows the
  `RunCompleted` of an inner text-only branch, so the outer floor holds until
  the inner agent yields its next event.
- `state[key]` and `OnSubagentStop` of a waiting branch can come before its
  events reach the consumer (the bookkeeping stays on arrival).
- On a cancel, `OnSubagentStop` can be skipped.
- `RunResult.last_call_usage` follows the yield order, so it can name a
  different branch's last call than today.
- A branch that ends with an open call yields a synthetic `ToolOutputItem`
  with the cancel text in the live stream. This also occurs with no cancel:
  an `OnHandoff` deny, `MaxHandoffsExceeded`, the depth limit or an unknown
  handoff target in a branch. Today this text is only in the stored log.
- A host must not make tool progress wait on a stream event of a sibling
  branch. All branches run in the one task that polls the `ParallelAgent`
  stream.
- Outside a response, the deltas of two branches can still interleave. The
  docs must not promise one block per branch.
- `TokioRunner`: a timeout now fires the agent's token (a child of the
  caller's token), so models and tools see a cancel at the deadline. The
  caller's token is not fired by a timeout. An in-run cancel still fires the
  caller's token, as today.
- `TokioRunner`: the events that the agent yields with no wait after a cancel
  or a deadline are now stored, and a terminal event among them wins.

## Limits

- A custom branch agent that emits `RunDeferred` or `RunStopped` passes it
  through, as today. The runner finalizes at the first terminal event, so
  sibling events that wait in the queue behind it are not stored. This is
  not possible for a built-in `LlmAgent` branch.
- The queue holds every event of the waiting branches, deltas included. A
  long tool in the floor branch lets the queue grow with the token deltas of
  the siblings. There is no bound.
- "Ready at once" stops after 1024 self-woken polls in a row. A stream that
  always wakes itself can then lose events. No stream in the SDK does this.

## Non-goals

- No repair of logs that are already stored. They hold no branch identity, so
  no repair can be correct. The Anthropic and Bedrock translators accept the
  old shape since PR #507. The OpenAI, LiteLLM and Gemini translators can
  still reject a stored log with the old shape.
- No new public event variant and no branch tag in `AgentEvent` or
  `SessionEvent`.
- No change to any translator, and no change to `SessionRecorder::drain`.
- No change to `SequentialAgent`, `LoopAgent` or `SwarmAgent`. They run one
  child at a time.
- `GraphAgent` has the same defect (`graph.rs` runs ready nodes at the same
  time with a dynamic `SelectAll`). The follow-up
  [SMA-997](https://linear.app/smaschek/issue/SMA-997) fixes it with
  `BranchFloor`.
- No change to the Temporal runtime.

## Tests

Unit tests of `BranchFloor` (in `branch_floor.rs`), with explicit arrival
orders. The output carries the branch index, so a test can split it by
branch:

1. Head message, then calls, with a sibling message between them: the sibling
   waits until the last result.
2. Text-only response: the floor holds until the branch's next event.
3. Floor hand-over: two branches with a round each; the second round starts
   after the first is answered.
4. Repeated call ids in two branches, also for the synthetic results.
5. Stuck-floor case: branch B's calls and its `RunFailed` (no result) wait
   behind A's round. Assert that B's calls get synthetic results directly
   after them, that the floor is released, and that later events of A still
   come out.
6. A terminal event with open calls and no end marker yet: the floor is
   released at the terminal event.
7. An end marker with no terminal event, for a branch with an open call.
8. `cancel()`: the floor branch's open calls are closed first, then each
   queued round is closed after its own events.
9. Order and count: for each branch, the sub-sequence of its yielded events
   equals its input minus the swallowed events (G2, G3).
10. Handoff layout: transfer calls, `HandoffItem`, transfer results stay
    together.

A unit test of the "ready at once" helper: a `select_all` of more than two
ready streams gives all their events.

Integration tests in `crates/paigasus-helikon-core/tests/workflow_parallel.rs`
with `MockAgent`. They assert only properties G1 to G3, not one exact
interleave:

11. Reproduction: branch A with a head message and a parallel batch of two
    calls, branch B with a message. This test must fail on `main` first.
12. Recorded log: feed the outer stream into a `SessionRecorder`, then
    `drain` and `project`. Each round is contiguous, and B's message is not
    inside A's round.
13. Nested: branch A is an inner `ParallelAgent` with two branches that each
    have a round; branch B is a plain agent. G1 holds for all rounds in the
    outer stream and in the projected log.
14. Bookkeeping: the state value of a waiting branch is set before its events
    are yielded.
15. A cancel after all branches ended with a terminal event: the result is
    the aggregate output and `RunCompleted`, as today.

Runner tests in `crates/paigasus-helikon-runtime-tokio`. Each uses real
`LlmAgent` branches with scripted models, so the queue is really used: B's
model waits for a signal that A's tool sends when it starts, and A's tool
waits for a signal that never comes. The test cancels (or the deadline
comes) after a hook that only sends a notice sees B's `OnSubagentStop`.

16. Cancel, with `run` and with `run_streamed`: the stored session holds B's
    message and round, and A's synthetic results directly after A's round.
    The result is `Cancelled`.
17. Timeout, with `run` and with `run_streamed`: the same assertions; the
    result is `TimedOut`, and the caller's token is not cancelled.
18. Nested under a cancel and under a timeout: branch A is an inner
    `ParallelAgent`. G1 and G5 hold in the stored session (G6).
19. Timeout of a single `LlmAgent` in a tool that returns when its token
    fires: the result is `TimedOut`, and the stored log holds the tool's
    real result.
20. In-run cancel: a hook calls `ctx.cancel().cancel()`. The result is
    `Cancelled`, and the caller's token is cancelled (as today).
21. A terminal event yielded in the drain after the deadline wins.
22. The existing runtime-tokio tests named in "Timeout and in-run cancels"
    pass with no change.

## Docs

- The rustdoc of `ParallelAgent`: replace "interleaving their events live"
  with the floor rule, the delay, the cancel flush, and the points in
  "Behaviour changes to document". Update its cancel paragraph
  (`workflow.rs`).
- `docs/book/src/concepts/multi-agent-patterns.md`, section `ParallelAgent`:
  one paragraph about the event order and the delay.
- `docs/book/src/concepts/agent-loop.md`, the cancel and timeout part: the
  timeout fires the agent's token; the events ready at once are stored.
- The rustdoc of `controlled()` and of `TokioRunner::run` /
  `run_streamed` (`runtime-tokio/src/lib.rs`), and the `Runner::run` docs
  (`core/src/runner.rs`) about the terminal event after a deadline.
- No crate README changes. No README describes the event order of
  `ParallelAgent` or the timeout mechanics. `check-book-sync.sh` does not
  check text like this, so the plan reviews these pages by hand.

## Release

`fix(core): SMA-979 ...`. A behaviour change with no public API change.
release-plz gives core and `paigasus-helikon-runtime-tokio` a patch bump
each, and cascades the facade. No hand bump. The commits that touch
runtime-tokio use the scope `runtime-tokio`.

A patch bump fits runtime-tokio: the host-visible token state does not
change (in-run cancels still reach the caller's token, a timeout does not
fire it), and the result types do not change. The new parts are a cancel at
the deadline for the agent, and more stored events.

## Open points

None. Sven answered the three open points of the first pass on 2026-12-21
(decision 5).

## Changelog (first spec challenge, 2026-12-21)

Verdict: NEEDS REWORK. Folded in:

- The floor starts at the first event of the response (`ModelUsage` or the
  head message), not at the first call (BLOCKER).
- Cancel: `ParallelAgent` races the cancel token and flushes with no wait,
  because the runner drops a `Pending` stream (BLOCKER). Timeout is open
  point 2; Sven chose the runner fix (decision 5).
- Swallowed events and end markers go through the queue in branch order, so
  a queued branch cannot hold the floor for ever (BLOCKER).
- The `drain` change is removed. `ParallelAgent` closes open calls itself when
  a branch ends (BLOCKER). Sven accepted this (decision 5).
- `GraphAgent` is named; follow-up SMA-997 (MAJOR, decision 5).
- The floor is a synchronous component with unit tests on explicit arrival
  orders; the integration tests assert only properties; runner tests added
  (MAJOR).
- G3 and the test words now account for swallowed events; the rule order is
  explicit; the attribution claim is corrected; the queue bound is stated;
  custom `RunDeferred`/`RunStopped`, hook timing, `last_call_usage`, the
  approval contract and a tracing target are documented; an event table is
  added (MINOR).

Not folded in: none.

## Changelog (second spec challenge, 2026-12-21)

Verdict: APPROVE WITH CHANGES (1 BLOCKER, 3 MAJOR, 11 MINOR, 4 QUESTION).
The challenger found no response shape that releases the floor too early,
and confirmed that first-pass items 1, 3, 4 and 5 are closed. Folded in:

- BLOCKER: with a child token, `controlled()` did not see an in-run cancel
  (hooks, policies, checkpoints), so nine runtime-tokio tests would fail or
  hang. `controlled()` now races and checks `agent_cancel`, and mirrors an
  in-run cancel to the caller's token. The tests are named as must-pass.
- MAJOR: awaited `OnSubagentStop` hooks could leave the stream `Pending` in
  the cancel path. The cancel path now does only no-wait bookkeeping, yields
  the flush first, then fires the hooks best-effort. The hook awaits of the
  normal loop race the token.
- MAJOR: the cancel race could change a finished run to `Cancelled`. The
  race polls `merged.next()` first, and a drain that reaches the end leaves
  through the normal end, so the documented terminal rule holds.
- MAJOR: in-run cancels would no longer reach the host's token. Fixed by the
  mirror in the BLOCKER fix, so there is no semantic change to document.
- MINOR: the terminal step now releases the floor (rule order); the end
  marker source is specified; the floor output carries the branch index;
  `in_response` is removed; one pinned cancel future, per-branch queues with
  arrival numbers, and an out-parameter cut the cost per delta; the G7
  exception covers cancel and `AgentAsTool`; the synthetic text with no
  cancel, the nested delay, the timeout cancel and the "one task" wording are
  documented; the docs list adds `agent-loop.md`, `controlled()`, the
  `ParallelAgent` cancel paragraph and `Runner::run`; tests added for
  `run_streamed`, nested cancel and timeout, a real queue, an in-run cancel,
  a token-aware tool, and the terminal event in the drain.
- MINOR: `now_or_never` on `select_all` can stop early. The "ready at once"
  helper polls again after a self-wake, so G6 is not weakened to best-effort.

Questions of the challenger, resolved in the spec (Sven can change them):

- A terminal event in the drain after the deadline: it wins (`Ok`), as a
  terminal event in the same poll does today (SMA-421).
- `OnSubagentStop` on a cancel: best-effort, after the flushed events.
- Patch bump for runtime-tokio: yes; see "Release".
- Text of the synthetic result for a branch that failed with no cancel: the
  existing cancel text, as `drain` already stores today. Documented.

Not folded in: none.
