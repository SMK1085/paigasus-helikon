# Actions Cache Size Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Keep a full set of Actions cache entries below 8.5 GiB, with no growth at each release.

**Architecture:** On `main`, a job with no exact cache match deletes `target` before its build, so the saved entry is clean. A small workflow deletes replaced entries after each `main` run of `ci`. A check in the `fmt` job keeps all cache sites in this form.

**Tech Stack:** GitHub Actions YAML, bash, awk, `jq`, `gh`.

**Spec:** `docs/superpowers/specs/2026-12-25-sma-1027-actions-cache-size-design.md`

## Global Constraints

- Write all comments, messages and documents in ASD-STE100 Simplified Technical English. Put `SMA-1027` in each new comment that explains a decision.
- Commit format: `<type>(<scope>): SMA-1027 <lowercase text>`. Permitted types: `ci`, `docs`, `test`. Scopes: `ci`, `workflows`, `repo`, `claude`, `plan`. Never `feat` or `fix`. End each message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Stage explicit paths. Never use `git add -A`, `git stash`, `git checkout`, `git switch` or `git reset`. Do not push.
- Do not change a job name, a matrix value, the `CARGO*`/`RUST*` workflow env, or an action SHA.
- `shellcheck` and `actionlint` give no new finding for the changed files.
- The clean-build step is byte-identical at all six sites, at six spaces of indent, directly after the cache step:

```yaml
      - name: Drop a partly matching target before main saves it
        if: github.ref == 'refs/heads/main' && steps.rust-cache.outputs.cache-hit != 'true'
        shell: bash
        run: rm -rf target
```

- The only permitted `save-if` values are `${{ github.ref == 'refs/heads/main' }}` and `false`.
- `prefix-key` is `v2` at all sites.

## Review Focus

1. A cache list of more than one page: `gh api --paginate` prints several JSON documents, and the rule must use all of them (Task 3).
2. Two entries with the same `created_at`: exactly one stays, the one with the higher ID (Task 3).
3. An entry of a pull request ref with a newer date: it is not deleted, and it does not cause the deletion of the `main` entry (Task 3).
4. A new job that caches `target` with a missing or wrong `id`: the check fails (Task 2).
5. A clean-build step with a comment above it: the check still accepts it (Task 2).

---

### Task 1: Clean saves and fewer bytes in the workflows

**Files:**
- Modify: `.github/workflows/ci.yml`, `bench.yml`, `sbom.yml`, `msrv.yml`, `audit.yml`, `deny.yml`, `integration.yml`

**Interfaces:**
- Produces: `id: rust-cache` and the clean-build step at six sites: `clippy`, `test`, `build-no-default-features`, `doc-coverage`, `sessions-it` (`ci.yml`) and `tool-dispatch` (`bench.yml`). Tasks 2 and 3 use the key form `v2-[<toolchain>-]<job or shared key>-<OS>-<arch>-<8 hex>-<8 hex>`.

- [ ] **Step 1:** Change `prefix-key: v1` to `prefix-key: v2` at all `rust-cache` sites in the seven files.
- [ ] **Step 2:** Add `id: rust-cache` and the clean-build step at the six sites. At `clippy`, put a comment above the step: the cause (rust-cache keeps artifacts by crate name, so a partial match carries old builds into the new entry), and that pull requests keep partial matches. The other sites get `# SMA-1027: see the note on clippy.`
- [ ] **Step 3:** In `test`, change the `if:` of the cache step to `${{ matrix.toolchain == 'stable' || matrix.os == 'windows-latest' }}` and add `key: ${{ matrix.toolchain }}`. Update the comment: the 1.95 legs on macOS and Linux have no cache (Linux: about 3 minutes longer, about 0.93 GiB saved), and `key` keeps the two Windows toolchains in different groups for `cache-prune.yml`. Do not write the version in the `if:`.
- [ ] **Step 4:** In `test`, change the `trybuild_ui` condition to `(matrix.toolchain != 'stable' || matrix.os != 'ubuntu-latest')`. Keep the `&& '-- --skip trybuild_ui' || ''` form. Update the comment: Linux stable only.
- [ ] **Step 5:** In `sbom.yml`, set `save-if: false` and update the comment: the workflow runs on tags only, so it never saves.
- [ ] **Step 6: Verify**

```bash
grep -rn 'prefix-key: v1' .github/workflows; grep -rc 'Drop a partly matching target' .github/workflows/ci.yml .github/workflows/bench.yml
actionlint; bash scripts/check-cargo-profile-env-sync.sh; bash scripts/check-msrv-sync.sh
```

Expected: no `v1` line; counts 5 and 1; no `actionlint` finding that `origin/main` does not also have (compare with copies from `git show origin/main:<file>`); both checks exit 0.

- [ ] **Step 7: Commit** `ci(workflows): SMA-1027 save clean cache entries and cache fewer legs`

---

### Task 2: The check that keeps the cache sites in this form

**Files:**
- Modify: `scripts/check-cargo-profile-env-sync.sh`
- Test: `scripts/check-cargo-profile-env-sync-selftest.sh`

**Interfaces:**
- Consumes: the step text from Global Constraints.
- Produces: three new problem texts, which contain exactly: `must be followed by the clean-build step`, `save-if must be`, `prefix-key`.

- [ ] **Step 1: Change the self-test helper.** New signature: `expect <status> <name> <dir> [<text>]`. A case with status 1 and no text is itself a failure. The text must be in the output (`grep -qF`). Give each present failing case its text: cases 2 and 3 `workflow-level cargo-visible env differs`; case 6 `job-level env`; cases 8 and 12 `declares its own env:`; case 11 `env set is empty`; case 13 `exactly one may`.
- [ ] **Step 2: Make all fixtures valid.** Each writer fixture gets `id: rust-cache`, `prefix-key: v2`, the `main` `save-if` and the clean-build step. Reader fixtures get `prefix-key: v2` and `save-if: false`. Cases 8, 9, 11, 12, 13 and 14 are separate heredocs.
- [ ] **Step 3: Add cases.**

| Case | Status | Text |
| -- | -- | -- |
| a saving site has no clean-build step | 1 | `must be followed by the clean-build step` |
| `id:` is missing from the cache step | 1 | `must be followed by the clean-build step` |
| the `if:` text is different | 1 | `must be followed by the clean-build step` |
| the `run:` text is different | 1 | `must be followed by the clean-build step` |
| another step is between the two steps | 1 | `must be followed by the clean-build step` |
| the cache step is the last step of its job | 1 | `must be followed by the clean-build step` |
| a comment is above the clean-build step | 0 | |
| `cache-targets: "false"` and no clean-build step | 0 | |
| `save-if: false` and no clean-build step | 0 | |
| `save-if` is missing | 1 | `save-if must be` |
| `save-if: true` | 1 | `save-if must be` |
| two sites have different `prefix-key` values | 1 | `prefix-key` |

- [ ] **Step 4:** Run `bash scripts/check-cargo-profile-env-sync-selftest.sh`. Expected: only the new failing cases fail, because the check gives exit 0.
- [ ] **Step 5: Implement the three assertions** in the check. Extend the step-block parser (`cache_step_inputs`) so that it also gives `id`, `prefix-key`, and the `if:`, `shell:` and `run:` values of the next step in the same job. A job boundary ends the search. Compare exact strings. Add the assertions to the header comment. Correct the header text that calls the limit "un-raisable".
- [ ] **Step 6:** Run the self-test and the check. Expected: `all cases passed`, and exit 0 on the real workflows.
- [ ] **Step 7: Mutation check.** On temporary copies of `.github/workflows`, change one thing at a time: remove one `id: rust-cache`, remove one clean-build step, set one `prefix-key` to `v1`. The check must exit 1 each time.
- [ ] **Step 8: Commit** `ci(workflows): SMA-1027 check that each cache site saves a clean target`

---

### Task 3: Remove replaced entries

**Files:**
- Create: `scripts/prune-actions-cache.sh`, `scripts/prune-actions-cache-selftest.sh`, `.github/workflows/cache-prune.yml`
- Modify: `.github/workflows/ci.yml` (one new `fmt` step)

**Interfaces:**
- Produces: `prune-actions-cache.sh [--dry-run]`. It reads `GITHUB_REPOSITORY` (exit 2 if it is empty) and uses `gh` and `jq`. Exit 0 on all API failures.
- API calls: `gh api --paginate "repos/$GITHUB_REPOSITORY/actions/caches?per_page=100"` and `gh api --method DELETE "repos/$GITHUB_REPOSITORY/actions/caches/<id>"`.
- Output: one line `delete <id> <key>` for each deletion (`would delete <id> <key>` in a dry run), and a last line `deleted <n>, kept <m>`. Warnings start with `::warning::`.

- [ ] **Step 1: Write the self-test** with a fake `gh` at the front of `PATH`. The fake logs each call and answers from fixture files, as in `check-release-gaps-selftest.sh`. Assert the exact set of deleted IDs in each case:

| Case | Expected |
| -- | -- |
| two entries, same group, different lock hash | the older ID is deleted |
| same group, different environment hash | the older ID is deleted |
| `v2-stable-test-Windows_NT-x64-…` and `v2-1.95-test-Windows_NT-x64-…` | nothing is deleted |
| `test` on Linux and on Darwin | nothing is deleted |
| a newer entry of `refs/pull/9/merge` with the same key form | nothing is deleted |
| two npm keys `node-cache-Linux-x64-npm-<64 hex>` | nothing is deleted |
| the newer entry is on page 1 and the older on page 2 (two JSON documents) | the older ID is deleted |
| same `created_at` | the lower ID is deleted |
| empty list | exit 0, `deleted 0, kept 0` |
| the list call fails | exit 0, `::warning::`, no DELETE call |
| the list is not valid JSON | exit 0, `::warning::`, no DELETE call |
| a DELETE gives `HTTP 404` | exit 0, no warning |
| a DELETE gives `HTTP 403`, and a second deletion follows | exit 0, `::warning::`, the second DELETE call occurs |
| a `main` key `v2-clippy-Linux-x64-<16 hex>` | `::warning::` about the key form, nothing is deleted |
| `--dry-run` with one replaced entry | `would delete`, no DELETE call |
| `GITHUB_REPOSITORY` is empty | exit 2 |

- [ ] **Step 2:** Run it. Expected: FAIL, because the script does not exist.
- [ ] **Step 3: Write the script.** Read the list into a variable, then apply the rule in one local `jq -s` program: `ref == "refs/heads/main"`, key matches `^v[0-9]+-.+-[0-9a-f]{8}-[0-9a-f]{8}$`, group by the key without the two hashes, sort by `[.created_at, .id]`, keep the last. `kept` counts the main entries that match the form and stay. Give the key-form warning for each `main` key that matches `^v[0-9]+-` but not the full form.
- [ ] **Step 4:** Run the self-test. Expected: all cases pass.
- [ ] **Step 5: Write `cache-prune.yml`:**

```yaml
on:
  workflow_run:
    workflows: [ci]
    types: [completed]
    branches: [main]
  workflow_dispatch:

concurrency:
  group: cache-prune
  cancel-in-progress: false

permissions:
  contents: read
  actions: write   # required to delete Actions cache entries
```

One job, `prune`, on `ubuntu-latest`, `timeout-minutes: 5`, with this condition:

```yaml
    if: >-
      github.event_name == 'workflow_dispatch' ||
      (github.event.workflow_run.event == 'push' &&
       github.event.workflow_run.head_repository.full_name == github.repository)
```

Steps: `actions/checkout` with the SHA and version comment from `ci.yml`, `ref: ${{ github.event.repository.default_branch }}` and `persist-credentials: false`; then the script, with `GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}` in the env of that step only. A header comment gives the purpose, the security reason for the condition, and the fallback from the spec if `workflow_run` does not start.

- [ ] **Step 6:** Add the self-test to the `fmt` job, after the cargo-visible env self-test, with a comment: no PR runs `cache-prune.yml`, so this is the only check before a merge.
- [ ] **Step 7: Verify:** both self-tests, `actionlint`, `shellcheck` on both new scripts, and a live dry run: `GITHUB_REPOSITORY=SMK1085/paigasus-helikon bash scripts/prune-actions-cache.sh --dry-run`. **Never run it without `--dry-run`.** The live `v1-` list has no toolchain in its keys, so stable and 1.95 are in one group. This is correct for that list.
- [ ] **Step 8: Commit** `ci(workflows): SMA-1027 delete replaced actions cache entries`

---

### Task 4: Documentation

**Files:**
- Modify: `docs/runbooks/ci-architecture.md`, `CLAUDE.md`, `CONTRIBUTING.md`

- [ ] **Step 1: Runbook, "Actions cache budget":** add a subsection "Growth at each release (SMA-1027)" with the cause, the cold and later sizes, the decision (option A), the prune rule and its accepted limits, the next step if the set is too large, and the acceptance list from the spec. State that the 7.2 GiB total is a projection and that the measured numbers follow after the merge. Correct the text that says that no workflow deletes entries, and the text that all twelve sites have the `main` expression (`docs` and `sbom` have `false`).
- [ ] **Step 2: Runbook, "Debug info":** correct the reduced entries (Linux 1.95 also has no cache), `prefix-key: v2`, and `trybuild_ui` on Linux stable only.
- [ ] **Step 3: `CLAUDE.md`:** in the cache paragraph, change `prefix-key` to `v2`, and add in at most four sentences: the clean-build step, the check, and `cache-prune.yml`. Add `prune-actions-cache-selftest.sh` to the command list.
- [ ] **Step 4: `CONTRIBUTING.md`:** the same command, and `jq` in the list of necessary tools.
- [ ] **Step 5: Verify:** `grep -n 'v1-\|prefix-key: v1\|macOS-stable only' docs/runbooks/ci-architecture.md CLAUDE.md` gives only historical text. Run `npx --yes markdownlint-cli2 docs/runbooks/ci-architecture.md CLAUDE.md CONTRIBUTING.md`; the output must name a nonzero number of files and 0 issues.
- [ ] **Step 6: Commit** `docs(repo): SMA-1027 record the cache growth cause and the decision`

---

## After the merge (not part of the PR)

Follow "Verification" in the spec. The deletion of the `v1-` entries needs Sven's approval.
