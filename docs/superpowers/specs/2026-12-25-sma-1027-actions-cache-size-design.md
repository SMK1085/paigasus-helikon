# SMA-1027: reduce the Actions cache below 8.5 GiB

## Problem

The Actions cache is above its 10 GiB limit. GitHub removes entries without a message, and CI jobs start cold at random. No check fails.

Measured on 2026-12-25, after the release #533: 11.05 GB (10.29 GiB) in 9 entries. The entries `metadata`, `audit`, `deny` and `sessions-it` were gone.

## Goals

- A full set of entries stays below 8.5 GiB, and does not grow with each release.
- The total is below 10 GiB after a release that changes `Cargo.lock`, when the `main` runs and the removal in part 2 are complete.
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
- **Remove unused artifacts before the save** (`cargo-sweep`, or a script that reads the cargo JSON messages). This needs a new tool or a complex script. Cold `main` runs do not take clearly longer than partial ones, so the gain is small.

## Design

### 1. A clean build when `main` writes a new entry

Each job that saves a `target` directory gets an `id` on its cache step and one step directly after it:

```yaml
- name: Drop a partly matching target before main saves it
  if: github.ref == 'refs/heads/main' && steps.rust-cache.outputs.cache-hit != 'true'
  shell: bash
  run: rm -rf target
```

`cache-hit` is `true` only for an exact match. On an exact match nothing is saved, so the step does not run. On a pull request the step does not run either, so partial restores stay.

Sites: `clippy`, `test`, `build-no-default-features`, `doc-coverage` and `sessions-it` in `ci.yml`, and `bench.yml`. In `sessions-it` the step also has the condition of the path filter. In `test` it also has the condition of the cache step.

Sites that do not change: `docs` never saves. `audit`, `deny`, `msrv` and `integration` do not cache `target`. `sbom.yml` never runs on `main`; its `save-if` becomes a literal `false`, so the guard in part 4 can read that fact.

Cost: the first `main` run after a dependency change builds cold. It blocks no pull request. Measured on `main`: Linux stable 662 s cold, and 545 s and 740 s with a partial match; macOS stable 1219 s cold, and 876 s and 1108 s partial.

### 2. Remove replaced entries

A new workflow, `cache-prune.yml`, runs `scripts/prune-actions-cache.sh`.

- **Triggers:** `workflow_run` of `ci` (type `completed`, branch `main`), and `workflow_dispatch`. The job runs only if the event is a dispatch, or if the completed run was a `push` in this repository. A fork branch with the name `main` thus cannot start it.
- **Permissions:** `actions: write` and `contents: read`, for this workflow only. It checks out the default branch and runs no code from a pull request.
- **Rule:** read the cache list. Keep only entries of `refs/heads/main` whose key ends in two 8-digit hexadecimal hashes (environment and lockfile). Group them by the key without the two hashes. Keep the entry with the newest `created_at` in each group and delete the others.
- **Never deleted:** entries of other refs, and keys with a different form, such as npm.
- **Dry run:** `--dry-run` prints the deletions and does not do them.
- **Errors:** a failed list call or a failed deletion gives a warning, and the run stays green, as in `cache-budget.yml`. A 404 on a deletion is a success, because the entry is already gone.
- **Concurrency:** one run at a time, and no cancellation.

The two `test` toolchains on Windows would be in one group, because only the environment hash is different. The `test` cache step thus gets `key: ${{ matrix.toolchain }}`. The new key form is `v2-stable-test-Windows_NT-x64-<env>-<lock>`.

The rule also removes the old generation after a new stable `rustc`, because it ignores the environment hash.

Between the first save and the end of the `ci` run, old and new entries exist together. GitHub can remove entries in this time. It can remove a small current entry, such as `sessions-it`. The effect is one cold start of a short job.

If a person runs an old `main` run again, its entry can become the newest one. The effect is one cold run.

### 3. Fewer bytes

- The `if:` on the `test` cache step permits the stable legs and Windows 1.95 only.
- `trybuild_ui` runs on Linux stable only. The snapshots are byte-identical on all three systems (SMA-618), so macOS gives no different signal. This also makes the slowest required leg shorter.
- `prefix-key` changes from `v1` to `v2` at all sites. The present entries contain carried-over files, and an exact match on such an entry would keep it until the next dependency change.

### 4. Guard

`scripts/check-cargo-profile-env-sync.sh` gets a new assertion: each `rust-cache` step that can save (`save-if` is not `false`) and that caches `target` (`cache-targets` is not `false`) is directly followed by the step from part 1. Without this check, a new job could bring back the growth, and no check would fail. The self-test gets a passing case and failing cases.

`scripts/prune-actions-cache-selftest.sh` tests the removal rule with a fake `gh`. The `fmt` job runs it.

### 5. Documentation

- `docs/runbooks/ci-architecture.md`, "Actions cache budget": the cause, the numbers, the decision, and the new workflow. Also correct the text that says that no workflow deletes entries.
- `CLAUDE.md`: the cache paragraph and the list of local commands. `CONTRIBUTING.md`: the list of local commands.
- The mdBook and the crate READMEs do not change, because no public API changes.

## Verification

Before the merge: both self-tests, the guard on the real workflows, `actionlint` if it is available, a dry run of the removal script on the live list, and a green PR run.

After the merge, because only `main` saves entries:

1. Delete the `v1-` entries by hand after the first `main` run. This needs Sven's approval.
2. Measure the total after a `main` run. Start `integration.yml` by hand so that `temporal-it` has an entry. This PR changes `ci.yml`, so `sessions-it` runs if its path filter includes that file.
3. Measure again after the next release that changes a third-party crate. Then write the final numbers into the runbook in a follow-up change.

## Acceptance criteria

- The total is below 8.5 GiB after a full `main` run that includes `sessions-it` and `temporal-it`.
- The total is below 10 GiB after a release that changes `Cargo.lock`, when `cache-prune.yml` is complete.
- The runbook section has the new numbers and the decision.
- `scripts/check-cargo-profile-env-sync.sh` passes.

The first two criteria cannot be proven before the merge.
