# SMA-966 Redirect Without a Command Word: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The destructive-command guard matches a redirect to a protected path when the segment has no command word.

**Architecture:** `resolve_segment` keeps a segment that has redirects but no program, as a crate-private `GuardCommand` with an empty program. The public functions filter it out through one private method. The guard code in `permission.rs` does not change.

**Tech Stack:** Rust, no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-19-sma-966-redirect-without-command-word-design.md`

## Global Constraints

- No change to the output of `resolve_command` or `resolve_all`, or to the fields of `ResolvedCommand` and `Redirect`.
- No change to the logic of `permission.rs` or `bash.rs`. Only tests change there.
- No existing test changes.
- No version bump and no CHANGELOG edit.
- Comments, docs and commit messages use short sentences in Simplified Technical English.
- Commit scope: `fix(core)`, with `SMA-966` after the colon.

## Review Focus

Each line has a test in Task 1.

- An indented markup line, or one with a CRLF ending: no match.
- A quoted empty word before the redirect (`"" >/etc/passwd`): match.
- A markup-like line that does write (`</dev/null >/etc/passwd >""`): match.
- A safe target before a protected one (`>/dev/null >/etc/passwd`): match.
- A here-document operator after the target (`>/etc/passwd <<EOF`): match.

---

### Task 1: Keep the redirects of a segment without a command word

**Files:**

- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (`resolve_all`, `GuardCommand`, `resolve_command`, `resolve_segment`, `resolve_tests`)
- Test: `crates/paigasus-helikon-core/src/permission.rs` (`guard_tests`, and the module with `allow_rule_reads_the_program_name_not_the_closer`)
- Test: `crates/paigasus-helikon-tools/tests/bash.rs`

**Interfaces:**

- Produces: `GuardCommand::has_program(&self) -> bool` and `GuardCommand::into_public(self) -> Option<ResolvedCommand>`, both private to `command_match.rs`.

- [ ] **Step 1: Write the guard tests in `guard_tests`**

```rust
#[test]
fn redirect_without_a_command_word_is_a_write() {
    for cmd in [
        ">/etc/passwd",
        "> /etc/passwd",
        "FOO=1 >/etc/passwd",
        "ls; >/etc/passwd",
        ">.env",
        "FOO=1 >.git/config",
        ">>/etc/passwd",
        "&>/etc/passwd",
        "2>/etc/passwd",
        "sudo >/etc/passwd",
        "sudo -u root >/etc/passwd",
        "echo x | >/etc/passwd",
        "bash -c '>/etc/passwd'",
        ">/dev/null >/etc/passwd",
        "env >.env",
        "A=$(date >/etc/passwd)",
        "</dev/null >/etc/passwd",
        "</dev/null >/etc/passwd >\"\"",
        ">/etc/passwd <<EOF",
        "\"\" >/etc/passwd",
        "echo x >/etc/passwd", // matched before this change also
    ] {
        assert!(matched(cmd), "command: {cmd}");
    }
}

#[test]
fn safe_redirect_without_a_command_word_does_not_match() {
    for cmd in [
        ">/dev/null",
        "FOO=1 2>/dev/null",
        "ls; >/dev/null",
        ">out.txt",
        "</etc/passwd",
        ">&2",
        "FOO=1",
        "sudo",
        "A=$(cmd 2>/dev/null)",
        "cat <<EOF\n<string>/usr/bin/python3</string>\nEOF",
        "cat <<EOF\n  <string>/usr/bin/python3</string>\r\nEOF",
        "cat <<EOF\n<a href=\"/etc/x\">/etc/x</a>\nEOF",
    ] {
        assert!(!matched(cmd), "must not match: {cmd}");
    }
}

/// These commands write no protected path. They are known limits.
#[test]
fn redirect_without_a_command_word_known_unneeded_matches() {
    for cmd in [
        "JOBS=${JOBS:-$(nproc 2>/dev/null)}",
        "A=$(cmd 2>/dev/null)/src",
        "cat <<EOF\n> .env\nEOF",
    ] {
        assert!(matched(cmd), "command: {cmd}");
    }
}
```

- [ ] **Step 2: Run them and see the first and the third fail**

Run: `cargo test -p paigasus-helikon-core --lib without_a_command_word`
Expected: `redirect_without_a_command_word_is_a_write` fails on `>/etc/passwd`, the "known unneeded" test fails on `JOBS=…`, and the "safe" test passes.

- [ ] **Step 3: Write the tests that keep the public results**

In `resolve_tests`:

```rust
#[test]
fn segment_without_a_program_is_not_in_the_public_result() {
    for seg in [">/etc/passwd", "FOO=1 >/etc/passwd", "sudo >/etc/passwd"] {
        assert!(resolve_command(seg).is_none(), "segment: {seg}");
        assert!(resolve_all(seg).is_empty(), "segment: {seg}");
    }
    let all = resolve_all("ls; >/etc/passwd");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].program, "ls");
}
```

Next to `allow_rule_reads_the_program_name_not_the_closer`:

```rust
#[test]
fn program_rules_ignore_a_segment_without_a_program() {
    let allow = AllowRule::bash_command("ls");
    assert!(allow.matches("Bash", &json!({ "command": "ls; >out.txt" })));
    assert!(!allow.matches("Bash", &json!({ "command": ">out.txt" })));
    let deny = DenyRule::bash_command("");
    assert!(!deny.matches("Bash", &json!({ "command": ">out.txt" })));
}
```

In `crates/paigasus-helikon-tools/tests/bash.rs`, add `bash_allow_ignores_a_redirect_without_a_program`. Use `#[cfg(unix)]` and the same builder as `bash_allow_commands_blocks_unlisted`, with the allow list `["echo"]`. Run `echo ok; >out.txt`. Assert that `exit_code` is 0 and that `tmp.path().join("out.txt")` exists.

- [ ] **Step 4: Run them on the unchanged parser**

Run: `cargo test -p paigasus-helikon-core --lib without_a_program && cargo test -p paigasus-helikon-tools --test bash bash_allow_ignores`
Expected: all pass. They protect the current results.

- [ ] **Step 5: Change the parser in `command_match.rs`**

1. Add `has_program` (`!self.command.program.is_empty()`) and `into_public` to `GuardCommand`. `resolve_command` uses `and_then(GuardCommand::into_public)`, and `resolve_all` uses `filter_map(GuardCommand::into_public)`.
2. In `resolve_segment`, replace the two exits with one. When no word remains, return `None` if `redirects` is empty or the segment is a markup line. If not, return a `GuardCommand` with an empty program, no args, no candidates, the redirects, and `enclosed_arg: None`.
3. The markup rule is true when the trimmed segment starts with `<` and ends with `>`, the text after its last `</` has no `/`, space or tab (the line ends with a closing tag), and the text of the last word of `tokenize` is empty. Read the last word before `words.retain(…)` removes the redirect targets.
4. Doc comments:
   - `GuardCommand`: an empty `program` means that the segment has redirects but no command word. A real program is never empty, because `tokenize` drops empty words.
   - `resolve_command`: returns `None` for a segment without a program.
   - The markup rule: why it exists (a here-document line such as `<string>/usr/bin/python3</string>`), and why the line must end with a closing tag.

- [ ] **Step 6: Run the tests and the gates**

Run:

```bash
cargo test -p paigasus-helikon-core --all-features
cargo test -p paigasus-helikon-tools --test bash
cargo fmt --all -- --check
cargo clippy -p paigasus-helikon-core -p paigasus-helikon-tools --all-features --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps
```

Expected: all pass.

- [ ] **Step 7: Commit**

`fix(core): SMA-966 check a redirect that has no command word`

### Task 2: Update the book

**Files:**

- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md`

- [ ] **Step 1: Edit the page**

1. "Writes to protected system paths": add that a redirect without a command word also counts, for example `>/etc/passwd`.
2. "The `.git`/`.ssh`/`.env` write breaker": add the same for `>.env`, and that `env > .env` also asks.
3. "Scope & limitations": add three items.
   - `>|` and `>&file` are not matched as writes.
   - The lines of a here-document are read as commands. So a line such as `> .env` can ask without need.
   - An assignment can ask without need when text follows a substitution that has a redirect, for example `JOBS=${JOBS:-$(nproc 2>/dev/null)}`. Double quotes around the value prevent this.

- [ ] **Step 2: Check the page**

Run: `npx markdownlint-cli2 docs/book/src/concepts/permissions-guardrails-hooks.md; bash scripts/check-book-sync.sh; mdbook build docs/book`
Expected: no errors, and the linter reports at least one file ("Linting: N files").

- [ ] **Step 3: Commit**

`docs(docs): SMA-966 describe redirects without a command word`
