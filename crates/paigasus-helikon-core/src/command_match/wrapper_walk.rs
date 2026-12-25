//! The walk over the words after the first wrapper.
//!
//! The walk goes through the words once, from left to right, with a small set
//! of states. Each state knows the active wrapper and what the next word must
//! be. When a word can have more than one meaning, the walk keeps one state for
//! each meaning, and it gives all the possible programs.

use std::collections::{HashMap, HashSet};

use super::cmd_exe::Platform;
use super::exact_value::{ExactText, ExactValue, PartPlace, Tail};
use super::shell_options::{ShellTexts, TextPlace, MORE_SHELLS};
use super::split_value::split_exact;
use super::wrapper_options::{
    dash_split_value, is_duration, is_long_unset, joined_split_value, parse_option, Takes,
    ValueRole,
};
use super::{is_c_word, is_env_assignment, wrapper_name, MAX_REENTRY_DEPTH, SHELLS, WRAPPERS};

/// How a word is compared with the names of the wrappers and the shells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Names {
    /// The word is equal to the name. The deny rules, the allow rules and the
    /// destructive guards use this mode.
    Exact,
    /// The base name of the word is equal to the name, without case. So
    /// `/usr/bin/env` is `env`. On Windows, `ENV.EXE` and `C:\x\env.exe` are `env`
    /// too. See [`Platform::base_name`]. Only the privilege guard uses this mode.
    Base(Platform),
}

impl Names {
    /// The wrapper that `word` names, if it is one.
    pub(super) fn wrapper(self, word: &str) -> Option<&'static str> {
        match self {
            Names::Exact => wrapper_name(word),
            Names::Base(platform) => find_base(WRAPPERS, word, platform),
        }
    }

    /// The shell that `word` names, if the matcher follows its command text.
    pub(super) fn shell(self, word: &str) -> Option<&'static str> {
        [SHELLS, MORE_SHELLS]
            .into_iter()
            .find_map(|shells| match self {
                Names::Exact => shells.iter().copied().find(|&s| s == word),
                Names::Base(platform) => find_base(shells, word, platform),
            })
    }

    /// True when `word` names a shell of `SHELLS`. Only these shells have a
    /// reading for an exact `-c` word.
    pub(super) fn is_c_shell(self, word: &str) -> bool {
        self.shell(word).is_some_and(|s| SHELLS.contains(&s))
    }
}

/// The part of `word` after its last `/`.
pub(super) fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// The item of `names` that is the base name of `word` on `platform`, without case.
fn find_base(names: &[&'static str], word: &str, platform: Platform) -> Option<&'static str> {
    let base = platform.base_name(word);
    names
        .iter()
        .copied()
        .find(|name| base.eq_ignore_ascii_case(name))
}

/// The split of an `env -S` value that gives a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Split {
    /// No split: the program is a full word.
    None,
    /// The split at spaces and tabs only. Also a program that is another part
    /// of a word, such as the joined value of `-a`.
    Blanks,
    /// Only the exact split gives the reading, with the quotes and escapes of
    /// `env`. The program can be a part, or a word after the value.
    Exact,
}

/// What the walk does with a `-S` value of `env`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SplitValues {
    /// The words are those of the line. The walk splits each value.
    Read,
    /// The words are those of [`super::uutils_env::expand`]. A `-S` that is
    /// still there takes a value, and `env` does not split it.
    Done,
}

/// One possible program of a segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reading {
    /// Index of the word that gives the program: the program word, the wrapper,
    /// or the option or value word for `-S` and `-a`. Readings are sorted by
    /// `at`. They are unique by (at, program), but a shell in a split value
    /// can have one reading for each next `-c` part. The exact split adds its
    /// own readings: at most one for each nested value and program, and for a
    /// shell also one for each next `-c` part.
    pub(super) at: usize,
    pub(super) program: String,
    /// The split that gives the reading.
    pub(super) split: Split,
    /// The number of parts after the program in the split value of word `at`,
    /// for the split at spaces and tabs. 0 when the program is not in a split
    /// value. The value is a suffix of the word, so [`last_parts`] gives these
    /// parts.
    pub(super) parts_after: usize,
    /// The parts after the program for the exact split.
    pub(super) tail: Option<Tail>,
    /// For a shell in a split value: the next `-c` part and, when that part is
    /// exactly `-c`, the part after it (0, 1 or 2 items). Empty otherwise. In
    /// the exact split, only the first shell before a `-c` part has it.
    pub(super) c_parts: Vec<String>,
    /// True when no part after the program is a `-c` part. Then the next `-c`
    /// can be a word.
    pub(super) c_in_words: bool,
    /// For a shell: its possible command texts, as [`ShellTexts`] gives them. A
    /// text that an earlier reading has is not here.
    pub(super) shell_texts: Vec<String>,
    /// The first word index of the remaining arguments.
    pub(super) args_from: usize,
    /// True for the reading of the main state.
    pub(super) main: bool,
}

impl Reading {
    /// The parts after the program, in source order. `word` is the word `at`.
    /// An empty part is no argument, so it is not here.
    pub(super) fn parts(&self, word: &str) -> Vec<String> {
        match &self.tail {
            Some(tail) => tail
                .levels()
                .flat_map(|(_, parts)| parts)
                .filter(|p| !p.is_empty())
                .cloned()
                .collect(),
            None => last_parts(word, self.parts_after),
        }
    }
}

/// The last `n` parts of `word`, in source order.
fn last_parts(word: &str, n: usize) -> Vec<String> {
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
    /// Word indices of the words that [`step`] reads as an assignment, in source
    /// order. For an assignment in a split value, it is the word that holds the
    /// value.
    pub(super) assignments: Vec<usize>,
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
    /// True after an operand of `env` (an assignment, or a word for which
    /// [`can_be_env_operand`] is true) or of `timeout` (the duration). GNU getopt in
    /// these wrappers stops at the first operand, so a word that starts with `-`
    /// can then be the program.
    operand: bool,
    /// True when only the exact split of a value gives this state. Such a state
    /// is not main, and it never changes another state. So the readings of the
    /// split at spaces and tabs do not depend on the exact split.
    exact: bool,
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
    /// The `exact` flag of the state that reads the word.
    exact: bool,
    source: Source<'p>,
}

/// The value that a word is a part of.
#[derive(Clone, Copy)]
enum Source<'p> {
    /// No value: a word of the line.
    Word,
    /// A part of the split at spaces and tabs.
    Blanks {
        /// The parts after it.
        rest: &'p [&'p str],
        /// The index in `rest` of the next `-c` part.
        next_c: Option<usize>,
        /// The table of all the parts. `rest` is the end of them.
        texts: &'p ShellTexts,
    },
    /// A part of the exact split: the value, and the index of the next part.
    Exact(&'p ExactValue<'p>, usize),
}

/// What makes a reading different from the others.
#[derive(PartialEq, Eq, Hash)]
struct Key {
    at: usize,
    program: String,
    exact: bool,
    /// The number of the value for the exact split, else 0.
    value: usize,
    /// For a shell in a split value: its next `-c` part. For the split at spaces
    /// and tabs, 0 and the number of parts from it to the end of the value.
    c_part: Option<PartPlace>,
}

/// The data that the walk collects.
struct Walker<'w> {
    names: Names,
    split_values: SplitValues,
    words: &'w [&'w str],
    /// The command texts of a shell for each index of `words`.
    texts: ShellTexts,
    /// The command texts that a reading has. A text in a split value is the
    /// word that holds the value, and the number of parts from the text to the
    /// end of the value. Another text is a word, and 0.
    taken: HashSet<(usize, usize)>,
    /// The same for the parts of the exact split.
    taken_parts: HashSet<PartPlace>,
    /// The `-c` parts of the exact split that a reading has.
    taken_c: HashSet<PartPlace>,
    /// The number of exact values that the walk made.
    values: usize,
    readings: Vec<Reading>,
    /// The index in `readings` of each reading.
    seen: HashMap<Key, usize>,
    removed: Vec<usize>,
    assignments: Vec<usize>,
}

impl Walker<'_> {
    /// Add a reading once. If it is there already, only `main` can change.
    ///
    /// A shell in a split value is one reading for each next `-c` part, because
    /// each `-c` part can give a different payload. The reading copies at most
    /// two parts. Thus the work stays linear.
    ///
    /// A word that gives a reading without the exact split needs no second one.
    fn add(&mut self, place: Place<'_>, program: &str, main: bool) {
        let is_shell = self.names.is_c_shell(program);
        let (value, parts_after, c_part) = match place.source {
            Source::Word => (0, 0, None),
            Source::Blanks { rest, next_c, .. } => {
                (0, rest.len(), next_c.map(|c| (0, rest.len() - c)))
            }
            Source::Exact(value, from) => (
                value.id(),
                0,
                value.c_part(from).filter(|_| is_shell).map(|c| c.place),
            ),
        };
        let mut key = Key {
            at: place.at,
            program: program.to_string(),
            exact: false,
            value,
            c_part: c_part.filter(|_| is_shell),
        };
        if place.exact {
            if value == 0 && self.seen.contains_key(&key) {
                return;
            }
            key.exact = true;
        }
        if let Some(&k) = self.seen.get(&key) {
            self.readings[k].main |= main;
            self.add_shell_texts(k, place, program);
            return;
        }
        let mut c_parts = Vec::new();
        match (key.c_part, place.source) {
            (Some(_), Source::Blanks { rest, next_c, .. }) => {
                let c = next_c.unwrap_or_default();
                c_parts.push(rest[c].to_string());
                if rest[c] == "-c" {
                    c_parts.extend(rest.get(c + 1).map(|p| p.to_string()));
                }
            }
            (Some(c), Source::Exact(value, from)) if self.taken_c.insert(c) => {
                if let Some(c) = value.c_part(from) {
                    c_parts.push(c.part.to_string());
                    c_parts.extend(c.value.map(str::to_string));
                }
            }
            _ => {}
        }
        let split = if place.exact {
            Split::Exact
        } else if parts_after != 0 || self.words[place.at] != program {
            Split::Blanks
        } else {
            Split::None
        };
        let k = self.readings.len();
        self.readings.push(Reading {
            at: place.at,
            program: program.to_string(),
            split,
            parts_after,
            tail: match place.source {
                Source::Exact(value, from) => Some(value.tail(from)),
                _ => None,
            },
            c_parts,
            c_in_words: key.c_part.is_none(),
            shell_texts: Vec::new(),
            args_from: place.at + 1,
            main,
        });
        self.seen.insert(key, k);
        self.add_shell_texts(k, place, program);
    }

    /// Add the command texts of the shell `program` to reading `k`. Many shells
    /// can share one text. Only the first of them gets it, so a long text is
    /// copied once.
    fn add_shell_texts(&mut self, k: usize, place: Place<'_>, program: &str) {
        let Some(shell) = self.names.shell(program) else {
            return;
        };
        let after = place.at + 1;
        // The word at index `i` of `words`.
        let word = |i: usize| ((i, 0), self.words[i]);
        // The texts of the split at spaces and tabs, or of a word.
        let texts: Vec<((usize, usize), &str)> = match place.source {
            Source::Word => self
                .texts
                .places(shell, after)
                .into_iter()
                .map(|text| match text {
                    TextPlace::Here(i) => word(i),
                    TextPlace::After(i) => word(after + i),
                })
                .collect(),
            Source::Blanks { rest, texts, .. } => texts
                .places(shell, texts.len() - rest.len())
                .into_iter()
                .map(|text| match text {
                    TextPlace::Here(i) => {
                        let to_end = texts.len() - i;
                        ((place.at, to_end), rest[rest.len() - to_end])
                    }
                    TextPlace::After(i) => word(after + i),
                })
                .collect(),
            Source::Exact(value, from) => {
                let mut words = Vec::new();
                for text in value.shell_texts(shell, from) {
                    match text {
                        ExactText::Part(at, text) => {
                            if !text.is_empty() && self.taken_parts.insert(at) {
                                self.readings[k].shell_texts.push(text.to_string());
                            }
                        }
                        ExactText::Word(i) => words.push(word(after + i)),
                    }
                }
                words
            }
        };
        for (key, text) in texts {
            if !text.is_empty() && self.taken.insert(key) {
                self.readings[k].shell_texts.push(text.to_string());
            }
        }
    }

    /// Add a reading with the wrapper of `state` as the program.
    fn add_wrapper(&mut self, state: State, main: bool) {
        let place = Place {
            at: state.wrapper,
            exact: state.exact,
            source: Source::Word,
        };
        self.add(place, state.name, main);
    }

    /// Add the reading of an `Argv0` value, or of a `Split` value in a part of
    /// the split at spaces and tabs. For that `Split` value, the caller also
    /// reads the value again. The exact split splits it with [`read_exact`].
    fn add_value(&mut self, place: Place<'_>, value: &str, role: ValueRole) {
        match role {
            ValueRole::Plain => {}
            ValueRole::Argv0 | ValueRole::Split => {
                // A part of the split at spaces and tabs has no space or tab,
                // so its `Split` value is one word.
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
/// state, else the later index. A state of the exact split adds nothing to a
/// state without it, because the two read the next words in the same way.
fn push(states: &mut Vec<State>, state: State) {
    let same = states.iter().position(|old| {
        old.kind == state.kind && old.operand == state.operand && old.name == state.name
    });
    if let Some(i) = same {
        let old = &mut states[i];
        if old.exact == state.exact {
            if state.main && !old.main {
                old.wrapper = state.wrapper;
            } else if state.main == old.main {
                old.wrapper = old.wrapper.max(state.wrapper);
            }
            old.main |= state.main;
            return;
        }
        if state.exact {
            return;
        }
        // The new state goes to the end. So the states without the exact split
        // keep the sequence that they have without the exact states.
        states.remove(i);
    }
    states.push(state);
}

/// The first state after the wrapper `name`. `at` is the word that gives the
/// wrapper.
fn start(at: usize, name: &'static str, main: bool, exact: bool) -> State {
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
        exact,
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
/// the first wrapper. `name` is the [`Names::wrapper`] of that word. The words
/// before it are assignments or empty.
pub(super) fn walk(
    words: &[&str],
    first_wrapper: usize,
    name: &'static str,
    names: Names,
    split_values: SplitValues,
) -> Walk {
    let mut walker = Walker {
        names,
        split_values,
        words,
        texts: ShellTexts::new(words, None),
        taken: HashSet::new(),
        taken_parts: HashSet::new(),
        taken_c: HashSet::new(),
        values: 0,
        readings: Vec::new(),
        seen: HashMap::new(),
        removed: vec![first_wrapper],
        assignments: Vec::new(),
    };
    let mut states = vec![start(first_wrapper, name, true, false)];
    let mut next = Vec::new();
    let mut splits = Vec::new();
    for (i, &word) in words.iter().enumerate().skip(first_wrapper + 1) {
        if states.is_empty() {
            break;
        }
        next.clear();
        splits.clear();
        for &state in &states {
            let place = Place {
                at: i,
                exact: state.exact,
                source: Source::Word,
            };
            step(
                &mut walker,
                &mut next,
                None,
                &mut splits,
                state,
                word,
                place,
            );
        }
        // The exact split comes after all the states of the word. So the states
        // and the readings without it keep their sequence.
        read_exact(&mut walker, &mut next, &splits, i, None, 0);
        std::mem::swap(&mut states, &mut next);
        // An unknown option can give an exact state before the last state
        // without the flag. The sort is stable, and there are few states.
        states.sort_by_key(|s| s.exact);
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
        assignments: walker.assignments,
    }
}

/// Read the parts of the split value `value` as the next words of `state`. This
/// is the split at spaces and tabs only. [`read_exact`] does the exact split.
/// `at` is the word that holds the value. The states after the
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
            exact: false,
            source: Source::Blanks {
                rest: &parts[k + 1..],
                next_c: next_c[k + 1].map(|c| c - (k + 1)),
                texts: &texts,
            },
        };
        for &s in &states {
            // A part of this split puts nothing in `splits`.
            let splits = &mut Vec::new();
            step(
                walker,
                &mut after,
                Some(&mut *next),
                splits,
                s,
                parts[k],
                place,
            );
        }
        std::mem::swap(&mut states, &mut after);
    }
    for s in states {
        push(next, s);
    }
}

/// Read split values with the exact split, as `env` does. `splits` has each
/// value and the state that reads it. All the values are in one word, or in one
/// part of `outer`, which is the outer value and the index of its next part.
/// `at` is the word that holds the value. `depth` is the number of the outer
/// values. The states after the value go to `next`.
///
/// A state that finds the program in a part ends, as for a word: the parts and
/// the words after it are arguments.
///
/// A nested value that needs a new split calls this function again, at most
/// [`MAX_REENTRY_DEPTH`] times. Below that, the value is one part.
fn read_exact(
    walker: &mut Walker<'_>,
    next: &mut Vec<State>,
    splits: &[(State, &str)],
    at: usize,
    outer: Option<(&ExactValue<'_>, usize)>,
    depth: usize,
) {
    for (i, &(_, value)) in splits.iter().enumerate() {
        // Many states can read one value. It is split once.
        let is_this = |other: &str| std::ptr::eq(other, value);
        if splits[..i].iter().any(|(_, v)| is_this(v)) {
            continue;
        }
        let mut value = value;
        let mut parts = split_exact(value);
        // When the two splits give the same parts, the states without the exact
        // split have read them. But they do not read the macOS forms.
        let is_read = outer.is_none()
            && !parts.iter().any(|p| has_macos_form(p))
            && value
                .split([' ', '\t'])
                .filter(|p| !p.is_empty())
                .eq(parts.iter().map(String::as_str));
        let mut states = Vec::new();
        for (state, _) in splits.iter().filter(|(_, v)| is_this(v)) {
            if state.exact || !is_read {
                let state = State {
                    main: false,
                    exact: true,
                    ..*state
                };
                push(&mut states, state);
            }
        }
        if let Some((outer, from)) = outer {
            let is_one = |parts: &[String], value: &str| matches!(parts, [p] if p == value);
            let place = Place {
                at,
                exact: true,
                source: Source::Exact(outer, from),
            };
            // When the value needs no new split, its joined values do not. The
            // value is one part then, and also below the maximum depth.
            let too_deep = depth > MAX_REENTRY_DEPTH;
            if too_deep || is_one(&parts, value) {
                let word = innermost_split_value("env", value);
                value = innermost_exact_value(word);
                if value != word {
                    // `word` has a `-` as an option letter before a joined `-S`
                    // value. It is also an unknown option, and that reading
                    // stays. The value that `step` puts in `splits` is read
                    // below, without a call for each level of a chain.
                    for &state in &states {
                        step(walker, next, None, &mut Vec::new(), state, word, place);
                    }
                }
                parts = if too_deep && !value.is_empty() {
                    vec![value.to_string()]
                } else {
                    split_exact(value)
                };
            }
            if is_one(&parts, value) {
                for state in states {
                    // `value` is not a joined `-S` value, so it puts nothing in
                    // `splits`.
                    step(walker, next, None, &mut Vec::new(), state, value, place);
                }
                continue;
            }
        }
        if !states.is_empty() {
            walker.values += 1;
            let line = walker.texts.from(at + 1);
            let value = ExactValue::new(walker.values, parts, outer, &line);
            read_exact_parts(walker, next, states, &value, at, depth);
        }
    }
}

/// Read the parts of `value` as the next words of `states`. The arguments are
/// those of [`read_exact`].
fn read_exact_parts(
    walker: &mut Walker<'_>,
    next: &mut Vec<State>,
    mut states: Vec<State>,
    value: &ExactValue<'_>,
    at: usize,
    depth: usize,
) {
    let mut after = Vec::new();
    let mut splits = Vec::new();
    for (k, part) in value.parts().iter().enumerate() {
        if states.is_empty() {
            break;
        }
        after.clear();
        splits.clear();
        let place = Place {
            at,
            exact: true,
            source: Source::Exact(value, k + 1),
        };
        for &state in &states {
            step(walker, &mut after, None, &mut splits, state, part, place);
        }
        let outer = Some((value, k + 1));
        read_exact(walker, &mut after, &splits, at, outer, depth + 1);
        std::mem::swap(&mut states, &mut after);
    }
    for state in states {
        push(next, state);
    }
}

/// Apply the word `word` to one state. Push the states that come after it to
/// `next`. For a part of the split at spaces and tabs, `done` gets the states
/// that found the program; for a word and for a part of the exact split, `done`
/// is `None` and such a state ends. There is one exception: after `env`, a word
/// for which [`can_be_env_operand`] is true is a program, and a state that is not
/// main also continues after it. `splits` gets the state and the value for each
/// value that the caller must give to [`read_exact`].
///
/// For a nested value of the split at spaces and tabs, `step` calls itself to
/// read the value again. The
/// depth of these calls is constant, because [`innermost_split_value`] first
/// removes all the joined levels. One call for each level would use the stack
/// for a long chain.
fn step<'a>(
    walker: &mut Walker<'_>,
    next: &mut Vec<State>,
    mut done: Option<&mut Vec<State>>,
    splits: &mut Vec<(State, &'a str)>,
    state: State,
    word: &'a str,
    place: Place<'_>,
) {
    let wrapper = state.name;
    let is_part = !matches!(place.source, Source::Word);
    // For the exact split, and for a word, `read_exact` reads a `Split` value.
    // For a word, a state without the exact split also reads the other split.
    let split = |walker: &mut Walker<'_>,
                 next: &mut Vec<State>,
                 splits: &mut Vec<(State, &'a str)>,
                 state: State,
                 value: &'a str| {
        if is_part {
            splits.push((state.again(), value));
            return;
        }
        if !state.exact {
            read_parts(walker, next, state, value, place.at);
        }
        splits.push((state, value));
    };
    let in_blanks = matches!(place.source, Source::Blanks { .. });
    // The word is the program. Its state ends, or for a part it goes to `done`.
    let program = |walker: &mut Walker<'_>, done: &mut Option<&mut Vec<State>>, main: bool| {
        walker.add(place, word, main && !is_part);
        if let Some(done) = done {
            push(done, state);
        }
    };
    let after = match state.kind {
        Kind::Value(after, role) => {
            if role == ValueRole::Split && !in_blanks {
                split(walker, next, splits, state.to(after), word);
            } else {
                walker.add_value(place, word, role);
                push(next, state.to(after));
                if role == ValueRole::Split {
                    let state = state.to(after).again();
                    step(walker, next, done, splits, state, word, place);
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
        let mut option = parse_option(wrapper, word);
        // The macOS forms are not options of uutils.
        let reads_splits = walker.split_values == SplitValues::Read;
        if option.role == ValueRole::Split && !reads_splits {
            option.role = ValueRole::Plain;
        }
        if option.wrapper_reading {
            walker.add_wrapper(state, false);
        }
        // Only the exact split reads a `-` as an option letter, so this adds no
        // reading to the other split.
        // The same is true for the macOS reading of `--unset`.
        if is_long_unset(wrapper, word) && !in_blanks && reads_splits {
            push(
                next,
                State {
                    main: false,
                    exact: true,
                    ..state
                },
            );
        }
        if let Some(value) = dash_split_value(wrapper, word).filter(|_| !in_blanks && reads_splits)
        {
            let state = State {
                exact: true,
                ..state.again()
            };
            if value.is_empty() {
                let kind = Kind::Value(after, ValueRole::Split);
                push(next, State { kind, ..state });
            } else {
                splits.push((state, value));
            }
        }
        if let Some(joined) = option.joined {
            if option.role == ValueRole::Split {
                // A joined value takes no next word.
                if !in_blanks {
                    split(walker, next, splits, state, joined);
                    return;
                }
                walker.add_value(place, joined, option.role);
                push(next, state);
                // As above, `env` reads the value again.
                let value = innermost_split_value(wrapper, joined);
                if !value.is_empty() {
                    step(walker, next, done, splits, state.again(), value, place);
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
        if walker.assignments.last() != Some(&place.at) {
            walker.assignments.push(place.at);
        }
        push(
            next,
            State {
                operand: state.operand || wrapper == "env",
                ..state
            },
        );
    } else if let Some(name) = walker.names.wrapper(word) {
        let i = place.at;
        if is_part {
            // The reading with the wrapper as the program stays. The new state
            // reads the next parts as this wrapper does. It is not main, so
            // the main reading does not change.
            program(walker, &mut done, false);
            push(next, start(i, name, false, state.exact));
        } else {
            if walker.removed.last() != Some(&i) {
                walker.removed.push(i);
            }
            push(next, start(i, name, state.main, state.exact));
        }
    } else if is_number(word) {
        walker.add(place, word, false);
        push(next, state);
    } else {
        program(walker, &mut done, state.main);
        // A substitution or a variable after `env` can give an assignment, as in
        // `env $(cat .env) rm x`. So the next word can be the program too.
        if wrapper == "env" && can_be_env_operand(word) && !is_part {
            push(
                next,
                State {
                    main: false,
                    operand: true,
                    ..state
                },
            );
        }
    }
}

/// Whether an expansion gives all of `word`, so that it can be an assignment for
/// `env`, or nothing. The word has only these parts: a `_`, which the rewrite writes
/// for a substitution, and a variable or special parameter, such as `$x`, `$1` or
/// `$@`.
///
/// A word with `$(`, `${` or `$[` is not one. The source text can cut it at a blank,
/// as in `env $(echo rm x) ls`, and then the next word is in the substitution.
fn can_be_env_operand(mut word: &str) -> bool {
    let is_replaced = |text: &str| text.bytes().all(|b| b == b'_');
    while let Some((before, name)) = word.split_once('$') {
        if !is_replaced(before) {
            return false;
        }
        let after = name.trim_start_matches(|c: char| c == '_' || c.is_ascii_alphanumeric());
        word = if after.len() < name.len() {
            after
        } else if let Some(after) = name.strip_prefix(['@', '*', '#', '?', '-', '!', '$']) {
            after
        } else {
            return false;
        };
    }
    is_replaced(word)
}

/// The value that `env` reads when `value` is a joined `-S` value of a part.
/// `env` can find `-S` with a joined value again, as in `-S-S-Srm`. This
/// function removes each such level. It is a loop, so a long chain does not use
/// the stack. Each level borrows from `value`, so the work stays linear.
fn innermost_split_value<'a>(wrapper: &str, mut value: &'a str) -> &'a str {
    while let Some(inner) = joined_split_value(wrapper, value) {
        value = inner;
    }
    value
}

/// Like [`innermost_split_value`], but it also reads a `-` as an option letter.
fn innermost_exact_value(mut value: &str) -> &str {
    while value.starts_with('-') {
        let inner = innermost_split_value("env", value);
        value = match dash_split_value("env", inner) {
            Some(dash) if !dash.is_empty() => dash,
            _ => return inner,
        };
    }
    value
}

/// True when `part`, or a joined `-S` value in it, is an option that only the
/// exact split reads as macOS `env` does.
fn has_macos_form(part: &str) -> bool {
    let word = innermost_split_value("env", part);
    dash_split_value("env", word).is_some() || is_long_unset("env", word)
}

#[cfg(test)]
mod tests {
    use super::super::linear_time::assert_linear;
    use super::*;

    fn run(words: &[&str]) -> Walk {
        let (first, name) = words
            .iter()
            .enumerate()
            .find_map(|(i, w)| wrapper_name(w).map(|name| (i, name)))
            .expect("a wrapper");
        walk(words, first, name, Names::Exact, SplitValues::Read)
    }

    fn progs(words: &[&str]) -> Vec<String> {
        run(words).readings.into_iter().map(|r| r.program).collect()
    }

    fn line(text: &str) -> Vec<&str> {
        text.split(' ').collect()
    }

    /// `_` is a substitution that the rewrite replaced. `env` can read it as an
    /// assignment.
    #[test]
    fn a_replaced_substitution_after_env() {
        assert_eq!(progs(&line("env _ x")), ["_", "x"]);
        assert_eq!(progs(&line("env _ _ x")), ["_", "_", "x"]);
        assert_eq!(progs(&line("env __ x")), ["__", "x"]);
        assert_eq!(progs(&line("env _a x")), ["_a"]);
        assert_eq!(progs(&line("env -i _ x")), ["_", "x"]);
        assert_eq!(progs(&line("sudo _ x")), ["_"]);
        assert_eq!(progs(&line("env _x y")), ["_x"]);
        let w = run(&line("env _ x"));
        assert_eq!(
            w.readings.iter().map(|r| r.main).collect::<Vec<_>>(),
            [true, false]
        );
    }

    /// A variable after `env` can give an assignment, or nothing.
    #[test]
    fn a_variable_after_env() {
        for word in [
            "$x", "$VARS", "$_", "$1", "$12", "$@", "$*", "$#", "$?", "$-", "$!", "$$", "_$x",
            "__$1", "$A$B", "$1_", "$1$x_$?",
        ] {
            assert_eq!(progs(&["env", word, "x"]), [word, "x"]);
            assert_eq!(progs(&["env", "-i", word, word, "x"]), [word, word, "x"]);
            assert_eq!(progs(&["sudo", word, "x"]), [word]);
            let w = run(&["env", word, "x"]);
            assert_eq!(
                w.readings.iter().map(|r| r.main).collect::<Vec<_>>(),
                [true, false]
            );
        }
        // The source text can cut these words at a blank, or other text is joined.
        for word in [
            "$", "_$", "$(a", "$A$(a", "${a", "$[a", "_$(a", "$A/b", "$?b", "a$x", "$x.", "$é",
        ] {
            assert_eq!(progs(&["env", word, "x"]), [word]);
        }
        assert_eq!(progs(&["env", "$x", "echo", "x"]), ["$x", "echo"]);
    }

    #[test]
    fn many_variables_after_env_stay_linear() {
        assert_linear(
            10_000,
            |n| vec!["env $x ".repeat(n), "env ".to_owned() + &"$x ".repeat(n)],
            |text| run(&line(text)).readings.len(),
        );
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
        // macOS `env` reads `-u` with the joined value `nset`, and it runs `v`.
        ("env", "--unset", &["v"]),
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
    fn equal_splits_give_one_set_of_readings() {
        let w = run(&["env", "-S", "sudo rm x"]);
        let got: Vec<_> = w
            .readings
            .iter()
            .map(|r| (r.at, r.program.as_str(), r.split, r.main))
            .collect();
        assert_eq!(
            got,
            [
                (0, "env", Split::None, true),
                (2, "sudo", Split::Blanks, false),
                (2, "rm", Split::Blanks, false),
            ]
        );
        assert!(w.readings.iter().all(|r| r.tail.is_none()));
    }

    #[test]
    fn the_exact_split_adds_readings() {
        let w = run(&["env", "-S", "\"rm\" -rf '/ a'", "y"]);
        let got: Vec<_> = w
            .readings
            .iter()
            .map(|r| (r.program.as_str(), r.split, r.main))
            .collect();
        assert_eq!(
            got,
            [
                ("\"rm\"", Split::Blanks, false),
                ("rm", Split::Exact, false),
                ("y", Split::None, true),
            ]
        );
        assert_eq!(w.readings[1].parts("not used"), ["-rf", "/ a"]);
        // The parts of a nested value come before the rest of the outer value.
        let w = run(&["env", "-S", "-a rm -S 'rm \\'\\' b' c"]);
        let rm: Vec<_> = w
            .readings
            .iter()
            .filter(|r| r.split == Split::Exact && r.program == "rm")
            .map(|r| r.parts(""))
            .collect();
        assert_eq!(rm, [vec!["-S", "rm '' b", "c"], vec!["b", "c"]]);
    }

    #[test]
    fn the_exact_split_follows_a_fixed_number_of_nested_values() {
        // `-S "-S 'v'"`, with one more level for each step.
        let nested = |n: usize| {
            let mut value = String::from("rm x");
            for _ in 0..n {
                let escaped = value.replace('\\', r"\\").replace('\'', r"\'");
                value = format!("-S '{escaped}'");
            }
            value
        };
        for n in 0..=10 {
            let value = nested(n);
            assert_eq!(
                has(&["env", "-S", &value], "rm"),
                n <= MAX_REENTRY_DEPTH,
                "{n} levels: {value}"
            );
        }
    }

    #[test]
    fn many_levels_of_the_exact_split_end() {
        let n = 100_000;
        let values = [
            "-S \"-S '".repeat(50),
            "-S '-S ".repeat(50),
            // The first split of each chain gives a value with a space.
            format!("\"{}rm x\"", "-S".repeat(n)),
            format!("{}'rm x'", "-S".repeat(n)),
            format!("{}\\\\\\\\_rm", "-S".repeat(n)),
            format!("{}rm", "--S".repeat(n)),
            format!("{}rm", "-S-i-S".repeat(n)),
        ];
        for value in &values {
            let w = run(&["env", "-S", value.as_str(), "y"]);
            assert!(!w.readings.is_empty());
            let bytes: usize = w.readings.iter().map(|r| r.program.len()).sum();
            assert!(bytes <= 8 * value.len() + 100, "{bytes}");
        }
        assert!(has(&["env", "-S", &values[2]], "rm"));
        assert!(has(&["env", "-S", &values[3]], "rm"));
        assert!(has(&["env", "-S", &values[5]], "rm"));
        assert!(has(&["env", "-S", &values[6]], "rm"));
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
