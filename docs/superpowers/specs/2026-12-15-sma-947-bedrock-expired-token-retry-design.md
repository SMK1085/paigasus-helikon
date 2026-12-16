# SMA-947: a retryable error for an expired token from a refreshable credential source

## Intent

SMA-936 (PR #476, merged as `d67bf05c`) moved the Bedrock provider to
`BehaviorVersion::v2026_12_14`. With this version, the AWS SDK uses the
`StaticStabilityCache`. When a supported credential source has a temporary
outage, the cache continues to use the cached credentials, also after they
expire. Bedrock then rejects the request with `ExpiredToken` or
`ExpiredTokenException`.

The provider maps this error to `ModelError::Other`. `RetryingModel` does not
retry `Other`. Before SMA-936, the same outage made the refresh fail in the
client. The provider returned `ModelError::Transport`, and `RetryingModel`
retries `Transport`. Thus SMA-936 changed a retryable error into a
non-retryable error.

This change makes the error retryable again, but only when the SDK sent
credentials that were already expired because their source had a refresh
failure.

## Constraint

Expired static session keys give the same error code. Examples are
`AWS_ACCESS_KEY_ID` with `AWS_SESSION_TOKEN` in the environment, or keys that
code sets. A retry cannot help these keys. A blanket mapping to a retryable
error makes `RetryingModel` send each request again for keys that can never
become valid. With the defaults, that is 3 `RetryingModel` attempts, each with
3 SDK attempts: 9 requests in place of 3.

Thus the provider must know, at error time, why the credentials were expired.

## Facts from the published SDK source

All facts come from the locked crates: `aws-config` 1.15.0, `aws-runtime`
1.12.0, `aws-credential-types` 1.4.0, `aws-smithy-runtime` 1.17.1,
`aws-smithy-runtime-api` 1.23.0, `aws-sdk-bedrockruntime` 1.161.0. Paths are
relative to each crate's `src/`.

1. **Which credentials the cache sends after expiry.** Built-in providers put
   the `#[doc(hidden)]` `StaticStabilityEligible` marker on their `Credentials`:
   IMDS, the ECS/container endpoint, SSO, STS assume role, web identity,
   `aws login`, and the assume-role step of a profile role chain
   (`aws-config` `profile/credentials/exec.rs:80-86`). On a failed refresh, the
   `StaticStabilityCache` returns the cached identity only when it has this
   marker. It returns it also when it is expired (`aws-runtime`
   `static_stability.rs:300-325`). For an identity without the marker, it
   returns the identity only while it is still valid. Else it returns the
   error (`static_stability.rs:326-327`). An identity without an expiry gets
   the error (`static_stability.rs:306`).
2. **Consequence.** The `StaticStabilityCache` gives an identity whose expiry is
   already in the past only for an identity with the marker. This occurs after
   a failed refresh, during the backoff, and also on the first fetch when the
   source gives marked credentials that are already expired
   (`static_stability.rs:537-542`). The lazy cache (older behavior versions, or
   an explicit `IdentityCache::lazy()`) and `no_cache()` store and give what the
   provider returns, also an expired identity (`aws-smithy-runtime`
   `client/identity/cache/lazy.rs:460-498`). Thus "the cache gave an expired
   identity" alone is not exact. "The cache gave an expired identity **with the
   marker**" is exact. The marker is readable with the public
   `Identity::property::<StaticStabilityEligible>()`, but the marker type is
   `#[doc(hidden)]`.
3. **The backoff.** After a failed refresh of a marked identity, the cache waits
   60 to 90 seconds before it calls the source again
   (`static_stability.rs:52-55, 304-325`). During this backoff, it gives the
   old identity and does not call the source. The error can thus continue for
   up to about 90 seconds after the source is available again.
4. **Interceptors cannot see the identity.** The doc comment of
   `CredentialAuthFailureInterceptor` (`aws-runtime`
   `static_stability/invalidation.rs`) says that "the interceptor has no
   identity".
5. **The identity cache can see it.** The orchestrator calls
   `runtime_components.identity_cache().resolve_cached_identity(..)` on each
   attempt (`aws-smithy-runtime` `client/orchestrator/auth.rs:171-173`), and
   `invalidate(&identity, ..)` after a rejection (`client/orchestrator.rs:609-615`).
   `ResolveCachedIdentity` has four methods: `resolve_cached_identity`,
   `invalidate`, `validate_base_client_config` and `validate_final_config`
   (`aws-smithy-runtime-api` `client/identity.rs:60-100`). The last three have
   default implementations. `SharedIdentityCache` forwards only the first two
   (`identity.rs:112-131`). It forwards `validate_*` only through the sealed
   `ValidateConfig` trait (`client/runtime_components.rs:38-45`), which another
   crate cannot call. This is safe: `Client::from_conf` validates the client
   components, which hold the real cache (`aws-sdk-bedrockruntime`
   `client.rs:95-120`), and for the operation components the orchestrator
   calls only `validate_final_config` (`aws-smithy-runtime`
   `client/orchestrator.rs:268`).
6. **A per-operation identity cache.** `customize().config_override(..)` adds a
   `ConfigOverrideRuntimePlugin` (`aws-sdk-bedrockruntime`
   `operation/converse_stream.rs:95-104`). That plugin makes its own lazy cache
   only when the override has identity resolvers and no identity cache
   (`config.rs:1644-1655`). An override that sets only an identity cache uses
   that cache for the operation: `merge_from` uses `other.or(self)`
   (`aws-smithy-runtime-api` `client/runtime_components.rs:171-174`), and the
   orchestrator merges the operation components over the client components
   (`aws-smithy-runtime` `client/orchestrator.rs:240-248`).
   `client.config().identity_cache()` (`config.rs:101-102`) is the instance
   that the orchestrator uses for clients from the aws-config loader
   (`from_env`, `.sdk_config(..)`): the loader puts the cache on `SdkConfig`,
   and `From<&SdkConfig>` copies it (`config.rs:1722-1724`). For a client from
   `aws_sdk_bedrockruntime::Config::builder()` or from a hand-built
   `SdkConfig::builder()`, the getter gives `None`. Such a client has a private
   cache from `ServiceRuntimePlugin` (`config.rs:1570-1580`) that the provider
   cannot reach.
7. **The error comes at send time.** The 403 response with
   `ExpiredTokenException` arrives before the event stream starts. Thus
   `send_failure` / `map_sdk_http_error` sees it, and `map_stream_error` does
   not.
8. **The SDK retries first.** The Bedrock client registers
   `CredentialAuthFailureInterceptor` on `ConverseStream`
   (`operation/converse_stream.rs:305`). On `ExpiredToken*`, the cache marks the
   identity for refresh and the SDK retries, up to 3 attempts. The provider
   sees the error only after these attempts fail.
9. **The credential features do not identify role chains.** The providers also
   add `AwsCredentialFeature` values for the user-agent metrics. A profile role
   chain (`role_arn` with `source_profile` or `credential_source`) makes new
   `Credentials` with `sts::util::into_credentials`, which adds no feature
   (`aws-config` `sts/util.rs:17-39`). The profile provider then adds only
   `CredentialsProfile` (`profile/credentials.rs:203-208`). Static keys in a
   profile also give `CredentialsProfile`. A rule that reads only the features
   cannot tell these two cases apart.

## Approaches

### G. A per-send wrapper around the identity cache (recommended)

For each send, the provider wraps the client's identity cache in a small
wrapper. It passes the wrapper with
`fluent.customize().config_override(Config::builder().identity_cache(wrapper))`.
The wrapper sends every call to the client's cache, so the cache state stays
shared. When `resolve_cached_identity` returns an identity that has the
`StaticStabilityEligible` marker and whose expiry is before the current time of
the time source, the wrapper sets a flag that the send owns. When the send
fails with `ExpiredToken` or `ExpiredTokenException` and the flag is set, the
result is `ModelError::Transport`. Else the result stays `ModelError::Other`.

- For: the signal is exact (facts 1 and 2). It covers all marked sources,
  also profile role chains. It makes no extra network call. It needs no public
  API change.
- Against (1): it puts a wrapper between the orchestrator and the cache. If the
  wrapper does not pass on `invalidate`, the refresh after a rejection breaks
  without an error. The test `rejected_credentials_are_replaced_on_retry`
  guards this, because it runs through the wrapper path. A later SDK version
  can add a new trait method with a default implementation, and no test can
  see that (`invalidate` itself is new in `aws-smithy-runtime-api` 1.23.0).
  The plan adds a comment at the wrapper: check the trait at each minor bump of
  `aws-smithy-runtime-api`.
- Against (2): the marker type is `#[doc(hidden)]`. If AWS removes or renames
  it, the build fails. That is a loud failure, not a silent one.
  `aws-credential-types` becomes a normal dependency (open question 6).
- Against (3): a client whose `Config` has no identity cache (fact 6) does not
  get the fix. The result stays `Other`.
- Cost: one small object and one `Arc<AtomicBool>` for each send.

Without the marker check (variant G0), the flag is also set when the lazy cache
gives stale keys that a custom provider, `credential_process` or code
returned (fact 2). Those keys then give `Transport`, and `RetryingModel`
retries keys that cannot become valid. That breaks the constraint. Thus G0 is
rejected.

### A. A per-send interceptor reads the credential features

An interceptor reads `cfg.load::<AwsCredentialFeature>()` in
`modify_before_signing`, as the SDK's own user-agent interceptor does
(`aws-runtime` `user_agent/interceptor.rs:210`). A refreshable feature gives
`Transport`.

- Rejected. Fact 9: profile role chains give only `CredentialsProfile`, so they
  stay `Other`. Role chains are a common refreshable source (cross-account
  roles, EC2 or ECS with a role chain). The challenge found this gap.

### B. Ask the credentials provider again on `ExpiredToken`

On `ExpiredToken*`, the provider calls the client's credentials provider
without the cache. An error, or credentials with the marker, gives `Transport`.

- Against: an extra call to the source (STS, the ECS endpoint, SSO) on each
  such error, during an outage. The call can wait for the provider timeout. The
  SSO provider can write its token cache. It reads a `#[doc(hidden)]` type. It
  tests the provider of the client, not the identity of the failed request.

### C. A builder option

`BedrockModelBuilder::retry_expired_token(bool)`, default `false`.

- Against: a new public method. The default does not fix the regression from
  SMA-936. It can be an addition to G later, if a user needs an override.

### D. Map every `ExpiredToken*` to a retryable error

Rejected by the constraint.

### E. A new `ModelError` variant

It does not answer the question "why expired". It changes
`paigasus-helikon-core`, so every dependent crate gets a release. Rejected.

### F. `RateLimited { retry_after_ms: Some(60_000) }`

The error is not a rate limit. Logs and metrics would count it as throttling.
Rejected.

## Recommendation

Approach G, with the marker check. It is the only approach that detects
exactly the case that SMA-936 made worse, for every marked source, without an
extra network call and without a public API change. One group does not get the
fix: clients whose `Config` has no identity cache (fact 6). For them, and in
every case where the wrapper cannot be installed, the result is the current
behavior.

## Design (approach G)

1. **New module `credential_source.rs`** in
   `paigasus-helikon-providers-bedrock`, `pub(crate)` only.
   - `struct StaleIdentityProbe { inner: SharedIdentityCache, served_expired: Arc<AtomicBool> }`
     implements `ResolveCachedIdentity`.
   - `resolve_cached_identity` awaits the inner call. On `Ok(identity)`, it
     checks `identity.property::<StaticStabilityEligible>().is_some()`, reads
     `identity.expiration()` and reads the current time from
     `runtime_components.time_source()`. If the marker is present and the
     expiry is before that time, it sets the flag. It never changes the result
     and never panics. It uses an atomic value, not a `Mutex`. If there is no
     time source, it does not set the flag.
   - `invalidate` calls `inner.invalidate`. The `validate_*` methods keep the
     trait defaults, because `SharedIdentityCache` cannot forward them (fact 5
     gives the reason why this is safe). `inner` stays a `SharedIdentityCache`;
     a concrete cache type would break the shared state.
   - The flag is not reset between attempts: once the cache gave an expired
     identity for this send, the flag stays set. All attempts of one send use
     the same cache and the same source.
2. **`model.rs`.** The send closure makes a new probe for each send. This
   includes the second send of the forced-choice fallback. It reads the cache
   from `client.config().identity_cache()`. If that is `None`, it sends without
   the override, the flag stays unset, and a `tracing::debug!` records that the
   detection is not active.
3. **`error.rs`.** `send_failure` and `map_sdk_http_error` take the flag value.
   `classify` gets a new input `served_expired: bool` and a new arm:
   - `ExpiredToken` or `ExpiredTokenException` with `served_expired` →
     `ModelError::Transport(..)`. The text names the code and says that the SDK
     sent cached credentials after a failed refresh. The text contains no part
     of a key or token, and no SDK timing value.
   - `ExpiredToken*` without the flag → `Other`, as now.
   - The table in the `classify` doc comment gets the new rows.
   - `map_stream_error` passes `false`. Fact 7 gives the reason.
   - A `tracing::debug!` records the code and the flag value, with no secrets.
4. **Dependencies.**
   - `aws-credential-types` moves from a dev-dependency to a normal dependency,
     for the marker type. The workspace pin sets
     `features = ["hardcoded-credentials"]` (root `Cargo.toml:190`). As a normal
     dependency, that feature reaches every downstream user. No code uses
     `from_keys`, so the plan removes the feature from the pin, or keeps it in
     the dev-dependency only.
   - Raise the workspace pin `aws-smithy-runtime-api` from `1.21.0` to `1.23.0`
     (root `Cargo.toml:193`), because the wrapper overrides `invalidate`, which
     exists only from 1.23.0. `Cargo.lock` does not change, because
     `aws-sdk-bedrockruntime` 1.161.0 already needs 1.23.0.
   - New dev-dependencies for the tests: `aws-smithy-async` with `test-util`
     (`ManualTimeSource`), and the `test-util` feature on the
     `aws-smithy-runtime-api` dev-dependency (`RuntimeComponentsBuilder::for_tests()`).
     Both are already in `Cargo.lock`. The plan must confirm that the lock does
     not change.
5. **Docs.** Change these places:
   - `crates/paigasus-helikon-providers-bedrock/README.md` line 284, the bullet
     "During an outage of the credential source".
   - The `from_env` rustdoc in `builder.rs` (section "BehaviorVersion",
     about lines 524-536).
   - The Bedrock section of `docs/book/src/concepts/model-providers.md`, if it
     has the same consequence text. Else add one sentence to its error-mapping
     text.
   - The new text says: when the SDK sends refreshable credentials that are
     already expired (after a failed refresh, or because the source gave
     expired credentials), Bedrock's `ExpiredToken*` gives `Transport`, and
     `RetryingModel` retries it. Static keys without an expiry still give
     `Other`. A client from `aws_sdk_bedrockruntime::Config::builder()` or a
     hand-built `SdkConfig` without an identity cache does not get this
     detection, and the error stays `Other`. The default `RetryPolicy` waits at most about 1.5 seconds in
     total. The cache does not call the source again for 60 to 90 seconds. A
     user who wants to bridge such an outage needs a `RetryPolicy` with a
     longer wait. The docs give an example and say that the policy also
     applies to throttling and 5xx errors.
6. **CHANGELOG.** Add a "Fixed" entry and an "Upgrade notes" entry to the
   `[Unreleased]` section of the Bedrock `CHANGELOG.md`, as SMA-940 and SMA-915
   did. The upgrade note says that this error changes from `Other` to
   `Transport`, and that `RetryingModel` now sends more requests in this case.

### Why `Transport` and not `Unavailable`

`Transport` is what this outage gave before SMA-936. It also carries a text.
`Unavailable` has no text. Neither doc fits exactly: the `Transport` doc says
"DNS, TLS, socket reset", and the display text is "transport error: …". This
choice is open question 2.

## The trade-off with the default retry policy

The result does not return exactly to the pre-SMA-936 state:

- Before SMA-936, the lazy cache had no backoff after a failed load
  (`aws-smithy-runtime` `client/identity/cache/lazy.rs:444-504`). Each
  `RetryingModel` retry called the source again and sent no Bedrock request.
  The default policy could bridge a short outage.
- Now the cache waits 60 to 90 seconds before it calls the source again. The
  default policy waits at most about 1.5 seconds in total. Thus, with the
  defaults, each `RetryingModel` retry fails again with `ExpiredToken*`. That
  is up to 9 Bedrock 403 responses for each call, in place of 3.
- These extra requests occur only during a real outage of a marked source,
  not for static keys. Bedrock does not bill tokens for a 403 response.
- A user with a longer policy gets the benefit: the retry succeeds after the
  source recovers and the backoff ends.

This is open question 4.

## Limits

- **Older behavior versions and an explicit lazy cache.** The lazy cache can
  give an expired identity (fact 2). If the identity has the marker, the flag
  is set and the result is `Transport`. A marked source can refresh, so a
  retry can help. Stale keys without the marker stay `Other`.
- **A client without an identity cache in its `Config`** (fact 6) does not get
  the fix. The result stays `Other`. A test pins this.
- **Reused credentials.** A `Credentials` value from a marked provider that
  code later gives again through a static provider keeps the marker, because
  `Clone` copies the properties. If it is expired, the result is `Transport`.
  This is a rare misuse. The docs do not mention it; the spec records it.
- **An expired SSO session.** The SSO provider returns `SourceExpired`
  (`aws-config` `sso/credentials.rs:298, 321`). When the cached credentials have
  expired, the cache returns that error and does not send the old ones
  (`static_stability.rs:288-301`). The request fails before it is sent, with
  the existing `Transport`. This change does not affect it.
- **A rejection before the local expiry.** Causes are clock skew or a revoked
  token. `expire_if_rejected` changes only the cache fields, not the identity
  (`static_stability.rs:507-509`), and during the backoff the cache gives the
  same identity (`static_stability.rs:593-595`). Thus `identity.expiration()`
  stays in the future, the flag is not set, and the result stays `Other` for
  the whole backoff, as now.
- **IMDS.** IMDS gave `Other` before and after SMA-936. It now gives
  `Transport` during an outage, as the ticket expects.

## Out of scope

- **Identity errors that a retry cannot help.** A denied assume role or an
  expired SSO session fails at identity resolution. The SDK gives
  `DispatchFailure`, the provider gives `Transport`, and `RetryingModel`
  retries it. This is older behavior and not part of SMA-936. A follow-up
  issue can examine it (open question 5).
- **`Rejected` for expired static keys.** `ModelError::Rejected { status: 403, .. }`
  is the documented non-retryable 4xx variant. A change from `Other` to
  `Rejected` for static keys is a separate change of the public error result.
  This spec keeps `Other`.

## Overlap with SMA-940

SMA-940 (PR #479) merged to `main` as `bcd3298f` before this branch started. It
changed `map_stream_error` and the module docs of `error.rs`. This change
starts from that result. It changes `classify`, `map_sdk_http_error`,
`send_failure` and `model.rs`, and only passes a constant in
`map_stream_error`. There is no open conflict.

## Tests

- **Unit, `credential_source.rs`.** With a stub inner cache (wrapped in a
  `SharedIdentityCache`), a `ManualTimeSource` and
  `RuntimeComponentsBuilder::for_tests()`:
  - A marked identity with an expiry in the past sets the flag.
  - An unmarked identity with an expiry in the past does not set it.
  - A marked identity with an expiry in the future, and a marked identity
    without an expiry, do not set it.
  - An error from the inner cache does not set it, and the wrapper returns the
    same error.
  - `invalidate` reaches the inner cache.
- **Unit, `error.rs`.** `classify` with both codes and both flag values. Only
  the code with the flag gives `Transport`. The `Transport` text contains the
  code.
- **Offline, `credential_refresh.rs`.** `RejectFirst` cannot produce the outage
  case, because it answers 200 only after the 403 responses. Add a connector
  whose answer the test can switch, and a helper that keeps one model for
  several invokes. The test provider uses the `#[doc(hidden)]`
  `StaticStabilityEligible` and `Credentials::set_property`; only tests use
  them in this way.
  - **The outage case, without a clock.** A provider gives marked credentials
    whose expiry is already in the past on its first call, and an error on each
    later call. The cache stores and gives them on the first fetch
    (`static_stability.rs:537-542`). Attempt 2 takes the failed-refresh path,
    attempt 3 the backoff path. Bedrock answers 403 `ExpiredTokenException`.
    Assert: the result is `[Err(ModelError::Transport(_))]`; 3 Bedrock requests
    with the same access key ID; exactly one failed source call; the text
    contains the code and does not contain the access key ID. This pins the
    trade-off section.
  - **The outage case, with a clock.** With `ManualTimeSource`: the first
    invoke loads valid marked keys and gets 200. The clock moves past the
    expiry. The provider then fails, and Bedrock answers 403. The result is
    `Transport`.
  - **Static keys.** The existing `FixedKey` test (no expiry) stays `Other`.
  - **Expired keys without the marker.** The cache returns an error before the
    send, so the result is the existing `Transport` from the dispatch failure,
    and no Bedrock request is sent. The test pins this.
  - **Lazy cache with unmarked stale keys.** A client from an `SdkConfig` with
    `IdentityCache::lazy()` and a provider that returns expired keys without
    the marker. Bedrock answers 403. The result stays `Other`.
  - **A client without an identity cache.** A client from
    `aws_sdk_bedrockruntime::Config::builder()` with marked expired keys and a
    403 answer. The result stays `Other`.
  - **The refresh still works through the wrapper.**
    `rejected_credentials_are_replaced_on_retry` runs through the normal send
    path, so it covers `invalidate` through the wrapper. Its assertion of a
    second access key stays.
  - **The cache stays shared.** Two invokes through the wrapper path, with a
    counting provider and a 200 response. The provider is called once.
  - **The fallback.** Two sends in one invoke (the forced-choice fallback).
    Only the second send gets an expired marked identity. The result of the
    second send is `Transport`. This shows that the second send has its own
    probe and that the flag of the first send does not leak.
  - **Mutation checks.** (a) Without the `config_override` call, the outage
    tests must fail. (b) With an `invalidate` that does nothing, the refresh
    test must fail. (c) Without the marker check, the lazy-cache test must
    fail. Record the results in the PR body.
- **All gates** from `CLAUDE.md`. Live tests cannot produce this case with
  static credentials. The PR body must say this.

## Public API and release

No public item changes. `aws-credential-types` becomes a normal dependency,
but no public signature uses its types. The PR title uses `fix(providers)`.
release-plz makes a patch bump of the Bedrock crate and the facade. No version
changes by hand. No breaking cascade.

## Acceptance criteria

- `ExpiredTokenException` after the cache sent an expired identity with the
  marker gives `ModelError::Transport`.
- `ExpiredTokenException` in every other case gives `ModelError::Other`, as
  before.
- The refresh after a rejection still works, and the cache stays shared.
- No new public item. `Cargo.lock` does not change.
- `hardcoded-credentials` does not reach downstream users.
- The README, the `from_env` rustdoc and the book describe the new mapping and
  the trade-off with the default retry policy.
- The `CHANGELOG.md` has a "Fixed" entry and an "Upgrade notes" entry.
- Both mutation checks fail as expected, and the PR body records them.

## Decisions (Sven, Gate 1, 2026-12-15)

Sven approved this spec with these answers:

1. **Approach.** G only. No builder option (C).
2. **Error variant.** `Transport`, the result before SMA-936.
3. **IMDS.** The change for IMDS is acceptable.
4. **Default retry.** Accept the extra futile requests in this ticket. Document
   a longer retry policy for Bedrock. SMA-948 reviews the default policy.
5. **Follow-up.** SMA-949 covers identity errors that a retry cannot help but
   that give `Transport`.
6. **The marker check.** Use the marker. `aws-credential-types` becomes a
   normal dependency.
7. **`Config::builder()` clients.** Document the limit, and show how to set
   `.identity_cache(..)` to get the fix.
