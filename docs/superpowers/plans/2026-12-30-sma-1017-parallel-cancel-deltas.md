# SMA-1017 ParallelAgent cancel deltas: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** After a cancel or a timeout, `ParallelAgent` yields no delta events, so a large queue no longer loses finished tool rounds.

**Architecture:** The function `may_yield` of `GraphAgent` moves to `workflow.rs`. `ParallelAgent` checks it at its two yield points and counts quiet events as `GraphAgent` does. No bound, queue or runner code changes.

**Tech Stack:** Rust, `async-stream`, `futures-util`, `tokio` test utilities.

**Spec:** `docs/superpowers/specs/2026-12-30-sma-1017-parallel-cancel-deltas-design.md`

## Global Constraints

- No public API change. `may_yield` is `pub(crate)`.
- Do not change `BranchFloor`, `drain_ready`, `MergeBook` or `TokioRunner`.
- Do not change an assertion of an existing test.
- Write all text (docs, comments, commit messages) in ASD-STE100 Simplified Technical English.
- Commit format: `<type>(<scope>): SMA-1017 <message>`. No version bump.
- Git: stay on `feature/sma-1017-parallelagent-flushes-queued-token-deltas` in the worktree. No checkout, reset, stash, rebase or push. Stage explicit paths only.
- Run cargo commands in the foreground and wait for the result.

## Review Focus

Each line has its test in Task 2.

1. A cancel with a small queue (50 deltas): no delta comes out, the finished round does.
2. A cancel when the floor holder itself has ready deltas: no delta, but its results and terminal event are taken.
3. A cancel while a released queue comes out and all branches are done: the run still ends with the aggregate and `RunCompleted`.
4. A nested `ParallelAgent` under a caller cancel and a timeout: no round is lost in the outer drain.
5. No cancel: all deltas still come out, after the round of the floor holder.

---

### Task 1: Move the shared test helpers

A pure move. No behaviour or assertion changes.

**Files:**

- Modify: `crates/paigasus-helikon-core/tests/graph.rs`, `crates/paigasus-helikon-core/tests/common/mod.rs`
- Modify: `crates/paigasus-helikon-runtime-tokio/tests/graph_cancel.rs`, `crates/paigasus-helikon-runtime-tokio/tests/common/mod.rs`

**Interfaces (produces):**

- Core `common`: `pub enum Step` (all variants), `pub struct Script` with `pub fn new`, `pub fn gate`, `pub fn after`, `pub fn token_delta() -> AgentEvent`, `pub fn is_delta(ev: &AgentEvent) -> bool` (true for the three delta types), `pub fn label_at(events: &[AgentEvent], label: &str) -> usize`, `pub fn closing_a(open, gate) -> Script`, `pub fn hanging(name, open) -> Script`, `pub fn assert_no_delta_and_the_round_of_b(events: &[AgentEvent])`. Signatures are the ones in `graph.rs` today.
- Runner `common`: `pub struct ReturnAtOnce` with `pub fn new() -> Arc<Self>`, and `pub fn gated_round_agent(gate: &Arc<Notify>, leading: usize) -> LlmAgent<(), GatedModel>`. `leading` is the number of `ModelEvent::ReasoningDelta { text: "r" }` events before the `b-head` token delta (check the exact variant shape in `crates/paigasus-helikon-core/src/model.rs`). `graph_cancel.rs` passes `0`.
- Runner `common`: `pub fn gated_hanging_agent(name, head, ids, gate: &Arc<Notify>, started: &Arc<Notify>) -> LlmAgent<(), GatedModel>`: as `hanging_agent`, but its model waits for `gate` first.

- [ ] **Step 1:** Move the core helpers from `graph.rs` to `common/mod.rs`, make them `pub`, add `is_delta`, and import them in `graph.rs`.
- [ ] **Step 2:** Move the runner helpers in the same way. Add `gated_hanging_agent`. `hanging_agent` and `gated_hanging_agent` share the code that makes the script.
- [ ] **Step 3:** Run `cargo test -p paigasus-helikon-core --test graph --test workflow_parallel` and `cargo test -p paigasus-helikon-runtime-tokio --test graph_cancel --test parallel_cancel`. Expected: all pass, with the same number of tests as before.
- [ ] **Step 4:** Run `cargo fmt --all` and `cargo clippy -p paigasus-helikon-core -p paigasus-helikon-runtime-tokio --all-features --all-targets -- -D warnings`. Expected: no warning.
- [ ] **Step 5:** Commit: `test(core): SMA-1017 share the graph test helpers with the parallel tests`.

### Task 2: Yield no deltas after a cancel

**Files:**

- Modify: `crates/paigasus-helikon-core/src/workflow.rs`, `crates/paigasus-helikon-core/src/graph.rs`
- Test: `crates/paigasus-helikon-core/tests/workflow_parallel.rs`, `crates/paigasus-helikon-runtime-tokio/tests/parallel_cancel.rs`

**Interfaces:**

- Consumes: the helpers of Task 1.
- Produces: `pub(crate) fn may_yield(cancel: &CancellationToken, ev: &AgentEvent) -> bool` in `workflow.rs`.

- [ ] **Step 1: Write the core tests** in `workflow_parallel.rs`, each the mirror of the named `graph.rs` test, with `ParallelAgent::new("par", "").branch(...)`:

| Test | Mirror or scenario | Assertions |
| --- | --- | --- |
| `flush_drops_the_deltas_and_keeps_the_round` | `graph_flush_drops_the_deltas_and_keeps_the_round`. Run it for 50 and for 5000 token deltas. | no event with `is_delta`; labels are `A_FLUSHED` then `msg:b:b head`, `call:b_1`, `res:b_1`; no terminal event |
| `cancel_during_a_large_yield_drops_the_other_deltas` | `graph_cancel_during_a_large_yield_drops_the_other_deltas` | `assert_no_delta_and_the_round_of_b`; the last event is `RunCompleted` |
| `cancel_in_the_poll_of_the_last_result_drops_the_deltas` | `graph_cancel_in_the_poll_of_the_last_result_drops_the_deltas` | `assert_no_delta_and_the_round_of_b`; no terminal event |
| `skipped_deltas_do_not_hide_a_cancel` | `graph_skipped_deltas_do_not_hide_a_cancel` | at most `100 + QUIET_BOUND + DRAIN_BOUND + 16` events taken; 98 token deltas come out; no terminal event |
| `queued_deltas_come_out_without_a_cancel` | `graph_queued_deltas_come_out_without_a_cancel` | 200 token deltas, the first after `res:a_2` |
| `flush_drops_the_deltas_of_the_floor_holder` | One branch `a`: `Emit(open_round("a"))`, `Cancel`, `Pause`, `Emit` of 3 token deltas, `result_ev("a_1")`, `result_ev("a_2")` and `RunCompleted` | no event with `is_delta`; labels hold `res:a_1` and `res:a_2` and no `cancelled:` label; the last event is `RunCompleted` |

- [ ] **Step 2: Write the runner tests** in `parallel_cancel.rs` with `#[tokio::test(start_paused = true)]`. B is `gated_round_agent(&gate, 5000)`.

The flat log, for `timeout_keeps_a_round_behind_many_deltas` and `timeout_keeps_a_round_behind_many_deltas_streamed`:

```rust
const LARGE_QUEUE: [&str; 9] = [
    "msg:a:a-head", "call:a_1", "call:a_2", "res:a_1:cancel", "res:a_2:cancel",
    "msg:b:b-head", "call:b_1", "res:b_1", "msg:b:b-text",
];
```

Assert the timeout result, `fx.seen("b")`, then `assert_eq!(fx.labels().await, LARGE_QUEUE)`.

The nested tests, `nested_cancel_keeps_a_round_behind_many_deltas` and `nested_timeout_keeps_a_round_behind_many_deltas`: the outer agent has branch `s`, `hanging_agent("s", "s-head", ["s_1", "s_2"], &g1)`, and branch `inner`. The inner agent has `a`, `gated_hanging_agent("a", "a-head", ["a_1", "a_2"], &g1, &g2)`, and `b`, gated on `g2`. Assert `fx.seen("b")`, then that the log is exactly the closed round of `s` (5 labels) followed by the 9 labels of `LARGE_QUEUE`.

- [ ] **Step 3: See the tests fail.** Run `cargo test -p paigasus-helikon-core --test workflow_parallel` and `cargo test -p paigasus-helikon-runtime-tokio --test parallel_cancel`. Expected: every new test fails on its label or delta assertion, except `queued_deltas_come_out_without_a_cancel`, which passes. A nested test that passes here means that `s` did not hold the outer floor: correct the test, do not continue. Report the failure output of each test.
- [ ] **Step 4: Move `may_yield`** to `workflow.rs`, next to `drain_ready`, as `pub(crate)`. The body does not change. The doc comment names "an agent" and not only "the graph". Import it in `graph.rs`.
- [ ] **Step 5: Use it in `ParallelAgent`.** In the merge loop, replace the `if out.is_empty()` block with the form of `graph.rs`: `quiet += 1`, then for each event of `out`, if `may_yield(ctx.cancel(), &e)`, set `quiet = 0` and yield. In the cancel flush, yield only if `may_yield(ctx.cancel(), &e)`.
- [ ] **Step 6: Correct the comment at the flush.** It says that a runner gets all of the events. Write that a runner takes a bounded number, and that `may_yield` skips the deltas so that they do not take the place of finished rounds.
- [ ] **Step 7:** Run `cargo test -p paigasus-helikon-core --all-features` and `cargo test -p paigasus-helikon-runtime-tokio --all-features`. Expected: all pass.
- [ ] **Step 8:** Run `cargo fmt --all` and the clippy command of Task 1. Expected: no warning.
- [ ] **Step 9:** Commit: `fix(core): SMA-1017 yield no deltas after a cancel of a parallel agent`.

### Task 3: Documentation

**Files:**

- Modify: the `ParallelAgent` rustdoc in `crates/paigasus-helikon-core/src/workflow.rs`
- Modify: `docs/book/src/concepts/multi-agent-patterns.md`, section "ParallelAgent"
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md`, `[Unreleased]`

- [ ] **Step 1: Rustdoc.** "Event order": the waiting events come out when the floor is free; after a cancel, the deltas do not. "Cancel": add a paragraph with the facts and the wording of the `GraphAgent` rustdoc (no `TokenDelta`, `ReasoningDelta` or `ToolCallDelta` after a cancel, also not for the branch that holds the floor; a finished message holds the same text; the text of an unfinished response is lost; `TokioRunner` takes at most 4096 events of the flush and loses the rest). Add that a run that ends with `RunCompleted` after a cancel can also miss deltas.
- [ ] **Step 2: Book.** Put the same facts in the paragraphs about the event order and the cancel.
- [ ] **Step 3: Changelog.** Under `[Unreleased]`, use the headings `### Fixed` and `### Upgrade notes`, as in 0.9.14.
  - Fixed: a cancel or a timeout of a `ParallelAgent` with many queued deltas no longer loses finished tool rounds, and no longer stores "tool call did not complete" for a call that did complete.
  - Upgrade notes: after each cancel or timeout, also with a small queue, `ParallelAgent` yields none of the three delta events; a consumer must take the text from `MessageOutput` and the arguments from `ToolCallItem`; the text of an unfinished response is lost for a live consumer; in `paigasus-helikon-runtime-agentcore`, the artifact of a cancelled or timed-out A2A task can miss the text of waiting branches, and an AG-UI client can get a partial, repeated or missing message, or partial tool arguments; the stored session is correct.
- [ ] **Step 4:** Run `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps`, `mdbook build docs/book`, `bash scripts/check-book-sync.sh`, and `npx markdownlint-cli2` from the worktree root. Expected: no error. If `mdbook` or the linkcheck is not installed, report that.
- [ ] **Step 5:** Commit: `docs(core): SMA-1017 describe the cancel of a parallel agent without deltas`.
