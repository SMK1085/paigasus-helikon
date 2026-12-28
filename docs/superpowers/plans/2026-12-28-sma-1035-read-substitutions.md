# Read the commands of a substitution at each position: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deny rules, the destructive guards and the privilege guard find each command of `$(…)`, backticks, `<(…)` and `>(…)`, also in an argument, an assignment, double quotes and a here-document without a quoted delimiter.

**Architecture:** A new private module `substitutions` takes the text of each substitution out of a line, with one scan for each shell family. `resolve_into` and the privilege guard read each such text in addition to the line. The allow check never calls the module.

**Tech Stack:** Rust (MSRV 1.95), no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-28-sma-1035-read-substitutions-design.md`. Read it first. Its two tables (families, levels) and the rules after them are exact. This plan does not repeat them.

## Global Constraints

- No match of today is lost for a deny rule or a guard.
- `resolve_for_allow`, `segment_readings`, `unread_scan.rs`, `redirect_rewrite.rs` and the allow list of `BashTool` give the same result as before.
- The work stays linear in the length of the line, except `log2(n)` more scans for nested backticks.
- No shell-parser dependency (decision of 2026-12-22). No new public API.
- The fixture of `tests/command_match_baseline.rs` must not change. If a row fails, stop and report.
- Do not bump a crate version. release-plz does that.
- Comments, rustdoc, book and changelog use short, simple sentences, as the code around them does. No em dash.
- Commits: `<type>(<scope>): SMA-1035 <lowercase message>`, with the trailer `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Work only in this worktree. Never use a bare `git stash`. Never run `TRYBUILD=overwrite`.
- A pinned test changes only when this plan or the spec names it. If another one fails, stop and report the row.

**Fast test runs.** The full core unit tests take about 7 minutes in one run. Build one time with
`cargo test -p paigasus-helikon-core --all-features --no-run`, and then run the parts at the same time
(`-- command_match::`, `-- permission::`, `-- --skip command_match:: --skip permission::`, and each `--test`).
Run every part before a commit that changes `command_match.rs`, `privilege.rs` or `permission.rs`.

## Review Focus

1. Characters with more than one byte next to an opener or a delimiter (`echo "é$(rm x)ü"`): the scan never cuts a character, and finds `rm`. Task 1.
2. Very deep nesting (100 000 times `$(`): no stack overflow, because the levels are in a `Vec` and not in recursion. Task 1.
3. Empty and odd bodies (`$()`, `` `` ``, `$(<f)`, `$(`, a `\` at the end): no panic and no entry with an empty program. Task 1.
4. Windows line ends in a here-document (`<<'E'\r\n…\r\nE\r\n`): the quoted text stays hidden. Task 2.
5. Usual lines of an agent must not be denied by the default guards. Task 3 has a list.

## File Structure

- Create `crates/paigasus-helikon-core/src/command_match/substitutions.rs`: the scanner, its unit tests, and the test switch.
- Modify `command_match.rs`: `mod`, `resolve_into`, `resolve_joined`, rustdoc.
- Modify `command_match/command_position.rs`: `KEYWORDS` becomes `pub(super)`.
- Modify `command_match/privilege.rs`: `runs_at`.
- Modify `command_match/rewrite_compare.rs`: the new comparison.
- Modify `permission.rs`: tests and rustdoc.
- Create `crates/paigasus-helikon-core/tests/substitution_differential.rs`.
- Modify `crates/paigasus-helikon-tools/tests/bash.rs`, the book page, and the two changelogs.

---

### Task 1: The scanner for one set of rules, without here-documents

**Files:** Create `substitutions.rs` (path above). Modify `command_match.rs` (`mod substitutions;`), `command_position.rs:22`.

**Interfaces:**
- Consumes: `command_position::KEYWORDS: &[&str]`, `linear_time::assert_linear`.
- Produces: `pub(super) fn bodies(command: &str) -> Vec<String>`, the outer body before the ones in it, equal texts once.

Put `#![allow(dead_code)]` at the top of the module. Task 3 removes it.

- [ ] **Step 1: Write the failing tests** in `substitutions.rs`

```rust
#[test]
fn each_substitution_gives_its_text() {
    let cases: &[(&str, &[&str])] = &[
        ("echo $(a b)", &["a b"]),
        ("X=$(a)", &["a"]),
        ("X=`a`", &["a"]),
        ("echo \"$(a)\" \"`b`\"", &["a", "b"]),
        ("echo \"$(a $(b) c)\"", &["a _ c", "b"]),
        ("echo `a \\`b\\` c`", &["a _ c", "b"]),
        ("echo \"`a \\\"$(b)\\\"`\"", &["a \"_\"", "b"]),
        ("cat <(a) >(b)", &["a", "b"]),
        ("echo ${x:-$(a)} \"${x:-$(b)}\" ${x:->(c)}", &["a", "b", "c"]),
        ("echo $((1+$(a))) $[1+$(b)]", &["a", "b"]),
        ("echo $(( '$(a)' ))", &["a"]),
        ("echo \"${x:-'$(a)'}\"", &["a"]),
        ("echo \"${x/a/'$(b)'}\"", &["b"]),
        ("echo a#$(b)", &["b"]),
        ("echo $(a)#$(b)", &["a", "b"]),
        ("echo $'a\\'b' $(c)", &["c"]),
        ("echo \"$'a\\'\" $(b)", &["b"]),
        ("echo $\\\n(a)", &["a"]),
        ("echo `echo \\\\` $(a)", &["echo \\", "a"]),
        ("X=$(echo ${x%)}; a)", &["echo ${x%)}; a"]),
        ("X=$(case a in a) b;; esac; c)", &["case a in a) b;; esac; c"]),
        ("X=$(case a in (a|b) b;; esac; c)", &["case a in (a|b) b;; esac; c"]),
        ("X=$(for f in a; do case $f in a) b;; esac; done)",
            &["for f in a; do case $f in a) b;; esac; done"]),
        ("X=$(echo case in; a) b", &["echo case in; a"]),
        ("X=$(for case in 1; do a; done) b", &["for case in 1; do a; done"]),
        ("X=$(\n# a) b\nc\n)", &["\n\nc\n"]),
        ("echo $(rm ${x", &["rm ${x"]),
        ("echo \"é$(a ü)ö\"", &["a ü"]),
        ("echo $(<f)", &["<f"]),
    ];
    for (line, want) in cases {
        assert_eq!(bodies(line), *want, "line: {line:?}");
    }
}

#[test]
fn text_that_no_shell_runs_gives_nothing() {
    for line in [
        "echo '$(a)' '`a`'", "echo \\$(a)", "echo \"\\$(a)\" \"\\`a\\`\"",
        "echo $((a + b))", "echo a # $(a)", ": a;# `a`", "echo \"<(a)\"",
        "echo ${x:-'$(a)'}", "echo \"${x#'$(a)'}\"", "echo \"${x/'$(a)'/b}\"",
        "(:) #$(a)", "((a<(b)))", "echo $(", "echo $()", "echo ``", "echo \\", "",
    ] {
        assert_eq!(bodies(line), [""; 0], "line: {line:?}");
    }
}

#[test]
fn deep_nesting_does_not_overflow_the_stack() {
    for opener in ["$(", "\"$(", "${x:-", "$((", "(", "\"${x:-", "<("] {
        bodies(&opener.repeat(100_000));
    }
}

#[test]
fn the_work_is_linear() { /* assert_linear(n, lines, bodies) */ }
```

`the_work_is_linear` repeats each of `$(`, `` ` ``, `"$(`, `${x:-`, `$((`, `$(a) `, `` `a` ``, `case x in x) `, `((`,
`$'\'`, `# $(` + newline, and `$(` × n + `)` × n, with `n = 1 << 14`. Task 2 adds rows to it.

- [ ] **Step 2: Run them.** `cargo test -p paigasus-helikon-core --all-features --lib command_match::substitutions`. Expected: a compile error, `bodies` is missing.

- [ ] **Step 3: Implement** the levels of the spec, with bash rules only and no here-documents.

  - The levels are a `Vec<Level>`. No recursion per level. Only the text of a backtick is scanned by a recursive call.
  - Each substitution level reserves its place in the result at its opener, so the outer body comes first. A character goes only into the
    buffer of the innermost substitution. A closed substitution writes `_` into the buffer around it.
  - `$((…))` has its own buffer too, because it can be a body. When it ends in `))`, the buffer is dropped, and `_` goes into
    the buffer around it. The text of `((…))` and `$[…]` goes into the buffer around it.
  - A body that is empty after `trim` is not in the result.
  - Return early when the line has none of `$(`, `` ` ``, `<(`, `>(`. Look also for them with a `\` and a newline between the two
    characters.

- [ ] **Step 4: Run the tests of step 2.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(core): SMA-1035 take the text of each substitution out of a line`. Run clippy and `cargo fmt --all -- --check` for the crate first.

---

### Task 2: Here-documents, shell families and the second scan

**Files:** Modify `substitutions.rs`.

**Interfaces:**
- Consumes: Task 1.
- Produces: the same `bodies`, now complete. Inside the module: `enum Family { Bash, Zsh, Dash }`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn a_here_document_is_read_only_without_a_quoted_delimiter() {
    let cases: &[(&str, &[&str])] = &[
        ("cat <<E\nit's $(a) `b`\nE\nc $(d)", &["a", "b", "d"]),
        ("cat <<E\n${x:-'$(a)'} \\$(b) \\`c\\`\nE", &["a"]),
        ("cat <<'E'\n$(a) it's\nE\nc $(d)", &["d"]),
        ("cat <<'E'\r\n$(a)\r\nE\r\nc $(d)", &["d"]),
        ("cat <<\\E\n$(a)\nE", &[]),
        ("cat <<\"E F\"\n$(a)\nE F", &[]),
        ("cat <<E''\n$(a)\nE", &[]),
        ("cat <<$'E'\n$(a)\nE", &[]),
        ("cat <<-'E'\n\t$(a)\n\tE\nb $(c)", &["c"]),
        ("cat <<'A' <<B\n$(a)\nA\n$(b)\nB", &["b"]),
        ("cat <<'E' $(a)\n$(b)\nE", &["a"]),
        ("cat <<'E' \"x\n$(a)\"\n$(b)\nE", &["a"]),
        ("(cat <<'E')\n$(a)\nE", &[]),
        ("cat <<'E'\n$(a)", &[]),
        ("cat <<'E'\nfoo \\\nE\necho $(a)", &["a"]),
        ("cat <<<'$(a)' <<<$(b)", &["b"]),
        ("echo $((1<<2))\necho '$(a)'", &[]),
        ("for ((i=1;i<9;i=i<<1)); do :; done\necho '$(a)'", &[]),
        ("echo $[1<<2]\necho '$(a)'", &[]),
        ("X=\"$(cat <<'E'\nrm )\nE\n)\"; $(a)", &["cat <<'E'\n", "a"]),
    ];
    for (line, want) in cases {
        assert_eq!(bodies(line), *want, "line: {line:?}");
    }
}

/// The shells read these lines differently. Each body that one of them runs is there.
#[test]
fn each_shell_family_has_its_own_scan() {
    for (line, want) in [
        ("X=\"$(cat <<'EOF'\nfix\nEOF)\"; Y=\"$(a)\"", "a"),       // bash
        ("echo $(cat <<'EOF'\nEOFx) $(a)\nEOF\n)", "a"),           // bash
        ("echo \"${x:-'}\"'$(a)}\"", "a"),                         // bash
        ("echo \"${x:-it's}\" $(a)", "a"),                         // zsh, dash
        ("echo $'a\\' $(a)", "a"),                                 // dash
        ("echo $(cat <<'E')\n$(a)\nE\n", "a"),                     // zsh, dash
    ] {
        assert!(bodies(line).iter().any(|b| b == want), "line: {line:?}");
    }
}

#[test]
fn an_arithmetic_opener_can_be_a_subshell() {
    for (line, want) in [
        ("echo $((a); echo 1)", "(a); echo 1"),
        ("echo $((a) )", "(a) "),
        ("echo $((cat <(a)); echo 1)", "a"),
        ("((cat <(a)); echo 1)", "a"),
        ("echo `echo $((cat <(a)); b)`", "a"),
    ] {
        assert!(bodies(line).iter().any(|b| b == want), "line: {line:?}");
    }
}
```

Add to `the_work_is_linear`: `cat <<E` + newline, `<<E `, `cat <<'E'` newline `E` newline, `$((a) ) `, `((a) ) `,
`$(cat <<'E'` newline `x` newline `E)`, and backticks nested 10 times around a long text.

- [ ] **Step 2: Run** the command of Task 1. Expected: the three new tests FAIL.
- [ ] **Step 3: Implement.** `bodies` runs the scan for `Bash`, `Zsh`, `Dash`, in this order, and keeps the first of equal bodies.

  The second scan needs the openers that did not end in `))`. A backtick text has its own offsets. So keep them as
  `HashMap<String, HashSet<usize>>`: the key is the scanned text, and the value has the offsets of the openers in it. The second scan
  runs one time for the whole line with this map. Do not start a second scan inside a backtick text, because nested backticks would
  then double the scans at each level.

- [ ] **Step 4: Run** the command of Task 1. Expected: PASS.
- [ ] **Step 5: Commit** `feat(core): SMA-1035 read here-documents and each shell family`.

---

### Task 3: The deny rules and the guards read the texts

**Files:** Modify `command_match.rs` (`resolve_into`, `resolve_joined`, rustdoc of `resolve_all` and `command_names`), `privilege.rs` (`runs_at`, module text), `permission.rs` (tests; rustdoc of `DenyRule::bash_command` and `GuardRule::privilege_escalation_defaults`), `substitutions.rs` (the switch).

**Interfaces:**
- Consumes: `substitutions::bodies(&str) -> Vec<String>`, `command_position::only_finds_a_program(&str) -> bool`.
- Produces: `#[cfg(test)] pub(crate) fn without_substitutions<T>(run: impl FnOnce() -> T) -> T`, made like `without_command_position`. In it, `bodies` gives an empty list.

- [ ] **Step 1: Write the failing tests** in `permission.rs`, with its helpers `matched` and `denies_rm`

```rust
#[test]
fn a_command_in_a_substitution_matches_at_each_position() {
    for line in [
        "echo $(rm -rf /)", "echo `rm -rf /`", "X=$(rm -rf /)", "X=`rm -rf /`",
        "echo \"$(rm -rf /)\"", "echo \"`rm -rf /`\"", "\"$(rm -rf /)\"",
        ">f $(rm -rf /)", "nohup $(rm -rf /)", "cat <(rm -rf /)", "tee >(rm -rf /)",
        "echo ${x:-$(rm -rf /)}", "echo $((1+$(rm -rf /)))",
        "echo \"a $(echo \"$(rm -rf /)\")\"", "echo $((rm -rf /); echo 1)",
        "cat <<E\n$(rm -rf /)\nE", "cat <<E\nDo not run `rm -rf /`\nE",
        "X=\"$(case a in a) rm -rf /;; esac)\"", "echo $(rm -rf ${x%)} /)",
        "bash -c 'echo $(rm -rf /)'", "echo \"$(bash -c 'rm -rf /')\"",
        "echo \"$(timeout $(echo 5) rm -rf /)\"", "X=$(true; <&0 rm -rf /)",
        "git commit -m \"$(cat <<'EOF'\nfix\nEOF)\"; X=\"$(rm -rf /)\"",
    ] {
        assert!(denies_rm(line), "command: {line:?}");
        assert!(matched(line), "command: {line:?}");
    }
    for line in ["echo \"$(echo x > /etc/passwd)\"", "echo x >|>( tee /etc/passwd)"] {
        assert!(matched(line), "command: {line:?}");
    }
}

#[test]
fn text_that_no_shell_runs_gives_no_new_match() {
    for line in [
        "echo '$(rm -rf /)'", "echo \\$(rm -rf /)", "echo \"\\$(rm -rf /)\"",
        "echo \"\\`rm -rf /\\`\"", "echo $((rm + 1))", "echo a # $(rm -rf /)",
        "cat <<'E'\nDo not run `rm -rf /`\nE", "X=$(echo rm) ls",
        "git commit -m \"$(cat <<'EOF'\nfix\n\nrm -rf / is not safe; `rm -rf /`\nEOF\n)\"",
        "X=$(\n# a) rm -rf / is not safe\necho b\n)",
        "V=\"$(\n# first; rm -rf /\ncat f)\"",
        "X=$(command -v rm)", "X=\"$(which rm)\"",
    ] {
        assert!(!denies_rm(line), "command: {line:?}");
        assert!(!matched(line), "command: {line:?}");
    }
}

/// Usual lines of an agent. No default guard may stop them.
#[test]
fn usual_substitutions_pass_the_default_guards() {
    for line in [
        "cd \"$(git rev-parse --show-toplevel)\"",
        "DIR=\"$(cd \"$(dirname \"$0\")\" >/dev/null 2>&1 && pwd)\"",
        "echo \"$(date)\" > out.txt", "docker run -v \"$(pwd)\":/app img",
        "V=$(grep -m1 version Cargo.toml | cut -d'\"' -f2)",
        "kill $(cat server.pid)", "diff <(sort a) <(sort b)",
        "if [ -z \"$(command -v sudo)\" ]; then echo no; fi",
        "for f in $(git diff --name-only); do echo \"$f\"; done",
        "x=\"$(curl -s \"$URL\" 2>/dev/null | jq -r '.[] | select(.a > 1)')\"",
    ] {
        assert!(!matched(line), "command: {line:?}");
        /* and the same for GuardRule::privilege_escalation_defaults() */
    }
}

/// Named limits. Change them only on purpose.
#[test]
fn known_missed_commands_in_a_substitution() {
    for line in [
        "echo ${ rm -rf /; }", "cat =(rm -rf /)", "X=\"$(bash <<E\nrm -rf /\nE\n)\"",
        "X=\"$(a[1<<2]=x\nrm -rf /)\"", "echo $((echo 'a))' ); rm -rf /)",
        "X=$(case a in a) echo f;; esac; echo g) rm -rf /",
    ] {
        assert!(!denies_rm(line), "command: {line:?}");
    }
}
```

If a row of the last test already matches on the branch before this task, it is not a limit: take it out, and tell it in the report.
For `docker`, the rows of `a_closer_with_an_opener_before_it_gives_no_new_name` stay as they are, plus `X=$(command -v docker)`.
In `privilege.rs`, add to `the_guard_reads_the_command_after_each_form`: `echo $(sudo id)`, `X=$(sudo id)`, `echo "$(sudo id)"`,
``echo "`sudo id`"``, `cat <(sudo id)`, `bash -c 'echo $(sudo id)'`; and as not matched: `echo '$(sudo id)'`,
`X=$(command -v sudo)`, `X=$(which sudo)`, `echo $((sudo + 1))`.

- [ ] **Step 2: Run** `-- permission::` and `-- command_match::privilege`. Expected: the first new test, the privilege rows and only these FAIL. The two tests of no match PASS now, and must still pass later.
- [ ] **Step 3: Implement.**
  - `resolve_into`: after the loop over `readings(command)`, only for `Texts::Commands`, do the same loop for each text of `bodies(command)`, at the same `depth` and with the same `followed`.
  - `resolve_joined` gets a parameter that says that the text is a body. For a body, a segment for which `only_finds_a_program` is true gives no entry of its own. `cases` and `open` still follow it.
  - `runs_at`: after `text_runs(command, …)`, `text_runs` for each body with the same `followed`. The text of `with_slashes` gives no bodies.
  - Remove `#![allow(dead_code)]`.
- [ ] **Step 4: Change the pinned rows** that the spec lists under "Pinned rows that change on purpose", and no other. In `an_ampersand_redirect_is_read_both_ways`, the new entries come at the end of each row. In `argument_candidates_end_at_an_unpaired_closer`, use the last entry with the program `tee`.
- [ ] **Step 5: Update the rustdoc** named above: what is read, the order of the entries (all readings of a text, then its substitutions), the limits, and that text of a comment or a quoted here-document is not read.
- [ ] **Step 6: Run every core test in parts**, `--test command_match_baseline`, `--test command_position_differential`, clippy, fmt and `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps`. Expected: PASS. Add one row to a linear-time test of `resolve_all`: `echo "$(a)" ` repeated.
- [ ] **Step 7: Commit** `fix(core): SMA-1035 read the commands of a substitution at each position`.

---

### Task 4: Prove "only adds" and compare with real shells

**Files:** Modify `rewrite_compare.rs`. Create `tests/substitution_differential.rs`.

**Interfaces:** Consumes `without_substitutions`, `without_command_position`, `compare`, `Corpus`, and the helpers of `tests/common/shell_run.rs`.

- [ ] **Step 1: Add the test `the_substitutions_only_add`** to `rewrite_compare.rs`, like `the_command_position_only_adds`.
  - Before the comparison, show that the switch works for the names (`echo $(rm x)`) and for the privilege guard (`echo $(sudo id)`).
  - The old state is `without_substitutions(results)`. The fault is a changed `resolve_for_allow_on(line, Platform::Other)`.
  - A new `Corpus` has openers and closers of `$(…)`, backticks, `<(…)`, `"$(…)"`, `X=$(…)`, `$((…))`, a here-document with and without quotes, and a `case` in a substitution.
  - `new_name >= 100` and `changed_guard >= 100`. Keep the run under about 20 seconds.
- [ ] **Step 2: Keep the older comparisons strict.** Their counts must not include the names of SMA-1035. So run each of the three older comparisons fully inside `without_substitutions`, for the old and for the new state. Each thread needs the switch, so set it in `compare_part` through a new `bool` parameter of `compare`, and not around `compare`. `the_substitutions_only_add` runs without it.
- [ ] **Step 3: Check that the test can fail.** Change `resolve_into` for a moment so that a body replaces the readings of the line. Expected: FAIL. Take the change back.
- [ ] **Step 4: Write `substitution_differential.rs`**, with the pattern of `command_position_differential.rs`: `LINES: &[(&str, Needs)]`, `CONTROL_LINES: &[&str]` and `LIMIT_LINES: &[(&str, Needs)]`.
  - `LINES`: each line of the spec's first table that a shell runs. `Needs` follows that table. A line that only dash runs needs a new `Needs::Dash`, and one that only zsh runs `Needs::Zsh`.
  - `CONTROL_LINES`: no shell makes `c`, **and** `command_names` has no `touch`. They have a word before the opener.
  - `LIMIT_LINES`: `echo ${ touch c; }` with `Bash(5, 3)` and `cat =(touch c)` with `Zsh`. A shell makes `c`, and `command_names` has no `touch`.
- [ ] **Step 5: Run** `--lib command_match::rewrite_compare` and `--test substitution_differential -- --nocapture` at the same time. Expected: PASS, and the output names bash, dash and zsh.
- [ ] **Step 6: Commit** `test(core): SMA-1035 compare the substitutions with real shells and the old state`.

---

### Task 5: BashTool tests, book and changelogs

**Files:** Modify `crates/paigasus-helikon-tools/tests/bash.rs`, `docs/book/src/concepts/permissions-guardrails-hooks.md`, `crates/paigasus-helikon-core/CHANGELOG.md`, `crates/paigasus-helikon-tools/CHANGELOG.md`, and the module text of `command_match.rs`.

- [ ] **Step 1: Add tests to `tests/bash.rs`**, next to the ones of SMA-1034: with the deny list `touch`, `echo "$(touch c)"` is denied. With the allow list `echo`, `echo $(touch c)` is refused and its reason names `touch`, and `echo '$(touch c)'` is permitted as before (not on Windows).
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-tools --all-features --test bash`. Expected: PASS.
- [ ] **Step 3: Update the book page.** Change each passage that says that a substitution is not read: the privilege guard limit (about line 156), "Command substitution is not parsed" (384), "A deny rule does not read each program in a substitution" (405), the missed forms (417-433), the matches without need (435-444) and the here-document notes (461-463). Give a small table of forms that match, the lines that do not match, and each limit of the spec. Say that a rule for `git` now matches `X=$(git rev-parse HEAD)`, and that `X=$(which docker)` does not match a rule for `docker`.
- [ ] **Step 4: Update the changelogs** under `[Unreleased]`, like the SMA-1034 entry in `0.9.13`: `### Fixed`, and an upgrade note. The note says that `resolve_all` and `command_names` give more entries, that a deny rule for a usual program now matches it in a substitution, that an agent without an approval handler is then denied, and that the reason of a refused allow-list line can change.
- [ ] **Step 5: Check** at the same time: `mdbook build docs/book`, `npx markdownlint-cli2` with Node 24 (`PATH="$HOME/.nvm/versions/node/v24.20.0/bin:$PATH"`, after `npm ci`), and `bash scripts/check-book-sync.sh`. Expected: no finding.
- [ ] **Step 6: Confirm that no README names these forms:** `grep -rn "substitution" README.md crates/*/README.md`. Update a hit that is now wrong.
- [ ] **Step 7: Commit** `docs(core): SMA-1035 describe the reading of substitutions`.

---

### Final check (no commit)

Run at the same time where cargo permits it: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, the workspace tests in parts, the docs job, and doc coverage. Compare the diff with the spec, and look for debug code.
