//! The parts of an `env -S` value that [`split_exact`] makes, for the wrapper
//! walk.
//!
//! A part can hold a nested `-S` value. `env` puts the parts of the nested
//! value in the place of that part. So the words after a program are the rest
//! of its own value, the rest of each outer value, and then the words of the
//! line. Each value keeps its parts one time, and it points to its outer value.
//! Thus the work stays linear.
//!
//! [`split_exact`]: super::split_value::split_exact

use std::rc::Rc;

use super::is_c_word;
use super::shell_options::{ShellTexts, TextPlace};

/// The parts of one value. The readings share them.
#[derive(Debug, PartialEq, Eq)]
struct Parts {
    /// A number that is unique in one walk.
    id: usize,
    parts: Vec<String>,
    /// The parts of the outer value after the nested value.
    outer: Option<Tail>,
}

/// The parts after a program in the exact reading: the rest of its value and
/// the rest of each outer value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Tail {
    value: Rc<Parts>,
    /// The index of the first part.
    from: usize,
}

impl Tail {
    /// The number of each value and its parts, from the inner value to the
    /// outer value.
    pub(super) fn levels(&self) -> impl Iterator<Item = (usize, &[String])> {
        std::iter::successors(Some(self), |t| t.value.outer.as_ref())
            .map(|t| (t.value.id, &t.value.parts[t.from..]))
    }
}

/// A place in the parts: the number of the value and the index of the part.
pub(super) type PartPlace = (usize, usize);

/// The next `-c` part after a program.
pub(super) struct CPart<'v> {
    pub(super) place: PartPlace,
    pub(super) part: &'v str,
    /// For exactly `-c`: the next part that is not empty, if there is one.
    pub(super) value: Option<&'v str>,
}

/// A possible command text of a shell.
pub(super) enum ExactText<'v> {
    Part(PartPlace, &'v str),
    /// The index of a word after the word that holds the value.
    Word(usize),
}

/// One value while the walk reads its parts.
pub(super) struct ExactValue<'o> {
    parts: Rc<Parts>,
    /// For each index, the next `-c` part at or after it.
    next_c: Vec<Option<usize>>,
    /// For each index, the next part at or after it that is not empty.
    next_text: Vec<Option<usize>>,
    texts: ShellTexts,
    /// The outer value, and the index of its first part after this value.
    outer: Option<(&'o ExactValue<'o>, usize)>,
}

impl<'o> ExactValue<'o> {
    /// `line` is the table of the words after the word that holds the value.
    pub(super) fn new(
        id: usize,
        parts: Vec<String>,
        outer: Option<(&'o ExactValue<'o>, usize)>,
        line: &ShellTexts,
    ) -> Self {
        // For each index, the next part that `is` accepts. One pass from right
        // to left keeps the work linear.
        let next = |is: fn(&str) -> bool| {
            let mut next = vec![None; parts.len() + 1];
            for k in (0..parts.len()).rev() {
                next[k] = if is(&parts[k]) { Some(k) } else { next[k + 1] };
            }
            next
        };
        let next_c = next(is_c_word);
        let next_text = next(|p| !p.is_empty());
        let after = match outer {
            Some((value, from)) => value.texts.from(from),
            None => line.clone(),
        };
        ExactValue {
            next_c,
            next_text,
            texts: ShellTexts::new(&parts, Some(&after)),
            parts: Rc::new(Parts {
                id,
                parts,
                outer: outer.map(|(value, from)| value.tail(from)),
            }),
            outer,
        }
    }

    pub(super) fn id(&self) -> usize {
        self.parts.id
    }

    pub(super) fn parts(&self) -> &[String] {
        &self.parts.parts
    }

    /// The parts from index `from`, with the rest of each outer value.
    pub(super) fn tail(&self, from: usize) -> Tail {
        Tail {
            value: Rc::clone(&self.parts),
            from,
        }
    }

    /// This value from index `from`, and then the rest of each outer value.
    fn levels(&self, from: usize) -> impl Iterator<Item = (&ExactValue<'o>, usize)> {
        std::iter::successors(Some((self, from)), |(value, _)| value.outer)
    }

    /// The next `-c` part at or after index `from`, also in an outer value.
    pub(super) fn c_part(&self, from: usize) -> Option<CPart<'_>> {
        let (value, c) = self
            .levels(from)
            .find_map(|(value, from)| value.next_c[from].map(|c| (value, c)))?;
        let part = value.parts()[c].as_str();
        let text = || {
            value
                .levels(c + 1)
                .find_map(|(value, from)| value.next_text[from].map(|t| &*value.parts()[t]))
        };
        Some(CPart {
            place: (value.id(), c),
            part,
            value: if part == "-c" { text() } else { None },
        })
    }

    /// The command texts of the shell `program` whose options start at index
    /// `from`.
    pub(super) fn shell_texts(&self, program: &str, from: usize) -> Vec<ExactText<'_>> {
        let places = self.texts.places(program, from);
        places
            .into_iter()
            .map(|place| {
                let mut i = match place {
                    TextPlace::Here(i) => {
                        return ExactText::Part((self.id(), i), &self.parts()[i]);
                    }
                    TextPlace::After(i) => i,
                };
                // `i` counts the parts of the outer values, then the words.
                for (value, from) in self.levels(0).skip(1) {
                    let n = value.parts().len() - from;
                    if i < n {
                        let i = from + i;
                        return ExactText::Part((value.id(), i), &value.parts()[i]);
                    }
                    i -= n;
                }
                ExactText::Word(i)
            })
            .collect()
    }
}
