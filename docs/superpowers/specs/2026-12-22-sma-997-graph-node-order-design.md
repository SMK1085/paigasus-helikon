# SMA-997: GraphAgent keeps the tool round of each node together

Linear: [SMA-997](https://linear.app/smaschek/issue/SMA-997)

Base design: `docs/superpowers/specs/2026-12-21-sma-979-parallel-branch-order-design.md`
(called "the base design" here). It defines the terms **response**, **semantic
item**, **swallowed event**, **floor** and **ready at once**. This document
gives only the parts that are different for `GraphAgent`.

## Intent

`GraphAgent` (`crates/paigasus-helikon-core/src/graph.rs`) runs the nodes that
are ready at the same time. It merges their streams with a dynamic `SelectAll`
and yields each event when it arrives. The recorder stores the events in the
same order. So a stored tool round of node A can hold a message or a call of
node B. A later run then mixes two agents in one turn, and the OpenAI, LiteLLM
and Gemini translators can send a request that the API rejects.

A `GraphAgent` in a `ParallelAgent` branch has a second effect. The outer floor
sees one branch, so it cannot separate the nodes of the inner graph.

## Goals

- G1. In the stream of the graph, no event of another node comes between the
  first semantic item of a response of a node and the last `ToolOutputItem`
  that answers a call of that response. The `AgentUpdated` event that the graph
  emits for a node is an event of that node.
- G2. The relative order of the events of one node does not change. The
  `AgentUpdated` of a node comes before all other events of that node.
- G3. Each event that the graph yields today is yielded exactly once, if the
  run is not cancelled. The only added events are synthetic cancel results.
- G4. The nodes still run at the same time. A successor starts when its last
  predecessor ends, not when the events of the predecessor are yielded.
- G5. On a cancel or a timeout, the stored log keeps each round together. The
  semantic items that arrived before the cancel are in the stored log, up to
  the bound of the runner (see "Limits and non-goals").
- G6. G1 and G5 also hold for a graph in a `ParallelAgent` branch, for a
  `ParallelAgent` as a graph node, and for a graph as a graph node.
- G7. No node starts after a cancel. For a direct `run` caller, a cancel after
  the last node's `RunCompleted` still does not change the result, if no node
  failed (see "Terminal rule"). Under `TokioRunner`, such a run now ends
  `Completed` (see "Behaviour changes to document").

## Approaches

- **A. A second merge loop with shared parts (chosen).** `graph.rs` gets the
  floor, the cancel race and the drain. It uses `BranchFloor` and
  `poll_ready_now` with no change to their rules. The two loops also share small
  `pub(crate)` parts from `workflow.rs`: the loop bounds, `YieldOnce`, the
  drain of the ready events, and the `OnSubagentStop` calls (the race with the
  token, and the calls after the flush). These are the parts where two copies
  can become different by mistake. `ParallelAgent` changes only to
  call them, and its cancel drain polls each branch at least once.
  Cost: the two loops have a similar structure.
- **B. One merge driver for both agents.** This removes the similar code. But
  the start of a node occurs inside the loop only in `GraphAgent`, and the
  driver must yield events, call hooks and start nodes from one place. It also
  changes the `ParallelAgent` loop, which merged one day ago with many
  boundary tests. The risk is larger than the gain for this bug.
- **C. Let `GraphAgent` run each wave as a `ParallelAgent`.** This does not
  keep the scheduling. A node would wait for the full wave and not only for
  its predecessors.

Approach A follows the ticket ("reuse the `pub(crate)` `BranchFloor`
component").

## Design

### The floor in the graph

The graph makes `BranchFloor::new(n)`, with one index for each node. An index
that never starts has no entries, so it never holds the floor.

Each node stream already has an end marker (`(i, None)`). The bookkeeping of
the graph stays on arrival: `finals`, the usage sum, `state[<node>]`,
`terminal_seen`, `failed_nodes`, `skipped`, the in-degrees and `ready`. Then
the loop gives the event to `floor.offer(i, ev, &mut out)`, or the marker to
`floor.end(i, &mut out)`, and yields the events of `out`. The floor already
swallows `RunStarted`, `RunCompleted` and `RunFailed`, as the graph does today.

### `AgentUpdated` goes through the floor

`ParallelAgent` emits each `AgentUpdated` before its merge starts, so no round
is open then. `GraphAgent` starts a successor while other nodes run. If the
graph yields that `AgentUpdated` directly, two problems occur:

1. It can come inside the round of another node.
2. In a `ParallelAgent` branch, it can release the outer floor too early. The
   outer floor releases on an event that is not a semantic item when no call
   is open. That state exists between the head message and the first call of a
   response. A sibling branch can then put its events there.

So the graph gives `AgentUpdated` to the floor as the first event of the node:
`floor.offer(i, AgentUpdated { .. }, &mut out)`.

A successor starts after the `RunCompleted` of its last predecessor arrived.
So each event up to that `RunCompleted` has a lower arrival number than each
event of the successor. The floor takes the oldest queue head first. So these
events come before the events of the successor. A custom node can yield events
after its `RunCompleted`. This rule does not cover those events.

If another node holds the floor, the `AgentUpdated` waits, and the node starts
before the consumer sees the event. The graph does not wait for the consumer,
because that would stop the concurrency (G4).

### Start of a node

For each index in `ready`:

1. If the token is cancelled: go to the cancel path.
2. Offer `AgentUpdated` and yield the events of `out`.
3. If the token is cancelled: go to the cancel path. This keeps the rule that a
   consumer can cancel when it sees `AgentUpdated`. The rule holds only when the
   floor is free. If the event waits, the consumer cannot stop the node with it.
   The docs give the advice of `ParallelAgent`: use a `PreToolUse` hook or a
   permission rule.
4. Build the node input as today. Await `run(..)`, in a race with the cancel
   token. `run` is polled first. If the token wins, drop the `run` future and
   go to the cancel path. Without the race, a slow `run` holds the stream
   `Pending`, and the runner drops the queue. The flush can then yield the
   `AgentUpdated` of a node that did not start. This agrees with today, where the
   event also comes before `run`.
5. On `Ok`, push the tagged stream. On `Err`, do the bookkeeping of today and
   call `floor.end(i, &mut out)`. Yield the events of `out`.

A node that left `ready` but did not start because of a cancel sets the flag
`cut` (see "Terminal rule").

### The merge loop

As in the base design:

- `select(running.next(), cancel_fut)`, with the stream polled first. One
  pinned cancel future serves the full run. It is not polled again after it
  returned `Ready`.
- Each `OnSubagentStop` hook races the token. When the token wins, the graph
  records `(node, next hook index)` and goes to the cancel path after it gives
  the event to the floor. The bookkeeping of the event is complete before the
  first hook, in particular the release of the successors into `ready`.
- After `MAX_QUIET_EVENTS` (64) events in a row with no output, the loop gives
  control back to the executor once and checks the token.

For an end marker of a node with no terminal event, while the token is
cancelled, the loop first gives the marker to the floor. This closes the open
calls of the node. Then it sets `cut` and goes to the cancel path. Today the graph returns at that
point and drops the ready events of the siblings.

### The cancel path

1. Drain `running` with `poll_ready_now`, inside the span guard, with the bound
   `MAX_DRAIN_EVENTS` (4096). Before the first poll, make a new `SelectAll`
   from the same streams (see "Streams with no wake"). Do the bookkeeping that needs no wait. Record the
   hooks to fire. An end marker of a node with no terminal event sets `cut`.
   A successor can go into `ready`, but no node starts.
2. If the floor is not idle: `floor.cancel(&mut out)`.
3. Remove `TokenDelta`, `ReasoningDelta` and `ToolCallDelta` from `out`. Then
   yield the events of `out` with no `.await` between them. The reason is in
   "Deltas in the flush".
4. Fire the recorded hooks, best-effort.
5. Apply the terminal rule.

An empty `running` counts as ended.

### Streams with no wake

`SelectAll` polls only the streams that got a wake.
`CancellationToken::cancel` on another thread sets the flag first and sends the
wakes later. So the outer loop can see the flag before a nested agent gets its
wake. The drain then got `NotReady`, the outer agent ended, and the finished
events in the queue of the nested agent were lost.

So `drain_ready` first makes a new `SelectAll` from the same streams. A new
`SelectAll` polls each of its streams at least once. An ended stream is not in
the old set, so no stream gets a poll after its end. `ParallelAgent` also gets
this change, because it uses the same drain. This is necessary for G6, for a
graph in a `ParallelAgent` branch.

### Deltas in the flush

At a cancel or a deadline, `TokioRunner` takes at most 4096 events from the
agent stream (`controlled`, `MAX_DRAIN_EVENTS`). The drain of an outer
`ParallelAgent` or `GraphAgent` has the same bound. While node A holds the floor
in a long tool, node B and its successors can queue thousands of token deltas.
A flush with these deltas can reach the bound. The runner then loses finished
rounds of B, or records a cancel result for a call that did complete. On `main`
these events are stored, because each event is yielded when it arrives.

The recorder does not store deltas. So the flush does not yield them. A
finished message holds the same text. The text of a response that did not finish
is lost. A live consumer loses the deltas of the waiting nodes, but only after a
cancel.

The implementation showed that the flush is not the only place. The token can
fire while the loop yields a large `out`, or in the same poll as the last result
of node A. So the graph checks the token for each event at each yield point.
After a cancel it yields no delta. An event that is not yielded does not reset
the quiet counter. Else a node that is always ready could hide the cancel.

### Terminal rule

After the flush, the graph leaves through its normal end (aggregate
`RunFailed`, or the synthesized message and `RunCompleted`) only if `cut` is
false, `ready` is empty, and one of these is true:

- `running` ended.
- Each started node gave `RunCompleted`, and no node failed.

Else it ends with no terminal event. The second condition is necessary, because
a node can be `Pending` after its `RunCompleted`. For example, `LlmAgent` then
waits for the `OnRunComplete` hook. It does not cover a failed node, because
`LlmAgent` writes its typed error after it yields `RunFailed`.

The results:

| Case | Result |
|---|---|
| A cancel after the last node's `RunCompleted`, with no failed node | Aggregate output and `RunCompleted` |
| A cancel in a node whose successor waits | No terminal event; the successor does not start |
| A node cut by the cancel, with no terminal event | No terminal event |
| A cancel, then each started node stream ends at once, one with `RunFailed`; all other nodes are skipped | Aggregate `RunFailed` |
| The same, but a node stream is `Pending` at the cancel and fails later | No terminal event (today: aggregate `RunFailed`) |
| `run(..)` of the last node loses to the cancel | No terminal event |

At the normal end the floor is idle. A `debug_assert!` checks this.

### Text in the floor module

The module doc and the traces of `branch_floor.rs` say "`ParallelAgent`" and
"parallel floor". They change to words that fit both agents. The rules of the
floor do not change. The trace target stays `paigasus::core::workflow`.

## Behaviour changes to document

- The live output of a node, its `AgentUpdated` included, can wait while
  another node holds the floor.
- `state[<node>]`, `OnSubagentStop` and the start of a successor can come before
  the consumer sees the events of the node.
- A node that ends with an open call yields a synthetic `ToolOutputItem` with
  the cancel text in the live stream. This also occurs with no cancel, for
  example at an `OnHandoff` deny.
- After a cancel, the graph no longer waits for nodes that are not ready. It
  takes the events that are ready at once, flushes and ends. Today it waits
  until a node ends, if no other node is ready to start. So a node that ends a
  moment after the cancel no longer gives the graph a terminal event. This is
  visible to a direct `run` caller, to a workflow parent and to `AgentAsTool`.
  `TokioRunner` already drops a stream that is not ready.
- A cancel drops a `run(..)` future of a node that is not ready. Today the graph
  waits for it.
- After a cancel, the graph yields no deltas. A direct `run` caller sees this
  also for the node that holds the floor.
- A cancel can skip `OnSubagentStop`.
- Under `TokioRunner`, a cancel or a timeout can come after the last node gave
  `RunCompleted`, while that node still waits (for example in `OnRunComplete`).
  If no node failed, the run now ends `Completed`. Before, it gave
  `RunError::Cancelled` or the timeout error.
- `RunResult.last_call_usage` follows the yield order.
- A graph in a `ParallelAgent` branch can hold the outer floor for longer. It
  swallows the `RunCompleted` of a text-only node, so the outer floor stays held
  until the graph yields its next event.
- The queue has no size limit. A waiting node, and all its descendants, can do
  their full run in the queue. A host must not make the progress of a tool wait
  for a stream event of a sibling node.

## Limits and non-goals

- The runner and an outer agent take at most 4096 events of a flush. With the
  deltas removed, this is a bound on the other events. A larger flush loses the
  rest. `ParallelAgent` has the same limit and still flushes its deltas. That is
  a separate defect, and this ticket does not change it.
- The limits of the base design apply: custom nodes that emit `RunDeferred` or
  `RunStopped`, the queue size, and the bound of "ready at once".
- No repair of stored logs. No change to a translator, to
  `SessionRecorder::drain`, to a runner, or to the floor rules.
- No change to the behaviour of `ParallelAgent`, with one exception: its cancel
  drain polls each branch at least once (see "Streams with no wake").
- No change to the result of a node that ends with no terminal event and no
  cancel. Its successors do not start and the graph completes, as today.

## Tests

In `crates/paigasus-helikon-core/tests/graph.rs`. The helpers and mock agents of
`tests/workflow_parallel.rs` that both files need move to `tests/common`. The
round check skips `AgentUpdated` today. It gets an owner for that event, or the
tests check its position directly. Tests use signals to fix the order of events
and do not depend on the poll order of `SelectAll`.

1. Reproduction: two independent nodes, one with a head message and a parallel
   batch of two calls. G1 holds. This test must fail on `main` first.
2. Recorded log: feed the stream into a `SessionRecorder`, then `drain` and
   `project`. Each round is contiguous.
3. A successor starts while another root has an open round. Its `AgentUpdated`
   and its events are outside that round, and come after the events of its
   predecessor.
4. G4: the successor in test 3 ran before the round of the other root closed.
5. A graph in a `ParallelAgent` branch. A node waits between its head message and
   its first call until a successor of a different node starts. G1 holds for the
   outer stream. This test fails if `AgentUpdated` does not go through the floor.
6. A `ParallelAgent` as a graph node, and a graph as a graph node, each next to a
   node with a round.
7. Cancel with no runner: node A hangs in a tool with an open call, node B
   finished. B's events come out, A's synthetic result is directly after A's
   round, and there is no terminal event.
8. Cancel while `run(..)` of a successor hangs: the queue is flushed, with the
   `AgentUpdated` of that successor.
9. Cancel at the start check of a successor while the queue is not empty: the
   queue is flushed and the successor does not start.
10. Node A is cut with an open call and no terminal event, B has queued events,
    and both streams end. A's call is closed and B's events come out.
11. A slow `OnSubagentStop` hook does not hold the flush.
12. Each row of "Terminal rule", with these sequences for a chain P -> S:
    - P fires the token, is `Pending` with a self-wake, then gives
      `RunCompleted` in the drain. S does not start, no terminal event.
    - `run(..)` of S hangs and no other node runs. No terminal event.
    - The `OnSubagentStop` hook of P never returns. No terminal event.
    - A last node that is `Pending` after its `RunCompleted`: `RunCompleted`.
13. A cancel with more than 4096 queued deltas of B before a finished round of B:
    the flush holds the full round and no delta.
14. A node that is always ready does not hide a cancel, and the drain ends.
15. A graph as a graph node, with a cancel: G5 holds.

The existing tests in `graph.rs` pass with no change of an assertion.

In `crates/paigasus-helikon-runtime-tokio/tests/`, with real `LlmAgent` nodes
and the signal pattern of `parallel_cancel.rs`. Node B has a real tool round and
a successor C, so the queue holds a round and a queued `AgentUpdated`:

16. Cancel, with `run` and with `run_streamed`: the stored session holds the
    round of B, the message of C, and A's synthetic results directly after A's
    round. The result is `Cancelled`.
17. Timeout, with `run` and with `run_streamed`: the same assertions. The result
    is `TimedOut`.
18. Nested, with a cancel and with a timeout: a graph in a `ParallelAgent`
    branch, and a `ParallelAgent` as a graph node. G1 and G5 hold.

## Docs

- The rustdoc of `GraphAgent` and of its `run`: the floor rule, the delay, the
  start of a successor, the cancel flush, and the points of "Behaviour changes
  to document". Prose only, with no link to a private item.
- The rustdoc of `HookEvent::OnSubagentStop` (`hook.rs`): name `GraphAgent`, and
  say that a cancel can skip the hook.
- `docs/book/src/concepts/multi-agent-patterns.md`, section `GraphAgent`: the
  event order and the cancel.
- `docs/book/src/concepts/agent-loop.md`: the sentence about the flush of a
  `ParallelAgent` also names `GraphAgent`. The list of the steps that still run
  after a cancel says that `ParallelAgent` and `GraphAgent` can skip
  `OnSubagentStop`.
- The comment above `cancelled_root_stops_graph_before_sibling_successor_starts`
  in `tests/graph.rs` describes two checks. Correct it.
- No README describes the event order, so no README changes.

## Release

`fix(core): SMA-997 ...`. There is no public API change. release-plz gives core a
patch bump and cascades the facade. The new tests can also give runtime-tokio a
patch bump. No hand bump.

The `[Unreleased]` "Upgrade notes" of `crates/paigasus-helikon-core/CHANGELOG.md`
get the behaviour changes, as SMA-979 did.

## Changelog (spec challenge, 2026-12-22)

Verdict: APPROVE WITH CHANGES (no BLOCKER, 4 MAJOR, 9 MINOR, 2 QUESTION).
Folded in:

- MAJOR: a node that is `Pending` after its `RunCompleted` changed the result of
  a cancelled graph. The terminal rule now covers it. The change that stays
  (a node that ends after the cancel) is documented.
- MAJOR: queued deltas can push finished rounds over the 4096-event bound of the
  runner. The flush removes the deltas.
- MAJOR: tests for G6 (graph in graph, nested cancel and timeout).
- MAJOR: tests for two wrong versions of the terminal rule.
- MINOR: the end marker goes to the floor before the cancel path; the test
  helpers see `AgentUpdated`; node B has a real round; signals fix the test
  order; the limits of the start check and of the predecessor order are stated;
  three behaviour changes, three docs places and the upgrade notes are added.
- QUESTION: the `AgentUpdated` of a node that did not start is intended. The
  drain and the hook calls become shared parts.

Not folded in: none.

## Changelog (implementation, 2026-12-22)

- The delta rule applies to each yield point and not only to the flush (see
  "Deltas in the flush"). This is necessary for G5.
- The cancel drain lost the finished events of a nested agent that had no wake
  yet. `drain_ready` now polls each stream once, for `GraphAgent` and for
  `ParallelAgent` (see "Streams with no wake").
- A cancel or a timeout after the last `RunCompleted` can now give `Completed`
  under `TokioRunner`. "Behaviour changes to document", G7 and the terminal rule
  table now say this.
- New tests: a unit test of `drain_ready`, one graph test and one
  `ParallelAgent` test with a child that has no wake, and a runner test for a
  cancel after the last `RunCompleted`.
