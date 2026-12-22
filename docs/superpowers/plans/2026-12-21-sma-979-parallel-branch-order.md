# SMA-979 ParallelAgent branch order: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ParallelAgent` yields the tool round of each branch as one block, closes the open calls of a branch when the branch ends, and flushes its queue on a cancel or a timeout, so that the stored session never mixes two branches in one round.

**Architecture:** A new synchronous state machine `BranchFloor` (`pub(crate)`, core) decides the yield order from explicit arrival orders. `ParallelAgent` keeps its bookkeeping on arrival, hands each event (and an end marker per branch) to the floor, and yields the floor's output. The merge loop races the cancel token and, on a cancel, drains the events that are ready at once and flushes the floor with no `.await`. `TokioRunner` gives the agent a child token, fires it at the deadline, mirrors an in-run cancel to the caller's token, and yields the events that are ready at once before it stops.

**Tech Stack:** Rust workspace. `paigasus-helikon-core` (`futures-util` 0.3 with only the `std` feature, `tokio-util` 0.7.20 `CancellationToken`, `async-stream`), `paigasus-helikon-runtime-tokio` (`tokio::select!`).

**Spec:** `docs/superpowers/specs/2026-12-21-sma-979-parallel-branch-order-design.md` (approved at GATE 1). Read it before each task. The spec is the source of truth; this plan only fixes the decisions the spec leaves open.

## Spec deviations

1. **`CANCELLED_TOOL_CALL_TEXT` does not move.** The spec says the constant "moves to a place that both `session.rs` and `branch_floor.rs` can use". It is already `pub(crate) const CANCELLED_TOOL_CALL_TEXT` in `crates/paigasus-helikon-core/src/session.rs:1032`, so `branch_floor.rs` uses `crate::session::CANCELLED_TOOL_CALL_TEXT` directly. No move and no value change.
2. **"Ready at once" helper: two private copies.** The spec lets the plan choose. Core gets `crates/paigasus-helikon-core/src/ready_now.rs` (private module). `paigasus-helikon-runtime-tokio` gets its own copy in `src/ready_now.rs`. No `#[doc(hidden)]` export, so no new public or semver-visible item.

No other contradiction was found. Verified against the code:

- `futures-util` is `default-features = false, features = ["std"]` (root `Cargo.toml:31`). So there is no `select!` / `select_biased!`. `futures_util::future::{select, Either}`, `futures_util::stream::{select_all, once}` and `futures_util::future::ready` are available.
- `tokio-util` resolves to 0.7.20 (`Cargo.lock`). `CancellationToken::child_token` and `CancellationToken::cancelled_owned` exist in it.
- `RunContext::cancel()` returns `&CancellationToken`; `RunContext::with_cancel(token)` swaps it; `subagent_child` shares the token (`context.rs:431`).
- `LlmAgent` returns the real result of a tool that returns after the token fired (`agent.rs` around line 1668, the `cut` path). So spec test 19 is possible.
- `ModelUsage` is inserted before the semantic items of each model response (`loop_state.rs:266`).
- runtime-tokio tests build `LlmAgent` with `common::text_agent(model, tools)`; its fields are public, so a test sets `agent.name`. Hooks go in through `common::run_context_with_cancel_and_hooks`; a session through `RunContext::ephemeral(()).with_session(..).with_hooks(..).with_cancel(..)`.

## Global Constraints

- No public type changes. No new `AgentEvent` variant. No change to any translator (Anthropic, Bedrock, OpenAI, LiteLLM, Gemini). No change to `SessionRecorder::drain`, `project`, `SequentialAgent`, `LoopAgent`, `SwarmAgent`, `GraphAgent` or the Temporal runtime.
- `BranchFloor` and the ready helper are `pub(crate)` (core) or private (runtime-tokio). Their modules are private (`mod branch_floor;`, `mod ready_now;`).
- A pub item's rustdoc must not intra-doc-link to a `pub(crate)` or private item (`BranchFloor`, `poll_ready_now`, `controlled`). Use prose. The docs gate is `-D warnings`.
- Every `tracing` macro has a `target:`. Core target for this work: `"paigasus::core::workflow"`. The workspace-lints package enforces it.
- The synthetic result text is exactly `CANCELLED_TOOL_CALL_TEXT` ("tool call did not complete (run cancelled/timed out)"), as one `ContentPart::Text`.
- The "ready at once" helper stops after 1024 consecutive self-woken `Pending` polls.
- These nine runtime-tokio tests must pass with **no change**: `cancel_between_turns_makes_no_second_model_call`, `cancel_between_turns_skips_the_turn_checkpoint`, `cancel_in_turn_start_hook_makes_no_model_call`, `cancel_in_pre_tool_use_hook_runs_no_tool`, `cancel_in_first_call_hook_skips_sibling_call`, `deny_after_cancel_keeps_the_deny_result` (all `tests/cancel_boundaries.rs`), `cancel_in_recheck_runs_no_approved_call` (`tests/deferred.rs`), `terminal_then_late_cancel_reports_completed` (`tests/run_control.rs`), `terminal_then_late_cancel_no_synthetic_terminal` (`tests/run_streamed.rs`). Do not edit any existing test. If an existing test fails, stop and report it; do not change the test or the design.
- Commit format `<type>(<scope>): SMA-979 <lowercase subject>`. Scopes used here: `core`, `runtime-tokio`, `docs`. Every commit message ends with the trailer line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Stage explicit paths only. Never `git add -A` or `git add .`. Never run `git checkout`, `git switch`, `git reset`, `git rebase`, `git merge` or a bare `git stash`. Work only in `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979`, with absolute paths.
- Run every cargo command synchronously in the foreground. Do not end a task while a cargo command still runs.
- Before each commit: `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings` for each touched crate.
- A local `trybuild` (`trybuild_ui`) failure in core or macros comes from the local rustc 1.99.0 and also fails on `main`. Ignore it; report it as pre-existing.
- If a commit fails with "failed to fill whole buffer", the 1Password vault is locked. Stop and report; do not bypass signing.
- No hand-bump of any crate version. Release notes go only under `## [Unreleased]` → `### Upgrade notes` of the crate CHANGELOGs (Task 8).
- User-facing prose (rustdoc, book, CHANGELOG) uses ASD-STE100 Simplified Technical English: short sentences, active voice, no idiom.

## Review Focus

1. **A result for a call id that the branch never called** (a custom branch agent). Expected: the result is yielded in place, the floor and the open list do not change, nothing panics. Test: Task 2 `result_with_unknown_call_id_changes_nothing`.
2. **One response that uses the same call id twice in one branch.** Expected: the floor holds until both results arrive; the first result removes only one entry. Test: Task 2 `same_call_id_twice_in_one_branch_needs_two_results`.
3. **A text-only branch whose stream ends with no terminal event while it holds the floor** (no open calls). Expected: the end marker releases the floor and the queued sibling events come out. Test: Task 2 `end_marker_releases_a_text_only_floor`.
4. **A branch that yields events after its own terminal event** (a custom agent). Expected: the events come out in branch order and the floor is not stuck. Test: Task 2 `events_after_a_terminal_event_still_flow`.
5. **An `OnSubagentStop` hook that itself cancels the run token.** Expected: the stream ends, with no hang, and the queued sibling round is flushed. Test: Task 5 `hook_that_cancels_flushes_the_queue`.

---

### Task 1: The "ready at once" helper in core

**Files:**
- Create: `crates/paigasus-helikon-core/src/ready_now.rs`
- Modify: `crates/paigasus-helikon-core/src/lib.rs` (module list, after `mod path_match;` at line 60)

**Interfaces:**
- Produces (used by Task 5):
  - `pub(crate) enum ReadyNow<T> { Item(T), Ended, NotReady }`
  - `pub(crate) fn poll_ready_now<S: futures_core::Stream + Unpin + ?Sized>(stream: &mut S) -> ReadyNow<S::Item>`
  - `pub(crate) const MAX_SELF_WAKES: usize = 1024;`

- [ ] **Step 1: Write the failing tests** in a `#[cfg(test)] mod tests` at the end of `ready_now.rs`. Add the module to `lib.rs` as `#[cfg_attr(not(test), allow(dead_code))] mod ready_now;` (Task 5 removes the attribute).
  - `select_all_of_three_ready_streams_gives_every_event`: `futures_util::stream::select_all` of three `stream::iter(0..4)`-style streams (12 items, tag each with its stream index). Call `poll_ready_now` in a loop until it returns `Ended`. Assert 12 items arrive and then `Ended`. (`select_all` self-wakes and returns `Pending` while items are still ready; this test fails if the helper stops at the first `Pending`.)
  - `pending_stream_is_not_ready`: `stream::pending::<u8>()` gives `NotReady`.
  - `ended_stream_is_ended`: `stream::empty::<u8>()` gives `Ended`.
  - `always_self_waking_stream_stops_after_the_bound`: a test stream whose `poll_next` calls `cx.waker().wake_by_ref()` and returns `Pending`, and counts its polls. Assert `NotReady` and a poll count of `MAX_SELF_WAKES + 1`.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p paigasus-helikon-core --lib ready_now`
Expected: FAIL to compile (`poll_ready_now` not defined).

- [ ] **Step 3: Implement `poll_ready_now`.** Use a recording waker: a struct with an `AtomicBool` that implements `std::task::Wake` (set the flag in `wake` and `wake_by_ref`), wrapped in `Arc` and turned into a `Waker`. Loop: clear the flag, poll once with `Context::from_waker`. `Ready(Some(x))` → `Item(x)`; `Ready(None)` → `Ended`; `Pending` with the flag set and fewer than `MAX_SELF_WAKES` self-wakes so far → poll again; else `NotReady`. The waker does not forward to any outer waker: each caller stops polling the stream after its drain (document this in the function's `///` comment).

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p paigasus-helikon-core --lib ready_now`
Expected: 4 passed.

- [ ] **Step 5: Lint and commit**

```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979
cargo fmt --all && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-core/src/ready_now.rs crates/paigasus-helikon-core/src/lib.rs
git commit -m "fix(core): SMA-979 add a helper that polls a stream while it is ready at once" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 2: `BranchFloor` offer and end rules

**Files:**
- Create: `crates/paigasus-helikon-core/src/branch_floor.rs`
- Modify: `crates/paigasus-helikon-core/src/lib.rs` (add `#[cfg_attr(not(test), allow(dead_code))] mod branch_floor;` next to `mod ready_now;`)

**Interfaces:**
- Consumes: `crate::session::CANCELLED_TOOL_CALL_TEXT`, `AgentEvent`, `Item`, `ContentPart`.
- Produces (used by Tasks 3, 4, 5):
  - `pub(crate) struct BranchFloor` with fields as in spec "State": `floor: Option<usize>`, `open: Vec<Vec<String>>`, `queue: Vec<VecDeque<(u64, Entry)>>`, `next_seq: u64`, `ended: Vec<bool>`.
  - private `enum Entry { Event(AgentEvent), End }`
  - `pub(crate) fn new(branches: usize) -> Self`
  - `pub(crate) fn offer(&mut self, i: usize, ev: AgentEvent, out: &mut Vec<(usize, AgentEvent)>)`
  - `pub(crate) fn end(&mut self, i: usize, out: &mut Vec<(usize, AgentEvent)>)`
  - `pub(crate) fn is_idle(&self) -> bool` (`floor` is `None`, every queue is empty, every `open` is empty)
  - `pub(crate) fn queued_len(&self) -> usize` (sum of queue lengths)
  - `pub(crate) fn synthetic_result(call_id: String) -> AgentEvent` (a `ToolOutputItem` with `Item::ToolResult { call_id, content: vec![ContentPart::Text { text: CANCELLED_TOOL_CALL_TEXT.to_owned() }] }`)

The rules are the spec's "Processing one entry" section, steps 1 to 5, the end-marker rule, and "After a release". Implement them exactly. Decisions the spec leaves open:

- `offer`/`end`: give the entry the next arrival number. If branch `i` can be processed now (`floor` is `None` or `Some(i)`, and `queue[i]` is empty), process it, then run `pump`. Else push it to the back of `queue[i]`.
- Swallowed events are `RunStarted`, `RunCompleted`, `RunFailed` of the branch. They are processed but not yielded.
- `pump` (private): repeat — if `floor == Some(f)`, the only candidate is the front of `queue[f]`; if `floor == None`, the candidate is the front entry with the lowest arrival number over all queues. Process the candidate. Stop when there is no candidate.
- Invariant: `open[i]` is not empty only if `floor == Some(i)`. Add a `debug_assert!` for it at the end of `offer` and `end`.
- `offer` or `end` for a branch with `ended[i] == true` is a bug in the caller: `debug_assert!(!self.ended[i])`.

- [ ] **Step 1: Write the failing unit tests** in `#[cfg(test)] mod tests` of `branch_floor.rs`. Add test helpers: `usage()`, `msg(agent: &str)`, `call(id: &str)`, `res(id: &str)`, `turn()`, `completed()`, `failed()`, `denied()`, `handoff(from, to)`, and `fn feed(floor: &mut BranchFloor, steps: &[(usize, Option<AgentEvent>)]) -> Vec<(usize, AgentEvent)>` (`None` means the end marker). Compare events with a small `fn label(ev: &AgentEvent) -> String` (for example `"msg:b"`, `"call:a1"`, `"res:a1"`, `"res:a1:cancel"` for the synthetic text, `"usage"`, `"turn"`), so asserts compare `Vec<(usize, String)>`.
  1. `sibling_message_waits_until_the_last_result` — the spec example table: arrivals `A usage, A msg, B msg, A call a1, A call a2, B completed, A res a1, A res a2`. Expected out: `(0,usage) (0,msg:a) (0,call:a1) (0,call:a2) (0,res:a1) (0,res:a2) (1,msg:b)`.
  2. `text_only_response_holds_until_the_next_branch_event` — `A usage, A msg, B msg, A turn`. Expected: B's message comes after `(0,turn)`.
  3. `floor_hands_over_after_the_round` — both branches: `usage, call x1, res x1`, B's arrivals interleaved inside A's round. Expected: all of A's round, then all of B's round.
  4. `repeated_call_ids_across_branches` — both branches call `call_0`; B's round arrives inside A's round; both branches end with `end` while one `call_0` stays open in B. Expected: B's synthetic `res:call_0:cancel` directly after B's `call:call_0`, with index 1.
  5. `stuck_floor_closes_queued_calls_after_them` — A holds the floor with an open round; B's `usage, call b1, failed` (no result) arrive and wait; then A `res`, then A `msg` (a later A event). Expected: after A's result, B's `call:b1` then `res:b1:cancel`, then A's later message; `is_idle()` after both `end`s.
  6. `terminal_with_open_calls_releases_at_the_terminal` — A `usage, call a1, failed`, then B `msg` with no A end marker yet. Expected: `(0,call:a1) (0,res:a1:cancel)` then `(1,msg:b)`; `RunFailed` is not in the output.
  7. `end_marker_closes_an_open_call` — A `usage, call a1`, then `end(A)` with no terminal; B `msg` queued before the end. Expected: synthetic result, then B's message.
  9. `order_and_count_per_branch` — a long scripted interleave of three branches (deltas, messages, rounds, permission denials, swallowed events, ends). Assert: for each branch, its yielded sub-sequence equals its input minus `RunStarted`/`RunCompleted`/`RunFailed` (no synthetic results occur in this script); and `is_idle()` at the end.
  10. `handoff_layout_stays_together` — A: `usage, call t1, handoff(a,x), res t1, AgentUpdated(x)`; B's message arrives after `call t1`. Expected: B's message after `(0,res:t1)`.
  - Review Focus tests:
  - `result_with_unknown_call_id_changes_nothing` — B (no floor) yields `res zz` while A holds no floor; then A's round. Output in arrival order; `is_idle()` after ends.
  - `same_call_id_twice_in_one_branch_needs_two_results` — A `usage, call c, call c, res c`, B `msg` arrives, then A `res c`. Expected: B's message only after the second `res:c`.
  - `end_marker_releases_a_text_only_floor` — A `usage, msg`, B `msg`, `end(A)`. Expected: B's message after `end(A)`, `is_idle()` after `end(B)`.
  - `events_after_a_terminal_event_still_flow` — A `usage, call a1, completed` (closes a1), then A `msg` (after its terminal), B `msg`, then ends. Expected: every event comes out once, in branch order; `is_idle()`.

(Spec test 8 belongs to Task 3.)

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p paigasus-helikon-core --lib branch_floor`
Expected: FAIL to compile (`BranchFloor` not defined).

- [ ] **Step 3: Implement `BranchFloor::new`, `offer`, `end`, `is_idle`, `queued_len`, `synthetic_result`** and the private `process` and `pump` steps per the rules above.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p paigasus-helikon-core --lib branch_floor`
Expected: all tests of this task pass.

- [ ] **Step 5: Lint and commit**

```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979
cargo fmt --all && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-core/src/branch_floor.rs crates/paigasus-helikon-core/src/lib.rs
git commit -m "fix(core): SMA-979 add the branch floor that keeps each tool round together" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 3: `BranchFloor::cancel` and the floor tracing

**Files:**
- Modify: `crates/paigasus-helikon-core/src/branch_floor.rs`

**Interfaces:**
- Consumes: Task 2's `BranchFloor`, `process`, `synthetic_result`.
- Produces (used by Task 5): `pub(crate) fn cancel(&mut self, out: &mut Vec<(usize, AgentEvent)>)`. After it returns, `is_idle()` is true.

Algorithm (spec "Cancel", step 3): repeat — if `floor == Some(f)` and `queue[f]` is not empty, process the front of `queue[f]`; if `floor == Some(f)` and `queue[f]` is empty, append `synthetic_result` for each id of `open[f]` in call order (tag `f`), clear `open[f]`, set `floor = None`; if `floor == None`, process the front entry with the lowest arrival number over all queues; stop when `floor == None` and every queue is empty.

Tracing (spec "Observability"): `tracing::debug!(target: "paigasus::core::workflow", from = ?old, to = new, queued = self.queued_len(), "parallel floor moved to another branch")` when `process` sets the floor to a branch different from the last holder while `queued_len() > 0`; and `tracing::debug!(target: "paigasus::core::workflow", queued = self.queued_len(), "parallel floor flushed on cancel")` at the start of `cancel`. Keep a `last_holder: Option<usize>` field for the first message.

- [ ] **Step 1: Write the failing tests**
  - `cancel_closes_the_floor_round_first_then_each_queued_round` (spec test 8): A `usage, msg, call a1, call a2, res a1`; B `usage, call b1` and C `msg` arrive while A holds the floor. Call `cancel`. Expected tail after `(0,res:a1)`: `(0,res:a2:cancel)`, then `(1,usage) (1,call:b1) (1,res:b1:cancel)`, then `(2,msg:c)` (arrival order between B and C as fed); `is_idle()`.
  - `cancel_on_an_idle_floor_yields_nothing`.
  - `cancel_keeps_swallowed_events_swallowed`: a queued `RunCompleted` of B is not in the output.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p paigasus-helikon-core --lib branch_floor::tests::cancel`
Expected: FAIL to compile (`cancel` not defined).

- [ ] **Step 3: Implement `cancel` and the two `tracing::debug!` calls.**

- [ ] **Step 4: Run to verify they pass, and run the tracing-target lint**

Run: `cargo test -p paigasus-helikon-core --lib branch_floor && cargo test -p paigasus-helikon-workspace-lints`
Expected: all pass.

- [ ] **Step 5: Lint and commit**

```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979
cargo fmt --all && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-core/src/branch_floor.rs
git commit -m "fix(core): SMA-979 flush the branch floor on a cancel" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 4: Wire the floor into the `ParallelAgent` merge loop

**Files:**
- Modify: `crates/paigasus-helikon-core/src/workflow.rs` (`ParallelAgent::run`, lines ~384-505)
- Test: `crates/paigasus-helikon-core/tests/workflow_parallel.rs`

**Interfaces:**
- Consumes: `BranchFloor::{new, offer, end, is_idle}` (Task 2).
- Produces: a merge loop over `BoxStream<'static, (usize, Option<AgentEvent>)>` items; Task 5 adds the cancel race to this loop.

- [ ] **Step 1: Write the failing integration tests** in `workflow_parallel.rs`. Use `MockAgent`. Call ids carry the owner as a prefix before `_` (`a_1`, `a_2`, `b_1`, `a1_1`); messages carry `agent: Some(owner)` (use `common::assistant_msg`). Add two helpers in the test file:
  - `fn owner_seq_events(events: &[AgentEvent]) -> Vec<(String, Kind)>` and `fn owner_seq_items(items: &[Item]) -> Vec<(String, Kind)>`, with `enum Kind { Msg, Call(String), Result(String) }`. Only messages, calls and results are mapped; other events are skipped.
  - `fn assert_rounds_contiguous(seq: &[(String, Kind)])` (G1): for each owner X, a span starts at a `Msg` or `Call` of X when X has no open calls and no span is open; a `Call` adds its id to X's open list, a `Result` removes the first equal id; the span ends at the `Result` that empties the list. A span that starts at a `Msg` and whose next X item is not a `Call` ends at that `Msg`. Assert that every element inside each span has owner X; on failure print the whole sequence.
  - `fn assert_per_branch_order(events: &[AgentEvent], owner: &str, expected: &[&str])` (G2/G3) with labels like Task 2.
  Tests:
  - `branch_round_is_not_split_by_a_sibling` (spec 11): A = `RunStarted, ModelUsage, msg(a), call a_1, call a_2, res a_1, res a_2, RunCompleted`; B = `RunStarted, msg(b) ×4 (texts b1..b4), RunCompleted`. Assert `assert_rounds_contiguous`, the per-branch order of A and B, and that the result is `RunCompleted` with the aggregate JSON.
  - `recorded_log_keeps_each_round_together` (spec 12): the same agents; feed each outer event into `SessionRecorder::new("par")` with `observe`, then `drain()` and `project(&events)`; run `assert_rounds_contiguous(owner_seq_items(&snapshot.messages))`; assert no `ToolReturned` holds `CANCELLED` text.
  - `nested_parallel_keeps_every_round_together` (spec 13): A = inner `ParallelAgent::new("inner","")` with branches `a1`, `a2`, each with a round (`a1_1`, `a2_1`) and a head message; B = plain mock with 4 messages. Assert G1 on the outer stream and on the projected log.
  - `waiting_branch_state_is_set_before_its_events` (spec 14): A = long round (as in spec 11), B = `msg_and_complete("b","B",0)`. Consume the outer stream event by event; at the first `ToolOutputItem` of A, assert `state.get("b") == Some(json!("B"))` and that no B event was seen yet. (This relies on the alternating poll order of `select_all` over ready `stream::iter` streams.)

- [ ] **Step 2: Run to verify `branch_round_is_not_split_by_a_sibling` fails on the current code**

Run: `cargo test -p paigasus-helikon-core --test workflow_parallel`
Expected: FAIL in `branch_round_is_not_split_by_a_sibling` (and the log / nested tests) with the G1 assert. If spec test 11 passes on the current code, add more B messages until it fails; the reproduction must fail before the fix (spec "Tests" 11). `waiting_branch_state_is_set_before_its_events` can fail or pass now; record which.

- [ ] **Step 3: Change the merge loop.**
  - Tag each branch: `Box::pin(s.map(move |ev| (i, Some(ev))).chain(futures_util::stream::once(futures_util::future::ready((i, None)))))`; change `tagged` to `Vec<BoxStream<'static, (usize, Option<AgentEvent>)>>`.
  - Make `let mut floor = BranchFloor::new(branches.len());` and `let mut out: Vec<(usize, AgentEvent)> = Vec::new();`.
  - For `(i, None)`: `floor.end(i, &mut out)`.
  - For `(i, Some(ev))`: keep today's bookkeeping on arrival (`terminal_seen`, usage sum, `state` write, `completed`, `OnSubagentStop` hooks, `saw_failure`, `finals[i]` for a `MessageOutput`), but do not yield in the match. Then `floor.offer(i, ev, &mut out)`.
  - After each item: `for (_, e) in out.drain(..) { yield e; }`.
  - After the loop, before the terminal logic: `debug_assert!(floor.is_idle(), "the parallel floor is empty at the end of the merge")`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p paigasus-helikon-core --test workflow_parallel && cargo test -p paigasus-helikon-core --lib branch_floor`
Expected: all pass, the existing tests of `workflow_parallel.rs` included.

- [ ] **Step 5: Lint and commit**

```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979
cargo fmt --all && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-core/src/workflow.rs crates/paigasus-helikon-core/tests/workflow_parallel.rs
git commit -m "fix(core): SMA-979 keep the tool round of each parallel branch together" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 5: Race the cancel token in the `ParallelAgent` merge loop

**Files:**
- Modify: `crates/paigasus-helikon-core/src/workflow.rs` (`ParallelAgent::run` merge loop)
- Modify: `crates/paigasus-helikon-core/src/lib.rs` (remove the two `#[cfg_attr(not(test), allow(dead_code))]` attributes of Tasks 1 and 2)
- Test: `crates/paigasus-helikon-core/tests/workflow_parallel.rs`

**Interfaces:**
- Consumes: `poll_ready_now`, `ReadyNow` (Task 1), `BranchFloor::cancel` (Task 3), the Task 4 loop.
- Produces: no new items. The behaviour of spec "Cancel" steps 1 to 4.

Loop shape (the algorithm is not fixed by the tests, so follow it):

```rust
let cancel_fut = ctx.cancel().clone().cancelled_owned();
let mut cancel_fut = std::pin::pin!(cancel_fut);
let mut cancelled = false;
// (branch index, index of the first hook still to fire)
let mut pending_stops: Vec<(usize, usize)> = Vec::new();
loop {
    let next = match futures_util::future::select(
        merged.next().instrument(span.clone()),
        cancel_fut.as_mut(),
    ).await {
        Either::Left((next, _)) => next,
        Either::Right(((), _)) => { cancelled = true; break; }
    };
    let Some((i, item)) = next else { break };
    // bookkeeping on arrival (Task 4); each OnSubagentStop hook await is
    // `select(hook.on_event(..), cancel_fut.as_mut())`. If the cancel wins:
    // push (i, hook_index) to pending_stops, set cancelled = true, still
    // offer the event to the floor, yield `out`, then break.
    // floor.offer / floor.end; yield out.
}
if cancelled {
    // Step 1: drain with poll_ready_now(&mut merged); no-wait bookkeeping
    // only; for a RunCompleted/RunFailed push (i, 0) to pending_stops.
    // Step 2: on ReadyNow::Ended -> yield out, fire pending_stops (awaited,
    //   best-effort), then fall through to the normal end (today's terminal logic).
    // Step 3/4: else floor.cancel(&mut out); yield every event of out with
    //   no await between; then fire pending_stops, best-effort and awaited,
    //   after the flush is yielded; return with no terminal event.
    //   An entry (i, h + 1) skips the interrupted hook h: it fires only the
    //   hooks after it. An entry (i, 0) from the drain fires every hook.
}
// normal end: debug_assert!(floor.is_idle()), then today's terminal logic.
```

Never poll `cancel_fut` again after it returned `Ready`. The interrupted `OnSubagentStop` hook is not fired again. Only the hooks that had not started yet fire, best-effort, after the flush is yielded. This was a ruling during Task 5, so a direct consumer cannot hang on the interrupted hook. Write this in a code comment.

- [ ] **Step 1: Write the failing tests.** Add a test-file helper agent `HangAfter` (a struct that implements `Agent<()>`; its `run` returns `stream::iter(events).chain(stream::pending())`), so a branch can stop in a "tool" with no terminal event.
  - `cancel_flushes_the_queue_without_a_runner` (spec "With no runner"): branch `a` = `HangAfter` with `RunStarted, ModelUsage, msg(a), call a_1, call a_2`; branch `b` = `MockAgent` whose behaviour calls `token.cancel()` and returns `RunStarted, msg(b), RunCompleted`. Run with `RunContext::ephemeral(()).with_cancel(token)`; collect under `tokio::time::timeout(Duration::from_secs(5), ..)`. Assert: the stream ends; no terminal event; the message/call/result sequence is `msg(a), call a_1, call a_2, res a_1 (CANCELLED text), res a_2 (CANCELLED text), msg(b)`.
  - `cancel_after_every_branch_ended_still_completes` (spec 15): both branches `msg_and_complete`; branch `b`'s behaviour fires the token. Assert the last two events are the aggregate `MessageOutput` and `RunCompleted`.
  - `slow_subagent_stop_hook_does_not_block_the_flush`: as the first test, plus a hook registry with a hook that awaits `std::future::pending()` on `OnSubagentStop`. Assert the stream ends within 5 s and holds `msg(b)` after A's synthetic results.
  - `hook_that_cancels_flushes_the_queue` (Review Focus 5): no pre-fired token; branch `a` = `HangAfter` with a round; branch `b` = `msg_and_complete("b","B",0)`; a hook that calls `ctx.cancel().cancel()` on `OnSubagentStop { agent: "b" }` and returns `Allow`. Assert the stream ends within 5 s, with no terminal event, A's round closed with synthetic results, then `msg(b)`.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p paigasus-helikon-core --test workflow_parallel -- cancel_ slow_subagent hook_that`
Expected: `cancel_flushes_the_queue_without_a_runner`, `slow_subagent_stop_hook_does_not_block_the_flush` and `hook_that_cancels_flushes_the_queue` FAIL (timeout: the merge loop waits on the hanging branch). `cancel_after_every_branch_ended_still_completes` passes (guard).

- [ ] **Step 3: Implement the race and the cancel path** per the loop shape above. Remove the two `allow(dead_code)` attributes in `lib.rs`.

- [ ] **Step 4: Run all core tests**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: all pass (ignore a local `trybuild_ui` failure; see Global Constraints).

- [ ] **Step 5: Lint and commit**

```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979
cargo fmt --all && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-core/src/workflow.rs crates/paigasus-helikon-core/src/lib.rs crates/paigasus-helikon-core/tests/workflow_parallel.rs
git commit -m "fix(core): SMA-979 flush the parallel queue when the run is cancelled" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 6: `TokioRunner` child token, deadline cancel and drain

**Files:**
- Create: `crates/paigasus-helikon-runtime-tokio/src/ready_now.rs` (a copy of core's helper and its unit tests from Task 1)
- Modify: `crates/paigasus-helikon-runtime-tokio/src/lib.rs` (`mod ready_now;`, `controlled`, `TokioRunner::run`, `TokioRunner::run_streamed`)
- Create: `crates/paigasus-helikon-runtime-tokio/tests/deadline_drain.rs`

**Interfaces:**
- Produces: `fn controlled(stream: BoxStream<'static, AgentEvent>, agent_cancel: CancellationToken, caller_cancel: CancellationToken, timeout: Option<Duration>) -> (BoxStream<'static, AgentEvent>, InterruptHandle)` (private).

Behaviour (spec "Timeout and in-run cancels" 1 to 5):

- In `run` and `run_streamed`: `let cancel = ctx.cancel().clone(); let agent_cancel = cancel.child_token();` then, after `load_unless_cancelled(&cancel, ..)`, run the agent with `ctx.with_cancel(agent_cancel.clone())`. Keep `ctx.deferral_handle()` and the other reads as today. Call `controlled(stream, agent_cancel, cancel, timeout)`.
- `controlled` arms (still `biased`, the stream first):
  - stream item → yield it.
  - stream end → if `agent_cancel.is_cancelled()`: commit `Cancelled` and `caller_cancel.cancel()`. Break.
  - `agent_cancel.cancelled()` → commit `Cancelled`, `caller_cancel.cancel()`, drain, break.
  - deadline → commit `TimedOut`, `agent_cancel.cancel()` (never `caller_cancel`), drain, break.
- Drain: `loop { match ready_now::poll_ready_now(&mut stream) { ReadyNow::Item(ev) => yield ev, _ => break } }`.
- The terminal-wins rule needs no code change: `run` and `run_streamed` already compute `saw_terminal` from the yielded events and call `effective_interrupt`.

- [ ] **Step 1: Write the failing tests** in `tests/deadline_drain.rs` (`#[path = "common/mod.rs"] mod common;`). Local test types: `TokenAwareTool` (name `"wait"`; `invoke` awaits `ctx.cancel().cancelled()` then returns `ToolOutput::new(json!({"stopped": "by token"}))`) and `LateTerminalAgent` (a custom `Agent<()>`; its stream yields `RunStarted`, awaits `ctx.cancel().cancelled()`, then yields `MessageOutput` "late" and `RunCompleted` with no other await).
  - `timeout_keeps_the_real_result_of_a_token_aware_tool` (spec 19): `text_agent(MockModel::with_scripts([[ToolCallDelta c0 "wait" "{}", Finish ToolCalls]]), [TokenAwareTool])`, `MemorySession`, `RunConfig::new().with_timeout(Duration::from_millis(50))`, a caller token. Assert `Err(RunError::Timeout)`; the stored `ToolReturned` for `c0` holds `"stopped"` and not the cancel text; the caller token is **not** cancelled.
  - `timeout_does_not_fire_the_caller_token`: `PendingModel`, timeout 50 ms. Assert `Err(RunError::Timeout)` and `!caller.is_cancelled()`.
  - `in_run_cancel_reaches_the_caller_token` (spec 20): a hook that calls `ctx.cancel().cancel()` on `HookEvent::OnTurnStart` (or the first event the hook sees), `PendingModel`. Assert `Err(RunError::Cancelled)` and `caller.is_cancelled()`.
  - `terminal_in_the_drain_after_the_deadline_wins` (spec 21): `LateTerminalAgent`, timeout 50 ms. Assert `Ok(r)` with `r.final_output == "late"` and `r.stop_reason == StopReason::Completed`.
  - `terminal_in_the_drain_after_the_deadline_wins_streamed`: the same with `run_streamed`; assert the last event is `RunCompleted` and there is exactly one terminal event.
  Wrap each run in `tokio::time::timeout(Duration::from_secs(5), ..)`. Use `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]` as the other files do.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p paigasus-helikon-runtime-tokio --test deadline_drain`
Expected: FAIL: `timeout_keeps_the_real_result...` (the tool never sees a cancel; the log holds the cancel text), the two `terminal_in_the_drain...` tests (`Timeout` / synthetic `RunFailed`). `timeout_does_not_fire_the_caller_token` and `in_run_cancel_reaches_the_caller_token` pass today (guards).

- [ ] **Step 3: Implement** `ready_now.rs` (copy of Task 1, with its unit tests) and the `controlled` / `run` / `run_streamed` changes above.

- [ ] **Step 4: Run the whole runtime-tokio suite**

Run: `cargo test -p paigasus-helikon-runtime-tokio --all-features`
Expected: all pass, the nine must-pass tests of Global Constraints included. Confirm them by name:
`cargo test -p paigasus-helikon-runtime-tokio --all-features -- cancel_between_turns_makes_no_second_model_call cancel_between_turns_skips_the_turn_checkpoint cancel_in_turn_start_hook_makes_no_model_call cancel_in_pre_tool_use_hook_runs_no_tool cancel_in_first_call_hook_skips_sibling_call deny_after_cancel_keeps_the_deny_result cancel_in_recheck_runs_no_approved_call terminal_then_late_cancel_reports_completed terminal_then_late_cancel_no_synthetic_terminal` → 9 passed.
If any other existing test fails, stop and report the test name and output (spec G7 allows only the documented change).

- [ ] **Step 5: Lint and commit**

```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979
cargo fmt --all && cargo clippy -p paigasus-helikon-runtime-tokio --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-runtime-tokio/src/ready_now.rs crates/paigasus-helikon-runtime-tokio/src/lib.rs crates/paigasus-helikon-runtime-tokio/tests/deadline_drain.rs
git commit -m "fix(runtime-tokio): SMA-979 cancel the agent at the deadline and keep its ready events" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 7: Runner tests for a parallel cancel and timeout

**Files:**
- Create: `crates/paigasus-helikon-runtime-tokio/tests/parallel_cancel.rs`

**Interfaces:**
- Consumes: Tasks 4 to 6 (no new code). These are acceptance tests of the combined change (spec 16, 17, 18). They need real `LlmAgent` branches, so they cannot fail before Tasks 5 and 6; to see them fail, run them once with Task 6's `controlled` drain commented out locally, then restore it (do not commit that).

Local test types:
- `SignalThenHang` tool (name `"hang"`): `invoke` calls `started.notify_one()` (`Arc<tokio::sync::Notify>`), then awaits `std::future::pending()`. It ignores its token.
- `GatedModel`: holds `gate: Arc<Notify>` and one script; `invoke` awaits `gate.notified()`, then returns the scripted stream.
- `NoticeOnStop` hook: on `HookEvent::OnSubagentStop { agent }` with `agent == target`, calls `notice.notify_one()`; always returns `HookDecision::Allow`.
- Branch `a`: `text_agent(MockModel::with_scripts([[TokenDelta "a-head", ToolCallDelta a_1 "hang" "{}", ToolCallDelta a_2 "hang" "{}", Finish ToolCalls]]), [SignalThenHang])` with `name = "a"`.
- Branch `b`: `text_agent(GatedModel(gate = the tool's notify, script [TokenDelta "b-text", Finish Stop]), [])` with `name = "b"`.
- Context: `RunContext::ephemeral(()).with_session(session).with_hooks(registry with NoticeOnStop("b"))).with_cancel(caller)`.
- Helper `fn rounds(events: &[SessionEvent]) -> Vec<String>`: labels `msg:<agent>:<text>`, `call:<id>`, `res:<id>` or `res:<id>:cancel`, for `AssistantMessage`, `ToolCalled`, `ToolReturned` only.

Expected stored labels for spec 16 and 17:
`["msg:a:a-head", "call:a_1", "call:a_2", "res:a_1:cancel", "res:a_2:cancel", "msg:b:b-text"]`.

- [ ] **Step 1: Write the tests** (each under `tokio::time::timeout(Duration::from_secs(10), ..)`):
  - `cancel_stores_the_sibling_round_and_closes_the_open_round` (spec 16, `run`): `tokio::join!` the run and a task that awaits `notice.notified()` and then `caller.cancel()`. Assert `Err(RunError::Cancelled)` and the expected labels.
  - `cancel_stores_the_sibling_round_and_closes_the_open_round_streamed` (spec 16, `run_streamed`): collect the stream while the same canceller runs. Assert the last event is `RunFailed { error: "run cancelled" }` and the expected labels.
  - `timeout_stores_the_sibling_round_and_closes_the_open_round` (spec 17, `run`): no canceller; `RunConfig::new().with_timeout(Duration::from_millis(200))`. Assert `Err(RunError::Timeout)`, that `notice` was notified before the end (use `notice.notified()` with `now_or_never` after the run, or an `AtomicBool` in the hook), the expected labels, and `!caller.is_cancelled()`.
  - `timeout_stores_the_sibling_round_and_closes_the_open_round_streamed` (spec 17, `run_streamed`): the same with the timeout terminal `RunFailed` from `RunInterrupt::TimedOut.terminal_event()`.
  - `nested_parallel_cancel_keeps_every_round_together` and `nested_parallel_timeout_keeps_every_round_together` (spec 18): branch `a` is `ParallelAgent::new("inner","")` with the hanging `a` agent above as `a1` (call ids `a1_1`, `a1_2`) and a text agent `a2` (gated on the same notify, text "a2-text"); outer branch `b` as above. Assert `Cancelled` / `Timeout`, that the open round of `a1` is closed with cancel results directly after its calls, that `msg:a2:a2-text` and `msg:b:b-text` are stored, and that no label of another owner is inside the `a1` round.

- [ ] **Step 2: Run the tests**

Run: `cargo test -p paigasus-helikon-runtime-tokio --test parallel_cancel`
Expected: 6 passed. If a test fails, use superpowers:systematic-debugging; do not loosen an assert without a reason from the spec.

- [ ] **Step 3: Lint and commit**

```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979
cargo fmt --all && cargo clippy -p paigasus-helikon-runtime-tokio --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-runtime-tokio/tests/parallel_cancel.rs
git commit -m "test(runtime-tokio): SMA-979 pin the parallel flush on a cancel and a timeout" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 8: Docs, book and CHANGELOG

**Files:**
- Modify: `crates/paigasus-helikon-core/src/workflow.rs` (rustdoc of `ParallelAgent`, lines ~271-288)
- Modify: `crates/paigasus-helikon-core/src/runner.rs` (`Runner::run` docs, lines ~113-122)
- Modify: `crates/paigasus-helikon-runtime-tokio/src/lib.rs` (doc of `controlled`, docs of `TokioRunner` / `run` / `run_streamed`)
- Modify: `docs/book/src/concepts/multi-agent-patterns.md` (section `### ParallelAgent`, line ~194)
- Modify: `docs/book/src/concepts/agent-loop.md` (cancel and timeout part, lines ~179-187)
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md`, `crates/paigasus-helikon-runtime-tokio/CHANGELOG.md` (`## [Unreleased]` → `### Upgrade notes`, append bullets)

Content (all in STE, from the spec "Docs" and "Behaviour changes to document"):

- `ParallelAgent` rustdoc: replace "interleaving their events live" with the floor rule (one branch at a time holds the floor from the first event of a model response to the last result of its calls; the events of the other branches wait, deltas included); the delay, also for a nested `ParallelAgent`; bookkeeping (`state[key]`, `OnSubagentStop`) on arrival, so it can come before the events reach the consumer; a branch that ends with an open call yields a synthetic result with the cancel text, also with no cancel (an `OnHandoff` deny, `MaxHandoffsExceeded`, the depth limit, an unknown handoff target); the cancel flush and the skipped `OnSubagentStop` on a cancel; `RunResult.last_call_usage` follows the yield order; a host must not make tool progress wait on a stream event of a sibling branch; outside a response, deltas of two branches can still interleave (do not promise one block per branch). Update the cancel paragraph: the run flushes the queued events of the other branches and closes each open round, then ends with no terminal event. Prose only; no link to `BranchFloor`.
- `Runner::run` docs: add "A terminal event that the agent yields with no wait after the deadline or the cancel also wins."
- runtime-tokio docs: a timeout fires the agent's token (a child of the caller's token), not the caller's token; an in-run cancel still fires the caller's token; the events that the agent yields with no wait after a cancel or a deadline are stored, and a terminal event among them wins.
- `multi-agent-patterns.md`, `### ParallelAgent`: one paragraph on the event order and the delay.
- `agent-loop.md`: in the cancel/timeout paragraphs, state that the timeout fires the agent's token and that the ready events are stored.
- CHANGELOGs: core — the floor order, the synthetic results in the live stream, the cancel flush; runtime-tokio — the timeout cancels the agent token, ready events after a cancel or a deadline are stored, a terminal among them wins.
- No crate README changes (spec "Docs"). This is a conscious call: no README describes the `ParallelAgent` event order or the timeout mechanics.

- [ ] **Step 1: Write the docs.**

- [ ] **Step 2: Verify the docs**

Run:
```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
npx markdownlint-cli2 docs/book/src/concepts/multi-agent-patterns.md docs/book/src/concepts/agent-loop.md crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-runtime-tokio/CHANGELOG.md
bash scripts/check-book-sync.sh
mdbook build docs/book
```
Expected: no warnings; markdownlint prints "Linting: 4 file(s)" and "0 error(s)"; the book check passes; `mdbook build` ends with no error (linkcheck is `warning-policy = "error"`).

- [ ] **Step 3: Commit**

```bash
git add crates/paigasus-helikon-core/src/workflow.rs crates/paigasus-helikon-core/src/runner.rs crates/paigasus-helikon-runtime-tokio/src/lib.rs docs/book/src/concepts/multi-agent-patterns.md docs/book/src/concepts/agent-loop.md crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-runtime-tokio/CHANGELOG.md
git commit -m "docs(core): SMA-979 document the parallel branch order and the deadline cancel" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 9: Final verification

**Files:** none (fix only what a gate reports, in the task that owns the code, with a new commit).

- [ ] **Step 1: Run every gate**

```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-979
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-core --all-features
cargo test -p paigasus-helikon-runtime-tokio --all-features
cargo test -p paigasus-helikon-workspace-lints
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
bash scripts/check-book-sync.sh
npx markdownlint-cli2 docs/book/src/concepts/multi-agent-patterns.md docs/book/src/concepts/agent-loop.md
mdbook build docs/book
```
Expected: each command exits 0. A local `trybuild_ui` failure in core is the known rustc 1.99.0 case; report it, do not re-bless.

- [ ] **Step 2: Check the scope of the branch**

Run: `git diff --stat main...HEAD`
Expected: only the files named in Tasks 1 to 8 and the spec and plan files. No translator file (`crates/paigasus-helikon-providers-*`), no `session.rs`, no `graph.rs`, no `Cargo.toml` version change.

- [ ] **Step 3: Report** each command and its result. Do not push and do not open a PR in this task.
