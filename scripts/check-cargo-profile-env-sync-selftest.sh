#!/usr/bin/env bash
# check-cargo-profile-env-sync-selftest.sh — pin the contract of
# check-cargo-profile-env-sync.sh.
#
# That script is a line-oriented parser, not a YAML parser (see its header for
# why). This self-test is what makes that acceptable: it asserts the parser's
# behaviour against synthetic fixtures covering each way the real workflows are
# shaped, so a reformatting that breaks the parser fails here rather than
# silently reporting agreement in a required job.
#
# Run: bash scripts/check-cargo-profile-env-sync-selftest.sh

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="${repo_root}/scripts/check-cargo-profile-env-sync.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT

failures=0

# Assert the script's exit status against a fixture directory. A failing case
# must also name a part of the error message. Without it, the case can fail for
# the wrong reason (SMA-1027).
#   expect <expected-status> <case-name> <fixture-dir> [<text-in-output>]
expect() {
  local want="$1" name="$2" dir="$3" text="${4:-}" got=0 why=""
  bash "${script}" "${dir}" >"${tmp}/out.txt" 2>&1 || got=$?
  if [[ "${got}" != "${want}" ]]; then
    why="expected exit ${want}, got ${got}"
  elif [[ "${want}" == "1" && -z "${text}" ]]; then
    why="a failing case must give the expected message"
  elif [[ -n "${text}" ]] && ! grep -qF -- "${text}" "${tmp}/out.txt"; then
    why="the output does not contain '${text}'"
  fi
  if [[ -z "${why}" ]]; then
    echo "ok    — ${name}"
  else
    echo "FAIL  — ${name}: ${why}" >&2
    sed 's/^/        /' "${tmp}/out.txt" >&2
    failures=$((failures + 1))
  fi
}

# The pieces of a valid cache site (SMA-1027).
uses_line='      - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6'
main_save_if="save-if: \${{ github.ref == 'refs/heads/main' }}"
clean_if="if: github.ref == 'refs/heads/main' && steps.rust-cache.outputs.cache-hit != 'true'"
clean_step="      - name: Drop a partly matching target before main saves it
        ${clean_if}
        shell: bash
        run: rm -rf target"

# A rust-cache step that saves on main only, then its clean-build step.
writer_steps() {
  printf '%s\n' "${uses_line}" \
    "        id: rust-cache" \
    "        with:" \
    "          prefix-key: v2" \
    "          ${main_save_if}" \
    "${clean_step}"
}

# A rust-cache step that never saves.
reader_steps() {
  printf '%s\n' "${uses_line}" \
    "        with:" \
    "          prefix-key: v2" \
    "          save-if: false"
}

# Print <text> with <old> replaced by <new>. A missing <old> gives an error and
# no text. The `exit` ends only the `$(...)` subshell of the caller.
# make_workflow then stops the self-test, because the steps are empty.
#   swap <text> <old> <new>
swap() {
  local text="$1" old="$2" new="$3"
  if [[ "${text}" != *"${old}"* ]]; then
    echo "selftest error: fixture text not found: ${old}" >&2
    exit 2
  fi
  printf '%s\n' "${text/"${old}"/"${new}"}"
}

# A cache-bearing workflow with the given workflow-level env body, an optional
# extra block spliced into the job, and optional steps in place of the default
# valid writer site.
#   make_workflow <dir> <name> <env-body> [extra-job-yaml] [steps-yaml]
make_workflow() {
  local dir="$1" name="$2" env_body="$3" extra="${4:-}" steps="${5:-}"
  # An empty steps argument is a failed `swap`. Do not use the default steps
  # then, because the case would pass without a test of its fixture (SMA-1027).
  if [[ $# -ge 5 && -z "${steps}" ]]; then
    echo "selftest error: empty steps for ${dir}/${name}.yml" >&2
    exit 2
  fi
  [[ -n "${steps}" ]] || steps="$(writer_steps)
      - run: cargo build"
  mkdir -p "${dir}"
  {
    echo "name: ${name}"
    echo "on:"
    echo "  push:"
    echo "    branches: [main]"
    echo "env:"
    printf '%s\n' "${env_body}"
    echo ""
    echo "jobs:"
    echo "  build:"
    echo "    runs-on: ubuntu-latest"
    [[ -n "${extra}" ]] && printf '%s\n' "${extra}"
    echo "    steps:"
    echo "      # Swatinem/rust-cache v2.9.2"
    printf '%s\n' "${steps}"
  } > "${dir}/${name}.yml"
}

# One workflow with the given steps and the default env.
#   make_site <dir> <name> <steps-yaml>
make_site() {
  make_workflow "$1" "$2" "  CARGO_TERM_COLOR: always" "" "$3"
}

# --- case 1: two cache-bearing workflows that agree ------------------------
d="${tmp}/agree"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
make_workflow "${d}" beta  "  CARGO_TERM_COLOR: always"
expect 0 "identical cargo-visible env passes" "${d}"

# --- case 2: one workflow missing the variable entirely -------------------
d="${tmp}/missing"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
make_workflow "${d}" beta  "  NIGHTLY_TOOLCHAIN: nightly-2026-05-01"
expect 1 "a workflow missing a cargo-visible var fails" "${d}" \
  "workflow-level cargo-visible env differs"

# --- case 3: same names, different values ---------------------------------
d="${tmp}/values"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
make_workflow "${d}" beta  "  CARGO_TERM_COLOR: never"
expect 1 "a differing value fails" "${d}" "workflow-level cargo-visible env differs"

# --- case 4: non-matching prefixes are ignored ----------------------------
# NIGHTLY_TOOLCHAIN / HELIKON_* are not hashed by rust-cache, so they may
# differ freely. This guards against an over-broad prefix match.
d="${tmp}/ignored"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always
  NIGHTLY_TOOLCHAIN: nightly-2026-05-01"
make_workflow "${d}" beta  "  CARGO_TERM_COLOR: always"
expect 0 "non-hashed variables may differ" "${d}"

# --- case 5: a workflow with no rust-cache step is out of scope -----------
d="${tmp}/uncached"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
mkdir -p "${d}"
cat > "${d}/uncached.yml" <<'YAML'
name: uncached
on:
  push:
    branches: [main]
env:
  CARGO_TERM_COLOR: never
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo no cache here
YAML
expect 0 "a workflow without rust-cache is not compared" "${d}"

# --- case 6: job-level cargo-visible env is rejected ----------------------
d="${tmp}/joblevel"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
make_workflow "${d}" beta  "  CARGO_TERM_COLOR: always" "    env:
      CARGO_INCREMENTAL: 0"
expect 1 "job-level cargo-visible env fails" "${d}" "job-level env"

# --- case 7: job-level env with a non-hashed name is allowed --------------
# ci.yml really does this: `test` sets HELIKON_REQUIRE_SANDBOX and
# `doc-coverage` sets DOC_COVERAGE_THRESHOLD at job level.
d="${tmp}/joblevel-ok"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
make_workflow "${d}" beta  "  CARGO_TERM_COLOR: always" "    env:
      HELIKON_REQUIRE_SANDBOX: 1"
expect 0 "job-level non-hashed env is allowed" "${d}"

# --- case 8: env on the rust-cache step itself is rejected ----------------
d="${tmp}/stepenv"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
make_site "${d}" beta "$(swap "$(writer_steps)" "        with:" "        env:
          CARGO_INCREMENTAL: 0
        with:")"
expect 1 "env on the rust-cache step itself fails" "${d}" "declares its own env:"

# --- case 9: step-level env on a LATER step is allowed --------------------
# ci.yml's `docs` job sets RUSTDOCFLAGS on its `cargo doc` step. That step runs
# after the cache step, so the variable is absent when the key is computed.
d="${tmp}/laterstep"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
make_site "${d}" beta "$(writer_steps)
      - run: cargo doc
        env:
          RUSTDOCFLAGS: \"-D warnings\""
expect 0 "step-level env on a later step is allowed" "${d}"

# --- case 10: the real workflows pass -------------------------------------
expect 0 "the repository's own workflows agree" "${repo_root}/.github/workflows"

# --- case 11: an empty baseline fails instead of vacuously agreeing -------
# Reproduces the demonstrated failure mode: renaming the column-0 `env:` key
# breaks the workflow_env parser across the board, every workflow's computed
# env block goes empty, and an empty set trivially equals every other empty
# set. Without the guard added for SMA-618 I-1, this would report agreement
# and exit 0 having verified nothing.
d="${tmp}/empty-baseline"
mkdir -p "${d}"
for name in alpha beta; do
  cat > "${d}/${name}.yml" <<YAML
name: ${name}
on:
  push:
    branches: [main]
NOTenv:
  CARGO_TERM_COLOR: always

jobs:
  build:
    runs-on: ubuntu-latest
    steps:
$(writer_steps)
      - run: cargo build
YAML
done
expect 1 "an empty computed baseline fails rather than vacuously agreeing" "${d}" \
  "env set is empty"

# --- case 12: env: declared BEFORE uses: on a rust-cache step is rejected ---
# YAML mapping keys are unordered, so this step is as valid as case 8's. A
# parser that scans forward from the `uses:` line never sees this `env:` and
# reports agreement while that job's cache key has silently diverged — which is
# exactly the drift this guard exists to catch.
d="${tmp}/stepenv-before-uses"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
make_site "${d}" beta "$(swap "$(writer_steps)" "${uses_line}" "      - env:
          CARGO_INCREMENTAL: 0
        uses: ${uses_line#*uses: }")"
expect 1 "env: before uses: on a rust-cache step fails" "${d}" "declares its own env:"

# --- case 13: two writers on one shared-key is rejected ---------------------
# Exactly one site per shared-key may save. Two writers race, and rust-cache
# does not overwrite an existing key — so the loser's thinner cache can win and
# then never be replaced, degrading silently with no red gate.
d="${tmp}/two-writers"
shared="$(swap "$(writer_steps)" "          prefix-key: v2" "          prefix-key: v2
          shared-key: metadata")"
make_site "${d}" alpha "${shared}"
make_site "${d}" beta "${shared}"
expect 1 "two writers on one shared-key fails" "${d}" "exactly one may"

# --- case 14: one writer plus readers on a shared-key is allowed ------------
d="${tmp}/one-writer"
make_site "${d}" alpha "${shared}"
make_site "${d}" beta "$(swap "$(reader_steps)" "          prefix-key: v2" "          prefix-key: v2
          shared-key: metadata")"
expect 0 "one writer plus a reader on a shared-key passes" "${d}"

# --- cases 15-20: a saving site needs the exact clean-build step ------------
# SMA-1027. Without the step, or with an `id` that does not match its `if:`,
# `main` saves old builds again, or builds cold each time, and no check fails.
needs_step="must be followed by the clean-build step"

d="${tmp}/no-clean-step"
make_site "${d}" alpha "$(swap "$(writer_steps)" "${clean_step}" "      - run: cargo build")"
expect 1 "a saving site without the clean-build step fails" "${d}" "${needs_step}"

d="${tmp}/no-id"
make_site "${d}" alpha "$(swap "$(writer_steps)" "        id: rust-cache
" "")"
expect 1 "a cache step without id: fails" "${d}" "${needs_step}"

d="${tmp}/other-if"
make_site "${d}" alpha "$(swap "$(writer_steps)" "cache-hit != 'true'" "cache-hit == 'false'")"
expect 1 "a different if: text fails" "${d}" "${needs_step}"

d="${tmp}/other-run"
make_site "${d}" alpha "$(swap "$(writer_steps)" "run: rm -rf target" "run: rm -rf target/debug")"
expect 1 "a different run: text fails" "${d}" "${needs_step}"

d="${tmp}/step-between"
make_site "${d}" alpha "$(swap "$(writer_steps)" "${clean_step}" "      - run: cargo fetch
${clean_step}")"
expect 1 "a step between the two steps fails" "${d}" "${needs_step}"

# The next job starts with the clean-build step. It must not count.
d="${tmp}/last-step"
make_site "${d}" alpha "$(swap "$(writer_steps)" "${clean_step}" "  other:
    runs-on: ubuntu-latest
    steps:
${clean_step}")"
expect 1 "a cache step as the last step of its job fails" "${d}" "${needs_step}"

# --- cases 21-24: forms that are permitted ----------------------------------
d="${tmp}/comment-above"
make_site "${d}" alpha "$(swap "$(writer_steps)" "${clean_step}" "# A comment at column 0.
    # A comment at four spaces.
      # - a comment that looks like a step
        # id: a comment that looks like a key
${clean_step}")"
expect 0 "comments above the clean-build step are permitted" "${d}"

d="${tmp}/key-order"
make_site "${d}" alpha "$(swap "$(writer_steps)" "${clean_step}" "      - run: rm -rf target
        shell: bash
        ${clean_if}")"
expect 0 "the keys of the clean-build step can be in any order" "${d}"

d="${tmp}/no-target"
make_site "${d}" alpha "$(swap "$(writer_steps)" "${clean_step}" "          cache-targets: \"false\"
      - run: cargo build")"
expect 0 "a site that does not cache target needs no clean-build step" "${d}"

d="${tmp}/never-saves"
make_site "${d}" alpha "$(reader_steps)
      - run: cargo build"
expect 0 "a site that never saves needs no clean-build step" "${d}"

# --- cases 25-26: save-if ---------------------------------------------------
# A step without save-if saves entries for pull requests.
d="${tmp}/no-save-if"
make_site "${d}" alpha "$(swap "$(writer_steps)" "
          ${main_save_if}" "")"
expect 1 "a missing save-if fails" "${d}" "save-if must be"

d="${tmp}/save-always"
make_site "${d}" alpha "$(swap "$(writer_steps)" "${main_save_if}" "save-if: true")"
expect 1 "save-if: true fails" "${d}" "save-if must be"

# --- case 27: one prefix-key at all sites -----------------------------------
# With two prefixes, a reader never finds the entry of its writer.
d="${tmp}/two-prefixes"
make_site "${d}" alpha "$(writer_steps)"
make_site "${d}" beta "$(swap "$(writer_steps)" "prefix-key: v2" "prefix-key: v1")"
expect 1 "different prefix-key values fail" "${d}" "prefix-key"

# --- case 28: a different shell: on the clean-build step --------------------
d="${tmp}/other-shell"
make_site "${d}" alpha "$(swap "$(writer_steps)" "shell: bash" "shell: sh")"
expect 1 "a different shell: text fails" "${d}" "${needs_step}"

# --- case 29: a cache step that the parser cannot read ----------------------
# A step list at four spaces is valid YAML, but the parser reads steps at six.
# The check must not pass with no row for the step (SMA-1027).
d="${tmp}/four-spaces"
make_workflow "${d}" alpha "  CARGO_TERM_COLOR: always"
cat > "${d}/beta.yml" <<'YAML'
name: beta
on:
  push:
    branches: [main]
env:
  CARGO_TERM_COLOR: always

jobs:
  build:
    runs-on: ubuntu-latest
    steps:
    # Swatinem/rust-cache v2.9.2
    - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6
    - run: cargo build
YAML
expect 1 "a step list at four spaces fails" "${d}" \
  "could not read each rust-cache step"

echo
if [[ "${failures}" == "0" ]]; then
  echo "check-cargo-profile-env-sync selftest: all cases passed"
  exit 0
fi
echo "check-cargo-profile-env-sync selftest: ${failures} case(s) failed" >&2
exit 1
