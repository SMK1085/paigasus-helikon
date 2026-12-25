# SMA-1027: reduce the Actions cache below 8.5 GiB

## Problem

The Actions cache is above its 10 GiB limit. GitHub removes entries without a message, and CI jobs start cold at random. No check fails.

Measured on 2026-12-25, after the release #533: 11.05 GB (10.29 GiB) in 9 entries. The entries `metadata`, `audit`, `deny` and `sessions-it` were gone.

## Goals

- A full set of entries stays below 8.5 GiB, and does not grow with each release.
- The total also stays below 8.5 GiB after a release that changes `Cargo.lock`, when the `main` runs and the removal in part 2 are complete.
- Pull requests keep their warm starts.

## Non-goals

- A higher repository limit. SMA-618 decided against it.
- A change to the required checks.
- A change to the `cache-budget.yml` threshold.

## Cause

`rust-cache` (pinned SHA `d1527c8f`) hashes `Cargo.lock` without the workspace members. A release updates third-party crates, so the key changes. Then:

1. The restore step finds no exact match and restores the older entry with the same toolchain hash.
2. It removes only artifacts that are older than one week (`src/restore.ts`, `rmExcept` with `checkTimestamp`).
3. The job builds the changed crates and all crates that depend on them.
4. The save step keeps each artifact whose crate name is in the dependency graph. It does not compare the version or the hash (`src/cleanup.ts`, `cleanProfileTarget`). The old and the new builds of a crate are both saved.

A new stable `rustc` on 2026-12-24 made all stable legs start with no cache. This gives sizes without carried-over files:

| Entry | Cold save (GiB) | Later size (GiB) |
| -- | -- | -- |
| `test` Linux, stable | 1.62 | 2.18, after two lockfile changes |
| `test` macOS, stable | 1.64 | 2.33, after two lockfile changes |
| `doc-coverage` | 0.95 | 1.18, after two lockfile changes |
| `test` Windows, stable | 0.86 | 0.93, after one change; the older generation had 1.92 |
| `test` Linux, 1.95 | 0.93 | 1.48 |
| `test` Windows, 1.95 | 0.88 | 1.42 |

A full set at cold sizes is about 8.85 GiB. The growth fix is thus necessary but not sufficient.

## Approaches

The growth fix and the removal of replaced entries are part of each approach.

| Approach | Full set | Cost |
| -- | -- | -- |
| **A. No cache for Linux 1.95, no `trybuild_ui` on macOS (selected)** | about 7.2 GiB | Linux 1.95 takes about 3 minutes longer |
| B. No cache for Linux 1.95 and Windows 1.95 | about 7.05 GiB | Windows 1.95 takes about 10 minutes longer |
| C. No cache for `doc-coverage` | about 7.9 GiB | A required check takes 4 to 6 minutes longer |

Sven selected A on 2026-12-25. It adds the least time.

The macOS saving (about 0.7 GiB) is an **estimate**. It is the difference between the cold Linux stable entry, which has the `trybuild` graph, and the cold Linux 1.95 entry, which does not.

Rejected ways to stop the growth:

- **Put the lockfile hash in the `key` input.** This also stops partial restores for pull requests that change `Cargo.lock`.
- **Remove unused artifacts before the save** (`cargo-sweep`, or a script that reads the cargo JSON messages). This needs a new tool or a complex script. A cold build costs some minutes on `main` only (see part 1), so the gain is small.

## Design

### 1. A clean build when `main` writes a new entry

Each job that saves a `target` directory gets `id: rust-cache` on its cache step and one step directly after it. The step is identical at all sites:

```yaml
- name: Drop a partly matching target before main saves it
  if: github.ref == 'refs/heads/main' && steps.rust-cache.outputs.cache-hit != 'true'
  shell: bash
  run: rm -rf target
```

`cache-hit` is `true` only for an exact match. On an exact match nothing is saved, so the step does not run. On a pull request the step does not run either, so partial restores stay.

Sites: `clippy`, `test`, `build-no-default-features`, `doc-coverage` and `sessions-it` in `ci.yml`, and `bench.yml`. Where the cache step is skipped, no `target` exists and the step has no effect. No site thus needs an extra condition.

Sites that do not change: `docs` never saves. `audit`, `deny`, `msrv` and `integration` do not cache `target`. `sbom.yml` never runs on `main`; its `save-if` becomes a literal `false`, so the guard in part 4 can read that fact.

Cost: a `main` run with a new key builds cold. It blocks no pull request. The key changes when a third-party crate in `Cargo.lock` changes, when a member `Cargo.toml` changes (its version and path-dependency versions do not count), or when the toolchain changes. This is frequent: of 9 logged `main` runs from 23 to 25 December, 4 had a new lockfile hash, and one more had a new stable toolchain. Measured on `main`:

| Job | Cold (s) | Partial match (s) |
| -- | -- | -- |
| `test` Linux, stable | 662 | 545, 740 |
| `test` macOS, stable | 1219 | 876, 1108 |
| `test` Windows, stable | 907, 1177 | 1017 |
| `doc-coverage` | 339, 443 | 189, 260 |
| `clippy` | 180, 212 | 94, 141 |

### 2. Remove replaced entries

A new workflow, `cache-prune.yml`, runs `scripts/prune-actions-cache.sh`.

- **Triggers:** `workflow_run` of `ci` (type `completed`, branch `main`), and `workflow_dispatch`. The job runs only if the event is a dispatch, or if the completed run was a `push` in this repository. A fork branch with the name `main` thus cannot start it.
- **Permissions:** `actions: write` and `contents: read`, for this workflow only. It checks out the default branch and runs no code from a pull request.
- **Rule:** read the cache list. Keep only entries of `refs/heads/main` whose key ends in two 8-digit hexadecimal hashes (environment and lockfile). Group them by the key without the two hashes. Keep the entry with the newest `created_at` in each group and delete the others by cache ID.
- **Never deleted:** entries of other refs, and keys with a different form, such as npm.
- **Rule location:** the script reads the full JSON list and applies the rule with local `jq`, not with `gh --jq`. The self-test with a fake `gh` thus tests the rule.
- **Form check:** if `main` has entries with the current prefix but no key matches the form, the script gives a warning. A `rust-cache` update could change the form.
- **Dry run:** `--dry-run` prints the deletions and does not do them.
- **Errors:** a failed list call or a failed deletion gives a warning, and the run stays green, as in `cache-budget.yml`. A 404 on a deletion is a success, because the entry is already gone.
- **Concurrency:** one run at a time, and no cancellation.

The two `test` toolchains on Windows would be in one group, because only the environment hash is different. The `test` cache step thus gets `key: ${{ matrix.toolchain }}`. The new key form is `v2-stable-test-Windows_NT-x64-<env>-<lock>`.

The rule also removes the old generation after a new stable `rustc`, because it ignores the environment hash.

Between the first save and the end of the `ci` run, old and new entries exist together. GitHub can remove entries in this time. It can remove a small current entry, such as `sessions-it`. The effect is one cold start of a short job.

GitHub blocks `pull_request_target` on public repositories by default since December 2026. The notice does not name `workflow_run`, and the GitHub documentation and changelog that we read show no restriction for it. The trigger can only be tested after the merge. If it does not work, use a last job in `ci.yml` with `needs:` on the cache writers, a condition for a `push` on `main`, and job-level `actions: write`.

Accepted limits:

- If a person runs an old `main` run again, its entry can become the newest one. The effect is one cold run.
- `doc-coverage` and the 1.95 legs also hash the stable toolchain of the runner image. If GitHub uses two image versions at the same time, one replaces the entry of the other. The effect is some cold runs. To keep both would cost about 1.8 GiB.
- A changed job name or MSRV leaves one old group with no newer entry. GitHub removes it after 7 days without use, or a person deletes it.

### 3. Fewer bytes

- The `if:` on the `test` cache step permits the stable legs and Windows 1.95 only.
- `trybuild_ui` runs on Linux stable only. The snapshots are byte-identical on all three systems (SMA-618), so macOS gives no different signal. This also makes the macOS leg shorter.
- `prefix-key` changes from `v1` to `v2` at all sites. The present entries contain carried-over files, and an exact match on such an entry would keep it until the next dependency change.

### 4. Guard

`scripts/check-cargo-profile-env-sync.sh` gets these assertions:

- Each `rust-cache` step that can save and that caches `target` has `id: rust-cache`, and the next step has the exact `if:` and `run:` text from part 1. A wrong `id` would give an empty output, and each `main` run would then build cold with no failed check.
- Each `save-if` is the `main` expression or a literal `false`. A step without `save-if` saves entries for pull requests.
- All sites have the same `prefix-key`. With a different prefix, `docs` would never read the `metadata` entry, and no check would fail.

The present self-test compares only exit codes. With the new assertions, its failing cases could fail for the wrong reason. Thus each fixture gets the valid new form, and `expect` also compares a part of the error message. Each new assertion gets failing cases.

`scripts/prune-actions-cache-selftest.sh` tests the removal rule with a fake `gh`. The `fmt` job runs it.

### 5. Documentation

- `docs/runbooks/ci-architecture.md`, "Actions cache budget": the cause, the numbers, the decision, the accepted limits and the new workflow. Also correct the text that says that no workflow deletes entries, and that all sites have the `main` expression.
- The same file, "Debug info": the reduced entries, `prefix-key` and `trybuild_ui`.
- The comments in `ci.yml` (cache condition and `trybuild_ui`) and in `sbom.yml` (`save-if`).
- `CLAUDE.md`: the cache paragraph and the list of local commands. `CONTRIBUTING.md`: the list of local commands and the necessary tools (`jq`).
- The mdBook and the crate READMEs do not change, because no public API changes.

## Verification

Before the merge: both self-tests, the guard on the real workflows, `actionlint` if it is available, a dry run of the removal script on the live list, and a green PR run.

The dry run on the live `v1-` list puts stable and 1.95 in one group, because `v1-` keys have no toolchain part. This is correct for that list and is not a defect.

After the merge, because only `main` saves entries:

1. Delete the `v1-` entries directly after the merge, before the first `v2-` saves. No `v2` job can read them, and they could push new entries out. Get Sven's approval for this before the merge.
2. Measure after the first `main` run. `sessions-it` and `temporal-it` both run, because their path filters include the changed workflow files.
3. Measure again after the next `main` run with a changed `Cargo.lock`. Write the final numbers into the runbook in a follow-up change.

If the full set is not below 8.5 GiB, the next step is to stop the cache for Windows 1.95 (about 0.88 GiB). After that, Sven decides about `doc-coverage`.

## Acceptance criteria

A low total alone is not proof, because removed entries also make it low.

1. After a full `main` run, all of these entries are present, and the total is below 8.5 GiB: `metadata`, `stable-test` (Linux, macOS, Windows), `1.95-test` (Windows), `build-no-default-features`, `doc-coverage`, `sessions-it`, `verify`, `audit`, `deny`, `temporal-it` and npm.
2. After the next `main` run with a changed `Cargo.lock`, when `cache-prune.yml` is complete, the total is below 8.5 GiB.
3. After that run, each entry that contains `target` is within 5% of its first `v2` size.
4. One `cache-prune.yml` run that `workflow_run` started deleted at least one replaced entry.
5. The runbook section has the new numbers and the decision.
6. `scripts/check-cargo-profile-env-sync.sh` passes.

Criteria 1 to 4 can only be proven after the merge. Linear closes the issue at the merge, so open it again until they are proven.
