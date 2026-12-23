# Command After a Misread Redirect Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The deny rules, the guards and the allow check find a command behind each redirect, assignment and substitution form that the matcher misreads today.

**Architecture:** A new linear scanner writes the misread forms in a form that the present parser reads. `readings` adds the rewritten texts at the end of its list, so each consumer gets them and no match is lost. Two small changes complete it: `env _` in the wrapper walk, and Windows names in the privilege guard.

**Tech Stack:** Rust 1.94, crates `paigasus-helikon-core` and `paigasus-helikon-tools`. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-23-sma-1022-command-after-descriptor-copy-design.md`. Read it in full before each task. Its levels table, rules table and "Details" list are normative and are not repeated here.

## Global Constraints

- **No match is lost.** Each name and each guard match of `3137f594` stays. A reading is only added.
- **No `None` becomes `Some`** in `resolve_for_allow`.
- The work stays linear in the length of the line. No recursion over the levels, no walk over the stack, no search for the end of a level.
- `join_lines`, `split_operators`, `resolve_command` and the fixture `tests/fixtures/command_match_baseline.jsonl` do not change.
- No new dependency. No hand bump of a version.
- Only the tests that the spec lists under "Changed results", and those that a task names, change. If another test fails, stop and report it. Do not edit it.
- A test must never start `rm`, `reboot`, `sudo`, `doas`, `su`, `pkexec` or `run0`. A shell test runs `touch c`.
- Comments, rustdoc and documents use ASD-STE100 Simplified Technical English, as the text around them.
- Commit messages: `<type>(core): SMA-1022 <message>`, last line `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. Stage explicit paths. Never use `git add -A` or `git stash`.
- Run all commands from the worktree root. Do not run a git command that moves `HEAD` or a branch. Do not push.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-core -p paigasus-helikon-tools --all-features --all-targets -- -D warnings`.

Shorthand: `CORE` is `crates/paigasus-helikon-core`, `CM` is `CORE/src/command_match`, `TOOLS` is `crates/paigasus-helikon-tools`.
"Run the core tests" means `cargo test -p paigasus-helikon-core --all-features --no-fail-fast -- --skip trybuild_ui`. The test `trybuild_ui` fails on this host before any change (5 of 8 cases). Do not regenerate its files.

## Review Focus

1. A usual `git commit -m "$(cat <<'EOF' … EOF)"` whose message names `sudo` or `rm -rf /` inside a sentence must not start to ask. Test in Task 2.
2. A shift in arithmetic, `X=$((1 << 2)) rm -rf /`, is not a here-document, so the guard must match. Tests in Tasks 1 and 2.
3. An array over more than one line with a comment that has a quote or a `)`, then a command after it, must still give that command. Test in Task 2.
4. Substitutions as plain arguments (`diff <(sort a) <(sort b)`, `echo "$(date)" > out.txt`, `tee >(grep sudo) <f`) must give no new match. Test in Task 2.
5. A line with CRLF ends (`<&1 rm -rf /\r\n`) must behave as `rm -rf /\r\n` does without the redirect. Test in Task 2.

## File Structure

| File | Responsibility |
| -- | -- |
| `CM/redirect_rewrite.rs` (new) | the scanner `rewrite` and its table tests |
| `CORE/src/command_match.rs` | `readings` adds the rewritten texts; `#[cfg(test)]` switch |
| `CM/wrapper_walk.rs` | `env _`; `Names::Base(Platform)` |
| `CM/cmd_exe.rs` | derives of `Platform` |
| `CM/privilege.rs` | Windows names and the second Windows reading |
| `CM/rewrite_compare.rs` (new, `#[cfg(test)]`) | generated comparison with and without the rewritten texts |
| `CORE/tests/redirect_form_differential.rs` (new) | the forms in real shells |
| `CORE/src/permission.rs`, `CM/allow_rules.rs`, `TOOLS/tests/bash.rs` | rule-level tests |
| book, rustdoc, two `CHANGELOG.md` | documents |

---

### Task 1: The scanner

**Files:**
- Create: `CM/redirect_rewrite.rs`
- Modify: `CORE/src/command_match.rs` (add `mod redirect_rewrite;` after `mod privilege;`)

**Interfaces:**
- Consumes: `super::Comments` (`Read`, `Ignore`, `Remove`), `super::join_continued_lines` in tests.
- Produces: `pub(super) fn rewrite(command: &str, comments: Comments) -> Cow<'_, str>`. It gives `Cow::Borrowed` when there is no edit.

The module has no caller until Task 2, so put `#![cfg_attr(not(test), allow(dead_code))]` in it. Task 2 removes that line.

**Structure to use.** One loop over the bytes, a `Vec<Level>`, a `Vec<Edit>`, and one `String` build at the end.

```rust
/// Replace `from..to` of the source with `text`.
struct Edit { from: usize, to: usize, text: &'static str }

struct Level {
    kind: Kind,              // Command, Arithmetic, Array, Parameter, Backtick, String, Subscript
    start: usize,            // the first byte of the opener, with its `$`, `<`, `>` or `=`
    first_edit: usize,       // `edits.len()` when the level opened
    replaced: bool,          // a substitution: becomes `_` when it closes. False for `( … )`, a string, an inner arithmetic level
    keep: bool,              // the mark of the spec
    in_string: bool,         // a string is open between this level and the nearest command level
}
```

- Close a `replaced` level without `keep`: `edits.truncate(first_edit)`, then push `Edit { from: start, to: end, text: "_" }`. Close any other level: keep its edits, and `parent.keep |= keep`. This gives "outermost" without a search, because the outer level drops the edit of the inner one.
- `$((` pushes two levels: a `replaced` one that starts at `$`, and an inner arithmetic one.
- `keep` is set only when the **top** level is a command level (Command, Array, Backtick or a subshell). So the `<<` of `$((1 << 2))` does not set it.
- Store the index of the open Backtick level. An unescaped backtick truncates the stack to that index and closes the level. This also ends an open `'` or comment that started in it. Save and restore the index when a level closes, because a `$(…)` in backticks can hold its own pair.
- A Subscript level also stores the start of its word and whether a `{` comes before the name. Its close decides: `}` and then `<` or `>` (named descriptor, delete the whole word), `=` or `+=` (assignment, delete from `[` up to the `=`), else no edit. Before each deletion, truncate the edits to `first_edit`.
- The scan state of a word is: at a word start, the next word is a redirect target, or in a word. After a level closes, the scan is in a word. After a subshell closes, it is at a word start.
- Look ahead with a helper that skips each `\` and newline pair. Use it for each operator, name and `$(`.

- [ ] **Step 1: Write the failing table tests** in `CM/redirect_rewrite.rs`

`changed` checks `rewrite(text, Comments::Read)`. `same` checks that the result is `Cow::Borrowed`.

```rust
#[test]
fn copies_and_joined_dashes() {
    changed(&[
        ("<&1 rm -rf /", "< 1 rm -rf /"),
        ("<& 1 x", "<  1 x"),
        ("<&\t1 x", "< \t1 x"),
        ("0<&0 x", "0< 0 x"),
        ("<&$fd x", "< $fd x"),
        ("<&- x", "< - x"),
        ("<&-x", "< - x"),
        ("<& -x", "<  - x"),
        ("<&0<&0 x", "< 0< 0 x"),
        ("<&3->f x", "< 3->f x"),
        ("rm -rf <&0 /", "rm -rf < 0 /"),
        (">&-x", ">&- x"),
        ("2>&-x", "2>&- x"),
        (">& -x", ">& - x"),
        ("<&\"-\"x", "< \"-\"x"),
        ("<&\\-x", "< \\-x"),
        ("(<&0 x)", "(< 0 x)"),
        ("é <&0 ñ", "é < 0 ñ"),
    ]);
    same(&[
        "", "echo x", "x 2>&1", "x >&1", "&>f x", ">&- x", ">&-;x", ">&-|x", ">&->f",
        "x <&& y", "\\<&1 x", "<\\&1 x", "'<&1' x", "\"<&1\" x", "x >|f", "x <>f", "x &", "x\\",
    ]);
}

#[test]
fn named_descriptors() {
    changed(&[
        ("{fd}<f x", "<f x"),
        ("{fd}>f x", ">f x"),
        ("{fd}<&0 x", "< 0 x"),
        ("{fd}<<<y x", "<<<y x"),
        ("{a[0]}<f x", "<f x"),
        ("{a[b[0]]}<f x", "<f x"),
    ]);
    same(&["{fd} <f x", "x{fd}<f x", "{1a}<f x", "{fd}&>f x", ">{fd}>f", "echo {fd} x", "'{fd}'<f x"]);
}

#[test]
fn here_document_and_zsh_operators() {
    changed(&[
        ("<<- E x", "<< E x"),
        (">! f x", "> f x"),
        (">>! f x", ">> f x"),
        ("&>! f x", "&> f x"),
        ("&>>! f x", "&>> f x"),
        (">&|f x", ">f x"),
        (">&! f x", "> f x"),
        (">>& f x", ">> f x"),
        (">>&! f x", ">> f x"),
        (">>&|f x", ">>f x"),
        ("< =(echo a b) x", "< _ x"),
    ]);
    same(&["<<-E x", "<<E x", "&>|f x", ">>|f x", "x =y"]);
}

#[test]
fn assignments() {
    changed(&[
        ("X+=1 x", "X=1 x"),
        ("a[1]=y x", "a=y x"),
        ("a[1]+=y x", "a=y x"),
        ("a[1 + 1]=y x", "a=y x"),
        ("a[b[0]]=y x", "a=y x"),
        ("X=(a b) x", "X=_ x"),
        ("X+=(a b) x", "X=_ x"),
    ]);
    same(&["X=1 x", "1a+=1 x", "a[1] x", "'a[1]=y' x", "x-y+=1"]);
}

#[test]
fn substitutions() {
    changed(&[
        ("<$(echo f) x", "<_ x"),
        ("<`echo f` x", "<_ x"),
        ("<\"$(echo \"f\")\" x", "<\"_\" x"),
        ("<&$((0 + 0)) x", "< _ x"),
        ("< <(echo a b) x", "< _ x"),
        ("<<<$(echo a b) x", "<<<_ x"),
        ("<${y:-f } x", "<_ x"),
        ("X=$(echo a b) x", "X=_ x"),
        ("X=\"$(echo \"a b\")\" x", "X=\"_\" x"),
        ("X=$((1 + 2)) x", "X=_ x"),
        ("X=$(((1 + 2) * 3)) x", "X=_ x"),
        ("X=$((1 << 2)) x", "X=_ x"),
        ("X=$[1 + 2] x", "X=_ x"),
        ("$[a[1] + 2] x", "_ x"),
        ("X=<(echo a b) x", "X=_ x"),
        ("X=`echo it's` x", "X=_ x"),
        ("timeout $(echo 5) x", "timeout _ x"),
        ("echo $(a $(b c) d) x", "echo _ x"),
        ("(echo $(a b)) x", "(echo _) x"),
        (">/etc/$(date +%s) x", ">/etc/_ x"),
        (">|$(echo a b) x", ">|_ x"),
        ("echo ${#y} x", "echo _ x"),
        ("X=$(echo a[) x", "X=_ x"),
        ("X=$(echo ')') x", "X=_ x"),
        ("X=$(echo a # b)\n) x", "X=_ x"),
        ("é=$(ü b) <&0 ñ", "é=_ < 0 ñ"),
    ]);
    same(&["echo '$(a b)' x", "echo \\$x", "echo $x", "f() { x; }"]);
}

/// A quote in a `${…}` has a meaning only when no string is open around it.
#[test]
fn quotes_in_a_parameter() {
    changed(&[
        ("v=${l%% #*}; <&0 x", "v=_; < 0 x"),
        ("\"${y#(}\"; <&0 x", "\"_\"; < 0 x"),
        ("\"${y:-don't}\"; <&0 x", "\"_\"; < 0 x"),
        ("X=\"${Y:-\"a b\"}\" x", "X=\"_\" x"),
        ("echo \"$(echo ${y:-'a}'})\"; <&0 x", "echo \"_\"; < 0 x"),
        ("echo \"${a:-${b:-don't}}\"; <&0 x", "echo \"_\"; < 0 x"),
        ("echo \"${y#<(}\"; <&0 x", "echo \"_\"; < 0 x"),
    ]);
}

/// An open level, or a level with a here-document, keeps its text and its edits.
#[test]
fn levels_that_stay() {
    changed(&[
        ("rm a[ <&0 -rf /", "rm a[ < 0 -rf /"),
        ("echo $( <&0 x", "echo $( < 0 x"),
        ("echo $( $(a b) x", "echo $( _ x"),
        ("cat <<E\n${ a\nE\n<&0 x", "cat <<E\n${ a\nE\n< 0 x"),
        ("M=$(cat <<E\n1) y\nE\n)\n<&0 x", "M=$(cat <<E\n1) y\nE\n)\n< 0 x"),
        ("M=$( (cat <<E\ny\nE\n) ) <&0 x", "M=$( (cat <<E\ny\nE\n) ) < 0 x"),
        ("M=$(cat <<<y) x", "M=_ x"),
    ]);
}

#[test]
fn comment_modes() {
    let line = "echo # <&0 x\n<&0 y";
    assert_eq!(rewrite(line, Comments::Read), "echo # <&0 x\n< 0 y");
    assert_eq!(rewrite(line, Comments::Remove), "echo # <&0 x\n< 0 y");
    assert_eq!(rewrite(line, Comments::Ignore), "echo # < 0 x\n< 0 y");
    let line = "echo a # c\\\n<&0 x";
    assert_eq!(rewrite(line, Comments::Read), "echo a # c\\\n< 0 x");
    assert_eq!(rewrite("# it's\n<&0 x", Comments::Ignore), "# it's\n<&0 x");
}

/// A `\` and a newline in a form are read as nothing.
#[test]
fn continued_lines() {
    for line in [
        "<\\\n&1 x", "<&\\\n-x", ">\\\n&-x", ">&\\\n-x", "{f\\\nd}<f x", "{fd}\\\n<f x",
        "<<\\\n- E x", "<<-\\\n E x", ">\\\n! f x", ">>\\\n&\\\n| f x", "X+\\\n=1 x",
        "a\\\n[1]\\\n=y x", "X=$\\\n(a b) x", "X=$(\\\n(1 + 2)\\\n) x", "X=\\\n(a b) x",
    ] {
        let plain = line.replace("\\\n", "");
        assert_ne!(rewrite(&plain, Comments::Read), plain.as_str(), "{line:?}");
        let got = join_continued_lines(&rewrite(line, Comments::Read), Comments::Read).into_owned();
        assert_eq!(got, rewrite(&plain, Comments::Read), "{line:?}");
    }
}

#[test]
fn long_lines_finish_in_linear_time() {
    let lines = |n: usize| {
        let mut lines: Vec<String> = [
            "<&0 ", "<&-x ", ">&-x ", "{fd}<f ", "{a[0]}<f ", "<<- E ", ">! f ", ">>&| f ",
            "X+=1 ", "a[1 + 1]=x ", "$(a b) ", "`a b` ", "\"$(a \"b\")\" ", "X=(a b) ",
            "<$(", "X=\"$(", "<`", "<${", "a[", "{a[", "$((", "$[", "{", "\\\n", "a\\\n", "é[",
        ]
        .iter()
        .map(|form| form.repeat(n))
        .collect();
        lines.push("$(".repeat(n) + &"<<a ".repeat(n));
        lines.push("$(".repeat(n) + &"`x` ".repeat(n));
        lines.push("$(".repeat(n) + &")".repeat(n));
        lines.push("\"${x:-".repeat(n) + &"'".repeat(n));
        lines
    };
    for mode in [Comments::Read, Comments::Ignore, Comments::Remove] {
        assert_linear(10_000, lines, |line| rewrite(line, mode).len());
    }
}
```

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-core --all-features --lib redirect_rewrite`
Expected: FAIL (give `rewrite` the body `Cow::Borrowed(command)` first, so that the tests compile).

- [ ] **Step 3: Implement `rewrite`** as the structure above and the spec say. If a row of the table does not agree with the spec, stop and report it.

- [ ] **Step 4: Run the tests and see them pass**

Run: the command of Step 2. Expected: all PASS, in less than about 60 seconds.

- [ ] **Step 5: Commit** `CM/redirect_rewrite.rs` and `command_match.rs`: `feat(core): SMA-1022 rewrite the redirect and substitution forms that the matcher misreads`

---

### Task 2: The rewritten readings and `env _`

**Files:**
- Modify: `CORE/src/command_match.rs` (`readings` and tests), `CM/redirect_rewrite.rs` (remove the `allow`), `CM/wrapper_walk.rs` (`step` and tests), `CORE/src/permission.rs` (tests), `CM/privilege.rs` (one test)

**Interfaces:**
- Consumes: `rewrite` of Task 1.
- Produces: `#[cfg(test)] pub(crate) fn without_rewrite<T>(run: impl FnOnce() -> T) -> T` in `command_match.rs`. In `run`, on this thread, `readings` gives only the old list. Task 3 uses it.

- [ ] **Step 1: Write the failing tests**

In `command_match.rs`:

```rust
#[test]
fn a_command_after_a_misread_form_is_an_entry() {
    assert_eq!(programs("<&0 ls"), ["0", "ls"]);
    assert!(programs("X=$(echo a b) ls").contains(&"ls".to_owned()));
    assert_eq!(readings("echo x").len(), 1);
    assert_eq!(readings("<&0 ls"), ["<&0 ls", "< 0 ls"]);
    assert_eq!(without_rewrite(|| programs("<&0 ls")), ["0"]);
    assert!(readings("<&0 a # it's <&0 b\n<&0 c").len() <= 6);
}

#[test]
fn lines_with_a_misread_form_stay_none_for_allow() {
    for line in ["<&- ls", "<&0 PATH=. ls", "{fd}<f ls", "<$(echo f) ls", "X=$(echo a b) ls", "sudo <&0 ls"] {
        assert!(sh_allow(line).is_none(), "{line:?}");
    }
}
```

In `wrapper_walk.rs`:

```rust
/// `_` is a substitution that the rewrite replaced. `env` can read it as an assignment.
#[test]
fn a_replaced_substitution_after_env() {
    assert_eq!(progs(&line("env _ x")), ["_", "x"]);
    assert_eq!(progs(&line("env _ _ x")), ["_", "_", "x"]);
    assert_eq!(progs(&line("env -i _ x")), ["_", "x"]);
    assert_eq!(progs(&line("sudo _ x")), ["_"]);
    assert_eq!(progs(&line("env _x y")), ["_x"]);
    let w = run(&line("env _ x"));
    assert_eq!(w.readings.iter().map(|r| r.main).collect::<Vec<_>>(), [true, false]);
}
```

In `permission.rs`, module `guard_tests`: a constant `HIDING: &[&str]` with a form for each row of the first spec table, written as the text before the command. Copy each form of the table (also those after a `…`). It starts with:

```rust
const HIDING: &[&str] = &[
    "<&1 ", "<& 1 ", "0<&0 ", "<&$fd ", "<&- ", "<&-", "<& -", ">&-", "2>&-", ">& -",
    "{fd}<f ", "{fd}>f ", "{fd}<&0 ", "{fd}<<<x ", "{a[0]}<f ",
    "<$(echo f) ", "<`echo f` ", "<\"$(echo \"f\")\" ", "<&$((0 + 0)) ", "< <(echo a b) ",
    "<<<$(echo a b) ", "<${x:-f } ", "X=$(echo a b) ", "X=\"$(echo \"a b\")\" ", "X=$((1 + 2)) ",
    "X=$((1 << 2)) ", "X=$[1 + 2] ", "X=<(echo a b) ", "X=(a b) ", "timeout $(echo 5) ",
    "env $(echo A=b) ", "X+=1 ", "a[1]=x ", "a[1 + 1]=x ", "<<- E ", ">! f ", ">>! f ", "&>! f ",
    ">&|f ", ">>& f ", ">>&! f ", ">>&| f ", "< =(echo a b) ",
];
```

The tests, with these names and assertions:

- `a_command_behind_a_misread_form_matches`: for each `h` in `HIDING`, and each line of `[h+c, "echo a; "+h+c, "echo x &>f "+h+c]` and `bash -c '<h+c>'` (skip the last one only when `h` has a `'`): with `c = "rm -rf /"`, the deny rule for `rm` and `matched` are true. With `c = "sudo id"`, `runs_privilege_escalation` is true.
- `words_after_a_later_copy_match`: `matched` is true for `rm -rf <&0 /`, `tee <&0 /etc/passwd`, `bash <&0 -c 'rm -rf /'`, `timeout <&0 5 rm -rf /`, `>&-# it's\nrm -rf /`, `X=(\n a # it's )\n b\n)\nrm -rf /`, `X=(\n a # b)\n)\nrm -rf /`.
- `misread_forms_without_a_hidden_command_do_not_match`: neither the deny rule for `rm`, nor `matched`, nor the privilege guard matches `echo x <&0`, `cat <&0`, `echo {fd} rm`, `X=$(echo rm) ls`, `diff <(sort a) <(sort b)`, `echo "$(date)" > out.txt`, `tee >(grep sudo) <f`, `X=$(\n# a) rm -rf / is not safe\necho b\n)`. For `echo <&0 rm -rf /` only the deny rule and `matched` are checked, because the privilege guard has a known match for that shape.
- `a_message_in_a_here_document_gives_no_new_match`: for each text below, the three results are equal to those in `without_rewrite`, and the privilege guard and `matched` are false for the first two: `MSG=$(cat <<EOF\n1) sudo apt install x\nEOF\n)`, `MSG=$(cat <<EOF\n1) rm -rf / is dangerous\nEOF\n)`, `git commit -m "$(cat <<'EOF'\nfix: ask before sudo (see 1)\n\n1) do not run rm -rf / here\nEOF\n)"`.
- `a_carriage_return_does_not_hide_a_command`: for `c` in `rm -rf /\r\n` and `rm -rf /\r\necho a\r\n`, `matched("<&1 " + c) == matched(c)`, and the deny rule for `rm` matches `"<&1 " + c`.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p paigasus-helikon-core --all-features --lib command_match` and `… --lib guard_tests`
Expected: the new tests FAIL. The tests for lines that must not match can pass already.

- [ ] **Step 3: Change `readings`**

Make the three texts of today with a local function that gets `text_of: impl Fn(Comments) -> Cow<str>`, and call it for the source and then for the rewritten text. In the second pass, each mode is `join_lines(&rewrite(command, mode), mode)`. A mode whose `rewrite` is `Cow::Borrowed` adds no text. The `removed_quote` rule for `Comments::Remove` applies in the same way in the two passes. Add only a text that is not in the list. Keep the order: all old texts first.

- [ ] **Step 4: Change `step` in `wrapper_walk.rs`**

In the last branch (the word is the program): when `wrapper == "env"`, `word == "_"` and the source is `Source::Word`, call `program(walker, &mut done, state.main)` as now, and then push `State { main: false, operand: true, ..state }` to `next`.

- [ ] **Step 5: Update the tests that the spec names**

- `command_match.rs`: `segment_readings_gives_each_segment_and_each_dash_part` gets the segments of the new text at the end. In `an_ampersand_redirect_is_read_both_ways`, `redirect_closer_does_not_change_words_or_fd_dup`, `command_names_has_each_removed_wrapper_once` and `argument_candidates_end_at_an_unpaired_closer`, change only rows with a form of the spec. Each new list must have each old name, and the old list must be its start. For `last_candidates`, which reads the last entry, make the assertion on `without_rewrite` for the rows that change.
- `permission.rs`: from `clobber_known_missed`, move these five lines to a new test `clobber_lines_that_the_rewrite_reads` that asserts `matched`: the two `A=${x%</x>;*}` lines, `echo x &>${A#(}f rm -rf /`, `echo x &>f rm ${A%)} -rf /` and `` echo `a | b` &>f rm `x` -rf / ``. The other three lines stay.
- `privilege.rs`: move `bash <&0 -c 'sudo id'` and `timeout <&0 5 sudo id` to `a_command_after_an_input_descriptor_is_read`. The two lines that ask without need stay in their test. Change its name and comment to fit.

- [ ] **Step 6: Add the forms to the linear-time tests**

In `privilege.rs` `long_lines_finish_in_linear_time`, add `("<$(".repeat(n) + "x", false)`, `("X=\"$(".repeat(n) + "x", false)`, `("a[1]=x ".repeat(n) + "sudo id", true)`, `("$(a b) ".repeat(n), false)` and `("env _ ".repeat(n) + "sudo id", true)`. In `allow_rules.rs`, add `"<&-x ".repeat(n)`, `"env _ ".repeat(n) + "ls"` and `"echo a[ ".repeat(n)`.

- [ ] **Step 7: Run the core tests.** Expected: all PASS, also `command_match_baseline` with an unchanged fixture.

- [ ] **Step 8: Commit:** `fix(core): SMA-1022 read the command after each misread redirect, assignment and substitution`

---

### Task 3: The allow check and the generated comparison

**Files:**
- Create: `CM/rewrite_compare.rs`, with `#[cfg(test)] mod rewrite_compare;` in `command_match.rs`
- Modify: `CORE/src/permission.rs` (tests), `CM/allow_rules.rs` (two test comments), `TOOLS/tests/bash.rs` (tests)

**Interfaces:**
- Consumes: `without_rewrite`, `command_names`, `resolve_for_allow_on(line, Platform::Other)`, `runs_privilege_escalation`, `GuardRule::destructive_defaults()`.

- [ ] **Step 1: Write the rule tests.** Follow the existing allow-rule tests in `permission.rs` and the allow-list tests in `TOOLS/tests/bash.rs`. Gate them with `#[cfg(not(windows))]` where the neighbours do.

- `permission.rs`, `an_allow_rule_reads_the_command_behind_a_form`: a rule for `git` does not match `git status; >&-bash<f`. A rule for `ls` does not match `>! ls bash x`. A rule for `ls` matches `>&-ls` and `ls`. A rule for `0` and a rule for `ls` do not match `<&0 ls`.
- `TOOLS/tests/bash.rs`, `an_allow_list_reads_the_command_behind_a_form`: a list `["echo"]` denies `>&-touch c` in a temporary directory, and no file `c` is there after the call. Do not use `>&-reboot`: before the fix, the tool runs the line. A list `["echo"]` denies `<&0 echo x`, and a list `["0", "echo"]` permits it.

- [ ] **Step 2: Write the comparison** `the_rewrite_only_adds` in `rewrite_compare.rs`

`FORMS` holds each form of `HIDING` in `permission.rs` without its blank at the end, plus `$(a b)`, `"$(a "b")"`, `${x}`, `` `a b` ``, `{fd}`, `a[`, `$(`, `# it's`, `\`, `'` and `"`. `LINES` holds: `rm -rf /`, `sudo -u root rm x`, `env A=b git status`, `bash -c 'rm -rf /'`, `echo a | tee /etc/passwd`, `ls &>f rm x`, `cat <<E\nrm x\nE`, `timeout 5 ls`, `git log; echo x > .env`, `(cd x; rm -rf /)2>&1`. Put each form at each word position (split at `' '`), once joined to the next word and once with a blank. Also do this for each pair of forms at one position. For each line, compare the result with the result in `without_rewrite`:

  - each name of the old `command_names` is in the new list;
  - an old match of a destructive guard or of the privilege guard is still a match;
  - an old `None` of `resolve_for_allow_on` is a new `None`;
  - for each program `p` of a new `Some`: if all entries of the new list have the program `p` (so a rule for `p` matches), then all entries of the old list have it too, or the old list was empty.

Assert also that more than 1,000 lines were compared and that at least 100 lines got a new name, so the test cannot pass without work.

- [ ] **Step 3: Run** `cargo test -p paigasus-helikon-core --all-features --lib -- rewrite_compare an_allow_rule_reads` and `cargo test -p paigasus-helikon-tools --all-features --test bash`. Expected: PASS. If the comparison finds a line, do not weaken it. Report the line.

- [ ] **Step 4: Prove that the comparison can fail.** For a short time, make `readings` return only the rewritten texts, run the test, see it FAIL, and restore the code. Write the result in the report.

- [ ] **Step 5: Correct the two comments in `allow_rules.rs`** ("The parser reads `<&0 x` as a command `0`" and "The caller reads no payload after a `<&0`"): the first reading gives `0`, and the rewritten reading gives `x` and its payload.

- [ ] **Step 6: Commit:** `test(core): SMA-1022 compare the readings with and without the rewritten texts`

---

### Task 4: Windows names in the privilege guard

**Files:**
- Modify: `CM/cmd_exe.rs` (derives), `CM/wrapper_walk.rs` (`Names`), `CM/privilege.rs`, and the rustdoc link in `command_match.rs` near `GuardCommand::word`

**Interfaces:**
- Produces: `Names::Base(Platform)`. `find_base(names, word, platform)` compares `platform.base_name(word)` without case.

- [ ] **Step 1: Write the failing test** in `privilege.rs`. In `windows_compares_the_name_of_the_program_file`, remove the assertion that `C:\Windows\System32\sudo.exe id` does not match.

```rust
#[test]
fn windows_follows_program_files_and_reads_backslash_paths() {
    for line in [
        "bash.exe -c 'sudo id'",
        "env.exe sudo id",
        "ENV.EXE FOO=1 BASH.EXE -lc 'sudo id'",
        r"'C:\x\bash.exe' -c 'sudo id'",
        r"C:\Windows\System32\sudo.exe id",
        r"echo a & C:\Windows\System32\sudo.exe id",
        r#"C:\"Program Files"\sudo.exe id"#,
        r"C:\x\env.exe C:\y\sudo.exe id",
    ] {
        assert!(runs_on(line, Platform::Windows), "{line:?}");
        assert!(!runs_on(line, Platform::Other), "{line:?}");
    }
    for line in [
        r"echo C:\sudo.exe",
        r"type C:\x\sudo.exe",
        "bash.exe -c 'echo sudo'",
        r#"echo "C:\sudo.exe id""#,
        r#"bash.exe -c "C:\sudo.exe id""#,
    ] {
        assert!(!runs_on(line, Platform::Windows), "{line:?}");
    }
}
```

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-core --all-features --lib privilege`. Expected: the new test FAILS.

- [ ] **Step 3: Implement.** `Platform` derives `Debug, Clone, Copy, PartialEq, Eq`. `segment_runs` uses `Names::Base(platform)` in its two places. Add `fn with_slashes(command: &str) -> Cow<'_, str>` to `privilege.rs`: each `\` outside double quotes becomes `/`. Outside quotes, a `"` after a `\` opens a string. In a string, `\"` does not end it. Move the body of `runs_at` that reads `readings(command)` into a function that gets the text and `followed`. At depth 0 with `Platform::Windows`, `runs_at` calls it for the command, and then for `with_slashes(command)` when that is `Cow::Owned`.

- [ ] **Step 4: Add to the linear-time test** a call with `|line| runs_on(line, Platform::Windows)` for `"a\\b ".repeat(n)`, `"\\\"".repeat(n)` and `"bash.exe -c ".repeat(n)`.

- [ ] **Step 5: Run the core tests.** Expected: PASS.

- [ ] **Step 6: Commit:** `fix(core): SMA-1022 follow program files and backslash paths in the privilege guard on Windows`

---

### Task 5: The forms in real shells

**Files:**
- Create: `CORE/tests/redirect_form_differential.rs`

**Interfaces:**
- Consumes: `tests/common/shell_run.rs` (`shells`, `run_line`, `run_path`, `find_on_path`), and the public `command_names`.

- [ ] **Step 1: Write the test** `a_program_that_a_shell_runs_is_a_name`, with `#![cfg(unix)]` and the module header style of `shell_option_differential.rs`. The program is `touch c`.

`FORMS: &[(&str, Needs)]` has each form of `HIDING` in `permission.rs`. The needs come from the last column of the first spec table:

  - `Any`: the forms with "all";
  - `Shell("bash")`: the joined `-` forms, `<${x:-f } ` and `a[1 + 1]=x `;
  - `BashOrZsh`: the forms with "bash, zsh";
  - `Bash(5, 3)`: the `{fd}` forms and `{a[0]}<f `. The spec measured only bash 3.2 and 5.3;
  - `Shell("zsh")`: the zsh forms.

Write each line as `: > f; ` + form + `touch c`, so that the file `f` exists. For `<<- E ` use the form and then `touch c\nE`. For `<&$fd ` put `fd=0; ` first. Run each line in each shell of `shells(&["bash", "dash", "zsh"])`, on up to 8 threads as `run_jobs` in `allow_scan_differential.rs` does. Then assert:

  - when a run made `c`, `command_names(line)` has `touch`;
  - each form made `c` in one shell at least, when its need is met on the host. Report all the silent forms in one message;
  - no run hit the time limit.

- [ ] **Step 2: Prove that it tests the change.** Print the number of runs and of made files, as the other differential tests do. Then make `readings` skip the rewritten texts for a short time, run the test, see it FAIL with the forms of the spec, and restore the code. Write the result in the report.

- [ ] **Step 3: Run** `cargo test -p paigasus-helikon-core --all-features --test redirect_form_differential -- --nocapture`. Expected: PASS on this host, with bash 5.3, dash and zsh.

- [ ] **Step 4: Commit:** `test(core): SMA-1022 run each redirect form in the real shells`

---

### Task 6: Documents and the full gates

**Files:**
- Modify: rustdoc in `CORE/src/permission.rs`, `CORE/src/command_match.rs`, `CM/privilege.rs`, `CM/wrapper_walk.rs`; `docs/book/src/concepts/permissions-guardrails-hooks.md`; `CORE/CHANGELOG.md`; `TOOLS/CHANGELOG.md`

- [ ] **Step 1: Change the rustdoc and the book** as the section "Documentation" of the spec says, item by item. Find each closed limit with `grep -n '<&\|>!\|>&|\|>>&\|bash\.exe\|System32' <file>`. Add the limits of "Non-goals" that a document does not have. Name `>!/etc/passwd` in bash and `env $(which docker) rm x` as matches without need. Correct the rustdoc of `looks_like_markup`: the form `A=${x%</x>;*}` is now matched through the rewritten text.

- [ ] **Step 2: Add the changelog entries.** Core, Fixed: one entry each for the redirect forms, the assignment and substitution forms, the zsh forms, the allow gaps (`git status; >&-bash<f`, `>&-reboot`, `>! ls bash x`) and the Windows names. Core, Upgrade notes: `resolve_all` gives more entries for such lines; `<&0 ls` needs `0` and `ls`; an allow rule for `0` or `f` no longer matches `<&0 ls` or `>! f ls`; a rule for `ls` now matches `>&-ls`. Tools, Fixed and Upgrade notes: the same for a `BashTool` allow list, and the deny list. Remove an older entry in `[Unreleased]` only when it is now false.

- [ ] **Step 3: Check that no document names a closed limit.** Run `grep -rn 'misses .<&1\|can miss a command on a line with a' crates docs/book/src`. Expected: no result.

- [ ] **Step 4: Run the gates.** Expected: each one passes, except `trybuild_ui` as on the base commit.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features --no-fail-fast
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
DOC_COVERAGE_THRESHOLD=80 NIGHTLY_CHANNEL=nightly-2026-05-01 bash scripts/check-doc-coverage.sh
npx markdownlint-cli2
bash scripts/check-book-sync.sh
mdbook build docs/book
```

If a tool is not installed, report that and do not install it.

- [ ] **Step 5: Commit:** `docs(core): SMA-1022 remove the closed limits and name the open ones`
