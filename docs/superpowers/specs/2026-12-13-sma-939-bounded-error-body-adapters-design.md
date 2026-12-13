# SMA-939: Limit the read of an error body in the Anthropic, Gemini and LiteLLM adapters

Status: draft for approval, revised after the adversarial challenge
Issue: SMA-939
Crates: `paigasus-helikon-providers-anthropic`, `-gemini`, `-litellm`
Reference: SMA-916 (#468), the same fix in the OpenAI adapter

## 1. Intent

Each of the three adapters reads the body of an error response with
`response.bytes().await.unwrap_or_default()` in `src/model.rs`. This read has
no time limit and no size limit. A server that sends the headers and then
stalls holds the call with no end. In Gemini and LiteLLM the read is also
outside the cancel `select!`, so a cancel cannot stop it.

## 2. Goals

- The read of an error body never takes more than 2 s.
- The adapter keeps no more than 16 KiB of an error body.
- When the read stops, the error is mapped from the status, and its text
  names the reason if the variant has a text.
- A cancel stops the read, and the stream ends with no item.
- A body that is read in full gives the same `ModelError` as before, with one
  exception: some Anthropic 429 and 402 bodies (section 5.4).

## 3. Non-goals

- A change in the OpenAI or Bedrock adapter.
- A limit for the SSE stream, or for the wait for the response headers.
- A public setting for the limits, or a change of the retry rules.
- A change to the text of an error whose body is read in full (the raw text in
  Anthropic and Gemini, the first 512 bytes in LiteLLM).

## 4. Constraints

- No body text reaches a log line from the new code.
- No public API change. No new dependency, also for tests. No new crate.

## 5. Design

### 5.1 The reader

Each crate gets a private module `src/error_body.rs` with
`ERROR_BODY_TIMEOUT` (2 s), `ERROR_BODY_MAX_BYTES` (16 × 1024) and:

```rust
pub(crate) async fn read_limited_body(
    response: reqwest::Response,
) -> Result<Vec<u8>, &'static str>
```

The code is the reader of the OpenAI adapter (`src/backend/transport.rs`).
One time limit applies to the whole read. `Err` holds the reason: `timeout`,
`too_large` or `read_error`. Each `Err` logs one DEBUG line,
`error body not read`, with `status`, `reason` and `bytes`. The log targets
are `paigasus::anthropic::http`, `paigasus::gemini::http` and
`paigasus::litellm::http`. The LiteLLM line also has `call_id`, as the other
line on that target has.

A partial body is dropped. It is not parsed and not shown (see 5.6, item 4).
A comment in each of the four copies names the other three files, so that a
later change of a limit finds them all.

### 5.2 A 5xx reads its body too

The OpenAI adapter does not read a 5xx body. These three adapters must read
it, because the body can change the variant today:

- Anthropic: `billing_error` at any status gives `QuotaExceeded`.
- Gemini: `BILLING_DISABLED` at any status gives `QuotaExceeded`.
- LiteLLM: an upstream account-limit code, or a context-window error, is
  found before the status rules.

`RetryingModel` retries `Unavailable` but not these variants. Without the
body, it would retry an error that cannot clear. The cost is up to 2 s for
each attempt when a 5xx body stalls.

### 5.3 Result when the body is not read

`S` is the numeric status. `R` is the reason. Text T is
`error body not read (http S, R)`. The existing classifier of each crate gets
text T as the message, with an empty type and no code. So the status rules of
today give the result.

| Status | Anthropic | Gemini | LiteLLM |
|---|---|---|---|
| 429 | `RateLimited` with `retry-after` (**new rule**, 5.4) | `RateLimited` with `Retry-After` | `RateLimited` with `Retry-After` |
| 402 | `QuotaExceeded`, text T (**new rule**, 5.4) | `Other` | `Other` |
| 401, 403 | `Rejected`, empty type, text T | `Refused`, text T | `Refused`, text T |
| 400, 404, 413 | `Rejected`, empty type, text T | `Other` | `Other` |
| 500, 502, 503, 504 | `Unavailable` | `Unavailable` | `Unavailable` |
| 501, 529 | `Unavailable` | `Other` | `Other` |
| 2xx that is not SSE | not applicable | not applicable | `Other` |
| Any other | `Other` | `Other` | `Other` |

Each `Other` holds text T after the prefix that the crate uses today. LiteLLM
adds the content type and the call id to text T, as for a body with no
`error` key. Gemini and LiteLLM do not give a special meaning to 402 today,
and that stays.

A Gemini 400 is the one exception to the prefix. Its default label is
`INVALID_ARGUMENT`, which the server did not send. An unread 400 gives
`gemini http 400: error body not read (R)`.

Call changes:

- Anthropic: the code in `post_once` that turns a body into a `SendFailure`
  moves to a pure function in `error.rs`,
  `failure_from_body(status, body: Result<&[u8], &'static str>, retry_after_ms)`.
  `Err(r)` gives an empty type, text T and `forced_choice_rejected: false`.
- Gemini `classify_http` takes the same `Result`.
- LiteLLM `error_from_body` takes the same `Result`. On `Err` it passes
  `is_parsed_error_message = false`. The in-band call passes `Ok(..)`.

**Anthropic forced-choice fallback.** A 400 whose body is not read is not a
forced-choice rejection. The adapter returns `Rejected`, sends no second
request, and does not record the rejection, so the next call on the handle
uses the forced path again. A rejection that is read, and then a second request whose body
stalls, has two reads. Each read has its own limit.

### 5.4 New status rules in Anthropic

`map_error_type` has no rule for a 429 or a 402 with no known type. Both give
`Other` today, and `RetryingModel` does not retry that 429. Add two rules
after the type rules:

- 429 with **any other type** gives `RateLimited { retry_after_ms }`. The
  other three adapters do this today.
- 402 with an **empty type** gives `QuotaExceeded`. Anthropic documents 402 as
  `billing_error`. If the message is empty, it is
  `anthropic http 402 payment required`. A non-empty type at 402 keeps its
  result, because the test `http_402_409_422_with_auth_error_type_map_to_other`
  fixes that.

These rules also apply to a body that is read, for example a proxy page.
Without this, a 15 KiB page with a 429 gives `Other` and a 17 KiB page gives
`RateLimited`.

### 5.5 Cancel

Gemini and LiteLLM read the body in a `select!` with `biased` and the cancel
branch first, as for the send. A cancel returns with no item. The Anthropic
read is already inside the `select!` of the send. A test proves it.

### 5.6 Behavior changes to record

1. A body of more than 16 KiB, or one that takes more than 2 s, loses its
   message, type and code. Then a billing error gives the result of the
   status. `RetryingModel` retries it at 429 and at each 5xx that gives
   `Unavailable`. A 400 with a
   context-length message gives `Rejected` or `Other`, not
   `ContextLengthExceeded`. A LiteLLM 400 of type `content_policy_violation`
   or `no_db_connection` gives `Other`, not `Refused`. Assumption: a real error object is much smaller
   than 16 KiB. We have no capture that proves it for each error. The risk is
   highest for LiteLLM, because a proxy can put a long upstream message in
   the body. The reason `too_large` shows this case.
2. A body read that fails gave an empty message. The text now names the
   reason. The variant does not change, except for an Anthropic 429 or 402.
3. An Anthropic 429 with no known `error.type` gave `Other`. It now gives
   `RateLimited`, and `RetryingModel` retries it. A 402 with no `error.type`
   gave `Other`. It now gives `QuotaExceeded`.
4. A body that is too large or late gave its text in the error (raw in
   Anthropic and Gemini, the first 512 bytes in LiteLLM). The error now has
   the status and the reason only. LiteLLM keeps the content type and the call
   id. This affects the diagnosis of a large proxy page. It is accepted, so
   that the result has the same form in all four adapters.
5. An Anthropic forced-choice rejection whose body is not read does not start
   the native fallback. The caller gets `Rejected`.

## 6. Approaches

| Approach | Trade-off | Result |
|---|---|---|
| **A. A private copy of the reader in each crate.** | About 45 lines, three more times. No public API, no release coupling. The crates share no HTTP code today. | **Chosen** |
| B. One shared reader in `paigasus-helikon-core`. | One copy. `core` gets a dependency on `reqwest`, and all crates need a release in step. | Rejected |
| C. A new shared crate for HTTP helpers. | One copy. A new published crate and its release work for about 45 lines. | Rejected |
| D. Map a 5xx from the status alone, as OpenAI does. | No 2 s wait for a stalled 5xx. It loses `QuotaExceeded` for a billing error at 5xx, which SMA-914 and SMA-915 added. | Rejected |

## 7. Tests

Unit tests:

- Anthropic `map_error_type`: 429 with an empty and with an unknown type, 402
  with an empty type, and 402 with an empty message.
- Anthropic `failure_from_body`, Gemini `classify_http` and LiteLLM `error_from_body`: `Err("timeout")` for
  each row of the table in 5.3, with text T and the `Retry-After` value. For
  Anthropic, also `forced_choice_rejected == false`.

Wire tests in a new file `tests/error_body_limit_wire.rs` in each crate. A
raw `TcpListener` sends the headers and part of the body, then holds the
socket for 30 s. The helpers go in `tests/common/mod.rs` of each crate. The
Anthropic crate has that file already.

These tests fail on the old code:

- A stalled 400, 403, 429 and 503 gives the variant of the table in less than
  10 s. For LiteLLM, a stalled 200 with `application/json` too.
- A body that arrives one byte each 500 ms stops at the time limit.
- An error object that the crate maps to a special variant, padded to 16 385
  bytes, gives the result of the status, and the text names `too_large`.
  Anthropic: 400 with "credit balance is too low" gives `Rejected`. Gemini:
  403 with `BILLING_DISABLED` gives `Refused`. LiteLLM: 400 with
  `ContextWindowExceededError` gives `Other`.
- Anthropic: a forced-choice rejection padded to 16 385 bytes gives
  `Rejected` and exactly one request.
- Anthropic: a normal rejection, then a second request whose body stalls,
  gives the error of the second status in less than 10 s. The first reply has
  `connection: close`.
- A connection that closes in the middle of the body names `read_error`.
- Gemini and LiteLLM: a cancel during a stalled read ends the stream with no
  item.

These tests are controls. They pass on the old code too:

- The same body with exactly 16 384 bytes keeps its special variant.
- A billing error in a 5xx body that is read gives `QuotaExceeded` (a guard
  for section 5.2).
- Anthropic: a cancel during a stalled read ends the stream with no item.

The DEBUG line has no test. Anthropic and Gemini have no capture module, and
the line has only the status, the reason and the byte count. The OpenAI
adapter tests the same code.

## 8. Documents

Update in the same PR:

- The `README.md` of each of the three crates: the limits and the result when
  the body is not read. Anthropic: the 429 and 402 rules.
- `docs/book/src/concepts/model-providers.md`: the same, in the section of
  each provider.
- The `CHANGELOG.md` of each crate, `[Unreleased]`: one `Fixed` entry and
  `Upgrade notes` for section 5.6.
- The module docs of `error.rs` in the Anthropic crate, and the docs of
  `classify_http`, `error_from_body` and `is_parsed_error_message`.

No version bump by hand. release-plz makes the patch releases.
