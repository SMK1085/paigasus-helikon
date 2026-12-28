//! The reading of the privilege guard: does a line run `sudo`, `doas`, `su`,
//! `pkexec` or `run0`?
//!
//! The guard reads the command after the words that can come before it, such as
//! `(` and `if`. The deny rules read it too, with the same module
//! [`command_position`](super::command_position). But the guard reads more than
//! the deny rules do. It also follows a wrapper and a shell that is written as a
//! path or in upper case, or on Windows with the extension of a program file
//! ([`Names::Base`]). It reads the text after the descriptor of a `<&`. The
//! rewritten texts of [`readings`] have such a command too, but the step stays so
//! that no match is lost, as for `echo <&0 sudo`. The guard also reads the text of
//! each substitution, as the deny rules do ([`substitutions`](super::substitutions)).
//! On Windows, it also reads each
//! `\` as a part of a path ([`with_slashes`]). The deny rules and the other guards
//! do not use these parts of the reading.

use std::borrow::Cow;
use std::collections::HashSet;

use super::cmd_exe::Platform;
use super::command_position::{only_finds_a_program, OpenCases};
use super::substitutions::{texts, Texts};
use super::wrapper_walk::Names;
use super::{
    after_descriptor, c_payload, dash_texts, readings, resolve_readings, split_operators,
    MAX_REENTRY_DEPTH,
};

/// The programs that run a command as another user.
const PROGRAMS: &[&str] = &["sudo", "doas", "su", "pkexec", "run0"];

/// The words of [`without_leading_words`].
#[cfg(test)]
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
    if text_runs(command, depth, platform, &mut followed) {
        return true;
    }
    let Texts { lines, bodies } = texts(command);
    let mut found = lines.into_iter().chain(bodies);
    if found.any(|text| text_runs(&text, depth, platform, &mut followed)) {
        return true;
    }
    // Only `cmd.exe` reads a `\` as a part of a path. A shell reads the text at
    // the next depths, and there a `\` is an escape.
    if depth > 0 || platform != Platform::Windows {
        return false;
    }
    // `cmd.exe` has no substitution, so this text has no more texts in it.
    match with_slashes(command) {
        Cow::Owned(text) => text_runs(&text, depth, platform, &mut followed),
        Cow::Borrowed(_) => false,
    }
}

/// `command` with each `\` outside double quotes written as `/`, because `cmd.exe`
/// does not read a `\` as an escape. Borrows the input when there is no such `\`.
///
/// A `"` after such a `\` opens a string, as in `C:\"Program Files"\x.exe`. In a
/// string, a `\` hides the next character, as the parser reads it.
fn with_slashes(command: &str) -> Cow<'_, str> {
    let mut out = String::with_capacity(command.len());
    let (mut in_string, mut changed) = (false, false);
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if in_string => {
                out.push(c);
                out.extend(chars.next());
            }
            '\\' => {
                out.push('/');
                changed = true;
            }
            _ => {
                in_string ^= c == '"';
                out.push(c);
            }
        }
    }
    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(command)
    }
}

/// True when a command of one of the [`readings`] of `command` runs one of
/// [`PROGRAMS`].
fn text_runs(
    command: &str,
    depth: usize,
    platform: Platform,
    followed: &mut HashSet<String>,
) -> bool {
    readings(command).iter().any(|text| {
        let mut after_copied_input = false;
        let mut cases = OpenCases::default();
        split_operators(text).into_iter().any(|segment| {
            // The shell runs the words after the descriptor of a `<&`. In bash,
            // `<&-sudo` closes the input and runs `sudo`.
            let after = after_copied_input.then(|| after_descriptor(segment));
            let glued = after_copied_input
                .then(|| segment.strip_prefix('-'))
                .flatten();
            after_copied_input = segment.ends_with('<');
            // Each variant uses the state before the segment.
            let found = [Some(segment), after, glued]
                .into_iter()
                .flatten()
                .any(|segment| {
                    segment_runs(segment, cases, depth, platform, followed)
                        || (segment.contains("&>")
                            && dash_texts(segment).into_iter().any(|(_, text)| {
                                segment_runs(text, cases, depth, platform, followed)
                            }))
                });
            cases.advance(segment);
            found
        })
    })
}

/// True when `segment`, or a command after the words at its start, runs one of
/// [`PROGRAMS`]. `cases` is the state before the segment.
fn segment_runs(
    segment: &str,
    cases: OpenCases,
    depth: usize,
    platform: Platform,
    followed: &mut HashSet<String>,
) -> bool {
    let commands = cases.commands(segment);
    // The state before SMA-1034, for the comparison test.
    #[cfg(test)]
    let (segment, commands) = if super::command_position::is_off() {
        (without_leading_words(segment), Vec::new())
    } else {
        (segment, commands)
    };
    let mut texts = std::iter::once(segment).chain(commands);
    texts.any(|text| {
        if only_finds_a_program(text) {
            return false;
        }
        // When a word is a wrapper, the walk can give only the name of the wrapper,
        // and not the word. The names of Windows find more wrappers, so they can
        // hide the `sudo` of `(sudo)\\env.exe`. The other names read such a word as
        // a program.
        names_run(text, Names::Base(platform), depth, platform, followed)
            || (platform == Platform::Windows
                && names_run(
                    text,
                    Names::Base(Platform::Other),
                    depth,
                    platform,
                    followed,
                ))
    })
}

/// [`segment_runs`] for one way to find the wrappers and the shells.
fn names_run(
    segment: &str,
    names: Names,
    depth: usize,
    platform: Platform,
    followed: &mut HashSet<String>,
) -> bool {
    let (commands, _) = resolve_readings(segment, names);
    commands.into_iter().any(|cmd| {
        let program = cmd.command.program.as_str();
        let privileged = |name: &str| is_privileged(name, platform);
        if privileged(program) || cmd.wrappers.iter().any(|w| privileged(w)) {
            return true;
        }
        if depth == MAX_REENTRY_DEPTH {
            return false;
        }
        let payload = names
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

/// `segment` without each `(` and each of [`LEADING_WORDS`] at its start. This is
/// the state before SMA-1034. The comparison test needs it, not changed.
#[cfg(test)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_match::linear_time::assert_linear;
    use crate::command_match::substitutions::without_substitutions;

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
    fn the_guard_reads_the_command_after_each_form() {
        for line in [
            "case x in x) sudo id;; esac",
            "f() { sudo id; }; f",
            "$(sudo id)",
            "`sudo id`",
            "if (true) then sudo id; fi",
            "for i do sudo id; done",
            "time -p sudo id",
            "time -- sudo id",
            "coproc sudo id",
            "case é in é) sudo id;; esac",
            "case $(cat f) in x) sudo id;; esac",
            "case x in x) (cd /srv; sudo make install);; esac",
            "<&0 if sudo id",
            "case x in\nx)\n(sudo id)\n;; esac",
            "bash -c 'case x in x) sudo id;; esac'",
            // The opener is a part of the path.
            "($(a=b)/usr/bin/sudo id)",
            "{ sudo () { id; }; }",
            "if [[ -d . ]] then sudo id; fi",
            "while [[ -d . ]] do sudo id; done",
            "case z in x) y=$(case a in a) echo 1;; esac);; z) sudo id;; esac",
            "case z in x) echo $(case a in a) echo 1;; esac);; z) sudo id;; esac",
            "case x in y) :;; (esac) :;; x) sudo id;; esac",
            "echo $(sudo id)",
            "X=$(sudo id)",
            "echo \"$(sudo id)\"",
            "echo \"`sudo id`\"",
            "cat <(sudo id)",
            "bash -c 'echo $(sudo id)'",
        ] {
            assert!(runs_privilege_escalation(line), "{line:?}");
        }
        for line in [
            "if command -v sudo; then :; fi",
            "case $x in sudo|x) echo a;; esac",
            "echo '$(sudo id)'",
            "X=$(command -v sudo)",
            "X=\"$(which sudo)\"",
            "echo $((sudo + 1))",
            "f() { command -v sudo; }",
            "case x in x) echo sudo;; esac",
        ] {
            assert!(!runs_privilege_escalation(line), "{line:?}");
        }
    }

    /// A line for which the guard asks without need. The segment `su) echo a`
    /// can also be the end of a subshell, as in `(true; su)`.
    #[test]
    fn a_later_pattern_with_the_name_of_a_program_is_an_unneeded_match() {
        assert!(runs_privilege_escalation(
            "case $x in sudo|su) echo a;; esac"
        ));
        assert!(runs_privilege_escalation(
            r#"X="$(case "$1" in su|sudo) echo a;; esac)""#
        ));
    }

    /// Another line of this type. The `$(which` is a part of the assignment, so the
    /// word after it is read as the program. The text of the substitution does not
    /// match.
    #[test]
    fn an_argument_in_an_assignment_is_an_unneeded_match() {
        let runs = || runs_privilege_escalation("X=$(which sudo)");
        assert!(runs());
        assert!(without_substitutions(runs));
        assert!(!runs_privilege_escalation("which sudo"));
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
            "/usr/bin/time sudo id",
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
        for line in ["sudo id", "/usr/bin/sudo id"] {
            assert!(runs_on(line, Platform::Windows), "{line:?}");
        }
        assert!(!runs_on("sudoedit.exe f", Platform::Windows));
        // The public function reads the line for the host.
        assert_eq!(runs_privilege_escalation("sudo.exe id"), cfg!(windows));
    }

    #[test]
    fn windows_follows_program_files_and_reads_backslash_paths() {
        for line in [
            "bash.exe -c 'sudo id'",
            "env.exe sudo id",
            "ENV.EXE FOO=1 BASH.EXE -lc 'sudo id'",
            r"'C:\x\bash.exe' -c 'sudo id'",
            r"C:\Windows\System32\sudo.exe id",
            r"echo a & C:\Windows\System32\sudo.exe id",
            r#"C:\"Program Files"\sudo.exe id"#,
            r"C:\x\env.exe C:\y\sudo.exe id",
            r"f() { C:\x\sudo.exe id; }",
        ] {
            assert!(runs_on(line, Platform::Windows), "{line:?}");
            assert!(!runs_on(line, Platform::Other), "{line:?}");
        }
        for line in [
            r"echo C:\sudo.exe",
            r"type C:\x\sudo.exe",
            "bash.exe -c 'echo sudo'",
            r#"echo "C:\sudo.exe id""#,
            r#"bash.exe -c "C:\sudo.exe id""#,
        ] {
            assert!(!runs_on(line, Platform::Windows), "{line:?}");
        }
    }

    /// A word can have a name before a `)` and also be the path of a wrapper. The
    /// walk can give only the name of the wrapper, and not the word.
    #[test]
    fn windows_reads_the_word_of_a_wrapper_as_a_name_too() {
        for line in [
            r"(sudo)\\env.exe",
            r"('C:\x\sudo')\\env",
            // The state of the first `env` replaces the state of the last word.
            r"env --x -u 'sudo)\env'",
        ] {
            assert!(runs_on(line, Platform::Windows), "{line:?}");
        }
        assert!(runs_on(r"(sudo)\\env.exe", Platform::Other));
        assert!(!runs_on(r"('C:\x\sudo')\\env", Platform::Other));
        assert!(runs_on(r"env --x -u 'sudo)\env'", Platform::Other));
    }

    /// The names of Windows find more wrappers and shells than the names of the
    /// other platforms. They must not hide a match that the other names give.
    #[test]
    fn the_names_of_windows_lose_no_match() {
        let words = [
            r"(sudo)\\",
            r"'sudo)\'",
            r"'C:\x\sudo)\'",
            r"('C:\x\sudo')\\",
            "'sudo)/'",
            r"'C:\x\'",
            "",
        ];
        let names = ["env", "nice", "timeout", "sudo", "command", "bash", "sh"];
        let starts = [
            "",
            "env ",
            "env --x -u ",
            "sudo --x -u ",
            "nice -n ",
            "x=1 ",
        ];
        let ends = ["", " id", " -x", " -c id", " env", " nice.exe", " 5 su"];
        let (mut count, mut lost) = (0, Vec::new());
        for (word, name) in words.iter().flat_map(|w| names.map(|n| (w, n))) {
            for (extension, start) in ["", ".exe"].iter().flat_map(|e| starts.map(|s| (e, s))) {
                for end in ends {
                    let line = format!("{start}{word}{name}{extension}{end}");
                    let segment = without_leading_words(&line);
                    let (commands, _) = resolve_readings(segment, Names::Base(Platform::Other));
                    let is_match = commands.iter().any(|c| {
                        std::iter::once(&c.command.program)
                            .chain(&c.wrappers)
                            .any(|name| is_privileged(name, Platform::Windows))
                    });
                    count += usize::from(is_match);
                    if is_match && !runs_on(&line, Platform::Windows) {
                        lost.push(line);
                    }
                }
            }
        }
        assert!(count >= 100, "{count} matches");
        assert!(lost.is_empty(), "{} lost: {lost:#?}", lost.len());
    }

    #[test]
    fn a_backslash_outside_double_quotes_becomes_a_slash() {
        for (line, expected) in [
            (r"C:\x\é.exe id", "C:/x/é.exe id"),
            (r#"C:\"a \b"\c"#, r#"C:/"a \b"/c"#),
            (r#""a\"b\c" \d"#, r#""a\"b\c" /d"#),
            (r#""a\\" \b"#, r#""a\\" /b"#),
            ("x\\", "x/"),
        ] {
            assert_eq!(with_slashes(line), expected, "{line:?}");
        }
        for line in ["", "echo x", r#"echo "C:\x""#, "\"x\\"] {
            let got = with_slashes(line);
            assert!(matches!(got, Cow::Borrowed(_)), "{line:?} gives {got:?}");
        }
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
                // Equal texts are read once, so these have a new text each time.
                (
                    (0..n).map(|i| format!("echo \"$(a{i})\" ")).collect(),
                    false,
                ),
                (
                    (0..n)
                        .map(|i| format!("echo \"$(bash -c 'b{i}')\" "))
                        .collect(),
                    false,
                ),
                ("env _ ".repeat(n) + "sudo id", true),
                ("case x in x) ".repeat(n) + "sudo id", true),
                ("(a) then ".repeat(n) + "x", false),
            ]
        };
        let n = 10_000;
        let texts = |n| lines(n).into_iter().map(|(line, _)| line).collect();
        assert_linear(n, texts, runs_privilege_escalation);
        let windows_texts = |n: usize| {
            ["a\\b ", "\\\"", "bash.exe -c ", r"a\\env.exe "]
                .iter()
                .map(|form| form.repeat(n))
                .collect()
        };
        assert_linear(n, windows_texts, |line| runs_on(line, Platform::Windows));
        for (line, expected) in &lines(n) {
            let hit = runs_privilege_escalation(line);
            assert_eq!(hit, *expected, "{:?}", &line[..40]);
        }
    }
}
