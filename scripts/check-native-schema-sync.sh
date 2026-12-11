#!/usr/bin/env bash
# check-native-schema-sync.sh — fail when the two copies of the native schema
# transform differ (SMA-848).
#
# Why: the Anthropic and the Bedrock provider crates each hold a copy of the
# closed-schema transform (`src/translate/native_schema.rs` and every file under
# `src/translate/native_schema/`). A cross-crate `include_str!` breaks
# `cargo publish`, so the code is copied. A fix in one copy must go into the
# other copy too.
#
# Rules:
#   - The two file lists must be the same.
#   - For each pair, the lines that match `^[[:space:]]*//!` are removed, and
#     the rest must be the same. All provider-specific text is in `//!` lines.
#
# Only files that git tracks count. An untracked scratch file does not.
# Set NATIVE_SCHEMA_SYNC_ROOT to run the check on another git work tree. The
# self-test does this.
#
# Exit codes: 0 in sync, 1 a difference (the diff goes to stdout).
set -euo pipefail

root="${NATIVE_SCHEMA_SYNC_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
cd "$root"

anthropic="crates/paigasus-helikon-providers-anthropic/src/translate"
bedrock="crates/paigasus-helikon-providers-bedrock/src/translate"

for dir in "$anthropic" "$bedrock"; do
  if [[ ! -f "$dir/native_schema.rs" || ! -d "$dir/native_schema" ]]; then
    echo "error: $dir/native_schema.rs or $dir/native_schema/ is missing" >&2
    exit 1
  fi
done

list_files() {
  git -C "$1" ls-files -- native_schema.rs native_schema | LC_ALL=C sort
}

anthropic_files="$(list_files "$anthropic")"
bedrock_files="$(list_files "$bedrock")"

if [[ "$anthropic_files" != "$bedrock_files" ]]; then
  echo "error: the native schema file lists differ ($anthropic vs $bedrock):"
  diff -u <(echo "$anthropic_files") <(echo "$bedrock_files") || true
  exit 1
fi

strip() {
  sed -e '/^[[:space:]]*\/\/!/d' "$1"
}

status=0
count=0
while IFS= read -r file; do
  count=$((count + 1))
  if ! diff -u --label "$anthropic/$file" --label "$bedrock/$file" \
    <(strip "$anthropic/$file") <(strip "$bedrock/$file"); then
    status=1
  fi
done <<< "$anthropic_files"

if [[ "$status" -ne 0 ]]; then
  echo "error: the native schema copies differ outside the //! lines; copy the change to both crates" >&2
  exit 1
fi

echo "native schema copies are in sync ($count files)"
