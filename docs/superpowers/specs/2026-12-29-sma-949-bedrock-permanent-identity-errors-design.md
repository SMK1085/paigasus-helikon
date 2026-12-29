# SMA-949: a non-retryable error for a permanent identity failure

## Intent

The Bedrock provider maps each failed credential load to `ModelError::Transport`.
`RetryingModel` retries `Transport`. For a permanent failure, for example an
assume role that STS denies or an expired SSO session, each retry fails again.
The caller waits for the full retry budget before it sees the error.

After this change, a permanent identity failure gives a non-retryable error at
once. A temporary failure stays retryable.

## Goals and non-goals

- Goal: the two examples of the ticket give a non-retryable error on the first
  attempt of `RetryingModel`.
- Goal: the error text tells the user the cause.
- Non-goal: find each permanent failure. When the SDK does not mark a failure as
  permanent, the error stays `Transport`.
- Non-goal: a change of `paigasus-helikon-core`, of `RetryPolicy` or of the public
  API.
- Must not occur: a temporary failure that was retried before and is now fatal,
  other than the cases in "Limits".

## Facts from the SDK source

The facts come from the locked crates: `aws-config` 1.15.0,
`aws-credential-types` 1.4.0, `aws-runtime` 1.12.0, `aws-smithy-runtime-api`
1.23.1. The source of `aws-smithy-runtime` 1.17.3 was not on disk. For that crate
the facts come from 1.17.2, and the offline tests of this change must confirm
them. Paths are relative to each crate's `src/`. The final review compared 1.17.3
with 1.17.2 and found no difference in `src/`.

1. **Two classes are permanent by definition.** `CredentialsError::NonRecoverable`
   is a "terminal, non-recoverable error; the caller must act".
   `CredentialsError::SourceExpired` "cannot issue new credentials until the caller
   acts" (`aws-credential-types` `provider/error.rs`).
2. **The SDK uses them for the examples of the ticket.** STS `AccessDenied` and
   five other STS codes give `NonRecoverable` (`aws-config` `sts/util.rs:73-106`,
   `sts/assume_role.rs:336-340`). SSO `UnauthorizedException` gives
   `NonRecoverable` (`sso/credentials.rs:345`). An expired SSO token gives
   `SourceExpired` (`sso/credentials.rs:298, 321`).
3. **`InvalidConfiguration` has two groups.**
   - The same client cannot recover: a bad profile or a role loop
     (`profile/credentials.rs:190`), and a bad ECS URI (`ecs.rs:155`). The provider
     keeps the result. The ECS case includes a failed DNS lookup of the URI.
   - The same client can recover, because the SDK asks again on each call: the
     IMDS code `AssumeRoleUnauthorizedAccess` (`imds/credentials.rs:286-293`), and
     an ECS token file with invalid characters (`ecs.rs:107-127`).
4. **The class can be deep in the chain.** The profile provider wraps the inner
   error in `ProviderError` (`profile/credentials.rs:553, 591`). The
   static-stability cache wraps a permanent error in the private
   `CachedNonRecoverableError`, whose `source()` is the original error
   (`aws-runtime` `static_stability.rs:657-670`). The SDK itself walks the whole
   chain (`static_stability.rs:678-703`).
5. **The cache treats the three classes differently**
   (`static_stability.rs:285-329`).
   - `SourceExpired`: while the cache has valid credentials, it serves them. The
     provider sees the error only when there is nothing valid to send.
   - `NonRecoverable`: the cache raises it at once, **also when the cached
     credentials are still valid**. This can occur from 5 to 60 minutes before
     they expire. The cache keeps the error for 1 to 5 seconds and then asks the
     source again.
   - `InvalidConfiguration`: the cache treats it as temporary. It serves cached
     refreshable credentials, also expired ones. The provider sees the error only
     when no such credentials are cached.
6. **The path to the provider.** An identity failure becomes
   `SdkError::DispatchFailure` with a `ConnectorError` of the kind "other". The
   chain below it keeps the `CredentialsError` type. The SDK does not retry an
   identity failure (1.17.2).
7. **`CredentialsNotLoaded` is ambiguous.** The IMDS provider returns it when IMDS
   is not reachable (`imds/credentials.rs:192`). This is permanent on a laptop and
   can be temporary on EC2.

## Approaches

All approaches walk the source chain of a `DispatchFailure` and look for
`CredentialsError`. They differ in the classes that count as permanent.

- **A. `NonRecoverable` and `SourceExpired`.** The SDK's own rule. A broken
  configuration is still retried.
- **B. A plus `InvalidConfiguration`.** A person must correct most of these errors.
  The same client can recover from two of them (fact 3).
- **C. B plus `CredentialsNotLoaded`.** A short IMDS outage at the start of an EC2
  instance becomes a hard failure (fact 7).

**Sven chose B on 2026-12-29.** He confirmed it at Gate 1, after the challenge
found the second group of fact 3. A narrower rule needs a match on the error text,
because the inner error is only a string.

## Design

1. **`error.rs`, a new private function.** It walks the source chain of the
   `ConnectorError`. It returns `true` when one `CredentialsError` in the chain is
   `NonRecoverable`, `SourceExpired` or `InvalidConfiguration`. The enum is
   `#[non_exhaustive]`, so each other class, also a future one, is not permanent.
2. **`map_sdk_http_error`, a new arm for `DispatchFailure`.** It comes after the
   arm for `RejectedCredentialsError`, which stays `Transport`. When the function
   returns `true`, the result is `ModelError::Refused { reason }`. Each other
   `DispatchFailure` stays `Transport` with the same text as now.
3. **Why `Refused`.** Its documentation names "bad credentials". Bedrock's
   `AccessDeniedException` already gives `Refused`. `Rejected` needs an HTTP
   status from the model provider, and no request was sent to it.
4. **The reason text.** It starts with `bedrock credentials: `. Then come the
   `Display` texts of the chain below the `ConnectorError`, joined with `: `. A
   text that is the same as the one before it is left out. The text does not use
   `Debug` output.
   - The text walk uses the deprecated `Error::cause()`, with
     `#[allow(deprecated)]`. The SDK type `SsoTokenProviderError` implements only
     `cause()` (`sso/token.rs:384-392`), so a `source()` walk loses the file path
     and the I/O error. The default `cause()` calls `source()`, so one walk covers
     both.
   - The classification walk uses `source()`, because a downcast needs `'static`.
   - For modeled errors, for example the SSO `UnauthorizedException`, the text has no
     request ID and no HTTP status. The current `Debug` text has them. This loss is
     accepted.
5. **Log.** A `tracing::debug!` with the target `paigasus::bedrock::credentials`
   says that the failure is permanent. It contains no error text.
6. **Module and function docs** in `error.rs` get the new rule.

`map_stream_error` does not change. The identity is resolved before the stream
starts.

## Limits

Temporary failures that are now fatal. The provider cannot see the difference:

- **SSO refresh during a network failure or a server error.** When the SSO
  session token is expired and its refresh fails, the SDK drops each
  `CreateToken` error, not only a network error, and reports `SourceExpired`
  (`sso/token.rs:142-148`). The SDK then waits 30 seconds before the next
  refresh. The default `RetryPolicy` could not bridge this before.
  The longer policy in the README could, and now it does not.
- **SSO token cache errors.** A temporary file error in the session path is
  `NonRecoverable` (`sso/credentials.rs:300`).
- **`InvalidIdentityToken` from STS** for web identity, for example on EKS, is
  `NonRecoverable` (`sts/util.rs:73-106`). STS can possibly also give this code for a
  short time. This is not verified.
- **IAM propagation.** A role that was changed seconds ago can give `AccessDenied`
  for a short time.
- **The two recoverable `InvalidConfiguration` cases** in fact 3. One example is a
  new EC2 instance whose role is not ready.
- **`NonRecoverable` while cached credentials are still valid** (fact 5). The call
  fails, as before. Before, a long `RetryPolicy` could bridge a short failure. Now
  the caller must make a new call.

Permanent failures that stay `Transport`:

- **A broken profile, second call.** The SDK gives the real error once. Later calls
  on the same client give `Unhandled` (`profile/credentials.rs:198`). A match on the
  text would be a weak contract.
- **Failures that the SDK does not mark:** no credentials at all,
  `credential_process` failures, HTTP credential endpoints with 401 or 403, and STS
  `InvalidClientTokenId`.
- **`InvalidConfiguration` with cached expired credentials** (fact 5). The result is
  the error of SMA-947 or SMA-948.
- **Bearer tokens.** A token provider gives `TokenError`, not `CredentialsError`.

A custom credentials provider gets the new mapping when it returns one of the three
classes.

## Tests

- **Unit, `error.rs`.**
  - Each of the three classes gives `Refused`, directly and below `ProviderError`.
  - `ProviderError`, `Unhandled`, `ProviderTimedOut`, `CredentialsNotLoaded` and an
    error without a `CredentialsError` give `Transport`.
  - The existing `RejectedCredentialsError` tests stay green.
  - The reason contains the inner cause and does not repeat a text. A test error
    that implements only `cause()` shows its inner text.
- **Offline, `credential_refresh.rs`,** through the real SDK client and its cache:
  - **The ticket example, a denied role.** `aws_config::sts::AssumeRoleProvider`
    with the test HTTP connector. The STS answer is a 403 `AccessDenied` in XML.
    Assert `Refused`, the STS message in the reason, and no Bedrock request.
  - **Each of the three classes** from a scripted provider gives `Refused` and no
    Bedrock request. For `InvalidConfiguration`, which the cache does not keep,
    assert one source call. This confirms that the SDK does not retry an identity
    failure (fact 6).
  - **`RetryingModel`** makes one attempt only. The test counts the attempts of the
    inner model, because the cache also limits the source calls.
  - **A temporary failure.** The provider fails once with `ProviderError` and then
    gives keys. With `RetryingModel`, the request succeeds.
  - **`NonRecoverable` with valid cached credentials.** A marked key expires at
    T0+1h. The clock moves 50 minutes. Assert `Refused`, one sent key and two source
    calls. The clock moves 6 more seconds and the source gives a new key. The next
    call succeeds.
  - **`SourceExpired` with valid cached credentials.** The same clock. Assert two
    source calls and a sent request. This test pins SDK behavior. No mutation of
    the provider code can make it fail.
  - **After a rejection (SMA-948).** Bedrock rejects an expired marked key, then the
    source gives `NonRecoverable`. Assert one Bedrock request and `Refused`, on this
    call and on the next call.
- **Test helpers.** `assert_refused` in `credential_refresh.rs` asserts `Transport`.
  Rename it to `assert_not_sent`. `Scripted` can give only a timeout error. Extend
  it so that a script item can make each `CredentialsError`.
- **Mutation checks.** Without the new arm, the `Refused` tests fail. With a check
  of only the outermost error of the chain, the tests below `ProviderError` and the
  cached `NonRecoverable` tests fail. With a `source()` walk for the text, the `cause()` test fails.
- A live test needs a denied role or an expired SSO session, so none is planned. No
  offline test runs the SDK's SSO provider. The PR body says this.

## Docs and release

- These places describe the mapping and must change:
  - the Bedrock `README.md`, lines 286 and 310, and the same text in
    `docs/book/src/concepts/model-providers.md`, lines 496 and 520-523;
  - the `from_env` rustdoc in `builder.rs` (section "BehaviorVersion");
  - the module docs of `error.rs`.
- The README and the book name the three classes, the temporary failures that are
  now fatal, and the fact that missing credentials stay `Transport`.
- The Bedrock `CHANGELOG.md` gets a "Fixed" entry and an "Upgrade notes" entry: code
  that matches `Transport` for these failures must now match `Refused`.
- No public item changes. No version changes by hand. release-plz makes a patch
  bump.

## Acceptance criteria

- A denied assume role and an expired SSO session give `ModelError::Refused` on the
  first attempt, and `RetryingModel` does not retry them.
- A network error to the credential source gives `Transport`. The exceptions are the
  SSO cases in "Limits" and a failed DNS lookup of the ECS URI (fact 3).
- No new public item, and `Cargo.lock` does not change.
