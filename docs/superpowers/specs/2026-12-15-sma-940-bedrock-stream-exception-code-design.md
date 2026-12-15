# SMA-940: Bedrock stream exceptions keep their error code

Linear: [SMA-940](https://linear.app/smaschek/issue/SMA-940/bedrock-stream-exceptions-with-a-message-only-payload-lose-their-error)

## Intent

A Bedrock `ConverseStream` exception must give the same `ModelError` variant as
the same error at send time. Today a stream exception whose JSON payload has no
`__type` (or `code`) key gives `ModelError::Other`. `RetryingModel` then does
not retry a throttling error that comes before the first event, and the SMA-915
billing mapping does not apply on the stream path.

`RetryingModel` retries only an error that is the first item of the stream
(`crates/paigasus-helikon-runtime-tokio/src/retry.rs`). A stream exception after
the first event goes to the caller with the correct variant, but no retry
occurs. A stream exception has no `Retry-After` value, so `retry_after_ms` is
always `None` on the stream path.

## Facts (2026-12-15)

- Reproduced. Hand-built exception frames went through the real SDK decoder to
  a real `BedrockModel` (a temporary test in
  `tests/provider-stream-conformance/src/eventstream.rs`):

  | `:exception-type` | Payload | Result today |
  |---|---|---|
  | `throttlingException` | `{"message":"slow down"}` | `Other` |
  | `throttlingException` | `{"__type":"ThrottlingException","message":"slow down"}` | `RateLimited` |
  | `serviceUnavailableException` | `{"message":"down"}` | `Other` |
  | `validationException` | `{"message":"Input is too long for requested model."}` | `Other` |
  | `modelStreamErrorException` | `{"message":"x","originalStatusCode":500}` | `Other` |
  | `accessDeniedException` | `{"message":"INVALID_PAYMENT_INSTRUMENT"}` | `Other` |

- Cause. In `aws-sdk-bedrockruntime` 1.160.0, `ConverseStreamOutputUnmarshaller`
  builds the error metadata with `parse_event_stream_error_metadata`. That
  function (`aws-smithy-json` 0.65.2, `src/protocol/aws_rest_json_1.rs`) passes
  an empty header map, so the code comes only from the payload. The SDK selects
  the modeled variant from the `:exception-type` header, but it does not copy
  the header into `code()`.
- A frame with `:message-type: exception` that the unmarshaller accepts becomes
  `SdkError::ServiceError` with `RawMessage::Decoded(message)`
  (`aws-smithy-http` 0.64.3, `src/event_stream/receiver.rs` line 164). The
  frame headers are therefore available to the adapter.
- Two other frame shapes do not become `ServiceError`. They become
  `SdkError::ResponseError`, which the adapter maps to `Transport`:
  - A frame with `:message-type: error` (the AWS convention for an unmodeled
    error, with `:error-code` and `:error-message` headers).
    `parse_response_headers` (`aws-smithy-eventstream` 0.61.6, `src/smithy.rs`)
    rejects that message type.
  - A modeled exception whose payload fails the strict struct decode (for
    example, a `message` that is not a string).
- `parse_response_headers` keeps the **last** `:exception-type` header when a
  frame has more than one.
- The payload that AWS sends is not captured. The fix must give the correct
  result for both payload forms.

## Goals

- The five modeled `ConverseStream` exceptions (`internalServerException`,
  `modelStreamErrorException`, `validationException`, `throttlingException`,
  `serviceUnavailableException`) map through the same `classify` table as a
  send-time error, with or without a code in the payload.
- An unmodeled exception frame (`:message-type: exception`, for example
  `accessDeniedException`) maps through the same rule. This frame shape is
  HAND-AUTHORED, with no source that shows that Bedrock sends it. The rule
  covers it at no extra cost, but the goal does not depend on it.
- The current correct result for a payload with a code does not change.

## Non-goals

- No change to `classify` or to the send-time path.
- No `retry_after_ms` on the stream path.
- No change to the `InvokeModelWithResponseStream` or bidirectional streams. The
  adapter does not use them.
- **Known gap:** a `:message-type: error` frame and a modeled exception whose
  payload fails the struct decode still give `Transport`. No evidence shows
  that Bedrock sends either. SMA-943 records this gap.
- No limit on the size of the stream exception message (a pre-existing
  condition, outside this change).
- No use of `ModelStreamErrorException.originalStatusCode`. It keeps the
  `Unavailable` mapping from the `classify` table.

## Anti-goals

- The header must not override a code that the payload supplies.
- A malformed or absent header must not panic and must not give a result other
  than the current `Other`.

## Approaches

1. **Read the `:exception-type` header (picked).** When the payload has no
   code, take the `:exception-type` string header from `RawMessage::Decoded`,
   change its first character to ASCII uppercase, and give it to `classify`.
   One rule covers modeled and unmodeled exception frames. The SDK selects the
   variant from the same header.
2. **Match the modeled `ConverseStreamOutputError` variant.** Typed, but
   unmodeled exception frames stay `Other`.
3. **Both.** More code and no more coverage, because the variant comes from the
   same header. It would give access to `originalStatusCode`, which is a
   non-goal.

Sven picked approach 1 on 2026-12-15.

## Design

In `crates/paigasus-helikon-providers-bedrock/src/error.rs`:

- Replace `map_sdk_error<E, R>` with `map_stream_error<E>(err: SdkError<E,
  RawMessage>) -> ModelError`. Its only production caller is the stream loop in
  `model.rs`. All non-`ServiceError` variants keep their current mapping to
  `Transport`.
- For `ServiceError`, find the code in this order:
  1. `svc.err().code()`, if it is not empty after `trim`. Source: `payload`.
  2. `exception_type_code(svc.raw())`. Source: `header`.
  3. Else `None`.

  The payload code wins because that is the current behavior, and the anti-goal
  keeps it. If both are present, both name the same exception in every known
  case. The message is `svc.err().message()`, else `""`.
- Apply one normalization to the code from both sources: change the first
  character to ASCII uppercase. A future SDK that copies the lowerCamel header
  into `code()` (as botocore does) then still maps correctly. The method works
  on characters, not on bytes (`chars().next()`, then the rest as `&str`), so a
  value whose first character is not ASCII does not panic.
- Add `exception_type_code(raw: &RawMessage) -> Option<String>`. It uses the
  **last** `:exception-type` header, as `parse_response_headers` does. It
  returns `None` for `RawMessage::Invalid`, for any future `RawMessage` variant
  (`#[non_exhaustive]`, so a `_ => None` arm), for an absent header, for a
  header that is not a string, and for an empty value.
- An unknown value (`fooException`) goes to `classify` as `FooException` and
  gives `Other`, whose text now names the exception.
- Add one `tracing::debug!` in `map_stream_error` for a `ServiceError`. It
  records the code, the source (`payload`, `header` or `none`) and the message
  length. It does not record the message text, as `gate_stream_error` does. This
  gives a signal on real traffic that shows which source supplied the code.
- Update the module and function docs. The SMA-915 test
  `stream_error_invalid_payment_instrument_needs_a_code` changes: a frame with
  the header and no payload code now gives `QuotaExceeded`.

In `crates/paigasus-helikon-providers-bedrock/src/model.rs`: call
`map_stream_error` in place of `map_sdk_error`. The `gate_stream_error` behavior
does not change.

All changed items are `pub(crate)` in a private module. There is no public API
change and no manual version bump.

## Tests

Unit tests in `error.rs`, with a `RawMessage::Decoded` built by hand:

- Header only gives the mapped variant: throttling → `RateLimited`, service
  unavailable → `Unavailable`, internal server → `Unavailable`, model stream
  error → `Unavailable`, validation "too long" → `ContextLengthExceeded`,
  access denied → `Refused`, access denied with the billing marker →
  `QuotaExceeded`.
- A payload code wins over a different header.
- A lowerCamel payload code (`throttlingException`) gives `RateLimited`.
- An empty payload code (`""`) falls back to the header.
- Two `:exception-type` headers: the last one is used.
- A first character that is not ASCII (`éxception`) does not panic and gives
  `Other`.
- Defensive cases that the SDK cannot produce (their doc comments say so,
  because `parse_response_headers` rejects such a frame before `unmarshall`):
  no header gives `Other`; a non-string header gives `Other`;
  `RawMessage::Invalid` gives `Other`.
- Transport variants still give `Transport`.

End-to-end tests in `tests/provider-stream-conformance/src/eventstream.rs`,
through the real SDK decoder to a real `BedrockModel`:

- Add `exception_frame(exception_type, payload)`. Its doc comment labels the
  frames HAND-AUTHORED and cites the sources: the member names from the vendored
  `aws-sdk-bedrockruntime-1.160.0/src/event_stream_serde.rs`, and the required
  headers from `aws-smithy-eventstream-0.61.6/src/smithy.rs`
  (`parse_response_headers`). See `CONTRIBUTING.md` → "Wire-format fixtures".
- Add a header-pinning test for `exception_frame`, like
  `frame_headers_are_exactly_the_three_the_decoder_requires`.
- Remove the temporary reproduction module.
- An exception as the first and only frame (no `messageStart`): message-only
  throttling gives `RateLimited`, and the error is the first and only item of
  the stream. This is the case that `RetryingModel` retries.
- `messageStart` then message-only billing `accessDeniedException` gives
  `QuotaExceeded`.
- A payload with `__type` still gives `RateLimited`.
- A modeled header with a payload that is not JSON. The SDK builds an
  unhandled error with empty metadata, and the header rule now gives the mapped
  variant. The test pins this behavior change.

## Documentation

- `docs/book/src/concepts/model-providers.md` line 411 and
  `crates/paigasus-helikon-providers-bedrock/README.md` line 274 have the same
  paragraph. Rewrite it in both files with the same text. It must say: the
  mapping applies at send time and in the stream; a stream exception uses its
  `:exception-type` header when the payload has no code; `RetryingModel`
  retries a stream exception only before the first event; a stream exception
  has no `retry_after_ms`; a `:message-type: error` frame gives `Transport`.
- `crates/paigasus-helikon-providers-bedrock/CHANGELOG.md` `[Unreleased]`: add
  `### Fixed` and `### Upgrade notes`, as SMA-915 did. The upgrade notes list
  each change from `Other` to the new variant (`RateLimited`, `Unavailable`,
  `ContextLengthExceeded`, `Refused`, `QuotaExceeded`). They say that
  `RetryingModel` now retries an in-stream `throttlingException`,
  `serviceUnavailableException`, `internalServerException` or
  `modelStreamErrorException` that comes before the first event. This can send
  more requests.

## Follow-ups (filed in Linear)

- SMA-943: a `:message-type: error` frame and a modeled exception with a payload that
  fails the struct decode give `Transport`, and `RetryingModel` retries them.
- SMA-944: capture one real Bedrock stream exception frame, if the live setup can make
  one. This answers the payload shape and the frame type.

## Left to the builder

- The exact names of private helpers and test functions.
- Whether `exception_frame` shares code with `frame_raw`.
