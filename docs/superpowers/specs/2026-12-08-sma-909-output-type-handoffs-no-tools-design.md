# SMA-909: an agent with an output type, handoffs and no tools offers its handoffs

## Intent

An `LlmAgent` can have an output type, one or more handoffs, and no tools.
Today, the `Start` arm of `transition_inner` sends this agent directly to the
constrained finalizing turn. That turn sends no tools, so the model never sees
the handoff transfer tools, and the agent can never hand off.

## Goal

An agent with handoffs gets a normal first turn with its transfer tools, also
when it has an output type and no tools. The finalizing turn comes after a turn
with no tool call, as for an agent with tools.

## Non-goals

- No change to the finalizing turn itself. It still sends no tools.
- No change to the Phase 2 finalize arm (`CallingModel` + response with no tool
  call → `Finalizing`).
- No change to an agent without handoffs. An agent with an output type, no
  tools and no handoffs still goes directly to `Finalizing`.
- No handoff support on Temporal.
- No check of the target's output against the parent's output type after a
  handoff. That is the existing handoff behaviour for agents with tools.

## Approaches

1. **Chosen: extend the `Start` guard.** Change
   `Some(out) if ctx.tools.is_empty()` to
   `Some(out) if ctx.tools.is_empty() && ctx.handoffs.is_empty()`. This is the
   same "no tools" test that the SMA-903 `ToolCallsWithoutTools` arm uses. It is
   also the same as `turn_tools(ctx).is_empty()`.
2. **Rejected: use `turn_tools(ctx).is_empty()` as the guard.** It is equal in
   behaviour. It reads less clearly next to the SMA-903 arm, which tests the
   two slices.
3. **Rejected: add a shared helper `has_no_turn_tools(ctx)`.** Two call sites
   do not justify a helper. The same expression in both places is enough.
4. **Rejected: offer the transfer tools on the constrained turn itself.** This
   would cost one model call, not two. But the `Finalizing` and
   `RepairingOutput` arms treat any tool call as an error. The Anthropic
   structured output uses its own forced tool, and `constrained_settings`
   clears `tool_choice`. Providers differ in how they combine a response
   format with tools. The change would touch the finalizing protocol on every
   provider.

## Design

- `crates/paigasus-helikon-core/src/loop_state.rs`, `Start` arm: add
  `&& ctx.handoffs.is_empty()` to the `Finalizing` guard.
- Update the comment on the `ToolCallsWithoutTools` arm. It says that an agent
  with an output type and no tools never reaches that arm. The new text: an
  agent with an output type, no tools and no handoffs never reaches it.

### Tool choice (my call)

The affected agent now follows the same rules as an agent with tools:

- `ToolChoice::None`: the agent gets a normal turn in which it cannot call the
  transfer tools. This is one extra call with no benefit, but it is the same as
  for an agent with tools and `ToolChoice::None`. I keep one rule, not a
  special case.
- `ToolChoice::Required` or `ToolChoice::Tool { name }`: before the fix,
  `constrained_settings` cleared these. Now the first turn sends them. With
  `Required`, or a `Tool { name }` that names a transfer tool, the model must
  call a transfer tool, and every run hands off when the provider sends the
  choice. Bedrock omits a forced choice when extended thinking is on or the
  model rejects it, so that model can answer with text. This is what the
  setting asks for. A `Tool { name }` that names a different tool fails the first request
  on Bedrock and Gemini, because the first turn does not declare that tool.
  The upgrade note states both cases.

### Tests

In `crates/paigasus-helikon-core/tests/transition_unit.rs`
(`ModelSettings` has no `PartialEq`, so the tests check fields):

1. Output type, one handoff, no tools, caller `tool_choice = Some(ToolChoice::Auto)`
   → `Start` gives `LoopState::CallingModel { turn: 0, .. }` and `CallModel`.
   The request tools hold exactly the transfer tool, `tool_choice` stays
   `Some(ToolChoice::Auto)`, and `response_format` is `None`.
2. The same agent, after a first turn with no tool call → `Finalizing { turn: 1, .. }`.
   The request has no tools and `response_format: Some(JsonSchema { strict: true, .. })`.
3. The same agent, after a first turn that calls the transfer tool →
   `ApplyingHandoff`.
4. The same agent with `max_turns = 1`: turn 0 with no tool call →
   `Finalizing { turn: 1, .. }`. The run does not fail with `MaxTurnsExceeded`.
5. Extend `output_type_without_tools_starts_finalizing` (no handoffs): also
   assert that the request has no tools and that `response_format` is set.

In `crates/paigasus-helikon-core/tests/handoff.rs` (**required**): copy
`triage_routes_to_budgeting_not_investing` and give the triage agent an
output type and no tools. Give the target the same output type, no tools and
no handoffs. Assert the `HandoffItem`, and assert that the final output is the
target's JSON. Against the old code, this test fails: the transfer call
arrives on the finalizing turn, and no handoff happens.

For Temporal (AC 3), the test at
`crates/paigasus-helikon-runtime-temporal/src/driver.rs:625` checks that an
agent with an output type and no tools starts with a call to the model. If
cheap, extend it to assert the constrained request (no tools,
`response_format` set). This pins the claim that Temporal does not change.

## Temporal

The Temporal driver passes `handoffs: &[]` to `TransitionCtx`
(`crates/paigasus-helikon-runtime-temporal/src/driver.rs:194`). Registration
refuses an agent with handoffs
(`crates/paigasus-helikon-runtime-temporal/src/worker.rs:381`, tested at
`worker.rs:715`). `AgentPlan` has no handoffs field. On that path
`ctx.handoffs.is_empty()` is always true, so the new guard gives the same
result as the old one. The change is **not replay-breaking on
`paigasus-helikon-runtime-temporal`**.

`transition` and `TransitionCtx` are public. A custom durable driver that
passes handoffs and replays a run in progress gets a different `Start` result.
The upgrade note says this.

## Behaviour change for users

- An affected agent now makes two model calls when it does not hand off: one
  normal turn, then the finalizing turn. Before the fix, it made one call.
- The finalizing turn moves from `TurnStarted { turn: 0 }` to `turn: 1`. The
  run has one more `MessageOutput`, one more `ModelUsage`, one more `agent.turn`
  span and one more `gen_ai.chat` span. `OnTurnStart` fires two times. A hook
  that acts on a turn number can now trigger.
- With `max_turns = 1`, the run still succeeds with two calls, as an agent with
  tools does today. A call to an unknown tool on turn 0 now fails with
  `MaxTurnsExceeded`. Before, it went to the repair turn.
- After a handoff, the target's answer is the final output of the run. The
  parent's output type does not apply. `collect_typed::<ParentT>()` fails with
  `collect_typed: failed to deserialize final output` when the target's answer
  does not deserialize into `ParentT`. The usual cause is a target with no
  output type or an incompatible one. Use `collect()`, or give each target the
  same output type.
- Composite agents with this configuration change too: `SwarmAgent` members
  (the swarm adds full-mesh handoffs, so a member can now hand off and another
  member can give the answer), `AgentAsTool` sub-agents, workflow children and
  graph nodes.

## Docs and changelog

- `docs/book/src/concepts/agent-loop.md`:
  - Line 49 ("With an `output_type` configured…"): add the `Start` rule. An
    agent with an output type, no tools and no handoffs starts with the
    finalizing turn. An agent with handoffs first gets a normal turn with its
    transfer tools.
  - Line 55: "An agent with tools does not fail in this way" becomes "tools or
    handoffs". Remove "An agent with an output type and no tools does not
    change", because line 49 now states the rule.
- `docs/book/src/concepts/structured-output-builder.md`: add that after a
  handoff, the target's answer is the final output and the parent's output
  type does not apply.
- `crates/paigasus-helikon-core/CHANGELOG.md`: add `### Upgrade notes` under
  `## [Unreleased]` with the behaviour changes above. Say by name that it
  corrects the 0.9.4 note "An agent with an output type and no tools does not
  change. It starts with the finalizing turn." That note is now true only
  without handoffs. Do not edit the released 0.9.4 section. release-plz adds
  the `### Fixed` line from the commit.
- No README change: no crate README describes this path.

## Release

A `fix(core)` commit. release-plz gives core a patch bump (0.9.5) and the
facade cascade, as for SMA-903. No public API changes, so the breaking-cascade
guard does not apply. The patch bump is to be confirmed at the spec gate.

## Left to the builder

- The exact test names and the helper use in `transition_unit.rs`.
- Whether the Temporal test extension is cheap.
