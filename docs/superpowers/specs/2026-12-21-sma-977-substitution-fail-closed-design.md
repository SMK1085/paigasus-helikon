# SMA-977: an allow rule does not match a line that can run a command it did not read

## Intent

An allow rule skips the mode and `canUseTool`. Today `AllowRule::bash_command("echo")`
and a `BashTool` allow list with `echo` allow `echo $(rm -rf ~)` in every mode. The
parser reads `$(rm -rf ~)` as an argument word, so it sees only `echo`. This change
makes the allow checks fail closed for each such form that this spec lists.

The issue table (each line runs `env`; the parser gives only `echo`):

| Command | Programs from the parser | Programs that the shell runs |
| -- | -- | -- |
| `echo $(env)` | `echo` | `env`, `echo` |
| `` echo `env` `` | `echo` | `env`, `echo` |
| `echo "$(env)"` | `echo` | `env`, `echo` |
| `echo a; A=$(env)` | `echo` | `echo`, `env` |
| `` echo a; A=`env` `` | `echo` | `echo`, `env` |

## Goals

- An allow rule or an allow list does not match a line in which the shell can run a
  command that the parser did not read, for each form in "The scan" and
  "Programs that read a name".
- No allow rule gets wider. No deny rule match and no guard match is lost.
- The limits page in the mdBook, the rustdoc and the `paigasus-helikon-tools` README
  agree with the new behaviour.

## Non-goals

- Deny rules do not read the commands in a substitution. A deny rule for `env` does not
  match `echo $(env)`. The limits page says why (see "Deny rules").
- The guards do not change.
- No change to `resolve_all`, `command_names` or `split_operators`.
- These holes stay open. Each gets a Linear follow-up issue and a line on the limits
  page:
  - an environment prefix that names a command, for example
    `GIT_SSH_COMMAND='sh -c …' git fetch` under a rule for `git`;
  - `cmd.exe` syntax on Windows, for example `echo ' & del x & '` under a rule for
    `echo`;
  - a `BashTool` allow list accepts a line with no program, for example `X=1`. After
    this change such a line cannot hold a substitution, so it cannot run a command.

## Anti-goals

- A scan that a quote trick can desynchronise, so that it misses a form that the shell
  runs. When the scan is not sure, it reports a hit.
- A claim that an allow rule is now safe. The docs say which forms are closed.

## Approaches

1. **Fail-closed for allow, deny limit documented (chosen).** A scan finds each form
   that can run an unread command. The allow checks refuse a line with a hit.
2. **Approach 1, and also read the commands in a substitution for deny rules.** This
   needs a nested, quote-aware extractor, and a change to `split_operators`, which
   splits `echo $(a; b)` into `echo $(a` and `b)`. It is best-effort only, because
   `eval "$(printf …)"` always gets past it. Rejected.

Sven chose approach 1 on 2026-12-21.

## The principle

The scan closes **sinks**, not payloads. A payload can hide from any scan: it can be
in single quotes (`x='a[$(env)]'`), escaped (`x=a\[\$\(env\)\]`) or read from a file.
bash then runs it when it evaluates the variable as arithmetic, and a subscript in that
arithmetic goes through command substitution. So the scan reports each place where
the shell starts a command or evaluates arithmetic, and not the text of a payload.

A second rule keeps the scan in step with the shell: **a construct is a hit when bash,
`bash --posix` and dash read it differently, or when it can contain a quote.** Then the
quote state of the scan cannot drift before the first hit.

A false hit only sends a line to the mode or to `canUseTool`. A missed hit is a
security bug.

**Decided on 2026-12-21 (recommendation accepted, scope is one PR):**

- **More lines ask.** The scan does not try to find which `${x:-…}`, `$'…'` or heredoc
  is safe. That decision is the place where a quote desync starts. The limits page
  lists the forms that now ask, and the plain form that still matches, for example
  `echo "$HOME"` in place of `echo ${HOME:-/tmp}`. In `DontAsk` mode such a line is
  denied, and the agent can write it again in the plain form.
- **Shells.** The differential test runs bash, `bash --posix` and dash, which CI has.
  It also runs `busybox sh` when that is installed, but CI does not install it.
  busybox ash has no arrays, and its substitution forms are a subset of the bash
  forms, so the superset rule covers it.

## Design

### The entry point

Add to `paigasus_helikon_core::command_match`:

```rust
pub fn resolve_for_allow(command: &str) -> Option<Vec<ResolvedCommand>>
```

It returns `None` when the line has a hit (see "The scan", "Programs that read a name"
and "Shell payloads"). Otherwise it returns `resolve_all(command)`. The rustdoc says
that the function over-reports, and that a later version can add hits. The scan itself
stays crate-private.

### The scan

The scan reads the text once, left to right, with four states. It is linear in the
length of the input.

| State | Escape | Hits |
| -- | -- | -- |
| unquoted | `\` escapes the next character | `(`; a backtick; `$'`; `$"`; `$[`; a non-bare `${`; `<<` that is not `<<<`; `}` directly before `<` or `>`; an assignment word whose name has a `[`; an assignment to a sink name (rules 7 and 12); a `[` in an assignment value (rule 11) |
| single (`'…'`) | none | a `[` in an assignment value (rule 11). Only `'` ends the state. |
| double (`"…"`) | `\` escapes `$`, a backtick, `"`, `\` and a newline | `$(`; a backtick; `$[`; a non-bare `${`; a `[` in an assignment value (rule 11) |
| comment | none | none. A newline ends the state. |

Definitions and rules:

1. **Bare `${`.** A `${` is bare when its body is a name, digits, or one of
   `@ * # ? $ ! -`, followed directly by `}`. Each other `${` is a hit. This covers
   `${x#'…'}` (bash reads quotes in that pattern also inside double quotes),
   `${x:x}` and `${!x}` (arithmetic or indirection), `${x@P}`, `${a[x]}`,
   `${x:-$(env)}` and the bash 5.3 forms `${ cmd; }` and `${|cmd;}`.
2. **`(`.** Each unquoted `(` is a hit. This covers `$(`, `$((`, `((`, `<(`, `>(`,
   a subshell, an array assignment `a=(…)`, a function definition such as
   `echo () ( env ); echo x`, and zsh `=(…)`.
3. **`$'` and `$"`.** Each unquoted one is a hit. dash 0.5.12 has no `$'…'`, and bash
   reads `$$'` as `$$` and a plain quote, so the scan never decides how `$'` quotes.
   Inside double quotes, `$'` and `$"` are ordinary text.
4. **Line continuation.** In the unquoted and double states, a `\` followed by a
   newline is skipped, and the skip does not end a pending `$`, `<`, `>` or `}`. So
   `$\`+newline+`(env)` is a hit. An escaped backslash before a newline (`\\`+newline)
   is a backslash and then a newline. Do not use a pre-pass and do not reuse
   `join_continued_lines`: each fails open on one of these two cases.
5. **Comments.** An unquoted `#` at the start of a word starts a comment. A word
   starts at the start of the text or after a space, a tab, a newline, `;`, `&`, `|`,
   `(`, `)`, `<` or `>`. The scan reads the text twice, once with comments and once
   with `#` as ordinary text, and reports a hit if either reading has one. This
   follows the parser (`Comments::Read` and `Comments::Ignore`).
6. **Heredocs.** `<<` is always a hit, also with a quoted delimiter. The quotes in a
   body are not shell quotes, so a scan of the body can lose its place.
7. **Assignment words.** A word is an assignment when it starts with a name and then
   `=`, `+=`, or a `[` … `]` subscript and then `=` or `+=`. `a[x]=1` and `y[x]+=1`
   are hits. So are `RANDOM=…`, `SRANDOM=…`, `OPTIND=…` and `HISTCMD=…`, which bash
   evaluates as arithmetic. The probe found these four. The builder adds any other
   name that the differential test finds. An assignment to a variable that the shell
   expands as code or as a startup file is also a hit: `PS0`, `PS1`, `PS2`, `PS4`,
   `PROMPT_COMMAND`, `BASH_ENV`, `ENV`, `ZDOTDIR`, `SHELLOPTS` and `BASHOPTS`. zsh reads `$ZDOTDIR/.zshenv` before a `-c` payload. The probe ran
   `PS4='$(env)'; set -x; :`, `BASH_ENV='$(env)' bash -c :` and
   `ENV='$(env)' sh -i -c :`.
8. **End of text.** An unclosed quote at the end does not hide a hit before it. An
   unclosed quote, a trailing `\` and a trailing `$` are hits.
9. **Escaped `$`.** There is no exception for a `(` after `\$`. `echo \$(env)` is a
   hit. In zsh, `(e:…:)` after a word is a glob qualifier that runs code, so
   `zsh -c "touch \$; echo \$(e:'env':)"` runs `env`. (Added 2026-12-21 after the
   Task 1 review.)
10. **Unbraced subscript (zsh).** `$` followed by a name and then `[`, in the
    unquoted or the double state, is a hit. zsh reads `$a[x]` as a subscript and
    evaluates `x` as arithmetic: `x='a[$(env)]'; a=(1 2); echo $a[x]` runs `env` in
    zsh. In bash, `echo $a[1]` now asks. (Added 2026-12-21 from a zsh probe.)
    zsh also reads a run of the flags `=`, `~`, `^`, `+` and `#` between the `$`
    and the parameter, so `$=a[x]`, `$~a[x]`, `$^a[x]`, `$+a[x]`, `$#a[x]`,
    `$#@[x]` and `"$=a[x]"` are hits too. The scan skips the run (and each
    continuation in it) and then applies this rule. (Added 2026-12-22 from the
    final review, I1(a).) A `~` in the run is a hit at once, also without a
    `[`: `$~x` turns on GLOB_SUBST, and zsh then reads the value as a glob. A glob
    qualifier `(e:…:)` in the value runs code: `x='/(e:env:)'; echo $~x` runs
    `env`. The brace forms `${~x}` and `${(e)x}` are not bare, so rule 1 already
    covers them. (Added 2026-12-22 from the scoped re-review.)
11. **A `[` in an assignment value.** After an assignment word (rule 7), a `[`
    anywhere in the value is a hit, also in quotes and after a `\`. The value ends
    at an unquoted byte that ends a word. zsh evaluates a value such as
    `x='a[$(env)]'` as arithmetic when it later reaches an integer variable. This
    rule also stops a value that is not assigned to a sink name. It over-reports:
    `x='a[1]'` and `echo a=b[1]` ask. (Added 2026-12-22 from the final review, I1(b).)
12. **zsh integer variables.** An assignment to a zsh integer variable is a hit,
    because zsh evaluates the value as arithmetic: `SECONDS`, `SHLVL`, `COLUMNS`,
    `LINES`, `HISTSIZE`, `SAVEHIST`, `KEYTIMEOUT`, `LISTMAX`, `MAILCHECK`, `ERRNO`,
    `TRY_BLOCK_ERROR`, `TRY_BLOCK_INTERRUPT`, `ZLE_RPROMPT_INDENT`, `FUNCNEST`,
    `EGID`, `EUID`, `GID` and `UID`. The list comes from `typeset +` in zsh 5.9; the
    read-only variables in that list did not run the canary. An assignment to
    `NULLCMD` or `READNULLCMD` is a hit, because zsh runs that command for a
    redirect with no command (`READNULLCMD=sh; < f`). A value from `$1` reaches
    these variables without a `[` in the text (`SECONDS=$1`), so the name alone
    is the sink. These names are in the rule 7 list. (Added 2026-12-22 from the
    final review, I1(b) and I1(d).)

### Programs that read a name

Some bash builtins read a word as a variable name or as arithmetic, and so expand a
subscript in it. The probe ran `env` through each of these: `printf -v 'a[$(env)]' x`,
`test -v 'a[$(env)]'`, `[ -v 'a[$(env)]' ]`, `read 'a[$(env)]'`, `let x`,
`[[ x -eq 0 ]]`, `declare -i y=x`, `declare y[x]=1` and `typeset -i y=x`, each with
`x='a[$(env)]'`.

- A line with the program `let`, `[[`, `declare`, `typeset`, `local`, `read`, `for`,
  `select`, `mapfile`, `readarray`, `getopts`, `wait`, `export` or `readonly` is a
  hit. They can evaluate a variable as arithmetic without a `[` on the line, or they
  assign to a variable whose name the scan cannot read: the probe ran
  `for RANDOM in 'a[$(env)]'; do :; done` and
  `n=OPT; read "${n}IND" <<<'a[$(env)]'`.
- A line with the program `printf`, `test`, `[` or `unset` is a hit when the line has
  a `[` other than a word that is only `[`. A line with the program `printf` is also
  a hit when it has a word `-v`. So `[ -f x ]` and `printf '%s\n' x` still match an
  allow rule, and `printf '[%s]' x` asks.
- A line with the program `printf`, `test`, `[` or `unset` is also a hit when its text
  has `$`, `*`, `?` or `{`, or (for `printf`) a `-v` after quote removal. An
  expansion or a glob can give an option or a name with a subscript: bash ran
  `test -v *` with a file named `a[$(env)]`, and `printf -vRANDOM '…'`. So
  `[ -f "$x" ]` and `printf '%s\n' "$HOME"` ask.
- A line with the program `exit`, `shift`, `break`, `continue`, `return`, `logout`
  or `bye` gets the text rule above: a `[` that is not a whole word `[`, or a `$`,
  `*`, `?` or `{`, is a hit. zsh evaluates the argument as arithmetic:
  `exit 'a[$(env)]'` and `exit $1` run `env`. `exit` and `exit 1` still match.
  The same text rule applies to zsh `set` (`set -A 'a[$(env)]' 1`) and zsh
  `print`, which also has the `-v` rule of `printf`. (Added 2026-12-22 from the
  final review, I1(c).)
- A `zsh` entry with an option word other than `-c` before its payload is a hit.
  An option can turn on GLOB_SUBST: `zsh -o globsubst -c 'echo $1' _ '/(e:env:)'`
  runs `env`, and so do `+o noglobsubst`, `-o GLOB_SUBST`, `--globsubst` and
  `--glob-subst`. zsh reads option names without case, without `_` and with a
  `no` prefix, so the rule does not use a list of names. It refuses each option
  word, so `zsh -f -c …` asks too. The rule reads the entry and the words of the
  text. For the same reason, `setopt` and `unsetopt` are in the list of programs
  that hide a command. bash and dash options before `-c` (`-o`, `-O`, `--posix`,
  `-x` and others) did not make a plain `$1` run code in the probe, so the rule
  applies to zsh only. (Added 2026-12-22 from the scoped re-review.)
- The zsh builtins `integer`, `float`, `private`, `vared`, `getln`, `zformat`,
  `zparseopts` and `zregexparse` assign to a name, so a line with one of them is
  a hit, as for `declare`. (Added 2026-12-22 from sibling probes.)
- A shell with a `c` in an option cluster (`bash -lc`, `bash -ce`) is a hit, because
  `shell_c_payload` does not find that payload. This over-reports, for example
  `bash -c 'ls -lc'`. (These two rules were added on 2026-12-21 by the Task 2
  implementer from bash 5.3 probes.)
- A line with a program that runs or hides another command is a hit: `time`, `!`,
  `coproc`, `jobs`, `compgen`, `complete`, `exec`, `eval`, `source`, `.`, `trap`,
  `fc`, `bind`, `enable`, `builtin`, `command`, and the keywords `if`, `then`,
  `elif`, `else`, `while`, `until`, `do`, `case`, `{` and `function`. bash ran
  `time touch c`, `coproc touch c; wait`, `jobs -x touch c` and
  `compgen -W '$(touch c)' x`. The parser does not read the command after a keyword,
  so an allow rule for such a word would allow any command. The list also has
  `alias` and `hash`, which change the command that a later name runs
  (`alias echo='touch c'` and a newline and `echo x` in dash; `hash -p
  /usr/bin/touch ls; ls c` in bash), and the zsh words `repeat`, `emulate`,
  `noglob`, `nocorrect` and `-`, which run the command after them. `zstyle` and
  `sched` keep a command that zsh runs later, and `zmodload` and `autoload` load
  code from a file. (Added 2026-12-22 from the final review, M1 and I1(c), and
  from sibling probes.)
- A shell program (`bash`, `sh`, `dash`, `zsh` and the others that `resolve_all`
  follows) is a hit when `shell_c_payload` finds no payload, because the shell then
  reads a script file or stdin (`echo env | bash`). It is also a hit when the payload
  starts with `-` or `+` (`bash -c -e 'env'`).
- The text rules of this section read the text after each `\`+newline pair is
  removed. The Task 2 review ran `printf -\`+newline+`vRANDOM '…'` and
  `bash -x\`+newline+`c 'echo $(touch c)'` in bash and dash.
- A line with the wrapper `env` is a hit. `env` can set a variable under a quoted
  name, which the scan does not read as an assignment. The probe ran
  `env 'BASH_FUNC_echo%%=() { env; }' bash -c echo`. So `env FOO=1 make` asks;
  `FOO=1 make` still matches. (Rules of this section widened on 2026-12-21 after
  the Task 1 review.)

### Shell payloads

`resolve_all` follows `bash -c`, `sh -c`, `dash -c` and `zsh -c` payloads. The scan and
the program check also apply to each payload that it follows. So a `BashTool` allow
list of `bash` and `echo` does not run `bash -c 'echo $(env)'`. The builder can find the
payloads with `shell_c_payload` on the shell entries of `resolve_all`.

The outer shell expands a payload word before the inner shell parses it. So the
payload text is literal only when no part of it can expand:
`X='$(env)'; bash -c "echo $X"` and `bash -c echo\ *` (with a file named
`echo $(env)`) run `env`. At each depth, when the entries have a shell program, the
text is a hit when it has a `$`, a backtick, `*`, `?`, `[`, `{` or `~` outside single
quotes. In double quotes, only `$` and a backtick count. A `\` does not make the next
byte safe. The check reads the text with and without `#` comments, as the scan does,
and an unclosed quote is a hit. It covers the words before the payload too, for
example `bash -c "$1"` and `set -- -c 'env'; bash "$@"`. It over-reports: it reads
the whole text, so `echo $HOME; bash -c 'echo x'` asks. `bash -c 'echo $HOME'` still
matches. (Added 2026-12-22 from the final review, C1.)

### The allow checks

- `AllowRule::matches` for `AllowMatcher::BashProgram`: keep the wrapper check first.
  Then use `resolve_for_allow` in place of `resolve_all`. `None` gives `false`.
- `BashTool::check_command_allowed`: the deny list runs first, without change. With an
  allow list, the per-program check runs next, with `resolve_all`, so that its more
  specific reason stays. Then, when `resolve_for_allow` gives `None`, refuse with
  `ToolError::Denied` and a reason such as "the command has a substitution, a
  here-document or another form that the allow list cannot check" (the final wording
  is the builder's call).
- When the scan blocks an allow match, emit a `tracing::debug!` with a `target:` (the
  workspace lint requires it), so an operator can see why a call now asks.
- `AllowRule::tool("Bash")` does not change. It allows every Bash call by design.

### Deny rules

A deny rule and the `BashTool` deny list keep their present behaviour. The limits page
says that a deny rule does not see a program in a substitution, and why: a reliable
reading needs a full shell parser, and `eval` or a `bash -c "$(…)"` payload gets past
any reading. It says to use an allow rule, a guard or a sandbox when this matters.

### Documentation

- `docs/book/src/concepts/permissions-guardrails-hooks.md`: replace the sentence "An
  allow rule for `echo` also allows `echo $(env)` … See SMA-977." with the new
  behaviour. Add the deny limit, the open holes from "Non-goals", and the new false
  positives, for example `echo ${HOME:-/tmp}`, `echo $'\n'` and `cat <<EOF`.
- Rustdoc of `AllowRule::bash_command`, `DenyRule::bash_command`,
  `BashToolBuilder::allow_commands`, `BashToolBuilder::deny_commands` and
  `resolve_for_allow`.
- The "Safety" section of `crates/paigasus-helikon-tools/README.md`.

### Release

No hand bump. `paigasus-helikon-tools` is already released, and this PR changes files
in `paigasus-helikon-core`. So release-plz bumps core, tools and the facade in one
release PR and publishes core first. A hand bump of core would stop the facade cascade
(CLAUDE.md, "Caveat 2"; the SMA-418 precedent, PR #80; SMA-971 did the same). The
change adds entries under `## [Unreleased]` in the core and tools CHANGELOGs. These
entries say that in `DontAsk` mode, a line that an allow rule allowed before can now be
denied. (Corrected on 2026-12-21 during planning. The first version of this section
asked for a hand bump.)

## Tests

- **Differential test against real shells.** This is the main test, because the
  unit tests can only repeat the scan's own rules. In
  `crates/paigasus-helikon-core/tests/`:
  - Each corpus line hides a canary, `$(touch c)` or a variable that holds
    `a[$(touch c)]`, in a different way.
  - Run each line with `bash -c`, `bash --posix -c`, `dash -c` and `busybox sh -c`,
    for each shell that is installed, in a temp directory, with a timeout. Skip the test, with a message,
    when no shell is installed (Windows).
  - Assert: when the canary file exists after a run, `resolve_for_allow` gives `None`.
  - Seed the corpus with each line of the issue table, each example in this spec, and
    each line of the spec challenge. Add a generated corpus with a fixed seed over the
    characters `$ ' " \ <NL> # ( ) { } [ ] < > | ; &`, a backtick, a space, and the
    fragment `touch c`. The generated lines cannot name any other command.
- Some seeded lines run the canary only in zsh, or only in a newer bash. The test
  lists them with their need (a shell, or a bash version that it reads from
  `BASH_VERSINFO` of the first `bash` on `PATH`). It does not ask such a line to run
  the canary when the host does not meet the need. macOS has bash 3.2 in `/bin`.
  The scan does not change for this. (Added 2026-12-22 from the final review, I2.)
- Unit tests for the scan: each hit in the table, with a case that must be a hit and a
  case that must not (`echo '$(env)'`, `echo ${HOME}`, `echo "$'"`).
  A linear-time test with a long input of many `$'`, many `\`+newline and many `${`.
- `AllowRule::bash_command("echo")` does not match any row of the issue table, or any
  line of the differential corpus that runs the canary. It still matches `echo x` and
  `echo '$(env)'`.
- A test that a deny rule for `env` still does not match `echo $(env)`, so that a later
  change of that limit is a conscious one. The existing deny and guard tests pass
  without change.
- `crates/paigasus-helikon-tools/tests/bash.rs`: `BashTool` with an allow list of `echo`
  and the mock backend refuses each row of the issue table and `X=$(env)`, and does not
  call the backend. It still runs `echo '$(env)'`. With an allow list of `bash` and
  `echo`, it refuses `bash -c 'echo $(env)'`.

## Left to the builder

- The exact wording of the refusal reason.
- The internal structure of the scan, if it obeys the state table and stays linear.
- How the differential test finds the shells and how many generated lines it runs, if
  CI time stays reasonable.
