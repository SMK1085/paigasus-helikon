# SMA-545 — Sweep the mdBook for stale pins, incomplete lists and counts, and add a drift check

- **Issue**: [SMA-545](https://linear.app/smaschek/issue/SMA-545/sweep-remaining-stale-facade-version-pins-and-provider-lists-in-the)
- **Date**: 2026-12-17
- **Status**: revised after builder check and adversarial challenge; pending approval
- **Scope**: documentation (`docs/book/src`, root `README.md`, `CLAUDE.md`, `CONTRIBUTING.md`, one runbook), one
  new check script with a self-test, and two new steps in the `fmt` job of `ci.yml`. No Rust source, no
  `Cargo.toml` and no other file under `crates/` changes, except the read-only use of `crates/*/Cargo.toml` and
  `crates/paigasus-helikon/README.md` by the check.

## Intent

The public mdBook is the first thing a new user reads, and its install snippets are the first thing the user
copies. The book drifts after each release and after each new crate or facade feature, because nothing compares
it with the workspace. SMA-423 and SMA-574 were one-time catch-ups. This change does the next catch-up **and**
adds a CI check, so that the next drift of a guarded kind fails a required gate in the PR that causes it.

Sven chose the "fix plus a check script" approach (option 2 below).

## What the issue asks, mapped to this design

The issue has no formal acceptance criteria. It has three sections:

| Issue section | Where this design handles it |
| --- | --- |
| "Stale facade version pins" (and "consider `cargo add`") | Edits §1 (pins), Rule A |
| "Incomplete provider / feature enumerations" | Edits §1 (lists), Rules B and C |
| "Why this keeps happening" (counts; "add a docs test / CI check") | Edits §1 (counts), Rule D, CI §4 |

## Current state (measured on `33da5c3f`, facade `0.14.0`)

SMA-574 already converted `getting-started/quickstart.md` and `getting-started/workspace-layout.md` to `cargo add`
with no Helikon version. The issue text is partly out of date. The defects that remain are below.

### Stale Helikon version pins

| File | Line | Pin | Actual |
| --- | --- | --- | --- |
| `concepts/model-providers.md` | 680–688 | `paigasus-helikon = { version = "0.10", … }` (1 line + 4 commented lines) | facade `0.14.0` |
| `concepts/model-providers.md` | 536 | `paigasus-helikon-providers-gemini = { version = "0.2", features = ["vertex-adc"] }` | gemini `0.4.8` |

The `rustls = { version = "0.23", … }` text at line 177 is a third-party pin. It stays.

### Incomplete or wrong enumerations

- `introduction.md`, "What's here":
  - "Providers" names only `openai` and `anthropic`. Missing: `bedrock`, `gemini`, `litellm`.
  - "Sessions" names only `sessions-sqlite`. Missing: `sessions-postgres`, `sessions-redis`.
  - "Tools" does not name `tools-os-sandbox` or `tools-microvm`.
- `getting-started/workspace-layout.md`:
  - The feature table has no rows for `bedrock`, `gemini`, `sessions-postgres`, `sessions-redis`, `runtime-actix`,
    `tools-os-sandbox`, `tools-microvm`.
  - "Next steps" describes model providers as "`OpenAiModel` and `AnthropicModel`".
  - The heading "Published vs stub crates" is stale (no stubs remain).
- `reference/crates.md`:
  - "Facade feature → re-export map" has no rows for `tools-os-sandbox`, `tools-microvm`.
  - Line 56, "Each feature gates one sibling crate behind a module", is false for `macros`, `tools-web` and the two
    new sub-feature rows.
- `concepts/core-primitives.md:32`: "For persistent storage, see `paigasus-helikon-sessions-sqlite`" omits postgres
  and redis.
- `concepts/sessions.md:26`: "Both shipped backends implement it as `project` over `events(None)`". Four
  implementations do this: `MemorySession`, sqlite, postgres, redis.
- `concepts/sessions.md:351`: "Both shipped provider translators reshape system messages" names only Anthropic and
  OpenAI. Five providers ship.
- `concepts/tools.md:8`: names only the facade features `tools` and `tools-web`. No book page names the facade
  features `tools-os-sandbox` or `tools-microvm`.

### Hardcoded counts

| File | Line | Text |
| --- | --- | --- |
| `introduction.md` | 19 | "Twenty-one crates are published" |
| `getting-started/workspace-layout.md` | 3 | "a Cargo workspace of **21 crates**" |
| `getting-started/workspace-layout.md` | 50 | "Twenty-one crates carry real implementations" |
| `getting-started/workspace-layout.md` | 74 | "All 21 crates under `crates/` publish" |
| `reference/api-docs.md` | 33 | "All 21 crates under `crates/` publish" |
| `reference/crates.md` | 3 | "**21 crates**", "four further internal … members" |
| `reference/crates.md` | 43 | "the four-remaining-crates ascend" |
| `reference/crates.md` | 45 | "The workspace has four further members" |
| `reference/crates.md` | 52 | "All four are intentional … three test harnesses and one shared test-helper library" |
| `concepts/model-providers.md` | 6, 113 | "Five adapters ship today", "Five provider adapters ship today" |
| `concepts/runtimes.md` | 3 | "Five crates implement or host that seam" |
| `concepts/runtimes.md` | 13 | "The first three … the other two" |
| `concepts/observability-evaluation.md` | 113 | "A prefix of five components" |
| `concepts/observability-evaluation.md` | 144 | "the five model providers" |
| `concepts/observability-evaluation.md` | 199 | "Nine crates have a name under this rule (eight derived, …)" |
| root `README.md` | 33 | "Twenty-one crates under `crates/`. All twenty-one are published" |
| `CLAUDE.md` | 14, 45, 87 | "all 14 crates", "15 crates", "12 sibling crates", "ten published crates" (actual: 21 crates, 20 siblings) |

## Goals

1. No Helikon crate carries a hardcoded version in `docs/book/src` or in the root `README.md`.
2. Every public facade feature appears in every guarded feature list (Rule B).
3. Every crate under `crates/` appears in every guarded crate list (Rule C).
4. No prose in the book or in the root `README.md` gives a count of crates, adapters, providers, backends,
   runtimes or members.
5. A CI step fails on each form that Rules A–D define, and a self-test proves that each rule can fail for the
   right reason. The rules do not catch every possible form; the runbook lists the known gaps.

## Non-goals

- The crate `README.md` files other than the root one and the facade one. The facade README feature table is read
  by Rule B (read-only; this PR does not change it unless the check finds a gap).
- The internal members under `tests/`. They are not checked against `crates.md`.
- Prose that is specific to one provider or one runtime: the per-provider sections and the "Enabling the
  providers" block in `model-providers.md`, and the runtime table in `runtimes.md`. A new provider or runtime
  needs its own section anyway, which a reviewer sees. These stay unguarded.
- The root `README.md` crate list (`README.md:35-51`). It uses bold short forms (`**`-anthropic`**`) that no
  exact rule can match. It stays unguarded; Rule C covers three exact lists in the book.
- The tracing reserved-name list in `observability-evaluation.md:199-203`. The existing `tracing_target_docs.rs`
  test covers the table there; the list is reworded only.
- A generated table (mdBook preprocessor). Rejected, see Approaches.
- Third-party version pins (`rustls`, `tokio@1`, `serde@1`). They stay, because the major version is part of the
  instruction.
- Historical documents (`docs/superpowers/**`, `docs/runbooks/**` except the new section, `CHANGELOG.md`).

## Anti-goals

- A check that a correct edit can trip with a false positive that has no clear fix. Each failure message must name
  the rule, the file, the line or the missing item, and the fix.
- A check that needs `cargo`, network access or an mdBook install. It must run in the `fmt` job in a few seconds.
- Rewording that loses facts. A sentence that drops its count must still say the same thing (for example "every
  model provider" in place of "the five model providers").

## Approaches

1. **Fix and reword only.** Cheapest. It stops version and count drift, because no pins and no counts remain. It
   does not find the next missing feature row or crate row.
2. **Fix plus a check script (chosen).** A Bash script in the existing `scripts/check-*.sh` pattern, with a
   self-test, run in the `fmt` job. It costs one more script to maintain. It is the only option that fails the PR
   that adds a feature or a crate without a book row.
3. **Generate the tables from `Cargo.toml`** with an mdBook preprocessor. The strongest guard, but it adds a build
   dependency to `book-build`, loses the hand-written "Surface" and "Concern" text, and does not cover prose lists
   or counts.

## Design

### 1. Documentation edits

- **Pins.**
  - Replace the `model-providers.md` facade block (680–688) with `cargo add` lines in a `bash` fence, one per
    provider, with the same "or, for Anthropic:" comments.
  - Replace the gemini line (536) with `cargo add paigasus-helikon-providers-gemini --features vertex-adc`. Add
    one sentence: the direct gemini dependency must resolve to the same version as the facade's gemini, else
    Cargo builds two copies and the facade path `paigasus_helikon::gemini::GeminiModel` does not get the feature;
    `cargo tree -d` shows a duplicate.
- **Lists.**
  - Complete the `introduction.md` bullets so that "What's here" names every public facade feature in backticks
    (Rule B guards this).
  - Complete the `workspace-layout.md` feature table and "Next steps". Rename the heading "Published vs stub
    crates" to "Published crates".
  - Add the two rows to the `crates.md` feature map. Reword line 56 so that it does not claim "one sibling crate
    per feature".
  - For the `tools-os-sandbox` and `tools-microvm` rows, use the wording of the facade README
    (`crates/paigasus-helikon/README.md:27-28`): `tools-os-sandbox` adds `OsSandboxBackend` (Linux + macOS);
    `tools-microvm` adds `ForkdBackend` and the egress types. The `ForkdBackend` client is portable; only the
    forkd daemon needs Linux and `/dev/kvm` (`concepts/tools.md:244-247`).
  - `concepts/tools.md:8`: name the facade features `tools-os-sandbox` and `tools-microvm` next to `tools` and
    `tools-web`.
  - `concepts/core-primitives.md:32`: name the three persistent backends, or link to the Sessions page.
  - `concepts/sessions.md:26`: "Every shipped backend" (`MemorySession`, sqlite, postgres, redis).
  - `concepts/sessions.md:351`: state the system-message behaviour of each of the five providers. The builder
    must confirm each from the translator source (`crates/paigasus-helikon-providers-*/src/translate/`) and must
    not claim a behaviour that the source does not show.
- **Counts.** Reword each count in the table above with count-free text. Examples: "Every crate under `crates/` is
  published", "These adapters ship today", "The crates below implement or host that seam", "every model provider",
  "the runtime crates", "further members outside `crates/`". `runtimes.md:13` names the runtimes instead of "the
  first three / the other two". `crates.md:43` ("four-remaining-crates") becomes "the earlier ascend of the
  remaining crates". In `CLAUDE.md`, remove the counts in the same way.

### 2. `scripts/check-book-sync.sh`

Bash 3.2 compatible, POSIX `awk`, `sed` and `grep -E` only (see Constraints). It reads from the repository root,
or from `BOOK_SYNC_ROOT` when set (the self-test uses this). Exit 0 when in sync, 1 on any finding. Each finding is
one line: `[<rule>] <file>:<line>: <problem> — <fix>`. The script runs all four rules and reports every finding
before it exits.

**Files and parsing.**

- The book file set is `find docs/book/src -type f -name '*.md'` (no `**` glob). The scanned set for Rules A and D
  is that set plus `README.md`. Anti-vacuity: the script fails when `docs/book/src/introduction.md` is not in the
  set, or when the set has fewer than 10 files.
- Fenced code blocks open and close with ```` ``` ```` or `~~~`, possibly indented. Inside a fence, a line is never
  a heading (so `# comment` and `#[tokio::main]` do not end a section). A fence that is still open at the end of a
  file is a finding.
- A section is the lines after a given heading up to the next heading of the same or a higher level. If a required
  heading is missing, the script fails with a message that names the file and the heading.
- Public facade features: every key in the `[features]` table of `crates/paigasus-helikon/Cargo.toml`, except
  `default` and keys that start with `_`. An **alias** is a feature whose value list is identical to the value
  list of a feature that comes earlier in the table (today: `providers-openai` → `openai`).
- Crate names: for each `crates/*/Cargo.toml`, the `name` key of the `[package]` table only (not `[[bin]]`,
  `[[example]]` or `[[bench]]`).

**Rule A — no Helikon version pins.** On every scanned line outside and inside fences:

- TOML (unanchored, so a commented `# paigasus-helikon = …` line counts):
  `(^|[^[:alnum:]_-])paigasus-helikon[-a-z]*[[:space:]]*=[[:space:]]*("|\{[^}]*version)`;
- a TOML table header: `\[(dev-|build-)?dependencies\.paigasus-helikon[-a-z]*\]`;
- on a line that contains `cargo add` or `cargo install`: `paigasus-helikon[-a-z]*@[0-9]`, or `--version` / `--vers`.

Known gap (stated in a script comment and the runbook): an inline table split over several lines is not found.
Must-pass shape: `crates.md:47` (a Helikon crate name and `` `version = "0.0.0"` `` in prose, with no `=` right
after the name).

**Rule B — feature lists are complete.** Guarded lists:

| File | Section heading | Form |
| --- | --- | --- |
| `docs/book/src/getting-started/workspace-layout.md` | `## The facade` | table |
| `docs/book/src/reference/crates.md` | `## Facade feature → re-export map` | table |
| `crates/paigasus-helikon/README.md` | `## Install` | table |
| `docs/book/src/introduction.md` | `## What's here` | prose |
| `README.md` | `## Install` | prose |

- Table form: for each row, collect every backticked token in the first cell. A row with no backticked token (the
  `*(always on)*` row) is skipped. Each public non-alias feature must appear as a token in some row. An alias must
  appear as a token in some row, or its target's row must exist (so `openai` *(alias `providers-openai`)* covers
  both). A row is an **extra** row only when none of its tokens is a public feature key.
- Prose form: each public non-alias feature must appear in backticks somewhere in the section. No "extra" check.

**Rule C — crate lists are complete.** Guarded lists:

| File | Section heading | Item form |
| --- | --- | --- |
| `docs/book/src/reference/crates.md` | `## Crate table` | a table row whose first cell starts with `` [`<name>`] `` |
| `docs/book/src/getting-started/workspace-layout.md` | `## Published crates` | a bullet that starts with `` - `<name>` `` |
| `docs/book/src/reference/api-docs.md` | `## Published crates` | a bullet that starts with `` - [`<name>`] `` |

Each crate name must appear once. An item that names no existing crate is an extra item and a finding.

**Rule D — no counts.** In the scanned files, outside fences, case-insensitively: a number (digits, or an English
number word from two to ninety-nine, including hyphenated forms such as "twenty-one"; "one" is excluded because
it gives false positives such as "pick one provider"), optionally wrapped in `**`/`*`/`_` emphasis, then one
space, then at most one optional word (`[[:alpha:]-]+`), then one space, then one of the nouns `crates`,
`adapters`, `providers`, `backends`, `runtimes`, `members`. A hyphen does not count as a separator, so
"four-remaining-crates" does not match (it is reworded by hand). There is no suppression marker: a count can
always be reworded.

Known gaps (runbook): "both", "the other two", "all four", and a count that a line break splits.

### 3. `scripts/check-book-sync-selftest.sh`

Builds a small fixture tree in a temporary directory: a facade `Cargo.toml` with three features plus one alias
and one `_hidden` feature, two crate directories (one with a `[[bin]]` entry), the guarded pages, one top-level
book page (`introduction.md`) and enough filler pages to pass the anti-vacuity floor, a facade README and a root
`README.md`. It runs the check with `BOOK_SYNC_ROOT`.

`expect <name> <dir> <exit code> [<expected tag> <expected file:line>]`: for a must-fail case, it asserts exactly
one finding, with the expected rule tag and location. Cases:

- the in-sync fixture passes;
- must fail, one per form: TOML pin, commented TOML pin, `[dependencies.paigasus-helikon]`, `cargo add …@0.14`,
  `cargo add tokio@1 paigasus-helikon@0.14`, `cargo install … --version`, a missing row in each Rule B table, a
  missing feature in each Rule B prose section, an extra feature row, a missing crate in each Rule C list, an
  extra crate item, a digit count, an emphasised count (`**21** crates`), a hyphenated word count, a missing
  heading, an unclosed fence, a book set without `introduction.md`;
- must pass: a third-party pin (`tokio@1`), the `crates.md:47` prose shape, a count inside a fenced block, an
  alias in the feature cell, a `_hidden` feature with no row, a `[[bin]]` name that is not in any list, "more than
  two of them", "pick one provider", a `# comment` line inside a fence in a guarded section.

It follows the structure of `check-native-schema-sync-selftest.sh` (cleared `GIT_*` variables, `trap` cleanup,
failure counter).

### 4. CI and contributor docs

- Add two steps to the `fmt` job in `.github/workflows/ci.yml`, after the native-schema steps: "Self-test the book
  sync check" and "Check that the mdBook matches the workspace". `fmt` is a required check, so the guard is
  enforced. No change to the required-check list.
- Add both commands to the command lists in `CLAUDE.md` and `CONTRIBUTING.md`, in the existing form
  (`# … (fmt runs it)`). In `CLAUDE.md`, make the "Keep the public mdBook current" rule name the new check.
- Add a section to `docs/runbooks/ci-architecture.md`: what each rule enforces, how to fix each kind of finding,
  and the known gaps.

### 5. Commits and the PR title

- Branch commits: `docs(spec)`, `docs(plan)`, `docs(docs)` for the book and README edits, `ci(ci)` for the
  scripts, `ci(workflows)` for `ci.yml`, `docs(claude)` and `docs(contributing)` for those files. All are in the
  `.versionrc` allowlist.
- The PR squash-merges, so only the PR title reaches `main`:
  `docs(docs): SMA-545 sweep the mdbook and add a drift check`.
- No file under `crates/` changes, no crate sets `readme`, and no crate `include_str!`s the root README or the
  book, so release-plz bumps nothing.

## Constraints

- Bash 3.2 (macOS `/bin/bash`): no `mapfile`, `declare -A`, `globstar`, `${v,,}`.
- POSIX awk (macOS BWK awk): no `IGNORECASE`, three-argument `match()`, `gensub`, `\y`.
- `grep -E` only, with `[[:space:]]` and explicit boundaries: no `grep -P`, no `\s`, `\w`, `\b`. No `sed -i`, no
  `sed -r`. `LC_ALL=C sort` for set comparison.
- The self-test runs once on macOS `/bin/bash` before the PR opens, and in CI on `ubuntu-latest`.
- `markdownlint-cli2` must stay clean on every edited Markdown file. Run it with explicit paths and confirm the
  "Linting: N files" count.
- `mdbook build docs/book` must stay clean (`[output.linkcheck] warning-policy = "error"`).
- The new check must pass on the branch after the doc edits.

## Decisions from the review rounds

Builder check (all four settled as builder calls): commented pins count (Rule A is unanchored); the
`[dependencies.…]` header form is added and the multi-line inline table is a stated gap; "one" is removed from the
number words and "members" is added to the nouns; every backticked token in a first cell counts, and "extra" means
no token is a feature key.

Adversarial challenge, folded in: the false `actix` State-cell claim is removed (the row has its cell); eight
missed stale sites are added; Rule C extends to `api-docs.md`; Rule B extends to `introduction.md`, the root and
facade READMEs; exact Rule A regexes; `find` instead of `**` plus an anti-vacuity floor; the self-test asserts the
rule tag and location; `[package]` name only; fence-aware headings; any one middle word plus emphasis in Rule D;
hyphen handling defined; portability list; the gemini same-version sentence; the facade README wording for the
sandbox rows; `crates.md:56` reworded; the heading renamed; the `CLAUDE.md` counts fixed; the PR title given;
`_`-prefixed features skipped.

Adversarial challenge, not folded in:

- A suppression marker for historical counts: rejected. Each such count can be reworded without loss, and a marker
  is an easy way to silence a real finding.
- Guarding the root README crate list and the per-provider/per-runtime prose: rejected as unguardable with an exact
  rule (see Non-goals).
- Checking the tracing reserved-name list against `crates/`: out of scope (see Non-goals).

## Left to the builder

- The exact count-free wording of each sentence, within the "no lost facts" anti-goal.
- The internal structure of the script (functions, temp files), within the rules above.
- The exact fixture content of the self-test.
