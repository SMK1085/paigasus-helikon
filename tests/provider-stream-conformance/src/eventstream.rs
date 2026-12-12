//! Hand-built `application/vnd.amazon.eventstream` frames, so a Bedrock
//! fixture can be written as JSON instead of as opaque captured bytes.
//!
//! Bedrock is the only subject in this suite whose wire format is binary. Every
//! other provider streams SSE, which a fixture file can hold verbatim; an
//! eventstream frame carries two CRC-32s over a length-prefixed header block,
//! so a hand-typed `.bin` fixture is neither reviewable nor editable. Building
//! the frames with the same encoder the SDK itself uses keeps the fixture
//! readable *and* keeps the bytes on the wire real: `Model::invoke` runs its
//! production transport, the SDK's own decoder parses these frames, and the
//! production translator sees genuine `ConverseStreamOutput` values.
//!
//! The module also re-frames captured payloads byte for byte (`frame_raw`) and
//! decodes captured frames (`decode_frames`), so a real Bedrock stream can be
//! served unchanged.
//!
//! ## The silent-drop hazard
//!
//! `crates/paigasus-helikon-providers-bedrock/src/stream.rs` ends its `match`
//! with a forward-compat catch-all that ignores unknown
//! `ConverseStreamOutput` variants. A frame whose `:event-type` does not match
//! a union member name exactly therefore produces **no error and no event** —
//! it simply vanishes. The failure presents as an empty stream and reads like a
//! translator bug, so the header names below are load-bearing and are pinned by
//! `frame_headers_are_exactly_the_three_the_decoder_requires`.

use aws_smithy_eventstream::frame::write_message_to;
use aws_smithy_types::event_stream::{Header, HeaderValue, Message};

/// Encode one Bedrock `ConverseStream` event as a complete
/// `vnd.amazon.eventstream` frame.
///
/// `event_type` is the union member name **exactly** as the Bedrock model
/// spells it — `messageStart`, `contentBlockStart`, `contentBlockDelta`,
/// `contentBlockStop`, `messageStop`, `metadata`. `payload` is the event's JSON
/// body, serialised as the frame payload.
///
/// The returned bytes are a self-contained frame (prelude, headers, payload,
/// message CRC) and can be handed to the paced server as one chunk, or split
/// across chunks to exercise a decoder that has to reassemble them.
///
/// # Panics
///
/// Panics if `payload` cannot be serialised (only reachable for a
/// `serde_json::Value` containing a map with non-string keys, which the `json!`
/// macro cannot build) or if the encoder rejects the message.
pub fn frame(event_type: &str, payload: &serde_json::Value) -> Vec<u8> {
    let body = serde_json::to_vec(payload).expect("frame payload should serialise");
    frame_raw(event_type, &body)
}

/// Encode one event as a complete frame, keeping the payload bytes as given.
///
/// Use this to serve a captured payload unchanged. Key order and spacing
/// survive. The three headers are the same as in [`frame`].
///
/// # Panics
///
/// Panics if the encoder rejects the message.
pub fn frame_raw(event_type: &str, payload: &[u8]) -> Vec<u8> {
    // All three headers are string headers, and all three are required: the
    // SDK's `parse_response_headers` errors without `:message-type`, dispatches
    // on `:event-type`, and the generated unmarshaller reads the payload as
    // JSON on the strength of `:content-type`.
    let message = Message::new_from_parts(
        vec![
            Header::new(":message-type", HeaderValue::String("event".into())),
            Header::new(
                ":event-type",
                // `StrBytes: From<&'static str>` only, so an ordinary `&str`
                // has to go through `String`.
                HeaderValue::String(event_type.to_owned().into()),
            ),
            Header::new(
                ":content-type",
                HeaderValue::String("application/json".into()),
            ),
        ],
        payload.to_vec(),
    );

    let mut buf = Vec::new();
    write_message_to(&message, &mut buf).expect("eventstream message should encode");
    buf
}

/// Decode concatenated eventstream frames into `(:event-type, payload)` pairs.
///
/// The pairs come in wire order.
///
/// # Panics
///
/// Panics if a frame does not decode, if the input ends inside a frame, or if
/// bytes remain after the last whole frame.
pub fn decode_frames(raw: &[u8]) -> Vec<(String, Vec<u8>)> {
    use aws_smithy_eventstream::frame::{DecodedFrame, MessageFrameDecoder};

    let mut decoder = MessageFrameDecoder::new();
    let mut cursor = raw;
    let mut frames = Vec::new();
    while !cursor.is_empty() {
        match decoder
            .decode_frame(&mut cursor)
            .expect("captured bytes should decode as eventstream frames")
        {
            DecodedFrame::Complete(message) => {
                let event_type = message
                    .headers()
                    .iter()
                    .find(|h| h.name().as_str() == ":event-type")
                    .expect("every frame should carry an `:event-type` header")
                    .value()
                    .as_string()
                    .expect("`:event-type` should be a string header")
                    .as_str()
                    .to_owned();
                frames.push((event_type, message.payload().to_vec()));
            }
            DecodedFrame::Incomplete => panic!("the input ends inside a frame"),
        }
    }
    frames
}

/// Build a real `BedrockModel` pointed at a local plain-HTTP endpoint.
///
/// **Kept in sync by hand with `bedrock::build_model_against` in
/// `tests/conformance.rs`.** This copy is `#[cfg(test)]`, so it exists only in
/// the lib's unit-test build and cannot be reached from an integration test;
/// making it `pub` instead would pull the whole AWS SDK into the lib's
/// dependency graph for every subject in the suite. The duplication has one
/// consequence worth knowing: `bedrock_signs_the_local_request_with_sigv4`
/// below asserts against *this* copy, so a region or credential-scope change
/// made only in `tests/conformance.rs` would go unasserted. Change both, or
/// neither.
///
/// The `SdkConfig` is assembled by hand rather than through
/// `aws_config::defaults(..).load()` because that loader is `async` and would
/// also consult the ambient environment — a developer's real
/// `AWS_ENDPOINT_URL` or credential profile must not be able to change what
/// this suite talks to. Everything the SDK needs beyond these four settings
/// (HTTP client, sleep impl, time source, retry policy) comes from the
/// generated client's default runtime plugins.
///
/// The credentials are inert placeholders — the paced server never checks them
/// when deciding what to respond. It does *record* them, though:
/// `bedrock_signs_the_local_request_with_sigv4` reads the `Authorization`
/// header back off the server, which is the only thing that distinguishes a
/// signed request from an unsigned one here.
#[cfg(test)]
// aws-config 1.14.0 deprecates v2026_11_17. The pin stays on purpose;
// SMA-936 tracks the move to v2026_12_14.
#[allow(deprecated)]
fn build_bedrock_model_against(base_url: &str) -> paigasus_helikon_providers_bedrock::BedrockModel {
    use aws_sdk_bedrockruntime::config::{Credentials, SharedCredentialsProvider};

    let sdk_config = aws_config::SdkConfig::builder()
        // Pinned, matching `BedrockModel::from_env`, so a Dependabot
        // `aws-config` bump cannot silently shift SDK behaviour under the
        // suite.
        .behavior_version(aws_config::BehaviorVersion::v2026_11_17())
        .region(aws_config::Region::new("us-east-1"))
        .endpoint_url(base_url)
        .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
            "AKIDTEST",
            "secret",
            None,
            None,
            "conformance",
        )))
        .build();

    paigasus_helikon_providers_bedrock::BedrockModel::converse("anthropic.claude-sonnet-4-6")
        .sdk_config(&sdk_config)
        .build()
        .expect("bedrock model should build from a static SdkConfig")
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt as _;
    use paigasus_helikon_core::{
        CancellationToken, ContentPart, Item, Model, ModelEvent, ModelRequest,
    };

    /// A raw payload keeps its bytes, including key order and spacing.
    #[test]
    fn frame_raw_keeps_the_payload_bytes() {
        let bytes = frame_raw("metadata", br#"{"b":1, "a":2}"#);
        assert_eq!(
            decode_frames(&bytes),
            vec![("metadata".to_owned(), br#"{"b":1, "a":2}"#.to_vec())]
        );
    }

    /// Two frames in one buffer decode in order.
    #[test]
    fn decode_frames_reads_two_concatenated_frames() {
        let mut bytes = frame_raw("messageStart", b"{}");
        bytes.extend(frame_raw("messageStop", b"{\"x\":1}"));
        assert_eq!(
            decode_frames(&bytes),
            vec![
                ("messageStart".to_owned(), b"{}".to_vec()),
                ("messageStop".to_owned(), b"{\"x\":1}".to_vec()),
            ]
        );
    }

    /// `frame` is `frame_raw` over the serialised value.
    #[test]
    fn frame_is_frame_raw_of_the_serialised_value() {
        assert_eq!(
            frame("e", &serde_json::json!({"a":1})),
            frame_raw("e", br#"{"a":1}"#)
        );
    }

    /// The AWS SDK must reach a local plain-HTTP endpoint, and hand-built
    /// eventstream frames must decode into real translator output.
    ///
    /// A failure here means the whole Bedrock registration needs the
    /// `StaticReplayClient` fallback in spec §11 — report it, do not paper over
    /// it. In particular, a stream of zero `TokenDelta`s means the frames hit
    /// the forward-compat catch-all in `bedrock/src/stream.rs` and were
    /// dropped, which looks like a translator bug but is not one.
    #[tokio::test]
    async fn bedrock_reads_hand_built_frames_over_local_http() {
        let script = crate::Script {
            content_type: "application/vnd.amazon.eventstream",
            chunks: vec![
                frame(
                    "contentBlockDelta",
                    &serde_json::json!({
                        "contentBlockIndex": 0,
                        "delta": { "text": "hi" }
                    }),
                ),
                frame(
                    "messageStop",
                    &serde_json::json!({ "stopReason": "end_turn" }),
                ),
                frame(
                    "metadata",
                    &serde_json::json!({
                        "usage": { "inputTokens": 3, "outputTokens": 1, "totalTokens": 4 }
                    }),
                ),
            ],
            gate_after: None,
            ending: crate::Ending::Clean,
        };
        let server = crate::PacedServer::start(script).await;

        let model = build_bedrock_model_against(&server.base_url());
        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text { text: "hi".into() }],
        }];

        let mut stream = model
            .invoke(req, CancellationToken::new())
            .await
            .expect("invoke should reach the local endpoint");

        let mut events = Vec::new();
        while let Some(ev) = stream.next().await {
            events.push(ev.expect("no error event expected on a clean script"));
        }

        assert!(
            events
                .iter()
                .any(|e| matches!(e, ModelEvent::TokenDelta { text } if text == "hi")),
            "expected a TokenDelta; zero means the frames were dropped as unknown, got {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ModelEvent::Finish { .. })),
            "expected a terminal Finish, got {events:?}"
        );
    }

    /// Pin the three headers by name and value.
    ///
    /// The transport test above can only tell you that *something* is wrong
    /// with a frame — a mistyped header name and a mistyped event name both
    /// present as an empty stream, because the SDK decodes the frame into
    /// `ConverseStreamOutput::Unknown` and the translator's forward-compat
    /// catch-all drops it without an error. This test separates the two: it
    /// fails on the encoder, so a green here plus a red above means the fault
    /// is the *event name*, not the framing.
    #[test]
    fn frame_headers_are_exactly_the_three_the_decoder_requires() {
        use aws_smithy_eventstream::frame::{DecodedFrame, MessageFrameDecoder};

        let bytes = frame("contentBlockDelta", &serde_json::json!({ "a": 1 }));
        let mut decoder = MessageFrameDecoder::new();
        let decoded = match decoder
            .decode_frame(bytes.as_slice())
            .expect("a frame this module wrote must decode")
        {
            DecodedFrame::Complete(message) => message,
            DecodedFrame::Incomplete => {
                panic!("`frame` must emit one complete, self-contained frame")
            }
        };

        let headers: Vec<(String, String)> = decoded
            .headers()
            .iter()
            .map(|h| {
                (
                    h.name().as_str().to_owned(),
                    h.value()
                        .as_string()
                        .expect("every eventstream header here is a string header")
                        .as_str()
                        .to_owned(),
                )
            })
            .collect();

        assert_eq!(
            headers,
            vec![
                (":message-type".to_owned(), "event".to_owned()),
                (":event-type".to_owned(), "contentBlockDelta".to_owned()),
                (":content-type".to_owned(), "application/json".to_owned()),
            ],
        );
        assert_eq!(
            decoded.payload().as_ref(),
            br#"{"a":1}"#,
            "the payload must be the JSON body, unwrapped"
        );
    }

    /// The AWS SDK must actually sign the local request with SigV4.
    ///
    /// `bedrock_reads_hand_built_frames_over_local_http` cannot prove this, and
    /// it is important not to read it as though it does. The paced server never
    /// inspects `Authorization` when deciding what to respond, so a request
    /// carrying a broken signature — or no signature at all — would pass that
    /// test exactly as well as a correctly signed one. Reading the header back
    /// off the server is what turns "a round-trip happened" into "a *signed*
    /// round-trip happened", which is the half of this spike's transport
    /// assumption the dependent subject tasks are relying on.
    #[tokio::test]
    async fn bedrock_signs_the_local_request_with_sigv4() {
        let script = crate::Script {
            content_type: "application/vnd.amazon.eventstream",
            chunks: vec![frame(
                "messageStop",
                &serde_json::json!({ "stopReason": "end_turn" }),
            )],
            gate_after: None,
            ending: crate::Ending::Clean,
        };
        let server = crate::PacedServer::start(script).await;

        let model = build_bedrock_model_against(&server.base_url());
        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text { text: "hi".into() }],
        }];

        let mut stream = model
            .invoke(req, CancellationToken::new())
            .await
            .expect("invoke should reach the local endpoint");
        // Drain first: the request is only guaranteed to have been dispatched
        // once the response stream has run to completion.
        while let Some(ev) = stream.next().await {
            ev.expect("no error event expected on a clean script");
        }

        let headers = server
            .first_request_headers()
            .expect("the SDK must have sent a request to the local endpoint");
        let authorization = headers
            .get("authorization")
            .expect("the SDK must sign the request even against a plain-HTTP local endpoint")
            .to_str()
            .expect("an Authorization header must be ASCII");

        assert!(
            authorization.starts_with("AWS4-HMAC-SHA256 "),
            "expected a SigV4 signature, got {authorization:?}"
        );
        assert!(
            authorization.contains("/us-east-1/bedrock/aws4_request"),
            "the credential scope must name this region and service, got {authorization:?}"
        );
        assert!(
            authorization.contains("Signature="),
            "a SigV4 header must carry a signature, got {authorization:?}"
        );
    }
}
