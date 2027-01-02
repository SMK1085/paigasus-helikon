//! Map Google API HTTP errors onto core `ModelError` variants.

use std::borrow::Cow;

use paigasus_helikon_core::ModelError;
use serde_json::Value;

use crate::error_body::not_read_text;

/// Classify a Google API error into a core [`ModelError`].
///
/// `status` is the HTTP status. It is `None` when an in-stream error has no
/// usable status.
/// `status_field` is the JSON `error.status` string (for example
/// `RESOURCE_EXHAUSTED`). `message` is `error.message`. `details` is
/// `error.details`.
///
/// A `BILLING_DISABLED` reason with the domain `googleapis.com` in `details`
/// gives `QuotaExceeded`. The check runs before the status match and does not
/// depend on the status.
pub(crate) fn classify(
    status: Option<u16>,
    status_field: Option<&str>,
    message: &str,
    details: Option<&serde_json::Value>,
    retry_after_ms: Option<u64>,
) -> ModelError {
    if details.is_some_and(has_billing_disabled) {
        return ModelError::QuotaExceeded {
            message: message.to_owned(),
        };
    }
    let Some(status) = status else {
        return ModelError::Other(match status_field {
            Some(f) => anyhow::anyhow!("gemini stream error {f}: {message}"),
            None => anyhow::anyhow!("gemini stream error: {message}"),
        });
    };
    match status {
        429 => ModelError::RateLimited { retry_after_ms },
        500 | 502 | 503 | 504 => ModelError::Unavailable,
        401 | 403 => ModelError::Refused {
            reason: message.to_owned(),
        },
        400 => {
            let lc = message.to_ascii_lowercase();
            if lc.contains("token count")
                || (lc.contains("maximum") && lc.contains("context"))
                || (lc.contains("exceeds") && lc.contains("token"))
            {
                ModelError::ContextLengthExceeded
            } else {
                ModelError::Other(anyhow::anyhow!(
                    "gemini {}: {message}",
                    status_field.unwrap_or("INVALID_ARGUMENT")
                ))
            }
        }
        _ => ModelError::Other(anyhow::anyhow!(
            "gemini http {status} {}: {message}",
            status_field.unwrap_or("")
        )),
    }
}

/// Map a non-2xx HTTP response body.
///
/// `body` is the body, or the reason that the read stopped (`timeout`,
/// `too_large` or `read_error`). A body that is read is parsed as a Google
/// error object. A body that is not read maps from the status alone. At 400
/// the result is `Other` with a fixed text that names the reason. Each other
/// status goes to [`classify`] with the text from `not_read_text`, with no
/// status field and no details.
pub(crate) fn classify_http(
    status: u16,
    body: Result<&[u8], &'static str>,
    retry_after_ms: Option<u64>,
) -> ModelError {
    let body = match body {
        Ok(bytes) => bytes,
        Err(reason) if status == 400 => {
            return ModelError::Other(anyhow::anyhow!(
                "gemini http 400: error body not read ({reason})"
            ));
        }
        Err(reason) => {
            return classify(
                Some(status),
                None,
                &not_read_text(status, reason),
                None,
                retry_after_ms,
            );
        }
    };
    match serde_json::from_slice::<Value>(body) {
        Ok(v) => match v.get("error") {
            Some(error) => {
                let f = error_fields(error);
                classify(
                    Some(status),
                    f.status,
                    &f.message,
                    f.details,
                    retry_after_ms,
                )
            }
            None => classify(Some(status), None, "", None, retry_after_ms),
        },
        Err(_) => classify(
            Some(status),
            None,
            &String::from_utf8_lossy(body),
            None,
            retry_after_ms,
        ),
    }
}

/// Classify the `error` object of an in-stream error event.
///
/// The status is `error.code` if it is an integer from 400 to 599. If not, it
/// comes from `error.status` (for example `UNAVAILABLE` gives 503). If neither
/// is usable, the status is `None`. An in-stream error has no `Retry-After`.
pub(crate) fn classify_in_stream(error: &Value) -> ModelError {
    let f = error_fields(error);
    let from_code = error
        .get("code")
        .and_then(Value::as_u64)
        .filter(|c| (400..=599).contains(c))
        .and_then(|c| u16::try_from(c).ok());
    let status = from_code.or_else(|| match f.status? {
        "INVALID_ARGUMENT" => Some(400),
        "UNAUTHENTICATED" => Some(401),
        "PERMISSION_DENIED" => Some(403),
        "RESOURCE_EXHAUSTED" => Some(429),
        "INTERNAL" => Some(500),
        "UNAVAILABLE" => Some(503),
        "DEADLINE_EXCEEDED" => Some(504),
        _ => None,
    });
    classify(status, f.status, &f.message, f.details, None)
}

/// The `status`, `message` and `details` of a Google `error` object.
struct ErrorFields<'a> {
    status: Option<&'a str>,
    message: Cow<'a, str>,
    details: Option<&'a Value>,
}

/// Read the `status`, `message` and `details` of an `error` object.
///
/// An empty `status` is `None`. Without a string `message`, the message is
/// the JSON text of `error`.
fn error_fields(error: &Value) -> ErrorFields<'_> {
    ErrorFields {
        status: error
            .get("status")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty()),
        message: match error.get("message").and_then(Value::as_str) {
            Some(m) => Cow::Borrowed(m),
            None => Cow::Owned(error.to_string()),
        },
        details: error.get("details"),
    }
}

/// True when `details` is an array with an `ErrorInfo`-style entry whose
/// `reason` is `BILLING_DISABLED` and whose `domain` is `googleapis.com`.
/// Any other shape gives false.
fn has_billing_disabled(details: &Value) -> bool {
    details.as_array().is_some_and(|entries| {
        entries.iter().any(|e| {
            e.get("reason").and_then(Value::as_str) == Some("BILLING_DISABLED")
                && e.get("domain").and_then(Value::as_str) == Some("googleapis.com")
        })
    })
}

/// Parse an integer-seconds `Retry-After` header into milliseconds.
pub(crate) fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(|s| s.saturating_mul(1000))
}

/// Make a `Transport` error from a reqwest error. The text holds no URL.
///
/// The Anthropic, LiteLLM and OpenAI crates each have a copy of this function. Keep the texts the same in all four.
pub(crate) fn transport_error(e: reqwest::Error) -> ModelError {
    // Read the category first, because `without_url` consumes the error.
    let category = if e.is_builder() {
        Some("the request could not be built; if base_url is set, check that it starts with http:// or https://")
    } else if e.is_timeout() {
        Some("timeout")
    } else if e.is_connect() {
        Some("connection error")
    } else {
        None
    };
    let mut text = e.without_url().to_string();
    if let Some(category) = category {
        text.push_str(": ");
        text.push_str(category);
    }
    ModelError::Transport(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::{json, Value};

    // HAND-AUTHORED, not captured. The shape follows the `BILLING_DISABLED`
    // comment in `google/api/error_reason.proto` (googleapis): reason
    // `BILLING_DISABLED`, domain `googleapis.com`, in a `google.rpc.ErrorInfo`
    // entry of `error.details`. The `Help` entry and the `metadata` keys are
    // an assumed realistic envelope.
    fn details(reason: &str, domain: &str) -> Value {
        json!([
            {"@type": "type.googleapis.com/google.rpc.Help", "links": []},
            {
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                "reason": reason,
                "domain": domain,
                "metadata": {
                    "consumer": "projects/123",
                    "service": "aiplatform.googleapis.com"
                }
            }
        ])
    }

    #[test]
    fn billing_disabled_maps_to_quota_exceeded() {
        let d = details("BILLING_DISABLED", "googleapis.com");
        for (status, field) in [(403u16, "PERMISSION_DENIED"), (429, "RESOURCE_EXHAUSTED")] {
            let e = classify(Some(status), Some(field), "billing off", Some(&d), None);
            match e {
                ModelError::QuotaExceeded { message } => assert_eq!(message, "billing off"),
                other => panic!("status {status}: {other:?}"),
            }
        }
    }

    #[test]
    fn other_reason_or_domain_stays_refused() {
        for d in [
            details("SERVICE_DISABLED", "googleapis.com"),
            details("BILLING_DISABLED", "example.com"),
        ] {
            let e = classify(Some(403), Some("PERMISSION_DENIED"), "no", Some(&d), None);
            assert!(matches!(e, ModelError::Refused { .. }), "{e:?}");
        }
    }

    #[test]
    fn odd_details_are_ignored() {
        let bare = json!({
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            "reason": "BILLING_DISABLED",
            "domain": "googleapis.com"
        });
        for d in [
            Value::Null,
            json!({}),
            json!("x"),
            json!([1, null, "x"]),
            bare,
        ] {
            let e = classify(Some(403), Some("PERMISSION_DENIED"), "no", Some(&d), None);
            assert!(matches!(e, ModelError::Refused { .. }), "{d}: {e:?}");
        }
    }

    #[test]
    fn quota_failure_429_stays_rate_limited() {
        // HAND-AUTHORED, not captured. Shape from `google.rpc.QuotaFailure`
        // in `google/rpc/error_details.proto`.
        let d = json!([{"@type": "type.googleapis.com/google.rpc.QuotaFailure", "violations": []}]);
        let e = classify(
            Some(429),
            Some("RESOURCE_EXHAUSTED"),
            "quota",
            Some(&d),
            Some(1000),
        );
        assert!(matches!(
            e,
            ModelError::RateLimited {
                retry_after_ms: Some(1000)
            }
        ));
    }

    #[test]
    fn http_body_that_is_not_json_keeps_the_raw_text() {
        match classify_http(403, Ok(b"<html>no</html>"), None) {
            ModelError::Refused { reason } => assert_eq!(reason, "<html>no</html>"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn http_body_without_an_error_key_maps_by_status() {
        assert!(matches!(
            classify_http(503, Ok(b"{}"), None),
            ModelError::Unavailable
        ));
        match classify_http(403, Ok(b"{}"), None) {
            ModelError::Refused { reason } => assert_eq!(reason, ""),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn http_body_with_billing_disabled_is_quota_exceeded() {
        let body = json!({"error": {
            "code": 403,
            "status": "PERMISSION_DENIED",
            "message": "billing off",
            "details": details("BILLING_DISABLED", "googleapis.com"),
        }});
        let bytes = serde_json::to_vec(&body).unwrap();
        assert!(matches!(
            classify_http(403, Ok(&bytes), None),
            ModelError::QuotaExceeded { .. }
        ));
    }

    #[test]
    fn unread_body_maps_from_the_status() {
        let text = |s: u16| format!("error body not read (http {s}, timeout)");
        match classify_http(400, Err("timeout"), Some(7000)) {
            ModelError::Other(e) => {
                assert_eq!(
                    e.to_string(),
                    "gemini http 400: error body not read (timeout)"
                );
            }
            other => panic!("expected Other, got {other:?}"),
        }
        for status in [401u16, 403] {
            match classify_http(status, Err("timeout"), Some(7000)) {
                ModelError::Refused { reason } => assert_eq!(reason, text(status)),
                other => panic!("status {status}: expected Refused, got {other:?}"),
            }
        }
        match classify_http(429, Err("timeout"), Some(7000)) {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, Some(7000)),
            other => panic!("expected RateLimited, got {other:?}"),
        }
        for status in [500u16, 502, 503, 504] {
            assert!(
                matches!(
                    classify_http(status, Err("timeout"), Some(7000)),
                    ModelError::Unavailable
                ),
                "status {status}"
            );
        }
        for status in [304u16, 402, 404, 413, 501, 529] {
            match classify_http(status, Err("timeout"), Some(7000)) {
                ModelError::Other(e) => {
                    assert!(
                        e.to_string().contains(&text(status)),
                        "status {status}: {e}"
                    );
                }
                other => panic!("status {status}: expected Other, got {other:?}"),
            }
        }
    }

    #[test]
    fn error_fields_defaults() {
        let e = json!({"status": "", "code": 1});
        let f = error_fields(&e);
        assert_eq!(f.status, None);
        assert_eq!(f.message, e.to_string());
        assert!(f.details.is_none());
    }

    #[test]
    fn stream_error_without_status_is_other() {
        let e = classify(None, Some("INTERNAL"), "boom", None, None);
        assert_eq!(e.to_string(), "gemini stream error INTERNAL: boom");
    }

    #[test]
    fn in_stream_status_comes_from_code_then_status() {
        use std::mem::discriminant as d;
        let unavailable = ModelError::Unavailable;
        let rate = ModelError::RateLimited {
            retry_after_ms: None,
        };
        let refused = ModelError::Refused {
            reason: String::new(),
        };
        let other = ModelError::Other(anyhow::anyhow!("x"));
        let cases: Vec<(Value, &ModelError)> = vec![
            (json!({"code": 503}), &unavailable),
            (
                json!({"code": "503", "status": "UNAVAILABLE"}),
                &unavailable,
            ),
            (json!({"code": 200, "status": "RESOURCE_EXHAUSTED"}), &rate),
            (json!({"status": "INVALID_ARGUMENT"}), &other),
            (json!({"status": "UNAUTHENTICATED"}), &refused),
            (json!({"status": "PERMISSION_DENIED"}), &refused),
            (json!({"status": "RESOURCE_EXHAUSTED"}), &rate),
            (json!({"status": "INTERNAL"}), &unavailable),
            (json!({"status": "UNAVAILABLE"}), &unavailable),
            (json!({"status": "DEADLINE_EXCEEDED"}), &unavailable),
        ];
        for (error, want) in cases {
            let got = classify_in_stream(&error);
            assert_eq!(d(&got), d(want), "{error}: {got:?}");
        }
        match classify_in_stream(&json!({"status": "ABORTED", "message": "m"})) {
            ModelError::Other(e) => {
                let t = e.to_string();
                assert!(t.contains("ABORTED") && t.contains('m'), "{t}");
            }
            other => panic!("{other:?}"),
        }
        match classify_in_stream(&json!({"message": "m"})) {
            ModelError::Other(e) => assert_eq!(e.to_string(), "gemini stream error: m"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn in_stream_error_without_fields_is_other() {
        assert!(matches!(
            classify_in_stream(&json!({})),
            ModelError::Other(_)
        ));
        match classify_in_stream(&json!("boom")) {
            ModelError::Other(e) => assert!(e.to_string().contains("boom"), "{e}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn http_and_stream_paths_agree() {
        // HAND-AUTHORED, not captured. The bodies follow the Google API error
        // envelope (`error.code`, `error.message`, `error.status`,
        // `error.details`). The billing body uses the `ErrorInfo` shape from
        // `google/api/error_reason.proto`.
        let bodies: Vec<(u16, Value)> = vec![
            (
                400,
                json!({"error": {"code": 400, "status": "INVALID_ARGUMENT",
                    "message": "input token count exceeds the maximum"}}),
            ),
            (
                401,
                json!({"error": {"code": 401, "status": "UNAUTHENTICATED", "message": "no"}}),
            ),
            (
                403,
                json!({"error": {"code": 403, "status": "PERMISSION_DENIED", "message": "no"}}),
            ),
            (
                403,
                json!({"error": {"code": 403, "status": "PERMISSION_DENIED",
                    "message": "billing off",
                    "details": details("BILLING_DISABLED", "googleapis.com")}}),
            ),
            (
                429,
                json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": "q"}}),
            ),
            (
                500,
                json!({"error": {"code": 500, "status": "INTERNAL", "message": "i"}}),
            ),
            (
                503,
                json!({"error": {"code": 503, "status": "UNAVAILABLE", "message": "u"}}),
            ),
            (
                404,
                json!({"error": {"code": 404, "status": "NOT_FOUND", "message": "n"}}),
            ),
        ];
        for (code, body) in bodies {
            let http = classify_http(code, Ok(&serde_json::to_vec(&body).unwrap()), None);
            let stream = classify_in_stream(&body["error"]);
            assert_eq!(
                std::mem::discriminant(&http),
                std::mem::discriminant(&stream),
                "{code}: http {http:?}, stream {stream:?}"
            );
        }
    }

    #[test]
    fn rate_limited_429_carries_retry_after() {
        let e = classify(
            Some(429),
            Some("RESOURCE_EXHAUSTED"),
            "quota",
            None,
            Some(7000),
        );
        assert!(matches!(
            e,
            ModelError::RateLimited {
                retry_after_ms: Some(7000)
            }
        ));
    }

    #[test]
    fn unavailable_500_502_503_504() {
        for s in [500u16, 502, 503, 504] {
            assert!(
                matches!(
                    classify(Some(s), None, "x", None, None),
                    ModelError::Unavailable
                ),
                "status {s}"
            );
        }
    }

    #[test]
    fn forbidden_and_unauthenticated_are_refused() {
        assert!(matches!(
            classify(Some(403), Some("PERMISSION_DENIED"), "no", None, None),
            ModelError::Refused { .. }
        ));
        assert!(matches!(
            classify(Some(401), Some("UNAUTHENTICATED"), "no", None, None),
            ModelError::Refused { .. }
        ));
    }

    #[test]
    fn context_overflow_400() {
        let e = classify(
            Some(400),
            Some("INVALID_ARGUMENT"),
            "input token count exceeds the maximum",
            None,
            None,
        );
        assert!(matches!(e, ModelError::ContextLengthExceeded));
    }

    #[test]
    fn other_400_is_other() {
        assert!(matches!(
            classify(Some(400), Some("INVALID_ARGUMENT"), "bad field", None, None),
            ModelError::Other(_)
        ));
    }

    #[test]
    fn retry_after_header_seconds_to_ms() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(reqwest::header::RETRY_AFTER, "3".parse().unwrap());
        assert_eq!(parse_retry_after_ms(&h), Some(3000));
        assert_eq!(
            parse_retry_after_ms(&reqwest::header::HeaderMap::new()),
            None
        );
    }

    #[tokio::test]
    async fn transport_error_has_no_url_and_names_a_builder_error() {
        // No scheme: the user name is read as the scheme.
        let e = reqwest::Client::new()
            .post("user:SECRET@secret-host.example:4000/v1")
            .send()
            .await
            .unwrap_err();
        let out = transport_error(e).to_string();
        assert!(!out.to_lowercase().contains("secret"), "{out}");
        assert!(!out.contains("for url"), "{out}");
        assert!(
            out.contains("check that it starts with http:// or https://"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn transport_error_names_a_connection_error() {
        // Port 1, not a dropped port: a parallel test's server can reuse a freed one.
        let e = reqwest::Client::new()
            .post("http://127.0.0.1:1/SECRET-path")
            .send()
            .await
            .unwrap_err();
        let out = transport_error(e).to_string();
        assert!(!out.to_lowercase().contains("secret"), "{out}");
        assert!(!out.contains("for url"), "{out}");
        assert!(!out.contains("127.0.0.1"), "{out}");
        assert!(out.contains("connection error"), "{out}");
    }

    #[tokio::test]
    async fn transport_error_names_a_timeout() {
        // The listener stays open and never accepts, so no response comes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/SECRET-path", listener.local_addr().unwrap());
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(50))
            .build()
            .unwrap();
        let e = client.post(url).send().await.unwrap_err();
        let out = transport_error(e).to_string();
        assert!(out.contains("timeout"), "{out}");
        assert!(!out.contains("connection error"), "{out}");
        assert!(!out.to_lowercase().contains("secret"), "{out}");
        assert!(!out.contains("for url"), "{out}");
        assert!(!out.contains("127.0.0.1"), "{out}");
    }
}
