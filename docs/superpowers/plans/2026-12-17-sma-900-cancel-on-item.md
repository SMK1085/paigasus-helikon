# SMA-900 CancelOnItem Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add `Scenario::CancelOnItem` to the stream conformance suite. The
harness cancels when the consumer receives a per-subject trigger item. A control
run proves that the trigger has a follower in its own chunk.

**Architecture:** A new branch in `assert_conforms_with` calls one helper,
`run_cancel_on_item`. The helper does a control run and a cancel run and returns
the first violation as a value. The caller compares that violation with a new
pinned table, `KNOWN_GAPS`, before it calls `fail()`. Three subjects serve the
scenario from their captured zero-argument scripts with a gate after the
trigger's chunk. Three subjects report it as uncaptured.

**Tech Stack:** Rust (edition and MSRV from the workspace), tokio, futures-util,
the internal crate `tests/provider-stream-conformance` (package
`paigasus-helikon-provider-stream-conformance`).

**Spec:** `docs/superpowers/specs/2026-12-17-sma-900-cancel-on-item-design.md`.
Read it before each task. The spec gives the order of the checks, the control
run and the cancel run step by step. This plan does not repeat them.

## Global Constraints

- Work only in the worktree `/Users/smaschek/dev/paigasus/helikon-sma-900`.
  Use absolute paths with that prefix. Never run `git checkout`, `git switch`,
  `git reset`, `git rebase` or any command that moves `HEAD` or changes the
  branch.
- Work synchronously in the foreground. Do not end a task until every command
  in it has a terminal result.
- Write all doc comments and messages in ASD-STE100 Simplified Technical
  English: short sentences, active voice, no idiom.
- Commit messages: `test(providers): SMA-900 <lowercase subject>` for code,
  `docs(plan): SMA-900 ...` for plan edits. End each message with
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Stage files by
  explicit path, never `git add -A` (the main checkout has an untracked `.env`).
- The suite is internal and never published. Do not touch any file under
  `crates/` except for the one-time mutation check in Task 4, which restores the
  file before the task ends.
- Every `tracing` macro needs a `target:` (workspace lint). This plan adds none.
- The three `UNCAPTURED` reasons are the same literal string:
  `"no captured stream gives two items from one event"`, with follow-up
  `"SMA-958"`.
- The `KNOWN_GAPS` row is exactly
  `("gemini", Scenario::CancelOnItem, KnownViolation::EventAfterCancel, "SMA-899")`.
- If a real subject gives a result that differs from the spec's "Subjects" table
  (openai/responses or bedrock fails, or gemini passes or fails with another
  violation), STOP and report. Do not pin an unexpected result.

## Review Focus

- **A gate one chunk too late.** The control run cannot see it. The gate guard
  tests in Tasks 2 and 3 must find the trigger's chunk by its bytes, not by a
  hard-coded index alone.
- **A slow CI leg.** No wait for the trigger may use `GATE_QUIESCENCE`. Task 1
  pins this with a fake whose trigger arrives after more than `GATE_QUIESCENCE`
  of silence, and the test must pass.
- **An `Err` after the trigger.** It must be `EventAfterCancel`, never an
  `InsufficientEvidence` from a generic floor. Task 1 tests it.
- **A known gap that hides a new failure.** A `KNOWN_GAPS` row must not match an
  evidence failure on the same pair. Task 1 tests it.
- **A `Finish` behind another follower.** `[trigger, Usage, Finish]` must be
  `FinishOnCancel`. Task 1 tests it.

---

### Task 1: The harness, the tables and the fake subject

**Files:**
- Modify: `tests/provider-stream-conformance/src/lib.rs` (scenario, trigger,
  trait method, violation, branch, helper, docs, `tests` module)
- Modify: `tests/provider-stream-conformance/src/declines.rs` (`KnownViolation`,
  `KNOWN_GAPS`, `UNCAPTURED` rows, `UNCAPTURED_SCENARIOS`, static tests)
- Modify: `tests/provider-stream-conformance/src/fakes.rs` (`conforming` for the
  new scenario)
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (compile-only
  arms, see Step 9)

**Interfaces:**
- Produces, in `src/lib.rs` (public):
  - `Scenario::CancelOnItem`, in `Scenario::ALL` after `CancelAfterStopReason`;
    `expects_stop_reason()` is `true`; `is_cancel_scenario()` is `true`.
  - `pub enum CancelTrigger { FirstUsage, FirstNamedToolCall }` with
    `#[derive(Debug, Clone, Copy, PartialEq, Eq)]` and
    `fn matches(self, event: &ModelEvent) -> bool`.
  - `StreamUnderTest::cancel_trigger(&self) -> Option<CancelTrigger>`, with no
    default body (each subject must decide).
  - `Violation::EventAfterCancel`.
  - `pub use declines::{KnownViolation, KNOWN_GAPS};`
- Produces, in `src/declines.rs`:
  - `pub enum KnownViolation { EventAfterCancel, FinishOnCancel }` with
    `fn matches(self, violation: &Violation) -> bool`.
  - `pub const KNOWN_GAPS: &[(&str, Scenario, KnownViolation, &str)]`.
- Produces, private in `src/lib.rs`:
  - `async fn run_cancel_on_item(subject: &impl StreamUnderTest) -> Result<(), (Violation, String)>`.
  - `assert_conforms_with` gets a fifth parameter
    `pinned_known_gaps: &[(&str, Scenario, KnownViolation, &str)]`;
    `assert_conforms` passes `KNOWN_GAPS`.

- [ ] **Step 1: Write the static table tests in `src/declines.rs`**

Add to its `tests` module, modelled on the tests that exist:
- `every_known_gap_subject_is_registered`: each `KNOWN_GAPS` subject is in
  `REGISTERED_SUBJECTS`.
- `every_known_gap_ticket_is_a_linear_id`: each ticket is `SMA-<digits>`.
- `known_gaps_name_only_cancel_on_item`: each row's scenario is
  `Scenario::CancelOnItem`.
- `no_known_gap_is_declined_or_uncaptured`: no `KNOWN_GAPS` pair is in
  `DECLINED` or `UNCAPTURED`.

Add `Scenario::CancelOnItem` to `UNCAPTURED_SCENARIOS`, and add the three
`UNCAPTURED` rows (anthropic, openai/chat, litellm) with the reason and
follow-up from Global Constraints, under one comment that says why (spec,
"Subjects").

- [ ] **Step 2: Write the harness tests in the `tests` module of `src/lib.rs`**

Extend the fake `Subject` first (Step 3 says how), then add these tests. Each
`#[should_panic(expected = ...)]` names a fragment of the message that the
implementation in Step 5 writes; keep each fragment and its message in step.

| Test | Fake set-up (fake name `"bedrock"` unless stated) | Expected |
|---|---|---|
| `cancel_on_item_conforming_passes` | conforming | passes |
| `cancel_on_item_finish_after_the_trigger_fails` | leaks `[Finish]` | panic `FinishOnCancel` |
| `cancel_on_item_finish_behind_a_usage_fails` | leaks `[Usage, Finish]` | panic `FinishOnCancel` |
| `cancel_on_item_other_item_after_the_trigger_fails` | leaks `[TokenDelta]` | panic `EventAfterCancel` |
| `cancel_on_item_err_after_the_trigger_fails` | leaks `[Err(Unavailable)]` | panic `EventAfterCancel` |
| `cancel_on_item_trigger_with_no_follower_fails` | batch has no follower | panic `no follower` |
| `cancel_on_item_matches_the_first_trigger_only` | first `Usage` with no follower, a later `Usage` with one | panic `no follower` |
| `cancel_on_item_trigger_that_never_arrives_fails` | no trigger item | panic `never arrived` |
| `cancel_on_item_slow_trigger_passes` | the trigger comes after `GATE_QUIESCENCE + 200 ms` of silence | passes |
| `cancel_on_item_stream_that_ends_at_the_gate_passes` | the control stream ends while the gate holds | passes |
| `cancel_on_item_unparked_server_fails` | `Gate::Finished` | panic `not parked` |
| `cancel_on_item_without_a_gate_fails` | `Gate::Absent` | panic `served without a gate` |
| `cancel_on_item_runs_that_differ_fail` | the second call serves another prefix | panic `different streams` |
| `cancel_on_item_without_a_trigger_fails` | `cancel_trigger()` returns `None` | panic `no trigger` |
| `cancel_on_item_trigger_without_the_scenario_fails` | fake `"openai/chat"` (uncaptured) declares `Some(FirstUsage)` | panic `stale` |
| `known_gap_that_matches_passes` | leaks `[TokenDelta]`, table row `EventAfterCancel` | passes |
| `known_gap_whose_pair_passes_fails` | conforming, table row `EventAfterCancel` | panic `stale` |
| `known_gap_with_another_violation_fails` | leaks `[Finish]`, table row `EventAfterCancel` | panic `FinishOnCancel` |
| `known_gap_does_not_excuse_missing_evidence` | no follower, table row `EventAfterCancel` | panic `no follower` |
| `known_gap_for_another_scenario_fails` | table row for `CleanStop` | panic `CancelOnItem only` |

The known-gap tests call `assert_conforms_with` with a test-only
`KNOWN_GAPS` slice. Add `Scenario::CancelOnItem` to
`scenario_all_is_exhaustive`.

- [ ] **Step 3: Extend the fake `Subject`**

- Add a field `trigger: Option<CancelTrigger>` (`Some(FirstUsage)` in
  `conforming` for names that serve the scenario) and a field
  `cancel_on_item: OnItemShape`. `OnItemShape` describes one served stream:
  the items before the trigger, the trigger, the followers in its batch, the
  items after the gate, whether the stream leaks (yields the followers after a
  cancel), a delay before the trigger, and whether the second call differs.
- Model the server like `PacedServer`: a spawned task owns the gate's
  `oneshot::Receiver` and lives on after the stream is dropped. When the gate is
  released, the task signals the stream through a second channel. So
  `release()` returns `true` in the cancel run too, as with the real server.
  `Gate::Finished` drops the receiver at once.
- A conforming stream yields the items before the trigger and the trigger. Then,
  for each follower, it stops if the token has fired. Then it waits for the gate
  signal or the token, and yields the items after the gate only after a
  release. A leaking stream yields the followers with no check.
- `conforming("openai/chat")` and `conforming("anthropic")` add the new
  `UNCAPTURED` pair; `conforming("bedrock")` serves the scenario. Add
  `Scenario::CancelOnItem` to the exhaustive matches of the fake
  (`fixture_finish_reason` → `None`, `fixture_calls` → `&[]`).

- [ ] **Step 4: Run the new tests to see them fail**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --lib -- cancel_on_item known_gap`
Expected: compile errors or failures that name the missing items. No new test
passes for the wrong reason.

- [ ] **Step 5: Implement the harness**

- `fakes::conforming`: include `Scenario::CancelOnItem` in its `cancelled`
  match, so it pushes no `Finish`.
- `floor_violation`: a `Scenario::CancelOnItem => return None` arm at the top
  of the `match`.
- `assert_conforms_with`: for `CancelOnItem`, handle `Declined` and
  `Uncaptured` as today, then call `run_cancel_on_item`. On `Err((violation,
  detail))`, look for a `KNOWN_GAPS` row for (subject, scenario). A row whose
  `KnownViolation::matches(&violation)` is true records a known gap and goes on.
  Any other `Err` calls `fail()`. An `Ok` with a row is a stale-row problem.
- After the loop, add the stale checks: a row for a subject that did not serve
  `CancelOnItem`; a row for another scenario (message contains
  `CancelOnItem only`); a subject that declared `Some(..)` from
  `cancel_trigger()` but did not serve the scenario (message contains `stale`).
  Add these to the `problems` list and to the final `assert!` text.
- `run_cancel_on_item`: the check order and both runs exactly as in the spec,
  section "The harness". Wait for the trigger with `DRAIN_TIMEOUT`, collect the
  followers with `GATE_QUIESCENCE`. Compare the two prefixes by their
  `summarise` text if `ModelEvent` and `ModelError` have no `PartialEq`. The new
  rule: `FinishOnCancel` if any follower is a `Finish`, else
  `EventAfterCancel`. Then `classify(events, CancelOnItem, true)`.
- Docs: `Violation::EventAfterCancel` (what the rule is based on, per the spec
  section "The new violation"); `CancelTrigger`; `cancel_trigger`; the
  `GATE_QUIESCENCE` and `drain` docs; the crate doc cites the SMA-900 design.

- [ ] **Step 6: Run the library tests**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --lib`
Expected: PASS, all tests, including every test that existed before.

- [ ] **Step 7: Run clippy on the crate**

Run: `cargo clippy -p paigasus-helikon-provider-stream-conformance --all-targets -- -D warnings`
Expected: no warnings.

- [ ] **Step 8: Run fmt**

Run: `cargo fmt --all`, then `cargo fmt --all -- --check`
Expected: no diff on the second run.

- [ ] **Step 9: Make `tests/conformance.rs` compile**

Add `Scenario::CancelOnItem` to every exhaustive match of the six subjects. For
anthropic, openai/chat and litellm, use their final form: `stream()` returns
`Outcome::Uncaptured("no captured stream gives two items from one event")`,
`script()` returns `None`, `cancel_trigger()` returns `None`. For
openai/responses, bedrock and gemini, use the same temporary form, with a
`// SMA-900 Task 2/3 wires this subject` comment. `cancel_trigger()` returns
`None` for all six in this task.

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance --no-run`
Expected: it compiles. The three temporary subjects fail their pinned-table
check until Tasks 2 and 3; that is expected and the reviewer must not treat it
as a defect of this task.

- [ ] **Step 10: Commit**

```bash
git add tests/provider-stream-conformance/src/lib.rs \
  tests/provider-stream-conformance/src/declines.rs \
  tests/provider-stream-conformance/src/fakes.rs \
  tests/provider-stream-conformance/tests/conformance.rs
git commit -m "test(providers): SMA-900 add the cancel-on-item scenario to the conformance harness"
```

---

### Task 2: Serve the scenario for openai/responses and bedrock

**Files:**
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (the
  `openai_responses` and `bedrock` modules; the "Adding a subject" doc)

**Interfaces:**
- Consumes: `Scenario::CancelOnItem`, `CancelTrigger::FirstUsage`,
  `StreamUnderTest::cancel_trigger` (Task 1).

- [ ] **Step 1: Write the gate guard test in each module**

```rust
/// `CancelOnItem` sends the captured zero-argument bytes with a gate directly
/// after the chunk that carries the trigger's event.
#[test]
fn cancel_on_item_script_gates_after_the_trigger_chunk() {
    let gated = script(Scenario::CancelOnItem).expect("served");
    let base = script(Scenario::ZeroArgToolCallCleanStop).expect("served");
    assert_eq!(gated.chunks, base.chunks);
    assert_eq!(gated.ending, base.ending);
    let trigger_chunk = gated
        .chunks
        .iter()
        .position(|c| contains(c, TRIGGER_EVENT))
        .expect("the trigger's event is in the script");
    assert_eq!(gated.gate_after, Some(trigger_chunk + 1));
}
```

`TRIGGER_EVENT` is `b"response.completed"` for openai/responses and the
`metadata` event-type bytes for bedrock (read the bedrock frame helper for the
exact header bytes). `contains` is a byte-window search; put one small helper
in each module or reuse one that exists.

- [ ] **Step 2: Run the guard tests to see them fail**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance cancel_on_item_script`
Expected: FAIL (`script(CancelOnItem)` returns `None`).

- [ ] **Step 3: Wire both subjects**

- `script(Scenario::CancelOnItem)`: the `ZeroArgToolCallCleanStop` chunks and
  ending, with `gate_after: Some(<trigger chunk index + 1>)`. The spec expects
  `5` for openai/responses and `6` for bedrock. The guard test decides.
- `stream()` serves it like the other scenarios; `request(CancelOnItem)` must be
  the same request as for `ZeroArgToolCallCleanStop` (check each `request`).
- `cancel_trigger()` returns `Some(CancelTrigger::FirstUsage)`.
- `encodes_stop_reason` measures the bytes, as for every scenario.
- `fixture_finish_reason(CancelOnItem)` → `None`; `fixture_calls` → `&[]`.
- A comment at the script arm says which event gives which batch, and why the
  first `Usage` is the intended item (no earlier `Usage` on this wire).

- [ ] **Step 4: Run the guard tests and the two subjects**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance cancel_on_item_script`
Expected: PASS.

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance -- openai_responses::conforms bedrock::conforms`
Expected: PASS. If either fails, STOP and report (Global Constraints).

- [ ] **Step 5: Add the gate rule to the "Adding a subject" doc**

One paragraph: a subject that serves `CancelOnItem` adds the gate guard test
above, because a gate one chunk too late passes with no test value.

- [ ] **Step 6: Commit**

```bash
git add tests/provider-stream-conformance/tests/conformance.rs
git commit -m "test(providers): SMA-900 serve cancel-on-item for openai/responses and bedrock"
```

---

### Task 3: Serve the scenario for gemini as a known gap

**Files:**
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (the `gemini`
  module)

**Interfaces:**
- Consumes: `CancelTrigger::FirstNamedToolCall`, `KNOWN_GAPS` with the gemini
  row (Task 1).

- [ ] **Step 1: Write the gate guard test**

The same test as in Task 2, Step 1. `TRIGGER_EVENT` is the bytes of the
`functionCall` key (`b"\"functionCall\""`). The spec expects
`gate_after == Some(1)`.

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance gemini::cancel_on_item_script`
Expected: FAIL.

- [ ] **Step 3: Wire the subject**

As in Task 2, Step 3, with `cancel_trigger()` →
`Some(CancelTrigger::FirstNamedToolCall)`. `request()` must give
`CancelOnItem` the same tool and tool choice as `ZeroArgToolCallCleanStop`:
change `if scenario == Scenario::ZeroArgToolCallCleanStop` to match both. The
script-arm comment says that chunk 0 gives `ToolCallDelta`, `ProviderData` and
`Usage`, and that the gemini loop has no cancel check in its batch loop
(SMA-899).

- [ ] **Step 4: Run the guard test and the subject**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance gemini::`
Expected: PASS. The subject passes because its `EventAfterCancel` matches the
`KNOWN_GAPS` row.

- [ ] **Step 5: Prove that the row is load-bearing**

Remove the gemini row from `KNOWN_GAPS` temporarily and run
`cargo test -p paigasus-helikon-provider-stream-conformance --test conformance gemini::conforms`.
Expected: FAIL with `EventAfterCancel`. Restore the row and run again: PASS.
Record both outputs in the task report.

- [ ] **Step 6: Commit**

```bash
git add tests/provider-stream-conformance/tests/conformance.rs
git commit -m "test(providers): SMA-900 serve cancel-on-item for gemini as a known gap"
```

---

### Task 4: The SMA-894 mutation check and the full gates

**Files:**
- None committed, unless a gate finds a defect.

- [ ] **Step 1: Revert the SMA-894 check temporarily**

In `crates/paigasus-helikon-providers-openai/src/backend/responses.rs`, delete
the line `if cancel.is_cancelled() { return; }` in the batch loop of `invoke`
(about line 168; find it by content).

- [ ] **Step 2: Run the subject**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance openai_responses::conforms`
Expected: FAIL with `openai/responses / CancelOnItem — FinishOnCancel`. Copy the
panic line into the task report; the PR body quotes it.

- [ ] **Step 3: Restore the file**

Run: `git checkout -- crates/paigasus-helikon-providers-openai/src/backend/responses.rs`
(this restores one file; it does not move `HEAD`), then `git status --short`.
Expected: no change under `crates/`.

- [ ] **Step 4: Run every CI gate that this change can affect**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-provider-stream-conformance
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
npx markdownlint-cli2
```

Expected: each exits 0. markdownlint prints `Linting: N files` with `N > 0`.

- [ ] **Step 5: Commit only if a gate needed a fix**

Stage the fixed files by path and commit with a `test(providers): SMA-900 ...`
message.
