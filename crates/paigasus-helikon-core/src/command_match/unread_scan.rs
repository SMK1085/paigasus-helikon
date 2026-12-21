//! The scan for forms that the allow check cannot read.
//!
//! The allow check reads the programs of a Bash line. Some forms start a
//! command or evaluate arithmetic, and the check cannot read what they run:
//! `$(…)`, a backtick, `<(…)`, a non-bare `${…}`, a heredoc, an array
//! subscript, and more. This scan finds these forms. Then an allow rule does
//! not match the line, and the line asks.
//!
//! The scan closes the places where the shell runs a command (the sinks). It
//! does not look for the text of a payload. A false hit only makes a line ask.
//! A missed hit is a security bug, so when the scan is not sure, it reports a
//! hit.
//!
//! The scan reads the bytes once, left to right, for each of two comment
//! readings. It is linear in the length of the text.

/// The quote state of the scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Not in quotes.
    Unquoted,
    /// In single quotes. Only `'` ends this state.
    Single,
    /// In double quotes.
    Double,
    /// In a comment. A newline ends this state.
    Comment,
}

/// The names that make an assignment word a hit (rule 7).
///
/// bash evaluates `RANDOM`, `SRANDOM`, `OPTIND` and `HISTCMD` as arithmetic.
/// The shell expands the prompt variables (`PS0`, `PS1`, `PS2`, `PS4`), runs
/// `PROMPT_COMMAND`, reads the file in `BASH_ENV` or `ENV`, and sets options
/// from `SHELLOPTS` or `BASHOPTS`. Each of these can run a command.
const SINK_NAMES: [&[u8]; 13] = [
    b"RANDOM",
    b"SRANDOM",
    b"OPTIND",
    b"HISTCMD",
    b"PS0",
    b"PS1",
    b"PS2",
    b"PS4",
    b"PROMPT_COMMAND",
    b"BASH_ENV",
    b"ENV",
    b"SHELLOPTS",
    b"BASHOPTS",
];

/// The length of the longest name in [`SINK_NAMES`] (`PROMPT_COMMAND`).
const SINK_NAME_MAX: usize = 14;

/// Returns `true` when `text` has a form that the allow check cannot read.
///
/// The scan reads the text twice: once with `#` comments and once with `#`
/// as ordinary text. It returns `true` when one of the two readings has a hit.
/// A later version can add hits.
pub(crate) fn has_unread_form(text: &str) -> bool {
    let bytes = text.as_bytes();
    scan(bytes, true) || scan(bytes, false)
}

/// Returns `true` when the byte can start a shell name.
fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

/// Returns `true` when the byte can continue a shell name.
fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Returns `true` when a word starts after this byte.
fn ends_word(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>'
    )
}

/// Skips each line continuation (`\` and then a newline) at `i`.
///
/// Returns the index of the first byte that is not part of a continuation.
fn skip_continuations(b: &[u8], mut i: usize) -> usize {
    while b.get(i) == Some(&b'\\') && b.get(i + 1) == Some(&b'\n') {
        i += 2;
    }
    i
}

/// Reads the body of a `${` that starts at `i` (the byte after `{`).
///
/// A body is bare when it is a name, digits, or one of `@ * # ? $ ! -`, and
/// then `}`. For a bare body, returns the index of the `}`. For each other
/// body, returns `None`. The caller then reports a hit.
fn bare_brace_end(b: &[u8], i: usize) -> Option<usize> {
    let first = *b.get(i)?;
    let mut j = i + 1;
    if is_name_start(first) {
        while b.get(j).is_some_and(|&c| is_name_byte(c)) {
            j += 1;
        }
    } else if first.is_ascii_digit() {
        while b.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
    } else if !matches!(first, b'@' | b'*' | b'#' | b'?' | b'$' | b'!' | b'-') {
        return None;
    }
    (b.get(j) == Some(&b'}')).then_some(j)
}

/// Reads the bytes after a `$` at `i - 1` and finds a hit.
///
/// `i` is the index of the byte after the `$`. Continuations between the `$`
/// and the next byte are skipped. A `[` directly after the parameter is a hit
/// (rule 10). Returns `Err(())` for a hit, or the index
/// at which the main loop continues.
fn after_dollar(b: &[u8], i: usize, quoted: bool) -> Result<usize, ()> {
    let j = skip_continuations(b, i);
    match b.get(j) {
        // `$(` and `$((`. In the unquoted state, each `(` is a hit also.
        Some(b'(' | b'[') => Err(()),
        // `$'` and `$"` in the unquoted state (rule 3).
        Some(b'\'' | b'"') if !quoted => Err(()),
        Some(b'{') => {
            let end = bare_brace_end(b, j + 1).ok_or(())?;
            subscript_check(b, end + 1).map(|_| end)
        }
        // Rule 10: a name, digits or a special parameter, and then `[`.
        Some(&c) if is_name_start(c) => {
            let mut k = j;
            while b.get(k).is_some_and(|&c| is_name_byte(c)) {
                k = skip_continuations(b, k + 1);
            }
            subscript_check(b, k)
        }
        Some(&c) if c.is_ascii_digit() => {
            let mut k = j;
            while b.get(k).is_some_and(u8::is_ascii_digit) {
                k = skip_continuations(b, k + 1);
            }
            subscript_check(b, k)
        }
        Some(b'@' | b'*' | b'#' | b'?' | b'!' | b'-') => subscript_check(b, j + 1).map(|_| j),
        // An end of the text after a `$` is a hit, because the scan is not sure.
        None => Err(()),
        Some(_) => Ok(j),
    }
}

/// Finds a `[` at `i`, after continuations (rule 10).
///
/// zsh reads `$a[x]`, `$1[x]` and `$@[x]` as a subscript and evaluates `x` as
/// arithmetic. Returns `Err(())` for a hit, or `i` after the continuations.
fn subscript_check(b: &[u8], i: usize) -> Result<usize, ()> {
    let k = skip_continuations(b, i);
    if b.get(k) == Some(&b'[') {
        Err(())
    } else {
        Ok(k)
    }
}

/// Reads the text once, with or without `#` comments.
///
/// Returns `true` at the first hit.
fn scan(b: &[u8], comments: bool) -> bool {
    let mut state = State::Unquoted;
    let mut word_start = true;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match state {
            State::Single => {
                if c == b'\'' {
                    state = State::Unquoted;
                }
                i += 1;
            }
            State::Comment => {
                if c == b'\n' {
                    state = State::Unquoted;
                    word_start = true;
                }
                i += 1;
            }
            State::Double => match c {
                b'"' => {
                    state = State::Unquoted;
                    i += 1;
                }
                b'`' => return true,
                b'\\' => match b.get(i + 1) {
                    // A continuation, or an escaped `$`, backtick, `"` or `\`.
                    Some(b'\n' | b'$' | b'`' | b'"' | b'\\') => i += 2,
                    // Each other `\` is ordinary text.
                    Some(_) => i += 1,
                    None => return true,
                },
                b'$' => match after_dollar(b, i + 1, true) {
                    Ok(next) => i = next,
                    Err(()) => return true,
                },
                _ => i += 1,
            },
            State::Unquoted => {
                if word_start && comments && c == b'#' {
                    state = State::Comment;
                    i += 1;
                    continue;
                }
                if word_start && is_name_start(c) {
                    match assignment(b, i) {
                        Ok(next) => {
                            word_start = false;
                            i = next;
                            continue;
                        }
                        Err(()) => return true,
                    }
                }
                match c {
                    b'\\' => match b.get(i + 1) {
                        // A continuation does not change the word start.
                        Some(b'\n') => i += 2,
                        Some(_) => {
                            word_start = false;
                            i += 2;
                        }
                        // A `\` at the end of the text: the scan is not sure.
                        None => return true,
                    },
                    b'\'' => {
                        state = State::Single;
                        word_start = false;
                        i += 1;
                    }
                    b'"' => {
                        state = State::Double;
                        word_start = false;
                        i += 1;
                    }
                    b'(' | b'`' => return true,
                    b'$' => match after_dollar(b, i + 1, false) {
                        Ok(next) => {
                            word_start = false;
                            i = next;
                        }
                        Err(()) => return true,
                    },
                    b'}' => {
                        let j = skip_continuations(b, i + 1);
                        if matches!(b.get(j), Some(b'<' | b'>')) {
                            return true;
                        }
                        word_start = false;
                        i = j;
                    }
                    b'<' => {
                        // Count the run of `<`. `<<` and `<<-` start a heredoc
                        // (rule 6). `<<<` is a here-string. A longer run is a
                        // hit, because the scan is not sure.
                        let mut run = 0;
                        let mut j = i;
                        while b.get(j) == Some(&b'<') {
                            run += 1;
                            j = skip_continuations(b, j + 1);
                        }
                        if run == 2 || run > 3 {
                            return true;
                        }
                        word_start = true;
                        i = j;
                    }
                    _ => {
                        word_start = ends_word(c);
                        i += 1;
                    }
                }
            }
        }
    }
    // An unclosed quote at the end is a hit (rule 8). A comment or the
    // unquoted state at the end is not.
    matches!(state, State::Single | State::Double)
}

/// Reads a word that starts with a name at `i`, in the unquoted state.
///
/// A word is an assignment when the name is followed by `=`, `+=` or a `[`
/// subscript. A subscript is a hit (rule 7). An assignment to a name in
/// [`SINK_NAMES`] is a hit also. Returns `Err(())` for a hit,
/// or the index of the first byte after the name.
fn assignment(b: &[u8], i: usize) -> Result<usize, ()> {
    // Keep the name in a fixed buffer, with no allocation. A name that is
    // longer than the buffer is not a sink name, and the walk does not copy it.
    let mut name = [0u8; SINK_NAME_MAX];
    let mut len = 0;
    let mut j = i;
    while let Some(&c) = b.get(j) {
        if !is_name_byte(c) {
            break;
        }
        if let Some(slot) = name.get_mut(len) {
            *slot = c;
        }
        len += 1;
        j = skip_continuations(b, j + 1);
    }
    let after = match b.get(j) {
        Some(b'[') => return Err(()),
        Some(b'=') => true,
        Some(b'+') => b.get(skip_continuations(b, j + 1)) == Some(&b'='),
        _ => false,
    };
    if after && name.get(..len).is_some_and(|n| SINK_NAMES.contains(&n)) {
        return Err(());
    }
    Ok(j)
}

#[cfg(test)]
mod tests {
    use super::has_unread_form;

    #[test]
    fn hits() {
        for line in [
            // issue table
            "echo $(env)",
            "echo `env`",
            "echo \"$(env)\"",
            "echo a; A=$(env)",
            "echo a; A=`env`",
            // rule 2: unquoted (
            "cat <(env)",
            "echo >(env)",
            "echo $((1+2))",
            "(env)",
            "echo () ( env ); echo x",
            "a=(1 2)",
            // rule 3
            "echo $'\\' $(env) '\\'",
            "echo $'x'",
            "echo $\"x\"",
            "echo $$'\\' $(env) '\\'",
            // rule 1: non-bare ${
            "echo \"${x#'\"'}\" $(env) \\'",
            "echo ${x:x}",
            "echo ${!x}",
            "echo ${x@P}",
            "echo ${a[x]}",
            "echo ${x:-y}",
            "echo ${ env; }",
            "echo ${|env;}",
            "echo \"${x:x}\"",
            // $[ and } before a redirect
            "echo $[x]",
            "echo \"$[x]\"",
            "echo {a[x]}>/dev/null",
            "echo {fd}<f",
            // rule 4: continuation
            "echo $\\\n(env)",
            "echo x \\\\\n$(env)",
            "echo $'\\'' $\\\n(env) \\'",
            // rule 5: comments, both readings
            "echo x # it's\necho $(env)",
            "echo x #$(env)",
            "echo x # $(env)",
            // rule 6: heredoc
            "cat <<EOF\nit's $(env)\nEOF",
            "cat <<'EOF'\nx\nEOF",
            "cat <<-EOF\nx\nEOF",
            // rule 7: assignments
            "a[x]=1",
            "y[x]+=1",
            "RANDOM=x",
            "SRANDOM=x",
            "OPTIND=x",
            "HISTCMD=x",
            "x=1 RANDOM=2 echo",
            // rule 8 and Review Focus
            "echo é$(env)",
            "echo \"€${x:x}\"",
            "echo $",
            "echo \"abc",
            "echo \\",
            "echo $'",
            "echo x \\\r\n$(env)",
            // escaped dollar: zsh reads `(e:…:)` as a glob qualifier that runs code
            "echo \\$(env)",
            // rule 7: shell variable sinks
            "PS4=x",
            "PS0=x",
            "PS1=x",
            "PS2=x",
            "PROMPT_COMMAND=x",
            "BASH_ENV=x bash -c :",
            "ENV=x sh -i -c :",
            "SHELLOPTS=xtrace",
            "BASHOPTS=x",
            // rule 10: unbraced subscript, which zsh evaluates as arithmetic
            "echo $a[x]",
            "echo \"$a[x]\"",
            "echo $a\\\n[x]",
            "echo \"$a\\\n[x]\"",
            "echo $a\\\nb[x]",
            "echo $\\\na[x]",
            "echo $1[x]",
            "echo $@[x]",
            "echo \"$*[x]\"",
            "echo ${a}[x]",
        ] {
            assert!(has_unread_form(line), "must be a hit: {line:?}");
        }
    }

    #[test]
    fn not_hits() {
        for line in [
            "echo x",
            "echo '$(env)'",
            "echo ${HOME}",
            "echo \"${HOME}\"",
            "echo $HOME",
            "echo ${1} ${@} ${*} ${#} ${?} ${$} ${!} ${-}",
            "echo \"$'\"",
            "echo \"<(x)\"",
            "echo \"a<<b\"",
            "cat <<<word",
            "echo '<<EOF'",
            "ls -la | grep x && echo ok; echo done",
            "git log --format='%h (%s)'",
            "FOO=1 make",
            "echo a=b[1]",
            "echo x > f 2>&1",
            "echo a}b",
            // rule 10: no `[` directly after the name
            "echo $a",
            "echo ${a}",
            "echo $a \"[x]\"",
            "echo $a/x",
        ] {
            assert!(!has_unread_form(line), "must not be a hit: {line:?}");
        }
    }

    #[test]
    fn hostile_input_is_linear() {
        for unit in ["$'", "\\\n", "${", "#'", "\"'", "\\\\\n"] {
            let line = unit.repeat(100_000);
            let start = std::time::Instant::now();
            let _ = has_unread_form(&line);
            assert!(
                start.elapsed() < std::time::Duration::from_secs(1),
                "slow on {unit:?}"
            );
        }
    }
}
