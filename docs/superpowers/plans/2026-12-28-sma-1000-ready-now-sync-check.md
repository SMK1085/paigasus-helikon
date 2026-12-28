# SMA-1000 ready_now sync check Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** CI fails when the two private `ready_now.rs` copies differ after their `//!` header.

**Architecture:** One bash script compares two fixed files. A second bash script tests it on fixture files. The `fmt` job runs both.

**Tech Stack:** bash (3.2 or later), awk, tail, diff, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-28-sma-1000-ready-now-sync-check-design.md`

## Global Constraints

- Do not change the two `ready_now.rs` files or another file below `crates/`.
- Do not change `scripts/check-native-schema-sync.sh`.
- The scripts run with bash 3.2 and need no git, no cargo and no network.
- Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

- A root path that contains a space: the check works. (Task 1)
- One copy has no newline at the end of the file: the check fails. (Task 1)
- A change in whitespace only: the check fails. (Task 1)
- The function is renamed in both copies: the error names this script. (Task 1)
- One copy is a directory or cannot be read: the check fails. (Task 1)

### Task 1: The check and its self-test

**Files:**
- Create: `scripts/check-ready-now-sync.sh` (mode 755)
- Test: `scripts/check-ready-now-sync-selftest.sh` (mode 755)

**Interfaces:**
- Produces: `bash scripts/check-ready-now-sync.sh`, exit 0 or 1. The variable
  `READY_NOW_SYNC_ROOT` sets the root. The diff goes to stdout. These lines go
  to stderr:
  - `error: the ready_now copies differ after the //! header; copy the change to the other crate`,
    then a line that says that the diff line numbers count from the end of the header
  - `error: cannot read <path>; if you moved or removed a copy, update or remove scripts/check-ready-now-sync.sh`
  - `error: no fn poll_ready_now in <path>; if you renamed the function, update scripts/check-ready-now-sync.sh`

- [ ] **Step 1: Write the self-test.** Use the `expect <name> <dir> <exit> [<text>]`
  helper of `scripts/check-msrv-sync-selftest.sh`. `make_fixture` writes a core
  copy with a 1-line header and a runtime-tokio copy with a 4-line header. The
  fixture root is `${tmp}/fix ture`, which has a space. Cases:

| Case | Exit | Text |
|---|---|---|
| different headers, same body | 0 | |
| a changed line in the core copy | 1 | `the ready_now copies differ` |
| a changed line in the runtime-tokio copy | 1 | `the ready_now copies differ` |
| a `//!` line after the header in one copy | 1 | `the ready_now copies differ` |
| a whitespace change in one copy | 1 | `the ready_now copies differ` |
| no newline at the end of one copy | 1 | `the ready_now copies differ` |
| the core copy is missing | 1 | `cannot read <core path>` |
| the runtime-tokio copy is missing | 1 | `cannot read <runtime-tokio path>` |
| a directory in place of a copy | 1 | `cannot read <core path>` |
| both copies have a header only | 1 | `no fn poll_ready_now in <core path>` |
| the function is renamed in both copies | 1 | `no fn poll_ready_now in <core path>` |

- [ ] **Step 2: Run it.** `bash scripts/check-ready-now-sync-selftest.sh` exits 1, because the check does not exist.
- [ ] **Step 3: Write the check.** Count the header lines with awk (stop at the
  first line that does not start with `//!`). Write the rest to a temporary file
  with `tail -n +<count + 1>`, because `tail` keeps a missing last newline.
  Then use `grep -q 'fn poll_ready_now'` and `diff -u --label`.
- [ ] **Step 4: Run both scripts.** Both exit 0.
- [ ] **Step 5: Mutation check on a real copy.** Append a line to the runtime-tokio
  copy, run the check (exit 1), restore the file, run the check (exit 0).
- [ ] **Step 6: Commit** as `ci(ci): SMA-1000 add the ready_now sync check`.

### Task 2: CI step and documents

**Files:**
- Modify: `.github/workflows/ci.yml` (`fmt`, after the native schema steps)
- Modify: `CLAUDE.md`, `CONTRIBUTING.md` (after the native schema lines)
- Modify: `docs/runbooks/ci-architecture.md` (new section before "Repo config drift check")

- [ ] **Step 1: Add two steps to `fmt`:** `Self-test the ready_now sync check`, then
  `Check that the ready_now copies are in sync`. Each has an SMA-1000 comment.
- [ ] **Step 2: Add the two commands** to `CLAUDE.md` and `CONTRIBUTING.md`.
- [ ] **Step 3: Add the runbook section** `## ready_now sync check (SMA-1000)`: the two
  files, the header rule, the difference from the native schema check, and the repair for each error.
- [ ] **Step 4: Verify.**
  `npx markdownlint-cli2 CLAUDE.md CONTRIBUTING.md docs/runbooks/ci-architecture.md`
  says that it linted 3 files with 0 errors. `bash scripts/check-cargo-profile-env-sync.sh` exits 0.
- [ ] **Step 5: Commit** as `ci(ci): SMA-1000 run the ready_now sync check in fmt`.
