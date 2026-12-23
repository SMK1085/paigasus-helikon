# Truthful MSRV Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Declare the MSRV that cargo demands (1.95), and make CI prove it on each PR.

**Architecture:** One inherited `rust-version` in the root `Cargo.toml`. The MSRV legs of `ci.yml` select their toolchain with `RUSTUP_TOOLCHAIN`, which has priority over `rust-toolchain.toml`. `msrv / verify` checks the full workspace on exactly 1.95.0 and becomes a required check. A small script in `fmt` keeps the matrix value and `rust-version` equal.

**Tech Stack:** GitHub Actions, bash, cargo-msrv 0.19.6, rustup.

**Spec:** `docs/superpowers/specs/2026-12-23-sma-849-truthful-msrv-design.md`

## Global Constraints

- MSRV value: `1.95`. Do not change `Cargo.lock`, `rust-toolchain.toml`, `resolver`, or a crate version.
- Do not add a job-level or workflow-level `CARGO*`/`RUST*` env. `scripts/check-cargo-profile-env-sync.sh` rejects it.
- The `stable` legs of `test` must not change behavior.
- Keep the job name `verify` and add no path filter to `msrv.yml`.
- Write comments and documents in ASD-STE100 Simplified Technical English.
- Do not edit dated observations about a `1.94` leg in `crates/paigasus-helikon-tools`.
- Git: stage explicit paths only, never `git add -A`. Do not move HEAD, change branch, stash, merge or push.
- Commit trailer: `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Run commands in the foreground, from the worktree root.

## Review Focus

1. An unquoted matrix value: YAML reads `1.100` as `1.1`. The value check must fail. (Task 1)
2. A `rust-version` key outside `[workspace.package]`. The value check must ignore it. (Task 1)
3. Two MSRV values in the matrix. The value check must fail and not read only the first. (Task 1)
4. A patch-level value such as `1.95.1`. Both checks must accept it. (Task 1)
5. A `RUSTUP_TOOLCHAIN` that does not reach the later steps. The leg must fail and not run on stable. (Task 1)

---

### Task 1: Raise the MSRV and make the CI legs use it

**Files:**
- Create: `scripts/check-msrv-sync.sh`, `scripts/check-msrv-sync-selftest.sh`
- Modify: `Cargo.toml:8`, `.github/workflows/ci.yml` (`fmt` end; `test` lines 134-170)

**Interfaces:**
- Produces: `bash scripts/check-msrv-sync.sh`. Exit 0 and `MSRV is in sync (1.95)`; exit 1 with an `error:` line on stderr. `MSRV_SYNC_ROOT` selects another root. Task 4 names both scripts.

- [ ] **Step 1: Write the self-test** in the form of `scripts/check-native-schema-sync-selftest.sh` (`make_fixture`, `expect <name> <dir> <exit code>`). No git is necessary. A fixture has a `Cargo.toml` and a `.github/workflows/ci.yml` with the `toolchain:` matrix line. Cases:

| Case | Exit |
| --- | --- |
| `rust-version  = "1.95"` and `toolchain: [stable, "1.95"]` | 0 |
| both `1.95.1` | 0 |
| the good pair with CRLF in both files | 0 |
| `rust-version = "9.9"` under another table before `[workspace.package]`, good pair | 0 |
| `1.95` and `"1.94"` | 1 |
| `rust-version` missing; `rust-version = ""` | 1 |
| matrix `[stable]`; matrix `[stable, ""]` | 1 |
| matrix `[stable, 1.95]` (no quotes) | 1 |
| matrix `[stable, "1.94", "1.95"]` | 1 |
| no `toolchain: [` line; two such lines | 1 |
| `ci.yml` missing | 1 |

- [ ] **Step 2: Run it.** `bash scripts/check-msrv-sync-selftest.sh`. Expected: FAIL, the check does not exist.
- [ ] **Step 3: Write `scripts/check-msrv-sync.sh`.** Use `set -euo pipefail`, a header comment with the reason, and `tr -d '\r'` on both inputs. Read `rust-version` from the `[workspace.package]` table only. Find exactly one line that matches `^[[:space:]]*toolchain: \[`. Remove `stable`. Exactly one entry must remain, in double quotes. It must match `^[0-9]+\.[0-9]+(\.[0-9]+)?$`. It must work with bash 3.2 (macOS).
- [ ] **Step 4: Run the self-test.** Expected: all cases pass. Then run `bash scripts/check-msrv-sync.sh` on the tree. Expected: exit 0, `(1.94)`.
- [ ] **Step 5: Set `rust-version  = "1.95"` in `Cargo.toml`.** Run the check. Expected: exit 1, a difference.
- [ ] **Step 6: Change `ci.yml`.** Matrix `[stable, "1.95"]`; the macOS cache `if:` uses `'1.95'`; the comments name the `1.95` legs. Add to the end of `fmt` two steps: `Self-test the MSRV sync check`, then `Check that the MSRV legs match rust-version`. Add directly after the rust-cache step of `test`:

```yaml
      # SMA-849: rust-toolchain.toml selects stable and has priority over the
      # `rustup default` of the toolchain action, so this leg ran stable.
      # RUSTUP_TOOLCHAIN has priority over the file. Do not move it to a job
      # `env:`: the cargo-visible env must be the same in each workflow.
      - if: matrix.toolchain != 'stable'
        name: Select the MSRV toolchain
        shell: bash
        env:
          MSRV: ${{ matrix.toolchain }}
        run: echo "RUSTUP_TOOLCHAIN=${MSRV}" >> "$GITHUB_ENV"
      - if: matrix.toolchain != 'stable'
        name: Check that the MSRV toolchain is active
        shell: bash
        env:
          MSRV: ${{ matrix.toolchain }}
        run: |
          set -euo pipefail
          version="$(rustc --version)"
          echo "${version}"
          case "${version}" in
            "rustc ${MSRV}."* | "rustc ${MSRV} "*) ;;
            *) echo "::error::expected rustc ${MSRV}, got: ${version}"; exit 1 ;;
          esac
```

- [ ] **Step 7: Test the toolchain step.** Copy its `run` body to a scratchpad file and run it with bash. `MSRV=1.95 RUSTUP_TOOLCHAIN=1.95.0`: exit 0. `MSRV=1.95.0 RUSTUP_TOOLCHAIN=1.95.0`: exit 0. `MSRV=1.95` without `RUSTUP_TOOLCHAIN`: exit 1. `MSRV=1.9 RUSTUP_TOOLCHAIN=1.95.0`: exit 1.
- [ ] **Step 8: Verify.** Both new scripts, `scripts/check-cargo-profile-env-sync.sh` and its self-test: exit 0. `RUSTUP_TOOLCHAIN=1.95.0 cargo check --workspace --all-features --locked`: exit 0. `git diff --stat Cargo.lock`: empty.
- [ ] **Step 9: Commit** the five files: `fix(workspace): SMA-849 raise the msrv to 1.95 and run the msrv legs on it`.

### Task 2: Verify the full workspace and require the check

**Files:**
- Modify: `.github/workflows/msrv.yml:43-55`, `.github/rulesets/main-protection-checks.json`

**Interfaces:**
- Consumes: `rust-version = "1.95"` from Task 1.
- Produces: the required context `verify`. Task 4 documents it.

- [ ] **Step 1: Change `msrv.yml`.** Add `cache-targets: "false"` to rust-cache with a comment (the 10 GiB limit has no space for this target directory). Set `tool: cargo-msrv@0.19.6`. Replace the comment and the last step:

```yaml
      # SMA-849: `--path` supplies the declared rust-version. The command after
      # `--` is the check, and cargo-msrv runs it on exactly that version. Keep
      # `--workspace`: the crates inherit one rust-version, but they have
      # different dependencies, so one crate does not prove the others.
      # This job is a required check. Do not add a path filter: a required
      # check that does not report blocks the PR.
      - run: >-
          cargo msrv --path crates/paigasus-helikon-core verify --
          cargo check --workspace --all-features --locked
```

- [ ] **Step 2: Add `{ "context": "verify" }`** after `markdown-lint` in the ruleset JSON. Run `jq -r '.rules[0].parameters.required_status_checks[].context' .github/rulesets/main-protection-checks.json | tail -1`. Expected: `verify`.
- [ ] **Step 3: Run the exact command** with `PATH=/private/tmp/claude-501/s/308205166887/scratchpad/msrvtool/bin:$PATH`. Expected: exit 0, `Rust 1.95.0`, `Is compatible`.
- [ ] **Step 4: Run** `bash scripts/check-cargo-profile-env-sync.sh`. Expected: exit 0.
- [ ] **Step 5: Commit** both files: `ci(workflows): SMA-849 verify the msrv of the full workspace and require it`.

### Task 3: Move the agentcore image to 1.95

**Files:**
- Modify: `crates/paigasus-helikon-runtime-agentcore/docker/Dockerfile:28-34`, `crates/paigasus-helikon-runtime-agentcore/README.md:213`, `docs/runbooks/agentcore-image-check.md:64`

- [ ] **Step 1: Replace** `rust:1.94-alpine` with `rust:1.95-alpine` and `1.94` with `1.95` at these places.
- [ ] **Step 2: Run** `docker manifest inspect rust:1.95-alpine | grep -E '"architecture": "(amd64|arm64)"'`. Expected: both. If Docker is not available, report it; the spec records this result, and the `agentcore-image` job builds the image.
- [ ] **Step 3: Run** `git grep -n '1\.94' -- crates/paigasus-helikon-runtime-agentcore docs/runbooks/agentcore-image-check.md ':!*CHANGELOG.md'`. Expected: no line.
- [ ] **Step 4: Commit** the three files: `fix(runtime-agentcore): SMA-849 build the image with rust 1.95`.

### Task 4: Correct the documents

**Files:**
- Modify: `README.md:6`, `CONTRIBUTING.md` (156-163, pre-PR list ~240-277, 340), `CLAUDE.md` (gate list, 71, 73, 101, 105, 118, 120), `docs/runbooks/ci-architecture.md` (11, 15, 74-88, 98, new section, 278), `docs/runbooks/release-ascend.md` (new section after line 118), `crates/paigasus-helikon/Cargo.toml:124`, `BENCHMARKS.md:15-17`

- [ ] **Step 1: Values.** `1.94` becomes `1.95` in the README badge, the MSRV sections and each leg name.
- [ ] **Step 2: MSRV reason in `CLAUDE.md:71`.** Raised from 1.94 in SMA-849: `parking_lot` 0.13 (through `tokio` 1.55) declares 1.95, and the AWS SDK crates declare 1.94.1. Keep the rule about dependencies.
- [ ] **Step 3: Remove the false claim** (one crate proves all) in `CLAUDE.md:73`, `CONTRIBUTING.md:163` and `CONTRIBUTING.md:277`. State: `cargo msrv` has no `--workspace` flag of its own, so the workspace check goes after `--`; the crates inherit the version but have different dependencies. Give the exact Task 2 command. The install line becomes `cargo install cargo-msrv@0.19.6 --locked`.
- [ ] **Step 4: Required check.** Add `verify` to the lists at `CLAUDE.md:118` and `CONTRIBUTING.md:340`, with the reason: it is the only gate that compiles each crate on exactly the declared version, and a release PR once made the MSRV false. `CLAUDE.md:105` says required, not "non-required signal". The `1.95` legs stay signals.
- [ ] **Step 5: Lists.** Add the two Task 1 scripts to the local gate lists in `CLAUDE.md` and `CONTRIBUTING.md`. Add `cargo-msrv@…` in `msrv.yml` to the hand-bumped pins in `CLAUDE.md`.
- [ ] **Step 6: `ci-architecture.md`.** Change "Two entries are deliberately reduced" to three and add `verify`. Correct line 278 if it says that `verify` has a target cache. Add `## MSRV checks (SMA-849)` before `## mdBook sync check`: the override by `rust-toolchain.toml` and the fix; dated observations on a `1.94` leg before this change came from stable; the channel `1.95` installs the highest patch version but `verify` uses 1.95.0; the sync check; `verify` is required and must have no path filter.
- [ ] **Step 7: `release-ascend.md`.** Add `## A release PR with a red msrv check (SMA-849)`: the `cargo update` of release-plz can raise the floor; do not edit the release PR, because release-plz overwrites it; merge a PR that raises `rust-version`, the `ci.yml` matrix value, the Dockerfile and the documents; release-plz then makes the release PR again.
- [ ] **Step 8: Old comments.** In `crates/paigasus-helikon/Cargo.toml:124`, name the MSRV legs without a number. In `BENCHMARKS.md:15-17`, read the full paragraph and remove the false 1.75 reason; keep a reason only if the text or git history supports it.
- [ ] **Step 9: Verify.** `npx markdownlint-cli2` lints 0 files in this worktree because of a glob. Copy the changed Markdown files and `.markdownlint-cli2.jsonc` to a scratchpad directory outside `.claude`, lint there, and confirm that the file count is not 0. Run `bash scripts/check-book-sync.sh`: exit 0. Run `git grep -nE '1\.94|1\.85|1\.75|representative' -- ':!docs/superpowers' ':!*CHANGELOG.md' ':!Cargo.lock'`: only dated history, the forkd runbook, crate versions and unrelated uses of "representative" remain.
- [ ] **Step 10: Commit** the changed files: `docs(workspace): SMA-849 correct the msrv rule and its reason`.

### Task 5: Changelog notes

**Files:**
- Modify: all 21 `crates/*/CHANGELOG.md`

- [ ] **Step 1: Add this bullet** in the `## [Unreleased]` section of each file. If that section has `### Upgrade notes`, put it at the end of that list. If not, add `### Upgrade notes` at the end of the section, with one blank line on each side.

```markdown
- The minimum supported Rust version is now 1.95. Before, it was 1.94.
```

- [ ] **Step 2: Verify** with a scratchpad script: 21 files, exactly one bullet in each, and it is above the first `## [<digit>` heading. `git diff --numstat` shows 0 deleted lines.
- [ ] **Step 3: Commit** the 21 files by explicit path: `docs(workspace): SMA-849 add the msrv note to each changelog`.

### Task 6: Full gate run

- [ ] **Step 1: Run** the gate list from `CLAUDE.md` on the final tree, with separate `CARGO_TARGET_DIR`s for commands that run at the same time. The known local exception is `trybuild_ui` when the local stable is older than the CI stable; skip it locally and report it.
- [ ] **Step 2: Run** `RUSTUP_TOOLCHAIN=1.95.0 cargo test --workspace --all-features --locked --no-fail-fast -- --skip trybuild_ui`. Expected: exit 0.
- [ ] **Step 3: Run** `convco check "$(git merge-base origin/main HEAD)..HEAD"`. Expected: no failure.

## After the PR opens

- Read the log of each `test (…, 1.95)` leg: `rustc 1.95.x` in the check step. Read the `verify` log: `Rust 1.95.0`, `Is compatible`. `agentcore-image` must be green.
- After the merge, with Sven's approval: apply the live ruleset, delete the two old `1.94` cache entries, and watch the release PR.
