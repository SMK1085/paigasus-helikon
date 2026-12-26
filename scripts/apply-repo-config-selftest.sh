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

# A fork changes the value of REPO, so the self-test accepts each value.
real_script="${repo_root}/scripts/apply-repo-config.sh"
repo_line='^REPO="[^"]*"$'
if [[ "$(grep -c "${repo_line}" "${real_script}" || true)" != "1" ]]; then
  echo "error: apply-repo-config.sh does not contain exactly one line REPO=\"...\"" >&2
  exit 1
fi
real_repo="$(sed -n 's|^REPO="\([^"]*\)"$|\1|p' "${real_script}")"
sed "s|${repo_line}|REPO=\"selftest/fake-repo\"|" "${real_script}" > "${script}"
# The copy must have one assignment of REPO only, with the false name.
if [[ "$(grep -E '^[[:space:]]*((export|readonly)[[:space:]]+)?REPO=' "${script}" || true)" \
  != 'REPO="selftest/fake-repo"' ]] \
  || { [[ -n "${real_repo}" ]] && grep -qF -- "${real_repo}" "${script}"; }; then
  echo "error: the copy of the script still names the live repository" >&2
  exit 1
fi

# ---------- The stub gh ----------

# The stub records each call as one line. It saves a copy of each '--input'
# body as bodies/<line number of the call>.json. A file 'fail-list', 'fail-get',
# 'fail-get-<id>', 'fail-post' or 'fail-put-<id>' makes that call print its JSON
# and then exit 1. A file 'signal' holds a signal name. The list read sends that
# signal to the script.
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
        [ ! -e "$STUB_DIR/signal" ] || kill -s "$(cat "$STUB_DIR/signal")" "$PPID"
        [ ! -e "$STUB_DIR/fail-list" ] || exit 1
        ;;
    "2:api $repo/rulesets/"*)
        cat "$STUB_DIR/live-${2##*/}.json" || exit 1
        [ ! -e "$STUB_DIR/fail-get" ] || exit 1
        [ ! -e "$STUB_DIR/fail-get-${2##*/}" ] || exit 1
        ;;
    "6:api -X POST $repo/rulesets --input "*)
        echo '{}'
        [ ! -e "$STUB_DIR/fail-post" ] || exit 1
        ;;
    "6:api -X PUT $repo/rulesets/"*" --input "*)
        echo '{}'
        [ ! -e "$STUB_DIR/fail-put-${4##*/}" ] || exit 1
        ;;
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

# The stub mktemp makes the temporary directory of the script in a known place,
# so that a case can see that the script removed it. macOS 'mktemp -d' does not
# read TMPDIR.
REAL_MKTEMP="$(command -v mktemp)"
cat > "${tmp}/bin/mktemp" <<'STUB'
#!/bin/sh
[ "$*" = "-d" ] || exit 97
dir="$("$REAL_MKTEMP" -d "$STUB_DIR/work.XXXXXX")" || exit 1
printf '%s\n' "$dir" >> "$STUB_DIR/work.log"
printf '%s\n' "$dir"
STUB
chmod +x "${tmp}/bin/mktemp"
export REAL_MKTEMP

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

# The writes are the calls that start with 'api -X'. The path of an '--input'
# file changes with each run, so the assertion removes it.
# wanted_writes <line>...: exactly these writes, in this order.
wanted_writes() {
  printf '%s\n' "$@" > "${tmp}/wanted.txt"
  { grep -E '^api -X ' "${calls}" || true; } | sed 's/ --input .*$/ --input/' > "${tmp}/writes.txt"
  diff "${tmp}/wanted.txt" "${tmp}/writes.txt" > "${tmp}/diff.txt" \
    || fail "${name}: the writes are not correct: $(cat "${tmp}/diff.txt")"
}

# sent <start of the call> <ruleset file> [n]: the body of that call is the
# rendered file. If more than one call has this start, n selects the call. The
# default is 1.
sent() {
  local number
  number="$(grep -nF -- "$1 --input " "${calls}" | cut -d: -f1 | sed -n "${3:-1}p" || true)"
  sed 's/"DEPENDABOT_APP_ID"/29110/g' "$2" > "${tmp}/rendered.json"
  if [[ -z "${number}" ]]; then
    fail "${name}: no call '$1'"
  elif ! cmp -s "${tmp}/rendered.json" "${STUB_DIR}/bodies/${number}.json"; then
    fail "${name}: the body of '$1' is not the rendered file ${2##*/}"
  fi
}

# signal_case <signal> <wanted exit code>: the script gets the signal during the
# list read. It stops, writes nothing and removes its temporary directory.
signal_case() {
  local got=0
  name="$1 stops the run"
  reset
  echo "$1" > "${STUB_DIR}/signal"
  : > "${calls}"
  sh "${script}" > "${tmp}/out.txt" 2> "${tmp}/err.txt" || got=$?
  if [[ "${got}" -ne "$2" ]]; then
    fail "${name}: exit ${got}, wanted $2"
  elif [[ ! -s "${STUB_DIR}/work.log" ]]; then
    fail "${name}: the script made no temporary directory"
  elif [[ -e "$(head -n 1 "${STUB_DIR}/work.log")" ]]; then
    fail "${name}: the temporary directory is not removed"
  else
    echo "ok   ${name}"
  fi
  no_write
}

repo_url="repos/selftest/fake-repo"
put_1="api -X PUT ${repo_url}/rulesets/1"
put_2="api -X PUT ${repo_url}/rulesets/2"
post="api -X POST ${repo_url}/rulesets"
patch="api -X PATCH ${repo_url} -F allow_merge_commit=false -F allow_rebase_merge=false"
patch="${patch} -F allow_squash_merge=true -F delete_branch_on_merge=true"
patch="${patch} -f squash_merge_commit_title=PR_TITLE -f squash_merge_commit_message=BLANK"
environment="api -X PUT ${repo_url}/environments/release"

# all_puts: the writes of a run with two live rulesets.
all_puts() {
  wanted_writes "${put_1} --input" "${put_2} --input" "${patch}" "${environment} --input"
  sent "${put_1}" "${rulesets}/a.json"
  sent "${put_2}" "${rulesets}/b.json"
}

# ---------- --check: no difference ----------

reset
check_case "same content passes" 0 \
  "Check complete: no undeclared item, no changed item. Nothing was written."
no_text 'Read the CHANGED lines'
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

reset
edit_live 1 '.bypass_actors += [{actor_id: 7, actor_type: "Team", bypass_mode: "always"}]'
check_case "a live-only bypass actor is printed" 0 \
  'CHANGED bypass_actors["Team:7"]: live only, the PUT removes it'

reset
edit_live 1 '(.bypass_actors[] | select(.actor_id == 5) | .new_field) = 1'
check_case "a live-only field of a bypass actor fails" 1 \
  'UNDECLARED bypass_actors["RepositoryRole:5"].new_field'

reset
edit_live 2 "${checks} += [{context: \"old\"}, {context: \"older\"}]"
check_case "the last message counts the changed items" 0 \
  "Check complete: no undeclared item, 2 changed item(s). Nothing was written."
has_text "Read the CHANGED lines before you apply."

# ---------- --check: notes ----------

reset
echo '[{"id":1,"name":"main-protection-reviews"}]' > "${STUB_DIR}/list.json"
check_case "a ruleset that is only in the files is a changed item" 0 \
  "main-protection-checks: CHANGED no live ruleset, the script creates it"
has_text "no undeclared item, 1 changed item(s)."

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

# ---------- Apply ----------

reset
run_case "a run with no difference writes all" 0 "Applied 2 rulesets"
all_puts
no_text 'UNDECLARED|CHANGED|WARNING'

reset
edit "${rulesets}/a.json" "${pr}.require_code_owner_review = false"
run_case "a run with only changed items writes all" 0 \
  "CHANGED rules.pull_request.parameters.require_code_owner_review"
all_puts
no_text 'UNDECLARED|WARNING'

reset
edit_live 1 '.new_field = 1'
run_case "an undeclared item stops the writes" 1 "UNDECLARED new_field"
has_text "--allow-removals"
no_write

reset
edit_live 1 '.new_field = 1'
edit_live 2 '.other_field = 1'
run_case "--allow-removals writes with a warning" 0 \
  "WARNING: main-protection-reviews: UNDECLARED new_field" --allow-removals
has_text "WARNING: main-protection-checks: UNDECLARED other_field"
all_puts

reset
edit_live 1 '.new_field = 1'
touch "${STUB_DIR}/fail-get-2"
run_case "--allow-removals does not pass a failed read" 1 \
  "ERROR: cannot read the live ruleset 'main-protection-checks'" --allow-removals
no_write

reset
echo '[]' > "${STUB_DIR}/list.json"
run_case "a first run creates all rulesets" 0 "Applied 2 rulesets"
wanted_writes "${post} --input" "${post} --input" "${patch}" "${environment} --input"
sent "${post}" "${rulesets}/a.json" 1
sent "${post}" "${rulesets}/b.json" 2

reset
touch "${STUB_DIR}/fail-put-2"
run_case "a failed update stops the run" 1 "ERROR: cannot update the ruleset 'main-protection-checks'"
wanted_writes "${put_1} --input" "${put_2} --input"

reset
echo '[]' > "${STUB_DIR}/list.json"
touch "${STUB_DIR}/fail-post"
run_case "a failed create stops the run" 1 "ERROR: cannot create the ruleset 'main-protection-reviews'"
wanted_writes "${post} --input"

# ---------- Signals ----------

signal_case TERM 143

# A shell cannot trap a signal that was ignored when it started. Shells start
# background jobs with INT ignored.
if sh -c 'trap "exit 0" INT; kill -s INT "$$"; exit 1'; then
  signal_case INT 130
else
  echo "skip INT stops the run: INT is ignored in this shell"
fi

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
