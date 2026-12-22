# SMA-948 Rejected Credentials Gate Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A `BedrockModel` handle does not send an expired cached AWS credential again after Bedrock rejected it.

**Architecture:** `StaleIdentityProbe` already wraps the SDK identity cache for each send. It now also writes a rejected, marked, expired credential to a record that the handle and its clones share. At each resolve it asks the inner cache first, then refuses a credential that equals the record. `error.rs` maps the refusal to `ModelError::Transport`.

**Tech Stack:** Rust, `aws-runtime` 1.12.0 `StaticStabilityCache`, `aws-smithy-runtime-api` 1.23.0, tokio.

**Spec:** `docs/superpowers/specs/2026-12-22-sma-948-rejected-credentials-gate-design.md`

## Global Constraints

- Change only `crates/paigasus-helikon-providers-bedrock` and `docs/`. No public API change. No version bump.
- No access key ID, secret key or session token in an error text, a log event or a `Debug` output.
- Each tracing macro has `target: "paigasus::bedrock::credentials"`.
- No `std::sync::Mutex` guard across an `.await`. No panic on a poisoned lock (`unwrap_or_else(PoisonError::into_inner)`).
- Comments and docs use ASD-STE100 Simplified Technical English: short sentences, active voice.
- Commit scope is `providers`. End each commit message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. Never bypass commit signing.
- Do not run a git command that moves HEAD or changes a branch. Do not use `git add -A`. Do not use `git stash`.
- Refusal text, exact: `bedrock: the request was not sent. Bedrock already rejected the cached credentials as expired, and the credential cache has no new ones yet`

## Review Focus

1. Static keys and unmarked keys: the behavior does not change (existing tests stay unchanged and pass).
2. The source recovers: the next resolve after the backoff gives the new key, and the handle sends it (Task 2, `the_handle_recovers_with_a_new_key`).
3. A second expired key replaces the first: it is sent one time, then refused (Task 1, `a_second_rejected_key_replaces_the_first`).
4. No time source: the probe records nothing, refuses nothing and does not panic (Task 1, `without_a_time_source_nothing_is_recorded`).
5. A key with an expiry equal to the current time counts as expired (Task 1, `expiry_equal_to_now_is_expired`).

---

### Task 1: The record, the refusal and the error

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/credential_source.rs`
- Modify: `crates/paigasus-helikon-providers-bedrock/src/error.rs` (`map_sdk_http_error`, module docs)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/model.rs` (`BedrockModel`, `send_converse_stream`, its call in `invoke`)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/builder.rs:486` (struct literal)
- Test: `credential_source.rs`, `error.rs`, `credential_refresh.rs`

**Interfaces — Produces:**

```rust
// credential_source.rs
#[derive(Default)]
pub(crate) struct RejectedCredentials { /* Mutex<Option<(String, SystemTime)>> */ }
impl RejectedCredentials {
    /// Returns `true` when the entry is new.
    fn record(&self, identity: &Identity, expiry: SystemTime) -> bool;
    fn matches(&self, identity: &Identity, expiry: SystemTime) -> bool;
}
#[derive(Debug, thiserror::Error)]
#[error("<refusal text>")]
pub(crate) struct RejectedCredentialsError;
/// The expiry of a marked identity that is expired (`expiry <= now`), else `None`.
fn marked_expiry_in_the_past(identity: &Identity, rc: &RuntimeComponents) -> Option<SystemTime>;
impl StaleIdentityProbe {
    pub(crate) fn new(inner: SharedIdentityCache, rejected: Arc<RejectedCredentials>) -> Self;
}
// model.rs
pub struct BedrockModel { config, policy, pub(crate) rejected: Arc<RejectedCredentials> }
fn send_converse_stream(client: &Client, rejected: &Arc<RejectedCredentials>, p: PreparedConverse) -> impl Future<..>;
```

- [ ] **Step 1: Write the failing unit tests in `credential_source.rs`.**

  Add a helper `keyed(key: &str, expiry: Option<SystemTime>, marked: bool) -> Identity` that stores `Credentials::new(key, "secret", Some("token".into()), expiry, "test")` as the identity data. Build it with `Identity::builder()` as the present helper does. Change the present calls of `StaleIdentityProbe::new` to pass `Arc::default()`. In each test, "reject" means `probe.invalidate(&id, &rc, &ConfigBag::base())`.

  | Test | Setup | Assertions |
  |---|---|---|
  | `a_rejected_expired_key_is_refused` | inner cache returns `keyed("AKIDA", secs(-1), true)`; reject it; resolve | the error downcasts to `RejectedCredentialsError`; the inner cache got the resolve call |
  | `a_refusal_does_not_set_the_flag` | the first probe records; a second probe with the same record resolves | the error occurs; `served_expired` of the second probe is `false` |
  | `an_unmarked_key_is_not_recorded` | the same with `marked = false` | resolve is `Ok` |
  | `a_valid_key_is_not_recorded` | reject with expiry `secs(1)`, then resolve | resolve is `Ok` |
  | `the_same_key_with_a_new_expiry_is_permitted` | reject `AKIDA` at `secs(-2)`; the cache returns `AKIDA` at `secs(-1)` | resolve is `Ok` |
  | `a_different_key_is_permitted` | reject `AKIDA`; the cache returns `AKIDB` at `secs(-1)` | resolve is `Ok` |
  | `a_second_rejected_key_replaces_the_first` | reject `AKIDA`, then `AKIDB` | `AKIDB` is refused and `AKIDA` is permitted |
  | `an_identity_without_credentials_is_not_recorded` | reject `identity(Some(secs(-1)), true)` | resolve of the same identity is `Ok` |
  | `without_a_time_source_nothing_is_recorded` | `components(false)` for the rejection, `components(true)` for the resolve | resolve is `Ok` |
  | `expiry_equal_to_now_is_expired` | reject a key with expiry `t0()` | resolve is refused |
  | `the_debug_output_has_no_key` | reject `AKIDA` | `format!("{record:?}")` does not contain `AKIDA` |

  `StubCache` gets a counter for resolve calls. `invalidate_reaches_the_inner_cache` stays, and gets a second assertion for a marked expired `keyed` identity.

- [ ] **Step 2: Write the failing unit test in `error.rs`.**

  `a_refusal_gives_its_own_transport_text`: build `SdkError::dispatch_failure(ConnectorError::other(RejectedCredentialsError.into(), None))` and pass it to `map_sdk_http_error`. Assert `ModelError::Transport(t)` with `t == RejectedCredentialsError.to_string()`. Assert also that a `ConnectorError::other("boom".into(), None)` gives a `Transport` text that contains `boom` and not `was not sent`. Add a case where the refusal is one level deeper in the source chain.

- [ ] **Step 3: Change the offline outage tests in `credential_refresh.rs`.**

  - `outage_with_marked_expired_credentials_gives_transport`: 1 `Authorization` header. The text contains `was not sent` and not `AKIDSTALE`. `creds.calls()` stays 2.
  - `outage_after_the_clock_passes_the_expiry_gives_transport`: 2 headers, message `"1 + 1 requests"`.
  - `the_fallback_send_is_probed`: 2 headers, message `"1 + 1 requests"`.
  - Update the module doc comment. Do not change the other tests.

- [ ] **Step 4: Run the tests and see them fail.**

  Run: `cargo test -p paigasus-helikon-providers-bedrock --lib credential`
  Expected: compile errors for the missing types.

- [ ] **Step 5: Implement.**

  - `resolve_cached_identity`: await the inner cache; on `Ok` with `Some(expiry)` from `marked_expiry_in_the_past`, return `Err(RejectedCredentialsError.into())` when the record matches, else set the flag and return the identity.
  - `invalidate`: record when `marked_expiry_in_the_past` gives an expiry and `identity.data::<Credentials>()` is present. When `record` returns `true`, log `tracing::warn!` with the text `Bedrock rejected the expired cached credentials; this handle does not send them again`. Then always call the inner `invalidate`.
  - `RejectedCredentials` has a manual `Debug` that shows only whether an entry is present.
  - `map_sdk_http_error`: for `SdkError::DispatchFailure`, start at `as_connector_error()` and walk `source()`. On `RejectedCredentialsError`, log `tracing::debug!` and return `ModelError::Transport(RejectedCredentialsError.to_string())`.
  - Update the module docs of `credential_source.rs` and `error.rs`, the doc of `BedrockModel` if necessary, and the doc of `send_converse_stream`: the flag is for each send, the record is for the handle.

- [ ] **Step 6: Run the tests and see them pass.**

  Run: `cargo test -p paigasus-helikon-providers-bedrock --lib` and `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings`
  Expected: all pass.

- [ ] **Step 7: Commit** the four source files and the test file: `fix(providers): SMA-948 do not resend an expired bedrock credential after its rejection`

### Task 2: Behavior tests through the real SDK stack

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/credential_refresh.rs`
- Modify: `crates/paigasus-helikon-providers-bedrock/Cargo.toml` (`tokio` dev-dependency: add `"test-util"`)

**Interfaces — Consumes:** the behavior of Task 1; the present helpers `Scripted`, `Switchable`, `marked`, `sdk_loader`, `model_from`, `invoke_once`, `hi`, `at`.

- [ ] **Step 1: Write the tests.** Add a helper `sent_keys(&Switchable) -> Vec<String>` that takes the text between `Credential=` and `/` from each header.

  | Test | Setup | Assertions |
  |---|---|---|
  | `later_calls_and_clones_send_no_request` | script `[STALE expired, outage]`, always `expired_token`; call the model, the model again, then a clone | each gives one `Transport`; `sent_keys == ["AKIDSTALE"]` |
  | `the_default_retry_policy_sends_one_request` | the same script; `RetryingModel::new(model, RetryPolicy::new())`, paused clock | one `Transport`; `sent_keys == ["AKIDSTALE"]` |
  | `the_handle_recovers_with_a_new_key` | script `[STALE, outage, NEW]`, `ManualTimeSource`; first answer `expired_token`, then `ok_200`; call, advance 91 s, call | the second call has no error; `sent_keys == ["AKIDSTALE", "AKIDNEW"]` |
  | `the_documented_policy_bridges_an_outage` | the same script and answers; `RetryPolicy::new().max_attempts(6).base_delay(5 s).max_delay(60 s).jitter(false)`; one call; paused clock | no error; `sent_keys == ["AKIDSTALE", "AKIDNEW"]`; `creds.calls() == 3` |
  | `the_same_key_with_a_new_expiry_stays_refused` | script `[AKIDSTALE expired, AKIDSTALE with FAR_FUTURE_SECS]` | one `Transport` with `was not sent`; 1 request |
  | `a_lazy_cache_with_a_marked_source_stops_after_one_request` | `IdentityCache::lazy().build()`, script repeats the same marked expired key | one `Transport` with `was not sent`; 1 request |
  | `without_sdk_retries_the_second_call_is_refused` | `.retry_config(RetryConfig::disabled())`, script `[STALE, outage]`; two calls | call 1: `Transport` that contains `ExpiredTokenException`; call 2: `Transport` with `was not sent`; 1 request |

  The paused-clock tests use `#[tokio::test(start_paused = true)]` and a `TokioTimeSource { base: SystemTime, start: tokio::time::Instant }` that implements `aws_smithy_async::time::TimeSource` as `base + start.elapsed()`.

- [ ] **Step 2: Run them.** Run: `cargo test -p paigasus-helikon-providers-bedrock --lib credential_refresh`. Expected: pass, in less than a few seconds. A long run means that a test waits in real time; correct it.

- [ ] **Step 3: Mutation checks.** Make each change by hand, run the command of Step 2 together with `credential_source`, record the names of the failed tests, then restore the code with the reverse edit. Each mutation must make at least one test fail:
  1. Check the record before the call to the inner cache (refuse whenever the record has an entry).
  2. Remove the record match, so that nothing is refused.
  3. Remove the marker check from `marked_expiry_in_the_past`.
  4. Give each clone its own record (a manual `Clone` for `BedrockModel`).

  At the end, `git diff` shows only the test file, `Cargo.toml` and, if it changed, `Cargo.lock`.

- [ ] **Step 4: Run fmt and clippy as in Task 1, then commit:** `test(providers): SMA-948 cover the credential outage through the bedrock sdk stack`

### Task 3: Documentation

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md:286-308`
- Modify: `docs/book/src/concepts/model-providers.md:449-471`
- Modify: `crates/paigasus-helikon-providers-bedrock/src/builder.rs` (the `from_env` rustdoc, "BehaviorVersion")
- Modify: `crates/paigasus-helikon-providers-bedrock/CHANGELOG.md` (`[Unreleased]`)

- [ ] **Step 1: README and book, the same content in both.**
  - Add to "Expired token": after Bedrock rejects such a credential, the model handle and its clones do not send it again. They return `Transport` without a request until the credential cache gets a new access key. Reuse the handle or its clones; each separate handle sends one request. Parallel calls can each send one request before the first rejection arrives.
  - Add `.jitter(false)` to the policy example. The waits are 5, 10, 20, 40 and 60 seconds, 135 seconds in total. This bridges an outage that ends within about 75 seconds after the call starts. With jitter, the waits can be too short. Without jitter, parallel callers also retry at the same time after throttling. The policy also applies to throttling, 5xx errors and other `Transport` errors.
  - Replace the bullet with the counts 9, 18, 10 and 19: with behavior version `v2026_12_14`, one call sends 1 request with the rejected credential, for each retry policy. Later calls on the handle send none. A forced tool choice on an Anthropic model can add one request.
- [ ] **Step 2: `from_env` rustdoc.** Add one sentence: after Bedrock rejects such credentials, the handle does not send them again.
- [ ] **Step 3: CHANGELOG.** Under `[Unreleased]`, add `### Fixed` (the handle does not send a rejected expired credential again) and `### Upgrade notes` (1 request in place of up to 9; the new exact error text; the error stays `Transport`; separate handles have separate records).
- [ ] **Step 4: Verify.** Run at the repo root, in parallel: `bash scripts/check-book-sync.sh`; `mdbook build docs/book` (if it is installed; else report that); `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --all-features --no-deps`. For markdownlint, a worktree under `.claude/` lints 0 files with the repo config. Copy the changed README and book page to the scratchpad and lint them there with the rules of `.markdownlint-cli2.jsonc`; confirm that the output says `Linting: 2 files`.
- [ ] **Step 5: Commit:** `docs(providers): SMA-948 document the rejected credentials gate for bedrock`

## Final verification (coordinator)

Run as separate parallel commands: `cargo fmt --all -- --check`; `cargo clippy --workspace --all-features --all-targets -- -D warnings`; `cargo test --workspace --all-features`. The tracing-target lint is in the workspace-lints package, so the workspace test run is necessary.
