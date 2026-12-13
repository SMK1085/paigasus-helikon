# SMA-915: map Bedrock and Gemini billing errors to `QuotaExceeded`

Status: draft for gate 1, revised after the spec challenge. Size: a small change in two provider crates.

## 1. Intent

SMA-914 (PR #465) added `ModelError::QuotaExceeded` for a limit that a
person must fix: no credit, a billing problem, or a spend cap. Two billing
errors still give `Refused`:

- Bedrock `AccessDeniedException` with the text `INVALID_PAYMENT_INSTRUMENT`.
- Gemini HTTP 403 with the reason `BILLING_DISABLED` in `error.details`.

A caller must find all clear account-limit errors in one variant, on the
HTTP path and on the stream path.

## 2. Current behavior

- **Bedrock** (`src/error.rs`): `map_sdk_http_error` (send) and
  `map_sdk_error` (event stream) both call `classify`. An
  `AccessDeniedException` at send time gives `Refused`.
- **Bedrock event stream:** the SDK (1.160.0) does not model
  `AccessDeniedException` as a stream error. It also reads the code of a
  stream exception only from the JSON payload, not from the
  `:exception-type` header. If the payload has only a `message`, `code()` is
  `None` and the result is `Other`.
- **Gemini HTTP** (`src/model.rs`, `src/error.rs`): the adapter reads only
  `error.status` and `error.message`. HTTP 403 gives `Refused`.
- **Gemini stream** (`src/sse.rs`, `src/stream.rs`): `GeminiChunk` has no
  `error` field. An in-stream `error` object parses as an empty chunk and is
  dropped with no log line. The caller gets partial text, no `Err` and, if
  no `finishReason` came before, no `Finish`.

## 3. Goals

1. The two billing errors give `QuotaExceeded { message }` on the HTTP path
   and on the stream path. For the Bedrock stream, this is limited to a
   payload that contains the code (section 6.1).
2. An in-stream Gemini `error` object gives the same `ModelError` as the
   same error on the HTTP path.
3. `### Upgrade notes` in both CHANGELOG files.

## 4. Non-goals

- Gemini 429 `RESOURCE_EXHAUSTED` stays `RateLimited` (SMA-914 decision 1).
- Other Google reasons (`CONSUMER_SUSPENDED`, `CONSUMER_INVALID`,
  `GCP_SUSPENDED`) and other AWS Marketplace errors stay as they are. They
  are not clear billing signals.
- No match on Gemini message text. Only the machine-readable reason counts.
  So a Gemini 400 `FAILED_PRECONDITION` that asks for billing stays `Other`.
- No read of the Bedrock `:exception-type` header. It would also change the
  result of in-stream throttling. This is a separate defect (section 10).
- No read of `google.rpc.RetryInfo`. An in-stream 429 has
  `retry_after_ms: None`.
- No change for an HTTP error body that is a JSON array.
- No core change, no retry change, no manual version bump.

## 5. Approaches

| | In-stream Gemini errors | Trade-off |
| --- | --- | --- |
| **A (Sven's choice)** | Send each in-stream `error` through the HTTP `classify`. | Fixes each SSE-framed error. Also changes the result for other in-stream errors. |
| B | Map only `BILLING_DISABLED`. | Smallest scope, but the code finds other errors and still drops them. |
| C | Change only HTTP. | Does not meet the ticket. |

## 6. Design

### 6.1 Bedrock

In `classify`, add a guarded arm before the `AccessDeniedException` arm: if
`message` contains `INVALID_PAYMENT_INSTRUMENT` (exact case), return
`QuotaExceeded { message }` with the full message. The text alone is not
sufficient; the code must also be `AccessDeniedException`. Update the table
in the doc comment.

AWS reports this error at send time, because `ConverseStream` does not model
it as a stream error. `map_sdk_error` uses the same rule, so a stream
exception also matches if its payload contains the code. A stream exception
with only a `message` stays `Other`.

### 6.2 Gemini classification

`classify` takes `status: Option<u16>` (was `u16`) and gets the
`error.details` value as one more input (`Option<&serde_json::Value>`). Before the status match, it returns
`QuotaExceeded { message }` when `details` is an array with an entry where
`reason` is `BILLING_DISABLED` and `domain` is `googleapis.com`. The entry
can be at any position.

- The rule does not depend on the status. The pair of reason and domain is
  a stable identifier in Google's `error_reason.proto`.
- A `details` value with a different shape is ignored and never fails.

One helper reads `status`, `message` and `details` from an `error` object.
The HTTP path and the stream path both use it. Two differences stay: the
HTTP path uses the HTTP status and the `Retry-After` header, and the stream
path uses `error.code` and has no `Retry-After`. If an HTTP error body is not
JSON, the raw body stays the message, as before.

### 6.3 Gemini stream

- `GeminiChunk` gets `error: Option<serde_json::Value>` with
  `#[serde(default)]`. The raw `Value` means that an unexpected error shape
  never rejects the chunk. `"error": null` counts as no error.
- `StreamTranslator::consume` checks `error` first. If it is present, the
  only output is one `Err`. Other fields of that chunk are ignored.
- The status for `classify` is `error.code` if it is from 400 to 599.
  Otherwise the adapter derives it from `error.status`:
  `INVALID_ARGUMENT` 400, `UNAUTHENTICATED` 401, `PERMISSION_DENIED` 403,
  `RESOURCE_EXHAUSTED` 429, `INTERNAL` 500, `UNAVAILABLE` 503,
  `DEADLINE_EXCEEDED` 504. With no usable value, the result is `Other` with
  the status text and the message, unless the billing rule matches.
- If `error` is not an object, or has no `message`, the message is the JSON
  text of `error`.
- If a chunk does not parse as `GeminiChunk`, the adapter checks it for a
  non-null `error` before it logs and continues. So a different bad field
  does not hide an error.
- At a normal stream end with no `finishReason`, the adapter logs a `warn`
  on `paigasus::gemini::sse`. The log has no response content. The events to
  the caller do not change.
- `model.rs` already stops the stream after an `Err`. No `Finish` follows,
  also when a `finishReason` came before the error.

### 6.4 Behavior change for callers

| Provider | Error | Before | After |
| --- | --- | --- | --- |
| Bedrock | `AccessDeniedException` with `INVALID_PAYMENT_INSTRUMENT` | `Refused` | `QuotaExceeded` |
| Gemini | HTTP 401 or 403 with `BILLING_DISABLED` | `Refused` | `QuotaExceeded` |
| Gemini | another HTTP error status with `BILLING_DISABLED` (not expected) | the variant for that status | `QuotaExceeded` |
| Gemini | an `error` object in a 200 stream | dropped: partial text and no error | the same variant as on the HTTP path |
| Gemini | an `error` object after a `finishReason` | `Finish` | the error, and no `Finish` |

The last row follows the core contract: no `Finish` comes after an error in
the stream. A run that ended as a success in this case now fails.

`RetryingModel` retries only when the error is the first stream item. So an
in-stream 429 or 503 as the first item is now retried. After any other event,
the error goes to the caller. A billing error is never retried.

## 7. Evidence and fixtures

No shape is captured. A capture needs a Google Cloud project with billing
off and an AWS account with a bad payment method. Each test body is marked
HAND-AUTHORED and names its source. `CONTRIBUTING.md` rule 3 asks for a
capture or a vendored type as the source. No such source exists here, so
approval of this spec approves this exception:

- **Gemini reason:** the `BILLING_DISABLED` comment in
  `googleapis/google/api/error_reason.proto`.
- **Gemini in-stream error:** a Discourse bug report (topic 413854) with an
  SSE event `{"error":{"code":503,"message":…,"status":"UNAVAILABLE"}}` in an
  HTTP 200 stream. The test comment records the URL. The report does not
  name the endpoint. Google's `python-genai` SDK also checks for a streamed
  `error` object. An in-stream `BILLING_DISABLED` is a combination of the
  two shapes and is not seen in any source.
- **Bedrock:** the ticket text. AWS re:Post titles name the code
  `INVALID_PAYMENT_INSTRUMENT`, but the full message is not verified. If AWS
  changes the text, the result is `Refused`, as before.

## 8. Tests

- Bedrock `classify`: the billing text gives `QuotaExceeded` with the full
  message; the same text with `ValidationException` does not; a plain
  `AccessDeniedException` stays `Refused`.
- Bedrock `map_sdk_http_error` and `map_sdk_error`: one test each for the
  billing error, and one `map_sdk_error` test with no code that records the
  `Other` result.
- Gemini `classify`: the rule matches with the `ErrorInfo` entry in second
  position; 429 with `BILLING_DISABLED` gives `QuotaExceeded`; a wrong reason, a wrong domain, and a
  `details` value that is not an array stay `Refused`; 429
  `RESOURCE_EXHAUSTED` with a `QuotaFailure` entry stays `RateLimited`.
- Gemini wire tests (wiremock): HTTP 403 billing; in-stream billing;
  text with `finishReason: "STOP"` and then an in-stream 503 gives the text,
  one `Unavailable`, and the end with no `Finish`; an in-stream 429 is the
  first item; an error with only `status`; an error that is not an object; an
  error with `"candidates": null`; `"error": null`; an HTTP error body that is
  not JSON.
- Gemini parity: a table of error bodies goes through both paths and gives the
  same variant.
- Each new rule has a test that fails without it.
- All CI gates from CLAUDE.md that the change touches.

## 9. Documentation

- Both provider READMEs, the "Throttling and quotas" and "Quota errors"
  sections.
- `docs/book/src/concepts/model-providers.md`, the Bedrock paragraph (about
  line 409) and the Gemini paragraph (about line 528).
- Both CHANGELOG files under `## [Unreleased]`: `### Fixed` and
  `### Upgrade notes`.
- The core doc of `QuotaExceeded` already covers "a billing problem". No
  change.

## 10. Known limits

- **A Gemini error without `data:` framing is still dropped.** Google's Python
  SDK also reads plain JSON lines in the stream and comments that an error
  "comes line by line". Our SSE parser ignores such lines, and also a last
  `data:` line with no blank line after it. No source shows this shape in a
  200 stream, so it gets no rule here. The new `warn` makes it visible.
- **Bedrock stream exceptions with only a `message` give `Other`.** This also
  applies to in-stream `throttlingException`, which is then not retried. The
  finding comes from the SDK source and is not reproduced. It needs its own
  issue.

- Neither billing shape is verified on the wire (section 7).
- The Bedrock rule matches message text, which is a weak contract.

## 11. Left to the builder

Helper names, the test split, and the exact documentation wording.
