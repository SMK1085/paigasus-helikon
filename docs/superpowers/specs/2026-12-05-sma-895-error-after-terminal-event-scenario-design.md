# SMA-895: an "error after the terminal event" conformance scenario

Linear: [SMA-895](https://linear.app/smaschek/issue/SMA-895). Related: SMA-891
(PR #435, Anthropic and Bedrock) and SMA-892 (PR #438, OpenAI Responses). Their
designs are `2026-12-05-sma-891-stream-loop-terminal-guard-design.md` and
`2026-12-05-sma-892-responses-stream-terminal-guard-design.md` in this folder.

## Intent

SMA-891 and SMA-892 fixed one bug in three providers. A transport error after
`Finish` reached the consumer as `[.., Finish, Err]`. The agent loop then
ended a complete turn as `RunFailed`. Each fix has its own tests in its own
crate. No shared test guards all providers against this bug class.

The stream conformance suite (`tests/provider-stream-conformance`) has the
parts for such a test. The paced server can cut a body (`Ending::Abort`).
`classify` already reports `EventAfterFinish`. But no scenario cuts the body
after a complete turn. `ErrorMidGeneration` and `ErrorAfterStopReason` cut it
before the terminal event.

This change adds one scenario, `ErrorAfterTerminalEvent`. It sends a complete
turn through the terminal event of the wire, then cuts the body.

## What the code on `main` does (measured)

The terms in this section:

- The **terminal event** is the last in-band event of a complete turn on the
  wire of a subject.
- A subject has **in-band termination** when it gives `Finish` at its terminal
  event, before the end of the body.

Measured on `origin/main` at `ce366617`, in this worktree. A temporary probe
changed `feed` in `src/server.rs` so that every script ended with
`Ending::Abort`. The probe then ran the `conforms` test of each subject.
`CleanStop` is the first scenario, so each subject first ran its `CleanStop`
bytes followed by a cut. The probe was removed afterwards; it is not part of
this change.

| Subject | Terminal event in `CleanStop` | Why the cut does not reach the consumer | Result of `CleanStop` bytes + cut |
| --- | --- | --- | --- |
| `anthropic` | `message_stop` | SMA-891 gate drops a stream error after `Finish` | pass: `Finish(Stop)`, no `Err` |
| `bedrock` | `metadata` (after `messageStop`) | SMA-891 gate | pass: `Finish(Stop)`, no `Err` |
| `openai/chat` | `data: [DONE]` | async-openai ends the stream at `[DONE]` (`backend/chat.rs`, `None` arm); the loop returns | pass: `Finish(Stop)`, no `Err` |
| `litellm` | `data: [DONE]` | the loop returns at `[DONE]` (`model.rs`, `event.data == "[DONE]"`) | pass: `Finish(Stop)`, no `Err` |
| `openai/responses` | `response.completed` | SMA-892 gate (`gate_stream_error`) | pass: `Finish(Stop)`, no `Err` |
| `gemini` | `data: [DONE]` (synthetic, see below) | the loop returns at `[DONE]` | pass: `Finish(Stop)`, no `Err` |

"Pass" means that the `CleanStop` floors and `classify` found no violation.
So the stream held one `Finish` with the declared reason, no `Err`, and no
event after `Finish`. `assert_conforms` stops at the first failure, so only
the next served scenario of each subject ran. It failed with an `Err` in
every subject, so the probe really cut the body.

**Mutation check.** The probe ran again with the provider code from before the
fixes: `providers-anthropic/src` from `18c0744c^` (before PR #435) and
`backend/responses.rs` from `ce366617^` (before PR #438). Both subjects then
gave `[.., Finish(Stop), Err(Transport(..))]`:

- `anthropic`: `Usage, TokenDelta, TokenDelta, Usage, Finish(Stop), Err(Transport("Transport error: error decoding response body"))`
- `openai/responses`: `TokenDelta, TokenDelta, Usage, Finish(Stop), Err(Transport("EventStream error: Transport error: error decoding response body"))`

So the new scenario detects the SMA-891 and SMA-892 bug. Bedrock was not
mutated: its `src` before PR #435 does not compile against the later SMA-881
change (PR #432). The implementation must do a Bedrock mutation by hand (see
"Tests").

**Two corrections to the ticket.**

1. The ticket says that OpenAI Chat gives an `Err` in this case. It does not.
   async-openai consumes `[DONE]` and ends the stream, so the loop flushes
   `Finish` and returns. It never reads the cut. The real OpenAI and LiteLLM
   wires send `[DONE]` (the captured fixtures show it). So `openai/chat` and
   `litellm` have in-band termination, with `[DONE]` as the terminal event.
2. The ticket says that Gemini gives an `Err`. That is true for the real
   Gemini wire, but not for the `CleanStop` script of this suite. The real
   Gemini wire has no `[DONE]`: the live capture ended at bare EOF (see the
   `gemini` module doc in `tests/conformance.rs`, at `fn done`). The `CleanStop`
   script sends a synthetic `[DONE]` only to exercise the `[DONE]` arm of
   `model.rs`. On the real wire, the last chunk (with `finishReason` and
   `usageMetadata`) is followed only by the end of the body. A cut there gives
   `Err` and no `Finish`. That is exactly the `ErrorAfterStopReason` script,
   which passes on `main` today with `Err` and no `Finish`.

**No subject breaks the contract.** The contract (`Model::invoke` docs,
`paigasus-helikon-core/src/model.rs`) allows an `Err` with no `Finish` for a
cut body. For Gemini, the driver cannot tell a complete turn from a cut one
before the end of the body. See "Observation (not a contract violation)".

## Goals

- A new scenario, `Scenario::ErrorAfterTerminalEvent`, that every subject runs.
- Each subject declares its expected result. Two results are possible:
  - **In-band termination** (`anthropic`, `bedrock`, `openai/chat`,
    `litellm`, `openai/responses`): the stream ends with exactly one
    `Finish`, with the declared reason, and has no `Err`.
  - **End-of-body termination** (`gemini`): the stream has an `Err` and no
    `Finish`.
- A stream of the SMA-891/892 shape (`[.., Finish, Err]`) fails as
  `EventAfterFinish`, not as `InsufficientEvidence`.
- A pinned, reviewed table names the subjects with end-of-body termination.
  A subject cannot excuse a missing `Finish` with a one-line change in a
  match arm.
- A guard that the scenario's script for each subject really ends with a
  cut. Without it, a script with `Ending::Clean` would pass for the five
  in-band subjects and test nothing.

## Non-goals

- No change to provider code. A failing subject is a finding for a new
  ticket, not a fix in this change.
- No change to the core contract, and no change to `classify`.
- No tool-call variant of the scenario. The bug class is in the stream loop,
  not in the translator; a text turn is enough. (Recorded as a possible
  follow-up only.)
- No change to the `ErrorAfterStopReason` decline of `openai/responses`.

## Anti-goals

- The new scenario must not weaken an existing scenario or floor. In
  particular, the floor "no `Err` outside an error scenario" must keep its
  meaning for the other scenarios.
- The new scenario must not pass vacuously. A subject that serves no cut, or
  no `TokenDelta`, must fail.

## Approaches

1. **Per-subject expected result through `fixture_finish_reason`
   (recommended).** The subject returns `Some(reason)` for
   `ErrorAfterTerminalEvent` when it has in-band termination, and `None` when
   it has end-of-body termination. The floor reads that value and applies the
   matching rule. No new trait method. Gemini serves its real wire shape (the
   last chunk, then a cut), with `None`. This meets every acceptance
   criterion of the ticket and records the expected result per subject. Cost:
   two rules for one scenario in `floor_violation`, and one pinned table.
   The Gemini row is byte identical to its `ErrorAfterStopReason` script,
   which runs earlier in `Scenario::ALL`. So the Gemini row adds no
   detection: any change in Gemini fails `ErrorAfterStopReason` first. The
   row only records, under the name of this bug class, the SMA-891 "Kept on
   purpose" result (a cut before the end of the body gives `Err`).
2. **One uniform result, Gemini declined.** Every served subject must end
   with one `Finish` and no `Err`. Gemini gets a `DECLINED` row: "the wire
   has no in-band terminal event; the end of the body is the terminator".
   One rule only. But this does not meet the ticket's third acceptance
   criterion (record the `Err` result for an end-of-body subject). It also
   bends the meaning of `DECLINED` ("the wire shape cannot physically
   occur"): a cut after the last Gemini chunk can occur.
3. **Gemini serves its `CleanStop` bytes with the synthetic `[DONE]`.** One
   uniform rule, and all six subjects serve. But it tests a `[DONE]` arm that
   the real Gemini wire never sends, so it gives a false sense of coverage
   for the real case.

Approach 1 was decided by Sven at Gate 1 (2026-12-06). The design below
uses it.

## Design

### `src/lib.rs`

- Add `Scenario::ErrorAfterTerminalEvent`, with a doc comment: "A complete
  turn through the terminal event of the wire, then the body is aborted."
  Put it after `ErrorAfterStopReason` in the enum and in `Scenario::ALL`.
- `expects_stop_reason()` returns `true` for it. Every subject's script holds
  the stop reason (Gemini's last chunk holds `finishReason`).
- Doc comment of `StreamUnderTest::fixture_finish_reason`: it says "exactly
  seven scenarios end with a `Finish`". Add the new scenario as the one
  scenario where the subject chooses: `Some(reason)` means in-band
  termination, `None` means end-of-body termination.
- `floor_violation`, for `ErrorAfterTerminalEvent`:
  - Join the existing "at least one `TokenDelta`" group.
  - Exclude it from the generic floor "an `Err` outside an error scenario".
    Instead, apply the rules below. The exclusion is what lets `classify`
    name the SMA-891/892 shape `EventAfterFinish`.
  - First, cross-check the declaration against the pinned table
    `END_OF_BODY_TERMINATION` (see below): `None` is allowed only for a
    subject in the table, and `Some(..)` only for a subject not in it. A
    mismatch fails, as `StopReasonDeclarationMismatch` does for the stop
    reason. (This check needs the subject name, so it lives in
    `assert_conforms_with`, next to the stop-reason cross-check, not in
    `floor_violation`.)
  - With `finish_reason == Some(expected)` (in-band termination):
    - No `Finish` in the stream → a new violation
      `Violation::NoFinishAtTerminalEvent`. Doc: "the subject has in-band
      termination, but the stream ended with no `Finish`, so the cut after
      the terminal event lost a complete turn". The doc also says that this
      is a fidelity expectation for in-band subjects and is stricter than
      the contract, which allows an `Err` with no `Finish` after a cut. Use
      the wording of the "no `Err` outside an error scenario" floor.
    - Any event after the first `Finish` → no floor result, so that
      `classify` names it (`EventAfterFinish`, `UsageAfterFinish`,
      `DuplicateFinish`). This check runs before the `Usage` and reason
      checks, so they cannot hide the name.
    - No `Usage` in the stream → `InsufficientEvidence`, as for
      `CleanStop`. The script is the `CleanStop` bytes, which carry usage.
    - The first `Finish` has a reason other than `expected` →
      `FinishReasonMismatch`, as for the clean stops.
    - An `Err` after the `Finish` → no floor result. `classify` reports
      `EventAfterFinish`.
  - With `finish_reason == None` (end-of-body termination):
    - No `Err` and no `Finish` → `InsufficientEvidence` with the text of
      the existing error-scenario floor ("the aborted body was read as a
      clean end-of-stream").
    - A `Finish` and no `Err` → `InsufficientEvidence` with its own text:
      "the subject is pinned as end-of-body termination but emitted a
      `Finish`; if the driver now ends the turn in-band, move it out of
      `END_OF_BODY_TERMINATION` and declare `Some(reason)`".
    - A `Finish` is left to `classify`: `FinishAfterError` when it comes
      after the `Err`, `EventAfterFinish` when an `Err` comes after it.
- `classify` does not change. For this scenario it already gives:
  `EventAfterFinish` for `[.., Finish, Err]`, `DuplicateFinish` for two
  `Finish` events, `MissingFinish` for a stream with no `Finish` and no
  `Err` (the floor reports the in-band case first), and `FinishAfterError`
  for `[.., Err, Finish]`.
- `is_cancel_scenario` does not change.
- Update the `floor_violation` doc (it lists "the two error scenarios" near
  line 654 on `main`) for the new scenario.
- The unit tests in `lib.rs` that list scenarios (for example
  `scenario_all_is_exhaustive` near line 1205 and the fake subject's
  `fixture_calls` near line 1450 on `main`) get the new scenario where their
  rule applies.

### Fakes (`src/fakes.rs` and the fake `Subject` in `src/lib.rs`)

Two sites have a `_ => None` arm, so the compiler does not find them:
`Subject::fixture_finish_reason` in the `lib.rs` tests (near line 1445 on
`main`) and `declared_finish_reason` in `fakes.rs` (near line 409). With
`None`, the new floor reads the fake as end-of-body and requires an `Err`.
`fakes::conforming` gives the in-band shape for the new scenario, so about
17 existing tests would fail: `a_conforming_subject_passes`,
`the_conforming_fake_clears_every_floor`, and every `should_panic` test
whose target scenario comes after the new scenario in `Scenario::ALL`
(`assert_conforms` stops at the first failure).

- In both sites, give `Some(Stop)` for the new scenario and remove the `_`
  arm, so that the match is exhaustive, as the comment in
  `bedrock::fixture_finish_reason` requires.
- `fakes::conforming` stays in-band for the new scenario:
  `[TokenDelta, Usage, Finish(Stop)]`, no `Err`.
- The fake subject is not in `END_OF_BODY_TERMINATION`.
- Add `(Fake::ErrAfterFinish, Scenario::ErrorAfterTerminalEvent,
  Violation::EventAfterFinish)` (or the nearest existing fake) to
  `every_fake_is_rejected_with_its_classification`.

### `tests/conformance.rs` (every subject)

The matches in `script`, `fixture_finish_reason` and the other per-scenario
methods are exhaustive on purpose, so the compiler finds every site.

| Subject | Script for `ErrorAfterTerminalEvent` | `fixture_finish_reason` |
| --- | --- | --- |
| `anthropic` | the `CleanStop` chunks, `Ending::Abort` | `Some(Stop)` |
| `bedrock` | the `CleanStop` chunks, `Ending::Abort` | `Some(Stop)` |
| `openai/chat` | the `CleanStop` chunks, `Ending::Abort` | `Some(Stop)` |
| `litellm` | the `CleanStop` chunks, `Ending::Abort` | `Some(Stop)` |
| `openai/responses` | the `CleanStop` chunks, `Ending::Abort` | `Some(Stop)` |
| `gemini` | `through_stop()` (no `[DONE]`), `Ending::Abort` | `None` |

- In each script, build the chunks from the same helper as `CleanStop` (for
  example a `clean_stop()` closure next to `through_stop()`), so the two
  scripts cannot drift apart.
- Each arm gets a comment that names the terminal event, the provenance of
  the bytes (the same as `CleanStop`, or for Gemini the same as
  `ErrorAfterStopReason`), and why a cut after it is a real wire shape:
  a TCP reset or a proxy that drops the connection after the last event,
  before the end of the chunked body.
- `encodes_stop_reason` stays measured from the bytes. It gives `true` for
  every subject, because each script holds the stop-reason event.
- `fixture_channel_order` gives `None` and `fixture_calls` gives `&[]`, as for
  `CleanStop`.
- The Gemini module doc gets a short section: on the real wire, the end of
  the body is the terminator, so a cut after the last chunk gives `Err` and
  no `Finish`. This matches the contract. Its script is byte identical to
  `ErrorAfterStopReason`; the row exists to record the expected result for
  this bug class.
- `openai/responses`: its module doc lists the scenarios it declines. This
  scenario is served, because `response.completed` is a terminal event that
  comes before the end of the body. Say so next to the
  `ErrorAfterStopReason` decline.

### Guard against a script with no cut

For each subject, add a unit test in its module (no network) that calls
`script(Scenario::ErrorAfterTerminalEvent)` and checks three things:

- `ending == Ending::Abort`;
- `gate_after == None`;
- the chunks equal the chunks of `script(Scenario::CleanStop)` (for Gemini:
  of `script(Scenario::ErrorAfterStopReason)`).

`Script` derives `Debug` and `Clone`, not `PartialEq`, so the test compares
the `chunks` and `ending` fields. This is the only guard against a script
that ends cleanly: for the five in-band subjects, a clean end and a cut give
the same events. The builder may make it one table-driven test over all
subjects' `script` functions (made `pub(super)`) instead of six tests. Add a
line to the "Adding a subject" section of the module doc of
`tests/conformance.rs`: a new subject must add itself to this guard.

**Dependency on the abort flush.** This is the first scenario in which a
lost tail chunk before the abort makes a subject fail: an in-band subject
would then report `NoFinishAtTerminalEvent`. The flush depends on the
one-poll deferral in `script_frames` (`src/server.rs`), which
`abort_delivers_buffered_chunks_before_erroring` pins. Every fixture is far
below the ~64 KB limit that its doc names. Record this dependency in the
comment of each new scenario arm. No code change is needed.

### `DECLINED`, `UNCAPTURED` and a new pinned table

No new row in `DECLINED` or `UNCAPTURED`. All six subjects serve the
scenario.

Add a third pinned table to `src/declines.rs`:

```rust
pub const END_OF_BODY_TERMINATION: &[(&str, &str)] = &[(
    "gemini",
    "the wire has no in-band terminal event; the end of the body is the terminator",
)];
```

`assert_conforms_with` checks it in both directions against the subjects
that declare `None` for `ErrorAfterTerminalEvent`, as for `DECLINED`. So a
subject that changes from in-band to end-of-body termination needs a
reviewed diff to this table, not only a one-line change in a match arm.
Unit tests: an unpinned `None` fails, and a stale row fails. Export the
table from `lib.rs` next to `DECLINED` and `UNCAPTURED`.

### Docs

- `src/lib.rs` crate doc: add a pointer to this spec, as for SMA-567.
- The comment in `src/server.rs` on `Ending::Abort` says "the distinction the
  error scenarios rest on". No change needed.
- No mdBook and no README change. The crate is internal
  (`publish = false`), and no public API changes. This is a conscious call.
- Commit type `test(providers)`. No crate version changes, so release-plz
  does not bump a crate.

## Tests

- `cargo test -p paigasus-helikon-provider-stream-conformance` passes, with
  the new scenario served by all six subjects.
- The six "no cut" guard tests above.
- Unit tests for the new floor rules in `lib.rs` (with the existing fakes):
  - in-band, `[TokenDelta, Usage, Finish]` → no floor result;
  - in-band, `[TokenDelta, Usage, Finish, Err]` → no floor result, and `classify`
    gives `EventAfterFinish`;
  - in-band, `[TokenDelta, Usage, Err]` → `NoFinishAtTerminalEvent`;
  - in-band, `[TokenDelta, Finish]` with no `Usage` → `InsufficientEvidence`;
  - in-band, `[TokenDelta, Usage, Finish(ToolCalls)]` with `Some(Stop)` declared →
    `FinishReasonMismatch`;
  - end-of-body, `[TokenDelta, Err]` → no floor result;
  - end-of-body, `[TokenDelta]` → `InsufficientEvidence`;
  - end-of-body, `[TokenDelta, Finish]` → `InsufficientEvidence` with the
    "move it out of `END_OF_BODY_TERMINATION`" text;
  - end-of-body, `[TokenDelta, Finish, Err]` → no floor result, and
    `classify` gives `EventAfterFinish`;
  - the generic "no `Err` outside an error scenario" floor still fires for
    `CleanStop` with `[TokenDelta, Usage, Finish, Err]`.
- An end-to-end layering test through `assert_conforms`, after the
  precedent `two_named_deltas_are_classified_not_floored`: a fake subject
  that gives `[TokenDelta, Usage, Finish(Stop), Err]` for the new scenario
  must panic with `ErrorAfterTerminalEvent — EventAfterFinish`.
- Mutation checks, run by hand and recorded in the PR body (not committed):
  - Anthropic: remove the SMA-891 gate (for example, make the stream-error
    arm of `model.rs` yield every error). `anthropic::conforms` must fail on
    `ErrorAfterTerminalEvent` with `EventAfterFinish`.
  - Bedrock: the same with the Bedrock gate.
  - OpenAI Responses: make `gate_stream_error` always return `Some(e)`.
    `openai_responses::conforms` must fail on `ErrorAfterTerminalEvent` with
    `EventAfterFinish`.
  - Change one subject's new script to `Ending::Clean`. Its guard test must
    fail.

## Overlap with SMA-893, SMA-894 and SMA-896

This change touches only `tests/provider-stream-conformance` and this spec.
SMA-893, SMA-894 and SMA-896 change
`crates/paigasus-helikon-providers-openai/src/backend/responses.rs`. No file
is changed by both sides, so there is no merge conflict.

- **SMA-896** (an unknown SSE event type before `Finish`) will probably read
  the Responses stream as `serde_json::Value` (byot). A transport error after
  `response.completed` still arrives on the `Some(Err)` arm of the new
  stream. If SMA-896 keeps the SMA-892 gate on that arm, the expected result
  for `openai/responses` stays "one `Finish`, no `Err`". SMA-896 cannot make
  "`Err` after `Finish`" a correct result, because the contract forbids it.
  If its rewrite loses the gate, this scenario fails with `EventAfterFinish`.
  That is the purpose of the scenario. So SMA-896 can break the expectation,
  but it has no reason to change it.
- **SMA-893** (the raw-payload ERROR log of async-openai) can lead to the same
  byot rewrite. The same reasoning applies. SMA-893 also names the Chat
  backend (`backend/chat.rs`). If it gives Chat its own SSE reader, that
  reader must keep the return at `[DONE]`. Otherwise `openai/chat` reads the
  cut and gives `[.., Err]` or `[.., Finish, Err]`, and this scenario fails
  (`NoFinishAtTerminalEvent` or `EventAfterFinish`). That is again the
  purpose of the scenario.
- **SMA-894** (a cancel between `Usage` and `Finish`) changes only the cancel
  path. This scenario does not cancel, so it is not affected.

Recommended build order: merge SMA-895 first, or at any time; it has no
dependency. If it merges before SMA-893 or SMA-896, it guards their rewrite
of the Responses loop in CI.

## Observation (not a contract violation)

On the real Gemini wire, a cut after the last chunk (which holds
`finishReason`) ends a complete turn as `Err`, so the agent loop gives
`RunFailed`. The same applies to `openai/chat` and `litellm` if a server
drops the connection after the `finish_reason` and usage chunks but before
`[DONE]`. The contract allows this result, and a fix needs a judgment: is a
`finishReason` chunk always the last chunk of a Gemini turn? For
`openai/chat` and `litellm`, the same question is whether the usage chunk
is always the last data chunk before `[DONE]`. A possible low-priority
ticket covers all three subjects: "Decide whether a cut after the last data
chunk, before the end of the body or `[DONE]`, should complete the turn
(Gemini, OpenAI Chat, LiteLLM)". Filed as SMA-898 after Gate 1.

## Follow-ups (not in this change)

- The possible ticket above for Gemini, OpenAI Chat and LiteLLM (Sven
  decides at Gate 1).
- A tool-call variant of this scenario, if a future bug shows that the
  translator, not the loop, can add an item after `Finish`.

## Decisions at Gate 1

1. **Approach.** Approach 1 (per-subject result, Gemini serves with `Err`
   expected, pinned `END_OF_BODY_TERMINATION` table). Decided by Sven at
   Gate 1 (2026-12-06).
2. **The terminal event of a `[DONE]` wire.** This spec treats `[DONE]` as
   the terminal event of `openai/chat` and `litellm`, so both are in-band
   rows (cut after `[DONE]`, expect `Finish`). This guards against a loop
   that reads past `[DONE]`. The other reading takes the usage chunk as the
   terminal event: then both rows are end-of-body (cut before `[DONE]`,
   expect `Err`). That gives new coverage (`[TokenDelta, TokenDelta, Usage,
   Err]` is in no scenario today) but loses the `[DONE]` guard.
   Decided by Sven at Gate 1 (2026-12-06): `[DONE]`, as written.
3. **The possible ticket** in "Observation": file it now or not.
   Decided by Sven at Gate 1 (2026-12-06): file it at low priority. Filed as
   SMA-898.

## Left to the builder

- The exact name of the new `Violation` variant and its doc text.
- The names of the guard tests and the script helper closures.
