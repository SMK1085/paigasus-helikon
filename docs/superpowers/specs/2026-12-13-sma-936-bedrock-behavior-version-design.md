# SMA-936: move the Bedrock pin to `BehaviorVersion::v2026_12_14`

## Intent

`paigasus-helikon-providers-bedrock` pins an AWS SDK behavior version. The pin
makes sure that a dependency update cannot change the SDK behavior without a
decision. `v2026_11_17` is deprecated since `aws-smithy-runtime-api` 1.23.0.
SMA-935 allowed the deprecation for a time. This change makes the move.

## Precondition: a published AWS SDK release contains smithy-rs PR 5127

**Do not implement this change before the precondition is true.** Sven decided
this on 2026-12-13.

The ticket says that `aws-config` 1.14.0 has the new identity cache. The source
of the published crates shows that this is not correct:

- `aws-smithy-runtime-api` 1.23.0 defines `v2026_12_14`. No published crate that
  this workspace locks compares against it.
- `aws-config` 1.14.0 (`src/lib.rs:1059-1069`) builds `IdentityCache::lazy()` for
  each version from `v2024_03_28`.
- `aws-smithy-runtime` 1.17.1 (`src/client/defaults.rs:479`) also builds the lazy
  cache and does not read the behavior version.
- The new cache is in smithy-rs PR 5127, merged on 2026-12-11. The newest
  published versions on 2026-12-13 are `aws-config` 1.14.0 (2026-12-08),
  `aws-runtime` 1.11.0 and `aws-sdk-bedrockruntime` 1.160.0 (2026-12-09).
- On smithy-rs `main`, `aws-config` is 1.15.0 and `aws-runtime` is 1.12.0.

A move with 1.14.0 changes nothing now. A later `cargo update` then starts the
new cache. The pin exists to prevent that.

A trial of the new test on 2026-12-13 confirms this. With the published crates,
the SDK sends one request and does not retry, with `v2026_11_17` and also with
`v2026_12_14`.

### Start conditions

Read the **published** crates. Start the implementation only if all of these are
true:

1. The `aws-config` loader uses `StaticStabilityCache` for `v2026_12_14`. The
   expected version is 1.15.0.
2. A published `aws-sdk-bedrockruntime` has `CredentialAuthFailureInterceptor` on
   `ConverseStream`, and the default `StaticStabilityCache` for `v2026_12_14`.
3. In the same version, the `ConverseStream` retry classifier has the
   `ExpiredToken` codes for `v2026_12_14` and later.
4. `v2026_12_14` exists and is not deprecated.
5. The new crates declare a `rust-version` of 1.94.x or lower.

If only some crates are published, wait. If the name or the deprecation is
different, or the MSRV is higher, correct this document and ask Sven.

**Trigger.** Nothing starts this work automatically. Check crates.io again from
2026-12-14. The Dependabot group `rust-minor-patch` runs each Monday at 06:00 UTC
and can also propose the new version. Such a PR can merge alone: with the old
pin, the cache, the IMDS protection and the retry rules stay as they are.

## What changes for users

This text comes from the source and changelog of PR 5127.

"Supported providers" are IMDS, the ECS/container endpoint, SSO, web identity,
assume role and `aws login`. Environment variables, static keys,
`credential_process` and custom providers are not supported providers.
`aws login` needs the `credentials-login` feature of `aws-config`. This
workspace does not enable it, so the public docs do not name `aws login`.

| Topic | `v2026_11_17` (lazy cache) | `v2026_12_14` (static stability cache) |
|---|---|---|
| Temporary refresh failure, supported providers | The request fails in the client. IMDS is an exception: it has its own protection. | The SDK continues to use the cached credentials, also after they expire. It logs a warning. The next refresh occurs after 60 to 600 seconds, or after 60 to 90 seconds if the credentials are expired. |
| Permanent refresh failure, for example a denied assume role | The request fails. The refresh starts about 10 seconds before expiry. | The request fails at once, also when the cached credentials are still valid. The refresh starts up to 60 minutes before expiry, so this failure can come earlier. The SDK keeps the error for 1 to 5 seconds. |
| SSO session is expired | The request fails when the credentials expire. | The SDK uses the cached credentials until they expire. Then the request fails. |
| Bedrock returns `ExpiredToken` or `ExpiredTokenException` | No SDK retry. The cache keeps the rejected credentials. | The cache marks the credentials for refresh and the SDK retries. The retry has new credentials only if the source gives new ones and no refresh backoff is active. |
| Refresh window, supported providers | About 10 seconds before expiry | 5, 15 or 60 minutes before expiry. The window depends on the credential lifetime. |
| Other providers, with an expiry | Refresh about 10 seconds before expiry | The same. The cache does not use expired credentials. |
| Credentials without an expiry | Refresh after 15 minutes | The same. A failed refresh returns the error. |
| Cache scope | One cache for each `SdkConfig` from the loader | The same. Models built from one such `SdkConfig` share the cache. Each `from_env` call makes a new one. |

Three consequences need a place in the docs:

- **During an outage, a retryable error can become a non-retryable error.**
  Before, the client failed before the send. The provider returned
  `ModelError::Transport`, and `RetryingModel` retries that. Now the request can
  reach Bedrock with expired credentials. Bedrock rejects it, and the provider
  returns `ModelError::Other`. `RetryingModel` does not retry `Other`. Because of
  the refresh backoff, this can continue for up to about 90 seconds after the
  source is available again. This does not apply to IMDS: the old IMDS
  protection already sent expired credentials.
- **Expired static session tokens cause more requests.** The source gives the
  same keys again, so the SDK sends the rejected request up to 3 times (the
  default number of attempts).
- **An explicit identity cache removes the IMDS protection.** This applies only
  to a user who builds an `SdkConfig` with `v2026_12_14` and also sets
  `IdentityCache::lazy()` or `no_cache()`.

`from_env` and `from_env_with_region` change for all users. A user who passes
`.sdk_config(..)` or `.client(..)` keeps the behavior version of that object.
`BehaviorVersion::latest()` is `v2026_12_14`, so a user of `latest()` also gets
the new cache.

## Approaches

1. **Wait for `aws-config` 1.15.0, then move (selected by Sven).** The pin and
   the new cache arrive together. The live tests run with the new cache. The
   cost is a wait with no known end date, and `#[allow(deprecated)]` stays until
   then.
2. **Move now with a 1.14.0 minimum, as the ticket says.** The change is ready
   at once, but a later update starts the new cache without a decision.
3. **Move now and set `IdentityCache::lazy()` in `from_env`.** This keeps the
   current cache. It also removes the IMDS protection after 1.15.0, and it needs
   a second change later.

## Design

1. **Minimum versions** in the root `Cargo.toml`:
   - `aws-config` = the first version that meets start condition 1 (expected:
     1.15.0). The ticket says 1.14.0; the precondition gives the
     reason for the difference.
   - `aws-sdk-bedrockruntime` = the first version that meets start conditions 2
     and 3. An older version does not refresh rejected credentials.
   - Update `Cargo.lock` only for these crates and the crates that they need.
2. **The pin.** `pinned_behavior_version()` in `builder.rs` returns
   `v2026_12_14()`. Remove `#[allow(deprecated)]` there. Correct its doc comment.
3. **The conformance crate.** Use `v2026_12_14()` in
   `tests/provider-stream-conformance/src/eventstream.rs` and
   `tests/provider-stream-conformance/tests/conformance.rs`. Remove the two
   `#[allow(deprecated)]` attributes and their comments.
4. **Docs.** Change the version in the Bedrock `README.md`, the `builder.rs` doc
   comments and `docs/book/src/concepts/model-providers.md`. In the credentials
   section of the README and of the book page, add a short text about the new
   refresh behavior and the three consequences. Link to
   <https://docs.aws.amazon.com/sdkref/latest/guide/feature-credential-refresh.html>.
   Before the merge, open this page in a browser and compare it with the table.
   A fetch on 2026-12-13 returned HTTP 200 but only the page title.
5. **One regression test.** See the next section.

The public API does not change. The PR title uses `fix(providers)`, as SMA-817
did. No crate version changes by hand; release-plz makes the bump. Add an
"Upgrade notes" text for the Bedrock crate to the release PR, as earlier releases
did.

## Tests

- **New offline test: rejected credentials are replaced.** It is a unit test in
  the Bedrock crate, because it must call `pinned_behavior_version()`.
  - Use the `aws_config::defaults(..)` loader, as `from_env` does. Do not use
    `SdkConfig::builder()`, which tests a different default. Isolate the loader
    from the host environment, because `AWS_BEARER_TOKEN_BEDROCK` and
    `AWS_MAX_ATTEMPTS` change the result.
  - The HTTP side answers the first request with 403 and
    `ExpiredTokenException`, and the second with 200. Use a small `HttpConnector`
    in the test. The replay client from `aws-smithy-http-client` adds 12 packages
    to `Cargo.lock`.
  - Read the stream in the test. The provider sends the request only then.
  - A custom credentials provider returns a different access key on each call,
    with no expiry. A short expiry makes the old cache refresh too.
  - Assert that the second request is signed with the second access key.
  - The test needs `aws-credential-types` as a dev-dependency. It is already in
    `Cargo.lock`.
  - Mutation check: with `v2026_11_17`, the test must fail. Record the result in
    the PR body.
  - Fallback if the test becomes too large: assert that the debug text of
    `SdkConfig::identity_cache()` contains `StaticStabilityCache`. This proves the
    cache, but not the refresh after a rejection.
- **Minimum versions.** Run the new test one time with both crates set to their
  declared minimum (`cargo update --precise`).
- **Existing offline tests** must pass: `cargo test --workspace --all-features`.
- **Live tests** (`--ignored`) run against Claude Sonnet 5.5, with static
  credentials from `aws configure export-credentials`. They prove that normal
  calls work. They do not test a refresh, because static credentials do not
  refresh. The PR body must say this.
- **All gates** from `CLAUDE.md`, with attention to `audit` and `deny`, because
  the lockfile changes.

## Acceptance criteria

- No `v2026_11_17` remains in code or docs. `CHANGELOG.md` files and
  `docs/superpowers/` are history and are not changed.
- No `#[allow(deprecated)]` for the behavior version remains.
- The PR body states the identity-cache change for users, from the table above.
- The PR body states why the minimum is not 1.14.0.
- The new test passes, and the PR body records the mutation result.
- The README and the book page contain the three consequences.

## Non-goals

- A new builder option for the identity cache. A user can pass `.sdk_config(..)`.
- A change to the error mapping of `ExpiredTokenException`. Expired static
  credentials give the same code, and a retry does not help there. A follow-up
  issue can examine this.
- A change to the workspace MSRV. The locked AWS crates already declare 1.94.1.
