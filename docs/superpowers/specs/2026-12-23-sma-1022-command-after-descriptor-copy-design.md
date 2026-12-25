# Read the command on a line with a redirect that the matcher misreads

Issue: SMA-1022. Baseline: `main` at `3137f594`.

## Intent

The shell removes the redirects and the assignments of a command, and runs the other words.
The matcher reads some of these forms, and a blank in a substitution, in a wrong way. It takes
a part of them as the program. Any command can hide behind such a form from a deny rule and from
the guards. The
issue names `<&1`. Sven decided on 2026-12-23 that this change also closes the related gaps
that the design found, with no follow-up issues.

## Present behaviour (measured on `3137f594`)

"Miss" means: a deny rule for `rm` and the destructive guard do not match.

| Group | Lines | Today | Shells that run the command |
| -- | -- | -- | -- |
| Copy | `<&1 rm -rf /`, `<& 1 …`, `0<&0 …`, `<&$fd …`, `<&- …` | miss | all |
| Copy, joined `-` | `<&-rm -rf /`, `<& -rm …`, `>&-rm …`, `2>&-rm …`, `>& -rm …` | miss | bash |
| Copy, later | `rm -rf <&0 /`, `tee <&0 /etc/passwd` | guard miss | all |
| Copy, later | `bash <&0 -c 'rm -rf /'`, `timeout <&0 5 rm -rf /` | miss | all |
| Named descriptor | `{fd}<f rm …`, `{fd}>f …`, `{fd}<&0 …`, `{fd}<<<x …`, `{a[0]}<f …` | miss | bash 5.3 |
| Blank in a target | `<$(echo f) rm …`, `` <`echo f` …``, `>"$(echo "a b")" …`, `<&$((0 + 0)) …` | miss | all |
| Blank in a target | `< <(echo a b) rm …`, `<<<$(echo a b) …` | miss | bash, zsh |
| Blank in a target | `<${x:-f } rm …` | miss | bash |
| Blank in an assignment | `X=$(echo a b) rm …`, `X="$(echo "a b")" …`, `X=$((1 + 2)) …` | miss | all |
| Blank in an assignment | `X=$[1 + 2] rm …`, `X=<(echo a b) …`, `X=(a b) …` | miss | bash, zsh |
| Blank in another word | `timeout $(echo 5) rm …`, `env $(echo A=b) rm …` | miss | all |
| Assignment form | `X+=1 rm …`, `a[1]=x …` | miss | bash, zsh |
| Assignment form | `a[1 + 1]=x rm …` | miss | bash |
| Here-document | `<<- E rm …` | miss | all |
| zsh forms | `>! f rm …`, `>>! f …`, `&>! f …`, `>&\|f …`, `>>& f …`, `>>&! f …`, `>>&\| f …`, `< =(echo a b) …` | miss | zsh |

The shells are bash 3.2, bash 5.3, zsh 5.9 and dash. We ran each form with a harmless
program. The assignment, other-word, here-document and zsh groups are not in the issue or in the
first version of this design. They have the same cause, and the same code closes them.

The privilege guard has the same misses, except for the first group and for `<&-sudo` and
`<& -sudo`, which it matches. On Windows it also misses `bash.exe -c 'sudo id'`,
`env.exe sudo id` and an unquoted `C:\Windows\System32\sudo.exe id`.

The **allow** rules have two of these gaps today:

| Line | Allow check gives | What the shell runs |
| -- | -- | -- |
| `git status; >&-bash<f` | `git` | `git`, `bash` (bash) |
| `>&-reboot` | an empty list | `reboot` (bash) |
| `>! ls bash x` | `ls` | `bash` (zsh) |

So an allow rule for `git` allows the first line in every mode, and a rule for `ls` the third. A
`BashTool` with an allow
list runs the second line. The allow check already refuses each line with a `{fd}<`, a
substitution or a here-document.

## Goals

- A deny rule for `rm`, the destructive guards and the privilege guard match each line of
  the first table, with the related program.
- On Windows, the privilege guard matches the three Windows forms.
- `echo x <&0`, `cat <&0`, `echo <&0 rm -rf /`, `X=$(echo rm) ls` and `echo {fd} rm` give no
  new match. The same applies when a `)` in a here-document or in a comment of a
  substitution seems to end it. (The lines of a here-document are still read as commands, which is
  a known limit.)
- **No match is lost.** Each name and each guard match of the baseline stays.
- An allow rule for `git` no longer matches the first line of the allow table, a rule for `ls`
  no longer matches the third, and an allow list refuses `>&-reboot`.
- **No `None` becomes `Some`** in `resolve_for_allow`. There is one accepted change for lines
  that gave an empty list: see "Changed results".
- The work stays linear in the length of the line.
- The book, the rustdoc and the changelog no longer name these limits.

## Non-goals

These limits stay, and the book names those that it does not name today. No issue is made.

- **The first command inside a substitution**, as in `$(rm x)`. This is the known limit
  "command substitution is not parsed".
- **A later command inside a substitution, after one of the forms**, as in
  `X=$(true; <&0 rm x)`. It is a miss today and stays one, because `_` replaces the text.
- **A substitution with a `case` pattern without its `(`, or with a here-document**, before a
  command: `<$(case a in a) echo f;; esac) rm x`. In bash 5.3, also a `{ …; }` in a `${ …; }`.
  A full shell parser is necessary.
- **A later form after a quoted substitution with a here-document**, when the text has an open
  quote or bracket and the `)` of the substitution is not the first character of its line:
  `"$(cat <<E`, `don't`, `E`, `true)"; <&0 rm x`. The same applies when the text has one backtick without
  its partner, because the `)` does not end an open backtick level.
  It also applies when a line of the text starts with a `)` between two parts with an open quote. To know the real end,
  the scan must read the delimiter.
- **A subscript with `;`, `&` or `|` in it**: `a[1 & 1]=x rm x`. These characters end the guess, because
  `echo a[; <&0 rm x` must stay a match.
- **A shift in `((…))` in a substitution**: `X=$( ((y = 1 << 2)); echo b) rm x`. The scan cannot know this
  from a here-document in two subshells.
- **A substitution that gives nothing, as the first word**: `$(echo) rm x` runs `rm`.
- **A substitution or a variable joined to other text after `env`**: `env $(echo A=)b rm x`.
- **An empty variable as the first word**: `$SUDO rm x` runs `rm`. The book has the general form, `$CMD arg`.
- **A substitution that gives options after a wrapper**: `nice $(echo -5) rm x` runs `rm`. The matcher reads
  `_` as the program. Only `env` is read past it, and there an option that takes the next word as its value
  still hides the command: `env $(echo -u) FOO rm x`. The same applies to `timeout $(echo -s) KILL 5 rm x`.
- **A continued line between `>` and `!`, with a second `>!` on the line**: zsh reads that `!` as a file, but the scan
  reads it as a part of the operator. The line is contrived.
- **Quotes of `cmd.exe`.** The parser reads `'` and `\"` as `sh` does on each platform. So on Windows
  `echo it's & sudo id`, `echo "C:\dir\" & sudo id` and `echo \" & C:\x\sudo.exe id` hide the second
  command. They are a miss today too. The `-c` payload of `bash.exe` in double quotes is also read as `sh` reads it.
- **Windows names for deny rules and the destructive guards.** They compare exact names on
  each platform, so a rule for `rm` does not match `/bin/rm` or `rm.exe`, and
  `bash.exe -c 'rm x'` is not followed. To change that is a change of the rule contract.

## Approaches

1. **Add a reading with the line rewritten (chosen).** `readings` already gives more than one
   text of a line. For a line with one of the forms, it also gives a text in which the form is
   written in a way that the splitter and the tokenizer read correctly today. The other
   readings stay, so no match can be lost. All consumers get the reading at once. Cost: such a
   line is read twice, and `resolve_all` gives some commands twice.
2. **Correct the splitter and the tokenizer.** This is the cleanest grammar. But the names `0`,
   `-`, `{fd}` and `f)` go away, so matches are lost and some lines change from `None` to
   `Some`. It also changes the result of the public `split_operators`.
3. **Read the text after the descriptor**, as the privilege guard does now. It does not find
   `rm -rf <&0 /` or `bash <&0 -c '…'`, and it does not help for the other groups.

## Design

### The rewrite

A new module `command_match/redirect_rewrite.rs` has one function:

```rust
/// `command` with each form that the parser misreads written in a form that it
/// reads. Borrows the input when there is nothing to change. Also gives `true` when
/// the scan removed a `!`.
pub(super) fn rewrite(command: &str, comments: Comments, bang: Bang) -> (Cow<'_, str>, bool)
```

It reads the line once, from left to right, with a stack of levels. It collects edits and
applies them at the end. `join_lines` does not change. It reads the rewritten text later, so a
comment that starts after a rewritten `-` is seen there too.

**The levels.**

| Level | Opens with | Closes with | Kind |
| -- | -- | -- | -- |
| Command | `$(`, `<(`, `>(`, `(`; `=(` at the start of a redirect target | `)` | command |
| Arithmetic | `$((` (two levels), `$[` | `)` for each level, `]` | text |
| Array | `(` directly after `NAME=` or `NAME+=` | `)` | command |
| Parameter | `${` | `}` | text |
| Backtick | `` ` `` | the next `` ` `` without a `\` | command |
| String | `"` | `"` | text |
| Subscript | `[` directly after a name or after `{` and a name, at the start of a word | `]` | text |

- The rules of the next table apply in each level except a string. In a text level this can be a
  guess, but the guess costs nothing: the edits of a level go away when the level is replaced, and
  when it does not close, they are necessary (`rm a[ <&0 -rf /`).
- In a **string**, only `\`, `"`, `` ` ``, `$(`, `$((`, `$[` and `${` have a meaning.
- In a **parameter**, **arithmetic** and **subscript** level, the openers are those of a string,
  with `'` as below. In an arithmetic level and in a subscript, a `(` or a `[` also opens one
  more level of the same kind. So `$[a[1] + 2]`, `a[b[0]]=x` and `a[(1 + 1)]=x` close at the right place. No
  other `(`, `<(` or `>(` opens a level there, and a `#` starts no comment.
- Single quotes hide their text in each level except a string. They are ordinary text in a
  parameter, arithmetic or subscript level when a string is open between it and the nearest
  command level (or level 0). The level stores this when it opens.
- A closer closes only the top level, with three exceptions:
  - A backtick closes the open backtick level with all that is open in it, also a `'` or a
    comment, as the shells do. The scan stores the index of that level.
  - A subscript level is only a guess. Another closer, a newline, `;`, `&` or `|` ends it. That
    character is then read again in the level below, so the `)` in `$(echo a[)` closes the `$(`.
  - A `)` that is the first character of a line, after blanks, closes the innermost open level that read a
    `<<` itself, with all that is open in it, also a `'` or a comment. This is the usual end of
    `"$(cat <<'E'`, a text, `E`, `)"`. The text can have an open `'`, `(` or `${`, and without this
    rule that hides each later form. The scan stores the index of that level. Level 0 has no
    closer, so the rule does not apply to it.
- Outside a string, a `\` hides the next character. A `\` and a newline are read as nothing. In
  a comment, a newline ends the comment, also after a `\`.
- A `#` at the start of a word starts a comment. At level 0 this applies only with
  `Comments::Read` and `Comments::Remove`. In a command level it applies in each mode.
- The redirect operators are `<`, `<>`, `<<`, `<<-`, `<<<`, `>`, `>>`, `>|`, `>>|`, `&>`, `&>>`,
  `&>|`, `&>>|`, `<&`, `>&` and the zsh forms of the next table. The next word is the target.

**The rules.**

| Form | Rule | Example |
| -- | -- | -- |
| Named descriptor | A `{name}` or `{name[…]}` that is a full word directly before `<` or `>`, and is not a target, goes away | `{fd}<f rm` → `<f rm` |
| Input copy | `<&` becomes `<` and a space, unless another `&` comes next | `0<&0 rm` → `0< 0 rm` |
| Joined `-` | After `<&` or `>&` and blanks, a `-` ends the redirect. A space comes after it, unless a blank, a newline, a backtick, one of `;&\|<>()` or the end is next. A new word starts there | `<&-rm` → `< - rm`, `2>&-rm` → `2>&- rm` |
| Here-document | The `-` of `<<-` goes away when a blank is next | `<<- E rm` → `<< E rm` |
| zsh forms | `>&\|` and `>&!` become `>`. `>>&`, `>>&\|` and `>>&!` become `>>`. The `!` after `>`, `>>`, `&>` and `&>>` goes away | `>! f rm` → `> f rm`, `>>&\|f` → `>>f` |
| Assignment | At the start of a word, `NAME+=`, `NAME[…]=` and `NAME[…]+=` become `NAME=` | `a[1 + 1]=x rm` → `a=x rm` |
| Substitution | Each outermost `$(…)`, `$((…))`, `$[…]`, `${…}`, `` `…` ``, `<(…)`, `>(…)`, `=(…)` and array `(…)` becomes `_`, in each word | `<$(echo f) rm` → `<_ rm`, `X=(a b) rm` → `X=_ rm` |

Details:

- The space after `<` is necessary: `<&3->f` must not become the zsh glob `<3->`.
- `>&1`, `2>&1` and `&>f` do not change. A `-` in quotes or after a `\` is a file name.
- `{fd} <f`, `x{fd}<f`, `{1a}<f` and `{fd}&>f` do not change: no shell reads a named
  descriptor there.
- **A substitution with a here-document is not replaced.** When a command level reads `<<` (not
  `<<<`), it gets the mark "keep". A level gives its mark to the level below when it closes.
  Without this, `MSG=$(cat <<EOF`, `1) sudo apt install x`, `EOF`, `)` gives a wrong match, because the `)` of
  the list ends the substitution too early. The comment rule in a command level has the same
  purpose.
- A level without its end, or with the mark "keep", is not replaced. The edits inside it stay. So
  an open `$(` or `${` in a here-document does not hide a later form, unless a string is open around it. For
  that case, see the rule for a `)` at the start of a line.
- When a substitution becomes `_`, the edits inside it are dropped. The other readings still
  have its text, so a match such as `rm` in `<$(true; rm x) ls` stays.
- A subshell `( … )` is a level but not a substitution, so its edits stay.
- `_` is a neutral name: it is not a protected path, a descriptor or a program of a rule. The
  text around it stays, so `>/etc/$(date +%s) x` is `>/etc/_ x`, which the write guard matches.
- `{fd}` and the zsh forms are read for each shell, because the matcher does not know the shell.
  So `echo x >!/etc/passwd` is a match, although bash writes to the file `!/etc/passwd`.
- **The two meanings of `>!`.** In bash and dash, the `!` of `>! rm x` is the file, and `rm` is the program. The source text
  is then the correct one, but another form on the line can make it wrong: `<&0 >! rm x`. So when
  the rewrite removes a `!`, there is also a rewritten text that leaves each `!` in its place. One shell runs the line, so
  one choice for the full line is sufficient.

**Why each word.** The first draft replaced a substitution only in a target and an assignment.
That needs the kind of each word, and it misses `timeout $(echo 5) rm x`. The cost of the
simple rule is one more reading for each line with a substitution. The allow check already
refuses these lines, so only the deny rules and the guards have the cost.

### A substitution after `env`

`env $(cat .env) rm x` is a usual line, and the rewrite gives `env _ rm x`. The walk in
`wrapper_walk.rs` takes `_` as the program and stops. So for `env` only, a word that has only `_`
characters (`env $(a)$(b) rm x` gives `__`) is a reading, and the walk also continues after it, as for an assignment. The main
reading, and thus `resolve_command`, does not change. The same applies to a word that is a variable, such as
`$VARS` or `$1`, also after `_` characters (`_$x`), because `env $VARS rm x` and `env ${VARS} rm x` run the same command. It
does not apply to a word with `$(`, `${` or `$[`, which the source text can cut at a blank. This is not done for `sudo`: in
`sudo $(which docker) rm x`, the substitution is the program, and a rule for `rm` must not match.
`env $(which docker) rm x` gives such a match without need, and that is accepted.

### The readings

`readings` makes its list as today. Then it makes the same list from the rewritten text (the
rewrite and `join_lines` get the same comment mode), and adds each text that is not in the
list. A mode for which the rewrite changes nothing adds no text, but the other modes are still
read. With the second text for a `!`, the list has at most nine texts.

The consumers do not change for this: `resolve_into` (deny rules, destructive guards,
`resolve_all`, `command_names`), `segment_readings` (the refusals of the allow check) and
`runs_at` in `privilege.rs`.

A text in quotes, such as a `-c` payload, is read at the next depth, and then `readings`
applies to it. All readings of a text share the set of followed payloads.

The privilege guard and `segment_readings` keep the reading after the descriptor
(`after_descriptor`). With it, the guard asks for `echo <&0 sudo` without need. To remove it
would lose that match, and the issue forbids that.

### Windows names in the privilege guard

- `Names::Base` gets the platform: `Names::Base(Platform)`. It compares
  `platform.base_name(word)`, so on Windows `bash.exe`, `ENV.EXE` and `C:\x\bash.exe` in quotes
  are followed. On the other platforms the result is the same as today. `Names::Exact` does not
  change, so no other rule changes. `Platform` gets the derives `Debug`, `PartialEq` and `Eq`.
- On Windows, `cmd.exe` does not read `\` as an escape. So `runs_at` at depth 0 also reads the
  line with each `\` outside double quotes written as `/`. Outside quotes, a `"` after a `\` opens a
  string, and in a string `\"` does not end it. `C:\Windows\System32\sudo.exe id` is then
  `C:/Windows/System32/sudo.exe id`. The first reading stays. Text in double quotes does not change,
  because `bash.exe` reads its payload with `\` as an escape. A payload is not read in this second way.
  In `cmd.exe` a `'` is an ordinary character, so a `\` in single quotes changes too. The guard then asks for
  `bash.exe -c 'C:\sudo.exe id'` without need, and that is accepted.

### Changed results

- `resolve_all("<&0 ls")` gives `0` and `ls`. Before, it gave `0`. In the same way
  `X=$(echo a b) ls` gives also `ls`. Some commands on such a line are there twice, and the
  rustdoc already permits that.
- An allow rule for `0` no longer matches `<&0 ls`. An allow rule for `ls` still does not
  match it, because of the `0`. A `BashTool` allow list needs `0` and `ls` for this line. That
  is not obvious to a user, but the name `0` cannot go away.
- An allow rule for `f` no longer matches `>! f ls`. The line needs `f` and `ls`.
- A line with a substitution gives its commands twice in `resolve_all`, also when nothing was
  hidden. Exact lists in `command_match.rs` change for this (near 2339, 2838, 3743 and 3764 to
  3773). Each changed list must have all its old names.
- Five lines of the test `clobber_known_missed` in `permission.rs` become matches, such as
  `echo x &>f rm ${A%)} -rf /`. The test and the rustdoc of `looks_like_markup` change.
- `env _ x` gives `env`, `_` and `x`.
- **Accepted:** an allow rule for `ls` now matches `>&-ls`. Before, the list of programs was
  empty and the rule did not match. bash runs only `ls` for this line. zsh does not run `ls`: it
  runs `$NULLCMD` (by default `cat`) and writes to the file `-ls`.

## Safety arguments

- **No lost match:** `readings` only adds texts at the end of the list, and the Windows reading
  is one more text. The change for `env` only adds an entry. On Windows, more words are wrappers, and
  that can hide a word such as `(sudo)\\env.exe`. So the guard there also reads each segment with the names of the
  other platforms, which are the names of the baseline. Deny rules and guards match when one entry matches.
- **No `None` becomes `Some`:** `has_unread_form` and the other text rules read the original
  line. Each check on entries or segments refuses when one is a hit, so more of them can only
  give more `None`.
- **Allow rules:** an allow rule needs a match of all entries, and at least one entry. So more
  entries make it narrower, except when the list was empty before.
- **Linear:** the rewrite reads each byte once, pushes at most one stack entry for it, and drops
  each edit at most once. It does not search for the end of a level, and it does not walk the stack:
  the mark "keep", the open backtick and the open string are stored. The list of texts is at
  most three times as long.

## Tests

- `redirect_rewrite.rs`: a table of texts and results for each rule and each detail above, in
  each comment mode. It has quotes, escapes (`\<&1`, `<\&1`, `<&\-x`), `<&"-"x`, `<&&`, a tab, a
  continued line in each form, nested and unclosed substitutions, a quoted `)` in a
  substitution, and text that is not ASCII. It also has `"${x#(}"; <&0 x`, `"${x:-don't}"; <&0 x`,
  `X="${Y:-"a b"}" x`, `${#x}`, `v=${l%% #*}; <&0 x`, `` X=`echo it's` x ``,
  `X=$(((1 + 2) * 3)) x`, `>|$(echo a b) x`, `>{fd}>f`, and `echo a # c\` with `<&0 x` on the next
  line. Also `rm a[ <&0 -rf /`, `$[a[1] + 2]`, `a[b[0]]=x`, `X=$(echo a[) x`,
  `echo "$(echo ${x:-'a}'})"; <&0 x`, `echo "${a:-${b:-don't}}"; <&0 x`, `echo "${x#<(}"; <&0 x`,
  and a here-document with an open `${` before `<&0 x`. The same in `echo "$(cat <<'E'` … `)"; <&0 x`,
  with the texts `${ a`, `sad :(`, `don't` and `# it's`, and `a[(1 + 1)]=x c`.
- `permission.rs`: each line of the first table for the deny rule, the destructive guards and
  the privilege guard, also in `bash -c '…'`, after `;`, and with `&>f` before the command.
  `>&-# it's`, a newline and `rm -rf /`. The lines that must not match are in a second list.
  It has the here-document `MSG=$(cat <<EOF` with the line `1) sudo apt install x` and with
  `1) rm -rf / is dangerous`, and `X=$(` with the comment line `# a) rm -rf / is not safe`.
- Allow rules: the three lines of the allow table, `>&-ls` with a rule for `ls`, and a
  `BashTool` allow list with `>&-reboot` and `<&0 ls`.
- `command_match.rs`: the exact entries for `<&0 ls`, and `None` for lines that gave `None`,
  such as `<&- ls`, `<&0 PATH=. ls`, `{fd}<f ls` and `<$(echo f) ls`. The test of the segments
  gets the new segments.
- `privilege.rs`: `bash <&0 -c 'sudo id'` and `timeout <&0 5 sudo id` move from the limits to
  the matches. The Windows forms match with `Platform::Windows` and not with
  `Platform::Other`. `echo C:\sudo.exe` does not match. `C:\"Program Files"\sudo.exe id` matches.
- `wrapper_walk.rs`: `env _ x`, `env _ _ x`, `env __ x`, and `sudo _ x` with no reading `x`.
- **A generated comparison in the crate.** It puts each form at each word position of a set of
  lines. It compares the result with and without the rewritten texts: names and guard matches
  are a superset, `None` stays `None`, and an allow rule does not start to match, except when
  the list was empty. `readings` gets a `#[cfg(test)]`
  thread-local switch for the old list, because the public rules cannot pass a parameter. The
  fixture of SMA-1005
  must pass and does not change. It has some lines with a substitution, but no other form, so
  it gives little evidence for this change.
- **A differential test** runs the forms with a harmless program in the shells that the existing
  tests use. When a shell runs the program, `command_names` must give it. Each form must run in
  one shell at least, when that shell is installed: a named descriptor needs bash 4.1 (4.3 for an array element), and
  the zsh forms need zsh. Linux CI has no zsh, so macOS CI checks these. The program makes a file,
  because a redirect can take its output.
- The linear-time tests get each form repeated, and `<$(`, `X="$(`, `` <` ``, `<${`, `a[` and `{a[`
  repeated without an end. Also `$(` repeated and then `<<a ` repeated, and `$(` repeated and then
  `` `x` `` repeated.

## Documentation

- `permission.rs`: remove the closed limits from `DenyRule::bash_command` and from
  `GuardRule::privilege_escalation_defaults`, also the Windows item.
- `command_match.rs`: `resolve_all`, `readings` and `segment_readings` name the new texts.
  `resolve_for_allow` says that `<&0 x` gives `0` and `x`. `split_operators` says that it
  still ends a command at the `&` of a `<&`, so a caller that uses it with `resolve_command`
  does not get this fix. The `.git` limit of `resolve_for_allow` for the zsh forms goes away.
- `privilege.rs` and `wrapper_walk.rs`: the module text and `Names`. `allow_rules.rs`: two test
  comments about `<&0`.
- `permissions-guardrails-hooks.md`: remove the closed limits (the privilege guard list and
  the list "Scope & limitations", also the zsh write forms and `>! .git/config`), and add the
  limits of the non-goals that it does not have.
- `CHANGELOG.md` of the core crate: entries under Fixed, also for the allow gaps, and upgrade
  notes for the names `0` and `f`. `CHANGELOG.md` of the tools crate: the allow list.
  release-plz makes the version bumps.
- No README names the limits.
