# SMA-915: map Bedrock and Gemini billing errors to `QuotaExceeded`

Status: draft for gate 1. Size: a small change in two provider crates.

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
  `map_sdk_error` (event stream) both call `classify`. Each
  `AccessDeniedException` gives `Refused`.
- **Gemini HTTP** (`src/model.rs`, `src/error.rs`): the adapter reads only
  `error.status` and `error.message`. HTTP 403 gives `Refused`.
- **Gemini stream** (`src/sse.rs`, `src/stream.rs`): `GeminiChunk` has no
  `error` field. An in-stream `error` object parses as an empty chunk and is
  dropped with no log line. The caller gets partial text, no `Err` and, if
  no `finishReason` came before, no `Finish`.

## 3. Goals

1. The two billing errors give `QuotaExceeded { message }` on both paths.
2. An in-stream Gemini `error` object gives the same `ModelError` as the
   same error on the HTTP path.
3. `### Upgrade notes` in both CHANGELOG files.

## 4. Non-goals

- Gemini 429 `RESOURCE_EXHAUSTED` stays `RateLimited` (SMA-914 decision 1).
- Other Google reasons (`CONSUMER_SUSPENDED`, `CONSUMER_INVALID`,
  `GCP_SUSPENDED`) and other AWS Marketplace errors stay as they are. They
  are not clear billing signals.
- No match on Gemini message text. Only the machine-readable reason counts.
- No read of `google.rpc.RetryInfo`. An in-stream 429 has
  `retry_after_ms: None`.
- No change for an HTTP error body that is a JSON array.
- No core change, no retry change, no manual version bump.

## 5. Approaches

| | In-stream Gemini errors | Trade-off |
| --- | --- | --- |
| **A (Sven's choice)** | Send each in-stream `error` through the HTTP `classify`. | Fixes the full defect. Also changes the result for other in-stream errors. |
| B | Map only `BILLING_DISABLED`. | Smallest scope, but the code finds other errors and still drops them. |
| C | Change only HTTP. | Does not meet the ticket. |

## 6. Design

### 6.1 Bedrock

In `classify`, add a guarded arm before the `AccessDeniedException` arm: if
`message` contains `INVALID_PAYMENT_INSTRUMENT` (exact case), return
`QuotaExceeded { message }` with the full message. The text alone is not
sufficient; the code must also be `AccessDeniedException`. Update the table
in the doc comment. Both paths use `classify`, so one rule covers both.

### 6.2 Gemini classification

`classify` gets the `error.details` value as one more input
(`Option<&serde_json::Value>`). Before the status match, it returns
`QuotaExceeded { message }` when `details` is an array with an entry where
`reason` is `BILLING_DISABLED` and `domain` is `googleapis.com`.

- The rule does not depend on the status. The pair of reason and domain is
  a stable identifier in Google's `error_reason.proto`.
- A `details` value with a different shape is ignored and never fails.

One helper reads `status`, `message` and `details` from an `error` object.
The HTTP path and the stream path both use it, so they cannot differ.

### 6.3 Gemini stream

- `GeminiChunk` gets `error: Option<serde_json::Value>` with
  `#[serde(default)]`. The raw `Value` means that an unexpected error shape
  never rejects the chunk. `"error": null` counts as no error.
- `StreamTranslator::consume` checks `error` first. If it is present, the
  only output is one `Err`. Other fields of that chunk are ignored.
- The status for `classify` is `error.code`. If `code` is missing or is not
  an integer in the `u16` range, the result is `Other`, with the status
  text and the message, unless the billing rule matches.
- `model.rs` already stops the stream after an `Err`. No `Finish` follows,
  also when a `finishReason` came before the error.

### 6.4 Behavior change for callers

| Provider | Error | Before | After |
| --- | --- | --- | --- |
| Bedrock | `AccessDeniedException` with `INVALID_PAYMENT_INSTRUMENT` | `Refused` | `QuotaExceeded` |
| Gemini | `BILLING_DISABLED` (HTTP) | `Refused` | `QuotaExceeded` |
| Gemini | any `error` object in a 200 stream | dropped | the same error as on the HTTP path |

`RetryingModel` retries only when the error is the first item of the stream.
So an in-stream 429 or 503 before any output is now retried. After output,
the error goes to the caller. Neither billing error is retried, as before.

## 7. Evidence and fixtures

No shape is captured. A capture needs a Google Cloud project with billing
off and an AWS account with a bad payment method. Each test body is marked
HAND-AUTHORED and names its source:

- **Gemini reason:** the `BILLING_DISABLED` comment in
  `googleapis/google/api/error_reason.proto`.
- **Gemini in-stream error:** a Discourse bug report (topic 413854) with an
  SSE event `{"error":{"code":503,"message":…,"status":"UNAVAILABLE"}}` in an
  HTTP 200 stream. Google's `python-genai` SDK also checks for a streamed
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
  billing error.
- Gemini `classify`: the rule matches; a wrong reason, a wrong domain, and a
  `details` value that is not an array stay `Refused`; 429
  `RESOURCE_EXHAUSTED` with details stays `RateLimited`.
- Gemini wire tests (wiremock): HTTP 403 billing; in-stream billing;
  in-stream 503 after text gives the text, then `Unavailable`, then the end
  with no `Finish`; in-stream 429; an error with no `code`; `"error": null`.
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

- Neither billing shape is verified on the wire (section 7).
- The Bedrock rule matches message text, which is a weak contract.

## 11. Left to the builder

Helper names, the test split, and the exact documentation wording.
