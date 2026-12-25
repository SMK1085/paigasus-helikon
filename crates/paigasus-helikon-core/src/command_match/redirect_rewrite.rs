//! Write the redirect, assignment and substitution forms that the parser misreads
//! in a form that it reads.
//!
//! The splitter and the tokenizer take a part of such a form as the program. For
//! example, they read `<&1 rm x` as the program `1`, and `X=$(echo a b) rm x` as
//! the program `b)`. The rewrite gives `< 1 rm x` and `X=_ rm x`, and the parser
//! finds `rm` in them. The result is one more text to read. It is not a line for
//! a shell.
//!
//! The scan reads the line once, from left to right, with a stack of open levels.
//! It does not search for the end of a level. A character can close more than one
//! level, but each level is popped at most once. So the time is linear in the length
//! of the line.

use std::borrow::Cow;

use super::Comments;

/// Which meaning to give to the two forms that the shells read differently:
/// `>! f x` and `>&-f x`.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Meaning {
    /// The `!` is a part of the operator, as in zsh, and the `-` ends the redirect,
    /// as in bash. No shell reads both in this way. It is there because it can give a
    /// match that the other texts do not give.
    BangOperatorDashCloses,
    /// The `!` is the file, and the `-` ends the redirect, as in bash.
    BangIsFile,
    /// The `!` is a part of the operator, and the word with the `-` is the file, as
    /// in zsh.
    DashWordIsFile,
}

/// The result of `rewrite`.
pub(super) struct Rewritten<'a> {
    pub(super) text: Cow<'a, str>,
    /// The scan removed a `!`, so `BangIsFile` can give another text.
    pub(super) removed_bang: bool,
    /// The scan put a space after the `-` of a `>&`, so `DashWordIsFile` can give
    /// another text.
    pub(super) split_dash_word: bool,
}

/// `command` with each form that the parser misreads written in a form that it
/// reads. The text borrows the input when there is nothing to change.
///
/// `comments` tells how to read a `#` that is not in a substitution, a subshell or
/// an array. In these, a `#` at the start of a word always starts a comment.
pub(super) fn rewrite(command: &str, comments: Comments, meaning: Meaning) -> Rewritten<'_> {
    let mut scanner = Scanner::new(command, comments, meaning);
    scanner.scan();
    let Scanner {
        edits,
        removed_bang,
        split_dash_word,
        ..
    } = scanner;
    let rewritten = |text| Rewritten {
        text,
        removed_bang,
        split_dash_word,
    };
    if edits.is_empty() {
        return rewritten(Cow::Borrowed(command));
    }
    let mut out = String::with_capacity(command.len() + edits.len());
    let mut copied = 0;
    for edit in edits {
        out.push_str(&command[copied..edit.from]);
        out.push_str(edit.text);
        copied = edit.to;
    }
    out.push_str(&command[copied..]);
    rewritten(Cow::Owned(out))
}

/// Replace `from..to` of the source with `text`.
struct Edit {
    from: usize,
    to: usize,
    text: &'static str,
}

/// The kind of a level. It decides which characters have a meaning.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// The line itself, a command or process substitution, a subshell, an array,
    /// or a text in backticks.
    Command,
    /// `$((…))` and `$[…]`, and each `(` and `[` in them.
    Arithmetic,
    /// `${…}`.
    Parameter,
    /// `"…"`.
    String,
    /// `[…]` after a name at the start of a word. This is only a guess.
    Subscript(Subscript),
}

/// The word that a subscript is in.
#[derive(Clone, Copy, PartialEq)]
enum Subscript {
    /// `NAME[…]`, which can be an assignment.
    Assignment,
    /// `{NAME[…]`, which can be a named descriptor.
    Descriptor,
    /// A `[` or a `(` in a subscript.
    Nested,
}

/// An open level.
struct Level {
    kind: Kind,
    /// The character that closes the level. The line itself has none.
    closer: Option<u8>,
    /// The first byte of the text that goes away when the level closes.
    start: usize,
    /// The number of edits when the level opened.
    first_edit: usize,
    /// The level is a substitution or an array, and becomes `_`.
    replaced: bool,
    /// The level has a here-document. Its end is not sure, so its text stays.
    keep: bool,
    /// The level is a subscript that read a `<<`. When the guess fails, the `<<`
    /// is a here-document of the level below.
    guessed_here: bool,
    /// The level is a string, or a string is open between it and the nearest
    /// command level. Then a `'` is an ordinary character.
    in_string: bool,
    /// The value of [`Scanner::here`] when the level opened.
    outer_here: Option<usize>,
}

/// The place of the scan in a word.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// A word can start here.
    Start,
    /// The target of a redirect can start here.
    Target,
    /// In a word.
    Word,
}

/// A text in which only its end has a meaning.
#[derive(Clone, Copy, PartialEq)]
enum Hidden {
    No,
    SingleQuotes,
    Comment,
}

struct Scanner<'a> {
    bytes: &'a [u8],
    /// The next byte to read.
    i: usize,
    comments: Comments,
    meaning: Meaning,
    /// The scan removed a `!` of a redirect operator.
    removed_bang: bool,
    /// The scan put a space after the `-` of a `>&`.
    split_dash_word: bool,
    edits: Vec<Edit>,
    /// The levels that are open around `top`.
    outer: Vec<Level>,
    top: Level,
    /// The number of levels in `outer` when the open backtick level opened. There
    /// is at most one such level, because the next backtick always closes it.
    backtick: Option<usize>,
    /// The number of levels in `outer` when the innermost open level that read a
    /// `<<` itself was the top level. It is never the line itself.
    here: Option<usize>,
    /// Only blanks are between the start of the line of text and `i`.
    line_start: bool,
    place: Place,
    hidden: Hidden,
}

impl<'a> Scanner<'a> {
    fn new(command: &'a str, comments: Comments, meaning: Meaning) -> Self {
        Self {
            bytes: command.as_bytes(),
            i: 0,
            comments,
            meaning,
            removed_bang: false,
            split_dash_word: false,
            edits: Vec::new(),
            outer: Vec::new(),
            top: Level {
                kind: Kind::Command,
                closer: None,
                start: 0,
                first_edit: 0,
                replaced: false,
                keep: false,
                guessed_here: false,
                in_string: false,
                outer_here: None,
            },
            backtick: None,
            here: None,
            line_start: true,
            place: Place::Start,
            hidden: Hidden::No,
        }
    }

    fn scan(&mut self) {
        while let Some(&c) = self.bytes.get(self.i) {
            let line_start = self.line_start;
            self.track_line_start(c);
            if let Some(outer) = self.level_to_close(c, line_start) {
                self.close_with_inner(outer);
            } else if self.hidden != Hidden::No {
                self.read_hidden(c);
            } else if c == b'\\' {
                self.read_escape();
            } else if self.top.closer == Some(c) {
                self.close();
            } else if self.top.kind == Kind::String {
                self.read_opener(c);
            } else {
                self.read_unquoted(c);
            }
        }
    }

    /// The number of levels around the level that `c` closes with all that is open
    /// in it. `line_start` tells that only blanks are before `c` on its line.
    fn level_to_close(&self, c: u8, line_start: bool) -> Option<usize> {
        match c {
            b'`' => self.backtick,
            // The level must be in the open backticks, when there are any.
            b')' if line_start => self.here.filter(|&here| Some(here) > self.backtick),
            _ => None,
        }
    }

    /// Set `line_start` for the byte after `c`, the next byte. A `\` and a newline
    /// change nothing, also in single quotes and in a comment.
    fn track_line_start(&mut self, c: u8) {
        let is_continued = match c {
            b'\\' => self.bytes.get(self.i + 1) == Some(&b'\n'),
            b'\n' => self.hidden != Hidden::No && self.bytes[..self.i].ends_with(b"\\"),
            _ => false,
        };
        if !is_continued && !matches!(c, b' ' | b'\t') {
            self.line_start = c == b'\n';
        }
    }

    /// The first index from `from` that is not a `\` and a newline, and its byte.
    fn peek(&self, mut from: usize) -> (usize, Option<u8>) {
        while self.bytes[from..].starts_with(b"\\\n") {
            from += 2;
        }
        (from, self.bytes.get(from).copied())
    }

    fn edit(&mut self, from: usize, to: usize, text: &'static str) {
        self.edits.push(Edit { from, to, text });
    }

    /// Continue the scan at `i`, which is in `place`.
    fn go_to(&mut self, i: usize, place: Place) {
        self.i = i;
        self.place = place;
    }

    /// Read a character of a comment or of a text in single quotes.
    fn read_hidden(&mut self, c: u8) {
        self.i += 1;
        match (self.hidden, c) {
            (Hidden::SingleQuotes, b'\'') => {
                self.hidden = Hidden::No;
                self.place = Place::Word;
            }
            (Hidden::Comment, b'\n') => {
                self.hidden = Hidden::No;
                self.place = Place::Start;
            }
            // The shells first search for the end of the backticks. For that, a
            // `\` hides a backtick and a `\` here too.
            (_, b'\\')
                if self.backtick.is_some()
                    && matches!(self.bytes.get(self.i), Some(b'`' | b'\\')) =>
            {
                self.i += 1;
            }
            _ => {}
        }
    }

    /// Read a `\` and the character that it hides.
    fn read_escape(&mut self) {
        if self.bytes.get(self.i + 1) != Some(&b'\n') {
            self.place = Place::Word;
        }
        self.i += 2;
    }

    /// Read a character that has a meaning in each level. It is the only kind with
    /// a meaning in a string.
    fn read_opener(&mut self, c: u8) {
        let start = self.i;
        let after = start + 1;
        match c {
            b'"' => self.open(Kind::String, b'"', start, after),
            b'`' => {
                self.open_substitution(Kind::Command, b'`', start, after);
                self.backtick = Some(self.outer.len());
            }
            b'$' => self.read_dollar(),
            _ => self.go_to(after, Place::Word),
        }
    }

    /// Read a `$` and the bracket after it.
    fn read_dollar(&mut self) {
        let start = self.i;
        let (bracket, c) = self.peek(start + 1);
        let after = bracket + 1;
        match c {
            Some(b'(') => match self.peek(after) {
                (inner, Some(b'(')) => {
                    self.open_substitution(Kind::Arithmetic, b')', start, after);
                    self.open(Kind::Arithmetic, b')', inner, inner + 1);
                }
                _ => self.open_substitution(Kind::Command, b')', start, after),
            },
            Some(b'[') => self.open_substitution(Kind::Arithmetic, b']', start, after),
            Some(b'{') => self.open_substitution(Kind::Parameter, b'}', start, after),
            _ => self.go_to(start + 1, Place::Word),
        }
    }

    /// Read a character that is not in quotes and does not close the top level.
    fn read_unquoted(&mut self, c: u8) {
        let next = self.i + 1;
        if matches!(self.top.kind, Kind::Subscript(_))
            && matches!(c, b')' | b']' | b'}' | b'\n' | b';' | b'&' | b'|')
        {
            // It was not a subscript. Read `c` again in the level below.
            self.pop();
            return;
        }
        match c {
            b' ' | b'\t' => {
                if self.place == Place::Word {
                    self.place = Place::Start;
                }
                self.i = next;
            }
            b'\n' | b';' | b')' => self.go_to(next, Place::Start),
            b'|' => self.read_control(),
            b'&' => match self.peek(next) {
                (gt, Some(b'>')) => self.read_output(gt + 1, true),
                _ => self.read_control(),
            },
            b'<' => self.read_input(),
            b'>' => match self.peek(next) {
                (paren, Some(b'(')) if self.top.kind == Kind::Command => {
                    self.open_substitution(Kind::Command, b')', self.i, paren + 1);
                }
                _ => self.read_output(next, false),
            },
            b'(' | b'[' => self.read_bracket(c),
            b'\'' if !self.top.in_string => {
                self.hidden = Hidden::SingleQuotes;
                self.i = next;
            }
            b'#' if self.starts_comment() => {
                self.hidden = Hidden::Comment;
                self.i = next;
            }
            b'=' if self.place == Place::Target && self.top.kind == Kind::Command => {
                match self.peek(next) {
                    (paren, Some(b'(')) => {
                        self.open_substitution(Kind::Command, b')', self.i, paren + 1);
                    }
                    _ => self.go_to(next, Place::Word),
                }
            }
            b'{' | b'_' | b'a'..=b'z' | b'A'..=b'Z' if self.place == Place::Start => {
                self.read_name(c == b'{');
            }
            _ => self.read_opener(c),
        }
    }

    /// Whether a `#` at this place starts a comment.
    fn starts_comment(&self) -> bool {
        self.place != Place::Word
            && self.top.kind == Kind::Command
            && (!self.outer.is_empty() || self.comments != Comments::Ignore)
    }

    /// Read `|`, `||`, `|&`, `&` or `&&`.
    fn read_control(&mut self) {
        let next = self.i + 1;
        let after = match (self.bytes[self.i], self.peek(next)) {
            (_, (second, Some(b'&'))) | (b'|', (second, Some(b'|'))) => second + 1,
            _ => next,
        };
        self.go_to(after, Place::Start);
    }

    /// Read a `(` or a `[` that is not a part of another form.
    fn read_bracket(&mut self, c: u8) {
        let (start, after) = (self.i, self.i + 1);
        match (self.top.kind, c) {
            (Kind::Command, b'(') => self.open(Kind::Command, b')', start, after),
            (Kind::Arithmetic, b'(') => self.open(Kind::Arithmetic, b')', start, after),
            (Kind::Arithmetic, _) => self.open(Kind::Arithmetic, b']', start, after),
            (Kind::Subscript(_), b'[') => {
                self.open(Kind::Subscript(Subscript::Nested), b']', start, after);
            }
            (Kind::Subscript(_), _) => {
                self.open(Kind::Subscript(Subscript::Nested), b')', start, after);
            }
            (_, b'(') => self.go_to(after, Place::Start),
            _ => self.go_to(after, Place::Word),
        }
    }

    /// Read a name at the start of a word, and the subscript, `}`, `=` or `+=`
    /// after it. With `brace`, the word starts with a `{`.
    fn read_name(&mut self, brace: bool) {
        let start = self.i;
        let first = if brace { self.peek(start + 1).0 } else { start };
        let mut end = first;
        loop {
            let (at, c) = self.peek(end);
            match c {
                Some(b'0'..=b'9') if end == first => break,
                Some(c) if c == b'_' || c.is_ascii_alphanumeric() => end = at + 1,
                _ => break,
            }
        }
        self.go_to(end, Place::Word);
        if end == first {
            return; // a `{` without a name
        }
        match self.peek(end) {
            (at, Some(b'[')) if self.top.kind == Kind::Command => {
                let (kind, from) = if brace {
                    (Subscript::Descriptor, start)
                } else {
                    (Subscript::Assignment, at)
                };
                self.open(Kind::Subscript(kind), b']', from, at + 1);
            }
            _ if brace => self.end_descriptor(start, end, self.edits.len()),
            _ => self.end_assignment(end, end, self.edits.len()),
        }
    }

    /// Remove the named descriptor from `start` when it ends at `end` with a `}`
    /// and a redirect is next. The edits from `first_edit` are in its text.
    fn end_descriptor(&mut self, start: usize, end: usize, first_edit: usize) {
        let (brace, c) = self.peek(end);
        // In a `${…}`, the `}` is the end of the level.
        if c != Some(b'}') || self.top.closer == c {
            return;
        }
        if let (redirect, Some(b'<' | b'>')) = self.peek(brace + 1) {
            self.edits.truncate(first_edit);
            self.edit(start, redirect, "");
            self.go_to(redirect, Place::Start);
        }
    }

    /// When a `=` or `+=` is at `end`, remove the text from `from` up to the `=`.
    /// This is the subscript and the `+`. The edits from `first_edit` are in it.
    fn end_assignment(&mut self, from: usize, end: usize, first_edit: usize) {
        let (at, c) = self.peek(end);
        let equals = match c {
            Some(b'=') => at,
            Some(b'+') => match self.peek(at + 1) {
                (equals, Some(b'=')) => equals,
                _ => return,
            },
            _ => return,
        };
        if from < end || c == Some(b'+') {
            self.edits.truncate(first_edit);
            self.edit(from, equals, "");
        }
        self.go_to(equals + 1, Place::Word);
        if self.top.kind == Kind::Command {
            if let (paren, Some(b'(')) = self.peek(equals + 1) {
                self.open_substitution(Kind::Command, b')', paren, paren + 1);
            }
        }
    }

    /// Read a redirect operator that starts with `<`, or a `<(`.
    fn read_input(&mut self) {
        let next = self.i + 1;
        let (at, c) = self.peek(next);
        match c {
            Some(b'(') if self.top.kind == Kind::Command => {
                self.open_substitution(Kind::Command, b')', self.i, at + 1);
            }
            Some(b'<') => self.read_here(at + 1),
            Some(b'>') => self.go_to(at + 1, Place::Target),
            Some(b'&') if self.peek(at + 1).1 != Some(b'&') => {
                self.edit(at, at + 1, " ");
                self.read_copy(at + 1, false);
            }
            _ => self.go_to(next, Place::Target),
        }
    }

    /// Read the rest of `<<`, `<<-` or `<<<`. The first two characters end at
    /// `after`.
    fn read_here(&mut self, after: usize) {
        let (at, c) = self.peek(after);
        if c == Some(b'<') {
            self.go_to(at + 1, Place::Target);
            return;
        }
        self.mark_here();
        self.go_to(after, Place::Target);
        if c == Some(b'-') {
            if matches!(self.peek(at + 1).1, Some(b' ' | b'\t')) {
                self.edit(at, at + 1, "");
            }
            self.i = at + 1;
        }
    }

    /// Mark that the top level read a `<<`.
    fn mark_here(&mut self) {
        match self.top.kind {
            Kind::Command => {
                self.top.keep = true;
                if !self.outer.is_empty() {
                    self.here = Some(self.outer.len());
                }
            }
            Kind::Subscript(_) => self.top.guessed_here = true,
            _ => {}
        }
    }

    /// Read the rest of a redirect operator with a `>` that ends at `after`. With
    /// `both`, an `&` is before the `>`.
    ///
    /// With [`Meaning::BangIsFile`], a `!` stays and is the start of the target. The
    /// parser reads `>!` and `>&!` in this way without a change. Of `>>&!`, only the
    /// `&` goes away, because `>>&` is an operator of zsh only.
    fn read_output(&mut self, mut after: usize, both: bool) {
        let (mut at, mut c) = self.peek(after);
        let append = c == Some(b'>');
        if append {
            after = at + 1;
            (at, c) = self.peek(after);
        }
        self.go_to(after, Place::Target);
        let is_operator = self.meaning != Meaning::BangIsFile;
        match c {
            Some(b'|') => self.i = at + 1,
            Some(b'!') if is_operator => self.remove_bang(at, at + 1),
            Some(b'&') if !both => match self.peek(at + 1) {
                (_, Some(b'&')) => {}
                (last, Some(b'|')) => self.remove_operator_part(at, last + 1),
                (last, Some(b'!')) if is_operator => self.remove_bang(at, last + 1),
                _ if append => self.remove_operator_part(at, at + 1),
                _ => self.read_copy(at + 1, true),
            },
            _ => {}
        }
    }

    /// Remove the end of a zsh operator, which has a `!`. The target is next.
    fn remove_bang(&mut self, from: usize, to: usize) {
        self.removed_bang = true;
        self.remove_operator_part(from, to);
    }

    /// Remove the end of a zsh operator. The target is next.
    fn remove_operator_part(&mut self, from: usize, to: usize) {
        self.edit(from, to, "");
        self.i = to;
    }

    /// Read the blanks and the `-` after a `<&` or `>&` that ends at `after`. The
    /// `-` ends the redirect, and a new word starts after it.
    ///
    /// With `is_output`, the operator is `>&`. With [`Meaning::DashWordIsFile`], the
    /// `-` then starts the target, and the scan reads it as a part of that word.
    fn read_copy(&mut self, after: usize, is_output: bool) {
        let (mut at, mut c) = self.peek(after);
        while matches!(c, Some(b' ' | b'\t')) {
            (at, c) = self.peek(at + 1);
        }
        self.go_to(at, Place::Target);
        if c != Some(b'-') || (is_output && self.meaning == Meaning::DashWordIsFile) {
            return;
        }
        let end = at + 1;
        self.go_to(end, Place::Start);
        if !matches!(
            self.peek(end).1,
            None | Some(
                b' ' | b'\t' | b'\n' | b'`' | b';' | b'&' | b'|' | b'<' | b'>' | b'(' | b')'
            )
        ) {
            self.edit(end, end, " ");
            self.split_dash_word |= is_output;
        }
    }

    /// Open a level that starts at `start`. Its text starts at `after`.
    fn open(&mut self, kind: Kind, closer: u8, start: usize, after: usize) {
        let in_string = match kind {
            Kind::Command => false,
            Kind::String => true,
            _ => self.top.in_string,
        };
        let level = Level {
            kind,
            closer: Some(closer),
            start,
            first_edit: self.edits.len(),
            replaced: false,
            keep: false,
            guessed_here: false,
            in_string,
            outer_here: self.here,
        };
        self.outer.push(std::mem::replace(&mut self.top, level));
        let place = match kind {
            Kind::Command => Place::Start,
            _ => Place::Word,
        };
        self.go_to(after, place);
    }

    /// Open a level that becomes `_` when it closes.
    fn open_substitution(&mut self, kind: Kind, closer: u8, start: usize, after: usize) {
        self.open(kind, closer, start, after);
        self.top.replaced = true;
    }

    /// Remove the top level from the stack and give its marks to the level below.
    /// Its edits stay. Gives `None` for the line itself, which stays open.
    fn pop(&mut self) -> Option<Level> {
        let mut below = self.outer.pop()?;
        below.keep |= self.top.keep;
        self.here = self.top.outer_here;
        let level = std::mem::replace(&mut self.top, below);
        if level.guessed_here {
            self.mark_here();
        }
        Some(level)
    }

    /// Close the level with `outer` levels around it, and all that is open in it.
    /// Its closer is the next byte.
    fn close_with_inner(&mut self, outer: usize) {
        while self.outer.len() > outer {
            self.pop();
        }
        if self.backtick == Some(outer) {
            self.backtick = None;
        }
        self.hidden = Hidden::No;
        self.close();
    }

    /// Close the top level at its closer, which is the next byte.
    fn close(&mut self) {
        let end = self.i + 1;
        if matches!(
            self.top.kind,
            Kind::Subscript(Subscript::Assignment | Subscript::Descriptor)
        ) {
            // The guess has its `]`, so each `<<` in it is a shift.
            self.top.guessed_here = false;
        }
        let Some(level) = self.pop() else { return };
        let is_subshell = level.kind == Kind::Command && !level.replaced;
        let place = if is_subshell {
            Place::Start
        } else {
            Place::Word
        };
        self.go_to(end, place);
        if level.keep {
            return;
        }
        match level.kind {
            Kind::Subscript(Subscript::Assignment) => {
                self.end_assignment(level.start, end, level.first_edit);
            }
            Kind::Subscript(Subscript::Descriptor) => {
                self.end_descriptor(level.start, end, level.first_edit);
            }
            _ if level.replaced => {
                self.edits.truncate(level.first_edit);
                self.edit(level.start, end, "_");
            }
            _ => {}
        }
    }
}

/// Texts that hide the command after them from the parser. There is one text for
/// each form of the table of the misread forms of SMA-1022 that comes before the
/// command. There is also one with a `(` in a subscript, and one with two joined
/// substitutions after `env`. The tests put a command directly after each text.
///
/// Two texts do not hide the command: `<"$(echo "f")" ` and `X=$((1 << 2)) `. The
/// parser finds the command after them also without the rewrite. They are
/// regression cases.
#[cfg(test)]
pub(crate) const HIDING: &[&str] = &[
    "<&1 ",
    "<& 1 ",
    "0<&0 ",
    "<&$fd ",
    "<&- ",
    "<&-",
    "<& -",
    ">&-",
    "2>&-",
    ">& -",
    "{fd}<f ",
    "{fd}>f ",
    "{fd}<&0 ",
    "{fd}<<<x ",
    "{a[0]}<f ",
    "<$(echo f) ",
    "<`echo f` ",
    "<\"$(echo \"f\")\" ",
    ">\"$(echo \"a b\")\" ",
    "<&$((0 + 0)) ",
    "< <(echo a b) ",
    "<<<$(echo a b) ",
    "<${x:-f } ",
    "X=$(echo a b) ",
    "X=\"$(echo \"a b\")\" ",
    "X=$((1 + 2)) ",
    "X=$((1 << 2)) ",
    "X=$[1 + 2] ",
    "X=<(echo a b) ",
    "X=(a b) ",
    "timeout $(echo 5) ",
    "env $(echo A=b) ",
    "env $(a)$(b) ",
    "X+=1 ",
    "a[1]=x ",
    "a[1 + 1]=x ",
    "a[(1 + 1)]=x ",
    "<<- E ",
    ">! f ",
    ">>! f ",
    "&>! f ",
    ">&|f ",
    ">>& f ",
    ">>&! f ",
    ">>&| f ",
    "< =(echo a b) ",
];

#[cfg(test)]
mod tests {
    use super::super::join_continued_lines;
    use super::super::linear_time::assert_linear;
    use super::*;

    /// The text of [`super::rewrite`] that reads a `!` as zsh does.
    fn rewrite(command: &str, comments: Comments) -> Cow<'_, str> {
        super::rewrite(command, comments, Meaning::BangOperatorDashCloses).text
    }

    /// The modes to check for `text`. Without a `#`, each mode gives the same
    /// result.
    fn modes(text: &str) -> &'static [Comments] {
        if text.contains('#') {
            &[Comments::Read]
        } else {
            &[Comments::Read, Comments::Ignore, Comments::Remove]
        }
    }

    /// Check each text and its result.
    fn changed(rows: &[(&str, &str)]) {
        for (text, expected) in rows {
            for &mode in modes(text) {
                assert_eq!(rewrite(text, mode), *expected, "{text:?}");
            }
        }
    }

    /// Check that each text gives no edit.
    fn same(texts: &[&str]) {
        for text in texts {
            for &mode in modes(text) {
                let got = rewrite(text, mode);
                assert!(matches!(got, Cow::Borrowed(_)), "{text:?} gives {got:?}");
            }
        }
    }

    #[test]
    fn copies_and_joined_dashes() {
        changed(&[
            ("<&1 rm -rf /", "< 1 rm -rf /"),
            ("<& 1 x", "<  1 x"),
            ("<&\t1 x", "< \t1 x"),
            ("0<&0 x", "0< 0 x"),
            ("<&$fd x", "< $fd x"),
            ("<&- x", "< - x"),
            ("<&-x", "< - x"),
            ("<& -x", "<  - x"),
            ("<&0<&0 x", "< 0< 0 x"),
            ("<&3->f x", "< 3->f x"),
            ("rm -rf <&0 /", "rm -rf < 0 /"),
            (">&-x", ">&- x"),
            ("2>&-x", "2>&- x"),
            (">& -x", ">& - x"),
            ("<&\"-\"x", "< \"-\"x"),
            ("<&\\-x", "< \\-x"),
            ("(<&0 x)", "(< 0 x)"),
            ("é <&0 ñ", "é < 0 ñ"),
        ]);
        same(&[
            "",
            "echo x",
            "x 2>&1",
            "x >&1",
            "&>f x",
            ">&- x",
            ">&-;x",
            ">&-|x",
            ">&->f",
            "x <&& y",
            "\\<&1 x",
            "<\\&1 x",
            "'<&1' x",
            "\"<&1\" x",
            "x >|f",
            "x <>f",
            "x &",
            "x\\",
        ]);
    }

    #[test]
    fn named_descriptors() {
        changed(&[
            ("{fd}<f x", "<f x"),
            ("{fd}>f x", ">f x"),
            ("{fd}<&0 x", "< 0 x"),
            ("{fd}<<<y x", "<<<y x"),
            ("{a[0]}<f x", "<f x"),
            ("{a[b[0]]}<f x", "<f x"),
        ]);
        same(&[
            "{fd} <f x",
            "x{fd}<f x",
            "{1a}<f x",
            "{fd}&>f x",
            ">{fd}>f",
            "echo {fd} x",
            "'{fd}'<f x",
        ]);
    }

    #[test]
    fn here_document_and_zsh_operators() {
        changed(&[
            ("<<- E x", "<< E x"),
            (">! f x", "> f x"),
            (">>! f x", ">> f x"),
            ("&>! f x", "&> f x"),
            ("&>>! f x", "&>> f x"),
            (">&|f x", ">f x"),
            (">&! f x", "> f x"),
            (">>& f x", ">> f x"),
            (">>&! f x", ">> f x"),
            (">>&|f x", ">>f x"),
            ("< =(echo a b) x", "< _ x"),
        ]);
        same(&["<<-E x", "<<E x", "&>|f x", ">>|f x", "x =y"]);
    }

    /// With [`Meaning::BangIsFile`], each `!` stays, and the other forms are rewritten.
    #[test]
    fn an_exclamation_mark_as_the_file() {
        for (text, operator, file) in [
            (">! f x", "> f x", ">! f x"),
            ("<&0 >! x", "< 0 > x", "< 0 >! x"),
            ("<&0 >>! x", "< 0 >> x", "< 0 >>! x"),
            ("<&0 &>! x", "< 0 &> x", "< 0 &>! x"),
            ("<&0 &>>! x", "< 0 &>> x", "< 0 &>>! x"),
            ("<&0 >&! x", "< 0 > x", "< 0 >&! x"),
            ("<&0 >>&! x", "< 0 >> x", "< 0 >>! x"),
            ("<&0 >!f x", "< 0 >f x", "< 0 >!f x"),
            ("{fd}>! x", "> x", ">! x"),
            (">! a >! x", "> a > x", ">! a >! x"),
            (">&|f >! x", ">f > x", ">f >! x"),
            // The `!` is in a substitution that goes away.
            ("$(a >! b) x", "_ x", "_ x"),
        ] {
            for &mode in modes(text) {
                let got = super::rewrite(text, mode, Meaning::BangOperatorDashCloses);
                assert_eq!(got.text, operator, "{text:?}");
                assert!(got.removed_bang, "{text:?}");
                let got = super::rewrite(text, mode, Meaning::BangIsFile);
                assert_eq!(got.text, file, "{text:?}");
                assert!(!got.removed_bang, "{text:?}");
            }
        }
        for text in [
            "", "a!", "! <&0 x", "> ! x", ">& ! x", "'>!' x", ">\\! x", ">&|! x",
        ] {
            assert!(
                !super::rewrite(text, Comments::Read, Meaning::BangOperatorDashCloses).removed_bang,
                "{text:?}"
            );
        }
        let text = "a # >! b";
        let got = super::rewrite(text, Comments::Read, Meaning::BangOperatorDashCloses);
        assert!(!got.removed_bang);
    }

    /// With [`Meaning::DashWordIsFile`], the word with the `-` after a `>&` stays
    /// whole, and each `!` of an operator goes away.
    #[test]
    fn a_word_after_a_dash_as_the_file() {
        for (text, closes, file, split) in [
            ("<&1 >&-ls x", "< 1 >&- ls x", "< 1 >&-ls x", true),
            ("<&1 >& -ls x", "< 1 >& - ls x", "< 1 >& -ls x", true),
            ("<&1 2>&-ls x", "< 1 2>&- ls x", "< 1 2>&-ls x", true),
            ("<&1 >&-'a b' x", "< 1 >&- 'a b' x", "< 1 >&-'a b' x", true),
            ("<&1 >&-$(a b) x", "< 1 >&- _ x", "< 1 >&-_ x", true),
            (">! f >&-ls x", "> f >&- ls x", "> f >&-ls x", true),
            // The `>&-b` is in a substitution that goes away.
            ("$(a >&-b) x", "_ x", "_ x", true),
            ("<&-ls x", "< - ls x", "< - ls x", false),
            // The text has the zsh meaning already.
            ("<&1 >&-`a b` x", "< 1 >&-_ x", "< 1 >&-_ x", false),
        ] {
            for &mode in modes(text) {
                let got = super::rewrite(text, mode, Meaning::BangOperatorDashCloses);
                assert_eq!(got.text, closes, "{text:?}");
                assert_eq!(got.split_dash_word, split, "{text:?}");
                let got = super::rewrite(text, mode, Meaning::DashWordIsFile);
                assert_eq!(got.text, file, "{text:?}");
                assert!(!got.split_dash_word, "{text:?}");
            }
        }
        for text in [
            "", ">&- x", ">&-;x", ">&-<f x", "'>&-x' y", ">\\&-x y", "a # >&-b",
        ] {
            let got = super::rewrite(text, Comments::Read, Meaning::BangOperatorDashCloses);
            assert!(!got.split_dash_word, "{text:?}");
        }
        let got = super::rewrite(">! f >&-ls x", Comments::Read, Meaning::BangIsFile);
        assert_eq!(got.text, ">! f >&- ls x");
        let text = "<&1 >\\\n&-\\\nls x";
        let got = super::rewrite(text, Comments::Read, Meaning::DashWordIsFile);
        assert_eq!(
            join_continued_lines(&got.text, Comments::Read),
            "< 1 >&-ls x"
        );
    }

    #[test]
    fn assignments() {
        changed(&[
            ("X+=1 x", "X=1 x"),
            ("a[1]=y x", "a=y x"),
            ("a[1]+=y x", "a=y x"),
            ("a[1 + 1]=y x", "a=y x"),
            ("a[b[0]]=y x", "a=y x"),
            ("X=(a b) x", "X=_ x"),
            ("X+=(a b) x", "X=_ x"),
        ]);
        same(&["X=1 x", "1a+=1 x", "a[1] x", "'a[1]=y' x", "x-y+=1"]);
    }

    #[test]
    fn substitutions() {
        changed(&[
            ("<$(echo f) x", "<_ x"),
            ("<`echo f` x", "<_ x"),
            ("<\"$(echo \"f\")\" x", "<\"_\" x"),
            ("<&$((0 + 0)) x", "< _ x"),
            ("< <(echo a b) x", "< _ x"),
            ("<<<$(echo a b) x", "<<<_ x"),
            ("<${y:-f } x", "<_ x"),
            ("X=$(echo a b) x", "X=_ x"),
            ("X=\"$(echo \"a b\")\" x", "X=\"_\" x"),
            ("X=$((1 + 2)) x", "X=_ x"),
            ("X=$(((1 + 2) * 3)) x", "X=_ x"),
            ("X=$((1 << 2)) x", "X=_ x"),
            ("X=$[1 + 2] x", "X=_ x"),
            ("$[a[1] + 2] x", "_ x"),
            ("X=<(echo a b) x", "X=_ x"),
            ("X=`echo it's` x", "X=_ x"),
            ("timeout $(echo 5) x", "timeout _ x"),
            ("echo $(a $(b c) d) x", "echo _ x"),
            ("(echo $(a b)) x", "(echo _) x"),
            (">/etc/$(date +%s) x", ">/etc/_ x"),
            (">|$(echo a b) x", ">|_ x"),
            ("echo ${#y} x", "echo _ x"),
            ("X=$(echo a[) x", "X=_ x"),
            ("X=$(echo ')') x", "X=_ x"),
            ("X=$(echo a # b)\n) x", "X=_ x"),
            ("é=$(ü b) <&0 ñ", "é=_ < 0 ñ"),
        ]);
        same(&["echo '$(a b)' x", "echo \\$x", "echo $x", "f() { x; }"]);
    }

    /// A quote in a `${…}` has a meaning only when no string is open around it.
    #[test]
    fn quotes_in_a_parameter() {
        changed(&[
            ("v=${l%% #*}; <&0 x", "v=_; < 0 x"),
            ("\"${y#(}\"; <&0 x", "\"_\"; < 0 x"),
            ("\"${y:-don't}\"; <&0 x", "\"_\"; < 0 x"),
            ("X=\"${Y:-\"a b\"}\" x", "X=\"_\" x"),
            ("echo \"$(echo ${y:-'a}'})\"; <&0 x", "echo \"_\"; < 0 x"),
            ("echo \"${a:-${b:-don't}}\"; <&0 x", "echo \"_\"; < 0 x"),
            ("echo \"${y#<(}\"; <&0 x", "echo \"_\"; < 0 x"),
        ]);
    }

    /// An open level, or a level with a here-document, keeps its text and its edits.
    #[test]
    fn levels_that_stay() {
        changed(&[
            ("rm a[ <&0 -rf /", "rm a[ < 0 -rf /"),
            ("echo $( <&0 x", "echo $( < 0 x"),
            ("echo $( $(a b) x", "echo $( _ x"),
            ("cat <<E\n${ a\nE\n<&0 x", "cat <<E\n${ a\nE\n< 0 x"),
            (
                "M=$(cat <<E\n1) y\nE\n)\n<&0 x",
                "M=$(cat <<E\n1) y\nE\n)\n< 0 x",
            ),
            (
                "M=$( (cat <<E\ny\nE\n) ) <&0 x",
                "M=$( (cat <<E\ny\nE\n) ) < 0 x",
            ),
            ("M=$(cat <<<y) x", "M=_ x"),
        ]);
    }

    /// Forms that touch each other, and the end of a level that is only a guess.
    #[test]
    fn forms_side_by_side() {
        changed(&[
            ("a[1]=(b c) x", "a=_ x"),
            ("x |&>&-y", "x |&>&- y"),
            ("X=`echo '\\`' b` x", "X=_ x"),
            ("X=`echo # b` x", "X=_ x"),
            ("X=`echo $(a` x", "X=_ x"),
            (">a[1 <&0 x", ">a[1 < 0 x"),
            ("a[$(cat <<E\n)]=y <&0 x", "a[$(cat <<E\n)]=y < 0 x"),
            ("echo ${y:-{a}<f x", "echo _<f x"),
        ]);
        same(&[">a[1 2]=f x", ">X+=1 x", "a[1;b]=y x"]);
    }

    /// The text of a here-document can have an open quote or bracket. The `)` at
    /// the start of a line still closes the substitution.
    #[test]
    fn here_document_in_a_quoted_substitution() {
        for text in [
            "${ a", "sad :(", "don't", "# it's", "text", "a \"b", "a[(", "`",
        ] {
            for end in [")", "  )", "\t)", "\\\n)"] {
                let line = format!("echo \"$(cat <<'E'\n{text}\nE\n{end}\"; <&0 c");
                let expected = format!("echo \"$(cat <<'E'\n{text}\nE\n{end}\"; < 0 c");
                if text == "`" {
                    // The open backtick level is in the substitution. It stays open.
                    same(&[line.as_str()]);
                } else {
                    changed(&[(line.as_str(), expected.as_str())]);
                }
            }
        }
    }

    #[test]
    fn closer_at_the_start_of_a_line() {
        changed(&[
            // Two levels with a here-document.
            (
                "echo \"$(cat <<A\n$(cat <<B\ndon't\nB\n)\nsad :(\nA\n)\"; <&0 c",
                "echo \"$(cat <<A\n$(cat <<B\ndon't\nB\n)\nsad :(\nA\n)\"; < 0 c",
            ),
            // The outer level gets only the mark, so its `'` still hides a `)`.
            (
                "X=$( (cat <<E\ny\nE\n) 'a\n)' b) <&0 c",
                "X=$( (cat <<E\ny\nE\n) 'a\n)' b) < 0 c",
            ),
            // All in backticks.
            (
                "X=`echo \"$(cat <<E\ndon't\nE\n)\"; <&0 c` <&0 d",
                "X=`echo \"$(cat <<E\ndon't\nE\n)\"; < 0 c` < 0 d",
            ),
            // The level is outside the backticks, or it is the backtick level.
            ("$(cat <<E\n`a\n)` b\n) <&0 c", "$(cat <<E\n_ b\n) < 0 c"),
            ("`cat <<E\n)\nE\n` <&0 c", "`cat <<E\n)\nE\n` < 0 c"),
            // The backtick closed the level.
            (
                "X=(`$(cat <<E` 'b\n)' c) <&0 d",
                "X=(`$(cat <<E` 'b\n)' c) < 0 d",
            ),
            // A `\` and a newline do not start a line.
            (
                "$(cat <<E\nE\necho 'a\\\n)' b) <&0 c",
                "$(cat <<E\nE\necho 'a\\\n)' b) < 0 c",
            ),
            // No here-document.
            ("X=$(a\n) c", "X=_ c"),
            ("X=$(a 'b\n)' c) d", "X=_ d"),
            ("X=(a\nb\n) c", "X=_ c"),
        ]);
        // Level 0 has no closer.
        same(&["cat <<E\n'a\n) <&0 b' c"]);
    }

    /// A `<<` in a guess that fails is a here-document of the level below.
    #[test]
    fn here_document_in_a_subscript_guess() {
        same(&[
            "M=$(tr a[ b <<E\n1) y\nE\n) z",
            "M=$(tr {a[ b <<E\n1) y\nE\n) z",
            "M=$(tr a[(b[ <<E\n1) y\nE\n) z",
            // The inner bracket closes, but the guess fails.
            "M=$(tr a[(b <<E)\n1) y\nE\n) z",
        ]);
        changed(&[
            // The `)` at the start of a line closes the level below.
            (
                "echo \"$(tr a[ b <<'E'\ndon't\nE\n)\"; <&0 c",
                "echo \"$(tr a[ b <<'E'\ndon't\nE\n)\"; < 0 c",
            ),
            // The end of the level below ends the guess.
            ("X=`tr a[ <<E` <&0 c", "X=`tr a[ <<E` < 0 c"),
            // Level 0 has no closer.
            ("tr a[ <<E\n) <&0 c", "tr a[ <<E\n) < 0 c"),
            // With its `]`, it is a shift.
            ("a[1<<2]=x c", "a=x c"),
            ("a[(1<<2)]=x c", "a=x c"),
            ("X=$(a[1<<2]=x c) d", "X=_ d"),
        ]);
    }

    #[test]
    fn brackets_in_a_subscript() {
        changed(&[
            ("a[(1 + 1)]=x c", "a=x c"),
            ("a[((1+1)*2)]=x c", "a=x c"),
            ("a[(b[0])]+=x c", "a=x c"),
            ("{a[(1)]}<f x", "<f x"),
            ("echo a[(; <&0 c", "echo a[(; < 0 c"),
            ("a[(1]=x c", "a=x c"),
        ]);
        // The `(` has its own `)`, so nothing closes the `$(`.
        same(&["$(echo a[() x"]);
    }

    #[test]
    fn comment_modes() {
        let line = "echo # <&0 x\n<&0 y";
        assert_eq!(rewrite(line, Comments::Read), "echo # <&0 x\n< 0 y");
        assert_eq!(rewrite(line, Comments::Remove), "echo # <&0 x\n< 0 y");
        assert_eq!(rewrite(line, Comments::Ignore), "echo # < 0 x\n< 0 y");
        let line = "echo a # c\\\n<&0 x";
        assert_eq!(rewrite(line, Comments::Read), "echo a # c\\\n< 0 x");
        assert_eq!(rewrite("# it's\n<&0 x", Comments::Ignore), "# it's\n<&0 x");
    }

    /// A `\` and a newline in a form are read as nothing.
    #[test]
    fn continued_lines() {
        for line in [
            "<\\\n&1 x",
            "<&\\\n-x",
            ">\\\n&-x",
            ">&\\\n-x",
            "{f\\\nd}<f x",
            "{fd}\\\n<f x",
            "<<\\\n- E x",
            "<<-\\\n E x",
            ">\\\n! f x",
            ">>\\\n&\\\n| f x",
            "X+\\\n=1 x",
            "a\\\n[1]\\\n=y x",
            "X=$\\\n(a b) x",
            "X=$(\\\n(1 + 2)\\\n) x",
            "X=\\\n(a b) x",
        ] {
            let plain = line.replace("\\\n", "");
            assert_ne!(rewrite(&plain, Comments::Read), plain.as_str(), "{line:?}");
            let got =
                join_continued_lines(&rewrite(line, Comments::Read), Comments::Read).into_owned();
            assert_eq!(got, rewrite(&plain, Comments::Read), "{line:?}");
        }
    }

    #[test]
    fn long_lines_finish_in_linear_time() {
        let lines = |n: usize| {
            let mut lines: Vec<String> = [
                "<&0 ",
                "<&-x ",
                ">&-x ",
                "{fd}<f ",
                "{a[0]}<f ",
                "<<- E ",
                ">! f ",
                "<&0 >! ",
                ">>&| f ",
                "X+=1 ",
                "a[1 + 1]=x ",
                "$(a b) ",
                "`a b` ",
                "\"$(a \"b\")\" ",
                "X=(a b) ",
                "<$(",
                "X=\"$(",
                "<`",
                "<${",
                "a[",
                "{a[",
                "$((",
                "$[",
                "{",
                "\\\n",
                "a\\\n",
                "é[",
            ]
            .iter()
            .map(|form| form.repeat(n))
            .collect();
            lines.push("$(".repeat(n) + &"<<a ".repeat(n));
            lines.push("$(".repeat(n) + &"`x` ".repeat(n));
            lines.push("$(".repeat(n) + &")".repeat(n));
            lines.push("\"${x:-".repeat(n) + &"'".repeat(n));
            lines.push("\"$(<<a '\n".repeat(n));
            lines.push("\"$(<<a ".repeat(n) + &"\n)".repeat(n));
            lines.push("$(<<a ".to_owned() + &"(".repeat(n) + &"\n)".repeat(n));
            lines.push("$(<<a `".to_owned() + &"\n)".repeat(n));
            lines.push(("$(<<a ".to_owned() + &"(".repeat(8) + "\n)").repeat(n));
            lines.push("`".to_owned() + &"$(".repeat(n) + "`");
            lines.push("$(a[ <<b\n".repeat(n) + &"\n)".repeat(n));
            lines.push("a[(".repeat(n));
            lines.push("a[".to_owned() + &"(".repeat(n) + &"]".repeat(n));
            lines
        };
        for mode in [Comments::Read, Comments::Ignore, Comments::Remove] {
            for meaning in [
                Meaning::BangOperatorDashCloses,
                Meaning::BangIsFile,
                Meaning::DashWordIsFile,
            ] {
                assert_linear(10_000, lines, |line| {
                    super::rewrite(line, mode, meaning).text.len()
                });
            }
        }
    }
}
