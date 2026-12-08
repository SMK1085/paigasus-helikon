# SMA-908: repeated calls to an unknown tool

Status: approved by Sven on 2026-12-08. Linear: SMA-908. Related: SMA-903
(PR #458).

## 1. Intent

An agent can have tools, and its model can call a tool name that the agent
did not register. The loop then sends the result `unknown tool: <name>` to the
model, and the run continues. SMA-903 kept this recovery on purpose, so that a
model can correct a wrong name.

But a model can repeat the wrong call on each turn. Each turn uses one turn of
the budget, until the run fails with `MaxTurnsExceeded` (default `max_turns` is
16). The run uses tokens for all of these turns, and the error does not tell
the cause.

This change stops such a run early, with an error that tells the cause. A
model that corrects the name continues as before.

## 2. Goals, non-goals, anti-goals

Goals:

- A run fails when the model makes only unknown calls on 3 turns in sequence.
- The error tells that the cause is unknown tool calls, and names them.
- The local driver and the Temporal driver make the same decisions. On
  Temporal the error arrives as `AgentError::Other` with the same text, as
  the other refusal errors do.
- No breaking change to the public API of `paigasus-helikon-core`.

Non-goals:

- A setting for the limit. The limit is a fixed constant (see section 5.3).
- A change to agents with no tools and no handoffs. SMA-903 already fails
  them on the first tool call (`ToolCallsWithoutTools`).
- A change to the `Finalizing` and `RepairingOutput` states.
- A change to the text `unknown tool: <name>`, for example a list of the
  registered names or a warning (see section 9).

Anti-goals (a failure even if the code works):

- A model that corrects the name on the second or third turn must not fail.
- A turn that holds one known call must not count, also when other calls in
  the turn are unknown. That model makes progress.
- The rule must not break Temporal replay for runs that do not reach the
  limit.

## 3. Decisions

Sven decided these on 2026-12-08 (option A, with the proposed defaults).

1. **What counts.** Turns in sequence in which every tool call is unknown. A
   turn that holds at least one known call, or no tool call, ends the
   sequence. A turn with no tool call ends the run, so inside one run it ends
   the sequence. For a continuation with no new input, see section 5.2. The
   total number of unknown calls in the run does not matter.
2. **The limit.** N = 3. The third such turn in sequence fails the run. The
   loop runs none of the calls of that turn. So the model gets the result
   `unknown tool: <name>` twice and has two chances to correct the name.
3. **The limit is fixed**, not a setting in `RunConfig`. A setting can come
   only through a new `TransitionCtx` field, and `runtime-temporal` builds
   `TransitionCtx` as a struct literal. That would be a breaking change of
   core and of every crate that depends on it.
4. **The count comes from the conversation**, not from a field in
   `LoopState`. `transition()` already receives `ctx.conversation`. A new
   field in `LoopState::CallingModel` or `LoopState::ExecutingTools` would
   also be a breaking change, because `runtime-temporal` builds
   `LoopState::CallingModel { turn, usage }` as a struct literal
   (`driver.rs`, lines 154 and 281). The conversation is deterministic in
   Temporal, so `transition()` stays pure and replayable.
5. **A new error variant**, `AgentError::UnknownToolCallsRepeated`. The
   rule does not reuse `ToolCallsWithoutTools`, because that text says that
   the agent has no tools, which is false here.

## 4. Approaches that were considered

- **A. Count from the conversation, with a fixed limit.** Chosen. It is pure,
  Temporal can replay it, and the public API does not change. The release is
  a patch bump of core and the facade cascade. The cost: the limit is a
  constant that a user cannot change.
- **B. A counter in `LoopState` and the limit in `RunConfig`.** Rejected. The
  limit is configurable, but the change breaks the public API of core
  (fields on `LoopState` variants and on `TransitionCtx`). Core goes to
  0.10.0 and every dependent crate needs a breaking bump
  (`scripts/check-breaking-cascade.sh`). It also adds a field to the
  serialized Temporal `WorkflowInput.config`.
- **Count all unknown calls in the run.** Rejected. A long run with a few
  wrong names between correct calls would fail, but that model makes
  progress.

## 5. Behaviour

### 5.1 Known and unknown calls

The rule judges the current turn and the earlier turns in two different ways.

- **A call of the current turn** (in `items`) is **unknown** when its name is
  not the `name` of a `ToolDef` in `ctx.tools` and not the `tool_name` of a
  `HandoffDef` in `ctx.handoffs`. These are the same sets that the executors
  use to find a tool (the SMA-903 contract: a driver passes the same tool set
  that it executes). An empty name (`""`, from a call with no name) is
  unknown, as in the executors.
- **A call of an earlier turn** is **unknown** only when the conversation
  holds a `ToolResult` with the same `call_id` in the result group that
  directly follows that turn. The `content` of the `ToolResult` is exactly one
  `ContentPart::Text` equal to `unknown tool: <name>`, with the call's own
  name. The search covers only that group, because call ids can repeat across
  turns. Both executors make exactly this result for an unknown tool
  (`agent.rs`, about line 805; `tool_exec.rs`, about line 63). Any other
  earlier call is known, also when no `ToolResult` for it exists (for
  example a deferred call).

Why the earlier turns use the recorded result and not the current tool set:
the tool set can change between workers, deploys and a resume. A
`ToolSource` or MCP server resolves once in each worker process
(`tool.rs`, about lines 362-381), and a resume allows a removed tool
(`resume_exec.rs`, about lines 32-34). If the rule judged the earlier turns
against the current tool set, a renamed tool would change the count on
replay and cause a non-determinism error, and on resume a removed tool would
take away the model's chances. The recorded result is what the model saw,
and Temporal records it in the history. So the earlier turns replay the
same.

### 5.2 The count

The count runs at the `CallingModel` state, on a `ModelResponse` whose
`items` hold at least one `Item::ToolCall`, and only when every tool call in
`items` is unknown (section 5.1). In any other case the rule does nothing.

The count is the number of model turns in sequence, at the end of the
conversation, in which every tool call is unknown. The current turn is
included. The walk stops when the count reaches the limit (3). So the count,
and the `turns` field of the error, are never more than 3.

How the turns are found in `ctx.conversation`:

- The driver appends the items of the current turn to the conversation
  before it calls `transition()`. This is the documented `TransitionCtx`
  contract. Both drivers do this (local: `agent.rs`, about line 1639;
  Temporal: `driver.rs`, about line 301). No other caller of `transition()`
  exists in the workspace.
- Both drivers append one consecutive group of `ToolResult` items for each
  tool turn (local: `agent.rs`, about lines 1701-1722; Temporal:
  `driver.rs`, about lines 330-339).
- The `ToolResult` items split the conversation into **segments**. A segment
  is the items between two groups of `ToolResult` items, or between the start
  and the first group. The last segment is the current turn. The current
  turn is judged from `items` (section 5.1), and the walk starts at the
  segment before it.
- Walk the earlier segments from the end to the start, until the count
  reaches 3. For each segment:
  - If the segment holds no `ToolCall`, stop. Do not count it.
  - If the segment holds a known `ToolCall` (section 5.1), stop. Do not
    count it.
  - Else, count it. If the segment also holds a `UserMessage` or a `System`
    item, stop after this segment: the model turn after a new input starts
    a new sequence.
- If the current turn holds a `UserMessage` or a `System` item, the walk does
  not look at earlier segments. (This does not occur with the current
  drivers, but it keeps the rule correct.)
- `AssistantMessage` items and other item kinds in a segment do not change
  the result. They can come before or after the calls of the same turn.
- A conversation that does not hold the current turn (a driver that breaks
  the contract), or an empty conversation, gives a count from `items`
  alone, so at most 1. The rule then never fires: it fails open.

Consequences:

- A run whose input holds a `UserMessage` or a `System` item starts a new
  sequence. The local driver puts the session history in the conversation,
  but the new message ends the old sequence.
- A run whose input holds no new message continues the sequence of the
  history. Examples: a continuation with empty input after `RunStopped` or
  `MaxTurnsExceeded`, and a resume that holds only resolutions. This is
  intended: the model has the same context and has had its chances. (My
  call; see section 9.) This is also true when the earlier run ended with a
  text answer. The conversation does not mark where a run ends, and a final
  text answer looks the same as text before a tool call. So the text answer
  does not end the sequence. Example: the model calls `x` twice, answers in
  text, and the run completes. A `Runner::resume` with no new input then
  fails on the first call to `x`.
- A resume after a deferral runs the approved calls first and splices their
  results into the conversation. An approval exists only for a registered
  tool (SMA-903, section 4.3). Those results are not `unknown tool: ...`, so
  the deferred turn is known and ends the sequence.
- A handoff starts a new sequence. `thread_handoff_transcript` removes all
  `ToolCall` and `ToolResult` items and adds a `UserMessage`.
- A turn-checkpoint `Inject` (local driver only) pushes a `UserMessage` into
  the conversation (`agent.rs`, about lines 1385-1406). It ends the sequence,
  as any new input does. A checkpoint that injects on each boundary
  therefore turns the rule off for that agent. This is intended: the injected
  message is new input that the model can act on. (My call; see section 9.)
  Hook injections go only into the request, not into the conversation, so
  they do not end the sequence.

### 5.3 The fail rule

A new arm in `transition_inner`:

- State `CallingModel`, input `ModelResponse` with at least one
  `Item::ToolCall`, every tool call of the turn unknown, and a count of 3.
- The loop runs no tool call and fails the run with
  `AgentError::UnknownToolCallsRepeated`. The arm uses `fail_turn`, as the
  SMA-871 and SMA-903 arms do. So the turn emits `ModelUsage`, the
  `MessageOutput` events of the turn, and one `RunFailed` event. It emits no
  `ToolCallItem`.
- Arm order: **after** the `MalformedOutput`, `Length`/`ContentFilter`,
  `ToolChoice::None` and `ToolCallsWithoutTools` arms, and **before** the
  tool fan-out arm. So those errors keep their priority. An agent with no
  tools and no handoffs still gets `ToolCallsWithoutTools` on the first
  call, and never reaches the new arm. An agent with handoffs and no tools
  can reach the new arm. It is in scope.
- A turn that holds a handoff call never matches, because a handoff name is
  known.
- `finish_reason` does not matter (`Stop`, `ToolCalls` or `Other(..)`).
- Relation to `max_turns`: the new arm runs on the model response, before
  the tools run. The `MaxTurnsExceeded` checks run at the `CallingModel`
  boundary and after the tool results. With `max_turns = 3`, the third turn
  (turn 2) fails with `UnknownToolCallsRepeated`. With `max_turns` of 2 or
  less, `MaxTurnsExceeded` comes first.

The limit is a private constant in `loop_state.rs`:

```rust
/// The number of turns in sequence with only unknown tool calls after which
/// the run fails with `AgentError::UnknownToolCallsRepeated`.
const UNKNOWN_TOOL_TURN_LIMIT: u32 = 3;
```

Public docs write the number "3" in prose. They do not intra-doc-link this
private constant, because `rustdoc::private_intra_doc_links` fails the
`-D warnings` docs gate.

### 5.4 The new error variant

In `AgentError` (`agent.rs`), next to `ToolCallsWithoutTools`:

```rust
/// The model called only unknown tools on several turns in sequence. The
/// loop fails the run and does not run the tool calls of the last turn.
#[error("the model called only unknown tools on {turns} turns in sequence, so the run stopped and the last tool calls were not run: {}", crate::model::cap_names(.tool_names))]
#[non_exhaustive]
UnknownToolCallsRepeated {
    /// The number of turns in sequence with only unknown tool calls.
    turns: u32,
    /// The names of the unknown tool calls of the last turn.
    tool_names: Vec<String>,
},
```

`AgentError` is `#[non_exhaustive]` and already has field variants, so the
new variant is an additive change. `turns` is the count from section 5.2,
so it is 3 today. The field keeps the error correct if the limit changes.

On Temporal, the error arrives as `AgentError::Other` with the same text
(`runtime-temporal/src/error.rs`, about lines 126-128), as
`ToolCallsWithoutTools` and `ToolCallsForbidden` do.

### 5.5 Rustdoc of the driver contract

Update the doc comments of `TransitionCtx::conversation` and
`TransitionCtx::tools` (`loop_state.rs`, about lines 194-208). They must say:

- `transition()` reads the earlier tool turns in `conversation` to count
  turns with only unknown calls.
- The driver must append the items of the current turn before it calls
  `transition()`, and must keep the `ToolResult` items, with the exact text
  of the executors, in the conversation.

### 5.6 What does not change

- The executors. Turns 1 and 2 of a sequence still get `unknown tool:
  <name>`, with no `PreToolUse` hook and no permission check (SMA-903).
- The public types `LoopState`, `TransitionCtx`, `RunConfig`, and the
  Temporal `WorkflowInput`.

## 6. Tests

`loop_state.rs` has no test module. Put the unit tests in
`crates/paigasus-helikon-core/tests/transition_unit.rs`.

**Important:** the existing helpers in `transition_unit.rs` pass
`conversation = vec![]`. With an empty conversation the count is at most 1,
so a new test with that helper would pass for the wrong reason. Each new
test must build a conversation that holds the earlier turns (with their
`ToolResult` items) and the current turn's items.

Unit tests (`transition()` with a context that has one tool, `known`):

- Three turns in sequence, each with only the unknown call `x`: the third
  `ModelResponse` gives `Failed(UnknownToolCallsRepeated { turns: 3,
  tool_names: ["x"] })`, and the events are `ModelUsage`, `MessageOutput`
  (when the turn has text), `RunFailed`, with no `ToolCallItem`.
- Two such turns, then a turn with `known`: fan-out to `ExecutingTools`.
- Two such turns, then a turn with `known` and `x` together: fan-out.
- `x`, `x`, `known`, `x`, `x`: fan-out (the count is 2, not 4).
- Two such turns before a `UserMessage` (old history), then one turn with
  only `x`: fan-out (the count is 1).
- A `ToolResult` group, then an injected `UserMessage`, then a turn with
  only `x`: the count is 1.
- A compaction `System` item in history before two such turns, then a third
  such turn: the `System` item stops the walk only when it is in one of the
  counted segments. Pin the behaviour of section 5.2.
- A turn with an `AssistantMessage` after the tool call, in the same turn:
  the turn still counts.
- An earlier call to a name that is not in the current tool set, whose
  recorded result is a normal tool result (not `unknown tool: ...`): it is
  known, so it ends the sequence (the renamed-tool case).
- Resume layout: an earlier turn with a known call and its spliced result,
  no new input, then two turns with only `x`: fan-out (the count is 2).
- Empty-input continuation: two turns with only `x` in history and no new
  input, then one more such turn: fails (the count is 3).
- An empty conversation, or a conversation without the current turn: fan-out.
- `Stop`, `ToolCalls` and `Other(..)` finish reasons all fail on the third
  turn.
- A handoffs-only agent (no tools) with three turns with only unknown calls:
  fails with `UnknownToolCallsRepeated`.
- Two turns with only `x`, then a turn with a handoff call and `x`: goes to
  `ApplyingHandoff`.
- Arm order: an agent with no tools and no handoffs gets
  `ToolCallsWithoutTools` on the first call; `ToolChoice::None` gets
  `ToolCallsForbidden`; `Length` gets `ToolCallsNotRun`.
- `max_turns = 3`: the third turn fails with `UnknownToolCallsRepeated`, not
  `MaxTurnsExceeded`.

End-to-end tests (the acceptance criteria):

- Local driver, with a scripted mock model and an agent with one tool:
  - A model that calls `x` on each turn. Give the mock at least 4 scripts
    (`MockModel` fails with "no more scripted responses" when it runs out,
    see `core/tests/common/mod.rs`, about lines 44-49). The run fails with
    `UnknownToolCallsRepeated { turns: 3, .. }`, the model is called exactly
    3 times, and 2 `ToolOutputItem` events hold `unknown tool: x`. The
    session holds 2 `ToolCalled` and 2 `ToolReturned` events and no
    `ToolCalled` for the third turn (pattern: `core/tests/unknown_tool.rs`,
    about lines 88-120). On the current code this test must fail with an
    error that is not `UnknownToolCallsRepeated`.
  - A model that calls `x` twice, then the known tool, then answers: the run
    completes. This test passes on the current code. Mutation-check it
    against named mutants instead: a limit of 2 (off by one) must make it
    fail. The unit test `x, x, known, x, x` covers a mutant that does not
    reset the count, or that counts all unknown calls in the run.
- Temporal (mandatory), `driver.rs` tests with the `plan_with_tool()` helper
  and `tool_choice_none_turn_with_tool_call_finishes_failed_without_tools`
  as the template:
  - Three turns with only unknown calls: count the
    `DriverEffect::ExecuteTools` effects (exactly 2), and assert that the
    `next_effect` after the third model turn is `Finished` with the
    `UnknownToolCallsRepeated` text.
  - The model corrects the name on the third turn: the workflow completes.

The builder runs the full workspace test suite. An existing test whose model
makes only unknown calls on 3 or more turns in sequence now fails. Do not
invert its assertion. Find out what the test checks, and change its script so
that it still checks that (for example, use a known name). The challenger
found no such test in `transition_unit.rs`, `failure_slot.rs`,
`turn_checkpoint.rs`, `collect_typed.rs` or the Temporal driver tests, but
it did not run the suite.

## 7. Rollout, Temporal and release

- **Replay.** The change is replay-breaking for a Temporal run in progress
  whose model already made only unknown calls on 3 turns in sequence and that
  scheduled the tool activities of the third turn. On replay,
  `transition()` now fails the run at that turn, so Temporal reports a
  non-determinism error. Other runs replay without a change, because the
  earlier turns are judged by their recorded results. Before the upgrade,
  drain the in-flight runs, or use a blue-green task queue (see "Upgrade
  Discipline and Determinism" in the `paigasus-helikon-runtime-temporal`
  crate docs).
- **The tool set is part of the replay surface for the current turn.** This
  was already true before this change: the executor's unknown-tool decision
  depends on the tool set. The new rule adds one more decision for the
  current turn. Add a sentence to "Upgrade Discipline and Determinism" in
  `runtime-temporal/src/lib.rs` (about lines 330-345): the set of registered
  tool names, MCP names included, is part of the replay surface, so drain or
  use a blue-green queue before you rename or remove a tool.
- Add "Upgrade notes" to `crates/paigasus-helikon-core/CHANGELOG.md` and
  `crates/paigasus-helikon-runtime-temporal/CHANGELOG.md`:
  - The new error, the limit of 3, what counts, and what resets the count
    (new input, a handoff, a checkpoint `Inject`, a turn with a known call).
    A continuation with no new input continues the count.
  - The agents that now fail earlier: any agent with tools or handoffs, also
    a handoffs-only agent, an `AgentAsTool` sub-agent (the parent sees a
    tool error), a workflow child and a `SwarmAgent` member.
  - Streaming clients get `ToolCallDelta` for the third turn before
    `RunFailed`, as with SMA-903. On AG-UI they see
    `TOOL_CALL_START`/`ARGS`/`END`, then `RUN_ERROR`.
  - A custom driver must append the items of the current turn to the
    conversation before it calls `transition()` (already the contract), and
    must keep the `ToolResult` items with the executors' text. Else the count
    is wrong (it fails open).
  - The replay break, the tool-set replay note, and the Temporal error shape
    (`AgentError::Other`).
- Update the book:
  - `docs/book/src/concepts/agent-loop.md`, about line 55 ("the run
    continues"): add the limit of 3.
  - The same file, about line 68: add the new variant to the list of errors
    that arrive on Temporal as `Other`.
  - `docs/book/src/concepts/permissions-guardrails-hooks.md`, about line 347
    (the model gets `unknown tool: <name>` at once): add that the run fails
    after 3 such turns in sequence.
  - `mdbook build docs/book` must stay clean.
- No crate README changes: the public usage does not change. The builder
  confirms this for the core README.
- Commit type `fix(core)`. release-plz gives core a patch bump and the facade
  cascade. The new variant is additive, so no breaking cascade applies.

## 8. Left to the builder

- The exact form of the segment walk (one helper function in
  `loop_state.rs` is the expected shape).
- The names of the new tests and test helpers.
- The exact text of the CHANGELOG, rustdoc and book entries.

## 9. Spec challenge (2026-12-08)

The spec challenger (Opus) gave "approve with changes" and no blocker. It
confirmed that both drivers append the turn items before `transition()`, that
each tool turn has one consecutive `ToolResult` group, the resume and
handoff layouts, the arm order, the `max_turns` interaction, and the Temporal
error mapping.

Folded in:

- MAJOR: the claim "the tool set does not change in one run" was false
  (deploys, MCP sources, resume). Earlier turns are now judged by their
  recorded result `unknown tool: <name>`, not by the current tool set
  (section 5.1). The tool-set replay note goes into the Temporal docs.
- MAJOR: the mutation-check text for the local tests was wrong. The first
  test now has at least 4 scripts and asserts 3 model calls. The second test
  is checked against named mutants (section 6).
- The walk stops at the limit, so `turns` is at most 3.
- The checkpoint `Inject`, empty-input continuation and resume cases are
  defined (section 5.2), with tests.
- More unit tests: handoffs-only agent, handoff with an unknown call,
  `Other(..)` finish reason, empty conversation, compaction `System` item,
  renamed tool. A note that the new tests must build a real conversation.
- More upgrade notes and book places (streaming, handoffs-only agents,
  `permissions-guardrails-hooks.md`, the Temporal `Other` list).
- Rustdoc of `TransitionCtx::conversation` and `TransitionCtx::tools`.
- The goal wording for the two drivers, and the Temporal and session
  assertions in the tests.

My calls on the challenger's questions (Sven can change them):

1. A checkpoint `Inject` ends the sequence, also when it injects on each
   boundary. Reason: the injected message is new input that the model can
   act on, and the rule treats every new input the same.
2. A run with no new message (empty-input continuation, or a resume with
   only resolutions) continues the sequence from the history. Reason: the
   model has the same context and has already had its chances.
3. The text `unknown tool: <name>` does not change (no list of tool names,
   no warning). Reason: it changes the SMA-903 text and tests, and it is a
   separate improvement. It can be a follow-up issue.
4. A handoffs-only agent is in scope. The rule applies to it as written.

## Final review (2026-12-08)

The final review found that a text-only final answer of a completed run does
not end the sequence for a next run with no new input, for example
`Runner::resume` or `resume_streamed`. The controller ruled that this is the
intended behaviour (section 9, call 2). It is documented in section 5.2 and
in the upgrade notes, and a unit test pins it. The cost: on `main` such a
resumed run continued, and now it can fail on the first unknown call. A real
fix needs a run-boundary marker in the conversation.
