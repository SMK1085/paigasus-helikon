//! The text that completes a cut JSON argument text.
//!
//! A client joins the argument deltas of a tool call to one JSON text. A cancel
//! can cut these deltas, but the call item still has the full arguments. The text
//! that went out cannot change, so the only repair is a tail that follows it.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

/// Gives the text that makes `sent` a JSON text equal to `args`.
///
/// White space and the key order of `sent` are free. A blank `sent` gives the
/// compact form of `args`.
///
/// Gives `None` when no safe tail exists:
///
/// - `args` is not an object or an array. A scalar text such as `1` can be a
///   cut `12`.
/// - `args` is `{}` and `sent` is blank. A call with no arguments then sends the
///   same frames as before.
/// - `sent` is a complete JSON text, also when it differs from `args`.
/// - `sent` contradicts `args`. This includes a duplicate key, and a number that
///   is cut in a form that differs from the compact form, such as `1e` for
///   `1000.0`.
///
/// `sent` comes from a model, so no value of it can cause a panic.
pub(crate) fn json_tail(sent: &str, args: &Value) -> Option<String> {
    let no_arguments = args.as_object().is_some_and(Map::is_empty);
    if !(args.is_object() || args.is_array())
        || (no_arguments && sent.trim().is_empty())
        || serde_json::from_str::<Value>(sent).is_ok()
    {
        return None;
    }
    let Walk::Ended(tail) = (Cursor { sent, at: 0 }).value(args)? else {
        return None;
    };
    // A fault in the walk must not send wrong arguments to the client.
    let joined: Value = serde_json::from_str(&format!("{sent}{tail}")).ok()?;
    (joined == *args).then_some(tail)
}

/// The result of one step of the walk. A step that finds a contradiction gives
/// no result.
enum Walk {
    /// The part is complete in the text. The walk continues.
    Complete,
    /// The text ended in this part. This tail completes the part.
    Ended(String),
}

/// A position in the sent text. It is always at a character boundary.
struct Cursor<'a> {
    sent: &'a str,
    at: usize,
}

impl Cursor<'_> {
    /// The next character, which stays in the text.
    fn peek(&self) -> Option<char> {
        self.sent[self.at..].chars().next()
    }

    /// Takes the next character.
    fn next(&mut self) -> Option<char> {
        let next = self.peek()?;
        self.at += next.len_utf8();
        Some(next)
    }

    /// Moves past the white space that JSON permits between two parts.
    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.at += 1;
        }
    }

    /// Reads one value. The recursion is only as deep as `expected`, so the text
    /// cannot make it deeper.
    fn value(&mut self, expected: &Value) -> Option<Walk> {
        self.skip_space();
        if self.peek().is_none() {
            return Some(Walk::Ended(expected.to_string()));
        }
        match expected {
            Value::Object(map) => (self.next()? == '{').then(|| self.object(map))?,
            Value::Array(items) => (self.next()? == '[').then(|| self.array(items))?,
            Value::String(text) => (self.next()? == '"').then(|| self.string(text))?,
            scalar => self.scalar(scalar),
        }
    }

    /// Reads the members of an object, after its `{`.
    fn object(&mut self, map: &Map<String, Value>) -> Option<Walk> {
        let mut seen = BTreeSet::new();
        loop {
            self.skip_space();
            match self.peek() {
                // No comma first: the text ends after `{` or after a comma.
                None => return Some(Walk::Ended(members(map, &seen) + "}")),
                Some('}') if seen.is_empty() && map.is_empty() => {
                    self.at += 1;
                    return Some(Walk::Complete);
                }
                Some('"') => self.at += 1,
                Some(_) => return None,
            }

            // The text does not say which key it holds, so try each unused key.
            // A cut key thus takes the first one that starts with its text.
            let start = self.at;
            let (key, item, walk) = map
                .iter()
                .filter(|(key, _)| !seen.contains(key.as_str()))
                .find_map(|(key, item)| {
                    self.at = start;
                    Some((key, item, self.string(key)?))
                })?;
            seen.insert(key.as_str());

            if let Walk::Ended(tail) = walk {
                let rest = following(map, &seen);
                return Some(Walk::Ended(format!("{tail}:{item}{rest}}}")));
            }
            self.skip_space();
            let walk = match self.next() {
                None => Walk::Ended(format!(":{item}")),
                Some(':') => self.value(item)?,
                Some(_) => return None,
            };
            if let Walk::Ended(tail) = walk {
                let rest = following(map, &seen);
                return Some(Walk::Ended(format!("{tail}{rest}}}")));
            }
            self.skip_space();
            match self.next() {
                None => return Some(Walk::Ended(following(map, &seen) + "}")),
                Some(',') => {}
                Some('}') if seen.len() == map.len() => return Some(Walk::Complete),
                Some(_) => return None,
            }
        }
    }

    /// Reads the items of an array, after its `[`.
    fn array(&mut self, items: &[Value]) -> Option<Walk> {
        let mut read = 0;
        loop {
            self.skip_space();
            match self.peek() {
                // No comma first: the text ends after `[` or after a comma.
                None => return Some(Walk::Ended(compact_items(&items[read..]) + "]")),
                Some(']') if items.is_empty() => {
                    self.at += 1;
                    return Some(Walk::Complete);
                }
                Some(_) => {}
            }

            let walk = self.value(items.get(read)?)?;
            read += 1;
            // Build the rest only to return. A build for each item makes the
            // cost quadratic.
            if let Walk::Ended(tail) = walk {
                let rest = following_items(&items[read..]);
                return Some(Walk::Ended(format!("{tail}{rest}]")));
            }
            self.skip_space();
            match self.next() {
                None => return Some(Walk::Ended(following_items(&items[read..]) + "]")),
                Some(',') => {}
                Some(']') if read == items.len() => return Some(Walk::Complete),
                Some(_) => return None,
            }
        }
    }

    /// Reads a string, after its opening quote.
    fn string(&mut self, expected: &str) -> Option<Walk> {
        let mut rest = expected.chars();
        loop {
            match self.next() {
                None => return Some(Walk::Ended(inner(rest.as_str()) + "\"")),
                Some('"') => return rest.next().is_none().then_some(Walk::Complete),
                Some('\\') => {
                    if let Walk::Ended(tail) = self.escape(rest.next()?)? {
                        return Some(Walk::Ended(tail + &inner(rest.as_str()) + "\""));
                    }
                }
                Some(found) => {
                    if rest.next() != Some(found) {
                        return None;
                    }
                }
            }
        }
    }

    /// Reads an escape that stands for `expected`, after its backslash.
    fn escape(&mut self, expected: char) -> Option<Walk> {
        let found = match self.peek() {
            None => {
                let standard = inner(expected.encode_utf8(&mut [0; 4]));
                let tail = match standard.strip_prefix('\\') {
                    Some(tail) => tail.to_owned(),
                    // JSON does not escape this character, so only the `u`
                    // form can follow the backslash.
                    None => unicode_escape(expected)[1..].to_owned(),
                };
                return Some(Walk::Ended(tail));
            }
            Some('u') => return self.unicode(expected),
            Some('b') => '\u{8}',
            Some('f') => '\u{c}',
            Some('n') => '\n',
            Some('r') => '\r',
            Some('t') => '\t',
            Some(same @ ('"' | '\\' | '/')) => same,
            Some(_) => return None,
        };
        self.at += 1;
        (found == expected).then_some(Walk::Complete)
    }

    /// Reads a `\u` escape, from its `u`. A character outside the basic plane has
    /// two of them.
    fn unicode(&mut self, expected: char) -> Option<Walk> {
        let escape = unicode_escape(expected);
        for (index, want) in escape.char_indices().skip(1) {
            match self.next() {
                None => return Some(Walk::Ended(escape[index..].to_owned())),
                // Only the case of a hex digit is free. `\U` is not an escape.
                Some(found)
                    if found == want
                        || (want.is_ascii_hexdigit() && found.eq_ignore_ascii_case(&want)) => {}
                Some(_) => return None,
            }
        }
        Some(Walk::Complete)
    }

    /// Reads a number or a literal.
    fn scalar(&mut self, expected: &Value) -> Option<Walk> {
        let rest = &self.sent[self.at..];
        match rest.find([',', '}', ']', ' ', '\t', '\n', '\r']) {
            Some(length) => {
                self.at += length;
                let found: Value = serde_json::from_str(&rest[..length]).ok()?;
                (found == *expected).then_some(Walk::Complete)
            }
            // The text ends here, so more characters of this value can follow.
            None => {
                self.at = self.sent.len();
                let compact = expected.to_string();
                Some(Walk::Ended(compact.strip_prefix(rest)?.to_owned()))
            }
        }
    }
}

/// `text` as it is between the quotes of a JSON string.
fn inner(text: &str) -> String {
    let quoted = Value::from(text).to_string();
    quoted[1..quoted.len() - 1].to_owned()
}

/// The `\u` form of `character`, with a surrogate pair when it needs one.
fn unicode_escape(character: char) -> String {
    character
        .encode_utf16(&mut [0; 2])
        .iter()
        .map(|unit| format!("\\u{unit:04x}"))
        .collect()
}

/// The members that are not in `seen`, in compact form.
fn members(map: &Map<String, Value>, seen: &BTreeSet<&str>) -> String {
    let members: Vec<String> = map
        .iter()
        .filter(|(key, _)| !seen.contains(key.as_str()))
        .map(|(key, item)| format!("{}:{item}", Value::from(key.as_str())))
        .collect();
    members.join(",")
}

/// [`members`] as they follow an earlier member.
fn following(map: &Map<String, Value>, seen: &BTreeSet<&str>) -> String {
    let members = members(map, seen);
    if members.is_empty() {
        members
    } else {
        format!(",{members}")
    }
}

/// The items in compact form, as they follow an earlier item.
fn following_items(items: &[Value]) -> String {
    items.iter().map(|item| format!(",{item}")).collect()
}

/// The items in compact form.
fn compact_items(items: &[Value]) -> String {
    let items: Vec<String> = items.iter().map(Value::to_string).collect();
    items.join(",")
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::json_tail;

    /// Writes `value` as a model can write it: with white space, or with the keys
    /// in the opposite order.
    fn render(value: &Value, spaced: bool, reversed: bool) -> String {
        let space = if spaced { " " } else { "" };
        let comma = format!(",{space}");
        match value {
            Value::Object(map) => {
                let mut members: Vec<String> = map
                    .iter()
                    .map(|(key, item)| {
                        let key = Value::from(key.as_str());
                        format!("{key}:{space}{}", render(item, spaced, reversed))
                    })
                    .collect();
                if reversed {
                    members.reverse();
                }
                let line = if spaced { "\n" } else { "" };
                format!("{{{line}{}}}", members.join(&comma))
            }
            Value::Array(items) => {
                let items: Vec<String> = items
                    .iter()
                    .map(|item| render(item, spaced, reversed))
                    .collect();
                format!("[{}]", items.join(&comma))
            }
            other => other.to_string(),
        }
    }

    fn assert_completes(sent: &str, args: &Value) {
        let Some(tail) = json_tail(sent, args) else {
            panic!("no completion of {sent:?} for {args}");
        };
        let joined = format!("{sent}{tail}");
        let parsed: Value = serde_json::from_str(&joined)
            .unwrap_or_else(|error| panic!("{joined:?} from {sent:?}: {error}"));
        assert_eq!(&parsed, args, "from {sent:?}");
    }

    /// Cuts `text` at each character boundary and checks each part.
    fn check_each_cut(text: &str, args: &Value) {
        let boundaries = text.char_indices().map(|(at, _)| at).chain([text.len()]);
        for at in boundaries {
            let sent = &text[..at];
            let complete = serde_json::from_str::<Value>(sent).is_ok();
            let no_arguments = sent.trim().is_empty() && *args == json!({});
            if complete || no_arguments {
                assert_eq!(json_tail(sent, args), None, "from {sent:?}");
            } else {
                assert_completes(sent, args);
            }
        }
    }

    #[test]
    fn each_cut_point_gives_the_value() {
        let values = [
            json!({}),
            json!([]),
            json!({"q": "abc"}),
            json!({"a": 1, "ab": 2, "b": [1, 2, {"c": null}]}),
            json!({"t": true, "f": false, "n": null}),
            json!({"x": -12.5, "y": 0, "z": 123456789}),
            json!({"s": "line\n\"q\" \\ tab\t é 😀"}),
            json!({"ключ": "значение"}),
            json!([[], {}, [{}], ""]),
        ];
        for args in &values {
            check_each_cut(&args.to_string(), args);
            check_each_cut(&render(args, true, false), args);
            check_each_cut(&render(args, false, true), args);
        }
    }

    #[test]
    fn each_cut_point_of_a_unicode_escape_gives_the_value() {
        let args = json!({"s": "é😀"});
        check_each_cut(r#"{"s":"\u00e9\ud83d\ude00"}"#, &args);
        check_each_cut(r#"{"s":"\u00E9\uD83D\uDE00"}"#, &args);
    }

    #[test]
    fn a_contradiction_gives_no_tail() {
        assert_eq!(json_tail(r#"{"q":"x"#, &json!({"q": "abc"})), None);
    }

    #[test]
    fn a_duplicate_key_gives_no_wrong_tail() {
        let sent = r#"{"a":1,"a":"#;
        let args = json!({"a": 2});
        if let Some(tail) = json_tail(sent, &args) {
            let parsed: Value = serde_json::from_str(&format!("{sent}{tail}")).unwrap();
            assert_eq!(parsed, args);
        }

        // A parser keeps the last value of a key, so `,"b":2}` would pass the
        // final comparison. Only the walk can reject the second key.
        assert_eq!(json_tail(r#"{"a":1,"a":1"#, &json!({"a": 1, "b": 2})), None);
    }

    #[test]
    fn a_cut_exponent_gives_no_tail() {
        assert_eq!(json_tail(r#"{"x":1e"#, &json!({"x": 1000.0})), None);
    }

    #[test]
    fn a_scalar_gives_no_tail() {
        assert_eq!(json_tail("1", &json!(12)), None);
    }

    #[test]
    fn a_complete_text_that_differs_gives_no_tail() {
        assert_eq!(json_tail(r#"{"q":2}"#, &json!({"q": 1})), None);
    }

    #[test]
    fn a_blank_text_gives_the_whole_value() {
        let args = json!({"q": 1});
        assert_eq!(json_tail("", &args).as_deref(), Some(r#"{"q":1}"#));
        assert_eq!(json_tail(" \n", &args).as_deref(), Some(r#"{"q":1}"#));
    }

    #[test]
    fn trailing_text_gives_no_tail() {
        assert_eq!(json_tail(r#"{"q":1}}"#, &json!({"q": 1})), None);
    }

    /// The text comes from a model, so no text can cause a panic.
    #[test]
    fn a_malformed_text_gives_no_tail() {
        let args = json!({"q": "é😀"});
        for sent in [
            "é",
            "{é",
            r#"{"é"#,
            r#"{"q"é"#,
            r#"{"q":é"#,
            r#"{"q":"\é"#,
            r#"{"q":"\u0é"#,
            r#"{"q":"é\ud83dé"#,
            r#"{"q":"é😀"é"#,
            r#"{,"#,
            r#"{"q":"é😀",}"#,
            "{}",
            "[",
        ] {
            assert_eq!(json_tail(sent, &args), None, "from {sent:?}");
        }
    }
}
