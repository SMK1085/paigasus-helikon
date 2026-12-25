//! The reading of the privilege guard: does a line run `sudo`, `doas`, `su`,
//! `pkexec` or `run0`?
//!
//! The guard reads more than the deny rules do. It removes the words that can
//! come before a command, such as `(` and `if`. It also follows a wrapper and a
//! shell that is written as a path or in upper case ([`Names::Base`]). It reads
//! the text after the descriptor of a `<&`. The deny rules and the other guards
//! do not use this reading.

use std::collections::HashSet;

use super::cmd_exe::Platform;
use super::wrapper_walk::Names;
use super::{
    after_descriptor, c_payload, dash_texts, is_env_assignment, readings, resolve_readings,
    split_operators, tokenize, MAX_REENTRY_DEPTH,
};

/// The programs that run a command as another user.
const PROGRAMS: &[&str] = &["sudo", "doas", "su", "pkexec", "run0"];

/// The words that can come before a command in a segment. The shell reads them
/// only when they have no quotes.
const LEADING_WORDS: &[&str] = &[
    "{", "!", "time", "if", "then", "elif", "else", "while", "until", "do", "exec",
];

/// True when `command` runs one of [`PROGRAMS`]. The function also reads the
/// command text of each shell, up to [`MAX_REENTRY_DEPTH`].
pub(crate) fn runs_privilege_escalation(command: &str) -> bool {
    runs_on(command, Platform::HOST)
}

/// [`runs_privilege_escalation`] for the shell of `platform`.
fn runs_on(command: &str, platform: Platform) -> bool {
    runs_at(command, 0, platform)
}

fn runs_at(command: &str, depth: usize, platform: Platform) -> bool {
    // As in `resolve_into`, each text at this depth is followed once.
    let mut followed = HashSet::new();
    readings(command).iter().any(|text| {
        let mut after_copied_input = false;
        split_operators(text).into_iter().any(|segment| {
            // The shell runs the words after the descriptor of a `<&`. In bash,
            // `<&-sudo` closes the input and runs `sudo`.
            let after = after_copied_input.then(|| after_descriptor(segment));
            let glued = after_copied_input
                .then(|| segment.strip_prefix('-'))
                .flatten();
            after_copied_input = segment.ends_with('<');
            [Some(segment), after, glued]
                .into_iter()
                .flatten()
                .any(|segment| {
                    segment_runs(segment, depth, platform, &mut followed)
                        || (segment.contains("&>")
                            && dash_texts(segment).into_iter().any(|(_, text)| {
                                segment_runs(text, depth, platform, &mut followed)
                            }))
                })
        })
    })
}

fn segment_runs(
    segment: &str,
    depth: usize,
    platform: Platform,
    followed: &mut HashSet<String>,
) -> bool {
    let segment = without_leading_words(segment);
    if only_finds_a_program(segment) {
        return false;
    }
    let (commands, _) = resolve_readings(segment, Names::Base);
    commands.into_iter().any(|cmd| {
        let program = cmd.command.program.as_str();
        let privileged = |name: &str| is_privileged(name, platform);
        if privileged(program) || cmd.wrappers.iter().any(|w| privileged(w)) {
            return true;
        }
        if depth == MAX_REENTRY_DEPTH {
            return false;
        }
        let payload = Names::Base
            .is_c_shell(program)
            .then(|| c_payload(&cmd.command.args))
            .flatten();
        payload
            .into_iter()
            .chain(cmd.shell_texts.iter().map(String::as_str))
            .any(|text| followed.insert(text.to_owned()) && runs_at(text, depth + 1, platform))
    })
}

/// True when the base name of `name` is one of [`PROGRAMS`], without case. On
/// Windows, the base name has no directory before a `\` and no extension of a
/// program file.
///
/// The `)` of a subshell can be joined to the name, as in `(sudo)`. In
/// `(sudo)2>&1`, the word is `sudo)2`, so the text before the first `)` is a name
/// too. The full word stays a name, because a directory can have a `)`.
fn is_privileged(name: &str, platform: Platform) -> bool {
    let before_closer = name.split(')').next().unwrap_or(name);
    [name.trim_end_matches(')'), before_closer]
        .into_iter()
        .map(|name| platform.base_name(name))
        .any(|name| PROGRAMS.iter().any(|p| name.eq_ignore_ascii_case(p)))
}

/// `segment` without each `(` and each of [`LEADING_WORDS`] at its start. It
/// only moves the start of the text, so the work is linear.
fn without_leading_words(segment: &str) -> &str {
    let mut rest = segment;
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        if let Some(after) = rest.strip_prefix('(') {
            rest = after;
            continue;
        }
        let end = rest.find([' ', '\t', '(', '<', '>']).unwrap_or(rest.len());
        if !LEADING_WORDS.contains(&&rest[..end]) {
            return rest;
        }
        rest = &rest[end..];
    }
}

/// True for `command -v x` and `command -V x`, which only look for `x`. The
/// option words stop at the first other word, so this is false for
/// `command -p sudo -v`.
fn only_finds_a_program(segment: &str) -> bool {
    let (words, _) = tokenize(segment);
    let mut words = words
        .iter()
        .filter(|w| !w.is_redirect_target)
        .map(|w| w.text.as_str())
        .skip_while(|w| is_env_assignment(w));
    words.next() == Some("command")
        && words
            .take_while(|w| w.starts_with('-') && *w != "--")
            .any(|w| w.contains(['v', 'V']))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_match::linear_time::assert_linear;

    #[test]
    fn a_path_and_upper_case_work_in_each_reading() {
        for line in [
            "/usr/bin/env -S '/usr/bin/env sudo id'",
            "env -S '/usr/bin/env sudo id'",
            r#"env -S '/bin/sh -c "sudo id"'"#,
            r#"env -S '/usr/bin/env -S "/bin/sh -c \"sudo id\""'"#,
            "env --S '/bin/sh -c \"sudo id\"'",
            "env --unset /usr/bin/env sudo id",
            "/usr/bin/timeout 5s sudo id",
            "/bin/bash -lc 'sudo id'",
            "/bin/bash -o pipefail -c 'sudo id'",
            "timeout 5 /bin/bash -lc 'sudo id'",
            "/bin/ksh 'sudo id'",
            "/BIN/BASH -c 'ENV SUDO id'",
            "bash -c '/bin/sh -c \"/opt/x/doas id\"'",
            "ls &>f sudo id",
            "ls &>f /usr/bin/env /bin/sh -c 'sudo id'",
            "sudo -u root &>f echo x",
        ] {
            assert!(runs_privilege_escalation(line), "{line:?}");
        }
        for line in [
            "/usr/bin/env echo sudo",
            "/bin/bash -c 'echo sudo'",
            "/bin/bash sudo.sh",
            "env -S 'echo \"sudo id\"'",
            "/usr/bin/envsudo sudo",
        ] {
            assert!(!runs_privilege_escalation(line), "{line:?}");
        }
    }

    #[test]
    fn leading_words_are_removed_only_without_quotes() {
        for line in [
            "((sudo))",
            "( ( sudo id ) )",
            "!(sudo id)",
            "if(sudo id); then :; fi",
            "exec>f sudo id",
            "until ! time { sudo id; }; do :; done",
            "if x; then :; elif sudo id; then :; else sudo id; fi",
            "bash -c 'if true; then sudo id; fi'",
        ] {
            assert!(runs_privilege_escalation(line), "{line:?}");
        }
        for line in [
            "'if' sudo id",
            r"\time sudo id",
            "iffy sudo id",
            "echo (sudo",
        ] {
            assert!(!runs_privilege_escalation(line), "{line:?}");
        }
    }

    #[test]
    fn a_closer_can_touch_the_name() {
        for line in [
            "(sudo)2>&1",
            "(su)2>/dev/null",
            "(sudo id)2>&1",
            "(bash -c sudo)2>&1",
            "'/a(b)/sudo' id",
            "('/a(b)/sudo')",
        ] {
            assert!(runs_privilege_escalation(line), "{line:?}");
        }
        for line in ["(echo)2>&1", "'/sudo(b)/x' id", "(sudoku)2>&1"] {
            assert!(!runs_privilege_escalation(line), "{line:?}");
        }
    }

    /// Here the word is not the first word after the options of the shell, so
    /// only the reading of the exact `-c` word gives it.
    #[test]
    fn the_text_of_an_exact_c_word_is_read() {
        for line in [
            "bash x -c 'sudo id'",
            "/bin/bash x -c 'sudo id'",
            "bash -c'sudo id'",
        ] {
            assert!(runs_privilege_escalation(line), "{line:?}");
        }
    }

    /// Named limits. See `GuardRule::privilege_escalation_defaults`.
    #[test]
    fn forms_that_the_guard_does_not_read() {
        for line in [
            "exec -a x sudo id",
            "exec -c sudo id",
            "FOO=1 exec sudo id",
            ">f exec sudo id",
            "nohup exec sudo id",
            "FOO=1 time sudo id",
            ">f time sudo id",
            "timeout 5 time sudo id",
            "time -p sudo id",
            "time -- sudo id",
            "/usr/bin/time sudo id",
            "coproc sudo id",
            "eval sudo id",
            "builtin command sudo id",
            "xargs sudo id",
            "find . -exec sudo id ';'",
        ] {
            assert!(!runs_privilege_escalation(line), "{line:?}");
        }
    }

    #[test]
    fn only_a_lookup_of_command_gives_nothing() {
        for line in [
            "command sudo id",
            "command -p sudo -v",
            "command -- sudo -v",
            "command -v x; sudo id",
            "bash -c 'command -v sudo; sudo id'",
        ] {
            assert!(runs_privilege_escalation(line), "{line:?}");
        }
        for line in [
            "command -p -v sudo",
            "(command -v sudo)",
            "! command -v sudo",
            "FOO=1 command -v sudo",
            ">/dev/null command -v sudo",
            "command >/dev/null -v sudo",
            "bash -c 'command -v sudo'",
        ] {
            assert!(!runs_privilege_escalation(line), "{line:?}");
        }
    }

    #[test]
    fn shells_are_followed_up_to_the_maximum_depth() {
        let nested = |levels: usize| {
            (0..levels).fold("sudo id".to_owned(), |line, _| {
                let quoted = line.replace('\\', r"\\").replace('"', r#"\""#);
                format!("/bin/bash -c \"{quoted}\"")
            })
        };
        assert!(runs_privilege_escalation(&nested(MAX_REENTRY_DEPTH)));
        assert!(!runs_privilege_escalation(&nested(MAX_REENTRY_DEPTH + 1)));
    }

    #[test]
    fn a_command_after_an_input_descriptor_is_read() {
        for line in [
            "<&0 sudo id",
            "<&1 sudo id",
            "0<&0 sudo id",
            "<& 0 sudo id",
            "<&- sudo id",
            "<&-sudo id",
            "<&$fd sudo id",
            "<&0<&0 sudo id",
            "x=1 <&0 sudo id",
            "echo a; <&0 sudo id",
            "sh -c '<&0 sudo id'",
            "<&0 /usr/bin/env sudo id",
            "<&0 if sudo id",
            "ls <&0 &>f sudo id",
            "env <&0 sudo id",
            "bash <&0 -c 'sudo id'",
            "timeout <&0 5 sudo id",
        ] {
            assert!(runs_privilege_escalation(line), "{line:?}");
        }
        for line in ["<&0 echo sudo", "echo sudo <&0", "cat <&0", "'<&0' sudo id"] {
            assert!(!runs_privilege_escalation(line), "{line:?}");
        }
    }

    /// Lines for which the guard asks without need. It reads the text after the
    /// descriptor as a command.
    #[test]
    fn an_input_descriptor_before_an_argument_is_an_unneeded_match() {
        for line in ["echo <&0 sudo", "command -v <&0 sudo"] {
            assert!(runs_privilege_escalation(line), "{line:?}");
        }
    }

    #[test]
    fn windows_compares_the_name_of_the_program_file() {
        for line in [
            "sudo.exe id",
            "SUDO.EXE id",
            r"'C:\Windows\System32\sudo.exe' id",
            "(sudo.exe)2>&1",
            "<&0 doas.cmd id",
        ] {
            assert!(runs_on(line, Platform::Windows), "{line:?}");
            assert!(!runs_on(line, Platform::Other), "{line:?}");
        }
        // The parser removes a `\` without quotes, as sh does.
        let unquoted = r"C:\Windows\System32\sudo.exe id";
        assert!(!runs_on(unquoted, Platform::Windows));
        for line in ["sudo id", "/usr/bin/sudo id"] {
            assert!(runs_on(line, Platform::Windows), "{line:?}");
        }
        assert!(!runs_on("sudoedit.exe f", Platform::Windows));
        // The public function reads the line for the host.
        assert_eq!(runs_privilege_escalation("sudo.exe id"), cfg!(windows));
    }

    #[test]
    fn long_lines_finish_in_linear_time() {
        let lines = |n: usize| {
            vec![
                ("( ".repeat(n) + "sudo id", true),
                ("! ".repeat(n) + "sudo id", true),
                ("(".repeat(n) + "sudo id", true),
                ("if ! ( ".repeat(n) + "x", false),
                ("( ! x; ".repeat(n) + "sudo id", true),
                ("command -v sudo; ".repeat(n), false),
                ("/bin/bash -c 'echo x'; ".repeat(n), false),
                ("/bin/bash -c ".repeat(n) + "x", false),
                ("/usr/bin/env /bin/bash -c ".repeat(n) + "x", false),
                (format!("env -S '{}x'", "/bin/bash -c ".repeat(n)), false),
                ("! x &>f ".repeat(n), false),
                ("<&0 ".repeat(n) + "sudo id", true),
                ("<&0 ".repeat(n) + "x", false),
                ("<$(".repeat(n) + "x", false),
                ("X=\"$(".repeat(n) + "x", false),
                ("a[1]=x ".repeat(n) + "sudo id", true),
                ("$(a b) ".repeat(n), false),
                ("env _ ".repeat(n) + "sudo id", true),
            ]
        };
        let n = 10_000;
        let texts = |n| lines(n).into_iter().map(|(line, _)| line).collect();
        assert_linear(n, texts, runs_privilege_escalation);
        for (line, expected) in &lines(n) {
            let hit = runs_privilege_escalation(line);
            assert_eq!(hit, *expected, "{:?}", &line[..40]);
        }
    }
}
