//! The registered conformance subjects.
//!
//! Each subject in this file serves its own wire bytes through the crate's
//! paced HTTP server and hands back the stream from its real `Model::invoke`,
//! so every assertion in `assert_conforms` is made about production driver and
//! production translator code — never about a reimplementation of either.
//!
//! ## Adding a subject
//!
//! One `mod <subject> { … }` per subject, holding its fixture helpers, its
//! `StreamUnderTest` impl and one `#[tokio::test]` that calls
//! `assert_conforms`. The module scoping is not cosmetic: it is what lets every
//! subject call its helpers `text_delta`, `script`, `request` and so on without
//! a per-subject prefix, and it keeps six subjects' worth of near-identical
//! names from colliding in one flat namespace.
//!
//! A new subject also adds a guard test for `ErrorAfterTerminalEvent`. The test
//! asserts that the script ends with `Ending::Abort`, has no gate, and sends
//! the bytes of the clean-stop script. A script with `Ending::Clean` passes
//! without a cut. A subject whose wire has no terminal event sends the bytes
//! through the chunk that completes the turn (see `gemini`). A subject that
//! cannot complete a turn after a cut declares `None` for the finish reason of
//! this scenario. It needs a row in `END_OF_BODY_TERMINATION`.
//!
//! A subject whose wire has an end sentinel after the last data chunk
//! (`[DONE]`) serves `ErrorBeforeEndSentinel`. The script sends the clean-stop
//! chunks without the sentinel, with `Ending::Abort` and no gate. A clean end
//! and a cut give the same events, so the subject also adds a guard test that
//! checks these values. Each other subject declines the scenario.
//!
//! A subject that serves `CancelOnItem` also adds a gate guard test. The test
//! asserts that the script sends the bytes of a captured script and that the
//! gate is directly after the chunk that carries the trigger's event. A gate
//! one chunk too late passes the scenario with no test value.
//!
//! Two rules apply to every subject, and both exist because breaking them makes
//! a check pass without measuring anything:
//!
//! 1. **Decline and uncaptured reasons are literal strings**, copied by hand
//!    from `src/declines.rs`. A subject that looked its reasons up from
//!    `DECLINED` or `UNCAPTURED` would satisfy that table's two-directional
//!    cross-check by construction, which is exactly the drift the table exists
//!    to catch.
//! 2. **`encodes_stop_reason` is measured from the bytes about to be served**,
//!    never restated from `Scenario::expects_stop_reason`. Restating it
//!    compares the harness's expectation with itself. See the Bedrock impl for
//!    what it catches.
//!
//! ## Key order
//!
//! Each wire helper that builds a JSON payload uses `json!` and serializes the
//! `serde_json::Value`. (The `done()` helpers are byte literals.) The
//! `serde_json` 1.0.154 in `Cargo.lock` has no `preserve_order` feature, so
//! the keys come out in alphabetical order. That order can differ from the
//! order in the cited sources. No translator depends on key order: each one
//! decodes the payload as a JSON object.

use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelRequest, ResponseFormat,
    ToolChoice, ToolDef,
};
use paigasus_helikon_provider_stream_conformance::{
    assert_conforms,
    eventstream::{decode_frames, frame, frame_raw, split_frames},
    CancelTrigger, Channel, Ending, ExpectedCall, Outcome, PacedServer, Scenario, Script,
    StreamUnderTest,
};
use serde_json::json;

/// The frames of a captured body. Each frame ends after its `\n\n`, and
/// keeps the delimiter, so the frames join back to the same bytes.
///
/// This is for SSE bodies. `eventstream::split_frames` is the Bedrock
/// equivalent.
fn captured_frames(raw: &[u8]) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut start = 0;
    for end in 2..=raw.len() {
        if &raw[end - 2..end] == b"\n\n" {
            frames.push(raw[start..end].to_vec());
            start = end;
        }
    }
    assert_eq!(start, raw.len(), "the capture ends with a blank line");
    frames
}

/// Panic unless the frames of call 0 all come before the frames of call 1.
///
/// This records that the capture has no interleaved arguments.
fn assert_calls_in_sequence(indexes: &[u64]) {
    let mut runs = indexes.to_vec();
    runs.dedup();
    assert_eq!(runs, [0, 1], "call index of each frame: {indexes:?}");
}

/// Each run of equal neighbours, and its length.
fn runs<T: PartialEq>(items: impl IntoIterator<Item = T>) -> Vec<(T, usize)> {
    let mut runs: Vec<(T, usize)> = Vec::new();
    for item in items {
        match runs.last_mut() {
            Some((last, count)) if *last == item => *count += 1,
            _ => runs.push((item, 1)),
        }
    }
    runs
}

/// The JSON of the `data:` line of a captured SSE frame, or `None` for
/// `[DONE]`. Panics if the frame has no `data:` line, or if the line holds
/// other text that is not JSON.
fn captured_json(frame: &[u8]) -> Option<serde_json::Value> {
    let text = std::str::from_utf8(frame).expect("a captured frame is UTF-8");
    let data = text
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .expect("a captured frame has a data line");
    if data == "[DONE]" {
        return None;
    }
    Some(serde_json::from_str(data).expect("the data line is JSON"))
}

/// The `Model::invoke` stream contract, checked against the Bedrock
/// `ConverseStream` provider.
///
/// # Fixture provenance
///
/// Label: the `ZeroArgToolCallCleanStop`, `ParallelToolCallCleanStop`,
/// `ThinkingToolCallCleanStop` and `ReasoningCleanStop` scenarios are CAPTURED.
/// `CancelOnItem` sends the zero-argument capture with a gate. Every other
/// served scenario is still HAND-AUTHORED, from the vendored
/// `aws-sdk-bedrockruntime` types and the translator's match arms. Three
/// captured streams serve scenarios:
/// `fixtures/bedrock/zero_arg_tool_call.raw` (see [`ZERO_ARG_EVENTS`]),
/// `fixtures/bedrock/parallel_tool_calls.raw` (see [`PARALLEL_RAW`]) and
/// `fixtures/bedrock/reasoning_text_tool_call.raw` (see [`REASONING_RAW`]). No
/// helper function below is a capture. The method for a live Bedrock capture
/// is in `docs/runbooks/bedrock-live-capture.md`.
///
/// Bedrock is the one subject in this suite whose wire format is binary. The
/// repo holds no captured Bedrock traffic for the other scenarios. So — as the
/// task brief directs when no capture exists — every event shape of those
/// scenarios is derived from two sources inside the workspace, and from
/// nothing else:
///
/// 1. **The translator's own match arms**, `providers-bedrock/src/stream.rs`.
///    Which `ConverseStreamOutput` variants matter, and what each one must
///    carry to produce a `ModelEvent`, is read off the arms that consume them:
///    `ContentBlockDelta`/`Text` to `TokenDelta`, `ContentBlockStart`/`ToolUse`
///    plus `ContentBlockDelta`/`ToolUse` to `ToolCallDelta`, `MessageStop` to
///    the buffered stop reason, `Metadata`/`usage` to `Usage` then `Finish`.
/// 2. **The vendored AWS Converse types** in `aws-sdk-bedrockruntime` 1.140.0.
///    Every JSON key below is the key that crate's own deserializer reads, and
///    every `:event-type` is the union member name its
///    `ConverseStreamOutputUnmarshaller` dispatches on
///    (`src/event_stream_serde.rs`). Per-shape references sit on each helper.
///
/// Nothing here is transcribed from vendor documentation. Each shape of the
/// hand-authored scenarios comes from those two sources. The shapes of the
/// captured scenarios come from the wire. They have keys that no hand-authored
/// helper uses: `p`, `toolUse.type`, `usage.serverToolUsage`,
/// `delta.reasoningContent.text` and `delta.reasoningContent.signature`. For the
/// hand-authored scenarios: a frame the SDK's decoder does not recognise is
/// dropped silently by the translator's forward-compat catch-all rather than
/// rejected, so a shape from outside them would present as a translator bug
/// and not as a bad fixture.
///
/// The two sources give the keys and the event names. They do not give the
/// event order or the values. The three scenario captures record the order of
/// the events for a zero-argument tool call, for two tool calls, and for a turn
/// with reasoning, text and a tool call. In all three, `metadata` comes after
/// `messageStop`. The parallel capture also records that the first tool block
/// stops before the second one starts. The reasoning capture records that the
/// reasoning block comes first, then the text block, then the tool block. The
/// numeric values in `metadata()` are arbitrary.
///
/// # Why the hand-authored scripts have no `.bin` fixture files
///
/// A `vnd.amazon.eventstream` frame is a length-prefixed header block wrapped
/// in two CRC-32s, so a checked-in `.bin` would be neither reviewable nor
/// editable, and any byte edited by hand would fail its CRC rather than test
/// anything. `eventstream::frame` exists precisely to avoid that: it encodes
/// each fixture with the same encoder the SDK itself uses, so the frame bytes
/// come from the SDK's own encoder while the fixture stays readable as JSON.
/// The captured streams are the exceptions. Each `.raw` file holds the wire
/// bytes. For the zero-argument capture, the script encodes
/// [`ZERO_ARG_EVENTS`] with `eventstream::frame_raw`, and the guard test
/// `zero_arg_events_are_the_capture_frames` decodes the file and compares the
/// payload bytes. For the parallel capture and the reasoning capture, the
/// script sends the frames of the file, cut with `eventstream::split_frames`.
/// The guard tests are `parallel_script_is_the_capture` and
/// `reasoning_script_is_the_capture`.
mod bedrock {
    use super::*;

    /// The tool name of the hand-built tool fixtures, of the parallel capture
    /// and of the reasoning capture.
    const TOOL_NAME: &str = "get_weather";

    /// `toolUseId` for the single tool call in the hand-built tool fixtures.
    ///
    /// Deliberately *not* claimed to match any real Bedrock id format: the SDK
    /// types this field as a plain `String` with no format constraint
    /// (`_tool_use_block_start.rs`: `pub tool_use_id: String`), and the
    /// translator copies it verbatim into `ModelEvent::ToolCallDelta.call_id`
    /// (`stream.rs:116`), so nothing under test inspects its shape. The value
    /// is fixed and self-describing purely so failure output is stable and
    /// greppable.
    const TOOL_USE_ID: &str = "tooluse_conformance_0";

    /// The `:event-type` value carried by the one event that encodes a stop
    /// reason. Used by [`Bedrock::encodes_stop_reason`] to measure a script.
    const MESSAGE_STOP_EVENT_TYPE: &str = "messageStop";

    /// `messageStart`, which opens every Converse stream.
    ///
    /// The translator ignores it (`ConverseStreamOutput::MessageStart(_) => {}`);
    /// it is here because the script models a Converse stream that opens with
    /// `messageStart`. The zero-argument, parallel and reasoning captures
    /// confirm that a real stream sends it first.
    /// Key: `role` (`shape_message_start_event.rs`), value from
    /// `ConversationRole` (`_conversation_role.rs`: `"assistant"`).
    fn message_start() -> Vec<u8> {
        frame("messageStart", &json!({ "role": "assistant" }))
    }

    /// One text delta. `stream.rs`'s `ContentBlockDelta::Text` arm turns this
    /// into `ModelEvent::TokenDelta`.
    ///
    /// Keys: `contentBlockIndex` and `delta`
    /// (`shape_content_block_delta_event.rs`), with `text` the
    /// `ContentBlockDelta` union member (`shape_content_block_delta.rs`).
    fn text_delta(text: &str) -> Vec<u8> {
        frame(
            "contentBlockDelta",
            &json!({ "contentBlockIndex": 0, "delta": { "text": text } }),
        )
    }

    /// `contentBlockStart` opening a tool-use block.
    ///
    /// The translator records the block's `call_id` and `name` here but emits
    /// nothing — the name-carrying `ToolCallDelta` comes with the *first* input
    /// delta. That is why `FragmentedToolName` is declined for this subject:
    /// the name arrives whole, in this one event.
    ///
    /// Keys: `contentBlockIndex` and `start`
    /// (`shape_content_block_start_event.rs`), `toolUse` the union member
    /// (`shape_content_block_start.rs`), and `toolUseId` / `name` inside it
    /// (`shape_tool_use_block_start.rs`).
    fn tool_use_start() -> Vec<u8> {
        frame(
            "contentBlockStart",
            &json!({
                "contentBlockIndex": 0,
                "start": { "toolUse": { "toolUseId": TOOL_USE_ID, "name": TOOL_NAME } }
            }),
        )
    }

    /// One tool-argument delta. Bedrock streams tool input as a partial JSON
    /// string, so `input` is a string fragment and not an object.
    ///
    /// Keys: `delta.toolUse` (`shape_content_block_delta.rs`) with `input`
    /// (`shape_tool_use_block_delta.rs`).
    fn tool_use_delta(input: &str) -> Vec<u8> {
        frame(
            "contentBlockDelta",
            &json!({ "contentBlockIndex": 0, "delta": { "toolUse": { "input": input } } }),
        )
    }

    /// `contentBlockStop`, which closes a content block. For the Claude family,
    /// the translator sends the `ProviderData` records here. The hand-authored
    /// scripts have no reasoning block, so they give no record. The event is
    /// here so that the script closes each block it opens. The zero-argument,
    /// parallel and reasoning captures confirm that a real stream closes its
    /// blocks. Key: `contentBlockIndex` (`shape_content_block_stop_event.rs`).
    fn content_block_stop() -> Vec<u8> {
        frame("contentBlockStop", &json!({ "contentBlockIndex": 0 }))
    }

    /// `messageStop`, the only event carrying a stop reason.
    ///
    /// `reason` is a `StopReason` wire string (`_stop_reason.rs`): `"end_turn"`
    /// maps to `FinishReason::Stop` and `"tool_use"` to
    /// `FinishReason::ToolCalls`, per `stream.rs`'s `finish_events`. Key:
    /// `stopReason` (`shape_message_stop_event.rs`).
    fn message_stop(reason: &str) -> Vec<u8> {
        frame(MESSAGE_STOP_EVENT_TYPE, &json!({ "stopReason": reason }))
    }

    /// `metadata`, the only event carrying usage. The scripts send it **after**
    /// `messageStop`. The translator buffers the stop reason instead of
    /// emitting `Finish` on the spot so that it can handle this order. The
    /// zero-argument, parallel and reasoning captures record that a real
    /// Bedrock stream sends `metadata` after `messageStop`.
    ///
    /// **This ordering is not self-enforced by the translator.**
    /// `assert_message_stop_before_metadata` enforces it for every script.
    /// `stream.rs` deliberately handles the reversed order too (`Metadata`
    /// before `MessageStop` emits `Usage` at once and `Finish` on the stop), so
    /// a fixture that put `metadata` first would still pass every other
    /// assertion — while no longer covering the buffering path, which exists
    /// for the order `messageStop` then `metadata`. Verified by mutation while
    /// registering this subject: swapping the two left the suite green.
    ///
    /// The values (11/4/15 tokens, `latencyMs` 314) are arbitrary. No capture
    /// supplies them.
    ///
    /// Keys: `usage` and `metrics` (`shape_converse_stream_metadata_event.rs`),
    /// `inputTokens` / `outputTokens` / `totalTokens` (`shape_token_usage.rs`),
    /// and `latencyMs` (`shape_converse_stream_metrics.rs`).
    fn metadata() -> Vec<u8> {
        frame(
            "metadata",
            &json!({
                "usage": { "inputTokens": 11, "outputTokens": 4, "totalTokens": 15 },
                "metrics": { "latencyMs": 314 }
            }),
        )
    }

    /// The six events of `fixtures/bedrock/zero_arg_tool_call.raw`, as
    /// (`:event-type`, payload) pairs, byte for byte, in file order. See the
    /// `ZeroArgToolCallCleanStop` arm of [`script`] for the provenance. Each
    /// payload keeps its `"p"` padding field.
    const ZERO_ARG_EVENTS: [(&str, &str); 6] = [
        (
            "messageStart",
            r##"{"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXY","role":"assistant"}"##,
        ),
        (
            "contentBlockStart",
            r##"{"contentBlockIndex":0,"p":"abcde","start":{"toolUse":{"name":"get_current_time","toolUseId":"tooluse_kiuoEhT6WJIVsi1t2fq6PV","type":"tool_use"}}}"##,
        ),
        (
            "contentBlockDelta",
            r##"{"contentBlockIndex":0,"delta":{"toolUse":{"input":""}},"p":"abcdefghijklmnopqrstuvwxyzABCDEFGH"}"##,
        ),
        (
            "contentBlockStop",
            r##"{"contentBlockIndex":0,"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123"}"##,
        ),
        (
            "messageStop",
            r##"{"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ","stopReason":"tool_use"}"##,
        ),
        (
            "metadata",
            r##"{"metrics":{"latencyMs":493},"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWX","usage":{"inputTokens":485,"outputTokens":11,"serverToolUsage":{},"totalTokens":496}}"##,
        ),
    ];

    /// The one call of [`ZERO_ARG_EVENTS`]: the tool name and empty arguments.
    /// The wire sends one `toolUse.input` delta with the empty string.
    const ZERO_ARG_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: "get_current_time",
        args: "{}",
    }];

    /// The whole capture file, to check the script against.
    const ZERO_ARG_RAW: &[u8] = include_bytes!("../fixtures/bedrock/zero_arg_tool_call.raw");

    /// The six events of `fixtures/bedrock/nova_pro_structured_output.raw`, as
    /// (`:event-type`, payload) pairs, byte for byte, in file order. Each
    /// payload keeps its `"p"` padding field.
    const NOVA_PRO_SO_EVENTS: [(&str, &str); 6] = [
        (
            "messageStart",
            r##"{"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP","role":"assistant"}"##,
        ),
        (
            "contentBlockStart",
            r##"{"contentBlockIndex":0,"p":"abcdefghijklmnopqrstuvwxyzABCDEF","start":{"toolUse":{"name":"paigasus_structured_output","toolUseId":"tooluse_gcAg0ln5MQH7pdJ4QWqV2r"}}}"##,
        ),
        (
            "contentBlockDelta",
            r##"{"contentBlockIndex":0,"delta":{"toolUse":{"input":"{\"city\":\"Paris\",\"population\":2148000}"}},"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQR"}"##,
        ),
        (
            "contentBlockStop",
            r##"{"contentBlockIndex":0,"p":"abcdefghijklm"}"##,
        ),
        (
            "messageStop",
            r##"{"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ","stopReason":"tool_use"}"##,
        ),
        (
            "metadata",
            r##"{"metrics":{"latencyMs":545},"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ01234","usage":{"inputTokens":418,"outputTokens":31,"serverToolUsage":{},"totalTokens":449}}"##,
        ),
    ];

    /// The two calls of [`PARALLEL_RAW`], in wire order. The model writes the
    /// arguments with a space after the colon.
    const PARALLEL_CALLS: &[ExpectedCall] = &[
        ExpectedCall {
            name: TOOL_NAME,
            args: r#"{"city": "Berlin"}"#,
        },
        ExpectedCall {
            name: TOOL_NAME,
            args: r#"{"city": "Paris"}"#,
        },
    ];

    /// The one call of [`REASONING_RAW`]. The model writes the arguments with a
    /// space after the colon.
    const REASONING_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: TOOL_NAME,
        args: r#"{"city": "Berlin"}"#,
    }];

    /// The whole parallel tool-call capture, to serve and to check the script
    /// against. See `parallel_script_is_the_capture` for the provenance.
    const PARALLEL_RAW: &[u8] = include_bytes!("../fixtures/bedrock/parallel_tool_calls.raw");

    /// The whole reasoning capture, to serve and to check the script
    /// against. `ThinkingToolCallCleanStop` and `ReasoningCleanStop` send it.
    /// See `reasoning_script_is_the_capture` for the provenance.
    const REASONING_RAW: &[u8] = include_bytes!("../fixtures/bedrock/reasoning_text_tool_call.raw");

    /// The whole Nova Pro capture file, to check the table against.
    const NOVA_PRO_SO_RAW: &[u8] =
        include_bytes!("../fixtures/bedrock/nova_pro_structured_output.raw");

    /// The request of the Nova Pro capture, for its tool input schema.
    const NOVA_PRO_SO_REQUEST: &str =
        include_str!("../fixtures/bedrock/nova_pro_structured_output.request.json");

    /// The six events of `fixtures/bedrock/nova_pro_underscore_tool.raw`, as
    /// (`:event-type`, payload) pairs, byte for byte, in file order. Each
    /// payload keeps its `"p"` padding field.
    const NOVA_PRO_UNDERSCORE_EVENTS: [(&str, &str); 6] = [
        (
            "messageStart",
            r##"{"p":"abcdefghijklmnopqrstuvwxyzABCD","role":"assistant"}"##,
        ),
        (
            "contentBlockStart",
            r##"{"contentBlockIndex":0,"p":"abcdefghijkl","start":{"toolUse":{"name":"x_tool","toolUseId":"tooluse_auc7AI7QrJob9kjRb8wkDp"}}}"##,
        ),
        (
            "contentBlockDelta",
            r##"{"contentBlockIndex":0,"delta":{"toolUse":{"input":"{\"city\":\"Paris\",\"population\":2148271}"}},"p":"abcdefghijklmnopqrstuv"}"##,
        ),
        (
            "contentBlockStop",
            r##"{"contentBlockIndex":0,"p":"abcdefghijklmnopqrstuvwxyz"}"##,
        ),
        (
            "messageStop",
            r##"{"p":"abcdefghijklmnopqrstuvwxy","stopReason":"tool_use"}"##,
        ),
        (
            "metadata",
            r##"{"metrics":{"latencyMs":502},"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRST","usage":{"inputTokens":415,"outputTokens":28,"serverToolUsage":{},"totalTokens":443}}"##,
        ),
    ];

    /// The whole capture file, to check the table against.
    const NOVA_PRO_UNDERSCORE_RAW: &[u8] =
        include_bytes!("../fixtures/bedrock/nova_pro_underscore_tool.raw");

    /// The request of the capture.
    const NOVA_PRO_UNDERSCORE_REQUEST: &str =
        include_str!("../fixtures/bedrock/nova_pro_underscore_tool.request.json");

    /// The six events of `fixtures/bedrock/nova_pro_double_underscore_tool.raw`, as
    /// (`:event-type`, payload) pairs, byte for byte, in file order. Each
    /// payload keeps its `"p"` padding field.
    const NOVA_PRO_DOUBLE_UNDERSCORE_EVENTS: [(&str, &str); 6] = [
        ("messageStart", r##"{"p":"abcdefg","role":"assistant"}"##),
        (
            "contentBlockStart",
            r##"{"contentBlockIndex":0,"p":"abcdefghijk","start":{"toolUse":{"name":"a__","toolUseId":"tooluse_PxXdJsavR52jsrMaEwZG3u"}}}"##,
        ),
        (
            "contentBlockDelta",
            r##"{"contentBlockIndex":0,"delta":{"toolUse":{"input":"{\"city\":\"Paris\",\"population\":2148271}"}},"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLM"}"##,
        ),
        (
            "contentBlockStop",
            r##"{"contentBlockIndex":0,"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0"}"##,
        ),
        (
            "messageStop",
            r##"{"p":"abcdefghijklmnopqrs","stopReason":"tool_use"}"##,
        ),
        (
            "metadata",
            r##"{"metrics":{"latencyMs":511},"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVW","usage":{"inputTokens":414,"outputTokens":26,"serverToolUsage":{},"totalTokens":440}}"##,
        ),
    ];

    /// The whole capture file, to check the table against.
    const NOVA_PRO_DOUBLE_UNDERSCORE_RAW: &[u8] =
        include_bytes!("../fixtures/bedrock/nova_pro_double_underscore_tool.raw");

    /// The request of the capture.
    const NOVA_PRO_DOUBLE_UNDERSCORE_REQUEST: &str =
        include_str!("../fixtures/bedrock/nova_pro_double_underscore_tool.request.json");

    /// The scripted response for one scenario, or `None` for a scenario this
    /// subject declines.
    ///
    /// Each hand-authored script is the same Converse stream cut at a
    /// different point, so those scenarios differ only in what the client gets
    /// to observe — which is exactly the distinction the suite is checking.
    /// `ZeroArgToolCallCleanStop`, `ParallelToolCallCleanStop`,
    /// `ThinkingToolCallCleanStop` and `ReasoningCleanStop` are the exceptions.
    /// Each sends a captured stream, and the last two send the same one.
    /// `CancelOnItem` sends the zero-argument capture too.
    ///
    /// Returning an `Option` rather than panicking on the declined scenarios is
    /// what lets [`Bedrock::encodes_stop_reason`] call this for *every*
    /// scenario and measure the bytes.
    fn script(scenario: Scenario) -> Option<Script> {
        // The prefix every text script shares: the opening event and two
        // deltas, so a cancellation can be gated *between* two `TokenDelta`s
        // rather than before the first one.
        let opening = || vec![message_start(), text_delta("Hel"), text_delta("lo")];
        // The opening plus a completed block and a stop reason.
        let through_stop = || {
            let mut chunks = opening();
            chunks.push(content_block_stop());
            chunks.push(message_stop("end_turn"));
            chunks
        };

        // The full stream: through the stop reason, then the usage-bearing
        // `metadata` event.
        let clean_stop = || {
            let mut chunks = through_stop();
            chunks.push(metadata());
            chunks
        };

        let (chunks, gate_after, ending) = match scenario {
            // The captured zero-argument bytes with a gate after the `metadata`
            // frame (chunk 5), so the gate index is 6. `metadata` is the only
            // event with usage, and it gives the first `Usage` item. No
            // earlier event on this wire gives a `Usage`. No frame follows the
            // gate, so the stream parks at the end and the harness cancels
            // there. `cancel_on_item_script_gates_after_the_trigger_chunk`
            // checks the index.
            Scenario::CancelOnItem => (
                ZERO_ARG_EVENTS
                    .iter()
                    .map(|(event, payload)| frame_raw(event, payload.as_bytes()))
                    .collect(),
                Some(6),
                Ending::Clean,
            ),
            // Full stream: deltas, stop reason, then the usage-bearing metadata
            // event after it, then a clean end of body.
            Scenario::CleanStop => (clean_stop(), None, Ending::Clean),
            // The same bytes as `CleanStop`: the terminal event here is
            // `metadata`, which comes after `messageStop`. Then the body is
            // aborted. A TCP reset or a proxy can cut the body after the last
            // event. The turn is complete, so the translator must not send the
            // transport error. The stream error gate (`gate_stream_error`)
            // drops the cut after the terminal event. This depends on the
            // one-poll abort deferral in `script_frames`.
            Scenario::ErrorAfterTerminalEvent => (clean_stop(), None, Ending::Abort),
            // Declined: see the reason in `stream`.
            Scenario::ErrorBeforeEndSentinel => return None,
            // The stop reason is observed, then the body simply ends — no
            // `metadata`, so the translator's buffered stop reason has to be
            // flushed by the EOF path in `model.rs` (`translator.finish()`).
            Scenario::TruncatedAfterStopReason => (through_stop(), None, Ending::Clean),
            // The body ends cleanly mid-generation: no `messageStop`, so no
            // stop reason is ever observed and there is nothing to flush.
            Scenario::TruncatedMidGeneration => (opening(), None, Ending::Clean),
            // Same prefix, but the connection is torn down without the
            // terminating chunk, so the SDK's receiver yields a transport error.
            Scenario::ErrorMidGeneration => (opening(), None, Ending::Abort),
            // The stop reason is buffered and *then* the body is aborted, so
            // the error path must not flush it as a `Finish`.
            Scenario::ErrorAfterStopReason => (through_stop(), None, Ending::Abort),
            // Two chunks go out — `messageStart` and the first delta — and the
            // server then parks, holding the second delta back. The harness
            // sees the stream fall quiet and cancels. No `messageStop` anywhere
            // in this script, so no stop reason exists even after the gate is
            // released.
            Scenario::CancelMidGeneration => (opening(), Some(2), Ending::Clean),
            // A whole tool call: the name arrives with the block start, the
            // arguments arrive split across two deltas (so exactly one emitted
            // `ToolCallDelta` carries the name), then a `tool_use` stop reason
            // and the usage-bearing metadata event.
            Scenario::ToolCallCleanStop => (
                vec![
                    message_start(),
                    tool_use_start(),
                    tool_use_delta("{\"city\":"),
                    tool_use_delta("\"Berlin\"}"),
                    content_block_stop(),
                    message_stop("tool_use"),
                    metadata(),
                ],
                None,
                Ending::Clean,
            ),
            // Declined — see the reasons in `Bedrock::stream`.
            Scenario::CancelAfterStopReason | Scenario::FragmentedToolName => return None,
            // `fixtures/bedrock/reasoning_text_tool_call.raw`, CAPTURED, with
            // the original headers and CRCs. See
            // `reasoning_script_is_the_capture` for the provenance.
            Scenario::ThinkingToolCallCleanStop | Scenario::ReasoningCleanStop => {
                (split_frames(REASONING_RAW), None, Ending::Clean)
            }
            // `fixtures/bedrock/parallel_tool_calls.raw`, CAPTURED, with the
            // original headers and CRCs. See
            // `parallel_script_is_the_capture` for the provenance.
            Scenario::ParallelToolCallCleanStop => {
                (split_frames(PARALLEL_RAW), None, Ending::Clean)
            }
            // `fixtures/bedrock/zero_arg_tool_call.raw`, CAPTURED from the
            // Bedrock Runtime `converse-stream` endpoint (inference profile
            // `eu.anthropic.claude-haiku-5-5`, `eu-central-1`) on 2026-11-24
            // at 20:39:45 UTC, with one zero-argument tool and a forced
            // `tool_choice`. The stream has six events: `messageStart`,
            // `contentBlockStart`, one `contentBlockDelta` with
            // `toolUse.input` set to the empty string, `contentBlockStop`,
            // `messageStop` and `metadata`. `metadata` comes after
            // `messageStop`, so this capture records that order.
            //
            // Edits made here: the suite encodes the prelude, the header block
            // and the CRCs again. The header order is `:message-type`,
            // `:event-type`, `:content-type`. The capture has `:event-type`,
            // `:content-type`, `:message-type`. The payload bytes are
            // unchanged ([`ZERO_ARG_EVENTS`]).
            Scenario::ZeroArgToolCallCleanStop => (
                ZERO_ARG_EVENTS
                    .iter()
                    .map(|(event, payload)| frame_raw(event, payload.as_bytes()))
                    .collect(),
                None,
                Ending::Clean,
            ),
        };

        Some(Script {
            content_type: "application/vnd.amazon.eventstream",
            chunks,
            gate_after,
            ending,
        })
    }

    /// The request driven through `Model::invoke`.
    ///
    /// The scripted response is fixed, so the request only has to be one the
    /// provider will translate and send. It carries a tool definition for the
    /// tool scenarios so the exchange is coherent — a Converse stream returning
    /// a `toolUse` block for a request that offered no tools would not be a
    /// coherent exchange.
    fn request(scenario: Scenario) -> ModelRequest {
        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text {
                text: "What is the weather in Berlin?".into(),
            }],
        }];
        if matches!(
            scenario,
            Scenario::ZeroArgToolCallCleanStop | Scenario::CancelOnItem
        ) {
            // The tool and the forced choice of the capture.
            req.tools = vec![ToolDef::new(
                "get_current_time",
                "Return the current server time. Takes no arguments.",
                json!({ "type": "object", "properties": {} }),
            )];
            req.model_settings.tool_choice = Some(ToolChoice::Tool {
                name: "get_current_time".into(),
            });
        }
        // The hand-built tool call. `FragmentedToolName` is also a tool
        // scenario, but it is declined and so never reaches this function.
        if matches!(scenario, Scenario::ToolCallCleanStop) {
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Look up the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if scenario == Scenario::ParallelToolCallCleanStop {
            // The message and the tool of the parallel capture. It sets no
            // tool choice.
            req.messages = vec![Item::UserMessage {
                content: vec![ContentPart::Text {
                    text: "Get the weather in Berlin and the weather in Paris. \
                           Call the tool for both cities in one turn."
                        .into(),
                }],
            }];
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Get the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if matches!(
            scenario,
            Scenario::ThinkingToolCallCleanStop | Scenario::ReasoningCleanStop
        ) {
            // The message and the tool of the reasoning capture. The request
            // does not set the reasoning options. The script is fixed, and the
            // suite does not read the request body.
            req.messages = vec![Item::UserMessage {
                content: vec![ContentPart::Text {
                    text: "Three friends live in Berlin, Paris and Rome, one in each \
                           city. Anna does not live in Paris. Ben does not live in \
                           Rome or Berlin. Carla lives in Rome. Work out in which city \
                           Anna lives. Tell me the answer in one sentence, and then \
                           get the weather in that city."
                        .into(),
                }],
            }];
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Get the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        req
    }

    /// Build a real `BedrockModel` pointed at a local plain-HTTP endpoint.
    ///
    /// **Kept in sync by hand with `eventstream::build_bedrock_model_against`
    /// in `src/eventstream.rs`.** That copy is `#[cfg(test)]`, so it belongs to
    /// the lib's unit-test build only and is unreachable from an integration
    /// test; making it `pub` instead would pull the whole AWS SDK into the
    /// lib's dependency graph for every subject in this suite. The duplication
    /// has one consequence worth knowing: the SigV4 assertion in
    /// `bedrock_signs_the_local_request_with_sigv4` exercises the *lib* copy,
    /// not this one, so a region or credential-scope change made here alone
    /// would go unasserted. Change both, or neither.
    ///
    /// The `SdkConfig` is assembled by hand rather than through
    /// `aws_config::defaults(..).load()` because that loader is `async` and
    /// would also consult the ambient environment — a developer's real
    /// `AWS_ENDPOINT_URL` or credential profile must not be able to change what
    /// this suite talks to.
    fn build_model_against(base_url: &str) -> paigasus_helikon_providers_bedrock::BedrockModel {
        build_model_against_id(base_url, "anthropic.claude-sonnet-4-6")
    }

    /// The same model as [`build_model_against`], for the given model id.
    /// The region and the credentials are the same.
    fn build_model_against_id(
        base_url: &str,
        model_id: &str,
    ) -> paigasus_helikon_providers_bedrock::BedrockModel {
        use aws_sdk_bedrockruntime::config::{Credentials, SharedCredentialsProvider};

        let sdk_config = aws_config::SdkConfig::builder()
            // Pinned, matching `BedrockModel::from_env`, so a Dependabot
            // `aws-config` bump cannot silently shift SDK behaviour under the
            // suite.
            .behavior_version(aws_config::BehaviorVersion::v2026_12_14())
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

        paigasus_helikon_providers_bedrock::BedrockModel::converse(model_id)
            .sdk_config(&sdk_config)
            .build()
            .expect("bedrock model should build from a static SdkConfig")
    }

    /// See the module-level docs on this file for the fixture provenance rules
    /// this subject follows.
    struct Bedrock;

    #[async_trait::async_trait]
    impl StreamUnderTest for Bedrock {
        fn name(&self) -> &'static str {
            "bedrock"
        }

        fn encodes_stop_reason(&self, scenario: Scenario) -> bool {
            // MEASURED from the bytes about to be served — deliberately not
            // `scenario.expects_stop_reason()`, which would restate the
            // harness's own expectation and make the cross-check dead code.
            //
            // It has to measure something, because one scenario is otherwise
            // undetectable if its fixture drifts: `ErrorAfterStopReason`'s
            // observable events are `[TokenDelta, TokenDelta, Err]`, byte-for-
            // byte identical to `ErrorMidGeneration`'s. If `through_stop()`
            // ever lost its `messageStop`, that scenario would silently degrade
            // into its sibling with every check in the suite still passing —
            // assertion 3 skips itself when an `Err` is present, and assertion 6
            // holds either way. This is the only guard that notices.
            //
            // A substring scan is sound here. In a `vnd.amazon.eventstream`
            // frame the `:event-type` header value is stored as raw ASCII, so
            // `"messageStop"` appears literally in any frame that carries it.
            // It cannot appear anywhere else in these fixtures: no other event
            // name this subject emits contains it (`messageStart` and
            // `contentBlockStop` are the near misses, and neither does), and no
            // payload above contains the text. `scan_finds_only_the_stop_event`
            // is the test that keeps that true. For the parallel capture and the
            // reasoning capture, `parallel_script_is_the_capture` and
            // `reasoning_script_is_the_capture` check that exactly one frame
            // has the marker.
            script(scenario)
                .map(|script| {
                    script
                        .chunks
                        .iter()
                        .any(|chunk| contains(chunk, MESSAGE_STOP_EVENT_TYPE.as_bytes()))
                })
                .unwrap_or(false)
        }

        fn fixture_tool_name(&self) -> &'static str {
            TOOL_NAME
        }

        fn fixture_finish_reason(&self, scenario: Scenario) -> Option<FinishReason> {
            // Exhaustive on purpose, with no `_` arm: a newly added `Scenario`
            // must break this match at the same time it breaks `script`'s, so
            // the two cannot drift. A catch-all here would silently declare
            // `None` for the new scenario while the build failed elsewhere.
            match scenario {
                // The harness does not check the finish reason of a cancelled run.
                Scenario::CancelOnItem => None,
                // `"end_turn"` maps to `StopReason::EndTurn` and then to
                // `FinishReason::Stop` (`stream.rs`'s `finish_events`). Both of
                // these scenarios reach a `Finish`: `CleanStop` through the
                // `Metadata` path, `TruncatedAfterStopReason` through the EOF
                // flush. `ErrorAfterTerminalEvent` has the `CleanStop` bytes,
                // so its turn also ends in a `Finish`, and the abort after
                // `metadata` adds no `Err`.
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::ErrorAfterTerminalEvent => Some(FinishReason::Stop),
                // `"tool_use"` maps to `StopReason::ToolUse` and then to
                // `FinishReason::ToolCalls`, since this request is not a
                // structured-output synthesis.
                // The `messageStop` of each of the three scenario captures carries
                // `"tool_use"`.
                Scenario::ToolCallCleanStop
                | Scenario::ZeroArgToolCallCleanStop
                | Scenario::ParallelToolCallCleanStop
                | Scenario::ThinkingToolCallCleanStop
                | Scenario::ReasoningCleanStop => Some(FinishReason::ToolCalls),
                // Truncated, errored and cancelled streams must withhold
                // `Finish` entirely.
                Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::CancelMidGeneration => None,
                // Declined; never reached.
                Scenario::ErrorBeforeEndSentinel
                | Scenario::CancelAfterStopReason
                | Scenario::FragmentedToolName => None,
            }
        }

        fn fixture_channel_order(&self, scenario: Scenario) -> Option<&'static [Channel]> {
            match scenario {
                // The block order of the reasoning capture.
                Scenario::ReasoningCleanStop => {
                    Some(&[Channel::Reasoning, Channel::Text, Channel::Tool])
                }
                // The harness checks no channel order for the other scenarios
                // that this subject serves.
                _ => None,
            }
        }

        fn fixture_calls(&self, scenario: Scenario) -> &'static [ExpectedCall] {
            match scenario {
                // The one call of the zero-argument capture.
                Scenario::ZeroArgToolCallCleanStop => ZERO_ARG_CALLS,
                // The two calls of the parallel capture.
                Scenario::ParallelToolCallCleanStop => PARALLEL_CALLS,
                // The one call of the reasoning capture.
                Scenario::ReasoningCleanStop => REASONING_CALLS,
                // No other scenario this subject serves declares calls.
                _ => &[],
            }
        }

        fn cancel_trigger(&self) -> Option<CancelTrigger> {
            Some(CancelTrigger::FirstUsage)
        }

        async fn stream(&self, scenario: Scenario, cancel: CancellationToken) -> Outcome {
            match scenario {
                // No end sentinel follows `metadata` (SMA-898).
                Scenario::ErrorBeforeEndSentinel => {
                    return Outcome::Declined("the wire has no end sentinel after `metadata`")
                }
                // The name is set once, whole, in the `contentBlockStart`
                // toolUse block; there is no second event it could be split
                // across.
                Scenario::FragmentedToolName => {
                    return Outcome::Declined("name arrives whole in toolUse start")
                }
                // The translator buffers the stop reason at `MessageStop` and
                // emits nothing until `Metadata`, so between "stop reason
                // observed" and "Finish emitted" the stream is silent. With no
                // event in that window there is no edge to gate on, and any
                // gate placed there would degrade into `CancelMidGeneration`.
                Scenario::CancelAfterStopReason => {
                    return Outcome::Declined(
                        "no observable event between MessageStop and Metadata",
                    )
                }
                _ => {}
            }

            let script =
                script(scenario).expect("a scenario this subject serves must have a script");
            let mut server = PacedServer::start(script).await;
            let gate = server.take_gate();
            let model = build_model_against(&server.base_url());

            let stream = model
                .invoke(request(scenario), cancel)
                .await
                .expect("bedrock invoke should reach the local paced server");

            Outcome::Served { stream, gate }
        }
    }

    /// The `:event-type` of each frame, in order.
    ///
    /// Each chunk is decoded with the SDK's own frame decoder, so the check
    /// reads what the client reads. A chunk that does not decode as one
    /// complete frame panics.
    fn event_types(chunks: &[Vec<u8>]) -> Vec<String> {
        use aws_smithy_eventstream::frame::{DecodedFrame, MessageFrameDecoder};

        chunks
            .iter()
            .map(|chunk| {
                let mut decoder = MessageFrameDecoder::new();
                let message = match decoder
                    .decode_frame(chunk.as_slice())
                    .expect("a script chunk must decode")
                {
                    DecodedFrame::Complete(message) => message,
                    DecodedFrame::Incomplete => panic!("each chunk must be one complete frame"),
                };
                message
                    .headers()
                    .iter()
                    .find(|h| h.name().as_str() == ":event-type")
                    .expect("every frame carries an :event-type header")
                    .value()
                    .as_string()
                    .expect(":event-type is a string header")
                    .as_str()
                    .to_owned()
            })
            .collect()
    }

    /// Panic when a `metadata` frame comes before a `messageStop` frame.
    ///
    /// Bedrock sends `messageStop` first. `stream.rs` accepts both orders, so
    /// no other assertion notices a fixture in the wrong order.
    fn assert_message_stop_before_metadata(chunks: &[Vec<u8>]) {
        let types = event_types(chunks);
        let stop = types.iter().position(|t| t == MESSAGE_STOP_EVENT_TYPE);
        let meta = types.iter().position(|t| t == "metadata");
        if let (Some(stop), Some(meta)) = (stop, meta) {
            assert!(
                meta > stop,
                "metadata before messageStop: metadata at {meta}, messageStop at {stop} in {types:?}"
            );
        }
    }

    /// `CancelOnItem` sends the captured zero-argument bytes with a gate directly
    /// after the chunk that carries the trigger's event.
    #[test]
    fn cancel_on_item_script_gates_after_the_trigger_chunk() {
        // The event of the first `Usage`.
        const TRIGGER_EVENT: &[u8] = b"metadata";
        let gated = script(Scenario::CancelOnItem).expect("served");
        let base = script(Scenario::ZeroArgToolCallCleanStop).expect("served");
        assert_eq!(gated.chunks, base.chunks);
        assert_eq!(gated.ending, base.ending);
        let trigger_chunk = gated
            .chunks
            .iter()
            .position(|c| contains(c, TRIGGER_EVENT))
            .expect("the trigger's event is in the script");
        assert_eq!(gated.gate_after, Some(trigger_chunk + 1));
    }

    /// Whether `haystack` contains `needle` as a contiguous byte run.
    ///
    /// `[u8]` has no `contains(&[u8])`, and pulling in a dependency for one
    /// window scan over a fixture of a few kilobytes is not worth it.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// The soundness claim behind [`Bedrock::encodes_stop_reason`]'s substring
    /// scan: `messageStop` occurs in the hand-built `messageStop` frame and in
    /// no other hand-built frame. The zero-argument frames that this test lists
    /// do not have it. `parallel_script_is_the_capture` and
    /// `reasoning_script_is_the_capture` check that each of these two captured
    /// bodies has exactly one such frame.
    ///
    /// Without this, a future helper whose event name or payload happened to
    /// contain the marker would turn `encodes_stop_reason` into a function that
    /// answers `true` for everything — which is the same dead cross-check the
    /// method was rewritten to avoid, only harder to spot.
    #[test]
    fn scan_finds_only_the_stop_event() {
        let marker = MESSAGE_STOP_EVENT_TYPE.as_bytes();

        assert!(
            contains(&message_stop("end_turn"), marker),
            "the messageStop frame must carry the marker, or the scan measures nothing"
        );

        for (name, frame) in [
            ("messageStart", message_start()),
            ("contentBlockDelta/text", text_delta("Hel")),
            ("contentBlockStart/toolUse", tool_use_start()),
            ("contentBlockDelta/toolUse", tool_use_delta("{\"city\":")),
            ("contentBlockStop", content_block_stop()),
            ("metadata", metadata()),
            (
                "zero-arg messageStart",
                frame_raw(ZERO_ARG_EVENTS[0].0, ZERO_ARG_EVENTS[0].1.as_bytes()),
            ),
            (
                "zero-arg contentBlockStart",
                frame_raw(ZERO_ARG_EVENTS[1].0, ZERO_ARG_EVENTS[1].1.as_bytes()),
            ),
            (
                "zero-arg contentBlockDelta",
                frame_raw(ZERO_ARG_EVENTS[2].0, ZERO_ARG_EVENTS[2].1.as_bytes()),
            ),
            (
                "zero-arg contentBlockStop",
                frame_raw(ZERO_ARG_EVENTS[3].0, ZERO_ARG_EVENTS[3].1.as_bytes()),
            ),
            (
                "zero-arg metadata",
                frame_raw(ZERO_ARG_EVENTS[5].0, ZERO_ARG_EVENTS[5].1.as_bytes()),
            ),
        ] {
            assert!(
                !contains(&frame, marker),
                "{name} contains {MESSAGE_STOP_EVENT_TYPE:?}, so the scan would report a stop \
                 reason for scripts that encode none"
            );
        }
    }

    /// The check must fail on the reversed order, or it guards nothing.
    #[test]
    #[should_panic(expected = "metadata before messageStop")]
    fn a_swapped_metadata_and_message_stop_is_caught() {
        let mut chunks = vec![message_stop("end_turn"), metadata()];
        chunks.reverse();
        assert_message_stop_before_metadata(&chunks);
    }

    /// No Bedrock script may put `metadata` before `messageStop`.
    #[test]
    fn every_bedrock_script_keeps_message_stop_before_metadata() {
        let mut checked = Vec::new();
        for &scenario in Scenario::ALL {
            let Some(script) = script(scenario) else {
                continue;
            };
            let types = event_types(&script.chunks);
            if types.iter().any(|t| t == MESSAGE_STOP_EVENT_TYPE)
                && types.iter().any(|t| t == "metadata")
            {
                assert_message_stop_before_metadata(&script.chunks);
                checked.push(scenario);
            }
        }
        assert!(
            checked.len() >= 2,
            "expected at least two scripts with both frames, checked {checked:?}"
        );
        assert!(checked.contains(&Scenario::CleanStop), "{checked:?}");
        assert!(
            checked.contains(&Scenario::ToolCallCleanStop),
            "{checked:?}"
        );
    }

    /// The script is the capture: the same events, with the same payload
    /// bytes.
    ///
    /// Provenance: CAPTURED from the Bedrock Runtime endpoint
    /// `https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.anthropic.claude-haiku-5-5/converse-stream`
    /// with `curl --aws-sigv4`. The model is the inference profile
    /// `eu.anthropic.claude-haiku-5-5`. The capture ran on 2026-11-24 at
    /// 20:39:45 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.request.json`.
    /// The file is `fixtures/bedrock/zero_arg_tool_call.raw`. It
    /// is 1250 bytes. Its SHA-256 is
    /// `9196618e83783e261b5a3997d81a8cb343ff58bb1c560bff611a53c0d6a98b04`.
    /// Finding: the tool call has one `toolUse.input` delta with the empty
    /// string `""`.
    ///
    /// The suite encodes the frames again, so the test compares the decoded
    /// events (type and payload bytes) and not the raw bytes.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn zero_arg_events_are_the_capture_frames() {
        let captured = decode_frames(ZERO_ARG_RAW);
        let copied: Vec<(String, Vec<u8>)> = ZERO_ARG_EVENTS
            .iter()
            .map(|(e, p)| ((*e).to_owned(), p.as_bytes().to_vec()))
            .collect();
        assert_eq!(captured.len(), 6);
        assert_eq!(copied, captured);

        let script = script(Scenario::ZeroArgToolCallCleanStop).expect("served");
        assert_eq!(decode_frames(&script.chunks.concat()), captured);
    }

    /// The script is the capture: the same frames, with the original headers
    /// and CRCs.
    ///
    /// Provenance: CAPTURED from the Bedrock Runtime endpoint
    /// `https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.anthropic.claude-haiku-5-5/converse-stream`
    /// with `curl --aws-sigv4`. The model is the inference profile
    /// `eu.anthropic.claude-haiku-5-5` (in the URL). The capture ran on
    /// 2026-12-28 at 19:55:16 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/bedrock/parallel_tool_calls.request.json`.
    /// The file is `fixtures/bedrock/parallel_tool_calls.raw`. It is 3082
    /// bytes. Its SHA-256 is
    /// `c1f7c74bd01db0b9ba57c74de46f5d310c37b49250ff15f20619a2ac32723074`.
    /// No test checks the SHA-256. The file has no header, as in the SMA-860
    /// `.raw` convention (see `.gitattributes`).
    ///
    /// Finding: the stream has two `get_weather` calls, at block index 0 and 1.
    /// Each call is a block start, one empty `toolUse.input` delta, three
    /// fragments and a block stop. The first call is complete before the second
    /// call starts.
    ///
    /// The script reads the file, so the comparison of the joined chunks with
    /// the file cannot fail today. It protects against a later change of the
    /// script source.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn parallel_script_is_the_capture() {
        assert_eq!(PARALLEL_RAW.len(), 3082);
        let script = script(Scenario::ParallelToolCallCleanStop).expect("served");
        assert_eq!(script.ending, Ending::Clean);
        assert_eq!(script.gate_after, None);
        assert_eq!(script.chunks.len(), 15);
        assert_eq!(script.chunks.concat(), PARALLEL_RAW);

        let call = [
            "contentBlockStart",
            "contentBlockDelta",
            "contentBlockDelta",
            "contentBlockDelta",
            "contentBlockDelta",
            "contentBlockStop",
        ];
        let mut expected = vec!["messageStart"];
        expected.extend(call);
        expected.extend(call);
        expected.extend(["messageStop", "metadata"]);
        assert_eq!(event_types(&script.chunks), expected);

        let stops = script
            .chunks
            .iter()
            .filter(|c| contains(c, MESSAGE_STOP_EVENT_TYPE.as_bytes()))
            .count();
        assert_eq!(stops, 1);

        let indexes: Vec<u64> = decode_frames(PARALLEL_RAW)
            .iter()
            .filter_map(|(_, payload)| {
                let value: serde_json::Value =
                    serde_json::from_slice(payload).expect("each payload is JSON");
                value["contentBlockIndex"].as_u64()
            })
            .collect();
        assert_calls_in_sequence(&indexes);
    }

    /// The scripts of `ThinkingToolCallCleanStop` and `ReasoningCleanStop` are
    /// the capture: the same frames, with the original headers and CRCs.
    ///
    /// Provenance: CAPTURED from the Bedrock Runtime endpoint
    /// `https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.anthropic.claude-haiku-5-5/converse-stream`.
    /// The botocore script
    /// `docs/superpowers/probes/2026-12-15-sma-944-bedrock-stream-capture.py`
    /// signed and sent the request. The model is the inference profile
    /// `eu.anthropic.claude-haiku-5-5` (in the URL). The capture ran on
    /// 2026-12-30 at 11:05:13 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/bedrock/reasoning_text_tool_call.request.json`.
    /// The file is `fixtures/bedrock/reasoning_text_tool_call.raw`. It is
    /// 12608 bytes. Its SHA-256 is
    /// `a65e730d2f837437790a061edc3b16e063acba1469df98128d6978f48d1d62d0`.
    /// No test checks the SHA-256. The file has no header, as in the SMA-860
    /// `.raw` convention (see `.gitattributes`).
    ///
    /// Finding:
    ///
    /// 1. Block 0 has 29 reasoning text deltas, then one signature delta, then
    ///    a stop. It has no `contentBlockStart`.
    /// 2. Block 1 has 8 text deltas and a stop. It has no `contentBlockStart`.
    /// 3. Block 2 is the tool call: a start, one empty input delta, three
    ///    fragments and a stop. Then come `messageStop` and `metadata`.
    /// 4. The request sets adaptive thinking with `display: summarized`, effort
    ///    `max` and a puzzle prompt. With no effort and a simple prompt, the
    ///    model did not reason (2 of 2). The effort and the prompt changed
    ///    together, so no run separates them.
    ///
    /// The script reads the file, so the comparison of the joined chunks with
    /// the file cannot fail today. It protects against a later change of the
    /// script source.
    ///
    /// The test also checks that the reasoning text is not blank. The floor of
    /// `ReasoningCleanStop` accepts an empty `ReasoningDelta`, so the floor
    /// alone does not show that the capture has reasoning text.
    ///
    /// The test also checks that the capture has one signature delta that is not
    /// blank. `ThinkingToolCallCleanStop` needs it. Without a signature, the
    /// translator sends no call-scoped `ProviderData`.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn reasoning_script_is_the_capture() {
        assert_eq!(REASONING_RAW.len(), 12608);
        for scenario in [
            Scenario::ThinkingToolCallCleanStop,
            Scenario::ReasoningCleanStop,
        ] {
            let script = script(scenario).expect("served");
            assert_eq!(script.ending, Ending::Clean, "{scenario:?}");
            assert_eq!(script.gate_after, None, "{scenario:?}");
            assert_eq!(script.chunks.len(), 49, "{scenario:?}");
            assert_eq!(script.chunks.concat(), REASONING_RAW, "{scenario:?}");
        }

        let chunks = split_frames(REASONING_RAW);
        let types = event_types(&chunks);
        assert_eq!(
            runs(types.iter().map(String::as_str)),
            [
                ("messageStart", 1),
                // 29 reasoning text deltas and one signature delta.
                ("contentBlockDelta", 30),
                ("contentBlockStop", 1),
                ("contentBlockDelta", 8),
                ("contentBlockStop", 1),
                ("contentBlockStart", 1),
                ("contentBlockDelta", 4),
                ("contentBlockStop", 1),
                ("messageStop", 1),
                ("metadata", 1),
            ]
        );
        let stops = chunks
            .iter()
            .filter(|c| contains(c, MESSAGE_STOP_EVENT_TYPE.as_bytes()))
            .count();
        assert_eq!(stops, 1);

        let payloads: Vec<serde_json::Value> = decode_frames(REASONING_RAW)
            .iter()
            .map(|(_, p)| serde_json::from_slice(p).expect("each payload is JSON"))
            .collect();
        let mut blocks: Vec<u64> = payloads
            .iter()
            .filter_map(|p| p["contentBlockIndex"].as_u64())
            .collect();
        blocks.dedup();
        assert_eq!(blocks, [0, 1, 2]);

        let reasoning: Vec<&str> = payloads
            .iter()
            .filter_map(|p| p["delta"]["reasoningContent"]["text"].as_str())
            .collect();
        assert_eq!(reasoning.len(), 29);
        assert!(!reasoning.concat().trim().is_empty());

        let signatures: Vec<&str> = payloads
            .iter()
            .filter_map(|p| p["delta"]["reasoningContent"]["signature"].as_str())
            .collect();
        assert_eq!(signatures.len(), 1);
        assert!(!signatures[0].trim().is_empty());
    }

    /// The table is the capture: the same events, with the same payload bytes.
    ///
    /// Provenance: CAPTURED from
    /// `https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.amazon.nova-pro-v1%3A0/converse-stream`,
    /// signed with botocore SigV4. The model is the inference profile
    /// `eu.amazon.nova-pro-v1:0`. The capture ran on 2026-11-29 at 16:50:00
    /// UTC (the file time of the capture). The request is
    /// `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_structured_output.request.json`.
    /// The file is `fixtures/bedrock/nova_pro_structured_output.raw`. It is
    /// 1277 bytes. Its SHA-256 is
    /// `52dc8fc4d40047d63951b8140f37938a728bbea44005da2940cd1a2acab5877a`.
    /// It is the first of three Nova Pro calls with this name in the SMA-876
    /// probe.
    ///
    /// Finding: Nova Pro returns the name `paigasus_structured_output`
    /// unchanged. With `__paigasus_structured_output__` it returned
    /// `paigasus_structured_output__` (SMA-876).
    ///
    /// The probe request is not the request that the provider sends. The tool
    /// description differs (`Return the answer.`). The provider also applies
    /// the Nova schema rewrite and its inference config.
    ///
    /// `.raw` file: Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn nova_pro_structured_output_events_are_the_capture_frames() {
        let captured = decode_frames(NOVA_PRO_SO_RAW);
        let copied: Vec<(String, Vec<u8>)> = NOVA_PRO_SO_EVENTS
            .iter()
            .map(|(e, p)| ((*e).to_owned(), p.as_bytes().to_vec()))
            .collect();
        assert_eq!(captured.len(), 6);
        assert_eq!(copied, captured);
    }

    /// The table is the capture: the same events, with the same payload bytes.
    ///
    /// Provenance: CAPTURED from
    /// `https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.amazon.nova-pro-v1%3A0/converse-stream`,
    /// signed with botocore SigV4. The model is the inference profile
    /// `eu.amazon.nova-pro-v1:0`. The region is `eu-central-1`. The capture
    /// ran on 2026-11-29 at 16:50 UTC (the file time of the capture, capture
    /// 24 of the SMA-876 probe). The request is
    /// `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_underscore_tool.request.json`.
    /// The file is `fixtures/bedrock/nova_pro_underscore_tool.raw`. It is
    /// 1187 bytes. Its SHA-256 is
    /// `2bf92860da9efee346d7c94f571ead4f313ea3f504cafd304dede151a4a9d9c7`.
    ///
    /// Finding: the request declares the tool name `_x_tool`. Nova Pro returns
    /// the name `x_tool`. It removes the leading underscores (SMA-877).
    ///
    /// The probe request is not the request that the provider sends. The tool
    /// description differs (`Return the answer.`). The probe applies no Nova
    /// schema rewrite and no inference config.
    ///
    /// `.raw` file: Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn nova_pro_underscore_tool_events_are_the_capture_frames() {
        let captured = decode_frames(NOVA_PRO_UNDERSCORE_RAW);
        let copied: Vec<(String, Vec<u8>)> = NOVA_PRO_UNDERSCORE_EVENTS
            .iter()
            .map(|(e, p)| ((*e).to_owned(), p.as_bytes().to_vec()))
            .collect();
        assert_eq!(captured.len(), 6);
        assert_eq!(copied, captured);
    }

    /// The table is the capture: the same events, with the same payload bytes.
    ///
    /// Provenance: CAPTURED from
    /// `https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.amazon.nova-pro-v1%3A0/converse-stream`,
    /// signed with botocore SigV4. The model is the inference profile
    /// `eu.amazon.nova-pro-v1:0`. The region is `eu-central-1`. The capture
    /// ran on 2026-11-29 at 16:50 UTC (the file time of the capture, capture
    /// 25 of the SMA-876 probe). The request is
    /// `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_double_underscore_tool.request.json`.
    /// The file is `fixtures/bedrock/nova_pro_double_underscore_tool.raw`. It is
    /// 1201 bytes. Its SHA-256 is
    /// `44d2826f08e75ddeb9d81ca7c992c73a746cd51d0b084d630a85a121c745f8bf`.
    ///
    /// Finding: the request declares the tool name `__a__`. Nova Pro returns
    /// the name `a__`. It removes the leading underscores (SMA-877).
    ///
    /// The probe request is not the request that the provider sends. The tool
    /// description differs (`Return the answer.`). The probe applies no Nova
    /// schema rewrite and no inference config.
    ///
    /// `.raw` file: Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn nova_pro_double_underscore_tool_events_are_the_capture_frames() {
        let captured = decode_frames(NOVA_PRO_DOUBLE_UNDERSCORE_RAW);
        let copied: Vec<(String, Vec<u8>)> = NOVA_PRO_DOUBLE_UNDERSCORE_EVENTS
            .iter()
            .map(|(e, p)| ((*e).to_owned(), p.as_bytes().to_vec()))
            .collect();
        assert_eq!(captured.len(), 6);
        assert_eq!(copied, captured);
    }

    /// A structured-output call on Nova Pro: the tool input comes back as
    /// JSON text and the stream ends with `Finish { Stop }`.
    ///
    /// Served script: the suite encodes the prelude, the header block and the
    /// CRCs again. The header order is `:message-type`, `:event-type`,
    /// `:content-type`. The capture has `:event-type`, `:content-type`,
    /// `:message-type`. The payload bytes are unchanged
    /// ([`NOVA_PRO_SO_EVENTS`]).
    #[tokio::test]
    async fn nova_pro_structured_output_ends_with_stop_and_json_text() {
        use futures_util::StreamExt;
        use paigasus_helikon_core::{ModelEvent, ResponseFormat};

        let request_json: serde_json::Value =
            serde_json::from_str(NOVA_PRO_SO_REQUEST).expect("the request fixture is JSON");
        let schema =
            request_json["toolConfig"]["tools"][0]["toolSpec"]["inputSchema"]["json"].clone();
        assert!(schema.is_object(), "the request fixture holds a schema");

        let server = PacedServer::start(Script {
            content_type: "application/vnd.amazon.eventstream",
            chunks: NOVA_PRO_SO_EVENTS
                .iter()
                .map(|(event, payload)| frame_raw(event, payload.as_bytes()))
                .collect(),
            gate_after: None,
            ending: Ending::Clean,
        })
        .await;
        let model = build_model_against_id(&server.base_url(), "eu.amazon.nova-pro-v1:0");

        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text {
                text: "Give the largest city in France.".into(),
            }],
        }];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "City".into(),
            schema,
            strict: false,
        });

        let stream = model
            .invoke(req, CancellationToken::new())
            .await
            .expect("bedrock invoke should reach the local paced server");
        let items: Vec<_> = stream.collect().await;

        let mut events = Vec::new();
        for item in items {
            events.push(item.expect("the stream must not carry an error"));
        }
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. })),
            "no tool call delta expected: {events:?}"
        );
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                ModelEvent::TokenDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, r#"{"city":"Paris","population":2148000}"#);
        serde_json::from_str::<serde_json::Value>(&text).expect("the text is JSON");
        assert!(
            matches!(
                events.last(),
                Some(ModelEvent::Finish {
                    reason: FinishReason::Stop,
                    ..
                })
            ),
            "the last event must be Finish(Stop): {events:?}"
        );
    }

    /// Serve `events` as a Nova tool-call stream, force the tool `declared`
    /// with the schema from `request_fixture`, and return the joined tool
    /// call name, the joined arguments and the last event.
    async fn run_forced_tool_replay(
        model_id: &str,
        events: &[(&str, &str); 6],
        request_fixture: &str,
        declared: &str,
    ) -> (String, String, paigasus_helikon_core::ModelEvent) {
        use futures_util::StreamExt;

        let request_json: serde_json::Value =
            serde_json::from_str(request_fixture).expect("the request fixture is JSON");
        let schema =
            request_json["toolConfig"]["tools"][0]["toolSpec"]["inputSchema"]["json"].clone();
        assert!(schema.is_object(), "the request fixture holds a schema");

        let server = PacedServer::start(Script {
            content_type: "application/vnd.amazon.eventstream",
            chunks: events
                .iter()
                .map(|(event, payload)| frame_raw(event, payload.as_bytes()))
                .collect(),
            gate_after: None,
            ending: Ending::Clean,
        })
        .await;
        let model = build_model_against_id(&server.base_url(), model_id);

        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text {
                text: "Give the largest city in France.".into(),
            }],
        }];
        req.tools = vec![ToolDef::new(declared, "Return the answer.", schema)];
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: declared.into(),
        });

        let stream = model
            .invoke(req, CancellationToken::new())
            .await
            .expect("bedrock invoke should reach the local paced server");
        let items: Vec<_> = stream.collect().await;
        let mut events = Vec::new();
        for item in items {
            events.push(item.expect("the stream must not carry an error"));
        }
        let mut name = String::new();
        let mut args = String::new();
        for e in &events {
            if let paigasus_helikon_core::ModelEvent::ToolCallDelta {
                name: n,
                args_delta,
                ..
            } = e
            {
                if let Some(n) = n {
                    name.push_str(n);
                }
                args.push_str(args_delta);
            }
        }
        let last = events.last().cloned().expect("the stream has events");
        (name, args, last)
    }

    /// A forced tool call on Nova Pro, declared as `_x_tool`. The model
    /// returns `x_tool`. The provider gives the declared name back.
    ///
    /// Served script: the suite encodes the prelude, the header block and the
    /// CRCs again. The header order is `:message-type`, `:event-type`,
    /// `:content-type`. The capture has `:event-type`, `:content-type`,
    /// `:message-type`. The payload bytes are unchanged
    /// ([`NOVA_PRO_UNDERSCORE_EVENTS`]).
    #[tokio::test]
    async fn nova_pro_underscore_tool_call_keeps_the_declared_name() {
        let (name, args, last) = run_forced_tool_replay(
            "eu.amazon.nova-pro-v1:0",
            &NOVA_PRO_UNDERSCORE_EVENTS,
            NOVA_PRO_UNDERSCORE_REQUEST,
            "_x_tool",
        )
        .await;
        assert_eq!(name, "_x_tool");
        let parsed: serde_json::Value = serde_json::from_str(&args).expect("the args are JSON");
        assert_eq!(parsed, json!({"city": "Paris", "population": 2148271}));
        assert!(
            matches!(
                last,
                paigasus_helikon_core::ModelEvent::Finish {
                    reason: FinishReason::ToolCalls,
                    ..
                }
            ),
            "the last event must be Finish(ToolCalls): {last:?}"
        );
    }

    /// The same script on Nova 2. Nova 2 keeps leading underscores, so the
    /// provider does not restore a name and the name stays `x_tool`.
    ///
    /// Served script: the same edit as for
    /// [`nova_pro_underscore_tool_call_keeps_the_declared_name`]. The
    /// payload bytes are unchanged.
    #[tokio::test]
    async fn nova_2_does_not_restore_the_underscore_tool_name() {
        let (name, _args, _last) = run_forced_tool_replay(
            "eu.amazon.nova-2-lite-v1:0",
            &NOVA_PRO_UNDERSCORE_EVENTS,
            NOVA_PRO_UNDERSCORE_REQUEST,
            "_x_tool",
        )
        .await;
        assert_eq!(name, "x_tool");
    }

    /// A forced tool call on Nova Pro, declared as `__a__`. The model
    /// returns `a__`. The provider gives the declared name back.
    ///
    /// Served script: the same edit as for
    /// [`nova_pro_underscore_tool_call_keeps_the_declared_name`]. The
    /// payload bytes are unchanged ([`NOVA_PRO_DOUBLE_UNDERSCORE_EVENTS`]).
    #[tokio::test]
    async fn nova_pro_double_underscore_tool_call_keeps_the_declared_name() {
        let (name, _args, _last) = run_forced_tool_replay(
            "eu.amazon.nova-pro-v1:0",
            &NOVA_PRO_DOUBLE_UNDERSCORE_EVENTS,
            NOVA_PRO_DOUBLE_UNDERSCORE_REQUEST,
            "__a__",
        )
        .await;
        assert_eq!(name, "__a__");
    }

    /// The tool capture of Nova Pro for the argument names of SMA-881.
    const NOVA_PRO_ARGS_TOOL_RAW: &[u8] =
        include_bytes!("../fixtures/bedrock/nova_pro_underscore_args_tool.raw");

    /// The request of [`NOVA_PRO_ARGS_TOOL_RAW`].
    const NOVA_PRO_ARGS_TOOL_REQUEST: &str =
        include_str!("../fixtures/bedrock/nova_pro_underscore_args_tool.request.json");

    /// The structured-output capture of Nova Pro for the argument names of SMA-881.
    const NOVA_PRO_ARGS_STRUCTURED_RAW: &[u8] =
        include_bytes!("../fixtures/bedrock/nova_pro_underscore_args_structured.raw");

    /// The request of [`NOVA_PRO_ARGS_STRUCTURED_RAW`].
    const NOVA_PRO_ARGS_STRUCTURED_REQUEST: &str =
        include_str!("../fixtures/bedrock/nova_pro_underscore_args_structured.request.json");

    /// The tool capture of Nova 2 Lite for the argument names of SMA-881.
    const NOVA_2_LITE_ARGS_TOOL_RAW: &[u8] =
        include_bytes!("../fixtures/bedrock/nova_2_lite_underscore_args_tool.raw");

    /// The request of [`NOVA_2_LITE_ARGS_TOOL_RAW`].
    const NOVA_2_LITE_ARGS_TOOL_REQUEST: &str =
        include_str!("../fixtures/bedrock/nova_2_lite_underscore_args_tool.request.json");

    /// The structured-output capture of Nova 2 Lite for the argument names of SMA-881.
    const NOVA_2_LITE_ARGS_STRUCTURED_RAW: &[u8] =
        include_bytes!("../fixtures/bedrock/nova_2_lite_underscore_args_structured.raw");

    /// The request of [`NOVA_2_LITE_ARGS_STRUCTURED_RAW`].
    const NOVA_2_LITE_ARGS_STRUCTURED_REQUEST: &str =
        include_str!("../fixtures/bedrock/nova_2_lite_underscore_args_structured.request.json");

    /// The four argument-name captures are intact: the event count, the byte
    /// length and the first and last event types match the capture.
    ///
    /// Provenance: CAPTURED from
    /// `https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.amazon.nova-pro-v1%3A0/converse-stream`
    /// and from the same URL with the model `eu.amazon.nova-2-lite-v1%3A0`,
    /// signed with botocore SigV4 (run with `uv run --no-project --with
    /// botocore`). The models are the inference profiles
    /// `eu.amazon.nova-pro-v1:0` and `eu.amazon.nova-2-lite-v1:0`. The region
    /// is `eu-central-1`. The captures ran on 2026-12-05. The request files
    /// are `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_underscore_args_tool.request.json`
    /// and the three files with the same stem (`nova_pro_underscore_args_structured`,
    /// `nova_2_lite_underscore_args_tool`, `nova_2_lite_underscore_args_structured`).
    /// The tool requests declare `lookup_record` with `toolChoice: auto`. The
    /// structured requests force `paigasus_structured_output`.
    ///
    /// The files (the time is the file time, in UTC):
    ///
    /// - `nova_pro_underscore_args_tool.raw`: 12162 bytes, 64 events, 10:19:48.
    ///   SHA-256 `69861d8bf47c75c821f26d42d9f0b46cc36ac607daeddaf1039f2b36aff8b31b`.
    /// - `nova_pro_underscore_args_structured.raw`: 1287 bytes, 6 events, 10:19:50.
    ///   SHA-256 `ace8a9a8da97fa5744d79eb02bdd0ff4343033aa1b6b8e4e4debe73944689a66`.
    /// - `nova_2_lite_underscore_args_tool.raw`: 1346 bytes, 6 events, 10:19:51.
    ///   SHA-256 `74c2d1f6995937c1e54df32e624fe0c381bde4b9ba6bc6d6b8e4a2d4b8ea1896`.
    /// - `nova_2_lite_underscore_args_structured.raw`: 1331 bytes, 6 events, 10:19:53.
    ///   SHA-256 `3da12e80a06d93685bc287417d0104dc8823d6eaa033598e80406114386d2a01`.
    ///
    /// Finding: the schema has the top-level properties `_id`, `_meta`, `_tags`
    /// and `name__`. Nova Pro returns `id`, `meta` and `tags`. It removes the
    /// leading underscores from the top-level names only. It keeps `_k`, `_v`
    /// and `name__` (SMA-881). Nova 2 Lite returns all names as declared.
    ///
    /// The probe request is not the request that the provider sends. The tool
    /// description differs (`Record a lookup. Fill every field.`). The probe
    /// applies no Nova schema rewrite. `inferenceConfig.maxTokens` is 512.
    ///
    /// `.raw` file: Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn nova_pro_underscore_args_captures_are_intact() {
        let captures: [(&[u8], usize, usize); 4] = [
            (NOVA_PRO_ARGS_TOOL_RAW, 12162, 64),
            (NOVA_PRO_ARGS_STRUCTURED_RAW, 1287, 6),
            (NOVA_2_LITE_ARGS_TOOL_RAW, 1346, 6),
            (NOVA_2_LITE_ARGS_STRUCTURED_RAW, 1331, 6),
        ];
        for (raw, length, count) in captures {
            let frames = decode_frames(raw);
            assert_eq!(raw.len(), length);
            assert_eq!(frames.len(), count);
            assert_eq!(frames.first().map(|f| f.0.as_str()), Some("messageStart"));
            assert_eq!(frames.last().map(|f| f.0.as_str()), Some("metadata"));
        }
    }

    /// Serve the capture `raw`, byte for byte, and collect the events of the
    /// stream. The request comes from `request_fixture`. If `structured` is
    /// true, the request asks for the schema as structured output. If not, it
    /// declares the tool from the request file.
    ///
    /// Served script: the suite encodes the prelude, the header block and the
    /// CRCs again. The header order is `:message-type`, `:event-type`,
    /// `:content-type`. The capture has `:event-type`, `:content-type`,
    /// `:message-type`. The payload bytes are unchanged.
    async fn run_args_replay(
        model_id: &str,
        raw: &[u8],
        request_fixture: &str,
        structured: bool,
    ) -> Vec<paigasus_helikon_core::ModelEvent> {
        run_frames_replay(
            model_id,
            decode_frames(raw)
                .iter()
                .map(|(event, payload)| frame_raw(event, payload))
                .collect(),
            request_fixture,
            structured,
        )
        .await
    }

    /// Serve `frames`, one chunk each, and collect the events of the stream.
    /// The request comes from `request_fixture`, as in [`run_args_replay`].
    async fn run_frames_replay(
        model_id: &str,
        frames: Vec<Vec<u8>>,
        request_fixture: &str,
        structured: bool,
    ) -> Vec<paigasus_helikon_core::ModelEvent> {
        use futures_util::StreamExt;
        use paigasus_helikon_core::ResponseFormat;

        let request_json: serde_json::Value =
            serde_json::from_str(request_fixture).expect("the request fixture is JSON");
        let text = request_json["messages"][0]["content"][0]["text"]
            .as_str()
            .expect("the request fixture holds the user text")
            .to_owned();
        let spec = &request_json["toolConfig"]["tools"][0]["toolSpec"];
        let schema = spec["inputSchema"]["json"].clone();
        assert!(schema.is_object(), "the request fixture holds a schema");

        let server = PacedServer::start(Script {
            content_type: "application/vnd.amazon.eventstream",
            chunks: frames,
            gate_after: None,
            ending: Ending::Clean,
        })
        .await;
        let model = build_model_against_id(&server.base_url(), model_id);

        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text { text }],
        }];
        if structured {
            req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
                name: "Record".into(),
                schema,
                strict: false,
            });
        } else {
            let name = spec["name"].as_str().expect("the request names the tool");
            req.tools = vec![ToolDef::new(
                name,
                spec["description"]
                    .as_str()
                    .expect("the tool has a description"),
                schema,
            )];
            req.model_settings.tool_choice = Some(ToolChoice::Auto);
        }

        let stream = model
            .invoke(req, CancellationToken::new())
            .await
            .expect("bedrock invoke should reach the local paced server");
        let items: Vec<_> = stream.collect().await;
        let mut events = Vec::new();
        for item in items {
            events.push(item.expect("the stream must not carry an error"));
        }
        events
    }

    /// The arguments of the tool calls in `events`: the joined argument
    /// text, and the tool name.
    fn joined_tool_call(events: &[paigasus_helikon_core::ModelEvent]) -> (String, String) {
        let mut name = String::new();
        let mut args = String::new();
        for e in events {
            if let paigasus_helikon_core::ModelEvent::ToolCallDelta {
                name: n,
                args_delta,
                ..
            } = e
            {
                if let Some(n) = n {
                    name.push_str(n);
                }
                args.push_str(args_delta);
            }
        }
        (name, args)
    }

    /// The joined text of the `TokenDelta` events in `events`.
    fn joined_text(events: &[paigasus_helikon_core::ModelEvent]) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                paigasus_helikon_core::ModelEvent::TokenDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The object the probe asked the model to fill, with the declared names.
    fn declared_record() -> serde_json::Value {
        json!({
            "_id": "abc-1",
            "_meta": {"_k": "k1", "plain": "p1"},
            "_tags": [{"_v": "t1"}, {"_v": "t2"}],
            "name__": "Bob"
        })
    }

    /// Nova Pro removes the leading underscores from the top-level argument
    /// names. The provider gives the declared names back.
    #[tokio::test]
    async fn nova_pro_tool_call_gets_declared_argument_names() {
        let events = run_args_replay(
            "eu.amazon.nova-pro-v1:0",
            NOVA_PRO_ARGS_TOOL_RAW,
            NOVA_PRO_ARGS_TOOL_REQUEST,
            false,
        )
        .await;
        let (name, args) = joined_tool_call(&events);
        assert_eq!(name, "lookup_record");
        let parsed: serde_json::Value = serde_json::from_str(&args).expect("the args are JSON");
        assert_eq!(parsed, declared_record());
        assert!(
            matches!(
                events.last(),
                Some(paigasus_helikon_core::ModelEvent::Finish {
                    reason: FinishReason::ToolCalls,
                    ..
                })
            ),
            "the last event must be Finish(ToolCalls): {events:?}"
        );
    }

    /// The Nova Pro capture on a Nova 2 model id. The gate is the model id
    /// only, so the provider does not restore any name.
    #[tokio::test]
    async fn nova_2_model_id_does_not_restore_argument_names() {
        let events = run_args_replay(
            "eu.amazon.nova-2-lite-v1:0",
            NOVA_PRO_ARGS_TOOL_RAW,
            NOVA_PRO_ARGS_TOOL_REQUEST,
            false,
        )
        .await;
        let (_name, args) = joined_tool_call(&events);
        let parsed: serde_json::Value = serde_json::from_str(&args).expect("the args are JSON");
        let mut keys: Vec<&str> = parsed
            .as_object()
            .expect("the args are an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["id", "meta", "name__", "tags"]);
    }

    /// A structured-output reply of Nova Pro. The provider gives the
    /// declared property names back and the stream ends with `Finish(Stop)`.
    #[tokio::test]
    async fn nova_pro_structured_output_gets_declared_property_names() {
        let events = run_args_replay(
            "eu.amazon.nova-pro-v1:0",
            NOVA_PRO_ARGS_STRUCTURED_RAW,
            NOVA_PRO_ARGS_STRUCTURED_REQUEST,
            true,
        )
        .await;
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, paigasus_helikon_core::ModelEvent::ToolCallDelta { .. })),
            "no tool call delta expected: {events:?}"
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&joined_text(&events)).expect("the text is JSON");
        assert_eq!(parsed, declared_record());
        assert!(
            matches!(
                events.last(),
                Some(paigasus_helikon_core::ModelEvent::Finish {
                    reason: FinishReason::Stop,
                    ..
                })
            ),
            "the last event must be Finish(Stop): {events:?}"
        );
    }

    /// Nova 2 Lite keeps the leading underscores. The provider passes the
    /// tool arguments and the structured text through.
    #[tokio::test]
    async fn nova_2_lite_captures_keep_underscore_names() {
        let tool = run_args_replay(
            "eu.amazon.nova-2-lite-v1:0",
            NOVA_2_LITE_ARGS_TOOL_RAW,
            NOVA_2_LITE_ARGS_TOOL_REQUEST,
            false,
        )
        .await;
        let (_name, args) = joined_tool_call(&tool);
        let parsed: serde_json::Value = serde_json::from_str(&args).expect("the args are JSON");
        assert_eq!(parsed, declared_record());

        let structured = run_args_replay(
            "eu.amazon.nova-2-lite-v1:0",
            NOVA_2_LITE_ARGS_STRUCTURED_RAW,
            NOVA_2_LITE_ARGS_STRUCTURED_REQUEST,
            true,
        )
        .await;
        let parsed: serde_json::Value =
            serde_json::from_str(&joined_text(&structured)).expect("the text is JSON");
        assert_eq!(parsed, declared_record());
    }

    /// `ErrorAfterTerminalEvent` sends the `CleanStop` bytes and then aborts.
    /// With `Ending::Clean` the scenario would pass without a cut.
    #[test]
    fn error_after_terminal_event_script_cuts_after_the_turn() {
        let cut = script(Scenario::ErrorAfterTerminalEvent).expect("served");
        assert_eq!(cut.ending, Ending::Abort);
        assert_eq!(cut.gate_after, None);
        assert_eq!(cut.chunks, script(Scenario::CleanStop).unwrap().chunks);
    }

    /// The request of `fixtures/bedrock/zero_arg_tool_call.request.json`. Its
    /// schema `{"type":"object","properties":{}}` accepts `{}`.
    const ZERO_ARG_REQUEST: &str =
        include_str!("../fixtures/bedrock/zero_arg_tool_call.request.json");

    /// Provenance: CAPTURED with named reconstructed parts. The base is
    /// `fixtures/bedrock/zero_arg_tool_call.raw`, CAPTURED from the Bedrock
    /// Runtime `converse-stream` endpoint (inference profile
    /// `eu.anthropic.claude-haiku-5-5`, `eu-central-1`) on 2026-11-24. The
    /// reconstructed part is the tool name in each payload.
    /// Changed: tool name `get_current_time` -> `paigasus_structured_output`
    /// in each payload. Removed: nothing. Added: nothing.
    ///
    /// The capture has one `toolUse.input` delta with the empty string. The
    /// test renames the tool in each payload to `paigasus_structured_output`.
    /// That is the value of `SYNTHESIZED_TOOL_NAME` in
    /// `paigasus-helikon-providers-bedrock` (the constant is not public). The
    /// text that the stream gives must parse the way `collect_typed` in core
    /// parses it: `serde_json::from_str(final_text.trim())`. This crate has no
    /// `serde` derive, so the test parses to a `serde_json::Value` and checks
    /// for an empty object. A struct with only optional fields parses from
    /// `{}` the same way.
    #[tokio::test]
    async fn blank_synthesized_call_parses_as_empty_object() {
        let frames: Vec<Vec<u8>> = decode_frames(ZERO_ARG_RAW)
            .iter()
            .map(|(event, payload)| {
                let payload = String::from_utf8(payload.clone())
                    .expect("the payload is UTF-8")
                    .replace("\"get_current_time\"", "\"paigasus_structured_output\"");
                frame_raw(event, payload.as_bytes())
            })
            .collect();
        let events = run_frames_replay(
            "eu.anthropic.claude-haiku-5-5",
            frames,
            ZERO_ARG_REQUEST,
            true,
        )
        .await;

        let mut acc = paigasus_helikon_core::ModelTurnAccumulator::new("t");
        for e in &events {
            acc.observe(e);
        }
        let turn = acc.finish().expect("the turn is whole");
        let final_text: String = turn
            .items
            .iter()
            .filter_map(|i| match i {
                Item::AssistantMessage { content, .. } => Some(content),
                _ => None,
            })
            .flatten()
            .filter_map(|p| match p {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let parsed: serde_json::Value =
            serde_json::from_str(final_text.trim()).expect("the final text is JSON");
        assert!(parsed.is_object(), "{parsed:?}");
        assert_eq!(parsed, json!({}));
        assert!(
            matches!(
                events.last(),
                Some(paigasus_helikon_core::ModelEvent::Finish {
                    reason: FinishReason::Stop,
                    ..
                })
            ),
            "the last event must be Finish(Stop): {events:?}"
        );
    }

    #[tokio::test]
    async fn conforms() {
        assert_conforms(&Bedrock).await;
    }
}

/// The `Model::invoke` stream contract, checked against the OpenAI Chat
/// Completions backend.
///
/// This is the subject whose historical defect motivated the whole suite:
/// SMA-522 (PR #197), where this exact translator emitted `Finish` before
/// `Usage` on every streaming turn. It went undetected because the fixtures
/// in place at the time put `usage` *before* `finish_reason`. The SMA-522
/// LiteLLM proxy capture (`chat_text_usage_trailing.txt`) shows `usage`
/// after `finish_reason`. `CleanStop` below places `usage` after the
/// `finish_reason` chunk for exactly that reason.
///
/// # Fixture provenance
///
/// Every envelope shape below is transcribed from a committed fixture in this
/// workspace, cited on the helper that builds it. Each source is either a
/// capture through a LiteLLM proxy or a hand-authored file.
///
/// Three scripts do not use hand-built frames. Each one sends a recorded
/// `api.openai.com` Chat Completions stream byte for byte:
///
/// - `ToolCallCleanStop`: `fixtures/openai_chat/single_tool_call.raw`
///   (SMA-859).
/// - `ParallelToolCallCleanStop`:
///   `fixtures/openai_chat/parallel_tool_calls.raw` (SMA-859).
/// - `ZeroArgToolCallCleanStop`:
///   `fixtures/openai_chat/zero_arg_tool_call.raw` (SMA-860).
///
/// The sources of the hand-built frames are:
///
/// - `crates/paigasus-helikon-providers-openai/tests/fixtures/chat_text_usage_trailing.txt`
///   — CAPTURED with named reconstructed parts, through a LiteLLM proxy with
///   a keyless `mock_response` (SMA-522, PR #197): content deltas, the
///   `finish_reason` chunk, the trailing `usage` chunk, `[DONE]`.
/// - `crates/paigasus-helikon-providers-openai/tests/chat_wire.rs`'s
///   `happy_path_text_completion` fixture body — HAND-AUTHORED. It is the
///   source of the explicit `"finish_reason":null` that [`text_delta`] sends
///   on each content delta. The recorded `api.openai.com` captures send
///   that key on their tool-call chunks. They have no text content delta.
///   The LiteLLM captures omit it. The null is exactly the shape
///   [`OpenAiChat::encodes_stop_reason`]'s marker must not match.
/// - `crates/paigasus-helikon-providers-litellm/tests/fixtures/tool_call_stream_fragmented_name.txt`
///   — CAPTURED from LiteLLM 1.98.0 over a hand-written fake upstream
///   (SMA-547, PR #204). Only the LiteLLM serialization is captured; the ids,
///   the name split and the argument split are authored input. It holds a
///   name split across two deltas that BOTH arrive after the `id`. Per the
///   design spec's §6 provenance note, this is the capture
///   `FragmentedToolName`'s shape must be drawn from — the note requires the
///   committed **shape**, not byte-identical values; see
///   "`FragmentedToolName` deliberately never completes" below for exactly
///   what this module substitutes (the "id resolves late" variant has no
///   capture anywhere in the repo and is not built here).
///
/// `chat_content_filter.txt` and `chat_text_usage_trailing_empty_choices.txt`
/// (both HAND-AUTHORED) were read but contribute no shape this module needs:
/// this subject serves only `Stop` and `ToolCalls` finish reasons, and the
/// empty-`choices` usage variant is a second encoding of the same
/// trailing-usage envelope already covered by `chat_text_usage_trailing.txt`.
///
/// # `FragmentedToolName` deliberately never completes
///
/// The task brief's scenario table describes `FragmentedToolName` as ending
/// with `finish_reason: "tool_calls"` → `usage` → `[DONE]`, mirroring the
/// litellm capture's full trace. That shape was tried first and reverted: the
/// design spec's §6 table asserts only **7, 1** for this scenario (`S6`), not
/// 3/4, and `Scenario::expects_stop_reason` (`src/lib.rs`) excludes
/// `FragmentedToolName` from the set of scenarios that may observe a stop
/// reason. Completing the stream — which the real translator does, buffering
/// `finish_reason` and flushing it as a genuine `Finish` at end-of-stream —
/// makes `encodes_stop_reason` measure `true` against an `expects_stop_reason`
/// of `false`, failing on `StopReasonDeclarationMismatch` before the stream is
/// even drained. So this subject's `FragmentedToolName` script draws its
/// event sequence and key structure from that capture's first three frames —
/// not a byte-identical copy: `id`/`created`/`model` are this module's fixed
/// constants (`RESPONSE_ID`/`MODEL_ID`) rather than the capture's literal
/// values, `TOOL_CALL_ID` stands in for the capture's literal tool-call id,
/// and the first frame omits the capture's `"role":"assistant"` key
/// (`ChatTranslator` does not read it) — see the `FragmentedToolName` match
/// arm in `script`, below, for the exact substitutions. The body ends
/// cleanly right after those three frames — no `finish_reason`, no `usage`,
/// no `[DONE]`. Assertion 7 (exactly one name-bearing delta per `call_id`) is
/// fully exercised by that prefix alone; nothing here shortens what the
/// scenario tests, only when its script stops.
///
/// # SMA-566's alias regression coverage lives in the crate's own unit tests
///
/// The hand-built tool-call frames carry `"index":0` and one `id`. The
/// parallel capture uses index 0 and index 1, and each index has its own
/// `id`. No script gives one `id` to two indexes, so the two-index-one-id
/// shape that `ChatTranslator::canonicalize` exists to merge never arises
/// from these bytes, and assertion 7 passes here without exercising it. Under
/// this suite's fixture-provenance rule the shape has no capture anywhere in
/// the repo and must not be invented, so it is not registered as a scenario —
/// exactly as `litellm` records for its own `canonicalize`.
///
/// Read this subject's `conforms` test as confirming the translator behaves
/// correctly on the wire shapes this module scripts from the sources above,
/// **not** as a standing regression guard for the alias fix. That guard is
/// `two_indexes_with_one_id_merge_into_a_single_call` and its eleven siblings
/// in `crates/paigasus-helikon-providers-openai/src/backend/chat.rs`. If a
/// future capture ever shows a backend reusing one `id` across two indexes,
/// that would be the fixture to add here; none currently committed does.
mod openai_chat {
    use super::*;
    use paigasus_helikon_providers_openai::OpenAiModel;

    /// `id` on every hand-built chunk. Not claimed to match any real OpenAI id
    /// format — nothing under test inspects it — fixed purely so failure
    /// output is stable and greppable.
    const RESPONSE_ID: &str = "chatcmpl-conformance";

    /// `model` on every hand-built chunk, and the model id `build_model_against`
    /// requests. Matches the identifier the task brief specifies.
    const MODEL_ID: &str = "gpt-4o-mini";

    /// The tool name of every tool script except the zero-argument capture.
    const TOOL_NAME: &str = "get_weather";

    /// `id` for the tool call in the `FragmentedToolName` frames. Fixed for
    /// the same reason as [`RESPONSE_ID`].
    const TOOL_CALL_ID: &str = "call_conformance_0";

    /// The substring that appears in a Chat Completions chunk if and only if
    /// that chunk carries a *populated* `finish_reason`.
    ///
    /// The obvious marker — `finish_reason` alone — is wrong for this
    /// subject: [`text_delta`] sends `"finish_reason":null` on every content
    /// delta (no recorded capture does; see its doc), so a bare substring
    /// scan would report a stop reason for scripts that encode none. Scanning
    /// for the opening quote of a *string* value excludes the null case:
    /// `null` has no quote after the colon, `"stop"`/`"tool_calls"` do.
    /// `scan_finds_only_a_populated_finish_reason` is the guard that keeps
    /// this true as helpers are added or edited.
    const FINISH_REASON_MARKER: &[u8] = b"\"finish_reason\":\"";

    /// One SSE frame: `data: {payload}\n\n`. `serde_json::Value`'s `Display`
    /// impl serialises compactly (no extra whitespace), which is what keeps
    /// [`FINISH_REASON_MARKER`] a literal substring of the bytes on the wire.
    fn frame(payload: serde_json::Value) -> Vec<u8> {
        format!("data: {payload}\n\n").into_bytes()
    }

    /// One text delta.
    ///
    /// Envelope shape (`id`/`object`/`created`/`model`/`choices[].index`/
    /// `choices[].delta.content`) matches the content-delta chunks in
    /// `chat_text_usage_trailing.txt`. The explicit `"finish_reason":null`
    /// comes from `tests/chat_wire.rs`'s `happy_path_text_completion` body,
    /// which is HAND-AUTHORED. The recorded `api.openai.com` captures send
    /// this key on their tool-call chunks. They have no text content delta.
    /// `chat_text_usage_trailing.txt` and the LiteLLM captures omit it.
    /// The null stays on purpose. It is the frame
    /// `scan_finds_only_a_populated_finish_reason` uses to prove the marker
    /// does not fire on a null value.
    ///
    /// Changed from the capture: the first delta drops `"role":"assistant"`.
    fn text_delta(text: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{
                "index": 0,
                "delta": { "content": text },
                "finish_reason": null
            }]
        }))
    }

    /// The chunk carrying a populated `finish_reason`. Matches
    /// `chat_text_usage_trailing.txt`'s finish chunk
    /// (`"delta":{},"finish_reason":"stop"`).
    ///
    /// `ChatTranslator` buffers this and does **not** emit `Finish` inline —
    /// it is released only by `finish()` at end-of-stream
    /// (`backend/chat.rs`'s `consume`/`finish` doc comments) — which is the
    /// whole reason `CleanStop` must place [`usage_chunk`] *after* this one:
    /// that ordering is the exact shape SMA-522 got wrong.
    fn finish_chunk(reason: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{ "index": 0, "delta": {}, "finish_reason": reason }]
        }))
    }

    /// The trailing usage-only chunk. Matches `chat_text_usage_trailing.txt`'s
    /// usage chunk's shape: an empty `delta`, no `finish_reason` key at all,
    /// and a top-level `usage` object.
    ///
    /// Changed from the capture: drops `completion_tokens_details`.
    fn usage_chunk() -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{ "index": 0, "delta": {} }],
            "usage": { "prompt_tokens": 8, "completion_tokens": 6, "total_tokens": 14 }
        }))
    }

    /// The stream terminator every committed fixture ends with.
    /// `async-openai`'s `create_stream` consumes `[DONE]` internally and ends
    /// iteration on it (`backend/chat.rs`'s `invoke` doc comment), so it never
    /// reaches the translator as an event — it only has to be present for a
    /// script to be the stream it claims to be.
    fn done() -> Vec<u8> {
        b"data: [DONE]\n\n".to_vec()
    }

    /// `id` plus a name fragment, empty `arguments`. Matches
    /// `tool_call_stream_fragmented_name.txt`'s first tool-call line
    /// (`"id":"call_abc","function":{"arguments":"","name":"get_"}`).
    fn tool_call_start(id: &str, name_frag: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": id,
                        "type": "function",
                        "function": { "name": name_frag, "arguments": "" }
                    }]
                }
            }]
        }))
    }

    /// A later name fragment, no `id` key. Matches
    /// `tool_call_stream_fragmented_name.txt`'s second tool-call line
    /// (`"function":{"arguments":"","name":"weather"}`, no `id`) — the shape
    /// that proves both fragments arrive AFTER the id, the SMA-547 defect
    /// this capture exists to demonstrate.
    fn tool_call_name_fragment(name_frag: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "type": "function",
                        "function": { "name": name_frag, "arguments": "" }
                    }]
                }
            }]
        }))
    }

    /// An args-only continuation: no `id`, no `name` key at all. Matches
    /// `tool_call_stream_fragmented_name.txt`'s third tool-call line.
    fn tool_call_args(args_frag: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "type": "function",
                        "function": { "arguments": args_frag }
                    }]
                }
            }]
        }))
    }

    /// The five `data:` values of `fixtures/openai_chat/zero_arg_tool_call.raw`,
    /// byte for byte, in file order. The last is `[DONE]`. See the
    /// `ZeroArgToolCallCleanStop` arm of [`script`] for the provenance.
    const ZERO_ARG_CHUNKS: [&str; 5] = [
        r##"{"id":"chatcmpl-EnraJW4db12yTP2Ifkbz1kycatHzr","object":"chat.completion.chunk","created":1795552759,"model":"gpt-5-mini-2025-08-07","service_tier":"default","system_fingerprint":null,"choices":[{"index":0,"delta":{"role":"assistant","content":null,"tool_calls":[{"index":0,"id":"call_XHHS5dpxrpSbtNSmMIlKra2i","type":"function","function":{"name":"get_current_time","arguments":""}}],"refusal":null},"finish_reason":null}],"usage":null,"obfuscation":"ljR0UWZNjpG"}"##,
        r##"{"id":"chatcmpl-EnraJW4db12yTP2Ifkbz1kycatHzr","object":"chat.completion.chunk","created":1795552759,"model":"gpt-5-mini-2025-08-07","service_tier":"default","system_fingerprint":null,"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{}"}}]},"finish_reason":null}],"usage":null,"obfuscation":"e4rivpQ9NuI"}"##,
        r##"{"id":"chatcmpl-EnraJW4db12yTP2Ifkbz1kycatHzr","object":"chat.completion.chunk","created":1795552759,"model":"gpt-5-mini-2025-08-07","service_tier":"default","system_fingerprint":null,"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":null,"obfuscation":"2HaYtdPdrxy"}"##,
        r##"{"id":"chatcmpl-EnraJW4db12yTP2Ifkbz1kycatHzr","object":"chat.completion.chunk","created":1795552759,"model":"gpt-5-mini-2025-08-07","service_tier":"default","system_fingerprint":null,"choices":[],"usage":{"prompt_tokens":128,"completion_tokens":148,"total_tokens":276,"prompt_tokens_details":{"cached_tokens":0,"audio_tokens":0},"completion_tokens_details":{"reasoning_tokens":128,"audio_tokens":0,"accepted_prediction_tokens":0,"rejected_prediction_tokens":0}},"obfuscation":"T"}"##,
        r##"[DONE]"##,
    ];

    /// The one call of [`ZERO_ARG_CHUNKS`]: the tool name and the literal `{}`
    /// that the API streams as its arguments.
    const ZERO_ARG_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: "get_current_time",
        args: "{}",
    }];

    /// The whole capture file, to check the script against.
    const ZERO_ARG_RAW: &[u8] = include_bytes!("../fixtures/openai_chat/zero_arg_tool_call.raw");

    /// One captured SSE frame: `data: {payload}\n\n`.
    fn captured_frame(payload: &str) -> Vec<u8> {
        format!("data: {payload}\n\n").into_bytes()
    }

    /// The capture of one tool call, which `ToolCallCleanStop` serves.
    const SINGLE_RAW: &[u8] = include_bytes!("../fixtures/openai_chat/single_tool_call.raw");

    /// The one call of [`SINGLE_RAW`]. The arguments have no space after the
    /// colon.
    const SINGLE_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: TOOL_NAME,
        args: "{\"city\":\"Berlin\"}",
    }];

    /// The capture of two tool calls, which `ParallelToolCallCleanStop`
    /// serves.
    const PARALLEL_RAW: &[u8] = include_bytes!("../fixtures/openai_chat/parallel_tool_calls.raw");

    /// The two calls of [`PARALLEL_RAW`], in wire order.
    const PARALLEL_CALLS: &[ExpectedCall] = &[
        ExpectedCall {
            name: TOOL_NAME,
            args: "{\"city\": \"Berlin\"}",
        },
        ExpectedCall {
            name: TOOL_NAME,
            args: "{\"city\": \"Paris\"}",
        },
    ];

    /// The scripted response for one scenario.
    ///
    /// Returns `None` for `ThinkingToolCallCleanStop`, `CancelOnItem` and
    /// `ReasoningCleanStop`, which this subject declines.
    fn script(scenario: Scenario) -> Option<Script> {
        // The two-delta opening every text scenario shares. The content is
        // arbitrary (as in `bedrock::opening`); the envelope is what is
        // grounded — see `text_delta`.
        let opening = || vec![text_delta("Hel"), text_delta("lo")];
        // The opening plus a populated finish_reason chunk.
        let through_stop = || {
            let mut chunks = opening();
            chunks.push(finish_chunk("stop"));
            chunks
        };

        // Through the stop reason, then usage: all data chunks, no `[DONE]`.
        let through_usage = || {
            let mut chunks = through_stop();
            chunks.push(usage_chunk());
            chunks
        };

        // The full stream: through the stop reason, then usage, then [DONE].
        let clean_stop = || {
            let mut chunks = through_usage();
            chunks.push(done());
            chunks
        };

        let (chunks, gate_after, ending) = match scenario {
            // Not served: see the reason in `stream`.
            Scenario::CancelOnItem => return None,
            // Full stream: deltas, stop reason, then usage AFTER it, then
            // [DONE] and a clean end of body. Usage-after-finish_reason is
            // the order the SMA-522 LiteLLM proxy capture shows
            // (`chat_text_usage_trailing.txt`) and the exact shape SMA-522
            // got wrong — see the module doc.
            Scenario::CleanStop => (clean_stop(), None, Ending::Clean),
            // The same bytes as `CleanStop`: the terminal event is `data:
            // [DONE]`. Then the body is aborted. A TCP reset or a proxy can
            // cut the body after the last event. The turn is complete, so the
            // driver must not send the transport error. This subject passes
            // for a plain reason: `async-openai`'s `create_stream` consumes
            // `[DONE]` and ends iteration (`backend/chat.rs`), so the driver
            // never reads the cut. This depends on the one-poll abort
            // deferral in `script_frames`.
            Scenario::ErrorAfterTerminalEvent => (clean_stop(), None, Ending::Abort),
            // The `CleanStop` chunks without `[DONE]`, and then the body is
            // aborted. The stop reason and the usage came, so the turn is
            // complete (SMA-898). The guard test checks these bytes.
            Scenario::ErrorBeforeEndSentinel => (through_usage(), None, Ending::Abort),
            // The stop reason is observed, then the body simply ends — no
            // usage, no [DONE] — so the translator's buffered stop reason has
            // to be flushed by the EOF path (`ChatTranslator::finish`).
            Scenario::TruncatedAfterStopReason => (through_stop(), None, Ending::Clean),
            // The body ends cleanly mid-generation: no finish_reason chunk
            // ever arrives, so no stop reason is ever observed.
            Scenario::TruncatedMidGeneration => (opening(), None, Ending::Clean),
            // Same prefix, but the connection is torn down without a
            // terminating chunk, so the client observes a transport error.
            Scenario::ErrorMidGeneration => (opening(), None, Ending::Abort),
            // The stop reason is buffered and *then* the body is aborted, so
            // the error path must not flush it as a Finish.
            Scenario::ErrorAfterStopReason => (through_stop(), None, Ending::Abort),
            // One content delta goes out, then the server parks holding the
            // second back (`gate_after: Some(1)` pauses *before* sending the
            // chunk at index 1, per `server.rs`'s `feed` loop) — no
            // finish_reason chunk anywhere in this script, so no stop reason
            // exists even after the gate releases.
            Scenario::CancelMidGeneration => {
                let chunks = opening();
                (chunks, Some(1), Ending::Clean)
            }
            // The stop reason AND the usage chunk after it are both observed
            // before the gate. `usage` is the harness's required edge here:
            // `ChatTranslator` buffers `finish_reason` silently
            // (`backend/chat.rs`'s `consume` doc comment), so the stop-reason
            // chunk itself is not an observable event — usage is the first
            // thing the client sees after it, and the floor in
            // `assert_conforms` requires at least one `Usage` for this exact
            // reason (see its `CancelAfterStopReason` comment).
            Scenario::CancelAfterStopReason => {
                let mut chunks = through_stop();
                chunks.push(usage_chunk());
                let gate_after = chunks.len();
                (chunks, Some(gate_after), Ending::Clean)
            }
            // The committed capture's event sequence and key structure for
            // its first three frames, not a byte-identical copy: `id`/
            // `created`/`model` are this module's fixed constants
            // (`RESPONSE_ID`/`MODEL_ID`) rather than the capture's
            // `"chatcmpl-fake"`/`1786999074`/`"shape-fragment"` values,
            // `TOOL_CALL_ID` stands in for the capture's literal
            // `"call_abc"`, and [`tool_call_start`]'s frame omits the
            // capture's `"role":"assistant"` key — `ChatTranslator` does not
            // read it, the same reason every other omitted-but-unread field
            // in this module is dropped. See the module doc's
            // "FragmentedToolName deliberately never completes" section for
            // why the body ends right here rather than continuing on to the
            // capture's finish_reason/usage/[DONE] tail.
            Scenario::FragmentedToolName => {
                let chunks = vec![
                    tool_call_start(TOOL_CALL_ID, "get_"),
                    tool_call_name_fragment("weather"),
                    tool_call_args("{\"city\":\"Berlin\"}"),
                ];
                (chunks, None, Ending::Clean)
            }
            // `fixtures/openai_chat/single_tool_call.raw`, CAPTURED. See
            // `single_tool_call_script_is_the_capture` for the provenance.
            Scenario::ToolCallCleanStop => (captured_frames(SINGLE_RAW), None, Ending::Clean),
            // Declined — see the reason in `stream`.
            Scenario::ThinkingToolCallCleanStop | Scenario::ReasoningCleanStop => return None,
            // `fixtures/openai_chat/parallel_tool_calls.raw`, CAPTURED. See
            // `parallel_script_is_the_capture` for the provenance.
            Scenario::ParallelToolCallCleanStop => {
                (captured_frames(PARALLEL_RAW), None, Ending::Clean)
            }
            // `fixtures/openai_chat/zero_arg_tool_call.raw`, CAPTURED against
            // the real OpenAI Chat Completions API (`gpt-5-mini`, wire model
            // `gpt-5-mini-2025-08-07`, 2026-11-24 20:39:21 UTC) with one
            // zero-argument tool and a forced `tool_choice` (request:
            // `fixtures/openai_chat/zero_arg_tool_call.request.json`). The API
            // streams the arguments as `""` and then as the literal `{}`.
            // Five frames: the tool-call start, the `{}` delta, the finish
            // chunk, the usage chunk and `[DONE]`.
            //
            // Edits made here: none to any payload. The script sends the five
            // `data:` values byte for byte ([`ZERO_ARG_CHUNKS`]). Each one
            // becomes one `data:` frame that ends with a blank line.
            Scenario::ZeroArgToolCallCleanStop => {
                let chunks = ZERO_ARG_CHUNKS.iter().map(|p| captured_frame(p)).collect();
                (chunks, None, Ending::Clean)
            }
        };

        Some(Script {
            content_type: "text/event-stream",
            chunks,
            gate_after,
            ending,
        })
    }

    /// The request driven through `Model::invoke`.
    ///
    /// Each tool scenario offers its tool, so that the exchange is coherent:
    /// a response with `tool_calls` for a request that offered no tools would
    /// not be a coherent exchange. The two SMA-859 captures use the tool and
    /// the user message of their own requests. `ZeroArgToolCallCleanStop`
    /// uses the tool and the forced tool choice of its capture.
    fn request(scenario: Scenario) -> ModelRequest {
        let message = match scenario {
            Scenario::ParallelToolCallCleanStop => {
                "Get the weather in Berlin and the weather in Paris. Call the tool for both \
                 cities in one turn."
            }
            _ => "What is the weather in Berlin?",
        };
        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text {
                text: message.into(),
            }],
        }];
        let weather_tool = |description: &str| {
            ToolDef::new(
                TOOL_NAME,
                description,
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )
        };
        if matches!(
            scenario,
            Scenario::ToolCallCleanStop | Scenario::ParallelToolCallCleanStop
        ) {
            req.tools = vec![weather_tool("Get the current weather for a city.")];
        }
        if scenario == Scenario::FragmentedToolName {
            req.tools = vec![weather_tool("Look up the current weather for a city.")];
        }
        if scenario == Scenario::ZeroArgToolCallCleanStop {
            // The tool and the forced choice of the capture.
            req.tools = vec![ToolDef::new(
                "get_current_time",
                "Return the current server time. Takes no arguments.",
                json!({ "type": "object", "properties": {} }),
            )];
            req.model_settings.tool_choice = Some(ToolChoice::Tool {
                name: "get_current_time".into(),
            });
        }
        req
    }

    /// Build a real `OpenAiModel` (Chat Completions backend) pointed at a
    /// local plain-HTTP endpoint.
    fn build_model_against(base_url: &str) -> OpenAiModel {
        OpenAiModel::chat(MODEL_ID)
            .api_key("sk-conformance-test")
            .base_url(base_url)
            .build()
            .expect("openai/chat model should build with an explicit api key and base url")
    }

    /// See the module-level docs on this file for the fixture provenance
    /// rules this subject follows.
    struct OpenAiChat;

    #[async_trait::async_trait]
    impl StreamUnderTest for OpenAiChat {
        fn name(&self) -> &'static str {
            "openai/chat"
        }

        fn encodes_stop_reason(&self, scenario: Scenario) -> bool {
            // MEASURED from the bytes about to be served — deliberately not
            // `scenario.expects_stop_reason()`. See the crate's `declines`
            // module doc and `bedrock::encodes_stop_reason` for why that
            // restatement would make the harness's cross-check dead code.
            script(scenario)
                .map(|script| {
                    script
                        .chunks
                        .iter()
                        .any(|chunk| contains(chunk, FINISH_REASON_MARKER))
                })
                .unwrap_or(false)
        }

        fn fixture_tool_name(&self) -> &'static str {
            TOOL_NAME
        }

        fn fixture_finish_reason(&self, scenario: Scenario) -> Option<FinishReason> {
            // Exhaustive on purpose, with no `_` arm — see
            // `bedrock::fixture_finish_reason` for why.
            match scenario {
                // Not served: see the reason in `stream`.
                Scenario::CancelOnItem => None,
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::ErrorAfterTerminalEvent
                | Scenario::ErrorBeforeEndSentinel => Some(FinishReason::Stop),
                Scenario::ToolCallCleanStop
                | Scenario::ParallelToolCallCleanStop
                | Scenario::ZeroArgToolCallCleanStop => Some(FinishReason::ToolCalls),
                // Truncated, errored and cancelled streams must withhold
                // `Finish` entirely, and so — per the module doc's
                // "FragmentedToolName deliberately never completes" section —
                // must this subject's `FragmentedToolName` script, which ends
                // before any finish_reason chunk arrives.
                Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason
                | Scenario::FragmentedToolName
                | Scenario::ThinkingToolCallCleanStop
                | Scenario::ReasoningCleanStop => None,
            }
        }

        fn fixture_channel_order(&self, _scenario: Scenario) -> Option<&'static [Channel]> {
            // This subject serves no scenario whose channel order the harness
            // checks, so it makes no claim.
            None
        }

        fn fixture_calls(&self, scenario: Scenario) -> &'static [ExpectedCall] {
            match scenario {
                // The calls of the captures.
                Scenario::ToolCallCleanStop => SINGLE_CALLS,
                Scenario::ParallelToolCallCleanStop => PARALLEL_CALLS,
                Scenario::ZeroArgToolCallCleanStop => ZERO_ARG_CALLS,
                _ => &[],
            }
        }

        fn cancel_trigger(&self) -> Option<CancelTrigger> {
            // The subject does not serve `CancelOnItem`.
            None
        }

        async fn stream(&self, scenario: Scenario, cancel: CancellationToken) -> Outcome {
            // The API sends one delta field per chunk and usage in its own
            // chunk, so no chunk from the OpenAI API gives two items (SMA-958 design, "The probes").
            if scenario == Scenario::CancelOnItem {
                return Outcome::Declined(
                    "the API sends one delta field per chunk and usage in its own chunk",
                );
            }
            // Chat Completions has no field that carries reasoning text.
            if matches!(
                scenario,
                Scenario::ThinkingToolCallCleanStop | Scenario::ReasoningCleanStop
            ) {
                return Outcome::Declined("the Chat Completions wire carries no reasoning text");
            }

            let script =
                script(scenario).expect("a scenario this subject serves must have a script");
            let mut server = PacedServer::start(script).await;
            let gate = server.take_gate();
            let model = build_model_against(&server.base_url());

            let stream = model
                .invoke(request(scenario), cancel)
                .await
                .expect("openai/chat invoke should reach the local paced server");

            Outcome::Served { stream, gate }
        }
    }

    /// Whether `haystack` contains `needle` as a contiguous byte run.
    /// Duplicated per subject module by design — see `bedrock::contains`.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// The soundness claim behind [`OpenAiChat::encodes_stop_reason`]'s
    /// substring scan: [`FINISH_REASON_MARKER`] occurs in the finish_reason
    /// chunk and in no other hand-built frame — in particular, not in an
    /// ordinary content delta, which is the explicit-null pitfall the task
    /// brief calls out (`"finish_reason":null` contains `finish_reason` but not
    /// the marker). `single_tool_call_script_is_the_capture` and
    /// `parallel_script_is_the_capture` check that their captured bodies have
    /// exactly one such frame each.
    #[test]
    fn scan_finds_only_a_populated_finish_reason() {
        assert!(
            contains(&finish_chunk("stop"), FINISH_REASON_MARKER),
            "the finish_reason chunk must carry the marker, or the scan measures nothing"
        );

        for (name, frame) in [
            ("content delta (finish_reason: null)", text_delta("Hel")),
            ("usage chunk", usage_chunk()),
            ("[DONE]", done()),
            ("tool_call start", tool_call_start(TOOL_CALL_ID, "get_")),
            (
                "tool_call name fragment",
                tool_call_name_fragment("weather"),
            ),
            ("tool_call args", tool_call_args("{\"city\":\"Berlin\"}")),
            ("zero-arg tool chunk", captured_frame(ZERO_ARG_CHUNKS[1])),
        ] {
            assert!(
                !contains(&frame, FINISH_REASON_MARKER),
                "{name} contains the populated-finish_reason marker, so the scan would report a \
                 stop reason for scripts that encode none. In particular, an ordinary content \
                 delta carries \"finish_reason\":null, and the marker must not match that null \
                 value."
            );
        }
    }

    /// The script is the capture, byte for byte.
    ///
    /// Provenance: CAPTURED against `https://api.openai.com/v1/chat/completions`
    /// with `gpt-5-mini` (wire model `gpt-5-mini-2025-08-07`) on 2026-11-24
    /// at 20:39:21 UTC. The request is
    /// `fixtures/openai_chat/zero_arg_tool_call.request.json`. The file is
    /// 1618 bytes. Its SHA-256 is
    /// `5c5e74ac372aa0f954e89801c0addb62592a1ae02ad3c36b427b4d24f56d8cf2`.
    /// Finding: the API streams the arguments as the delta `""` and then as
    /// the delta `"{}"`.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn zero_arg_script_is_the_capture_byte_for_byte() {
        let script = script(Scenario::ZeroArgToolCallCleanStop).expect("served");
        assert_eq!(script.chunks.len(), 5);
        assert_eq!(script.chunks.concat(), ZERO_ARG_RAW);
    }

    /// The script is the capture: the frames of the file.
    ///
    /// Provenance: CAPTURED from the OpenAI Chat Completions API at
    /// `https://api.openai.com/v1/chat/completions`. The wire model is
    /// `gpt-5.4-mini-2026-03-17`. The capture ran on 2026-12-28 at 19:55:07
    /// UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/openai_chat/single_tool_call.request.json`.
    /// The file is `fixtures/openai_chat/single_tool_call.raw`. It is 2998
    /// bytes. Its SHA-256 is
    /// `31c44c322db37344c92b82508f59df535cd873b6a20681393cd064efd5e98283`.
    /// No test checks the SHA-256. The file has no header, as in the SMA-860
    /// `.raw` convention (see `.gitattributes`).
    ///
    /// Finding: the stream has one `get_weather` call, at tool-call index 0.
    /// The role and the call start, with `arguments` `""`, share one chunk.
    /// Five argument fragments follow. The joined arguments have no space
    /// after the colon.
    ///
    /// The script reads the file, so the comparison of the joined chunks with
    /// the file cannot fail today. It protects against a later change of the
    /// script source.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn single_tool_call_script_is_the_capture() {
        assert_eq!(SINGLE_RAW.len(), 2998);
        let script = script(Scenario::ToolCallCleanStop).expect("served");
        assert_eq!(script.ending, Ending::Clean);
        assert_eq!(script.gate_after, None);
        assert_eq!(script.chunks.len(), 9);
        assert_eq!(script.chunks.concat(), SINGLE_RAW);
        assert_eq!(script.chunks.last(), Some(&done()));
        let stops = script
            .chunks
            .iter()
            .filter(|c| contains(c, FINISH_REASON_MARKER))
            .count();
        assert_eq!(stops, 1);
    }

    /// The script is the capture: the frames of the file.
    ///
    /// Provenance: CAPTURED from the OpenAI Chat Completions API at
    /// `https://api.openai.com/v1/chat/completions`. The wire model is
    /// `gpt-5.4-mini-2026-03-17`. The capture ran on 2026-12-28 at 19:55:08
    /// UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/openai_chat/parallel_tool_calls.request.json`.
    /// The file is `fixtures/openai_chat/parallel_tool_calls.raw`. It is 4723
    /// bytes. Its SHA-256 is
    /// `3695fb64579712be8f5c9a58d095b2fc59d80cd81b0a472ea773bebdf3fde847`.
    /// No test checks the SHA-256. The file has no header, as in the SMA-860
    /// `.raw` convention (see `.gitattributes`).
    ///
    /// Finding: the stream has two `get_weather` calls, at tool-call index 0
    /// and 1. The role comes in its own chunk. Each call is a start with
    /// `arguments` `""` and then four argument fragments. The first call is
    /// complete before the second call starts.
    ///
    /// The script reads the file, so the comparison of the joined chunks with
    /// the file cannot fail today. It protects against a later change of the
    /// script source.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn parallel_script_is_the_capture() {
        assert_eq!(PARALLEL_RAW.len(), 4723);
        let script = script(Scenario::ParallelToolCallCleanStop).expect("served");
        assert_eq!(script.ending, Ending::Clean);
        assert_eq!(script.gate_after, None);
        assert_eq!(script.chunks.len(), 14);
        assert_eq!(script.chunks.concat(), PARALLEL_RAW);
        assert_eq!(script.chunks.last(), Some(&done()));
        let stops = script
            .chunks
            .iter()
            .filter(|c| contains(c, FINISH_REASON_MARKER))
            .count();
        assert_eq!(stops, 1);

        // This is the index of the tool call, not `choices[0].index`.
        let indexes: Vec<u64> = script
            .chunks
            .iter()
            .filter_map(|chunk| captured_json(chunk))
            .filter_map(|value| value["choices"][0]["delta"]["tool_calls"][0]["index"].as_u64())
            .collect();
        assert_calls_in_sequence(&indexes);
    }

    /// `ErrorAfterTerminalEvent` sends the `CleanStop` bytes and then aborts.
    /// With `Ending::Clean` the scenario would pass without a cut.
    #[test]
    fn error_after_terminal_event_script_cuts_after_the_turn() {
        let cut = script(Scenario::ErrorAfterTerminalEvent).expect("served");
        assert_eq!(cut.ending, Ending::Abort);
        assert_eq!(cut.gate_after, None);
        assert_eq!(cut.chunks, script(Scenario::CleanStop).unwrap().chunks);
    }

    /// `ErrorBeforeEndSentinel` sends the `CleanStop` chunks without `[DONE]`
    /// and then aborts. A clean end and a cut give the same events, so only
    /// this test proves that the script cuts the body.
    #[test]
    fn error_before_end_sentinel_script_cuts_before_done() {
        let cut = script(Scenario::ErrorBeforeEndSentinel).expect("served");
        assert_eq!(cut.ending, Ending::Abort);
        assert_eq!(cut.gate_after, None);
        let mut chunks = cut.chunks;
        chunks.push(done());
        assert_eq!(chunks, script(Scenario::CleanStop).unwrap().chunks);
    }

    #[tokio::test]
    async fn conforms() {
        assert_conforms(&OpenAiChat).await;
    }
}

/// The `Model::invoke` stream contract, checked against the LiteLLM proxy's
/// Chat Completions backend.
///
/// LiteLLM's wire shape is the OpenAI Chat Completions envelope
/// (`openai_chat` above is its closest sibling in this suite), but SMA-550
/// fixed a real correlation bug in this translator specifically:
/// `providers-litellm/src/stream.rs` used to key buffered tool-call fragments
/// by their *wire* key (`Index`/`Id`) rather than canonicalizing on the
/// resolved `call_id`, so one call could own two state entries and emit two
/// name-bearing deltas. Since the fix, every delta for one call is
/// re-keyed onto a single canonical `Key::Id(call_id)` slot
/// (`ChatTranslator::canonicalize`), which is what makes assertion 7 —
/// "exactly one name-carrying `ToolCallDelta` per `call_id`" — structural
/// for the translator in general. **It is not, however, probed by this
/// module's own fixtures** — see the section below on where that coverage
/// actually lives.
///
/// # Fixture provenance
///
/// Every envelope shape below is transcribed from a fixture committed in
/// `crates/paigasus-helikon-providers-litellm/tests/fixtures/`, cited on the
/// helper that builds it. The exceptions are the last two bullets. They name
/// captures that this test crate owns:
///
/// - `text_then_trailing_usage.txt` — CAPTURED with named reconstructed
///   parts, from LiteLLM 1.97.0 with a keyless `mock_response` (SMA-451,
///   PR #199). The second content delta is reconstructed, and the record does
///   not show the envelope values. Content deltas with no `finish_reason`
///   key at all (not even an explicit `null`), a chunk carrying a populated
///   `finish_reason`, a trailing usage-only chunk with no `finish_reason` key,
///   `[DONE]`.
/// - `tool_call_stream.txt` — CAPTURED from LiteLLM 1.98.0 over a
///   hand-written fake upstream (SMA-547, PR #204). Only the LiteLLM
///   serialization is captured; the ids and the splits are authored input.
///   The whole-tool-call envelope: `id` and the
///   complete function `name` arriving together with an empty-string
///   `arguments`, followed by two args-only continuations with no `name` key
///   at all (not even empty), then a `"tool_calls"` finish chunk and trailing
///   usage.
/// - `tool_call_stream_fragmented_name.txt` — CAPTURED from LiteLLM 1.98.0
///   over the same kind of hand-written fake upstream (SMA-547, PR #204);
///   the canonical fragmented-name shape, both fragments arriving
///   after the id (the first fragment arrives together with the id, the
///   second on a later delta once the id has already resolved). Per the
///   design spec's §6 provenance note the "id resolves late" variant has no
///   capture anywhere in the repo and is not built here — matching
///   `openai_chat`'s note on the same file.
/// - `truncated_no_finish.txt` — HAND-AUTHORED (SMA-451, PR #199). Grounds
///   the shape "content delta(s), then the body simply ends" with no
///   `finish_reason` chunk anywhere. No capture of this case is recorded.
/// - `tests/provider-stream-conformance/fixtures/litellm/zero_arg_tool_call.raw`
///   — CAPTURED (LiteLLM 1.98.0 proxy, 2026-11-24). `ZeroArgToolCallCleanStop`
///   sends all six `data:` values byte for byte ([`ZERO_ARG_CHUNKS`]). The
///   request and the proxy config sit next to it.
/// - `tests/provider-stream-conformance/fixtures/litellm/reasoning_parallel_tools.raw`
///   — CAPTURED (LiteLLM 1.98.0 proxy over Ollama 0.40.24, 2026-12-18).
///   `ReasoningCleanStop`, `ParallelToolCallCleanStop` and `CancelOnItem` send
///   all 137 frames byte for byte ([`REASONING_PARALLEL_RAW`]). The capture has
///   133 reasoning chunks and then one chunk with two tool calls. It has no
///   text, so this subject covers no text run after reasoning. The request and
///   the proxy config sit next to it.
///
/// `unknown_finish_reason.txt` (HAND-AUTHORED) was read but contributes no
/// shape this module needs: this subject serves only `Stop` and `ToolCalls`
/// finish reasons, and the `"some_future_reason"` value it carries is a
/// second encoding of the already-covered populated-`finish_reason`
/// envelope. `unparseable_frame.txt` (HAND-AUTHORED) is not cited here.
///
/// [`FINISH_REASON_MARKER`]'s guard test needs one more shape that no
/// committed *litellm-crate* fixture happens to carry: a content delta with
/// an **explicit** `"finish_reason":null`. That shape comes from the same
/// source as in `openai_chat`:
/// `crates/paigasus-helikon-providers-openai/tests/chat_wire.rs`'s
/// `happy_path_text_completion` body, which is HAND-AUTHORED. No recorded
/// capture sends that null on a content delta. This module's own
/// `text_delta` stays faithful to `text_then_trailing_usage.txt` (which omits
/// the key rather than nulling it), so that second shape is scripted only
/// inside the guard test, not served to the subject.
///
/// # `FragmentedToolName` draws its shape, not its literal values, from the
/// capture
///
/// Per `Scenario::expects_stop_reason` (`src/lib.rs`) and the design spec's
/// §6 table (`7, 1` only, no assertion 3), this scenario must not carry a
/// `finish_reason`. `tool_call_stream_fragmented_name.txt`'s capture
/// continues on to a `"tool_calls"` finish chunk and trailing usage, but this
/// subject's script stops right after the three tool-call deltas — see
/// `openai_chat`'s module doc for the full reasoning (same shape, same fix,
/// same file). As in every scenario that does not send a capture,
/// `id`/`created`/`model` are this module's fixed constants rather than the
/// capture's literal values, and `TOOL_CALL_ID` stands in for the capture's literal
/// tool-call id; unlike `openai_chat`'s version of this same scenario,
/// this module's `tool_call_start` keeps the capture's `"role":"assistant"`
/// key.
///
/// # `canonicalize`'s SMA-550 regression coverage lives in the crate's own
/// unit tests, not here
///
/// Both `tool_call_stream.txt` and `tool_call_stream_fragmented_name.txt`
/// carry an explicit `"index":0` on *every* tool-call delta. Because of
/// that, `handle_tool_call` (`stream.rs:373-448`) already resolves every
/// delta for one call to the same `call_id` via
/// `self.tool_calls.get(&Key::Index(0))` alone — the `Key::Index`/`Key::Id`
/// boundary that `ChatTranslator::canonicalize` exists to unify never arises
/// from these specific bytes. The same holds for `reasoning_parallel_tools.raw`:
/// each call comes whole in one chunk, with its `id` and its `index`.
///
/// Confirmed by mutation while registering this subject: temporarily
/// stubbing `canonicalize` into an identity function left `litellm::conforms`
/// green, while the same change failed **11 tests** in
/// `crates/paigasus-helikon-providers-litellm/src/stream.rs`'s own test
/// module — most directly
/// `stream::tests::dual_key_call_emits_at_most_one_name_mid_stream`, which
/// observes exactly the pre-SMA-550 shape (two name-carrying deltas for one
/// `call_id`) that none of this subject's tool scenarios can reproduce.
///
/// So: read this subject's `conforms` test as confirming the translator
/// behaves correctly on the wire shapes this module scripts from the sources
/// above, **not** as a standing regression guard for the `canonicalize` fix
/// itself — that guard is `dual_key_call_emits_at_most_one_name_mid_stream`
/// and its ten siblings, in the crate under test. If a future litellm
/// capture ever shows a backend whose `index`/`id` correlation key changes
/// mid-call, that would be the fixture to add here; none currently
/// committed does.
mod litellm {
    use super::*;
    use paigasus_helikon_providers_litellm::LiteLlmModel;

    /// `id` on every chunk that this module builds. Not claimed to match any real LiteLLM id
    /// format — nothing under test inspects it — fixed purely so failure
    /// output is stable and greppable.
    const RESPONSE_ID: &str = "chatcmpl-conformance";

    /// `model` on every chunk that this module builds, and the model alias `build_model_against`
    /// requests. Matches the alias the task brief specifies.
    const MODEL_ID: &str = "prod-fast";

    /// The tool name of every tool-call fixture except the zero-argument capture.
    const TOOL_NAME: &str = "get_weather";

    /// `id` for the single tool call in the chunks that this module builds. Fixed for the same
    /// reason as [`RESPONSE_ID`].
    const TOOL_CALL_ID: &str = "call_conformance_0";

    /// The substring that appears in a chunk if and only if it carries a
    /// *populated* `finish_reason`.
    ///
    /// The obvious marker — `finish_reason` alone — would be wrong even
    /// though this subject's own `text_delta` chunks omit the key entirely
    /// (see [`text_delta`]): the marker has to exclude an explicit
    /// `"finish_reason":null` structurally, not merely happen to avoid the
    /// one shape this module scripts. No recorded LiteLLM capture sends that
    /// null; the hand-authored `chat_wire.rs` body does, and the task brief
    /// names the shape. Scanning for the opening
    /// quote of a *string* value does that: `null` has no quote after the
    /// colon, `"stop"`/`"tool_calls"` do.
    /// `scan_finds_only_a_populated_finish_reason` is the guard that keeps
    /// this true, including against a literal `"finish_reason":null` chunk.
    const FINISH_REASON_MARKER: &[u8] = b"\"finish_reason\":\"";

    /// One SSE frame: `data: {payload}\n\n`. `serde_json::Value`'s `Display`
    /// impl serialises compactly (no extra whitespace), which is what keeps
    /// [`FINISH_REASON_MARKER`] a literal substring of the bytes on the wire.
    fn frame(payload: serde_json::Value) -> Vec<u8> {
        format!("data: {payload}\n\n").into_bytes()
    }

    /// One text delta. Matches `text_then_trailing_usage.txt`'s content
    /// chunks: no `finish_reason` key at all, not even `null`.
    ///
    /// Changed from the capture: the first delta drops `"role":"assistant"`.
    fn text_delta(text: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{
                "index": 0,
                "delta": { "content": text }
            }]
        }))
    }

    /// The chunk carrying a populated `finish_reason`. Matches
    /// `text_then_trailing_usage.txt`'s finish chunk
    /// (`"delta":{},"finish_reason":"stop"`).
    ///
    /// `ChatTranslator` buffers this and does **not** emit `Finish` inline —
    /// it is released only by `finish()` at end-of-stream (`stream.rs`'s
    /// module doc, invariant 1) — which is why `CleanStop` below must place
    /// [`usage_chunk`] *after* this one.
    fn finish_chunk(reason: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{ "index": 0, "delta": {}, "finish_reason": reason }]
        }))
    }

    /// The trailing usage-only chunk. Matches `text_then_trailing_usage.txt`'s
    /// usage chunk's shape: an empty `delta`, no `finish_reason` key at all,
    /// and a top-level `usage` object.
    ///
    /// Changed from the capture: drops `completion_tokens_details`.
    fn usage_chunk() -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{ "index": 0, "delta": {} }],
            "usage": { "prompt_tokens": 8, "completion_tokens": 6, "total_tokens": 14 }
        }))
    }

    /// The stream terminator every committed fixture ends with.
    fn done() -> Vec<u8> {
        b"data: [DONE]\n\n".to_vec()
    }

    /// `id` plus the whole function name, empty `arguments`. Matches
    /// `tool_call_stream.txt`'s first tool-call line
    /// (`"id":"call_abc","function":{"arguments":"","name":"get_weather"}`) —
    /// also the shape of `tool_call_stream_fragmented_name.txt`'s first line
    /// with a fragment instead of the whole name.
    fn tool_call_start(id: &str, name_frag: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "created": 1,
            "model": MODEL_ID,
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": id,
                        "function": { "arguments": "", "name": name_frag },
                        "type": "function",
                        "index": 0
                    }]
                }
            }]
        }))
    }

    /// A later name fragment, no `id` key, empty `arguments`. Matches
    /// `tool_call_stream_fragmented_name.txt`'s second tool-call line
    /// (`"function":{"arguments":"","name":"weather"}`, no `id`) — the shape
    /// that proves the second fragment arrives once the id has already
    /// resolved, the SMA-547 defect this capture exists to demonstrate.
    fn tool_call_name_fragment(name_frag: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "created": 1,
            "model": MODEL_ID,
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "function": { "arguments": "", "name": name_frag },
                        "type": "function",
                        "index": 0
                    }]
                }
            }]
        }))
    }

    /// An args-only continuation: no `id`, no `name` key at all. Matches
    /// `tool_call_stream.txt`'s and `tool_call_stream_fragmented_name.txt`'s
    /// argument-continuation lines.
    fn tool_call_args(args_frag: &str) -> Vec<u8> {
        frame(json!({
            "id": RESPONSE_ID,
            "created": 1,
            "model": MODEL_ID,
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "function": { "arguments": args_frag },
                        "type": "function",
                        "index": 0
                    }]
                }
            }]
        }))
    }

    /// The six `data:` values of `fixtures/litellm/zero_arg_tool_call.raw`,
    /// byte for byte, in file order. The last is `[DONE]`. See the
    /// `ZeroArgToolCallCleanStop` arm of [`script`] for the provenance.
    const ZERO_ARG_CHUNKS: [&str; 6] = [
        r##"{"id":"chatcmpl-8dcb0076-1d0c-4623-a467-a321ea324374","created":1795553946,"model":"zero-arg-anthropic","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"","role":"assistant","tool_calls":[{"id":"toolu_01Ph5aTG6RG9RAhP9Q6F3Hmg","function":{"arguments":"","name":"get_current_time"},"type":"function","index":0,"caller":{"type":"direct"}}]}}]}"##,
        r##"{"id":"chatcmpl-8dcb0076-1d0c-4623-a467-a321ea324374","created":1795553946,"model":"zero-arg-anthropic","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"","tool_calls":[{"function":{"arguments":""},"type":"function","index":0}]}}]}"##,
        r##"{"id":"chatcmpl-8dcb0076-1d0c-4623-a467-a321ea324374","created":1795553946,"model":"zero-arg-anthropic","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"","tool_calls":[{"function":{"arguments":"{}"},"type":"function","index":0}]}}]}"##,
        r##"{"id":"chatcmpl-8dcb0076-1d0c-4623-a467-a321ea324374","object":"chat.completion.chunk","created":1795553946,"model":"zero-arg-anthropic","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"##,
        r##"{"id":"chatcmpl-8dcb0076-1d0c-4623-a467-a321ea324374","created":1795553946,"model":"zero-arg-anthropic","object":"chat.completion.chunk","choices":[{"index":0,"delta":{}}],"usage":{"completion_tokens":11,"prompt_tokens":485,"total_tokens":496,"completion_tokens_details":{"reasoning_tokens":0,"text_tokens":11},"prompt_tokens_details":{"cached_tokens":0,"text_tokens":485,"cache_write_tokens":0,"cache_creation_tokens":0,"cache_creation_token_details":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0}},"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"inference_geo":"global"}}"##,
        r##"[DONE]"##,
    ];

    /// The one call of [`ZERO_ARG_CHUNKS`]: the tool name and the literal `{}`
    /// that the proxy streams as its arguments.
    const ZERO_ARG_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: "get_current_time",
        args: "{}",
    }];

    /// The whole capture file, to check the script against.
    const ZERO_ARG_RAW: &[u8] = include_bytes!("../fixtures/litellm/zero_arg_tool_call.raw");

    /// One captured SSE frame: `data: {payload}\n\n`.
    fn captured_frame(payload: &str) -> Vec<u8> {
        format!("data: {payload}\n\n").into_bytes()
    }

    /// The whole reasoning and parallel-calls capture, to serve and to check
    /// the script against. See `reasoning_parallel_script_is_the_capture` for
    /// the provenance.
    const REASONING_PARALLEL_RAW: &[u8] =
        include_bytes!("../fixtures/litellm/reasoning_parallel_tools.raw");

    /// The two calls of [`REASONING_PARALLEL_RAW`], in wire order. The model
    /// writes the arguments as `{"city": "Berlin"}`, with a space after the colon.
    const REASONING_PARALLEL_CALLS: &[ExpectedCall] = &[
        ExpectedCall {
            name: "get_weather",
            args: r#"{"city": "Berlin"}"#,
        },
        ExpectedCall {
            name: "get_weather",
            args: r#"{"city": "Paris"}"#,
        },
    ];

    /// The scripted response for one scenario.
    ///
    /// Returns `None` for `ThinkingToolCallCleanStop`, which this subject
    /// declines.
    fn script(scenario: Scenario) -> Option<Script> {
        // The two-delta opening every text scenario shares, matching
        // `text_then_trailing_usage.txt`'s two content chunks (the second
        // is a reconstructed part; see that file's header).
        let opening = || vec![text_delta("Hel"), text_delta("lo")];
        // The opening plus a populated finish_reason chunk.
        let through_stop = || {
            let mut chunks = opening();
            chunks.push(finish_chunk("stop"));
            chunks
        };

        // Through the stop reason, then usage: all data chunks, no `[DONE]`.
        let through_usage = || {
            let mut chunks = through_stop();
            chunks.push(usage_chunk());
            chunks
        };

        // The full stream: through the stop reason, then usage, then [DONE].
        let clean_stop = || {
            let mut chunks = through_usage();
            chunks.push(done());
            chunks
        };

        let (chunks, gate_after, ending) = match scenario {
            // The capture of `fixtures/litellm/reasoning_parallel_tools.raw`
            // (see `reasoning_parallel_script_is_the_capture`). The chunk at
            // index 133 gives both calls in one event. The gate holds back
            // every chunk after it, so the stop reason (chunk 134) is behind
            // the gate. `gate_after` is the literal 134, and a guard test finds
            // the chunk by its bytes.
            Scenario::CancelOnItem => (
                captured_frames(REASONING_PARALLEL_RAW),
                Some(134),
                Ending::Clean,
            ),
            // Full stream: deltas, stop reason, then usage AFTER it, then
            // [DONE] and a clean end of body — the order the
            // `text_then_trailing_usage.txt` capture shows (SMA-451 design,
            // Appendix B, probe P1).
            Scenario::CleanStop => (clean_stop(), None, Ending::Clean),
            // The same bytes as `CleanStop`: the terminal event is `data:
            // [DONE]`. Then the body is aborted. A TCP reset or a proxy can
            // cut the body after the last event. The turn is complete, so the
            // driver must not send the transport error. This subject passes
            // for a plain reason: the driver returns at `[DONE]`
            // (`litellm/src/model.rs`), so it never reads the cut. This
            // depends on the one-poll abort deferral in `script_frames`.
            Scenario::ErrorAfterTerminalEvent => (clean_stop(), None, Ending::Abort),
            // The `CleanStop` chunks without `[DONE]`, and then the body is
            // aborted. The stop reason and the usage came, so the turn is
            // complete (SMA-898). The guard test checks these bytes.
            Scenario::ErrorBeforeEndSentinel => (through_usage(), None, Ending::Abort),
            // The stop reason is observed, then the body simply ends — no
            // usage, no [DONE] — so the translator's buffered stop reason has
            // to be flushed by the EOF path (`ChatTranslator::finish`).
            Scenario::TruncatedAfterStopReason => (through_stop(), None, Ending::Clean),
            // The body ends cleanly mid-generation: no finish_reason chunk
            // ever arrives, so no stop reason is ever observed. Grounded in
            // `truncated_no_finish.txt`'s shape (content delta(s), then EOF).
            Scenario::TruncatedMidGeneration => (opening(), None, Ending::Clean),
            // Same prefix, but the connection is torn down without a
            // terminating chunk, so the client observes a transport error.
            Scenario::ErrorMidGeneration => (opening(), None, Ending::Abort),
            // The stop reason is buffered and *then* the body is aborted, so
            // the error path must not flush it as a Finish. This is the one
            // scenario byte-identical to ErrorMidGeneration's observable
            // events, which is exactly what `encodes_stop_reason` exists to
            // keep distinguishable — see its doc.
            Scenario::ErrorAfterStopReason => (through_stop(), None, Ending::Abort),
            // One content delta goes out, then the server parks holding the
            // second back (`gate_after: Some(1)` pauses *before* sending the
            // chunk at index 1, per `server.rs`'s `feed` loop) — no
            // finish_reason chunk anywhere in this script, so no stop reason
            // exists even after the gate releases.
            Scenario::CancelMidGeneration => {
                let chunks = opening();
                (chunks, Some(1), Ending::Clean)
            }
            // The stop reason AND the usage chunk after it are both observed
            // before the gate. `usage` is the harness's required edge here:
            // `ChatTranslator` buffers `finish_reason` silently, so the
            // stop-reason chunk itself is not an observable event — usage is
            // the first thing the client sees after it.
            Scenario::CancelAfterStopReason => {
                let mut chunks = through_stop();
                chunks.push(usage_chunk());
                let gate_after = chunks.len();
                (chunks, Some(gate_after), Ending::Clean)
            }
            // `tool_call_stream_fragmented_name.txt`'s event sequence and key
            // structure for its first three frames, not a byte-identical
            // copy (see the module doc's "`FragmentedToolName` draws its
            // shape, not its literal values, from the capture" section for
            // the substitutions) — and nothing more: no finish_reason, no
            // usage, no [DONE]. See that same section for why the body ends
            // right here.
            Scenario::FragmentedToolName => {
                let chunks = vec![
                    tool_call_start(TOOL_CALL_ID, "get_"),
                    tool_call_name_fragment("weather"),
                    tool_call_args("{\"city\":\"Berlin\"}"),
                ];
                (chunks, None, Ending::Clean)
            }
            // `tool_call_stream.txt`'s event sequence and key structure, not
            // its literal values: `id`/`created`/`model` are this module's
            // fixed constants (`RESPONSE_ID`/`MODEL_ID`) rather than the
            // capture's `"chatcmpl-fake"`/`1786999072`/`"shape-normal"`, and
            // `TOOL_CALL_ID` stands in for the capture's literal
            // `"call_abc"` (same substitution convention as every other
            // scenario in this module). What the fixture actually grounds:
            // the whole name arrives with the id (empty args), the arguments
            // arrive split across two continuations (so exactly one emitted
            // `ToolCallDelta` carries the name), then a tool_calls stop
            // reason and the usage-bearing trailing chunk.
            Scenario::ToolCallCleanStop => {
                let chunks = vec![
                    tool_call_start(TOOL_CALL_ID, TOOL_NAME),
                    tool_call_args("{\"city\":"),
                    tool_call_args("\"Berlin\"}"),
                    finish_chunk("tool_calls"),
                    usage_chunk(),
                    done(),
                ];
                (chunks, None, Ending::Clean)
            }
            // Declined — see the reason in `stream`.
            Scenario::ThinkingToolCallCleanStop => return None,
            // The same capture, sent whole. It has 133 reasoning chunks, then
            // the two calls (SMA-858). No chunk has text.
            Scenario::ReasoningCleanStop => {
                (captured_frames(REASONING_PARALLEL_RAW), None, Ending::Clean)
            }
            // The same capture, sent whole. The two calls come in one chunk,
            // each with its own id, name and arguments (SMA-859).
            Scenario::ParallelToolCallCleanStop => {
                (captured_frames(REASONING_PARALLEL_RAW), None, Ending::Clean)
            }
            // `fixtures/litellm/zero_arg_tool_call.raw`, CAPTURED from a
            // LiteLLM 1.98.0 proxy (`ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305`)
            // on `/v1/chat/completions`, 2026-11-24 20:59:06 UTC. The wire
            // `model` is the proxy alias `zero-arg-anthropic`. It routes to
            // the upstream `anthropic/claude-haiku-5-5`. The request and the
            // proxy config are in `fixtures/litellm/`. The proxy streams the
            // arguments as `""`, `""` and then the literal `{}`. Six frames:
            // the tool-call start, an empty argument delta, the `{}` delta,
            // the finish chunk, the usage chunk and `[DONE]`.
            //
            // Edits made here: none to any payload. The script sends the six
            // `data:` values byte for byte ([`ZERO_ARG_CHUNKS`]). Each one
            // becomes one `data:` frame that ends with a blank line.
            Scenario::ZeroArgToolCallCleanStop => {
                let chunks = ZERO_ARG_CHUNKS
                    .iter()
                    .copied()
                    .map(captured_frame)
                    .collect();
                (chunks, None, Ending::Clean)
            }
        };

        Some(Script {
            content_type: "text/event-stream",
            chunks,
            gate_after,
            ending,
        })
    }

    /// The request driven through `Model::invoke`.
    ///
    /// Carries a tool definition for each scenario that serves tool calls, so
    /// the exchange is coherent — a response returning `tool_calls` for a
    /// request that offered no tools would not be a coherent exchange.
    fn request(scenario: Scenario) -> ModelRequest {
        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text {
                text: "What is the weather in Berlin?".into(),
            }],
        }];
        if matches!(
            scenario,
            Scenario::ToolCallCleanStop | Scenario::FragmentedToolName
        ) {
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Look up the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if matches!(
            scenario,
            Scenario::CancelOnItem
                | Scenario::ReasoningCleanStop
                | Scenario::ParallelToolCallCleanStop
        ) {
            // The tool and the user message of the capture's request, with no
            // `tool_choice`.
            req.messages = vec![Item::UserMessage {
                content: vec![ContentPart::Text {
                    text: "Get the weather in Berlin and the weather in Paris.".into(),
                }],
            }];
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Get the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if scenario == Scenario::ZeroArgToolCallCleanStop {
            // The tool and the forced choice of the capture.
            req.tools = vec![ToolDef::new(
                "get_current_time",
                "Return the current server time. Takes no arguments.",
                json!({ "type": "object", "properties": {} }),
            )];
            req.model_settings.tool_choice = Some(ToolChoice::Tool {
                name: "get_current_time".into(),
            });
        }
        req
    }

    /// Build a real `LiteLlmModel` pointed at a local plain-HTTP endpoint.
    fn build_model_against(base_url: &str) -> LiteLlmModel {
        LiteLlmModel::chat(MODEL_ID)
            .base_url(base_url)
            .build()
            .expect("litellm model should build with an explicit base url")
    }

    /// See the module-level docs on this file for the fixture provenance
    /// rules this subject follows.
    struct LiteLlm;

    #[async_trait::async_trait]
    impl StreamUnderTest for LiteLlm {
        fn name(&self) -> &'static str {
            "litellm"
        }

        fn encodes_stop_reason(&self, scenario: Scenario) -> bool {
            // MEASURED from the bytes about to be served — deliberately not
            // `scenario.expects_stop_reason()`. See the crate's `declines`
            // module doc and `bedrock::encodes_stop_reason` for why that
            // restatement would make the harness's cross-check dead code.
            script(scenario)
                .map(|script| {
                    script
                        .chunks
                        .iter()
                        .any(|chunk| contains(chunk, FINISH_REASON_MARKER))
                })
                .unwrap_or(false)
        }

        fn fixture_tool_name(&self) -> &'static str {
            TOOL_NAME
        }

        fn fixture_finish_reason(&self, scenario: Scenario) -> Option<FinishReason> {
            // Exhaustive on purpose, with no `_` arm — see
            // `bedrock::fixture_finish_reason` for why.
            match scenario {
                // A cancelled stream must withhold `Finish`, so the harness
                // requires `None` here.
                Scenario::CancelOnItem => None,
                // The wire sends `stop` after the calls, not `tool_calls`. Core
                // permits tool calls with `Stop` (`FinishReason::Stop` in
                // `crates/paigasus-helikon-core/src/model.rs`).
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::ErrorAfterTerminalEvent
                | Scenario::ErrorBeforeEndSentinel
                | Scenario::ReasoningCleanStop
                | Scenario::ParallelToolCallCleanStop => Some(FinishReason::Stop),
                Scenario::ToolCallCleanStop | Scenario::ZeroArgToolCallCleanStop => {
                    Some(FinishReason::ToolCalls)
                }
                // Truncated, errored and cancelled streams must withhold
                // `Finish` entirely, and so must `FragmentedToolName`, whose
                // script ends before any finish_reason chunk arrives.
                Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason
                | Scenario::FragmentedToolName
                | Scenario::ThinkingToolCallCleanStop => None,
            }
        }

        fn fixture_channel_order(&self, scenario: Scenario) -> Option<&'static [Channel]> {
            match scenario {
                // The capture has reasoning and then tool calls. It has no
                // text, so this subject covers no text run after reasoning
                // (SMA-858).
                Scenario::ReasoningCleanStop => Some(&[Channel::Reasoning, Channel::Tool]),
                // No other scenario has a channel order that the harness checks.
                _ => None,
            }
        }

        fn fixture_calls(&self, scenario: Scenario) -> &'static [ExpectedCall] {
            match scenario {
                // The one call of the zero-argument capture.
                Scenario::ZeroArgToolCallCleanStop => ZERO_ARG_CALLS,
                // The two calls of the reasoning capture.
                Scenario::ReasoningCleanStop | Scenario::ParallelToolCallCleanStop => {
                    REASONING_PARALLEL_CALLS
                }
                _ => &[],
            }
        }

        fn cancel_trigger(&self) -> Option<CancelTrigger> {
            // The trigger is the Berlin call, the first named call. The follower
            // is the Paris call. Both come in the same chunk, so the loop gives
            // two items from one upstream event (SMA-899).
            Some(CancelTrigger::FirstNamedToolCall)
        }

        async fn stream(&self, scenario: Scenario, cancel: CancellationToken) -> Outcome {
            if scenario == Scenario::ThinkingToolCallCleanStop {
                return Outcome::Declined("the translator sends no call-scoped `ProviderData`");
            }

            let script =
                script(scenario).expect("a scenario this subject serves must have a script");
            let mut server = PacedServer::start(script).await;
            let gate = server.take_gate();
            let model = build_model_against(&server.base_url());

            let stream = model
                .invoke(request(scenario), cancel)
                .await
                .expect("litellm invoke should reach the local paced server");

            Outcome::Served { stream, gate }
        }
    }

    /// Whether `haystack` contains `needle` as a contiguous byte run.
    /// Duplicated per subject module by design — see `bedrock::contains`.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// The soundness claim behind [`LiteLlm::encodes_stop_reason`]'s
    /// substring scan: [`FINISH_REASON_MARKER`] occurs in the finish_reason
    /// chunk and in no other hand-built frame — in particular, not
    /// in an ordinary content delta, whether that delta omits the key
    /// entirely (this module's own `text_delta`) or carries it as an
    /// explicit `null` (a shape no committed litellm-crate fixture carries
    /// and no recorded capture sends — taken from
    /// `providers-openai/tests/chat_wire.rs`'s `happy_path_text_completion`
    /// body, which is HAND-AUTHORED; see `openai_chat`'s citation of the
    /// same file). `captured_stop_reason_is_behind_the_gate` checks that the
    /// captured reasoning body has exactly one such frame.
    #[test]
    fn scan_finds_only_a_populated_finish_reason() {
        assert!(
            contains(&finish_chunk("stop"), FINISH_REASON_MARKER),
            "the finish_reason chunk must carry the marker, or the scan measures nothing"
        );

        // Not scripted by this module — `text_delta` stays faithful to
        // `text_then_trailing_usage.txt`, which omits the key rather than
        // nulling it. Included only so the marker is proven safe against the
        // shape the task brief calls out, grounded per the doc comment above.
        let explicit_null_delta = frame(json!({
            "id": RESPONSE_ID,
            "object": "chat.completion.chunk",
            "created": 1,
            "model": MODEL_ID,
            "choices": [{
                "index": 0,
                "delta": { "content": "hello" },
                "finish_reason": null
            }]
        }));

        for (name, frame) in [
            ("content delta (no finish_reason key)", text_delta("Hel")),
            (
                "content delta (explicit finish_reason: null)",
                explicit_null_delta,
            ),
            ("usage chunk", usage_chunk()),
            ("[DONE]", done()),
            ("tool_call start", tool_call_start(TOOL_CALL_ID, "get_")),
            (
                "tool_call name fragment",
                tool_call_name_fragment("weather"),
            ),
            ("tool_call args", tool_call_args("{\"city\":\"Berlin\"}")),
            ("zero-arg tool chunk", captured_frame(ZERO_ARG_CHUNKS[2])),
        ] {
            assert!(
                !contains(&frame, FINISH_REASON_MARKER),
                "{name} contains the populated-finish_reason marker, so the scan would report a \
                 stop reason for scripts that encode none. In particular, an ordinary content \
                 delta carries at most \"finish_reason\":null, and the marker must not match \
                 that null value."
            );
        }
    }

    /// The script is the capture, byte for byte.
    ///
    /// Provenance: CAPTURED from the LiteLLM 1.98.0 proxy
    /// `ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305`
    /// at `/v1/chat/completions`. The wire `model` is the proxy alias
    /// `zero-arg-anthropic`. The upstream model is `anthropic/claude-haiku-5-5`.
    /// The capture ran on 2026-11-24 at 20:59:06 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/litellm/zero_arg_tool_call.request.json`.
    /// The proxy config is
    /// `tests/provider-stream-conformance/fixtures/litellm/zero_arg_tool_call.litellm_config.yaml`.
    /// The file is 1739 bytes. Its
    /// SHA-256 is
    /// `b81bc790cdcf6a93e1ef6e8391a353a344d95549ef08a412ee0f7c1f241552c7`.
    /// Finding: the proxy streams the arguments as the deltas `""`, `""` and
    /// `"{}"`. The upstream call was not captured. So the source of the `{}`
    /// is an inference (spec section 4, finding 5).
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn zero_arg_script_is_the_capture_byte_for_byte() {
        let script = script(Scenario::ZeroArgToolCallCleanStop).expect("served");
        assert_eq!(script.chunks.len(), 6);
        assert_eq!(script.chunks.concat(), ZERO_ARG_RAW);
    }

    /// The script is the capture, byte for byte.
    ///
    /// Provenance: CAPTURED from the LiteLLM 1.98.0 proxy
    /// `ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305`
    /// at `/v1/chat/completions`. The wire `model` is the proxy alias
    /// `batch-ollama`. The upstream is `ollama_chat/lfm2.5-thinking:1.2b`
    /// (model id `95bd9d45385f`) on Ollama 0.40.24, image digest
    /// `sha256:f9a92abdf334d4b28a0f4549ba42b155382ed8cfb154e9a88411daa61fad8c60`.
    /// The capture ran on 2026-12-18 at 21:34:32 UTC. The file is 26452 bytes
    /// and has 137 frames. Its SHA-256 is
    /// `55472fb3e3d211069bde327b3975bae58bb82f006879616731c3c17a27bcf6a0`.
    /// The request is
    /// `tests/provider-stream-conformance/fixtures/litellm/reasoning_parallel_tools.request.json`.
    /// The proxy config is
    /// `tests/provider-stream-conformance/fixtures/litellm/reasoning_parallel_tools.litellm_config.yaml`.
    /// Finding: 133 chunks carry `reasoning_content` only. One chunk carries
    /// both calls. Then come a chunk with `finish_reason: "stop"`, a usage
    /// chunk and `[DONE]`. No chunk carries text.
    ///
    /// The subject requests the model `prod-fast` and sends no `seed`. The
    /// suite does not read the request body. The SHA-256 is a record, and no
    /// test checks it.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn reasoning_parallel_script_is_the_capture() {
        assert_eq!(REASONING_PARALLEL_RAW.len(), 26452);
        for scenario in [
            Scenario::CancelOnItem,
            Scenario::ReasoningCleanStop,
            Scenario::ParallelToolCallCleanStop,
        ] {
            let script = script(scenario).expect("served");
            assert_eq!(script.ending, Ending::Clean);
            assert_eq!(script.chunks.concat(), REASONING_PARALLEL_RAW);
            assert_eq!(script.chunks.len(), 137);
            for chunk in &script.chunks {
                assert!(chunk.starts_with(b"data: "));
                let first_blank = chunk.windows(2).position(|w| w == b"\n\n");
                assert_eq!(first_blank, Some(chunk.len() - 2));
            }
            for chunk in &script.chunks[..133] {
                assert!(contains(chunk, b"\"reasoning_content\":\""));
            }
            assert_eq!(script.chunks[136], b"data: [DONE]\n\n");
        }
    }

    /// The gate of `CancelOnItem` sits right after the chunk with both calls.
    #[test]
    fn cancel_on_item_script_gates_after_the_trigger_chunk() {
        let gated = script(Scenario::CancelOnItem).expect("served");
        let i = gated
            .chunks
            .iter()
            .position(|c| contains(c, b"\"tool_calls\""))
            .expect("the trigger's chunk is in the script");
        assert_eq!(gated.gate_after, Some(i + 1));
        assert!(contains(&gated.chunks[i], b"Berlin"));
        assert!(contains(&gated.chunks[i], b"Paris"));
    }

    /// The captured stop reason is behind the gate, in chunk 134.
    #[test]
    fn captured_stop_reason_is_behind_the_gate() {
        let gated = script(Scenario::CancelOnItem).expect("served");
        let at: Vec<usize> = gated
            .chunks
            .iter()
            .enumerate()
            .filter(|(_, c)| contains(c, FINISH_REASON_MARKER))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(at, [134]);
    }

    /// `ErrorAfterTerminalEvent` sends the `CleanStop` bytes and then aborts.
    /// With `Ending::Clean` the scenario would pass without a cut.
    #[test]
    fn error_after_terminal_event_script_cuts_after_the_turn() {
        let cut = script(Scenario::ErrorAfterTerminalEvent).expect("served");
        assert_eq!(cut.ending, Ending::Abort);
        assert_eq!(cut.gate_after, None);
        assert_eq!(cut.chunks, script(Scenario::CleanStop).unwrap().chunks);
    }

    /// `ErrorBeforeEndSentinel` sends the `CleanStop` chunks without `[DONE]`
    /// and then aborts. A clean end and a cut give the same events, so only
    /// this test proves that the script cuts the body.
    #[test]
    fn error_before_end_sentinel_script_cuts_before_done() {
        let cut = script(Scenario::ErrorBeforeEndSentinel).expect("served");
        assert_eq!(cut.ending, Ending::Abort);
        assert_eq!(cut.gate_after, None);
        let mut chunks = cut.chunks;
        chunks.push(done());
        assert_eq!(chunks, script(Scenario::CleanStop).unwrap().chunks);
    }

    #[tokio::test]
    async fn conforms() {
        assert_conforms(&LiteLlm).await;
    }
}

/// The `Model::invoke` stream contract, checked against the Anthropic Messages
/// API.
///
/// This is the provider whose truncation defect is half the reason this suite
/// exists: SMA-531 (PR #200), where a stream that ended cleanly between
/// `message_delta` and `message_stop` emitted `Usage` and then nothing —
/// `MessageTranslator`'s buffered stop reason was never flushed, so the
/// consumer got no terminal event at all. `TruncatedAfterStopReason` below
/// reproduces that shape — the same event sequence, through `message_delta`'s
/// `stop_reason`/`usage` values — from the fixture the SMA-531 fix itself is
/// tested against; see the Fixture provenance section below for what this
/// module substitutes rather than transcribes.
///
/// # Fixture provenance
///
/// Every envelope shape below is transcribed from a fixture committed in
/// `crates/paigasus-helikon-providers-anthropic/tests/fixtures/`, cited on the
/// helper or script arm that builds it. The last bullet is the one exception.
/// It names the captures that this test crate owns. Each fixture header states
/// its label. A `.raw` capture has no header; its guard test states its label.
/// The CAPTURED fixtures that this module copies from are the three SMA-840
/// captures (`thinking_text_tool_use.txt`, `empty_thinking_tool_use.txt` and
/// `redacted_thinking_tool_use.txt`) and the four `.raw` captures in this test
/// crate. All the others are HAND-AUTHORED. The
/// `input_json_delta` values ([`CAPTURED_ARGS`]) come from all three SMA-840
/// captures. The thinking helpers and [`tool_use_start_at`] come from
/// `thinking_text_tool_use.txt`. The `message_start` and `message_delta`
/// helpers copy HAND-AUTHORED shapes. The header of `text_only.txt` lists the
/// keys that the SMA-840 captures carry and those shapes do not.
///
/// - `text_only.txt` — HAND-AUTHORED (SMA-317, PR #33). The source of its
///   shapes is not recorded. The baseline: `message_start` (including its
///   top-level `"stop_reason":null`), a text `content_block_start`, two
///   `content_block_delta`s, `content_block_stop`, `message_delta`
///   (`stop_reason` + `usage` in one event), `message_stop`. Grounds
///   [`message_start`], [`content_block_start_text`], [`text_delta`],
///   [`content_block_stop`], [`message_delta`] and [`message_stop`], and
///   `CleanStop`'s full script.
/// - `eof_after_message_delta.txt` — HAND-AUTHORED (SMA-531, PR #200), a
///   prefix of `text_only.txt`. The exact SMA-531 shape and the fixture
///   the crate's own `clean_eof_after_message_delta_emits_finish` regression
///   test reads: `text_only.txt`'s prefix through `message_delta`, then the
///   body simply ends — no `message_stop`. `TruncatedAfterStopReason` draws
///   its event sequence and `message_delta`'s `stop_reason`/`usage` values
///   from this fixture (via `through_stop()`, with no `message_stop`
///   appended); `message_start`'s `id`/`model` and the delta text are this
///   module's own constants, not the fixture's literal values (see
///   [`message_start`]'s doc).
/// - `eof_mid_content_block.txt` — HAND-AUTHORED (SMA-531, PR #200), a
///   prefix of `text_only.txt`. Grounds `TruncatedMidGeneration`'s
///   envelope shape (`message_start`, `content_block_start`, a
///   `content_block_delta`, then EOF with no `message_delta` at all). The
///   delta *count* is not grounded from this file — as with every other
///   subject in this module, `opening()`'s two deltas are arbitrary content
///   over a grounded envelope, not a literal transcription.
/// - `stream_error.txt` — HAND-AUTHORED (SMA-317, PR #33). Grounds
///   `ErrorMidGeneration`'s prefix envelope
///   (`message_start`, `content_block_start`, one `content_block_delta`)
///   *before* its own in-band `event: error` frame. See "Why `Ending::Abort`
///   and not the fixtures' own `error` event" below for why that frame itself
///   is not transcribed into this script.
/// - `error_after_message_delta.txt` — HAND-AUTHORED (SMA-531, PR #200).
///   Grounds `ErrorAfterStopReason`'s
///   prefix envelope: the same event-sequence shape as
///   `eof_after_message_delta.txt`'s through `message_delta` (message_start,
///   content_block_start, delta(s), content_block_stop, message_delta),
///   though the two fixtures are not byte-identical to each other — this one
///   carries a different `message_start` id and one delta where the other
///   has two — again *before* its own in-band `error` frame.
/// - `thinking_text_tool_use.txt` — CAPTURED (transcribed, SMA-840, PR #387):
///   probe run C, turn 1, `claude-sonnet-4-5`, on 2026-11-21. Its header
///   records one change: the real signature is replaced with `SIG_FAKE_1`. A
///   signed thinking block before a `tool_use` block. Grounds
///   [`thinking_start`] (`"thinking":"","signature":""`), [`thinking_delta`],
///   [`signature_delta`] (fake value `SIG_FAKE_1`), [`CAPTURED_ARGS`] (lines
///   143-153), [`tool_use_start_at`] (line 141, without its `caller` key) and
///   `ThinkingToolCallCleanStop`'s script. The fixture holds a text block
///   between the thinking block and the tool call. That script leaves it out,
///   so the tool call sits at index 1. [`tool_use_start_at`],
///   [`input_json_delta_at`] and [`content_block_stop_at`] carry that index.
///   The script also leaves out other parts of the capture. See the
///   `ThinkingToolCallCleanStop` arm in [`script`] for the list.
///   The same file, all of it (run C), is `ReasoningCleanStop`'s script: the
///   thinking block at index 0, the text block at index 1 and the `tool_use`
///   block at index 2. The script arm lists every edit. It also grounds
///   [`message_start_run_c`], [`message_delta_run_c`],
///   [`tool_use_start_with_caller_at`], [`content_block_start_text_at`] and
///   [`text_delta_at`].
/// - `empty_thinking_tool_use.txt` and `redacted_thinking_tool_use.txt` —
///   both CAPTURED (transcribed, SMA-840, PR #387). Each sends the same four
///   `input_json_delta` values as `thinking_text_tool_use.txt`
///   (`empty_thinking_tool_use.txt` lines 94-104,
///   `redacted_thinking_tool_use.txt` lines 95-105). Grounds
///   [`CAPTURED_ARGS`] together with `thinking_text_tool_use.txt`. No other
///   shape in this module comes from these two files.
/// - The `.raw` files in
///   `tests/provider-stream-conformance/fixtures/anthropic/` — all CAPTURED
///   (`claude-haiku-5-5`). Each request sits next to its file.
///   `zero_arg_tool_call.raw` (2026-11-24) is the script of
///   `ZeroArgToolCallCleanStop` ([`ZERO_ARG_EVENTS`] lists its seven events).
///   `structured_zero_props.raw` (2026-12-17) is the script of `CancelOnItem`
///   ([`STRUCTURED_EVENTS`]). `single_tool_call.raw` and
///   `parallel_tool_calls.raw` (both 2026-12-28) are the scripts of
///   `ToolCallCleanStop` and `ParallelToolCallCleanStop` ([`SINGLE_RAW`] and
///   [`PARALLEL_RAW`]). Each script sends its file byte for byte.
///
/// `body_cut_inside_message_stop.txt` (HAND-AUTHORED, SMA-531, PR #200) and
/// `thinking_then_text.txt` (HAND-AUTHORED, SMA-317, PR #33) were read
/// but contribute no shape this module needs: the former is `text_only.txt` cut
/// inside `message_stop` (its header). The SSE parser discards the partial last
/// event, so it parses to the same events as `eof_after_message_delta.txt`
/// (already covered). For the latter, the two thinking scenarios here,
/// `ThinkingToolCallCleanStop` and `ReasoningCleanStop`, use the CAPTURED
/// `thinking_text_tool_use.txt` instead.
///
/// No helper in this module copies a shape from these HAND-AUTHORED fixtures:
/// `parallel_tool_use.txt` and `tool_use_then_continuation.txt` (SMA-317,
/// PR #33), and `interleaved_thinking.txt` and `unsigned_thinking_tool_use.txt`
/// (SMA-840, PR #387). They split the argument JSON differently from the
/// captures, so they are not a source for [`CAPTURED_ARGS`].
///
/// # Why `Ending::Abort` and not the fixtures' own `error` event
///
/// `stream_error.txt` and `error_after_message_delta.txt` both encode an
/// in-band `event: error` SSE frame. Both files are HAND-AUTHORED. None of
/// the three SMA-840 captures has an `error` event, and the headers of both
/// files say that no capture supports it. The translator parses that frame as
/// `AnthropicEvent::Error`, and `stream.rs`'s `consume` turns it into
/// `Err(ModelError::…)`. That path is already exercised directly against the
/// translator by the crate's own
/// `stream_error_overloaded_terminates_with_unavailable` and
/// `error_after_buffered_stop_reason_emits_no_finish` tests.
///
/// This module instead scripts `ErrorMidGeneration` and `ErrorAfterStopReason`
/// with the harness's `Ending::Abort` — a raw transport-level disconnect, no
/// `error` frame on the wire at all — matching exactly how `bedrock`,
/// `openai_chat` and `litellm` script the same two scenarios. That keeps this
/// suite testing the property it exists to test (the driver's `tokio::select!`
/// cancel/error arms in `model.rs`, and specifically that a buffered stop
/// reason is discarded rather than flushed when the transport fails) the same
/// way across every subject, rather than re-deriving the HAND-AUTHORED
/// in-band error shape a second time in a different harness. Functionally the
/// two mechanisms are indistinguishable to this driver either way: `model.rs`'s
/// `Some(Err(e)) => { yield Err(...); return; }` arm returns as soon as it
/// observes *any* transport-level error, before it would ever get to parse a
/// subsequent `error` frame.
///
/// # Three things specific to this provider
///
/// **`message_delta` carries the stop reason AND usage in the same event**
/// (see [`message_delta`]'s doc). That is what gives `CancelAfterStopReason` an
/// observable edge to gate on at all — unlike `openai_chat`/`litellm`, whose
/// finish-reason chunk is silent and needs a synthetic *following* usage chunk
/// for the gate to sit after.
///
/// **`message_start` also emits a `Usage`** (`stream.rs`'s `MessageStart` arm),
/// which makes the harness's own "at least one `Usage` observed" floor for
/// `CancelAfterStopReason` vacuous for this subject — it is satisfied by
/// `message_start` alone, whether or not the gate sits in the right place. The
/// harness's `floor_violation` doc records this narrowing explicitly. The only
/// guard left for this scenario on this subject is the provenance comment on
/// its `script` match arm below, which states in prose where `gate_after`
/// counts to and why — treat that comment as load-bearing, not decoration.
///
/// **`message_start` contains a literal `"stop_reason":null`.** The CAPTURED
/// `thinking_text_tool_use.txt` also sends it in `message_start`. A naive scan
/// for the substring `stop_reason` would therefore match the very first event
/// of every script, whether or not a stop reason was ever encoded.
/// [`STOP_REASON_MARKER`] scans for the populated-string shape instead, pinned
/// against `message_start`'s `null` by `scan_finds_only_a_populated_stop_reason`
/// — the only detector for `ErrorAfterStopReason` degrading into
/// `ErrorMidGeneration`: `classify` and `floor_violation` don't distinguish
/// the two by `Usage` count, only by `Finish`/`Err` presence and ordering,
/// which already match for both (see `scan_finds_only_a_populated_stop_reason`'s
/// own doc for the full argument).
///
/// # Tool scripts send the captured split `input_json_delta`
///
/// The three SMA-840 captures each send an empty first `input_json_delta`
/// (`"partial_json":""`), then the JSON in three fragments. See
/// `thinking_text_tool_use.txt` lines 143-153, `empty_thinking_tool_use.txt`
/// lines 94-104 and `redacted_thinking_tool_use.txt` lines 95-105.
///
/// The two hand-built tool scripts (`ThinkingToolCallCleanStop` and
/// `ReasoningCleanStop`) send that captured shape: the four [`CAPTURED_ARGS`]
/// values, in order, one `input_json_delta` each. `ToolCallCleanStop` and
/// `ParallelToolCallCleanStop` send their captures unchanged. Each call in
/// them also has one empty delta and three fragments. So this module sends
/// more than one argument delta for one call, like
/// `bedrock`/`openai_chat`/`litellm`. `ZeroArgToolCallCleanStop` is the
/// exception. It sends its capture byte for byte: one `input_json_delta` with
/// `partial_json: ""`.
///
/// The translator gives the name to the first `input_json_delta` of a call,
/// also when its `partial_json` is empty (`stream.rs`'s `InputJsonDelta`
/// arm). The three fragments after it carry no name. Two checks guard this
/// shape. The harness floor "no ToolCallDelta carried the tool name" fails
/// when no delta carries the name. Assertion 7 fails when more than one delta
/// carries it: a translator that names every delta reports a count of 4. The
/// suite does not check WHICH delta carries the name. A translator that
/// skipped the empty delta and named the first fragment would still pass.
mod anthropic {
    use super::*;
    use paigasus_helikon_providers_anthropic::AnthropicModel;

    /// Uses a current id from `KNOWN_MODELS`. The suite reads neither the
    /// model capabilities nor the request body, so this id only has to be
    /// one the crate accepts, and one that selects the `ForcedTool` path for
    /// structured output. That means it must not be on the reject list in
    /// `crates/paigasus-helikon-providers-anthropic/src/policy.rs`. For a
    /// model on that list, `CancelOnItem` fails with a `Timeout` whose text
    /// points at the trigger.
    const MODEL_ID: &str = "claude-sonnet-4-6";

    /// The tool name of the weather calls: in the captures of
    /// `ToolCallCleanStop` and `ParallelToolCallCleanStop`, and in the
    /// `ThinkingToolCallCleanStop` script. `ReasoningCleanStop` and
    /// `ZeroArgToolCallCleanStop` call other tools.
    const TOOL_NAME: &str = "get_weather";

    /// `id` for the tool call of the `ThinkingToolCallCleanStop` script. Not
    /// claimed to match any real Anthropic id format, and nothing under test
    /// inspects it — fixed purely so failure output is stable and greppable.
    /// The CAPTURED `thinking_text_tool_use.txt` has an id with the prefix
    /// `toolu_`.
    const TOOL_USE_ID: &str = "tu_conformance_0";

    /// The four `input_json_delta` values that each of the three CAPTURED
    /// SMA-840 fixtures sends for its tool call, in order. The first one is
    /// empty. All three captures send the same bytes:
    /// `thinking_text_tool_use.txt` lines 143-153,
    /// `empty_thinking_tool_use.txt` lines 94-104 and
    /// `redacted_thinking_tool_use.txt` lines 95-105. Joined, they are
    /// `{"city": "Paris"}`. The two HAND-AUTHORED SMA-840 fixtures split the
    /// arguments differently and are not a source.
    const CAPTURED_ARGS: &[&str] = &["", "{\"city\"", ": \"Pari", "s\"}"];

    /// The substring that appears in a chunk if and only if it carries a
    /// *populated* `stop_reason`.
    ///
    /// The obvious marker — `stop_reason` alone — is wrong for this subject:
    /// `message_start` carries an explicit `"stop_reason":null` at the top
    /// level of its `message` object (see [`message_start`], grounded in
    /// `text_only.txt`), so a bare substring scan would report a stop reason
    /// on the very first event of every script, whether or not one was ever
    /// encoded. Scanning for the opening quote of a *string* value excludes
    /// the null case: `null` has no quote after the colon, `"end_turn"`/
    /// `"tool_use"` do. `scan_finds_only_a_populated_stop_reason` is the guard
    /// that keeps this true, including against `message_start`'s literal
    /// `null`.
    const STOP_REASON_MARKER: &[u8] = b"\"stop_reason\":\"";

    /// One SSE frame: `event: {event}\ndata: {payload}\n\n`. Anthropic frames
    /// carry an explicit event name — unlike the bare `data:` frames in the
    /// `openai_chat` and `litellm` sources — matching every fixture in the
    /// Anthropic crate's own `tests/fixtures/`.
    ///
    /// The `event:` line is cosmetic to the translator: `model.rs` parses
    /// `event.data` alone via `AnthropicEvent`'s `#[serde(tag = "type")]`,
    /// never `event.event`. It is still written here because each fixture
    /// sends it. That includes the three SMA-840 captures, which have an
    /// `event:` line before each `data:` line.
    fn frame(event: &str, payload: serde_json::Value) -> Vec<u8> {
        format!("event: {event}\ndata: {payload}\n\n").into_bytes()
    }

    /// `message_start`, which opens each fixture in this crate, including
    /// the three SMA-840 captures. It is the event the translator reads its
    /// initial `Usage` from
    /// (`stream.rs`'s `MessageStart` arm).
    ///
    /// Matches `text_only.txt`'s opening event (HAND-AUTHORED), including the
    /// top-level `"stop_reason":null` on the `message` object — the shape
    /// [`STOP_REASON_MARKER`] must not match. The CAPTURED
    /// `thinking_text_tool_use.txt` also sends that null. Its `message_start`
    /// carries more keys than this one; the header of `text_only.txt` lists
    /// them. The token counts are the same as in `text_only.txt` (line 49).
    fn message_start() -> Vec<u8> {
        frame(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": "msg_conformance",
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "model": MODEL_ID,
                    "stop_reason": null,
                    "usage": {
                        "input_tokens": 12,
                        "cache_read_input_tokens": 0,
                        "cache_creation_input_tokens": 0,
                        "output_tokens": 0
                    }
                }
            }),
        )
    }

    /// `content_block_start` opening a text block. Matches `text_only.txt`'s
    /// second event. The translator's `ContentBlockStart`/`Text` arm records
    /// no `ModelEvent` for this; it is included so that the script opens each
    /// block it later closes. In the CAPTURED `thinking_text_tool_use.txt`,
    /// each `content_block_stop` follows a `content_block_start` for the
    /// same index.
    fn content_block_start_text() -> Vec<u8> {
        content_block_start_text_at(0)
    }

    /// [`content_block_start_text`] for the block at `index`. In run C the
    /// text block sits at index 1, after the thinking block.
    fn content_block_start_text_at(index: u32) -> Vec<u8> {
        frame(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": index,
                "content_block": { "type": "text", "text": "" }
            }),
        )
    }

    /// One text delta. Envelope matches `text_only.txt`'s delta events; the
    /// content itself is arbitrary, as in every other subject in this file.
    fn text_delta(text: &str) -> Vec<u8> {
        text_delta_at(0, text)
    }

    /// [`text_delta`] for the block at `index`.
    fn text_delta_at(index: u32, text: &str) -> Vec<u8> {
        frame(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": index,
                "delta": { "type": "text_delta", "text": text }
            }),
        )
    }

    /// `content_block_stop`, closing the block opened above. Matches
    /// `text_only.txt`. Ignored by the translator
    /// (`AnthropicEvent::ContentBlockStop { .. }` only logs); included so
    /// that the script closes each block it opens, as the CAPTURED
    /// `thinking_text_tool_use.txt` does for each of its three blocks.
    fn content_block_stop() -> Vec<u8> {
        content_block_stop_at(0)
    }

    /// `content_block_stop` for the block at `index`. The thinking scenario
    /// has two blocks, so its second block closes at index 1.
    fn content_block_stop_at(index: u32) -> Vec<u8> {
        frame(
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": index }),
        )
    }

    /// `content_block_start` opening a thinking block, with the empty
    /// `thinking` and empty `signature` the fixture
    /// `thinking_text_tool_use.txt` (CAPTURED) sends at line 42. The keys
    /// and the values are the same as in that line. The signature arrives
    /// later, in a `signature_delta`.
    fn thinking_start() -> Vec<u8> {
        frame(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "thinking", "thinking": "", "signature": "" }
            }),
        )
    }

    /// One `thinking_delta`. Envelope matches `thinking_text_tool_use.txt`
    /// (CAPTURED), for example line 48. The `ReasoningCleanStop` script sends
    /// the captured run C text, all 15 deltas. The text of
    /// `ThinkingToolCallCleanStop` is arbitrary, and that script sends one
    /// delta.
    fn thinking_delta(thinking: &str) -> Vec<u8> {
        frame(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "thinking_delta", "thinking": thinking }
            }),
        )
    }

    /// The `signature_delta` that closes a thinking block's content. Envelope
    /// matches `thinking_text_tool_use.txt` (CAPTURED), line 93. The fixture
    /// carries the fake value `SIG_FAKE_1`; so does this script. That value
    /// is not wire bytes: the fixture header records that it replaces the
    /// real signature.
    fn signature_delta(signature: &str) -> Vec<u8> {
        frame(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "signature_delta", "signature": signature }
            }),
        )
    }

    /// `message_delta` — the one event that carries BOTH the stop reason and
    /// usage in a single frame. Matches `text_only.txt`'s and
    /// `eof_after_message_delta.txt`'s shared shape (both HAND-AUTHORED).
    /// The CAPTURED `message_delta` carries more keys; the header of
    /// `text_only.txt` lists them.
    ///
    /// This is the load-bearing difference from every other subject in this
    /// file: `stream.rs`'s `MessageDelta` arm emits `Usage` from the same
    /// event that buffers `stop_reason`, so this event is itself an
    /// observable edge a cancellation can gate on — unlike `openai_chat`/
    /// `litellm`, whose finish-reason chunk is silent and needs a *following*
    /// usage chunk to give `CancelAfterStopReason` something to gate on.
    fn message_delta(stop_reason: &str, output_tokens: u32) -> Vec<u8> {
        frame(
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": { "stop_reason": stop_reason, "stop_sequence": null },
                "usage": { "output_tokens": output_tokens }
            }),
        )
    }

    /// `message_stop`, which flushes the buffered stop reason into `Finish`
    /// (`stream.rs`'s `MessageStop` arm). Matches `text_only.txt`.
    fn message_stop() -> Vec<u8> {
        frame("message_stop", json!({ "type": "message_stop" }))
    }

    /// `content_block_start` opening a `tool_use` block at `index`, for
    /// `ThinkingToolCallCleanStop`. The shape is that of
    /// `thinking_text_tool_use.txt` line 141 (CAPTURED). That line also
    /// carries `"caller":{"type":"direct"}`; this helper drops it. The
    /// translator records `call_id`/`name` here but emits nothing — the
    /// name-carrying `ToolCallDelta` comes with the first `input_json_delta` —
    /// which is why `FragmentedToolName` is declined for this subject: the
    /// name arrives whole, in this one event.
    ///
    /// In the thinking scenario the thinking block holds index 0, so the tool
    /// call sits at index 1. In the capture the tool call sits at index 2,
    /// after a text block.
    fn tool_use_start_at(index: u32, call_id: &str, name: &str) -> Vec<u8> {
        frame(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": index,
                "content_block": { "type": "tool_use", "id": call_id, "name": name, "input": {} }
            }),
        )
    }

    /// The `content_block_start` of run C's `tool_use` block. It differs from
    /// [`tool_use_start_at`] in one key: run C also sends
    /// `"caller":{"type":"direct"}`.
    fn tool_use_start_with_caller_at(index: u32, call_id: &str, name: &str) -> Vec<u8> {
        frame(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": index,
                "content_block": {
                    "type": "tool_use",
                    "id": call_id,
                    "name": name,
                    "input": {},
                    "caller": { "type": "direct" }
                }
            }),
        )
    }

    /// Run C's `message_start`, with every key and value of
    /// `thinking_text_tool_use.txt` line 39. [`message_start`] is not reused,
    /// because its `id`, `model` and `usage` are this module's own values.
    fn message_start_run_c() -> Vec<u8> {
        frame(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "model": "claude-sonnet-4-5-20250929",
                    "id": "msg_011ChGZ7F3NWW9KiPZPYPzWL",
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "container": null,
                    "stop_reason": null,
                    "stop_sequence": null,
                    "stop_details": null,
                    "usage": {
                        "input_tokens": 687,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 0,
                        "cache_creation": {
                            "ephemeral_5m_input_tokens": 0,
                            "ephemeral_1h_input_tokens": 0
                        },
                        "output_tokens": 3,
                        "service_tier": "standard",
                        "inference_geo": "not_available",
                        "speed": "standard"
                    },
                    "diagnostics": null
                }
            }),
        )
    }

    /// Run C's `message_delta`, with every key and value of
    /// `thinking_text_tool_use.txt` line 159. [`message_delta`] is not
    /// reused, because run C also sends `stop_details`, `container`, the
    /// input and cache counts, and `output_tokens_details`.
    fn message_delta_run_c() -> Vec<u8> {
        frame(
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": "tool_use",
                    "stop_sequence": null,
                    "stop_details": null,
                    "container": null
                },
                "usage": {
                    "input_tokens": 687,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "output_tokens": 182,
                    "output_tokens_details": { "thinking_tokens": 68 }
                }
            }),
        )
    }

    /// The fifteen `thinking_delta` texts of run C, lines 48-90, in order.
    const RUN_C_THINKING: &[&str] = &[
        "The user wants",
        " to",
        " know the weather in Paris.",
        " They've",
        " specifically",
        " asked me to:\n1. First",
        " look up the city code for Paris",
        "\n2. Then get the weather using",
        " that code",
        "\n3. Think briefly before each step",
        "\n\nLet me start",
        " with",
        " step",
        " 1:",
        " looking up the city code for Paris.",
    ];

    /// The twelve `text_delta` texts of run C, lines 102-135, in order.
    const RUN_C_TEXT: &[&str] = &[
        "I'll help you get the weather for",
        " Paris. Let me start",
        " by looking up the city code.",
        "\n\n**",
        "Step 1: Looking up the city",
        " code for Paris**",
        "\nI",
        " need",
        " to use",
        " the lookup",
        "_city_code function with \"",
        "Paris\" as the city parameter.",
    ];

    /// The `tool_use` id of run C, line 141.
    const RUN_C_TOOL_USE_ID: &str = "toolu_017EB2o3zrXW8R73aqBPNiZi";

    /// The tool name of run C's call, line 141.
    const RUN_C_TOOL_NAME: &str = "lookup_city_code";

    /// Run C's one call: [`RUN_C_TOOL_NAME`] and the [`CAPTURED_ARGS`]
    /// values (lines 143-153) concatenated.
    const RUN_C_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: RUN_C_TOOL_NAME,
        args: "{\"city\": \"Paris\"}",
    }];

    /// One `input_json_delta` for the block at `index`, carrying one fragment
    /// of a call's argument JSON. The hand-built tool scripts call it once for
    /// each [`CAPTURED_ARGS`] value, as the SMA-840 captures send them. See the
    /// module doc's "Tool scripts send the captured split `input_json_delta`"
    /// section.
    fn input_json_delta_at(index: u32, partial_json: &str) -> Vec<u8> {
        frame(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": index,
                "delta": { "type": "input_json_delta", "partial_json": partial_json }
            }),
        )
    }

    /// The seven events of `fixtures/anthropic/zero_arg_tool_call.raw`, as
    /// `(event name, data payload)` pairs, byte for byte, in file order.
    /// Payloads keep any spaces before their closing `}`. See the
    /// `ZeroArgToolCallCleanStop` arm of [`script`] for the provenance.
    const ZERO_ARG_EVENTS: [(&str, &str); 7] = [
        (
            "message_start",
            r##"{"type":"message_start","message":{"model":"claude-haiku-5-5","id":"msg_011ChNQ3Tog5cJ6yjFuLDgND","type":"message","role":"assistant","content":[],"container":null,"stop_reason":null,"stop_sequence":null,"stop_details":null,"usage":{"input_tokens":485,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0},"output_tokens":11,"service_tier":"standard","inference_geo":"global","speed":"standard"},"diagnostics":null}      }"##,
        ),
        (
            "content_block_start",
            r##"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_01RJqBrxUZ8pUUbgZAKYM8T5","name":"get_current_time","input":{},"caller":{"type":"direct"}}     }"##,
        ),
        ("ping", r##"{"type": "ping"}"##),
        (
            "content_block_delta",
            r##"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":""}    }"##,
        ),
        (
            "content_block_stop",
            r##"{"type":"content_block_stop","index":0}"##,
        ),
        (
            "message_delta",
            r##"{"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null,"stop_details":null,"container":null},"usage":{"input_tokens":485,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":11,"output_tokens_details":{"thinking_tokens":0}}               }"##,
        ),
        ("message_stop", r##"{"type":"message_stop"  }"##),
    ];

    /// The one call of [`ZERO_ARG_EVENTS`]: the tool name and empty arguments.
    /// The wire sends one `partial_json` of `""`, which the floors read as
    /// `{}`.
    const ZERO_ARG_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: "get_current_time",
        args: "{}",
    }];

    /// The whole capture file, to check the script against.
    const ZERO_ARG_RAW: &[u8] = include_bytes!("../fixtures/anthropic/zero_arg_tool_call.raw");

    /// The seven events of `fixtures/anthropic/structured_zero_props.raw`, as
    /// `(event name, data payload)` pairs, byte for byte, in file order.
    /// Payloads keep any spaces before their closing `}`. See the
    /// `CancelOnItem` arm of [`script`] for the provenance.
    const STRUCTURED_EVENTS: [(&str, &str); 7] = [
        (
            "message_start",
            r##"{"type":"message_start","message":{"model":"claude-haiku-5-5","id":"msg_011Ci863rnNNKycjyKXfyucS","type":"message","role":"assistant","content":[],"container":null,"stop_reason":null,"stop_sequence":null,"stop_details":null,"usage":{"input_tokens":499,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0},"output_tokens":11,"service_tier":"standard","inference_geo":"global","speed":"standard"},"diagnostics":null}      }"##,
        ),
        (
            "content_block_start",
            r##"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_01JTp1EYD9rG4soiCLSHu3ZH","name":"__paigasus_structured_output__","input":{},"caller":{"type":"direct"}}               }"##,
        ),
        ("ping", r##"{"type": "ping"}"##),
        (
            "content_block_delta",
            r##"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":""}    }"##,
        ),
        (
            "content_block_stop",
            r##"{"type":"content_block_stop","index":0       }"##,
        ),
        (
            "message_delta",
            r##"{"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null,"stop_details":null,"container":null},"usage":{"input_tokens":499,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":11,"output_tokens_details":{"thinking_tokens":0}}              }"##,
        ),
        ("message_stop", r##"{"type":"message_stop"             }"##),
    ];

    /// The whole capture file, to check the script against.
    const STRUCTURED_RAW: &[u8] = include_bytes!("../fixtures/anthropic/structured_zero_props.raw");

    /// The capture of one tool call, which `ToolCallCleanStop` serves.
    const SINGLE_RAW: &[u8] = include_bytes!("../fixtures/anthropic/single_tool_call.raw");

    /// The one call of [`SINGLE_RAW`].
    const SINGLE_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: TOOL_NAME,
        args: "{\"city\": \"Berlin\"}",
    }];

    /// The capture of two tool calls, which `ParallelToolCallCleanStop`
    /// serves.
    const PARALLEL_RAW: &[u8] = include_bytes!("../fixtures/anthropic/parallel_tool_calls.raw");

    /// The two calls of [`PARALLEL_RAW`], in wire order.
    const PARALLEL_CALLS: &[ExpectedCall] = &[
        ExpectedCall {
            name: TOOL_NAME,
            args: "{\"city\": \"Berlin\"}",
        },
        ExpectedCall {
            name: TOOL_NAME,
            args: "{\"city\": \"Paris\"}",
        },
    ];

    /// One captured SSE frame: `event: {event}\ndata: {payload}\n\n`. The
    /// `event:` line is kept, as in the file.
    fn captured_frame(event: &str, payload: &str) -> Vec<u8> {
        format!("event: {event}\ndata: {payload}\n\n").into_bytes()
    }

    /// The scripted response for one scenario, or `None` for
    /// `FragmentedToolName` and `ErrorBeforeEndSentinel`, which this subject
    /// declines.
    ///
    /// Returning an `Option` rather than panicking on a declined scenario is
    /// what lets [`Anthropic::encodes_stop_reason`] call this for *every*
    /// scenario and measure the bytes — see `bedrock::script`'s doc for the
    /// same pattern.
    fn script(scenario: Scenario) -> Option<Script> {
        // The four-event opening every text scenario shares: message_start,
        // the text block's content_block_start, and two deltas — so a
        // cancellation can be gated *between* two `TokenDelta`s rather than
        // before the first one.
        let opening = || {
            vec![
                message_start(),
                content_block_start_text(),
                text_delta("Hel"),
                text_delta("lo"),
            ]
        };
        // The opening plus a completed block and a populated message_delta.
        // Deliberately stops short of `message_stop` — callers that want it
        // append it themselves — which is what lets `CancelAfterStopReason`
        // gate right after this prefix without ever having to include the
        // event it is gating in front of.
        let through_stop = || {
            let mut chunks = opening();
            chunks.push(content_block_stop());
            chunks.push(message_delta("end_turn", 5));
            chunks
        };

        // The full stream: through the populated `message_delta`, then
        // `message_stop`.
        let clean_stop = || {
            let mut chunks = through_stop();
            chunks.push(message_stop());
            chunks
        };

        let (chunks, gate_after, ending) = match scenario {
            // `fixtures/anthropic/structured_zero_props.raw`, CAPTURED from
            // the Anthropic Messages API (`https://api.anthropic.com/v1/messages`,
            // `anthropic-version: 2023-06-01`, `claude-haiku-5-5`) on
            // 2026-12-17 at 22:29:10 UTC, with a forced `tool_choice` on the
            // `__paigasus_structured_output__` tool, whose schema is an
            // object with no properties. The wire sent a `tool_use` block
            // for that tool, with one `input_json_delta` of
            // `partial_json: ""`. Seven events, in the
            // same order as the zero-argument capture.
            //
            // Edits made here: none to any payload. This script sends the
            // seven `event:` and `data:` payloads byte for byte
            // ([`STRUCTURED_EVENTS`]).
            //
            // The `{}` text and the `Finish` come from one
            // `consume(MessageStop)` call (`terminal_events` in
            // `crates/paigasus-helikon-providers-anthropic/src/stream.rs`).
            // The gate after the last chunk holds only the end of the body.
            Scenario::CancelOnItem => (
                STRUCTURED_EVENTS
                    .iter()
                    .map(|(event, payload)| captured_frame(event, payload))
                    .collect(),
                Some(7),
                Ending::Clean,
            ),
            // Full stream: deltas, then message_delta (stop reason + usage in
            // one event), then message_stop, then a clean end of body — every
            // event `text_only.txt` sends, not a prefix of it. `stop_reason`
            // and `usage.output_tokens` are pulled from the fixture
            // (`message_delta("end_turn", 5)`); `message_start`'s `id`/
            // `model` and the delta text are this module's own values, not
            // the fixture's `"msg_01"`/`"claude-sonnet-4-6"`/`"Hello"`/
            // `" world"`.
            Scenario::CleanStop => (clean_stop(), None, Ending::Clean),
            // The same bytes as `CleanStop`: the terminal event is
            // `message_stop`. Then the body is aborted. A TCP reset or a proxy
            // can cut the body after the last event. The turn is complete, so
            // the translator must not send the transport error. The stream
            // error gate (`gate_stream_error`) drops the cut after
            // `message_stop`. This depends on the one-poll abort deferral in
            // `script_frames`.
            Scenario::ErrorAfterTerminalEvent => (clean_stop(), None, Ending::Abort),
            // Declined: see the reason in `stream`.
            Scenario::ErrorBeforeEndSentinel => return None,
            // The exact SMA-531 shape: `message_delta` is observed, then the
            // body simply ends — no `message_stop` — so the translator's
            // buffered stop reason has to be flushed by the EOF path
            // (`MessageTranslator::finish`, called from `model.rs`'s
            // `None =>` arm). Matches `eof_after_message_delta.txt`'s event
            // sequence and `stop_reason`/`usage` values exactly; `id`/`model`
            // and delta text are this module's own values, same substitution
            // as `CleanStop` above.
            Scenario::TruncatedAfterStopReason => (through_stop(), None, Ending::Clean),
            // The body ends cleanly mid-generation: no `message_delta` ever
            // arrives, so no stop reason is ever observed. Envelope grounded
            // in `eof_mid_content_block.txt` (see the module doc's provenance
            // section for why the delta count itself is not transcribed).
            Scenario::TruncatedMidGeneration => (opening(), None, Ending::Clean),
            // Same prefix, but the connection is torn down without a
            // terminating chunk, so the client observes a transport error.
            // Prefix envelope grounded in `stream_error.txt`; see the module
            // doc's "Why `Ending::Abort`" section for why the fixture's own
            // in-band `error` frame is not transcribed into this script.
            Scenario::ErrorMidGeneration => (opening(), None, Ending::Abort),
            // The stop reason is buffered and *then* the body is aborted, so
            // the error path must not flush it as a `Finish`. Prefix envelope
            // grounded in `error_after_message_delta.txt`, through its own
            // `message_delta`; same note on `Ending::Abort` as above.
            Scenario::ErrorAfterStopReason => (through_stop(), None, Ending::Abort),
            // Three chunks go out — message_start, the text block's
            // content_block_start, and the first delta — and the server then
            // parks, holding the second delta back (`gate_after: Some(3)`
            // pauses *before* the chunk at index 3, per `server.rs`'s `feed`
            // loop). No `message_delta` anywhere in this script, so no stop
            // reason exists even after the gate releases.
            Scenario::CancelMidGeneration => (opening(), Some(3), Ending::Clean),
            // The stop reason AND its usage are both observed before the gate
            // — `message_delta` carries both in one event (see its doc), so
            // unlike `openai_chat`/`litellm` this scenario needs no *extra*
            // usage chunk appended for the gate to sit after.
            //
            // **This comment is the only guard for this scenario on this
            // subject.** The harness's own "at least one `Usage` observed"
            // floor (`assert_conforms`'s `floor_violation`) is VACUOUS here:
            // `message_start` above already emits a `Usage`
            // (`stream.rs`'s `MessageStart` arm), so that floor is satisfied
            // whether or not the gate sits in the right place — even a gate
            // placed before `message_delta` would still show a `Usage` from
            // `message_start`, and pass. `floor_violation`'s own doc records
            // this narrowing for `anthropic` explicitly.
            //
            // So the only thing standing between this scenario and silently
            // degrading into `CancelMidGeneration` under another name is
            // this: `gate_after` is a COUNT — `chunks.len()`, not a
            // hand-typed literal — read *after* `through_stop()` has pushed
            // `message_delta` onto `chunks`. That parks the server with
            // `message_delta` already sent and `message_stop` withheld
            // indefinitely, so cancellation truncates the stream strictly
            // after the stop reason was buffered.
            Scenario::CancelAfterStopReason => {
                let chunks = through_stop();
                let gate_after = chunks.len();
                (chunks, Some(gate_after), Ending::Clean)
            }
            // Declined — see `Anthropic::stream`.
            Scenario::FragmentedToolName => return None,
            // `fixtures/anthropic/single_tool_call.raw`, CAPTURED (see
            // `single_tool_call_script_is_the_capture`): one `get_weather`
            // call, then a `tool_use` stop reason. The script sends the file
            // unchanged, one SSE frame in each chunk.
            Scenario::ToolCallCleanStop => (captured_frames(SINGLE_RAW), None, Ending::Clean),
            // A signed thinking block at index 0, then one tool call at
            // index 1, then a `tool_use` stop reason. Event shapes are
            // transcribed from `thinking_text_tool_use.txt`: the thinking
            // `content_block_start` with `"thinking":"","signature":""`, a
            // `thinking_delta`, the `signature_delta` with the fake value
            // `SIG_FAKE_1`, and the `content_block_stop`. The fixture also
            // holds a text block between the thinking block and the tool call.
            // This script leaves that block out, so the tool call takes the
            // next index (1). The `tool_use` block start is that of
            // `tool_use_start_at`. The script also differs from the capture
            // in these ways: no `ping` event; one `thinking_delta`, not 15;
            // no `caller` key on the tool block. The four `input_json_delta`
            // values are the capture's own (`CAPTURED_ARGS`, lines 143-153),
            // at index 1 in place of 2. `message_start` and
            // `message_delta` use the HAND-AUTHORED `text_only.txt` keys,
            // not the capture's. The translator then emits a call-scoped
            // `ProviderData` position for the tool call, and assertion 8
            // checks it against the streamed call.
            Scenario::ThinkingToolCallCleanStop => {
                let mut chunks = vec![
                    message_start(),
                    thinking_start(),
                    thinking_delta("I need the weather."),
                    signature_delta("SIG_FAKE_1"),
                    content_block_stop(),
                    tool_use_start_at(1, TOOL_USE_ID, TOOL_NAME),
                ];
                chunks.extend(CAPTURED_ARGS.iter().map(|a| input_json_delta_at(1, a)));
                chunks.extend([
                    content_block_stop_at(1),
                    message_delta("tool_use", 18),
                    message_stop(),
                ]);
                (chunks, None, Ending::Clean)
            }
            // All of run C, `thinking_text_tool_use.txt` (the SMA-840 probe,
            // claude-sonnet-4-5; its signature is already replaced with
            // `SIG_FAKE_1` in the file). In wire order: `message_start`, the
            // thinking block at index 0 (start, 15 `thinking_delta`s, the
            // `signature_delta`, stop), the text block at index 1 (start, 12
            // `text_delta`s, stop), the `tool_use` block at index 2 (start, 4
            // `input_json_delta`s, the `CAPTURED_ARGS` values of lines 143-153,
            // stop), `message_delta` (`tool_use`),
            // `message_stop`. No delta is merged. The edits, all of them:
            //
            // 1. The `ping` event (lines 44-45) is dropped. The translator
            //    ignores it (`AnthropicEvent::Ping => {}`).
            // 2. Each payload is built with `json!`, so its key order and
            //    spacing can differ from the source. The keys and values are
            //    unchanged.
            // 3. The provenance header (lines 1-36) of the source file is not
            //    sent.
            Scenario::ReasoningCleanStop => {
                let mut chunks = vec![message_start_run_c(), thinking_start()];
                chunks.extend(RUN_C_THINKING.iter().map(|t| thinking_delta(t)));
                chunks.push(signature_delta("SIG_FAKE_1"));
                chunks.push(content_block_stop_at(0));
                chunks.push(content_block_start_text_at(1));
                chunks.extend(RUN_C_TEXT.iter().map(|t| text_delta_at(1, t)));
                chunks.push(content_block_stop_at(1));
                chunks.push(tool_use_start_with_caller_at(
                    2,
                    RUN_C_TOOL_USE_ID,
                    RUN_C_TOOL_NAME,
                ));
                chunks.extend(CAPTURED_ARGS.iter().map(|a| input_json_delta_at(2, a)));
                chunks.push(content_block_stop_at(2));
                chunks.push(message_delta_run_c());
                chunks.push(message_stop());
                (chunks, None, Ending::Clean)
            }
            // `fixtures/anthropic/parallel_tool_calls.raw`, CAPTURED (see
            // `parallel_script_is_the_capture`): two `get_weather` calls, one
            // after the other, then a `tool_use` stop reason. The script sends
            // the file unchanged, one SSE frame in each chunk.
            Scenario::ParallelToolCallCleanStop => {
                (captured_frames(PARALLEL_RAW), None, Ending::Clean)
            }
            // `fixtures/anthropic/zero_arg_tool_call.raw`, CAPTURED from the
            // Anthropic Messages API (`https://api.anthropic.com/v1/messages`,
            // `anthropic-version: 2023-06-01`, `claude-haiku-5-5`) on
            // 2026-11-24 at 20:38:59 UTC, with one zero-argument tool and a
            // forced `tool_choice`. The wire sent one `input_json_delta` with
            // `partial_json: ""`. The `content_block_start` carries
            // `"input":{}`, which the translator ignores. The floors read the
            // blank arguments as `{}`. Seven events: `message_start`,
            // `content_block_start`, `ping`, `content_block_delta`,
            // `content_block_stop`, `message_delta` and `message_stop`.
            //
            // Edits made here: none to any payload. This script sends the
            // seven `event:` and `data:` payloads byte for byte
            // ([`ZERO_ARG_EVENTS`]). Each pair becomes one frame that ends
            // with a blank line.
            Scenario::ZeroArgToolCallCleanStop => (
                ZERO_ARG_EVENTS
                    .iter()
                    .map(|(event, payload)| captured_frame(event, payload))
                    .collect(),
                None,
                Ending::Clean,
            ),
        };

        Some(Script {
            content_type: "text/event-stream",
            chunks,
            gate_after,
            ending,
        })
    }

    /// The request driven through `Model::invoke`.
    ///
    /// Each tool scenario offers the tool that its response calls, so that
    /// the exchange is coherent — a response returning `tool_use` for a
    /// request that offered no tools would not be a coherent exchange.
    /// `ToolCallCleanStop` and `ParallelToolCallCleanStop` send the tool and
    /// the user message of their captures. The model id and the other settings
    /// are this module's own. `ThinkingToolCallCleanStop` offers a weather tool
    /// with this module's own description. For `ReasoningCleanStop` the offered
    /// tool is run C's `lookup_city_code`. The request of run C is not in the
    /// repo, so only the tool name is taken from the capture.
    /// `FragmentedToolName` is declined and so never reaches this function.
    fn request(scenario: Scenario) -> ModelRequest {
        let text = match scenario {
            Scenario::ToolCallCleanStop => "What is the weather in Berlin?",
            Scenario::ParallelToolCallCleanStop => {
                "Get the weather in Berlin and the weather in Paris. Call the tool for both \
                 cities in one turn."
            }
            _ => "What is the weather in Paris?",
        };
        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text { text: text.into() }],
        }];
        if scenario == Scenario::ReasoningCleanStop {
            req.tools = vec![ToolDef::new(
                RUN_C_TOOL_NAME,
                "Return the internal code for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if matches!(
            scenario,
            Scenario::ToolCallCleanStop | Scenario::ParallelToolCallCleanStop
        ) {
            // The tool of both captures.
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Get the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if scenario == Scenario::ThinkingToolCallCleanStop {
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Look up the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if scenario == Scenario::ZeroArgToolCallCleanStop {
            // The tool and the forced choice of the capture.
            req.tools = vec![ToolDef::new(
                "get_current_time",
                "Return the current server time. Takes no arguments.",
                json!({ "type": "object", "properties": {} }),
            )];
            req.model_settings.tool_choice = Some(ToolChoice::Tool {
                name: "get_current_time".into(),
            });
        }
        if scenario == Scenario::CancelOnItem {
            // The structured output of the capture: an object with no
            // properties. No tools and no `tool_choice`.
            req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
                name: "empty_result".into(),
                schema: json!({ "type": "object", "properties": {} }),
                strict: false,
            });
        }
        req
    }

    /// Build a real `AnthropicModel` (Messages API) pointed at a local
    /// plain-HTTP endpoint.
    fn build_model_against(base_url: &str) -> AnthropicModel {
        AnthropicModel::messages(MODEL_ID)
            .api_key("sk-ant-conformance-test")
            .base_url(base_url)
            .build()
            .expect("anthropic model should build with an explicit api key and base url")
    }

    /// See the module-level docs on this file for the fixture provenance
    /// rules this subject follows.
    struct Anthropic;

    #[async_trait::async_trait]
    impl StreamUnderTest for Anthropic {
        fn name(&self) -> &'static str {
            "anthropic"
        }

        fn encodes_stop_reason(&self, scenario: Scenario) -> bool {
            // MEASURED from the bytes about to be served — deliberately not
            // `scenario.expects_stop_reason()`. See the crate's `declines`
            // module doc and `bedrock::encodes_stop_reason` for why that
            // restatement would make the harness's cross-check dead code.
            script(scenario)
                .map(|script| {
                    script
                        .chunks
                        .iter()
                        .any(|chunk| contains(chunk, STOP_REASON_MARKER))
                })
                .unwrap_or(false)
        }

        fn fixture_tool_name(&self) -> &'static str {
            TOOL_NAME
        }

        fn fixture_finish_reason(&self, scenario: Scenario) -> Option<FinishReason> {
            // Exhaustive on purpose, with no `_` arm — see
            // `bedrock::fixture_finish_reason` for why.
            match scenario {
                // The one `Finish` of the structured-output stream is not
                // read from a fixture field here.
                Scenario::CancelOnItem => None,
                // `"end_turn"` maps to `FinishReason::Stop`
                // (`stream.rs`'s `finish_or_error`). Both of these scenarios
                // reach a `Finish`: `CleanStop` through `message_stop`,
                // `TruncatedAfterStopReason` through the EOF flush.
                // `ErrorAfterTerminalEvent` has the `CleanStop` bytes, so it
                // also reaches a `Finish`.
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::ErrorAfterTerminalEvent => Some(FinishReason::Stop),
                // `"tool_use"` maps to `FinishReason::ToolCalls` when no
                // structured-output synthesis is in play.
                // Run C's `message_delta` carries `"tool_use"` too.
                Scenario::ToolCallCleanStop
                | Scenario::ThinkingToolCallCleanStop
                | Scenario::ParallelToolCallCleanStop
                | Scenario::ReasoningCleanStop
                | Scenario::ZeroArgToolCallCleanStop => Some(FinishReason::ToolCalls),
                // Truncated, errored and cancelled streams must withhold
                // `Finish` entirely.
                Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason => None,
                // Declined; never reached.
                Scenario::ErrorBeforeEndSentinel | Scenario::FragmentedToolName => None,
            }
        }

        fn fixture_channel_order(&self, scenario: Scenario) -> Option<&'static [Channel]> {
            // Exhaustive on purpose, with no `_` arm — see
            // `bedrock::fixture_finish_reason` for why.
            match scenario {
                // The stream has no text block before the synthesized `{}`.
                Scenario::CancelOnItem => None,
                // Read from run C (`thinking_text_tool_use.txt`): the thinking
                // block at index 0, the text block at index 1, the `tool_use`
                // block at index 2.
                Scenario::ReasoningCleanStop => {
                    Some(&[Channel::Reasoning, Channel::Text, Channel::Tool])
                }
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::ErrorAfterTerminalEvent
                | Scenario::ErrorBeforeEndSentinel
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason
                | Scenario::FragmentedToolName
                | Scenario::ToolCallCleanStop
                | Scenario::ThinkingToolCallCleanStop
                | Scenario::ParallelToolCallCleanStop
                | Scenario::ZeroArgToolCallCleanStop => None,
            }
        }

        fn fixture_calls(&self, scenario: Scenario) -> &'static [ExpectedCall] {
            // Exhaustive on purpose, with no `_` arm — see
            // `bedrock::fixture_finish_reason` for why.
            match scenario {
                // The `tool_use` block is the structured output, not a call.
                Scenario::CancelOnItem => &[],
                // Run C's one call (`thinking_text_tool_use.txt`, lines
                // 106-118).
                Scenario::ReasoningCleanStop => RUN_C_CALLS,
                // The one call of the zero-argument capture.
                Scenario::ZeroArgToolCallCleanStop => ZERO_ARG_CALLS,
                // The calls of the two tool-call captures.
                Scenario::ToolCallCleanStop => SINGLE_CALLS,
                Scenario::ParallelToolCallCleanStop => PARALLEL_CALLS,
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::ErrorAfterTerminalEvent
                | Scenario::ErrorBeforeEndSentinel
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason
                | Scenario::FragmentedToolName
                | Scenario::ThinkingToolCallCleanStop => &[],
            }
        }

        fn cancel_trigger(&self) -> Option<CancelTrigger> {
            // The `{}` text of the synthesized structured output is the
            // first non-blank token, and a `Finish` follows it.
            Some(CancelTrigger::FirstNonBlankToken)
        }

        async fn stream(&self, scenario: Scenario, cancel: CancellationToken) -> Outcome {
            // `message_stop` is the last event, so a cut before it is a cut
            // after the stop reason (SMA-898).
            if scenario == Scenario::ErrorBeforeEndSentinel {
                return Outcome::Declined("a cut before `message_stop` is `ErrorAfterStopReason`");
            }
            // The name is set once, whole, in the `content_block_start`
            // `tool_use` block. That is so in each committed fixture with a
            // `tool_use` block, including the three SMA-840 captures. No
            // `ContentBlockDelta` variant (`sse.rs`) has a name field.
            if scenario == Scenario::FragmentedToolName {
                return Outcome::Declined("name arrives whole in content_block_start");
            }
            let script =
                script(scenario).expect("a scenario this subject serves must have a script");
            let mut server = PacedServer::start(script).await;
            let gate = server.take_gate();
            let model = build_model_against(&server.base_url());

            let stream = model
                .invoke(request(scenario), cancel)
                .await
                .expect("anthropic invoke should reach the local paced server");

            Outcome::Served { stream, gate }
        }
    }

    /// Whether `haystack` contains `needle` as a contiguous byte run.
    /// Duplicated per subject module by design — see `bedrock::contains`.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// The soundness claim behind [`Anthropic::encodes_stop_reason`]'s
    /// substring scan: [`STOP_REASON_MARKER`] occurs in `message_delta`'s
    /// populated `stop_reason` and in no other hand-built frame —
    /// in particular, not in `message_start`, which carries a literal
    /// `"stop_reason":null` (see its doc comment), the Anthropic-specific
    /// pitfall the task brief calls out.
    /// `single_tool_call_script_is_the_capture` and
    /// `parallel_script_is_the_capture` check that their captured bodies have
    /// exactly one such frame each.
    ///
    /// This is also the only detector for `ErrorAfterStopReason` degrading
    /// into `ErrorMidGeneration`. Their `ModelEvent` streams are not
    /// literally identical today — both open with `message_start`, which
    /// always emits a `Usage` (`stream.rs`'s `MessageStart` arm), and
    /// `ErrorAfterStopReason` additionally observes a second `Usage` from
    /// `message_delta` that `ErrorMidGeneration` never sends — but neither
    /// `classify` nor `floor_violation` (`assert_conforms`'s two event-level
    /// checks) counts `Usage` events or otherwise distinguishes the two:
    /// both see "no `Finish`, one `Err`" and pass identically either way. So
    /// if `through_stop()` ever lost its `message_delta`, `ErrorAfterStopReason`
    /// would become indistinguishable from `ErrorMidGeneration` in every way
    /// the suite's event-level checks can see — this byte-level scan on the
    /// *script*, not the translated events, is what would still notice.
    #[test]
    fn scan_finds_only_a_populated_stop_reason() {
        assert!(
            contains(&message_delta("end_turn", 5), STOP_REASON_MARKER),
            "the message_delta frame must carry the marker, or the scan measures nothing"
        );
        assert!(
            contains(&message_delta_run_c(), STOP_REASON_MARKER),
            "run C's message_delta frame must carry the marker, or the scan measures nothing"
        );

        for (name, frame) in [
            ("message_start (stop_reason: null)", message_start()),
            ("content_block_start (text)", content_block_start_text()),
            ("content delta", text_delta("Hel")),
            ("content_block_stop", content_block_stop()),
            ("message_stop", message_stop()),
            (
                "tool_use start",
                tool_use_start_at(0, TOOL_USE_ID, TOOL_NAME),
            ),
            ("input_json_delta", input_json_delta_at(0, CAPTURED_ARGS[1])),
            (
                "zero-arg input_json_delta",
                captured_frame(ZERO_ARG_EVENTS[3].0, ZERO_ARG_EVENTS[3].1),
            ),
            ("thinking start", thinking_start()),
            ("thinking delta", thinking_delta("I need the weather.")),
            ("signature delta", signature_delta("SIG_FAKE_1")),
            (
                "run C message_start (stop_reason: null)",
                message_start_run_c(),
            ),
            ("text block start at 1", content_block_start_text_at(1)),
            ("text delta at 1", text_delta_at(1, "Paris")),
            (
                "run C tool_use start",
                tool_use_start_with_caller_at(2, RUN_C_TOOL_USE_ID, RUN_C_TOOL_NAME),
            ),
        ] {
            assert!(
                !contains(&frame, STOP_REASON_MARKER),
                "{name} contains the populated-stop_reason marker, so the scan would report a \
                 stop reason for scripts that encode none. In particular, message_start carries \
                 a literal \"stop_reason\":null, and the marker must not match that null value."
            );
        }
    }

    /// The `CancelOnItem` script is the capture, byte for byte.
    ///
    /// Provenance: CAPTURED from the Anthropic Messages API at
    /// `https://api.anthropic.com/v1/messages` with the header
    /// `anthropic-version: 2023-06-01`. The model is `claude-haiku-5-5`. The
    /// capture ran on 2026-12-17 at 22:29:10 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/anthropic/structured_zero_props.request.json`.
    /// The file is `fixtures/anthropic/structured_zero_props.raw`. It is 1405
    /// bytes. Its SHA-256 is
    /// `e47697ea25958199803071cb7e863d181a70e27b462dfd2350bacb16e5162b0e`.
    /// The file has no header, as in the SMA-860 `.raw` convention (see
    /// `.gitattributes`). The user message of this subject's request differs
    /// from the user message of the capture. The suite does not read the
    /// request body.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn structured_zero_props_script_is_the_capture_byte_for_byte() {
        let script = script(Scenario::CancelOnItem).expect("served");
        assert_eq!(script.chunks.len(), 7);
        assert_eq!(script.chunks.concat(), STRUCTURED_RAW);
    }

    /// `CancelOnItem` gates directly after the chunk that carries
    /// `message_stop`. Before that chunk, no chunk carries a `text_delta`,
    /// and each `input_json_delta` has an empty `partial_json`. So the first
    /// non-blank token is the `{}` text of the synthesized output.
    #[test]
    fn cancel_on_item_script_gates_after_the_trigger_chunk() {
        let gated = script(Scenario::CancelOnItem).expect("served");
        assert_eq!(gated.ending, Ending::Clean);
        let i = gated
            .chunks
            .iter()
            .position(|c| contains(c, b"\"type\":\"message_stop\""))
            .expect("the trigger's event is in the script");
        assert_eq!(gated.gate_after, Some(i + 1));
        for chunk in &gated.chunks[..i] {
            assert!(!contains(chunk, b"text_delta"));
            if contains(chunk, b"partial_json") {
                assert!(contains(chunk, b"\"partial_json\":\"\""));
            }
        }
    }

    /// The script is the capture, byte for byte.
    ///
    /// Provenance: CAPTURED from the Anthropic Messages API at
    /// `https://api.anthropic.com/v1/messages` with the header
    /// `anthropic-version: 2023-06-01`. The model is `claude-haiku-5-5`. The
    /// capture ran on 2026-11-24 at 20:38:59 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/anthropic/zero_arg_tool_call.request.json`.
    /// The file is `fixtures/anthropic/zero_arg_tool_call.raw`. It is 1364 bytes. Its
    /// SHA-256 is
    /// `b6114d956d7d80a6b315fcd2f6866fff8c776e9ebbed846c8ab7ccf9093dd86e`.
    /// Finding: the wire sends one `input_json_delta` with `partial_json: ""`.
    /// The `content_block_start` carries `"input":{}`.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn zero_arg_script_is_the_capture_byte_for_byte() {
        let script = script(Scenario::ZeroArgToolCallCleanStop).expect("served");
        assert_eq!(script.chunks.len(), 7);
        assert_eq!(script.chunks.concat(), ZERO_ARG_RAW);
    }

    /// The script is the capture: the frames of the file, with the `event:`
    /// lines.
    ///
    /// Provenance: CAPTURED from the Anthropic Messages API at
    /// `https://api.anthropic.com/v1/messages` with the header
    /// `anthropic-version: 2023-06-01`. The model is `claude-haiku-5-5`. The
    /// capture ran on 2026-12-28 at 19:55:03 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/anthropic/single_tool_call.request.json`.
    /// The file is `fixtures/anthropic/single_tool_call.raw`. It is 1794
    /// bytes. Its SHA-256 is
    /// `68d0a4e7f256859a670ebb4936dc1c394ab8bb2ed28c37d646337d7fa0d8dc72`.
    /// No test checks the SHA-256. The file has no header, as in the SMA-860
    /// `.raw` convention (see `.gitattributes`).
    ///
    /// Finding: the stream has one `get_weather` call, at block index 0. The
    /// call is a block start, one empty `input_json_delta`, three fragments
    /// and a block stop. One `ping` comes after the block start.
    ///
    /// The script reads the file, so the comparison of the joined chunks with
    /// the file cannot fail today. It protects against a later change of the
    /// script source.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn single_tool_call_script_is_the_capture() {
        assert_eq!(SINGLE_RAW.len(), 1794);
        let script = script(Scenario::ToolCallCleanStop).expect("served");
        assert_eq!(script.ending, Ending::Clean);
        assert_eq!(script.gate_after, None);
        assert_eq!(script.chunks.len(), 10);
        assert_eq!(script.chunks.concat(), SINGLE_RAW);
        let stops = script
            .chunks
            .iter()
            .filter(|c| contains(c, STOP_REASON_MARKER))
            .count();
        assert_eq!(stops, 1);
    }

    /// The script is the capture: the frames of the file, with the `event:`
    /// lines.
    ///
    /// Provenance: CAPTURED from the Anthropic Messages API at
    /// `https://api.anthropic.com/v1/messages` with the header
    /// `anthropic-version: 2023-06-01`. The model is `claude-haiku-5-5`. The
    /// capture ran on 2026-12-28 at 19:55:04 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/anthropic/parallel_tool_calls.request.json`.
    /// The file is `fixtures/anthropic/parallel_tool_calls.raw`. It is 2637
    /// bytes. Its SHA-256 is
    /// `4734abe9376f5862b7b8d7058bd8017442eefc9d57a12b28e8151555d5745b0a`.
    /// No test checks the SHA-256. The file has no header, as in the SMA-860
    /// `.raw` convention (see `.gitattributes`).
    ///
    /// Finding: the stream has two `get_weather` calls, at block index 0 and 1.
    /// Each call is a block start, one empty `input_json_delta`, three
    /// fragments and a block stop. The first call is complete before the second
    /// call starts. One `ping` comes after the first block start.
    ///
    /// The script reads the file, so the comparison of the joined chunks with
    /// the file cannot fail today. It protects against a later change of the
    /// script source.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn parallel_script_is_the_capture() {
        assert_eq!(PARALLEL_RAW.len(), 2637);
        let script = script(Scenario::ParallelToolCallCleanStop).expect("served");
        assert_eq!(script.ending, Ending::Clean);
        assert_eq!(script.gate_after, None);
        assert_eq!(script.chunks.len(), 16);
        assert_eq!(script.chunks.concat(), PARALLEL_RAW);
        let stops = script
            .chunks
            .iter()
            .filter(|c| contains(c, STOP_REASON_MARKER))
            .count();
        assert_eq!(stops, 1);

        let indexes: Vec<u64> = script
            .chunks
            .iter()
            .filter_map(|chunk| captured_json(chunk))
            .filter(|value| {
                value["type"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("content_block_"))
            })
            .map(|value| {
                value["index"]
                    .as_u64()
                    .expect("a content_block event has an index")
            })
            .collect();
        assert_calls_in_sequence(&indexes);
    }

    /// `ErrorAfterTerminalEvent` sends the `CleanStop` bytes and then aborts.
    /// With `Ending::Clean` the scenario would pass without a cut.
    #[test]
    fn error_after_terminal_event_script_cuts_after_the_turn() {
        let cut = script(Scenario::ErrorAfterTerminalEvent).expect("served");
        assert_eq!(cut.ending, Ending::Abort);
        assert_eq!(cut.gate_after, None);
        assert_eq!(cut.chunks, script(Scenario::CleanStop).unwrap().chunks);
    }

    #[tokio::test]
    async fn conforms() {
        assert_conforms(&Anthropic).await;
    }
}

/// The `Model::invoke` stream contract, checked against the Gemini
/// `streamGenerateContent` (SSE) backend.
///
/// This is the one subject in this suite whose driver has **two distinct
/// terminal arms**: `model.rs`'s event loop flushes `translator.finish()` from
/// both a `[DONE]` sentinel arm and a bare-EOF arm
/// (the `None` arm and the `[DONE]` check in the stream loop of
/// `crates/paigasus-helikon-providers-gemini/src/model.rs`). `S2`
/// (`TruncatedAfterStopReason`) is what makes that non-vacuous: `CleanStop`
/// below ends with `[DONE]`, `TruncatedAfterStopReason` ends at bare EOF with
/// no `[DONE]` anywhere in its script, and Step 4 of this subject's
/// registration proved by mutation that disabling one arm fails exactly one of
/// the two scenarios while leaving the other green — see the task report for
/// the recorded result. Since SMA-898, the transport-error arm also flushes,
/// after a complete turn (`ErrorAfterTerminalEvent`).
///
/// # Fixture provenance
///
/// The SSE this module draws from lives in two places: inline in
/// `crates/paigasus-helikon-providers-gemini/tests/gemini_streaming.rs`, and,
/// for the tool-call shape, in this module's own doc comments (see "Live
/// capture" below). Every envelope shape is transcribed from one of these,
/// cited on the helper that builds it. The Gemini crate also has a fixture
/// directory since SMA-827 (PR #373): `tests/fixtures/parallel_signed.sse`,
/// CAPTURED (gemini-3.8-flash, 2026-11-20). No helper here is drawn from it.
///
/// - `crates/paigasus-helikon-providers-gemini/tests/gemini_streaming.rs:67-69`
///   (`truncated_stream_no_finish`) — HAND-AUTHORED, source not recorded
///   (SMA-449, PR #122). Grounds the SCRIPT shape of
///   `TruncatedMidGeneration` (one delta, then EOF, no `finishReason`).
/// - `crates/paigasus-helikon-providers-gemini/tests/gemini_streaming.rs:90-95`
///   (`multi_chunk_usage_emits_usage_per_chunk`) — HAND-AUTHORED, source not
///   recorded (SMA-449, PR #122). Both of its two chunks
///   carry `usageMetadata`, including the first, which has no `finishReason`.
///   Grounds [`text_delta`]'s per-chunk usage and, together with `:42`
///   (`text_then_finish`, also HAND-AUTHORED), [`stop_chunk`]'s combined
///   text+`finishReason`+`usageMetadata` event.
/// - `crates/paigasus-helikon-providers-gemini/tests/fixtures/parallel_signed.sse`
///   — "Capture 1" of the SMA-827 design
///   (`docs/superpowers/specs/2026-11-20-sma-827-gemini-thought-signatures-design.md:299`).
///   `ParallelToolCallCleanStop` sends all four of its payloads byte for byte
///   ([`PARALLEL_SIGNED`]); the script arm lists the edits.
/// - `tests/provider-stream-conformance/fixtures/gemini/zero_arg_tool_call.raw`
///   — CAPTURED (gemini-3.8-flash, 2026-11-24). `ZeroArgToolCallCleanStop`
///   sends both of its payloads byte for byte ([`ZERO_ARG_CHUNKS`]), with CRLF
///   frame endings.
///
/// # Live capture — `ToolCallCleanStop`
///
/// Label: CAPTURED (gemini-3.6-flash, 2026-08-20). This is not the capture in
/// `parallel_signed.sse`.
///
/// When this subject was registered, the `functionCall` shape had no
/// `tests/`-level capture anywhere else in the repo (a subject-registration
/// review confirmed this and ruled that the
/// `bedrock`-style "derive from the translator's own unit tests" fallback
/// this module originally used does not transfer here — see the task report's
/// appended fix-report section for the full account of that ruling). Sven
/// captured a real streaming turn to settle it:
///
/// ```text
/// CAPTURED against the real Gemini Developer API, `streamGenerateContent?alt=sse`,
/// model `gemini-3.6-flash`, 2026-08-20. Prompt offered one `get_weather(city)`
/// tool; the model called it. Two SSE events, verbatim structure (the
/// `thoughtSignature` value is a ~700-character opaque base64 blob, elided
/// below to `<elided>`; every other key and value is exactly as captured):
///
/// data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"get_weather",
///   "args":{"city":"Berlin"},"id":"call_1285087"},"thoughtSignature":"<elided>"}],
///   "role":"model"},"index":0}],"usageMetadata":{"promptTokenCount":58,
///   "candidatesTokenCount":16,"totalTokenCount":150,"promptTokensDetails":
///   [{"modality":"TEXT","tokenCount":58}],"thoughtsTokenCount":76,
///   "serviceTier":"standard"},"modelVersion":"gemini-3.6-flash",
///   "responseId":"tR-HasqFGurtxN8PrpzvwAw"}
///
/// data: {"candidates":[{"content":{"parts":[{"text":""}],"role":"model"},
///   "finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":58,
///   "candidatesTokenCount":16,"totalTokenCount":150,"promptTokensDetails":
///   [{"modality":"TEXT","tokenCount":58}],"thoughtsTokenCount":76,
///   "serviceTier":"standard"},"modelVersion":"gemini-3.6-flash",
///   "responseId":"tR-HasqFGurtxN8PrpzvwAw"}
///
/// Body ended at bare EOF — no `[DONE]` sentinel in this capture.
/// ```
///
/// SMA-827 (PR #373) later added a second capture with `functionCall` parts,
/// `parallel_signed.sse`. It agrees with points 1-3 below: each call has an
/// `id`, `"STOP"` arrives on a separate last chunk with
/// `"parts":[{"text":""}]`, and `thoughtSignature` is a sibling of
/// `functionCall`.
///
/// This settles the question the module previously flagged as open:
///
/// 1. **`functionCall.id` IS present in real traffic** —
///    `"id":"call_1285087"`. `stream.rs`'s `fc_{index}` synthesis
///    (`stream.rs:42-46`) is a fallback for the case a chunk omits it, not the
///    common path for this model. [`tool_call_chunk`] scripts `id` as present,
///    now capture-verified rather than merely plausible.
/// 2. **The `functionCall` chunk carries no `finishReason`.** `"STOP"` arrives
///    on a *separate, later* chunk, alongside an empty text part
///    (`"parts":[{"text":""}]`) — not the empty-`content` shape this module
///    guessed at before the capture existed. [`stop_chunk`] (already used for
///    the text scenarios) reproduces this part shape when called with
///    `text: ""` (it drops `role`, `index`, `modelVersion` and `responseId`,
///    and trims `usageMetadata`), so `ToolCallCleanStop`'s second chunk
///    reuses it directly rather than needing its own helper — see
///    [`stop_chunk`]'s doc.
/// 3. **`thoughtSignature` is a real field**, a sibling of `functionCall`
///    inside the `Part` object (not nested inside `functionCall` itself).
///    `sse.rs`'s `Part` struct has no `deny_unknown_fields` attribute (checked:
///    none of `sse.rs`'s structs do), so an unrecognised key is silently
///    ignored by serde rather than rejected — [`tool_call_chunk`] keeps this
///    field, both for fidelity to the capture and because its presence is a
///    small, free regression check that a real-world extra field does not
///    break parsing. Its value is a short synthetic placeholder, not the
///    captured ~700-character blob — nothing under test inspects its content
///    or length, only that the key is present with some string value,
///    matching this module's established "arbitrary content over a grounded
///    envelope" convention (e.g. [`text_delta`]'s "Hel"/"lo").
///
/// # `usageMetadata` appears on every chunk — corrected from an earlier draft
///
/// **This module previously confined `usageMetadata` to the stop-reason
/// chunk alone**, specifically so the harness's "at least one `Usage`
/// observed" floor for `CancelAfterStopReason` would be non-vacuous. The live
/// capture above contradicts that shape directly: its first chunk carries
/// `usageMetadata` despite having no `finishReason` at all.
/// `parallel_signed.sse` shows the same: each of its four chunks carries
/// `usageMetadata`. So do both chunks of `zero_arg_tool_call.raw`. In all three recorded captures, usage is on every chunk, not
/// only the terminal one. `multi_chunk_usage_emits_usage_per_chunk`'s first
/// chunk (already cited above) has the same shape, but it is HAND-AUTHORED
/// and is not evidence of wire behaviour. [`text_delta`] now sets
/// `usageMetadata` on every call, matching the captures.
///
/// **Consequence, accepted rather than fought:** the `CancelAfterStopReason`
/// floor is now vacuous for this subject, the same way it already is for
/// `anthropic` (whose `message_start` emits `Usage` unconditionally) — a gate
/// placed anywhere in this script, even before `stop_chunk`, would still show
/// a `Usage` from the first `text_delta` and pass the floor trivially. The
/// guarantee that this scenario is genuinely testing cancellation *after* the
/// stop reason was buffered therefore comes entirely from the fixture's own
/// provenance — `gate_after` being a *count* read after `through_stop()` has
/// pushed `stop_chunk` — documented at the scenario site in `script`, not
/// from the harness floor. See that match arm's comment, and `anthropic`'s
/// `CancelAfterStopReason` arm for the same gate-placement technique against
/// the same shape of floor-vacuity narrowing (message-level, not chunk-level,
/// since anthropic's unconditional `Usage` comes from one event —
/// `message_start` — rather than every chunk).
///
/// # A cut after the last chunk completes the turn
///
/// This wire has no terminal event. The chunk with the stop reason and the
/// usage is the last chunk. The SMA-898 probe of 2026-12-28 showed this in 81
/// of 81 turns on three models, on the Developer API
/// (`docs/superpowers/specs/2026-12-28-sma-898-cut-after-last-data-chunk-design.md`).
/// So the driver reads a cut after that chunk as the end of the turn:
/// `ErrorAfterTerminalEvent` ends with `Finish` and no `Err`.
///
/// The script of that scenario has the bytes of `TruncatedAfterStopReason`,
/// and then the body is aborted.
///
/// # Why `ErrorAfterStopReason` is declined
///
/// The stop reason and the usage are on the same chunk. So no point exists
/// where the stop reason came and the turn is not complete. The crate's
/// `cut_body_wire.rs` tests a stop reason with no usage.
///
/// # Why `FragmentedToolName` is declined
///
/// `StreamTranslator::consume`'s `functionCall` arm (`stream.rs:40-52`) reads
/// the whole `name` out of one `Part` in one event — there is no second event
/// a name fragment could arrive on, the same reason `bedrock` and `anthropic`
/// decline this scenario. The pinned reason,
/// `"name arrives whole in functionCall"`, is asserted verbatim against
/// `DECLINED` in `declines.rs`.
mod gemini {
    use super::*;
    use paigasus_helikon_providers_gemini::GeminiModel;

    /// The model id `build_model_against` requests. Uses the id the crate
    /// docs name. `PacedServer` ignores the request, so this id only has to be
    /// one the crate accepts. It is independent of the model the live capture
    /// happened to be taken against (`gemini-3.6-flash` — see the module doc's
    /// "Live capture" section).
    const MODEL_ID: &str = "gemini-3.8-flash";

    /// The tool name every tool-call fixture declares.
    const TOOL_NAME: &str = "get_weather";

    /// `id` for the single tool call in the tool fixture. The live capture
    /// (module doc, "Live capture") confirms real traffic sends a
    /// `functionCall.id`, settling that this key belongs in the fixture at
    /// all — but this specific value is not claimed to match any real id
    /// format (the capture's was `"call_1285087"`), and nothing under test
    /// inspects it. Fixed purely so failure output is stable and greppable.
    const TOOL_CALL_ID: &str = "fc_conformance_0";

    /// Synthetic stand-in for the real `thoughtSignature` value. See the
    /// module doc's "Live capture" point 3 for why the field is kept but its
    /// content is not.
    const THOUGHT_SIGNATURE: &str = "thoughtsig_conformance_0";

    /// The substrings of which one appears in a chunk if and only if it
    /// carries a *populated* `finishReason`. There are two forms: the compact
    /// one that `json!` writes, and the spaced one that Capture 1 writes
    /// (`"finishReason": "STOP"`), which `ParallelToolCallCleanStop` sends
    /// byte for byte.
    ///
    /// Unlike `openai_chat`/`litellm`, Gemini has no explicit-`null` pitfall to
    /// exclude: `Candidate::finish_reason` (`sse.rs:23`) is `#[serde(default)]`
    /// `Option<String>`, so an ordinary content chunk omits the key entirely
    /// rather than nulling it (see [`text_delta`]). The marker still scans for
    /// the opening quote of a *string* value, matching the task brief's
    /// instruction and the sibling subjects' convention.
    /// `scan_finds_only_a_populated_finish_reason` is the guard that keeps
    /// this true against an ordinary content-only chunk.
    const FINISH_REASON_MARKERS: [&[u8]; 2] = [b"\"finishReason\":\"", b"\"finishReason\": \""];

    /// Whether `chunk` contains one of [`FINISH_REASON_MARKERS`].
    fn has_finish_reason(chunk: &[u8]) -> bool {
        FINISH_REASON_MARKERS
            .iter()
            .any(|marker| contains(chunk, marker))
    }

    /// The four `data:` payloads of `parallel_signed.sse`
    /// (`crates/paigasus-helikon-providers-gemini/tests/fixtures/`, lines 1,
    /// 3, 5 and 7), byte for byte. See the `ParallelToolCallCleanStop` arm of
    /// [`script`] for the provenance and the edits.
    const PARALLEL_SIGNED: [&str; 4] = [
        r#"{"candidates": [{"content": {"parts": [{"functionCall": {"name": "search","args": {"q": "cats"},"id": "call_16945647804962170957"},"thoughtSignature":"SIG_A"}],"role": "model"},"index": 0}],"usageMetadata": {"promptTokenCount": 109,"candidatesTokenCount": 14,"totalTokenCount": 291,"promptTokensDetails": [{"modality": "TEXT","tokenCount": 109}],"thoughtsTokenCount": 168,"serviceTier": "standard"},"modelVersion": "gemini-3.8-flash","responseId": "YM4Aa9-2PNSckdUP3pjG4AY"}"#,
        r#"{"candidates": [{"content": {"parts": [{"functionCall": {"name": "weather","args": {"city": "Paris"},"id": "call_16945647804962169654"}}],"role": "model"},"index": 0}],"usageMetadata": {"promptTokenCount": 109,"candidatesTokenCount": 28,"totalTokenCount": 305,"promptTokensDetails": [{"modality": "TEXT","tokenCount": 109}],"thoughtsTokenCount": 168,"serviceTier": "standard"},"modelVersion": "gemini-3.8-flash","responseId": "YM4Aa9-2PNSckdUP3pjG4AY"}"#,
        r#"{"candidates": [{"content": {"parts": [{"functionCall": {"name": "weather","args": {"city": "Rome"},"id": "call_16945647804962169841"}}],"role": "model"},"index": 0}],"usageMetadata": {"promptTokenCount": 109,"candidatesTokenCount": 42,"totalTokenCount": 319,"promptTokensDetails": [{"modality": "TEXT","tokenCount": 109}],"thoughtsTokenCount": 168,"serviceTier": "standard"},"modelVersion": "gemini-3.8-flash","responseId": "YM4Aa9-2PNSckdUP3pjG4AY"}"#,
        r#"{"candidates": [{"content": {"parts": [{"text": ""}],"role": "model"},"finishReason": "STOP","index": 0}],"usageMetadata": {"promptTokenCount": 109,"candidatesTokenCount": 42,"totalTokenCount": 319,"promptTokensDetails": [{"modality": "TEXT","tokenCount": 109}],"thoughtsTokenCount": 168,"serviceTier": "standard"},"modelVersion": "gemini-3.8-flash","responseId": "YM4Aa9-2PNSckdUP3pjG4AY"}"#,
    ];

    /// The calls of [`PARALLEL_SIGNED`], in wire order, with the arguments
    /// exactly as captured.
    const PARALLEL_CALLS: &[ExpectedCall] = &[
        ExpectedCall {
            name: "search",
            args: r#"{"q": "cats"}"#,
        },
        ExpectedCall {
            name: "weather",
            args: r#"{"city": "Paris"}"#,
        },
        ExpectedCall {
            name: "weather",
            args: r#"{"city": "Rome"}"#,
        },
    ];

    /// One SSE frame around a captured payload, sent byte for byte:
    /// `data: {payload}\n\n`.
    fn captured_frame(payload: &str) -> Vec<u8> {
        format!("data: {payload}\n\n").into_bytes()
    }

    /// One SSE frame around a payload of `zero_arg_tool_call.raw`, sent byte
    /// for byte: `data: {payload}\r\n\r\n`. That capture has CRLF line
    /// endings on the wire.
    fn captured_frame_crlf(payload: &str) -> Vec<u8> {
        format!("data: {payload}\r\n\r\n").into_bytes()
    }

    /// The two `data:` payloads of `fixtures/gemini/zero_arg_tool_call.raw`,
    /// byte for byte, in file order. The first keeps its real
    /// `thoughtSignature`. See the `ZeroArgToolCallCleanStop` arm of [`script`]
    /// for the provenance.
    const ZERO_ARG_CHUNKS: [&str; 2] = [
        r##"{"candidates": [{"content": {"parts": [{"functionCall": {"name": "get_current_time","args": {},"id": "call_15312425021673810944"},"thoughtSignature": "EvsCCvgCAWkUfRN4KWAsTtHg7IyaigsGASIrvbzyixovA+E9Y8pnO095GcTFcaNlKEXY5BqWZ0c1jBr+pb8s9TD0MQPcyPGSfn9SmnEVVO4e7Vul2wJRYPsEvBDxs6YjgcUAeeolbaBfk2He9U3aworlN6hxNnxCq+1ZcTJMIF0EbMd9W1sDIc95A9GAKAr0Av0BNwAX8RS9xvsv2sXv8mwSx2Rns2Oj7tNfnwp0C7Jk6OT8Y6x7yeZA9F0aL6FK4mJG2tN4Ft8jAHAJkj1/TOiTcvIdfc7sJc4H864lYnW88k+jrTwYkKzM3L9aJ7bfyhdc9taOyUTNMK+AL14GxlPvDTMWgi2Ez6IVURMUmgzS7sMcgwd8HJnDeFQT+7yFwjDRt+yFkJryNa3PalvCvvIPBCJWEqF4TjuSuQoK4LSio634kCp41xZZjkkZN0NJ1BPCeko8yjeW390rJyfJBs1ceiFIMAD/ek+ralcNR3wg47AZEhM01lkq+cwuLw=="}],"role": "model"},"index": 0}],"usageMetadata": {"promptTokenCount": 39,"candidatesTokenCount": 12,"totalTokenCount": 99,"promptTokensDetails": [{"modality": "TEXT","tokenCount": 39}],"thoughtsTokenCount": 48,"serviceTier": "standard"},"modelVersion": "gemini-3.8-flash","responseId": "P_4Fa_fCD-qG28oPjou6gAQ"}"##,
        r##"{"candidates": [{"content": {"parts": [{"text": ""}],"role": "model"},"finishReason": "STOP","index": 0}],"usageMetadata": {"promptTokenCount": 39,"candidatesTokenCount": 12,"totalTokenCount": 99,"promptTokensDetails": [{"modality": "TEXT","tokenCount": 39}],"thoughtsTokenCount": 48,"serviceTier": "standard"},"modelVersion": "gemini-3.8-flash","responseId": "P_4Fa_fCD-qG28oPjou6gAQ"}"##,
    ];

    /// The one call of [`ZERO_ARG_CHUNKS`]: the tool name and empty arguments.
    /// The wire sends `"args": {}`, not a missing `args`.
    const ZERO_ARG_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: "get_current_time",
        args: "{}",
    }];

    /// The whole capture file, to check the script against.
    const ZERO_ARG_RAW: &[u8] = include_bytes!("../fixtures/gemini/zero_arg_tool_call.raw");

    /// One SSE frame: `data: {payload}\n\n`. All three recorded Gemini captures
    /// (the module doc's "Live capture", `parallel_signed.sse` and
    /// `zero_arg_tool_call.raw`) have bare
    /// `data:` frames with no `event:` line, and so does every inline body
    /// cited above.
    fn frame(payload: serde_json::Value) -> Vec<u8> {
        format!("data: {payload}\n\n").into_bytes()
    }

    /// One text delta, carrying `usageMetadata`. Matches
    /// `multi_chunk_usage_emits_usage_per_chunk`'s first chunk
    /// (`crates/paigasus-helikon-providers-gemini/tests/gemini_streaming.rs:91-92`,
    /// HAND-AUTHORED): a content-only candidate (no `finishReason`) with
    /// `usageMetadata` as a top-level sibling of `candidates` — see the module
    /// doc's "`usageMetadata`
    /// appears on every chunk" section for why this replaced an earlier,
    /// usage-free version of this helper.
    fn text_delta(text: &str, prompt_tokens: u32, candidates_tokens: u32) -> Vec<u8> {
        frame(json!({
            "candidates": [{
                "content": { "parts": [ { "text": text } ] }
            }],
            "usageMetadata": {
                "promptTokenCount": prompt_tokens,
                "candidatesTokenCount": candidates_tokens
            }
        }))
    }

    /// A chunk carrying a `content.parts` text part, a populated
    /// `finishReason`, AND `usageMetadata` in the SAME event — Gemini's
    /// defining shape (task brief point 2): there is no separate trailing
    /// usage event the way there is for `openai_chat`/`litellm`. Both
    /// recorded captures show the same: usage rides on each chunk (module doc,
    /// "`usageMetadata` appears on every chunk"). Matches
    /// `gemini_streaming.rs`'s `text_then_finish` fixture (`:42`) and
    /// `multi_chunk_usage_emits_usage_per_chunk`'s second chunk (`:93-94`)
    /// when called with non-empty `text`. Both bodies are HAND-AUTHORED.
    ///
    /// Called with `text: ""` this is ALSO the shape `ToolCallCleanStop`'s
    /// terminal chunk needs — the live capture (module doc, "Live capture"
    /// point 2) shows the stop-reason chunk after a tool call carries an
    /// *empty* text part (`"parts":[{"text":""}]`), not an absent `content`
    /// key, which is exactly what this helper already produces for
    /// `text: ""`. Reusing it here rather than adding a second, near-identical
    /// helper is itself grounded by the capture, not merely convenient.
    fn stop_chunk(text: &str, reason: &str, prompt_tokens: u32, candidates_tokens: u32) -> Vec<u8> {
        frame(json!({
            "candidates": [{
                "content": { "parts": [ { "text": text } ] },
                "finishReason": reason
            }],
            "usageMetadata": {
                "promptTokenCount": prompt_tokens,
                "candidatesTokenCount": candidates_tokens
            }
        }))
    }

    /// The `[DONE]` sentinel `model.rs`'s driver compares against verbatim
    /// (`event.data == "[DONE]"`,
    /// the `[DONE]` check in `crates/paigasus-helikon-providers-gemini/src/model.rs`).
    /// Synthetic, not captured.
    ///
    /// No committed fixture anywhere in the repo exercises this arm — a
    /// repo-wide grep for the literal string `[DONE]` under
    /// `crates/paigasus-helikon-providers-gemini/` turns up only the driver's
    /// own comparison and a header note in `parallel_signed.sse` (which says
    /// the file has no `[DONE]` line), never a captured or scripted SSE
    /// frame, and the live capture (module doc, "Live capture") itself ended
    /// at bare EOF with no `[DONE]` either. `CleanStop` below is the first
    /// thing in this codebase that ever sends Gemini a `[DONE]` sentinel and
    /// checks what the driver does with it. Grounded directly in the driver's
    /// own string comparison rather than a capture; the bytes are the same
    /// `data: [DONE]\n\n`
    /// terminator `openai_chat` and `litellm` send, since `model.rs` checks
    /// nothing about the frame besides its `data` field.
    fn done() -> Vec<u8> {
        b"data: [DONE]\n\n".to_vec()
    }

    /// `id`, the whole function `name`, the whole argument JSON, and
    /// `thoughtSignature`, all in one `functionCall` part, plus
    /// `usageMetadata`. In all three recorded captures each `functionCall` part
    /// arrives whole in one chunk, and the translator reads it from one part
    /// (see the module doc's "why `FragmentedToolName` is declined" section).
    ///
    /// # Provenance
    ///
    /// Transcribed from the live capture (module doc, "Live capture"
    /// section) — `id`/`name`/`args`/`thoughtSignature` keys and their
    /// nesting match the captured bytes exactly (`thoughtSignature`'s VALUE
    /// is a short synthetic placeholder, not the captured blob — see
    /// [`THOUGHT_SIGNATURE`]). No `finishReason` key, matching the capture's
    /// first chunk. `sse.rs`'s `Part`/`FunctionCall` structs
    /// (`#[serde(rename_all = "camelCase")]`) independently confirm the wire
    /// key is `functionCall` and its modelled fields are `id`/`name`/`args`.
    ///
    /// Changed from the capture: drops `index`, `role`, `modelVersion` and
    /// `responseId`, and trims `usageMetadata` to two counts.
    fn tool_call_chunk(
        call_id: &str,
        name: &str,
        args: serde_json::Value,
        prompt_tokens: u32,
        candidates_tokens: u32,
    ) -> Vec<u8> {
        frame(json!({
            "candidates": [{
                "content": { "parts": [
                    {
                        "functionCall": { "name": name, "args": args, "id": call_id },
                        "thoughtSignature": THOUGHT_SIGNATURE
                    }
                ] }
            }],
            "usageMetadata": {
                "promptTokenCount": prompt_tokens,
                "candidatesTokenCount": candidates_tokens
            }
        }))
    }

    /// The scripted response for one scenario, or `None` for a scenario that
    /// this subject declines.
    ///
    /// Returning an `Option` rather than panicking on the declined scenarios
    /// is what lets [`Gemini::encodes_stop_reason`] call this for *every*
    /// scenario and measure the bytes — see `bedrock::script`'s doc for the
    /// same pattern.
    fn script(scenario: Scenario) -> Option<Script> {
        // The two-delta opening every text scenario shares. Both deltas carry
        // `usageMetadata` — see the module doc's "`usageMetadata` appears on
        // every chunk" section for why. Numbers match
        // `multi_chunk_usage_emits_usage_per_chunk`'s two chunks verbatim.
        let opening = || vec![text_delta("Hel", 1, 1), text_delta("lo", 1, 2)];
        // The opening plus one chunk carrying BOTH the stop reason and usage
        // — see the module doc for why those two are never split across two
        // chunks in this subject.
        let through_stop = || {
            let mut chunks = opening();
            chunks.push(stop_chunk("!", "STOP", 1, 3));
            chunks
        };

        let (chunks, gate_after, ending) = match scenario {
            // The captured zero-argument bytes with a gate after chunk 0, so
            // the gate index is 1. Chunk 0 holds the `functionCall` part and
            // gives `ToolCallDelta`, `ProviderData` and `Usage`. Chunk 1
            // follows the gate. The gemini loop checks the token before each
            // batched yield (SMA-899), so the scenario must pass with no
            // followers.
            // `cancel_on_item_script_gates_after_the_trigger_chunk` checks
            // the index.
            Scenario::CancelOnItem => (
                ZERO_ARG_CHUNKS
                    .iter()
                    .map(|p| captured_frame_crlf(p))
                    .collect(),
                Some(1),
                Ending::Clean,
            ),
            // Full stream: deltas, then the combined stop-reason/usage chunk,
            // then the `[DONE]` sentinel and a clean end of body. This is the
            // arm that exercises `model.rs`'s `[DONE]` terminal path
            // (the `[DONE]` check in `model.rs`) — see the module doc's two-terminal-arms
            // section.
            Scenario::CleanStop => {
                let mut chunks = through_stop();
                chunks.push(done());
                (chunks, None, Ending::Clean)
            }
            // The stop reason and usage are observed, then the body simply
            // ends — no `[DONE]` anywhere in this script — so the buffered
            // stop reason has to be flushed by the bare-EOF arm
            // (the `None` arm in `model.rs`), the OTHER terminal path. Together with
            // `CleanStop` this is what makes S2 non-vacuous for this subject:
            // each scenario exercises a different arm of `model.rs`'s event
            // loop, not the same one twice.
            Scenario::TruncatedAfterStopReason => (through_stop(), None, Ending::Clean),
            // The body ends cleanly mid-generation: no `finishReason` chunk
            // ever arrives, so no stop reason is ever observed. The SCRIPT
            // shape (a delta, then EOF, no `finishReason`) matches
            // `truncated_stream_no_finish`'s envelope
            // (`gemini_streaming.rs:67-69`, HAND-AUTHORED) — `opening()`
            // alone.
            Scenario::TruncatedMidGeneration => (opening(), None, Ending::Clean),
            // Same prefix, but the connection is torn down without a
            // terminating chunk, so the client observes a transport error
            // (`model.rs`'s `Some(Err(e))` arm) rather than an end-of-stream.
            Scenario::ErrorMidGeneration => (opening(), None, Ending::Abort),
            // Declined — see the module doc's "why `ErrorAfterStopReason` is
            // declined" section and `Gemini::stream`.
            Scenario::ErrorAfterStopReason => return None,
            // The last chunk has the stop reason and the usage, and then the
            // body is aborted. A TCP reset or a proxy can cut the body there.
            // The turn is complete, so the driver must give `Finish` and no
            // `Err` (SMA-898). It depends on the one-poll abort deferral in
            // `script_frames`.
            Scenario::ErrorAfterTerminalEvent => (through_stop(), None, Ending::Abort),
            // Declined: see the reason in `stream`.
            Scenario::ErrorBeforeEndSentinel => return None,
            // One content delta goes out, then the server parks holding the
            // second back (`gate_after: Some(1)` pauses *before* the chunk at
            // index 1, per `server.rs`'s `feed` loop) — no `finishReason`
            // chunk anywhere in this script, so no stop reason exists even
            // after the gate releases.
            Scenario::CancelMidGeneration => (opening(), Some(1), Ending::Clean),
            // The stop reason AND its usage are both observed before the gate
            // — [`stop_chunk`] carries both in one event, so this scenario
            // needs no *extra* usage chunk appended for the gate to sit
            // after, the same shape as `anthropic`'s `message_delta`.
            //
            // **This comment is the only guard for this scenario on this
            // subject.** The harness's own "at least one `Usage` observed"
            // floor (`assert_conforms`'s `floor_violation`) is VACUOUS here,
            // the same way it is for `anthropic`: `text_delta` (module doc,
            // "`usageMetadata` appears on every chunk") already emits a
            // `Usage` on the very first chunk of `opening()`, so that floor
            // is satisfied whether or not the gate sits in the right place —
            // even a gate placed before `stop_chunk` would still show a
            // `Usage` from the first `text_delta`, and pass. An earlier draft
            // of this module confined `usageMetadata` to the stop-reason
            // chunk specifically to keep this floor non-vacuous; the live
            // capture (module doc) does not have that shape (its first chunk
            // carries usage too), so it was removed — fidelity over a
            // convenient floor.
            //
            // So the only thing standing between this scenario and silently
            // degrading into `CancelMidGeneration` under another name is
            // this: `gate_after` is a COUNT — `chunks.len()`, not a
            // hand-typed literal — read *after* `through_stop()` has pushed
            // `stop_chunk` onto `chunks`. That parks the server with
            // `stop_chunk` already sent and the body still open, so
            // cancellation truncates the stream strictly after the stop
            // reason was buffered.
            Scenario::CancelAfterStopReason => {
                let chunks = through_stop();
                let gate_after = chunks.len();
                (chunks, Some(gate_after), Ending::Clean)
            }
            // Declined — see the module doc's "why `FragmentedToolName` is
            // declined" section and `Gemini::stream`.
            Scenario::FragmentedToolName => return None,
            // A whole tool call, transcribed from the live capture (module
            // doc, "Live capture"): the name, arguments, id and
            // `thoughtSignature` arrive together in one `functionCall` part
            // alongside `usageMetadata` and no `finishReason` (see
            // [`tool_call_chunk`]'s doc), then a separate chunk carries an
            // empty text part, `finishReason: "STOP"`, and `usageMetadata`
            // again (see [`stop_chunk`]'s doc on its `text: ""` reuse), then
            // the `[DONE]` sentinel — not itself part of the capture, which
            // ended at bare EOF (see [`done`]'s doc).
            Scenario::ToolCallCleanStop => (
                vec![
                    tool_call_chunk(TOOL_CALL_ID, TOOL_NAME, json!({ "city": "Berlin" }), 58, 16),
                    stop_chunk("", "STOP", 58, 16),
                    done(),
                ],
                None,
                Ending::Clean,
            ),
            // Declined — see the reason in `stream`.
            Scenario::ThinkingToolCallCleanStop | Scenario::ReasoningCleanStop => return None,
            // Three parallel calls, then the stop reason: all of
            // `parallel_signed.sse`, which is "Capture 1" of the SMA-827
            // design (`docs/superpowers/specs/2026-11-20-sma-827-gemini-
            // thought-signatures-design.md:299`; the file has no provenance
            // header of its own). Streamed against the Developer API on
            // `gemini-3.8-flash`. Chunks 0 to 2 each hold one `functionCall`
            // (`search`, `weather` Paris, `weather` Rome) with a native id;
            // only chunk 0 carries a `thoughtSignature`. Chunk 3 holds an
            // empty text part with `"finishReason": "STOP"`. The body ended at
            // bare EOF, so no `[DONE]` is sent, and the buffered stop reason
            // is flushed by the bare-EOF arm.
            //
            // No edits: the body is the file, byte for byte. The file already
            // holds the placeholder `SIG_A`.
            //
            // The stop chunk writes `"finishReason": "STOP"` with a space, and
            // `FINISH_REASON_MARKERS` accepts that form.
            Scenario::ParallelToolCallCleanStop => (
                PARALLEL_SIGNED.iter().map(|p| captured_frame(p)).collect(),
                None,
                Ending::Clean,
            ),
            // `fixtures/gemini/zero_arg_tool_call.raw`, CAPTURED from the
            // Gemini Developer API (`streamGenerateContent?alt=sse`,
            // `gemini-3.8-flash`) on 2026-11-24 at 21:14:44 UTC, with one
            // zero-argument tool and a forced `tool_choice`. Chunk 0 holds one
            // `functionCall` part with `"args": {}` and a real
            // `thoughtSignature`. Chunk 1 holds an empty text part with
            // `"finishReason": "STOP"`. The body ended at bare EOF, so no
            // `[DONE]` is sent. The wire uses CRLF line endings.
            //
            // Edits made here: none to any payload. This script sends the two
            // `data:` payloads byte for byte ([`ZERO_ARG_CHUNKS`]). Each one
            // becomes one frame that ends with a CRLF blank line.
            Scenario::ZeroArgToolCallCleanStop => (
                ZERO_ARG_CHUNKS
                    .iter()
                    .map(|p| captured_frame_crlf(p))
                    .collect(),
                None,
                Ending::Clean,
            ),
        };

        Some(Script {
            content_type: "text/event-stream",
            chunks,
            gate_after,
            ending,
        })
    }

    /// The request driven through `Model::invoke`.
    ///
    /// Carries a tool definition for `ToolCallCleanStop` so the exchange is
    /// coherent — a response returning a `functionCall` for a request that
    /// offered no tools would not be a coherent exchange. For
    /// `ParallelToolCallCleanStop` it offers the two tools that Capture 1
    /// calls, `search` and `weather`. The SMA-827 probe request is not in the
    /// repo, so only the names and argument keys are taken from the capture.
    /// `FragmentedToolName` is this subject's other tool scenario, but it is
    /// declined and so never reaches this function.
    fn request(scenario: Scenario) -> ModelRequest {
        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text {
                text: "What is the weather in Berlin?".into(),
            }],
        }];
        if matches!(scenario, Scenario::ToolCallCleanStop) {
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Look up the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if matches!(
            scenario,
            Scenario::ZeroArgToolCallCleanStop | Scenario::CancelOnItem
        ) {
            // The tool and the forced choice of the capture.
            req.tools = vec![ToolDef::new(
                "get_current_time",
                "Return the current server time. Takes no arguments.",
                json!({ "type": "object", "properties": {} }),
            )];
            req.model_settings.tool_choice = Some(ToolChoice::Tool {
                name: "get_current_time".into(),
            });
        }
        if scenario == Scenario::ParallelToolCallCleanStop {
            req.tools = vec![
                ToolDef::new(
                    "search",
                    "Search the web.",
                    json!({
                        "type": "object",
                        "properties": { "q": { "type": "string" } },
                        "required": ["q"]
                    }),
                ),
                ToolDef::new(
                    "weather",
                    "Look up the current weather for a city.",
                    json!({
                        "type": "object",
                        "properties": { "city": { "type": "string" } },
                        "required": ["city"]
                    }),
                ),
            ];
        }
        req
    }

    /// Build a real `GeminiModel` (Developer-API transport) pointed at a
    /// local plain-HTTP endpoint.
    fn build_model_against(base_url: &str) -> GeminiModel {
        GeminiModel::developer(MODEL_ID)
            .api_key("gm-conformance-test")
            .base_url(base_url)
            .build()
            .expect("gemini model should build with an explicit api key and base url")
    }

    /// See the module-level docs on this file for the fixture provenance
    /// rules this subject follows.
    struct Gemini;

    #[async_trait::async_trait]
    impl StreamUnderTest for Gemini {
        fn name(&self) -> &'static str {
            "gemini"
        }

        fn encodes_stop_reason(&self, scenario: Scenario) -> bool {
            // MEASURED from the bytes about to be served — deliberately not
            // `scenario.expects_stop_reason()`. See the crate's `declines`
            // module doc and `bedrock::encodes_stop_reason` for why that
            // restatement would make the harness's cross-check dead code.
            script(scenario)
                .map(|script| script.chunks.iter().any(|chunk| has_finish_reason(chunk)))
                .unwrap_or(false)
        }

        fn fixture_tool_name(&self) -> &'static str {
            TOOL_NAME
        }

        fn fixture_finish_reason(&self, scenario: Scenario) -> Option<FinishReason> {
            // Exhaustive on purpose, with no `_` arm — see
            // `bedrock::fixture_finish_reason` for why.
            match scenario {
                // The harness does not check the finish reason of a cancelled run.
                Scenario::CancelOnItem => None,
                // `"STOP"` maps to `FinishReason::Stop` when no `functionCall`
                // has been seen (`stream.rs`'s `finish` method). All three
                // scenarios reach a `Finish`: `CleanStop` through the
                // `[DONE]` arm, `TruncatedAfterStopReason` through the
                // bare-EOF arm, `ErrorAfterTerminalEvent` through the
                // transport-error arm (SMA-898).
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::ErrorAfterTerminalEvent => Some(FinishReason::Stop),
                // `"STOP"` maps to `FinishReason::ToolCalls` once
                // `saw_function_call` is set, which `tool_call_chunk` sets.
                // In all three recorded captures the finish chunk after a tool
                // call carries `"STOP"`, not a tool-specific value. The
                // translator derives `ToolCalls` purely from having seen a
                // `functionCall` part earlier in the stream, not from a
                // distinct `finishReason` string.
                // Capture 1's stop chunk carries the same `"STOP"` after three
                // `functionCall` parts.
                // The zero-argument capture's stop chunk carries `"STOP"` after one
                // `functionCall` part.
                Scenario::ToolCallCleanStop
                | Scenario::ParallelToolCallCleanStop
                | Scenario::ZeroArgToolCallCleanStop => Some(FinishReason::ToolCalls),
                // Truncated, errored and cancelled streams must withhold
                // `Finish` entirely.
                Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason => None,
                // Declined; never reached.
                Scenario::ErrorBeforeEndSentinel
                | Scenario::FragmentedToolName
                | Scenario::ThinkingToolCallCleanStop
                | Scenario::ReasoningCleanStop => None,
            }
        }

        fn fixture_channel_order(&self, _scenario: Scenario) -> Option<&'static [Channel]> {
            // This subject serves no scenario whose channel order the harness
            // checks, so it makes no claim.
            None
        }

        fn fixture_calls(&self, scenario: Scenario) -> &'static [ExpectedCall] {
            // Exhaustive on purpose, with no `_` arm — see
            // `bedrock::fixture_finish_reason` for why.
            match scenario {
                Scenario::CancelOnItem => &[],
                // Capture 1's three calls, in wire order, with their captured
                // arguments ([`PARALLEL_SIGNED`]).
                Scenario::ParallelToolCallCleanStop => PARALLEL_CALLS,
                // The one call of the zero-argument capture.
                Scenario::ZeroArgToolCallCleanStop => ZERO_ARG_CALLS,
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::ErrorAfterTerminalEvent
                | Scenario::ErrorBeforeEndSentinel
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason
                | Scenario::FragmentedToolName
                | Scenario::ToolCallCleanStop
                | Scenario::ThinkingToolCallCleanStop
                | Scenario::ReasoningCleanStop => &[],
            }
        }

        fn cancel_trigger(&self) -> Option<CancelTrigger> {
            Some(CancelTrigger::FirstNamedToolCall)
        }

        async fn stream(&self, scenario: Scenario, cancel: CancellationToken) -> Outcome {
            // The name and full argument JSON are set once, whole, in the one
            // `functionCall` part; there is no second event either could be
            // split across.
            if scenario == Scenario::FragmentedToolName {
                return Outcome::Declined("name arrives whole in functionCall");
            }
            // The real wire sends no `[DONE]` (SMA-898). The `[DONE]` in the
            // `CleanStop` script only exercises the driver's sentinel arm.
            // `ErrorAfterTerminalEvent` covers the cut after the last data chunk.
            if scenario == Scenario::ErrorBeforeEndSentinel {
                return Outcome::Declined(
                    "the wire has no end sentinel; the last data chunk is the terminal event",
                );
            }
            if scenario == Scenario::ErrorAfterStopReason {
                return Outcome::Declined(
                    "stop reason and usage are on the same chunk, which completes the turn",
                );
            }
            // `request` never sets a thinking configuration, so no thought
            // parts arrive on the wire.
            if matches!(
                scenario,
                Scenario::ThinkingToolCallCleanStop | Scenario::ReasoningCleanStop
            ) {
                return Outcome::Declined(
                    "the request never enables thought parts, so none arrive on the wire",
                );
            }

            let script =
                script(scenario).expect("a scenario this subject serves must have a script");
            let mut server = PacedServer::start(script).await;
            let gate = server.take_gate();
            let model = build_model_against(&server.base_url());

            let stream = model
                .invoke(request(scenario), cancel)
                .await
                .expect("gemini invoke should reach the local paced server");

            Outcome::Served { stream, gate }
        }
    }

    /// Whether `haystack` contains `needle` as a contiguous byte run.
    /// Duplicated per subject module by design — see `bedrock::contains`.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// `CancelOnItem` sends the captured zero-argument bytes with a gate directly
    /// after the chunk that carries the trigger's event.
    #[test]
    fn cancel_on_item_script_gates_after_the_trigger_chunk() {
        // The event of the first named tool call.
        const TRIGGER_EVENT: &[u8] = b"\"functionCall\"";
        let gated = script(Scenario::CancelOnItem).expect("served");
        let base = script(Scenario::ZeroArgToolCallCleanStop).expect("served");
        assert_eq!(gated.chunks, base.chunks);
        assert_eq!(gated.ending, base.ending);
        let trigger_chunk = gated
            .chunks
            .iter()
            .position(|c| contains(c, TRIGGER_EVENT))
            .expect("the trigger's event is in the script");
        assert_eq!(gated.gate_after, Some(trigger_chunk + 1));
    }

    /// The soundness claim behind [`Gemini::encodes_stop_reason`]'s substring
    /// scan: a [`FINISH_REASON_MARKERS`] form occurs in [`stop_chunk`]'s populated
    /// `finishReason` and in no other hand-built frame — in
    /// particular, not in an ordinary content-only chunk, which has no
    /// `finishReason` key at all (see [`text_delta`]'s doc), and not in a
    /// `functionCall`-only chunk either. The captured stop chunks also have a
    /// marker form.
    #[test]
    fn scan_finds_only_a_populated_finish_reason() {
        assert!(
            has_finish_reason(&stop_chunk("!", "STOP", 1, 3)),
            "stop_chunk must carry the marker, or the scan measures nothing"
        );
        assert!(
            has_finish_reason(&captured_frame(PARALLEL_SIGNED[3])),
            "Capture 1's stop chunk must carry the spaced marker, or the scan measures nothing"
        );

        for (name, frame) in [
            (
                "content delta (no finishReason key)",
                text_delta("Hel", 1, 1),
            ),
            ("[DONE]", done()),
            (
                "functionCall chunk (no finishReason key)",
                tool_call_chunk(TOOL_CALL_ID, TOOL_NAME, json!({ "city": "Berlin" }), 58, 16),
            ),
            (
                "Capture 1 signed functionCall chunk",
                captured_frame(PARALLEL_SIGNED[0]),
            ),
            (
                "Capture 1 unsigned functionCall chunk (Paris)",
                captured_frame(PARALLEL_SIGNED[1]),
            ),
            (
                "Capture 1 unsigned functionCall chunk (Rome)",
                captured_frame(PARALLEL_SIGNED[2]),
            ),
            (
                "zero-arg functionCall chunk",
                captured_frame_crlf(ZERO_ARG_CHUNKS[0]),
            ),
        ] {
            assert!(
                !has_finish_reason(&frame),
                "{name} contains the populated-finishReason marker, so the scan would report a \
                 stop reason for scripts that encode none."
            );
        }
    }

    /// The parallel script is sent byte for byte, and its stop chunk writes
    /// `"finishReason": "STOP"` with a space. The scan must still find it.
    #[test]
    fn gemini_parallel_script_encodes_its_stop_reason() {
        assert!(Gemini.encodes_stop_reason(Scenario::ParallelToolCallCleanStop));
    }

    /// The script is the capture, byte for byte.
    ///
    /// Provenance: CAPTURED from the Gemini Developer API at
    /// `https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:streamGenerateContent?alt=sse`.
    /// The model is `gemini-3.8-flash`. The capture ran on 2026-11-24 at
    /// 21:14:44 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/gemini/zero_arg_tool_call.request.json`.
    /// The file is `fixtures/gemini/zero_arg_tool_call.raw`. It
    /// is 1383 bytes. Its SHA-256 is
    /// `45271e2e2c96d08f183bec5251811498fee18b74c3cbfc92f9a2fc7c35542624`.
    /// Findings: the wire uses CRLF line endings. The call has `"args": {}`,
    /// not a missing `args`. An earlier capture without `parameters`
    /// (20:39:23 UTC) is not committed.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn zero_arg_script_is_the_capture_byte_for_byte() {
        let script = script(Scenario::ZeroArgToolCallCleanStop).expect("served");
        assert_eq!(script.chunks.len(), 2);
        assert_eq!(script.chunks.concat(), ZERO_ARG_RAW);
    }

    /// `ErrorAfterTerminalEvent` sends the `TruncatedAfterStopReason` bytes
    /// and then aborts. There is no terminal event on this wire, so the script
    /// cuts the body after the last chunk.
    #[test]
    fn error_after_terminal_event_script_cuts_after_the_turn() {
        let cut = script(Scenario::ErrorAfterTerminalEvent).expect("served");
        assert_eq!(cut.ending, Ending::Abort);
        assert_eq!(cut.gate_after, None);
        assert_eq!(
            cut.chunks,
            script(Scenario::TruncatedAfterStopReason).unwrap().chunks
        );
    }

    #[tokio::test]
    async fn conforms() {
        assert_conforms(&Gemini).await;
    }
}

/// The `Model::invoke` stream contract, checked against the OpenAI Responses
/// backend (`ResponsesTranslator`, `crates/paigasus-helikon-providers-openai/
/// src/backend/responses.rs`). This is the last subject registered.
///
/// # Why this subject declines its scenarios
///
/// `terminal_events` (`backend/responses.rs`) builds `Usage` and `Finish`
/// together from a single upstream event — `response.completed` or
/// `response.incomplete` — and the driver (`backend/responses.rs`'s `invoke`,
/// the `None => return` arm) has no flush-on-EOF path at all: there is no
/// `finish()` method the way `ChatTranslator` has one. So there is never a
/// window in which a stop reason has been buffered but `Finish` has not yet
/// been emitted, which makes three scenarios unreachable:
/// `TruncatedAfterStopReason`, `ErrorAfterStopReason`,
/// `CancelAfterStopReason`. `FragmentedToolName` is declined for the same
/// reason every other subject with a whole-name tool-call shape declines it:
/// `response.output_item.added` carries the complete function `name` in one
/// event, so there is no second event a name fragment could split across.
/// `ThinkingToolCallCleanStop` is declined because the translator sends no
/// call-scoped `ProviderData`.
/// `ErrorBeforeEndSentinel` is declined too: no data event follows the
/// terminal event (SMA-898).
///
/// `ErrorAfterTerminalEvent` is served, not declined. The terminal event
/// `response.completed` comes before the end of the body, so an abort after it
/// is a cut that follows a complete turn. `ErrorAfterStopReason` stays
/// declined: no stop reason is buffered before the terminal event.
///
/// The exact strings below are copied by hand from `src/declines.rs` — see
/// this file's top-level module doc for why that duplication is load-bearing.
///
/// # SMA-617's alias regression coverage lives in the crate's own unit tests
///
/// Every function call this module scripts has its own `call_id`, and no two
/// items share one. The two-items-one-`call_id` shape that
/// `ResponsesTranslator` gates on the call (SMA-617) therefore never arises
/// from these bytes, and assertion 7 passes here without exercising it. Under
/// this suite's fixture-provenance rule the shape has no capture anywhere in
/// the repo and must not be invented, so it is not registered as a scenario.
///
/// Read this subject's `conforms` test as confirming the translator behaves
/// correctly on the wire shapes this module scripts (see "Fixture
/// provenance" below: the text shapes come from HAND-AUTHORED fixtures, the
/// tool-call and reasoning shapes from captures), **not** as a standing
/// regression guard for the SMA-617 fix. That guard is
/// `two_items_one_call_id_emit_one_name` and its siblings in
/// `crates/paigasus-helikon-providers-openai/src/backend/responses.rs`.
///
/// # Fixture provenance
///
/// Every hand-built non-tool-call shape below (`response.output_text.delta`,
/// `response.completed` with a plain `status`/`usage`) is transcribed from
/// the shapes already committed under
/// `crates/paigasus-helikon-providers-openai/tests/fixtures/`, in particular
/// `responses_reasoning_then_text.txt`, whose `response.output_text.delta`
/// event this module's [`text_delta`] matches field-for-field.
/// `responses_reasoning_then_text.txt` is HAND-AUTHORED (SMA-316), not a
/// capture. The Responses wire has no `[DONE]` sentinel (SMA-585), so no
/// script below sends one. [`completed`] matches that fixture's
/// `response.completed` event too, with one addition:
/// `incomplete_details: null`, which `responses_reasoning_then_text.txt`
/// predates and does not carry. That field is grounded in the newer
/// `responses_tool_call.txt` capture instead (CAPTURED; see its own
/// provenance header), which does send it.
///
/// Every helper that builds a payload sets `sequence_number: 0`. Each cited
/// fixture numbers its frames instead.
///
/// The tool-call shape of `ToolCallCleanStop` is different: no committed
/// fixture anywhere in the repo grounded it, so Task 12 was originally reported BLOCKED rather than
/// derived from this crate's own unit tests — deriving an ungrounded shape
/// from unit tests instead of escalating is exactly how the Gemini
/// `functionCall` fixture went wrong under SMA-522 (see `gemini`'s module
/// doc). A real capture (label: CAPTURED) against
/// `https://api.openai.com/v1/responses` (`gpt-4o-mini-2024-07-18`, a single
/// `get_weather` tool, 2026-08-20) has since been transcribed into
/// `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_tool_call.txt`
/// (see that file's own provenance header for the full detail on what is
/// kept versus trimmed from the raw capture, and why).
/// `ToolCallCleanStop`'s script below reconstructs that capture's event
/// sequence and argument content — the same five argument fragments, the
/// same terminal usage (`input_tokens: 51`, `output_tokens: 15`) — using
/// this module's own item id and call id ([`TOOL_ITEM_ID`]/[`TOOL_CALL_ID`])
/// rather than the capture's literal `fc_0bb8...`/`call_D3Tp...` values (see
/// those constants' own docs for why), and every helper that builds a
/// tool-call frame cites the `sequence_number` of the fixture frame it
/// matches. The same capture also grounds a
/// crate-level regression test,
/// `tool_call_turn_finishes_with_tool_calls` in
/// `crates/paigasus-helikon-providers-openai/tests/responses_streaming.rs`,
/// which runs the fixture through the real translator end to end.
///
/// `ParallelToolCallCleanStop` sends a capture that this test crate owns,
/// `fixtures/openai_responses/parallel_tool_calls.raw` (CAPTURED,
/// `gpt-5.4-mini-2026-03-17`, 2026-12-28), byte for byte ([`PARALLEL_RAW`]).
/// Its guard test, `parallel_script_is_the_capture`, is the provenance record.
/// `ZeroArgToolCallCleanStop` and `CancelOnItem` send the payloads of another
/// capture ([`ZERO_ARG_EVENTS`]).
///
/// `ReasoningCleanStop` sends a recording that this test crate holds,
/// `fixtures/openai_responses/reasoning_tool_call.raw` (CAPTURED,
/// `gpt-6.1-sol`, 2026-11-14), byte for byte ([`REASONING_RAW`]). Its guard
/// test, `reasoning_script_is_the_capture`, is the provenance record. The
/// recording has reasoning summary deltas in one summary part, then one call.
/// It has no text. So this subject does not cover text after reasoning,
/// `response.reasoning_text.delta`, or two calls after reasoning.
///
/// # Correlation: `item.id` vs `item.call_id`
///
/// `ResponsesTranslator::item_to_call` (`backend/responses.rs`) is keyed on
/// `item.id` (the `fc_...` value), not `item.call_id` (the `call_...`
/// value) — the `responses_tool_call.txt` capture confirms that these are two
/// different identifiers on the wire rather than an assumption read off the
/// translator's own code: `response.output_item.added` carries both,
/// separately, and `response.function_call_arguments.delta` carries only
/// `item_id` (never `call_id`). [`output_item_added`] and
/// [`function_call_arguments_delta`] use distinct constants,
/// [`TOOL_ITEM_ID`] and [`TOOL_CALL_ID`], for exactly this reason — using one
/// constant for both would silently stop exercising the correlation this
/// subject exists to check.
mod openai_responses {
    use super::*;
    use paigasus_helikon_providers_openai::OpenAiModel;

    /// The model id `build_model_against` requests, and the `model` field of
    /// each `response.completed` that [`completed`] builds.
    const MODEL_ID: &str = "gpt-4o-mini";

    /// The tool name of every tool script except the zero-argument capture.
    const TOOL_NAME: &str = "get_weather";

    /// The internal item id (`fc_...`) — the correlator
    /// `function_call_arguments.delta.item_id` matches, per
    /// `responses_tool_call.txt`'s `fc_0bb8...` value. Deliberately distinct
    /// from [`TOOL_CALL_ID`]; see the module doc's "Correlation" section.
    const TOOL_ITEM_ID: &str = "fc_conformance_0";

    /// The stable call id (`call_...`) downstream tool execution must use,
    /// per `responses_tool_call.txt`'s `call_D3Tp...` value. Deliberately
    /// distinct from [`TOOL_ITEM_ID`]; see the module doc's "Correlation"
    /// section.
    const TOOL_CALL_ID: &str = "call_conformance_0";

    /// The substring that appears in a chunk if and only if it carries the
    /// terminal `response.completed` event.
    ///
    /// Unlike `openai_chat`/`litellm`/`gemini`, this subject's stop reason is
    /// not a field threaded through an otherwise-ordinary chunk — it *is* the
    /// event type. Scanning for the `type` key's value is therefore the
    /// direct analogue of those subjects' finish-reason-field scan, not a
    /// looser approximation of it. `scan_finds_only_the_terminal_event` is
    /// the guard that keeps this true against an ordinary delta or tool-call
    /// frame.
    const COMPLETED_MARKER: &[u8] = b"\"type\":\"response.completed\"";

    /// One SSE frame: `data: {payload}\n\n`. Matches the HAND-AUTHORED
    /// `responses_*.txt` fixtures under
    /// `crates/paigasus-helikon-providers-openai/tests/fixtures/`. The
    /// CAPTURED fixtures there, for example `responses_tool_call.txt`, keep
    /// their `event:` lines (see their own provenance headers). The scripts
    /// that send a capture unchanged do not use this helper. async-openai's
    /// `ResponseStreamEvent` is `#[serde(tag = "type")]`, so the parser
    /// dispatches off the JSON `type` key inside `data:` alone either way,
    /// which is why this helper omits the `event:` line even when building
    /// the `ToolCallCleanStop` script below, whose shape is otherwise drawn
    /// from `responses_tool_call.txt`.
    fn frame(payload: serde_json::Value) -> Vec<u8> {
        format!("data: {payload}\n\n").into_bytes()
    }

    /// One text delta. Matches `responses_reasoning_then_text.txt`'s
    /// `response.output_text.delta` event shape (`item_id`/`output_index`/
    /// `content_index`/`delta`, no `logprobs` key — the translator does not
    /// read it and every committed fixture omits it).
    ///
    /// Changed from the fixture: `sequence_number` is 0, not the frame's
    /// own number.
    fn text_delta(text: &str) -> Vec<u8> {
        frame(json!({
            "type": "response.output_text.delta",
            "sequence_number": 0,
            "item_id": "msg_conformance",
            "output_index": 0,
            "content_index": 0,
            "delta": text
        }))
    }

    /// The terminal `response.completed` event: a `status`, an `output`
    /// array, and a `usage` object, all siblings under `response`. Matches
    /// `responses_reasoning_then_text.txt`'s `response.completed` event
    /// shape.
    ///
    /// Changed from the fixture: `sequence_number` is 0, not the frame's
    /// own number.
    fn completed(output: serde_json::Value, input_tokens: u32, output_tokens: u32) -> Vec<u8> {
        frame(json!({
            "type": "response.completed",
            "sequence_number": 0,
            "response": {
                "id": "resp_conformance",
                "object": "response",
                "created_at": 1,
                "model": MODEL_ID,
                "output": output,
                "status": "completed",
                "incomplete_details": null,
                "usage": {
                    "input_tokens": input_tokens,
                    "input_tokens_details": { "cached_tokens": 0 },
                    "output_tokens": output_tokens,
                    "output_tokens_details": { "reasoning_tokens": 0 },
                    "total_tokens": input_tokens + output_tokens
                }
            }
        }))
    }

    /// `response.output_item.added` for a function-call item: `item.id`,
    /// `item.call_id` and the whole `name`, all present together. Matches
    /// `responses_tool_call.txt`'s `sequence_number: 2` frame (the
    /// `event: response.output_item.added` frame) field-for-field — this is
    /// what registers `ResponsesTranslator::item_to_call`.
    ///
    /// Changed from the fixture: `sequence_number` is 0, not the frame's
    /// own number.
    fn output_item_added(item_id: &str, call_id: &str, name: &str) -> Vec<u8> {
        frame(json!({
            "type": "response.output_item.added",
            "sequence_number": 0,
            "output_index": 0,
            "item": {
                "type": "function_call",
                "id": item_id,
                "status": "in_progress",
                "arguments": "",
                "call_id": call_id,
                "name": name
            }
        }))
    }

    /// One `response.function_call_arguments.delta`, carrying `item_id` —
    /// never `call_id` — per `responses_tool_call.txt`'s `sequence_number: 3`
    /// to `7` frames (the five `event: response.function_call_arguments.delta`
    /// frames). `delta` is a small fragment, matching the capture's `{"`,
    /// `city`, `":"`, `Berlin`, `"}` split rather than one whole-argument
    /// frame.
    ///
    /// Changed from the fixture: `sequence_number` is 0, not the frame's
    /// own number.
    fn function_call_arguments_delta(item_id: &str, delta: &str) -> Vec<u8> {
        frame(json!({
            "type": "response.function_call_arguments.delta",
            "sequence_number": 0,
            "item_id": item_id,
            "output_index": 0,
            "delta": delta
        }))
    }

    /// `response.function_call_arguments.done`, carrying the reassembled
    /// whole argument string. Matches `responses_tool_call.txt`'s
    /// `sequence_number: 8` frame — present in the capture but a no-op to
    /// the translator (`consume`'s `other` arm), included here purely so the
    /// script is the stream the capture claims it is.
    ///
    /// Changed from the fixture: `sequence_number` is 0, not the frame's
    /// own number.
    fn function_call_arguments_done(item_id: &str, arguments: &str) -> Vec<u8> {
        frame(json!({
            "type": "response.function_call_arguments.done",
            "sequence_number": 0,
            "item_id": item_id,
            "output_index": 0,
            "arguments": arguments
        }))
    }

    /// `response.output_item.done`, the completed mirror of
    /// [`output_item_added`]. Matches `responses_tool_call.txt`'s
    /// `sequence_number: 9` frame.
    ///
    /// No longer a no-op to the translator: since SMA-562 this event emits a
    /// `ToolCallDelta` carrying the item's complete `arguments` when no
    /// argument delta has already been emitted for it. In THIS scenario the
    /// deltas always arrive first, so it stays a no-op here specifically —
    /// which is the property the double-emit dedup guarantees, and worth
    /// noticing if this suite ever goes red on a duplicated tool call.
    ///
    /// Changed from the fixture: `sequence_number` is 0, not the frame's
    /// own number.
    fn output_item_done(item_id: &str, call_id: &str, name: &str, arguments: &str) -> Vec<u8> {
        frame(json!({
            "type": "response.output_item.done",
            "sequence_number": 0,
            "output_index": 0,
            "item": {
                "type": "function_call",
                "id": item_id,
                "status": "completed",
                "arguments": arguments,
                "call_id": call_id,
                "name": name
            }
        }))
    }

    /// The five events of `responses_tool_call_zero_args.txt`
    /// (`crates/paigasus-helikon-providers-openai/tests/fixtures/`), as
    /// `(event name, data payload)` pairs, byte for byte, in file order. See
    /// the `ZeroArgToolCallCleanStop` arm of [`script`] for the provenance.
    const ZERO_ARG_EVENTS: [(&str, &str); 5] = [
        (
            "response.output_item.added",
            r##"{"type":"response.output_item.added","item":{"id":"fc_0ce0b75b3b84617f006a89d169347087d288c7d58999a8f93d","type":"function_call","status":"in_progress","arguments":"","call_id":"call_8xWY1dceitU93bp87yBo1ocG","name":"get_current_time"},"output_index":0,"sequence_number":2}"##,
        ),
        (
            "response.function_call_arguments.delta",
            r##"{"type":"response.function_call_arguments.delta","delta":"{}","item_id":"fc_0ce0b75b3b84617f006a89d169347087d288c7d58999a8f93d","obfuscation":"EzdgyuuAsmTPs2","output_index":0,"sequence_number":3}"##,
        ),
        (
            "response.function_call_arguments.done",
            r##"{"type":"response.function_call_arguments.done","arguments":"{}","item_id":"fc_0ce0b75b3b84617f006a89d169347087d288c7d58999a8f93d","output_index":0,"sequence_number":4}"##,
        ),
        (
            "response.output_item.done",
            r##"{"type":"response.output_item.done","item":{"id":"fc_0ce0b75b3b84617f006a89d169347087d288c7d58999a8f93d","type":"function_call","status":"completed","arguments":"{}","call_id":"call_8xWY1dceitU93bp87yBo1ocG","name":"get_current_time"},"output_index":0,"sequence_number":5}"##,
        ),
        (
            "response.completed",
            r##"{"type":"response.completed","response":{"id":"resp_0ce0b75b3b84617f006a89d167d25487d28d2a332550e69d61","object":"response","created_at":1787416935,"status":"completed","background":false,"completed_at":1787416937,"error":null,"frequency_penalty":0.0,"incomplete_details":null,"instructions":null,"max_output_tokens":null,"max_tool_calls":null,"model":"gpt-4o-mini-2024-07-18","moderation":null,"output":[{"id":"fc_0ce0b75b3b84617f006a89d169347087d288c7d58999a8f93d","type":"function_call","status":"completed","arguments":"{}","call_id":"call_8xWY1dceitU93bp87yBo1ocG","name":"get_current_time"}],"parallel_tool_calls":true,"presence_penalty":0.0,"previous_response_id":null,"prompt_cache_key":null,"prompt_cache_retention":"in_memory","reasoning":{"context":null,"effort":null,"summary":null},"safety_identifier":null,"service_tier":"default","store":true,"temperature":1.0,"text":{"format":{"type":"text"},"verbosity":"medium"},"tool_choice":"required","tool_usage":{"image_gen":{"input_tokens":0,"input_tokens_details":{"image_tokens":0,"text_tokens":0},"output_tokens":0,"output_tokens_details":{"image_tokens":0,"text_tokens":0},"total_tokens":0},"web_search":{"num_requests":0}},"tools":[{"type":"function","description":"Return the current server time. Takes no arguments.","name":"get_current_time","output_schema":null,"parameters":{"type":"object","properties":{},"required":[],"additionalProperties":false},"strict":true}],"top_logprobs":0,"top_p":1.0,"truncation":"disabled","usage":{"input_tokens":57,"input_tokens_details":{"cache_write_tokens":0,"cached_tokens":0},"output_tokens":2,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":59},"user":null,"metadata":{}},"sequence_number":6}"##,
        ),
    ];

    /// The one call of [`ZERO_ARG_EVENTS`]: the tool name and the literal `{}`
    /// that the API streams as its arguments.
    const ZERO_ARG_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: "get_current_time",
        args: "{}",
    }];

    /// One captured SSE frame: `event: {event}\ndata: {payload}\n\n`. The
    /// `event:` line is kept, as in the file.
    fn captured_frame(event: &str, payload: &str) -> Vec<u8> {
        format!("event: {event}\ndata: {payload}\n\n").into_bytes()
    }

    /// The captured parallel tool-call body. See
    /// `parallel_script_is_the_capture` for the provenance.
    const PARALLEL_RAW: &[u8] =
        include_bytes!("../fixtures/openai_responses/parallel_tool_calls.raw");

    /// The two calls of [`PARALLEL_RAW`], in wire order.
    const PARALLEL_CALLS: &[ExpectedCall] = &[
        ExpectedCall {
            name: TOOL_NAME,
            args: "{\"city\": \"Berlin\"}",
        },
        ExpectedCall {
            name: TOOL_NAME,
            args: "{\"city\": \"Paris\"}",
        },
    ];

    /// The recorded reasoning and tool-call body. See
    /// `reasoning_script_is_the_capture` for the provenance.
    const REASONING_RAW: &[u8] =
        include_bytes!("../fixtures/openai_responses/reasoning_tool_call.raw");

    /// The one call of [`REASONING_RAW`].
    const REASONING_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: TOOL_NAME,
        args: r#"{"city":"Lima","unit":"c"}"#,
    }];

    /// The scripted response for one scenario, or `None` for a scenario that
    /// this subject declines — see the module doc's "Why this subject declines
    /// its scenarios" section. Returning an `Option` rather than panicking
    /// on a declined scenario is what lets
    /// [`OpenAiResponses::encodes_stop_reason`] call this for *every*
    /// scenario and measure the bytes — see `bedrock::script`'s doc for the
    /// same pattern.
    fn script(scenario: Scenario) -> Option<Script> {
        // The two-delta opening every text scenario shares. The content is
        // arbitrary, as in every other subject in this file.
        let opening = || vec![text_delta("Hel"), text_delta("lo")];
        // The full stream: the opening, then `response.completed`.
        let clean_stop = || {
            let mut chunks = opening();
            chunks.push(completed(json!([]), 8, 6));
            chunks
        };

        let (chunks, gate_after, ending) = match scenario {
            // The captured zero-argument bytes with a gate after the
            // `response.completed` event (chunk 4), so the gate index is 5.
            // That one event gives both `Usage` and `Finish`. No earlier event
            // on this wire gives a `Usage`, so the first `Usage` is the
            // intended item.
            // `cancel_on_item_script_gates_after_the_trigger_chunk` checks the
            // index.
            Scenario::CancelOnItem => (
                ZERO_ARG_EVENTS
                    .iter()
                    .map(|(event, payload)| captured_frame(event, payload))
                    .collect(),
                Some(5),
                Ending::Clean,
            ),
            // Full stream: deltas, then the one event that carries the stop
            // reason and usage, then a clean end of body. On this wire
            // `response.completed` is both the stop reason and the
            // terminator. There is no separate sentinel.
            Scenario::CleanStop => (clean_stop(), None, Ending::Clean),
            // The same bytes as `CleanStop`: the terminal event is
            // `response.completed`. Then the body is aborted. A TCP reset or a
            // proxy can cut the body after the last event. The turn is
            // complete, so the driver must not send the transport error. The
            // stream error gate (`gate_stream_error`) drops the cut after the
            // terminal event. This depends on the one-poll abort deferral in
            // `script_frames`.
            Scenario::ErrorAfterTerminalEvent => (clean_stop(), None, Ending::Abort),
            // Declined — `Usage`/`Finish` are built from one upstream event
            // with no earlier point at which a stop reason is buffered but
            // unflushed, and `invoke`'s driver has no flush-on-EOF path at
            // all. See the module doc.
            Scenario::TruncatedAfterStopReason => return None,
            // The body ends cleanly mid-generation: no `response.completed`/
            // `response.incomplete` event ever arrives, so no stop reason is
            // ever observed. `opening()` alone, matching every sibling
            // subject's shape for this scenario.
            Scenario::TruncatedMidGeneration => (opening(), None, Ending::Clean),
            // Same prefix, but the connection is torn down without a
            // terminating chunk, so the client observes a transport error.
            Scenario::ErrorMidGeneration => (opening(), None, Ending::Abort),
            // Declined for the same reason as `TruncatedAfterStopReason`.
            Scenario::ErrorAfterStopReason => return None,
            // Declined: see the reason in `stream`.
            Scenario::ErrorBeforeEndSentinel => return None,
            // One content delta goes out, then the server parks holding the
            // second back (`gate_after: Some(1)` pauses *before* the chunk at
            // index 1) — no terminal event anywhere in this script, so no
            // stop reason exists even after the gate releases.
            Scenario::CancelMidGeneration => (opening(), Some(1), Ending::Clean),
            // Declined for the same reason as `TruncatedAfterStopReason`.
            Scenario::CancelAfterStopReason => return None,
            // Declined — the whole function `name` arrives in
            // `output_item.added`; there is no second event a fragment could
            // split across. See the module doc.
            Scenario::FragmentedToolName => return None,
            // The capture's event sequence and payload shape, minus two
            // substitutions: `frame` (see its own doc) drops the `event:`
            // line every capture frame carried, and the capture's
            // `fc_0bb8...`/`call_D3Tp...` ids are replaced with
            // `TOOL_ITEM_ID`/`TOOL_CALL_ID` so the scenario isn't pinned to
            // an opaque copy-pasted string. Otherwise: `output_item.added`
            // registers `item_to_call`, five small argument fragments
            // reassemble to `{"city":"Berlin"}`, `function_call_arguments.done`
            // and `output_item.done` precede the terminal event exactly as
            // the capture ordered them, and `response.completed` carries
            // both the tool-call output and its usage. This is what proves
            // `terminal_events` maps a tool-only turn's `status: "completed"`
            // to `FinishReason::ToolCalls`, not `Stop` — the SMA-533 defect
            // this subject's registration surfaced.
            Scenario::ToolCallCleanStop => {
                let args = "{\"city\":\"Berlin\"}";
                let chunks = vec![
                    output_item_added(TOOL_ITEM_ID, TOOL_CALL_ID, TOOL_NAME),
                    function_call_arguments_delta(TOOL_ITEM_ID, "{\""),
                    function_call_arguments_delta(TOOL_ITEM_ID, "city"),
                    function_call_arguments_delta(TOOL_ITEM_ID, "\":\""),
                    function_call_arguments_delta(TOOL_ITEM_ID, "Berlin"),
                    function_call_arguments_delta(TOOL_ITEM_ID, "\"}"),
                    function_call_arguments_done(TOOL_ITEM_ID, args),
                    output_item_done(TOOL_ITEM_ID, TOOL_CALL_ID, TOOL_NAME, args),
                    completed(
                        json!([{
                            "type": "function_call",
                            "id": TOOL_ITEM_ID,
                            "status": "completed",
                            "arguments": args,
                            "call_id": TOOL_CALL_ID,
                            "name": TOOL_NAME
                        }]),
                        51,
                        15,
                    ),
                ];
                (chunks, None, Ending::Clean)
            }
            // Declined — see the reason in `stream`.
            Scenario::ThinkingToolCallCleanStop => return None,
            // `fixtures/openai_responses/reasoning_tool_call.raw`, CAPTURED.
            // See `reasoning_script_is_the_capture` for the provenance.
            Scenario::ReasoningCleanStop => (captured_frames(REASONING_RAW), None, Ending::Clean),
            // `fixtures/openai_responses/parallel_tool_calls.raw`, CAPTURED.
            // See `parallel_script_is_the_capture` for the provenance.
            Scenario::ParallelToolCallCleanStop => {
                (captured_frames(PARALLEL_RAW), None, Ending::Clean)
            }
            // `responses_tool_call_zero_args.txt`, CAPTURED against the real
            // OpenAI Responses API (`gpt-4o-mini-2024-07-18`, 2026-08-22) with
            // one zero-argument strict tool and `tool_choice: "required"`.
            // The file is a regression pin for SMA-562: the API streams exactly
            // one `function_call_arguments.delta`, and it carries the literal
            // `{}`. Five events: `output_item.added`, the `{}` delta,
            // `function_call_arguments.done`, `output_item.done` and
            // `response.completed`. The file's own edits from the raw capture
            // were: it drops `response.created` and `response.in_progress`,
            // and it adds no `data: [DONE]`.
            //
            // Edits made here: none to any payload. This script sends the five
            // `event:` and `data:` payloads byte for byte
            // ([`ZERO_ARG_EVENTS`]). The only change is the framing: the
            // file's header comment lines are not sent, and each pair becomes
            // one `event:`/`data:` frame that ends with a blank line.
            Scenario::ZeroArgToolCallCleanStop => (
                ZERO_ARG_EVENTS
                    .iter()
                    .map(|(event, payload)| captured_frame(event, payload))
                    .collect(),
                None,
                Ending::Clean,
            ),
        };

        Some(Script {
            content_type: "text/event-stream",
            chunks,
            gate_after,
            ending,
        })
    }

    /// The request driven through `Model::invoke`.
    ///
    /// Carries a tool definition for each scenario that returns a function
    /// call, so the exchange is coherent — a response returning a function
    /// call for a request that offered no tools would not be a coherent
    /// exchange. `ParallelToolCallCleanStop` uses the tool and the user
    /// message of its capture. `ReasoningCleanStop` uses one tool of its
    /// recording.
    fn request(scenario: Scenario) -> ModelRequest {
        let message = match scenario {
            Scenario::ParallelToolCallCleanStop => {
                "Get the weather in Berlin and the weather in Paris. Call the tool for both \
                 cities in one turn."
            }
            // The recording does not have the user message, so this message is
            // not from the recording.
            Scenario::ReasoningCleanStop => "What is the weather in Lima?",
            _ => "What is the weather in Berlin?",
        };
        let mut req = ModelRequest::new();
        req.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text {
                text: message.into(),
            }],
        }];
        if matches!(scenario, Scenario::ToolCallCleanStop) {
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Look up the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if scenario == Scenario::ParallelToolCallCleanStop {
            // The tool of the capture.
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Get the current weather for a city.",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }),
            )];
        }
        if scenario == Scenario::ReasoningCleanStop {
            // The `get_weather` tool of the recording. The recorded request also
            // offered `read_file`. This request does not set the reasoning
            // options, because the suite does not read the request body.
            req.tools = vec![ToolDef::new(
                TOOL_NAME,
                "Get the weather for a city.",
                json!({
                    "type": "object",
                    "properties": {
                        "city": { "type": "string" },
                        "unit": { "type": "string", "enum": ["c", "f"] }
                    },
                    "required": ["city", "unit"],
                    "additionalProperties": false
                }),
            )];
        }
        if matches!(
            scenario,
            Scenario::ZeroArgToolCallCleanStop | Scenario::CancelOnItem
        ) {
            // The tool of the capture: no arguments, as its schema says.
            req.tools = vec![ToolDef::new(
                "get_current_time",
                "Return the current server time. Takes no arguments.",
                json!({
                    "type": "object",
                    "properties": {},
                    "required": [],
                    "additionalProperties": false
                }),
            )];
        }
        req
    }

    /// Build a real `OpenAiModel` (Responses backend) pointed at a local
    /// plain-HTTP endpoint.
    fn build_model_against(base_url: &str) -> OpenAiModel {
        OpenAiModel::responses(MODEL_ID)
            .api_key("sk-conformance-test")
            .base_url(base_url)
            .build()
            .expect("openai/responses model should build with an explicit api key and base url")
    }

    /// See the module-level docs on this file for the fixture provenance
    /// rules this subject follows.
    struct OpenAiResponses;

    #[async_trait::async_trait]
    impl StreamUnderTest for OpenAiResponses {
        fn name(&self) -> &'static str {
            "openai/responses"
        }

        fn encodes_stop_reason(&self, scenario: Scenario) -> bool {
            // MEASURED from the bytes about to be served — deliberately not
            // `scenario.expects_stop_reason()`. See the crate's `declines`
            // module doc and `bedrock::encodes_stop_reason` for why that
            // restatement would make the harness's cross-check dead code.
            script(scenario)
                .map(|script| {
                    script
                        .chunks
                        .iter()
                        .any(|chunk| contains(chunk, COMPLETED_MARKER))
                })
                .unwrap_or(false)
        }

        fn fixture_tool_name(&self) -> &'static str {
            TOOL_NAME
        }

        fn fixture_finish_reason(&self, scenario: Scenario) -> Option<FinishReason> {
            // Exhaustive on purpose, with no `_` arm — see
            // `bedrock::fixture_finish_reason` for why.
            match scenario {
                // The harness does not check the finish reason of a cancelled run.
                Scenario::CancelOnItem => None,
                Scenario::CleanStop | Scenario::ErrorAfterTerminalEvent => Some(FinishReason::Stop),
                Scenario::ToolCallCleanStop
                | Scenario::ParallelToolCallCleanStop
                | Scenario::ZeroArgToolCallCleanStop
                | Scenario::ReasoningCleanStop => Some(FinishReason::ToolCalls),
                Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::CancelMidGeneration => None,
                // Declined; never reached.
                Scenario::ErrorBeforeEndSentinel
                | Scenario::TruncatedAfterStopReason
                | Scenario::ErrorAfterStopReason
                | Scenario::CancelAfterStopReason
                | Scenario::FragmentedToolName
                | Scenario::ThinkingToolCallCleanStop => None,
            }
        }

        fn fixture_channel_order(&self, scenario: Scenario) -> Option<&'static [Channel]> {
            match scenario {
                // The item order of the reasoning recording. The recording has
                // no text, so this subject covers no text run after reasoning.
                Scenario::ReasoningCleanStop => Some(&[Channel::Reasoning, Channel::Tool]),
                // The harness checks no channel order for the other scenarios
                // that this subject serves.
                _ => None,
            }
        }

        fn fixture_calls(&self, scenario: Scenario) -> &'static [ExpectedCall] {
            // Exhaustive on purpose, with no `_` arm — see
            // `bedrock::fixture_finish_reason` for why.
            match scenario {
                Scenario::CancelOnItem => &[],
                // The two calls of the parallel capture.
                Scenario::ParallelToolCallCleanStop => PARALLEL_CALLS,
                // The one call of the zero-argument capture.
                Scenario::ZeroArgToolCallCleanStop => ZERO_ARG_CALLS,
                // The one call of the reasoning recording.
                Scenario::ReasoningCleanStop => REASONING_CALLS,
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::ErrorAfterTerminalEvent
                | Scenario::ErrorBeforeEndSentinel
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason
                | Scenario::FragmentedToolName
                | Scenario::ToolCallCleanStop
                | Scenario::ThinkingToolCallCleanStop => &[],
            }
        }

        fn cancel_trigger(&self) -> Option<CancelTrigger> {
            Some(CancelTrigger::FirstUsage)
        }

        async fn stream(&self, scenario: Scenario, cancel: CancellationToken) -> Outcome {
            match scenario {
                // `Usage`/`Finish` are built from one upstream event with no
                // earlier point at which a stop reason is buffered but
                // unflushed, and there is no flush-on-EOF path either. See
                // the module doc's "Why this subject declines its
                // scenarios" section.
                Scenario::TruncatedAfterStopReason
                | Scenario::ErrorAfterStopReason
                | Scenario::CancelAfterStopReason => {
                    return Outcome::Declined("stop reason and Finish are the same event")
                }
                // No data event follows the terminal event (SMA-898).
                Scenario::ErrorBeforeEndSentinel => {
                    return Outcome::Declined("the terminal event is the last data event")
                }
                // The whole function `name` arrives in `output_item.added`;
                // there is no second event a fragment could split across.
                Scenario::FragmentedToolName => {
                    return Outcome::Declined("name arrives whole in output_item.added")
                }
                Scenario::ThinkingToolCallCleanStop => {
                    return Outcome::Declined("the translator sends no call-scoped `ProviderData`")
                }
                _ => {}
            }

            let script =
                script(scenario).expect("a scenario this subject serves must have a script");
            let mut server = PacedServer::start(script).await;
            let gate = server.take_gate();
            let model = build_model_against(&server.base_url());

            let stream = model
                .invoke(request(scenario), cancel)
                .await
                .expect("openai/responses invoke should reach the local paced server");

            Outcome::Served { stream, gate }
        }
    }

    /// Whether `haystack` contains `needle` as a contiguous byte run.
    /// Duplicated per subject module by design — see `bedrock::contains`.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// `CancelOnItem` sends the captured zero-argument bytes with a gate directly
    /// after the chunk that carries the trigger's event.
    #[test]
    fn cancel_on_item_script_gates_after_the_trigger_chunk() {
        // The event of the first `Usage`.
        const TRIGGER_EVENT: &[u8] = b"response.completed";
        let gated = script(Scenario::CancelOnItem).expect("served");
        let base = script(Scenario::ZeroArgToolCallCleanStop).expect("served");
        assert_eq!(gated.chunks, base.chunks);
        assert_eq!(gated.ending, base.ending);
        let trigger_chunk = gated
            .chunks
            .iter()
            .position(|c| contains(c, TRIGGER_EVENT))
            .expect("the trigger's event is in the script");
        assert_eq!(gated.gate_after, Some(trigger_chunk + 1));
    }

    /// The soundness claim behind
    /// [`OpenAiResponses::encodes_stop_reason`]'s substring scan:
    /// [`COMPLETED_MARKER`] occurs in [`completed`]'s output and in no other
    /// hand-built frame — in particular, not in an ordinary content delta or
    /// any of the hand-built tool-call frames, none of which carry a `type`
    /// value starting with `response.completed`.
    /// `parallel_script_is_the_capture` and `reasoning_script_is_the_capture`
    /// check that each of those captured bodies has exactly one such frame.
    #[test]
    fn scan_finds_only_the_terminal_event() {
        assert!(
            contains(&completed(json!([]), 8, 6), COMPLETED_MARKER),
            "the completed event must carry the marker, or the scan measures nothing"
        );

        for (name, frame) in [
            ("content delta", text_delta("Hel")),
            (
                "output_item.added",
                output_item_added(TOOL_ITEM_ID, TOOL_CALL_ID, TOOL_NAME),
            ),
            (
                "function_call_arguments.delta",
                function_call_arguments_delta(TOOL_ITEM_ID, "{\""),
            ),
            (
                "function_call_arguments.done",
                function_call_arguments_done(TOOL_ITEM_ID, "{\"city\":\"Berlin\"}"),
            ),
            (
                "output_item.done",
                output_item_done(
                    TOOL_ITEM_ID,
                    TOOL_CALL_ID,
                    TOOL_NAME,
                    "{\"city\":\"Berlin\"}",
                ),
            ),
        ] {
            assert!(
                !contains(&frame, COMPLETED_MARKER),
                "{name} contains the response.completed marker, so the scan would report a stop \
                 reason for scripts that encode none."
            );
        }
    }

    /// `ErrorAfterTerminalEvent` sends the `CleanStop` bytes and then aborts.
    /// With `Ending::Clean` the scenario would pass without a cut.
    #[test]
    fn error_after_terminal_event_script_cuts_after_the_turn() {
        let cut = script(Scenario::ErrorAfterTerminalEvent).expect("served");
        assert_eq!(cut.ending, Ending::Abort);
        assert_eq!(cut.gate_after, None);
        assert_eq!(cut.chunks, script(Scenario::CleanStop).unwrap().chunks);
    }

    /// Label: CAPTURED, from `POST https://api.openai.com/v1/responses`, wire
    /// model `gpt-5.4-mini-2026-03-17`. The capture ran on 2026-12-28 at
    /// 19:55:11 UTC. The request is
    /// `tests/provider-stream-conformance/fixtures/openai_responses/parallel_tool_calls.request.json`.
    /// The file is `fixtures/openai_responses/parallel_tool_calls.raw`. It is
    /// 7526 bytes. Its SHA-256 is
    /// `49446f245aa30c836d3c998c41a9d0cabdc74470ca035bd2b9d52729473be4fc`.
    /// No test checks the SHA-256. The file has no header, as in the SMA-860
    /// `.raw` convention (see `.gitattributes`).
    ///
    /// Finding: the stream has two `get_weather` calls, at `output_index` 0
    /// and 1. Each call is an `output_item.added`, one complete argument
    /// delta, `function_call_arguments.done` and `output_item.done`. The
    /// first call is complete before the second call starts. The
    /// `response.completed` event repeats both calls in `output`.
    ///
    /// The script reads the file, so the comparison of the joined chunks with
    /// the file cannot fail today. It protects against a later change of the
    /// script source.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn parallel_script_is_the_capture() {
        assert_eq!(PARALLEL_RAW.len(), 7526);
        let script = script(Scenario::ParallelToolCallCleanStop).expect("served");
        assert_eq!(script.ending, Ending::Clean);
        assert_eq!(script.gate_after, None);
        assert_eq!(script.chunks.len(), 11);
        assert_eq!(script.chunks.concat(), PARALLEL_RAW);
        let stops = script
            .chunks
            .iter()
            .filter(|c| contains(c, COMPLETED_MARKER))
            .count();
        assert_eq!(stops, 1);

        // The top-level key only. `response.completed` has none.
        let indexes: Vec<u64> = script
            .chunks
            .iter()
            .filter_map(|chunk| captured_json(chunk))
            .filter_map(|value| value["output_index"].as_u64())
            .collect();
        assert_calls_in_sequence(&indexes);

        // The last event repeats both calls.
        let last = script.chunks.last().expect("the script has chunks");
        assert!(contains(last, COMPLETED_MARKER));
        let last_json = captured_json(last).expect("the last event is JSON");
        assert_eq!(last_json.get("output_index"), None);
        assert!(contains(last, b"Berlin"));
        assert!(contains(last, b"Paris"));
    }

    /// Label: CAPTURED, from `POST https://api.openai.com/v1/responses`, wire
    /// model `gpt-6.1-sol`. The capture ran on 2026-11-14 at 15:40:20 UTC (from
    /// `created_at`). The file is
    /// `fixtures/openai_responses/reasoning_tool_call.raw`. It is 36455 bytes.
    /// Its SHA-256 is
    /// `06d5e8721b82ce9429792cadc598b394531cf7211e03591a5835188a1f43c333`.
    /// No test checks the SHA-256. The file has no header, as in the SMA-860
    /// `.raw` convention (see `.gitattributes`).
    ///
    /// Request: not recorded. The `response.created` event shows the tools
    /// `read_file` and `get_weather`, effort `medium` and summary `detailed`.
    ///
    /// Origin: the SMA-769 recording in the paigasus-core repository. This repo
    /// also has it, with a comment header, as
    /// `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_reasoning_then_call_recorded.txt`.
    /// `cmp` found the bytes identical on 2026-12-30.
    ///
    /// Finding:
    ///
    /// 1. Output item 0 is a reasoning item with 66
    ///    `response.reasoning_summary_text.delta` events, in one summary part.
    /// 2. Output item 1 is a `get_weather` call with 10 argument deltas.
    /// 3. `response.completed` ends the stream.
    ///
    /// The script reads the file, so the comparison of the joined chunks with
    /// the file cannot fail today. It protects against a later change of the
    /// script source.
    ///
    /// The test also checks that the reasoning text is not blank. The floor of
    /// `ReasoningCleanStop` accepts an empty `ReasoningDelta`, so the floor
    /// alone does not show that the capture has reasoning text.
    ///
    /// Removed: nothing. Added: nothing. Changed: nothing.
    #[test]
    fn reasoning_script_is_the_capture() {
        assert_eq!(REASONING_RAW.len(), 36455);
        let script = script(Scenario::ReasoningCleanStop).expect("served");
        assert_eq!(script.ending, Ending::Clean);
        assert_eq!(script.gate_after, None);
        assert_eq!(script.chunks.len(), 87);
        assert_eq!(script.chunks.concat(), REASONING_RAW);

        let events: Vec<serde_json::Value> = script
            .chunks
            .iter()
            .map(|c| captured_json(c).expect("this wire has no [DONE]"))
            .collect();
        assert_eq!(
            runs(events.iter().map(|e| e["type"].as_str().expect("a type"))),
            [
                ("response.created", 1),
                ("response.in_progress", 1),
                ("response.output_item.added", 1),
                ("response.reasoning_summary_part.added", 1),
                ("response.reasoning_summary_text.delta", 66),
                ("response.reasoning_summary_text.done", 1),
                ("response.reasoning_summary_part.done", 1),
                ("response.output_item.done", 1),
                ("response.output_item.added", 1),
                ("response.function_call_arguments.delta", 10),
                ("response.function_call_arguments.done", 1),
                ("response.output_item.done", 1),
                ("response.completed", 1),
            ]
        );
        let stops = script
            .chunks
            .iter()
            .filter(|c| contains(c, COMPLETED_MARKER))
            .count();
        assert_eq!(stops, 1);

        // The top-level key only. The reasoning item is first, then the call.
        let mut items: Vec<u64> = events
            .iter()
            .filter_map(|e| e["output_index"].as_u64())
            .collect();
        items.dedup();
        assert_eq!(items, [0, 1]);

        let reasoning: String = events
            .iter()
            .filter(|e| e["type"] == "response.reasoning_summary_text.delta")
            .map(|e| e["delta"].as_str().expect("a text delta"))
            .collect();
        assert!(!reasoning.trim().is_empty());
    }

    #[tokio::test]
    async fn conforms() {
        assert_conforms(&OpenAiResponses).await;
    }
}
