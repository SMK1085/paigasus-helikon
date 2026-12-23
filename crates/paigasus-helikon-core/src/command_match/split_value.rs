//! The exact split of the value of `env -S`: with the rules of GNU `env` and
//! macOS `env`, and with the rules of the `env` of uutils.

/// Where the next character of the value is.
#[derive(Clone, Copy, PartialEq)]
enum Quote {
    Outside,
    Single,
    Double,
}

/// Gives the parts that `env -S` makes from `value`.
///
/// `${NAME}` stays as literal text. Outside single quotes, `\` before a space,
/// a tab, a newline, `\v`, `\f` or `\r` keeps that character in the word, as in
/// macOS `env`. GNU `env` gives an error there.
///
/// `env` runs nothing for a value with an error. This function then gives the
/// parts that are complete at that point, and the current part if it is not
/// empty, because a guard must see as much as possible.
pub(super) fn split_exact(value: &str) -> Vec<String> {
    split(value, false)
}

/// Gives the parts that `env -S` of uutils makes from `value`.
///
/// uutils 0.10.0, the `env` of Ubuntu 26.04, has two differences from
/// [`split_exact`]. It removes a `\` before a newline, also in quotes. A comment
/// ends at the next newline, not at the end of the value.
pub(super) fn split_uutils(value: &str) -> Vec<String> {
    split(value, true)
}

fn split(value: &str, uutils: bool) -> Vec<String> {
    let mut parts = Vec::new();
    // `None` between words. A quote starts a word, which can stay empty.
    let mut word: Option<String> = None;
    let mut quote = Quote::Outside;
    let mut chars = value.char_indices();
    let mut error = false;
    while let Some((at, c)) = chars.next() {
        match (quote, c) {
            (Quote::Outside, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r') => {
                parts.extend(word.take());
            }
            (Quote::Outside, '#') if word.is_none() => {
                if !uutils || !chars.by_ref().any(|(_, c)| c == '\n') {
                    break;
                }
            }
            (_, '\\') if uutils && value[at..].starts_with("\\\n") => {
                chars.next();
            }
            (Quote::Outside, '\'') => {
                quote = Quote::Single;
                word.get_or_insert_default();
            }
            (Quote::Outside, '"') => {
                quote = Quote::Double;
                word.get_or_insert_default();
            }
            (Quote::Single, '\'') | (Quote::Double, '"') => quote = Quote::Outside,
            (Quote::Single, '\\') => {
                // Only `\'` and `\\` are escapes here.
                let next = chars.clone().next().map(|(_, next)| next);
                let escaped = match next {
                    Some(next @ ('\'' | '\\')) => {
                        chars.next();
                        next
                    }
                    _ => '\\',
                };
                word.get_or_insert_default().push(escaped);
            }
            (_, '\\') => {
                let escaped = match chars.next().map(|(_, next)| next) {
                    Some('_') if quote == Quote::Outside => {
                        parts.extend(word.take());
                        continue;
                    }
                    Some('_') => ' ',
                    Some('c') if quote == Quote::Outside => break,
                    Some('n') => '\n',
                    Some('t') => '\t',
                    Some('v') => '\u{b}',
                    Some('f') => '\u{c}',
                    Some('r') => '\r',
                    Some(
                        next @ ('#' | '$' | '"' | '\'' | '\\' | ' ' | '\t' | '\n' | '\u{b}'
                        | '\u{c}' | '\r'),
                    ) => next,
                    _ => {
                        error = true;
                        break;
                    }
                };
                word.get_or_insert_default().push(escaped);
            }
            (Quote::Outside | Quote::Double, '$') => {
                let Some(len) = variable_len(&value[at..]) else {
                    error = true;
                    break;
                };
                word.get_or_insert_default().push_str(&value[at..at + len]);
                // All of the variable is ASCII, so one byte is one character.
                chars.nth(len - 2);
            }
            _ => word.get_or_insert_default().push(c),
        }
    }
    // An open quote is an error too.
    if error || quote != Quote::Outside {
        word = word.filter(|w| !w.is_empty());
    }
    parts.extend(word);
    parts
}

/// The length of the `${NAME}` at the start of `text`.
fn variable_len(text: &str) -> Option<usize> {
    let rest = text.strip_prefix("${")?;
    let name = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let valid = name > 0
        && !rest.starts_with(|c: char| c.is_ascii_digit())
        && rest[name..].starts_with('}');
    valid.then_some(name + 3)
}

#[cfg(test)]
mod tests {
    use super::{split_exact, split_uutils};

    #[test]
    fn rows_of_the_spec() {
        let rows: &[(&str, &[&str])] = &[
            ("rm -rf /", &["rm", "-rf", "/"]),
            (
                "rm\n-rf\u{b}/\u{c}a\rb\tc",
                &["rm", "-rf", "/", "a", "b", "c"],
            ),
            (r#"sh -c "rm -rf /""#, &["sh", "-c", "rm -rf /"]),
            (r#"a"b c"'d e'f "" x"#, &["ab cd ef", "", "x"]),
            (r"rm\_-rf\_/", &["rm", "-rf", "/"]),
            (r#""a\_b""#, &["a b"]),
            (r"a\nb\tc", &["a\nb\tc"]),
            (r#"\#a \$b \"c \'d \\e"#, &["#a", "$b", "\"c", "'d", r"\e"]),
            (r"a b\c d", &["a", "b"]),
            ("a #b c", &["a"]),
            ("a b#c", &["a", "b#c"]),
            ("${P} \"x${Q}\"", &["${P}", "x${Q}"]),
            (r"'a\'b\\c\nd'", &[r"a'b\c\nd"]),
            (r"a\ b", &["a b"]),
            (r"é\", &["é"]),
            ("a\\\tb c", &["a\tb", "c"]),
            ("\"a\\\tb\" c", &["a\tb", "c"]),
            ("a\\\nb c", &["a\nb", "c"]),
            ("\"a\\\nb\" c", &["a\nb", "c"]),
            ("a\\\u{b}b c", &["a\u{b}b", "c"]),
            ("\"a\\\u{b}b\" c", &["a\u{b}b", "c"]),
            ("a\\\u{c}b c", &["a\u{c}b", "c"]),
            ("\"a\\\u{c}b\" c", &["a\u{c}b", "c"]),
            ("a\\\rb c", &["a\rb", "c"]),
            ("\"a\\\rb\" c", &["a\rb", "c"]),
            ("a 'b", &["a", "b"]),
            ("", &[]),
        ];
        for (value, parts) in rows {
            assert_eq!(split_exact(value), *parts, "{value:?}");
        }
    }

    #[test]
    fn an_error_keeps_the_parts_before_it() {
        let rows: &[(&str, &[&str])] = &[
            (r"rm -rf\x /", &["rm", "-rf"]),
            ("rm $HOME", &["rm"]),
            ("rm a${P", &["rm", "a"]),
            ("rm ${1}", &["rm"]),
            (r#"rm "a\c" x"#, &["rm", "a"]),
            (r#"rm """#, &["rm", ""]),
            (r#"rm ""$x"#, &["rm"]),
        ];
        for (value, parts) in rows {
            assert_eq!(split_exact(value), *parts, "{value:?}");
        }
    }

    /// Each row has a value, the parts of `split_exact`, and the parts of
    /// `split_uutils`. We ran each value in uutils `env` 0.10.0.
    #[test]
    fn the_differences_of_uutils() {
        type Row = (
            &'static str,
            &'static [&'static str],
            &'static [&'static str],
        );
        let rows: &[Row] = &[
            ("a\\\nb c", &["a\nb", "c"], &["ab", "c"]),
            ("\"a\\\nb\" c", &["a\nb", "c"], &["ab", "c"]),
            ("'a\\\nb' c", &["a\\\nb", "c"], &["ab", "c"]),
            // Between words, it does not start a word.
            ("a \\\n b", &["a", "\n", "b"], &["a", "b"]),
            ("a \\\n#b\nc", &["a", "\n#b", "c"], &["a", "c"]),
            ("a\\\n#b", &["a\n#b"], &["a#b"]),
            ("a #b\nc", &["a"], &["a", "c"]),
            ("#b '\\x\nc", &[], &["c"]),
            ("a #b\\\nc", &["a"], &["a", "c"]),
            ("a #b", &["a"], &["a"]),
        ];
        for (value, exact, uutils) in rows {
            assert_eq!(split_exact(value), *exact, "{value:?}");
            assert_eq!(split_uutils(value), *uutils, "{value:?}");
        }
    }

    /// Compares the splitter with the `env` of this system: `split_uutils` for
    /// uutils `env`, and `split_exact` for each other `env`.
    #[cfg(unix)]
    #[test]
    fn split_exact_matches_env() {
        use std::process::Command;

        let has_split = Command::new("env")
            .args(["-S", "true"])
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_split {
            eprintln!("skip: this `env` has no -S option");
            return;
        }
        let is_uutils = Command::new("env")
            .arg("--version")
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("uutils"));
        let split = if is_uutils { split_uutils } else { split_exact };
        // The value has only the name of the script, because the path of the
        // directory can have a blank.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("p.sh"),
            "for a in \"$@\"; do printf '%s\\0' \"$a\"; done\n",
        )
        .unwrap();

        const TOKENS: [&str; 27] = [
            "a", "-S", " ", "\t", "\n", "'", "\"", r"\_", r"\n", r"\t", r"\c", r"\#", r"\$",
            r#"\""#, r"\'", r"\\", "#", "é", r"\v", r"\f", r"\r", "\u{b}", "\u{c}", "\r", "\\ ",
            "\\\t", "\\\n",
        ];
        // A xorshift generator with a fixed seed.
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound as u64) as usize
        };
        let mut compared = 0;
        for _ in 0..1000 {
            let count = 1 + next(8);
            let value: String = (0..count).map(|_| TOKENS[next(TOKENS.len())]).collect();
            let out = Command::new("env")
                .arg("-S")
                .arg(format!("/bin/sh p.sh {value}"))
                .current_dir(dir.path())
                .output()
                .unwrap();
            if out.status.code() != Some(0) {
                continue;
            }
            compared += 1;
            let stdout = String::from_utf8(out.stdout).unwrap();
            let real: Vec<&str> = stdout.split_terminator('\0').collect();
            let ours = split(&value);
            assert_eq!(ours, real, "{value:?}");
        }
        assert!(
            compared >= 400,
            "only {compared} values had the exit code 0"
        );
    }
}
