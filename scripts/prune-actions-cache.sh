#!/usr/bin/env bash
# prune-actions-cache.sh — delete replaced GitHub Actions cache entries
# (SMA-1027).
#
# Each change of the lockfile or of the environment gives a new rust-cache key.
# The old entry stays and uses a part of the 10 GiB budget. This script deletes
# the old entries.
#
# The rule:
#   - It examines only entries of refs/heads/main.
#   - The key must have the form `v<n>-<name>-<8 hex>-<8 hex>`. The two hashes
#     are the environment hash and the lockfile hash.
#   - A group is the key without the two hashes.
#   - In each group, the entry with the newest `created_at` stays. For the same
#     time, the entry with the highest ID stays. The script deletes the others.
# It never deletes entries of other refs, or keys with a different form, for
# example npm keys.
#
# Usage: prune-actions-cache.sh [--dry-run]
# It reads GITHUB_REPOSITORY and needs `gh` (with a token) and `jq`.
#
# Exit 2: an unknown argument, or GITHUB_REPOSITORY is empty.
# Exit 0: all other cases. An API failure or a list that the script cannot read
# gives a `::warning::` line, as in cache-budget.yml. With a list that it cannot
# read, the script deletes nothing.
#
# In the last line, an entry that was already gone (HTTP 404) counts as deleted.
# A dry run deletes nothing, so all entries that match the form count as kept.

set -euo pipefail

dry_run=0
if [[ $# -eq 1 && "$1" == "--dry-run" ]]; then
  dry_run=1
elif [[ $# -ne 0 ]]; then
  echo "usage: prune-actions-cache.sh [--dry-run]" >&2
  exit 2
fi
if [[ -z "${GITHUB_REPOSITORY:-}" ]]; then
  echo "error: GITHUB_REPOSITORY is empty" >&2
  exit 2
fi

caches="repos/${GITHUB_REPOSITORY}/actions/caches"

# The rule is in local jq and not in `gh --jq`, so that the self-test with a
# fake `gh` tests it. The input is one JSON document for each page.
#
# `created_at` has fractions of a second of different length, or none. String
# order puts `55.5Z` before `55Z`. Thus `age` compares the seconds and the
# fraction as two values.
#
# The list can change between two pages, so one entry can occur two times.
# `unique_by(.id)` prevents the deletion of an entry that the script keeps.
#
# shellcheck disable=SC2016 # the `$` characters belong to jq
rule='
def form: "-[0-9a-f]{8}-[0-9a-f]{8}$";
def age: [.created_at[0:19], (.created_at[19:] | gsub("[.Z]"; "") | sub("0+$"; "")), .id];
def valid:
  (.id | type) == "number"
  and (.ref | type) == "string"
  and (.key | type) == "string"
  and (.created_at | type) == "string"
  and (.created_at | test("^[0-9]{4}(-[0-9]{2}){2}T[0-9]{2}(:[0-9]{2}){2}([.][0-9]+)?Z$"));

if length == 0 or any(.[]; (.actions_caches | type) != "array")
then error("a list document has no .actions_caches")
elif any(.[].actions_caches[]; valid | not)
then error("an entry has a missing or wrong field")
else
  [.[].actions_caches[] | select(.ref == "refs/heads/main" and (.key | test("^v[0-9]+-")))]
  | unique_by(.id)
  | (map(select(.key | test("^v[0-9]+-.+" + form)))
     | group_by(.key | sub(form; ""))
     | map(sort_by(age))) as $groups
  | (.[] | select(.key | test("^v[0-9]+-.+" + form) | not) | ["form", .key]),
    ($groups[] | .[:-1][] | ["delete", .id, .key]),
    ["kept", ($groups | length)]
  | @tsv
end
'

if ! list="$(gh api --paginate "${caches}?per_page=100")"; then
  echo "::warning::Could not list the Actions caches with gh api. No entry was deleted."
  exit 0
fi
if ! plan="$(jq -rs "${rule}" <<<"${list}")"; then
  echo "::warning::Could not read the Actions cache list. No entry was deleted."
  exit 0
fi

deleted=0
kept=0
while IFS=$'\t' read -r action first second; do
  case "${action}" in
    form)
      # A rust-cache update can change the key form. Then no entry matches.
      echo "::warning::Unknown cache key form on main, so the entry stays: ${first}"
      ;;
    kept)
      kept=$((kept + first))
      ;;
    delete)
      if [[ "${dry_run}" == 1 ]]; then
        echo "would delete ${first} ${second}"
        kept=$((kept + 1))
        continue
      fi
      echo "delete ${first} ${second}"
      # gh can write the API error to stdout or to stderr. `</dev/null` keeps
      # the rest of the plan away from gh.
      if output="$(gh api --method DELETE "${caches}/${first}" </dev/null 2>&1)" ||
        [[ "${output}" == *"HTTP 404"* ]]; then
        deleted=$((deleted + 1))
      else
        echo "::warning::Could not delete cache ${first}: ${output//$'\n'/ }"
        kept=$((kept + 1))
      fi
      ;;
  esac
done <<<"${plan}"

echo "deleted ${deleted}, kept ${kept}"
