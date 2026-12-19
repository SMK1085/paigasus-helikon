# SMA-965 command argument closer: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The destructive-command guard reads the real argument of `tee`, `dd of=` and `rm` when a `)` or backtick closes the substitution after it.

**Architecture:** The tokenizer keeps the closer marks of each word. A crate-private type carries, for each argument, the candidates that `closer_candidates` gives. The guard reads the candidates. The public functions return a projection without them.

**Tech Stack:** Rust (MSRV 1.94), no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-19-sma-965-command-argument-closer-design.md`

## Global Constraints

- Do not change the signature or result of `resolve_all`, `resolve_command`, `split_operators` or `shell_c_payload`. Do not add a field to `ResolvedCommand` or `Redirect`.
- Program names and `args` stay byte-identical. `.env)` stays in `args`.
- Do not edit `crates/paigasus-helikon-tools`. Its tests must pass without a change.
- The run time stays linear in the length of a word.
- No version bump and no CHANGELOG edit.
- Write comments and doc text in short, simple sentences (ASD-STE100 style), as the near code does.
- Commit prefix `fix(core): SMA-965 …`, subject in lowercase.

## Review Focus

Each line has a test in the task that owns the code.

- A redirect directly after the closer, `(echo x | tee .env)>/dev/null`: must match. Task 1.
- An option before the target and a wrapper, `(echo x | sudo -u root tee -a .env)`: must match. Task 1.
- Two closers, `$(a $(echo x | tee .env))`: must match. Task 1.
- A non-ASCII argument, `(echo x | tee /etc/ü)`: must match and must not panic. Task 1.
- A lone closer as an argument, `(cd x; rm -rf / )` and `(cd x; rm -rf ./build )`: the first matches, the second does not. Task 2.

---

### Task 1: argument candidates for `tee` and `dd`

**Files:**
- Modify: `crates/paigasus-helikon-core/src/command_match.rs` (`resolve_all`, `resolve_into`, `resolve_command`, `tokenize`, `redirect_targets`, `read_word`, `read_word_marked`)
- Modify: `crates/paigasus-helikon-core/src/permission.rs` (`protected_path_write`, `protected_dotpath_write`)
- Test: the `resolve_tests` module of `command_match.rs`; the `guard_tests` module and the allow-rule tests of `permission.rs`

**Interfaces:**
- Produces, in `command_match.rs`:

```rust
/// A resolved command with the words that the guard must check.
pub(crate) struct GuardCommand {
    pub(crate) command: ResolvedCommand,
    /// One entry for each entry of `command.args`, in the same order. The last
    /// item is the argument without its trailing closers. …
    pub(crate) arg_candidates: Vec<Vec<String>>,
}
pub(crate) fn resolve_all_for_guard(command: &str) -> Vec<GuardCommand>;
```

- [ ] **Step 1: Write the failing guard tests** in `guard_tests`, with the existing `matched` helper

`argument_closer_finds_hidden_protected_target`: `matched(cmd)` is true for

```text
(echo x | tee .env)
$(echo x | tee /etc)
`echo x | tee .env`
(echo x | dd of=.env)
$(echo x | dd of=/etc)
echo x | dd of=/tmp/a of=/etc/passwd
echo x | dd of=/tmp/a of=.env
bash -c '(echo x | tee .env)'
echo x | tee $(echo /etc)/passwd
(echo x | tee .env)>/dev/null
(echo x | sudo -u root tee -a .env)
$(a $(echo x | tee .env))
```

`safe_device_argument_in_substitution_is_not_a_protected_write`: `matched(cmd)` is false for `echo x | tee /dev/null` and for `echo x | dd of=/dev/null`, each in `$( )`, `( )` and backticks (6 commands).

- [ ] **Step 2: Write the regression guard tests**

`argument_closer_keeps_existing_matches`: `matched(cmd)` is true for

```text
echo x | tee $(echo /etc/passwd)
echo x | tee $(dirname /etc/x)/passwd
(echo x | tee $(echo /dev/null)/.git/config)
echo x | tee "/dev/null)"
echo x | dd of="/dev/null)"
echo x | dd of=/etc/x
(echo x | tee /etc/ü)
```

`quoted_or_escaped_closer_stays_in_the_argument`: `matched(cmd)` is false for

```text
echo x | tee "/etc)"
echo x | tee /etc\)
echo x | dd of="/etc)"
```

Allow-rule test `allow_rule_reads_the_program_name_not_the_closer`: `AllowRule` for the Bash program `tee` matches `tee a` and `tee a)`, and does not match `(tee a)`. Use the same constructor as the existing allow-rule tests.

- [ ] **Step 3: Run the tests**

Run: `cargo test -p paigasus-helikon-core --lib permission`
Expected: the two tests of Step 1 FAIL. The three tests of Step 2 PASS. If a Step 2 test fails here, stop and report it. The baseline in the spec is then wrong.

- [ ] **Step 4: Write the parser tests** in `resolve_tests`

`argument_candidates_end_at_an_unpaired_closer`: for the last argument of the last command of `resolve_all_for_guard(cmd)`:

| Command | Candidates of the last argument |
| -- | -- |
| `tee /dev/null)` | `/dev/null` |
| `tee .env)` | `.env` |
| `` tee .env` `` | `.env` |
| `dd of=/etc)` | `of=/etc` |
| `tee "/etc)"` | `/etc)` |
| `tee /etc\)` | `/etc)` |
| `tee $(mktemp)` | `$(mktemp)` |
| `tee /dev/null)/.git/config` | `/dev/null`, `/dev/null)/.git/config` |
| `tee ))` | none (empty list) |
| `sudo -u root tee /etc)` | `/etc` |
| `A=1 tee /etc)` | `/etc` |
| `bash -c 'echo x \| tee .env)'` | `.env` (the `\|` is a plain pipe) |

`argument_candidates_do_not_change_the_public_result`: for each command of the table and for `$(ls a);rm x)`, `resolve_all(cmd)` is equal to the `command` fields of `resolve_all_for_guard(cmd)`, and `arg_candidates.len() == command.args.len()`. Also `resolve_all("tee .env)")[0].args == [".env)"]`.

`argument_with_many_closers_finishes_in_linear_time`: 100,000 `)` after `tee /etc` give the one candidate `/etc`, like the existing redirect test.

- [ ] **Step 5: Implement the parser**

- Rename `redirect_targets` to `closer_candidates(word: &str, marks: &[usize]) -> Vec<String>`. Change its doc comment so that it covers redirect targets and arguments. Do not change its body.
- `tokenize(segment: &str) -> (Vec<Word>, Vec<Redirect>)` with a private `struct Word { text: String, marks: Vec<usize> }`. It calls `read_word_marked`.
- Move the body of `resolve_command` to the private `resolve_segment(segment: &str) -> Option<GuardCommand>`. It reads `text` where the code reads the word today. `resolve_command` returns `.command` of it.
- `resolve_into` collects `GuardCommand` values and gives `&cmd.command` to `shell_c_payload`. `resolve_all` maps the values of `resolve_all_for_guard` to `.command`.
- Remove `read_word`. Put its description in the doc comment of `read_word_marked`.

- [ ] **Step 6: Implement the guard**

In `protected_path_write` and `protected_dotpath_write`, use `resolve_all_for_guard`. For `tee`, check each candidate of each argument. For `dd`, check each candidate that has the prefix `of=`, without the prefix, for all arguments and not only the first. The redirect loops stay the same. If the two functions then differ only in the path check, move the shared Bash part to one private function that takes `fn(&str) -> bool`.

- [ ] **Step 7: Run the checks**

Run: `cargo test -p paigasus-helikon-core --all-features && cargo test -p paigasus-helikon-tools --all-features bash && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings && cargo fmt --all -- --check`
Expected: all PASS, no warning.

- [ ] **Step 8: Commit**

```bash
git add crates/paigasus-helikon-core/src/command_match.rs crates/paigasus-helikon-core/src/permission.rs
git commit -m "fix(core): SMA-965 end a tee or dd argument at the closer of its substitution"
```

### Task 2: the `rm` guard and the book

**Files:**
- Modify: `crates/paigasus-helikon-core/src/permission.rs` (`GuardRule::matches`, `is_rm_rf_root_or_home`)
- Modify: `docs/book/src/concepts/permissions-guardrails-hooks.md` ("Command substitution is not parsed")
- Test: `guard_tests` in `permission.rs`

**Interfaces:**
- Consumes: `GuardCommand` and `resolve_all_for_guard` from Task 1.

- [ ] **Step 1: Write the tests** in `guard_tests`

`rm_guard_finds_root_and_home_before_a_closer`: `matched(cmd)` is true for

```text
(cd x; rm -rf /)
(cd x && rm -rf ~)
$(true; rm -rf /)
`true; rm -rf ~`
(cd x; rm / -r --force)
(cd x; rm -rf / )
```

`rm_guard_does_not_read_text_before_an_inner_closer`: `matched(cmd)` is false for

```text
(cd x; rm -rf ./build)
(cd x; rm -rf ./build )
rm -rf "/)"
rm -rf $(realpath ~)/.cache/x
rm -rf ~/`basename $PWD`
(rm -rf /)
```

The last command is a known limit. Say so in a comment in the test.

- [ ] **Step 2: Run the tests**

Run: `cargo test -p paigasus-helikon-core --lib permission`
Expected: the first test FAILS. The second PASSES.

- [ ] **Step 3: Implement**

`fn is_rm_rf_root_or_home(cmd: &GuardCommand) -> bool` reads the **last** candidate of each argument, for flags and targets. It skips an argument with no candidate. Add a comment that says why it does not read the first candidate: the check is an exact comparison, so that text only adds false reports.

- [ ] **Step 4: Run the tests again.** Same command. Expected: PASS.

- [ ] **Step 5: Update the book**

In the "Command substitution is not parsed" item, keep the facts about redirects, unknown output and joined text. Add these facts:

- The guard also checks the arguments of `tee`, `dd of=` and `rm` in a substitution or subshell, on two conditions: the command is not the first one in it, and the substitution is not in double quotes. `(cd x; rm -rf /)` is matched.
- `$(rm -rf /)` and `( rm -rf / )` are not matched.

- [ ] **Step 6: Run the checks**

Run: `cargo test -p paigasus-helikon-core --all-features && cargo clippy --workspace --all-features --all-targets -- -D warnings && cargo fmt --all -- --check && RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --all-features --no-deps && bash scripts/check-book-sync.sh && npx markdownlint-cli2`
Expected: all PASS.

- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-core/src/permission.rs docs/book/src/concepts/permissions-guardrails-hooks.md
git commit -m "fix(core): SMA-965 end an rm argument at the closer of its substitution"
```
