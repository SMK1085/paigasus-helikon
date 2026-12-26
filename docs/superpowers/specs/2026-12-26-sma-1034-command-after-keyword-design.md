# Read the command after a shell keyword or an opening parenthesis

Issue: SMA-1034. Baseline: `main` at `c894c7a7`. It continues SMA-1022 and SMA-1031.

## Intent

A deny rule and the destructive guard must find the command that the shell runs. Today they take the
first word of a segment as the program. When that word is a keyword, `!`, `{`, a `case` pattern, a
function head or an opening parenthesis, they miss the command after it. These are common forms, and
an agent writes them without a wish to hide something.

## Present behaviour

The issue has the table of missed lines. We ran each line, with `touch c` in the place of
`rm -rf /`, in bash 5.3, bash 3.2, zsh 5.9 and dash. **Each line of the table runs its command in all
four shells.** More forms that we measured:

| Line | bash 5.3 | bash 3.2 | zsh 5.9 | dash |
| -- | -- | -- | -- | -- |
| `if false; then :; elif touch c; then :; fi` | runs | runs | runs | runs |
| `set a; for i do touch c; done` | runs | runs | runs | runs |
| `case x in (x) touch c;; esac` | runs | runs | runs | runs |
| `case x in y) :;; a\|x) touch c;; esac` | runs | runs | runs | runs |
| `f () { touch c; }; f`, `f() (touch c); f` | runs | runs | runs | runs |
| `function f { touch c; }; f` | runs | runs | runs | no |
| `exec touch c` | runs | runs | runs | runs |
| `time -p touch c` | runs | runs | no | runs |
| `time -- touch c` | runs | no | no | runs |
| `coproc touch c` | runs | no | runs | no |
| `coproc N { touch c; }` | runs | no | no | no |
| `!(touch c)`, `if(true) then touch c; fi` | runs | runs | no | runs |
| `"if" touch c`, `\! touch c` | no | no | no | no |

The privilege guard already skips `(` and the words of `LEADING_WORDS`. It misses `case` branches,
function bodies, `$(sudo id)` and `time -p sudo id`.

`resolve_for_allow` gives `None` for each of these lines: `unread_scan` refuses each `(` and backtick
without quotes, and each keyword here is in `COMMAND_HIDERS`.

## Goals

- A deny rule for `rm` and the destructive guard match each line of the table in the issue, also
  `(rm -rf /)` and `$(rm -rf /)`, and the forms above that a shell runs.
- **No match is lost** for a deny rule and for each guard.
- **No `None` becomes `Some`** in `resolve_for_allow`. Each `Some` stays exactly the same.
- The work stays linear in the length of the line.
- One function knows the words before a command. The deny rules and all the guards use it.

## Non-goals

- A full shell parser. Sven decided on 2026-12-22 to extend the matcher and to add no parser.
- A command in a substitution that is not in command position. See approach 2.

## Approaches

1. **Skip the words before the command, at command position only (chosen).** For each segment, find
   the text after the keywords, openers, patterns and function heads at its start, and resolve that
   text too. It extends the function that the privilege guard has. It is only added.
2. **Take each substitution and subshell out of the line, at each position.** This also finds
   `echo $(rm -rf /)`. But the matcher reads the lines of a here-document as commands. So each
   backtick or `(` in the prose or the code of a here-document would become a command: a Markdown file
   with `` Do not run `rm -rf /` ``, or Python code with `f(env)` and a deny rule for `env`. Without an
   approval handler, the guard then denies the write of such a file. In double quotes the problem is
   larger, because `git commit -m "$(cat <<'EOF' … )"` is a usual form. To prevent this, the matcher must
   first know here-documents. That is a different task.
3. **Put the keywords into `WRAPPERS`.** Small, but a wrapper is also valid with quotes and after an
   assignment, and a keyword is not. It does not help for `(`, `case` and function heads, and it changes
   the entries that the allow check reads.

## Design

### A new module: `command_match/command_position.rs`

It takes `LEADING_WORDS` and `without_leading_words` from `privilege.rs`.

```rust
/// Finds the command of each segment of one text. It keeps the number of open
/// `case` commands, because a pattern such as `x)` has a meaning only there.
#[derive(Default)]
pub(super) struct CommandPosition { open_cases: usize }

impl CommandPosition {
    /// `segment` without the words that can come before its command. It borrows
    /// from `segment`, and it is `segment` itself when there is no such word.
    /// Call it for each segment of a text, in source order.
    pub(super) fn command_of<'a>(&mut self, segment: &'a str) -> &'a str;
}
```

`command_of` is a loop that only moves the start of the text forward. In each step it skips blanks and
then one of these, only when it has no quotes and no `\`:

| At the start | Skip |
| -- | -- |
| `(`, `$(`, `` ` `` | the opener |
| `{`, `!`, `if`, `then`, `elif`, `else`, `while`, `until`, `do` | the word |
| `exec` | the word |
| `time` | the word, and then a `-p` and a `--` |
| `coproc` | the word. Also the next word, when a `{` or a `(` comes after that word |
| `name()`, `name ()`, `()` | the function head |
| `function name`, `function name()` | the function head |
| `case word in` | these words, and then a pattern. `open_cases` goes up |
| a pattern, when `open_cases > 0` | the text up to and with the first `)` that closes nothing |
| `esac` | nothing. `open_cases` goes down, and the loop ends |

- A keyword ends at a blank, `(`, `<`, `>` or the end, as today. So `if(true)` and `!(x)` work.
- A pattern can start with a `(`. That `(` does not count as an opener for the `)`.
- The operator split already cuts `a|x)` at the `|`, and `;;` and `;&` before the next pattern. So each
  pattern is at the start of a segment. A pattern after a newline is there too.
- The word of `case` can have an operator in a substitution: `case $(a; b) in x) …`. The rewritten text of
  SMA-1022 has `case _ in x)`, so that text gives the command.
- A pattern is read only once for each segment and each `case`, so that the scan for the `)` is linear.
- Without an open `case`, a `)` has no meaning. So the here-document line `1) rm the old file` gives no `rm`.

### The deny rules and the destructive guards (`command_match.rs`)

`resolve_joined` makes one `CommandPosition` for each text. For each segment, it adds the entries of the
segment as today. When `command_of` gives another text that is not empty, it then adds the entries of that
text in the same way, with `push_command` and `resolve_dash_parts`.

So `if true; then rm -rf /; fi` gives `if`, `true`, `then`, `rm`, `fi`. The closers at the end, as in
`rm -rf /)`, are already read correctly for `(cd x; rm -rf /)`.

`segment_readings`, which only the allow check uses, does not change.

### The privilege guard (`privilege.rs`)

`text_runs` uses `CommandPosition` in the place of `without_leading_words`. So the guard also asks for
`case x in x) sudo id;; esac`, `f() { sudo id; }`, `$(sudo id)` and `time -p sudo id`. The issue does not
ask for this. But two lists of the same words can become different, and it is not sensible that a deny rule
finds the command of a `case` branch and the privilege guard does not.

### Changed results

- `resolve_all` and `command_names` give more entries for these lines. `resolve_for_allow` gives `None` for
  each of them, before and after.
- Without need, a rule can match: the body of a function that nobody calls, `((rm))`, and a line of
  a here-document that starts with one of these forms, such as `` `rm -rf /` is dangerous ``. The first word of
  such a line already counts as a command today.

### Limits that stay

The book and the rustdoc name them.

- A substitution, a subshell or a process substitution that is not in command position:
  `echo $(rm -rf /)`, `X=$(rm x)`, `cat <(rm x)`. A later command in it is found, as today:
  `echo $(true; rm -rf /)`.
- Each substitution in double quotes: `"$(rm -rf /)"`.
- `exec` with an option (`exec -a x rm`), and `exec` or `time` after an assignment or a redirect
  (`FOO=1 exec rm x`).
- The forms of zsh only: `repeat 1 rm x`, `noglob rm x`, `nocorrect rm x`, `- rm x`,
  `for i (1) rm x`, `{ … } always { rm x }`.
- `eval`, `builtin`, `xargs` and `find -exec`, as today.
- A deny rule for a skipped word itself, when it is not the first word: `! time ls` and a rule for `time`.
- A `case` in a substitution in the word of an outer `case`.

## Safety arguments

- **No lost match:** `resolve_joined` keeps all entries and only adds some. For the privilege guard, the new
  function skips more than the old one. A skipped word was the program before, and none of these words
  is one of `PROGRAMS`. The one exception is a function with the name of a program: `sudo() { …`. There
  the program is `sudo()`, which the guard does not match today.
- **No `None` becomes `Some`:** more entries can only refuse more.
- **Each `Some` stays the same:** `command_of` gives another text only after an opener without quotes or
  after a word in `COMMAND_HIDERS`. The allow check refuses both.
- **Linear:** the start only moves forward. The added text is at most as long as the segment, so each segment
  is resolved at most two times.

## Tests

- `command_position.rs`: a table of segments and results; quoted and escaped words; `case` patterns with and
  without `(`, with a substitution, nested, and after `esac`; a `)` without a `case`; a linear-time test with
  many `(`, `! `, `$(`, `case x in x) ` and `f() `.
- `permission.rs`: each line of the issue table, and each form above, for a deny rule for `rm` and for the
  destructive guard. Also in `bash -c '…'`, with `tee /etc/passwd`, and after a form of `HIDING`. The row
  `(rm -rf /)` moves from the not-matched list of `rm_guard_does_not_read_text_before_an_inner_closer` to
  the matched lines. The other rows stay. The limits above get a test that pins them.
- `permission.rs`: lines that must not match: `echo if rm -rf /`, `"if" rm -rf /`, `\! rm -rf /`,
  `echo "(rm -rf /)"`, and a here-document with `1) rm -rf / is wrong` or with `` Do not run `rm -rf /` ``.
- `privilege.rs`: the new forms. Rows of `forms_that_the_guard_does_not_read` that now match move.
- `rewrite_compare.rs`: a comparison with the baseline, with a test switch that turns off the new step, as for
  SMA-1031. The generated lines get the new forms. No name and no guard match is lost, `None` stays `None`, and
  each `Some` is equal. At least 100 lines get a new name, so the check fails when the step does nothing.
- `command_match_baseline.rs` must pass with no change to its fixture.
- A new `tests/command_position_differential.rs`, with the helpers of `common/shell_run.rs`: when a shell makes
  the file `c`, `command_names` must have `touch`. Each line has a need, as in
  `redirect_form_differential.rs`, so a line that no shell runs makes the test fail.
- `tools/tests/bash.rs`: one line for the `BashTool` deny list.

## Documentation

- `permissions-guardrails-hooks.md`: the bullets "Command substitution is not parsed" and "A deny rule does not
  read a program in a substitution", the privilege guard section, the list of forms that a rule misses, and the
  matches without need.
- Rustdoc of `resolve_all`, `command_names`, `DenyRule::bash_command` and
  `GuardRule::privilege_escalation_defaults`.
- The Unreleased sections of `core/CHANGELOG.md` and `tools/CHANGELOG.md`, with an upgrade note: an agent without
  an approval handler is now denied for these lines, also in `Bypass` mode.
- No README names these forms. release-plz makes the version bumps.
