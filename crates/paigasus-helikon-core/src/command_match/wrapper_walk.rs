//! The walk over the words after the first wrapper.
//!
//! The walk goes through the words once, from left to right, with a small set
//! of states. Each state knows the active wrapper and what the next word must
//! be. When a word can have more than one meaning, the walk keeps one state for
//! each meaning, and it gives all the possible programs.

use std::collections::HashMap;

use super::wrapper_options::{is_duration, parse_option, Takes, ValueRole};
use super::{is_env_assignment, is_wrapper};

/// One possible program of a segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reading {
    /// Index of the word that gives the program: the program word, the wrapper,
    /// or the option or value word for `-S` and `-a`. Readings are unique by
    /// (at, program) and sorted by `at`.
    pub(super) at: usize,
    pub(super) program: String,
    /// Arguments that come before `words[args_from..]`: the other parts of a
    /// split `-S` value. Empty otherwise.
    pub(super) lead_args: Vec<String>,
    /// The first word index of the remaining arguments.
    pub(super) args_from: usize,
    /// True for the reading of the main state.
    pub(super) main: bool,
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
    /// The word index of the active wrapper.
    wrapper: usize,
    kind: Kind,
    /// True for the main state. The main state reads each unknown option as a
    /// flag.
    main: bool,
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
}

/// The data that the walk collects.
struct Walker<'a> {
    words: &'a [&'a str],
    readings: Vec<Reading>,
    /// The index in `readings` of each (at, program).
    seen: HashMap<(usize, String), usize>,
    removed: Vec<usize>,
}

impl Walker<'_> {
    /// Add a reading once. If it is there already, only `main` can change.
    fn add(&mut self, at: usize, program: &str, lead_args: Vec<String>, main: bool) {
        let key = (at, program.to_string());
        if let Some(&k) = self.seen.get(&key) {
            self.readings[k].main |= main;
            return;
        }
        self.seen.insert(key, self.readings.len());
        self.readings.push(Reading {
            at,
            program: program.to_string(),
            lead_args,
            args_from: at + 1,
            main,
        });
    }

    /// Add a reading with the wrapper at `wrapper` as the program.
    fn add_wrapper(&mut self, wrapper: usize, main: bool) {
        self.add(wrapper, self.words[wrapper], Vec::new(), main);
    }

    /// Add the reading of a command value, if `role` gives one. `at` is the
    /// word that holds the value. The remaining arguments start after it.
    fn add_value(&mut self, at: usize, value: &str, role: ValueRole) {
        match role {
            ValueRole::Plain => {}
            ValueRole::Argv0 => {
                if !value.is_empty() {
                    self.add(at, value, Vec::new(), false);
                }
            }
            ValueRole::Split => {
                let mut parts = value.split([' ', '\t']).filter(|p| !p.is_empty());
                if let Some(first) = parts.next() {
                    let lead = parts.map(str::to_string).collect();
                    self.add(at, first, lead, false);
                }
            }
        }
    }
}

/// Add `state` to `states`. A state with the same wrapper name and kind
/// merges with it. Then there are at most a few states for each wrapper name,
/// and the work for each word is constant. The merged state is main if one of
/// the two is main. It keeps the wrapper index of the main state, else the
/// later index.
fn push(states: &mut Vec<State>, words: &[&str], state: State) {
    for old in states.iter_mut() {
        if old.kind == state.kind && words[old.wrapper] == words[state.wrapper] {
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

/// The first state after the wrapper `word`.
fn start_kind(word: &str) -> Kind {
    if word == "timeout" {
        Kind::Duration
    } else {
        Kind::Normal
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
/// the first wrapper. The words before it are assignments or empty.
pub(super) fn walk(words: &[&str], first_wrapper: usize) -> Walk {
    let mut walker = Walker {
        words,
        readings: Vec::new(),
        seen: HashMap::new(),
        removed: vec![first_wrapper],
    };
    let mut states = vec![State {
        wrapper: first_wrapper,
        kind: start_kind(words[first_wrapper]),
        main: true,
    }];
    let mut next = Vec::new();
    for (i, &word) in words.iter().enumerate().skip(first_wrapper + 1) {
        if states.is_empty() {
            break;
        }
        next.clear();
        for &state in &states {
            step(&mut walker, &mut next, state, i, word);
        }
        std::mem::swap(&mut states, &mut next);
    }
    // When the words end, each live state gives its wrapper.
    for state in &states {
        walker.add_wrapper(state.wrapper, state.main);
    }
    let mut readings = walker.readings;
    readings.sort_by_key(|r| r.at);
    Walk {
        readings,
        removed: walker.removed,
    }
}

/// Apply the word `word` at index `i` to one state. Push the states that come
/// after it to `next`.
fn step(walker: &mut Walker<'_>, next: &mut Vec<State>, state: State, i: usize, word: &str) {
    let words = walker.words;
    let wrapper = words[state.wrapper];
    let after = match state.kind {
        Kind::Value(after, role) => {
            walker.add_value(i, word, role);
            push(next, words, state.to(after));
            return;
        }
        Kind::Normal => After::Normal,
        Kind::Duration => After::Duration,
    };
    if word.is_empty() {
        push(next, words, state);
        return;
    }
    if word.starts_with('-') {
        let option = parse_option(wrapper, word);
        if option.wrapper_reading {
            walker.add_wrapper(state.wrapper, false);
        }
        if let Some(joined) = &option.joined {
            walker.add_value(i, joined, option.role);
        }
        match option.takes_next {
            Takes::No => push(next, words, state),
            Takes::Yes => push(
                next,
                words,
                State {
                    kind: Kind::Value(after, option.role),
                    ..state
                },
            ),
            Takes::Maybe => {
                push(next, words, state);
                push(
                    next,
                    words,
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
            walker.add(i, word, Vec::new(), false);
        }
        push(next, words, state.to(After::Normal));
    } else if is_assignment(wrapper, word) {
        push(next, words, state);
    } else if is_wrapper(word) {
        if walker.removed.last() != Some(&i) {
            walker.removed.push(i);
        }
        push(
            next,
            words,
            State {
                wrapper: i,
                kind: start_kind(word),
                main: state.main,
            },
        );
    } else if is_number(word) {
        walker.add(i, word, Vec::new(), false);
        push(next, words, state);
    } else {
        // The program. The state ends.
        walker.add(i, word, Vec::new(), state.main);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(words: &[&str]) -> Walk {
        let first = words.iter().position(|w| is_wrapper(w)).expect("a wrapper");
        walk(words, first)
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
        assert_eq!(sh.lead_args, ["-c", "id"]);
        assert_eq!(sh.args_from, 3);
        assert!(!sh.main);
        let w = run(&["env", "--split=sh -c id", "echo"]);
        assert_eq!(w.readings[0].at, 1);
        assert_eq!(w.readings[0].program, "sh");
        assert_eq!(w.readings[0].args_from, 2);
        let w = run(&["env", "-a", "rm", "busybox", "-rf", "/"]);
        let rm = &w.readings[0];
        assert_eq!((rm.at, rm.args_from), (2, 3));
        assert!(rm.lead_args.is_empty());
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
        ("sudo", "-i", &[]),
        ("sudo", "-k", &[]),
        ("sudo", "-l", &[]),
        ("sudo", "-n", &[]),
        ("sudo", "-s", &[]),
        ("sudo", "-v", &[]),
        ("sudo", "--askpass", &[]),
        ("sudo", "--background", &[]),
        ("sudo", "--bell", &[]),
        ("sudo", "--help", &[]),
        ("sudo", "--list", &[]),
        ("sudo", "--login", &[]),
        ("sudo", "--no-update", &[]),
        ("sudo", "--non-interactive", &[]),
        ("sudo", "--preserve-env", &[]),
        ("sudo", "--preserve-groups", &[]),
        ("sudo", "--remove-timestamp", &[]),
        ("sudo", "--reset-timestamp", &[]),
        ("sudo", "--set-home", &[]),
        ("sudo", "--shell", &[]),
        ("sudo", "--stdin", &[]),
        ("sudo", "--validate", &[]),
        ("sudo", "--version", &[]),
        ("sudo", "-e", &["sudo"]),
        ("sudo", "--edit", &["sudo"]),
        ("doas", "-L", &[]),
        ("doas", "-n", &[]),
        ("doas", "-s", &[]),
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
