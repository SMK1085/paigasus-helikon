//! The differences between the shells.

/// Shells that read a line in the same way. Each difference between them is a method
/// here.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Family {
    Bash,
    Zsh,
    Dash,
}

impl Family {
    /// `$'…'` is a quote with escapes. Without it, the `$` is an ordinary character.
    pub(super) fn has_dollar_quotes(self) -> bool {
        self != Self::Dash
    }

    /// The `$'` of `$$'…'` opens such a quote.
    pub(super) fn has_dollar_quotes_after_dollar(self) -> bool {
        self == Self::Zsh
    }

    /// The `$` of `$"E"` is not a part of the word.
    pub(super) fn has_translated_strings(self) -> bool {
        self == Self::Bash
    }

    /// `[[ … ]]` and the subscript of an assignment are not ordinary words.
    pub(super) fn has_tests_and_subscripts(self) -> bool {
        self != Self::Dash
    }

    /// A `'` in `"${x:-…}"` goes with the next one.
    pub(super) fn pairs_quotes_in_strings(self) -> bool {
        self == Self::Bash
    }

    /// In a substitution, a line that only starts with the delimiter also ends a
    /// here-document when it has a `)`, as in `$(cat <<E … E)`.
    pub(super) fn ends_document_before_paren(self) -> bool {
        self == Self::Bash
    }

    /// The text of a here-document in `$(cat <<E)` starts at the next newline after it.
    /// Without this, it has no text.
    pub(super) fn keeps_waiting_documents(self) -> bool {
        self == Self::Bash
    }

    /// An unknown escape in `$'…'` keeps its `\`.
    pub(super) fn keeps_unknown_escapes(self) -> bool {
        self == Self::Bash
    }

    /// `<<-` compares a line with its tabs first. So a delimiter that starts with a tab
    /// ends the text only at the same line.
    pub(super) fn compares_tabs_first(self) -> bool {
        self == Self::Bash
    }

    /// `<<-` also removes the tabs at the start of the delimiter.
    pub(super) fn strips_tabs_of_delimiter(self) -> bool {
        self == Self::Zsh
    }

    /// A substitution in a here-document goes on after a line with the delimiter.
    pub(super) fn reads_document_in_place(self) -> bool {
        self == Self::Dash
    }

    /// A `\` hides a `"` in backticks in a here-document.
    pub(super) fn has_escaped_quotes_in_documents(self) -> bool {
        self == Self::Dash
    }

    /// `(a|b)c` can be the pattern of a `case`.
    pub(super) fn has_pattern_after_group(self) -> bool {
        self == Self::Zsh
    }

    /// A `||` directly after a regex ends it.
    pub(super) fn ends_regex_at_or(self) -> bool {
        self == Self::Zsh
    }

    /// `((` is always two subshells. The scan still reads an arithmetic, but a newline in
    /// it starts the text of a here-document.
    pub(super) fn starts_documents_in_arithmetic(self) -> bool {
        self == Self::Dash
    }

    /// A keyword can come after the target of a redirect, as in `>f if a; then b; fi`.
    pub(super) fn reads_keyword_after_target(self) -> bool {
        self == Self::Zsh
    }

    /// `((a); b)` and `$((a); b)` are subshells, so a second scan is useful.
    pub(super) fn reads_subshells_again(self) -> bool {
        self != Self::Dash
    }
}
