# Close the open gaps of the command guard and the Bash rules

Issues: SMA-973, SMA-998, SMA-999, SMA-1002, SMA-1003, SMA-1004, SMA-1005, SMA-1015.
One branch and one PR deliver all eight. Baseline: `main` at `2e96b046` (SMA-977).

## Intent

Three layers read a Bash line: the guards, the deny rules and the allow rules. Each
layer has known gaps. A guard or a deny rule can miss `rm -rf /`. An allow rule can
allow a line that runs another program. The SDK also has no default rule for `sudo`.
This change closes the gaps in the eight issues, and the limits page names what stays
open.

## Present behaviour (measured on `2e96b046`)

| Line | Guard and deny `rm` | Allow check gives | Issue |
| -- | -- | -- | -- |
| `make # it's fine⏎rm -rf /` | miss | `None` | 973 |
| `bash -lc 'rm -rf /'`, `sh -c -u 'rm -rf /'`, `bash +c 'rm -rf /'` | miss | `None` | 1005 |
| `env -S 'sh -c "rm -rf /"'` | guard misses, deny matches | `None` | 999 |
| `env -S 'rm⏎-rf /'`, `env -S 'rm\_-rf\_/'` | miss | `None` | 999 |
| `GIT_SSH_COMMAND='sh -c env' git fetch`, `PATH=. ls` | – | `git`, `ls` | 1002 |
| `echo ' & del x & '` on Windows | – | `echo` | 1003 |
| `xargs touch c`, `find . -exec touch c ;`, `git -c core.pager='…' log`, `busybox sh -c 'x'`, `ksh -c 'x'` | – | the first program | 1004 |
| `echo x \| sudo -s` | – | `echo`, `sudo` | 1015 |
| `unset SHLVL; bash -c :`, `bash -c : < /dev/tcp/H/P` | – | all programs | 1015 |

## Goals

- The guard and a deny rule for `rm` match each form of SMA-973, SMA-999 and SMA-1005.
- An allow rule and a `BashTool` allow list refuse each form of SMA-1002, SMA-1003,
  SMA-1004 and SMA-1015.
- A default guard asks before `sudo`, `doas`, `su`, `pkexec` and `run0`.
- **No match is lost.** Each guard match and each deny match of the baseline stays.
- **No allow rule gets wider.** Each line for which the baseline gives `None` still
  gives `None`.
- The work stays linear in the length of the line, for a fixed nesting depth. Three
  comment readings and three readings of an `env -S` value multiply only by a constant at
  each of the four levels.
  The set of followed payloads is shared by the readings of one text, not made new for
  each segment, so equal payloads are followed once.

## Non-goals

- A full shell parser, or commands in a substitution for deny rules.
- `find -exec`, `xargs` and similar programs for deny rules and guards. SMA-1004 is
  about allow rules.
- A rule that matches a path name such as `/usr/bin/rm`. Only the new privilege guard
  and the new refusals read the base name.
- Interpreters and build tools (`python`, `perl`, `node`, `awk`, `make`, `cargo`,
  `npm`, `npx`). They run code by design. An allow rule for one of them allows that
  code. The limits page says so.
- A public option for more accepted variable names.
- `cmd.exe` syntax for deny rules and guards. SMA-1003 asks only for allow rules. The
  limits page says that a deny rule for `del` misses `echo ' & del x & '`.

## Anti-goals

- A second reading that replaces a first reading. A new reading is only added.
- A claim that an allow rule is a sandbox.

## Approaches

1. **Extend the present matcher (chosen by Sven, 2026-12-22).** Deny rules and guards
   get more readings. Allow rules refuse more forms. Core gets no new dependency.
2. **A real shell parser.** It closes more gaps in one step. But it is a large
   dependency for core, it can change each rule result, and it does not read `cmd.exe`
   or `env -S`. Rejected.
3. **Approach 1 in two PRs.** Smaller reviews, but not one delivery. Rejected.

Sven also decided on 2026-12-22: the privilege guard uses `Ask`, and an allow rule
accepts only a safe list of variable names.

## Design

### 1. Comments (SMA-973)

`resolve_into` reads the text in two ways today: continued lines joined with comments
read, and joined with `#` as an ordinary character. Neither removes a comment, so a
quote in a comment opens a string.

Add a third reading: the text with each comment removed. Make it only when a removed
comment has a `'` or a `"`. Another comment cannot change how the next lines are read,
so the present results for lines such as `echo x &>f # quiet` do not change. The
newline that ends the comment stays. `join_continued_lines` already finds the comments with the correct
quote state, so the new reading uses the same state machine and the same definition
of a comment. The commands of all three readings go to the result. Equal texts are
read once.

A `#` that starts no comment, as in `v=${l%% #*}; rm -rf build`, can lose a command in
the third reading only. The first two readings still give it.

Limit that stays: one line with a real comment that holds a quote, and also a false
comment such as `${l%% #*}` before a dangerous command on the same text line. No single
reading is correct for both. The limits page names it. It also names a quote in a
here-document (`cat <<EOF⏎it's⏎EOF⏎rm -rf /`), which still hides the `rm`.

### 2. The value of `env -S` (SMA-999)

We ran GNU `env` 9.7 (Debian) and the macOS `env` with 33 values. Both follow these
rules:

| Input in the value | Result |
| -- | -- |
| space, tab, newline, `\v`, `\f`, `\r` (the real characters) | end of a word |
| `"…"`, `'…'` | quoted text, joined to the text next to it; `""` is an empty word |
| `\_` outside quotes / in double quotes | end of a word / a space |
| `\n`, `\t`, `\v`, `\f`, `\r` (escapes) | that character, inside the word |
| `\#`, `\$`, `\"`, `\'`, `\\` | the character |
| `\c` outside quotes / in double quotes | end of the value / error |
| `#` at the start of a word | end of the value |
| `${NAME}`, also in double quotes | the value of the variable, not split again |
| `$NAME`, `\x`, an open quote, a `\` at the end | error, nothing runs |
| in single quotes | only `\'` and `\\` are escapes |

A `\` before a real space, tab, newline, `\v`, `\f` or `\r`, outside quotes or in double
quotes, is an error in GNU `env`. macOS `env` keeps that character inside the word. The
splitter does the same as macOS `env`.

Add an exact splitter with these rules. It gives owned parts. The old split at spaces
and tabs stays as a second reading, and both add entries. When both give the same parts,
the value is read once, so the present results for simple values do not change. The rule
that gives the arguments to the first `rm`, `tee` and `dd` and to the last entry applies
to each of the two splits separately. For an error, the exact splitter gives the parts
that it has at that point.

- macOS `env` has no long options. It reads a `-` in a short cluster as an option
  letter, the old form of `-i`. So `env --S 'x'`, `env --S'x'`, `env --iS 'x'`,
  `env -i-S 'x'` and `env -v-S 'x'` run the value. We ran each of them. The exact
  reading also reads these forms. `env --uA x` and `env --u A x` run `x`, and the
  present reading finds it. GNU `env` gives an error for `--S`.
- macOS `env` reads `--unset` and its prefixes `--unse`, `--uns` and `--un` as `-u`
  with the joined value `nset`, `nse`, `ns` or `n`. So `env --unset x y` runs `x`. GNU
  `env` takes `x` as the value and runs `y`. The matcher uses both readings, also in a
  `-S` value. `--u` takes the next word in both programs, so it has one reading.
- Ubuntu 26.04 has the `env` of uutils (0.10.0). CI found that it reads a `-S` value in
  another way. It removes a `\` before a newline, also in quotes. A comment ends at the
  newline. A `-S` in a value takes a value and is not split again. `--split-string`
  needs no `=` before a joined value, and `-iS` or `--split` do not split. A `-S` in the
  place of an option value, or after a value with the program, is split. So
  `env -S 'r\⏎m -rf /'` runs `rm` there, and the two splits miss it. A third reading
  makes the words of this `env` and walks over them. It adds its entries only when they
  can differ from the entries of GNU `env`.
- The uutils reading also stops after `MAX_REENTRY_DEPTH` (3) nested splits, as the
  exact reading does. A deeper value is one part. This is a named limit.
- The uutils reading reads an `env` that is the value of an option, as in `-u env`, as a
  program. The words after it are then read as its arguments, and this reading can lose
  the program that uutils runs. For `env -S '-u env -S "a b" "rm" -rf /'` and
  `env -u -S 'env -S "a b" r\⏎m -rf /'` (`⏎` is a newline), uutils runs the program,
  and the names do not have it. This is a named limit.
- `${NAME}` stays as literal text, as `$NAME` does elsewhere in the matcher. So
  `env -S '${P} x'` gives the program `${P}`. This is a named limit.
- A part can now hold a space, for example in `env -S "-S 'rm -rf /'"`. So the comment
  in the walk that says "a part has no space or tab" is not true for the exact
  reading. A nested `-S` value must be split again. Follow at most
  `MAX_REENTRY_DEPTH` levels that need a new split. Below that, the value is one part.
  This is a named limit. The present loop for joined chains such as `-S-S-Srm` stays.
- `last_parts` makes the parts again from the end of the word. That does not work for
  the exact reading. How a reading keeps its parts is left to the builder, if the work
  stays linear.

### 3. The command text of a shell (SMA-1005)

We ran 22 forms in bash 5.3, dash, `sh` and zsh 5.9. The rule:

- The shell reads option words first. An option word starts with `-` or `+`.
- bash also reads its long options with one dash: `-norc`, `-posix`, `-rcfile f`,
  `-init-file f`, and the other names of `bash --help`. Such a word is a long option
  only while no short option word (`-x` or `+x`) came before it. After the first short
  option word, the same word is a cluster. We ran `bash -e -rcfile 'touch c'` and
  `bash -c -posix noglob 'touch c'` in bash 5.3, and both made the file `c`. Only
  bash has this rule. In zsh and ksh, the word is always a cluster: `zsh -rcfile 'echo RAN'`,
  `zsh -restricted 'echo RAN'`, `zsh -rcfile -e 'echo RAN'` and `ksh -rcfile 'echo RAN'`
  each printed `RAN`. So for `bash` and `rbash` the matcher uses only the bash rule. For
  each other name it uses both readings, because `sh` can be bash or dash.
- A `c` in a short cluster, with `-` or with `+`, means "the command text follows".
- Each `o` or `O` in a cluster takes one later word as its value, as in
  `-co noglob 'x'`. `--rcfile`, `--init-file` and the zsh option `--emulate` take the
  next word.
- `--` or a lone `-` ends the options.
- The command text is the first word after the options.

Add a crate-private function that gives the possible command texts of a shell:

1. the first word after the options, with option values skipped;
2. the same, with some option values not skipped, only where a shell can read the
   option in that way: (a) an `O` for a shell other than `bash`, and (b) an `o` that has
   letters after it in its word (zsh reads `-onoglob` as one word). When a line has both
   kinds, give a text for (a), for (b) and for both together;
3. the word after an exact `-c`, and the text joined to `-c`, as today.

Texts 1 and 2 exist only when a short cluster has a `c`. So `bash install.sh` does not
give the program `install.sh`. The name `ksh` is an exception: it has texts 1 and 2 also
without a `c`. We ran `ksh 'echo hi'` and `ksh 'touch c'` in the ksh of macOS (AT&T
93u+). It printed `hi`, and it made the file `c`, because ksh runs an operand that is not
a file as a command. So `ksh install.sh` also gives the program `install.sh`. The condition of text 2 matters: a `BashTool` allow list
of `bash` and `echo` permits `bash -o pipefail -c 'echo x'` and
`bash -O extglob -c 'echo x'` today, and `pipefail` must not become a program there.

Two forms of ksh are named limits, and the matcher misses them. `ksh -T 1 'x'`: `-T` takes
a number as its value. `ksh -fo -o noglob 'x'`: in ksh, an `o` does not take a word that
starts with `-` as its value.

Text 3 keeps each present match. `bash -c'echo x'` is an error in all four shells, but
the result stays. Equal texts are followed once. The matcher follows each text.

- All places that search for the next `-c` word change together: `push_command`,
  `resolve_readings`, `read_parts` and `Walker::add`. A line with many shell words
  must stay linear, so the option scan is not repeated for each shell reading.
- `shell_c_payload` does not change. The allow check uses it, and with a wider result
  `bash -c -e 'touch c'` would go from `None` to `Some`. Its rustdoc gets one sentence:
  a line can have more command texts, and `resolve_all` follows them all.
- The shells for this reading are `bash`, `sh`, `dash`, `zsh`, and new: `ksh`, `mksh`,
  `ash` and `rbash`. Put the new names in a separate list. `shell_c_payload` reads
  `SHELLS`, and that list does not change. So a deny rule for `rm` also matches `ksh -c 'rm x'`.
- The test `each_program_in_a_split_value_is_found` becomes strict. Today it compares a
  shell run with the parser result of the same line without `env`. Then it uses its own
  model of a shell instead: each program that the model finds in the command text must be
  in `command_names` of the `env -S` line.

**The allow check still refuses** each form except an exact `-c` word with the command
text directly after it.

### 4. The privilege guard (SMA-998)

Add a constructor. `destructive_defaults()` does not change:

```rust
impl GuardRule {
    /// The default guard for privilege escalation.
    pub fn privilege_escalation_defaults() -> Vec<GuardRule>;
}
```

It gives one guard with `GuardAction::Ask` and the prompt
"privilege escalation: the command runs sudo, doas, su, pkexec or run0". The guard
has its own reading, which starts from the entries of `command_names`. It matches when
the base name of one entry is one of the five names, with the changes below.
So it matches `sudo -s`, `timeout 5 sudo id`, `bash -lc 'sudo id'` and
`/usr/bin/sudo id`. Names are compared without case, because macOS can run `SUDO`. On
Windows, a base name also has no `\` path and no extension of a program file, so the guard
matches `sudo.exe id`.

This guard has no baseline, so it can read more than the other layers. Without a change
to `command_names`, it also:

- skips each leading `(`, `{`, `!`, `time`, `if`, `then`, `elif`, `else`, `while`,
  `until`, `do` and `exec`, again and again. So it matches `(sudo id)`,
  `if true; then sudo id; fi` and `if ! sudo -n true; then …`;
- follows a shell and a wrapper that is written as a path, as in
  `/bin/bash -c 'sudo id'` and `/usr/bin/env sudo id`;
- ignores the operand of `command -v` and `command -V`, because
  `command -v sudo` only looks for the program;
- reads the text after the descriptor of a `<&`, as in `<&0 sudo id` and `<&-sudo id`,
  because the parser ends a segment at that `&`.

It does not see `sudo` in `$(sudo id)` or in backticks, as for the other guards. It asks
without need for `echo <&0 sudo`, and for a here-document line that starts with `sudo`, for
example when an agent writes an install guide with `cat <<EOF`. It does not read these forms:

- a `case` branch such as `Linux) sudo id`, or a function body `f() { sudo id; }`;
- `exec` with an option, as in `exec -a x sudo id`;
- `exec` or `time` after an assignment, a redirect or a wrapper, as in
  `FOO=1 exec sudo id`;
- `time` with an option or as a path, as in `time -p sudo id` and
  `/usr/bin/time sudo id`;
- a command after `coproc`, `eval`, `builtin`, `xargs` or `find -exec`;
- a command with a `<&` redirect between a shell or a wrapper and its words, as in
  `bash <&0 -c 'sudo id'` and `timeout <&0 5 sudo id`, or with a blank in the word after
  `<&`, as in `<&$(echo 0) sudo id`;
- on Windows, a command after a shell or a wrapper with an extension, as in
  `bash.exe -c 'sudo id'` and `env.exe sudo id`, and a path with `\` without quotes, as in
  `C:\Windows\System32\sudo.exe id`;
- a program with another name, such as `sudoedit`.

Examples are `eval sudo id`, `FOO=1 exec sudo id`, `>f exec sudo id`, `exec -a x sudo id`,
`exec -c sudo id`, `time -- sudo id`, `time -p sudo id`, `coproc sudo id`,
`builtin command sudo id`, `xargs sudo id` and `find . -exec sudo id ;`.

All of these are named limits.

- `RunContext` runs it with the built-in guards, after the destructive set.
- `without_default_guards()` turns off both sets. A host that must run `sudo` without
  a question writes
  `.without_default_guards().with_guard_rules(GuardRule::destructive_defaults())`.
  The rustdoc and the book show this. They also say that `with_guard_rules` replaces the
  list, so a host with its own guards must put both in one `Vec`.
- The denial text "destructive command requires approval" becomes "guarded command
  requires approval", because it is now also used for this guard.
- An approval clears only this guard. `sudo rm -rf /` asks two times: once for each
  guard. This is the present rule for guards.
- `runtime-temporal` uses the same `RunContext`, so its workers get the guard too.

### 5. The allow check

All rules in this section change only `resolve_for_allow`. When one of them hits, the
function gives `None`. The deny rules and guards do not change. Names are compared by
base name. On Windows they are compared without case and without `.exe`, `.cmd`, `.bat`
or `.com`.

**Readings.** Each rule of this section reads every reading that `resolve_all` uses:
the three comment readings, the text with the continued lines joined, and each part that dash reads after an `&>`. We
ran `ls &>f PATH=. ls` in dash and `ls # 'a⏎PATH=. ls # '` in `sh`, and both ran `./ls`.
The rules for `git`, `find` and `fd` read the words of the segment with the empty words,
not `ResolvedCommand::args`, which drops them. A `git`, `find` or `fd` entry whose words
are not known is a hit. So `find . -ex\⏎ec …`, `/dev/t\⏎cp/H/P` and `PA\⏎TH=. ls` are hits.

**"Can make an option"** is a term of the rules below. It applies to the segment (or the
dash part) of the `git`, `find` or `fd` command, not to the whole line. So
`[ -d .git ] && git status` and `git status && ls *.rs` still match a list with both
programs. It is a hit when the segment has one of these: a `$` or a backtick outside
single quotes, also in double quotes; an unquoted `*`, `?` or `[`; an unquoted `{` with
a `,` or `..` later in the same word. A `{x}` with only letters, digits or `-` in it is not
such a `{` when the word has no other `}` after it, counted after the removal of the quote
characters and `\`. So `git log @{u}..HEAD` and `git log HEAD@{1}..HEAD` still match. A later
`}` counts, because bash makes two words from `{a},a}`. So `{x{y}z,-c}` and `x{@{u},-c}`
are hits, and `HEAD@{2}..HEAD@{1}` asks without need. We made each word of up to 7
characters from `{ } , . a @` and from `{ } , . a ' \`, and ran each word that the rule
permits and that has a `{x}` in bash 5, bash 3.2, dash, zsh and ksh. No shell made two
words, except ksh from `\{,}{a}`, which the earlier rule permitted too. We ran
`TZ=-c; CI=core.fsmonitor=../x.sh; git "$TZ" "$CI" status` and
`TZ=-ex; find . "${TZ}ec" …`, and both ran the other program. A `~` and a single
`{0}` are not hits, so `git diff HEAD~1` and `git stash drop stash@{0}` still match.
`git add *.rs` asks, because a file name can start with `-`. Do not use
`has_outer_expansion` for this: it reports `~` and each `{`.

**Words before the program of a wrapper (SMA-1002).** The shell can make another program
from a word between a wrapper and its program. We ran `nice -n {5,x} ls`,
`nice -n * ls` with the files `5` and `x`, `echo '5 x'; nice -n $_ ls` and
`bash -c 'nice -n $1 ls' _ '5 x'`, and each ran `x`. So a segment (or a dash part) is a hit
when such a word can make an option. Only this term applies, and only to these words:

- The words go from the first wrapper to the last possible program. When no program comes
  after the last wrapper, all the words after the first wrapper count. When a program is a
  part of a word, the whole segment counts.
- The program, the words after it, an assignment before the wrapper and a redirect target
  do not count. So `timeout 5 ls *.rs` and `nice ls $x` still match.
- `timeout $T ls` and `timeout "$T" ls` ask.
- zsh and ksh remove the quote characters before they read a `..`, and zsh also removes a
  `\`. We ran `nice -n {5\..6} ls`, and it ran `6`. So the term reads the rest of the word
  after the `{` without `'`, `"` and `\`.
- zsh reads `<5-6>` and `<->` as a glob for file names with numbers, also without
  `extendedglob`. The parser reads two redirects. We ran `nice -n <5-6> x 5 ls`,
  `<6-6> x ls`, `ls<6-6> x` and `<6-6> x`, and each ran the file `6` or `ls6`. So an
  unquoted `<`, optional digits, `-`, optional digits and `>` is a hit in the term. It is
  also a hit in each segment, with or without a wrapper, when it starts before the program
  or touches the end of the program. After the program, as in `ls <5-6> x`, it is not a hit.
- The other glob forms of zsh need no rule. A `(` is an unread form. `nice -n =x ls` and
  `nice -n 5# ls` did not run `x`. `nice -n ^ls ls` ran `x` only with `extendedglob`, which
  is off by default. This is a named limit.

**5a. Variable assignments (SMA-1002).** An assignment word before the program, or in
a segment with no program, is a hit when its name is not on the safe list:

`LANG`, `LC_ALL`, `LC_COLLATE`, `LC_CTYPE`, `LC_MESSAGES`, `LC_MONETARY`,
`LC_NUMERIC`, `LC_TIME`, `TZ`, `NO_COLOR`, `FORCE_COLOR`, `CLICOLOR`,
`CLICOLOR_FORCE`, `COLORTERM`, `CARGO_TERM_COLOR`, `CI`, `RUST_BACKTRACE`, `RUST_LOG`,
`SOURCE_DATE_EPOCH`, `PYTHONUNBUFFERED`, `PYTHONDONTWRITEBYTECODE`.

- A `LANG` or `LC_*` value with a `/` is a hit, because it can name a locale file. A `$`
  or a leading `~` in the value of one of them is a hit too.
- The rule works on the words of a segment, not in `unread_scan`, because that scan does
  not know the position of a word.
- The rule includes an assignment after a wrapper, as in `sudo PATH=. ls`.
- An argument such as `dd if=x`, `make CC=gcc` or `echo a=b` is not an assignment here.
  The present rule for sink names still reads each word.
- The rule applies to each `-c` payload too.
- `NAME+=value` is a hit for each name. bash and zsh read it as an assignment, and we ran
  `PATH+=:. ls9`.
- A blank in the value of a safe name is a hit, because an expansion without quotes splits
  the value. So `RUST_LOG='a b' ls` asks. A `~` at each place of a locale value is a hit,
  because the shell also expands it after a `:`.
- The system can run an assignment word as a program: a word with a quote in its name, as
  `'TZ=/../x' ls`, and a word after a wrapper that reads no assignments, as
  `nice TZ=/../x ls`. We ran both with a directory `TZ=`. Such a word is a hit when it has a
  `/`, `~`, `$`, `*`, `?`, `[` or `{`. The rule does not look at the wrapper, so
  `sudo TZ=Europe/Berlin date` asks. An assignment in the place of the duration of
  `timeout`, as `timeout TZ=UTC ls`, is a hit too.
- The parser reads `<&0 x` as the program `0`. The rules of this section also read the text
  after the descriptor. So `<&0 PATH=. ls` is a hit.
- `FOO=1 make`, `X=1` and `HOME=.; git status` now ask. This also closes the open point
  of SMA-977 that an allow list accepts a line with no program.

**5b. Programs that run a command from their arguments (SMA-1004).** A line with one
of these programs is a hit, so an allow rule for it matches nothing:

- `xargs`, `parallel`, `watch`, `entr`, `script`, `expect`, `flock`, `setsid`,
  `chroot`, `unshare`, `nsenter`, `ionice`, `taskset`, `chrt`, `setarch`, `strace`,
  `ltrace`, `caffeinate`, `systemd-run`, `start-stop-daemon`, `at`, `batch`,
  `crontab`, `ssh`, `gxargs`, `gtimeout`, `gnice`, `genv`, `gnohup`, `gstdbuf`,
  `gchroot`, `gtime`, `sg`, `arch`, `prlimit`, `setpriv`, `numactl`, `tmux`,
  `screen`, `fakeroot`;
- `su`, `pkexec`, `run0`, `runuser`;
- `busybox`, `toybox`, and each shell except `bash`, `sh` and `dash`: `zsh`, `ksh`,
  `mksh`, `ash`, `rbash`, `csh`, `tcsh`, `fish`, `pwsh`, `powershell`.

For three programs, only some arguments are a hit:

- `find` and `gfind`: the segment without quote characters has `-exec` or `-ok` (this
  includes `-execdir` and `-okdir`), or it can make an option. A word that starts with
  `-fprint` or `-fls` is a hit too, because it writes a file, for example `.git/config`.
  `-print`, `-print0`, `-printf` and `-ls` are not hits. So `find . -name '*.rs'` still
  matches a rule for `find`. We did not run `-fprint` or `-fls`, because the `find` of
  macOS does not have them.
- `fd` and `fdfind`: a word `--exec…`, or a short cluster with `x` or `X`, or the segment
  can make an option.
- `git`: fail closed, with a safe list of subcommands. A line is a hit when:
  - a global option is not one of `-C`, `--namespace` (each
    with a value), `-p`, `-P`, `--paginate`, `--no-pager`, `--literal-pathspecs`,
    `--no-optional-locks`, `--version` or `--help`. So `-c`, `--config-env` and
    `--exec-path` are hits, and so are `--git-dir` and `--work-tree`;
  - a word after `git` names a path with a `.git` component, without case, also as the last
    component, such as `.git`, `x/.GIT/hooks` or `.git//x`. A `\` also ends a component. The
    rule reads the word, the text after its first `=` and the text after its last `:`, as in
    `HEAD:.git/x`. `x.git`, `.github`, `.gitignore`, `https://h/r.git` and the message
    `fix the .git/hooks docs` are not hits. A message with `/.git/` at any place is a hit, and
    so is a message that starts with `.git/`;
  - the subcommand is not one of `add`, `am`, `apply`, `blame`, `branch`, `cat-file`,
    `checkout`, `cherry-pick`, `clean`, `clone`, `commit`, `describe`, `diff`, `fetch`,
    `grep`, `init`, `log`, `ls-files`, `ls-remote`, `ls-tree`, `merge`, `merge-base`,
    `mv`, `name-rev`, `pull`, `push`, `rebase`, `reflog`, `remote`, `reset`, `restore`,
    `rev-list`, `rev-parse`, `revert`, `rm`, `shortlog`, `show`, `show-ref`, `stash`,
    `status`, `switch`, `tag` or `worktree`. So `config`, `bisect`, `submodule`,
    `archive`, an alias and an unknown subcommand are hits;
  - a word is a long option whose name, before a `=`, is `--exec`,
    `--config`, `--template`, `--upload-pack`, `--receive-pack`,
    `--open-files-in-pager` or `--output`, or a prefix of one of them with at least one
    letter. Read each word, also after a `--`, because a `--` can be an option value. We ran
    `git ls-remote -o -- --upload-pack=… .`, and it ran the other program;
  - a word is `--separate-git-dir` or a prefix of it from `--sep`, because it puts the hooks
    into a directory with another name. `--se` is a hit too, except when the subcommand is
    `push` or `branch`, where it is `--set-upstream`;
  - `--bare` as a global option, and for `init` and `clone` the options `--bare` and
    `--mirror` and each prefix of them with at least one letter. A bare repository has its
    `config` and its hooks outside `.git`. `--branch` and `git push --mirror` are not hits.
    We ran `git init -q --bare g; git log -1 --format=… > g/config; git -C g ls-remote x`,
    and it ran the other program;
  - a short cluster has an `x` for `rebase`, an `O` for `grep`, or a `c` or `u` for
    `clone`. We ran `git grep -nO…`, `git clone -qu …`, `git clone --upl=…`,
    `git clone --template=…` and `git rebase -fx …`, and each ran the other program;
  - a merge strategy is not `ort`, `recursive`, `resolve`, `octopus`, `ours` or `subtree`,
    or it is missing. For another name, `git` runs the program `git-merge-<name>`, and the
    name can be a path. The strategy is the value of `--strategy`, or of a prefix of it
    from `--st`, for each subcommand. It is also the value of `-s` for `merge`, `rebase`
    and `pull`, also in a short cluster. `--strategy-option` and `--stat` are not hits.
    For `cherry-pick`, `revert`, `commit` and `am`, `-s` is the sign-off. A cluster stops at
    `X` and `S`, and for `merge` also at `m` and `F`, because the rest is their value. So
    `git merge -mfixes x` is not a hit. `git rebase -m` has no value;
  - the segment can make an option.

  A line can also write the configuration or a hook of the repository, and then run it.
  That is the reason for the `--output`, `--git-dir`, `--work-tree` and `.git` rules. We ran
  `git log -1 --format='[core]…fsmonitor="…"' --output=.git/config; git status` and
  `git --work-tree=.git/hooks checkout HEAD -- post-checkout; git checkout b`, and each ran
  the other program. With a directory `git-merge-x` or `git-merge-y`, we ran
  `git cherry-pick --strategy=y/../evil b`, `git rebase -s x/../evil b` and
  `git pull --rebase -s x/../evil . b`, and each ran `./evil`.

  `--git-dir` and `--work-tree` select the work tree, so each of them is a hit in each form.
  We ran `git -C .git --git-dir=. checkout HEAD -- hooks/post-checkout` and
  `cd .git; git --git-dir=../.git checkout HEAD -- hooks/post-checkout`, and each wrote and
  then ran that hook. Without these options, `git -C .git checkout HEAD -- hooks/x`,
  `cd .git; git checkout HEAD -- hooks/x` and `cd .git/hooks; git checkout HEAD -- x` wrote
  no hook, because `git` wants a work tree.

  We ran `git mv post-checkout .git/hooks/post-checkout; git checkout b`: it moved the file
  into `.git/hooks`, gave an error for the index, and ran the hook.

  **Limits.** We close the direct forms only. A repository that is prepared in files or with
  a symbolic link runs programs through a permitted `git` line, for example a bare
  repository in the tree with its own `config` or `hooks`. ksh makes two words from `\{,}{a}`. The rule permits it, and the rule before the `{x}`
  exception permitted it too.

**Output redirects.** For each program, an output redirect (`>`, `>>`, `>|`, `&>`,
`&>>`, `>&file`, `<>`) is a hit when its target has a `.git` component, by the same test.
This applies also in a payload, in a dash part and in a segment with no program. So
`git log > .git/config` and `echo x >> .git/hooks/post-checkout` are hits. We ran
`git log -1 --format='[core]…' > .git/config; git status`, and it ran the other program. An
input redirect, as `cat < .git/HEAD`, is not a hit. A literal `.git` component counts
also when the target has a `$`, a backtick or a glob, as in `> .git/config$x`. The zsh
forms `>!`, `>>!`, `>>&`, `>&!` and `&>!` are a limit of this rule.

**Limit: other redirect targets.** An allow rule does not check other redirect targets. So
`cd .git; git log --format=… > config` and `echo … > Makefile` stay permitted. This is an
older design choice. The general question goes to the user.

**5c. `sudo` without a readable command (SMA-1015, part 1).** A line is a hit when
`sudo` or `doas` is itself a program of the line. This is the case for `sudo -s`,
`sudo -i`, `sudo -s X`, `sudo -e f` and `sudo` alone. The shell of `sudo -s` reads
stdin or a startup file, and it expands `$` again. So an entry `sudo` in a `BashTool`
allow list has no effect any more. `sudo rm x` with an entry `rm` is still permitted by
the allow list. An unknown sudo option also gives the program `sudo`, so
`sudo -h host echo x` is a hit, also when the list has all its words. The new default
guard asks for it before the tool runs, if the default
guards are on.

**5d. The startup file of bash (SMA-1015, part 2).** A line with the program `unset`
is a hit. So is a line whose text, without quote characters, has `/dev/tcp/` or
`/dev/udp/`. `unset` can remove `SHLVL`, and it can also remove a variable that a
program depends on, so it follows rule 5a. `BashTool` clears the environment and by
default gives no `SSH_CLIENT`. A host that adds `SSH_CLIENT` to the environment
allowlist opens this path again. This is a named limit.

More named limits of 5c and 5d: an expansion can make the path, as in
`bash -c 'cat < /dev/tc$p/h/1'` or `/dev/t{c..c}p/`; `sudo <&0 rm x` asks without need;
`sudoedit` and `SUDO` match only an entry with that name; and bash 5.3 from Homebrew can read
`.bashrc` without `unset` when its stdin is a socket or `SSH_CLIENT` is set. The host backend
gives a null stdin.

**5e. `cmd.exe` (SMA-1003).** The Windows backend runs `cmd /C` with
`Command::arg`, which changes each `"` in the line to `\"`. `cmd.exe` then counts the
quotes in a different way from sh. Put the check in an inner function that takes the
platform as a parameter. The public function gives it the platform of the host. So the
tests can check the Windows rules on each host. On Windows, a line is a hit when:

- the text has one of `'`, `"`, `\`, `^`, `%`, `!` or `;`, U+00A0, or a control
  character other than the tab, such as a newline; or
- it has an assignment word, also for a name on the safe list. `cmd.exe` ends a command
  name at `=`, so `CI=1 echo y` runs `CI`, which can be a file `CI.bat`; or
- a program is `cmd`, `start`, `call`, `if`, `for`, `forfiles`, `powershell`, `pwsh`,
  `wmic`, `wsl`, `runas`, `schtasks` or `conhost`.

The `\` is in the list because `cmd.exe` does not read it as an escape. In
`dir C:\& del x`, sh sees one command, and `cmd.exe` runs `del x`.

The `;` is in the list because it separates no commands in `cmd.exe`. The words after it
go to the first program, so `git fetch . ;echo --upload-pack=calc` gives `git` the option.

On Windows, these are also hits:

- a program `set`, `setx` or `path`. Each of them changes a variable, as an assignment
  does, and `path` changes `PATH`. `set PATH=.&& git status` has no assignment word for sh;
- the redirect forms `>|` and `<>`, and a `>&` or `<&` that is not followed by one digit
  and then a blank, an operator (`&`, `|`, `<`, `>`) or the end, in the
  original line. sh reads the word after `>&` as a file or a descriptor. So `2>&1` is
  permitted, and `echo x >& del y` and `>&2del echo` are hits;
- a `,` or a `=` in the word after a `<` or a `>`, in the original line. The word starts
  after the blanks and ends at the next blank or operator. `(` and `)` do not end it,
  because `cmd.exe` reads a `)` as text when no `(` is open. So `>f),del echo` is a hit.
  `cmd.exe` ends a redirect
  target at a delimiter, and the rest is the command, so `>f,del echo` runs `del`.
  `echo x > a,b` and `echo x > a=b` ask without need;
- a `.git` component of 5d or of the `git` rule in another spelling. Each component is
  split at each `:`. Each `.` and blank at the end of a part is removed, and the part is
  compared with `.git` without case. A part that starts with `git~`, without case, is a
  hit too. So `.git./x`, `git~1/x`, `C:.git/x` and `.git::$INDEX_ALLOCATION/x` are hits. `.github`,
  `.gitignore`, `x.git` and `git` are not hits. A branch or a file such as `git~1` asks
  without need.

`cmd.exe` also reads `&>f` as `&` and then `>f`, so `echo x &>f del y` runs `del y`. The
dash readings already give the program `del`.

The rules for `;`, `set`, the redirect forms and targets, the control characters and the
`.git` spellings, and the statements about `cmd.exe` and NTFS in them, come from the documentation of Windows and from reading.
They do not come from a run.

A named limit: `cmd.exe` ends a command name at `,`, and it removes an `@` before
a command. sh does not. So the check gives the one program `@cmd` for `@cmd /c del x`,
`@del` for `@del x`, `@start` for `@start x`, `start,x` for `start,x` and `git,-c,a=b,log`
for `git,-c,a=b,log`. An allow rule compares the exact name, so only a list that has such
a name permits the line. In the same class, `cmd.exe` reads a `/` after a name as the
start of a switch: the check gives `cmd/c` for `cmd/c del x`, `start/b` for `start/b x`
and `if/i` for `if/i x`.

A named limit: NTFS can give a short name with a hash, such as `gi7eba~1` for `.git`. The
`git~` rule does not find such a name.

So on Windows each line with a quote or a `\` asks, for example `git commit -m "x"` and
`type src\a.rs`. `echo ok && dir` and `type src/a.rs` still match. The book and the
upgrade notes say this. A Windows host with a Linux backend also gets the rule, which is
only an extra question. A Linux host with a custom backend that runs `cmd.exe` does not
get the rule. This is a named limit.

We did not run `cmd.exe` for this spec, because no Windows host was available. The
Windows CI job runs a differential test (see "Tests").

## Documentation

- Book page `concepts/permissions-guardrails-hooks.md`: the guard section (new default
  guard and how to turn it off), the paragraph that recommends deny rules for `sudo`,
  the `FOO=1 make` advice, and the limits. Remove the limits that are closed. Add the
  limits that this spec names.
- `crates/paigasus-helikon-runtime-temporal/src/lib.rs` ("byte-for-byte as before", and
  the list of guards) and `docs/book/src/concepts/runtimes.md` ("behaves as before").
  Both texts are not true any more.
- Limits to add: a rule for `git` can run other programs through hooks and the repository
  configuration, which an agent can write. Treat it as a rule for any program;
  `bash -k`, which reads an argument such as `PATH=.` as an assignment; on Windows,
  `cmd.exe` looks for a program in the current directory first; programs with a command option that are not on the list (`tar`, `rsync`,
  `sed`, `awk`, `vim`, `man`, `rg --pre`, `sort --compress-program`,
  `split --filter`); interpreters and build tools; `sh -c '"$@"' _ rm x` for
  deny rules; `${NAME}` in an `env -S` value; the mixed comment case; a `<&` redirect.
  A deny rule and a guard can miss a command on such a line. A deny rule for `rm` and the
  destructive guard miss `<&1 rm -rf /`. The destructive guard also misses `rm -rf <&0 /`,
  but a deny rule for `rm` matches it. This is an old gap.
- Rustdoc of each changed public item, and of `BashToolBuilder::allow_commands`, whose
  text on `sudo -s` is not true any more.
- `crates/paigasus-helikon-tools/README.md`, "Safety". Check the core and facade
  READMEs for the same facts.
- `CHANGELOG.md` of core and tools, under `[Unreleased]`, with upgrade notes. The notes
  say that a headless agent that runs `sudo` is now denied. They also list the common
  lines that a `BashTool` allow list now refuses with no way to approve them:
  `… | xargs grep x`, `FOO=1 make`, `GIT_PAGER=cat git log`, `git config --get …`, and on
  Windows `git diff HEAD^`, `git log --format=%h` and each line with a quote.

## Release

No hand bump of a version. This follows the SMA-971 and SMA-977 precedent: core and
tools are released, and release-plz bumps them and the facade. The new public function
is additive. The behaviour is not: a headless agent that runs `sudo` today is denied
after a patch update. The upgrade notes start with this point.

## Tests

- **Baseline oracle.** For a fixed corpus and for generated lines, each program that
  the baseline matcher gives is still in `command_names`. Each line for which the
  baseline allow check gives `None` still gives `None`. Each guard of
  `destructive_defaults()` that matches in the baseline still matches. The names alone do
  not prove this, because the guards read arguments and redirects. The corpus has `rm`,
  `tee`, `dd of=`, redirects, split values and comments. Record the baseline results in
  a fixture that is made from `2e96b046` before the first code change. The fixture gets
  an `eol=lf` rule in `.gitattributes`.
- **Shell options against real shells.** For generated option orders, run the line
  with a canary payload in each installed shell. When the canary file exists,
  `command_names` has the canary program. Require a minimum number of lines that made a
  canary, so that the test cannot pass without a check.
- **`env -S` against the real `env`.** For generated values, compare the exact splitter
  with the arguments that `env -S` gives to a program that prints them. This is a
  unix-only unit test in the crate, because the splitter is private. Skip a value with
  `${NAME}`, skip a value for which `env` gives an error, and skip the test when `env`
  has no `-S`. When `env` is that of uutils, compare its own splitter.
- **Allow differential test.** Add a seeded line for each row of 5a and 5b that can run a
  canary, and for each line that this spec says "we ran". `Needs` gets a new case for a program that a host can lack, such as `git` or
  `busybox`. Rules 5c and 5d get unit tests only. A test must never start `sudo`: on a
  CI host without a password it would run as root.
- **`cmd.exe` differential test.** A Windows-only test runs lines with `cmd /C` through
  the same spawn form as the host backend. When the canary file exists, the allow check
  gives `None`. The corpus has `&`, `|`, `&&`, `||` and `^` in single quotes, a `\`
  before `&`, and the `CI.bat` line. Each line of the corpus must make the canary, else
  the test fails.
- Unit tests for each table row and each acceptance criterion in the eight issues,
  each with a near form that must still match, for example `find . -name '*.rs'`,
  `git commit -m x`, `git push -u origin x`, `TZ=UTC date`, `make CC=gcc`.
- Tests that now have another result, and that change on purpose:
  - `FOO=1 echo x` and `echo a; FOO=1` in `permission.rs`; the `echo ok; FOO=1` and
    `sudo -s` rows in `exec_backend.rs`; other tests that permit `sudo -s` with an allow
    entry `sudo`; the row `sudo -h a -h bash -c 'echo x'` in `command_match.rs`;
  - `guard_does_not_read_a_quoted_payload_in_a_split_value`, which pins the SMA-999 gap;
  - the counts of the generated split test and of the wrapper oracle. Review each moved
    line, as those tests say, and write the reason in the commit message;
  - on Windows only: tests that expect a match through the public path for a line with a
    quote, a `\` or a newline. They are in `command_match.rs`, `permission.rs` and
    `exec_backend.rs`. Tests of sh behaviour call the inner function with "not Windows".
    Tests of the public path keep these rows for other hosts, and get Windows rows.

  No other expectation of an existing test changes. `test (windows-latest, stable)` is a
  required gate, so check the Windows rows in CI before the review loop starts.
- Guard tests: `Ask` with and without a handler, in `Bypass`, with
  `without_default_guards()`, and in the four copies of the context.
- Linear-time tests: many shell words with many options, many nested `-S` values, and
  many `#`. They compare the times of a short and a long line, because a limit in
  seconds failed on slow CI runners.

## Left to the builder

- The data structure for the parts of a split value.
- The names of private functions, and a split of `command_match.rs` into more modules.
  The file has 2,860 lines. New code goes into new submodules.
- The exact words of the reasons and prompts.
