//! Map Amazon Bedrock SDK errors to [`paigasus_helikon_core::ModelError`].
//!
//! Per ADR-10 (*No silent auto-retry inside the loop*), the runner never
//! retries — retries are an application-layer concern via `RetryingModel`.
//!
//! One send fallback exists, and it is not a retry in the ADR-10 sense:
//! when an Anthropic model rejects a forced tool choice before the stream
//! starts, the provider sends one native request, which is a different request,
//! on the structured-output path. Four facts make this different from a retry.
//! The fallback sends a *different* request, not the same request again.
//! It occurs at most once for each request. It is logged. It never follows
//! a transient error (throttling, a 5xx error or a transport error).
//!
//! The match on the error text is a weak contract. If Bedrock changes the
//! text, the result is the same `ValidationException` as before this
//! fallback existed. The static model-id rule still sends the known models
//! on the native path from the first request.
//!
//! The `classify` function is a pure, unit-testable classifier that operates
//! on string error codes and optional HTTP status codes, mirroring the style
//! of the Anthropic provider's `map_error_type`. `map_sdk_http_error` and
//! `map_stream_error` wrap it. They extract the code and status from the real
//! [`SdkError`] variants. The `served_expired` input of `classify` tells it that
//! the last request had refreshable cached credentials that were already expired. It
//! changes only the two expired-token codes. `map_stream_error` also reads the
//! `:exception-type` header of a stream exception frame when the payload has no
//! code.
//!
//! The provider can stop a send before the request, when the credentials are
//! the ones that Bedrock already rejected. `map_sdk_http_error` finds that
//! refusal in a `DispatchFailure` and maps it to [`ModelError::Transport`]
//! with a fixed text.
//!
//! A credential load can fail permanently. The classes `NonRecoverable`,
//! `SourceExpired` and `InvalidConfiguration` of the SDK `CredentialsError`
//! say so. `map_sdk_http_error` finds these classes in a `DispatchFailure` and
//! maps them to [`ModelError::Refused`], so that `RetryingModel` does not retry
//! them. Each other identity failure stays [`ModelError::Transport`].
//!
//! A stream frame that the SDK cannot decode into a modeled error arrives as
//! a `ResponseError`. `map_stream_error` classifies an `error` frame and an
//! `exception` frame from their headers when the code is a known one. When a
//! `ServiceError` has no message, the message comes from the frame payload.

use aws_credential_types::provider::error::CredentialsError;
use aws_smithy_runtime_api::client::result::{ConnectorError, SdkError};
use aws_smithy_runtime_api::http::Headers;
use aws_smithy_types::error::metadata::ProvideErrorMetadata;
use aws_smithy_types::event_stream::{Message, RawMessage};
use paigasus_helikon_core::ModelError;

use crate::credential_source::RejectedCredentialsError;

/// Classify a Bedrock error into a [`ModelError`] from raw components.
///
/// This function is intentionally pure so it can be unit-tested without
/// constructing live `SdkError` values.
///
/// | `code`                       | Result                             |
/// |------------------------------|------------------------------------|
/// | `ThrottlingException`        | `RateLimited { retry_after_ms }`   |
/// | `ServiceUnavailableException`, `ModelNotReadyException`, `InternalServerException`, `ModelStreamErrorException`, `ModelTimeoutException` | `Unavailable` |
/// | `AccessDeniedException` + message contains `INVALID_PAYMENT_INSTRUMENT` | `QuotaExceeded { message }` |
/// | `AccessDeniedException`      | `Refused { reason: message }`      |
/// | `ValidationException` + message contains "too long"/"maximum context" | `ContextLengthExceeded` |
/// | `ValidationException` (other)| `Other`                            |
/// | `ExpiredToken`, `ExpiredTokenException` + `served_expired` | `Transport` |
/// | `ExpiredToken`, `ExpiredTokenException` (no `served_expired`) | `Other` |
/// | unknown / `None`             | `Other`                            |
///
/// A new code added to this match must also be added to `is_known_code`, or stream
/// frames that carry it stay `Transport`. The exception is the expired-token arm. It
/// applies only with `served_expired`, and the stream paths always pass `false`. In a
/// stream frame these codes therefore stay unknown and keep the retried `Transport`.
pub(crate) fn classify(
    code: Option<&str>,
    _status: Option<u16>,
    message: &str,
    retry_after_ms: Option<u64>,
    served_expired: bool,
) -> ModelError {
    match code {
        Some("ThrottlingException") => ModelError::RateLimited { retry_after_ms },
        Some(
            "ServiceUnavailableException"
            | "ModelNotReadyException"
            | "InternalServerException"
            | "ModelStreamErrorException"
            | "ModelTimeoutException",
        ) => ModelError::Unavailable,
        // An account billing problem is a quota problem, not an access rule.
        Some("AccessDeniedException") if message.contains("INVALID_PAYMENT_INSTRUMENT") => {
            ModelError::QuotaExceeded {
                message: message.to_owned(),
            }
        }
        Some("AccessDeniedException") => ModelError::Refused {
            reason: message.to_owned(),
        },
        Some("ValidationException") => {
            let msg_lower = message.to_ascii_lowercase();
            if msg_lower.contains("too long") || msg_lower.contains("maximum context") {
                ModelError::ContextLengthExceeded
            } else {
                ModelError::Other(anyhow::anyhow!("bedrock ValidationException: {message}"))
            }
        }
        // The SDK sent refreshable cached credentials that were already expired,
        // after a failed refresh or because the source gave expired credentials.
        // The text carries the code only: no key, token or timing value.
        Some(code @ ("ExpiredToken" | "ExpiredTokenException")) if served_expired => {
            ModelError::Transport(format!(
                "bedrock {code}: the SDK sent refreshable cached credentials that were already expired"
            ))
        }
        _ => ModelError::Other(anyhow::anyhow!(
            "bedrock error {}: {message}",
            code.unwrap_or("unknown")
        )),
    }
}

/// Returns `true` when a Bedrock error says that the model rejects a forced
/// tool choice (`toolChoice` `any` or `tool`).
///
/// The match is on the error code and on two exact texts: the text from the
/// model layer and the text from the Bedrock layer.
pub(crate) fn is_forced_choice_rejection(code: Option<&str>, message: &str) -> bool {
    code == Some("ValidationException")
        && (message.contains(r#"type "tool" and "any" are not supported"#)
            || message.contains("doesn't support the toolConfig.toolChoice."))
}

/// A failed send, with the flag that the fallback reads.
#[derive(Debug)]
pub(crate) struct SendFailure {
    /// `true` when the service rejected a forced tool choice.
    pub(crate) forced_choice_rejected: bool,
    /// The mapped error that goes to the caller when no fallback occurs.
    pub(crate) error: ModelError,
}

/// Parse the `Retry-After` header (integer seconds) from Bedrock response headers into milliseconds.
///
/// Returns `None` when the header is absent or its value is not a non-negative integer
/// (HTTP-date retry-after values are not supported — `None` is the safe fallback).
pub(crate) fn parse_retry_after_ms(headers: &Headers) -> Option<u64> {
    headers
        .get("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|seconds| seconds.saturating_mul(1000))
}

/// Map an error from the Bedrock event stream to a [`ModelError`].
///
/// The `recv()` path of `ConverseStream` returns `SdkError<_, RawMessage>`.
/// For `ServiceError`, the SDK reads the error code only from the JSON
/// payload of the exception frame. A frame can have no `__type` or `code` in
/// the payload. The frame then still names the exception in its
/// `:exception-type` header. This function uses that header as a fallback.
///
/// The payload code wins when it is present. It is the old behavior. Both
/// sources name the same exception in every known case. The function trims
/// both values. An empty value does not count. The function changes the first
/// character to uppercase, because the header uses lowerCamel names such as
/// `throttlingException`. The result goes to [`classify`].
///
/// When the SDK gives no message for a `ServiceError`, the message comes from
/// the frame payload (see `frame_message`).
///
/// A `ResponseError` is a frame that the SDK could not decode into a modeled
/// error. The function classifies two frame kinds from their headers. An
/// `error` frame (`:message-type`) uses `:error-code` and `:error-message`.
/// An `exception` frame uses `:exception-type` and the payload text. The
/// result is classified only when the code is one of the eight codes that
/// [`classify`] knows. Every other `ResponseError` stays
/// [`ModelError::Transport`].
///
/// `DispatchFailure`, `TimeoutError` and `ConstructionFailure` map to
/// [`ModelError::Transport`]. This function does not read HTTP headers. Use
/// [`map_sdk_http_error`] for the initial `send()` call.
pub(crate) fn map_stream_error<E>(err: SdkError<E, RawMessage>) -> ModelError
where
    E: ProvideErrorMetadata + std::fmt::Debug,
{
    match &err {
        SdkError::ServiceError(svc) => {
            let payload = svc
                .err()
                .code()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(normalize_code);
            let (code, source) = match payload {
                Some(c) => (Some(c), "payload"),
                None => match exception_type_code(svc.raw()) {
                    Some(c) => (Some(c), "header"),
                    None => (None, "none"),
                },
            };
            let message = match (svc.err().message(), svc.raw()) {
                (Some(m), _) => m.to_owned(),
                (None, RawMessage::Decoded(m)) => frame_message(m.payload()),
                (None, _) => String::new(),
            };
            tracing::debug!(
                target: "paigasus::bedrock::stream",
                code = code.as_deref().unwrap_or(""),
                source,
                len = message.len(),
                "bedrock stream exception"
            );
            // The 403 for an expired token arrives before the stream starts.
            classify(code.as_deref(), None, &message, None, false)
        }
        SdkError::ResponseError(resp) => {
            classify_frame(resp.raw()).unwrap_or_else(|| ModelError::Transport(format!("{err:?}")))
        }
        // Non-exhaustive: treat any other variant as transport.
        _ => ModelError::Transport(format!("{err:?}")),
    }
}

/// Read the last header with `name` as a trimmed string.
///
/// The result is `None` when the header is missing, is not a string, or is
/// blank after trim. The last header wins, as in the SDK.
fn last_string_header<'a>(m: &'a Message, name: &str) -> Option<&'a str> {
    m.headers()
        .iter()
        .rev()
        .find(|h| h.name().as_str() == name)
        .and_then(|h| h.value().as_string().ok())
        .map(|s| s.as_str().trim())
        .filter(|s| !s.is_empty())
}

/// Read the `:exception-type` header of an exception frame.
///
/// The last header with that name wins, as in the SDK. The result is `None`
/// for an invalid frame, for a missing header, for a header that is not a
/// string, and for an empty or blank value.
fn exception_type_code(raw: &RawMessage) -> Option<String> {
    match raw {
        RawMessage::Decoded(m) => last_string_header(m, ":exception-type").map(normalize_code),
        _ => None,
    }
}

/// Returns `true` for the eight codes that [`classify`] maps to a specific
/// [`ModelError`] when `served_expired` is `false`, as on every stream path.
fn is_known_code(code: &str) -> bool {
    matches!(
        code,
        "ThrottlingException"
            | "ServiceUnavailableException"
            | "ModelNotReadyException"
            | "InternalServerException"
            | "ModelStreamErrorException"
            | "ModelTimeoutException"
            | "AccessDeniedException"
            | "ValidationException"
    )
}

/// Classify a frame that the SDK could not decode into a modeled error.
///
/// The `:message-type` header selects the frame kind. An `error` frame has
/// `:error-code` and `:error-message`. An `exception` frame has
/// `:exception-type`, and its message comes from the payload. The result is
/// `None` for any other frame, for a missing or unknown code, and for an
/// invalid frame.
fn classify_frame(raw: &RawMessage) -> Option<ModelError> {
    let RawMessage::Decoded(m) = raw else {
        return None;
    };
    let message_type = last_string_header(m, ":message-type")?;
    let (code, message) = match message_type {
        "error" => (
            last_string_header(m, ":error-code").map(normalize_code)?,
            last_string_header(m, ":error-message")
                .unwrap_or("")
                .to_owned(),
        ),
        "exception" => (exception_type_code(raw)?, frame_message(m.payload())),
        _ => return None,
    };
    tracing::debug!(
        target: "paigasus::bedrock::stream",
        message_type,
        code = code.as_str(),
        len = message.len(),
        "bedrock stream frame error"
    );
    if !is_known_code(&code) {
        return None;
    }
    // A stream frame never follows a send that served stale credentials.
    Some(classify(Some(&code), None, &message, None, false))
}

/// The most bytes that `frame_message` returns from a lossy payload.
const FRAME_MESSAGE_MAX: usize = 4096;

/// Get the message text from the payload of an exception frame.
///
/// A JSON object gives the first of the string members `message`, `Message`
/// and `errorMessage`. Any other payload gives its lossy UTF-8 text, cut at
/// the last character boundary at or below 4096 bytes. The text can contain
/// raw JSON. The function does not panic on any input.
fn frame_message(payload: &[u8]) -> String {
    if let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(payload)
    {
        if let Some(s) = ["message", "Message", "errorMessage"]
            .iter()
            .find_map(|k| map.get(*k).and_then(|v| v.as_str()))
        {
            return s.to_owned();
        }
    }
    let mut text = String::from_utf8_lossy(payload).into_owned();
    if text.len() > FRAME_MESSAGE_MAX {
        let mut cut = FRAME_MESSAGE_MAX;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    text
}

/// Change the first character to ASCII uppercase. The function works on
/// characters, not bytes, so a non-ASCII first character does not panic.
fn normalize_code(code: &str) -> String {
    let mut chars = code.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

/// Map a Bedrock SDK [`SdkError`] whose response type is the concrete HTTP
/// response to a [`ModelError`], extracting `Retry-After` header and HTTP
/// status from the raw response.
///
/// A `DispatchFailure` that holds a `RejectedCredentialsError` gives a
/// `Transport` error with the text of that refusal.
///
/// A `DispatchFailure` that holds a `CredentialsError` of the class
/// `NonRecoverable`, `SourceExpired` or `InvalidConfiguration` gives a
/// `Refused` error. Its reason contains the texts of the error chain.
///
/// Each other `DispatchFailure` gives a `Transport` error.
///
/// This is the preferred variant for the initial `fluent.send()` call on a
/// Bedrock operation, where the SDK returns
/// `SdkError<E, aws_smithy_runtime_api::client::orchestrator::HttpResponse>`.
pub(crate) fn map_sdk_http_error<E>(
    err: SdkError<E, aws_smithy_runtime_api::http::Response>,
    served_expired: bool,
) -> ModelError
where
    E: ProvideErrorMetadata + std::fmt::Debug,
{
    match &err {
        SdkError::ServiceError(svc) => {
            let code = svc.err().code();
            let message = svc.err().message().unwrap_or("");
            let raw = svc.raw();
            let status = Some(raw.status().as_u16());
            let retry_after_ms = parse_retry_after_ms(raw.headers());
            if matches!(code, Some("ExpiredToken" | "ExpiredTokenException")) {
                tracing::debug!(
                    target: "paigasus::bedrock::credentials",
                    code = code.unwrap_or(""),
                    served_expired,
                    "bedrock expired token"
                );
            }
            classify(code, status, message, retry_after_ms, served_expired)
        }
        SdkError::DispatchFailure(failure)
            if failure.as_connector_error().is_some_and(|e| is_refusal(e)) =>
        {
            tracing::debug!(
                target: "paigasus::bedrock::credentials",
                "the request was not sent: the cached credentials are already rejected"
            );
            ModelError::Transport(RejectedCredentialsError.to_string())
        }
        SdkError::DispatchFailure(failure) => match failure.as_connector_error() {
            Some(e) if is_permanent_identity_failure(e) => {
                tracing::debug!(
                    target: "paigasus::bedrock::credentials",
                    "the credential load failed permanently"
                );
                ModelError::Refused {
                    reason: identity_failure_reason(e),
                }
            }
            _ => ModelError::Transport(format!("{err:?}")),
        },
        SdkError::TimeoutError(_)
        | SdkError::ConstructionFailure(_)
        | SdkError::ResponseError(_) => ModelError::Transport(format!("{err:?}")),
        // Non-exhaustive: treat any future variant as transport.
        _ => ModelError::Transport(format!("{err:?}")),
    }
}

/// Returns `true` when `error` or one of its sources is the refusal to send a
/// rejected credential.
fn is_refusal(error: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(error), |e| e.source()).any(|e| e.is::<RejectedCredentialsError>())
}

/// Returns `true` when `error` or one of its sources is a credential error of a
/// class that the provider treats as permanent.
fn is_permanent_identity_failure(error: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(error), |e| e.source()).any(|e| {
        matches!(
            e.downcast_ref::<CredentialsError>(),
            Some(
                CredentialsError::NonRecoverable(_)
                    | CredentialsError::SourceExpired(_)
                    | CredentialsError::InvalidConfiguration(_)
            )
        )
    })
}

/// Make the reason text of a permanent identity failure.
///
/// The text has the prefix `bedrock credentials: ` and then the texts of the
/// errors below `error`, joined with `: `. A text that is equal to the text
/// before it appears one time only.
fn identity_failure_reason(error: &ConnectorError) -> String {
    // Use `cause()`, not `source()`. The SDK's `SsoTokenProviderError`
    // implements only `cause()`. The default `cause()` calls `source()`.
    #[allow(deprecated)]
    fn below(error: &dyn std::error::Error) -> Option<&dyn std::error::Error> {
        error.cause()
    }

    let mut texts: Vec<String> = std::iter::successors(below(error), |e| below(*e))
        .map(|e| e.to_string())
        .collect();
    texts.dedup();
    format!("bedrock credentials: {}", texts.join(": "))
}

/// Map a failed send to a [`SendFailure`].
///
/// The raw code and message of a `ServiceError` are read before the error is
/// mapped by [`map_sdk_http_error`]. All other variants are not a rejection
/// of a forced tool choice.
pub(crate) fn send_failure<E>(
    err: SdkError<E, aws_smithy_runtime_api::http::Response>,
    served_expired: bool,
) -> SendFailure
where
    E: ProvideErrorMetadata + std::fmt::Debug,
{
    let forced_choice_rejected = match &err {
        SdkError::ServiceError(svc) => {
            is_forced_choice_rejection(svc.err().code(), svc.err().message().unwrap_or(""))
        }
        _ => false,
    };
    SendFailure {
        forced_choice_rejected,
        error: map_sdk_http_error(err, served_expired),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── parse_retry_after_ms tests ────────────────────────────────────────────

    fn make_headers(pairs: &[(&str, &str)]) -> Headers {
        let mut h = Headers::new();
        for (k, v) in pairs {
            h.insert(k.to_string(), v.to_string());
        }
        h
    }

    #[test]
    fn parse_retry_after_integer_seconds_to_ms() {
        let h = make_headers(&[("retry-after", "30")]);
        assert_eq!(parse_retry_after_ms(&h), Some(30_000));
    }

    #[test]
    fn parse_retry_after_missing_returns_none() {
        let h = make_headers(&[]);
        assert_eq!(parse_retry_after_ms(&h), None);
    }

    #[test]
    fn parse_retry_after_http_date_returns_none() {
        // HTTP-date format is not supported; return None rather than panic.
        let h = make_headers(&[("retry-after", "Wed, 21 Oct 2015 07:28:00 GMT")]);
        assert_eq!(parse_retry_after_ms(&h), None);
    }

    #[test]
    fn parse_retry_after_non_numeric_returns_none() {
        let h = make_headers(&[("retry-after", "soon")]);
        assert_eq!(parse_retry_after_ms(&h), None);
    }

    // ── classify tests ────────────────────────────────────────────────────────

    #[test]
    fn throttling_maps_to_rate_limited() {
        match classify(
            Some("ThrottlingException"),
            Some(429),
            "slow down",
            Some(2000),
            false,
        ) {
            ModelError::RateLimited { retry_after_ms } => {
                assert_eq!(retry_after_ms, Some(2000));
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    #[test]
    fn throttling_without_retry_after() {
        assert!(matches!(
            classify(Some("ThrottlingException"), None, "slow", None, false),
            ModelError::RateLimited {
                retry_after_ms: None
            }
        ));
    }

    #[test]
    fn service_unavailable_maps_to_unavailable() {
        assert!(matches!(
            classify(
                Some("ServiceUnavailableException"),
                Some(503),
                "down",
                None,
                false
            ),
            ModelError::Unavailable
        ));
    }

    #[test]
    fn model_not_ready_maps_to_unavailable() {
        assert!(matches!(
            classify(
                Some("ModelNotReadyException"),
                None,
                "not ready",
                None,
                false
            ),
            ModelError::Unavailable
        ));
    }

    #[test]
    fn internal_server_exception_maps_to_unavailable() {
        assert!(matches!(
            classify(
                Some("InternalServerException"),
                Some(500),
                "boom",
                None,
                false
            ),
            ModelError::Unavailable
        ));
    }

    #[test]
    fn model_stream_error_maps_to_unavailable() {
        assert!(matches!(
            classify(
                Some("ModelStreamErrorException"),
                None,
                "stream error",
                None,
                false
            ),
            ModelError::Unavailable
        ));
    }

    #[test]
    fn model_timeout_maps_to_unavailable() {
        assert!(matches!(
            classify(Some("ModelTimeoutException"), None, "timeout", None, false),
            ModelError::Unavailable
        ));
    }

    #[test]
    fn access_denied_maps_to_refused() {
        match classify(
            Some("AccessDeniedException"),
            Some(403),
            "no access",
            None,
            false,
        ) {
            ModelError::Refused { reason } => assert_eq!(reason, "no access"),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    #[test]
    fn validation_exception_too_long_maps_to_context_length() {
        assert!(matches!(
            classify(
                Some("ValidationException"),
                Some(400),
                "prompt is too long: 200k tokens",
                None,
                false
            ),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn validation_exception_maximum_context_maps_to_context_length() {
        assert!(matches!(
            classify(
                Some("ValidationException"),
                Some(400),
                "Input length exceeds maximum context length",
                None,
                false
            ),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn validation_exception_other_maps_to_other() {
        assert!(matches!(
            classify(
                Some("ValidationException"),
                Some(400),
                "missing field",
                None,
                false
            ),
            ModelError::Other(_)
        ));
    }

    #[test]
    fn unknown_code_maps_to_other() {
        assert!(matches!(
            classify(Some("UnknownFutureException"), None, "idk", None, false),
            ModelError::Other(_)
        ));
    }

    #[test]
    fn none_code_maps_to_other() {
        assert!(matches!(
            classify(None, None, "no code", None, false),
            ModelError::Other(_)
        ));
    }

    // ── forced-choice rejection classifier (SMA-839) ──────────────────────────

    const MODEL_LAYER: &str = "The model returned the following errors: tool_choice: type \"tool\" and \"any\" are not supported for this model.";
    const BEDROCK_LAYER: &str = "This model doesn't support the toolConfig.toolChoice.any field. Remove toolConfig.toolChoice.any and try again.";

    #[test]
    fn forced_choice_rejection_matches_both_patterns() {
        assert!(is_forced_choice_rejection(
            Some("ValidationException"),
            MODEL_LAYER
        ));
        assert!(is_forced_choice_rejection(
            Some("ValidationException"),
            BEDROCK_LAYER
        ));
    }

    #[test]
    fn forced_choice_rejection_ignores_near_misses() {
        for msg in [
            "Input is too long for requested model.",
            "output_config: Extra inputs are not permitted",
            "This model doesn't support the outputConfig field.",
            "The toolConfig field must be defined when using toolUse and toolResult content blocks.",
        ] {
            assert!(
                !is_forced_choice_rejection(Some("ValidationException"), msg),
                "{msg}"
            );
        }
        assert!(!is_forced_choice_rejection(
            Some("ThrottlingException"),
            MODEL_LAYER
        ));
        assert!(!is_forced_choice_rejection(None, MODEL_LAYER));
    }

    fn service_error(
        code: &str,
        message: &str,
        status: u16,
    ) -> SdkError<aws_smithy_types::error::ErrorMetadata, aws_smithy_runtime_api::http::Response>
    {
        let meta = aws_smithy_types::error::ErrorMetadata::builder()
            .code(code)
            .message(message)
            .build();
        let raw = aws_smithy_runtime_api::http::Response::new(
            aws_smithy_runtime_api::http::StatusCode::try_from(status).expect("status"),
            aws_smithy_types::body::SdkBody::empty(),
        );
        SdkError::service_error(meta, raw)
    }

    #[test]
    fn send_failure_flags_a_forced_choice_rejection() {
        let f = send_failure(
            service_error("ValidationException", BEDROCK_LAYER, 400),
            false,
        );
        assert!(f.forced_choice_rejected);
        assert!(matches!(f.error, ModelError::Other(_)));
    }

    #[test]
    fn send_failure_keeps_other_errors_unflagged() {
        let f = send_failure(
            service_error("ThrottlingException", "slow down", 429),
            false,
        );
        assert!(!f.forced_choice_rejected);
        assert!(matches!(f.error, ModelError::RateLimited { .. }));
        let f = send_failure(
            service_error(
                "ValidationException",
                "Input is too long for requested model.",
                400,
            ),
            false,
        );
        assert!(!f.forced_choice_rejected);
        assert!(matches!(f.error, ModelError::ContextLengthExceeded));
    }

    // ── expired token from a stale marked identity (SMA-947) ──────────────────

    const EXPIRED_CODES: [&str; 2] = ["ExpiredToken", "ExpiredTokenException"];
    const EXPIRED_MSG: &str = "The security token included in the request is expired";

    #[test]
    fn expired_token_with_a_served_expired_identity_is_transport() {
        for code in EXPIRED_CODES {
            match classify(Some(code), Some(403), EXPIRED_MSG, None, true) {
                ModelError::Transport(t) => {
                    assert!(t.contains(code), "{t}");
                    assert!(t.contains("cached credentials"), "{t}");
                }
                other => panic!("expected Transport for {code}, got {other:?}"),
            }
        }
    }

    #[test]
    fn expired_token_without_the_flag_stays_other() {
        for code in EXPIRED_CODES {
            match classify(Some(code), Some(403), EXPIRED_MSG, None, false) {
                ModelError::Other(e) => assert!(e.to_string().contains(code)),
                other => panic!("expected Other for {code}, got {other:?}"),
            }
        }
    }

    #[test]
    fn the_flag_changes_no_other_code() {
        assert!(matches!(
            classify(Some("AccessDeniedException"), Some(403), "x", None, true),
            ModelError::Refused { .. }
        ));
        assert!(matches!(
            classify(None, None, "x", None, true),
            ModelError::Other(_)
        ));
    }

    #[test]
    fn send_failure_passes_the_flag() {
        let f = send_failure(service_error("ExpiredTokenException", "expired", 403), true);
        assert!(matches!(f.error, ModelError::Transport(_)));
        let f = send_failure(
            service_error("ExpiredTokenException", "expired", 403),
            false,
        );
        assert!(matches!(f.error, ModelError::Other(_)));
    }

    // ── refusal to send a rejected credential (SMA-948) ──────────────────────

    #[derive(Debug, thiserror::Error)]
    #[error("wrapper")]
    struct Wrapper(#[source] RejectedCredentialsError);

    fn dispatch_error(source: Box<dyn std::error::Error + Send + Sync>) -> ModelError {
        let err: SdkError<
            aws_smithy_types::error::ErrorMetadata,
            aws_smithy_runtime_api::http::Response,
        > = SdkError::dispatch_failure(ConnectorError::other(source, None));
        map_sdk_http_error(err, false)
    }

    fn transport_text(source: Box<dyn std::error::Error + Send + Sync>) -> String {
        match dispatch_error(source) {
            ModelError::Transport(t) => t,
            other => panic!("expected Transport, got {other:?}"),
        }
    }

    #[test]
    fn a_refusal_gives_its_own_transport_text() {
        let expected = RejectedCredentialsError.to_string();
        assert_eq!(
            expected,
            "bedrock: the request was not sent. Bedrock already rejected the cached credentials as expired, and the credential cache has no new ones yet"
        );
        assert_eq!(transport_text(RejectedCredentialsError.into()), expected);
        assert_eq!(
            transport_text(Wrapper(RejectedCredentialsError).into()),
            expected
        );
        let other = transport_text("boom".into());
        assert!(other.contains("boom"), "{other}");
        assert!(!other.contains("was not sent"), "{other}");
    }

    // ── permanent identity failures (SMA-949) ────────────────────────────────

    type BoxErr = Box<dyn std::error::Error + Send + Sync>;

    fn refused_reason(source: BoxErr) -> String {
        match dispatch_error(source) {
            ModelError::Refused { reason } => reason,
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    fn permanent() -> [CredentialsError; 3] {
        [
            CredentialsError::non_recoverable("the cause"),
            CredentialsError::source_expired("the cause"),
            CredentialsError::invalid_configuration("the cause"),
        ]
    }

    #[test]
    fn a_permanent_identity_failure_is_refused() {
        for err in permanent() {
            let reason = refused_reason(err.into());
            assert!(reason.starts_with("bedrock credentials: "), "{reason}");
            assert!(reason.ends_with(": the cause"), "{reason}");
        }
    }

    #[test]
    fn a_permanent_identity_failure_below_a_provider_error_is_refused() {
        for err in permanent() {
            let reason = refused_reason(CredentialsError::provider_error(err).into());
            assert!(reason.ends_with(": the cause"), "{reason}");
        }
    }

    #[test]
    fn a_permanent_failure_of_the_source_credentials_of_a_role_is_refused() {
        // An assume role call whose own credentials come from an expired SSO session.
        let inner: SdkError<
            aws_smithy_types::error::ErrorMetadata,
            aws_smithy_runtime_api::http::Response,
        > = SdkError::dispatch_failure(ConnectorError::other(
            CredentialsError::source_expired("the cause").into(),
            None,
        ));
        let reason = refused_reason(CredentialsError::provider_error(inner).into());
        assert!(reason.ends_with(": the cause"), "{reason}");
    }

    #[test]
    fn other_identity_failures_stay_transport() {
        let errors: [BoxErr; 6] = [
            CredentialsError::provider_error("boom").into(),
            CredentialsError::unhandled("boom").into(),
            CredentialsError::provider_timed_out(std::time::Duration::from_secs(5)).into(),
            CredentialsError::not_loaded("boom").into(),
            CredentialsError::not_loaded_no_source().into(),
            "boom".into(),
        ];
        for err in errors {
            let text = err.to_string();
            assert!(
                matches!(dispatch_error(err), ModelError::Transport(_)),
                "{text}"
            );
        }
    }

    /// Implements only the deprecated `cause()`, as `SsoTokenProviderError` does.
    #[derive(Debug)]
    struct CauseOnly(std::io::Error);

    impl std::fmt::Display for CauseOnly {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("outer")
        }
    }

    impl std::error::Error for CauseOnly {
        fn cause(&self) -> Option<&dyn std::error::Error> {
            Some(&self.0)
        }
    }

    #[test]
    fn the_reason_contains_a_cause_that_source_does_not_give() {
        let io = std::io::Error::other("/home/x/token.json is missing");
        let reason = refused_reason(CredentialsError::non_recoverable(CauseOnly(io)).into());
        assert!(
            reason.ends_with("outer: /home/x/token.json is missing"),
            "{reason}"
        );
    }

    #[test]
    fn the_reason_does_not_repeat_a_text() {
        let inner = CredentialsError::non_recoverable("the cause");
        let reason = refused_reason(CredentialsError::non_recoverable(inner).into());
        assert_eq!(
            reason,
            "bedrock credentials: a non-recoverable error occurred while loading credentials: the cause"
        );
    }

    // ── billing errors (SMA-915) ──────────────────────────────────────────────

    // HAND-AUTHORED, not captured. Source: the SMA-915 ticket text. The full
    // message is not verified on the wire. Only the marker is known.
    const BILLING_MSG: &str =
        "Model access is denied due to INVALID_PAYMENT_INSTRUMENT: a valid payment instrument must be provided.";

    #[test]
    fn invalid_payment_instrument_maps_to_quota_exceeded() {
        match classify(
            Some("AccessDeniedException"),
            Some(403),
            BILLING_MSG,
            None,
            false,
        ) {
            ModelError::QuotaExceeded { message } => assert_eq!(message, BILLING_MSG),
            other => panic!("expected QuotaExceeded, got {other:?}"),
        }
    }

    #[test]
    fn invalid_payment_instrument_needs_the_access_denied_code() {
        assert!(matches!(
            classify(
                Some("ValidationException"),
                Some(400),
                BILLING_MSG,
                None,
                false
            ),
            ModelError::Other(_)
        ));
        assert!(matches!(
            classify(None, None, BILLING_MSG, None, false),
            ModelError::Other(_)
        ));
    }

    #[test]
    fn send_error_invalid_payment_instrument_maps_to_quota_exceeded() {
        let err = service_error("AccessDeniedException", BILLING_MSG, 403);
        assert!(matches!(
            map_sdk_http_error(err, false),
            ModelError::QuotaExceeded { .. }
        ));
    }

    // ── stream exception codes (SMA-940) ──────────────────────────────────────

    use aws_smithy_types::event_stream::{Header, HeaderValue};

    fn exception_type(v: &str) -> Header {
        Header::new(":exception-type", HeaderValue::String(v.to_owned().into()))
    }

    fn stream_err(
        payload_code: Option<&str>,
        message: &str,
        headers: Vec<Header>,
    ) -> SdkError<aws_smithy_types::error::ErrorMetadata, RawMessage> {
        let mut b = aws_smithy_types::error::ErrorMetadata::builder().message(message);
        if let Some(c) = payload_code {
            b = b.code(c);
        }
        let raw = RawMessage::Decoded(Message::new_from_parts(headers, b"{}".to_vec()));
        SdkError::service_error(b.build(), raw)
    }

    #[test]
    fn header_only_maps_each_modeled_exception() {
        let rate = map_stream_error(stream_err(
            None,
            "",
            vec![exception_type("throttlingException")],
        ));
        assert!(matches!(
            rate,
            ModelError::RateLimited {
                retry_after_ms: None
            }
        ));
        for h in [
            "serviceUnavailableException",
            "internalServerException",
            "modelStreamErrorException",
        ] {
            assert!(
                matches!(
                    map_stream_error(stream_err(None, "", vec![exception_type(h)])),
                    ModelError::Unavailable
                ),
                "{h}"
            );
        }
        assert!(matches!(
            map_stream_error(stream_err(
                None,
                "Input is too long for requested model.",
                vec![exception_type("validationException")]
            )),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn header_only_access_denied_maps_to_refused_or_quota() {
        let h = || vec![exception_type("accessDeniedException")];
        match map_stream_error(stream_err(None, "no access", h())) {
            ModelError::Refused { reason } => assert_eq!(reason, "no access"),
            other => panic!("expected Refused, got {other:?}"),
        }
        assert!(matches!(
            map_stream_error(stream_err(None, BILLING_MSG, h())),
            ModelError::QuotaExceeded { .. }
        ));
    }

    #[test]
    fn payload_code_wins_over_header() {
        let err = stream_err(
            Some("ValidationException"),
            "missing field",
            vec![exception_type("throttlingException")],
        );
        assert!(matches!(map_stream_error(err), ModelError::Other(_)));
    }

    #[test]
    fn lower_camel_payload_code_is_normalized() {
        let err = stream_err(Some("throttlingException"), "", vec![]);
        assert!(matches!(
            map_stream_error(err),
            ModelError::RateLimited { .. }
        ));
    }

    #[test]
    fn empty_payload_code_falls_back_to_header() {
        for code in ["", "  "] {
            let err = stream_err(Some(code), "", vec![exception_type("throttlingException")]);
            assert!(
                matches!(map_stream_error(err), ModelError::RateLimited { .. }),
                "{code:?}"
            );
        }
    }

    #[test]
    fn payload_code_is_trimmed_before_classify() {
        let err = stream_err(Some(" ThrottlingException "), "", vec![]);
        assert!(matches!(
            map_stream_error(err),
            ModelError::RateLimited { .. }
        ));
    }

    #[test]
    fn last_exception_type_header_wins() {
        let err = stream_err(
            None,
            "",
            vec![
                exception_type("validationException"),
                exception_type("throttlingException"),
            ],
        );
        assert!(matches!(
            map_stream_error(err),
            ModelError::RateLimited { .. }
        ));
    }

    #[test]
    fn non_ascii_first_char_does_not_panic() {
        for h in ["éxception", "x", "ß"] {
            let err = stream_err(None, "", vec![exception_type(h)]);
            assert!(matches!(map_stream_error(err), ModelError::Other(_)), "{h}");
        }
    }

    #[test]
    fn unknown_header_names_the_exception() {
        let err = stream_err(None, "", vec![exception_type("fooException")]);
        match map_stream_error(err) {
            ModelError::Other(e) => assert!(e.to_string().contains("FooException")),
            other => panic!("expected Other, got {other:?}"),
        }
    }

    // The SDK cannot produce this: `parse_response_headers` rejects such a
    // frame before `unmarshall`.
    #[test]
    fn no_header_gives_other() {
        let err = stream_err(None, "", vec![]);
        assert!(matches!(map_stream_error(err), ModelError::Other(_)));
    }

    // The SDK cannot produce this: `parse_response_headers` rejects such a
    // frame before `unmarshall`.
    #[test]
    fn non_string_header_gives_other() {
        let h = Header::new(":exception-type", HeaderValue::Int32(1));
        let err = stream_err(None, "", vec![h]);
        assert!(matches!(map_stream_error(err), ModelError::Other(_)));
    }

    // The SDK cannot produce this: `parse_response_headers` rejects such a
    // frame before `unmarshall`.
    #[test]
    fn invalid_raw_message_gives_other() {
        let meta = aws_smithy_types::error::ErrorMetadata::builder().build();
        let err: SdkError<aws_smithy_types::error::ErrorMetadata, RawMessage> =
            SdkError::service_error(meta, RawMessage::Invalid(None));
        assert!(matches!(map_stream_error(err), ModelError::Other(_)));
    }

    #[test]
    fn stream_transport_variants_stay_transport() {
        let err: SdkError<aws_smithy_types::error::ErrorMetadata, RawMessage> =
            SdkError::timeout_error("timed out");
        assert!(matches!(map_stream_error(err), ModelError::Transport(_)));
    }

    #[test]
    fn stream_error_invalid_payment_instrument_maps_with_or_without_a_payload_code() {
        // The SDK reads a stream error code only from the payload, so a frame
        // without it relies on the `:exception-type` header for the code.
        let err = stream_err(Some("AccessDeniedException"), BILLING_MSG, vec![]);
        assert!(matches!(
            map_stream_error(err),
            ModelError::QuotaExceeded { .. }
        ));

        let err = stream_err(
            None,
            BILLING_MSG,
            vec![exception_type("accessDeniedException")],
        );
        assert!(matches!(
            map_stream_error(err),
            ModelError::QuotaExceeded { .. }
        ));

        let err = stream_err(None, BILLING_MSG, vec![]);
        assert!(matches!(map_stream_error(err), ModelError::Other(_)));
    }

    // ── error frames and undecodable exceptions (SMA-943) ─────────────────────

    fn hdr(name: &'static str, v: &str) -> Header {
        Header::new(name, HeaderValue::String(v.to_owned().into()))
    }

    fn response_err(
        headers: Vec<Header>,
        payload: &[u8],
    ) -> SdkError<aws_smithy_types::error::ErrorMetadata, RawMessage> {
        SdkError::response_error(
            "decode failed",
            RawMessage::Decoded(Message::new_from_parts(headers, payload.to_vec())),
        )
    }

    fn error_frame(code: &str, message: Option<&str>) -> Vec<Header> {
        let mut h = vec![hdr(":message-type", "error"), hdr(":error-code", code)];
        if let Some(m) = message {
            h.push(hdr(":error-message", m));
        }
        h
    }

    fn exception_frame(ty: &str) -> Vec<Header> {
        vec![hdr(":message-type", "exception"), exception_type(ty)]
    }

    fn service_err_no_message(
        headers: Vec<Header>,
        payload: &[u8],
    ) -> SdkError<aws_smithy_types::error::ErrorMetadata, RawMessage> {
        let meta = aws_smithy_types::error::ErrorMetadata::builder().build();
        let raw = RawMessage::Decoded(Message::new_from_parts(headers, payload.to_vec()));
        SdkError::service_error(meta, raw)
    }

    #[test]
    fn error_frame_throttling_gives_rate_limited() {
        let err = response_err(error_frame("ThrottlingException", None), b"");
        assert!(matches!(
            map_stream_error(err),
            ModelError::RateLimited {
                retry_after_ms: None
            }
        ));
    }

    #[test]
    fn error_frame_code_is_trimmed_and_normalized() {
        let err = response_err(error_frame(" throttlingException ", None), b"");
        assert!(matches!(
            map_stream_error(err),
            ModelError::RateLimited { .. }
        ));
    }

    #[test]
    fn error_frame_access_denied_gives_refused_or_quota() {
        let err = response_err(error_frame("AccessDeniedException", Some("no access")), b"");
        match map_stream_error(err) {
            ModelError::Refused { reason } => assert_eq!(reason, "no access"),
            other => panic!("expected Refused, got {other:?}"),
        }
        let err = response_err(error_frame("AccessDeniedException", Some(BILLING_MSG)), b"");
        assert!(matches!(
            map_stream_error(err),
            ModelError::QuotaExceeded { .. }
        ));
    }

    #[test]
    fn error_frame_validation_too_long_gives_context_length() {
        let err = response_err(
            error_frame("ValidationException", Some("Input is too long")),
            b"",
        );
        assert!(matches!(
            map_stream_error(err),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn error_frame_unknown_code_stays_transport() {
        for code in ["InternalFailure", "FooException"] {
            let err = response_err(error_frame(code, Some("x")), b"");
            assert!(
                matches!(map_stream_error(err), ModelError::Transport(_)),
                "{code}"
            );
        }
    }

    #[test]
    fn error_frame_without_usable_code_stays_transport() {
        let cases: Vec<Vec<Header>> = vec![
            vec![hdr(":message-type", "error")],
            vec![hdr(":message-type", "error"), hdr(":error-code", "  ")],
            vec![
                hdr(":message-type", "error"),
                Header::new(":error-code", HeaderValue::Int32(1)),
            ],
        ];
        for h in cases {
            let err = response_err(h, b"");
            assert!(matches!(map_stream_error(err), ModelError::Transport(_)));
        }
    }

    #[test]
    fn error_frame_without_message_uses_empty() {
        let err = response_err(error_frame("AccessDeniedException", None), b"");
        match map_stream_error(err) {
            ModelError::Refused { reason } => assert_eq!(reason, ""),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    #[test]
    fn last_error_code_header_wins() {
        let mut h = error_frame("ValidationException", None);
        h.push(hdr(":error-code", "ThrottlingException"));
        assert!(matches!(
            map_stream_error(response_err(h, b"")),
            ModelError::RateLimited { .. }
        ));
    }

    #[test]
    fn last_message_type_header_wins() {
        let mut h = error_frame("ThrottlingException", None);
        h.push(Header::new(":message-type", HeaderValue::Int32(1)));
        assert!(matches!(
            map_stream_error(response_err(h, b"")),
            ModelError::Transport(_)
        ));
    }

    #[test]
    fn exception_frame_non_string_message_uses_payload_text() {
        let err = response_err(
            exception_frame("validationException"),
            br#"{"message":{"t":"Input is too long"}}"#,
        );
        assert!(matches!(
            map_stream_error(err),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn exception_frame_string_message_keys() {
        for payload in [
            br#"{"message":"m"}"#.as_slice(),
            br#"{"Message":"m"}"#.as_slice(),
            br#"{"errorMessage":"m"}"#.as_slice(),
        ] {
            let err = response_err(exception_frame("validationException"), payload);
            match map_stream_error(err) {
                ModelError::Other(e) => {
                    let t = e.to_string();
                    assert!(t.contains(": m"), "{t}");
                    assert!(!t.contains('{'), "{t}");
                }
                other => panic!("expected Other, got {other:?}"),
            }
        }
    }

    #[test]
    fn exception_frame_header_wins_over_payload_type() {
        let err = response_err(
            exception_frame("throttlingException"),
            br#"{"__type":"ValidationException","message":5}"#,
        );
        assert!(matches!(
            map_stream_error(err),
            ModelError::RateLimited { .. }
        ));
    }

    // Unit-only unless the conformance suite proves the SDK routes these
    // payloads to `ResponseError`.
    #[test]
    fn exception_frame_lossy_cases() {
        let err = response_err(exception_frame("validationException"), br#""too long""#);
        assert!(matches!(
            map_stream_error(err),
            ModelError::ContextLengthExceeded
        ));
        let err = response_err(exception_frame("validationException"), b"   ");
        assert!(matches!(map_stream_error(err), ModelError::Other(_)));
    }

    #[test]
    fn frame_message_cuts_at_char_boundary() {
        let m = frame_message(&"é".repeat(3000).into_bytes());
        assert_eq!(m.len(), 4096);
        assert!(m.chars().all(|c| c == 'é'));
        let mut p = vec![b'a'; 4095];
        p.push(0xFF);
        p.extend_from_slice(b"abc");
        assert_eq!(frame_message(&p).len(), 4095);
        assert_eq!(frame_message(b""), "");
    }

    #[test]
    fn known_codes_match_classify() {
        for c in [
            "ThrottlingException",
            "ServiceUnavailableException",
            "ModelNotReadyException",
            "InternalServerException",
            "ModelStreamErrorException",
            "ModelTimeoutException",
            "AccessDeniedException",
            "ValidationException",
        ] {
            assert!(is_known_code(c), "{c}");
            // ValidationException with an empty message is `Other`, so skip it.
            if c != "ValidationException" {
                assert!(
                    !matches!(
                        classify(Some(c), None, "", None, false),
                        ModelError::Other(_)
                    ),
                    "{c}"
                );
            }
        }
        // Without the flag, the expired-token codes give `Other`, so they are not
        // known codes. A stream frame that carries one stays `Transport`.
        for c in ["ExpiredToken", "ExpiredTokenException"] {
            assert!(!is_known_code(c), "{c}");
            assert!(
                matches!(
                    classify(Some(c), None, "", None, false),
                    ModelError::Other(_)
                ),
                "{c}"
            );
        }
    }

    #[test]
    fn error_frame_expired_token_stays_transport() {
        for c in ["ExpiredToken", "ExpiredTokenException"] {
            let err = response_err(error_frame(c, Some("expired")), b"");
            assert!(
                matches!(map_stream_error(err), ModelError::Transport(_)),
                "{c}"
            );
        }
    }

    #[test]
    fn exception_frame_without_usable_type_stays_transport() {
        let err = response_err(vec![hdr(":message-type", "exception")], b"{}");
        assert!(matches!(map_stream_error(err), ModelError::Transport(_)));
    }

    #[test]
    fn other_frames_stay_transport() {
        let cases: Vec<Vec<Header>> = vec![
            vec![
                hdr(":message-type", "event"),
                exception_type("throttlingException"),
            ],
            vec![exception_type("throttlingException")],
            vec![
                Header::new(":message-type", HeaderValue::Int32(1)),
                exception_type("throttlingException"),
            ],
            vec![
                hdr(":message-type", "bogus"),
                exception_type("throttlingException"),
            ],
        ];
        for h in cases {
            assert!(matches!(
                map_stream_error(response_err(h, b"{}")),
                ModelError::Transport(_)
            ));
        }
        let err: SdkError<aws_smithy_types::error::ErrorMetadata, RawMessage> =
            SdkError::response_error("bad", RawMessage::Invalid(None));
        assert!(matches!(map_stream_error(err), ModelError::Transport(_)));
    }

    #[test]
    fn service_error_without_message_uses_payload() {
        let payload = format!(r#"{{"message":{{"x":"{BILLING_MSG}"}}}}"#);
        let err = service_err_no_message(
            vec![exception_type("accessDeniedException")],
            payload.as_bytes(),
        );
        assert!(matches!(
            map_stream_error(err),
            ModelError::QuotaExceeded { .. }
        ));
        let err = service_err_no_message(vec![exception_type("accessDeniedException")], b"{}");
        match map_stream_error(err) {
            ModelError::Refused { reason } => assert_eq!(reason, "{}"),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    #[test]
    fn service_error_validation_without_message_reads_payload() {
        // Documents the accepted option A change: the payload text feeds the validation rule.
        let err = service_err_no_message(
            vec![exception_type("validationException")],
            br#"{"detail":"input too long"}"#,
        );
        assert!(matches!(
            map_stream_error(err),
            ModelError::ContextLengthExceeded
        ));
        let err = service_err_no_message(vec![exception_type("validationException")], b"{}");
        assert!(matches!(map_stream_error(err), ModelError::Other(_)));
    }

    #[test]
    fn service_error_empty_message_is_kept() {
        let err = stream_err(None, "", vec![exception_type("accessDeniedException")]);
        match map_stream_error(err) {
            ModelError::Refused { reason } => assert_eq!(reason, ""),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    #[test]
    fn service_error_invalid_raw_without_message_uses_empty() {
        let meta = aws_smithy_types::error::ErrorMetadata::builder()
            .code("AccessDeniedException")
            .build();
        let err: SdkError<aws_smithy_types::error::ErrorMetadata, RawMessage> =
            SdkError::service_error(meta, RawMessage::Invalid(None));
        match map_stream_error(err) {
            ModelError::Refused { reason } => assert_eq!(reason, ""),
            other => panic!("expected Refused, got {other:?}"),
        }
    }
}
