# SMA-858: reasoning captures for `bedrock` and `openai/responses`

- **Linear:** SMA-858 (follow-up of SMA-567)
- **Date:** 2026-12-30
- **Branch:** `feature/sma-858-capture-a-reasoning-stream-for-the-bedrock`
- **Parent design:** `2026-12-28-sma-859-parallel-tool-call-captures-design.md`

## 1. Intent

`ReasoningCleanStop` runs on real bytes for `anthropic` and `litellm`. The
`UNCAPTURED` table still has rows for `bedrock` and `openai/responses`. This work
serves both from committed captures and removes the rows. PR #497 removed the
`litellm` row, which the ticket title also names.

## 2. Goals, non-goals, anti-goals

**Goals**

- G1. `bedrock` and `openai/responses` serve `ReasoningCleanStop` from a committed
  capture, byte for byte, with a provenance comment.
- G2. The two `UNCAPTURED` rows are removed.
- G3. A guard test for each capture proves that its reasoning deltas have text.
- G4. The suite states what each capture does not cover.

**Non-goals**

- No change to a production crate, its tests or its fixtures. A change there
  makes release-plz release that crate.
- No text after reasoning for `openai/responses`. The recording has none.
- No check of the reasoning signature or of the encrypted reasoning. The unit and
  replay tests of the provider crates cover the round trip.
- No new floor in the harness for empty reasoning text (see §5.6).

**Anti-goals**

- An edited capture that has the label CAPTURED and no record of the edit.
- A changed translator or a changed capture to make a test pass.

## 3. Approaches

- **A. Use the committed Responses recording, and capture Bedrock live (chosen by
  Sven, 2026-12-30).** The repo already holds
  `responses_reasoning_then_call_recorded.txt` (SMA-983). It has reasoning and one
  call. It needs no API key.
- **B. Capture both live.** A new Responses capture can also have text between the
  reasoning and the call. But the model may not send the text, and Sven must run
  the script, because it needs the OpenAI key.
- **C. Move the rows to `DECLINED`.** The reason would be false. Both providers
  send reasoning.

The ticket says to commit the `gpt-5-mini` captures of SMA-585 first. This design
uses the newer recording instead. The acceptance criteria ask only for a
committed capture.

For the script source, both subjects read the `.raw` file with `include_bytes!`
and send each frame unchanged, as SMA-859 does.

## 4. The captures

| | `bedrock` | `openai/responses` |
|---|---|---|
| File under `fixtures/` | `bedrock/reasoning_text_tool_call.raw` | `openai_responses/reasoning_tool_call.raw` |
| Model | `eu.anthropic.claude-haiku-5-5` (URL) | `gpt-6.1-sol` |
| Endpoint | `https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.anthropic.claude-haiku-5-5/converse-stream` | `https://api.openai.com/v1/responses` |
| Time | 2026-12-30 11:05:13 UTC | 2026-11-14 15:40:20 UTC (`created_at` 1794670820) |
| Bytes | 12608 | 36455 |
| Frames | 49 | 87 |
| SHA-256 | `a65e730d2f837437790a061edc3b16e063acba1469df98128d6978f48d1d62d0` | `06d5e8721b82ce9429792cadc598b394531cf7211e03591a5835188a1f43c333` |
| Request | `bedrock/reasoning_text_tool_call.request.json` | not recorded |
| Channel order | reasoning, text, tool | reasoning, tool |
| Call | `get_weather {"city":"Berlin"}` | `get_weather {"city":"Lima","unit":"c"}` |
| Finish | `tool_use` | `status: "completed"` with a call |

**Bedrock.** The probe record is
`docs/superpowers/probes/2026-12-30-sma-858-reasoning-captures/`. The botocore
script of SMA-944 made the call. Removed, added and changed: nothing.

1. Block 0 has 29 reasoning text deltas, then one signature delta, then a stop. It
   has no `contentBlockStart`.
2. Block 1 has 8 text deltas and a stop. It has no `contentBlockStart`.
3. Block 2 is the tool call: a start, one empty input delta, three fragments and a
   stop. Then come `messageStop` and `metadata`.
4. The request sets adaptive thinking with `display: summarized`, effort `max` and
   a puzzle prompt. With no effort and a simple prompt, the model did not reason (2
   of 2). The effort and the prompt changed together, so no run separates them.

**Responses.** The bytes are the body of
`crates/paigasus-helikon-providers-openai/tests/fixtures/responses_reasoning_then_call_recorded.txt`
without its comment header. On 2026-12-30, `cmp` found the body identical to the
original recording in the paigasus-core repository (SMA-769). So the `.raw` file
has no edit: removed, added and changed are "nothing".

1. Output item 0 is a reasoning item with 66 `reasoning_summary_text.delta` events.
2. Output item 1 is a function call with 10 argument deltas.
3. The request is not in the recording. The `response.created` event repeats its
   two tools, its effort (`medium`) and its summary mode (`detailed`). It does not
   repeat the user message.

**Account data.** The search of the runbook gives no hit in the Responses file and
one hit in the Bedrock file. It is an `@` byte in the checksum of a frame prelude,
not in a payload. The decoded
signature has no 12-digit number. The encrypted reasoning of the Responses file is
already public in this repo.

## 5. Design

### 5.1 Scripts

| Subject | Script | Finish | Channel order | Calls |
|---|---|---|---|---|
| `bedrock` | `split_frames(REASONING_RAW)` | `ToolCalls` | `Reasoning, Text, Tool` | Berlin |
| `openai/responses` | `captured_frames(REASONING_RAW)` | `ToolCalls` | `Reasoning, Tool` | Lima, `c` |

Use the real variant names of `Channel`. Each script has `gate_after: None` and
`Ending::Clean`. For both subjects:

- `script` serves the scenario, and `stream` no longer returns `Uncaptured`.
- `fixture_finish_reason`, `fixture_channel_order` and `fixture_calls` get an arm
  for the scenario. The comment "makes no claim" in `fixture_channel_order` goes.
- `encodes_stop_reason` stays measured from the bytes.
- `fixture_calls` of `bedrock` has a `_ => &[]` arm, so the compiler does not
  report a missing arm. The harness reports it at run time.

`request()`:

- `bedrock` sends the user message and the tool of the capture.
- `openai/responses` sends the `get_weather` tool of the capture, with `city` and
  `unit`. A comment says that the capture also offered `read_file`. The user message is "What is the weather in Lima?". A comment says that
  the message is not from the capture, because the recording does not have it.
- Neither request sets the reasoning options. The script is fixed, and the suite
  does not read the request body. A comment says this.

### 5.2 Guard tests

One test for each capture. Its doc comment is the provenance record, in the form
of `parallel_script_is_the_capture`: label CAPTURED, endpoint, model, time,
request, bytes, SHA-256, finding, and the "Removed / Added / Changed" line. The
Responses doc also names the `.txt` file and the origin of the recording. It says
"Request: not recorded" and lists what `response.created` shows.

Each test asserts:

- The byte count and the frame count of §4, `Ending::Clean` and no gate.
- The joined chunks equal the file. This cannot fail today. It protects against a
  later change of the script source.
- Exactly one frame has the stop-reason marker of the subject.
- The runs of the event type and its count, in the order of the list below.
- The joined reasoning text is not blank. The text is `delta.reasoningContent.text`
  (29 frames) for Bedrock, and `delta` of `response.reasoning_summary_text.delta` (66
  frames) for Responses. This matters because the
  `ReasoningCleanStop` floor also accepts an empty `ReasoningDelta`. Sonnet 5.5
  sends one empty reasoning delta (SMA-846 design).

The Bedrock test reads `contentBlockIndex` and checks that the runs are 0, 1, 2.
`assert_calls_in_sequence` accepts 0, 1 only and its text is about calls, so this
check is inline. The Responses test reads the top-level `output_index` and checks 0,
then 1.

Expected runs:

- Bedrock (49 frames): `messageStart` 1, `contentBlockDelta` 30 (29 text and 1
  signature), `contentBlockStop` 1, `contentBlockDelta` 8, `contentBlockStop` 1,
  `contentBlockStart` 1, `contentBlockDelta` 4, `contentBlockStop` 1, `messageStop` 1,
  `metadata` 1.
- Responses (87 frames, each with the prefix `response.`): `created` 1, `in_progress` 1,
  `output_item.added` 1, `reasoning_summary_part.added` 1,
  `reasoning_summary_text.delta` 66, `reasoning_summary_text.done` 1,
  `reasoning_summary_part.done` 1, `output_item.done` 1, `output_item.added` 1,
  `function_call_arguments.delta` 10, `function_call_arguments.done` 1,
  `output_item.done` 1, `completed` 1.

### 5.3 Tables

- `src/declines.rs`: remove both rows and their comment. `UNCAPTURED` becomes
  `&[]`. Its doc says that no pair is uncaptured now, because each subject serves or
  declines each scenario. (Many served scripts are hand-authored, so the doc must not
  say that each pair has a capture.) The doc also says that the table stays, so that a new pair without a capture needs a reviewed row. This is
  the pattern of `END_OF_BODY_TERMINATION`.
- `UNCAPTURED_SCENARIOS` becomes `&[]`. A future row then needs a reviewed edit to
  the allow-list also.

### 5.4 Harness tests in `src/lib.rs`

- Remove `BEDROCK_UNCAPTURED`. The `bedrock` mock then serves the scenario.
- `a_declined_outcome_for_an_uncaptured_pair_fails` uses the real row today. Give
  it a test-only row with `pinned_uncaptured` and run it with
  `conforms_with_pinned`. It must still see both messages: the unexpected decline
  and the stale uncaptured row.
- No other arm of `Subject::conforming` has an uncaptured pair. Remove the
  `uncaptured` half of the tuple, its part of the `unserved` chain, and the doc text
  about it. Tests set the field with a struct update.
- Change §5.3 and `BEDROCK_UNCAPTURED` in one commit. With only one of the two, the
  tests that use the `bedrock` mock fail.
- No harness test counts scenarios, and no other test needs the real row.

### 5.5 Docs

- `src/lib.rs` crate doc: cite this design.
- `tests/conformance.rs`: read the module docs of `bedrock` and
  `openai_responses` in full, and correct each statement that the captures make
  false. A search is not sufficient. Known places: the `bedrock` "Fixture
  provenance" section ("Two captured streams"), the list of keys and event orders,
  the paragraph on `.raw` files, and the `ThinkingToolCallCleanStop` comment ("the
  repo holds no captured Bedrock reasoning stream"); the `openai_responses`
  "Fixture provenance" section and the doc of `script` ("uncaptured"); the docs of
  both `scan_finds_only_*` tests; the docs of `TOOL_NAME`, `request` and
  `fixture_channel_order`.
- `tests/conformance.rs`, `gemini`: two comments say "uncaptured" (about lines 5513
  and 5844). `gemini` has no such row. Correct them.
- `src/server.rs` (about line 266): "The largest fixture is a 26 KB litellm capture"
  becomes false. The Responses file has 36455 bytes. The 64 KB limit stays correct.
- `docs/runbooks/bedrock-live-capture.md`: add an SMA-858 entry to "Prior rounds"
  with the effort and the prompt that gave reasoning, and say that no run separates
  the two. Also change step 1 of "Before you commit a capture": a hit in a frame
  checksum of a binary capture is allowed, if the decoded payloads have no hit.
- The mdBook, the READMEs and the changelogs need no edit.

### 5.6 What stays uncovered

- `openai/responses`: text after reasoning, and `reasoning_text.delta`. The
  recording has summary deltas only, in one summary part.
- Both: more than one call after reasoning. Each capture has one call.
- `bedrock`: reasoning with an empty text, redacted reasoning, and reasoning
  between two calls.
- The harness accepts an empty `ReasoningDelta` as evidence. The guard tests close
  this for the two new captures. A floor change can affect all subjects, so it is
  not part of this work.

### 5.7 Expected behaviour

I expect both scenarios to pass with no translator change. This comes from reading
the code. No test has run on the new bytes. **If a scenario fails, the builder
stops and reports the failure.** The builder does not edit the capture or the
translator.

### 5.8 Verification

- `cargo test -p paigasus-helikon-provider-stream-conformance`.
- For each subject, one temporary change of the declared city gives
  `ToolCallsMismatch`. Revert it.
- For each of the two translators, one temporary change that drops the reasoning
  delta fails the scenario. Revert it.
- The CI gate list in `CLAUDE.md`. The PR records the results.

### 5.9 Release and Linear

- The commit type is `test(providers): SMA-858 ...`. The test crate does not
  publish, so release-plz bumps nothing.
- The PR closes SMA-858. It names no other open issue, because Linear closes
  linked issues on merge.

## 6. Left to the builder

- The names of constants and tests, and the exact wording of the comments.

## 7. Spec challenge (Stage 2)

The Opus challenger's verdict: approve with changes, no blockers. It traced both
captures through the translators and the harness, and expects both scenarios to pass.
It ran no test.

Folded in:

- MAJOR: the planned `UNCAPTURED` doc text was false. §5.3 has the correct text.
- MAJOR: the run check had no exact values, and a natural reading fails on correct
  bytes. §5.2 lists the runs.
- MINOR: the `server.rs` comment, more stale comments, the open conditions in §5.4,
  the account-data rule, the cause of the reasoning, the omitted `read_file` tool, the
  endpoints and times, the inline index check, the `_` arm and two limits in §5.6.

Rejected:

- A test that compares the `.raw` file with the `.txt` body (optional finding). Both
  files are fixed records, and the doc comment has the SHA-256. The test would couple
  this crate to a file of another crate.
