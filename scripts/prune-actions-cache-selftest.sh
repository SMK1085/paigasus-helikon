#!/usr/bin/env bash
# prune-actions-cache-selftest.sh — pin the contract of prune-actions-cache.sh
# (SMA-1027).
#
# No pull request runs cache-prune.yml, so this self-test is the only check of
# the script before a merge. The script deletes cache entries. Thus each case
# compares the exact set of deleted IDs.
#
# The self-test runs the script with a fake `gh` command at the front of PATH.
# It stops if `gh` is not the fake. It makes no network call, and the repository
# name does not exist.
#
# The fake `gh` answers from fixture files in a per-case directory (FAKE_DIR):
#   - list call: FAKE_DIR/list.out, list.err and list.status (default 0).
#   - deletion of ID n: FAKE_DIR/delete/n.out, n.err and n.status (default 0).
# The fake writes each call to FAKE_DIR/calls.log. A call in a different form
# writes FAKE_DIR/violations, and the case fails.
#
# The script under test runs in the same bash as this self-test.
#
# Run: bash scripts/prune-actions-cache-selftest.sh

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="${repo_root}/scripts/prune-actions-cache.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT

failures=0

# --- fake gh ----------------------------------------------------------------
mkdir -p "${tmp}/bin"

cat > "${tmp}/bin/gh" <<'FAKE'
#!/usr/bin/env bash
# Fake gh. It knows only the two calls of prune-actions-cache.sh.
set -u
echo "gh $*" >> "${FAKE_DIR}/calls.log"
caches="repos/example-owner/example-repo/actions/caches"

# Print the fixture files of one answer and exit with its status.
#   answer <file-prefix>
answer() {
  [[ -f "$1.out" ]] && cat "$1.out"
  [[ -f "$1.err" ]] && cat "$1.err" >&2
  if [[ -f "$1.status" ]]; then
    exit "$(cat "$1.status")"
  fi
  exit 0
}

if [[ $# -eq 3 && "$1 $2 $3" == "api --paginate ${caches}?per_page=100" ]]; then
  answer "${FAKE_DIR}/list"
fi
if [[ $# -eq 4 && "$1 $2 $3" == "api --method DELETE" && "$4" == "${caches}/"* ]]; then
  # A real command can read stdin. This must not stop the deletion loop.
  cat > /dev/null
  answer "${FAKE_DIR}/delete/${4##*/}"
fi
echo "unexpected gh call: $*" >> "${FAKE_DIR}/violations"
exit 2
FAKE

chmod +x "${tmp}/bin/gh"
export PATH="${tmp}/bin:${PATH}"
hash -r
if [[ "$(command -v gh)" != "${tmp}/bin/gh" ]]; then
  echo "FAIL  — gh is not the fake; the self-test stops" >&2
  exit 1
fi

# --- fixture helpers --------------------------------------------------------

main_ref="refs/heads/main"

# Print one cache entry.
#   entry <id> <ref> <key> <created_at>
entry() {
  printf '{"id":%s,"ref":"%s","key":"%s","created_at":"%s","size_in_bytes":1}' "$1" "$2" "$3" "$4"
}

# Add one page of the list answer. `gh api --paginate` prints one JSON document
# for each page, with no separator.
#   page <entry>...
page() {
  local joined="" item
  for item in "$@"; do
    joined="${joined:+${joined},}${item}"
  done
  printf '{"total_count":%s,"actions_caches":[%s]}' "$#" "${joined}" >> "${FAKE_DIR}/list.out"
}

# Make the deletion of an ID fail. The stream is `out` or `err`.
#   delete_fails <id> <stream> <message>
delete_fails() {
  printf '%s\n' "$3" > "${FAKE_DIR}/delete/$1.$2"
  echo 1 > "${FAKE_DIR}/delete/$1.status"
}

#   new_case <dir-name>
new_case() {
  FAKE_DIR="${tmp}/case-$1"
  export FAKE_DIR
  mkdir -p "${FAKE_DIR}/delete"
  : > "${FAKE_DIR}/calls.log"
  export GITHUB_REPOSITORY=example-owner/example-repo
}

# Run the script. Then check the exit status, the set of IDs in DELETE calls and
# the output. A pattern that starts with "!" must NOT be in the output. Script
# arguments come from the array `args`.
#   expect <status> <case-name> <deleted-ids> [[!]<fixed-string-pattern>...]
args=()
expect() {
  local want="$1" name="$2" want_ids="$3" got=0 bad="" ids pattern
  shift 3
  "${BASH}" "${script}" ${args[@]+"${args[@]}"} > "${FAKE_DIR}/all.txt" 2>&1 || got=$?
  args=()
  if [[ "${got}" != "${want}" ]]; then
    bad="expected exit ${want}, got ${got}"
  fi
  ids="$(sed -n 's#^gh api --method DELETE .*/##p' "${FAKE_DIR}/calls.log" | sort -n | tr '\n' ' ')"
  ids="${ids% }"
  if [[ "${ids}" != "${want_ids}" ]]; then
    bad="${bad:+${bad}; }expected DELETE of '${want_ids}', got '${ids}'"
  fi
  for pattern in "$@"; do
    if [[ "${pattern}" == '!'* ]]; then
      if grep -qF -- "${pattern#!}" "${FAKE_DIR}/all.txt"; then
        bad="${bad:+${bad}; }output contains '${pattern#!}'"
      fi
    elif ! grep -qF -- "${pattern}" "${FAKE_DIR}/all.txt"; then
      bad="${bad:+${bad}; }output does not contain '${pattern}'"
    fi
  done
  if [[ -s "${FAKE_DIR}/violations" ]]; then
    bad="${bad:+${bad}; }fake gh saw a bad call: $(tr '\n' ' ' < "${FAKE_DIR}/violations")"
  fi
  if [[ -z "${bad}" ]]; then
    echo "ok    — ${name}"
  else
    echo "FAIL  — ${name}: ${bad}" >&2
    sed 's/^/        /' "${FAKE_DIR}/all.txt" >&2
    failures=$((failures + 1))
  fi
}

# Check that the script made no API call in the last case.
#   expect_no_call <case-name>
expect_no_call() {
  if [[ -s "${FAKE_DIR}/calls.log" ]]; then
    echo "FAIL  — $1: the script called gh" >&2
    failures=$((failures + 1))
  else
    echo "ok    — $1"
  fi
}

t1="2026-12-20T10:00:00Z"
t2="2026-12-21T10:00:00Z"
linux="v2-stable-test-Linux-x64"
old_key="${linux}-11111111-aaaaaaaa"
new_key="${linux}-11111111-bbbbbbbb"

# A list with one replaced entry: ID 1 is older than ID 2.
one_replaced() {
  page "$(entry 2 "${main_ref}" "${new_key}" "${t2}")" "$(entry 1 "${main_ref}" "${old_key}" "${t1}")"
}

# --- cases: the removal rule ------------------------------------------------

new_case lock-hash
one_replaced
expect 0 "same group, different lock hash" "1" \
  "delete 1 ${old_key}" "deleted 1, kept 1" '!::warning::'

new_case env-hash
page "$(entry 1 "${main_ref}" "${linux}-11111111-aaaaaaaa" "${t1}")" \
  "$(entry 2 "${main_ref}" "${linux}-22222222-aaaaaaaa" "${t2}")"
expect 0 "same group, different environment hash" "1" "deleted 1, kept 1"

new_case toolchains
page "$(entry 1 "${main_ref}" "v2-stable-test-Windows_NT-x64-11111111-aaaaaaaa" "${t1}")" \
  "$(entry 2 "${main_ref}" "v2-1.95-test-Windows_NT-x64-22222222-aaaaaaaa" "${t2}")"
expect 0 "stable and 1.95 are different groups" "" "deleted 0, kept 2"

new_case systems
page "$(entry 1 "${main_ref}" "v2-stable-test-Linux-x64-11111111-aaaaaaaa" "${t1}")" \
  "$(entry 2 "${main_ref}" "v2-stable-test-Darwin-arm64-11111111-aaaaaaaa" "${t2}")"
expect 0 "Linux and Darwin are different groups" "" "deleted 0, kept 2"

new_case pull-ref
page "$(entry 1 "${main_ref}" "${old_key}" "${t1}")" \
  "$(entry 2 refs/pull/9/merge "${new_key}" "${t2}")"
expect 0 "a newer pull request entry changes nothing" "" "deleted 0, kept 1"

new_case pull-ref-old
page "$(entry 1 refs/pull/9/merge "${old_key}" "${t1}")" \
  "$(entry 2 "${main_ref}" "${new_key}" "${t2}")"
expect 0 "an older pull request entry is not deleted" "" "deleted 0, kept 1"

new_case npm
hex_a="$(printf 'a%.0s' {1..64})"
hex_b="$(printf 'b%.0s' {1..64})"
page "$(entry 1 "${main_ref}" "node-cache-Linux-x64-npm-${hex_a}" "${t1}")" \
  "$(entry 2 "${main_ref}" "node-cache-Linux-x64-npm-${hex_b}" "${t2}")"
expect 0 "npm keys are not deleted" "" "deleted 0, kept 0" '!::warning::'

new_case two-pages
page "$(entry 2 "${main_ref}" "${new_key}" "${t2}")"
page "$(entry 1 "${main_ref}" "${old_key}" "${t1}")"
expect 0 "the rule uses all pages" "1" "deleted 1, kept 1"

# The list can change between two pages, so one entry can occur two times. The
# script must not delete the entry that it keeps.
new_case duplicate
page "$(entry 2 "${main_ref}" "${new_key}" "${t2}")"
page "$(entry 2 "${main_ref}" "${new_key}" "${t2}")" "$(entry 1 "${main_ref}" "${old_key}" "${t1}")"
expect 0 "an entry on two pages is one entry" "1" "deleted 1, kept 1"

new_case same-time
page "$(entry 11 "${main_ref}" "${new_key}" "${t1}")" "$(entry 10 "${main_ref}" "${old_key}" "${t1}")"
expect 0 "same created_at: the lower ID is deleted" "10" "deleted 1, kept 1"

new_case fraction
page "$(entry 1 "${main_ref}" "${new_key}" "2026-12-20T10:00:55.5Z")" \
  "$(entry 2 "${main_ref}" "${old_key}" "2026-12-20T10:00:55Z")"
expect 0 "a time with a fraction is after the same second without one" "2" "deleted 1, kept 1"

new_case empty
page
expect 0 "empty list" "" "deleted 0, kept 0" '!::warning::'

# --- cases: bad input and errors --------------------------------------------

new_case list-fails
one_replaced
echo 1 > "${FAKE_DIR}/list.status"
echo 'gh: API rate limit exceeded (HTTP 403)' > "${FAKE_DIR}/list.err"
expect 0 "the list call fails" "" "::warning::"

new_case bad-json
echo 'not json' > "${FAKE_DIR}/list.out"
expect 0 "the list is not valid JSON" "" "::warning::"

new_case no-output
expect 0 "the list is empty text" "" "::warning::"

new_case no-array
one_replaced
printf '{"message":"Not Found"}' >> "${FAKE_DIR}/list.out"
expect 0 "a document without .actions_caches" "" "::warning::"

new_case missing-field
one_replaced
page '{"id":3,"ref":"refs/heads/main","key":"k"}'
expect 0 "an entry with a missing field" "" "::warning::"

new_case text-id
one_replaced
page "$(entry '"3/../4"' "${main_ref}" "${old_key}" "${t1}")"
expect 0 "an ID that is not a number" "" "::warning::"

new_case bad-time
one_replaced
page "$(entry 3 "${main_ref}" "${old_key}" "2026-12-22T10:00:00+02:00")"
expect 0 "a time that is not UTC" "" "::warning::"

new_case delete-404-stdout
one_replaced
delete_fails 1 out 'gh: Not Found (HTTP 404)'
expect 0 "a DELETE gives HTTP 404 on stdout" "1" "deleted 1, kept 1" '!::warning::'

new_case delete-404-stderr
one_replaced
delete_fails 1 err 'gh: Not Found (HTTP 404)'
expect 0 "a DELETE gives HTTP 404 on stderr" "1" "deleted 1, kept 1" '!::warning::'

new_case delete-403
page "$(entry 3 "${main_ref}" "${linux}-11111111-cccccccc" "2026-12-22T10:00:00Z")" \
  "$(entry 2 "${main_ref}" "${new_key}" "${t2}")" "$(entry 1 "${main_ref}" "${old_key}" "${t1}")"
delete_fails 1 err 'gh: Resource not accessible by integration (HTTP 403)'
expect 0 "a DELETE gives HTTP 403 and the next DELETE occurs" "1 2" \
  "::warning::" "deleted 1, kept 2"

new_case key-form
page "$(entry 1 "${main_ref}" "v2-clippy-Linux-x64-0123456789abcdef" "${t1}")" \
  "$(entry 2 "${main_ref}" "v2-clippy-Linux-x64-fedcba9876543210" "${t2}")"
expect 0 "a main key with a different form" "" \
  "::warning::" "v2-clippy-Linux-x64-0123456789abcdef" "deleted 0, kept 0"

# --- cases: arguments and environment ---------------------------------------

new_case dry-run
one_replaced
args=(--dry-run)
expect 0 "--dry-run makes no DELETE call" "" "would delete 1 ${old_key}" "deleted 0, kept 2"

new_case no-repository
one_replaced
export GITHUB_REPOSITORY=""
expect 2 "GITHUB_REPOSITORY is empty" ""
expect_no_call "GITHUB_REPOSITORY is empty: no API call"

new_case unknown-argument
one_replaced
args=(--dryrun)
expect 2 "an unknown argument" "" "usage:"
expect_no_call "an unknown argument: no API call"

new_case extra-argument
one_replaced
args=(--dry-run extra)
expect 2 "an argument after --dry-run" "" "usage:"
expect_no_call "an argument after --dry-run: no API call"

# ----------------------------------------------------------------------------

if [[ "${failures}" != 0 ]]; then
  echo "${failures} case(s) failed" >&2
  exit 1
fi
echo "all cases passed"
