# SMA-965: end a command argument at the closer of its substitution

Linear: SMA-965. This change uses the closer code of PR #498.

## Intent

The destructive-command guard reads the arguments of `tee` and the `of=` argument
of `dd`. In `$( )`, `( )` or backticks, the last argument keeps the closer. So the
guard asks for `$(echo x | tee /dev/null)`, and it misses `(echo x | tee .env)`.
A probe on the base commit confirmed each row of the ticket table, the same
results for `dd of=`, and the same miss for `rm` (see "Proposed addition").

## Goals

- The guard does not match `$(echo x | tee /dev/null)`.
- The guard matches `(echo x | tee .env)` and `$(echo x | tee /etc)`.
- The same rules apply to `dd of=`, and to backticks.
- A quoted or escaped `)` or backtick stays part of the argument.

## Non-goals

- Full parsing of command substitution. The first command in a substitution or
  subshell stays unresolved, because the opener is part of the program name or is
  the program name: `$(tee .env)`, `( tee .env )` and `(rm -rf /)` are not matched.

## Anti-goals

- A change to program names, `resolve_all`, `resolve_command`, `ResolvedCommand`
  or `Redirect`. The allow and deny rules and `BashTool` use them.
- A lost match for a real write that the guard matches today. The only accepted
  exceptions are the two `/dev/tty` cases below.

## Approaches

- **A. Crate-private argument candidates (picked by Sven).** The parser keeps the
  quote information in a private type and gives the guard a list of candidates.
  The public API does not change. The cost is one more internal type.
- **B. A new public field on `ResolvedCommand`.** Simple, but breaking: `core` and
  each dependent crate need a breaking bump.
- **C. Trim the text in `args`.** Smallest, but it changes public output. One
  argument cannot hold two candidates, so the guard loses matches.

## Design

### Parser (`command_match.rs`)

1. `tokenize` gives private words. Each word has its text and its closer marks from
   `read_word_marked`. The text is the same as today.
2. The wrapper and assignment code of `resolve_command` reads the text only. It
   removes the words with their marks, so the two cannot get out of step.
3. A crate-private type holds a `ResolvedCommand` and `arg_candidates`, with one
   `Vec<String>` for each argument. It holds the result of `redirect_targets`. The
   last entry is the trimmed word. When a closer stays in the word, the text before
   the first closer comes in front of it. A word with only closers gives an empty
   list. Rename `redirect_targets` to fit both uses. Its rules do not change.
4. A crate-private `resolve_all` variant gives these values, with the same
   `bash -c` re-entry. The public functions call the same code and return only the
   `ResolvedCommand`. There is one parse path, not two copies. The re-entry reads
   the payload from `args`, as today.
5. `read_word` has no caller after this. Remove it, and correct the doc comment of
   `read_word_marked`.

### Guard (`permission.rs`)

1. `protected_path_write` and `protected_dotpath_write` read `arg_candidates` in
   place of `args` for `tee` and `dd`. The redirect checks do not change.
2. For `dd`, the guard checks each candidate that starts with `of=`. Today it
   checks only the first `of=` argument, but GNU `dd` uses the last one. So
   `dd of=/tmp/a of=/etc/passwd` starts to match. **This is a small addition to the
   ticket.** It only adds matches.
3. The allow rules, the deny rules and `BashTool` keep the public `resolve_all`.

| Argument | Candidates |
| -- | -- |
| `/dev/null)` | `/dev/null` |
| `.env)` | `.env` |
| `of=/etc)` | `of=/etc` |
| `"/etc)"` | `/etc)` |
| `$(mktemp)` | `$(mktemp)` |
| `/dev/null)/.git/config` | `/dev/null`, `/dev/null)/.git/config` |

### Proposed addition: the `rm` guard

**This is not in the ticket. Sven decides at Gate 1.** The `rm` guard misses
`(cd x; rm -rf /)`, `$(true; rm -rf /)` and `` `true; rm -rf ~` ``, because it
reads `/)`. `is_rm_rf_root_or_home` reads the trimmed word (the last candidate) of
each argument in place of `args`, for flags and targets.

It does not read the text before each inner closer. The `rm` check is an exact comparison,
so that text never keeps a match of today. It would add false reports, such as
`rm -rf $(realpath ~)/.cache/x` and `` rm -rf ~/`basename $PWD` ``. The cost is
that `rm -rf $(echo /)*` is still missed, as today.

It also reads the text before the closer that ends the `rm` command itself, as `/`
in `(cd x; rm -rf /)2>&1`. Sven added this during the PR review. The rule:

- A `)` ends the command when the segment does not have its opener. So the `)` in
  `rm -rf $(realpath ~)/.cache/x` does not.
- When the number of backticks in the segment is odd, the first one is taken as the
  closer. This is wrong when an operator splits a pair (see the limits).
- Redirect targets count too, because they can hold one side of a pair, as in
  `(cd x; rm -rf $(ls 2>/dev/null) /)2>&1`.
- The text is an addition to the last candidates, so no match is lost.

### Which matches change

- **Lost, and correct:** an argument that is a safe device (`/dev/null`) or that
  leaves the protected path with `..` (`/x/.git/..`) after the closers at its end
  are removed. The first is the false report of the ticket. The second is not a
  write to the protected path.
- **Lost, and accepted:** `` echo x | tee /dev/tty` printf S0` ``, as in SMA-964.
- **Lost, and accepted:** `echo x | tee $(printf %sS0 /dev/tty)`, and the same form
  for `dd`. It writes `/dev/ttyS0`, but the output of a substitution is not known.
  It matches today by accident: with a space before the `)` it does not match. The
  Task 1 review found this case.
- **New and correct:** the rows of the ticket, `echo x | tee $(echo .env)` and
  `echo x | tee $(echo /etc)/passwd`.
- **New without need:** an argument of a command inside the target, for example
  `echo x | tee $(cat .env)`. The same happens today for
  `echo x | tee $(cat /etc/hosts)`.
- **New without need:** text before an odd backtick, for example
  `` echo x | tee .env`date +%s` ``. The opening backtick looks like a closer.

- **New without need:** `rm` with a root or home argument of an inner command, for
  example `rm -rf $(basename ~)`. With a space before the `)` it matches today.

An extra question is the safe result. Note that `Ask` becomes a deny when no
`ApprovalHandler` is set.

### Known remaining limits

- The output of a substitution is not known: `echo x | tee $(cat target.txt)`.
- An operator in the substitution of a target hides the target, because the
  operator split comes first: `echo x | tee $(cmd || echo /dev/null)/.git/config`.
  This is the same today.
- Text joined to a closer still asks: `(echo x | tee /dev/null)2>&1`.
- The operator split can leave one backtick of a pair. So
  `` rm -rf ~/`ls | head -1` `` asks without need. Before this change it did not.
  For the same reason `` echo `true; rm -rf ~`/`date | cut -c1` `` is missed.
- An operator in an earlier substitution hides the arguments after it:
  `(cd x; rm -rf $(ls | head) /)` is missed, as today.
- The backtick limits of SMA-964 apply: a closing and an opening backtick in one
  word look like a pair, and an escaped nested closer stays in the word.
- A substitution in double quotes is one word and is not inspected.

## Tests

Write the guard tests of the first two lists first and see them fail. The other
lists are regression tests. They must pass on the base commit also.

Parser tests in `command_match.rs`:

- The candidates for each row of the table above, and for backticks.
- Escaped closers (`/etc\)`), and a word with only closers (no candidate).
- `sudo -u root tee /etc)` and `A=1 tee /etc)`: words and marks stay in step.
- `bash -c 'echo x | tee .env'` gives the candidates of the inner command.
- The public `resolve_all` gives the same programs and arguments as today, with
  `.env)` still in `args`.
- 100,000 closers in an argument finish in linear time.

Guard tests in `permission.rs`:

- **Must match, and is missed today:** `(echo x | tee .env)`,
  `$(echo x | tee /etc)`, `` `echo x | tee .env` ``, `(echo x | dd of=.env)`,
  `$(echo x | dd of=/etc)`, `echo x | dd of=/tmp/a of=/etc/passwd`,
  `bash -c '(echo x | tee .env)'`, and `echo x | tee $(echo /etc)/passwd` (needs the
  text before the closer). With the addition: `(cd x; rm -rf /)`,
  `$(true; rm -rf /)`, `` `true; rm -rf ~` `` and `(cd x; rm / -r --force)`.
- **Must not match, and matches today:** `echo x | tee /dev/null` and
  `echo x | dd of=/dev/null`, each in `$( )`, `( )` and backticks.
- **Must not match, as today:** `echo x | tee "/etc)"`, `echo x | tee /etc\)`,
  `echo x | dd of="/etc)"`, `(cd x; rm -rf ./build)`, `rm -rf "/)"`,
  `rm -rf $(realpath ~)/.cache/x` and `` rm -rf ~/`basename $PWD` ``.
- **Must match as today:** `echo x | tee $(echo /etc/passwd)`,
  `echo x | tee $(dirname /etc/x)/passwd`,
  `(echo x | tee $(echo /dev/null)/.git/config)` (needs the full word),
  `echo x | tee "/dev/null)"`, `echo x | dd of="/dev/null)"` and
  `echo x | dd of=/etc/x`.

The existing allow, deny and `BashTool` tests must pass without a change. Add one
allow-rule test: `AllowRule` for `tee` gives the same result with and without `)`.

## Documentation

Update the "Command substitution is not parsed" limit in
`docs/book/src/concepts/permissions-guardrails-hooks.md`:

- The guard also checks the arguments of `tee`, `dd of=` (and `rm`) in a
  substitution or subshell, on two conditions. The command is not the first one in
  it, and the substitution is not in double quotes.
- `$(rm -rf /)` and `( rm -rf / )` are still not matched.

The crate READMEs do not describe this parser, so they need no change.

## Release and order

Type `fix(core)`. No manual version bump. No public API change. The branch starts at
the head of PR #498. The repository squash-merges, so move only the commits of this ticket after that PR
merges: `git rebase --onto origin/main <last SMA-964 commit in this branch>`. Do
this before this PR opens.
