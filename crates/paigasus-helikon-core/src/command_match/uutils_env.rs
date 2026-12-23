//! The words that the `env` of uutils makes from a line with `-S`.
//!
//! Ubuntu 26.04 has this `env` (uutils 0.10.0). It does not read `-S` as an
//! option among the others, as GNU `env` and macOS `env` do. It first goes
//! through all its arguments up to the first one that is not an option or an
//! assignment, and puts the parts of each `-S` value in the place of that
//! option. Then it reads the options of the result. This gives these
//! differences:
//!
//! - The split has other rules. See [`split_uutils`].
//! - A `-S` in a value is not split again. It takes a value, and it has no effect.
//! - Only `-S`, `-vS`, `-vvS` and `--split-string` split. Another form, such as
//!   `-iS` or `--split`, takes a value, and it has no effect.
//! - `--split-string` needs no `=` before a joined value.
//! - `-S` is also split in the place of the value of another option, and after a
//!   value that has the program.

use std::collections::HashSet;

use super::split_value::{split_exact, split_uutils};
use super::wrapper_options::{parse_option, Takes, ValueRole};
use super::wrapper_walk::Names;
use super::{GuardCommand, MAX_REENTRY_DEPTH};

/// A word, the index of the word of the line that it comes from, and the number
/// of the values that it was in.
struct Arg {
    text: String,
    source: usize,
    depth: usize,
}

/// What [`env_args`] knows before it reads the next word.
#[derive(Clone, Copy)]
struct State {
    /// The next word is the value of an option.
    is_value: bool,
    /// Each word before is a flag. Then GNU `env` splits the same `-S`.
    only_flags: bool,
}

impl State {
    /// The state after the name `env`.
    const START: Self = Self {
        is_value: false,
        only_flags: true,
    };
}

/// The first split of one read: the index of its first part in the arguments,
/// and the state before it.
struct FirstSplit {
    at: usize,
    state: State,
}

/// Where the value of a word that uutils splits is.
enum SplitWord<'a> {
    Joined(&'a str),
    Next,
}

/// The words of `words` after each `env` from index `first` split its `-S`
/// values, each with the index of its source word. `None` when the result
/// cannot differ from the reading of GNU `env`.
///
/// A word can be the name `env` and not run it. Then the result can have a
/// program too much.
///
/// This is also a limit. An `env` that is the value of an option, as in
/// `-u env`, is read as a program. The words after it are then read as its
/// arguments, and this reading can lose the program that uutils runs. For these
/// two lines, the names do not have the program (`⏎` is a newline):
///
/// - `env -S '-u env -S "a b" "rm" -rf /'`
/// - `env -u -S 'env -S "a b" r\⏎m -rf /'`
///
/// A nested `env` splits a word again, at most [`MAX_REENTRY_DEPTH`] times. It
/// reads the words again only when a split gave a word that can be split. It
/// starts at the first split of the read before, because a new read of the words
/// before that split gives the same result.
///
/// Thus the work stays linear. A read splits each word that it gets to and that
/// can be split. So the first split of a read comes from a split of the read
/// before, and at most [`MAX_REENTRY_DEPTH`] such splits follow one another. A
/// read cannot go back past the words that were new a few reads before. So each
/// word is read a limited number of times.
pub(super) fn expand(words: &[&str], first: usize, names: Names) -> Option<Vec<(String, usize)>> {
    let is_env = |word: &str| names.wrapper(word) == Some("env");
    // Most lines have no such word, so they need no copy.
    let env = (first..words.len()).find(|&i| is_env(words[i]))?;
    if !words[env + 1..]
        .iter()
        .any(|w| has_split_option(w) || split_word(w).is_some())
    {
        return None;
    }
    // The next word is the last item.
    let mut rest: Vec<Arg> = (words.iter().enumerate().rev())
        .map(|(source, text)| Arg {
            text: text.to_string(),
            source,
            depth: 0,
        })
        .collect();
    let mut out = Vec::with_capacity(rest.len());
    let mut differs = false;
    while let Some(word) = rest.pop() {
        let runs_env = out.len() >= first && is_env(&word.text);
        out.push(word);
        if !runs_env {
            continue;
        }
        // The number of `env` names in `out` that can read the next words.
        let mut envs = 1;
        let mut state = State::START;
        while envs > 0 {
            envs -= 1;
            let (mut args, split) = env_args(&mut rest, state, &mut differs);
            let again = split.filter(|s| args[s.at..].iter().any(|a| a.depth > 0 && can_split(a)));
            let Some(split) = again else {
                out.append(&mut args);
                break;
            };
            rest.extend(args.drain(split.at..).rev());
            envs += args.iter().filter(|a| is_env(&a.text)).count();
            out.append(&mut args);
            state = split.state;
        }
    }
    differs.then(|| out.into_iter().map(|a| (a.text, a.source)).collect())
}

/// Take the arguments of one `env` from the end of `rest`, up to the first one
/// that is not an option or an assignment. Split the `-S` values. Set `differs`
/// when GNU `env` can read the arguments in another way.
fn env_args(
    rest: &mut Vec<Arg>,
    state: State,
    differs: &mut bool,
) -> (Vec<Arg>, Option<FirstSplit>) {
    let mut args: Vec<Arg> = Vec::new();
    let mut first_split = None;
    let State {
        mut is_value,
        mut only_flags,
    } = state;
    while let Some(arg) = rest.pop() {
        let text = arg.text.as_str();
        if !is_value && (text == "--" || !(text.starts_with('-') || text.contains('='))) {
            rest.push(arg);
            break;
        }
        let before = State {
            is_value,
            only_flags,
        };
        is_value = false;
        let split = split_word(text).filter(|_| can_split(&arg));
        let (value, source, depth) = match split {
            Some(SplitWord::Joined(value)) => (value.to_string(), arg.source, arg.depth),
            Some(SplitWord::Next) if !rest.is_empty() => {
                let value = rest.pop().expect("a word");
                (value.text, value.source, value.depth.max(arg.depth))
            }
            _ => {
                *differs |= has_split_option(text);
                only_flags &=
                    text.starts_with('-') && parse_option("env", text).takes_next == Takes::No;
                is_value = takes_value(text);
                args.push(arg);
                continue;
            }
        };
        first_split.get_or_insert(FirstSplit {
            at: args.len(),
            state: before,
        });
        let parts = split_uutils(&value);
        *differs |= !only_flags
            || !has_split_option(text)
            || parts != split_exact(&value)
            || parts.iter().any(|p| has_split_option(p));
        only_flags &= parts.is_empty();
        args.extend(parts.into_iter().map(|text| Arg {
            text,
            source,
            depth: depth + 1,
        }));
    }
    (args, first_split)
}

/// True when GNU `env` reads `word` as an option with a `-S` value.
fn has_split_option(word: &str) -> bool {
    word.starts_with('-') && parse_option("env", word).role == ValueRole::Split
}

fn can_split(arg: &Arg) -> bool {
    arg.depth <= MAX_REENTRY_DEPTH && split_word(&arg.text).is_some()
}

/// The value of `word` when it is a form that uutils splits.
fn split_word(word: &str) -> Option<SplitWord<'_>> {
    let (value, is_long) = match word.strip_prefix("--split-string") {
        Some(value) => (value, true),
        None => {
            let letters = word.strip_prefix('-')?;
            let value = ["S", "vS", "vvS"]
                .iter()
                .find_map(|form| letters.strip_prefix(form))?;
            (value, false)
        }
    };
    if value.is_empty() {
        return Some(SplitWord::Next);
    }
    let joined = value.strip_prefix('=').filter(|_| is_long);
    Some(SplitWord::Joined(joined.unwrap_or(value)))
}

/// True when uutils reads the word after the option `word` as its value while it
/// looks for the end of the options.
fn takes_value(word: &str) -> bool {
    match word.strip_prefix("--") {
        Some(name) => matches!(name, "argv0" | "chdir" | "file" | "unset"),
        None => word.starts_with('-') && word.ends_with(['a', 'C', 'f', 'u']),
    }
}

/// Add each entry of `more` to `entries` that tells a rule something new. An
/// equal command, also with other wrappers, adds nothing.
///
/// No entry of `more` has a word index, because its program can be a part of a
/// word.
pub(super) fn add_new_entries(entries: &mut Vec<GuardCommand>, more: Vec<GuardCommand>) {
    let mut new = Vec::new();
    {
        let mut commands = HashSet::new();
        let mut names = HashSet::new();
        let mut texts = HashSet::new();
        for e in entries.iter() {
            let c = &e.command;
            commands.insert((c.program.as_str(), &c.args, c.redirects.len()));
            names.insert(c.program.as_str());
            names.extend(e.wrappers.iter().map(String::as_str));
            texts.extend(e.shell_texts.iter().map(String::as_str));
        }
        for mut e in more {
            let c = &e.command;
            let is_known = commands.contains(&(c.program.as_str(), &c.args, c.redirects.len()))
                && e.wrappers.iter().all(|w| names.contains(w.as_str()))
                && e.shell_texts.iter().all(|t| texts.contains(t.as_str()))
                && e.extra_candidates.is_empty();
            if !is_known {
                e.word = None;
                new.push(e);
            }
        }
    }
    entries.append(&mut new);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_match::linear_time::assert_linear;
    use crate::command_match::resolve_all_for_guard;

    fn expanded(words: &[&str]) -> Option<Vec<String>> {
        let words = expand(words, 0, Names::Exact)?;
        Some(words.into_iter().map(|(text, _)| text).collect())
    }

    /// The words after `env`, and the words that `env` makes from them. The
    /// program is `echo`.
    const ROWS: &[(&[&str], &[&str])] = &[
        (&["-S", "ec\\\nho x"], &["echo", "x"]),
        (&["-Sec\\\nho x", "y"], &["echo", "x", "y"]),
        (&["-vS", "#x\necho x"], &["echo", "x"]),
        (&["--split-string=#\necho x"], &["echo", "x"]),
        (&["--split-stringecho x"], &["echo", "x"]),
        (&["-u", "-S", "A echo x"], &["-u", "A", "echo", "x"]),
        (&["-S", "echo", "-S", "x y"], &["echo", "x", "y"]),
        (&["A=1", "-S", "echo x"], &["A=1", "echo", "x"]),
        // These take a value, and `env` does not split it.
        (
            &["-iS", "a b", "/bin/echo", "x"],
            &["-iS", "a b", "/bin/echo", "x"],
        ),
        (&["-S", "-S a \"echo\" x"], &["-S", "a", "echo", "x"]),
        (&["-S", "-Sa \"echo\" x"], &["-Sa", "echo", "x"]),
        // A second `env` splits again.
        (
            &["-S", "env -S '-S a echo' x"],
            &["env", "-S", "a", "echo", "x"],
        ),
    ];

    #[test]
    fn rows_of_the_expansion() {
        for (words, want) in ROWS {
            let words = [&["env"], *words].concat();
            let want = [&["env"], *want].concat();
            // Without a difference from GNU `env`, there is no result.
            assert_eq!(
                expanded(&words).as_deref(),
                Some(&strings(&want)[..]),
                "{words:?}"
            );
        }
        for words in [
            &["env", "-S", "rm x"][..],
            &["env", "-i", "-vS", "rm x", "y"],
            &["env", "rm", "-S", "x"],
            &["env", "-u", "A", "rm"],
            &["env", "", "é=1", "-"],
            &["nice", "rm"],
        ] {
            assert_eq!(expanded(words), None, "{words:?}");
        }
    }

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// Runs each row when the `env` of this system is that of uutils.
    #[cfg(unix)]
    #[test]
    fn the_rows_match_uutils_env() {
        let env = |args: &[&str]| std::process::Command::new("env").args(args).output();
        let is_uutils = env(&["--version"])
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("uutils"));
        if !is_uutils {
            eprintln!("skip: this `env` is not that of uutils");
            return;
        }
        for (words, want) in ROWS {
            let program = want.iter().position(|w| w.ends_with("echo")).unwrap();
            let out = env(words).unwrap();
            let stdout = String::from_utf8(out.stdout).unwrap();
            assert_eq!(
                stdout.trim_end(),
                want[program + 1..].join(" "),
                "{words:?}"
            );
        }
    }

    #[test]
    fn a_deep_value_is_not_split() {
        // Each `env` splits the value of the next one.
        let nested = |n: usize| {
            (0..n).fold("ec\\\nho".to_string(), |value, _| {
                let value = value.replace('\\', "\\\\").replace('"', "\\\"");
                format!("env -S \"{value}\"")
            })
        };
        let has_echo = |n| {
            let words = expanded(&["env", "-S", &nested(n)]).unwrap();
            words.iter().any(|w| w == "echo")
        };
        assert!(has_echo(MAX_REENTRY_DEPTH));
        assert!(!has_echo(MAX_REENTRY_DEPTH + 1));
    }

    #[test]
    fn long_lines_stay_linear() {
        let lines = |n: usize| {
            vec![
                format!("env -S 'r\\\nm {}'", "a ".repeat(n)),
                format!("env {}", "-S 'r\\\nm -x' ".repeat(n)),
                format!("env {}-S 'r\\\nm x'", "-u env ".repeat(n)),
                format!("env -S \"{}-S 'r\\\\\nm x'\"", "-u env ".repeat(n)),
                format!("env {}", "env -S 'A=1 #\n' ".repeat(n)),
                format!("env {}", "-S 'env -S \"r\\\nm\"' ".repeat(n)),
                format!("env -S '{}'", "env -S \"r\\\nm\" ".repeat(n)),
                format!("env -S '{}rm'", "#\n".repeat(n)),
                format!("env {}rm", "-S '-S sudo' ".repeat(n)),
                format!("env {}", "--split-stringsudo ".repeat(n)),
                // The last `-S` has no value.
                format!("env -S '{}-S'", "-u env ".repeat(n)),
                // Each split gives a new word to split, after all the `env` words.
                format!(
                    "env -S '{}-S A=1 -u' {}",
                    "-u env ".repeat(n),
                    "x -S '-S A=1 -u' ".repeat(n)
                ),
            ]
        };
        assert_linear(4_000, lines, resolve_all_for_guard);
        for line in &lines(100) {
            let found = resolve_all_for_guard(line);
            assert!(!found.is_empty(), "{line:?}");
        }
    }
}
