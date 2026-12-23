#!/usr/bin/env bash
# check-msrv-sync-selftest.sh — pin the contract of check-msrv-sync.sh
# (SMA-849).
#
# The self-test writes a small Cargo.toml and ci.yml in a temporary directory
# and runs the check there. It needs no git, no cargo and no network.
#
# Run: bash scripts/check-msrv-sync-selftest.sh

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="${repo_root}/scripts/check-msrv-sync.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT

failures=0
fixture="${tmp}/fixture"
manifest="${fixture}/Cargo.toml"
workflow="${fixture}/.github/workflows/ci.yml"

# make_fixture <rust-version line> <matrix line>: an empty argument leaves the
# line out.
make_fixture() {
  rm -rf "${fixture}"
  mkdir -p "${fixture}/.github/workflows"
  {
    echo '[workspace]'
    echo 'resolver = "2"'
    echo
    echo '[workspace.package]'
    echo 'edition       = "2021"'
    if [[ -n "$1" ]]; then echo "$1"; fi
    echo
    echo '[workspace.dependencies]'
    echo 'anyhow = "1"'
  } > "${manifest}"
  {
    echo 'jobs:'
    echo '  fmt:'
    echo '    steps:'
    echo '      - uses: dtolnay/rust-toolchain@0000000'
    echo '        with:'
    echo '          toolchain: stable'
    echo '  test:'
    echo '    strategy:'
    echo '      matrix:'
    echo '        os: [ubuntu-latest]'
    if [[ -n "$2" ]]; then echo "        $2"; fi
    echo '    steps:'
    echo '      - uses: dtolnay/rust-toolchain@0000000'
    echo '        with:'
    echo '          toolchain: ${{ matrix.toolchain }}'
  } > "${workflow}"
}

# expect <name> <dir> <wanted exit code> [<text>]: a failure case must give the
# text of its error line. The text proves that the intended check failed.
expect() {
  local name="$1" dir="$2" want="$3" text="${4:-}" got=0
  if [[ "${want}" -ne 0 && -z "${text}" ]]; then
    echo "FAIL ${name}: the case gives no error text"
    failures=$((failures + 1))
    return
  fi
  MSRV_SYNC_ROOT="${dir}" bash "${script}" > "${tmp}/out.txt" 2> "${tmp}/err.txt" || got=$?
  if [[ "${got}" -ne "${want}" ]]; then
    echo "FAIL ${name}: exit ${got}, wanted ${want}"
  elif [[ -n "${text}" ]] && ! grep -qF -- "error: ${text}" "${tmp}/err.txt"; then
    echo "FAIL ${name}: stderr does not contain 'error: ${text}'"
  else
    echo "ok   ${name}"
    return
  fi
  sed 's/^/     /' "${tmp}/out.txt" "${tmp}/err.txt"
  failures=$((failures + 1))
}

good_version='rust-version  = "1.95"'
good_matrix='toolchain: [stable, "1.95"]'

make_fixture "${good_version}" "${good_matrix}"
expect "the same version passes" "${fixture}" 0

make_fixture 'rust-version = "1.95.1"' 'toolchain: [stable, "1.95.1"]'
expect "the same version with a patch part passes" "${fixture}" 0

make_fixture "${good_version}" "${good_matrix}"
for file in "${manifest}" "${workflow}"; do
  awk '{ printf "%s\r\n", $0 }' "${file}" > "${tmp}/crlf"
  mv "${tmp}/crlf" "${file}"
done
expect "CRLF line endings pass" "${fixture}" 0

make_fixture "${good_version}" "${good_matrix}"
{
  echo '[workspace.metadata.other]'
  echo 'rust-version = "9.9"'
  echo
  cat "${manifest}"
} > "${tmp}/manifest"
mv "${tmp}/manifest" "${manifest}"
expect "a rust-version in a table before [workspace.package] is ignored" "${fixture}" 0

make_fixture "${good_version}" "${good_matrix}"
{
  echo
  echo '[workspace.metadata.other]'
  echo 'rust-version = "9.9"'
} >> "${manifest}"
expect "a rust-version in a table after [workspace.package] is ignored" "${fixture}" 0

make_fixture "${good_version}" 'toolchain: [stable, "1.94"]'
expect "a different version fails" "${fixture}" 1 \
  "rust-version in Cargo.toml is 1.95, but the ci.yml matrix uses 1.94"

make_fixture '' "${good_matrix}"
expect "a missing rust-version fails" "${fixture}" 1 \
  "[workspace.package] rust-version in Cargo.toml is missing or not a version: ''"

make_fixture 'rust-version = ""' "${good_matrix}"
expect "an empty rust-version fails" "${fixture}" 1 \
  "[workspace.package] rust-version in Cargo.toml is missing or not a version: ''"

# The version in the comment is not the declared value.
make_fixture "rust-version = '1.95' # before: \"1.94\"" 'toolchain: [stable, "1.94"]'
expect "a version in a comment is not the declared version" "${fixture}" 1 \
  "[workspace.package] rust-version in Cargo.toml is missing or not a version: ''"

make_fixture "${good_version}" 'toolchain: [stable]'
expect "a matrix without an MSRV entry fails" "${fixture}" 1 \
  "expected exactly one entry in double quotes other than stable in the ci.yml matrix, found: ''"

make_fixture "${good_version}" 'toolchain: [stable, ""]'
expect "an empty MSRV entry fails" "${fixture}" 1 \
  "the MSRV entry in the ci.yml matrix is not a version: ''"

# YAML reads an entry without quotes as a number, so 1.100 becomes 1.1.
make_fixture "${good_version}" 'toolchain: [stable, 1.95]'
expect "an MSRV entry without quotes fails" "${fixture}" 1 \
  "expected exactly one entry in double quotes other than stable in the ci.yml matrix, found: '1.95'"

make_fixture "${good_version}" 'toolchain: [stable, "1.94", "1.95"]'
expect "two MSRV entries fail" "${fixture}" 1 \
  "expected exactly one entry in double quotes other than stable in the ci.yml matrix, found: '\"1.94\""

make_fixture "${good_version}" ''
expect "a missing matrix line fails" "${fixture}" 1 \
  "expected exactly one 'toolchain: [' line in ci.yml, found 0"

make_fixture "${good_version}" "${good_matrix}"
echo "        ${good_matrix}" >> "${workflow}"
expect "two matrix lines fail" "${fixture}" 1 \
  "expected exactly one 'toolchain: [' line in ci.yml, found 2"

make_fixture "${good_version}" "${good_matrix}"
rm "${workflow}"
expect "a missing ci.yml fails" "${fixture}" 1 \
  "${workflow} is missing"

if [[ "${failures}" -ne 0 ]]; then
  echo "${failures} self-test case(s) failed" >&2
  exit 1
fi
echo "all MSRV sync self-test cases passed"
