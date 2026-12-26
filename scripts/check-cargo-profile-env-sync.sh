#!/usr/bin/env bash
# Requires bash >= 4.0 (mapfile). On macOS: `brew install bash`.
# check-cargo-profile-env-sync.sh — assert the cargo-visible environment is
# uniform across every workflow that uses Swatinem/rust-cache.
#
# SMA-618. rust-cache hashes every environment variable whose name begins with
# CARGO, CC, CFLAGS, CXX, CMAKE or RUST into the cache key, alongside the rustc
# version (src/config.ts at the pinned SHA). Two jobs meant to share a cache
# entry share it only while they declare byte-identical values for all of them.
#
# Drift fails nothing on its own: the keys simply diverge, an extra
# multi-gigabyte entry appears, the repository crosses GitHub's 10 GB cache
# limit (the default, enforced at 10 GiB; SMA-618 chose not to pay to raise
# it), LRU eviction resumes, and CI legs start running
# cold on a random rotation — the exact condition SMA-618 exists to remove,
# returning silently and with no red gate. This script is the red gate.
#
# Assertions on the cargo-visible environment:
#
#   1. Every workflow containing a `Swatinem/rust-cache` step declares an
#      identical set of *workflow-level* `env:` entries whose names match the
#      hashed prefixes above.
#   2. No such workflow declares a matching variable at *job* level, and no
#      rust-cache step carries its own `env:`. Job-level env is in scope when
#      the cache step runs; step-level env on a *different* step is not, which
#      is why RUSTDOCFLAGS on ci.yml's `docs` job (set on the `cargo doc` step,
#      which runs after the cache step) is legitimate and is not flagged.
#
# Assertions on the form of each rust-cache site (SMA-1027):
#
#   3. Each shared-key has at most one site that can save, and all its sites
#      declare the same cache-targets and cache-directories.
#   4. Each save-if is the `main` expression or a literal `false`. A step
#      without save-if saves entries for pull requests.
#   5. A step that can save and that caches `target` has `id: rust-cache`, and
#      the next step of its job has the exact `if:`, `shell:` and `run:` text of
#      the clean-build step. rust-cache keeps artifacts by crate name. Thus,
#      without this step, `main` saves old builds again after a partial match.
#   6. All sites declare the same prefix-key. With two prefixes, a reader never
#      finds the entry of its writer.
#   7. The parser reads each rust-cache step: one row for each non-comment line
#      that contains `Swatinem/rust-cache@`.
#
# Limit of assertion 5: only the `if:`, `shell:` and `run:` of the clean-build
# step are examined. Other keys on that step, such as `working-directory:`, are
# not examined.
#
# Known limitation, accepted for the same reason check-advisory-ignore-sync.sh
# accepts its own: this is a line-oriented parser, not a YAML parser. It depends
# on the repository's existing workflow formatting — a top-level `env:` at
# column 0 with entries at two spaces, jobs at two spaces with `env:` at four,
# steps at six with `env:` at eight. Reformatting the workflows means updating
# this script with them. scripts/check-cargo-profile-env-sync-selftest.sh pins
# that contract; run it after any change here.
#
# Assertion 2 is deliberately conservative: it flags job-level matches in *any*
# job of a cache-bearing workflow, not only in jobs that themselves have a cache
# step. A false positive costs one comment; a false negative costs the budget.
#
# Escape hatch: a workflow that legitimately needs a divergent cargo-visible
# variable is listed in NON_SHARING below, with a comment saying why.
#
# Usage: bash scripts/check-cargo-profile-env-sync.sh [WORKFLOW_DIR]
#   exit 0 — agreement
#   exit 1 — drift (the failure this guards)
#   exit 2 — usage or environment error

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
workflow_dir="${1:-${repo_root}/.github/workflows}"

# Workflows exempted from assertion 1. Empty today; add an entry with a reason
# rather than loosening the prefix list.
NON_SHARING=()

# The prefixes rust-cache hashes. Keep in step with src/config.ts at the pinned
# SHA; a prefix added upstream and missed here is a silent hole in the guard.
HASHED_PREFIX_RE='^(CARGO|CC|CFLAGS|CXX|CMAKE|RUST)'

if [[ ! -d "${workflow_dir}" ]]; then
  echo "error: workflow directory not found: ${workflow_dir}" >&2
  exit 2
fi

is_exempt() {
  local needle="$1" w
  for w in ${NON_SHARING[@]+"${NON_SHARING[@]}"}; do
    [[ "${w}" == "${needle}" ]] && return 0
  done
  return 1
}

# Emit the workflow-level env entries matching the hashed prefixes, sorted.
# The block runs from a column-0 `env:` to the next column-0 token.
workflow_env() {
  awk '
    /^env:[[:space:]]*$/ { inblock = 1; next }
    inblock && /^[^[:space:]#]/ { inblock = 0 }
    inblock && /^  [A-Za-z_][A-Za-z0-9_]*:/ { sub(/^  /, ""); print }
  ' "$1" | grep -E "${HASHED_PREFIX_RE}" | sort || true
}

# Emit job-level env entry NAMES matching the hashed prefixes (assertion 2a).
job_env_names() {
  awk '
    /^    env:[[:space:]]*$/ { inblock = 1; next }
    inblock && /^ {0,4}[^ #]/ { inblock = 0 }
    inblock && /^      [A-Za-z_][A-Za-z0-9_]*:/ {
      sub(/^      /, ""); sub(/:.*$/, ""); print
    }
  ' "$1" | grep -E "${HASHED_PREFIX_RE}" | sort -u || true
}

# Emit a marker line per rust-cache step that carries its own env: (2b).
#
# This buffers each step block and inspects it as a whole rather than scanning
# forward from the `uses:` line. YAML mapping keys are unordered, so
#
#     - env:
#         CARGO_INCREMENTAL: 0
#       uses: Swatinem/rust-cache@...
#
# is a perfectly valid step, and a scan that starts at the `uses:` line never
# sees that `env:` — the variable silently diverges that job's cache key while
# this guard reports agreement. A step block runs from a `-` item at six spaces
# until the next such item or the first non-blank line indented less than six.
cache_step_env() {
  awk '
    function indent(s,   n) { n = 0; while (substr(s, n + 1, 1) == " ") n++; return n }
    function flush() {
      if (has_cache && has_env) {
        print FILENAME ": a Swatinem/rust-cache step declares its own env:"
      }
      has_cache = 0; has_env = 0
    }
    /^      - / { flush(); instep = 1 }
    instep && $0 !~ /^[[:space:]]*$/ && indent($0) < 6 && $0 !~ /^      - / {
      flush(); instep = 0
    }
    instep && /Swatinem\/rust-cache@/ { has_cache = 1 }
    # `env:` as a later key of the step, at eight spaces.
    instep && indent($0) == 8 && $0 ~ /^ *env:[[:space:]]*$/ { has_env = 1 }
    # `env:` as the FIRST key of the step, where it shares the `- ` item line
    # and therefore sits at six spaces. Missing this was the original bug.
    instep && $0 ~ /^      - env:[[:space:]]*$/ { has_env = 1 }
    END { flush() }
  ' "$1" || true
}

# Emit one TSV row per rust-cache step: shared-key, save-if, cache-targets,
# cache-directories, id, prefix-key, then the if:, shell: and run: of the next
# step in the same job. Empty fields become "-". Same whole-block buffering as
# cache_step_env, and for the same reason: YAML mapping keys are unordered.
#
# The row of a cache step is held until the next step block ends. A line that is
# indented less than six ends the job, and thus ends the search (SMA-1027).
# Comment lines are skipped first, so that a comment is not a step, a key, or
# the end of a job.
cache_step_inputs() {
  awk -v OFS='\t' '
    function indent(s,   n) { n = 0; while (substr(s, n + 1, 1) == " ") n++; return n }
    function val(line,   v) { sub(/^[^:]*:[[:space:]]*/, "", line); gsub(/^["\x27]|["\x27]$/, "", line); return line }
    # The exact text after "key: ". val() would remove the last quote of an if:.
    function raw(line) { sub(/^[^:]*: /, "", line); return line }
    function field(v) { return v == "" ? "-" : v }
    function emit(nif, nsh, nrun) {
      if (held != "") print held, field(nif), field(nsh), field(nrun), FILENAME
      held = ""
    }
    # End the current step block.
    function flush() {
      if (instep) {
        emit(sif, ssh, srun)
        if (has_cache) {
          held = field(sk) OFS field(si) OFS field(ct) OFS field(cd) OFS field(id) OFS field(pk)
        }
      }
      instep = 0; has_cache = 0
      sk = ""; si = ""; ct = ""; cd = ""; id = ""; pk = ""; sif = ""; ssh = ""; srun = ""
    }
    /^[[:space:]]*#/ { next }
    /^[[:space:]]*$/ { next }
    indent($0) < 6 { flush(); emit(); next }
    /^      - / { flush(); instep = 1 }
    !instep { next }
    {
      # Give the first key of a step the same indent as its other keys.
      line = $0
      sub(/^      - /, "        ", line)
    }
    line ~ /Swatinem\/rust-cache@/      { has_cache = 1 }
    line ~ /^ *shared-key:/             { sk = val(line) }
    line ~ /^ *save-if:/                { si = val(line) }
    line ~ /^ *cache-targets:/          { ct = val(line) }
    line ~ /^ *cache-directories:/      { cd = val(line) }
    line ~ /^ *prefix-key:/             { pk = val(line) }
    line ~ /^        id:/               { id = val(line) }
    line ~ /^        if:/               { sif = raw(line) }
    line ~ /^        shell:/            { ssh = raw(line) }
    line ~ /^        run:/              { srun = raw(line) }
    END { flush(); emit() }
  ' "$1" || true
}

mapfile -t all_workflows < <(find "${workflow_dir}" -maxdepth 1 \( -name '*.yml' -o -name '*.yaml' \) | sort)
if [[ "${#all_workflows[@]}" == "0" ]]; then
  echo "error: no workflow files in ${workflow_dir}" >&2
  exit 2
fi

cached=()
for f in "${all_workflows[@]}"; do
  grep -q 'Swatinem/rust-cache@' "${f}" && cached+=("${f}")
done

if [[ "${#cached[@]}" == "0" ]]; then
  echo "error: no workflow uses Swatinem/rust-cache; this guard is misplaced" >&2
  exit 2
fi

problems=()

# --- assertion 1: identical workflow-level cargo-visible env ---------------
baseline=""
baseline_file=""
for f in "${cached[@]}"; do
  name="$(basename "${f}")"
  is_exempt "${name}" && continue
  env_block="$(workflow_env "${f}")"
  if [[ -z "${baseline_file}" ]]; then
    baseline="${env_block}"
    baseline_file="${name}"
    continue
  fi
  if [[ "${env_block}" != "${baseline}" ]]; then
    problems+=("${name}: workflow-level cargo-visible env differs from ${baseline_file}")
    problems+=("  ${baseline_file}: $(printf '%s' "${baseline}"  | tr '\n' ' ')")
    problems+=("  ${name}: $(printf '%s' "${env_block}" | tr '\n' ' ')")
  fi
done

if [[ -z "${baseline}" ]]; then
  {
    echo "error: the computed cargo-visible workflow-level env set is empty"
    echo "across all ${#cached[@]} cache-bearing workflow(s)"
    echo
    echo "That is not a state this repository can legitimately reach — every"
    echo "cache-bearing workflow declares at least CARGO_TERM_COLOR at"
    echo "workflow level. An empty set almost always means the line-oriented"
    echo "parser above has stopped matching the real files — most likely a"
    echo "workflow reformat, or the workflow directory having moved — rather"
    echo "than the env having actually gone empty. Run"
    echo "scripts/check-cargo-profile-env-sync-selftest.sh to confirm the"
    echo "parser still parses."
  } >&2
  exit 1
fi

# --- assertion 2: no job-level, and none on the cache step ----------------
for f in "${cached[@]}"; do
  name="$(basename "${f}")"
  while IFS= read -r var; do
    [[ -n "${var}" ]] || continue
    problems+=("${name}: job-level env '${var}' is inside the cache key; move it to the workflow-level env: block")
  done < <(job_env_names "${f}")
  while IFS= read -r hit; do
    [[ -n "${hit}" ]] || continue
    problems+=("${name}: a Swatinem/rust-cache step declares its own env:; it is hashed into that job's key alone")
  done < <(cache_step_env "${f}")
done

# --- assertions 4 to 6: the form of each rust-cache site ------------------
# The expected texts of the save-if value and the clean-build step (SMA-1027).
main_save_if="\${{ github.ref == 'refs/heads/main' }}"
clean_if="github.ref == 'refs/heads/main' && steps.rust-cache.outputs.cache-hit != 'true'"
clean_shell="bash"
clean_run="rm -rf target"

declare -a sk_rows=()
prefix_first=""
prefix_first_file=""
for f in "${cached[@]}"; do
  name="$(basename "${f}")"
  # A reformat or an awk failure can give no row for a step. The assertions
  # below would then pass with nothing to examine, so compare the counts first.
  rows="$(cache_step_inputs "${f}")"
  parsed="$(grep -c . <<< "${rows}" || true)"
  written="$(grep -v '^[[:space:]]*#' "${f}" | grep -c 'Swatinem/rust-cache@' || true)"
  if [[ "${parsed}" != "${written}" ]]; then
    problems+=("${name}: could not read each rust-cache step (${written} in the file, ${parsed} read)")
  fi
  while IFS=$'\t' read -r sk si ct cd id pk next_if next_shell next_run _; do
    [[ -n "${sk:-}" ]] || continue

    if [[ "${si}" != "false" && "${si}" != "${main_save_if}" ]]; then
      problems+=("${name}: save-if must be ${main_save_if} or false, but it is '${si}'")
    fi

    if [[ "${si}" != "false" && "${ct}" != "false" ]]; then
      if [[ "${id}" != "rust-cache" || "${next_if}" != "${clean_if}" ||
            "${next_shell}" != "${clean_shell}" || "${next_run}" != "${clean_run}" ]]; then
        problems+=("${name}: a rust-cache step that saves target needs 'id: rust-cache' and must be followed by the clean-build step (if: ${clean_if}; shell: ${clean_shell}; run: ${clean_run})")
      fi
    fi

    if [[ -z "${prefix_first_file}" ]]; then
      prefix_first="${pk}"
      prefix_first_file="${name}"
    elif [[ "${pk}" != "${prefix_first}" ]]; then
      problems+=("${name}: prefix-key '${pk}' differs from '${prefix_first}' in ${prefix_first_file}; all sites need the same value")
    fi

    [[ "${sk}" != "-" ]] || continue
    sk_rows+=("${sk}"$'\t'"${si}"$'\t'"${ct}"$'\t'"${cd}"$'\t'"${name}")
  done <<< "${rows}"
done

# --- assertion 3: one writer, and one path list, per shared-key -----------
# rust-cache never overwrites an existing key, so a second writer that finishes
# first can install a thinner cache that is then never replaced. And
# @actions/cache folds the cached path list into the cache *version*, so two
# sites sharing a key with different cache-targets/cache-directories silently
# miss each other rather than sharing.
if [[ "${#sk_rows[@]}" -gt 0 ]]; then
  while IFS= read -r key; do
    [[ -n "${key}" ]] || continue
    writers=0; writer_names=""; paths=""; paths_first=""; mismatch=""
    for row in "${sk_rows[@]}"; do
      IFS=$'\t' read -r sk si ct cd wf <<< "${row}"
      [[ "${sk}" == "${key}" ]] || continue
      if [[ "${si}" != "false" ]]; then
        writers=$((writers + 1)); writer_names+=" ${wf}"
      fi
      paths="${ct}|${cd}"
      if [[ -z "${paths_first}" ]]; then paths_first="${paths}"
      elif [[ "${paths}" != "${paths_first}" ]]; then mismatch="${wf}"; fi
    done
    if [[ "${writers}" -gt 1 ]]; then
      problems+=("shared-key '${key}': ${writers} sites may save (${writer_names# }) — exactly one may; the rest need a literal 'save-if: false'")
    fi
    if [[ -n "${mismatch}" ]]; then
      problems+=("shared-key '${key}': ${mismatch} declares different cache-targets/cache-directories than its peers; the cached path list is part of the cache version, so they would not share")
    fi
  done < <(printf '%s\n' "${sk_rows[@]}" | cut -f1 | sort -u)
fi

if [[ "${#problems[@]}" == "0" ]]; then
  echo "cargo-visible workflow env agrees across ${#cached[@]} cache-bearing workflow(s)"
  printf '%s' "${baseline}" | sed 's/^/  /'
  echo
  exit 0
fi

{
  echo "error: the rust-cache sites are not in the required form"
  echo
  printf '  %s\n' "${problems[@]}"
  echo
  echo "Such a difference fails nothing else. It can split a shared cache entry,"
  echo "or make entries grow, until the repository is over GitHub's 10 GB limit."
  echo "See docs/runbooks/ci-architecture.md -> Actions cache budget."
} >&2

exit 1
