//! SSE -> ModelEvent translation tests via a mock server.

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_gemini::GeminiModel;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn run(sse: &'static str) -> Vec<Result<ModelEvent, ModelError>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_raw(sse, "text/event-stream"),
        )
        .mount(&server)
        .await;
    let model = GeminiModel::developer("gemini-3.8-flash")
        .api_key("k")
        .base_url(server.uri())
        .build()
        .unwrap();
    let mut r = ModelRequest::new();
    r.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
    }];
    let mut s = model.invoke(r, CancellationToken::new()).await.unwrap();
    let mut out = Vec::new();
    while let Some(ev) = s.next().await {
        out.push(ev);
    }
    out
}

#[tokio::test]
async fn text_then_finish() {
    // HAND-AUTHORED, not captured. Added by SMA-449 (PR #122). The source of
    // this body is not recorded.
    let evs = run("data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":1}}\n\n").await;
    assert!(matches!(evs.first().unwrap(), Ok(ModelEvent::TokenDelta { text }) if text == "a"));
    assert!(evs.iter().any(|e| matches!(
        e,
        Ok(ModelEvent::Finish {
            reason: FinishReason::Stop
        })
    )));
}

#[tokio::test]
async fn blocked_prompt_refused() {
    // HAND-AUTHORED, not captured. Added by SMA-449 (PR #122). The source of
    // this body is not recorded.
    let evs = run("data: {\"promptFeedback\":{\"blockReason\":\"SAFETY\"}}\n\n").await;
    assert!(matches!(
        evs.first().unwrap(),
        Err(ModelError::Refused { .. })
    ));
}

#[tokio::test]
async fn truncated_stream_no_finish() {
    // HAND-AUTHORED, not captured. Added by SMA-449 (PR #122). The source of
    // this body is not recorded.
    let evs =
        run("data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial\"}]}}]}\n\n")
            .await;
    assert!(evs
        .iter()
        .all(|e| !matches!(e, Ok(ModelEvent::Finish { .. }))));
}

/// Documents the actual per-chunk `Usage` emission behavior.
///
/// The `StreamTranslator` emits one `ModelEvent::Usage` per SSE chunk that
/// carries `usageMetadata`. This test exercises a two-chunk stream where both
/// chunks include usage data, confirming that the stream yields exactly two
/// `Usage` events (one per chunk). Consumers tracking cumulative token counts
/// should use the **last** `Usage` seen within a turn, per the last-wins
/// contract documented in `ModelEvent::Usage`.
#[tokio::test]
async fn multi_chunk_usage_emits_usage_per_chunk() {
    // HAND-AUTHORED, not captured. Added by SMA-449 (PR #122). The source of
    // these two bodies is not recorded.
    // Two SSE events, both carrying usageMetadata.
    // Chunk 1: text "a" + usage (promptTokens=1, candidateTokens=1).
    // Chunk 2: text "b" + STOP finishReason + usage (promptTokens=1, candidateTokens=2).
    let evs = run(concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]}}],",
        "\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":1}}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"b\"}]},\"finishReason\":\"STOP\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":2}}\n\n",
    ))
    .await;

    let usage_count = evs
        .iter()
        .filter(|e| matches!(e, Ok(ModelEvent::Usage { .. })))
        .count();

    // StreamTranslator emits one Usage per SSE chunk that includes usageMetadata,
    // so two chunks with usageMetadata produce two Usage events.
    assert_eq!(
        usage_count, 2,
        "expected one Usage event per SSE chunk carrying usageMetadata; got {usage_count}"
    );
}

/// Streams `fixtures/parallel_signed.sse`, a CAPTURED fixture (SMA-827, PR
/// #373) with the real signature replaced by `SIG_A`. Only the first part is
/// signed. The fixture header lists what is not recorded about its edits.
#[tokio::test]
async fn parallel_signed_fixture_emits_provider_data_per_call() {
    let evs = run(include_str!("fixtures/parallel_signed.sse")).await;
    let data: Vec<(Option<String>, serde_json::Value)> = evs
        .iter()
        .filter_map(|e| match e {
            Ok(ModelEvent::ProviderData {
                provider,
                call_id,
                data,
            }) => {
                assert_eq!(provider, "gemini");
                Some((call_id.clone(), data.clone()))
            }
            _ => None,
        })
        .collect();
    let calls: Vec<String> = evs
        .iter()
        .filter_map(|e| match e {
            Ok(ModelEvent::ToolCallDelta { call_id, .. }) => Some(call_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(data.len(), 3);
    assert_eq!(calls.len(), 3);
    for (i, (call_id, d)) in data.iter().enumerate() {
        assert_eq!(call_id.as_deref(), Some(calls[i].as_str()));
        assert_eq!(d["index"], i);
    }
    assert_eq!(data[0].1["thoughtSignature"], "SIG_A");
    assert_eq!(data[0].1["model"], "gemini-3.8-flash");
    assert_eq!(data[0].1["api"], "developer");
    assert!(data[1].1.get("thoughtSignature").is_none());
    assert!(data[2].1.get("thoughtSignature").is_none());
}

// The in-stream 503 event below follows the Discourse report
// https://meta.discourse.org/t/413854, which does not name the endpoint.

#[tokio::test]
async fn in_stream_error_after_a_finish_reason_gives_no_finish() {
    // HAND-AUTHORED, not captured. The first chunk is a plain text chunk. The
    // second is the 503 event from the Discourse report (https://meta.discourse.org/t/413854).
    let sse: &'static str = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]},\"finishReason\":\"STOP\"}]}\n\n",
        "data: {\"error\":{\"code\":503,\"message\":\"This model is currently experiencing high demand.\",\"status\":\"UNAVAILABLE\"}}\n\n",
    );
    let evs = run(sse).await;
    assert_eq!(evs.len(), 2, "{evs:?}");
    assert!(matches!(&evs[0], Ok(ModelEvent::TokenDelta { text }) if text == "a"));
    assert!(matches!(&evs[1], Err(ModelError::Unavailable)));
}

#[tokio::test]
async fn in_stream_429_is_the_first_item() {
    // HAND-AUTHORED, not captured. The shape is the Google API error envelope
    // with `RESOURCE_EXHAUSTED`.
    let evs = run("data: {\"error\":{\"code\":429,\"message\":\"quota\",\"status\":\"RESOURCE_EXHAUSTED\"}}\n\n").await;
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert!(matches!(
        &evs[0],
        Err(ModelError::RateLimited {
            retry_after_ms: None
        })
    ));
}

#[tokio::test]
async fn in_stream_billing_disabled_maps_to_quota_exceeded() {
    // HAND-AUTHORED, not captured. A synthetic combination of two shapes: the
    // in-stream `error` envelope (Discourse report named at the top of this section) and the
    // `ErrorInfo` entry with reason `BILLING_DISABLED` from
    // `google/api/error_reason.proto`.
    let evs = run("data: {\"error\":{\"code\":403,\"message\":\"billing off\",\"status\":\"PERMISSION_DENIED\",\"details\":[{\"@type\":\"type.googleapis.com/google.rpc.ErrorInfo\",\"reason\":\"BILLING_DISABLED\",\"domain\":\"googleapis.com\"}]}}\n\n").await;
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert!(matches!(&evs[0], Err(ModelError::QuotaExceeded { .. })));
}

#[tokio::test]
async fn in_stream_error_ignores_other_fields_of_the_chunk() {
    // HAND-AUTHORED, not captured. The 503 event from the Discourse report plus a valid
    // candidate, to test that the error wins.
    let evs = run("data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]}}],\"error\":{\"code\":503,\"message\":\"m\",\"status\":\"UNAVAILABLE\"}}\n\n").await;
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert!(matches!(&evs[0], Err(ModelError::Unavailable)));
}

#[tokio::test]
async fn in_stream_error_survives_a_bad_sibling_field() {
    // HAND-AUTHORED, not captured. `"candidates":null` does not parse as a
    // `GeminiChunk`; the error must still reach the caller.
    let evs = run("data: {\"candidates\":null,\"error\":{\"code\":503,\"message\":\"m\",\"status\":\"UNAVAILABLE\"}}\n\n").await;
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert!(matches!(&evs[0], Err(ModelError::Unavailable)));
}

#[tokio::test]
async fn null_error_is_no_error() {
    // HAND-AUTHORED, not captured. A chunk with `"error":null` and a normal
    // candidate.
    let evs = run("data: {\"error\":null,\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]},\"finishReason\":\"STOP\"}]}\n\n").await;
    assert!(matches!(&evs[0], Ok(ModelEvent::TokenDelta { text }) if text == "a"));
    assert!(evs
        .iter()
        .any(|e| matches!(e, Ok(ModelEvent::Finish { .. }))));
    assert!(evs.iter().all(Result::is_ok), "{evs:?}");
}

#[tokio::test]
async fn null_error_in_an_unparseable_chunk_is_no_error() {
    // HAND-AUTHORED, not captured. `"candidates":null` does not parse as a
    // `GeminiChunk`, so the `"error":null` filter must still run. The null
    // error must not become an `Err`.
    let evs = run("data: {\"error\":null,\"candidates\":null}\n\ndata: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]},\"finishReason\":\"STOP\"}]}\n\n").await;
    assert!(evs.iter().all(Result::is_ok), "{evs:?}");
    assert!(matches!(&evs[0], Ok(ModelEvent::TokenDelta { text }) if text == "a"));
    assert!(evs
        .iter()
        .any(|e| matches!(e, Ok(ModelEvent::Finish { .. }))));
}
