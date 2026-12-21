# SMA-984 Wrapper in an `env -S` Value: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The command guard and the Bash rules find the program after a wrapper, or after a nested `-S`, inside an `env -S` value.

**Architecture:** The walk in `wrapper_walk.rs` keeps each state and each reading of today, and adds states for a wrapper in a part and for a nested `-S`. Before that, a reading stores positions in place of copied arguments, so that a new reading cannot hide the arguments or the `-c` text of a reading of today.

**Tech Stack:** Rust, crate `paigasus-helikon-core` (no new dependency), `paigasus-helikon-tools` (tests only).

**Spec:** `docs/superpowers/specs/2026-12-21-sma-984-wrapper-in-split-value-design.md`

## Global Constraints

- No change of the public API. No change of any result of `resolve_command`.
- Strictly additive: no program name and no guard match of the parser at `f3faa610` is lost, also for lines that the real `env` rejects. No allow result gets wider.
- Work is linear in the length of the line. No cap on depth or on the number of readings.
- A split value is split only at space and tab. Newlines and quotes are SMA-999.
- Do not change an expected value of an existing behavior test. Tests may change only where they read `Reading::lead_args` or `OptionWord::joined`.
- Comments, docs and commit text use ASD-STE100 Simplified Technical English.
- Commits: `<type>(core): SMA-984 …`, checked by convco. End with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Subagents: work only in this worktree, on this branch. Do not run `git checkout`, `git switch`, `git reset`, `git stash` or `git push`. Run cargo in the foreground until it ends.

## Review Focus

- Tabs between the parts (`env -S 'sudo<TAB>rm<TAB>-rf<TAB>/'`): the guard matches. (Task 2)
- The value sits in a nested shell (`bash -c "env -S 'sudo rm -rf /'"`) or after an operator (`true && env -S 'sudo rm -rf /'`): the guard matches. (Task 2)
- A redirect follows a wrapper in a value (`env -S 'sudo tee' x > /etc/passwd`): the guard still sees the redirect. (Task 2)
- An empty nested value (`env -S '--split-string= rm -rf /'`): no panic, and the guard matches. (Task 3)
- Two `-S` options (`env -S '-i' -S 'sudo rm' -rf /`): the guard matches. (Task 2)

## Files

- Modify `crates/paigasus-helikon-core/src/command_match/wrapper_walk.rs`: states, readings, nested `-S`.
- Modify `crates/paigasus-helikon-core/src/command_match/wrapper_options.rs`: borrowed `joined`.
- Modify `crates/paigasus-helikon-core/src/command_match.rs`: `wrapper_name`, `resolve_readings`, doc comments.
- Modify `crates/paigasus-helikon-core/src/permission.rs`: tests only.
- Modify `crates/paigasus-helikon-tools/tests/exec_backend.rs`: test rows.
- Modify the two changelogs and `docs/book/src/concepts/permissions-guardrails-hooks.md`.

---

### Task 1: Build the arguments of a reading after the walk

**Files:** `wrapper_walk.rs`, `command_match.rs` (`resolve_readings`), tests in both.

**Interfaces — Produces:**

```rust
pub(super) struct Reading {
    pub(super) at: usize,
    pub(super) program: String,
    /// The number of parts after the program in the split value of word `at`.
    /// 0 when the program is not in a split value.
    pub(super) parts_after: usize,
    /// For a shell in a split value: the next `-c` part and the part after it
    /// (0, 1 or 2 items). Empty otherwise.
    pub(super) c_parts: Vec<String>,
    pub(super) args_from: usize,
    pub(super) main: bool,
}
/// The last `n` parts of `word`, in source order.
pub(super) fn last_parts(word: &str, n: usize) -> Vec<String>
```

`Place` gets `next_c: Option<usize>`: the index in `rest` of the next `-c` part. `lead_args`, `copied_at` and `ARG_PROGRAMS` go away.

- [ ] **Step 1: Write the failing tests** in the test module of `command_match.rs` that has `strings` and `resolve_all_for_guard`

```rust
#[test]
fn the_last_entry_of_a_split_value_has_its_arguments() {
    let all = resolve_all("env -S '5 git push --force'");
    let last = all.last().unwrap();
    assert_eq!(last.program, "git");
    assert_eq!(last.args, strings(&["push", "--force"]));
}

#[test]
fn each_c_part_of_a_split_value_gives_its_payload() {
    // `--x` is unknown, so it can take the first `sh`. Then the second `sh`
    // runs the word after the value.
    let names = command_names("env -S '--x sh -p -c sh -c' 'rm x'");
    assert!(names.iter().any(|n| n == "rm"), "{names:?}");
}
```

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p paigasus-helikon-core --lib command_match`
Expected: the two new tests fail; all others pass. If one new test passes, stop and report it: the analysis of the current code is then wrong.

- [ ] **Step 3: Implement**
  - `last_parts` splits from the right at `[' ', '\t']`, skips empty parts and takes `n`. It is correct for a joined value too, because the value is a suffix of the word.
  - `read_parts` computes the next `-c` index (`is_c_word`) of each part in one pass from right to left, and gives it to `Place`.
  - `Walker::seen` has the key `(at, program, Option<usize>)`. The third item is the number of parts from the next `-c` part to the end, only for a program in `SHELLS` that is in a part. It is `None` for everything else.
  - `c_parts` holds the `-c` part. When that part is exactly `-c`, it also holds the part after it.
  - `resolve_readings`: a `full` reading takes `last_parts(texts[r.at], r.parts_after)` as its lead arguments. A later `rm`, `tee` or `dd` reading takes the same for `extra`. A shell reading that is not `full` uses `c_parts` in the place of the search in `lead_args`. Replace each `lead_args.is_empty()` test with `parts_after == 0`. All other rules stay.
  - Update the tests that read `lead_args`: use `parts_after` with the same limits.

- [ ] **Step 4: Add the linear test** in `wrapper_walk.rs`

```rust
#[test]
fn many_shells_in_a_split_value_stay_linear() {
    let value = "--x sh -c ".repeat(50_000);
    let w = run(&["env", "-S", value.as_str(), "rm x"]);
    let copied: usize = w.readings.iter().map(|r| r.c_parts.len()).sum();
    assert!(copied <= 4 * 50_000, "{copied}");
    assert!(w.readings.len() <= 4 * 50_000, "{}", w.readings.len());
}
```

- [ ] **Step 5: Run all core tests**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: PASS, and `no_match_of_today_is_lost` passes with no change to `EXPECTED`.

- [ ] **Step 6: Commit** `refactor(core): SMA-984 build the arguments of a split value after the walk`

---

### Task 2: Start a wrapper that is a part of a split value

**Files:** `wrapper_walk.rs`, `command_match.rs`, tests also in `permission.rs`.

**Interfaces:**
- Consumes: `Reading` of Task 1.
- Produces: `pub(crate) fn wrapper_name(word: &str) -> Option<&'static str>` in `command_match.rs` (`is_wrapper` calls it); `State { wrapper: usize, name: &'static str, kind, main, operand }`; `fn start(at: usize, name: &'static str, main: bool) -> State`.

- [ ] **Step 1: Write the failing tests**

In `wrapper_walk.rs`:

```rust
#[test]
fn a_wrapper_in_a_split_value() {
    let rows: &[(&[&str], &[&str])] = &[
        (&["env", "-S", "sudo rm x"], &["env", "sudo", "rm"]),
        (&["env", "-vS", "timeout 5 rm x"], &["env", "timeout", "rm"]),
        (&["env", "-Ssudo rm x"], &["env", "sudo", "rm"]),
        (&["env", "--split-string=sudo rm x"], &["env", "sudo", "rm"]),
        (&["env", "-S", "sudo -u", "root", "rm", "x"], &["sudo", "root", "rm"]),
        (&["env", "-S", "timeout", "5s", "rm", "x"], &["timeout", "5s", "rm"]),
        (&["env", "-S", "sudo echo", "echo"], &["sudo", "echo", "echo"]),
        (
            &["env", "-S", "sudo -u root timeout -k 3s 5m rm x"],
            &["env", "sudo", "timeout", "rm"],
        ),
    ];
    for (words, want) in rows {
        assert_eq!(progs(words), *want, "{words:?}");
    }
    for w in ["nice", "nohup", "stdbuf -oL", "env A=1", "command", "sudo -n", "doas", "timeout 5"] {
        let value = format!("{w} rm x");
        assert!(progs(&["env", "-S", &value]).contains(&"rm".to_string()), "{value}");
    }
}
```

In `command_match.rs`:

```rust
#[test]
fn a_wrapper_in_a_split_value_keeps_the_main_reading() {
    // Each expected program is the result at f3faa610.
    for (line, want) in [
        ("env -S 'sudo rm x'", "env"),
        ("env -S 'sudo echo' echo", "echo"),
        ("env -S 'sudo -u' root rm x", "root"),
    ] {
        assert_eq!(resolve_command(line).unwrap().program, want, "{line}");
    }
    let all = resolve_all("env -S 'sudo git push --force'");
    assert_eq!(all.last().unwrap().program, "git");
    assert_eq!(all.last().unwrap().args, strings(&["push", "--force"]));
}
```

In `permission.rs`, next to the existing guard and rule tests, with the existing helpers:
  - the guard matches: `env -S 'sudo rm -rf /'`, `env -vS 'timeout 5 rm -rf /'`, `env -S 'sudo rm -rf' /`, `env -S timeout 5s rm -rf /`, `env -S 'sudo tee /etc/passwd'`, `env -S 'nice dd of=/dev/sda'`, `env -S '--x nohup -u sh -u -c sh -c' 'A=1 rm -rf /'`, `env -S 'sudo\trm\t-rf\t/'` (real tabs), `bash -c "env -S 'sudo rm -rf /'"`, `true && env -S 'sudo rm -rf /'`, `env -S 'sudo tee' x > /etc/passwd`;
  - `DenyRule::bash_command("rm")` matches: `env -S 'sudo rm x'`, `env -S 'sudo sh -c' 'rm x'`, `env -S 'sudo -h sh -p -c sh -c' 'rm x'`, `env -S '-i' -S 'sudo rm' -rf /`, `env -S 'sudo -u' -S 'sudo rm' -rf /`;
  - `AllowRule::bash_command("echo")` does not match `env -S 'sudo echo' echo`; `AllowRule::bash_command("rm")` does not match `env -S 'sudo rm x'`.

- [ ] **Step 2: Run them and see the new behavior tests fail**

Run: `cargo test -p paigasus-helikon-core --lib`
Expected: `a_wrapper_in_a_split_value` and the guard and deny tests fail. The hidden payload line, the redirect line and the allow rows can pass already. They are regression checks.

- [ ] **Step 3: Implement** the spec sections "The state holds the name of its wrapper" and "A wrapper in a part". `push` merges by `name`. For a part, call the `program` closure as today and then push `start(place.at, name, false)`. Do not add to `removed`.

- [ ] **Step 4: Add the linear test** in `wrapper_walk.rs`

```rust
#[test]
fn many_wrappers_in_split_values_stay_linear() {
    let n = 100_000;
    let all = "sudo --x env --y timeout 5 nice --z nohup command doas stdbuf ";
    for value in ["sudo ".repeat(n), all.repeat(n / 10)] {
        let w = run(&["env", "-S", value.as_str(), "rm"]);
        assert!(w.readings.iter().any(|r| r.program == "rm"));
        assert!(w.readings.len() <= n, "{}", w.readings.len());
    }
    for value in ["sudo -u", "sudo rm -x"] {
        let mut words = vec!["env"];
        for _ in 0..n {
            words.extend(["-S", value]);
        }
        words.push("rm");
        let w = run(&words);
        assert!(w.readings.iter().any(|r| r.program == "rm"));
        assert!(w.readings.len() <= 6 * n, "{}", w.readings.len());
    }
}
```

- [ ] **Step 5: Run all core tests**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: PASS. If only the counts of `no_match_of_today_is_lost` changed, each count must be lower. Print the lines that moved, confirm that each one now keeps the program of today, then update `EXPECTED` and list some moved lines in the task report. A failure line or a higher count is a defect.

- [ ] **Step 6: Commit** `fix(core): SMA-984 read a wrapper inside an env -S value`

---

### Task 3: Read a nested `-S` again

**Files:** `wrapper_options.rs`, `wrapper_walk.rs`, tests also in `permission.rs`.

**Interfaces — Produces:** `OptionWord<'a>` with `joined: Option<&'a str>`; `parse_option<'a>(wrapper: &str, word: &'a str) -> OptionWord<'a>`.

- [ ] **Step 1: Write the failing tests** in `wrapper_walk.rs`

```rust
#[test]
fn a_nested_split_value_is_read_again() {
    let rows: &[&[&str]] = &[
        &["env", "-S", "-S -u x rm y"],
        &["env", "-S", "-S -C / rm y"],
        &["env", "-S", "env -S -u x rm y"],
        &["env", "-S", "-S-u x rm y"],
        &["env", "-S-S-Srm", "y"],
        &["env", "-S", "-Stimeout 5s rm y"],
        &["env", "-S", "-S timeout 5s rm y"],
        &["env", "-S", "-S -S-S -u x rm y"],
        &["env", "-S", "--split-string=--split-string=-u x rm y"],
        &["env", "-S", "--split-string= rm y"],
    ];
    for words in rows {
        assert!(progs(words).contains(&"rm".to_string()), "{words:?}");
    }
    // The readings of today stay.
    assert_eq!(progs(&["env", "-S", "-S -u x rm y"]), ["env", "-u", "x", "rm"]);
}

#[test]
fn a_chain_of_joined_split_options_stays_linear() {
    let n = 100_000;
    let chain = format!("{}rm", "-S".repeat(n));
    let after_operand = format!("A=1 {chain}");
    let many = format!("{}rm", "-Ssudo ".repeat(n));
    for value in [&chain, &after_operand, &many] {
        let w = run(&["env", "-S", value.as_str()]);
        assert!(w.readings.iter().any(|r| r.program == "rm"));
        let bytes: usize = w.readings.iter().map(|r| r.program.len()).sum();
        assert!(bytes <= 8 * value.len(), "{bytes}");
    }
}
```

In `permission.rs`: the guard matches `env -S '-S -u x rm -rf /'`, `env -S '-S -C / rm -rf /'`, `env -S '-S-u x rm -rf /'`, `env -S-S-Srm -rf /`, `env -S '-Stimeout 5s rm -rf /'` and `env -S '--split-string= rm -rf /'`. In `command_match.rs`: `resolve_command` gives `env` for the first line of this list.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p paigasus-helikon-core --lib`
Expected: the nested tests fail. The empty-value row can pass already.

- [ ] **Step 3: Implement**
  - Change `joined` to a borrowed value.
  - Separate form, in the `Kind::Value(after, ValueRole::Split)` arm for a part: do what the code does today, then also call `step` for the same `word` and `place`, with `State { main: false, operand: false, ..state.to(after) }`.
  - Joined form, for a part: do what the code does today, then peel the value in a loop, and call `step` once for the last value with `State { main: false, operand: false, ..state }`:

```rust
let mut value = joined;
while value.starts_with('-') {
    let option = parse_option(state.name, value);
    match (option.role, option.joined) {
        (ValueRole::Split, Some(inner)) => value = inner,
        _ => break,
    }
}
```

  - Skip the extra `step` when the value is empty.
  - `main: false` is necessary. Without it, two main states exist and `resolve_command` can change.

- [ ] **Step 4: Run all core tests**

Run: `cargo test -p paigasus-helikon-core --all-features`
Expected: PASS, with the rule of Task 2 Step 5 for the oracle counts.

- [ ] **Step 5: Commit** `fix(core): SMA-984 read a nested env -S value again`

---

### Task 4: Test generated values against the model of the real wrappers

**Files:** the oracle test module of `permission.rs`.

- [ ] **Step 1: Write the test** `each_program_in_a_split_value_is_found`. Generate each value of one to four parts from `["-S", "-Ssudo", "-u", "-c", "sudo", "nohup", "env", "timeout", "5", "sh", "rm"]`. Put each value in `env -S '<value>'<tail>` with each tail of: nothing, ` rm -rf /`, ` 'rm -rf /'`, ` root rm -rf /`. Build the argument vector for `real::runs` from the same words. For each line:
  - take the runs that the model reaches through wrappers only (`real::wrapper_runs`, which does not read the text of a shell). Each non-empty program `r[0]` is in `command_names(&line)`, and if `rm_rf_root(&r[0], &r[1..])` is true, `guard_matches(&line)` is true;
  - for a run whose program is a shell, build the plain line of the same words, without `env`. Each name in `command_names(&plain)` is in `command_names(&line)`, and if `guard_matches(&plain)` is true, `guard_matches(&line)` is true. So the test does not depend on how the parser reads shell options, which is a separate gap (`sh -c -u 'rm -rf /'` is missed without `env` too).
  - Collect the failures, assert that there are none, and assert the exact number of lines: (11 + 11² + 11³ + 11⁴) × 4 = 64 416.
- [ ] **Step 2: Prove that the test finds the defect.** Remove the push of Task 2 for a moment, run the test and see it fail, then restore the code. Confirm with `git diff` that only the test is new.
- [ ] **Step 3: Run it.** Expected: PASS. A failure is a missed program. Do not add an exception list. Report the line, and fix it if the cause is in the walk.
- [ ] **Step 4: Commit** `test(core): SMA-984 check env -S values against the real wrappers`

---

### Task 5: Tool lists and documentation

**Files:** `crates/paigasus-helikon-tools/tests/exec_backend.rs`, both `CHANGELOG.md` files, the book page, doc comments in `command_match.rs` and `wrapper_walk.rs`.

- [ ] **Step 1: Add rows** to `bash_lists_apply_to_wrappers`: `(None, &["rm"], "env -S 'sudo rm x'", Some("rm"))` and `(Some(&["env", "sudo"]), &[], "env -S 'sudo rm x'", Some("rm"))`. Run `cargo test -p paigasus-helikon-tools --test exec_backend`. Expected: PASS.
- [ ] **Step 2: Book page.** Replace the limit on `env -S` with: "**The value of `env -S` is split only at spaces and tabs.** The matcher does not read its quotes, escapes or variables, and it does not split at a newline. So the guard does not match `env -S 'sh -c "rm -rf /"'`. See SMA-999." Add to the examples of more than one possible program: "`env -S 'sudo rm x'` has the possible programs `env`, `sudo` and `rm`. The guard and the deny rules also read a wrapper or a second `-S` inside the value."
- [ ] **Step 3: Changelogs**, under `[Unreleased]` → `### Upgrade notes`. `core`: the guard and a deny rule now find the program after a wrapper or a nested `-S` in an `env -S` value; `resolve_all` and `command_names` give more entries for such a line; the arguments move, so in `env -S 'sudo git push --force'` the last entry is `git` with its arguments, and `sudo` has none. `tools`: a deny list `rm` now blocks `env -S 'sudo rm x'`, and an allow list `env`, `sudo` no longer permits it.
- [ ] **Step 4: Doc comments** of `resolve_all`, `Reading`, `Walker::add`, `add_value`, `push` and `State::wrapper` agree with the code.
- [ ] **Step 5: Check.** `npx markdownlint-cli2`, `mdbook build docs/book`, `bash scripts/check-book-sync.sh`. Expected: no finding.
- [ ] **Step 6: Commit** `docs(core): SMA-984 describe a wrapper inside an env -S value`

---

### Task 6: Compare with the parser of `f3faa610`, then run the gates

No commit, unless a defect is found.

- [ ] **Step 1:** In the session scratchpad, export `f3faa610` with `git archive` into a new directory. In the exported `crates/paigasus-helikon-core/Cargo.toml`, change `version` to `0.9.7`, because Cargo rejects two packages with the same name and version. Remove the `version` of `paigasus-helikon-core` from the exported root `Cargo.toml`. Do not change the repository. Make a scratch crate that depends on both versions of `paigasus-helikon-core` by path, with `package =` renames.
- [ ] **Step 2:** Generate lines `env -S '<1 to 5 parts>'<tail>` from `--x`, `-P`, `-u`, `-S`, `-Ssudo`, `-c`, `A=1`, `sudo`, `nohup`, `env`, `timeout`, `5`, `sh`, `rm`, with the tails of Task 4 and ` 'A=1 rm -rf /'`. Check for each line, with no exceptions:
  - the set of new `command_names` contains the set of old names;
  - each program in the old `resolve_all` is in the new one, so no allow list gets wider;
  - `resolve_command` is equal, program and arguments;
  - when the guard of the old version matches, the new one matches. Use the public permission API, because `guard_matches` is a test helper.
- [ ] **Step 3:** Record the number of lines and the result for the PR.
- [ ] **Step 4:** Run the gates in the worktree: `cargo fmt --all -- --check`; `cargo clippy --workspace --all-features --all-targets -- -D warnings`; `cargo test --workspace --all-features`; `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`. Expected: all pass.
