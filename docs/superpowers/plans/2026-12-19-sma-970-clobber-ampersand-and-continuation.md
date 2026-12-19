# SMA-970 Redirect Forms and Line Continuations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The command guard, the allow rules and the deny rules read `>|f`, `>&f`, `&>f cmd` and a continued line as the shells do.

**Architecture:** One function joins continued lines before the split. The split and the redirect parser learn the two clobber forms. `resolve_into` then reads each segment that has `&>` a second time, with `&` as an operator, because dash reads it that way.

**Tech Stack:** Rust (MSRV 1.94), no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-19-sma-970-clobber-and-ampersand-redirect-design.md`. Read it first. Its sections "Design" and "Tests" are part of each task.

## Global Constraints

- The public types do not change: `RedirectOp`, `Redirect`, `ResolvedCommand` keep their fields and variants. No new public function.
- `split_operators("cmd &>file")` stays one segment.
- All existing tests pass without a change, with the one exception in the spec: the markup input of `command_names_include_the_removed_wrappers` (Task 2).
- All parser work is linear in the length of the input.
- Use `⏎` only in documents. In Rust strings, a continuation is `"\\\n"`.
- A doc comment of a public item must not link to a private item.
- Comments and documents use short, simple sentences in the active voice.
- Commits: `fix(core): SMA-970 …`, `test(tools): SMA-970 …`, `docs(docs): SMA-970 …`. The last line is `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Stage files by explicit path. No version bump, no CHANGELOG edit.

## Review Focus

1. A usual multi-line command, such as `docker run \⏎  -v a:b \⏎  img`: an allow rule for `docker` matches it (Task 1).
2. A script in a here-document with continued lines, such as `cat <<'EOF' >x.sh⏎cargo build \⏎  --release⏎EOF`: the guard does not ask (Task 1).
3. `make >out.log 2>&1 &` and `echo x >&2 && ls`: the results stay the same (Task 2).
4. A quoted `&>` or `>|`, such as `grep "a&>b" f` and `echo 'a >| b'`: one command, no redirect (Task 2 and Task 3).
5. Multibyte text next to a continuation, such as `echo "ä\⏎ö" \⏎&& ls`: no panic, two commands (Task 1).

---

### Task 1: Join continued lines

**Files:**

- Modify and test: `crates/paigasus-helikon-core/src/command_match.rs`
- Test: `crates/paigasus-helikon-core/src/permission.rs` (`guard_tests`, `tests`)

**Interfaces:**

- Produces, both private: `enum Comments { Read, Ignore }` (derive `Clone, Copy, PartialEq`) and `fn join_continued_lines(command: &str, comments: Comments) -> Cow<'_, str>`. `resolve_into` calls it two times before the split, and it reads the second result only if it differs from the first. `resolve_command` calls it with `Ignore`. `resolve_segment` does not call it.

- [ ] **Step 1: Write the failing join tests** in a new `mod join_tests`:

```rust
#[test]
fn joins_lines_as_the_shells_do() {
    let cases = [
        ("true && \\\necho x", "true && echo x"),
        ("ec\\\nho x", "echo x"),
        ("echo a\\\n#b", "echo a#b"),
        ("echo a\\\n#b\\\nc", "echo a#bc"),
        ("echo \"a\\\nb\"", "echo \"ab\""),
        ("echo 'a\\\nb'", "echo 'a\\\nb'"),
        ("echo a\\\\\necho b", "echo a\\\\\necho b"),
        ("echo a\\\\\\\nb", "echo a\\\\b"),
        ("echo a # c\\\necho b", "echo a # c\necho b"),
        ("echo a \\\n# c\\\necho b", "echo a # c\necho b"),
        ("echo a # c\\\\\necho b", "echo a # c\\\\\necho b"),
        ("# it's \"x\\\necho \\\nb", "# it's \"x\necho b"),
        ("echo \\ #b\\\nc", "echo \\ #bc"),
        ("echo \"#\"\\\nb", "echo \"#\"b"),
        ("echo a \\\r\necho b", "echo a \\\r\necho b"),
        ("echo x >\\\n|f", "echo x >|f"),
        ("echo \"ä\\\nö\" \\\n&& ls", "echo \"äö\" && ls"),
        ("echo a \\", "echo a \\"),
    ];
    for (input, want) in cases {
        assert_eq!(join_continued_lines(input, Comments::Read), want, "input: {input:?}");
    }
}

#[test]
fn ignored_comments_do_not_stop_the_join() {
    for (input, want) in [
        ("v=${l%% #*}; a \\\n b", "v=${l%% #*}; a  b"),
        ("echo a # c\\\nb", "echo a # cb"),
        ("echo a # c\\\\\nb", "echo a # c\\\\\nb"),
    ] {
        assert_eq!(join_continued_lines(input, Comments::Ignore), want, "input: {input:?}");
    }
}

#[test]
fn text_without_a_continuation_is_borrowed() {
    for text in ["echo a\necho b", "echo \\a", ""] {
        assert!(matches!(join_continued_lines(text, Comments::Read), Cow::Borrowed(_)));
    }
}

#[test]
fn many_continuations_finish_in_linear_time() {
    let text = format!("echo {}x", "\\\n".repeat(100_000));
    assert_eq!(join_continued_lines(&text, Comments::Read), "echo x");
}
```

- [ ] **Step 2: Write the failing guard and rule tests.** Use `matched` in `guard_tests`, and `cmd` in `tests`.

  - `continued_line_is_read_as_one_line`: each entry of the spec lists "Must match, and is missed today, with a continued line" and "Must match as today, with a continued line" matches. Leave out `"echo x >\\\n|/etc/passwd"`, `"echo x &\\\n>f rm -rf /"`: Task 2 and Task 3 add them.
  - `continued_line_without_a_dangerous_command_does_not_match`: each entry of the spec list "Must not match, with a continued line", and `"cat <<'EOF' >x.sh\ncargo build \\\n  --release\nEOF"`.
  - `program_rules_read_a_continued_line`: `AllowRule` `echo` matches `"echo a && \\\necho b"` and not `"echo a # c\\\nrm x"` or `"echo a # c\\\\\nrm x"`. `AllowRule` `docker` matches `"docker run \\\n  -v a:b \\\n  img"`. `DenyRule` `rm` matches `"cd x && \\\nrm y"` and `"echo a # c\\\nrm y"`.
  - `continued_line_known_limits`: the two known-limit lists with a continued line.
  - In `resolve_tests`: `resolve_command("sudo \\\n  rm x")` gives the program `rm` and the arguments `["x"]`.

- [ ] **Step 3: Run the tests and see them fail.** Run: `cargo test -p paigasus-helikon-core --lib 'command_match' ; cargo test -p paigasus-helikon-core --lib permission`. Expected: the compiler reports that `join_continued_lines` is missing. Add a stub that returns `Cow::Borrowed(command)`, then see the new tests fail, except the "as today" and "borrowed" cases.
- [ ] **Step 4: Implement `join_continued_lines`** by the rules 1 to 4 and 8 of the spec section "Line continuations", and wire it by the rules 5 and 6. Scan bytes and copy slices, so that multibyte text stays valid. The `#` rule needs a flag for "at the start of a word". A removed pair does not change the flag.
- [ ] **Step 5: Update the doc comment** of `split_operators`: it does not join continued lines, because it returns parts of its input. `resolve_command` and `resolve_all` join them.
- [ ] **Step 6: Run the tests of Step 3 again.** Expected: all pass.
- [ ] **Step 7: Commit** `fix(core): SMA-970 join continued lines before the command split`.

### Task 2: Read `>|f` and `>&f` as writes, and end a word at `&>`

**Files:**

- Modify and test: `crates/paigasus-helikon-core/src/command_match.rs`
- Test: `crates/paigasus-helikon-core/src/permission.rs`

**Interfaces:**

- Consumes: the join of Task 1.
- Produces: `parse_redirect` gives `Out` entries for `>&word`. `split_operators` keeps `>|` in its segment.

- [ ] **Step 1: Write the failing split and parser tests.**

  - `split_operators`: the spec list "Split tests", with exact segments. Also `"make >out.log 2>&1 &"` gives `["make >out.log 2>&1"]`, `"echo x >&2 && ls"` gives two, `"echo 'a >| b'"` gives one.
  - `resolve_command`, redirects as `(op, target)`:

```rust
let cases: &[(&str, &[(RedirectOp, &str)])] = &[
    ("echo x >|f", &[(RedirectOp::Out, "f")]),
    ("echo x 2>| f", &[(RedirectOp::Out, "f")]),
    ("echo x >>|f", &[(RedirectOp::Append, "f")]),
    ("echo x &>|f", &[(RedirectOp::Out, "f")]),
    ("echo x >&f", &[(RedirectOp::Out, "f")]),
    ("echo x 1>& \"f\"", &[(RedirectOp::Out, "f")]),
    ("echo x >&2x", &[(RedirectOp::Out, "2x")]),
    ("echo x 2>&1", &[(RedirectOp::FdDup, "")]),
    ("echo x >&-", &[(RedirectOp::FdDup, "")]),
    ("echo x 2>&1-", &[(RedirectOp::FdDup, "")]),
    ("echo x >&2)", &[(RedirectOp::FdDup, "")]),
    ("echo x >&", &[(RedirectOp::FdDup, "")]),
    ("cat $(cmd >&2)/.git/config", &[(RedirectOp::FdDup, "")]),
];
```

- `resolve_command("rm -rf /&>/dev/null")` has the arguments `["-rf", "/"]`. `resolve_command("rm&>f x")` has the program `rm`. `resolve_command("echo a\\&>f")` has the argument `a&`.

- [ ] **Step 2: Write the failing guard and rule tests.** Put the strings of the spec lists in named tests:

  - `clobber_and_ampersand_redirects_are_writes`: all "Must match, and is missed today" entries that have no command after `&>f`. The entries with a command after `&>f`, `&>>f` or `&>|f` belong to Task 3. Add `"echo x >\\\n|/etc/passwd"`.
  - `clobber_split_keeps_existing_matches`: "Must match as today".
  - `descriptor_copies_and_safe_targets_do_not_match`: "Must not match".
  - `clobber_known_unneeded_matches` and `clobber_known_missed`: the two known-limit lists.
  - Rules: `AllowRule` `echo` matches `echo x >|out.txt` and not `echo \>& cat`. `DenyRule` `rm` does not match `echo x >|rm`. It matches `>|log rm x` and `rm&>f x`.

- [ ] **Step 3: Run** `cargo test -p paigasus-helikon-core --lib`. Expected: the new tests fail, except "as today", "must not match" and the quoted cases.
- [ ] **Step 4: Implement** the spec sections "`split_operators`", "`read_word_marked`" and "`parse_redirect`". Add `fn is_descriptor(word: &str) -> bool` (private): `-`, or one or more ASCII digits with an optional `-` after them.
- [ ] **Step 5: Update the doc comments** by the spec sections "The markup rule of SMA-966" and "Doc comments" (not the rule sentences; Task 3 does them).
- [ ] **Step 6: Run** `cargo test -p paigasus-helikon-core`. Expected: all pass. Change only the markup input of `command_names_include_the_removed_wrappers`, as the spec says.
- [ ] **Step 7: Commit** `fix(core): SMA-970 match the clobber and ampersand redirects as writes`.

### Task 3: Read `&>` as two commands also

**Files:**

- Modify and test: `crates/paigasus-helikon-core/src/command_match.rs`
- Test: `crates/paigasus-helikon-core/src/permission.rs`
- Test: `crates/paigasus-helikon-tools/tests/bash.rs`

**Interfaces:**

- Consumes: `join_continued_lines` (Task 1), the split index and the word end at `&>` (Task 2).
- Produces, all private:
  - `enum AmpRedirect { Redirect, Operator }` and `fn split_on(command: &str, amp: AmpRedirect) -> Vec<&str>`. `split_operators(c)` is `split_on(c, AmpRedirect::Redirect)`.
  - `Word` gets `start: usize`, `end: usize` and `mark_offsets: Vec<usize>`: byte offsets in the segment. `mark_offsets[k]` is the place of `marks[k]`.
  - `fn dash_command<'a>(part: &'a str, words: &[Word], in_backticks: bool) -> Option<&'a str>`: the text of `part` that dash runs as a command.
  - `fn push_command(cmd: GuardCommand, depth: usize, out: &mut Vec<GuardCommand>)`: the push with the `bash -c` re-entry.

- [ ] **Step 1: Write the failing parser tests** in `resolve_all_tests`, with its `programs` helper:

```rust
let cases: &[(&str, &[&str])] = &[
    ("echo x &>f rm y", &["echo", "rm"]),
    ("echo x&>f rm y", &["echo", "rm"]),
    ("echo x &>>f rm y", &["echo", "rm"]),
    ("echo x &>|f rm y", &["echo", "rm"]),
    ("echo x &>f sudo -s", &["echo", "sudo"]),
    ("echo a &>f b &>g c", &["echo", "b", "c"]),
    ("echo x &>log_$(date +%s) rm y", &["echo", "rm"]),
    ("echo $(a &>f rm y) z", &["echo", "rm"]),
    ("bash -c 'echo x' &>f rm y", &["bash", "echo", "rm"]),
    ("echo x &>f bash -c 'rm y'", &["echo", "bash", "rm"]),
    ("echo $(a &>/dev/null) x", &["echo"]),
    ("echo `a &>/dev/null` x", &["echo"]),
    ("echo `a &>/dev/null` `b &>/dev/null` x", &["echo"]),
    ("echo x &>f", &["echo"]),
    ("echo x &> b_$(date +%s).log", &["echo"]),
    ("echo x &> b_`date +%s`.log", &["echo"]),
    ("echo x &>f # quiet", &["echo"]),
    ("echo x &>f 2>&1 # quiet", &["echo"]),
    ("grep \"a&>b\" f", &["grep"]),
    ("echo \\&\\>f rm y", &["echo"]),
];
```

  Also: `command_names("echo x &>f sudo rm y")` gives `["echo", "sudo", "rm"]`. `resolve_all(&"a &>f ".repeat(100_000))` and `resolve_all(&format!("echo x {}", "&>f ".repeat(100_000)))` finish. `split_operators("cmd &>file x")` gives one segment.

- [ ] **Step 2: Write the failing guard, rule and tool tests.**

  - Guard: the spec entries with a command after `&>f`, `&>>f` or `&>|f` match, and so does `"echo x &\\\n>f rm -rf /"`. The entries `echo $(a &>/dev/null) rm -rf /`, its form with backticks, `echo "x &>f rm -rf /"` and `echo \&\>f rm -rf /` do not match.
  - Rules: the `&>` items of the spec list "Rule tests". Also `DenyRule` `sudo` matches `echo x &>|f sudo -s`.
  - `bash.rs`: `bash_allow_reads_the_command_after_an_ampersand_redirect`, with `#[cfg(unix)]` and `#[tokio::test]`, in the style of `bash_allow_ignores_a_redirect_without_a_program`. The allow list is `echo`. `echo x >|out.txt` succeeds and writes `out.txt`. `echo x &>f rm y` gives `ToolError::Denied`.

- [ ] **Step 3: Run** `cargo test -p paigasus-helikon-core --lib` and `cargo test -p paigasus-helikon-tools --test bash`. Expected: the new `&>` tests fail.
- [ ] **Step 4: Move the loop of `split_operators`** to `split_on`. With `Operator`, an unquoted `&` directly before `>` ends the segment, and the next segment starts at the `>`. A `&` that belongs to `>&` stays a redirect.
- [ ] **Step 5: Implement `dash_command`.** Walk the marks of `words` in order with `depth = 0` and `tick_open = false`:

  1. `(` adds 1 to `depth`. `)` removes 1. At depth 0, `)` is the closer: the command text ends at its offset.
  2. A backtick: if `in_backticks`, the first one is the closer. Otherwise it changes `tick_open`.
  3. The first word is the redirect target. If `depth > 0` or `tick_open` after it, the command text starts at the `end` of the first later word where both are clear. If no word clears them, return `None`. Otherwise the command text starts at 0.
  4. Return `None` if the closer is before the start. Return `None` if the first word in this range that is not a redirect target starts with `#` in the source.

- [ ] **Step 6: Wire it in `resolve_into`.** For each segment: `push_command` for the bash reading as today. If the segment contains `&>`, call `split_on(seg, Operator)`. Tokenize each part once. Keep a running count of the backtick marks in the parts before. For each part after the first one, call `dash_command`, then `resolve_segment` on its result, and `push_command` if the command has a program. The bash reading must not skip this step with `continue`.
- [ ] **Step 7: Update the doc comments** of `resolve_all`, `AllowRule::bash_command` and `DenyRule::bash_command`: the text after `&>file` is also read as a command, because dash runs it.
- [ ] **Step 8: Run the commands of Step 3.** Expected: all pass.
- [ ] **Step 9: Commit** `fix(core): SMA-970 check the command after an ampersand redirect`.

### Task 4: Book and full check

**Files:**

- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md` ("Scope & limitations")

- [ ] **Step 1: Edit the limits** by the spec section "Documentation".
- [ ] **Step 2: Run the checks.** Expected: each one exits with 0.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
bash scripts/check-book-sync.sh
npx --prefix /Users/smaschek/dev/paigasus/paigasus-helikon markdownlint-cli2 --no-globs docs/book/src/concepts/permissions-guardrails-hooks.md
```

- [ ] **Step 3: Commit** `docs(docs): SMA-970 update the limits of the command guard`.
