//! The delimiter of a here-document, and the end of its text.

use std::borrow::Cow;
use std::collections::HashMap;

use super::family::Family;
use super::peek;

/// A here-document, as in `<<E` or `<<-'E'`.
pub(super) struct Document {
    /// The delimiter without its quotes. These are bytes, because a `$'…'` can have a
    /// part of a character.
    pub(super) delimiter: Vec<u8>,
    /// The delimiter has a quote or a `\`, so no substitution runs in the text.
    pub(super) is_quoted: bool,
    /// It is `<<-`. The tabs at the start of a line do not count.
    pub(super) strips_tabs: bool,
    /// A line that starts with the delimiter and has a `)` ends the text.
    pub(super) ends_before_paren: bool,
}

impl Document {
    /// Apply the rule of `family` for a `<<-` with a delimiter that starts with a tab.
    pub(super) fn read_tabs(&mut self, family: Family) {
        if !self.strips_tabs || !self.delimiter.starts_with(b"\t") {
            return;
        }
        if family.compares_tabs_first() {
            self.strips_tabs = false;
        } else if family.strips_tabs_of_delimiter() {
            let tabs = self.delimiter.iter().take_while(|&&c| c == b'\t').count();
            self.delimiter.drain(..tabs);
        }
    }

    /// The end of the delimiter when `line` starts with it.
    pub(super) fn end_of_delimiter(&self, line: &[u8]) -> Option<usize> {
        let mut from = 0;
        while self.strips_tabs && line.get(from) == Some(&b'\t') {
            from += 1;
        }
        for &c in &self.delimiter {
            let (at, found) = match self.is_quoted {
                true => (from, line.get(from).copied()),
                false => peek(line, from),
            };
            if found != Some(c) {
                return None;
            }
            from = at + 1;
        }
        Some(from)
    }
}

/// The word of `text` from `from` without its quotes, whether it has a quote, and its end.
pub(super) fn delimiter(text: &str, from: usize, family: Family) -> Option<(Vec<u8>, bool, usize)> {
    let bytes = text.as_bytes();
    let mut word = Vec::new();
    let mut is_quoted = false;
    let mut quote = None;
    let mut i = from;
    while matches!(peek(bytes, i).1, Some(b' ' | b'\t')) {
        i = peek(bytes, i).0 + 1;
    }
    loop {
        if quote.is_none() || quote == Some(b'"') {
            i = peek(bytes, i).0;
        }
        let Some(c) = text[i..].chars().next() else {
            break;
        };
        let next = bytes.get(i + 1).copied();
        match (quote, c, next) {
            (None, ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')', _) => break,
            (None, '\'' | '"', _) => {
                is_quoted = true;
                quote = Some(bytes[i]);
            }
            (None, '$', Some(b'\'')) if family.has_dollar_quotes() => {
                is_quoted = true;
                let (decoded, end) = dollar_quoted(text, i + 2, family);
                word.extend(decoded);
                i = end;
                continue;
            }
            (None, '$', Some(b'"')) if family.has_translated_strings() => {}
            (Some(b'"'), '"', _) | (Some(b'\''), '\'', _) => quote = None,
            (None, '\\', Some(_)) | (Some(b'"'), '\\', Some(b'"' | b'\\' | b'$' | b'`')) => {
                is_quoted = true;
                i += 1;
                let hidden = text[i..].chars().next()?.len_utf8();
                word.extend_from_slice(&bytes[i..i + hidden]);
                i += hidden;
                continue;
            }
            _ => word.extend_from_slice(&bytes[i..i + c.len_utf8()]),
        }
        i += c.len_utf8();
    }
    (is_quoted || !word.is_empty()).then_some((word, is_quoted, i))
}

/// The text of a `$'…'` without its escapes, and the place after its last `'`. `from` is
/// the first byte in the quotes.
fn dollar_quoted(text: &str, from: usize, family: Family) -> (Vec<u8>, usize) {
    let bytes = text.as_bytes();
    let mut decoded = Vec::new();
    let mut i = from;
    while let Some(&c) = bytes.get(i) {
        i += 1;
        if c == b'\'' {
            break;
        }
        let (b'\\', Some(&escape)) = (c, bytes.get(i)) else {
            decoded.push(c);
            continue;
        };
        i += 1;
        let digits = match escape {
            b'0'..=b'7' => Some((i - 1, 3, 8)),
            b'x' => Some((i, 2, 16)),
            b'u' => Some((i, 4, 16)),
            b'U' => Some((i, 8, 16)),
            _ => None,
        };
        if let Some((start, length, radix)) = digits {
            let is_digit = |c: &&u8| char::from(**c).is_digit(radix);
            let count = bytes[start..]
                .iter()
                .take(length)
                .take_while(is_digit)
                .count();
            if let Ok(number) = u32::from_str_radix(&text[start..start + count], radix) {
                i = start + count;
                if matches!(escape, b'u' | b'U') {
                    let c = char::from_u32(number).unwrap_or_default();
                    decoded.extend(c.encode_utf8(&mut [0; 4]).bytes());
                } else {
                    // The shells keep the last 8 bits of an octal number.
                    decoded.push((number & 0xff) as u8);
                }
                continue;
            }
        }
        let c = match escape {
            b'a' => 7,
            b'b' => 8,
            b'e' | b'E' => 27,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            b'\\' | b'\'' | b'"' | b'?' => escape,
            _ => {
                if family.keeps_unknown_escapes() {
                    decoded.push(b'\\');
                }
                escape
            }
        };
        decoded.push(c);
    }
    (decoded, i)
}

/// The lines of a text, to find the end of a here-document.
pub(super) struct Lines<'a> {
    text: &'a str,
    /// Each line, in the order of the text.
    lines: Vec<Line>,
    /// The text of each line and its index in `lines`, in the order of the line texts.
    sorted: Vec<(Cow<'a, str>, usize)>,
    /// For a delimiter, the lines that end its here-document, in the order of the text.
    /// With `true`, a line that only starts with the delimiter and has a `)` is one of
    /// them.
    ///
    /// A line has few distinct delimiters at its start. So the work for all delimiters
    /// stays linear, but a search from each here-document would not.
    ends: HashMap<(Vec<u8>, bool), Vec<LineEnd>>,
}

struct Line {
    start: usize,
    /// The first byte after the newline.
    end: usize,
    last_paren: Option<usize>,
}

#[derive(Clone, Copy)]
pub(super) struct LineEnd {
    pub(super) start: usize,
    /// The first byte after the newline. `None` when the line goes on after the
    /// delimiter.
    pub(super) end: Option<usize>,
}

impl<'a> Lines<'a> {
    /// With `is_joined`, a `\` hides a newline.
    pub(super) fn new(text: &'a str, strips_tabs: bool, is_joined: bool) -> Self {
        let mut lines = Vec::new();
        let mut sorted = Vec::new();
        let mut joined = String::new();
        let (mut start, mut part) = (0, 0);
        let mut last_paren = None;
        for piece in text.split_inclusive('\n') {
            let end = part + piece.len();
            last_paren = piece.rfind(')').map(|at| part + at).or(last_paren);
            part = end;
            let line = piece.strip_suffix('\n').unwrap_or(piece);
            let escapes = line.bytes().rev().take_while(|&c| c == b'\\').count();
            if is_joined && escapes % 2 == 1 && line.len() < piece.len() {
                joined.push_str(&line[..line.len() - 1]);
                continue;
            }
            let mut line = if joined.is_empty() {
                Cow::Borrowed(line)
            } else {
                Cow::Owned(std::mem::take(&mut joined) + line)
            };
            if strips_tabs && line.starts_with('\t') {
                line = Cow::Owned(line.trim_start_matches('\t').to_owned());
            }
            sorted.push((line, lines.len()));
            lines.push(Line {
                start,
                end,
                last_paren: last_paren.take(),
            });
            start = end;
        }
        sorted.sort_unstable();
        Self {
            text,
            lines,
            sorted,
            ends: HashMap::new(),
        }
    }

    /// The first line from `from` that ends `document`.
    pub(super) fn find(&mut self, document: &Document, from: usize) -> Option<LineEnd> {
        if let Some(end) = self.end_in_joined_line(document, from) {
            return Some(end);
        }
        let (lines, sorted) = (&self.lines, &self.sorted);
        let delimiter = document.delimiter.as_slice();
        let key = (delimiter.to_owned(), document.ends_before_paren);
        let ends = self.ends.entry(key).or_insert_with(|| {
            let first = sorted.partition_point(|(text, _)| text.as_bytes() < delimiter);
            let sorted = &sorted[first..];
            let count = sorted.partition_point(|(text, _)| text.as_bytes().starts_with(delimiter));
            let mut ends: Vec<LineEnd> = sorted[..count]
                .iter()
                .filter_map(|(text, index)| {
                    let line = &lines[*index];
                    let is_full = text.len() == delimiter.len();
                    let is_end =
                        is_full || (document.ends_before_paren && line.last_paren.is_some());
                    is_end.then_some(LineEnd {
                        start: line.start,
                        end: is_full.then_some(line.end),
                    })
                })
                .collect();
            ends.sort_unstable_by_key(|line| line.start);
            ends
        });
        let next = ends.partition_point(|line| line.start < from);
        ends.get(next).copied()
    }

    /// The same for a `from` that is not at the start of a line of `lines`. The `\` before
    /// it is in a comment or in quotes, so it does not hide the newline.
    fn end_in_joined_line(&self, document: &Document, from: usize) -> Option<LineEnd> {
        let next = self.lines.partition_point(|line| line.start <= from);
        let line = self.lines.get(next.checked_sub(1)?)?;
        if line.start == from || line.end <= from {
            return None;
        }
        let rest = &self.text.as_bytes()[from..];
        let end = document.end_of_delimiter(rest)?;
        let is_full = matches!(peek(rest, end).1, None | Some(b'\n'));
        let has_paren = line.last_paren.is_some_and(|at| at >= from);
        (is_full || (document.ends_before_paren && has_paren)).then_some(LineEnd {
            start: from,
            end: is_full.then_some(line.end),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{delimiter, Family};

    #[test]
    fn each_form_of_a_delimiter_is_read() {
        // The word after the `<<`, the delimiter, whether it has a quote, and the rest.
        for (text, word, is_quoted, rest) in [
            ("E\n", "E", false, "\n"),
            (" \t E;x", "E", false, ";x"),
            ("E)", "E", false, ")"),
            ("E#x y", "E#x", false, " y"),
            ("'E F' x", "E F", true, " x"),
            ("\"E\\\"\\a\"|", "E\"\\a", true, "|"),
            ("\\E&", "E", true, "&"),
            ("E''<", "E", true, "<"),
            ("''\n", "", true, "\n"),
            ("E\\\nF\n", "EF", false, "\n"),
            ("\\é ", "é", true, " "),
            ("'E", "E", true, ""),
        ] {
            for family in [Family::Bash, Family::Zsh, Family::Dash] {
                let found = delimiter(text, 0, family).map(|(w, q, end)| (w, q, &text[end..]));
                assert_eq!(found, Some((word.into(), is_quoted, rest)), "{text:?}");
            }
        }
        for text in ["", " ", "\n", " ;", "(a)"] {
            assert_eq!(delimiter(text, 0, Family::Bash), None, "{text:?}");
        }
    }

    #[test]
    fn a_dollar_before_a_quote_depends_on_the_family() {
        for (text, bash, zsh, dash) in [
            ("$'E'", "E", "E", "$E"),
            ("$\"E\"", "E", "$E", "$E"),
            (
                r"$'\x45\105\u45\U00000045'",
                "EEEE",
                "EEEE",
                r"$\x45\105\u45\U00000045",
            ),
            (
                r"$'\a\b\e\f\n\r\t\v'",
                "\x07\x08\x1b\x0c\n\r\t\x0b",
                "\x07\x08\x1b\x0c\n\r\t\x0b",
                r"$\a\b\e\f\n\r\t\v",
            ),
            (r"$'\xc3\xa9\?'", "é?", "é?", r"$\xc3\xa9\?"),
            (r"$'\q'", r"\q", "q", r"$\q"),
            (r"$'\'E'", "'E", "'E", r"$\E"),
        ] {
            for (family, word) in [
                (Family::Bash, bash),
                (Family::Zsh, zsh),
                (Family::Dash, dash),
            ] {
                let found = delimiter(text, 0, family).map(|(word, ..)| word);
                assert_eq!(found.as_deref(), Some(word.as_bytes()), "{text:?}");
            }
        }
    }
}
