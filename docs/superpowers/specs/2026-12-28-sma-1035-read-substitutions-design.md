# Read the commands of a substitution at each position

Issue: SMA-1035. Baseline: `main` at `6ced66e5`. It continues SMA-1022, SMA-1031 and SMA-1034.

## Intent

A deny rule and the guards must find the command that the shell runs. A substitution runs its command also
in an argument, in an assignment and in double quotes. Today they find the first command of a substitution
only in command position. So they miss `echo $(rm -rf /)`, `X=$(rm x)` and `echo "$(rm x)"`. An agent writes
these forms without a wish to hide something.

A person cannot approve a deny. So a line must not match only because its text looks like a command.

## Present behaviour

We ran each line in bash 5.3, bash 3.2, zsh 5.9 and dash. The tests use `touch c`.

| Line | bash 5.3 | bash 3.2 | zsh | dash |
| -- | -- | -- | -- | -- |
| `echo $(touch c)`, `X=$(touch c)`, `>f $(touch c)`, `nohup $(touch c)`, and the same with backticks | runs | runs | runs | runs |
| `echo "$(touch c)"`, `"$(touch c)"`, `echo "a $(echo "$(touch c)")"` | runs | runs | runs | runs |
| `echo ${x:-$(touch c)}`, `echo $((1+$(touch c)))`, `echo a#$(touch c)` | runs | runs | runs | runs |
| `echo "${x:-'$(touch c)'}"` | runs | runs | runs | runs |
| `echo ${x:-'$(touch c)'}`, `echo "${x#'$(touch c)'}"` | no | no | no | no |
| `$(touch c)` or a backtick form in a here-document with the delimiter `E` | runs | runs | runs | runs |
| the same with the delimiter `'E'`, `"E"`, `\E`, `E''` or `$'E'` | no | no | no | no |
| `cat <(touch c)`, `A=($(touch c))` | runs | runs | runs | no |
| `echo $((touch c); echo 1)`, `echo $((touch c) )` | runs | runs | runs | no |
| `X=$(case a in a) :;; esac; touch c)`, `X=$(echo ${x%)}; touch c)` | runs | no | runs | runs |
| `echo $(cat <<'E')` newline `$(touch c)` newline `E` | no | runs | runs | runs |
| `echo $'a\'b' $(touch c)` | runs | runs | runs | no |
| `echo $'a\' $(touch c)` | no | no | no | runs |
| `cat =(touch c)` | no | no | runs | no |
| `echo ${ touch c; }` | runs | no | no | no |
| `'$(touch c)'`, `\$(touch c)`, `"\$(touch c)"`, `$((touch + c))`, `: # $(touch c)`, `"<(touch c)"` | no | no | no | no |

## Goals

These are the acceptance criteria of the issue.

1. A deny rule for `rm`, the destructive guard and the privilege guard read the first command of a
   substitution in an argument, an assignment and double quotes, for `$(…)`, backticks, `<(…)` and `>(…)`.
2. Text in single quotes, an escaped `$(` and `$((…))` give no new match.
3. No match of today is lost. `resolve_for_allow` and the `BashTool` allow list give the same result.
4. The work stays linear in the length of the line.
5. A test compares the forms with real shells.
6. The book and the core changelog describe the behaviour, the limits and the matches without need.

## Non-goals

- A full shell parser or a parser dependency (decision of 2026-12-22).
- The output of a substitution, as in `$(echo rm) x`.
- A change to the texts of SMA-1022 or to the entries of SMA-1034.
- A better reading of here-document lines, which count as commands today.

## Approaches

1. **A separate scanner that takes the substitutions out of the line (chosen by Sven, 2026-12-28).** One pass
   finds each substitution. Its body goes through the present matcher as one more text. It only adds texts, so
   no match is lost. Cost: a new module, and a second scanner next to `redirect_rewrite.rs`.
2. **Extend the scanner of `redirect_rewrite.rs`.** Less code, but that scanner does not know the end of a
   here-document or `case` patterns. To add them changes its output, and that can lose matches.
3. **Read after each opener in a segment, as SMA-1034 does.** The smallest change. But a segment does not know
   double quotes and here-documents. The write of a Markdown file with `` `rm -rf /` `` would be denied.

Sven also decided that a substitution in a here-document **without** a quoted delimiter matches, because each
shell runs it.

## Design

### A new module: `command_match/substitutions.rs`

```rust
/// The text of each substitution of `command` that a shell runs, the outer one
/// before the ones in it. Equal texts are there once.
pub(super) fn bodies(command: &str) -> Vec<String>;
```

The scanner reads the source line one time from left to right, with a stack of levels. A level that is a
substitution has a buffer for its body.

| Level | Opens at | Closes at | Reads in it |
| -- | -- | -- | -- |
| Command | the line, `$(`, `<(`, `>(` | the `)` that no inner level takes | all rows |
| Paren | another `(` in a command | `)` | as Command |
| Arithmetic | `$((`, and `((` at the start of a command | `))` | `$(`, backtick, `${`, quotes, `(` |
| Parameter | `${` | `}` | `$(`, backtick, `${`, quotes, and `<(` when not in double quotes |
| String | `"` | `"` | `$(`, `$((`, backtick, `${`, `\` |
| Here-document body | the newline after `<<E` | the delimiter line | `$(`, `$((`, backtick, `${`, `\` |

- **An inner substitution** goes into the list with its own body. In the body around it, it becomes `_`. So
  the bodies together are not longer than the line.
- **Single quotes, `\` and comments** hide a substitution. A `#` starts a comment only at the start of a word
  of a Command or a Paren. A `\` with a newline is removed, but not in single quotes, in a comment or in a
  here-document with a quoted delimiter.
- **A single quote in `"${…}"`** is a quote after the operators `#`, `%` and `/`. After all other operators it is
  an ordinary character.
- **`$'…'`:** a `\'` does not end it. Dash does not know this form. When a `$'` text has a `\'`, a second scan
  reads it as dash does, and the bodies of both scans count.
- **`$((`** is arithmetic only when its end is `))`. In all other cases it is a `$(` with a subshell, and its text is a
  body. The scanner decides this at the end of the level. For an unclosed `$((`, the text is a body too.
- **Backticks:** the body ends at the next backtick without a `\`, also in single quotes. The scanner removes the
  `\` before `` ` ``, `$` and `\` (in double quotes also before `"`), and then scans the body in the same way.
- **`case`:** a `case` word at the start of a command makes the next `)` after its `in`, `;;`, `;&` or `;|` the end
  of a pattern. An `esac` at the start of a command or of a pattern ends it. `echo case in` and `for case in` do not count.
- **Here-documents:** `<<` and `<<-`, but not `<<<`, and not in arithmetic. A delimiter with a quote or a `\`
  hides the full here-document body. Without a quote, its substitutions go into the list. In both cases the
  text of the here-document is not a part of the body around it. When the substitution ends before the
  newline, as in `$(cat <<'E')`, its here-document has no text.
- **No end found:** the body goes to the end of the text. That can read too much, but it hides no argument.

**Why here-document text is not in a body.** `git commit -m "$(cat <<'EOF' … EOF)"` is a usual form. Its body is
`cat <<'EOF'`, so a rule for `rm` does not match a message with a line `rm is not safe`.

**Two example lines.** `X=$(which docker)` gives the body `which docker`, so a rule for `which` matches and a rule for
`docker` does not. `echo "$(a $(rm x) b)"` gives `a _ b` and `rm x`.

### The deny rules and the destructive guards

`resolve_into` reads `readings(command)` as today. Then, only for `Texts::Commands`, it does the same with each text of
`bodies(command)`, at the same depth and with the same `followed` set. A `bash -c` text goes through `resolve_into`,
so its substitutions are read too.

A segment of a body for which `only_finds_a_program` is true is not read. So `X=$(command -v docker)` does not newly
match a rule for `docker`. This is a usual line, and it runs nothing.

### The privilege guard

`runs_at` calls `text_runs` for the command as today, and then for each body. The text with changed `\` of Windows
gives no bodies, because `cmd.exe` has no substitution.

### The allow check

It uses `Texts::Segments`, so it never reads a body. `unread_scan` does not change.

### Changed results

- `resolve_all` and `command_names` give more entries. These are public, so the changelog names it.
- A rule for a usual program matches more lines: `git` for `X=$(git rev-parse HEAD)`, `date` for
  `echo "$(date)"`, `env` for `echo $(env)`. The shell runs the program there, so this is correct.
- The guards read redirects and later commands in double quotes, as in `echo "$(echo x > /etc/passwd)"`.
- Matches without need: a branch that does not run (`${x:-$(rm y)}` when `x` has a value), and the difference between
  the shells (`$(cat <<'E')` in bash 5.3, the second scan of `$'`).

### Limits that stay

The book and the rustdoc name them.

- `${ rm x; }` and `${| rm x; }` of bash 5.3, and `=(rm x)` of zsh.
- The lines of a here-document that a shell reads, in a substitution in double quotes:
  `"$(bash <<E … E)"`. Outside double quotes they are read, as today.
- The text of `eval` and `trap`, and the output of a substitution, as today.
- `((x=1<<2))` in dash, which reads a here-document there.
- A redirect of a segment with only `command -v`, in a substitution in double quotes.
- A command after a substitution that has a `case` pattern without its `(`:
  `X=$(case a in a) echo f;; esac; echo g) rm x`.

## Safety arguments

- **No lost match:** the present texts and entries stay, and the bodies are only added.
- **The allow check does not change:** it does not call the new module.
- **Linear:** the scan reads each character once, and the bodies together are not longer than the line. A backtick
  body is scanned again. Each nested backtick needs two times the `\` of the one around it, so a line of length `n`
  has at most `log2(n)` such levels.

## Tests

- `substitutions.rs`: a table of lines and bodies for each row above, and `assert_linear` for repeated `$(`,
  `` ` ``, `"$(`, `${x:-`, `$((`, `<<E`, `case x in x) ` and `$(a) `, also without an end.
- `permission.rs`: each form for a deny rule for `rm`, the destructive guard and the privilege guard, also in
  `bash -c '…'`. The lines that must not match, and a test that pins each limit.
- These lines stay not matched: `X=$(which docker)` and `X=$(command -v docker)` for `docker`, `X=$(echo rm) ls`,
  the commit message in a quoted here-document, and `X=$(` newline `# a) rm -rf / is not safe` newline `echo b` newline `)`.
- Pinned rows that change on purpose:
  - `known_missed_commands_after_a_keyword`: `echo $(rm -rf /)`, `X=$(rm -rf /)`, `cat <(rm -rf /)`, `"$(rm -rf /)"`;
  - `a_program_name_that_touches_a_closer_matches`: `echo $(reboot)`;
  - `deny_rule_still_does_not_read_a_substitution`: `echo $(env)`;
  - `text_that_only_looks_like_a_keyword_does_not_match`: `` cat <<E `` with `` `rm -rf /` `` now matches, and
    the same line with `<<'E'` takes its place;
  - `echo $(sudo id)` in `permission.rs` and `privilege.rs`.
- `rewrite_compare.rs`: a comparison with the state before SMA-1035, through a new test switch. No name and no guard
  match is lost, `resolve_for_allow` is equal, and at least 100 lines get a new name.
- `command_match_baseline.rs` passes with no change to its fixture. If a row changes, the plan stops and we look at it.
- A new `tests/substitution_differential.rs` with the helpers of `common/shell_run.rs`. When a shell makes the file
  `c`, `command_names` must have `touch`. For the lines that no shell runs, `command_names` must not have it.
- `tools/tests/bash.rs`: one line for the deny list, and one for the allow list.

## Documentation

- `permissions-guardrails-hooks.md`: the privilege guard limit, "Command substitution is not parsed", "A deny rule does not
  read each program in a substitution", the missed forms, the matches without need and the here-document notes.
- Rustdoc of `resolve_all`, `command_names`, `DenyRule::bash_command` and `GuardRule::privilege_escalation_defaults`,
  and the module text of `command_match.rs`.
- The Unreleased sections of `core/CHANGELOG.md` and `tools/CHANGELOG.md`, with an upgrade note: a rule for a usual
  program now matches it in a substitution, and an agent without an approval handler is denied.
- No README names these forms. release-plz makes the version bumps.
