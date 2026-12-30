# SMA-1131: A2A and AG-UI complete a finished item from partial deltas

Date: 2026-12-30. Status: approved.

## Problem

After a cancel or a timeout, `ParallelAgent` (SMA-1017) and `GraphAgent`
(SMA-997) yield no deltas. The finished `MessageOutput` and `ToolCallItem`
events still come out, with the full content. Two consumers in
`paigasus-helikon-runtime-agentcore` do not use these items correctly when they
got only a part of the deltas. The stored session is correct in all cases.

- **A2A** (`src/a2a/rpc.rs`, `drive`): after the first `TokenDelta` of the run,
  it ignores each `MessageOutput`.
- **AG-UI** (`src/agui/map.rs`): `streamed_text` is one flag for all branches.
  For a tool call, the item adds nothing when the call has a span.

A throwaway mapper test on `bf3cb2a0` gave these results. `d` is a `TokenDelta`,
`m` is a `MessageOutput`.

| Events | Text that the AG-UI client gets | Fault |
| --- | --- | --- |
| `d(Hel) d(Wor) d(lo) d(ld) m(Hello) m(World)`, no cancel | `HelWorlold`, `World` | `World` repeats |
| `d(Wor) d(Hello) m(Hello) m(World)` | `WorHello`, `World` | `Wor` repeats |
| `d(Wor) m(World)` | `Wor` | `ld` is missing |
| `d(Hel) m(World)` | `Hel` | `World` is missing |

A call with the deltas `{"q": "ab` and an item with `{"q":"abc"}` keeps the
arguments `{"q": "ab`. This occurs for a closed span and for a buffered call.

The A2A fault also occurs with no cancel (by code reading): when one agent
streams and a later custom agent gives only a `MessageOutput`, that text is lost.

**The live A2A stream ends too early.** `tasks_cancel` fires the token and at once
sets the state to `canceled`. `subscribe` ends when the state is terminal and no
event waits. `drive` writes the events of the flush later. So a client of
`message/stream` usually gets neither these events nor the last status frame.
Without a correction, the new text reaches only the stored artifact.

The last status frame was also lost at a normal end of a run, with no cancel. A
test showed this. A finished run sets its state before it writes its final status
frame.

## Goals

- G1. The text of each finished message reaches the client in full. The limits
  below name the exceptions after a cut.
- G2. Text that already went out does not come again. The limits below name the
  exceptions.
- G3. After its `ToolCallItem`, a call with cut arguments has arguments that
  parse to the arguments of the item. "Completion" names the exceptions.
- G4. With no cancel and no timeout, G1 and G2 are exact for each message of an
  `LlmAgent`, also inside each workflow agent.
- G5. A run of one `LlmAgent`, and a sequence of `LlmAgent`s, give the same
  frames as today when nothing cuts the run.
- G6. A2A and AG-UI use the same matching code.
- G7. A live A2A stream gets all frames of a task, with the last status frame.
  This applies to a run in the same container that ends in 10 seconds after the
  subscription ended.

## Non-goals

- Live text of two branches stays mixed (`HelWorlold`). Only a branch tag in the
  core events can separate it. SMA-1135 is the follow-up for exact output.
- A response that did not finish has no item. Its missing text stays lost.
- Reasoning text that a cancel cut stays cut. The mapper does not make reasoning
  frames from an item today either.
- No change in `core`, in the public API or in `/invocations` and `/ws` of the
  HTTP protocol, which pass the events on. The CLI REPL also prints only deltas.
  It is a different crate and is not part of this issue.

## Approaches

- **A. Match the deltas to the finished item and send only the missing part
  (chosen by Sven).** Needs matching by text, because events have no branch tag.
- **B. Send the full item again.** Simpler, but the client shows the partial text
  and the full text. It cannot repair a tool call, because arguments append.
- **C. A branch tag in the core events.** Exact, but a breaking change of
  `AgentEvent` for all runtimes and for stored Temporal events. A separate
  project.

## Design

### Was the run cut?

The workflow agents skip deltas only after the token of the agent fired. So
before that, no delta is missing. The consumer can know this:

- `TokioRunner` fires the caller token before it yields the next event, when the
  agent token fired for a reason that is not the deadline.
- Only the deadline leaves the caller token unfired. The consumer takes a start
  time before it calls `run_streamed`. The runner starts its timer later. So the
  deadline of the consumer never comes after the deadline of the runner.

`CutSignal` holds the caller token and the optional deadline
(`RunConfig::timeout`, with `tokio::time::Instant`). `may_be_cut()` is true when
the token fired or the deadline passed. It can be true too early, and it is never
true too late for `TokioRunner`. A2A and both AG-UI transports make one for each
run.

### `DeltaLedger` (new file `src/delta_ledger.rs`, `a2a` or `ag-ui`)

A crate-private state machine with no I/O. It keeps the text deltas that no
finished message has claimed, in arrival order. Each delta has a `u32` tag, the
number of the message that carried it. A2A always uses 0. It sees each event of
the run, and gives an answer for each `MessageOutput`:

- `Complete`: nothing is missing.
- `Rest { from, tag }`: the text from byte `from` is missing.
- `Summary`: a workflow agent repeats finished texts as a JSON object.

**A message directly after a `ModelUsage`** usually comes from a model. Core always
gives this pair (`loop_state.rs`, `transition`), and the branch floor keeps it
together. The first version of this design said that the messages of workflow agents
and custom agents never come directly after a `ModelUsage`. That was wrong in two
cases:

- A wrapper agent can forward the `ModelUsage` and the message of an inner model with
  no deltas. The final review found this case and the cases below for custom agents.
- A model response with no text and no call gives a `ModelUsage` and no message. The
  next message can then be the answer of a workflow agent. The re-review found this
  case.

**Principle for a run that is not cut:** a client gets no worse output than on
`main`, apart from the documented limits.

`unclaimed` is the number of bytes of all deltas in the ledger, marked or not.

**Rules for a message directly after a `ModelUsage`:**

1. For the matching, a full match removes its deltas, and a partial match marks them.
2. The run is not cut, and `unclaimed` is at least the length of the text: match, and
   give `Complete`, also for a partial match or no match. The text of an
   `LlmAgent` message is always the join of its deltas (`model.rs`,
   `ModelTurnAccumulator`). Each message removes at most its own number of bytes,
   so this condition is true for each model message. A sibling can take equal
   deltas, also the first one, so the length of the match proves nothing.
3. The run is not cut, and it gave a `TokenDelta` with text. If the text is equal to
   any finished text: `Complete`. If it is a JSON object as in rule 3 below:
   `Summary`. The matching does not run. The previous message is not sufficient here,
   because an `AgentUpdated` or other messages can come between a text and its repeat.
4. Else the result of the matching.

**Rules for each other message, in this order:**

1. The text is equal to the previous message with text, no `AgentUpdated` came
   between them, the message names an agent, and the previous message names a
   different agent or none: `Complete`. This is a `GraphAgent` with one sink. It
   comes first, because an equal delta can be from a sibling branch.
2. The run is not cut, and the join of all deltas is equal to the text apart from
   white space at the two ends: remove all deltas, `Complete`. A custom agent
   trimmed its text.
3. The text is a JSON object with at least one key, each value is a string that is
   empty or the text of a finished message, and the deltas do not fully match the
   text: `Summary`. The last condition is for a custom agent that streams such an
   object.
4. Match the text. The run is not cut, and the match is longer than 0 and shorter
   than `unclaimed`: mark the deltas, `Complete`. A custom agent changed the text
   that it streamed, and the changed part would come after the old text. An added
   footer still goes out, because all deltas match there.
5. Else the result of the matching.

**Matching.** The deltas of a response, joined, are a prefix of its message. The
ledger holds them as a subsequence, because other branches can come between. So
the ledger finds the subsequence of deltas whose joined text is the longest
prefix of the message.

- It walks the deltas once and keeps the reachable offsets. For each delta it
  reads the offsets of the step before, so one delta cannot match two times.
- When two deltas reach the same offset, the later delta wins. Each path is
  immutable: a later delta makes a new path node and does not change an old one.
- A greedy walk is not sufficient. A sibling delta `" a"` can fit where the own
  delta `" an"` must fit.
- It keeps offset 0 and at most the 64 furthest offsets. So the cost is linear in
  the number of deltas.
- If the join of all deltas is exactly the text, that is the match. This usual case
  needs no memory for the paths.

| Match | Result | Deltas |
| --- | --- | --- |
| Full | `Complete` | the matched deltas are removed |
| Partial | `Rest` from the end of the match | the matched deltas stay, marked |
| None | `Rest` from 0 | they stay |

The matched deltas of a partial match can belong to a sibling that only starts
with the same words, so they stay. A marked delta serves only a full match. So
the next message of the same branch, which can start with the same word, does not
lose that word.

`tag` is set only for a partial match where all matched deltas have one tag and
that message carried no other text. The ledger counts the bytes of each tag for
this. Text that a consumer appends from an item counts too.

### A2A

`drive` replaces `streamed_text` with a ledger. A `TokenDelta` goes out as today.
For a `MessageOutput` that is not provider data only:

- `Rest`: the missing part goes out as one `artifact-update` frame, and `drive`
  appends it to the stored artifact. The artifact and the joined frames stay
  equal.
- `Summary`: nothing goes out if the run gave a `TokenDelta` with text. Else the
  full text goes out. Both are the behaviour of today.
- `Complete`: nothing goes out.

**End of the live stream.** The `TaskStore` trait says that a subscription ends at
a terminal state, and hosts implement it. So the trait does not change. The
`CancelRegistry` entry of a task has a "driver ended" signal. A drop guard of the
driver task removes the entry and fires the signal, also after a panic. `cancel`
keeps the entry, because a client can call `tasks/resubscribe` before the driver
ends. `sse_for_task` takes this signal before it subscribes. The last event of the
first subscription can have no `final: true`. If the task then has a live driver,
the stream waits for the signal, at most 10 seconds. Then it subscribes again, one
time, from the next sequence number and passes the rest on. Only the last event
counts, because a log can hold the final frame of an earlier run. That frame must
also have a terminal state. With two runs on an `input-required` task, the final
frame of the older run can come last. `tasks/cancel` itself answers at once, as
today.

**A run that panics.** The driver task catches the panic. Each state of the task
that is not terminal becomes `failed`, also `submitted` and `input-required`. A
terminal state that the store already holds stays, for example `canceled` or
`completed`, and so does a stored artifact. A run that panics before it stores its
artifact gives the task none. The driver then writes the final status frame with
the state that the store holds. The guard fires the signal after that. The log has
the task id and no panic text. If the store panics again here, the driver task
ends and the guard still removes the entry. If the store itself fails in the swap
to `failed`, the task can stay non-terminal, and a live stream can stay open.

**Two runs on one task id.** Each registration has its own identity. A guard
removes only the entry of its own run. `cancel` and `ended` use the entry of the
newer run. A new registration fires the `ended` signal of the older one. When the
older run panics and the entry belongs to a newer run, the older run changes no
state and writes no final frame. The newer run ends the task. With no entry, the
older run ends the task, because no live run here can do it. A run that registers
between this check and the swap can still lose the task.

### AG-UI text

`EventMapper` replaces `streamed_text` with a ledger. The tag is the number of
the text message. At a `MessageOutput` the mapper closes the open call, as today,
and then:

- `Complete`, or no text: close the open text pair, as today.
- `Summary`: a new message with the full text, as today.
- `Rest` with a `tag`: continue that message. If it is still open, append to it.
  Else close the open pair and send `TEXT_MESSAGE_START` with the
  same id. Then send the content and `TEXT_MESSAGE_END`.
- `Rest` with no `tag`: a new message with the missing part.

A continued message becomes the parent of the next calls. A new message from an
item does not, as today.

AG-UI 1.0 permits this: "a producer MAY reopen the same `messageId` with a new
`TEXT_MESSAGE_START`, and the message continues, its further content appending to
what was already there" (`/spec/1.0/events/text-messages`). `@ag-ui/client`
1.0.9 appends too: its code finds the message by id and keeps the content. The
role of all these messages is the same.

`TurnStarted` does not reset the ledger. Under `ParallelAgent`, a turn of a
sibling can start between the deltas and the message.

### AG-UI tool calls

The call id connects the deltas to the item. The mapper records the argument text
that went out for each AG-UI id until the item arrives. The completion below
applies only when all of these are true. In all other cases the frames are the
frames of today.

- `may_be_cut()` is true.
- The name of the item is the recorded name of the occurrence.
- No other occurrence of the same provider id was replaced before its item came.
  Two branches can use the same provider id, and the item then can belong to the
  other call.

At a `ToolCallItem`, `sent` is the text that went out, plus the buffered text:

- No span yet, and the buffered text is not complete JSON: send the span with the
  arguments of the item. This needs no completion.
- The span is open: append the completion, then close it.
- The span is closed: close the other open call, send `TOOL_CALL_START` with the
  same id, name and parent, then the buffered text (if any), the completion and
  `TOOL_CALL_END`. With no buffered text and no completion, send nothing.

The specification permits the second START: "A closed call [...] MAY be reopened
by a new `TOOL_CALL_START` with the same `toolCallId`, and further arguments
append" (`/spec/1.0/events/tool-calls`). In `@ag-ui/client` 1.0.9, a START for a
call that already started in this run keeps the entry and its arguments, and the
next ARGS append (read in `dist/index.mjs`). It makes no second entry.

**Completion** (new file `src/agui/json_tail.rs`):
`json_tail(sent: &str, args: &Value) -> Option<String>` gives the text that makes
`sent` a JSON text equal to `args`.

- `args` is not an object or an array: `None`. `1` can be a cut `12`, and a model
  gives an object.
- `sent` is blank: the compact JSON of `args`. For `{}` it gives `None`, so the
  frames of a call with no arguments do not change.
- `sent` parses as JSON: `None`. It is complete, also when it differs from
  `args`.
- Else walk `sent` along `args`. White space and the key order of `sent` are
  free. The function completes the cut key, string, escape, number or literal.
  Then it adds the missing array items and object keys, and closes each level.
- At the end it parses `sent` plus the tail and compares with `args`. If they
  differ, or if the walk finds a contradiction, the result is `None`. If a part of
  the arguments went out, the mapper then behaves as today and writes a debug log
  with no argument text. Known
  cases: a duplicate key, and a number that is cut in a form that differs from the
  compact form, for example `1e` for `1000.0`.

### Limits to document in the rustdoc

- After a cut, matching uses text only. If a sibling delta is equal to the next
  words of a message whose own delta did not come out, these words count as sent.
  Example: `d_B(See) d_B( in) d_C( the)`, then the message `See in the log` gives
  only ` log`.
- After a cut, two branches that streamed equal deltas in a mixed order can get a
  part of a text again.
- A custom agent that sends no `ModelUsage` can change the start of its text after it
  streamed. The full message then comes after the deltas, also in a normal run. White
  space at the ends does not count as a change. With a `ModelUsage`, this occurs only
  if the message is longer than all unclaimed deltas.
- In a normal run, the changed part of a custom message can stay missing, as on
  `main`. Example: `Total 42.` after the deltas `Total ` and `41`.
- A custom agent can leave deltas that no message claims. If a wrapper agent then
  forwards a `ModelUsage` and a message with no deltas, that message can stay missing.
  Examples: `d(Checking.) AgentUpdated TurnStarted u m(Safe.)`, and
  `d(A draft) m(Final.) AgentUpdated u m(Safe.)`. On `main`, AG-UI gives the last
  message. In the first example, this is because of the `TurnStarted`.
- In a normal run, a wrapper agent that sends no deltas can forward a `ModelUsage` and
  a text equal to an earlier finished text. If the run streamed text, AG-UI then gives
  no second message.
- A `GraphAgent` and its sink agent can have the same name. The answer then comes two
  times. On `main`, this occurs only in AG-UI.
- A custom message can be equal to a delta of a sibling. The message of the sibling
  can then come out again after its deltas. On `main`, this occurs only in AG-UI.
- After a model response with no message, the answer of a nested workflow agent can
  take the deltas of siblings in the same way. Random runs with such responses showed
  this in 2 of 48000 runs, and in 0 of 48000 runs without them.
- Two custom branches of a `ParallelAgent` that send equal texts with no
  `ModelUsage`, one directly after the other: the second text does not go out.
- Deltas that no message claims stay in memory until the run ends.
- After a cut, a workflow answer that comes directly after a model response with no
  message can go out again. This is known from reading the code only.
- A consumer reads the cut signal when it maps an event. It can map the events late,
  for example for a slow client. A run that ended in time then counts as cut if the
  deadline passed. Some equal text of parallel branches can then come again.
- A tool item with no deltas can have the id and name of a call of another branch
  that has no item yet. The mapper can then complete the arguments of that call
  from this item. The other call then gets its own id.
- The cut signal is exact only for `TokioRunner`. A different runner can cut a run
  with no cancel of the caller token and no `RunConfig::timeout`. The consumer
  then counts a cut model message as complete.

## Behaviour changes to document

- A cancelled or timed-out A2A task has the text of each finished message.
- The live A2A stream ends after the last status frame, after `tasks/cancel` and at
  a normal end of a run.
- A2A: a message of a custom agent that streams nothing now goes out after other
  text was streamed.
- A2A: a run that panics ends a task with no terminal state as `failed`. A stored
  terminal state and artifact stay. A live stream gets the final status frame. A
  newer live run of the same task ends it instead.
- A2A: with two runs on one task id, the end of the older run no longer removes the
  newer run from `tasks/cancel`.
- AG-UI: a message id or a tool call id can start again after its end, and the
  content then appends. A client must not treat the second START as a new item.
- AG-UI: the text of a one-sink `GraphAgent` comes once. On `main`, the answer
  came two times. A2A had the same fault when no delta carried text.
- AG-UI: with no cancel, parallel branches no longer repeat a text.
- No change: the JSON object of a `ParallelAgent`, or of a `GraphAgent` with more
  sinks, goes to an AG-UI client, and not into the A2A artifact of a streamed run.

Documents: the module docs of `map.rs` (also the rule "one call id maps to exactly
one span") and `rpc.rs`; the README of the crate and
`docs/book/src/concepts/runtimes.md` (A2A and AG-UI sections); the
`[Unreleased]` section of the crate CHANGELOG. In
`crates/paigasus-helikon-core/CHANGELOG.md`, the SMA-1017 notes name the two
effects. If they are still under `[Unreleased]` when this change is ready, the
two notes get the version limit of this correction. Else they stay, because they
describe a released version.

## Release

`fix(runtime-agentcore)`, no public API change, no hand bump.

## Tests

Write each behaviour test first and see it fail.

1. **Ledger unit tests.** The rows of the table with a cut; the `" a"`/`" an"`
   case; one delta `a` for the text `aa` gives `from` = 1; three branches; a
   partial match that leaves the deltas for a sibling; a marked delta that does
   not serve a second partial match (`d(The)`, `The account…`, `The balance…`); a
   JSON object after a cut with a marked `{"`; multi-byte text; 70 sibling deltas
   before an own delta that needs offset 0; each condition of the rules; the
   `tag` rule. The first limit is a test with its present result.
2. **Randomized test of G4** with a fixed seed and no new dependency: 2 to 4
   texts from a small vocabulary, random chunks, random interleaving and finish
   order, no cut. Each message is `Complete`, and `unclaimed` is at least its length
   before each `finish`. With a cut, the same input never
   panics, and `from` is a character boundary.
3. **`CutSignal` tests** in paused time: a cancel, a deadline, neither.
4. **`json_tail` unit tests.** For a set of objects and arrays (nested values,
   escapes, surrogate pairs, negative and decimal numbers, `null`, `true`), in
   compact, spaced and reversed key order: cut the text at each character
   boundary and check that `sent + tail` parses to the value. Also a
   contradiction, a duplicate key, a cut exponent, a blank text, a complete text
   and a scalar.
5. **Mapper tests.** Each table row; a message that is reopened, still open, or
   mixed; a cut call with an open, closed and buffered span, and closed with a
   buffered part; an alias id; one provider id in two branches (no completion);
   two custom agents with equal text in a sequence (both come out). The existing
   helpers check that spans do not overlap.
6. **A2A tests.** Partial deltas, then the item: the frames and the stored
   artifact are equal and complete. A streaming agent, then a custom one. HTTP
   `tasks/cancel` with an open `message/stream` body on a multi-thread runtime,
   with a store that delays `append_event`: the body holds the repaired text and
   the last status frame. The same for a `tasks/resubscribe` between the cancel
   and the end of the driver.
7. **Runs with real workflow agents**, each with `ParallelAgent` and with
   `GraphAgent`, through `TokioRunner`, for A2A and for the mapper. Branch A holds
   the floor in a tool that waits. Branch B gives a part of its deltas before
   that. Then it finishes a message, a tool round and an answer that starts with
   the same word. Signals fix the order. One form cancels, one form times out in
   paused time. Also the normal end of a one-sink `GraphAgent` and of a
   `ParallelAgent`, with the exact A2A artifact.
8. **G5.** The existing tests of the crate stay green with no change to their
   assertions. If one asserts a fault from this document, the plan names it.

## Challenge record

A review by a second agent gave "needs rework", with two blockers. Both were
correct.

- Folded in: the exact rule for a run with no cut, the marked deltas, the
  `AgentUpdated` condition, no JSON summary in the A2A artifact, the end of the
  live A2A stream, the closed span with a buffered part, one provider id in two
  branches, the exact limits, the scalar and offset-0 cases, the parent of a call
  and the stronger tests.
- Done in a different way: the review proposed a wrapper agent that stores the run
  token. The start time of the consumer gives the same knowledge with less code.
- Not folded in: an exchange of claimed deltas between messages. After the exact
  rule, it helps only after a cut, and there a repeat of some words is accepted.
- No longer necessary: a change of `parallel_tool_calls_do_not_overlap`. The
  completion applies only after a cut.

## Final review record

The final review compared the branch with `main` in normal runs. For custom agents,
the first rules gave worse output:

- AG-UI lost the message of a wrapper agent that forwards a `ModelUsage`.
- A2A repeated the answer of a workflow agent after a message with no agent name.
- Both repeated the end of a text that a custom agent trimmed.

The rules above correct these cases. Two proposals changed during the correction:

- Proposed: a message after a `ModelUsage` with no match gives `Rest` from 0. This is
  wrong for two `LlmAgent`s. The deltas `a ,` of one, and `a`, ` in , a`, ` `, `,`,
  ` in` of the other can come in this order. The message `a ,` then takes `a`, ` `
  and `,`. The message `a in , a , in` has no match, but nothing is missing.
- Proposed: the trim rule comes before the rule for equal texts. A `ParallelAgent`
  with a one-sink `GraphAgent` and an `LlmAgent` that give equal texts then repeats
  the text of the `LlmAgent`.

The re-review found one more fault. After a model response with no message, the answer
of a `GraphAgent` came two times, and the JSON summary went into the A2A artifact. Rule
3 for a message after a `ModelUsage` corrects this.
