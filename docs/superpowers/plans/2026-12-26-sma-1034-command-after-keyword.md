# Read the command after a shell keyword or an opener: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deny rules, the destructive guards and the privilege guard find a command after a shell keyword, `!`, `{`, `(`, `$(`, a backtick, a `case` pattern or a function head.

**Architecture:** A new private module `command_position` gives, for each segment, the texts that can be a command after the words before it. The privilege guard reads these texts in place of its own function. `resolve_joined` reads them in addition to the segment. Readings are only added.

**Tech Stack:** Rust (MSRV 1.95), no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-26-sma-1034-command-after-keyword-design.md`. Read it first. Its skip table, its three readings and its limits are the exact rules. This plan does not repeat them.

## Global Constraints

- No match of today is lost for a deny rule or a guard.
- No line changes from `None` to `Some` in `resolve_for_allow`, and each `Some` stays exactly the same. `segment_readings` does not change.
- The work is linear in the length of the line.
- No shell-parser dependency (decision of 2026-12-22). No new public API.
- The fixture of `tests/command_match_baseline.rs` must not change.
- Do not bump a crate version. release-plz does that.
- Comments, rustdoc, book and changelog use short, simple sentences, as the code around them does. No em dash.
- Commits: `<type>(<scope>): SMA-1034 <lowercase message>`, with the trailer `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- `tests/trybuild_ui.rs` fails on the local rustc 1.98 without any change, because the compiler draws spans in another way. Do not run `TRYBUILD=overwrite`, and do not change `tests/ui`.
- Work from the worktree root `/Users/sven/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-1034`. Do not push.
- Run independent slow test commands at the same time, in one tool call. Do not skip a check to save time.

## Review Focus

Inputs that the spec implies and does not list. Each has a test in the task that is named.

1. A stack of the forms, with a wrapper: `if ! { (timeout 5 rm -rf /); }; then :; fi` must match (Task 2).
2. A shell in a branch, with a keyword in its text: `case x in x) bash -c 'if true; then rm -rf /; fi';; esac` must match (Task 2).
3. Text that is not ASCII beside each form: `case é in é) rm -rf /;; esac` and `é() { rm -rf /; }` must match, and no input may cause a panic at a character boundary (Tasks 1 and 2).
4. A script on many lines, with a tab indent and a comment between the keyword and the command: `if true # it is)\nthen\n\trm -rf /\nfi` must match (Task 2).
5. Ordinary text after a closed `case`: `case x in x) :;; esac` newline `1) rm -rf / is wrong` must not match (Tasks 1 and 2).

## File Structure

| File (under `crates/paigasus-helikon-core/`) | Change |
| -- | -- |
| `src/command_match/command_position.rs` | New. The skip loop, the pattern scan, the three readings, the `case` count, `only_finds_a_program` |
| `src/command_match/privilege.rs` | Uses the module; loses `LEADING_WORDS` and `only_finds_a_program`; keeps the old `without_leading_words` for tests |
| `src/command_match.rs` | `mod`, `resolve_joined`, comments, rustdoc, one pinned test |
| `src/command_match/rewrite_compare.rs` | The comparison with the state before SMA-1034 |
| `src/permission.rs` | Tests, pinned rows, rustdoc |
| `tests/command_position_differential.rs` | New. The comparison with real shells |
| `tests/common/shell_run.rs`, `tests/redirect_form_differential.rs` | `bash_at_least` moves to the shared helpers |

Outside core: `crates/paigasus-helikon-tools/tests/bash.rs`, both `CHANGELOG.md` files, and `docs/book/src/concepts/permissions-guardrails-hooks.md`.

---

### Task 1: The `command_position` module and the privilege guard

**Files:**
- Create: `crates/paigasus-helikon-core/src/command_match/command_position.rs`
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (add `mod command_position;` after `mod cmd_exe;`)
- Modify: `crates/paigasus-helikon-core/src/command_match/privilege.rs`
- Modify: `crates/paigasus-helikon-core/src/permission.rs` (the test `the_privilege_guard_reads_each_form` only)

**Interfaces:**
- Consumes: `tokenize`, `is_env_assignment` of `command_match`; `assert_linear` of `linear_time`.
- Produces, all `pub(super)`:
  - `#[derive(Clone, Copy, Default)] struct OpenCases(usize)`
  - `fn OpenCases::commands<'a>(self, segment: &'a str) -> Vec<&'a str>`
  - `fn OpenCases::advance(&mut self, segment: &str)`
  - `fn only_finds_a_program(segment: &str) -> bool` (moved, same body)
  - In `privilege.rs`, `#[cfg(test)] fn without_leading_words(segment: &str) -> &str`: the old function and its word list, not changed, for Task 3.

- [ ] **Step 1: Write the failing tests in `command_position.rs`**

Give the two methods empty bodies first (`Vec::new()` and nothing), so that the tests compile. Use this helper. It runs the real protocol on a full text:

```rust
/// The commands of each segment of `text`, in source order.
fn commands(text: &str) -> Vec<&str> {
    let mut cases = OpenCases::default();
    let mut out = Vec::new();
    for segment in split_operators(text) {
        out.extend(cases.commands(segment).into_iter().map(str::trim));
        cases.advance(segment);
    }
    out
}
```

`each_form_gives_the_command_after_it`: `commands(line)` contains `"rm x"` for each of:

```text
! rm x                    { rm x; }                  (rm x             ((rm x
$(rm x                    `rm x                      !(rm x            if(rm x
if rm x                   then rm x                  elif rm x         else rm x
while rm x                until rm x                 do rm x           exec rm x
time rm x                 time -p rm x               time -- rm x      time -p -- rm x
coproc rm x               coproc N { rm x            coproc N (rm x
for i do rm x             select i do rm x
f() { rm x                f () { rm x                f ( ) { rm x      f() (rm x
() { rm x                 git-x() { rm x             a::b() { rm x     é() { rm x
function f { rm x         function f() { rm x
case x in x) rm x         case x in (x) rm x         case "$1" in a) rm x
case "x y" in "x)") rm x  case x in x\)) rm x        case x in $(a)) rm x
case x in x) case y in y) rm x                       case é in é) rm x
case x in a|x) rm x       case x in y) :;; x) rm x   case x in\nx) rm x
case x\nin x) rm x        case x in @(a|b)) rm x     case x in x) (cd y; rm x
case x in x) :\nrm x)     (true) then rm x           { true; } then rm x
(true) do rm x            (false) else rm x          (a) elif rm x
```

The two lines `case x in x) (cd y; rm x` and `case x in x) :\nrm x)` need care: the raw segment ` rm x` is already the command, and `commands` does not repeat it. For the first, assert that `cd y` is in the list. For the second, assert that no text is lost by a panic only, so leave it out of this table.

`words_that_do_not_lead_to_a_command_give_nothing`: `commands(line)` is empty for each of:

```text
rm x        echo if rm x      "if" rm x       'if' rm x      \if rm x      \! rm x
iffy rm x   f(x) rm x         "f"() rm x      a=b() rm x     time          {
1) rm x     x) rm x           case $x in rm   case x in      case x
if command -v rm              ! command -V rm                time -p command -v rm
```

`a_case_is_open_until_its_esac`:

```rust
for (text, found) in [
    ("case x in x) :;; esac; y) rm x", false),
    ("$(case x in x) :;; esac); y) rm x", false),
    ("case x in x) :;; esac\n1) rm x", false),
    ("case x in x) case y in y) :;; esac;; z) rm x", true),
    ("case law in 2020\n1) rm x", true), // without need
    ("case $x in rm|mv) echo a;; esac", false),
] {
    assert_eq!(commands(text).contains(&"rm x"), found, "{text:?}");
}
assert!(!commands("case $x in rm|mv) echo a;; esac").iter().any(|c| c.starts_with("rm")));
```

`a_branch_is_read_in_two_ways`: for `case x in x) :\n(cd y)`, the list has a text that starts with `cd y`.

`the_list_has_no_double_and_no_empty_text`: for each line of the first table and each segment, no two texts have the same start pointer and length, no text is blank, and no text is equal to `segment.trim()` with the same start.

`long_segments_finish_in_linear_time`: `assert_linear(10_000, …, commands)` for the repeats of `"("`, `"! "`, `"$("`, `"f() "`, `"case x in x) "`, `"case x in "`, `"case x in ("` and `"(a) then "`, each with `rm x` at the end.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-core --lib command_position`
Expected: the tests with a found command FAIL.

- [ ] **Step 3: Implement the module**

Follow the skip table and the readings of the spec. These points decide the rest:

- The skip loop is one private function. It gives the rest of the text, or `None` when a pattern has no `)`, and the number of the `case` words that it passed. `commands` and `advance` both use it, so they cannot disagree. Try the function heads first, then the openers, then the words. The word test is the one of the old function (`end` at a blank, `(`, `<`, `>`).
- A word that is not skipped ends the loop, also when it is the start of a longer form, as `for i in a`.
- `case word in`: read the word with `read_word_marked`, or with `tokenize` when that is simpler. Do not read the full segment again for each `case`, because `case x in x) ` repeated must stay linear. When no `in` comes after the word, the loop ends without a command, and the `case` counts.
- The pattern scan is one private function, `fn after_pattern(text: &str) -> Option<&str>`. It skips blanks and one `(` at the start. Then it goes over the characters: `\` hides the next one; `'…'` and `"…"` are skipped (a `\` hides a character in `"…"`); a backtick toggles a state in which `)` does not count; `(` adds a level; `)` takes a level away, or ends the pattern at level 0. Then it skips each `)` that comes directly after.
- Reading 3 goes over the segment one time with the same quote rules. After an unquoted `)`, or a word `}`, with only blanks up to the next word, and that word is `then`, `do`, `else` or `elif` with a word end after it, a text starts at that word. It ends where the next such text starts, or at the end of the segment.
- `commands` gives reading 1, 2, 3 in this order, without a text that is blank, that starts where the trimmed segment starts, that is there already, or for which `only_finds_a_program` is true.
- `advance`: add the larger of the `case` counts of the readings 1 and 2. Take one away (`saturating_sub`) when the rest of reading 1 or 2 starts with the word `esac`, which ends at a blank, `)`, a backtick or the end.

The module comment says what the module is for, and that a deny rule, the destructive guards and the privilege guard use it, and the allow check does not.

- [ ] **Step 4: Run the tests of the module**

Run: `cargo test -p paigasus-helikon-core --lib command_position`
Expected: PASS.

- [ ] **Step 5: Write the failing privilege guard tests**

In `privilege.rs`, a new test `the_guard_reads_the_command_after_each_form`, true for:

```text
case x in x) sudo id;; esac          f() { sudo id; }; f         $(sudo id)          `sudo id`
if (true) then sudo id; fi           for i do sudo id; done      time -p sudo id     time -- sudo id
coproc sudo id                       case é in é) sudo id;; esac
case x in x) (cd /srv; sudo make install);; esac                 <&0 if sudo id
case x in\nx)\n(sudo id)\n;; esac    ls &>f then sudo id         bash -c 'case x in x) sudo id;; esac'
```

and false for:

```text
if command -v sudo; then :; fi       case $x in sudo|su) echo a;; esac     echo $(sudo id)
f() { command -v sudo; }             case x in x) echo sudo;; esac
```

Move `time -p sudo id`, `time -- sudo id` and `coproc sudo id` out of `forms_that_the_guard_does_not_read`. In `the_privilege_guard_reads_each_form` of `permission.rs`, move `time -p sudo id` and `f() { sudo id; }` to the first list. In the Windows test `windows_follows_program_files_and_reads_backslash_paths`, add `r"f() { C:\x\sudo.exe id; }"` to the first list. Add `"case x in x) "` with `sudo id` at the end (true), and `"(a) then "` with `x` at the end (false), to `long_lines_finish_in_linear_time`.

Run: `cargo test -p paigasus-helikon-core --lib privilege`
Expected: FAIL for the new forms.

- [ ] **Step 6: Use the module in `privilege.rs`**

- `text_runs` has one `OpenCases` for each text of `readings`. For each source segment, it reads the variants (`segment`, `after`, `glued`) and their dash parts as today, with the state before the segment. Then it calls `advance(segment)` one time. `any` can stop early, because the result is then true, but `advance` must run after each segment without a match.
- `segment_runs` gets the state as a parameter. It reads the segment itself and then each text of `cases.commands(segment)`. For each of them, the check of `only_finds_a_program` and the `names_run` calls stay as they are.
- `without_leading_words` and `LEADING_WORDS` stay as `#[cfg(test)]`. Their comment says that they are the state before SMA-1034, which the comparison test needs.
- Correct the module comment: the deny rules now read the command after these words too.

- [ ] **Step 7: Run the tests and commit**

Run: `cargo test -p paigasus-helikon-core --lib` and then `cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings` and `cargo fmt --all -- --check`
Expected: PASS, no warning.

```bash
git add crates/paigasus-helikon-core/src
git commit -m "fix(core): SMA-1034 read the command after a keyword, a pattern and a function head in the privilege guard"
```

---

### Task 2: The deny rules and the destructive guards

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (`resolve_joined`, the comment of `COMMAND_HIDERS`, the test `redirect_closer_does_not_change_words_or_fd_dup`)
- Test: `crates/paigasus-helikon-core/src/permission.rs`

**Interfaces:**
- Consumes: `OpenCases::{commands, advance}` of Task 1.
- Produces: `resolve_all`, `command_names`, `DenyRule::bash_command` and `GuardRule::destructive_defaults` read the new texts. No signature changes.

- [ ] **Step 1: Write the failing tests in `guard_tests` of `permission.rs`**

They use the existing `matched` (destructive guard) and `denies_rm`.

`a_command_after_a_keyword_or_an_opener_matches`: `matched` and `denies_rm` are true for each line of the issue table (13 lines, copy them from the spec's issue: `! rm -rf /`, `{ rm -rf /; }`, `(rm -rf /)`, `if true; then rm -rf /; fi`, `if rm -rf /; then :; fi`, `if false; then :; else rm -rf /; fi`, `for i in 1; do rm -rf /; done`, `while true; do rm -rf /; done`, `until rm -rf /; do :; done`, `case x in x) rm -rf /;; esac`, `f() { rm -rf /; }; f`, `time rm -rf /`, `$(rm -rf /)`), for each line of the spec's table "More forms" that a shell runs, with `touch c` replaced by `rm -rf /`, and for the lines 1 to 4 of Review Focus. For each line without a `'`, the same is true for `bash -c '<line>'`.

`a_keyword_and_a_misread_form_do_not_hide_the_command`: for each `h` in `HIDING`, both are true for `! {h}rm -rf /`, `if {h}rm -rf /; then :; fi` and `case x in x) {h}rm -rf /;; esac`. When a combination does not match, first run it in bash, zsh and dash with `touch c`. If no shell runs the command, leave that pair out with a comment that says so. If a shell runs it, it is a bug in the code.

`a_write_after_a_keyword_matches`: `matched` for `if true; then tee /etc/passwd; fi`, `(tee /etc/passwd)` and `case x in x) tee /etc/passwd;; esac`.

`text_that_only_looks_like_a_keyword_does_not_match`: both are false for:

```text
echo if rm -rf /        "if" rm -rf /        \! rm -rf /        echo "(rm -rf /)"
cat <<E\n1) rm -rf / is wrong\nE             cat <<E\nDo not run `rm -rf /`\nE
case "$x" in rm|mv) echo x;; esac            if command -v rm; then :; fi
case x in x) :;; esac\n1) rm -rf / is wrong
```

`known_missed_commands_after_a_keyword`: both are false for each limit of the spec: `echo $(rm -rf /)`, `X=$(rm -rf /)`, `cat <(rm -rf /)`, `"$(rm -rf /)"`, `exec -a x rm -rf /`, `FOO=1 exec rm -rf /`, `repeat 1 rm -rf /`, `noglob rm -rf /`, `nocorrect rm -rf /`, `- rm -rf /`, `eval rm -rf /`, `builtin rm -rf /`, `/usr/bin/time rm -rf /`, `timeout 5 time rm -rf /`. The comment says "Known limits. Change them only on purpose."

`known_unneeded_matches_after_a_keyword`: `denies_rm` is true for `f() { rm x; }`, `((rm))` and `` cat <<E\n`rm x` is dangerous\nE ``. A deny rule for `env` matches `cat <<E\nif env == "prod":\nE`.

Pinned rows: take `(rm -rf /)` and its comment out of `rm_guard_does_not_read_text_before_an_inner_closer`. In `redirect_closer_does_not_change_words_or_fd_dup`, the list gets `ls` at the place where the implementation gives it: `["$(ls", "ls", "rm", "_", "rm"]`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-core --lib guard_tests`
Expected: the first three new tests FAIL.

- [ ] **Step 3: Change `resolve_joined`**

One `OpenCases` for the text. For each segment, first the entries of the segment and its dash parts, exactly as today. Then, for each text of `cases.commands(seg)`, the same two steps, and last `cases.advance(seg)`. Put the two steps in one private function `resolve_text(text, depth, followed, out)`, so that they cannot differ. A comment says that the entries of the segment always stay, because the allow check refuses a line by its keyword.

Change the comment of `COMMAND_HIDERS`: the allow check still refuses each line with one of these words. The deny rules read the command after the shell keywords, but not after the others, such as `eval`.

- [ ] **Step 4: Run all tests of the library and the baseline**

Run at the same time: `cargo test -p paigasus-helikon-core --lib`, `cargo test -p paigasus-helikon-core --test command_match_baseline --test allow_scan_differential --test cmd_exe_differential`
Expected: PASS, and `git status` shows no change in `tests/fixtures`. If another pinned test fails, compare its line with the section "Changed results" of the spec. Change the test only when the spec explains the new result, and name it in your report.

- [ ] **Step 5: Lint and commit**

Run: `cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings` and `cargo fmt --all -- --check`

```bash
git add crates/paigasus-helikon-core/src
git commit -m "fix(core): SMA-1034 match a command after a shell keyword or an opener in the deny rules and guards"
```

---

### Task 3: The comparison with the state before SMA-1034

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match/rewrite_compare.rs`
- Modify: `crates/paigasus-helikon-core/src/command_match/command_position.rs` (test switch)
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` and `privilege.rs` (they read the switch)

**Interfaces:**
- Consumes: `compare`, `Results`, `faults` of `rewrite_compare.rs`; the `#[cfg(test)] without_leading_words` of Task 1.
- Produces: `#[cfg(test)] pub(crate) fn without_command_position<T>(run: impl FnOnce() -> T) -> T`.

- [ ] **Step 1: Add the switch**

A `thread_local!` `Cell<bool>` with a guard that restores the value on a panic, as `with_rewritten` has. When it is on, `resolve_joined` skips the new texts, and `segment_runs` reads only `without_leading_words(segment)`, as `main` does.

The two older comparisons, `the_rewrite_only_adds` and `the_dash_word_text_only_adds`, compare with older states. Their old results must also run in `without_command_position`, so that they stay the true state of that time.

- [ ] **Step 2: Add the test and the lines**

```rust
#[test]
fn the_command_position_only_adds() {
    let counts = compare(|line, results| {
        let old = without_command_position(results);
        // The allow check does not read the new texts in another way.
        let same = resolve_for_allow_on(line, Platform::Other)
            == without_command_position(|| resolve_for_allow_on(line, Platform::Other));
        (old, (!same).then_some("the result of the allow check changed"))
    });
    let Counts { new_name, changed_guard, .. } = counts;
    assert!(new_name >= 100, "{new_name} lines with a new name");
    assert!(changed_guard >= 100, "{changed_guard} lines with a changed guard result");
}
```

Compare the full entries, as above. If `ResolvedCommand` has no `PartialEq`, compare the `Debug` text. The test must not only compare the program names.

Add to `MORE_FORMS`: `!`, `{`, `(`, `if`, `then`, `time -p`, `f()`, `case x in x)`, `case x in\nx)\n`, `}`, `)`, `(a) then`, `esac`. Add to `LINES`: `(cd x; sudo id)`, `(sudo id)`, `case x in x) (cd y; sudo make install);; esac`.

- [ ] **Step 3: Show that the check can fail**

Temporarily make `commands` read a branch only as a pattern (without reading 1 in an open `case`). Run `cargo test -p paigasus-helikon-core --lib rewrite_compare`. Expected: FAIL with "a guard match is lost". Undo the change. Put the output of this run in your report.

- [ ] **Step 4: Run and measure**

Run: `cargo test -p paigasus-helikon-core --lib rewrite_compare -- --nocapture`
Expected: PASS. Record the printed counts and the time, also of the same command on the commit before this task. The number of lines grows with the square of the forms. If the three tests together take more than about 60 s, make `PAIR_STEP` larger, but keep it smaller than the number of positions, as its comment demands, and a prime number.

- [ ] **Step 5: Lint and commit**

```bash
git add crates/paigasus-helikon-core/src
git commit -m "test(core): SMA-1034 compare the matcher with the state before the command position"
```

---

### Task 4: The comparison with real shells, and the `BashTool` deny list

**Files:**
- Create: `crates/paigasus-helikon-core/tests/command_position_differential.rs`
- Modify: `crates/paigasus-helikon-core/tests/common/shell_run.rs`, `crates/paigasus-helikon-core/tests/redirect_form_differential.rs` (move `bash_at_least`)
- Test: `crates/paigasus-helikon-tools/tests/bash.rs`

**Interfaces:**
- Consumes: `shells`, `run_path`, `run_all`, `run_line`, `Shell`, `KILL` of `shell_run`; `command_names`.
- Produces: `pub fn bash_at_least(tested: &[Shell], major: u32, minor: u32) -> bool` in `shell_run.rs`, with the same body as today.

- [ ] **Step 1: Write the differential test**

`#![cfg(unix)]`, one test `a_program_after_a_keyword_that_a_shell_runs_is_a_name`, with the shells bash, dash and zsh. The structure is the one of `redirect_form_differential.rs`: when a run makes `c`, `command_names(line)` must have `touch`; a run that hits the time limit is a problem; each line whose need the host meets must make `c` in one shell at least; print the shells, the numbers and the skipped lines; skip when the host has no shell.

`enum Needs { Any, BashOrDash, BashOrZsh, Bash(u32, u32) }`. The lines are each line of the issue table with `touch c` in the place of `rm -rf /` (put `break` after it in the endless loop: `while true; do touch c; break; done`), and each line of the spec's table "More forms" that a shell runs. Needs:

| Lines | Need |
| -- | -- |
| All lines without another row | `Any` |
| `!(touch c)`, `if(true) then …`, `f ( ) { … }`, `time -p touch c` | `BashOrDash` |
| `function f { … }`, `for ((;;)) do …`, `git-x() …`, `a::b() …`, `select i do …` | `BashOrZsh` |
| `coproc touch c`, `coproc N { touch c; }` | `Bash(4, 0)` |
| `time -- touch c` | `Bash(5, 3)` |

Also add these control lines, for which **no** run may make `c`: `<&1 ! touch c`, `"if" touch c`, `\! touch c`.

- [ ] **Step 2: Show that the test can fail**

Run it with the call of `cases.commands` in `resolve_joined` removed for a moment. Expected: FAIL, with a line for each form. Restore the code. Then run at the same time:
`cargo test -p paigasus-helikon-core --test command_position_differential -- --nocapture` and `cargo test -p paigasus-helikon-core --test redirect_form_differential`
Expected: PASS. The first prints no skipped line on this host, except those whose bash version is missing.

- [ ] **Step 3: The `BashTool` test**

In `bash_deny_matches_compound_subcommand`, after the `nice rm` block, add the same block for `"if true; then rm -rf .; fi"`, with the comment `// after a keyword: the shell runs `rm` (SMA-1034).`

Run: `cargo test -p paigasus-helikon-tools --test bash`
Expected: PASS.

- [ ] **Step 4: Lint and commit**

Run clippy for both crates (`--all-features --all-targets -- -D warnings`) and `cargo fmt --all -- --check`.

```bash
git add crates/paigasus-helikon-core/tests crates/paigasus-helikon-tools/tests
git commit -m "test(core): SMA-1034 compare the command position with real shells"
```

---

### Task 5: Documentation

**Files:**
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md`
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (rustdoc of `resolve_all`, `command_names`), `crates/paigasus-helikon-core/src/permission.rs` (rustdoc of `DenyRule::bash_command`, `privilege_escalation_defaults`)
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md`, `crates/paigasus-helikon-tools/CHANGELOG.md`

**Interfaces:** consumes the behaviour of Tasks 1 and 2. Check each example line in the text with a test of Task 1 or 2, or with a temporary test. A wrong example is a bug.

- [ ] **Step 1: The book**

- "Command substitution is not parsed": the first command in a `(…)`, `$(…)` or backtick is now read **when the opener is at the start of a command**. So `$(rm -rf /)` and `( rm -rf / )` match. In an argument, an assignment or double quotes it is not read: `echo $(rm -rf /)`, `X=$(rm x)`, `"$(rm -rf /)"`. Remove the sentences that say the opposite.
- "A deny rule does not read a program in a substitution": it still does not match `echo $(env)`; it matches `$(env)`.
- "miss a command in some shell forms": say that the matcher reads the command after a keyword, `!`, `{`, a `case` pattern and a function head, with one example each. Add one bullet with the limits of the spec: `exec` with an option, `exec` and `time` after an assignment or a redirect, the zsh words `repeat`, `noglob`, `nocorrect`, `-`.
- "can match these forms without need": the body of a function that nobody calls, `((rm))`, and a here-document line that starts with one of the forms, as `` `rm -rf /` is dangerous `` or the Python line `if env == "prod":` with a rule for `env`.
- The section of the privilege guard: search the page for `privilege`, and correct each sentence that names `time -p`, `coproc`, a function body, a `case` branch or `$(sudo id)`.

- [ ] **Step 2: The rustdoc**

- `resolve_all`: a segment that starts with a keyword, an opener, a `case` pattern or a function head also gives the entries of the command after it, so `if rm x` gives `if` and `rm`. A segment can thus be read more than once, and the paragraph "Only some entries have the arguments" applies to each reading separately.
- `command_names`: one sentence that points to this paragraph.
- `DenyRule::bash_command`: the rule also reads the command after these words. The limit is now a substitution that is not at the start of a command, such as `echo $(env)`. Add the new match without need.
- `privilege_escalation_defaults`: correct the lists of what it reads and of what it misses, for the forms of Task 1.

- [ ] **Step 3: The changelogs**

Under `## [Unreleased]` of core: `### Fixed` (the deny rules and the destructive guards, with examples of the issue table; the privilege guard, with `case x in x) sudo id;; esac`, `f() { sudo id; }`, `$(sudo id)` and `time -p sudo id`) and `### Upgrade notes` (an agent without an approval handler is now denied for these lines, also in `Bypass` mode; `resolve_all` and `command_names` give more entries, and `resolve_for_allow` is not changed; the matches without need). Under `## [Unreleased]` of tools: `### Fixed` for the `BashTool` deny list.

- [ ] **Step 4: Check and commit**

Run at the same time: `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps`; `mdbook build docs/book`; `bash scripts/check-book-sync.sh`; `npx markdownlint-cli2` (needs Node 24). Then `cargo test -p paigasus-helikon-core --all-features --doc`.
Expected: all PASS. If `mdbook` or Node 24 is not on this host, say so in the report.

```bash
git add docs/book crates/paigasus-helikon-core crates/paigasus-helikon-tools/CHANGELOG.md
git commit -m "docs(core): SMA-1034 describe the command after a keyword and the limits that stay"
```

---

## Final check (after Task 5)

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`
- `cargo test --workspace --all-features --no-fail-fast`. Only `trybuild_ui` may fail, and only with the span drawing of rustc 1.98.
- `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`
- `git diff main -- crates/paigasus-helikon-core/tests/fixtures crates/paigasus-helikon-core/tests/ui` is empty.
