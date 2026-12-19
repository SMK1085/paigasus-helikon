# SMA-969 Wrapper Rules Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The Bash allow and deny rules see a segment that has only a wrapper, and deny rules also match each removed wrapper.

**Architecture:** `resolve_segment` falls back to the last wrapper as the program and records the other wrappers. A new public function `command_names` gives the names for deny checks. `DenyRule` and the `BashTool` deny list use it; the allow checks keep `resolve_all`.

**Tech Stack:** Rust, MSRV 1.94. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-19-sma-969-wrapper-only-segment-design.md`

## Global Constraints

- Do not add a field to `ResolvedCommand`. Do not change a public signature. The only new public item is `command_names`.
- `sudo rm x` still resolves to `rm`. `>out.txt` and `FOO=1` still give no result.
- No `AllowRule` may allow more than before. An allow rule for `rm` still allows `sudo rm x`.
- Do not fix the option-value gap (`sudo -sp echo`, `timeout 5s rm`). It is a non-goal.
- No test may start `sudo`, `env` or `rm`. `BashTool` tests use a recording mock backend.
- No manual version bump. No `feat` commit. Every `pub` item has a `///` comment that links to no private item.
- Write comments and docs in short, simple sentences (ASD-STE100).
- Work only in `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-969`. Do not run `git checkout`, `switch`, `stash`, `reset`, `rebase`, `merge` or `push`. Run cargo in the foreground.
- End each commit message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

- `env` repeated 100,000 times: the parser finishes in linear time (Task 1).
- `sudo -s)` and `env FOO=1)`: arguments and candidates keep the same length (Task 1).
- `echo sudo` and `echo 'sudo -s'`: a deny rule for `sudo` does not match text in an argument (Task 1).
- `sudo sudo -s`: the names contain `sudo` two times, and the deny rule matches (Task 1).
- `env | grep X` with the allow list `grep`: denied, and the message names `env` (Task 2).

---

### Task 1: Parser and rules in `core`

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (`ResolvedCommand`, `resolve_all`, `GuardCommand`, `WRAPPERS`, `resolve_command`, `resolve_segment`)
- Modify: `crates/paigasus-helikon-core/src/permission.rs` (`DenyRule::bash_command`, `DenyRule::matches`, `AllowRule::bash_command`, `AllowRule::matches`)
- Test: the `resolve_tests` and `resolve_all_tests` modules of `command_match.rs`; the `guard_tests` and `tests` modules of `permission.rs`

**Interfaces:**
- Produces: `pub fn command_names(command: &str) -> Vec<String>` in `paigasus_helikon_core::command_match`; `pub(crate) fn is_wrapper(program: &str) -> bool` in the same module; the field `pub(crate) wrappers: Vec<String>` on `GuardCommand`.

- [ ] **Step 1: Write the failing parser tests**

In `resolve_tests`:

```rust
#[test]
fn wrapper_without_a_program_is_the_program() {
    let cases: &[(&str, &str, &[&str])] = &[
        ("sudo -s", "sudo", &["-s"]),
        ("sudo -u root", "sudo", &["-u", "root"]),
        ("env FOO=1", "env", &["FOO=1"]),
        ("FOO=1 env", "env", &[]),
        ("nohup sudo -s", "sudo", &["-s"]),
        ("sudo env", "env", &[]),
        ("sudo rm x", "rm", &["x"]),
        ("sudo >out.txt", "sudo", &[]),
    ];
    for (seg, program, args) in cases {
        let r = resolve_command(seg).unwrap();
        assert_eq!(r.program, *program, "segment: {seg}");
        assert_eq!(r.args, *args, "segment: {seg}");
    }
    for seg in [">out.txt", "FOO=1", "FOO=1 >out.txt"] {
        assert!(resolve_command(seg).is_none(), "segment: {seg}");
    }
}

#[test]
fn many_wrappers_finish_in_linear_time() {
    let r = resolve_command(&"env ".repeat(100_000)).unwrap();
    assert_eq!(r.program, "env");
    assert!(r.args.is_empty());
}
```

Add `"sudo -s)"` and `"env FOO=1)"` to the list in `argument_candidates_do_not_change_the_public_result`.

In `resolve_all_tests`:

```rust
#[test]
fn command_names_include_the_removed_wrappers() {
    let cases: &[(&str, &[&str])] = &[
        ("sudo -s", &["sudo"]),
        ("nohup sudo -s", &["nohup", "sudo"]),
        ("sudo sudo -s", &["sudo", "sudo"]),
        ("sudo rm x; ls", &["sudo", "rm", "ls"]),
        ("bash -c 'sudo -s'", &["bash", "sudo"]),
        (">out.txt; FOO=1", &[]),
    ];
    for (cmd, want) in cases {
        let names = command_names(cmd);
        assert_eq!(names, *want, "command: {cmd}");
        for program in programs(cmd) {
            assert!(names.contains(&program), "command: {cmd}");
        }
    }
}
```

- [ ] **Step 2: Write the failing rule and guard tests in `permission.rs`**

In `tests`, with `cmd(c)` as a small local helper for `json!({ "command": c })`:

```rust
#[test]
fn allow_rule_does_not_skip_a_wrapper_without_a_program() {
    let echo = AllowRule::bash_command("echo");
    assert!(!echo.matches("Bash", &cmd("echo 'id' | sudo -s")));
    assert!(!echo.matches("Bash", &cmd("echo a; env")));
    assert!(echo.matches("Bash", &cmd("echo a; FOO=1")));
    assert!(echo.matches("Bash", &cmd("echo a; >out.txt")));
    assert!(AllowRule::bash_command("rm").matches("Bash", &cmd("sudo rm x")));
}

#[test]
fn allow_rule_for_a_wrapper_matches_nothing() {
    assert!(!AllowRule::bash_command("sudo").matches("Bash", &cmd("sudo -s")));
    assert!(!AllowRule::bash_command("env").matches("Bash", &cmd("env")));
}

#[test]
fn deny_rule_matches_a_wrapper() {
    let sudo = DenyRule::bash_command("sudo");
    for c in ["sudo -s", "sudo rm x", "nohup sudo -s", "sudo sudo -s", "sudo env", "bash -c 'sudo -s'"] {
        assert!(sudo.matches("Bash", &cmd(c)), "command: {c}");
    }
    for c in ["echo sudo", "echo 'sudo -s'", ">out.txt"] {
        assert!(!sudo.matches("Bash", &cmd(c)), "command: {c}");
    }
    assert!(!sudo.matches("Other", &cmd("sudo -s")));
    assert!(DenyRule::bash_command("rm").matches("Bash", &cmd("sudo rm x")));
    assert!(DenyRule::bash_command("env").matches("Bash", &cmd("env FOO=1 make")));
}
```

In `guard_tests`:

```rust
#[test]
fn wrapper_without_a_program_is_checked_for_writes() {
    assert!(matched("sudo >/etc/passwd"));
    assert!(matched("env >.env"));
    assert!(!matched("env >/dev/null"));
    assert!(!matched("sudo -s"));
}
```

- [ ] **Step 3: Run the tests and see them fail**

Add `command_names` with a body that returns the programs of `resolve_all`, so that the crate compiles.

Run: `cargo test -p paigasus-helikon-core --lib -- command_match permission`
Expected: the new tests fail, except `allow_rule_for_a_wrapper_matches_nothing`, which pins the result of today. `many_wrappers_finish_in_linear_time` fails or is very slow; stop it after one minute.

- [ ] **Step 4: Implement the parser**

- `resolve_segment` moves an index over `words` and does not remove words one by one. It records the index of the last wrapper and adds each wrapper to `wrappers`.
- At the end with no word left: no wrapper gives `None`. Otherwise set the index back to the last wrapper and remove that wrapper from `wrappers`. Then build the result as now, from the words at the index.
- Keep `arg_opts` and the numeric rule as they are.
- `command_names` maps `resolve_all_for_guard`: for each entry, its `wrappers` and then its `program`.

- [ ] **Step 5: Implement the rules**

- `DenyRule::matches`, arm `BashProgram`: use `command_names`.
- `AllowRule::matches`, arm `BashProgram`: return `false` when `is_wrapper(program)`. Say why in a comment: an allow rule for `sudo` would allow a root shell in every mode.

- [ ] **Step 6: Update the doc comments**

- `command_names`: use the text of the spec.
- `resolve_all`: point to `command_names` for a deny check.
- `resolve_command`: `None` for an empty segment, and for a segment with only assignments or redirects. A segment with only wrappers gives the last wrapper.
- `ResolvedCommand::program` and `WRAPPERS`: the same fallback.
- `DenyRule::bash_command`: it also matches a removed wrapper, so a rule for `env` blocks `env FOO=1 make`.
- `AllowRule::bash_command`: a wrapper name matches nothing, and a rule for `rm` also allows `sudo rm x`.

- [ ] **Step 7: Verify and commit**

Run:

```bash
cargo fmt --all
cargo test -p paigasus-helikon-core
cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps
```

Expected: all pass.

```bash
git add crates/paigasus-helikon-core/src/command_match.rs crates/paigasus-helikon-core/src/permission.rs
git commit -m "fix(core): SMA-969 apply the Bash rules to wrappers"
```

---

### Task 2: `BashTool`

**Files:**
- Modify: `crates/paigasus-helikon-tools/src/bash.rs` (`check_command_allowed`, the comments of `deny_commands`, `allow_commands` and `BashTool`)
- Test: `crates/paigasus-helikon-tools/tests/exec_backend.rs`

**Interfaces:**
- Consumes: `paigasus_helikon_core::command_match::{command_names, resolve_all}` from Task 1; `MockBackend` and `tool_ctx()` of the test file.

- [ ] **Step 1: Write the tests**

Add a helper that builds a tool over a new `MockBackend` with an optional allow list and a deny list, invokes one command, and returns the result and the commands that the backend saw. Then:

`bash_lists_apply_to_wrappers`, a table test. For a denied line, assert `Err(ToolError::Denied { reason })`, that `reason` contains the named program in backticks, and that the backend saw nothing. For a permitted line, assert `Ok` and that the backend saw exactly that line.

| List | Line | Result |
| -- | -- | -- |
| allow `echo` | `echo 'id' \| sudo -s` | denied, names `sudo` |
| allow `echo` | `echo a; env` | denied, names `env` |
| allow `grep` | `env \| grep X` | denied, names `env` |
| allow `echo` | `echo ok; FOO=1` | permitted |
| allow `echo` | `echo ok; >out.txt` | permitted |
| allow `rm` | `sudo rm x` | permitted |
| allow `env` | `env` | permitted |
| deny `sudo` | `sudo -s` | denied, names `sudo` |
| deny `sudo` | `sudo rm x` | denied, names `sudo` |
| deny `env` | `env FOO=1 make` | denied, names `env` |

- [ ] **Step 2: Run the test and see it fail**

Run: `cargo test -p paigasus-helikon-tools --test exec_backend`
Expected: FAIL at deny `sudo` with `sudo rm x`. The earlier rows pass already, because Task 1 changed `resolve_all`.

- [ ] **Step 3: Implement**

In `check_command_allowed`, the deny check reads `command_names(command)`. The allow check still reads the programs of `resolve_all(command)`. The messages do not change.

- [ ] **Step 4: Update the doc comments**

`deny_commands` and `BashTool`: a deny entry also matches a wrapper such as `sudo` or `env`. `allow_commands`: a wrapper alone must be in the list, and the entry `rm` also permits `sudo rm x`.

- [ ] **Step 5: Verify and commit**

Run:

```bash
cargo fmt --all
cargo test -p paigasus-helikon-tools
cargo clippy -p paigasus-helikon-tools --all-features --all-targets -- -D warnings
```

Expected: all pass.

```bash
git add crates/paigasus-helikon-tools/src/bash.rs crates/paigasus-helikon-tools/tests/exec_backend.rs
git commit -m "fix(tools): SMA-969 apply the command lists of BashTool to wrappers"
```

---

### Task 3: Documentation and upgrade notes

**Files:**
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md` ("Operator-aware deny matching", "Allow rules & filesystem path rules", "Scope & limitations")
- Modify: `crates/paigasus-helikon-tools/README.md:284`
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md`, `crates/paigasus-helikon-tools/CHANGELOG.md` (`[Unreleased]`, heading `### Upgrade notes`)

**Interfaces:**
- Consumes: the behavior of Tasks 1 and 2.

- [ ] **Step 1: Update the book page**

- Deny matching: a deny rule also matches a removed wrapper. `DenyRule::bash_command("sudo")` matches `sudo -s` and `sudo rm x`. A rule for `env` or `timeout` also blocks `env FOO=1 make` or `timeout 5 make`. The `BashTool` deny list does the same. For the allow list, a wrapper alone must be in the list.
- Allow rules: a rule for a wrapper name matches nothing. A rule for `rm` also allows `sudo rm x`.
- Limitations, two new bullets. One: names with a path, such as `/usr/bin/sudo`, are not matched by a rule for `sudo`. Two: the values of some wrapper options are read as the program, for example in `sudo -sp echo`, `sudo --user root rm x` and `timeout 5s rm -rf /`. So an allow rule for `echo` can allow `sudo -sp echo`, and a deny rule or guard for `rm` can miss the others. The program in `env -S '…'` is not read.

- [ ] **Step 2: Update the tools README paragraph**

Say that a deny entry also matches a wrapper such as `sudo`, and that a wrapper alone needs an entry in the allow list. Keep the rest.

- [ ] **Step 3: Write the upgrade notes**

`core`, added to the existing `### Upgrade notes` list: the new deny matches (with the `env FOO=1 make` example), the allow rules that no longer allow `echo a; env`, the new guard matches `sudo >/etc/passwd` and `env >.env` (a deny when there is no `ApprovalHandler`), the new entries from `resolve_command` and `resolve_all`, and `command_names` for a host with its own deny check.

`tools`, a new `### Upgrade notes` heading: the deny list matches wrappers, and an allow list without `env` now denies `env | grep PATH`.

- [ ] **Step 4: Verify and commit**

Run:

```bash
npm ci
npx markdownlint-cli2 docs/book/src/concepts/permissions-guardrails-hooks.md crates/paigasus-helikon-tools/README.md
bash scripts/check-book-sync.sh
mdbook build docs/book
```

Expected: all pass, and markdownlint reports more than 0 files. If `mdbook` is not installed, report that.

```bash
git add docs/book/src/concepts/permissions-guardrails-hooks.md crates/paigasus-helikon-tools/README.md crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-tools/CHANGELOG.md
git commit -m "docs(core): SMA-969 describe the rules for wrappers"
```
