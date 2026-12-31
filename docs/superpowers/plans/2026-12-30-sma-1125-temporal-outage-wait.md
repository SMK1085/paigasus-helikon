# SMA-1125 Temporal Outage Wait Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `TemporalRunner` waits for the result again after a server outage, and reports a typed `RunOutcomeUnknown` when the outage is longer than the limit.

**Architecture:** A new private module `outage.rs` holds the wait loop and the error classes. `await_run` (`live.rs`) calls the loop in place of `run.result()`, inside the same `select!`. A new `RunErrorSlot` in core lets a streamed run return the typed error from `collect`.

**Tech Stack:** Rust, tokio (paused time in tests), `temporalio-client` 1.0.0, `thiserror`, `anyhow`.

**Spec:** `docs/superpowers/specs/2026-12-30-sma-1125-temporal-outage-wait-design.md`

> **Note:** This plan describes a first version. Where it is different from the spec, the spec is correct. Examples: the probe, the cancel period, the time to the first error, and the keep-alive of the silent-server test.

## Global Constraints

- Default outage limit 5 min. Probe timeout 5 s. Pauses 1, 2, 4, 8, 10, 10, … s, multiplied by one random factor from 0.8 to 1.2 for each run. An outage closes after a wait of 10 s or more that follows a successful probe. `NotFound` ends the loop at the first `NotFound` 30 s or more after the first one. All other RPC codes are transient. Each wait uses `max_retries(3)` and `max_elapsed_time(None)`; the probe uses `no_retries()`.
- All loop logs: `target: "paigasus::runtime_temporal::live"`. The `workspace-lints` package enforces a `target:` on each tracing macro.
- Text of an ended workflow stays `temporal workflow failed: {e}`.
- `RT` = `crates/paigasus-helikon-runtime-temporal`.
- Prose in docs and comments: short, active, simple sentences (ASD-STE100). Public docs must not link to private items.
- Existing tests keep their assertions. Change only how they build their input. One exception: `a_permanent_cancel_failure_is_not_tried_again` (Task 2, Step 2).
- Each test for an endless loop has an outer `tokio::time::timeout`, so that wrong code fails and does not hang.
- No version change by hand.
- Run cargo in the foreground. Do not run git commands that move HEAD. Stage explicit paths, never `git add -A`.
- Each commit message ends with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

1. The workflow completes during the outage: the first wait after the probe returns the outcome, and the run succeeds. (Task 2)
2. The workflow is terminated during the outage: the error is `temporal workflow failed: …`, not `RunOutcomeUnknown`. (Task 2)
3. The consumer drops the stream during the outage: the session still gets the full turn after the recovery. (Task 2)
4. The cancel token fires during the outage: the request is sent again after a transient or a refused try, and the run ends as cancelled after the recovery. (Task 2)
5. An operator reads only the log or the `RunFailed` text: it contains the workflow id, also when the run id is absent. (Task 2)

---

### Task 1: `RunErrorSlot` in core

**Files:**
- Modify: `crates/paigasus-helikon-core/src/runner.rs` (beside `SessionWriteSlot`, `:335-428`; `collect` `:444`; `collect_typed` `:527`)
- Test: the same file, beside `collect_returns_a_recorded_session_write_before_the_agent_error`

**Interfaces:**
- Produces: `#[derive(Clone, Default)] pub struct RunErrorSlot`, `RunErrorSlot::new() -> Self`, `RunErrorSlot::set(&self, err: RunError)`, `RunResultStreaming::with_run_error(self, slot: RunErrorSlot) -> Self`. The crate root exports it through `pub use runner::*`.

- [ ] **Step 1: Write the failing tests**

```rust
#[derive(Debug, thiserror::Error)]
#[error("marker")]
struct Marker;

fn failed_with(err: RunError) -> RunResultStreaming {
    let slot = RunErrorSlot::new();
    slot.set(err);
    let failure = FailureSlot::new();
    failure.set(AgentError::Other(anyhow::anyhow!("agent broke")));
    RunResultStreaming::with_failure(
        Box::pin(futures_util::stream::iter(vec![AgentEvent::RunFailed { error: "text".to_owned() }])),
        failure,
    )
    .with_run_error(slot)
}
```

- `collect_returns_a_recorded_run_error_unchanged`: `failed_with(RunError::Other(anyhow::Error::new(Marker))).collect()` is `Err(RunError::Other(e))` with `e.is::<Marker>()`.
- `collect_typed_unwraps_a_recorded_run_error`: with `collect_typed::<String>()`, `Other(Marker)` gives `AgentError::Other(e)` with `e.is::<Marker>()`; `Agent(MaxTurnsExceeded(3))` gives `AgentError::MaxTurnsExceeded(3)`; `SessionWrite(Unavailable)` gives `AgentError::Session(Unavailable)`; `Timeout` gives `AgentError::Other(e)` with `e.downcast_ref::<RunError>()` matching `Timeout`.
- `a_lost_session_write_wins_over_a_run_error`: both slots set, `collect` gives `RunError::SessionWrite`.
- `a_run_error_without_run_failed_is_ignored`: slot set, stream `[assistant("hi")]`, `collect` is `Ok` with output `hi`.
- `an_empty_run_error_slot_changes_nothing`: empty slot plus a set `FailureSlot` gives `RunError::Agent`.

- [ ] **Step 2: Run them, see the compile failure**

Run: `cargo test -p paigasus-helikon-core --lib runner::`
Expected: FAIL, `RunErrorSlot` not found.

- [ ] **Step 3: Implement**

Copy the form of `SessionWriteSlot` (private tuple field, poison-tolerant lock, `pub(crate) take`, manual `Debug`). Add the private field `run_error: Option<RunErrorSlot>` to `RunResultStreaming`, `None` in both constructors. Read the slot in `collect` and `collect_typed` only inside the `RunFailed` branch, before the `FailureSlot`. Document the order: lost session write, run error, agent failure, text.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p paigasus-helikon-core && cargo clippy -p paigasus-helikon-core --all-targets --all-features -- -D warnings`
Expected: PASS.

- [ ] **Step 5: Commit** `feat(core): SMA-1125 let a runner return a typed error from collect`

---

### Task 2: The error type and the wait loop

**Files:**
- Create: `RT/src/outage.rs` (loop, classes, constants, unit tests)
- Modify: `RT/src/lib.rs` (`mod outage;`), `RT/src/error.rs` (public type), `RT/src/live.rs` (`WorkflowRun`, `await_run`, `StreamedRun`, `deliver`, `classify_cancel`, `Fake`), `RT/src/runner.rs` (`SdkRun`, `run_workflow`, `run_streamed`, `seal_events`, `into_streaming`)

**Interfaces:**
- Consumes: `RunErrorSlot`, `with_run_error` from Task 1.
- Produces, public in `error.rs`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OutcomeUnknownReason { LimitReached, NotFound, Unreadable }

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub struct RunOutcomeUnknown { /* private: workflow_id, run_id, reason, last_error: String */ }
impl RunOutcomeUnknown {
    pub(crate) fn new(ids: RunIds, reason: OutcomeUnknownReason, last_error: String) -> Self;
    pub fn workflow_id(&self) -> &str;
    pub fn run_id(&self) -> Option<&str>;
    pub fn reason(&self) -> OutcomeUnknownReason;
    pub fn from_run_error(err: &RunError) -> Option<&Self>;   // Other, and Agent(AgentError::Other)
    pub fn from_agent_error(err: &AgentError) -> Option<&Self>;
}
```

- Produces, private in `outage.rs`:

```rust
pub(crate) const DEFAULT_OUTAGE_LIMIT: Duration = Duration::from_secs(300);
#[derive(Debug, Clone)]
pub(crate) struct RunIds { pub(crate) workflow_id: String, pub(crate) run_id: Option<String> }
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WaitFailure { Ended(String), Unreadable(String), NotFound(String), Transient(String) }
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutagePolicy { pub(crate) limit: Duration, pub(crate) pause_factor: f64 }
impl OutagePolicy { pub(crate) fn new(limit: Duration) -> Self; }   // random factor, from uuid bytes; tests set 1.0
pub(crate) fn classify_result(err: &WorkflowGetResultError) -> WaitFailure;
pub(crate) fn classify_probe(err: &WorkflowInteractionError) -> WaitFailure;
pub(crate) async fn wait_result<R: WorkflowRun + ?Sized>(run: &R, policy: OutagePolicy) -> Result<DurableRunOutcome, RunError>;
```

- `WorkflowRun` becomes: `async fn result(&self, sdk_retries: bool) -> Result<DurableRunOutcome, WaitFailure>`, new `async fn probe(&self) -> Result<(), WaitFailure>`, new `fn ids(&self) -> RunIds`. `cancel` and `live_events` do not change.
- `await_run(run, cancel, outage: OutagePolicy, live)`. `StreamedRun` gets `outage: OutagePolicy` and `run_error: RunErrorSlot`. `seal_events(events, result, failure: &FailureSlot, run_error: &RunErrorSlot)`.

- [ ] **Step 1: Write the failing unit tests in `outage.rs`**

Use a small fake that implements `WorkflowRun` with scripted waits (delay plus result, then a fallback) and scripted probes (delay plus result, or a hang), and that records the time of each wait and probe. All tests use `#[tokio::test(start_paused = true)]`. Times are seconds after the first failure. The pause factor is 1.0.

| Test | Script | Assertion |
| --- | --- | --- |
| `a_short_outage_recovers` | wait fails `Transient`; probes fail 3 times, then succeed; outcome | `Ok`; probes at 0, 1, 3, 7 |
| `an_outcome_during_the_outage_arrives_at_once` | wait fails; probe ok; next wait `Ok` with no delay | `Ok` at 0 |
| `an_end_during_the_outage_keeps_its_error` | wait fails; probe ok; wait `Ended("temporal workflow failed: Workflow terminated")` | that exact text; `from_run_error` is `None` |
| `each_outage_has_its_own_limit` | two outages of 200 s, a wait of 60 s between them | `Ok` with limit 300 s |
| `the_limit_ends_a_pause` | all fail, limit 20 s | `LimitReached` at exactly 20; probes at 0, 1, 3, 7, 15 |
| `the_limit_ends_a_probe_that_hangs` | probe hangs, limit 2 s | `LimitReached` at exactly 2 |
| `refused_waits_after_good_probes_reach_the_limit` | probes ok; waits fail `Transient` after 0 s; again with 9.9 s | 0 s: end at exactly 300 and 33 probes; 9.9 s: end from 300 to 310 |
| `a_wait_of_ten_seconds_closes_the_outage` | probes ok; 40 waits fail after 10 s, then outcome | `Ok` after more than 300 s |
| `the_limit_does_not_stop_a_wait` | recovers at 4 s with limit 5 s; next wait takes 100 s | `Ok` |
| `a_short_not_found_recovers` | wait `Transient`; probes `NotFound`, then ok; outcome | `Ok` |
| `the_first_probe_hangs` | wait fails; probe hangs, then ok; outcome | `Ok`; probes at 0 and 6 |
| `not_found_ends_after_thirty_seconds` | wait and all probes `NotFound` | reason `NotFound` at 35; probes at 0, 1, 3, 7, 15, 25, 35 |
| `a_transient_error_clears_the_not_found_time` | probes: `NotFound` at 0 to 25, `Transient` at 35, `NotFound` at 45, then ok; outcome | `Ok` |
| `the_pause_factor_changes_the_pauses` | factor 1.2, all fail, limit 5 s | probes at 0, 1.2, 3.6 |
| `an_unreadable_result_ends_at_once` | wait `Unreadable` | `Unreadable`, no probe |
| `zero_limit_waits_one_time` | limit 0; one case each for `Transient`, `NotFound`, `Unreadable`, `Ended` | `LimitReached`, `NotFound`, `Unreadable`, text of today; no probe; `sdk_retries` was `true` |
| `the_largest_limit_does_not_panic` | limit `Duration::MAX`; one failure; outcome | `Ok`; `sdk_retries` was `false` |

Add `classify_maps_each_error`: `Failed`, `TimedOut` and `ContinuedAsNew` give `Ended` with the prefix `temporal workflow failed: `; `PayloadConversion` and `Other` give `Unreadable`; `NotFound` and `Rpc` with the code `NotFound` give `NotFound`; `Rpc` with each other code in `classify_cancel_maps_each_code` gives `Transient`. Check `classify_probe` with the same codes. Add `new_policies_have_a_factor_in_range`: 100 policies, each factor from 0.8 to 1.2, not all equal.

- [ ] **Step 2: Write the failing tests in `error.rs`, `runner.rs`, `live.rs`**

- `error.rs`: the text is exactly `the outcome of the temporal run is unknown; workflow w, run r: boom`, and `the outcome of the temporal run is unknown; workflow w: boom` with no run id. Both helpers find the type inside `RunError::Other` and `AgentError::Other`, and return `None` for `RunError::Cancelled` and for another `anyhow` error. `from_run_error` also finds it inside `RunError::Agent(AgentError::Other(..))`.
- `runner.rs`: `into_streaming(vec![], Err(unknown))` collects as `RunError::Other`, `from_run_error` finds the type, and the text does not contain `agent failed`. `collect_typed::<String>()` gives an error that `from_agent_error` finds. T3, T4 and T5 stay.
- `live.rs`, with a `Fake` that can script result failures and probes:
  - `an_outage_does_not_change_the_stream_or_the_session`: a transient failure at 400 ms, then the outcome. Stream equals `full_log()`, session equals `FULL_SESSION`.
  - `an_unknown_outcome_collects_the_typed_error`: limit 2 s. `from_run_error` finds it, one `RunFailed`, session is `["user"]`.
  - `a_stream_dropped_in_an_outage_still_writes_the_session`: session equals `FULL_SESSION`.
  - `a_cancel_before_an_outage_is_sent_one_time`: one call and one id.
  - `a_cancel_during_an_outage_is_tried_again`: one `Permanent` and one `Transient` cancel failure, then success; one id; the run ends `Cancelled`.
  - Replace `a_permanent_cancel_failure_is_not_tried_again` with `permanent_cancel_failures_stop_after_thirty_seconds`: each reply is `Permanent`, the result comes at 60 s; requests at 0, 1, … 30 s and none later; the wait continues to the result. Add `a_transient_failure_clears_the_permanent_time`: `Permanent` for 20 s, one `Transient`, then `Permanent` for 20 s, then success at 41 s.
  - `a_query_in_progress_survives_an_outage`: a `Reply::Slow` page that starts before the failure arrives, and the offsets show no second query for it.

- [ ] **Step 3: Run them, see the failure**

Run: `cargo test -p paigasus-helikon-runtime-temporal --lib`
Expected: FAIL to compile.

- [ ] **Step 4: Implement the loop**

```text
if limit is zero: one result(true); map its failure (Transient -> LimitReached); return
outage = None            // { started, pause: Option<Duration>, not_found_since, failures, warned }
loop:
  wait_started = now
  failure = match result(false): Ok -> return; Ended -> return Other(text); Unreadable -> return; other -> it
  if outage is open and now - wait_started >= 10 s: close it
  open an outage if none is open
  loop:                                            // recovery
    note(failure)                                  // logs; not_found_since: set on NotFound, cleared on Transient
    if failure is NotFound and not_found_since is 30 s or more ago: return NotFound
    if elapsed >= limit: return LimitReached
    timeout(limit - elapsed, { sleep(pause) unless this is the first probe; probe with a 5 s timeout })
       limit timeout -> return LimitReached
       Ok -> break to the wait
       Err -> failure = it                         // a probe timeout is Transient
```

The pause grows with each probe of the outage: none, 1, 2, 4, 8, 10 s. Multiply each pause by `pause_factor`. Log levels, the `info` line at the first successful probe and the warning at the fifth outage are in the spec, section "Logs". Each warning has the fields `workflow_id`, `run_id` and `error`.

`send_cancel` keeps its 1 s pause and its log levels. It stops only at a `Permanent` failure that comes 30 s or more after the first one in sequence.

- [ ] **Step 5: Implement the SDK side in `runner.rs`**

- `SdkRun::result(sdk_retries)`: `WorkflowGetResultOptions` with `RetryOptions::builder().max_retries(3).max_elapsed_time(None)` when `sdk_retries` is `false`, default options when `true`.
- `SdkRun::probe`: `handle.fetch_history(..)` with `skip_archival(true)`, `wait_new_event(false)`, `HistoryEventFilterType::CloseEvent`, `no_retries()`, then `.into_events()`. The 5 s `tokio::time::timeout` is in `wait_result`, so the fake also gets it.
- `SdkRun::ids`: from `handle.info()`.
- `seal_events`: put `RunError::Other` in `run_error`. `Agent` goes to `failure`, as today. `into_streaming` and `run_streamed` attach the slot with `with_run_error`.
- Pass `OutagePolicy::new(DEFAULT_OUTAGE_LIMIT)` at both `await_run` call paths. Task 3 makes it configurable.

- [ ] **Step 6: Run the tests**

Run: `cargo fmt --all && cargo test -p paigasus-helikon-runtime-temporal --lib && cargo clippy -p paigasus-helikon-runtime-temporal --all-targets --all-features -- -D warnings && cargo test -p workspace-lints`
Expected: PASS. If the lint package has another name, find it with `cargo metadata`.

- [ ] **Step 7: Commit** `fix(runtime-temporal): SMA-1125 wait for the result again after a server outage`

---

### Task 3: The limit option and the SDK tests

**Files:**
- Modify: `RT/src/runner.rs` (`TemporalRunnerConfig`, both `await_run` paths, tests), `RT/Cargo.toml` and the root `Cargo.toml` (`prost` dev-dependency)

**Interfaces:**
- Consumes: `DEFAULT_OUTAGE_LIMIT`, `wait_result`, `SdkRun` from Task 2.
- Produces: `TemporalRunnerConfig::with_outage_limit(mut self, limit: Duration) -> Self`, private field `outage_limit: Duration`.

- [ ] **Step 1: Write the failing tests**

- `the_outage_limit_has_a_default_and_is_stored`: `new("q")` has 300 s, `with_outage_limit(Duration::from_secs(7))` has 7 s.
- SDK tests with `CallbackBasedGrpcService` as `ConnectionOptions::service_override` and `dns_load_balancing(None)`. The callback also answers `GetSystemInfo` and `StartWorkflowExecution` (with a run id). An empty body is a valid default response. Decode requests with `prost::Message`: add `prost` as a dev-dependency, with the version in `Cargo.lock`.
  - `the_probe_reads_the_close_event_without_a_wait`: the request has the started run id, `wait_new_event == false`, the `CloseEvent` filter and `skip_archival == true`.
  - `refused_long_polls_reach_the_limit`: `GetWorkflowExecutionHistory` with `wait_new_event` gives `ResourceExhausted`, without it an empty page. With a limit of 2 s in real time, `Runner::run` ends with `LimitReached` in less than 10 s. With the default SDK retries in the wait, it takes more than 10 s and fails this test.
  - `limit_zero_keeps_the_sdk_retries`: the first long poll gives `Unavailable`, the second gives a close event of a completed workflow, limit zero. The run is `Ok`.
  - `the_limit_is_used_by_each_run_path`: a server that gives `Unavailable` for each history request, limit 1 s, for `run`, `run_streamed`, and `run_streamed` with `without_live_events()`. Each gives `LimitReached` in less than 6 s.

- [ ] **Step 2: Run them, see the failure**

Run: `cargo test -p paigasus-helikon-runtime-temporal --lib runner::`
Expected: FAIL, `with_outage_limit` not found.

- [ ] **Step 3: Implement `with_outage_limit`**

Its doc comment states: the default, that the limit applies to one outage, that it starts at the first error, that zero turns the loop off, and that `run` can return later than `RunConfig::timeout`.

- [ ] **Step 4: Prove the regression test**

Change `SdkRun::result` for a moment so that it always uses the default SDK retries. `refused_long_polls_reach_the_limit` must fail. Restore the code, and the test must pass. Put both outputs in the report.

- [ ] **Step 5: Run** the commands of Task 2, Step 6. Expected: PASS.

- [ ] **Step 6: Commit** `feat(runtime-temporal): SMA-1125 make the outage limit configurable`

---

### Task 4: Live tests with a TCP proxy

**Files:**
- Modify: `RT/tests/temporal_live.rs`

**Interfaces:**
- Consumes: `with_outage_limit`, `RunOutcomeUnknown`, `OutcomeUnknownReason`; the helpers `gate`, `connect`, `tool_agent`, `block_once_tool`, `stream_worker`, `start_stream`, `in_session`, `drain`.
- Produces: a test struct `Proxy` with `start(target: &str) -> Proxy`, `addr() -> String`, `cut()` (close all connections, refuse new ones), `freeze()` (keep connections, stop the data), `restore()`. `restore` listens on the same port.

- [ ] **Step 1: Write the tests**

The worker connects directly, the runner through the proxy. `BlockOnceTool` with a tool timeout of 20 s keeps the run open during the outage.

- `run_survives_an_outage` and `streamed_run_survives_an_outage`: wait for the flag file, sleep until 12 s after the run started, `cut()`, 3 s, `restore()`. The run is `Ok` with the final text. The session holds the user message, the tool call, the tool result and the reply. The stream has one terminal event and no duplicate tool call.
- `run_survives_a_silent_server`: `freeze()` for 8 s, client with `ClientKeepAliveOptions` interval 1 s and timeout 1 s. Then as above.
- `a_long_outage_gives_the_ids_of_a_running_workflow`: limit 2 s, `cut()` and no restore. `from_run_error` finds the error, the reason is `LimitReached`, and the workflow id equals the configured id. A direct client describes the workflow with these two ids, and its status is running. The session has one event. Terminate the workflow at the end.

- [ ] **Step 2: Prove them against the old behavior**

Start a private server: `temporal server start-dev --headless --ip 127.0.0.1 --port 17233`. Set `with_outage_limit(Duration::ZERO)` in the two `*_survives_an_outage` tests for a moment. Both must fail with `transport error`. Restore them.

Run: `HELIKON_REQUIRE_TEMPORAL=1 TEMPORAL_TEST_SERVER=127.0.0.1:17233 cargo test -p paigasus-helikon-runtime-temporal --test temporal_live -- --test-threads=1`
Expected: the full suite passes with the restored tests.

- [ ] **Step 3: Add the host name case**

`run_survives_an_outage_through_a_host_name`: as `run_survives_an_outage`, with the client target `localhost.:<port>`. The SDK should then use its load-balanced channel (`dns.rs:51-55` in the SDK source). Confirm this in the source and with a debug log of the test run. The proxy must listen on each address that the name resolves to. If this cannot work in CI, do the check one time by hand with the host name of the machine, do not commit the test, and report it. Stop the private server by its process id.

- [ ] **Step 4: Commit** `test(runtime-temporal): SMA-1125 cover server outages with a proxy`

---

### Task 5: Documentation

**Files:**
- Modify: `RT/src/lib.rs`, `RT/src/runner.rs` (module docs and `run_streamed` docs), `RT/README.md`, `RT/CHANGELOG.md` (`[Unreleased]`, "Upgrade notes"), `docs/book/src/concepts/runtimes.md`

- [ ] **Step 1: Write the crate docs section `# Server Outages`** after "Live Events". It states:
  - the runner waits again; the limit, its default, its start and `with_outage_limit`;
  - what `run`, `collect`, `collect_typed` and the raw stream give at the limit, with a `no_run` example that calls `from_run_error` and reads the ids;
  - do not start a new run before you examine the workflow, because the tools can run twice;
  - the session then holds only the user message, and the workflow is not cancelled;
  - a cancel and `RunConfig::timeout` do not shorten the wait;
  - a silent server gives the first error after up to 45 s, or 70 s without keep-alive;
  - the recommendation of `ConnectionOptions::connect_timeout`: without it, the probes can wait for an old connect attempt;
  - a role with no permission to read the history gets its error at the limit, not at once.

- [ ] **Step 2: Correct the old text**: "When live delivery fails" in `lib.rs` (a wait that fails while the workflow runs), the paragraph about the empty slot in the `run_streamed` docs, and the text that a permanent answer stops the cancel requests (`lib.rs`, README, `runtimes.md`): they now stop after 30 s of such answers.

- [ ] **Step 3: Add short versions** to the README and `runtimes.md`, and these upgrade notes: an HTTP host holds its session lock for the longer wait, and the `RunFailed` text for clients now holds the ids; `run` can wait more than 5 minutes longer during an outage, and an outer timeout then loses the session write and the ids; `with_outage_limit(Duration::ZERO)` restores one wait.

- [ ] **Step 4: Run**

Run: `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-runtime-temporal -p paigasus-helikon-core --all-features --no-deps && cargo test --doc -p paigasus-helikon-runtime-temporal && bash scripts/check-book-sync.sh`
Expected: PASS.

- [ ] **Step 5: Commit** `docs(runtime-temporal): SMA-1125 document server outages`

---

### Final gate

- [ ] `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`, and the live suite of Task 4.
