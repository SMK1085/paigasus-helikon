# SMA-966: check a redirect that has no command word

Linear: SMA-966. Related: SMA-964 and SMA-965 (both merged).

## Intent

The shell opens a redirect target for writing also when there is no command word.
So `>/etc/passwd` empties the file. The destructive-command guard does not see
this redirect, because the parser drops a segment without a program.

A probe on the base commit (`2a03dbf9`) confirmed each row of the ticket table.
These forms have the same gap: `>.env`, `>>/etc/passwd`, `&>/etc/passwd`,
`2>/etc/passwd`, `sudo >/etc/passwd`, `sudo -u root >/etc/passwd`,
`echo x | >/etc/passwd` and `bash -c '>/etc/passwd'`.

## Goals

- The guard matches these commands, for protected system paths and for protected
  dot paths.
- `>/dev/null` without a command word does not match.
- The allow rules, the deny rules and `BashTool` give the same results as today.

## Non-goals

- Full parsing of command substitution.
- The operators `>|` and `>&file`. See "Known remaining limits".

## Anti-goals

- A change to the output of `resolve_command` or `resolve_all`, or to the fields of
  `ResolvedCommand`. They are public API of `core`.
- A lost match. This change only adds matches.

## Approaches

- **A. Crate-private segment without a program (proposed).** The internal parser
  keeps the segment, and only the guard sees it. The public functions filter it
  out. The public API and its results do not change.
- **B. `resolve_command` returns a `ResolvedCommand` with an empty program.** The
  code is smaller, but the public result changes. `BashTool` with an allow list
  starts to deny `ls; >out.txt`, with the message "command `` is not in the allow
  list". An `AllowRule` for `ls` stops to match that line. The ticket says that
  lines with a command word keep their results.
- **C. A second scan for redirects in the guard.** The parser does not change, but
  there are two parse paths. They can get out of step, also for `bash -c`.

## Answer to the open question (proposal)

The allow and deny rules continue to drop a segment that has no program name.

- A segment with only redirects and assignments runs no program.
- The rules do not inspect redirects today. An `AllowRule` for `echo` already allows
  `echo x >out.txt`. So `echo x; >out.txt` gives no new power.
- The guard runs before the allow rules, so a protected target still asks.

Results that stay as they are:

| Command | `AllowRule` for `ls` | `BashTool`, allow list `ls` |
| -- | -- | -- |
| `ls; >out.txt` | allows | permits |
| `>out.txt` | does not match | permits |

The last cell is a small inconsistency of today: the two layers differ when a line
has no program at all. For the same reason, an empty `BashTool` allow list permits
`>out.txt`. This change does not touch it.

**A gap that this change does not close.** The parser also drops a segment that has
only a wrapper, and such a segment can run a program. An `AllowRule` for `echo`
allows `echo 'id' | sudo -s`, which gives the text to a root shell. A `DenyRule` for
`sudo` does not match `sudo -s`. The reason above does not apply to these segments.
The ticket requires the current results, so this is a proposed follow-up ticket.

## Design

### Parser (`command_match.rs`)

1. `resolve_segment` uses one exit when no words remain, in place of the two exits
   of today.
   - The segment looks like a markup line: return `None`, as today (see rule 5).
   - The segment has redirects: return a `GuardCommand` with an empty program, no
     arguments, no candidates and the redirects.
   - The segment has no redirects: return `None`, as today. This includes the empty
     segment, `FOO=1`, `sudo` and `</etc/passwd`.
2. An empty `program` is a safe marker for "no command word". `tokenize` drops empty
   words, so a real program is never empty. Put this rule in the doc comment of
   `GuardCommand`, with a private method `has_program`.
3. One private method, `GuardCommand::into_public`, returns
   `Option<ResolvedCommand>`. It gives `None` for an entry without a program.
   `resolve_command` and `resolve_all` both use it.
4. `enclosed_arg` is `None` for such an entry. Only the `rm` check reads it.
5. **Markup lines (proposed addition).** The operator split treats each line of a
   here-document as a command. So `<string>/usr/bin/python3</string>` in a plist
   looks like a redirect to `/usr/bin/python3`. It does not match today, and without
   this rule it starts to match. A segment without a command word stays `None` when
   all of these are true:
   - It starts with `<`.
   - It ends with `>`.
   - It ends with a closing tag: the text after the last `</` has no `/`, space or
     tab.
   - Its last word is an empty redirect target.

   The closing tag is required. The operator split can cut a command that writes,
   so that it ends with `>`. Examples are `</dev/null >/etc/passwd >|b`,
   `</dev/null >/etc/passwd </dev/null >|b` and
   `</dev/null >/etc/passwd A=${x%>;*}`. Such a command does not end with a closing
   tag, so it still matches. The last condition keeps
   `</dev/null >/etc/passwd >""`, which does write. One contrived form is still
   missed: `</dev/null >/etc/passwd </x>|b`.

The `bash -c` re-entry needs no change. The inner command takes the same path.

### Guard (`permission.rs`)

No logic change. `bash_writes_matching` already reads the redirects of each entry.
The `rm`, `tee` and `dd` checks compare the program name, so they ignore an empty
one.

### Which matches change

- **Lost:** none.
- **New and correct:** the commands in "Intent", `A=$(date >/etc/passwd)` and
  `env >.env`. `env` is a wrapper for the parser, so a line with only `env` has no
  command word. This can be a usual command, and it starts to ask.
- **New and correct:** `bash -c '>/dev/tcp/localhost/80'`, a usual port probe. It
  starts to ask, as the form with `echo >` does today.
- **New without need:** a here-document line that starts with `>` and a protected
  path, for example a Markdown quote `> .env`. The operator split treats each line
  of a here-document as a command. A quote with more text, such as
  `> .env is a file`, matches today already.
- **New without need:** an assignment from a substitution with a redirect and joined
  text. The usual form is `JOBS=${JOBS:-$(nproc 2>/dev/null)}`. Another one is
  `A=$(cmd 2>/dev/null)/src`. The same happens today with a command word, for
  example `export JOBS=${JOBS:-$(nproc 2>/dev/null)}`. `A=$(cmd 2>/dev/null)` does
  not match, and neither does the form in double quotes.
- **New without need:** markup that rule 5 does not cover, for example
  `BASE=<root>/usr/share`, or a line without a closing tag, such as
  `<br>/etc/x<br>`.
- **New without need:** a here-document line with an HTML entity, for example
  `<a href="x">/etc/foo&amp;bar</a>`. The operator split cuts it at `&`.

An extra question is the safe result. `Ask` becomes a deny when no
`ApprovalHandler` is set.

### Known remaining limits

These gaps are older, and they apply also to lines with a command word:

- `echo x >|/etc/passwd` is missed. The operator split cuts the line at the `|`.
- `echo x >&/etc/passwd` is missed. The parser reads `>&` as a descriptor copy.

Both are proposed as one follow-up ticket.

Here-document text is read as commands. This is also older.

## Tests

Write the "must match" tests first and see them fail.

Guard tests in `permission.rs`:

- **Must match, and is missed today:** `>/etc/passwd`, `> /etc/passwd`,
  `FOO=1 >/etc/passwd`, `ls; >/etc/passwd`, `>.env`, `FOO=1 >.git/config`,
  `>>/etc/passwd`, `&>/etc/passwd`, `2>/etc/passwd`, `sudo >/etc/passwd`,
  `sudo -u root >/etc/passwd`, `echo x | >/etc/passwd`, `bash -c '>/etc/passwd'`
  `>/dev/null >/etc/passwd`, `env >.env`, `A=$(date >/etc/passwd)`,
  `</dev/null >/etc/passwd`, `</dev/null >/etc/passwd >""`,
  `</dev/null >/etc/passwd A=${x%>;*}`, `</dev/null >/etc/passwd >` with a CR byte,
  `</dev/null >/etc/passwd env -u # >`, `</dev/null >/etc/passwd >|b`,
  `</dev/null >/etc/passwd </dev/null >|b`, `</dev/null >/etc/passwd </dev/null >`
  with a CR byte, `</dev/null >/etc/passwd </dev/null env -u # >`,
  `</dev/null >/etc/passwd A="</" >|b` and `>/etc/passwd <<EOF`.
- **Must match as today:** `echo x >/etc/passwd`.
- **Must not match:** `>/dev/null`, `FOO=1 2>/dev/null`, `ls; >/dev/null`,
  `>out.txt`, `</etc/passwd`, `>&2`, `FOO=1`, `sudo`, `A=$(cmd 2>/dev/null)`
  and a here-document with the line `<string>/usr/bin/python3</string>`.
- **Known limit, matches without need:** `JOBS=${JOBS:-$(nproc 2>/dev/null)}`,
  `A=$(cmd 2>/dev/null)/src`, and a here-document with the line `> .env` or
  `<br>/etc/x<br>`. A separate
  test records them, so that a later change is visible.

Parser tests in `command_match.rs`:

- `resolve_command` gives `None` for `>/etc/passwd`, `FOO=1 >/etc/passwd` and
  `sudo >/etc/passwd`. The existing test for `"   "` stays.
- `resolve_all("ls; >/etc/passwd")` gives only `ls`.

Rule tests:

- `permission.rs`: an `AllowRule` for `ls` matches `ls; >out.txt` and does not match
  `>out.txt`. A `DenyRule` for an empty program name does not match `>out.txt`.
- `paigasus-helikon-tools/tests/bash.rs`: a `BashTool` with the allow list `echo`
  permits `echo ok; >out.txt`. Add `#[cfg(unix)]`, as for the other tests there.

`argument_candidates_do_not_change_the_public_result` compares the guard and the
public results entry by entry. It has no command without a program, so it must pass
without a change.

## Documentation

`docs/book/src/concepts/permissions-guardrails-hooks.md`:

- In "Writes to protected system paths", say that a redirect without a command word
  also counts, for example `>/etc/passwd`. Say the same in the section about the
  `.git`/`.ssh`/`.env` write breaker.
- In the limits, add `>|` and `>&file`, here-document text, and the `JOBS` form.

The doc comment of `resolve_command` must say that it returns `None` for a segment
without a program.

The crate READMEs do not describe this parser, so they need no change.

## Release

Type `fix(core)`. No manual version bump. No public API change.
