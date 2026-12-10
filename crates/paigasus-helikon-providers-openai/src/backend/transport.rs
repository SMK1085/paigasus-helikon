//! Own SSE transport for the OpenAI backends.
//!
//! Sends one POST, maps a non-2xx status to a [`ModelError`], and turns a 2xx
//! body into a stream of raw `data:` strings. It does no retry and it logs no
//! response body.

use std::time::Duration;

use async_openai::config::{Config, OpenAIConfig};
use async_openai::error::{ApiErrorResponse, WrappedError};
use eventsource_stream::Eventsource;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use paigasus_helikon_core::ModelError;

use crate::error::{classify_api_error, map_api_error_response, read_error_fields, ErrorOrigin};

/// A stream of raw SSE `data:` strings.
pub(crate) type SseStream = BoxStream<'static, Result<String, ModelError>>;

/// POST `body` as JSON to `config.url(path)` and return the SSE `data:` strings.
///
/// The request matches async-openai: same URL, query, headers and JSON body.
/// A non-2xx status gives one mapped error and no retry.
pub(crate) async fn post_sse<B: serde::Serialize>(
    http: reqwest::Client,
    config: OpenAIConfig,
    path: &'static str,
    body: &B,
) -> Result<SseStream, ModelError> {
    let response = http
        .post(config.url(path))
        .query(&config.query())
        .headers(config.headers())
        .json(body)
        .send()
        .await
        .map_err(|e| ModelError::Transport(e.to_string()))?;

    let status = response.status();
    if !status.is_success() {
        let headers = response.headers().clone();
        // A 5xx maps from the status alone. Do not wait for a body that a
        // stalled server may never finish.
        if status.is_server_error() {
            return Err(map_error_status(status, &headers, &[]));
        }
        // A 429 or 402 body can name an account limit. Read it with a time
        // limit and a size limit, so that a stalled or large body cannot
        // hold the call. If the read stops, the body is empty. The 429 then
        // gives `RateLimited` and the 402 gives `QuotaExceeded`.
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status == reqwest::StatusCode::PAYMENT_REQUIRED
        {
            let bytes = read_limited_body(response).await;
            return Err(map_error_status(status, &headers, &bytes));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|e| ModelError::Transport(e.to_string()))?;
        return Err(map_error_status(status, &headers, &bytes));
    }

    let mut events = response.bytes_stream().eventsource();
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
                    yield Err(ModelError::Transport(e.to_string()));
                    break;
                }
            }
        }
    };
    Ok(stream.boxed())
}

/// The time limit for the read of a 429 body.
///
/// A 429 body can name an account limit, so the adapter reads it. A server
/// can send the headers and then stall the body. This limit stops the read,
/// so that a stalled body adds at most this time to each attempt.
const QUOTA_BODY_TIMEOUT: Duration = Duration::from_secs(2);

/// The size limit for the read of a 429 body.
///
/// An OpenAI error object is much smaller than this. The limit stops the
/// read of a large body (for example a proxy page), so that the cost of the
/// read stays low.
const QUOTA_BODY_MAX_BYTES: usize = 16 * 1024;

/// Read the body of `response` with [`QUOTA_BODY_TIMEOUT`] and
/// [`QUOTA_BODY_MAX_BYTES`].
///
/// One time limit applies to the whole read. The result is an empty `Vec`
/// when the time limit expires, when a read fails, or when the body passes
/// the size limit. Each of these cases logs one DEBUG line with the reason
/// and the byte count. No body text reaches the log.
async fn read_limited_body(mut response: reqwest::Response) -> Vec<u8> {
    let mut body = Vec::new();
    let read = tokio::time::timeout(QUOTA_BODY_TIMEOUT, async {
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > QUOTA_BODY_MAX_BYTES {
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
        Ok(Ok(())) => return body,
        Ok(Err(stop)) => stop,
        Err(_) => ("timeout", body.len()),
    };
    tracing::debug!(
        target: "paigasus::openai::transport",
        reason,
        bytes,
        "error body not read"
    );
    Vec::new()
}

/// Map a non-2xx status and its body to a [`ModelError`].
///
/// Every 5xx status gives `Unavailable`. A 429 or 402 status reads the
/// `error` object of the body, if there is one, and classifies it. An
/// account-limit code gives `QuotaExceeded`. Any other 429 gives
/// `RateLimited`, with the `Retry-After` value (whole seconds) from
/// `headers`. A 429 or 402 body with no `error` object gives `RateLimited`
/// and `QuotaExceeded` respectively. For another 4xx status the error text
/// can hold the server's error message from the JSON error object. A body
/// that is not that object never reaches the error text. No response body
/// reaches a log line.
pub(crate) fn map_error_status(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &[u8],
) -> ModelError {
    if status.is_server_error() {
        return ModelError::Unavailable;
    }
    let retry_after_ms = parse_retry_after_ms(headers);
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::PAYMENT_REQUIRED
    {
        let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
        if let Some(error) = parsed
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(serde_json::Value::as_object)
        {
            let f = read_error_fields(error);
            return classify_api_error(
                ErrorOrigin::Http(status),
                f.code.as_deref(),
                f.ty.as_deref(),
                &f.message,
                retry_after_ms,
            );
        }
        return if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            ModelError::RateLimited { retry_after_ms }
        } else {
            ModelError::QuotaExceeded {
                message: "openai http 402 payment required".into(),
            }
        };
    }
    match serde_json::from_slice::<WrappedError>(body) {
        Ok(wrapped) => map_api_error_response(
            ApiErrorResponse {
                status_code: status,
                api_error: wrapped.error,
            },
            retry_after_ms,
        ),
        Err(_) => ModelError::Other(anyhow::anyhow!(
            "malformed openai error response (status {status}, {} bytes)",
            body.len()
        )),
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
        .expect("2xx gives a stream");
        stream.collect().await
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
            map_error_status(StatusCode::UNAUTHORIZED, &HeaderMap::new(), err),
            ModelError::Refused { .. }
        ));
        assert!(matches!(
            map_error_status(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), err),
            ModelError::RateLimited { .. }
        ));
        assert!(matches!(
            map_error_status(
                StatusCode::SERVICE_UNAVAILABLE,
                &HeaderMap::new(),
                b"anything"
            ),
            ModelError::Unavailable
        ));
        let e = map_error_status(
            StatusCode::BAD_REQUEST,
            &HeaderMap::new(),
            b"<html>SMA893_SENTINEL_t</html>",
        );
        assert!(matches!(e, ModelError::Other(_)));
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
                b"SMA893_SENTINEL_5xx",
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
        match map_error_status(StatusCode::TOO_MANY_REQUESTS, &h, err) {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, Some(7000)),
            other => panic!("expected RateLimited, got {other:?}"),
        }
        match map_error_status(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), err) {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, None),
            other => panic!("expected RateLimited, got {other:?}"),
        }
        h.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2026 07:28:00 GMT"),
        );
        match map_error_status(StatusCode::TOO_MANY_REQUESTS, &h, err) {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, None),
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    /// A 429 whose body has no quota code gives `RateLimited`: an empty body
    /// and a non-JSON proxy page both do. When `read_limited_body` stops a
    /// read (time limit, size limit or read error), the body here is empty.
    #[test]
    fn a_429_is_rate_limited_for_any_body() {
        use reqwest::header::HeaderMap;
        use reqwest::StatusCode;
        for body in [&b""[..], &b"<html>slow down</html>"[..]] {
            match map_error_status(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), body) {
                ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, None),
                other => panic!("expected RateLimited, got {other:?}"),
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
        .await;
        assert!(matches!(r, Err(ModelError::RateLimited { .. })));
    }
}
