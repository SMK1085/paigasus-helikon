# SMA-971: do not read a wrapper's option value as the program

Linear: SMA-971. Related: SMA-969 (PR 504, merged), which named this gap as a non-goal.

## Intent

The command parser removes wrappers such as `sudo` and `timeout` to find the real
program. It skips an option value only after some exact short options. In other cases
it takes the value as the program, and the rules and the guard check the wrong name.

A probe on `9105f4e4` gave these results. The last column is the behaviour of sudo
1.9.16p2 and coreutils 9.7, from their help text and a test in a Debian container.

| Command | Programs from the parser | Correct program |
| -- | -- | -- |
| `timeout 5s rm -rf /` | `5s` | `rm` |
| `sudo --user root rm x` | `root` | `rm` |
| `echo 'id' \| sudo -sp echo` | `echo`, `echo` | `echo`, then a root shell |
| `sudo -D /tmp rm x` | `/tmp` | `rm` |
| `sudo FOO=1 -u root rm x` | `-u` | `rm` |
| `sudo -p -u rm echo x` | `echo` | `rm` (the prompt is `-u`) |
| `sudo -p '' rm x` | `x` (from reading the code) | `rm` (the prompt is empty) |
| `sudo -e echo` | `echo` | none: root edits the file `echo` |
| `env a-b=1 rm x` | `a-b=1` | `rm` |

The container also confirmed these facts. `env -vS 'echo A' B` runs `echo A B`, so the
value of `-S` is the start of the command. `env --split='echo x' y` runs `echo x y`, so
a shortened long option works. `env -a foo sh` runs `sh` with `$0` = `foo`. A
multi-call binary such as busybox selects its program from `$0`. `sudo /x=1 echo`
runs the program `/x=1`. `timeout 5 -k 1 echo` runs the program `-k`.

## Goals

- The parser knows the options of each wrapper, and it finds the correct program after
  every known option form: short, combined, long, shortened long, with `=`, and the
  `timeout` duration.
- When the parser cannot know if a word is an option value, it gives **all possible
  programs**. A deny rule or a guard matches if one of them matches. An allow rule
  matches only if all of them match.
- `BashTool` gives the same results as the rules of `core`.

## Non-goals

- **Command substitution in an assignment**, as in `echo a; A=$(env)`. See "The related
  gap" below.
- The escapes and the variables of `env -S` (`\_`, `${VAR}`). The parser splits the
  value only at spaces and tabs.
- Path-qualified names, variables as the program (`sudo $X rm`), and wrappers that are
  not in the list today, such as `time` or `xargs`.

## Anti-goals

- A breaking change of the public API.
- A lost deny match or guard match, compared with the parser of today, for a command
  that the shell can run.
- An allow rule or allow list that gets wider for a command that runs a different
  program.
- Work that is more than linear for a long command line.

## Approaches

- **A. Option tables, and all readings when a word is unclear (selected).** Known
  options give one exact result, so common commands give no false match. Unknown
  options give more than one result, so the outcome is safe.
- **B. Larger option tables only.** This is smaller. But an option that the table does
  not have, such as a new or BSD option, opens the same gap again. It does not satisfy
  the acceptance criterion for unclear words.
- **C. No tables: each word after a wrapper is a possible program.** This is safe and
  simple. But a deny rule for `rm` then matches `sudo echo rm`, and an allow rule for
  `git` stops to match `sudo git status`.

## Design

All parser changes are in `crates/paigasus-helikon-core/src/command_match.rs`.

### Option tables

Each wrapper gets a table. An option is one of these kinds:

- **Flag:** takes no separate word.
- **Value:** takes the next word, unless the value is joined (`-uroot`, `--user=root`).
  It takes the next word also when that word starts with `-` or is empty, as getopt does.
- **Action:** a flag or value option that makes the wrapper do the work, or that runs a
  program that the parser cannot name. It also adds a reading with the **wrapper** as
  the program.
- **Command value:** a value option whose value names the program. It also adds a
  reading with the **value** as the program (see "Command values").
- **Unknown:** every option that is not in the table.

| Wrapper | Value | Flag | Action | Command value |
| -- | -- | -- | -- | -- |
| `sudo` | `C D T U c g p r t u`, `--close-from --chdir --command-timeout --other-user --login-class --group --prompt --role --type --user` | `A B E H K N P S V b i k l n s v`, `--askpass --background --bell --help --list --login --no-update --non-interactive --preserve-env --preserve-groups --remove-timestamp --reset-timestamp --set-home --shell --stdin --validate --version` | flag `e`, `--edit`; value `R`, `--chroot` | none |
| `doas` | `C u` | `L n s` | none | none |
| `timeout` | `k s`, `--kill-after --signal` | `f p v`, `--foreground --preserve-status --verbose --help --version` | none | none |
| `nice` | `n`, `--adjustment` | `--help --version`, and the old form `-10`, `--10` | none | none |
| `stdbuf` | `i o e`, `--input --output --error` | `--help --version` | none | none |
| `env` | `C u`, `--chdir --unset` | `0 i v`, `--ignore-environment --null --debug --block-signal --default-signal --ignore-signal --list-signal-handling --help --version` | none | `S a`, `--split-string --argv0` |
| `nohup` | none | `--help --version` | none | none |
| `command` | none | `p v V` | none | none |

`-` and `--` are flags for every wrapper. Today the parser also continues after `--`.
`sudo -R` is an action because sudo runs the program in the new root directory, so
`echo` in `sudo -R /x echo` is not the `echo` of the host.

These are unknown on purpose. `sudo -h` is help or a host. `sudo -a` (BSD), `doas -a`
and `env -P` (BSD) are not on all systems.

**Long options.** An exact name or a unique prefix of one name in the table selects
that option, as `getopt_long` does. So `--us` is `--user` and `--split` is
`--split-string`. A prefix of more than one name, or of no name, is unknown.

**Short options.** In a combined short option, read the letters from left to right. A
flag continues. A value letter takes the rest of the word, or the next word if nothing
is left. An unknown letter makes the whole option unknown.

**Unknown options.** An unknown option adds a reading with the wrapper as the program.
Without `=`, it can also take the next word, so the walk forks (see below). With `=`,
it never takes a word.

### Command values

The value of `env -S` is split at spaces and tabs. Its first part is a program, and the
other parts and the remaining words are its arguments. So `env -vS 'sh -c id' echo`
adds a reading `sh` with the arguments `-c`, `id`, `echo`. The `bash -c` rule then
follows `id`.

The value of `env -a` is the `$0` of the new program. Add a reading with the value as
the program and the remaining words as its arguments. So `env -a rm busybox -rf /` adds
`rm -rf /`, and the guard matches.

In both cases the walk continues to the real program after the option, as for a value.

**A split value is read again as words of `env`.** GNU `env` puts the parts of the
`-S` value in the place of the option and reads them again. So `env -S -u x rm -rf /`
runs `rm -rf /`: the value `-u` takes `x` as its value. The walk therefore reads the
parts of a split value as the next words of the active state, before the word after
the value. A part that is the program gives a reading with the other parts as
`lead_args`. A part that is an option of `env` is read with the table, and it can take
the next part or the next word. Each part is read once, so the work stays linear. The
oracle test of Task 4 found this case.

**No options after an operand.** GNU getopt in `env` and `timeout` stops at the first
operand. After an assignment of `env`, or after the duration of `timeout`, a word that
starts with `-` is the program. Examples: `env FOO=1 -x` runs `-x`, and
`timeout 5 -k 1 rm` runs `-k`. The walk forks for such a word: one state adds a reading
with the word as the program, and one state reads it as an option, as before. So no
deny match of today is lost. `sudo` reads options also after an assignment, so this
rule does not apply to it. getopt also stops after `--`, for every wrapper. So `--` marks
an operand, and the next word adds a reading, also when it starts with `-`. Example:
`env -- -C / echo` runs `-C`. A lone `-` stays a flag. See the book limits.

**An empty operand.** getopt also stops at an empty word, such as `''`. With `sudo -s`
or `-i`, sudo joins the operands into one shell command, so `sudo -s '' -u` runs `-u`.
So an empty word in the Normal or Duration state forks for every wrapper, `sudo`
included: one state skips it, and one state marks an operand. In the second state, the
next word adds a reading, also when it starts with `-`. This gives some extra readings,
such as `-n` in `nice '' -n 5 rm`. They are false deny matches, which is the safe result.
The word `--` has the same effect, but without the fork: one state reads it and marks an
operand (see "No options after an operand").

### The walk

`resolve_segment` returns a list of readings in place of one result. A reading is a
program, its arguments, the redirects of the segment, and the removed wrappers.

Words before the first wrapper are handled as today: an assignment is skipped, the
first other word is the program, and an empty word is skipped. After the first wrapper,
the parser goes through the words once, from left to right, with a set of **states**.
A state is the active wrapper and what the next word must be:

- **Normal:** the next word is an option, an assignment, a wrapper or the program.
- **Value:** the next word is the value of an option.
- **Duration:** the next word is the duration of `timeout`.

A Value state also records the state that comes after the value: Normal or Duration.
States merge by the wrapper name, the kind and the operand mark, so the set stays small. Readings are
unique by their position and program. Thus the work for each word is constant. The first state of `timeout` is
Duration, and options can come before the duration.

For each word, each state does one of these things:

| State | Word | Result |
| -- | -- | -- |
| Value | any word | The word is the value. The state goes to the state that it recorded. |
| Normal or Duration | empty | Fork: one state skips it; one state marks an operand, so the next word adds a reading (see "An empty operand"). |
| Normal or Duration | starts with `-` | An option of the active wrapper. Read it with the table. A value option without a joined value goes to Value. An unknown option without `=` forks: one state treats it as a flag, and one goes to Value. |
| Normal | an assignment, as `is_env_assignment` reads it | Skip it. After `env`, any word with `=` is an assignment. After `sudo`, any word with `=` that does not start with `/` is an assignment. |
| Normal | a wrapper | The wrapper is removed. The active wrapper changes to it. For `timeout`, the state goes to Duration. |
| Normal | a number (today's test: only digits and `.`) | Add a reading with the number as the program. The state continues. Today the parser skips this word. |
| Duration | any other word | It is the duration, and the state goes to Normal. If it is not a duration, also add a reading with the word as the program. |
| Normal | any other word | It is the program. Add a reading, and the state ends. |

A word is a duration if it has an optional `s`, `m`, `h` or `d` at the end, and the rest
parses as `f64` with `str::parse`. So `5`, `5s`, `1.5m`, `.5`, `inf` and `1e1` are
durations. `0x10`, `$T` and `rm` are not.

When the words end, each live state adds a reading with its active wrapper as the
program, and the words after that wrapper as the arguments.

The readings are unique by position and are in source order. Each removed wrapper goes
to the removed wrappers of the first reading after it, so `command_names` gives each
name once. The readings that a fork adds can be wrong, and some are false matches for
a deny rule. That is the safe result.

One state is the **main state**: it treats each unknown option as a flag and never
takes a fork. `resolve_command` returns the reading of the main state. This is the
result of today for an unknown option. If the main state adds no reading, it returns
the last reading.

| Segment | Programs after the change |
| -- | -- |
| `timeout 5s rm x` | `rm` |
| `timeout $T rm x` | `$T`, `rm` |
| `sudo --user root rm x` | `rm` |
| `sudo --us root rm x` | `rm` |
| `sudo -sp echo` | `sudo` |
| `sudo -n rm x` | `rm` |
| `sudo -h host rm x` | `sudo`, `host`, `rm` |
| `sudo -h host -u root rm x` | `sudo`, `host`, `rm` |
| `sudo -p '' rm x` | `rm` |
| `sudo -e echo` | `sudo`, `echo` |
| `env -S 'sh -c id' echo` | `sh`, `id`, `echo` |
| `env -a rm busybox -rf /` | `rm`, `busybox` |
| `env a-b=1 rm x` | `rm` |
| `timeout --x env 5s rm x` | `timeout`, `env`, `5s`, `rm` (a superset) |

### Empty words

`tokenize` drops an empty word such as `''`. Then `sudo -p '' rm x` loses its value, and
`-p` takes `rm`. `tokenize` must keep an empty word that has quotes. Only the walk uses
it, as a value. An empty word is never a program and never an argument, and
`dash_command`, `looks_like_markup` and `text_before_enclosing_closer` ignore it. So the
public results do not change for this reason, and `"" >/etc/passwd` still gives an
entry with no command word.

### Linear work

Each reading can have its own copy of the arguments. Many readings can then cost
quadratic time. The arguments of a later reading are always a suffix of the arguments
of an earlier one. More arguments only add matches for the `rm`, `tee` and `dd` checks.
So these readings get arguments, the redirects of the segment and the enclosed
argument (`enclosed_arg`):

- the first reading for each of `rm`, `tee` and `dd`;
- the reading of the main state, and the last reading;
- each reading for a shell from `SHELLS`. For a shell, keep only the arguments up to and
  including the value of its first `-c`, and follow each `-c` value only once for each
  segment. A right-to-left pass finds the next `-c` for each word in linear time.

The first two items work in two groups: the readings whose program is a full word, and
the readings whose program is a part of a word (a split value or a joined option value).
Each group has its own first `rm`, `tee` and `dd`.

All other readings get only the program name. Allow and deny rules check each name, so
no rule loses a match. The suffix rule alone does not keep all guard matches. A later
`rm`, `tee` or `dd` reading from a split value has the parts after it in the value, and
then the words after the value. The first reading of the same name has those words, but
not those parts. Example: `env -S '-a rm' -S 'rm -rf ~' y` runs `rm -rf ~ y`. The first
`rm` comes from the `-a` value, and the second `rm` has the parts `-rf` and `~`. So the
first reading of the same name gets the parts of each later reading without arguments,
for the guards only. These parts are not in the public arguments. Each part moves once,
so the work stays linear. The extra parts can only give extra guard matches, which is
the safe result. With this rule, the guards lose nothing.

The removed wrappers are not copied to more than one reading, so they add only linear
work.

### Callers

- `resolve_all`, `resolve_all_for_guard` and `command_names` return all readings. The
  rules, the guards and `BashTool` need no change of logic.
- `resolve_command` returns the reading of the main state.
- `resolve_dash_parts` uses the readings in the same way as its single result today.
- The doc comment of `resolve_all` says that a reading can have no arguments, also when
  the command has arguments.

## The related gap: substitution in an assignment

Use a separate issue. `echo $(env)` and `` echo `env` `` are also allowed by a rule for
`echo` today. The cause is different: the parser does not read command substitution at
all, which is a documented limit. A fix only for the assignment closes one form and
leaves the more usual one open. The issue is SMA-977. This PR adds the effect on
allow rules to the limits page and names the issue.

## Which results change

| Line | Rule | Before | After |
| -- | -- | -- | -- |
| `timeout 5s rm -rf /`, `sudo --user root rm -rf /` | guard | no match | match |
| `timeout 5s rm x`, `sudo --user root rm x` | deny `rm` | no match | match |
| `echo 'id' \| sudo -sp echo` | allow `echo` | allowed | not allowed |
| `sudo -e echo`, `env -S 'sh -c id' echo` | allow `echo` | allowed | not allowed |
| `sudo -h host echo x`, `nice 5 echo x` | allow `echo` | allowed | not allowed |
| `timeout 5s echo x`, `sudo --user root echo x` | allow `echo` | not allowed | allowed |
| `sudo -u root echo x`, `timeout 5 echo x` | allow `echo` | allowed | allowed |

The sixth row is wider, and it is correct: the only program is `echo`.

Known false matches: `sudo -h host rm` matches a deny rule for `rm`, because `rm` can be
the program. An unknown option adds the wrapper, so a `BashTool` allow list must then
also have the wrapper. These are the safe results that the ticket asks for.

## Tests

Write the tests first and see them fail.

- **Parser:** each row of the two program tables, with `resolve_all`. Each value option
  of each wrapper in the separate form, and each flag, followed by `rm x` (for
  `timeout`: `5 rm x`), gives only `rm`. The exceptions are the action and command
  value options, which also give their extra reading. Combined forms `-nu root`,
  `-uroot`, `--user=root`, and a shortened long option. Durations: `5`, `5s`, `1.5m`,
  `.5`, `inf`, `1e1` are durations; `0x10` and `$T` add a reading. Nested:
  `sudo -u root timeout -k 3s 5m nice -n 5 rm x` gives `rm`.
- **Oracle against today's parser:** keep the wrapper loop of today as a `#[cfg(test)]`
  function. Generate every sequence of up to four words after a wrapper, from a small
  set: each wrapper, an exact, combined, joined, long, shortened and unknown option,
  `5`, `5s`, `''`, `FOO=1`, `rm`, `-rf`, `/`, `bash`, `-c`, `'rm -rf /'`. For each
  line, the program of today is in `command_names`, and a guard match of today stays.
  An explicit list of reviewed exceptions is allowed. Each exception is a line where
  the program of today is not run, such as `sudo -p -u rm echo x`.
- **Linear time:** 100 000 repeats of `--x a ` after `sudo`, of `sudo --x a `, of `5 `
  after `nice`, and of `-u A ` after `env --x`. Also nested shells with the same
  `bash -c` text after many unknown options. Check `resolve_all`, `command_names` and
  the guard.
- **No lost guard match after many unclear words:**
  `env --ignore-e -u A -u B -u C -u D -u E -u F -u G -u H -- rm -rf /` matches the
  guard, and the same line with `bash -c 'rm x'` matches a deny rule for `rm`.
  `(cd x; sudo --x rm -rf /)2>&1` matches the guard.
- **`DenyRule`, `AllowRule`, guard:** each row of "Which results change". The guard
  also for `tee` and `dd` after an unknown option, and for `env -vS rm -rf /`,
  `env --split-string rm -rf /` and `env -a rm busybox -rf /`.
- **`BashTool`:** the three rows of the ticket in `bash_lists_apply_to_wrappers`, with
  the mock backend. An allow list `echo` permits `timeout 5s echo x`. An allow list
  `env` denies `env --split-string 'sh -c id'`. An allow list `env` denies
  `sudo -s --prom env`.
- All existing tests stay green with no change of an expected value.

## Documentation

- `docs/book/src/concepts/permissions-guardrails-hooks.md`: step 3 of the matcher, the
  rule for unclear words, and the limits. Replace the limit on option values with the
  limits that remain: the escapes of `env -S`, the false matches after an unknown
  option, and the readings without arguments. Add the effect of command substitution
  on allow rules, with the new issue.
- The doc comments of `WRAPPERS`, `resolve_command`, `resolve_all`, `command_names`,
  `DenyRule::bash_command` and `AllowRule::bash_command`.
- `crates/paigasus-helikon-tools/README.md`: no change. Its text stays correct.
- Upgrade notes under `[Unreleased]` in the `core` and `tools` changelogs: the rows of
  "Which results change", the extra readings, and that a reading can have no arguments.

## Release

Type `fix(core)`. No public item is added or removed. No manual version bump.
