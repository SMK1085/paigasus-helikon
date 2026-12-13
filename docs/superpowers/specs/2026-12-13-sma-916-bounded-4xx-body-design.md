# SMA-916: Limit the read of every OpenAI error body

Status: draft for approval, revised after the adversarial challenge
Issue: SMA-916
Crate: `paigasus-helikon-providers-openai`

## 1. Intent

`post_sse` in `src/backend/transport.rs` reads the body of a 4xx response
with `response.bytes()`. This read has no time limit and no size limit. A
server that sends the headers and then stalls holds the call with no end.

SMA-914 added `read_limited_body` (2 s, 16 KiB). It applies to 429 and 402
only. This change applies it to each error status whose body is read.

## 2. Goals

- The read of an error body never takes more than 2 s.
- The adapter keeps no more than 16 KiB of an error body.
- When a limit stops the read, the error is mapped from the status.
- A body that is read in full gives the same `ModelError` as before, with
  one exception: a 401 or a 403 that the strict parser of today rejects,
  or that has an empty message (section 5.3).

## 3. Non-goals

- The Anthropic, Gemini and LiteLLM adapters. They have the same read with
  no limit (`response.bytes().await.unwrap_or_default()`). See section 9.
- A limit for the 2xx stream, or for the wait for the response headers.
- The tolerant read of the `error` object (integer `code`, no `message`) for
  statuses other than 429, 402, 401 and 403. README and the mdBook document
  the strict read for the rest.
- A change of the retry rules, or a public setting for the limits.
- A new variant for 408, 409 and 425. A body that is read in full gives
  `Other` for them today, and that stays.

## 4. Constraints

- No response body text reaches a log line or, when the body is not an
  OpenAI error object, an error text.
- A 5xx still maps from the status alone, with no body read.
- No public API change. No new dependency.

## 5. Design

### 5.1 One read path

`post_sse` has two steps for a status that is not 2xx:

1. 5xx: map with no body, as before.
2. Any other status: `read_limited_body`, then `map_error_status`.

Step 2 also covers a 3xx that `reqwest` does not follow. Today that body has
no limit either. The `Transport` error for a failed body read goes away.

### 5.2 The reader gives the reason when it stops

`read_limited_body` returns `Result<Vec<u8>, &'static str>`. The error is the
reason that the DEBUG line has today: `timeout`, `too_large` or `read_error`.
`map_error_status` takes `Result<&[u8], &'static str>`. The 5xx path returns
`ModelError::Unavailable` before any read; `map_error_status` keeps its own
5xx rule for the parity test.

Without this, a stalled 400 gives the text `malformed openai error response
(status 400 Bad Request, 0 bytes)`. That text is false, because the server
did not send a malformed body.

The DEBUG line `error body not read` keeps `reason` and `bytes`, and gets the
new field `status`.

Rename `QUOTA_BODY_TIMEOUT` to `ERROR_BODY_TIMEOUT` and
`QUOTA_BODY_MAX_BYTES` to `ERROR_BODY_MAX_BYTES`. Values do not change.

Call sites of `map_error_status` to update: the parity test in
`src/backend/inband.rs` and the unit tests in `transport.rs`. Only the
argument changes to `Ok(..)`. The doc of `a_429_is_rate_limited_for_any_body`
says that a stopped read gives an empty body. Correct it.

### 5.3 Result for each status

| Status | `error` object parsed | Body read, no `error` object | Body not read |
|---|---|---|---|
| 5xx | not applicable | not applicable | `Unavailable` (unchanged) |
| 429 | classifier (unchanged) | `RateLimited` (unchanged) | `RateLimited` (unchanged) |
| 402 | `QuotaExceeded` (unchanged) | `QuotaExceeded`, fixed text (unchanged) | same (unchanged) |
| 401, 403 | classifier, **now with the tolerant read** | **`Refused`, text A** | **`Refused`, text B** |
| Other | classifier, strict read (unchanged) | `Other`, `malformed openai error response (status S, N bytes)` (unchanged) | **`Other`, text C** |

- Text A: `openai http S: no openai error object (N bytes)`
- Text B: `openai http S: error body not read (R)`
- Text C: `openai error response body not read (status S, R)`
- Text D: `openai http S: error object has no message (N bytes)`. It replaces
  an empty reason when a 401 or a 403 has an `error` object with no message.
  Added during implementation, because an empty reason tells the user less
  than the text of today.

`S` is the status with its name, for example `403 Forbidden`. `N` is the byte
count. `R` is the reason. No text holds body content.

**Tolerant read for 401 and 403.** The strict parser rejects an integer
`code`, for example `{"error":{"message":"No credentials","code":401}}`.
Today that gives `Other` with the "malformed" text. With a fallback to
`Refused` only, the server message would be lost, and an account-limit `type`
would give `Refused` and not `QuotaExceeded`. So 401 and 403 use the branch
that 429 and 402 use. An object that the strict parser accepts gives the same
result as before, except that an empty reason becomes text D.

**401 and 403 with a body that has no `error` object.** Today this gives
`Other`. It becomes `Refused`, because the result must depend on the status
and not on the body length. Without this rule, a 15 KiB HTML page with a 401
gives `Other`, and a 17 KiB page gives `Refused`. Text A tells the user that
the answer does not have the OpenAI form, for example a proxy page.
`RetryingModel` retries neither variant, so the number of requests does not
change.

### 5.4 Behavior changes to record

1. **A body read that fails** (for example a connection reset after the
   headers) gave `Transport`, and `RetryingModel` retried it. It now gives
   the error of the status, and only a 429 is retried. For most 4xx statuses
   the same request fails again. That is not true for 408, 409 and 425: they
   lose a retry that could succeed. This is accepted, because a 408 whose
   body is read in full is not retried today. SMA-914 made the same change
   for 402. The `reqwest` cause is no longer in the error text. The reason
   `read_error` replaces it.
2. **A body of more than 16 KiB, or one that takes more than 2 s**, loses its
   message and its code. A 400 with `context_length_exceeded`,
   `content_filter` or an account-limit code then gives `Other`. Assumption:
   an OpenAI error object is much smaller than 16 KiB. We have no capture
   that proves it for each error. The risk is a proxy that sends a large
   error object. The reason `too_large` in the text shows this case.
3. 401 and 403 with no strict error object give `Refused` or the result of
   the classifier (section 5.3).

## 6. Approaches

| Approach | Trade-off | Result |
|---|---|---|
| **A. One bounded read for every status that is not 2xx or 5xx. The reader returns the reason when it stops.** | Small change. One path. An honest error text. | **Chosen** |
| B. Reuse the reader as it is (empty `Vec` for "not read"). | Two lines less. The error text says "malformed ... 0 bytes" for a stall. | Rejected |
| C. Put a timeout on `response.bytes()` and return `Transport`. | `RetryingModel` retries a 4xx that cannot succeed. It has no size limit. The issue asks for a map from the status. | Rejected |
| D. A larger size limit for the statuses other than 429 and 402. | Keeps the code of a large 400 body. Two limits to explain. We know of no OpenAI body that needs it (assumption). The issue asks to reuse the SMA-914 reader. | Rejected |
| E. The strict read stays for 401 and 403. | No change of the read rule. It loses the server message for an integer `code`. | Rejected |

## 7. Tests

Unit tests in `transport.rs` (`map_error_status`):

- `Err("timeout")` for 304, 400, 404, 413 and 422 gives `Other` with
  `body not read`, the status and the reason, and not the text `malformed`.
- `Err("timeout")` for 429 with `Retry-After` gives `RateLimited` with the
  value. For 402 it gives `QuotaExceeded` with the fixed text.
- 401 and 403: `Err(..)` gives text B. A non-JSON body gives text A, and the
  body sentinel is not in it. An integer `code` gives `Refused` with the
  server message. An integer `code` with `type: insufficient_quota` gives
  `QuotaExceeded`.
- A non-JSON body for 400 keeps the "malformed" text (the test of today).

Wire tests in a new file `tests/error_body_limit_wire.rs`. A raw
`TcpListener` sends the headers and part of the body, then holds the socket.
These tests fail on the old code:

- Stalled 400, 401 and 403: the variant of the table, in less than 10 s. The
  outer test limit is 20 s. The old read fails there, because the server
  holds the socket for 30 s.
- 400 with a connection that closes in the middle of the body: `Other`, not
  `Transport`.
- 400 with a `context_length_exceeded` body of 16 385 bytes: `Other` with
  `too_large`.

These tests are controls. They pass on the old code too:

- The same body with exactly 16 384 bytes gives `ContextLengthExceeded`.
- A chunked 400 body that arrives in small parts is read whole and keeps its
  code.

The raw-socket helpers are in `tests/quota_wire.rs`. Move them to
`tests/common/mod.rs` with `#![allow(dead_code)]`, as the Anthropic crate
does, so that all files use one copy. `tests/responses_transport_error.rs`
has a third copy of the request read. Use the shared one there too. The tests of
`quota_wire.rs` must pass with no change to an assertion.

## 8. Documents

Update in the same PR:

- The crate `README.md`: the paragraph about the 16 KiB read, and the
  sentence that names 429 and 402 as the only statuses with the tolerant
  read (401 and 403 now have it too).
- `docs/book/src/concepts/model-providers.md`: the same two places.
- The crate `CHANGELOG.md`, `[Unreleased]`: one `Fixed` entry and
  `Upgrade notes` for section 5.4.
- The docs of `post_sse`, `read_limited_body`, `map_error_status` and the
  constants.

No version bump by hand. release-plz makes the patch release.

## 9. Follow-up

The Anthropic, Gemini and LiteLLM adapters read an error body with no limit,
for 5xx too. The Gemini and LiteLLM reads are also outside the
cancel `select!`, so a cancel cannot stop them. LiteLLM also does this read
for a 2xx that is not SSE. File one Linear issue for these three adapters
after approval.
