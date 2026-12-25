#!/usr/bin/env bash
# apply-repo-config-selftest.sh — pin the contract of apply-repo-config.sh and
# ruleset-drift.jq (SMA-1026).
#
# The self-test copies both files into a temporary tree with its own ruleset
# files. A stub 'gh' replaces the real one. The self-test must never reach
# GitHub. It needs only jq.
#
# Run: bash scripts/apply-repo-config-selftest.sh

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp:?}"' EXIT

failures=0
name=""
tree="${tmp}/tree"
script="${tree}/scripts/apply-repo-config.sh"
rulesets="${tree}/.github/rulesets"
STUB_DIR="${tmp}/stub"
calls="${STUB_DIR}/calls.log"

# ---------- The copy of the script ----------

mkdir -p "${tree}/scripts" "${tmp}/bin" "${tmp}/empty"
cp "${repo_root}/scripts/ruleset-drift.jq" "${tree}/scripts/"

real_repo_line='REPO="SMK1085/paigasus-helikon"'
if [[ "$(grep -cxF "${real_repo_line}" "${repo_root}/scripts/apply-repo-config.sh")" != "1" ]]; then
  echo "error: apply-repo-config.sh does not contain exactly one line ${real_repo_line}" >&2
  exit 1
fi
sed 's|^REPO="SMK1085/paigasus-helikon"$|REPO="selftest/fake-repo"|' \
  "${repo_root}/scripts/apply-repo-config.sh" > "${script}"
if ! grep -qxF 'REPO="selftest/fake-repo"' "${script}" || grep -qF 'SMK1085/paigasus-helikon' "${script}"; then
  echo "error: the copy of the script still names the live repository" >&2
  exit 1
fi

# ---------- The stub gh ----------

# The stub records each call as one line. It saves a copy of each '--input'
# body as bodies/<line number of the call>.json. A file 'fail-list' or
# 'fail-get' makes that read print its JSON and then exit 1.
cat > "${tmp}/bin/gh" <<'STUB'
#!/bin/sh
printf '%s\n' "$*" >> "$STUB_DIR/calls.log"
repo="repos/selftest/fake-repo"
policies="$repo/environments/release/deployment-branch-policies"

previous=""
for arg in "$@"; do
    if [ "$previous" = "--input" ]; then
        number=$(($(wc -l < "$STUB_DIR/calls.log")))
        cp "$arg" "$STUB_DIR/bodies/$number.json"
    fi
    previous="$arg"
done

case "$#:$*" in
    "2:auth status") exit 0 ;;
    "4:api /apps/dependabot --jq .id") cat "$STUB_DIR/app_id" ;;
    "3:api --paginate $repo/rulesets?includes_parents=false&per_page=100")
        cat "$STUB_DIR/list.json"
        [ ! -e "$STUB_DIR/fail-list" ] || exit 1
        ;;
    "2:api $repo/rulesets/"*)
        cat "$STUB_DIR/live-${2##*/}.json" || exit 1
        [ ! -e "$STUB_DIR/fail-get" ] || exit 1
        ;;
    "6:api -X POST $repo/rulesets --input "*) echo '{}' ;;
    "6:api -X PUT $repo/rulesets/"*" --input "*) echo '{}' ;;
    *":api -X PATCH $repo -F "*) echo '{}' ;;
    "6:api -X PUT $repo/environments/release --input "*) echo '{}' ;;
    "3:api --paginate $policies")
        echo '{"branch_policies":[{"id":1,"name":"main","type":"branch"}]}'
        ;;
    "4:api -X DELETE $policies/"*) ;;
    "8:api -X POST $policies -f name=main -f type=branch") echo '{}' ;;
    *)
        echo "stub: unexpected call: $*" >&2
        exit 97
        ;;
esac
STUB
chmod +x "${tmp}/bin/gh"

export STUB_DIR
export GH_TOKEN=invalid
export GH_CONFIG_DIR="${tmp}/empty"
export PATH="${tmp}/bin:${PATH}"
if [[ "$(command -v gh)" != "${tmp}/bin/gh" ]]; then
  echo "error: 'gh' is not the stub" >&2
  exit 1
fi

# ---------- Fixtures ----------

# write_live <id> <file>: the live ruleset is the file plus the server fields.
write_live() {
  sed 's/"DEPENDABOT_APP_ID"/29110/g' "$2" \
    | jq --argjson id "$1" '. + {id: $id, node_id: "n", source: "selftest/fake-repo",
        source_type: "Repository", created_at: "c", updated_at: "u", _links: {},
        current_user_can_bypass: "never"}' > "${STUB_DIR}/live-$1.json"
}

# Make two ruleset files and the two live rulesets that agree with them.
reset() {
  rm -rf "${rulesets:?}" "${STUB_DIR:?}"
  mkdir -p "${rulesets}" "${STUB_DIR}/bodies"
  echo 29110 > "${STUB_DIR}/app_id"
  cat > "${rulesets}/a.json" <<'JSON'
{
  "name": "main-protection-reviews",
  "target": "branch",
  "enforcement": "active",
  "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH", "refs/heads/x"], "exclude": [] } },
  "bypass_actors": [
    { "actor_id": "DEPENDABOT_APP_ID", "actor_type": "Integration", "bypass_mode": "always" },
    { "actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always" }
  ],
  "rules": [
    {
      "type": "pull_request",
      "parameters": {
        "required_approving_review_count": 1,
        "require_code_owner_review": true,
        "allowed_merge_methods": ["squash", "rebase"],
        "required_reviewers": [{ "minimum_approvals": 1 }, { "minimum_approvals": 2 }]
      }
    },
    { "type": "non_fast_forward" }
  ]
}
JSON
  cat > "${rulesets}/b.json" <<'JSON'
{
  "name": "main-protection-checks",
  "target": "branch",
  "enforcement": "active",
  "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
  "bypass_actors": [],
  "rules": [
    {
      "type": "required_status_checks",
      "parameters": {
        "required_status_checks": [
          { "context": "test (ubuntu-latest, stable)" },
          { "context": "fmt" }
        ],
        "strict_required_status_checks_policy": false
      }
    },
    { "type": "update" }
  ]
}
JSON
  write_live 1 "${rulesets}/a.json"
  write_live 2 "${rulesets}/b.json"
  echo '[{"id":1,"name":"main-protection-reviews"},{"id":2,"name":"main-protection-checks"}]' \
    > "${STUB_DIR}/list.json"
}

# edit <path> <jq filter>: change one JSON fixture.
edit() {
  jq "$2" "$1" > "${tmp}/edit.json"
  mv "${tmp}/edit.json" "$1"
}

edit_live() { edit "${STUB_DIR}/live-$1.json" "$2"; }

# ---------- Assertions ----------

fail() {
  echo "FAIL $1"
  sed 's/^/     /' "${tmp}/out.txt" "${tmp}/err.txt"
  failures=$((failures + 1))
}

# run_case <name> <wanted exit code> <text> [<script argument>...]: a failure
# case must give a text, and stderr must have an ERROR: line.
run_case() {
  name="$1"
  local want="$2" text="$3" got=0
  shift 3
  : > "${calls}"
  : > "${tmp}/out.txt"
  : > "${tmp}/err.txt"
  if [[ "${want}" -ne 0 && -z "${text}" ]]; then
    fail "${name}: the case gives no error text"
    return
  fi
  sh "${script}" "$@" > "${tmp}/out.txt" 2> "${tmp}/err.txt" || got=$?
  if [[ "${got}" -ne "${want}" ]]; then
    fail "${name}: exit ${got}, wanted ${want}"
  elif grep -qF 'stub: unexpected call' "${tmp}/err.txt"; then
    fail "${name}: the script made an unexpected call"
  elif [[ "${want}" -ne 0 ]] && ! grep -q '^ERROR:' "${tmp}/err.txt"; then
    fail "${name}: stderr has no ERROR: line"
  elif [[ -n "${text}" ]] && ! cat "${tmp}/out.txt" "${tmp}/err.txt" | grep -F -- "${text}" > /dev/null; then
    fail "${name}: the output does not contain '${text}'"
  else
    echo "ok   ${name}"
  fi
}

has_text() {
  cat "${tmp}/out.txt" "${tmp}/err.txt" | grep -F -- "$1" > /dev/null \
    || fail "${name}: the output does not contain '$1'"
}

no_text() {
  if cat "${tmp}/out.txt" "${tmp}/err.txt" | grep -E -- "$1" > /dev/null; then
    fail "${name}: the output must not match '$1'"
  fi
}

# A write is each call that is not a permitted read.
no_write() {
  if grep -vxE \
    -e 'auth status' \
    -e 'api /apps/dependabot --jq \.id' \
    -e 'api --paginate repos/selftest/fake-repo/rulesets\?includes_parents=false&per_page=100' \
    -e 'api repos/selftest/fake-repo/rulesets/[0-9]+' \
    "${calls}" > "${tmp}/writes.txt"; then
    fail "${name}: the record has a write: $(cat "${tmp}/writes.txt")"
  fi
}

no_call() {
  [[ ! -s "${calls}" ]] || fail "${name}: the script called gh: $(cat "${calls}")"
}

# check_case <name> <wanted exit code> <text>: run --check, which never writes.
check_case() {
  run_case "$1" "$2" "$3" --check
  no_write
}

# ---------- --check: no difference ----------

reset
check_case "same content passes" 0 "no undeclared item"
no_text 'UNDECLARED|CHANGED|no live ruleset|no file'
for id in 1 2; do
  grep -qxF "api repos/selftest/fake-repo/rulesets/${id}" "${calls}" \
    || fail "${name}: the script did not read ruleset ${id}"
done

reset
reorder='.rules |= reverse
  | .bypass_actors |= reverse
  | .conditions.ref_name.include |= reverse
  | .rules |= map(
      if .parameters.allowed_merge_methods then .parameters.allowed_merge_methods |= reverse else . end
      | if .parameters.required_reviewers then .parameters.required_reviewers |= reverse else . end
      | if .parameters.required_status_checks then .parameters.required_status_checks |= reverse else . end)'
edit_live 1 "${reorder}"
edit_live 2 "${reorder}"
check_case "a different order passes" 0 "no undeclared item"
no_text 'UNDECLARED|CHANGED'

reset
actor='{actor_id: null, actor_type: "OrganizationAdmin", bypass_mode: "always"}'
edit "${rulesets}/a.json" ".bypass_actors += [${actor}]"
edit_live 1 ".bypass_actors += [${actor}]"
check_case "a bypass actor with a null actor_id on both sides passes" 0 "no undeclared item"
no_text 'UNDECLARED|CHANGED'

# ---------- --check: undeclared items ----------

pr='(.rules[] | select(.type == "pull_request") | .parameters)'
param='main-protection-reviews: UNDECLARED rules.pull_request.parameters.require_extra_approval_for_unattributed_changes'

for value in true false null; do
  reset
  edit_live 1 "${pr}.require_extra_approval_for_unattributed_changes = ${value}"
  check_case "a live-only parameter ${value} fails" 1 "${param}: live ${value}, file has no value"
  has_text "--allow-removals"
  has_text "declare it in the ruleset file"
  has_text "scripts/ruleset-drift.jq"
done

reset
edit_live 1 '.rules += [{type: "required_signatures"}]'
check_case "a live-only rule fails" 1 "UNDECLARED rules.required_signatures"

reset
edit_live 2 '(.rules[] | select(.type == "update") | .parameters) = {update_allows_fetch_and_merge: true}'
check_case "live-only parameters on a rule fail" 1 "UNDECLARED rules.update.parameters"

reset
edit_live 1 '.new_field = 1'
check_case "a live-only top-level field fails" 1 "UNDECLARED new_field"

reset
edit_live 1 '.conditions.repository_name = {include: ["x"]}'
check_case "a live-only condition fails" 1 "UNDECLARED conditions.repository_name"

reset
edit_live 2 '(.rules[] | select(.type == "required_status_checks")
  | .parameters.required_status_checks[]
  | select(.context == "test (ubuntu-latest, stable)") | .integration_id) = 15368'
check_case "a live-only field of a required check fails" 1 \
  'UNDECLARED rules.required_status_checks.parameters.required_status_checks["test (ubuntu-latest, stable)"].integration_id'

reset
edit_live 1 '.new_field = 1'
edit_live 2 '.other_field = 1'
check_case "undeclared items in two rulesets are all printed" 1 "main-protection-reviews: UNDECLARED new_field"
has_text "main-protection-checks: UNDECLARED other_field"

reset
edit_live 1 '.new_field = 1'
run_case "a run without a flag stops on an undeclared item" 1 "UNDECLARED new_field"
has_text "--allow-removals"
no_write

# ---------- --check: changed items ----------

checks='(.rules[] | select(.type == "required_status_checks") | .parameters.required_status_checks)'
checks_path='CHANGED rules.required_status_checks.parameters.required_status_checks'

reset
edit "${rulesets}/a.json" "${pr}.require_code_owner_review = false"
check_case "a changed value is printed" 0 \
  "CHANGED rules.pull_request.parameters.require_code_owner_review: live true, file false"

reset
edit_live 2 "${checks} += [{context: \"old\"}]"
check_case "a live-only check is printed" 0 "${checks_path}[\"old\"]: live only, the PUT removes it"

reset
edit "${rulesets}/b.json" "${checks} += [{context: \"new\"}]"
check_case "a file-only check is printed" 0 "${checks_path}[\"new\"]: file only, the PUT adds it"

reset
edit_live 1 "${pr}.required_reviewers += [{minimum_approvals: 3}]"
check_case "a live-only reviewer entry is printed" 0 "CHANGED rules.pull_request.parameters.required_reviewers"
has_text "live only, the PUT removes it"

# The count of equal entries matters.
reset
edit_live 1 "${pr}.required_reviewers += [{minimum_approvals: 2}]"
check_case "a second equal entry is printed" 0 "CHANGED rules.pull_request.parameters.required_reviewers"
has_text "live only, the PUT removes it"

reset
edit "${rulesets}/a.json" "${pr}.dismiss_stale_reviews_on_push = true"
check_case "a file-only parameter is printed" 0 \
  "CHANGED rules.pull_request.parameters.dismiss_stale_reviews_on_push: file only, the PUT adds it"

# ---------- --check: notes ----------

reset
echo '[{"id":1,"name":"main-protection-reviews"}]' > "${STUB_DIR}/list.json"
check_case "a ruleset that is only in the files is a note" 0 \
  "main-protection-checks: no live ruleset, the script creates it"

reset
edit "${STUB_DIR}/list.json" '. + [{id: 99, name: "extra"}]'
check_case "a ruleset that is only live is a note" 0 "extra: no file, the script does not change it"

reset
printf '%s\n' '[{"id":1,"name":"main-protection-reviews"}]' \
  '[{"id":2,"name":"main-protection-checks"}]' > "${STUB_DIR}/list.json"
check_case "a list on two pages is joined" 0 "no undeclared item"
no_text 'no live ruleset'

# ---------- --check: errors ----------

reset
touch "${STUB_DIR}/fail-list"
check_case "a failed list read stops" 1 "ERROR: cannot read the list of live rulesets"

reset
touch "${STUB_DIR}/fail-get"
check_case "a failed ruleset read stops" 1 "ERROR: cannot read the live ruleset"

reset
edit_live 1 'del(.bypass_actors)'
check_case "a live ruleset without bypass_actors stops" 1 "bypass_actors"

reset
edit "${STUB_DIR}/list.json" '. + [{id: 3, name: "main-protection-checks"}]'
check_case "two live rulesets with one name stop" 1 \
  "ERROR: more than one live ruleset has the name 'main-protection-checks'"

reset
edit_live 1 '.rules += [{type: "non_fast_forward"}]'
check_case "a duplicate rule type stops" 1 "duplicate"

reset
edit "${rulesets}/b.json" "${checks} += [{context: \"fmt\"}]"
check_case "a duplicate context stops" 1 "duplicate"

reset
rm -f "${rulesets:?}/a.json" "${rulesets:?}/b.json"
check_case "no ruleset file stops" 1 "ERROR: no ruleset file"

reset
echo abc > "${STUB_DIR}/app_id"
check_case "an App ID that is not a number stops" 1 "ERROR: Could not resolve dependabot App ID"

# ---------- Arguments ----------

reset
run_case "an unknown argument stops" 1 "ERROR:" --bogus
no_call

reset
run_case "two arguments stop" 1 "ERROR:" --check --allow-removals
no_call

if [[ "${failures}" -ne 0 ]]; then
  echo "${failures} self-test case(s) failed" >&2
  exit 1
fi
echo "all apply-repo-config self-test cases passed"
