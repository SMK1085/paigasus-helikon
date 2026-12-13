# SMA-916: Limit the read of every OpenAI error body

Status: draft for approval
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
  one exception (section 5.3, 401 and 403).

## 3. Non-goals

- The Anthropic, Gemini and LiteLLM adapters. They have the same read with
  no limit (`response.bytes().await.unwrap_or_default()`). See section 9.
- A limit for the 2xx stream, or for the wait for the response headers.
- The tolerant read of the `error` object (integer `code`, no `message`) for
  statuses other than 429 and 402. README and the mdBook document the strict
  read.
- A change of the retry rules, or a public setting for the limits.
- No change for 408 and 409. They stay `Other`.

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

### 5.2 The reader tells "not read" from "empty"

`read_limited_body` returns `Option<Vec<u8>>`. `None` means that a limit or
a read error stopped the read. `map_error_status` takes `Option<&[u8]>`. The
5xx path passes `None`.

Without this, a stalled 400 gives the text `malformed openai error response
(status 400 Bad Request, 0 bytes)`. That text is false, because the server
did not send a malformed body.

Rename `QUOTA_BODY_TIMEOUT` to `ERROR_BODY_TIMEOUT` and
`QUOTA_BODY_MAX_BYTES` to `ERROR_BODY_MAX_BYTES`. Values do not change. The
DEBUG line (`error body not read`, with `reason` and `bytes`) does not
change.

### 5.3 Result for each status

| Status | Error object parsed | Body read, no error object | Body not read |
|---|---|---|---|
| 5xx | not applicable | not applicable | `Unavailable` (unchanged) |
| 429 | classifier (unchanged) | `RateLimited` (unchanged) | `RateLimited` (unchanged) |
| 402 | `QuotaExceeded` (unchanged) | `QuotaExceeded`, fixed text (unchanged) | same (unchanged) |
| 401 | classifier (unchanged) | **`Refused`, fixed text** | **`Refused`, fixed text** |
| 403 | classifier (unchanged) | **`Refused`, fixed text** | **`Refused`, fixed text** |
| Other | classifier (unchanged) | `Other`, `malformed openai error response (status S, N bytes)` (unchanged) | **`Other`, `openai error response body not read (status S)`** |

"Error object parsed" uses the parser of today: tolerant for 429 and 402,
strict (`WrappedError`) for the rest.

The fixed texts are `openai http 401 unauthorized` and `openai http 403
forbidden`. They follow the form of `openai http 402 payment required`.

**401 and 403 with a body that is read but has no error object.** Today this
gives `Other` with the "malformed" text. It becomes `Refused`. Reason: the
result must depend on the status, not on the body length. Without this rule,
a 15 KiB HTML page with a 401 gives `Other`, and a 17 KiB page gives
`Refused`. The 429 and 402 rules already work in this way. `RetryingModel`
retries neither variant, so the number of requests does not change.

### 5.4 Behavior changes to record

1. **A body read that fails** (for example a connection reset after the
   headers) gave `Transport`, and `RetryingModel` retried it. It now gives
   the error of the status, and a 4xx other than 429 is not retried. The
   server already gave its answer with the status, so the same request fails
   again. SMA-914 made the same change for 429 and 402.
2. **A body of more than 16 KiB, or one that takes more than 2 s**, loses its
   message and its code. A 400 with `context_length_exceeded`,
   `content_filter` or an account-limit code then gives `Other`. An OpenAI
   error object is much smaller than 16 KiB. The risk is a proxy that sends
   a large error object.
3. 401 and 403 with no error object give `Refused` (section 5.3).

## 6. Approaches

| Approach | Trade-off | Result |
|---|---|---|
| **A. One bounded read for every status that is not 2xx or 5xx. `Option` marks "not read".** | Small change. One path. An honest error text. | **Chosen** |
| B. Reuse the reader as it is (empty `Vec` for "not read"). | Two lines less. The error text says "malformed ... 0 bytes" for a stall. | Rejected |
| C. Put a timeout on `response.bytes()` and return `Transport`. | `RetryingModel` retries a 4xx that cannot succeed. It has no size limit. The issue asks for a map from the status. | Rejected |
| D. A larger size limit for the statuses other than 429 and 402. | Keeps the code of a large 400 body. Two limits to explain. No known OpenAI body needs it. | Rejected |

## 7. Tests

Unit tests in `transport.rs` (`map_error_status`):

- `None` for 400, 404, 413 and 422 gives `Other` with `body not read` and
  the status, and not the text `malformed`.
- `None` and a non-JSON body for 401 and 403 give `Refused` with the fixed
  text. The body sentinel is not in the text.
- A non-JSON body for 400 keeps the "malformed" text (the test of today).

Wire tests in a new file `tests/error_body_limit_wire.rs`. A raw
`TcpListener` sends the headers and part of the body, then holds the socket:

- Stalled 400, 401 and 403: the variant of the table, in less than 10 s. The
  outer test limit is 20 s. A read with no limit fails there, because the
  server holds the socket for 30 s.
- 400 with a connection that closes in the middle of the body: `Other`, not
  `Transport`.
- 400 with a `context_length_exceeded` body of exactly 16 384 bytes gives
  `ContextLengthExceeded`. With 16 385 bytes it gives `Other` with
  `body not read`.
- A chunked 400 body that arrives in small parts is read whole and keeps its
  code.

The raw-socket helpers are in `tests/quota_wire.rs`. Move them to
`tests/common/mod.rs`, so that both files use one copy. The tests of
`quota_wire.rs` must pass with no change to an assertion.

## 8. Documents

Update in the same PR:

- The crate `README.md`: the paragraph about the 16 KiB read, and the
  sentence that says another status gives `Other` for an object that does
  not parse (401 and 403 now give `Refused`).
- `docs/book/src/concepts/model-providers.md`: the same two places.
- The crate `CHANGELOG.md`, `[Unreleased]`: one `Fixed` entry and
  `Upgrade notes` for section 5.4.
- The docs of `post_sse`, `read_limited_body`, `map_error_status` and the
  constants.

No version bump by hand. release-plz makes the patch release.

## 9. Follow-up

The Anthropic, Gemini and LiteLLM adapters read an error body with no limit,
for 5xx too. File one Linear issue for these three adapters after approval.
