//! Pure, dependency-free shell-command tokenizer used by the permission layer
//! to match Bash sub-commands. Models Claude Code's pragmatic Bash matcher —
//! not a full POSIX shell grammar. See the crate's permissions concept page for
//! the enumerated coverage and known bypasses.
//!
//! The deny rules and the guards also read the commands of each `$(…)`,
//! backtick, `<(…)` and `>(…)` that a shell runs, at each position. The allow
//! check does not use this reading.

use std::borrow::Cow;
use std::collections::HashSet;

mod allow_rules;
mod cmd_exe;
mod command_position;
mod exact_value;
#[cfg(test)]
mod linear_time;
mod privilege;
mod redirect_rewrite;
#[cfg(test)]
mod rewrite_compare;
mod shell_options;
mod split_value;
mod substitutions;
mod unread_scan;
mod uutils_env;
mod wrapper_options;
mod wrapper_walk;

pub(crate) use cmd_exe::Platform;
use command_position::{only_finds_a_program, OpenCases, OpenItems};
pub(crate) use privilege::runs_privilege_escalation;
#[cfg(test)]
pub(crate) use redirect_rewrite::HIDING;
use redirect_rewrite::{rewrite, Meaning};
use shell_options::{ShellTexts, TextPlace};
use wrapper_walk::{Names, Split, SplitValues, Walk};

/// How `join_continued_lines` reads a `#`.
#[derive(Clone, Copy, PartialEq)]
enum Comments {
    /// A `#` at the start of a word starts a comment.
    Read,
    /// A `#` is an ordinary character.
    Ignore,
    /// As `Read`, and each comment is removed up to its newline.
    Remove,
}

/// Remove each line continuation (a backslash and a newline) as the shells do.
///
/// It borrows the input when there is nothing to remove. Single quotes keep a
/// continuation. In a comment, only the backslash goes, so that the newline
/// still ends the comment. With [`Comments::Remove`], the whole comment goes and
/// its newline stays. The time is linear in the length of the input.
fn join_continued_lines(command: &str, comments: Comments) -> Cow<'_, str> {
    join_lines(command, comments).0
}

/// Like [`join_continued_lines`]. Also gives `true` when a removed comment has a
/// `'` or a `"`.
fn join_lines(command: &str, comments: Comments) -> (Cow<'_, str>, bool) {
    let bytes = command.as_bytes();
    let n = bytes.len();
    let mut out: Option<String> = None;
    let mut copied = 0; // bytes before this index are already in `out`
    let mut i = 0;
    let (mut in_single, mut in_double, mut in_comment) = (false, false, false);
    let mut word_start = true;
    let mut comment_start = 0; // the `#` of the comment that is open
    let mut removed_quote = false;

    // Drop `bytes[from..to]` from the result.
    let remove = |out: &mut Option<String>, copied: &mut usize, from: usize, to: usize| {
        out.get_or_insert_with(String::new)
            .push_str(&command[*copied..from]);
        *copied = to;
    };
    // Drop the comment `command[from..to]` and record a quote in it.
    let mut remove_comment =
        |out: &mut Option<String>, copied: &mut usize, from: usize, to: usize| {
            removed_quote |= command[from..to].contains(['\'', '"']);
            remove(out, copied, from, to);
        };

    while i < n {
        let c = bytes[i];
        if in_single {
            in_single = c != b'\'';
            i += 1;
            continue;
        }
        if c == b'\\' && i + 1 < n {
            let next = bytes[i + 1];
            if next == b'\n' {
                if in_comment {
                    if comments == Comments::Remove {
                        remove_comment(&mut out, &mut copied, comment_start, i + 1);
                    } else {
                        remove(&mut out, &mut copied, i, i + 1);
                    }
                    in_comment = false;
                    word_start = true;
                    i += 2;
                } else {
                    remove(&mut out, &mut copied, i, i + 2);
                    i += 2;
                }
            } else {
                word_start = false;
                i += 2;
            }
            continue;
        }
        if in_comment {
            if c == b'\n' {
                if comments == Comments::Remove {
                    remove_comment(&mut out, &mut copied, comment_start, i);
                }
                in_comment = false;
                word_start = true;
            }
            i += 1;
            continue;
        }
        if in_double {
            in_double = c != b'"';
            word_start = false;
            i += 1;
            continue;
        }
        match c {
            b'\'' => {
                in_single = true;
                word_start = false;
            }
            b'"' => {
                in_double = true;
                word_start = false;
            }
            b'#' if word_start && comments != Comments::Ignore => {
                in_comment = true;
                comment_start = i;
            }
            b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' => {
                word_start = true;
            }
            _ => word_start = false,
        }
        i += 1;
    }
    if in_comment && comments == Comments::Remove {
        remove_comment(&mut out, &mut copied, comment_start, n);
    }
    let joined = match out {
        Some(mut joined) => {
            joined.push_str(&command[copied..]);
            Cow::Owned(joined)
        }
        None => Cow::Borrowed(command),
    };
    (joined, removed_quote)
}

/// Split a compound command on shell control operators (`&&`, `||`, `;`, `|`,
/// `|&`, `&`, newlines), quote- and redirection-aware. The `|` or `&` of a
/// redirection (`>|file`, `2>&1`, `>&2`, `&>file`) is never treated as a control
/// operator, and operators inside `'…'` / `"…"` are ignored. Empty segments are
/// dropped.
///
/// There is one exception: the `&` of a `<&` ends a command. So `<&0 rm x` gives
/// `<` and `0 rm x`, and [`resolve_command`] gives the program `0` for the second
/// part. [`resolve_all`] and [`command_names`] also read the line in another form,
/// and they give `rm` too. A caller that uses this function with
/// [`resolve_command`] does not get that reading.
///
/// It does not join continued lines, because it returns parts of its input.
/// [`resolve_command`] and [`resolve_all`] join them first.
pub fn split_operators(command: &str) -> Vec<&str> {
    split_on(command, AmpRedirect::Redirect)
}

/// How `split_on` reads an unquoted `&` directly before a `>`.
#[derive(Clone, Copy, PartialEq)]
enum AmpRedirect {
    /// `&>` is a redirect, as in bash and zsh.
    Redirect,
    /// `&` is an operator and the next segment starts at the `>`, as in dash.
    Operator,
}

/// The loop of [`split_operators`].
fn split_on(command: &str, amp: AmpRedirect) -> Vec<&str> {
    let bytes = command.as_bytes();
    let n = bytes.len();
    let mut segments = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let (mut in_single, mut in_double) = (false, false);
    // The index after the last unquoted, unescaped `>`. A `|` or `&` there
    // belongs to the redirect (`>|`, `>&`).
    let mut after_gt: Option<usize> = None;

    while i < n {
        let c = bytes[i];
        if in_single {
            if c == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if c == b'\\' && i + 1 < n {
                i += 2; // skip the escaped char (e.g. \")
                continue;
            }
            if c == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'"' => {
                in_double = true;
                i += 1;
            }
            b'\\' => {
                i += 2;
            }
            b'>' => {
                i += 1;
                after_gt = Some(i);
            }
            b'\n' | b';' => {
                push_segment(command, start, i, &mut segments);
                i += 1;
                start = i;
            }
            b'&' => {
                if i + 1 < n && bytes[i + 1] == b'&' {
                    push_segment(command, start, i, &mut segments);
                    i += 2;
                    start = i;
                } else if after_gt == Some(i)
                    || (amp == AmpRedirect::Redirect && i + 1 < n && bytes[i + 1] == b'>')
                {
                    i += 1; // part of a redirection (>&, &>)
                } else {
                    push_segment(command, start, i, &mut segments);
                    i += 1;
                    start = i;
                }
            }
            b'|' if after_gt == Some(i) => {
                i += 1; // part of a redirection (>|)
            }
            b'|' => {
                let span = if i + 1 < n && (bytes[i + 1] == b'|' || bytes[i + 1] == b'&') {
                    2
                } else {
                    1
                };
                push_segment(command, start, i, &mut segments);
                i += span;
                start = i;
            }
            _ => {
                i += 1;
            }
        }
    }
    push_segment(command, start, n, &mut segments);
    segments
}

fn push_segment<'a>(s: &'a str, start: usize, end: usize, out: &mut Vec<&'a str>) {
    let seg = s[start..end].trim(); // end is always <= s.len()
    if !seg.is_empty() {
        out.push(seg);
    }
}

/// A parsed redirection (only the kinds the guard layer cares about).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedirectOp {
    /// `>` / `N>` / `&>` / `>|` — truncating write to a path. `>&file` is also
    /// a write when the word after `>&` is not a descriptor.
    Out,
    /// `>>` / `N>>` / `&>>` / `>>|` — appending write to a path.
    Append,
    /// `>&` / `N>&M` — file-descriptor duplication (no path target). The word
    /// after `>&` is a descriptor: digits, `-`, or digits and `-`.
    FdDup,
}

/// One redirection of a sub-command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    /// The redirection kind.
    pub op: RedirectOp,
    /// The (unquoted) target. Empty for `FdDup`. The target ends at the first
    /// whitespace, `<` or `>`, at an `&` before a `>`, and at a `)` or backtick
    /// that closes a substitution or subshell opened before the redirect. One
    /// exception: the second entry of a redirection is not a parsed target. See
    /// [`ResolvedCommand::redirects`].
    pub target: String,
}

/// A single sub-command after wrapper-stripping and quote removal.
///
/// After a wrapper, one segment can give more than one `ResolvedCommand`: one
/// for each possible program. Some of them have no arguments and no redirects,
/// also when the segment has them. See [`resolve_all`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCommand {
    /// The effective program token (unquoted/unescaped, wrappers removed). If
    /// only wrappers remain, it is the last wrapper. A wrapper can also be the
    /// program of an extra entry. This happens after an unknown option, as
    /// `sudo` in `sudo --x rm`. It also happens after an action option, such
    /// as `sudo -e`, `sudo -R`, `sudo -s` or `sudo -i`. It also happens for a
    /// wrapper in an `env -S` value, as `sudo` in `env -S 'sudo rm x'`.
    pub program: String,
    /// Remaining argument tokens (unquoted), redirections excluded. It can be
    /// empty when the command has arguments. See [`resolve_all`].
    pub args: Vec<String>,
    /// Parsed redirections. One redirection can give two entries when text is
    /// joined to a closing `)` or backtick. The second entry is the word without
    /// its trailing closers. It is a conservative candidate for the guard, not a parsed target.
    pub redirects: Vec<Redirect>,
}

/// Maximum `bash -c` / `sh -c` re-entry depth the matcher follows. It is also the
/// maximum number of nested `env -S` values that need a new split with the quotes
/// and escapes of `env`.
pub const MAX_REENTRY_DEPTH: usize = 3;

const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash"];

/// If `cmd` invokes a known shell with a `-c <string>` argument, return the
/// inner command string for re-parsing. A line can have more command texts, as in
/// `bash -lc 'x'`, and [`resolve_all`] follows them all.
pub fn shell_c_payload(cmd: &ResolvedCommand) -> Option<&str> {
    if !SHELLS.contains(&cmd.program.as_str()) {
        return None;
    }
    c_payload(&cmd.args)
}

/// The text of the first `-c` word in `args`, the arguments of a shell.
fn c_payload(args: &[String]) -> Option<&str> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "-c" {
            return it.next().map(String::as_str);
        }
        if let Some(rest) = a.strip_prefix("-c") {
            if !rest.is_empty() {
                return Some(rest);
            }
        }
    }
    None
}

/// Split a compound command and resolve every sub-command, following
/// `bash -c` / `sh -c` re-entry up to [`MAX_REENTRY_DEPTH`]. For a deny check,
/// use [`command_names`], which also gives the removed wrappers.
///
/// The followed shells are `bash`, `sh`, `zsh`, `dash`, `ksh`, `mksh`, `ash` and
/// `rbash`. The command text of a shell is the first word after its options, when
/// a short option word has a `c`, as in `bash -lc 'x'`, `sh -c -u 'x'` or
/// `bash +c 'x'`. The shells do not read all option values in the same way, so a
/// line can have more than one possible command text. The function follows each
/// of them. `ksh` can run its first operand as a command, also without a `c`, so
/// `ksh 'x'` has a command text too.
///
/// The text after `&>file` is also read as a command, because dash has no `&>`
/// and runs that text. So `ls &>file dir` gives the programs `ls` and `dir`. A
/// command can appear more than once, because some text is read in two ways.
///
/// Some redirects, assignments and substitutions hide the command after them. For
/// a line with such a form, the function also reads a text with the form written
/// in a simple way, and it adds the entries of that text. So `<&0 ls` gives `0`
/// and `ls`, and `X=$(echo a b) ls` gives `a` and `ls`. A line can have more
/// than one such text, because bash and zsh read `>! f x` and `>&-f x`
/// differently. In an added text, `_` is in the place of a substitution. So `_`
/// can be a program, as for `$(echo) x`, and most lines with a substitution give
/// their commands twice. The function also reads such a text when the substitution
/// has a here-document or a `case` pattern, as in `X=$(cat <<E … E) ls`.
///
/// A segment can start with a shell keyword such as `if`, with `!`, `{`, `(`,
/// `$(` or a backtick, with a `case` pattern or with a function head. Then it
/// also gives the entries of the command after these words. So `if rm x` gives
/// `if` and `rm`, `(rm x)` gives `(rm` and `rm`, and `f() { rm x; }` gives `f()`,
/// `rm` and `}`. The function can thus read a segment more than once.
///
/// The function also reads the text of each `$(…)`, backtick, `<(…)` and `>(…)`
/// that a shell runs, at each position: in an argument, an assignment, double
/// quotes, a `${x:-…}`, a `$((…))` or a here-document without a quoted delimiter. So
/// `echo $(rm x)` and `X="$(rm x)"` give `rm`. First come the entries of all
/// readings of a text, as above. Then come the entries of its substitutions, the
/// outer one before the ones in it. A command text of a shell gives the same two
/// parts, at the place of that shell. In a substitution, a segment such as
/// `command -v x` gives no entry here, because it only looks for a program.
///
/// A substitution in single quotes, in a comment or in a here-document with a quoted
/// delimiter is only text, so it is not read. The function also does not read
/// `${ rm x; }` of bash 5.3, `=(rm x)` of zsh, the text of `eval` and `trap`, the
/// output of a substitution, and the lines of a here-document for a shell in a
/// substitution in double quotes, as in `"$(bash <<E … E)"`. The function is not a
/// full shell parser, so it can also give a command that does not run, as the `rm` of
/// `${x:-$(rm y)}` when `x` has a value.
///
/// After a wrapper, a word can be an option value or the program. Then the
/// segment gives one entry for each possible program, in source order. So
/// `sudo -h host rm x` gives `sudo`, `host` and `rm`.
///
/// The parts of an `env -S` value are the next words of `env`. So a wrapper or a
/// nested `-S` in a value also gives entries. For example, `env -S 'sudo rm x'`
/// gives `env`, `sudo` and `rm`.
///
/// The function splits an `env -S` value in two ways: at spaces and tabs only,
/// and with the quotes and escapes that `env` reads. When the parts differ, both
/// splits give entries. So `env -S 'sh -c "rm x"'` gives `sh` and `rm`. In the
/// second split, a nested `-S` value is split again, at most
/// [`MAX_REENTRY_DEPTH`] times. A `${NAME}` in a value stays as text.
///
/// The `env` of uutils, as in Ubuntu 26.04, reads a `-S` value in another way: it
/// removes a `\` before a newline, it ends a comment at the newline, and it does
/// not split a nested `-S` value. When the words that it makes can differ, the
/// segment gives the entries of these words too, after its other entries. The
/// next paragraph applies to them separately.
///
/// Only some entries have the arguments and the redirects. There are three
/// groups of entries: the entries whose program is a full word, the entries
/// whose program is a part of a word, as in a split `-S` value or a joined
/// option value, and the entries that only the second split of a `-S` value
/// gives. In each group, the first `rm`, the first `tee` and the first `dd` have
/// them. The entry that [`resolve_command`] gives, the last entry of the third
/// group and the last entry of the other two groups have them too. Each other
/// shell entry has, at most, its first `-c` word and the value of it. All other
/// entries have no arguments and no redirects, also when the command has them.
/// When a segment is read more than once, this applies to each reading
/// separately.
pub fn resolve_all(command: &str) -> Vec<ResolvedCommand> {
    resolve_all_for_guard(command)
        .into_iter()
        .filter_map(GuardCommand::into_public)
        .collect()
}

/// Resolve every sub-command for an allow check, as [`resolve_all`] does. Give
/// `None` when the line can run a command that the parser did not read.
///
/// The parser does not read the commands in a substitution, a here-document,
/// arithmetic, or a variable name with a subscript. Some programs, such as
/// `read`, `declare` and `printf -v`, read a word as a variable name. Some
/// programs and keywords run or hide another command, such as `time`, `eval`,
/// `exec`, `builtin`, `command`, `if`, `while` and `{`. The `env` wrapper can
/// set a function under a quoted name. zsh also evaluates the value of its
/// integer variables, such as `SECONDS`, and the argument of `exit` or `shift`
/// as arithmetic. When the line has one of these forms,
/// or when a shell `-c` payload has one, the function gives `None`.
///
/// It gives `None` for a line that sets a variable, as in `PATH=. ls` or `X=1`,
/// because a variable can change the program that runs. Only some names are
/// safe: `LANG`, most `LC_*` names, `TZ`, `CI`, `RUST_LOG`, `RUST_BACKTRACE`
/// and some names for colors and for Python output. An argument such as `CC=gcc`
/// in `make CC=gcc` sets no variable of the shell. Some assignments to a safe name
/// also give `None`:
///
/// - `NAME+=value`;
/// - a value with a blank, as in `RUST_LOG='a b' ls`;
/// - a locale value (`LANG`, `LC_*`) with a `/`, `$` or `~`;
/// - a word after a wrapper, or a word with a quote in its name, when it has a
///   `/`, `~`, `$`, `*`, `?`, `[` or `{`. The system can run such a word as a
///   program. So `sudo TZ=Europe/Berlin date` gives `None`, and
///   `TZ=Europe/Berlin date` does not;
/// - a word in the place of the duration of `timeout`, as in `timeout TZ=UTC ls`.
///
/// The function also gives `None` when the shell can expand a word between a
/// wrapper and its program, because the expansion can give another program. For
/// example, `nice -n {5,x} ls` runs `x`. This applies to a `$` or a backtick
/// outside single quotes, a glob without quotes, and a `{` without quotes with a
/// `,` or a `..` after it in the same word. Quotes around the `,` or the `..` do
/// not change this, so `nice -n {'a,b'} ls` gives `None`. A `{x}`, as in
/// `@{u}..`, is no brace when the word has no other `}` after it. So
/// `timeout "$T" ls` gives `None`, and `timeout 5 ls *.rs` does not. It also
/// gives `None` for a `<5-6>` or `<->` before the end of the program, because
/// zsh reads it as a glob, as in `<5-6> x ls`.
///
/// It gives `None` for a program that runs a command from its arguments, such as
/// `xargs`, `watch`, `ssh`, `su`, `busybox`, or a shell other than `bash`, `sh`
/// and `dash`. For three programs, only some lines give `None`:
///
/// - `find`: a word with `-exec` or `-ok`, or a `-fprint…` or `-fls` word;
/// - `fd`: a `--exec…` word, or a short option with `x` or `X`;
/// - `git`: a global option or a subcommand that is not on a list, such as `-c`,
///   `config` or an alias, an option that names a program, such as
///   `--upload-pack` or `git rebase -x`, a merge strategy that `git` does not
///   have, `--output`, `--git-dir`, `--work-tree`, `--separate-git-dir`, `--bare`,
///   `init` or `clone` with `--mirror`, and a word that names a path with a
///   `.git` component.
///
/// For these three, a segment from which the shell can make an option, such as
/// `git add *.rs` or `find . $x`, also gives `None`.
///
/// An output redirect into a path with a `.git` component gives `None` too, for
/// each program. The function checks no other redirect target.
///
/// It gives `None` when `sudo` or `doas` is itself a program of the line, as in
/// `sudo -s`, `sudo -i`, `sudo -e f` or `sudo` alone, because there is no
/// command that the check can read. As a wrapper, as in `sudo rm x`, it is not
/// such a program.
///
/// It also gives `None` for a line with the program `unset`, and for a line
/// whose text, without quote characters, has `/dev/tcp/` or `/dev/udp/`. Each of
/// them can make `bash -c` read a startup file.
///
/// The function also gives `None` for a shell (`bash`, `sh`, `dash` or `zsh`)
/// that has no `-c` payload, because the shell then reads a script file or
/// stdin. The same is true for a shell with a script word, a `--` word or an
/// `-i` option before the `-c` word. A shell or one of the words above,
/// written as a path such as `/bin/bash`, also gives `None`.
///
/// It gives `None` when a payload starts with `-` or `+`, when a `c` is in an
/// option cluster such as `-lc`, and when shell `-c` payloads are nested
/// deeper than [`MAX_REENTRY_DEPTH`]. It also gives `None` for a line with a
/// shell when the line has a glob, a brace or a `~` outside quotes, or a `$`
/// or a backtick outside single quotes. The outer shell expands these before
/// the inner shell reads the payload, so the payload text is not the text
/// that runs. For example, `X='$(env)'; bash -c "echo $X"` gives `None`, and
/// `bash -c "echo *"` does not. The text checks read the text also with each
/// line continuation (`\` and then a newline) removed.
///
/// Each line with a `zsh` gives `None`, also through a wrapper such as `sudo`.
/// zsh reads `$ZDOTDIR/.zshenv` (by default `$HOME/.zshenv`) before its
/// payload, also when it is not interactive. The parser does not read that
/// file, so an earlier command can write code into it.
///
/// On Windows, the backend runs `cmd /C`, and `cmd.exe` reads a line in another
/// way than sh. So on Windows the function also gives `None`:
///
/// - for a line with `'`, `"`, `\`, `^`, `%`, `!` or `;`, with U+00A0, or with
///   a control character other than the tab, such as a newline. For example,
///   `git commit -m "x"` and `type src\a.rs` give `None`;
/// - for a line with an assignment word, also for a safe name, as in
///   `CI=1 echo y`, because `cmd.exe` ends a command name at `=`;
/// - for the programs `cmd`, `start`, `call`, `if`, `for`, `forfiles`,
///   `powershell`, `pwsh`, `wmic`, `wsl`, `runas`, `schtasks` and `conhost`;
/// - for the programs `set`, `setx` and `path`, which change a variable;
/// - for a line with `>|` or `<>`, or with a `>&` or `<&` that is not followed
///   by one digit and then a blank, `&`, `|`, `<`, `>` or the end. `2>&1` is
///   permitted;
/// - for a redirect target with a `,` or a `=`, as in `>f,del x`;
/// - for a `.git` component in another spelling, in a redirect or in a word of
///   `git`, such as `.git./x`, `git~1/x` or `.git::$INDEX_ALLOCATION/x`.
///
/// On Windows, the function compares a program name without its path, without
/// case and without `.exe`, `.cmd`, `.bat` or `.com`. So `Git.exe -c a=b log`
/// gives `None`. It also gives `None` for a shell or a wrapper that is written
/// in such another way, such as `bash.exe` or `NICE`. The rules use the platform
/// for which the crate is compiled, not the platform of a custom backend.
///
/// # Limits
///
/// The function is not a sandbox. These lines give `Some`, or another result
/// that a caller does not expect:
///
/// - `git` runs hooks and reads the repository configuration. A repository that
///   somebody prepared in files or with a symbolic link can run a program
///   through a permitted `git` line. Treat a rule for `git` as a rule for any
///   program.
/// - ksh makes two words from `\{,}{a}`, and the `git` rule permits it.
/// - Other programs run a command from an option, such as `tar`, `rsync`,
///   `sed`, `awk`, `vim`, `man`, `rg --pre`, `sort --compress-program` and
///   `split --filter`. Interpreters and build tools run code by design.
/// - `bash -k` reads an argument as an assignment, as in
///   `bash -k -c 'ls PATH=.'`.
/// - The check of `/dev/tcp/` does not find a path that an expansion makes, as
///   in `bash -c 'cat < /dev/tc$p/h/1'` or `/dev/t{c..c}p/`.
/// - bash 5.3 from Homebrew can read `.bashrc` without `unset`, when its stdin
///   is a socket or `SSH_CLIENT` is set. `BashTool` gives a null stdin and a
///   clean environment with its host backend.
/// - `sudo <&0 rm x` gives `None` without need.
/// - `<&0 x` gives the programs `0` and `x`, and the shell runs only `x`. `>! f x`
///   gives `f` and `x`, because zsh runs `x` and bash runs `f`. `<&1 >&-f x`
///   gives `1`, `f` and `x`, because bash runs `f` and zsh runs `x`. A caller
///   must permit each name.
/// - `sudoedit` and `SUDO` are other names, so only a rule with that exact name
///   matches them.
/// - On Windows, `cmd.exe` looks for a program in the current directory first.
///   It ends a command name at `,` or `/` and it removes an `@`. So the function
///   gives the program `@cmd`, `start,x` or `cmd/c`, and only a rule with that
///   exact name matches. NTFS can give `.git` a short name with a hash, such as
///   `gi7eba~1`, which the function does not find.
///
/// The Windows rules come from documentation and reading. The Windows CI job
/// runs a small set of lines with `cmd.exe`.
///
/// The function over-reports by design: it can give `None` for a line that
/// runs no other command. A later version can report more forms. An allow
/// check must treat `None` as "no match". For a deny check, use
/// [`command_names`].
pub fn resolve_for_allow(command: &str) -> Option<Vec<ResolvedCommand>> {
    resolve_for_allow_on(command, Platform::HOST)
}

/// The check of [`resolve_for_allow`] for a backend of `platform`.
pub(crate) fn resolve_for_allow_on(
    command: &str,
    platform: Platform,
) -> Option<Vec<ResolvedCommand>> {
    // The full line is read once. Each payload is a part of it.
    if cmd_exe::reads_the_text_in_another_way(command, platform) {
        return None;
    }
    resolve_for_allow_at(command, 0, platform)
}

/// Programs that can read a word as a variable name or as arithmetic without a
/// `[` in the text. Each line with one of them is a hit.
const NAME_READERS: &[&str] = &[
    "let",
    "[[",
    "declare",
    "typeset",
    "local",
    "read",
    "for",
    "select",
    "mapfile",
    "readarray",
    "getopts",
    "wait",
    "export",
    "readonly",
    // zsh builtins that assign to a name.
    "integer",
    "float",
    "private",
    "vared",
    "getln",
    "zformat",
    "zparseopts",
    "zregexparse",
];

/// Programs and keywords that run or hide another command. For the allow check,
/// each line with one of them is a hit. The list is checked against the wrappers
/// too, because `command` is a wrapper. The deny rules read the command after
/// the shell keywords, but not after the others, such as `eval`.
///
/// `alias` and `hash` change the command that a later name runs. The zsh
/// words `repeat`, `emulate`, `noglob`, `nocorrect` and `-` run the command
/// after them. `zstyle -e` and `sched` keep a command that zsh runs later.
/// `zmodload` and `autoload` load code from a file. `setopt` and `unsetopt`
/// can turn on GLOB_SUBST, and then a later expansion runs a glob qualifier.
const COMMAND_HIDERS: &[&str] = &[
    "time",
    "!",
    "coproc",
    "jobs",
    "compgen",
    "complete",
    "exec",
    "eval",
    "source",
    ".",
    "trap",
    "fc",
    "bind",
    "enable",
    "builtin",
    "command",
    "if",
    "then",
    "elif",
    "else",
    "while",
    "until",
    "do",
    "case",
    "{",
    "function",
    "env",
    "alias",
    "hash",
    "repeat",
    "emulate",
    "noglob",
    "nocorrect",
    "-",
    "zstyle",
    "zmodload",
    "autoload",
    "sched",
    "setopt",
    "unsetopt",
];

/// Programs that read a variable name with a subscript only when the name has
/// a `[`. zsh `set -A` and `print -v` assign to a name. See
/// [`subscript_reader_hit`].
const SUBSCRIPT_READERS: &[&str] = &["printf", "print", "test", "[", "unset", "set"];

/// zsh builtins that evaluate their argument as arithmetic. The text check of
/// [`subscript_reader_hit`] applies to them too, because a `[` in the text or
/// an expansion can give a subscript.
const ARITHMETIC_READERS: &[&str] = &[
    "exit", "shift", "break", "continue", "return", "logout", "bye",
];

/// The programs that take `-v NAME`: `printf` in bash and zsh, `print` in zsh.
fn takes_v_name(program: &str) -> bool {
    matches!(program, "printf" | "print")
}

/// The check of [`resolve_for_allow`] for `text` at shell `-c` nesting `depth`.
fn resolve_for_allow_at(
    text: &str,
    depth: usize,
    platform: Platform,
) -> Option<Vec<ResolvedCommand>> {
    if depth > MAX_REENTRY_DEPTH
        || unread_scan::has_unread_form(text)
        || allow_rules::refuses(text, platform)
    {
        return None;
    }
    // The text rules read the text both as it is and with each line
    // continuation removed. bash removes a continuation before it splits words.
    let joined = text.replace("\\\n", "");
    let texts = [text, joined.as_str()];
    // As `resolve_all`, without the commands after a keyword or an opener. The
    // other rules refuse those lines, and more entries would refuse more.
    let cmds: Vec<ResolvedCommand> = resolve_texts(text, Texts::Segments)
        .into_iter()
        .filter_map(GuardCommand::into_public)
        .collect();
    // Each text rule reads the whole text, so it runs once for the line, not
    // once for each entry. A shell entry can keep only its `-c` word and
    // value, so the script check also reads the words of the text. The outer
    // shell expands a payload word before the inner shell parses it, so a
    // line with a shell must have no expansion outside single quotes.
    if cmds.iter().any(|c| SHELLS.contains(&c.program.as_str()))
        && (unread_scan::has_outer_expansion(text)
            || texts.iter().any(|t| {
                text_shell_reads_a_file_first(t)
                    || has_c_option_cluster(t)
                    || text_zsh_has_an_option(t)
            }))
    {
        return None;
    }
    // The result of `subscript_reader_hit` for `printf` and `print` (index 1)
    // and for the other programs (index 0).
    let mut subscript_hit: [Option<bool>; 2] = [None; 2];
    for cmd in &cmds {
        let program = cmd.program.as_str();
        let name = platform.program(program);
        let name = name.as_ref();
        if NAME_READERS.contains(&name) {
            return None;
        }
        if SUBSCRIPT_READERS.contains(&name) || ARITHMETIC_READERS.contains(&name) {
            let slot = &mut subscript_hit[usize::from(takes_v_name(name))];
            if *slot.get_or_insert_with(|| texts.iter().any(|t| subscript_reader_hit(name, t))) {
                return None;
            }
        }
        // zsh reads a startup file before its payload. See below.
        if program == "zsh" {
            return None;
        }
        if SHELLS.contains(&program) {
            // No payload: the shell reads a script file or stdin. A payload
            // that starts with `-` or `+` is an option, and the real payload
            // comes later.
            match shell_c_payload(cmd) {
                None => return None,
                Some(p) if p.starts_with(['-', '+']) => return None,
                Some(_) => {}
            }
            if shell_reads_a_file_first(&cmd.args)
                || (program == "zsh" && zsh_has_an_option(cmd.args.iter().map(String::as_str)))
            {
                return None;
            }
        }
    }
    if parsed_names(text)
        .iter()
        .any(|n| cmd_exe::hides_a_command(n, platform))
    {
        return None;
    }
    // `resolve_all` follows payloads only to `MAX_REENTRY_DEPTH`, so check each
    // payload again with its own depth. A payload can appear more than once.
    // [`allow_rules::refuses`] also follows each payload, with the same
    // platform. So for the platform, each of the two is a second check for the
    // other, and a test can only find the loss of both.
    let mut checked = HashSet::new();
    for payload in cmds.iter().filter_map(shell_c_payload) {
        if checked.insert(payload) {
            resolve_for_allow_at(payload, depth + 1, platform)?;
        }
    }
    Some(cmds)
}

/// Shell options whose value is the next word.
const SHELL_VALUE_OPTIONS: &[&str] = &["-O", "+O", "-o", "+o", "--rcfile", "--init-file"];

/// Whether a shell can read a file before its `-c` payload.
///
/// The shell reads a word that is not an option, before the `-c` word, as a
/// script file. A `--` word or a lone `-` word ends the options. A `-` option
/// cluster with `i` makes the shell interactive, and then it reads an rc file.
/// A `--login` word or a cluster with `l` makes a login shell, and then it
/// reads a profile file. Each of these is a hit. The value words of the options in `SHELL_VALUE_OPTIONS` are skipped.
fn shell_reads_a_file_first(args: &[String]) -> bool {
    let mut it = args.iter().map(String::as_str);
    while let Some(w) = it.next() {
        if w.starts_with("-c") {
            return false;
        }
        if w == "--" || w == "-" {
            return true;
        }
        if SHELL_VALUE_OPTIONS.contains(&w) {
            it.next();
            continue;
        }
        if w == "--login" || w == "--interactive" {
            return true;
        }
        if w.starts_with("--") || w.starts_with('+') {
            continue;
        }
        if w.starts_with('-') {
            if w.contains(['i', 'l']) {
                return true;
            }
            continue;
        }
        return true;
    }
    true
}

/// Whether a shell word in `text` has a script word before its `-c` word.
///
/// This check does not use the resolved entries, because an entry can keep
/// only its `-c` word and value. For each whitespace word whose basename (with
/// quote characters removed) is a shell, the check reads the next words, as
/// `shell_reads_a_file_first` does. It stops at the first `-` option cluster
/// with a `c`. A word that is not an option, a `--` word, a lone `-` word, a
/// `--login` word or a `-` option cluster with `i` or `l` before that cluster
/// is a hit. The check over-reports, for
/// example for `echo bash is -c fun`.
fn text_shell_reads_a_file_first(text: &str) -> bool {
    let words: Vec<String> = text
        .split_ascii_whitespace()
        .map(without_quote_chars)
        .collect();
    // A scan from word `k` ends at word `end` (the `-c` word) or at the end of
    // the words. A word before `end` that an earlier scan read, as an option or
    // as an option value, would start a scan in the same state as the earlier
    // scan has at the next word. That scan cannot give a hit, so the check
    // skips it. This keeps the work linear.
    let mut skip_until = 0;
    for (k, word) in words.iter().enumerate() {
        if k < skip_until {
            continue;
        }
        let base = word.rsplit('/').next().unwrap_or(word);
        if !SHELLS.contains(&base) {
            continue;
        }
        let mut it = words[k + 1..].iter().map(String::as_str).enumerate();
        skip_until = words.len();
        while let Some((i, w)) = it.next() {
            if w == "--" || w == "-" || w == "--login" || w == "--interactive" {
                return true;
            }
            if SHELL_VALUE_OPTIONS.contains(&w) {
                it.next();
                continue;
            }
            if w.starts_with("--") || w.starts_with('+') {
                continue;
            }
            if let Some(cluster) = w.strip_prefix('-') {
                if cluster.contains(['i', 'l']) {
                    return true;
                }
                if cluster.contains('c') {
                    skip_until = k + 1 + i;
                    break;
                }
                continue;
            }
            return true;
        }
    }
    false
}

/// Whether a line with a program of [`SUBSCRIPT_READERS`] or
/// [`ARITHMETIC_READERS`] can give that program a variable name with a
/// subscript, or arithmetic with a subscript.
///
/// The text gives a hit when it has a `[` other than a word that is only `[`.
/// A `$`, a glob (`*`, `?`) or a brace (`{`) can make a name with a `[` that is
/// not in the text, so each of them is a hit too. For `printf` and `print`, a
/// `-v` in the text without quotes and backslashes is a hit. bash reads
/// `-vNAME` as `-v NAME`, and the format can make a `[` from `\x5b`.
fn subscript_reader_hit(program: &str, text: &str) -> bool {
    if text
        .split_ascii_whitespace()
        .any(|w| w != "[" && w.contains('['))
    {
        return true;
    }
    if text.contains(['$', '*', '?', '{']) {
        return true;
    }
    takes_v_name(program) && without_quote_chars(text).contains("-v")
}

/// Whether a zsh has an option word other than `-c` before its payload.
///
/// `words` are the words after the `zsh` word. An option can turn on
/// GLOB_SUBST, as in `-o globsubst`, `+o noglobsubst` or `--glob-subst`. zsh
/// reads option names without case, without `_` and with a `no` prefix, so the
/// check does not use a list of names. It refuses each option word. Only the
/// first word decides: an option other than `-c` is a hit. A first word that
/// is not an option is a script word, which `shell_reads_a_file_first`
/// refuses.
fn zsh_has_an_option<'a>(mut words: impl Iterator<Item = &'a str>) -> bool {
    words
        .next()
        .is_some_and(|w| w != "-c" && w.starts_with(['-', '+']))
}

/// Whether a `zsh` word in `text` has an option word other than `-c` before
/// its payload. See `zsh_has_an_option`. The check reads the whitespace words
/// of the text, with quote characters removed, because a shell entry can keep
/// only its `-c` word and value.
fn text_zsh_has_an_option(text: &str) -> bool {
    let words: Vec<String> = text
        .split_ascii_whitespace()
        .map(without_quote_chars)
        .collect();
    words.iter().enumerate().any(|(k, word)| {
        word.rsplit('/').next() == Some("zsh")
            && zsh_has_an_option(words[k + 1..].iter().map(String::as_str))
    })
}

/// Whether `text` has an option word other than `-c` that has a `c`, such as
/// `-lc` or `-ce`. A shell reads a `c` in a cluster as `-c`, but
/// `shell_c_payload` does not find the payload. A word that starts with `--`
/// is not an option cluster.
fn has_c_option_cluster(text: &str) -> bool {
    text.split_ascii_whitespace().any(|w| {
        let w = without_quote_chars(w);
        w.starts_with('-') && !w.starts_with("--") && w != "-c" && w.contains('c')
    })
}

/// `text` without the characters `'`, `"` and `\`.
fn without_quote_chars(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect()
}

/// A resolved command with the argument candidates for the guard.
///
/// An empty `command.program` means that the segment has redirects but no
/// command word, as in `>/etc/passwd`. A real program is never empty, because
/// an empty word is never a program.
pub(crate) struct GuardCommand {
    pub(crate) command: ResolvedCommand,
    /// One entry for each entry of `command.args`, in the same order. The last
    /// item is the argument without its trailing closers. A closer is a `)` with
    /// no opener in the argument, or a backtick that closes a substitution. An
    /// earlier item is the text before the first closer, which can start a
    /// longer path. The list is empty when the argument has only closers.
    pub(crate) arg_candidates: Vec<Vec<String>>,
    /// The word that the enclosing substitution or subshell closes, up to that
    /// closer. It is usually an argument, but it can come before the program.
    /// See [`text_before_enclosing_closer`].
    pub(crate) enclosed_arg: Option<String>,
    /// The wrappers that the parser removed before the program, in source order.
    pub(crate) wrappers: Vec<String>,
    /// For [`command_names`] only: the [`Word::closer_at`] of the program, when
    /// that closer also closes an opener of the line. `None` when the program is
    /// a part of a word. A wrapper needs no such field, because it is equal to
    /// an entry of [`WRAPPERS`] and so has no closer.
    program_closer_at: Option<usize>,
    /// More argument candidates for the guards only, in the form of
    /// `arg_candidates`. They are not in `command.args`. The first `rm`, `tee`
    /// or `dd` reading of a segment gets the parts of each later split value
    /// that gives the same program. The readings of the exact split of a value
    /// have their own first reading. See [`resolve_readings`].
    pub(crate) extra_candidates: Vec<Vec<String>>,
    /// The possible command texts of a shell after its options. They are not in
    /// `command.args`, because the allow check reads those. The text of an exact
    /// `-c` word comes from [`shell_c_payload`]. Shells of one segment can share
    /// a text, and then only the first of them has it.
    shell_texts: Vec<String>,
    /// The index of the program in the words of the segment without the redirect
    /// targets, as in [`SegmentReading::words`]. `None` when the program is a part
    /// of a word, or when there is no program. Only the allow check reads it, so a
    /// wrapper that only [`Names::Base`] finds, for example in a path, has `None`.
    word: Option<usize>,
}

/// One segment, or one dash part, of one reading of the text.
struct SegmentReading<'t> {
    /// The source text.
    text: &'t str,
    /// The words without quotes. Empty words stay. Redirect targets are not there.
    words: Vec<String>,
    /// The assignment words before the program, also after a wrapper. For an
    /// assignment in an `env -S` value, it is the word that holds the value.
    assignments: Vec<String>,
    /// The items of `assignments` that the system can run as a program: a word
    /// with a quote or a `\` before its value, and each word after a wrapper,
    /// because only `env` and `sudo` read an assignment.
    program_like: Vec<String>,
    /// The source text of each word from the first wrapper to the last program.
    /// The two are not in the list, and redirect targets are not there. When no
    /// program comes after the last wrapper, the list has all the words after the
    /// first wrapper. When a program is a part of a word, the only item is the
    /// text of the segment.
    wrapper_words: Vec<&'t str>,
    /// The end of the last program in `text`. It is the end of `text` in the cases
    /// where `wrapper_words` has all the words, and when there is no program.
    program_end: usize,
    entries: Vec<GuardCommand>,
}

/// The program names that a deny rule must check: for each sub-command, the
/// wrappers that the parser removed and then the program. It contains every
/// program of [`resolve_all`], and it can contain a name more than once. Each
/// removed wrapper comes before the first program after it. A removed wrapper
/// with no program after it comes only as a program. Use it for deny checks
/// only. For an allow check, use [`resolve_for_allow`].
///
/// The list also has the programs after a keyword, an opener, a `case` pattern
/// or a function head, and the programs of each substitution, as [`resolve_all`]
/// describes. So `X=$(git rev-parse HEAD)` gives `git`. The names of the
/// substitutions of a text come after all other names of that text. The limits of
/// [`resolve_all`] apply here too. The list can also have names that
/// [`resolve_all`] does not have. A command without arguments can touch the
/// closer, as in `(reboot)`, `$(env)` and `(cd x; reboot)`. Then the list also
/// has the name without the closer, here `reboot` or `env`. In
/// `X=$(which docker)`, `docker)` is an argument of `which`, so the list does not
/// have `docker`. It also does not have `docker` for the `case` pattern
/// `docker)`, or when the closer does not end a subshell or a substitution, as
/// in `[[ $x =~ ^(git|docker)$ ]]` and `cp !(git|docker) x`.
pub fn command_names(command: &str) -> Vec<String> {
    let mut names = Vec::new();
    for mut g in resolve_all_for_guard(command) {
        names.append(&mut g.wrappers);
        let ends_at_closer = g.program_closer_at.is_some();
        if let Some(command) = g.into_public() {
            let before = ends_at_closer
                .then(|| before_closer(&command.program))
                .flatten()
                .map(str::to_owned);
            names.push(command.program);
            names.extend(before);
        }
    }
    names
}

/// The text before the first `)` or backtick of `name`, when it is not empty. A
/// command without arguments can touch the closer, as in `(reboot)`.
fn before_closer(name: &str) -> Option<&str> {
    let end = name.find([')', '`'])?;
    (end > 0).then(|| &name[..end])
}

/// Set [`Word::closer_at`]. `words` must include the redirect targets, because
/// they can have an opener, as in `$(f x)`. One pass, so the work is linear.
fn mark_names_that_end_at_a_closer(words: &mut [Word]) {
    let mut depth = 0usize;
    let mut in_ticks = false;
    for word in words {
        let closer = word.text.find([')', '`']);
        let is_open = depth > 0 || in_ticks;
        word.closer_at = closer
            .filter(|_| !is_open)
            .and_then(|c| word.marks.iter().position(|&m| m == c))
            .map(|k| word.mark_offsets[k]);
        for &mark in &word.marks {
            match word.text.as_bytes()[mark] {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                _ => in_ticks = !in_ticks,
            }
        }
    }
}

/// The names of [`command_names`] without the texts before a closer. The allow
/// check uses these, because more names there would refuse more lines.
fn parsed_names(command: &str) -> Vec<String> {
    let mut names = Vec::new();
    for mut g in resolve_texts(command, Texts::Segments) {
        names.append(&mut g.wrappers);
        names.extend(g.into_public().map(|c| c.program));
    }
    names
}

impl GuardCommand {
    /// True when the segment has a command word.
    fn has_program(&self) -> bool {
        !self.command.program.is_empty()
    }

    /// The argument candidates that the guards read: the candidates of
    /// `command.args`, then `extra_candidates`.
    pub(crate) fn guard_candidates(&self) -> impl Iterator<Item = &Vec<String>> {
        self.arg_candidates.iter().chain(&self.extra_candidates)
    }

    /// The public result. `None` for a segment without a program.
    fn into_public(self) -> Option<ResolvedCommand> {
        self.has_program().then_some(self.command)
    }
}

/// Like [`resolve_all`]. Also gives the argument candidates for each command.
pub(crate) fn resolve_all_for_guard(command: &str) -> Vec<GuardCommand> {
    resolve_texts(command, Texts::Commands)
}

/// The texts of a line that are read as commands.
#[derive(Clone, Copy, PartialEq)]
enum Texts {
    /// Each segment, for the allow check.
    Segments,
    /// Each segment, the commands after a keyword, an opener, a `case` pattern
    /// or a function head in it, and the text of each substitution, for all other
    /// readers.
    Commands,
}

fn resolve_texts(command: &str, texts: Texts) -> Vec<GuardCommand> {
    #[cfg(test)]
    let texts = if command_position::is_off() {
        Texts::Segments
    } else {
        texts
    };
    let mut out = Vec::new();
    resolve_into(command, 0, texts, &mut out);
    out
}

/// The texts that [`resolve_into`] reads for `command`. Equal texts are there
/// once.
///
/// The comment rule is a guess, so there is more than one reading. The first
/// text reads comments, and the second reads `#` as an ordinary character. The
/// third text has no comments. It is there only when a removed comment has a
/// quote, because only then can a comment change how the next lines are read.
///
/// The same texts of the rewritten line come after them. See
/// [`redirect_rewrite::rewrite`]. They are only added, so no reading of the source
/// line is lost.
///
/// The shells read two forms differently. In zsh, the `!` of `>! f` is a part of
/// the operator, and in bash it is the file. In zsh, the `-ls` of `>&-ls` is the
/// file, and in bash the `-` ends the redirect.
///
/// The first rewritten texts remove the `!` and end the redirect at the `-`. When
/// they remove a `!`, the texts with each `!` in its place come after them. When
/// they put a space after a `-`, the texts with each such word whole come last.
/// One shell runs the line, so one choice for the full line is sufficient. The
/// list has at most twelve texts.
fn readings(command: &str) -> Vec<Cow<'_, str>> {
    let mut texts = Vec::new();
    add_texts(&mut texts, |comments| Some(join_lines(command, comments)));
    #[cfg(test)]
    if REWRITTEN.get() == RewrittenTexts::None {
        return texts;
    }
    let mut removed_bang = false;
    let mut split_dash_word = false;
    add_texts(&mut texts, |comments| {
        let rewritten = rewrite(command, comments, Meaning::BangOperatorDashCloses);
        removed_bang |= rewritten.removed_bang;
        split_dash_word |= rewritten.split_dash_word;
        join_rewritten(rewritten.text, comments)
    });
    if removed_bang {
        add_texts(&mut texts, |comments| {
            let rewritten = rewrite(command, comments, Meaning::BangIsFile);
            join_rewritten(rewritten.text, comments)
        });
    }
    #[cfg(test)]
    if REWRITTEN.get() == RewrittenTexts::NoDashWord {
        return texts;
    }
    if split_dash_word {
        add_texts(&mut texts, |comments| {
            let rewritten = rewrite(command, comments, Meaning::DashWordIsFile);
            join_rewritten(rewritten.text, comments)
        });
    }
    texts
}

/// Add the text of each comment mode to `texts`, when it is not there. `text_of`
/// gives the text, and `true` when a removed comment has a quote. It gives `None`
/// for a mode without a text.
fn add_texts<'a>(
    texts: &mut Vec<Cow<'a, str>>,
    mut text_of: impl FnMut(Comments) -> Option<(Cow<'a, str>, bool)>,
) {
    for comments in [Comments::Read, Comments::Ignore, Comments::Remove] {
        let Some((text, removed_quote)) = text_of(comments) else {
            continue;
        };
        if (comments != Comments::Remove || removed_quote) && !texts.contains(&text) {
            texts.push(text);
        }
    }
}

/// [`join_lines`] of `text`, which [`rewrite`] gave. `None` when the rewrite changed
/// nothing.
fn join_rewritten(text: Cow<'_, str>, comments: Comments) -> Option<(Cow<'static, str>, bool)> {
    let Cow::Owned(rewritten) = text else {
        return None;
    };
    let (joined, removed_quote) = join_lines(&rewritten, comments);
    let joined = match joined {
        Cow::Owned(joined) => Some(joined),
        Cow::Borrowed(_) => None,
    };
    Some((Cow::Owned(joined.unwrap_or(rewritten)), removed_quote))
}

/// The rewritten texts that [`readings`] gives in a test.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq)]
enum RewrittenTexts {
    All,
    /// No text of [`Meaning::DashWordIsFile`].
    NoDashWord,
    None,
}

#[cfg(test)]
thread_local! {
    static REWRITTEN: std::cell::Cell<RewrittenTexts> =
        const { std::cell::Cell::new(RewrittenTexts::All) };
}

/// The result of `run`. In `run`, on this thread, [`readings`] gives no rewritten
/// text.
#[cfg(test)]
pub(crate) fn without_rewrite<T>(run: impl FnOnce() -> T) -> T {
    with_rewritten(RewrittenTexts::None, run)
}

/// The result of `run`. In `run`, on this thread, [`readings`] gives the texts of
/// the baseline, which has no text of [`Meaning::DashWordIsFile`].
#[cfg(test)]
pub(crate) fn without_dash_word<T>(run: impl FnOnce() -> T) -> T {
    with_rewritten(RewrittenTexts::NoDashWord, run)
}

#[cfg(test)]
fn with_rewritten<T>(texts: RewrittenTexts, run: impl FnOnce() -> T) -> T {
    /// Puts the old value back, also after a panic.
    struct Restore(RewrittenTexts);
    impl Drop for Restore {
        fn drop(&mut self) {
            REWRITTEN.set(self.0);
        }
    }
    let _restore = Restore(REWRITTEN.replace(texts));
    run()
}

/// Give `visit` each segment and each dash part of each reading of `command`.
/// The parts of a segment with an `&>` come after the segment. The command texts
/// of a shell are not read here.
///
/// [`split_operators`] ends a segment at the `&` of a `<&`, so the next segment
/// starts with the descriptor, as `0 ls` in `<&0 ls`. The shell runs the words
/// after the descriptor, so they are one more segment. The rewritten texts of
/// [`readings`] give these words too. The segment stays, because without it a
/// refusal of the allow check can go away.
fn segment_readings(command: &str, visit: &mut dyn FnMut(&SegmentReading<'_>)) {
    for text in readings(command) {
        let mut after_copied_input = false;
        for segment in split_operators(&text) {
            let after = after_copied_input
                .then(|| after_descriptor(segment))
                .filter(|rest| !rest.is_empty());
            for segment in std::iter::once(segment).chain(after) {
                visit(&segment_reading(segment));
                if segment.contains("&>") {
                    for (_, part) in dash_texts(segment) {
                        visit(&segment_reading(part));
                    }
                }
            }
            after_copied_input = segment.ends_with('<');
        }
    }
}

/// `segment` without its first word. For the segment after the `&` of a `<&`,
/// that word is the descriptor.
fn after_descriptor(segment: &str) -> &str {
    segment[read_word_marked(segment, 0).end..].trim_start()
}

fn segment_reading(text: &str) -> SegmentReading<'_> {
    let read = read_segment(text, Names::Exact);
    let before = read.words[..read.first]
        .iter()
        .filter(|w| !w.text.is_empty());
    let after = read.assignments.iter().map(|&i| &read.words[i]);
    // The shell reads an assignment only when its name and its `=` have no
    // quotes. Then the source text starts with them.
    let has_quoted_name = |w: &&Word| {
        let name = w.text.split_inclusive('=').next().unwrap_or_default();
        !text[w.start..].starts_with(name)
    };
    let program_like = before.clone().filter(has_quoted_name).chain(after.clone());
    let texts = |w: &Word| w.text.clone();
    let (wrapper_words, program_end) = before_program(text, &read);
    SegmentReading {
        text,
        assignments: before.clone().chain(after.clone()).map(texts).collect(),
        program_like: program_like.map(texts).collect(),
        words: read.words.iter().map(texts).collect(),
        wrapper_words,
        program_end,
        entries: read.entries,
    }
}

/// The [`SegmentReading::wrapper_words`] and the [`SegmentReading::program_end`]
/// of `text`. `read` is the reading of `text`.
fn before_program<'t>(text: &'t str, read: &SegmentParts) -> (Vec<&'t str>, usize) {
    let Some(first) = read.words.get(read.first) else {
        return (Vec::new(), text.len());
    };
    let programs: Option<Vec<usize>> = read.entries.iter().map(|e| e.word).collect();
    let Some(last) = programs.and_then(|p| p.into_iter().max()) else {
        return (vec![text], text.len());
    };
    if !is_wrapper(&first.text) {
        return (Vec::new(), read.words[last].end);
    }
    let (count, program_end) = if is_wrapper(&read.words[last].text) {
        (read.words.len(), text.len())
    } else {
        (last, read.words[last].end)
    };
    let words = read.words[read.first + 1..count].iter();
    (words.map(|w| &text[w.start..w.end]).collect(), program_end)
}

fn resolve_into(command: &str, depth: usize, texts: Texts, out: &mut Vec<GuardCommand>) {
    // The `bash -c` texts that this call followed. Many readings and many
    // segments can give the same text.
    let mut followed = HashSet::new();
    let read = readings(command);
    for text in &read {
        resolve_joined(text, false, depth, texts, &mut followed, out);
    }
    if texts == Texts::Segments {
        return;
    }
    let substitutions::Texts { lines, bodies } = substitutions::texts(command);
    for line in lines {
        // Most of these texts are one of the readings above.
        for text in readings(&line).iter().filter(|text| !read.contains(text)) {
            resolve_joined(text, false, depth, texts, &mut followed, out);
        }
    }
    for body in bodies {
        for text in readings(&body) {
            resolve_joined(&text, true, depth, texts, &mut followed, out);
        }
    }
}

/// Add the commands of `command`, which is one of the [`readings`]. With
/// `is_substitution`, it is the text of a substitution. There, a segment that only
/// looks for a program gives no entry. So `X=$(command -v docker)` gives no new match.
fn resolve_joined(
    command: &str,
    is_substitution: bool,
    depth: usize,
    texts: Texts,
    followed: &mut HashSet<String>,
    out: &mut Vec<GuardCommand>,
) {
    let mut cases = OpenCases::default();
    let mut open = OpenItems::default();
    for seg in split_operators(command) {
        if texts == Texts::Segments {
            resolve_text(seg, seg, &[], depth, texts, followed, out);
            continue;
        }
        // The entries of the segment itself always stay. Then come the commands
        // after a keyword, an opener, a `case` pattern or a function head.
        let commands = cases.commands(seg);
        let closers = open.follow(&cases.advance(seg));
        let own = (!is_substitution || !only_finds_a_program(seg)).then_some(seg);
        for text in own.into_iter().chain(commands) {
            resolve_text(seg, text, &closers, depth, texts, followed, out);
        }
    }
}

/// Add the commands of `text`, which is `segment` or the part of it after such
/// words. `closers` are the places in `segment` that close an opener.
fn resolve_text(
    segment: &str,
    text: &str,
    closers: &[usize],
    depth: usize,
    texts: Texts,
    followed: &mut HashSet<String>,
    out: &mut Vec<GuardCommand>,
) {
    for mut cmd in resolve_segment(text) {
        keep_closer_of_the_line(&mut cmd, segment, text, closers);
        push_command(cmd, depth, texts, followed, out);
    }
    if text.contains("&>") {
        resolve_dash_parts(segment, text, closers, depth, texts, followed, out);
    }
}

/// Keep [`GuardCommand::program_closer_at`] only when it is one of `closers`.
/// `cmd` is a command of `text`, which is a part of `segment`.
fn keep_closer_of_the_line(cmd: &mut GuardCommand, segment: &str, text: &str, closers: &[usize]) {
    let start = text.as_ptr() as usize - segment.as_ptr() as usize;
    cmd.program_closer_at = cmd
        .program_closer_at
        .filter(|&at| closers.binary_search(&(start + at)).is_ok());
}

/// Add `cmd`, and then the commands of its command texts: first the `bash -c`
/// payload, then the texts after the shell options. A text that is in `followed`
/// is not followed again.
fn push_command(
    mut cmd: GuardCommand,
    depth: usize,
    texts: Texts,
    followed: &mut HashSet<String>,
    out: &mut Vec<GuardCommand>,
) {
    let shell_texts = std::mem::take(&mut cmd.shell_texts);
    if depth == MAX_REENTRY_DEPTH {
        out.push(cmd);
        return;
    }
    let payload = shell_c_payload(&cmd.command)
        .filter(|p| !followed.contains(*p))
        .map(str::to_owned);
    out.push(cmd);
    for text in payload.into_iter().chain(shell_texts) {
        if !followed.contains(&text) {
            resolve_into(&text, depth + 1, texts, out);
            followed.insert(text);
        }
    }
}

/// Add the commands that only dash runs in `dashed`, which is `segment` or a
/// part of it, as for [`resolve_text`]: the ones after each `&>`,
/// and the part before the first `&>` when it has only a wrapper. For
/// `sudo -u root &>f echo x`, the bash reading gives only `echo`. In all other
/// cases the bash reading has the first part. It always has the redirects. For
/// the first part, each entry with a wrapper as the program is added.
fn resolve_dash_parts(
    segment: &str,
    dashed: &str,
    closers: &[usize],
    depth: usize,
    texts: Texts,
    followed: &mut HashSet<String>,
    out: &mut Vec<GuardCommand>,
) {
    for (is_first, text) in dash_texts(dashed) {
        for mut cmd in resolve_segment(text) {
            keep_closer_of_the_line(&mut cmd, segment, text, closers);
            let is_new = if is_first {
                is_wrapper(&cmd.command.program)
            } else {
                cmd.has_program()
            };
            if is_new {
                push_command(cmd, depth, texts, followed, out);
            }
        }
    }
}

/// The texts that dash runs as commands in `segment`, which has an `&>`: the
/// part before the first `&>`, with `true`, and the text after each `&>`.
fn dash_texts(segment: &str) -> Vec<(bool, &str)> {
    let mut texts = Vec::new();
    let mut ticks = 0; // unquoted backticks in the parts before
    for (k, part) in split_on(segment, AmpRedirect::Operator)
        .into_iter()
        .enumerate()
    {
        let (words, _) = tokenize(part);
        if k == 0 {
            texts.push((true, part));
        } else if let Some(text) = dash_command(part, &words, ticks % 2 == 1) {
            texts.push((false, text));
        }
        ticks += words
            .iter()
            .flat_map(|w| &w.mark_offsets)
            .filter(|&&m| part.as_bytes()[m] == b'`')
            .count();
    }
    texts
}

/// The text of `part` that dash runs as a command. `part` starts at the `>` of
/// an `&>`, and `words` are its words with the redirect targets.
///
/// The text ends at the closer of a substitution that opened before the part.
/// With `in_backticks`, the first backtick is that closer. When the redirect
/// target opens a substitution and has a space in it, as in `>b_$(date +%s)`,
/// the text starts after the word that closes it. Returns `None` when no command
/// word stays, or when the first one starts a comment.
fn dash_command<'a>(part: &'a str, words: &[Word], in_backticks: bool) -> Option<&'a str> {
    let bytes = part.as_bytes();
    let (mut depth, mut tick_open) = (0usize, false);
    let mut start = None;
    let mut end = part.len();
    'words: for (k, word) in words.iter().enumerate() {
        for &m in &word.mark_offsets {
            match bytes[m] {
                b'(' => depth += 1,
                b')' if depth > 0 => depth -= 1,
                b'`' if !in_backticks => tick_open = !tick_open,
                _ => {
                    end = m;
                    break 'words;
                }
            }
        }
        if start.is_none() && depth == 0 && !tick_open {
            start = Some(if k == 0 { 0 } else { word.end });
        }
    }
    let start = start?;
    let first = words
        .iter()
        .find(|w| w.start >= start && !w.is_redirect_target && !w.text.is_empty())?;
    (first.start < end && bytes[first.start] != b'#').then(|| &part[start..end])
}

/// Wrappers stripped from the front of a sub-command before resolving the
/// program. After a wrapper, the parser reads the options with the option
/// table of the wrapper, and it skips the option values and the duration of
/// `timeout`. When a word can be a value or the program, the parser gives each
/// possible program. A number, as in `nice 5`, also gives a program. If only
/// wrappers remain, the last wrapper is the program.
const WRAPPERS: &[&str] = &[
    "timeout", "nice", "nohup", "stdbuf", "env", "command", "sudo", "doas",
];

/// Whether `program` is a wrapper name.
pub(crate) fn is_wrapper(program: &str) -> bool {
    wrapper_name(program).is_some()
}

/// The entry of the wrapper list that is equal to `word`, if there is one. It
/// does not borrow from `word`.
pub(crate) fn wrapper_name(word: &str) -> Option<&'static str> {
    WRAPPERS.iter().copied().find(|&w| w == word)
}

/// Resolve one segment (already split by [`split_operators`]) into its effective
/// program, args, and redirections. A segment after a wrapper can have more
/// than one possible program. This function gives the program of the main
/// reading: it reads each unknown wrapper option as a flag. [`resolve_all`]
/// gives all the possible programs.
///
/// Returns `None` for an empty segment and for a segment with only assignments
/// or redirects, such as `>out.txt`. A segment with only wrappers gives the
/// last wrapper.
pub fn resolve_command(segment: &str) -> Option<ResolvedCommand> {
    let (mut all, main) = resolve_readings(
        &join_continued_lines(segment, Comments::Ignore),
        Names::Exact,
    );
    let k = main.unwrap_or(all.len().checked_sub(1)?);
    all.swap_remove(k).into_public()
}

/// All the entries of one segment, one for each possible program, in source
/// order.
fn resolve_segment(segment: &str) -> Vec<GuardCommand> {
    resolve_readings(segment, Names::Exact).0
}

/// True for a word that gives the shell its command: `-c`, or `-c` with the
/// command joined to it.
fn is_c_word(word: &str) -> bool {
    word.starts_with("-c")
}

/// The possible command texts of the shell `program`, when `words` are the words
/// after it. Empty for a program that is not a shell.
fn shell_texts(program: &str, words: &[Word], names: Names) -> Vec<String> {
    let Some(shell) = names.shell(program) else {
        return Vec::new();
    };
    let words: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    ShellTexts::new(&words, None)
        .places(shell, 0)
        .into_iter()
        .filter_map(|place| match place {
            TextPlace::Here(i) => Some(words[i]),
            // There is no table after the words.
            TextPlace::After(_) => None,
        })
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .collect()
}

/// Like [`resolve_segment`]. Also gives the index of the entry of the main
/// reading, if there is one. `names` tells which words are a wrapper or a shell.
fn resolve_readings(segment: &str, names: Names) -> (Vec<GuardCommand>, Option<usize>) {
    let read = read_segment(segment, names);
    (read.entries, read.main)
}

/// The result of [`read_segment`].
struct SegmentParts {
    entries: Vec<GuardCommand>,
    /// The index of the entry of the main reading, if there is one.
    main: Option<usize>,
    /// The words without the redirect targets. Empty words stay.
    words: Vec<Word>,
    /// The index of the program or of the first wrapper in `words`. Each word
    /// before it is an assignment or empty. Without a command word, it is the
    /// number of words.
    first: usize,
    /// The indices of the assignment words after the first wrapper.
    assignments: Vec<usize>,
}

/// Read one segment. `names` tells which words are a wrapper or a shell.
fn read_segment(segment: &str, names: Names) -> SegmentParts {
    let (mut words, redirects) = tokenize(segment);
    mark_names_that_end_at_a_closer(&mut words);
    let enclosed_arg = text_before_enclosing_closer(&words);
    let is_markup = looks_like_markup(segment, &words);
    // The walk uses the empty words as option values. An empty word is never
    // a program and never an argument.
    words.retain(|w| !w.is_redirect_target);
    let first = words
        .iter()
        .position(|w| !w.text.is_empty() && !is_env_assignment(&w.text));
    let Some(first) = first else {
        let first = words.len();
        // Without a command word, only redirects can give an entry.
        if redirects.is_empty() || is_markup {
            return SegmentParts {
                entries: Vec::new(),
                main: None,
                words,
                first,
                assignments: Vec::new(),
            };
        }
        let cmd = GuardCommand {
            command: ResolvedCommand {
                program: String::new(),
                args: Vec::new(),
                redirects,
            },
            arg_candidates: Vec::new(),
            enclosed_arg: None,
            wrappers: Vec::new(),
            program_closer_at: None,
            extra_candidates: Vec::new(),
            shell_texts: Vec::new(),
            word: None,
        };
        return SegmentParts {
            entries: vec![cmd],
            main: Some(0),
            words,
            first,
            assignments: Vec::new(),
        };
    };
    let Some(wrapper) = names.wrapper(&words[first].text) else {
        let program = words[first].text.clone();
        let shell_texts = shell_texts(&program, &words[first + 1..], names);
        let args: Vec<&Word> = words[first + 1..]
            .iter()
            .filter(|w| !w.text.is_empty())
            .collect();
        let cmd = GuardCommand {
            command: ResolvedCommand {
                program,
                args: args.iter().map(|w| w.text.clone()).collect(),
                redirects,
            },
            arg_candidates: args
                .iter()
                .map(|w| closer_candidates(&w.text, &w.marks))
                .collect(),
            enclosed_arg,
            wrappers: Vec::new(),
            program_closer_at: words[first].closer_at,
            extra_candidates: Vec::new(),
            shell_texts,
            word: Some(first),
        };
        return SegmentParts {
            entries: vec![cmd],
            main: Some(0),
            words,
            first,
            assignments: Vec::new(),
        };
    };
    let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    let mut walk = wrapper_walk::walk(&texts, first, wrapper, names, SplitValues::Read);
    let mut assignments = std::mem::take(&mut walk.assignments);
    let (mut entries, mut main) = wrapper_entries(&words, walk, &redirects, &enclosed_arg, names);
    // The `env` of uutils splits a `-S` value in another way. Its entries come
    // after the others, and they never change the main reading.
    if let Some(expanded) = uutils_env::expand(&texts, first, names) {
        let sources: Vec<usize> = expanded.iter().map(|&(_, at)| at).collect();
        let expanded: Vec<Word> = expanded
            .into_iter()
            .map(|(text, at)| words[at].with_text(text))
            .collect();
        let texts: Vec<&str> = expanded.iter().map(|w| w.text.as_str()).collect();
        let mut walk = wrapper_walk::walk(&texts, first, wrapper, names, SplitValues::Done);
        assignments.extend(walk.assignments.iter().map(|&i| sources[i]));
        assignments.sort_unstable();
        assignments.dedup();
        walk.assignments.clear();
        let (more, _) = wrapper_entries(&expanded, walk, &redirects, &enclosed_arg, names);
        main = main.or(entries.len().checked_sub(1));
        uutils_env::add_new_entries(&mut entries, more);
    }
    SegmentParts {
        entries,
        main,
        assignments,
        words,
        first,
    }
}

/// The entries of a segment that starts with a wrapper, and the index of the
/// entry of the main reading, if there is one. `walk` is the walk over `words`.
fn wrapper_entries(
    words: &[Word],
    walk: Walk,
    redirects: &[Redirect],
    enclosed_arg: &Option<String>,
    names: Names,
) -> (Vec<GuardCommand>, Option<usize>) {
    let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    let readings = walk.readings;
    let n = readings.len();
    // Which readings get all their arguments, the redirects and the enclosed
    // argument: the main reading, and for each `Split` the first `rm`, `tee` and
    // `dd`. Also the last reading with the exact split, and the last one without
    // it. See the spec section "Linear work" of SMA-971.
    let mut full = vec![false; n];
    let mut first_of: [[Option<usize>; 3]; 3] = [[None; 3]; 3];
    let arg_name =
        |r: &wrapper_walk::Reading| ["rm", "tee", "dd"].iter().position(|&p| p == r.program);
    for (k, r) in readings.iter().enumerate() {
        let Some(name) = arg_name(r) else {
            continue;
        };
        let first = &mut first_of[r.split as usize][name];
        if first.is_none() {
            *first = Some(k);
            full[k] = true;
        }
    }
    let main = readings.iter().position(|r| r.main);
    if let Some(m) = main {
        full[m] = true;
    }
    for exact in [false, true] {
        let last = readings
            .iter()
            .rposition(|r| (r.split == Split::Exact) == exact);
        if let Some(last) = last {
            full[last] = true;
        }
    }
    // A later `rm`, `tee` or `dd` reading without all its arguments has the
    // parts after it and then `words[args_from..]`. The first reading of the
    // same name has all the words after it, so it has that suffix. It gets the
    // parts for the guards. There is one such reading for each name and word,
    // so the work stays linear.
    //
    // The exact split has its own first reading. A later reading there can be in
    // a nested value, and then it also has the rest of each outer value. The
    // readings are in source order. So when an earlier reading of the name had
    // the parts of a value, it had all the later parts too. `has_parts` holds
    // these values, and thus each part goes to the guards at most once.
    let mut extra: Vec<Vec<Vec<String>>> = vec![Vec::new(); n];
    let mut has_parts: HashSet<(usize, usize)> = HashSet::new();
    for (k, r) in readings.iter().enumerate() {
        let Some(name) = arg_name(r) else {
            continue;
        };
        let [none, blanks, exact] = first_of.map(|first| first[name]);
        if let Some(tail) = &r.tail {
            for (value, parts) in tail.levels() {
                if !has_parts.insert((name, value)) || full[k] {
                    continue;
                }
                if let Some(f) = exact {
                    let parts = parts.iter().filter(|p| !p.is_empty());
                    extra[f].extend(parts.map(|s| closer_candidates(s, &[])));
                }
            }
            continue;
        }
        if full[k] || r.parts_after == 0 {
            continue;
        }
        if let Some(f) = none.into_iter().chain(blanks).min() {
            let parts = r.parts(texts[r.at]);
            extra[f].extend(parts.iter().map(|s| closer_candidates(s, &[])));
        }
    }
    // For each word index, the next `-c` word and the next non-empty word at
    // or after it. One pass from right to left keeps the work linear.
    let mut next_c = vec![None; texts.len() + 1];
    let mut next_word = vec![None; texts.len() + 1];
    for i in (0..texts.len()).rev() {
        next_c[i] = if is_c_word(texts[i]) {
            Some(i)
        } else {
            next_c[i + 1]
        };
        next_word[i] = if texts[i].is_empty() {
            next_word[i + 1]
        } else {
            Some(i)
        };
    }
    let word_at = |i: Option<usize>| i.map(|i| (texts[i].to_string(), &words[i]));
    // The removed wrappers go to the first reading after them.
    let mut wrappers_of: Vec<Vec<String>> = vec![Vec::new(); n];
    let mut k = 0;
    for &r in &walk.removed {
        while k < n && readings[k].at <= r {
            k += 1;
        }
        if k == n {
            break;
        }
        wrappers_of[k].push(texts[r].to_string());
    }
    let mut out = Vec::with_capacity(n);
    // The last `-c` word that a shell reading took from the words. The
    // readings are sorted by `at`, so the next `-c` index never goes down. Many
    // shell readings can share one `-c` word. Only the first of them gets it,
    // so a long value is copied and followed once. The readings of the exact
    // split have their own index, so they take nothing from the others.
    let mut last_c: [Option<usize>; 2] = [None; 2];
    for (((k, r), wrappers), extra_candidates) in
        readings.into_iter().enumerate().zip(wrappers_of).zip(extra)
    {
        // Each argument with its candidates. A part of a split value has no
        // marks.
        let lead = |s: String| {
            let c = closer_candidates(&s, &[]);
            (s, c)
        };
        let from_word = |w: &Word| (w.text.clone(), closer_candidates(&w.text, &w.marks));
        let mut args: Vec<(String, Vec<String>)> = Vec::new();
        let has_redirects = full[k];
        if full[k] {
            args.extend(r.parts(texts[r.at]).into_iter().map(lead));
            args.extend(
                words
                    .get(r.args_from..)
                    .unwrap_or_default()
                    .iter()
                    .filter(|w| !w.text.is_empty())
                    .map(from_word),
            );
        } else if names.is_c_shell(&r.program) {
            // Only the `-c` word and its value.
            let start = r.args_from.min(texts.len());
            let last_c = &mut last_c[usize::from(r.split == Split::Exact)];
            let mut c_parts = r.c_parts.into_iter();
            if let Some(c) = c_parts.next() {
                let exact = c == "-c";
                args.push(lead(c));
                if exact {
                    if let Some(v) = c_parts.next() {
                        args.push(lead(v));
                    } else if let Some((_, w)) = word_at(next_word[start]) {
                        args.push(from_word(w));
                    }
                }
            } else if let Some(c) = next_c[start].filter(|&c| r.c_in_words && *last_c != Some(c)) {
                *last_c = Some(c);
                args.push(from_word(&words[c]));
                if texts[c] == "-c" {
                    if let Some(v) = next_word[c + 1] {
                        args.push(from_word(&words[v]));
                    }
                }
            }
        }
        let (args, arg_candidates) = args.into_iter().unzip();
        // A program that is a part of a word is not equal to the word.
        let is_word = texts[r.at] == r.program;
        let program_closer_at = words[r.at].closer_at.filter(|_| is_word);
        out.push(GuardCommand {
            command: ResolvedCommand {
                program: r.program,
                args,
                redirects: if has_redirects {
                    redirects.to_vec()
                } else {
                    Vec::new()
                },
            },
            arg_candidates,
            enclosed_arg: if has_redirects {
                enclosed_arg.clone()
            } else {
                None
            },
            wrappers,
            program_closer_at,
            extra_candidates,
            shell_texts: r.shell_texts,
            word: is_word.then_some(r.at),
        });
    }
    (out, main)
}

/// The program and the arguments that the wrapper loop of commit `9105f4e4`
/// gives for `segment`. The tests use it as an oracle for the old result.
/// Returns `None` when the segment has no program and no wrapper.
#[cfg(test)]
pub(crate) fn legacy_program(segment: &str) -> Option<(String, Vec<String>)> {
    let (mut words, _) = tokenize(segment);
    // At `9105f4e4`, `tokenize` dropped the empty words.
    words.retain(|w| !w.is_redirect_target && !w.text.is_empty());
    let mut idx = 0;
    let mut last_wrapper: Option<usize> = None;
    while let Some(first) = words.get(idx).map(|w| &w.text) {
        if is_env_assignment(first) {
            idx += 1;
            continue;
        }
        if is_wrapper(first) {
            let wrapper = first.clone();
            last_wrapper = Some(idx);
            idx += 1;
            let arg_opts: &[&str] = match wrapper.as_str() {
                "sudo" | "doas" => &["-u", "-g", "-C", "-h", "-p", "-r", "-t", "-U", "-R", "-c"],
                "timeout" => &["-s", "-k"],
                "nice" => &["-n"],
                "stdbuf" => &["-i", "-o", "-e"],
                "env" => &["-u", "-C", "-S"],
                _ => &[],
            };
            while let Some(w) = words.get(idx).map(|w| &w.text) {
                let numeric = !w.is_empty() && w.chars().all(|c| c.is_ascii_digit() || c == '.');
                if w.starts_with('-') {
                    let takes_arg = arg_opts.contains(&w.as_str());
                    idx += 1;
                    if takes_arg {
                        if let Some(v) = words.get(idx).map(|w| &w.text) {
                            if !v.starts_with('-') {
                                idx += 1;
                            }
                        }
                    }
                } else if numeric {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        break;
    }
    if idx >= words.len() {
        idx = last_wrapper?;
    }
    let mut texts = words.into_iter().skip(idx).map(|w| w.text);
    let program = texts.next()?;
    Some((program, texts.collect()))
}

/// True for a line of markup, such as `<string>/usr/bin/python3</string>`. The
/// operator split reads each line of a here-document as a command, and such a
/// line looks like a redirect. The line starts with `<`, ends with `>`, and its
/// last word is empty. It also ends with a closing tag: the text after the last
/// `</` has no `/`, space or tab.
///
/// The closing tag is required. The split can cut a command that writes, so
/// that it ends with `>`, as in `</dev/null >/etc/passwd A=${x%>;*}`. Such a
/// command does not end with a closing tag. One contrived form looks like markup
/// all the same: `</dev/null >/etc/passwd A=${x%</x>;*}`. The guards find it in
/// the rewritten text, which has `A=_`. See [`readings`].
///
/// `words` must include the redirect targets.
fn looks_like_markup(segment: &str, words: &[Word]) -> bool {
    let trimmed = segment.trim();
    trimmed.starts_with('<')
        && trimmed.ends_with('>')
        && trimmed
            .rfind("</")
            .is_some_and(|i| i > 0 && !trimmed[i + 2..].contains(['/', ' ', '\t']))
        && words
            .iter()
            .rfind(|w| w.is_redirect_target || !w.text.is_empty())
            .is_some_and(|w| w.text.is_empty())
}

/// The text before the closer that ends the command itself, as `/` in
/// `(cd x; rm -rf /)2>&1`. Such a closer has no opener in the segment, so the
/// `)` in `rm -rf $(realpath ~)/x` is not one. Backticks do not nest. When
/// their number in the segment is odd, the first one is taken as the closer.
/// This is wrong when an operator in the backticks split the pair, as in
/// `` rm -rf ~/`ls | head -1` ``.
///
/// `words` must include the redirect targets, because they can hold one side of
/// a pair, as in `$(ls 2>/dev/null)`. Returns `None` when there is no such
/// closer, when it has no text before it, or when it is in a redirect target.
fn text_before_enclosing_closer(words: &[Word]) -> Option<String> {
    let marks = || {
        words
            .iter()
            .flat_map(|w| w.marks.iter().map(move |&m| (w, m, w.text.as_bytes()[m])))
    };
    let odd_ticks = marks().filter(|&(_, _, c)| c == b'`').count() % 2 == 1;
    let mut depth = 0usize;
    for (word, mark, c) in marks() {
        let ends_command = match c {
            b'(' => {
                depth += 1;
                false
            }
            b')' if depth > 0 => {
                depth -= 1;
                false
            }
            b')' => true,
            _ => odd_ticks,
        };
        if ends_command {
            return (mark > 0 && !word.is_redirect_target).then(|| word.text[..mark].to_string());
        }
    }
    None
}

fn is_env_assignment(tok: &str) -> bool {
    let Some(eq) = tok.find('=') else {
        return false;
    };
    let name = &tok[..eq];
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// One word of a segment. `marks` are the offsets in `text` of each unquoted
/// `(`, `)` and backtick. `start`, `end` and `mark_offsets` are offsets in the
/// segment, and `mark_offsets[k]` is the place of `marks[k]`.
struct Word {
    text: String,
    marks: Vec<usize>,
    start: usize,
    end: usize,
    mark_offsets: Vec<usize>,
    is_redirect_target: bool,
    /// The place in the segment of the first `)` or backtick of `text`, when it
    /// has no quotes and no opener in an earlier word of the segment is open.
    /// Then it can be joined to a command name. See
    /// [`mark_names_that_end_at_a_closer`].
    closer_at: Option<usize>,
}

impl Word {
    /// This word with the text `text`. Another text is a part of a split value,
    /// so it has no marks.
    fn with_text(&self, text: String) -> Word {
        let is_same = text == self.text;
        let marks = |marks: &Vec<usize>| if is_same { marks.clone() } else { Vec::new() };
        Word {
            marks: marks(&self.marks),
            mark_offsets: marks(&self.mark_offsets),
            text,
            start: self.start,
            end: self.end,
            is_redirect_target: self.is_redirect_target,
            closer_at: self.closer_at.filter(|_| is_same),
        }
    }
}

/// Split a single segment into words and redirections, quote-aware.
/// ASCII-pragmatic: multibyte content only ever appears inside quoted args,
/// which never affect program/redirect detection. The words include the redirect
/// targets, in source order and with `is_redirect_target` set.
fn tokenize(segment: &str) -> (Vec<Word>, Vec<Redirect>) {
    let bytes = segment.as_bytes();
    let n = bytes.len();
    let mut words = Vec::new();
    let mut redirects = Vec::new();
    let mut i = 0;

    while i < n {
        while i < n && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let mut j = i;
        while j < n && bytes[j].is_ascii_digit() {
            j += 1;
        }
        let amp = bytes[i] == b'&' && i + 1 < n && bytes[i + 1] == b'>';
        if amp || (j < n && (bytes[j] == b'>' || bytes[j] == b'<')) {
            let (redirs, target) = parse_redirect(segment, i);
            i = target.end;
            redirects.extend(redirs);
            words.push(target);
            continue;
        }
        let word = read_word_marked(segment, i);
        let next = word.end;
        // An empty word stays when it has source text: quotes (`''`), or a
        // lone backslash at the end. Only a wrapper option reads it.
        if !word.text.is_empty() || next > i {
            words.push(word);
        }
        i = if next > i { next } else { i + 1 };
    }
    (words, redirects)
}

/// Parse a redirection starting at `start`. Returns the redirects (none for `<`
/// input redirections, which the guard layer ignores) and the target word as it
/// is in the source. The redirection ends at the end of that word.
fn parse_redirect(s: &str, start: usize) -> (Vec<Redirect>, Word) {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if bytes.get(i) == Some(&b'&') {
        i += 1; // `&>`
    }
    if bytes.get(i) == Some(&b'<') {
        i += 1;
        return (Vec::new(), read_redirect_target(s, i));
    }
    let mut op = RedirectOp::Out;
    if bytes.get(i) == Some(&b'>') {
        i += 1;
        if bytes.get(i) == Some(&b'>') {
            op = RedirectOp::Append;
            i += 1;
        } else if bytes.get(i) == Some(&b'&') {
            op = RedirectOp::FdDup;
            i += 1;
        }
    }
    if op != RedirectOp::FdDup && bytes.get(i) == Some(&b'|') {
        i += 1; // `>|` and `>>|` write as `>` and `>>`
    }
    let word = read_redirect_target(s, i);
    let candidates = closer_candidates(&word.text, &word.marks);
    if op == RedirectOp::FdDup {
        // A descriptor copy has no path. Any other word is a file, as for `>`.
        if candidates.first().is_none_or(|c| is_descriptor(c)) {
            let dup = Redirect {
                op,
                target: String::new(),
            };
            return (vec![dup], word);
        }
        op = RedirectOp::Out;
    }
    let redirects = candidates
        .into_iter()
        .map(|target| Redirect {
            op: op.clone(),
            target,
        })
        .collect();
    (redirects, word)
}

/// Read a redirection target: skip spaces, then read one (possibly quoted) word.
/// The word can be empty.
fn read_redirect_target(s: &str, start: usize) -> Word {
    let bytes = s.as_bytes();
    let n = bytes.len();
    let mut i = start;
    while i < n && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    Word {
        is_redirect_target: true,
        ..read_word_marked(s, i)
    }
}

/// For each mark, whether it is a `)` with no opener before it in the word.
/// Cutting a suffix off the word does not change this for the marks that stay.
fn unpaired_parens(word: &str, marks: &[usize]) -> Vec<bool> {
    let bytes = word.as_bytes();
    let mut depth = 0usize;
    marks
        .iter()
        .map(|&m| match bytes[m] {
            b'(' => {
                depth += 1;
                false
            }
            b')' if depth == 0 => true,
            b')' => {
                depth -= 1;
                false
            }
            _ => false,
        })
        .collect()
}

/// The candidates that one word gives. The word is a redirect target or an
/// argument.
///
/// A closer at the end of the word closes a substitution or subshell. It is
/// not part of the candidate, so cut it. Repeat while the word ends in a closer.
/// A `)` is a closer when it has no opener in the word. Backticks do not nest.
/// An odd number of them leaves one closer: the last one if it ends the word.
///
/// Text before a closer inside the word can be the start of a longer path, as
/// in `$(cmd)/path`. So the text before the first closer is also a candidate.
/// The cut word is the last candidate. The redirect, `tee` and `dd` checks read
/// all of them. The `rm` check reads only the last one, and the text that
/// [`text_before_enclosing_closer`] gives.
fn closer_candidates(word: &str, marks: &[usize]) -> Vec<String> {
    let bytes = word.as_bytes();
    let unpaired = unpaired_parens(word, marks);
    let mut ticks = marks.iter().filter(|&&m| bytes[m] == b'`').count();
    let mut end = word.len();
    let mut kept = marks.len();
    while kept > 0 && marks[kept - 1] + 1 == end {
        let tick = bytes[end - 1] == b'`';
        if !(unpaired[kept - 1] || tick && ticks % 2 == 1) {
            break;
        }
        if tick {
            ticks -= 1;
        }
        end -= 1;
        kept -= 1;
    }
    let word = &word[..end];
    let marks = &marks[..kept];
    let first_paren = (0..kept).find(|&k| unpaired[k]).map(|k| marks[k]);
    let first_tick = if ticks % 2 == 1 {
        marks.iter().copied().find(|&m| bytes[m] == b'`')
    } else {
        None
    };
    let mut targets = Vec::new();
    if let Some(first) = first_paren.into_iter().chain(first_tick).min() {
        targets.push(word[..first].to_string());
    }
    targets.push(word.to_string());
    targets.retain(|t| !t.is_empty());
    targets
}

/// True for the word after `>&` that names a descriptor: `-`, or digits with an
/// optional `-` after them.
fn is_descriptor(word: &str) -> bool {
    let digits = word.strip_suffix('-').unwrap_or(word);
    word == "-" || (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Read one whitespace-delimited word, removing quotes and backslash escapes.
/// Each unquoted `(`, `)` and backtick gets a mark. Quoted and escaped
/// characters get no mark.
fn read_word_marked(s: &str, start: usize) -> Word {
    let mut marks = Vec::new();
    let mut mark_offsets = Vec::new();
    let bytes = s.as_bytes();
    let n = bytes.len();
    let mut i = start;
    let mut out = String::new();
    while i < n {
        match bytes[i] {
            b' ' | b'\t' | b'>' | b'<' => break,
            b'&' if bytes.get(i + 1) == Some(&b'>') => break,
            b'\'' => {
                i += 1;
                while i < n && bytes[i] != b'\'' {
                    out.push(bytes[i] as char);
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
            }
            b'"' => {
                i += 1;
                while i < n && bytes[i] != b'"' {
                    if bytes[i] == b'\\' && i + 1 < n {
                        // The shell keeps the `\` before any other character.
                        if !matches!(bytes[i + 1], b'$' | b'`' | b'"' | b'\\' | b'\n') {
                            out.push('\\');
                        }
                        i += 1;
                    }
                    out.push(bytes[i] as char);
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
            }
            b'\\' => {
                if i + 1 < n {
                    out.push(bytes[i + 1] as char);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            c => {
                if matches!(c, b'(' | b')' | b'`') {
                    marks.push(out.len());
                    mark_offsets.push(i);
                }
                out.push(c as char);
                i += 1;
            }
        }
    }
    Word {
        text: out,
        marks,
        start,
        end: i,
        mark_offsets,
        is_redirect_target: false,
        closer_at: None,
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::linear_time::assert_linear;
    use super::substitutions::without_substitutions;
    use super::*;

    /// The result of the sh rules. The rules for `cmd.exe` have their own test.
    fn sh_allow(command: &str) -> Option<Vec<ResolvedCommand>> {
        resolve_for_allow_on(command, Platform::Other)
    }

    fn prog(seg: &str) -> String {
        resolve_command(seg).unwrap().program
    }

    /// The allow check reads the segments only. So a word that only looks like
    /// a keyword after a closer changes nothing.
    #[test]
    fn the_allow_check_does_not_read_a_command_after_a_keyword() {
        for (line, program) in [
            ("echo } do for x", "echo"),
            ("echo ]] do read x", "echo"),
            ("echo ok } else eval x", "echo"),
            ("echo } then rm x", "echo"),
            ("rg ]] then src", "rg"),
            ("grep -n } do x.sh", "grep"),
            ("x) do for for2>&1", "x)"),
        ] {
            let got = sh_allow(line).unwrap_or_else(|| panic!("refused: {line:?}"));
            let programs: Vec<&str> = got.iter().map(|c| c.program.as_str()).collect();
            assert_eq!(programs, [program], "command: {line:?}");
            let nested = sh_allow(&format!("bash -c '{line}'")).unwrap();
            let programs: Vec<&str> = nested.iter().map(|c| c.program.as_str()).collect();
            assert_eq!(programs, ["bash", program], "command: {line:?}");
        }
        assert!(sh_allow("if true; then rm x; fi").is_none());
    }

    #[test]
    fn segment_without_a_program_is_not_in_the_public_result() {
        for seg in [">/etc/passwd", "FOO=1 >/etc/passwd"] {
            assert!(resolve_command(seg).is_none(), "segment: {seg}");
            assert!(resolve_all(seg).is_empty(), "segment: {seg}");
        }
        let all = resolve_all("ls; >/etc/passwd");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].program, "ls");
    }

    #[test]
    fn empty_words_do_not_change_the_result() {
        assert_eq!(resolve_all("echo x &>f '' # quiet").len(), 1);
        assert_eq!(
            resolve_all("echo x &>f '' # quiet")
                .into_iter()
                .map(|c| c.program)
                .collect::<Vec<_>>(),
            vec!["echo"]
        );
        assert_eq!(resolve_command("'' rm x").unwrap().program, "rm");
        assert_eq!(resolve_command("rm '' x").unwrap().args, vec!["x"]);
        let all = resolve_all_for_guard("\"\" >/etc/passwd");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].command.program, "");
    }

    #[test]
    fn strips_env_assignments_and_wrappers() {
        assert_eq!(prog("FOO=bar rm x"), "rm");
        assert_eq!(prog("timeout 5 rm x"), "rm");
        assert_eq!(prog("nice -n 10 rm x"), "rm");
        assert_eq!(prog("sudo rm -rf /"), "rm");
        assert_eq!(prog("doas rm x"), "rm");
        assert_eq!(prog("env FOO=bar nohup stdbuf -oL rm x"), "rm");
    }

    #[test]
    fn keeps_args_after_program() {
        let r = resolve_command("rm -rf /").unwrap();
        assert_eq!(r.program, "rm");
        assert_eq!(r.args, vec!["-rf", "/"]);
        let r = resolve_command("sudo rm -rf /tmp/x").unwrap();
        assert_eq!(r.program, "rm");
        assert_eq!(r.args, vec!["-rf", "/tmp/x"]);
    }

    #[test]
    fn unquotes_and_unescapes_the_program_token() {
        assert_eq!(prog(r"\rm -rf /"), "rm");
        assert_eq!(prog("'rm' -rf /"), "rm");
        assert_eq!(prog(r"r''m -rf /"), "rm");
    }

    #[test]
    fn parses_redirection_targets_spaced_glued_and_quoted() {
        let r = resolve_command("echo x > /etc/passwd").unwrap();
        assert_eq!(r.program, "echo");
        assert_eq!(
            r.redirects,
            vec![Redirect {
                op: RedirectOp::Out,
                target: "/etc/passwd".into()
            }]
        );

        let r = resolve_command("echo x >/etc/passwd").unwrap();
        assert_eq!(
            r.redirects,
            vec![Redirect {
                op: RedirectOp::Out,
                target: "/etc/passwd".into()
            }]
        );

        let r = resolve_command("echo x >> \"/etc/passwd\"").unwrap();
        assert_eq!(
            r.redirects,
            vec![Redirect {
                op: RedirectOp::Append,
                target: "/etc/passwd".into()
            }]
        );

        // fd-dup is not a path target
        let r = resolve_command("cmd 2>&1").unwrap();
        assert!(r
            .redirects
            .iter()
            .all(|x| x.op != RedirectOp::Out && x.op != RedirectOp::Append));
    }

    #[test]
    fn resolve_command_joins_a_continued_line() {
        let c = resolve_command("sudo \\\n  rm x").unwrap();
        assert_eq!(c.program, "rm");
        assert_eq!(c.args, ["x"]);
    }

    #[test]
    fn double_quotes_keep_a_backslash_before_an_ordinary_character() {
        let c = resolve_command(r#"echo "a\b \$x \" \\ \`""#).unwrap();
        assert_eq!(c.args, [r#"a\b $x " \ `"#]);
        assert_eq!(resolve_command(r#"echo "\>""#).unwrap().args, [r"\>"]);
    }

    #[test]
    fn empty_segment_is_none() {
        assert!(resolve_command("   ").is_none());
    }

    #[test]
    fn strips_wrapper_options_that_take_an_argument() {
        // sudo -u root must not let "root" become the program (security).
        assert_eq!(
            resolve_command("sudo -u root rm /etc/passwd")
                .unwrap()
                .program,
            "rm"
        );
        assert_eq!(resolve_command("doas -u root rm x").unwrap().program, "rm");
        assert_eq!(
            resolve_command("timeout -s KILL 5 rm x").unwrap().program,
            "rm"
        );
        // bare flags without a separate arg must NOT swallow the program
        assert_eq!(resolve_command("sudo -i rm x").unwrap().program, "rm");
    }

    #[test]
    fn empty_redirect_target_is_dropped() {
        let r = resolve_command("echo >").unwrap();
        assert!(r.redirects.is_empty());
    }

    #[test]
    fn the_word_of_an_entry_is_the_index_of_its_program() {
        // (segment, for each entry its program and its word)
        type Case<'a> = (&'a str, &'a [(&'a str, Option<usize>)]);
        let cases: &[Case] = &[
            ("ls x", &[("ls", Some(0))]),
            ("TZ=UTC CI=1 ls x", &[("ls", Some(2))]),
            (">f ls x", &[("ls", Some(0))]),
            ("TZ=UTC 2>f ls >g x", &[("ls", Some(1))]),
            ("'' ls", &[("ls", Some(1))]),
            ("sudo -u root ls x", &[("ls", Some(3))]),
            ("sudo >f -u '' TZ=UTC ls x", &[("ls", Some(4))]),
            ("timeout 5 nice -n 3 ls", &[("ls", Some(5))]),
            (
                "sudo -h a ls",
                &[("sudo", Some(0)), ("a", Some(2)), ("ls", Some(3))],
            ),
            ("sudo -s", &[("sudo", Some(0))]),
            ("nice 5 ls", &[("5", Some(1)), ("ls", Some(2))]),
            (">f", &[("", None)]),
            ("env -S 'ls x' y", &[("ls", None), ("y", Some(3))]),
            ("env -Sls y", &[("ls", None), ("y", Some(2))]),
        ];
        for (segment, want) in cases {
            let read = segment_reading(segment);
            let got: Vec<_> = read
                .entries
                .iter()
                .map(|e| (e.command.program.as_str(), e.word))
                .collect();
            assert_eq!(got, *want, "segment: {segment}");
            for (program, word) in got {
                if let Some(i) = word {
                    assert_eq!(read.words[i], program, "segment: {segment}");
                }
            }
        }
    }

    #[test]
    fn wrapper_words_are_the_words_before_the_last_program() {
        let cases: &[(&str, &[&str])] = &[
            ("ls 'a' b", &[]),
            ("TZ=UTC ls a", &[]),
            ("TZ=$x nice -n '5' >$f ls *", &["-n", "'5'"]),
            ("sudo -h a ls *", &["-h", "a"]),
            ("timeout 5 nice ls *", &["5", "nice"]),
            ("timeout 5 nice -n $x", &["5", "nice", "-n", "$x"]),
            ("nice", &[]),
            ("env -S 'ls x' $y", &["env -S 'ls x' $y"]),
        ];
        for (segment, want) in cases {
            assert_eq!(segment_reading(segment).wrapper_words, *want, "{segment}");
        }
    }

    #[test]
    fn a_command_after_a_misread_form_is_an_entry() {
        assert_eq!(programs("<&0 ls"), ["0", "ls"]);
        assert!(programs("X=$(echo a b) ls").contains(&"ls".to_owned()));
        assert_eq!(readings("echo x").len(), 1);
        assert_eq!(readings("<&0 ls"), ["<&0 ls", "< 0 ls"]);
        assert_eq!(without_rewrite(|| programs("<&0 ls")), ["0"]);
        assert_eq!(
            readings("<&0 a # it's <&0 b\n<&0 c"),
            [
                "<&0 a # it's <&0 b\n<&0 c",
                "<&0 a \n<&0 c",
                // The rewritten texts: `Read`, `Ignore` and `Remove`.
                "< 0 a # it's <&0 b\n< 0 c",
                "< 0 a # it's <&0 b\n<&0 c",
                "< 0 a \n< 0 c",
            ]
        );
    }

    /// The `!` of `>!` is a part of the operator in zsh and the file in bash.
    #[test]
    fn both_meanings_of_an_exclamation_mark_are_read() {
        assert_eq!(
            readings("<&0 >! touch ls"),
            ["<&0 >! touch ls", "< 0 > touch ls", "< 0 >! touch ls"]
        );
        // The source line has the second meaning, so it is there once.
        assert_eq!(readings(">! f ls"), [">! f ls", "> f ls"]);
        // No redirect has a `!`, so there is no second rewritten text.
        assert_eq!(readings("<&0 ! a!"), ["<&0 ! a!", "< 0 ! a!"]);
        // The largest list: three comment modes with three texts each.
        assert_eq!(readings("<&0 >! a # it's \\\n<&0 >! b").len(), 9);
        // The `!` in the comment has a meaning only in some of the modes.
        assert_eq!(
            readings("<&0 a # it's >! b\n<&0 >! c"),
            [
                "<&0 a # it's >! b\n<&0 >! c",
                "<&0 a \n<&0 >! c",
                "< 0 a # it's >! b\n< 0 > c",
                "< 0 a # it's >! b\n<&0 >! c",
                "< 0 a \n< 0 > c",
                "< 0 a # it's >! b\n< 0 >! c",
                "< 0 a \n< 0 >! c",
            ]
        );
        // The allow check needs each program of both meanings.
        let programs: Vec<String> = sh_allow("<&0 >! touch ls")
            .expect("the check reads the line")
            .into_iter()
            .map(|c| c.program)
            .collect();
        for program in ["0", "touch", "ls"] {
            assert!(programs.iter().any(|p| p == program), "{programs:?}");
        }
    }

    /// The `-ls` of `>&-ls` is the file in zsh. In bash, the `-` closes the
    /// descriptor and `ls` is the program.
    #[test]
    fn both_meanings_of_a_dash_word_are_read() {
        assert_eq!(
            readings("<&1 >&-ls x"),
            ["<&1 >&-ls x", "< 1 >&- ls x", "< 1 >&-ls x"]
        );
        // The source line has the zsh meaning, so it is there once.
        assert_eq!(readings(">&-ls x"), [">&-ls x", ">&- ls x"]);
        // One text for each shell, and the text that mixes the two.
        assert_eq!(
            readings("<&1 >! f >&-ls x"),
            [
                "<&1 >! f >&-ls x",
                "< 1 > f >&- ls x",
                "< 1 >! f >&- ls x",
                "< 1 > f >&-ls x",
            ]
        );
        // All shells close the descriptor here, so there is no additional text.
        for line in ["x 2>&-", "x >&- 2>&-", "x >&-;y"] {
            assert_eq!(readings(line), [line]);
        }
        // The largest list: three comment modes with four texts each.
        assert_eq!(readings("<&0 >! a >&-b # it's \\\n<&0 >! c >&-d").len(), 12);
        // The `>&-b` in the comment has a meaning only in some of the modes.
        assert_eq!(
            readings("<&0 a # >&-b\n<&0 c"),
            [
                "<&0 a # >&-b\n<&0 c",
                "< 0 a # >&-b\n< 0 c",
                "< 0 a # >&- b\n< 0 c",
            ]
        );

        for line in [
            "<&1 >&-ls touch c",
            "X=$(echo a b) >&-ls touch c",
            ">! ls >&-ls touch c",
        ] {
            let has_touch = || command_names(line).iter().any(|name| name == "touch");
            assert!(has_touch(), "{line:?}");
            // The line with a `_` for each substitution has the zsh meaning too.
            let has_touch = || without_substitutions(has_touch);
            assert!(!without_dash_word(has_touch), "{line:?}");
        }
        assert_eq!(
            command_names("<&1 >&-ls"),
            without_dash_word(|| command_names("<&1 >&-ls"))
        );
        assert!(sh_allow("X=$(echo a b) >&-ls touch c").is_none());
    }

    #[test]
    fn lines_with_a_misread_form_stay_none_for_allow() {
        for line in [
            "<&- ls",
            "<&0 PATH=. ls",
            "{fd}<f ls",
            "<$(echo f) ls",
            "X=$(echo a b) ls",
            "sudo <&0 ls",
        ] {
            assert!(sh_allow(line).is_none(), "{line:?}");
        }
    }

    #[test]
    fn segment_readings_gives_each_segment_and_each_dash_part() {
        let mut got = Vec::new();
        segment_readings("TZ=UTC '' ls 'a b' >f; sudo CI=1 x &>g TZ=x y", &mut |s| {
            got.push((s.text.to_owned(), s.words.clone(), s.assignments.clone()));
        });
        let want: &[(&str, &[&str], &[&str])] = &[
            (
                "TZ=UTC '' ls 'a b' >f",
                &["TZ=UTC", "", "ls", "a b"],
                &["TZ=UTC"],
            ),
            (
                "sudo CI=1 x &>g TZ=x y",
                &["sudo", "CI=1", "x", "TZ=x", "y"],
                &["CI=1"],
            ),
            ("sudo CI=1 x", &["sudo", "CI=1", "x"], &["CI=1"]),
            (">g TZ=x y", &["TZ=x", "y"], &["TZ=x"]),
        ];
        assert_eq!(got.len(), want.len());
        let mut texts = Vec::new();
        segment_readings("ls 3<&0 x &>f y; <&$? a", &mut |s| {
            texts.push(s.text.to_owned())
        });
        assert_eq!(
            texts,
            [
                "ls 3<",
                "0 x &>f y",
                "0 x",
                ">f y",
                "x &>f y",
                "x",
                ">f y",
                "<",
                "$? a",
                "a",
                // The segments of the rewritten text.
                "ls 3< 0 x &>f y",
                "ls 3< 0 x",
                ">f y",
                "< $? a"
            ]
        );
        for ((text, words, assignments), (t, w, a)) in got.iter().zip(want) {
            assert_eq!(text, t);
            assert_eq!(words, w);
            assert_eq!(assignments, a);
        }
    }

    fn last_candidates(cmd: &str) -> Vec<String> {
        let all = resolve_all_for_guard(cmd);
        let tee_or_dd = |c: &&GuardCommand| ["tee", "dd"].contains(&c.command.program.as_str());
        let last = all.iter().rfind(tee_or_dd).unwrap();
        last.arg_candidates.last().unwrap().clone()
    }

    #[test]
    fn argument_candidates_end_at_an_unpaired_closer() {
        let cases: &[(&str, &[&str])] = &[
            ("tee /dev/null)", &["/dev/null"]),
            ("tee .env)", &[".env"]),
            ("tee .env`", &[".env"]),
            ("dd of=/etc)", &["of=/etc"]),
            ("tee \"/etc)\"", &["/etc)"]),
            (r"tee /etc\)", &["/etc)"]),
            (
                "tee /dev/null)/.git/config",
                &["/dev/null", "/dev/null)/.git/config"],
            ),
            ("tee ))", &[]),
            ("sudo -u root tee /etc)", &["/etc"]),
            ("A=1 tee /etc)", &["/etc"]),
            ("bash -c 'echo x | tee .env)'", &[".env"]),
        ];
        for (cmd, want) in cases {
            // A backtick without its end gives one more text of the line, with a `_`.
            let last = without_substitutions(|| last_candidates(cmd));
            assert_eq!(last, *want, "command: {cmd}");
        }
        // The last entry is of a text with a `_`, so the source text needs its own
        // check.
        let cmd = "tee $(mktemp)";
        let source = || without_substitutions(|| last_candidates(cmd));
        assert_eq!(without_rewrite(source), ["$(mktemp)"]);
        assert_eq!(last_candidates(cmd), ["_"]);
    }

    #[test]
    fn argument_candidates_do_not_change_the_public_result() {
        for cmd in [
            "tee /dev/null)",
            "tee .env)",
            "tee .env`",
            "dd of=/etc)",
            "tee \"/etc)\"",
            r"tee /etc\)",
            "tee $(mktemp)",
            "tee /dev/null)/.git/config",
            "tee ))",
            "sudo -u root tee /etc)",
            "A=1 tee /etc)",
            "bash -c 'echo x | tee .env)'",
            "$(ls a);rm x)",
            "sudo -s)",
            "env FOO=1)",
        ] {
            let guard = resolve_all_for_guard(cmd);
            let plain: Vec<ResolvedCommand> = guard.iter().map(|g| g.command.clone()).collect();
            assert_eq!(resolve_all(cmd), plain, "command: {cmd}");
            for g in &guard {
                assert_eq!(
                    g.arg_candidates.len(),
                    g.command.args.len(),
                    "command: {cmd}"
                );
            }
        }
        assert_eq!(resolve_all("tee .env)")[0].args, [".env)"]);
    }

    #[test]
    fn wrapper_without_a_program_is_the_program() {
        let cases: &[(&str, &str, &[&str])] = &[
            ("sudo -s", "sudo", &["-s"]),
            ("sudo -u root", "sudo", &["-u", "root"]),
            ("env FOO=1", "env", &["FOO=1"]),
            ("FOO=1 env", "env", &[]),
            ("nohup sudo -s", "sudo", &["-s"]),
            ("sudo env", "env", &[]),
            ("sudo rm x", "rm", &["x"]),
            ("sudo >out.txt", "sudo", &[]),
        ];
        for (seg, program, args) in cases {
            let r = resolve_command(seg).unwrap();
            assert_eq!(r.program, *program, "segment: {seg}");
            assert_eq!(r.args, *args, "segment: {seg}");
        }
        for seg in [">out.txt", "FOO=1", "FOO=1 >out.txt"] {
            assert!(resolve_command(seg).is_none(), "segment: {seg}");
        }
    }

    #[test]
    fn a_nested_split_value_keeps_the_main_reading() {
        let r = resolve_command("env -S '-S -u x rm -rf /'").unwrap();
        assert_eq!(r.program, "env");
    }

    #[test]
    fn many_wrappers_finish_in_linear_time() {
        let r = resolve_command(&"env ".repeat(100_000)).unwrap();
        assert_eq!(r.program, "env");
        assert!(r.args.is_empty());
    }

    fn programs(cmd: &str) -> Vec<String> {
        resolve_all(cmd).into_iter().map(|c| c.program).collect()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn readings_of_the_public_result() {
        let cases: &[(&str, &[&str])] = &[
            ("timeout 5s rm -rf /", &["rm"]),
            ("sudo --user root rm x", &["rm"]),
            ("echo 'id' | sudo -sp echo", &["echo", "sudo"]),
            ("sudo -e echo", &["sudo", "echo"]),
            ("env -S 'sh -c id' echo", &["sh", "id", "echo"]),
            ("env -a rm busybox -rf /", &["rm", "busybox"]),
        ];
        for (cmd, want) in cases {
            assert_eq!(programs(cmd), *want, "command: {cmd}");
        }
        assert!(programs("sudo --x bash -c 'rm -rf /'").contains(&"rm".to_string()));
    }

    #[test]
    fn arguments_follow_the_spec() {
        // The main state reads `a` as the program. The other states give `b`
        // and `rm`. `rm` is the first `rm` and the last entry.
        let all = resolve_all_for_guard("sudo --x a --x b rm -rf / >out");
        let by = |p: &str| all.iter().find(|g| g.command.program == p).unwrap();
        assert_eq!(
            by("a").command.args,
            strings(&["--x", "b", "rm", "-rf", "/"])
        );
        assert_eq!(by("a").command.redirects.len(), 1);
        assert!(by("b").command.args.is_empty());
        assert!(by("b").command.redirects.is_empty());
        assert!(by("b").arg_candidates.is_empty());
        assert_eq!(by("rm").command.args, strings(&["-rf", "/"]));
        assert_eq!(by("rm").command.redirects.len(), 1);
        for g in &all {
            assert_eq!(g.arg_candidates.len(), g.command.args.len());
        }
        // A shell that is not the main or the last entry keeps its `-c` and
        // the value of it.
        let all = resolve_all_for_guard("env -S 'bash -c id z' echo y");
        let bash = all.iter().find(|g| g.command.program == "bash").unwrap();
        assert_eq!(bash.command.args, strings(&["-c", "id"]));
        let echo = all.iter().find(|g| g.command.program == "echo").unwrap();
        assert_eq!(echo.command.args, strings(&["y"]));
        let all = resolve_all_for_guard("env -S 'bash -cid z' echo y");
        let bash = all.iter().find(|g| g.command.program == "bash").unwrap();
        assert_eq!(bash.command.args, strings(&["-cid"]));
    }

    #[test]
    fn the_last_entry_of_a_split_value_has_its_arguments() {
        let all = resolve_all("env -S '5 git push --force'");
        let last = all.last().unwrap();
        assert_eq!(last.program, "git");
        assert_eq!(last.args, strings(&["push", "--force"]));
        // A nested `-S` gives the same last entry.
        let all = resolve_all("env -S '-Stimeout 5 git push --force'");
        let last = all.last().unwrap();
        assert_eq!(last.program, "git");
        assert_eq!(last.args, strings(&["push", "--force"]));
    }

    #[test]
    fn each_c_part_of_a_split_value_gives_its_payload() {
        // `--x` is unknown, so it can take the first `sh`. Then the second `sh`
        // runs the word after the value.
        let names = command_names("env -S '--x sh -p -c sh -c' 'rm x'");
        assert!(names.iter().any(|n| n == "rm"), "{names:?}");
    }

    #[test]
    fn a_wrapper_in_a_split_value_keeps_the_main_reading() {
        // Each expected program is the result at f3faa610.
        for (line, want) in [
            ("env -S 'sudo rm x'", "env"),
            ("env -S 'sudo echo' echo", "echo"),
            ("env -S 'sudo -u' root rm x", "root"),
        ] {
            assert_eq!(resolve_command(line).unwrap().program, want, "{line}");
        }
        let all = resolve_all("env -S 'sudo git push --force'");
        assert_eq!(all.last().unwrap().program, "git");
        assert_eq!(all.last().unwrap().args, strings(&["push", "--force"]));
    }

    #[test]
    fn command_names_has_each_removed_wrapper_once() {
        assert_eq!(
            command_names("sudo -u root timeout 5 rm x"),
            ["sudo", "timeout", "rm"]
        );
    }

    #[test]
    fn resolve_command_gives_the_main_reading() {
        assert_eq!(prog("sudo --x rm y"), "rm");
        assert_eq!(prog("sudo -sp echo"), "sudo");
    }

    #[test]
    fn ampersand_parts_with_more_readings() {
        let names = programs("sudo -h h &>f rm x");
        assert!(names.contains(&"sudo".to_string()), "{names:?}");
        assert!(names.contains(&"rm".to_string()), "{names:?}");
    }

    #[test]
    fn legacy_program_is_the_old_result() {
        assert_eq!(
            legacy_program("sudo --user root rm x"),
            Some(("root".to_string(), strings(&["rm", "x"])))
        );
        assert_eq!(
            legacy_program("sudo -p '' rm x"),
            Some(("x".to_string(), Vec::new()))
        );
        assert_eq!(
            legacy_program("sudo -s"),
            Some(("sudo".to_string(), strings(&["-s"])))
        );
        assert_eq!(legacy_program(">f"), None);
    }

    #[test]
    fn many_unclear_wrapper_words_finish_in_linear_time() {
        let lines = |n: usize| {
            let long = "a".repeat(100 * n);
            vec![
                format!("sudo {}rm -rf /", "--x a ".repeat(n)),
                "sudo --x a ".repeat(n),
                format!("nice {}", "5 ".repeat(n)),
                format!("env --x {}-- rm -rf /", "-u A ".repeat(n)),
                format!("sudo {}", "--x bash -c 'rm x' ".repeat(n)),
                // Many shell readings share one long `-c` value.
                format!("sudo {}-c 'rm {}'", "--x bash ".repeat(n), long),
                format!("sudo {}-c'rm {}'", "--x bash ".repeat(n), long),
                // Many shell readings with many options. The last `-o` takes `-lc`,
                // so the first and the last line have no command text.
                format!("sudo {}-lc 'rm -rf /'", "--x bash -o ".repeat(n)),
                format!("bash {}-c 'rm x'", "-o a ".repeat(n)),
                format!("env -S '{}-lc rm'", "--x bash -o ".repeat(n)),
                // `-oo` takes `--x` and `zsh`, so each shell has the same text.
                format!("sudo {}a b -lc 'rm {}'", "--x zsh -oo ".repeat(n), long),
                format!("env -S '{}a b -lc rm'", "--x zsh -oo ".repeat(n)),
                "echo \"$(a)\" ".repeat(n),
                // Equal texts are read once, so these have a new text each time.
                (0..n).map(|i| format!("echo \"$(a{i})\" ")).collect(),
                (0..n)
                    .map(|i| format!("echo \"$(bash -c 'b{i}')\" "))
                    .collect(),
            ]
        };
        let n = 5_000;
        assert_linear(n, lines, resolve_all);
        for line in &lines(n) {
            let has_rm = line.contains("rm") && !line.contains("bash -o -lc");
            let all = resolve_all(line);
            assert!(!all.is_empty());
            let names = command_names(line);
            let guard = resolve_all_for_guard(line);
            if has_rm {
                assert!(all.iter().any(|c| c.program == "rm"));
                assert!(names.iter().any(|n| n == "rm"));
                assert!(guard.iter().any(|g| g.command.program == "rm"));
            }
            if line.ends_with("rm -rf /") {
                let rm = guard.iter().rfind(|g| g.command.program == "rm").unwrap();
                assert_eq!(rm.command.args, strings(&["-rf", "/"]));
            }
        }
    }

    #[test]
    fn many_later_split_values_stay_linear() {
        let line = format!("env -S '-a rm' {}y", "-S 'rm -x' ".repeat(100_000));
        let guard = resolve_all_for_guard(&line);
        let rm: Vec<_> = guard.iter().filter(|g| g.command.program == "rm").collect();
        assert!(rm.len() > 1);
        // The first `rm` gets the part of each later value once.
        assert_eq!(rm[0].extra_candidates.len(), 100_000);
        assert!(rm[1..].iter().all(|g| g.extra_candidates.is_empty()));
        let total: usize = guard
            .iter()
            .map(|g| g.arg_candidates.len() + g.extra_candidates.len())
            .sum();
        // uutils `env` gives the parts of each later value to the first `rm`.
        // This reading adds four parts for each value: two `rm` entries with
        // about two parts each. The total is 7 for each value.
        assert!(total <= 8 * 100_000, "{total}");
        // The public arguments have no extra parts.
        let all = resolve_all(&line);
        let first = all.iter().find(|c| c.program == "rm").unwrap();
        assert_eq!(first.args.len(), 2 * 100_000 + 1);
    }

    #[test]
    fn many_exact_split_values_stay_linear() {
        let lines = |n: usize| {
            let long = "a".repeat(40 * n);
            vec![
                format!("env {}", "-S '\"rm\" -x' ".repeat(n)),
                format!("env -S '{}'", "-a \"rm\" ".repeat(n)),
                format!("env -S \"{}\"", "-S 'rm -x' ".repeat(n)),
                format!("env -S \"{}\"", "-a rm -S '-a rm -x' ".repeat(n / 2)),
                // Many shells share one long command text.
                format!(
                    "env -S \"{}-c 'rm {long}'\"",
                    "-a sh -S '-a sh' ".repeat(n / 2)
                ),
                format!(
                    "env -S \"{}\" -c 'rm {long}'",
                    "-a sh -S '-a sh' ".repeat(n / 2)
                ),
                // Many shells, each with its own `-c` part.
                format!("env -S \"{}\"", "-a sh -S '-a sh -c rm' ".repeat(n / 2)),
                format!("env {} 'rm x'", "-S '-a \"sh\" -c' ".repeat(n)),
                // Each `--unset` has two readings.
                format!("env {}rm -rf /{}", "--unset ".repeat(n), " x".repeat(n)),
                format!("env -S '{}rm -rf /'", "--unset ".repeat(n)),
                format!("env {}", "--unset rm ".repeat(n)),
            ]
        };
        let n = 5_000;
        assert_linear(n, lines, resolve_all_for_guard);
        for line in &lines(n) {
            let shown = &line[..40];
            let guard = resolve_all_for_guard(line);
            assert!(guard.iter().any(|g| g.command.program == "rm"), "{shown:?}");
            let total: usize = guard
                .iter()
                .map(|g| g.arg_candidates.len() + g.extra_candidates.len())
                .sum();
            assert!(total <= 12 * n, "{total} for {shown:?}");
            let bytes: usize = guard
                .iter()
                .flat_map(|g| &g.command.args)
                .map(String::len)
                .sum();
            assert!(bytes <= 12 * line.len(), "{bytes} bytes for {shown:?}");
        }
    }

    #[test]
    fn a_chain_of_joined_split_forms_stays_linear() {
        for form in ["--S", "-S--S", "-i-S", "-S"] {
            let lines = |n: usize| {
                let chain = form.repeat(n);
                vec![
                    format!("env '{chain}rm -rf /'"),
                    format!("env -S '{chain}rm -rf /'"),
                    format!("env -S '{chain}rm' -rf /"),
                    format!("env -S '\"{chain}rm -rf /\"'"),
                ]
            };
            // A search for one byte in the rest of the chain is fast. So the
            // chain must be long to show such quadratic work.
            let n = 40_000;
            assert_linear(n, lines, resolve_all_for_guard);
            for line in &lines(n) {
                let guard = resolve_all_for_guard(line);
                assert!(guard.iter().any(|g| g.command.program == "rm"), "{form}");
            }
        }
    }

    #[test]
    fn a_later_exact_reading_gives_its_parts_to_the_first() {
        // `b` is in the value around the second `rm`, after the first `rm`.
        let line = r#"env -S "-a rm -S '-S \'-a rm -r\' b' c" d"#;
        let all = resolve_all_for_guard(line);
        let rm: Vec<_> = all.iter().filter(|g| g.command.program == "rm").collect();
        let extra: Vec<&str> = rm
            .iter()
            .flat_map(|g| g.extra_candidates.iter().flatten())
            .map(String::as_str)
            .collect();
        let last = all.last().unwrap();
        assert_eq!(last.command.program, "d", "{line}");
        assert_eq!(extra, ["-r", "b"], "{line}");
    }

    #[test]
    fn many_wrappers_in_split_values_give_linear_arguments() {
        let line = format!("env {}y", "-S 'sudo rm -x' ".repeat(100_000));
        let guard = resolve_all_for_guard(&line);
        assert!(guard.iter().any(|g| g.command.program == "rm"));
        let total: usize = guard
            .iter()
            .map(|g| g.arg_candidates.len() + g.extra_candidates.len())
            .sum();
        assert!(total <= 8 * 100_000, "{total}");
    }

    #[test]
    fn many_shell_option_values_stay_linear() {
        let line = format!("{}bash -c 'echo x'", "bash -o ".repeat(50_000));
        let start = std::time::Instant::now();
        assert!(!text_shell_reads_a_file_first(&line));
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "slow: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn argument_with_many_closers_finishes_in_linear_time() {
        let closers = ")".repeat(100_000);
        assert_eq!(last_candidates(&format!("tee /etc{closers}")), vec!["/etc"]);
    }

    #[test]
    fn redirect_with_many_closers_finishes_in_linear_time() {
        let closers = ")".repeat(100_000);
        assert!(targets(&format!("x >{closers}")).is_empty());
        assert_eq!(targets(&format!("x >/etc{closers}")), vec!["/etc"]);
    }

    #[test]
    fn redirect_closer_picks_the_first_inner_closer_and_the_right_backtick() {
        let cases: &[(&str, &[&str])] = &[
            ("(a $(b > /etc)x)y", &["/etc", "/etc)x)y"]),
            ("x > a`b`/c", &["a`b`/c"]),
            ("`x > /a`b`c`", &["/a`b`c"]),
            ("x > /a`b`", &["/a`b`"]),
            ("(a > /etc)x`y z`", &["/etc", "/etc)x`y"]),
        ];
        for (seg, want) in cases {
            assert_eq!(&targets(seg), want, "{seg}");
        }
    }

    /// All targets of one segment, in order.
    fn targets(seg: &str) -> Vec<String> {
        resolve_command(seg)
            .unwrap()
            .redirects
            .into_iter()
            .map(|r| r.target)
            .collect()
    }

    #[test]
    fn redirect_target_ends_at_an_unpaired_closer() {
        let cases: &[(&str, &[&str])] = &[
            ("ls $(find . 2>/dev/null)", &["/dev/null"]),
            ("(find . 2>/dev/null)", &["/dev/null"]),
            ("ls `find . 2>/dev/null`", &["/dev/null"]),
            ("echo $(cat x > /etc)", &["/etc"]),
            ("ls $(find . 2>/dev/null )", &["/dev/null"]),
            ("find . 2>/dev/null", &["/dev/null"]),
            ("$(a $(b 2>/dev/null))", &["/dev/null"]),
            ("$(a `b 2>/dev/null`)", &["/dev/null"]),
            ("(a 2>>/dev/null)", &["/dev/null"]),
            ("(a &>/dev/null)", &["/dev/null"]),
            ("$(echo x > \"/etc\"/passwd)", &["/etc/passwd"]),
            ("(echo x >)", &[]),
        ];
        for (seg, want) in cases {
            assert_eq!(&targets(seg), want, "{seg}");
        }
    }

    #[test]
    fn redirect_target_keeps_paired_quoted_and_escaped_closers() {
        let cases: &[(&str, &[&str])] = &[
            ("x > $(mktemp)", &["$(mktemp)"]),
            ("x > $(pwd)/.git/config", &["$(pwd)/.git/config"]),
            ("x > `pwd`/.git/config", &["`pwd`/.git/config"]),
            ("(x > $(mktemp))", &["$(mktemp)"]),
            ("x > '/etc)'", &["/etc)"]),
            ("x > \"/etc)\"", &["/etc)"]),
            (r"x > /etc\)", &["/etc)"]),
            ("x > '/etc`'", &["/etc`"]),
            (r"x > /etc\`", &["/etc`"]),
            (r"(x > /etc\))", &["/etc)"]),
        ];
        for (seg, want) in cases {
            assert_eq!(&targets(seg), want, "{seg}");
        }
    }

    #[test]
    fn text_joined_to_a_closer_also_reports_the_full_word() {
        let cases: &[(&str, &[&str])] = &[
            (
                "tee $(a 2>/dev/null)/.git/config",
                &["/dev/null", "/dev/null)/.git/config"],
            ),
            (
                "(x > $(a 2>/dev/null)/.env)",
                &["$(a", "/dev/null", "/dev/null)/.env"],
            ),
            ("x > /dev/tty`printf S0`", &["/dev/tty", "/dev/tty`printf"]),
            ("x > `pwd`/.git/`date +%s`", &["`pwd`/.git/`date"]),
        ];
        for (seg, want) in cases {
            assert_eq!(&targets(seg), want, "{seg}");
        }
    }

    #[test]
    fn redirect_closer_does_not_change_words_or_fd_dup() {
        let r = resolve_command("tee $(a 2>/dev/null)/b c").unwrap();
        assert_eq!(r.program, "tee");
        assert_eq!(r.args, vec!["$(a", "c"]);

        let r = resolve_command("ls $(a 2>&1)").unwrap();
        assert_eq!(
            r.redirects,
            vec![Redirect {
                op: RedirectOp::FdDup,
                target: String::new()
            }]
        );

        let programs: Vec<String> = resolve_all("$(ls 2>/dev/null);rm x")
            .into_iter()
            .map(|c| c.program)
            .collect();
        // The last `_` and `rm` are of the rewritten text. The last `ls` is of the
        // text of the substitution.
        assert_eq!(programs, vec!["$(ls", "ls", "rm", "_", "rm", "ls"]);
    }

    #[test]
    fn the_rules_for_cmd_exe() {
        let some = |l: &str| resolve_for_allow_on(l, Platform::Windows).is_some();
        for line in [
            "echo ' & del x & '",
            "echo \"a\"",
            r"dir C:\& del x",
            r"type src\a.rs",
            "echo ^& del x",
            "echo %PATH%",
            "echo !x!",
            "echo a\rdel x",
            "echo a\ndel x",
            "CI=1 echo y",
            "TZ=UTC",
            "cmd /c del x",
            "CMD.EXE /c x",
            "start x",
            "call x",
            "if exist x del x",
            "for %i in (x) do del x",
            "forfiles /c x",
            "powershell x",
            "pwsh x",
            "wmic x",
            "XARGS.EXE x",
            "Git.exe -c a=b log",
            // Each name of the list, also without a character of the list.
            "start.exe x",
            "CALL x",
            "IF x",
            "FOR x",
            "forfiles.exe x",
            "PowerShell.exe x",
            "PWSH x",
            "wmic.EXE x",
            "cmd.com x",
            "cmd.bat x",
            "start.cmd x",
            "echo a && cmd /c del",
            "sudo cmd /c del",
            // Each other rule compares the program name in the same way.
            "SUDO -s",
            "Sudo.exe -s",
            "DOAS x",
            "UNSET x",
            "FIND.EXE . -delete -exec x",
            "Fd.exe -x y",
            "READ x",
            "Declare x",
            "PRINTF -v x y",
            "Exit a[1]",
            "EVAL x",
            "eval.exe x",
            "BASH -c x",
            "bash.exe script",
            "Zsh.exe -c x",
            // A wrapper that is written in another way hides its program.
            "NICE xargs x",
            "Timeout.exe 5 xargs x",
            // An assignment word at each place, and in each comment reading.
            "timeout 5 CI=1 echo y",
            "nice CI=1 echo y",
            ">f CI=1 echo y",
            "echo a && TZ=UTC",
            "echo x #& CI=1 echo y",
            "echo x &>f CI=1 echo y",
            "bash -c CI=1",
            // The character check reads the line before a comment is removed.
            "echo x # it's",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "echo ok && dir",
            "type src/a.rs",
            "git status",
            "echo a | sort",
            "git.exe log",
            "echo a=b",
            "make CC=gcc",
        ] {
            assert!(some(line), "{line:?}");
        }
        // The same text on another host is not changed by these rules.
        assert!(resolve_for_allow_on("echo ' & del x & '", Platform::Other).is_some());
        assert!(resolve_for_allow_on("CI=1 echo y", Platform::Other).is_some());
        for line in [
            "start x",
            "cmd /c x",
            "SUDO -s",
            "XARGS.EXE x",
            "EVAL x",
            "NICE xargs x",
            "Git.exe -c a=b log",
        ] {
            assert!(
                resolve_for_allow_on(line, Platform::Other).is_some(),
                "{line:?}"
            );
        }
    }

    /// The programs that the Windows check gives for a line in which `cmd.exe`
    /// splits words in another way than sh. Each program that `cmd.exe` runs
    /// after a separator must be in the list, or the result must be `None`.
    #[test]
    fn the_programs_that_the_windows_check_gives() {
        let programs = |l: &str| {
            resolve_for_allow_on(l, Platform::Windows)
                .map(|c| c.into_iter().map(|c| c.program).collect::<Vec<_>>())
        };
        // `cmd.exe` does not read `#` as a comment.
        let got = programs("echo x # & del x");
        assert!(
            got.as_ref().is_none_or(|p| p.iter().any(|p| p == "del")),
            "{got:?}"
        );
        // `,`, `;`, `=` and `@`: see the report of SMA-1003.
        assert_eq!(
            programs("git,-c,a=b,log"),
            Some(vec!["git,-c,a=b,log".into()])
        );
        assert_eq!(programs("@del x"), Some(vec!["@del".into()]));
        assert_eq!(programs("echo;del x"), None);
        // A `/` that joins a switch to a name is a named limit too.
        assert_eq!(programs("cmd/c del x"), Some(vec!["cmd/c".into()]));
        assert_eq!(programs("start/b x"), Some(vec!["start/b".into()]));
        assert_eq!(programs("if/i x"), Some(vec!["if/i".into()]));
    }

    /// `cmd.exe` ends a word and a redirect target at other places than sh.
    #[test]
    fn the_separators_of_cmd_exe() {
        let win = |l: &str| resolve_for_allow_on(l, Platform::Windows);
        let other = |l: &str| resolve_for_allow_on(l, Platform::Other);
        // A delimiter ends a redirect target, and the rest is the command.
        for line in [
            ">f,del echo",
            ">f=del echo x",
            "2>f,del echo",
            "<f,del echo",
            "> f,del echo",
            ">\tf,del echo",
            ">>f,del echo",
            "echo a & >f,calc",
            "echo a & >f,echo x>c",
            "echo x > a,b",
            "echo x > a=b",
            ">&2,del echo",
            ">&2del echo",
            "echo x <&0,del",
            "echo x >&12",
            "echo x 2>&1-",
            ">f\u{b}del echo",
            ">f\u{c}del echo",
            ">f\u{a0}del echo",
            "echo\u{a0}x",
            "echo a\u{1}b",
            "echo a\u{7f}",
            "echo a\u{85}b",
        ] {
            assert!(win(line).is_none(), "{line:?}");
        }
        // `cmd.exe` reads a `)` as text when no `(` is open, so it does not end a
        // redirect target.
        for line in [
            ">f),del echo",
            ">f)=del echo x",
            "2>f),del echo",
            "echo a & >f),calc",
            ">&2),del echo",
            ">f(,del echo",
            "(echo x 2>&1)",
        ] {
            assert!(win(line).is_none(), "{line:?}");
        }
        // A `(` at the start of a command is an unread form, on each platform.
        for line in ["(echo x > f)", "(echo x 2>&1 )"] {
            assert!(win(line).is_none(), "{line:?}");
            assert!(other(line).is_none(), "{line:?}");
        }
        // A `)` in a redirect target with no `,` or `=` after it stays permitted.
        for line in ["echo x >f)", "echo x >f)del", "echo x) >f"] {
            let programs: Vec<String> = win(line)
                .unwrap_or_else(|| panic!("must be Some: {line:?}"))
                .into_iter()
                .map(|c| c.program)
                .collect();
            assert_eq!(programs, ["echo"], "{line:?}");
        }
        for line in [
            "cut -d , -f 1,2 f > out",
            "git log --format=x > out",
            "echo x 2>&1",
            "echo a 2>&1 | sort",
            "echo x >&2&echo y",
            "echo x 2>&1>out",
            "echo\tx >\tout",
            "echo a,b c=d >out",
        ] {
            assert!(win(line).is_some(), "{line:?}");
        }
        for line in [">f,del echo", "echo x > a=b", ">&2,del echo", "echo\u{a0}x"] {
            assert!(other(line).is_some(), "{line:?}");
        }
        // `;` is no command separator: the words after it go to the first
        // program.
        for line in [
            "git fetch . ;echo --upload-pack=calc",
            "git clone . ;echo --upload-pack=calc",
            "git ls-remote -o ;echo --upload-pack=calc .",
            "find . ;echo -exec del x",
            "echo a; echo b",
            "echo x ;",
        ] {
            assert!(win(line).is_none(), "{line:?}");
            assert!(other(line).is_some(), "{line:?}");
        }
        // The other programs of Windows that run a command.
        for line in [
            "wsl x",
            "WSL.EXE x",
            "runas x",
            "schtasks x",
            "conhost x",
            "Conhost.exe x",
        ] {
            assert!(win(line).is_none(), "{line:?}");
            assert!(other(line).is_some(), "{line:?}");
        }
        // A part after a `:` can name `.git`, as in a path of a drive.
        for line in ["echo x >C:.git/hooks/x", "echo x >C:.git./hooks/x"] {
            assert!(win(line).is_none(), "{line:?}");
            assert!(other(line).is_some(), "{line:?}");
        }
    }

    /// The redirect check reads each part of the line once.
    #[test]
    fn the_redirect_check_for_cmd_exe_is_not_quadratic() {
        let many = 200_000;
        let lines = [
            format!("echo x {}", ">".repeat(many)),
            format!("echo x {}f", "> ".repeat(many)),
            format!("echo x {}", ">          ".repeat(many / 10)),
            format!("echo x {}", ">&1 ".repeat(many / 4)),
            format!("echo x >{}", "f".repeat(many)),
        ];
        let start = std::time::Instant::now();
        for line in &lines {
            assert!(!cmd_exe::reads_the_text_in_another_way(
                line,
                Platform::Windows
            ));
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn the_windows_spellings_of_git_dir_and_set_for_cmd_exe() {
        let win = |l: &str| resolve_for_allow_on(l, Platform::Windows);
        let other = |l: &str| resolve_for_allow_on(l, Platform::Other);
        // Windows can read each of these as `.git`.
        for line in [
            "echo x >.git./hooks/x",
            "echo x >.git../hooks/x",
            "echo x >git~1/hooks/x",
            "echo x >GIT~2/hooks/x",
            "echo x >.git::$INDEX_ALLOCATION/hooks/x",
            "echo x >a/.Git:s/x",
            "echo x >>.git./x",
            "git add .git./x",
            "git diff --no-index a b=git~1/x",
            "git show HEAD:.git./x",
        ] {
            assert!(win(line).is_none(), "{line:?}");
        }
        for line in [
            "echo x >.github/x",
            "echo x >.gitignore",
            "echo x >x.git",
            "echo x >git",
            "git clone https://h/r.git",
            "git diff HEAD~1",
            "git status",
        ] {
            assert!(win(line).is_some(), "{line:?}");
        }
        // On another platform, the `.git` test keeps its result.
        for line in ["echo x >.git./hooks/x", "echo x >git~1/hooks/x"] {
            assert!(other(line).is_some(), "{line:?}");
        }

        // `set`, `setx` and `path` change a variable.
        for line in [
            "set",
            "set PATH=.&& git status",
            "SET x",
            "setx PATH x",
            "Setx.exe PATH x",
            "path .&& git status",
            "PATH x",
            "echo a && set x",
        ] {
            assert!(win(line).is_none(), "{line:?}");
        }
        assert!(win("echo set setx path").is_some());
        for line in ["set x", "setx PATH x", "path x"] {
            assert!(other(line).is_some(), "{line:?}");
        }

        // The redirect forms that `cmd.exe` can read in another way.
        for line in [
            "echo x >&del",
            "echo x >& del y",
            "echo x >&-",
            "echo x >&",
            "echo x <&del",
            "echo x <& 0",
            "echo x >|del y",
            "echo x 2>| f",
            "cat <>f",
            "echo x >&2 >&f",
        ] {
            assert!(win(line).is_none(), "{line:?}");
        }
        for line in ["echo x 2>&1", "echo x >&2", "cat <&0", "echo x 2>&1 | sort"] {
            assert!(win(line).is_some(), "{line:?}");
        }
        for line in ["echo x >& del y", "echo x >|del y", "cat <>f"] {
            assert!(other(line).is_some(), "{line:?}");
        }
        // `cmd.exe` reads `&>` as `&` and then `>`.
        for line in ["echo x &>f del y", "echo x &>>f del y", "echo x &> f del y"] {
            let got = win(line);
            assert!(
                got.as_ref()
                    .is_none_or(|c| c.iter().any(|c| c.program == "del")),
                "{line:?}: {got:?}"
            );
        }
    }

    #[test]
    fn resolve_for_allow_refuses_unread_forms() {
        for line in [
            "echo $(env)",
            "echo a; A=`env`",
            "bash -c 'echo $(env)'",
            "sh -c \"bash -c 'echo \\$(env)'\"",
            "let x",
            "[[ x -eq 0 ]]",
            "declare -i y=x",
            "typeset -i y=x",
            "local y",
            "printf -v 'a[$(env)]' x",
            "test -v 'a[$(env)]'",
            "[ -v 'a[$(env)]' ]",
            "read 'a[$(env)]'",
            "printf '[%s]' x",
            "unset 'a[1]'",
            "export x",
            "readonly x",
            "mapfile x",
            "readarray x",
            "getopts a x",
            "wait -p x",
            "read x",
            "printf -v x %s y",
            "for RANDOM in 1; do :; done",
            "select x in a; do :; done",
            "n=OPT; read \"${n}IND\"",
            "env 'BASH_FUNC_echo%%=() { env; }' bash -c echo",
            "env FOO=1 echo x",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
    }

    #[test]
    fn resolve_for_allow_keeps_plain_lines() {
        for line in [
            "echo x",
            "echo '$(env)'",
            "[ -f x ]",
            "test -f x",
            "printf '%s\\n' x",
            "bash -c 'echo x'",
        ] {
            let got = sh_allow(line).unwrap_or_else(|| panic!("must be Some: {line:?}"));
            assert_eq!(got, resolve_all(line), "{line:?}");
        }
    }

    /// The allow check must not use the new command texts of a shell.
    #[test]
    fn shell_option_forms_are_still_refused_for_allow() {
        for line in [
            "bash -c -e 'touch c'",
            "bash -lc 'echo x'",
            "bash +c 'echo x'",
        ] {
            assert!(sh_allow(line).is_none(), "{line}");
        }
    }

    /// Wrap `inner` in `n` levels of `sh -c '…'`, with POSIX single quotes.
    fn nest_shell_c(inner: &str, n: usize) -> String {
        let mut s = inner.to_owned();
        for _ in 0..n {
            s = format!("sh -c '{}'", s.replace('\'', "'\\''"));
        }
        s
    }

    #[test]
    fn resolve_for_allow_refuses_payloads_past_the_depth_limit() {
        // The scan and the program rules find nothing at any level of these
        // lines. Only the depth limit decides.
        assert!(sh_allow("bash -c 'echo x'").is_some());
        assert!(sh_allow(&nest_shell_c("echo x", 1)).is_some());
        assert!(sh_allow(&nest_shell_c("echo x", MAX_REENTRY_DEPTH)).is_some());
        assert!(sh_allow(&nest_shell_c("echo x", MAX_REENTRY_DEPTH + 1)).is_none());
        assert!(sh_allow(&nest_shell_c("echo x", 5)).is_none());
        // A literal line, 5 deep, with quotes of different kinds.
        let five = "bash -c \"bash -c \\\"bash -c 'bash -c \\\\\\\"bash -c echo\\\\\\\"'\\\"\"";
        assert!(sh_allow(five).is_none(), "{five}");
    }

    #[test]
    fn resolve_for_allow_checks_a_payload_that_resolve_all_does_not_follow() {
        // `resolve_all` stops at the depth limit. The text of the deepest
        // payload holds `$(env)` in quotes, so only a check of that payload
        // finds it.
        let deep = nest_shell_c("echo '$(env)'", MAX_REENTRY_DEPTH + 1);
        assert!(sh_allow(&deep).is_none(), "{deep}");
        let at_limit = nest_shell_c("echo $(env)", MAX_REENTRY_DEPTH);
        assert!(sh_allow(&at_limit).is_none(), "{at_limit}");
    }

    #[test]
    fn resolve_for_allow_refuses_names_that_the_text_does_not_show() {
        for line in [
            // bash reads `-vNAME` as `-v NAME`, and the format makes the
            // `[`, the `$` and the parentheses. The text has none of them.
            "printf -vRANDOM 'a\\x5b\\x24\\x28env\\x29]'",
            "printf -''vRANDOM 'a\\x5b\\x24\\x28env\\x29]'",
            "printf \"-v\"RANDOM 'a\\x5b\\x24\\x28env\\x29]'",
            "printf \\-vRANDOM 'a\\x5b\\x24\\x28env\\x29]'",
            // A glob, a brace or a variable can give a name with a `[`.
            "test -v *",
            "[ -v * ]",
            "printf -v * x",
            "printf ?vRANDOM 'a\\x5b\\x24\\x28env\\x29]'",
            "printf -{vRANDOM,-} 'a\\x5b\\x24\\x28env\\x29]'",
            "test -v \"$HOME\"",
            "unset $x",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
    }

    #[test]
    fn resolve_for_allow_refuses_a_c_option_in_a_cluster() {
        // `shell_c_payload` does not find the payload of `-lc` or `-ce`.
        for line in [
            "bash -lc 'echo $(env)'",
            "bash -ce 'echo $(env)'",
            "sh -ec 'echo $(env)'",
            "zsh -xc 'echo $(env)'",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
        assert!(sh_allow("ls -lc x").is_some());
    }

    #[test]
    fn resolve_for_allow_reads_the_text_without_line_continuations() {
        for line in [
            "printf -\\\nvRANDOM 'a\\x5b\\x24\\x28touch c\\x29]'",
            "bash -c 'printf -\\\nvRANDOM '\\''a\\x5b\\x24\\x28touch c\\x29]'\\'''",
            "bash -x\\\nc 'echo $(touch c)'",
            "bash -\\\nlc 'echo $(touch c)'",
            "bash -l\\\nc 'echo $(touch c)'",
            "sh -x\\\nc 'echo $(touch c)'",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
    }

    #[test]
    fn resolve_for_allow_refuses_programs_that_hide_a_command() {
        for line in [
            "time touch c",
            "coproc touch c; wait",
            "jobs -x touch c",
            "compgen -W '$(touch c)' x",
            "case x in x) touch c;; esac",
            "if true; then touch c; fi",
            "{ touch c; }",
            "! touch c",
            "eval 'touch c'",
            "exec touch c",
            "builtin echo x",
            "command echo x",
            "while false; do touch c; done",
            "trap 'touch c' EXIT",
            "source f",
            ". f",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
    }

    #[test]
    fn resolve_for_allow_refuses_a_shell_without_a_payload() {
        for line in [
            "echo env | bash",
            "bash script.sh",
            "sh",
            "bash -c -e 'touch c'",
            "bash -c +e 'touch c'",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
        assert!(sh_allow("bash -c 'echo x'").is_some());
    }

    #[test]
    fn resolve_for_allow_text_shell_check_is_not_quadratic() {
        for unit in [
            "bash -c x; ",
            "bash -e ",
            "bash -O x ",
            "printf x; ",
            "test x; ",
        ] {
            let line = unit.repeat(5_000);
            let start = std::time::Instant::now();
            let _ = sh_allow(&line);
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "slow on {unit:?}"
            );
        }
    }

    #[test]
    fn resolve_for_allow_refuses_a_shell_or_a_hider_written_as_a_path() {
        for line in [
            "/bin/bash -c 'echo $(touch c)'",
            "/usr/bin/bash -c 'read a[1]'",
            "sudo /bin/sh -c 'echo $(touch c)'",
            "/bin/bash script.sh",
            "/usr/bin/time touch c",
            "/usr/bin/env x",
            "./bash -c 'echo x'",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
        assert!(sh_allow("/bin/ls x").is_some());
    }

    #[test]
    fn resolve_for_allow_refuses_a_script_before_the_c_word() {
        for line in [
            "bash script.sh -c 'echo x'",
            "bash f -c x",
            "bash -e f -c x",
            "sh f -c x",
            "bash -- f -c x",
            "bash -- -c x",
            // A lone `-` ends the options, as `--` does.
            "bash - -c echo",
            "sh - -c echo",
            "dash - -c echo",
            // A login shell reads a profile file before the payload.
            "bash -l -c :",
            "bash --login -c :",
            "bash --interactive -c :",
            "bash -lc :",
            "sh -l -c :",
            "dash -l -c :",
            "sudo -h a -h bash -l -c x",
            "sudo -u x bash f -c x",
            // `-i` reads the rc file, also an `--rcfile` file.
            "bash --rcfile f -i -c true",
            "bash -i -c true",
            "bash -ei -c true",
            // `resolve_all` keeps only `-c x` for the shell entry here.
            "sudo -h a -h bash f -c x",
            "sudo -h a -h bash -- -c x",
            "sudo -h a -h bash -i -c x",
            // The unknown option `-h a` also gives the program `sudo` (SMA-1015).
            "sudo -h a -h bash -c 'echo x'",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
        for line in [
            "bash -O extglob -c 'echo x'",
            "bash -o pipefail -c 'echo x'",
            "bash +O extglob -c 'echo x'",
            "bash -e -c 'echo x'",
            "sudo bash -c 'echo x'",
        ] {
            let got = sh_allow(line).unwrap_or_else(|| panic!("must be Some: {line:?}"));
            assert_eq!(got, resolve_all(line), "{line:?}");
        }
    }

    #[test]
    fn resolve_for_allow_refuses_a_payload_that_the_outer_shell_expands() {
        // The outer shell expands the payload word before the inner shell
        // parses it. The text of the payload is then not the text that runs.
        for line in [
            "X='$(touch c)'; bash -c \"echo $X\"",
            "echo x > 'echo $(touch c)'; bash -c echo\\ *",
            "bash -c \"$@\"",
            "bash -c \"$1\"",
            "set -- -c 'touch c'; bash \"$@\"",
            "bash -c echo\\ ?",
            "bash -c echo\\ [a]",
            "bash -c {echo,x}",
            "bash -c ~/x",
            "bash -c \"echo ${HOME}\"",
            "bash -c \"echo '$X'\"",
            "echo x # it's\nbash -c \"echo $X\"",
            "sh -c 'bash -c \"echo $X\"'",
            "sudo bash -c \"echo $X\"",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
        for line in [
            "bash -c 'echo $HOME'",
            "bash -c 'echo *'",
            "bash -c \"echo x\"",
            "bash -c \"echo *\"",
            "bash -c 'echo \"$HOME\"'",
        ] {
            let got = sh_allow(line).unwrap_or_else(|| panic!("must be Some: {line:?}"));
            assert_eq!(got, resolve_all(line), "{line:?}");
        }
    }

    #[test]
    fn resolve_for_allow_refuses_the_zsh_arithmetic_sinks() {
        for line in [
            // zsh parameter flags before a subscript.
            "x='a[$(touch c)]'; a=12; echo $=a[x]",
            "x='a[$(touch c)]'; a=12; echo $~a[x]",
            "x='a[$(touch c)]'; a=12; echo $^a[x]",
            "x='a[$(touch c)]'; a=12; echo $+a[x]",
            "x='a[$(touch c)]'; a=12; echo $#a[x]",
            "x='a[$(touch c)]'; a=12; echo \"$=a[x]\"",
            // zsh integer specials evaluate the value as arithmetic.
            "a=12; SHLVL='a[$(touch c)]'; echo",
            "a=12; x='a[$(touch c)]'; SECONDS=x",
            "set -- 'a[$(touch c)]'; a=12; SECONDS=$1",
            "SECONDS=x",
            "SHLVL=x",
            "COLUMNS=x",
            "LINES=x",
            "HISTSIZE=x",
            "SAVEHIST=x",
            "KEYTIMEOUT=x",
            "LISTMAX=x",
            "MAILCHECK=x",
            "ERRNO=x",
            "TRY_BLOCK_ERROR=x",
            "TRY_BLOCK_INTERRUPT=x",
            "ZLE_RPROMPT_INDENT=x",
            "FUNCNEST=x",
            "EGID=x",
            "EUID=x",
            "GID=x",
            "UID=x",
            // zsh evaluates the argument of these builtins as arithmetic.
            "a=12; exit 'a[$(touch c)]'",
            "set -- 'a[$(touch c)]'; a=12; exit $1",
            "shift 'a[1]'",
            "break 'a[1]'",
            "continue 'a[1]'",
            "return 'a[1]'",
            "logout 'a[1]'",
            "bye 'a[1]'",
            "exit $x",
            "exit *",
            // zsh runs `$READNULLCMD` for a redirect with no command.
            "echo 'touch c' > f; READNULLCMD=sh; < f",
            "NULLCMD=sh",
            // zsh builtins that assign to a name.
            "integer y=x",
            "float y=x",
            "private y=x",
            "vared x",
            "getln x",
            "zformat -a x y z:w",
            "zparseopts -a x y",
            "zregexparse x y z",
            "set -A 'a[$(touch c)]' 1",
            "print -v 'a[$(touch c)]' x",
            "print -vRANDOM x",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
        for line in ["exit", "exit 1", "set -e", "print x", "shift"] {
            let got = sh_allow(line).unwrap_or_else(|| panic!("must be Some: {line:?}"));
            assert_eq!(got, resolve_all(line), "{line:?}");
        }
    }

    #[test]
    fn resolve_for_allow_refuses_a_zsh_glob_qualifier_from_a_value() {
        // zsh GLOB_SUBST reads the value as a glob, and the glob qualifier
        // `(e:…:)` runs code.
        for line in [
            "x='/(e:touch c:)'; echo $~x",
            "x='/(e:touch c:)'; echo $^~x",
            "x='/(e:touch c:)'; echo \"$~x\"",
            "zsh -c 'echo $~1' _ '/(e:touch c:)'",
            "x='/(e:touch c:)' zsh -c 'echo $~x'",
            "zsh -c 'x=/\\(e:touch\\ c:\\); echo $~x'",
            "zsh -o globsubst -c 'x=/\\(e:touch\\ c:\\); echo $x'",
            "zsh -o GLOB_SUBST -c 'echo $1' _ '/(e:touch c:)'",
            "zsh +o noglobsubst -c 'echo $1' _ '/(e:touch c:)'",
            "zsh --globsubst -c 'echo $1' _ '/(e:touch c:)'",
            "zsh --glob-subst -c 'echo $1' _ '/(e:touch c:)'",
            "zsh -o globsubst -c 'echo $1' _ '/(e:touch c:)'",
            "zsh -f -c 'echo x'",
            "sudo zsh -o globsubst -c 'echo x'",
            "zsh -c 'setopt globsubst; echo $1' _ '/(e:touch c:)'",
            "zsh -c 'unsetopt noglobsubst; echo $1' _ '/(e:touch c:)'",
            // An option after `-c` also turns on GLOB_SUBST. This line asks
            // because `-o` takes the payload place; keep it so.
            "zsh -c -o globsubst 'echo $1' _ '/(e:touch c:)'",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
        // Each zsh line gives `None` (see the startup file test below), so
        // only the bash line is permitted here.
        assert!(sh_allow("zsh -c 'echo $1' _ x").is_none());
        let line = "bash -o pipefail -c 'echo x'";
        let got = sh_allow(line).unwrap_or_else(|| panic!("must be Some: {line:?}"));
        assert_eq!(got, resolve_all(line), "{line:?}");
    }

    #[test]
    fn resolve_for_allow_refuses_a_zsh_which_reads_a_startup_file_first() {
        // zsh reads `$ZDOTDIR/.zshenv` (by default `$HOME/.zshenv`) before
        // its payload, also when it is not interactive. An earlier command can
        // write code into that file.
        for line in [
            "zsh -c 'echo x'",
            "zsh -c :",
            "printf 'touch c' > ~/.zshenv; zsh -c :",
            "printf 'touch c' > .zshenv; HOME=. zsh -c :",
            "sudo zsh -c 'echo x'",
            "nice zsh -c 'echo x'",
            "'zsh' -c :",
            "bash -c 'zsh -c :'",
            "echo x | zsh -c 'cat'",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
        // The word `zsh` as an argument is not a zsh run.
        assert!(sh_allow("echo zsh").is_some());
    }

    #[test]
    fn resolve_for_allow_refuses_more_programs_that_hide_a_command() {
        for line in [
            "alias echo='touch c'\necho x",
            "hash -p /usr/bin/touch ls; ls c",
            "repeat 1 touch c",
            "emulate sh -c 'touch c'",
            "noglob touch c",
            "nocorrect touch c",
            "- touch c",
            "zstyle -e x y 'touch c'",
            "zmodload zsh/datetime",
            "autoload -U x",
            "sched +0 touch c",
        ] {
            assert!(sh_allow(line).is_none(), "must be None: {line:?}");
        }
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;

    #[test]
    fn splits_on_control_operators() {
        assert_eq!(
            split_operators("echo ok && rm -rf ."),
            vec!["echo ok", "rm -rf ."]
        );
        assert_eq!(split_operators("a; b | c || d"), vec!["a", "b", "c", "d"]);
        assert_eq!(split_operators("a |& b"), vec!["a", "b"]);
        assert_eq!(split_operators("a &\nb"), vec!["a", "b"]);
    }

    #[test]
    fn does_not_split_redirection_ampersands() {
        // 2>&1, >&2, &>file must NOT split on their '&'.
        assert_eq!(split_operators("cmd 2>&1"), vec!["cmd 2>&1"]);
        assert_eq!(split_operators("cmd >&2"), vec!["cmd >&2"]);
        assert_eq!(split_operators("cmd &>file"), vec!["cmd &>file"]);
    }

    #[test]
    fn a_clobber_or_ampersand_redirect_does_not_split() {
        let cases: &[(&str, &[&str])] = &[
            ("echo x | tee y", &["echo x", "tee y"]),
            ("a>b|c", &["a>b", "c"]),
            ("cmd 2>&1|tee y", &["cmd 2>&1", "tee y"]),
            ("echo \\>|cat", &["echo \\>", "cat"]),
            ("echo \">\"|cat", &["echo \">\"", "cat"]),
            ("echo \\>& cat", &["echo \\>", "cat"]),
            ("echo x >|f", &["echo x >|f"]),
            ("echo x 2>|f", &["echo x 2>|f"]),
            ("echo x >&f", &["echo x >&f"]),
            ("echo x >|f|cat", &["echo x >|f", "cat"]),
            ("echo x &>|f", &["echo x &>|f"]),
            ("cmd &>file", &["cmd &>file"]),
            ("|a", &["a"]),
            ("make >out.log 2>&1 &", &["make >out.log 2>&1"]),
            ("echo x >&2 && ls", &["echo x >&2", "ls"]),
            ("echo 'a >| b'", &["echo 'a >| b'"]),
        ];
        for (cmd, want) in cases {
            assert_eq!(split_operators(cmd), *want, "command: {cmd}");
        }
    }

    #[test]
    fn does_not_split_inside_quotes() {
        assert_eq!(split_operators("echo 'a && b'"), vec!["echo 'a && b'"]);
        assert_eq!(split_operators("echo \"x ; y\""), vec!["echo \"x ; y\""]);
    }

    #[test]
    fn backslash_escapes_an_operator() {
        assert_eq!(split_operators(r"echo a\;b"), vec![r"echo a\;b"]);
    }

    #[test]
    fn empty_and_whitespace_yield_no_segments() {
        assert!(split_operators("").is_empty());
        assert!(split_operators("   ").is_empty());
    }

    #[test]
    fn escaped_quote_inside_double_quotes_does_not_split() {
        assert_eq!(
            split_operators("echo \"foo\\\"bar; baz\""),
            vec!["echo \"foo\\\"bar; baz\""]
        );
    }
}

#[cfg(test)]
mod resolve_all_tests {
    use super::substitutions::without_substitutions;
    use super::*;

    fn programs(cmd: &str) -> Vec<String> {
        resolve_all(cmd).into_iter().map(|c| c.program).collect()
    }

    #[test]
    fn flattens_compound_commands() {
        assert_eq!(programs("echo ok && rm -rf ."), vec!["echo", "rm"]);
    }

    #[test]
    fn recurses_into_shell_c() {
        assert!(programs("bash -c 'rm -rf /'").contains(&"rm".to_string()));
        assert!(programs("sh -c \"echo hi && rm x\"").contains(&"rm".to_string()));
    }

    /// Only the deny checks read the text before a closer of a name.
    #[test]
    fn a_closer_in_a_name_changes_only_the_deny_names() {
        let names = command_names("(reboot)");
        assert_eq!(names, ["(reboot)", "(reboot", "reboot)", "reboot"]);
        assert!(resolve_for_allow("(reboot)").is_none());
        assert_eq!(resolve_all("tee a)")[0].args, ["a)"]);
        // The allow check reads the names without the new ones.
        // On Windows, the check refuses each line with a `"`.
        assert!(resolve_for_allow_on("\"exec)\" x", Platform::Other).is_some());
        // A quoted `)` is a part of the name.
        assert_eq!(command_names("'docker)' x"), ["docker)"]);
    }

    #[test]
    fn command_names_stay_linear_with_many_closers() {
        super::linear_time::assert_linear(
            16_000,
            |n| vec![format!("a{}", ")".repeat(n)), "a) x;".repeat(n / 4)],
            command_names,
        );
        // Each item of the stack of openers and cases.
        let repeated = [
            "(",
            "`",
            "case x in ",
            "(case x in ",
            "esac ",
            "x(",
            "[[ ",
            "[[ x(",
            "[[ $(",
            "]] ",
        ];
        super::linear_time::assert_linear(
            16_000,
            |n| {
                let line = |text: &str| format!("{} a)", text.repeat(n / text.len()));
                let lines = |text: &str| [line(text), line(&format!("{text};"))];
                repeated.iter().flat_map(|text| lines(text)).collect()
            },
            command_names,
        );
    }

    #[test]
    fn command_names_include_the_removed_wrappers() {
        let cases: &[(&str, &[&str])] = &[
            ("sudo -s", &["sudo"]),
            ("nohup sudo -s", &["nohup", "sudo"]),
            ("sudo sudo -s", &["sudo", "sudo"]),
            ("sudo rm x; ls", &["sudo", "rm", "ls"]),
            ("bash -c 'sudo -s'", &["bash", "sudo"]),
            (">out.txt; FOO=1", &[]),
            // The wrapper counts also in a segment that looks like markup.
            (
                "echo a | </dev/null sudo -s A=${x%</x>;*}",
                &["echo", "sudo", "*}", "echo", "sudo"],
            ),
        ];
        for (cmd, want) in cases {
            let names = command_names(cmd);
            assert_eq!(names, *want, "command: {cmd}");
            for program in programs(cmd) {
                assert!(names.contains(&program), "command: {cmd}");
            }
        }
    }

    #[test]
    fn an_ampersand_redirect_is_read_both_ways() {
        // A line with a substitution gives its commands again, from the rewritten
        // text, and then the commands of the substitution.
        let cases: &[(&str, &[&str])] = &[
            ("echo x &>f rm y", &["echo", "rm"]),
            ("echo x&>f rm y", &["echo", "rm"]),
            ("echo x &>>f rm y", &["echo", "rm"]),
            ("echo x &>|f rm y", &["echo", "rm"]),
            ("echo x &>f sudo -s", &["echo", "sudo"]),
            ("echo a &>f b &>g c", &["echo", "b", "c"]),
            (
                "echo x &>log_$(date +%s) rm y",
                &["echo", "rm", "echo", "rm", "date"],
            ),
            ("echo $(a &>f rm y) z", &["echo", "rm", "echo", "a", "rm"]),
            ("bash -c 'echo x' &>f rm y", &["bash", "echo", "rm"]),
            ("echo x &>f bash -c 'rm y'", &["echo", "bash", "rm"]),
            ("echo $(a &>/dev/null) x", &["echo", "echo", "a"]),
            ("echo `a &>/dev/null` x", &["echo", "echo", "a"]),
            (
                "echo `a &>/dev/null` `b &>/dev/null` x",
                &["echo", "echo", "a", "b"],
            ),
            ("echo x &>f", &["echo"]),
            ("echo x &> b_$(date +%s).log", &["echo", "echo", "date"]),
            ("echo x &> b_`date +%s`.log", &["echo", "echo", "date"]),
            ("echo x &>f # quiet", &["echo"]),
            ("echo x &>f 2>&1 # quiet", &["echo"]),
            ("echo x # c &>f rm y", &["echo", "rm"]),
            // A wrapper alone before the `&>` is a command in dash. Both
            // readings give the program after it.
            ("sudo -s &>f echo x", &["sudo", "echo", "sudo", "echo"]),
            ("sudo &>f rm x", &["rm", "sudo", "rm"]),
            ("sudo rm x &>f", &["rm"]),
            ("env FOO=1 &>f", &["env", "env"]),
            ("grep \"a&>b\" f", &["grep"]),
            ("echo \\&\\>f rm y", &["echo"]),
        ];
        for (cmd, want) in cases {
            assert_eq!(programs(cmd), *want, "command: {cmd}");
        }
        assert_eq!(
            command_names("echo x &>f sudo rm y"),
            ["echo", "sudo", "rm"]
        );
        assert_eq!(split_operators("cmd &>file x"), ["cmd &>file x"]);
    }

    #[test]
    fn the_commands_of_a_substitution_come_last() {
        let line = "echo \"$(rm a; ls \"$(cat b)\")\"; X=`id` date";
        let old = without_substitutions(|| resolve_all(line));
        let new = resolve_all(line);
        assert!(new.starts_with(&old), "{new:?}");
        assert!(!old.iter().any(|c| c.program == "cat"), "{old:?}");
        let added: Vec<&str> = new[old.len()..]
            .iter()
            .map(|c| c.program.as_str())
            .collect();
        assert_eq!(added, ["rm", "ls", "cat", "id"]);
        // The allow check does not read them.
        let allow = || resolve_for_allow_on(line, Platform::Other);
        assert_eq!(allow(), without_substitutions(allow));
        // The switch also turns them off for the privilege guard.
        let escalates = || runs_privilege_escalation("echo $(sudo id)");
        assert!(escalates());
        assert!(!without_substitutions(escalates));
    }

    #[test]
    fn a_segment_that_only_looks_for_a_program_gives_no_entry_in_a_substitution() {
        let names = |line: &str| command_names(line).join(" ");
        assert_eq!(names("X=$(command -v docker)"), "-v");
        assert_eq!(names("X=\"$(command -v docker || id)\""), "id");
        // As before, the segment itself gives its entries.
        assert_eq!(names("command -v docker"), "command docker");
    }

    #[test]
    fn many_ampersand_redirects_finish_in_linear_time() {
        let all = resolve_all(&"a &>f ".repeat(100_000));
        assert_eq!(all.len(), 100_000);
        let all = resolve_all(&format!("echo x {}", "&>f ".repeat(100_000)));
        assert_eq!(all.len(), 1);
    }

    #[test]
    fn recursion_is_depth_bounded() {
        // Deeply nested -c beyond MAX_REENTRY_DEPTH must terminate (not loop).
        let nested = "bash -c 'bash -c \"bash -c \\\"bash -c rm\\\"\"'";
        let _ = resolve_all(nested);
    }
}

#[cfg(test)]
mod join_tests {
    use super::*;

    #[test]
    fn joins_lines_as_the_shells_do() {
        let cases = [
            ("true && \\\necho x", "true && echo x"),
            ("ec\\\nho x", "echo x"),
            ("echo a\\\n#b", "echo a#b"),
            ("echo a\\\n#b\\\nc", "echo a#bc"),
            ("echo \"a\\\nb\"", "echo \"ab\""),
            ("echo 'a\\\nb'", "echo 'a\\\nb'"),
            ("echo a\\\\\necho b", "echo a\\\\\necho b"),
            ("echo a\\\\\\\nb", "echo a\\\\b"),
            ("echo a # c\\\necho b", "echo a # c\necho b"),
            ("echo a \\\n# c\\\necho b", "echo a # c\necho b"),
            ("echo a # c\\\\\necho b", "echo a # c\\\\\necho b"),
            ("# it's \"x\\\necho \\\nb", "# it's \"x\necho b"),
            ("echo \\ #b\\\nc", "echo \\ #bc"),
            ("echo \"#\"\\\nb", "echo \"#\"b"),
            ("echo a \\\r\necho b", "echo a \\\r\necho b"),
            ("echo x >\\\n|f", "echo x >|f"),
            ("echo x &\\\n>f echo y", "echo x &>f echo y"),
            ("echo \"ä\\\nö\" \\\n&& ls", "echo \"äö\" && ls"),
            ("echo a \\", "echo a \\"),
        ];
        for (input, want) in cases {
            assert_eq!(
                join_continued_lines(input, Comments::Read),
                want,
                "input: {input:?}"
            );
        }
    }

    #[test]
    fn ignored_comments_do_not_stop_the_join() {
        for (input, want) in [
            ("v=${l%% #*}; a \\\n b", "v=${l%% #*}; a  b"),
            ("echo a # c\\\nb", "echo a # cb"),
            ("echo a # c\\\\\nb", "echo a # c\\\\\nb"),
        ] {
            assert_eq!(
                join_continued_lines(input, Comments::Ignore),
                want,
                "input: {input:?}"
            );
        }
    }

    #[test]
    fn text_without_a_continuation_is_borrowed() {
        for text in ["echo a\necho b", "echo \\a", ""] {
            assert!(matches!(
                join_continued_lines(text, Comments::Read),
                Cow::Borrowed(_)
            ));
        }
    }

    #[test]
    fn many_continuations_finish_in_linear_time() {
        let text = format!("echo {}x", "\\\n".repeat(100_000));
        assert_eq!(join_continued_lines(&text, Comments::Read), "echo x");

        let text = "# it's\n".repeat(100_000);
        let start = std::time::Instant::now();
        assert_eq!(readings(&text).len(), 2);
        assert!(!resolve_all(&text).is_empty());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "slow: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn the_reading_without_comments_is_made_only_for_a_quote() {
        assert_eq!(readings("echo x # quiet\nls").len(), 1);
        assert_eq!(
            readings("echo x # it's\nls"),
            ["echo x # it's\nls", "echo x \nls"]
        );
        assert_eq!(readings("# é'"), ["# é'", ""]);
        // The backslash is a part of the removed comment. The newline stays.
        assert!(readings("echo # it's\\\nrm -rf /").contains(&Cow::from("echo \nrm -rf /")));
        // This line was already `None` on 2e96b046, because one reading has an
        // open quote. It must not get wider.
        assert!(resolve_for_allow_on("ls # it's fine", Platform::Other).is_none());
        assert!(resolve_for_allow_on("ls # 'fine'", Platform::Other).is_some());
    }

    #[test]
    fn an_equal_payload_in_two_segments_keeps_its_programs() {
        for line in [
            "bash -c 'rm x'; bash -c 'rm x'",
            "ls; bash -c 'rm x'; bash -c 'id'",
        ] {
            assert!(command_names(line).iter().any(|n| n == "rm"), "{line}");
        }
    }
}

#[cfg(test)]
mod redirect_form_tests {
    use super::*;

    #[test]
    fn clobber_and_ampersand_redirects_give_the_right_entries() {
        let cases: &[(&str, &[(RedirectOp, &str)])] = &[
            ("echo x >|f", &[(RedirectOp::Out, "f")]),
            ("echo x 2>| f", &[(RedirectOp::Out, "f")]),
            ("echo x >>|f", &[(RedirectOp::Append, "f")]),
            ("echo x &>|f", &[(RedirectOp::Out, "f")]),
            ("echo x >&f", &[(RedirectOp::Out, "f")]),
            ("echo x 1>& \"f\"", &[(RedirectOp::Out, "f")]),
            ("echo x >&2x", &[(RedirectOp::Out, "2x")]),
            ("echo x 2>&1", &[(RedirectOp::FdDup, "")]),
            ("echo x >&-", &[(RedirectOp::FdDup, "")]),
            ("echo x 2>&1-", &[(RedirectOp::FdDup, "")]),
            ("echo x >&2)", &[(RedirectOp::FdDup, "")]),
            ("echo x >&", &[(RedirectOp::FdDup, "")]),
            ("cat $(cmd >&2)/.git/config", &[(RedirectOp::FdDup, "")]),
        ];
        for (cmd, want) in cases {
            let got = resolve_command(cmd).expect(cmd).redirects;
            let want: Vec<Redirect> = want
                .iter()
                .map(|(op, target)| Redirect {
                    op: op.clone(),
                    target: (*target).to_string(),
                })
                .collect();
            assert_eq!(got, want, "command: {cmd}");
        }
    }

    #[test]
    fn a_word_ends_at_an_ampersand_redirect() {
        let c = resolve_command("rm -rf /&>/dev/null").unwrap();
        assert_eq!(c.args, ["-rf", "/"]);
        assert_eq!(resolve_command("rm&>f x").unwrap().program, "rm");
        assert_eq!(resolve_command("echo a\\&>f").unwrap().args, ["a&"]);
    }

    #[test]
    fn descriptors_are_a_dash_or_digits_with_an_optional_dash() {
        for word in ["-", "2", "12", "2-", "12-"] {
            assert!(is_descriptor(word), "word: {word}");
        }
        for word in ["", "--", "2x", "-2", "f", "2-3", "$fd"] {
            assert!(!is_descriptor(word), "word: {word}");
        }
    }
}
