# SMA-947: a retryable error for an expired token from a refreshable source — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Bedrock's `ExpiredToken` / `ExpiredTokenException` gives `ModelError::Transport` when the SDK sent a cached identity that has the `StaticStabilityEligible` marker and is already expired, and `ModelError::Other` in every other case.

**Architecture:** Each send wraps the client's identity cache in a `pub(crate)` probe (`StaleIdentityProbe`) and installs it with `customize().config_override(Config::builder().identity_cache(probe))`. The probe forwards `resolve_cached_identity` and `invalidate` to the real cache and sets a per-send `Arc<AtomicBool>` when the resolved identity is marked and expired. `classify` reads that flag.

**Tech Stack:** Rust, `aws-sdk-bedrockruntime` 1.161.0, `aws-smithy-runtime-api` 1.23.0, `aws-credential-types` 1.4.0, `aws-smithy-async` 1.3.1 (tests only), tokio.

**Spec:** `docs/superpowers/specs/2026-12-15-sma-947-bedrock-expired-token-retry-design.md`. Its section "Decisions (Sven, Gate 1, 2026-12-15)" is binding.

## Global Constraints

- Crate: `crates/paigasus-helikon-providers-bedrock` (below: `$B`). All new items are `pub(crate)`. No public API change.
- Do not hand-bump any crate version. Do not change `Cargo.lock` package versions.
- Root `Cargo.toml` `[workspace.dependencies]`: `aws-smithy-runtime-api` pin `1.21.0` → `1.23.0`; `aws-credential-types` pin loses `features = ["hardcoded-credentials"]`; add `aws-smithy-async = { version = "1.3.1", default-features = false }`.
- Every `tracing` macro has a `target:`. New target: `"paigasus::bedrock::credentials"`.
- No error text and no log field may contain an access key ID, a secret, a session token or an SDK timing value.
- Commit format `<type>(<scope>): SMA-947 <message>`; scopes `providers`, `docs`, `deps`. Every commit ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Stage explicit paths; never `git add -A`.
- Never run `git checkout`, `git switch`, `git rebase`, `git reset --hard <other ref>`, `git stash`, or `git merge`. Do not move HEAD.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings`.

## Review Focus

1. A time source can be absent from the runtime components. The probe must then not set the flag and must not panic (unit test in Task 1).
2. The flag is sticky across the SDK attempts of one send: attempt 1 can get a valid identity and attempt 3 an expired one (the clock test in Task 3).
3. The `Transport` text must not leak the access key ID (assertion in the Task 3 outage test).
4. Two sends must not share a flag: the forced-choice fallback makes a second send in one invoke (fallback test in Task 3).
5. The wrapper must keep the cache shared and forward `invalidate`; otherwise refresh breaks with no error (shared-cache test and `rejected_credentials_are_replaced_on_retry` in Task 3, plus mutation check (b)).

## Ruling on `Cargo.lock`

The spec says `Cargo.lock` does not change. A new dev-dependency (`aws-smithy-async`) adds one name to the `dependencies` list of the `paigasus-helikon-providers-bedrock` entry in `Cargo.lock`. That is the only permitted lock change. No `[[package]]` version may change. Each task that touches `Cargo.toml` verifies this with `git diff Cargo.lock`.

---

### Task 1: Dependencies and the `StaleIdentityProbe` module

**Files:**
- Modify: `Cargo.toml` (root, `[workspace.dependencies]`, lines 190 and 193; add `aws-smithy-async`)
- Modify: `$B/Cargo.toml`
- Create: `$B/src/credential_source.rs`
- Modify: `$B/src/lib.rs` (add `mod credential_source;` in alphabetical order)

**Interfaces:**
- Produces, in `crate::credential_source`:
  - `pub(crate) struct StaleIdentityProbe { inner: SharedIdentityCache, served_expired: Arc<AtomicBool> }`, `#[derive(Debug)]`.
  - `pub(crate) fn new(inner: SharedIdentityCache) -> Self`
  - `pub(crate) fn served_expired(&self) -> Arc<AtomicBool>` (a clone of the flag handle).
  - `impl ResolveCachedIdentity for StaleIdentityProbe`, overriding `resolve_cached_identity` and `invalidate` only.

- [ ] **Step 1: Dependencies.** Root `Cargo.toml`: apply the three edits from Global Constraints. `$B/Cargo.toml`: move `aws-credential-types = { workspace = true }` from `[dev-dependencies]` to `[dependencies]`. Add to `[dev-dependencies]`: `aws-smithy-async = { workspace = true, features = ["test-util"] }` and `aws-smithy-runtime-api = { workspace = true, features = ["test-util"] }`.

- [ ] **Step 2: Verify the dependency change.**

Run: `cargo build -p paigasus-helikon-providers-bedrock && git diff --stat Cargo.lock && git diff Cargo.lock`
Expected: builds. The lock diff is empty, or it only adds `"aws-smithy-async",` to the Bedrock package's `dependencies` list. Also run `grep -rn from_keys crates/` and expect no output.

- [ ] **Step 3: Write the failing unit tests** in `credential_source.rs` `#[cfg(test)] mod tests`. Use a stub inner cache (a struct that implements `ResolveCachedIdentity`, returns a configured `Result<Identity, _>`, and counts `invalidate` calls in an `Arc<AtomicUsize>`), wrapped in `SharedIdentityCache::new`. Build components with `RuntimeComponentsBuilder::for_tests().with_time_source(Some(ManualTimeSource::new(T0)))` and the identity resolver the builder needs; pass `ConfigBag::base()`. Build identities with `Identity::builder()` (or `Identity::new`) and `.property(StaticStabilityEligible::default())` for the marked cases. `T0 = UNIX_EPOCH + 1_000_000 s`.

  - `marked_and_expired_sets_the_flag`: expiry `T0 - 1 s`, marked → flag `true`, and the returned identity's expiry equals the stub's.
  - `unmarked_and_expired_does_not_set_the_flag`: expiry `T0 - 1 s`, no marker → `false`.
  - `marked_and_valid_does_not_set_the_flag`: expiry `T0 + 1 s`, marked → `false`.
  - `marked_without_expiry_does_not_set_the_flag` → `false`.
  - `without_a_time_source_the_flag_stays_unset`: no time source in the components (`with_time_source(None::<SharedTimeSource>)`), marked, expiry `T0 - 1 s` → `false`, no panic.
  - `an_inner_error_passes_through`: the stub returns `Err("boom".into())` → the probe returns `Err` whose `to_string()` is `"boom"`; flag `false`.
  - `invalidate_reaches_the_inner_cache`: one `probe.invalidate(..)` call → the stub counter is `1`.
  - `the_flag_stays_set`: one resolve with a marked expired identity, then one with a valid identity (stub returns a sequence) → flag still `true`.

- [ ] **Step 4: Run the tests to see them fail.**

Run: `cargo test -p paigasus-helikon-providers-bedrock credential_source`
Expected: compile error, `StaleIdentityProbe` is not defined.

- [ ] **Step 5: Implement `StaleIdentityProbe`.** `resolve_cached_identity` returns `IdentityFuture::new(async move { .. })`: await `self.inner.resolve_cached_identity(resolver, runtime_components, config_bag)`; on `Ok(identity)`, if `identity.property::<StaticStabilityEligible>().is_some()`, and `identity.expiration()` is `Some(e)`, and `runtime_components.time_source()` is `Some(ts)` with `e < ts.now()`, store `true` (`Ordering::SeqCst`). Return the inner result unchanged. `invalidate` calls `self.inner.invalidate(rejected, runtime_components, cfg)`. Do not override `validate_*`. Add these comments at the impl:
  - The `validate_*` methods keep the defaults because `SharedIdentityCache` forwards them only through the sealed `ValidateConfig`; the client components hold the real cache, so `Client::from_conf` validates it (spec fact 5).
  - "Check this impl against `ResolveCachedIdentity` at each minor bump of `aws-smithy-runtime-api`: a new default method is not forwarded, and no test can see that."
  - Module doc (`//!`): what the probe detects and why (spec facts 1 and 2), in at most 8 lines.

- [ ] **Step 6: Run the tests to see them pass.**

Run: `cargo test -p paigasus-helikon-providers-bedrock credential_source`
Expected: 8 passed. A `dead_code` warning for `new` / `served_expired` is acceptable until Task 3; do not add `#[allow]`. If clippy `-D warnings` blocks the commit, add `#[cfg_attr(not(test), allow(dead_code))]` on the two methods and remove it in Task 3.

- [ ] **Step 7: Commit.**

```bash
git add Cargo.toml Cargo.lock crates/paigasus-helikon-providers-bedrock/Cargo.toml \
  crates/paigasus-helikon-providers-bedrock/src/credential_source.rs \
  crates/paigasus-helikon-providers-bedrock/src/lib.rs
git commit -m "fix(providers): SMA-947 add a probe that sees a stale marked identity" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 2: The `served_expired` input in `error.rs`

**Files:**
- Modify: `$B/src/error.rs` (`classify` lines 32-82, `map_sdk_http_error` 205-227, `send_failure` 234-250, `map_stream_error` 134-170, tests)

**Interfaces:**
- Produces:
  - `pub(crate) fn classify(code: Option<&str>, status: Option<u16>, message: &str, retry_after_ms: Option<u64>, served_expired: bool) -> ModelError`
  - `pub(crate) fn map_sdk_http_error<E>(err: SdkError<E, Response>, served_expired: bool) -> ModelError`
  - `pub(crate) fn send_failure<E>(err: SdkError<E, Response>, served_expired: bool) -> SendFailure`
  - `map_stream_error` keeps its signature and passes `false`.

- [ ] **Step 1: Write the failing tests** in `error.rs` tests:
  - `expired_token_with_a_served_expired_identity_is_transport`: for each code in `["ExpiredToken", "ExpiredTokenException"]`, `classify(Some(code), Some(403), "The security token included in the request is expired", None, true)` matches `ModelError::Transport(t)` with `t.contains(code)` and `t.contains("cached credentials")`.
  - `expired_token_without_the_flag_stays_other`: same codes, flag `false` → `ModelError::Other(e)` with `e.to_string().contains(code)`.
  - `the_flag_changes_no_other_code`: `classify(Some("AccessDeniedException"), Some(403), "x", None, true)` → `Refused`; `classify(None, None, "x", None, true)` → `Other`.
  - `send_failure_passes_the_flag`: `send_failure(service_error("ExpiredTokenException", "expired", 403), true).error` is `Transport`; with `false` it is `Other`. Use the existing `service_error` helper.

- [ ] **Step 2: Run them to see them fail.**

Run: `cargo test -p paigasus-helikon-providers-bedrock error::`
Expected: compile error (wrong argument count).

- [ ] **Step 3: Implement.** Add the arm before the catch-all:
  `Some("ExpiredToken" | "ExpiredTokenException") if served_expired => ModelError::Transport(format!("bedrock {code}: the SDK sent cached credentials that expired after a failed refresh of their source"))`, with `code` the matched value. Add two rows to the `classify` doc table: the code with the flag → `Transport`; without → `Other`. Thread the flag through `map_sdk_http_error` and `send_failure`. In `map_sdk_http_error`, for a `ServiceError` whose code is one of the two, add `tracing::debug!(target: "paigasus::bedrock::credentials", code, served_expired, "bedrock expired token")`. In `map_stream_error`, pass `false` with a one-line comment: the 403 arrives before the stream starts (spec fact 7). Update every existing call site in the tests (append `, false`). In the module doc, add one sentence on the new input.

- [ ] **Step 4: Run the tests.**

Run: `cargo test -p paigasus-helikon-providers-bedrock`
Expected: all pass. `model.rs` must still compile: in this task change its call to `send_failure(e, false)` only, so that Task 3 owns the real wiring.

- [ ] **Step 5: Commit** `$B/src/error.rs` and `$B/src/model.rs` with `fix(providers): SMA-947 map an expired token from a stale marked identity to transport`.

---

### Task 3: The per-send probe in `model.rs` and the offline tests

**Files:**
- Modify: `$B/src/model.rs` (`send_converse_stream`, lines 49-73)
- Modify: `$B/src/credential_source.rs` (remove any temporary `allow(dead_code)`)
- Test: `$B/src/credential_refresh.rs`

**Interfaces:**
- Consumes: `StaleIdentityProbe::{new, served_expired}` (Task 1), `send_failure(err, served_expired: bool)` (Task 2).

- [ ] **Step 1: Test support in `credential_refresh.rs`.**
  - `struct Switchable { seen: Arc<Mutex<Vec<String>>>, answers: Arc<Mutex<VecDeque<Response>>>, fallback: fn() -> Response }` implementing `HttpConnector`: it records the `Authorization` header and pops the next answer, or uses `fallback` when the queue is empty. Optional `on_call: Option<Arc<dyn Fn(usize) + Send + Sync>>` hook, for the clock tests.
  - A test provider `Scripted` that returns a queue of `Result<Credentials, CredentialsError>` and counts calls (`Arc<AtomicUsize>`), with the last item repeated. Helper `marked(key: &str, expiry: Option<SystemTime>) -> Credentials` that calls `Credentials::set_property(StaticStabilityEligible::default())`.
  - `async fn model_from(sdk: &SdkConfig) -> BedrockModel` and `async fn invoke_once(model: &BedrockModel, req: ModelRequest) -> Vec<Result<ModelEvent, ModelError>>`, so one model serves several invokes. Keep `run(..)` for the two existing tests.
  - `ok_200()` returns an empty-body 200, as `RejectFirst` does now.

- [ ] **Step 2: Write the failing tests.**
  - `outage_with_marked_expired_credentials_gives_transport`: `Scripted` gives `marked("AKIDSTALE", Some(UNIX_EPOCH + 1 s))` first, then `CredentialsError::provider_timed_out(..)` (or `provider_error`). Every Bedrock answer is `expired_token()`. Assert: `events` is `[Err(ModelError::Transport(t))]`; `t` contains `"ExpiredTokenException"` and does not contain `"AKIDSTALE"`; 3 Bedrock requests, each with `Credential=AKIDSTALE/`; the provider was called exactly 2 times (1 success + 1 failure).
  - `outage_after_the_clock_passes_the_expiry_gives_transport`: `ManualTimeSource` at `T0`, set with `aws_config::defaults(..).time_source(ts.clone())`. `Scripted` gives `marked("AKIDOK", Some(T0 + 1 h))`, then errors. Invoke 1 → 200, no error item. Advance the clock to `T0 + 2 h`. Switch Bedrock to `expired_token()`. Invoke 2 → `[Err(Transport(_))]`.
  - `expired_unmarked_credentials_fail_before_the_send`: `Scripted` gives unmarked `Credentials::new("AKIDOLD", "s", None, Some(UNIX_EPOCH + 1 s), "t")`. Assert `[Err(ModelError::Transport(_))]` and 0 Bedrock requests.
  - `lazy_cache_with_unmarked_stale_keys_stays_other`: like the previous, but `aws_config::defaults(..).identity_cache(IdentityCache::lazy().build())`; all answers `expired_token()`. Assert `[Err(ModelError::Other(e))]` with `e` containing `"ExpiredTokenException"`, and at least 1 Bedrock request.
  - `a_client_without_an_identity_cache_stays_other`: build `aws_sdk_bedrockruntime::Config::builder().behavior_version(pinned_behavior_version()).region(..).credentials_provider(Scripted(marked expired, then errors)).http_client(..).build()`, then `Client::from_conf`, then `BedrockModel::converse(..).client(client).build()`. All answers `expired_token()`. Assert `[Err(ModelError::Other(_))]`.
  - `the_cache_stays_shared_through_the_probe`: `Scripted` gives `marked("AKIDOK", Some(far future))`; answers 200; two invokes on one model → the provider was called exactly 1 time, 2 Bedrock requests.
  - `the_fallback_send_has_its_own_flag`: a model id for which `ForcedChoicePolicy::new(id, ModelFamily::Anthropic, false).path()` is `ForcedTool` (see `policy.rs` tests); a request with one tool and `ToolChoice::Required`. A `ManualTimeSource` at `T0`; `Scripted` gives `marked("AKIDOK", Some(T0 + 1 h))`, then errors. Answer 1: 400 with `x-amzn-errortype: ValidationException` and body message `doesn't support the toolConfig.toolChoice.`; the `on_call` hook advances the clock to `T0 + 2 h` after call 1. Later answers: `expired_token()`. Assert `[Err(ModelError::Transport(_))]` and that the first request had no expired identity (the error came from the second send).
  - Keep `rejected_credentials_are_replaced_on_retry` and `the_same_rejected_key_stops_after_three_requests` unchanged; they now run through the probe.

- [ ] **Step 3: Run the tests to see them fail.**

Run: `cargo test -p paigasus-helikon-providers-bedrock credential_refresh`
Expected: the three outage tests (no clock, clock, fallback) fail with `Other` in place of `Transport`. The other tests pass. If a test fails for another reason, fix the test, not the expectation.

- [ ] **Step 4: Wire the probe in `send_converse_stream`.** Before the `async move`: `let probe = client.config().identity_cache().map(StaleIdentityProbe::new);` and `let flag = probe.as_ref().map(StaleIdentityProbe::served_expired);`. With a probe: `fluent.customize().config_override(aws_sdk_bedrockruntime::Config::builder().identity_cache(probe)).send().await`. Without: `tracing::debug!(target: "paigasus::bedrock::credentials", "the client config has no identity cache; stale credential detection is off")` and `fluent.send().await`. Map the error with `send_failure(e, flag.is_some_and(|f| f.load(Ordering::SeqCst)))`. The closure in `invoke` calls `send_converse_stream` once per send, so the fallback send gets its own probe; add a one-line comment that says so.

- [ ] **Step 5: Run the tests.**

Run: `cargo test -p paigasus-helikon-providers-bedrock`
Expected: all pass.

- [ ] **Step 6: Mutation checks.** Before each mutation, save a copy of the file. Apply the mutation alone, run the named test, and record the result. Then restore the saved copy. The diff of that file must equal the diff before the mutation. Do not use `git checkout`:
  - (a) Send without `config_override` (always the `else` path) → the 3 outage tests fail.
  - (b) Make the probe's `invalidate` a no-op → `rejected_credentials_are_replaced_on_retry` fails.
  - (c) Remove the marker check in the probe → `lazy_cache_with_unmarked_stale_keys_stays_other` fails.

  Write the three results (test names and FAIL/ok lines) to `/private/tmp/claude-501/s/174051367200/scratchpad/sma-947-mutations.txt` for the PR body. If a mutation does not make its test fail, stop and report; do not change the test to force a failure without telling the coordinator.

- [ ] **Step 7: Full crate gates.**

Run: `cargo fmt --all && cargo clippy --workspace --all-features --all-targets -- -D warnings && cargo test -p paigasus-helikon-providers-bedrock && cargo test -p paigasus-helikon-workspace-lints`
Expected: all green.

- [ ] **Step 8: Commit** `$B/src/model.rs`, `$B/src/credential_source.rs`, `$B/src/credential_refresh.rs` with `fix(providers): SMA-947 install the stale identity probe on each send`.

---

### Task 4: Docs and CHANGELOG

**Files:**
- Modify: `$B/README.md` (section "Credentials and TLS", the bullet that starts "During an outage of the credential source", line 284)
- Modify: `$B/src/builder.rs` (`from_env` rustdoc, section "BehaviorVersion", lines 524-536)
- Modify: `docs/book/src/concepts/model-providers.md` (Bedrock "Credentials and TLS", the matching bullet near line 436)
- Modify: `$B/CHANGELOG.md` (`[Unreleased]`)

All text is ASD-STE100 Simplified Technical English: short sentences, active voice, approved words.

- [ ] **Step 1: README and book.** Replace the "During an outage" bullet in both files with text that says:
  - When the SDK sends refreshable credentials that are already expired (after a failed refresh, or because the source gave expired credentials), Bedrock's `ExpiredToken*` gives `ModelError::Transport`, and `RetryingModel` retries it. This was the result before `v2026_12_14`. It now applies to IMDS too.
  - Static keys, environment variables and `credential_process` still give `Other`.
  - A client from `aws_sdk_bedrockruntime::Config::builder()` or from a hand-built `SdkConfig` without an identity cache does not get this detection; the error stays `Other`. The fix: set the cache on the config builder, `.identity_cache(aws_runtime::static_stability::StaticStabilityCache::builder().build())` (this needs the `aws-runtime` crate; it is the cache that `aws-config` 1.15.0 sets for `v2026_12_14`, `aws-config` `lib.rs:1065`). Do not show `IdentityCache::lazy()` or `no_cache()`; the existing bullet warns against them for IMDS.
  - The default `RetryPolicy` waits at most about 1.5 seconds in total. The cache does not call the source again for 60 to 90 seconds. To bridge such an outage, use a longer policy. Example (`rust,ignore` fence):

    ```rust,ignore
    let policy = RetryPolicy::new()
        .max_attempts(6)
        .base_delay(Duration::from_secs(5))
        .max_delay(Duration::from_secs(60));
    let model = RetryingModel::new(model, policy);
    ```

    State that with jitter on, the waits are random up to 5, 10, 20, 40 and 60 seconds, and that the policy also applies to throttling, 5xx errors and other `Transport` errors.
  - With the defaults, one call can send up to 9 Bedrock requests during such an outage (3 `RetryingModel` attempts × 3 SDK attempts). Bedrock does not bill tokens for a 403 response.
  Keep the sentence "The new error can continue for up to about 90 seconds after the source is available again" in a corrected form: the `Transport` error can continue for that time.

- [ ] **Step 2: `from_env` rustdoc.** Add 3-5 sentences after "only if the source gives them.": the `Transport` mapping, the static-key `Other` case, and a pointer to the crate README for the retry policy. No code fence.

- [ ] **Step 3: CHANGELOG.** In `[Unreleased]`:
  - Add under `### Fixed`: "`ExpiredToken` or `ExpiredTokenException` gives `Transport` again when the SDK sent refreshable credentials that were already expired. `RetryingModel` retries it."
  - Change the existing upgrade note that begins "When a refresh fails for a temporary reason" so that it no longer says the provider returns `Other`: it now returns `Transport`, also for IMDS.
  - Add under `### Upgrade notes`: this error changes from `Other` to `Transport`; `RetryingModel` now sends more requests in this case (up to 9 with the defaults); a longer `RetryPolicy` is needed to bridge the 60 to 90 second backoff; `aws-credential-types` is now a normal dependency; the minimum `aws-smithy-runtime-api` is 1.23.0.

- [ ] **Step 4: Verify.**

Run: `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --no-deps && mdbook build docs/book`
Expected: both clean. Then lint the changed markdown through the clone: copy the three `.md` files into `/private/tmp/claude-501/s/174051367200/scratchpad/mdlint-clone` at the same relative paths and run `npx markdownlint-cli2 <the three paths>` there. Expected: "Linting: 3 file(s)" and "Summary: 0 error(s)".

- [ ] **Step 5: Commit** the four files with `docs(providers): SMA-947 document the expired token mapping and a longer retry policy`.

---

## Self-review notes

- Spec coverage: design items 1-6 → Tasks 1-4; tests section → Tasks 1-3; mutation checks → Task 3 Step 6; acceptance "no new public item" → all items `pub(crate)`; "`hardcoded-credentials` does not reach downstream users" → Task 1 Step 1.
- The spec lists three mutation checks and its acceptance criteria say "both"; the plan runs all three.
