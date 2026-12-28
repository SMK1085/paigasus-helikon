# SMA-859: parallel tool-call captures for four conformance subjects

- **Linear:** SMA-859 (follow-up of SMA-567)
- **Date:** 2026-12-28
- **Branch:** `feature/sma-859-capture-a-parallel-tool-call-stream-for-five`
- **Parent designs:** `2026-11-24-sma-860-zero-arg-captures-design.md` and
  `2026-12-18-sma-961-litellm-batch-capture-design.md`

## 1. Intent

`ParallelToolCallCleanStop` runs on real bytes for `gemini` and `litellm` only.
Four subjects are in the `UNCAPTURED` table: `anthropic`, `bedrock`,
`openai/chat` and `openai/responses`. Also, the `ToolCallCleanStop` scripts of
`anthropic` and `openai/chat` cite hand-written files as their provenance. This
work replaces both with captures. The ticket title says five subjects. The fifth
is `litellm`, which PR #497 closed.

## 2. Goals, non-goals, anti-goals

**Goals**

- G1. The four subjects serve `ParallelToolCallCleanStop` from a committed
  capture, byte for byte.
- G2. `anthropic` and `openai/chat` serve `ToolCallCleanStop` from a committed
  capture, byte for byte.
- G3. No comment in the suite cites `parallel_tool_use.txt`,
  `tool_use_then_continuation.txt` or `chat_parallel_tool_calls.txt` as the
  source of a served shape.
- G4. The four `UNCAPTURED` rows are removed.
- G5. The suite and the ticket record that no probe gave interleaved arguments.

**Non-goals**

- No change to a production crate, its tests or its fixtures. The three
  hand-written files stay. Unit tests of the provider crates use them, and their
  headers already say that they are hand-authored. A change there would make
  release-plz release those crates.
- No interleaved script (see §4).
- No change to the `ReasoningCleanStop` rows (SMA-858).
- No change to the other hand-authored scripts, for example the Bedrock and
  Responses `ToolCallCleanStop`.

**Anti-goals**

- An invented fixture for interleaved arguments.
- An edited capture that has the label CAPTURED and no record of the edit.
- A changed translator or a changed capture to make a test pass.

## 3. Approaches

- **A. Commit each `.raw` file, read it with `include_bytes!`, and send each
  frame unchanged (chosen by Sven, 2026-12-28).** The script and the file cannot
  differ. SMA-961 does this for `litellm`. Bedrock needs a split by binary frame.
- **B. Commit each `.raw` file and copy its payloads into constants.** SMA-860
  does this. The payloads are visible in the source. But it adds many literals,
  and a guard test must compare them with the file.
- **C. Move the rows to `DECLINED`.** No capture is necessary. But the reason
  would be false, because these providers do send parallel calls.

## 4. The captures

Sven ran 14 probes on 2026-12-28. The record is
`docs/superpowers/probes/2026-12-28-sma-859-parallel-tool-call-probes/`. Each
request offers one tool, `get_weather`, with one required string `city`. No
request sets a tool choice.

| File under `fixtures/` | Model on the wire | UTC | Bytes | Frames | SHA-256 |
|---|---|---|---|---|---|
| `anthropic/single_tool_call.raw` | `claude-haiku-5-5` | 19:55:03 | 1794 | 10 | `68d0a4e7f256859a670ebb4936dc1c394ab8bb2ed28c37d646337d7fa0d8dc72` |
| `anthropic/parallel_tool_calls.raw` | `claude-haiku-5-5` | 19:55:04 | 2637 | 16 | `4734abe9376f5862b7b8d7058bd8017442eefc9d57a12b28e8151555d5745b0a` |
| `bedrock/parallel_tool_calls.raw` | `eu.anthropic.claude-haiku-5-5` (URL) | 19:55:16 | 3082 | 15 | `c1f7c74bd01db0b9ba57c74de46f5d310c37b49250ff15f20619a2ac32723074` |
| `openai_chat/single_tool_call.raw` | `gpt-5.4-mini-2026-03-17` | 19:55:07 | 2998 | 9 | `31c44c322db37344c92b82508f59df535cd873b6a20681393cd064efd5e98283` |
| `openai_chat/parallel_tool_calls.raw` | `gpt-5.4-mini-2026-03-17` | 19:55:08 | 4723 | 14 | `3695fb64579712be8f5c9a58d095b2fc59d80cd81b0a472ea773bebdf3fde847` |
| `openai_responses/parallel_tool_calls.raw` | `gpt-5.4-mini-2026-03-17` | 19:55:11 | 7526 | 11 | `49446f245aa30c836d3c998c41a9d0cabdc74470ca035bd2b9d52729473be4fc` |

Each request is next to its body as `<name>.request.json`. Removed: nothing.
Added: nothing. Changed: nothing.

**Findings**

1. **No interleaved arguments.** In all 12 parallel probes, the first call is
   complete before the second call starts. The probes cover `claude-haiku-5-5`
   (direct and Bedrock), `gpt-5.4-mini`, `gpt-5.5` and `gpt-4.1-mini`. This does
   not prove that a provider never interleaves.
2. **Anthropic and Bedrock** send each call as a block start, an empty argument
   delta, three fragments and a block stop. The two blocks have index 0 and 1.
   Anthropic also sends one `ping` after the first block start.
3. **OpenAI Chat** sends the name with `""`, then the argument fragments. The
   parallel capture has four fragments per call, with `index` 0 and 1, and the
   role comes in its own chunk. The single capture has five fragments at `index`
   0, and the role and the call start share one chunk.
4. **OpenAI Responses** sends one complete argument delta per call, then
   `arguments.done` and `output_item.done`. The `response.completed` event
   repeats both calls in `output`.
5. The argument text has a space after the colon (`{"city": "Berlin"}`) in each
   capture except the OpenAI Chat single call.

**What the captures add.** Each parallel stream has two calls to the same tool with
different ids and arguments. So a translator that mixes the arguments, omits the
name of a call, or emits a Responses call twice fails the suite.

**What stays uncovered.** Interleaved arguments (the SMA-550 and SMA-566 bug
class) have unit tests on hand-authored events only. A translator that gives a
call the name of the other call also passes, because both names are
`get_weather`. The suite keeps no row for interleaved arguments, because its tables record scenarios and not shapes. §5.5 records it.

## 5. Design

### 5.1 Frame split

- **SSE.** The `litellm` module has a private helper `captured_frames`. It
  splits a body after each blank line. Move it to the top level of
  `tests/conformance.rs`, so that the `litellm`, `anthropic`, `openai_chat` and
  `openai_responses` modules use one helper. All new SSE captures use LF.
- **Bedrock.** Add `pub fn split_frames(raw: &[u8]) -> Vec<Vec<u8>>` to
  `src/eventstream.rs`. It uses `MessageFrameDecoder` in the way that
  `decode_frames` does, and slices the input by the cursor movement. So the
  decoder checks both CRCs, and the code reads no length by hand. It panics if a
  frame does not decode or if the input ends inside a frame. Unit tests: two
  concatenated frames give the two original buffers; a cut frame panics; a frame
  with one changed byte panics.

The Bedrock script thus sends the wire bytes, with the original headers and
CRCs. The earlier Bedrock captures are encoded again by `frame_raw`. That stays
as it is.

### 5.2 Scripts

| Subject | Scenario | Script | Finish | Calls |
|---|---|---|---|---|
| `anthropic` | `ToolCallCleanStop` | single capture | `ToolCalls` | Berlin |
| `anthropic` | `ParallelToolCallCleanStop` | parallel capture | `ToolCalls` | Berlin, Paris |
| `bedrock` | `ParallelToolCallCleanStop` | parallel capture | `ToolCalls` | Berlin, Paris |
| `openai/chat` | `ToolCallCleanStop` | single capture | `ToolCalls` | Berlin |
| `openai/chat` | `ParallelToolCallCleanStop` | parallel capture | `ToolCalls` | Berlin, Paris |
| `openai/responses` | `ParallelToolCallCleanStop` | parallel capture | `ToolCalls` | Berlin, Paris |

Each script has `gate_after: None` and `Ending::Clean`.

- `fixture_calls` for the parallel scenario returns two `get_weather` calls,
  Berlin first.
- `fixture_calls` for `ToolCallCleanStop` returns `&[]` today, so the suite does
  not compare the arguments. For the two single captures it returns the one
  Berlin call. The harness permits this: `floor_violation` compares every
  non-empty list. `openai_chat` has a `_ => &[]` arm, so the compiler does not
  report a missing scenario there.
- `request()` sends the tool and the user message of the matching capture. In
  `anthropic`, `ToolCallCleanStop` shares its tool arm and its Paris message with
  `ThinkingToolCallCleanStop`. Split the arm. The thinking request does not
  change.
- `stream()` no longer returns `Uncaptured` for the parallel scenario.
- `encodes_stop_reason` stays measured from the bytes.

### 5.3 Helpers that lose their source

`ToolCallCleanStop` no longer uses the hand-built frames, but other scenarios
and the marker tests do.

- `anthropic`: `tool_use_start_at` stays for `ThinkingToolCallCleanStop`. Its doc
  cites the source of that scenario, `thinking_text_tool_use.txt` line 141
  (CAPTURED), and keeps the note that it drops `caller`.
- `anthropic`: remove `tool_use_start` and `input_json_delta`. Only the marker
  test would still use them. The compiler gives no warning for this. The marker
  test uses the `_at` forms, and the useful doc text moves to those.
- `openai_chat`: `tool_call_start` and `tool_call_args` stay for
  `FragmentedToolName`. They already cite the CAPTURED
  `tool_call_stream_fragmented_name.txt`. Remove only the mentions of
  `chat_parallel_tool_calls.txt`. Do not cite the new captures there: their
  continuation chunks have no `type` key, and `tool_call_args` sends one.

### 5.4 Guard tests

One test for each of the six captures. The doc comment is the provenance record:
label CAPTURED, endpoint, wire model, UTC time, request file, byte count,
SHA-256, finding, and the "Removed / Added / Changed: nothing" line. It says that
no test checks the SHA-256, and that the file has no header, as in the SMA-860
`.raw` convention (see `.gitattributes`).

The script comes from the file, so a comparison with the file alone cannot fail.
Each test asserts these facts:

- The byte count and the frame count of §4.
- The script's chunks, joined, equal the file. This cannot fail while the script
  reads the file. It protects against a later change of the script source, and
  the test doc says so.
- Exactly one frame carries the stop-reason marker of the subject.
- For a parallel capture: the test parses the JSON and reads the call index of
  each frame that has one. The sequence is one or more 0, then one or more 1, and
  nothing else. This records finding 1 for the committed bytes.

| Subject | Call index |
|---|---|
| `anthropic` | `index` of the `content_block_*` events |
| `bedrock` | `contentBlockIndex` |
| `openai/chat` | `choices[0].delta.tool_calls[0].index` (not `choices[0].index`) |
| `openai/responses` | `output_index` (`response.completed` has none at the top level) |

For Bedrock, the test also decodes the file with `decode_frames` and checks the
event types in order.

### 5.5 Tables and docs

- `src/declines.rs`: remove the four rows and their comment, and remove
  `ParallelToolCallCleanStop` from `UNCAPTURED_SCENARIOS`.
- `src/lib.rs` mock subjects: remove `PARALLEL_UNCAPTURED` and its six uses:
  `BEDROCK_UNCAPTURED`, the `openai/chat` and `anthropic` arms of
  `Subject::conforming`, `a_pinned_uncaptured_pair_that_stopped_happening_fails`,
  `an_uncaptured_outcome_for_a_declined_pair_fails` and
  `a_declined_outcome_for_an_uncaptured_pair_fails`. Each test keeps its purpose.
- `src/lib.rs`: the trait doc of `fixture_calls` says "Every other scenario
  returns `&[]`". Change it: another scenario can declare its calls, and the
  floor then compares them.
- `src/lib.rs`: the doc of `Scenario::ParallelToolCallCleanStop` says that the
  served captures send the calls one after the other, and that no capture has
  interleaved arguments. The crate doc cites this design.
- `src/eventstream.rs`: the module doc names `split_frames` as the second way to
  serve a real stream.
- `tests/conformance.rs`: read the four module docs in full and correct each
  statement that the captures make false. A search is not sufficient. Known
  places (lines before the change):
  - `bedrock`: 70-80, 94-97, 103-107, 117-121 and 406-410. Each says or implies
    that there is one captured scenario.
  - `openai_chat`: 1734-1738 (source types), 1751-1754, 1800-1805 ("Only one
    index value is ever in play"), 1979 and 2027-2029 (no uncaptured row stays).
  - `anthropic`: 3312-3320 (the closed list of captures), 3365-3373, 3477-3490,
    3513-3525, 3737-3739, 3995-4001, 4167-4168 and 4230.
  - `openai_responses`: "Fixture provenance", and 5925-5928.
- The mdBook, the READMEs and the changelogs need no edit. The change is
  test-only.

### 5.6 Expected behaviour

I expect each scenario to pass with no translator change. This comes from
reading the code. No test has run on the new bytes. **If a scenario fails, the
builder stops and reports the failure.** The builder does not edit the capture
or the translator.

### 5.7 Verification

- `cargo test -p paigasus-helikon-provider-stream-conformance`.
- One time for each of the six scripts, recorded in the PR: a temporary change of
  one declared city to Rome gives `ToolCallsMismatch`. Revert it.
- One time for each of the four translators (`openai` has two), recorded in the
  PR: a temporary change that gives the arguments of the second call to the first
  call fails the parallel scenario. Revert it.
- The CI gate list in `CLAUDE.md`.

### 5.8 Release and Linear

- The commit type is `test(providers): SMA-859 ...`. The test crate does not
  publish, so release-plz bumps nothing.
- The PR closes SMA-859. A comment on the ticket records finding 1.
- The builder does not name another open issue in the PR title, the PR body or a
  commit message, because Linear closes linked issues on merge.

## 6. Left to the builder

- The names of constants and tests.
- The exact wording of the comments.

## 7. Spec challenge (Stage 2)

The Opus challenger's verdict: approve with changes, no blockers. It traced the
six captures through the translators and the harness, and expects each scenario to
pass. It ran no test.

Folded in:

- MAJOR: the no-interleave assertion had no key, and two natural keys fail on
  correct bytes. §5.4 now names the key for each subject.
- MAJOR: §5.2 had an open condition that the code already answers. Removed.
- MAJOR: §5.3 told the builder to cite a wrong source for `openai_chat`.
  Corrected.
- MINOR: exact stale-comment places, two unused helpers, the third hand-written
  file, two inexact findings, one coverage claim that was too wide, one mutation
  per translator, the split request arm, the decoder-based `split_frames`, the
  mock-test list and the `.raw` header note.
- QUESTION: "five subjects" is now explained in §1.

Rejected: nothing.
