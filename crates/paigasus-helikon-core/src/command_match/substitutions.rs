//! The text of each substitution of a line, for the deny rules and the guards.
//!
//! A shell runs `$(…)`, `` `…` ``, `<(…)` and `>(…)` also in an argument, in an
//! assignment and in double quotes. The matcher reads each text of this module as
//! one more command. It also reads the line with a `_` for each substitution, to find
//! the command after one.
//!
//! The scan reads the line once, from left to right, with a stack of open levels.
//! A character goes only into the text of the innermost open substitution, and a
//! closed substitution is a `_` in the text around it. So the texts together are not
//! longer than the line. Only the text in backticks is scanned again. Backticks in
//! backticks need two times the `\` at each level, so there are few such levels.
//!
//! The shells read some forms differently, and one wrong quote hides all the text
//! after it. So there is one scan with the rules of each [`Family`], and one more when
//! a `((` or `$((` was a subshell.
//!
//! This is not a full shell parser. Where the end of a substitution is not found,
//! its text goes to the end of the line.

use std::collections::{HashMap, HashSet, VecDeque};

use commands::{is_descriptor, Commands, Group, Next};
use family::Family;
use here_document::{delimiter, Document, Lines};

mod commands;
mod family;
mod here_document;

#[cfg(test)]
thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The result of `run`. In `run`, on this thread, the deny rules and the guards read
/// a line as before SMA-1035, without the texts of this module.
#[cfg(test)]
pub(crate) fn without_substitutions<T>(run: impl FnOnce() -> T) -> T {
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

/// The texts of a line with a substitution. In each list, equal texts are there once.
#[derive(Default)]
pub(super) struct Texts {
    /// The line with each substitution as `_`. The families can read it differently.
    /// A command after a substitution is easy to read here, also when the substitution
    /// has a here-document or a `case` pattern without its `(`.
    pub(super) lines: Vec<String>,
    /// The text of each substitution that a shell runs, the outer one before the ones
    /// in it.
    pub(super) bodies: Vec<String>,
}

/// The [`Texts`] of `command`. They are empty when it has no substitution.
pub(super) fn texts(command: &str) -> Texts {
    #[cfg(test)]
    if OFF.get() {
        return Texts::default();
    }
    if !has_opener(command) {
        return Texts::default();
    }
    let mut found = Texts::default();
    let mut add = |mut texts: Vec<String>| {
        found.bodies.extend(texts.drain(1..));
        found.lines.append(&mut texts);
    };
    for family in [Family::Bash, Family::Zsh, Family::Dash] {
        let mut rules = Rules::new(family);
        let line = Kind::line(family);
        add(scan(command, line, &mut rules));
        if family.reads_subshells_again() && !rules.found.is_empty() {
            rules.subshells = std::mem::take(&mut rules.found);
            let line = Kind::line(family);
            add(scan(command, line, &mut rules));
        }
    }
    for texts in [&mut found.lines, &mut found.bodies] {
        let mut seen = HashSet::new();
        texts.retain(|text| !text.trim().is_empty() && seen.insert(text.clone()));
    }
    found
}

/// The offsets of the openers `((` and `$((` that did not end in `))`, for each scanned
/// text. A text in backticks has its own offsets.
type Openers = HashMap<String, HashSet<usize>>;

/// What the scans of a line and of the texts in it have in common.
struct Rules {
    family: Family,
    /// Read these openers as subshells.
    subshells: Openers,
    /// The openers that this scan found.
    found: Openers,
}

impl Rules {
    fn new(family: Family) -> Self {
        Self {
            family,
            subshells: Openers::new(),
            found: Openers::new(),
        }
    }
}

/// True when `command` has a character sequence that can open a substitution.
fn has_opener(command: &str) -> bool {
    let bytes = command.as_bytes();
    bytes.iter().enumerate().any(|(i, c)| match c {
        b'`' => true,
        b'$' | b'<' | b'>' => peek(bytes, i + 1).1 == Some(b'('),
        _ => false,
    })
}

/// The first index from `from` that is not a `\` and a newline, and its byte.
fn peek(bytes: &[u8], mut from: usize) -> (usize, Option<u8>) {
    while bytes.get(from..).is_some_and(|b| b.starts_with(b"\\\n")) {
        from += 2;
    }
    (from, bytes.get(from).copied())
}

/// `text` with each substitution as `_`, and then the text of each substitution in
/// it, in the order of the openers. A text can be empty. `kind` tells how to read
/// `text`.
fn scan(text: &str, kind: Kind, rules: &mut Rules) -> Vec<String> {
    let mut scanner = Scanner {
        full: text,
        text,
        bytes: text.as_bytes(),
        i: 0,
        levels: Vec::new(),
        top: Level::new(kind, 0, 0),
        texts: vec![String::new()],
        documents: vec![VecDeque::new()],
        waiting: VecDeque::new(),
        lines: HashMap::new(),
        subshells: rules.subshells.get(text).cloned().unwrap_or_default(),
        found: HashSet::new(),
        rules,
    };
    scanner.run();
    if !scanner.found.is_empty() {
        let found = scanner.rules.found.entry(text.to_owned());
        found.or_default().extend(scanner.found);
    }
    scanner.texts
}

/// The kind of a level. It decides which characters have a meaning.
enum Kind {
    /// The line itself, a substitution, or a `(…)` in one of them.
    Command(Commands),
    /// `$((…))`, `((…))`, `$[…]`, and each inner `(` or `[`.
    Arithmetic(Arithmetic),
    /// `${…}`.
    Parameter(Part),
    /// `"…"`.
    String,
    /// `'…'` in a `"${x:-…}"`, or the text between the quotes in a subscript. bash
    /// pairs the quotes, but still runs the substitutions between them.
    PairedQuotes,
    /// The text of a here-document without a quoted delimiter.
    Document(OpenDocument),
}

impl Kind {
    /// The kind of a full command line.
    fn line(family: Family) -> Self {
        Self::Command(Commands::new(Group::Line, family))
    }
}

/// An open here-document.
struct OpenDocument {
    document: Document,
    /// The here-documents of the same line that come after it.
    rest: VecDeque<Document>,
    /// The scan goes on here after the text.
    after: usize,
    /// The end of [`Scanner::text`] outside the here-document.
    outer_end: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Arithmetic {
    /// `$((`, which has its own text.
    Substitution,
    /// `((`.
    Command,
    /// `(` in one of these.
    Paren,
    /// `$[`, and `[` in it.
    Bracket,
}

/// The place of the scan in a `${…}`.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// Directly after the `${`. A character such as `#` is the name here.
    Start,
    /// In the flags of zsh, as in `${(f)x}`.
    Flags,
    Name,
    /// In the `[…]` after the name, with the number of open `[`.
    Subscript(usize),
    /// The pattern after `#`, `%`, `^` or `,`.
    Pattern,
    /// The pattern after `/`. The next `/` ends it.
    Replaced,
    /// The word after each other operator.
    Word,
}

/// An open level.
struct Level {
    kind: Kind,
    /// The first byte after the opener.
    start: usize,
    /// The first byte of the opener.
    opener: usize,
    /// The level is in a substitution of the same scan.
    in_substitution: bool,
    /// The index of its text in [`Scanner::texts`].
    text: usize,
    /// The level is read as in double quotes: a `'` is not a quote.
    as_in_string: bool,
}

impl Level {
    fn new(kind: Kind, start: usize, text: usize) -> Self {
        let as_in_string = !matches!(kind, Kind::Command(_) | Kind::Parameter(_));
        Self {
            kind,
            start,
            opener: start,
            in_substitution: false,
            text,
            as_in_string,
        }
    }
}

struct Scanner<'a> {
    /// The text to scan.
    full: &'a str,
    /// The part of `full` up to the end of the open here-document. An opener in a
    /// here-document has no effect after it.
    text: &'a str,
    bytes: &'a [u8],
    /// The next byte to read. It is always at the start of a character.
    i: usize,
    /// The levels that are open around `top`.
    levels: Vec<Level>,
    top: Level,
    /// The text of the line, and of each substitution in the order of the openers.
    texts: Vec<String>,
    /// For the line and for each open substitution, the here-documents that wait for the
    /// next newline. A `(…)` in a substitution has no own list.
    documents: Vec<VecDeque<Document>>,
    /// The here-documents of closed substitutions that still wait for their text.
    waiting: VecDeque<Document>,
    /// The [`Lines`] of `full`, with each pair of its two options.
    lines: HashMap<(bool, bool), Lines<'a>>,
    /// The openers in this text that are subshells.
    subshells: HashSet<usize>,
    /// The openers in this text that did not end in `))`.
    found: HashSet<usize>,
    rules: &'a mut Rules,
}

impl<'a> Scanner<'a> {
    fn run(&mut self) {
        loop {
            if let Some(after) = self.end_of_document_in_place() {
                self.close_document(after);
            }
            // A `\` and a newline are nothing. A comment and single quotes, where they
            // are text, are read in one step.
            let (i, c) = peek(self.bytes, self.i);
            self.i = i;
            let Some(c) = c else {
                match self.end_text() {
                    Some(after) => self.close_document(after),
                    None => return,
                }
                continue;
            };
            match self.top.kind {
                Kind::Command(_) => self.read_command(c),
                Kind::Arithmetic(kind) => self.read_arithmetic(c, kind),
                Kind::Parameter(part) => self.read_parameter(c, part),
                Kind::String if c == b'"' => self.close(1),
                Kind::PairedQuotes if c == b'\'' => self.close(1),
                // The `'` after a `\` still ends these quotes.
                Kind::PairedQuotes if c == b'\\' && self.peek(1).1 == Some(b'\'') => self.copy(1),
                Kind::PairedQuotes | Kind::Document(_) if c == b'"' => self.copy(1),
                Kind::String | Kind::PairedQuotes | Kind::Document(_) => self.read_common(c),
            }
            if c == b'\n' {
                self.start_documents();
            }
        }
    }

    fn family(&self) -> Family {
        self.rules.family
    }

    /// Set the end of the text to scan.
    fn set_end(&mut self, end: usize) {
        self.text = &self.full[..end];
        self.bytes = self.text.as_bytes();
    }

    /// Close the levels at the end of the text, up to an open here-document. Return
    /// where the scan goes on after it.
    fn end_text(&mut self) -> Option<usize> {
        loop {
            match &self.top.kind {
                Kind::Document(open) => return Some(open.after),
                Kind::Arithmetic(Arithmetic::Substitution | Arithmetic::Command) => {
                    self.found.insert(self.top.opener);
                }
                _ => {}
            }
            self.pop_level()?;
        }
    }

    /// After a newline, start the texts of the here-documents that wait for it.
    fn start_documents(&mut self) {
        let mut documents = std::mem::take(&mut self.waiting);
        // A newline in a pattern, a string or a `${…}` does not start them.
        let is_start = match &self.top.kind {
            Kind::Command(commands) => commands.group != Group::Pattern,
            Kind::Arithmetic(Arithmetic::Command | Arithmetic::Paren) => {
                self.family().starts_documents_in_arithmetic()
            }
            _ => false,
        };
        if let (true, Some(own)) = (is_start, self.documents.last_mut()) {
            documents.append(own);
        }
        self.read_documents(documents);
    }

    /// Read the texts of `documents`, of which the first one starts here. No text goes
    /// into the text of the top level.
    fn read_documents(&mut self, mut documents: VecDeque<Document>) {
        while let Some(document) = documents.pop_front() {
            let in_place = !document.is_quoted && self.family().reads_document_in_place();
            let (end, after) = if in_place {
                (self.text.len(), self.text.len())
            } else {
                self.find_end(&document)
            };
            // The line is UTF-8, so a part of it that is not UTF-8 ends in a character.
            let ends_in_character = std::str::from_utf8(&document.delimiter).is_err();
            if !document.is_quoted {
                let open = OpenDocument {
                    document,
                    rest: documents,
                    after,
                    outer_end: self.text.len(),
                };
                self.open_substitution(Kind::Document(open), self.i);
                return self.set_end(end);
            }
            self.i = after;
            if !self.is_at_line_start() {
                if ends_in_character {
                    // The rest of the character is the start of a word.
                    self.push("_");
                    if let Some(commands) = self.commands() {
                        commands.read_word("_", false);
                    }
                }
                // The other texts start at the next line.
                self.waiting = documents;
                return;
            }
        }
    }

    /// Close the open here-document. The scan goes on at `after`.
    fn close_document(&mut self, after: usize) {
        let Some(inner) = self.pop_level() else {
            return;
        };
        self.texts[inner.text].clear();
        if let Kind::Document(open) = inner.kind {
            self.set_end(open.outer_end);
            self.i = after;
            // A here-document that still waits in the text has no text.
            self.waiting.clear();
            if self.is_at_line_start() {
                self.read_documents(open.rest);
            } else {
                self.waiting = open.rest;
            }
        }
    }

    fn is_at_line_start(&self) -> bool {
        self.i == self.bytes.len() || self.bytes[..self.i].ends_with(b"\n")
    }

    /// The end of the text of `document`, which starts here, and the place after its
    /// delimiter.
    fn find_end(&mut self, document: &Document) -> (usize, usize) {
        let options = (document.strips_tabs, !document.is_quoted);
        let full = self.full;
        let lines = self
            .lines
            .entry(options)
            .or_insert_with(|| Lines::new(full, options.0, options.1));
        let end = self.text.len();
        match lines.find(document, self.i) {
            Some(line) if line.start < end => {
                let after = line.end.unwrap_or_else(|| {
                    let rest = &self.bytes[line.start..];
                    line.start + document.end_of_delimiter(rest).unwrap_or(0)
                });
                // The delimiter can end in a character. The text must not.
                let after = (after..end).find(|&at| self.text.is_char_boundary(at));
                (line.start, after.unwrap_or(end))
            }
            _ => (end, end),
        }
    }

    /// The place after the delimiter line of a here-document that is read in place, when
    /// this line starts here.
    fn end_of_document_in_place(&self) -> Option<usize> {
        let Kind::Document(open) = &self.top.kind else {
            return None;
        };
        if !self.family().reads_document_in_place() || !self.is_at_line_start() {
            return None;
        }
        let rest = &self.bytes[self.i..];
        let end = open.document.end_of_delimiter(rest)?;
        match rest.get(end) {
            None => Some(self.bytes.len()),
            Some(b'\n') => Some(self.i + end + 1),
            Some(_) => None,
        }
    }

    /// [`peek`] at `offset` bytes after `i`.
    fn peek(&self, offset: usize) -> (usize, Option<u8>) {
        peek(self.bytes, self.i + offset)
    }

    fn push(&mut self, text: &str) {
        self.texts[self.top.text].push_str(text);
    }

    /// Move `length` bytes of the source to the text of the top level.
    fn copy(&mut self, length: usize) {
        self.copy_to(self.i + length);
    }

    fn copy_to(&mut self, end: usize) {
        let text = &self.text[self.i..end];
        self.push(text);
        self.i = end;
    }

    /// Move one character of the source to the text of the top level.
    fn copy_character(&mut self) {
        let length = self.text[self.i..].chars().next().map_or(0, char::len_utf8);
        self.copy(length);
    }

    /// The state of the top level when it is of the kind [`Kind::Command`].
    fn commands(&mut self) -> Option<&mut Commands> {
        match &mut self.top.kind {
            Kind::Command(commands) => Some(commands),
            _ => None,
        }
    }

    /// Open a level that writes to the text of the top level. Its first byte is at
    /// `start`.
    fn open(&mut self, kind: Kind, start: usize) {
        let mut level = Level::new(kind, start, self.top.text);
        if matches!(level.kind, Kind::Parameter(_)) {
            level.as_in_string = self.top.as_in_string;
        }
        level.opener = self.i;
        level.in_substitution = self.top.in_substitution;
        self.levels.push(std::mem::replace(&mut self.top, level));
        self.i = start;
    }

    /// Open a level with its own text.
    fn open_substitution(&mut self, kind: Kind, start: usize) {
        self.open(kind, start);
        self.top.text = self.texts.len();
        self.top.in_substitution = true;
        self.documents.push(VecDeque::new());
        self.texts.push(String::new());
    }

    /// Open a `$(`, `<(` or `>(`.
    fn open_command_substitution(&mut self, start: usize) {
        let commands = Commands::new(Group::Substitution, self.family());
        self.open_substitution(Kind::Command(commands), start);
    }

    /// Open a `(` that is a subshell at the start of the top level.
    fn open_subshell(&mut self, start: usize) {
        self.push("(");
        let commands = Commands::new(Group::Subshell, self.family());
        self.open(Kind::Command(commands), start);
    }

    /// Remove the top level and return it. `None` when it is the last one.
    fn pop_level(&mut self) -> Option<Level> {
        let outer = self.levels.pop()?;
        let inner = std::mem::replace(&mut self.top, outer);
        if inner.text != self.top.text {
            self.documents.pop();
        }
        Some(inner)
    }

    /// Close the top level, of which the closer has `length` bytes. A substitution is
    /// a `_` in the text around it.
    fn close(&mut self, length: usize) {
        let Some(inner) = self.pop_level() else {
            return self.copy(length);
        };
        if inner.text == self.top.text {
            self.copy(length);
        } else {
            self.push("_");
            self.i += length;
        }
    }

    /// Read a character of the line, a substitution or a `(…)`.
    fn read_command(&mut self, c: u8) {
        let Some(commands) = self.commands() else {
            return;
        };
        match c {
            b' ' | b'\t' => {
                commands.end_word();
                self.copy(1);
            }
            b'\n' => {
                commands.end_word();
                commands.brackets = 0;
                // A newline can be before the `in` of a `case`, before a pattern and in
                // a `[[ … ]]`.
                if !commands.is_in_pattern()
                    && !commands.is_in_test()
                    && commands.next != Next::CaseIn
                {
                    commands.start_command();
                }
                self.copy(1);
            }
            b';' | b'&' | b'|' => self.read_operator(c),
            b'<' | b'>' => self.read_angle(c),
            b'(' => self.read_paren(),
            b')' => self.read_closing_paren(),
            b'#' if commands.can_start_comment() => {
                let rest = &self.bytes[self.i..];
                self.i += rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len());
            }
            _ => self.read_word(c),
        }
    }

    /// Read `;`, `&`, `|`, and the operators that start with them.
    fn read_operator(&mut self, c: u8) {
        let (second, after) = self.peek(1);
        let Some(commands) = self.commands() else {
            return;
        };
        if c == b'&' && after == Some(b'>') {
            // The redirect `&>`.
            commands.in_word = false;
        } else if c == b'|' && commands.is_in_pattern() {
            commands.in_word = false;
        } else if c != b';' && commands.is_in_test() {
            // In a regex, a `|` is a part of the word. A `&&` or `||` ends each other word.
            let is_or = after == Some(b'|') && commands.family.ends_regex_at_or();
            commands.in_word = c == b'|' && commands.next == Next::TestRegex && !is_or;
            if !commands.in_word {
                commands.next = Next::Test;
            }
        } else {
            commands.start_command();
            // `;;`, `;&` and `;|` end the commands of a pattern.
            if c == b';' && matches!(after, Some(b';' | b'&' | b'|')) {
                if commands.cases > 0 {
                    commands.next = Next::Pattern;
                }
                self.copy(1);
                self.i = second;
                // The `&` of `;;&`.
                if let (third, Some(b'&')) = self.peek(1) {
                    self.copy(1);
                    self.i = third;
                }
            }
        }
        self.copy(1);
    }

    /// Read `<(`, `>(` or a redirect operator.
    fn read_angle(&mut self, c: u8) {
        let (second, after) = self.peek(1);
        let Some(commands) = self.commands() else {
            return;
        };
        if after == Some(b'(') {
            if !commands.in_word {
                commands.read_word("", false);
            }
            return self.open_command_substitution(second + 1);
        }
        let can_open_document = commands.can_open_document();
        commands.read_redirect();
        if c == b'<' && after == Some(b'<') {
            if let (_, Some(b'<')) = peek(self.bytes, second + 1) {
                // The `<<<` of a string. Its last `<` is read as a redirect.
                self.push("<<");
                self.i = second + 1;
                return;
            }
            if can_open_document && self.read_document_operator(second + 1) {
                return;
            }
        }
        self.copy(1);
        // The second character of `>&`, `<&` and `>|` is not an operator.
        if after == Some(b'&') || (c == b'>' && after == Some(b'|')) {
            self.i = second;
            self.copy(1);
        }
    }

    /// Read the `<<` of a here-document and its delimiter. `from` is the byte after the
    /// `<<`. False when there is no delimiter.
    fn read_document_operator(&mut self, from: usize) -> bool {
        let (dash, c) = peek(self.bytes, from);
        let strips_tabs = c == Some(b'-');
        let from = if strips_tabs { dash + 1 } else { from };
        let Some((delimiter, is_quoted, end)) = delimiter(self.text, from, self.family()) else {
            return false;
        };
        self.copy_to(end);
        let ends_before_paren =
            self.top.in_substitution && self.family().ends_document_before_paren();
        let mut document = Document {
            delimiter,
            is_quoted,
            strips_tabs,
            ends_before_paren,
        };
        document.read_tabs(self.family());
        if let Some(commands) = self.commands() {
            commands.read_word("", false);
        }
        if let Some(documents) = self.documents.last_mut() {
            documents.push_back(document);
        }
        true
    }

    /// Read a `(` that is not a part of `$(`, `<(` or `>(`.
    fn read_paren(&mut self) {
        let (second, after) = self.peek(1);
        let is_after_equals = self.text[..self.i].ends_with('=');
        let Some(commands) = self.commands() else {
            return;
        };
        if !commands.in_word && commands.next == Next::Pattern {
            // The own `(` of a pattern.
            commands.next = Next::PatternRest;
            commands.has_open_pattern = true;
            return self.copy(1);
        }
        let is_subshell = commands.can_open_subshell();
        if after == Some(b'(')
            && (is_subshell || (!commands.in_word && commands.next == Next::LoopName))
        {
            commands.start_command();
            if self.subshells.contains(&self.i) {
                self.open_subshell(second);
                return self.open_subshell(second + 1);
            }
            self.push("((");
            return self.open(Kind::Arithmetic(Arithmetic::Command), second + 1);
        }
        let group = if is_subshell {
            commands.start_command();
            Group::Subshell
        } else if !commands.in_word && commands.next == Next::Test {
            Group::Condition
        } else if is_after_equals && commands.can_open_array() {
            Group::Array
        } else {
            commands.in_word = true;
            Group::Pattern
        };
        let mut inner = Commands::new(group, commands.family);
        inner.in_subscript =
            group == Group::Pattern && (commands.in_subscript || commands.brackets > 0);
        self.push("(");
        self.open(Kind::Command(inner), self.i + 1);
    }

    fn read_closing_paren(&mut self) {
        let Some(commands) = self.commands() else {
            return;
        };
        let group = commands.group;
        if std::mem::take(&mut commands.has_open_pattern)
            && commands.is_in_pattern()
            && commands.family.has_pattern_after_group()
            && self.has_more_pattern()
        {
            return self.copy(1);
        }
        let Some(commands) = self.commands() else {
            return;
        };
        if commands.is_in_pattern() || group == Group::Line {
            commands.start_command();
            return self.copy(1);
        }
        // This is done one time for each level, so the work stays linear.
        let inner = &self.bytes[self.top.start..self.i];
        let is_empty = inner.iter().all(|c| matches!(c, b' ' | b'\t'));
        if group == Group::Substitution && self.family().keeps_waiting_documents() {
            if let Some(documents) = self.documents.last_mut() {
                self.waiting.append(documents);
            }
        }
        self.close(1);
        // The `()` of a function head.
        if is_empty && group != Group::Substitution {
            if let Some(commands) = self.commands() {
                if !commands.is_in_pattern() && !commands.is_in_test() {
                    commands.start_command();
                }
            }
        }
    }

    /// Whether the pattern of a `case` goes on after the `)` of its first group, as in
    /// `(a)b` and `(a) | b`.
    fn has_more_pattern(&self) -> bool {
        let (next, c) = self.peek(1);
        match c {
            Some(b' ' | b'\t') => {
                let rest = &self.bytes[next..];
                rest.iter().find(|c| !matches!(c, b' ' | b'\t')) == Some(&b'|')
            }
            Some(c) => !b"\n;&<>)".contains(&c),
            None => false,
        }
    }

    /// Read a part of a word: a run of ordinary characters, or a character with a
    /// meaning in it.
    fn read_word(&mut self, c: u8) {
        let (end, word) = self.ordinary_run();
        let is_full_word = !matches!(
            self.bytes.get(end),
            Some(b'\'' | b'"' | b'`' | b'$' | b'\\')
        );
        // The `2` of `2>f` is a part of the redirect.
        let is_descriptor =
            matches!(self.bytes.get(end), Some(b'<' | b'>')) && is_descriptor(&word);
        let is_before_paren = self.bytes.get(end) == Some(&b'(');
        let Some(commands) = self.commands() else {
            return;
        };
        // In a regex, a `(` is a part of the word, as in `[[ x =~ ]](a) ]]`.
        let is_full_word = is_full_word && !(is_before_paren && commands.next == Next::TestRegex);
        let is_start = !commands.in_word && !is_descriptor;
        if is_start {
            commands.read_word(&word, is_full_word);
        }
        commands.count_brackets(&word, is_start);
        if !word.is_empty() {
            self.push(&word);
            self.i = end;
        } else if c == b'\'' {
            self.read_quote();
        } else {
            self.read_common(c);
        }
    }

    /// The ordinary characters from `i`, without each `\` and newline, and their end.
    fn ordinary_run(&self) -> (usize, String) {
        let mut word = String::new();
        let mut from = self.i;
        loop {
            let rest = &self.bytes[from..];
            let is_special = |c: &u8| b" \t\n;&|<>()'\"`$\\".contains(c);
            let end = from + rest.iter().position(is_special).unwrap_or(rest.len());
            word.push_str(&self.text[from..end]);
            from = peek(self.bytes, end).0;
            if from == end {
                return (end, word);
            }
        }
    }

    /// Read a `'` that goes with the next one.
    fn read_quote(&mut self) {
        if self.has_single_quotes() {
            self.read_single_quotes(false);
        } else if !self.family().pairs_quotes_in_strings() {
            self.copy(1);
        } else {
            self.push("'");
            self.open(Kind::PairedQuotes, self.i + 1);
        }
    }

    /// Read a text in single quotes. With `has_escapes`, it is a `$'…'`, and a `\`
    /// hides the next character.
    ///
    /// A subscript can be a number, and then the shells expand the text in its quotes.
    /// They find the end of the quotes first, so the text is scanned on its own. An
    /// opener without its end has no effect after the quotes.
    fn read_single_quotes(&mut self, has_escapes: bool) {
        let start = self.i + 1;
        let mut end = start;
        while let Some(&c) = self.bytes.get(end) {
            match c {
                b'\'' => break,
                b'\\' if has_escapes => end += 2,
                _ => end += 1,
            }
        }
        // The loop stops only at a `'` or at the end, so `end` is not in a character.
        end = end.min(self.bytes.len());
        let after = self.bytes.len().min(end + 1);
        if !self.is_in_subscript() {
            return self.copy_to(after);
        }
        let mut texts = scan(&self.text[start..end], Kind::PairedQuotes, self.rules);
        let inner = std::mem::take(&mut texts[0]);
        self.push("'");
        self.push(&inner);
        self.push(&self.text[end..after]);
        self.texts.extend(texts.into_iter().skip(1));
        self.i = after;
    }

    /// Read a character that has the same meaning in each level.
    fn read_common(&mut self, c: u8) {
        match c {
            b'\\' => {
                self.copy(1);
                self.copy_character();
            }
            b'"' => {
                self.push("\"");
                self.open(Kind::String, self.i + 1);
            }
            b'`' => self.read_backticks(),
            b'$' => self.read_dollar(),
            _ => self.copy_character(),
        }
    }

    /// Read a `$` and the bracket or the quote after it.
    fn read_dollar(&mut self) {
        let (at, c) = self.peek(1);
        let after = at + 1;
        match c {
            Some(b'(') => match peek(self.bytes, after) {
                (inner, Some(b'(')) if self.subshells.contains(&self.i) => {
                    self.open_command_substitution(inner);
                    self.open_subshell(inner + 1);
                }
                (inner, Some(b'(')) => {
                    let kind = Kind::Arithmetic(Arithmetic::Substitution);
                    self.open_substitution(kind, inner + 1);
                    self.push("(");
                }
                _ => self.open_command_substitution(after),
            },
            Some(b'[') => {
                self.push("$[");
                self.open(Kind::Arithmetic(Arithmetic::Bracket), after);
            }
            Some(b'{') => {
                self.push("${");
                self.open(Kind::Parameter(Part::Start), after);
            }
            Some(b'$') => {
                // `$$` is the process ID.
                self.copy(1);
                self.i = at;
                let opens_quote =
                    self.peek(1).1 == Some(b'\'') && self.family().has_dollar_quotes_after_dollar();
                if !opens_quote {
                    self.copy(1);
                }
            }
            Some(b'\'') if self.has_single_quotes() && self.family().has_dollar_quotes() => {
                self.copy(1);
                self.i = at;
                self.read_single_quotes(true);
            }
            _ => self.copy(1),
        }
    }

    /// Whether the end of a `'` in the top level is the next one, also in a `$(`.
    fn has_single_quotes(&self) -> bool {
        !self.top.as_in_string
            || matches!(
                self.top.kind,
                Kind::Parameter(Part::Subscript(_) | Part::Pattern | Part::Replaced)
            )
    }

    fn is_in_subscript(&self) -> bool {
        match &self.top.kind {
            Kind::Command(commands) => commands.brackets > 0 || commands.in_subscript,
            Kind::Parameter(part) => matches!(part, Part::Subscript(_)),
            _ => false,
        }
    }

    /// Read a text in backticks. The shells first search for the end, also in single
    /// quotes and in a comment, and remove one level of `\`.
    fn read_backticks(&mut self) {
        let has_escaped_quotes = match self.top.kind {
            Kind::Document(_) => self.family().has_escaped_quotes_in_documents(),
            _ => self.top.as_in_string,
        };
        let is_hidden =
            |c: u8| matches!(c, b'`' | b'$' | b'\\') || (c == b'"' && has_escaped_quotes);
        let mut body = String::new();
        let mut copied = self.i + 1;
        let mut end = copied;
        while let Some(&c) = self.bytes.get(end) {
            match (c, self.bytes.get(end + 1)) {
                (b'`', _) => break,
                (b'\\', Some(&next)) => {
                    if is_hidden(next) {
                        body.push_str(&self.text[copied..end]);
                        copied = end + 1;
                    }
                    end += 2;
                }
                _ => end += 1,
            }
        }
        // The loop stops only at a backtick or at the end, so `end` is not in a character.
        end = end.min(self.bytes.len());
        body.push_str(&self.text[copied..end]);
        let line = Kind::line(self.family());
        self.texts.extend(scan(&body, line, self.rules));
        self.push("_");
        self.i = self.bytes.len().min(end + 1);
    }

    /// Read a character of `$((…))`, `((…))` or `$[…]`.
    fn read_arithmetic(&mut self, c: u8, kind: Arithmetic) {
        match (kind, c) {
            (Arithmetic::Bracket, b']') | (Arithmetic::Paren, b')') => self.close(1),
            (Arithmetic::Bracket, b'[') => {
                self.push("[");
                self.open(Kind::Arithmetic(Arithmetic::Bracket), self.i + 1);
            }
            (Arithmetic::Bracket, _) => self.read_common(c),
            (_, b'(') => {
                self.push("(");
                self.open(Kind::Arithmetic(Arithmetic::Paren), self.i + 1);
            }
            (_, b')') => self.end_arithmetic(kind),
            _ => self.read_common(c),
        }
    }

    /// Read the `)` that can be the first one of the `))` of an arithmetic.
    fn end_arithmetic(&mut self, kind: Arithmetic) {
        let is_substitution = kind == Arithmetic::Substitution;
        if let (second, Some(b')')) = self.peek(1) {
            if is_substitution {
                // It is a number, and not a command.
                self.texts[self.top.text].clear();
            } else {
                self.push(")");
            }
            self.i = second;
            return self.close(1);
        }
        // It was a subshell at the start of a substitution or of another subshell. The
        // level goes on after the inner one.
        self.copy(1);
        self.found.insert(self.top.opener);
        let group = if is_substitution {
            Group::Substitution
        } else {
            Group::Subshell
        };
        self.top.kind = Kind::Command(Commands::new(group, self.family()));
        self.top.as_in_string = false;
    }

    /// Read a character of a `${…}`.
    fn read_parameter(&mut self, c: u8, part: Part) {
        let next = match (part, c) {
            (_, b'}') => return self.close(1),
            (Part::Start, b'(') => Part::Flags,
            (Part::Flags, b')') => Part::Start,
            (Part::Start, _) => Part::Name,
            (Part::Name, b'[') => Part::Subscript(1),
            (Part::Subscript(open), b'[') => Part::Subscript(open + 1),
            (Part::Subscript(1), b']') => Part::Name,
            (Part::Subscript(open), b']') => Part::Subscript(open - 1),
            (Part::Name, b'#' | b'%' | b'^' | b',') => Part::Pattern,
            (Part::Name, b'/') => {
                // The second `/` of `//` is a part of the operator.
                if let (second, Some(b'/')) = self.peek(1) {
                    self.copy(1);
                    self.i = second;
                }
                Part::Replaced
            }
            (Part::Name, b':' | b'-' | b'=' | b'+' | b'?' | b'@') => Part::Word,
            (Part::Replaced, b'/') => Part::Word,
            _ => part,
        };
        self.top.kind = Kind::Parameter(next);
        match c {
            b'\'' => self.read_quote(),
            b'<' | b'>' if !self.top.as_in_string => match self.peek(1) {
                (paren, Some(b'(')) => self.open_command_substitution(paren + 1),
                _ => self.copy(1),
            },
            _ => self.read_common(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::texts;
    use crate::command_match::linear_time::assert_linear;

    fn bodies(command: &str) -> Vec<String> {
        texts(command).bodies
    }

    #[test]
    fn a_line_keeps_the_command_after_a_substitution() {
        let cases: &[(&str, &[&str])] = &[
            ("echo a", &[]),
            ("X=$(a) b", &["X=_ b"]),
            ("X=`cat <<'E'\nx\nE` b", &["X=_ b"]),
            ("X=$(cat <<'E'\nit's\nE\n) b", &["X=_ b"]),
            ("X=\"$(cat <<E\n\"\nE\n)\"; b", &["X=\"_\"; b"]),
            // The `)` of the pattern does not end the substitution.
            ("X=$(case a in a) echo f;; esac; echo g) b", &["X=_ b"]),
            // The text of a here-document is not a command.
            ("cat <<E\n$(a)\nE\nb", &["cat <<E\nb"]),
        ];
        for (line, want) in cases {
            assert_eq!(texts(line).lines, *want, "line: {line:?}");
        }
    }

    #[test]
    fn each_substitution_gives_its_text() {
        let cases: &[(&str, &[&str])] = &[
            ("echo $(a b)", &["a b"]),
            ("X=$(a)", &["a"]),
            ("X=`a`", &["a"]),
            ("echo \"$(a)\" \"`b`\"", &["a", "b"]),
            ("echo \"$(a $(b) c)\"", &["a _ c", "b"]),
            ("echo `a \\`b\\` c`", &["a _ c", "b"]),
            ("echo \"`a \\\"$(b)\\\"`\"", &["a \"_\"", "b"]),
            ("cat <(a) >(b)", &["a", "b"]),
            (
                "echo ${x:-$(a)} \"${x:-$(b)}\" ${x:->(c)}",
                &["a", "b", "c"],
            ),
            ("echo $((1+$(a))) $[1+$(b)]", &["a", "b"]),
            ("echo $(( '$(a)' ))", &["a"]),
            ("echo \"${x:-'$(a)'}\"", &["a"]),
            ("echo \"${x/a/'$(b)'}\"", &["b"]),
            ("echo a#$(b)", &["b"]),
            ("echo $(a)#$(b)", &["a", "b"]),
            ("echo $'a\\'b' $(c)", &["c"]),
            ("echo \"$'a\\'\" $(b)", &["b"]),
            ("echo $\\\n(a)", &["a"]),
            ("echo `echo \\\\` $(a)", &["echo \\", "a"]),
            ("X=$(echo ${x%)}; a)", &["echo ${x%)}; a"]),
            (
                "X=$(case a in a) b;; esac; c)",
                &["case a in a) b;; esac; c"],
            ),
            (
                "X=$(case a in (a|b) b;; esac; c)",
                &["case a in (a|b) b;; esac; c"],
            ),
            (
                "X=$(for f in a; do case $f in a) b;; esac; done)",
                &["for f in a; do case $f in a) b;; esac; done"],
            ),
            ("X=$(echo case in; a) b", &["echo case in; a"]),
            (
                "X=$(for case in 1; do a; done) b",
                &["for case in 1; do a; done"],
            ),
            ("X=$(\n# a) b\nc\n)", &["\n\nc\n"]),
            ("echo $(rm ${x", &["rm ${x"]),
            ("echo \"é$(a ü)ö\"", &["a ü"]),
            ("echo $(<f)", &["<f"]),
        ];
        for (line, want) in cases {
            assert_eq!(bodies(line), *want, "line: {line:?}");
        }
    }

    #[test]
    fn text_that_no_shell_runs_gives_nothing() {
        for line in [
            "echo '$(a)' '`a`'",
            "echo \\$(a)",
            "echo \"\\$(a)\" \"\\`a\\`\"",
            "echo $((a + b))",
            "echo a # $(a)",
            ": a;# `a`",
            "echo \"<(a)\"",
            "echo ${x:-'$(a)'}",
            "echo \"${x#'$(a)'}\"",
            "echo \"${x/'$(a)'/b}\"",
            "echo \"${x^'$(a)'}\" \"${x^^'$(a)'}\"",
            "echo \"${x,'$(a)'}\" \"${x,,'$(a)'}\"",
            "(:) #$(a)",
            "((a<(b)))",
            "echo $(",
            "echo $()",
            "echo ``",
            "echo \\",
            "",
        ] {
            assert_eq!(bodies(line), [""; 0], "line: {line:?}");
        }
    }

    /// A shell runs `a` in each line. A wrong reading of the text before it hides it, or
    /// ends the body around it too early.
    #[test]
    fn the_text_before_a_substitution_does_not_hide_it() {
        let cases: &[(&str, &[&str])] = &[
            ("[[ x =~ (#|b) ]] && echo $(a)", &["a"]),
            ("[[ x =~ ^( #|b) ]] && echo $(a)", &["a"]),
            ("echo @(b|#c) $(a)", &["a"]),
            ("x=(b #c)\n); echo $(a)", &["a"]),
            ("x=(b)#c $(a)", &["a"]),
            ("echo $(( 1 # $(a)\n))", &["a"]),
            ("echo $((16#ff + (1))) $(a)", &["a"]),
            ("echo \"${x:-'\\'$(a)}\"", &["a"]),
            ("echo \"${x:-$'$(a)'}\"", &["a"]),
            ("echo \"${x[1%2]:-'$(a)'}\"", &["a"]),
            ("echo \"${(%):-'$(a)'}\"", &["a"]),
            ("echo `echo '\\`b\\`'` $(a)", &["echo '`b`'", "a"]),
            ("echo $(a", &["a"]),
            (
                "$(coproc N case b in b) :;; esac; a)",
                &["coproc N case b in b) :;; esac; a"],
            ),
            (
                "X=$(coproc N while case a in a) false;; esac; do :; done; touch c)",
                &["coproc N while case a in a) false;; esac; do :; done; touch c"],
            ),
            (
                "$(coproc N for b in c; do case b in b) :;; esac; done; a)",
                &["coproc N for b in c; do case b in b) :;; esac; done; a"],
            ),
            (
                "$(f() case b in b) :;; esac; a)",
                &["f() case b in b) :;; esac; a"],
            ),
            (
                "$(f ( ) (case b in @(b|c)) :;& d) :;; esac); a)",
                &["f ( ) (case b in @(b|c)) :;& d) :;; esac); a"],
            ),
            (
                "$(case b\nin # c)\n b|c) case d in d) :;; esac;; (esac) :;; esac 2>&1; a)",
                &["case b\nin \n b|c) case d in d) :;; esac;; (esac) :;; esac 2>&1; a"],
            ),
            (
                "$(ca\\\nse b in b) :;; esac; a)",
                &["case b in b) :;; esac; a"],
            ),
            (
                "$(for ((i=0;i<2;i++)) do a; done)",
                &["for ((i=0;i<2;i++)) do a; done"],
            ),
        ];
        for (line, want) in cases {
            assert_eq!(bodies(line), *want, "line: {line:?}");
        }
    }

    /// The first `$` of `$$` takes the second one, so `$$'` opens no `$'`.
    #[test]
    fn a_process_id_is_one_parameter() {
        let cases: &[(&str, &[&str])] = &[
            (r"echo $$'\' $(a)", &["a"]),
            ("echo \"$$(a)\"", &[]),
            ("echo $$(a)", &[]),
            ("echo $$$(a)", &["a"]),
            ("echo \"$$'$(a)'\"", &["a"]),
        ];
        for (line, want) in cases {
            assert_eq!(bodies(line), *want, "line: {line:?}");
        }
    }

    /// In a `[[ … ]]`, a `|` and a `(` can be a part of a regex or of a condition.
    #[test]
    fn a_test_starts_no_command_and_few_comments() {
        let cases: &[(&str, &[&str])] = &[
            ("[[ x =~ x|#b ]] && echo $(a)", &["a"]),
            ("[[ x =~ ^(a|b)|#b ]] ; echo $(a)", &["a"]),
            ("[[ x =~ a=(#|b) ]]; echo $(a)", &["a"]),
            ("[[ x =~ ()#$(a) ]]", &["a"]),
            ("[[ x =~ ]](#|b) ]]; echo $(a)", &["a"]),
            ("[[ x =~ |#b ]]; echo $(a)", &["a"]),
            ("[[ x == ( #|x) ]]; echo $(a)", &["a"]),
            ("[[(x) ]]; echo $(a)", &["a"]),
            ("[[ x && # it's $(b)\n x ]]; echo $(a)", &["a"]),
            ("[[ x ||# it's $(b)\n x ]]; echo $(a)", &["a"]),
            ("[[ ( x && # it's $(b)\n x ) ]]; echo $(a)", &["a"]),
            ("[[ (x)# it's $(b)\n ]]; echo $(a)", &["a"]),
            ("[[ x\n# it's $(b)\n]]; echo $(a)", &["a"]),
            ("[[ x ]] # $(b)", &[]),
            ("[[ x =~ x&&#it's $(b)\n x ]]; echo $(a)", &["a"]),
            ("[[ x == x&&#it's $(b)\n x ]]; echo $(a)", &["a"]),
            ("[[ x == x||#it's $(b)\n x ]]; echo $(a)", &["a"]),
            (
                "X=$([[ -n = ]] && case a in a) :;; esac; touch c)",
                &["[[ -n = ]] && case a in a) :;; esac; touch c"],
            ),
            (
                "X=$([[ = == = ]] && case a in a) :;; esac; touch c)",
                &["[[ = == = ]] && case a in a) :;; esac; touch c"],
            ),
            (
                "X=$([[ -n =~ ]] && case a in a) :;; esac; touch c)",
                &["[[ -n =~ ]] && case a in a) :;; esac; touch c"],
            ),
            ("[[ x == = ]] # $(b)", &[]),
            (
                "X=$(echo ]] case x in y) ; touch c",
                &["echo ]] case x in y"],
            ),
        ];
        for (line, want) in cases {
            assert_eq!(bodies(line), *want, "line: {line:?}");
        }
    }

    /// No comment starts in the `[…]` of an assignment.
    #[test]
    fn a_subscript_starts_no_comment() {
        let cases: &[(&str, &[&str])] = &[
            ("declare -A a; a[x #y]=$(a)", &["a"]),
            ("a[1 # $(a)]=x", &["a"]),
            ("a=([x #y]=$(a))", &["a"]),
            ("b=1 a[1 # $(a)]=x", &["a"]),
            (">f a[1 # $(a)]=x", &["a"]),
            ("2>/dev/null a[x #y]=$(a)", &["a"]),
            ("{fd}>/dev/null a[x #y]=$(a)", &["a"]),
            ("a[1;# $(a)]=x", &["a"]),
            ("a[1|# $(a)]=x", &["a"]),
            ("a[x=(1 # 2)$(a)]=x", &["a"]),
            ("a[(x=(1 # 2)$(a))]=x", &["a"]),
            ("a[$x[1] #y]=1 b[z #w]=$(a)", &["a"]),
            ("a[x]=1 # $(b)", &[]),
            ("a[x #y]=1 # $(b)", &[]),
            ("echo a[1 # $(b)]=x", &[]),
            // A `[` without its `]` has an effect only up to the end of the line.
            ("a[ x\n# it's $(b)\necho $(a)", &["a"]),
            ("echo $(a[ x) $(b)", &["a[ x", "b"]),
            ("[ x # it's $(b)\n ]; echo $(a)", &["a"]),
        ];
        for (line, want) in cases {
            assert_eq!(bodies(line), *want, "line: {line:?}");
        }
    }

    /// A subscript is a number, so a shell expands the text in its single quotes.
    #[test]
    fn a_quoted_subscript_is_read() {
        let cases: &[(&str, &[&str])] = &[
            ("a['$(a)']=x", &["a"]),
            ("a=(['$(a)']=x)", &["a"]),
            ("a[1+$'$(a)']=x", &["a"]),
            ("a[('$(a)')]=x", &["a"]),
            ("a=([('$(a)')]=x)", &["a"]),
            ("a[((1)+'$(a)')]=x", &["a"]),
            ("a[(1)]=('$(b)')", &[]),
            // An opener in the quotes has no effect after them.
            ("a['$(#']=$(a)", &["a"]),
            ("a['`']=$(a)", &["a"]),
            ("a=(['$(#']=$(a))", &["a"]),
            ("a=(['`']=$(a))", &["a"]),
            ("a[('$(#')]=$(a)", &["a"]),
            ("a[('`')]=$(a)", &["a"]),
            ("a=([('$(#')]=$(a))", &["a"]),
            ("a['${']=$(a)", &["a"]),
            ("a['$((']=$(a)", &["(", "a"]),
            (r"a[$'\'$(#']=$(a)", &["a"]),
            ("a['\"$(a)\"']='$(b)'", &["a"]),
            ("a['<(b)']=x", &[]),
            ("echo ${a['$(a)']}", &["a"]),
            ("a[x #' b]$(a) && $']=", &["a"]),
            ("a['x']='$(b)'", &[]),
            ("echo ${a['x']:-'$(b)'}", &[]),
            ("echo a['$(b)']=x", &[]),
            (r"a[\$(b)]=x", &[]),
        ];
        for (line, want) in cases {
            assert_eq!(bodies(line), *want, "line: {line:?}");
        }
    }

    /// A `((` or `$((` that does not end in `))` is a subshell.
    #[test]
    fn an_arithmetic_without_its_end_is_a_text() {
        let cases: &[(&str, &[&str])] = &[
            ("echo $((a); b) $(c)", &["(a); b", "c"]),
            ("echo $((a) )", &["(a) "]),
            ("echo $((a", &["(a"]),
            ("((a); echo '$(b)') # $(c)", &[]),
        ];
        for (line, want) in cases {
            assert_eq!(bodies(line), *want, "line: {line:?}");
        }
    }

    #[test]
    fn a_here_document_is_read_only_without_a_quoted_delimiter() {
        let cases: &[(&str, &[&str])] = &[
            ("cat <<E\nit's $(a) `b`\nE\nc $(d)", &["a", "b", "d"]),
            ("cat <<E\n${x:-'$(a)'} \\$(b) \\`c\\`\nE", &["a"]),
            ("cat <<'E'\n$(a) it's\nE\nc $(d)", &["d"]),
            ("cat <<'E'\r\n$(a)\r\nE\r\nc $(d)", &["d"]),
            ("cat <<\\E\n$(a)\nE", &[]),
            ("cat <<\"E F\"\n$(a)\nE F", &[]),
            ("cat <<E''\n$(a)\nE", &[]),
            ("cat <<$'E'\n$(a)\nE", &[]),
            // The delimiter is one byte that is not UTF-8. No line has it.
            ("cat <<$'\\xff'\n\u{fffd}\nb $(c)", &[]),
            ("cat <<-'E'\n\t$(a)\n\tE\nb $(c)", &["c"]),
            ("cat <<'A' <<B\n$(a)\nA\n$(b)\nB", &["b"]),
            ("cat <<'E' $(a)\n$(b)\nE", &["a"]),
            ("cat <<'E' \"x\n$(a)\"\n$(b)\nE", &["a"]),
            ("(cat <<'E')\n$(a)\nE", &[]),
            ("cat <<'E'\n$(a)", &[]),
            ("cat <<'E'\nfoo \\\nE\necho $(a)", &["a"]),
            ("cat <<<'$(a)' <<<$(b)", &["b"]),
            ("echo $((1<<2))\necho '$(a)'", &[]),
            ("for ((i=1;i<9;i=i<<1)); do :; done\necho '$(a)'", &[]),
            ("echo $[1<<2]\necho '$(a)'", &[]),
            ("X=\"$(cat <<'E'\nrm )\nE\n)\"; $(a)", &["cat <<'E'\n", "a"]),
        ];
        for (line, want) in cases {
            assert_eq!(bodies(line), *want, "line: {line:?}");
        }
    }

    /// The shells read these lines differently. Each body that one of them runs is there.
    #[test]
    fn each_shell_family_has_its_own_scan() {
        for (line, want) in [
            ("X=\"$(cat <<'EOF'\nfix\nEOF)\"; Y=\"$(a)\"", "a"), // bash
            ("echo $(cat <<'EOF'\nEOFx) $(a)\nEOF\n)", "a"),     // bash
            ("echo \"${x:-'}\"'$(a)}\"", "a"),                   // bash
            ("echo \"${x:-it's}\" $(a)", "a"),                   // zsh, dash
            ("echo $'a\\' $(a)", "a"),                           // dash
            ("echo $(cat <<'E')\n$(a)\nE\n", "a"),               // zsh, dash
        ] {
            assert!(bodies(line).iter().any(|b| b == want), "line: {line:?}");
        }
    }

    #[test]
    fn an_arithmetic_opener_can_be_a_subshell() {
        for (line, want) in [
            ("echo $((a); echo 1)", "(a); echo 1"),
            ("echo $((a) )", "(a) "),
            ("echo $((cat <(a)); echo 1)", "a"),
            ("((cat <(a)); echo 1)", "a"),
            ("echo `echo $((cat <(a)); b)`", "a"),
        ] {
            assert!(bodies(line).iter().any(|b| b == want), "line: {line:?}");
        }
    }

    /// The text of a here-document starts at a newline, and ends at its delimiter.
    #[test]
    fn a_here_document_does_not_hide_the_text_after_it() {
        let cases: &[(&str, &[&str])] = &[
            ("cat <<EF\nit's\nE\\\nF\necho $(a)", &["a"]),
            ("cat << 'E'\nit's\nE\necho $(a)", &["a"]),
            ("cat <<'E' # it's\nit's\nE\necho $(a)", &["a"]),
            ("2>f <<'E' cat\nit's\nE\necho $(a)", &["a"]),
            ("cat <<'E' $(b\nc)\nit's\nE\necho $(a)", &["b\nc", "a"]),
            ("cat <<E\n$(b '\nE\necho $(a)", &["b '\n", "a"]),
            ("cat <<E\n`b '\nE\necho $(a)", &["b '\n", "a"]),
            ("cat <<E\n${x:-\nE\necho $(a)", &["a"]),
            ("cat <<E\n\"\nE\necho '$(a)'", &[]),
            ("cat <<A <<'B'\n$(a)\nA\n$(b)\nB\n$(c)", &["a", "c"]),
            ("cat <<E\n$(cat <<'F'\nit's\nF\na)\nE", &["cat <<'F'\na"]),
            ("a[1<<2]=x\necho '$(b)' $(a)", &["a"]),
            ("[[ a << b ]]\necho '$(b)' $(a)", &["a"]),
        ];
        for (line, want) in cases {
            let found = bodies(line);
            for body in *want {
                assert!(found.iter().any(|b| b == body), "{line:?}: {found:?}");
            }
            if want.is_empty() {
                assert_eq!(found, [""; 0], "line: {line:?}");
            }
        }
    }

    /// The text of each here-document starts at the next newline of the same
    /// substitution, also in a subshell or an array that opens after it.
    #[test]
    fn a_here_document_starts_in_a_later_group() {
        let cases: &[(&str, &[&str])] = &[
            ("cat <<'E' | (\nit's\nE\ncat); echo $(a)", &["a"]),
            ("cat <<'E' > f && (\nit's\nE\ncat); echo $(a)", &["a"]),
            ("if cat <<'E'; then (\nit's\nE\n:); fi; echo $(a)", &["a"]),
            ("cat <<'E' && x=(\nit's\nE\nb); echo $(a)", &["a"]),
            ("cat <<'E' | (\nplain\nE\ncat)\necho $(a)", &["a"]),
            ("cat <<'E' | (\nuse $(b) and `d`\nE\ncat)", &[]),
            ("(cat <<'E' | (\nit's\nE\ncat)); echo $(a)", &["a"]),
            (
                "X=$(cat <<'E' | (\nit's\nE\nb)); echo $(a)",
                &["cat <<'E' | (\nb)", "a"],
            ),
            ("cat <<'E' && f() (\nit's\nE\n:); echo $(a)", &["a"]),
            ("cat <<'E' && [[ ( b &&\nit's\nE\nb ) ]]; echo $(a)", &["a"]),
            // A newline in these does not start it.
            (
                "cat <<'E' $(b\nc) | (\nit's\nE\n); echo $(a)",
                &["b\nc", "a"],
            ),
            ("cat <<'E' && [[ x =~ (b|\n$(a)) ]]\n$(b)\nE", &["a"]),
            ("cat <<'E' && ((1+\n$(a)))\n$(b)\nE", &["a"]),
        ];
        for (line, want) in cases {
            assert_eq!(bodies(line), *want, "line: {line:?}");
        }
    }

    /// The delimiter is the word after the shell removed its quotes.
    #[test]
    fn a_here_document_ends_at_each_form_of_its_delimiter() {
        for line in [
            "cat <<$'\\x45'\nit's\nE\necho $(a)",
            "cat <<$'\\105'\nit's\nE\necho $(a)",
            "cat <<$'E\\t'\nit's\nE\t\necho $(a)",
            "cat <<$'\\u0045'\nit's\nE\necho $(a)",
            "cat <<$'\\U00000045'\nit's\nE\necho $(a)",
            "cat <<$'\\x450'\nit's\nE0\necho $(a)",
            "cat <<$'\\xc3\\xa9'\nit's\né\necho $(a)",
            "cat <<$'\\xc3'$'\\xa9'\nit's\né\necho $(a)",
            "cat <<$'\\q'\nit's\n\\q\necho $(a)",
            "cat <<$'\\q'\nit's\nq\necho $(a)",
            "cat <<-'\tE'\nit's\n\tE\necho $(a)",
            "cat <<-'\tE'\nit's\nE\necho $(a)",
            "cat <<E # \\\nE\necho $(a)",
            "X=$(cat <<E #\\\nE $(a)\n)",
            // bash goes on in the `é`. The rest of it starts a word, so the `#` is no comment.
            "X=$(cat <<$'\\xc3'\né# $(a))",
            "X=$(cat <<$'\\xc3'\né#$(a))",
        ] {
            let found = bodies(line);
            assert!(found.iter().any(|b| b == "a"), "{line:?}: {found:?}");
        }
        // The `\` at the end of a comment does not hide the newline.
        assert_eq!(bodies("cat <<E # \\\nE\necho '$(a)'"), [""; 0]);
    }

    /// The delimiter is the first byte of the `é`, so its end is in a character.
    #[test]
    fn a_delimiter_with_a_part_of_a_character_does_not_panic() {
        for word in ["$'\\xc3'", "-$'\\xc3'", "$'E\\xc3'"] {
            for text in ["é)", "é $(a) )", "\té)", "Eé) $(a)", "é", "Eé"] {
                for line in [
                    format!("X=$(cat <<{word}\n{text}\n); $(b)"),
                    format!("X=\"$(cat <<{word}\n{text}"),
                    format!("X=`cat <<{word}\n{text}\n`"),
                    format!("$(cat <<{word} # \\\n{text}\n) $(b)"),
                ] {
                    bodies(&line);
                }
            }
        }
    }

    /// Rules of one family, each one seen in the real shell.
    #[test]
    fn a_rule_of_one_family_hides_nothing_in_it() {
        for (line, want) in [
            // zsh
            (
                "X=$(case ac in (a|b)c) :;; esac; touch c)",
                "case ac in (a|b)c) :;; esac; touch c",
            ),
            (
                "X=$(case a in (a) | b) :;; esac; touch c)",
                "case a in (a) | b) :;; esac; touch c",
            ),
            (
                "X=$(case a in (a)c) :;; (b)d) :;; esac; touch c)",
                "case a in (a)c) :;; (b)d) :;; esac; touch c",
            ),
            (
                "X=$(if (true) >/dev/null then case a in a) :;; esac; fi; touch c)",
                "if (true) >/dev/null then case a in a) :;; esac; fi; touch c",
            ),
            ("[[ x =~ x||#it's\n x ]]; echo $(touch c)", "touch c"),
            ("[[ x -eq (#1) ]]; echo $(touch c)", "touch c"),
            // bash and zsh. In dash, the `then` is an argument of `[[`.
            (
                "$(if [[ b ]] then case b in b) :;; esac; fi; a)",
                "if [[ b ]] then case b in b) :;; esac; fi; a",
            ),
            (r"echo $$'a\'b' $(touch c)", "touch c"),
            // bash and dash
            (
                "X=$(case a in (a)true;; esac; touch c)",
                "case a in (a)true;; esac; touch c",
            ),
            (
                "[[ x =~ x||#it's\n x ]]; echo $'a\\'' $(touch c)",
                "touch c",
            ),
            // The two rules of the rows above must stay off in bash.
            ("cat <<E\n`echo \\\"'\"'$(touch c)`\nE", "touch c"),
            ("[[ x =~ x||#y ]]; echo $(touch c)", "touch c"),
            // bash
            ("a['${a[')(#]=$(touch c)", "touch c"),
            ("cat <<$\"E\"\nit's\nE\necho $(touch c)", "touch c"),
            ("X=$(cat <<-'E'\n\tit's\n\tE); echo $(touch c)", "touch c"),
            (
                "X=$( (cat <<'E'\nit's\nE); touch c)",
                " (cat <<'E'\n); touch c",
            ),
            (
                "X=$(cat <<'E' <<'F'\nx\nE) $(touch c)\nit's\nF\n)",
                "touch c",
            ),
            ("X=\"$(cat <<'E')\n\"$(b)\nE\n$(touch c)\"", "touch c"),
            ("echo $(cat <<'E')\nit's\nE $(touch c)", "touch c"),
            // dash
            ("a[x # it's\necho '$(#' $(touch c)", "touch c"),
            ("[[ x # it's\necho $(touch c)", "touch c"),
            ("cat <<E\n$(echo '\nE\n')$(touch c)\nE", "touch c"),
            ("cat <<$'E'\nit's\n$E\necho $(touch c)", "touch c"),
            ("cat <<'E' | ((\nit's\nE\ncat))\necho $(touch c)", "touch c"),
            ("cat <<E\n`echo \\\"'$(touch c)'\\\"`\nE", "touch c"),
        ] {
            let found = bodies(line);
            assert!(found.iter().any(|b| b == want), "{line:?}: {found:?}");
        }
    }

    /// Each part of a line can be at the end or before a character of more than one
    /// byte. The scan must not cut in a character. Four parts are only for the forms
    /// that cut the text, because all groups of four need too much time.
    #[test]
    fn no_short_line_panics() {
        let parts = [
            "$(",
            "$((",
            "((",
            "(",
            ")",
            "`",
            "\"",
            "'",
            "$'",
            "${",
            "}",
            "$[",
            "]",
            "\\",
            "\\\n",
            "\n",
            "#",
            "/",
            "<<E\n",
            "<<'E'",
            "\nE",
            "<",
            ">",
            "&",
            ";",
            "|",
            "é",
            "case x in ",
            "esac",
            " ",
        ];
        for a in parts {
            for b in parts {
                for c in parts {
                    bodies(&[a, b, c].concat());
                    bodies(&["`", a, b, c].concat());
                }
            }
        }
        let cutters = ["\\", "\\\n", "$'", "`", "é", "<<E"];
        for a in cutters {
            for b in cutters {
                for c in cutters {
                    for d in cutters {
                        bodies(&[a, b, c, d].concat());
                        bodies(&["`", a, b, c, d].concat());
                    }
                }
            }
        }
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        for opener in ["$(", "\"$(", "${x:-", "$((", "(", "\"${x:-", "<("] {
            bodies(&opener.repeat(100_000));
        }
    }

    #[test]
    fn the_work_is_linear() {
        let lines = |n: usize| {
            let mut lines: Vec<String> = [
                "$(",
                "`",
                "\"$(",
                "${x:-",
                "$((",
                "$(a) ",
                "`a` ",
                "case x in x) ",
                "((",
                "$'\\'",
                "# $(\n",
                "[[ x =~ (a|",
                "a[x ",
                "a['$(#']=x ",
                "a=([x ",
                "$$",
                "<<E ",
                "cat <<'E'\nE\n",
                "$((a) ) ",
                "((a) ) ",
                "$(cat <<'E'\nx\nE)",
                "$(cat <<E\n",
                "$(cat <<E)\"",
                "cat <<E\n$(a\nE\n",
            ]
            .iter()
            .map(|part| part.repeat(n))
            .collect();
            lines.push("$(".repeat(n) + &")".repeat(n));
            lines.push("$(a) ".to_owned() + &" ".repeat(n) + &")".repeat(n));
            lines.push("cat <<E\n".to_owned() + &"$(a) \n".repeat(n));
            // Each here-document has its own delimiter, and a line that starts with it.
            let nested = |i: usize| format!("$(cat <<E{i}\n");
            let ends = |i: usize| format!("E{i}x)\n");
            lines.push((0..n).map(nested).chain((0..n).rev().map(ends)).collect());
            lines.push("( ".repeat(n) + "cat " + &"<<E ".repeat(n) + &")".repeat(n));
            // Each here-document starts after a `\\` and a newline that does not hide it.
            lines.push("cat <<E #\\\nE\n".repeat(n));
            // Each here-document ends in a line that goes on.
            lines.push("$(cat ".to_owned() + &"<<E ".repeat(n) + &"\nE)".repeat(n));
            // Ten levels of backticks. Each level doubles the `\` and adds one.
            let mut line = "a $(b) ".repeat(n);
            for level in 0..10 {
                let quote = "\\".repeat((1 << level) - 1) + "`";
                line = quote.clone() + &line + &quote;
            }
            lines.push(line);
            // Without an opener, a line has no scan.
            lines.iter().map(|line| format!("$(a);{line}")).collect()
        };
        assert_linear(1 << 14, lines, bodies);
    }
}
