# SMA-955: the stale identity flag describes the last identity of a send

## Intent

SMA-947 maps `ExpiredToken` and `ExpiredTokenException` to
`ModelError::Transport` when the SDK sent refreshable credentials that were
already expired. `StaleIdentityProbe` sets the flag `served_expired` for this.
The flag stays set for the whole send, also when a later SDK attempt uses a
different identity.

Thus a send can first use a stale refreshable key, and then a static key. If
Bedrock rejects the static key as expired, the result is `Transport`.
`RetryingModel` then retries an error that a retry cannot fix. The correct
result is `Other`.

## Facts

The versions are those in `Cargo.lock`: `aws-runtime` 1.12.0,
`aws-smithy-runtime` 1.17.2.

1. The SDK resolves the identity one time for each attempt (`try_attempt` calls
   `resolve_identity`, which returns after the first call of
   `resolve_cached_identity`). The attempts of one send are sequential. Each
   send has its own probe. Thus the last identity that the probe gave is the
   identity of the last request.
2. The error of a send is the error of its last attempt.
3. After `ExpiredToken*`, the SDK calls `invalidate`, and the next attempt asks
   the credential source again. A custom provider can change its source here.
4. The default `StaticStabilityCache` refuses a new identity whose expiry is in
   the past. It accepts an unmarked identity without an expiry. Static session
   keys usually have no expiry field. Thus the fault can occur with the default
   cache.
5. `LazyCache` also accepts an unmarked identity whose expiry is in the past.
6. When the probe or the inner cache returns an error, the SDK sends no request.
   The result is a `DispatchFailure`, and its mapping does not read the flag.

Fact 4 and fact 5 come from the source code. The failing tests must confirm them
before the fix.

SMA-947 kept the flag set because "all attempts of one send use the same cache
and the same source". The source can change, so that reason is not correct.

## Goals

- The flag tells whether the last identity that the probe gave to the SDK was
  marked `StaticStabilityEligible` and expired.
- The other results of SMA-947 and SMA-948 stay the same.

## Non-goals

- No change to the public API, to `classify`, or to `RejectedCredentials`.
- No change for a client without an identity cache.

## Approaches

- **A. Write the flag at each successful resolve (selected).** The probe stores
  `true` or `false` for each identity that it gives to the SDK. Fact 1 makes
  this the identity of the failed request. The change is one store.
- **B. Clear the flag only for an identity without the marker.** This also
  passes the acceptance criteria. But a stale key and then a new, valid
  refreshable key that Bedrock rejects gives `Transport`. The same new key gives
  `Other` when a send starts with it. The result would depend on an earlier
  attempt.
- **C. Set the flag in `invalidate`.** The SDK gives `invalidate` the exact
  rejected identity. But only newer behavior versions register the interceptor
  that causes this call. A caller can supply an older client, which then loses
  the SMA-947 detection.

## Design

In `credential_source.rs`, `resolve_cached_identity` does this for `Ok(identity)`:

1. If the identity is marked and expired, and it is the recorded rejected
   credential, return `RejectedCredentialsError`. This is as now. The flag does
   not change.
2. Else store in the flag whether the identity is marked and expired.

An error from the inner cache does not change the flag (fact 6).

Update the module doc, the doc of `served_expired()`, and the doc comment of
`send_converse_stream` if its text becomes incorrect.

### Behavior change outside the issue

The sequence "stale refreshable key, then new valid refreshable key, and Bedrock
rejects both as expired" changes from `Transport` to `Other`. This agrees with a
send that starts with the new key. The test `the_fallback_send_has_its_own_flag`
already pins that result for a separate send.

## Tests

Unit tests in `credential_source.rs`:

- Replace `the_flag_stays_set`. After a marked expired identity, each of these
  clears the flag: unmarked and expired, unmarked without an expiry, marked and
  valid.
- An unmarked identity and then a marked expired identity sets the flag.
- An inner error after a marked expired identity does not change the flag.

Offline tests in `credential_refresh.rs`. In each, Bedrock rejects all requests:

- Default cache: a marked expired key, then an unmarked key without an expiry.
  The result is `Other` with `ExpiredTokenException`. The first request has the
  marked key, and all later requests have the unmarked key.
- Lazy cache: a marked expired key, then an unmarked expired key. The result is
  the same. This is the acceptance criterion of the issue.

Both offline tests must fail before the fix. All present tests other than
`the_flag_stays_set` stay unchanged and pass.

## Documentation

The README and the mdBook say that static keys give `Other`. The fix makes this
true for this case too, so they need no change. The crate gets a patch release
from the `fix` commit.
