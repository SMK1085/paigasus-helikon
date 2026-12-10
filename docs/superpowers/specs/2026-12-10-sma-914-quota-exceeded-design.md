# SMA-914 — `ModelError::QuotaExceeded`: stop retrying account-limit errors

- **Linear:** [SMA-914](https://linear.app/smaschek/issue/SMA-914/openai-do-not-retry-an-insufficient-quota-error-as-ratelimited)
- **Date:** 2026-12-10
- **Status:** Approved by Sven on 2026-12-10 (release type: `fix`)

## 1. Intent

A provider sends an account-limit error when the account has no credit,
has a billing problem, or is at a spend or budget cap. A person must act
(add credit, fix billing, raise the cap) before the request can succeed. A
short wait does not help.

Today several providers map such an error to `ModelError::RateLimited` or to
`ModelError::Transport`. `RetryingModel` (runtime-tokio) treats both as
transient. So it retries a request that cannot succeed, and the caller gets
the error only after the full retry budget. Other providers map the same
kind of error to `Refused`, `Rejected` or `Other`. A caller cannot see "this
is an account limit" in one place.

Sven's decision: add a new core variant, `ModelError::QuotaExceeded`, and
use it in every provider that has a clear account-limit signal ("fix it for
good on all").

## 2. Goals

1. Add `ModelError::QuotaExceeded { message: String }` to core, with a doc
   that draws the line against `RateLimited` (section 6.1).
2. `RetryingModel` does not retry `QuotaExceeded`.
3. Each provider in section 6 maps its account-limit signals to
   `QuotaExceeded`, on the HTTP path and on the stream path, with the same
   result on both.
4. The OpenAI HTTP path reads the body of a 429 to find the account-limit
   codes. The stall guard stays.
5. Each CHANGELOG records the behavior change under `### Upgrade notes`.

## 3. Non-goals

- **Time-window quotas** (Sven's scope decision 1). A quota that resets on a
  per-minute, per-hour or per-day window stays `RateLimited`. Examples:
  Gemini 429 `RESOURCE_EXHAUSTED` ("Quota exceeded for quota metric …"),
  Bedrock `ThrottlingException` ("too many tokens per day").
- **Bedrock `ServiceQuotaExceededException`.** The SDK doc says: "Your
  request exceeds the service quota for your account … You can resubmit
  your request later." That is an adjustable AWS service quota that clears
  with time, so it is in the non-goal class. Also, the `ConverseStream`
  error model in `aws-sdk-bedrockruntime` 1.158.0 does not list it, and the
  provider calls only `converse_stream`. No rule is added.
- No change to `RateLimited` itself, to the transient set, or to
  `RetryPolicy`.
- No new retry or back-off logic.
- No change to the Temporal runtime. `activities.rs` already marks every
  model error as non-retryable. (The `QuotaExceeded` type does not cross the
  Temporal boundary; a Temporal caller gets `AgentError::Other` text. This
  is documented, not changed.)
- No bounded read for other OpenAI 4xx bodies. A stalled 400 body still
  waits with no limit, as before. This is a follow-up issue.
- No manual version bumps (section 6.8).

## 4. Anti-goals

- A real rate limit must not become `QuotaExceeded`. That would stop retries
  that would succeed. Every rule matches a specific code, type, status 402
  or a fixed phrase. No rule matches on status 429 alone.
- The OpenAI HTTP path must not wait without limit for a 429 body.
- No response body reaches a log line (the existing rule in `transport.rs`).

## 5. Approaches considered

### 5.1 Target variant (decided: new variant)

| Option | Trade-off | Result |
| --- | --- | --- |
| `Refused { reason }` | No core change. But it mixes account limits with content policy and bad keys. | Rejected by Sven |
| `Rejected { status, error_type, message }` | No core change, keeps the status. But OpenAI never emits it, and it mixes account limits with every other 4xx. | Rejected by Sven |
| **New `QuotaExceeded`** | One variant for one meaning, in every provider. Needs a core release. | **Chosen by Sven** |

### 5.2 Scope of "quota" (decided: account limits only)

| Option | Result |
| --- | --- |
| **(1) Account limits only:** no credit, a billing problem, or a spend or budget cap that a person must raise. | **Chosen by Sven** |
| (2) Also time-window quotas that reset after hours (Gemini per-day). Needs `error.details` parsing that cannot be verified on the wire, and can stop retries for a quota that resets soon. | Rejected by Sven |

### 5.3 Variant shape (decided: `{ message: String }`)

| Option | Result |
| --- | --- |
| **`QuotaExceeded { message: String }`**, the same shape as `Refused`. | **Chosen** (agreed by Sven) |
| `QuotaExceeded { error_type: String, message: String }`, the same shape as `Rejected`. LiteLLM often has no type, so the field is often empty. | Rejected |

### 5.4 OpenAI 429 body read (decided: time limit and size limit)

| Option | Result |
| --- | --- |
| **Read the 429 body with a 2 s time limit and a 16 KiB size limit. A late, too large or unparsable body falls back to today's `RateLimited`.** | **Chosen** (agreed by Sven) |
| Read the 429 body with no limit, like any other 4xx. This removes the stall guard. | Rejected |
| Use a header only. OpenAI sends no quota header. | Not possible |

## 6. Design

### 6.1 Core (`paigasus-helikon-core/src/model.rs`)

Add this variant to `ModelError`, after `Rejected`:

```rust
/// The account has reached a limit that waiting does not clear: no
/// credit, a billing problem, or a spend or budget cap that a person must
/// raise. Do not retry it. A quota that resets on a time window (per
/// minute, per hour, per day) is `RateLimited`, not this variant.
#[error("quota exceeded: {message}")]
QuotaExceeded {
    /// The provider's error message.
    message: String,
},
```

`ModelError` is `#[non_exhaustive]`, so the new variant is not a breaking
API change. Also:

- The `ModelError` doc paragraph: "`Rejected` and `QuotaExceeded` are not
  transient: `RetryingModel` does not retry them."
- The `Refused` doc: replace "(content policy, account state, …)" with
  "(content policy, bad credentials, …)". Account limits go to
  `QuotaExceeded`.
- A `Display` test, like the existing one at `model.rs` (about line 1392).

### 6.2 runtime-tokio (`src/retry.rs`)

No production code change: `is_retryable` is an allow-list, and
`QuotaExceeded` is not in it.

- Update the `is_retryable` doc: "Never `ContextLengthExceeded`, `Refused`,
  `Rejected`, `QuotaExceeded`, `Other`."
- The test helper `clone_err` (about line 405) has no arm for `Rejected` or
  `QuotaExceeded`, so a scripted `QuotaExceeded` becomes `Other("unknown
  variant")`. Add both arms.
- Add a `ScriptModel` mode where `invoke` itself returns `Err` (the
  existing tests cover only a first-stream-item error).
- Tests: `is_retryable(&QuotaExceeded { .. })` is `false`. `RetryingModel`
  calls the inner model once for a `QuotaExceeded` from `invoke` and once
  for a `QuotaExceeded` as the first stream item. Each test asserts the
  variant that the caller gets, not only the call count.

### 6.3 OpenAI (`paigasus-helikon-providers-openai`)

**Signals.**

- `code` or `type` is one of: `insufficient_quota`, `billing_not_active`,
  `billing_hard_limit_reached`. OpenAI sends the same string in both
  fields; match either. `billing_not_active` comes as HTTP 429 today and is
  retried; `billing_hard_limit_reached` comes as HTTP 400.
- **HTTP status 402** (Payment Required), whatever the body is.
  OpenAI-compatible servers behind `base_url` use it for credit errors
  (OpenRouter "insufficient credits", DeepSeek "Insufficient Balance"). My
  call: 402 is a billing status by definition. Today such a body gives
  `Other` ("malformed openai error response" when `code` is an integer).

**`classify_api_error` (`src/error.rs`).** New rule order:

1. Status 5xx → `Unavailable`.
2. **`code` or `type` is an account-limit code, or the status is 402 →
   `QuotaExceeded { message }`.**
3. Status 429 → `RateLimited { retry_after_ms }`.
4. … (rest unchanged).

The quota rule comes after the 5xx rule, so a 5xx stays `Unavailable`
whatever its code. Put the code list in one `const` slice. Update the
module doc and the function doc.

**`inband_status` (`src/error.rs`).** Keep `insufficient_quota` → 429. Add
`billing_not_active` → 429 and `billing_hard_limit_reached` → 400, so the
parity rows can derive a status. A 3-digit `code` of `402` already gives
402 through rule 1.

**`model_error_kind`.** Add `ModelError::QuotaExceeded { .. } =>
"quota_exceeded"`, and a row in its unit test.

**HTTP path (`src/backend/transport.rs`).**

- `post_sse`: a 5xx keeps the early return with no body read. A 429 reads
  the body with limits:
  - Read chunk by chunk (`response.chunk()`) inside
    `tokio::time::timeout(QUOTA_BODY_TIMEOUT, …)`.
  - Stop and use an empty body when the time limit expires, when the body
    passes `QUOTA_BODY_MAX_BYTES`, or when a read fails.
  - Log one DEBUG line with the reason (`timeout`, `too_large`,
    `read_error`) and the byte count. Never the body.
  - `QUOTA_BODY_TIMEOUT` = 2 s, `QUOTA_BODY_MAX_BYTES` = 16 KiB, as named
    constants with a doc comment that gives the reason.
- `map_error_status`: a 5xx is unchanged. For a 429, read the body with the
  **tolerant** read that `map_inband_error` uses (`inband.rs`: `code` as a
  string or an unsigned integer, a non-string `message` as empty), and call
  `classify_api_error` with `ErrorOrigin::Http(429)` and `retry_after_ms`.
  Move that field read into a shared helper so that both paths use one
  function. If the body is not a JSON object with an `error` object (this
  includes the empty body), return `RateLimited { retry_after_ms }`, as
  today. A 429 never gives the "malformed openai error response" `Other`.
  Reason: `WrappedError` needs a string `code` and `param`, so a strict
  parse would give HTTP `RateLimited` but stream `QuotaExceeded` for an
  integer `code`.
- For a 402, `map_error_status` gives `QuotaExceeded` from the classifier
  when the body parses, and `QuotaExceeded` with a fixed message
  (`"openai http 402 payment required"`) when it does not.
- Update the `map_error_status` doc, the `post_sse` stall-guard comment, and
  the doc on the test `a_429_is_rate_limited_for_any_body` (about line 310).

**Tokio.** The crate already has `tokio = { workspace = true }`, and the
workspace pin has `features = ["full"]`, so `tokio::time` is present in a
lib build. No dependency change. Check with
`cargo build -p paigasus-helikon-providers-openai --lib`.

**Parity test (`src/backend/inband.rs`).** Add rows (stream and HTTP must
agree on `quota_exceeded`):

- `{"message":"m","code":"insufficient_quota","type":"insufficient_quota"}`
- `{"message":"m","code":"insufficient_quota"}`
- `{"message":"m","code":"billing_not_active","type":"billing_not_active"}`
- `{"message":"m","code":"billing_hard_limit_reached"}`
- `{"message":"m","code":"402"}`

**Wire tests (`wiremock` and a raw socket).**

- 429 with an `insufficient_quota` body → `QuotaExceeded`, message kept.
- 429 with a `billing_not_active` body → `QuotaExceeded`.
- 429 with an integer `code` and `type: insufficient_quota` →
  `QuotaExceeded` (the tolerant read).
- 429 with a `rate_limit_exceeded` body and `Retry-After: 3` →
  `RateLimited { retry_after_ms: Some(3000) }`.
- 429 with a body that is not JSON → `RateLimited`.
- **Size limit:** a valid `insufficient_quota` object padded past 16 KiB →
  `RateLimited`. This test fails if the size limit is removed.
- **Stall:** a raw `TcpListener` (precedent:
  `tests/responses_transport_error.rs`) sends the status, the headers and a
  valid `insufficient_quota` JSON prefix with a `Content-Length` larger
  than the bytes sent, then holds the socket for 30 s or more. Assert
  `RateLimited` and an elapsed time of less than 10 s. This test fails if
  the time limit is removed. Do not use `ResponseTemplate::set_delay`: it
  delays the headers too, so `send()` blocks.
- 402 with an OpenRouter-style body (integer `code`) → `QuotaExceeded`.
- A Chat stream and a Responses stream with an in-band `insufficient_quota`
  error → `QuotaExceeded`.
- **End to end:** an OpenAI model wrapped in `RetryingModel` gets a 429
  `insufficient_quota` and the mock sees exactly one request (`expect(1)`),
  with a 429 `rate_limit_exceeded` control that sees three. Add
  `paigasus-helikon-runtime-tokio` as a path-only dev-dependency, as the
  Anthropic crate does.

### 6.4 Anthropic (`paigasus-helikon-providers-anthropic`)

**Signals.**

- `error.type` = `billing_error`, at any status and on the in-stream path.
  Today a 429 `billing_error` gives `RateLimited` (chosen in SMA-868), a 402
  `billing_error` gives `Other`, and an in-stream `billing_error` (no
  status) falls to the `(None, _)` arm and gives `Transport`. The 429 and
  in-stream cases are retried.
- HTTP 400 `invalid_request_error` whose message contains `credit balance
  is too low` (ASCII case-insensitive). Today this gives `Rejected`.
- HTTP 400 `invalid_request_error` whose message contains `reached your
  specified api usage limits` (ASCII case-insensitive). This is the spend
  cap that the account owner sets. It resets only at the next billing
  period, or when a person raises it, so it is an account limit. My call;
  the phrase is not verified on the wire. Today this gives `Rejected`.

**`map_error_type` (`src/error.rs`).** New order:

1. `overloaded_error` → `Unavailable`.
2. `rate_limit_error` → `RateLimited`.
3. **`billing_error` (any status, also 5xx) → `QuotaExceeded { message }`.**
   This replaces the `(Some(429), "billing_error")` arm. The type-first
   order is intended: in Anthropic the type is the stronger signal. (In
   OpenAI the status 5xx wins, because there the code is a hint and the
   status is the rule.)
4. **`invalid_request_error` and one of the two phrases →
   `QuotaExceeded { message }`.**
5. `invalid_request_error` with `prompt is too long` →
   `ContextLengthExceeded`.
6. … (rest unchanged).

**`retry-after`.** `QuotaExceeded` carries no `retry_after_ms`. A
`retry-after` header on a `billing_error` is dropped.

**Other sites.**

- The kind-name match in `src/stream.rs` (about line 490): add
  `"quota_exceeded"`, and add a unit test for the name (today only the
  OpenAI copy has one).
- `src/lib.rs` docs and the module doc of `src/error.rs`.
- The unit test `http_429_billing_error_maps_to_rate_limited_with_retry_after`
  (`src/error.rs`, about line 171) and the wire test
  `http_429_billing_error_keeps_retry_after` (`tests/messages_wire.rs`):
  rename both and assert `QuotaExceeded`.
- New tests: 402 `billing_error`, in-stream `billing_error`, 400 credit
  balance, 400 usage limits, and a `rate_limit_error` whose message says
  "credit" (stays `RateLimited`).
- **End to end:** extend the existing `RetryingModel` test pattern in
  `tests/messages_wire.rs` (about lines 294 to 344) with a 429
  `billing_error` case that sees exactly one request.

### 6.5 LiteLLM (`paigasus-helikon-providers-litellm`)

**Capture first.** Before the code, capture the real shapes with the SMA-902
method: LiteLLM in Docker with a fake OpenAI upstream (keyless; no account
without credit is needed). Capture:

1. An upstream 429 `insufficient_quota` on the HTTP path and on the stream
   path.
2. A proxy budget error (a virtual key with `max_budget` that is already
   spent).

Store each capture as a fixture with a provenance header (CONTRIBUTING →
"Wire-format fixtures") and pin it to LF in `.gitattributes`. The rules
below are written against the shapes that the captures show. If a capture
shows a different shape, the builder follows the capture, keeps the intent
(account limits → `QuotaExceeded`, no rule on status 429 alone), and
records the difference in the PR body.

**Expected signals (to be confirmed by the captures).**

- **Upstream quota:** `error.provider_specific_fields.code` is an
  account-limit code (the same list as OpenAI). The captured SMA-902 frame
  shows that LiteLLM keeps the upstream code only there; `error.code` is
  the HTTP status and `error.message` holds the upstream *message*, which
  does not contain `insufficient_quota`.
- **Budget:** the normalised `type` contains `budget` (for example
  `budget_exceeded`) at any 4xx status, or the existing message phrases
  (`budgetexceeded`, `budget has been exceeded`) in a parsed
  `error.message` only. The status of a budget error was never measured;
  the current rule only checks 429.

**`classify` (`src/error.rs`).**

- Pass `provider_specific_fields.code` from `error_from_body` into
  `classify` as a new parameter.
- Account-limit upstream code → `QuotaExceeded { message }`.
- Budget signal at a 4xx status → `QuotaExceeded { message }` (was
  `Refused` at 429, and `Other` at another 4xx).
- Then `429` → `RateLimited`, as today.

The stream path (`status_from_code` → `error_from_body` → `classify`) uses
the same classifier.

**Tests.** Update `budget_exhaustion_429_is_refused_not_rate_limited`
(`src/error.rs`, about line 192). Add wire tests from the captures, on the
HTTP path and on the stream path. A test that cannot come from a capture
is marked HAND-AUTHORED in its fixture header.

### 6.6 Bedrock

No change (non-goal, section 3). Add one sentence to the Bedrock README and
the book: `ServiceQuotaExceededException` and `ThrottlingException` are
time-based quotas, so they are not `QuotaExceeded`.

### 6.7 Gemini

No change (non-goal, section 3). Add one sentence to the Gemini README and
the book: a 429 `RESOURCE_EXHAUSTED` stays `RateLimited`, also for a quota,
because it is a time-window quota with no billing signal.

### 6.8 Documentation

Update or add, in the same PR:

- `docs/book/src/concepts/model-providers.md`: the `ModelError` variant list
  (about line 85), the OpenAI paragraph (about line 131), the Anthropic
  paragraph (about line 172), and the "Retrying transient errors" section.
  **Add** a short mapping sentence for LiteLLM, Bedrock and Gemini (the
  book has no error-mapping text for them today). State that the
  `QuotaExceeded` type does not cross the Temporal boundary.
- `crates/paigasus-helikon-providers-openai/README.md` (lines 37 and 49).
- `crates/paigasus-helikon-providers-anthropic/README.md` (the mapping
  table and the "(checked first)" wording, lines 45 to 51).
- **Add** a mapping sentence to the LiteLLM, Bedrock and Gemini READMEs.
- `crates/paigasus-helikon-runtime-tokio/README.md` (line 37).
- `crates/paigasus-helikon-core/README.md` if it lists the variants.

### 6.9 Release

- **No manual version bumps.** Caveat 1 of `docs/runbooks/release-ascend.md`
  applies only to a PR that hand-bumps a crate that uses new core API. Here
  every crate is already published, so release-plz bumps core, the
  providers, runtime-tokio and the facade in one release PR and publishes
  them in dependency order (the SMA-418 pure-auto path).
- A release is pending: core has unreleased SMA-908 notes and release PR
  #462 is open. A hand bump would collide with it (the SMA-870 lesson).
- Every CHANGELOG entry goes under `## [Unreleased]`, after the existing
  entries.
- **Fix, not breaking** (Sven, gate 1), per the SMA-902 precedent (#461),
  which remapped variants as a fix. One PR. Each provider CHANGELOG gets
  `### Upgrade notes` for the remapped errors.
- **Follow-up issues** (Sven, gate 1): the billing-disabled signals that are
  already not retried (Bedrock `AccessDeniedException`
  "INVALID_PAYMENT_INSTRUMENT", Gemini 403 `BILLING_DISABLED`), and a time
  limit on the other OpenAI 4xx body reads. Filed as SMA-915 and SMA-916.

### 6.10 CHANGELOG entries (`## [Unreleased]`)

The repo puts caller actions under `### Upgrade notes`.

- **core, `### Added`:** `ModelError::QuotaExceeded { message }` for an
  account-limit error. `RetryingModel` does not retry it. A Temporal caller
  gets it as `AgentError::Other` text.
- **openai, `### Fixed` and `### Upgrade notes`:** `insufficient_quota`,
  `billing_not_active` and `billing_hard_limit_reached` give
  `QuotaExceeded` on the HTTP path and on both stream paths. HTTP 402 gives
  `QuotaExceeded`. The HTTP path reads up to 16 KiB of a 429 body for up to
  2 s.
- **anthropic, `### Fixed` and `### Upgrade notes`:** `billing_error` gives
  `QuotaExceeded`. A 400 "credit balance is too low" or "reached your
  specified API usage limits" gives `QuotaExceeded`.
- **litellm, `### Fixed` and `### Upgrade notes`:** a budget error and an
  upstream account-limit code give `QuotaExceeded`.
- **runtime-tokio:** a doc change only; release-plz writes its entry.

Each upgrade note tells the caller what to change: code that matched the
old variant for these errors (section 7) must now match `QuotaExceeded`.

## 7. Behavior change for callers

| Provider | Error | Before | After |
| --- | --- | --- | --- |
| OpenAI | `insufficient_quota` (HTTP and stream) | `RateLimited`, retried | `QuotaExceeded`, not retried |
| OpenAI | `billing_not_active` (HTTP 429) | `RateLimited`, retried | `QuotaExceeded`, not retried |
| OpenAI | `billing_hard_limit_reached` (HTTP 400) | `Other` | `QuotaExceeded` |
| OpenAI | HTTP 402 | `Other` | `QuotaExceeded` |
| Anthropic | 429 `billing_error` | `RateLimited`, retried | `QuotaExceeded`, not retried |
| Anthropic | 402 `billing_error` | `Other` | `QuotaExceeded` |
| Anthropic | in-stream `billing_error` | `Transport`, retried | `QuotaExceeded`, not retried |
| Anthropic | 400 credit balance too low | `Rejected` | `QuotaExceeded` |
| Anthropic | 400 API usage limits reached | `Rejected` | `QuotaExceeded` |
| LiteLLM | budget error | `Refused` (429) or `Other` (other 4xx) | `QuotaExceeded` |
| LiteLLM | upstream account-limit code | `RateLimited`, retried | `QuotaExceeded`, not retried |

## 8. Verification

- `cargo test --workspace --all-features`.
- The CI gates from CLAUDE.md: `fmt`, `clippy` with `-D warnings`, `doc`
  with `-D warnings`, doc coverage, markdownlint, `mdbook build docs/book`.
- `cargo build -p paigasus-helikon-providers-openai --lib`.
- Each new rule and each limit has a test that fails without it (mutation
  check).
- A real rate limit test stays green on every provider: no rule fires on
  status 429 alone.

## 9. Known limits

- **No live captures for OpenAI and Anthropic.** No account without credit
  is available. The OpenAI codes and the Anthropic `billing_error` type are
  stable identifiers. The two Anthropic phrase rules match message text and
  are not verified on the wire. LiteLLM is captured (section 6.5).
- **OpenAI through a LiteLLM `base_url`.** SMA-902 decision 2 stops the
  OpenAI crate from reading `provider_specific_fields`. An upstream quota
  error through a LiteLLM proxy, read by the OpenAI crate, stays
  `RateLimited` and is retried. Use the LiteLLM crate for a LiteLLM proxy.
- **A slow OpenAI quota body** (more than 2 s) is still retried as
  `RateLimited`. A stalled 429 adds up to 2 s per attempt (up to 6 s with
  the default 3 attempts). This is the cost of the stall guard.
- **The `QuotaExceeded` type does not cross the Temporal boundary.**

## 10. Left to the builder

- The exact chunked-read code.
- Test names and the split of tests into files.
- The exact CHANGELOG wording, within section 6.10.
- The Docker setup for the LiteLLM captures (follow the SMA-902 plan).

## 11. Review record

Builder check (Sonnet) and spec challenge (Opus). Folded in: no manual
bumps (pending release #462), LiteLLM `provider_specific_fields.code`
instead of a message match, a captured LiteLLM budget shape, Bedrock
`ServiceQuotaExceededException` dropped (time-based), a variant doc that
draws the line against `RateLimited`, OpenAI `billing_not_active` and
`billing_hard_limit_reached`, HTTP 402, the tolerant 429 read, a raw-socket
stall test, limit tests that fail without the limit, the DEBUG line, the
`clone_err` fix, kind-name tests, the missing test and doc sites, the
Anthropic 402 and usage-limit rows, Temporal documentation, end-to-end
"not retried" tests, and `### Upgrade notes`.
