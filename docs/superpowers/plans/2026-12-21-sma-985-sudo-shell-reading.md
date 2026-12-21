# SMA-985 sudo shell reading Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `sudo -s X`, `sudo -i X` (and `--shell`, `--login`, combined forms, and `doas -s X`) also give the program of the wrapper, so an allow rule for `X` alone no longer allows the line.

**Architecture:** Change five rows of the wrapper option tables from `Flag` to `ActionFlag`. The existing walk then adds a reading with the wrapper as the program. No walk or rule logic changes. Then fix the tests and comments that state the old result, and update the docs.

**Tech Stack:** Rust (workspace MSRV 1.94), `cargo test`, mdBook.

**Spec:** `docs/superpowers/specs/2026-12-21-sma-985-sudo-shell-reading-design.md`

## Global Constraints

- No public API change. `resolve_command` (the main reading) must not change.
- No lost deny match or guard match. No wider allow result.
- The oracle test `no_match_of_today_is_lost` keeps **all eight** pinned counts. A moved count is a defect: stop and report it, do not re-pin.
- All prose (doc comments, CHANGELOG, book, README) in ASD-STE100 Simplified Technical English: short sentences, active voice, no idiom.
- Every `tracing` macro needs a `target:` (no new tracing expected).
- Commit format `<type>(<scope>): SMA-985 <lowercase subject>`. Allowed scopes include `core`, `tools`, `docs`. End each commit message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Work only in the worktree `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-985`. Never run `git checkout`, `git switch`, `git reset`, `git stash` or any command that moves HEAD or a branch. Use explicit paths with `git add`, never `git add -A`.
- Run every cargo command in the foreground and wait for it to finish.

## Review Focus

1. `-s`/`-i` after another option or operand state (`sudo -u root -s echo`, `sudo FOO=1 -s echo`, `sudo '' -s echo`, `sudo -- -s echo` is NOT an option): the `sudo` reading must still appear where `-s` is parsed as an option. Pinned in Task 1 permission tests.
2. Nested and re-entered wrappers (`timeout 5 sudo -s echo`, `bash -c 'sudo -s echo'`): pinned in Task 1.
3. The guard through the shell (`sudo -s bash -c 'rm -rf /'`): pinned in Task 1.
4. Ambiguous long prefixes (`--lo`, `--logi`) stay unknown with the wrapper reading: pinned in Task 1 option tests.
5. `BashTool` lists match the core result (allow list `echo` denies `sudo -s echo`, naming `sudo`): pinned in Task 2.

---

### Task 1: core parser change and core tests

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match/wrapper_options.rs` (sudo table rows `('i', Flag)`, `('s', Flag)`, `("login", Flag)`, `("shell", Flag)`; doas row `('s', Flag)`; doc comments of `OptionWord::wrapper_reading` and `Kind::ActionFlag`; tests `known_options_of_each_wrapper`, `action_and_command_values`)
- Modify: `crates/paigasus-helikon-core/src/command_match/wrapper_walk.rs` (const `FLAGS` rows; test `no_options_after_a_double_dash` line `sudo -s -- rm x`)
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (doc of `ResolvedCommand::program` near line 258; doc of `resolve_dash_parts` near line 436; row `"sudo -s &>f echo x"` in test `an_ampersand_redirect_is_read_both_ways` near line 1808)
- Modify: `crates/paigasus-helikon-core/src/permission.rs` (rustdoc of `AllowRule::bash_command` near line 225; new test after `wrapper_option_values_in_the_rules`)

**Interfaces:**
- Consumes: nothing.
- Produces: `resolve_all("sudo -s echo")` gives the programs `sudo` and `echo`; `resolve_command` still gives `echo`.

- [ ] **Step 1: Write the failing tests**

In `permission.rs` `mod tests`, add after `wrapper_option_values_in_the_rules` (uses the existing helpers `cmd` and `guard_matches`):

```rust
/// With `-s` or `-i`, sudo runs a shell, and the shell runs the command.
/// So the line also has the program `sudo` (SMA-985).
#[test]
fn sudo_shell_mode_gives_the_sudo_reading() {
    let allow_echo = AllowRule::bash_command("echo");
    for line in [
        "sudo -s echo",
        "sudo -i echo",
        "sudo --shell echo",
        "sudo --login echo",
        "sudo -su root echo",
        "sudo -iu root echo",
        "sudo --sh echo",
        "sudo -E -s echo",
        "sudo -u root -s echo",
        "sudo FOO=1 -s echo",
        "sudo '' -s echo",
        "timeout 5 sudo -s echo",
        "nohup sudo -i echo",
        "sudo sudo -s echo",
        "bash -c 'sudo -s echo'",
        "SHELL=/tmp/custom sudo --user root -s echo",
        "doas -s echo",
    ] {
        assert!(!allow_echo.matches("Bash", &cmd(line)), "allow echo: {line}");
    }
    assert!(allow_echo.matches("Bash", &cmd("sudo -u root echo")));
    assert!(DenyRule::bash_command("echo").matches("Bash", &cmd("sudo -s echo")));
    for line in [
        "sudo -s rm -rf /",
        "sudo -iu root rm -rf /",
        "sudo -s bash -c 'rm -rf /'",
    ] {
        assert!(guard_matches(line), "the guard must match: {line}");
    }
    // The main reading does not change.
    let main = crate::command_match::resolve_command("sudo -s echo x");
    assert_eq!(main.map(|c| c.program).as_deref(), Some("echo"));
}
```

(Check the exact signature of `resolve_command` in `command_match.rs`; adapt only the last assertion to it, keeping the meaning "main program is `echo`".)

In `wrapper_options.rs` tests:
- `known_options_of_each_wrapper`: sudo flags string becomes `"ABEHKNPSVbklnv"` (drop `i`, `s`); doas flags becomes `"Ln"`; remove `("sudo", "--login")`-type entries only if present in the flag lists (none today).
- `action_and_command_values`: add a loop asserting `takes_next == Takes::No` and `wrapper_reading` for sudo `-s`, `-i`, `--shell`, `--login`, `--sh`, `-Es`, and doas `-s`; assert `opt("sudo", "-su")` has `takes_next == Takes::Yes` and `wrapper_reading`; same for `-iu`; assert `opt("sudo", "-suroot").joined == Some("root")` with `wrapper_reading`; assert `opt("sudo", "--lo")` and `opt("sudo", "--logi")` give `Takes::Maybe` and `wrapper_reading`.

In `wrapper_walk.rs`: `FLAGS` rows `("sudo", "-i", &[])`, `("sudo", "-s", &[])`, `("sudo", "--login", &[])`, `("sudo", "--shell", &[])` become `&["sudo"]`; `("doas", "-s", &[])` becomes `&["doas"]`. In `no_options_after_a_double_dash`, `progs(&line("sudo -s -- rm x"))` expects `["sudo", "rm"]`.

- [ ] **Step 2: Run the tests and check that they fail**

Run: `cargo test -p paigasus-helikon-core --lib command_match`
and `cargo test -p paigasus-helikon-core --lib sudo_shell_mode_gives_the_sudo_reading`
Expected: FAIL in the new and changed assertions (for example `allow echo: sudo -s echo`).

- [ ] **Step 3: Change the tables**

In `wrapper_options.rs`: sudo `('i', ActionFlag)`, `('s', ActionFlag)`, `("login", ActionFlag)`, `("shell", ActionFlag)`; doas `('s', ActionFlag)`. Move the rows next to the existing `ActionFlag` rows. Doc of `Kind::ActionFlag`: "Takes no value. The wrapper does the work, or it runs a program that the parser cannot name, such as the shell of `sudo -s`." Doc of `OptionWord::wrapper_reading`: add the same reason.

- [ ] **Step 4: Run the core tests**

Run: `cargo test -p paigasus-helikon-core --lib command_match`
Expected: PASS except the `an_ampersand_redirect_is_read_both_ways` row for `"sudo -s &>f echo x"`. Take the new value from the failure output. Check that it is the old value with `sudo` added in the bash reading (no lost `echo`), and write it in the row.

- [ ] **Step 5: Fix the comments in `command_match.rs`**

`resolve_dash_parts` doc: replace the `sudo -s &>f echo x` example with `sudo -u root &>f echo x` (the bash reading gives only `echo`). `ResolvedCommand::program` doc: a wrapper is also an extra program after an unknown option (`sudo --x rm`) or an action option (`sudo -e`, `sudo -R`, `sudo -s`, `sudo -i`). `AllowRule::bash_command` rustdoc in `permission.rs`: add "or `sudo -s echo x`" to the lines that a rule for `echo` does not match, and say sudo runs a shell there.

- [ ] **Step 6: Run the full core test suite, including the oracle**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: PASS. `no_match_of_today_is_lost` passes with the **unchanged** `EXPECTED` table. If a count moves, stop and report it.

- [ ] **Step 7: fmt and clippy**

Run: `cargo fmt --all && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings`
Expected: no diff after fmt, no warnings.

- [ ] **Step 8: Commit**

```bash
git add crates/paigasus-helikon-core/src/command_match/wrapper_options.rs crates/paigasus-helikon-core/src/command_match/wrapper_walk.rs crates/paigasus-helikon-core/src/command_match.rs crates/paigasus-helikon-core/src/permission.rs
git commit -m "fix(core): SMA-985 give the sudo reading for sudo -s and sudo -i"
```

### Task 2: tools tests and tools docs

**Files:**
- Modify: `crates/paigasus-helikon-tools/tests/exec_backend.rs` (test `bash_lists_apply_to_wrappers`, `cases`)
- Modify: `crates/paigasus-helikon-tools/src/bash.rs` (rustdoc of `BashToolBuilder::allow_commands`, near line 50)
- Modify: `crates/paigasus-helikon-tools/README.md` (section "Safety", near line 284)

**Interfaces:**
- Consumes: Task 1 (the `sudo` reading).

- [ ] **Step 1: Add the rows**

Append to `cases`:

```rust
(Some(&["echo"]), &[], "sudo -s echo", Some("sudo")),
(Some(&["echo"]), &[], "sudo -iu root echo", Some("sudo")),
(None, &["rm"], "sudo -s rm x", Some("rm")),
```

- [ ] **Step 2: Run the test**

Run: `cargo test -p paigasus-helikon-tools --test exec_backend bash_lists_apply_to_wrappers`
Expected: PASS (Task 1 already makes it pass). To prove the rows test the change, also confirm with `git stash`-free reasoning: the first two rows fail on `main` (the spec's problem statement).

- [ ] **Step 3: Update the docs**

`allow_commands` rustdoc and README Safety text: after "A wrapper alone, such as `sudo -s` or `env`, must be in the list", add that `sudo -s X` and `sudo -i X` also need `sudo` in the list, because sudo runs a shell. Add that an entry `sudo` also permits `sudo -s` alone, a root shell that reads its commands from stdin.

- [ ] **Step 4: Verify**

Run: `cargo test -p paigasus-helikon-tools --all-features && cargo clippy -p paigasus-helikon-tools --all-features --all-targets -- -D warnings && RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-tools --all-features --no-deps`
Expected: PASS, no warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-tools/tests/exec_backend.rs crates/paigasus-helikon-tools/src/bash.rs crates/paigasus-helikon-tools/README.md
git commit -m "test(tools): SMA-985 pin the sudo shell result of the bash lists"
```

### Task 3: CHANGELOG upgrade notes and the mdBook

**Files:**
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md` (`## [Unreleased]` → `### Upgrade notes`, append)
- Modify: `crates/paigasus-helikon-tools/CHANGELOG.md` (`## [Unreleased]` → `### Upgrade notes`, append; create the heading if absent)
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md` (section "Operator-aware deny matching" near lines 152-163; section "Scope & limitations" near line 345)

- [ ] **Step 1: Core CHANGELOG notes**

- An `AllowRule::bash_command("echo")` no longer allows `sudo -s echo`, `sudo -i echo`, `sudo --shell echo`, `sudo --login echo`, `sudo -su root echo` and `doas -s echo`. With `-s` or `-i`, sudo runs a shell, and the shell runs the command.
- `resolve_all` now also gives the program `sudo` (or `doas`) for these lines. `resolve_command` does not change. `command_names` now gives `sudo` two times for them, as it does for `sudo -e`.

- [ ] **Step 2: Tools CHANGELOG notes**

- An allow list `echo` now denies `sudo -s echo` and `sudo -i echo`. Before, it permitted them.
- If you add `sudo` to the allow list to permit these lines, it also permits `sudo -s` alone. That is a root shell that reads its commands from stdin. A deny list entry `sudo` blocks privilege escalation.

- [ ] **Step 3: Book**

- After the paragraph that starts "A deny rule also matches each wrapper", add: `sudo -s X`, `sudo -i X` and `sudo -e X` also have the program `sudo`, because sudo runs a shell or an editor. So an allow rule for `X` does not match them. `sudo` and `doas` are privilege escalation. Block them with `DenyRule::bash_command("sudo")` and `DenyRule::bash_command("doas")`. The SDK has no default rule for them.
- In the allow list bullet: add that `sudo -s X` needs `sudo` in the list.
- In "Scope & limitations", a new bullet: **The shell of `sudo -s` and `sudo -i` expands variables again.** sudo does not escape `$` in the command that it gives to the shell. So `sudo -s 'rm$IFS-rf$IFS/'` runs `rm -rf /` as root, and a deny rule for `rm` and the guard do not match it. Deny `sudo` to block this.

- [ ] **Step 4: Verify docs gates**

Run: `npx markdownlint-cli2 docs/book/src/concepts/permissions-guardrails-hooks.md crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-tools/CHANGELOG.md crates/paigasus-helikon-tools/README.md` (confirm the output says "Linting: 4 file(s)") and `bash scripts/check-book-sync.sh` and `mdbook build docs/book` if `mdbook` is installed.
Expected: no errors.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-tools/CHANGELOG.md docs/book/src/concepts/permissions-guardrails-hooks.md
git commit -m "docs(core): SMA-985 document the sudo shell reading and privilege escalation"
```
