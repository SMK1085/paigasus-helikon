//! Map an OpenAI API error into [`paigasus_helikon_core::ModelError`].
//!
//! The HTTP error path and the in-band stream error path share one
//! classifier, `classify_api_error`. Per ADR-10 ("no silent auto-retry in
//! the loop"), the loop never retries on `ModelError`; the application
//! configures retries by wrapping the model in `RetryingModel` (with a
//! `RetryPolicy`) from `paigasus-helikon-runtime-tokio`.
//!
//! The rules run in this order: a 5xx status maps to `Unavailable`, a 429
//! status maps to `RateLimited`, the code `context_length_exceeded` maps to
//! `ContextLengthExceeded`, the type `content_filter` maps to `Refused`, a
//! 401 or 403 status maps to `Refused` (bad credentials), and anything else
//! maps to `Other`. The transport passes the `Retry-After` value (whole
//! seconds) of a 429 response into `RateLimited`.
//!
//! The crate does not match on `OpenAIError`, so it compiles with every
//! async-openai feature set (SMA-897).

use async_openai::error::ApiErrorResponse;
use paigasus_helikon_core::ModelError;
use reqwest::StatusCode;

/// Where an API error came from.
///
/// This makes "an HTTP error with no status" impossible.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ErrorOrigin {
    /// An HTTP error response with its status.
    Http(StatusCode),
    /// An in-band stream error, with a status when one could be derived.
    // SMA-902: the stream callers arrive in later tasks; remove this allow then.
    #[allow(dead_code)]
    Stream(Option<StatusCode>),
}

/// Classify an API error into a [`ModelError`].
///
/// Rules, in this order:
/// - Status 5xx → `Unavailable`.
/// - Status 429 → `RateLimited { retry_after_ms }`.
/// - Code `context_length_exceeded` → `ContextLengthExceeded`.
/// - Type `content_filter` → `Refused { reason: message }`.
/// - Status 401 or 403 → `Refused { reason: message }`.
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
    if status_u16 == Some(429) {
        return ModelError::RateLimited { retry_after_ms };
    }
    if code == Some("context_length_exceeded") {
        return ModelError::ContextLengthExceeded;
    }
    if ty == Some("content_filter") || matches!(status_u16, Some(401 | 403)) {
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
/// 2. `code` is `rate_limit_exceeded` or `insufficient_quota`, or `ty` is
///    `throttling_error` → 429.
/// 3. `code` is `invalid_api_key`, or `ty` is `authentication_error` → 401.
/// 4. `code` or `ty` is `server_error`, or `ty` is `internal_server_error`
///    → 500.
/// 5. Else `None`.
// SMA-902: the stream callers arrive in later tasks; remove this allow then.
#[allow(dead_code)]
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
    if matches!(code, Some("rate_limit_exceeded" | "insufficient_quota"))
        || ty == Some("throttling_error")
    {
        return Some(StatusCode::TOO_MANY_REQUESTS);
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
    fn maps_401_to_refused() {
        let e = api_response(401, "invalid api key", None, None);
        match map_api_error_response(e, None) {
            ModelError::Refused { reason } => assert!(reason.contains("invalid api key")),
            other => panic!("expected Refused, got {other:?}"),
        }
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
        let e = api_response(400, "kaboom", None, None);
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
    }
}
