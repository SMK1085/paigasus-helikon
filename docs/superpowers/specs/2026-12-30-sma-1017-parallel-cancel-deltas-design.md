# SMA-1017: ParallelAgent yields no deltas after a cancel

Date: 2026-12-30. Status: draft for review.

## Problem

While branch A of a `ParallelAgent` holds the floor, the events of the other
branches wait in a queue, deltas included. On a cancel or a deadline, the agent
yields the full queue. `TokioRunner` takes at most 4096 of these events
(`controlled`, `MAX_DRAIN_EVENTS`). The cancel drain of an outer
`ParallelAgent` or `GraphAgent` has the same bound. Queued deltas can thus take
the place of a finished tool round.

A throwaway test on `main` (`25a917d6`) confirmed this for a run timeout. A
hangs in a tool. B streams `n` token deltas, one tool round and an answer.

| `n` | Stored events of B |
| --- | --- |
| 4080 | the full round and the answer |
| 4090 | message, call, `tool call did not complete` (the call did complete) |
| 4091 | message only |
| 4092 and more | nothing |

The same run with a cancel of the caller token lost no event. In that case the
agent sees the token first, and its stream stays ready. The runner then takes
the events in its usual loop, which has no bound. By code reading, a nested
agent can lose events on a caller cancel too, because the drain of the outer
agent has the bound. A test must show this.

`GraphAgent` does not have the problem since SMA-997. It uses `may_yield` in
`graph.rs`, which gives `false` for a delta after a cancel.

## Goals

- G1. After the run token fired, `ParallelAgent` yields no `TokenDelta`,
  `ReasoningDelta` or `ToolCallDelta`. This also applies to the branch that
  holds the floor.
- G2. All other events, their order and the synthetic results do not change.
- G3. With no cancel, the stream does not change. Queued deltas still come out.
- G4. A skipped delta does not hide the cancel from the merge loop.
- G5. `ParallelAgent` and `GraphAgent` use the same rule from one function.

## Non-goals

- The bounds of the runner and of the drain do not change. A flush with more
  than 4096 other events can still lose events.
- The size of the queue does not change. Deltas still wait in memory.
- `drain_ready` still counts each event that it takes from the branch streams,
  deltas included. A branch with more than 4096 ready events that the agent did
  not take before the cancel can still lose the later ones.
- `LoopAgent`, `SequentialAgent` and `SwarmAgent` have no queue. They do not
  change.

## Approaches

- **A. Share `may_yield` and check it at each yield point (chosen).** Move the
  function from `graph.rs` to `workflow.rs`, next to the other shared parts
  (`drain_ready`, `fire_stop_hooks`). It covers a token that fires while the
  loop yields a large released queue. It is the rule that `GraphAgent` uses.
- **B. Drop the deltas in `BranchFloor::cancel`.** This is one place, but it
  misses two cases. The token can fire while the merge loop yields a released
  queue. It can also fire in the same poll as the last result of A. SMA-997
  found both cases during its implementation.
- **C. Do not count deltas in the runner bound.** The bound exists so that an
  agent that is always ready cannot keep the run from its end. An agent that
  yields deltas for ever would then have no bound.

## Design

### Code (`crates/paigasus-helikon-core`)

1. Move `may_yield` from `graph.rs` to `workflow.rs` as `pub(crate)`. The rule
   does not change. Its doc comment names both agents. `graph.rs` imports it.
2. In the merge loop of `ParallelAgent`, yield an event only if
   `may_yield(ctx.cancel(), &e)`. Count `quiet` as `GraphAgent` does: add 1 for
   each item, and set it to 0 only when an event is yielded. So a branch that is
   always ready and gives only skipped deltas reaches `MAX_QUIET_EVENTS`, and
   the loop looks at the token.
3. In the cancel flush, yield an event only if `may_yield(ctx.cancel(), &e)`.

`BranchFloor`, `drain_ready`, `MergeBook` and `TokioRunner` do not change. The
bookkeeping happens on arrival, so `state[key]`, usage and hooks do not change.

### Behaviour changes to document

- After a cancel, a consumer gets no more deltas of any branch. A direct `run`
  caller sees this too.
- A finished message or tool call holds the same content as its deltas. The
  text of a response that did not finish is lost for a live consumer. It was
  never in the stored log.
- A consumer can have a part of the deltas of a response before the cancel and
  then get the finished item with no further deltas. A client that shows only
  deltas then shows a part of the text or of the arguments. The AG-UI mapper is
  such a client. When no delta of the item came before, it builds the frames
  from the item. `GraphAgent` has the same behaviour.
- This can also occur in a run that ends with `RunCompleted`, if each branch
  already ended during the flush.

### Documentation

- `ParallelAgent` rustdoc, "Cancel": no deltas after a cancel, the lost text of
  an unfinished response, and the 4096-event bound of `TokioRunner`.
- `docs/book/src/concepts/multi-agent-patterns.md`, "ParallelAgent": the same
  facts in the paragraph about a cancel.
- `crates/paigasus-helikon-core/CHANGELOG.md`, `[Unreleased]`: a "Fixed" entry
  and an "Upgrade notes" entry.
- No README edit: the public API, the features and the crate list do not change.

### Release

The change is `fix(core)` with no new public API. There is no hand bump.
release-plz makes the version bump.

## Tests

Write each behaviour test first and see it fail on the current code.

Runner tests in `paigasus-helikon-runtime-tokio/tests/parallel_cancel.rs`. The
round agent of `graph_cancel.rs` moves to `tests/common/mod.rs` and gets a
number of leading deltas.

1. Flat, timeout: B queues 5000 deltas before its finished round. The stored log
   holds the closed round of A, then the full round and the answer of B. It
   fails before the fix. Also in the streamed form.
2. Nested, caller cancel: the agent with the 5000 queued deltas is a
   `ParallelAgent` in a branch of an outer `ParallelAgent`, and a sibling of the
   outer agent holds the outer floor. The round of B is stored in full. If this
   test does not fail before the fix, keep it as a guard and say so in the PR.

Core tests in `paigasus-helikon-core/tests/workflow_parallel.rs`, each the
mirror of a `GraphAgent` test:

3. The flush holds none of the three delta types and keeps the round of B.
4. The token fires while the agent yields a large released queue: no delta comes
   after the cancel, and the round of B is complete.
5. The token fires in the poll that gives the last result of A: same result.
6. The floor is free and B is always ready: skipped deltas do not hide the
   cancel (G4), and no delta comes out after it.
7. No cancel: each queued delta comes out (G3).

The existing `ParallelAgent` and `GraphAgent` tests stay green with no change to
their assertions.
