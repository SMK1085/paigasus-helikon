# SMA-1026: stop `apply-repo-config.sh` before it removes a live protection

## Intent

`scripts/apply-repo-config.sh` sends a full `PUT` for each file in `.github/rulesets/`.
If a live ruleset has a parameter that the file does not declare, the `PUT` can remove it.
A maintainer gets no warning.

Today `main-protection-reviews` (ID 16572919) has two such parameters:

| Parameter | Live | File |
| --- | --- | --- |
| `require_extra_approval_for_unattributed_changes` | `true` | not present |
| `required_reviewers` | `[]` | not present |

## Facts (measured on 2026-12-25)

- The ruleset history has one version, from 2026-08-23. The other two rulesets have a version from the same second.
  This agrees with a run of the apply script.
- The file has not changed since 2026-05-19, so that `PUT` did not contain the two parameters.
  The saved version contains `true` and `[]`. GitHub thus probably sets these values as defaults.
  This is not proof: GitHub can add defaults when it shows an old version.
- The GitHub API schema gives this description of the parameter: "When Copilot opens a pull request without a human
  collaborator, require one more approving review if a non-zero approval count is required."
- The other two rulesets match their files.

## Goals

1. The review file and the live review ruleset have the same parameters.
2. The apply script stops before its first write if a live ruleset has a field, parameter or rule that its file does not declare.
3. A maintainer can run the comparison alone, without a write.

## Non-goals

- A scheduled drift check in CI.
- A comparison of the merge settings or of the `release` environment.
- A change to a live setting from CI.
- Deletion of a live ruleset that has no file.

## Approaches

1. **File only.** Smallest change. The next new GitHub parameter causes the same problem. Rejected.
2. **File and a check before each run.** Finds this difference and future ones, at the moment of the risk. **Chosen by Sven on 2026-12-25.**
3. **Approach 2 and a daily CI job.** Finds a difference earlier, but adds a workflow to maintain. The apply script runs rarely. Rejected.

## Design

### Ruleset file

Add to the `pull_request` parameters in `main-protection-reviews.json`:

```json
"require_extra_approval_for_unattributed_changes": true,
"required_reviewers": []
```

### One script, with a check step

The comparison is a step of `scripts/apply-repo-config.sh`, not a second script. The repository name, the App ID and the
rendered files then exist once, and no exit code must pass between two scripts. The comparison program is in
`scripts/ruleset-drift.jq`. The script stays POSIX `sh` and needs only `gh` and `jq`, as today.

| Command | Effect |
| --- | --- |
| `sh scripts/apply-repo-config.sh` | Compare, then write. Stop before the first write if there is an undeclared item. |
| `sh scripts/apply-repo-config.sh --check` | Compare only. No write. |
| `sh scripts/apply-repo-config.sh --allow-removals` | Compare, print a warning for each undeclared item, then write. |

A different argument, or more than one argument, is an error before any `gh` call.

**Exit codes.** 0: success. For `--check`, 0 means no undeclared item; changed items are possible and are printed.
1: an error, or a stop because of an undeclared item. The text on stderr tells them apart.

**Sequence**

1. Preflight and App ID, as today. The App ID must be a number.
2. Render each ruleset file into a temporary directory. No ruleset file: error.
3. Get the list of live rulesets with `includes_parents=false` and all pages.
4. For each file, find the live ruleset with the same name. No match: a "changed" line says that the script creates it.
   More than one match: error. Else get the live ruleset by ID and compare.
5. Print all differences of all rulesets. Then stop, or continue with the writes.
6. The writes send the same rendered files that step 4 compared, and use the IDs from step 4.

**Errors.** Each error in steps 1 to 5 stops the script immediately, also with `--allow-removals`. The script writes the
`gh` output to a file and checks the exit code of each `gh` and `jq` call. It does not put `gh` in a pipe, because `sh`
has no `pipefail`. An undeclared item is read from the output of the comparison, never from an exit code.

**Signals.** The current `INT` and `TERM` trap does not exit, so the script can continue after Ctrl-C. Separate traps
now exit with 130 and 143.

### Comparison

**Preparation of the two sides**

- Remove these server fields from the live side: `id`, `node_id`, `source`, `source_type`, `created_at`, `updated_at`,
  `_links`, `current_user_can_bypass`. The list is fixed. A new, unknown top-level field is thus an undeclared item.
- Use `type` as the key of `rules`, `context` as the key of `required_status_checks`, and `actor_type:actor_id` as the
  key of `bypass_actors`. A duplicate key on one side is an error, because one entry would otherwise disappear.
- Compare each other array as whole entries without order. This includes `required_reviewers`.
- Test for a key with `has`, not with `//`, because `//` reads `false` and `null` as absent.
- If the live side has no `bypass_actors`, stop with an error. GitHub hides this field from a token without write access
  to the ruleset.

**Classes of difference**

| Class | Examples | Effect |
| --- | --- | --- |
| Undeclared | A live rule type, parameter or object field that the file does not have. This includes a field of a keyed entry that is on both sides, such as `integration_id` of a required check. The value has no effect: `null`, `false` and empty also stop. | Stop |
| Changed | A different value. An array entry on one side only, such as a required check or a bypass actor. An item in the file only. | Print, continue |

A live ruleset without a file is printed as a note. The script does not change it.

**Output.** One line for each difference on stdout. Example:

```text
main-protection-reviews: UNDECLARED rules.pull_request.parameters.required_reviewers: live [], file has no value
main-protection-reviews: CHANGED rules.pull_request.parameters.required_approving_review_count: live 2, file 1
main-protection-checks: CHANGED rules.required_status_checks.parameters.required_status_checks["fmt"]: live only, the PUT removes it
```

The stop message on stderr gives three solutions:

1. To keep the item, declare it in the ruleset file.
2. To remove it, use `--allow-removals`.
3. If GitHub documents a top-level field as read-only, add it to the server-field list in `scripts/ruleset-drift.jq`.

### Self-test

`scripts/apply-repo-config-selftest.sh` copies the script and the `jq` program into a temporary tree with its own
`.github/rulesets/`. The script finds its files relative to itself, so no variable can redirect the real script.

**Protection of the live repository.** The self-test must never reach GitHub:

- The copy has a false repository name.
- `GH_TOKEN` is not valid, and `GH_CONFIG_DIR` is an empty directory.
- A stub `gh` is first on `PATH`. The self-test stops if `command -v gh` is not the stub.
- The stub accepts only a fixed list of calls, records each one, and fails for all others.

Each failure case requires the exact exit code and an error text. It also requires a record without a write.

- **`--check`, no difference:** exit 0 and empty difference output. Also with a different order of rules, checks, actors,
  plain values and `required_reviewers`.
- **Undeclared:** a parameter, a `false` and a `null` parameter, a rule type, a top-level field, a `conditions` field and
  a required-check field. Exit 1, with the path in the output.
- **Changed:** `true` to `false`, a required check on one side only, a live-only `required_reviewers` entry, and a
  file-only parameter. Exit 0, with the path in the output.
- **Notes:** a ruleset that is only in the files, and one that is only live. Exit 0.
- **Errors:** a failed `gh` call that prints JSON to stdout, no `bypass_actors`, two live rulesets with one name, a
  duplicate rule type, a duplicate `context`, no ruleset file, and an App ID that is not a number.
- **Apply:** with no difference and with only changed items, exactly one `PUT` for each ruleset with the rendered file,
  and the other writes. With an undeclared item, no write. With `--allow-removals`, the writes occur. With
  `--allow-removals`, one undeclared item and one failed `gh` call, no write.
- **First run:** no live rulesets. One `POST` for each file.
- **Arguments:** an unknown argument gives exit 1, an error text and no `gh` call.

The `fmt` job runs the self-test. Its `sh` is `dash`, which also checks the POSIX syntax. CI does not run the comparison
with the live repository, because that needs a token with write access to the rulesets. The self-test uses only
features of bash 3.2, so that it runs on stock macOS.

### Documentation

- `CONTRIBUTING.md`: the file table, the re-apply commands, the text that says that no drift check exists, the list of
  local commands, and the text about the tools that the local checks need (`jq`).
- `CLAUDE.md`: the list of local commands (the self-test).
- The header of `apply-repo-config.sh`.
- `docs/runbooks/ci-architecture.md`: a short section with the reason, the three solutions and the recovery steps.

The mdBook and the crate READMEs do not change, because this work has no effect on users of the crates.

## Verification

1. The self-test passes with `sh` on Linux (CI) and on macOS. It fails for each of these mutations: undeclared items do
   not stop, no order handling, `//` instead of `has`, and an ignored `gh` error.
2. Before the file change, `--check` against the live repository exits 1 and names the two parameters.
   After the file change, it exits 0 with no difference.
3. **Before the merge**, and only with Sven's approval, one real run of the script from the branch:
   - Save the API output of all rulesets, the merge settings and the environment to files.
   - Run the script. Then save the output again and compare. Only `updated_at` can be different.
   - Run `--check` again. It must show no difference.
   - If GitHub rejects a `PUT`, the script stops there. The saved output and the ruleset history are the recovery source.

   Linear closes the issue at the merge, so this evidence must exist before it.

## Known limits

- A person can change the live ruleset between the check and the `PUT`. The time is short, and the repository has one maintainer.
- A changed value is printed only. A weaker value in the file is thus still applied. The files are the declaration, and
  their changes get a review in a PR.
- A new live-only field inside an entry of an array without a key (such as `required_reviewers`) is printed as
  "changed" and does not stop the script.
- The script does not compare the merge settings or the environment.
