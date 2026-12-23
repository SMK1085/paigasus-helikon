# SMA-849: raise the MSRV to 1.95 and make CI verify it

Date: 2026-12-23. Size: small change.

## Intent

The workspace declares `rust-version = "1.94"`. A user on that version cannot
build four of the published crates with the committed lock file. The declared value
must be true, and CI must block a merge when it becomes false again.

## Findings

Measured on `ea3eac76` with the committed `Cargo.lock`.

| Command: `cargo check --workspace --all-features --locked` | Result |
| --- | --- |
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

- The manifests alone demand 1.94.1 (AWS SDK). Only the lock file demands 1.95:
  `tokio` 1.54.2 uses `parking_lot` 0.12, and our manifests accept it.
- The channel `1.94` installs the highest patch version, 1.94.1. `cargo msrv`
  used exactly 1.94.0. A correct `1.94` leg thus cannot show a dependency that
  needs 1.94.1. Only `msrv / verify` can.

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
5. `msrv / verify` is a required status check (Sven's decision at the spec gate).

## Non-goals

- The `test (…, 1.95)` legs do not become required checks. They stay signals.
- No dependency change and no `Cargo.lock` change.
- No change to `rust-toolchain.toml`. Local development stays on stable.
- No change of `resolver = "2"`. See approach D.
- No use of new 1.95 language or library features.

## Approaches

**A. One workspace MSRV of 1.95 (selected).** It obeys the rule in CLAUDE.md and
in the issue: raise the value to what cargo demands. It costs the users of the 17
other crates one minor Rust version, although those crates build on 1.94.0. It
also stops a user on 1.94.1 who holds an older `tokio` in their own lock file.

**B. A separate `rust-version` for each crate.** It is more exact. It breaks the
mandatory workspace inheritance, and it needs one CI check for each value.

**C. Stay on 1.94 or 1.94.1 and hold `tokio` at 1.54.x in the lock file.** The
rule forbids it. The next `cargo update` of release-plz removes it.

**D. The MSRV-aware resolver (`incompatible-rust-versions = "fallback"`).** With
it, the `cargo update` of release-plz selects versions that support the declared
MSRV, so the floor does not move without a decision. It also holds dependencies
back without a message, which can include a security fix. That is against the rule
to raise the MSRV and not to hold a dependency. Rejected for this issue.

## Design

### 1. Declaration

Root `Cargo.toml`: `rust-version = "1.95"`. The members inherit it.

### 2. `ci.yml`, job `test`

- The matrix value `"1.94"` becomes `"1.95"`. The `if:` of the macOS cache step
  and the comments that name the leg change with it.
- Two new steps after the `rust-cache` step run on the MSRV legs only
  (`if: matrix.toolchain != 'stable'`), with `shell: bash` for Windows. The
  required `stable` legs do not change.
  1. The first step writes `RUSTUP_TOOLCHAIN=<matrix.toolchain>` to `GITHUB_ENV`.
     This variable has priority over `rust-toolchain.toml`, and each later cargo
     step gets it.
  2. The second step prints `rustc --version`. It fails if the version does not
     match `rustc <value>.*` or `rustc <value> *`. The dot or the space stops a
     match of `1.9` with `1.95`.
- A job-level `env:` is not permitted: `check-cargo-profile-env-sync.sh` rejects it.
- The cache key of the MSRV leg stays different from the key of the stable leg.
  At the pinned commit, `getRustVersions` in `src/config.ts` of rust-cache hashes
  the version of each toolchain in `rustup toolchain list`, not only the active one.
- The two cached MSRV legs get new keys. The old Linux and Windows entries
  (0.85 and 0.86 GiB) stay until eviction. After the merge, delete these two
  entries, with Sven's approval.

A new step in the required `fmt` job compares the MSRV value in the `ci.yml` matrix
with `rust-version` in the root `Cargo.toml`. It fails if they differ or if one of
them is empty. This stops a bump of only one value.

### 3. `msrv.yml`

The command becomes:

```bash
cargo msrv --path crates/paigasus-helikon-core verify -- \
  cargo check --workspace --all-features --locked
```

`--path` supplies the declared version. The command after `--` is the check, and
cargo-msrv runs it on exactly that version (1.95.0). A local build of 0.19.6 was
tested in both directions: it exits 1 on the current tree and 0 with 1.95.

The tool gets a pin, `cargo-msrv@0.19.6`. CI downloads a binary for that release,
and the binary reports itself as `0.20.0-beta.4`. The local test thus does not
prove the CI binary. The PR log must show "Rust 1.95.0" and "Is compatible".

The comment above the command has the false claim about one crate. Replace it.

The `rust-cache` step gets `cache-targets: "false"`. The repository uses 9.6 GiB
of the 10 GiB cache limit, and a target directory for the full workspace does not
fit. The job then compiles without a target cache on each run.

**Required check.** `.github/rulesets/main-protection-checks.json` gets the context
`verify`, which is the name that the job reports. No other workflow has a job with
that name. The job keeps its name, because a new name would block each open PR
until a rebase. The workflow has no path filter, so the check reports on each PR.
It must never get one. The JSON file does not change GitHub: after the merge, the
live ruleset must be updated, with Sven's approval.

### 4. Docker image

`crates/paigasus-helikon-runtime-agentcore/docker/Dockerfile` and its comment
change to `rust:1.95-alpine`. The tag exists for amd64 and arm64. The crate README
and `docs/runbooks/agentcore-image-check.md` name the tag and change with it.

### 5. Documents

- `README.md`: the MSRV badge.
- `CONTRIBUTING.md`: the "MSRV" section and the pre-PR checklist. Both have the old
  command and the false claim that one representative crate is sufficient.
- `CLAUDE.md`: the MSRV bullet (value and reason), the `cargo msrv` bullet (same
  false claim), the `msrv.yml` paragraph, the names of the matrix legs, and the
  list of hand-bumped pins (`cargo-msrv` is new).
- `docs/runbooks/ci-architecture.md`: the names of the legs, a short section about
  the override by `rust-toolchain.toml`, and the third reduced cache entry
  (`verify`).
- `docs/runbooks/release-ascend.md`: the recovery from section 6.
- The lists of required checks in `CLAUDE.md` and `CONTRIBUTING.md`: add `verify` and
  the reason.
- `crates/paigasus-helikon/Cargo.toml` and `BENCHMARKS.md`: old comments that name
  a 1.85 CI job and a 1.75 MSRV.
- Comments in source files that report a dated observation on a `1.94` leg do not
  change. They are history. Those observations came from a leg that ran stable;
  the new runbook section says so.
- The mdBook does not name the MSRV. It needs no change.

### 6. Changelog and release

Each of the 21 published crates gets a hand-written note under `## [Unreleased]`:
the MSRV is now 1.95. Each crate inherits the value, so cargo refuses each new
release on 1.94. `core` already has unreleased changes, so the next release
publishes nearly all crates in any case. Without the note, their changelogs show
only "updated the following local packages". The notes also make release-plz
release each crate. No version is bumped by hand. The policy is a patch bump: an
MSRV raise is not a breaking change here.

A red `msrv / verify` blocks a release PR. `docs/runbooks/release-ascend.md` gets the
recovery: first merge a PR that raises `rust-version`. release-plz
then makes the release PR again. A hand edit on the release PR is lost.

The PR type is `fix`, with the scope `workspace`.

## Verification

- `cargo check --workspace --all-features --locked` on 1.95.0.
- `cargo msrv … verify -- …` with the exact command from `msrv.yml`.
- The full gate list in CLAUDE.md, which includes
  `check-cargo-profile-env-sync.sh` and `markdownlint-cli2`.
- On the PR: the log of each `test (…, 1.95)` leg must show rustc 1.95.x in the
  new step. The conclusion of the job is not sufficient evidence.
- The PR run of `agentcore-image` must be green. It builds the new base image.
- The two shell checks are tested locally. The toolchain check must fail on a wrong
  toolchain and on `1.9`. The value check must fail on a difference, on an empty
  value, and must pass with CRLF line ends.
- A search for `1.94`, `1.85`, `1.75` and `representative` outside
  `docs/superpowers/` and the changelogs must show only dated history.

## Risks

- The Linux and Windows legs run on the true MSRV for the first time. They can
  show a failure that macOS does not show. Correct such a failure in this PR.
- A later `cargo update` can raise the floor again. The release PR is then blocked
  until a PR raises `rust-version`. This is the purpose of the check.
- The required job compiles the workspace without a target cache and downloads
  `cargo-msrv`. A download error blocks a merge until a rerun.
