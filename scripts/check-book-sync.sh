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
# All four rules are in this file and use the same helpers (`finding`,
# `strip_fences`, `section_lines`, `book_files`).
#
# Known gaps (see docs/runbooks/ci-architecture.md):
#   - Rule A does not find a multi-line inline TOML table.
#   - Rule D does not find "both", "the other two" or "all four".
#   - Rule D does not find a count that a line break splits.
#   - Rule D does not find a count in inline code, for example `21` crates.
#   - Rule D also flags a number before a listed noun that is not a count
#     (for example "edition 2024 crates"). Reword the sentence.
#   - Rules B and C check presence only: a duplicate list item is not flagged.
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

section_missing=0
vacuous=0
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
  [[ -d docs/book/src ]] || return 0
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
        rest = substr(line, RSTART + RLENGTH - 3)
        n = 0
        while (substr(rest, n + 1, 1) == c) n++
        rest = substr(rest, n + 1)
        if (!infence) { infence = 1; fch = c; flen = n; opened = NR }
        else if (c == fch && n >= flen && rest ~ /^[[:space:]]*$/) { infence = 0 }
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
# the tag (default B), and it sets section_missing=1 (call this function outside
# a pipeline or a command substitution, so the caller sees the variable).
section_lines() {
  local file="$1" heading="$2" tag="${3:-B}" rc=0
  section_missing=0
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
    section_missing=1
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
  vacuous=1
  finding A docs/book/src/introduction.md 0 \
    "the book has no introduction.md, so the check would read nothing" \
    "run the check from the repository root or restore the page"
elif [[ "$book_count" -lt 10 ]]; then
  vacuous=1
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

re_a_toml='(^|[^[:alnum:]_-])paigasus-helikon[-a-z]*[[:space:]]*(\.version)?[[:space:]]*=[[:space:]]*("|\{[^}]*version)'
re_a_header='\[(dev-|build-)?dependencies\.paigasus-helikon[-a-z]*\]'
re_a_cargo='paigasus-helikon[-a-z]*@[=^~]?[0-9]'
re_a_flag='--vers(ion)?'

rule_a() {
  local file="$1" n
  {
    grep -nE "$re_a_toml" "$file" || true
    grep -nE "$re_a_header" "$file" || true
    grep -nE 'cargo (add|install)' "$file" | grep -E "$re_a_cargo" || true
    # A version flag is a pin only when the line names a Helikon crate.
    grep -nE 'cargo (add|install)' "$file" | grep -E 'paigasus-helikon' \
      | grep -E -e "$re_a_flag" || true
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

# --- Rules B and C: the feature lists and the crate lists -------------------

facade_toml=crates/paigasus-helikon/Cargo.toml

# facade_table: "<key><TAB><value>" for each line of the [features] table. The
# value has no white space. Comments and blank lines are dropped. A multi-line
# array is joined up to its closing bracket.
facade_table() {
  awk '
    function emit() {
      gsub(/[[:space:]"]/, "", pkey); gsub(/[[:space:]]/, "", pval)
      gsub(/,\]/, "]", pval)
      if (pkey != "") printf "%s\t%s\n", pkey, pval
      pend = 0
    }
    function strip(line,    out, q, i, c) {
      sub(/\r$/, "", line)
      out = ""; q = 0
      for (i = 1; i <= length(line); i++) {
        c = substr(line, i, 1)
        if (c == "\"") q = !q
        if (c == "#" && !q) break
        out = out c
      }
      return out
    }
    /^[[:space:]]*\[/ && !pend {
      infeat = ($0 ~ /^[[:space:]]*\[features\][[:space:]]*(#.*)?$/)
      next
    }
    infeat {
      out = strip($0)
      if (pend) {
        pval = pval out
        if (out ~ /\]/) emit()
        next
      }
      eq = index(out, "=")
      if (eq == 0) next
      pkey = substr(out, 1, eq - 1); pval = substr(out, eq + 1)
      if (pval ~ /\[/ && pval !~ /\]/) { pend = 1; next }
      emit()
    }
  ' "$facade_toml"
}

# facade_features: the public keys (`default` and `_*` removed), sorted.
facade_features() {
  facade_table | awk -F'\t' '$1 != "default" && $1 !~ /^_/ { print $1 }' | LC_ALL=C sort -u
}

# facade_aliases: "<alias> <target>" for a public key whose value list equals
# the list of an earlier public key. An empty list `[]` is never an alias.
facade_aliases() {
  facade_table | awk -F'\t' '
    $1 == "default" || $1 ~ /^_/ { next }
    $2 == "[]" { next }
    { if ($2 in first) print $1, first[$2]; else first[$2] = $1 }
  '
}

# crate_names: the [package] name of each crates/*/Cargo.toml, sorted.
crate_names() {
  local f
  for f in crates/*/Cargo.toml; do
    [[ -f "$f" ]] || continue
    awk '
      /^[[:space:]]*\[/ { inpkg = ($0 ~ /^[[:space:]]*\[package\]/); next }
      inpkg && /^[[:space:]]*name[[:space:]]*=/ {
        s = $0
        sub(/^[^=]*=[[:space:]]*"/, "", s)
        sub(/".*$/, "", s)
        print s
        exit
      }
    ' "$f"
  done | LC_ALL=C sort -u
}

# list_items <mode>: read "<line><TAB><text>" on stdin (a section), print
# "<line><TAB><token>". Modes: table (every backticked token of the first cell
# of each row after the separator), prose (every backticked token), crate-table
# (a first cell that starts with [`name`]), bullet (a line "- `name`"),
# bullet-link (a line "- [`name`]").
list_items() {
  awk -v mode="$1" '
    function tokens(s, n,    k, parts, i) {
      k = split(s, parts, "`")
      for (i = 2; i < k; i += 2) printf "%s\t%s\n", n, parts[i]
    }
    {
      i = index($0, "\t")
      n = substr($0, 1, i - 1)
      t = substr($0, i + 1)
      if (mode == "prose") { tokens(t, n); next }
      if (mode == "bullet" || mode == "bullet-link") {
        if (mode == "bullet" && t ~ /^- `[^`]+`/) { s = substr(t, 4); sub(/`.*$/, "", s); printf "%s\t%s\n", n, s }
        if (mode == "bullet-link" && t ~ /^- \[`[^`]+`\]/) { s = substr(t, 5); sub(/`.*$/, "", s); printf "%s\t%s\n", n, s }
        next
      }
      if (t !~ /^[[:space:]]*\|/) { sep = 0; next }
      if (!sep) {
        if (t ~ /^[[:space:]]*\|[[:space:]:|-]+$/ && t ~ /-/) sep = 1
        next
      }
      s = t
      sub(/^[[:space:]]*\|/, "", s)
      p = index(s, "|")
      cell = (p ? substr(s, 1, p - 1) : s)
      sub(/^[[:space:]]+/, "", cell)
      if (mode == "table") { tokens(cell, n); next }
      if (mode == "crate-table" && cell ~ /^\[`[^`]+`\]/) {
        s = substr(cell, 3); sub(/`.*$/, "", s); printf "%s\t%s\n", n, s
      }
    }
  '
}

# check_list <tag> <file> <heading> <mode> <required-file> <known-file> <extras>
# <noun> <fix-form>: compare the items of one guarded list. A missing item is a
# finding at line 0. With extras=1, a line with no token in the known set is a
# finding at its own line. Both files are sorted with LC_ALL=C.
check_list() {
  local tag="$1" file="$2" heading="$3" mode="$4" required="$5" known="$6"
  local extras="$7" noun="$8" form="$9" name n
  if [[ ! -f "$file" ]]; then
    [[ "$vacuous" -eq 1 ]] || finding "$tag" "$file" 0 "the guarded file is missing" \
      "restore the file or update scripts/check-book-sync.sh"
    return 0
  fi
  section_lines "$file" "$heading" "$tag" > "$tmp/sec"
  [[ "$section_missing" -eq 0 ]] || return 0
  list_items "$mode" < "$tmp/sec" > "$tmp/items"
  cut -f2 "$tmp/items" | LC_ALL=C sort -u > "$tmp/tokens"
  LC_ALL=C comm -23 "$required" "$tmp/tokens" > "$tmp/missing"
  while IFS= read -r name; do
    [[ -n "$name" ]] || continue
    finding "$tag" "$file" 0 "$noun '$name' is missing from the section '$heading'" \
      "add ${form//NAME/$name}"
  done < "$tmp/missing"
  if [[ "$extras" -eq 1 ]]; then
    awk -F'\t' '
      NR == FNR { known[$1] = 1; next }
      { if (!($1 in firsttok)) { firsttok[$1] = $2; order[++cnt] = $1 }
        if ($2 in known) good[$1] = 1 }
      END { for (i = 1; i <= cnt; i++) if (!(order[i] in good)) printf "%s\t%s\n", order[i], firsttok[order[i]] }
    ' "$known" "$tmp/items" | LC_ALL=C sort -n | while IFS="$(printf '\t')" read -r n name; do
      finding "$tag" "$file" "$n" "'$name' in the section '$heading' is not a $noun of the workspace" \
        "remove it, or add '$name' to the workspace"
    done
  fi
}

# Rule B
facade_features > "$tmp/pub_features"
facade_aliases > "$tmp/aliases"
cut -d' ' -f1 "$tmp/aliases" | LC_ALL=C sort -u > "$tmp/alias_names"
LC_ALL=C comm -23 "$tmp/pub_features" "$tmp/alias_names" > "$tmp/req_features"

if [[ ! -f "$facade_toml" ]]; then
  finding B "$facade_toml" 0 "the facade Cargo.toml is missing, so no feature list can be checked" \
    "run the check from the repository root"
elif [[ ! -s "$tmp/pub_features" ]]; then
  finding B "$facade_toml" 0 "the [features] table has no public feature" \
    "restore the table or update scripts/check-book-sync.sh"
else
  check_list B docs/book/src/getting-started/workspace-layout.md "## The facade" \
    table "$tmp/req_features" "$tmp/pub_features" 1 feature "a row that has \`NAME\` in its first cell"
  check_list B docs/book/src/reference/crates.md "## Facade feature → re-export map" \
    table "$tmp/req_features" "$tmp/pub_features" 1 feature "a row that has \`NAME\` in its first cell"
  check_list B crates/paigasus-helikon/README.md "## Install" \
    table "$tmp/req_features" "$tmp/pub_features" 1 feature "a row that has \`NAME\` in its first cell"
  check_list B docs/book/src/introduction.md "## What's here" \
    prose "$tmp/req_features" "$tmp/pub_features" 0 feature "a mention of \`NAME\` in backticks"
  check_list B README.md "## Install" \
    prose "$tmp/req_features" "$tmp/pub_features" 0 feature "a mention of \`NAME\` in backticks"
fi

# Rule C
crate_names > "$tmp/crates"
if [[ ! -s "$tmp/crates" ]]; then
  finding C crates 0 "no crate found under crates/" \
    "run the check from the repository root"
else
  check_list C docs/book/src/reference/crates.md "## Crate table" \
    crate-table "$tmp/crates" "$tmp/crates" 1 crate "a row whose first cell starts with [\`NAME\`](…)"
  check_list C docs/book/src/getting-started/workspace-layout.md "## Published crates" \
    bullet "$tmp/crates" "$tmp/crates" 1 crate "a bullet that starts with - \`NAME\`"
  check_list C docs/book/src/reference/api-docs.md "## Published crates" \
    bullet-link "$tmp/crates" "$tmp/crates" 1 crate "a bullet that starts with - [\`NAME\`](…)"
fi

# --- result -----------------------------------------------------------------

if [[ -s "$tmp/findings" ]]; then
  cat "$tmp/findings"
  echo "error: the mdBook is out of sync with the workspace ($(wc -l < "$tmp/findings" | tr -d ' ') finding(s))" >&2
  exit 1
fi

echo "mdBook is in sync with the workspace ($book_count book pages checked)"
