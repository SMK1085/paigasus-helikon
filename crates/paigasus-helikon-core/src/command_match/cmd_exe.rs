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
#[derive(Clone, Copy, PartialEq)]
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
/// `%` and `!` as variables.
const UNSHARED_CHARS: &[char] = &['\'', '"', '\\', '^', '%', '!', '\r', '\n'];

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
];

/// True when `line` has a character that `cmd.exe` reads in another way than sh.
/// `line` is the full line, before a reading removes a comment or joins lines.
pub(super) fn reads_the_text_in_another_way(line: &str, platform: Platform) -> bool {
    platform == Platform::Windows && line.contains(UNSHARED_CHARS)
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
            && (CMD_RUNNERS.contains(&base) || (name != base && is_wrapper(base))))
}

#[cfg(test)]
mod tests {
    use super::*;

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
