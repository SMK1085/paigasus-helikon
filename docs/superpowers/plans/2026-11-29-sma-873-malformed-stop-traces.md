# SMA-873 malformed-stop live traces Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run one round of live probes for the six malformed-output stop
reasons, then commit a fixture test for each captured shape, and a probe record
plus updated `SYNTHETIC` notes for each value that did not occur.

**Architecture:** Throwaway Python probe scripts in the session scratchpad
capture raw response bodies. Sven runs them with `!`. Hits become `.raw`
fixtures in `tests/provider-stream-conformance/fixtures/<provider>/`, served
through `PacedServer` to the real `Model::invoke`. The probe record goes into
the spec.

**Tech Stack:** Python 3 (`uv run --with botocore` for SigV4), Rust,
`tests/provider-stream-conformance` (`PacedServer`, `decode_frames`,
`frame_raw`).

**Spec:** `docs/superpowers/specs/2026-11-29-sma-873-malformed-stop-traces-design.md`

## Global Constraints

- One round of probes. About 40 counted calls, by the spec's budget table
  (G1 10, G2 3, G3 5, G4 5, B1 8, B2 3, B3 6). Smoke calls do not count.
- Scripts print only: model ID, idea label, HTTP status, error code (Bedrock
  `__type` or `:exception-type`, Gemini `error.status`), stop reason,
  `:message-type` values, `finishMessage` present yes/no. Never a body, an
  ARN, a header or an error message.
- The Gemini key is read from the repo `.env` inside the script and is sent
  only in the `x-goog-api-key` header. No secret on a command line or in a URL.
- AWS profile `maip-dev-admin`, region `eu-central-1`. Model and profile IDs
  only, never ARNs.
- Fixture IDs that stay: Gemini `responseId`, `functionCall.id`,
  `thoughtSignature`; Bedrock `toolUseId`.
- No capture goes into a provider crate. No `sha2` dependency.
- Commit scopes: `test(providers)`, `test(core)`, `docs(spec)`. Stage files by
  explicit path. Never `git add -A` (the repo `.env` is not gitignored).
- All user-facing text and doc comments in ASD-STE100 Simplified Technical
  English.

## Review Focus

- A script defect that looks like a provider result (expired SSO session, bad
  SigV4 path encoding): the smoke call must fail first and stop the script.
  Task 2 Step 3 pins this.
- An error body that carries an ARN or account ID: the printed line must not
  contain it. Task 2 Step 2 pins this with an offline check.
- A Bedrock capture that holds an exception frame: `decode_frames` must not
  panic on it. Task 4 Step 2 pins this, if such a capture is committed.
- A fixture test sent with a `ModelRequest` that differs from the captured
  request (for example no `response_format`, so `synthesizing` is false): the
  test must assert the exact `ModelRequest` fields. Task 4 Step 3 pins this.
- A note change that leaves a `SYNTHETIC` site with the old 2026-11-28-only
  text: Task 5 Step 3 greps for it.

---

### Task 1: Model listing (scratchpad, Sven runs)

**Files:**
- Create: `<scratchpad>/sma873/list_models.py`

**Interfaces:**
- Produces: `<scratchpad>/sma873/models.txt`, one model ID per line, with a
  provider prefix (`bedrock:` or `gemini:`).

- [ ] **Step 1: Write `list_models.py`.** Bedrock: botocore
  `bedrock` client, `list_foundation_models` (filter `TEXT` output and
  `responseStreamingSupported`) and `list_inference_profiles`; print the
  `modelId` and `inferenceProfileId` values only. Gemini: `GET
  /v1beta/models` with the `x-goog-api-key` header; print the `name` values
  that support `streamGenerateContent`. Catch every exception and print only
  its class name.
- [ ] **Step 2: Ask Sven to run** `! uv run --with botocore python3 -I <scratchpad>/sma873/list_models.py`.
  Expected: `models.txt` exists. The printed text holds no `arn:` and no
  12-digit number.
- [ ] **Step 3: Select the models** for each idea from `models.txt`. Write
  the choice into the probe scripts in Task 2. Llama models: confirm they are
  in the list for `eu-central-1`. If none, B3 runs on Mistral only, and the
  record says so.

### Task 2: Probe scripts (scratchpad, Sven runs)

**Files:**
- Create: `<scratchpad>/sma873/bedrock_probe.py`,
  `<scratchpad>/sma873/gemini_probe.py`, `<scratchpad>/sma873/safe_line.py`
- Output: `<scratchpad>/sma873/out/<provider>/<nn>_<idea>_<model>.{request.json,raw}`
  and `<scratchpad>/sma873/out/summary.tsv`

**Interfaces:**
- Produces: `safe_line(model: str, idea: str, status: int, fields: dict) -> str`
  in `safe_line.py`. It keeps only the keys `error_code`, `stop_reason`,
  `message_types`, `exception_type`, `finish_message_present`, and it drops
  any value that contains `arn:` or a run of 12 digits.

- [ ] **Step 1: Write `safe_line.py`** and an offline self-check, run with
  `python3 -I safe_line.py --selftest`. The self-check passes a field dict
  with an `AccessDeniedException` message that holds
  `arn:aws:sts::123456789012:assumed-role/x/someone@example.com`, and asserts
  that the line contains neither `arn:` nor `123456789012` nor `@`.
- [ ] **Step 2: Run the self-check.** Run:
  `python3 -I <scratchpad>/sma873/safe_line.py --selftest`. Expected: `ok`.
- [ ] **Step 3: Write `bedrock_probe.py`.** It sends a raw
  `POST https://bedrock-runtime.eu-central-1.amazonaws.com/model/{quote(id, safe="")}/converse-stream`,
  signed with `botocore.auth.SigV4Auth` (service `bedrock`), with the
  credentials of the `maip-dev-admin` profile. Call 0 is the smoke call: the
  body of `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.request.json`
  on `anthropic.claude-sonnet-4-6` (or its `eu.` profile). If call 0 does not
  give HTTP 200 and `tool_use`, the script prints the safe line and exits 1.
  Then it runs ideas B1, B2, B3 from the spec's budget table. B1 bodies use the
  synthesized tool from `providers-bedrock/src/translate/response_format.rs`,
  with the schema after `rewrite_tool_schema(.., Ruleset::Strict)`. Get that
  output one time from a throwaway `cargo test` snippet or a doctest run.
  The forced `toolChoice` is sent only to Anthropic, Mistral and Nova. Never
  to Llama, Sonnet 5.5 or Opus 5.5. The stop reason, `:message-type` and
  `:exception-type` come from a minimal frame decoder (prelude, headers,
  payload). Timeout 120 s per call. Each body is written to disk when it
  arrives.
- [ ] **Step 4: Write `gemini_probe.py`.** It sends
  `POST https://generativelanguage.googleapis.com/v1beta/models/{model}:streamGenerateContent?alt=sse`,
  with the key from `.env` in `x-goog-api-key`. Call 0 is the smoke call: the
  body of `tests/provider-stream-conformance/fixtures/gemini/zero_arg_tool_call.request.json`.
  Then ideas G1 to G4. G2 sets `generationConfig.thinkingConfig` with a high
  budget and `includeThoughts` false, and its label ends in `-recordonly`. G4
  uses `responseMimeType: application/json` plus `responseSchema`, with no
  tools. The stop reason is the last `finishReason` seen. Timeout 120 s.
- [ ] **Step 5: Dry run.** Both scripts take `--dry-run`. It builds every
  request, writes the request files, and sends nothing. Run:
  `uv run --with botocore python3 -I <scratchpad>/sma873/bedrock_probe.py --dry-run`
  and `python3 -I <scratchpad>/sma873/gemini_probe.py --dry-run`.
  Expected: 17 Bedrock and 23 Gemini request files, plus a call 0 for each,
  and each is valid JSON.
- [ ] **Step 6: Ask Sven to run** each script without `--dry-run`, with `!`.
  If call 0 fails, fix the script and ask again. This is the same round. A
  provider result is not run again.

### Task 3: Triage and probe record

**Files:**
- Modify: `docs/superpowers/specs/2026-11-29-sma-873-malformed-stop-traces-design.md`
  (section "Probe record")

**Interfaces:**
- Consumes: `out/summary.tsv` and the saved bodies from Task 2.
- Produces: a list of hits, one line each: value, file in `out/`, distinct
  shape label. This list sets which Task 4 runs.

- [ ] **Step 1: Copy every hit** out of the scratchpad into
  `<repo>/../sma873-captures/` (outside the repo, not committed), at once.
- [ ] **Step 2: Search each hit** for `arn:`, a 12-digit number, the key, and
  the project number. Run: `grep -c -E 'arn:|[0-9]{12}' <file>` and a key
  search inside a Python script that reads `.env`. Expected: 0 for each.
- [ ] **Step 3: Write the probe record.** It has one row per counted call:
  number, idea, model ID, a short form of the prompt, HTTP status, stop
  reason or error code. It has the answers table for each hit, taken from the
  wire bytes. It has one line for each value with no hit, with the ideas that
  targeted that value. It also notes the smoke calls, the script defects that
  were fixed, and notable results that are not one of the six values.
- [ ] **Step 4: Check each hit shape** against the spec section "What SMA-870
  handles". For a shape outside the list, search Linear in the `Paigasus
  Helikon` project first, then file an issue. Write the issue ID into the
  record.
- [ ] **Step 5: Second review.** Dispatch one Opus reviewer on the probe
  record, the answers table and the hit list, against the spec. Fold in the
  justified findings.
- [ ] **Step 6: Commit.**
  `git add docs/superpowers/specs/2026-11-29-sma-873-malformed-stop-traces-design.md`
  then `git commit -m "docs(spec): SMA-873 add the probe record"`.

### Task 4: Fixture test for each hit shape (runs once per distinct shape; skip if no hit)

**Files:**
- Create: `tests/provider-stream-conformance/fixtures/<provider>/<name>.raw`,
  `<name>.request.json`
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (the
  `bedrock` module near line 107, or the `gemini` module near line 3499)
- Modify (if needed): `tests/provider-stream-conformance/src/eventstream.rs:95`
- Modify (first Gemini hit only): `.gitattributes`

**Interfaces:**
- Produces, in each module: `fn build_model_with_id(base_url: &str, model_id: &str) -> <Model>`.
  The existing `build_model_against(base_url)` calls it with its current ID,
  so the existing tests do not change.
- Produces (if a capture has an exception frame):
  `decode_frames` returns `(String, Vec<u8>)` with the type
  `"exception:<:exception-type>"` for an exception frame, in place of a panic.

- [ ] **Step 1: Copy the capture** bytes unchanged to the fixture path. For a
  Gemini hit, add `tests/provider-stream-conformance/fixtures/**/*.json text eol=lf`
  to `.gitattributes`, above the `*.raw binary` line. Run:
  `git check-attr -a tests/provider-stream-conformance/fixtures/gemini/<name>.request.json tests/provider-stream-conformance/fixtures/bedrock/<name>.raw`.
  Expected: `text`/`eol: lf` for the Gemini file, `binary` for the Bedrock
  file.
- [ ] **Step 2 (only for an exception frame): write the failing test**
  `decode_frames_returns_exception_frames` in `src/eventstream.rs`. It encodes
  one frame with `:message-type` `exception` and `:exception-type`
  `modelStreamErrorException`, and asserts the result
  `[("exception:modelStreamErrorException".to_owned(), payload)]`. Run:
  `cargo test -p paigasus-helikon-provider-stream-conformance decode_frames_returns_exception_frames`.
  Expected: FAIL (panic). Then change `decode_frames` and run again.
  Expected: PASS.
- [ ] **Step 3: Write the fixture test** `<name>_capture` as a standalone
  `#[tokio::test]` in the provider module. It:
  - holds `const CAPTURE: &[u8] = include_bytes!("../fixtures/<provider>/<name>.raw");`;
  - for Bedrock, first asserts `decode_frames(CAPTURE)` event types against
    the literal list from the capture;
  - builds `Script { content_type, chunks, gate_after: None, ending: Ending::Clean }`.
    The `content_type` is `application/vnd.amazon.eventstream` or
    `text/event-stream`. Bedrock bytes go in as one chunk, Gemini bytes are
    split after each `\r\n\r\n`;
  - builds the model with `build_model_with_id` and a model ID of the same
    family and output path as the capture;
  - sends a `ModelRequest` with the tools, `tool_choice` and
    `response_format` of `<name>.request.json`;
  - collects the stream and asserts the full `Vec<ModelEvent>` in order, with
    `assert_eq!`. The last event is
    `ModelEvent::Finish { reason: FinishReason::MalformedOutput("<value>".into()), .. }`.
  The doc comment holds: CAPTURED, endpoint, model ID, UTC date, SMA-873, the
  byte count, Removed/Added/Changed (normally "nothing" for each), and any
  Linear issue for a shape that the behaviour gets wrong.
- [ ] **Step 4: Check that one chunk works for Bedrock.** Run the test. If
  the SDK does not decode several frames in one chunk, split the chunks at the
  frame borders with the prelude lengths, and say so in the doc comment.
  Run: `cargo test -p paigasus-helikon-provider-stream-conformance <name>_capture`.
  Expected: PASS.
- [ ] **Step 5: Commit.**
  `git add` the fixture files, `conformance.rs`, and (if changed)
  `eventstream.rs` and `.gitattributes`. Then
  `git commit -m "test(providers): SMA-873 add the <value> capture"`.

### Task 5: Update the eight `SYNTHETIC` sites

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs:843-910`
- Modify: `crates/paigasus-helikon-providers-gemini/src/stream.rs:326`
- Modify: `crates/paigasus-helikon-providers-litellm/src/stream.rs:1027`
- Modify: `crates/paigasus-helikon-core/tests/tool_calls_not_run.rs:146,167,188,204`

**Interfaces:**
- Consumes: the hit list from Task 3 and the test names from Task 4.

- [ ] **Step 1: Bedrock loop test.** If exactly one Bedrock value has a hit,
  split `malformed_stop_reasons_map_to_malformed_output` into
  `malformed_tool_use_maps_to_malformed_output` and
  `malformed_model_output_maps_to_malformed_output`, with the same events and
  assertions. Otherwise keep it and change only its note.
- [ ] **Step 2: Change each note** by the spec table "The `SYNTHETIC` sites".
  The no-hit text is, with the real UTC date of the round:
  `SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870) or <date> (SMA-873). See the SMA-873 probe record in docs/superpowers/specs/2026-11-29-sma-873-malformed-stop-traces-design.md.`
  A hit site's note says `The shape matches the capture in tests/provider-stream-conformance/fixtures/<provider>/<name>.raw (SMA-873).`
  If the capture shows a different shape, change the hand-built events (and
  the core mock script) to that shape.
- [ ] **Step 3: Check that no old note remains.** Run:
  `git grep -n "SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870)\.$" -- crates`.
  Expected: no output.
- [ ] **Step 4: Run the tests of the four crates.** Run:
  `cargo test -p paigasus-helikon-providers-bedrock -p paigasus-helikon-providers-gemini -p paigasus-helikon-providers-litellm -p paigasus-helikon-core`.
  Expected: all pass.
- [ ] **Step 5: Commit** in two commits: provider files with
  `test(providers): SMA-873 point the synthetic notes at the probe record`,
  then `tool_calls_not_run.rs` with `test(core): SMA-873 point the synthetic notes at the probe record`.

### Task 6: Full local gates

- [ ] **Step 1: Run** `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-features --all-targets -- -D warnings`,
  `cargo test --workspace --all-features`,
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`,
  `npx markdownlint-cli2`. Expected: each exits 0.
- [ ] **Step 2: Check the branch** with `git log --stat origin/main..HEAD`.
  Expected: no file under the scratchpad, no `.env`, no `out/` path.
