# SMA-907 serde_json floor Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Raise the workspace `serde_json` requirement to 1.0.157 and tell users about RUSTSEC-2026-0649 and RUSTSEC-2026-0650 in the CHANGELOGs.

**Architecture:** One line (plus a comment) in the root `[workspace.dependencies]`. Every member inherits it. A hand-written `### Security` entry under `## [Unreleased]` in 19 CHANGELOGs, which release-plz moves into the next version section.

**Tech Stack:** Cargo workspace, release-plz, cargo-deny, cargo-audit.

**Spec:** `docs/superpowers/specs/2026-12-07-sma-907-serde-json-floor-design.md`

## Global Constraints

- The requirement is exactly `"1.0.157"`.
- `Cargo.lock` must not change: `git diff --exit-code "$(git merge-base origin/main HEAD)" -- Cargo.lock` exits 0.
- No crate `Cargo.toml` changes. No crate version changes.
- Commit type and scope: `chore(deps)`. Subject format: `chore(deps): SMA-907 <lowercase>`.
- Stage files by explicit path. Never `git add -A`.
- Commits are signed through 1Password. If signing fails with "failed to fill whole buffer", stop and report. Do not bypass signing.

## Review Focus

- A user with an old lockfile still has 1.0.156. The CHANGELOG entry must tell them to run `cargo update -p serde_json` (Task 2 text).
- A later edit that relaxes the floor to `"1"` makes no gate fail. The comment above the line is the only guard (Task 1 text).
- A CHANGELOG entry placed under a released version, not under `## [Unreleased]`, is never published. Task 2 Step 2 checks the position.

---

### Task 1: Workspace floor

**Files:**
- Modify: `Cargo.toml:80` (the `serde_json` line in `[workspace.dependencies]`)

- [ ] **Step 1: Replace the line** `serde_json            = "1"` with:

```toml
# Floor 1.0.157: earlier versions are affected by RUSTSEC-2026-0649 and
# RUSTSEC-2026-0650. Do not relax to "1" (SMA-907).
serde_json            = "1.0.157"
```

- [ ] **Step 2: Verify the requirement and the lockfile**

Run: `cargo metadata --format-version 1 --no-deps | jq -r '.packages[] | .name as $n | .dependencies[] | select(.name=="serde_json") | "\($n) \(.kind // "normal") \(.req)"' | sort -u`
Expected: every line ends in `^1.0.157`. 18 crates show kind `normal`.

Run: `git diff --exit-code "$(git merge-base origin/main HEAD)" -- Cargo.lock`
Expected: exit 0.

- [ ] **Step 3: Commit**

```bash
git add Cargo.toml
git commit -m "chore(deps): SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650"
```

### Task 2: CHANGELOG security notice

**Files:**
- Modify: `CHANGELOG.md` of these 19 crates, directly under `## [Unreleased]`:
  `crates/paigasus-helikon-{cli,core,evals,mcp,providers-anthropic,providers-bedrock,providers-gemini,providers-litellm,providers-openai,runtime-actix,runtime-agentcore,runtime-axum,runtime-temporal,sessions-postgres,sessions-redis,sessions-sqlite,sessions-testkit,tools}/CHANGELOG.md` and `crates/paigasus-helikon/CHANGELOG.md`.

- [ ] **Step 1: Insert this exact block** after the `## [Unreleased]` line, with one blank line before and after it:

```markdown
### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json`, then check that `cargo tree -i serde_json` shows 1.0.157 or later.
```

- [ ] **Step 2: Verify position and count**

Run: `for f in <the 19 files>; do awk '/^## \[Unreleased\]/{u=1;next} u&&/^## /{exit} u&&/RUSTSEC-2026-0650/{print FILENAME}' "$f"; done | wc -l`
Expected: `19`.

> **Correction (local review):** the count above counts matched lines, not
> files, so one file with two matches can hide a file with none. Use a check
> per file instead: for each of the 19 files, run
> `awk '/^## \[Unreleased\]/{u=1;next} u&&/^## /{exit} u&&/RUSTSEC-2026-0650/{found=1} END{exit !found}' "$f"`.
> Expected: every file exits 0. (Result on this branch: all 19 files exit 0.)

Run: `git diff --stat "$(git merge-base origin/main HEAD)"`
Expected: only the root `Cargo.toml`, the 19 CHANGELOGs, the spec and this plan.

- [ ] **Step 3: Run the CI gates**

Run each command. Expected: each exits 0.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
cargo deny --all-features check
cargo audit --deny warnings
bash scripts/check-breaking-cascade.sh
```

- [ ] **Step 4: Commit**

```bash
git add crates/*/CHANGELOG.md docs/superpowers/specs/2026-12-07-sma-907-serde-json-floor-design.md docs/superpowers/plans/2026-12-07-sma-907-serde-json-floor.md
git commit -m "chore(deps): SMA-907 add the serde_json security notice to the changelogs"
```
