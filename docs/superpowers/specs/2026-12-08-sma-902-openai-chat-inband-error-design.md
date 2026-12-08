# SMA-902: map an in-band `{"error": {...}}` Chat stream event to an API error type (OpenAI)

Linear: [SMA-902](https://linear.app/smaschek/issue/SMA-902). Related: SMA-893
(PR #444, `docs/superpowers/specs/2026-12-05-sma-893-openai-stream-parse-error-log-design.md`).
SMA-893 Gate 1 (2026-12-06) made this ticket a follow-up.

Status: approved at Gate 1 (2026-12-08), after the spec challenge. The
decisions:

1. Approach A: get an HTTP status from the error object, then use the
   existing HTTP mapping. Decided by Sven (2026-12-08).
2. Strict parity with the HTTP path. The crate does not read
   `provider_specific_fields`. Decided by Sven (2026-12-08).
3. A tolerant read of the Chat error object (see "Parity scope"). Decided by
   Sven at Gate 1 (2026-12-08).
4. The Responses backend maps its `error` and `response.failed` events with
   the same classifier, in this change (see "Responses backend"). Decided by
   Sven at Gate 1 (2026-12-08), in place of a follow-up issue.
5. `paigasus-helikon-providers-litellm` takes the status of a mid-stream
   error frame from its `code`, in this change (see "LiteLLM crate"). Decided
   by Sven at Gate 1 (2026-12-08), in place of a follow-up issue.

## Intent

The Chat backend of `paigasus-helikon-providers-openai` can receive an SSE
event whose body is an error object. An OpenAI-compatible server (`base_url`)
sends this shape after the stream has started, with HTTP 200.

Today (`src/backend/chat.rs`, `invoke`) this event does not parse as a
`CreateChatCompletionStreamResponse`. The stream gives `ModelError::Other`
with the text `malformed openai stream event: bad shape at ...`. The error
type, code and message of the server are lost. A rate limit or a server error
in the stream then looks like a schema problem.

After this change, the in-band error gives the same `ModelError` variant as
the same error in an HTTP error response. The caller gets a typed variant.

What this change does not give: a retry after content. `RetryingModel`
retries only an error that is the first item of the stream
(`paigasus-helikon-runtime-tokio/src/retry.rs`, doc of `RetryingModel`). In
the capture below, two content chunks come before the error. So
`RetryingModel` forwards that error and does not retry it. An in-band error
that comes before any content is now retryable, because it is the first item
and its variant is `RateLimited` or `Unavailable`.

## Wire evidence

A LiteLLM proxy in Docker gave these bytes on 2026-12-08. Image
`ghcr.io/berriai/litellm:main-stable`, digest
`sha256:316c6ca078b508527a05db43293262aef49b13b1e018259c7628bfc9f5c25799`,
LiteLLM 1.112.3. A fake OpenAI-compatible upstream sent two content chunks and
then its own in-band error. The upstream frames are not real. The bytes that
LiteLLM sent to the client are real.

Raw capture of the rate-limit case (SHA-256
`e6beff9893b395279021055d31e9b8f76b5daa71f5befc32f94b248d64b7686f`, LF line
ends, no CR):

```text
data: {"id":"chatcmpl-up1","created":1796757582,"model":"up-mid_ratelimit","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"Hel","role":"assistant"}}]}

data: {"id":"chatcmpl-up1","created":1796757582,"model":"up-mid_ratelimit","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"lo"}}]}

data: {"error": {"message": "litellm.RateLimitError: RateLimitError: OpenAIException - Rate limit reached for gpt-x", "type": "throttling_error", "param": null, "code": "429", "provider_specific_fields": {"code": "rate_limit_exceeded"}}}

data: [DONE]

```

What the capture shows:

- The response status is 200. The error is one `data:` frame. `[DONE]` follows.
  There is no `event:` line. No finish chunk comes before the error frame.
- The error JSON has a space after each `:` and `,` (Python `json.dumps`). The
  chunks are compact.
- `code` is always a string that holds an HTTP status: `"429"`, `"500"` or
  `"400"`. It was never a number or `null`, also when the upstream sent the
  number `429`.
- `type` is a string, for example `throttling_error`, `internal_server_error`
  or `invalid_request_error`.
- LiteLLM sends an upstream auth, permission, policy or unknown error as
  `type: "internal_server_error"`, `code: "500"`. Only
  `provider_specific_fields.code` keeps the real code. This crate does not
  read that field (decision 2).
- A context-window error arrives as `code: "400"`, `type:
  "invalid_request_error"`, `param: "messages"`.

Not captured: OpenAI itself (no key on the dev host), and servers other than
LiteLLM. Other OpenAI-compatible servers (for example vLLM) can send `code` as
a JSON integer. A JSON integer does not parse into
`async_openai::error::ApiError.code`, which is `Option<String>`. So the parse
of the error object must accept a string or an integer.

## Parity reference

The HTTP error path is `map_error_status` in `src/backend/transport.rs`. It
returns `Unavailable` for every 5xx status and `RateLimited` for every 429
status before it reads the body (`post_sse` and `map_error_status`). It calls
`map_api_error_response` only for the other statuses. So the 429 and 5xx arms
of `map_api_error_response` are not reachable from HTTP today.

"Parity" in this spec means: for an error object `E` whose derived status is
`S`, the stream gives the same variant as `map_error_status(S, no headers,
{"error": E})`. The reference is `map_error_status`, not
`map_api_error_response`.

### Parity scope (decision 3, open for Gate 1)

The HTTP path parses the body as `WrappedError`, with
`async_openai::error::ApiError` inside. In `ApiError`, `message` is a required
string, and `code`, `type` and `param` must each be a string or `null`.
Another shape gives `Other("malformed openai error response ...")` with no
message.

Recommended: the stream parse is tolerant (see "Tolerant read"). Then parity
holds for every object that the HTTP path parses. For the other objects, the
stream is deliberately more tolerant. The cases:

- An integer `code` (vLLM sends `code: 400`). HTTP: `Other`. Stream: the
  status from the integer, for example `401` gives `Refused`.
- A missing or non-string `message`. HTTP: `Other`. Stream: the rules with an
  empty message, for example `Refused { reason: "" }`.
- A non-string `type` or `param`. HTTP: `Other`. Stream: the field is ignored.

The alternative is a strict parse, as `WrappedError` does. An object that the
strict parse rejects then gives `Other` with no message, also for a vLLM
integer code.

## Goals

1. An in-band error object in the Chat stream gives the same `ModelError`
   variant as the HTTP path gives for the same object with the derived status
   (see "Parity reference" and "Parity scope").
2. The error text holds the server message only where the HTTP path already
   puts it: in `Refused { reason }` and in the `Other` text.
3. No log line holds the server message, the raw event, or the `type` or
   `code` string.
4. Tests cover a rate-limit error object (from the capture) and an unknown
   error object, plus the cases in "Tests".
5. The Responses `error` and `response.failed` events use the same classifier
   (decision 4).
6. In `paigasus-helikon-providers-litellm`, the captured mid-stream frame
   gives the same variant as in this crate (decision 5).

## Non-goals

- A tolerant read of the Responses events. They keep their typed parse. A
  Responses `error` event whose `code` is not a string still fails as
  `malformed openai stream event`, as today.
- Reading `provider_specific_fields` (decision 2).
- A `retry_after_ms` for an in-band rate limit. An in-band error has no
  `Retry-After` header, so `RateLimited { retry_after_ms: None }`.
- A retry after content (see "Intent").
- A change to any result of the HTTP error path.
- A change to the LiteLLM `classify` rules or to the LiteLLM HTTP path. Only
  the status of the mid-stream frame changes (see "LiteLLM crate").
- Error names of other vendors (Anthropic `overloaded_error`, `api_error`,
  `rate_limit_error`). The status table holds only OpenAI and LiteLLM names.

## Anti-goals

- An in-band error that maps to a variant that the HTTP path does not give for
  the same object, inside the parity scope.
- A raw event, a server message, or a server `type` or `code` string in a log
  line.
- A healthy chunk that fails the turn because it has an `error` key that is
  not an object (for example `"error": null`). Some OpenAI-compatible servers
  send `"error": null` on a normal chunk (see the comment at
  `paigasus-helikon-providers-litellm/src/model.rs`, mid-stream check).

## Approaches

**A. Get a status from the error object, then use the HTTP rules (chosen).** A
numeric `code` becomes the status. Else a small table maps known `type` and
`code` values to a status. The HTTP path and the stream path share one
classifier, with the rule order of the HTTP path.

**B. A separate classifier for the stream.** It maps `type` and `code` directly
to variants. It copies the HTTP rules, so the two paths can diverge. Rejected.

**C. Every in-band error gives `Unavailable`.** Simple, and every error
becomes retryable. It loses `ContextLengthExceeded` and `Refused`, so it fails
goal 1. Rejected.

## Design

### Shared classifier (`src/error.rs`)

A new core function:

```rust
pub(crate) enum ErrorOrigin {
    Http(reqwest::StatusCode),
    Stream(Option<reqwest::StatusCode>),
}

pub(crate) fn classify_api_error(
    origin: ErrorOrigin,
    code: Option<&str>,
    ty: Option<&str>,
    message: &str,
    retry_after_ms: Option<u64>,
) -> ModelError
```

The signature takes no `async_openai` type, so the stream path does not build
a vendor struct. `ErrorOrigin` makes "HTTP with no status" impossible.

The rules, in this order (the order of `map_error_status`):

1. Status 500..=599 → `Unavailable`.
2. Status 429 → `RateLimited { retry_after_ms }`.
3. `code == "context_length_exceeded"` → `ContextLengthExceeded`.
4. `type == "content_filter"` → `Refused { reason: message }`.
5. Status 401 or 403 → `Refused { reason: message }`.
6. Else → `Other`.

Rules 1 and 2 move before rules 3 and 4. Today `map_error_status` returns
before it reads the body for these statuses. So the move changes no HTTP
result. It makes the stream give the same result as HTTP for an object such
as `{"type":"content_filter","code":"500"}`: `Unavailable`, with no message
in the text.

`map_api_error_response(resp, retry_after_ms)` stays and calls
`classify_api_error(ErrorOrigin::Http(resp.status_code), ...)`. The existing
tests of `src/error.rs` stay unchanged and green.

The `Other` text:

- HTTP (unchanged): `openai api error [{status}]: {message}`.
- Stream with a status: `openai stream error [{status}]: {message}`.
- Stream with no status: `openai stream error: {message}`.

`{status}` is the `Display` of `reqwest::StatusCode`, for example
`400 Bad Request`. The text holds no `type` or `code` string. It holds only a
checked 3-digit status. The prefix `openai stream error` differs from
`malformed openai stream event`, so a caller can tell an in-band API error
from a schema problem.

### Status from an in-band error object

`fn inband_status(code: Option<&str>, ty: Option<&str>) -> Option<StatusCode>`,
in `src/error.rs`. The first rule that matches wins:

1. `code` is exactly 3 ASCII digits and the number is 400..=599 → that
   status. This covers LiteLLM (`"429"`, `"500"`, `"400"`) and an integer
   `code` that the read has made a string.
2. `code` is `rate_limit_exceeded` or `insufficient_quota`, or `type` is
   `throttling_error` → 429.
3. `code` is `invalid_api_key`, or `type` is `authentication_error` → 401.
4. `code` or `type` is `server_error`, or `type` is `internal_server_error` →
   500.
5. Else → `None`.

Evidence for the values: `throttling_error`, `internal_server_error` and
`authentication_error` are in the LiteLLM capture. `rate_limit_exceeded`,
`insufficient_quota`, `invalid_api_key` and `server_error` are values that
OpenAI uses in its HTTP error bodies. OpenAI sends `insufficient_quota` with
HTTP 429, so rule 2 gives the same variant as HTTP (`RateLimited`). A value
that is not in this table gives `None`. With `None`, only classifier rules 3,
4 and 6 can match.

Rule 1 comes first. So a LiteLLM error with `code: "500"` gives `Unavailable`,
also when its upstream was an auth error. This is decision 2: HTTP gives the
same for status 500. A consequence: if that frame is the first item,
`RetryingModel` retries it up to `max_attempts`, and each retry fails again.
HTTP 500 has the same cost today.

### Tolerant read of the error object

No serde struct. Read the fields from the `serde_json::Value` of `error`:

- `message`: `as_str()`, else the empty string.
- `type`: `as_str()`, else `None`.
- `code`: `as_str()`, else `as_u64()` as a decimal string, else `None`.
- Other keys (`param`, `provider_specific_fields`, `object`) are ignored.

This read cannot fail. `paigasus-helikon-providers-litellm/src/model.rs`
reads its error body in the same way. This is the tolerant read of decision 3.

### Detection in the Chat loop (`src/backend/chat.rs`, `invoke`)

Replace the single `parse_event::<CreateChatCompletionStreamResponse>(&data)`
call with these steps:

1. `parse_json(&data)` gives a `Value`. On failure: the existing `NotJson`
   path.
2. If the `Value` is an object with a key `error` whose value is a JSON
   object, the event is an in-band error. Read it, get the status, and call
   `classify_api_error(ErrorOrigin::Stream(status), ..., None)`.
3. Else → `parse_value::<CreateChatCompletionStreamResponse>(value, len)` and
   `.map_err(ParseFailure::without_event_type)`, as today. An `error` value
   that is not an object (`null`, a string, a number, a bool, an array) does
   not make the event an in-band error. The typed parse ignores the key. A
   healthy chunk with such a key parses. Another event with such a key fails
   as `malformed openai stream event`, as today, with no payload text.

An object with an `error` object and `choices` is an in-band error. The error
wins, and the loop yields no item from that chunk. An `"error": {}` is an
in-band error with no status: `Other` with the text `openai stream error: `.

On an in-band error the loop yields `Err(e)` and returns, as the parse-failure
path does today. So no `Finish` follows, also when a finish chunk came before
the error (the SMA-522 rule). The parse-failure path does not check the cancel
token before its `Err`. The in-band path does the same (builder's call: keep
the two error paths alike; SMA-894 covers only `Ok` items).

The loop writes one DEBUG line on target `paigasus::openai::chat` with
`kind = "api_error"` and the variant name (`rate_limited`, `unavailable`,
`refused`, `context_length_exceeded`, `other`). The line holds no message, no
`type`, no `code` and no other payload value.

The variant name comes from a shared function in `src/error.rs`. Move the
inline match from `gate_stream_error` in `src/backend/responses.rs` into that
function, and call it from both backends. Do not copy the match.

### Responses backend (`src/backend/responses.rs`, `consume_inner`)

Decision 4. Two arms change. Today both give `ModelError::Other` with the
plain server message.

- `ResponseStreamEvent::ResponseError(e)` (the `error` event). The type of
  async-openai 0.43 is `ResponseErrorEvent { code: Option<String>, message:
  String, param: Option<String>, .. }`. It has no `type`. Map it with
  `classify_api_error(ErrorOrigin::Stream(inband_status(code, None)), code,
  None, &message, None)`.
- `ResponseStreamEvent::ResponseFailed(e)` (the `response.failed` event). The
  error is `e.response.error: Option<ResponseError>`, with `code:
  ResponseErrorCode`, `message: String` and `type: Option<String>`.
  `ResponseErrorCode` is an enum with snake-case names and an untagged
  `Other(String)`. Get its wire string with `serde_json::to_value(&code)` and
  `as_str()`. Map it with `classify_api_error(ErrorOrigin::Stream(
  inband_status(code, type)), code, type, &message, None)`.
  - With no `error` object: keep the text `response.failed with no error
    details` as `ModelError::Other`. It holds no payload.

Examples: `code: "server_error"` gives `Unavailable`. `code:
"rate_limit_exceeded"` gives `RateLimited { retry_after_ms: None }`. An
unknown code, for example `invalid_prompt`, gives `Other` with the text
`openai stream error: {message}`. So the `Other` text now has the prefix
`openai stream error:`, where today it is the plain message.

The log line of the `error` arm changes. Today it is a WARN line on
`paigasus::openai::responses` with the `code` and the `message`. After the
change it is a WARN line with `kind = "api_error"` and the variant name only,
by goal 3. The `response.failed` arm writes the same line. The message stays
in the error text, where the README already documents it.

The terminal guard is not changed. These arms return `Err`, and
`consume`/`gate_stream_error` treat it as terminal as today. An error event
after the terminal event is still dropped.

### LiteLLM crate (`paigasus-helikon-providers-litellm/src/model.rs`)

Decision 5. The mid-stream check calls `error_from_body(500, ...)` for every
frame with a non-null `error` (`src/model.rs`, mid-stream check). LiteLLM puts
the HTTP status of the error in `code` as a 3-digit string (see "Wire
evidence").

Change: take the status from `error.code` when it is exactly 3 ASCII digits
in 400..=599. Else keep 500. Pass that status to `error_from_body`. The
LiteLLM `classify` rules do not change. Results for the captured frames:

- `code: "429"` → `RateLimited { retry_after_ms: None }` (today
  `Unavailable`).
- `code: "400"` with the class name `ContextWindowExceededError` in the
  message → `ContextLengthExceeded` (today the same, because `classify`
  checks the class name before the status).
- `code: "500"` → `Unavailable` (no change).
- `code: "400"` with another message → `Other` with `litellm http 400`
  (today `Unavailable`).

So the captured rate-limit frame (`code: "429"`) and the `code: "500"` frame
now give the same variant through both crates. The context-window frame
(`code: "400"`) does not: the LiteLLM crate gives `ContextLengthExceeded`
from the class name in the message, and the OpenAI crate gives `Other`,
because it does not read the message (decision 2). The two classifiers also
stay different for other inputs (for example a LiteLLM budget error). That
is outside this change.

The LiteLLM crate gets its own small `status_from_code` function. It does not
depend on the OpenAI crate. The two crates do not share code today.

### Docs

- `crates/paigasus-helikon-providers-openai/README.md`:
  - The paragraph that lists where the server message can reach the caller
    (today "two cases", line 49): add the Chat in-band error. Remove the
    claim that a WARN log line holds the message of an `error` event.
  - Say that a Chat in-band error object, a Responses `error` event and a
    Responses `response.failed` event give the same variant as an HTTP error
    with the same code, that their `Other` text starts with
    `openai stream error`, and that `RetryingModel` does not retry an in-band
    error that comes after content.
- `crates/paigasus-helikon-providers-litellm/README.md`: it does not describe
  the mid-stream check today. No edit. This is a conscious call.
- `docs/book/src/concepts/model-providers.md`, the OpenAI paragraph at line
  131 ("The adapter sends each request once ..."): add the same facts in one
  or two sentences, with a link to "Retrying transient errors". If the
  LiteLLM section of that page names the error variants, bring it into line.
  Run `mdbook build docs/book`.
- The `CHANGELOG.md` of both crates, `[Unreleased]`: one bullet each. The
  SMA-893 PR (#444) added its bullets by hand, so this change does the same.

### Semver

No public API changes. All new items are `pub(crate)` or private. The
behaviour changes (a typed variant in place of `Other`; a new `Other` text
prefix for Responses; a WARN line without the message) are bug fixes. Commit
types: `fix(providers-openai)` and `fix(providers)` (the scope
`providers-litellm` is not in `.versionrc`). PR title scope:
`providers`. release-plz gives a patch bump to both crates and the facade
cascade.

## Tests

### Fixtures

`tests/fixtures/chat_litellm_inband_error_rate_limit.txt`: label CAPTURED,
from a LiteLLM proxy. The bytes in "Wire evidence", with a `:` comment header
that follows CONTRIBUTING "Wire-format fixtures" and the header of
`tests/fixtures/chat_text_usage_trailing.txt`. The header names: the
endpoint, LiteLLM 1.112.3, the image digest, the date, that the upstream
frames were synthetic (the bytes that LiteLLM sent are real), the SHA-256 of
the raw capture, and the edits in three parts (Removed, Added, Changed). The
existing `crates/paigasus-helikon-providers-openai/tests/fixtures/*.txt text
eol=lf` rule covers the file.

Other wire cases are inline and HAND-AUTHORED. Each names its source in a
comment: the LiteLLM capture for the key set, the `ApiError` type of
async-openai 0.43, or (for the integer code) the vLLM shape.

### Unit tests (`src/error.rs`)

1. `inband_status` for each row of its table, and for `"600"`, `"399"`,
   `"099"`, `"4290"`, `"4a9"`, and both `None`.
2. Parity table. Each row is a JSON body `{"error": E}`. For each row with a
   derived status `S`, compare the variant of
   `map_error_status(S, &HeaderMap::new(), body)` with the variant of the
   stream path for `E`. Compare the variant only. Rows (each `E` must parse as
   `ApiError`, so it is inside the parity scope):
   - `code: "429"`; `code: "500"`; `code: "503"`; `code: "401"`;
     `code: "403"`; `code: "400"`.
   - `type: "content_filter", code: "500"` → both `Unavailable`.
   - `type: "content_filter", code: "429"` → both `RateLimited`.
   - `type: "server_error", code: "context_length_exceeded"` → both
     `Unavailable`.
   - `type: "throttling_error", code: null` → both `RateLimited`.
   - `type: "authentication_error", code: null` → both `Refused`.
   - `type: "invalid_request_error", code: "400"`,
     `param: "messages"` → both `Other`.
3. `classify_api_error` with `Stream(None)`: `context_length_exceeded` →
   `ContextLengthExceeded`; `content_filter` → `Refused`; anything else →
   `Other` with the text `openai stream error: {message}`.
4. The tolerant read: an integer `code`, a non-string `message`, `null`
   fields, unknown keys, `{}`.

### Wiremock tests (`tests/chat_streaming.rs`)

1. The captured fixture → `TokenDelta("Hel")`, `TokenDelta("lo")`, then
   `Err(RateLimited { retry_after_ms: None })`. No `Finish`. Nothing after the
   error.
2. Unknown object
   `{"error":{"message":"m","type":"sma902_unknown_type","code":"sma902_unknown_code"}}`
   → `Err(Other)`. The text starts with `openai stream error:`. It does not
   contain `malformed openai stream event` or either unknown string.
3. `{"error":{"message":"m","type":"server_error","param":null,"code":null}}`
   → `Unavailable`.
4. Integer code `{"error":{"message":"m","type":"BadRequestError","code":400}}`
   → `Other` whose text contains `[400 Bad Request]`.
5. Integer code 429 → `RateLimited`.
6. `code: "401"` → `Refused { reason: "m" }`.
7. `{"error":{"message":"too long","type":"invalid_request_error","code":"context_length_exceeded"}}`
   → `ContextLengthExceeded`.
8. A healthy chunk with `"error": null` → normal events and `Finish`.
9. A healthy chunk with `"error": "x"` → normal events and `Finish`.
10. A valid chunk with a content delta and `"error":{"message":"m","code":"500"}`
    → `Err(Unavailable)` and no `TokenDelta` from that chunk.
11. An in-band error after a finish chunk → `Err`, no `Finish`.

### Log and leak tests (`src/backend/chat.rs`, `mod tests`)

`test_tracing` and `test_support` are private to the crate, so these tests go
in `src/backend/chat.rs` `mod tests`, after the SMA-893 tests, and call
`assert_canary()`.

1. Change `error_object_chunk_gives_err_without_payload`. Its body
   `{"error":{"message":"SMA893_SENTINEL_c2"}}` is now an in-band error with
   no status. The message is in the error text by design (goal 2). The new
   assertions: the item is `Err(Other)`; the text starts with
   `openai stream error:`; no log line holds the sentinel. Add a helper that
   checks only log lines (`assert_no_sentinel` also checks the error text).
   Rename the test to say what it checks now.
2. A message sentinel `SMA902_SENTINEL_MSG` in an in-band rate-limit error
   and in an unknown error. No captured log line holds the
   sentinel.
3. The `type` and `code` strings: check them only in log lines whose target
   starts with `paigasus::`. A check against all lines is not stable: a hyper
   DEBUG line holds the random wiremock port, which can contain `429`.

### Responses tests

1. `tests/responses_streaming.rs` with `responses_failed.txt`
   (`code: "server_error"`) → `Err(Unavailable)`. Update every existing test
   that expects `Other` for this fixture or for an `error` event with
   `code: "server_error"`. Each changed assertion names SMA-902.
2. An `error` event with `code: "rate_limit_exceeded"` → `RateLimited`.
3. An `error` event with `code: null` → `Other` whose text starts with
   `openai stream error:`.
4. A `response.failed` event with `code: "invalid_prompt"` → `Other` whose
   text starts with `openai stream error:` and does not contain
   `invalid_prompt`.
5. A `response.failed` event with no `error` object → `Other` with the text
   `response.failed with no error details`.
6. The tests for an error event after the terminal event (for example
   `responses_failed_after_completed.txt`, and the `late error` case in
   `src/backend/responses.rs`) stay green with no change.
7. Log test in `src/backend/responses.rs` `mod tests`: an `error` event with
   the message `SMA902_SENTINEL_RESP` and the code `sma902_resp_code`. No log
   line holds the message. No `paigasus::` log line holds the code.

The Responses fixtures are HAND-AUTHORED today. New inline cases follow the
`ResponseErrorEvent` and `ResponseError` types of async-openai 0.43, and say
so in a comment.

### LiteLLM tests (`paigasus-helikon-providers-litellm`)

1. A unit test of `status_from_code`: `"429"`, `"500"`, `"400"`, `"600"`,
   `"399"`, `"4290"`, a non-digit string, no `code`, a non-string `code`.
2. A stream test with the captured rate-limit frame (the error frame and
   `[DONE]` after one content chunk) → the content event, then
   `Err(RateLimited { retry_after_ms: None })`. Use the existing stream test
   setup of the crate. Add the frame as a CAPTURED fixture under
   `crates/paigasus-helikon-providers-litellm/tests/fixtures/` if that crate
   keeps its SSE fixtures there; else inline, with the provenance in a
   comment.
3. A frame with `code: "500"` → `Unavailable` (no change).
4. A frame with no `code` → `Unavailable` (no change: the default 500).

Mutation check: OpenAI Chat wiremock cases 1 and 2, Responses test 1 and
LiteLLM test 2 must fail on `main`. Record this in the PR.

## Left to the builder

- The file for the tolerant read (`src/backend/chat.rs` or a new
  `src/backend/inband.rs`).
- The name of the shared variant-name function.
- The exact README and book wording, inside the facts above.
