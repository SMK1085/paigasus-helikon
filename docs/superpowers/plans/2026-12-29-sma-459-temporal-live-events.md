# SMA-459 Temporal Live Events Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `TemporalRunner::run_streamed` delivers semantic events while the durable workflow runs.

**Architecture:** The workflow publishes its event log in workflow state, and a read-only query returns pages of it. A detached client task waits for the result, polls the query, writes the session from the outcome and feeds a channel-backed stream. The outcome stays the only authority for the session and for the terminal event.

**Tech Stack:** Rust 1.95 MSRV, `temporalio-*` 1.0.0, tokio, async-trait.

**Spec:** `docs/superpowers/specs/2026-12-29-sma-459-temporal-live-events-design.md`

## Global Constraints

- All paths below are relative to the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-459`. `C` = `crates/paigasus-helikon-runtime-temporal`.
- Poll interval: 250 ms minimum, 2 s maximum, floor 50 ms. Query RPC: 5 s timeout, `RetryOptions::no_retries()`, `QueryRejectCondition::NotOpen`. Page limit: 1 MiB (1_048_576 bytes) of serialized events. Cancel retry: 1 s. Handler failures before a stop: 3 in sequence.
- The session gets only `outcome.events`. Streamed events never go into the recorder.
- A query page never holds a terminal event.
- No new workflow command. No change in `paigasus-helikon-core` or `paigasus-helikon-macros`.
- No version bump by hand. release-plz bumps from the `!` in the PR title.
- Each `tracing` macro has `target: "paigasus::runtime_temporal::<module>"`. Public items have `///` docs, and a public doc does not link to a private item.
- Prose follows Simplified Technical English: short sentences, active voice, no idiom.
- Commit form: `feat(runtime-temporal): SMA-459 <lowercase text>`, with the trailer `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. Use explicit paths with `git add`, never `-A`. Never move HEAD or switch branches.
- Run all commands in the foreground. The live suite needs `temporal server start-dev --headless`, then `HELIKON_REQUIRE_TEMPORAL=1 TEMPORAL_TEST_SERVER=127.0.0.1:7233 cargo test -p paigasus-helikon-runtime-temporal --test temporal_live -- --test-threads=1`. Stop only the server that you started.

## Review Focus

1. The caller's cancel token is already cancelled when `run_streamed` starts: the stream ends with `run cancelled` and does not hang (Task 3).
2. The consumer holds the stream but does not read it: the session is still written (Task 3).
3. A start failure, for example a workflow id that is in use: `run_streamed` returns `Ok`, and the stream holds one `RunFailed` (Task 3).
4. `collect()` on a live multi-turn run: the final text, the events and the usage equal those of a run without live events (Task 4).
5. Two streamed runs at the same time on one runner: each stream holds only its own events (Task 4).

## File Structure

| File | Responsibility |
|---|---|
| `C/src/payloads.rs` | Query wire types and the page function |
| `C/src/driver.rs` | `events()` accessor |
| `C/src/workflow.rs` | Event log in the state, `live_events` query, replay test |
| `C/src/live.rs` (new) | Wait loop, poll schedule, error classes, detached task body, stream guard |
| `C/src/runner.rs` | Configuration, SDK adapter, `run` and `run_streamed` wiring |
| `C/tests/fixtures/history_tool_roundtrip.json` (new) | History from the code before this change |
| `C/tests/temporal_live.rs` | Live tests |

---

### Task 1: The `live_events` query

**Files:** Modify `C/src/{payloads,driver,workflow}.rs`, `C/tests/temporal_live.rs`. Create the history fixture.

**Interfaces:**
- Produces in `payloads.rs`:
  - `pub(crate) struct LiveEventsQuery { pub(crate) offset: u64 }`
  - `pub(crate) struct LiveEventsPage { pub(crate) events: Vec<AgentEvent>, pub(crate) has_more: bool }`; both derive `Debug, Clone, Serialize, Deserialize`
  - `pub(crate) const LIVE_EVENTS_PAGE_MAX_BYTES: usize = 1_048_576;`
  - `pub(crate) fn live_events_page(log: &[AgentEvent], offset: u64, max_bytes: usize) -> LiveEventsPage`
- Produces in `driver.rs`: `pub(crate) fn events(&self) -> &[AgentEvent]` on `DurableDriver`
- Produces in `workflow.rs`: `#[query] pub(crate) fn live_events(&self, _ctx: &WorkflowContextView, query: LiveEventsQuery) -> LiveEventsPage`; the marker is `DurableAgentWorkflow::live_events`

- [ ] **Step 1: Record the history before any code change.** Temporarily add `fetch_history(..).to_json()` to `happy_path_tool_roundtrip`, run it against the dev server and write the bytes to `C/tests/fixtures/history_tool_roundtrip.json`. Check that the file holds no host name or user name (the `identity` fields can hold both; replace the value with `test`). Remove the temporary code. Record the provenance as `CONTRIBUTING.md` → "Wire-format fixtures" says.
- [ ] **Step 2: Write the replay test** `history_without_live_events_replays` in `workflow.rs`. Use `temporalio_sdk::workflow_replayer` with `register_workflow_with_factory::<DurableAgentWorkflow, _>`, and a plan with the agent name and the tool of the fixture. Assert that the replay gives no failure. Run it: it passes on the old code. To prove that it can fail, remove the tool from the plan once, see a failure, and restore it.
- [ ] **Step 3: Write failing unit tests for `live_events_page`:**
  - `page_starts_at_the_offset`: log of 3 `TurnStarted`, offset 1 → 2 events, `has_more == false`
  - `page_past_the_end_is_empty`: offset 9 and offset `u64::MAX` → empty, `has_more == false`
  - `page_stops_before_a_terminal`: `[RunStarted, RunCompleted]`, offset 0 → 1 event, `has_more == false`; offset 1 → empty, `has_more == false`
  - `page_respects_the_byte_limit`: 3 equal events, a limit of 1.5 times one event → 1 event, `has_more == true`
  - `page_returns_one_oversized_event`: limit 1 → 1 event
- [ ] **Step 4: Implement the page function, the accessor, the state field and the query.** In `run_effects`, publish `driver.events()[published..]` through `ctx.state_mut` directly after each `driver.next_effect()`. Skip `state_mut` if there is nothing new.
- [ ] **Step 5: Write the live test** `live_query_returns_events_during_a_blocked_tool`: start a run with `BlockOnceTool`, wait for its flag file, and query by name through `UntypedQuery::new("live_events")` with `{"offset":0}`. Assert that the page has `RunStarted` and a `ToolCallItem` and no `ToolOutputItem`. In the same test, query an unknown query name and print the error. Before the worker starts, send one query and print its result.
- [ ] **Step 6: Run** `cargo test -p paigasus-helikon-runtime-temporal --lib` and the live test. Expected: PASS. **Report the two printed errors with their gRPC codes.** Task 2 uses them. If the unknown query does not give `InvalidArgument`, stop and report.
- [ ] **Step 7: Format, clippy (`-p paigasus-helikon-runtime-temporal --all-targets -- -D warnings`) and commit.**

### Task 2: The wait loop

**Files:** Create `C/src/live.rs`. Modify `C/src/lib.rs` (`mod live;`), `C/src/runner.rs` (`run_workflow`), `C/Cargo.toml` (dev feature `test-util` for tokio).

**Interfaces:**
- Consumes: `LiveEventsPage`, `LiveEventsQuery`, `DurableAgentWorkflow::live_events`.
- Produces in `live.rs`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LivePoll { pub(crate) min: Duration, pub(crate) max: Duration }
// Default: 250 ms / 2 s. LivePoll::new(min, max) applies the floor (50 ms) and max >= min.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QueryFailure {
    Ended,                 // NotFound, Rejected
    Permanent(String),     // PermissionDenied, Unauthenticated, Unimplemented, PayloadConversion
    HandlerFailed(String), // InvalidArgument
    Transient(String),     // every other error
}
pub(crate) fn classify(err: &WorkflowQueryError) -> QueryFailure;

#[async_trait]
pub(crate) trait WorkflowRun: Send + Sync {
    async fn result(&self) -> Result<DurableRunOutcome, RunError>;
    async fn cancel(&self) -> Result<(), String>;
    async fn live_events(&self, offset: u64) -> Result<LiveEventsPage, QueryFailure>;
}

pub(crate) struct LiveTail {
    pub(crate) poll: LivePoll,
    pub(crate) tx: mpsc::UnboundedSender<AgentEvent>,
    pub(crate) sent: Vec<serde_json::Value>, // serialized copy of each sent event
}

pub(crate) async fn await_run<R: WorkflowRun + ?Sized>(
    run: &R,
    cancel: &CancellationToken,
    live: Option<&mut LiveTail>,
) -> Result<DurableRunOutcome, RunError>;
```

- Produces in `runner.rs`: a private `SdkRun` that wraps the SDK workflow handle and implements `WorkflowRun`; `async fn start(..) -> Result<SdkRun, RunError>` split out of `run_workflow`. The error texts `failed to start temporal workflow: {e}` and `temporal workflow failed: {e}` stay.

- [ ] **Step 1: Write failing unit tests** with a scripted fake `WorkflowRun` and `#[tokio::test(start_paused = true)]`:
  - `classify_maps_each_error`: one assertion for each row of the spec error table
  - `poll_limits_are_applied`: `new(0, 0)` → 50 ms / 50 ms; `new(1 s, 500 ms)` → 1 s / 1 s
  - `result_wins_over_a_query_that_never_returns` and `result_wins_over_a_cancel_that_never_returns`
  - `no_live_tail_never_polls`: 0 queries after 60 s
  - `events_arrive_in_order_with_growing_offsets`: pages `[a, b]`, `[c]` → sends `a, b, c`; offsets 0, 2, 3
  - `idle_polls_back_off_and_reset`: poll times 250, 750, 1750, 3750, 5750 ms with empty pages; after an event the next delay is 250 ms
  - `has_more_polls_at_once_only_after_events`: a page with events and `has_more` → no delay; an empty page with `has_more` → normal delay
  - `three_handler_failures_stop_polling`, `a_success_resets_the_failure_count`, `permanent_and_ended_stop_at_once`, `transient_errors_never_stop`
  - `a_closed_receiver_stops_polling`: the result is still returned
  - `a_failed_cancel_is_tried_again`: fails 2 times, then succeeds → 3 calls at 0, 1 and 2 s, then no more
  - `polls_continue_after_a_cancel`
- [ ] **Step 2: Implement.** Use one `tokio::select!` with `biased;` and this order: result, cancel request, live poll. Keep the cancel RPC and the query as pinned state between iterations, so another branch never restarts them.
- [ ] **Step 3: Move `run_workflow` to `await_run(.., None)`.** `run` behavior stays, except for the cancel retry.
- [ ] **Step 4: Run** the lib tests, then the full live suite. Expected: PASS.
- [ ] **Step 5: Format, clippy, commit.**

### Task 3: The detached task and the stream

**Files:** Modify `C/src/live.rs`, `C/src/runner.rs` (visibility of helpers only).

**Interfaces:**
- Consumes: Task 2, and from `runner.rs`: `finalize`, `synthetic_terminal_event`, `append_synthetic_terminal`, `outcome_to_run_result`.
- Produces in `live.rs`:

```rust
pub(crate) struct StreamedRun {
    pub(crate) session: Arc<dyn Session>,
    pub(crate) recorder: Arc<Mutex<SessionRecorder>>,
    pub(crate) cancel: CancellationToken,
    pub(crate) failure: FailureSlot,
    pub(crate) tail: LiveTail,
}
/// Start, wait, finalize, then send the rest.
pub(crate) async fn drive<R, F>(start: F, run: StreamedRun)
where R: WorkflowRun, F: Future<Output = Result<R, RunError>> + Send;

/// The events to send after the outcome, and whether `sent` differs from the log.
pub(crate) fn remaining(sent: &[serde_json::Value], events: Vec<AgentEvent>) -> (Vec<AgentEvent>, bool);

/// Adds one RunFailed if the channel closes with no terminal event.
pub(crate) fn guarded_stream(rx: mpsc::UnboundedReceiver<AgentEvent>) -> BoxStream<'static, AgentEvent>;
```

`remaining` starts at `min(sent.len(), index of the terminal event at the end of the log, if any)`. The terminal event of the log is thus never lost, also when `sent` is too long.
The guard text is `temporal run task ended before the run finished`.

- [ ] **Step 1: Write failing unit tests** (fake run, `MemorySession`, or a session that records the order of calls):
  - `remaining_*`: a prefix, nothing sent, all non-terminal events sent, a list that differs (flag is `true`), a list longer than the log (only the terminal event)
  - `streamed_events_equal_the_outcome_events` for a result before, between and after the polls
  - `session_is_written_before_the_terminal_is_visible`
  - `session_gets_the_outcome_when_the_sent_events_differ`: the session holds each tool call once
  - end states through `collect()`: completed → `Ok`; agent failure → `RunError::Agent`; cancelled → `run cancelled`; timeout → `RunInterrupt::TimedOut.terminal_message()`; log ends with `RunCompleted` but the status is `Cancelled` → `Ok`; result error → `RunError::Other`, and the session holds only the user message
  - `start_failure_gives_one_run_failed`: exactly one terminal event, and the session holds the user message
  - `cancel_before_the_start_cancels_the_started_run`
  - `dropped_stream_still_writes_the_session` and `unread_stream_still_writes_the_session`
  - `closed_channel_without_terminal_fails_collect`; `guard_adds_nothing_after_a_terminal`
- [ ] **Step 2: Implement.** Order in `drive`: record `outcome.events`, `finalize`, set the `FailureSlot`, send. Log one warning with target `paigasus::runtime_temporal::live` if `remaining` reports a difference.
- [ ] **Step 3: Run the lib tests** (PASS), format, clippy, commit.

### Task 4: Wire `run_streamed` and the configuration

**Files:** Modify `C/src/runner.rs`, `C/tests/temporal_live.rs`.

**Interfaces:**
- Produces on `TemporalRunnerConfig` (private field `live_poll: Option<LivePoll>`, default `Some(LivePoll::default())`):
  - `pub fn with_live_poll_interval(mut self, min: Duration, max: Duration) -> Self` (also turns live delivery on again)
  - `pub fn without_live_events(mut self) -> Self`

- [ ] **Step 1: Write failing config unit tests:** the default, the floor, `max >= min`, off, and on again.
- [ ] **Step 2: Implement.** Split the part of `run_inner` before the workflow start into a helper that `run`, the buffered path and the live path share. With `live_poll: None`, `run_streamed` calls the old `run_inner` + `into_streaming` path with no change. With `Some`, it spawns `drive` with `tokio::spawn(fut.instrument(tracing::Span::current()))` and returns `RunResultStreaming::with_failure(guarded_stream(rx), failure)`.
- [ ] **Step 3: Write the live tests:**
  - `streamed_run_delivers_events_while_a_tool_blocks`: read the stream until `ToolCallItem` while the first `BlockOnceTool` call still blocks. Assert that `tool_invocations == 1` at that time.
  - `live_and_buffered_streams_are_equal`: compare the serialized events, the final text and the usage of `collect()` for both configurations
  - `streamed_crash_resume_has_no_duplicate`: the `crash_resume_mid_tool_call` setup, streamed; one `ToolCallItem` and one `ToolOutputItem`
  - `dropped_stream_still_stores_the_session`: poll the session for up to 60 s
  - `streamed_cancel_after_a_tool_call_ends_cancelled`: the last event is `RunFailed { error: "run cancelled" }`
  - `terminated_workflow_fails_the_stream`: set `workflow_id`, terminate it through the client, expect one `RunFailed`. Then a new run on the same session completes.
  - `stream_started_before_the_worker_is_live`: start the stream, wait 3 s, start the worker, and get an event while the tool blocks
  - `parallel_streams_do_not_mix`: two runs on one runner with different input text and sessions
- [ ] **Step 4: Run** the full live suite two times (PASS both times), the lib tests, format, clippy. Commit.

### Task 5: Documentation and full gates

**Files:** Modify `C/src/lib.rs`, `C/src/runner.rs` (module docs, `run_streamed` docs), `C/README.md`, `C/CHANGELOG.md`, `crates/paigasus-helikon/CHANGELOG.md`, `docs/book/src/concepts/runtimes.md`.

- [ ] **Step 1: Crate docs.** Add `# Live Events` to `lib.rs`: turn-level granularity (one-call run, parallel tools), no token deltas, poll cost and cache replay, configuration, the buffered fallback, the drop semantics with the two limits, the version table from the spec, and the double event log in worker memory. In "Upgrade Discipline and Determinism", state that a mixed fleet can give a duplicate or a gap in the stream, never in the session.
- [ ] **Step 2: Replace the "Buffered, not live" doc** of `run_streamed`. Correct the `runner.rs` text about finalize on every exit path: a panic of the detached task or a process stop can lose the write.
- [ ] **Step 3: README and book.** Add a short "Live events" section to each. The README test list also names live delivery.
- [ ] **Step 4: CHANGELOGs.** Under `## [Unreleased]` in both files, add `### Upgrade notes` with **Breaking** entries: `run_streamed` returns before the run ends; the run can write the session after a drop; a `timeout` around the call no longer limits the run (use `RunConfig::timeout`); `without_live_events()` restores the old behavior.
- [ ] **Step 5: Run the gates:** `cargo fmt --all -- --check`; workspace clippy and tests with `--all-features`; `cargo test -p` the workspace-lints package; the docs gate; `cargo build --workspace --no-default-features`; `npx markdownlint-cli2` with explicit paths; `bash scripts/check-book-sync.sh`; `mdbook build docs/book`. Some checks can fail on the local rustc 1.99.0 (trybuild snapshots, two rustdoc links in this crate). Compare each such failure with untouched `origin/main` before you call it known.
- [ ] **Step 6: Commit** the docs with the type `docs(runtime-temporal)`.
