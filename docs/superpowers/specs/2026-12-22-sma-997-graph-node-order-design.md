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
  events that arrived before the cancel are in the stored log.
- G6. G1 and G5 also hold for a graph in a `ParallelAgent` branch, for a
  `ParallelAgent` as a graph node, and for a graph as a graph node.
- G7. No node starts after a cancel. The rule for the terminal event of a
  cancelled graph does not change (see "Terminal rule").

## Approaches

- **A. A second merge loop with shared parts (chosen).** `graph.rs` gets the
  floor, the cancel race and the drain. It uses `BranchFloor` and
  `poll_ready_now` with no change to their rules. The loop bounds and
  `YieldOnce` in `workflow.rs` become `pub(crate)`, so that both loops use one
  definition. Cost: the two loops have a similar structure.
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
So each event of a predecessor has a lower arrival number than each event of
the successor (the end marker, which yields nothing, can be higher). The floor
takes the oldest queue head first. So the events of a predecessor always come
before the events of its successor.

If another node holds the floor, the `AgentUpdated` waits, and the node starts
before the consumer sees the event. The graph does not wait for the consumer,
because that would stop the concurrency (G4).

### Start of a node

For each index in `ready`:

1. If the token is cancelled: go to the cancel path.
2. Offer `AgentUpdated` and yield the events of `out`.
3. If the token is cancelled: go to the cancel path. This keeps the rule that a
   consumer can cancel when it sees `AgentUpdated`.
4. Build the node input as today. Await `run(..)`, in a race with the cancel
   token. `run` is polled first. If the token wins, drop the `run` future and
   go to the cancel path. Without the race, a slow `run` holds the stream
   `Pending`, and the runner drops the queue.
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

An end marker of a node with no terminal event, while the token is cancelled,
sets `cut` and goes to the cancel path. Today the graph returns at that
point and drops the ready events of the siblings.

### The cancel path

1. Drain `running` with `poll_ready_now`, inside the span guard, with the bound
   `MAX_DRAIN_EVENTS` (4096). Do the bookkeeping that needs no wait. Record the
   hooks to fire. An end marker of a node with no terminal event sets `cut`.
   A successor can go into `ready`, but no node starts.
2. If `running` did not end: `floor.cancel(&mut out)`.
3. Yield the events of `out` with no `.await` between them.
4. Fire the recorded hooks, best-effort.
5. Apply the terminal rule.

An empty `running` counts as ended.

### Terminal rule

The graph leaves through its normal end (aggregate `RunFailed`, or the
synthesized message and `RunCompleted`) only if all of these are true:
`running` ended, `cut` is false, and `ready` is empty. Else it ends with no
terminal event.

This gives the results of today for these cases:

| Case | Result |
|---|---|
| A cancel after the last node's terminal event | Aggregate output and `RunCompleted` |
| A cancel in a node whose successor waits | No terminal event; the successor does not start |
| A node cut by the cancel, with no terminal event | No terminal event |
| A cancel, then each started node ends, one with `RunFailed`; all other nodes are skipped | Aggregate `RunFailed` |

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
  until a node ends, if no other node is ready to start.
- A cancel can skip `OnSubagentStop`.
- `RunResult.last_call_usage` follows the yield order.
- The queue has no size limit. A host must not make the progress of a tool wait
  for a stream event of a sibling node.

## Limits and non-goals

- The limits of the base design apply: custom nodes that emit `RunDeferred` or
  `RunStopped`, the queue size, and the bound of "ready at once".
- No repair of stored logs. No change to a translator, to
  `SessionRecorder::drain`, to a runner, or to the floor rules.
- No change to the behaviour of `ParallelAgent`.
- No change to the result of a node that ends with no terminal event and no
  cancel. Its successors do not start and the graph completes, as today.

## Tests

In `crates/paigasus-helikon-core/tests/graph.rs`. The helpers of
`tests/workflow_parallel.rs` that check rounds move to `tests/common`, so both
files use them.

1. Reproduction: two independent nodes, one with a head message and a parallel
   batch of two calls. G1 holds. This test must fail on `main` first.
2. Recorded log: feed the stream into a `SessionRecorder`, then `drain` and
   `project`. Each round is contiguous.
3. A successor starts while another root has an open round. Its `AgentUpdated`
   and its events are outside that round, and come after the events of its
   predecessor.
4. G4: the successor in test 3 ran before the round of the other root closed.
5. A graph in a `ParallelAgent` branch, with a successor that starts between
   the head message and the first call of another node. G1 holds for the outer
   stream. This test fails if `AgentUpdated` does not go through the floor.
6. A `ParallelAgent` as a graph node, next to a node with a round.
7. Cancel with no runner: node A hangs in a tool with an open call, node B
   finished. B's events come out, A's synthetic result is directly after A's
   round, and there is no terminal event.
8. Cancel while `run(..)` of a successor hangs: the queue is flushed.
9. Cancel at the start check of a successor while the queue is not empty: the
   queue is flushed and the successor does not start.
10. A slow `OnSubagentStop` hook does not hold the flush.
11. The four cases of "Terminal rule". The existing cancel tests in `graph.rs`
    pass with no change.
12. A node that is always ready does not hide a cancel, and the drain ends.

In `crates/paigasus-helikon-runtime-tokio/tests/`, with real `LlmAgent` nodes
and the signal pattern of `parallel_cancel.rs`:

13. Cancel, with `run` and with `run_streamed`: the stored session holds B's
    round and A's synthetic results directly after A's round. The result is
    `Cancelled`.
14. Timeout: the same assertions. The result is `TimedOut`.

## Docs

- The rustdoc of `GraphAgent` and of its `run`: the floor rule, the delay, the
  start of a successor, the cancel flush, and the points of "Behaviour changes
  to document". Prose only, with no link to a private item.
- `docs/book/src/concepts/multi-agent-patterns.md`, section `GraphAgent`: the
  event order and the cancel.
- `docs/book/src/concepts/agent-loop.md`: the sentence about the flush of a
  `ParallelAgent` also names `GraphAgent`.
- No README describes the event order, so no README changes.

## Release

`fix(core): SMA-997 ...`. There is no public API change. release-plz gives core a
patch bump and cascades the facade. No hand bump.
