# SMA-873: live traces of the malformed-output stop reasons

Status: draft 2, 2026-11-29, after the spec challenge. Size: a small change.
One part depends on the probe results.

## Intent

SMA-870 added `FinishReason::MalformedOutput(raw)` and a loop rule for six
provider stop reasons. Its tests use hand-built data, marked
`SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870)`. This work gets real
traces, so that the tests show what a real stream sends next to each stop. If a
value does not occur, a written record of the attempts replaces the trace.

The six values:

- Bedrock: `malformed_tool_use`, `malformed_model_output`.
- Gemini: `MALFORMED_FUNCTION_CALL`, `UNEXPECTED_TOOL_CALL`,
  `TOO_MANY_TOOL_CALLS`, `MALFORMED_RESPONSE`.

## Goals

- One round of live probes that uses ideas the 2026-11-28 round did not try.
  The ideas that round tried are in SMA-873's agent notes and in the SMA-870
  spec, section 2.
- For each value: a captured fixture plus a fixture test, or an entry in the
  probe record.
- For each hit, answers to the SMA-873 questions, taken from the wire bytes
  (see "Answers table").

## Non-goals

- More than one round of probes. Sven decided this on 2026-11-29.
- A change to the SMA-870 loop rule. A new shape becomes a Linear issue.
- Reusable probe tooling in the repo.

## Anti-goals

- An account ID, an ARN, an API key, an SSO session name or a project number
  in a fixture, in the probe record, or in any text that the probe scripts
  print.
- A fixture that claims CAPTURED but has an edit that its header does not
  record.
- A secret on a command line or in a URL.

## Approaches

- **A. Throwaway scratchpad scripts (chosen by Sven).** Two Python scripts in
  the session scratchpad, one per provider. Sven runs each with `!`. The probe
  code is not kept. The record keeps the prompts and results.
- **B. Committed `#[ignore]` Rust probe tests.** Not chosen. They add code that
  CI never runs, they are slower to change between calls, and the Rust SDK
  also hides the raw Bedrock bytes.

## Design

### Probe scripts (scratchpad, not committed)

- Run with `uv run --with botocore` (Bedrock) or plain `python3 -I`
  (Gemini, standard library only).
- `bedrock_probe.py` signs a raw HTTPS `POST /model/{id}/converse-stream` with
  botocore `SigV4Auth`. The credentials come from the AWS profile
  `maip-dev-admin`, region `eu-central-1`. The model ID is URL-encoded in the
  path, and the signature uses the encoded path. The script saves the response
  body bytes unchanged. Model and profile IDs are used, never ARNs.
- `gemini_probe.py` posts to `streamGenerateContent?alt=sse`. It reads the key
  from the repo `.env` inside the script and sends it only in the
  `x-goog-api-key` header.
- **Printed output.** For each call the scripts print only: model ID, idea
  label, HTTP status, error code (Bedrock `__type` or `:exception-type`, Gemini
  `error.status`), stop reason, the `:message-type` values seen, and whether
  `finishMessage` is present. They never print a message body, an ARN, a
  header or an error message. Full bodies stay in the scratchpad.
- Each request and response is written to disk when it arrives. Each call has
  a 120-second timeout.
- **Smoke call.** Each script starts with one replay of the SMA-860
  zero-argument request. It does not count toward the budget. If it fails, the
  script stops.
- **Script defects.** A provider result (HTTP 4xx from the model, a stop
  reason, a stream error) is recorded and not retried. A defect in the script
  (bad signature, wrong URL, expired SSO session) is fixed, and the affected
  calls run again. This is still the same round.
- **Model selection.** A separate listing step runs first (Bedrock
  `ListFoundationModels` and inference profiles, Gemini `models.list`). It
  prints only model IDs. I then write the model list into the probe scripts.
  A listed model can still be refused. A refusal is a recorded result.

### Requests that the SDK can send

A fixture is useful only if a `ModelRequest` can produce the same wire request.
Each probe body is built from a named `ModelRequest`:

- Bedrock structured output uses the request that
  `crates/paigasus-helikon-providers-bedrock/src/translate/response_format.rs`
  makes: the tool `__paigasus_structured_output__`, the description
  "Return data matching the {name} schema.", the schema after
  `rewrite_tool_schema(.., Ruleset::Strict)`, and a forced `toolChoice`. I run
  the public `rewrite_tool_schema` one time and paste its output.
- Families: the SDK forces `toolChoice` only for Anthropic, Mistral and Nova
  (`family.rs`). It sends no `toolChoice` to Llama. Sonnet 5.5 and Opus 5.5 use
  `outputConfig`, not the synthesized tool. The probes follow these rules.
- Gemini structured output uses `responseMimeType` plus `responseSchema`, with
  no tools, as `translate/response_format.rs` sends.

A hit from a request that the SDK cannot send (idea G2 below) gets a probe
record entry, not a fixture.

### Call budget

| Id | Idea | Target values | Models | Calls |
|----|------|---------------|--------|-------|
| G1 | Gemini 2.x models, tool-heavy prompts (call an undeclared tool, many parallel calls, schema-violating values) | `MALFORMED_FUNCTION_CALL`, `UNEXPECTED_TOOL_CALL`, `TOO_MANY_TOOL_CALLS` | each 2.x model that is still served | 10 |
| G2 | `thinkingConfig` on, high budget, tool-heavy prompt. `includeThoughts` off. Record only. | `MALFORMED_FUNCTION_CALL` | one 3.x model | 3 |
| G3 | Mode `ANY`, `allowedFunctionNames` excludes the tool that the prompt asks for | `UNEXPECTED_TOOL_CALL` | 2.x and 3.x | 5 |
| G4 | Structured output with a schema that the model cannot satisfy (deep nesting, conflicting `enum` and `pattern`) | `MALFORMED_RESPONSE` | 2.x and 3.x | 5 |
| B1 | Synthesized structured-output tool, forced, with a schema that the model cannot satisfy | `malformed_tool_use` on `__paigasus_structured_output__` | Haiku 5.5, Sonnet 4.6, a Mistral model, Nova | 8 |
| B2 | Claude with many tools (about 64) and large nested schemas, below the limits that give HTTP 400 | `malformed_tool_use` | one Claude model | 3 |
| B3 | Llama and Mistral with tool use, escape-heavy arguments | `malformed_tool_use`, `malformed_model_output` | Llama and Mistral models served in `eu-central-1` | 6 |

Total: about 40 calls. The budget is my call.

`malformed_model_output` and `TOO_MANY_TOOL_CALLS` have no strong idea. They
get only the calls above. The record states this.

### Identifier fields

These fields are random per response, not account identifiers. They stay in
the fixtures, as SMA-860 kept `responseId`
(`tests/provider-stream-conformance/tests/conformance.rs`):

- Gemini: `responseId`, `functionCall.id`, `thoughtSignature`.
- Bedrock: `toolUseId`.

Before a capture is saved, I search it for the account ID, `arn:`, the key and
the project number. An eventstream or SSE body normally carries none of these,
because request IDs come in HTTP headers, which the scripts do not save.

If a Bedrock body must be redacted, I edit the payload, encode each frame
again with `frame_raw` (`tests/provider-stream-conformance/src/eventstream.rs`),
and record the new encoding under Changed.

### When a value occurs (a hit)

- One fixture for each distinct shape, not one for each hit.
- Location: `tests/provider-stream-conformance/fixtures/<provider>/<name>.raw`
  for the response body, and `<name>.request.json` for the request body, as in
  SMA-860. No capture goes into a provider crate, so no request data goes into
  a crates.io package.
- `.gitattributes`: the `*.raw binary` rule covers the `.raw` files. A new rule
  `tests/provider-stream-conformance/fixtures/**/*.json text eol=lf` goes above
  the `*.raw binary` rule, so that the Gemini `.request.json` is LF-pinned. The
  `fixtures/bedrock/** binary` rule stays last.
- **The fixture test.** One standalone `#[tokio::test]` per fixture, in the
  `bedrock` or `gemini` module of
  `tests/provider-stream-conformance/tests/conformance.rs`. No new `Scenario`
  is added, because each existing subject matches on `Scenario` with no `_`
  arm. The test:
  - serves the `include_bytes!` capture through `PacedServer`. Gemini bytes are
    split at each blank line. Bedrock bytes are served as one chunk, after a
    one-time check that the SDK decodes several frames in one chunk;
  - builds the model with `build_model_against`, with a model ID of the same
    family and output path as the capture;
  - sends a `ModelRequest` with the same tools, `tool_choice` and
    `response_format` as the captured request. For Bedrock structured output
    this makes `synthesizing` true;
  - asserts the full event list, in order.
  The test's doc comment holds the provenance: CAPTURED, endpoint, model, UTC
  date, Removed, Added and Changed. It also records the byte count. No run-time
  hash check and no `sha2` dependency are added.
- If the capture holds a Bedrock exception frame, `decode_frames` (which
  requires `:event-type`) is extended to return exception frames.
- The test pins the current behaviour, also when that behaviour is wrong. A
  wrong behaviour gets a Linear issue, and the test names it.

### What SMA-870 handles

From the SMA-870 spec, sections 2 and 5: a malformed stop after a complete
tool block, after a partial tool block, or with no tool block; arguments that
are valid JSON, partial JSON or absent; text with the stop. All end as
`FinishReason::MalformedOutput(raw)`, and the loop runs no tool. Known gaps,
already recorded in SMA-870 section 7: a Gemini `functionCall` with `STOP` when
tools are off or the mode is `NONE` (SMA-871), and `finishMessage`, which the
translator does not parse.

A shape outside this list becomes a new Linear issue in the `Paigasus Helikon`
project. Before I file one, I search Linear for an existing issue. A G3 result
of a `functionCall` with `STOP` is the known SMA-871 gap, not a new issue.

### Answers table

For each hit, the probe record holds one row, with each answer taken from the
wire bytes, not from the translator output:

| Value | Tool block before the stop | Arguments | Text | Bedrock `metadata` after stop | On the synthesized tool | `finishMessage` |

The Bedrock-only columns are "n/a" for Gemini.

### The `SYNTHETIC` sites

All eight sites keep their test. A unit test in a provider crate stays, so
that `cargo test -p <crate>` still covers the shape. Its note changes.

| Site | Values | Action on a hit | Action on no hit |
|------|--------|-----------------|------------------|
| `providers-bedrock/src/stream.rs` `malformed_stop_reasons_map_to_malformed_output` | both Bedrock values | split into one test per value; a value with a hit points to its fixture | note: not reproduced, see the record |
| `providers-bedrock/src/stream.rs` `malformed_tool_use_after_tool_block_keeps_tool_delta` | `malformed_tool_use` | note points to the fixture; if the capture shows a different shape, the events change to that shape | as left |
| `providers-bedrock/src/stream.rs` `synthesizing_malformed_tool_use_is_malformed_output` | `malformed_tool_use` | as above | as left |
| `providers-gemini/src/stream.rs` `malformed_function_call_with_function_call_part` | `MALFORMED_FUNCTION_CALL` | as above | as left |
| `providers-litellm/src/stream.rs` `finish_reasons_map_leniently` | both Bedrock values, through LiteLLM | note: LiteLLM passes the Bedrock value on; no LiteLLM capture is in scope | the same note |
| `core/tests/tool_calls_not_run.rs`, four `malformed_*` tests | mock model | note: the core loop test uses a mock model, so no wire fixture can replace it; name the fixture that confirms the shape, if any; change the mock script to a captured shape if it differs | note: not reproduced, see the record |

`finish_reason_sweep_maps_cut_and_filtered_values` in the Gemini crate has no
`SYNTHETIC` note. It stays as it is.

The "no hit" note text is:
`SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870) or <UTC date of the
round> (SMA-873). See the SMA-873 probe record in
docs/superpowers/specs/2026-11-29-sma-873-malformed-stop-traces-design.md.`
The `docs/` path is not in the crates.io package, so the note also names the
issue.

### Release

The notes are in packaged files of `providers-bedrock`, `providers-gemini`,
`providers-litellm` and `core`. No crate sets `include` or `exclude`. Thus
release-plz gives each of these crates a patch release, and the facade and all
core dependents follow. This happens also when no value occurs. I accept this
and say so in the PR body. The commits use the scopes `test(providers)`
(provider notes and the conformance fixtures), `test(core)` and `docs(spec)`.
`.versionrc` allows these three. It does not allow `conformance` or
`providers-bedrock`.

### Other rules

- Each hit is copied out of the scratchpad at once, because cleanup can delete
  the scratchpad.
- Files are staged by explicit path. The repo `.env` is not gitignored.
- After the round, the results-dependent parts of this spec (the record, the
  answers, the fixture list) get a short second review before the plan.

### Book and READMEs

No public API changes. The book and the crate READMEs need no edit. This is a
conscious call.

## Left to the builder

- The exact prompts and schemas for each idea.
- Fixture names, for example `malformed_tool_use_structured_output.raw`.

## Probe record

To be filled in after the round.
