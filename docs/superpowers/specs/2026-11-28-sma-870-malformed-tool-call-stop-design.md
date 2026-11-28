# SMA-870: a malformed-output stop reason fails the turn

Linear: [SMA-870](https://linear.app/smaschek/issue/SMA-870). Follows SMA-864
(`docs/superpowers/specs/2026-11-26-sma-864-no-tool-calls-after-length-design.md`).

## 1. Intent

Some providers send a stop reason that says the model made a bad tool call or
bad output. Today these values map to `FinishReason::Other(..)`. After SMA-864,
the loop refuses tool calls only for `Length` and `ContentFilter`. So, for a
malformed stop:

- a turn with no tool calls ends the run as a success;
- tool calls whose arguments parse as JSON run;
- tool calls whose arguments do not parse fail the run with `AgentError::Other`.

A provider that says "this output is malformed" must not have its tool calls
run, and must not end the run as a success. This change adds a new
`FinishReason` variant for these values. The loop never runs a tool call from a
turn that ends with it, and never accepts that turn as the final answer.

## 2. Evidence (captured 2026-11-28)

The acceptance criteria ask for real traces. We tried to provoke each value and
did not reproduce any of them. The traces stay out of the repo (scratchpad,
session `83736dd3`), because they show only that the values did not occur.

- **Bedrock** (`eu-central-1`, ConverseStream, boto3 1.44.13, about 46 calls).
  Models: Nova micro/lite/pro, gpt-oss-20b, qwen3-32b, qwen3-coder-30b,
  devstral-2-123b, glm-5.3, glm-4.7-flash, nemotron-super-3, minimax-m2.5,
  Claude Haiku 4.5 / 5.5, Sonnet 4.6. Prompts: schema violations, escaped
  characters, broken JSON, 24 parallel calls; tool choice `any`, `auto`, forced.
  The probes did **not** use native structured output (`outputConfig`) or the
  synthesized structured-output tool.
  - `malformed_tool_use`, `malformed_model_output`: not reproduced. Every
    stream with a tool call ended with `tool_use`.
  - qwen3 and devstral sent **invalid JSON arguments under a normal
    `tool_use` stop** (a trailing comma, two objects joined, a truncated value).
    The accumulator already fails such a turn. A stop reason is not proof that
    the arguments are valid.
  - Nova Lite and Pro ended the stream with `modelStreamErrorException: Model
    produced invalid sequence as part of ToolUse` and no `messageStop`. That is
    a stream error, not a stop reason.
- **Gemini** (`streamGenerateContent?alt=sse`, 30 calls, models
  `gemini-3.8-flash`, `gemini-3.5-flash-lite`, `gemini-3.1-pro-preview`).
  - `MALFORMED_FUNCTION_CALL`, `UNEXPECTED_TOOL_CALL`, `TOO_MANY_TOOL_CALLS`:
    not reproduced. Schema violations, Python-style calls, huge arguments, and
    128 / 300 / 1000 parallel calls all ended with `STOP` and valid
    `functionCall` parts.
  - With no tools declared, or `functionCallingConfig.mode: NONE`, the model
    sent a real `functionCall` part with `finishReason: STOP`. See §7.

Conclusion: we do not know what content comes with these stops. The rule must
be safe for every case: no content, text only, tool calls with valid arguments,
and tool calls with invalid arguments.

## 3. Approaches

- **A. A new `FinishReason` variant, and the loop never runs or accepts the
  turn (chosen by Sven).** Typed for callers; the turn's text still reaches the
  caller as `MessageOutput`; a structured-output run keeps its repair turn
  (§5.1). Cost: a core API addition, a hand bump of core and the facade, and a
  mixed-fleet risk on Temporal (§8).
- **B. The same variant, but refuse only when tool calls are present.** This
  mirrors `Length`. Rejected: a malformed turn with no tool calls still ends as
  a success, which is the silent success this ticket removes.
- **C. Map the values to `Length` in the providers.** Rejected: the error text
  and telemetry name the wrong cause, and a turn with no tool calls succeeds.
- **E. The providers end the stream with `Err(ModelError::Other(..))` instead
  of `Finish`.** Bedrock already does this for a refused call and for "both
  tools fired". It needs no core API, no `transition` change, no hand bump, and
  has no mixed-fleet risk. Rejected (found by the spec challenge, 2026-11-28):
  callers get no typed variant, only text; the turn's text gets no
  `MessageOutput`; and a structured-output run loses its repair turn, because
  the model error ends the run.
- **(a) Leave as `Other`** keeps the bug. **(d) A core deny-list of provider
  strings** is rejected, because core must not know provider strings.

## 4. New public API (core)

### 4.1 `FinishReason::MalformedOutput(String)`

```rust
/// The provider reported that the model produced malformed output: a bad
/// tool call, a tool call the request did not permit, or output the provider
/// could not parse. The string is the provider's raw stop value, for example
/// `"malformed_tool_use"` or `"MALFORMED_FUNCTION_CALL"`. The loop does not run
/// the turn's tool calls and does not accept the turn as a final answer.
MalformedOutput(String),
```

- The name covers all mapped values. Two of them (`malformed_model_output`,
  `MALFORMED_RESPONSE`) are not about tool calls. A later rename would be a
  breaking change for every dependent, so the name is fixed now.
- The raw value stays in the variant, so the error text and logs show which
  provider value caused the failure.
- `FinishReason` is `#[non_exhaustive]`, so the variant is not a breaking
  change. The serde form is the default external tag:
  `{"MalformedOutput":"malformed_tool_use"}`.
- The tuple shape cannot take a second field (for example Gemini's
  `finishMessage`) later without a breaking change. We accept this: the shape
  matches `Other(String)`, and the variant cannot be `#[non_exhaustive]`,
  because the providers live outside core and must construct it.

### 4.2 `AgentError::MalformedModelTurn`

```rust
/// The model turn ended with `FinishReason::MalformedOutput` and held no
/// complete tool call. The loop fails the run instead of ending it as a success.
#[error("the model turn ended with {finish_reason:?} and held no complete tool call, so the run failed")]
#[non_exhaustive]
MalformedModelTurn {
    /// How the turn ended.
    finish_reason: crate::FinishReason,
},
```

`AgentError` is `#[non_exhaustive]` (`agent.rs:1765`), so this is not breaking.
A turn **with** tool calls uses the existing
`AgentError::ToolCallsNotRun { finish_reason: Some(MalformedOutput(..)), .. }`.
The `ToolCallsNotRun` contract is "the loop refused the turn's tool calls", so
callers that already match it see this refusal too. To detect every malformed
failure, a caller matches both shapes; the docs say so.

"Complete" is in the text because the Bedrock safety net names unnamed tool
blocks only for `ToolCalls`: a tool block with no input and no block stop then
emits no `ToolCallDelta`, so the turn can hold no tool call although the model
started one.

## 5. Loop rule

### 5.1 In `transition` (`loop_state.rs`)

**`CallingModel`.** Add one arm:

```text
(LoopState::CallingModel { .. },
 TransitionInput::ModelResponse { finish_reason: reason @ FinishReason::MalformedOutput(_), .. })
```

It comes after the `Start` arm and the max-turns arm (`loop_state.rs` about
line 240), and **before** the SMA-864 arm, the tool-call arm and the
no-tool-call arm. The pattern names `CallingModel` explicitly; it is not a
wildcard, so `ExecutingTools`, `NeedsApproval` and `Compacting` keep their
invalid-transition result.

- If the items hold a tool call: fail with `ToolCallsNotRun` (finish reason and
  tool names). No tool call and no handoff runs. A turn that holds only a
  handoff call fails the same way, and `tool_names` holds the handoff tool's
  name.
- If not: fail with `MalformedModelTurn`.
- In both cases, emit `MessageOutput` for each assistant message in the turn,
  then `RunFailed { error }`, then `NextAction::Terminate`. This is the SMA-864
  event order. The failed state carries no usage, as in SMA-864; the per-turn
  `gen_ai.chat` span still records the usage of the turn.

**`Finalizing` and `RepairingOutput`.** No new arm. In these states nothing
runs, and the turn is accepted only if `validate_terminal` passes. Add one
validation rule next to the existing "model called a tool on the constrained
finalizing turn" rule (`loop_state.rs` about lines 568 and 638): when
`finish_reason` is `MalformedOutput(raw)`, validation fails with
`"the provider reported malformed output ({raw})"`, whatever the text is.

- In `Finalizing`, this goes to `RepairingOutput`, as for any validation
  failure.
- In `RepairingOutput`, this fails with `InvalidStructuredOutput` and emits
  `StructuredOutputFailed`, as today.

Reason (spec challenge, 2026-11-28): Bedrock structured output forces the
synthesized `__paigasus_structured_output__` tool, so `malformed_tool_use` can
come on the finalizing turn. A hard failure there would remove the repair turn
and change the error from `InvalidStructuredOutput` to a new one. The rule
still never accepts a malformed turn: the turn can only be repaired.

Limit (local review, 2026-11-28): this rule applies only to a turn that
reaches `transition`. The Bedrock synthesized tool input becomes text, so it
reaches `transition`. If a constrained turn holds a real tool call whose
arguments do not parse, the turn fails before `transition`, as §5.2 and §5.3
say. The local driver then reports `ToolCallsNotRun` in every state, and the
Temporal activity fails with `ErrorKindPayload::Other`. That turn gets no
repair. SMA-864 has the same limit for `Length`.

### 5.2 In the local driver (`agent.rs` about line 1529)

When `acc.finish()` fails, the driver reports `ToolCallsNotRun` for
`Length | ContentFilter`. `acc.finish()` fails on invalid JSON arguments, on two
or more calls with a blank id, and on tool calls with no `Finish`. (It does not
fail on a missing tool name: `build_items` uses `unwrap_or_default`.) Add
`MalformedOutput(_)` to that match, so a malformed turn with broken arguments
reports `ToolCallsNotRun` and not `AgentError::Other`.

Update the `ToolCallsNotRun` doc comment (`agent.rs` about line 1860) to name
the new variant.

### 5.3 On Temporal (no code change)

The `call_model` activity runs its own accumulator (`activities.rs` about line
110). If the arguments of a malformed turn do not parse, the activity fails
with `ErrorKindPayload::Other` and the reassembly text. This is a non-retryable
application error, so Temporal does not call the model again. The turn never
reaches `transition`. SMA-864 accepted the same path for `Length`. If the
arguments parse, the activity returns the turn and `transition` applies §5.1.

## 6. Provider mapping

Each value gets an explicit arm and a test.

| Provider | Raw value | New mapping |
|---|---|---|
| Bedrock | `malformed_tool_use` | `MalformedOutput("malformed_tool_use")` |
| Bedrock | `malformed_model_output` | `MalformedOutput("malformed_model_output")` (Sven, 2026-11-28) |
| Gemini | `MALFORMED_FUNCTION_CALL` | `MalformedOutput("MALFORMED_FUNCTION_CALL")` |
| Gemini | `UNEXPECTED_TOOL_CALL` | `MalformedOutput("UNEXPECTED_TOOL_CALL")` |
| Gemini | `TOO_MANY_TOOL_CALLS` | `MalformedOutput("TOO_MANY_TOOL_CALLS")` |
| Gemini | `MALFORMED_RESPONSE` | `MalformedOutput("MALFORMED_RESPONSE")` |
| Gemini | `MISSING_THOUGHT_SIGNATURE` | stays `Other("MISSING_THOUGHT_SIGNATURE")` |
| LiteLLM | `malformed_tool_use`, `malformed_model_output` | `MalformedOutput(raw)` (unverified pass-through) |

- `UNEXPECTED_TOOL_CALL` is a call that the request did not permit, so it must
  not run.
- `TOO_MANY_TOOL_CALLS`: no source says that the calls are complete. The value
  can mean that the server cut a list of calls. §2 requires a rule that is safe
  for every case, so it maps to `MalformedOutput`. (The first draft kept it as
  `Other`; the spec challenge asked for the source, and there is none.)
- `MALFORMED_RESPONSE` is the Gemini value of the same kind as Bedrock
  `malformed_model_output`.
- `MISSING_THOUGHT_SIGNATURE` says that our request lacked a thought signature.
  That is a request error on our side (SMA-827 handles the round trip), not
  malformed model output, so the new variant would name the wrong cause. It
  stays `Other`, with a test that pins it.
- LiteLLM: SMA-864 accepted the raw `guardrail_intervened` value. If LiteLLM
  passes the Bedrock values through unchanged, one arm costs nothing. This is
  not verified, and the comment says so. The Gemini values through LiteLLM are
  not mapped.
- Bedrock: `finish_events` (`stream.rs` about line 376) gets an arm for
  `StopReason::MalformedToolUse | StopReason::MalformedModelOutput`. The raw
  string comes from `as_str()`. The safety net for unnamed tool blocks stays
  limited to `ToolCalls`.
- Gemini: `finish()` (`stream.rs` about line 98) gets an arm for the four
  values. Gemini still emits a `ToolCallDelta` for each `functionCall` part;
  the loop rule stops the call from running.
- Replace the tests that pin `Other` (`malformed_stop_reasons_stay_other` in
  Bedrock; the Gemini sweep rows at `stream.rs` about line 280), and update the
  comment at `crates/paigasus-helikon-providers-gemini/src/live_round_trip.rs`
  about line 126, which names `MALFORMED_FUNCTION_CALL` as an `Other` value.

## 7. Non-goals

- **Gemini tool calls when tools are off** (§2). Gemini can send a real
  `functionCall` with `STOP` when the request declared no tools or set mode
  `NONE`. The loop then runs a call the request did not offer. This needs its
  own Linear ticket.
- Anthropic and OpenAI mappings do not change. They document no malformed
  value. OpenAI Chat `function_call` carries a real call, so running it stays
  correct.
- The Nova `modelStreamErrorException` already becomes a stream error.
- Gemini's `finishMessage` is not parsed or carried (see §4.1).
- The Temporal error mapping stays lossy: `ErrorKindPayload::from_agent_error`
  maps `MalformedModelTurn` and `ToolCallsNotRun` to `Other { message }` with
  the same text, as for SMA-864.
- The evals script vocabulary (`ScriptFinishReason`,
  `crates/paigasus-helikon-evals/src/script.rs` about line 13) does not get the
  new variant. It is a public enum without `#[non_exhaustive]`, so a new
  variant is a breaking change for evals and its dependents. Known gap: a
  script with `other: malformed_tool_use` still runs the tools in evals, while
  a real provider run now fails.

## 8. Rollout and Temporal

`transition` runs in Temporal workflow code. The `call_model` activity returns
a `ModelTurnResult` that holds the `finish_reason`, and Temporal records that
result in the history (`runtime-temporal/src/activities.rs` about line 110,
`driver.rs` about line 289). `ModelTurnResult` is the only Temporal payload
that carries a `FinishReason`.

- **Replay of an old history is safe.** An old history holds
  `Other("malformed_tool_use")` (or another raw value). Provider code does not
  run on replay. A new worker replays the old value with the `Other` rule, so
  the commands do not change. This release changes `transition` but does not
  break replay. This is different from SMA-864, where `Length` was already in
  old histories. The crate docs ("Upgrade Discipline and Determinism",
  `runtime-temporal/src/lib.rs` about line 444) say that every release which
  changes `transition` is flagged, so the notes flag it.
- **An old workflow worker that reads a new result ends the run.** The SDK
  decodes the activity result inside the activity future. A decode error
  returns `ActivityExecutionError::Serialization`, and `run_effects` sends
  every activity error to `apply_model_failure` (`workflow.rs` about line 369).
  So the run completes as failed with a message that starts with `Payload conversion failed` (the `Display` of `ActivityExecutionError::Serialization`). It does
  not retry and does not wait for a new worker. This happens only when
  `call_model` ran on a new worker, got a malformed stop, and the next workflow
  task ran on an old worker.
- **An old activity worker still sends `Other(..)`.** Until every activity
  worker is upgraded, a new workflow worker runs those calls with the old rule.
- After the upgrade, a run that gets a malformed stop fails at that turn (or
  repairs it, on the structured-output path), where before it ran the calls or
  succeeded.
- On Temporal, a malformed turn with broken arguments fails `call_model` with
  the reassembly text (§5.3). The local driver gives the `ToolCallsNotRun` text.

The upgrade notes say these points and: upgrade every worker before new runs
start; during a rolling upgrade, a malformed stop can end a run with a payload
conversion error; to avoid it, drain in-flight runs or use a blue-green task
queue.

## 9. Release

This follows CLAUDE.md and `docs/runbooks/release-ascend.md`, and the SMA-868
precedent (`docs/superpowers/plans/2026-11-27-sma-868-anthropic-rustls-no-provider.md`,
Task 9).

- The providers use new core API, so bump core in the same PR: `0.8.5` →
  `0.8.6` in `crates/paigasus-helikon-core/Cargo.toml`, the
  `[workspace.dependencies]` pin, and the core CHANGELOG.
- A hand-bumped sibling needs a facade bump: `0.10.1` → `0.10.2`, its self-pin,
  and its CHANGELOG.
- **Core and the facade publish when this PR merges**, so release-plz does not
  write their CHANGELOGs. Write a dated section by hand in each, as SMA-868 did:
  - core: `## [0.8.6](<compare link>) - <date>` with `### Added` (the variant
    and the error), `### Fixed` (the loop rule) and `### Upgrade notes` (§8);
  - facade: `## [0.10.2](<compare link>) - <date>` with `### Other`.
- Bedrock, Gemini, LiteLLM and runtime-temporal: release-plz bumps them. Put
  their `### Upgrade notes` under `## [Unreleased]`. release-plz kept such
  notes in core 0.8.5 and runtime-temporal 0.7.4. runtime-temporal gets no
  code change; it pins core through the workspace (`^0.8.x`), and in SMA-864
  release-plz released it for the core commit.
- Run `cargo update -w` and check that `Cargo.lock` changes only workspace
  versions.
- The change is additive (both enums are `#[non_exhaustive]`), so it is not a
  breaking bump and the breaking cascade does not apply. Confirm with
  `scripts/check-breaking-cascade.sh` and the semver checks.
- The PR body says that the next release PR gives every core dependent a
  patch, because the packaged core requirement becomes `^0.8.6`.
- Commit scopes: `fix(core)` for the loop, `fix(providers)` for the mappings
  (precedent: #403). `providers-bedrock` and `providers-gemini` are not in
  `.versionrc`. `docs(spec)` and `docs(plan)` for the design files.

## 10. Tests

Core, pure `transition` tests in `crates/paigasus-helikon-core/tests/transition_unit.rs`:

1. `CallingModel` + `MalformedOutput` + a tool call → `Failed(ToolCallsNotRun)`,
   with the finish reason and tool names. No `ExecutingTools`.
2. The same with only a handoff call → `Failed`, `tool_names` holds the handoff
   name, no `ApplyingHandoff`.
3. `CallingModel` + `MalformedOutput` + text only → `Failed(MalformedModelTurn)`,
   with a `MessageOutput` event before `RunFailed`.
4. `CallingModel` + `MalformedOutput` + no items → `Failed(MalformedModelTurn)`.
5. `Finalizing` + `MalformedOutput` + valid JSON text → `RepairingOutput` (a
   `RepairStarted` event), not `Completed`.
6. `RepairingOutput` + `MalformedOutput` + valid JSON text →
   `Failed(InvalidStructuredOutput)` with `StructuredOutputFailed`.
7. `Other("MISSING_THOUGHT_SIGNATURE")` + a tool call → the tools run (no
   change).

Core, driver and serde:

8. End to end with the local driver and a mock model: a malformed turn with
   **valid** arguments fails the run, and `MockTool::invocations()` is empty.
   This is the acceptance test.
9. Driver: a malformed turn whose arguments do not parse →
   `ToolCallsNotRun { finish_reason: Some(MalformedOutput(..)) }`, not `Other`.
10. Serde round trip of `FinishReason::MalformedOutput("x")`, and the exact
    JSON form `{"MalformedOutput":"x"}`.
11. `Display` text of `MalformedModelTurn`.

Temporal:

12. Replay pin: decode `{"Other":"malformed_tool_use"}` inside a
    `ModelTurnResult` and assert `Other`, so that a later serde alias cannot
    break replay.
13. A `ModelTurnResult` with `MalformedOutput` round-trips through the payload
    codec.
14. `DurableDriver::apply_model` with a malformed turn that holds a call →
    `Finished(AgentFailed(Other))`, and never `ExecuteTools` (as SMA-864 test
    12).

Providers:

15. Bedrock: each of the two values → `MalformedOutput(raw)`; one case with a
    tool block before the stop, to show the tool delta still arrives.
16. Gemini: each value in the table → its mapping, including
    `MISSING_THOUGHT_SIGNATURE` → `Other`; one case with a `functionCall` part
    plus `MALFORMED_FUNCTION_CALL`.
17. LiteLLM: the two Bedrock values → `MalformedOutput(raw)`.

The input for the provider tests is synthetic. The Bedrock unit tests build SDK
enum values directly, as the existing tests do. The Gemini tests can do the
same, or use an SSE file under
`crates/paigasus-helikon-providers-gemini/tests/fixtures/*.sse`, which
`.gitattributes` already pins to LF. Each synthetic test or file carries a note
that says "SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870)", per
`CONTRIBUTING.md` → "Wire-format fixtures".

## 11. Docs

- `docs/book/src/concepts/agent-loop.md`: add the malformed rule next to the
  SMA-864 paragraph (about line 51), and say that a caller matches both
  `ToolCallsNotRun` and `MalformedModelTurn`.
- `docs/book/src/concepts/structured-output-builder.md` (about lines 120-132):
  add that a malformed finalizing turn goes to the repair turn.
- `docs/book/src/concepts/model-providers.md`: it has no finish-reason list.
  Add one sentence that says when a custom `Model` emits `MalformedOutput`.
- Crate READMEs: the builder checks the Bedrock, Gemini, LiteLLM and core
  READMEs for a finish-reason list. If there is none, no README edit is needed.

## 12. Left to the builder

- The exact test names, and where the driver tests live.
- The wording of the CHANGELOG entries, inside the points in §8 and §9.
- Whether the new `transition` arm shares a helper with the SMA-864 arm.
