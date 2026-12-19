# SMA-970: match `>|`, `>&file`, `&>file cmd` and line continuations

Linear: SMA-970. Builds on: SMA-966 (PR #502) and SMA-969 (PR #504), both merged.

## Intent

`echo x >|/etc/passwd` and `echo x >&/etc/passwd` write to the file. The
destructive-command guard misses both:

- `split_operators` cuts the line at the `|` of `>|`.
- `parse_redirect` reads each `>&` as a descriptor copy and drops the target.

Sven added a third gap to the scope on 2026-12-19. dash has no `&>`. It reads
`echo x &>f rm -rf /` as `echo x &` and `>f rm -rf /`, and it runs `rm`. The guard,
the deny rules and the allow rules see only `echo`. `BashTool` starts `sh`, which is
dash on Debian and Ubuntu. bash and zsh read the same text as one command.

A probe of this gap found a fourth one. The tokenizer does not end a word at `&>`. So
`rm -rf /&>/dev/null` has the argument `/&`, and the guard misses it. This applies to
all three shells.

Sven approved this spec on 2026-12-19 and added a fifth gap. The parser does not join a
line that ends with `\` to the next line. In `cd /x && \` with `rm -rf /` on the next
line, the second program is a newline and `rm`. So the guard and the deny rules miss
it. Agents write this layout often.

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
| `echo x &>f cmd`, `echo x&>f cmd` | one command | runs `echo x &`, then `>f cmd` | one command |
| `echo x &>>f cmd` | error in bash 3.2 | runs `echo x &`, then `>>f cmd` | one command |
| `echo $(a &>f) cmd` | `cmd` is an argument | `cmd` is an argument | `cmd` is an argument |
| `>&1-` | moves the descriptor | error | writes `1-` |
| `echo \>\|cat` | a pipe | a pipe | a pipe |
| `echo \>& echo f` | two commands | two commands | two commands |

`⏎` is a newline in this table and in the text below.

| Form | bash | dash | zsh |
| -- | -- | -- | -- |
| `true && \⏎echo x`, `ec\⏎ho x`, `echo a\⏎#b` | joined | joined | joined |
| `echo "a\⏎b"` | joined | joined | joined |
| `echo 'a\⏎b'` | keeps both characters | the same | the same |
| `echo a\\⏎echo b` | two commands | two commands | two commands |
| `echo a # c\⏎echo b` | two commands | two commands | two commands |
| `echo a \` + CR LF + `echo b` | two commands | two commands | two commands |
| `echo x &\⏎>f echo y` | one command, `&>` | two commands | two commands |
| `echo x >\⏎\|f` | `>\|` | `>\|` | error |

## Goals

- The guard matches both forms, for protected system paths and protected dot paths,
  with and without a command word, and in `bash -c`.
- `2>&1`, `>&2`, `>&-`, `>|/dev/null` and `>&/dev/null` do not match.
- The guard, the deny rules and the allow rules see the command after `&>f` as dash
  runs it, and they keep the bash reading. The stricter result applies.
- `&>` ends a word.
- The guard and all rules read a continued line as the shells do, also in `bash -c`.
- A `\` at the end of a comment does not hide the command on the next line.
- A real pipe still splits, also after an escaped or quoted `>`.

## Non-goals

- The zsh-only forms `>&|f`, `>>&f` and `>!f`.
- The zsh numeric glob before a pipe, as in `ls <->|tee f`. The parser cannot know
  which shell runs the line. In bash and dash, the same text is `<-` and `>|tee`.
- The escape character `^` of `cmd.exe`. The parser reads POSIX shell text.
- A `&>` in a substitution that comes after another `&>`, such as
  `echo x &>f A=$(b &>/dev/null) rm -rf /`. A correct result needs a stack of open
  substitutions. The guard misses this line today also.
- `tee $(cmd 2>&1)/.git/config`. The guard misses this write today also.
- Here-document text, which the split reads as commands.
- A quote character in a comment, such as `make # it's fine⏎rm -rf /`. The split reads
  a quoted string there, so the guard misses this line today also. It is proposed as a
  separate ticket.
- A comment in backticks that starts directly after the backtick.
- The line continuation `^` of `cmd.exe`.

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

For `&>`, there are three ways:

- **D. Read the line both ways (proposed).** A line gives the commands of the bash
  reading, as today, and also the commands that only dash runs. No match is lost. An
  allow rule can refuse a rare line, such as `ls &>f dir`.
- **E. Always split at `&>`.** This is simpler, but it loses matches for bash:
  `rm &>f -rf /` gives `rm` and `>f -rf /`. It also changes `split_operators` for the
  tested line `cmd &>file`.
- **F. Find which shell runs the line.** The matcher is a pure function of the text,
  and `sh` can be each of the three shells.

For line continuations, there are two ways:

- **G. Join the lines before the split (proposed).** One small function removes each
  continuation. All other functions then see the text that the shell sees.
- **H. Handle `\⏎` in each function.** The split, the word reader and the redirect
  parser each need the rule, also in the middle of an operator such as `&\⏎&`. The
  split returns parts of its input, so it cannot join them.

## Design

All code changes are in `crates/paigasus-helikon-core/src/command_match.rs`.

### Line continuations

1. A private function `join_continued_lines` has a parameter for the meaning of `#`:
   "read comments" or "ignore comments". It returns a `Cow<str>`, and it borrows the
   input when the input has no `\⏎`.
2. It removes each `\⏎` that is outside single quotes and outside a comment. The `\`
   must not be escaped. In double quotes it also removes the pair. Other escaped pairs
   stay as they are.
3. In a comment, it removes only the `\` of a `\⏎` and keeps the newline. The split reads
   `\⏎` as an escaped character, so without this step `echo a # c\⏎rm -rf /` stays one
   command. In a comment, `\\` is also a pair, so `\\⏎` stays as it is. Without this
   rule, `echo a # c\\⏎rm -rf /` becomes one command, and an allow rule for `echo`
   accepts it.
4. A comment starts at an unquoted, unescaped `#` at the start of a word: at the start
   of the text, or after an unescaped space, tab, newline or one of `;&|()<>`. A removed
   pair does not change whether the next character starts a word. So `a\⏎#b` has no
   comment, and `a \⏎# b` has one. A comment ends before the newline. Quotes in a comment
   do not change the state of this function.
5. This rule cannot find each comment correctly. In `v=${l%% #*}; rm -rf build \⏎  /`,
   the `#` starts no comment, and the shell joins the lines. So `resolve_into` joins its
   text in both ways. If the two results are equal, it reads one. If not, it reads both
   and gives the commands of both. The "ignore comments" result has the quote state of
   the split, so no match of today is lost.
6. `resolve_into` does this for each `bash -c` payload also, because the inner shell
   joins the lines again. `resolve_command` reads one command, so it uses "ignore
   comments" only.
7. `split_operators` returns parts of its input, so it does not join. Its doc comment
   says so. It keeps its result for `\⏎`.
8. The time is linear in the length of the text.

### `split_operators`

1. Keep the index that comes directly after the last unquoted, unescaped `>`. Use an
   `Option<usize>` with the start value `None`, so that `|a` still splits.
2. A `|` at that index is part of the redirect. Continue after it. This also covers
   `N>|` and `>>|`.
3. The `&` branch uses the same index in place of `bytes[i - 1] == b'>'`. So
   `echo \>& rm -rf /` now splits. Today the guard misses that `rm`. This is a small
   addition to the ticket, because both branches need the same test.
4. `>||` gives the redirect `>|` and then a pipe. `>|&` gives `>|` and then `&`. Both
   are syntax errors in the shell.

### `&>`: read the line both ways

1. `split_operators` keeps its result: `cmd &>file` is one segment.
2. The loop of `split_operators` moves to a private function with a parameter for the
   meaning of `&>`: a redirect, or the operator `&` before a `>`. So there is one
   scanner for quotes and escapes. `split_operators` calls it with "redirect".
3. After the join, `resolve_into` resolves each segment, as today, with the `bash -c` re-entry. It then
   splits the same segment again with "operator". This second step must also run for a
   segment that had a `bash -c` payload.
4. For each part after the first one, read the words and the redirect targets in source
   order, and find the program:
   - **Closer.** Cut the part at the first closer of a substitution that opened before
     the part. This is a `)` with no opener in the part. For backticks, count the
     unquoted ones in the segment before the part. If the count is odd, the first
     backtick of the part is the closer. If it is even, that backtick is an opener. The
     closer can be in a redirect target, as in `echo $(a &>/dev/null) x`.
   - **Target with a space.** If the redirect target opens a `(` or a backtick that it
     does not close, skip the words up to its closer. So `+%s).log` in
     `make &> build_$(date +%s).log` is not a program.
   - **Comment.** If the first command word starts with `#`, drop the part.
   - If a program stays, resolve the part as a command, with the re-entry. A part with
     only a wrapper has the wrapper as its program (SMA-969).
   - If no program stays, drop the part. The bash reading already has its redirects.
5. The first part needs a second check only when it has only a wrapper. dash runs
   `sudo -s &>f echo x` as `sudo -s &` and `>f echo x`, but the bash reading has only the
   program `echo`. So add the first part when its program is a wrapper. In all other
   cases, the bash reading has the same program and at least the same arguments and
   redirects. `enclosed_arg` can differ when the backticks are odd. This is a known
   limit, and it is missed today also.
6. The time stays linear in the length of the line. Each nested `bash -c` payload can be
   read two times here and two times in the join, so with `MAX_REENTRY_DEPTH` the deepest
   text is read at most a constant number of times (4^3 = 64). The result can have the same command two times.
7. The added commands are in the result of `resolve_all`. The deny rules, the allow
   rules and `BashTool` then need no change. `resolve_command` reads one segment in
   the bash way, as today.
8. `&>|f cmd` and `&>>f cmd` use the same rule.

### `read_word_marked`

A word also ends at an unquoted, unescaped `&` with a `>` directly after it. So
`rm -rf /&>/dev/null` has the arguments `-rf` and `/`.

In double quotes, the shell removes a `\` only before `$`, a backtick, `"`, `\` and a
newline. The tokenizer removes it before each character. So `bash -c "echo x \>|rm y"`
has the payload `echo x >|rm y`, and the new `>|` rule hides the `rm` that the parser
finds today. The tokenizer must keep the `\` as the shell does.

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
necessary. `>|` no longer cuts a line, but other causes stay: `</dev/null >/etc/passwd A=${x%>;*}`, a CR byte at the end, and
`env -u # >`. Only the doc comment of `looks_like_markup` changes:

- Remove the `>|b` examples and use `A=${x%>;*}`.
- `</dev/null >/etc/passwd </x>|b` now matches.
- Say that a write that ends with a closing tag is still missed, for example
  `</dev/null >/etc/passwd A=${x%</x>;*}`.

### Doc comments

Update `split_operators`, `resolve_all`, `RedirectOp::Out`, `RedirectOp::Append`,
`RedirectOp::FdDup` and `Redirect::target`. Add one sentence about `&>` to
`AllowRule::bash_command` and `DenyRule::bash_command`.

### Which results change

- **Allow rules and the `BashTool` allow list.** `echo x >|out.txt` has the one
  program `echo`. Today `out.txt` is a second program, so an allow rule for `echo`
  does not match and `BashTool` refuses the line. Both now accept it, the same as
  `echo x >out.txt`. The guard runs before the allow rules, so a protected target
  still asks.
- **Deny rules.** A `DenyRule` for `rm` matches `echo x >|rm` today. It stops to
  match. The shell writes a file with the name `rm` and does not run it.
- **A command after `&>f`.** `echo x &>f rm -rf /` matches. A `DenyRule` for `rm`
  matches `echo x &>f rm y`, and an `AllowRule` for `echo` stops to match it.
- **Rules, without need in bash.** `ls &>f dir` gives the programs `ls` and
  `dir`. An `AllowRule` for `ls` stops to match, and the `BashTool` allow list refuses
  the line. A `DenyRule` for `rm` matches `which &>f rm`. The usual order `ls dir &>f`
  does not change. A refusal is the safe result.
- **A wrapper alone after `&>f`.** `echo x &>|f sudo -s` gives the programs `echo` and
  `sudo`. An `AllowRule` for `echo` does not match it, and a `DenyRule` for `sudo`
  matches it. `command_names` also gives the names of these parts.
- **Continued lines.** The guard and the deny rules match the command after `\⏎`. An
  `AllowRule` for `cargo` starts to match `cargo build && \⏎cargo test`. An `AllowRule`
  for `echo` stops to match `echo a # c\⏎rm x`. Today it allows this line, and the shell
  runs `rm`.
- **Continued lines, correct and no longer matched.** `bash -c "echo a \⏎rm -rf /"` and
  `bash -c "echo a # c\⏎rm -rf /"`: the outer shell joins the line, so `rm` does not run.
  `make >/dev/null\⏎  2>&1`: today the target includes the newline.
- **Continued lines, without need.** `curl https://h/$(id)#top \⏎  -o out` gives `curl`
  and also `-o`, so an `AllowRule` for `curl` stops to match. The same applies to each
  `#` that looks like a comment before a continued line.
- **Continued lines in here-document text.** A Dockerfile in a here-document often has
  `RUN apt-get update && \⏎    rm -rf /var/lib/apt/lists/*`. A `DenyRule` for `rm` starts
  to match it, the same as it matches the text without a continued line today. A
  `| \⏎  tee /etc/apt/sources.list.d/x.list` starts to ask. This is the known limit of
  here-document text, and it is the most usual new cost.
- **A wrapper alone before `&>f`.** `sudo -s &>f echo x` gives the programs `echo` and
  `sudo`. An `AllowRule` for `echo` stops to match it. `sudo &>f rm x` gives `rm` and
  `sudo`, so an `AllowRule` for `rm` stops to match it also, without need in bash.
- **Other lines with `&>`, without need.** A process substitution or a quoted or braced
  target with a space gives a false program. Examples are `cmd &> >(tee log)`,
  `diff &>/dev/null <(sort a) <(sort b)`, `cmd &>"$(date "+%Y %H").log"` and
  `cmd &>${LOG:-/tmp/a b}`. An allow rule for `cmd` stops to match them.
- **A `&>` in a comment, without need.** `echo x # c &>f rm y` gives also `rm`.
- **A word joined to `&>`.** `rm -rf /&>/dev/null` matches. `rm&>f x` has the program
  `rm`, not `rm&`, so the deny rules match.
  `tee /dev/null&>f` asks today and stops to ask.
- **`rm` guard.** `echo x >|rm -rf /` stops to match. The shell runs only `echo`.
- **New and correct.** `tee >|log /etc/passwd`, `rm >|log -rf /` and
  `>|log rm -rf /` match. Today `log` is the program of the second part. A `DenyRule`
  for `rm` also matches `>|log rm x`.
- **A `\` in double quotes.** `echo "a\b"` has the argument `a\b`, as in the shell.
  Today it is `ab`. `bash -c "echo \>& rm -rf /"` starts to match.
- **The `\>&` split.** An `AllowRule` for `echo` stops to match `echo \>& cat`. The
  guard stops to match `tee \>& /etc/passwd`. Both are correct: the shell runs
  `/etc/passwd` as a command and does not write it.
- **Lost, and the shell does the dangerous part.** These are contrived:
  - ``rm -rf ~/`ls >|f` `` matches today only because the split cuts the backticks.
    The form with `>f` is missed today.
  - `zsh -c 'ls <->|tee /etc/passwd'`. See "Non-goals".
  - `bash -c "$(cat <<'EOF'⏎# c\⏎rm -rf /⏎EOF⏎)"`. The shell keeps the `\⏎` there.
  - `echo x &>${A#(}f rm -rf /` and `echo x &>f rm ${A%)} -rf /`, in dash. The parser
    counts a parenthesis in `${…}`. Both are missed today also.
  - ``echo `a | b` &>f rm `x` -rf /``, in dash. The split cuts the first pair of
    backticks, so the second pair looks like a closer. Only the arguments of `rm` are
    lost, so the rules are correct. It is missed today also.
  - `echo x >|>( tee /etc/passwd)`. The form with `> >( tee …)` is missed today.
  - `</dev/null >/etc/passwd >|b A=${x%</x>;*}`. The form without `>|b` is missed today,
    because the line ends with a closing tag.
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
  allowlist. For here-document text, see the Dockerfile item.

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
  `echo x &>|f rm -rf /`, `echo x &>f rm -rf /`, `echo x &>>f rm -rf /`,
  `echo x&>f rm -rf /`, `echo x &>f bash -c 'rm -rf /'`,
  `bash -c 'echo x &>f rm -rf /'`, `echo a &>f echo b &>g rm -rf /`,
  `echo $(a &>f rm -rf /)`,
  `bash -c 'echo x' &>f rm -rf /`, `echo x &>log_$(date +%s) rm -rf /`,
  `echo x &>f tee /etc/passwd`, `rm -rf /&>/dev/null`,
  `rm&>f -rf /`, `echo x | tee .env&>f`, `tee >|log /etc/passwd`, `rm >|log -rf /`,
  `>|log rm -rf /`, `</dev/null >/etc/passwd </x>|b`.
- **Must match, and is missed today, with a continued line:** `cd /x && \⏎rm -rf /`,
  `echo x | \⏎tee /etc/passwd`, `rm \⏎-rf /`, `r\⏎m -rf /`, `sudo \⏎  rm -rf /`,
  `rm -rf "/\⏎"`, `echo x >\⏎/etc/passwd`, `echo x >\⏎|/etc/passwd`,
  `echo x &\⏎>f rm -rf /`, `bash -c 'cd x && \⏎rm -rf /'`, `bash -c "rm \⏎-rf /"`,
  `bash -c "cd x && \\⏎rm -rf /"`, `echo a # c\⏎rm -rf /`, `# c\⏎rm -rf /`, and
  `rm -rf \⏎/`.
- **Must not match, with a continued line:** `echo rm \⏎-rf /`, `echo 'a\⏎rm -rf /'`,
  `echo a \⏎rm -rf /`, `bash -c "echo a \⏎rm -rf /"`, `bash -c "echo a # c\⏎rm -rf /"`,
  `make >/dev/null\⏎  2>&1`.
- **Must match as today, with a continued line:** `cd x && \` + CR LF + `rm -rf /`,
  `echo a\\⏎rm -rf /`, `true &\⏎& rm -rf /`, `echo a\⏎#b; rm -rf /`,
  `bash -c "cd x && \⏎rm -rf /"`, `rm -rf build \⏎  /`, `echo a # c\\⏎rm -rf /`,
  `echo $(id -u)#1; echo x | tee \⏎  /etc/hosts`,
  `v=${l%% #*}; rm -rf build \⏎  /`,
  `git commit -m "$(echo "fix #12")"; rm -rf build \⏎  /`.
- **Known limit, matches without need, with a continued line:** a here-document with
  `RUN a \⏎  | \⏎  tee /etc/apt/x.list`.
- **Known limit, missed, with a continued line:**
  `bash -c "$(cat <<'EOF'⏎# c\⏎rm -rf /⏎EOF⏎)"`.
- **Must match, and is missed today:** `bash -c "echo \>& rm -rf /"`.
- **Must match as today:** `bash -c "echo x \>|rm -rf /"`, `bash -c "rm -rf \/"`,
  `bash -c "rm -rf \"/\""`, `echo x >|/dev/null | tee /etc/passwd`,
  `echo \>|tee /etc/passwd`, `echo ">"|tee /etc/passwd`, `|tee /etc/passwd`,
  `rm &>f -rf /`, `rm -rf / &>/dev/null`, `tee &>f /etc/passwd`,
  `echo x &>/etc/passwd`.
- **Known limit, matches without need:** here-documents with the lines
  `A -->|.env| B` and `<br>|/etc/x`, and `cat $(cmd >&/dev/null)/x`.
- **Known limit, missed:** ``rm -rf ~/`ls >|f` `` and
  `zsh -c 'ls <->|tee /etc/passwd'`.
- **Must not match:** `cmd 2>&1`, `cmd >&2`, `cmd >&-`, `cmd 2>&1-`, `>&2`,
  `(cmd >&2)`, `` `cmd >&2` ``, `cat $(cmd 2>&1)/.git/config`, `echo x >|/dev/null`,
  `>|/dev/null`, `echo x >&/dev/null`, `>&/dev/null`, `(cmd >&/dev/null)`,
  `echo x >|out.txt`, `echo x >&out.txt`, `echo x >&$fd`, `echo x >|rm -rf /`,
  `make &>/dev/null`, `echo $(a &>/dev/null) rm -rf /`,
  `` echo `a &>/dev/null` rm -rf / ``, `echo "x &>f rm -rf /"`,
  `echo \&\>f rm -rf /`.

Split tests in `command_match.rs`:

- `echo x | tee y` gives two segments. `a>b|c`, `cmd 2>&1|tee y`, `echo \>|cat`,
  `echo ">"|cat` and `echo \>& cat` also give two.
- `echo x >|f`, `echo x 2>|f` and `echo x >&f` give one segment.
- `echo x >|f|cat` gives `echo x >|f` and `cat`.
- `echo x &>|f` and `cmd &>file` give one segment. `|a` gives `a`.

Join tests in `command_match.rs`: the result for each row of the second shell table, a
borrowed result for a text with no `\⏎`, text with multibyte characters, a `\` at the
end of the text, `echo \ #b\⏎c` (an escaped space does not end a word, so this is no
comment), and 100,000 continuations in linear time.

Parser tests in `command_match.rs`:

- The operation and the target for each form, and `FdDup` with an empty target for
  each descriptor form and for `>&` with no word.

- `resolve_all("echo x &>f rm y")` gives the programs `echo` and `rm`.
  `resolve_all("echo $(a &>/dev/null) x")` gives only `echo`, and so does
  `resolve_all("echo x &>f")`, `resolve_all("echo x &> b_$(date +%s).log")`, the same
  line with backticks, `resolve_all("echo x &>f # quiet")` and
  ``resolve_all("echo `a &>/dev/null` `b &>/dev/null` x")``.
- A line with `&>f` 100,000 times, with a space between, finishes, as the linear-time tests of SMA-964.

Rule tests:

- `permission.rs`: an `AllowRule` for `echo` matches `echo x >|out.txt`. It does not
  match `echo a # c\\⏎rm x`, `echo x &>|f rm y`, `echo x &>f rm y`, `echo \>& cat`, `echo x &>|f sudo -s` or
  `echo a # c\⏎rm x`. It matches `echo a && \⏎echo b`. A `DenyRule` for `rm` does not match
  `echo x >|rm`, and it matches `>|log rm x`, `echo x &>f rm y` and `rm&>f x`. An
  `AllowRule` for `make` matches `make &>/dev/null`, `make &> build_$(date +%s).log` and
  `make &>/dev/null # quiet`.
- `paigasus-helikon-tools/tests/bash.rs`: a `BashTool` with the allow list `echo`
  permits `echo x >|out.txt` and refuses `echo x &>f rm y`. Add `#[cfg(unix)]`.

All tests of SMA-964, SMA-965, SMA-966 and SMA-969 must pass without a change, with one
exception. `command_names_include_the_removed_wrappers` has the input
`echo a | </dev/null sudo -s </x>|b`, and `>|` no longer splits it. Replace it with
`echo a | </dev/null sudo -s A=${x%</x>;*}` and the names `echo`, `sudo` and `*}`.

## Documentation

`docs/book/src/concepts/permissions-guardrails-hooks.md`, in the limits:

- Replace "`>|` and `>&file` are not matched as writes" with the zsh-only forms and
  the zsh numeric glob.
- Say that the parser does not read the syntax of `cmd.exe`, such as `^`.
- Add the Mermaid line and the Dockerfile lines to the item about here-document text.
- Say that a quote character in a comment can hide the commands after it.
- Say that the text after `&>file` is also read as a command, because dash runs it.
  So an allow rule for `ls` does not match `ls &>f dir`, and a deny rule for `rm`
  matches `which &>f rm`. Put the redirect at the end: `ls dir &>f`.

The crate READMEs do not describe this parser, so they need no change.

## Release

Type `fix(core)`. No manual version bump. The public types do not change. The branch
starts from `main` after the merge of PR #502 and PR #504.
