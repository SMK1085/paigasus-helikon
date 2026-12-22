# SMA-985: a `sudo -s X` or `sudo -i X` line also gives the program `sudo`

Linear: SMA-985. Related: SMA-971 (PR #511, merged), whose local review found this gap.

## Intent

With `-s` or `-i`, sudo does not run the command directly. It runs a shell as the
target user, and the shell runs the command through `-c`:

- `sudo -s X` runs the shell in the `SHELL` environment variable.
- `sudo -i X` runs the login shell of the target user, and the login scripts of that
  user run first.

The option table of `sudo` in `crates/paigasus-helikon-core/src/command_match/wrapper_options.rs`
reads `-s`, `-i`, `--shell` and `--login` as plain flags. So the only program of
`sudo -s echo` is `echo`, and `AllowRule::bash_command("echo")` allows it. For example,
`SHELL=/tmp/custom sudo --user root -s echo` is allowed for `echo`, and it runs
`/tmp/custom` as root.

The gap is not new: the parser before PR #511 gives the same result.

## Goals

- For `sudo -s X` and `sudo -i X`, the segment also has a reading with the program
  `sudo`. So an allow rule for `X` alone does not allow the line.
- The same applies to `--shell` and `--login`, to their shortened forms (`--sh`), and
  to these letters in a combined short option, such as `-su root` and `-iu root`.
- A deny rule and the command guard still match `X`, as now. For example, the guard
  still matches `sudo -s rm -rf /`.
- `BashTool` gives the same programs as `resolve_all` in `core`. Its lists still
  differ from `AllowRule` in one known way: an allow list can contain a wrapper, such
  as `sudo`, but `AllowRule::bash_command("sudo")` matches nothing. So the allow list
  `["sudo", "echo"]` permits `sudo -s echo`, before and after this change.

## Non-goals

- A reading with the shell as the program. The shell comes from `SHELL` or from the
  password database, so the parser cannot know its name. `sudo` is the program that
  the rules already use for `sudo -e` and `sudo -R`.
- Other sudo modes, such as `sudo -l X`, which lists the rights for `X` and runs
  nothing.
- The variables that the shell of sudo expands again (see "A remaining gap" below).
  This change documents the gap. It does not close it.
- A root shell that reads its commands from stdin, as in `echo 'rm -rf /' | sudo -s`.
  Its program is `sudo` already, so no allow rule for another program allows it.

## Anti-goals

- A lost deny match or guard match, compared with the parser of today.
- A wider allow result for any line.
- A change of the public API, or of `resolve_command` (the main reading).

## Approaches

- **A. Make `s`, `i`, `shell` and `login` an `ActionFlag` (selected).** The table
  already has this kind for `sudo -e` and `--edit`. The walk then adds a reading with
  the wrapper as the program, and it keeps the reading of `X`. The walk adds this
  reading when it parses the option, so no fork, merge, empty word, `--` or operand
  state can lose it. It is a change of four table rows, and the walk and the rules
  need no code change.
- **B. A new kind `ShellFlag` that adds a reading with a shell name, such as `sh`.**
  The name is a guess, because the real shell comes from `SHELL` or from the password
  database. A guessed `sh` would let `AllowRule::bash_command("sh")` allow the line,
  which is wrong for `SHELL=/tmp/custom`.
- **C. Drop the reading of `X` and keep only `sudo`.** This loses the deny match and
  the guard match on `X`. That is an anti-goal.

## Design

### The option tables

In `wrapper_options.rs`:

| Wrapper | Option | Kind before | Kind after |
| -- | -- | -- | -- |
| `sudo` | `-s` | `Flag` | `ActionFlag` |
| `sudo` | `-i` | `Flag` | `ActionFlag` |
| `sudo` | `--shell` | `Flag` | `ActionFlag` |
| `sudo` | `--login` | `Flag` | `ActionFlag` |
| `doas` | `-s` | `Flag` | `ActionFlag` |

`parse_short` already sets `wrapper_reading` when any letter of a combined option is
an `ActionFlag`, also when a value letter follows (`-su root`). `parse_long` already
sets it for a shortened long option that has one match (`--sh`). The shortened forms
`--lo` and `--logi` have two matches (`login`, `login-class`), so they are unknown,
and they already give the wrapper reading.

The doc comments of `Kind::ActionFlag` and `OptionWord::wrapper_reading` change: an
action option is one where the wrapper does the work, **or runs a program that the
parser cannot name** (a shell).

### The readings

The walk adds the wrapper reading with `main = false`. So `resolve_command` still gives
`X` for `sudo -s X`, and `resolve_all` gives `sudo` and `X`. For `sudo -s` alone, the
wrapper reading and the reading of the main state have the same index and program, so
they stay one entry. The new reading is never the last entry, so the argument
candidates of the guard do not change.

`command_names` does not remove duplicates. It now gives `sudo` two times for
`sudo -s X`: once as a removed wrapper and once as a reading. `sudo -e X` does this
already. Deny results do not change.

### Existing tests and comments that change

- `wrapper_walk.rs`, test `no_options_after_a_double_dash`:
  `progs(&line("sudo -s -- rm x"))` changes from `["rm"]` to `["sudo", "rm"]`.
- `command_match.rs`, the dash-parts table: the row `"sudo -s &>f echo x"` changes
  from `["echo", "sudo", "echo"]` to the new value, which also has `sudo` in the bash
  reading. The builder runs the test and confirms the exact new order.
- `command_match.rs`, the doc comment of `resolve_dash_parts`: it says that for
  `sudo -s &>f echo x` the bash reading gives only `echo`. This becomes false. The
  example changes to `sudo -u root &>f echo x`. The code path stays, because
  `sudo &>f rm x` still needs it.
- `command_match.rs`, the doc of `ResolvedCommand::program`: it says that a wrapper
  is an extra program "after an unknown option". It changes to also name the action
  options: `sudo -e`, `sudo -R`, `sudo -s` and `sudo -i`.

### doas

`doas -s` runs the shell of the user, but OpenBSD `doas.c` exits with a usage error
when `-s` and a command are both present
(`if ((!sflag && !argc) || (sflag && argc)) usage();`). OpenDoas keeps this check.
So `doas -s X` runs nothing on these implementations. The change still makes `doas -s`
an `ActionFlag`. It costs nothing: the only lines that it changes are usage errors.
And it protects against a port of doas that does not keep the check (this was not
verified for every port). The `FLAGS` row `("doas", "-s", &[])` in `wrapper_walk.rs`
changes to `&["doas"]`.

### A remaining gap

sudo escapes each space and each special character before it gives the command to the
shell, but it does not escape `$`. A test with sudo 1.9.16p2 in a Debian container
confirmed this: `SHELL=/bin/sh sudo -s 'echo$IFS$HOME'` prints `/root`. So the shell
expands variables in the words again, also in words that were quoted at the top level.
For example, `sudo -s 'rm$IFS-rf$IFS/'` runs `rm -rf /` as root, and neither
`DenyRule::bash_command("rm")` nor the guard matches it. This gap is not new, and it is
part of the general variable limit. The book gets a known limit for it, and it
recommends `DenyRule::bash_command("sudo")` to block shell mode.

## Tests

- `wrapper_options.rs`: move `s` and `i` from the sudo flags to the action options,
  and `s` from the doas flags. Add `--shell`, `--login`, `--sh`, `-su`, `-iu`, `-Es`,
  and `--lo` and `--logi` (`Takes::Maybe` and the wrapper reading).
- `wrapper_walk.rs`: in `FLAGS`, the rows `sudo -i`, `-s`, `--login`, `--shell` and
  `doas -s` get the extra program of their wrapper. Update the `-- rm x` row as above.
- `permission.rs`: `AllowRule::bash_command("echo")` does not allow these lines:
  `sudo -s echo`, `sudo -i echo`, `sudo --shell echo`, `sudo --login echo`,
  `sudo -su root echo`, `sudo -iu root echo`, `sudo --sh echo`, `sudo -E -s echo`,
  `sudo FOO=1 -s echo`, `sudo '' -s echo`, `timeout 5 sudo -s echo`,
  `nohup sudo -i echo`, `sudo sudo -s echo`, `bash -c 'sudo -s echo'` and
  `SHELL=/tmp/custom sudo --user root -s echo`. It still allows `sudo -u root echo`.
  `DenyRule::bash_command("echo")` still matches `sudo -s echo`. The guard still
  matches `sudo -s rm -rf /`, `sudo -iu root rm -rf /` and
  `sudo -s bash -c 'rm -rf /'`.
- `permission.rs`, oracle test `no_match_of_today_is_lost`: **all eight counts must
  stay the same.** The change only adds the name `sudo` (or `doas`) where
  `command_names` already has it, and it does not change the argument candidates. So a
  moved count is a defect, not a re-pin. The oracle finds only lost deny or guard
  matches, so it cannot test this narrower allow result. The explicit tests above
  carry that coverage.
- `paigasus-helikon-tools/tests/exec_backend.rs`, `bash_lists_apply_to_wrappers`: an
  allow list `echo` denies `sudo -s echo` and `sudo -iu root echo` with the program
  `sudo`. A deny list `rm` still blocks `sudo -s rm x`.

## Documentation

- `crates/paigasus-helikon-core/CHANGELOG.md`, upgrade notes under `[Unreleased]`: an
  `AllowRule::bash_command("X")` no longer allows `sudo -s X`, `sudo -i X` and their
  long and combined forms, nor `doas -s X`. `resolve_all` now also gives `sudo` for
  these lines, and `command_names` gives `sudo` two times.
- `crates/paigasus-helikon-tools/CHANGELOG.md`, upgrade notes: an allow list `X` now
  denies `sudo -s X`. Add a warning: an allow list entry `sudo` permits `sudo -s`
  alone, which is a root shell that reads its commands from stdin.
- `docs/book/src/concepts/permissions-guardrails-hooks.md`:
  - A separate sentence near the wrapper text (not in the list of unclear words):
    `sudo -s X`, `sudo -i X` and `sudo -e X` also give the program `sudo`, because
    sudo runs a shell or an editor.
  - The allow list text (line 163) names `sudo -s X` as a line that needs `sudo`.
  - A new known limit in "Scope & limitations": the shell of `sudo -s` and `sudo -i`
    expands `$` words again, with the `rm$IFS-rf$IFS/` example.
  - The text calls `sudo` and `doas` privilege escalation, and it recommends
    `DenyRule::bash_command("sudo")` and `DenyRule::bash_command("doas")` (Sven's
    decision at the spec gate, 2026-12-21). The SDK has no default rule for them. A
    default privilege-escalation guard is SMA-998, because it changes
    the behaviour for every user.
- `crates/paigasus-helikon-tools/README.md` (Safety section) and the rustdoc of
  `BashToolBuilder::allow_commands` in `crates/paigasus-helikon-tools/src/bash.rs`:
  add that `sudo -s X` needs `sudo` in the allow list.
- The rustdoc of `AllowRule::bash_command` in `permission.rs`: add `sudo -s echo` to
  the lines that a rule for `echo` does not match.

## Left to the builder

- The exact wording of the CHANGELOG, book, README and rustdoc text, in Simplified
  Technical English.
- The exact new value of the dash-parts row for `sudo -s &>f echo x`.
