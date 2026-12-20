# SMA-967: a resumed run whose history ends with an assistant message

- Issue: SMA-967
- Related: SMA-956 (the finalizing turn ends with a user message, PR #501),
  SMA-908 (the count of turns with only unknown tool calls)
- Approach A approved by Sven on 2026-12-20
- Challenged by the spec challenger on 2026-12-20 (verdict: approve with
  changes). The changes are in this version.

## 1. Problem

`Runner::resume` runs the agent on the stored history with no new input. Some
histories end with an assistant message. The first request of the resumed run
then also ends with an assistant message. Claude Sonnet 4.6, Sonnet 5.5 and
Opus 5.5 (Anthropic API and Bedrock) and Devstral 2 (Bedrock) reject a request
of that shape (see the SMA-956 spec, section 2).

A stored history ends with an assistant message in these cases:

- The finalizing call of an agent with an output type failed, for example on a
  rate limit. The session stores the text answer. It does not store the
  finalizing message of SMA-956.
- The repair call failed, or the repair output was invalid. The session ends
  with the invalid output.
- The run completed. The session ends with the final answer.
- An output guardrail stopped an agent with an output type. The session ends
  with the text answer. (Without an output type, the tripwire replaces the
  batch that holds the answer, so the session ends with the user message.)
- A turn that `fail_turn` stopped (tool calls cut, `ToolChoice::None`, unknown
  tools). The session stores its text, but not its calls.
- Sessions that failed before SMA-956 because of the prefill rejection.

A second form of the same defect: a `CompactingSession` can replace the whole
history with one `Item::System` summary. Compaction runs in `append`, so it can
run in the finalize step of the failed run. The resumed request then has no
message at all after the providers move the `System` items out. Gemini and
Anthropic reject that request.

The documented use of `resume` is to retry a failed run or to continue a
session. So all these cases must work.

## 2. Reproduction

Offline, on `main` at 9105f4e4, with `TokioRunner` and a `MemorySession`: an
agent with one tool and an output type answers in text. The finalizing call
fails. The session then holds `[UserMessage, AssistantMessage]`. The first
request of `TokioRunner::resume` is exactly
`[UserMessage "balance?", AssistantMessage "The balance is 5."]`.

The live rejection of this shape is known from SMA-956. The live tests of
section 7 run `resume` through `TokioRunner` on Bedrock and the Anthropic API.

## 3. Goals and limits

Goals:

- A run with no new input sends a first request whose last conversation turn
  is a user message, if the history ends with an assistant message or holds
  only `System` items. This applies to every provider.
- The same rule applies to agents with and without an output type.
- `TokioRunner` and `TemporalRunner` get the fix. `runtime-axum`,
  `runtime-actix` and the HTTP and WebSocket endpoints of `runtime-agentcore`
  use `TokioRunner` by default, so they get it too.
- A host with its own runner can use the same rule from core, with one call.

Out of scope:

- A run with new input that ends with an assistant message. A caller can send
  a prefill on purpose. That does not change.
- A direct `Agent::run` call. The agent cannot tell a resume from a prefill
  that the caller wants.
- The AG-UI endpoints of `runtime-agentcore`. They use a new session for each
  request, and the client sends the full history as new input.
- A resume of deferred tool calls. Its history ends with tool calls, and the
  resume adds their results.
- A history that ends with a tool call with no result.
- A resume on an empty session. The request then holds only the
  instructions. This does not change.
- A switch to turn off the added message. No use for it is known.

## 4. Approaches

- **A. The runner adds a user message that is not stored (chosen).** One rule
  for agents with and without an output type. The state machine does not
  change.
- **B. With an output type, go directly to the finalizing turn.** Rejected.
  Workflow agents give the same input to each child. A child with tools and an
  output type would then skip its tools, because the last answer can come
  from another agent. A check of the author needs the agent name in
  `TransitionCtx`. That struct has public fields and is not
  `#[non_exhaustive]`, so a new field is a breaking change.
- **C. Without an output type, return the stored answer with no model call.**
  Rejected. It reports a cut answer as complete. It also breaks the documented
  use of `resume` to continue a session.

## 5. Design

### 5.1 The rule in core

Core gets one public function in `runner.rs`, next to `effective_interrupt`.
The name is the builder's call, but it must not use "resume", because in this
codebase "resume" means the resume of deferred calls (`ResumePlan`). For
example:

```rust
/// Make the seed conversation of a run from the stored history and the new
/// input. A runner must use this function, and must not build
/// `history ++ input` itself.
pub fn seed_conversation(history: Vec<Item>, input: Vec<Item>) -> Vec<Item>
```

It returns `history ++ input`. It also pushes one continue message at the end
when all of these are true:

1. The input has no turn item. A turn item is any item except an
   `Item::System` and except a `UserMessage` whose text parts are all blank
   and that has no other parts. (The Anthropic translator drops such a user
   message.)
2. The combined list is not empty.
3. The last turn item of the combined list is an `Item::AssistantMessage`, or
   the combined list has no turn item. The second case is a
   `CompactingSession` summary.

An `AssistantMessage` with only reasoning or provider data counts as an
assistant message. A history that ends with a `ToolResult`, a `ToolCall` or a
user message gets no added message.

The text is the Gemini text:

```text
Continue.
```

The text names no author and does not ask for a repeat. A workflow child, a
`ParallelAgent` root or the root after a handoff gets the history of another
agent, so a text such as "give your answer again" would be wrong there. The
Gemini translator sends this text after a trailing model turn today.

The function logs one `tracing::debug!` with a `target:` when it adds the
message. No event shows the message, so this is the only trace.

### 5.2 The runners

`TokioRunner::load_and_record`, in the branch that does not resume deferred
calls: replace `snapshot.messages ++ input.messages` with
`seed_conversation(snapshot.messages, input.messages)`.

`TemporalRunner::load_and_record`: the same.

The recorder still gets the original `input.messages` before the merge. So
the session does not store the added message. This matches the finalizing and
repair messages. The `DurableDriver` emits no event for seed messages, so
Temporal also does not store it.

The condition is "no new turn item", not "called through `resume`".
`Runner::run` with an empty `AgentInput` is the same call. The HTTP runtimes
send an empty input when a request has no messages.

### 5.3 Effects

- **Each resume of such a history adds the message to its first request.** The
  model can give a new answer. Without an output type, that answer is the
  final output. After k resumes, the session log is
  `[user, assistant × (k+1)]`. It does not show the added messages.
- **An agent with an output type and tools** makes a normal turn, then the
  finalizing turn. **An agent with an output type and no tools or handoffs**
  goes directly to the finalizing turn. Its finalizing request then ends with
  the added message, and not with the finalizing message of SMA-956. The JSON
  schema still goes in `response_format`.
- **Tools.** The first turn of the resumed run has its tools. After a
  completed run, the model can call a tool with side effects again. The
  upgrade note says this.
- **Input guardrails** see the text of all user messages of the seed
  conversation. They now also see "Continue.".
- **`OnRunStart` injections** are `System` items after the added message. The
  Anthropic, Bedrock and Gemini providers move them to the system field. The
  last turn is still the added message.
- **Unknown tool calls (SMA-908).** The added message is new input. A tool call
  on the first turn of the resumed run therefore starts a new count, when the
  history ends with an assistant message. A history that ends with a tool
  result gets no added message, so that resume still continues the count.
- **Reasoning blocks.** The Anthropic and Bedrock translators do not send
  reasoning blocks in an assistant message at the end of the request. The
  stored answer is no longer at the end, so its blocks are now sent.
- **Temporal.** The message is in `WorkflowInput::conversation`, which the
  workflow records as its start input. A run in progress does not change on
  replay. The workflow code does not change.
- **Anthropic prompt cache.** A cache marker on the last message is now on the
  added message. The session does not store it.
- **Models that accepted the old request** now get one more user message. A
  model that treated the answer as a prefill no longer continues that text
  directly.
- **A host that writes a prefill to the session and then calls `resume`** now
  gets "Continue." after its prefill. Such a host must send the prefill as new
  input.

### 5.4 Release

No hand-bump. `runtime-tokio` and `runtime-temporal` are released crates, so
the same-PR caveat of CLAUDE.md does not apply (see
`docs/runbooks/release-ascend.md`, Caveat 1, and SMA-418, PR #80). The
squashed commit touches `crates/paigasus-helikon-core/src`, so release-plz
bumps core, the two runners and the facade in one release PR and publishes
them in dependency order. The PR only adds `[Unreleased]` upgrade notes.

### 5.5 Documentation

- `crates/paigasus-helikon-core/src/runner.rs`: the `Runner::run` docs
  ("seeds the conversation as `history ++ input.messages`"), the
  `Runner::resume` and `Runner::resume_streamed` docs, and a sentence for
  custom runners: use the new function.
- `crates/paigasus-helikon-runtime-tokio/src/lib.rs`: the doc of
  `load_and_record` ("as before").
- `crates/paigasus-helikon-runtime-temporal/src/runner.rs`: the module docs
  and the doc of `load_and_record`.
- `docs/book/src/concepts/agent-loop.md` (the unknown tool count paragraph):
  a no-input run on a history that ends with an assistant message starts a new
  count. A no-input run on a history that ends with a tool result continues
  the count.
- `docs/book/src/concepts/sessions.md` (the runner section, "Before the
  run"): describe the added message.
- `TRAILING_MODEL_TURN_PROMPT` comment in the Gemini translator: it names a
  resumed run as an example of a trailing model turn. Update it.
- New upgrade notes under `[Unreleased]` in the CHANGELOG of core,
  `runtime-tokio` and `runtime-temporal`. Do not edit released sections. Say
  that `resume` now works after a failed finalizing call, and list the effects
  of section 5.3.
- Crate READMEs: the builder must check the READMEs of `runtime-tokio` and
  `runtime-temporal` for a description of `resume`.

## 6. Tests

Unit tests, core (the new function):

- `[]` plus `[]` gives `[]`.
- A history that ends with a user message, a `ToolCall` or a `ToolResult`
  gives the list unchanged.
- `[User, Asst]` gives `[User, Asst, User "Continue."]`.
- `[System, User, Asst, System]` gives the added message at the end.
- `[System summary]` gives `[System summary, User "Continue."]`.
- An `Asst` with only a `Reasoning` part at the end gives the added message.
- New input with a user message gives no added message.
- New input that ends with an assistant message (a prefill) gives no added
  message.
- New input with only `System` items, or with only a blank user message, gives
  the added message after a history that ends with an assistant message.

Integration tests, `runtime-tokio`:

- The reproduction of section 2: the finalizing call fails, then `resume`.
  The first request of the resume ends with "Continue.". The finalizing
  request of the resume ends with the finalizing message. The session stores
  no added message.
- The same with `resume_streamed`.
- An agent with an output type and no tools: after a failed finalizing call,
  the resume goes to the finalizing turn, and its request ends with
  "Continue.".
- An agent without an output type: `resume` after a completed run (change of
  the existing `resume_continues_from_history_without_new_turn`). Then a second
  `resume`: its request holds exactly one added message, and the log grows by
  one assistant message only.
- `run` with new input that ends with an assistant message: the request ends
  with that assistant message.
- A resume of deferred calls adds no message.
- A `CompactingSession` with `threshold(1)`: after compaction, the resume
  request ends with "Continue.".
- An `OnRunStart` injection on a resume: the request is
  `[..., Asst, User "Continue.", System]`.
- A `SequentialAgent` through `TokioRunner`: the first request of each child
  ends with "Continue.".
- SMA-908 through the runner: a history with unknown tool calls that ends with
  a tool result keeps the count on a resume. A history that ends with an
  assistant message starts a new count.

Unit test, `runtime-temporal`: `load_and_record` adds the message for an empty
input and a history that ends with an assistant message, and not for a new
input. The drained recorder events do not hold the added message.

## 7. Live tests

Ignored tests. They need a valid AWS SSO session and, for the Anthropic API,
an API key. The test writes `[user, text answer]` to a `MemorySession` and
calls `TokioRunner::resume` on a full agent with a tool and an output type. If
the provider crates cannot take `runtime-tokio` as a dev-dependency, the
builder can put the test in the facade crate. The dev-dependency must be
path-only.

- Bedrock `eu-central-1`: Sonnet 5.5, Opus 5.5, Devstral 2, Haiku 4.5 and
  Nova Lite.
- Anthropic API: Sonnet 5.5.
- With adaptive thinking: Sonnet 5.5 or Opus 5.5, one run on each provider.
- An agent without an output type on Sonnet 5.5 (Bedrock).

Record the results in the PR body. If a run cannot happen, the PR body says
"not tested live" for it.
