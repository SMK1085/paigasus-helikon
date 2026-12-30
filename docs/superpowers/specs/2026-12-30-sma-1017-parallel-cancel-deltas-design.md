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

In this run, a cancel of the caller token lost no event. The queue was full
before the cancel, so the stream of the agent stayed ready, and the runner took
the events in its usual loop, which has no bound. A caller cancel can lose events
in two other cases (by code reading):

- The queue still fills when the token fires. The agent gives control back after
  64 quiet events, and the runner then starts its bounded drain.
- The agent is nested. The drain of the outer agent has the bound.

`GraphAgent` does not have the problem since SMA-997. It uses `may_yield` in
`graph.rs`, which gives `false` for a delta after a cancel.

## Goals

- G1. After the run token fired, `ParallelAgent` yields no `TokenDelta`,
  `ReasoningDelta` or `ToolCallDelta`. This also applies to the branch that
  holds the floor.
- G2. For a run with `LlmAgent` branches, all other events, their order and the
  synthetic results do not change, except that lost events are now kept. See the
  third non-goal for the limit.
- G3. With no cancel, the stream does not change. Queued deltas still come out.
- G4. A skipped delta does not hide the cancel from the merge loop.
- G5. `ParallelAgent` and `GraphAgent` use the same rule from one function.

## Non-goals

- The bounds of the runner and of the drain do not change. A flush with more
  than 4096 other events can still lose events.
- The size of the queue does not change. Deltas still wait in memory.
- `drain_ready` counts each event that it takes from the branch streams, deltas
  included. This gives one new limit. Today, with a free floor, each delta that
  is yielded sets `quiet` to 0, so a direct caller gets all ready events of a
  branch after a cancel. With this change, 64 skipped deltas start the drain, and
  the drain stops at 4096 events. A finished round behind more than about 4160
  ready deltas is then lost. This needs a custom agent, or a model that gives
  items after the token fired, which the `Model` contract forbids. `GraphAgent`
  has the same limit.
- The delta consumers in `runtime-agentcore` do not change here. See "Effect on
  delta consumers".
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
- **D. Merge the queued deltas after a cancel.** The agent joins the deltas of
  one response into one event for each type and call id. Consumers keep all text.
  But the issue asks for "do not yield" and for the `GraphAgent` rule. This
  approach needs new merge code and a change to `GraphAgent`, or the two agents
  get different rules. It also does not bound deltas that alternate in type or
  call id. It is the better choice only if live text after a cancel is important.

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

- After each cancel or timeout, a consumer gets no more deltas of any branch. This
  also applies to a small queue, which came out in full before. A direct `run`
  caller sees this too.
- A finished message or tool call item holds the full content. The text of a
  response that did not finish is lost for a live consumer. It was never in the
  stored log.
- This can also occur in a run that ends with `RunCompleted`: when each branch
  ended during the flush, and when the token fires while the agent yields a
  released queue and all branches are done.

### Effect on delta consumers

A consumer that joins deltas must take the text from the finished item when it
did not get all deltas. The two consumers in `runtime-agentcore` do not do this
in each case. `GraphAgent` causes the same effects on `main` since SMA-997.

- **A2A** (`a2a/rpc.rs`, `drive`): after the first `TokenDelta` of the run, it
  ignores each `MessageOutput`. So the finished messages of the waiting branches
  are not in the artifact of a cancelled or timed-out task. Before this change
  they were there.
- **AG-UI** (`agui/map.rs`): `streamed_text` is one flag for all branches. If a
  branch gave a part of its deltas before the cancel, the client can get the
  partial message and then the full message, or only the partial message. If only
  a sibling gave deltas, the message can be missing. A tool call with a part of
  its argument deltas keeps the partial arguments.

The stored session is correct in all these cases. The correction of the two
consumers is a separate issue for both agents, because it changes a different
crate and also applies to `GraphAgent`. The upgrade notes name both effects.

### Documentation

- `ParallelAgent` rustdoc. "Cancel": no deltas after a cancel, the lost text of
  an unfinished response, and the 4096-event bound of `TokioRunner`. "Event
  order": the waiting events come out when the floor is free, but no deltas after
  a cancel.
- The code comment at the flush in `workflow.rs` says that a runner gets all of
  the events. Correct it: a runner takes a bounded number.
- `docs/book/src/concepts/multi-agent-patterns.md`, "ParallelAgent": the same
  facts in the paragraphs about the event order and about a cancel.
- `crates/paigasus-helikon-core/CHANGELOG.md`, `[Unreleased]`: a "Fixed" entry
  and an "Upgrade notes" entry.
- No README edit: the public API, the features and the crate list do not change.

### Release

The change is `fix(core)` with no new public API. There is no hand bump.
release-plz makes the version bump.

## Tests

Write each behaviour test first and see it fail on the current code. Test 7 is a
guard for G3 and passes before the fix.

Runner tests in `paigasus-helikon-runtime-tokio/tests/parallel_cancel.rs`. The
round agent of `graph_cancel.rs` moves to `tests/common/mod.rs` and gets a number
of leading deltas. These are `ReasoningDelta` events, because the label of a
message holds its full text. The tests use `#[tokio::test(start_paused = true)]`,
so the 200 ms deadline fires only when all agents wait. A slow machine then cannot
give the same failure as the bug. Each test asserts that B stopped before it
checks the labels.

1. Flat, timeout: B queues 5000 deltas before its finished round. The stored log
   holds the closed round of A, then the full round and the answer of B. Also in
   the streamed form.
2. Nested, with a caller cancel and with a timeout: an inner `ParallelAgent`
   holds the hanging A and B with the 5000 deltas. A sibling S of the inner agent
   holds the outer floor. Signals fix the order: S opens its round, then A opens
   its round, then B runs. This needs a gated form of `hanging_agent`. The log
   holds the round of S first, and the round of B in full. Both forms must fail
   before the fix. A pass means that S did not hold the outer floor, and the test
   is wrong.

Core tests in `paigasus-helikon-core/tests/workflow_parallel.rs`, each the mirror
of a `GraphAgent` test. The helpers `Step`, `Script`, `hanging`, `token_delta` and
`assert_no_delta_and_the_round_of_b` move from `tests/graph.rs` to
`tests/common/mod.rs`.

3. The flush holds none of the three delta types and keeps the round of B.
4. The token fires while the agent yields a large released queue: no delta comes
   after the cancel, and the round of B is complete.
5. The token fires in the poll that gives the last result of A: same result.
6. The floor is free and B is always ready: skipped deltas do not hide the
   cancel (G4), and no delta comes out after it.
7. No cancel: each queued delta comes out (G3).

The existing `ParallelAgent` and `GraphAgent` tests stay green with no change to
their assertions.

## Challenge record

A review by a second agent gave "approve with changes" with no blocker.

- Folded in: the A2A effect, the correct AG-UI effects, paused time for the
  runner tests, a nested test that must fail first, the timeout form of the
  nested test, the limits of G2 and of the drain, the `RunCompleted` case, the
  other texts that state the old behaviour, the test helpers, and approach D.
- Not folded in: a correction of the A2A and AG-UI consumers in this change. It
  is a separate issue.
