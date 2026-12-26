//! The command of a segment after the words that can come before it: a keyword
//! such as `if`, an opener such as `(`, a function head, and a `case` pattern.
//!
//! The deny rules, the destructive guards and the privilege guard use this
//! module, so they know the same words. The allow check does not use it. It
//! refuses each of these forms. This is not a full shell parser: a reading can be
//! one that no shell has, and the readings are only added.

use super::{is_env_assignment, read_word_marked, tokenize};

const BLANKS: [char; 2] = [' ', '\t'];

/// The keywords that a command follows directly. `time` can have options first.
const KEYWORDS: &[&str] = &[
    "{", "!", "if", "then", "elif", "else", "while", "until", "do", "exec", "time",
];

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
        for text in after_closers(segment) {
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
    /// source order.
    ///
    /// The count can be wrong, as after the here-document line `case law in 2020`.
    /// Then [`commands`](Self::commands) only gives more texts.
    pub(super) fn advance(&mut self, segment: &str) {
        let line = skip_leading_words(segment);
        let branch = self.branch(segment);
        let after_closers: usize = after_closers(segment)
            .into_iter()
            .map(|text| skip_leading_words(text).cases)
            .sum();
        let in_branch = branch.as_ref().map_or(0, |b| b.cases);
        self.0 += line.cases.max(in_branch) + after_closers;
        let ends_case = [line.rest, branch.and_then(|b| b.rest)]
            .into_iter()
            .flatten()
            .filter_map(|rest| rest.strip_prefix("esac"))
            .any(|after| after.is_empty() || after.starts_with([' ', '\t', ')', '`']));
        self.0 = self.0.saturating_sub(usize::from(ends_case));
    }

    /// The reading of `segment` as a pattern of an open `case` and its command.
    fn branch(self, segment: &str) -> Option<Skipped<'_>> {
        (self.0 > 0)
            .then(|| after_pattern(segment))
            .flatten()
            .map(skip_leading_words)
    }
}

/// The result of [`skip_leading_words`].
struct Skipped<'a> {
    /// The text after the words. `None` when a `case` has no `in` or no full
    /// pattern in the text.
    rest: Option<&'a str>,
    /// The number of `case` words that were skipped.
    cases: usize,
    /// The text from the first function head, `$(`, backtick or `coproc(` that was
    /// skipped. For a head without a name, it is the text after its `(`.
    with_opener: Option<&'a str>,
}

/// Skip the words at the start of `text` that can come before a command. The
/// shell reads them only when they have no quotes. The loop only moves the start
/// of the text, so the work is linear.
fn skip_leading_words(text: &str) -> Skipped<'_> {
    let mut rest = text;
    let mut cases = 0;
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
            "case" if after.is_empty() || after.starts_with(BLANKS) => {
                cases += 1;
                let Some(command) = after_case_in(after).and_then(after_pattern) else {
                    return Skipped {
                        rest: None,
                        cases,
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
                cases,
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

/// The texts that start at a `then`, `do`, `else` or `elif` directly after an
/// unquoted `)` or a word `}`, as in `if (true) then rm x`. Each text ends at the
/// next one, so they do not overlap.
fn after_closers(segment: &str) -> Vec<&str> {
    let bytes = segment.as_bytes();
    let mut starts = Vec::new();
    // True when only blanks come between a closer and `i`.
    let mut after_closer = false;
    // True when a word can start at `i`.
    let mut at_word = true;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let is_blank = matches!(c, b' ' | b'\t');
        if after_closer && matches!(c, b't' | b'd' | b'e') {
            // Only a keyword can start here, so each word is read at most once.
            let (word, _) = split_word(&segment[i..]);
            if matches!(word, "then" | "do" | "else" | "elif") {
                starts.push(i);
            }
        }
        let is_brace = c == b'}' && at_word && matches!(bytes.get(i + 1), Some(b' ' | b'\t'));
        after_closer = c == b')' || is_brace || (after_closer && is_blank);
        at_word = is_blank || c == b')';
        i = after_character(bytes, i);
    }
    let ends = starts.iter().skip(1).copied().chain([segment.len()]);
    let texts = starts.iter().zip(ends);
    texts.map(|(&start, end)| &segment[start..end]).collect()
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
        ];
        let lines = |n: usize| forms.iter().map(|f| f.repeat(n) + "rm x").collect();
        assert_linear(10_000, lines, |line| commands(line).len());
    }
}
