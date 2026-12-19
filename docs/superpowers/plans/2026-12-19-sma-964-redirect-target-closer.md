# SMA-964 Redirect Target Closer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The command guard ends a redirect target at the closer of its substitution, and loses no real match of today.

**Architecture:** The word reader in `command_match.rs` also records unquoted `(`, `)` and backtick markers. The redirect reader uses them to report the cut target and, when text is joined to the closer, the full word. Rules in `permission.rs` do not change.

**Tech Stack:** Rust, std only.

**Spec:** `docs/superpowers/specs/2026-12-19-sma-964-redirect-target-closer-design.md`

## Global Constraints

- No change to program names, arguments or the parse position.
- No new public field, type or function. `Redirect` and `ResolvedCommand` keep their fields.
- `FdDup` and `<` redirects do not change.
- No version bump and no CHANGELOG edit. release-plz does both.
- Commit type `fix(core)`, message starts `SMA-964`. Run `cargo fmt --all` before the commit.

## Review Focus

- A quoted part before the closer (`"/etc"/passwd)`): no panic, target `/etc/passwd`.
- A non-ASCII target before a closer (`/etc/ü)`): no panic, the guard matches.
- Only closers after `>` (`(echo x >)`): no redirect, no panic.
- Mixed closers at the end (`` /dev/null)` ``): the target is `/dev/null`.
- Closer directly before an operator (`$(ls 2>/dev/null);rm x`): program `rm` is still found.

Each line has a test in Task 1.

---

### Task 1: Cut the redirect target and document the limit

**Files:**

- Modify: `crates/paigasus-helikon-core/src/command_match.rs`
- Modify: `crates/paigasus-helikon-core/src/permission.rs` (only `guard_tests`)
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md:329`

**Interfaces:**

- Produces (private): `read_word_marked(s: &str, start: usize) -> (String, usize, Vec<usize>)`,
  `unpaired_closers(word: &str, marks: &[usize]) -> Vec<usize>`,
  `redirect_targets(word: &str, marks: &[usize]) -> Vec<String>`.
- Changes (private): `read_redirect_target` returns `(Vec<String>, usize)`.
  `parse_redirect` returns `(Vec<Redirect>, usize)`.

- [ ] **Step 1: Write the guard tests in `guard_tests`**

Use the existing helper `matched`.

```rust
/// Real writes that the guard matched before SMA-964. They must stay matched.
#[test]
fn redirect_closer_keeps_existing_matches() {
    for cmd in [
        "$(echo x > /etc/passwd)",
        "echo x | tee $(git rev-parse --show-toplevel 2>/dev/null)/.git/config",
        "echo x > $(git rev-parse --show-cdup 2>/dev/null).git/hooks/pre-commit",
        "echo x > $(true 2>/dev/null)/etc/passwd",
        "(echo x > $(git rev-parse --show-toplevel 2>/dev/null)/.env)",
        "echo x > $(echo /etc 2>/dev/null)/passwd",
        "echo x > /dev/tty`printf S0`",
        "echo x > `pwd`/.git/`date +%s`",
        r"echo x > /dev/null\)",
        "(echo x > /etc/ü)",
    ] {
        assert!(matched(cmd), "must match: {cmd}");
    }
}

#[test]
fn redirect_closer_finds_hidden_protected_target() {
    for cmd in ["echo $(cat x > /etc)", "(echo x > .env)"] {
        assert!(matched(cmd), "must match: {cmd}");
    }
}

#[test]
fn redirect_to_dev_null_in_substitution_is_not_a_protected_write() {
    for cmd in [
        "ls $(find . 2>/dev/null)",
        "(find . 2>/dev/null)",
        "ls `find . 2>/dev/null`",
        "ls $(find . 2>/dev/null )",
        "find . 2>/dev/null",
        "diff <(sort a 2>/dev/null) <(sort b 2>/dev/null)",
        "bash -c 'ls $(find . 2>/dev/null)'",
        "echo x > \"/etc)\"",
    ] {
        assert!(!matched(cmd), "must not match: {cmd}");
    }
}
```

- [ ] **Step 2: Run the guard tests on the old parser**

Run: `cargo test -p paigasus-helikon-core --lib guard_tests::redirect`
Expected: `redirect_closer_keeps_existing_matches` PASSES (this proves the
baseline). The other two FAIL. If the first one fails, stop and report.

- [ ] **Step 3: Write the parser tests in `resolve_tests`**

```rust
/// All targets of one segment, in order.
fn targets(seg: &str) -> Vec<String> {
    resolve_command(seg)
        .unwrap()
        .redirects
        .into_iter()
        .map(|r| r.target)
        .collect()
}

#[test]
fn redirect_target_ends_at_an_unpaired_closer() {
    let cases: &[(&str, &[&str])] = &[
        ("ls $(find . 2>/dev/null)", &["/dev/null"]),
        ("(find . 2>/dev/null)", &["/dev/null"]),
        ("ls `find . 2>/dev/null`", &["/dev/null"]),
        ("echo $(cat x > /etc)", &["/etc"]),
        ("ls $(find . 2>/dev/null )", &["/dev/null"]),
        ("find . 2>/dev/null", &["/dev/null"]),
        ("$(a $(b 2>/dev/null))", &["/dev/null"]),
        ("$(a `b 2>/dev/null`)", &["/dev/null"]),
        ("(a 2>>/dev/null)", &["/dev/null"]),
        ("(a &>/dev/null)", &["/dev/null"]),
        ("$(echo x > \"/etc\"/passwd)", &["/etc/passwd"]),
        ("(echo x >)", &[]),
    ];
    for (seg, want) in cases {
        assert_eq!(&targets(seg), want, "{seg}");
    }
}

#[test]
fn redirect_target_keeps_paired_quoted_and_escaped_closers() {
    let cases: &[(&str, &[&str])] = &[
        ("x > $(mktemp)", &["$(mktemp)"]),
        ("x > $(pwd)/.git/config", &["$(pwd)/.git/config"]),
        ("x > `pwd`/.git/config", &["`pwd`/.git/config"]),
        ("(x > $(mktemp))", &["$(mktemp)"]),
        ("x > '/etc)'", &["/etc)"]),
        ("x > \"/etc)\"", &["/etc)"]),
        (r"x > /etc\)", &["/etc)"]),
        ("x > '/etc`'", &["/etc`"]),
        (r"x > /etc\`", &["/etc`"]),
        (r"(x > /etc\))", &["/etc)"]),
    ];
    for (seg, want) in cases {
        assert_eq!(&targets(seg), want, "{seg}");
    }
}

#[test]
fn text_joined_to_a_closer_also_reports_the_full_word() {
    let cases: &[(&str, &[&str])] = &[
        (
            "tee $(a 2>/dev/null)/.git/config",
            &["/dev/null", "/dev/null)/.git/config"],
        ),
        (
            "(x > $(a 2>/dev/null)/.env)",
            &["$(a", "/dev/null", "/dev/null)/.env"],
        ),
        ("x > /dev/tty`printf S0`", &["/dev/tty", "/dev/tty`printf"]),
        ("x > `pwd`/.git/`date +%s`", &["`pwd`/.git/`date"]),
    ];
    for (seg, want) in cases {
        assert_eq!(&targets(seg), want, "{seg}");
    }
}

#[test]
fn redirect_closer_does_not_change_words_or_fd_dup() {
    let r = resolve_command("tee $(a 2>/dev/null)/b c").unwrap();
    assert_eq!(r.program, "tee");
    assert_eq!(r.args, vec!["$(a", "c"]);

    let r = resolve_command("ls $(a 2>&1)").unwrap();
    assert_eq!(
        r.redirects,
        vec![Redirect {
            op: RedirectOp::FdDup,
            target: String::new()
        }]
    );

    let programs: Vec<String> = resolve_all("$(ls 2>/dev/null);rm x")
        .into_iter()
        .map(|c| c.program)
        .collect();
    assert_eq!(programs, vec!["$(ls", "rm"]);
}
```

- [ ] **Step 4: Run the parser tests**

Run: `cargo test -p paigasus-helikon-core --lib resolve_tests`
Expected: the first and third new tests FAIL. The second fails only on
`(x > $(mktemp))` and `(x > /etc\))`. The fourth PASSES.

- [ ] **Step 5: Implement the parser change**

`read_word_marked` is the body of today's `read_word`. Only its unquoted default
arm changes: for `(`, `)` and backtick, push `out.len()` to the marks before the
character goes in. `read_word` calls it and drops the marks.

```rust
/// Offsets in `word` of the closers that have no opener in the same word.
fn unpaired_closers(word: &str, marks: &[usize]) -> Vec<usize> {
    let bytes = word.as_bytes();
    let mut depth = 0usize;
    let mut closers = Vec::new();
    let mut ticks = Vec::new();
    for &m in marks {
        match bytes[m] {
            b'(' => depth += 1,
            b')' if depth == 0 => closers.push(m),
            b')' => depth -= 1,
            _ => ticks.push(m),
        }
    }
    // Backticks do not nest without an escape, so an odd number has one
    // unpaired backtick: the last one if it ends the word, else the first one.
    if ticks.len() % 2 == 1 {
        let last = ticks[ticks.len() - 1];
        closers.push(if last + 1 == word.len() { last } else { ticks[0] });
        closers.sort_unstable();
    }
    closers
}
```

`redirect_targets`: while the last entry of `unpaired_closers` is the last byte of
the word, remove that byte and its mark. Then give the text before the first
remaining closer (if there is one) and the trimmed word. Leave out empty texts.

`parse_redirect` makes one `Redirect` with the same `op` for each target.
`tokenize` extends `redirects` with them.

Doc comments: `Redirect::target` says where the target ends.
`ResolvedCommand::redirects` says that one redirection can give two entries, and
that the second one is a conservative candidate for the guard, not a parsed target.

- [ ] **Step 6: Run all tests of the crate and of the other caller**

Run: `cargo test -p paigasus-helikon-core --all-features && cargo test -p paigasus-helikon-tools`
Expected: PASS.

- [ ] **Step 7: Update the book limit**

Replace the "Command substitution is not parsed" item with this text:

```markdown
- **Command substitution is not parsed.** Program names and arguments inside `$(…)`, backticks or a subshell are not resolved, so `$(rm -rf /)` is not matched. The guard checks redirect targets there only when the substitution is not in double quotes: `$(echo x > /etc/passwd)` is matched, `"$(echo x > /etc/passwd)"` is not. Text joined to a substitution that has a redirect can ask for approval without need, for example `cd $(git rev-parse --show-toplevel 2>/dev/null)/src`.
```

Run: `bash scripts/check-book-sync.sh && npx markdownlint-cli2 docs/book/src/concepts/permissions-guardrails-hooks.md`
Expected: both pass. Run `npm ci` first if `node_modules` is missing. In a
worktree under `.claude/`, check that the linter reports more than 0 files.

- [ ] **Step 8: Run the gates and commit**

Run: `cargo fmt --all && cargo clippy --workspace --all-features --all-targets -- -D warnings && RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps`
Expected: no warning.

```bash
git add crates/paigasus-helikon-core/src/command_match.rs \
  crates/paigasus-helikon-core/src/permission.rs \
  docs/book/src/concepts/permissions-guardrails-hooks.md
git commit -m "fix(core): SMA-964 end a redirect target at the closer of its substitution"
```
