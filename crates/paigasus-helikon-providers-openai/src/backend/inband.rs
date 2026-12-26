//! Read an in-band error object from a stream (SMA-902, SMA-983).
//!
//! The server can send an error object inside a Chat Completions chunk or as a
//! Responses `error` event, after the HTTP status line. This read is tolerant
//! on purpose (spec decision 3), and the HTTP error path uses it too. It takes
//! `code` as a string or an integer. It treats a `message` that is not a string
//! as empty. It ignores all other keys, and it never fails.

use paigasus_helikon_core::ModelError;
use serde_json::{Map, Value};

use crate::error::{classify_api_error, inband_status, read_error_fields, ErrorOrigin};

/// Map an in-band error object to a [`ModelError`].
///
/// Reads `message` (a string, else empty), `type` (a string) and `code` (a
/// string, else an unsigned integer as a decimal string). The status comes
/// from `inband_status`.
pub(crate) fn map_inband_error(error: &Map<String, Value>) -> ModelError {
    let fields = read_error_fields(error);
    let code = fields.code.as_deref();
    let ty = fields.ty.as_deref();
    let message = fields.message.as_str();
    classify_api_error(
        ErrorOrigin::Stream(inband_status(code, ty)),
        code,
        ty,
        message,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::transport::map_error_status;
    use crate::error::model_error_kind;
    use reqwest::header::HeaderMap;

    fn obj(json: &str) -> Map<String, Value> {
        match serde_json::from_str::<Value>(json).unwrap() {
            Value::Object(m) => m,
            other => panic!("not an object: {other}"),
        }
    }

    fn other_text(e: ModelError) -> String {
        match e {
            ModelError::Other(err) => err.to_string(),
            other => panic!("expected Other, got {other:?}"),
        }
    }

    #[test]
    fn tolerant_read() {
        match map_inband_error(&obj(r#"{"message":"m","code":401}"#)) {
            ModelError::Refused { reason } => assert_eq!(reason, "m"),
            other => panic!("expected Refused, got {other:?}"),
        }
        let t = other_text(map_inband_error(&obj(r#"{"message":"m","code":400}"#)));
        assert!(t.contains("[400 Bad Request]"), "{t}");
        match map_inband_error(&obj(r#"{"message":7,"code":"401"}"#)) {
            ModelError::Refused { reason } => assert_eq!(reason, ""),
            other => panic!("expected Refused, got {other:?}"),
        }
        let t = other_text(map_inband_error(&obj(
            r#"{"message":"m","type":5,"code":null,"param":{}}"#,
        )));
        assert_eq!(t, "openai stream error: m");
        let t = other_text(map_inband_error(&obj("{}")));
        assert_eq!(t, "openai stream error: ");
        let t = other_text(map_inband_error(&obj(
            r#"{"message":"m","provider_specific_fields":{"a":1},"object":"error"}"#,
        )));
        assert_eq!(t, "openai stream error: m");
    }

    /// The two paths give the same variant, with two exceptions.
    ///
    /// The first is a 400, 401, 403, 404 or 413 that is not an account limit,
    /// a context-length error or a content filter. An HTTP status of that list
    /// gives `Rejected`. An in-band error keeps `Refused` or `Other`, because
    /// the server already accepted the request. The Anthropic provider makes
    /// the same split.
    ///
    /// The second is the type `api_error`. Only an in-band error gives
    /// `Unavailable` for it. An HTTP answer maps by its status.
    #[test]
    fn parity_with_http_path() {
        let rows: &[(&str, &str, &str)] = &[
            (
                r#"{"message":"m","code":"429"}"#,
                "rate_limited",
                "rate_limited",
            ),
            (
                r#"{"message":"m","code":"500"}"#,
                "unavailable",
                "unavailable",
            ),
            (
                r#"{"message":"m","code":"503"}"#,
                "unavailable",
                "unavailable",
            ),
            (r#"{"message":"m","code":"401"}"#, "refused", "rejected"),
            (r#"{"message":"m","code":"403"}"#, "refused", "rejected"),
            (r#"{"message":"m","code":"400"}"#, "other", "rejected"),
            (r#"{"message":"m","code":"404"}"#, "other", "rejected"),
            (r#"{"message":"m","code":"413"}"#, "other", "rejected"),
            (
                r#"{"message":"m","type":"api_error","code":"400"}"#,
                "unavailable",
                "rejected",
            ),
            (
                r#"{"message":"m","type":"api_error","code":"401"}"#,
                "unavailable",
                "rejected",
            ),
            (
                r#"{"message":"m","type":"api_error","code":"422"}"#,
                "unavailable",
                "other",
            ),
            (
                r#"{"message":"m","type":"content_filter","code":"500"}"#,
                "unavailable",
                "unavailable",
            ),
            (
                r#"{"message":"m","type":"content_filter","code":"429"}"#,
                "rate_limited",
                "rate_limited",
            ),
            (
                r#"{"message":"m","type":"server_error","code":"context_length_exceeded"}"#,
                "unavailable",
                "unavailable",
            ),
            (
                r#"{"message":"m","type":"throttling_error","code":null}"#,
                "rate_limited",
                "rate_limited",
            ),
            (
                r#"{"message":"m","type":"authentication_error","code":null}"#,
                "refused",
                "rejected",
            ),
            (
                r#"{"message":"m","type":"invalid_request_error","param":"messages","code":"400"}"#,
                "other",
                "rejected",
            ),
            (
                r#"{"message":"m","code":"insufficient_quota","type":"insufficient_quota"}"#,
                "quota_exceeded",
                "quota_exceeded",
            ),
            (
                r#"{"message":"m","code":"insufficient_quota"}"#,
                "quota_exceeded",
                "quota_exceeded",
            ),
            (
                r#"{"message":"m","code":"billing_not_active","type":"billing_not_active"}"#,
                "quota_exceeded",
                "quota_exceeded",
            ),
            (
                r#"{"message":"m","code":"billing_not_active"}"#,
                "quota_exceeded",
                "quota_exceeded",
            ),
            (
                r#"{"message":"m","code":"billing_hard_limit_reached"}"#,
                "quota_exceeded",
                "quota_exceeded",
            ),
            (
                r#"{"message":"m","code":"402"}"#,
                "quota_exceeded",
                "quota_exceeded",
            ),
        ];
        for (e, stream_kind, http_kind) in rows {
            let map = obj(e);
            let code = map.get("code").and_then(Value::as_str);
            let ty = map.get("type").and_then(Value::as_str);
            let status = inband_status(code, ty).unwrap_or_else(|| panic!("no status for {e}"));
            let stream = map_inband_error(&map);
            let http = map_error_status(
                status,
                &HeaderMap::new(),
                Ok(format!("{{\"error\":{e}}}").as_bytes()),
            );
            assert_eq!(
                model_error_kind(&stream),
                *stream_kind,
                "stream kind for {e}"
            );
            assert_eq!(model_error_kind(&http), *http_kind, "http kind for {e}");
        }
    }
}
