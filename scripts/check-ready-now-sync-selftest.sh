#!/usr/bin/env bash
# check-ready-now-sync-selftest.sh — pin the contract of
# check-ready-now-sync.sh (SMA-1000).
#
# The self-test writes two small copies in a temporary directory and runs the
# check there. It needs no git, no cargo and no network.
#
# Run: bash scripts/check-ready-now-sync-selftest.sh

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="${repo_root}/scripts/check-ready-now-sync.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT

failures=0
# The space in the path is deliberate: it finds a missing quote in the check.
fixture="${tmp}/fix ture"
core_path="crates/paigasus-helikon-core/src/ready_now.rs"
tokio_path="crates/paigasus-helikon-runtime-tokio/src/ready_now.rs"
core="${fixture}/${core_path}"
tokio="${fixture}/${tokio_path}"

write_body() {
  echo
  echo 'use std::pin::Pin;'
  echo
  echo '/// Poll a stream.'
  echo 'pub(crate) fn poll_ready_now() -> u32 {'
  echo '    1'
  echo '}'
}

# make_fixture: two copies with the same body. The headers have a different
# text and a different length.
make_fixture() {
  rm -rf "${fixture}"
  mkdir -p "$(dirname "${core}")" "$(dirname "${tokio}")"
  {
    echo '//! Poll a stream.'
    write_body
  } > "${core}"
  {
    echo '//! Poll a stream.'
    echo '//!'
    echo '//! A copy of the helper in core.'
    echo '//! The two copies must stay the same.'
    write_body
  } > "${tokio}"
}

# expect <name> <wanted exit code> [<text>]: a failure case must give the text
# of its error line. The text proves that the intended check failed.
expect() {
  local name="$1" want="$2" text="${3:-}" got=0
  if [[ "${want}" -ne 0 && -z "${text}" ]]; then
    echo "FAIL ${name}: the case gives no error text"
    failures=$((failures + 1))
    return
  fi
  READY_NOW_SYNC_ROOT="${fixture}" bash "${script}" > "${tmp}/out.txt" 2> "${tmp}/err.txt" || got=$?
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

differ="the ready_now copies differ"

make_fixture
expect "copies that differ only in the header pass" 0

make_fixture
echo '// changed' >> "${core}"
expect "a changed line in the core copy fails" 1 "${differ}"

make_fixture
echo '// changed' >> "${tokio}"
expect "a changed line in the runtime-tokio copy fails" 1 "${differ}"

make_fixture
echo '//! late' >> "${tokio}"
expect "a //! line after the header fails" 1 "${differ}"

make_fixture
sed 's/^    1$/  1/' "${core}" > "${tmp}/edited"
mv "${tmp}/edited" "${core}"
expect "a change in whitespace only fails" 1 "${differ}"

make_fixture
printf '%s' "$(cat "${tokio}")" > "${tmp}/edited"
mv "${tmp}/edited" "${tokio}"
expect "a missing newline at the end of one copy fails" 1 "${differ}"

make_fixture
rm "${core}"
expect "a missing core copy fails" 1 "cannot read ${core_path}"

make_fixture
rm "${tokio}"
expect "a missing runtime-tokio copy fails" 1 "cannot read ${tokio_path}"

make_fixture
rm "${core}"
mkdir "${core}"
expect "a directory in place of a copy fails" 1 "cannot read ${core_path}"

make_fixture
echo '//! Header only.' > "${core}"
echo '//! Header only.' > "${tokio}"
expect "two copies with a header only fail" 1 "no fn poll_ready_now in ${core_path}"

make_fixture
for file in "${core}" "${tokio}"; do
  sed 's/fn poll_ready_now/fn other_name/' "${file}" > "${tmp}/edited"
  mv "${tmp}/edited" "${file}"
done
expect "a renamed function in both copies fails" 1 "no fn poll_ready_now in ${core_path}"

if [[ "${failures}" -ne 0 ]]; then
  echo "${failures} self-test case(s) failed" >&2
  exit 1
fi
echo "all ready_now sync self-test cases passed"
