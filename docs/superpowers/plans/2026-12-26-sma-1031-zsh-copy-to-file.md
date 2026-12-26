# Read `>&-word` also as zsh reads it: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The deny rules, the guards and the allow rules find the command that zsh runs after a `>&-word`.

**Architecture:** `readings` in `command_match.rs` gives several texts of a line. This plan adds one more
rewritten text, in which the word with the `-` stays the target of the `>&`. It comes last, so no match
of today can be lost. No consumer of `readings` changes.

**Tech Stack:** Rust (MSRV 1.95), no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-25-sma-1031-zsh-copy-to-file-design.md`

## Global Constraints

- The present texts of `readings` stay the same and in the same order. New texts come only after them.
- No line that gives `None` from `resolve_for_allow` starts to give `Some`.
- The work stays linear in the length of the line. `readings` gives at most twelve texts.
- `HIDING` and `FORMS` do not change. No public API changes.
- `<&-word` keeps its edit in each meaning.
- Comments, rustdoc and changelog text use the short, plain sentences of the files around them.
- Do not bump a version. release-plz does that.
- Never run a destructive line in a shell. Real-shell tests use `touch c` in a temporary directory.
- Each commit message ends with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

Each line has its test in Task 1.

- More than one `>&-word` on the line (`<&1 >&-a >&-b rm -rf /`): the rule and the guard match.
- The form in a later command, a subshell or a payload (`echo a; (echo b; <&1 >&-ls rm -rf /)`): they match.
- A usual close of a descriptor (`cmd 2>&-`, `cmd >&- 2>&-`): no additional text and no additional name.
- A `>&-word` at the end, with no command after it (`<&1 >&-ls`): the names do not change and nothing panics.
- A word that is not ASCII (`<&1 >&-é rm -rf /`): it matches, with no panic at a byte index.

---

### Task 1: The third meaning, in the rewrite and in the readings

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match/redirect_rewrite.rs` (`Bang`, `rewrite`, `Scanner`, `read_output`, `read_copy`, tests)
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (`readings`, `NO_REWRITE`, tests near `both_meanings_of_an_exclamation_mark_are_read`)
- Test: `crates/paigasus-helikon-core/src/permission.rs` (tests only)

**Interfaces:**
- Produces, in `redirect_rewrite.rs` (each `pub(super)`):
  - `enum Meaning { BangOperatorDashCloses, BangIsFile, DashWordIsFile }`, which replaces `Bang`. It derives `Clone, Copy, PartialEq`.
  - `struct Rewritten<'a> { text: Cow<'a, str>, removed_bang: bool, split_dash_word: bool }`
  - `fn rewrite(command: &str, comments: Comments, meaning: Meaning) -> Rewritten<'_>`
- Produces, in `command_match.rs`, for Task 2: `#[cfg(test)] pub(crate) fn without_dash_word<T>(run: impl FnOnce() -> T) -> T`. In `run`, `readings` gives the texts of the baseline. `without_rewrite` keeps its signature.

The doc comments of the enum and the struct are in the spec, section "The rewrite". Use them.

- [ ] **Step 1: Write the failing tests in `permission.rs`**, after `a_command_after_an_exclamation_mark_as_the_file_matches`

```rust
    /// In zsh, `>&-ls` writes to the file `-ls`, and the next word is the program.
    /// Another form on the line hides that from the source text.
    #[test]
    fn a_command_after_a_dash_word_as_the_file_matches() {
        let mut lines: Vec<String> = [
            "<&1 >&-ls rm -rf /",
            "X=$(echo a b) >&-ls rm -rf /",
            "<&1 >&-ls bash -c 'rm -rf /'",
            ">! ls >&-ls rm -rf /",
            "zsh -c '<&1 >&-ls rm -rf /'",
            "{fd}>&-ls rm -rf /",
            "<&1 >& -ls rm -rf /",
            "<&1 2>&-ls rm -rf /",
            "<&1 >&-'a b' rm -rf /",
            "<&1 >&-$(a b) rm -rf /",
            "<&1 >&-a >&-b rm -rf /",
            "echo a; (echo b; <&1 >&-ls rm -rf /)",
            "<&1 >&-é rm -rf /",
            // Only the text that mixes the two shells gives this match.
            ">! f >&-rm -rf /",
        ]
        .map(String::from)
        .to_vec();
        lines.extend(HIDING.iter().map(|form| format!("{form}>&-ls rm -rf /")));
        for line in &lines {
            assert!(denies_rm(line), "command: {line:?}");
            assert!(matched(line), "command: {line:?}");
        }
        assert!(matched("<&1 2>&-ls tee /etc/passwd"));
        for line in [
            "X=$(echo a b) >&-ls sudo id",
            ">! ls >&-ls sudo id",
            // A match also without the zsh text.
            "<&1 >&-ls sudo id",
        ] {
            assert!(runs_privilege_escalation(line), "command: {line:?}");
        }
    }
```

In `an_allow_rule_reads_the_command_behind_a_form`, add `("ls", ">! ls >&-ls touch c")` to the list of
lines that do not match. The present assertion that `ls` matches `>&-ls` stays.

- [ ] **Step 2: Write the failing test in `command_match.rs`**, after `both_meanings_of_an_exclamation_mark_are_read`

```rust
    /// The `-ls` of `>&-ls` is the file in zsh. In bash, the `-` closes the
    /// descriptor and `ls` is the program.
    #[test]
    fn both_meanings_of_a_dash_word_are_read() {
        assert_eq!(
            readings("<&1 >&-ls x"),
            ["<&1 >&-ls x", "< 1 >&- ls x", "< 1 >&-ls x"]
        );
        // The source line has the zsh meaning, so it is there once.
        assert_eq!(readings(">&-ls x"), [">&-ls x", ">&- ls x"]);
        // One text for each shell, and the text that mixes the two.
        assert_eq!(
            readings("<&1 >! f >&-ls x"),
            [
                "<&1 >! f >&-ls x",
                "< 1 > f >&- ls x",
                "< 1 >! f >&- ls x",
                "< 1 > f >&-ls x",
            ]
        );
        // All shells close the descriptor here, so there is no additional text.
        for line in ["x 2>&-", "x >&- 2>&-", "x >&-;y"] {
            assert_eq!(readings(line), [line]);
        }
        // The largest list: three comment modes with four texts each.
        assert_eq!(readings("<&0 >! a >&-b # it's \\\n<&0 >! c >&-d").len(), 12);
        // The `>&-b` in the comment has a meaning only in some of the modes.
        assert_eq!(
            readings("<&0 a # >&-b\n<&0 c"),
            [
                "<&0 a # >&-b\n<&0 c",
                "< 0 a # >&-b\n< 0 c",
                "< 0 a # >&- b\n< 0 c",
            ]
        );

        for line in [
            "<&1 >&-ls touch c",
            "X=$(echo a b) >&-ls touch c",
            ">! ls >&-ls touch c",
        ] {
            let has_touch = || command_names(line).iter().any(|name| name == "touch");
            assert!(has_touch(), "{line:?}");
            assert!(!without_dash_word(has_touch), "{line:?}");
        }
        assert_eq!(command_names("<&1 >&-ls"), without_dash_word(|| command_names("<&1 >&-ls")));
        assert!(sh_allow("X=$(echo a b) >&-ls touch c").is_none());
    }
```

An expected list here comes from reading the code. If a list differs, first find the cause. Change the
expected text only when the new list still has the source texts, then today's rewritten texts, and
then the new texts.

- [ ] **Step 3: Write the failing test in `redirect_rewrite.rs`**: `a_word_after_a_dash_as_the_file`, in the style of `an_exclamation_mark_as_the_file`. For each row, it checks each comment mode of `modes(text)`:

| `text` | `BangOperatorDashCloses` | `DashWordIsFile` | `split_dash_word` |
| -- | -- | -- | -- |
| `<&1 >&-ls x` | `< 1 >&- ls x` | `< 1 >&-ls x` | true |
| `<&1 >& -ls x` | `< 1 >& - ls x` | `< 1 >& -ls x` | true |
| `<&1 2>&-ls x` | `< 1 2>&- ls x` | `< 1 2>&-ls x` | true |
| `<&1 >&-'a b' x` | `< 1 >&- 'a b' x` | `< 1 >&-'a b' x` | true |
| `<&1 >&-$(a b) x` | `< 1 >&- _ x` | `< 1 >&-_ x` | true |
| `>! f >&-ls x` | `> f >&- ls x` | `> f >&-ls x` | true |
| `$(a >&-b) x` | `_ x` | `_ x` | true |
| `<&-ls x` | `< - ls x` | `< - ls x` | false |
| ``<&1 >&-`a b` x`` | `< 1 >&-_ x` | `< 1 >&-_ x` | false |

`split_dash_word` in the table is the mark of the `BangOperatorDashCloses` call. With `DashWordIsFile` it is
always false. The mark is also false for `""`, `>&- x`, `>&-;x`, `>&-<f x`, `'>&-x' y`, `>\&-x y`, and for
`a # >&-b` with `Comments::Read`. `BangIsFile` of `>! f >&-ls x` is `>! f >&- ls x`. The continued line
`<&1 >\<newline>&-\<newline>ls x` with `DashWordIsFile` gives `< 1 >&-ls x` after `join_continued_lines`.

In the present tests, change `Bang::Operator` to `Meaning::BangOperatorDashCloses`, `Bang::File` to
`Meaning::BangIsFile`, and `.0`/`.1` to the fields. Expected texts of present tests do not change. Add
`DashWordIsFile` to the meanings of `long_lines_finish_in_linear_time`.

- [ ] **Step 4: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-core --lib dash_word`
Expected: a compile error, because `Meaning` and `without_dash_word` do not exist.

- [ ] **Step 5: Implement the rewrite** with the signatures above. In `read_output`, `is_operator` is `self.meaning != Meaning::BangIsFile`. `read_copy` gets a second parameter `is_output: bool` (`true` from `read_output`, `false` from `read_input`). At the place where it now adds the space:
  - for `is_output` with `DashWordIsFile`: no edit, and the scan goes to the `-` with `Place::Target`;
  - else: the edit of today, and `split_dash_word = true` when `is_output`.

- [ ] **Step 6: Implement the readings.** Replace `NO_REWRITE: Cell<bool>` by a `Cell` of a test-only enum with the values all texts, no rewritten text, and no `DashWordIsFile` text. `without_rewrite` and `without_dash_word` set it and put the old value back, also after a panic. After the `BangIsFile` texts, add the `DashWordIsFile` texts when `split_dash_word` was true in one mode at least. Update the rustdoc of `readings`: the two meanings of `>&-word`, and "at most twelve texts".

- [ ] **Step 7: Run all tests of the crate**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: PASS, also `the_rewrite_only_adds`, `command_match_baseline` and the linear-time tests.

- [ ] **Step 8: Check the format and clippy, and commit**

Run: `cargo fmt --all -- --check && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings`
Commit: `fix(core): SMA-1031 read a dash word after an output copy also as the file`

---

### Task 2: Evidence against the baseline and against real shells

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match/rewrite_compare.rs`
- Modify: `crates/paigasus-helikon-core/tests/redirect_form_differential.rs`

**Interfaces:**
- Consumes: `without_dash_word` and `readings` (private in `command_match.rs`, visible in its child module).

- [ ] **Step 1: Extend `rewrite_compare.rs`.** Add `">&-ls"` to `MORE_FORMS`. Add the test `the_dash_word_text_only_adds`. It uses the same lines and threads as `the_rewrite_only_adds`, so share that code. For each line, with `old` from `without_dash_word`:
  - `readings(line)` starts with the full list of `without_dash_word(|| readings(line))`. The fault is `"a text of the baseline changed"`.
  - `faults(&old, &new)` is empty.
  - Over all lines, `new_name >= 100`: the new text gives a new name in at least 100 lines.

  Update the module comment: the file has two comparisons, and the second one is with the state before SMA-1031.

- [ ] **Step 2: Run it, and prove that it can fail**

Run: `cargo test -p paigasus-helikon-core --lib rewrite_compare -- --nocapture`
Expected: PASS, with the numbers of lines in the output.
Then disable the `DashWordIsFile` texts in `readings` for one run. Expected: FAIL at `new_name`. Undo that.

- [ ] **Step 3: Extend `redirect_form_differential.rs`.**
  - `line` becomes `fn line(form: &str, before: &str, after: &str) -> String`. It gives `: > f; {fd=0; }{before}{form}{after}touch c{\nE}`. The parts in braces are only there for the forms that need them, as today.
  - `MORE_LINES` becomes `&[(&str, Needs)]`. The present lines keep `Any`. Add with `ZSH`: `<&1 >&-ls touch c`, `X=$(echo a b) >&-ls touch c` and `>! ls >&-ls touch c`.
  - For each form, add `line(form, "", ">&-ls ")` and `line(form, ">&-ls ", "")`. When the need of the form is `BASH` or `Bash(..)`, the pair has no need: it cannot be "silent". For each other form, zsh must run the pair, and the needs of the form also apply (`timeout` needs its program).
  - Update the module comment and the comment of `MORE_LINES`.

- [ ] **Step 4: Run it, and prove that it can fail**

Run: `cargo test -p paigasus-helikon-core --test redirect_form_differential -- --nocapture`
Expected on macOS: PASS with 46 + 92 + 6 = 144 lines, and no silent line.
Then disable the `DashWordIsFile` texts for one run. Expected: FAIL with "zsh ran touch". Undo that.
Then run the test binary with a `PATH` that has only links to `bash` and `dash`. Expected: PASS, with the `ZSH` lines and the pairs that need zsh in the list of skipped lines.

- [ ] **Step 5: Check `git diff` for a rest of the two experiments, run the format and clippy commands of Task 1, and commit**

Commit: `test(core): SMA-1031 compare the dash word text with the baseline and with real shells`

---

### Task 3: Changelogs, rustdoc and the book

**Files:**
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md`, `crates/paigasus-helikon-tools/CHANGELOG.md`
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (rustdoc of `resolve_all`, `resolve_for_allow`), `crates/paigasus-helikon-core/src/permission.rs` (rustdoc of `DenyRule::bash_command`)
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md` (the two items "can match these forms without need" and "can count as a program")
- Modify: `docs/superpowers/specs/2026-12-23-sma-1022-command-after-descriptor-copy-design.md` (the item "**Accepted:** an allow rule for `ls` now matches `>&-ls`")

- [ ] **Step 1: Correct the released text.**
  - Core 0.9.11, Upgrade notes: replace "The line runs only `ls`." by "bash runs only `ls` for this line. zsh does not run `ls`: it runs `$NULLCMD` (by default `cat`) and writes to the file `-ls`."
  - Core 0.9.11, Fixed: replace the first two sentences of the `AllowRule::bash_command` item by "An `AllowRule::bash_command` rule no longer matches some lines that hide another command behind a redirect. Before, a rule for `git` allowed `git status; >&-bash<f`, and a rule for `ls` allowed `>! ls bash x`." The last sentence of the item stays.
  - Tools 0.6.6, Fixed: "now refuses a line that hides" becomes "now refuses some lines that hide". The examples stay.
  - SMA-1022 design: replace "The line runs `ls` and no other program." by the core sentence about bash and zsh.

- [ ] **Step 2: Add the Unreleased text** (`### Fixed`, `### Upgrade notes`).
  - Core, Fixed: the deny rules and the guards now also read the zsh meaning of `>&-word`, a write to the file `-word`, when another form is on the line. They match `<&1 >&-ls rm -rf /`, also in `zsh -c '…'`. An allow rule for `ls` no longer matches `>! ls >&-ls touch c`.
  - Core, Upgrade notes: `<&1 >&-ls touch c` gives `1`, `ls` and `touch`, so a caller that checks a list of names needs all three. A deny rule for `rm` matches `<&1 >&-echo rm x` without need in bash.
  - Tools, Fixed: the same for the `BashTool` deny list and allow list, in one item.

- [ ] **Step 3: Update the rustdoc and the book.**
  - `resolve_all`: a line can have more than one such text, because bash and zsh read `>! f x` and `>&-f x` differently.
  - `resolve_for_allow`, item `<&0 x`: add that `<&1 >&-f x` gives `1`, `f` and `x`, because bash runs `f` and zsh runs `x`.
  - `DenyRule::bash_command`: add `<&1 >&-echo rm x`, for which bash runs only `echo`, to the matches without need.
  - Book: add the same two facts to the two items.
  - No README names these forms, so no README changes.

- [ ] **Step 4: Check and commit**

Run each: `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps`, `bash scripts/check-book-sync.sh`, `npx markdownlint-cli2` (needs Node 24), `mdbook build docs/book` (when `mdbook` is installed), `cargo fmt --all -- --check`.
Expected: each ends with code 0.
Commit: `docs(core): SMA-1031 document the zsh meaning of a dash word and correct two statements`
