# SMA-936 Bedrock behavior version `v2026_12_14` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Move the Bedrock provider pin to `BehaviorVersion::v2026_12_14` together with the AWS crates that contain the new identity cache.

**Architecture:** One function, `pinned_behavior_version()`, holds the pin. Raised dependency minimums make sure that the pin and the new cache arrive together. Offline tests with an in-process HTTP connector prove that the cache is active.

**Tech Stack:** Rust, `aws-config`, `aws-sdk-bedrockruntime`, `aws-smithy-runtime-api`, `tokio`.

**Spec:** `docs/superpowers/specs/2026-12-13-sma-936-bedrock-behavior-version-design.md`

## Global Constraints

- Do not start Task 1 before all checks in Task 0 pass.
- Use the first `aws-config` version that meets start condition 1 (expected 1.15.0), and the first `aws-sdk-bedrockruntime` version that meets start conditions 2 and 3. These are `<CFG>` and `<BR>` below. Task 0 gives the values.
- No new package in `Cargo.lock`, except packages that the new AWS versions need.
- Do not change `CHANGELOG.md` files, crate versions, the MSRV or the error mapping.
- Commit scopes must be in `.versionrc`. Use `fix(providers)` and `docs(providers)`.
- Run all commands synchronously from the worktree root. Do not change the branch or HEAD.

## Review Focus

- Expired static keys: the source gives the same key again. The SDK must stop after 3 requests and return one error (Task 1, second test).
- A user `SdkConfig` with an older behavior version: it must keep the old behavior. The mutation check in Task 1 shows this.

---

### Task 0: Check the start conditions

**Files:** none.

**Interfaces:**
- Produces: `<CFG>` and `<BR>`, the two minimum versions.

- [ ] **Step 1: Update the branch base**

`git fetch origin && git rebase origin/main`. Do not merge `main` into the branch.

- [ ] **Step 2: Find the versions**

```bash
for c in aws-config aws-sdk-bedrockruntime; do
  curl -s -A generic-client "https://crates.io/api/v1/crates/$c/versions" \
    | jq -r '.versions[:5][] | "\(.crate) \(.num) \(.created_at) \(.yanked)"'
done
```

Expected: `aws-config` 1.15.0 or later. If the newest version is 1.14.0, stop.

- [ ] **Step 3: Check the published source**

Download and extract each `.crate` file into its own new directory in the scratchpad. Then check:

| Condition | Where | Must be true |
|---|---|---|
| 1 | `aws-config/src/lib.rs` | The loader builds `StaticStabilityCache` for `is_at_least(BehaviorVersion::v2026_12_14())` |
| 2 | `aws-sdk-bedrockruntime/src/config.rs` and `src/operation/converse_stream.rs` | The default `StaticStabilityCache` has the same condition. `CredentialAuthFailureInterceptor` is registered. |
| 3 | `aws-sdk-bedrockruntime/src/operation/converse_stream.rs` | `invalid_credential_errors` gets `ExpiredToken` and `ExpiredTokenException` only for `v2026_12_14` and later |
| 4 | `aws-smithy-runtime-api/src/client/behavior_version.rs` | `v2026_12_14` has no `#[deprecated]` |
| 5 | The `Cargo.toml` of each new AWS crate | `rust-version` is 1.94.x or lower |

- [ ] **Step 4: Compare the spec table with the published source**

Compare the windows, the backoff values and the supported providers in the published `aws-runtime/src/static_stability.rs` and `aws-config`. If a row is different, correct the spec and tell Sven. If a condition is false, stop and tell Sven.

### Task 1: The pin, the minimum versions and the tests

**Files:**
- Create: `crates/paigasus-helikon-providers-bedrock/src/credential_refresh.rs` (test only)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/lib.rs` (module list, between `capabilities` and `document`)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/builder.rs:26-39`, `:507`, `:526-532`
- Modify: `crates/paigasus-helikon-providers-bedrock/Cargo.toml`, `Cargo.toml`, `Cargo.lock`
- Modify: `tests/provider-stream-conformance/src/eventstream.rs:151-161`
- Modify: `tests/provider-stream-conformance/tests/conformance.rs:583-596`

**Interfaces:**
- Consumes: `<CFG>` and `<BR>` from Task 0.
- Produces: `pub(crate) fn pinned_behavior_version() -> aws_config::BehaviorVersion`. The signature does not change.

- [ ] **Step 1: Add the dev-dependency**

Root `Cargo.toml`, in the AWS block:
`aws-credential-types = { version = "1.3.2", default-features = false, features = ["hardcoded-credentials"] }`.
Bedrock `[dev-dependencies]`: `aws-credential-types = { workspace = true }`.

- [ ] **Step 2: Write the first test**

Add `#[cfg(test)] mod credential_refresh;` to `lib.rs`. This code, without the last assertion, ran on 2026-12-13:

```rust
//! Offline test: the pinned behavior version replaces rejected credentials.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use aws_config::Region;
use aws_credential_types::{provider::future, provider::ProvideCredentials, Credentials};
use aws_smithy_runtime_api::client::http::{
    http_client_fn, HttpConnector, HttpConnectorFuture, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::http::{Response, StatusCode};
use aws_smithy_types::body::SdkBody;
use futures_util::StreamExt as _;
use paigasus_helikon_core::{CancellationToken, ContentPart, Item, Model, ModelRequest};

/// Returns a new access key, without an expiry, on each call.
#[derive(Debug, Default, Clone)]
struct RotatingKeys(Arc<AtomicUsize>);

impl ProvideCredentials for RotatingKeys {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        future::ProvideCredentials::ready(Ok(Credentials::new(
            format!("AKIDTEST{n}"),
            "secret",
            None,
            None,
            "rotating",
        )))
    }
}

/// Records each `Authorization` header. Rejects the first request only.
#[derive(Debug, Default, Clone)]
struct RejectFirst(Arc<Mutex<Vec<String>>>);

impl HttpConnector for RejectFirst {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let mut seen = self.0.lock().unwrap();
        seen.push(request.headers().get("authorization").unwrap_or("").to_owned());
        let response = if seen.len() == 1 {
            expired_token()
        } else {
            Response::new(StatusCode::try_from(200).unwrap(), SdkBody::empty())
        };
        HttpConnectorFuture::ready(Ok(response))
    }
}

fn expired_token() -> Response {
    let mut r = Response::new(
        StatusCode::try_from(403).unwrap(),
        SdkBody::from(r#"{"message":"The security token included in the request is expired"}"#),
    );
    r.headers_mut()
        .insert("x-amzn-errortype", "ExpiredTokenException");
    r
}

#[tokio::test]
async fn rejected_credentials_are_replaced_on_retry() {
    let http = RejectFirst::default();
    let connector = SharedHttpConnector::new(http.clone());
    let sdk = aws_config::defaults(crate::builder::pinned_behavior_version())
        .empty_test_environment()
        .region(Region::new("us-east-1"))
        .credentials_provider(RotatingKeys::default())
        .http_client(http_client_fn(move |_, _| connector.clone()))
        .load()
        .await;
    let model = crate::BedrockModel::converse("anthropic.claude-sonnet-4-6")
        .sdk_config(&sdk)
        .build()
        .expect("the model builds");

    let mut req = ModelRequest::new();
    req.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
    }];
    // The request goes out when the stream is read.
    let events: Vec<_> = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke returns a stream")
        .collect()
        .await;

    let auth = http.0.lock().unwrap().clone();
    assert_eq!(auth.len(), 2, "the SDK must retry one time, got {auth:?}");
    assert!(auth[0].contains("Credential=AKIDTEST1/"), "{auth:?}");
    assert!(auth[1].contains("Credential=AKIDTEST2/"), "{auth:?}");
    // The connector returns an empty 200 body, so only this error is relevant.
    assert!(!format!("{events:?}").contains("ExpiredTokenException"), "{events:?}");
}
```

- [ ] **Step 3: Write the second test, `the_same_rejected_key_stops_after_three_requests`**

Use a provider that always returns `AKIDTEST1` and a connector that rejects each request. Change the helpers so that both tests use them. Move the model setup into one helper. Assertions:

```rust
assert_eq!(auth.len(), 3, "{auth:?}");
assert!(auth.iter().all(|a| a.contains("Credential=AKIDTEST1/")), "{auth:?}");
assert!(
    matches!(events.as_slice(), [Err(ModelError::Other(e))] if e.to_string().contains("ExpiredTokenException")),
    "{events:?}"
);
```

- [ ] **Step 4: Run both tests. They must fail.**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib credential_refresh`
Expected: both FAIL with 1 request in place of 2 and 3. A count of 0 means that the test did not read the stream.

- [ ] **Step 5: Raise the minimum versions**

Root `Cargo.toml`: `aws-config` to `<CFG>` and `aws-sdk-bedrockruntime` to `<BR>`. Then:

```bash
cargo update -p aws-config --precise <CFG>
cargo update -p aws-sdk-bedrockruntime --precise <BR>
```

Run the tests again. Expected: both still FAIL with 1 request. This is the mutation check: new crates, old pin. Save the output for the PR body. If a test passes here, stop, because the pin does not control the behavior.

- [ ] **Step 6: Move the pin**

- `builder.rs`: return `v2026_12_14()`, remove `#[allow(deprecated)]`. The doc comment says that the pin is on purpose, and that `credential_refresh.rs` proves that the new cache is active. Remove the text about the deprecation and SMA-936.
- `builder.rs` doc example of `converse`: `v2026_12_14()`.
- `builder.rs` `from_env` doc: `v2026_12_14()`. Keep the text about retry and the read timeout. Add: "It also continues to use cached credentials when a refresh fails, and replaces credentials that Bedrock rejects as expired."
- `eventstream.rs` and `conformance.rs`: `v2026_12_14()`. Remove each `#[allow(deprecated)]` and the two comment lines above it.

- [ ] **Step 7: Run the tests. They must pass.**

Run: `cargo test -p paigasus-helikon-providers-bedrock -p paigasus-helikon-provider-stream-conformance --all-features`
Expected: PASS. `cargo update` in Step 5 set the declared minimums, so this run also proves the minimum versions. Confirm with `git diff Cargo.lock` that both crates are at `<CFG>` and `<BR>`, and that no unrelated package changed.

- [ ] **Step 8: Commit**

Use explicit paths in `git add`. Message: `fix(providers): SMA-936 move bedrock to aws-config behavior version v2026_12_14`.

### Task 2: Docs

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md:48` and the section "Credentials and TLS"
- Modify: `docs/book/src/concepts/model-providers.md:249` and the Bedrock section "Credentials and TLS"

**Interfaces:**
- Consumes: the checked behavior table from Task 0.

- [ ] **Step 1: Change `v2026_11_17` to `v2026_12_14` in both examples**

- [ ] **Step 2: Add this text to both credentials sections**

In the README, add it as list items. In the book, add it as a paragraph and a list.

> `from_env` uses the AWS SDK behavior version `v2026_12_14`. If a credential refresh fails temporarily, the SDK continues to use the cached credentials and tries the refresh again later. This applies to IMDS, the ECS/container endpoint, SSO, web identity, assume role and `aws login`. See [credential refresh](https://docs.aws.amazon.com/sdkref/latest/guide/feature-credential-refresh.html) in the AWS reference.
>
> - During an outage of the credential source, Bedrock can reject expired credentials. The provider then returns `ModelError::Other`, and `RetryingModel` does not retry it. This can continue for about 90 seconds after the source is available again.
> - If static session keys expire, the SDK sends the rejected request up to 3 times.
> - If you build your own `SdkConfig` with `v2026_12_14`, do not set `IdentityCache::lazy()` or `no_cache()` with IMDS credentials. These caches do not protect you during an IMDS outage.

- [ ] **Step 3: Check the AWS page in a browser**

Open the link and compare the page with the text. Correct the text if it is different.

- [ ] **Step 4: Verify**

```bash
git grep -n 'v2026_11_17' -- ':!docs/superpowers' ':!**/CHANGELOG.md'   # no output
mdbook build docs/book
npx markdownlint-cli2 crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md
```

The markdownlint output must say `Linting:` with more than 0 files and 0 issues. In this worktree the config can ignore all files. If it does, run it from a clone in the scratchpad.

- [ ] **Step 5: Commit**

Message: `docs(providers): SMA-936 describe the new credential refresh on bedrock`.

### Task 3: All gates and the live tests

**Files:** none, unless a gate fails.

- [ ] **Step 1: Run each command in `CLAUDE.md` under "Common commands" → "every CI gate"**, and also `cargo audit --deny warnings` and `cargo deny check`. If `audit` or `deny` fails, run it on `origin/main` too before you change anything.

- [ ] **Step 2: Run the live tests**

```bash
eval "$(aws configure export-credentials --profile maip-dev-admin --format env)"
AWS_DEFAULT_REGION=eu-central-1 BEDROCK_MODEL_ID=global.anthropic.claude-sonnet-5-5 \
  cargo test -p paigasus-helikon-providers-bedrock -- --ignored --nocapture
```

If the login is expired, ask Sven to run `aws sso login --profile maip-dev-admin`. Do not print the credentials. Compare each failure with a run on `origin/main`. Record skipped tests.

- [ ] **Step 3: Collect the PR text**

The PR body has: the behavior table, the three consequences, the reason why the minimum is not 1.14.0, the mutation output from Task 1 Step 5, the live test results, and the statement that the live tests do not test a refresh. After the merge, add the "Upgrade notes" to the Bedrock section of the release PR.
