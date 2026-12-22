# Close the open gaps of the command guard and the Bash rules

Issues: SMA-973, SMA-998, SMA-999, SMA-1002, SMA-1003, SMA-1004, SMA-1005, SMA-1015.
One branch and one PR deliver all eight. Baseline: `main` at `2e96b046` (SMA-977).

## Intent

Three layers read a Bash line: the guards, the deny rules and the allow rules. Each
layer has known gaps. A guard or a deny rule can miss `rm -rf /`. An allow rule can
allow a line that runs another program. The SDK also has no default rule for `sudo`.
This change closes the gaps in the eight issues, and the limits page names what stays
open.

## Present behaviour (measured on `2e96b046`)

| Line | Guard and deny `rm` | Allow check gives | Issue |
| -- | -- | -- | -- |
| `make # it's fine⏎rm -rf /` | miss | `None` | 973 |
| `bash -lc 'rm -rf /'`, `sh -c -u 'rm -rf /'`, `bash +c 'rm -rf /'` | miss | `None` | 1005 |
| `env -S 'sh -c "rm -rf /"'` | guard misses, deny matches | `None` | 999 |
| `env -S 'rm⏎-rf /'`, `env -S 'rm\_-rf\_/'` | miss | `None` | 999 |
| `GIT_SSH_COMMAND='sh -c env' git fetch`, `PATH=. ls` | – | `git`, `ls` | 1002 |
| `echo ' & del x & '` on Windows | – | `echo` | 1003 |
| `xargs touch c`, `find . -exec touch c ;`, `git -c core.pager='…' log`, `busybox sh -c 'x'`, `ksh -c 'x'` | – | the first program | 1004 |
| `echo x \| sudo -s` | – | `echo`, `sudo` | 1015 |
| `unset SHLVL; bash -c :`, `bash -c : < /dev/tcp/H/P` | – | all programs | 1015 |

## Goals

- The guard and a deny rule for `rm` match each form of SMA-973, SMA-999 and SMA-1005.
- An allow rule and a `BashTool` allow list refuse each form of SMA-1002, SMA-1003,
  SMA-1004 and SMA-1015.
- A default guard asks before `sudo`, `doas`, `su`, `pkexec` and `run0`.
- **No match is lost.** Each guard match and each deny match of the baseline stays.
- **No allow rule gets wider.** Each line for which the baseline gives `None` still
  gives `None`.
- The work stays linear in the length of the line, for a fixed nesting depth.

## Non-goals

- A full shell parser, or commands in a substitution for deny rules.
- `find -exec`, `xargs` and similar programs for deny rules and guards. SMA-1004 is
  about allow rules.
- A rule that matches a path name such as `/usr/bin/rm`. Only the new privilege guard
  and the new refusals read the base name.
- Interpreters and build tools (`python`, `perl`, `node`, `awk`, `make`, `cargo`,
  `npm`, `npx`). They run code by design. An allow rule for one of them allows that
  code. The limits page says so.
- A public option for more accepted variable names.

## Anti-goals

- A second reading that replaces a first reading. A new reading is only added.
- A claim that an allow rule is a sandbox.

## Approaches

1. **Extend the present matcher (chosen by Sven, 2026-12-22).** Deny rules and guards
   get more readings. Allow rules refuse more forms. Core gets no new dependency.
2. **A real shell parser.** It closes more gaps in one step. But it is a large
   dependency for core, it can change each rule result, and it does not read `cmd.exe`
   or `env -S`. Rejected.
3. **Approach 1 in two PRs.** Smaller reviews, but not one delivery. Rejected.

Sven also decided on 2026-12-22: the privilege guard uses `Ask`, and an allow rule
accepts only a safe list of variable names.

## Design

### 1. Comments (SMA-973)

`resolve_into` reads the text in two ways today: continued lines joined with comments
read, and joined with `#` as an ordinary character. Neither removes a comment, so a
quote in a comment opens a string.

Add a third reading: the text with each comment removed. The newline that ends the
comment stays. `join_continued_lines` already finds the comments with the correct
quote state, so the new reading uses the same state machine and the same definition
of a comment. The commands of all three readings go to the result. Equal texts are
read once.

A `#` that starts no comment, as in `v=${l%% #*}; rm -rf build`, can lose a command in
the third reading only. The first two readings still give it.

Limit that stays: one line with a real comment that holds a quote, and also a false
comment such as `${l%% #*}` before a dangerous command on the same text line. No single
reading is correct for both. The limits page names it.

### 2. The value of `env -S` (SMA-999)

We ran GNU `env` 9.7 (Debian) and the macOS `env` with 33 values. Both follow these
rules:

| Input in the value | Result |
| -- | -- |
| space, tab, newline, `\v`, `\f`, `\r` (the real characters) | end of a word |
| `"…"`, `'…'` | quoted text, joined to the text next to it; `""` is an empty word |
| `\_` outside quotes / in double quotes | end of a word / a space |
| `\n`, `\t`, `\v`, `\f`, `\r` (escapes) | that character, inside the word |
| `\#`, `\$`, `\"`, `\'`, `\\` | the character |
| `\c` outside quotes | end of the value |
| `#` at the start of a word | end of the value |
| `${NAME}`, also in double quotes | the value of the variable, not split again |
| `$NAME`, `\x`, an open quote, a `\` at the end | error, nothing runs |
| in single quotes | only `\'` and `\\` are escapes |

`\ ` (backslash and space) is an error in GNU `env` and a space in macOS `env`. The
splitter reads it as a space inside the word.

Add an exact splitter with these rules. It gives owned parts. The old split at spaces
and tabs stays as a second reading, and both add entries. For an error, the exact
splitter gives the parts that it has at that point.

- `${NAME}` stays as literal text, as `$NAME` does elsewhere in the matcher. So
  `env -S '${P} x'` gives the program `${P}`. This is a named limit.
- A part can now hold a space, for example in `env -S "-S 'rm -rf /'"`. So the comment
  in the walk that says "a part has no space or tab" is not true for the exact
  reading. A nested `-S` value must be split again. Follow at most
  `MAX_REENTRY_DEPTH` levels that need a new split. The present loop for joined chains
  such as `-S-S-Srm` stays.
- `last_parts` makes the parts again from the end of the word. That does not work for
  the exact reading. How a reading keeps its parts is left to the builder, if the work
  stays linear.

### 3. The command text of a shell (SMA-1005)

We ran 22 forms in bash 5.3, dash, `sh` and zsh 5.9. The rule:

- The shell reads option words first. An option word starts with `-` or `+`.
- A `c` in a short cluster, with `-` or with `+`, means "the command text follows".
- Each `o` or `O` in a cluster takes one later word as its value, as in
  `-co noglob 'x'`. `--rcfile` and `--init-file` take the next word.
- `--` or a lone `-` ends the options.
- The command text is the first word after the options.

Add a crate-private function that gives the possible command texts of a shell:

1. the first word after the options, with option values skipped;
2. the same, with no option value skipped (`dash` has no `-O`, and zsh reads
   `-onoglob` as one word);
3. the word after an exact `-c`, and the text joined to `-c`, as today.

Text 3 keeps each present match. `bash -c'echo x'` is an error in all four shells, but
the result stays. Equal texts are followed once. There are at most four texts for one
shell entry. The matcher follows each of them.

- All places that search for the next `-c` word change together: `push_command`,
  `resolve_readings`, `read_parts` and `Walker::add`. A line with many shell words
  must stay linear, so the option scan is not repeated for each shell reading.
- `shell_c_payload` stays public with its signature. It gives text 1 when there is a
  `c` option, and text 3 otherwise. Its rustdoc says that a line can have more texts,
  and that `resolve_all` follows them all.
- The shells for this reading are `bash`, `sh`, `dash`, `zsh`, and new: `ksh`, `mksh`,
  `ash` and `rbash`. So a deny rule for `rm` also matches `ksh -c 'rm x'`.
- The test `each_program_in_a_split_value_is_found` becomes strict, as the issue asks.

**The allow check does not use the new texts to allow more.** It still refuses each
form except an exact `-c` word with the command text directly after it. Do not write
that check with the new `shell_c_payload`, because it now gives a text for
`bash -c -e 'x'`.

### 4. The privilege guard (SMA-998)

Add a constructor. `destructive_defaults()` does not change:

```rust
impl GuardRule {
    /// The default guard for privilege escalation.
    pub fn privilege_escalation_defaults() -> Vec<GuardRule>;
}
```

It gives one guard with `GuardAction::Ask` and the prompt
"privilege escalation: the command runs sudo, doas, su, pkexec or run0". The guard
matches when the base name of one entry of `command_names` is one of the five names.
So it matches `sudo -s`, `timeout 5 sudo id`, `bash -lc 'sudo id'` and
`/usr/bin/sudo id`.

- `RunContext` runs it with the built-in guards, after the destructive set.
- `without_default_guards()` turns off both sets. A host that must run `sudo` without
  a question writes
  `.without_default_guards().with_guard_rules(GuardRule::destructive_defaults())`.
  The rustdoc and the book show this.
- The denial text "destructive command requires approval" becomes "guarded command
  requires approval", because it is now also used for this guard.
- An approval clears only this guard. `sudo rm -rf /` asks two times: once for each
  guard. This is the present rule for guards.
- `runtime-temporal` uses the same `RunContext`, so its workers get the guard too.

### 5. The allow check

All rules in this section change only `resolve_for_allow`. When one of them hits, the
function gives `None`. The deny rules and guards do not change. Names are compared by
base name.

**5a. Variable assignments (SMA-1002).** An assignment word before the program, or in
a segment with no program, is a hit when its name is not on the safe list:

`LANG`, `LC_ALL`, `LC_COLLATE`, `LC_CTYPE`, `LC_MESSAGES`, `LC_MONETARY`,
`LC_NUMERIC`, `LC_TIME`, `TZ`, `NO_COLOR`, `FORCE_COLOR`, `CLICOLOR`,
`CLICOLOR_FORCE`, `COLORTERM`, `CARGO_TERM_COLOR`, `CI`, `RUST_BACKTRACE`, `RUST_LOG`,
`SOURCE_DATE_EPOCH`, `PYTHONUNBUFFERED`, `PYTHONDONTWRITEBYTECODE`.

- A `LANG` or `LC_*` value with a `/` is a hit, because it can name a locale file.
- The rule includes an assignment after a wrapper, as in `sudo PATH=. ls`.
- An argument such as `dd if=x`, `make CC=gcc` or `echo a=b` is not an assignment here.
  The present rule for sink names still reads each word.
- The rule applies to each `-c` payload too.
- `FOO=1 make`, `X=1` and `HOME=.; git status` now ask. This also closes the open point
  of SMA-977 that an allow list accepts a line with no program.

**5b. Programs that run a command from their arguments (SMA-1004).** A line with one
of these programs is a hit, so an allow rule for it matches nothing:

- `xargs`, `parallel`, `watch`, `entr`, `script`, `expect`, `flock`, `setsid`,
  `chroot`, `unshare`, `nsenter`, `ionice`, `taskset`, `chrt`, `setarch`, `strace`,
  `ltrace`, `caffeinate`, `systemd-run`, `start-stop-daemon`, `at`, `batch`,
  `crontab`, `ssh`;
- `su`, `pkexec`, `run0`, `runuser`;
- `busybox`, `toybox`, and each shell except `bash`, `sh` and `dash`: `zsh`, `ksh`,
  `mksh`, `ash`, `rbash`, `csh`, `tcsh`, `fish`, `pwsh`, `powershell`.

For three programs, only some arguments are a hit:

- `find`: the text without quote characters has `-exec` or `-ok` (this includes
  `-execdir` and `-okdir`), or the line has an expansion or a glob outside quotes. So
  `find . -name '*.rs'` still matches a rule for `find`.
- `fd`: a word `--exec…`, or a short cluster with `x` or `X`, or an expansion as for
  `find`.
- `git`:
  - an option `-c`, `--config-env` or `--exec-path` before the subcommand;
  - the subcommands `config`, `bisect`, `submodule`, `filter-branch`, `difftool`,
    `mergetool`, `send-email`, `hook` and `daemon`;
  - `rebase` with `-x`; `grep` with `-O`; `clone` with `-c` or `-u`;
  - for each subcommand, a long option that is `--exec`, `--extcmd`, `--config`,
    `--upload-pack`, `--receive-pack` or `--open-files-in-pager`, or a prefix of one of
    them, because git accepts a short prefix;
  - an expansion as for `find`.

**5c. `sudo` without a readable command (SMA-1015, part 1).** A line is a hit when
`sudo` or `doas` is itself a program of the line. This is the case for `sudo -s`,
`sudo -i`, `sudo -s X`, `sudo -e f` and `sudo` alone. The shell of `sudo -s` reads
stdin or a startup file, and it expands `$` again. So an entry `sudo` in a `BashTool`
allow list has no effect any more. `sudo rm x` with an entry `rm` is still permitted by
the allow list. The new default guard asks for it before the tool runs, if the default
guards are on.

**5d. The startup file of bash (SMA-1015, part 2).** A line with the program `unset`
is a hit. So is a line whose text, without quote characters, has `/dev/tcp/` or
`/dev/udp/`. `unset` can remove `SHLVL`, and it can also remove a variable that a
program depends on, so it follows rule 5a. `BashTool` clears the environment and gives
no `SSH_CLIENT`, so the second form of the issue needs one of these words.

**5e. `cmd.exe` (SMA-1003).** The Windows backend runs `cmd /C` with
`Command::arg`, which changes each `"` in the line to `\"`. `cmd.exe` then counts the
quotes in a different way from sh. Add a pure function `cmd_reads_differently(text)`.
It is compiled and tested on each platform. `resolve_for_allow` uses it only when
`cfg!(windows)`. It is a hit when:

- the text has one of `'`, `"`, `^`, `%`, `!`, a carriage return or a newline; or
- the first word of a segment has a `\`; or
- a program, compared without case and without `.exe`, `.cmd`, `.bat` or `.com`, is
  `cmd`, `start`, `call`, `if`, `for`, `forfiles`, `powershell`, `pwsh` or `wmic`.

Without these characters, sh and `cmd.exe` split a line at the same `&` and `|`. So
`echo ok && dir` still matches. A host that runs on Windows with a Linux backend also
gets this rule. That is only an extra question, never a missed one.

## Documentation

- Book page `concepts/permissions-guardrails-hooks.md`: the guard section (new default
  guard and how to turn it off), the paragraph that recommends deny rules for `sudo`,
  the `FOO=1 make` advice, and the limits. Remove the limits that are closed. Add the
  limits that this spec names.
- Limits to add: `git` hooks and the repository configuration run commands under a rule
  for `git`; programs with a command option that are not on the list (`tar`, `rsync`,
  `sed`, `awk`, `vim`, `man`); interpreters and build tools; `sh -c '"$@"' _ rm x` for
  deny rules; `${NAME}` in an `env -S` value; the mixed comment case.
- Rustdoc of each changed public item, and of `BashToolBuilder::allow_commands`, whose
  text on `sudo -s` is not true any more.
- `crates/paigasus-helikon-tools/README.md`, "Safety". Check the core and facade
  READMEs for the same facts.
- `CHANGELOG.md` of core and tools, under `[Unreleased]`, with upgrade notes. The notes
  say that a headless agent that runs `sudo` is now denied.

## Release

No hand bump of a version. This follows the SMA-971 and SMA-977 precedent: core and
tools are released, and release-plz bumps them and the facade. The new public function
is additive.

## Tests

- **Baseline oracle.** For a fixed corpus and for generated lines, each program that
  the baseline matcher gives is still in `command_names`. Each line for which the
  baseline allow check gives `None` still gives `None`. Record the baseline results in
  a fixture that is made from `2e96b046` before the first code change.
- **Shell options against real shells.** For generated option orders, run the line
  with a canary payload in each installed shell. When the canary file exists,
  `command_names` has the canary program.
- **`env -S` against the real `env`.** For generated values, compare the exact splitter
  with the arguments that `env -S` gives to a program that prints them. Skip a value
  for which `env` gives an error, and skip the test when `env` has no `-S`.
- **Allow differential test.** Add a seeded line for each row of 5a to 5d that can run a
  canary. The network forms get unit tests only.
- Unit tests for each table row and each acceptance criterion in the eight issues,
  each with a near form that must still match, for example `find . -name '*.rs'`,
  `git commit -m x`, `git push -u origin x`, `TZ=UTC date`, `make CC=gcc`.
- Tests that now have another result, and that change on purpose: `FOO=1 echo x` and
  `echo a; FOO=1` in `permission.rs`, `FOO=1 make` in `unread_scan.rs`, the
  `echo ok; FOO=1` row in `exec_backend.rs`, and the tests that permit `sudo -s` with
  an allow list entry `sudo`. No other expectation of an existing test changes.
- Guard tests: `Ask` with and without a handler, in `Bypass`, with
  `without_default_guards()`, and in the four copies of the context.
- Linear-time tests: many shell words with many options, many nested `-S` values, and
  many `#`.

## Left to the builder

- The data structure for the parts of a split value.
- The names of private functions, and a split of `command_match.rs` into more modules.
  The file has 2,860 lines. New code goes into new submodules.
- The exact words of the reasons and prompts.
