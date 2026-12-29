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
them. Paths are relative to each crate's `src/`.

1. **Two classes are permanent by definition.** `CredentialsError::NonRecoverable`
   is a "terminal, non-recoverable error; the caller must act".
   `CredentialsError::SourceExpired` "cannot issue new credentials until the caller
   acts" (`aws-credential-types` `provider/error.rs`).
2. **The SDK uses them for the examples of the ticket.** STS `AccessDenied` and
   five other STS codes give `NonRecoverable` (`aws-config` `sts/util.rs:73-106`,
   `sts/assume_role.rs:336-340`). SSO `UnauthorizedException` gives
   `NonRecoverable` (`sso/credentials.rs:345`). An expired SSO token gives
   `SourceExpired` (`sso/credentials.rs:298, 321`).
3. **`InvalidConfiguration`** covers a bad profile file, a role loop, a bad ECS
   URI and an IMDS `AssumeRoleUnauthorizedAccess`.
4. **The class can be deep in the chain.** The profile provider wraps the inner
   error in `ProviderError` (`profile/credentials.rs:553, 591`). The
   static-stability cache wraps a permanent error in the private
   `CachedNonRecoverableError`, whose `source()` is the original error
   (`aws-runtime` `static_stability.rs:657-670`). The SDK itself walks the whole
   chain (`static_stability.rs:678-703`).
5. **The cache decides about `SourceExpired`.** While it has valid cached
   credentials, it serves them and gives no error (`static_stability.rs:285-300`).
   The provider therefore sees this class only when there is nothing to send.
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
- **B. A plus `InvalidConfiguration`.** The same client cannot recover from almost
  all of these errors.
- **C. B plus `CredentialsNotLoaded`.** A short IMDS outage at the start of an EC2
  instance becomes a hard failure (fact 7).

**Sven chose B on 2026-12-29.**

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
5. **Log.** A `tracing::debug!` with the target `paigasus::bedrock::credentials`
   says that the failure is permanent. It contains no error text.
6. **Module and function docs** in `error.rs` get the new rule.

`map_stream_error` does not change. The identity is resolved before the stream
starts.

## Limits

- **SSO refresh during a network failure.** When the SSO session token is expired
  and its refresh fails because of the network, the SDK drops the network error
  and reports `SourceExpired` (`sso/token.rs:142-148`). The result is now `Refused`,
  although a retry could help. The provider cannot see the difference.
- **SSO token cache errors.** A temporary file error in the session path is
  `NonRecoverable` in the SDK (`sso/credentials.rs:300`).
- **A broken profile, second call.** The SDK gives the real error once. Later calls
  on the same client give `Unhandled` (`profile/credentials.rs:198`), so they stay
  `Transport`. A match on the text would be a weak contract.
- **IAM propagation.** A role that was changed seconds ago can give `AccessDenied`
  for a short time. The SDK also treats this as permanent.
- **Permanent failures that the SDK does not mark** stay `Transport`: no
  credentials at all, `credential_process` failures, HTTP credential endpoints with
  401 or 403, and STS `InvalidClientTokenId`.
- **A custom credentials provider** gets the new mapping when it returns one of the
  three classes.

## Tests

- **Unit, `error.rs`.** Each of the three classes gives `Refused`, directly and
  below `ProviderError`. `ProviderError`, `Unhandled`, `ProviderTimedOut`,
  `CredentialsNotLoaded` and an error without a `CredentialsError` give
  `Transport`. The existing `RejectedCredentialsError` tests stay green. The reason
  text contains the inner cause and does not repeat a text.
- **Offline, `credential_refresh.rs`,** through the real SDK client and its cache:
  - A provider that returns `NonRecoverable`, `SourceExpired` or
    `InvalidConfiguration` gives `Refused`. No Bedrock request is sent.
  - The same with `RetryingModel`: one attempt only. The test counts the attempts
    of the inner model, because the cache also limits the calls to the source.
  - A provider that fails once with `ProviderError` and then gives keys: with
    `RetryingModel`, the request succeeds.
  - `SourceExpired` while the cache has valid credentials: the request is sent.
- **Mutation checks.** Without the new arm, the `Refused` tests fail. With a check
  of only the outer error, the tests below `ProviderError` fail.
- A live test is not possible without a denied role or an expired SSO session. The
  PR body says this.

## Docs and release

- The Bedrock `README.md` ("Credentials and TLS") and
  `docs/book/src/concepts/model-providers.md` (Bedrock) get the mapping, the SSO
  limit and the statement that missing credentials stay `Transport`.
- The Bedrock `CHANGELOG.md` gets a "Fixed" entry and an "Upgrade notes" entry: code
  that matches `Transport` for these failures must now match `Refused`.
- No public item changes. No version changes by hand. release-plz makes a patch
  bump.

## Acceptance criteria

- A denied assume role and an expired SSO session give `ModelError::Refused` on the
  first attempt, and `RetryingModel` does not retry them.
- A network error to the credential source gives `Transport`, except for the SSO
  cases in "Limits".
- No new public item, and `Cargo.lock` does not change.
