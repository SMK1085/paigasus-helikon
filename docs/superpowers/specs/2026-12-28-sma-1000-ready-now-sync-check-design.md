# SMA-1000: a CI check keeps the two `ready_now` copies the same

## Intent

SMA-979 added the private helper `poll_ready_now` in two crates:

- `crates/paigasus-helikon-core/src/ready_now.rs`
- `crates/paigasus-helikon-runtime-tokio/src/ready_now.rs`

The files are the same except for the `//!` header. Nothing keeps them the
same, so a person can correct one copy and forget the other copy.

## Goals

- `scripts/check-ready-now-sync.sh` fails when the two bodies differ.
- `scripts/check-ready-now-sync-selftest.sh` proves this.
- The `fmt` job runs the self-test and then the check. `fmt` is a required
  check, so no ruleset change is necessary.
- The documents list the new scripts.

## Non-goals

- No change to the two `ready_now.rs` files. A change to a crate file makes
  release-plz publish a new version, and this work changes no crate behaviour.
- No search for a third copy. The check names the two files.
- No change to `check-native-schema-sync.sh`.

## Approaches

1. **A separate small script (selected).** It agrees with the issue. The script
   compares two fixed files, so it needs no file lists and no git.
2. **One general script for all copied files.** It removes some repeated shell
   code. But it changes a guard that works, and the two checks have different
   rules: one compares directories, and one compares single files.
3. **One shared public item in `core`, or `include_str!`.** The issue rejects
   both. The first adds public API. The second breaks `cargo publish`.

## The check

- The header is the block of consecutive lines at the start of the file that
  start with `//!`. The check removes only this block. It compares all other
  lines byte for byte, including a `//!` line that comes later.
  This is stricter than the native schema check, which removes each `//!` line.
  The issue asks for a comparison "after the header lines".
- Output on a difference: a unified diff with the two paths as labels, and an
  error that tells the person to copy the change to the other crate. The line
  numbers in the diff count from the end of the header. The error says so.
- Exit 0: the bodies are the same. Exit 1: the bodies differ, a file is missing
  or cannot be read, or a body has no `fn poll_ready_now`. The last rule
  prevents a pass on two empty files.
- Each failure has its own error:
  - The bodies differ: copy the change to the other crate.
  - A file is missing or cannot be read: if you moved or removed a copy, update
    or remove this check.
  - `fn poll_ready_now` is not found: if you renamed the function, update this
    script.
- `READY_NOW_SYNC_ROOT` sets a different root. The self-test uses it.
- The script runs with bash 3.2 (macOS) and with the bash of the CI runner.

## The self-test

It builds the fixture files in a temporary directory. It needs no cargo, no git
and no network. For each failure case it also checks a part of the message, so
that a failure for a different reason does not pass. It uses the `expect` form
of `scripts/check-msrv-sync-selftest.sh`, which rejects a failure case that has
no text. The cases are:

| Case | Exit |
|---|---|
| Different header text and header length, same body | 0 |
| A changed line in the core copy | 1 |
| A changed line in the runtime-tokio copy | 1 |
| A `//!` line after the header, in one copy only | 1 |
| One copy is missing | 1 |
| Both copies have a header only | 1 |

## CI and documents

- `.github/workflows/ci.yml`: two steps in `fmt`, after the native schema steps.
- `CLAUDE.md` and `CONTRIBUTING.md`: two lines in the command list, after the
  native schema lines. The issue does not name `CONTRIBUTING.md`, but that file
  is the source of truth for the list.
- `docs/runbooks/ci-architecture.md`: a short section "ready_now sync check
  (SMA-1000)" after the mdBook section. It gives the rule and the repair step.
- The mdBook and the crate READMEs need no change, because no public API and no
  user-facing behaviour changes.

## Verification

- Run the self-test and the check. Both exit 0.
- Change one line in one real copy. The check exits 1. Restore the line.
- Run `npx markdownlint-cli2` with the explicit paths `CLAUDE.md`,
  `CONTRIBUTING.md` and `docs/runbooks/ci-architecture.md`, because the config
  excludes files below `.claude/`. The output must say that it linted 3 files.
- Run `bash scripts/check-cargo-profile-env-sync.sh`,
  because it reads `ci.yml`.
