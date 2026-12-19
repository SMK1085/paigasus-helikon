# SMA-964: end a redirect target at the closer of its substitution

Linear: SMA-964.

## Intent

The destructive-command guard asks for approval on `ls $(find . 2>/dev/null)`.
The redirect parser reads the target as `/dev/null)`. This is not a safe device,
but it is under `/dev`. The same error hides a real write: the guard does not
match `echo $(cat x > /etc)`, because `/etc)` is not `/etc`.

## Goals

- The guard does not match rows 1 to 3 of the ticket table (`$( )`, `( )`,
  backticks with `2>/dev/null`).
- The guard matches `echo $(cat x > /etc)` and `$(echo x > /etc/passwd)`.
- A quoted or escaped `)` or backtick stays part of the target.
- A match of today is lost only when nothing but closers follow a safe device.

## Non-goals

- Full parsing of command substitution.
- Arguments of `tee` and `dd`. They have the same defect in both directions:
  `$(echo x | tee /dev/null)` asks, and `(echo x | tee .env)` does not. The ticket
  limits the fix to redirect targets. This needs a separate issue.
- The path form of `>&` (`cmd >&/etc/x`) and `>|`. These are older gaps.

## Anti-goals

- A change to program names, arguments or the parse position. `BashTool` and the
  allow and deny rules use the program names. A changed word could open a bypass.
- A breaking change. `Redirect` and `ResolvedCommand` are public and have public
  fields, so a new field is breaking.

## Design

All parser changes are in `crates/paigasus-helikon-core/src/command_match.rs`.
They apply to `Out` and `Append` redirects only. `FdDup` and `<` do not change.

1. **The word reader records markers.** A marker is a `(`, `)` or backtick with no
   quote and no escape. Its offset is the length of the output text before the
   character goes in. A source offset is wrong, because the reader removes quotes.
   `read_word` gives the same word and the same end index as today.
2. **A closer is an unpaired marker.**
   - `)` is a closer when no `(` before it in the same word is open. So the `)` in
     `> $(mktemp)` and in `> $(pwd)/.git/config` is not a closer.
   - Backticks have no closer when their number in the word is even, as in
     `` > `pwd`/.git/config ``. When the number is odd, the last backtick is the
     closer if it is at the end of the word. If not, the first one is the closer.
3. **Trim.** Remove closers from the end of the word until the last character is
   not a closer. The result is the trimmed word. Count the markers again after
   each step. The run time must be linear, because the model supplies the command.
4. **Report.**
   - No closer in the trimmed word: one redirect, with the trimmed word.
   - A closer in the trimmed word: one redirect with the text before the first
     closer, then one with the full trimmed word. Both have the same `op`.
   - An empty text gives no redirect. An empty text before the closer does not
     remove the second redirect.
5. **The parse continues at the end of the word, as today.**

| Word | Reported targets |
| -- | -- |
| `/dev/null)` | `/dev/null` |
| `/etc)` | `/etc` |
| `$(mktemp)` | `$(mktemp)` |
| `/dev/null)/.git/config` | `/dev/null`, `/dev/null)/.git/config` |
| `/dev/null)/.env)` | `/dev/null`, `/dev/null)/.env` |
| `` /dev/tty`printf `` | `/dev/tty`, `` /dev/tty`printf `` |

The doc comments of `Redirect::target` and `ResolvedCommand::redirects` state that
one redirection can give two entries. The second is a conservative candidate, not
a parsed target.

### Why the full word stays

Today the guard matches these real writes only because the closer does not stop
the target:

- `echo x | tee $(git rev-parse --show-toplevel 2>/dev/null)/.git/config`
- `echo x > $(git rev-parse --show-cdup 2>/dev/null).git/hooks/pre-commit`
- `echo x > $(true 2>/dev/null)/etc/passwd`

If the parser reports only `/dev/null`, the guard misses all of them. With the full
word, a match of today is lost only when nothing but closers follow a safe device.
That is the false report of the ticket.

The cost: text that is joined to the closer still asks, as today. Examples are
`ls $(brew --prefix 2>/dev/null)/bin` and
`cd $(git rev-parse --show-toplevel 2>/dev/null)/src`.

### Known remaining limits

- The output of a substitution is not known. `echo x > $(echo /etc/passwd 2>/dev/null)`
  matches today by accident, through `/dev/null)`. It stops matching. For the
  parser it looks the same as the false report of the ticket. Without
  `2>/dev/null` it does not match today either.
- An opening backtick with a space directly after it looks like a closer.
  `` echo x > /dev/tty` printf S0` `` matches today and stops matching. `/dev/tty`
  is the only safe device that becomes another device with more text. A reliable
  rule needs the context before the segment, and the operator split removes it.
- Text that is joined to the closer still asks (see above).
- A closing and an opening backtick in one word look like a pair:
  `` `x 2>/dev/null`/`date +%s` `` still asks, as today.
- An escaped closer of a nested backtick substitution stays in the target:
  `` `echo \`find . 2>/dev/null\`` `` still asks, as today.
- A substitution in double quotes is one word. Its redirects are not inspected.

## Approaches

- **A. Report the cut target and the full word (picked).** Small, local and
  conservative. One redirection can give two entries.
- **B. Report only the cut target.** This is the fix in the ticket notes. The
  `brew` and `cd` commands stop asking, but the guard loses the three writes above.
- **C. Report the cut target and a tail that cannot match the prefix rule.** The
  first version of this spec. The `brew` and `cd` commands stop asking. The guard
  loses `$(true 2>/dev/null)/etc/passwd`, and the tail needs more special rules.
- **D. Trim a trailing `)` in `permission.rs`.** The quotes are gone there, so
  `> "/etc)"` is not distinct from `> /etc)`.
- **E. Parse substitutions.** Correct, but out of scope.

## Tests

Parser tests in `command_match.rs`:

- The exact redirects for each row of the ticket table and of the table above.
- Quoted and escaped closers, for `)` and backtick.
- `$(echo x > "/etc"/passwd)` (offsets after quote removal) and a non-ASCII target.
- `2>>/dev/null)` and `&>/dev/null)`. `2>&1)` stays a `FdDup` with no target.
- Nested closers: `$(a $(b 2>/dev/null))`.
- Program names and arguments stay the same with text joined to the closer.

Guard tests in `permission.rs`:

- **Must not match:** rows 1 to 3, 5 and 6 of the ticket table, `> "/etc)"`,
  `diff <(sort a 2>/dev/null) <(sort b 2>/dev/null)`, and
  `bash -c 'ls $(find . 2>/dev/null)'`.
- **Must match, and is missed today:** `echo $(cat x > /etc)` and
  `(echo x > .env)`.
- **Must match as today:** `$(echo x > /etc/passwd)`, the three writes above,
  `(echo x > $(git rev-parse --show-toplevel 2>/dev/null)/.env)`,
  `echo x > $(echo /etc 2>/dev/null)/passwd`,
  `` echo x > /dev/tty`printf S0` ``, `` echo x > `pwd`/.git/`date +%s` `` and
  `echo x > /dev/null\)`. Run this table on the old parser also, to prove the
  baseline.

## Documentation

Update the limit in `docs/book/src/concepts/permissions-guardrails-hooks.md`. State
these facts:

- The guard checks redirect targets in an unquoted substitution or subshell.
- It does not inspect a substitution in double quotes.
- Program names and arguments in a substitution are not resolved, for example
  `$(rm -rf /)`.
- Text that is joined to a substitution with a `/dev/null` redirect can ask.

The crate READMEs do not describe this parser, so they need no change.

## Release

Type `fix(core)`. No manual version bump. release-plz makes the patch release.
