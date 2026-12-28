#!/usr/bin/env bash
# check-ready-now-sync.sh — fail when the two copies of the private helper
# `poll_ready_now` differ (SMA-1000).
#
# Why: `paigasus-helikon-core` and `paigasus-helikon-runtime-tokio` each hold a
# copy of `src/ready_now.rs`. A shared item would add public API to core, and a
# cross-crate `include_str!` breaks `cargo publish`. A fix in one copy must go
# into the other copy too.
#
# Rule: the header is the block of `//!` lines at the start of the file. The
# check ignores only the header. All other bytes must be the same, also a
# `//!` line that comes later.
#
# Set READY_NOW_SYNC_ROOT to run the check on another directory. The self-test
# does this.
#
# Exit codes: 0 in sync, 1 a difference (the diff goes to stdout), a file that
# cannot be read, or a file that has no `fn poll_ready_now`.
set -euo pipefail

root="${READY_NOW_SYNC_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
cd "$root"

self="scripts/check-ready-now-sync.sh"
core="crates/paigasus-helikon-core/src/ready_now.rs"
tokio="crates/paigasus-helikon-runtime-tokio/src/ready_now.rs"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# write_body <file> <output>: write the file without its header. `tail` keeps
# a missing newline at the end of the file; awk and sed can add one.
write_body() {
  local file="$1" out="$2" header
  if [[ ! -f "$file" || ! -r "$file" ]]; then
    echo "error: cannot read $file; if you moved or removed a copy, update or remove $self" >&2
    exit 1
  fi
  header="$(awk '!/^\/\/!/ { exit } { n++ } END { print n + 0 }' "$file")"
  tail -n "+$((header + 1))" "$file" > "$out"
  # Without this rule, two empty bodies compare as equal.
  if ! grep -q 'fn poll_ready_now' "$out"; then
    echo "error: no fn poll_ready_now in $file; if you renamed the function, update $self" >&2
    exit 1
  fi
}

write_body "$core" "$tmp/core"
write_body "$tokio" "$tmp/tokio"

if ! diff -u --label "$core" --label "$tokio" "$tmp/core" "$tmp/tokio"; then
  echo "error: the ready_now copies differ after the //! header; copy the change to the other crate" >&2
  echo "note: the line numbers in the diff count from the end of the header" >&2
  exit 1
fi

echo "ready_now copies are in sync"
