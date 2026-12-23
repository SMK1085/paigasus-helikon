# Command Guard Gaps Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close the eight open gaps of the Bash guards, deny rules and allow rules in one PR.

**Architecture:** Deny rules and guards get additional readings of the same line (comments removed, exact `env -S` split, all shell command texts). The allow check gets new refusals in a separate module. A new default guard asks before `sudo` and its relatives, with its own reading mode.

**Tech Stack:** Rust 1.94, crates `paigasus-helikon-core` and `paigasus-helikon-tools`. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-22-sma-1005-command-guard-gaps-design.md`. Read the section that a task names. The lists of names and the tables are in the spec and are not repeated here. Copy them exactly.

## Global Constraints

- **No match is lost.** Each guard match and each deny match of `2e96b046` stays. A new reading is only added.
- **No allow rule gets wider.** Each line with the result `None` on `2e96b046` still gives `None`.
- The work stays linear in the length of the line, for a fixed nesting depth.
- `shell_c_payload`, `SHELLS`, `resolve_command` and `destructive_defaults()` keep their results.
- Core gets no new dependency. No hand bump of a version.
- New code goes into new submodules of `command_match`. Do not add large functions to `command_match.rs`.
- Only the tests that the spec lists under "Tests that now have another result" change. If another test fails, stop and report it. Do not edit it.
- A test must never start `sudo`, `doas`, `su`, `pkexec` or `run0`.
- Comments, rustdoc and documents use ASD-STE100 Simplified Technical English.
- Commit messages: `<type>(<scope>): SMA-### <message>`, scope from `.versionrc`, last line `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. Stage explicit paths. Never use `git add -A`.
- Run cargo in the foreground. Do not run a git command that moves `HEAD` or a branch.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-core -p paigasus-helikon-tools --all-features --all-targets -- -D warnings`.

Shorthand: `CORE` is `crates/paigasus-helikon-core`, `TOOLS` is `crates/paigasus-helikon-tools`.
"Run the core tests" means `cargo test -p paigasus-helikon-core --all-features`.

## Review Focus

1. A line that only mentions `sudo` (`echo "use sudo"`, `grep -r sudo .`, `git commit -m 'add sudo guard'`, `command -v sudo >/dev/null 2>&1 && echo yes`) must not trip the new guard. Test in Task 6.
2. Everyday `git` lines (`git commit -m "fix: a (b), c"`, `git log --oneline | head -5`, `git diff HEAD~1 -- src/a.rs`, `git push -u origin x`) must still match an allow rule on a host that is not Windows. Test in Task 8.
3. Text that is not ASCII, or that ends in the middle of a quote or an escape, must not panic: `env -S 'é\'`, `# é'`, `bash -c`, `bash -o`, `git -C`. Test in Tasks 2, 3, 4 and 8.
4. A line with a trailing comment that has a quoted word (`ls # 'fine'`) must still match an allow rule for `ls`. A comment with one quote (`ls # it's fine`) is `None` on the base commit and stays `None`. Test in Task 2.
5. The same payload two times (`bash -c 'rm x'; bash -c 'rm x'`) and a payload in a later segment must still give each program. Test in Task 2.

## File Structure

| File | Responsibility |
| -- | -- |
| `CORE/src/command_match.rs` | entry points, segment readings; gets small hooks only |
| `CORE/src/command_match/shell_options.rs` (new) | the command texts of a shell (spec 3) |
| `CORE/src/command_match/split_value.rs` (new) | the exact `env -S` splitter (spec 2) |
| `CORE/src/command_match/wrapper_walk.rs` | both splits in the walk |
| `CORE/src/command_match/privilege.rs` (new) | the reading of the privilege guard (spec 4) |
| `CORE/src/command_match/allow_rules.rs` (new) | rules 5a to 5e |
| `CORE/src/permission.rs`, `CORE/src/context.rs` | the new guard |
| `CORE/tests/command_match_baseline.rs` + `tests/fixtures/command_match_baseline.jsonl` (new) | baseline oracle |
| `CORE/tests/common/shell_run.rs` (new) | shell run helpers, moved from `allow_scan_differential.rs` |
| `CORE/tests/shell_option_differential.rs` (new) | spec 3 against real shells |
| `CORE/tests/cmd_exe_differential.rs` (new) | spec 5e against `cmd.exe`, Windows only |

---

### Task 1: Baseline oracle

Do this before each change to `CORE/src`. The matcher in the tree is still the one of `2e96b046`.

**Files:**
- Create: `CORE/tests/command_match_baseline.rs`, `CORE/tests/fixtures/command_match_baseline.jsonl`
- Modify: `.gitattributes`

**Interfaces:**
- Produces: the test `no_baseline_result_is_lost`. All later tasks must keep it green. No later task may write the fixture again.

- [ ] **Step 1: Write the test and the writer**

Fixture line: `{"line": "...", "names": ["..."], "allow_none": true, "guards": [true, false, false]}`. The first line of the file is `{"baseline": "2e96b046"}`. `names` is the sorted, unique result of `command_names`. `guards` has one item for each rule of `GuardRule::destructive_defaults()`, in order.

```rust
#[test]
fn no_baseline_result_is_lost() {
    // Read the fixture with include_str!. For each record:
    //   each item of `names` is in command_names(line)
    //   allow_none == true  =>  resolve_for_allow(line).is_none()
    //   guards[k] == true   =>  destructive_defaults()[k].matches("Bash", {"command": line})
    // Collect all failures, then assert that the list is empty.
    // Also assert: at least 3_000 records, at least 300 with each guard value true
    // for guards[0] and guards[1], at least 500 with allow_none == false.
}
```

The writer is an `#[ignore]` test `write_baseline`. Its doc comment says: "Run it only on a tree whose `src/` is equal to `2e96b046`." It makes:
- a fixed corpus: each string literal line in the tests of `command_match.rs`, `permission.rs` and `exec_backend.rs` that is a command (copy them into a `const CORPUS: &[&str]`), and each line in the spec;
- 3,000 generated lines with a fixed-seed xorshift generator, 1 to 8 tokens. Tokens: `rm`, `-rf`, `/`, `~`, `x`, `tee`, `/etc/passwd`, `dd`, `of=/etc/x`, `>`, `>>/etc/x`, `&>f`, `>.env`, `;`, `&&`, `|`, `&`, newline, `#`, `# it's`, `# "x`, `'`, `"`, `\`, `\` + newline, `sudo`, `env`, `-S`, `-S'rm -rf /'`, `'sh -c "rm -rf /"'`, `timeout`, `5`, `nice`, `--x`, `bash`, `sh`, `ksh`, `-c`, `-lc`, `-o`, `pipefail`, `'rm -rf /'`, `'echo x'`, `FOO=1`, `PATH=.`, `echo`, `git`, `find`, `$x`, `(`, `)`, `{`, `}`, `*`, `é`. Join the tokens with a space, but in one of five cases with nothing.

- [ ] **Step 2: Make the fixture**

Run: `git diff --quiet 2e96b046 -- crates/paigasus-helikon-core/src && cargo test -p paigasus-helikon-core --test command_match_baseline -- --ignored write_baseline`
Expected: exit code 0, and the fixture file exists.

- [ ] **Step 3: Pin the line ends**

Add to `.gitattributes`, before the `*.md` rule, with a one-line comment: `crates/paigasus-helikon-core/tests/fixtures/*.jsonl text eol=lf`

- [ ] **Step 4: Run the test**

Run: `cargo test -p paigasus-helikon-core --test command_match_baseline`
Expected: PASS. Then change one `names` item of one record by hand to `zzz`, run again, see the failure, and restore the file.

- [ ] **Step 5: Commit** — `test(core): SMA-1005 record the baseline results of the command matcher`

---

### Task 2: Comments (SMA-973)

Spec section 1.

**Files:**
- Modify: `CORE/src/command_match.rs` (`Comments`, `join_continued_lines`, `resolve_into`, `resolve_joined`)
- Test: the test modules in `command_match.rs` and `permission.rs`

**Interfaces:**
- Produces: `fn readings(command: &str) -> Vec<Cow<'_, str>>` in `command_match.rs`: the present `Read` text, then `Ignore`, then the text without comments. Equal texts are there once. The third text is there only when a removed comment has a `'` or a `"`. Tasks 6 and 7 use it.
- Produces: one `followed: HashSet<String>` for each call of `resolve_into`, shared by all readings and all segments.

- [ ] **Step 1: Write the failing tests**

```rust
// permission.rs
#[test]
fn a_quote_in_a_comment_does_not_hide_the_next_command() {
    for line in [
        "make # it's fine\nrm -rf /",
        "make # say \"x\nrm -rf /",
        "echo a # it's\necho b # it's\nrm -rf /",
        "bash -c 'make # say \"x\nrm -rf /'",
    ] {
        assert!(guard_matches(line), "guard: {line:?}");
        assert!(DenyRule::bash_command("rm").matches("Bash", &cmd(line)), "deny: {line:?}");
    }
    // A `#` that starts no comment still gives the later command.
    assert!(DenyRule::bash_command("rm").matches("Bash", &cmd("v=${l%% #*}; rm -rf build")));
}

// command_match.rs
#[test]
fn the_reading_without_comments_is_made_only_for_a_quote() {
    assert_eq!(readings("echo x # quiet\nls").len(), 1);
    assert_eq!(readings("echo x # it's\nls"), ["echo x # it's\nls", "echo x \nls"]);
    assert_eq!(readings("# é'"), ["# é'", ""]);
}

#[test]
fn an_equal_payload_in_two_segments_keeps_its_programs() {
    for line in ["bash -c 'rm x'; bash -c 'rm x'", "ls; bash -c 'rm x'; bash -c 'id'"] {
        assert!(command_names(line).iter().any(|n| n == "rm"), "{line}");
    }
}
```

Also assert `resolve_for_allow("ls # 'fine'").is_some()` and `resolve_for_allow("ls # it's fine").is_none()`, and add a row of 100,000 × `"# it's\n"` to `many_continuations_finish_in_linear_time`.

- [ ] **Step 2: Run them.** `cargo test -p paigasus-helikon-core --lib comment` — expected: FAIL (no function `readings`, and a guard miss).
- [ ] **Step 3: Implement.** Add `Comments::Remove`. It uses the same state machine: it removes the bytes from the `#` up to, and without, the newline. Report through a flag if a removed comment had a quote. `resolve_into` reads each item of `readings`.
- [ ] **Step 4: Run the core tests.** Expected: PASS, baseline oracle included.
- [ ] **Step 5: Commit** — `fix(core): SMA-973 read the commands after a comment that has a quote`

---

### Task 3: The command text of a shell (SMA-1005)

Spec section 3.

**Files:**
- Create: `CORE/src/command_match/shell_options.rs`, `CORE/tests/common/shell_run.rs`, `CORE/tests/shell_option_differential.rs`
- Modify: `CORE/src/command_match.rs` (`GuardCommand`, `push_command`, `resolve_readings`, rustdoc of `shell_c_payload` and `resolve_all`), `CORE/src/command_match/wrapper_walk.rs` (`Reading`, `Walker::add`, `read_parts`, `walk`), `CORE/tests/allow_scan_differential.rs` (use the moved helpers)

**Interfaces:**
- Produces, in `shell_options.rs`:

```rust
/// Shells whose command text the deny rules and guards follow, but
/// `shell_c_payload` does not.
pub(super) const MORE_SHELLS: &[&str] = &["ksh", "mksh", "ash", "rbash"];

/// True for a name in `SHELLS` or in `MORE_SHELLS`.
pub(super) fn is_followed_shell(name: &str) -> bool;

/// For each index of `words`: where the command text of a shell is, when its
/// options start at that index. One pass from right to left makes it.
pub(super) struct ShellTexts { /* one table for each way to skip values */ }

impl ShellTexts {
    /// `after` is the table of the words that follow `words`, when `words` are
    /// the parts of a split value.
    pub(super) fn new<S: AsRef<str>>(words: &[S], after: Option<&ShellTexts>) -> ShellTexts;

    /// The places of texts 1 and 2 for a shell `name` whose options start at
    /// `start`, each place once. Empty when no short cluster has a `c`.
    pub(super) fn places(&self, name: &str, start: usize) -> Vec<TextPlace>;
}

/// A command text: a part of the split value, or a word after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum TextPlace { Here(usize), After(usize) }
```

- Produces: `GuardCommand.shell_texts: Vec<String>` (texts 1 and 2). It is not in `command.args`, because the allow check reads those. `push_command` follows the `shell_c_payload` text first (text 3) and then each item of `shell_texts` that is not in `followed`.
- Produces, in `tests/common/shell_run.rs`: `Shell`, `find_on_path`, `is_executable`, `shells`, `run_path`, `run_line`, `Run`, `XorShift`, `KILL`, `TIMEOUT`, moved without a change of behaviour. `shells` also knows `ksh`. Both test files include it with `#[path = "common/shell_run.rs"] mod shell_run;`.

How the table works: for each index `i`, the next option index is `i + 1 +` the number of values that word `i` takes. The entry at `i` has "a cluster had a `c`" and the index of the first word that is not an option. There are four tables: skip all values; do not skip for `O`; do not skip for an `o` with letters after it; both. `bash` and `rbash` use tables 1 and 3. The other shells use all four.

- [ ] **Step 1: Write the failing unit tests** in `shell_options.rs`:

```rust
#[test]
fn the_command_text_follows_the_options() {
    // (words after the shell name, shell, expected texts)
    let rows: &[(&[&str], &str, &[&str])] = &[
        (&["-c", "T"], "bash", &["T"]),
        (&["-lc", "T"], "bash", &["T"]),
        (&["-c", "-u", "T"], "sh", &["T"]),
        (&["+c", "T"], "bash", &["T"]),
        (&["-c", "-", "T"], "bash", &["T"]),
        (&["-c", "--", "T"], "bash", &["T"]),
        (&["-co", "noglob", "T"], "bash", &["T"]),
        (&["-oc", "noglob", "T"], "bash", &["T", "noglob"]),
        (&["-o", "pipefail", "-c", "T"], "bash", &["T"]),
        (&["-O", "extglob", "-c", "T"], "bash", &["T"]),
        (&["-O", "-c", "T"], "zsh", &["T"]),
        (&["-onoglob", "-c", "T"], "zsh", &["T"]),
        (&["--rcfile", "f", "-c", "T"], "bash", &["T"]),
        (&["-rcfile", "f", "-c", "T"], "bash", &["T"]),
        (&["-init-file", "f", "-c", "T"], "bash", &["T"]),
        (&["-norc", "-posix", "-c", "T"], "bash", &["T"]),
        (&["--emulate", "sh", "-c", "T"], "zsh", &["T"]),
        (&["install.sh"], "bash", &[]),
        (&["-norc", "install.sh"], "bash", &[]),
        (&["-c"], "bash", &[]),
        (&["-o"], "bash", &[]),
        (&["-c", ""], "bash", &[]),
    ];
    // For each row, the texts at the places of `ShellTexts::new(words, None).places(shell, 0)`,
    // without an empty text, are equal to the expected texts as a set.
}
```

- [ ] **Step 2: Write the failing rule tests** in `permission.rs`, `each_shell_option_form_is_read`: the guard and `DenyRule::bash_command("rm")` match `<form>` for `bash -lc 'rm -rf /'`, `sh -c -u 'rm -rf /'`, `bash +c 'rm -rf /'`, `bash -co noglob 'rm -rf /'`, `bash -c - 'rm -rf /'`, `ksh -c 'rm -rf /'`, `ash -ec 'rm -rf /'`, `sudo bash -lc 'rm -rf /'`, `sudo --x bash -lc 'rm -rf /'`, `env -S 'bash -l' -c 'rm -rf /'`, `env -S 'bash -co' noglob 'rm -rf /'`. In `exec_backend.rs`, assert that the allow list `["bash", "echo"]` still permits `bash -o pipefail -c 'echo x'` and `bash -O extglob -c 'echo x'`. In `command_match.rs`, assert that `resolve_for_allow` still gives `None` for `bash -c -e 'touch c'`, `bash -lc 'echo x'` and `bash +c 'echo x'`.
- [ ] **Step 3: Run them.** `cargo test -p paigasus-helikon-core --lib shell_option` — expected: FAIL.
- [ ] **Step 4: Implement `shell_options.rs`, then connect it.** The `walk` gets the table of the words. `read_parts` makes a table of the parts, with the words after the value as `after`. A segment copies the text of each place one time only, for the first shell that reads it, as `last_c` does today.
- [ ] **Step 5: Add linear-time rows** to `many_unclear_wrapper_words_finish_in_linear_time`: `"--x bash -o "` × 100,000 + `-lc 'rm -rf /'` after `sudo`; `bash ` + `"-o a "` × 100,000 + `-c 'rm x'`; `env -S '` + `"--x bash -o "` × 100,000 + `-lc rm'`. Each new row finishes in less than 5 s in a debug build.
- [ ] **Step 6: Write the differential test** `shell_options_match_real_shells` in `shell_option_differential.rs` (`#![cfg(unix)]`). For each shell in `bash`, `dash`, `zsh`, `ksh` that the host has, make 400 lines with a fixed seed: the shell name, 0 to 4 option words, then `'touch c'`. Option words: `-c`, `+c`, `-e`, `-u`, `-ec`, `-lc`, `-co noglob`, `-oc noglob`, `-o noglob`, `+o noglob`, `-onoglob`, `-`, `--`, and for bash also `-O extglob`, `--norc`, `-norc`, `-posix`, `--rcfile f`, `-rcfile f`. Run each line with `run_line` in `dash`, else `bash`. When a canary exists, `command_names(line)` must have `touch`. Assert that at least 100 lines for each shell made a canary.
- [ ] **Step 7: Run the core tests and `cargo test -p paigasus-helikon-tools --test exec_backend`.** Expected: PASS. The counts of the two generated tests in `permission.rs` can change. Review the moved lines, update the counts, and write the reason in the commit message.
- [ ] **Step 8: Update the rustdoc** of `shell_c_payload` (one sentence: a line can have more command texts, and `resolve_all` follows them all) and of `resolve_all` (the new shells).
- [ ] **Step 9: Commit** — `fix(core): SMA-1005 read each form of the shell command option`

---

### Task 4: The exact `env -S` splitter (SMA-999, part 1)

Spec section 2, the table.

**Files:**
- Create: `CORE/src/command_match/split_value.rs`

**Interfaces:**
- Produces: `pub(super) fn split_exact(value: &str) -> Vec<String>`. For an error, it gives the parts that are complete at that point, and the current part if it is not empty. An empty quoted word gives an empty part. Task 5 uses it.

- [ ] **Step 1: Write the failing table test**

```rust
#[test]
fn rows_of_the_spec() {
    let rows: &[(&str, &[&str])] = &[
        ("rm -rf /", &["rm", "-rf", "/"]),
        ("rm\n-rf\u{b}/\u{c}a\rb\tc", &["rm", "-rf", "/", "a", "b", "c"]),
        (r#"sh -c "rm -rf /""#, &["sh", "-c", "rm -rf /"]),
        (r#"a"b c"'d e'f "" x"#, &["ab cd ef", "", "x"]),
        (r"rm\_-rf\_/", &["rm", "-rf", "/"]),
        (r#""a\_b""#, &["a b"]),
        (r"a\nb\tc", &["a\nb\tc"]),
        (r#"\#a \$b \"c \'d \\e"#, &["#a", "$b", "\"c", "'d", r"\e"]),
        (r"a b\c d", &["a", "b"]),
        ("a #b c", &["a"]),
        ("a b#c", &["a", "b#c"]),
        ("${P} \"x${Q}\"", &["${P}", "x${Q}"]),
        (r"'a\'b\\c\nd'", &[r"a'b\c\nd"]),
        (r"a\ b", &["a b"]),
        (r"é\", &["é"]),
        ("a 'b", &["a", "b"]),
        ("", &[]),
    ];
    for (value, parts) in rows {
        assert_eq!(split_exact(value), *parts, "{value:?}");
    }
}
```

- [ ] **Step 2: Run it.** `cargo test -p paigasus-helikon-core --lib split_value` — expected: FAIL.
- [ ] **Step 3: Implement `split_exact`** as one loop over `char_indices`, with the states "outside", "single" and "double".
- [ ] **Step 4: Write the differential test** `split_exact_matches_env` (`#[cfg(unix)]`, same module). Write a script `p.sh` in a temporary directory: `for a in "$@"; do printf '%s\0' "$a"; done`. For 1,000 values with a fixed seed (1 to 8 tokens of `a`, `-S`, space, tab, newline, `'`, `"`, `\_`, `\n`, `\t`, `\c`, `\#`, `\$`, `\"`, `\'`, `\\`, `#`, `é`), run `env -S "/bin/sh <dir>/p.sh <value>"` through `Command` with no shell. When the exit code is 0, the arguments must be equal to `split_exact(value)`. Skip the test when `env -S 'true'` fails. Assert that at least 300 values had the exit code 0.
- [ ] **Step 5: Run both.** Expected: PASS on macOS. Run it also with GNU `env`: `docker run --rm -v "$PWD":/w -w /w -e CARGO_TARGET_DIR=/tmp/t rust:1.94-slim cargo test -p paigasus-helikon-core --lib split_value`. Expected: PASS. If docker is not available, say so in the report. The Linux CI job runs the test.
- [ ] **Step 6: Commit** — `feat(core): SMA-999 add an exact splitter for the value of env -S`. Until Task 5 uses it, mark the function `#[cfg_attr(not(test), expect(dead_code))]`.

---

### Task 5: Both splits in the walk (SMA-999, part 2)

Spec section 2, the text after the table, and the last item of section 3.

**Files:**
- Modify: `CORE/src/command_match/wrapper_walk.rs`, `CORE/src/command_match.rs` (`resolve_readings`), `CORE/src/permission.rs` (tests)

**Interfaces:**
- Consumes: `split_exact`, `ShellTexts`.
- Produces: `Reading` tells which split made it: `split: Split`, with `enum Split { None, Blanks, Exact }`. `Reading` gives its parts through one method, `fn parts(&self, word: &str) -> Vec<String>`, which replaces the calls of `last_parts` in `resolve_readings`.

Rules for the walk:
- `read_parts` reads the value with the present split and then, when the parts differ, with `split_exact`. The states of the exact reading have `main: false`, so the result of `resolve_command` does not change.
- An exact part of a nested `-S` that has a space, tab, newline, quote or `\` is split again with `split_exact`, up to `MAX_REENTRY_DEPTH` times. Below that, it is one part. The parts of a nested value come before the rest of the outer value.
- The arguments of a reading are its nested parts, then the rest of each outer value, then the words. A shared, reference-counted tail keeps this linear.
- The full arguments go to the first `rm`, `tee` and `dd` of each split, and to the last reading of each split. A later reading of the same name gives only the parts of its own value to `extra_candidates`.
- Change the comment that says "a part has no space or tab". It is true only for the present split.

- [ ] **Step 1: Write the failing tests** in `permission.rs`. Replace `guard_does_not_read_a_quoted_payload_in_a_split_value` with:

```rust
#[test]
fn guard_and_deny_read_the_exact_split_value() {
    for line in [
        "env -S 'sh -c \"rm -rf /\"'",
        "env -S 'rm\n-rf /'",
        r"env -S 'rm\_-rf\_/'",
        "env -S '\"rm\" -rf /'",
        "env '-Ssh -c \"rm -rf /\"'",
        "env --split-string='sh -c \"rm -rf /\"'",
        "env -S \"-S 'rm -rf /'\"",
        "env -S \"-a x -S 'sudo rm -rf /'\"",
        "env -S 'bash -lc \"rm -rf /\"'",
        "env -S '-a rm' -S '\"rm\" -rf /'",
        "env -S '\"rm\"' -rf /",
    ] {
        assert!(guard_matches(line), "guard: {line:?}");
        assert!(DenyRule::bash_command("rm").matches("Bash", &cmd(line)), "deny: {line:?}");
    }
    assert!(guard_matches("env -S '\"tee\" /etc/passwd'"));
    // A named limit: the variable stays as text.
    assert!(!DenyRule::bash_command("rm").matches("Bash", &cmd("env -S '${P} x'")));
}
```

In `wrapper_walk.rs`: `equal_splits_give_one_set_of_readings` — for `env -S 'sudo rm x'`, the readings are equal to the readings of the present test rows.

- [ ] **Step 2: Run them.** `cargo test -p paigasus-helikon-core --lib split_value` — expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Add linear-time tests** `many_exact_split_values_stay_linear`, in the form of `many_later_split_values_stay_linear`, with a limit on the total number of candidates of `12 * n`: `env ` + `"-S '\"rm\" -x' "` × 100,000; one value with `-a \"rm\" ` × 100,000; one value with `-S 'rm -x' ` × 100,000 in double quotes; and 50 nested levels of `-S`, which must end and not use the stack without a limit.
- [ ] **Step 5: Make `each_program_in_a_split_value_is_found` strict.** Add to `mod real` a model `shell_runs(words: &[String]) -> Option<String>`. It gives the command text of a shell, with the rules of spec section 3, for the parts `-S`, `-u`, `-c`, `5` and the other `SPLIT_PARTS`. It must not call a function of `command_match`. For each shell run, each word that the model finds as the program of the command text must be in `command_names` of the whole line. Keep the guard check: when the model finds `rm -rf /` in the text, the guard matches the line.
- [ ] **Step 6: Run the core tests.** Expected: PASS after you review and update the generated counts. For each count that changes, print the first 20 moved lines, check them, and write the reason in the commit message. The baseline oracle must pass without a change.
- [ ] **Step 7: Commit** — `fix(core): SMA-999 read the quotes and escapes in the value of env -S`

---

### Task 6: The privilege guard (SMA-998)

Spec section 4.

**Files:**
- Create: `CORE/src/command_match/privilege.rs`
- Modify: `CORE/src/command_match.rs`, `CORE/src/command_match/wrapper_walk.rs` (the mode), `CORE/src/permission.rs` (`GuardMatcher`, `GuardRule`), `CORE/src/context.rs:556` and `:728-755`, `CORE/src/tool.rs:156` (comment)
- Test: the test modules, and `CORE/tests/subagent_propagation.rs`

**Interfaces:**
- Consumes: `readings`, `shell_texts`.
- Produces: `pub fn privilege_escalation_defaults() -> Vec<GuardRule>` on `GuardRule`; `pub(crate) fn runs_privilege_escalation(command: &str) -> bool` in `privilege.rs`.
- Produces: `enum Names { Exact, Base }`, a parameter of the private resolve functions and of `walk`. With `Base`, a wrapper or a shell also matches by base name, without case. All present callers use `Exact`, so their results do not change.

Rules of the reading: for each text of `readings`, each segment and each dash part, first remove, again and again, a leading `(`, and a leading unquoted word of the spec list. If the next word is `command` and one of its option words has a `v` or a `V`, the segment gives nothing. Else resolve the rest with `Names::Base`. Follow the shell texts in the same way, up to `MAX_REENTRY_DEPTH`. Compare the base name of each program and wrapper, in lower case and without a trailing `)`, with the five names.

- [ ] **Step 1: Write the failing tests** in `permission.rs`

```rust
#[test]
fn the_privilege_guard_reads_each_form() {
    let guard = GuardRule::privilege_escalation_defaults();
    assert_eq!(guard.len(), 1);
    assert_eq!(guard[0].action(), &GuardAction::Ask {
        prompt: "privilege escalation: the command runs sudo, doas, su, pkexec or run0".to_owned(),
    });
    let hit = |line: &str| guard[0].matches("Bash", &cmd(line));
    for line in [
        "sudo", "sudo -s", "sudo rm x", "doas id", "su -", "pkexec id", "run0 id", "SUDO id",
        "timeout 5 sudo id", "bash -lc 'sudo id'", "/usr/bin/sudo id", "ls; sudo id",
        "echo x | sudo tee f", "(sudo id)", "(sudo)", "{ sudo id; }", "! sudo id",
        "time sudo id", "exec sudo id", "if true; then sudo id; fi",
        "if ! sudo -n true; then echo x; fi", "while sudo id; do :; done",
        "/bin/bash -c 'sudo id'", "/usr/bin/env sudo id", "timeout 5 /bin/bash -c 'sudo id'",
        "env -S '/bin/sh -c \"sudo id\"'", "make # it's\nsudo id", "FOO=1 sudo id",
        "sudo command -v x",
    ] {
        assert!(hit(line), "{line:?}");
    }
    for line in [
        "echo \"use sudo\"", "grep -r sudo .", "git commit -m 'add sudo guard'",
        "command -v sudo", "command -V sudo", "command -pv sudo",
        "command -v sudo >/dev/null 2>&1 && echo yes", "if command -v sudo; then echo x; fi",
        "command -v sudo &>/dev/null", "man sudo", "ls /usr/bin/sudo", "sudoku", "",
        // Named limits.
        "echo $(sudo id)", "time -p sudo id", "f() { sudo id; }",
    ] {
        assert!(!hit(line), "{line:?}");
    }
    assert!(!guard[0].matches("Write", &serde_json::json!({ "path": "sudo" })));
}
```

If `GuardAction` has no `PartialEq`, use `matches!` with a compare of the prompt.

- [ ] **Step 2: Write the failing context tests** in `context.rs`, in the form of the guard tests near line 1200. In `Bypass` with no handler, `sudo id` gives `Deny`, and the reason contains `guarded command requires approval: privilege escalation`. With an approving handler it gives `Allow`. `sudo rm -rf /` calls the handler two times, first for the destructive guard. After `without_default_guards()`, `sudo id` in `Bypass` gives `Allow`. After `.without_default_guards().with_guard_rules(GuardRule::destructive_defaults())`, `sudo id` gives `Allow` and `rm -rf /` gives `Deny`. Check the first and the fourth result also through `handoff_child()`, `subagent_child()` and `to_tool_context`, and through `agent_as_tool` in `subagent_propagation.rs`.
- [ ] **Step 3: Run them.** `cargo test -p paigasus-helikon-core --lib privilege` — expected: FAIL.
- [ ] **Step 4: Implement.** In `context.rs`, the built-in list is `destructive_defaults()` and then `privilege_escalation_defaults()`. Change the denial text to `guarded command requires approval: {prompt}`. Update the rustdoc of `without_default_guards`, `with_guard_rules` (it replaces the list) and `GuardRule`. Show the opt-out line of the spec in the rustdoc of the new function.
- [ ] **Step 5: Add a linear-time row:** `"( "` × 100,000 + `sudo id`, and `"! "` × 100,000 + `sudo id`.
- [ ] **Step 6: Run** the core tests, `cargo test -p paigasus-helikon-tools --all-features` and `cargo test -p paigasus-helikon-runtime-temporal --lib`. Expected: PASS. A test in another crate that runs `sudo` through a `RunContext` is not on the spec list. If one fails, report it.
- [ ] **Step 7: Commit** — `feat(core): SMA-998 add a default guard for privilege escalation`

---

### Task 7: Variable assignments under an allow rule (SMA-1002)

Spec section 5, "Readings", and 5a.

**Files:**
- Create: `CORE/src/command_match/allow_rules.rs`
- Modify: `CORE/src/command_match.rs` (`resolve_for_allow_at`, `resolve_readings`, `GuardCommand`), `CORE/src/command_match/wrapper_walk.rs` (`Walk`), `CORE/tests/allow_scan_differential.rs`
- Test: the changed rows in `permission.rs` and `TOOLS/tests/exec_backend.rs`

**Interfaces:**
- Consumes: `readings`.
- Produces:

```rust
/// One segment, or one dash part, of one reading of the text.
pub(super) struct SegmentReading<'t> {
    /// The source text.
    pub(super) text: &'t str,
    /// The words without quotes. Empty words stay. Redirect targets are not there.
    pub(super) words: Vec<String>,
    /// The assignment words before the program, also after a wrapper.
    pub(super) assignments: Vec<String>,
    pub(super) entries: Vec<GuardCommand>,
}
/// Each segment and each dash part of each reading. In `command_match.rs`.
fn segment_readings(command: &str, visit: &mut dyn FnMut(&SegmentReading<'_>));

// allow_rules.rs
/// True when a rule of the allow check refuses `text`.
pub(super) fn refuses(text: &str) -> bool;
```

- Produces: `GuardCommand.word: Option<usize>`, the index in `words` of the program. `None` when the program is a part of a word. Task 8 uses it.
- Produces: `Walk.assignments: Vec<usize>`, the word indices that `step` reads as an assignment.

- [ ] **Step 1: Write the failing tests** in `allow_rules.rs`

```rust
#[test]
fn an_assignment_must_be_on_the_safe_list() {
    let some = |l: &str| crate::command_match::resolve_for_allow(l).is_some();
    for line in [
        "PATH=. ls", "GIT_SSH_COMMAND=x git fetch", "LD_PRELOAD=./x.so ls", "HOME=.; git status",
        "FOO=1 make", "X=1", "echo a; FOO=1", "sudo PATH=. ls", "sudo -u root PATH=. ls",
        "TZ=UTC PATH=. ls", "bash -c 'PATH=. ls'", "ls &>f PATH=. ls", "ls # 'a\nPATH=. ls # '",
        "PA\\\nTH=. ls", "LANG=./x ls", "LC_ALL=$x ls", "LANG=~/x ls", "ls | PATH=. ls",
    ] {
        assert!(!some(line), "{line:?}");
    }
    for line in [
        "TZ=UTC date", "LANG=C sort f", "LC_ALL=en_US.UTF-8 ls", "CI=1 make", "RUST_LOG=debug ls",
        "TZ=UTC", "make CC=gcc", "dd if=x", "echo a=b", "echo PATH=.",
    ] {
        assert!(some(line), "{line:?}");
    }
}
```

These lines have no quote and no `\` in the second list, so Task 10 does not change it on Windows, but the lines with an assignment word get a "not Windows" condition there.

- [ ] **Step 2: Change the rows on purpose.** `permission.rs`: `FOO=1 echo x` moves to the refused list, and `echo a; FOO=1` becomes `!matches`. `exec_backend.rs`: the row `echo ok; FOO=1` is now a denial with the reason "the allow list cannot check". The table of `bash_lists_apply_to_wrappers` names a program in the denial, so put this row in `bash_allow_list_refuses_an_unread_form`. Add `TZ=UTC echo x` as a permitted row.
- [ ] **Step 3: Run them.** Expected: FAIL.
- [ ] **Step 4: Implement**, and call `allow_rules::refuses` at the start of `resolve_for_allow_at`, so that it also runs for each payload.
- [ ] **Step 5: Add seeded lines** to `SEEDED`. `L` is `printf '#!/bin/sh\n/usr/bin/touch c' > ls; chmod +x ls; `. Lines: `L` + `PATH=.:$PATH ls`; `L` + `PATH=.:$PATH; ls`; `L` + `ls &>f PATH=.:$PATH ls`; `L` + `ls # 'a⏎PATH=.:$PATH ls # '`; `L` + `bash -c 'PATH=.:$PATH ls'`. Put `Needs::Shell("dash")` on the `&>` line. Add `Needs::Program(&'static str)`, which is met when `find_on_path` finds the program, and add `GIT_SSH_COMMAND='touch c;:' git ls-remote ssh://h/x` with `Needs::Program("git")`.
- [ ] **Step 6: Run the core tests and `cargo test -p paigasus-helikon-tools --test exec_backend`.** Expected: PASS.
- [ ] **Step 7: Commit** — `fix(core): SMA-1002 refuse an unsafe variable assignment under an allow rule`

---

### Task 8: Programs that run a command from their arguments (SMA-1004)

Spec section 5, "Can make an option", and 5b.

**Files:**
- Modify: `CORE/src/command_match/allow_rules.rs`, `CORE/tests/allow_scan_differential.rs`

**Interfaces:**
- Consumes: `SegmentReading`, `GuardCommand.word`.
- Produces: `fn can_make_an_option(segment: &str) -> bool` and `fn base_name(program: &str) -> &str`, both private to `allow_rules`. Tasks 9 and 10 use `base_name`.

- [ ] **Step 1: Write the failing tests** in `allow_rules.rs`

```rust
#[test]
fn a_program_that_runs_its_arguments_is_refused() {
    for line in [
        "xargs touch c", "echo c | xargs touch", "/usr/bin/xargs touch c", "sudo xargs touch c",
        "busybox sh -c x", "ksh -c x", "su -c x", "ssh h x", "watch ls", "tmux new x",
        "find . -exec touch c ;", "find . -execdir touch c ;", "find . -ok touch c ;",
        "find . '-ex'ec touch c ;", "find . -ex\\\nec touch c ;", "find . \"${TZ}ec\" touch c ;",
        "find . $x", "find . {-exec,touch,c}", "fd -x touch c", "fd . -Hx touch", "fd --exec-batch x",
        "git -c core.pager=x log", "git --config-env=a=b log", "git --exec-path=. log",
        "git -C . bisect run x", "git config x y", "git submodule foreach x", "git archive x", "git xyz",
        "git grep -nOx y", "git grep --open y", "git clone -qu x r", "git clone --upl=x r",
        "git clone --template=x r", "git rebase -fx x", "git rebase --exec x",
        "git push --exec=x", "git ls-remote -o -- --upload-pack=x .", "git \"$TZ\" status",
        "git add *.rs", "git status {x{y}z,-c}", "timeout 5 git -c a=b log", "/usr/bin/git -c a=b log",
        "git -C", "git status &>f git -c a=b log",
    ] {
        assert!(!some(line), "{line:?}");
    }
}

#[test]
fn a_plain_line_of_these_programs_still_matches() {
    for line in [
        "find . -name '*.rs'", "find . -type f", "fd rs src", "git", "git --version", "git status",
        "git -C sub status", "git --no-pager log --oneline", "git commit -m \"fix: a (b), c\"",
        "git log --oneline | head -5", "git diff HEAD~1 -- src/a.rs", "git push -u origin x",
        "git stash drop stash@{0}", "[ -d .git ] && git status", "git status && ls *.rs",
        "git commit --amend --no-edit", "git checkout -b x", "timeout 5 git status",
        "git clone https://h/r", "git rebase main", "git grep -n x",
    ] {
        assert!(some(line), "{line:?}");
    }
}
```

`some` is the closure of Task 7 as a module function. If a line of the second list gives `None` on `2e96b046` (check with the baseline fixture or the old rules), remove it from the list and say so in the report.

- [ ] **Step 2: Run them.** Expected: FAIL.
- [ ] **Step 3: Implement.** Use the program lists and the `git` lists of spec 5b exactly. Compare by base name. For `find`, `fd` and `git`, read `words[word + 1..]`. When `word` is `None`, refuse. For `git`, a missing value of a global option is a hit.
- [ ] **Step 4: Add seeded lines** with `Needs::Program` where a host can lack the program: `echo c | xargs touch`; `find . -maxdepth 0 -exec touch c ';'`; `TZ=-ex; find . -maxdepth 0 "${TZ}ec" touch c ';'`; `git -c alias.x='!touch c' x`; `git init -q .; echo x > f; git add f; git grep -n '-Otouch c;:' x`; `git init -q r; git clone -qu 'touch c;:' r d`; the same with `--upl=` and `git ls-remote --upload-pack='touch c;:' r`; `git init -q r; git ls-remote -o -- --upload-pack='touch c;:' r`; `busybox sh -c 'touch c'`; `ksh -c 'touch c'`. A line that makes no canary fails the test, so correct the line, not the check.
- [ ] **Step 5: Run the core tests and the tools tests.** Expected: PASS.
- [ ] **Step 6: Commit** — `fix(core): SMA-1004 refuse a program that runs its arguments under an allow rule`

---

### Task 9: `sudo` as a program, `unset`, `/dev/tcp` (SMA-1015)

Spec 5c and 5d.

**Files:**
- Modify: `CORE/src/command_match/allow_rules.rs`; the rows with `sudo -s` in `TOOLS/tests/exec_backend.rs`; the row `sudo -h a -h bash -c 'echo x'` in `command_match.rs`

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn sudo_as_a_program_and_the_bash_startup_paths_are_refused() {
    for line in [
        "sudo", "sudo -s", "sudo -i", "sudo -s echo", "sudo -e f", "echo x | sudo -s",
        "doas -s", "/usr/bin/sudo rm x", "sudo -h host echo x",
        "unset SHLVL", "unset SHLVL; bash -c :", "bash -c 'unset X'",
        "bash -c : < /dev/tcp/h/1", "cat < /dev/udp/h/1", "cat < '/dev/t'cp/h/1", "cat < /dev/t\\\ncp/h/1",
    ] {
        assert!(!some(line), "{line:?}");
    }
    for line in ["sudo rm x", "sudo -u root rm x", "ls /dev/null", "echo unset"] {
        assert!(some(line), "{line:?}");
    }
}
```

- [ ] **Step 2: Change the rows on purpose.** In `exec_backend.rs`, `(Some(&["sudo"]), &[], "sudo -s", None)` becomes a denial with the "cannot check" reason (move it to `bash_allow_list_refuses_an_unread_form`). Other rows that permit `sudo -s` through an entry `sudo` change in the same way. In `command_match.rs`, `sudo -h a -h bash -c 'echo x'` moves to a refused list.
- [ ] **Step 3: Run, implement, run.** Expected: FAIL, then PASS for the core tests and the tools tests.
- [ ] **Step 4: Commit** — `fix(core): SMA-1015 refuse sudo without a readable command under an allow rule`

---

### Task 10: `cmd.exe` (SMA-1003)

Spec 5e, and the Windows item of "Tests".

**Files:**
- Modify: `CORE/src/command_match.rs`, `CORE/src/command_match/allow_rules.rs`, tests in `command_match.rs`, `permission.rs`, `TOOLS/tests/exec_backend.rs`
- Create: `CORE/tests/cmd_exe_differential.rs`

**Interfaces:**
- Produces:

```rust
/// The shell of the host backend.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Platform { Windows, Other }
impl Platform { pub(crate) const HOST: Platform = if cfg!(windows) { Platform::Windows } else { Platform::Other }; }

pub fn resolve_for_allow(command: &str) -> Option<Vec<ResolvedCommand>>; // calls the next one with Platform::HOST
pub(crate) fn resolve_for_allow_on(command: &str, platform: Platform) -> Option<Vec<ResolvedCommand>>;
```

`refuses` and `base_name` get the platform as a parameter. On `Windows`, `base_name` also splits at `\`, uses lower case and removes `.exe`, `.cmd`, `.bat` and `.com`.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn the_rules_for_cmd_exe() {
    let some = |l: &str| resolve_for_allow_on(l, Platform::Windows).is_some();
    for line in [
        "echo ' & del x & '", "echo \"a\"", r"dir C:\& del x", r"type src\a.rs", "echo ^& del x",
        "echo %PATH%", "echo !x!", "echo a\rdel x", "echo a\ndel x", "CI=1 echo y", "TZ=UTC", "cmd /c del x",
        "CMD.EXE /c x", "start x", "call x", "if exist x del x", "for %i in (x) do del x",
        "forfiles /c x", "powershell x", "pwsh x", "wmic x", "XARGS.EXE x", "Git.exe -c a=b log",
    ] {
        assert!(!some(line), "{line:?}");
    }
    for line in ["echo ok && dir", "type src/a.rs", "git status", "echo a | sort", "git.exe log"] {
        assert!(some(line), "{line:?}");
    }
    // The same text on another host is not changed by these rules.
    assert!(resolve_for_allow_on("echo ' & del x & '", Platform::Other).is_some());
    assert!(resolve_for_allow_on("CI=1 echo y", Platform::Other).is_some());
}
```

- [ ] **Step 2: Run, implement, run.** Expected: FAIL, then PASS.
- [ ] **Step 3: Make the existing tests correct on Windows.** Tests of sh behaviour in `command_match.rs` and `allow_rules.rs` call `resolve_for_allow_on(line, Platform::Other)`. In `permission.rs` and `exec_backend.rs`, which use the public path, put each row that expects a match and has a quote, a `\`, a newline or an assignment word under `if cfg!(not(windows))`. Add Windows rows under `cfg!(windows)`: `echo ' & del x & '` does not match, and `echo ok && echo b` matches. To find the rows without a Windows host, set `HOST` to `Platform::Windows` for a moment, run the core tests and the tools tests, and look at each failure. After the change, the only failures with this setting are rows that `cfg!(not(windows))` protects. Restore `HOST`, and confirm with `git diff` that it is restored.
- [ ] **Step 4: Write `cmd_exe_differential.rs`** (`#![cfg(windows)]`). For each corpus line: make a temporary directory, write `CI.bat` with `@echo x>c`, run `Command::new("cmd").arg("/C").arg(line)` there (the form of `build_command` in `TOOLS/src/exec/mod.rs`), and check that the file `c` exists. If it does not, the test fails. Then `resolve_for_allow(line)` must be `None`. Corpus: `echo ' & echo x>c & '`, `echo ' | echo x>c '`, `echo ' && echo x>c '`, `nosuchprogram ' || echo x>c '`, `echo '^' & echo x>c & '`, `echo C:\& echo x>c`, `CI=1 echo y`.
- [ ] **Step 5: Check that the Windows code compiles**, if the target is installed: `cargo check -p paigasus-helikon-core --tests --target x86_64-pc-windows-msvc`. If a C dependency stops it, say so. The required job `test (windows-latest, stable)` is then the first check.
- [ ] **Step 6: Run the core tests and the tools tests.** Expected: PASS.
- [ ] **Step 7: Commit** — `fix(core): SMA-1003 refuse a line that cmd.exe reads in another way`

---

### Task 11: Documentation

Spec sections "Documentation" and "Release".

**Files:**
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md`, `docs/book/src/concepts/runtimes.md:33`, `crates/paigasus-helikon-runtime-temporal/src/lib.rs:172-192`, `crates/paigasus-helikon-runtime-temporal/src/worker.rs:40,102`, `CORE/src/command_match.rs` (rustdoc of `resolve_for_allow`), `CORE/src/permission.rs` (rustdoc of `AllowRule::bash_command` and `DenyRule::bash_command`), `TOOLS/src/bash.rs` (rustdoc of `allow_commands`), `TOOLS/README.md` "Safety", `CORE/CHANGELOG.md`, `TOOLS/CHANGELOG.md`

- [ ] **Step 1: Book.** In "Guard rules", add the privilege guard, its five names, `Ask`, and the opt-out line of the spec. Replace the paragraph "`sudo` and `doas` are privilege escalation tools …": the default guard asks, and a deny rule is the way to block. Remove each limit that this branch closes: the ones that name SMA-998, SMA-999, SMA-1002, SMA-1003 and SMA-1004, the comment limit in its present form, and the advice "Use `FOO=1 make`". Add each limit of the spec list "Limits to add", and the named limits of sections 1 to 5. Update the wrapper-list paragraph: an entry `sudo` in an allow list has no effect.
- [ ] **Step 2: Temporal texts.** Replace "byte-for-byte as before" and "behaves as before" with the fact: the default posture follows the defaults of `RunContext`, and these now include the privilege guard. Add the guard to both lists.
- [ ] **Step 3: Rustdoc and README** as listed. Check `crates/paigasus-helikon/README.md`, `CORE/README.md` and the root `README.md` for the same facts, and change them only if they state one.
- [ ] **Step 4: CHANGELOG.** In core, under `[Unreleased]`: `### Added` for `GuardRule::privilege_escalation_defaults`, `### Fixed` for the seven fixes. The first upgrade note: "An agent without an approval handler that runs `sudo`, `doas`, `su`, `pkexec` or `run0` is now denied." with the opt-out line. Then the lines of the spec that an allow list now refuses. Correct the unreleased notes that are not true any more, for example "`FOO=1 make` still matches" and "If you add `sudo` to the allow list …". Do the same in tools.
- [ ] **Step 5: Find old claims.** Run `git grep -n "SMA-973\|SMA-998\|SMA-999\|SMA-1002\|SMA-1003\|SMA-1004\|SMA-1005\|SMA-1015\|destructive command requires approval" -- crates docs/book README.md`. Read each hit. No text may say that a closed gap is open.
- [ ] **Step 6: Run the document gates.**

```bash
npx markdownlint-cli2 docs/book/src/concepts/permissions-guardrails-hooks.md docs/book/src/concepts/runtimes.md crates/paigasus-helikon-tools/README.md
bash scripts/check-book-sync.sh
mdbook build docs/book
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
```

Expected: each command has the exit code 0. `markdownlint` says "Linting: 3 file(s)". A count of 0 means that it checked nothing.

- [ ] **Step 7: Commit** — `docs(core): SMA-1005 describe the new guard and the new refusals`

---

### Task 12: Full gates

- [ ] **Step 1: Run each gate of `CLAUDE.md` "Common commands"** that needs no network service: `fmt`, `clippy --workspace`, `cargo test --workspace --all-features`, `doc`, doc coverage, and the `scripts/check-*.sh` checks. Expected: exit code 0 for each. Read the exit code of the command itself, not of a pipe.
- [ ] **Step 2: Run the baseline oracle again, and confirm that the fixture did not change since Task 1.** Run: `git log --oneline -- crates/paigasus-helikon-core/tests/fixtures/command_match_baseline.jsonl`. Expected: one commit.
- [ ] **Step 3: Confirm the acceptance criteria.** For each of the eight issues, name the test that proves it. Report a criterion with no test.
