# Read `>&-word` also as zsh reads it

Issue: SMA-1031. Baseline: `main` at `0ab3e708`. It continues SMA-1022 (PR #532).

## Intent

A deny rule and the guards must find the command that the shell runs. The matcher does not know
which shell runs the line, so it must read each meaning that a shell gives to the text.
`>&-ls touch c` has two meanings, and the rewritten text has only one of them.

## Present behaviour (measured on `0ab3e708`)

| Shell | `>&-ls touch c` | `<&-ls touch c` |
| -- | -- | -- |
| bash 3.2, bash 5.3 | closes the descriptor and runs `ls touch c` | the same |
| zsh 5.9 | writes to the file `-ls` and runs `touch c` | error, runs nothing |
| dash | syntax error | syntax error |

The same applies to `>& -ls`, `2>&-ls`, `>&-1`, `>&--x`, `>&-'a b'` and `>&-$(echo a b)`. All shells
agree on a `-` that is a full word: `>&- x`, `>&-;x`, `>&-<f x`.

The source text has the zsh meaning, because the parser takes `-ls` as the target. So `>&-ls rm x`
alone is a match. When another form on the line makes the source text wrong, only the rewritten text
is left, and that has the bash meaning:

| Line | zsh runs | Names today |
| -- | -- | -- |
| `<&1 >&-ls rm -rf /` | `rm` | `1`, `ls` |
| `X=$(echo a b) >&-ls rm -rf /` | `rm` | `a`, `ls` |
| `<&1 >&-ls bash -c 'rm -rf /'` | `rm` | `1`, `ls` |
| `<&1 2>&-ls tee /etc/passwd` | `tee` | `1`, `ls` |
| `>! ls >&-ls touch c` | `touch` | `ls`, `ls`, `ls` |

A deny rule and the destructive guard miss the first four lines, and also `>! ls >&-ls rm -rf /`. An
allow rule for `ls` matches the last line.

The privilege guard already matches `<&1 >&-ls sudo id`, because it also reads the text after a copied
descriptor. It misses `X=$(echo a b) >&-ls sudo id` and `>! ls >&-ls sudo id`.

The risk is for each line that zsh reads:

- a backend that runs zsh, also when `sh` is a link to zsh (measured: the same results);
- a payload on each backend, when the host has zsh: `zsh -c '<&1 >&-ls rm -rf /'` gives `zsh`, `1`, `ls`
  today. An allow rule is safe there, because each line with a `zsh` gives `None`.

`>&-ls` alone runs no `ls` in zsh. zsh runs `$NULLCMD` (by default `cat`) and writes its output to the
file `-ls`.

## Goals

- A deny rule for `rm` and the destructive guard match the first three lines. The destructive guard
  matches the fourth. An allow rule for `ls` does not match the fifth.
- **No match is lost**, compared with the baseline, for a deny rule and for each guard.
- **No `None` becomes `Some`** in `resolve_for_allow`.
- The work stays linear in the length of the line.
- The changelog statements are correct for bash and zsh.

## Non-goals

- Other differences between the shells. The limits of the SMA-1022 design stay.
- A named descriptor before `>&-word`: `{fd}>&-ls rm x`. zsh gives an error. But see "Changed results".
- `<&-word`: zsh gives an error, so there is no second meaning.

## Approaches

1. **One more rewritten text with the zsh meaning (chosen).** It is only added, so no match can be
   lost. Cost: a line with a `>&-word` is read one more time in each comment mode.
2. **One text for each shell**: a zsh text (`>!` is an operator, `>&-word` is a file) and a bash text.
   This is cleaner, and there is no additional text. But today the first rewritten text mixes the two:
   it reads `>!` as zsh does and `>&-word` as bash does. For `>! f >&-rm -rf /` only this mix gives
   `rm`. No shell runs `rm` there, but the match goes away, and the issue forbids that.
3. **Only name the limit in the book and the rustdoc.** The issue permits this. But the correction is
   small, and a known hole in a guard is worse than one more text.

## Design

### The rewrite (`redirect_rewrite.rs`)

`Bang` becomes an enum for the full line, because one shell runs the full line:

```rust
/// Which meaning to give to the two forms that the shells read differently:
/// `>! f x` and `>&-f x`.
pub(super) enum Meaning {
    /// The `!` is a part of the operator, as in zsh, and the `-` ends the redirect,
    /// as in bash. No shell reads both in this way. It is there because it can give a
    /// match that the other texts do not give.
    BangOperatorDashCloses,
    /// The `!` is the file, and the `-` ends the redirect, as in bash.
    BangIsFile,
    /// The `!` is a part of the operator, and the word with the `-` is the file, as
    /// in zsh.
    DashWordIsFile,
}

/// The result of `rewrite`.
pub(super) struct Rewritten<'a> {
    pub(super) text: Cow<'a, str>,
    /// The scan removed a `!`, so `BangIsFile` can give another text.
    pub(super) removed_bang: bool,
    /// The scan put a space after the `-` of a `>&`, so `DashWordIsFile` can give
    /// another text.
    pub(super) split_dash_word: bool,
}
```

- `BangOperatorDashCloses` gives exactly the text of today's `Bang::Operator`, and `BangIsFile` that of
  `Bang::File`.
- With `DashWordIsFile`, `read_copy` makes no edit after the `-` of a `>&`. The scan continues at the
  `-` as the target. The parser already reads `>&-ls`, `>& -ls` and `>&-_` as a redirect with a target.
- `<&-word` keeps the edit in each meaning.
- `read_copy` makes no edit before a backtick or a `(`, as today. So ``<&1 >&-`a b` x`` sets no mark. Its
  text already has the zsh meaning.

### The readings (`command_match.rs`)

`readings` adds the texts of `DashWordIsFile` last, when `split_dash_word` is true in one comment mode at
least. This is the rule of `removed_bang`. `add_texts` still
drops equal texts. The largest list grows from nine to twelve texts. The consumers do not change.

`<&1 >&-ls rm x` then gives:

1. `<&1 >&-ls rm x` (source)
2. `< 1 >&- ls rm x` (`BangOperatorDashCloses`: the bash meaning)
3. `< 1 >&-ls rm x` (`DashWordIsFile`: the zsh meaning)

### Changed results

- `<&1 >&-ls touch c` gives also `touch`. An allow list needs `1`, `ls` and `touch`.
- A deny rule for `rm` now matches `<&1 >&-echo rm x`, although bash only prints the text. `>&-echo rm x`
  alone is already such a match.
- `{fd}>&-ls rm x` gives also `rm`, because the scan removes the `{fd}` for each shell. No shell runs
  `rm` there. The match is harmless.
- **Accepted:** an allow rule for `ls` still matches `>&-ls`. In zsh, the line runs `cat` and writes a file
  whose name starts with `-`. An allow rule does not check redirect targets, and it permits `ls > f` too.

## Safety arguments

- **No lost match:** the texts of today stay the same and in the same order. The new texts come after
  them, and a deny rule or a guard matches when one entry matches.
- **No `None` becomes `Some`:** the text rules of the allow check read the source line. The checks on
  the entries refuse when one is a hit, so more entries can only refuse more.
- **Allow rules:** a rule needs a match of all entries. More entries make it narrower, except
  when the list was empty. That does not occur here: the words after the `-word` are the same in the
  bash text and in the zsh text. So when the zsh text has a program, the bash text has one too.
- **Linear:** the scan is the same, and the number of texts has a fixed limit.

## Tests

- `redirect_rewrite.rs`: a table with the three meanings of a line, and the marks: `<&1 >&-ls x`,
  `>& -ls x`, `2>&-ls x`, `>&-$(a b) x`, `>&-'a b' x`, `>! f >&-ls x`, `<&-ls x`, a continued line in `>&-ls`, and
  `>&-` in a comment, in quotes and in a substitution. `>&- x`, `>&-;x`, `>&-<f x` and ``>&-`a b` x`` set no
  mark. The linear-time test runs with each meaning.
- `command_match.rs`: the exact texts of `<&1 >&-ls x`, a line with twelve texts, a line in which only some
  comment modes have the `>&-word`, and the names of the lines of the issue. `None` stays for
  `X=$(echo a b) >&-ls touch c`.
- `permission.rs`, each a match for the deny rule and the destructive guard:
  - the first four lines of the table (the fourth only for the destructive guard) and
    `>! ls >&-ls rm -rf /`;
  - `zsh -c '<&1 >&-ls rm -rf /'`;
  - each form of `HIDING` directly before `>&-ls rm -rf /`, with no exception;
  - `>! f >&-rm -rf /`, which is a match today, and `{fd}>&-ls rm -rf /`.
- `permission.rs`, the privilege guard: `X=$(echo a b) >&-ls sudo id` and `>! ls >&-ls sudo id`. The line
  `<&1 >&-ls sudo id` is a regression case, because it is a match today.
- `permission.rs`, the allow rule: `ls` does not match `>! ls >&-ls touch c` and still matches `>&-ls`.
- `rewrite_compare.rs`: `>&-ls` goes into `MORE_FORMS`. `HIDING` and `FORMS` do not change, because
  `>&-ls` alone does not hide a command, and no shell runs `rm` in `>&-ls >&-rm -rf /`.
- **A comparison with the baseline**, also in `rewrite_compare.rs`. The present check compares only with the
  state before SMA-1022, so it cannot show the goal "no match is lost". The test switch of
  `readings` gets three values: all texts, no rewritten text, and no `DashWordIsFile` text. The last
  one is the baseline. For each generated line:
  - the list of texts without the new text is the start of the list with it;
  - `faults` between the two is empty;
  - at least 100 lines get a new name from the new text, so the check fails when the text is not added.
- `redirect_form_differential.rs`:
  - The three lines of the issue have the need `ZSH`. `MORE_LINES` gets a need for each line. With `Any`,
    the test would fail on Linux CI, which has no zsh.
  - Each form directly before and directly after `>&-ls `. `line()` keeps the text that a form needs
    around it (`fd=0; `, and the `E` at the end). We measured these 92 lines: zsh 5.9 runs `touch` in both
    orders for each form whose need is not bash. So those lines have the need `ZSH`. The other
    forms have no need, but when a shell runs `touch`, it must be a name.
  - macOS CI has zsh and checks these lines.
- `tools/tests/bash.rs`: no change. `BashTool` uses the same readings.

## Documentation

- `core/CHANGELOG.md`, section 0.9.11: correct the two statements.
  - `>&-ls`: bash runs only `ls`. zsh does not run `ls`: it runs `$NULLCMD` (by default `cat`) and writes
    to the file `-ls`.
  - `AllowRule::bash_command`: name the two examples, and not each line that hides a command.
- `tools/CHANGELOG.md`, section 0.6.6: the same general statement about the allow list. The issue does
  not name it, but it has the same error.
- `core/CHANGELOG.md`, Unreleased: the correction and an upgrade note about the additional name.
- The SMA-1022 design: correct the sentence "The line runs `ls` and no other program".
- Rustdoc of `readings` (twelve texts), `resolve_all` (more than one rewritten text), `resolve_for_allow`
  (the names of `<&1 >&-ls x`) and `DenyRule::bash_command` (the match without need for bash).
- `permissions-guardrails-hooks.md`: add `>&-word` to the two items about matches without need and
  about a descriptor or a file name as a program.
- No README names these forms. release-plz makes the version bumps.
