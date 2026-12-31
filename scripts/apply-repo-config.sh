#!/bin/sh
# Apply repo-level configuration (rulesets, merge settings and the release
# environment) idempotently.
#
# Usage:
#   gh auth login              # one-time; needs `repo` scope minimum
#   sh scripts/apply-repo-config.sh                    # compare, then write
#   sh scripts/apply-repo-config.sh --check            # compare only, no write
#   sh scripts/apply-repo-config.sh --allow-removals   # write, also if items
#                                                      # can be removed
#
# The check: before the first write, the script compares each ruleset file with
# the live ruleset of the same name (scripts/ruleset-drift.jq). An undeclared
# item is a field, parameter or rule that only the live ruleset has. A write
# can remove it. Without a flag, the script then stops and writes nothing.
# With --allow-removals, it prints a warning for each item and writes. All
# other differences are printed only, as CHANGED lines. An error stops the
# script also with --allow-removals.
#
# Caution: an array entry that is only live, such as a required check or a
# bypass actor, does not stop the script. The script prints it as CHANGED and
# the write removes it. Read the CHANGED lines of --check before you apply.
#
# Exit codes:
#   0    success. For --check: no undeclared item.
#   1    an error, or a stop because of an undeclared item (see stderr)
#   130  INT
#   143  TERM
# A failed write in step 4 or 5 (below) stops the script with the exit code of
# `gh`. That code is not always 1.
#
# What this script does:
#   1. Preflight: ensure `gh` is authenticated and `jq` is installed.
#   2. Resolve dependabot's GitHub App ID via the public /apps/dependabot
#      endpoint. (The release-plz workflow on this repo uses a private
#      App owned by the maintainer — its ID is hardcoded in
#      .github/rulesets/branch-names*.json since the public /apps/{slug}
#      endpoint cannot resolve private Apps. See CONTRIBUTING.md
#      "Repo configuration" for the rationale.)
#   3. For each .github/rulesets/*.json, substitute the dependabot
#      placeholder and compare the result with the live ruleset. Then POST
#      (create) or PUT (update) that same result via the rulesets API.
#   4. Apply merge-method and squash-format settings via a direct
#      `gh api -X PATCH /repos/{owner}/{repo}` call. (Not `gh repo edit`:
#      its `--enable-X=false` toggles are silently dropped, and it doesn't
#      expose `--squash-merge-commit-title` at all.)
#   5. Create or update the `release` environment. Only the `main` branch
#      can deploy to it (one custom branch policy). It has no required
#      reviewers and no wait timer, so the release stays automatic. The
#      environment secrets are not set here: set them by hand (see
#      docs/runbooks/release-ascend.md).
#
# Idempotent: re-running converges to the same state.

set -eu

REPO="SMK1085/paigasus-helikon"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
RULESET_DIR="$SCRIPT_DIR/../.github/rulesets"

die() {
    echo "ERROR: $*" >&2
    exit 1
}

# ---------- Arguments ----------

MODE=apply
if [ "$#" -gt 1 ]; then
    die "too many arguments. Use no argument, --check or --allow-removals."
elif [ "$#" -eq 1 ]; then
    case "$1" in
        --check) MODE=check ;;
        --allow-removals) MODE=allow ;;
        *) die "unknown argument '$1'. Use no argument, --check or --allow-removals." ;;
    esac
fi

# ---------- 1. Preflight ----------

if ! gh auth status >/dev/null 2>&1; then
    echo "ERROR: 'gh' is not authenticated. Run 'gh auth login' first." >&2
    exit 1
fi

if ! command -v jq >/dev/null 2>&1; then
    echo "ERROR: 'jq' is required but not installed." >&2
    echo "       macOS:  brew install jq" >&2
    echo "       Linux:  apt-get install jq  (or your distro equivalent)" >&2
    exit 1
fi

# The signal traps exit, so the script cannot continue after Ctrl-C.
tmp_dir="$(mktemp -d)"
trap 'rm -rf "${tmp_dir:?}"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# ---------- 2. Resolve App IDs ----------

# No 'gh' call before the first write is in a pipe: 'sh' has no 'pipefail'.
gh api /apps/dependabot --jq .id > "$tmp_dir/app_id" \
    || die "Could not resolve dependabot App ID via /apps/dependabot."
DEPENDABOT_APP_ID="$(cat "$tmp_dir/app_id")"
case "$DEPENDABOT_APP_ID" in
    '' | *[!0-9]*) die "Could not resolve dependabot App ID via /apps/dependabot." ;;
esac

echo "Resolved App IDs: dependabot=$DEPENDABOT_APP_ID"

# ---------- 3. Compare the rulesets ----------

mkdir "$tmp_dir/rendered" "$tmp_dir/ids" "$tmp_dir/live"

# Render all files first. The writes send the same files that the script
# compares.
RULESET_COUNT=0
for ruleset_file in "$RULESET_DIR"/*.json; do
    [ -f "$ruleset_file" ] || die "no ruleset file in $RULESET_DIR"
    RULESET_COUNT=$((RULESET_COUNT + 1))
    rendered="$tmp_dir/rendered/${ruleset_file##*/}"
    # Substitute the dependabot placeholder (a quoted string token) with
    # the resolved bare numeric ID. The quoted-token approach keeps the
    # committed JSON parseable while still producing a numerically-typed
    # actor_id post-substitution. The paigasusbot App ID is already
    # hardcoded in branch-names*.json (private App, can't be resolved
    # at apply time).
    sed \
        -e "s/\"DEPENDABOT_APP_ID\"/$DEPENDABOT_APP_ID/g" \
        "$ruleset_file" > "$rendered" || die "cannot render $ruleset_file"
    jq -e '.name | strings' "$rendered" >> "$tmp_dir/names" \
        || die "cannot read the name in $ruleset_file"
done

gh api --paginate "repos/$REPO/rulesets?includes_parents=false&per_page=100" > "$tmp_dir/pages.json" \
    || die "cannot read the list of live rulesets"
# '--paginate' prints one JSON array per page. 'jq -s' joins the pages.
jq -s 'add' "$tmp_dir/pages.json" > "$tmp_dir/list.json" \
    || die "cannot read the list of live rulesets"
jq -e 'type == "array"' "$tmp_dir/list.json" >/dev/null \
    || die "cannot read the list of live rulesets: it is not an array"

: > "$tmp_dir/differences"
for rendered in "$tmp_dir/rendered"/*.json; do
    base="${rendered##*/}"
    name="$(jq -r '.name' "$rendered")" || die "cannot read the name in $base"
    jq -r --arg name "$name" '.[] | select(.name == $name) | .id' "$tmp_dir/list.json" \
        > "$tmp_dir/ids/$base" || die "cannot find the live ruleset '$name'"
    matches=$(($(wc -l < "$tmp_dir/ids/$base")))
    if [ "$matches" -gt 1 ]; then
        die "more than one live ruleset has the name '$name'"
    elif [ "$matches" -eq 0 ]; then
        printf 'CHANGED\t%s: CHANGED no live ruleset, the script creates it\n' "$name" \
            >> "$tmp_dir/differences"
        continue
    fi
    existing_id="$(cat "$tmp_dir/ids/$base")"
    gh api "repos/$REPO/rulesets/$existing_id" > "$tmp_dir/live/$base" \
        || die "cannot read the live ruleset '$name'"
    jq -n -r --arg name "$name" \
        --slurpfile live "$tmp_dir/live/$base" \
        --slurpfile file "$rendered" \
        -f "$SCRIPT_DIR/ruleset-drift.jq" >> "$tmp_dir/differences" \
        || die "cannot compare the ruleset '$name'"
done

jq -r --slurpfile names "$tmp_dir/names" \
    '.[] | .name | select(. as $live | any($names[]; . == $live) | not)
        | "\(.): no file, the script does not change it"' \
    "$tmp_dir/list.json" || die "cannot read the list of live rulesets"

cut -f2- "$tmp_dir/differences" || die "cannot print the differences"

# The result comes from the text of each line, never from an exit code.
undeclared="$(awk -F '\t' '$1 == "UNDECLARED" { n++ } END { print n + 0 }' "$tmp_dir/differences")" \
    || die "cannot count the undeclared items"

if [ "$undeclared" -gt 0 ] && [ "$MODE" != "allow" ]; then
    echo "ERROR: $undeclared undeclared item(s) in the live rulesets. Nothing was written." >&2
    echo "       A write can remove them. Do one of these:" >&2
    echo "       1. To keep an item, declare it in the ruleset file in .github/rulesets/." >&2
    echo "       2. To remove the items, run the script with --allow-removals." >&2
    echo "       3. If GitHub documents a top-level field as read-only, add it to" >&2
    echo "          server_fields in scripts/ruleset-drift.jq." >&2
    exit 1
fi

if [ "$undeclared" -gt 0 ]; then
    awk -F '\t' '$1 == "UNDECLARED" { print "WARNING: " $2 }' "$tmp_dir/differences" >&2 \
        || die "cannot print the warnings"
fi

if [ "$MODE" = "check" ]; then
    changed="$(awk -F '\t' '$1 == "CHANGED" { n++ } END { print n + 0 }' "$tmp_dir/differences")" \
        || die "cannot count the changed items"
    if [ "$changed" -gt 0 ]; then
        echo "Check complete: no undeclared item, $changed changed item(s). Nothing was written."
        echo "Read the CHANGED lines before you apply. A write can remove a live-only entry."
    else
        echo "Check complete: no undeclared item, no changed item. Nothing was written."
    fi
    exit 0
fi

# ---------- Apply rulesets ----------

# Each write sends the file that the script compared, to the ID that the script
# read the live ruleset from.
for rendered in "$tmp_dir/rendered"/*.json; do
    base="${rendered##*/}"
    name="$(jq -r '.name' "$rendered")" || die "cannot read the name in $base"
    existing_id="$(cat "$tmp_dir/ids/$base")" || die "cannot read the ID of '$name'"

    if [ -z "$existing_id" ]; then
        gh api -X POST "repos/$REPO/rulesets" --input "$rendered" >/dev/null \
            || die "cannot create the ruleset '$name'"
        printf '  %-30s created\n' "$name"
    else
        gh api -X PUT "repos/$REPO/rulesets/$existing_id" --input "$rendered" >/dev/null \
            || die "cannot update the ruleset '$name'"
        printf '  %-30s updated\n' "$name"
    fi
done

# ---------- 4. Apply merge settings ----------
#
# `gh repo edit`'s boolean toggles use --enable-X (no --enable-X=false syntax;
# the flag is a parameterless toggle and `=false` is silently dropped), and the
# CLI does not expose `--squash-merge-commit-title` at all. Talk to the
# underlying PATCH endpoint directly to avoid both quirks. `-F` for booleans
# (gh auto-types), `-f` for string enums.

gh api -X PATCH "repos/$REPO" \
    -F allow_merge_commit=false \
    -F allow_rebase_merge=false \
    -F allow_squash_merge=true \
    -F delete_branch_on_merge=true \
    -f squash_merge_commit_title=PR_TITLE \
    -f squash_merge_commit_message=BLANK >/dev/null

# ---------- 5. Apply the release environment ----------
#
# The release-plz job uses `environment: release`. The environment holds the
# release secrets, and its deployment branch policy allows only `main`. Thus a
# workflow on a different branch cannot read the secrets.
#
# This section does not set the secrets. GitHub does not return secret values,
# so this script cannot compare them. Set the secrets on the environment by
# hand. See docs/runbooks/release-ascend.md.
#
# The PUT does not set `reviewers` or `wait_timer`. The release must stay
# automatic.

ENV_NAME="release"

printf '%s\n' '{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}' > "$tmp_dir/environment.json"
gh api -X PUT "repos/$REPO/environments/$ENV_NAME" --input "$tmp_dir/environment.json" >/dev/null

# `--paginate` prints one JSON object per page. `jq -s` joins the pages, and
# the filter makes one flat array of the branch policies.
POLICIES_URL="repos/$REPO/environments/$ENV_NAME/deployment-branch-policies"
POLICIES_FLAT='[.[].branch_policies[]]'

POLICIES_JSON="$(gh api --paginate "$POLICIES_URL" | jq -s "$POLICIES_FLAT")"

# Delete each branch policy that is not the `main` branch policy, so that a
# re-run converges to exactly one policy.
printf '%s' "$POLICIES_JSON" \
    | jq -r '.[] | select(.name != "main" or (.type // "branch") != "branch") | .id' \
    | while read -r policy_id; do
        [ -n "$policy_id" ] || continue
        gh api -X DELETE "$POLICIES_URL/$policy_id" >/dev/null
        printf '  %-30s deleted branch policy %s\n' "$ENV_NAME" "$policy_id"
    done

main_policy_count="$(printf '%s' "$POLICIES_JSON" \
    | jq '[.[] | select(.name == "main" and (.type // "branch") == "branch")] | length')"

if [ "$main_policy_count" -eq 0 ]; then
    gh api -X POST "$POLICIES_URL" -f name=main -f type=branch >/dev/null
    printf '  %-30s added branch policy main\n' "$ENV_NAME"
else
    printf '  %-30s branch policy main is present\n' "$ENV_NAME"
fi

# Read all pages again. The final set must be exactly one `main` branch policy.
FINAL_JSON="$(gh api --paginate "$POLICIES_URL" | jq -s "$POLICIES_FLAT")"
final_ok="$(printf '%s' "$FINAL_JSON" \
    | jq 'length == 1 and .[0].name == "main" and (.[0].type // "branch") == "branch"')"

if [ "$final_ok" != "true" ]; then
    echo "ERROR: environment '$ENV_NAME' must have exactly one branch policy: main (branch)." >&2
    exit 1
fi

echo "Applied $RULESET_COUNT rulesets, repo settings updated, environment '$ENV_NAME' updated."
