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
//! It does not search for the end of a level, and it does not walk over the stack.
//! So the time is linear in the length of the line.

#![cfg_attr(not(test), allow(dead_code))]

use std::borrow::Cow;

use super::Comments;

/// `command` with each form that the parser misreads written in a form that it
/// reads. Borrows the input when there is nothing to change.
///
/// `comments` tells how to read a `#` that is not in a substitution, a subshell or
/// an array. In these, a `#` at the start of a word always starts a comment.
pub(super) fn rewrite(command: &str, comments: Comments) -> Cow<'_, str> {
    let edits = Scanner::new(command, comments).scan();
    if edits.is_empty() {
        return Cow::Borrowed(command);
    }
    let mut out = String::with_capacity(command.len() + edits.len());
    let mut copied = 0;
    for edit in edits {
        out.push_str(&command[copied..edit.from]);
        out.push_str(edit.text);
        copied = edit.to;
    }
    out.push_str(&command[copied..]);
    Cow::Owned(out)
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
    /// A `[` in a subscript.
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
    /// The level is a string, or a string is open between it and the nearest
    /// command level. Then a `'` is an ordinary character.
    in_string: bool,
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
    edits: Vec<Edit>,
    /// The levels that are open around `top`.
    outer: Vec<Level>,
    top: Level,
    /// The number of levels in `outer` when the open backtick level opened. There
    /// is at most one such level, because the next backtick always closes it.
    backtick: Option<usize>,
    place: Place,
    hidden: Hidden,
}

impl<'a> Scanner<'a> {
    fn new(command: &'a str, comments: Comments) -> Self {
        Self {
            bytes: command.as_bytes(),
            i: 0,
            comments,
            edits: Vec::new(),
            outer: Vec::new(),
            top: Level {
                kind: Kind::Command,
                closer: None,
                start: 0,
                first_edit: 0,
                replaced: false,
                keep: false,
                in_string: false,
            },
            backtick: None,
            place: Place::Start,
            hidden: Hidden::No,
        }
    }

    fn scan(mut self) -> Vec<Edit> {
        while let Some(&c) = self.bytes.get(self.i) {
            if c == b'`' && self.backtick.is_some() {
                self.close_backtick();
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
        self.edits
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
            && matches!(c, b')' | b'}' | b'\n' | b';' | b'&' | b'|')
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
                self.read_copy(at + 1);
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
        if self.top.kind == Kind::Command {
            self.top.keep = true;
        }
        self.go_to(after, Place::Target);
        if c == Some(b'-') {
            if matches!(self.peek(at + 1).1, Some(b' ' | b'\t')) {
                self.edit(at, at + 1, "");
            }
            self.i = at + 1;
        }
    }

    /// Read the rest of a redirect operator with a `>` that ends at `after`. With
    /// `both`, an `&` is before the `>`.
    fn read_output(&mut self, mut after: usize, both: bool) {
        let (mut at, mut c) = self.peek(after);
        let append = c == Some(b'>');
        if append {
            after = at + 1;
            (at, c) = self.peek(after);
        }
        self.go_to(after, Place::Target);
        match c {
            Some(b'|') => self.i = at + 1,
            Some(b'!') => self.remove_operator_part(at, at + 1),
            Some(b'&') if !both => match self.peek(at + 1) {
                (_, Some(b'&')) => {}
                (last, Some(b'|' | b'!')) => self.remove_operator_part(at, last + 1),
                _ if append => self.remove_operator_part(at, at + 1),
                _ => self.read_copy(at + 1),
            },
            _ => {}
        }
    }

    /// Remove the end of a zsh operator. The target is next.
    fn remove_operator_part(&mut self, from: usize, to: usize) {
        self.edit(from, to, "");
        self.i = to;
    }

    /// Read the blanks and the `-` after a `<&` or `>&` that ends at `after`. The
    /// `-` ends the redirect, and a new word starts after it.
    fn read_copy(&mut self, after: usize) {
        let (mut at, mut c) = self.peek(after);
        while matches!(c, Some(b' ' | b'\t')) {
            (at, c) = self.peek(at + 1);
        }
        self.go_to(at, Place::Target);
        if c != Some(b'-') {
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
            in_string,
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

    /// Remove the top level from the stack and give its mark to the level below.
    /// Its edits stay. Gives `None` for the line itself, which stays open.
    fn pop(&mut self) -> Option<Level> {
        let mut below = self.outer.pop()?;
        below.keep |= self.top.keep;
        Some(std::mem::replace(&mut self.top, below))
    }

    /// Close the open backtick level at the backtick, with all that is open in it.
    fn close_backtick(&mut self) {
        if let Some(outer) = self.backtick.take() {
            while self.outer.len() > outer {
                self.pop();
            }
        }
        self.hidden = Hidden::No;
        self.close();
    }

    /// Close the top level at its closer, which is the next byte.
    fn close(&mut self) {
        let end = self.i + 1;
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

#[cfg(test)]
mod tests {
    use super::super::join_continued_lines;
    use super::super::linear_time::assert_linear;
    use super::*;

    /// Check each text and its result.
    fn changed(rows: &[(&str, &str)]) {
        for (text, expected) in rows {
            assert_eq!(rewrite(text, Comments::Read), *expected, "{text:?}");
        }
    }

    /// Check that each text gives no edit.
    fn same(texts: &[&str]) {
        for text in texts {
            let got = rewrite(text, Comments::Read);
            assert!(matches!(got, Cow::Borrowed(_)), "{text:?} gives {got:?}");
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
            lines
        };
        for mode in [Comments::Read, Comments::Ignore, Comments::Remove] {
            assert_linear(10_000, lines, |line| rewrite(line, mode).len());
        }
    }
}
