//! The walk over the words after the first wrapper.
//!
//! The walk goes through the words once, from left to right, with a small set
//! of states. Each state knows the active wrapper and what the next word must
//! be. When a word can have more than one meaning, the walk keeps one state for
//! each meaning, and it gives all the possible programs.

use std::collections::{HashMap, HashSet};

use super::shell_options::{is_followed_shell, ShellTexts, TextPlace};
use super::wrapper_options::{is_duration, parse_option, Takes, ValueRole};
use super::{is_c_word, is_env_assignment, wrapper_name, SHELLS};

/// One possible program of a segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reading {
    /// Index of the word that gives the program: the program word, the wrapper,
    /// or the option or value word for `-S` and `-a`. Readings are sorted by
    /// `at`. They are unique by (at, program), but a shell in a split value
    /// can have one reading for each next `-c` part.
    pub(super) at: usize,
    pub(super) program: String,
    /// The number of parts after the program in the split value of word `at`.
    /// 0 when the program is not in a split value. The value is a suffix of
    /// the word, so [`last_parts`] gives these parts.
    pub(super) parts_after: usize,
    /// For a shell in a split value: the next `-c` part and, when that part is
    /// exactly `-c`, the part after it (0, 1 or 2 items). Empty otherwise.
    pub(super) c_parts: Vec<String>,
    /// For a shell: its possible command texts, as [`ShellTexts`] gives them. A
    /// text that an earlier reading has is not here.
    pub(super) shell_texts: Vec<String>,
    /// The first word index of the remaining arguments.
    pub(super) args_from: usize,
    /// True for the reading of the main state.
    pub(super) main: bool,
}

/// The last `n` parts of `word`, in source order.
pub(super) fn last_parts(word: &str, n: usize) -> Vec<String> {
    let mut parts: Vec<String> = word
        .rsplit([' ', '\t'])
        .filter(|p| !p.is_empty())
        .take(n)
        .map(str::to_string)
        .collect();
    parts.reverse();
    parts
}

/// The result of the walk.
#[derive(Debug)]
pub(super) struct Walk {
    pub(super) readings: Vec<Reading>,
    /// Word indices of the removed wrappers, in source order.
    pub(super) removed: Vec<usize>,
}

/// The state that comes after a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum After {
    Normal,
    Duration,
}

/// What the next word must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// An option, an assignment, a wrapper or the program.
    Normal,
    /// The duration of `timeout`, or an option before it.
    Duration,
    /// The value of an option. Then the state goes to `After`. The role tells
    /// if the value gives a reading.
    Value(After, ValueRole),
}

/// One state of the walk.
#[derive(Debug, Clone, Copy)]
struct State {
    /// The word index of the active wrapper. For a wrapper in a split value,
    /// the index of the word that holds the value.
    wrapper: usize,
    /// The name of the active wrapper. A wrapper in a split value has no word
    /// of its own, so the state holds the name.
    name: &'static str,
    kind: Kind,
    /// True for the main state. The main state reads each unknown option as a
    /// flag.
    main: bool,
    /// True after an operand of `env` (an assignment) or of `timeout` (the
    /// duration). GNU getopt in these wrappers stops at the first operand, so
    /// a word that starts with `-` can then be the program.
    operand: bool,
}

impl State {
    /// The state after an option or a value: Normal or Duration.
    fn to(self, after: After) -> State {
        let kind = match after {
            After::Normal => Kind::Normal,
            After::Duration => Kind::Duration,
        };
        State { kind, ..self }
    }

    /// The state that reads a `-S` value of a part again. `env` puts such a
    /// value in the place of `-S` and reads it again. This state is not main,
    /// so the main reading does not change. `env` starts its options again, so
    /// the state has no operand.
    fn again(self) -> State {
        State {
            main: false,
            operand: false,
            ..self
        }
    }
}

/// Where a word comes from.
#[derive(Clone, Copy)]
struct Place<'p> {
    /// The index of the readings that the word gives: the word itself, or the
    /// word that holds the split value.
    at: usize,
    /// For a part of a split value: the parts after it. `None` for a word.
    rest: Option<&'p [&'p str]>,
    /// The index in `rest` of the next `-c` part.
    next_c: Option<usize>,
    /// For a part: the table of all the parts. `rest` is the end of them.
    texts: Option<&'p ShellTexts>,
}

/// The data that the walk collects.
struct Walker<'w> {
    words: &'w [&'w str],
    /// The command texts of a shell for each index of `words`.
    texts: ShellTexts,
    /// The command texts that a reading has. A text in a split value is the
    /// word that holds the value, and the number of parts from the text to the
    /// end of the value. Another text is a word, and 0.
    taken: HashSet<(usize, usize)>,
    readings: Vec<Reading>,
    /// The index in `readings` of each (at, program, `-c` part). The last item
    /// is for a shell in a split value only: the number of parts from its next
    /// `-c` part to the end of the value.
    seen: HashMap<(usize, String, Option<usize>), usize>,
    removed: Vec<usize>,
}

impl Walker<'_> {
    /// Add a reading once. If it is there already, only `main` can change.
    ///
    /// A shell in a split value is one reading for each next `-c` part, because
    /// each `-c` part can give a different payload. The reading copies at most
    /// two parts. Thus the work stays linear.
    fn add(&mut self, place: Place<'_>, program: &str, main: bool) {
        let rest = place.rest.unwrap_or(&[]);
        let next_c = place.next_c.filter(|_| SHELLS.contains(&program));
        let key = (
            place.at,
            program.to_string(),
            next_c.map(|c| rest.len() - c),
        );
        if let Some(&k) = self.seen.get(&key) {
            self.readings[k].main |= main;
            self.add_shell_texts(k, place, program);
            return;
        }
        let mut c_parts = Vec::new();
        if let Some(c) = next_c {
            c_parts.push(rest[c].to_string());
            if rest[c] == "-c" {
                c_parts.extend(rest.get(c + 1).map(|p| p.to_string()));
            }
        }
        let k = self.readings.len();
        self.seen.insert(key, k);
        self.readings.push(Reading {
            at: place.at,
            program: program.to_string(),
            parts_after: rest.len(),
            c_parts,
            shell_texts: Vec::new(),
            args_from: place.at + 1,
            main,
        });
        self.add_shell_texts(k, place, program);
    }

    /// Add the command texts of the shell `program` to reading `k`. Many shells
    /// can share one text. Only the first of them gets it, so a long text is
    /// copied once.
    fn add_shell_texts(&mut self, k: usize, place: Place<'_>, program: &str) {
        if !is_followed_shell(program) {
            return;
        }
        let rest = place.rest.unwrap_or(&[]);
        let after = place.at + 1;
        let places = match place.texts {
            Some(parts) => parts.places(program, parts.len() - rest.len()),
            None => self.texts.places(program, after),
        };
        for text in places {
            let (key, text) = match text {
                TextPlace::Here(i) => match place.texts {
                    Some(parts) => {
                        let to_end = parts.len() - i;
                        ((place.at, to_end), rest[rest.len() - to_end])
                    }
                    None => ((i, 0), self.words[i]),
                },
                TextPlace::After(i) => ((after + i, 0), self.words[after + i]),
            };
            if !text.is_empty() && self.taken.insert(key) {
                self.readings[k].shell_texts.push(text.to_string());
            }
        }
    }

    /// Add a reading with the wrapper of `state` as the program.
    fn add_wrapper(&mut self, state: State, main: bool) {
        let place = Place {
            at: state.wrapper,
            rest: None,
            next_c: None,
            texts: None,
        };
        self.add(place, state.name, main);
    }

    /// Add the reading of an `Argv0` value, or of a `Split` value in a part.
    /// For a `Split` value in a part, the caller also reads the value again.
    fn add_value(&mut self, place: Place<'_>, value: &str, role: ValueRole) {
        match role {
            ValueRole::Plain => {}
            ValueRole::Argv0 | ValueRole::Split => {
                // A part has no space or tab, so a `Split` value is one word.
                if !value.is_empty() {
                    self.add(place, value, false);
                }
            }
        }
    }
}

/// Add `state` to `states`. A state with the same wrapper name, kind and
/// operand flag merges with it. Then there are at most a few states for each
/// wrapper name, and the work for each word is constant. The merged state is
/// main if one of the two is main. It keeps the wrapper index of the main
/// state, else the later index.
fn push(states: &mut Vec<State>, state: State) {
    for old in states.iter_mut() {
        if old.kind == state.kind && old.operand == state.operand && old.name == state.name {
            if state.main && !old.main {
                old.wrapper = state.wrapper;
            } else if state.main == old.main {
                old.wrapper = old.wrapper.max(state.wrapper);
            }
            old.main |= state.main;
            return;
        }
    }
    states.push(state);
}

/// The first state after the wrapper `name`. `at` is the word that gives the
/// wrapper.
fn start(at: usize, name: &'static str, main: bool) -> State {
    State {
        wrapper: at,
        name,
        kind: if name == "timeout" {
            Kind::Duration
        } else {
            Kind::Normal
        },
        main,
        operand: false,
    }
}

/// True if `word` is an assignment after the wrapper `wrapper`.
fn is_assignment(wrapper: &str, word: &str) -> bool {
    is_env_assignment(word)
        || (wrapper == "env" && word.contains('='))
        || (wrapper == "sudo" && word.contains('=') && !word.starts_with('/'))
}

/// True for a word of only digits and `.`, as `nice 5`.
fn is_number(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Walk `words` (texts, empty words included) from `first_wrapper`, the index of
/// the first wrapper. `name` is the [`wrapper_name`] of that word. The words
/// before it are assignments or empty.
pub(super) fn walk(words: &[&str], first_wrapper: usize, name: &'static str) -> Walk {
    let mut walker = Walker {
        words,
        texts: ShellTexts::new(words, None),
        taken: HashSet::new(),
        readings: Vec::new(),
        seen: HashMap::new(),
        removed: vec![first_wrapper],
    };
    let mut states = vec![start(first_wrapper, name, true)];
    let mut next = Vec::new();
    for (i, &word) in words.iter().enumerate().skip(first_wrapper + 1) {
        if states.is_empty() {
            break;
        }
        next.clear();
        let place = Place {
            at: i,
            rest: None,
            next_c: None,
            texts: None,
        };
        for &state in &states {
            step(&mut walker, &mut next, None, state, word, place);
        }
        std::mem::swap(&mut states, &mut next);
    }
    // When the words end, each live state gives its wrapper.
    for &state in &states {
        walker.add_wrapper(state, state.main);
    }
    let mut readings = walker.readings;
    readings.sort_by_key(|r| r.at);
    Walk {
        readings,
        removed: walker.removed,
    }
}

/// Read the parts of the split value `value` as the next words of `state`, as
/// GNU `env` does. `at` is the word that holds the value. The states after the
/// value go to `next`. A state that finds the program in a part goes to `next`
/// too: the walk continues to the program after the value, as for a value.
fn read_parts(
    walker: &mut Walker<'_>,
    next: &mut Vec<State>,
    state: State,
    value: &str,
    at: usize,
) {
    let parts: Vec<&str> = value.split([' ', '\t']).filter(|p| !p.is_empty()).collect();
    let mut states = vec![state];
    let mut after = Vec::new();
    // For each part index, the next `-c` part at or after it. One pass from
    // right to left keeps the work linear.
    let mut next_c = vec![None; parts.len() + 1];
    for k in (0..parts.len()).rev() {
        next_c[k] = if is_c_word(parts[k]) {
            Some(k)
        } else {
            next_c[k + 1]
        };
    }
    let texts = ShellTexts::new(&parts, Some(&walker.texts.from(at + 1)));
    for k in 0..parts.len() {
        if states.is_empty() {
            break;
        }
        after.clear();
        let place = Place {
            at,
            rest: Some(&parts[k + 1..]),
            next_c: next_c[k + 1].map(|c| c - (k + 1)),
            texts: Some(&texts),
        };
        for &s in &states {
            step(walker, &mut after, Some(&mut *next), s, parts[k], place);
        }
        std::mem::swap(&mut states, &mut after);
    }
    for s in states {
        push(next, s);
    }
}

/// Apply the word `word` to one state. Push the states that come after it to
/// `next`. For a part of a split value, `done` gets the states that found the
/// program; for a word, `done` is `None` and such a state ends.
///
/// For a nested split value, `step` calls itself to read the value again. The
/// depth of these calls is constant, because [`innermost_split_value`] first
/// removes all the joined levels. One call for each level would use the stack
/// for a long chain.
fn step(
    walker: &mut Walker<'_>,
    next: &mut Vec<State>,
    mut done: Option<&mut Vec<State>>,
    state: State,
    word: &str,
    place: Place<'_>,
) {
    let wrapper = state.name;
    let is_part = place.rest.is_some();
    // The word is the program. Its state ends, or for a part it goes to `done`.
    let program = |walker: &mut Walker<'_>, done: &mut Option<&mut Vec<State>>, main: bool| {
        walker.add(place, word, main && !is_part);
        if let Some(done) = done {
            push(done, state);
        }
    };
    let after = match state.kind {
        Kind::Value(after, role) => {
            if role == ValueRole::Split && !is_part {
                read_parts(walker, next, state.to(after), word, place.at);
            } else {
                walker.add_value(place, word, role);
                push(next, state.to(after));
                if role == ValueRole::Split {
                    step(walker, next, done, state.to(after).again(), word, place);
                }
            }
            return;
        }
        Kind::Normal => After::Normal,
        Kind::Duration => After::Duration,
    };
    if word.is_empty() {
        // One fork skips the empty word. The other reads it as an operand:
        // getopt then reads no more options, and `sudo -s` gives the next word
        // to the shell as the command.
        push(next, state);
        push(
            next,
            State {
                main: false,
                operand: true,
                ..state.to(After::Normal)
            },
        );
        return;
    }
    if word.starts_with('-') {
        if state.operand {
            // After an operand, getopt reads no more options. One fork takes
            // the word as the program. The other reads it as an option, as
            // below.
            program(walker, &mut done, false);
        }
        if word == "--" {
            // Getopt reads no more options after `--`. So the next word can be
            // the program, also when it starts with `-`.
            push(
                next,
                State {
                    operand: true,
                    ..state
                },
            );
            return;
        }
        let option = parse_option(wrapper, word);
        if option.wrapper_reading {
            walker.add_wrapper(state, false);
        }
        if let Some(joined) = option.joined {
            if option.role == ValueRole::Split {
                // A joined value takes no next word.
                if !is_part {
                    read_parts(walker, next, state, joined, place.at);
                    return;
                }
                walker.add_value(place, joined, option.role);
                push(next, state);
                // As above, `env` reads the value again.
                let value = innermost_split_value(wrapper, joined);
                if !value.is_empty() {
                    step(walker, next, done, state.again(), value, place);
                }
                return;
            }
            walker.add_value(place, joined, option.role);
        }
        match option.takes_next {
            Takes::No => push(next, state),
            Takes::Yes => push(
                next,
                State {
                    kind: Kind::Value(after, option.role),
                    ..state
                },
            ),
            Takes::Maybe => {
                push(next, state);
                push(
                    next,
                    State {
                        kind: Kind::Value(after, ValueRole::Plain),
                        main: false,
                        ..state
                    },
                );
            }
        }
        return;
    }
    if after == After::Duration {
        if !is_duration(word) {
            walker.add(place, word, false);
        }
        push(
            next,
            State {
                operand: true,
                ..state.to(After::Normal)
            },
        );
    } else if is_assignment(wrapper, word) {
        push(
            next,
            State {
                operand: state.operand || wrapper == "env",
                ..state
            },
        );
    } else if let Some(name) = wrapper_name(word) {
        let i = place.at;
        if is_part {
            // The reading with the wrapper as the program stays. The new state
            // reads the next parts as this wrapper does. It is not main, so
            // the main reading does not change.
            program(walker, &mut done, false);
            push(next, start(i, name, false));
        } else {
            if walker.removed.last() != Some(&i) {
                walker.removed.push(i);
            }
            push(next, start(i, name, state.main));
        }
    } else if is_number(word) {
        walker.add(place, word, false);
        push(next, state);
    } else {
        program(walker, &mut done, state.main);
    }
}

/// The value that `env` reads when `value` is a joined `-S` value of a part.
/// `env` can find `-S` with a joined value again, as in `-S-S-Srm`. This
/// function removes each such level. It is a loop, so a long chain does not use
/// the stack. Each level borrows from `value`, so the work stays linear.
fn innermost_split_value<'a>(wrapper: &str, mut value: &'a str) -> &'a str {
    while value.starts_with('-') {
        let option = parse_option(wrapper, value);
        match (option.role, option.joined) {
            (ValueRole::Split, Some(inner)) => value = inner,
            _ => break,
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(words: &[&str]) -> Walk {
        let (first, name) = words
            .iter()
            .enumerate()
            .find_map(|(i, w)| wrapper_name(w).map(|name| (i, name)))
            .expect("a wrapper");
        walk(words, first, name)
    }

    fn progs(words: &[&str]) -> Vec<String> {
        run(words).readings.into_iter().map(|r| r.program).collect()
    }

    fn line(text: &str) -> Vec<&str> {
        text.split(' ').collect()
    }

    #[test]
    fn rows_of_the_spec() {
        let rows: &[(&[&str], &[&str])] = &[
            (&["timeout", "5s", "rm", "x"], &["rm"]),
            (&["timeout", "$T", "rm", "x"], &["$T", "rm"]),
            (&["sudo", "--user", "root", "rm", "x"], &["rm"]),
            (&["sudo", "--us", "root", "rm", "x"], &["rm"]),
            (&["sudo", "-sp", "echo"], &["sudo"]),
            (&["sudo", "-n", "rm", "x"], &["rm"]),
            (&["sudo", "-h", "host", "rm", "x"], &["sudo", "host", "rm"]),
            (
                &["sudo", "-h", "host", "-u", "root", "rm", "x"],
                &["sudo", "host", "rm"],
            ),
            (&["sudo", "-p", "", "rm", "x"], &["rm"]),
            (&["sudo", "-e", "echo"], &["sudo", "echo"]),
            (&["env", "-S", "sh -c id", "echo"], &["sh", "echo"]),
            (
                &["env", "-a", "rm", "busybox", "-rf", "/"],
                &["rm", "busybox"],
            ),
            (&["env", "a-b=1", "rm", "x"], &["rm"]),
            (
                &["timeout", "--x", "env", "5s", "rm", "x"],
                &["timeout", "env", "5s", "rm"],
            ),
        ];
        for (words, want) in rows {
            assert_eq!(progs(words), *want, "{words:?}");
        }
    }

    #[test]
    fn the_split_value_gives_its_arguments() {
        let w = run(&["env", "-S", "sh -c\tid", "echo"]);
        let sh = &w.readings[0];
        assert_eq!((sh.at, sh.program.as_str()), (2, "sh"));
        assert_eq!(sh.parts_after, 2);
        assert_eq!(sh.c_parts, ["-c", "id"]);
        assert_eq!(last_parts("-Ssh -c\tid", sh.parts_after), ["-c", "id"]);
        assert_eq!(sh.args_from, 3);
        assert!(!sh.main);
        let w = run(&["env", "--split=sh -c id", "echo"]);
        assert_eq!(w.readings[0].at, 1);
        assert_eq!(w.readings[0].program, "sh");
        assert_eq!(w.readings[0].args_from, 2);
        let w = run(&["env", "-a", "rm", "busybox", "-rf", "/"]);
        let rm = &w.readings[0];
        assert_eq!((rm.at, rm.args_from), (2, 3));
        assert_eq!(rm.parts_after, 0);
        assert!(w.readings[1].main);
    }

    /// The value options of each wrapper, and the extra programs of each.
    const VALUES: &[(&str, &str, &[&str])] = &[
        ("sudo", "-C", &[]),
        ("sudo", "-D", &[]),
        ("sudo", "-T", &[]),
        ("sudo", "-U", &[]),
        ("sudo", "-c", &[]),
        ("sudo", "-g", &[]),
        ("sudo", "-p", &[]),
        ("sudo", "-r", &[]),
        ("sudo", "-t", &[]),
        ("sudo", "-u", &[]),
        ("sudo", "--close-from", &[]),
        ("sudo", "--chdir", &[]),
        ("sudo", "--command-timeout", &[]),
        ("sudo", "--other-user", &[]),
        ("sudo", "--login-class", &[]),
        ("sudo", "--group", &[]),
        ("sudo", "--prompt", &[]),
        ("sudo", "--role", &[]),
        ("sudo", "--type", &[]),
        ("sudo", "--user", &[]),
        ("sudo", "-R", &["sudo"]),
        ("sudo", "--chroot", &["sudo"]),
        ("doas", "-C", &[]),
        ("doas", "-u", &[]),
        ("timeout", "-k", &[]),
        ("timeout", "-s", &[]),
        ("timeout", "--kill-after", &[]),
        ("timeout", "--signal", &[]),
        ("nice", "-n", &[]),
        ("nice", "--adjustment", &[]),
        ("stdbuf", "-i", &[]),
        ("stdbuf", "-o", &[]),
        ("stdbuf", "-e", &[]),
        ("stdbuf", "--input", &[]),
        ("stdbuf", "--output", &[]),
        ("stdbuf", "--error", &[]),
        ("env", "-C", &[]),
        ("env", "-u", &[]),
        ("env", "--chdir", &[]),
        ("env", "--unset", &[]),
        ("env", "-S", &["v"]),
        ("env", "--split-string", &["v"]),
        ("env", "-a", &["v"]),
        ("env", "--argv0", &["v"]),
    ];

    /// The flags of each wrapper, and the extra programs of each.
    const FLAGS: &[(&str, &str, &[&str])] = &[
        ("sudo", "-A", &[]),
        ("sudo", "-B", &[]),
        ("sudo", "-E", &[]),
        ("sudo", "-H", &[]),
        ("sudo", "-K", &[]),
        ("sudo", "-N", &[]),
        ("sudo", "-P", &[]),
        ("sudo", "-S", &[]),
        ("sudo", "-V", &[]),
        ("sudo", "-b", &[]),
        ("sudo", "-i", &["sudo"]),
        ("sudo", "-k", &[]),
        ("sudo", "-l", &[]),
        ("sudo", "-n", &[]),
        ("sudo", "-s", &["sudo"]),
        ("sudo", "-v", &[]),
        ("sudo", "--askpass", &[]),
        ("sudo", "--background", &[]),
        ("sudo", "--bell", &[]),
        ("sudo", "--help", &[]),
        ("sudo", "--list", &[]),
        ("sudo", "--login", &["sudo"]),
        ("sudo", "--no-update", &[]),
        ("sudo", "--non-interactive", &[]),
        ("sudo", "--preserve-env", &[]),
        ("sudo", "--preserve-groups", &[]),
        ("sudo", "--remove-timestamp", &[]),
        ("sudo", "--reset-timestamp", &[]),
        ("sudo", "--set-home", &[]),
        ("sudo", "--shell", &["sudo"]),
        ("sudo", "--stdin", &[]),
        ("sudo", "--validate", &[]),
        ("sudo", "--version", &[]),
        ("sudo", "-e", &["sudo"]),
        ("sudo", "--edit", &["sudo"]),
        ("doas", "-L", &[]),
        ("doas", "-n", &[]),
        ("doas", "-s", &["doas"]),
        ("timeout", "-f", &[]),
        ("timeout", "-p", &[]),
        ("timeout", "-v", &[]),
        ("timeout", "--foreground", &[]),
        ("timeout", "--preserve-status", &[]),
        ("timeout", "--verbose", &[]),
        ("timeout", "--help", &[]),
        ("timeout", "--version", &[]),
        ("nice", "--help", &[]),
        ("nice", "--version", &[]),
        ("nice", "-10", &[]),
        ("nice", "--10", &[]),
        ("stdbuf", "--help", &[]),
        ("stdbuf", "--version", &[]),
        ("env", "-0", &[]),
        ("env", "-i", &[]),
        ("env", "-v", &[]),
        ("env", "--ignore-environment", &[]),
        ("env", "--null", &[]),
        ("env", "--debug", &[]),
        ("env", "--block-signal", &[]),
        ("env", "--default-signal", &[]),
        ("env", "--ignore-signal", &[]),
        ("env", "--list-signal-handling", &[]),
        ("env", "--help", &[]),
        ("env", "--version", &[]),
        ("nohup", "--help", &[]),
        ("nohup", "--version", &[]),
        ("command", "-p", &[]),
        ("command", "-v", &[]),
        ("command", "-V", &[]),
    ];

    /// The programs that the walk must give, in source order.
    fn want(extra: &[&str], wrapper: &str) -> Vec<String> {
        // A wrapper reading has the index of the wrapper, so it comes first. A
        // value reading comes after the option.
        let mut out: Vec<String> = extra.iter().map(|s| s.to_string()).collect();
        out.sort_by_key(|p| p.as_str() != wrapper);
        out.push("rm".into());
        out
    }

    #[test]
    fn known_value_options_give_only_rm() {
        for (w, o, extra) in VALUES {
            let mut words = vec![*w, *o, "v"];
            if *w == "timeout" {
                words.push("5");
            }
            words.extend(["rm", "x"]);
            assert_eq!(progs(&words), want(extra, w), "{words:?}");
        }
    }

    #[test]
    fn flags_give_only_rm() {
        for w in [
            "sudo", "doas", "timeout", "nice", "stdbuf", "env", "nohup", "command",
        ] {
            for o in ["-", "--"] {
                let mut words = vec![w, o];
                if w == "timeout" {
                    words.push("5");
                }
                words.extend(["rm", "x"]);
                assert_eq!(progs(&words), ["rm"], "{words:?}");
            }
        }
        for (w, o, extra) in FLAGS {
            let mut words = vec![*w, *o];
            if *w == "timeout" {
                words.push("5");
            }
            words.extend(["rm", "x"]);
            assert_eq!(progs(&words), want(extra, w), "{words:?}");
        }
    }

    #[test]
    fn the_main_reading() {
        let w = run(&line("sudo --x rm y"));
        let main: Vec<(&str, bool)> = w
            .readings
            .iter()
            .map(|r| (r.program.as_str(), r.main))
            .collect();
        assert_eq!(main, [("sudo", false), ("rm", true), ("y", false)]);
        let w = run(&line("sudo -u root rm x"));
        assert_eq!(w.readings.len(), 1);
        assert!(w.readings[0].main);
        assert_eq!(w.readings[0].program, "rm");
        // At the end of the words, the main state gives its wrapper.
        let w = run(&line("timeout 5"));
        assert!(w.readings[0].main);
    }

    #[test]
    fn value_takes_a_dash_word_and_an_empty_word() {
        assert_eq!(progs(&line("sudo -p -u rm echo x")), ["rm"]);
        assert_eq!(progs(&["sudo", "-p", "", "rm", "x"]), ["rm"]);
        // An empty word in a Normal state is skipped.
        assert_eq!(progs(&["sudo", "", "rm", "x"]), ["rm"]);
        // An empty value of `-a` or `-S` gives no reading.
        assert_eq!(progs(&["env", "-a", "", "rm"]), ["rm"]);
        assert_eq!(progs(&["env", "-S", " ", "rm"]), ["rm"]);
    }

    #[test]
    fn a_number_adds_a_reading() {
        assert_eq!(progs(&line("nice 5 rm x")), ["5", "rm"]);
    }

    #[test]
    fn the_duration() {
        assert_eq!(progs(&line("timeout 5s rm x")), ["rm"]);
        assert_eq!(progs(&line("timeout $T rm x")), ["$T", "rm"]);
        assert_eq!(progs(&line("timeout -k 3s 5m rm x")), ["rm"]);
        assert_eq!(progs(&line("timeout 5")), ["timeout"]);
    }

    #[test]
    fn assignments() {
        assert_eq!(progs(&line("sudo FOO=1 -u root rm x")), ["rm"]);
        assert_eq!(progs(&line("env a-b=1 rm x")), ["rm"]);
        assert_eq!(progs(&line("sudo a.b=1 rm x")), ["rm"]);
        assert_eq!(progs(&line("sudo /x=1 rm")), ["/x=1"]);
        // Words before the first wrapper are ignored.
        assert_eq!(progs(&line("A=1 sudo rm x")), ["rm"]);
    }

    #[test]
    fn nested_wrappers() {
        let w = run(&line("sudo -u root timeout -k 3s 5m nice -n 5 rm x"));
        let p: Vec<&str> = w.readings.iter().map(|r| r.program.as_str()).collect();
        assert_eq!(p, ["rm"]);
        assert_eq!(w.removed, [0, 3, 7]);
        let rm = &w.readings[0];
        assert_eq!((rm.at, rm.args_from), (10, 11));
    }

    #[test]
    fn askpass_then_a_value_option() {
        assert_eq!(progs(&line("sudo --askp -u root rm -rf /")), ["rm"]);
    }

    #[test]
    fn the_wrapper_reading_has_the_words_after_the_wrapper() {
        let w = run(&line("sudo -sp echo"));
        let r = &w.readings[0];
        assert_eq!((r.at, r.args_from, r.main), (0, 1, true));
    }

    #[test]
    fn a_wrapper_in_a_value_or_duration_state() {
        // `-u` takes `env` as its value, so `env` is not a wrapper.
        let w = run(&line("sudo -u env rm x"));
        assert_eq!(w.removed, [0]);
        assert_eq!(w.readings.len(), 1);
        assert_eq!(w.readings[0].program, "rm");
        // `env` in the place of the duration is not a duration.
        assert_eq!(progs(&line("timeout env rm x")), ["env", "rm"]);
    }

    #[test]
    fn many_wrappers_of_one_name_stay_few_states() {
        let mut words = vec!["sudo"];
        for _ in 0..10_000 {
            words.extend(["--x", "sudo"]);
        }
        words.extend(["rm", "x"]);
        let w = run(&words);
        assert!(w.readings.iter().any(|r| r.program == "rm" && r.main));
    }

    fn has(words: &[&str], program: &str) -> bool {
        progs(words).iter().any(|p| p == program)
    }

    #[test]
    fn a_split_value_is_read_again() {
        assert!(has(&line("env -S -u x rm -rf /"), "rm"));
        assert!(has(&line("env -S -u 5s rm"), "rm"));
        assert!(has(&["env", "-S", "-u x", "rm"], "rm"));
        assert!(has(&["env", "-vS", "-i rm", "y"], "rm"));
        assert!(has(&["env", "--split", "-u x", "rm"], "rm"));
        assert!(has(&["env", "--split-string=-u", "x", "rm"], "rm"));
        assert!(has(&["env", "-S-u", "x", "rm"], "rm"));
        // `-u x` takes `x` from the parts, so `rm` is the only program.
        let w = run(&line("env -S -u x rm -rf /"));
        let rm = &w.readings[0];
        assert_eq!(w.readings.len(), 1);
        assert_eq!((rm.program.as_str(), rm.at, rm.main), ("rm", 4, true));
        // A program in a part gets the parts after it.
        let w = run(&["env", "-vS", "-i rm -rf /", "y"]);
        let rm = &w.readings[0];
        assert_eq!((rm.program.as_str(), rm.at, rm.args_from), ("rm", 2, 3));
        assert_eq!(rm.parts_after, 2);
        assert!(!rm.main);
        assert_eq!(w.readings[1].program, "y");
        assert!(w.readings[1].main);
    }

    #[test]
    fn no_options_after_an_operand() {
        assert!(has(&line("env FOO=1 -x"), "-x"));
        let p = progs(&line("timeout 5 -k 1 rm"));
        assert_eq!(p, ["-k", "rm"]);
        // `sudo` reads options after an assignment.
        assert_eq!(progs(&line("sudo FOO=1 -u root rm x")), ["rm"]);
        // Before the operand, a `-` word is only an option.
        assert_eq!(progs(&line("env -i FOO=1 rm")), ["rm"]);
        // In a split value too.
        assert!(has(&["env", "-S", "A=1 -x"], "-x"));
    }

    #[test]
    fn no_options_after_an_empty_operand() {
        assert!(has(&["sudo", "-s", "", "-u"], "-u"));
        assert!(has(&["sudo", "-sp", "FOO=1", "", "-x"], "-x"));
        assert!(has(&["sudo", "-i", "", "-u", "root", "rm"], "-u"));
        // The fork that skips the empty word reads `-u root` as before.
        assert!(has(&["sudo", "-i", "", "-u", "root", "rm"], "rm"));
        let w = run(&["sudo", "-u", "root", "", "rm"]);
        assert_eq!(w.readings.len(), 1);
        assert_eq!(w.readings[0].program, "rm");
        assert!(w.readings[0].main);
        // The fork with the operand is not main.
        let w = run(&["sudo", "-s", "", "-u"]);
        let dash = w.readings.iter().find(|r| r.program == "-u").unwrap();
        assert!(!dash.main);
        // An empty duration of `timeout` is an operand too.
        assert!(has(&["timeout", "", "-k", "1", "rm"], "-k"));
        // A value takes the empty word, so it is no operand.
        assert_eq!(progs(&["sudo", "-p", "", "-u", "root", "rm"]), ["rm"]);
    }

    #[test]
    fn no_options_after_a_double_dash() {
        assert_eq!(progs(&line("env -- -C / echo")), ["-C", "echo"]);
        assert!(has(&line("sudo -- -u root rm"), "-u"));
        assert!(has(&line("timeout 5 -- -k 1 rm"), "-k"));
        assert!(has(&["env", "-S", "-- -x"], "-x"));
        // The words after `--` that do not start with `-` give the same result.
        // After an operand, `--` is also a program.
        for l in ["timeout 5 -- rm x", "env FOO=1 -- rm x"] {
            assert_eq!(progs(&line(l)), ["--", "rm"], "{l}");
        }
        assert_eq!(progs(&line("sudo -s -- rm x")), ["sudo", "rm"]);
        assert!(has(&["env", "-S", "-- rm x"], "rm"));
    }

    #[test]
    fn many_empty_words_stay_linear() {
        let mut words = vec!["sudo"];
        for _ in 0..100_000 {
            words.extend(["", "--x"]);
        }
        words.push("rm");
        let w = run(&words);
        assert!(w.readings.iter().any(|r| r.program == "rm"));
    }

    #[test]
    fn the_parts_of_a_split_value_stay_linear() {
        let mut value = String::new();
        for _ in 0..50_000 {
            value.push_str("--x a ");
        }
        let words = ["env", "-S", value.as_str(), "rm"];
        let w = run(&words);
        assert!(w.readings.iter().any(|r| r.program == "rm"));
        let total_parts_after: usize = w.readings.iter().map(|r| r.parts_after).sum();
        assert!(total_parts_after <= 2 * 100_000, "{total_parts_after}");
        let mut value = String::from("A=1");
        for _ in 0..50_000 {
            value.push_str(" -x rm");
        }
        let w = run(&["env", "-S", value.as_str()]);
        let total_parts_after: usize = w.readings.iter().map(|r| r.parts_after).sum();
        assert!(total_parts_after <= 4 * 100_000, "{total_parts_after}");
    }

    #[test]
    fn many_shells_in_a_split_value_stay_linear() {
        let value = "--x sh -c ".repeat(50_000);
        let w = run(&["env", "-S", value.as_str(), "rm x"]);
        let copied: usize = w.readings.iter().map(|r| r.c_parts.len()).sum();
        assert!(copied <= 4 * 50_000, "{copied}");
        assert!(w.readings.len() <= 4 * 50_000, "{}", w.readings.len());
        // Each `sh` gives a reading, because its next `-c` part is new.
        let shells = w.readings.iter().filter(|r| r.program == "sh").count();
        assert!(shells >= 50_000, "{shells}");
    }

    #[test]
    fn a_wrapper_in_a_split_value() {
        let rows: &[(&[&str], &[&str])] = &[
            (&["env", "-S", "sudo rm x"], &["env", "sudo", "rm"]),
            (&["env", "-vS", "timeout 5 rm x"], &["env", "timeout", "rm"]),
            (&["env", "-Ssudo rm x"], &["env", "sudo", "rm"]),
            (&["env", "--split-string=sudo rm x"], &["env", "sudo", "rm"]),
            (
                &["env", "-S", "sudo -u", "root", "rm", "x"],
                &["sudo", "root", "rm"],
            ),
            (
                &["env", "-S", "timeout", "5s", "rm", "x"],
                &["timeout", "5s", "rm"],
            ),
            (
                &["env", "-S", "sudo echo", "echo"],
                &["sudo", "echo", "echo"],
            ),
            (
                &["env", "-S", "sudo -u root timeout -k 3s 5m rm x"],
                &["env", "sudo", "timeout", "rm"],
            ),
        ];
        for (words, want) in rows {
            assert_eq!(progs(words), *want, "{words:?}");
        }
        for w in [
            "nice",
            "nohup",
            "stdbuf -oL",
            "env A=1",
            "command",
            "sudo -n",
            "doas",
            "timeout 5",
        ] {
            let value = format!("{w} rm x");
            assert!(
                progs(&["env", "-S", &value]).contains(&"rm".to_string()),
                "{value}"
            );
        }
    }

    #[test]
    fn a_nested_split_value_is_read_again() {
        let rows: &[&[&str]] = &[
            &["env", "-S", "-S -u x rm y"],
            &["env", "-S", "-S -C / rm y"],
            &["env", "-S", "env -S -u x rm y"],
            &["env", "-S", "-S-u x rm y"],
            &["env", "-S-S-Srm", "y"],
            &["env", "-S", "-Stimeout 5s rm y"],
            &["env", "-S", "-S timeout 5s rm y"],
            &["env", "-S", "-S -S-S -u x rm y"],
            &["env", "-S", "--split-string=--split-string=-u x rm y"],
            &["env", "-S", "--split-string= rm y"],
        ];
        for words in rows {
            assert!(progs(words).contains(&"rm".to_string()), "{words:?}");
        }
        // The readings of the first level stay.
        assert_eq!(
            progs(&["env", "-S", "-S -u x rm y"]),
            ["env", "-u", "x", "rm"]
        );
    }

    #[test]
    fn a_chain_of_joined_split_options_stays_linear() {
        let n = 100_000;
        let chain = format!("{}rm", "-S".repeat(n));
        let after_operand = format!("A=1 {chain}");
        let many = format!("{}rm", "-Ssudo ".repeat(n));
        for value in [&chain, &after_operand, &many] {
            let w = run(&["env", "-S", value.as_str()]);
            assert!(w.readings.iter().any(|r| r.program == "rm"));
            let bytes: usize = w.readings.iter().map(|r| r.program.len()).sum();
            assert!(bytes <= 8 * value.len(), "{bytes}");
        }
    }

    #[test]
    fn many_wrappers_in_split_values_stay_linear() {
        let n = 100_000;
        let all = "sudo --x env --y timeout 5 nice --z nohup command doas stdbuf ";
        for value in ["sudo ".repeat(n), all.repeat(n / 10)] {
            let w = run(&["env", "-S", value.as_str(), "rm"]);
            assert!(w.readings.iter().any(|r| r.program == "rm"));
            assert!(w.readings.len() <= n, "{}", w.readings.len());
        }
        for value in ["sudo -u", "sudo rm -x"] {
            let mut words = vec!["env"];
            for _ in 0..n {
                words.extend(["-S", value]);
            }
            words.push("rm");
            let w = run(&words);
            assert!(w.readings.iter().any(|r| r.program == "rm"));
            assert!(w.readings.len() <= 6 * n, "{}", w.readings.len());
        }
    }

    #[test]
    fn the_state_set_stays_small() {
        let mut words = vec!["sudo"];
        for _ in 0..100_000 {
            words.extend(["--x", "a"]);
        }
        let w = run(&words);
        assert!(!w.readings.is_empty());
        assert!(w.readings.len() <= 100_001);
    }
}
