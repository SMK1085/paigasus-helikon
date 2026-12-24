//! Map an OpenAI API error into [`paigasus_helikon_core::ModelError`].
//!
//! The HTTP error path and the in-band stream error path share one
//! classifier, `classify_api_error`. Per ADR-10 ("no silent auto-retry in
//! the loop"), the loop never retries on `ModelError`; the application
//! configures retries by wrapping the model in `RetryingModel` (with a
//! `RetryPolicy`) from `paigasus-helikon-runtime-tokio`.
//!
//! The rules run in this order: a 5xx status maps to `Unavailable`, an
//! account-limit code or a 402 status maps to `QuotaExceeded`, a 429
//! status maps to `RateLimited`, the code `context_length_exceeded` maps to
//! `ContextLengthExceeded`, and the type `content_filter` maps to `Refused`.
//! Then an HTTP 400, 401, 403, 404 or 413 maps to `Rejected` with the status,
//! the error type and the message. `RetryingModel` does not retry `Rejected`.
//! An in-band error with the type `api_error` then maps to `Unavailable`
//! (an HTTP answer does not use this rule), an in-band 401 or 403
//! code maps to `Refused`, and anything else maps to `Other`. The transport
//! passes the `Retry-After` value (whole seconds) of a 429 response into
//! `RateLimited`.
//!
//! The crate does not match on `OpenAIError`, so it compiles with every
//! async-openai feature set (SMA-897).

use async_openai::error::ApiErrorResponse;
use paigasus_helikon_core::ModelError;
use reqwest::StatusCode;

/// Error codes that mean the account has no more quota or billing.
///
/// OpenAI sends the same string in `code` and in `type`.
pub(crate) const ACCOUNT_LIMIT_CODES: &[&str] = &[
    "insufficient_quota",
    "billing_not_active",
    "billing_hard_limit_reached",
];

/// The fields of an error object that the classifier uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ErrorFields {
    /// The `code` field, as a string.
    pub code: Option<String>,
    /// The `type` field.
    pub ty: Option<String>,
    /// The `message` field, or an empty string.
    pub message: String,
}

/// Read the error fields from a JSON error object, without failing.
///
/// `code` is a string, or an unsigned integer as a decimal string. `type`
/// is a string. A `message` that is not a string gives an empty string.
pub(crate) fn read_error_fields(error: &serde_json::Map<String, serde_json::Value>) -> ErrorFields {
    use serde_json::Value;
    let code = match error.get("code") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => n.as_u64().map(|u| u.to_string()),
        _ => None,
    };
    ErrorFields {
        code,
        ty: error.get("type").and_then(Value::as_str).map(str::to_owned),
        message: error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    }
}

/// Where an API error came from.
///
/// This makes "an HTTP error with no status" impossible.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ErrorOrigin {
    /// An HTTP error response with its status.
    Http(StatusCode),
    /// An in-band stream error, with a status when one could be derived.
    Stream(Option<StatusCode>),
}

/// Classify an API error into a [`ModelError`].
///
/// Rules, in this order:
/// - Status 5xx → `Unavailable`.
/// - `code` or `ty` in `ACCOUNT_LIMIT_CODES`, or status 402 →
///   `QuotaExceeded { message }`.
/// - Status 429 → `RateLimited { retry_after_ms }`.
/// - Code `context_length_exceeded` → `ContextLengthExceeded`.
/// - Type `content_filter` → `Refused { reason: message }`.
/// - HTTP status 400, 401, 403, 404 or 413 →
///   `Rejected { status, error_type, message }`. `error_type` is `ty`, or an
///   empty string.
/// - In-band type `api_error` → `Unavailable`. An HTTP answer maps by its
///   status.
/// - In-band status 401 or 403 → `Refused { reason: message }`.
/// - Anything else → `Other`.
///
/// `retry_after_ms` only affects a 429 status.
pub(crate) fn classify_api_error(
    origin: ErrorOrigin,
    code: Option<&str>,
    ty: Option<&str>,
    message: &str,
    retry_after_ms: Option<u64>,
) -> ModelError {
    let status = match origin {
        ErrorOrigin::Http(s) => Some(s),
        ErrorOrigin::Stream(s) => s,
    };
    let status_u16 = status.map(|s| s.as_u16());

    if matches!(status_u16, Some(500..=599)) {
        return ModelError::Unavailable;
    }
    if status_u16 == Some(402)
        || code.is_some_and(|c| ACCOUNT_LIMIT_CODES.contains(&c))
        || ty.is_some_and(|t| ACCOUNT_LIMIT_CODES.contains(&t))
    {
        return ModelError::QuotaExceeded {
            message: message.to_owned(),
        };
    }
    if status_u16 == Some(429) {
        return ModelError::RateLimited { retry_after_ms };
    }
    if code == Some("context_length_exceeded") {
        return ModelError::ContextLengthExceeded;
    }
    if ty == Some("content_filter") {
        return ModelError::Refused {
            reason: message.to_owned(),
        };
    }
    if let (ErrorOrigin::Http(_), Some(status @ (400 | 401 | 403 | 404 | 413))) =
        (origin, status_u16)
    {
        return ModelError::Rejected {
            status,
            error_type: ty.unwrap_or("").to_owned(),
            message: message.to_owned(),
        };
    }
    if ty == Some("api_error") && matches!(origin, ErrorOrigin::Stream(_)) {
        return ModelError::Unavailable;
    }
    if matches!(status_u16, Some(401 | 403)) {
        return ModelError::Refused {
            reason: message.to_owned(),
        };
    }
    match origin {
        ErrorOrigin::Http(status) => {
            ModelError::Other(anyhow::anyhow!("openai api error [{status}]: {message}"))
        }
        ErrorOrigin::Stream(Some(status)) => {
            ModelError::Other(anyhow::anyhow!("openai stream error [{status}]: {message}"))
        }
        ErrorOrigin::Stream(None) => {
            ModelError::Other(anyhow::anyhow!("openai stream error: {message}"))
        }
    }
}

/// Get an HTTP status from an in-band error object.
///
/// The first rule that matches wins:
/// 1. `code` is exactly 3 ASCII digits in 400..=599 → that status.
/// 2. `code` is `rate_limit_exceeded`, `insufficient_quota` or
///    `billing_not_active`, or `ty` is `throttling_error` → 429.
///    `code` is `billing_hard_limit_reached` → 400.
/// 3. `code` is `invalid_api_key`, or `ty` is `authentication_error` → 401.
/// 4. `code` or `ty` is `server_error`, or `ty` is `internal_server_error`
///    → 500.
/// 5. Else `None`.
pub(crate) fn inband_status(code: Option<&str>, ty: Option<&str>) -> Option<StatusCode> {
    if let Some(c) = code {
        if c.len() == 3 && c.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(n) = c.parse::<u16>() {
                if (400..=599).contains(&n) {
                    return StatusCode::from_u16(n).ok();
                }
            }
        }
    }
    if matches!(
        code,
        Some("rate_limit_exceeded" | "insufficient_quota" | "billing_not_active")
    ) || ty == Some("throttling_error")
    {
        return Some(StatusCode::TOO_MANY_REQUESTS);
    }
    if code == Some("billing_hard_limit_reached") {
        return Some(StatusCode::BAD_REQUEST);
    }
    if code == Some("invalid_api_key") || ty == Some("authentication_error") {
        return Some(StatusCode::UNAUTHORIZED);
    }
    if code == Some("server_error")
        || ty == Some("server_error")
        || ty == Some("internal_server_error")
    {
        return Some(StatusCode::INTERNAL_SERVER_ERROR);
    }
    None
}

/// Name the variant of a [`ModelError`] for a log line.
///
/// The name holds no payload.
pub(crate) fn model_error_kind(e: &ModelError) -> &'static str {
    match e {
        ModelError::Unavailable => "unavailable",
        ModelError::RateLimited { .. } => "rate_limited",
        ModelError::QuotaExceeded { .. } => "quota_exceeded",
        ModelError::ContextLengthExceeded => "context_length_exceeded",
        ModelError::Refused { .. } => "refused",
        ModelError::Rejected { .. } => "rejected",
        ModelError::Transport(_) => "transport",
        ModelError::Other(_) => "other",
        // `ModelError` is `#[non_exhaustive]`, so a wildcard is required.
        _ => "unknown",
    }
}

/// Translate an OpenAI HTTP error object into a [`ModelError`].
///
/// It calls `classify_api_error` with the HTTP status of the response.
/// `retry_after_ms` is the `Retry-After` value of the HTTP response, in
/// milliseconds. It only affects an HTTP 429 status.
pub(crate) fn map_api_error_response(
    resp: ApiErrorResponse,
    retry_after_ms: Option<u64>,
) -> ModelError {
    classify_api_error(
        ErrorOrigin::Http(resp.status_code),
        resp.api_error.code.as_deref(),
        resp.api_error.r#type.as_deref(),
        &resp.api_error.message,
        retry_after_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_openai::error::ApiError;

    fn api_response(
        status: u16,
        message: &str,
        code: Option<&str>,
        ty: Option<&str>,
    ) -> ApiErrorResponse {
        ApiErrorResponse {
            status_code: reqwest::StatusCode::from_u16(status).expect("valid status"),
            api_error: ApiError {
                message: message.to_owned(),
                r#type: ty.map(str::to_owned),
                param: None,
                code: code.map(str::to_owned),
                misalignment: None,
            },
        }
    }

    #[test]
    fn maps_context_length_exceeded() {
        let e = api_response(400, "ctx too long", Some("context_length_exceeded"), None);
        assert!(matches!(
            map_api_error_response(e, None),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn maps_content_filter_to_refused() {
        let e = api_response(400, "blocked", None, Some("content_filter"));
        match map_api_error_response(e, None) {
            ModelError::Refused { reason } => assert!(reason.contains("blocked")),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    #[test]
    fn maps_http_401_to_rejected() {
        let e = api_response(401, "invalid api key", None, None);
        match map_api_error_response(e, None) {
            ModelError::Rejected {
                status,
                error_type,
                message,
            } => {
                assert_eq!(status, 401);
                assert_eq!(error_type, "");
                assert_eq!(message, "invalid api key");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }

    #[test]
    fn maps_http_400_401_403_404_413_to_rejected() {
        for st in [400u16, 401, 403, 404, 413] {
            match http(st, None, Some("invalid_request_error"), "kept") {
                ModelError::Rejected {
                    status,
                    error_type,
                    message,
                } => {
                    assert_eq!(status, st);
                    assert_eq!(error_type, "invalid_request_error", "{st}");
                    assert_eq!(message, "kept", "{st}");
                }
                other => panic!("{st}: expected Rejected, got {other:?}"),
            }
        }
    }

    #[test]
    fn http_422_stays_other() {
        let e = http(422, None, Some("invalid_request_error"), "m");
        assert!(matches!(e, ModelError::Other(_)), "{e:?}");
    }

    #[test]
    fn content_filter_at_400_stays_refused() {
        let e = http(400, None, Some("content_filter"), "blocked");
        assert!(matches!(e, ModelError::Refused { .. }), "{e:?}");
    }

    #[test]
    fn context_length_at_400_stays_context_length_exceeded() {
        let e = http(
            400,
            Some("context_length_exceeded"),
            Some("invalid_request_error"),
            "m",
        );
        assert!(matches!(e, ModelError::ContextLengthExceeded), "{e:?}");
    }

    /// The status rule runs before the `api_error` rule.
    #[test]
    fn http_400_with_type_api_error_is_rejected_not_unavailable() {
        let e = http(400, None, Some("api_error"), "m");
        assert!(
            matches!(&e, ModelError::Rejected { status: 400, error_type, .. } if error_type == "api_error"),
            "{e:?}"
        );
    }

    /// The `api_error` rule is for the stream path only. An HTTP answer maps
    /// by its status.
    #[test]
    fn http_error_with_type_api_error_is_not_unavailable() {
        for st in [405u16, 408, 409, 422] {
            let e = http(st, None, Some("api_error"), "m");
            assert!(matches!(e, ModelError::Other(_)), "{st}: {e:?}");
        }
    }

    #[test]
    fn inband_api_error_is_unavailable() {
        let e = classify_api_error(
            ErrorOrigin::Stream(None),
            Some("upstream-error"),
            Some("api_error"),
            "upstream stream error",
            None,
        );
        assert!(matches!(e, ModelError::Unavailable), "{e:?}");
    }

    #[test]
    fn inband_401_stays_refused() {
        let e = classify_api_error(
            ErrorOrigin::Stream(Some(reqwest::StatusCode::UNAUTHORIZED)),
            Some("401"),
            None,
            "m",
            None,
        );
        assert!(
            matches!(&e, ModelError::Refused { reason } if reason == "m"),
            "{e:?}"
        );
    }

    #[test]
    fn maps_429_to_rate_limited() {
        let e = api_response(429, "rate limit exceeded", None, None);
        match map_api_error_response(e, None) {
            ModelError::RateLimited { retry_after_ms } => assert!(retry_after_ms.is_none()),
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    #[test]
    fn maps_503_to_unavailable() {
        let e = api_response(503, "service unavailable", None, None);
        assert!(matches!(
            map_api_error_response(e, None),
            ModelError::Unavailable
        ));
    }

    #[test]
    fn maps_500_501_505_to_unavailable() {
        for code in [500, 501, 505] {
            let e = api_response(code, "server error", None, None);
            assert!(
                matches!(map_api_error_response(e, None), ModelError::Unavailable),
                "{code}"
            );
        }
    }

    #[test]
    fn maps_generic_api_error_to_other() {
        let e = api_response(422, "kaboom", None, None);
        match map_api_error_response(e, None) {
            ModelError::Other(_) => {}
            other => panic!("expected Other, got {other:?}"),
        }
    }

    #[test]
    fn inband_status_table() {
        use reqwest::StatusCode as S;
        let s = |c: Option<&str>, t: Option<&str>| inband_status(c, t);
        assert_eq!(s(Some("429"), None), Some(S::TOO_MANY_REQUESTS));
        assert_eq!(
            s(Some("500"), Some("throttling_error")),
            Some(S::INTERNAL_SERVER_ERROR)
        ); // rule 1 wins
        assert_eq!(s(Some("400"), None), Some(S::BAD_REQUEST));
        assert_eq!(s(Some("599"), None).map(|x| x.as_u16()), Some(599));
        for bad in ["600", "399", "099", "4290", "4a9", "", " 429"] {
            assert_eq!(s(Some(bad), None), None, "{bad}");
        }
        assert_eq!(
            s(Some("rate_limit_exceeded"), None),
            Some(S::TOO_MANY_REQUESTS)
        );
        assert_eq!(
            s(Some("insufficient_quota"), None),
            Some(S::TOO_MANY_REQUESTS)
        );
        assert_eq!(
            s(None, Some("throttling_error")),
            Some(S::TOO_MANY_REQUESTS)
        );
        assert_eq!(s(Some("invalid_api_key"), None), Some(S::UNAUTHORIZED));
        assert_eq!(s(None, Some("authentication_error")), Some(S::UNAUTHORIZED));
        assert_eq!(
            s(Some("server_error"), None),
            Some(S::INTERNAL_SERVER_ERROR)
        );
        assert_eq!(
            s(None, Some("server_error")),
            Some(S::INTERNAL_SERVER_ERROR)
        );
        assert_eq!(
            s(None, Some("internal_server_error")),
            Some(S::INTERNAL_SERVER_ERROR)
        );
        assert_eq!(
            s(Some("billing_not_active"), None),
            Some(S::TOO_MANY_REQUESTS)
        );
        assert_eq!(
            s(Some("billing_hard_limit_reached"), None),
            Some(S::BAD_REQUEST)
        );
        assert_eq!(s(None, Some("rate_limit_error")), None); // not in the table (spec non-goal)
        assert_eq!(s(Some("teapot"), Some("weird")), None);
        assert_eq!(s(None, None), None);
    }

    #[test]
    fn stream_without_status() {
        let c = |code, ty, m| classify_api_error(ErrorOrigin::Stream(None), code, ty, m, None);
        assert!(matches!(
            c(Some("context_length_exceeded"), None, "m"),
            ModelError::ContextLengthExceeded
        ));
        assert!(
            matches!(c(None, Some("content_filter"), "blocked"), ModelError::Refused { reason } if reason == "blocked")
        );
        let e = c(Some("teapot"), Some("weird"), "m");
        assert!(matches!(e, ModelError::Other(_)));
        assert_eq!(e.to_string(), "openai stream error: m");
    }

    #[test]
    fn stream_with_status_text_and_order() {
        let c = |st: u16, code, ty| {
            classify_api_error(
                ErrorOrigin::Stream(Some(reqwest::StatusCode::from_u16(st).unwrap())),
                code,
                ty,
                "m",
                None,
            )
        };
        assert_eq!(
            c(400, Some("400"), None).to_string(),
            "openai stream error [400 Bad Request]: m"
        );
        // status rules come before body rules
        assert!(matches!(
            c(500, Some("500"), Some("content_filter")),
            ModelError::Unavailable
        ));
        assert!(matches!(
            c(429, Some("429"), Some("content_filter")),
            ModelError::RateLimited {
                retry_after_ms: None
            }
        ));
        assert!(matches!(
            c(500, Some("context_length_exceeded"), None),
            ModelError::Unavailable
        ));
        assert!(
            matches!(c(401, Some("401"), None), ModelError::Refused { reason } if reason == "m")
        );
    }

    #[test]
    fn model_error_kind_names() {
        assert_eq!(model_error_kind(&ModelError::Unavailable), "unavailable");
        assert_eq!(
            model_error_kind(&ModelError::RateLimited {
                retry_after_ms: None
            }),
            "rate_limited"
        );
        assert_eq!(
            model_error_kind(&ModelError::ContextLengthExceeded),
            "context_length_exceeded"
        );
        assert_eq!(
            model_error_kind(&ModelError::Other(anyhow::anyhow!("x"))),
            "other"
        );
        assert_eq!(
            model_error_kind(&ModelError::QuotaExceeded {
                message: "m".into()
            }),
            "quota_exceeded"
        );
    }

    fn http(st: u16, code: Option<&str>, ty: Option<&str>, m: &str) -> ModelError {
        classify_api_error(
            ErrorOrigin::Http(reqwest::StatusCode::from_u16(st).unwrap()),
            code,
            ty,
            m,
            None,
        )
    }

    #[test]
    fn account_limit_codes_give_quota_exceeded() {
        for code in ACCOUNT_LIMIT_CODES {
            for st in [429u16, 400] {
                for (c, t) in [(Some(*code), None), (None, Some(*code))] {
                    match http(st, c, t, "kept") {
                        ModelError::QuotaExceeded { message } => assert_eq!(message, "kept"),
                        other => panic!("{code} {st} {c:?} {t:?}: {other:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn status_402_gives_quota_exceeded() {
        assert!(matches!(
            http(402, None, None, "m"),
            ModelError::QuotaExceeded { .. }
        ));
        let e = classify_api_error(
            ErrorOrigin::Stream(Some(reqwest::StatusCode::PAYMENT_REQUIRED)),
            None,
            None,
            "m",
            None,
        );
        assert!(matches!(e, ModelError::QuotaExceeded { .. }));
    }

    #[test]
    fn server_error_wins_over_quota_code() {
        assert!(matches!(
            http(503, Some("insufficient_quota"), None, "m"),
            ModelError::Unavailable
        ));
    }

    #[test]
    fn rate_limit_message_with_quota_word_stays_rate_limited() {
        let e = http(
            429,
            Some("rate_limit_exceeded"),
            None,
            "Rate limit reached for gpt-4o on tokens per min (TPM): Limit 30000. Your quota resets soon.",
        );
        assert!(matches!(e, ModelError::RateLimited { .. }), "{e:?}");
    }
}
