# SMA-1026 Ruleset Drift Check Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `scripts/apply-repo-config.sh` stops before its first write if a live ruleset has an item that its file does not declare.

**Architecture:** The script renders the ruleset files, reads the live rulesets, and compares each pair with one `jq` program. It writes only after all comparisons pass. A hermetic self-test drives a copy of the script with a stub `gh`.

**Tech Stack:** POSIX `sh`, `jq`, `gh`; bash 3.2 for the self-test.

**Spec:** `docs/superpowers/specs/2026-12-25-sma-1026-ruleset-drift-check-design.md`

## Global Constraints

- `apply-repo-config.sh` stays POSIX `sh` (it must run with `dash`) and needs only `gh` and `jq`.
- The self-test uses only features of bash 3.2: no `mapfile`, no `declare -A`, no empty array expansion with `set -u`.
- Exit codes: 0 success, 1 error or stop, 130 for `INT`, 143 for `TERM`.
- No pipe that starts with `gh` before the first write. Write the output to a file and let a failed call stop the script.
- An error stops the script also with `--allow-removals`.
- **Never run `apply-repo-config.sh` against GitHub without `--check`.** The controller does the one real run, with Sven's approval.
- All text (comments, messages, documentation) is in Simplified Technical English.
- Commit scopes: `repo`, `ci`, `docs`, `plan`. End each commit message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Work only in the worktree. Do not run `git checkout`, `git switch`, `git reset` or `git stash`. Do not push.

## Review Focus

1. A required-check context with spaces, commas and parentheses, such as `test (ubuntu-latest, stable)`: the path shows it in full. (Task 1)
2. A bypass actor with `actor_id: null`, which GitHub returns for some actor types: it compares without a `jq` error. (Task 1)
3. A live rule with `parameters` where the file rule has none, such as `update`: undeclared, not a `jq` error. (Task 1)
4. A paged ruleset list that `gh` prints as more than one JSON array: all pages count. (Task 1)
5. A `PUT` that fails after the comparison: the script exits with an error and sends no later write. (Task 2)

---

### Task 1: Comparison and `--check`

**Files:**

- Create: `scripts/ruleset-drift.jq`
- Create: `scripts/apply-repo-config-selftest.sh` (mode 755)
- Modify: `scripts/apply-repo-config.sh`

**Interfaces:**

- Produces: `jq -n -r --arg name NAME --slurpfile live LIVE.json --slurpfile file FILE.json -f scripts/ruleset-drift.jq`.
  It prints one line for each difference: `UNDECLARED<TAB>text` or `CHANGED<TAB>text`. It fails with `error(...)` for
  an input that it cannot compare.
- Produces: in the script, `$tmp_dir/rendered/<file>.json` (the bodies to send) and `$tmp_dir/ids/<file>.json`
  (a text file with the live ruleset ID; empty if there is no live ruleset).
- Produces: in the self-test, `run_case NAME WANT_EXIT WANT_TEXT ARGS...`, and helpers that build a file tree and live JSON.

- [ ] **Step 1: Write the self-test harness.** Use the structure of `scripts/check-msrv-sync-selftest.sh`.

  - Copy `apply-repo-config.sh` and `ruleset-drift.jq` to `$tmp/tree/scripts/`. Replace the `REPO=` value with
    `selftest/fake-repo` in the copy, and stop if the copy does not contain exactly that line.
  - Export `GH_TOKEN=invalid`, `GH_CONFIG_DIR=$tmp/empty`, and `PATH=$tmp/bin:$PATH`. Stop with an error if
    `command -v gh` is not `$tmp/bin/gh`.
  - The stub records each call as one line in `$tmp/calls.log`. For a write with `--input FILE`, it also saves a copy of
    the body. It accepts only: `auth status`, `/apps/dependabot`, the ruleset list, one ruleset by ID, and the writes and
    reads that sections 3 to 5 of the script use now. For each other call it prints `stub: unexpected call` and exits 97.
  - Run the script with `sh`, never with `bash`.
  - A failure case with no expected text is an error in the self-test itself.
  - A helper asserts that no write is in the record. A write is each call that is not on the list of permitted reads.
    Do not search for method names, because `gh api -f` without `-X` is also a `POST`.

- [ ] **Step 2: Write the `--check` cases.** Each case asserts the exact exit code, the text, and a record without a write.

  | Case | Exit | Text |
  | --- | --- | --- |
  | Same content | 0 | No line with `UNDECLARED` or `CHANGED` |
  | Different order of rules, checks, actors, `include`, `allowed_merge_methods`, `required_reviewers` | 0 | No line with `UNDECLARED` or `CHANGED` |
  | Live-only parameter `true` | 1 | `UNDECLARED rules.pull_request.parameters.require_extra_approval_for_unattributed_changes: live true, file has no value` |
  | Live-only parameter `false`, and one with `null` | 1 | The same form with `live false` and `live null` |
  | Live-only rule type `required_signatures` | 1 | `UNDECLARED rules.required_signatures` |
  | Live-only `parameters` on an `update` rule | 1 | `UNDECLARED rules.update.parameters` |
  | Live-only top-level field `new_field` | 1 | `UNDECLARED new_field` |
  | Live-only `conditions.repository_name` | 1 | `UNDECLARED conditions.repository_name` |
  | Live-only `integration_id` on a check that is on both sides | 1 | `UNDECLARED rules.required_status_checks.parameters.required_status_checks["test (ubuntu-latest, stable)"].integration_id` |
  | Live `true`, file `false` | 0 | `CHANGED rules.pull_request.parameters.require_code_owner_review: live true, file false` |
  | Live-only check `old` | 0 | `CHANGED rules.required_status_checks.parameters.required_status_checks["old"]: live only, the PUT removes it` |
  | File-only check `new` | 0 | `CHANGED ...["new"]: file only, the PUT adds it` |
  | Live-only `required_reviewers` entry | 0 | `CHANGED rules.pull_request.parameters.required_reviewers` and `live only, the PUT removes it` |
  | File-only parameter | 0 | `CHANGED ...: file only, the PUT adds it` |
  | Bypass actor with `actor_id: null` on both sides | 0 | No line with `UNDECLARED` or `CHANGED` |
  | Undeclared items in two rulesets | 1 | Both ruleset names |
  | Ruleset only in the files | 0 | `no live ruleset, the script creates it` |
  | Ruleset only live | 0 | `no file, the script does not change it` |
  | List in two JSON arrays, match in the second | 0 | No `no live ruleset` note |
  | `gh` prints JSON to stdout and exits 1, for the list and for one ruleset | 1 | `ERROR:` |
  | Live side without `bypass_actors` | 1 | `ERROR:` and `bypass_actors` |
  | Two live rulesets with one name | 1 | `ERROR:` and the name |
  | Duplicate rule type; duplicate `context` | 1 | `duplicate` |
  | No ruleset file | 1 | `ERROR:` |
  | App ID `abc` | 1 | `ERROR:` |
  | `--bogus`; `--check --allow-removals` | 1 | `ERROR:` and an empty call record |

- [ ] **Step 3: Run it.** Run: `bash scripts/apply-repo-config-selftest.sh`. Expected: FAIL.

- [ ] **Step 4: Implement `scripts/ruleset-drift.jq`.**

  - Server fields to remove from the live side: `id`, `node_id`, `source`, `source_type`, `created_at`, `updated_at`,
    `_links`, `current_user_can_bypass`.
  - Keys: `rules` by `type`, `required_status_checks` by `context`, `bypass_actors` by `actor_type:actor_id`. A duplicate
    key calls `error`. An entry that is on one side only is "changed", except for a live-only rule, which is "undeclared".
  - Objects: compare by key, with `has`. A live-only key is "undeclared", a file-only key is "changed".
  - Other arrays: compare whole entries without order, and keep the count of equal entries. One line for each entry.
  - Path: dots between names, and `["key"]` for an entry of `required_status_checks` or `bypass_actors`.
  - Line text: `NAME: CLASS PATH: live VALUE, file VALUE`, with compact JSON values. For one-side entries use the texts
    in Step 2.

- [ ] **Step 5: Change `apply-repo-config.sh`.**

  - Arguments: none, `--check`, or `--allow-removals`. All other input is an error before any `gh` call.
  - Replace `tmp_file` with `tmp_dir` from `mktemp -d`. Use one trap for `EXIT` that removes it, and separate traps for
    `INT` (`exit 130`) and `TERM` (`exit 143`).
  - Require a numeric App ID. Render all files first. Then read the list from
    `repos/$REPO/rulesets?includes_parents=false&per_page=100` with `--paginate`, and join the pages with `jq -s 'add'`.
  - Compare all rulesets, and print the differences to stdout. Count the undeclared lines from the `UNDECLARED<TAB>`
    prefix. Never use an exit code for this.
  - With `--check`, print a result line and exit before section 4. Undeclared items: exit 1.
  - The stop message on stderr starts with `ERROR:` and gives the three solutions from the spec.

- [ ] **Step 6: Run the self-test.** Run: `bash scripts/apply-repo-config-selftest.sh && /bin/bash scripts/apply-repo-config-selftest.sh`.
  Expected: only `ok` lines, exit 0. Run `shellcheck` on both scripts if it is installed.

- [ ] **Step 7: Commit.** `fix(repo): SMA-1026 compare live rulesets with the files before a write`

### Task 2: Guarded writes

**Files:**

- Modify: `scripts/apply-repo-config.sh`
- Modify: `scripts/apply-repo-config-selftest.sh`

**Interfaces:**

- Consumes: `$tmp_dir/rendered/`, `$tmp_dir/ids/`, `run_case` and the write assertion from Task 1.

- [ ] **Step 1: Add the apply cases.**

  | Case | Exit | Assertions |
  | --- | --- | --- |
  | No difference | 0 | One `PUT` for each ruleset. Each saved body is equal to the rendered file. The `PATCH` and the environment `PUT` occur. |
  | Only changed items | 0 | The same writes. |
  | One undeclared item | 1 | `ERROR:`, the path, `--allow-removals`, and no write |
  | One undeclared item, `--allow-removals` | 0 | `WARNING:` with the path, and all writes |
  | One undeclared item and one failed ruleset read, `--allow-removals` | 1 | `ERROR:` and no write |
  | No live rulesets | 0 | One `POST` for each file, and no ruleset `PUT` |
  | The second ruleset `PUT` fails | 1 | `ERROR:` with the ruleset name, and no `PATCH` or environment write |

- [ ] **Step 2: Run it.** Expected: the new cases that need the changes in Step 3 fail. Record which ones.

- [ ] **Step 3: Implement.** The write loop sends the rendered files and uses the saved IDs. It does not render or look
  up again. Sections 4 and 5 keep their current behavior and use a file in `$tmp_dir`. A failed ruleset write prints
  `ERROR:` with the ruleset name and exits 1. Update the script header: the three commands, the check, and the exit codes.

- [ ] **Step 4: Run the self-test with `bash` and `/bin/bash`.** Expected: only `ok` lines, exit 0.

- [ ] **Step 5: Prove that the self-test finds broken code.** Apply each mutation, run the self-test, record the failed
  cases, and remove the mutation with an edit. Each mutation must fail at least one case:
  undeclared items do not stop; no order handling; `//` instead of `has`; a `gh` error is ignored.

- [ ] **Step 6: Commit.** `fix(repo): SMA-1026 write only the compared ruleset files`

### Task 3: Ruleset file, CI step and documentation

**Files:**

- Modify: `.github/rulesets/main-protection-reviews.json`
- Modify: `.github/workflows/ci.yml` (`fmt` job, after the MSRV sync steps)
- Modify: `CONTRIBUTING.md`, `CLAUDE.md`, `docs/runbooks/ci-architecture.md`

- [ ] **Step 1: Run the check before the change.** Run: `sh scripts/apply-repo-config.sh --check`. This only reads.
  Expected: exit 1, and exactly two `UNDECLARED` lines, for `require_extra_approval_for_unattributed_changes` and
  `required_reviewers`. Record the output.

- [ ] **Step 2: Add the two parameters** to the `pull_request` rule:
  `"require_extra_approval_for_unattributed_changes": true` and `"required_reviewers": []`.

- [ ] **Step 3: Run the check again.** Expected: exit 0 and no difference. Record the output.

- [ ] **Step 4: Add the CI step.** Name: `Self-test the repo config script`. Command:
  `bash scripts/apply-repo-config-selftest.sh`. Add a comment in the style of the other steps, with `SMA-1026`.

- [ ] **Step 5: Update the documentation.**

  - `CONTRIBUTING.md`: the rows for the review ruleset and the script; "a POSIX `sh` apply script"; the re-apply commands
    (show `--check` first); the paragraph "There is no drift-check CI job"; the local command list; the tool paragraph
    (the self-test needs `jq`).
  - `CLAUDE.md`: one line in the local command list, for the self-test.
  - `docs/runbooks/ci-architecture.md`: a section "Repo config drift check (SMA-1026)" with the reason, the three
    solutions, and the recovery steps (saved output, and `gh api repos/{owner}/{repo}/rulesets/{id}/history`).

- [ ] **Step 6: Verify.** Run the self-test, `bash scripts/check-cargo-profile-env-sync.sh`, and
  `npx markdownlint-cli2 CONTRIBUTING.md CLAUDE.md docs/runbooks/ci-architecture.md` (run `npm ci` first).
  Expected: all pass, and the linter reports 3 files. Without explicit paths it checks 0 files in this worktree.

- [ ] **Step 7: Commit.** `fix(repo): SMA-1026 declare the live review parameters and run the self-test in fmt`

### After the tasks (controller only)

- [ ] Ask Sven for approval of the real run. Then do Verification 3 from the spec, before the merge.
