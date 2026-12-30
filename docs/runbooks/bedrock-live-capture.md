# Bedrock live capture

This runbook explains how to capture a real Bedrock `ConverseStream` response.
It also holds the record of the SMA-944 attempt to capture an exception frame.
That attempt did not produce one.

## Purpose

SMA-940 maps Bedrock `ConverseStream` exceptions from hand-built frames only.
SMA-944 asked for one real exception frame from the wire. The frame would
show three facts:

- if the payload has `__type` or only `message`,
- which `:message-type` Bedrock uses for an unmodeled error,
- the exact `:exception-type` value.

No exception frame exists in the repo. Use this runbook to try again, or to
capture a normal stream. Read the SMA-944 record below before you start.

## How to run

The script is `docs/superpowers/probes/2026-12-15-sma-944-bedrock-stream-capture.py`.
It reads credentials from a botocore profile. It never takes a credential on
the command line.

```bash
PROBE_OUT=<output-dir> AWS_PROFILE=<profile> AWS_REGION=<region> \
  uv run -q --no-project --with botocore python -I \
  docs/superpowers/probes/2026-12-15-sma-944-bedrock-stream-capture.py \
  <model-id> <request.json> <count>
```

The defaults are the profile `maip-dev-admin` and the region `eu-central-1`.
Each run writes to a new private subdirectory of `PROBE_OUT`, or of the
system temporary directory if `PROBE_OUT` is not set. A run never overwrites
an earlier run. The script sets `umask 077`.

The `uv` command resolved botocore 1.45.1 on 2026-12-15.

The script makes one smoke call first. The smoke call must return HTTP 200 with
a `messageStop` frame. If it does not, the script exits with code 2 and makes
no more calls. An expired session therefore does not look like a provider
result. Then the script makes `<count>` parallel calls.

Each call writes `r<i>.raw` (the response bytes, for every HTTP status) and
`r<i>.meta.json`. The meta file holds the time, the HTTP status, the
`content-type` and the name of a transport or read error (or null) only. If
the body ends early, the raw file keeps the bytes received before the error.

## How to read the output

The script prints one summary line for each call. It also prints a count of the
`:message-type` values, and the eventstream headers of every frame that is not
a `contentBlockDelta` event. For these frames it prints all header names, but
only the values of `:message-type`, `:event-type`, `:exception-type` and
`:content-type`. For another header it prints the value type and length. It
prints the payload keys, not the values. The full frames stay in `r<i>.raw`.
If no whole frame decodes, the script prints `not eventstream, <n> bytes` and
no body. If a frame fails to decode (for example a bad CRC), the script prints
`decode failed after <n> whole frames`, then the frames before it. If bytes
remain after the last whole frame, the script prints `undecoded <n> bytes`.
These bytes can come from a cut-off stream, a damaged frame or a body that is
not an eventstream. They alone do not prove a cut-off stream.

The SDK decoder does not read `:event-type` for an exception frame. It reads
`:exception-type` (`parse_response_headers` in
`aws-smithy-eventstream`). The headers of an `error` frame are not known,
because no capture holds one. The script prints all headers, so you see
which headers are present.

`decode_frames` in `tests/provider-stream-conformance/src/eventstream.rs`
panics on a frame without `:event-type`. A frame from `exception_frame` has
none, and a real exception frame probably has none. Change `decode_frames`
before an exception frame can become a fixture.

## Why not curl

Use botocore for a model ID that holds a colon (for example
`eu.mistral.pixtral-large-2502-v1:0`).

- `curl --aws-sigv4` (curl 8.7.1) got HTTP 403 "signature does not match" for
  the Pixtral ID. This happened with a literal `:` and with `%3A` in the URL.
- The 403 body shows that the server expected the path double-encoded
  (`%253A`).
- The probable cause is that curl signs the path as sent and does not
  double-encode it.
- botocore `SigV4Auth` got HTTP 200 for the same ID.
- These 40 failed calls reached no model.

This runbook does not use curl. SMA-860 (2026-11-24) captured
`zero_arg_tool_call.raw` with `curl --aws-sigv4` for a model ID with no colon.
SMA-859 (2026-12-28) captured `parallel_tool_calls.raw` in the same way.

## Before you commit a capture

1. Search the body and every header file for account data. No hit is allowed,
   with one exception. In a binary capture, a hit in the binary length or
   checksum fields of a frame is allowed. A search of the decoded headers,
   payloads and joined deltas must then have no hit.
   The `-l` option prints only the names of the files with a hit, never the
   matching text, so no account data goes into the terminal:

   ```bash
   grep -E -i -a -l 'arn:|[0-9]{12}|@|AKIA|ASIA|x-amzn-requestid' <files>
   ```

   Open each named file in a private editor to find the hit. Do not print it
   in a shared terminal or an agent session.

   For binary Bedrock captures only, also search the decoded headers and
   payloads of each frame. The wire splits text and tool arguments across
   frames, so the command also joins the deltas of each block and searches the
   result. It also decodes a reasoning signature and redacted reasoning. There
   it does not search for `@`, because one byte of binary data can have that
   value. It prints no matched text:

   ```bash
   python3 -I - <files> <<'EOF'
   import base64, json, re, struct, sys, zlib
   pat = re.compile(rb"arn:|[0-9]{12}|@|AKIA|ASIA|x-amzn-requestid", re.I)
   binary = re.compile(rb"arn:|[0-9]{12}|AKIA|ASIA|x-amzn-requestid", re.I)
   def leaves(value, key=""):
       if isinstance(value, dict):
           for name, item in value.items():
               yield from leaves(item, f"{key}.{name}")
       elif isinstance(value, list):
           for item in value:
               yield from leaves(item, key)
       elif isinstance(value, str):
           yield key, value
   for path in sys.argv[1:]:
       raw, at, n, joined = open(path, "rb").read(), 0, 0, {}
       while at < len(raw):
           if len(raw) - at < 16:
               sys.exit(f"{path}: frame {n}: not a complete eventstream frame")
           total, head, crc = struct.unpack(">III", raw[at:at + 12])
           if zlib.crc32(raw[at:at + 8]) != crc or total < 16 or at + total > len(raw):
               sys.exit(f"{path}: frame {n}: not a complete eventstream frame")
           if pat.search(raw[at + 12:at + total - 4]):
               print(f"{path}: frame {n}: hit in the headers or the payload")
           event = json.loads(raw[at + 12 + head:at + total - 4])
           for key, text in leaves(event.get("delta", {})):
               key = (event.get("contentBlockIndex"), key)
               joined.setdefault(key, []).append(text)
           at, n = at + total, n + 1
       for (block, key), parts in joined.items():
           text, data = "".join(parts), b""
           if pat.search(text.encode()):
               print(f"{path}: block {block}: hit in the joined {key} deltas")
           if key.endswith("signature"):
               data = base64.b64decode(text)
           elif key.endswith("redactedContent"):
               data = b"".join(map(base64.b64decode, parts))
           if binary.search(data):
               print(f"{path}: block {block}: hit in the decoded {key}")
       print(f"{path}: {n} frames read")
   EOF
   ```

   Each file must show a count of one or more frames, and no "hit" line. The
   command stops at a file that is not a complete eventstream. Such a file is
   not a capture, and the exception does not apply to it.

2. Never paste a 403 body or a header dump into the repo, into Linear or into
   a transcript.
3. If you must change the payload, encode the frame again with
   `exception_frame` or `frame_raw`. Label the fixture "CAPTURED with named
   reconstructed parts". List the edit under "Changed". The rules are in
   `CONTRIBUTING.md`, "Wire-format fixtures".
4. Do not commit a credential, an account ID, an ARN, an email or a request
   ID.

## Record: 2026-12-15 (SMA-944)

All calls used eu-central-1 and the profile `maip-dev-admin`. Every response
body was saved. A decoder read every frame header of every body.

| UTC | Model | Request | Result |
| --- | --- | --- | --- |
| 19:51:47 | `eu.anthropic.claude-haiku-5-5` | "Say hi.", `maxTokens` 16 | HTTP 200, `end_turn`, 6 frames |
| 19:51 | `eu.anthropic.claude-haiku-5-5` | `maxTokens` 10,000,000 | HTTP 400 before the stream |
| 19:51 | `eu.anthropic.claude-haiku-5-5` | `toolChoice` names a tool not in `tools` | HTTP 400 before the stream |
| 19:51:58 to 19:52:53 | `eu.anthropic.claude-opus-4-7` | 20 parallel calls, long-essay prompt, `maxTokens` 4096 | 20 x HTTP 200, 20 x `max_tokens`; 920 input and 81,920 output tokens |
| 19:53:55 to 19:54:49 | `eu.mistral.pixtral-large-2502-v1:0` | 20 parallel calls, the same prompt, `maxTokens` 4096 | 20 x HTTP 200, 20 x `end_turn`; 640 input and 64,910 output tokens |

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

The script in the repo differs from the one that ran. It adds a smoke call, a
frame reader built on `botocore.eventstream.EventStreamBuffer`, `umask 077`,
and a meta file that holds only the `content-type` header. A verification run
of the repo script on 2026-12-15 (Pixtral, count of 1: one smoke call and one
call) returned HTTP 200 for both, with `:message-type` `event` for all 20 frames
of each.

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
  reason the script is now in the repo.
- **SMA-859 (2026-12-28)** captured `parallel_tool_calls.raw` with
  `curl --aws-sigv4` for a model ID with no colon. The script is
  `docs/superpowers/probes/2026-12-28-sma-859-parallel-tool-call-probes/capture.sh`.
- **SMA-858 (2026-12-30)** captured `reasoning_text_tool_call.raw` with the
  script, on `eu.anthropic.claude-haiku-5-5`. The record is in
  [the probe folder](../superpowers/probes/2026-12-30-sma-858-reasoning-captures/).
  - `thinking.type: enabled` gave HTTP 400.
  - Adaptive thinking with `display: summarized`, no effort and a simple prompt
    gave no reasoning (2 of 2).
  - Adaptive thinking with `display: summarized`, effort `max` and a puzzle
    prompt gave reasoning (2 of 2).
  - The effort and the prompt changed together. No run separates them.
