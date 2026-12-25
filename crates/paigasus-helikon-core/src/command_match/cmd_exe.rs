//! The rules of the allow check for `cmd.exe` (SMA-1003).
//!
//! The Windows backend runs `cmd /C` with `Command::arg`, which changes each `"`
//! of the line to `\"`. `cmd.exe` then counts the quotes in a different way from
//! sh. The parser reads a line as sh does. So on Windows the allow check refuses
//! each line that the two can read in different ways. A rule can only refuse a
//! line.

use std::borrow::Cow;

use super::wrapper_walk::base_name;
use super::{is_wrapper, COMMAND_HIDERS, SHELLS};

/// The shell of the host backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Platform {
    /// The backend runs `cmd /C`.
    Windows,
    /// The backend runs `sh -c`.
    Other,
}

impl Platform {
    /// The platform for which this crate is compiled.
    pub(crate) const HOST: Platform = if cfg!(windows) {
        Platform::Windows
    } else {
        Platform::Other
    };

    /// The program that the name `word` gives. On Windows, it is the part after
    /// the last `/` or `\`, in lower case and without `.exe`, `.cmd`, `.bat` or
    /// `.com`. On each other platform, it is `word`.
    pub(super) fn program(self, word: &str) -> Cow<'_, str> {
        if self == Platform::Other {
            return Cow::Borrowed(word);
        }
        let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
        let mut name = name.to_ascii_lowercase();
        if let Some(stem) = EXTENSIONS.iter().find_map(|e| name.strip_suffix(e)) {
            name.truncate(stem.len());
        }
        Cow::Owned(name)
    }

    /// The base name of `word`: the part after its last `/`. On Windows, it is
    /// [`Platform::program`].
    pub(super) fn base_name(self, word: &str) -> Cow<'_, str> {
        match self {
            Platform::Windows => self.program(word),
            Platform::Other => Cow::Borrowed(base_name(word)),
        }
    }
}

/// The extensions of a program file that `cmd.exe` adds to a name.
const EXTENSIONS: &[&str] = &[".exe", ".cmd", ".bat", ".com"];

/// The characters that sh and `cmd.exe` read in different ways. `cmd.exe` does
/// not read `'` as a quote, or `\` as an escape. It reads `^` as an escape, and
/// `%` and `!` as variables. A `;` separates no commands there, so the words
/// after it go to the program before it, as in `git log ;echo --output=x`.
const UNSHARED_CHARS: &[char] = &['\'', '"', '\\', '^', '%', '!', ';'];

/// The characters that end a word in sh and in `cmd.exe`: the blanks and the
/// operators. `(` and `)` are not in the list. `cmd.exe` reads a `)` as text
/// when no `(` is open, so `>f),del x` has one redirect target there.
const WORD_ENDS: &[char] = &[' ', '\t', '&', '|', '<', '>'];

/// The programs and keywords of Windows that run another command.
const CMD_RUNNERS: &[&str] = &[
    "cmd",
    "start",
    "call",
    "if",
    "for",
    "forfiles",
    "powershell",
    "pwsh",
    "wmic",
    "wsl",
    "runas",
    "schtasks",
    "conhost",
];

/// The programs of Windows that change a variable, as an assignment does.
/// `path` changes `PATH`.
const CMD_SETTERS: &[&str] = &["set", "setx", "path"];

/// True when `line` has a character or a redirect form that `cmd.exe` can read
/// in another way than sh. `line` is the full line, before a reading removes a
/// comment or joins lines.
pub(super) fn reads_the_text_in_another_way(line: &str, platform: Platform) -> bool {
    platform == Platform::Windows
        && (line.contains(UNSHARED_CHARS)
            || line.contains(is_unshared_blank)
            || has_unshared_redirect(line)
            || has_a_cut_redirect_target(line))
}

/// True for U+00A0 and for each control character except the tab, such as a
/// newline or U+000B. `cmd.exe` can end a word there, and sh does not do this
/// for all of them.
fn is_unshared_blank(c: char) -> bool {
    c == '\u{a0}' || (c.is_control() && c != '\t')
}

/// True when the word after a `<` or a `>` has a `,` or a `=`. `cmd.exe` ends a
/// redirect target there, and the rest is the command, as in `>f,del x`.
///
/// The word ends at the next `<` or `>` at the latest, so each part of the line
/// is read once.
fn has_a_cut_redirect_target(line: &str) -> bool {
    line.match_indices(['<', '>']).any(|(at, _)| {
        line[at + 1..]
            .trim_start_matches([' ', '\t'])
            .chars()
            .take_while(|c| !WORD_ENDS.contains(c))
            .any(|c| matches!(c, ',' | '='))
    })
}

/// True when `line` has `>|`, `<>`, or a `>&` or `<&` that is not followed by
/// one digit and then the end of the word. So `2>&1` is permitted, and
/// `>&2del x` is not, because `cmd.exe` runs `del` there. sh reads the word
/// after `>&` as a file or a descriptor, and the text after `>|` as a file. It
/// is not known that `cmd.exe` does the same.
fn has_unshared_redirect(line: &str) -> bool {
    let unshared_copy = |operator: &str| {
        line.match_indices(operator).any(|(at, _)| {
            let mut rest = line[at + operator.len()..].chars();
            !rest.next().is_some_and(|c| c.is_ascii_digit())
                || rest.next().is_some_and(|c| !WORD_ENDS.contains(&c))
        })
    };
    line.contains(">|") || line.contains("<>") || unshared_copy(">&") || unshared_copy("<&")
}

/// True when Windows can read the path component `component` as `.git`.
///
/// NTFS reads the text after a `:` as the name of a stream, so `.git::$DATA` is
/// `.git`. `C:.git` is `.git` on the drive `C`. So each part between the `:`
/// signs is tested. Windows removes each `.` and each blank at the end of a
/// name. `git~1` can be the short name of `.git`. On each other platform, only
/// `.git` itself counts. Case does not count on a platform.
pub(super) fn is_git_dir(component: &str, platform: Platform) -> bool {
    if platform == Platform::Other {
        return component.eq_ignore_ascii_case(".git");
    }
    component.split(':').any(|name| {
        name.trim_end_matches(['.', ' ', '\t'])
            .eq_ignore_ascii_case(".git")
            || name
                .get(.."git~".len())
                .is_some_and(|start| start.eq_ignore_ascii_case("git~"))
    })
}

/// True when the program or wrapper `name` can run a command that the allow
/// check did not read, because of its name.
///
/// A path such as `/bin/bash` or `/usr/bin/time` is the same program, but
/// `resolve_all` does not follow the payload of a path shell. zsh reads
/// `$ZDOTDIR/.zshenv` (by default `$HOME/.zshenv`) before each payload, also in
/// a non-interactive run, so each zsh is a hit.
///
/// On Windows, `BASH.EXE` is also a name of `bash`. The parser does not know
/// such a name. So it does not follow the payload of such a shell, and it does
/// not read the command after such a wrapper.
pub(super) fn hides_a_command(name: &str, platform: Platform) -> bool {
    let base = platform.base_name(name);
    let base = base.as_ref();
    base == "zsh"
        || COMMAND_HIDERS.contains(&name)
        || (name != base && (SHELLS.contains(&base) || COMMAND_HIDERS.contains(&base)))
        || (platform == Platform::Windows
            && (CMD_RUNNERS.contains(&base)
                || CMD_SETTERS.contains(&base)
                || (name != base && is_wrapper(base))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_git_dir_component_on_each_platform() {
        for component in [
            ".git",
            ".GIT",
            ".git.",
            ".git ..",
            ".GIT . ",
            ".git\t",
            ".git::$INDEX_ALLOCATION",
            ".git:stream",
            ".git. :x",
            "x:.git",
            "C:.git.",
            "c:git~1",
            "git~1",
            "GIT~12",
        ] {
            assert!(is_git_dir(component, Platform::Windows), "{component:?}");
            assert_eq!(
                is_git_dir(component, Platform::Other),
                component.eq_ignore_ascii_case(".git"),
                "{component:?}"
            );
        }
        for component in [
            ".github",
            ".gitignore",
            "x.git",
            "r.git.",
            "git",
            "git.",
            ". git",
            "https:",
            "x:git",
            "",
        ] {
            assert!(!is_git_dir(component, Platform::Windows), "{component:?}");
        }
    }

    #[test]
    fn the_program_name_on_each_platform() {
        for (word, want) in [
            ("git", "git"),
            ("Git.exe", "git"),
            ("XARGS.EXE", "xargs"),
            ("x.Cmd", "x"),
            ("x.BAT", "x"),
            ("x.com", "x"),
            (r"C:\Windows\System32\cmd.exe", "cmd"),
            (r"C:/tools\Sudo", "sudo"),
            ("a.exe.txt", "a.exe.txt"),
        ] {
            assert_eq!(Platform::Windows.program(word), want, "{word:?}");
            assert_eq!(Platform::Windows.base_name(word), want, "{word:?}");
            assert_eq!(Platform::Other.program(word), word, "{word:?}");
        }
        assert_eq!(Platform::Other.base_name(r"/bin\X.EXE"), r"bin\X.EXE");
        assert_eq!(Platform::Other.base_name("/usr/bin/Git.exe"), "Git.exe");
    }
}
