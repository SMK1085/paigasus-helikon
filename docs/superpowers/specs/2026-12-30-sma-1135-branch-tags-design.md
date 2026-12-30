# SMA-1135: live events name their branch

Date: 2026-12-30. Status: draft, waits for approval.

## Problem

`ParallelAgent` and `GraphAgent` run branches at the same time. Their events do not
say which branch sent them. The two agents know the branch index of each event, but
drop it at the `yield` (`workflow.rs` and `graph.rs`, `for (_, e) in out.drain(..)`).

- The live text of two branches is mixed: `Hel`, `Wor`, `lo`, `ld` gives
  `HelWorlold`. The stored A2A artifact has the same fault.
- After a cut (a cancel or a timeout), SMA-1131 matches deltas to a message by text.
  Equal words in two branches can go missing or come twice.
- Two branches can use one provider call id. AG-UI then cannot always connect a
  `ToolCallItem` to its deltas.

## Goals

- G1. A consumer of the event stream knows the exact branch path of each event.
- G2. No breaking change of the Rust API. A run with no `ParallelAgent` and no
  `GraphAgent` gives the same events as today.
- G3. AG-UI: each branch has its own messages, calls and steps, with
  `subagentRunId`. No text of two branches is in one message.
- G4. A2A: each branch has its own artifact. No text of two branches is in one
  artifact.
- G5. After a cut, A2A and AG-UI complete each finished message of the two core
  agents exactly: no missing text and no repeated text.
- G6. The markers do not remove other events from the flush after a cancel.

## Non-goals

- No path element for `SequentialAgent`, `LoopAgent`, `SwarmAgent` and handoffs. They
  do not run in parallel.
- No events of an agent that runs as a tool. `AgentAsTool` collects them, as today.
- No AG-UI `SUBAGENT_STARTED`, `SUBAGENT_FINISHED` or `SUBAGENT_ERROR`. Core has no
  event for the end of a branch, and AG-UI demands a closing event for each
  announcement. AG-UI permits tags with no announcement: "A producer MAY attribute
  events without announcing anything". The CUSTOM frame `helikon.agent_updated` with
  the tag gives the agent name.
- No change of the Temporal runtime. It runs only a plain `LlmAgent`, and its events
  hold no deltas, so it never sends a marker.
- No change of the CLI REPL.

## Approaches

- **A. A marker event (chosen by Sven).** `BranchChanged { path }` names the source of
  all events that follow. It does not break Rust code, because `AgentEvent` is
  `#[non_exhaustive]`. Consumers keep state, and a bounded log must restore it.
- **B. A `branch` field on the events.** Each event is complete. It breaks each
  custom agent that builds these variants. It also needs a breaking release of core
  and of each crate that depends on it.

## Design: core

### The event

```rust
/// The source of the events that follow changed.
BranchChanged {
    /// The path of the new source, from the outermost agent. Empty: the run itself.
    path: Vec<String>,
},
```

On the wire: `{"type":"branch_changed","path":["research","web"]}`. A path element is
the branch key of a `ParallelAgent` or the node name of a `GraphAgent`. The variant is
not terminal.

### The contract (rustdoc of the variant)

1. A stream starts at the empty path.
2. The path applies to each event after the marker, until the next marker. A terminal
   event always ends the run, whatever the path is.
3. The events of one path come from agents that run one after the other.
4. An event at a path means that all branches below that path ended. The same branch
   can start again later, for example in a `LoopAgent`. That is a new invocation.
5. A marker can come with no event of its branch after it, for example when a cancel
   fires at that moment.
6. An agent that sends markers returns to the empty path before its own events. It
   also does so before its stream ends, except when a cancel cuts it.
7. An agent that merges the streams of other agents must add its own path element to
   the markers of an inner stream. An agent that runs one agent at a time forwards
   them.

A custom agent that merges streams and sends no markers continues to work as today.
Its events all have the path of that agent.

### `BranchTracker` (new, public, in core)

```rust
/// Folds an event stream into the path of its current source.
#[derive(Debug, Clone, Default)]
pub struct BranchTracker { /* path */ }

impl BranchTracker {
    pub fn new() -> Self;
    /// Call this for each event, in order. `true` if the event is a marker.
    pub fn observe(&mut self, event: &AgentEvent) -> bool;
    /// The path of the last observed event.
    pub fn path(&self) -> &[String];
}
```

The consumers in this repository use it. The facade gets it through the existing
re-export of core.

### Sending the markers

A crate-private `BranchTags` (new file `branch_tags.rs`) belongs to one run of a
`ParallelAgent` or a `GraphAgent`. It holds the key of each branch, the inner path of
each branch and the path that the consumer has now.

- `take(i, event)`: for a marker of branch `i`, it stores the inner path and gives
  nothing. It gives each other event back.
- `mark(source)`: the source is a branch or the agent itself. If the path of the
  consumer differs, it gives the marker to yield.

Each place that yields does this: `take`, `may_yield`, `mark`, yield the marker, check
`may_yield` again, yield the event. The second check is necessary because the consumer
can fire the token while it gets the marker. A delta must not come after a cancel.

- `ParallelAgent` sends the `AgentUpdated` of a branch at the path of that branch.
  `GraphAgent` already sends it as an event of the node.
- Events of the agent itself use the empty path: the synthesized `MessageOutput`,
  `RunCompleted` and `RunFailed`. `RunStarted` comes first, so it needs no marker.
- A marker is lazy. It comes only directly before an event with a different path.

**The floor.** `BranchFloor::process` gives a marker of a branch out at once and
changes no floor state. Without this rule, a marker of a nested agent would release
the floor in the middle of a tool round. A marker of a waiting branch stays in the
queue of that branch, in order.

### The bounds of the cancel flush

`drain_ready` in core and the drain of `TokioRunner` each take at most 4096 events. A
marker counts only if the event directly before it in that drain was also a marker. So
the flush holds as many other events as today. A stream of only markers still stops.
`MAX_QUIET_EVENTS` does not change, because a marker that `take` keeps gives no output.

### Consumers in core

`SessionRecorder` and `RunResultStreaming::collect` ignore the marker. `RunResult.events`
holds it. The two `every_variant` guards and the count "Twenty-one variants" change.

## Design: `runtime-axum` and `runtime-actix`

All transports pass the marker on. The SSE event name is `branch_changed`.

The `EventLog` keeps at most `max_events_per_run` events and removes the oldest. A
removed marker must not be lost:

- The log observes each removed event with a `BranchTracker`, and it notes if one was a
  marker.
- `read_from` with a cursor before `first_seq` then puts one marker with the path of
  the first kept event in front. It does this only if a marker was removed and the
  first kept event is not a marker. `next_cursor` does not count it.

A run with no markers gets no extra event. The two crates have the same code, so both
get the same change and the same tests.

## Design: `runtime-agentcore`

`/invocations` and `/ws` of the HTTP protocol pass the marker on.

### Text: `DeltaLedger` becomes one small state for each path

The subsequence match, the marks, the tags and `CutSignal` go away. In one path the
deltas are in order, so the text of a message starts with the join of its deltas.

State of a path: `open`, the join of the deltas that no message has claimed. State of
the run: the finished texts, the previous message, "a delta with text came", and "an
`AgentUpdated` came since the previous message".

`finish(text, agent)` at path P uses the first rule that applies:

1. **The answer of a workflow agent.** The message is the first event at P after an
   event below P. If the text is equal to a finished text: `Complete`. Else: `Summary`.
2. **`open` is not empty, and the text starts with it:** `Rest` from the end of `open`,
   or `Complete` if nothing is left. `open` becomes empty.
3. **`open` is not empty, and the text does not start with it:** `Complete`. The first
   `text.len()` bytes of `open` go away, up to the next character boundary. This is for
   a custom agent that changed its text, or that merges streams with no markers.
4. **A repeat of an agent with no markers.** The present rules `repeats_previous`
   (`Complete`) and `is_summary` (`Summary`) stay for this case.
5. Else: `Rest` from 0.

An event at P removes the state of each path below P (contract, point 4).

The rules do not read the cut signal, so a late consumer gives the same output.

### AG-UI

`EventMapper` keeps the state of the run: ids of the thread, the counters, the used
tool call ids and `ended`. All other fields move to a new `BranchState`, one for each
path: the open text, the open call, the parent message, the call occurrences, the
buffers, the sent arguments, the held chunks, the handoff count and the open step.

- `BranchChanged` gives no frame. It selects the `BranchState`.
- Each frame of a path that is not empty gets `subagentRunId`. One function adds it to
  the finished frames. `RUN_*` frames never get it.
- The id is `sub-{uuid of the mapper}-{n}`, new for each invocation of a branch. AG-UI
  forbids a second use in one run. So the id goes away with the `BranchState`.
- Items of two branches can be open at the same time. AG-UI 1.0 permits this: "A
  producer MAY interleave them freely". In one branch, one call span is open at a time,
  as today.
- When an event at P removes the states below P, the mapper first closes their open
  items, in the order in which the branches first came. The end of a run does the same
  for all states.
- `agui_id_of(call_id)` looks in the current branch first, then in the other branches in
  the order in which they first came.
- The used tool call ids stay global. So two branches with one provider id get
  different `toolCallId` values, and each `ToolCallItem` finds its own deltas.
- The completion of a cut call no longer needs the cut signal. It still needs the
  recorded name and no replaced occurrence. `json_tail` gives nothing for complete
  arguments, so the frames of a normal call do not change.

### A2A

- The path selects an artifact. The empty path keeps the id and name `agent_response`.
  Another path gets the id `agent_response-{n}`, with `n` from 2 in the order of the
  first text. Its name is `agent_response/` plus the path elements, joined with `/`.
  The name is for people and can repeat. The id is unique in the run.
- Text goes to its artifact as `artifact-update` frames, as today.
- A new invocation of a branch (a loop) appends to the artifact of the same path.
- `Summary` goes out only if the run gave no delta with text, as today. It goes to the
  artifact of the workflow agent.
- The task stores one artifact for each path with text: first the empty path, then the
  others in the order of `n`. The stored `artifact_id` is now the id of the live
  frames. Today it is a random UUID that no frame names.

## Compatibility

| Reader | Effect |
| --- | --- |
| Rust code with a `match` on `AgentEvent` | None. The enum is `#[non_exhaustive]`. |
| Rust code that counts events or compares a full sequence | It sees the markers of parallel agents. |
| An older Rust client that parses the JSON into `AgentEvent` | It fails on `branch_changed`. Update the client first. |
| A JSON client | It gets a new `type`. It must ignore a type that it does not know. |
| AG-UI client with no support for subagents | It ignores the field, and all messages are in one thread. |
| A2A client that reads only the first artifact | For a parallel agent, it can see one branch only. |
| Temporal, stored sessions | None. |

The path makes branch keys and node names visible to clients. `AgentUpdated` already
shows the agent names. The rustdoc says so.

## Limits to document

- A custom agent that merges streams and sends no markers has one path. After a cut,
  the rest of a message can then be missing. In a normal run, its text goes out as
  today, mixed.
- A custom agent that changes the text that it streamed: the changed part does not go
  out.
- A custom agent that breaks point 4 of the contract can get a repeated message and a
  new `subagentRunId`.
- A bounded HTTP log counts the markers as events.
- An unfinished response has no message. Its missing text stays lost, as today.

## Documents

- Rustdoc: the variant, `BranchTracker`, `ParallelAgent`, `GraphAgent`, `RunResult`,
  the module docs of `map.rs`, `rpc.rs` and `delta_ledger.rs`.
- Book: `agent-loop.md` (event list, and an example with `BranchTracker`),
  `multi-agent-patterns.md` (event order), `runtimes.md` (HTTP, A2A, AG-UI).
- README of `runtime-axum`, `runtime-actix` and `runtime-agentcore`, also the paragraph
  "Concurrent agents map imperfectly".
- `[Unreleased]` in the CHANGELOG of each changed crate, with upgrade notes from the
  compatibility table.

## Release

One PR: `feat(core): SMA-1135 …`. No breaking change and no hand bump. Each changed
crate is already released, so release-plz bumps all of them in one release PR.

## Tests

Write each behaviour test first and see it fail.

1. **`BranchTags` and `BranchTracker`:** lazy markers, nested paths, return to the
   empty path, serde round trip of the variant.
2. **Floor:** a nested marker does not release a held floor. It stays in order in the
   queue.
3. **`ParallelAgent` and `GraphAgent`:** a shared test helper folds the stream and
   checks the source of each event against the text of the event. Cases: two streaming
   branches, a tool round, a parallel agent in a branch, a parallel agent in a graph
   node, a sequence with a parallel agent and then an `LlmAgent`, a loop, a failed
   branch.
4. **Cancel:** no delta after a cancel that fires while the consumer gets a marker.
   A flush with 4096 non-delta events from alternating branches keeps all of them, in
   core and in `TokioRunner`. A stream of only markers stops.
5. **No marker:** the full event sequence of an `LlmAgent`, a sequence and a swarm has
   none.
6. **Event log, both HTTP crates:** a removed marker comes back in front. No extra event
   without markers, with a first kept marker, or with no gap. A slow live subscriber
   gets the marker too.
7. **Ledger rules:** each rule, multi-byte text at a boundary, the state removal.
   Randomized test with a fixed seed: 2 to 4 branches, random chunks, random order and
   a cut at a random position. For each branch, the joined output is exactly the
   finished text.
8. **AG-UI mapper:** interleaved branches give two messages with the right tags. One
   provider id in two branches. A loop gives new ids. Each frame passes the AG-UI 1.0
   schema fixture. A checker proves: each item closes before `RUN_FINISHED`, no open id
   opens again, one owner for each item, a call has the owner of its parent message.
9. **A2A:** two branches give two artifacts. Live frames and stored artifacts have
   equal ids and equal text. A single agent gives the one artifact `agent_response`.
10. **Real agents through `TokioRunner`:** `tests/partial_deltas.rs` with exact
    expectations, for a cancel and for a timeout.
11. **Existing tests:** an assertion can change only for text of parallel branches, for
    the removed cut signal, or for a new marker in a sequence. The plan names each one.
