//! The options of a shell, and the place of its command text.
//!
//! A shell reads its option words first. A `c` in a short cluster, as in `-lc`
//! or `+c`, tells that the command text is the first word after the options.
//! `ksh` does this also without a `c`.
//! The shells do not agree on which words are option values, so a line can have
//! more than one possible command text.

use std::rc::Rc;

/// Shells whose command text the deny rules and guards follow, but
/// `shell_c_payload` does not.
pub(super) const MORE_SHELLS: &[&str] = &["ksh", "mksh", "ash", "rbash"];

/// True for a name in `SHELLS` or in `MORE_SHELLS`.
pub(super) fn is_followed_shell(name: &str) -> bool {
    super::SHELLS.contains(&name) || MORE_SHELLS.contains(&name)
}

/// The long options of bash, without the dashes. bash also reads them with one
/// dash, so `-norc` is not a cluster with a `c`. It does so only before the first
/// short option word. After one, the same word is a cluster: bash 5.3 runs
/// `touch c` for `bash -e -rcfile 'touch c'`. zsh, dash and ksh have no such rule:
/// there the word is always a cluster. See [`ShellTexts::places`].
const LONG_OPTIONS: &[&str] = &[
    "debug",
    "debugger",
    "dump-po-strings",
    "dump-strings",
    "help",
    "init-file",
    "login",
    "noediting",
    "noprofile",
    "norc",
    "posix",
    "pretty-print",
    "rcfile",
    "restricted",
    "verbose",
    "version",
];

/// The long options, without the dashes, that take the next word. `emulate` is
/// an option of zsh.
const LONG_VALUE_OPTIONS: &[&str] = &["init-file", "rcfile", "emulate"];

/// One way to skip the option values in a short cluster.
#[derive(Clone, Copy)]
struct Skip {
    /// An `O` takes a word.
    big_o: bool,
    /// An `o` with letters after it in its word takes a word. An `o` at the end
    /// of its word always takes one.
    joined_o: bool,
}

/// The ways to skip values. There is one table for each.
const SKIPS: [Skip; 4] = [
    Skip {
        big_o: true,
        joined_o: true,
    },
    Skip {
        big_o: true,
        joined_o: false,
    },
    Skip {
        big_o: false,
        joined_o: true,
    },
    Skip {
        big_o: false,
        joined_o: false,
    },
];

/// The tables for `bash` and `rbash`, where `O` always takes a word.
const BASH_TABLES: &[usize] = &[0, 1];

/// The tables for the other shells.
const ALL_TABLES: &[usize] = &[0, 1, 2, 3];

/// Where the scan is in the option words. The phase tells how to read a long
/// name with one dash. There is one set of tables for each phase.
#[derive(Clone, Copy)]
enum Phase {
    /// No short option word came before. `-norc` is a long option.
    Start = 0,
    /// A short option word came before. `-norc` is a cluster.
    AfterShort = 1,
}

/// What a word is in option position.
#[derive(Clone, Copy)]
enum OptionWord<'a> {
    /// Not an option. It ends the options, and an empty word does too.
    Text,
    /// `-` or `--`. The options end after it.
    End,
    /// A long option, and whether it takes the next word.
    Long(bool),
    /// The letters of a short cluster.
    Cluster(&'a str),
}

impl OptionWord<'_> {
    fn new(word: &str, phase: Phase) -> OptionWord<'_> {
        if word == "-" || word == "--" {
            OptionWord::End
        } else if let Some(name) = word.strip_prefix("--") {
            OptionWord::Long(LONG_VALUE_OPTIONS.contains(&name))
        } else if let Some(letters) = word.strip_prefix('-') {
            if matches!(phase, Phase::Start) && LONG_OPTIONS.contains(&letters) {
                OptionWord::Long(LONG_VALUE_OPTIONS.contains(&letters))
            } else {
                OptionWord::Cluster(letters)
            }
        } else if let Some(letters) = word.strip_prefix('+') {
            OptionWord::Cluster(letters)
        } else {
            OptionWord::Text
        }
    }
}

/// The number of later words that the cluster `letters` takes.
fn cluster_values(letters: &str, skip: Skip) -> usize {
    letters
        .char_indices()
        .filter(|&(i, c)| match c {
            'O' => skip.big_o,
            'o' => skip.joined_o || i + 1 == letters.len(),
            _ => false,
        })
        .count()
}

/// The results of the option scans that start at one word: one for each
/// [`Phase`] and each item of [`SKIPS`].
type Entries = [[Entry; 4]; 2];

/// The result of an option scan that starts at one word.
#[derive(Clone, Copy)]
struct Entry {
    /// A cluster had a `c`.
    c: bool,
    /// The index of the first word after the options, if there is one. The
    /// indexes of the words after the table continue its own indexes.
    text: Option<usize>,
}

/// A command text: a part of the split value, or a word after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum TextPlace {
    /// An index of the words of the table.
    Here(usize),
    /// An index of the words after the table. When the table after it also has
    /// a table after it, the index counts the words of the two in sequence.
    After(usize),
}

/// For each index of `words`: where the command text of a shell is, when its
/// options start at that index. One pass from right to left makes it.
///
/// A clone shares the tables, so it is cheap.
#[derive(Clone)]
pub(super) struct ShellTexts {
    entries: Rc<[Entries]>,
    /// The index in `entries` of the first word. See [`ShellTexts::from`].
    first: usize,
    after: Option<Box<ShellTexts>>,
}

impl ShellTexts {
    /// `after` is the table of the words that follow `words`, when `words` are
    /// the parts of a split value.
    pub(super) fn new<S: AsRef<str>>(words: &[S], after: Option<&ShellTexts>) -> ShellTexts {
        let n = words.len();
        let none = Entry {
            c: false,
            text: None,
        };
        let mut entries: Vec<Entries> = vec![[[none; 4]; 2]; n];
        for (i, word) in words.iter().enumerate().rev() {
            for phase in [Phase::Start, Phase::AfterShort] {
                let word = OptionWord::new(word.as_ref(), phase);
                for (table, &skip) in SKIPS.iter().enumerate() {
                    let entry = match word {
                        OptionWord::Text => Entry {
                            c: false,
                            text: Some(i),
                        },
                        OptionWord::End => {
                            let next = i + 1;
                            let is_there = next < n || after.is_some_and(|a| a.has(next - n));
                            Entry {
                                c: false,
                                text: is_there.then_some(next),
                            }
                        }
                        OptionWord::Long(_) | OptionWord::Cluster(_) => {
                            let (c, values, phase) = match word {
                                OptionWord::Cluster(letters) => (
                                    letters.contains('c'),
                                    cluster_values(letters, skip),
                                    Phase::AfterShort,
                                ),
                                OptionWord::Long(true) => (false, 1, phase),
                                _ => (false, 0, phase),
                            };
                            let next = i + 1 + values;
                            let rest = match entries.get(next) {
                                Some(e) => e[phase as usize][table],
                                None => {
                                    after.map_or(none, |a| a.entry(phase, table, next - n).moved(n))
                                }
                            };
                            Entry {
                                c: c || rest.c,
                                text: rest.text,
                            }
                        }
                    };
                    entries[i][phase as usize][table] = entry;
                }
            }
        }
        ShellTexts {
            entries: entries.into(),
            first: 0,
            after: after.cloned().map(Box::new),
        }
    }

    /// The same table without its first `n` words. Then index 0 is the word
    /// `n`. This does not copy the entries, so many values of one line can use
    /// the table of the line.
    pub(super) fn from(&self, n: usize) -> ShellTexts {
        let first = (self.first + n).min(self.entries.len());
        ShellTexts {
            first,
            ..self.clone()
        }
    }

    /// The places of texts 1 and 2 for a shell `name` whose options start at
    /// `start`, each place once. Empty when no short cluster has a `c`, but not
    /// for `ksh`. The ksh of AT&T (93u+) runs its first operand as a command when
    /// no file has that name: `ksh 'touch c'` makes the file `c`. So for `ksh`,
    /// the first word after the options is always a possible command text.
    ///
    /// Only bash reads a long name with one dash, such as `-rcfile`, as a long
    /// option. zsh and ksh read a cluster, so `zsh -rcfile 'x'` runs `x`. For a
    /// name other than `bash` and `rbash`, the scan starts in each [`Phase`],
    /// because `sh` can be bash or another shell.
    pub(super) fn places(&self, name: &str, start: usize) -> Vec<TextPlace> {
        let (phases, tables): (&[Phase], _) = match name {
            "bash" | "rbash" => (&[Phase::Start], BASH_TABLES),
            _ => (&[Phase::Start, Phase::AfterShort], ALL_TABLES),
        };
        let scans = phases
            .iter()
            .flat_map(|&phase| tables.iter().map(move |&table| (phase, table)));
        let mut places = Vec::new();
        for (phase, table) in scans {
            let entry = self.entry(phase, table, start);
            let Some(i) = entry.text.filter(|_| entry.c || name == "ksh") else {
                continue;
            };
            let place = match i.checked_sub(self.len()) {
                Some(i) => TextPlace::After(i),
                None => TextPlace::Here(i),
            };
            if !places.contains(&place) {
                places.push(place);
            }
        }
        places
    }

    /// The number of words of this table.
    pub(super) fn len(&self) -> usize {
        self.entries.len() - self.first
    }

    /// Whether there is a word at index `i`, here or after the table.
    fn has(&self, i: usize) -> bool {
        match i.checked_sub(self.len()) {
            Some(i) => self.after.as_ref().is_some_and(|a| a.has(i)),
            None => true,
        }
    }

    /// The entry of `phase` and `table` for index `i`, here or after the table.
    fn entry(&self, phase: Phase, table: usize, i: usize) -> Entry {
        let n = self.len();
        match (i.checked_sub(n), &self.after) {
            (None, _) => {
                let entry = self.entries[self.first + i][phase as usize][table];
                Entry {
                    // The text comes at or after the word itself.
                    text: entry.text.map(|t| t - self.first),
                    ..entry
                }
            }
            (Some(i), Some(after)) => after.entry(phase, table, i).moved(n),
            (Some(_), None) => Entry {
                c: false,
                text: None,
            },
        }
    }
}

impl Entry {
    /// The entry for a table that has `n` more words before the words.
    fn moved(self, n: usize) -> Entry {
        Entry {
            text: self.text.map(|t| t + n),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The texts at `places`, without an empty text, sorted.
    fn texts_at<'a>(places: &[TextPlace], here: &[&'a str], after: &[&'a str]) -> Vec<&'a str> {
        let mut texts: Vec<&str> = places
            .iter()
            .map(|p| match *p {
                TextPlace::Here(i) => here[i],
                TextPlace::After(i) => after[i],
            })
            .filter(|t| !t.is_empty())
            .collect();
        texts.sort_unstable();
        texts
    }

    #[test]
    fn the_command_text_follows_the_options() {
        // (words after the shell name, shell, expected texts)
        let rows: &[(&[&str], &str, &[&str])] = &[
            (&["-c", "T"], "bash", &["T"]),
            (&["-lc", "T"], "bash", &["T"]),
            (&["-c", "-u", "T"], "sh", &["T"]),
            (&["+c", "T"], "bash", &["T"]),
            (&["-c", "-", "T"], "bash", &["T"]),
            (&["-c", "--", "T"], "bash", &["T"]),
            (&["-co", "noglob", "T"], "bash", &["T"]),
            (&["-oc", "noglob", "T"], "bash", &["T", "noglob"]),
            (&["-o", "pipefail", "-c", "T"], "bash", &["T"]),
            (&["-O", "extglob", "-c", "T"], "bash", &["T"]),
            (&["-O", "-c", "T"], "zsh", &["T"]),
            (&["-onoglob", "-c", "T"], "zsh", &["T"]),
            (&["--rcfile", "f", "-c", "T"], "bash", &["T"]),
            (&["-rcfile", "f", "-c", "T"], "bash", &["T"]),
            (&["-init-file", "f", "-c", "T"], "bash", &["T"]),
            (&["-norc", "-posix", "-c", "T"], "bash", &["T"]),
            (&["--emulate", "sh", "-c", "T"], "zsh", &["T"]),
            // After a short option, a long name with one dash is a cluster.
            (&["-e", "-rcfile", "T"], "bash", &["T"]),
            (&["+e", "-rcfile", "T"], "bash", &["T"]),
            (&["-c", "-posix", "noglob", "T"], "bash", &["T", "noglob"]),
            (&["-norc", "-c", "T"], "bash", &["T"]),
            (&["--norc", "-rcfile", "f", "-c", "T"], "bash", &["T"]),
            // Only bash has long names with one dash. `sh` can be bash or dash.
            (&["-rcfile", "T"], "bash", &[]),
            (&["-rcfile", "T"], "rbash", &[]),
            (&["-rcfile", "T"], "zsh", &["T"]),
            (&["-restricted", "T"], "zsh", &["T"]),
            (&["-rcfile", "-e", "T"], "zsh", &["T"]),
            (&["-rcfile", "T"], "ksh", &["T"]),
            (&["-rcfile", "T"], "sh", &["T"]),
            (&["-rcfile", "f", "-c", "T"], "sh", &["T", "f"]),
            // ksh runs its first operand as a command, also without a `c`.
            (&["T"], "ksh", &["T"]),
            (&["-e", "T"], "ksh", &["T"]),
            (&["T"], "mksh", &[]),
            (&["install.sh"], "bash", &[]),
            (&["-norc", "install.sh"], "bash", &[]),
            (&["-c"], "bash", &[]),
            (&["-o"], "bash", &[]),
            (&["-c", ""], "bash", &[]),
            // An empty word ends the options, but it can be an option value.
            (&["-c", "", "T"], "bash", &[]),
            (&["-co", "", "T"], "bash", &["T"]),
            // After `-` or `--`, a word with a dash is the command text.
            (&["-c", "--", "-x"], "bash", &["-x"]),
            (&["-c", "--"], "bash", &[]),
            (&["--", "-c", "T"], "bash", &[]),
            // `O` and the joined `o` each have two readings, and together too.
            (&["-cOoe", "A", "B", "T"], "zsh", &["A", "B", "T"]),
            (&["-cOoe", "A", "B", "T"], "bash", &["B", "T"]),
        ];
        for (words, shell, want) in rows {
            let places = ShellTexts::new(words, None).places(shell, 0);
            let mut want = want.to_vec();
            want.sort_unstable();
            assert_eq!(texts_at(&places, words, &[]), want, "{shell} {words:?}");
        }
    }

    #[test]
    fn the_options_continue_after_a_split_value() {
        // (parts, words after the value, expected texts), all for bash.
        let rows: &[(&[&str], &[&str], &[&str])] = &[
            (&["bash", "-l"], &["-c", "T"], &["T"]),
            (&["bash", "-co"], &["noglob", "T"], &["T"]),
            (&["bash", "-c"], &["T"], &["T"]),
            (&["bash", "-c", "--"], &["-x"], &["-x"]),
            (&["bash"], &["-c", "T"], &["T"]),
            (&["bash", "-c", "P"], &["T"], &["P"]),
            (&["bash", "-c"], &[], &[]),
            (&["bash", "-coo"], &["a", "T"], &["T"]),
        ];
        for (parts, words, want) in rows {
            // The table of the line has words before the value too.
            let line: Vec<&str> = ["env", "-S", "v"].iter().chain(*words).copied().collect();
            let after = ShellTexts::new(&line, None).from(3);
            let places = ShellTexts::new(parts, Some(&after)).places("bash", 1);
            assert_eq!(
                texts_at(&places, parts, words),
                *want,
                "{parts:?} {words:?}"
            );
        }
    }

    #[test]
    fn a_table_can_follow_two_tables() {
        let last = ShellTexts::new(&["b", "T"], None);
        let middle = ShellTexts::new(&["a"], Some(&last));
        let first = ShellTexts::new(&["-cOOo"], Some(&middle));
        // Three values: `a`, `b` and `T`. Then no word stays.
        assert_eq!(first.places("bash", 0), []);
        let first = ShellTexts::new(&["-cOo"], Some(&middle));
        // The index after `Here` counts the words of all the later tables.
        assert_eq!(first.places("bash", 0), [TextPlace::After(2)]);
    }

    #[test]
    fn each_place_is_there_once() {
        let words = ["-c", "T"];
        assert_eq!(
            ShellTexts::new(&words, None).places("zsh", 0),
            [TextPlace::Here(1)]
        );
    }
}
