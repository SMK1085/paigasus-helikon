# Read the command on a line with a `<&` redirect

Issue: SMA-1022. Baseline: `main` at `3137f594`.

## Intent

A `<&` redirect copies or closes a file descriptor. The shell then runs the other words
of the command. The matcher ends the command at the `&`, so it reads the descriptor as
the program. Any command can hide behind `<&1` from a deny rule and from the destructive
guard. This change makes both find the command that the shell runs.

## Present behaviour (measured on `3137f594`)

| Line | Deny rule for `rm` | Destructive guard | Privilege guard, with `sudo id` |
| -- | -- | -- | -- |
| `<&1 rm -rf /`, `<& 1 rm …`, `0<&0 rm …`, `<&$fd rm …`, `<&- rm …` | miss | miss | match |
| `<&-rm -rf /`, `<& -rm -rf /` | miss | miss | match |
| `rm -rf <&0 /` | match | miss | – |
| `tee <&0 /etc/passwd` | – | miss | – |
| `bash <&0 -c 'rm -rf /'`, `timeout <&0 5 rm -rf /` | miss | miss | miss |
| `>&-rm -rf /`, `2>&-rm -rf /`, `>& -rm -rf /` | miss | miss | miss |

We ran each form with `echo` in bash 3.2, bash 5.3, zsh 5.9 and dash. All four run the
command after `<&0`, `<& 0`, `<&$fd` and `<&- `. Only bash runs the command in `<&-echo`,
`<& -echo`, `>&-echo` and `>& -echo`. After `<&` or `>&`, bash skips blanks and reads a `-`
as a full token. zsh and dash do not run the command.

The `>&-` row is not in the issue. It has the same cause in bash, and the same code closes
it. It is also a gap of the **allow** rules today:

| Line | Allow check gives | What bash runs |
| -- | -- | -- |
| `git status; >&-bash<f`, `git status; >& -bash<f` | `git` | `git`, `bash` |
| `>&-reboot` | an empty list | `reboot` |

So an allow rule for `git` allows the first line in every mode. A `BashTool` with an allow
list runs the second line, because its check finds no program that is not on the list.

## Goals

- A deny rule for `rm` and the destructive guard match each line of the table.
- The privilege guard matches `bash <&0 -c 'sudo id'`, `timeout <&0 5 sudo id` and
  `>&-sudo id`.
- `echo x <&0`, `cat <&0` and `echo <&0 rm -rf /` give no new match.
- **No match is lost.** Each name and each guard match of the baseline stays.
- An allow rule for `git` no longer matches `git status; >&-bash<f`, and an allow list
  refuses `>&-reboot`.
- **No `None` becomes `Some`.** Each line for which `resolve_for_allow` gives `None` still
  gives `None`. There is one accepted change for lines that gave an empty list: see
  "Changed results".
- The work stays linear in the length of the line.
- The book, the rustdoc and the changelog no longer name this limit.

## Non-goals

These gaps have another cause. Each one gets a follow-up issue, if Sven agrees:

- **A blank in a substitution in a redirect target**, as in `<&$(echo 0) rm x`. The same
  gap exists without a descriptor: a deny rule for `rm` also misses `<$(echo f) rm x` and
  `>$(echo f) rm x`. A fix belongs in the reading of all redirect targets.
- **A named descriptor of bash**, as in `{fd}<f rm x` and `{fd}<&0 rm x`. The matcher reads
  `{fd}` as the program for each redirect.
- **Windows names**: `bash.exe -c 'sudo id'`, `env.exe sudo id` and an unquoted
  `C:\…\sudo.exe`. They are about names, not about redirects.

The limits page and the rustdoc name the first two, because they apply to deny rules too.

## Approaches

1. **Add a reading with the redirect rewritten (chosen).** `readings` already gives more
   than one text of a line. For a line with a descriptor copy, it also gives a text in
   which `<&1` is `<1`. The splitter and the tokenizer read `<1` correctly today. The other
   readings stay, so no match can be lost. All three consumers get the reading at once.
   Cost: such a line is read twice, and `resolve_all` gives some commands twice.
2. **Correct the splitter.** `split_operators` does not end a command at the `&` of a `<&`.
   This is the cleanest grammar. But the names `0` and `-` go away, so some lines change
   from `None` to `Some` (`<&- ls` is one: the `-` is a refused program). It also changes
   the result of a public function. It breaks two constraints of the issue.
3. **Read the text after the descriptor**, as the privilege guard does now. It finds
   `<&1 rm -rf /`, but not `rm -rf <&0 /` or `bash <&0 -c '…'`, because the first part of the
   command is in another segment. It also matches `echo <&0 rm` without need.

## Design

### The rewritten text

`join_lines` in `command_match.rs` already reads a line once, with the rules for quotes,
escapes, comments and continued lines. It gets a new parameter, `copies`:

- `Copies::Keep`: the behaviour of today.
- `Copies::Rewrite`: outside quotes and comments, each descriptor copy is written as a
  redirect that the parser reads.

The rules of `Rewrite`:

- `<&` becomes `<` and a space, unless another `&` comes next (`<&&`). The space keeps the
  text from becoming another operator: `<&3->f` must not become the zsh glob `<3->`.
- After `<&` or `>&`, blanks and tabs are skipped. A `-` there ends the redirect. A space
  comes after it when the next character is not a blank, a newline, a backtick, one of
  `;&|<>()` or the end.
- After such a `-`, a new word starts. So a `#` there starts a comment, as in bash:
  `>&-# it's`, a newline and `rm -rf /` runs `rm`.
- A continued line between the characters of the redirect changes nothing.
- All other text stays, also `>&1`, `2>&1` and `&>f`. A `-` in quotes or after a `\` is a
  file name.

| Text | Rewritten |
| -- | -- |
| `0<&0 rm x` | `0< 0 rm x` |
| `<&-rm x` | `< - rm x` |
| `<& -rm x` | `<  - rm x` |
| `2>&-rm x` | `2>&- rm x` |

The rewritten text is only for the matcher. The guard layer ignores the target of an input
redirect, so the target `1` or `-` has no effect. The rewrite is in `join_lines` and not in
a pass after it, because the start of a comment depends on it.

### The readings

`readings` makes its list as today. Then it makes the same list with `Copies::Rewrite`, and
adds each text that is not in the list. A line without a `<&` or a `>&` skips this step. The
list has at most six texts.

These consumers use `readings`, and none of them changes:

- `resolve_into`: the deny rules, the destructive guards, `resolve_all`, `command_names`.
- `segment_readings`: the refusals of the allow check. They only get more text to refuse.
- `runs_at` in `privilege.rs`.

A text in quotes, such as a `-c` payload, stays as it is. `resolve_into` reads it later at
the next depth, and then `readings` applies to it. The set of followed payloads is shared
by all readings of a text, so an equal payload is followed once.

### The code that stays

The privilege guard and `segment_readings` keep the reading after the descriptor
(`after_descriptor`). With it, the privilege guard asks for `echo <&0 sudo` without need.
To remove it would lose that match, and the issue forbids that.

### Changed results

- `resolve_all("<&0 ls")` gives `0` and `ls`. Before, it gave `0`. Some commands on such a
  line are there twice, and the rustdoc already permits that.
- An allow rule for `0` no longer matches `<&0 ls`. An allow rule for `ls` still does not
  match it, because of the `0`. So `<&` lines still go to the approval step.
- A `BashTool` allow list needs `0` and `ls` for this line. That is not obvious to a user,
  but the constraints of the issue need it: the name `0` cannot go away.
- **Accepted:** an allow rule for `ls` now matches `>&-ls`. Before, the list of programs was
  empty and the rule did not match. The line runs `ls` and no other program.

## Safety arguments

- **No lost match:** `readings` only adds texts at the end of the list. Deny rules and
  guards match when one entry matches.
- **No `None` becomes `Some`:** each check of `resolve_for_allow` refuses when one entry or
  one segment is a hit. More entries can only give more `None`.
- **Allow rules:** an allow rule needs a match of all entries, and at least one entry. So
  more entries make it narrower, except when the list was empty before.
- **Linear:** each text is made in one pass, and the list is at most twice as long.

## Tests

- `join_lines`: a table of texts and results, with single quotes, double quotes, escapes
  (`\<&1`, `<\&1`, `<&\-x`), `<&"-"x`, `<&&`, `<& -x`, a tab, `>&1`, `2>&-;`, `` `x 2>&-` ``,
  a continued line in the redirect, a comment, and text that is not ASCII.
- `permission.rs`: each line of the table for the deny rule, the destructive guards and
  the privilege guard, also in `bash -c '…'`, after `;`, after `>&-# it's` and a newline, and
  with `&>f` before the command. The lines that must not match are in a second list.
- Allow rules: an `AllowRule` for `git` and `git status; >&-bash<f`, `>&-ls` with a rule for
  `ls`, and a `BashTool` allow list with `>&-reboot` and `<&0 ls`.
- `command_match.rs`: the exact entries for `<&0 ls`, and `None` for lines that gave `None`,
  such as `<&- ls` and `<&0 PATH=. ls`. The test of the segments gets the new segments.
- `privilege.rs`: `bash <&0 -c 'sudo id'` and `timeout <&0 5 sudo id` move from the list of
  limits to the list of matches.
- **A generated comparison in the crate.** It puts `<&0`, `<&-`, `<&-x`, `<& -x`, `>&-x`,
  `2>&-x` and `<&$fd` at each word position of a set of lines. It compares the result with
  and without the rewritten texts: names and guard matches are a superset, `None` stays
  `None`, and an allow rule does not start to match, except when the list was empty.
  The fixture of SMA-1005 must pass and does not change. But it has no `<&` line, so it
  gives no evidence for this change.
- **A differential test** runs the forms with a harmless program in the shells that the
  existing tests use. When a shell runs the program, `command_names` must give it. Each form
  must run in one shell at least, and the forms with a joined `-` must run in bash.
- The linear-time tests get `<&0 `, `<&-x ` and `>&-x ` repeated.

## Documentation

- `permission.rs`: remove the limit from `DenyRule::bash_command` and from
  `GuardRule::privilege_escalation_defaults`. Keep the blank in a substitution, now for each
  redirect.
- `command_match.rs`: `resolve_all`, `readings` and `segment_readings` name the new texts.
  `resolve_for_allow` says that `<&0 x` gives `0` and `x`. `split_operators` says that it
  still ends a command at the `&` of a `<&`, so a caller that uses it with `resolve_command`
  does not get this fix.
- `privilege.rs`: the module text. `allow_rules.rs`: two test comments about `<&0`.
- `permissions-guardrails-hooks.md`: remove the limit in both places, and add the two limits
  of the non-goals.
- `CHANGELOG.md` of the core crate: entries under Fixed, also for the allow gap of `>&-`, and
  upgrade notes for the name `0`. `CHANGELOG.md` of the tools crate: the allow list.
  release-plz makes the version bumps.
- No README names the limit.
