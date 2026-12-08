//! Payload-free parsing of one SSE `data:` string.
//!
//! A parse failure carries only the byte length, a validated event type and a
//! field path. It never carries a payload value. serde error messages can echo
//! payload text, so this module drops them.

use std::fmt;

use paigasus_helikon_core::ModelError;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use serde_path_to_error::Segment;

/// An event type string that passed the safe-name rule `^[a-z0-9_.]{1,64}$`.
///
/// Any other string is replaced by `invalid`, so the value is safe to log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SafeType(String);

impl SafeType {
    /// Keep `raw` if it matches the safe-name rule, else store `invalid`.
    pub(crate) fn new(raw: &str) -> Self {
        let ok = (1..=64).contains(&raw.len())
            && raw
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.'));
        Self(if ok {
            raw.to_owned()
        } else {
            "invalid".to_owned()
        })
    }

    /// The validated type name, or `invalid`.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SafeType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why one SSE `data:` string did not parse.
///
/// This type never holds a payload value. It holds only lengths, a validated
/// type name and a field path, so `Display` and `Debug` are safe to log.
/// The Responses loop drops a failure whose type is a string that the
/// translator does not use (SMA-896).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParseFailure {
    /// The data is not valid JSON.
    NotJson {
        /// Length of the data in bytes.
        len: usize,
    },
    /// The `type` tag names no known event variant.
    UnknownType {
        /// The validated type name.
        event_type: SafeType,
        /// Length of the data in bytes.
        len: usize,
    },
    /// The JSON does not match the expected shape.
    BadShape {
        /// The validated type name, if the event has one.
        event_type: Option<SafeType>,
        /// Field path of the first mismatch, for example `choices[0].delta`.
        path: String,
        /// Length of the data in bytes.
        len: usize,
    },
}

impl ParseFailure {
    /// A short stable name for the failure kind, for log fields.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::NotJson { .. } => "not_json",
            Self::UnknownType { .. } => "unknown_type",
            Self::BadShape { .. } => "bad_shape",
        }
    }

    /// The event type, when the JSON `type` was a string.
    ///
    /// `NotJson` has none. A missing or non-string `type` gives `None`.
    pub(crate) fn event_type(&self) -> Option<&SafeType> {
        match self {
            Self::NotJson { .. } => None,
            Self::UnknownType { event_type, .. } => Some(event_type),
            Self::BadShape { event_type, .. } => event_type.as_ref(),
        }
    }

    /// Convert the failure to a [`ModelError`] with the `Display` text.
    pub(crate) fn to_model_error(&self) -> ModelError {
        ModelError::Other(anyhow::anyhow!("{self}"))
    }

    /// Remove the event type. A Chat chunk has no `type` field, so a `type`
    /// string in a Chat frame is payload, not a schema name. Only the
    /// Responses event type may reach a log line or an error text.
    pub(crate) fn without_event_type(self) -> Self {
        match self {
            Self::BadShape { path, len, .. } => Self::BadShape {
                event_type: None,
                path,
                len,
            },
            Self::UnknownType { len, .. } => Self::BadShape {
                event_type: None,
                path: String::new(),
                len,
            },
            other => other,
        }
    }
}

impl fmt::Display for ParseFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotJson { len } => {
                write!(f, "malformed openai stream event: not JSON ({len} bytes)")
            }
            Self::UnknownType { event_type, len } => write!(
                f,
                "malformed openai stream event: unknown type `{event_type}` ({len} bytes)"
            ),
            Self::BadShape {
                event_type,
                path,
                len,
            } => {
                let t = event_type
                    .as_ref()
                    .map_or_else(|| "none".to_owned(), ToString::to_string);
                let path = if path.is_empty() { "." } else { path };
                write!(
                    f,
                    "malformed openai stream event: bad shape at `{path}` (type `{t}`, {len} bytes)"
                )
            }
        }
    }
}

/// True if `key` matches `^[a-z_][a-z0-9_]{0,63}$`.
fn is_field_name(key: &str) -> bool {
    let b = key.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && matches!(b[0], b'a'..=b'z' | b'_')
        && b[1..]
            .iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

/// Render a field-name segment, or `{}` when it is not a field name.
fn name_segment(name: &str) -> String {
    if is_field_name(name) {
        format!(".{name}")
    } else {
        ".{}".to_owned()
    }
}

/// Render a serde path without any payload text.
///
/// serde_path_to_error reports struct fields and map keys the same way. A
/// real map key that matches the field-name rule is therefore shown. Today no
/// Chat chunk type has a map, and Responses paths are top-level only.
fn render_path(path: &serde_path_to_error::Path) -> String {
    let mut out = String::new();
    for seg in path.iter() {
        match seg {
            Segment::Seq { index } => out.push_str(&format!("[{index}]")),
            Segment::Map { key } => out.push_str(&name_segment(key)),
            Segment::Enum { variant } => out.push_str(&name_segment(variant)),
            Segment::Unknown => out.push_str(".?"),
        }
    }
    out.strip_prefix('.').map_or(out.clone(), str::to_owned)
}

/// Find the top-level field that causes `original`, an error text that this
/// function only compares and never stores or returns.
///
/// Removing a correct field leaves the error unchanged. Removing the faulty
/// field changes it. This finds the first level only.
fn locate_field<T: DeserializeOwned>(value: &Value, original: &str) -> Option<String> {
    if let Some(rest) = original.strip_prefix("missing field `") {
        let name = rest.split('`').next()?;
        return is_field_name(name).then(|| name.to_owned());
    }
    let obj = value.as_object()?;
    obj.keys()
        .filter(|k| k.as_str() != "type" && is_field_name(k))
        .take(MAX_PROBED_KEYS)
        .find(|k| {
            let mut copy = obj.clone();
            copy.remove(k.as_str());
            match serde_json::from_value::<T>(Value::Object(copy)) {
                Ok(_) => true,
                Err(e) => {
                    let text = e.to_string();
                    // Removing the faulty required field gives "missing field
                    // `k`". Any other changed missing-field error is noise.
                    text != original
                        && (!text.starts_with("missing field `")
                            || text.starts_with(&format!("missing field `{k}`")))
                }
            }
        })
        .cloned()
}

/// Upper bound on the keys that `locate_field` probes. Each probe clones the
/// object and parses it again, so an event with many keys must not make the
/// cost grow without limit.
const MAX_PROBED_KEYS: usize = 64;

/// Parse one SSE `data:` string as JSON, without keeping any payload text.
pub(crate) fn parse_json(data: &str) -> Result<Value, ParseFailure> {
    serde_json::from_str(data).map_err(|_| ParseFailure::NotJson { len: data.len() })
}

/// Parse one SSE `data:` string as `T`, without keeping any payload text.
///
/// The Chat loop now uses the two steps `parse_json` and `parse_value`. Only
/// the tests use this one-step form.
#[cfg(test)]
pub(crate) fn parse_event<T: DeserializeOwned>(data: &str) -> Result<T, ParseFailure> {
    parse_value(parse_json(data)?, data.len())
}

/// Parse a JSON value as `T`, without keeping any payload text.
///
/// `len` is the byte length of the original data. It goes into each failure.
pub(crate) fn parse_value<T: DeserializeOwned>(
    value: Value,
    len: usize,
) -> Result<T, ParseFailure> {
    let raw_type = value.get("type").and_then(Value::as_str);
    let event_type = raw_type.map(SafeType::new);
    match serde_path_to_error::deserialize::<_, T>(&value) {
        Ok(v) => Ok(v),
        Err(err) => {
            if let (Some(t), Some(raw)) = (&event_type, raw_type) {
                let probe = serde_json::from_value::<T>(json!({ "type": raw }));
                if probe
                    .err()
                    .is_some_and(|e| e.to_string().starts_with("unknown variant"))
                {
                    return Err(ParseFailure::UnknownType {
                        event_type: t.clone(),
                        len,
                    });
                }
            }
            let mut path = render_path(err.path());
            if path.is_empty() && event_type.is_some() {
                // serde buffers the fields of an internally tagged enum, so
                // the tracked path is empty. Find the top-level field instead.
                if let Some(field) = locate_field::<T>(&value, &err.inner().to_string()) {
                    path = field;
                }
            }
            Err(ParseFailure::BadShape {
                event_type,
                path,
                len,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_openai::types::chat::CreateChatCompletionStreamResponse;
    use async_openai::types::responses::ResponseStreamEvent;
    use std::collections::HashMap;

    fn clean(f: &ParseFailure) {
        assert!(!f.to_string().contains("SMA893_SENTINEL"));
        assert!(!format!("{f:?}").contains("SMA893_SENTINEL"));
    }

    #[test]
    fn parse_json_not_json() {
        assert_eq!(
            parse_json("{x").unwrap_err(),
            ParseFailure::NotJson { len: 2 }
        );
    }

    #[test]
    fn parse_value_uses_given_len() {
        let v = parse_json(r#"{"type":"response.sma901_new"}"#).unwrap();
        let f = parse_value::<ResponseStreamEvent>(v, 999).unwrap_err();
        assert!(
            matches!(f, ParseFailure::UnknownType { len: 999, .. }),
            "{f:?}"
        );
    }

    #[test]
    fn parse_event_equals_the_two_steps() {
        let data = r#"{"type":"response.output_text.delta","delta":7}"#;
        let a = parse_event::<ResponseStreamEvent>(data).unwrap_err();
        let b =
            parse_value::<ResponseStreamEvent>(parse_json(data).unwrap(), data.len()).unwrap_err();
        assert_eq!(a, b);
    }

    fn chat(created: &str, content: &str) -> String {
        format!(
            r#"{{"id":"x","object":"chat.completion.chunk","created":{created},"model":"gpt-4o","choices":[{{"index":0,"delta":{{"role":"assistant","content":{content}}}}}]}}"#
        )
    }

    #[test]
    fn not_json_is_not_json() {
        let data = "SMA893_SENTINEL_1 not json";
        let f = parse_event::<CreateChatCompletionStreamResponse>(data).unwrap_err();
        assert_eq!(f, ParseFailure::NotJson { len: data.len() });
        assert_eq!(f.kind(), "not_json");
        clean(&f);
    }

    #[test]
    fn lone_surrogate_is_not_json() {
        let data = r#"{"x":"SMA893_SENTINEL_2 \ud83d"}"#;
        let f = parse_event::<CreateChatCompletionStreamResponse>(data).unwrap_err();
        assert!(matches!(f, ParseFailure::NotJson { .. }));
        clean(&f);
    }

    #[test]
    fn chat_wrong_type_has_path() {
        let data = chat(r#""SMA893_SENTINEL_3""#, r#""hi""#);
        let f = parse_event::<CreateChatCompletionStreamResponse>(&data).unwrap_err();
        match &f {
            ParseFailure::BadShape {
                event_type, path, ..
            } => {
                assert_eq!(path, "created");
                assert!(event_type.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(f.kind(), "bad_shape");
        assert!(f.to_string().starts_with("malformed openai stream event:"));
        clean(&f);
    }

    /// A `type` string in a Chat frame is payload. The Chat backend strips
    /// it, so a lowercase, safe-name value never reaches the text.
    #[test]
    fn chat_frame_type_is_removed() {
        let sentinel = "sma893_chat_type_sentinel";
        let data = format!(r#"{{"type":"{sentinel}","created":"x"}}"#);
        let f = parse_event::<CreateChatCompletionStreamResponse>(&data)
            .unwrap_err()
            .without_event_type();
        assert!(matches!(
            f,
            ParseFailure::BadShape {
                event_type: None,
                ..
            }
        ));
        assert!(!f.to_string().contains(sentinel));
        assert!(!format!("{f:?}").contains(sentinel));
        assert!(!f.to_model_error().to_string().contains(sentinel));
    }

    #[test]
    fn chat_nested_path() {
        let data = chat("1", "7");
        let f = parse_event::<CreateChatCompletionStreamResponse>(&data).unwrap_err();
        match &f {
            ParseFailure::BadShape { path, .. } => assert_eq!(path, "choices[0].delta.content"),
            other => panic!("unexpected {other:?}"),
        }
        clean(&f);
    }

    #[test]
    fn responses_unknown_type() {
        let data = r#"{"type":"response.sma893_unknown","x":"SMA893_SENTINEL_4"}"#;
        let f = parse_event::<ResponseStreamEvent>(data).unwrap_err();
        assert!(matches!(f, ParseFailure::UnknownType { .. }));
        assert_eq!(f.kind(), "unknown_type");
        let text = f.to_string();
        assert!(text.contains("response.sma893_unknown"));
        assert!(!text.contains("response.created"));
        clean(&f);
    }

    #[test]
    fn responses_bad_shape_known_type() {
        let data = r#"{"type":"response.output_text.delta","sequence_number":1,"item_id":"SMA893_SENTINEL_5","output_index":0,"content_index":0,"delta":7}"#;
        let f = parse_event::<ResponseStreamEvent>(data).unwrap_err();
        match &f {
            ParseFailure::BadShape {
                event_type, path, ..
            } => {
                assert_eq!(path, "delta");
                assert_eq!(
                    event_type.as_ref().unwrap().to_string(),
                    "response.output_text.delta"
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        clean(&f);
    }

    #[test]
    fn unsafe_type_is_invalid() {
        let data = "{\"type\":\"Bad Type\\nSMA893_SENTINEL_6\"}";
        let f = parse_event::<ResponseStreamEvent>(data).unwrap_err();
        match &f {
            ParseFailure::UnknownType { event_type, .. } => {
                assert_eq!(event_type.to_string(), "invalid");
            }
            other => panic!("unexpected {other:?}"),
        }
        clean(&f);
    }

    #[test]
    fn map_key_that_is_not_a_field_name_is_hidden() {
        let data = r#"{"SMA893_SENTINEL_7":"x"}"#;
        let f = parse_event::<HashMap<String, u32>>(data).unwrap_err();
        match &f {
            ParseFailure::BadShape { path, .. } => assert_eq!(path, "{}"),
            other => panic!("unexpected {other:?}"),
        }
        clean(&f);
    }

    #[test]
    fn missing_field_names_the_missing_field() {
        let data = r#"{"type":"response.output_text.delta","sequence_number":1,"item_id":"SMA893_SENTINEL_8","output_index":0,"content_index":0}"#;
        let f = parse_event::<ResponseStreamEvent>(data).unwrap_err();
        match &f {
            ParseFailure::BadShape { path, .. } => assert_eq!(path, "delta"),
            other => panic!("unexpected {other:?}"),
        }
        clean(&f);
    }

    #[test]
    fn sentinel_as_bad_value_is_hidden() {
        let data = r#"{"type":"response.output_text.delta","sequence_number":1,"item_id":"msg_01","output_index":0,"content_index":0,"delta":{"x":"SMA893_SENTINEL_5b"}}"#;
        let f = parse_event::<ResponseStreamEvent>(data).unwrap_err();
        match &f {
            ParseFailure::BadShape { path, .. } => assert_eq!(path, "delta"),
            other => panic!("unexpected {other:?}"),
        }
        clean(&f);
    }

    #[test]
    fn many_keys_still_finish() {
        // The faulty field `sequence_number` sorts after the first 64 probed
        // keys (`a00000`..), so the probe cap stops the search: no path found.
        let mut obj = serde_json::Map::new();
        obj.insert("type".into(), "response.output_text.delta".into());
        obj.insert("item_id".into(), "msg_01".into());
        obj.insert("output_index".into(), 0.into());
        obj.insert("content_index".into(), 0.into());
        obj.insert("delta".into(), "ok".into());
        obj.insert("sequence_number".into(), "bad".into());
        for i in 0..10_000 {
            obj.insert(format!("a{i:05}"), i.into());
        }
        let data = Value::Object(obj).to_string();
        let f = parse_event::<ResponseStreamEvent>(&data).unwrap_err();
        match f {
            ParseFailure::BadShape { path, .. } => assert_eq!(path, ""),
            other => panic!("expected BadShape, got {other:?}"),
        }
    }

    #[test]
    fn valid_unicode_escape_pair_parses() {
        let data = chat("1", r#""😀""#);
        let ok = parse_event::<CreateChatCompletionStreamResponse>(&data).unwrap();
        assert_eq!(ok.choices[0].delta.content.as_deref(), Some("\u{1F600}"));
    }

    #[test]
    fn valid_events_parse() {
        let data = chat("1", r#""hello""#);
        parse_event::<CreateChatCompletionStreamResponse>(&data).unwrap();
        let data = r#"{"type":"response.output_text.delta","sequence_number":1,"item_id":"msg_01","output_index":0,"content_index":0,"delta":"Hello"}"#;
        parse_event::<ResponseStreamEvent>(data).unwrap();
    }
}
