//! Map Google API HTTP errors onto core `ModelError` variants.

use std::borrow::Cow;

use paigasus_helikon_core::ModelError;
use serde_json::Value;

/// Classify a Google API error into a core [`ModelError`].
///
/// `status` is the HTTP status, or `None` for an error inside a stream.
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
        return ModelError::Other(anyhow::anyhow!(
            "gemini stream error {}: {message}",
            status_field.unwrap_or("")
        ));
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
pub(crate) fn classify_http(status: u16, body: &[u8], retry_after_ms: Option<u64>) -> ModelError {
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
        match classify_http(403, b"<html>no</html>", None) {
            ModelError::Refused { reason } => assert_eq!(reason, "<html>no</html>"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn http_body_without_an_error_key_maps_by_status() {
        assert!(matches!(
            classify_http(503, b"{}", None),
            ModelError::Unavailable
        ));
        match classify_http(403, b"{}", None) {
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
            classify_http(403, &bytes, None),
            ModelError::QuotaExceeded { .. }
        ));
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
}
