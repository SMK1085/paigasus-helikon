# SMA-949 Permanent Identity Errors Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A permanent Bedrock credential failure gives `ModelError::Refused` at once, so `RetryingModel` does not retry it.

**Architecture:** `map_sdk_http_error` gets a new arm for `SdkError::DispatchFailure`. The arm walks the source chain for a `CredentialsError` of a permanent class. Each other dispatch failure keeps its current mapping.

**Tech Stack:** Rust, AWS SDK for Rust (`aws-credential-types` 1.4.0, `aws-config` 1.15.0), tokio tests.

**Spec:** `docs/superpowers/specs/2026-12-29-sma-949-bedrock-permanent-identity-errors-design.md`

## Global Constraints

- Work only in `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-949`. `CRATE` below is `crates/paigasus-helikon-providers-bedrock`.
- Permanent classes: `NonRecoverable`, `SourceExpired`, `InvalidConfiguration`. No other class, no text match.
- No public API change, no version change, no new dependency, no change of `Cargo.lock`.
- No change of `paigasus-helikon-core`, `RetryPolicy` or `map_stream_error`.
- Each `tracing` macro has a `target:`.
- Write comments and docs in Simplified Technical English: short sentences, active voice, no idiom.
- Commit form: `<type>(providers): SMA-949 <message>`, with the trailer `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. Use explicit paths in `git add`, never `-A`.
- Do not switch branches, reset, stash or push.

## Review Focus

- A role whose source credentials come from an expired SSO session: the permanent class is below an inner SDK error. Expected: `Refused`. (Task 1)
- No credentials at all, or IMDS not reachable: expected `Transport`, as now. (Task 1)
- The SDK error implements only `cause()`: the file path stays in the text. (Task 1)
- The reason text contains no secret key of the source credentials. (Task 2)

---

### Task 1: Map the permanent classes to `Refused`

**Files:**
- Modify: `CRATE/src/error.rs` (module docs, `map_sdk_http_error` and its docs, new helpers after `is_refusal`)
- Test: `CRATE/src/error.rs`, `mod tests`, a new section after the SMA-948 section

**Interfaces:**
- Produces: `fn is_permanent_identity_failure(error: &(dyn std::error::Error + 'static)) -> bool` and `fn identity_failure_reason(error: &ConnectorError) -> String`, both private to `error.rs`.

- [ ] **Step 1: Write the failing tests**

Generalize the body of `transport_text` into `fn dispatch_error(source: Box<dyn std::error::Error + Send + Sync>) -> ModelError`, and let `transport_text` call it. Add these tests:

```rust
// ── permanent identity failures (SMA-949) ────────────────────────────────

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

fn refused_reason(source: BoxErr) -> String {
    match dispatch_error(source) {
        ModelError::Refused { reason } => reason,
        other => panic!("expected Refused, got {other:?}"),
    }
}

fn permanent() -> [CredentialsError; 3] {
    [
        CredentialsError::non_recoverable("the cause"),
        CredentialsError::source_expired("the cause"),
        CredentialsError::invalid_configuration("the cause"),
    ]
}

#[test]
fn a_permanent_identity_failure_is_refused() {
    for err in permanent() {
        let reason = refused_reason(err.into());
        assert!(reason.starts_with("bedrock credentials: "), "{reason}");
        assert!(reason.ends_with(": the cause"), "{reason}");
    }
}

#[test]
fn a_permanent_identity_failure_below_a_provider_error_is_refused() {
    for err in permanent() {
        let reason = refused_reason(CredentialsError::provider_error(err).into());
        assert!(reason.ends_with(": the cause"), "{reason}");
    }
}

#[test]
fn a_permanent_failure_of_the_source_credentials_of_a_role_is_refused() {
    // An assume role call whose own credentials come from an expired SSO session.
    let inner: SdkError<
        aws_smithy_types::error::ErrorMetadata,
        aws_smithy_runtime_api::http::Response,
    > = SdkError::dispatch_failure(ConnectorError::other(
        CredentialsError::source_expired("the cause").into(),
        None,
    ));
    let reason = refused_reason(CredentialsError::provider_error(inner).into());
    assert!(reason.ends_with(": the cause"), "{reason}");
}

#[test]
fn other_identity_failures_stay_transport() {
    let errors: [BoxErr; 6] = [
        CredentialsError::provider_error("boom").into(),
        CredentialsError::unhandled("boom").into(),
        CredentialsError::provider_timed_out(std::time::Duration::from_secs(5)).into(),
        CredentialsError::not_loaded("boom").into(),
        CredentialsError::not_loaded_no_source().into(),
        "boom".into(),
    ];
    for err in errors {
        let text = err.to_string();
        assert!(
            matches!(dispatch_error(err), ModelError::Transport(_)),
            "{text}"
        );
    }
}

/// Implements only the deprecated `cause()`, as `SsoTokenProviderError` does.
#[derive(Debug)]
struct CauseOnly(std::io::Error);
// `Display` writes "outer". `Error` overrides `cause()` to give `Some(&self.0)`
// and does not override `source()`.

#[test]
fn the_reason_contains_a_cause_that_source_does_not_give() {
    let io = std::io::Error::other("/home/x/token.json is missing");
    let reason = refused_reason(CredentialsError::non_recoverable(CauseOnly(io)).into());
    assert!(
        reason.ends_with("outer: /home/x/token.json is missing"),
        "{reason}"
    );
}

#[test]
fn the_reason_does_not_repeat_a_text() {
    let inner = CredentialsError::non_recoverable("the cause");
    let reason = refused_reason(CredentialsError::non_recoverable(inner).into());
    assert_eq!(
        reason,
        "bedrock credentials: a non-recoverable error occurred while loading credentials: the cause"
    );
}
```

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib error::`
Expected: the `Refused` tests fail with "expected Refused, got Transport". `other_identity_failures_stay_transport` passes.

- [ ] **Step 3: Implement the two helpers and the new arm**

- `is_permanent_identity_failure` walks `source()` with `successors`, as `is_refusal` does. It matches the three variants after `downcast_ref::<aws_credential_types::provider::error::CredentialsError>()`.
- `identity_failure_reason` starts below the `ConnectorError`. It walks the deprecated `cause()` with `#[allow(deprecated)]` on the smallest item. It joins the `Display` texts with `": "`, leaves out a text that equals the one before it, and puts `"bedrock credentials: "` in front. A comment says why it uses `cause()`: the SDK's `SsoTokenProviderError` implements only `cause()`, and the default `cause()` calls `source()`.
- The new arm is directly after the `is_refusal` arm. It logs `tracing::debug!(target: "paigasus::bedrock::credentials", "the credential load failed permanently")` and returns `ModelError::Refused { reason }`.
- Update the module docs and the docs of `map_sdk_http_error`: which classes give `Refused`, and that each other `DispatchFailure` gives `Transport`.

- [ ] **Step 4: Run the tests and the lints**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib && cargo fmt --all -- --check && cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings`
Expected: all pass, also the existing SMA-947 and SMA-948 tests.

- [ ] **Step 5: Commit**

`git add crates/paigasus-helikon-providers-bedrock/src/error.rs`, message `fix(providers): SMA-949 refuse a permanent identity failure`.

### Task 2: Offline tests through the real SDK client

**Files:**
- Modify: `CRATE/src/credential_refresh.rs` (module docs, `Scripted`, `assert_refused`, a new section at the end)

**Interfaces:**
- Consumes: the mapping from Task 1; the existing helpers `sdk_loader`, `Switchable`, `marked`, `at`, `sent_keys`, `invoke_once`, `model_from`, `hi`, `assert_no_error`, `TokioTimeSource`.
- Produces: `type Step = Result<Credentials, fn() -> CredentialsError>` and `Scripted::steps(Vec<Step>) -> Scripted`. `Scripted::new(Vec<Option<Credentials>>)` stays and maps `None` to the timeout error, so that existing tests do not change.

- [ ] **Step 1: Change the helpers**

Rename `assert_refused` to `assert_not_sent` at each use. Let `Scripted` hold `Step` values. Add:

```rust
/// Expects one `Refused` error and returns its reason.
fn refused_reason(events: &[Result<ModelEvent, ModelError>]) -> &str
```

`fn denied() -> CredentialsError` gives `non_recoverable("denied")`. `fn sso_expired()` gives `source_expired("expired session")`. `fn bad_config()` gives `invalid_configuration("bad profile")`. `fn source_503()` gives `provider_error("503")`.

- [ ] **Step 2: Add the tests, in a section `Permanent identity failures (SMA-949)`**

| Test | Setup | Assertions |
|---|---|---|
| `a_denied_assume_role_is_refused` | See the note below the table | `Refused`; the reason contains `AccessDenied` and `is not authorized to perform: sts:AssumeRole`; it does not contain the source secret `source-secret`; the STS connector got at least 1 request; the Bedrock connector got 0 |
| `each_permanent_class_is_refused_without_a_request` | Loop over `denied`, `sso_expired`, `bad_config`; `Scripted::steps(vec![Err(f)])` | `Refused`, no Bedrock request, `creds.calls() == 1` |
| `the_retry_wrapper_does_not_retry_a_permanent_failure` (paused clock) | Loop over the same three; `RetryingModel::new(counting, RetryPolicy::new())`, where `counting` is a test `Model` that counts `invoke` calls and delegates to the Bedrock model | `Refused`, exactly 1 invoke |
| `the_retry_wrapper_bridges_a_temporary_failure` (paused clock) | `vec![Err(source_503), Ok(marked("AKIDOK", Some(at(FAR_FUTURE_SECS))))]`, same counting wrapper | no error, 2 invokes, `sent_keys == ["AKIDOK"]` |
| `a_denied_refresh_with_valid_cached_keys_is_refused` | `ManualTimeSource` at `T0_SECS`; steps: `Ok(marked("AKIDOK", T0+1h))`, `Err(denied)`, `Ok(marked("AKIDNEW", T0+3h))`; invoke, advance 50 min, invoke, advance 6 s, invoke | first: no error; second: `Refused`, `sent_keys == ["AKIDOK"]`, 2 source calls; third: no error, `sent_keys == ["AKIDOK", "AKIDNEW"]`, 3 source calls |
| `an_expired_session_with_valid_cached_keys_still_sends` | Same clock; steps: `Ok(marked("AKIDOK", T0+1h))`, `Err(sso_expired)`; invoke, advance 50 min, invoke | no errors, `sent_keys == ["AKIDOK", "AKIDOK"]`, 2 source calls. A comment says that this pins SDK behavior |
| `a_denied_refresh_after_a_rejection_is_refused` | Steps: `Ok(marked("AKIDSTALE", at(1)))`, `Err(denied)`; Bedrock answers `expired_token`; `ManualTimeSource`; two invokes | both `Refused`, `sent_keys == ["AKIDSTALE"]` |

For the denied role, use two `Switchable` connectors, one for STS and one for Bedrock:

- The STS answer is HTTP 403 with this body. Mark it as hand-authored from the AWS query-protocol error format:

  ```xml
  <ErrorResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><Error><Type>Sender</Type><Code>AccessDenied</Code><Message>User: arn:aws:iam::123456789012:user/test is not authorized to perform: sts:AssumeRole</Message></Error><RequestId>00000000-0000-0000-0000-000000000000</RequestId></ErrorResponse>
  ```

- Build the provider with `aws_config::sts::AssumeRoleProvider::builder("arn:aws:iam::123456789012:role/test").configure(&sts_sdk).build_from_provider(Credentials::new("AKIDSOURCE", "source-secret", None, None, "source"))`. `sts_sdk` comes from `sdk_loader` with the STS connector.

- [ ] **Step 3: Run the tests**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib`
Expected: all pass. If a test shows different SDK behavior than the spec says, stop and report it. Do not change an assertion to make it pass.

- [ ] **Step 4: Run the mutation checks**

Make each change by hand, run the test command, record which tests fail, then undo the change by hand. `git diff` for `error.rs` must be empty after each one.

1. Remove the new arm. Expected: the `Refused` tests fail in both files.
2. Make `is_permanent_identity_failure` check only the first error of the chain. Expected: the tests below a provider error fail, and `a_denied_assume_role_is_refused` fails.
3. Walk `source()` in `identity_failure_reason`. Expected: `the_reason_contains_a_cause_that_source_does_not_give` fails.

- [ ] **Step 5: Run fmt and clippy as in Task 1, then commit**

`git add crates/paigasus-helikon-providers-bedrock/src/credential_refresh.rs`, message `test(providers): SMA-949 cover permanent identity failures through the sdk`.

### Task 3: Docs and changelog

**Files:**
- Modify: `CRATE/README.md` ("Credentials and TLS", the "Expired token" bullet and the bullet "The SDK starts a refresh up to 60 minutes")
- Modify: `docs/book/src/concepts/model-providers.md` (the same two bullets in the Bedrock section)
- Modify: `CRATE/src/builder.rs` (`from_env` rustdoc, section "BehaviorVersion")
- Modify: `CRATE/CHANGELOG.md` (`[Unreleased]`)

- [ ] **Step 1: Edit the README and the book with the same content**

- A new bullet **"Permanent credential failure"** after "Expired token": the provider returns `ModelError::Refused` when the SDK reports `NonRecoverable`, `SourceExpired` or `InvalidConfiguration`. Examples: a denied assume role, an expired SSO session, a broken `~/.aws/config`. `RetryingModel` does not retry it. No request goes to Bedrock.
- In the same bullet, what stays `Transport`: no credentials found, a network error to the source, a failed `credential_process`, and each later call on a client after a broken profile gave its first error.
- In the same bullet, temporary failures that also give `Refused`: a role that was changed seconds ago, an EC2 role that is not ready (`AssumeRoleUnauthorizedAccess`), an invalid ECS token file, and a network outage while the SDK refreshes an expired SSO session. The longer `RetryPolicy` does not bridge these. Make a new call.
- "Expired token" bullet: the handle returns `Transport` without a request until the cache gets a new access key, **or `Refused` if the source fails permanently**.
- "The SDK starts a refresh" bullet: requests fail at once **with `ModelError::Refused`**, also when the cached credentials are still valid.

- [ ] **Step 2: Edit the `from_env` rustdoc**

Add: a permanent credential failure, for example a denied assume role or an expired SSO session, gives `ModelError::Refused`, and `RetryingModel` does not retry it.

- [ ] **Step 3: Edit the changelog**

```markdown
### Fixed

- *(providers)* SMA-949: a permanent credential failure now gives `ModelError::Refused`. Before, it gave `ModelError::Transport`, and `RetryingModel` retried it for nothing. Examples are a denied assume role, an expired SSO session and a broken AWS configuration file.

### Upgrade notes

- If your code matches `ModelError::Transport` for these credential failures, match `ModelError::Refused` too.
- A few temporary failures also give `Refused`, because the AWS SDK reports them as permanent or as a configuration error. An example is a role that was changed seconds ago. `RetryingModel` no longer retries them. The crate README lists them.
- Missing credentials and network errors to the credential source still give `Transport`.
```

- [ ] **Step 4: Verify**

Run: `npx markdownlint-cli2` (the worktree is below `.claude/`, so pass explicit paths and confirm the "Linting: N files" count), `bash scripts/check-book-sync.sh`, `mdbook build docs/book` if `mdbook` is installed, and `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --all-features --no-deps`.
Expected: no errors.

- [ ] **Step 5: Commit**

`git add` the four files, message `docs(providers): SMA-949 describe permanent credential failures`.

### Final check

- [ ] `cargo test --workspace --all-features`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo fmt --all -- --check`, and `git diff --exit-code origin/main -- Cargo.lock`.
