# SMA-970: match the redirect forms `>|` and `>&file`

Linear: SMA-970. Depends on: SMA-966 (PR #502).

## Intent

`echo x >|/etc/passwd` and `echo x >&/etc/passwd` write to the file. The
destructive-command guard misses both:

- `split_operators` cuts the line at the `|` of `>|`.
- `parse_redirect` reads each `>&` as a descriptor copy and drops the target.

## Shell facts

Each form was run in bash, dash and zsh on macOS.

| Form | bash | dash | zsh |
| -- | -- | -- | -- |
| `>\|f`, `1>\|f` | writes `f` | writes `f` | writes `f` |
| `>&f`, `>& f`, `1>&f`, `>&"f"` | writes `f` | error | writes `f` |
| `2>&f` | error | error | writes `f` |
| `>>\|f` | error | error | writes `f` |
| `&>\|f cmd` | error | runs `echo x &`, then `>\|f cmd` | writes `f` |
| `>&\|f` | error | error | writes `f` |
| `>&1-` | moves the descriptor | error | writes `1-` |
| `echo \>\|cat` | a pipe | a pipe | a pipe |
| `echo \>& echo f` | two commands | two commands | two commands |

## Goals

- The guard matches both forms, for protected system paths and protected dot paths,
  with and without a command word, and in `bash -c`.
- `2>&1`, `>&2`, `>&-`, `>|/dev/null` and `>&/dev/null` do not match.
- A real pipe still splits, also after an escaped or quoted `>`.

## Non-goals

- The zsh-only forms `>&|f`, `>>&f` and `>!f`.
- The zsh numeric glob before a pipe, as in `ls <->|tee f`. The parser cannot know
  which shell runs the line. In bash and dash, the same text is `<-` and `>|tee`.
- The escape character `^` of `cmd.exe`. The parser reads POSIX shell text.
- `&>f cmd` in dash, which runs `cmd`. See "Proposed follow-up".
- `tee $(cmd 2>&1)/.git/config`. The guard misses this write today also.
- Here-document text, which the split reads as commands.

## Anti-goals

- A change to the public types. `RedirectOp` is exhaustive, so a new variant is a
  breaking change.
- A question for a usual descriptor copy, such as `$(cmd 2>&1)/.git/config`.

## Approaches

- **A. Correct the two parser functions (proposed).** The public API keeps its
  shape. `split_operators` and `resolve_all` give a different result for these
  lines. All callers get the correct result.
- **B. Correct only the guard path.** The public results do not change, but the
  crate then has two split functions. The public result also stays wrong: a
  `DenyRule` and `BashTool` see `/etc/passwd` as a program.
- **C. Add a `Clobber` variant to `RedirectOp`.** This is more exact, but it is a
  breaking change, and the guard treats the variant the same as `Out`.

## Design

All code changes are in `crates/paigasus-helikon-core/src/command_match.rs`.

### `split_operators`

1. Keep the index that comes directly after the last unquoted, unescaped `>`. Use an
   `Option<usize>` with the start value `None`, so that `|a` still splits.
2. A `|` at that index is part of the redirect. Continue after it. This also covers
   `N>|` and `>>|`.
3. The `&` branch uses the same index in place of `bytes[i - 1] == b'>'`. So
   `echo \>& rm -rf /` now splits. Today the guard misses that `rm`. This is a small
   addition to the ticket, because both branches need the same test.
4. `&>` is a redirect only when no `|` follows it. `&>|` splits at the `&`, as dash
   reads it. The second part is then `>|f cmd`. bash refuses `&>|`, and the zsh write
   still matches. Without this rule, `echo x &>|f rm -rf y` has only the program
   `echo`, so an allow rule accepts a line that runs `rm`.
5. `>||` gives the redirect `>|` and then a pipe. `>|&` gives `>|` and then `&`. Both
   are syntax errors in the shell.

### `parse_redirect`

1. After `>` or `>>`, skip one `|`. The operation stays `Out` or `Append`.
2. After `>&`, read the word and calculate its candidates with `closer_candidates`.
   - No candidate, or the **first** candidate is a descriptor: give one `FdDup` with
     an empty target, as today.
   - Any other word: give one `Out` for each candidate, as for `>`.
3. A descriptor is `-`, or one or more ASCII digits with an optional `-` after them.
4. The check uses the first candidate, because it is the text before the closer. In
   `$(cmd >&2)/.git/config` the word is `2)/.git/config`, and the first candidate is
   `2`. A check of the full word gives a question without need.
5. The number before `>&` does not change the result. `2>&f` is an error in bash, but
   zsh writes the file.

### The markup rule of SMA-966

The rule is still necessary. Without it, the here-document line
`<string>/usr/bin/python3</string>` asks. The closing-tag condition is also still
necessary. `>|` no longer cuts a line, but other
causes stay: `</dev/null >/etc/passwd A=${x%>;*}`, a CR byte at the end, and
`env -u # >`. Only the doc comment of `looks_like_markup` changes:

- Remove the `>|b` examples and use `A=${x%>;*}`.
- `</dev/null >/etc/passwd </x>|b` now matches.
- Say that a write that ends with a closing tag is still missed, for example
  `</dev/null >/etc/passwd A=${x%</x>;*}`.

### Doc comments

Update `split_operators`, `RedirectOp::Out`, `RedirectOp::Append`,
`RedirectOp::FdDup` and `Redirect::target`.

### Which results change

- **Allow rules and the `BashTool` allow list.** `echo x >|out.txt` has the one
  program `echo`. Today `out.txt` is a second program, so an allow rule for `echo`
  does not match and `BashTool` refuses the line. Both now accept it, the same as
  `echo x >out.txt`. The guard runs before the allow rules, so a protected target
  still asks.
- **Deny rules.** A `DenyRule` for `rm` matches `echo x >|rm` today. It stops to
  match. The shell writes a file with the name `rm` and does not run it.
- **`rm` guard.** `echo x >|rm -rf /` stops to match. The shell runs only `echo`.
- **New and correct.** `tee >|log /etc/passwd`, `rm >|log -rf /` and
  `>|log rm -rf /` match. Today `log` is the program of the second part. A `DenyRule`
  for `rm` also matches `>|log rm x`.
- **The `\>&` split.** An `AllowRule` for `echo` stops to match `echo \>& cat`. The
  guard stops to match `tee \>& /etc/passwd`. Both are correct: the shell runs
  `/etc/passwd` as a command and does not write it.
- **Lost, and the shell does the dangerous part.** These are contrived:
  - ``rm -rf ~/`ls >|f` `` matches today only because the split cuts the backticks.
    The form with `>f` is missed today.
  - `zsh -c 'ls <->|tee /etc/passwd'`. See "Non-goals".
  - `echo ^>|rm -rf x` in `cmd.exe`, for the deny rules and the allow lists. This is
    not tested on Windows. `echo ^>& rm -rf x` has this gap today.
- **New without need, in here-document text.** The result is a question, which is a
  deny when no `ApprovalHandler` is set. The line `> .env` has this limit today.
  - `>|.env` and `<br>|/etc/x`.
  - A Mermaid edge label, such as `A -->|.env| B`. This is the most probable case.
  - A compact table row, such as `|<code>/etc/hosts</code>|<code>0644</code>|`.
- **New without need, with joined text.** `cat $(cmd >&/dev/null)/x` asks, as
  `cat $(cmd &>/dev/null)/x` does today.
- **Usual commands that start to ask.** None is known. `>&/dev/null` is in the device
  allowlist.

## Tests

Write the "must match" tests first and see them fail.

Guard tests in `permission.rs`:

- **Must match, and is missed today:** `echo x >|/etc/passwd`, `echo x >| /etc/passwd`,
  `echo x 1>|/etc/passwd`, `echo x>|.env`, `>|/etc/passwd`, `>|.env`,
  `FOO=1 >|/etc/passwd`, `echo x >>|/etc/passwd`, `echo x &>|/etc/passwd`,
  `echo x >&/etc/passwd`, `echo x >& /etc/passwd`, `echo x 1>&/etc/passwd`,
  `echo x >&"/etc/passwd"`, `echo x >&.env`, `>&/etc/passwd`, `>&.env`,
  `bash -c 'echo x >|/etc/passwd'`, `bash -c 'echo x >&/etc/passwd'`,
  `(echo x >&/etc/passwd)`, `$(echo x >|.env)`, `echo \>& rm -rf /`,
  `echo x &>|f rm -rf /`, `tee >|log /etc/passwd`, `rm >|log -rf /`,
  `>|log rm -rf /`, `</dev/null >/etc/passwd </x>|b`.
- **Must match as today:** `echo x >|/dev/null | tee /etc/passwd`,
  `echo \>|tee /etc/passwd`, `echo ">"|tee /etc/passwd`, `|tee /etc/passwd`.
- **Known limit, matches without need:** here-documents with the lines
  `A -->|.env| B` and `<br>|/etc/x`, and `cat $(cmd >&/dev/null)/x`.
- **Known limit, missed:** ``rm -rf ~/`ls >|f` `` and
  `zsh -c 'ls <->|tee /etc/passwd'`.
- **Must not match:** `cmd 2>&1`, `cmd >&2`, `cmd >&-`, `cmd 2>&1-`, `>&2`,
  `(cmd >&2)`, `` `cmd >&2` ``, `cat $(cmd 2>&1)/.git/config`, `echo x >|/dev/null`,
  `>|/dev/null`, `echo x >&/dev/null`, `>&/dev/null`, `(cmd >&/dev/null)`,
  `echo x >|out.txt`, `echo x >&out.txt`, `echo x >&$fd`, `echo x >|rm -rf /`.

Split tests in `command_match.rs`:

- `echo x | tee y` gives two segments. `a>b|c`, `cmd 2>&1|tee y`, `echo \>|cat`,
  `echo ">"|cat` and `echo \>& cat` also give two.
- `echo x >|f`, `echo x 2>|f` and `echo x >&f` give one segment.
- `echo x >|f|cat` gives `echo x >|f` and `cat`.
- `echo x &>|f` gives `echo x` and `>|f`. `|a` gives `a`.

Parser tests in `command_match.rs`:

- The operation and the target for each form, and `FdDup` with an empty target for
  each descriptor form and for `>&` with no word.

Rule tests:

- `permission.rs`: an `AllowRule` for `echo` matches `echo x >|out.txt`. It does not
  match `echo x &>|f rm y` or `echo \>& cat`. A `DenyRule` for `rm` does not match
  `echo x >|rm`, and it matches `>|log rm x`.
- `paigasus-helikon-tools/tests/bash.rs`: a `BashTool` with the allow list `echo`
  permits `echo x >|out.txt`. Add `#[cfg(unix)]`.

All tests of SMA-964, SMA-965 and SMA-966 must pass without a change.

## Documentation

`docs/book/src/concepts/permissions-guardrails-hooks.md`, in the limits:

- Replace "`>|` and `>&file` are not matched as writes" with the zsh-only forms and
  the zsh numeric glob.
- Say that the parser does not read the syntax of `cmd.exe`, such as `^`.
- Add the Mermaid line to the item about here-document text.

The crate READMEs do not describe this parser, so they need no change.

## Proposed follow-up

dash has no `&>`. It reads `echo x &>f rm -rf /` as `echo x &` and `>f rm -rf /`, and
it runs `rm`. A test with a harmless command in dash confirmed this. The guard, the
deny rules and the allow rules see only `echo`. `BashTool` starts `sh`, which is dash
on Debian and Ubuntu. This gap is older and needs its own ticket, because bash reads
the same text as a redirect.

## Release

Type `fix(core)`. No manual version bump. The public types do not change. The branch
is on top of the SMA-966 branch. After the squash merge of PR #502, move it to `main`
with `git rebase --onto`. Do not merge `main` into it.
