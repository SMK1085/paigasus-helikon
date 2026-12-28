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
| `echo "$(cat <<'E'` newline `x` newline `E)"; X="$(touch c)"` | runs | runs | no | no |
| `echo "${x:-'}"'$(touch c)}"` | runs | runs | no | no |
| `echo "${x:-it's}" $(touch c)` | no | no | runs | runs |
| `echo $(( '$(touch c)' ))`, and `${x:-'$(touch c)'}` in a here-document | runs | runs | runs | runs |
| `echo "${x/a/'$(touch c)'}"` | no | runs | runs | no |
| `echo $((cat <(touch c)); echo 1)`, `((cat <(touch c)); echo 1)` | runs | runs | runs | no |
| `X="$(for ((i=1;i<9;i=i<<1)); do` newline `touch c` newline `done)"` | runs | runs | runs | no |
| `echo ${x:->(touch c)}` | runs | runs | no | no |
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

1. **A separate scanner that takes the substitutions out of the line (chosen by Sven, 2026-12-28).** It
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
/// The texts of a line with a substitution. In each list, equal texts are there once.
pub(super) struct Texts {
    /// The line with each substitution as `_`.
    pub(super) lines: Vec<String>,
    /// The text of each substitution that a shell runs, the outer one before the ones
    /// in it.
    pub(super) bodies: Vec<String>,
}

pub(super) fn texts(command: &str) -> Texts;
```

**The line with a `_`** is an addition from after the review of the pull request. The older rewrite also puts a `_` in the
place of a substitution, but it does not find the end of a substitution with a here-document, with a `case`
pattern without its `(` or with a shift in `((…))`. So the rules missed the command after it, as in
`X=$(case a in a) echo f;; esac; echo g) rm x`. The scanner knows the end, so the readers also read its line. They
skip each text that is already one of the readings of the source line.

The scanner reads the source line from left to right, with a stack of levels. A level that is a
substitution has a buffer for its body.

**One scan for each shell family.** The shells read some forms differently, and one wrong quote hides all the
text after it. So the scanner runs with the rules of bash, then of zsh, then of dash, and gives the bodies of all
three. Most lines give the same bodies three times, and equal bodies count once. A line without `$(`, a backtick,
`<(` and `>(` has no scan.

| Rule | bash | zsh | dash |
| -- | -- | -- | -- |
| A `\'` in `$'…'` | does not end it | does not end it | ends it (`$'` is not special) |
| In a substitution, a here-document line that starts with the delimiter and has a `)` | ends the here-document. The scan goes on after the delimiter | is text | is text |
| A `'` in `"${x:-…}"` | goes with the next `'`. A `}` and a `"` between them are ordinary | is ordinary | is ordinary |
| A here-document that waits for its text when its `$(` ends, as in `$(cat <<'E')` | goes to the level around it | has no text | has no text |
| `[[ … ]]` and a subscript `name[…]` | are special | are special | are ordinary words |
| A `case` pattern that goes on after its group, as in `(a\|b)c)` | ends at the first `)` after the group's own `)` | is one pattern | as bash |
| `\|\|` directly after a regex, as in `[[ x =~ x\|\|#c ]]` | is a part of the regex | ends the regex | is an operator |
| A `#` directly after a `(` that is an operand, as in `[[ x -eq (#1) ]]` | starts a comment | is text | does not occur |

| Level | Opens at | Closes at | Reads in it |
| -- | -- | -- | -- |
| Command | the line, `$(`, `<(`, `>(` | the `)` that no inner level takes | all rows |
| Paren | another `(` in a command | `)` | as Command |
| Arithmetic | `$((`, `$[`, and `((` at the start of a command or after `for` | `))`, or `]` for `$[` | `$(`, backtick, `${`, `"`, `(`, `\` |
| Parameter | `${` | `}` | `$(`, `$((`, backtick, `${`, quotes, `\`, and `<(` and `>(` when not as in double quotes |
| String | `"` | `"` | `$(`, `$((`, backtick, `${`, `\` |
| Here-document text | the newline after `<<E` | the delimiter line | `$(`, `$((`, backtick, `${`, `\` |

- **An inner substitution** goes into the list with its own body. In the body around it, it becomes `_`. So
  the bodies together are not longer than the line.
- **Single quotes, `\` and comments** hide a substitution. A `\` with a newline is removed, but not in single
  quotes, in a comment or in a here-document with a quoted delimiter.
- **As in double quotes.** A String, an Arithmetic and a here-document text have this state, and a `${` in them takes it
  over. A single quote is not a quote there. The one exception is a `${` after the operators `#`, `##`, `%`, `%%`, `^`, `^^`, `,` and `,,`, and the pattern
  after `/` and `//`: there it is a quote. The text after the second `/` has the usual rule again. A substitution, a
  `<(` or a `>(` starts new, without this state.
- **Comments:** a `#` starts a comment only at the start of a word of a Command or a Paren. A word starts after a blank,
  a newline, an operator, or the `)` of a Paren, and not after the `)` of a substitution. The text of a comment is not in a
  body, but its newline is. So `"$(` newline `# first; rm the old tag` newline `cat f)"` gives no `rm`.
- **`$$`** is one parameter. The second `$` opens nothing, so `"$$(a)"` has no substitution, and `$$$(a)` has one.
- **`[[ … ]]`** goes from a `[[` at the start of a command to a full word `]]`. In it, a `|` or a `(` in a word starts no
  command, no array and no comment. A comment starts only after a blank, a newline, `&&`, `||` or the `)` of a condition.
  A `(` in a word or after an argument is a pattern in the same way, also outside `[[ … ]]`.
- **A subscript** is the text from `name[` at the start of a command, or from `[` at the start of an array element, to its
  `]`. No comment starts in it. Single quotes in it do not hide a substitution, because bash 5.3 and zsh run the command
  of such a subscript. The scanner finds the closing quote first, and reads only the text between the quotes. An open `[`
  ends at the newline, so a `[` in ordinary text has no effect on the next line.
- **`((` and `$((`** can also be a subshell. When one does not end in `))`, the scan runs one more time, and reads
  each of these openers, by its position, as `(` + `(` or `$(` + `(`. The bodies of both scans count. In the first scan, the
  text of such a `$((` is a body too, as for one without an end. In the second scan, a `$((` of this kind that is found only then is
  not read again. So there are at most two scans for each family. Dash needs no second scan.
- **Backticks:** the body ends at the next backtick that no `\` hides, also in single quotes. In `` `echo \\` ``, the last backtick is the end. The scanner removes the
  `\` before `` ` ``, `$` and `\` (in double quotes also before `"`), and then scans the body with the rules of the same family.
- **The start of a command** is the start of a Command or a Paren, the place after a newline, `;`, `&`, `|`, `;;` and a
  `case` pattern, and the place after each word of `KEYWORDS` of `command_position.rs`, `coproc`, `time -p` and a
  function head. The two modules use the same list.
- **`case`:** a `case` word at the start of a command makes the next `)` after its `in`, `;;`, `;&` or `;|` the end
  of a pattern. A pattern can have its own `(`. An `esac` at the start of a command or of a pattern ends it.
  `echo case in` and `for case in` do not count.
- **Here-documents:** `<<` and `<<-`, but not `<<<`, and not in arithmetic. A delimiter with a quote or a `\`
  hides the full text. Without a quote, the substitutions of the text go into the list. In both cases the text and the
  delimiter line are not in the body around them, and the newline before them is.
  - A line can have more than one, as in `cat <<'A' <<B`. The texts come in the same order.
  - The text starts at the next newline of the same substitution, also in a Paren or an array that opens later, as in
    `cat <<'E' | (`. A newline in a string or in an inner substitution does not start it. When a Paren ends first, as in
    `(cat <<'E')`, the here-document waits on. A newline in a pattern group does not start it, and one in `((…))` starts it
    only in dash, which reads two subshells there.
  - The escapes of a `$'…'` delimiter are decoded, as in `<<$'\x45'`. After `<<-`, a delimiter that starts with a tab needs
    that tab in bash. zsh removes the tabs of both, and dash finds no end.
- **No end found:** the body goes to the end of the text. That reads too much rather than too little.

**Why here-document text is not in a body.** `git commit -m "$(cat <<'EOF' … EOF)"` is a usual form. Its body is
`cat <<'EOF'`, so a rule for `rm` does not match a message with a line `rm is not safe`.

**Two example lines.** `X=$(which docker)` gives the body `which docker`, so a rule for `which` matches and a rule for
`docker` does not. `echo "$(a $(rm x) b)"` gives `a _ b` and `rm x`.

### The deny rules and the destructive guards

`resolve_into` reads `readings(command)` as today. Then, only for `Texts::Commands`, it does the same with each line and then with each body of
`texts(command)`, at the same depth and with the same `followed` set. The new entries come after all
entries of the readings of the same text, and the rustdoc of `resolve_all` says so. A `bash -c` text goes through `resolve_into`,
so its substitutions are read too.

A segment of a body for which `only_finds_a_program` is true is not read. So `X=$(command -v docker)` does not newly
match a rule for `docker`. This is a usual line, and it runs nothing.

### The privilege guard

`runs_at` calls `text_runs` for the command as today, and then for each line and body of `texts(command)`, with the same `followed` set. The text with changed `\` of Windows
gives no bodies, because `cmd.exe` has no substitution.

### The allow check

It uses `Texts::Segments`, so it never reads a body. `unread_scan` does not change.

### Changed results

- `resolve_all` and `command_names` give more entries. These are public, so the changelog names it.
- A rule for a usual program matches more lines: `git` for `X=$(git rev-parse HEAD)`, `date` for
  `echo "$(date)"`, `env` for `echo $(env)`. The shell runs the program there, so this is correct.
- The guards read redirects and later commands in double quotes, as in `echo "$(echo x > /etc/passwd)"`.
- For a line that the `BashTool` allow list refuses, the reason can change. For `echo $(touch c)` and the list `echo`, it
  names `touch` now. The line stays refused.
- Some limits of today go away: `$(timeout $(echo 5) rm x)`, `X=$(true; <&0 rm x)` and `echo x >|>( tee /etc/passwd)`.
- Matches without need: a branch that does not run (`${x:-$(rm y)}` when `x` has a value), and the difference between
  the families, when the text does not run in the shell of the host. An example is `echo "${x:-it's}" '$(rm x)'`, which
  bash does not accept. Others are a substitution in quotes after a `[` without its `]`, one in a `${…}` in a pattern
  in double quotes, and one in a line of a quoted here-document that starts with the delimiter and has a `)`.

### Limits that stay

The book and the rustdoc name them.

- `${ rm x; }` of bash 5.3, and `=(rm x)` of zsh. Outside double quotes, `${| rm x; }` matches, because of its `|`.
- The lines of a here-document that a shell reads, in a substitution in double quotes:
  `"$(bash <<E … E)"`. Outside double quotes they are read, as today.
- The text of `eval` and `trap`, and the output of a substitution, as today.
- `((x=1<<2))` and `$[1<<2]` in dash, which reads a here-document there.
- A here-document without its delimiter line in bash 3.2, which can end it at a `)`, and a delimiter with a newline,
  with `$(…)` or `${…}`, or with the escapes `\x{…}`, `\0` and `\cX` of `$'…'`.
- A `))` in quotes in a `$((` that is a subshell: `echo $((echo 'a))' ); rm x)`.
- A comment sign after a newline in a subscript, and a `)` in a subscript in a substitution.
- A substitution that is not closed, in a subscript outside quotes. bash 3.2 reports an error and still runs a later
  substitution of the same command, and we can miss it: `a[$(x #]=$(rm y)`. All other shells refuse the line.
- A `#` in a regex that starts with `]]|`, because the `]]` can also be the end of the test.
- An argument that looks like an array and starts with `#`, in zsh only: `echo x=(#$(rm y))`.
- A subscript in `((…))` in dash, which reads no arithmetic there.
- A redirect of a segment with only `command -v`, in a substitution in double quotes. In dash, also the command after an
  `&>` in such a segment: `X="$(command -v a &>f rm x)"`.

## Safety arguments

- **No lost match:** the present texts and entries stay, and the new texts are only added.
- **The allow check does not change:** it does not call the new module.
- **Linear:** there are at most five scans of a line. Each reads a character once, and its bodies together are not longer than
  the line. The one exception is a backtick body, which is scanned again. Each nested backtick needs two times the
  `\` of the one around it, so a line of length `n` has at most `log2(n)` such levels.

## Tests

- `substitutions.rs`: a table of lines and bodies for each row above, and `assert_linear` for repeated `$(`,
  `` ` ``, `"$(`, `${x:-`, `$((`, `<<E`, `case x in x) ` and `$(a) `, also without an end.
- `permission.rs`: each form for a deny rule for `rm`, the destructive guard and the privilege guard, also in
  `bash -c '…'`. The lines that must not match, and a test that pins each limit.
- These lines stay not matched: `X=$(which docker)` and `X=$(command -v docker)` for `docker`, `X=$(echo rm) ls`,
  the commit message in a quoted here-document, and `X=$(` newline `# a) rm -rf / is not safe` newline `echo b` newline `)`,
  and `V="$(` newline `# first; rm the old tag` newline `cat f)"`.
- Pinned rows that change on purpose:
  - `known_missed_commands_after_a_keyword`: `echo $(rm -rf /)`, `X=$(rm -rf /)`, `cat <(rm -rf /)`, `"$(rm -rf /)"`;
  - `a_program_name_that_touches_a_closer_matches`: `echo $(reboot)`;
  - `deny_rule_still_does_not_read_a_substitution`: `echo $(env)`;
  - `text_that_only_looks_like_a_keyword_does_not_match`: `` cat <<E `` with `` `rm -rf /` `` now matches, and
    the same line with `<<'E'` takes its place;
  - `echo $(sudo id)` in `permission.rs` and `privilege.rs`;
  - `clobber_known_missed` in `permission.rs`: `echo x >|>( tee /etc/passwd)` now matches;
  - `an_ampersand_redirect_is_read_both_ways` in `command_match.rs`: seven rows with a substitution get its entries at the end;
  - `redirect_closer_does_not_change_words_or_fd_dup`: `$(ls 2>/dev/null);rm x` gets one more `ls`;
  - `argument_candidates_end_at_an_unpaired_closer`: for `tee $(mktemp)`, the last entry is now `mktemp`, so the test
    looks for the entry of `tee`.
- `rewrite_compare.rs`: a comparison with the state before SMA-1035, through a new test switch. No name and no guard
  match is lost, `resolve_for_allow` is equal, and at least 100 lines get a new name. The three
  older comparisons run without the bodies in both states, so that each counts only its own names.
- `command_match_baseline.rs` passes with no change to its fixture. If a row changes, the plan stops and we look at it.
- A new `tests/substitution_differential.rs` with the helpers of `common/shell_run.rs`. It has three
  classes of lines. (1) A shell makes the file `c`, and `command_names` must have `touch`. (2) No shell makes it, and
  `command_names` must not have it. These lines have a word before the opener, as in `echo $((touch + c))`, because a line that
  starts with `$((touch` matches today. (3) A named limit: a shell makes it, and `command_names` still misses it.
- `tools/tests/bash.rs`: one line for the deny list, and one for the allow list.

## Documentation

- `permissions-guardrails-hooks.md`: the privilege guard limit, "Command substitution is not parsed", "A deny rule does not
  read each program in a substitution", the missed forms (some go away), the matches without need and the here-document notes.
- Rustdoc of `resolve_all`, `command_names`, `DenyRule::bash_command` and `GuardRule::privilege_escalation_defaults`,
  and the module text of `command_match.rs`.
- The Unreleased sections of `core/CHANGELOG.md` and `tools/CHANGELOG.md`, with an upgrade note: a rule for a usual
  program now matches it in a substitution, and an agent without an approval handler is denied.
- No README names these forms. release-plz makes the version bumps.

## Changes after the challenge

A reviewer attacked the first version on 2026-12-28. We ran its shell claims in the four shells before we changed the text.

- **Changed:** one scan for each shell family (the end `EOF)`, `'` in `"${…}"`, a here-document that waits); the second scan for
  `((`; `<<` as a shift; the state "as in double quotes"; the start of a command and of a word; no comment text in a
  body; `>(` in `${…}`; the order of the entries; four more pinned tests; the three classes of the differential test; the
  test switches; the reason of the allow list; the claim about linear work.
- **Not changed:** a quoted `))` is a named limit. It is rare, and it needs one more scan.
- **During the implementation:** `$$`, `[[ … ]]` and subscripts were not in the design. A review in real shells showed that each of
  them could hide a substitution, so they have a rule now.
