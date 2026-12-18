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
- Each command that the dot-path rule matches today still matches.

## Non-goals

- Full parsing of command substitution.
- Arguments. `$(echo x | tee /dev/null)` has the same defect through the `tee`
  argument `/dev/null)`. The ticket limits the fix to redirect targets. This
  needs a separate issue.
- The path form of `>&` (`cmd >&/etc/x`) and `>|`. These are older gaps.

## Anti-goals

- A change to program names, arguments or the parse position. `BashTool` and the
  allow and deny rules use the program names. A changed word could open a bypass.
- A breaking change. `Redirect` and `ResolvedCommand` are public and have public
  fields, so a new field is breaking.

## Design

All parser changes are in `crates/paigasus-helikon-core/src/command_match.rs`.

1. **The word reader records markers.** It records the offset of each `(`, `)`
   and backtick that has no quote and no escape. `read_word` gives the same word
   and the same end index as today.
2. **The redirect reader finds the first closer in the word.**
   - `)` is a closer when no `(` before it in the same word is open. So the `)`
     in `> $(mktemp)` and in `> $(pwd)/.git/config` stays in the target.
   - A backtick is a closer when the word has an odd number of unquoted
     backticks. The first one is then the closer. With an even number, the
     backticks are pairs, as in `` > `pwd`/.git/config ``, and all stay.
   - The first closer of the two kinds applies.
3. **The target is the text before the closer.** An empty target gives no
   redirect, as today.
4. **The text from the closer to the end of the word is the tail.** When the tail
   has a character other than `)` and backtick, the parser gives a second
   `Redirect` with the same `op`. Its target is the tail, with the closer as the
   first character: `)/.git/config`.
5. **The parse continues at the end of the word, as today.**

The doc comment of `Redirect::target` states rules 3 and 4.

### Why the tail stays

Today the guard matches these commands only because the closer does not stop the
target:

- `echo x | tee $(git rev-parse --show-toplevel 2>/dev/null)/.git/config`
- `echo x > $(git rev-parse --show-toplevel 2>/dev/null)/.git/config`

Both are real writes to `.git`. If the parser drops the tail, the guard misses
them. The tail starts with a closer, so it cannot match the prefix rule:
`ls $(brew --prefix 2>/dev/null)/bin` does not match. The dot-path rule compares
path components, so it still finds `.git`.

The cost: a read such as
`cat $(git rev-parse --show-toplevel 2>/dev/null)/.git/config` still asks, as it
does today.

### Known remaining limits

- A closing backtick and an opening backtick in one word look like a pair:
  `` `x 2>/dev/null`/`date +%s` `` still asks, as today.
- Control operators in a substitution still split the command.

## Approaches

- **A. Cut the target, keep the tail (picked).** Small and local. No catch is
  lost. The public result can contain a second entry that is not a real target.
- **B. Cut the target, drop the tail.** This is the fix in the ticket notes. It is
  simpler, but the guard loses the two commands above.
- **C. Trim a trailing `)` in `permission.rs`.** The quotes are gone there, so
  `> "/etc)"` is not distinct from `> /etc)`. This breaks an acceptance criterion.
- **D. Parse substitutions.** Correct, but out of scope.

## Tests

- `command_match.rs`: the exact redirects for each row of the ticket table, the
  quoted and escaped closers, `$(mktemp)`, paired backticks, nested closers
  (`$(a $(b 2>/dev/null))`), and the tail. One test asserts that program names and
  arguments do not change for a command with glued text after the closer.
- `permission.rs`: the match result for each row, `$(echo x > /etc/passwd)`, the
  `brew --prefix` command, the two `.git` commands, and `(echo x > .env)`.

## Documentation

Update the limit in `docs/book/src/concepts/permissions-guardrails-hooks.md`. It
says that tokens in a substitution are not inspected. State that the guard checks
redirect targets there, and that a target stops at the closer. The crate READMEs
do not describe this parser, so they need no change.

## Release

Type `fix(core)`. No manual version bump. release-plz makes the patch release.
