# SMA-895 error-after-terminal-event scenario Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add `Scenario::ErrorAfterTerminalEvent` to the stream conformance suite: a complete turn through the terminal event, then a cut body. Every subject runs it.

**Architecture:** The harness (`src/lib.rs`, `src/declines.rs`, `src/fakes.rs`) gets the scenario, a new violation, two floor rules selected by `fixture_finish_reason`, and a pinned table `END_OF_BODY_TERMINATION`. The six subjects in `tests/conformance.rs` serve the scenario. `classify` does not change.

**Tech Stack:** Rust, tokio, the crate `paigasus-helikon-provider-stream-conformance` (`tests/provider-stream-conformance`).

**Spec:** `docs/superpowers/specs/2026-12-05-sma-895-error-after-terminal-event-scenario-design.md`. Read it before you start. Its "Design" and "Tests" sections are the requirements.

## Global Constraints

- Change only files under `tests/provider-stream-conformance/`. No provider code, no `Cargo.toml`, no core change.
- Do not change `classify` in `src/check.rs`.
- Commit type and scope: `test(providers): SMA-895 <lowercase subject>`. Body ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- No `git stash`, no `git add -A`. Stage explicit paths. Never run a git command that moves HEAD or a branch.
- Work in the foreground. Never background a cargo run. Use the Edit tool, not `sed -i`.
- Doc comments and comments: plain, short sentences, in the style of the files.

## Review Focus

- A script for the new scenario that ends with `Ending::Clean` passes silently for the five in-band subjects. The guard test in Task 2 pins it.
- A `None` declaration that is not in `END_OF_BODY_TERMINATION` must fail (Task 1 cross-check test).
- The generic floor "an `Err` outside an error scenario" must still fire for `CleanStop` (Task 1 test).
- `[TokenDelta, Usage, Finish(Stop), Err]` must reach `classify` and fail as `EventAfterFinish`, not as `InsufficientEvidence` (Task 1 layering test).
- The fakes' silent `_ => None` arms (spec, "Fakes") must not turn the conforming fake into an end-of-body subject (Task 1: `a_conforming_subject_passes` stays green).

---

### Task 1: Harness support

**Files:**
- Modify: `tests/provider-stream-conformance/src/lib.rs` (enum `Scenario`, `ALL`, `expects_stop_reason`, enum `Violation`, `StreamUnderTest::fixture_finish_reason` doc, `assert_conforms` / `assert_conforms_with`, `floor_violation` and its doc, the crate doc, the `#[cfg(test)]` module)
- Modify: `tests/provider-stream-conformance/src/declines.rs` (new table)
- Modify: `tests/provider-stream-conformance/src/fakes.rs` (`conforming`, `declared_finish_reason`, `declared_channel_order`, `declared_calls`, `every_fake_is_rejected_with_its_classification`)

**Interfaces:**
- Produces:
  - `Scenario::ErrorAfterTerminalEvent`, after `ErrorAfterStopReason` in the enum and in `Scenario::ALL`. `expects_stop_reason()` gives `true`.
  - `Violation::NoFinishAtTerminalEvent` (unit variant).
  - `pub const END_OF_BODY_TERMINATION: &[(&str, &str)]` in `declines.rs`, re-exported from `lib.rs` next to `DECLINED` and `UNCAPTURED`. One row: `("gemini", "the wire has no in-band terminal event; the end of the body is the terminator")`.
  - `assert_conforms_with(subject, pinned_declined, pinned_uncaptured, pinned_end_of_body: &[(&str, &str)])`. `assert_conforms` passes `END_OF_BODY_TERMINATION`.

- [ ] **Step 1: Write the failing unit tests** (in the `lib.rs` test module unless named otherwise)
  - `floor_violation(ErrorAfterTerminalEvent, events, TOOL_NAME, finish_reason, None, &[])` gives:
    - `[TokenDelta, Usage, Finish(Stop)]`, `Some(Stop)` → `None`.
    - `[TokenDelta, Usage, Finish(Stop), Err]`, `Some(Stop)` → `None`, and `classify(&events, ErrorAfterTerminalEvent, false)` → `Some(EventAfterFinish)`.
    - `[TokenDelta, Usage, Err]`, `Some(Stop)` → `Some(NoFinishAtTerminalEvent)`.
    - `[TokenDelta, Finish(Stop)]`, `Some(Stop)` → `InsufficientEvidence` whose text contains `no Usage`.
    - `[TokenDelta, Usage, Finish(ToolCalls)]`, `Some(Stop)` → `FinishReasonMismatch { expected: Stop, observed: ToolCalls }`.
    - `[TokenDelta, Usage, Err]`, `None` → `None`.
    - `[TokenDelta, Usage]`, `None` → `InsufficientEvidence` whose text contains `read as a clean end-of-stream`.
    - `[TokenDelta, Usage, Finish(Stop)]`, `None` → `InsufficientEvidence` whose text contains `END_OF_BODY_TERMINATION`.
    - `[TokenDelta, Usage, Finish(Stop), Err]`, `None` → `None`, and `classify` → `Some(EventAfterFinish)`.
    - `[TokenDelta, Usage, Finish(Stop), Err]` under `CleanStop`, `Some(Stop)` → still `InsufficientEvidence` "an Err outside an error scenario".
  - Layering test through the harness, after `two_named_deltas_are_classified_not_floored`: a `Subject::conforming("anthropic")` with `substitute = Some((ErrorAfterTerminalEvent, || [TokenDelta, Usage, Finish(Stop), Err]))`, `#[should_panic(expected = "ErrorAfterTerminalEvent — EventAfterFinish")]`.
  - Table tests (call `assert_conforms_with` with an explicit fourth table):
    - `an_unpinned_end_of_body_declaration_fails`: a subject that declares `None` for the new scenario and emits `[TokenDelta, Usage, Err]`, with an empty end-of-body table → panics with text containing `END_OF_BODY_TERMINATION`. Add a `FinishDecl` variant (for example `EndOfBody`) to drive the declaration.
    - `a_stale_end_of_body_row_fails`: a conforming (in-band) subject with a row for its name in the table → panics with text containing `END_OF_BODY_TERMINATION`.
  - `scenario_all_is_exhaustive`: add the new variant to both lists.

- [ ] **Step 2: Run the tests to verify they fail to compile or fail**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --lib`
Expected: compile errors for the missing variant, table and parameter.

- [ ] **Step 3: Implement**
  - `Scenario` variant with the doc "A complete turn through the terminal event of the wire, then the body is aborted." Add it to `ALL` and `expects_stop_reason`.
  - `Violation::NoFinishAtTerminalEvent`: doc from the spec. It says that this is a fidelity expectation for in-band subjects, stricter than the contract.
  - `fixture_finish_reason` doc: name the new scenario as the one where the subject chooses (`Some` = in-band, `None` = end-of-body).
  - `floor_violation`: add the scenario to the `TokenDelta` group; exclude it from the generic "Err outside an error scenario" floor and from the error-scenario "must yield an Err" floor; add the rules of the spec ("Design", `src/lib.rs`). Order: `Some` → no `Finish` gives `NoFinishAtTerminalEvent`; then no `Usage` gives `InsufficientEvidence` ("no Usage ..."); then the first `Finish` reason check. `None` → no `Err` and no `Finish` gives the clean-EOF text; a `Finish` and no `Err` gives the `END_OF_BODY_TERMINATION` text. Update the function doc.
  - `assert_conforms_with`: for a served `ErrorAfterTerminalEvent`, record `fixture_finish_reason(..).is_none()`. After the loop, compare with `pinned_end_of_body.iter().any(|(n, _)| *n == name)`. Any difference (including a pinned row for a subject that did not serve the scenario) adds a problem line that names `END_OF_BODY_TERMINATION` to the same `problems` list. Update the panic text to name the third table.
  - Update `conforms_with_pinned` and every other caller of `assert_conforms_with` to pass `END_OF_BODY_TERMINATION` (or the test's own table).
  - Fakes: `fakes::conforming` gives `[TokenDelta, Usage, Finish(Stop)]` for the new scenario (it already does, because the scenario is not errored; check it). In `fakes.rs` `declared_finish_reason` and in `lib.rs` `Subject::fixture_finish_reason`, give `Some(FinishReason::Stop)` for the new scenario and replace the `_` arm with the explicit list. Add the variant to `declared_channel_order` and `declared_calls` (`None` / `&[]`) and to the `lib.rs` fake's `fixture_calls` / `fixture_channel_order` matches.
  - Add `(Fake::ErrAfterFinish, Scenario::ErrorAfterTerminalEvent, Violation::EventAfterFinish)` to `every_fake_is_rejected_with_its_classification`. Check first how `Fake::ErrAfterFinish` builds its events; if it does not give `[.., Finish, Err]` for this scenario, pick the fake that does.
  - Crate doc: add a sentence that points to the SMA-895 spec, as for SMA-567.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --lib`
Expected: PASS, all tests, including the 17 existing `assert_conforms` tests. (The integration test `tests/conformance.rs` does not compile until Task 2. Do not run it here.)

- [ ] **Step 5: Commit**

```bash
git add tests/provider-stream-conformance/src/lib.rs tests/provider-stream-conformance/src/declines.rs tests/provider-stream-conformance/src/fakes.rs
git commit -m "test(providers): SMA-895 add the error-after-terminal-event scenario to the harness" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 2: Serve the scenario in all six subjects

**Files:**
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (modules `bedrock`, `openai_chat`, `litellm`, `anthropic`, `gemini`, `openai_responses`, and the file's module doc "Adding a subject")

**Interfaces:**
- Consumes: `Scenario::ErrorAfterTerminalEvent`, `END_OF_BODY_TERMINATION` from Task 1.

- [ ] **Step 1: Write the failing guard tests.** In each subject module, a `#[test]` (name for example `error_after_terminal_event_script_cuts_after_the_turn`) that asserts:
  - `script(ErrorAfterTerminalEvent).unwrap().ending == Ending::Abort`;
  - `.gate_after == None`;
  - `.chunks == script(CleanStop).unwrap().chunks` (Gemini: `== script(ErrorAfterStopReason).unwrap().chunks`).

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance`
Expected: compile errors (non-exhaustive matches for the new variant).

- [ ] **Step 3: Implement, per subject**
  - `script`: a `clean_stop` closure next to `through_stop` (or `opening` for Responses) that builds the `CleanStop` chunks; `CleanStop` and the new arm both use it. New arm: `(clean_stop(), None, Ending::Abort)`. Gemini: `(through_stop(), None, Ending::Abort)`.
  - Comment on each new arm: the terminal event (`message_stop`; `metadata` after `messageStop`; `data: [DONE]` for Chat and LiteLLM; `response.completed`; Gemini: none, the end of the body), the provenance (same bytes as `CleanStop`, Gemini as `ErrorAfterStopReason`), that a TCP reset or a proxy can cut the body after the last event, and that the scenario depends on the one-poll abort deferral in `script_frames`.
  - `fixture_finish_reason`: `Some(FinishReason::Stop)` for the five in-band subjects, `None` for Gemini, with a one-line comment.
  - Every other exhaustive match (`fixture_channel_order`, `fixture_calls`, `stream`, `encodes_stop_reason` helpers): treat the new scenario like `CleanStop` (Gemini: like `ErrorAfterStopReason`). `encodes_stop_reason` stays measured from the bytes.
  - Gemini module doc: a short section. On the real wire, the end of the body is the terminator. A cut after the last chunk gives `Err` and no `Finish`, which the contract allows. The script is byte identical to `ErrorAfterStopReason`; the row records the expected result for this bug class. Follow-up: SMA-898.
  - `openai_responses` module doc: next to the `ErrorAfterStopReason` decline, say that this scenario is served, because `response.completed` comes before the end of the body.
  - File module doc, "Adding a subject": a new subject adds the guard test for `ErrorAfterTerminalEvent`, and an end-of-body subject needs a row in `END_OF_BODY_TERMINATION`.

- [ ] **Step 4: Run the whole crate**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --all-features`
Expected: PASS. All six `conforms` tests run the new scenario.

- [ ] **Step 5: Commit**

```bash
git add tests/provider-stream-conformance/tests/conformance.rs
git commit -m "test(providers): SMA-895 serve the error-after-terminal-event scenario in every subject" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 3: Mutation checks and CI gates (no commit unless a gate needs a fix)

- [ ] **Step 1: Mutation checks.** Start from a clean working tree (`git status --short` empty), because the restore discards every edit in the file. For each, edit, run `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance <module>::conforms` (the Rust module name: `anthropic`, `bedrock`, `openai_responses`), record the panic line, then restore with `git checkout -- <file>` (file paths only, never a branch):
  - Anthropic: in `crates/paigasus-helikon-providers-anthropic/src/model.rs`, make the stream-error arm yield every error (skip the terminal gate). Expected: `anthropic / ErrorAfterTerminalEvent — EventAfterFinish`.
  - Bedrock: the same in `crates/paigasus-helikon-providers-bedrock/src/model.rs`. Expected: `bedrock / ErrorAfterTerminalEvent — EventAfterFinish`.
  - Responses: make `gate_stream_error` in `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` always return `Some(e)`. Expected: `openai/responses / ErrorAfterTerminalEvent — EventAfterFinish`.
  - One subject's new script arm with `Ending::Clean`: its guard test fails. Run it with the filter `<module>::error_after_terminal_event_script_cuts_after_the_turn` (for example `openai_chat::...`), because `<module>::conforms` still passes for an in-band subject.
  - Confirm `git status --short` is clean after the restores.
- [ ] **Step 2: CI gates**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-provider-stream-conformance --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
```

Expected: all pass.
