#!/usr/bin/env bash
# check-book-sync.sh — fail when the public mdBook drifts from the workspace
# (SMA-545).
#
# Why: the book and the root README sit next to the workspace and nothing
# compares them. After each release or each new crate the install snippets
# carry an old version, the lists miss a new item, and the prose keeps an old
# count. This check finds the guarded kinds of drift in the PR that causes them.
#
# Rules (the scanned set is every `docs/book/src/**/*.md` page plus README.md):
#   A  No Helikon crate carries a hardcoded version. Use `cargo add <crate>`.
#      Rule A reads every line, inside and outside code fences.
#   B  Every public facade feature appears in each guarded feature list.
#   C  Every crate under `crates/` appears in each guarded crate list.
#   D  No prose gives a count of crates, adapters, providers, backends,
#      runtimes or members. Rule D reads only lines outside code fences.
#
# Rules A and D are in this file. Rules B and C use the same helpers (`finding`,
# `strip_fences`, `section_lines`, `book_files`).
#
# Known gaps (see docs/runbooks/ci-architecture.md):
#   - Rule A does not find an inline table that a line break splits.
#   - Rule D does not find "both", "the other two" or "all four".
#   - Rule D does not find a count that a line break splits.
#
# Each finding is one line:  [<rule>] <file>:<line>: <problem> — <fix>
# The check prints every finding before it exits.
#
# Set BOOK_SYNC_ROOT to run the check on another tree. The self-test does this.
#
# Exit codes: 0 in sync, 1 one or more findings.
set -euo pipefail

root="${BOOK_SYNC_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
cd "$root"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
: > "$tmp/findings"
: > "$tmp/unclosed_seen"

# finding <rule> <file> <line> <problem> <fix>
# The state is in files, because a caller can run this inside a pipeline.
finding() {
  printf '[%s] %s:%s: %s — %s\n' "$1" "$2" "$3" "$4" "$5" >> "$tmp/findings"
}

# book_files: the book pages, one path per line, in a fixed order.
book_files() {
  find docs/book/src -type f -name '*.md' | LC_ALL=C sort
}

# strip_fences <file>: print "<line-number><TAB><text>" for each line outside
# code fences. A trailing carriage return is removed. A fence that stays open at
# the end of the file is one finding (once per file).
strip_fences() {
  local file="$1" marker
  marker="$tmp/unclosed.$$"
  rm -f "$marker"
  awk -v marker="$marker" '
    {
      line = $0
      sub(/\r$/, "", line)
      if (match(line, /^[[:space:]]*(```|~~~)/)) {
        m = substr(line, RSTART, RLENGTH)
        sub(/^[[:space:]]*/, "", m)
        c = substr(m, 1, 1)
        if (!infence) { infence = 1; fch = c; opened = NR }
        else if (c == fch) { infence = 0 }
        next
      }
      if (infence) next
      printf "%d\t%s\n", NR, line
    }
    END { if (infence) print opened > marker }
  ' "$file"
  if [[ -s "$marker" ]]; then
    if ! grep -qxF "$file" "$tmp/unclosed_seen"; then
      echo "$file" >> "$tmp/unclosed_seen"
      finding D "$file" "$(cat "$marker")" "unclosed code fence" "close the fence"
    fi
  fi
  rm -f "$marker"
}

# section_lines <file> <heading-text> [<tag>]: print "<line-number><TAB><text>"
# for the lines under the exact heading line, up to the next heading of the same
# or a higher level. Fences are respected. A missing heading is a finding with
# the tag (default B).
section_lines() {
  local file="$1" heading="$2" tag="${3:-B}" rc=0
  strip_fences "$file" | awk -v want="$heading" '
    {
      i = index($0, "\t")
      n = substr($0, 1, i - 1)
      t = substr($0, i + 1)
      if (t ~ /^#+[[:space:]]/) {
        lvl = 0
        while (substr(t, lvl + 1, 1) == "#") lvl++
        if (found && lvl <= wlvl) { done = 1 }
        if (!found && !done && t == want) { found = 1; wlvl = lvl; next }
      }
      if (found && !done) print $0
    }
    END { if (!found) exit 3 }
  ' || rc=$?
  if [[ "$rc" -eq 3 ]]; then
    finding "$tag" "$file" 0 "missing heading '$heading'" \
      "restore the heading or update scripts/check-book-sync.sh"
  elif [[ "$rc" -ne 0 ]]; then
    return "$rc"
  fi
}

# --- the scanned set --------------------------------------------------------

book_list="$(book_files)"
book_count=0
if [[ -n "$book_list" ]]; then
  book_count="$(printf '%s\n' "$book_list" | wc -l | tr -d ' ')"
fi

if [[ ! -f docs/book/src/introduction.md ]]; then
  finding A docs/book/src/introduction.md 0 \
    "the book has no introduction.md, so the check would read nothing" \
    "run the check from the repository root or restore the page"
elif [[ "$book_count" -lt 10 ]]; then
  finding A docs/book/src/introduction.md 0 \
    "the book has only $book_count pages (fewer than 10)" \
    "run the check from the repository root or restore the pages"
fi

scan_list="$book_list"
if [[ -f README.md ]]; then
  scan_list="${scan_list:+$scan_list
}README.md"
fi

# --- Rule A: no Helikon version pins -----------------------------------------

re_a_toml='(^|[^[:alnum:]_-])paigasus-helikon[-a-z]*[[:space:]]*=[[:space:]]*("|\{[^}]*version)'
re_a_header='\[(dev-|build-)?dependencies\.paigasus-helikon[-a-z]*\]'
re_a_cargo='paigasus-helikon[-a-z]*@[0-9]|--vers(ion)?'

rule_a() {
  local file="$1" n
  {
    grep -nE "$re_a_toml" "$file" || true
    grep -nE "$re_a_header" "$file" || true
    grep -nE 'cargo (add|install)' "$file" | grep -E "$re_a_cargo" || true
  } | cut -d: -f1 | LC_ALL=C sort -un | while IFS= read -r n; do
    finding A "$file" "$n" "hardcoded Helikon version" \
      "use 'cargo add <crate>' with no version (the reader gets the current release)"
  done
}

# --- Rule D: no counts -------------------------------------------------------

units="two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen"
tens="twenty thirty forty fifty sixty seventy eighty ninety"
numwords=""
for w in $units $tens; do
  numwords="$numwords|$w"
done
for t in $tens; do
  for u in one two three four five six seven eight nine; do
    numwords="$numwords|$t-$u"
  done
done
numwords="${numwords#|}"
re_d="(^|[^[:alnum:]-])([0-9]+|$numwords)[[:space:]]+([[:alpha:]-]+[[:space:]]+)?(crates|adapters|providers|backends|runtimes|members)([^[:alnum:]]|\$)"

rule_d() {
  local file="$1" n m
  strip_fences "$file" | awk -v re="$re_d" '
    {
      i = index($0, "\t")
      n = substr($0, 1, i - 1)
      t = tolower(substr($0, i + 1))
      gsub(/\*+/, "", t)
      gsub(/_+ /, " ", t)
      gsub(/ _+/, " ", t)
      gsub(/^_+/, "", t)
      gsub(/_+$/, "", t)
      if (match(t, re)) {
        m = substr(t, RSTART, RLENGTH)
        sub(/^[^[:alnum:]]+/, "", m); sub(/[^[:alnum:]]+$/, "", m)
        printf "%s\t%s\n", n, m
      }
    }
  ' | while IFS="$(printf '\t')" read -r n m; do
    finding D "$file" "$n" "count in prose ('$m')" \
      "reword without a count (it goes stale when a crate is added)"
  done
}

while IFS= read -r f; do
  [[ -n "$f" && -f "$f" ]] || continue
  rule_a "$f"
  rule_d "$f"
done <<< "$scan_list"

# --- result -----------------------------------------------------------------

if [[ -s "$tmp/findings" ]]; then
  cat "$tmp/findings"
  echo "error: the mdBook is out of sync with the workspace ($(wc -l < "$tmp/findings" | tr -d ' ') finding(s))" >&2
  exit 1
fi

echo "mdBook is in sync with the workspace ($book_count book pages checked)"
