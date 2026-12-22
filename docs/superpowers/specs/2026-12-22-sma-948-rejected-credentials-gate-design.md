# SMA-948: do not send an expired AWS credential that Bedrock already rejected

## Intent

During an outage of the AWS credential source, the SDK identity cache keeps the
expired credentials and asks the source again only after 60 to 90 seconds. The
default `RetryPolicy` waits at most about 1.5 seconds in total. Since SMA-947,
the resulting error is `ModelError::Transport`, and `RetryingModel` retries it.
One call can thus send up to 9 Bedrock requests with the same rejected
credentials (3 `RetryingModel` attempts times 3 SDK attempts).

SMA-948 asks for a default policy, or a documented Bedrock policy, that does
not send requests that cannot succeed.

## Goals

- After Bedrock rejects an expired cached credential, the model handle does not
  send that credential again.
- This is true for each `RetryPolicy` and also without `RetryingModel`.
- A handle recovers without help when the cache gets new credentials.
- The documented longer policy bridges an outage that ends within about 75
  seconds after the call starts.

The first request is not useless in advance, because AWS can accept an expired
credential during an outage (fact 6). Only a rejection shows that a repeat
cannot succeed. Thus one request for each handle, and one for each parallel
call, agree with the ticket.

## Non-goals

- The default `RetryPolicy` does not bridge the outage. It fails in about 1.5
  seconds, as now.
- No change to `paigasus-helikon-core`, to `paigasus-helikon-runtime-tokio`, or
  to a public API.
- No change for static keys, for unmarked credentials, or for a client without
  an identity cache in its config.
- No change when Bedrock rejects credentials that are not yet expired by the
  local clock. That gives `Other`, which `RetryingModel` does not retry.

## Approaches

- **A. Do not send a rejected credential again (selected by Sven,
  2026-12-22).** The Bedrock provider remembers the rejected expired credential
  and fails before the send. It works for each policy and changes one crate.
  It does not bridge the outage.
- **B. A per-error backoff.** A new signal in `ModelError` and a longer wait in
  `RetryPolicy`. The default policy could bridge the outage, but a call can
  wait 90 seconds or more. It needs a release of `core` and its dependents.
- **C. A longer default backoff.** It slows the failure of every provider for
  each 503 and each network error. To bridge the outage it needs waits above 90
  seconds.
- **D. Documentation only.** Up to 9 useless requests remain.

## Facts from the SDK source

Versions: `aws-runtime` 1.12.0, `aws-smithy-runtime` 1.17.1,
`aws-smithy-runtime-api` 1.23.0. These facts come from reading the source. The
tests below must confirm them.

1. When a response has `ExpiredToken` or `ExpiredTokenException`, the
   orchestrator calls `identity_cache().invalidate(&identity, ..)` in the same
   attempt, with the identity that signed the request
   (`client/orchestrator.rs:605-615`). This occurs before the next attempt.
2. Each attempt resolves the identity first (`client/orchestrator.rs:502`). An
   error there stops the attempt before the send, with `OrchestratorError::other`.
3. The SDK does not retry that error. `TransientErrorClassifier` acts only on
   response, timeout and connector errors, and there is no HTTP response or
   error code for the other classifiers.
4. The error reaches the provider as `SdkError::DispatchFailure`
   (`client/orchestrator.rs:205-209` and `convert_dispatch_error`, lines
   261-275, in `aws-smithy-runtime-api`). Before each retry, `rewind` clears the
   earlier response (`client/interceptors/context.rs:380-387`), so the result is
   not a `ResponseError`. The source chain holds the original error.
5. During the backoff, `StaticStabilityCache` returns the old identity and does
   not call the source (`static_stability.rs`, `classify`). When the backoff
   ends, the next resolve calls the source. After a rejection, the cache treats
   a refresh that returns the same access key ID as a failed refresh, also when
   the expiry is new (`static_stability.rs:546-554`). For this cache, "new
   credentials" thus means a new access key ID.
6. An expired credential is not always useless. AWS services can accept it
   during an outage. This is the purpose of static stability. Thus the first
   send must stay, and only a rejection can stop later sends.

## Design

All changes are in `crates/paigasus-helikon-providers-bedrock`.

### 1. The record of the rejected credential

`credential_source.rs` gets a `pub(crate)` type `RejectedCredentials`. It holds
at most one entry: the access key ID and the expiry of the last rejected
credential. It is behind a `std::sync::Mutex`, which is never held across an
`.await`. A poisoned lock does not panic; the code uses the inner value.

- One entry is sufficient, because one client cache serves one credential at a
  time for a handle.
- The key is the pair (access key ID, expiry). The expiry part has an effect only
  with a lazy cache or `no_cache()`, which can give the same key with a new
  expiry. The default cache does not give such a credential after a rejection
  (fact 5).
- The entry holds no secret key and no session token. The `Debug` output does
  not show the access key ID.

`BedrockModel` gets a third field, `Arc<RejectedCredentials>`. Clones of the
handle share it, as they share `ForcedChoicePolicy`. Two handles that share one
client have separate records. Each handle then sends one request.

### 2. The probe

`StaleIdentityProbe::new` takes the shared record as a second argument. The probe
stays one object for each send.

- `invalidate`: if the rejected identity is marked `StaticStabilityEligible`, is
  expired by the time source, and holds `Credentials`, the probe writes the
  entry. It then always calls the inner `invalidate`, as now. When the entry is
  new, the probe logs one `tracing::warn!` with the target
  `paigasus::bedrock::credentials`. The text says that Bedrock rejected the
  expired cached credentials, and that the handle does not send them again. It
  contains no key.
- `resolve_cached_identity`: it calls the inner cache first, always. Thus the
  cache can ask the source when its backoff has ended. If the result is a
  marked, expired identity that equals the entry, the probe returns the error
  `RejectedCredentialsError` and not the identity. In all other cases the
  result does not change.
- The `served_expired` flag keeps its meaning. It is set only when the probe
  gives an expired marked identity to the SDK.
- The check for "marked and expired" is one shared function for the flag, the
  record and the refusal. It uses `expiry <= now`, as the SDK does. The current
  probe uses `<`.
- The entry has no timer and no reset. A new credential does not match it. See
  "Decision: no timer".

### 3. The error

`RejectedCredentialsError` is a `pub(crate)` unit error type. In `error.rs`,
`map_sdk_http_error` looks for it in a `DispatchFailure`. It starts from
`as_connector_error()` and walks the sources, because the function has no
`E: Error` bound.
If it is there, the result is `ModelError::Transport` with this text:

> bedrock: the request was not sent. Bedrock already rejected the cached
> credentials as expired, and the credential cache has no new ones yet

If it is not there, the mapping does not change. The
current text for a served expired credential also stays. It is the final error
when the SDK makes no retry: an older behavior version, `max_attempts(1)`, or no
retry quota. A `tracing::debug!` with the
target `paigasus::bedrock::credentials` records that the request was not sent. It
contains no key.

The error stays `Transport` so that a longer policy can bridge the outage. A
retry is now cheap, because it calls only the local cache until the backoff ends.

### 4. Result

The table is for one sequential caller with behavior version `v2026_12_14`.

| Case during the outage | Before | After |
|---|---|---|
| First call, no `RetryingModel` | 3 requests | 1 |
| First call, default policy | up to 9 | 1 |
| Later calls on the same handle | up to 9 each | 0 |
| First call with a forced tool choice that Bedrock rejects first | up to 10 | up to 2 |

## Decision: no timer

Sven selected option 1 at Gate 1 (2026-12-22).

If Bedrock rejects an expired credential and would accept the same one later in
the outage, the handle does not find out. It recovers when the cache gets a new
credential.

- **Option 1 (selected): no timer.** The rule is simple. The SDK also
  treats a rejected credential as invalid until the key changes.
- **Option 2 (rejected): a timer.** The handle sends the credential again, one time, for
  example every 5 minutes. This covers the case, but sends about one request
  for each interval that will almost always fail.

## Limits

- **Scope of the record.** The record belongs to a handle and its clones. An
  application that builds a `BedrockModel` for each call gets one request for
  each call. The docs tell users to reuse the handle.
- **Parallel calls.** Calls that resolve the credential before the first
  rejection arrives each send one request.
- **One attempt less.** The SDK stops after the refusal and does not make its
  third attempt. Usually, that attempt would get the same credential. But the
  cache backoff starts at the last failed refresh, not at the rejection. Thus
  the backoff can end between SDK attempts 2 and 3. In that case, the call fails
  where it succeeded before. The next call or the next `RetryingModel` attempt
  recovers. The same applies to a lazy cache or `no_cache()` with a marked
  source, because it asks the source at each attempt.
- **Lazy cache.** With a marked source, a lazy cache asks the source at each
  resolve of an expired credential. The refusal then occurs only if the source
  gives the same expired credential again.
- **Late rejection.** A parallel call can get a late rejection of an older
  credential. It can replace the entry of a newer one. The cost is one more
  request with the newer credential.

## Tests

Unit tests in `credential_source.rs`. They need a new helper for an identity that
holds `Credentials`, because the present helper stores a `String`:

- A rejected, marked, expired credential is refused at the next resolve, and the
  inner cache is still called.
- An unmarked credential, and a marked credential that is not expired, are not
  recorded.
- The same access key with a new expiry is permitted. A different key is
  permitted.
- An identity that does not hold `Credentials` is not recorded.
- `invalidate` still reaches the inner cache.
- The `Debug` output of the record does not contain the access key ID.

Offline tests in `credential_refresh.rs`, through the real SDK stack:

- Change the existing outage tests to the new counts:
  `outage_with_marked_expired_credentials_gives_transport` (3 to 1),
  `outage_after_the_clock_passes_the_expiry_gives_transport` (4 to 2) and
  `the_fallback_send_is_probed` (4 to 2). The first test also asserts the text
  `ExpiredTokenException`. Change that to the new text.
- A second call on the same handle, and a call on a clone, send no request and
  give `Transport`.
- With `RetryingModel` and the default attempts, one call sends 1 request.
- Recovery: the source script is stale, outage, new. After the clock moves by
  more than 90 seconds, the next call sends one request. The exact list of sent
  keys is `[STALE, NEW]`.
- Bridge: `RetryingModel` with the documented policy and the same script. One
  call gives the exact list `[STALE, NEW]`. The test uses
  `#[tokio::test(start_paused = true)]` and a small `TimeSource` that follows the
  tokio clock. The `tokio` dev-dependency needs the feature `test-util`.
- Same key: the source returns the rejected key with a future expiry. The call
  through the default cache sends 1 request and gives the refusal.
- Lazy cache with a marked source that repeats the same expired credential: 1
  request, then the refusal.
- SDK retries off: the first call gives the current text and 1 request. The
  second call gives the refusal and no request.
- `the_same_rejected_key_stops_after_three_requests`,
  `rejected_credentials_are_replaced_on_retry`,
  `a_client_without_an_identity_cache_stays_other` and
  `the_fallback_send_has_its_own_flag` stay unchanged and pass.

Unit test in `error.rs`: the refusal in a `DispatchFailure` gives the new text,
and another `DispatchFailure` keeps the current text.

Mutation checks. Each mutation must make at least one test fail:

- Refuse before the call to the inner cache.
- Remove the marker check from the record.
- Give each clone its own record.

## Documentation

- `crates/paigasus-helikon-providers-bedrock/README.md` and
  `docs/book/src/concepts/model-providers.md`: replace the request counts with
  the new behavior. Add the parallel-call limit and the advice to reuse the
  handle or its clones. Add `.jitter(false)` to the
  policy example, and state the waits of 5, 10, 20, 40 and 60 seconds, 135
  seconds in total. Say that this bridges an outage that ends within
  about 75 seconds after the call starts, not one of 135 seconds. Say that jitter
  can make the wait too short, and that without jitter parallel callers also
  retry at the same time after throttling.
- The `from_env` rustdoc in `builder.rs`: add one sentence about the refusal.
- `CHANGELOG.md` of the Bedrock crate: a "Fixed" entry and an
  "Upgrade notes" entry under `[Unreleased]`. The notes give the new error text
  and the new request counts.
- No other README changes. The public API, the features and the crate roster do
  not change.

## Release

The commit type is `fix(providers)`. No manual version bump is necessary.
