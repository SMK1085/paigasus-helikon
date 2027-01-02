//! Own SSE transport for the OpenAI backends.
//!
//! Sends one POST, maps a non-2xx status to a [`ModelError`], and turns a 2xx
//! body into a stream of raw `data:` strings. It does no retry and it logs no
//! response body. A failed POST also gives the status and the `code` of the
//! error object, so that the Responses backend can decide on a second request.

use std::time::Duration;

use async_openai::config::{Config, OpenAIConfig};
use eventsource_stream::EventStreamError;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use paigasus_helikon_core::ModelError;

use crate::backend::cut_guard::cut_kind;
use crate::error::{classify_api_error, read_error_fields, ErrorOrigin};
use crate::sse_body::sse_events;

/// A stream of raw SSE `data:` strings.
pub(crate) type SseStream = BoxStream<'static, Result<String, SseError>>;

/// An error of the SSE stream.
pub(crate) struct SseError {
    /// The mapped error.
    pub(crate) error: ModelError,
    /// The kind of the cut, if the response body was cut. `None` for a
    /// decoding error of the SSE parser.
    pub(crate) cut: Option<&'static str>,
}

/// A failed POST.
///
/// It has no `Debug` form, so that no line can write `code` or the message of
/// `error` by accident.
pub(crate) struct PostError {
    /// The mapped error.
    pub error: ModelError,
    /// The HTTP status of the answer. `None` if there was no answer.
    pub status: Option<reqwest::StatusCode>,
    /// The `error.code` of the body, for a decision only: never log it.
    pub code: Option<String>,
}

/// POST `body` as JSON to `config.url(path)` and return the SSE `data:` strings.
///
/// The request matches async-openai: same URL, query, headers and JSON body.
/// A non-2xx status gives one mapped error and no retry. A 5xx maps from the
/// status alone. The body of every other non-2xx status is read with a time
/// limit and a size limit.
pub(crate) async fn post_sse<B: serde::Serialize>(
    http: reqwest::Client,
    config: OpenAIConfig,
    path: &'static str,
    body: &B,
) -> Result<SseStream, PostError> {
    let url = config.url(path);
    let response = http
        .post(&url)
        .query(&config.query())
        .headers(config.headers())
        .json(body)
        .send()
        .await
        .map_err(|e| PostError {
            error: transport_error(e),
            status: None,
            code: None,
        })?;

    let status = response.status();
    if !status.is_success() {
        let headers = response.headers().clone();
        // A 5xx maps from the status alone. Do not wait for a body that a
        // stalled server may never finish.
        if status.is_server_error() {
            return Err(PostError {
                error: map_error_status(status, &headers, Ok(&[])),
                status: Some(status),
                code: None,
            });
        }
        // Every other status reads its body with a time limit and a size
        // limit, so that a stalled or large body cannot hold the call. If
        // the read stops, `map_error_status` maps from the status and the
        // reason.
        let body = read_limited_body(response).await;
        let body = body.as_deref().map_err(|r| *r);
        return Err(PostError {
            error: map_error_status(status, &headers, body),
            status: Some(status),
            code: body.ok().and_then(error_code),
        });
    }

    let mut events = sse_events(response.bytes_stream());
    let stream = async_stream::stream! {
        while let Some(item) = events.next().await {
            match item {
                Ok(event) => {
                    if event.data == "[DONE]" {
                        break;
                    }
                    if event.event == "keepalive" {
                        continue;
                    }
                    yield Ok(event.data);
                }
                Err(e) => {
                    yield Err(match e {
                        EventStreamError::Transport(e) => SseError {
                            // Read the kind before `transport_error` takes `e`.
                            cut: Some(cut_kind(&e)),
                            error: transport_error(e),
                        },
                        other => SseError {
                            error: ModelError::Transport(other.to_string()),
                            cut: None,
                        },
                    });
                    break;
                }
            }
        }
    };
    Ok(stream.boxed())
}

/// The `error.code` of an error body, read as `read_error_fields` reads it.
fn error_code(body: &[u8]) -> Option<String> {
    let value = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    read_error_fields(value.get("error")?.as_object()?).code
}

/// Make a `Transport` error from a reqwest error. The text holds no URL.
///
/// The Anthropic, Gemini and LiteLLM crates each have a copy of this function. Keep the texts the same in all four.
fn transport_error(e: reqwest::Error) -> ModelError {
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

/// The time limit for the read of an error body.
///
/// An error body can name an account limit or a context-length error, so the
/// adapter reads it. A server can send the headers and then stall the body.
/// This limit stops the read, so that a stalled body adds at most this time
/// to each attempt.
const ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(2);

/// The size limit for the read of an error body.
///
/// An OpenAI error object is much smaller than this. The limit stops the
/// read of a large body (for example a proxy page), so that the cost of the
/// read stays low.
const ERROR_BODY_MAX_BYTES: usize = 16 * 1024;

/// Read the body of `response` with [`ERROR_BODY_TIMEOUT`] and
/// [`ERROR_BODY_MAX_BYTES`].
///
/// One time limit applies to the whole read. The result is `Err` with the
/// reason (`timeout`, `too_large` or `read_error`) when the time limit
/// expires, when a read fails, or when the body passes the size limit. Each
/// of these cases logs one DEBUG line with the status, the reason and the
/// byte count. No body text reaches the log.
///
/// The Anthropic, Gemini and LiteLLM crates each have a copy of this function
/// and of the two limits, in `src/error_body.rs`. A change of a limit must go
/// to all four copies.
async fn read_limited_body(mut response: reqwest::Response) -> Result<Vec<u8>, &'static str> {
    let status = response.status();
    let mut body = Vec::new();
    let read = tokio::time::timeout(ERROR_BODY_TIMEOUT, async {
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > ERROR_BODY_MAX_BYTES {
                        return Err(("too_large", body.len() + chunk.len()));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => return Ok(()),
                Err(_) => return Err(("read_error", body.len())),
            }
        }
    })
    .await;
    let (reason, bytes) = match read {
        Ok(Ok(())) => return Ok(body),
        Ok(Err(stop)) => stop,
        Err(_) => ("timeout", body.len()),
    };
    tracing::debug!(
        target: "paigasus::openai::transport",
        status = status.as_u16(),
        reason,
        bytes,
        "error body not read"
    );
    Err(reason)
}

/// Map a non-2xx status and its body to a [`ModelError`].
///
/// `body` is the body, or the reason that `read_limited_body` stopped.
///
/// Every 5xx status gives `Unavailable`. Every other status reads the `error`
/// object of the body, if there is one, with `read_error_fields`, and
/// classifies it. This read is tolerant, as the in-band read is: a compatible
/// server can send an integer `code` or no `message`. For an object with no
/// message, the error text of the result is a fixed reason.
///
/// With no `error` object, or with an unread body, the status gives the
/// error. A 429 gives `RateLimited`, with the `Retry-After` value (whole
/// seconds) from `headers`. A 402 gives `QuotaExceeded`. A 400, 401, 403,
/// 404 or 413 gives `Rejected` with an empty type. Another status gives
/// `Other`. For a 401 or 403, the message says that the body holds no error
/// object. For the other statuses, a body that is read gives the "malformed"
/// text. An unread body gives the "body not read" text. A body that is not an
/// error object never reaches the error text. No response body reaches a log
/// line.
pub(crate) fn map_error_status(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: Result<&[u8], &'static str>,
) -> ModelError {
    if status.is_server_error() {
        return ModelError::Unavailable;
    }
    let retry_after_ms = parse_retry_after_ms(headers);
    let parsed = body
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok());
    if let Some(error) = parsed
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(serde_json::Value::as_object)
    {
        let f = read_error_fields(error);
        let mapped = classify_api_error(
            ErrorOrigin::Http(status),
            f.code.as_deref(),
            f.ty.as_deref(),
            &f.message,
            retry_after_ms,
        );
        if !f.message.is_empty() {
            return mapped;
        }
        let no_message = format!(
            "openai http {status}: error object has no message ({} bytes)",
            body.map_or(0, <[u8]>::len)
        );
        return match mapped {
            ModelError::Rejected {
                status, error_type, ..
            } => ModelError::Rejected {
                status,
                error_type,
                message: no_message,
            },
            ModelError::Other(_) => ModelError::Other(anyhow::Error::msg(no_message)),
            ModelError::QuotaExceeded { .. } => ModelError::QuotaExceeded {
                message: no_message,
            },
            ModelError::Refused { .. } => ModelError::Refused { reason: no_message },
            other => other,
        };
    }
    let not_an_object = || match body {
        Ok(b) => format!(
            "malformed openai error response (status {status}, {} bytes)",
            b.len()
        ),
        Err(r) => format!("openai error response body not read (status {status}, {r})"),
    };
    match status.as_u16() {
        429 => ModelError::RateLimited { retry_after_ms },
        402 => ModelError::QuotaExceeded {
            message: "openai http 402 payment required".into(),
        },
        code @ (401 | 403) => ModelError::Rejected {
            status: code,
            error_type: String::new(),
            message: match body {
                Ok(b) => format!(
                    "openai http {status}: no openai error object ({} bytes)",
                    b.len()
                ),
                Err(r) => format!("openai http {status}: error body not read ({r})"),
            },
        },
        code @ (400 | 404 | 413) => ModelError::Rejected {
            status: code,
            error_type: String::new(),
            message: not_an_object(),
        },
        _ => ModelError::Other(anyhow::Error::msg(not_an_object())),
    }
}

/// Parse `Retry-After` as whole seconds. The HTTP-date form gives `None`.
fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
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
    use async_openai::config::OpenAIConfig;
    use futures_util::StreamExt;
    use paigasus_helikon_core::ModelError;
    use serde_json::json;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn config(base: &str) -> OpenAIConfig {
        OpenAIConfig::new()
            .with_api_key("sk-test")
            .with_api_base(base)
            .with_org_id("org-1")
            .with_project_id("proj-1")
    }

    fn sse(body: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/event-stream")
    }

    async fn collect(
        server: &MockServer,
        base: String,
        route: &'static str,
    ) -> Vec<Result<String, ModelError>> {
        let _ = server;
        let stream = post_sse(
            reqwest::Client::new(),
            config(&base),
            route,
            &json!({"a":1}),
        )
        .await
        .map_err(|e| e.error)
        .expect("2xx gives a stream");
        stream.map(|item| item.map_err(|e| e.error)).collect().await
    }

    #[tokio::test]
    async fn sends_the_same_request_as_async_openai() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(header("authorization", "Bearer sk-test"))
            .and(header("openai-organization", "org-1"))
            .and(header("openai-project", "proj-1"))
            .and(header("content-type", "application/json"))
            .and(body_json(json!({"a":1})))
            .respond_with(sse("data: {\"x\":1}\n\n"))
            .expect(1)
            .mount(&server)
            .await;
        let items = collect(&server, server.uri(), "/chat/completions").await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].as_ref().unwrap(), "{\"x\":1}");
    }

    #[tokio::test]
    async fn base_url_with_a_path_is_kept() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(sse("data: {\"x\":1}\n\n"))
            .expect(1)
            .mount(&server)
            .await;
        let items = collect(&server, format!("{}/v1", server.uri()), "/responses").await;
        assert_eq!(items.len(), 1);
    }

    #[tokio::test]
    async fn done_ends_the_stream_and_keepalive_is_skipped() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(sse(
                "event: keepalive\ndata: {}\n\ndata: {\"a\":1}\n\ndata: [DONE]\n\ndata: {\"b\":2}\n\n",
            ))
            .mount(&server)
            .await;
        let items = collect(&server, server.uri(), "/chat/completions").await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].as_ref().unwrap(), "{\"a\":1}");
    }

    #[tokio::test]
    async fn unterminated_last_event_gives_no_item() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(sse("data: {\"a\":1}\n\ndata: {\"b\":"))
            .mount(&server)
            .await;
        let items = collect(&server, server.uri(), "/chat/completions").await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].as_ref().unwrap(), "{\"a\":1}");
    }

    #[tokio::test]
    async fn non_sse_200_body_gives_no_item() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(b"{\"id\":\"x\"}".to_vec(), "application/json"),
            )
            .mount(&server)
            .await;
        let items = collect(&server, server.uri(), "/chat/completions").await;
        assert!(items.is_empty());
    }

    #[test]
    fn status_mapping() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        let err = br#"{"error":{"message":"m","type":"t","param":null,"code":null}}"#;
        assert!(matches!(
            map_error_status(StatusCode::UNAUTHORIZED, &HeaderMap::new(), Ok(err)),
            ModelError::Rejected { status: 401, .. }
        ));
        assert!(matches!(
            map_error_status(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), Ok(err)),
            ModelError::RateLimited { .. }
        ));
        assert!(matches!(
            map_error_status(
                StatusCode::SERVICE_UNAVAILABLE,
                &HeaderMap::new(),
                Ok(b"anything")
            ),
            ModelError::Unavailable
        ));
        let e = map_error_status(
            StatusCode::BAD_REQUEST,
            &HeaderMap::new(),
            Ok(b"<html>SMA893_SENTINEL_t</html>"),
        );
        assert!(
            matches!(e, ModelError::Rejected { status: 400, .. }),
            "{e:?}"
        );
        let text = e.to_string();
        assert!(!text.contains("SMA893_SENTINEL_t"), "{text}");
        assert!(
            text.contains("malformed openai error response (status 400"),
            "{text}"
        );
    }

    #[test]
    fn every_5xx_gives_unavailable_and_hides_the_body() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        for code in [500u16, 501, 502, 505, 599] {
            let e = map_error_status(
                StatusCode::from_u16(code).unwrap(),
                &HeaderMap::new(),
                Ok(b"SMA893_SENTINEL_5xx"),
            );
            assert!(matches!(e, ModelError::Unavailable), "{code}: {e:?}");
            assert!(!e.to_string().contains("SMA893_SENTINEL_5xx"));
        }
    }

    #[test]
    fn retry_after_seconds_is_read_for_429() {
        use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
        use reqwest::StatusCode;
        let err = br#"{"error":{"message":"m","type":"t","param":null,"code":null}}"#;
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, HeaderValue::from_static("7"));
        match map_error_status(StatusCode::TOO_MANY_REQUESTS, &h, Ok(err)) {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, Some(7000)),
            other => panic!("expected RateLimited, got {other:?}"),
        }
        match map_error_status(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), Ok(err)) {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, None),
            other => panic!("expected RateLimited, got {other:?}"),
        }
        h.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2026 07:28:00 GMT"),
        );
        match map_error_status(StatusCode::TOO_MANY_REQUESTS, &h, Ok(err)) {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, None),
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    /// A 429 whose body has no quota code gives `RateLimited`: an empty body
    /// and a non-JSON proxy page both do. A body that `read_limited_body`
    /// did not read (`Err`) gives the same result, as the next test shows.
    #[test]
    fn a_429_is_rate_limited_for_any_body() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        for body in [&b""[..], &b"<html>slow down</html>"[..]] {
            match map_error_status(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), Ok(body)) {
                ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, None),
                other => panic!("expected RateLimited, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn http_422_with_type_api_error_is_not_unavailable() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(422).set_body_raw(
                    br#"{"error":{"message":"m","type":"api_error","param":null,"code":null}}"#
                        .to_vec(),
                    "application/json",
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        let r = post_sse(
            reqwest::Client::new(),
            config(&server.uri()),
            "/chat/completions",
            &json!({"a":1}),
        )
        .await
        .map_err(|e| e.error);
        match r {
            Err(ModelError::Other(e)) => {
                assert!(e.to_string().contains("422"), "{e}")
            }
            other => panic!("expected Other, got {:?}", other.err()),
        }
    }

    /// A compatible server can send an integer `code` or no `message`. Each
    /// status that reads a body keeps the fields that it can read.
    #[test]
    fn a_4xx_error_object_is_read_tolerantly() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        let h = HeaderMap::new();
        for code in [400u16, 404, 413] {
            let status = StatusCode::from_u16(code).unwrap();
            let body = format!(r#"{{"error":{{"message":"kept","type":"t","code":{code}}}}}"#);
            match map_error_status(status, &h, Ok(body.as_bytes())) {
                ModelError::Rejected {
                    error_type,
                    message,
                    ..
                } => {
                    assert_eq!(error_type, "t", "{code}");
                    assert_eq!(message, "kept", "{code}");
                }
                other => panic!("{code}: expected Rejected, got {other:?}"),
            }
        }
        // The context-length code is read with no `message`.
        let body = br#"{"error":{"code":"context_length_exceeded"}}"#;
        let e = map_error_status(StatusCode::BAD_REQUEST, &h, Ok(body));
        assert!(matches!(e, ModelError::ContextLengthExceeded), "{e:?}");
        // Another status keeps the message in `Other`.
        let body = br#"{"error":{"message":"kept","code":422}}"#;
        let e = map_error_status(StatusCode::UNPROCESSABLE_ENTITY, &h, Ok(body));
        assert!(matches!(e, ModelError::Other(_)), "{e:?}");
        assert!(e.to_string().contains("kept"), "{e}");
    }

    #[test]
    fn a_4xx_error_object_with_no_message_keeps_a_reason() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        let h = HeaderMap::new();
        let body = br#"{"error":{}}"#;
        for code in [400u16, 404, 413, 422] {
            let status = StatusCode::from_u16(code).unwrap();
            let expected = format!(
                "openai http {status}: error object has no message ({} bytes)",
                body.len()
            );
            match map_error_status(status, &h, Ok(body)) {
                ModelError::Rejected { message, .. } if code != 422 => {
                    assert_eq!(message, expected)
                }
                ModelError::Other(e) if code == 422 => assert_eq!(e.to_string(), expected),
                other => panic!("{code}: got {other:?}"),
            }
        }
    }

    #[test]
    fn a_quota_or_refusal_object_with_no_message_keeps_a_reason() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        for body in [
            &br#"{"error":{"code":"insufficient_quota"}}"#[..],
            &br#"{"error":{"type":"content_filter"}}"#[..],
        ] {
            let expected = format!(
                "openai http 400 Bad Request: error object has no message ({} bytes)",
                body.len()
            );
            match map_error_status(StatusCode::BAD_REQUEST, &HeaderMap::new(), Ok(body)) {
                ModelError::QuotaExceeded { message } => assert_eq!(message, expected),
                ModelError::Refused { reason } => assert_eq!(reason, expected),
                other => panic!("got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn error_status_is_one_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).set_body_raw(
                br#"{"error":{"message":"slow down","type":"rate_limit","param":null,"code":null}}"#
                    .to_vec(),
                "application/json",
            ))
            .expect(1)
            .mount(&server)
            .await;
        let r = post_sse(
            reqwest::Client::new(),
            config(&server.uri()),
            "/chat/completions",
            &json!({"a":1}),
        )
        .await
        .map_err(|e| e.error);
        assert!(matches!(r, Err(ModelError::RateLimited { .. })));
    }

    #[test]
    fn stopped_read_gives_other_with_the_reason() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        for code in [304u16, 422] {
            let status = StatusCode::from_u16(code).unwrap();
            let e = map_error_status(status, &HeaderMap::new(), Err("timeout"));
            assert!(matches!(e, ModelError::Other(_)), "{code}: {e:?}");
            let text = e.to_string();
            assert!(text.contains("body not read"), "{text}");
            assert!(text.contains(&code.to_string()), "{text}");
            assert!(text.contains("timeout"), "{text}");
            assert!(!text.contains("malformed"), "{text}");
        }
    }

    #[test]
    fn an_unread_or_malformed_4xx_body_gives_rejected_with_an_empty_type() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        for code in [400u16, 404, 413] {
            let status = StatusCode::from_u16(code).unwrap();
            let rows: [(Result<&[u8], &'static str>, String); 2] = [
                (
                    Err("timeout"),
                    format!("openai error response body not read (status {status}, timeout)"),
                ),
                (
                    Ok(b"<html>SMA1028</html>"),
                    format!("malformed openai error response (status {status}, 20 bytes)"),
                ),
            ];
            for (body, expected) in rows {
                match map_error_status(status, &HeaderMap::new(), body) {
                    ModelError::Rejected {
                        status,
                        error_type,
                        message,
                    } => {
                        assert_eq!(status, code);
                        assert_eq!(error_type, "");
                        assert_eq!(message, expected);
                    }
                    other => panic!("{code}: expected Rejected, got {other:?}"),
                }
            }
        }
    }

    #[test]
    fn stopped_read_keeps_429_and_402() {
        use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
        use reqwest::StatusCode;
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, HeaderValue::from_static("7"));
        match map_error_status(StatusCode::TOO_MANY_REQUESTS, &h, Err("timeout")) {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, Some(7000)),
            other => panic!("expected RateLimited, got {other:?}"),
        }
        match map_error_status(
            StatusCode::PAYMENT_REQUIRED,
            &HeaderMap::new(),
            Err("timeout"),
        ) {
            ModelError::QuotaExceeded { message } => {
                assert_eq!(message, "openai http 402 payment required")
            }
            other => panic!("expected QuotaExceeded, got {other:?}"),
        }
    }

    #[test]
    fn status_401_and_403_give_rejected() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        let h = HeaderMap::new();
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            // The body was not read.
            match map_error_status(status, &h, Err("too_large")) {
                ModelError::Rejected { message, .. } => assert_eq!(
                    message,
                    format!("openai http {status}: error body not read (too_large)")
                ),
                other => panic!("{status}: expected Rejected, got {other:?}"),
            }
            // The body was read, and it has no `error` object.
            let bodies: [&[u8]; 3] = [b"", b"<html>SMA916_SENTINEL</html>", br#"{"error":"text"}"#];
            for body in bodies {
                match map_error_status(status, &h, Ok(body)) {
                    ModelError::Rejected {
                        error_type,
                        message,
                        ..
                    } => {
                        assert_eq!(error_type, "");
                        assert_eq!(
                            message,
                            format!(
                                "openai http {status}: no openai error object ({} bytes)",
                                body.len()
                            )
                        );
                        assert!(!message.contains("SMA916_SENTINEL"), "{message}");
                    }
                    other => panic!("{status}: expected Rejected, got {other:?}"),
                }
            }
            // An integer `code` keeps the server message.
            let body = format!(
                r#"{{"error":{{"message":"No credentials","code":{}}}}}"#,
                status.as_u16()
            );
            match map_error_status(status, &h, Ok(body.as_bytes())) {
                ModelError::Rejected { message, .. } => assert_eq!(message, "No credentials"),
                other => panic!("{status}: expected Rejected, got {other:?}"),
            }
            // An account-limit type gives `QuotaExceeded`.
            let body = format!(
                r#"{{"error":{{"message":"m","code":{},"type":"insufficient_quota"}}}}"#,
                status.as_u16()
            );
            match map_error_status(status, &h, Ok(body.as_bytes())) {
                ModelError::QuotaExceeded { message } => assert_eq!(message, "m"),
                other => panic!("{status}: expected QuotaExceeded, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_error_object_with_no_message_keeps_a_reason() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            let code = status.as_u16();
            let bodies = [
                r#"{"error":{}}"#.to_owned(),
                format!(r#"{{"error":{{"code":{code}}}}}"#),
                format!(r#"{{"error":{{"message":"","code":{code}}}}}"#),
            ];
            for body in &bodies {
                match map_error_status(status, &HeaderMap::new(), Ok(body.as_bytes())) {
                    ModelError::Rejected { message, .. } => assert_eq!(
                        message,
                        format!(
                            "openai http {status}: error object has no message ({} bytes)",
                            body.len()
                        ),
                        "{body}"
                    ),
                    other => panic!("{status} {body}: expected Rejected, got {other:?}"),
                }
            }
        }
    }

    #[tokio::test]
    async fn stopped_read_logs_the_status_and_no_body() {
        crate::test_tracing::start();
        let sentinel = "SMA916_SENTINEL";
        let mut body = format!("<html>{sentinel}</html>").into_bytes();
        body.resize(ERROR_BODY_MAX_BYTES + 1, b' ');
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_raw(body, "text/html"))
            .mount(&server)
            .await;
        let r = post_sse(
            reqwest::Client::new(),
            config(&server.uri()),
            "/chat/completions",
            &json!({"a":1}),
        )
        .await
        .map_err(|e| e.error);
        assert!(matches!(r, Err(ModelError::Rejected { status: 400, .. })));
        let lines: Vec<_> = crate::test_tracing::captured_with_debug()
            .into_iter()
            .filter(|(_, f)| f.contains("error body not read"))
            .collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let (target, fields) = &lines[0];
        assert_eq!(target, "paigasus::openai::transport");
        assert!(fields.contains("status=400;"), "{fields}");
        assert!(fields.contains("reason=\"too_large\";"), "{fields}");
        for (t, f) in crate::test_tracing::captured_with_debug() {
            assert!(!t.contains(sentinel) && !f.contains(sentinel), "{t} {f}");
        }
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
