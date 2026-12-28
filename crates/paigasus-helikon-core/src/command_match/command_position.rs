//! The command of a segment after the words that can come before it: a keyword
//! such as `if`, an opener such as `(`, a function head, and a `case` pattern.
//!
//! The deny rules, the destructive guards and the privilege guard use this
//! module, so they know the same words. The allow check does not use it. It
//! refuses each of these forms. This is not a full shell parser: a reading can be
//! one that no shell has, and the readings are only added.
//!
//! The module also finds each `)` and backtick that ends a subshell or a
//! substitution, for the name before it, as in `(reboot)`. Only a `(` that can open
//! one counts: at the start of a word, directly after `$`, `<` or `>`, directly
//! after a keyword or `!` at the start of a command, or after a function head. Each
//! other `(` is plain, as in `@(a|b)`, `x=(a b)` and `f(a)`. In a `[[ … ]]`, a `(`
//! is plain too, except directly after `$`, `<` or `>`. The `)` of a plain `(` ends
//! nothing.

use super::{is_env_assignment, read_word_marked, tokenize};

const BLANKS: [char; 2] = [' ', '\t'];

/// The keywords that a command follows directly. `time` can have options first.
pub(super) const KEYWORDS: &[&str] = &[
    "{", "!", "if", "then", "elif", "else", "while", "until", "do", "exec", "time",
];

/// The keywords that can come directly after a closer.
const AFTER_CLOSER: &[&str] = &["then", "do", "else", "elif"];

#[cfg(test)]
thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// True in [`without_command_position`].
#[cfg(test)]
pub(super) fn is_off() -> bool {
    OFF.get()
}

/// The result of `run`. In `run`, on this thread, the deny rules, the guards and
/// the privilege guard read a line as before SMA-1034, without this module.
#[cfg(test)]
pub(crate) fn without_command_position<T>(run: impl FnOnce() -> T) -> T {
    /// Puts the old value back, also after a panic.
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            OFF.set(self.0);
        }
    }
    let _restore = Restore(OFF.replace(true));
    run()
}

/// The number of open `case` commands of one text. A pattern such as `x)` has a
/// meaning only in a `case`.
#[derive(Clone, Copy, Default)]
pub(super) struct OpenCases(usize);

impl OpenCases {
    /// The commands that `segment` can have after the words before them. They
    /// borrow from `segment`. The list does not have `segment` itself, an empty
    /// text or the same text two times. It also does not have a text that only
    /// looks for a program, as `command -v x`.
    pub(super) fn commands(self, segment: &str) -> Vec<&str> {
        let mut texts: Vec<&str> = Vec::new();
        let start = segment.trim_start().as_ptr();
        let is_new = |text: &str| {
            !text.trim().is_empty() && text.as_ptr() != start && !only_finds_a_program(text)
        };
        let skipped = skip_leading_words(segment);
        // The privilege guard read the text with the opener before SMA-1034. It
        // stays in the list, so that no match is lost. The program can be `sudo`
        // there and not in the rest, as in `(sudo () { id` and `($(a=b)/sudo`.
        for text in [skipped.rest, skipped.with_opener].into_iter().flatten() {
            if is_new(text) {
                texts.push(text);
            }
        }
        let is_same = |a: &str, b: &str| a.as_ptr() == b.as_ptr() && a.len() == b.len();
        if let Some(text) = self.branch(segment).and_then(|branch| branch.rest) {
            if is_new(text) && !texts.iter().any(|t| is_same(t, text)) {
                texts.push(text);
            }
        }
        // The texts after a closer do not overlap, so only the texts before them
        // can be the same. This keeps the work linear.
        let first = texts.len();
        for text in self.scan(segment).after_closers {
            let Some(text) = skip_leading_words(text).rest else {
                continue;
            };
            if is_new(text) && !texts[..first].iter().any(|t| is_same(t, text)) {
                texts.push(text);
            }
        }
        texts
    }

    /// Go on to the next segment. Call it one time for each source segment, in
    /// source order. Returns the marks of the segment for [`OpenItems`], in
    /// source order.
    ///
    /// The count can be too high, as after the here-document line
    /// `case law in 2020`. Then [`commands`](Self::commands) only gives more texts.
    /// A count that is too low can hide the command of a later branch. This is a
    /// limit after a here-document line `esac` in a branch, and after a pattern
    /// such as `y|esac)`, because the operator split cuts it at the `|`.
    pub(super) fn advance(&mut self, segment: &str) -> Vec<(usize, Mark)> {
        let line = skip_leading_words(segment).rest;
        let branch = self.branch(segment).and_then(|branch| branch.rest);
        let esac = [line, branch].into_iter().flatten().find(|rest| {
            let before = &segment[..segment.len() - rest.len()];
            // `(esac)` is a pattern.
            !before.trim_end_matches(BLANKS).ends_with('(')
                && rest.strip_prefix("esac").is_some_and(|after| {
                    after.is_empty() || after.starts_with([' ', '\t', ')', '`'])
                })
        });
        let esac = esac.map(|rest| segment.len() - rest.len());
        let scan = self.scan(segment);
        self.0 += scan.cases;
        self.0 = self.0.saturating_sub(usize::from(esac.is_some()));
        let mut marks = scan.marks;
        if let Some(at) = esac {
            let index = marks.partition_point(|&(offset, _)| offset < at);
            marks.insert(index, (at, Mark::Esac));
        }
        marks
    }

    /// The reading of `segment` as a pattern of an open `case` and its command.
    fn branch(self, segment: &str) -> Option<Skipped<'_>> {
        (self.0 > 0)
            .then(|| after_pattern(segment))
            .flatten()
            .map(skip_leading_words)
    }

    /// Go over `segment` one time, for the parts that are not only at its start.
    /// Each step looks at a fixed number of characters or moves behind what it
    /// read, so the work is linear.
    fn scan(self, segment: &str) -> Scan<'_> {
        let bytes = segment.as_bytes();
        let mut starts = Vec::new();
        let mut marks = Vec::new();
        let mut cases = 0;
        // True when a word can start at `i`.
        let mut at_word = true;
        // True when the next word can be a keyword.
        let mut at_command = true;
        // True when only blanks come between a closer and `i`.
        let mut after_closer = false;
        // True when only blanks come between a `(` and `i`.
        let mut after_paren = false;
        // True when the next word is the name of a function.
        let mut names_function = false;
        // True directly after the `)` of a function head.
        let mut after_head = false;
        // The character before `i`. For a string or a hidden character, it is the
        // quote or the `\`.
        let mut before = b' ';
        // The end of the last keyword where a command can start.
        let mut keyword_end = None;
        let mut i = 0;
        while i < bytes.len() {
            let c = bytes[i];
            if matches!(c, b' ' | b'\t') {
                at_word = true;
                before = c;
                i += 1;
                continue;
            }
            let mut next = after_character(bytes, i);
            // A quoted character does not come here as `c`.
            match c {
                b'(' => {
                    let paren = match before {
                        b'$' | b'<' | b'>' => Paren::Substitution,
                        b')' if !after_head => Paren::AfterCloser,
                        _ if at_word => Paren::Word,
                        _ if keyword_end == Some(i) => Paren::Keyword,
                        _ => Paren::Plain,
                    };
                    marks.push((i, Mark::Open(paren)));
                }
                b')' => marks.push((i, Mark::Close)),
                b'`' => marks.push((i, Mark::Backtick)),
                _ => {}
            }
            match c {
                b'(' | b'`' => at_command = true,
                // The `)` of a pattern or of a function head.
                b')' => at_command = self.0 + cases > 0 || after_paren,
                _ if at_word => {
                    let text = &segment[i..];
                    let after_function = std::mem::take(&mut names_function);
                    let is_word = |word: &str| starts_with_word(text, word);
                    if ends_a_test(text) {
                        marks.push((i, Mark::TestEnd));
                    }
                    if after_closer && AFTER_CLOSER.iter().any(|word| is_word(word)) {
                        starts.push(i);
                        at_command = true;
                    }
                    let mut keywords = KEYWORDS.iter().chain(&["coproc"]);
                    if let Some(word) = keywords.find(|word| is_word(word)) {
                        // These two also come after a name, as in `for i do`.
                        at_command |= matches!(*word, "do" | "{");
                        keyword_end = at_command.then_some(i + word.len());
                    } else if at_command && starts_with_blank_word(text, "[[") {
                        marks.push((i, Mark::Test));
                        at_command = false;
                    } else if at_command && is_case(text) {
                        cases += 1;
                        marks.push((i, Mark::Case));
                        at_command = false;
                    } else {
                        names_function = is_word("function");
                        at_command &= after_function
                            || names_function
                            || ["-p", "--"].into_iter().any(is_word);
                    }
                }
                // The rest of a word does not change the state of the word.
                _ => {}
            }
            let closing_word = ["}", "]]"].into_iter().find(|word| {
                let after = bytes[i..].strip_prefix(word.as_bytes());
                at_word && after.is_some_and(|after| matches!(after, [b' ' | b'\t', ..]))
            });
            if let Some(word) = closing_word {
                next = i + word.len();
            }
            after_closer = c == b')' || closing_word.is_some();
            after_head = c == b')' && after_paren;
            after_paren = c == b'(';
            before = c;
            at_word = matches!(c, b'(' | b')' | b'`');
            i = next;
        }
        let ends = starts.iter().skip(1).copied().chain([segment.len()]);
        let texts = starts.iter().zip(ends);
        Scan {
            after_closers: texts.map(|(&start, end)| &segment[start..end]).collect(),
            cases,
            marks,
        }
    }
}

/// A part of a segment that changes [`OpenItems`].
#[derive(Clone, Copy)]
pub(super) enum Mark {
    Open(Paren),
    Close,
    Backtick,
    /// The word `case` where a command can start.
    Case,
    /// The word `esac` that ends a `case`.
    Esac,
    /// The word `[[` where a command can start.
    Test,
    /// The word `]]`.
    TestEnd,
}

/// The place of a `(`, which tells if it can open a subshell or a substitution.
#[derive(Clone, Copy)]
pub(super) enum Paren {
    /// Directly after `$`, `<` or `>`.
    Substitution,
    /// At the start of a word, or after a function head.
    Word,
    /// Directly after a keyword or `!` where a command can start.
    Keyword,
    /// Directly after a `)`. It is as the `(` of that `)`: `@(a)(b)` has two
    /// groups, and `x)(b)` has a pattern and a subshell.
    AfterCloser,
    /// In or after other text, as in `@(a)`, `x=(a)` and `f(a)`.
    Plain,
}

/// What is open in one text, as a stack over its segments. Each item is pushed
/// and popped one time at most, so the work is linear.
#[derive(Default)]
pub(super) struct OpenItems {
    stack: Vec<Item>,
    /// True when the last `)` was the closer of a [`Item::Plain`].
    closed_plain: bool,
    /// The place in `stack` of the backtick. There is one at most.
    backtick: Option<usize>,
    /// The places in `stack` of the `case` words.
    cases: Vec<usize>,
    /// The places in `stack` of the `[[` words.
    tests: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Item {
    /// A `(` that can open a subshell or a substitution.
    Paren,
    /// Each other `(`. In a test, no text between the `[[` and it can run.
    Plain {
        in_test: bool,
    },
    Backtick,
    Case,
    Test,
}

impl OpenItems {
    /// Follow the marks of the next segment. Returns the offsets of the `)` and
    /// backticks in it that close an opener, in order.
    ///
    /// A `)` closes a `(` only when the `(` is on the top. With a `case` on the
    /// top, it ends a pattern. The `)` of a plain `(` takes it away, but it is not
    /// in the result. A comment or a here-document line can have a `case`, `esac`,
    /// `[[` or `(` that no shell reads, and then a closer can be missing.
    pub(super) fn follow(&mut self, marks: &[(usize, Mark)]) -> Vec<usize> {
        let mut closers = Vec::new();
        for &(at, mark) in marks {
            match mark {
                Mark::Open(paren) => {
                    let item = self.item_of(paren);
                    self.stack.push(item);
                }
                Mark::Close => {
                    let top = self.stack.last().copied();
                    self.closed_plain = matches!(top, Some(Item::Plain { .. }));
                    if top == Some(Item::Paren) {
                        closers.push(at);
                    }
                    if top == Some(Item::Paren) || self.closed_plain {
                        self.stack.pop();
                    }
                }
                Mark::Backtick => match self.backtick {
                    Some(place) => {
                        self.take_from(place);
                        closers.push(at);
                    }
                    None => {
                        self.backtick = Some(self.stack.len());
                        self.stack.push(Item::Backtick);
                    }
                },
                // These words are text in a test, as in `[[ x =~ (a|esac) ]]`.
                Mark::Case | Mark::Esac | Mark::Test if self.in_test() => {}
                Mark::Case => {
                    self.cases.push(self.stack.len());
                    self.stack.push(Item::Case);
                }
                Mark::Esac => {
                    if let Some(&place) = self.cases.last() {
                        self.take_from(place);
                    }
                }
                Mark::Test => {
                    self.tests.push(self.stack.len());
                    self.stack.push(Item::Test);
                }
                Mark::TestEnd => {
                    if let Some(&place) = self.tests.last().filter(|_| self.in_test()) {
                        self.take_from(place);
                    }
                }
            }
        }
        closers
    }

    /// True when the text here is a part of a `[[ … ]]`, and not of a
    /// substitution in it.
    fn in_test(&self) -> bool {
        matches!(
            self.stack.last(),
            Some(Item::Test | Item::Plain { in_test: true })
        )
    }

    /// The item for a `(` at this place.
    fn item_of(&self, paren: Paren) -> Item {
        let in_test = self.in_test();
        let is_plain = match paren {
            Paren::Substitution => false,
            Paren::Word => in_test,
            // No command starts in a plain `(`, as for `@(a|!(b))`.
            Paren::Keyword => in_test || matches!(self.stack.last(), Some(Item::Plain { .. })),
            Paren::AfterCloser => in_test || self.closed_plain,
            Paren::Plain => true,
        };
        if is_plain {
            Item::Plain { in_test }
        } else {
            Item::Paren
        }
    }

    /// Take away the item at `place` and all above it.
    fn take_from(&mut self, place: usize) {
        self.stack.truncate(place);
        self.backtick = self.backtick.filter(|&b| b < place);
        while self.cases.last().is_some_and(|&c| c >= place) {
            self.cases.pop();
        }
        while self.tests.last().is_some_and(|&t| t >= place) {
            self.tests.pop();
        }
    }
}

/// The result of [`OpenCases::scan`].
struct Scan<'a> {
    /// The texts that start at one of [`AFTER_CLOSER`] directly after an unquoted
    /// `)` or a word `}` or `]]`, as in `if (true) then rm x`. Each text ends at the
    /// next one, so they do not overlap.
    after_closers: Vec<&'a str>,
    /// The number of `case` words that can start a command, also in a
    /// substitution. It can be too high.
    cases: usize,
    /// Each `(`, `)` and backtick without quotes, each `case` of `cases`, and the
    /// words `[[` and `]]`.
    marks: Vec<(usize, Mark)>,
}

/// The result of [`skip_leading_words`].
struct Skipped<'a> {
    /// The text after the words. `None` when a `case` has no `in` or no full
    /// pattern in the text.
    rest: Option<&'a str>,
    /// The text from the first function head, `$(`, backtick or `coproc(` that was
    /// skipped. For a head without a name, it is the text after its `(`.
    with_opener: Option<&'a str>,
}

/// Skip the words at the start of `text` that can come before a command. The
/// shell reads them only when they have no quotes. The loop only moves the start
/// of the text, so the work is linear.
fn skip_leading_words(text: &str) -> Skipped<'_> {
    let mut rest = text;
    let mut with_opener = None;
    loop {
        rest = rest.trim_start_matches(BLANKS);
        let opener = ["$(", "`"].iter().find_map(|o| rest.strip_prefix(o));
        if let Some(after) = after_function_head(rest).or(opener) {
            // The `(` of a head without a name was always skipped.
            with_opener = with_opener.or(Some(rest.strip_prefix('(').unwrap_or(rest)));
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix('(') {
            rest = after;
            continue;
        }
        let (word, after) = split_word(rest);
        let next = match word {
            "time" => Some(skip_option(skip_option(after, "-p"), "--")),
            _ if KEYWORDS.contains(&word) => Some(after),
            "coproc" => {
                if after.starts_with('(') {
                    with_opener = with_opener.or(Some(rest));
                }
                Some(skip_coproc_name(after))
            }
            "for" | "select" => after_loop_name(after),
            "function" => after_function_name(after),
            _ if is_case(rest) => {
                let Some(command) = after_case_in(after).and_then(after_pattern) else {
                    return Skipped {
                        rest: None,
                        with_opener,
                    };
                };
                Some(command)
            }
            _ => None,
        };
        let Some(next) = next else {
            return Skipped {
                rest: Some(rest),
                with_opener,
            };
        };
        rest = next;
    }
}

/// The first word of `text` as it is in the source, and the text after it. The
/// word ends at a blank, `(`, `<` or `>`, and it can be empty.
fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim_start_matches(BLANKS);
    text.split_at(text.find([' ', '\t', '(', '<', '>']).unwrap_or(text.len()))
}

/// True when `text` starts with the keyword `word`, which ends as in
/// [`split_word`]. It does not look for the end of a longer word.
fn starts_with_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word)
        .is_some_and(|after| after.is_empty() || after.starts_with([' ', '\t', '(', '<', '>']))
}

/// True when `text` starts with the word `case`, which only a blank can end.
fn is_case(text: &str) -> bool {
    starts_with_blank_word(text, "case")
}

/// True when `text` starts with `word`, which only a blank can end.
fn starts_with_blank_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word)
        .is_some_and(|after| after.is_empty() || after.starts_with(BLANKS))
}

/// True when `text` starts with the word `]]`. A closer can end it too, as in
/// `([[ -d . ]])`.
fn ends_a_test(text: &str) -> bool {
    text.strip_prefix("]]")
        .is_some_and(|after| after.is_empty() || after.starts_with([' ', '\t', ')', '`', '<', '>']))
}

/// `text` without the word `option` at its start.
fn skip_option<'a>(text: &'a str, option: &str) -> &'a str {
    match text.trim_start_matches(BLANKS).strip_prefix(option) {
        Some(after) if after.is_empty() || after.starts_with(BLANKS) => after,
        _ => text,
    }
}

/// `text`, which comes after `coproc`, without the name of the coprocess. bash
/// reads a name only before a `{` or a `(`.
fn skip_coproc_name(text: &str) -> &str {
    let (_, after) = split_word(text);
    if after.trim_start_matches(BLANKS).starts_with('(') || split_word(after).0 == "{" {
        after
    } else {
        text
    }
}

/// The text after `name do`, for the `for name do` that reads the arguments.
fn after_loop_name(text: &str) -> Option<&str> {
    let (name, after) = split_word(text);
    let (word, after) = split_word(after);
    (!name.is_empty() && word == "do").then_some(after)
}

/// The text after the head `name()`. The name can be empty, as in zsh, but it is
/// not a keyword.
fn after_function_head(text: &str) -> Option<&str> {
    let (name, after) = text.split_at(function_name_len(text));
    if KEYWORDS.contains(&name) {
        return None;
    }
    after
        .trim_start_matches(BLANKS)
        .strip_prefix('(')?
        .trim_start_matches(BLANKS)
        .strip_prefix(')')
}

/// The text after `name` or `name()`, for the word `function`.
fn after_function_name(text: &str) -> Option<&str> {
    let text = text.trim_start_matches(BLANKS);
    let len = function_name_len(text);
    after_function_head(text).or_else(|| (len > 0).then(|| &text[len..]))
}

/// The length of the function name at the start of `text`.
fn function_name_len(text: &str) -> usize {
    text.find([
        ' ', '\t', '\'', '"', '\\', '$', '`', '(', ')', '<', '>', '=',
    ])
    .unwrap_or(text.len())
}

/// The text after `word in`, for the word `case`.
fn after_case_in(text: &str) -> Option<&str> {
    let text = text.trim_start_matches(BLANKS);
    let (word, after) = split_word(&text[read_word_marked(text, 0).end..]);
    (word == "in").then_some(after)
}

/// The text after the `case` pattern at the start of `text`. `None` when the
/// pattern has no `)` in `text`.
///
/// A `(` at the start is not a part of the pattern. The `)` is not in quotes, and
/// it has no opener in the pattern. The next `)` characters are skipped too. The
/// operator split cuts `@(a|b))` at the `|`, so the `(` is in the segment before.
fn after_pattern(text: &str) -> Option<&str> {
    let text = text.trim_start_matches(BLANKS);
    let text = text.strip_prefix('(').unwrap_or(text);
    let bytes = text.as_bytes();
    let (mut depth, mut in_backticks) = (0usize, false);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => in_backticks = !in_backticks,
            b'(' if !in_backticks => depth += 1,
            b')' if !in_backticks && depth > 0 => depth -= 1,
            b')' if !in_backticks => return Some(text[i..].trim_start_matches(')')),
            _ => {}
        }
        i = after_character(bytes, i);
    }
    None
}

/// The index after the character at `i`, the string that starts at `i`, or the
/// `\` at `i` with the character that it hides.
fn after_character(bytes: &[u8], i: usize) -> usize {
    let quote = match bytes[i] {
        b'\\' => return i + 2,
        c @ (b'\'' | b'"') => c,
        _ => return i + 1,
    };
    let mut end = i + 1;
    while end < bytes.len() && bytes[end] != quote {
        end += if quote == b'"' && bytes[end] == b'\\' {
            2
        } else {
            1
        };
    }
    end + 1
}

/// True for `command -v x` and `command -V x`, which only look for `x`. The
/// option words stop at the first other word, so this is false for
/// `command -p sudo -v`.
pub(super) fn only_finds_a_program(segment: &str) -> bool {
    let (words, _) = tokenize(segment);
    let mut words = words
        .iter()
        .filter(|w| !w.is_redirect_target)
        .map(|w| w.text.as_str())
        .skip_while(|w| is_env_assignment(w));
    words.next() == Some("command")
        && words
            .take_while(|w| w.starts_with('-') && *w != "--")
            .any(|w| w.contains(['v', 'V']))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_match::linear_time::assert_linear;
    use crate::command_match::split_operators;

    /// The commands of each segment of `text`, in source order.
    fn commands(text: &str) -> Vec<&str> {
        let mut cases = OpenCases::default();
        let mut out = Vec::new();
        for segment in split_operators(text) {
            out.extend(cases.commands(segment).into_iter().map(str::trim));
            cases.advance(segment);
        }
        out
    }

    /// Lines with the command `rm x` after one of the forms.
    const FORMS: &[&str] = &[
        "! rm x",
        "{ rm x; }",
        "(rm x",
        "((rm x",
        "$(rm x",
        "`rm x",
        "!(rm x",
        "if(rm x",
        "if rm x",
        "then rm x",
        "elif rm x",
        "else rm x",
        "while rm x",
        "until rm x",
        "do rm x",
        "exec rm x",
        "time rm x",
        "time -p rm x",
        "time -- rm x",
        "time -p -- rm x",
        "coproc rm x",
        "coproc(rm x",
        "coproc N { rm x",
        "coproc N (rm x",
        "for i do rm x",
        "select i do rm x",
        "f() { rm x",
        "f () { rm x",
        "f ( ) { rm x",
        "f() (rm x",
        "() { rm x",
        "git-x() { rm x",
        "a::b() { rm x",
        "é() { rm x",
        "function f { rm x",
        "function f() { rm x",
        "function f (rm x",
        "case x in x) rm x",
        "case x in (x) rm x",
        "case \"$1\" in a) rm x",
        "case \"x y\" in \"x)\") rm x",
        "case x in x\\)) rm x",
        "case x in $(a)) rm x",
        "case x in `(a)`) rm x",
        "case x in x) case y in y) rm x",
        "case é in é) rm x",
        "case x in a|x) rm x",
        "case x in y) :;; x) rm x",
        "case x in\nx) rm x",
        "case x\nin x) rm x",
        "case x in @(a|b)) rm x",
        "(true) then rm x",
        "(true)then rm x",
        "{ true; } then rm x",
        "{ (true)} then rm x",
        "(true) do rm x",
        "(false) else rm x",
        "(a) elif rm x",
        "`if (true) then rm x",
        "if [[ -d . ]] then rm x",
        "while [[ -d . ]] do rm x",
        "case z in x) y=$(case a in a) :;; esac);; z) rm x",
        "case z in x) y=`case a in a) :;; esac`;; z) rm x",
        "case z in x) y=$( ! case a in a) :;; esac);; z) rm x",
        "case z in x) y=$(time -p case a in a) :;; esac);; z) rm x",
        "case z in x) y=$(f() { case a in a) :;; esac; });; z) rm x",
        "case z in x) y=$(f() case a in a) :;; esac);; z) rm x",
        "case z in x) y=$(function f case a in a) :;; esac);; z) rm x",
        "case z in x) y=$(for i do case a in a) :;; esac; done);; z) rm x",
        "case z in x) y=$(if (a) then case a in a) :;; esac; fi);; z) rm x",
        "case z in x) y=$(case a in a) case b in b) :;; esac;; esac);; z) rm x",
        "case z in x) cat <(case a in a) :;; esac);; z) rm x",
        "case x in y) :;; (esac) :;; x) rm x",
        "case x in y) :;; ( esac ) :;; x) rm x",
        "(true) then case x in\nx) rm x",
        "case x in x) if (a) then case y in y) :;; esac; fi;; z) rm x",
    ];

    #[test]
    fn each_form_gives_the_command_after_it() {
        for line in FORMS {
            let got = commands(line);
            assert!(got.contains(&"rm x"), "{line:?} gives {got:?}");
        }
        let got = commands("case x in x) (cd y; rm x");
        assert!(got.contains(&"cd y"), "{got:?}");
    }

    #[test]
    fn words_that_do_not_lead_to_a_command_give_nothing() {
        for line in [
            "rm x",
            "echo if rm x",
            "\"if\" rm x",
            "'if' rm x",
            "\\if rm x",
            "\\! rm x",
            "iffy rm x",
            "f(x) rm x",
            "\"f\"() rm x",
            "a=b() rm x",
            "time",
            "{",
            "1) rm x",
            "x) rm x",
            "case $x in rm",
            "case x in",
            "case x",
            "case",
            "for i in a",
            "echo '(a) then rm x'",
            "echo \"(a) then rm x\"",
            "echo \\) then rm x",
            "echo a} then rm x",
            "echo a]] then rm x",
            "[[ -d . ]] thenx rm x",
            "echo a) \"then\" rm x",
            "if command -v rm",
            "! command -V rm",
            "time -p command -v rm",
        ] {
            let got = commands(line);
            assert!(got.is_empty(), "{line:?} gives {got:?}");
        }
    }

    #[test]
    fn a_case_is_open_until_its_esac() {
        for (text, found) in [
            ("case x in x) :;; esac; y) rm x", false),
            ("$(case x in x) :;; esac); y) rm x", false),
            ("`case x in x) :;; esac`; y) rm x", false),
            ("echo $(case x in x) :;; esac); y) rm x", false),
            ("x=1; (true) then case x in x) :;; esac; y) rm x", false),
            ("echo case; y) rm x", false),
            ("echo (a) case; y) rm x", false),
            ("1) case x\n2) rm x", false),
            ("case x in x) :;; esac\n1) rm x", false),
            ("case x in x) case y in y) :;; esac;; z) rm x", true),
            // Without need: this can be a line of a here-document.
            ("case law in 2020\n1) rm x", true),
            ("case $x in rm|mv) echo a;; esac", false),
        ] {
            assert_eq!(commands(text).contains(&"rm x"), found, "{text:?}");
        }
        let got = commands("case $x in rm|mv) echo a;; esac");
        assert!(!got.iter().any(|c| c.starts_with("rm")), "{got:?}");
    }

    /// In an open `case`, `(cd y)` can be a pattern or a subshell.
    #[test]
    fn a_branch_is_read_in_two_ways() {
        let got = commands("case x in x) :\n(cd y)");
        assert!(got.iter().any(|c| c.starts_with("cd y")), "{got:?}");
        let got = commands("case x in x) :\n(cd) y");
        assert!(got.contains(&"cd) y") && got.contains(&"y"), "{got:?}");
    }

    /// The text after the opener can have another program, or none.
    #[test]
    fn the_text_with_the_first_opener_is_read_too() {
        for line in [
            "($(a=b)/rm x",
            "(`a=b`/rm x",
            "(f()a=b/rm x",
            "(coproc(a=b)/rm x",
            "(rm () { x",
        ] {
            let got = commands(line);
            assert!(got.contains(&&line[1..]), "{line:?} gives {got:?}");
        }
        for (line, text) in [("do ()a=b/rm x", ")a=b/rm x"), ("( )a=b/rm x", ")a=b/rm x")] {
            let got = commands(line);
            assert!(got.contains(&text), "{line:?} gives {got:?}");
        }
    }

    #[test]
    fn the_list_has_no_double_and_no_empty_text() {
        let more = ["case x in x) :\nx) then rm x", "( ", "$( (", "f() {"];
        for line in FORMS.iter().chain(&more) {
            let mut cases = OpenCases::default();
            for segment in split_operators(line) {
                let texts = cases.commands(segment);
                let mut seen = vec![(segment.trim().as_ptr(), segment.trim().len())];
                for text in texts {
                    assert!(!text.trim().is_empty(), "{line:?}");
                    let place = (text.as_ptr(), text.len());
                    assert!(!seen.contains(&place), "{line:?} gives {text:?} again");
                    seen.push(place);
                }
                cases.advance(segment);
            }
        }
    }

    #[test]
    fn long_segments_finish_in_linear_time() {
        let forms = [
            "(",
            "! ",
            "$(",
            "f() ",
            "case x in x) ",
            "case x in ",
            "case x in (",
            "(a) then ",
            ")t",
            ")e",
            ")then",
            "]] do ",
            "(case ",
            "$(case x in ",
            "case x in x) $(case ",
            "coproc ",
            "coproc N (",
            "function f ",
            "for i do ",
            "time -p ",
            "a' '",
            "[[ (",
            "x(",
            "!(a) ",
        ];
        let lines = |n: usize| forms.iter().map(|f| f.repeat(n) + "rm x").collect();
        assert_linear(10_000, lines, |line| commands(line).len());
    }
}
