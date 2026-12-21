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
  are the synthetic cancel results of "Cancel, timeout and a branch that
  ends with open calls".
- G4. The branches still run at the same time. Only the yield order changes.
  The bookkeeping of `ParallelAgent` (the state write `state[key]`, the
  `OnSubagentStop` hook, the usage sum, `finals`, `terminal_seen`,
  `saw_failure`) still happens when the event arrives, not when it is
  yielded.
- G5. On a cancel, the stored log keeps each round together, and the
  finished events of all branches that arrived before the cancel are in the
  stored log.
- G6. The fix also holds for a nested `ParallelAgent` (a branch that is
  itself a `ParallelAgent`).
- G7. For a single agent (no `ParallelAgent`), the stored log does not
  change, with one exception: on a timeout, the events that the agent yields
  at once after the runner fires its token are now stored (see "Timeout").
  Today the runner drops them.

## Design

### A synchronous floor component

The floor is a `pub(crate)` state machine with no async code, in a new
module `crates/paigasus-helikon-core/src/branch_floor.rs`:

- `BranchFloor::new(branches: usize)`
- `offer(&mut self, i: usize, ev: AgentEvent) -> Vec<AgentEvent>`: take one
  event of branch `i` in arrival order. Return the events that can be
  yielded now, in order.
- `end(&mut self, i: usize) -> Vec<AgentEvent>`: branch `i`'s stream ended.
- `cancel(&mut self) -> Vec<AgentEvent>`: close every open round and return
  everything that is left (see "Cancel").

`ParallelAgent` keeps its bookkeeping on arrival (G4) and then hands the event
to the floor. It yields what the floor returns. Unit tests drive the floor
with explicit arrival orders, so they do not depend on the poll order of
`select_all`.

### State

- `floor: Option<usize>`: the branch index that holds the floor.
- `open[i]: Vec<String>`: the call ids of branch `i` with no answer yet, in
  call order. A call id can repeat, so this is a list, not a set.
- `in_response[i]: bool`: branch `i` is inside a response.
- `queue: VecDeque<(usize, Entry)>`: the entries that wait, in arrival order.
  An entry is an event, or the end marker of a branch.
- `ended[i]: bool`: the end marker of branch `i` was processed.

### Processing one entry

Each entry goes through one rule, the **process** step. An entry of branch
`i` can be processed when `floor` is `None` or `Some(i)`, and the queue holds
no earlier entry of branch `i` (G2). Otherwise it goes to the back of the
queue. Swallowed events and end markers also go through the
queue, so they change the floor in branch order, not on arrival. The
process step does not yield a swallowed event or an end marker.

The process step for an event `ev` of branch `i`:

1. Take the floor:
   - `ModelUsage`, `MessageOutput`, `ToolCallItem` or `HandoffItem`: set
     `in_response[i] = true` and `floor = Some(i)`.
2. Track the calls:
   - `ToolCallItem { Item::ToolCall { call_id, .. } }`: push `call_id` to
     `open[i]`.
   - `ToolOutputItem { Item::ToolResult { call_id, .. } }`: remove the first
     entry equal to `call_id` from `open[i]`. A result with no open call
     changes nothing.
   - `RunDeferred { calls, .. }`: remove the call id of each deferred call
     from `open[i]`.
3. Release the floor, if `floor == Some(i)` and `open[i]` is empty and one of
   these is true:
   - `ev` is a `ToolOutputItem` (the last answer of the response).
   - `ev` is not a semantic item and not `ModelUsage` (for example
     `TurnStarted`, a delta of the next response, `PermissionDenied` after
     the last answer, or a terminal event).

   Then set `in_response[i] = false` and `floor = None`.
4. A terminal event (`ev.is_terminal()`) also closes the branch's open calls
   (see "A branch that ends with open calls").

A `MessageOutput` with no open calls keeps the floor, because the calls of the
same response can follow. The next event of the branch releases it: a
text-only response releases at the branch's next event (`TurnStarted` or a
terminal event). This adds a short delay for the siblings, and Sven accepts
delays (decision 1).

The end marker of branch `i` sets `ended[i] = true`, closes its open calls,
and releases the floor if branch `i` holds it.

After each process step that sets `floor` to `None`, the floor scans the queue
from the front. It processes each entry that can be processed now, and keeps
the others in their order. When a process step in the scan releases the floor
again, the scan starts again from the front. The scan ends when it reaches
the back of the queue with no change.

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
| `OnHandoff` deny, `MaxHandoffsExceeded` | Transfer calls, then `RunFailed` with no result. The terminal event closes the calls. |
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
then has nothing to close from a `ParallelAgent` except the round of a
branch whose stream the runner dropped, and the cancel path below closes
that round too. **`drain` does not change**, so G7 holds with no proof.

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

So `ParallelAgent` races the run's cancel token (`ctx.cancel()`, which the
branches share) against `merged.next()` in its merge loop. When the cancel
wins:

1. It polls `merged` while it is ready at once (`now_or_never`), and hands
   each event to the floor with its normal bookkeeping. This picks up the
   events that a branch, or a nested `ParallelAgent`, can give with no wait.
2. It calls `BranchFloor::cancel()`. This closes the open calls of the floor
   branch with synthetic results, then processes the queue with the floor
   rule. Each branch whose round stays open in the queue gets its synthetic
   results directly after its own round. Then it returns everything.
3. It yields these events with no `.await` in between, and returns with no
   terminal event (today's cancel rule).

Because the yields need no wait, `controlled()` (which polls the stream
first, `biased`) receives all of them before its next check.

Nested: an inner `ParallelAgent` does the same on the same token. The outer
one picks up the inner flush in step 1, because the inner stream is ready at
once.

With no runner (a direct `agent.run`), the consumer gets the same events.

### Timeout

Today, on a timeout, `controlled()` (`paigasus-helikon-runtime-tokio`) breaks
and does not fire any token. So `ParallelAgent` cannot flush, and its queue
is lost. The fix is in the runner:

1. `TokioRunner::run` and `TokioRunner::run_streamed` give the agent a child
   token of the run token: `let agent_cancel = cancel.child_token();` and
   `ctx.with_cancel(agent_cancel.clone())`, before `agent.run`. A cancel of
   the caller's token still reaches the agent at once (a child token is
   cancelled with its parent). The caller's token is never fired by the
   runner.
2. `controlled()` takes `agent_cancel` too. At the deadline it commits
   `RunInterrupt::TimedOut`, fires `agent_cancel`, then polls the stream
   while it is ready at once (`now_or_never`) and yields each event. It
   stops at the first `Pending` or at the end of the stream. Then it breaks.
3. The cancel branch of `controlled()` does the same drain of the events that
   are ready at once, after it commits `Cancelled`. (The `biased` poll order
   already gives `ParallelAgent` its flush in most cases; the drain makes it
   certain.)
4. The interrupt does not change: a timeout stays `TimedOut`, also if the
   stream ends during the drain. The end-of-stream branch still checks the
   caller's token, not `agent_cancel`, so a timeout is not reported as
   `Cancelled`.

The events from the drain go through the recorder as usual. So the stored
session holds the flush of `ParallelAgent`.

For a single `LlmAgent`, a timeout now fires its token. Today the stream is
dropped, which drops the tool futures. Now the agent can yield the events
that are ready at once before the drop. This is the exception in G7.

The Temporal runtime does not run a `ParallelAgent` stream: the agent runs
in its durable agent-loop workflow on the worker. So it needs no change. The
plan confirms this in the code.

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
- No public type changes. No new `AgentEvent` variant.
- Attribution of an assistant message uses its `agent: Some(..)` field, which
  `LlmAgent` always sets. The recorder's `current_agent` is not a branch
  attribution, today or after this change.

## Behaviour changes to document

- The live output of a branch can wait while another branch holds the floor.
- `state[key]` and `OnSubagentStop` of a waiting branch can come before its
  events reach the consumer (the bookkeeping stays on arrival).
- `RunResult.last_call_usage` follows the yield order, so it can name a
  different branch's last call than today.
- A host must not make tool progress wait on a stream event of a sibling
  branch. `ApprovalHandler::decide` is called on the branch's task, not from
  the stream, so it is not affected.
- Outside a response, the deltas of two branches can still interleave. The
  docs must not promise one block per branch.

## Limits

- A custom branch agent that emits `RunDeferred` or `RunStopped` passes it
  through, as today. The runner finalizes at the first terminal event, so
  sibling events that wait in the queue behind it are not stored. This is
  not possible for a built-in `LlmAgent` branch.
- The queue holds every event of the waiting branches, deltas included. A
  long tool in the floor branch lets the queue grow with the token deltas of
  the siblings. There is no bound.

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

## Tests

Unit tests of `BranchFloor` (in `branch_floor.rs`), with explicit arrival
orders:

1. Head message, then calls, with a sibling message between them: the sibling
   waits until the last result.
2. Text-only response: the floor holds until the branch's next event.
3. Floor hand-over: two branches with a round each; the second round starts
   after the first is answered.
4. Repeated call ids in two branches.
5. Stuck-floor case: branch B's calls and its `RunFailed` (no result) wait
   behind A's round. Assert that B's calls get synthetic results directly
   after them, that the floor is released, and that later events of A still
   come out.
6. An end marker with no terminal event, for a branch with an open call.
7. `cancel()`: the floor branch's open calls are closed first, then each
   queued round is closed after its own events.
8. Order and count: for each branch, the sub-sequence of its yielded events
   equals its input minus the swallowed events (G2, G3).
9. Handoff layout: transfer calls, `HandoffItem`, transfer results stay
   together.

Integration tests in `crates/paigasus-helikon-core/tests/workflow_parallel.rs`
with `MockAgent`. They assert only properties G1 to G3, not one exact
interleave:

10. Reproduction: branch A with a head message and a parallel batch of two
    calls, branch B with a message. This test must fail on `main` first.
11. Recorded log: feed the outer stream into a `SessionRecorder`, then
    `drain` and `project`. Each round is contiguous, and B's message is not
    inside A's round.
12. Nested: branch A is an inner `ParallelAgent` with two branches that each
    have a round; branch B is a plain agent. G1 holds for all rounds in the
    outer stream and in the projected log.
13. Bookkeeping: the state value of a waiting branch is set before its events
    are yielded.

Runner tests in `crates/paigasus-helikon-runtime-tokio`:

14. Cancel while the floor branch waits in a tool (a tool that waits on a
    signal that never comes), and a sibling has finished a message and a full
    round. Assert that the stored session holds the sibling's message and
    round, and the floor branch's synthetic results directly after its own
    round.
15. Timeout while the floor branch waits in a tool: the same assertions as
    test 14, the result is `RunInterrupt::TimedOut`, and the caller's token
    is not cancelled.
16. Timeout of a single `LlmAgent` in a tool that waits: the result is
    `TimedOut`, and the stored session is valid (each call has a result).
17. A cancel of the caller's token still reaches the agent (the child token
    is cancelled), and the result is `Cancelled`.

## Docs

- The rustdoc of `ParallelAgent`: replace "interleaving their events live"
  with the floor rule, the delay, and the points in "Behaviour changes to
  document".
- `docs/book/src/concepts/multi-agent-patterns.md`, section `ParallelAgent`:
  one paragraph about the event order and the delay.
- No crate README changes. No README describes the event order of
  `ParallelAgent`.

## Release

`fix(core): SMA-979 ...`. A behaviour change with no public API change.
release-plz gives core and `paigasus-helikon-runtime-tokio` a patch bump
each, and cascades the facade. No hand bump. The commits that touch
runtime-tokio use the scope `runtime-tokio`.

## Open points

None. Sven answered the three open points of the first pass on 2026-12-21
(decision 5).

## Changelog (spec challenge, 2026-12-21)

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
