# SMA-545 mdBook drift sweep and check — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or
> superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove stale Helikon version pins, incomplete feature/crate lists and hardcoded counts from the mdBook
and the root README, and add `scripts/check-book-sync.sh` (with a self-test) to the `fmt` CI job so that the same
drift fails a required gate.

**Architecture:** One Bash check script with four rules (A pins, B feature lists, C crate lists, D counts) that
reads the repository (or `BOOK_SYNC_ROOT`), plus a fixture-based self-test in the
`check-native-schema-sync-selftest.sh` pattern. Documentation edits then make the real repository pass. CI runs
both scripts in `fmt`.

**Tech Stack:** Bash 3.2, POSIX awk/sed, `grep -E`, mdBook 0.4.43 + mdbook-linkcheck, markdownlint-cli2.

**Spec:** `docs/superpowers/specs/2026-12-17-sma-545-mdbook-drift-sweep-design.md` (read it; it is the source of
truth for every rule, regex, heading and site list below).

## Global Constraints

- Work only in the worktree `/Users/smaschek/dev/paigasus/helikon-sma-545`, branch
  `feature/sma-545-sweep-remaining-stale-facade-version-pins`. Use absolute paths with that prefix for every
  Write/Edit. Never run `git checkout`, `git switch`, `git reset`, `git rebase` or `git merge`.
- Never `git add -A` or `git add .`; add explicit paths only (`.env` is not ignored).
- Bash 3.2 compatible: no `mapfile`, `declare -A`, `globstar`, `${v,,}`, `**` globs.
- POSIX awk only: no `IGNORECASE`, three-argument `match()`, `gensub`, `\y`. Use `tolower()` for case folding.
- `grep -E` only, with `[[:space:]]`/`[[:alnum:]]`; no `grep -P`, `\s`, `\w`, `\b`. No `sed -i`, no `sed -r`.
  `LC_ALL=C sort` for set comparison.
- Finding format, exactly: `[<A|B|C|D>] <relative-file>:<line>: <problem> — <fix>` (one line, to stdout). For a
  missing item with no line, use line `0`. Exit 1 if any finding, else print a one-line success summary and exit 0.
- Run commands in the foreground and wait for the result. Do not background long commands.
- Commit message format: `<type>(<scope>): SMA-545 <lowercase message>` and the trailer
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Allowed scopes here: `ci`, `workflows`, `docs`,
  `claude`, `contributing`, `plan`.
- Do not change any file under `crates/`.
- Markdown lint: `npx markdownlint-cli2 <explicit paths>` from the worktree root; the output must say
  `Linting: N files` with N ≥ 1 and `0 issues`.

## Review Focus

1. **A heading that appears inside a fenced code block** (for example `#[tokio::main]` in `introduction.md`, or
   `# or, for Anthropic:` in a bash fence) must not end a section. Pinned by Task 1 self-test case
   `hash-line-in-fence-keeps-section`.
2. **CRLF line endings** in a Markdown file (a Windows contributor): a trailing `\r` must not hide a heading match
   or a backtick token. Pinned by Task 2 case `crlf-page-passes`.
3. **A feature key line with an inline comment or odd spacing** in `[features]`
   (`tools-web = ["tools", "x"]  # note`): it must parse to the same key and value list. Pinned by Task 2 case
   `feature-line-with-comment`.
4. **An empty `[features]` table or an unreadable `Cargo.toml`**: the script must fail loudly, not report "in
   sync". Pinned by Task 2 case `no-features-fails`.
5. **The script run from another directory** (CI runs `bash scripts/…` from the root; a contributor may run it
   from `scripts/`): it must resolve the root from its own location. Pinned by Task 1 case `run-from-subdir`.

---

### Task 1: Check-script framework plus Rules A and D, with the self-test

**Files:**
- Create: `scripts/check-book-sync.sh`
- Create: `scripts/check-book-sync-selftest.sh`

**Interfaces:**
- Produces (Task 2 extends these, in the same file):
  - `root` — the repository root (`BOOK_SYNC_ROOT` or the script's parent directory).
  - `finding <rule> <file> <line> <problem> <fix>` — prints one finding line and sets the failure flag.
  - `strip_fences <file>` — awk filter that prints `<line-number>\t<text>` for each line **outside** fences, with
    any trailing `\r` removed. When a fence is still open at the end of the file, it reports
    `finding D <file> <line-of-opening-fence> "unclosed code fence" "close the fence"` (once per file, even if
    several rules read the file).
  - `section_lines <file> <heading-text>` — prints `<line-number>\t<text>` for the lines of the section under the
    exact heading line `<heading-text>` (for example `## The facade`), fence-aware; if the heading is absent it
    calls `finding <tag> <file> 0 "missing heading '<heading-text>'" "restore the heading or update scripts/check-book-sync.sh"`.
  - `book_files` — newline list of `find docs/book/src -type f -name '*.md' | LC_ALL=C sort`; anti-vacuity check
    (`docs/book/src/introduction.md` present and ≥ 10 files) fails with tag `A`.
- Self-test: `expect <name> <dir> <want-exit> [<want-tag> <want-file:line>]` and `make_fixture <dir>`.

- [ ] **Step 1: Write the self-test with the fixture and the Rule A / Rule D / framework cases**

Fixture (`make_fixture <dir>`; no `git init` — the check does not use git):
`crates/paigasus-helikon/Cargo.toml` with `[package] name = "paigasus-helikon"` and
`[features]` = `default = []`, `alpha = ["dep:paigasus-helikon-alpha"]`, `beta = ["dep:paigasus-helikon-beta"]`,
`providers-alpha = ["dep:paigasus-helikon-alpha"]` (alias), `_hidden = []`;
`crates/paigasus-helikon-alpha/Cargo.toml` with a `[[bin]] name = "alpha-bin"` after `[package]`;
`docs/book/src/introduction.md`, `getting-started/workspace-layout.md`, `reference/crates.md`,
`reference/api-docs.md`, filler pages `concepts/p1.md` … `concepts/p6.md`; `crates/paigasus-helikon/README.md`;
`README.md`. Every guarded section of the spec's Rule B/C tables exists and is complete, so the fixture is in sync
for all four rules (Task 2 relies on this). Include in `introduction.md` a fenced Rust block containing
`#[tokio::main]` inside the `## What's here` section, and a bash fence containing `# or, for Beta:` inside
`## The facade` before the table.

Cases (each mutates a fresh copy of the fixture):

| Case | Mutation | Want |
| --- | --- | --- |
| `in-sync` | none | 0 |
| `run-from-subdir` | copy the script to `$dir/scripts/`, unset `BOOK_SYNC_ROOT`, run `(cd "$dir/docs" && bash ../scripts/check-book-sync.sh)` | 0 |
| `toml-pin` | p1: fenced `paigasus-helikon = { version = "0.14", features = ["alpha"] }` | 1 `A` `docs/book/src/concepts/p1.md:<n>` |
| `toml-pin-commented` | p1: `# paigasus-helikon = { version = "0.10" }` in a toml fence | 1 `A` |
| `toml-pin-string` | p1: `paigasus-helikon-alpha="0.3"` | 1 `A` |
| `deps-table-header` | p1: `[dependencies.paigasus-helikon]` | 1 `A` |
| `cargo-add-at` | p1: `cargo add paigasus-helikon@0.14` | 1 `A` |
| `cargo-add-multi` | p1: `cargo add tokio@1 paigasus-helikon@0.14` | 1 `A` |
| `cargo-install-version` | p1: `cargo install paigasus-helikon-cli --version 0.3.0` | 1 `A` |
| `readme-pin` | root README: `cargo add paigasus-helikon@0.14` | 1 `A` `README.md:<n>` |
| `third-party-pin-ok` | p1: `cargo add tokio@1 --features macros` and `rustls = { version = "0.23" }` | 0 |
| `prose-version-ok` | p1: ``- `paigasus-helikon-x` (`version = "0.0.0"`, `publish = false`)`` | 0 |
| `no-introduction` | delete `introduction.md` | 1 `A` |
| `count-digits` | p2: `The workspace has 21 crates.` | 1 `D` |
| `count-emphasis` | p2: `a workspace of **21** crates` | 1 `D` |
| `count-word-qualifier` | p2: `Five provider adapters ship today.` | 1 `D` |
| `count-hyphen-word` | README: `Twenty-one crates are published.` | 1 `D` |
| `count-members` | p2: `four further members` | 1 `D` |
| `count-in-fence-ok` | p2: fenced block containing `21 crates` | 0 |
| `count-one-ok` | p2: `pick one provider` | 0 |
| `count-phrase-ok` | p2: `rarely depend on more than two of them` | 0 |
| `count-hyphen-compound-ok` | p2: `the four-remaining-crates ascend` | 0 |
| `unclosed-fence` | p3: a ```` ``` ```` line with no closing fence | 1 `D` |
| `hash-line-in-fence-keeps-section` | (covered by the base fixture; asserts in-sync stays 0 after Task 2 adds Rule B) | 0 |

`expect` asserts the exit code; for a must-fail case it also asserts that the output has **exactly one** line
starting with `[`, that it starts with `[<want-tag>] <want-file>` and, when a line is given, `:<line>:`. On a
mismatch print `FAIL <name>` and the indented output, and count the failure. End with `exit 1` if any failure.

- [ ] **Step 2: Run the self-test; expect failure**

Run: `bash scripts/check-book-sync-selftest.sh`
Expected: FAIL lines (the check script does not exist yet), exit 1.

- [ ] **Step 3: Implement the framework, Rule A and Rule D in `scripts/check-book-sync.sh`**

Header comment in the style of `check-native-schema-sync.sh`: purpose (SMA-545), the four rules, the known gaps
(multi-line inline table for A; "both", "the other two", "all four", a count split by a line break for D), the
`BOOK_SYNC_ROOT` variable and the exit codes. `set -euo pipefail`.

Rule A regexes (case-sensitive, from the spec): TOML
`(^|[^[:alnum:]_-])paigasus-helikon[-a-z]*[[:space:]]*=[[:space:]]*("|\{[^}]*version)`; header
`\[(dev-|build-)?dependencies\.paigasus-helikon[-a-z]*\]`; on lines matching `cargo (add|install)`:
`paigasus-helikon[-a-z]*@[0-9]` or `--vers(ion)?`. Rule A scans every line of the scanned set (inside and outside
fences). Fix text: `use 'cargo add <crate>' with no version (the reader gets the current release)`.

Rule D: lowercase each line outside fences (awk `tolower`), remove `*` and `_` emphasis characters adjacent to a
number, then match (ERE)
`(^|[^[:alnum:]-])([0-9]+|NUMWORD)[[:space:]]+([[:alpha:]-]+[[:space:]]+)?(crates|adapters|providers|backends|runtimes|members)([^[:alnum:]]|$)`
where `NUMWORD` is the alternation of `two`–`nineteen`, the tens `twenty`…`ninety`, and `tens-unit` forms
(`twenty-one` … `ninety-nine`). Build the alternation in the script, not by hand. Fix text:
`reword without a count (it goes stale when a crate is added)`.

- [ ] **Step 4: Run the self-test; expect pass**

Run: `bash scripts/check-book-sync-selftest.sh && /bin/bash scripts/check-book-sync-selftest.sh`
Expected: every case `ok`, exit 0, under both the default bash and macOS `/bin/bash` 3.2.

- [ ] **Step 5: Run the check on the real repository and record the findings**

Run: `bash scripts/check-book-sync.sh; echo "exit=$?"`
Expected: exit 1 with Rule A findings for `concepts/model-providers.md` (lines 536, 680, 682, 684, 686, 688) and
Rule D findings for the count sites in the spec's table that use a listed noun. Paste the output into the task
report; Tasks 3–4 make it green.

- [ ] **Step 6: Commit**

```bash
git add scripts/check-book-sync.sh scripts/check-book-sync-selftest.sh
git commit -m "ci(ci): SMA-545 add the mdbook sync check with pin and count rules" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 2: Rules B and C (feature lists and crate lists)

**Files:**
- Modify: `scripts/check-book-sync.sh`
- Modify: `scripts/check-book-sync-selftest.sh`

**Interfaces:**
- Consumes: `root`, `finding`, `strip_fences`, `section_lines`, `book_files` from Task 1.
- Produces: `facade_features` (public keys, `default` and `_*` removed), `facade_aliases` (lines
  `<alias> <target>`), `crate_names` (`[package]` names of `crates/*/Cargo.toml`).

- [ ] **Step 1: Add the Rule B / Rule C cases to the self-test**

| Case | Mutation | Want |
| --- | --- | --- |
| `missing-row-workspace-layout` | delete the `beta` row under `## The facade` | 1 `B` `docs/book/src/getting-started/workspace-layout.md:0` |
| `missing-row-crates-map` | delete the `beta` row under `## Facade feature → re-export map` | 1 `B` |
| `missing-row-facade-readme` | delete the `beta` row in `crates/paigasus-helikon/README.md` `## Install` | 1 `B` |
| `missing-prose-introduction` | remove `` `beta` `` from `## What's here` | 1 `B` |
| `missing-prose-readme` | remove `` `beta` `` from root `README.md` `## Install` | 1 `B` |
| `extra-feature-row` | add a `` `gamma` `` row to the workspace-layout table | 1 `B` `…workspace-layout.md:<n>` |
| `alias-in-cell-ok` | base fixture writes `` `alpha` *(alias `providers-alpha`)* `` | 0 |
| `hidden-feature-ok` | base fixture has `_hidden` and no row | 0 |
| `feature-line-with-comment` | change the beta line to `beta   =   ["dep:paigasus-helikon-beta"]  # note` | 0 |
| `no-features-fails` | empty the `[features]` table | 1 `B` |
| `missing-heading` | rename `## The facade` to `## Facade` | 1 `B` |
| `missing-crate-crates-table` | delete the alpha row under `## Crate table` | 1 `C` |
| `missing-crate-published-list` | delete the alpha bullet under `## Published crates` in workspace-layout | 1 `C` |
| `missing-crate-api-docs` | delete the alpha bullet in `api-docs.md` | 1 `C` |
| `extra-crate-item` | add `` - `paigasus-helikon-ghost` `` to workspace-layout `## Published crates` | 1 `C` |
| `bin-name-ok` | base fixture has `[[bin]] name = "alpha-bin"` | 0 |
| `crlf-page-passes` | convert `workspace-layout.md` to CRLF | 0 |
| `hash-line-in-fence-keeps-section` | base fixture (fence with `# or, for Beta:` before the table) | 0 |

A missing item has line `0`; an extra item has its own line.

- [ ] **Step 2: Run the self-test; expect the new cases to fail**

Run: `bash scripts/check-book-sync-selftest.sh`
Expected: the new must-fail cases report `FAIL` (exit 0 from the check), exit 1.

- [ ] **Step 3: Implement Rules B and C**

Parse `[features]` with awk: lines from `[features]` to the next `[`-line; drop comments (`#` outside quotes) and
blank lines; key = text before `=`, trimmed; value = the bracket list with all whitespace removed. Fail with tag
`B` when no public feature is found. Aliases: a key whose normalised value equals that of an earlier key.

Guarded lists, headings and item forms: exactly the spec's Rule B and Rule C tables. Table form takes the first
cell of each `|` row after the header separator; tokens are the backtick-delimited strings in that cell.
Missing-item fix text: `add a row/bullet for '<name>'`; extra-item fix text: `remove it, or add '<name>' to the
workspace`.

- [ ] **Step 4: Run the self-test; expect pass on both shells**

Run: `bash scripts/check-book-sync-selftest.sh && /bin/bash scripts/check-book-sync-selftest.sh`
Expected: every case `ok`, exit 0.

- [ ] **Step 5: Run on the real repository and record the findings**

Run: `bash scripts/check-book-sync.sh; echo "exit=$?"`
Expected: exit 1. Rule B findings: workspace-layout missing `bedrock`, `gemini`, `sessions-postgres`,
`sessions-redis`, `runtime-actix`, `tools-os-sandbox`, `tools-microvm`; crates.md map missing `tools-os-sandbox`,
`tools-microvm`; introduction missing its gaps. Rule C: a missing-heading finding for workspace-layout
`## Published crates` (renamed in Task 3). No finding for the facade README, the crate table or api-docs. If a
finding appears that the spec does not predict, stop and report it — do not change the rule to hide it.

- [ ] **Step 6: Commit**

```bash
git add scripts/check-book-sync.sh scripts/check-book-sync-selftest.sh
git commit -m "ci(ci): SMA-545 check the feature and crate lists of the mdbook" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 3: Book and README edits — pins and lists

**Files (all under `docs/book/src/` unless stated):**
- Modify: `concepts/model-providers.md` (536, 680–688)
- Modify: `introduction.md` ("What's here" bullets)
- Modify: `getting-started/workspace-layout.md` (feature table, heading at 48, "Next steps")
- Modify: `reference/crates.md` (feature map rows, line 56)
- Modify: `concepts/tools.md:8`, `concepts/core-primitives.md:32`, `concepts/sessions.md:26`, `concepts/sessions.md:351`

**Interfaces:**
- Consumes: the check script (Tasks 1–2) as the test.

- [ ] **Step 1: Confirm the failing test**

Run: `bash scripts/check-book-sync.sh 2>&1 | grep -E '^\[(A|B|C)\]'`
Expected: the Rule A, B and C findings recorded in Tasks 1–2.

- [ ] **Step 2: Make the edits**

Follow spec §1 "Pins" and "Lists" exactly, including:
- the gemini same-version sentence and `cargo tree -d`;
- the facade README wording for the two sandbox rows (`crates/paigasus-helikon/README.md:27-28`), and the
  portable-client note from `concepts/tools.md:244-247`;
- `## Published vs stub crates` → `## Published crates`; check that no other page links to the old anchor
  (`grep -rn 'published-vs-stub' docs/book/src`) and fix any link;
- `sessions.md:351`: read `crates/paigasus-helikon-providers-{openai,anthropic,bedrock,gemini,litellm}/src/translate/`
  and write the system-message behaviour of each provider only as the source shows it. Quote the file:line for
  each in the task report.

- [ ] **Step 3: Verify Rules A–C are green**

Run: `bash scripts/check-book-sync.sh 2>&1 | grep -E '^\[(A|B|C)\]' ; echo "abc-findings=$?"`
Expected: no lines, `abc-findings=1` (grep found nothing). Rule D findings may remain.

- [ ] **Step 4: Lint and build**

Run: `npx markdownlint-cli2 docs/book/src/introduction.md docs/book/src/getting-started/workspace-layout.md docs/book/src/reference/crates.md docs/book/src/concepts/model-providers.md docs/book/src/concepts/tools.md docs/book/src/concepts/core-primitives.md docs/book/src/concepts/sessions.md`
Expected: `Linting: 7 files`, `0 issues`.
Run: `mdbook build docs/book`
Expected: exit 0, no linkcheck error.

- [ ] **Step 5: Commit**

```bash
git add docs/book/src/introduction.md docs/book/src/getting-started/workspace-layout.md docs/book/src/reference/crates.md docs/book/src/concepts/model-providers.md docs/book/src/concepts/tools.md docs/book/src/concepts/core-primitives.md docs/book/src/concepts/sessions.md
git commit -m "docs(docs): SMA-545 remove stale pins and complete the feature and crate lists" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 4: Remove hardcoded counts (book, root README, CLAUDE.md)

**Files:**
- Modify: every count site in the spec's "Hardcoded counts" table: `introduction.md:19`,
  `getting-started/workspace-layout.md:3,50,74`, `reference/api-docs.md:33`, `reference/crates.md:3,43,45,52`,
  `concepts/model-providers.md:6,113`, `concepts/runtimes.md:3,13`,
  `concepts/observability-evaluation.md:113,144,199`, root `README.md:33`, `CLAUDE.md:14,45,87`.

**Interfaces:**
- Consumes: the check script as the test (Rule D).

- [ ] **Step 1: Confirm the failing test**

Run: `bash scripts/check-book-sync.sh; echo "exit=$?"`
Expected: only `[D]` findings, exit 1.

- [ ] **Step 2: Reword each site**

Count-free wording, no lost facts (spec §1 "Counts"). Line numbers may have moved after Task 3; locate by text.
Sites that Rule D does not detect (`runtimes.md:13`, `crates.md:43`, `crates.md:52`, `observability-evaluation.md:113`
and the "eight derived" clause at 199, `CLAUDE.md`) must be reworded too — use the spec table as the checklist,
not the script output. In `observability-evaluation.md:199`, keep the list of names; drop only the counts. Do not
edit the tracing table between its markers (a test parses it).

- [ ] **Step 3: Verify green**

Run: `bash scripts/check-book-sync.sh; echo "exit=$?"`
Expected: the success line, `exit=0`.
Run: `grep -nE '(14|15|12) (sibling )?crates|ten published' CLAUDE.md; grep -niE 'twenty-one|21 crates' README.md docs/book/src -r`
Expected: no output.

- [ ] **Step 4: Lint, build and the tracing doc test**

Run: `npx markdownlint-cli2 README.md CLAUDE.md docs/book/src/introduction.md docs/book/src/getting-started/workspace-layout.md docs/book/src/reference/api-docs.md docs/book/src/reference/crates.md docs/book/src/concepts/model-providers.md docs/book/src/concepts/runtimes.md docs/book/src/concepts/observability-evaluation.md`
Expected: `Linting: 9 files`, `0 issues`.
Run: `mdbook build docs/book`
Expected: exit 0.
Run: `cargo test -p paigasus-helikon-workspace-lints`
Expected: all tests pass (it reads `observability-evaluation.md`).

- [ ] **Step 5: Commit**

```bash
git add README.md CLAUDE.md docs/book/src/introduction.md docs/book/src/getting-started/workspace-layout.md docs/book/src/reference/api-docs.md docs/book/src/reference/crates.md docs/book/src/concepts/model-providers.md docs/book/src/concepts/runtimes.md docs/book/src/concepts/observability-evaluation.md
git commit -m "docs(docs): SMA-545 replace hardcoded crate and provider counts with count-free text" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

(If the hook rejects a commit that touches `CLAUDE.md` under `docs(docs)`, split it: `docs(claude)` for
`CLAUDE.md`.)

---

### Task 5: CI wiring and contributor docs

**Files:**
- Modify: `.github/workflows/ci.yml` (`fmt` job, after the "Check that the native schema copies are in sync" step)
- Modify: `CLAUDE.md` (command list after line 38; the "Keep the public mdBook current" rule)
- Modify: `CONTRIBUTING.md` (command list after line 254)
- Modify: `docs/runbooks/ci-architecture.md` (new `## mdBook sync check (SMA-545)` section, before
  `## protoc and protox`)

- [ ] **Step 1: Add the two CI steps**

Same shape as the native-schema steps (a `name:` and `run: bash scripts/…`), in this order: "Self-test the book
sync check" → `bash scripts/check-book-sync-selftest.sh`; "Check that the mdBook matches the workspace" →
`bash scripts/check-book-sync.sh`. No path filter, no `continue-on-error`.

- [ ] **Step 2: Add the commands to `CLAUDE.md` and `CONTRIBUTING.md`**

```text
bash scripts/check-book-sync.sh                      # the mdBook matches the workspace (fmt runs it)
bash scripts/check-book-sync-selftest.sh             # the book check still fails on each drift form (fmt runs it)
```

In `CLAUDE.md` "Keep the public mdBook current", add one sentence: the `fmt` job runs
`scripts/check-book-sync.sh`, which fails on a Helikon version pin, a missing feature or crate row, or a count of
crates/providers in prose.

- [ ] **Step 3: Write the runbook section**

Per rule: what it enforces, the guarded files and headings, how to fix a finding, and the known gaps (spec Rule A
and Rule D "Known gaps"; the unguarded lists from the spec's Non-goals).

- [ ] **Step 4: Verify**

Run: `npx markdownlint-cli2 CLAUDE.md CONTRIBUTING.md docs/runbooks/ci-architecture.md`
Expected: `0 issues` (confirm `Linting: N files` with N ≥ 1; if a file is ignored by config, say so).
Run: `ruby -ryaml -e 'YAML.load_file(".github/workflows/ci.yml")' && bash scripts/check-book-sync-selftest.sh && bash scripts/check-book-sync.sh`
Expected: exit 0.

- [ ] **Step 5: Commit**

```bash
git add .github/workflows/ci.yml
git commit -m "ci(workflows): SMA-545 run the mdbook sync check in the fmt job" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
git add CLAUDE.md CONTRIBUTING.md docs/runbooks/ci-architecture.md
git commit -m "docs(contributing): SMA-545 document the mdbook sync check" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 6: Final verification

- [ ] **Step 1: Run every local gate this change touches**

Run, each in the foreground, from the worktree root:
`/bin/bash scripts/check-book-sync-selftest.sh`, `bash scripts/check-book-sync.sh`, `mdbook build docs/book`,
`npx markdownlint-cli2` (whole config; confirm the file count is > 50), `bash scripts/check-markdownlint-config.sh`,
`cargo test -p paigasus-helikon-workspace-lints`.
Expected: all exit 0.

- [ ] **Step 2: Confirm the diff scope**

Run: `git diff --stat origin/main...HEAD`
Expected: no path under `crates/`; only the spec, the plan, the two scripts, `ci.yml`, `CLAUDE.md`,
`CONTRIBUTING.md`, the runbook, the root `README.md` and `docs/book/src/**`.
