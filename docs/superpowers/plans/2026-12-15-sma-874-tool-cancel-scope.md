# SMA-874 One Cancel Token for Each Tool Call Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Each tool call gets its own child of the run token, so a tool's `cancel()` does not reach its sibling calls or their `AgentAsTool` sub-runs.

**Architecture:** `run_tools_concurrent` (normal path) and `run_resolved_calls` (resume path) stop taking a shared `&ToolContext`. Inside each call's future they call `interceptors.ctx.to_tool_context()` and pass that context to `invoke_and_finalize`. No new copy function. Rustdoc and the book state the new scope.

**Tech Stack:** Rust 2024 (MSRV 1.94), tokio, `tokio_util::sync::CancellationToken`, cargo test.

**Spec:** `docs/superpowers/specs/2026-12-15-sma-874-tool-cancel-scope-design.md`

## Global Constraints

- Worktree root: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-874-tool-cancel-scope`. All paths below are relative to it.
- Commit subject form: `<type>(core): SMA-874 <lowercase verb> …`. Use `test(core)` for test-only commits and `fix(core)` for the fix. Do not use `feat`.
- No public signature changes. `ToolContext::cancel()` and `execute_tool_call` keep their signatures.
- Do not add a new function that copies `ToolContext` fields. `to_tool_context` stays the only projection.
- The SMA-872 skip checks keep reading the run token (`interceptors.ctx.cancel()`), not the call token.
- Every test that awaits a token or a run is wrapped in `tokio::time::timeout(Duration::from_secs(10), …)`.
- Do not run `git commit --amend`, `git reset` or `--no-verify`. Do not install host software.
- Gates before the last commit: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test -p paigasus-helikon-core -p paigasus-helikon-runtime-tokio -p paigasus-helikon-runtime-temporal --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --no-deps`, `npx markdownlint-cli2 docs/book/src/concepts/agent-loop.md docs/superpowers/**/*.md`.

## Review Focus

1. A run cancel while a tool awaits `ctx.cancel().cancelled()`: the call token must fire (T3, Tasks 1 and 2). A run that ends `Cancelled` does not prove it.
2. A tool that cancels its token and then calls a sibling-visible service (MCP, bash): the sibling's token stays clear (T1, Task 1).
3. The resume path after an approval: same scope as the normal path (T4, Task 2).
4. An `AgentAsTool` sub-run cancelled by its own agent hook: the parent run continues and the sibling sub-run returns real output (T2, Task 1).
5. A tool that spawns a task holding a clone of its token and outlives the call: a later run cancel still reaches it. This holds because each call token is a direct child of the run token. No extra test; the reviewer checks that no intermediate token is dropped.

---

### Task 1: Normal path — one `ToolContext` for each call

**Files:**
- Modify: `crates/paigasus-helikon-core/src/agent.rs` (`run_tools_concurrent` near line 764; the `NextAction::ExecuteTools` arm near line 1657; unit test `tool_output_secret_is_redacted_before_model` near line 2254)
- Modify: `crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs` (T1, T3-normal)
- Create: `crates/paigasus-helikon-core/tests/tool_cancel_scope.rs` (T2)

**Interfaces:**
- Produces: `async fn run_tools_concurrent<Ctx>(tools: &[Arc<dyn Tool<Ctx>>], calls: &[ToolCallRequest], interceptors: &Interceptors<'_, Ctx>, limit: Option<NonZeroUsize>, parent: &tracing::Span) -> (Vec<ConcurrentOutcome>, Vec<AgentEvent>)` — the `tool_ctx` parameter is removed.

- [ ] **Step 1: Write T1 in `cancel_boundaries.rs`**

Add `sibling_does_not_see_a_tool_cancel`. Reuse `SelfCancelTool`, `RequestLog`, `text_agent`, `limit_one()` and `common::noop_run_context()` as in `tool_cancelling_its_own_token_does_not_end_the_run`. Add a tool `TokenProbe` (name `"probe"`) that stores `ctx.cancel().is_cancelled()` in an `Arc<Mutex<Option<bool>>>` and returns `{"ok": true}`. Model script: calls `c0 self_cancel`, `c1 probe`, then a `"done"` turn. No `Barrier` or `Notify`: `limit_one()` already runs `c0` to its end before `c1` starts.

```rust
let r = timeout(TEN_S, TokioRunner.run(&agent, common::noop_run_context(),
    AgentInput::from_user_text("go"), limit_one())).await.unwrap().expect("run completes");
assert_eq!(r.stop_reason, StopReason::Completed);
assert_eq!(*probe.seen.lock().unwrap(), Some(false), "the sibling saw the tool's cancel");
```

- [ ] **Step 2: Write T3-normal in `cancel_boundaries.rs`**

Add `run_cancel_reaches_a_running_call_token`. A tool `WaitForCancel` (name `"wait"`) stores a clone of `ctx.cancel()` in an `Arc<Mutex<Option<CancellationToken>>>`, then awaits `ctx.cancel().cancelled()` and returns `{"ok": true}`. Do not set a flag after the await: a run cancel can drop the call future first, and that version was flaky (16 of 60 runs). Build the context with `common::run_context_with_cancel(token.clone())`. Spawn a task that waits until the tool has started (the tool sets an `AtomicBool` `started` after it stores the token, poll it with `tokio::task::yield_now` in a loop) and then calls `token.cancel()`.

```rust
let r = timeout(TEN_S, TokioRunner.run(&agent, ctx, AgentInput::from_user_text("go"), limit_one())).await
    .expect("the run did not hang");
canceller.abort();
assert!(matches!(r, Err(RunError::Cancelled)), "{r:?}");
assert!(call_token.lock().unwrap().as_ref().expect("the tool ran").is_cancelled(),
    "the call token did not see the run cancel");
```

- [ ] **Step 3: Write T2 in `crates/paigasus-helikon-core/tests/tool_cancel_scope.rs`**

SPDX header as the other test files use. Test `agent_as_tool_cancel_does_not_reach_sibling_sub_run`. Two wrapped `LlmAgent`s, each made with `AgentAsTool::new(inner).with_name(…)` as in `subagent_propagation.rs`:
- `canceller`: its agent-level hook (the `LlmAgent` builder's hook method, `agent.rs` near line 337) calls `ctx.cancel().cancel()` on its first event. Its model would answer `"never"`.
- `worker`: its `MockModel` answers `"worker-output"`.

Parent `MockModel` script: one turn with calls `p1 → canceller` and `p2 → worker` (args `{"input":"go"}`), then a `"done"` turn. Run config: `RunConfig::new().with_parallel_tool_call_limit(NonZeroUsize::new(1).unwrap())`, set as `tests/loop_parallel_limit.rs` sets it. Collect the run. Read the tool results from the second parent model request (use `RequestLog` or the helper `tool_result_texts` pattern from `subagent_propagation.rs`).

```rust
assert!(texts_for("p1").contains("sub-agent run was cancelled"));   // positive control
assert_eq!(texts_for("p2"), "worker-output");                     // the discriminating check
```

- [ ] **Step 4: Run the three tests and verify that T1 and T2 fail**

Run: `cargo test -p paigasus-helikon-runtime-tokio --test cancel_boundaries sibling_does_not_see_a_tool_cancel`, `cargo test -p paigasus-helikon-runtime-tokio --test cancel_boundaries run_cancel_reaches_a_running_call_token` and `cargo test -p paigasus-helikon-core --test tool_cancel_scope`
Expected: `sibling_does_not_see_a_tool_cancel` FAILS (`Some(true)`). `agent_as_tool_cancel_does_not_reach_sibling_sub_run` FAILS (p2 is "sub-agent run was cancelled"). `run_cancel_reaches_a_running_call_token` PASSES (the shared token is also a child of the run token; this test guards the fix, see Step 7).
If T2 passes here, its trigger does not reach the sub-run token. Stop and fix the test.

- [ ] **Step 5: Commit the tests**

```bash
git add crates/paigasus-helikon-runtime-tokio/tests/cancel_boundaries.rs crates/paigasus-helikon-core/tests/tool_cancel_scope.rs
git commit -m "test(core): SMA-874 add tool cancel scope tests for the normal path"
```

- [ ] **Step 6: Implement the fix in `agent.rs`**

Remove the `tool_ctx` parameter of `run_tools_concurrent`. In each call's future, just before `invoke_and_finalize`, write `let tool_ctx = interceptors.ctx.to_tool_context();` and pass `&tool_ctx`. In the `ExecuteTools` arm, remove `let tool_ctx = ctx.to_tool_context();` and the argument. In `tool_output_secret_is_redacted_before_model`, remove the `tool_ctx` binding and argument.

- [ ] **Step 7: Verify, then mutation-check T3**

Run the Step 4 commands. Expected: all three PASS.
Mutation: in the line from Step 6, replace the context by one built with `ToolContext::new(…, CancellationToken::new(), …)` (a token that is not a child of the run token). Run `run_cancel_reaches_a_running_call_token`. Expected: FAIL (assertion or timeout). Remove the mutation and run it again: PASS. Check `git diff` shows no mutation left.

- [ ] **Step 8: Run the crate tests and commit**

Run: `cargo test -p paigasus-helikon-core -p paigasus-helikon-runtime-tokio --all-features`
Expected: all PASS, including `tool_cancelling_its_own_token_does_not_end_the_run`.

```bash
git add crates/paigasus-helikon-core/src/agent.rs
git commit -F - <<'EOF2'
fix(core): SMA-874 give each tool call its own cancel token

A tool's cancel() now cancels only the token of its own call. This
applies to tools, to hooks, models and custom agents inside an
AgentAsTool sub-run, and to the parent's OnSubagentStop hooks. A
sibling MCP call no longer stops, a sibling bash process is no longer
killed, and a sibling AgentAsTool call no longer fails. A run cancel
still reaches every call.
EOF2
```

This body is the release note: release-plz writes the changelog from the `fix` commit.

### Task 2: Resume path — one `ToolContext` for each call

**Files:**
- Modify: `crates/paigasus-helikon-core/src/resume_exec.rs` (`run_resolved_calls` near line 50)
- Modify: `crates/paigasus-helikon-core/src/agent.rs` (the resume block near line 1223)
- Modify: `crates/paigasus-helikon-runtime-tokio/tests/deferred.rs` (T4, T3-resume)

**Interfaces:**
- Consumes: the Task 1 pattern (`interceptors.ctx.to_tool_context()` per call).
- Produces: `pub(crate) async fn run_resolved_calls<Ctx>(tools: &[Arc<dyn Tool<Ctx>>], calls: &[PlannedCall], interceptors: &Interceptors<'_, Ctx>, limit: Option<NonZeroUsize>, parent: &tracing::Span) -> (Vec<ToolCallOutcome>, Vec<AgentEvent>)` — `tool_ctx` removed.

- [ ] **Step 1: Write T4 and T3-resume in `deferred.rs`**

Use the file's existing defer-then-resume helpers. Add a policy `DeferAll` that returns `Defer` for every tool (`DeferPay` in `cancel_boundaries.rs` defers only `pay`). Copy `SelfCancelTool`, `TokenProbe` and `WaitForCancel` from Task 1 into this file (test files do not share helpers outside `common/`; moving them to `tests/common/mod.rs` is also acceptable).
- `resumed_sibling_does_not_see_a_tool_cancel`: first run defers `c0 self_cancel` and `c1 probe`. Approve both and resume with `limit_one()`. Assert `probe.seen == Some(false)` and the resumed run completes.
- `run_cancel_reaches_a_resumed_call_token`: defer `c0 wait`, approve, resume with a context from `run_context_with_cancel(token)`, cancel after `started` as in Task 1 Step 2. Assert the run ends `Cancelled` and the stored call token is cancelled.

- [ ] **Step 2: Run and verify that T4 fails**

Run: `cargo test -p paigasus-helikon-runtime-tokio --test deferred resumed_sibling_does_not_see_a_tool_cancel` and `cargo test -p paigasus-helikon-runtime-tokio --test deferred run_cancel_reaches_a_resumed_call_token`
Expected: `resumed_sibling_does_not_see_a_tool_cancel` FAILS (`Some(true)`). The T3-resume test PASSES.

- [ ] **Step 3: Commit the tests**

```bash
git add crates/paigasus-helikon-runtime-tokio/tests/deferred.rs
git commit -m "test(core): SMA-874 add tool cancel scope tests for the resume path"
```

- [ ] **Step 4: Implement the fix**

Same change as Task 1 Step 6 in `run_resolved_calls` (the `ctx` binding there is `interceptors.ctx`). Remove `let tool_ctx = ctx.to_tool_context();` in the resume block of `agent.rs` and its argument.

- [ ] **Step 5: Verify and mutation-check**

Run the Step 2 command. Expected: both PASS. Apply the Task 1 Step 7 mutation in `run_resolved_calls`: `run_cancel_reaches_a_resumed_call_token` must FAIL. Remove it, re-run: PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-core/src/resume_exec.rs crates/paigasus-helikon-core/src/agent.rs
git commit -m "fix(core): SMA-874 give each resumed tool call its own cancel token"
```

### Task 3: Rustdoc, book and full gates

**Files:**
- Modify: `crates/paigasus-helikon-core/src/context.rs` (rustdoc of `to_tool_context`, near line 838)
- Modify: `crates/paigasus-helikon-core/src/tool.rs` (rustdoc of `ToolContext::cancel`, near line 205)
- Modify: `crates/paigasus-helikon-core/src/tool_exec.rs` (rustdoc of `execute_tool_call`, near line 44)
- Modify: `docs/book/src/concepts/agent-loop.md` (near line 185)

- [ ] **Step 1: Write the rustdoc**

Content per spec "The design", item 4. In Simplified Technical English. `to_tool_context`: the loop calls it once for each tool call; each call gets its own child of the run token; a tool's `cancel()` cancels only that call's token and the tokens made from it (for example an `AgentAsTool` sub-run); a run cancel reaches every call token; a runner that calls tools itself makes one `ToolContext` for each call. `ToolContext::cancel`: the token of this call; a run cancel reaches it; cancelling it does not reach the run or the other calls. `execute_tool_call`: pass one `ToolContext` for each call, made by `RunContext::to_tool_context`.

- [ ] **Step 2: Book sentence**

After "A tool that cancels its own `ToolContext` token does not end the run." add: "The cancel also does not reach the other calls of the batch or their sub-runs."

- [ ] **Step 3: Run every gate in Global Constraints**

Expected: all exit 0. `cargo doc` shows no warning. Also run `mdbook build docs/book` if `mdbook` is on `PATH`; if not, record that it was skipped.

- [ ] **Step 4: Commit the docs, the spec and the plan**

```bash
git add crates/paigasus-helikon-core/src/context.rs crates/paigasus-helikon-core/src/tool.rs \
  crates/paigasus-helikon-core/src/tool_exec.rs docs/book/src/concepts/agent-loop.md docs/superpowers
git commit -m "docs(core): SMA-874 state the cancel scope of a tool call"
```
