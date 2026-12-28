//! Translate Gemini SSE chunks into core `ModelEvent`s.

use paigasus_helikon_core::{FinishReason, ModelError, ModelEvent};

use crate::cut_guard::{ChunkFacts, CutState};
use crate::sse::GeminiChunk;
use crate::PROVIDER_DATA_KEY;

/// Stateful translator from Gemini SSE chunks to core `ModelEvent`s.
pub(crate) struct StreamTranslator {
    fn_index: usize,
    call_index: usize,
    model_id: String,
    api: &'static str,
    saw_function_call: bool,
    finish_reason: Option<String>,
    cut_state: CutState,
}

impl StreamTranslator {
    pub(crate) fn new(model_id: String, api: &'static str) -> Self {
        Self {
            fn_index: 0,
            call_index: 0,
            model_id,
            api,
            saw_function_call: false,
            finish_reason: None,
            cut_state: CutState::Open,
        }
    }

    pub(crate) fn consume(&mut self, chunk: GeminiChunk) -> Vec<Result<ModelEvent, ModelError>> {
        let mut out = Vec::new();

        // An in-stream error ends the stream. Other fields of the chunk are
        // ignored, and no `Finish` follows.
        if let Some(error) = &chunk.error {
            out.push(Err(crate::error::classify_in_stream(error)));
            return out;
        }

        if let Some(pf) = &chunk.prompt_feedback {
            if let Some(reason) = &pf.block_reason {
                out.push(Err(ModelError::Refused {
                    reason: format!("prompt blocked: {reason}"),
                }));
                return out;
            }
        }

        // Read the facts before the code below moves the fields.
        self.cut_state = if has_unusable_stop(&chunk) {
            // The reason replaces the buffered one, so a cut must stay an error.
            self.cut_state.after_unusable()
        } else {
            self.cut_state.after(chunk_facts(&chunk))
        };

        if let Some(cand) = chunk.candidates.into_iter().next() {
            if let Some(content) = cand.content {
                for part in content.parts {
                    if let Some(text) = part.text {
                        out.push(Ok(ModelEvent::TokenDelta { text }));
                    } else if let Some(fc) = part.function_call {
                        self.saw_function_call = true;
                        let call_id = fc.id.unwrap_or_else(|| {
                            let id = format!("fc_{}", self.fn_index);
                            self.fn_index += 1;
                            id
                        });
                        out.push(Ok(ModelEvent::ToolCallDelta {
                            call_id: call_id.clone(),
                            name: Some(fc.name),
                            args_delta: fc.args.to_string(),
                        }));
                        let index = self.call_index;
                        self.call_index += 1;
                        let sig = part.thought_signature.as_ref().and_then(|v| v.as_str());
                        let data = match sig {
                            Some(sig) => serde_json::json!({
                                "index": index,
                                "thoughtSignature": sig,
                                "model": self.model_id,
                                "api": self.api,
                            }),
                            None => serde_json::json!({ "index": index }),
                        };
                        out.push(Ok(ModelEvent::ProviderData {
                            provider: PROVIDER_DATA_KEY.to_owned(),
                            call_id: Some(call_id),
                            data,
                        }));
                    }
                }
            }
            if let Some(fr) = cand.finish_reason {
                self.finish_reason = Some(fr);
            }
        }

        if let Some(u) = chunk.usage_metadata {
            out.push(Ok(ModelEvent::Usage {
                input_tokens: u.prompt_token_count,
                output_tokens: u.candidates_token_count,
                cached_input_tokens: u.cached_content_token_count,
                cache_creation_input_tokens: None,
                reasoning_tokens: u.thoughts_token_count,
            }));
        }

        out
    }

    /// Record a data chunk that the driver could not parse and skipped.
    pub(crate) fn note_skipped_chunk(&mut self) {
        // The chunk can hold content, so the turn is not known to be whole.
        self.cut_state = CutState::Spoiled;
    }

    /// Whether the turn is complete if the body is cut now (SMA-898).
    pub(crate) fn complete_if_cut(&self) -> bool {
        self.cut_state == CutState::Complete
    }

    /// Emit the terminal `Finish` — only when a `finishReason` was observed.
    ///
    /// Returns plain events, not `Result`s: this flush cannot fail. It only
    /// releases the buffered stop reason. (SMA-564: a translator whose flush
    /// can fail returns `Vec<Result<ModelEvent, ModelError>>`.)
    pub(crate) fn finish(&mut self) -> Vec<ModelEvent> {
        let Some(reason) = self.finish_reason.take() else {
            return Vec::new();
        };
        let fr = match reason.as_str() {
            "STOP" if self.saw_function_call => FinishReason::ToolCalls,
            "STOP" => FinishReason::Stop,
            // `CONTINUATION`: the per-request token limit cut the output
            // (SMA-864).
            "MAX_TOKENS" | "CONTINUATION" => FinishReason::Length,
            // The image and escalation values are filters too (SMA-864).
            "SAFETY"
            | "RECITATION"
            | "PROHIBITED_CONTENT"
            | "BLOCKLIST"
            | "SPII"
            | "IMAGE_SAFETY"
            | "IMAGE_PROHIBITED_CONTENT"
            | "IMAGE_RECITATION"
            | "ESCALATION" => FinishReason::ContentFilter,
            // The model ended the turn with a tool call that is not valid
            // (SMA-870, spec section 6). `MISSING_THOUGHT_SIGNATURE` stays
            // `Other`: it is a request error on our side.
            "MALFORMED_FUNCTION_CALL"
            | "UNEXPECTED_TOOL_CALL"
            | "TOO_MANY_TOOL_CALLS"
            | "MALFORMED_RESPONSE" => FinishReason::MalformedOutput(reason.clone()),
            other => FinishReason::Other(other.to_owned()),
        };
        vec![ModelEvent::Finish { reason: fr }]
    }
}

/// `true` if `reason` is not blank and not `FINISH_REASON_UNSPECIFIED`.
fn is_usable_stop(reason: &str) -> bool {
    !reason.trim().is_empty() && reason != "FINISH_REASON_UNSPECIFIED"
}

/// `true` if `chunk` has a stop reason that is not usable.
fn has_unusable_stop(chunk: &GeminiChunk) -> bool {
    chunk
        .candidates
        .first()
        .and_then(|c| c.finish_reason.as_deref())
        .is_some_and(|r| !is_usable_stop(r))
}

/// What `chunk` says about the end of the turn.
///
/// Content is non-empty text, a `functionCall`, or a part with neither `text`
/// nor `functionCall`. `CONTINUATION` says that the output is not complete.
fn chunk_facts(chunk: &GeminiChunk) -> ChunkFacts {
    let cand = chunk.candidates.first();
    let reason = cand.and_then(|c| c.finish_reason.as_deref());
    ChunkFacts {
        contradicts: reason == Some("CONTINUATION"),
        content: cand.and_then(|c| c.content.as_ref()).is_some_and(|c| {
            c.parts.iter().any(|p| {
                p.function_call.is_some() || p.text.as_deref().is_none_or(|t| !t.is_empty())
            })
        }),
        stop: reason.is_some_and(is_usable_stop),
        usage: chunk
            .usage_metadata
            .as_ref()
            .is_some_and(|u| u.prompt_token_count != 0 || u.candidates_token_count != 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(j: serde_json::Value) -> GeminiChunk {
        serde_json::from_value(j).unwrap()
    }

    #[test]
    fn text_delta_emitted() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [ { "text": "hello" } ] } } ]
        })));
        assert!(matches!(&evs[0], Ok(ModelEvent::TokenDelta { text }) if text == "hello"));
    }

    #[test]
    fn function_call_uses_native_id() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [
                { "functionCall": { "id": "fc_x", "name": "search", "args": {"q":"c"} } }
            ] } } ]
        })));
        match &evs[0] {
            Ok(ModelEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            }) => {
                assert_eq!(call_id, "fc_x");
                assert_eq!(name.as_deref(), Some("search"));
                assert!(args_delta.contains("\"q\""));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn function_call_without_id_synthesizes() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [ { "functionCall": { "name": "x", "args": {} } } ] } } ]
        })));
        match &evs[0] {
            Ok(ModelEvent::ToolCallDelta { call_id, .. }) => assert!(!call_id.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn usage_maps_thoughts_to_reasoning_tokens() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "usageMetadata": { "promptTokenCount": 10, "candidatesTokenCount": 5,
                "cachedContentTokenCount": 2, "thoughtsTokenCount": 3 }
        })));
        match &evs[0] {
            Ok(ModelEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
                cache_creation_input_tokens,
                reasoning_tokens,
            }) => {
                assert_eq!(*cache_creation_input_tokens, None);
                assert_eq!(*input_tokens, 10);
                assert_eq!(*output_tokens, 5);
                assert_eq!(*cached_input_tokens, Some(2));
                assert_eq!(*reasoning_tokens, Some(3));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn finish_reason_stop_emitted_on_finish() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let _ = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [ { "text": "hi" } ] }, "finishReason": "STOP" } ]
        })));
        let fin = t.finish();
        assert!(matches!(
            &fin[0],
            ModelEvent::Finish {
                reason: FinishReason::Stop
            }
        ));
    }

    #[test]
    fn finish_with_function_call_is_tool_calls() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let _ = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [ { "functionCall": { "name": "x", "args": {} } } ] }, "finishReason": "STOP" } ]
        })));
        let fin = t.finish();
        assert!(matches!(
            &fin[0],
            ModelEvent::Finish {
                reason: FinishReason::ToolCalls
            }
        ));
    }

    #[test]
    fn truncated_stream_emits_no_finish() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let _ = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [ { "text": "partial" } ] } } ]
        })));
        assert!(t.finish().is_empty());
    }

    #[test]
    fn blocked_prompt_is_refused() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(
            serde_json::json!({ "promptFeedback": { "blockReason": "SAFETY" } }),
        ));
        assert!(matches!(&evs[0], Err(ModelError::Refused { .. })));
    }

    #[test]
    fn safety_finish_maps_to_content_filter() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let _ = t.consume(chunk(
            serde_json::json!({ "candidates": [ { "finishReason": "SAFETY" } ] }),
        ));
        let fin = t.finish();
        assert!(matches!(
            &fin[0],
            ModelEvent::Finish {
                reason: FinishReason::ContentFilter
            }
        ));
    }

    /// SMA-864 sweep: every Gemini `FinishReason` that the API reference
    /// documents as a cut or a filter maps to `Length` or `ContentFilter`.
    /// The tool call failures map to `MalformedOutput` (SMA-870). The other
    /// values stay in `Other`.
    #[test]
    fn finish_reason_sweep_maps_cut_and_filtered_values() {
        for (raw, expected) in [
            ("MAX_TOKENS", FinishReason::Length),
            ("CONTINUATION", FinishReason::Length),
            ("SAFETY", FinishReason::ContentFilter),
            ("RECITATION", FinishReason::ContentFilter),
            ("PROHIBITED_CONTENT", FinishReason::ContentFilter),
            ("BLOCKLIST", FinishReason::ContentFilter),
            ("SPII", FinishReason::ContentFilter),
            ("IMAGE_SAFETY", FinishReason::ContentFilter),
            ("IMAGE_PROHIBITED_CONTENT", FinishReason::ContentFilter),
            ("IMAGE_RECITATION", FinishReason::ContentFilter),
            ("ESCALATION", FinishReason::ContentFilter),
            ("LANGUAGE", FinishReason::Other("LANGUAGE".to_owned())),
            ("OTHER", FinishReason::Other("OTHER".to_owned())),
            (
                "MALFORMED_FUNCTION_CALL",
                FinishReason::MalformedOutput("MALFORMED_FUNCTION_CALL".to_owned()),
            ),
            (
                "UNEXPECTED_TOOL_CALL",
                FinishReason::MalformedOutput("UNEXPECTED_TOOL_CALL".to_owned()),
            ),
            (
                "TOO_MANY_TOOL_CALLS",
                FinishReason::MalformedOutput("TOO_MANY_TOOL_CALLS".to_owned()),
            ),
            (
                "MALFORMED_RESPONSE",
                FinishReason::MalformedOutput("MALFORMED_RESPONSE".to_owned()),
            ),
            (
                "MISSING_THOUGHT_SIGNATURE",
                FinishReason::Other("MISSING_THOUGHT_SIGNATURE".to_owned()),
            ),
            (
                "PUP_LIMITED_DISABLED",
                FinishReason::Other("PUP_LIMITED_DISABLED".to_owned()),
            ),
        ] {
            let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
            let _ = t.consume(chunk(
                serde_json::json!({ "candidates": [ { "finishReason": raw } ] }),
            ));
            let fin = t.finish();
            assert!(
                matches!(&fin[0], ModelEvent::Finish { reason } if *reason == expected),
                "{raw}: expected {expected:?}, got {fin:?}"
            );
        }
    }

    /// A chunk with a function call part and a malformed finish reason ends
    /// as `MalformedOutput`, not `ToolCalls`.
    /// SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870) or 2026-11-29 (SMA-873).
    /// See the SMA-873 probe record in
    /// docs/superpowers/specs/2026-11-29-sma-873-malformed-stop-traces-design.md.
    /// The chunk is built by hand.
    #[test]
    fn malformed_function_call_with_function_call_part() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "candidates": [ {
                "content": { "parts": [
                    { "functionCall": { "id": "call_1", "name": "search", "args": {} } }
                ] },
                "finishReason": "MALFORMED_FUNCTION_CALL"
            } ]
        })));
        assert!(evs
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::ToolCallDelta { .. }))));
        let fin = t.finish();
        assert!(matches!(
            &fin[0],
            ModelEvent::Finish {
                reason: FinishReason::MalformedOutput(s)
            } if s == "MALFORMED_FUNCTION_CALL"
        ));
    }

    fn data_of(ev: &Result<ModelEvent, ModelError>) -> (&Option<String>, &serde_json::Value) {
        match ev {
            Ok(ModelEvent::ProviderData {
                provider,
                call_id,
                data,
            }) => {
                assert_eq!(provider, "gemini");
                (call_id, data)
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn signed_function_call_emits_provider_data() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [
                { "functionCall": { "id": "call_1", "name": "search", "args": {} },
                  "thoughtSignature": "SIG_A" }
            ] } } ]
        })));
        assert_eq!(evs.len(), 2);
        assert!(
            matches!(&evs[0], Ok(ModelEvent::ToolCallDelta { call_id, .. }) if call_id == "call_1")
        );
        let (call_id, data) = data_of(&evs[1]);
        assert_eq!(call_id.as_deref(), Some("call_1"));
        assert_eq!(
            *data,
            serde_json::json!({"index":0,"thoughtSignature":"SIG_A","model":"gemini-3.8-flash","api":"developer"})
        );
    }

    #[test]
    fn unsigned_call_gets_index_only() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [
                { "functionCall": { "id": "a", "name": "x", "args": {} }, "thoughtSignature": "SIG_A" },
                { "functionCall": { "id": "b", "name": "y", "args": {} } }
            ] } } ]
        })));
        assert_eq!(evs.len(), 4);
        let (call_id, data) = data_of(&evs[3]);
        assert_eq!(call_id.as_deref(), Some("b"));
        assert_eq!(*data, serde_json::json!({"index":1}));
    }

    #[test]
    fn index_counts_across_chunks() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let one = |id: &str| {
            chunk(serde_json::json!({
                "candidates": [ { "content": { "parts": [
                    { "functionCall": { "id": id, "name": "x", "args": {} } }
                ] } } ]
            }))
        };
        let first = t.consume(one("a"));
        let second = t.consume(one("b"));
        assert_eq!(*data_of(&first[1]).1, serde_json::json!({"index":0}));
        assert_eq!(*data_of(&second[1]).1, serde_json::json!({"index":1}));
    }

    #[test]
    fn synthesized_id_matches_provider_data() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [
                { "functionCall": { "name": "x", "args": {} } }
            ] } } ]
        })));
        assert!(
            matches!(&evs[0], Ok(ModelEvent::ToolCallDelta { call_id, .. }) if call_id == "fc_0")
        );
        assert_eq!(data_of(&evs[1]).0.as_deref(), Some("fc_0"));
    }

    #[test]
    fn text_signature_is_ignored() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [
                { "text": "hi", "thoughtSignature": "SIG_T" }
            ] } } ]
        })));
        assert_eq!(evs.len(), 1);
        assert!(matches!(&evs[0], Ok(ModelEvent::TokenDelta { text }) if text == "hi"));
    }
    #[test]
    fn non_string_signature_keeps_the_call() {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        let evs = t.consume(chunk(serde_json::json!({
            "candidates": [ { "content": { "parts": [
                { "functionCall": { "id": "a", "name": "x", "args": {} }, "thoughtSignature": 5 }
            ] } } ]
        })));
        assert_eq!(evs.len(), 2);
        assert!(matches!(&evs[0], Ok(ModelEvent::ToolCallDelta { call_id, .. }) if call_id == "a"));
        assert_eq!(*data_of(&evs[1]).1, serde_json::json!({"index":0}));
    }

    // SMA-898: what a cut body means. All chunks below are HAND-AUTHORED, not
    // captured (SMA-898).

    fn usage() -> serde_json::Value {
        serde_json::json!({ "promptTokenCount": 1, "candidatesTokenCount": 1 })
    }

    fn candidate(part: serde_json::Value, reason: Option<&str>) -> serde_json::Value {
        let mut c = serde_json::json!({ "content": { "parts": [ part ] } });
        if let Some(reason) = reason {
            c["finishReason"] = reason.into();
        }
        c
    }

    /// One text part, a finish reason, and usage.
    fn stop(reason: &str) -> serde_json::Value {
        serde_json::json!({
            "candidates": [ candidate(serde_json::json!({ "text": "a" }), Some(reason)) ],
            "usageMetadata": usage()
        })
    }

    fn usage_only() -> serde_json::Value {
        serde_json::json!({ "usageMetadata": usage() })
    }

    fn part_only(part: serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "candidates": [ candidate(part, None) ] })
    }

    fn after(chunks: &[serde_json::Value]) -> StreamTranslator {
        let mut t = StreamTranslator::new("gemini-3.8-flash".to_owned(), "developer");
        for c in chunks {
            let _ = t.consume(chunk(c.clone()));
        }
        t
    }

    #[test]
    fn stop_with_usage_is_complete() {
        assert!(after(&[stop("STOP")]).complete_if_cut());
    }

    #[test]
    fn stop_without_usage_is_not_complete() {
        let c = serde_json::json!({
            "candidates": [ candidate(serde_json::json!({ "text": "a" }), Some("STOP")) ]
        });
        assert!(!after(&[c]).complete_if_cut());
    }

    #[test]
    fn empty_text_part_after_stop_keeps_complete() {
        let t = after(&[stop("STOP"), part_only(serde_json::json!({ "text": "" }))]);
        assert!(t.complete_if_cut());
    }

    #[test]
    fn function_call_after_stop_spoils() {
        let call = serde_json::json!({ "functionCall": { "name": "x", "args": {} } });
        let t = after(&[stop("STOP"), part_only(call), usage_only()]);
        assert!(!t.complete_if_cut());
    }

    #[test]
    fn unknown_part_after_stop_spoils() {
        let part = serde_json::json!({ "executableCode": {} });
        assert!(!after(&[stop("STOP"), part_only(part)]).complete_if_cut());
    }

    #[test]
    fn continuation_never_completes() {
        assert!(!after(&[stop("CONTINUATION"), usage_only()]).complete_if_cut());
    }

    #[test]
    fn continuation_after_stop_spoils() {
        assert!(!after(&[stop("STOP"), stop("CONTINUATION")]).complete_if_cut());
    }

    #[test]
    fn blank_or_unspecified_stop_does_not_count() {
        for reason in ["", "FINISH_REASON_UNSPECIFIED"] {
            assert!(!after(&[stop(reason)]).complete_if_cut(), "{reason:?}");
        }
    }

    #[test]
    fn unusable_stop_after_a_complete_turn_spoils() {
        for reason in ["", "FINISH_REASON_UNSPECIFIED"] {
            let late = serde_json::json!({ "candidates": [ { "finishReason": reason } ] });
            assert!(
                !after(&[stop("STOP"), late]).complete_if_cut(),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn unusable_stop_before_the_stop_changes_nothing() {
        let early = serde_json::json!({ "candidates": [ { "finishReason": "" } ] });
        assert!(after(&[early, stop("STOP")]).complete_if_cut());
    }

    #[test]
    fn zero_usage_does_not_count() {
        let c = serde_json::json!({
            "candidates": [ candidate(serde_json::json!({ "text": "a" }), Some("STOP")) ],
            "usageMetadata": {}
        });
        assert!(!after(&[c]).complete_if_cut());
    }

    #[test]
    fn skipped_chunk_before_stop_spoils() {
        let mut t = after(&[]);
        t.note_skipped_chunk();
        let _ = t.consume(chunk(stop("STOP")));
        assert!(!t.complete_if_cut());
    }

    #[test]
    fn skipped_chunk_after_stop_spoils() {
        let mut t = after(&[stop("STOP")]);
        t.note_skipped_chunk();
        assert!(!t.complete_if_cut());
    }
}
