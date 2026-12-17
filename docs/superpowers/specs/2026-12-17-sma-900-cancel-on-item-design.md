# SMA-900: a consumer-side cancel mode for the stream conformance suite

Linear: [SMA-900](https://linear.app/smaschek/issue/SMA-900/add-a-consumer-side-cancel-mode-to-the-stream-conformance-suite).
Related: SMA-894 (the bug that this mode must find), SMA-899 (the LiteLLM and
Gemini fix, in Backlog).

## Intent

The stream conformance suite (`tests/provider-stream-conformance`) cancels only
at a wire gate. The paced server holds back the next chunk, the stream falls
quiet, and the harness fires the token while the provider loop waits for the
next chunk. A wire gate cannot fall between two items that one upstream event
gives. So the suite cannot see this bug class: the provider loop yields a batch
of items from one event, the consumer cancels after the first item, and the loop
yields the rest of the batch.

SMA-894 found this bug in the OpenAI Responses loop. `response.completed` gives
`Usage` and then `Finish`, and a cancel after `Usage` still gave `Finish`. The
OpenAI crate tests cover that one loop. No shared test guards all providers.

This change adds a mode that cancels when the consumer receives a given item. It
tests every subject that serves a captured wire with such a batch: today that is
openai/responses, bedrock and gemini. The other three subjects have a batch in
their loops, but no capture gives one. They stay untested in this suite until a
capture exists (see "Subjects").

## Goals

- A new scenario, `Scenario::CancelOnItem`, that cancels when the consumer
  receives a trigger item that the subject chooses.
- Proof, in every run, that the trigger item has a follower that arrives while
  the server holds back every chunk after the trigger's chunk. A guard test for
  each served subject pins the gate directly after the trigger's chunk, so that
  follower comes from the trigger's own chunk. Without this proof the scenario
  can pass with no test value.
- A new rule for this scenario: no stream item of any kind after the trigger.
- Each subject runs the scenario, or records why it does not, in the pinned
  tables.
- The scenario finds the SMA-894 bug when the fix is reverted.

## Non-goals

- No fix of the LiteLLM and Gemini loops. That is SMA-899 (decided by Sven,
  2026-12-17, option A). This change records the Gemini gap in a pinned table.
- No new capture. A LiteLLM or OpenAI Chat capture with a batch needs a live
  proxy or API run. That is follow-up work.
- No new rule for the two wire-gate scenarios (`CancelMidGeneration` and
  `CancelAfterStopReason`). The "nothing after the cancel" rule applies to
  `CancelOnItem` only. Applying it to the wire-gate scenarios is a separate
  change.
- No change to the core contract text in `core/src/model.rs` (see "The new
  rule").
- No change to `DECLINED` rows that exist. The openai/responses decline of
  `CancelAfterStopReason` stays: its reason ("stop reason and Finish are the same
  event") is still true for a wire gate.
- No hand-authored wire body that has no capture.
- No change to a published crate. The suite crate is internal and never
  published.

## Anti-goals

- A scenario that passes because the trigger is the last item of its batch, or
  because the gate is one chunk too late. The control run and the gate guard
  tests exist to prevent this.
- A pinned known gap that stays after its fix lands. The known-gap check runs in
  both directions.
- A pinned known gap that excuses a different failure. A row names one contract
  violation, and only that violation matches.
- A flaky result. The cancel run must not depend on timing. All six loops use a
  `biased` select with the cancel arm first, so a token that has fired wins on
  the next poll. No wait for the trigger uses the short quiescence window.

## Constraints

- The provenance rule for wire fixtures (`CONTRIBUTING.md`, "Wire-format
  fixtures") applies. A wire shape with no capture goes into `UNCAPTURED`, not
  into an invented body.
- The SMA-533 design (section 6.1) proposed a cancel on a named event for all
  subjects. The suite rejected it, because Anthropic gives `Usage` from
  `message_start` (`src/lib.rs`, the `GATE_QUIESCENCE` doc). So the trigger is
  chosen per subject.
- The pinned tables are checked in both directions (`pinned_problems`). The new
  table follows the same rule.
- `fail()` panics (`src/lib.rs`, `fn fail`). Every check in
  `assert_conforms_with` calls it. A known gap needs a violation as a value, not
  as a panic (see "The harness").

## Approaches

1. **A new scenario with a control run (chosen by Sven, 2026-12-17).** Add
   `Scenario::CancelOnItem`. The subject declares the trigger and serves a gated
   script. The harness does a control run that proves that a follower exists,
   then a cancel run. The existing decline machinery applies with no change.
2. **The same scenario with no control run.** This is simpler and faster. But a
   bad trigger choice makes the test vacuous with no warning. The suite was
   designed against this failure (its floors and its `server_was_parked`
   evidence).
3. **A separate pass outside the scenario loop.** This does not touch the
   `match` arms of each subject. But it needs a second decline mechanism, and the
   acceptance criteria ask for "as the suite does for other scenarios".

For the subjects that the new scenario finds red, three options were weighed:
pin them as known gaps (A, chosen), fix SMA-899 in this PR (B), or do SMA-899
first (C). Option A keeps this PR test-only, with no provider release.

## Design

### The scenario

Add `Scenario::CancelOnItem` to `Scenario` and to `Scenario::ALL`, after
`CancelAfterStopReason`.

- `expects_stop_reason()` returns `true`. This is a rule for the fixture: every
  served wire is a complete turn that encodes a stop reason. With
  `cancelled = true`, `classify` does not run assertions 3 and 4, so the value
  does not change the classification. In the gemini wire the stop reason is in a
  chunk after the gate, so a `Finish` cannot be in the trigger batch there.
- `is_cancel_scenario()` returns `true` for it, so `classify` gets
  `cancelled = true`. Assertion 3 (`MissingFinish`) is then off, and assertion
  5 (`FinishOnCancel`) is on.
- The branch checks that `fixture_finish_reason(CancelOnItem)` is `None`, and
  fails with `InsufficientEvidence` if it is not.
- `UNCAPTURED_SCENARIOS` in `src/declines.rs` gets `CancelOnItem`.

### The trigger

Add a type and a trait method:

```rust
/// The item on whose receipt `CancelOnItem` fires the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelTrigger {
    /// The first `ModelEvent::Usage`.
    FirstUsage,
    /// The first `ModelEvent::ToolCallDelta` whose `name` is `Some`.
    FirstNamedToolCall,
}

trait StreamUnderTest {
    // ...
    /// The trigger for `CancelOnItem`. `None` when the subject does not serve
    /// the scenario.
    fn cancel_trigger(&self) -> Option<CancelTrigger>;
}
```

An enum, not a closure, so that the failure output can print the trigger and a
reviewer can read it in the subject's code. Add a variant only when a subject
needs it. The two variants above cover the three served subjects.

The trigger matches the **first** item of its kind in the stream. A subject must
choose a trigger whose first match is the item it means. Anthropic is the
example of the trap: its first `Usage` comes from `message_start`, not from a
batch.

- A subject that serves `CancelOnItem` and returns `None` fails with
  `InsufficientEvidence`.
- A subject that returns `Some(..)` but does not serve `CancelOnItem` (declined
  or uncaptured) fails as stale, as for `END_OF_BODY_TERMINATION`.

### The script

Each served subject serves its **captured** `ZeroArgToolCallCleanStop` script,
with a gate directly after the chunk that carries the trigger's upstream event:
`gate_after` is the count of chunks up to and including that chunk. The chunks
are the same as in `ZeroArgToolCallCleanStop`; only `gate_after` differs. The
request is the same as for `ZeroArgToolCallCleanStop`, so it offers the same
tool (gemini's `request()` adds tools only for named scenarios; add
`CancelOnItem` there).

A gate after the trigger's chunk is what lets the control run prove that the
follower comes from the same chunk: every later chunk is held back.

**The gate guard test.** For each served subject, add a test in
`tests/conformance.rs`, modelled on
`error_after_terminal_event_script_cuts_after_the_turn`. It asserts that the
`CancelOnItem` chunks equal the `ZeroArgToolCallCleanStop` chunks, and that
`gate_after` is the index of the trigger's chunk plus one. The test finds the
trigger's chunk by its bytes (for example, the chunk that contains
`response.completed`). Add the rule to the "Adding a subject" doc at the top of
`tests/conformance.rs`.

### The harness

`assert_conforms_with` handles `CancelOnItem` in its own branch. The branch
calls one helper:

```rust
async fn run_cancel_on_item(subject: &impl StreamUnderTest)
    -> Result<CancelOnItemPass, (Violation, String)>;
```

The helper calls no `fail()`. It returns the first violation with its detail
text. The caller then compares the violation with `KNOWN_GAPS` (below), and
calls `fail()` only when no row matches. `Declined` and `Uncaptured` outcomes
are handled as for every other scenario, before the helper runs its checks.

The helper calls `subject.stream(CancelOnItem, token)` two times, with a new
token each time. `DRAIN_TIMEOUT` applies to each run separately.

**Order of the checks.** The first failing check returns:

1. The stop-reason declaration (as for every scenario).
2. `cancel_trigger()` is `Some`.
3. `fixture_finish_reason(CancelOnItem)` is `None`.
4. The control run, below. Each run checks that a gate is present.
5. The cancel run, below, up to the release of the gate.
6. The new rule.
7. `classify(events, CancelOnItem, true)` on the full event list.

`floor_violation` gets a `CancelOnItem` arm that **returns `None` early**, so
that no generic floor (for example the one that requires no `Err`) reports an
`Err` after the trigger as `InsufficientEvidence`. The helper does not call
`floor_violation`; the arm exists so that the compiler forces a decision for
every later scenario.

**Control run.** The harness does not cancel.

1. Read items until the trigger arrives, under `DRAIN_TIMEOUT`. The trigger's
   chunk is before the gate, so a correct script always delivers it. If the
   stream ends before the trigger, fail with `InsufficientEvidence` ("the
   trigger item never arrived").
2. Record the items before the trigger.
3. Continue to read until the stream falls quiet for `GATE_QUIESCENCE`, or ends.
   Count the items that arrive after the trigger. The gate still holds, so these
   items come from the trigger's chunk. The followers of one batch are yielded
   with no network wait between them, so an early end of the quiet window cannot
   cut them off.
4. If the count is zero, fail with `InsufficientEvidence` ("the trigger item has
   no follower in its chunk, so a cancel on it withholds nothing").
5. Release the gate. If `release()` returns `false`, the server was not parked,
   so the gate withheld nothing: fail with `InsufficientEvidence`. A stream that
   ended by itself in step 3 is not a failure. Some loops return at an in-band
   terminal event (for example litellm and gemini at `[DONE]`) while the gate
   still holds.
6. Drain the stream to its end. The control run does not classify these items.
   Its only job is the evidence.

**Cancel run.**

1. Read items until the trigger arrives, under `DRAIN_TIMEOUT`. Fire the token
   directly, before the next poll. If the trigger never arrives, fail as in the
   control run.
2. The items before the trigger must equal the items that the control run
   recorded. If not, fail with `InsufficientEvidence` ("the two runs served
   different streams").
3. Drain the stream to its end, under `DRAIN_TIMEOUT`. The gate still holds.
4. Release the gate. If `release()` returns `false`, fail with
   `InsufficientEvidence`, as the wire-gate scenarios do.

**The new rule.** If any item follows the trigger in the cancel run, the result
is `FinishOnCancel` when **any** follower is a `Finish`, and the new
`EventAfterCancel` otherwise. So a stream `[trigger, Usage, Finish]` gives
`FinishOnCancel`, as `classify` would name it.

### The new violation

```rust
/// An item came after the trigger item in `CancelOnItem`. A `Finish` among the
/// followers gives the more specific `FinishOnCancel` instead.
EventAfterCancel,
```

The rule covers `Ok` and `Err` items. It is stricter than the core contract
text. The contract (`core/src/model.rs`, the `invoke` doc) forbids `Finish` on a
cancel and says that the stream ends when the token fires. It does not name
other items. The rule follows the SMA-894 decision: its tests assert
`s.next().await.is_none()` after the cancel, and its design says "no stream item
after a cancel". The doc of `EventAfterCancel` says this, as the doc of
`NoFinishAtTerminalEvent` says what its rule is based on. Whether the core
contract text should say it is a question for SMA-899, not for this change.

### The new pinned table: `KNOWN_GAPS`

In `src/declines.rs`:

```rust
/// The contract violations that a `KNOWN_GAPS` row can name.
pub enum KnownViolation { EventAfterCancel, FinishOnCancel }

/// Every (subject, scenario) pair that is expected to FAIL, with the exact
/// violation and the ticket that fixes it.
pub const KNOWN_GAPS: &[(&str, Scenario, KnownViolation, &str)] = &[
    ("gemini", Scenario::CancelOnItem, KnownViolation::EventAfterCancel, "SMA-899"),
];
```

`KnownViolation` names only contract violations. So a row can never excuse
`InsufficientEvidence`, `Timeout` or `StopReasonDeclarationMismatch`.

The rules:

- A pair with a row must fail with exactly the named violation. Then the suite
  records it as a known gap and goes on to the next scenario.
- A pair with a row that passes fails the suite: "the row is stale; remove it".
  So the SMA-899 PR must remove the row. If SMA-899 merges before this change,
  the builder removes the row here.
- A pair with a row that fails with a different violation (an evidence failure
  included) fails the suite with that violation.
- A row for a subject that did not serve the scenario is stale, as for
  `END_OF_BODY_TERMINATION`.
- The table applies to `CancelOnItem` only. A row for another scenario fails the
  suite. This keeps the table from becoming a general way to silence a failure.
- Static tests, as `src/declines.rs` has for the other tables: each row names a
  registered subject, has a ticket of the form `SMA-<n>`, and does not overlap
  `DECLINED` or `UNCAPTURED`.

A known gap is silent on a green run: libtest captures the output of a passing
test. The table and its ticket are the record.

### Subjects

| Subject | Outcome | Trigger | Wire (captured) | `gate_after` | Followers in the same chunk |
|---|---|---|---|---|---|
| openai/responses | Served, must pass | `FirstUsage` | `ZeroArgToolCallCleanStop` | after `response.completed` | `Finish` |
| bedrock | Served, must pass | `FirstUsage` | `ZeroArgToolCallCleanStop` | after `metadata` | `Finish` |
| gemini | Served, `KNOWN_GAPS` row (SMA-899) | `FirstNamedToolCall` | `ZeroArgToolCallCleanStop` | after chunk 0 | `ProviderData`, `Usage` |
| anthropic | `UNCAPTURED` | none | none | none | none |
| openai/chat | `UNCAPTURED` | none | none | none | none |
| litellm | `UNCAPTURED` | none | none | none | none |

The challenger checked the first three rows against the code. The builder
confirms each `gate_after` value in the guard tests.

**If the observed result differs from this table, the builder stops and reports
to Sven.** Examples: bedrock or openai/responses fails, or gemini fails with
another violation or passes. The builder does not pin an unexpected result.

Why the last three are `UNCAPTURED`: each loop can give a batch of two or more
items, but no captured wire gives one. The examples below are not a complete
list.

- anthropic: a tool block that closes with no delta; `message_stop` with
  unclosed blocks; the synthesized-output path at `message_stop` (SMA-865),
  which gives a `TokenDelta` and then `Finish`.
- openai/chat and litellm: a chunk with both content and usage; two
  `tool_calls` entries in one array; text and reasoning in one chunk; a tool
  call with no `arguments` fragment (`finish()` then gives the name and
  `Finish`).

Each of the three rows names SMA-958 (filed 2026-12-17), the ticket for the
missing captures. Anthropic is `UNCAPTURED`, not `DECLINED`, because the
SMA-865 synthesized-output path is real (decided by Sven at Gate 1,
2026-12-17).

**What this leaves untested.** litellm has the SMA-899 gap, but no capture
gives it a batch. So this suite gives no signal for the litellm half of
SMA-899. The SMA-899 fix needs crate-level tests like the SMA-894 tests for
litellm. That is an acceptance criterion for SMA-899.

### Finds SMA-894 when reverted

The cancel check in the Responses batch loop is
`if cancel.is_cancelled() { return; }` at
`crates/paigasus-helikon-providers-openai/src/backend/responses.rs:168`. With that
line removed, the cancel run for openai/responses gets `Finish` after `Usage`,
and the suite reports `FinishOnCancel`.

The implementation proves this one time by a mutation check: remove the line,
run the suite, see `FinishOnCancel` for openai/responses, and restore the line.
The PR records the output. The gemini `KNOWN_GAPS` row is the committed proof
that the harness finds an in-batch leak through real HTTP and a production
loop.

### Harness unit tests

The `tests` module of `src/lib.rs` has an in-memory fake subject. It must be
extended (see "Files"): today its cancel stream ends only when the token fires,
releasing its gate does nothing, and it yields all items with no cancel check
between them. The extended fake can express "the stream stops at the cancel"
and "the stream yields the rest of the batch". `fakes::conforming` must not push
a `Finish` for `CancelOnItem`, and the conforming fake subject reports the new
`UNCAPTURED` rows as needed.

Tests:

- a trigger with a follower, and a stream that stops at the cancel: passes;
- a `Finish` among the followers: `FinishOnCancel`;
- `[trigger, Usage, Finish]`: `FinishOnCancel`;
- another `Ok` item after the trigger: `EventAfterCancel`;
- an `Err` after the trigger: `EventAfterCancel`;
- a trigger with no follower in the control run: `InsufficientEvidence`;
- first-match semantics: a first `Usage` with no follower and a later `Usage`
  with one: `InsufficientEvidence`;
- a trigger that never arrives: `InsufficientEvidence`;
- a control run whose stream ends while the gate holds: passes;
- a control run or a cancel run whose server was not parked:
  `InsufficientEvidence`;
- a missing gate in either run: `InsufficientEvidence`;
- two runs that serve different prefixes: `InsufficientEvidence`;
- a served `CancelOnItem` with no trigger: `InsufficientEvidence`;
- a trigger declared by a subject that does not serve the scenario: stale;
- a `KNOWN_GAPS` row that matches: passes;
- a `KNOWN_GAPS` row whose pair passes: fails as stale;
- a `KNOWN_GAPS` row whose pair fails with another violation: fails;
- a `KNOWN_GAPS` row for another scenario: fails.

### Docs

- The crate doc at the top of `src/lib.rs` cites this design, as it cites the
  SMA-567 and SMA-895 designs.
- The `drain` doc and the `GATE_QUIESCENCE` doc say: `CancelOnItem` cancels on
  receipt, not on silence; the wait for its trigger uses `DRAIN_TIMEOUT`; and
  its control run still uses silence, only to count the followers.
- The "Adding a subject" doc in `tests/conformance.rs` gets the gate rule.
- No mdBook or crate README edit. The suite crate is internal and is not in the
  book's crate roster. This is a conscious call.

### Files

- `tests/provider-stream-conformance/src/lib.rs`: scenario, trigger, trait
  method, branch, helper, violation, docs, unit tests, fake subject.
- `tests/provider-stream-conformance/src/check.rs`: no change expected.
- `tests/provider-stream-conformance/src/declines.rs`: `KNOWN_GAPS`,
  `KnownViolation`, `UNCAPTURED` rows, `UNCAPTURED_SCENARIOS`, static tests.
- `tests/provider-stream-conformance/src/fakes.rs`: `conforming` for the new
  scenario.
- `tests/provider-stream-conformance/tests/conformance.rs`: six subjects (trigger,
  script arm, request), three gate guard tests, the "Adding a subject" doc.

### Commit type

`test(providers): SMA-900 ...`. The change touches only the internal suite
crate and docs, so release-plz bumps no published crate.

## Spec challenge (Stage 2)

Verdict: APPROVE WITH CHANGES. No blocker. Folded in:

- MAJOR: the known-gap check needs a violation as a value. A helper now returns
  a `Result`, and the spec gives the order of the checks. The floor arm returns
  early.
- MAJOR: a gate one chunk too late passed with no test value. A guard test for
  each served subject now pins `gate_after`.
- MAJOR: control step 4 failed a loop that ends at an in-band terminal event. The
  control evidence is now `release()`, as in the cancel run.
- MAJOR: the wait for the trigger used the short quiescence window. It now uses
  `DRAIN_TIMEOUT`.
- MAJOR: the Intent claimed that litellm was tested. The Intent now says what is
  untested, and SMA-899 gets a criterion for crate-level litellm tests.
- MINOR: the served scripts are now the captured zero-argument scripts.
- MINOR: any `Finish` among the followers gives `FinishOnCancel`.
- MINOR: `KnownViolation` names contract violations only; static tests for the
  table; `UNCAPTURED_SCENARIOS`.
- MINOR: the fake subject must be extended; more unit tests; the two runs are
  compared; the `fixture_finish_reason` rule is checked; the
  `expects_stop_reason` reason is corrected; gemini's request offers the tool; a
  trigger without a served scenario is stale; the "report" claim is removed; the
  `UNCAPTURED` reasons are not a complete list; the SMA-533 citation and the
  "earlier chunk" sentence are corrected; the docs plan is complete.
- QUESTION (contract or fidelity rule): answered in "The new violation". It is
  stricter than the contract text and follows SMA-894. No core doc change here.
- QUESTION (`DRAIN_TIMEOUT` scope): each run.
- QUESTION (SMA-899 merges first): the builder removes the row here.
- QUESTION (can the Anthropic shapes occur): `UNCAPTURED`, decided by Sven at
  Gate 1 (2026-12-17). SMA-958 tracks the three captures. SMA-899 got an
  acceptance criterion for crate-level litellm tests and for the removal of the
  gemini row.

Builder check: answered in the spec. An unexpected result stops the builder;
the gate positions exist (each upstream event is its own chunk in all three
scripts); a known-gap pair with an evidence failure fails the suite.

## Left to the builder

- The exact names of the helper functions, of the pass type and of the unit
  tests.
- How `KnownViolation` maps to `Violation`.
- How the two runs compare their prefixes (for example `PartialEq` on the
  events, or their `Debug` text if an error type has no `PartialEq`).
- The exact text of the new `InsufficientEvidence` messages and of the
  `UNCAPTURED` reasons, in Simplified Technical English.
