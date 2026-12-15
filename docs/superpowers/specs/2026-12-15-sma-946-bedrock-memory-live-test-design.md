# SMA-946: Make the Bedrock live test `live_typed_memory_native_structured_after_round` stable

- Linear: [SMA-946](https://linear.app/smaschek/issue/SMA-946/bedrock-live-test-live-typed-memory-native-structured-after-round)
- Related: SMA-844 (typed memory tool, spec `2026-11-22-sma-844-bedrock-native-memory-tool-design.md`), SMA-839 (native structured output), SMA-847 (the model calls the structured-output anchor)
- Crate: `paigasus-helikon-providers-bedrock`, file `tests/live.rs` only

## 1. Problem

The live test `live_typed_memory_native_structured_after_round` fails in
about one third of the runs on Claude Sonnet 5.5. The test sends one request
and expects JSON with a `capital` key. In the failed runs the model gives no
text. It calls the `memory` tool again.

## 2. Evidence

Probe runs: Claude Sonnet 5.5 (`eu.anthropic.claude-sonnet-5-5`),
`eu-central-1`, 2026-12-15, `origin/main` at `bcd3298f`. A scratch probe sent
the exact request of the test: the user message, one `memory` `view` call,
the result `Directory: /memories\n(empty)`, the typed `memory` tool, the
`Capital` JSON schema and 1024 output tokens. The probe printed the text,
each tool call with its arguments, and the finish reason.

| Sample | Request | Runs | Runs without JSON |
|--------|---------|------|-------------------|
| Sven, `main` (Linear) | the test request | 50 | 20 |
| Sven, SMA-936 branch (Linear) | the test request | 50 | 18 |
| S1 | the test request | 20 | 4 |
| S2 | the test request, then a loop that answers each call with `OK` | 20 | 9 in round 1, 0 of 9 in round 2 |
| S3 | the test request with `ToolChoice::None` | 10 | 0 |
| S4 | the user message without "look in your memory directory" | 10 | 0 |
| S5 | the test request without a response format | 10 | 0 (no tool call, text answer) |
| S6 | the test request with a generic `memory` tool (no provider type, with a free-text `file_text` property) | 20 | 0 |

S1 and S2 together: 13 of 40 first rounds gave no JSON (33%). Together with
the Linear data: 51 of 140 (36%).

Facts from the 13 failed first rounds of S1 and S2:

- Each one is exactly one `memory` call with the `create` command, for
  example `{"command": "create", "path": "/memories/progress.md",
  "file_text": "Task: capital of France. Memory was empty at start. Answer: Paris.\n"}`.
- Each one has the finish reason `ToolCalls`, no text, and no stream error.
- No run called the placeholder tool (`paigasus_structured_output`).

In S2 the probe answered the `create` call with `OK` and sent the next
round. Each of the 9 second rounds gave `{"capital":"Paris"}` with no tool
call.

The Linear runs used the unchanged test. That test panics on a stream error,
so this spec does not know if all 38 Linear failures have the same shape.
See question Q3.

## 3. Cause

### 3.1 What was observed

The model writes a progress note to its memory directory before it gives
the JSON answer. The note occurs only when two conditions are true together:

- The request sends the typed `memory` entry (`memory_20250818`). With a
  generic `memory` tool that has a free-text property, 0 of 20 runs wrote a
  note (S6).
- The request asks for structured output (`outputConfig`). Without a
  response format, 0 of 10 runs called a tool (S5).

At a rate of 33% per run, 0 of 20 has a probability of about 0.03%, and
0 of 10 has a probability of about 2%. Both are strong evidence that each
condition is necessary.

### 3.2 Probable drivers (not verified on Bedrock)

- The Anthropic memory tool documentation says that the API adds a memory
  protocol to the system prompt when the typed tool is present. The protocol
  tells the model to record its progress in the memory directory. No trace
  shows that Bedrock adds the same text. S6 agrees with it: the typed entry
  is necessary, a generic tool with the same purpose is not enough.
- S5 shows that the structured format makes the note much more likely. A
  probable reason: the schema allows only `{"capital": ...}`, so the model
  cannot add prose about the empty memory. The note text ("Memory was empty
  at start. Answer: Paris.") is close to the prose answer of S5. S6 shows
  that this alone is not enough: the model does not use a free-text tool
  field for it when the typed entry is absent.

### 3.3 Why this is not a provider fault

When the caller sets no tool choice and a typed tool is sent, `build_native`
sends no tool choice (`toolChoice` is null and the additional fields have no
`tool_choice`). The Bedrock default is `auto`. Under `auto` a tool call is a
valid answer. The provider handles it correctly: it emits the call and
`Finish(ToolCalls)` with `synthesizing = false`, and no error. An agent loop
runs the call, sends the result, and gets the JSON in the next round (S2).

The fault is in the test. It assumes that one round after a tool result
always gives the final answer. That is not true for a tool that the model can
call again.

## 4. Decision

Change the test, not the provider. The test drives a short tool loop, as an
agent does.

### 4.1 The loop

The loop has the shape of `cache_run` in
`crates/paigasus-helikon-providers-anthropic/tests/live.rs`. It uses the
public `paigasus_helikon_core::ModelTurnAccumulator` for each round, so that
the history of round 2 is the history that an agent sends. The accumulator
groups arguments by `call_id`, rejects arguments that do not parse, rejects a
tool turn with no `Finish`, and keeps the provider data (the Claude family
keeps the position records). So the test also covers the replay of the
position records on the typed native path.

1. Round 1 sends the request of today: the memory round, the typed `memory`
   tool, the `Capital` schema, no tool choice, 1024 output tokens.
2. Each round collects the stream with `ModelTurnAccumulator` and calls
   `finish()`. An `Err` event in the stream, or an `Err` from `finish()`,
   fails the test at once.
3. **Continue** to the next round only when all of these are true:
   - the turn has at least one tool call,
   - each tool call names `memory`,
   - the finish reason is `ToolCalls`.

   Text in the same turn is permitted. It is model behavior: the model can
   give its answer and then write a note. The test prints such a turn.

   To continue, the test appends the items of the turn (`turn.items`) to the
   history, then one `ToolResult` for each call, with the text `OK`. S2 used
   `OK`, so this result text has evidence.
4. **Stop with a pass** on the first turn that has no tool call, the finish
   reason `Stop`, and text that parses as JSON with a `capital` key.
5. **Fail at once**, and print the turn, on any other turn. Examples:
   - no tool call and text that is empty, only whitespace, or not JSON with
     a `capital` key,
   - a finish reason that is not `Stop` (no tool call) or not `ToolCalls`
     (with a tool call), for example `Length` or `ContentFilter`,
   - a tool call to a name that is not `memory`. A call to
     `paigasus_structured_output` (the placeholder of SMA-844 section 5.7)
     gets its own message that names that section. The test matches the
     literal name, because `translate::tools` is not public. A comment names
     `src/translate/tools.rs`. The test also matches the legacy name
     `__paigasus_structured_output__`.
6. The loop allows at most 3 rounds. If round 3 also gives a valid `memory`
   turn, the test fails and prints each round.

Each run prints one stable line, for example
`[live] SMA-946 rounds=2 notes=[create]`. With this line a later run can see
a change in the note rate, which the loop would otherwise hide.

The test keeps its name, so the run commands in the module comment and in
earlier PR bodies stay valid. Its doc comment states the loop, the reason
(the note of section 3), the limits of the evidence (Sonnet 5.5 only), and
names SMA-946.

### 4.2 The cap of 3 rounds

S2 needed at most 2 rounds in 20 of 20 runs. One more round permits a second
note (for example a `str_replace` on the same file). A model that writes
notes without end still fails the test, and that is a correct failure.

### 4.3 Rejected options

- **Ask the model not to write notes** (a changed prompt or a system
  message). This works against the memory protocol, so it can only lower the
  rate. S4 removed the memory instruction from the user message and gave
  0 of 10. That is strong evidence of a lower rate, but not of a rate near
  zero. Also, the first message of the test would then not match turn 1 of
  `live_typed_memory_two_turns`.
- **`ToolChoice::None`** (S3: 0 of 10). On the native path, `None` with a
  structured format sends no typed tool. After a tool round it sends the
  anchor with `synthesizing = true` (SMA-844 section 5.8). The test then no
  longer tests what its name says: structured output with the typed tool
  present after a memory round. (`live_typed_memory_none_after_round` has no
  response format, so it covers a different branch: the typed tool plus
  `tool_choice: none`.)
- **Change the provider** (for example drop the typed tool, or force a text
  answer, on a structured round after a tool round). The provider has no
  fault. Each of these would remove a valid model action from every user of
  the typed memory tool.
- **Accept a known failure rate** (the second option in the Linear issue).
  A live test that fails one run in three gives no signal. The loop removes
  the cause.

## 5. Scope

In scope:

- `crates/paigasus-helikon-providers-bedrock/tests/live.rs`: the loop of
  section 4.1 in `live_typed_memory_native_structured_after_round`, a helper
  for one round that returns the `ModelTurn` and the finish reason, and the
  doc comment.

Not in scope:

- Provider source code (`src/`). No change.
- `live_typed_memory_two_turns`. Turn 2 has the same single-round
  assumption, but no response format. S5 gave 0 notes in 10 runs. That
  bounds the rate only to below about 26% (95% confidence). See Q1.
- `nova_1_underscore_tool_round_trip`. Turn 2 asserts `Finish(Stop)` after a
  tool round while tools are still present. It runs on a different model and
  has no typed tool. See Q1.
- SMA-847. It is about the anchor, which this request does not send.
- README and mdBook. See Q2.

## 6. Verification

- `cargo test -p paigasus-helikon-providers-bedrock --test live --no-run`
  and the CI gates (`fmt`, `clippy --all-targets -D warnings`). The live test
  is `#[ignore]`, so CI does not run it.
- Live, Sonnet 5.5, `eu-central-1`: run the changed test 30 times. Record
  how many runs needed 1, 2 or 3 rounds.
  - Pass condition: 30 of 30 pass, and at least 5 runs needed 2 or more
    rounds (so the loop was exercised). At a rate of 33% for round 1, about
    10 runs are expected to need round 2. If fewer than 5 runs need it, run
    more until 5 do.
  - A single failure stops the work for a new analysis.
  - What 30 of 30 proves: the remaining failure rate is below about 10% (95%
    confidence). The round-2 results of these runs are pooled with S2 (0 of
    9). With about 19 round-2 observations and no second note, the rate of a
    second note is below about 16%, and the rate of a run that needs more
    than 3 rounds is much lower. The PR body states these bounds. It does
    not claim a failure rate of zero.
- Live, Opus 5.5: run the changed test 10 times. The gate
  `uses_native_path_without_thinking` also runs the test on Opus 5.5, and
  the cap of 3 comes from Sonnet 5.5 data. Pass condition: 10 of 10. If the
  Opus 5.5 inference profile is not available in `eu-central-1`, the doc
  comment says that the test was not measured on Opus 5.5.
- Live: run the test once on a model that uses the forced-tool path (for
  example `eu.anthropic.claude-sonnet-4-6`) and confirm that it still skips.
- The PR body records the samples of section 2 and the results above.

## 7. Release effect

`tests/live.rs` is in the packaged crate (the crate has no `include` or
`exclude`). release-plz gives the crate a patch bump for the `test` commit,
and the facade follows. No version is bumped by hand.

## 8. Open questions for Sven

- **Q1.** Change `live_typed_memory_two_turns` (turn 2) and
  `nova_1_underscore_tool_round_trip` in the same way? Proposed answer: no.
  Neither failed in the samples. File a follow-up issue only if one of them
  fails in a later live run.
- **Q2.** Add one sentence to the "Provider tool types" section of the
  Bedrock README? The sentence would say: with the typed memory tool and a
  response format, Claude Sonnet 5.5 can write a memory note before it
  answers, so a caller of `Model::invoke` must handle `Finish(ToolCalls)`; an
  agent loop does this already. Proposed answer: yes. This documents model
  behavior, not a provider change. No mdBook change.
- **Q3.** Did the 38 failures of the Linear runs have the same shape (one
  `memory` `create` call, `ToolCalls`, no error)? Which inference profile
  and region did those runs use (`eu.`, `global.` or `us.`)? The answer
  does not change the decision, but it confirms that section 2 covers all
  failures.

## 9. Decisions (Sven, Gate 1, 2026-12-15)

Sven approved this spec with these answers. They replace the proposed
answers in section 8 and change the scope in section 5.

- **Q1.** Yes. `live_typed_memory_two_turns` (turn 2) and
  `nova_1_underscore_tool_round_trip` also get a bounded loop. The plan
  must define the continue rule for each test. The Nova test has no memory
  tool, so the memory-only rule of section 4.1 does not apply to it
  unchanged. Each test needs its own live sample in the verification.
- **Q2.** Yes, and in the mdBook too. Add the sentence to the "Provider tool
  types" section of the Bedrock README and to the matching mdBook page.
  `mdbook build docs/book` must stay clean.
- **Q3.** The 38 failures come from the SMA-936 live runs (20 of 50 on
  `main`, 18 of 50 on the SMA-936 branch), on Claude Sonnet 5.5 in
  `eu-central-1`. The failures that were read had the same shape: a memory
  call and no JSON answer. The inference profile ID was not recorded.
