//! Map Anthropic HTTP and in-stream errors to [`paigasus_helikon_core::ModelError`].
//!
//! Per ADR-10 ("no silent auto-retry in the loop"), the runner never
//! retries; the application configures retries by wrapping the model in
//! `RetryingModel` (with a `RetryPolicy`) from
//! `paigasus-helikon-runtime-tokio`. The mapping, first match wins:
//!
//! - `overloaded_error` gives `Unavailable`. `rate_limit_error` gives
//!   `RateLimited`.
//! - `billing_error` gives `QuotaExceeded` at any status and on the
//!   in-stream path. An `invalid_request_error` whose message contains
//!   `credit balance is too low` or `reached your specified api usage limits`
//!   (ASCII case-insensitive) also gives `QuotaExceeded`. `RetryingModel`
//!   does not retry `QuotaExceeded`, and the `retry-after` value is dropped.
//! - `invalid_request_error` with `prompt is too long` gives
//!   `ContextLengthExceeded`.
//! - HTTP 400, 401, 403, 404 and 413 give `Rejected` with the status, the
//!   `error.type` (empty when the body has none) and the message. The runtime
//!   does not retry `Rejected`.
//! - `authentication_error` and `permission_error` on the in-stream path (no
//!   status) give `Refused`.
//! - HTTP 429 with any other type gives `RateLimited`, with the
//!   `retry-after` value. HTTP 402 with no type gives `QuotaExceeded`.
//! - HTTP 500 to 504 and 529 give `Unavailable`. Any other status gives
//!   `Other`. With no status, the result is `Transport`.
//!
//! The body of an HTTP error is read with a time limit and a size limit (see
//! `error_body`). When the read stops, `failure_from_body` maps from the
//! status alone. The message is a fixed text that names the reason, and the
//! type is empty.
//!
//! The same helper is invoked from both the HTTP-response path and the
//! in-stream `error` SSE event path so behavior is consistent.

use paigasus_helikon_core::ModelError;

use crate::error_body::not_read_text;

/// `error.type` (with optional HTTP status) → `ModelError`.
///
/// Stream path passes `status: None` and `retry_after_ms: None`. HTTP path
/// supplies both. A `billing_error` and the two account-limit phrases give
/// `QuotaExceeded`; the rule runs before the status rules and drops
/// `retry_after_ms`. After the type rules, HTTP 429 gives `RateLimited` for
/// any type, and HTTP 402 with an empty type gives `QuotaExceeded`. An empty
/// message at 402 gets the text `anthropic http 402 payment required`.
pub(crate) fn map_error_type(
    status: Option<u16>,
    error_type: &str,
    message: &str,
    retry_after_ms: Option<u64>,
) -> ModelError {
    let lower = message.to_ascii_lowercase();
    match (status, error_type) {
        (_, "overloaded_error") => ModelError::Unavailable,
        (_, "rate_limit_error") => ModelError::RateLimited { retry_after_ms },
        (_, "billing_error") => ModelError::QuotaExceeded {
            message: message.to_owned(),
        },
        (_, "invalid_request_error")
            if lower.contains("credit balance is too low")
                || lower.contains("reached your specified api usage limits") =>
        {
            ModelError::QuotaExceeded {
                message: message.to_owned(),
            }
        }
        (_, "invalid_request_error") if message.contains("prompt is too long") => {
            ModelError::ContextLengthExceeded
        }
        (Some(status @ (400 | 401 | 403 | 404 | 413)), _) => ModelError::Rejected {
            status,
            error_type: error_type.to_owned(),
            message: message.to_owned(),
        },
        (Some(429), _) => ModelError::RateLimited { retry_after_ms },
        (Some(402), "") => ModelError::QuotaExceeded {
            message: if message.is_empty() {
                "anthropic http 402 payment required".to_owned()
            } else {
                message.to_owned()
            },
        },
        (None, "authentication_error" | "permission_error") => ModelError::Refused {
            reason: message.to_owned(),
        },
        (Some(500..=504 | 529), _) => ModelError::Unavailable,
        (Some(_), _) => ModelError::Other(anyhow::anyhow!("anthropic {error_type}: {message}")),
        (None, _) => ModelError::Transport(message.to_owned()),
    }
}

/// A failed send, with a flag for a rejected forced tool choice.
#[derive(Debug)]
pub(crate) struct SendFailure {
    /// The error to return to the caller.
    pub(crate) error: ModelError,
    /// `true` when the API rejected a forced `tool_choice` for this model.
    pub(crate) forced_choice_rejected: bool,
}

/// Returns `true` when the error is the API rejection of a forced `tool_choice`.
///
/// The rejection is HTTP 400 with type `invalid_request_error`. The message
/// contains `type "tool" and "any" are not supported`. The match on the text
/// is a weak contract. If the text changes, the error goes to the caller
/// unchanged, as it did before the fallback existed.
pub(crate) fn is_forced_choice_rejection(status: u16, error_type: &str, message: &str) -> bool {
    status == 400
        && error_type == "invalid_request_error"
        && message.contains("type \"tool\" and \"any\" are not supported")
}

/// Map the body of an HTTP error to a [`SendFailure`].
///
/// `body` is the body, or the reason that the read stopped (`timeout`,
/// `too_large` or `read_error`). A body that is read is parsed for the
/// `error.type` and `error.message`. A body that is not JSON gives an empty
/// type and the text of the body. A body that is not read gives an empty type
/// and the text from `not_read_text`, so the status alone decides the result.
/// Only a body that is read can be a rejection of a forced tool choice.
pub(crate) fn failure_from_body(
    status: u16,
    body: Result<&[u8], &'static str>,
    retry_after_ms: Option<u64>,
) -> SendFailure {
    let (ty, message) = match body {
        Err(reason) => (String::new(), not_read_text(status, reason)),
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(bytes) {
            Ok(v) => {
                let field = |name: &str| {
                    v.get("error")
                        .and_then(|e| e.get(name))
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_owned()
                };
                (field("type"), field("message"))
            }
            Err(_) => (String::new(), String::from_utf8_lossy(bytes).into_owned()),
        },
    };
    SendFailure {
        forced_choice_rejected: body.is_ok() && is_forced_choice_rejection(status, &ty, &message),
        error: map_error_type(Some(status), &ty, &message, retry_after_ms),
    }
}

/// Parse the `retry-after` header (seconds, integer) into milliseconds.
pub(crate) fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|seconds| seconds.saturating_mul(1000))
}

/// Make a `Transport` error from a reqwest error. The text holds no URL.
///
/// The Gemini, LiteLLM and OpenAI crates each have a copy of this function. Keep the texts the same in all four.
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

    #[test]
    fn http_overloaded_maps_to_unavailable() {
        assert!(matches!(
            map_error_type(Some(529), "overloaded_error", "busy", None),
            ModelError::Unavailable,
        ));
    }

    #[test]
    fn stream_overloaded_maps_to_unavailable_not_transport() {
        assert!(matches!(
            map_error_type(None, "overloaded_error", "busy", None),
            ModelError::Unavailable,
        ));
    }

    #[test]
    fn http_429_maps_to_rate_limited_with_retry_after() {
        match map_error_type(Some(429), "rate_limit_error", "slow", Some(5000)) {
            ModelError::RateLimited { retry_after_ms } => {
                assert_eq!(retry_after_ms, Some(5000));
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    fn assert_rejected(got: ModelError, want_status: u16, want_type: &str, want_message: &str) {
        match got {
            ModelError::Rejected {
                status,
                error_type,
                message,
            } => {
                assert_eq!(status, want_status);
                assert_eq!(error_type, want_type);
                assert_eq!(message, want_message);
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }

    #[test]
    fn http_400_maps_to_rejected() {
        assert_rejected(
            map_error_type(Some(400), "invalid_request_error", "missing field", None),
            400,
            "invalid_request_error",
            "missing field",
        );
    }

    #[test]
    fn http_401_maps_to_rejected() {
        assert_rejected(
            map_error_type(Some(401), "authentication_error", "bad key", None),
            401,
            "authentication_error",
            "bad key",
        );
    }

    #[test]
    fn http_403_maps_to_rejected() {
        assert_rejected(
            map_error_type(Some(403), "permission_error", "no access", None),
            403,
            "permission_error",
            "no access",
        );
    }

    #[test]
    fn http_404_maps_to_rejected() {
        assert_rejected(
            map_error_type(Some(404), "not_found_error", "no model", None),
            404,
            "not_found_error",
            "no model",
        );
    }

    #[test]
    fn http_413_maps_to_rejected() {
        assert_rejected(
            map_error_type(Some(413), "request_too_large", "too big", None),
            413,
            "request_too_large",
            "too big",
        );
    }

    #[test]
    fn http_401_without_error_body_maps_to_rejected() {
        assert_rejected(
            map_error_type(Some(401), "", "<html>denied</html>", None),
            401,
            "",
            "<html>denied</html>",
        );
    }

    fn assert_quota(err: ModelError, expected: &str) {
        match err {
            ModelError::QuotaExceeded { message } => assert_eq!(message, expected),
            other => panic!("expected QuotaExceeded, got {other:?}"),
        }
    }

    #[test]
    fn billing_error_gives_quota_exceeded_at_any_status() {
        for status in [Some(429), Some(402), Some(500), None] {
            assert_quota(
                map_error_type(status, "billing_error", "budget", Some(3000)),
                "budget",
            );
        }
    }

    #[test]
    fn credit_balance_too_low_gives_quota_exceeded() {
        let m = "Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.";
        assert_quota(
            map_error_type(Some(400), "invalid_request_error", m, None),
            m,
        );
    }

    #[test]
    fn usage_limits_reached_gives_quota_exceeded() {
        let m = "You have reached your specified API usage limits. You will regain access on 2027-01-01 at 00:00 UTC.";
        assert_quota(
            map_error_type(Some(400), "invalid_request_error", m, None),
            m,
        );
    }

    #[test]
    fn rate_limit_error_mentioning_credit_stays_rate_limited() {
        assert!(matches!(
            map_error_type(
                Some(429),
                "rate_limit_error",
                "credit balance is too low",
                None
            ),
            ModelError::RateLimited { .. },
        ));
    }

    #[test]
    fn stream_auth_error_stays_refused() {
        match map_error_type(None, "authentication_error", "bad key", None) {
            ModelError::Refused { reason } => assert_eq!(reason, "bad key"),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    #[test]
    fn http_422_maps_to_other() {
        assert!(matches!(
            map_error_type(Some(422), "invalid_request_error", "x", None),
            ModelError::Other(_),
        ));
    }

    /// A 402, 409 or 422 with an auth error type is `Other` now. It was
    /// `Refused` before the `Rejected` change (ruling F6).
    #[test]
    fn http_402_409_422_with_auth_error_type_map_to_other() {
        for status in [402, 409, 422] {
            for error_type in ["authentication_error", "permission_error"] {
                assert!(
                    matches!(
                        map_error_type(Some(status), error_type, "x", None),
                        ModelError::Other(_),
                    ),
                    "status {status}, type {error_type}",
                );
            }
        }
    }

    #[test]
    fn http_504_timeout_error_maps_to_unavailable() {
        assert!(matches!(
            map_error_type(Some(504), "timeout_error", "slow", None),
            ModelError::Unavailable,
        ));
    }

    #[test]
    fn prompt_too_long_maps_to_context_length_exceeded() {
        assert!(matches!(
            map_error_type(
                Some(400),
                "invalid_request_error",
                "prompt is too long: 200k",
                None
            ),
            ModelError::ContextLengthExceeded,
        ));
    }

    #[test]
    fn http_500_falls_through_to_unavailable() {
        assert!(matches!(
            map_error_type(Some(500), "api_error", "internal", None),
            ModelError::Unavailable,
        ));
    }

    #[test]
    fn stream_unknown_type_falls_to_transport() {
        match map_error_type(None, "mystery_error", "boom", None) {
            ModelError::Transport(s) => assert_eq!(s, "boom"),
            other => panic!("expected Transport, got {other:?}"),
        }
    }

    #[test]
    fn parse_retry_after_handles_integer_seconds() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(reqwest::header::RETRY_AFTER, "3".parse().unwrap());
        assert_eq!(parse_retry_after_ms(&h), Some(3000));
    }

    #[test]
    fn parse_retry_after_missing_returns_none() {
        let h = reqwest::header::HeaderMap::new();
        assert_eq!(parse_retry_after_ms(&h), None);
    }

    const FORCED_TEXT: &str =
        "tool_choice: type \"tool\" and \"any\" are not supported for this model.";

    #[test]
    fn forced_choice_rejection_matches_exact_text() {
        assert!(is_forced_choice_rejection(
            400,
            "invalid_request_error",
            FORCED_TEXT
        ));
    }

    #[test]
    fn forced_choice_rejection_skips_near_misses() {
        assert!(!is_forced_choice_rejection(
            400,
            "invalid_request_error",
            "Thinking may not be enabled when tool_choice forces tool use."
        ));
        assert!(!is_forced_choice_rejection(
            400,
            "invalid_request_error",
            "output_config.format.schema: Schema type 'oneOf' is not supported"
        ));
        assert!(!is_forced_choice_rejection(
            401,
            "invalid_request_error",
            FORCED_TEXT
        ));
        assert!(!is_forced_choice_rejection(400, "api_error", FORCED_TEXT));
    }

    #[test]
    fn http_429_without_a_known_type_is_rate_limited() {
        for ty in ["", "throttling_error"] {
            match map_error_type(Some(429), ty, "x", Some(5000)) {
                ModelError::RateLimited { retry_after_ms } => {
                    assert_eq!(retry_after_ms, Some(5000));
                }
                other => panic!("type {ty:?}: expected RateLimited, got {other:?}"),
            }
        }
    }

    #[test]
    fn http_402_without_a_type_is_quota_exceeded() {
        assert_quota(map_error_type(Some(402), "", "pay", None), "pay");
        assert_quota(
            map_error_type(Some(402), "", "", None),
            "anthropic http 402 payment required",
        );
    }

    #[test]
    fn unread_body_maps_from_the_status() {
        for status in [400u16, 401, 403, 404, 413] {
            let f = failure_from_body(status, Err("timeout"), Some(7000));
            assert!(!f.forced_choice_rejected);
            assert_rejected(
                f.error,
                status,
                "",
                &format!("error body not read (http {status}, timeout)"),
            );
        }
        let f = failure_from_body(402, Err("timeout"), Some(7000));
        assert!(!f.forced_choice_rejected);
        assert_quota(f.error, "error body not read (http 402, timeout)");

        let f = failure_from_body(429, Err("timeout"), Some(7000));
        assert!(!f.forced_choice_rejected);
        match f.error {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, Some(7000)),
            other => panic!("expected RateLimited, got {other:?}"),
        }

        for status in [500u16, 501, 502, 503, 504, 529] {
            let f = failure_from_body(status, Err("timeout"), Some(7000));
            assert!(!f.forced_choice_rejected);
            assert!(
                matches!(f.error, ModelError::Unavailable),
                "status {status}"
            );
        }

        for status in [304u16, 409, 422, 505] {
            let f = failure_from_body(status, Err("timeout"), Some(7000));
            assert!(!f.forced_choice_rejected);
            match f.error {
                ModelError::Other(e) => assert!(
                    e.to_string()
                        .contains(&format!("error body not read (http {status}, timeout)")),
                    "status {status}: {e}"
                ),
                other => panic!("status {status}: expected Other, got {other:?}"),
            }
        }
    }

    #[test]
    fn read_body_keeps_its_mapping() {
        let body = format!(
            r#"{{"type":"error","error":{{"type":"invalid_request_error","message":{}}}}}"#,
            serde_json::to_string(FORCED_TEXT).unwrap()
        );
        let f = failure_from_body(400, Ok(body.as_bytes()), None);
        assert!(f.forced_choice_rejected);
        assert_rejected(f.error, 400, "invalid_request_error", FORCED_TEXT);

        let f = failure_from_body(401, Ok(b"<html>denied</html>"), None);
        assert!(!f.forced_choice_rejected);
        assert_rejected(f.error, 401, "", "<html>denied</html>");

        // A proxy page has no error type, so the status gives the result.
        let f = failure_from_body(429, Ok(b"<html>slow</html>"), Some(7000));
        assert!(matches!(
            f.error,
            ModelError::RateLimited {
                retry_after_ms: Some(7000)
            }
        ));
        let f = failure_from_body(402, Ok(b"<html>pay</html>"), None);
        assert_quota(f.error, "<html>pay</html>");
    }

    #[tokio::test]
    async fn transport_error_has_no_url_and_names_a_builder_error() {
        crate::test_support::install_crypto_provider();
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
        crate::test_support::install_crypto_provider();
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
        crate::test_support::install_crypto_provider();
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
