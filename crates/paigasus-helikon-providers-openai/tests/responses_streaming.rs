//! SSE streaming edge cases for the Responses API backend.
//!
//! Wiremock serves the entire fixture as one buffer — these tests prove
//! byte-level correctness of the translator's state machine for the full
//! F2 event surface.

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_openai::OpenAiModel;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REASONING: &str = include_str!("fixtures/responses_reasoning_then_text.txt");
const LENGTH: &str = include_str!("fixtures/responses_incomplete_length.txt");
const FILTER: &str = include_str!("fixtures/responses_incomplete_filter.txt");
const UNKNOWN_REASON: &str = include_str!("fixtures/responses_incomplete_unknown_reason.txt");
const FAILED: &str = include_str!("fixtures/responses_failed.txt");
const TOOL_CALL: &str = include_str!("fixtures/responses_tool_call.txt");
const ZERO_ARGS: &str = include_str!("fixtures/responses_tool_call_zero_args.txt");
const FAILED_AFTER_COMPLETED: &str = include_str!("fixtures/responses_failed_after_completed.txt");
const ERROR_AFTER_COMPLETED: &str = include_str!("fixtures/responses_error_after_completed.txt");
const DELTA_AFTER_COMPLETED: &str = include_str!("fixtures/responses_delta_after_completed.txt");
const UNKNOWN_AFTER_COMPLETED: &str =
    include_str!("fixtures/responses_unknown_after_completed.txt");
const UNKNOWN_BEFORE_COMPLETED: &str =
    include_str!("fixtures/responses_unknown_before_completed.txt");
const BAD_USED_BEFORE_COMPLETED: &str =
    include_str!("fixtures/responses_bad_used_before_completed.txt");
const BAD_UNUSED_BEFORE_COMPLETED: &str =
    include_str!("fixtures/responses_bad_unused_before_completed.txt");
const UNKNOWN_THEN_EOF: &str = include_str!("fixtures/responses_unknown_then_eof.txt");
const TEXT_THEN_EOF: &str = include_str!("fixtures/responses_text_then_eof.txt");
const UNKNOWN_ITEM_IN_COMPLETED: &str =
    include_str!("fixtures/responses_unknown_item_in_completed.txt");
const UNKNOWN_ITEM_IN_INCOMPLETE: &str =
    include_str!("fixtures/responses_unknown_item_in_incomplete.txt");
const UNKNOWN_ITEM_IN_FAILED: &str = include_str!("fixtures/responses_unknown_item_in_failed.txt");
const UNKNOWN_CALLER: &str = include_str!("fixtures/responses_unknown_caller.txt");
const BAD_FUNCTION_CALL_IN_COMPLETED: &str =
    include_str!("fixtures/responses_bad_function_call_in_completed.txt");
const BAD_FUNCTION_CALL_IN_DONE: &str =
    include_str!("fixtures/responses_bad_function_call_in_done.txt");

/// No Responses fixture may carry a `data: [DONE]` line: the OpenAI
/// Responses API does not send one (SMA-585; captures on 2026-08-22 and
/// 2026-11-21). Behaviour tests cannot notice a re-added sentinel, because
/// async-openai ends the stream the same way on `[DONE]` and on end of body.
/// `trim_end` keeps the check true on a CRLF checkout.
#[test]
fn no_responses_fixture_carries_a_done_sentinel() {
    for (name, fixture) in [
        ("responses_reasoning_then_text.txt", REASONING),
        ("responses_incomplete_length.txt", LENGTH),
        ("responses_incomplete_filter.txt", FILTER),
        ("responses_incomplete_unknown_reason.txt", UNKNOWN_REASON),
        ("responses_failed.txt", FAILED),
        ("responses_tool_call.txt", TOOL_CALL),
        ("responses_tool_call_zero_args.txt", ZERO_ARGS),
        (
            "responses_failed_after_completed.txt",
            FAILED_AFTER_COMPLETED,
        ),
        ("responses_error_after_completed.txt", ERROR_AFTER_COMPLETED),
        ("responses_delta_after_completed.txt", DELTA_AFTER_COMPLETED),
        (
            "responses_unknown_after_completed.txt",
            UNKNOWN_AFTER_COMPLETED,
        ),
        (
            "responses_unknown_before_completed.txt",
            UNKNOWN_BEFORE_COMPLETED,
        ),
        (
            "responses_bad_used_before_completed.txt",
            BAD_USED_BEFORE_COMPLETED,
        ),
        (
            "responses_bad_unused_before_completed.txt",
            BAD_UNUSED_BEFORE_COMPLETED,
        ),
        ("responses_unknown_then_eof.txt", UNKNOWN_THEN_EOF),
        ("responses_text_then_eof.txt", TEXT_THEN_EOF),
        (
            "responses_unknown_item_in_completed.txt",
            UNKNOWN_ITEM_IN_COMPLETED,
        ),
        (
            "responses_unknown_item_in_incomplete.txt",
            UNKNOWN_ITEM_IN_INCOMPLETE,
        ),
        (
            "responses_unknown_item_in_failed.txt",
            UNKNOWN_ITEM_IN_FAILED,
        ),
        ("responses_unknown_caller.txt", UNKNOWN_CALLER),
        (
            "responses_bad_function_call_in_completed.txt",
            BAD_FUNCTION_CALL_IN_COMPLETED,
        ),
        (
            "responses_bad_function_call_in_done.txt",
            BAD_FUNCTION_CALL_IN_DONE,
        ),
    ] {
        assert!(
            !fixture
                .lines()
                .any(|line| line.trim_end() == "data: [DONE]"),
            "{name} carries a `data: [DONE]` line, which the Responses API does not send"
        );
    }
}

fn user(text: &str) -> Item {
    Item::UserMessage {
        content: vec![ContentPart::Text {
            text: text.to_owned(),
        }],
    }
}

async fn run(fixture: &str) -> Vec<Result<ModelEvent, paigasus_helikon_core::ModelError>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture.as_bytes(), "text/event-stream"),
        )
        .mount(&server)
        .await;

    let model = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];

    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    stream.collect::<Vec<_>>().await
}

#[tokio::test]
async fn reasoning_summary_emits_reasoning_delta_then_text() {
    let events = run(REASONING).await;
    let unwrapped: Vec<_> = events.into_iter().map(|r| r.unwrap()).collect();

    assert!(
        matches!(&unwrapped[0], ModelEvent::ReasoningDelta { text } if text == "thinking..."),
        "expected ReasoningDelta(\"thinking...\") at [0], got {:?}",
        unwrapped[0]
    );
    assert!(
        matches!(&unwrapped[1], ModelEvent::TokenDelta { text } if text == "answer"),
        "expected TokenDelta(\"answer\") at [1], got {:?}",
        unwrapped[1]
    );

    let usage = unwrapped
        .iter()
        .find(|e| matches!(e, ModelEvent::Usage { .. }))
        .expect("expected a Usage event");
    if let ModelEvent::Usage {
        reasoning_tokens, ..
    } = usage
    {
        assert_eq!(
            *reasoning_tokens,
            Some(2),
            "expected reasoning_tokens=Some(2), got {:?}",
            reasoning_tokens
        );
    } else {
        panic!("expected Usage event, got {:?}", usage);
    }

    assert!(
        matches!(
            unwrapped.last().unwrap(),
            ModelEvent::Finish {
                reason: FinishReason::Stop
            }
        ),
        "expected Finish(Stop) as last event, got {:?}",
        unwrapped.last()
    );
}

#[tokio::test]
async fn incomplete_max_output_tokens_maps_to_finish_length() {
    let events = run(LENGTH).await;
    let unwrapped: Vec<_> = events.into_iter().map(|r| r.unwrap()).collect();

    assert!(
        matches!(
            unwrapped.last().unwrap(),
            ModelEvent::Finish {
                reason: FinishReason::Length
            }
        ),
        "expected Finish(Length) as last event, got {:?}",
        unwrapped.last()
    );
}

/// SMA-880: a `response.incomplete` with a reason the SDK does not know ends
/// with `Finish(Length)`, also when the turn carries a complete tool call.
/// The fixture is HAND-AUTHORED; the reason `some_future_reason` is invented.
#[tokio::test]
async fn incomplete_unknown_reason_with_tool_call_maps_to_finish_length() {
    let events: Vec<_> = run(UNKNOWN_REASON)
        .await
        .into_iter()
        .map(|r| r.unwrap())
        .collect();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ModelEvent::TokenDelta { text } if text == "checking")),
        "{events:?}"
    );
    assert!(
        events.iter().any(
            |e| matches!(e, ModelEvent::ToolCallDelta { name: Some(n), .. } if n == "get_weather")
        ),
        "{events:?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(ModelEvent::Finish {
                reason: FinishReason::Length
            })
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn incomplete_content_filter_maps_to_finish_content_filter() {
    let events = run(FILTER).await;
    let unwrapped: Vec<_> = events.into_iter().map(|r| r.unwrap()).collect();

    assert!(
        unwrapped
            .iter()
            .any(|e| matches!(e, ModelEvent::TokenDelta { text } if text.starts_with("sorry"))),
        "expected a TokenDelta starting with \"sorry\", events = {unwrapped:?}"
    );
    assert!(
        matches!(
            unwrapped.last().unwrap(),
            ModelEvent::Finish {
                reason: FinishReason::ContentFilter
            }
        ),
        "expected Finish(ContentFilter) as last event, got {:?}",
        unwrapped.last()
    );
}

/// End-to-end regression for the SMA-533 defect: a turn whose sole output is
/// a `function_call` must finish with `FinishReason::ToolCalls`, not `Stop`.
///
/// `TOOL_CALL` (`fixtures/responses_tool_call.txt`) is CAPTURED against real
/// `https://api.openai.com/v1/responses` traffic (`gpt-4o-mini-2024-07-18`,
/// 2026-08-20; see the fixture's own provenance header). Before this fix,
/// `ResponsesTranslator::terminal_events` had no `ToolCalls` arm at all —
/// `grep -n ToolCalls backend/responses.rs` returned nothing — so this exact
/// event sequence (`response.completed` with `status: "completed"` and
/// `incomplete_details: null`) resolved to `Finish(Stop)`.
#[tokio::test]
async fn tool_call_turn_finishes_with_tool_calls() {
    let events = run(TOOL_CALL).await;
    let unwrapped: Vec<_> = events.into_iter().map(|r| r.unwrap()).collect();

    // The five argument fragments reassemble to the whole JSON object, all
    // under the stable `call_id` (not the `fc_...` item id).
    let args: String = unwrapped
        .iter()
        .filter_map(|e| match e {
            ModelEvent::ToolCallDelta {
                call_id,
                args_delta,
                ..
            } => {
                assert_eq!(
                    call_id, "call_D3Tp4UJ6scmDWx6jmfvy2LQo",
                    "call_id must be the stable call_id from output_item.added, not the fc_... item id"
                );
                Some(args_delta.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        args, "{\"city\":\"Berlin\"}",
        "fragmented arguments must reassemble to the whole JSON object"
    );

    // Exactly one ToolCallDelta carries the name — and it must be the *right*
    // name against the *stable* call id. Counting `Some(_)` alone would pass a
    // translator that emitted a truncated or wrong name, which is the SMA-547
    // bug class this assertion exists to catch. Note the id asserted here is
    // `item.call_id` from the capture, not the `fc_…` `item.id` the argument
    // deltas correlate on.
    let named_calls: Vec<(&str, &str)> = unwrapped
        .iter()
        .filter_map(|e| match e {
            ModelEvent::ToolCallDelta {
                call_id,
                name: Some(name),
                ..
            } => Some((call_id.as_str(), name.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        named_calls,
        vec![("call_D3Tp4UJ6scmDWx6jmfvy2LQo", "get_weather")],
        "expected exactly one complete name for the stable call id, got {unwrapped:?}"
    );

    assert!(
        matches!(
            unwrapped.last(),
            Some(ModelEvent::Finish {
                reason: FinishReason::ToolCalls
            })
        ),
        "expected Finish(ToolCalls) as the last event, got {:?}",
        unwrapped.last()
    );
}

/// SMA-562's negative result, pinned. A zero-argument tool call streams one
/// `function_call_arguments.delta` carrying `"{}"` — it does NOT stream zero
/// deltas, which is what the ticket hypothesised. See the fixture header.
#[tokio::test]
async fn zero_argument_tool_streams_one_delta() {
    let events = run(ZERO_ARGS).await;
    let unwrapped: Vec<_> = events.into_iter().map(|r| r.unwrap()).collect();

    let named: Vec<(&str, &str, &str)> = unwrapped
        .iter()
        .filter_map(|e| match e {
            ModelEvent::ToolCallDelta {
                call_id,
                name: Some(name),
                args_delta,
            } => Some((call_id.as_str(), name.as_str(), args_delta.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        named,
        vec![("call_8xWY1dceitU93bp87yBo1ocG", "get_current_time", "{}")],
        "expected exactly one named ToolCallDelta carrying `{{}}`, got {unwrapped:?}"
    );

    assert!(
        matches!(
            unwrapped.last(),
            Some(ModelEvent::Finish {
                reason: FinishReason::ToolCalls
            })
        ),
        "expected Finish(ToolCalls) last, got {:?}",
        unwrapped.last()
    );
}

#[tokio::test]
async fn failed_event_terminates_stream_with_error() {
    let events = run(FAILED).await;

    let has_failure_signal = events.iter().any(|r| {
        matches!(
            r,
            Ok(ModelEvent::Finish { reason: FinishReason::Other(s) }) if s.contains("unavailable")
        ) || r.is_err()
    });
    assert!(
        has_failure_signal,
        "expected a failure signal in: {events:#?}"
    );
}

/// SMA-902: `code: server_error` in `response.failed` maps to `Unavailable`.
#[tokio::test]
async fn failed_server_error_is_unavailable() {
    let events = run(FAILED).await;
    assert_eq!(
        events.iter().filter(|r| r.is_err()).count(),
        1,
        "{events:#?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(Err(paigasus_helikon_core::ModelError::Unavailable))
        ),
        "{events:#?}"
    );
}

/// `responses_failed.txt` has no trailing sentinel since SMA-585. The
/// `response.failed` event alone must end the stream. This pins one `Err`
/// and nothing after it.
#[tokio::test]
async fn failed_event_is_the_last_stream_item() {
    let events = run(FAILED).await;

    assert!(
        events.iter().filter(|r| r.is_err()).count() == 1,
        "expected exactly one Err in: {events:#?}"
    );
    assert!(
        events.last().is_some_and(Result::is_err),
        "expected the Err to be the last item in: {events:#?}"
    );
}

/// SMA-892: nothing may follow `Finish`, so a late `response.failed` gives no `Err`.
#[tokio::test]
async fn failed_after_completed_gives_no_err() {
    let events = run(FAILED_AFTER_COMPLETED).await;
    assert!(
        !events.iter().any(|r| r.is_err()),
        "no Err may follow Finish: {events:#?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(Ok(ModelEvent::Finish {
                reason: FinishReason::Stop
            }))
        ),
        "{events:#?}"
    );
}

/// SMA-892: a late `error` event gives no `Err` either.
#[tokio::test]
async fn error_after_completed_gives_no_err() {
    let events = run(ERROR_AFTER_COMPLETED).await;
    assert!(
        !events.iter().any(|r| r.is_err()),
        "no Err may follow Finish: {events:#?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(Ok(ModelEvent::Finish {
                reason: FinishReason::Stop
            }))
        ),
        "{events:#?}"
    );
}

/// SMA-892: a late text delta gives no `TokenDelta` after `Finish`.
#[tokio::test]
async fn delta_after_completed_gives_nothing_after_finish() {
    let events = run(DELTA_AFTER_COMPLETED).await;
    assert!(
        matches!(
            events.last(),
            Some(Ok(ModelEvent::Finish {
                reason: FinishReason::Stop
            }))
        ),
        "{events:#?}"
    );
    let finishes = events
        .iter()
        .filter(|r| matches!(r, Ok(ModelEvent::Finish { .. })))
        .count();
    assert_eq!(finishes, 1, "{events:#?}");
    let tokens: Vec<_> = events
        .iter()
        .filter_map(|r| match r {
            Ok(ModelEvent::TokenDelta { text }) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(tokens, ["Hello"], "{events:#?}");
}

/// SMA-892: an event of an unknown type after `Finish` does not parse. The
/// terminal guard in `on_parse_failure` drops it. One `TokenDelta`, one
/// `Finish`, no `Err`.
#[tokio::test]
async fn unknown_event_after_completed_gives_no_err() {
    let events = run(UNKNOWN_AFTER_COMPLETED).await;
    assert!(
        !events.iter().any(|r| r.is_err()),
        "no Err may follow Finish: {events:#?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(Ok(ModelEvent::Finish {
                reason: FinishReason::Stop
            }))
        ),
        "{events:#?}"
    );
    let tokens = events
        .iter()
        .filter(|r| matches!(r, Ok(ModelEvent::TokenDelta { .. })))
        .count();
    assert_eq!(tokens, 1, "{events:#?}");
}

/// The tokens of the `TokenDelta` items, in order.
fn token_texts(events: &[Result<ModelEvent, paigasus_helikon_core::ModelError>]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|r| match r {
            Ok(ModelEvent::TokenDelta { text }) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// SMA-896: an event of an unknown type before `Finish` is dropped. The turn
/// finishes with both tokens and no `Err`.
#[tokio::test]
async fn unknown_event_before_completed_is_dropped() {
    let events = run(UNKNOWN_BEFORE_COMPLETED).await;
    assert!(!events.iter().any(|r| r.is_err()), "{events:#?}");
    assert_eq!(token_texts(&events), ["Hello", " world"], "{events:#?}");
    assert!(
        matches!(events.last(), Some(Ok(ModelEvent::Finish { .. }))),
        "{events:#?}"
    );
}

/// SMA-896: a malformed event of a used type still fails the turn.
#[tokio::test]
async fn malformed_used_event_before_completed_fails() {
    let events = run(BAD_USED_BEFORE_COMPLETED).await;
    assert!(matches!(events.last(), Some(Err(_))), "{events:#?}");
    assert!(
        !events
            .iter()
            .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))),
        "{events:#?}"
    );
}

/// SMA-896: a malformed event of a known but unused type is dropped.
#[tokio::test]
async fn malformed_unused_event_before_completed_is_dropped() {
    let events = run(BAD_UNUSED_BEFORE_COMPLETED).await;
    assert!(!events.iter().any(|r| r.is_err()), "{events:#?}");
    assert!(
        matches!(events.last(), Some(Ok(ModelEvent::Finish { .. }))),
        "{events:#?}"
    );
}

/// SMA-896: a dropped event and then the end of the body, with no terminal
/// event, gives an error and no `Finish`.
#[tokio::test]
async fn unknown_event_then_eof_fails() {
    let events = run(UNKNOWN_THEN_EOF).await;
    assert_eq!(token_texts(&events), ["Hello"], "{events:#?}");
    match events.last() {
        Some(Err(e)) => assert_eq!(
            e.to_string(),
            "openai responses stream ended before a terminal event",
            "{events:#?}"
        ),
        other => panic!("expected a final Err, got {other:?}"),
    }
    assert!(
        !events
            .iter()
            .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))),
        "{events:#?}"
    );
}

/// SMA-896 control: the body ends with no terminal event, but no event was
/// dropped. The loop gives no error.
#[tokio::test]
async fn text_then_eof_gives_no_err() {
    let events = run(TEXT_THEN_EOF).await;
    assert!(!events.iter().any(|r| r.is_err()), "{events:#?}");
    assert_eq!(token_texts(&events), ["Hello"], "{events:#?}");
}

/// The `Usage` event of a run, as `(input_tokens, output_tokens)`.
fn usage_tokens(
    events: &[Result<ModelEvent, paigasus_helikon_core::ModelError>],
) -> Option<(u32, u32)> {
    events.iter().find_map(|r| match r {
        Ok(ModelEvent::Usage {
            input_tokens,
            output_tokens,
            ..
        }) => Some((*input_tokens, *output_tokens)),
        _ => None,
    })
}

/// The text of the last item, if it is an `Err`.
fn last_err_text(events: &[Result<ModelEvent, paigasus_helikon_core::ModelError>]) -> String {
    match events.last() {
        Some(Err(e)) => e.to_string(),
        other => panic!("expected a last Err, got {other:?}\n{events:#?}"),
    }
}

/// SMA-901: an output item, a content part and a `response` field that the
/// translator does not read do not fail the turn.
#[tokio::test]
async fn unknown_item_in_completed_is_ignored() {
    let events = run(UNKNOWN_ITEM_IN_COMPLETED).await;
    assert!(!events.iter().any(|r| r.is_err()), "{events:#?}");
    assert_eq!(token_texts(&events), ["Hello"], "{events:#?}");
    let calls: Vec<_> = events
        .iter()
        .filter_map(|r| match r {
            Ok(ModelEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            }) => Some((call_id.as_str(), name.as_deref(), args_delta.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        [("call_01", Some("get_weather"), "{\"city\":\"Berlin\"}")],
        "{events:#?}"
    );
    assert_eq!(usage_tokens(&events), Some((10, 50)), "{events:#?}");
    assert!(
        matches!(
            events.last(),
            Some(Ok(ModelEvent::Finish {
                reason: FinishReason::ToolCalls
            }))
        ),
        "{events:#?}"
    );
}

/// SMA-901: an unknown output item in `response.incomplete` does not fail the turn.
#[tokio::test]
async fn unknown_item_in_incomplete_is_ignored() {
    let events = run(UNKNOWN_ITEM_IN_INCOMPLETE).await;
    assert!(!events.iter().any(|r| r.is_err()), "{events:#?}");
    assert_eq!(usage_tokens(&events), Some((10, 50)), "{events:#?}");
    assert!(
        matches!(
            events.last(),
            Some(Ok(ModelEvent::Finish {
                reason: FinishReason::Length
            }))
        ),
        "{events:#?}"
    );
}

/// SMA-901: an unknown output item in `response.failed` still parses.
/// SMA-902: the error then maps to its type (`server_error` gives
/// `Unavailable`), so the message text is not kept.
#[tokio::test]
async fn unknown_item_in_failed_still_parses_and_maps_by_type() {
    let events = run(UNKNOWN_ITEM_IN_FAILED).await;
    assert!(
        matches!(
            events.last(),
            Some(Err(paigasus_helikon_core::ModelError::Unavailable))
        ),
        "{events:#?}"
    );
}

/// SMA-914: an `error` event with code `insufficient_quota` gives
/// `QuotaExceeded`. HAND-AUTHORED after the `error` event of
/// `responses_error_after_completed.txt`, with the OpenAI account-limit code.
#[tokio::test]
async fn error_event_insufficient_quota_is_quota_exceeded() {
    let events = run(concat!(
        "data: {\"type\":\"error\",\"sequence_number\":1,\"code\":\"insufficient_quota\",",
        "\"message\":\"You exceeded your current quota\",\"param\":null}\n\n",
    ))
    .await;
    match events.last() {
        Some(Err(paigasus_helikon_core::ModelError::QuotaExceeded { message })) => {
            assert_eq!(message, "You exceeded your current quota");
        }
        other => panic!("expected QuotaExceeded, got {other:?}; all: {events:#?}"),
    }
}

/// SMA-901: a `caller` of an unknown type on a `function_call` does not fail the turn.
#[tokio::test]
async fn unknown_caller_is_ignored() {
    let events = run(UNKNOWN_CALLER).await;
    assert!(!events.iter().any(|r| r.is_err()), "{events:#?}");
    let args: String = events
        .iter()
        .filter_map(|r| match r {
            Ok(ModelEvent::ToolCallDelta { args_delta, .. }) => Some(args_delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(args, "{\"city\":\"Berlin\"}", "{events:#?}");
    // Every delta carries the stable `call_id`, never the `fc_01` item id.
    let call_ids: Vec<&str> = events
        .iter()
        .filter_map(|r| match r {
            Ok(ModelEvent::ToolCallDelta { call_id, .. }) => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    assert!(!call_ids.is_empty(), "{events:#?}");
    assert!(call_ids.iter().all(|id| *id == "call_01"), "{events:#?}");
    assert!(
        matches!(
            events.last(),
            Some(Ok(ModelEvent::Finish {
                reason: FinishReason::ToolCalls
            }))
        ),
        "{events:#?}"
    );
}

/// SMA-901: a malformed `function_call` in `response.completed` still fails the turn.
#[tokio::test]
async fn bad_function_call_in_completed_fails() {
    let events = run(BAD_FUNCTION_CALL_IN_COMPLETED).await;
    let text = last_err_text(&events);
    assert!(text.starts_with("malformed openai stream event:"), "{text}");
    assert!(text.contains("response.completed"), "{text}");
    assert!(
        !events
            .iter()
            .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))),
        "{events:#?}"
    );
}

/// SMA-901: a malformed `function_call` in `response.output_item.done` still fails the turn.
#[tokio::test]
async fn bad_function_call_in_done_fails() {
    let events = run(BAD_FUNCTION_CALL_IN_DONE).await;
    let text = last_err_text(&events);
    assert!(text.starts_with("malformed openai stream event:"), "{text}");
    assert!(text.contains("response.output_item.done"), "{text}");
    assert!(
        !events
            .iter()
            .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))),
        "{events:#?}"
    );
}
