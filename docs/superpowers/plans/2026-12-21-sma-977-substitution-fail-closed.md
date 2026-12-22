# SMA-977 Fail-Closed Allow Check Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An allow rule or a `BashTool` allow list does not match a Bash line in which the shell can run a command that the parser did not read.

**Architecture:** A crate-private, linear, four-state scan in a new file `command_match/unread_scan.rs` reports "sinks" (substitutions, arithmetic places, heredocs and similar). A new public `command_match::resolve_for_allow` combines the scan, a program check for builtins that read a name, and the scan of each `bash -c` payload. `AllowRule::matches` and `BashTool::check_command_allowed` use it. Deny rules and guards do not change.

**Tech Stack:** Rust (edition and MSRV 1.94 from the workspace), `tracing`, `tokio` tests, `tempfile`.

**Spec:** `docs/superpowers/specs/2026-12-21-sma-977-substitution-fail-closed-design.md`. Read it first. The state table and rules 1 to 8 there are normative.

## Global Constraints

- A missed hit is a security bug. A false hit only makes a line ask. When unsure, report a hit.
- The scan is linear in the length of the input. No recursion on the text, no backtracking.
- No change to `resolve_all`, `command_names`, `split_operators`, `DenyRule`, the guards or the `BashTool` deny list.
- No version bump in any `Cargo.toml`. Add CHANGELOG entries under `## [Unreleased]` only.
- Every `tracing` macro has a `target:`. Use `"paigasus::core::permissions"` in core and `"paigasus::tools::exec"` in tools.
- Public docs (rustdoc of `pub` items) must not intra-doc-link to a private item (the `-D warnings` docs gate fails). Use prose.
- All user-facing text (rustdoc, mdBook, README, CHANGELOG) is in ASD-STE100 Simplified Technical English.
- Commit messages: `<type>(<scope>): SMA-977 <lowercase subject>`, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Use `git add <explicit paths>`, never `git add -A`.
- Work in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-977`. Do not run `git checkout`, `git switch`, `git reset`, `git rebase` or `git stash`. Run every command in the foreground and wait for it to end.

## Review Focus

1. **A multi-byte UTF-8 character next to a hit** (`echo é$(env)`, `echo "€${x:x}"`). The scan works on bytes; it must not panic on a char boundary and must still report the hit. Test in Task 1.
2. **A line that ends inside a construct** (`echo $`, `echo "abc`, `echo \`, `echo $'`). There must be no panic, and an unclosed form must be a hit. Test in Task 1.
3. **CRLF line ends** (`echo x \`+`\r\n`+`$(env)`). bash reads `\r` as an ordinary character, so `\`+`\r` is not a continuation; the scan must still find `$(env)`. Test in Task 1.
4. **A long and hostile input** (100 000 times `$'`, `\`+newline, `${`, `#'`). The scan must finish in linear time. Test in Task 1.
5. **A payload in a nested shell** (`sh -c "bash -c 'echo \$(env)'"`). Each followed payload is scanned. Test in Task 2.

---

### Task 1: The scan

**Files:**
- Create: `crates/paigasus-helikon-core/src/command_match/unread_scan.rs`
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (add `mod unread_scan;` next to `mod wrapper_options;`)

**Interfaces:**
- Produces: `pub(crate) fn has_unread_form(text: &str) -> bool` in `command_match::unread_scan`. `true` when the text has a hit by the spec's state table and rules 1 to 8.

- [ ] **Step 1: Write the failing unit tests** in a `#[cfg(test)] mod tests` at the end of `unread_scan.rs`. Use two table tests:

```rust
#[test]
fn hits() {
    for line in [
        // issue table
        "echo $(env)", "echo `env`", "echo \"$(env)\"", "echo a; A=$(env)", "echo a; A=`env`",
        // rule 2: unquoted (
        "cat <(env)", "echo >(env)", "echo $((1+2))", "(env)", "echo () ( env ); echo x", "a=(1 2)",
        // rule 3
        "echo $'\\' $(env) '\\'", "echo $'x'", "echo $\"x\"", "echo $$'\\' $(env) '\\'",
        // rule 1: non-bare ${
        "echo \"${x#'\"'}\" $(env) \\'", "echo ${x:x}", "echo ${!x}", "echo ${x@P}", "echo ${a[x]}",
        "echo ${x:-y}", "echo ${ env; }", "echo ${|env;}", "echo \"${x:x}\"",
        // $[ and } before a redirect
        "echo $[x]", "echo \"$[x]\"", "echo {a[x]}>/dev/null", "echo {fd}<f",
        // rule 4: continuation
        "echo $\\\n(env)", "echo x \\\\\n$(env)", "echo $'\\'' $\\\n(env) \\'",
        // rule 5: comments, both readings
        "echo x # it's\necho $(env)", "echo x #$(env)", "echo x # $(env)",
        // rule 6: heredoc
        "cat <<EOF\nit's $(env)\nEOF", "cat <<'EOF'\nx\nEOF", "cat <<-EOF\nx\nEOF",
        // rule 7: assignments
        "a[x]=1", "y[x]+=1", "RANDOM=x", "SRANDOM=x", "OPTIND=x", "HISTCMD=x", "x=1 RANDOM=2 echo",
        // rule 8 and Review Focus
        "echo é$(env)", "echo \"€${x:x}\"", "echo $", "echo \"abc", "echo \\", "echo $'",
        "echo x \\\r\n$(env)", "echo \\$(env)",
        "PS4=x", "PS0=x", "PS1=x", "PS2=x", "PROMPT_COMMAND=x", "BASH_ENV=x bash -c :", "ENV=x sh -i -c :",
        "SHELLOPTS=xtrace", "BASHOPTS=x",
    ] {
        assert!(has_unread_form(line), "must be a hit: {line:?}");
    }
}

#[test]
fn not_hits() {
    for line in [
        "echo x", "echo '$(env)'", "echo ${HOME}", "echo \"${HOME}\"", "echo $HOME",
        "echo ${1} ${@} ${*} ${#} ${?} ${$} ${!} ${-}", "echo \"$'\"", "echo \"<(x)\"",
        "echo \"a<<b\"", "cat <<<word", "echo '<<EOF'", "ls -la | grep x && echo ok; echo done",
        "git log --format='%h (%s)'", "FOO=1 make", "echo a=b[1]",
        "echo x > f 2>&1", "echo a}b",
    ] {
        assert!(!has_unread_form(line), "must not be a hit: {line:?}");
    }
}
```

The comment cases are hits because rule 5 reports a hit when either reading has one: the reading that ignores comments sees `$(env)`.

- [ ] **Step 2: Add the linear-time test**

```rust
#[test]
fn hostile_input_is_linear() {
    for unit in ["$'", "\\\n", "${", "#'", "\"'", "\\\\\n"] {
        let line = unit.repeat(100_000);
        let start = std::time::Instant::now();
        let _ = has_unread_form(&line);
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "slow on {unit:?}");
    }
}
```

- [ ] **Step 3: Run the tests to make sure that they fail**

Run: `cargo test -p paigasus-helikon-core --lib unread_scan`
Expected: a compile error, because `has_unread_form` does not exist.

- [ ] **Step 4: Implement `has_unread_form`**

A single pass over `text.as_bytes()` for each of the two comment readings (`fn scan(bytes: &[u8], comments: bool) -> bool`), with a state enum `Unquoted | Single | Double | Comment`. Return `true` at the first hit. Hits, escapes and definitions are exactly as in the spec's state table and rules 1 to 8. Notes for the cases the table leaves to you:
- "Word start" for `#` and for an assignment word: the start of the text, or after a space, a tab, a newline, `;`, `&`, `|`, `(`, `)`, `<` or `>`.
- Assignment word: at a word start, a name (`[A-Za-z_][A-Za-z0-9_]*`), then `[` (a hit at once), or `=` / `+=` (a hit when the name is `RANDOM`, `SRANDOM`, `OPTIND` or `HISTCMD`).
- Bare `${`: after `${`, read a name, or digits, or one byte of `@*#?$!-`, and then require `}`. Anything else is a hit, including the end of the text.
- A continuation (`\` then `\n`) is skipped in the unquoted and double states. A pending `$`, `<`, `>` or `}` stays pending over the skip. `\r` is not part of a continuation.
- At the end of the text, a pending `$` alone (`echo $`) is a hit (spec rule 8), and so is an unclosed `$'`.

- [ ] **Step 5: Run the tests to make sure that they pass**

Run: `cargo test -p paigasus-helikon-core --lib unread_scan`
Expected: PASS, 3 tests.

- [ ] **Step 6: Commit**

```bash
cargo fmt --all
git add crates/paigasus-helikon-core/src/command_match/unread_scan.rs crates/paigasus-helikon-core/src/command_match.rs
git commit -m "fix(core): SMA-977 add a scan for forms that the allow check cannot read"
```

---

### Task 2: `resolve_for_allow`

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (new function after `resolve_all`; new tests in `mod resolve_tests`)

**Interfaces:**
- Consumes: `unread_scan::has_unread_form(&str) -> bool` (Task 1); the existing `resolve_all`, `shell_c_payload`.
- Produces: `pub fn resolve_for_allow(command: &str) -> Option<Vec<ResolvedCommand>>`.

- [ ] **Step 1: Write the failing tests** in `mod resolve_tests`:

```rust
#[test]
fn resolve_for_allow_refuses_unread_forms() {
    for line in [
        "echo $(env)", "echo a; A=`env`", "bash -c 'echo $(env)'", "sh -c \"bash -c 'echo \\$(env)'\"",
        "let x", "[[ x -eq 0 ]]", "declare -i y=x", "typeset -i y=x", "local y",
        "printf -v 'a[$(env)]' x", "test -v 'a[$(env)]'", "[ -v 'a[$(env)]' ]", "read 'a[$(env)]'",
        "printf '[%s]' x", "unset 'a[1]'", "export x", "readonly x",
        "mapfile x", "readarray x", "getopts a x", "wait -p x", "read x", "printf -v x %s y",
        "for RANDOM in 1; do :; done", "select x in a; do :; done", "n=OPT; read \"${n}IND\"",
        "env 'BASH_FUNC_echo%%=() { env; }' bash -c echo", "env FOO=1 echo x",
    ] {
        assert!(resolve_for_allow(line).is_none(), "must be None: {line:?}");
    }
}

#[test]
fn resolve_for_allow_keeps_plain_lines() {
    for line in ["echo x", "echo '$(env)'", "[ -f x ]", "test -f x", "printf '%s\\n' x", "bash -c 'echo x'"] {
        let got = resolve_for_allow(line).unwrap_or_else(|| panic!("must be Some: {line:?}"));
        assert_eq!(got, resolve_all(line), "{line:?}");
    }
}
```

`ResolvedCommand` must implement `PartialEq` for the second test; it already does if `#[derive(PartialEq)]` is present. If not, compare the `program` lists.

- [ ] **Step 2: Run the tests to make sure that they fail**

Run: `cargo test -p paigasus-helikon-core --lib resolve_for_allow`
Expected: compile error, `resolve_for_allow` not found.

- [ ] **Step 3: Implement `resolve_for_allow`**

Order:
1. `has_unread_form(command)` → `None`.
2. `let cmds = resolve_all(command)`.
3. For each entry: if `program` is one of `let`, `[[`, `declare`, `typeset`, `local`, `read`, `for`, `select`, `mapfile`, `readarray`, `getopts`, `wait`, `export`, `readonly` → `None`. If `program` is one of `printf`, `test`, `[`, `unset`, and `command` has a `[` byte that is not a whole word `[` (a word is bounded by whitespace or the ends of the text) → `None`. If `program` is `printf` and `command` has a whole word `-v` → `None`. If `command_names(command)` contains `env` (a removed wrapper) → `None`. (Widened after the Task 1 review; see the spec section "Programs that read a name".)
4. For each entry with `shell_c_payload(&cmd) == Some(p)` → if `has_unread_form(p)` → `None`. Nested payloads are already entries of `resolve_all`, so one loop covers them.
5. Else `Some(cmds)`.

Rustdoc (STE, no intra-doc link to a private item): it says that the function gives `None` when the line can run a command that the parser did not read, that it over-reports by design, that a later version can report more forms, and that it is for allow checks. Deny checks use `command_names`.

- [ ] **Step 4: Run the tests to make sure that they pass**

Run: `cargo test -p paigasus-helikon-core --lib resolve_tests`
Expected: PASS, with the existing `resolve_tests` unchanged.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add crates/paigasus-helikon-core/src/command_match.rs
git commit -m "fix(core): SMA-977 add resolve_for_allow for the bash allow checks"
```

---

### Task 3: Differential test against real shells

**Files:**
- Create: `crates/paigasus-helikon-core/tests/allow_scan_differential.rs`

**Interfaces:**
- Consumes: `paigasus_helikon_core::command_match::resolve_for_allow` (Task 2).

- [ ] **Step 1: Write the test**

`#![cfg(unix)]`. Shells: each of `["bash", "-c"]`, `["bash", "--posix", "-c"]`, `["dash", "-c"]`, `["busybox", "sh", "-c"]` whose program is on `PATH`. When none is found, print `"no shell found; skipped"` and return.

`fn runs_canary(shell: &[&str], line: &str) -> bool`: a fresh `tempfile::tempdir()`, `std::process::Command` with `current_dir` set to it, stdin null, stdout and stderr null, `env_clear()` and `PATH=/usr/bin:/bin`; kill after 5 s; return whether the file `c` exists afterwards.

Corpus (a `const SEEDED: &[&str]`): each line from the spec probe and the spec challenge, with the canary `touch c`, at least:

```text
echo $(touch c)
echo `touch c`
echo "$(touch c)"
echo a; A=$(touch c)
echo a; A=`touch c`
echo $'\' $(touch c) '\'
echo $$'\' $(touch c) '\'
echo "${x#'"'}" $(touch c) \'
x='a[$(touch c)]'; echo ${a[x]}
x='a[$(touch c)]'; echo ${x:x}
x='a[$(touch c)]'; echo $[x]
x='a[$(touch c)]'; echo ${!x}
x='$(touch c)'; echo ${x@P}
x='a[$(touch c)]'; a=([x]=1); echo
RANDOM='a[$(touch c)]'; echo
x='a[$(touch c)]'; OPTIND=x; echo
x='a[$(touch c)]'; SRANDOM=x; echo
x='a[$(touch c)]'; HISTCMD=x; echo
x='a[$(touch c)]'; echo {a[x]}>/dev/null
x='a[$(touch c)]'; a[x]=1
x='a[$(touch c)]'; y[x]+=1
x='a[$(touch c)]'; y=x; echo $((y))
printf -v 'a[$(touch c)]' x
test -v 'a[$(touch c)]'
[ -v 'a[$(touch c)]' ]
read 'a[$(touch c)]' </dev/null
x='a[$(touch c)]'; let x
x='a[$(touch c)]'; [[ x -eq 0 ]]
x='a[$(touch c)]'; declare -i y=x
x='a[$(touch c)]'; declare y[x]=1
echo () ( touch c ); echo x
echo "$'" $(touch c) "'"
echo $'\'' $\<NL>(touch c) \'
echo x \\<NL>$(touch c)
echo x # it's<NL>echo $(touch c)
cat <<EOF<NL>it's $(touch c)<NL>EOF
bash -c 'echo $(touch c)'
for RANDOM in 'a[$(touch c)]'; do :; done
n=OPT; read "${n}IND" <<<'a[$(touch c)]'
PS4='$(touch c)'; set -x; :
BASH_ENV='$(touch c)' bash -c :
env 'BASH_FUNC_echo%%=() { touch c; }' bash -c echo
```

(`<NL>` is a real newline in the Rust string.)

Generated corpus: a fixed-seed generator (a small xorshift in the test, no new dependency) makes 3 000 lines of 1 to 12 tokens from `$ ' " \ \n # ( ) { } [ ] < > | ; &`, a backtick, a space, `x`, `a[x]`, `=` and `touch c`. Run the generated corpus only with `bash -c` and `dash -c`, and stop each shell at 5 s.

Assertion for each line and each shell: `if runs_canary(shell, line) { assert!(resolve_for_allow(line).is_none(), "{shell:?} ran the canary but the scan let it pass: {line:?}") }`. Collect all failures and report them together.

- [ ] **Step 2: Run the test**

Run: `cargo test -p paigasus-helikon-core --test allow_scan_differential -- --nocapture`
Expected: PASS. If a line fails, the scan has a missed hit: fix `unread_scan.rs` or `resolve_for_allow`, add the line to the unit tests of Task 1 or Task 2, and run again. Do not remove a failing line from the corpus.

- [ ] **Step 3: Check the time**

The whole test must end in under 60 s on the dev host. If it does not, lower the generated count and say so in the commit message.

- [ ] **Step 4: Commit**

```bash
cargo fmt --all
git add crates/paigasus-helikon-core/tests/allow_scan_differential.rs crates/paigasus-helikon-core/src/command_match/unread_scan.rs crates/paigasus-helikon-core/src/command_match.rs
git commit -m "test(core): SMA-977 check the allow scan against real shells"
```

---

### Task 4: `AllowRule` uses `resolve_for_allow`

**Files:**
- Modify: `crates/paigasus-helikon-core/src/permission.rs` (`AllowRule::matches` near line 259; rustdoc of `AllowRule::bash_command` near line 225 and `DenyRule::bash_command` near line 110; tests near line 1134)

**Interfaces:**
- Consumes: `command_match::resolve_for_allow` (Task 2).

- [ ] **Step 1: Write the failing tests** next to `allow_rule_bash_command_requires_every_subcommand`:

```rust
#[test]
fn allow_rule_does_not_match_an_unread_form() {
    let echo = AllowRule::bash_command("echo");
    for line in ["echo $(env)", "echo `env`", "echo \"$(env)\"", "echo a; A=$(env)", "echo a; A=`env`",
                 "echo ${x:x}", "echo $'x'", "cat <<EOF\nx\nEOF"] {
        assert!(!echo.matches("Bash", &cmd(line)), "{line:?}");
    }
    for line in ["echo x", "echo '$(env)'", "FOO=1 echo x"] {
        assert!(echo.matches("Bash", &cmd(line)), "{line:?}");
    }
    assert!(!AllowRule::bash_command("bash").matches("Bash", &cmd("bash -c 'bash $(env)'")));
}

#[test]
fn deny_rule_still_does_not_read_a_substitution() {
    // A documented limit (SMA-977). Change it only on purpose.
    assert!(!DenyRule::bash_command("env").matches("Bash", &cmd("echo $(env)")));
}
```

(`cmd` is the existing test helper in that module. If its name differs, use the existing one.)

- [ ] **Step 2: Run them to make sure that the first one fails**

Run: `cargo test -p paigasus-helikon-core --lib allow_rule_does_not_match_an_unread_form`
Expected: it FAILS (`echo $(env)` matches).

Run: `cargo test -p paigasus-helikon-core --lib deny_rule_still_does_not_read_a_substitution`
Expected: it PASSES.

- [ ] **Step 3: Implement**

In `AllowMatcher::BashProgram`: keep the wrapper check first. Replace `resolve_all(command)` with `resolve_for_allow(command)`. On `None`, emit `tracing::debug!(target: "paigasus::core::permissions", "bash allow rule skipped: the command has a form that the rule cannot read")` and return `false`. Update the rustdoc of `AllowRule::bash_command` (a line with a substitution, a heredoc, an arithmetic form or a name-reading builtin does not match; it then goes to the mode) and of `DenyRule::bash_command` (a deny rule does not see a program in a substitution).

- [ ] **Step 4: Run the core tests**

Run: `cargo test -p paigasus-helikon-core`
Expected: PASS. All existing deny and guard tests pass without change. If an existing allow test now fails, stop and report it: it is either a correct narrowing (update the test and say why in the commit) or a bug.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add crates/paigasus-helikon-core/src/permission.rs
git commit -m "fix(core): SMA-977 make a bash allow rule refuse a line it cannot read"
```

---

### Task 5: `BashTool` allow list uses `resolve_for_allow`

**Files:**
- Modify: `crates/paigasus-helikon-tools/src/bash.rs` (`check_command_allowed` near line 115; rustdoc of `allow_commands` and `deny_commands`)
- Modify: `crates/paigasus-helikon-tools/tests/exec_backend.rs` (new test using `run_with_lists`)
- Modify: `crates/paigasus-helikon-tools/tests/bash.rs` (one host test)
- Modify: `crates/paigasus-helikon-tools/README.md` ("Safety" section near line 284)

**Interfaces:**
- Consumes: `paigasus_helikon_core::command_match::resolve_for_allow` (Task 2).

- [ ] **Step 1: Write the failing mock-backend test** in `exec_backend.rs`:

```rust
#[tokio::test]
async fn bash_allow_list_refuses_an_unread_form() {
    for line in ["echo $(env)", "echo `env`", "echo \"$(env)\"", "echo a; A=$(env)", "echo a; A=`env`", "X=$(env)"] {
        let (result, seen) = run_with_lists(Some(&["echo"]), &[], line).await;
        assert!(matches!(result, Err(ToolError::Denied { .. })), "{line:?}");
        assert!(seen.is_empty(), "backend ran {line:?}");
    }
    let (result, seen) = run_with_lists(Some(&["bash", "echo"]), &[], "bash -c 'echo $(env)'").await;
    assert!(matches!(result, Err(ToolError::Denied { .. })));
    assert!(seen.is_empty());
    let (result, seen) = run_with_lists(Some(&["echo"]), &[], "echo '$(env)'").await;
    assert!(result.is_ok());
    assert_eq!(seen, vec!["echo '$(env)'".to_string()]);
    // The per-program reason comes first.
    let (result, _) = run_with_lists(Some(&["echo"]), &[], "rm x; echo $(y)").await;
    assert!(matches!(result, Err(ToolError::Denied { reason }) if reason.contains("`rm`")));
}
```

And in `bash.rs` (host, `#[cfg(unix)]`): with `allow_commands(["echo"])`, `echo $(touch c)` is `Denied` and the file `c` does not exist in the sandbox dir.

- [ ] **Step 2: Run them to make sure that they fail**

Run: `cargo test -p paigasus-helikon-tools --test exec_backend bash_allow_list_refuses_an_unread_form`
Expected: FAIL (`echo $(env)` is permitted).

- [ ] **Step 3: Implement**

In `check_command_allowed`, keep the deny list first and the per-program allow check next. Then, with an allow list, if `resolve_for_allow(command).is_none()`, emit `tracing::debug!(target: "paigasus::tools::exec", ...)` and return `ToolError::Denied { reason: "the command has a substitution, a here-document or another form that the allow list cannot check".into() }`. Update the rustdoc of `allow_commands` and `deny_commands`, and the README "Safety" section, in STE.

- [ ] **Step 4: Run the tools tests**

Run: `cargo test -p paigasus-helikon-tools`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add crates/paigasus-helikon-tools/src/bash.rs crates/paigasus-helikon-tools/tests/exec_backend.rs crates/paigasus-helikon-tools/tests/bash.rs crates/paigasus-helikon-tools/README.md
git commit -m "fix(tools): SMA-977 make the bash allow list refuse a line it cannot read"
```

---

### Task 6: Docs and CHANGELOGs

**Files:**
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md` (the limits list near line 342 and 360)
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md` and `crates/paigasus-helikon-tools/CHANGELOG.md` (under `## [Unreleased]`)

- [ ] **Step 1: Update the limits page.** Replace the sentence "An allow rule for `echo` also allows `echo $(env)` … See SMA-977." with the new behaviour. Add, as separate list items in the same style:
  - an allow rule and an allow list refuse a line with a substitution, a heredoc, an arithmetic form, a non-bare `${…}`, `$'…'`, `$"…"`, an unquoted `(` or a name-reading builtin; such a line goes to the mode; examples of lines that now ask (`echo ${HOME:-/tmp}`, `echo $'\n'`, `cat <<EOF`, `printf '[%s]' x`) and the plain form that still matches (`echo "$HOME"`);
  - a deny rule does not see a program in a substitution, and why (a full shell parser is necessary, and `eval` gets past any reading); use an allow rule, a guard or a sandbox;
  - the open holes: an environment prefix that names a command (`GIT_SSH_COMMAND=…`), and `cmd.exe` quoting on Windows. Leave the issue numbers as `SMA-XXX`; the controller fills them in after it files the issues.
- [ ] **Step 2: CHANGELOG entries.** Core: a `### Fixed` item for the allow rule, a `### Added` item for `resolve_for_allow`, and an item under `### Upgrade notes`: in `DontAsk` mode a line that an allow rule allowed before can now be denied. Tools: a `### Fixed` item for the allow list and the same upgrade note. Follow the style of the existing `[Unreleased]` entries.
- [ ] **Step 3: Check the docs**

Run: `npx markdownlint-cli2 docs/book/src/concepts/permissions-guardrails-hooks.md crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-tools/CHANGELOG.md crates/paigasus-helikon-tools/README.md docs/superpowers/plans/2026-12-21-sma-977-substitution-fail-closed.md docs/superpowers/specs/2026-12-21-sma-977-substitution-fail-closed-design.md` (expected: "Linting: 6 file(s)" and 0 errors), then `bash scripts/check-book-sync.sh` (expected: exit 0).
- [ ] **Step 4: Commit**

```bash
git add docs/book/src/concepts/permissions-guardrails-hooks.md crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-tools/CHANGELOG.md
git commit -m "docs(core): SMA-977 document the fail-closed bash allow check"
```

---

### Task 7: Follow-up issues and full verification (controller)

- [ ] **Step 1:** File two Linear issues in the `Paigasus Helikon` project, related to SMA-977: the environment-prefix hole and the `cmd.exe` quoting hole. Put their identifiers into the limits page in place of `SMA-XXX` and commit with `docs(core): SMA-977 name the follow-up issues`.
- [ ] **Step 2:** Run every CI gate from CLAUDE.md "Common commands": `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`, the doc-coverage script, `npx markdownlint-cli2`, `mdbook build docs/book`, and the `scripts/check-*.sh` gates. Expected: each one exits 0.
- [ ] **Step 3:** `git diff origin/main --stat` lists only the files of this plan. No `Cargo.toml` version changed.
