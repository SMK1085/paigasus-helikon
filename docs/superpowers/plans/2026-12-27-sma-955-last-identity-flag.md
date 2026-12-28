# SMA-955: last-identity flag implementation plan

**Goal:** an expired static key that follows a stale refreshable key in one send gives `ModelError::Other`.
**Approach:** `StaleIdentityProbe` writes `true` or `false` at each successful resolve (approach A).
**Spec:** `docs/superpowers/specs/2026-12-27-sma-955-last-identity-flag-design.md`
**Execution:** inline with `superpowers:executing-plans`, then one fresh Opus review. The code change is one store in one file.
**Paths:** `$B` is `crates/paigasus-helikon-providers-bedrock`.

**Constraints**
- Do not change the public API, `classify` logic, `RejectedCredentials` or any version number.
- Do not change a present test other than `the_flag_stays_set`.

## Task 1: Tests and fix

- [ ] Copy this plan to `docs/superpowers/plans/2026-12-27-sma-955-last-identity-flag.md` and commit it as `docs(plan)`.
- [ ] `$B/src/credential_source.rs`: replace `the_flag_stays_set` with `a_later_identity_clears_the_flag`. Loop over `(Some(secs(-1)), false)`, `(None, false)` and `(Some(secs(1)), true)`. Use a new probe for each case. Assert `true` after the marked expired identity and `false` after the second one.
- [ ] Same file: add the guard `a_later_stale_identity_sets_the_flag` (unmarked without expiry, then marked expired; assert `false`, then `true`).
- [ ] `$B/src/credential_refresh.rs`: add `a_static_key_after_a_stale_key_stays_other`. Default cache, script `[marked("AKIDSTALE", Some(at(1))), unmarked "AKIDSTATIC" without expiry]`, connector `Switchable::new(expired_token)`.
- [ ] Same file: add `an_expired_static_key_after_a_stale_key_stays_other`. Same script, but with `IdentityCache::lazy()` and expiry `Some(at(1))` on the static key. This is the acceptance criterion.
- [ ] Both offline tests assert one `Other` event that contains `ExpiredTokenException`, and `sent_keys` equal to `["AKIDSTALE", "AKIDSTATIC", "AKIDSTATIC"]`.
- [ ] Run `cargo test -p paigasus-helikon-providers-bedrock credential_`. Expected: the clear test and both offline tests fail; the guard passes. If an offline test passes, stop and correct the spec.
- [ ] Fix `resolve_cached_identity`: keep the refusal check first, then store `expiry.is_some()` for each `Ok` identity. A refusal or an inner error does not write the flag.
- [ ] Update the docs of the `credential_source.rs` module, `served_expired()`, the `error.rs` module and `send_converse_stream`: the flag describes the last identity.
- [ ] Run the same command. Expected: all pass.
- [ ] Mutation check: store only `true` (the old behavior), then clear only for unmarked identities (approach B). Each must fail at least one test. Restore the code.
- [ ] Commit: `fix(providers): SMA-955 let the last identity decide the expired token result`.

## Task 2: Public docs

- [ ] Add "The credentials of the last request of the SDK decide the result." to `$B/README.md:286`, `docs/book/src/concepts/model-providers.md:491` and the `from_env` rustdoc (`$B/src/builder.rs:543`). Put it after the sentence that says `RetryingModel` retries the error.
- [ ] `$B/CHANGELOG.md`, `[Unreleased]`: add "Fixed" and "Upgrade notes". Name both sequences that change from `Transport` to `Other`: stale key then static key, and stale key then new valid refreshable key.
- [ ] Run `mdbook build docs/book`, `npx markdownlint-cli2` and `bash scripts/check-book-sync.sh`. If `node_modules` is missing, run `npm ci` first.
- [ ] Commit: `docs(providers): SMA-955 describe the last-identity rule`.

## Task 3: Gates, review and PR

- [ ] Run fmt, clippy, the workspace tests (all features) and the docs build with `-D warnings`, as in `CLAUDE.md`.
- [ ] Get one fresh Opus review of the branch against `main`, not only against the spec.
- [ ] Run the local CodeRabbit review (maximum 2 passes).
- [ ] Push and open the PR: `fix(providers): SMA-955 let the last identity decide the expired token result`. State the behavior change, the mutation results, and that live tests cannot produce this case.
- [ ] Run the CodeRabbit loop (maximum 5 rounds), then stop at Gate 2. You decide on the merge.

## Review focus

- Stale key, then refusal by the probe: stays `Transport`. Present SMA-948 tests cover it.
- Stale key with SDK retries off: stays `Transport`. `without_sdk_retries_the_second_call_is_refused` covers it.
- The fallback send: has its own probe (`send_converse_stream` makes one for each call). After this change, `the_fallback_send_has_its_own_flag` also passes with a shared flag, so it is not proof.
