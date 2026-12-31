# SMA-1135: live events name their branch

Date: 2026-12-30. Status: approved.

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
- G4. A2A: each branch has its own artifact. The texts of two branches that run at the
  same time are never in one artifact.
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
   event of a core agent always ends the run, whatever the path is. A custom branch
   must not send `RunDeferred` or `RunStopped`, because the floor passes them on.
3. The events of one path come from agents that run one after the other.
4. An event at a path means that all branches below that path ended. The same branch
   can start again later, for example in a `LoopAgent`. That is a new invocation. A
   marker alone is not an event at a path.
5. A marker can come with no event of its branch after it, for example when a cancel
   fires at that moment. A marker can also repeat the present path. A cut stream can end
   at the path of a branch, so a consumer needs a new `BranchTracker` for each run. This
   applies also to a WebSocket that carries many runs.
6. An agent that sends markers returns to the empty path before its own events. It
   also does so before its stream ends, except when a cancel cuts it.
7. An agent that merges the streams of other agents must add its own path element to
   the markers of an inner stream. An agent that runs one agent at a time forwards
   them. A merge that goes on after a failed child must first send a result for each
   open call of that child, at the path of the call.

A custom agent that merges streams of plain agents and sends no markers has one path.
If it merges a `ParallelAgent` or a `GraphAgent` with other agents, it must follow
point 7. Without that, the events of the other agents get the path of an inner branch.
The rustdoc shows a complete example of a merge that follows point 7. There is no
public helper for it.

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

- `tag(i, event, cancel)`: it does `take`, `may_yield` and `mark`, and gives the marker, if
  there is one, and the event.

Each place that yields an event of a branch loops over the result of `tag` and checks
`may_yield` again directly before each `yield`. The second check is necessary because the
consumer can fire the token while it gets the marker. A delta must not come after a cancel.

- `ParallelAgent` sends the `AgentUpdated` of a branch at the path of that branch.
  `GraphAgent` already sends it as an event of the node.
- Events of the agent itself use the empty path: the synthesized `MessageOutput`,
  `RunCompleted` and `RunFailed`. `RunStarted` comes first, so it needs no marker.
- A marker is lazy. It comes only directly before an event with a different path.

**The floor.** `BranchFloor::process` gives a marker of a branch out at once and does
not release the floor. Without this rule, a marker of a nested agent would release the
floor in the middle of a tool round. A marker of a waiting branch stays in the queue of
that branch, in order. The floor also keeps the inner path of each open call. When it
closes a call, it puts a marker of that path before the synthetic result, and it restores
the present path after the last one.

### The bounds of the cancel flush

`drain_ready` in core and the drain of `TokioRunner` each take at most 4096 events. A
marker counts only if the item directly before it, from the same stream, was also a
marker. `drain_ready` keeps this for each branch index, because `SelectAll` alternates
its streams. So the flush holds as many other events as today. A stream of only
markers still stops.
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

The tags, the partial matches and `CutSignal` go away. In one path the deltas are in
order. For a core agent, the text of a message starts with the join of its deltas, also
after a cut. So a core agent uses only the rules 1, 3, 5 and 8.

The other rules are for custom agents that send no markers. A first version counted
bytes for them. It lost and repeated text in normal runs, so the exact match of whole
deltas from the present ledger stays. A text that the deltas do not explain goes out in
full.

The state of the run has the finished texts, each with all paths of its messages, and "a
delta with text came". In the rules 1 and 7 for a message at P, "finished text" means a
text of a message at P or below P. An equal text of a sibling does not count. The paths are
not in the states, because an event at P removes the states below P.

State of a path P: `deltas` that no message claimed; `mark`, the index where the present
message starts (the end of `deltas` after each `MessageOutput` and each `AgentUpdated`);
`after_usage`, the last event at P was a `ModelUsage`; `previous`, the last message. P1
is the join of `deltas[mark..]`. An event at P removes the states below P.

The first rule that applies gives the answer:

1. **Answer of a workflow agent.** Condition: a path below P has a state. Result:
   `Answer`. The first case that applies says if it is a repeat:
   - The last message of a path below P has the same text: a repeat.
   - The text is a JSON object of finished texts: no repeat. A loop can thus give two
     equal answers, and both go out.
   - The text is a finished text: a repeat.
   If no case applies, the next rules apply.
2. **Repeat with no markers.** Condition: not `after_usage`; the message names an agent;
   the previous message has the same text and another agent (or none); no `AgentUpdated`
   came between them. Result: `Complete`.
3. **Present deltas.** Condition: P1 is not empty and is equal to the text. Result:
   `Complete`; the present deltas go away.
4. **Exact match.** Condition: whole deltas of `deltas`, in order, join to exactly the
   text. Other deltas can be between them. Result: `Complete`; these deltas go away. Of
   more than one match, the one that ends first counts.
5. **Cut message.** Condition: P1 is not empty, and the text starts with it. Result:
   `Rest` from the end of P1; the present deltas go away.
6. **Changed custom text.** Condition: P1 is not empty.
   - The text is not blank and is equal to P1 apart from white space at the ends:
     `Complete`; the present deltas go away.
   - Not `after_usage`, and the text starts with the first present delta: `Complete`;
     the deltas stay.
7. **JSON object with no markers.** Condition: not `after_usage`, and the text is a JSON
   object of finished texts. At least one value is not empty, because an object with only
   empty values repeats nothing. Result: `Summary`.
8. **Else:** `Rest` from 0; the deltas stay.

The rules do not read the cut signal, so a late consumer gives the same output.

### AG-UI

`EventMapper` keeps the state of the run: ids of the thread, the counters, the used
tool call ids and `ended`. All other fields move to a new `BranchState`, one for each
path: the open text, the open call, the parent message, the call occurrences, the
buffers, the sent arguments, the held chunks, the handoff count and the open step.

- An `Answer` gives the frames of today: nothing for a repeated text, and a new message
  for a JSON object.
- `resume` writes to the state of the empty path.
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
  recorded name and no replaced occurrence. Blank text for the arguments `{}` counts as
  complete, also for a buffered call. So the frames of a call with complete arguments
  do not change. In a run with no cut, a call whose deltas gave cut arguments now gets
  the rest.

A test with the real `@ag-ui/client` 1.0.9 (2026-12-30) accepted interleaved messages,
interleaved calls, and two open steps with the name `turn`, if their owners differ. It
refused two open steps with one name and one owner. The comment in `map.rs` that the
client tracks one call is out of date and changes.

### A2A

- The path selects an artifact. Its id and its name are equal. The empty path keeps
  `agent_response`. Another path gets `agent_response/` plus the path elements, joined
  with `/`. In an element, `%` becomes `%25` and `/` becomes `%2F`. So the id is stable
  for loops, for a second run of the task and for a replay.
- Text goes to its artifact as `artifact-update` frames.
- **The first frame of an artifact in a run has `append: false`**, and the others have
  `append: true`. If the store refuses a frame, the next frame of the artifact
  has `append: false` and the full text until then. If no other text follows, that frame
  goes out at the end of the run, before the final status frame. Today each frame has `append: true`. The Python A2A SDK ignores such a
  frame for an unknown artifact (0.3.0) or raises an error (1.4.1). In a second run of
  the task, `append: false` replaces the artifact with the same id. The store does the
  same: it replaces the artifacts with an id of the new run and keeps the others. So the
  live frames and the stored task agree. One exception: the store also removes
  artifacts with a random id from an earlier release, and no frame tells a live client. After a cut second run, `agent_response` can
  thus still hold the answer of the first run.
- **An `Answer` goes out in full to the artifact of the workflow agent**, whether the
  run streamed or not. So `agent_response` always holds the final answer of the run: the
  text of the sink for a graph with one sink, and the JSON object for a parallel agent.
  No text repeats in one artifact. The text of a branch is also in its own artifact.
- A `Summary` goes out only if the run gave no delta with text, as today.
- The task stores one artifact for each path with text: first the empty path, then the
  others in the order of their first text. The stored `artifact_id` is now the id of the
  live frames. Today it is a random UUID that no frame names.

## Compatibility

| Reader | Effect |
| --- | --- |
| Rust code with a `match` on `AgentEvent` | None. The enum is `#[non_exhaustive]`. |
| Rust code that counts events or compares a full sequence | It sees the markers of parallel agents. |
| An older Rust client that parses the JSON into `AgentEvent` | It fails on `branch_changed`. Update the client first. |
| A JSON client | It gets a new `type`. It must ignore a type that it does not know. |
| AG-UI client with no support for subagents | It ignores the field, and all messages are in one thread. |
| A2A client that reads only the first artifact | It gets the final answer, and not the text of the branches. For a parallel agent, this is the JSON object. After a cut there is no answer, so it gets one branch. |
| A2A client that joins all artifacts | It gets the answer and the texts of the branches, so some text comes two times. |
| A `TaskStore` that uses `artifact_id` as a key over all tasks | The id is now unique only in its task. Use the task id too. |
| A custom agent that merges a `ParallelAgent` or a `GraphAgent` with other agents | It must follow point 7 of the contract. Without that, text can repeat or go to the wrong branch. |
| Temporal, stored sessions | None. |

The path makes branch keys and node names visible to clients. `AgentUpdated` already
shows the agent names. The rustdoc says so.

## Limits to document

The module doc of `branch_ledger.rs` has the full list for custom agents with no markers.
The main ones are here.

- Two streams that a custom agent merges with no markers can have equal deltas. The match
  can then take the wrong one, and a text comes again, also in a normal run. In random
  merges with a very small vocabulary this was 0.6 % to 1.8 % of the messages. With distinct texts
  it was 0.
- A custom agent that merges streams and sends no markers has one path. A delta of one
  stream can count as the start of a message of another. The rest of that message can
  then be missing, or a message can come again in full. After a cut this is more
  frequent.
- A custom agent that changes the text that it streamed: if the start is the same, the
  changed part does not go out. Else the full message comes after the deltas. Both are
  as today.
- A wrapper agent with no markers that forwards a `ModelUsage` and an older equal text
  now sends that text again.
- A wrapper that runs one parallel agent two times and swallows its answers gives both
  invocations one `subagentRunId`.
- Two live runs on one A2A task id replace the artifacts of each other. A frame of one
  run can also add its text to the artifact of the other run.
- The in-memory A2A store keeps the last 512 events of a task. So a `tasks/resubscribe`
  or a slow reader can miss the `append: false` frame of an artifact. The client must
  then read the task with `tasks/get`.
- An A2A run that panics stores no artifacts, but its frames went out before.
- A custom agent that breaks point 4 of the contract can get a repeated message and a
  new `subagentRunId`.
- A bounded HTTP log counts the markers as events.
- On `/ws` of the AgentCore HTTP protocol, each marker uses the frame budget. With
  branches that alternate, there can be up to two times as many frames, and the limit then
  slows the run. AG-UI sends no frame for a marker.
- Two parallel agents of a sequence can have an equal branch key. Their branches then
  share one A2A artifact, with the texts one after the other. Unique keys prevent this.
  AG-UI gives each invocation its own `subagentRunId`.
- An unfinished response has no message. Its missing text stays lost, as today.

## Documents

- Rustdoc: the variant, `BranchTracker`, `ParallelAgent`, `GraphAgent`, `RunResult`,
  the module docs of `map.rs`, `rpc.rs` and `branch_ledger.rs`.
- Book: `agent-loop.md` (event list, and an example with `BranchTracker`),
  `multi-agent-patterns.md` (event order), `runtimes.md` (HTTP, A2A, AG-UI).
- README of `runtime-axum`, `runtime-actix` and `runtime-agentcore`, also the paragraph
  "Concurrent agents map imperfectly".
- `[Unreleased]` in the CHANGELOG of each changed crate, with upgrade notes from the
  compatibility table.

## Release

One PR: `feat(core): SMA-1135 …`. No breaking change and no hand bump. Each changed
crate is already released, so release-plz bumps all of them in one release PR. The rule
"bump core too" (`docs/runbooks/release-ascend.md`, Caveat 1) is only for a crate that
publishes on the merge of its own PR.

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
   core and in `TokioRunner`. The same with two nested parallel agents in one parallel
   agent. A stream of only markers stops.
5. **No marker:** the full event sequence of an `LlmAgent`, a sequence and a swarm has
   none.
6. **Event log, both HTTP crates:** a removed marker comes back in front. No extra event
   without markers, with a first kept marker, or with no gap. A slow live subscriber
   gets the marker too.
7. **Ledger rules:** each rule, multi-byte text at a boundary, the state removal.
   Randomized test with a fixed seed: 2 to 4 branches, random chunks, random order and
   a cut at a random position. Each message has its `ModelUsage`. The texts include
   equal texts in two branches and JSON objects of finished texts. For each branch, the
   joined output is exactly the finished text. The sequences B1 to B3 of the challenge
   record are separate tests.
8. **AG-UI mapper:** interleaved branches give two messages with the right tags. One
   provider id in two branches. A loop gives new ids. Each frame passes the AG-UI 1.0
   schema fixture. A checker proves: each item closes before `RUN_FINISHED`, no open id
   opens again, one owner for each item, a call has the owner of its parent message.
9. **A2A:** two branches give two artifacts. Live frames and stored artifacts have
   equal ids and equal text. A single agent gives the one artifact `agent_response`. A
   one-sink graph and a parallel agent give their answer in `agent_response`, streamed
   and not streamed. The first frame of each artifact has `append: false`. Keys with `/`
   and `%`. The test with the official SDK client also builds the artifacts.
10. **Real agents through `TokioRunner`:** `tests/partial_deltas.rs` with exact
    expectations, for a cancel and for a timeout.
11. **Existing tests:** an assertion can change only for text of parallel branches, for
    the removed cut signal, or for a new marker in a sequence. The plan names each one.

## Challenge record

A review by a second agent gave "approve with changes": 3 blockers, 5 majors, 7 minors
and 2 questions.

- **Folded in:** B1 (the repeat rule dropped a core message after a cut), B2 (the answer
  of a wrapper was dropped), B3 (a changed custom message was dropped), M1 (custom merge
  of a parallel agent), M2 (marker count for each branch), M4 (`agent_response` holds
  the answer), M5 (stable artifact ids), m1 to m7, and both questions.
- **Rejected:** M3, which suspected that the AG-UI client refuses two open steps with one
  name. The test with the real client accepted them for different owners.
- **Not done:** the public helper that M1 proposed as one option. The rustdoc example is
  the other option.
