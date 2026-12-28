//! The place of the scan in the commands of a text.

use super::super::command_position::KEYWORDS;
use super::family::Family;

/// Words that end a compound command. A keyword such as `then` can follow them
/// directly.
const CLOSING_WORDS: &[&str] = &["}", "]]", "fi", "done", "esac"];

/// What opened a level of the kind `Kind::Command`.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Group {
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

/// The place of the scan in a level of the kind `Kind::Command`.
pub(super) struct Commands {
    pub(super) family: Family,
    pub(super) group: Group,
    /// `i` is in a word. When it is false, a word or a comment can start.
    pub(super) in_word: bool,
    /// What the next word can be.
    pub(super) next: Next,
    /// The number of open `case` commands.
    pub(super) cases: usize,
    /// The number of open `[` in the subscript of an assignment, as in `a[x #y]=1`.
    /// No comment starts in it. A `[` without its `]` has no effect after the line.
    pub(super) brackets: usize,
    /// The level is a [`Group::Pattern`] in such a subscript.
    pub(super) in_subscript: bool,
    /// The pattern of a `case` started with its own `(`, which is still open.
    pub(super) has_open_pattern: bool,
}

/// What the next word can be.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Next {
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

impl Commands {
    pub(super) fn new(group: Group, family: Family) -> Self {
        let mut commands = Self {
            family,
            group,
            in_word: false,
            next: Next::Argument,
            cases: 0,
            brackets: 0,
            in_subscript: false,
            has_open_pattern: false,
        };
        commands.start_command();
        commands
    }

    /// A command can start at the next character.
    pub(super) fn start_command(&mut self) {
        self.in_word = false;
        self.next = match self.group {
            Group::Array | Group::Pattern => Next::Argument,
            Group::Condition => Next::Test,
            Group::Line | Group::Substitution | Group::Subshell => Next::Command,
        };
    }

    pub(super) fn is_in_pattern(&self) -> bool {
        matches!(self.next, Next::Pattern | Next::PatternRest)
    }

    pub(super) fn is_in_test(&self) -> bool {
        matches!(self.next, Next::Test | Next::TestPattern | Next::TestRegex)
    }

    /// Whether a `(` after a `=` opens an array.
    pub(super) fn can_open_array(&self) -> bool {
        self.in_word && self.brackets == 0 && self.group != Group::Pattern && !self.is_in_test()
    }

    pub(super) fn can_start_comment(&self) -> bool {
        !self.in_word && self.brackets == 0 && self.group != Group::Pattern
    }

    /// End the word before a blank.
    pub(super) fn end_word(&mut self) {
        if self.in_word && self.is_in_test() {
            self.next = Next::Test;
        }
        self.in_word = false;
    }

    /// Whether a `<<` opens a here-document. It is a shift in a subscript.
    pub(super) fn can_open_document(&self) -> bool {
        matches!(
            self.group,
            Group::Line | Group::Substitution | Group::Subshell
        ) && self.brackets == 0
            && !self.is_in_test()
    }

    /// Whether a `(` here opens a subshell, and not a part of a word.
    pub(super) fn can_open_subshell(&self) -> bool {
        !self.in_word
            && self.brackets == 0
            && matches!(
                self.next,
                Next::Command | Next::AfterTime | Next::AfterCoproc | Next::AfterName
            )
    }

    /// What can come after the keyword `word`. `None` when it is not a keyword.
    fn after_keyword(&self, word: &str) -> Option<Next> {
        match word {
            "time" => Some(Next::AfterTime),
            "coproc" => Some(Next::AfterCoproc),
            "for" | "select" => Some(Next::LoopName),
            "function" => Some(Next::FunctionName),
            "case" => Some(Next::CaseSubject),
            "[[" if self.family.has_tests_and_subscripts() => Some(Next::Test),
            _ => KEYWORDS.contains(&word).then_some(Next::Command),
        }
    }

    /// Read the word that starts here, of which the first ordinary characters are
    /// `run`. With `is_full`, they are the full word. Without it, the word goes on with
    /// a quote or an expansion, so it is not a keyword.
    pub(super) fn read_word(&mut self, run: &str, is_full: bool) {
        self.in_word = true;
        if self.brackets > 0 && self.next == Next::AfterAssignment {
            return; // It is still the word with the subscript.
        }
        let word = if is_full { run } else { "" };
        let before = self.next;
        self.next = match self.next {
            Next::AfterTime if matches!(word, "-p" | "--") => Next::AfterTime,
            Next::Command | Next::AfterTime | Next::AfterCoproc => match self.after_keyword(word) {
                Some(next) => next,
                None if word == "esac" => self.end_case(),
                None if CLOSING_WORDS.contains(&word) => Next::Command,
                None if self.next == Next::AfterCoproc => Next::AfterName,
                None => self.after_assignment(run),
            },
            Next::LoopName => Next::AfterName,
            Next::FunctionName => Next::Command,
            Next::AfterName => self.after_keyword(word).unwrap_or(Next::Argument),
            Next::Target if self.family.reads_keyword_after_target() => Next::Command,
            Next::Target => Next::AfterAssignment,
            Next::AfterAssignment => self.after_assignment(run),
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
                // In zsh, the operand of `-eq` can be `(#1)`. No other shell reads a `(`
                // after such an operator.
                _ if word.len() > 1 && word.starts_with('-') => Next::TestPattern,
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
    pub(super) fn count_brackets(&mut self, run: &str, is_start: bool) {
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

    /// What can come after the first word of a command, which starts with `run`.
    fn after_assignment(&self, run: &str) -> Next {
        let after = after_name(run);
        let is_subscript = self.family.has_tests_and_subscripts() && after.starts_with('[');
        if is_subscript || after.starts_with('=') || after.starts_with("+=") {
            Next::AfterAssignment
        } else {
            Next::Argument
        }
    }

    fn end_case(&mut self) -> Next {
        self.cases = self.cases.saturating_sub(1);
        Next::Command
    }

    /// Read a `<` or `>`. Its target is not a command.
    pub(super) fn read_redirect(&mut self) {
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
pub(super) fn is_descriptor(word: &str) -> bool {
    let name = word.strip_prefix('{');
    name.is_some_and(|name| after_name(name) == "}")
        || (!word.is_empty() && word.bytes().all(|c| c.is_ascii_digit()))
}
