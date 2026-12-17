#!/usr/bin/env bash
# check-book-sync-selftest.sh — pin the contract of check-book-sync.sh
# (SMA-545).
#
# The self-test builds a small fixture tree in a temporary directory and runs
# the check there with BOOK_SYNC_ROOT. It needs no git, no cargo and no network.
# Each case changes a fresh copy of the fixture. A case that must fail has to
# give exactly one finding, with the wanted rule tag and location.
#
# Run: bash scripts/check-book-sync-selftest.sh

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="${repo_root}/scripts/check-book-sync.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT

failures=0
fixture="${tmp}/fixture"

book="docs/book/src"

# make_fixture <dir>: a tree that is in sync for every rule.
make_fixture() {
  local dir="$1" i
  rm -rf "${dir}"
  mkdir -p "${dir}/crates/paigasus-helikon" "${dir}/crates/paigasus-helikon-alpha" \
    "${dir}/${book}/getting-started" "${dir}/${book}/reference" "${dir}/${book}/concepts"

  cat > "${dir}/crates/paigasus-helikon/Cargo.toml" <<'EOF'
[package]
name = "paigasus-helikon"
version = "0.1.0"

[features]
default = []
alpha = ["dep:paigasus-helikon-alpha"]
beta = ["dep:paigasus-helikon-beta"]
providers-alpha = ["dep:paigasus-helikon-alpha"]
_hidden = []
EOF

  cat > "${dir}/crates/paigasus-helikon-alpha/Cargo.toml" <<'EOF'
[package]
name = "paigasus-helikon-alpha"
version = "0.1.0"

[[bin]]
name = "alpha-bin"
path = "src/main.rs"
EOF

  cat > "${dir}/${book}/introduction.md" <<'EOF'
# Introduction

Welcome to the book.

## What's here

- Providers: `alpha` and `beta`.

```rust
#[tokio::main]
async fn main() {}
```

- More text after the fence.

## Next

Read on.
EOF

  cat > "${dir}/${book}/getting-started/workspace-layout.md" <<'EOF'
# Workspace layout

## The facade

```bash
cargo add paigasus-helikon --features alpha
# or, for Beta:
cargo add paigasus-helikon --features beta
```

| Feature | Re-export |
| --- | --- |
| *(always on)* | `core` |
| `alpha` *(alias `providers-alpha`)* | `alpha` |
| `beta` | `beta` |

## Published crates

- `paigasus-helikon` — the facade.
- `paigasus-helikon-alpha` — the alpha crate.

## Next steps

Read the concepts.
EOF

  cat > "${dir}/${book}/reference/crates.md" <<'EOF'
# Crates

## Crate table

| Crate | Concern |
| --- | --- |
| [`paigasus-helikon`](https://example.com) | The facade. |
| [`paigasus-helikon-alpha`](https://example.com) | The alpha crate. |

## Facade feature → re-export map

| Feature | Module |
| --- | --- |
| *(always on)* | `core` |
| `alpha` *(alias `providers-alpha`)* | `alpha` |
| `beta` | `beta` |

## Other

Text.
EOF

  cat > "${dir}/${book}/reference/api-docs.md" <<'EOF'
# API docs

## Published crates

- [`paigasus-helikon`](https://example.com)
- [`paigasus-helikon-alpha`](https://example.com)
EOF

  for i in 1 2 3 4 5 6; do
    printf '# Page %s\n\nFiller text.\n' "${i}" > "${dir}/${book}/concepts/p${i}.md"
  done

  cat > "${dir}/crates/paigasus-helikon/README.md" <<'EOF'
# paigasus-helikon

## Install

| Feature | Adds |
| --- | --- |
| `alpha` | The alpha module. |
| `beta` | The beta module. |
EOF

  cat > "${dir}/README.md" <<'EOF'
# Helikon

## Install

Run `cargo add paigasus-helikon`. Features: `alpha` and `beta`.
EOF
}

# app <file> <text>: append a line. LAST_LINE is the number of that line.
LAST_LINE=0
app() {
  printf '%s\n' "$2" >> "$1"
  LAST_LINE="$(wc -l < "$1" | tr -d ' ')"
}

# app_fenced <file> <lang> <text>: append a fenced block. LAST_LINE is the text line.
app_fenced() {
  printf '```%s\n' "$2" >> "$1"
  app "$1" "$3"
  printf '```\n' >> "$1"
}

# del_line <file> <text>: delete the first line that contains the text.
del_line() {
  awk -v s="$2" '!d && index($0, s) { d = 1; next } { print }' "$1" > "$1.new" && mv "$1.new" "$1"
}

# rep <file> <old> <new>: replace the first occurrence of the text on each line.
rep() {
  awk -v a="$2" -v b="$3" '{ i = index($0, a); if (i) $0 = substr($0, 1, i - 1) b substr($0, i + length(a)); print }' "$1" > "$1.new" && mv "$1.new" "$1"
}

# ins_after <file> <text> <new-line>: insert a line after the first line that
# contains the text. LAST_LINE is the number of the new line.
ins_after() {
  awk -v s="$2" -v b="$3" '{ print } !d && index($0, s) { d = 1; print b }' "$1" > "$1.new" && mv "$1.new" "$1"
  LAST_LINE="$(grep -nF -- "$3" "$1" | head -1 | cut -d: -f1)"
}

# expect <name> <dir> <want-exit> [<want-tag> <want-file:line>]
expect() {
  local name="$1" dir="$2" want="$3" tag="${4:-}" where="${5:-}" got=0 count first ok=1
  BOOK_SYNC_ROOT="${dir}" bash "${script}" > "${tmp}/out.txt" 2>&1 || got=$?
  if [[ "${got}" -ne "${want}" ]]; then
    ok=0
  elif [[ "${want}" -eq 1 ]]; then
    count="$(grep -c '^\[' "${tmp}/out.txt" || true)"
    first="$(grep -m1 '^\[' "${tmp}/out.txt" || true)"
    if [[ "${count}" -ne 1 ]]; then
      ok=0
    else
      case "${first}" in
        "[${tag}] ${where%%:*}"*) ;;
        *) ok=0 ;;
      esac
      case "${where}" in
        *:*) case "${first}" in "[${tag}] ${where}:"*) ;; *) ok=0 ;; esac ;;
      esac
    fi
  fi
  if [[ "${ok}" -eq 1 ]]; then
    echo "ok   ${name}"
  else
    echo "FAIL ${name}: exit ${got}, wanted ${want} ${tag} ${where}"
    sed 's/^/     /' "${tmp}/out.txt"
    failures=$((failures + 1))
  fi
}

p1="${fixture}/${book}/concepts/p1.md"
p2="${fixture}/${book}/concepts/p2.md"
p3="${fixture}/${book}/concepts/p3.md"
readme="${fixture}/README.md"

make_fixture "${fixture}"
expect "in-sync" "${fixture}" 0

# run-from-subdir: the script finds the root from its own location.
make_fixture "${fixture}"
mkdir -p "${fixture}/scripts"
cp "${script}" "${fixture}/scripts/check-book-sync.sh"
got=0
(cd "${fixture}/docs" && env -u BOOK_SYNC_ROOT bash ../scripts/check-book-sync.sh) > "${tmp}/out.txt" 2>&1 || got=$?
if [[ "${got}" -eq 0 ]]; then
  echo "ok   run-from-subdir"
else
  echo "FAIL run-from-subdir: exit ${got}, wanted 0"
  sed 's/^/     /' "${tmp}/out.txt"
  failures=$((failures + 1))
fi

# --- Rule A -----------------------------------------------------------------

make_fixture "${fixture}"
app_fenced "${p1}" toml 'paigasus-helikon = { version = "0.14", features = ["alpha"] }'
expect "toml-pin" "${fixture}" 1 A "${book}/concepts/p1.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" toml '# paigasus-helikon = { version = "0.10" }'
expect "toml-pin-commented" "${fixture}" 1 A "${book}/concepts/p1.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" toml 'paigasus-helikon-alpha="0.3"'
expect "toml-pin-string" "${fixture}" 1 A "${book}/concepts/p1.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" toml '[dependencies.paigasus-helikon]'
expect "deps-table-header" "${fixture}" 1 A "${book}/concepts/p1.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" bash 'cargo add paigasus-helikon@0.14'
expect "cargo-add-at" "${fixture}" 1 A "${book}/concepts/p1.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" bash 'cargo add tokio@1 paigasus-helikon@0.14'
expect "cargo-add-multi" "${fixture}" 1 A "${book}/concepts/p1.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" bash 'cargo install paigasus-helikon-cli --version 0.3.0'
expect "cargo-install-version" "${fixture}" 1 A "${book}/concepts/p1.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" toml 'paigasus-helikon.version = "0.14"'
expect "toml-pin-dotted-key" "${fixture}" 1 A "${book}/concepts/p1.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" bash 'cargo add paigasus-helikon@=0.14'
expect "cargo-add-at-operator" "${fixture}" 1 A "${book}/concepts/p1.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" bash 'cargo install mdbook --version 0.4.40'
expect "third-party-install-version-ok" "${fixture}" 0

make_fixture "${fixture}"
app_fenced "${readme}" bash 'cargo add paigasus-helikon@0.14'
expect "readme-pin" "${fixture}" 1 A "README.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p1}" bash 'cargo add tokio@1 --features macros'
app_fenced "${p1}" toml 'rustls = { version = "0.23" }'
expect "third-party-pin-ok" "${fixture}" 0

make_fixture "${fixture}"
app "${p1}" '- `paigasus-helikon-x` (`version = "0.0.0"`, `publish = false`)'
expect "prose-version-ok" "${fixture}" 0

make_fixture "${fixture}"
rm "${fixture}/${book}/introduction.md"
expect "no-introduction" "${fixture}" 1 A "${book}/introduction.md:0"

make_fixture "${fixture}"
rm -rf "${fixture}/docs/book"
expect "no-book-dir" "${fixture}" 1 A "${book}/introduction.md:0"

# --- Rule D -----------------------------------------------------------------

make_fixture "${fixture}"
app "${p2}" 'The workspace has 21 crates.'
expect "count-digits" "${fixture}" 1 D "${book}/concepts/p2.md:${LAST_LINE}"

make_fixture "${fixture}"
app "${p2}" 'a workspace of **21** crates'
expect "count-emphasis" "${fixture}" 1 D "${book}/concepts/p2.md:${LAST_LINE}"

make_fixture "${fixture}"
app "${p2}" 'Five provider adapters ship today.'
expect "count-word-qualifier" "${fixture}" 1 D "${book}/concepts/p2.md:${LAST_LINE}"

make_fixture "${fixture}"
app "${readme}" 'Twenty-one crates are published.'
expect "count-hyphen-word" "${fixture}" 1 D "README.md:${LAST_LINE}"

make_fixture "${fixture}"
app "${p2}" 'four further members'
expect "count-members" "${fixture}" 1 D "${book}/concepts/p2.md:${LAST_LINE}"

make_fixture "${fixture}"
app_fenced "${p2}" text 'The workspace has 21 crates.'
expect "count-in-fence-ok" "${fixture}" 0

make_fixture "${fixture}"
app "${p2}" 'pick one provider'
expect "count-one-ok" "${fixture}" 0

make_fixture "${fixture}"
app "${p2}" 'rarely depend on more than two of them'
expect "count-phrase-ok" "${fixture}" 0

make_fixture "${fixture}"
app "${p2}" 'the four-remaining-crates ascend'
expect "count-hyphen-compound-ok" "${fixture}" 0

make_fixture "${fixture}"
app "${p3}" '```'
expect "unclosed-fence" "${fixture}" 1 D "${book}/concepts/p3.md:${LAST_LINE}"

# A four-backtick fence wraps a three-backtick example and a count.
make_fixture "${fixture}"
printf '````\n```\n21 crates\n```\n````\n' >> "${p2}"
expect "four-backtick-fence-wraps-three" "${fixture}" 0

# A fence line with an info string is content, not a closing fence.
make_fixture "${fixture}"
printf '```\n```rust\n21 crates\n```\n' >> "${p2}"
expect "fence-close-with-info-string-is-content" "${fixture}" 0

# --- Rule B -----------------------------------------------------------------

wl="${fixture}/${book}/getting-started/workspace-layout.md"
cm="${fixture}/${book}/reference/crates.md"
ad="${fixture}/${book}/reference/api-docs.md"
intro="${fixture}/${book}/introduction.md"
frd="${fixture}/crates/paigasus-helikon/README.md"
ftoml="${fixture}/crates/paigasus-helikon/Cargo.toml"

make_fixture "${fixture}"
del_line "${wl}" '| `beta` |'
expect "missing-row-workspace-layout" "${fixture}" 1 B "${book}/getting-started/workspace-layout.md:0"

make_fixture "${fixture}"
del_line "${cm}" '| `beta` |'
expect "missing-row-crates-map" "${fixture}" 1 B "${book}/reference/crates.md:0"

make_fixture "${fixture}"
del_line "${frd}" '| `beta` |'
expect "missing-row-facade-readme" "${fixture}" 1 B "crates/paigasus-helikon/README.md:0"

make_fixture "${fixture}"
rep "${intro}" '`beta`' 'beta'
expect "missing-prose-introduction" "${fixture}" 1 B "${book}/introduction.md:0"

make_fixture "${fixture}"
rep "${readme}" '`beta`' 'beta'
expect "missing-prose-readme" "${fixture}" 1 B "README.md:0"

make_fixture "${fixture}"
ins_after "${wl}" '| `beta` |' '| `gamma` | `gamma` |'
expect "extra-feature-row" "${fixture}" 1 B "${book}/getting-started/workspace-layout.md:${LAST_LINE}"

# The base fixture has an alias in a feature cell, a `_hidden` feature with no
# row, and a [[bin]] name that is in no list.
make_fixture "${fixture}"
expect "alias-in-cell-ok" "${fixture}" 0
expect "hidden-feature-ok" "${fixture}" 0
expect "bin-name-ok" "${fixture}" 0

make_fixture "${fixture}"
rep "${ftoml}" 'beta = ["dep:paigasus-helikon-beta"]' 'beta   =   ["dep:paigasus-helikon-beta"]  # note'
expect "feature-line-with-comment" "${fixture}" 0

make_fixture "${fixture}"
awk '/^\[features\]/ { print; skip = 1; next } !skip { print }' "${ftoml}" > "${ftoml}.new" && mv "${ftoml}.new" "${ftoml}"
expect "no-features-fails" "${fixture}" 1 B "crates/paigasus-helikon/Cargo.toml:0"

make_fixture "${fixture}"
rep "${wl}" '## The facade' '## Facade'
expect "missing-heading" "${fixture}" 1 B "${book}/getting-started/workspace-layout.md:0"

# A multi-line array in [features] is one feature, not an alias of another.
make_fixture "${fixture}"
awk '{ print } END {
  print "gamma = ["; print "  \"dep:paigasus-helikon-alpha\","; print "  \"x\","; print "]" }' "${ftoml}" > "${ftoml}.new" && mv "${ftoml}.new" "${ftoml}"
awk '/^beta = / { print "beta = ["; print "  \"dep:paigasus-helikon-beta\","; print "]"; next } { print }' "${ftoml}" > "${ftoml}.new" && mv "${ftoml}.new" "${ftoml}"
for f in "${wl}" "${cm}" "${frd}"; do
  ins_after "${f}" '| `beta` |' '| `gamma` | `gamma` |'
done
rep "${intro}" '`beta`.' '`beta` and `gamma`.'
rep "${readme}" '`beta`.' '`beta` and `gamma`.'
expect "feature-multiline-array" "${fixture}" 0
del_line "${wl}" '| `gamma` |'
expect "feature-multiline-array-missing-row" "${fixture}" 1 B "${book}/getting-started/workspace-layout.md:0"

# The alias target is a multi-line array with a trailing comma. The alias is
# single-line and has no row. The two lists are equal, so the alias is found.
make_fixture "${fixture}"
awk '/^alpha = / { print "alpha = ["; print "  \"dep:paigasus-helikon-alpha\","; print "]"; next } { print }' "${ftoml}" > "${ftoml}.new" && mv "${ftoml}.new" "${ftoml}"
expect "feature-multiline-trailing-comma-alias" "${fixture}" 0

# Two features with an empty list are not aliases of each other. `m2` is
# missing from one prose list only, so there is exactly one finding.
make_fixture "${fixture}"
printf 'm1 = []\nm2 = []\n' >> "${ftoml}"
for f in "${wl}" "${cm}" "${frd}"; do
  ins_after "${f}" '| `beta` |' '| `m1` | `m1` |'
  ins_after "${f}" '| `m1` |' '| `m2` | `m2` |'
done
rep "${intro}" '`beta`.' '`beta`, `m1` and `m2`.'
rep "${readme}" '`beta`.' '`beta` and `m1`.'
expect "empty-list-features-not-aliases" "${fixture}" 1 B "README.md:0"

# A second table in the same section does not read its header as an item.
make_fixture "${fixture}"
printf '\n| `Name` | Note |\n| --- | --- |\n| `alpha` | y |\n' > "${tmp}/t2.txt"
awk -v f="${tmp}/t2.txt" '{ print } /^\| `beta` \|/ { while ((getline l < f) > 0) print l }' "${wl}" > "${wl}.new" && mv "${wl}.new" "${wl}"
expect "second-table-in-section" "${fixture}" 0

# --- Rule C -----------------------------------------------------------------

make_fixture "${fixture}"
del_line "${cm}" '[`paigasus-helikon-alpha`]'
expect "missing-crate-crates-table" "${fixture}" 1 C "${book}/reference/crates.md:0"

make_fixture "${fixture}"
del_line "${wl}" '- `paigasus-helikon-alpha`'
expect "missing-crate-published-list" "${fixture}" 1 C "${book}/getting-started/workspace-layout.md:0"

make_fixture "${fixture}"
del_line "${ad}" '[`paigasus-helikon-alpha`]'
expect "missing-crate-api-docs" "${fixture}" 1 C "${book}/reference/api-docs.md:0"

make_fixture "${fixture}"
ins_after "${wl}" '- `paigasus-helikon-alpha`' '- `paigasus-helikon-ghost` — no such crate.'
expect "extra-crate-item" "${fixture}" 1 C "${book}/getting-started/workspace-layout.md:${LAST_LINE}"

make_fixture "${fixture}"
awk '{ printf "%s\r\n", $0 }' "${wl}" > "${wl}.new" && mv "${wl}.new" "${wl}"
expect "crlf-page-passes" "${fixture}" 0

# The base fixture holds a `# comment` line and `#[tokio::main]` inside fences
# in guarded sections. They must not end a section.
make_fixture "${fixture}"
expect "hash-line-in-fence-keeps-section" "${fixture}" 0

# The `beta` row comes after the fenced `# or, for Beta:` line. If the fence
# line ended the section, the check would not see the table and would report
# every feature as missing. Exactly one finding proves it did not.
make_fixture "${fixture}"
del_line "${wl}" '| `beta` |'
expect "hash-line-in-fence-section-continues" "${fixture}" 1 B "${book}/getting-started/workspace-layout.md:0"

if [[ "${failures}" -ne 0 ]]; then
  echo "${failures} self-test case(s) failed" >&2
  exit 1
fi
echo "all book sync self-test cases passed"
