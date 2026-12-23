//! The option tables of the command wrappers (`sudo`, `env`, `timeout`, ...).
//!
//! The parser uses these tables to find which words after a wrapper are
//! options and option values. Then it finds the real program.

/// What the next word is after one option word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Takes {
    /// The option does not take the next word.
    No,
    /// The option takes the next word as its value.
    Yes,
    /// The option is unknown. It can take the next word, or not.
    Maybe,
}

/// What the value of the option means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ValueRole {
    /// The value is data. It is not a program.
    Plain,
    /// The value is a command line that the wrapper splits (`env -S`).
    Split,
    /// The value is the `$0` of the new program (`env -a`).
    Argv0,
}

/// The result of the parse of one option word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OptionWord<'a> {
    /// Whether the option takes the next word as its value.
    pub(super) takes_next: Takes,
    /// The joined value (`-uroot`, `--user=root`, `-S'sh -c id'`), if any.
    pub(super) joined: Option<&'a str>,
    /// The meaning of the value: the joined one or the next word.
    pub(super) role: ValueRole,
    /// True for an action option and for an unknown option. The walk then adds
    /// a reading with the wrapper as the program. An action option is one where
    /// the wrapper does the work, or runs a program that the parser cannot
    /// name, such as the shell of `sudo -s`.
    pub(super) wrapper_reading: bool,
}

/// The kind of one known option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Takes no value.
    Flag,
    /// Takes a plain value.
    Value,
    /// Takes no value. The wrapper does the work, or it runs a program that
    /// the parser cannot name, such as the shell of `sudo -s`.
    ActionFlag,
    /// Takes a plain value. The wrapper does the work.
    ActionValue,
    /// Takes a value that is a command line.
    Split,
    /// Takes a value that is the `$0` of the new program.
    Argv0,
}

use Kind::*;

/// The short and long options of one wrapper.
struct Table {
    short: &'static [(char, Kind)],
    long: &'static [(&'static str, Kind)],
}

/// The length of the longest name in a table, or more.
const MAX_LONG_NAME: usize = 32;

const NONE: Table = Table {
    short: &[],
    long: &[("help", Flag), ("version", Flag)],
};

/// The table of `wrapper`, or `None` for a name that is not a wrapper.
fn table(wrapper: &str) -> Option<Table> {
    Some(match wrapper {
        "sudo" => Table {
            short: &[
                ('C', Value),
                ('D', Value),
                ('T', Value),
                ('U', Value),
                ('c', Value),
                ('g', Value),
                ('p', Value),
                ('r', Value),
                ('t', Value),
                ('u', Value),
                ('A', Flag),
                ('B', Flag),
                ('E', Flag),
                ('H', Flag),
                ('K', Flag),
                ('N', Flag),
                ('P', Flag),
                ('S', Flag),
                ('V', Flag),
                ('b', Flag),
                ('k', Flag),
                ('l', Flag),
                ('n', Flag),
                ('v', Flag),
                ('e', ActionFlag),
                ('i', ActionFlag),
                ('s', ActionFlag),
                ('R', ActionValue),
            ],
            long: &[
                ("close-from", Value),
                ("chdir", Value),
                ("command-timeout", Value),
                ("other-user", Value),
                ("login-class", Value),
                ("group", Value),
                ("prompt", Value),
                ("role", Value),
                ("type", Value),
                ("user", Value),
                ("askpass", Flag),
                ("background", Flag),
                ("bell", Flag),
                ("help", Flag),
                ("list", Flag),
                ("no-update", Flag),
                ("non-interactive", Flag),
                ("preserve-env", Flag),
                ("preserve-groups", Flag),
                ("remove-timestamp", Flag),
                ("reset-timestamp", Flag),
                ("set-home", Flag),
                ("stdin", Flag),
                ("validate", Flag),
                ("version", Flag),
                ("edit", ActionFlag),
                ("login", ActionFlag),
                ("shell", ActionFlag),
                ("chroot", ActionValue),
            ],
        },
        "doas" => Table {
            short: &[
                ('C', Value),
                ('u', Value),
                ('L', Flag),
                ('n', Flag),
                ('s', ActionFlag),
            ],
            long: &[],
        },
        "timeout" => Table {
            short: &[
                ('k', Value),
                ('s', Value),
                ('f', Flag),
                ('p', Flag),
                ('v', Flag),
            ],
            long: &[
                ("kill-after", Value),
                ("signal", Value),
                ("foreground", Flag),
                ("preserve-status", Flag),
                ("verbose", Flag),
                ("help", Flag),
                ("version", Flag),
            ],
        },
        "nice" => Table {
            short: &[('n', Value)],
            long: &[("adjustment", Value), ("help", Flag), ("version", Flag)],
        },
        "stdbuf" => Table {
            short: &[('i', Value), ('o', Value), ('e', Value)],
            long: &[
                ("input", Value),
                ("output", Value),
                ("error", Value),
                ("help", Flag),
                ("version", Flag),
            ],
        },
        "env" => Table {
            short: &[
                ('C', Value),
                ('u', Value),
                ('0', Flag),
                ('i', Flag),
                ('v', Flag),
                ('S', Split),
                ('a', Argv0),
            ],
            long: &[
                ("chdir", Value),
                ("unset", Value),
                ("ignore-environment", Flag),
                ("null", Flag),
                ("debug", Flag),
                ("block-signal", Flag),
                ("default-signal", Flag),
                ("ignore-signal", Flag),
                ("list-signal-handling", Flag),
                ("help", Flag),
                ("version", Flag),
                ("split-string", Split),
                ("argv0", Argv0),
            ],
        },
        "nohup" => NONE,
        "command" => Table {
            short: &[('p', Flag), ('v', Flag), ('V', Flag)],
            long: &[],
        },
        _ => return None,
    })
}

/// The result for an unknown option.
fn unknown(takes_next: Takes) -> OptionWord<'static> {
    OptionWord {
        takes_next,
        joined: None,
        role: ValueRole::Plain,
        wrapper_reading: true,
    }
}

/// The result for a flag.
fn flag() -> OptionWord<'static> {
    OptionWord {
        takes_next: Takes::No,
        joined: None,
        role: ValueRole::Plain,
        wrapper_reading: false,
    }
}

/// The role and the action state of a kind that takes a value.
fn value_kind(kind: Kind) -> (ValueRole, bool) {
    match kind {
        Split => (ValueRole::Split, false),
        Argv0 => (ValueRole::Argv0, false),
        ActionValue => (ValueRole::Plain, true),
        _ => (ValueRole::Plain, false),
    }
}

/// Parse one word that starts with `-`, for the wrapper `wrapper`.
pub(super) fn parse_option<'a>(wrapper: &str, word: &'a str) -> OptionWord<'a> {
    if word == "-" || word == "--" {
        return flag();
    }
    if wrapper == "nice" && is_old_nice(word) {
        return flag();
    }
    let Some(table) = table(wrapper) else {
        return unknown(Takes::Maybe);
    };
    match word.strip_prefix("--") {
        Some(long) => parse_long(&table, long),
        None => parse_short(&table, &word[1..]),
    }
}

/// The joined value of `word`, when the word is an option that the wrapper
/// splits, such as `-S'rm x'` and `--split-string='rm x'`. It gives the same
/// value as [`parse_option`], but it does not read the rest of the word. So a
/// caller can remove each level of a long chain in linear time. `None` for a word
/// that is not an option.
pub(super) fn joined_split_value<'a>(wrapper: &str, word: &'a str) -> Option<&'a str> {
    if !word.starts_with('-') {
        return None;
    }
    if let Some(long) = word.strip_prefix("--") {
        // `parse_long` looks for a `=` in all of the word. A long option has a
        // joined value only when the `=` comes directly after its name.
        let is_name = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        let end = long
            .bytes()
            .take(MAX_LONG_NAME + 1)
            .position(|b| !is_name(b))?;
        if long.as_bytes()[end] != b'=' {
            return None;
        }
    }
    let option = parse_option(wrapper, word);
    option.joined.filter(|_| option.role == ValueRole::Split)
}

/// The joined `-S` value of an `env` word that has a `-` as an option letter, as
/// in `--S'rm x'` and `-i-S'rm x'`. It is empty when the value is the next word.
/// `None` for another word.
///
/// macOS `env` has no long options, and it reads a `-` in a cluster as the old
/// form of `-i`. GNU `env` gives an error for these words, so [`parse_option`]
/// gives an unknown option for them. No other option of macOS `env` needs this
/// function: for an unknown option, the walk reads the next word as a value and
/// also as the program.
pub(super) fn dash_split_value<'a>(wrapper: &str, word: &'a str) -> Option<&'a str> {
    let letters = word.strip_prefix('-').filter(|_| wrapper == "env")?;
    let rest = letters.trim_start_matches(['-', '0', 'i', 'v']);
    let flags = &letters[..letters.len() - rest.len()];
    rest.strip_prefix('S').filter(|_| flags.contains('-'))
}

/// True for an `env` word that takes the next word in GNU `env`, but not in
/// macOS `env`: `--unset` and its prefixes, but not `--u`. macOS `env` has no long
/// options, so it reads `-u` with the joined value `nset`.
pub(super) fn is_long_unset(wrapper: &str, word: &str) -> bool {
    wrapper == "env" && matches!(word, "--unset" | "--unse" | "--uns" | "--un")
}

/// True for the old form of `nice`: `-10`, `--10`, `-+10`, `--+10`.
fn is_old_nice(word: &str) -> bool {
    let rest = word.strip_prefix("--").or_else(|| word.strip_prefix('-'));
    let digits = rest.and_then(|r| r.strip_prefix('+').or(Some(r)));
    digits.is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// Parse the part of a long option after `--`.
fn parse_long<'a>(table: &Table, long: &'a str) -> OptionWord<'a> {
    let (name, value) = match long.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (long, None),
    };
    let kind = if name.is_empty() {
        None
    } else if let Some(&(_, kind)) = table.long.iter().find(|(n, _)| *n == name) {
        Some(kind)
    } else {
        let mut hits = table.long.iter().filter(|(n, _)| n.starts_with(name));
        match (hits.next(), hits.next()) {
            (Some(&(_, kind)), None) => Some(kind),
            _ => None,
        }
    };
    let Some(kind) = kind else {
        return unknown(if value.is_some() {
            Takes::No
        } else {
            Takes::Maybe
        });
    };
    match kind {
        Flag | ActionFlag => OptionWord {
            wrapper_reading: kind == ActionFlag,
            ..flag()
        },
        _ => {
            let (role, action) = value_kind(kind);
            OptionWord {
                takes_next: if value.is_some() {
                    Takes::No
                } else {
                    Takes::Yes
                },
                joined: value,
                role,
                wrapper_reading: action,
            }
        }
    }
}

/// Parse the letters of a short option after the `-`.
fn parse_short<'a>(table: &Table, letters: &'a str) -> OptionWord<'a> {
    let mut action = false;
    for (at, c) in letters.char_indices() {
        let Some(&(_, kind)) = table.short.iter().find(|(l, _)| *l == c) else {
            return unknown(Takes::Maybe);
        };
        match kind {
            Flag => {}
            ActionFlag => action = true,
            _ => {
                let (role, is_action) = value_kind(kind);
                let rest = &letters[at + c.len_utf8()..];
                return OptionWord {
                    takes_next: if rest.is_empty() {
                        Takes::Yes
                    } else {
                        Takes::No
                    },
                    joined: (!rest.is_empty()).then_some(rest),
                    role,
                    wrapper_reading: action || is_action,
                };
            }
        }
    }
    OptionWord {
        wrapper_reading: action,
        ..flag()
    }
}

/// True if `word` is a `timeout` duration: an optional `s`, `m`, `h` or `d` at
/// the end, and a number before it that `f64` reads. A hexadecimal word is not
/// a duration.
pub(super) fn is_duration(word: &str) -> bool {
    let rest = word.strip_suffix(['s', 'm', 'h', 'd']).unwrap_or(word);
    !rest.is_empty()
        && !rest.starts_with("0x")
        && !rest.starts_with("0X")
        && rest.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt<'a>(w: &str, o: &'a str) -> OptionWord<'a> {
        parse_option(w, o)
    }

    #[test]
    fn known_options_of_each_wrapper() {
        let values: &[(&str, &str)] = &[
            ("sudo", "CDTUcgprtu"),
            ("doas", "Cu"),
            ("timeout", "ks"),
            ("nice", "n"),
            ("stdbuf", "ioe"),
            ("env", "CuSa"),
            ("nohup", ""),
            ("command", ""),
        ];
        for (w, letters) in values {
            for c in letters.chars() {
                let word = format!("-{c}");
                let got = opt(w, &word);
                assert_eq!(got.takes_next, Takes::Yes, "{w} -{c}");
                assert_eq!(got.joined, None, "{w} -{c}");
            }
        }
        let flags: &[(&str, &str)] = &[
            ("sudo", "ABEHKNPSVbklnv"),
            ("doas", "Ln"),
            ("timeout", "fpv"),
            ("env", "0iv"),
            ("command", "pvV"),
        ];
        for (w, letters) in flags {
            for c in letters.chars() {
                let word = format!("-{c}");
                let got = opt(w, &word);
                assert_eq!(got.takes_next, Takes::No, "{w} -{c}");
                assert!(!got.wrapper_reading, "{w} -{c}");
            }
        }
        for w in ["nohup", "nice", "stdbuf", "env", "timeout", "sudo"] {
            for l in ["--help", "--version"] {
                let got = opt(w, l);
                assert_eq!(got.takes_next, Takes::No, "{w} {l}");
                assert!(!got.wrapper_reading, "{w} {l}");
            }
        }
        for (w, l) in [
            ("sudo", "--close-from"),
            ("sudo", "--user"),
            ("timeout", "--kill-after"),
            ("timeout", "--signal"),
            ("nice", "--adjustment"),
            ("stdbuf", "--error"),
            ("env", "--chdir"),
            ("env", "--unset"),
        ] {
            assert_eq!(opt(w, l).takes_next, Takes::Yes, "{w} {l}");
        }
        for (w, l) in [
            ("sudo", "--askpass"),
            ("sudo", "--non-interactive"),
            ("timeout", "--foreground"),
            ("env", "--ignore-environment"),
            ("env", "--list-signal-handling"),
        ] {
            let got = opt(w, l);
            assert_eq!(got.takes_next, Takes::No, "{w} {l}");
            assert!(!got.wrapper_reading, "{w} {l}");
        }
    }

    #[test]
    fn joined_and_combined_forms() {
        let got = opt("sudo", "-uroot");
        assert_eq!((got.takes_next, got.joined), (Takes::No, Some("root")));
        assert_eq!(opt("sudo", "-nu").takes_next, Takes::Yes);
        assert_eq!(opt("sudo", "-nuroot").joined, Some("root"));
        let got = opt("sudo", "--user=root");
        assert_eq!((got.takes_next, got.joined), (Takes::No, Some("root")));
        assert_eq!(opt("sudo", "-sp").takes_next, Takes::Yes);
        assert_eq!(opt("stdbuf", "-oL").joined, Some("L"));
    }

    #[test]
    fn shortened_long_options() {
        assert_eq!(opt("sudo", "--us").takes_next, Takes::Yes);
        let got = opt("sudo", "--askp");
        assert_eq!(got.takes_next, Takes::No);
        assert!(!got.wrapper_reading);
        let got = opt("env", "--split=sh -c id");
        assert_eq!(got.role, ValueRole::Split);
        assert_eq!(got.joined, Some("sh -c id"));
        assert_eq!(opt("timeout", "--kill").takes_next, Takes::Yes);
        let got = opt("sudo", "--p");
        assert_eq!(got.takes_next, Takes::Maybe);
        assert!(got.wrapper_reading);
    }

    #[test]
    fn unknown_options() {
        for (w, o) in [
            ("sudo", "-h"),
            ("sudo", "-a"),
            ("sudo", "--x"),
            ("sudo", "-Xu"),
            ("doas", "-a"),
            ("env", "-P"),
        ] {
            let got = opt(w, o);
            assert_eq!(got.takes_next, Takes::Maybe, "{w} {o}");
            assert_eq!(got.joined, None, "{w} {o}");
            assert!(got.wrapper_reading, "{w} {o}");
        }
        let got = opt("sudo", "--x=1");
        assert_eq!(got.takes_next, Takes::No);
        assert!(got.wrapper_reading);
    }

    #[test]
    fn action_and_command_values() {
        for o in ["-e", "--edit", "--edi"] {
            let got = opt("sudo", o);
            assert_eq!(got.takes_next, Takes::No, "{o}");
            assert!(got.wrapper_reading, "{o}");
        }
        let got = opt("sudo", "-R");
        assert_eq!(got.takes_next, Takes::Yes);
        assert!(got.wrapper_reading);
        for (w, o) in [
            ("sudo", "-s"),
            ("sudo", "-i"),
            ("sudo", "--shell"),
            ("sudo", "--login"),
            ("sudo", "--sh"),
            ("sudo", "-Es"),
            ("doas", "-s"),
        ] {
            let got = opt(w, o);
            assert_eq!(got.takes_next, Takes::No, "{w} {o}");
            assert!(got.wrapper_reading, "{w} {o}");
        }
        for o in ["-su", "-iu"] {
            let got = opt("sudo", o);
            assert_eq!(got.takes_next, Takes::Yes, "{o}");
            assert!(got.wrapper_reading, "{o}");
        }
        let got = opt("sudo", "-suroot");
        assert_eq!(got.joined, Some("root"));
        assert!(got.wrapper_reading);
        for o in ["--lo", "--logi"] {
            let got = opt("sudo", o);
            assert_eq!(got.takes_next, Takes::Maybe, "{o}");
            assert!(got.wrapper_reading, "{o}");
        }
        for o in ["-S", "-vS", "--split-string"] {
            let got = opt("env", o);
            assert_eq!(
                (got.takes_next, got.role),
                (Takes::Yes, ValueRole::Split),
                "{o}"
            );
        }
        for o in ["-a", "--argv0"] {
            assert_eq!(opt("env", o).role, ValueRole::Argv0, "{o}");
        }
        let got = opt("env", "-Secho");
        assert_eq!(got.joined, Some("echo"));
        assert_eq!(got.role, ValueRole::Split);
    }

    #[test]
    fn the_joined_split_value_is_that_of_parse_option() {
        let long_words = [
            "--split-string=rm x",
            "--split=a=b",
            "--s=x",
            "--split-string=",
            "--split-string",
            "--Split=x",
            "--S=x",
            "--SA=1",
            "--argv0=x",
            "--unset=x",
            "--=x",
            "--",
            "-",
            "-S",
            "-Sx=1",
            "-ivSx",
            "-ax",
            "-i-Sx",
            "--split-string-with-a-name-that-is-much-too-long=x",
        ];
        for wrapper in ["env", "sudo", "nice"] {
            for word in long_words {
                let option = opt(wrapper, word);
                let want = option.joined.filter(|_| option.role == ValueRole::Split);
                assert_eq!(joined_split_value(wrapper, word), want, "{wrapper} {word}");
            }
        }
        for word in ["", "rm", "xSy", "éS"] {
            assert_eq!(joined_split_value("env", word), None, "{word}");
        }
        for wrapper in [
            "sudo", "doas", "timeout", "nice", "stdbuf", "env", "nohup", "command",
        ] {
            for (name, _) in table(wrapper).unwrap().long {
                assert!(name.len() <= MAX_LONG_NAME, "{name}");
                assert!(
                    name.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn a_dash_can_be_a_letter_of_env() {
        for (word, value) in [
            ("--S", Some("")),
            ("--Srm x", Some("rm x")),
            ("-i-S", Some("")),
            ("-v-Srm", Some("rm")),
            ("--iS-S", Some("-S")),
            ("---S", Some("")),
            ("-S", None),
            ("-iS", None),
            ("--", None),
            ("--split-string", None),
            ("--uS", None),
            ("--xS", None),
        ] {
            assert_eq!(dash_split_value("env", word), value, "{word}");
            // The other reading of such a word is an unknown option.
            if value.is_some() {
                assert!(opt("env", word).wrapper_reading, "{word}");
            }
        }
        assert_eq!(dash_split_value("sudo", "--S"), None);
    }

    #[test]
    fn dash_and_double_dash_are_flags() {
        for w in [
            "sudo", "doas", "timeout", "nice", "stdbuf", "env", "nohup", "command",
        ] {
            for o in ["-", "--"] {
                let got = opt(w, o);
                assert_eq!(got.takes_next, Takes::No, "{w} {o}");
                assert!(!got.wrapper_reading, "{w} {o}");
            }
        }
        for o in ["-10", "--10", "-+10", "--+10"] {
            let got = opt("nice", o);
            assert_eq!(got.takes_next, Takes::No, "{o}");
            assert!(!got.wrapper_reading, "{o}");
        }
    }

    #[test]
    fn durations() {
        for w in ["5", "5s", "1.5m", ".5", "inf", "1e1", "2d"] {
            assert!(is_duration(w), "{w}");
        }
        for w in ["0x10", "$T", "rm", "s", ""] {
            assert!(!is_duration(w), "{w}");
        }
    }
}
