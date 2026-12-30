# SMA-1135 Branch Tags Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Live events of `ParallelAgent` and `GraphAgent` name their branch, and A2A and AG-UI use it to keep the output of each branch apart and complete.

**Architecture:** Core gets the marker event `AgentEvent::BranchChanged { path }` and the public `BranchTracker`. The two workflow agents send markers lazily through a private `BranchTags`. The HTTP event logs restore a removed marker. `runtime-agentcore` replaces the text matching of SMA-1131 with a ledger for each path.

**Tech Stack:** Rust 1.95 (edition of the workspace), `async-stream`, `futures-util`, `serde`, `tokio` (tests).

**Spec:** `docs/superpowers/specs/2026-12-30-sma-1135-branch-tags-design.md`. Read it before each task. It has the contract, the ledger rules and the limits.

## Global Constraints

- No breaking change of a public API. No version bump in a `Cargo.toml`. No new dependency.
- Wire form: `{"type":"branch_changed","path":["research","web"]}`. The empty path is `[]`.
- An agent run with no `ParallelAgent` and no `GraphAgent` gives no marker.
- No `TokenDelta`, `ReasoningDelta` or `ToolCallDelta` comes after the cancel token fired.
- Both drain bounds stay 4096. A marker counts only if the item before it from the same stream was a marker.
- Each `pub` item has a `///` comment. It must not link to a private item. Each `tracing` macro has a `target:`.
- Comments, docs and commit texts use ASD-STE100 Simplified Technical English. Comments say why, not what. No ticket numbers in code comments, except where the file already uses them.
- Commits: `<type>(<scope>): SMA-1135 <lowercase text>`, with the trailer `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. Scopes from `.versionrc` only. Stage explicit paths, never `git add -A`.
- Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-1135`. Run cargo in the foreground. Do not move `HEAD` and do not change branches.
- An assertion of an existing test changes only for one of these reasons: text of parallel branches, the removed cut signal, a new marker in a sequence, or the A2A `append` and artifact ids. Name each changed test in the commit body.

## Review Focus

1. A branch that only calls tools and gives no text: A2A makes no empty artifact for it. (Task 7)
2. Two branches with the same agent, but different keys: they have different paths, messages and artifacts. (Task 2)
3. A handoff in a branch: the child stays at the path of the branch, and its text goes to the same artifact. (Task 2)
4. A run that a cancel cuts while a branch is the source: the `RUN_ERROR` or `RUN_FINISHED` frame has no `subagentRunId`, and all items of all branches are closed. (Task 8)
5. An approval request in a branch: the `helikon.approval` frame has the tag and the `tool_call_id` of that branch, also when a sibling uses the same provider id. (Task 8)

## Files

| File | Change |
| --- | --- |
| `crates/paigasus-helikon-core/src/branch_tags.rs` | New: `BranchTracker` (public), `BranchTags` (private) |
| `crates/paigasus-helikon-core/src/{agent,lib,branch_floor,workflow,graph,runner}.rs` | Variant, exports, floor rule, markers, drain count |
| `crates/paigasus-helikon-runtime-tokio/src/lib.rs` | Drain count |
| `crates/paigasus-helikon-runtime-{axum,actix}/src/event_log.rs` | Restore a removed marker |
| `crates/paigasus-helikon-runtime-agentcore/src/branch_ledger.rs` | New: the ledger for each path |
| `crates/paigasus-helikon-runtime-agentcore/src/delta_ledger.rs` | Deleted in Task 8 |
| `crates/paigasus-helikon-runtime-agentcore/src/a2a/rpc.rs`, `src/agui/{map,sse,ws}.rs` | Use the path |

---

### Task 1: The marker event, `BranchTracker` and the floor rule

**Files:**
- Create: `crates/paigasus-helikon-core/src/branch_tags.rs`
- Modify: `crates/paigasus-helikon-core/src/agent.rs` (enum, "Twenty-one variants", `terminal_tests`), `src/lib.rs`, `src/runner.rs` (its variant guard near line 1233), `src/branch_floor.rs` (`process`)
- Test: the same files, `crates/paigasus-helikon-core/tests/serde_roundtrip.rs`

**Interfaces:**
- Produces:
  - `AgentEvent::BranchChanged { path: Vec<String> }`, in a section "Source" directly after the lifecycle variants
  - `paigasus_helikon_core::BranchTracker`: `new() -> Self`, `observe(&mut self, event: &AgentEvent) -> bool`, `path(&self) -> &[String]`; derives `Debug, Clone, Default`

- [ ] **Step 1: Write the failing tests**

```rust
// branch_tags.rs
#[test]
fn a_tracker_starts_at_the_empty_path_and_follows_the_markers() {
    let mut tracker = BranchTracker::new();
    assert!(!tracker.observe(&delta("x")));
    assert!(tracker.path().is_empty());
    assert!(tracker.observe(&marker(&["a", "b"])));
    assert!(!tracker.observe(&delta("y")));
    assert_eq!(tracker.path(), ["a", "b"]);
    assert!(tracker.observe(&marker(&[])));
    assert!(tracker.path().is_empty());
}

// serde_roundtrip.rs
#[test]
fn agent_event_branch_changed_round_trips() {
    let ev = AgentEvent::BranchChanged { path: vec!["research".into(), "web".into()] };
    let json = serde_json::to_value(&ev).unwrap();
    assert_eq!(json, serde_json::json!({"type": "branch_changed", "path": ["research", "web"]}));
    let back: AgentEvent = serde_json::from_value(json).unwrap();
    assert!(matches!(back, AgentEvent::BranchChanged { path } if path == ["research", "web"]));
}

// branch_floor.rs, with the present helpers and a `marker(&[..])` helper; `label` gives "marker:a/b"
#[test]
fn a_marker_does_not_release_the_floor() {
    // Branch 0 has a finished call, so any other event would release the floor here.
    // offer 0: usage, msg("a"); offer 1: msg("b") (waits); offer 0: marker(["x"]), call("k"), res("k")
    // Expected labels: usage, msg:a, marker:x, call:k, res:k, msg:b
}
#[test]
fn a_marker_of_a_waiting_branch_keeps_its_place() {
    // offer 0: usage, call("k"); offer 1: marker(["x"]), delta("d"), marker([]); offer 0: res("k")
    // Expected labels: usage, call:k, res:k, marker:x, delta:d, marker:
}
```

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p paigasus-helikon-core branch_changed a_marker a_tracker 2>&1 | tail -20` (one filter for each run)
Expected: compile error, no variant `BranchChanged`.

- [ ] **Step 3: Implement**

  - The rustdoc of the variant holds the seven points of the contract in the spec, and that the keys are visible to clients. It has a complete `ignore`d example of a custom merge that follows point 7: for each event of branch `i`, keep the inner path, and send `[key] + inner path` before the event if it differs from the last sent path.
  - `BranchFloor::process`: return directly after `out.push((i, ev))` for a marker, before step 1. The comment says that a marker of a nested agent must not release the floor in a tool round.
  - The two variant guards and the count in the enum doc ("Twenty-two").

- [ ] **Step 4: Run the tests**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: PASS.

- [ ] **Step 5: Commit** — `feat(core): SMA-1135 add the branch marker event and its tracker`

---

### Task 2: `ParallelAgent` sends markers

**Files:**
- Modify: `crates/paigasus-helikon-core/src/branch_tags.rs`, `src/workflow.rs` (`drain_ready`, `ParallelAgent::run`, rustdoc)
- Test: `crates/paigasus-helikon-core/tests/common/mod.rs`, `tests/workflow_parallel.rs`, unit tests in `branch_tags.rs`

**Interfaces:**
- Consumes: Task 1.
- Produces, for Task 3:

```rust
pub(crate) struct BranchTags { /* keys, inner path of each branch, path that the consumer has */ }
impl BranchTags {
    pub(crate) fn new(keys: Vec<String>) -> Self;
    /// Keep a marker of branch `i` and give nothing. Give each other event back.
    pub(crate) fn take(&mut self, i: usize, event: AgentEvent) -> Option<AgentEvent>;
    /// The marker to yield before an event of `source`. `None` is the agent itself.
    pub(crate) fn mark(&mut self, source: Option<usize>) -> Option<AgentEvent>;
}
```

  - In `tests/common/mod.rs`: `pub fn with_paths(events: &[AgentEvent]) -> Vec<(String, AgentEvent)>` folds with `BranchTracker`, joins the path with `/`, and leaves the markers out. `pub fn marker_count(events: &[AgentEvent]) -> usize`.

- [ ] **Step 1: Write the failing tests**

Unit tests of `BranchTags`: `a_marker_comes_only_when_the_path_changes`, `a_nested_marker_gives_the_joined_path` (`take(0, marker(["x"]))` is `None`, then `mark(Some(0))` has the path `["a", "x"]`), `the_agent_itself_has_the_empty_path`.

Tests in `workflow_parallel.rs`. Each delta text and message text starts with the key of its branch, and one helper checks `text.starts_with(path)` for all of them:

| Test | Assertion |
| --- | --- |
| `each_event_has_the_path_of_its_branch` | Two streaming branches with a tool round. All deltas, `ModelUsage`, items and `AgentUpdated` have the path of the branch. The JSON message and `RunCompleted` have the empty path. |
| `one_agent_in_two_branches_has_two_paths` | Keys `x` and `y` with the same agent name give the paths `x` and `y`. |
| `a_nested_parallel_agent_gives_nested_paths` | Outer key `o`, inner keys `a`, `b`: paths `o/a`, `o/b`. The inner answer has `o`. |
| `a_sequence_after_a_parallel_agent_has_the_empty_path` | `SequentialAgent(ParallelAgent, LlmAgent)`: all events of the `LlmAgent` have the empty path. |
| `a_handoff_in_a_branch_keeps_the_path` | All events of the handoff child have the path of the branch. |
| `a_failed_branch_ends_with_the_empty_path` | The aggregate `RunFailed` has the empty path. |
| `a_run_with_no_parallel_agent_has_no_marker` | `LlmAgent`, `SequentialAgent`, `LoopAgent`, `SwarmAgent`: `marker_count == 0`. |
| `no_delta_after_a_cancel_on_a_marker` | The consumer fires the token when it gets a marker that comes before a delta. No delta follows. |
| `markers_take_no_place_in_the_drain` | Two branches with 4096 ready non-delta events in total, in alternating order with nested markers. All 4096 come out. |
| `nested_markers_take_no_place_in_the_drain` | The same with two nested parallel agents in one parallel agent. |
| `a_stream_of_only_markers_stops_the_drain` | A branch that gives markers for ever after the cancel: the stream ends. |

- [ ] **Step 2: Run them and see them fail** — `cargo test -p paigasus-helikon-core --test workflow_parallel`. Expected: the path assertions fail with an empty path.

- [ ] **Step 3: Implement**

  - Each yield of a branch event has this order: `take`, `may_yield`, `mark(Some(i))`, yield the marker, `may_yield` again, yield the event. The second check has a comment that says why. Only a yielded event resets `quiet`.
  - The `AgentUpdated` at the start of a branch uses `mark(Some(i))`. Each own event after the first branch started uses `mark(None)`: `MessageOutput`, `RunCompleted` and each `RunFailed`.
  - `drain_ready`: keep the branch indices whose last item was a marker. A marker of such a branch counts. Another marker does not count.
  - Rustdoc of `ParallelAgent`: a section "**Source of an event.**".

- [ ] **Step 4: Run the tests** — `cargo test -p paigasus-helikon-core --all-features`. Expected: PASS. Correct a present test only if it compares a full sequence. Leave the markers out there with `with_paths`, do not weaken the check.

- [ ] **Step 5: Commit** — `feat(core): SMA-1135 send branch markers from the parallel agent`

---

### Task 3: `GraphAgent` sends markers

**Files:**
- Modify: `crates/paigasus-helikon-core/src/graph.rs`
- Test: `crates/paigasus-helikon-core/tests/graph.rs`

**Interfaces:**
- Consumes: `BranchTags`, `with_paths`, `marker_count`.

- [ ] **Step 1: Write the failing tests:** `each_graph_event_has_the_path_of_its_node` (diamond; the synthesized answer and `RunCompleted` have the empty path), `a_parallel_agent_in_a_node_gives_nested_paths`, `a_graph_in_a_branch_gives_nested_paths`, `a_failed_node_ends_with_the_empty_path`, `graph_no_delta_after_a_cancel_on_a_marker`.
- [ ] **Step 2: Run them and see them fail** — `cargo test -p paigasus-helikon-core --test graph`.
- [ ] **Step 3: Implement** the same yield order at the four `out.drain(..)` loops and `mark(None)` before the own events. If a macro or a helper removes the repetition of the order between `workflow.rs` and `graph.rs` without hiding a `yield`, use it. Else repeat the four lines. Add the rustdoc section.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-core --all-features`. Expected: PASS.
- [ ] **Step 5: Commit** — `feat(core): SMA-1135 send branch markers from the graph agent`

---

### Task 4: The drain of `TokioRunner` does not count markers

**Files:**
- Modify: `crates/paigasus-helikon-runtime-tokio/src/lib.rs` (`controlled`)
- Test: `crates/paigasus-helikon-runtime-tokio/tests/deadline_drain.rs`

- [ ] **Step 1: Write the failing tests:** `markers_do_not_count_in_the_drain` (an agent that gives, after the deadline, 4096 pairs of a marker and a `ModelUsage`, each marker with a different path: 4096 `ModelUsage` events come out), `a_marker_stream_stops_at_the_bound` (only markers for ever: at most `DRAIN_CAP + 1` events).
- [ ] **Step 2: Run them and see the first one fail** with 2048 — `cargo test -p paigasus-helikon-runtime-tokio --test deadline_drain`.
- [ ] **Step 3: Implement.** Correct the two rustdoc places that give the number 4096.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-runtime-tokio`. Expected: PASS.
- [ ] **Step 5: Commit** — `feat(runtime-tokio): SMA-1135 do not count branch markers in the drain`

---

### Task 5: The HTTP event logs restore a removed marker

**Files:**
- Modify: `crates/paigasus-helikon-runtime-axum/src/event_log.rs`, `crates/paigasus-helikon-runtime-actix/src/event_log.rs` (the files are equal today and stay equal)
- Test: the same files

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn a_removed_marker_comes_back_in_front() {
    let log = EventLog::new(2);
    log.append(marker(&["a"]));
    log.append(delta("1"));
    log.append(delta("2")); // removes the marker
    let slice = log.read_from(0);
    assert_eq!(slice.events.len(), 3);
    assert!(matches!(&slice.events[0], AgentEvent::BranchChanged { path } if path == &["a"]));
    assert_eq!(slice.next_cursor, 3); // the restored marker does not count
}
```

Also: `no_marker_is_added_without_markers`, `no_marker_is_added_before_a_kept_marker`, `no_marker_is_added_with_no_gap` (`read_from(first_seq)`), `a_removed_return_to_the_empty_path_comes_back` (the restored marker has `[]`), and `a_slow_subscriber_gets_the_marker_after_a_gap` (subscribe, read one event, append past the capacity, read on).

- [ ] **Step 2: Run them and see them fail** — `cargo test -p paigasus-helikon-runtime-axum event_log`, and the same for actix.
- [ ] **Step 3: Implement** with a `BranchTracker` and a `marker_removed: bool` in `EventLogInner`. The condition is: `cursor < first_seq`, `marker_removed`, and the first kept event is not a marker.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-runtime-axum -p paigasus-helikon-runtime-actix --all-features`, then `diff` the two files. Expected: PASS and no difference.
- [ ] **Step 5: Commit** — `feat(runtime): SMA-1135 restore a removed branch marker in the event log`.

---

### Task 6: The ledger for each path

**Files:**
- Create: `crates/paigasus-helikon-runtime-agentcore/src/branch_ledger.rs`
- Modify: `crates/paigasus-helikon-runtime-agentcore/src/lib.rs` (module, same features as `delta_ledger`; `allow(dead_code)` only until Task 8)
- Test: the new file

**Interfaces:**
- Produces:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finished {
    /// Nothing is missing.
    Complete,
    /// The text from byte `from` did not go out. If `from` is not 0, it continues the last text of this path.
    Rest { from: usize },
    /// The answer of a workflow agent. `repeat`: it is equal to a finished text. Else it is a JSON object.
    Answer { repeat: bool },
    /// A JSON object of finished texts from an agent with no markers.
    Summary,
}
pub(crate) struct BranchLedger { /* paths, finished texts, streamed */ }
impl BranchLedger {
    pub(crate) fn new() -> Self;
    pub(crate) fn streamed(&self) -> bool;
    pub(crate) fn push(&mut self, path: &[String], text: &str);
    pub(crate) fn finish(&mut self, path: &[String], text: &str, agent: Option<&str>) -> Finished;
    /// Call this after each event that is not a marker, also after a `MessageOutput`.
    pub(crate) fn note(&mut self, path: &[String], event: &AgentEvent);
}
/// `true` if `path` is below `ancestor`. The mapper uses it too.
pub(crate) fn is_below(path: &[String], ancestor: &[String]) -> bool;
```

- [ ] **Step 1: Write the failing tests.** `d`, `u`, `m`, `updated` below are the event helpers of `map.rs`.

One test for each of the seven rules in the spec, and these sequences (path, then event):

| Test | Sequence | Expected result of the last message |
| --- | --- | --- |
| `an_equal_text_of_a_cut_sibling_comes_out` (B1) | a: `u m(Yes, a)`; b: `u m(Yes, b)` | `Rest { from: 0 }` |
| `a_model_json_object_comes_out` (B1) | a: `u m(ok, a)`; b: `u m({"status":"ok"}, b)` | `Rest { from: 0 }` |
| `an_own_text_of_a_wrapper_comes_out` (B2) | a: `d(1) u m(1, a)`; root: `m(Total: 42, w)` | `Rest { from: 0 }` |
| `a_changed_custom_message_comes_out` (B3a) | root: `d(A long draft answer) m(Final., a)` | `Rest { from: 0 }` |
| `a_trimmed_text_leaves_nothing` (B3b) | root: `d(Hello ) d(world\n) m(Hello world, a) updated(b) u m(Safe answer, b)` | `Rest { from: 0 }` |
| `a_longer_model_text_comes_out` (B3c) | root: `d(Hi) u m(A longer final answer, a)` | `Rest { from: 0 }` |
| `a_cut_message_gives_the_rest` | a: `d(Hel)`; b: `d(Wor)`; a: `u m(Hello, a)`; b: `u m(World, b)` | `Rest { from: 3 }` for both |
| `a_sibling_event_does_not_hide_an_answer` (m5) | `g/s`: `d(x) u m(x, s)`; `o`: `d(y)`; `g`: `m(x, g)` | `Answer { repeat: true }` |
| `surplus_bytes_are_subtracted` (m2) | root: `d(€) d(é) d(a)`, then `u m(a)`, `u m(€)`, `u m(é)` | `Complete` for all three |
| `a_new_invocation_starts_empty` | a: `d(left)`; root: `updated(x)`; a: `u m(leftover, a)` | `Rest { from: 0 }` |

Randomized test `random_branches_with_a_cut_give_the_exact_text`: take the `Lcg` and chunk helpers of `delta_ledger.rs`. 2 to 4 branches, 1 to 3 messages for each branch, a cut at a random event that removes all later deltas, a small vocabulary, equal texts in branches, and JSON objects of finished texts. For each branch: the pushed deltas plus each `Rest` give exactly the join of its messages. 20000 runs with a fixed seed.

- [ ] **Step 2: Run them and see them fail** — `cargo test -p paigasus-helikon-runtime-agentcore --all-features branch_ledger`.
- [ ] **Step 3: Implement** the rules in the order of the spec. `is_summary`, `repeats_previous` and the trim rule come from `delta_ledger.rs`. The module doc gives the limits of the spec.
- [ ] **Step 4: Port** each test of `delta_ledger.rs` that has no cut and no tag, at the empty path. It must give the same answer. Exceptions are the two limits of the spec: a wrapper with a `ModelUsage` that repeats an older text, and an answer with no markers after an empty response. List in the commit body each test that you do not port, with the reason.
- [ ] **Step 5: Run** the same command. Expected: PASS.
- [ ] **Step 6: Commit** — `feat(runtime-agentcore): SMA-1135 add a text ledger for each branch path`

---

### Task 7: A2A gives one artifact for each branch

**Files:**
- Modify: `crates/paigasus-helikon-runtime-agentcore/src/a2a/rpc.rs` (`drive`, `missing_text`, `artifact_update`, module doc), `src/a2a/testdata/sdk_client.py`
- Test: the tests in `rpc.rs`

**Interfaces:**
- Consumes: `BranchLedger`, `Finished`, `BranchTracker`.
- Produces: `fn artifact_id(path: &[String]) -> String`; `artifact_update(task_id, context_id, artifact_id, text, append: bool, last_chunk: bool)`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn an_artifact_id_comes_from_the_path() {
    assert_eq!(artifact_id(&[]), "agent_response");
    assert_eq!(artifact_id(&path(&["a", "b"])), "agent_response/a/b");
    assert_eq!(artifact_id(&path(&["a/b"])), "agent_response/a%2Fb");
    assert_eq!(artifact_id(&path(&["a%2Fb"])), "agent_response/a%252Fb");
}
```

A helper builds the artifacts from the live frames with the rule of the SDK: `append: false` creates or replaces, and `append: true` for an unknown id is a test failure. Use it in `stream_and_artifact` and in each test below, and compare its result with the stored artifacts (ids, names, order, text).

| Test | Assertion |
| --- | --- |
| `two_branches_give_two_artifacts` | `a`: `Hel`,`lo`; `b`: `Wor`,`ld`, interleaved: `agent_response` (JSON answer), `agent_response/a` = `Hello`, `agent_response/b` = `World` |
| `a_graph_answer_is_in_the_first_artifact` | Pipeline a, b: the first stored artifact is `agent_response` with the text of b, streamed and not streamed |
| `a_branch_with_no_text_gives_no_artifact` | A branch with only a tool round has no artifact and no frame |
| `the_first_frame_creates_the_artifact` | Single agent: `append` is `false`, then `true` |
| `a_second_run_replaces_the_artifact` | Two runs on one `input-required` task: the frames of run 2 start with `append: false` |
| `a_cut_run_has_no_answer_artifact` | After a cut: only the artifacts of the branches |

- [ ] **Step 2: Run them and see them fail** — `cargo test -p paigasus-helikon-runtime-agentcore --all-features a2a`.
- [ ] **Step 3: Implement.** Keep the artifacts in the order of their first text, and store the empty path first. `Answer` gives the full text to the artifact of its path. `Summary` as today with `streamed()`. Remove the `CutSignal` from `drive`.
- [ ] **Step 4: Correct** the present tests that have mixed text of branches or the old frames. Extend `sdk_client.py`: build the artifacts with `append_artifact_to_task` of the SDK, and fail if the text is empty.
- [ ] **Step 5: Run** the same command, then `HELIKON_A2A_SDK_IT=1 cargo test -p paigasus-helikon-runtime-agentcore --all-features the_official_a2a_sdk_client -- --nocapture`. Expected: PASS, and no `SKIP` line.
- [ ] **Step 6: Commit** — `feat(runtime-agentcore): SMA-1135 give each branch its own a2a artifact`. The body names the correction of the first `append` value.

---

### Task 8: AG-UI maps each branch on its own

**Files:**
- Modify: `crates/paigasus-helikon-runtime-agentcore/src/agui/map.rs`, `src/agui/sse.rs`, `src/agui/ws.rs`, `src/lib.rs`
- Delete: `crates/paigasus-helikon-runtime-agentcore/src/delta_ledger.rs`
- Test: the tests in `map.rs`

**Interfaces:**
- Consumes: `BranchLedger`, `Finished`, `is_below`, `BranchTracker`.
- Produces: the present signatures of `EventMapper` (`new`, `run_started`, `resume`, `used_ids`, `interrupted`, `failed`, `push`, `finish`, `agui_id_of`), without `with_cut_signal`.

- [ ] **Step 1: Write the failing tests**

Extend the test client (`client_state`) into a checker for all mapper tests. It refuses: a content or end frame of an item that is not open, a second start of an open item, an item or a step open at `RUN_FINISHED`, a second open step of one name and one owner, a frame whose `subagentRunId` differs from its start frame, a call whose owner differs from the owner of its parent message, a `null` tag, and a tag on a `RUN_*` frame. Two items of **different** owners can be open together. Two open call spans of **one** owner are refused.

| Test | Assertion |
| --- | --- |
| `interleaved_branches_give_two_messages` | `Hel`,`Wor`,`lo`,`ld`: two messages `Hello` and `World`, two different tags, no second start |
| `a_cut_branch_message_continues_its_message` | After `Hel` and `Wor`, both items: each rest goes to the message of its branch |
| `one_provider_id_in_two_branches` | Interleaved args: two `toolCallId`s, each with its own valid JSON, and each result has the id of its call |
| `a_loop_gives_a_new_run_id` | The same path after an event at the root: a new `subagentRunId` |
| `the_root_has_no_tag` | A run with no marker: no frame has the key `subagentRunId` |
| `a_cut_in_a_branch_closes_everything` | Open text in `a`, open call in `b`, then `RunFailed`, and in a second case `finish()`: all items closed, no tag on the last frame |
| `an_approval_in_a_branch_names_its_call` | Two branches with the provider id `x`: `helikon.approval` has the tag and the `tool_call_id` of its branch |
| `an_answer_frame_is_as_before` | One-sink graph: nothing. Parallel agent: one untagged message with the JSON object |
| `a_blank_call_with_empty_args_is_complete` | Buffered `""` and the item `{}`: the frames of today |
| `each_branch_frame_is_valid_under_the_ag_ui_1_0_schema` | The present schema check with a run that has nested branches |

- [ ] **Step 2: Run them and see them fail** — `cargo test -p paigasus-helikon-runtime-agentcore --all-features agui`.
- [ ] **Step 3: Implement**

  - `BranchState` holds all fields that the spec moves. `EventMapper` keeps `branches: Vec<(Vec<String>, BranchState)>` in the order of the first event. The methods for one branch move to `BranchState`, or take it as a parameter with the run state.
  - `push`: a marker selects the path and gives no frame. For another event at P: close and remove the states below P, map the event in the state of P, add the tag to these frames. The close frames of a removed branch have the tag of that branch.
  - `Rest { from }` with `from > 0` continues the last text message of the branch. `from == 0` makes a new message.
  - `subagentRunId` is `sub-{message_prefix}-{n}`. `resume` writes to the state of the empty path. `agui_id_of` follows the search order of the spec.
  - Remove `with_cut_signal`, `CutSignal` and `delta_ledger.rs`. Correct the module doc: branches, partial deltas, and the wrong sentence that the client tracks one call.

- [ ] **Step 4: Correct** the present tests. The tests of a cut use markers for each branch now. The tests with `never()` semantics that expect cut arguments to stay cut (`no_cut_gives_no_completion`) expect the completion.
- [ ] **Step 5: Run** `cargo test -p paigasus-helikon-runtime-agentcore --all-features` and `cargo clippy -p paigasus-helikon-runtime-agentcore --all-targets --no-default-features --features a2a -- -D warnings`, also with `--features ag-ui`. Expected: PASS with no `dead_code` allowance left.
- [ ] **Step 6: Commit** — `feat(runtime-agentcore): SMA-1135 map each branch to its own ag-ui items`

---

### Task 9: Real runs, documents and all gates

**Files:**
- Modify: `crates/paigasus-helikon-runtime-agentcore/tests/partial_deltas.rs`
- Modify: `docs/book/src/concepts/{agent-loop,multi-agent-patterns,runtimes}.md`; `README.md` of `runtime-axum`, `runtime-actix`, `runtime-agentcore`; `[Unreleased]` in the `CHANGELOG.md` of `core`, `runtime-tokio`, `runtime-axum`, `runtime-actix`, `runtime-agentcore`

- [ ] **Step 1: Change `partial_deltas.rs`.** The A2A cases assert the exact text of each artifact. The AG-UI cases assert the exact messages and calls for each `subagentRunId`. Each case runs for a cancel and for a timeout, with `ParallelAgent` and with `GraphAgent`. `parallel_summary_stays_out_of_the_a2a_artifact` becomes `parallel_answer_is_in_the_first_a2a_artifact`. Add one normal run with interleaved deltas of two branches.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-runtime-agentcore --all-features --test partial_deltas`. Expected: PASS. If a case fails, the fault is in Task 6, 7 or 8: correct it there with a unit test.
- [ ] **Step 3: Write the documents** from the sections "Compatibility", "Limits to document" and "Documents" of the spec. The book gets a compiled-style example that prints the deltas of each branch with `BranchTracker`. The `/ws` section says that each run needs a new tracker. The README paragraph "Concurrent agents map imperfectly" gets the new facts. The upgrade notes name: the new event, the older Rust client, the A2A artifacts, ids and `append`, and the custom merge agent.
- [ ] **Step 4: Run all gates**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
DOC_COVERAGE_THRESHOLD=80 NIGHTLY_CHANNEL=nightly-2026-05-01 bash scripts/check-doc-coverage.sh
mdbook build docs/book
bash scripts/check-book-sync.sh
bash scripts/check-ready-now-sync.sh
```

Lint each changed Markdown file by its explicit path from the main checkout rules, because the `.claude` glob hides this worktree: copy the changed files with their paths to a scratch folder with `.markdownlint-cli2.jsonc`, and confirm that the count of linted files is not 0.
Expected: each command exits with 0.

- [ ] **Step 5: Commit** — `test(runtime-agentcore): SMA-1135 check real parallel runs for each branch` and `docs(docs): SMA-1135 describe the branch markers`
