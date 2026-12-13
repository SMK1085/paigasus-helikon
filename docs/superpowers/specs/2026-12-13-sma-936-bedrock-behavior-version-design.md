# SMA-936: move the Bedrock pin to `BehaviorVersion::v2026_12_14`

## Intent

`paigasus-helikon-providers-bedrock` pins an AWS SDK behavior version. The pin
makes sure that a dependency update cannot change the SDK behavior without a
decision. `v2026_11_17` is deprecated since `aws-smithy-runtime-api` 1.23.0.
SMA-935 allowed the deprecation for a time. This change makes the move.

## Precondition: `aws-config` 1.15.0 is published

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

Before the implementation starts, read the **published** crates again. Confirm:

1. `aws-config` uses `StaticStabilityCache` for `v2026_12_14`.
2. Which `aws-sdk-bedrockruntime` version first has the
   `CredentialAuthFailureInterceptor` and the default `StaticStabilityCache` in
   its `ServiceRuntimePlugin`.
3. The name is still `v2026_12_14`. PR 5127 changed the date one time already.

If one of these is different, stop and correct this document first.

## What changes for users

This text comes from the source and changelog of PR 5127.

| Topic | `v2026_11_17` (lazy cache) | `v2026_12_14` (static stability cache) |
|---|---|---|
| Refresh fails | The request fails in the client. The IMDS provider is an exception: it has its own protection. | For supported credential providers, the SDK continues to use the cached credentials, also after they expire. It waits 60 to 600 seconds before the next refresh. It logs a warning. |
| Non-recoverable refresh error | The request fails. | The request fails. The SDK keeps the error for 1 to 5 seconds and does not call the source in that time. |
| Bedrock returns `ExpiredToken` or `ExpiredTokenException` | The cache keeps the rejected credentials. | The cache marks the credentials for refresh. The retry resolves credentials again. |
| Refresh window for supported providers | About 10 seconds before expiry | 5, 15 or 60 minutes before expiry. The window depends on the credential lifetime. |
| Custom providers without static stability, and `credential_process` | Refresh about 10 seconds before expiry | The same window. The cache does not use expired credentials. |
| Credentials without an expiry | Refresh after 15 minutes | The same |
| Cache scope | One cache for each `SdkConfig` | The same. Models built from one `SdkConfig` share the cache. Each `from_env` call makes a new one. |

Two consequences need a place in the docs:

- **During an outage of the credential source, the error can change.** The
  request can reach Bedrock with expired credentials. Bedrock then rejects it.
  The provider maps `ExpiredTokenException` to `ModelError::Other`. Before, the
  client failed before the send and the provider returned
  `ModelError::Transport`. This change does not alter the mapping.
- **IMDS with an explicit `IdentityCache::lazy()` loses its protection.** The
  IMDS provider no longer extends expired credentials under `v2026_12_14`. This
  affects only users who build their own `SdkConfig` with that cache.

`from_env` and `from_env_with_region` change for all users. A user who passes
`.sdk_config(..)` or `.client(..)` keeps the behavior version of that object.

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
   - `aws-config` = `1.15.0`. The ticket says 1.14.0; the precondition gives the
     reason for the difference.
   - `aws-sdk-bedrockruntime` = the version from precondition step 2. A
     `v2026_12_14` client from an older version of this crate does not refresh
     rejected credentials.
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
   refresh behavior, the changed outage error and the IMDS exception. Link to the
   AWS page `feature-credential-refresh.html`.
5. **One regression test.** See the next section.

The public API does not change. The PR title uses `fix(providers)`, as SMA-817
did. No crate version changes by hand; release-plz makes the bump.

## Tests

- **New offline test: rejected credentials are replaced.** A local HTTP server
  answers the first request with HTTP 403 and `ExpiredTokenException`, and the
  second request with a normal stream. A credentials provider returns a different
  access key on each call. The model is built from a config that uses the same
  behavior version as the pin. The test asserts that the second request is signed
  with the second access key and that the call succeeds.
  - Mutation check: with `v2026_11_17`, the test must fail. If it passes, the
    test does not prove that the new cache is active.
  - The test must call `pinned_behavior_version()`, or a second pin can hide a
    wrong first pin. So it is a unit test in the Bedrock crate.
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
- The PR body states why the minimum is 1.15.0 and not 1.14.0.

## Non-goals

- A new builder option for the identity cache. A user can pass `.sdk_config(..)`.
- A change to the error mapping of `ExpiredTokenException`.
- A change to the workspace MSRV. The locked AWS crates already declare 1.94.1.
