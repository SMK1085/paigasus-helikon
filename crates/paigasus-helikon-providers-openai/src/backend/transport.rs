//! Own SSE transport for the OpenAI backends.
//!
//! Sends one POST, maps a non-2xx status to a [`ModelError`], and turns a 2xx
//! body into a stream of raw `data:` strings. It does no retry and it logs no
//! response body.

// Items are used from the backend switch in Task 3.
#![cfg_attr(
    not(test),
    expect(dead_code, reason = "used from the backend switch in Task 3")
)]

use async_openai::config::{Config, OpenAIConfig};
use async_openai::error::{ApiError, ApiErrorResponse, OpenAIError, WrappedError};
use eventsource_stream::Eventsource;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use paigasus_helikon_core::ModelError;

use crate::error::map_openai_error;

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
        let bytes = response
            .bytes()
            .await
            .map_err(|e| ModelError::Transport(e.to_string()))?;
        return Err(map_error_status(status, &bytes));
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

/// Map a non-2xx status and its body to a [`ModelError`].
///
/// The body never reaches an error text or a log line.
pub(crate) fn map_error_status(status: reqwest::StatusCode, body: &[u8]) -> ModelError {
    if status.is_server_error() {
        return map_openai_error(OpenAIError::ApiError(ApiErrorResponse {
            status_code: status,
            api_error: ApiError {
                message: String::from_utf8_lossy(body).into_owned(),
                r#type: None,
                param: None,
                code: None,
                misalignment: None,
            },
        }));
    }
    match serde_json::from_slice::<WrappedError>(body) {
        Ok(wrapped) => map_openai_error(OpenAIError::ApiError(ApiErrorResponse {
            status_code: status,
            api_error: wrapped.error,
        })),
        Err(_) => ModelError::Other(anyhow::anyhow!(
            "malformed openai error response (status {status}, {} bytes)",
            body.len()
        )),
    }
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
        use reqwest::StatusCode;
        let err = br#"{"error":{"message":"m","type":"t","param":null,"code":null}}"#;
        assert!(matches!(
            map_error_status(StatusCode::UNAUTHORIZED, err),
            ModelError::Refused { .. }
        ));
        assert!(matches!(
            map_error_status(StatusCode::TOO_MANY_REQUESTS, err),
            ModelError::RateLimited { .. }
        ));
        assert!(matches!(
            map_error_status(StatusCode::SERVICE_UNAVAILABLE, b"anything"),
            ModelError::Unavailable
        ));
        let e = map_error_status(StatusCode::BAD_REQUEST, b"<html>SMA893_SENTINEL_t</html>");
        assert!(matches!(e, ModelError::Other(_)));
        let text = e.to_string();
        assert!(!text.contains("SMA893_SENTINEL_t"), "{text}");
        assert!(
            text.contains("malformed openai error response (status 400"),
            "{text}"
        );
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
