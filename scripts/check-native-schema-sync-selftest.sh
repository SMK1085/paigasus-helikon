#!/usr/bin/env bash
# check-native-schema-sync-selftest.sh — pin the contract of
# check-native-schema-sync.sh (SMA-848).
#
# The self-test builds a small git repository in a temporary directory and runs
# the check there. It needs no cargo and no network.
#
# Run: bash scripts/check-native-schema-sync-selftest.sh

set -euo pipefail

# Keep the git commands on the fixture repository. A caller such as a git hook
# can set these variables, and `git -C` does not override them. The check runs
# as a child process, so it inherits the cleared environment.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="${repo_root}/scripts/check-native-schema-sync.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT

failures=0

anthropic="crates/paigasus-helikon-providers-anthropic/src/translate"
bedrock="crates/paigasus-helikon-providers-bedrock/src/translate"

# make_fixture <dir>: two tracked copies. They differ only in a `//!` line.
make_fixture() {
  local dir="$1" side
  rm -rf "${dir}"
  mkdir -p "${dir}"
  git -C "${dir}" init -q
  for side in "${anthropic}" "${bedrock}"; do
    mkdir -p "${dir}/${side}/native_schema"
    {
      echo "//! Module for the ${side%%/src*} crate."
      echo "pub mod a;"
    } > "${dir}/${side}/native_schema.rs"
    {
      echo "//! File a for the ${side%%/src*} crate."
      echo "pub fn a() -> u32 { 1 }"
    } > "${dir}/${side}/native_schema/a.rs"
  done
  git -C "${dir}" add -A
}

# expect <name> <dir> <wanted exit code>
expect() {
  local name="$1" dir="$2" want="$3" got=0
  NATIVE_SCHEMA_SYNC_ROOT="${dir}" bash "${script}" > "${tmp}/out.txt" 2>&1 || got=$?
  if [[ "${got}" -eq "${want}" ]]; then
    echo "ok   ${name}"
  else
    echo "FAIL ${name}: exit ${got}, wanted ${want}"
    sed 's/^/     /' "${tmp}/out.txt"
    failures=$((failures + 1))
  fi
}

fixture="${tmp}/fixture"

make_fixture "${fixture}"
expect "copies that differ only in //! lines pass" "${fixture}" 0

make_fixture "${fixture}"
echo "pub fn changed() {}" >> "${fixture}/${bedrock}/native_schema/a.rs"
git -C "${fixture}" add -A
expect "a changed non-//! line fails" "${fixture}" 1

make_fixture "${fixture}"
echo "pub fn b() {}" > "${fixture}/${bedrock}/native_schema/b.rs"
git -C "${fixture}" add -A
expect "a tracked file on one side fails" "${fixture}" 1

make_fixture "${fixture}"
echo "pub fn scratch() {}" > "${fixture}/${bedrock}/native_schema/scratch.rs"
expect "an untracked file on one side is ignored" "${fixture}" 0

make_fixture "${fixture}"
rm "${fixture}/${anthropic}/native_schema/a.rs" "${fixture}/${bedrock}/native_schema/a.rs"
expect "a tracked file that is missing on both sides fails" "${fixture}" 1

if [[ "${failures}" -ne 0 ]]; then
  echo "${failures} self-test case(s) failed" >&2
  exit 1
fi
echo "all native schema sync self-test cases passed"
