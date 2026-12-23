# SMA-849: raise the MSRV to 1.95 and make CI verify it

Date: 2026-12-23. Size: small change.

## Intent

The workspace declares `rust-version = "1.94"`. A user on that version cannot
build four of the published crates. The declared value must be true, and CI must
fail when it becomes false again.

## Findings

Measured on `ea3eac76` with the committed `Cargo.lock`.

| Command: `cargo check --workspace --all-features --locked` | Result |
|---|---|
| rustc 1.94.0 | fails: 22 AWS SDK crates need 1.94.1, three crates need 1.95 |
| rustc 1.94.1 | fails: `parking_lot` 0.13.0, `parking_lot_core` 0.10.0 and `lock_api` 0.5.0 need 1.95 |
| rustc 1.95.0 | passes |

- The issue names `aws-config` and 1.94.1. That was the floor on 2026-12-10.
  The release PR #512 then updated `tokio` to 1.55.0. Its `parking_lot` feature
  needs `parking_lot` ^0.13.0. The floor is now 1.95.
- One `cargo check -p <crate> --all-features --locked` for each crate gives this
  result. On 1.94.0, `providers-bedrock` (1.94.1), `runtime-actix` (1.95),
  `runtime-temporal` (1.95) and the facade (both) fail. The other 17 crates pass.
- On 1.95.0, `cargo test --workspace --all-features --locked -- --skip trybuild_ui`
  passes on macOS arm64. With `rust-version = "1.95"`, clippy 1.100.0 passes with
  `-D warnings`.

CI did not find this, for two reasons:

1. **The `test (…, 1.94)` legs run stable.** `dtolnay/rust-toolchain` installs
   1.94 and calls `rustup default`. The file `rust-toolchain.toml` has
   `channel = "stable"`, and it overrides the default. The log of run
   51324817001 says: "the toolchain 'stable-x86_64-unknown-linux-gnu' is
   currently in use (overridden by '…/rust-toolchain.toml')".
2. **`msrv.yml` checks `paigasus-helikon-core` only.** The documents say that
   one crate is enough because each member inherits `rust-version`. The members
   inherit the same declaration, but they have different dependencies.

## Goals

1. The workspace declares the version that cargo demands: `1.95`.
2. The MSRV legs of `test` compile and run on 1.95.
3. `msrv / verify` checks each workspace member with all features on exactly the
   declared version.
4. The documents state the true rule and the true reason.

## Non-goals

- No new required check. The 1.95 legs and `msrv / verify` stay signals.
- No dependency change and no `Cargo.lock` change.
- No change to `rust-toolchain.toml`. Local development stays on stable.
- No change of `resolver = "2"`.
- No use of new 1.95 language or library features.

## Approaches

**A. One workspace MSRV of 1.95 (selected).** It obeys the rule in CLAUDE.md and
in the issue: raise the value to what cargo demands. It costs the users of the 17
other crates one minor Rust version, although those crates build on 1.94.0.

**B. A separate `rust-version` for each crate.** It is more exact. It breaks the
mandatory workspace inheritance, and it needs one CI check for each value.

**C. Stay on 1.94 or 1.94.1 and hold `tokio` at 1.54.x in the lock file.** The
rule forbids it. It also does not help library users, because their own lock file
decides. The next `cargo update` of release-plz removes it.

## Design

### 1. Declaration

Root `Cargo.toml`: `rust-version = "1.95"`. The members inherit it.

### 2. `ci.yml`, job `test`

- The matrix value `"1.94"` becomes `"1.95"`. The `if:` of the macOS cache step
  and the comments that name the leg change with it.
- A new step after the `rust-cache` step selects the matrix toolchain. It uses
  `shell: bash`, because the job also runs on Windows:
  1. It writes `RUSTUP_TOOLCHAIN=<matrix.toolchain>` to `GITHUB_ENV`. This
     variable has priority over `rust-toolchain.toml`, and each later cargo step
     gets it.
  2. The next step prints `rustc --version`. On a leg that is not `stable`, it
     fails if the version does not start with the matrix value, or if the matrix
     value is not equal to `rust-version` in the root `Cargo.toml`. This stops a
     silent return of the defect, and it stops a bump of only one of the two
     values.
- The step must come after `rust-cache`. That action hashes each `RUST*`
  variable into its key. A job-level `env:` is also not permitted:
  `scripts/check-cargo-profile-env-sync.sh` rejects it.
- The cache budget does not get a new entry. The two cached MSRV legs already
  have their own entries, and the new entries replace them.

### 3. `msrv.yml`

The command becomes:

```bash
cargo msrv --path crates/paigasus-helikon-core verify -- \
  cargo check --workspace --all-features --locked
```

`--path` supplies the declared version. The command after `--` is the check, and
cargo-msrv runs it on exactly that version (1.95.0). cargo-msrv 0.19.6 was tested
in both directions: it exits 1 on the current tree and 0 with 1.95.

The `rust-cache` step gets `cache-targets: "false"`. The repository uses 9.6 GiB
of the 10 GiB cache limit, and a target directory for the full workspace does not
fit. The job then compiles without a target cache on each run.

### 4. Docker image

`crates/paigasus-helikon-runtime-agentcore/docker/Dockerfile` and its comment
change to `rust:1.95-alpine`. The tag exists for amd64 and arm64. The crate README
and `docs/runbooks/agentcore-image-check.md` name the tag and change with it.

### 5. Documents

- `README.md`: the MSRV badge.
- `CONTRIBUTING.md` → "MSRV": the value, and the text about the two checks. The
  sentence "verifying one representative crate is sufficient" is false. Replace it.
- `CLAUDE.md`: the MSRV bullet (value and reason), the `cargo msrv` bullet (same
  false claim), and the names of the matrix legs.
- `docs/runbooks/ci-architecture.md`: the names of the legs, and a short section
  about the override by `rust-toolchain.toml`.
- Comments in source files that report a dated observation on a `1.94` leg do not
  change. They are history. Those observations came from a leg that ran stable;
  the new runbook section says so.
- The mdBook does not name the MSRV. It needs no change.

### 6. Changelog and release

The crates `providers-bedrock`, `runtime-actix`, `runtime-temporal` and the facade
get a hand-written note under `## [Unreleased]`: the MSRV is now 1.95, and the
dependency that causes it. These are the crates whose published declaration is
false. The change to each `CHANGELOG.md` also makes release-plz release them. No
version is bumped by hand. An MSRV raise is a patch bump here, as for the earlier
raises on 0.x crates that release-plz made.

The PR type is `fix`, with the scope `workspace`.

## Verification

- `cargo check --workspace --all-features --locked` on 1.95.0.
- `cargo msrv … verify -- …` with the exact command from `msrv.yml`.
- The full gate list in CLAUDE.md, which includes
  `check-cargo-profile-env-sync.sh` and `markdownlint-cli2`.
- On the PR: the log of each `test (…, 1.95)` leg must show rustc 1.95.x in the
  new step. The conclusion of the job is not sufficient evidence.
- The assertion step is tested locally with a wrong toolchain and with a wrong
  `rust-version`. It must fail on both.

## Risks

- The Linux and Windows legs run on the true MSRV for the first time. They can
  show a failure that macOS does not show. Correct such a failure in this PR.
- A later `cargo update` can raise the floor again. The release PR then shows a
  red `msrv / verify`. This is the purpose of the check, but the check does not
  block the merge.
