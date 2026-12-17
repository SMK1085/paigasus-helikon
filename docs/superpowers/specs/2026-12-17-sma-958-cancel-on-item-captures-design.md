# SMA-958: captures with a multi-item batch for `CancelOnItem`

Linear: SMA-958. Follow-up: SMA-961 (litellm). Parent design:
`docs/superpowers/specs/2026-12-17-sma-900-cancel-on-item-design.md`.

## Intent

The conformance scenario `CancelOnItem` (SMA-900) cancels when the consumer
receives a trigger item. The scenario has test value only when one upstream
event gives the trigger and one or more items after it (a "batch"). Three
subjects had an `UNCAPTURED` row for the scenario: `anthropic`, `openai/chat`
and `litellm`. No captured wire of these subjects gave a batch.

This work gets real captures, and gives each of the three rows an outcome that
the captures support.

## Goals

- `anthropic` serves `CancelOnItem` from a real capture and passes.
- `openai/chat` moves to `DECLINED`, with the probe evidence in this document.
- `litellm` keeps its `UNCAPTURED` row with a new reason and a new follow-up
  issue (SMA-961).

## Non-goals

- No change to any production stream loop. SMA-899 (the litellm and gemini
  cancel gap) is a different issue.
- No fix for the deprecated OpenAI model ids in the repo (see "Side findings").
- No new capture for any other scenario or subject.

## Anti-goals

- A hand-authored or fake-upstream wire for `CancelOnItem`. The ticket asks for
  a capture that meets the provenance rule.
- A gate that is one chunk too late, or a trigger that lands before the batch.
  Both make the scenario pass with no test value.
- A `DECLINED` row that states more than the probes show.

## Constraints

- The provenance rule: CONTRIBUTING.md, "Wire-format fixtures".
- The agent does not read `.env`. Sven ran the capture scripts. The scripts
  saved the response bodies only, with no response headers.
- `UNCAPTURED` and `DECLINED` are checked in both directions. The reasons in
  the subject code are literal strings, copied by hand from `src/declines.rs`.
- Each `UNCAPTURED` row names a follow-up Linear issue (`SMA-<digits>`).

## The probes (2026-12-17)

Sven ran three capture rounds. All responses were HTTP 200, except where the
table says otherwise.

| Subject | Request | Model on the wire | Batch? | What the wire does |
|---|---|---|---|---|
| anthropic | Structured output, zero-property schema | `claude-haiku-5-5` | **Yes** | `input_json_delta` is `""` only; see "anthropic" below |
| anthropic | Structured output, `{"type":"object"}` | `claude-haiku-5-5` | No | The model streams non-blank JSON, so the loop sends the text early |
| openai/chat | Two parallel zero-argument tools | `gpt-4.1-mini-2025-04-14` | No | Each call: one chunk with name and `""`, one chunk with `{}` |
| openai/chat | Time tool and weather tool, parallel | `gpt-4o-mini` | No | Same; the weather arguments come in four chunks |
| openai/chat | Two parallel zero-argument tools | `gpt-5.4-mini-2026-03-17` | No | Same as gpt-4.1-mini |
| openai/chat | One forced zero-argument tool | `gpt-5.4-mini-2026-03-17` | No | Name and `""`, then `{}` |
| openai/chat | Two parallel zero-argument tools | `gpt-5.5-2026-04-23` | No | Same as gpt-4.1-mini |
| openai/chat | One forced zero-argument tool | `gpt-5.5-2026-04-23` | No | Name and `""`, then `{}` |
| openai/chat | Three requests on `gpt-5-mini`, two on `gpt-5` (one of them text then a tool) | none | n/a | HTTP 404: the model is deprecated |
| openai/chat | Round 4: text then a tool, and text only, on `gpt-5.4-mini` and `gpt-5.5` | both | No | One text part or one tool-call field per chunk; usage in its own chunk |
| litellm (Gemini) | Two parallel zero-argument tools | `gemini/gemini-3.8-flash` | No | One chunk per call, name and `{}` together |
| litellm (Gemini) | Time tool and weather tool, parallel | same | No | One chunk per call |
| litellm (Gemini) | One forced zero-argument tool | same | No | One chunk |
| litellm (Gemini) | Text, then a tool call | same | No | Text chunks, then a tool chunk |
| litellm (Gemini) | `reasoning_effort: low`, text answer | same | No | No `reasoning_content`; text chunks only |
| litellm (Gemini) | `reasoning_effort: low`, two tools | same | No | One chunk per call |
| litellm (Anthropic) | Structured output, zero-property schema | `anthropic/claude-haiku-5-5` | No | One `content: "{}"` chunk |
| litellm (Anthropic) | Manual extended thinking | none | n/a | HTTP 400: the model needs `thinking.type: adaptive` |

In every OpenAI and LiteLLM probe that gave a stream (HTTP 200), usage came in its own chunk, after the
`finish_reason` chunk. Rounds 1 to 3 ran six OpenAI requests with HTTP 200, on
four models. All six were tool-call turns. The one text-then-tool request
(`gpt-5`) got HTTP 404. So round 4 adds text turns on the two current models.

**Round 4** (2026-12-17, about 22:55 UTC, all HTTP 200). Four requests: text
then a tool, and text only, on `gpt-5.4-mini-2026-03-17` and
`gpt-5.5-2026-04-23`. No batch. Each text part came in its own chunk (13 to 15
chunks for the text-then-tool turns). The tool call followed as a name chunk
with `""` and then a `{}` chunk. Usage came in its own chunk after the
`finish_reason` chunk. A scan found no chunk with two item-giving fields, and
no chunk with content and usage. So the totals for `openai/chat` are six
tool-call turns on four models and four text turns on two models, all with no
batch.

**The probe record.** The probe scripts (no keys) and a list of each probe
(name, endpoint, model on the wire, UTC time, HTTP status, size, SHA-256) are
committed to
`docs/superpowers/probes/2026-12-17-sma-958-cancel-on-item-probes/`, as for the
earlier probes in that folder. The raw bodies of the probes that are not
fixtures are not committed; the list and the request files are the record. The LiteLLM probes used the pinned 1.98.0 image
(`ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305`).

## Approaches

Sven chose **A** at the brainstorm.

- **A. Probe first, then decide per subject.** Serve what a real capture
  supports. Decline or keep uncaptured what it does not support. Each fixture
  stays true to the vendor that the subject is named after. For litellm the
  vendor is the proxy, so any backend is acceptable.
- **B. As A, but serve `openai/chat` from Gemini's OpenAI-compatible
  endpoint.** This gives in-batch coverage of the chat loop. Rejected: the
  fixture would not be OpenAI's wire, and a reader can take it for OpenAI
  behaviour.
- **C. A fake upstream or hand-authored bytes.** Rejected: the ticket asks for
  a capture.

## Design

### Outcomes

| Subject | Outcome | Trigger | Wire | `gate_after` | Batch |
|---|---|---|---|---|---|
| anthropic | Served, must pass | `FirstNonBlankToken` (new) | `fixtures/anthropic/structured_zero_props.raw` | 7 (after `message_stop`) | `TokenDelta("{}")`, `Finish(Stop)` |
| openai/chat | `DECLINED` | none | none | none | none |
| litellm | `UNCAPTURED`, SMA-961 | none | none | none | none |

Decided by Sven: `openai/chat` is `DECLINED` and `litellm` stays `UNCAPTURED`
with a new issue. Reason: four live OpenAI models gave the same rigid shape.
LiteLLM passes many backends through, so a batch is still plausible there.

**If the observed result differs from this table, the builder stops and
reports to Sven.** Example: anthropic fails, or the control run sees no
follower.

### anthropic

**Why the capture gives a batch.** The request is the synthesized-tool path
(SMA-865). The crate sends the tool `__paigasus_structured_output__` with a
forced `tool_choice`. The model sends `content_block_start` with `input: {}`,
then one `input_json_delta` with `partial_json: ""`, then `content_block_stop`.
So the loop sends no non-blank text before `message_stop`. At `message_stop`
the synthesized-output path gives `TokenDelta("{}")` and then `Finish(Stop)` in
one batch (`terminal_events` in `crates/paigasus-helikon-providers-anthropic/src/stream.rs`).

**The fixture.** Two new files:

- `tests/provider-stream-conformance/fixtures/anthropic/structured_zero_props.raw`:
  the response body, byte for byte. Captured from
  `https://api.anthropic.com/v1/messages`, model `claude-haiku-5-5`, at
  2026-12-17 22:29:10 UTC. 1405 bytes. SHA-256
  `e47697ea25958199803071cb7e863d181a70e27b462dfd2350bacb16e5162b0e`.
  Seven events: `message_start`, `content_block_start`, `ping`,
  `content_block_delta`, `content_block_stop`, `message_delta`, `message_stop`.
- `tests/provider-stream-conformance/fixtures/anthropic/structured_zero_props.request.json`:
  the request, byte for byte. Its tool description is "Return data matching the
  empty_result schema.", which is what the crate sends for a schema named
  `empty_result`.

The source copies are in the session scratchpad
(`/private/tmp/claude-501/s/304554438821/scratchpad/sma958/out/anthropic_structured_zero_props.*`).
Like the other `.raw` files of this suite (the SMA-860 convention, see
`.gitattributes`), the file has no comment header, because a header would
change the bytes that the script serves. The provenance goes in the doc comment
of the test that loads it. The doc comment also records:

- the request header `anthropic-version: 2023-06-01`, as the existing anthropic
  provenance does;
- that the subject's user message ("What is the weather in Paris?") differs
  from the capture's ("Acknowledge this message."). The suite does not read the
  request body.

Removed: nothing. Added: nothing. Changed: nothing.

**The script.** `CancelOnItem` serves the seven captured events, one chunk per
event, with `gate_after: Some(7)` and `Ending::Clean`. The gate holds the end of
the body. The batch comes from the seventh chunk, so the control run sees
`Finish` while the gate holds. This differs from the SMA-900 rule that a served
subject sends its `ZeroArgToolCallCleanStop` bytes. The anthropic
`ZeroArgToolCallCleanStop` capture has no batch, so the scenario uses its own
capture. The doc at the top of `tests/conformance.rs` already says "the bytes of
a captured script", so it needs no change.

**The request.** `request(CancelOnItem)` sets
`model_settings.response_format` to `ResponseFormat::JsonSchema` with the name
`empty_result`, the schema `{"type":"object","properties":{}}` and
`strict: false`. The `ForcedTool` path ignores `strict`
(`translate/response_format.rs`); `false` is my call, so that the request does
not seem to ask for a server-side check. It sets no tools and no
`tool_choice`. The subject's `MODEL_ID` (`claude-sonnet-4-6`) is not on the
forced-choice reject list (`policy.rs`), and extended thinking is off by
default, so the crate takes the `ForcedTool` path. The capture ran on
`claude-haiku-5-5`. The `ZeroArgToolCallCleanStop` capture has the same model
difference.

The doc comment of the anthropic `MODEL_ID` changes. Today it says that the id
"only has to be one the crate accepts". Now the id must also select the
`ForcedTool` path. With a model on the reject list (for example
`claude-sonnet-5-5`), the crate takes the native path, the trigger never
matches, and the run fails with a `Timeout` whose text points at the wrong
cause.

**The trigger.** A new variant:

```rust
/// The first `ModelEvent::TokenDelta` whose text is not empty after trimming
/// whitespace.
FirstNonBlankToken,
```

The existing triggers do not land on the batch. `FirstUsage` matches the
`Usage` from `message_start`. `FirstNamedToolCall` never matches, because the
synthesized block gives no `ToolCallDelta`. A plain "first `TokenDelta`" would
match the blank delta: the translator pushes `TokenDelta { text: "" }` for
`partial_json: ""` on the synthesized block (`stream.rs`, the
`InputJsonDelta` arm).

`cancel_trigger()` returns `Some(CancelTrigger::FirstNonBlankToken)`.
`fixture_finish_reason(CancelOnItem)` stays `None`. `encodes_stop_reason` stays
measured from the bytes: the `message_delta` frame carries
`"stop_reason":"tool_use"`.

**The gate guard test.** Modelled on the openai/responses guard. It asserts:

1. The `CancelOnItem` chunks, concatenated, equal `structured_zero_props.raw`.
2. There are seven chunks.
3. `gate_after` is the index of the chunk that contains `"type":"message_stop"`,
   plus one. The test finds the chunk by its bytes.

4. No chunk before the `message_stop` chunk contains `"text_delta"`, and each
   `partial_json` before it is `""`. So no non-blank text can come before the
   batch, and the trigger can only land on the `message_stop` batch.

A second test, `structured_zero_props_script_is_the_capture_byte_for_byte`,
carries the provenance doc comment (endpoint, model, UTC time, size, SHA-256,
the request file, Removed/Added/Changed). It can be the same test as item 1 if
the builder prefers one test.

**Why the gate guard needs item 4.** The gate is after the last chunk, so it
holds only the end of the body. The control run counts every item before the
stream falls quiet. So the control run cannot prove that the follower comes
from the trigger's own event. Two later changes would make the scenario pass
with no test value: a trigger that also matches a blank delta, or a translator
change that moves the `{}` text out of the `message_stop` batch. Item 4 and the
trigger unit tests (below) guard the first. The comment on the script arm
states the second: the `{}` text and `Finish` come from one
`consume(MessageStop)` call (`terminal_events` in `stream.rs`). bedrock and
openai/responses also gate after the last chunk, so this is not a new risk.

**Trigger unit tests** in `src/lib.rs`: `FirstNonBlankToken.matches` is false
for `TokenDelta("")`, `TokenDelta(" \n")` and a `ToolCallDelta`, and true for
`TokenDelta("{}")`.

**The tables.** Remove the anthropic `CancelOnItem` row from `UNCAPTURED`. Add
no `KNOWN_GAPS` row: the anthropic loop checks `cancel.is_cancelled()` before
each batched yield (SMA-894).

**Mutation check (one time, recorded in the PR).** Remove the per-item
`cancel.is_cancelled()` check in the anthropic batch loop
(`crates/paigasus-helikon-providers-anthropic/src/model.rs:190`, the loop over
the events of one `consume` call). Run the suite. Expect `FinishOnCancel` for
anthropic. Restore the line. The other check, at `model.rs:150`, is in the
end-of-body `finish()` loop. This scenario does not reach it, and this suite
does not test it. That gap is accepted.

### openai/chat

Remove its `UNCAPTURED` row. Add a `DECLINED` row:

Round 4 showed no batch, so this holds.

```rust
// The OpenAI API sends one delta field per chunk: one text part or one
// tool-call entry, and usage in its own chunk. Six tool-call turns on four
// models and four text turns on two models showed this (SMA-958 design,
// "The probes"). The chat loop can still batch for a chunk with content and
// usage, or at `[DONE]` for a tool name with no arguments. Those shapes come
// from OpenAI-compatible servers, not from the OpenAI API.
(
    "openai/chat",
    Scenario::CancelOnItem,
    "the API sends one delta field per chunk and usage in its own chunk",
),
```

The reason describes the wire, not the loop's items. (A name chunk with
`arguments: ""` gives no item at all, so "one item per chunk" would be wrong.)

In the subject, `stream()` returns `Outcome::Declined(...)` with the same
literal for `CancelOnItem`. The comment above it cites this document.
`cancel_trigger()` stays `None`. The final counts in the comment come from the
probe record, after round 4.

### litellm

Keep the row in `UNCAPTURED`. Change its reason and its follow-up:

```rust
(
    "litellm",
    Scenario::CancelOnItem,
    "no probed backend gave two items from one chunk",
    "SMA-961",
),
```

The literal in the subject's `stream()` changes to the same string. The comment
above the row names the probes (Gemini and Anthropic backends, 2026-12-17).
`UNCAPTURED_SCENARIOS` keeps `CancelOnItem`, because the litellm row still
names it.

### The harness fakes

The unit tests in `src/lib.rs` use fake subjects that call the real
`assert_conforms`, so they read the real `DECLINED` and `UNCAPTURED`. Today
the fakes report `CancelOnItem` as uncaptured for "openai/chat" and
"anthropic" (`ON_ITEM_UNCAPTURED`). After the table edits,
`a_conforming_subject_passes` fails with "unexpected uncaptured of
CancelOnItem" and "CancelOnItem is pinned as declined". The fix:

- The "openai/chat" fake declines `CancelOnItem` with the new `DECLINED`
  literal.
- The fake declares a trigger only when it serves `CancelOnItem`, that is,
  when the pair is neither declined nor uncaptured. Today it sets
  `Some(FirstUsage)` whenever no uncaptured row exists. With a declined pair
  that gives a declared trigger for an unserved scenario, and the stale-trigger
  check fails.
- The "anthropic" fake: its tests panic earlier, so they stay green either way.
  It still reports a stale uncaptured state. The builder changes it to match
  the real table (served, or not reached), and states the choice in the PR.
- The two doc comments in `src/lib.rs` that describe the fakes' `CancelOnItem`
  state change to match.

### Docs

- The doc comment of `CancelTrigger` lists the new variant and names
  anthropic's use of it.
- The crate doc at the top of `src/lib.rs` cites this design next to the
  SMA-900 design.
- The comment above the `CancelOnItem` rows in `declines.rs` changes: it says
  today that no captured stream gives a batch for the three subjects.
- The mdBook: a test-only change, so it needs no edit. The builder confirms that
  no book page lists the `CancelOnItem` subjects or the trigger variants.
- READMEs: no public surface changes, so no edit.

### Files

- `tests/provider-stream-conformance/src/lib.rs`: the new trigger variant, its
  unit tests, the fakes in the `tests` module, and the doc comments.
- `tests/provider-stream-conformance/src/declines.rs`: the three table edits
  and the comment.
- `tests/provider-stream-conformance/tests/conformance.rs`: the anthropic
  script, request, `MODEL_ID` doc, trigger, `stream()` and guard tests; the
  openai/chat and litellm `stream()` literals and comments.
- The two new fixture files.
- `docs/superpowers/probes/2026-12-17-sma-958-cancel-on-item-probes/`: the
  probe scripts, the request files and the probe list.

### Commit type

`test(providers): SMA-958 …`. The change touches only the test crate
`provider-stream-conformance`, which does not publish. So release-plz bumps
nothing.

## Side findings

- OpenAI returned 404 "deprecated" for `gpt-5-mini` and `gpt-5`. The repo uses
  `gpt-5-mini` 75 times in 41 files (fixtures, docs and live tests). The existing
  fixtures stay valid as captures. But a live test or example with that model
  now fails. Proposed: a separate Linear issue.
- `thinking.type: enabled` returns 400 for `claude-haiku-5-5`. The API asks for
  `adaptive`. This did not change any result here.

- The probes include real parallel tool-call streams for `openai/chat` (four
  models) and `litellm` (Gemini). These could close the SMA-859 rows for
  `ParallelToolCallCleanStop`. That is a non-goal here; a comment on SMA-859
  records it.
- SMA-961 can try the LiteLLM Anthropic thinking probe again with
  `thinking.type: adaptive`. A comment on SMA-961 records it.

## Spec challenge (Stage 2)

The Opus challenger's verdict: approve with changes, no blockers. It traced
both anthropic runs against the capture and the code. It confirmed that the
scenario passes, and that removing `model.rs:190` gives `FinishOnCancel`.

Folded in:

- MAJOR: the harness fakes read the real tables and would go red. Added "The
  harness fakes".
- MAJOR: the openai/chat `DECLINED` row stated more than the probes showed (no
  text turn on a live model, wrong counts, a reason that mixed wire chunks and
  loop items). Added round 4, corrected the counts, and changed the reason to
  describe the wire.
- MAJOR: nothing durable guarded against a trigger that lands before the batch.
  Added gate guard item 4, the trigger unit tests and the script-arm comment.
- MINOR: named the mutation target (`model.rs:190`), and accepted the
  `finish()` gap.
- MINOR: the anthropic `MODEL_ID` doc; `strict: false`; the provenance details
  (no-header convention, `anthropic-version`, the different user message); a
  committed probe record; stale doc comments; notes for SMA-859 and SMA-961.

Answered, no change: SMA-961 exists (Low, Backlog). The text-then-tool probe
was not dropped on purpose; round 4 adds it.

## Left to the builder

- Whether the byte-for-byte test and the gate guard test are one test or two.
- The exact wording of the comments, within the reasons given here.
- The doc text of the new trigger variant.
