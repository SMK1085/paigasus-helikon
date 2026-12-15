# SMA-874: one cancel token for each tool call

- Issue: [SMA-874](https://linear.app/smaschek/issue/SMA-874/a-tool-that-cancels-its-toolcontext-token-also-cancels-every-other)
- Related: SMA-872 (where a cancel stops tool calls). SMA-874 does not change SMA-872's checks.
- Status: approach 1 approved by Sven on 2026-12-15. Revised after the spec challenge of
  2026-12-15 (see "Challenge changelog").
- Size: a small change. This is the short design.

## The problem

`RunContext::to_tool_context` makes one child of the run token. The agent loop calls it
once for each tool batch:

- the normal path: `agent.rs`, the `NextAction::ExecuteTools` arm, which passes the
  context to `run_tools_concurrent`;
- the resume path: `agent.rs`, the resume block, which passes the context to
  `resume_exec::run_resolved_calls`.

All calls of the batch share that one `ToolContext`, so they share one token. A tool that
calls `ctx.cancel().cancel()` fires the token of every other call in the batch.

`AgentAsTool` gives `ctx.cancel().clone()` to its sub-run as the sub-run's run token
(`agent_as_tool.rs`). So code that runs with the sub-run's `RunContext` can cancel the
sub-runs of the other `AgentAsTool` calls in the same batch. Examples are an agent-level
hook of the wrapped `LlmAgent`, the wrapped model (through its `cancel` argument), and a
custom `Agent` that cancels `ctx.cancel()` in `run`. Those sibling sub-runs then fail with
"sub-agent run was cancelled".

A tool *inside* the wrapped agent cannot do this. It gets `sub_ctx.to_tool_context()`,
which is a child of the sub-run token. A `PermissionPolicy` is also not a clean example:
the parent loop calls the same policy with the parent's run token, so a cancel there ends
the parent run.

The rustdoc of `to_tool_context` says that a tool-side `cancel()` cancels "only the
tool's subtree". The code does not do this. The Temporal runtime
(`paigasus-helikon-runtime-temporal`, `activities::invoke_tool_inner`) calls
`to_tool_context` once for each call. So the two runtimes do not agree today.

## Goals

1. G1. A tool that cancels its own `ToolContext` token cancels only its own token and the
   tokens made from it (for example the run token of its `AgentAsTool` sub-run).
2. G2. A sibling call in the same batch sees a token that is not cancelled, and its
   `AgentAsTool` sub-run completes.
3. G3. A cancel of the run token still reaches the token of every call. This includes a
   call that is in progress.
4. G4. The normal path and the resume path behave the same.
5. G5. The rustdoc and the book state the scope correctly.

## Non-goals

- No change to where a run cancel stops calls (SMA-872). The skip checks in
  `run_tools_concurrent` and `run_resolved_calls` read the run token, and they continue to
  do so.
- No change to the public API. `ToolContext::cancel()` and `execute_tool_call` keep their
  signatures.
- No change to the Temporal runtime. It already makes one context for each call.

## Anti-goals

- A tool cancel must not end the run. The SMA-872 test
  `tool_cancelling_its_own_token_does_not_end_the_run` must stay green.
- A run cancel must not fail to reach a call. A call token that does not see a run cancel
  is a failure, even if every sibling test passes.

## Approaches

1. **One child token for each call (picked).** Each call gets its own child of the run
   token. This matches the rustdoc, the Temporal path and the usual meaning of a
   `tokio-util` child token. The cost is one clone of the `ToolContext` fields for each
   call. The fields are `Arc` handles and small `Vec`s of rules.
2. **Keep the shared token and correct the docs.** This needs no code change. But one
   sub-agent can then stop its siblings, and the two runtimes continue to disagree.
   Rejected.

Sven picked approach 1 on 2026-12-15.

## The design

1. `run_tools_concurrent` (`agent.rs`) and `run_resolved_calls` (`resume_exec.rs`) no
   longer take a `tool_ctx` parameter. Inside each call's future, just before
   `invoke_and_finalize`, they call `interceptors.ctx.to_tool_context()` and pass that
   context to `invoke_and_finalize`. Each call token is then a direct child of the run
   token, as in the Temporal runtime.
2. Remove the two batch-level `ctx.to_tool_context()` calls in `agent.rs` (the resume
   block and the `ExecuteTools` arm). Update the unit test
   `tool_output_secret_is_redacted_before_model` in `agent.rs`, which also calls
   `run_tools_concurrent`.
3. There is no batch-level token and no new copy function. `to_tool_context` stays the
   only place that builds a `ToolContext` from a `RunContext`. The existing tests in
   `context.rs` (`to_tool_context_projects_*`) already cover its field copy, so no new
   permission copy site appears.
4. Rustdoc:
   - `RunContext::to_tool_context`: the loop calls it once for each tool call. Each call
     gets its own child of the run token. A tool's `cancel()` cancels only that call's
     token and the tokens made from it (for example an `AgentAsTool` sub-run). A run
     cancel reaches every call token. A runner that calls tools itself must also make one
     `ToolContext` for each call.
   - `ToolContext::cancel`: this is the token of this call. A run cancel reaches it.
     Cancelling it does not reach the run or the other calls.
   - `execute_tool_call` (`tool_exec.rs`): pass one `ToolContext` for each call, made by
     `to_tool_context`. The signature does not change.
5. Book: in `docs/book/src/concepts/agent-loop.md`, after the sentence "A tool that
   cancels its own `ToolContext` token does not end the run.", add one sentence: the
   cancel also does not reach the other calls of the batch or their sub-runs.

## Tests

Each test must fail on `main` (shared token) and pass after the fix. Prove this with a
mutation: make one `ToolContext` for the batch again and share it, and the test must
fail. For T3, the mutation is a call token that is not a child of the run token
(`CancellationToken::new()`), and the test must fail. Put a `tokio::time::timeout` around
every test that waits on a token.

- T1 (G1, G2, normal path), in
  `crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs`. Extend
  `tool_cancelling_its_own_token_does_not_end_the_run` or add a test next to it. Use
  `limit_one()`, which runs the calls strictly in order, so the self-cancelling call ends
  before the sibling starts. Do not use a `Barrier` or `Notify`: under `limit_one()` they
  deadlock or hang. The sibling tool records `ctx.cancel().is_cancelled()`. Assert that it
  saw `false`.
- T2 (G2, `AgentAsTool`), in `crates/paigasus-helikon-core/tests/` (where `MockAgent` and
  the `AgentAsTool` helpers are). Two `AgentAsTool` calls in one batch, with
  `limit_one()`. The first wrapped agent cancels its own run token. Allowed triggers: an
  agent-level hook on the wrapped `LlmAgent`, a wrapped model that cancels the `cancel`
  argument that it receives, or a custom `Agent` that cancels `ctx.cancel()` in `run`. Do
  not use a tool inside the wrapped agent or a `PermissionPolicy`: neither can fail on
  `main`. Positive control: the result of call 1 contains "sub-agent run was cancelled".
  The test that discriminates: call 2 returns its real output.
- T3 (G3, G4). A tool waits on `ctx.cancel().cancelled().await` and then sets an
  `AtomicBool`. The test cancels the run token and asserts the flag. The run ending as
  `Cancelled` is not sufficient: the runner's own cancel arm ends the run even when the
  call token does not see the cancel. The tests read a clone of the call token after the
  run instead of the flag, because a run cancel drops the call future and the flag version
  was flaky (16 of 60 runs). Run T3 on the normal path and on the resume path.
- T4 (G4, resume path). The same as T1 for a deferral that is approved and resumed. Use
  the resume helpers of `crates/paigasus-helikon-runtime-tokio/tests/deferred.rs` or
  `crates/paigasus-helikon-core/tests/deferred_resume.rs`. The policy must defer both
  calls. `DeferPay` in `cancel_boundaries.rs` defers only `pay`.

## Release

- Commit type: `fix(core): SMA-874 …`. The documented contract does not change, so this
  is not a breaking change. release-plz makes a patch bump of `paigasus-helikon-core`.
- PRs squash-merge, so a commit body does not reach the changelog. The upgrade note goes in
  `crates/paigasus-helikon-core/CHANGELOG.md` under `[Unreleased]`. The cancel scope becomes
  narrower for these sources: tools; hooks, models and custom agents inside an
  `AgentAsTool` sub-run; and the parent's `OnSubagentStop` hooks, which get a context that
  carries the call token. The visible effects: a sibling MCP call no longer stops, a
  sibling bash process is no longer killed, and a sibling `AgentAsTool` call no longer
  fails. The PR title `fix(core): SMA-874 give each tool call its own cancel token` gives
  the `Fixed` line and a patch bump.
- No crate README change: the public surface does not change.

## Left to the builder

- Which of the three allowed T2 triggers to use.
- Whether T1 extends the SMA-872 test or is a new test next to it.

## Challenge changelog (2026-12-15)

Folded in:

- MAJOR, simpler mechanism: call `to_tool_context()` once for each call instead of a new
  `for_call` copy function. The batch token had no job. This also removes the BLOCKER
  (an untested fifth copy site of the permission fields).
- MAJOR, T2 trigger: a tool inside the wrapped agent cannot fail on `main`. The spec now
  lists the triggers that can, and the problem statement is corrected.
- MAJOR, T3: the run ending as `Cancelled` does not prove the call token fired. T3 now
  asserts a flag that the tool sets.
- MINOR: T1 ordering uses `limit_one()` and no sync primitive; test file locations are
  named; the rustdoc of `ToolContext::cancel` and `execute_tool_call` is in scope; the
  release note lists the changed effects.

Not acted on:

- QUESTION "is the batch token planned for a future feature?": nothing in the code or the
  Linear issue says so. If such a feature comes, it can add a batch token then.
