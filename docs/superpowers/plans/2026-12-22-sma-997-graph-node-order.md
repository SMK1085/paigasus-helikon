# SMA-997 GraphAgent Node Order Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `GraphAgent` keeps each node's model response and tool round together in its event stream, also on a cancel or a timeout.

**Architecture:** `graph.rs` keeps its own scheduler loop. It does its bookkeeping on arrival and gives each event, its own `AgentUpdated` included, to the existing `BranchFloor`. It races the cancel token at each wait and flushes the floor on a cancel. The parts that `ParallelAgent` already has (loop bounds, drain, stop-hook calls) become shared `pub(crate)` functions.

**Tech Stack:** Rust (MSRV 1.94), `async-stream`, `futures-util`, `tokio-util` token, `tracing`.

**Spec:** `docs/superpowers/specs/2026-12-22-sma-997-graph-node-order-design.md` (base: `docs/superpowers/specs/2026-12-21-sma-979-parallel-branch-order-design.md`)

## Global Constraints

- No public API change. No new `AgentEvent` variant. No new dependency. No version bump by hand.
- No change to the rules of `BranchFloor`, to `SessionRecorder::drain`, to a runner, or to a translator.
- No behaviour change in `ParallelAgent`. Its flush keeps its deltas (a separate ticket covers that).
- Each `tracing` macro has a `target:`. Use `paigasus::core::workflow`.
- Rustdoc of a pub item has no intra-doc link to a private or `pub(crate)` item. The docs gate is `-D warnings`.
- Comments, docs and test messages use ASD-STE100 Simplified Technical English.
- Commits: Conventional Commits with `SMA-997`, scope `core` or `runtime-tokio` (`plan` or `specs` for artifacts), subject in lowercase. End with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Use explicit paths with `git add`. Do not push, switch branches or move HEAD.
- Run `cargo fmt --all` and clippy for the touched crate before each commit.
- Run cargo in the foreground and wait for its end.
- Existing assertions in `tests/graph.rs`, `tests/workflow_parallel.rs` and `tests/parallel_cancel.rs` do not change.

## Review Focus

1. Two nodes that use the same call ids (`call_0`): each round stays together and each open call gets its own synthetic result. (Task 2, `graph_nodes_with_equal_call_ids_keep_their_rounds`)
2. A node that fails with an open call while another node holds the floor: its call is closed, its descendants are skipped, the aggregate `RunFailed` is last. (Task 2, `graph_failed_node_with_open_call_is_closed_in_the_queue`)
3. A node whose `run(..)` gives `Err` while another node holds the floor: the graph does not hang, and the error is in the aggregate. (Task 2, `graph_start_error_while_the_floor_is_held`)
4. A token that fired before the run: no node starts, no terminal event, no hang. (Task 3, `graph_prefired_token_starts_no_node`)
5. A live consumer with no cancel: all queued deltas come out. The delta filter applies only to the cancel flush. (Task 2, `graph_queued_deltas_come_out_without_a_cancel`)

---

### Task 1: Shared merge parts and shared test helpers

A refactor with no behaviour change.

**Files:**
- Modify: `crates/paigasus-helikon-core/src/workflow.rs` (constants and `YieldOnce` at about 392-432; the `ParallelAgent` loop at about 600-735)
- Modify: `crates/paigasus-helikon-core/src/branch_floor.rs` (module doc, struct doc, two trace messages)
- Modify: `crates/paigasus-helikon-core/tests/common/mod.rs`, `crates/paigasus-helikon-core/tests/workflow_parallel.rs`

**Interfaces — produces, in `workflow.rs`:**

```rust
pub(crate) const MAX_QUIET_EVENTS: usize = 64;
pub(crate) const MAX_DRAIN_EVENTS: usize = 4096;
pub(crate) struct YieldOnce(bool); // Default, Future<Output = ()>

/// Fire `OnSubagentStop` for `agent`. Each hook call races `cancel`, and the
/// hook is polled first. Gives `Some(h + 1)` if the token won at hook `h`:
/// the index of the first hook that did not start.
pub(crate) async fn fire_stop_hooks<Ctx, C>(
    ctx: &RunContext<Ctx>, agent: &str, cancel: std::pin::Pin<&mut C>,
) -> Option<usize>
where Ctx: Send + Sync + 'static, C: std::future::Future<Output = ()>;

/// Fire `OnSubagentStop` for `agent` from hook index `from`, with no race.
pub(crate) async fn fire_stop_hooks_from<Ctx>(ctx: &RunContext<Ctx>, agent: &str, from: usize)
where Ctx: Send + Sync + 'static;

/// Give the events that `merged` has ready at once to `floor`, at most
/// `MAX_DRAIN_EVENTS`. `on_item` does the bookkeeping before the floor takes
/// the item; `None` is the end marker. `true` if `merged` ended.
pub(crate) fn drain_ready<S>(
    span: &tracing::Span, merged: &mut S, floor: &mut BranchFloor,
    out: &mut Vec<(usize, AgentEvent)>, on_item: impl FnMut(usize, Option<&AgentEvent>),
) -> bool
where S: futures_core::Stream<Item = (usize, Option<AgentEvent>)> + Unpin;
```

**Interfaces — produces, in `tests/common/mod.rs`** (moved from `workflow_parallel.rs`, all `pub`): `CANCELLED_TOOL_CALL_TEXT`, `Kind`, `call_owner`, `owner_seq_events`, `owner_seq_items`, `owner_kind`, `assert_rounds_contiguous`, `label`, `labels`, `assert_per_branch_order`, `call_ev`, `result_ev`, `long_round`, `short_round`, `four_messages`, `open_round`, `HangAfter`, `PendingStopHook`, `StopCounter`, `SelfWakeTimes`, `CancelThenPauseOnce`, `ReadyStream`, `AlwaysReady`, `READY_ITEMS`, `QUIET_BOUND`, `DRAIN_BOUND`. Change `run_all` and `collect_within_5s` to take `&dyn Agent<()>`. Change `projected_items` to `projected_items(root: &str, events: &[AgentEvent])`. Add:

```rust
/// Like `owner_seq_events`, and an `AgentUpdated` is an item of its agent
/// with `Kind::Updated`.
pub fn owner_seq_with_updates(events: &[AgentEvent]) -> Vec<(String, Kind)>;
```

`assert_rounds_contiguous` treats `Kind::Updated` as an item that never opens, extends or closes a round of its own agent. Inside a round of a different owner it fails the check.

- [ ] **Step 1: Move the test helpers and add `owner_seq_with_updates`.** Add these tests to `workflow_parallel.rs`:

```rust
#[test]
#[should_panic(expected = "holds an item of another owner")]
fn round_check_sees_an_update_inside_a_round() {
    let ev = AgentEvent::AgentUpdated { agent: "s".to_owned() };
    let seq = common::owner_seq_with_updates(&[common::call_ev("a_1"), ev, common::result_ev("a_1")]);
    common::assert_rounds_contiguous(&seq);
}

#[test]
fn round_check_accepts_an_update_before_a_round() {
    let ev = AgentEvent::AgentUpdated { agent: "a".to_owned() };
    let seq = common::owner_seq_with_updates(&[ev, common::call_ev("a_1"), common::result_ev("a_1")]);
    common::assert_rounds_contiguous(&seq);
}
```

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-core --all-features --test workflow_parallel`. Expected: PASS, with 2 more tests than before.
- [ ] **Step 3: Extract the shared parts in `workflow.rs`** and call them from the `ParallelAgent` loop. Keep the span guard, the hook index rule and the bound as they are. Change the trace text "parallel cancel drain stopped at its bound" to "cancel drain stopped at its bound".
- [ ] **Step 4: Change the words in `branch_floor.rs`.** The docs name `ParallelAgent` branches and `GraphAgent` nodes. The traces become "floor flushed on cancel" and "floor moved to another branch". Update the doc comments of the two constants in the same way.
- [ ] **Step 5: Run** `cargo test -p paigasus-helikon-core --all-features` and `cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings`. Expected: PASS.
- [ ] **Step 6: Commit** `refactor(core): SMA-997 share the merge parts of the parallel agent`.

### Task 2: The floor in the graph

**Files:**
- Modify: `crates/paigasus-helikon-core/src/graph.rs` (the `run` body)
- Test: `crates/paigasus-helikon-core/tests/graph.rs`

**Interfaces:** consumes `BranchFloor::{new, offer, end, is_idle}`, `MAX_QUIET_EVENTS`, `YieldOnce` and the Task 1 test helpers.

- [ ] **Step 1: Write the failing tests.** `Gate` below is a test agent in `tests/graph.rs` that yields part 1 of its events, waits for a `tokio::sync::Notify`, then yields part 2. A signalling node sends `notify_one` in its `run`. Wrap each run in a 5 s timeout.

| Test | Setup | Assertions |
|---|---|---|
| `graph_node_round_is_not_split_by_a_sibling` | independent `a` = `long_round("a")`, `b` = `four_messages()` | `assert_rounds_contiguous(owner_seq_with_updates)`; `assert_per_branch_order` for `a` and `b`; last event `RunCompleted` |
| `graph_recorded_log_keeps_each_round_together` | same | `assert_rounds_contiguous(owner_seq_items(projected_items("g", ..)))`; 2 tool results with text `out <id>` |
| `graph_successor_events_wait_for_the_open_round` | `a` = `Gate(open_round("a"), results + completed)`; `p -> s`; `s` opens the gate in `run` | rounds contiguous with updates; the index of `AgentUpdated{s}` is after `res:a_2`; `msg:p` is before `AgentUpdated{s}`, which is before `msg:s`. The run ends within 5 s, which shows that `s` started while the round of `a` was open (G4) |
| `graph_in_parallel_branch_keeps_the_outer_floor` | outer `ParallelAgent`: branch 1 = graph with `a` = `Gate([RunStarted, ModelUsage, head], [call, result, completed])` and `p -> s` (`s` opens the gate); branch 2 = `b` = `four_messages()` | rounds contiguous on the outer stream; `msg:a:a head` is directly before `call:a_1` in `labels` |
| `parallel_as_graph_node_keeps_every_round_together` | graph: `par` = `ParallelAgent(short_round a1, short_round a2)`, `b` = `long_round("b")` | rounds contiguous; per-branch order for `a1`, `a2`, `b` |
| `graph_as_graph_node_keeps_every_round_together` | graph: inner graph (`a1`, `a2` independent), `b` = `long_round("b")` | same |
| `graph_nodes_with_equal_call_ids_keep_their_rounds` | `a` and `b` each: `ModelUsage`, head, calls `x_1`, `x_2`, results, completed | the labels of calls and results are `call x_1, call x_2, res x_1, res x_2` two times in a row, each after its own head |
| `graph_failed_node_with_open_call_is_closed_in_the_queue` | `a` = `long_round("a")`; `f` = `open_round("f")` + `RunFailed`; `f -> d` | rounds contiguous; `cancelled:f_1`, `cancelled:f_2` directly after `call:f_2`; the last event is `RunFailed` and names `f` and `d`; `d` did not run |
| `graph_start_error_while_the_floor_is_held` | `a` = `Gate(open_round, rest)`; `p -> e`; `e.run` opens the gate and gives `Err` | the last event is `RunFailed` with the error text of `e`; the round of `a` is complete |
| `graph_queued_deltas_come_out_without_a_cancel` | `a` = `long_round("a")`; `b` yields 200 `TokenDelta`, a message, completed | 200 `TokenDelta` in the stream |

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-core --all-features --test graph`. Expected: the two reproduction tests and the successor test FAIL with "holds an item of another owner". Put the failure output in the report.
- [ ] **Step 3: Implement.** Make `floor = BranchFloor::new(n)` and `out`. In the start loop, offer `AgentUpdated` for node `i` and drain `out` with `yield`. On a start `Err`, do the bookkeeping, then `floor.end(i, ..)`, then drain `out`. In the merge loop, do all bookkeeping on arrival by reference, push the released successors to `ready` before the first hook, then call `floor.offer` or `floor.end`, then drain `out`. Add the quiet counter as in `ParallelAgent`. Add `debug_assert!(floor.is_idle(), ..)` before the aggregate. Keep the cancel returns of today in this task.
- [ ] **Step 4: Run** the test command of Step 2. Expected: PASS, the old tests included.
- [ ] **Step 5: Prove two tests.** Yield `AgentUpdated` directly for a moment: `graph_in_parallel_branch_keeps_the_outer_floor` must FAIL. Restore the code. Put the result in the report.
- [ ] **Step 6: Commit** `fix(core): SMA-997 keep the tool round of each graph node together`.

### Task 3: The cancel path of the graph

**Files:**
- Modify: `crates/paigasus-helikon-core/src/graph.rs`
- Test: `crates/paigasus-helikon-core/tests/graph.rs`

**Interfaces:** consumes `fire_stop_hooks`, `fire_stop_hooks_from`, `drain_ready`, `BranchFloor::cancel`.

- [ ] **Step 1: Write the failing tests.** Use `collect_within_5s`. "No terminal" means `!events.iter().any(AgentEvent::is_terminal)`. `FLUSHED` has the value of the constant in `workflow_parallel.rs`.

| Test | Setup | Assertions |
|---|---|---|
| `graph_cancel_flushes_the_queue_without_a_runner` | `a` = `HangAfter(open_round)`; `b` fires the token and completes | `labels == FLUSHED`; no terminal |
| `graph_cancel_while_a_successor_start_hangs_flushes_the_queue` | `a` = `HangAfter(open_round)`; `p -> s`; `s.run` fires the token, then never returns | labels: A's closed round, then `msg:p`; `AgentUpdated{s}` comes after `msg:p`; no terminal |
| `graph_cancel_at_the_start_check_flushes_the_queue` | `a` = `HangAfter(open_round)`; `p -> s`; a hook fires the token on `OnSubagentStop` of `p` | A's closed round, then `msg:p`; `s` did not run; no terminal |
| `graph_cut_node_with_an_open_call_is_closed` | `a` = `Gate(open_round, [])` with no terminal event; `b` completes, fires the token and opens the gate | `labels == FLUSHED`; no terminal |
| `graph_slow_stop_hook_does_not_block_the_flush` | `a` hangs; `b` fires the token; hooks `PendingStopHook`, `StopCounter` | `labels == FLUSHED`; `StopCounter` has `["b"]` |
| `graph_successor_released_in_the_drain_does_not_start` | only `p` = `CancelThenPauseOnce`, `p -> s` | `s` did not run; `s` has no `AgentUpdated`; no terminal |
| `graph_hanging_last_start_gives_no_terminal` | only `p -> s`; `s.run` fires the token and never returns | no terminal; no message with an empty text |
| `graph_hanging_stop_hook_of_a_predecessor_gives_no_terminal` | `p -> s`; `p` fires the token; `PendingStopHook` | `s` did not run; no terminal |
| `graph_cancel_after_the_last_run_completed_still_completes` | only `a`: `msg_and_complete`, then `pending()`; `a` fires the token when it starts | the last two events are `msg:g:<text of a>` and `RunCompleted` |
| `graph_cancel_with_a_failed_node_that_ended_gives_run_failed` | `f` fires the token and gives `RunFailed`; `f -> d` | the last event is the aggregate `RunFailed` that names `f` and `d` |
| `graph_node_that_fails_after_the_cancel_gives_no_terminal` | `f` fires the token, yields a message, is `Pending` until a 50 ms sleep ends, then `RunFailed` | no terminal |
| `graph_flush_drops_the_deltas_and_keeps_the_round` | `a` hangs; `b` yields 5000 `TokenDelta`, `short_round("b")` with no `RunStarted`, and fires the token | no `TokenDelta`, `ReasoningDelta` or `ToolCallDelta` in the stream; `msg:b:b head`, `call:b_1`, `res:b_1` are adjacent in `labels` |
| `graph_always_ready_node_does_not_hide_a_cancel` | `a` hangs; `AlwaysReady::cancel_at(100, ..)` | the bound `100 + QUIET_BOUND + DRAIN_BOUND + 16`; no terminal |
| `graph_in_graph_cancel_keeps_every_round_together` | outer graph: node `in` = graph (`a1` hangs in an open round, `a2` completes a `short_round`), node `b` completes a `short_round`; the last of `a2` and `b` to stop fires the token through a hook | rounds contiguous; `cancelled:a1_1`, `cancelled:a1_2` directly after `call:a1_2`; the rounds of `a2` and `b` are complete; no terminal |
| `graph_prefired_token_starts_no_node` | the token fired before `run` | the only event is `RunStarted` |

The message of `b` must be in the queue before the token fires. If `SelectAll` order decides this, fire the token from the last event that `b` gives and not from `b.run`.

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-core --all-features --test graph`. Expected: the flush tests and the hang tests FAIL (a missing event, or "the stream ends within 5 s").
- [ ] **Step 3: Implement.** Pin one `ctx.cancel().clone().cancelled_owned()` before the loop. Do not poll it again after it returned `Ready`. Add `cut: bool`, `started: Vec<bool>`, `completed: Vec<bool>`, `pending_stops: Vec<(usize, usize)>`. Replace each cancel `return` in the start loop and at the end marker with a break to one cancel path. Each wait goes through `futures_util::future::select` with the work polled first: `running.next()`, `run(..)`, and the hooks (`fire_stop_hooks`). The rules for `cut`:
  - A start check or a `run(..)` that loses to the token sets `cut`.
  - An end marker of a node with no terminal event, with the token cancelled, goes to `floor.end` first and then sets `cut`. This applies in the merge loop and in the drain.

  The cancel path, in this order: `let ended = drain_ready(..)`; `floor.cancel(&mut out)` if the floor is not idle; `out.retain(..)` with no `TokenDelta`, `ReasoningDelta` or `ToolCallDelta`; yield `out` with no `.await`; `fire_stop_hooks_from` for each entry of `pending_stops`; then the terminal rule:

```rust
let all_completed = failed_nodes.is_empty()
    && (0..n).all(|i| !started[i] || completed[i]);
if cut || !ready.is_empty() || !(ended || all_completed) {
    return;
}
// Else go on to the aggregate, as with no cancel.
```

- [ ] **Step 4: Run** the test command of Step 2, then `cargo test -p paigasus-helikon-core --all-features`. Expected: PASS.
- [ ] **Step 5: Prove the terminal rule.** Remove `!ready.is_empty()`, then remove the `cut` set of the lost `run(..)`, one at a time. `graph_successor_released_in_the_drain_does_not_start` and `graph_hanging_last_start_gives_no_terminal` must FAIL. Restore the code. Put the results in the report.
- [ ] **Step 6: Correct the comment** above `cancelled_root_stops_graph_before_sibling_successor_starts` for the new checks. Do not change its assertions.
- [ ] **Step 7: Run each new test 50 times** in a shell loop to find a flake. Expected: 0 failures.
- [ ] **Step 8: Commit** `fix(core): SMA-997 flush the queued graph events on a cancel`.

### Task 4: Runner tests

**Files:**
- Create: `crates/paigasus-helikon-runtime-tokio/tests/graph_cancel.rs`
- Modify: `crates/paigasus-helikon-runtime-tokio/tests/common/mod.rs`, `crates/paigasus-helikon-runtime-tokio/tests/parallel_cancel.rs` (move the shared parts)

**Interfaces:** move `SignalThenHang`, `GatedModel`, `NoticeOnStop`, `hanging_agent`, `gated_agent`, `rounds`, `last_failure`, `interrupt_text`, `CANCELLED`, `LIMIT`, `DEADLINE` and the four run helpers to `tests/common/mod.rs`. The run helpers take `&dyn Agent<()>`. `GatedModel` takes a list of scripts, and only the first call waits for the gate. If the `common` module of other test files then warns about unused code, use the allow attribute that the module already has.

The flat graph: `a` hangs in a round of two `hang` calls (`a_1`, `a_2`). `b` waits for the gate, then makes a round with head `b-head` and call `b_1` of a tool that returns, then answers `b-text`. `b -> c`, and `c` answers `c-text`. The token fires after `OnSubagentStop` of `c`.

- [ ] **Step 1: Write the tests.** The stored labels of the flat graph must be exactly:

```rust
const EXPECTED: [&str; 10] = [
    "msg:a:a-head", "call:a_1", "call:a_2", "res:a_1:cancel", "res:a_2:cancel",
    "msg:b:b-head", "call:b_1", "res:b_1", "msg:b:b-text", "msg:c:c-text",
];
```

  - `graph_cancel_stores_the_sibling_rounds` and `.._streamed`: `RunError::Cancelled` / last failure `"run cancelled"`; labels `EXPECTED`.
  - `graph_timeout_stores_the_sibling_rounds` and `.._streamed`: `RunError::Timeout` / the `TimedOut` text; labels `EXPECTED`; the caller token is not cancelled; `c` stopped before the deadline.
  - `graph_in_parallel_cancel_keeps_every_round_together`, `graph_in_parallel_timeout_..`, `parallel_in_graph_cancel_..`, `parallel_in_graph_timeout_..`: the open round of the hanging agent is one closed block; each finished round is one block; each expected label is stored once.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-runtime-tokio --all-features --test graph_cancel --test parallel_cancel`. Expected: PASS.
- [ ] **Step 3: Prove the tests on the old code.** Run `git show main:crates/paigasus-helikon-core/src/graph.rs` into the file, run `--test graph_cancel`, and expect FAIL. Restore the file with `git checkout HEAD -- crates/paigasus-helikon-core/src/graph.rs`. Put the result in the report.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-runtime-tokio --all-features` and clippy for the crate with `-D warnings`. Expected: PASS.
- [ ] **Step 5: Commit** `test(runtime-tokio): SMA-997 cover a graph cancel and timeout in the runner`.

### Task 5: Docs and upgrade notes

**Files:**
- Modify: `crates/paigasus-helikon-core/src/graph.rs` (rustdoc of `GraphAgent` and `run`), `crates/paigasus-helikon-core/src/hook.rs:86`
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md` (`[Unreleased]`, "Upgrade notes")
- Modify: `docs/book/src/concepts/multi-agent-patterns.md` (section `GraphAgent`), `docs/book/src/concepts/agent-loop.md:183` and `:189`

- [ ] **Step 1: Write the `GraphAgent` rustdoc** with the same paragraphs as `ParallelAgent` (Event order, Bookkeeping on arrival, Synthetic results, Stream polling, Cancel). Each point of the spec section "Behaviour changes to document" is there. Also state: `AgentUpdated` can wait, so a consumer that cancels on it does not always stop the node; the flush has no deltas; the terminal rule; the runner takes at most 4096 events of a flush. In the `run` doc, correct the sentence about a cancel after the last terminal event to "after the last node's `RunCompleted`".
- [ ] **Step 2: Update `OnSubagentStop`** in `hook.rs`: add Graph to the list, and say that a cancel can skip the hook.
- [ ] **Step 3: Update the two book pages.** In the `GraphAgent` section, replace "A cancel stops the graph from starting the next node." with a paragraph on the event order and a paragraph on the cancel. In `agent-loop.md`, the flush sentence names `ParallelAgent` and `GraphAgent`. The list of steps that still run after a cancel says that these two agents can skip `OnSubagentStop`.
- [ ] **Step 4: Add the upgrade notes** after the `ParallelAgent` notes in the core CHANGELOG, one bullet for each behaviour change.
- [ ] **Step 5: Run** `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps`, `bash scripts/check-book-sync.sh`, `mdbook build docs/book`, and `npx markdownlint-cli2 --no-globs docs/book/src/concepts/multi-agent-patterns.md docs/book/src/concepts/agent-loop.md`. The last command must report "Linting: 2 files" (the config excludes a `.claude/` path, so check the count). Expected: PASS. If a tool is not installed, report it.
- [ ] **Step 6: Commit** `docs(core): SMA-997 describe the event order and the cancel of the graph agent`.

### Task 6: Full gates

- [ ] **Step 1: Run** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`, and `convco check "$(git merge-base origin/main HEAD)..HEAD"`. Expected: PASS. A `trybuild_ui` mismatch can come from an old local `rustc`; compare `rustc --version` with CI before a re-bless. Report each failure with its output.
