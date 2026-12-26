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
| `if (true) then touch c; fi`, `while (true) do touch c; break; done` | runs | runs | runs | runs |
| `if { true; } then touch c; fi`, `if (false) then :; else touch c; fi` | runs | runs | runs | runs |
| `for ((;;)) do touch c; break; done` | runs | runs | runs | no |
| `case "x" in "x") touch c;; esac`, `case ")" in ")") touch c;; esac` | runs | runs | runs | runs |
| `case x in x) (cd .; touch c);; esac` | runs | runs | runs | runs |
| `case x` newline `in x) touch c;; esac` | runs | runs | runs | runs |
| `f ( ) { touch c; }; f` | runs | runs | no | runs |
| `git-x() { touch c; }; git-x`, `a::b() { touch c; }; a::b` | runs | runs | runs | no |
| `set a; select i do touch c; break; done <<< 1` | runs | runs | runs | no |
| `! <&1 touch c` | runs | runs | runs | runs |
| `<&1 ! touch c` | no | no | no | no |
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
   first know here-documents. That is a different task. Approach 1 has a small part of the same cost, but
   only for the first words of a line, which already count as a command today.

   For an unquoted `$(` or `<(` alone, this reason is weaker, because they are rare in prose. The reason
   there is the size of the change: the arguments of the inner and of the outer command must be separated
   at each level, and the book documents today that a rule does not read `echo $(env)`. A follow-up
   issue can do that.
3. **Put the keywords into `WRAPPERS`.** Small, but a wrapper is also valid with quotes and after an
   assignment, and a keyword is not. It does not help for `(`, `case` and function heads, and it changes
   the entries that the allow check reads.

## Design

### A new module: `command_match/command_position.rs`

It takes `LEADING_WORDS` and `without_leading_words` from `privilege.rs`.

```rust
/// The number of open `case` commands of one text. A pattern such as `x)` has a
/// meaning only in a `case`.
#[derive(Clone, Copy, Default)]
pub(super) struct OpenCases(usize);

impl OpenCases {
    /// The commands that `segment` can have after the words before them. They
    /// borrow from `segment`. The list does not have `segment` itself, an empty
    /// text or the same text two times.
    pub(super) fn commands<'a>(self, segment: &'a str) -> Vec<&'a str>;

    /// Go on to the next segment. Call it one time for each source segment, in
    /// source order.
    pub(super) fn advance(&mut self, segment: &str);
}
```

The state and the reading are separate, because the privilege guard reads up to three variants of a
segment, and its dash parts. All of them use the state before the segment.

**The skip loop** only moves the start of the text forward. In each step it skips blanks and then the first
row that applies:

| At the start | Skip |
| -- | -- |
| `name()`, `name ()`, `name ( )`, `()` | the function head. `name` is a run of characters without a blank, a quote, `\`, `$`, a backtick, `(`, `)`, `<`, `>` or `=` |
| `(`, `$(`, `` ` `` | the opener |
| `{`, `!`, `if`, `then`, `elif`, `else`, `while`, `until`, `do`, `exec` | the word |
| `time` | the word, and then a `-p` and a `--` |
| `coproc` | the word. Also the next word, when a `{` or a `(` comes after that word |
| `for name do`, `select name do` | the three words |
| `function name`, `function name()` | the function head |
| `case word in` | these words, and then a pattern |

- A keyword or an opener counts only without quotes and `\`. It ends at a blank, `(`, `<`, `>` or the end, as
  today. So `if(true)` and `!(x)` work.
- The word of `case` is one shell word, with or without quotes, as in `case "$1" in`.
- **The pattern** is the text up to the first `)` that is not in quotes, not after a `\`, and has no opener in
  the pattern. A `(` at the start of the pattern is not an opener here. More `)` directly after it are also
  skipped, for `@(a|b)) x`. When there is no such `)`, there is no command, and the loop ends. So
  `case $x in rm|mv) …` does not give `rm`. This also keeps the work linear for `case x in case x in …`.
- The operator split already cuts `a|x)` at the `|`, and `;;` and `;&` before the next pattern. So each
  pattern is at the start of a segment, also after a newline.
- The word of `case` can have an operator in a substitution: `case $(a; b) in x) …`. The rewritten text of
  SMA-1022 has `case _ in x)`, so that text gives the command.

**The readings of a segment.** `commands` gives up to four kinds of text:

1. The result of the skip loop. It never reads a pattern without its `case`. So it skips at least what
   `without_leading_words` skips today.
2. Only in an open `case`: the text after a pattern, and then the skip loop. A segment there can be a
   pattern or an ordinary command. `(sudo id)` and `make install)` in a branch look like a pattern. So the matcher
   reads both. A later pattern of the same segment belongs to a nested `case`.
3. The text after a closer and a keyword: `then`, `do`, `else` or `elif` without quotes, directly after an
   unquoted `)` or a word `}` or `]]`, as in `if (true) then rm x` and `if [[ -d . ]] then rm x`. Each such text ends at the next one, so the texts do
   not overlap. Then the skip loop.
4. The text at the first function head, `$(`, backtick or `coproc(` that the skip loop passed. The old function
   stopped there, so the privilege guard finds a program in this text today, as in `($(a=b)/sudo id`. A comparison
   of random lines found this during the implementation. So `if $(rm x)` gives `rm x)` and `$(rm x)`.

A text for which `only_finds_a_program` is true is not in the list. So `if command -v docker` does not newly
match a rule for `docker`. This is a usual test in scripts, and it runs nothing. The function moves to the new
module too.

**`advance`** adds one for each `case` that the skip loop finds in the readings 1 to 3, also without an `in`, because the `in` can be on
the next line. It takes one away for an `esac` at the start of a segment, in reading 1 or 2. An `esac` also ends at
a `)` or a backtick, as in `$(case … esac)`. The count can be wrong, as after the here-document line
`case law in 2020`. Then the matcher only reads more texts, and it loses none. A count that is too low can hide a later
branch, so `advance` also counts a `case` directly after an opener in the middle of a segment, as in
`y=$(case a in a) :;; esac)`, and it does not count the pattern `(esac)` as an end.

Without an open `case`, a `)` has no meaning. So the here-document line `1) rm the old file` gives no `rm`.

### The deny rules and the destructive guards (`command_match.rs`)

`resolve_joined` keeps one `OpenCases` for each text. For each segment, it adds the entries of the segment
as today. Then it adds the entries of each text of `commands` in the same way, with `push_command` and
`resolve_dash_parts`. The entries of the segment itself always stay.

The allow check does not read the texts of `commands`. It reads the entries as before, through a private option of the
same functions. So its result is the same as today for each line by construction. The allow list of `BashTool` compares
the programs of `resolve_for_allow`, and not those of `resolve_all`, so it does not change either. The review of the implementation
showed why this is necessary: bash runs `echo } do for x` as a plain `echo`, and with the new entries the check refused
that line.

So `if true; then rm -rf /; fi` gives `if`, `true`, `then`, `rm`, `fi`. The closers at the end, as in
`rm -rf /)`, are already read correctly for `(cd x; rm -rf /)`.

`segment_readings`, which only the allow check uses, does not change.

**A name with a closer.** A command without arguments can touch the closer, as in `(reboot)`, `$(env)` and
`(cd x; reboot)`. Its program is then `reboot)`, and a deny rule for `reboot` misses it. So `command_names` also gives
the text before the first `)` or backtick of such a name, directly after the name. It does this only when the opener
of the closer is not in an earlier word of the same text. In `X=$(which docker)`, the `docker)` is an argument of
`which`, so a deny rule for `docker` must not newly match. Also, the closer must close
an opener in the full text that can open a subshell or a substitution. `resolve_joined` keeps a stack over the
segments. An unquoted `(` or an opening backtick goes on it, and so does the word `case` where a command can start.
A `)` takes a `(` away only when the `(` is on the top.
When a `case` is on the top, the `)` ends a pattern and changes nothing. An `esac` takes away its `case` and all above it.
A name gets the additional name only when its closer takes such an opener away. So `docker)` gives no `docker` in
`case $1 in start) (a; b);; docker) c;; esac`, and in a here-document line `docker) removes files`. After a wrong `case` or
`esac` in a comment or a here-document, the additional name can be missing, as today. The same occurs when an
`esac` is not at the start of a segment (`(case x in x) (:) esac; reboot)`), and for an argument `case` after a word such as
`do` (`(echo do case; reboot)`). The allow check also reads the names of the parser, for its
own lists. It uses a private function without these additional names, so its results do not change. `resolve_all`
does not change. The privilege guard already reads such a name.

**Only some `(` can open a subshell.** These can:

- a `(` at the start of a word, as in `(reboot)`, `( (reboot) )` and `case x in x)(reboot);; esac`;
- a `(` directly after `$`, `<` or `>`;
- a `(` directly after a keyword or `!` that is itself a word at command position, as in `if(reboot)` and `!(reboot)`.
  The `!(` in the argument of `cp !(git|docker) x`, and in the plain `(` of `@(a|!(b|docker))`, is not one;
- a `(` after a function head, as in `f()(reboot)`.

Each other `(` is a plain item on the stack, as in `@(git|docker)`, `x=(a b)`, `foo(a)` and `${y#(}`. Its `)` takes it
away and gives no name. A `(` directly after the `)` of a plain item is plain too, as in `@(a)(b|docker)`. Without this
rule, a deny rule for `docker` matches usual lines such as `[[ $x =~ ^(git|docker)$ ]]`, and no shell runs `docker` there.

A `[[` at command position also goes on the stack, up to the word `]]`, which takes it away with all above it. In it, each
`(` is plain, except directly after `$`, `<` or `>`. In the substitution that such a `(` opens, the first rules apply again.
The words `case` and `esac` change nothing in a test, because `[[ $x =~ (a|esac) ]]` has them as text. After a `[[`
without its `]]`, as in a here-document line, the additional name can be missing, as today.

### The privilege guard (`privilege.rs`)

`text_runs` reads each variant and each dash part of a segment, and also each text that `commands` gives for
it. So the guard also asks for `case x in x) sudo id;; esac`, `f() { sudo id; }`, `$(sudo id)` and
`time -p sudo id`. The issue does not ask for this. But two lists of the same words can become different, and it
is not sensible that a deny rule finds the command of a `case` branch and the privilege guard does not.

### Changed results

- `resolve_all` and `command_names` give more entries for these lines. `resolve_for_allow` gives `None` for
  each of them, before and after.
- Without need, a rule can match: the text after an argument `}` or `]]` and a keyword (`echo } then rm x`), a `case`
  pattern with its `(` (`case x in (a) b;; (rm) c;; esac`), because a branch can also have a subshell `(rm)`, the body of a function that nobody calls, `((rm))`, the text after a `)` in
  an open `case`, a `case` pattern after an unbalanced `(` in a comment or a here-document line of an earlier branch,
  a pattern `!(a|rm))` of a later branch, a wrapped here-document line such as `(via git;` newline `docker)`, the line `usage: x (add|rm)`, and a line of
  a here-document that starts with one of these forms. Examples are
  `` `rm -rf /` is dangerous `` and the Python line `if env == "prod":` with a deny rule for `env`. The first word
  of such a line already counts as a command today, as in `env = 1`.
- The guard asks without need for `if (rm -rf build) then echo /; fi`, because the reading of `rm` goes on after the
  `)`. It does not stop at the first `)`. That could hide an argument, as in `(rm -rf ${x%)} /)`.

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
- `eval`, `trap 'rm x' EXIT`, `builtin`, `xargs` and `find -exec`, as today.
- A deny rule for a skipped word itself, when it is not the first word: `! time ls` and a rule for `time`.
- A `case` in a substitution in the word of an outer `case`.
- A branch after a here-document line `esac`, or after a pattern with the word `esac` behind a `|`, in the same
  `case`: `case x in y|esac) :;; x) rm x;; esac`.
- A pattern with a group and text after it: `(a|b)*) rm x` in zsh, and `@(a|b)*) rm x` in bash with `extglob`.
- A `{` directly after `))`: `for ((i=0;i<3;i++)) { rm x; }`. Bash and zsh run the command. We do not read it, because a `{`
  after `))` is common in the C code of a here-document.
- A command after a wrapper with a substitution, all in a substitution: `$(timeout $(echo 5) rm x)`.
- A command after a substitution that has a `case` pattern without its `(`, in most layouts:
  `X=$(case a in a) echo f;; esac; echo g) rm x`. The layout `… esac) rm x` is now read.
- `coproc N` before `if`, `while`, `until` or `case`, `timeout 5 time rm x` and `/usr/bin/time rm x`.

## Safety arguments

- **No lost match:** `resolve_joined` keeps all entries and only adds some. For the privilege guard, reading 1
  skips at least what the old function skips, and reading 4 keeps the text where the old function stopped. A word that it skips in addition was the program before, and
  none of these words is one of `PROGRAMS`. A function head such as `sudo()` has the program `sudo()`, which the
  guard does not match today. The pattern step cannot remove a match, because it is a separate reading. The guard
  already ignores a text for which `only_finds_a_program` is true.
- **The allow check does not change:** it does not read the new texts and the new names, so no `None` becomes `Some`,
  and each `Some` stays the same.
- **Linear:** each loop only moves forward, and a pattern without a `)` ends it. The texts of reading 3 do not
  overlap. So the parser resolves at most five times the length of a segment.

## Tests

- `command_position.rs`: a table of segments and results, for each row of the skip table and each of the three
  readings; quoted and escaped keywords; patterns with quotes, with `\)`, with and without `(`, with a
  substitution, with a group, without a `)`, nested, and after `esac`; `esac)`; a `)` without a `case`. A
  linear-time test repeats `(`, `! `, `$(`, `f() `, `case x in x) `, `case x in `, `case x in (` and
  `(a) then `.
- `permission.rs`: each line of the issue table, and each form above that a shell runs, for a deny rule for `rm`
  and for the destructive guard. Also in `bash -c '…'`, with `tee /etc/passwd`, and with each form of `HIDING`
  between the keyword and the command, as in `! <&1 rm -rf /`. The limits above get a test that pins them.
- `permission.rs`: lines that must not match: `echo if rm -rf /`, `"if" rm -rf /`, `\! rm -rf /`,
  `echo "(rm -rf /)"`, a here-document with `1) rm -rf / is wrong` or with `` Do not run `rm -rf /` ``, and for a deny
  rule: `case "$x" in rm|mv) echo x;; esac` and `if command -v rm; then :; fi`.
- `privilege.rs`: the new forms, and as regression cases the lines that match today:
  `case x in x) (cd /srv; sudo make install);; esac`, a `case` branch with `(sudo id)` on its own line, and
  `<&0 if sudo id`.
- Pinned rows that change:
  - `rm_guard_does_not_read_text_before_an_inner_closer` in `permission.rs`: `(rm -rf /)` now matches;
  - `the_privilege_guard_reads_each_form` in `permission.rs`: `time -p sudo id` and `f() { sudo id; }` now match.
    `echo $(sudo id)` and `if command -v sudo; …` stay not matched;
  - `forms_that_the_guard_does_not_read` in `privilege.rs`: the same forms;
  - `redirect_closer_does_not_change_words_or_fd_dup` in `command_match.rs`: `$(ls 2>/dev/null);rm x` gets one more
    entry, `ls`.
- `rewrite_compare.rs`: a comparison with the baseline, as for SMA-1031. A test switch turns off the new step for the
  deny rules, and for the privilege guard it uses the old `without_leading_words`, which stays under
  `#[cfg(test)]`. Without the old function, the check would compare with a weaker state than `main` and hide a
  loss. `command_match_baseline.rs` cannot find such a loss, because its fixture has no privilege guard. The
  generated lines get the new forms, `(cd x; sudo id)`, `(sudo id)`, and the prefixes `case x in x) ` and
  `case x in` newline `x)` newline. No name and no guard match is lost, `None` stays `None`, and each `Some` is equal. At least 100
  lines get a new name, so the check fails when the step does nothing.
- `command_match_baseline.rs` must pass with no change to its fixture.
- A new `tests/command_position_differential.rs`, with the helpers of `common/shell_run.rs`: when a shell makes
  the file `c`, `command_names` must have `touch`. Each line has a need, as in
  `redirect_form_differential.rs`, so a line that no shell runs makes the test fail.
- `tools/tests/bash.rs`: one line for the `BashTool` deny list, and the allow list with `echo } then mv x`.

## Documentation

- `permissions-guardrails-hooks.md`: the bullets "Command substitution is not parsed" and "A deny rule does not
  read a program in a substitution", the privilege guard section, the list of forms that a rule misses, and the
  matches without need.
- Rustdoc of `resolve_all` (also the text about which entries have arguments, because a segment can now be read
  more than once), `command_names`, `DenyRule::bash_command` and `GuardRule::privilege_escalation_defaults`.
- The module text of `privilege.rs` and the comment of `COMMAND_HIDERS`, which say that the deny rules do not read
  the command after these words.
- The Unreleased sections of `core/CHANGELOG.md` and `tools/CHANGELOG.md`, with an upgrade note: an agent without
  an approval handler is now denied for these lines, also in `Bypass` mode.
- No README names these forms. release-plz makes the version bumps.
