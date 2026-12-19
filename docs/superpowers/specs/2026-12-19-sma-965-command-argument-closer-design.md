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

- Full parsing of command substitution. A program name that is joined to an opener
  stays unresolved: `$(tee .env)`, `(dd of=/etc)` and `(rm -rf /)` are not matched.

## Anti-goals

- A change to program names, `resolve_all`, `resolve_command`, `ResolvedCommand`
  or `Redirect`. The allow and deny rules and `BashTool` use them.
- A lost match for a real write that the guard matches today.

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
3. A crate-private type holds a `ResolvedCommand` and `arg_candidates`, a flat
   `Vec<String>`. For each argument it holds the result of `redirect_targets`, in
   order. That is the trimmed word, with the text before the first closer in front
   of it when a closer stays in the word. Rename `redirect_targets` to a name that
   fits both uses. Its rules do not change.
4. A crate-private `resolve_all` variant gives these values, with the same
   `bash -c` re-entry. The public functions call the same code and return only the
   `ResolvedCommand`. There is one parse path, not two copies.

### Guard (`permission.rs`)

1. `protected_path_write` and `protected_dotpath_write` read `arg_candidates` in
   place of `args` for `tee` and `dd`. The redirect checks do not change.
2. For `dd`, the guard checks each candidate that starts with `of=`. Today it
   checks only the first `of=` argument, but `dd` uses the last one. So
   `dd of=/tmp/a of=/etc/passwd` starts to match.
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
reads `/)`. `is_rm_rf_root_or_home` reads `arg_candidates` in place of `args`,
for flags and targets. This costs a few lines in the same code.

### Which matches change

- **Lost:** an argument that is a safe device (`/dev/null`) or that leaves the
  protected path with `..` (`/x/.git/..`) when the closers at its end are removed.
  The first is the false report of the ticket. The second is not a write to the
  protected path.
- **New and correct:** the rows of the ticket, and `echo x | tee $(echo .env)`.
- **New without need:** an argument of a command inside the target, for example
  `echo x | tee $(cat .env)`. The same happens today for
  `echo x | tee $(cat /etc/hosts)`.
- **New without need:** text before an odd backtick, for example
  `` echo x | tee .env`date +%s` `` and `` rm -rf /`echo tmp/x` ``. An opening
  backtick with a space after its command looks like a closer. This is the known
  limit of SMA-964. An extra question is the safe result.

### Known remaining limits

- `echo x | tee $(echo /dev/null /etc)` and similar output is not known.
- `` echo x | tee /dev/tty` printf S0` `` stops matching, as in SMA-964.
- A substitution in double quotes is one word and is not inspected.

## Tests

Write each guard test first and see it fail.

Parser tests in `command_match.rs`:

- The candidates for each row of the table above, and for backticks.
- Escaped closers (`/etc\)`), and a word with only closers (no candidate).
- `sudo -u root tee /etc)` and `A=1 tee /etc)`: words and marks stay in step.
- `bash -c 'echo x | tee .env'` gives the candidates of the inner command.
- The public `resolve_all` gives the same programs and arguments as today, with
  `.env)` still in `args`.
- 100,000 closers in an argument finish in linear time.

Guard tests in `permission.rs`:

- **Must match, and is missed today:** the two ticket rows, the backtick form, both
  `dd of=` forms, and `dd of=/tmp/a of=/etc/passwd`. With the addition: the three
  `rm` commands.
- **Must not match:** `tee /dev/null` and `dd of=/dev/null` in `$( )`, `( )` and
  backticks, `tee "/etc)"`, `tee /etc\)`, and `(cd x; rm -rf ./build)`.
- **Must match as today:** `echo x | tee $(echo /etc/passwd)`,
  `echo x | tee $(dirname /etc/x)/passwd`,
  `(echo x | tee $(cmd || echo /dev/null)/.git/config)`, `tee "/dev/null)"` and
  `dd of=/etc/x`. Run this list on the base commit also.

The existing allow, deny and `BashTool` tests must pass without a change. Add one
allow-rule test: `AllowRule` for `tee` gives the same result with and without `)`.

## Documentation

Update the "Command substitution is not parsed" limit in
`docs/book/src/concepts/permissions-guardrails-hooks.md`:

- The guard also checks `tee`, `dd of=` (and `rm`) arguments in a substitution or
  subshell, when the program name is not joined to the opener.
- `$(rm -rf /)` is still not matched.

The crate READMEs do not describe this parser, so they need no change.

## Release and order

Type `fix(core)`. No manual version bump. No public API change. The branch starts at
the head of PR #498. After that PR merges, rebase onto `main` before this PR opens.
