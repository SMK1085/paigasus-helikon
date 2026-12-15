# SMA-944: record the Bedrock stream exception capture attempt

Status: short design (small change). Date: 2026-12-15. Revised after the
spec challenge on the same day.

## Intent

SMA-940 maps Bedrock `ConverseStream` exceptions from hand-built frames only.
SMA-944 asked for one real exception frame from the wire, so that the repo
shows three facts:

- if the payload has `__type` or only `message`,
- which `:message-type` Bedrock uses for an unmodeled error,
- the exact `:exception-type` value.

A live probe on 2026-12-15 did not produce an exception frame (see "Probe
results"). Sven chose to record the negative result and close the issue. The
goal of this change is that the next person does not repeat the same probe
without knowing what it gave, and can make and read a capture with a script
that is in the repo.

## Goals

- Record the probe method and its results in a runbook that is easy to find.
  The runbook is the single source of the record. This spec points to it.
- Keep one capture script in the repo. It signs with botocore SigV4, so it
  works for a model ID with a colon, and it reads every frame header,
  including the headers of an exception frame.
- Give rules for removing account data from a capture before it is
  committed.
- Correct the doc comments that the result makes stale or incomplete.

## Non-goals

- No fixture and no new test. There is no captured frame to serve.
- **No edit to any file under `crates/`, including comments.** release-plz
  bumps by file path, so a comment edit in `providers-bedrock` gives it a
  patch release and a facade cascade. The edits are in
  `tests/provider-stream-conformance` (`publish = false`, `release = false`),
  `docs/` and `CONTRIBUTING.md`, which belong to no published crate.
- No opportunistic capture code (option 2) and no larger burst (option 3).
  Sven rejected both.
- No correction of older stale text that this result does not touch. For
  example, the `bedrock` module doc in `tests/conformance.rs` says "One
  captured stream now exists", but seven Nova captures exist. That text is
  older than this change.

## Anti-goals

- The record must not state a cause as a fact. It reports what happened. A
  probable cause is marked as probable.
- No credential, account ID, ARN, email or request ID goes into the repo, into
  Linear or into a transcript.

## Approaches

1. **Record the negative result (chosen).** A runbook, a script and some doc
   comments. Small and docs-only.
2. **Opportunistic capture.** Option 1, plus code that stores a raw exception
   frame when a live test meets one by chance. Rejected: more code for an
   event that may never occur.
3. **A larger burst or a lower quota.** Rejected: higher cost, and the
   probable result is more HTTP 429 responses before the stream starts.

## Probe results (summary; the runbook holds the full record)

All calls used eu-central-1 and the profile `maip-dev-admin`. Every response
body was saved. A decoder read every frame header of every body.

| UTC | Model | Request | Result |
| --- | --- | --- | --- |
| 19:51:47 | `eu.anthropic.claude-haiku-5-5` | "Say hi.", `maxTokens` 16 | HTTP 200, `end_turn`, 6 frames |
| 19:51 | `eu.anthropic.claude-haiku-5-5` | `maxTokens` 10,000,000 | HTTP 400 before the stream (see below) |
| 19:51 | `eu.anthropic.claude-haiku-5-5` | `toolChoice` names a tool not in `tools` | HTTP 400 before the stream (see below) |
| 19:51:58 to 19:52:53 | `eu.anthropic.claude-opus-4-7` | 20 parallel calls, long-essay prompt, `maxTokens` 4096 | 20 × HTTP 200, 20 × `max_tokens`; 920 input and 81,920 output tokens |
| 19:53:55 to 19:54:49 | `eu.mistral.pixtral-large-2502-v1:0` | 20 parallel calls, the same prompt, `maxTokens` 4096 | 20 × HTTP 200, 20 × `end_turn`; 640 input and 64,910 output tokens |

The long-essay prompt was: "Write a very long, detailed essay (at least 3000
words) about the history of bridges. Do not stop early."

Quotas, read with `aws service-quotas list-service-quotas --service-code
bedrock` on the same day:

- `L-5DB28B7B`, "Cross-region model inference tokens per minute for
  Anthropic Claude Opus 4.7": 10,000,000.
- `L-4B9F76B0`, "Cross-region model inference tokens per minute for Mistral
  Pixtral Large 25.02 V1": 80,000. This is the lowest token quota in the
  account.

Observed facts:

- All 21,742 frames of the Opus burst and all 64,990 frames of the Pixtral
  burst had `:message-type` `event`. No call returned an `exception` or
  `error` frame.
- The Pixtral burst requested 81,920 output tokens but used 65,550 tokens in
  total (input and output). This is less than the 80,000 quota. The probe
  therefore does not show how Bedrock acts when a burst exceeds a quota.
- The two invalid requests failed with HTTP 400 before the stream. The body
  is JSON with `message` only. The error type is in the HTTP header
  `x-amzn-errortype` (`ValidationException:` followed by an internal URL), not
  in the body. This is the pre-stream path (`map_sdk_http_error`), not the
  in-stream path (`map_stream_error`) that SMA-940 changed.
- The SMA-940 `tracing::debug!` in `map_stream_error` is not a cheaper
  signal. It runs only when a stream exception occurs, so it needs the same
  event. Also, it cannot give two of the three facts: a `:message-type`
  `error` frame takes the `_ => Transport` arm, which has no debug line, and
  the line logs the normalized code (first letter uppercase), not the raw
  `:exception-type` value.
- `curl --aws-sigv4` (curl 8.7.1) got HTTP 403 "signature does not match"
  for the Pixtral ID, with a literal `:` and with `%3A` in the URL. The 403
  body shows that the server expected the path double-encoded (`%253A`).
  The probable cause is that curl signs the path as sent and does not
  double-encode it. botocore `SigV4Auth` got HTTP 200 for the same ID. These
  40 failed calls reached no model.

## Prior rounds

- **SMA-860 (2026-11-24)** captured `zero_arg_tool_call.raw` with
  `curl --aws-sigv4` for a model ID with no colon.
- **SMA-873 (2026-11-29)** signed raw `converse-stream` calls with botocore
  `SigV4Auth`. Its record gives a stop reason or an HTTP error for each
  Bedrock call and reports no exception frame. It does not list the
  `:message-type` values that it saw.
- **SMA-876 and SMA-881** captured colon IDs (for example
  `eu.amazon.nova-pro-v1:0`) with `uv run --no-project --with botocore
  python -I`. Their scripts were in a scratchpad and are lost. This is the
  reason the script now goes into the repo.

## The change

1. **New script `docs/superpowers/probes/2026-12-15-sma-944-bedrock-stream-capture.py`.**
   It is the 2026-12-15 `capture.py`, with these additions:
   - a frame reader that uses `botocore.eventstream.EventStreamBuffer` and
     prints every header name and value of each frame that is not a
     `contentBlockDelta` event, and only the payload keys;
   - one smoke call first, so that an expired session or a signing defect
     does not look like a provider result;
   - `umask 077` behavior (`os.umask(0o077)`) for the output directory;
   - the raw body is saved for every HTTP status;
   - credentials come from the botocore session, never from the command line.
   The runbook lists these differences from the script that ran. The changed
   script is run once (one smoke call) before it is committed.
2. **New runbook `docs/runbooks/bedrock-live-capture.md`.** Content:
   - credentials and how to run the script (`uv run --no-project --with
     botocore python -I`), with the botocore version that `uv` resolved;
   - why curl is not used for a colon ID (the fact above, with the probable
     cause marked as probable); curl appears only as SMA-860 history;
   - how to read the output, and the fact that `decode_frames` panics on a
     frame without `:event-type`, so it must change before an exception
     frame can become a fixture;
   - **"Before you commit a capture"**: grep the body and every header file
     for `arn:`, 12-digit numbers, `@`, `AKIA`, `ASIA` and
     `x-amzn-requestid`; never paste a 403 body or a header dump into the
     repo, Linear or a transcript; if the payload must change, encode the
     frame again with `exception_frame` or `frame_raw`, label it "CAPTURED
     with named reconstructed parts", and list the edit under "Changed"
     (CONTRIBUTING.md, "Wire-format fixtures");
   - the dated record: the probe results, the quotas, the observed facts and
     the prior rounds above, and the token counts so that the next person can
     judge the cost.
3. **Doc comments in `tests/provider-stream-conformance/src/eventstream.rs`.**
   - `exception_frame`: replace "No captured Bedrock stream holds an
     exception frame." with text that says a live attempt on 2026-12-15
     (SMA-944) did not produce one, and points to the runbook. Write the SDK
     version as "1.160.0 (the version at SMA-940)".
   - `decode_frames`: add the missing `:event-type` panic to `# Panics`.
4. **Links to the runbook** from the `bedrock` module doc in
   `tests/provider-stream-conformance/tests/conformance.rs` (one sentence)
   and from `CONTRIBUTING.md` → "Wire-format fixtures" (one sentence).
5. **No mdBook or README edit.** The change is internal. This is a conscious
   call.
6. **Linear.** Add a comment to SMA-944 with the result and the PR link.

## Verification

- Write every table separator as `| --- | --- |` (MD060 `compact`) and tag
  every fence with a language (MD040).
- `npx markdownlint-cli2 docs/runbooks/bedrock-live-capture.md CONTRIBUTING.md`
  with explicit paths. Confirm the output says it linted 2 files, because a
  bare run in a `.claude/worktrees` checkout lints 0 files.
- `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-provider-stream-conformance --no-deps`.
- `cargo test -p paigasus-helikon-provider-stream-conformance`.
- `cargo fmt --all -- --check`.
- Run the secret grep of item 2 over the whole diff.

## Left to the builder

- The exact wording and section order of the runbook.
- Commit scopes: `docs(spec)` for this file, `docs(docs)` for the runbook and
  script, `docs(contributing)` for `CONTRIBUTING.md`, `test(providers)` or
  `docs(providers)` for the test-crate doc comments. All are in the
  `.versionrc` allowlist.
