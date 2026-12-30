# SMA-1131: A2A and AG-UI complete a finished item from partial deltas

Date: 2026-12-30. Status: draft.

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
streams and a later agent gives only a `MessageOutput`, that text is lost.

## Goals

- G1. The text of each finished message reaches the client in full.
- G2. Text that already went out does not come again, except for the limits below.
- G3. After its `ToolCallItem`, a call with cut arguments has arguments that
  parse to the arguments of the item.
- G4. G1 and G2 also apply with no cancel.
- G5. A run of one `LlmAgent`, and a sequence of streaming `LlmAgent`s, give the
  same frames as today.
- G6. A2A and AG-UI use the same matching code.

## Non-goals

- Live text of two branches stays mixed (`HelWorlold`). Only a branch tag in the
  core events can separate it.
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

### `DeltaLedger` (new file `src/delta_ledger.rs`, `a2a` or `ag-ui`)

A crate-private state machine with no I/O. It keeps the text deltas that no
finished message has claimed, in arrival order. Each delta has a `u32` tag, the
number of the message that carried it. A2A always uses 0.

- `push(text, tag)`: record a non-empty `TokenDelta`.
- `usage()`: record that a `ModelUsage` arrived.
- `finish(text, agent) -> Missing`: match a finished message. The result has the
  byte offset `from` where the missing part starts, and `tag: Option<u32>`.

**Matching.** The deltas of a response, joined, are a prefix of its message. The
ledger holds them as a subsequence, because other branches can come between. So
`finish` finds the subsequence of deltas whose joined text is the longest prefix
of the message.

- It walks the deltas once and keeps the reachable offsets. A delta that matches
  at a reachable offset makes a new one. When two deltas reach the same offset,
  the later delta wins. This leaves the earlier delta for the sibling, which
  still needs it before its next deltas.
- A greedy walk is not sufficient. A sibling delta `" a"` can fit where the own
  delta `" an"` must fit.
- It keeps at most 64 reachable offsets, the furthest ones. So the cost is linear
  in the number of deltas.

**Result.**

| Match | Result | Deltas |
| --- | --- | --- |
| Full | nothing is missing | the matched deltas are removed |
| Partial | the rest is missing | they stay |
| None | the full text is missing | they stay |

The matched deltas of a partial match stay, because they can belong to a sibling
that only starts with the same words. When they stay, the sibling still gets its
full match.

`tag` is set only for a partial match where all matched deltas have one tag and
that message carried no other text. The ledger counts the bytes of each tag for
this. Text that a consumer appends from an item counts too (`appended(tag, len)`).

**Message of a workflow agent.** `GraphAgent` with one sink ends with a
`MessageOutput` that repeats the text of the sink. No delta carries it. Core
yields a `ModelUsage` before each message of a model response, and workflow
agents do not. So `finish` gives "nothing is missing" when all of these are true:

- no `ModelUsage` came after the previous message,
- the text is equal to the text of the previous message,
- both messages name an agent, and the names are different.

AG-UI sends this text twice today, so this also corrects AG-UI. A `ParallelAgent`
and a `GraphAgent` with more sinks end with a JSON object of all outputs. That
text did not go out before, so it goes out. See "Behaviour changes".

### A2A

`drive` replaces `streamed_text` with a ledger. A `TokenDelta` goes out as today.
A `MessageOutput` that is not provider data only gives its missing part as one
`artifact-update` frame, and `drive` appends the same part to the stored
artifact. The artifact and the joined frames stay equal.

### AG-UI text

`EventMapper` replaces `streamed_text` with a ledger. The tag is the number of
the text message. At a `MessageOutput` the mapper closes the open call, as today,
and then:

- Nothing missing, or no text: close the open text pair, as today.
- Something missing with a `tag`: continue that message. If it is still open,
  append to it. Else close the open pair and send `TEXT_MESSAGE_START` with the
  same id. Then send the content and `TEXT_MESSAGE_END`.
- Something missing with no `tag`: a new message with the missing part.

AG-UI 1.0 permits this: "a producer MAY reopen the same `messageId` with a new
`TEXT_MESSAGE_START`, and the message continues, its further content appending to
what was already there" (`/spec/1.0/events/text-messages`). `@ag-ui/client`
1.0.9 appends too. The role of all these messages is the same.

`TurnStarted` does not reset the ledger. Under `ParallelAgent`, a turn of a
sibling can start between the deltas and the message.

### AG-UI tool calls

The call id identifies the call, so no matching is necessary. The mapper records
the argument text that went out for each AG-UI id until the item arrives. At a
`ToolCallItem` it knows the text `sent`, which includes a buffered part.

- The call has no span yet, and its buffered text is cut: send the span with the
  arguments of the item.
- The span is open: append the completion, then close it.
- The span is closed: if a completion exists, close the other open call, send
  `TOOL_CALL_START` with the same id, name and parent, then the completion and
  `TOOL_CALL_END`. The specification permits it: "A closed call [...] MAY be
  reopened by a new `TOOL_CALL_START` with the same `toolCallId`, and further
  arguments append". The name is the name of the first START.
- In all other cases, as today.

**Completion** (new file `src/agui/json_tail.rs`):
`json_tail(sent: &str, args: &Value) -> Option<String>` gives the text that makes
`sent` a JSON text equal to `args`.

- `sent` is blank: the compact JSON of `args`. For `{}` it gives `None`, so the
  frames of a call with no arguments do not change.
- `sent` parses as JSON: `None`. It is complete, also when it differs from
  `args`.
- Else walk `sent` along `args`. White space and the key order of `sent` are
  free. The function completes the cut key, string, escape, number or literal.
  Then it adds the missing array items and object keys, and closes each level.
- At the end it parses `sent` plus the tail and compares with `args`. If they
  differ, or if the walk finds a contradiction, the result is `None`. The mapper
  then behaves as today and writes a debug log with no argument text.

### Limits to document in the rustdoc

- Matching uses text only. If a sibling streamed the same first words and the
  own deltas did not come out, these words count as sent.
- Text that an agent changes after streaming does not match. The client then gets
  the full message after the deltas. A repeat is better than a loss.
- Deltas that no message claims stay in memory until the run ends.

## Behaviour changes to document

- A cancelled or timed-out A2A task has the full text of each finished message.
- A2A: a `MessageOutput` that no delta carried now goes out after other text was
  streamed. This includes the final JSON object of a streaming `ParallelAgent`,
  and of a `GraphAgent` with more than one sink. AG-UI, and A2A with a provider
  that does not stream, already send it.
- AG-UI: a message id or a tool call id can start again after its end, and the
  content then appends. A client must not treat the second START as a new item.
- AG-UI: the text of a one-sink `GraphAgent` comes once.

Documents: the module docs of `map.rs` and `rpc.rs`; the README of the crate and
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

1. **Ledger unit tests.** The four rows of the table; the `" a"`/`" an"` case;
   three branches; equal texts of two branches; a partial match that leaves the
   deltas for a sibling; multi-byte text; the 64 limit; the workflow message
   rule and each of its three conditions; the `tag` rule.
2. **`json_tail` unit tests.** For a set of values (nested objects, arrays,
   escapes, surrogate pairs, negative and decimal numbers, `null`, `true`), in
   compact, spaced and reversed key order: cut the text at each character
   boundary and check that `sent + tail` parses to the value. Also a
   contradiction, a blank text and a complete text.
3. **Mapper tests.** Each table row; a message that is reopened, still open, or
   mixed; a cut call with an open, closed and buffered span; an alias id. The
   existing helpers check that spans do not overlap.
4. **A2A tests.** Partial deltas then the item: the frames and the stored
   artifact are equal and complete. A streaming agent, then a non-streaming one.
5. **Runs with real workflow agents**, each with `ParallelAgent` and with
   `GraphAgent`, through `TokioRunner`, for A2A and for the mapper. Branch A
   holds the floor in a tool that waits. Branch B gives a part of its deltas
   before that, and then finishes a message and a tool round. Signals fix the
   order. One form cancels, one form times out in paused time. Also the normal
   end of a one-sink `GraphAgent` (the text comes once) and of a `ParallelAgent`.
6. **G5.** The existing tests of the crate stay green with no change to their
   assertions. If one asserts a fault from this document, the plan names it.
