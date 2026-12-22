//! The rules of the allow check that read the words of a segment.
//!
//! [`super::unread_scan`] reads the bytes of a text. It does not know the
//! position of a word. The rules here read the segments that the parser makes,
//! in each reading of the text. A rule can only refuse a line. A false hit only
//! makes a line ask.

use std::collections::HashSet;

use super::{c_payload, is_env_assignment, segment_readings, SegmentReading, MAX_REENTRY_DEPTH};

/// The variables that a line can set. They do not change which program runs and
/// they do not make a program run another one.
const SAFE_NAMES: &[&str] = &[
    "LANG",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "TZ",
    "NO_COLOR",
    "FORCE_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "COLORTERM",
    "CARGO_TERM_COLOR",
    "CI",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "SOURCE_DATE_EPOCH",
    "PYTHONUNBUFFERED",
    "PYTHONDONTWRITEBYTECODE",
];

/// True when a rule of the allow check refuses `text`.
///
/// The function also reads the command text of each shell that the parser
/// follows. It refuses a text that is nested deeper than [`MAX_REENTRY_DEPTH`],
/// because the parser does not read it.
pub(super) fn refuses(text: &str) -> bool {
    refuses_at(text, 0, &mut HashSet::new())
}

/// `followed` has each command text that the check found. Each of them is read
/// once, so the work stays linear.
fn refuses_at(text: &str, depth: usize, followed: &mut HashSet<String>) -> bool {
    if depth > MAX_REENTRY_DEPTH {
        return true;
    }
    let mut hit = false;
    let mut texts = Vec::new();
    segment_readings(text, &mut |segment| {
        hit = hit || sets_an_unsafe_variable(segment);
        if hit {
            return;
        }
        for entry in &segment.entries {
            let payload = super::SHELLS
                .contains(&entry.command.program.as_str())
                .then(|| c_payload(&entry.command.args))
                .flatten();
            let shell_texts = entry.shell_texts.iter().map(String::as_str);
            for text in payload.into_iter().chain(shell_texts) {
                if followed.insert(text.to_owned()) {
                    texts.push(text.to_owned());
                }
            }
        }
    });
    hit || texts
        .iter()
        .any(|text| refuses_at(text, depth + 1, followed))
}

/// True when the segment has an assignment word that is not safe (SMA-1002).
fn sets_an_unsafe_variable(segment: &SegmentReading<'_>) -> bool {
    // A word such as `PATH+=:.` is a program for the parser and for dash.
    let mut programs = segment.entries.iter().map(|e| e.command.program.as_str());
    segment.assignments.iter().any(|a| !is_safe(a))
        || programs.any(|p| is_shell_assignment(p) && !is_safe(p))
        || segment
            .program_like
            .iter()
            .any(|word| can_name_another_program(word))
}

/// True for `NAME=value` and for `NAME+=value`. `NAME[index]=value` is always
/// an unread form.
fn is_shell_assignment(word: &str) -> bool {
    is_env_assignment(word)
        || word
            .split_once("+=")
            .is_some_and(|(name, _)| is_env_assignment(&format!("{name}=")))
}

/// True when the name of `assignment` is on the safe list and its value cannot
/// change the program. `NAME+=value` is never safe.
fn is_safe(assignment: &str) -> bool {
    let Some((name, value)) = assignment.split_once('=') else {
        return false;
    };
    // An expansion without quotes, as in `nice -n $CI ls`, splits the value at
    // each blank. Then a part of the value can be the program.
    if !SAFE_NAMES.contains(&name) || value.contains([' ', '\t', '\n']) {
        return false;
    }
    // A locale value with a `/` names a file. The shell expands a `~` at the
    // start of a value and after a `:`.
    let is_locale = name == "LANG" || name.starts_with("LC_");
    !(is_locale && value.contains(['/', '$', '~']))
}

/// True when the system can run a path or another word if it takes the
/// assignment `word` as a program name. `nice TZ=/../x ls` runs the file `x`
/// when there is a directory `TZ=`. Each character that can expand to a path or
/// to more words is a hit too.
fn can_name_another_program(word: &str) -> bool {
    word.contains(['/', '~', '$', '*', '?', '[', '{'])
}

#[cfg(test)]
mod tests {
    use crate::command_match::resolve_for_allow;

    fn some(line: &str) -> bool {
        resolve_for_allow(line).is_some()
    }

    #[test]
    fn an_assignment_must_be_on_the_safe_list() {
        for line in [
            "PATH=. ls",
            "GIT_SSH_COMMAND=x git fetch",
            "LD_PRELOAD=./x.so ls",
            "HOME=.; git status",
            "FOO=1 make",
            "X=1",
            "echo a; FOO=1",
            "sudo PATH=. ls",
            "sudo -u root PATH=. ls",
            "TZ=UTC PATH=. ls",
            "bash -c 'PATH=. ls'",
            "ls &>f PATH=. ls",
            "ls # 'a\nPATH=. ls # '",
            "PA\\\nTH=. ls",
            "LANG=./x ls",
            "LC_ALL=$x ls",
            "LANG=~/x ls",
            "ls | PATH=. ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "TZ=UTC date",
            "LANG=C sort f",
            "LC_ALL=en_US.UTF-8 ls",
            "CI=1 make",
            "RUST_LOG=debug ls",
            "TZ=UTC",
            "make CC=gcc",
            "dd if=x",
            "echo a=b",
            "echo PATH=.",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    /// Bash also reads `NAME+=value` and `NAME[index]=value` as assignments.
    #[test]
    fn the_other_assignment_forms_of_bash_are_refused() {
        for line in [
            "PATH+=:. ls",
            "PATH+=:.; ls",
            "TZ=UTC PATH+=:. ls",
            "TZ+=x ls",
            "sudo PATH+=:. ls",
            "nice PATH+=:. ls",
            "ls &>f PATH+=:. ls",
            "PATH[0]=. ls",
            "PATH[0]=.; ls",
            "PATH[0]+=:. ls",
            "bash -c 'PATH+=:. ls'",
        ] {
            assert!(!some(line), "{line:?}");
        }
        assert!(some("echo PATH+=:."));
    }

    #[test]
    fn an_assignment_is_found_at_each_place_before_the_program() {
        for line in [
            ">f PATH=. ls",
            "2>&1 PATH=. ls",
            "<f PATH=. ls",
            "<<<x PATH=. ls",
            "'' PATH=. ls",
            "PATH=. >f",
            "PATH=. &>f ls",
            "timeout 5 PATH=. ls",
            "timeout 5 sudo PATH=. ls",
            "sudo '' PATH=. ls",
            "env PATH=. ls",
            "env -S 'PATH=. ls'",
            "sh -c \"sh -c 'PATH=. ls'\"",
            "timeout 5 bash -c 'PATH=. ls'",
            // The parser follows these texts, but they are not `-c` payloads.
            "ksh 'PATH=. ls'",
            "ksh -c 'PATH=. ls'",
        ] {
            assert!(!some(line), "{line:?}");
        }
    }

    /// The parser reads `<&0 x` as a command `0`, but the shell runs `x`.
    #[test]
    fn an_assignment_after_a_copied_input_is_refused() {
        for line in [
            "<&0 PATH=. ls",
            "3<&0 PATH=. ls",
            "ls; <&$? PATH=. ls",
            "<&0 sudo PATH=. ls",
            "<&0 TZ=UTC PATH+=:. ls",
            "<&0 'TZ=/../x' ls",
            "<&0 bash -c 'PATH=. ls'",
            "<&0 PATH=. &>f ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in ["cat <&0", "<&0 make CC=gcc", "<&0 TZ=UTC ls"] {
            assert!(some(line), "{line:?}");
        }
    }

    /// The parser reads a quoted `"TZ=x"` and the word in `nice TZ=x` as an
    /// assignment, but the system runs it as a program.
    #[test]
    fn an_assignment_that_can_be_a_program_has_no_path() {
        for line in [
            "\"PATH=.\" ls",
            "'TZ=/../x' ls",
            "T\\Z=/../x ls",
            "TZ'='/../x ls",
            "nice TZ=/../x ls",
            "timeout 5 TZ=/../x ls",
            "sudo TZ=$CI ls",
            "'TZ=/../x' nice ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "TZ=Europe/Berlin date",
            "TZ='Europe/Berlin' date",
            "TZ=$x date",
            "TZ=Europe/Berlin nice date",
            "sudo TZ=UTC date",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    /// `$CI` without quotes becomes more than one word.
    #[test]
    fn a_value_with_a_blank_is_refused() {
        for line in [
            "CI='5 touch c'; nice -n $CI ls",
            "CI=5\\ touch ls",
            "CI='5\ttouch' ls",
            "CI='5\ntouch' ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
    }

    #[test]
    fn a_locale_value_names_no_file() {
        for line in [
            "LANG=x:~ ls",
            "LC_ALL='$x' ls",
            "LC_TIME=/x ls",
            "LANG=~ ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
        assert!(some("LC_ALL= ls"));
    }

    #[test]
    fn long_lines_finish_in_linear_time() {
        let n = 20_000;
        for line in [
            "TZ=UTC ls; ".repeat(n),
            "TZ=UTC ".repeat(n) + "ls",
            "TZ=UTC ".repeat(n),
            "sudo ".to_owned() + &"TZ=UTC ".repeat(n) + "ls",
            "sudo TZ=UTC ".repeat(n) + "ls",
            "bash -c 'TZ=UTC ls'; ".repeat(n),
            (0..n).map(|k| format!("bash -c 'ls {k}'; ")).collect(),
            "ls &>f TZ=UTC ".repeat(n),
            "ls <&0 ".repeat(n),
            "TZ=UTC <&0 ls &>f x; ".repeat(n),
            format!("ksh '{}'", "TZ=UTC ls; ".repeat(n)),
        ] {
            let start = std::time::Instant::now();
            let _ = some(&line);
            let time = start.elapsed();
            assert!(
                time < std::time::Duration::from_secs(10),
                "slow: {time:?} for {:?}",
                &line[..30]
            );
        }
    }
}
