//! Map [`async_openai::error::OpenAIError`] into
//! [`paigasus_helikon_core::ModelError`].
//!
//! Per ADR-10 ("no silent auto-retry in the loop"), the loop never
//! retries on `ModelError`; the application configures retries by wrapping
//! the model in `RetryingModel` (with a `RetryPolicy`) from
//! `paigasus-helikon-runtime-tokio`. Auth failures (401/403) map to
//! `Refused` (non-retryable, the correct semantic for bad credentials).
//! 429 maps to `RateLimited`. Every 5xx status maps to `Unavailable`, so
//! `RetryingModel` retries it. The transport passes the `Retry-After` value
//! (whole seconds) of a 429 response into `RateLimited`.

use async_openai::error::{ApiErrorResponse, OpenAIError};
use paigasus_helikon_core::ModelError;

/// Translate an upstream [`OpenAIError`] into a [`ModelError`].
///
/// Mapping heuristics:
/// - `ApiError` with `code = "context_length_exceeded"` → `ContextLengthExceeded`.
/// - `ApiError` with `type = "content_filter"` → `Refused { reason: message }`.
/// - `ApiError` with HTTP 401 or 403 → `Refused { reason }` (bad credentials).
/// - `ApiError` with HTTP 429 → `RateLimited { retry_after_ms }`.
/// - `ApiError` with any HTTP 5xx status → `Unavailable`.
/// - `Reqwest` / `StreamError` → `Transport`.
/// - `JSONDeserialize` → `Other` (malformed response).
/// - Everything else → `Other(anyhow!(...))`.
///
/// `retry_after_ms` is the `Retry-After` value of the HTTP response, in
/// milliseconds. It only affects an HTTP 429 status.
pub(crate) fn map_openai_error(e: OpenAIError, retry_after_ms: Option<u64>) -> ModelError {
    match e {
        OpenAIError::ApiError(resp) => map_api_error_response(resp, retry_after_ms),
        OpenAIError::Reqwest(re) => ModelError::Transport(re.to_string()),
        OpenAIError::JSONDeserialize(je, _body) => {
            ModelError::Other(anyhow::anyhow!("malformed openai response: {je}"))
        }
        OpenAIError::StreamError(se) => ModelError::Transport(se.to_string()),
        OpenAIError::InvalidArgument(s) => {
            ModelError::Other(anyhow::anyhow!("invalid argument: {s}"))
        }
        #[cfg(not(target_family = "wasm"))]
        OpenAIError::FileSaveError(s) => ModelError::Other(anyhow::anyhow!("file io (save): {s}")),
        #[cfg(not(target_family = "wasm"))]
        OpenAIError::FileReadError(s) => ModelError::Other(anyhow::anyhow!("file io (read): {s}")),
    }
}

fn map_api_error_response(resp: ApiErrorResponse, retry_after_ms: Option<u64>) -> ModelError {
    let status = resp.status_code;
    let api = resp.api_error;
    let code = api.code.as_deref();
    let ty = api.r#type.as_deref();
    let msg = api.message.clone();

    if code == Some("context_length_exceeded") {
        return ModelError::ContextLengthExceeded;
    }
    if ty == Some("content_filter") {
        return ModelError::Refused { reason: msg };
    }

    // async-openai 0.40 surfaces the HTTP status code directly on
    // `ApiErrorResponse`; prefer it over message-string heuristics.
    match status.as_u16() {
        401 | 403 => ModelError::Refused { reason: msg },
        429 => ModelError::RateLimited { retry_after_ms },
        500..=599 => ModelError::Unavailable,
        _ => ModelError::Other(anyhow::anyhow!("openai api error [{status}]: {msg}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_openai::error::{ApiError, ApiErrorResponse};

    fn api_response(
        status: u16,
        message: &str,
        code: Option<&str>,
        ty: Option<&str>,
    ) -> OpenAIError {
        OpenAIError::ApiError(ApiErrorResponse {
            status_code: reqwest::StatusCode::from_u16(status).expect("valid status"),
            api_error: ApiError {
                message: message.to_owned(),
                r#type: ty.map(str::to_owned),
                param: None,
                code: code.map(str::to_owned),
                misalignment: None,
            },
        })
    }

    #[test]
    fn maps_context_length_exceeded() {
        let e = api_response(400, "ctx too long", Some("context_length_exceeded"), None);
        assert!(matches!(
            map_openai_error(e, None),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn maps_content_filter_to_refused() {
        let e = api_response(400, "blocked", None, Some("content_filter"));
        match map_openai_error(e, None) {
            ModelError::Refused { reason } => assert!(reason.contains("blocked")),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    #[test]
    fn maps_401_to_refused() {
        let e = api_response(401, "invalid api key", None, None);
        match map_openai_error(e, None) {
            ModelError::Refused { reason } => assert!(reason.contains("invalid api key")),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    #[test]
    fn maps_429_to_rate_limited() {
        let e = api_response(429, "rate limit exceeded", None, None);
        match map_openai_error(e, None) {
            ModelError::RateLimited { retry_after_ms } => assert!(retry_after_ms.is_none()),
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    #[test]
    fn maps_503_to_unavailable() {
        let e = api_response(503, "service unavailable", None, None);
        assert!(matches!(map_openai_error(e, None), ModelError::Unavailable));
    }

    #[test]
    fn maps_500_501_505_to_unavailable() {
        for code in [500, 501, 505] {
            let e = api_response(code, "server error", None, None);
            assert!(
                matches!(map_openai_error(e, None), ModelError::Unavailable),
                "{code}"
            );
        }
    }

    #[test]
    fn maps_generic_api_error_to_other() {
        let e = api_response(400, "kaboom", None, None);
        match map_openai_error(e, None) {
            ModelError::Other(_) => {}
            other => panic!("expected Other, got {other:?}"),
        }
    }

    #[test]
    fn maps_json_deserialize_to_other() {
        let json_err: serde_json::Error = serde_json::from_str::<u32>("not-a-number").unwrap_err();
        let e = OpenAIError::JSONDeserialize(json_err, "not-a-number".to_owned());
        match map_openai_error(e, None) {
            ModelError::Other(err) => {
                assert!(err.to_string().contains("malformed openai response"));
            }
            other => panic!("expected Other, got {other:?}"),
        }
    }

    #[test]
    fn maps_stream_error_to_transport() {
        let e = OpenAIError::StreamError(Box::new(async_openai::error::StreamError::EventStream(
            "upstream eof".to_owned(),
        )));
        match map_openai_error(e, None) {
            ModelError::Transport(s) => assert!(s.contains("upstream eof")),
            other => panic!("expected Transport, got {other:?}"),
        }
    }
}
