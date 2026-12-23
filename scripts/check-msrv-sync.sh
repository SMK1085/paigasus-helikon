#!/usr/bin/env bash
# check-msrv-sync.sh — fail when the MSRV legs of ci.yml do not use the
# `rust-version` that the workspace declares (SMA-849).
#
# Why: the version is in two files. `[workspace.package] rust-version` in the
# root Cargo.toml is the declaration. The `toolchain:` matrix of the `test` job
# in ci.yml selects the compiler. If only one of them changes, the legs test a
# version that the workspace does not declare.
#
# Rules:
#   - The value of `rust-version` is in double quotes.
#   - ci.yml has exactly one `toolchain: [...]` line.
#   - That line has exactly one entry other than `stable`, in double quotes.
#     YAML reads an entry without quotes as a number, so 1.100 becomes 1.1.
#   - The entry and `rust-version` are the same text.
#
# This is a line parser, not a TOML or YAML parser. It needs the matrix on one
# line. The self-test pins the forms that it accepts.
#
# Set MSRV_SYNC_ROOT to run the check on another directory. The self-test does
# this.
#
# Exit codes: 0 in sync, 1 a difference or an input that the check cannot read.
set -euo pipefail

root="${MSRV_SYNC_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
manifest="$root/Cargo.toml"
workflow="$root/.github/workflows/ci.yml"

fail() {
  echo "error: $1" >&2
  exit 1
}

for file in "$manifest" "$workflow"; do
  [[ -f "$file" ]] || fail "$file is missing"
done

version_re='^[0-9]+\.[0-9]+(\.[0-9]+)?$'

declared="$(tr -d '\r' < "$manifest" | awk '
  /^\[/ { in_table = ($0 ~ /^\[workspace\.package\]/) }
  in_table && /^rust-version[[:space:]]*=[[:space:]]*"/ { split($0, part, "\""); print part[2] }
')"
[[ "$declared" =~ $version_re ]] \
  || fail "[workspace.package] rust-version in Cargo.toml is missing or not a version: '$declared'"

# grep exits 1 when no line matches. The count below reports that case.
lines="$(tr -d '\r' < "$workflow" | grep -E '^[[:space:]]*toolchain: \[' || true)"
count="$(printf '%s' "$lines" | grep -c '' || true)"
[[ "$count" -eq 1 ]] || fail "expected exactly one 'toolchain: [' line in ci.yml, found $count"

# One entry per line, without `stable`.
entries="$(printf '%s\n' "$lines" \
  | sed -e 's/^[^[]*\[//' -e 's/\].*$//' \
  | tr ',' '\n' \
  | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' \
  | grep -vx 'stable' || true)"
quoted_re='^"([^"]*)"$'
[[ "$entries" =~ $quoted_re ]] \
  || fail "expected exactly one entry in double quotes other than stable in the ci.yml matrix, found: '$entries'"
leg="${BASH_REMATCH[1]}"
[[ "$leg" =~ $version_re ]] || fail "the MSRV entry in the ci.yml matrix is not a version: '$leg'"

[[ "$declared" == "$leg" ]] \
  || fail "rust-version in Cargo.toml is $declared, but the ci.yml matrix uses $leg; change them together"

echo "MSRV is in sync ($declared)"
