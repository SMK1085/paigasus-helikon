//! The text of each substitution of a line, for the deny rules and the guards.
//!
//! A shell runs `$(…)`, `` `…` ``, `<(…)` and `>(…)` also in an argument, in an
//! assignment and in double quotes. The matcher reads each text of this module as
//! one more command.
//!
//! The scan reads the line once, from left to right, with a stack of open levels.
//! A character goes only into the text of the innermost open substitution, and a
//! closed substitution is a `_` in the text around it. So the texts together are not
//! longer than the line. Only the text in backticks is scanned again. Backticks in
//! backticks need two times the `\` at each level, so there are few such levels.
//!
//! This is not a full shell parser. Where the end of a substitution is not found,
//! its text goes to the end of the line.
#![allow(dead_code)] // The matcher does not call `bodies` yet.

use std::collections::HashSet;

use super::command_position::KEYWORDS;

/// Words that end a compound command. A keyword such as `then` can follow them
/// directly.
const CLOSING_WORDS: &[&str] = &["}", "]]", "fi", "done", "esac"];

/// The text of each substitution of `command` that a shell runs, the outer one
/// before the ones in it. Equal texts are there once.
pub(super) fn bodies(command: &str) -> Vec<String> {
    if !has_opener(command) {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let texts = scan(command, Kind::line()).into_iter().skip(1);
    texts
        .filter(|text| !text.trim().is_empty() && seen.insert(text.clone()))
        .collect()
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
fn scan(text: &str, kind: Kind) -> Vec<String> {
    let mut scanner = Scanner {
        text,
        bytes: text.as_bytes(),
        i: 0,
        levels: Vec::new(),
        top: Level::new(kind, 0, 0),
        texts: vec![String::new()],
    };
    scanner.run();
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
}

impl Kind {
    /// The kind of a full command line.
    fn line() -> Self {
        Self::Command(Commands::new(Group::Line))
    }
}

/// What opened a level of the kind [`Kind::Command`].
#[derive(Clone, Copy, PartialEq)]
enum Group {
    /// Nothing. It is the line itself.
    Line,
    /// `$(`, `<(` or `>(`.
    Substitution,
    /// A `(` where a command can start.
    Subshell,
    /// The `(` of `x=(…)`. No command starts in it.
    Array,
    /// A `(` around a part of the condition of a `[[ … ]]`.
    Condition,
    /// Each other `(`, as in `@(a|b)` and `[[ $x =~ (#|a) ]]`. No command and no
    /// comment starts in it.
    Pattern,
}

/// The place of the scan in a level of the kind [`Kind::Command`].
struct Commands {
    group: Group,
    /// `i` is in a word. When it is false, a word or a comment can start.
    in_word: bool,
    /// What the next word can be.
    next: Next,
    /// The number of open `case` commands.
    cases: usize,
    /// The number of open `[` in the subscript of an assignment, as in `a[x #y]=1`.
    /// No comment starts in it. A `[` without its `]` has no effect after the line.
    brackets: usize,
    /// The level is a [`Group::Pattern`] in such a subscript.
    in_subscript: bool,
}

/// What the next word can be.
#[derive(Clone, Copy, PartialEq)]
enum Next {
    /// A command or a keyword.
    Command,
    /// The same, or an option of `time`.
    AfterTime,
    /// The same, or a name before a compound command.
    AfterCoproc,
    /// The name after `for` or `select`, or the `((` of a loop.
    LoopName,
    /// The name after `function`.
    FunctionName,
    /// A keyword or a `(` after a name, or another word.
    AfterName,
    /// The target of a redirect before the command.
    Target,
    /// A command or an assignment after an assignment or a redirect. It is not a
    /// keyword.
    AfterAssignment,
    /// In a `[[ … ]]`.
    Test,
    /// In a `[[ … ]]`, the word after `==`, `!=` or `=`. A `(` is a part of it.
    TestPattern,
    /// In a `[[ … ]]`, the word after `=~`. A `(` and a `|` are parts of it.
    TestRegex,
    /// The word between `case` and `in`.
    CaseSubject,
    /// The `in` of a `case`.
    CaseIn,
    /// A pattern of a `case`, or `esac`.
    Pattern,
    /// The rest of a pattern. The next `)` ends it.
    PatternRest,
    /// An argument.
    Argument,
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
            text,
            as_in_string,
        }
    }
}

impl Commands {
    fn new(group: Group) -> Self {
        let mut commands = Self {
            group,
            in_word: false,
            next: Next::Argument,
            cases: 0,
            brackets: 0,
            in_subscript: false,
        };
        commands.start_command();
        commands
    }

    /// A command can start at the next character.
    fn start_command(&mut self) {
        self.in_word = false;
        self.next = match self.group {
            Group::Array | Group::Pattern => Next::Argument,
            Group::Condition => Next::Test,
            Group::Line | Group::Substitution | Group::Subshell => Next::Command,
        };
    }

    fn is_in_pattern(&self) -> bool {
        matches!(self.next, Next::Pattern | Next::PatternRest)
    }

    fn is_in_test(&self) -> bool {
        matches!(self.next, Next::Test | Next::TestPattern | Next::TestRegex)
    }

    /// Whether a `(` after a `=` opens an array.
    fn can_open_array(&self) -> bool {
        self.in_word && self.brackets == 0 && self.group != Group::Pattern && !self.is_in_test()
    }

    fn can_start_comment(&self) -> bool {
        !self.in_word && self.brackets == 0 && self.group != Group::Pattern
    }

    /// End the word before a blank.
    fn end_word(&mut self) {
        if self.in_word && self.is_in_test() {
            self.next = Next::Test;
        }
        self.in_word = false;
    }

    /// Whether a `(` here opens a subshell, and not a part of a word.
    fn can_open_subshell(&self) -> bool {
        !self.in_word
            && matches!(
                self.next,
                Next::Command | Next::AfterTime | Next::AfterCoproc | Next::AfterName
            )
    }

    /// What can come after the keyword `word`. `None` when it is not a keyword.
    fn after_keyword(word: &str) -> Option<Next> {
        match word {
            "time" => Some(Next::AfterTime),
            "coproc" => Some(Next::AfterCoproc),
            "for" | "select" => Some(Next::LoopName),
            "function" => Some(Next::FunctionName),
            "case" => Some(Next::CaseSubject),
            "[[" => Some(Next::Test),
            _ => KEYWORDS.contains(&word).then_some(Next::Command),
        }
    }

    /// Read the word that starts here, of which the first ordinary characters are
    /// `run`. With `is_full`, they are the full word. Without it, the word goes on with
    /// a quote or an expansion, so it is not a keyword.
    fn read_word(&mut self, run: &str, is_full: bool) {
        self.in_word = true;
        if self.brackets > 0 && self.next == Next::AfterAssignment {
            return; // It is still the word with the subscript.
        }
        let word = if is_full { run } else { "" };
        let before = self.next;
        self.next = match self.next {
            Next::AfterTime if matches!(word, "-p" | "--") => Next::AfterTime,
            Next::Command | Next::AfterTime | Next::AfterCoproc => {
                match Self::after_keyword(word) {
                    Some(next) => next,
                    None if word == "esac" => self.end_case(),
                    None if CLOSING_WORDS.contains(&word) => Next::Command,
                    None if self.next == Next::AfterCoproc => Next::AfterName,
                    None => after_assignment(run),
                }
            }
            Next::LoopName => Next::AfterName,
            Next::FunctionName => Next::Command,
            Next::AfterName => Self::after_keyword(word).unwrap_or(Next::Argument),
            Next::Target => Next::AfterAssignment,
            Next::AfterAssignment => after_assignment(run),
            Next::CaseSubject => Next::CaseIn,
            Next::CaseIn if word == "in" => {
                self.cases += 1;
                Next::Pattern
            }
            Next::CaseIn => Next::Argument,
            Next::Pattern if word == "esac" => self.end_case(),
            Next::Pattern | Next::PatternRest => Next::PatternRest,
            // `[[ … ]] then` needs no `;`. The word before the `]]` can look like an
            // operator, as in `[[ -n = ]]`.
            Next::Test | Next::TestPattern | Next::TestRegex
                if word == "]]" && self.group != Group::Condition =>
            {
                Next::Command
            }
            Next::Test => match word {
                "=~" => Next::TestRegex,
                "==" | "!=" | "=" => Next::TestPattern,
                _ => Next::Test,
            },
            next @ (Next::TestPattern | Next::TestRegex | Next::Argument) => next,
        };
        // A keyword, `[[` and an operator in it end here. So a `(` directly after one is
        // not a part of the word, as in `if(a)`.
        let is_test_operator = self.is_in_test() && self.next != before;
        let is_before_command = matches!(
            self.next,
            Next::Command | Next::AfterTime | Next::AfterCoproc | Next::Pattern
        );
        self.in_word = !(is_full && (is_before_command || is_test_operator));
    }

    /// Count the brackets of a subscript in `run`. With `is_start`, a word starts with
    /// `run`, and the subscript of an assignment or of an array element can start.
    fn count_brackets(&mut self, run: &str, is_start: bool) {
        let can_open = match self.group {
            Group::Array => run.starts_with('['),
            _ => self.next == Next::AfterAssignment && after_name(run).starts_with('['),
        };
        if self.brackets == 0 && !(is_start && can_open) {
            return;
        }
        for c in run.bytes() {
            match c {
                b'[' => self.brackets += 1,
                b']' if self.brackets == 1 => {
                    self.brackets = 0;
                    return;
                }
                b']' => self.brackets -= 1,
                _ => {}
            }
        }
    }

    fn end_case(&mut self) -> Next {
        self.cases = self.cases.saturating_sub(1);
        Next::Command
    }

    /// Read a `<` or `>`. Its target is not a command.
    fn read_redirect(&mut self) {
        self.in_word = false;
        if matches!(
            self.next,
            Next::Command
                | Next::AfterTime
                | Next::AfterCoproc
                | Next::AfterName
                | Next::AfterAssignment
        ) {
            self.next = Next::Target;
        }
    }
}

/// `word` without the variable name at its start. It is empty when there is no name.
fn after_name(word: &str) -> &str {
    let after = word.trim_start_matches(|c: char| c == '_' || c.is_ascii_alphanumeric());
    if after.len() == word.len() || word.starts_with(|c: char| c.is_ascii_digit()) {
        return "";
    }
    after
}

/// True for `2` and `{name}`, which are a part of a redirect directly before a `<` or
/// `>`.
fn is_descriptor(word: &str) -> bool {
    let name = word.strip_prefix('{');
    name.is_some_and(|name| after_name(name) == "}")
        || (!word.is_empty() && word.bytes().all(|c| c.is_ascii_digit()))
}

/// What can come after the first word of a command, which starts with `run`.
fn after_assignment(run: &str) -> Next {
    if ["=", "+=", "["]
        .iter()
        .any(|part| after_name(run).starts_with(part))
    {
        Next::AfterAssignment
    } else {
        Next::Argument
    }
}

struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    /// The next byte to read. It is always at the start of a character.
    i: usize,
    /// The levels that are open around `top`.
    levels: Vec<Level>,
    top: Level,
    /// The text of the line, and of each substitution in the order of the openers.
    texts: Vec<String>,
}

impl Scanner<'_> {
    fn run(&mut self) {
        loop {
            // A `\` and a newline are nothing. A comment and single quotes, where they
            // are text, are read in one step.
            let (i, c) = peek(self.bytes, self.i);
            self.i = i;
            let Some(c) = c else { return };
            match self.top.kind {
                Kind::Command(_) => self.read_command(c),
                Kind::Arithmetic(kind) => self.read_arithmetic(c, kind),
                Kind::Parameter(part) => self.read_parameter(c, part),
                Kind::String if c == b'"' => self.close(1),
                Kind::PairedQuotes if c == b'\'' => self.close(1),
                // The `'` after a `\` still ends these quotes.
                Kind::PairedQuotes if c == b'\\' && self.peek(1).1 == Some(b'\'') => self.copy(1),
                Kind::PairedQuotes if c == b'"' => self.copy(1),
                Kind::String | Kind::PairedQuotes => self.read_common(c),
            }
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
        self.levels.push(std::mem::replace(&mut self.top, level));
        self.i = start;
    }

    /// Open a level with its own text.
    fn open_substitution(&mut self, kind: Kind, start: usize) {
        self.open(kind, start);
        self.top.text = self.texts.len();
        self.texts.push(String::new());
    }

    /// Close the top level, of which the closer has `length` bytes. A substitution is
    /// a `_` in the text around it.
    fn close(&mut self, length: usize) {
        let Some(outer) = self.levels.pop() else {
            return self.copy(length);
        };
        let inner = std::mem::replace(&mut self.top, outer);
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
            commands.in_word = c == b'|' && commands.next == Next::TestRegex;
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
            let kind = Kind::Command(Commands::new(Group::Substitution));
            return self.open_substitution(kind, second + 1);
        }
        commands.read_redirect();
        self.copy(1);
        // The second character of `>&`, `<&` and `>|` is not an operator.
        if after == Some(b'&') || (c == b'>' && after == Some(b'|')) {
            self.i = second;
            self.copy(1);
        }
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
            return self.copy(1);
        }
        let is_subshell = commands.can_open_subshell();
        if after == Some(b'(')
            && (is_subshell || (!commands.in_word && commands.next == Next::LoopName))
        {
            commands.start_command();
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
        let mut inner = Commands::new(group);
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
        if commands.is_in_pattern() || group == Group::Line {
            commands.start_command();
            return self.copy(1);
        }
        // This is done one time for each level, so the work stays linear.
        let inner = &self.bytes[self.top.start..self.i];
        let is_empty = inner.iter().all(|c| matches!(c, b' ' | b'\t'));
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
        let mut texts = scan(&self.text[start..end], Kind::PairedQuotes);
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
                (inner, Some(b'(')) => {
                    let kind = Kind::Arithmetic(Arithmetic::Substitution);
                    self.open_substitution(kind, inner + 1);
                    self.push("(");
                }
                _ => {
                    let kind = Kind::Command(Commands::new(Group::Substitution));
                    self.open_substitution(kind, after);
                }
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
                self.copy(1);
            }
            Some(b'\'') if self.has_single_quotes() => {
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
        let is_hidden =
            |c: u8| matches!(c, b'`' | b'$' | b'\\') || (c == b'"' && self.top.as_in_string);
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
        self.texts.extend(scan(&body, Kind::line()));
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
        self.top.kind = Kind::Command(Commands::new(if is_substitution {
            Group::Substitution
        } else {
            Group::Subshell
        }));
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
                (paren, Some(b'(')) => {
                    let kind = Kind::Command(Commands::new(Group::Substitution));
                    self.open_substitution(kind, paren + 1);
                }
                _ => self.copy(1),
            },
            _ => self.read_common(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::bodies;
    use crate::command_match::linear_time::assert_linear;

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
                "$(if [[ b ]] then case b in b) :;; esac; fi; a)",
                &["if [[ b ]] then case b in b) :;; esac; fi; a"],
            ),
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

    /// Each part of a line can be at the end or before a character of more than one
    /// byte. The scan must not cut in a character.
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
                    for d in parts {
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
            ]
            .iter()
            .map(|part| part.repeat(n))
            .collect();
            lines.push("$(".repeat(n) + &")".repeat(n));
            lines.push("$(a) ".to_owned() + &" ".repeat(n) + &")".repeat(n));
            lines
        };
        assert_linear(1 << 14, lines, bodies);
    }
}
