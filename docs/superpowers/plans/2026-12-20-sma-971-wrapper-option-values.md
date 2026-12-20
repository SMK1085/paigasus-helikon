# SMA-971 Wrapper Option Values Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The Bash rules and the command guard find the real program after each wrapper
option form. When a word is unclear, they get all possible programs.

**Architecture:** Two new child modules of `command_match`: `wrapper_options` (the option
tables and the parse of one option word) and `wrapper_walk` (the state walk that gives the
readings of one segment). `resolve_segment` turns the readings into `GuardCommand`s. The
callers (`permission.rs`, `bash.rs`) keep their logic. Only their tests change.

**Tech Stack:** Rust, edition and MSRV from the workspace (1.94). No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-20-sma-971-wrapper-option-values-design.md`.
Read it fully before each task. The tables and rules there are normative.

## Global Constraints

- Worktree root: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-971`.
  Use absolute paths under this root. Do not run git commands that move `HEAD` or change
  the branch (`checkout`, `switch`, `reset`, `rebase`, `merge`, `stash`).
- No public item is added, removed or changed in signature. `ResolvedCommand` keeps its
  fields. New items are `pub(super)` or `pub(crate)`.
- No new dependency.
- Each existing test keeps its expected values. If one fails, stop and report. Do not
  change it.
- Work must stay linear in the length of the command line. Each linear-time test uses
  100 000 repeats and must finish in a few seconds in a debug build.
- Every `tracing` macro needs a `target:` (none is expected here).
- Commit type `fix(core)` for code, `test(core)` or `test(tools)` for tests only,
  `docs(book)` and `docs(core)` for documentation. Commit message form:
  `<type>(<scope>): SMA-971 <lowercase message>`. End each message with
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Before each commit: `cargo fmt --all` and
  `cargo clippy -p paigasus-helikon-core --all-targets -- -D warnings`.
- `BashTool` tests use the mock backend in `crates/paigasus-helikon-tools/tests/exec_backend.rs`.
  No test starts a real process.
- Work synchronously in the foreground. Do not end a task while a cargo command still runs.
- All text for users (doc comments, mdBook, changelogs) uses ASD-STE100 Simplified
  Technical English: short sentences, active voice, no idiom.

## Review Focus

1. **A command that matches today must still match.** The oracle test of Task 4 is the
   main proof. The reviewer must read the exception list of that test line by line.
2. **Shortened long options**, such as `sudo --us root rm x` and `env --split='sh -c id' echo`.
   Task 1 tests the prefix rule. Task 4 tests the full lines.
3. **Empty quoted words in other places**, such as `echo x &>f '' # quiet` and
   `"" >/etc/passwd`. Task 1 tests them.
4. **Many readings in one segment, and nested shells**: the linear-time tests of Task 4.
5. **`bash -c` after an unclear word**, such as `sudo --x bash -c 'rm -rf /'` and
   `env --ignore-e -u A ... -- bash -c 'rm x'`. Task 4 tests that a deny rule for `rm`
   matches.

---

### Task 1: Keep empty quoted words, and add the option tables

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (`tokenize`, `resolve_segment`,
  `dash_command`, `looks_like_markup`, `text_before_enclosing_closer`, `mod` lines at the top)
- Create: `crates/paigasus-helikon-core/src/command_match/wrapper_options.rs`

**Interfaces:**
- Produces, in `wrapper_options.rs`:

```rust
/// What the next word is after one option word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Takes { No, Yes, Maybe }

/// What the value of the option means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ValueRole { Plain, Split, Argv0 }

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OptionWord {
    /// Whether the option takes the next word as its value.
    pub(super) takes_next: Takes,
    /// The joined value (`-uroot`, `--user=root`, `-S'sh -c id'`), if any.
    pub(super) joined: Option<String>,
    /// The meaning of the value: the joined one or the next word.
    pub(super) role: ValueRole,
    /// True for an action option and for an unknown option. The walk then adds
    /// a reading with the wrapper as the program.
    pub(super) wrapper_reading: bool,
}

/// Parse one word that starts with `-`, for the wrapper `wrapper`.
pub(super) fn parse_option(wrapper: &str, word: &str) -> OptionWord;

/// True if `word` is a `timeout` duration (see the spec).
pub(super) fn is_duration(word: &str) -> bool;
```

- Produces, in `command_match.rs`: `Word` keeps an empty word when the source had quotes.
  Add a field `quoted_empty: bool` only if you need it. Otherwise test `text.is_empty()`.

- [ ] **Step 1: Write the failing tests**

In `wrapper_options.rs`, `#[cfg(test)] mod tests`:

- `known_options_of_each_wrapper`: for each wrapper, each value letter in the separate form
  gives `Takes::Yes`, `joined: None`. Each flag gives `Takes::No` and `wrapper_reading: false`.
  Use the table of the spec, row by row.
- `joined_and_combined_forms`: `parse_option("sudo", "-uroot")` gives `Takes::No` and
  `joined: Some("root")`. `"-nu"` gives `Takes::Yes`. `"-nuroot"` gives `joined: Some("root")`.
  `"--user=root"` gives `Takes::No`, `joined: Some("root")`. `"-sp"` gives `Takes::Yes`.
  `parse_option("stdbuf", "-oL")` gives `joined: Some("L")`.
- `shortened_long_options`: `"--us"` for `sudo` is `--user` (`Takes::Yes`). `"--askp"` is a
  flag. `parse_option("env", "--split=sh -c id")` gives `role: ValueRole::Split` and
  `joined: Some("sh -c id")`. `"--kill"` for `timeout` is `--kill-after`. `"--p"` for `sudo`
  matches `--preserve-env`, `--preserve-groups` and `--prompt`, so it is unknown.
- `unknown_options`: `parse_option("sudo", "-h")`, `"-a"`, `"--x"` give `Takes::Maybe` and
  `wrapper_reading: true`. `"--x=1"` gives `Takes::No` and `wrapper_reading: true`.
  `"-Xu"` is unknown. `parse_option("doas", "-a")` and `parse_option("env", "-P")` are unknown.
- `action_and_command_values`: `sudo -e`, `--edit`, `--edi` give `wrapper_reading: true`,
  `Takes::No`. `sudo -R` gives `Takes::Yes`, `wrapper_reading: true`. `env -S`, `-vS`,
  `--split-string` give `Takes::Yes`, `role: Split`. `env -a`, `--argv0` give `role: Argv0`.
  `env -Secho` gives `joined: Some("echo")`, `role: Split`.
- `dash_and_double_dash_are_flags`: `"-"` and `"--"` give `Takes::No` for every wrapper.
  `parse_option("nice", "-10")` and `"--10"` give `Takes::No`, `wrapper_reading: false`.
- `durations`: `is_duration` is true for `5`, `5s`, `1.5m`, `.5`, `inf`, `1e1`, `2d`, and
  false for `0x10`, `$T`, `rm`, `s`, `''`.

In `command_match.rs` `resolve_tests`:

- `empty_words_do_not_change_the_result`: `programs("echo x &>f '' # quiet") == ["echo"]`,
  `resolve_command("'' rm x").unwrap().program == "rm"`, `resolve_command("rm '' x").unwrap().args == ["x"]`,
  and `resolve_all_for_guard("\"\" >/etc/passwd")` has one entry with an empty program.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-core --lib command_match`
Expected: compile error (missing module), then the empty-word test fails only where it
must. If it passes on today's code, keep it as a guard for Step 3.

- [ ] **Step 3: Implement**

- Add `mod wrapper_options;` at the top of `command_match.rs` (a file module next to
  `command_match.rs`, in `src/command_match/`).
- `parse_option`: exact long name, then a unique prefix of the long names of the table.
  For short options, read the letters left to right as the spec says.
- `is_duration`: strip one of `s m h d` at the end, then `rest.parse::<f64>().is_ok()`.
  The rest must not be empty. Reject a word that starts with `0x` or `0X`.
- `tokenize` keeps a word whose `text` is empty when `next > i`. `resolve_segment` drops empty
  words from the program and the arguments, and from the words before the first wrapper.
  `dash_command`, `looks_like_markup` and `text_before_enclosing_closer` skip empty words.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-core`
Expected: PASS, all old tests included.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-core/src/command_match.rs crates/paigasus-helikon-core/src/command_match/wrapper_options.rs
git commit -m "fix(core): SMA-971 add the wrapper option tables and keep empty quoted words"
```

### Task 2: The state walk

**Files:**
- Create: `crates/paigasus-helikon-core/src/command_match/wrapper_walk.rs`
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (`mod wrapper_walk;`)

**Interfaces:**
- Consumes: `parse_option`, `is_duration`, `Takes`, `ValueRole` (Task 1); `is_wrapper` and
  `is_env_assignment` (existing, in `command_match.rs`).
- Produces:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reading {
    /// Index of the word that gives the program: the program word, the wrapper,
    /// or the option or value word for `-S` and `-a`. Readings are unique by
    /// (at, program) and sorted by `at`.
    pub(super) at: usize,
    pub(super) program: String,
    /// Arguments that come before `words[args_from..]`: the other parts of a
    /// split `-S` value. Empty otherwise.
    pub(super) lead_args: Vec<String>,
    /// The first word index of the remaining arguments.
    pub(super) args_from: usize,
    /// True for the reading of the main state.
    pub(super) main: bool,
}

pub(super) struct Walk {
    pub(super) readings: Vec<Reading>,
    /// Word indices of the removed wrappers, in source order.
    pub(super) removed: Vec<usize>,
}

/// Walk `words` (texts, empty words included) from `first_wrapper`, the index of
/// the first wrapper. The words before it are assignments or empty.
pub(super) fn walk(words: &[&str], first_wrapper: usize) -> Walk;
```

- [ ] **Step 1: Write the failing tests**

In `wrapper_walk.rs`, a helper `progs(words: &[&str]) -> Vec<String>` that takes the words
(already unquoted; `""` is an empty word), finds the first wrapper, and returns the program
of each reading. The tests below write lines for reading; pass them as word slices.

- `rows_of_the_spec`: every row of the table "Programs after the change" in the spec gives
  exactly the listed programs, in that order. For `env -S 'sh -c id' echo`, the words are
  `["env", "-S", "sh -c id", "echo"]`; the walk gives `sh` and `echo`. (`id` comes from the `bash -c`
  rule in Task 3, not from the walk.)
- `known_value_options_give_only_rm`: for each wrapper and each value option, the line
  `<wrapper> <option> v rm x` (for `timeout`: `timeout <option> v 5 rm x`) gives `["rm"]`,
  except `sudo -R`, `env -S`, `env -a`, which also give their extra reading.
- `flags_give_only_rm`: the same for each flag, without `v`. Exception: `sudo -e` also gives `sudo`.
- `the_main_reading`: in `sudo --x rm y`, the reading for `rm` has `main: true`; `y` and
  `sudo` have `main: false`. In `sudo -u root rm x`, `rm` is main.
- `value_takes_a_dash_word_and_an_empty_word`: `sudo -p -u rm echo x` gives `["rm"]`.
  `sudo -p '' rm x` gives `["rm"]`.
- `a_number_adds_a_reading`: `nice 5 rm x` gives `["5", "rm"]`.
- `the_duration`: `timeout 5s rm x` gives `["rm"]`. `timeout $T rm x` gives `["$T", "rm"]`.
  `timeout -k 3s 5m rm x` gives `["rm"]`. `timeout 5` gives `["timeout"]`.
- `assignments`: `sudo FOO=1 -u root rm x` gives `["rm"]`. `env a-b=1 rm x` gives `["rm"]`.
  `sudo a.b=1 rm x` gives `["rm"]`. `sudo /x=1 rm` gives `["/x=1"]`.
- `nested_wrappers`: `sudo -u root timeout -k 3s 5m nice -n 5 rm x` gives `["rm"]`.
  `removed` holds the indices of `sudo`, `timeout` and `nice`.
- `askpass_then_a_value_option`: `sudo --askp -u root rm -rf /` gives `["rm"]`.
- `the_state_set_stays_small`: a walk over `sudo` followed by 100 000 repeats of `--x a `
  finishes, and gives 100 001 readings or fewer. (This also checks linear time.)

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-core --lib wrapper_walk`
Expected: FAIL (the module is empty).

- [ ] **Step 3: Implement `walk`**

Follow the state table of the spec exactly. A state is
`(active wrapper index, kind, main)` with kind `Normal`, `Duration`, `Value(after: Normal | Duration)`.
Merge equal `(wrapper, kind)` states. `main` is the OR of the merged states. An unknown option
without `=` forks: the flag branch keeps `main`, the value branch has `main: false`. A
`ValueRole::Split` value adds a reading: its first part (split at spaces and tabs, empty parts
dropped) is the program, the other parts are `lead_args`, and `args_from` is the index after
the value word. A `ValueRole::Argv0` value adds a reading with the value as the program and
`args_from` after the value word. If a value is joined, `at` is the option word. At the end of
the words, each live state adds its wrapper as a reading with `args_from = wrapper index + 1`.
Store the readings in a map from `(at, program)` so that each is added once, then sort by `at`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-core --lib wrapper_walk`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-core/src/command_match.rs crates/paigasus-helikon-core/src/command_match/wrapper_walk.rs
git commit -m "fix(core): SMA-971 walk the wrapper options with a set of states"
```

### Task 3: Use the readings in `resolve_segment`

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (`resolve_segment`,
  `resolve_joined`, `push_command`, `resolve_dash_parts`, `resolve_command`, the doc comments
  of `WRAPPERS`, `resolve_command`, `resolve_all`, `command_names`, `ResolvedCommand`)

**Interfaces:**
- Consumes: `walk`, `Reading`, `Walk` (Task 2).
- Produces: `fn resolve_segment(segment: &str) -> Vec<GuardCommand>` (was `Option`). Each
  entry is one reading, in source order. `resolve_command` returns the entry of the main
  reading, or the last entry. `#[cfg(test)] pub(crate) fn legacy_program(segment: &str) -> Option<(String, Vec<String>)>`:
  a copy of the wrapper loop of today (from `9105f4e4`) that returns the program and the
  arguments. Task 4 uses it.

- [ ] **Step 1: Write the failing tests**

In `resolve_tests`:

- `readings_of_the_public_result`: `programs(line)` for these lines:
  `timeout 5s rm -rf /` → `["rm"]`; `sudo --user root rm x` → `["rm"]`;
  `echo 'id' | sudo -sp echo` → `["echo", "sudo"]`; `sudo -e echo` → `["sudo", "echo"]`;
  `env -S 'sh -c id' echo` → `["sh", "id", "echo"]`; `env -a rm busybox -rf /` → `["rm", "busybox"]`;
  `sudo --x bash -c 'rm -rf /'` → contains `"rm"`.
- `arguments_follow_the_spec`: for `sudo --x a --x b rm -rf /`, the guard entry for `rm` has
  the arguments `-rf`, `/`. The main entry and the last entry have their full arguments. An
  entry for a shell has the arguments up to and including the value of its first `-c`.
- `command_names_has_each_removed_wrapper_once`: `command_names("sudo -u root timeout 5 rm x")`
  is `["sudo", "timeout", "rm"]`.
- `resolve_command_gives_the_main_reading`: `resolve_command("sudo --x rm y")` gives `rm`,
  `resolve_command("sudo -sp echo")` gives `sudo`.
- `ampersand_parts_with_more_readings`: `programs("sudo -h h &>f rm x")` contains `"sudo"`
  and `"rm"`.
- Linear time, with `resolve_all`, `command_names` and `resolve_all_for_guard`:
  `"sudo " + "--x a ".repeat(100_000) + "rm -rf /"`, `"sudo --x a ".repeat(100_000)`,
  `"nice " + "5 ".repeat(100_000)`, `"env --x " + "-u A ".repeat(100_000) + "-- rm -rf /"`,
  and `"sudo " + "--x bash -c 'rm x' ".repeat(100_000)`. Each must contain the last `rm`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-core --lib command_match`
Expected: FAIL on the new tests.

- [ ] **Step 3: Implement**

- Before the walk: copy today's wrapper loop into `legacy_program` (test only).
- `resolve_segment`: the code up to the first wrapper stays. With no wrapper, it returns the
  one entry of today, or none. With a wrapper, call `walk` and make one `GuardCommand` per
  reading.
- Arguments, per the spec section "Linear work": full arguments (`lead_args` + the non-empty
  words from `args_from`), the redirects and `enclosed_arg` go to the first reading for each of
  `rm`, `tee`, `dd`, to the main reading and to the last reading. A shell reading (`SHELLS`)
  gets only the `-c` word and its value. Find the next `-c` for each index with one
  right-to-left pass. A `-c` word is `-c` or starts with `-c` and is longer. All other readings
  get no arguments, no redirects and no `enclosed_arg`. `arg_candidates` follows the arguments.
- Removed wrappers: each index in `removed` goes to the first reading with a larger `at`.
  A wrapper index with no reading after it goes to no reading; its name is the program of an
  end reading in that case.
- `resolve_joined` keeps a `HashSet<String>` of the `bash -c` texts that it followed for the
  current segment. `push_command` takes this set and follows a text only once. Keep the
  depth limit.
- `resolve_dash_parts`, part 0: push each reading whose program is a wrapper.
- Update the doc comments named in the files list: a segment can give more than one entry,
  an entry can have no arguments and no redirects, and `resolve_command` gives the main reading.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-core`
Expected: PASS, all old tests included.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-core/src/command_match.rs
git commit -m "fix(core): SMA-971 give every possible program of a wrapper line"
```

### Task 4: Rules, guard and oracle tests in `core`

**Files:**
- Modify: `crates/paigasus-helikon-core/src/permission.rs` (`mod guard_tests` and `mod tests` only)

**Interfaces:**
- Consumes: `legacy_program` (Task 3), `command_names`, `GuardRule::destructive_defaults`,
  `DenyRule`, `AllowRule`.

- [ ] **Step 1: Write the tests**

- `wrapper_option_values_in_the_rules`: each row of "Which results change" in the spec, with
  `DenyRule::bash_command("rm")`, `AllowRule::bash_command("echo")` and the guard, exactly as
  the "After" column says.
- `guard_after_unclear_words`: the guard matches `timeout 5s rm -rf /`,
  `sudo --user root rm -rf /`, `env -vS rm -rf /`, `env --split-string rm -rf /`,
  `env -a rm busybox -rf /`, `(cd x; sudo --x rm -rf /)2>&1`,
  `env --ignore-e -u A -u B -u C -u D -u E -u F -u G -u H -- rm -rf /`,
  `sudo --x echo x | sudo --x tee /etc/passwd`, `sudo --x dd of=/etc/passwd`.
- `deny_after_unclear_words`: `DenyRule::bash_command("rm")` matches
  `env --ignore-e -u A -u B -u C -u D -u E -u F -u G -u H -- bash -c 'rm x'`,
  `sudo --x bash -c 'rm x'`, `timeout 5s rm x`, `sudo --user root rm x`, `env --split-string rm x`.
- `allow_after_unclear_words`: `AllowRule::bash_command("echo")` does not match
  `echo 'id' | sudo -sp echo`, `sudo -e echo`, `env -S 'sh -c id' echo`,
  `env --split='sh -c id' echo`, `sudo --edi env echo`, `sudo -R /x echo`. It matches
  `timeout 5s echo x`, `sudo --user root echo x`, `sudo -u root echo x`.
- `no_match_of_today_is_lost` (the oracle): generate every line `<w> <a> <b> <c> <d>` with `w`
  from the eight wrappers and `a`..`d` from this set: `-u`, `-uroot`, `-nu`, `--user`,
  `--user=r`, `--us`, `-sp`, `-x`, `--x`, `-h`, `-S`, `-a`, `-k`, `-n`, `5`, `5s`, `''`,
  `FOO=1`, `rm`, `-rf`, `/`, `bash`, `-c`, `'rm -rf /'`, `sudo`, `env`, and the empty
  string for a shorter line. For each line where `legacy_program` gives a program `p`:
  `command_names(line)` contains `p`; and if `p` is `rm` with recursive and force flags and a
  target `/` in the legacy arguments, the guard matches the line. Keep an explicit `EXCEPTIONS`
  list of lines where the program of today does not run. Each entry has a comment with the
  reason. Reduce the set only if the test needs more than 30 s in a debug build; say which
  words you removed in the commit message.

- [ ] **Step 2: Run the tests**

Run: `cargo test -p paigasus-helikon-core --lib permission`
Expected: PASS. A failure of the oracle is a bug in Tasks 1 to 3, or an exception. Add an
exception only when the shell (sudo 1.9, coreutils 9.x) does not run the program of today.
Report each exception that you add.

- [ ] **Step 3: Commit**

```bash
git add crates/paigasus-helikon-core/src/permission.rs
git commit -m "test(core): SMA-971 check the rules and the guard for wrapper option values"
```

### Task 5: `BashTool` tests

**Files:**
- Modify: `crates/paigasus-helikon-tools/tests/exec_backend.rs` (`bash_lists_apply_to_wrappers`)

- [ ] **Step 1: Add the rows**

Add these cases to the existing table (allow list, deny list, line, program named in the
denial or `None`):
`(None, &["rm"], "timeout 5s rm -rf /", Some("rm"))`,
`(None, &["rm"], "sudo --user root rm x", Some("rm"))`,
`(Some(&["echo"]), &[], "echo 'id' | sudo -sp echo", Some("sudo"))`,
`(Some(&["echo"]), &[], "timeout 5s echo x", None)`,
`(Some(&["env"]), &[], "env --split-string 'sh -c id'", Some("sh"))`,
`(Some(&["env"]), &[], "sudo -s --prom env", Some("sudo"))`.

- [ ] **Step 2: Run**

Run: `cargo test -p paigasus-helikon-tools --test exec_backend`
Expected: PASS. (Tasks 1 to 3 make them pass. If a named program differs, check the order of
the readings against the spec before you change the row.)

- [ ] **Step 3: Commit**

```bash
git add crates/paigasus-helikon-tools/tests/exec_backend.rs
git commit -m "test(tools): SMA-971 check the BashTool lists for wrapper option values"
```

### Task 6: Documentation and changelogs

**Files:**
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md` (step 3 of the matcher near
  line 146, the wrapper paragraph near line 152, the limits near line 338)
- Modify: `crates/paigasus-helikon-core/src/permission.rs` (doc comments of
  `DenyRule::bash_command`, `AllowRule::bash_command`)
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md`, `crates/paigasus-helikon-tools/CHANGELOG.md`
  (`### Upgrade notes` under `## [Unreleased]`)

- [ ] **Step 1: Write the text**

- mdBook step 3: the matcher reads the options of each wrapper. When a word can be an option
  value or the program, it gives both.
- mdBook, a new paragraph after the wrapper paragraph: a deny rule or the guard matches if one
  possible program matches; an allow rule matches only if all do. Give `timeout 5s rm -rf /`,
  `sudo -h host rm x` and `env -S 'sh -c id' echo` as examples.
- mdBook limits: replace the bullet "Some wrapper option values are read as the program" with
  bullets for: the escapes and variables of `env -S`; false deny matches after an unknown
  option (`sudo -h host rm`), and that a `BashTool` allow list then needs the wrapper; a
  reading can have no arguments in `resolve_all`. Add to the substitution bullet: an allow
  rule for `echo` allows `echo $(env)`, see SMA-977.
- Changelogs: the rows of "Which results change", the extra entries in `resolve_all`, that an
  entry can have no arguments or redirects, and that `resolve_command` gives the main reading.

- [ ] **Step 2: Verify**

Run:

```bash
mdbook build docs/book
bash scripts/check-book-sync.sh
npx markdownlint-cli2 docs/book/src/concepts/permissions-guardrails-hooks.md
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --no-deps
```

Expected: no error; markdownlint says `Linting: 1 file(s)` and `0 issues`. If `mdbook` is
not installed, report it and skip only that command.

- [ ] **Step 3: Commit**

```bash
git add docs/book/src/concepts/permissions-guardrails-hooks.md crates/paigasus-helikon-core/src/permission.rs crates/paigasus-helikon-core/CHANGELOG.md crates/paigasus-helikon-tools/CHANGELOG.md
git commit -m "docs(core): SMA-971 describe the readings of wrapper option values"
```

### Task 7: Full gate

- [ ] **Step 1: Run the CI gates that apply**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-core -p paigasus-helikon-tools --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
bash scripts/check-book-sync.sh
```

Expected: all pass. Report the output of any failure.
