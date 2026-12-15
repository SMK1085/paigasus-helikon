# SMA-943: classify Bedrock error frames and undecodable stream exceptions

Linear: [SMA-943](https://linear.app/smaschek/issue/SMA-943). Related: SMA-940
(`docs/superpowers/specs/2026-12-15-sma-940-bedrock-stream-exception-code-design.md`).

## Intent

Two Bedrock stream frame shapes become `SdkError::ResponseError`, not
`ServiceError`. Today `map_stream_error` maps them to `ModelError::Transport`, and
`RetryingModel` retries `Transport` (before the first `ModelEvent` only).

1. A frame with `:message-type: error`, with `:error-code` and `:error-message`
   headers. `parse_response_headers` (`aws-smithy-eventstream` 0.61.6,
   `smithy.rs` lines 109-119) rejects this message type. A billing or access
   error in this shape is today sent again up to `max_attempts` times.
2. A frame with `:message-type: exception` whose `:exception-type` is one of the
   **five modeled exceptions** of `ConverseStreamOutputError`
   (`internalServerException`, `modelStreamErrorException`,
   `validationException`, `throttlingException`, `serviceUnavailableException`),
   and whose payload fails the strict struct decode. An example is a `message`
   that is not a string (`aws-sdk-bedrockruntime` 1.161.0,
   `event_stream_serde.rs` lines 148-259).

`aws-smithy-http` 0.64.3 `receiver.rs` line 167 turns each unmarshall error into
`SdkError::response_error(err, RawMessage::Decoded(message))`, so the decoded
frame is available to the adapter.

**Shape 2 has no billing case.** Every other `:exception-type`, including
`accessDeniedException`, takes the `_ => {}` branch and becomes
`ConverseStreamOutputError::generic(..)`, a `ServiceError`. For shape 2, the
only retry change is `validationException`.

**Shape 3 (option A, approved by Sven 2026-12-15).** A generic
`accessDeniedException` frame whose `message` is not a string reaches the
SMA-940 `ServiceError` arm with no message: `parse_error_body` sets a message
only from a string token. Today it gives `Refused { reason: "" }`, so a billing
marker in it is lost. This change gives the `ServiceError` arm the same
payload message rule.

No evidence shows that Bedrock sends either shape. The change is defensive.

## Goals

- A `ResponseError` that carries an `error` frame with a **known** `:error-code`
  goes through `classify`, with `:error-message` as the message.
- A `ResponseError` that carries an `exception` frame with a known
  `:exception-type` goes through `classify`. The message comes from the payload.
- Every other `ResponseError` stays `Transport`, as today.
- On the `ServiceError` arm, when the SDK gives no message
  (`message()` is `None`), the message comes from the payload by the same rule.

"Known" means a code that `classify` names explicitly, after `normalize_code`:
`ThrottlingException`, `ServiceUnavailableException`, `ModelNotReadyException`,
`InternalServerException`, `ModelStreamErrorException`, `ModelTimeoutException`,
`AccessDeniedException`, `ValidationException`.

## Non-goals

- `event` frames whose payload fails to decode. They stay `Transport`.
- The code rule of the `ServiceError` arm (SMA-940). Only its message source
  changes, and only when the SDK gives no message.
- `map_sdk_http_error` (the initial `send()`). Its `ResponseError` holds an HTTP
  response, not an eventstream frame.
- A `retry_after_ms` for stream errors. A frame has no `Retry-After`.
- Changes to `classify` itself.

## Anti-goals

- A frame without a usable code must not become `Other`.
- A frame with an **unknown** code must not become `Other`. `:message-type:
  error` is the AWS frame for unmodeled errors, and probable codes such as
  `InternalFailure` or `ServiceUnavailable` (the Bedrock troubleshooting names)
  are transient. `classify` maps unknown codes to `Other`, which is not retried.
  So an unknown code stays `Transport` and keeps today's retry.

## Retry effect (before → after)

This applies only before the first `ModelEvent`. After content starts,
`RetryingModel` forwards the error and does not retry.

| Frame | Before | After |
|-------|--------|-------|
| `error`, `ThrottlingException` | `Transport` (retried) | `RateLimited` (retried) |
| `error`, an Unavailable code | `Transport` (retried) | `Unavailable` (retried) |
| `error`, `AccessDeniedException` | `Transport` (retried) | `Refused` or `QuotaExceeded` (not retried) |
| `error`, `ValidationException` | `Transport` (retried) | `ContextLengthExceeded` or `Other` (not retried) |
| `error`, unknown / no code | `Transport` (retried) | `Transport` (retried) |
| undecodable `validationException` | `Transport` (retried) | `ContextLengthExceeded` or `Other` (not retried) |
| undecodable other modeled exception | `Transport` (retried) | `RateLimited` / `Unavailable` (retried) |
| undecodable `event` frame | `Transport` (retried) | `Transport` (retried) |
| `ServiceError`, no SDK message | classified with `""` | classified with the payload text; the result variant changes only when the text holds a marker (`INVALID_PAYMENT_INSTRUMENT`, "too long", "maximum context") |

## Approaches

1. **Read the decoded frame in `map_stream_error` (chosen).** Add a
   `SdkError::ResponseError` arm. It reads the `RawMessage::Decoded` frame and
   returns a classified error, or `Transport` when no known code is present.
   This reuses `exception_type_code`, `normalize_code` and `classify` from
   SMA-940. The change stays in one file of one crate.
2. **Decode the frame before the SDK does.** Wrap the stream receiver and
   rewrite `error` frames into `exception` frames. This depends on SDK
   internals, needs more code, and cannot fix the struct decode failure.
3. **Treat every `ResponseError` as `Other`.** This stops the retry for `event`
   frame faults and for frames with no code. It breaks the anti-goals.

## Design

In `crates/paigasus-helikon-providers-bedrock/src/error.rs`:

- `map_stream_error` gets an arm for `SdkError::ResponseError(resp)`. It calls a
  new private function `classify_frame(resp.raw()) -> Option<ModelError>`. For
  `None`, the result is `ModelError::Transport(format!("{err:?}"))`, as today.
- Header lookup, for every header name below: take the **last** header with the
  name (as the SDK does, `smithy.rs` lines 94-103). If it is not a string, or
  it is blank after trim, the header is absent.
- `classify_frame` reads `:message-type` (trimmed):
  - `error`: the code is `:error-code`, trimmed, put through `normalize_code`.
    The message is `:error-message`, or `""`.
  - `exception`: the code is `exception_type_code(raw)`. The payload code
    (`__type`, `code`) is not read on this path. The SDK used the header to
    choose the struct whose decode failed, so the header is the authoritative
    name. (On the `ServiceError` arm the payload code still wins, per SMA-940.
    Only a frame whose payload and header disagree can see the difference.)
    The message comes from `frame_message(payload)` (below).
  - Any other value, a missing header, a missing code, an unknown code (see
    Goals), or `RawMessage::Invalid`: `None`.
  - With a known code, the result is `classify(Some(code), None, message, None)`.
- `frame_message(payload) -> String` (rule decided by Sven, 2026-12-15): parse
  the payload as JSON. If it is an object, use the first of the members
  `message`, `Message`, `errorMessage` that is a string. (These are the three
  keys the SDK reads, `aws-smithy-json` 0.65.2 `protocol/error.rs`.) Else apply
  `String::from_utf8_lossy` to the payload, and then cut the result at the last
  character boundary at or below 4096 bytes. The trade-off: a reason or message
  can contain raw JSON.
- **Option A.** In the `ServiceError` arm, when `svc.err().message()` is
  `None`, the message is `frame_message(payload)` for a `RawMessage::Decoded`
  frame, and `""` for `RawMessage::Invalid`. `Some("")` is a message and is
  used as is. Consequence: a `Refused` reason for a payload `{}` changes from
  `""` to `{}`. Sven accepted this.
- A `tracing::debug!` with `target: "paigasus::bedrock::stream"` records the
  message type, the code, and the message length, as the SMA-940 event does. It
  does not record the message text.
- Update the rustdoc of `map_stream_error` (it lists `ResponseError` as a
  transport failure) and the module doc (lines 19-24).

## Tests

- Unit tests in `error.rs` build `SdkError::response_error(..,
  RawMessage::Decoded(..))`:
  - `error` frame: `ThrottlingException` gives `RateLimited`; lowerCamel and
    padded codes are normalized; `AccessDeniedException` with and without the
    billing marker gives `QuotaExceeded` and `Refused`; `ValidationException`
    with "too long" gives `ContextLengthExceeded`; `InternalFailure` and
    another unknown code give `Transport`; a missing, blank or non-string
    `:error-code` gives `Transport`; a missing `:error-message` gives an empty
    message; the last `:error-code` header wins.
  - `exception` frame: `validationException` with a non-string `message`
    containing "too long" gives `ContextLengthExceeded`; a string `message`,
    `Message` and `errorMessage` are used as is; the header wins over a
    different payload `__type`; a non-object JSON root and a whitespace-only
    payload use the lossy text; a payload longer than 4096 bytes, with
    multibyte and invalid bytes near the limit, is cut to at most 4096 bytes on
    a character boundary; no usable `:exception-type` gives `Transport`.
    Cases the SDK cannot route to `ResponseError` (for example an unmodeled
    type) carry a comment that they are unit-only, as in SMA-940.
  - `ServiceError` arm (option A): no SDK message, payload
    `{"message": {"x": "<billing marker>"}}`, header `accessDeniedException`
    gives `QuotaExceeded`; no SDK message and payload `{}` gives
    `Refused { reason: "{}" }`; `Some("")` stays `""`; `RawMessage::Invalid`
    with no message gives `""`.
  - `event` frame, missing `:message-type`, non-string `:message-type`, unknown
    `:message-type`, and `RawMessage::Invalid` all give `Transport`.
- Conformance tests in `tests/provider-stream-conformance/src/eventstream.rs`
  send real frames through the real SDK. Each input is chosen so that **only
  the new arm** can give the expected result; the old code gives `Transport`
  for all of them:
  - A new helper `error_frame(code, message)`, HAND-AUTHORED, with the headers
    `:message-type: error`, `:error-code`, `:error-message`. Its doc gives the
    source of the names (botocore `eventstream.py` and `parsers.py`). A pin test
    asserts the header names, values and order, as the existing helpers have.
  - An `error` frame `ThrottlingException` gives exactly one `RateLimited`.
  - An `error` frame `AccessDeniedException` with the billing marker after
    `messageStart` gives `QuotaExceeded` and no `Finish`.
  - An `error` frame with an unknown code gives `Transport`.
  - `exception_frame("validationException", {"message": {"t": "Input is too
    long"}})` gives `ContextLengthExceeded`.
  - `exception_frame("accessDeniedException", {"message": {"x": "<billing
    marker>"}})` gives `QuotaExceeded` (option A; the old code gives
    `Refused`).
  - An `event` frame with a payload that fails to decode still gives
    `Transport`.
- Fix the stale version in the `exception_frame` doc comment
  (`1.160.0` → `1.161.0`).

## Docs

- `crates/paigasus-helikon-providers-bedrock/README.md` (line 278) and
  `docs/book/src/concepts/model-providers.md` (line 415) both say that these
  frames give `Transport`. Replace those sentences with the new rule, including
  that an unknown or missing code still gives `Transport`, and that a stream
  exception without a string message uses the payload text as its message.
- No version bump by hand. release-plz bumps the crate from the `fix` commit.

## Rejected challenge findings

- **End-to-end `RetryingModel` test:** optional. The conformance tests pin the
  mapping, and `is_retryable` has its own tests in `runtime-tokio`.

## Left to the builder

- Names of private helpers and the exact test names.
