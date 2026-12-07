# SMA-907: raise the workspace serde_json requirement to 1.0.157

## Intent

RUSTSEC-2026-0649 ("Deserializing RawValue from Map skips JSON validation")
and RUSTSEC-2026-0650 ("Parsing Value from untrusted input can overflow
stack") affect `serde_json` 1.0.156 and earlier. Both are patched in 1.0.157
(advisory-db `patched = [">= 1.0.157"]`). Our `Cargo.lock` already has
1.0.157, so our CI is green. Our published crates declare `serde_json = "1"`.
A downstream user can thus resolve an affected version under our crates.

After this change, a new release of each crate with a normal `serde_json`
dependency cannot resolve an affected `serde_json`. `runtime-tokio` and the
facade get the floor through `paigasus-helikon-core`. `macros` has
`serde_json` only as a dev-dependency, so its users do not get the floor from
it. The release also tells users about the advisories and what to do.

## Exposure

The exposure is real for the HTTP runtimes:

- The RUSTSEC-2026-0650 stack-overflow path is compiled only with the
  `serde_json` `raw_value` feature.
- `runtime-axum` enables the axum `json` feature, and axum 0.8.9 then enables
  `serde_json/raw_value`. `providers-bedrock` enables `raw_value` directly.
- `runtime-axum` (`handlers/runs.rs`), `runtime-actix` (`handlers/runs.rs`)
  and `runtime-agentcore` (`a2a/rpc.rs`) parse untrusted request bodies into
  types that hold `serde_json::Value`.

A server on our HTTP runtime with an old lockfile is thus plausibly open to a
remote denial of service. The floor does not change an existing lockfile. A
user gets the fix only after `cargo update -p serde_json`, or after an update
of our crates.

`paigasus-helikon-cli` 0.1.65 (release PR #450) was published with a
`Cargo.lock` that has `serde_json` 1.0.157. `cargo install --locked
paigasus-helikon-cli` thus already gets the fix.

## Goals

1. The root `[workspace.dependencies]` entry is `serde_json = "1.0.157"`, with
   a comment that names SMA-907 and both advisories and says "Do not relax to
   \"1\"".
2. Each member inherits the requirement. No crate `Cargo.toml` changes.
3. `Cargo.lock` does not change.
4. A `### Security` entry under `## [Unreleased]` names both advisories in the
   CHANGELOG of each crate in the release set (below), except `runtime-tokio`
   and `macros`.
5. All local gates pass with the exact CI commands.

## Non-goals

- No hand-bumped crate versions. release-plz makes the patch bumps and the
  facade cascade.
- No edit on the bot's release PR. release-plz loses a hand edit there when it
  makes the PR again (`docs/runbooks/release-ascend.md`).
- No yank of earlier releases. A yank does not remove a version from an
  existing lockfile, and the advisory is in a third-party crate.
- No change to other dependency requirements.

## Approaches

- **A (chosen): raise the workspace requirement and add a CHANGELOG notice.**
  One line (plus a comment) in the root `Cargo.toml`, and a `### Security`
  entry in 19 CHANGELOGs. This follows the SMA-763 `sqlx` floor.
- **B: set the requirement in each crate manifest.** This breaks the mandatory
  workspace inheritance and touches 23 manifests (21 under `crates/`, 2 under
  `tests/`). Rejected.
- **C: do nothing and rely on downstream `cargo update`.** Users with an old
  lockfile stay on an affected version without a signal from us. Rejected.

**Cost:** the change releases about 20 of the 21 publishable crates with patch
bumps. This is accepted for a remote denial-of-service advisory.

## Release set

- **18 crates with a normal `serde_json` dependency:** cli, core, evals, mcp,
  providers-anthropic, providers-bedrock, providers-gemini, providers-litellm,
  providers-openai, runtime-actix, runtime-agentcore, runtime-axum,
  runtime-temporal, sessions-postgres, sessions-redis, sessions-sqlite,
  sessions-testkit, tools. Each gets the `### Security` entry.
- **The facade `paigasus-helikon`:** released through the core bump. It gets
  the `### Security` entry, because it is the main install path.
- **`runtime-tokio`:** released through the core bump. No entry.
- **`macros`:** dev-dependency only. A release is possible but not required.

## Design

- Root `Cargo.toml`: `serde_json            = "1.0.157"`, column alignment
  kept. Above it, a comment in the style of the `sqlx` floor:

  ```toml
  # Floor 1.0.157: earlier versions are affected by RUSTSEC-2026-0649 and
  # RUSTSEC-2026-0650. Do not relax to "1" (SMA-907).
  ```

- CHANGELOG entry text (the same in each of the 19 files), in the SMA-763
  style:

  ```markdown
  ### Security

  - Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
  - The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.
  ```

- Commit type: `chore(deps)`, as SMA-763 did. The commit now changes files in
  crate directories, so release-plz adds the commit subject to each of them.
  `chore` puts it under "Other". `fix` would add a second "Fixed" line next to
  the hand-written `### Security` section.
- MSRV: `serde_json` 1.0.157 declares `rust-version = "1.71"`, below our 1.94.
- Not a breaking change. No public API changes, so release-plz gives patch
  bumps, and the cascade guard passes.

## Docs

No book or README change. The change does not change a public API, the install
story or a feature flag. The CHANGELOG notice is the user-facing signal. This
is a conscious decision.

## Verification (exact CI commands)

- `cargo metadata --format-version 1` shows `^1.0.157` for each member with a
  `serde_json` dependency.
- `git diff --exit-code "$(git merge-base origin/main HEAD)" -- Cargo.lock`
  exits 0.
- The diff changes only the root `Cargo.toml`, the 19 CHANGELOGs, this spec
  and the plan.
- `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-features --all-targets -- -D warnings`,
  `cargo test --workspace --all-features`,
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`,
  `cargo deny --all-features check`, `cargo audit --deny warnings`,
  `bash scripts/check-breaking-cascade.sh`.

## After merge

1. Merge the release PR soon after this PR, before unrelated feature PRs, so
   the security release does not wait.
2. Check that the release PR bumps each crate in the release set, and that
   each `### Security` entry moved into the new version section.
3. Watch the release PR CI and the release-gap report.
4. After publication, check that the crates.io API (with a custom User-Agent)
   shows a `^1.0.157` `serde_json` requirement for each released crate with a
   normal dependency.
5. Fallback: if release-plz leaves out a crate, hand-bump it as CLAUDE.md
   says (crate version, `[workspace.dependencies]` pin, CHANGELOG, facade).

## Rollback

A revert in the repo does not change manifests that are already on crates.io.
A rollback needs new releases of all crates in the release set. No rollback is
expected, because the floor only excludes affected versions.
