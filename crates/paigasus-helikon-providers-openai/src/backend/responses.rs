//! Responses API backend.
//!
//! Always streams. `build_request` sets `stream: true` itself, because the
//! crate's own SSE transport (`post_sse`) does not set it. Each `data:` string
//! is parsed by `parse_event`, and [`ResponsesTranslator`] turns the events
//! into `ModelEvent`s.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use async_openai::traits::EventType as _;
use async_openai::types::responses::{
    CreateResponse, FunctionTool, IncludeEnum, InputItem, InputParam, Item as VendorItem,
    OutputItem, OutputStatus, Reasoning, ResponseFormatJsonSchema, ResponseStreamEvent,
    ResponseTextParam, ResponseUsage, Status, TextResponseFormatConfiguration, Tool,
    ToolChoiceOptions, ToolChoiceParam,
};
use async_stream::stream;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, FinishReason, Model as _, ModelError, ModelEvent, ModelRequest,
    ResponseFormat, ToolChoice,
};

use crate::backend::event::{parse_json, parse_value, ParseFailure, SafeType};
use crate::backend::inband::map_inband_error;
use crate::backend::transport::{post_sse, PostError};
use crate::error::{classify_api_error, inband_status, model_error_kind, ErrorOrigin};
use crate::model::OpenAiModel;
use crate::translate::{
    layout::{Capture, Origin},
    request::{to_input_items, Replay},
    tools::to_strict_schema,
};
use serde_json::Value;

/// Entry point for the Responses API backend. Always streams.
///
/// Builds a streaming Responses request with async-openai's request types.
/// The crate's own SSE transport (`post_sse`) sends it with no retry. Each
/// `data:` string is parsed to JSON by `parse_json`. A pre-pass (`prune_unread`)
/// then removes the output items and fields that the translator does not read
/// (SMA-901), and `parse_value` builds the typed event. Neither step puts
/// payload text in an error or a log line. [`ResponsesTranslator`] then turns the events into a
/// `BoxStream<Result<ModelEvent, ModelError>>`. Before the pre-pass, the translator reads the raw
/// JSON for the layout of the response ([`ResponsesTranslator::observe`]) and for the removed
/// input items ([`ResponsesTranslator::note_removed_input`]).
///
/// An `error` event does not go to the typed parse. The loop maps it from the raw JSON
/// ([`ResponsesTranslator::on_error_event`]), because a gateway can send it with no
/// `sequence_number` (SMA-983).
///
/// If the vendor refuses a stored reasoning item (`refused_reasoning`), the
/// loop sends the request one more time with no reasoning items, and logs one
/// WARN line. The error of the second request then counts. There is no third
/// request (SMA-980).
///
/// Cancellation via [`CancellationToken`] is honoured at both request futures
/// and each poll of the upstream SSE stream (`tokio::select!`
/// biased toward the cancel arm). The loop also checks the token before each
/// `Ok` item of a batch, so no item follows a cancel, also inside the items of
/// one SSE event (`response.completed` gives `Usage` and then `Finish`; SMA-894).
///
/// The pre-pass skips an `output_item.*` event of an unread item type. It
/// removes unread items from `response.output`. One WARN line names the removed
/// item types that `OutputItem` does not know (SMA-901).
///
/// A transport error goes through [`ResponsesTranslator::gate_stream_error`]. A
/// parse failure goes through [`ResponsesTranslator::on_parse_failure`]. After
/// the terminal event the loop drops both and keeps reading until the stream
/// ends (SMA-892). Before the terminal event the loop drops a parse failure
/// whose event type the translator does not use, and one WARN line lists the
/// dropped types (SMA-896). Any other parse failure ends the stream with an
/// error. If the stream ends with no terminal event after a dropped event,
/// [`ResponsesTranslator::end_of_stream`] gives an error, because the dropped
/// event can have been the terminal one.
pub(crate) async fn invoke(
    model: &OpenAiModel,
    request: ModelRequest,
    cancel: CancellationToken,
) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
    let body = build_request(model, &request, true)?;
    // The stream builds the second body from these, only if it needs one.
    let model = model.copy_for_stream();

    let s = stream! {
        let post_fut = post_sse(model.http.clone(), model.config.clone(), "/responses", &body);

        let mut response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            r = post_fut => r,
        };

        // Not a loop: one `invoke` sends two requests at most.
        if let Err(e) = &response {
            if refused_reasoning(e, &body) {
                tracing::warn!(
                    target: "paigasus::openai::responses",
                    model = %model.model_id,
                    status = e.status.map_or(0, |s| s.as_u16()),
                    "possibly refused reasoning item, sending the request again without reasoning"
                );
                let second = match build_request(&model, &request, false) {
                    Ok(second) => second,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                };
                let post_fut =
                    post_sse(model.http.clone(), model.config.clone(), "/responses", &second);
                response = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    r = post_fut => r,
                };
            }
        }
        // The stream can be long. It does not need the history.
        drop((request, body));

        let mut upstream = match response {
            Ok(s) => s,
            Err(e) => {
                yield Err(e.error);
                return;
            }
        };
        let origin = origin_of(&model);
        let model_id = model.model_id;

        let mut translator = ResponsesTranslator::with_origin(origin);
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                n = upstream.next() => n,
            };
            match next {
                None => {
                    translator.warn_unresolved_pending();
                    if let Some(e) = translator.end_of_stream() {
                        yield Err(e);
                    }
                    return;
                }
                Some(Err(e)) => {
                    match translator.gate_stream_error(e.error, "transport") {
                        Some(e) => {
                            yield Err(e);
                            return;
                        }
                        None => continue,
                    }
                }
                Some(Ok(data)) => {
                    let mut value = match parse_json(&data) {
                        Ok(value) => value,
                        Err(f) => {
                            match translator.on_parse_failure(f) {
                                Some(e) => {
                                    yield Err(e);
                                    return;
                                }
                                None => continue,
                            }
                        }
                    };
                    let event_type = value
                        .get("type")
                        .and_then(Value::as_str)
                        .map_or_else(|| "none".to_owned(), |t| SafeType::new(t).as_str().to_owned());
                    // Before the typed parse, which needs a `sequence_number`.
                    if value.get("type").and_then(Value::as_str) == Some("error") {
                        match translator.on_error_event(&value) {
                            Some(e) => {
                                yield Err(e);
                                return;
                            }
                            None => continue,
                        }
                    }
                    // Before the pre-pass, which removes the reasoning items,
                    // the messages and `input_transformations`.
                    translator.observe(&value);
                    translator.note_removed_input(&value, &model_id);
                    match prune_unread(&mut value) {
                        Prune::SkipEvent { item_type } => {
                            translator.note_removed_items(std::slice::from_ref(&item_type));
                            tracing::debug!(
                                target: "paigasus::openai::responses",
                                event_type = %event_type,
                                item_type = item_type.as_str(),
                                removed = 1_usize,
                                "pruned unread output items"
                            );
                            continue;
                        }
                        Prune::Keep { removed } => {
                            translator.note_removed_items(&removed);
                            if !removed.is_empty() {
                                tracing::debug!(
                                    target: "paigasus::openai::responses",
                                    event_type = %event_type,
                                    removed = removed.len(),
                                    "pruned unread output items"
                                );
                            }
                        }
                    }
                    let event = match parse_value::<ResponseStreamEvent>(value, data.len()) {
                        Ok(event) => event,
                        Err(f) => {
                            match translator.on_parse_failure(f) {
                                Some(e) => {
                                    yield Err(e);
                                    return;
                                }
                                None => continue,
                            }
                        }
                    };
                    match translator.consume(event) {
                        Ok(events) => {
                            for ev in events {
                                // No item after cancellation, so no Finish after cancel (SMA-894).
                                if cancel.is_cancelled() { return; }
                                yield Ok(ev);
                            }
                        }
                        Err(e) => {
                            yield Err(e);
                            return;
                        }
                    }
                }
            }
        }
    };

    Ok(Box::pin(s))
}

/// `true` if the answer to `body` can mean that the vendor refused one of its
/// reasoning items:
///
/// - status 400 with the code `invalid_encrypted_content`, and `body` has a
///   reasoning item, or
/// - status 400, 404 or 422 with any code, and `body` has a reasoning item with
///   no `encrypted_content`. A server that is not OpenAI can return such an
///   item and then refuse it, and a caller cannot remove it inside a tool loop.
///   A 404 is also the expected answer after OpenAI deletes a stored response.
///   A deletion was not tested. An answer for another reason also counts.
fn refused_reasoning(error: &PostError, body: &CreateResponse) -> bool {
    let InputParam::Items(items) = &body.input else {
        return false;
    };
    let reasoning: Vec<_> = items
        .iter()
        .filter_map(|item| match item {
            InputItem::Item(VendorItem::Reasoning(reasoning)) => Some(reasoning),
            _ => None,
        })
        .collect();
    let Some(status) = error.status.map(|status| status.as_u16()) else {
        return false;
    };
    let refused_code = status == 400
        && error.code.as_deref() == Some("invalid_encrypted_content")
        && !reasoning.is_empty();
    let refused_bare = matches!(status, 400 | 404 | 422)
        && reasoning
            .iter()
            .any(|item| item.encrypted_content.is_none());
    refused_code || refused_bare
}

/// The provider and model names that a layout records.
fn origin_of(model: &OpenAiModel) -> Origin {
    Origin {
        provider: model.provider().to_owned(),
        model: model.model_id.clone(),
    }
}

/// Build the typed request for the Responses API.
///
/// `reasoning: false` leaves all stored reasoning items out of the `input`.
fn build_request(
    model: &OpenAiModel,
    request: &ModelRequest,
    reasoning: bool,
) -> Result<CreateResponse, ModelError> {
    // With `previous_response_id` the vendor has the items of the history, so
    // the request does not replay them.
    let origin = origin_of(model);
    let replay = request
        .model_settings
        .previous_response_id
        .is_none()
        .then(|| Replay {
            origin: &origin,
            need_encrypted: model.store == Some(false),
            reasoning,
        });
    let input_items = to_input_items(&request.messages, replay.as_ref())
        .map_err(|e: serde_json::Error| ModelError::Other(anyhow::anyhow!(e)))?;

    let mut body = CreateResponse {
        model: Some(model.model_id.clone()),
        input: InputParam::Items(input_items),
        // The own SSE transport does not set the flag.
        stream: Some(true),
        store: model.store,
        reasoning: model.reasoning_effort.map(|effort| Reasoning {
            effort: Some(effort.to_wire()),
            ..Default::default()
        }),
        ..Default::default()
    };

    // Without a stored response, the next request can send the reasoning back
    // only as encrypted content.
    if model.store == Some(false) {
        body.include
            .get_or_insert_default()
            .push(IncludeEnum::ReasoningEncryptedContent);
    }

    // Tools.
    if !request.tools.is_empty() {
        let tools: Vec<Tool> = request
            .tools
            .iter()
            .map(|td| {
                Tool::Function(FunctionTool {
                    name: td.name.clone(),
                    description: Some(td.description.clone()),
                    parameters: Some(to_strict_schema(&td.schema)),
                    strict: Some(true),
                    defer_loading: None,
                    // Opt-in capabilities added by async-openai 0.42 that this
                    // SDK does not expose. All three are
                    // `skip_serializing_if = "Option::is_none"`, so `None`
                    // keeps the wire payload identical to the one we sent
                    // before the bump and lets the server apply its defaults.
                    //
                    // `async`: server-side deferred tool execution. Our tool
                    // loop is synchronous — the runner executes the tool and
                    // returns the output in the next request — so we never
                    // want the model to treat a tool as asynchronous.
                    r#async: None,
                    // `output_schema`: declares a JSON schema for the tool's
                    // return value. `ToolDef` carries only an input schema, so
                    // we have nothing to declare.
                    output_schema: None,
                    // `allowed_callers`: restricts a tool to `direct` and/or
                    // `programmatic` callers. `None` means no restriction.
                    allowed_callers: None,
                })
            })
            .collect();
        body.tools = Some(tools);
    }

    // ModelSettings passthrough.
    if let Some(t) = request.model_settings.temperature {
        body.temperature = Some(t);
    }
    if let Some(p) = request.model_settings.top_p {
        body.top_p = Some(p);
    }
    if let Some(m) = request.model_settings.max_output_tokens {
        body.max_output_tokens = Some(m);
    }

    // Tool choice.
    if let Some(tc) = &request.model_settings.tool_choice {
        body.tool_choice = Some(translate_tool_choice(tc));
    }

    // Response format → Responses API `text.format` field.
    // Build typed TextResponseFormatConfiguration directly (the shapes differ
    // between Chat Completions and Responses API, so we cannot reuse
    // `to_openai_response_format` here).
    if let Some(rf) = &request.model_settings.response_format {
        let format = match rf {
            ResponseFormat::Text => None,
            ResponseFormat::JsonObject => Some(TextResponseFormatConfiguration::JsonObject),
            ResponseFormat::JsonSchema {
                name,
                schema,
                strict,
            } => {
                let s = if *strict {
                    to_strict_schema(schema)
                } else {
                    schema.clone()
                };
                Some(TextResponseFormatConfiguration::JsonSchema(
                    ResponseFormatJsonSchema {
                        name: name.clone(),
                        schema: s,
                        strict: Some(*strict),
                        description: None,
                    },
                ))
            }
            // Future variants from #[non_exhaustive]; default to no constraint.
            _ => None,
        };
        if let Some(fmt) = format {
            let mut text_param = body.text.take().unwrap_or(ResponseTextParam {
                format: TextResponseFormatConfiguration::Text,
                verbosity: None,
            });
            text_param.format = fmt;
            body.text = Some(text_param);
        }
    }

    // previous_response_id — thread through unmodified.
    if let Some(id) = &request.model_settings.previous_response_id {
        body.previous_response_id = Some(id.clone());
    }

    Ok(body)
}

/// Translate a [`ToolChoice`] into async-openai's Responses API
/// [`ToolChoiceParam`].
fn translate_tool_choice(tc: &ToolChoice) -> ToolChoiceParam {
    match tc {
        ToolChoice::Auto => ToolChoiceParam::Option(ToolChoiceOptions::Auto),
        ToolChoice::Required => ToolChoiceParam::Option(ToolChoiceOptions::Required),
        ToolChoice::None => ToolChoiceParam::Option(ToolChoiceOptions::None),
        ToolChoice::Tool { name } => {
            use async_openai::types::responses::ToolChoiceFunction;
            ToolChoiceParam::Function(ToolChoiceFunction { name: name.clone() })
        }
        // ToolChoice is #[non_exhaustive]; new variants default to Auto.
        _ => ToolChoiceParam::Option(ToolChoiceOptions::Auto),
    }
}

/// Accumulates Responses API SSE events and emits [`ModelEvent`]s.
///
/// This type has no `finish()` method, for two reasons.
///
/// 1. The stop reason and the optional `Usage` arrive in one event, either
///    `response.completed` or `response.incomplete`. One `consume` call emits
///    `Usage` when present, then `Finish`. So a stop reason is never buffered.
/// 2. The only buffer, `pending_args`, holds argument deltas that have no
///    `call_id` and no name. No end of stream can emit them, because a
///    synthetic `ToolCallDelta` is not allowed. `warn_unresolved_pending`
///    logs and drops them.
///
/// A stream that ends with no terminal event is a truncation. The driver emits
/// no `Finish` for it.
///
/// The covered event types are:
///
/// - `response.output_text.delta` → `TokenDelta`
/// - `response.refusal.delta` → `TokenDelta` (refusal is the model's text)
/// - `response.reasoning_summary_text.delta` → `ReasoningDelta`
/// - `response.reasoning_text.delta` → `ReasoningDelta`
/// - `response.output_item.added` (when item is a function call) →
///   registers `item.id` → `(item.call_id, item.name)` for subsequent argument deltas;
///   also flushes any argument deltas that arrived before this event (out-of-order case).
///   Its `ToolCallDelta` carries `name: None` when another item already named the same
///   non-blank `call_id` (SMA-617).
/// - `response.function_call_arguments.delta` → `ToolCallDelta` with
///   name-emission gating: the name is emitted once per non-blank `call_id`
///   (`named_calls`, SMA-617), and once per item for a blank `call_id`, then
///   `None`. If `output_item.added` has not yet registered the item_id, the
///   delta is buffered in `pending_args` and flushed when the registration
///   eventually arrives.
/// - `response.output_item.done` (when the item is a complete function call) →
///   `ToolCallDelta` carrying the item's complete `arguments`, **if no delta has
///   already been emitted for it**. This is what makes a stream that carries no
///   argument deltas at all — a resumed background response — report its tool
///   calls (SMA-562).
///   Its `ToolCallDelta` carries `name: None` when another item already named the same
///   non-blank `call_id` (SMA-617).
///   The translator records the status of the item. It emits nothing here for
///   a cut item. `response.completed` emits it and gives `Length` (SMA-957).
/// - `response.completed` → any function call in `response.output` that has not
///   yet been emitted, then `Usage` + `Finish { Stop }`, or `Finish { ToolCalls }`
///   when `emitted_items` is non-empty (evaluated *after* that reconciliation
///   sweep, not before). Reconciling against `response.output` before the
///   terminal pair is what makes `Finish { ToolCalls }` and the emitted
///   `ToolCallDelta`s agree by construction rather than by coincidence
///   (SMA-562). A turn whose sole output is a function call still reports
///   `status: "completed"` on the wire (confirmed against real traffic; see
///   `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_tool_call.txt`),
///   so `status` alone cannot distinguish the two cases. Any other `status`
///   says the response did not end normally (SMA-945): `incomplete` resolves
///   as on `response.incomplete` below, and `failed`, `cancelled`, `queued`
///   and `in_progress` give `Finish { Length }`, so the loop refuses the
///   turn's tool calls. Each logs one WARN with the status. See
///   `completed_finish`.
///
///   With status `completed`, a call whose item is `incomplete` or
///   `in_progress` also gives `Finish { Length }` and one WARN (SMA-957). The
///   status of an item comes from `output_item.done` and from
///   `response.output`. A later `completed` status can clear it. See
///   `cut_emitted`. A cut call that was never emitted gets its `ToolCallDelta`
///   here. See `emit_dropped_cuts`.
///
///   Before `Usage`, `response.completed` and `response.incomplete` give one
///   `ProviderData` with the layout of the response, when the response has a
///   reasoning item or a `phase` (SMA-980, see `translate::layout`).
/// - `response.incomplete` → `Usage` + `Finish` per `incomplete_details.reason`
///   - `"content_filter"` → `Finish { ContentFilter }`
///   - every other reason (`"max_output_tokens"`, `"max_messages"`,
///     `"steered"`, an unknown value) and a null reason, whatever the
///     `status` → `Finish { Length }` (SMA-880). The event says the response
///     did not end normally, so the arm fails closed and never reports
///     `ToolCalls`, `Stop` or `Other`. See `incomplete_finish`.
/// - `response.failed` → `Err(ModelError)` on the outer stream
/// - `error` → `Err(ModelError)` on the outer stream. This event does not go
///   through `consume`: see [`Self::on_error_event`]
///
/// All other events are dropped with a `tracing::debug!` log.
///
/// After the terminal event (a `Finish`, or an `Err`), every event is dropped
/// with a `tracing::debug!` log (SMA-892). Nothing may follow `Finish`.
/// The `invoke` loop sends each transport error and parse failure through
/// [`Self::gate_stream_error`], which drops it after the terminal event.
///
/// ## Removed output items (SMA-901)
///
/// The loop removes output items that the translator does not read before
/// the typed parse. `note_removed_items` records their types. One WARN line
/// names the types that `OutputItem` does not know. It is separate from the
/// drop WARN line, and it counts no drops. It is silent after the terminal event.
///
/// ## id vs call_id
///
/// The Responses API distinguishes two identifiers on function-call items:
/// - `item.id` — internal item identifier; matches `function_call_arguments.delta.item_id`
///   and is used as the correlator between `OutputItemAdded` and subsequent delta events.
/// - `item.call_id` — stable identifier for tool submission; this is what downstream
///   consumers (tool runners, conversation history) must use when referencing the call.
///
/// `item_to_call` maps the internal `item_id` → `(call_id, name)` so that
/// `ToolCallDelta.call_id` always carries the stable call_id.
pub(crate) struct ResponsesTranslator {
    /// Item ids (the internal correlator) whose arguments were delivered in
    /// at least one `ToolCallDelta`.
    ///
    /// This is the reconciliation dedup key of the two SMA-562 sites
    /// (`output_item.done` and the `response.completed` sweep): "did this
    /// item's arguments already reach the consumer?" is a per-item question.
    /// It is also what `response.completed`'s `has_tool_calls` reads. Every
    /// insertion is paired, in the same branch, with the `ToolCallDelta` for
    /// that item, and every emitted `ToolCallDelta` inserts its item. One
    /// delta is an exception: the delta of a dropped cut call with no `id`
    /// has no entry here (SMA-957). Such a turn gives `Length` when the status
    /// is `completed`, and no other status reads this set. So
    /// `!emitted_items.is_empty()` is a correct `has_tool_calls`.
    ///
    /// Every emission site checks this set before it asks
    /// [`Self::claim_name`] for a name — the `output_item.added` flush by
    /// construction (see its comment) rather than by an explicit check — so
    /// the name decision runs at most once per item (SMA-617 spec §3.1).
    emitted_items: HashSet<String>,
    /// Non-blank `call_id` → `(item_id, name)` of the item that emitted the
    /// call's name.
    ///
    /// The name gate. The core contract allows exactly one name-carrying
    /// `ToolCallDelta` per non-blank `call_id`, and two items with different
    /// `item.id`s can carry one `call_id` (SMA-617). Keying the gate on the
    /// item would emit a name per item. A blank `call_id` is never recorded
    /// here: it is not an identity, and the core contract forbids merging
    /// two parallel blank-id calls.
    named_calls: HashMap<String, (String, String)>,
    /// Maps internal `item_id` → `(stable call_id, function name)`.
    ///
    /// Populated unconditionally by `response.output_item.added` when the item
    /// is a function call. Keyed by `item.id` (the correlator used in
    /// `function_call_arguments.delta`), not by `item.call_id` (the stable
    /// downstream identifier).
    ///
    /// Since SMA-562, `emit_call_if_unseen` (called by `response.output_item.done`
    /// and the `response.completed` sweep) also registers into this map — except
    /// when the item's `status` is anything other than absent or `Completed`
    /// (i.e. `InProgress` or `Incomplete`), which the helper checks and
    /// returns `None` for *before* registering. `emit_dropped_cuts` registers
    /// such an item later, at `response.completed`, when it emits its delta. So
    /// this map is not guaranteed to hold every function call in
    /// `response.output`, and `response.completed`'s
    /// `has_tool_calls` reads `emitted_items` instead, evaluated after that sweep;
    /// the `response.incomplete` arm does not read this map: since SMA-880 it
    /// resolves its finish reason from `incomplete_details.reason` alone.
    item_to_call: HashMap<String, (String, String)>,
    /// Buffered argument deltas that arrived (via `function_call_arguments.delta`)
    /// before `output_item.added` registered the corresponding `item_id` mapping.
    ///
    /// Keyed by `item_id`. Flushed as a single `ToolCallDelta` (with the real
    /// `call_id` and `name`) the moment `output_item.added` registers the item.
    ///
    /// Since SMA-562 a buffer may instead be *discarded* by
    /// `emit_call_if_unseen`, which prefers the complete `arguments` string the
    /// terminal item carries; the buffer wins only when that string is empty.
    /// `emit_dropped_cuts` applies the same rule to a cut item.
    /// Buffers still unresolved at a terminal event or at the end of the stream
    /// are logged once by `warn_unresolved_pending` and dropped.
    pending_args: HashMap<String, String>,
    /// `true` once `consume` returned a `Finish` or an `Err`, or once
    /// `gate_stream_error` passed an error through. Every later event is then
    /// dropped (SMA-892). `consume`, `gate_stream_error`, `on_parse_failure`
    /// and `end_of_stream` all set it through `mark_terminal()`.
    terminal_emitted: bool,
    /// Count of parse failures that `on_parse_failure` dropped (SMA-896).
    parse_drops: usize,
    /// Event types of dropped `UnknownType` failures. Distinct, at most 8.
    dropped_unknown: Vec<String>,
    /// Event types of dropped `BadShape` failures. Distinct, at most 8.
    dropped_malformed: Vec<String>,
    /// `true` once the "dropped stream events" WARN line was written.
    drop_warned: bool,
    /// Item types the pre-pass removed, that this stream has seen (SMA-901).
    /// It stops growing when the unknown list is full, so a stream of new
    /// type names cannot make it grow without limit.
    seen_items: HashSet<String>,
    /// Removed item types that `OutputItem` does not know. Distinct, at most 8.
    unknown_items: Vec<String>,
    /// `true` once the "removed output items" WARN line was written.
    items_warned: bool,
    /// The layout of the response. `None` gives no `ProviderData` event.
    capture: Option<Capture>,
    /// The end status of each `function_call` item that had a status, in
    /// arrival order (SMA-957). `cut_emitted` and then `emit_dropped_cuts`
    /// read it at `response.completed`.
    call_ends: Vec<CallEnd>,
}

/// One end status of a `function_call` item, from `output_item.done` or from
/// an entry of `response.output`.
struct CallEnd {
    id: Option<String>,
    call_id: String,
    name: String,
    arguments: String,
    status: OutputStatus,
}

/// The identity that groups the records of one dropped cut call.
#[derive(PartialEq)]
enum DroppedKey<'a> {
    CallId(&'a str),
    ItemId(&'a str),
}

/// The records of one dropped cut call.
struct DroppedCall<'a> {
    key: Option<DroppedKey<'a>>,
    /// The last record. It gives the status and the name.
    last: &'a CallEnd,
    status: &'static str,
    /// The last present `id`.
    id: Option<&'a str>,
    /// The last non-empty arguments, or empty.
    arguments: &'a str,
}

/// The wire name of a status that says the item is cut. `None` for `Completed`.
fn cut_status_name(status: OutputStatus) -> Option<&'static str> {
    match status {
        OutputStatus::Completed => None,
        OutputStatus::Incomplete => Some("incomplete"),
        OutputStatus::InProgress => Some("in_progress"),
    }
}

/// Log one WARN for the cut calls of a turn. It holds a count and the distinct
/// status names only.
fn warn_cut_calls(cuts: &[&'static str]) {
    let mut statuses = cuts.to_vec();
    statuses.sort_unstable();
    statuses.dedup();
    tracing::warn!(
        target: "paigasus::openai::responses",
        cut_calls = cuts.len(),
        statuses = %statuses.join(","),
        "tool call items did not complete; refusing the tool calls of the turn"
    );
}

impl Drop for ResponsesTranslator {
    fn drop(&mut self) {
        // No log during unwinding.
        if std::thread::panicking() {
            return;
        }
        self.warn_drops();
        self.warn_unknown_items();
    }
}

/// What to do with one parse failure (SMA-896).
#[derive(Debug, PartialEq, Eq)]
enum ParseAction {
    /// The stream already ended. Ignore the failure.
    AfterTerminal,
    /// The event type is not used. Skip the event.
    Drop,
    /// The failure can hide a used event. End the stream with an error.
    Error,
}

/// The most distinct event types the drop WARN line names per list.
const MAX_DROPPED_NAMES: usize = 8;

/// The event types `ResponsesTranslator::consume_inner` translates.
///
/// This list is the only gate: an event whose type is not here is dropped
/// before the `match`, and `decide` treats a parse failure of such a type as
/// droppable. An arm in `consume_inner` with no entry here is dead code.
/// Change the list and the arms together.
///
/// `error` is not in the list. `invoke` maps that event from the raw JSON with
/// `on_error_event` and does not parse it, so it has no arm and no parse
/// failure.
const USED_TYPES: [&str; 10] = [
    "response.output_text.delta",
    "response.refusal.delta",
    "response.reasoning_summary_text.delta",
    "response.reasoning_text.delta",
    "response.output_item.added",
    "response.output_item.done",
    "response.function_call_arguments.delta",
    "response.completed",
    "response.incomplete",
    "response.failed",
];

/// The output item types that the translator reads. The pre-pass removes
/// every other item. Change this list together with the `OutputItem` matches
/// in `consume_inner` and `emit_call_if_unseen`.
const READ_ITEM_TYPES: [&str; 1] = ["function_call"];

/// The `response` keys that the pre-pass keeps.
const RESPONSE_KEYS: [&str; 9] = [
    "id",
    "object",
    "created_at",
    "model",
    "output",
    "status",
    "usage",
    "incomplete_details",
    "error",
];

/// The result of `prune_unread`.
#[derive(Debug, PartialEq, Eq)]
enum Prune {
    /// An `output_item.*` event whose item the translator does not read.
    SkipEvent {
        /// The validated type of the skipped item.
        item_type: SafeType,
    },
    /// The event stays. `removed` has one entry for each removed item.
    Keep {
        /// The validated types of the removed `response.output` items.
        removed: Vec<SafeType>,
    },
}

/// The item `type`, when it is a string that the translator does not read.
fn unread_item_type(item: &Value) -> Option<&str> {
    item.get("type")
        .and_then(Value::as_str)
        .filter(|t| !READ_ITEM_TYPES.contains(t))
}

/// Whether the item `type` is a string that the translator reads.
fn is_read_item(item: &Value) -> bool {
    item.get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| READ_ITEM_TYPES.contains(&t))
}

/// Remove the `caller` key of a read item.
fn drop_caller(item: &mut Value) {
    if is_read_item(item) {
        if let Some(obj) = item.as_object_mut() {
            obj.remove("caller");
        }
    }
}

/// Remove the parts of one Responses event that the translator does not read.
fn prune_unread(value: &mut Value) -> Prune {
    let is_item_event = matches!(
        value.get("type").and_then(Value::as_str),
        Some("response.output_item.added" | "response.output_item.done")
    );
    if is_item_event {
        if let Some(item) = value.get_mut("item") {
            if let Some(t) = unread_item_type(item) {
                return Prune::SkipEvent {
                    item_type: SafeType::new(t),
                };
            }
            drop_caller(item);
        }
    }
    let mut removed = Vec::new();
    if let Some(resp) = value.get_mut("response").and_then(Value::as_object_mut) {
        resp.retain(|k, _| RESPONSE_KEYS.contains(&k.as_str()));
        if let Some(Value::Array(output)) = resp.get_mut("output") {
            output.retain(|item| match unread_item_type(item) {
                Some(t) => {
                    removed.push(SafeType::new(t));
                    false
                }
                None => true,
            });
            output.iter_mut().for_each(drop_caller);
        }
    }
    Prune::Keep { removed }
}

impl ResponsesTranslator {
    /// Log the argument deltas that never resolved, then drop them.
    ///
    /// Does nothing when no buffer is left. It emits no event. It clears
    /// `pending_args`, so a second call logs nothing. The log records only
    /// the count, never the argument text.
    pub(crate) fn warn_unresolved_pending(&mut self) {
        if self.pending_args.is_empty() {
            return;
        }
        tracing::warn!(
            target: "paigasus::openai::responses",
            orphans = self.pending_args.len(),
            "argument deltas for item_ids that never resolved were dropped; they are not emitted"
        );
        self.pending_args.clear();
    }

    /// The wire name of the status of each emitted item that is cut (SMA-957).
    ///
    /// `match_call_end` gives the match rule. The last record with an effect
    /// counts. A `Completed` record that matches by `call_id` clears a cut only
    /// if one emitted item has that `call_id`.
    fn cut_emitted(&self) -> Vec<&'static str> {
        // With no cut record, no item can be cut.
        if !self
            .call_ends
            .iter()
            .any(|end| cut_status_name(end.status).is_some())
        {
            return Vec::new();
        }
        self.emitted_items
            .iter()
            .filter_map(|item_id| self.cut_status_of(item_id))
            .collect()
    }

    fn cut_status_of(&self, item_id: &str) -> Option<&'static str> {
        let (call_id, _) = self.item_to_call.get(item_id)?;
        let call_id_is_unique = self
            .emitted_items
            .iter()
            .filter_map(|id| self.item_to_call.get(id))
            .filter(|(other, _)| other == call_id)
            .count()
            == 1;
        let mut cut = None;
        for end in &self.call_ends {
            let (exact, by_call) = self.match_call_end(end, item_id, call_id);
            match cut_status_name(end.status) {
                Some(name) if exact || by_call => cut = Some(name),
                None if exact || (by_call && call_id_is_unique) => cut = None,
                _ => {}
            }
        }
        cut
    }

    /// How `end` matches the item `item_id` with `call_id`: `(exact,
    /// by_call)`.
    ///
    /// A record matches an item by its `id`. A record with no `id`, or with an
    /// `id` that was never registered, matches by `call_id`. A blank `call_id`
    /// is not an identity, so it never matches.
    fn match_call_end(&self, end: &CallEnd, item_id: &str, call_id: &str) -> (bool, bool) {
        let exact = end.id.as_deref() == Some(item_id);
        let by_call = !call_id.is_empty()
            && end.call_id == call_id
            && end
                .id
                .as_ref()
                .is_none_or(|id| !self.item_to_call.contains_key(id));
        (exact, by_call)
    }

    /// Emit each cut call that was never emitted (SMA-957). Returns the
    /// deltas, and one wire name for each dropped cut call.
    ///
    /// A record is dropped when it has a cut status and matches no emitted
    /// item. The records of one non-blank `call_id` are one call. The records
    /// with a blank `call_id` are one call for each `id`. The last record of a
    /// call gives the status and name. The arguments are the last non-empty
    /// ones, and the `id` is the last present one. If no record has arguments,
    /// the buffer of that `id` gives them. A call whose `call_id` an emitted
    /// item has gets no delta, but it still counts.
    ///
    /// This takes `call_ends` and changes `emitted_items`. Call `cut_emitted`
    /// first.
    fn emit_dropped_cuts(&mut self) -> (Vec<ModelEvent>, Vec<&'static str>) {
        let ends = std::mem::take(&mut self.call_ends);
        // Find all the calls before the first emission changes `emitted_items`.
        let mut calls: Vec<DroppedCall<'_>> = Vec::new();
        for end in &ends {
            let Some(status) = cut_status_name(end.status) else {
                continue;
            };
            let emitted = self.emitted_items.iter().any(|item_id| {
                self.item_to_call.get(item_id).is_some_and(|(call_id, _)| {
                    let (exact, by_call) = self.match_call_end(end, item_id, call_id);
                    exact || by_call
                })
            });
            if emitted {
                continue;
            }
            let key = if end.call_id.is_empty() {
                end.id.as_deref().map(DroppedKey::ItemId)
            } else {
                Some(DroppedKey::CallId(&end.call_id))
            };
            let id = end.id.as_deref();
            match calls
                .iter_mut()
                .find(|call| key.is_some() && call.key == key)
            {
                Some(call) => {
                    call.last = end;
                    call.status = status;
                    call.id = id.or(call.id);
                    if !end.arguments.is_empty() {
                        call.arguments = &end.arguments;
                    }
                }
                None => calls.push(DroppedCall {
                    key,
                    last: end,
                    status,
                    id,
                    arguments: &end.arguments,
                }),
            }
        }

        let emitted_call_ids: HashSet<String> = self
            .emitted_items
            .iter()
            .filter_map(|id| self.item_to_call.get(id))
            .map(|(call_id, _)| call_id.clone())
            .filter(|call_id| !call_id.is_empty())
            .collect();

        let mut deltas = Vec::new();
        let mut cuts = Vec::new();
        for call in calls {
            let end = call.last;
            cuts.push(call.status);
            if emitted_call_ids.contains(&end.call_id) {
                continue;
            }
            let buffered = call
                .id
                .and_then(|id| self.pending_args.remove(id))
                .unwrap_or_default();
            let args_delta = if call.arguments.is_empty() {
                buffered
            } else {
                call.arguments.to_owned()
            };
            // The item id is for the alias WARN only. That WARN cannot occur
            // here, because no emitted item has this `call_id`.
            let item_id = call.id.unwrap_or_default();
            let name = self.claim_name(item_id, &end.call_id, &end.name);
            if let Some(id) = call.id {
                self.item_to_call
                    .entry(id.to_owned())
                    .or_insert_with(|| (end.call_id.clone(), end.name.clone()));
                self.emitted_items.insert(id.to_owned());
            }
            deltas.push(ModelEvent::ToolCallDelta {
                call_id: end.call_id.clone(),
                name,
                args_delta,
            });
        }
        (deltas, cuts)
    }

    /// Create a fresh translator for a new streaming response.
    pub(crate) fn new() -> Self {
        Self {
            emitted_items: HashSet::new(),
            named_calls: HashMap::new(),
            item_to_call: HashMap::new(),
            pending_args: HashMap::new(),
            terminal_emitted: false,
            parse_drops: 0,
            dropped_unknown: Vec::new(),
            dropped_malformed: Vec::new(),
            drop_warned: false,
            seen_items: HashSet::new(),
            unknown_items: Vec::new(),
            items_warned: false,
            capture: None,
            call_ends: Vec::new(),
        }
    }

    /// Create a translator that also captures the layout of the response of
    /// `origin` (SMA-980).
    pub(crate) fn with_origin(origin: Origin) -> Self {
        let mut translator = Self::new();
        translator.capture = Some(Capture::new(origin));
        translator
    }

    /// Read one raw event for the layout. See [`Capture::observe`].
    pub(crate) fn observe(&mut self, event: &Value) {
        if let Some(capture) = &mut self.capture {
            capture.observe(event);
        }
    }

    /// Log how many input items the provider removed (SMA-983).
    ///
    /// A `response.completed` or `response.incomplete` event can have an
    /// `input_transformations` list. A list with entries gives one INFO line
    /// with the number of entries and `model`, the configured model name. The
    /// line holds no entry. It writes nothing after the terminal event.
    pub(crate) fn note_removed_input(&self, event: &Value, model: &str) {
        let terminal = matches!(
            event.get("type").and_then(Value::as_str),
            Some("response.completed" | "response.incomplete")
        );
        if self.terminal_emitted || !terminal {
            return;
        }
        let removed = event
            .get("response")
            .and_then(|r| r.get("input_transformations"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if removed > 0 {
            tracing::info!(
                target: "paigasus::openai::responses",
                removed_items = removed,
                model,
                "the provider removed input items"
            );
        }
    }

    /// Map a raw `error` event, then apply [`Self::gate_stream_error`] (SMA-983).
    ///
    /// The fields are in the event itself, or in its `error` object when it
    /// has one. In the first case the `type` value is the event type `error`,
    /// which no classification rule matches. The WARN line holds no message.
    pub(crate) fn on_error_event(&mut self, event: &Value) -> Option<ModelError> {
        let error = event
            .get("error")
            .and_then(Value::as_object)
            .or_else(|| event.as_object())?;
        let err = self.gate_stream_error(map_inband_error(error), "error_event")?;
        tracing::warn!(
            target: "paigasus::openai::responses",
            kind = "api_error",
            variant = model_error_kind(&err),
            "Responses API error event"
        );
        Some(err)
    }

    /// The `ProviderData` event of the response, if it has one.
    fn layout_event(&mut self) -> Option<ModelEvent> {
        self.capture.as_mut().and_then(Capture::finish)
    }

    /// Decide the `name` field of an item's first `ToolCallDelta`.
    ///
    /// Returns `Some(name)` when this delta is the first to name the call,
    /// and `None` when another item already named the same non-blank
    /// `call_id`. A blank `call_id` always returns `Some(name)` and records
    /// nothing (see `named_calls`).
    ///
    /// `call_id` and `name` MUST be exactly the values the emitted
    /// `ToolCallDelta` carries: gating on a different `call_id` could
    /// suppress the only name a `call_id` would ever get.
    ///
    /// Touches only `named_calls`. The caller checks and inserts into
    /// `emitted_items`, so this runs at most once per item.
    fn claim_name(&mut self, item_id: &str, call_id: &str, name: &str) -> Option<String> {
        if call_id.is_empty() {
            return Some(name.to_owned());
        }
        match self.named_calls.entry(call_id.to_owned()) {
            Entry::Vacant(slot) => {
                slot.insert((item_id.to_owned(), name.to_owned()));
                Some(name.to_owned())
            }
            Entry::Occupied(owner) => {
                // Runs at most once per item (the caller gates on
                // `emitted_items`), so this warns once per alias item, and
                // never for the owner, which reached `Vacant`.
                let (owner_item, owner_name) = owner.get();
                tracing::warn!(
                    target: "paigasus::openai::responses",
                    %call_id,
                    owner_item_id = %owner_item,
                    owner_name = %owner_name,
                    item_id = %item_id,
                    name = %name,
                    "two function_call items share one call_id; the name is emitted \
                     once, and the arguments of both items go to the one call"
                );
                None
            }
        }
    }

    /// Emit a `ToolCallDelta` for `item` unless one has already been emitted
    /// for it.
    ///
    /// This is the single place the reconciliation rule lives; both
    /// `response.output_item.done` and `response.completed` call it, so they
    /// compose idempotently — whichever arrives first emits, the other sees
    /// `emitted_items` and returns `None`.
    ///
    /// Returns `None` for anything that is not a complete, emittable function
    /// call:
    /// - a non-`FunctionCall` item (`reasoning`, `message`, hosted-tool calls);
    /// - `id: None` — `item_id` is the dedup correlator, and without it we
    ///   cannot tell a fresh call from one whose deltas already streamed;
    /// - `status` anything other than absent or `Some(Completed)` — i.e. a
    ///   whitelist, not a blacklist of `Incomplete` alone. `OutputStatus` is
    ///   not `#[non_exhaustive]`, so `InProgress` is a real, reachable
    ///   variant: a `response.completed` sweep item can carry
    ///   `"status":"in_progress"` with truncated `arguments`, and emitting
    ///   that here would fail the whole turn in `ModelTurnAccumulator::finish`,
    ///   exactly like an `Incomplete` item would, before a later `completed`
    ///   entry can replace the arguments. Checked before *this method*
    ///   registers into `item_to_call`,
    ///   so this method itself never causes a non-complete item to make
    ///   `has_tool_calls` true while emitting nothing. It does not follow
    ///   that such an item can never reach that state overall: `item_to_call`
    ///   has a second, unconditional writer (`ResponseOutputItemAdded`), so
    ///   an item already registered there before it is later seen as
    ///   non-complete here is untouched by this guard. The
    ///   `response.completed` arm's `has_tool_calls` accordingly reads
    ///   `emitted_items`, not `item_to_call`, to stay correct against that
    ///   writer;
    /// - a call already emitted, per `emitted_items`.
    ///
    /// It also records the explicit status of each `function_call` item in
    /// `call_ends`, also for an item that it does not emit (SMA-957). For a
    /// cut item, `output_item.done` emits nothing here. `response.completed`
    /// emits it through `emit_dropped_cuts` and gives `Length`.
    ///
    /// Emits no `Usage`, so SMA-522's ordering invariant is untouched.
    fn emit_call_if_unseen(&mut self, item: &OutputItem) -> Option<ModelEvent> {
        let OutputItem::FunctionCall(fc) = item else {
            return None;
        };
        // Record before each early return. `output_item.added` can arrive
        // later, so the match occurs at the terminal event.
        if let Some(status) = fc.status {
            self.call_ends.push(CallEnd {
                id: fc.id.clone(),
                call_id: fc.call_id.clone(),
                name: fc.name.clone(),
                arguments: fc.arguments.clone(),
                status,
            });
        }
        let Some(item_id) = fc.id.clone() else {
            tracing::debug!(
                target: "paigasus::openai::responses",
                call_id = %fc.call_id,
                "function_call item carries no `id`; cannot dedup, so not emitting"
            );
            return None;
        };

        if !matches!(fc.status, None | Some(OutputStatus::Completed)) {
            tracing::debug!(
                target: "paigasus::openai::responses",
                item_id = %item_id,
                status = ?fc.status,
                "function_call item is not complete; arguments may be truncated, not emitting"
            );
            return None;
        }

        self.item_to_call
            .entry(item_id.clone())
            .or_insert_with(|| (fc.call_id.clone(), fc.name.clone()));

        if self.emitted_items.contains(&item_id) {
            return None;
        }

        // `done`/`output` carry the COMPLETE arguments string, so a buffer of
        // out-of-order deltas is redundant — except when the terminal item
        // reports empty arguments and the buffer does not, in which case the
        // buffer is the better data.
        let buffered = self.pending_args.remove(&item_id).unwrap_or_default();
        let args_delta = if fc.arguments.is_empty() && !buffered.is_empty() {
            buffered
        } else {
            fc.arguments.clone()
        };

        // Gate on exactly the call_id and name this delta carries.
        let name = self.claim_name(&item_id, &fc.call_id, &fc.name);
        self.emitted_items.insert(item_id);
        Some(ModelEvent::ToolCallDelta {
            call_id: fc.call_id.clone(),
            name,
            args_delta,
        })
    }

    /// Consume one upstream SSE event and produce zero or more [`ModelEvent`]s,
    /// or an error if the server emits a `response.failed` event.
    ///
    /// Event ordering: `Usage` and `Finish` are built together from a single
    /// terminal event's own data (see [`terminal_events`]), so they cannot be
    /// split across chunks the way the Chat Completions backend's could.
    /// Per `paigasus_helikon_core::Model::invoke`, only `Finish` is
    /// positionally constrained — `Usage` may appear anywhere.
    ///
    /// After this method returned a `Finish` or an `Err`, it drops every later
    /// event and returns `Ok(vec![])` (SMA-892).
    pub(crate) fn consume(
        &mut self,
        event: ResponseStreamEvent,
    ) -> Result<Vec<ModelEvent>, ModelError> {
        if self.terminal_emitted {
            tracing::debug!(
                target: "paigasus::openai::responses",
                event_type = event.event_type(),
                "event after the terminal event"
            );
            return Ok(vec![]);
        }
        let result = self.consume_inner(event);
        match &result {
            Err(_) => self.mark_terminal(),
            Ok(evs) if evs.iter().any(|e| matches!(e, ModelEvent::Finish { .. })) => {
                self.mark_terminal();
            }
            Ok(_) => {}
        }
        result
    }

    /// Gate a stream error from the upstream.
    ///
    /// Before the terminal event, the error is returned and the translator
    /// counts it as terminal. After the terminal event, the error is dropped
    /// and `None` is returned. The log line holds the error kind and the
    /// message length only, never the message (SMA-892).
    pub(crate) fn gate_stream_error(
        &mut self,
        e: ModelError,
        source: &'static str,
    ) -> Option<ModelError> {
        if self.terminal_emitted {
            let kind = crate::error::model_error_kind(&e);
            tracing::debug!(
                target: "paigasus::openai::responses",
                source,
                kind,
                len = e.to_string().len(),
                "stream error after the terminal event"
            );
            return None;
        }
        self.mark_terminal();
        Some(e)
    }

    /// Decide what to do with a parse failure.
    fn decide(&self, f: &ParseFailure) -> ParseAction {
        if self.terminal_emitted {
            return ParseAction::AfterTerminal;
        }
        match f.event_type() {
            Some(t) if !USED_TYPES.contains(&t.as_str()) => ParseAction::Drop,
            _ => ParseAction::Error,
        }
    }

    /// Handle one parse failure. Return an error only when the stream must end.
    ///
    /// It writes one debug line per call. The line holds the failure kind,
    /// the validated event type, the length and the action. It holds no
    /// payload and no serde error text.
    pub(crate) fn on_parse_failure(&mut self, f: ParseFailure) -> Option<ModelError> {
        let action = self.decide(&f);
        let len = match &f {
            ParseFailure::NotJson { len }
            | ParseFailure::UnknownType { len, .. }
            | ParseFailure::BadShape { len, .. } => *len,
        };
        tracing::debug!(
            target: "paigasus::openai::responses",
            kind = f.kind(),
            event_type = f.event_type().map_or("none", |t| t.as_str()),
            len,
            action = match action {
                ParseAction::AfterTerminal => "after_terminal",
                ParseAction::Drop => "dropped",
                ParseAction::Error => "error",
            },
            "stream event did not parse"
        );
        match action {
            ParseAction::AfterTerminal => None,
            ParseAction::Drop => {
                self.parse_drops += 1;
                let (list, name) = match &f {
                    ParseFailure::UnknownType { event_type, .. } => {
                        (&mut self.dropped_unknown, Some(event_type))
                    }
                    ParseFailure::BadShape { event_type, .. } => {
                        (&mut self.dropped_malformed, event_type.as_ref())
                    }
                    ParseFailure::NotJson { .. } => (&mut self.dropped_malformed, None),
                };
                if let Some(name) = name {
                    let name = name.as_str();
                    if list.len() < MAX_DROPPED_NAMES && !list.iter().any(|n| n == name) {
                        list.push(name.to_owned());
                    }
                }
                None
            }
            ParseAction::Error => {
                self.mark_terminal();
                Some(f.to_model_error())
            }
        }
    }

    /// Check the end of the upstream stream.
    ///
    /// If the translator dropped an event and saw no terminal event, the
    /// dropped event can have been the terminal one. Return an error then.
    pub(crate) fn end_of_stream(&mut self) -> Option<ModelError> {
        if !self.terminal_emitted && self.parse_drops > 0 {
            self.mark_terminal();
            return Some(ModelError::Other(anyhow::anyhow!(
                "openai responses stream ended before a terminal event"
            )));
        }
        None
    }

    /// Set `terminal_emitted`. Write the drop WARN line and the unknown-item WARN line once, when each has content.
    fn mark_terminal(&mut self) {
        if self.terminal_emitted {
            return;
        }
        self.terminal_emitted = true;
        self.warn_drops();
        self.warn_unknown_items();
    }

    /// Record the item types that the pre-pass removed (SMA-901).
    ///
    /// A type that `OutputItem` does not know goes to the unknown list. It
    /// records nothing after the terminal event or when the unknown list is full.
    /// It never touches the drop lists.
    fn note_removed_items(&mut self, types: &[SafeType]) {
        if self.terminal_emitted {
            return;
        }
        for t in types {
            if self.unknown_items.len() >= MAX_DROPPED_NAMES {
                return;
            }
            let name = t.as_str();
            if !self.seen_items.insert(name.to_owned()) {
                continue;
            }
            let unknown = serde_json::from_value::<OutputItem>(serde_json::json!({ "type": name }))
                .err()
                .is_some_and(|e| e.to_string().starts_with("unknown variant"));
            if unknown && self.unknown_items.len() < MAX_DROPPED_NAMES {
                self.unknown_items.push(name.to_owned());
            }
        }
    }

    /// Write the unknown-item WARN line once. It holds type names only.
    fn warn_unknown_items(&mut self) {
        if self.unknown_items.is_empty() || self.items_warned {
            return;
        }
        self.items_warned = true;
        tracing::warn!(
            target: "paigasus::openai::responses",
            unknown_items = ?self.unknown_items,
            "removed output items of an unknown type"
        );
    }

    /// Write the drop WARN line once. It holds counts and type names only.
    fn warn_drops(&mut self) {
        if self.parse_drops == 0 || self.drop_warned {
            return;
        }
        self.drop_warned = true;
        tracing::warn!(
            target: "paigasus::openai::responses",
            dropped = self.parse_drops,
            unknown = ?self.dropped_unknown,
            malformed = ?self.dropped_malformed,
            "dropped stream events that did not parse"
        );
    }

    /// Translate one event, without the terminal guard of [`Self::consume`].
    fn consume_inner(&mut self, event: ResponseStreamEvent) -> Result<Vec<ModelEvent>, ModelError> {
        if !USED_TYPES.contains(&event.event_type()) {
            tracing::debug!(
                target: "paigasus::openai::responses",
                event_type = event.event_type(),
                "unhandled Responses API event"
            );
            return Ok(vec![]);
        }
        match event {
            // Text token delta.
            ResponseStreamEvent::ResponseOutputTextDelta(e) => {
                if e.delta.is_empty() {
                    Ok(vec![])
                } else {
                    Ok(vec![ModelEvent::TokenDelta { text: e.delta }])
                }
            }

            // Refusal delta — the refusal IS the model's response text.
            ResponseStreamEvent::ResponseRefusalDelta(e) => {
                if e.delta.is_empty() {
                    Ok(vec![])
                } else {
                    Ok(vec![ModelEvent::TokenDelta { text: e.delta }])
                }
            }

            // Reasoning summary text delta.
            ResponseStreamEvent::ResponseReasoningSummaryTextDelta(e) => {
                if e.delta.is_empty() {
                    Ok(vec![])
                } else {
                    Ok(vec![ModelEvent::ReasoningDelta { text: e.delta }])
                }
            }

            // Reasoning text delta (inline reasoning, not summary).
            ResponseStreamEvent::ResponseReasoningTextDelta(e) => {
                if e.delta.is_empty() {
                    Ok(vec![])
                } else {
                    Ok(vec![ModelEvent::ReasoningDelta { text: e.delta }])
                }
            }

            // Output item added — register item_id → (call_id, name) for later deltas.
            //
            // `fc.id` is the internal item identifier that matches
            // `function_call_arguments.delta.item_id` (the correlator).
            // `fc.call_id` is the stable identifier for downstream tool execution.
            //
            // After registering, flush any argument deltas that arrived before this
            // event (out-of-order case: delta before `output_item.added`).
            ResponseStreamEvent::ResponseOutputItemAdded(e) => {
                if let OutputItem::FunctionCall(fc) = e.item {
                    if let Some(item_id) = fc.id {
                        let name = fc.name.clone();
                        let call_id = fc.call_id.clone();
                        self.item_to_call
                            .entry(item_id.clone())
                            .or_insert_with(|| (call_id.clone(), name.clone()));

                        // Flush buffered args that arrived before this event.
                        if let Some(buffered) = self.pending_args.remove(&item_id) {
                            if !buffered.is_empty() {
                                // First ToolCallDelta for this item. The item cannot be
                                // in `emitted_items` yet: `pending_args` only grows while
                                // the item is absent from `item_to_call`, and every
                                // emitted item is in `item_to_call`. The name is `None`
                                // when another item already named this call_id (SMA-617).
                                let name = self.claim_name(&item_id, &call_id, &name);
                                self.emitted_items.insert(item_id.clone());
                                return Ok(vec![ModelEvent::ToolCallDelta {
                                    call_id,
                                    name,
                                    args_delta: buffered,
                                }]);
                            }
                        }
                    }
                }
                Ok(vec![])
            }

            // Output item done — the item's authoritative terminal description,
            // carrying `call_id`, `name` and the COMPLETE `arguments` together.
            //
            // This is the earliest point a call that streamed no argument
            // deltas is fully known (SMA-562 §2.2: a resumed background stream
            // has no `output_item.added` and no deltas at all). The dedup in
            // `emit_call_if_unseen` makes it a no-op on the ordinary path,
            // where the deltas already carried the arguments.
            //
            // Assumes `done` is terminal for its item: a delta arriving after
            // it would append to an already-complete args string, e.g.
            // `{"city":"Berlin"}{"city":"Berlin"}`, which is not valid JSON and
            // fails `build_items` for the WHOLE turn, not just this one call.
            // Not observed on the wire — a resumed stream truncates a prefix,
            // preserving order.
            ResponseStreamEvent::ResponseOutputItemDone(e) => {
                Ok(self.emit_call_if_unseen(&e.item).into_iter().collect())
            }

            // Function-call argument delta with name-emission gating.
            //
            // `e.item_id` is the internal correlator; look up the stable
            // `call_id` and `name` from the map built by `OutputItemAdded`.
            ResponseStreamEvent::ResponseFunctionCallArgumentsDelta(e) => {
                if let Some((call_id, fn_name)) = self.item_to_call.get(&e.item_id) {
                    // Cloned out so `claim_name` can borrow `self` mutably.
                    let (call_id, fn_name) = (call_id.clone(), fn_name.clone());
                    // Only an item's first delta asks for a name (spec §3.1).
                    let name = if self.emitted_items.insert(e.item_id.clone()) {
                        self.claim_name(&e.item_id, &call_id, &fn_name)
                    } else {
                        None
                    };
                    Ok(vec![ModelEvent::ToolCallDelta {
                        call_id,
                        name,
                        args_delta: e.delta,
                    }])
                } else if e.delta.is_empty() {
                    // An empty delta for an unregistered item_id carries nothing
                    // worth buffering. Skip it rather than inserting a ghost
                    // `pending_args` entry: an entry that is buffered-but-empty
                    // would otherwise survive to `response.completed` and trip
                    // the orphan `warn!` there even though nothing was dropped.
                    Ok(vec![])
                } else {
                    // item_id not yet registered — buffer the delta until
                    // `output_item.added` arrives with the real call_id and name.
                    // Do NOT emit a synthetic ToolCallDelta (that would leak the
                    // wrong id downstream and permanently suppress the real name).
                    tracing::debug!(
                        target: "paigasus::openai::responses",
                        item_id = %e.item_id,
                        "function_call_arguments.delta arrived before output_item.added; buffering"
                    );
                    self.pending_args
                        .entry(e.item_id)
                        .or_default()
                        .push_str(&e.delta);
                    Ok(vec![])
                }
            }

            // Terminal: response completed.
            //
            // Reconcile BEFORE building the terminal pair. `response.output`
            // is the authoritative item list and always carries every function
            // call in full (SMA-562 §2.3, confirmed on four captures), so this
            // is the only point at which "did we emit every call we are about
            // to report?" is decidable. Emitting here makes the post-condition
            // an invariant: `Finish { ToolCalls }` iff the status is
            // `completed`, at least one `ToolCallDelta` was emitted, and no
            // tool call item is cut (SMA-957).
            //
            // `terminal_events` stays the sole constructor of `Usage` and
            // still appends `Finish` last (SMA-522).
            //
            // `has_tool_calls` is `!emitted_items.is_empty()` — deliberately
            // NOT `!item_to_call.is_empty()` — evaluated AFTER the sweep
            // above. `item_to_call` has a second, unconditional writer
            // (`ResponseOutputItemAdded`, which must register every item with
            // an `id` so the delta path has a correlator to look up), so it
            // can be non-empty for an item that was never, and will never be,
            // emitted (for example it is absent from `response.output`).
            // `emitted_items` has no such writer: every
            // insertion into it is paired, in the same branch, with a
            // `ToolCallDelta` for that item. The delta of a dropped cut call
            // with no `id` has no entry, and the cut then sets the reason
            // (see the `emitted_items` doc). Reading it after the sweep
            // is not the alternative spec §4.5 rejects (gating on
            // `emitted_items` INSTEAD OF reconciling, which would silently
            // drop a call the API described) — by this point reconciliation
            // has already run to completion, so `emitted_items` reflects
            // everything emittable.
            ResponseStreamEvent::ResponseCompleted(e) => {
                let mut out: Vec<ModelEvent> = e
                    .response
                    .output
                    .iter()
                    .filter_map(|item| self.emit_call_if_unseen(item))
                    .collect();
                // The order is fixed. `emit_dropped_cuts` takes `call_ends`,
                // so `cut_emitted` must read it first. `emit_dropped_cuts` also
                // changes `emitted_items`, and a `completed` record with no
                // `id` could then clear a cut.
                let mut cuts = self.cut_emitted();
                let (dropped, dropped_cuts) = self.emit_dropped_cuts();
                out.extend(dropped);
                cuts.extend(dropped_cuts);
                self.warn_unresolved_pending();
                // Resolve AFTER the sweep: a call that only the sweep emits
                // must count towards `has_tool_calls` (SMA-562).
                let reason = e
                    .response
                    .incomplete_details
                    .as_ref()
                    .map(|d| d.reason.as_str());
                let mut finish =
                    completed_finish(&e.response.status, reason, !self.emitted_items.is_empty());
                if matches!(e.response.status, Status::Completed) && !cuts.is_empty() {
                    warn_cut_calls(&cuts);
                    finish = FinishReason::Length;
                }
                out.extend(self.layout_event());
                out.extend(terminal_events(e.response.usage, finish));
                Ok(out)
            }

            // Terminal: response incomplete — map reason to FinishReason.
            ResponseStreamEvent::ResponseIncomplete(e) => {
                let reason = e
                    .response
                    .incomplete_details
                    .as_ref()
                    .map(|d| d.reason.as_str());
                let resolved = incomplete_finish(reason, &e.response.status);
                self.warn_unresolved_pending();
                let mut out: Vec<ModelEvent> = self.layout_event().into_iter().collect();
                out.extend(terminal_events(e.response.usage, resolved));
                Ok(out)
            }

            // Terminal: response failed — emit error on the outer stream.
            ResponseStreamEvent::ResponseFailed(e) => {
                let err = match e.response.error {
                    Some(err) => {
                        let code_value = serde_json::to_value(&err.code).ok();
                        let code = code_value.as_ref().and_then(Value::as_str);
                        let ty = err.r#type.as_deref();
                        classify_api_error(
                            ErrorOrigin::Stream(inband_status(code, ty)),
                            code,
                            ty,
                            &err.message,
                            None,
                        )
                    }
                    None => {
                        ModelError::Other(anyhow::anyhow!("response.failed with no error details"))
                    }
                };
                tracing::warn!(
                    target: "paigasus::openai::responses",
                    kind = "api_error",
                    variant = model_error_kind(&err),
                    "Responses API error event"
                );
                Err(err)
            }

            // All other events → drop with debug log.
            // Unreachable in practice: the `USED_TYPES` gate at the top of
            // `consume_inner` drops every other type. Kept for exhaustiveness.
            other => {
                tracing::debug!(
                    target: "paigasus::openai::responses",
                    event_type = other.event_type(),
                    "unhandled Responses API event"
                );
                Ok(vec![])
            }
        }
    }
}

/// Resolve the finish reason of a `response.incomplete` event (SMA-880).
///
/// `content_filter` gives `ContentFilter`. Every other `reason` (including
/// `max_output_tokens`, `max_messages`, `steered`, an unknown value and the
/// empty string) gives `Length`. A null `reason` gives `Length` for every
/// `status`. The event says the response did not end normally, so the
/// mapping fails closed: core refuses tool calls under `Length`, and the
/// result never depends on whether a tool call was seen.
fn incomplete_finish(reason: Option<&str>, status: &Status) -> FinishReason {
    match reason {
        Some("content_filter") => return FinishReason::ContentFilter,
        Some("max_output_tokens") => {}
        Some(raw) => tracing::warn!(
            target: "paigasus::openai::responses",
            reason = %SafeType::new(raw),
            "response.incomplete with an unexpected reason; reporting Length"
        ),
        None if !matches!(status, Status::Incomplete) => tracing::warn!(
            target: "paigasus::openai::responses",
            status = ?status,
            "response.incomplete with an unexpected status; reporting Length"
        ),
        None => {}
    }
    FinishReason::Length
}

/// Resolve the finish reason of a `response.completed` event (SMA-945).
///
/// Status `completed` gives `ToolCalls` when `has_tool_calls`, else `Stop`.
/// Real traffic confirms that a turn whose sole output is a function call
/// still reports `status: "completed"` with `incomplete_details: null` (see
/// `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_tool_call.txt`),
/// so `status` alone cannot tell a tool-call turn from a text turn. The
/// caller passes `!emitted_items.is_empty()`, evaluated after the
/// `response.output` sweep. It does not read `item_to_call`: that map can
/// hold a call that `output_item.added` registered but that was never
/// emitted (for example a call that `response.output` omits), so
/// `emitted_items` tracks what was emitted (SMA-562).
///
/// Every other status says the response did not end normally, so the
/// mapping fails closed and logs one WARN with the wire name of the status:
/// `incomplete` resolves through `incomplete_finish` (so `content_filter`
/// stays `ContentFilter`), and `failed`, `cancelled`, `queued` and
/// `in_progress` give `Length`. Core refuses tool calls under both, and the
/// result never depends on `has_tool_calls`.
///
/// This function sees the response status only. When the status is
/// `completed` and a tool call item is cut, the caller replaces the reason
/// with `Length` (SMA-957).
fn completed_finish(status: &Status, reason: Option<&str>, has_tool_calls: bool) -> FinishReason {
    let wire = match status {
        Status::Completed if has_tool_calls => return FinishReason::ToolCalls,
        Status::Completed => return FinishReason::Stop,
        Status::Failed => "failed",
        Status::Cancelled => "cancelled",
        Status::Queued => "queued",
        Status::InProgress => "in_progress",
        Status::Incomplete => "incomplete",
    };
    tracing::warn!(
        target: "paigasus::openai::responses",
        status = wire,
        "response.completed with an unexpected status; refusing its tool calls"
    );
    match status {
        Status::Incomplete => incomplete_finish(reason, status),
        _ => FinishReason::Length,
    }
}

/// Build the terminal `[Usage, Finish]` event pair from a response's
/// usage snapshot and an already-resolved finish reason.
///
/// The caller resolves the reason: the `response.completed` arm through
/// `completed_finish`, the `response.incomplete` arm through
/// `incomplete_finish`.
///
/// **Invariant (SMA-522):** `Usage` is constructed *only* here, and this
/// function unconditionally appends `Finish` before returning. That — not the
/// incidental fact that both derive from one event — is what keeps the
/// backend's ordering correct. A future arm emitting `Usage` elsewhere would
/// break it.
fn terminal_events(usage: Option<ResponseUsage>, reason: FinishReason) -> Vec<ModelEvent> {
    let mut out = Vec::new();

    if let Some(u) = usage {
        out.push(ModelEvent::Usage {
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
            cached_input_tokens: Some(u.input_tokens_details.cached_tokens),
            cache_creation_input_tokens: u
                .input_tokens_details
                .cache_write_tokens
                .and_then(|n| u32::try_from(n).ok()),
            reasoning_tokens: Some(u.output_tokens_details.reasoning_tokens),
        });
    }

    out.push(ModelEvent::Finish { reason });
    out
}

#[cfg(test)]
mod tests {
    use async_openai::types::responses::{
        FunctionToolCall, OutputItem, OutputStatus, ResponseFunctionCallArgumentsDeltaEvent,
        ResponseOutputItemAddedEvent, ResponseOutputItemDoneEvent, ResponseStreamEvent,
    };

    use super::*;

    fn delta_event(item_id: &str, delta: &str) -> ResponseStreamEvent {
        ResponseStreamEvent::ResponseFunctionCallArgumentsDelta(
            ResponseFunctionCallArgumentsDeltaEvent {
                sequence_number: 0,
                item_id: item_id.to_owned(),
                output_index: 0,
                delta: delta.to_owned(),
            },
        )
    }

    fn added_event(item_id: &str, call_id: &str, name: &str) -> ResponseStreamEvent {
        ResponseStreamEvent::ResponseOutputItemAdded(ResponseOutputItemAddedEvent {
            sequence_number: 1,
            output_index: 0,
            item: named_item(name, Some(item_id), call_id, None, ""),
        })
    }

    fn function_item(item_id: &str, call_id: &str, name: &str, arguments: &str) -> OutputItem {
        let status = Some(OutputStatus::Completed);
        named_item(name, Some(item_id), call_id, status, arguments)
    }

    fn done_event(
        item_id: &str,
        call_id: &str,
        name: &str,
        arguments: &str,
    ) -> ResponseStreamEvent {
        ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
            sequence_number: 2,
            output_index: 0,
            item: function_item(item_id, call_id, name, arguments),
        })
    }

    fn fc_item(extra: serde_json::Value) -> serde_json::Value {
        let mut v = serde_json::json!({
            "type":"function_call","id":"i","call_id":"c","name":"n","arguments":"{}"
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    }

    #[test]
    fn prune_skips_unknown_item_in_added_and_done() {
        for t in ["response.output_item.added", "response.output_item.done"] {
            let mut v = serde_json::json!({"type":t,"item":{"type":"sma901_new","id":"x"}});
            match prune_unread(&mut v) {
                Prune::SkipEvent { item_type } => assert_eq!(item_type.as_str(), "sma901_new"),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn prune_skips_message_item_in_done() {
        let mut v = serde_json::json!({
            "type":"response.output_item.done","item":{"type":"message","id":"m"}
        });
        assert!(matches!(prune_unread(&mut v), Prune::SkipEvent { .. }));
    }

    #[test]
    fn prune_keeps_function_call_item_and_drops_caller() {
        let mut v = serde_json::json!({
            "type":"response.output_item.done",
            "item": fc_item(serde_json::json!({"caller":{"type":"sma901_new"}}))
        });
        assert_eq!(prune_unread(&mut v), Prune::Keep { removed: vec![] });
        assert!(v["item"].get("caller").is_none());
    }

    #[test]
    fn prune_keeps_item_with_missing_or_numeric_type() {
        for item in [serde_json::json!({"id":"x"}), serde_json::json!({"type":7})] {
            let mut v = serde_json::json!({"type":"response.output_item.added","item":item});
            let before = v.clone();
            assert_eq!(prune_unread(&mut v), Prune::Keep { removed: vec![] });
            assert_eq!(v, before);
        }
    }

    #[test]
    fn prune_filters_response_output() {
        let mut v = serde_json::json!({
            "type":"response.completed",
            "response":{"output":[
                {"type":"message","id":"m"},
                {"type":"sma901_new"},
                fc_item(serde_json::json!({"caller":{"type":"sma901_new"}})),
                {"id":"no_type"},
                {"type":7}
            ]}
        });
        let r = prune_unread(&mut v);
        assert_eq!(
            r,
            Prune::Keep {
                removed: vec![SafeType::new("message"), SafeType::new("sma901_new")]
            }
        );
        let out = v["response"]["output"].as_array().unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0]["type"], "function_call");
        assert!(out[0].get("caller").is_none());
        assert_eq!(out[1], serde_json::json!({"id":"no_type"}));
        assert_eq!(out[2], serde_json::json!({"type":7}));
    }

    #[test]
    fn prune_keeps_only_allowlisted_response_keys() {
        let mut resp = serde_json::Map::new();
        for k in RESPONSE_KEYS {
            resp.insert(k.to_owned(), serde_json::json!(k));
        }
        let expected = resp.clone();
        for k in ["service_tier", "reasoning", "tools", "text"] {
            resp.insert(k.to_owned(), serde_json::json!(1));
        }
        let mut v = serde_json::json!({"type":"response.completed","response":resp});
        assert_eq!(prune_unread(&mut v), Prune::Keep { removed: vec![] });
        assert_eq!(v["response"], serde_json::Value::Object(expected));
    }

    #[test]
    fn prune_leaves_other_events_unchanged() {
        for mut v in [
            serde_json::json!({"type":"response.output_text.delta","delta":"a"}),
            serde_json::json!({"type":"response.completed","response":null}),
        ] {
            let before = v.clone();
            assert_eq!(prune_unread(&mut v), Prune::Keep { removed: vec![] });
            assert_eq!(v, before);
        }
    }

    #[test]
    fn prune_keeps_broken_function_call() {
        use crate::backend::event::parse_value;
        let mut v = serde_json::json!({
            "type":"response.output_item.done",
            "item": fc_item(serde_json::json!({
                "caller":{"type":"sma901_new"},"arguments":5
            }))
        });
        prune_unread(&mut v);
        let r = parse_value::<ResponseStreamEvent>(v, 0);
        assert!(matches!(r, Err(ParseFailure::BadShape { .. })), "{r:?}");
    }

    #[test]
    fn read_item_types_match_function_call_tag() {
        let item = function_item("i", "c", "n", "{}");
        let v = serde_json::to_value(item).unwrap();
        assert_eq!(v["type"], READ_ITEM_TYPES[0]);
    }

    /// Baseline: `output_item.added` arrives before any deltas (happy path).
    /// The first delta should carry name=Some("search") and the real call_id.
    #[test]
    fn ordered_added_before_delta() {
        let mut t = ResponsesTranslator::new();

        let evs = t.consume(added_event("x", "c1", "search")).unwrap();
        assert!(
            evs.is_empty(),
            "added event alone should yield no ModelEvents"
        );

        let evs = t.consume(delta_event("x", "{\"q\":1}")).unwrap();
        assert_eq!(evs.len(), 1);
        match &evs[0] {
            ModelEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            } => {
                assert_eq!(call_id, "c1");
                assert_eq!(name.as_deref(), Some("search"));
                assert_eq!(args_delta, "{\"q\":1}");
            }
            other => panic!("expected ToolCallDelta, got {other:?}"),
        }

        // Second delta must NOT re-emit name.
        let evs2 = t.consume(delta_event("x", "more")).unwrap();
        assert_eq!(evs2.len(), 1);
        if let ModelEvent::ToolCallDelta { name, .. } = &evs2[0] {
            assert!(name.is_none(), "name must not be re-emitted");
        }
    }

    /// Out-of-order: delta arrives before `output_item.added`.
    /// The delta must be buffered; when `output_item.added` arrives, a single
    /// `ToolCallDelta` with the correct call_id and name must be flushed.
    #[test]
    fn out_of_order_delta_before_added() {
        let mut t = ResponsesTranslator::new();

        // Delta arrives first — should be silently buffered.
        let evs = t.consume(delta_event("x", "{\"q\":")).unwrap();
        assert!(
            evs.is_empty(),
            "delta before added should be buffered, not emitted; got {evs:?}"
        );

        // `output_item.added` arrives — should flush the buffered delta as one event.
        let evs = t.consume(added_event("x", "c1", "search")).unwrap();
        assert_eq!(
            evs.len(),
            1,
            "expected flushed ToolCallDelta on added; got {evs:?}"
        );
        match &evs[0] {
            ModelEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            } => {
                assert_eq!(
                    call_id, "c1",
                    "call_id must be the stable one from output_item.added"
                );
                assert_eq!(
                    name.as_deref(),
                    Some("search"),
                    "name must be emitted with flushed delta"
                );
                assert_eq!(args_delta, "{\"q\":", "buffered args must be flushed");
            }
            other => panic!("expected ToolCallDelta, got {other:?}"),
        }
    }

    /// Multiple out-of-order deltas for the same item_id are all buffered and
    /// flushed together as a single `ToolCallDelta`.
    #[test]
    fn multiple_orphan_deltas_concatenated() {
        let mut t = ResponsesTranslator::new();

        assert!(t.consume(delta_event("x", "part1")).unwrap().is_empty());
        assert!(t.consume(delta_event("x", "part2")).unwrap().is_empty());

        let evs = t.consume(added_event("x", "c2", "fn")).unwrap();
        assert_eq!(evs.len(), 1);
        if let ModelEvent::ToolCallDelta { args_delta, .. } = &evs[0] {
            assert_eq!(args_delta, "part1part2");
        } else {
            panic!("expected ToolCallDelta, got {evs:?}");
        }
    }

    /// Final-review fix: an empty `function_call_arguments.delta` for an
    /// item_id that has not yet been registered by `output_item.added` must
    /// not create a ghost `pending_args` entry. Before this fix it did
    /// (`{"fc_x": ""}`), which then tripped the `response.completed` orphan
    /// `warn!` with `orphans: 1` even though nothing was ever dropped.
    #[test]
    fn empty_orphan_delta_does_not_create_ghost_pending_entry() {
        let mut t = ResponsesTranslator::new();

        assert!(t.consume(delta_event("x", "")).unwrap().is_empty());
        assert!(
            !t.pending_args.contains_key("x"),
            "an empty delta must not create a pending_args entry; got {:?}",
            t.pending_args
        );
    }

    /// A minimal usage snapshot. Field values are arbitrary — nothing below
    /// inspects them, only that a `Usage` event is present.
    fn usage() -> ResponseUsage {
        ResponseUsage {
            input_tokens: 51,
            input_tokens_details: async_openai::types::responses::InputTokenDetails {
                cached_tokens: 0,
                cache_write_tokens: None,
            },
            output_tokens: 15,
            output_tokens_details: async_openai::types::responses::OutputTokenDetails {
                reasoning_tokens: 0,
            },
            total_tokens: 66,
        }
    }

    /// SMA-880: every reason except `content_filter` gives `Length`.
    #[test]
    fn incomplete_finish_maps_every_reason_per_spec() {
        for (reason, want) in [
            ("max_output_tokens", FinishReason::Length),
            ("content_filter", FinishReason::ContentFilter),
            ("max_messages", FinishReason::Length),
            ("steered", FinishReason::Length),
            ("some_future_reason", FinishReason::Length),
            ("", FinishReason::Length),
        ] {
            assert_eq!(
                incomplete_finish(Some(reason), &Status::Incomplete),
                want,
                "reason {reason:?}"
            );
        }
    }

    /// SMA-945: a tool call emitted by `output_item.done`, then a
    /// `response.completed` with a status other than `completed`, gives
    /// `[Usage, Finish(Length)]`. Before, `failed`, `cancelled`, `queued` and
    /// `in_progress` gave `Other(status)`, and the loop ran the call.
    #[test]
    fn completed_with_odd_status_after_emitted_call_gives_length() {
        let mut bad: Vec<String> = Vec::new();
        for status in ["failed", "cancelled", "queued", "in_progress", "incomplete"] {
            let mut t = ResponsesTranslator::new();
            let first = t
                .consume(done_event(
                    "fc_1",
                    "call_1",
                    "get_weather",
                    r#"{"city":"Berlin"}"#,
                ))
                .unwrap();
            if !first
                .iter()
                .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. }))
            {
                bad.push(format!("status {status}: tool call not emitted"));
            }
            let evs = t.consume(completed_event_with(status, "[]")).unwrap();
            if !matches!(
                evs.as_slice(),
                [
                    ModelEvent::Usage { .. },
                    ModelEvent::Finish {
                        reason: FinishReason::Length
                    }
                ]
            ) {
                bad.push(format!("status {status}: got {evs:?}"));
            }
        }
        assert!(
            bad.is_empty(),
            "{} status row(s) failed:\n{}",
            bad.len(),
            bad.join("\n")
        );
    }

    /// SMA-945: a call that only `response.output` holds is still emitted
    /// by the sweep (SMA-562), and the odd status then gives `Length`. The
    /// item has `"status":"completed"` whatever the response status:
    /// `emit_call_if_unseen` does not emit an item with any other status, and
    /// the row would then not test the sweep.
    #[test]
    fn completed_with_odd_status_sweeps_the_call_and_gives_length() {
        let output = r#"[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"get_weather","arguments":"{\"city\":\"Berlin\"}","status":"completed"}]"#;
        let mut bad: Vec<String> = Vec::new();
        for status in ["failed", "cancelled", "queued", "in_progress", "incomplete"] {
            let mut t = ResponsesTranslator::new();
            let evs = t.consume(completed_event_with(status, output)).unwrap();
            if !evs
                .iter()
                .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. }))
            {
                bad.push(format!("status {status}: tool call not emitted: {evs:?}"));
            }
            if !matches!(
                evs.as_slice(),
                [
                    ..,
                    ModelEvent::Usage { .. },
                    ModelEvent::Finish {
                        reason: FinishReason::Length
                    }
                ]
            ) {
                bad.push(format!("status {status}: got {evs:?}"));
            }
        }
        assert!(
            bad.is_empty(),
            "{} status row(s) failed:\n{}",
            bad.len(),
            bad.join("\n")
        );
    }

    /// SMA-945: the `response.completed` arm passes
    /// `incomplete_details.reason` to `completed_finish`. With status
    /// `incomplete` and reason `content_filter`, a turn with a swept tool
    /// call gives `ContentFilter`, as on `response.incomplete` (SMA-880).
    #[test]
    fn completed_with_incomplete_status_passes_the_reason_through() {
        let raw = r#"{"type":"response.completed","sequence_number":9,"response":{"id":"resp_test","object":"response","created_at":1787416935,"model":"gpt-4o-mini","status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"get_weather","arguments":"{}","status":"completed"}],"usage":{"input_tokens":57,"input_tokens_details":{"cached_tokens":0},"output_tokens":2,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":59}}}"#;
        let mut t = ResponsesTranslator::new();
        let evs = t.consume(event_from_json(raw)).unwrap();
        assert!(
            evs.iter()
                .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. })),
            "tool call not emitted: {evs:?}"
        );
        assert!(
            matches!(
                evs.as_slice(),
                [
                    ..,
                    ModelEvent::Usage { .. },
                    ModelEvent::Finish {
                        reason: FinishReason::ContentFilter
                    }
                ]
            ),
            "got {evs:?}"
        );
    }

    /// A null reason after an EMITTED tool call gives `Length` for every
    /// status. Before SMA-880, `completed` gave `ToolCalls` and `failed`
    /// gave `Other("failed")`.
    #[test]
    fn incomplete_with_null_reason_gives_length_for_every_status() {
        let mut bad: Vec<String> = Vec::new();
        for status in [
            "completed",
            "failed",
            "in_progress",
            "cancelled",
            "queued",
            "incomplete",
        ] {
            let mut t = ResponsesTranslator::new();
            let first = t
                .consume(done_event(
                    "fc_1",
                    "call_1",
                    "get_weather",
                    r#"{"city":"Berlin"}"#,
                ))
                .unwrap();
            if !first
                .iter()
                .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. }))
            {
                bad.push(format!("status {status}: tool call not emitted"));
            }
            let evs = t.consume(incomplete_event_with(status, "null")).unwrap();
            if !matches!(
                evs.as_slice(),
                [
                    ModelEvent::Usage { .. },
                    ModelEvent::Finish {
                        reason: FinishReason::Length
                    }
                ]
            ) {
                bad.push(format!("status {status}: got {evs:?}"));
            }
        }
        assert!(
            bad.is_empty(),
            "{} status row(s) failed:\n{}",
            bad.len(),
            bad.join("\n")
        );
    }

    #[test]
    fn incomplete_with_unknown_reason_after_tool_call_gives_length() {
        let mut t = ResponsesTranslator::new();
        t.consume(done_event(
            "fc_1",
            "call_1",
            "get_weather",
            r#"{"city":"Berlin"}"#,
        ))
        .unwrap();
        let evs = t
            .consume(incomplete_event_with(
                "incomplete",
                r#"{"reason":"some_future_reason"}"#,
            ))
            .unwrap();
        assert!(
            matches!(
                evs.last(),
                Some(ModelEvent::Finish {
                    reason: FinishReason::Length
                })
            ),
            "got {evs:?}"
        );
    }

    /// A call registered only by `output_item.added` is never emitted.
    #[test]
    fn incomplete_with_unknown_reason_after_added_only_gives_length_and_no_delta() {
        let mut t = ResponsesTranslator::new();
        let first = t
            .consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap();
        let evs = t
            .consume(incomplete_event_with(
                "incomplete",
                r#"{"reason":"some_future_reason"}"#,
            ))
            .unwrap();
        assert!(!first
            .iter()
            .chain(evs.iter())
            .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. })));
        assert!(
            matches!(
                evs.last(),
                Some(ModelEvent::Finish {
                    reason: FinishReason::Length
                })
            ),
            "got {evs:?}"
        );
    }

    /// A nonzero `input_tokens_details.cache_write_tokens` must reach the
    /// emitted `Usage` as `cache_creation_input_tokens`; a negative value
    /// (outside the core field's range) maps to `None`.
    #[test]
    fn terminal_events_maps_cache_write_tokens_to_cache_creation() {
        let mut u = usage();
        u.input_tokens_details.cache_write_tokens = Some(7);
        let events = terminal_events(Some(u), FinishReason::Stop);
        assert!(
            matches!(
                events.first(),
                Some(ModelEvent::Usage {
                    cache_creation_input_tokens: Some(7),
                    ..
                })
            ),
            "expected cache_creation_input_tokens Some(7), got {events:?}"
        );
        let mut neg = usage();
        neg.input_tokens_details.cache_write_tokens = Some(-1);
        let events = terminal_events(Some(neg), FinishReason::Stop);
        assert!(matches!(
            events.first(),
            Some(ModelEvent::Usage {
                cache_creation_input_tokens: None,
                ..
            })
        ));
    }

    /// SMA-562 §2.2 — a resumed background stream describes a tool call
    /// entirely on `output_item.done`: no `output_item.added`, no argument
    /// deltas. Ids and arguments are transcribed from the 2026-08-22 capture
    /// (`GET /v1/responses/{id}?stream=true&starting_after=9`).
    ///
    /// Before this fix the translator emitted nothing here, because
    /// `ToolCallDelta` came only from the argument-delta path.
    #[test]
    fn done_without_added_or_deltas_emits_tool_call() {
        let mut t = ResponsesTranslator::new();

        let evs = t
            .consume(done_event(
                "fc_0aae0e68b2ddb1af006a89d1c124c487d293f21c9ada8e4e5d",
                "call_lQOsuE9Lx2s6d70xJ88uClEk",
                "get_weather",
                "{\"city\":\"Berlin\"}",
            ))
            .unwrap();

        assert_eq!(evs.len(), 1, "expected one ToolCallDelta, got {evs:?}");
        match &evs[0] {
            ModelEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            } => {
                assert_eq!(call_id, "call_lQOsuE9Lx2s6d70xJ88uClEk");
                assert_eq!(name.as_deref(), Some("get_weather"));
                assert_eq!(args_delta, "{\"city\":\"Berlin\"}");
            }
            other => panic!("expected ToolCallDelta, got {other:?}"),
        }

        // The capture's second and final event. Driving it here is what makes
        // this test the whole §2.2 shape rather than just its first half: the
        // terminal sweep must find the call already in `emitted_items` and add
        // nothing, and the turn must still report `ToolCalls` — which before
        // the fix it did not, because `item_to_call` was empty.
        let evs = t
            .consume(completed_event(
                r#"[{"id":"fc_0aae0e68b2ddb1af006a89d1c124c487d293f21c9ada8e4e5d",
                     "type":"function_call","status":"completed",
                     "arguments":"{\"city\":\"Berlin\"}",
                     "call_id":"call_lQOsuE9Lx2s6d70xJ88uClEk","name":"get_weather"}]"#,
            ))
            .unwrap();

        assert!(
            !evs.iter()
                .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. })),
            "the terminal sweep must not re-emit a call `done` already emitted; got {evs:?}"
        );
        assert!(
            matches!(
                evs.last(),
                Some(ModelEvent::Finish {
                    reason: FinishReason::ToolCalls
                })
            ),
            "expected Finish(ToolCalls) last, got {evs:?}"
        );
    }

    /// The dedup guard: once the argument deltas have carried the arguments,
    /// `output_item.done` repeats the WHOLE string, so emitting it again would
    /// duplicate them. Passes before the fix only because the arm did not
    /// exist; it must keep passing after.
    #[test]
    fn done_after_deltas_does_not_double_emit() {
        let mut t = ResponsesTranslator::new();

        t.consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap();
        t.consume(delta_event("fc_1", "{\"city\":")).unwrap();
        t.consume(delta_event("fc_1", "\"Berlin\"}")).unwrap();

        let evs = t
            .consume(done_event(
                "fc_1",
                "call_1",
                "get_weather",
                "{\"city\":\"Berlin\"}",
            ))
            .unwrap();

        assert!(
            evs.is_empty(),
            "done must not re-emit arguments already carried by deltas; got {evs:?}"
        );
    }

    /// A truncated turn can carry `status: "incomplete"` with partial,
    /// unparseable `arguments`. `output_item.done` emits nothing for it,
    /// because a later `completed` entry can replace the arguments. If no
    /// entry does, `response.completed` emits the call and gives `Length`
    /// (SMA-957).
    #[test]
    fn incomplete_status_item_is_not_emitted() {
        let mut t = ResponsesTranslator::new();

        let evs = t
            .consume(ResponseStreamEvent::ResponseOutputItemDone(
                ResponseOutputItemDoneEvent {
                    sequence_number: 2,
                    output_index: 0,
                    item: OutputItem::FunctionCall(FunctionToolCall {
                        arguments: "{\"cit".to_owned(),
                        call_id: "call_trunc".to_owned(),
                        namespace: None,
                        name: "get_weather".to_owned(),
                        id: Some("fc_trunc".to_owned()),
                        status: Some(OutputStatus::Incomplete),
                        caller: None,
                        r#async: None,
                    }),
                },
            ))
            .unwrap();

        assert!(
            evs.is_empty(),
            "an incomplete item must not be emitted; got {evs:?}"
        );
        assert!(
            t.item_to_call.is_empty(),
            "`output_item.done` must not register an Incomplete item into \
             item_to_call"
        );
    }

    /// The buffer-preference branch of `emit_call_if_unseen`: when the
    /// terminal item reports empty `arguments` but earlier out-of-order
    /// deltas were buffered for its `item_id`, the buffered text — not the
    /// empty string — must be what gets emitted.
    #[test]
    fn done_with_empty_arguments_prefers_buffered_deltas() {
        let mut t = ResponsesTranslator::new();

        // Delta arrives before any `output_item.added`/`done` — buffered.
        assert!(t
            .consume(delta_event("fc_buf", "{\"city\":\"Berlin\"}"))
            .unwrap()
            .is_empty());

        let evs = t
            .consume(done_event("fc_buf", "call_buf", "get_weather", ""))
            .unwrap();

        assert_eq!(evs.len(), 1, "expected one ToolCallDelta, got {evs:?}");
        match &evs[0] {
            ModelEvent::ToolCallDelta {
                name, args_delta, ..
            } => {
                assert_eq!(
                    args_delta, "{\"city\":\"Berlin\"}",
                    "must prefer the buffered deltas over the terminal item's empty arguments"
                );
                assert_eq!(name.as_deref(), Some("get_weather"));
            }
            other => panic!("expected ToolCallDelta, got {other:?}"),
        }
    }

    /// Build a `response.completed` event carrying `output_json` as its
    /// `output` array.
    ///
    /// Deserialized rather than struct-literal'd: `Response` has six required
    /// fields (`id`, `object`, `created_at`, `model`, `status`, `output`) and
    /// ~40 optional ones, so this is both shorter and closer to the wire.
    fn completed_event(output_json: &str) -> ResponseStreamEvent {
        completed_event_with("completed", output_json)
    }

    /// Like `completed_event`, with a chosen response `status` (SMA-945).
    fn completed_event_with(status: &str, output_json: &str) -> ResponseStreamEvent {
        let raw = format!(
            r#"{{"type":"response.completed","sequence_number":9,"response":{{
                "id":"resp_test","object":"response","created_at":1787416935,
                "model":"gpt-4o-mini","status":"{status}","output":{output_json},
                "usage":{{"input_tokens":57,"input_tokens_details":{{"cached_tokens":0}},
                "output_tokens":2,"output_tokens_details":{{"reasoning_tokens":0}},
                "total_tokens":59}}}}}}"#
        );
        serde_json::from_str(&raw).expect("completed_event JSON must parse")
    }

    /// SMA-562 §3 — the shape the ticket literally reports, and the reason
    /// `output_item.done` alone is not the fix: `output_item.added` registers
    /// the call into `item_to_call`, no argument deltas stream, and NO
    /// `output_item.done` arrives. A terminal step that read the
    /// non-empty `item_to_call` would report `ToolCalls` for a call that was
    /// never emitted. The completed arm now reads `emitted_items` instead.
    ///
    /// This sequence is SYNTHETIC. §2.1's captures could not produce it — a
    /// zero-argument tool streams one `"{}"` delta on every model tried — so
    /// unlike the §2.2 fixture this one is constructed, and is labelled as
    /// such per this crate's fixture-provenance discipline.
    #[test]
    fn added_then_completed_without_deltas_emits_tool_call() {
        let mut t = ResponsesTranslator::new();

        assert!(t
            .consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap()
            .is_empty());

        let evs = t
            .consume(completed_event(
                r#"[{"id":"fc_1","type":"function_call","status":"completed",
                     "arguments":"{\"city\":\"Berlin\"}","call_id":"call_1",
                     "name":"get_weather"}]"#,
            ))
            .unwrap();

        let deltas: Vec<_> = evs
            .iter()
            .filter(|e| matches!(e, ModelEvent::ToolCallDelta { .. }))
            .collect();
        assert_eq!(
            deltas.len(),
            1,
            "Finish(ToolCalls) must not be reported without a ToolCallDelta; got {evs:?}"
        );
        match deltas[0] {
            ModelEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            } => {
                assert_eq!(call_id, "call_1");
                assert_eq!(name.as_deref(), Some("get_weather"));
                assert_eq!(args_delta, "{\"city\":\"Berlin\"}");
            }
            other => panic!("expected ToolCallDelta, got {other:?}"),
        }

        // The reconciled delta must precede the terminal pair.
        assert!(
            matches!(evs[0], ModelEvent::ToolCallDelta { .. }),
            "ToolCallDelta must come before Usage/Finish; got {evs:?}"
        );
        assert!(
            matches!(
                evs.last(),
                Some(ModelEvent::Finish {
                    reason: FinishReason::ToolCalls
                })
            ),
            "expected Finish(ToolCalls) last, got {evs:?}"
        );
    }

    /// The ordinary path must be unchanged: deltas carried the arguments, so
    /// reconciliation at `completed` finds `emitted_items` set and adds nothing.
    #[test]
    fn completed_after_deltas_emits_only_terminal_pair() {
        let mut t = ResponsesTranslator::new();

        t.consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap();
        t.consume(delta_event("fc_1", "{\"city\":\"Berlin\"}"))
            .unwrap();

        let evs = t
            .consume(completed_event(
                r#"[{"id":"fc_1","type":"function_call","status":"completed",
                     "arguments":"{\"city\":\"Berlin\"}","call_id":"call_1",
                     "name":"get_weather"}]"#,
            ))
            .unwrap();

        assert!(
            !evs.iter()
                .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. })),
            "completed must not re-emit arguments the deltas already carried; got {evs:?}"
        );
        assert!(matches!(evs[0], ModelEvent::Usage { .. }));
        assert!(matches!(
            evs.last(),
            Some(ModelEvent::Finish {
                reason: FinishReason::ToolCalls
            })
        ));
    }

    /// Parallel tool calls share one stream and are distinguished only by
    /// `item.id`. Every map in the translator keys on it, but nothing asserted
    /// that until now. The cross-provider conformance suite enforces the same
    /// "exactly one named delta per call_id" rule, where a regression would
    /// surface with no unit-level signal.
    ///
    /// A gets no `done` event — its only emission path is the `completed`
    /// sweep. B keeps its `done` event so the test still guards the ordinary
    /// path alongside the reconciliation path. (Controller finding 2, Task 2
    /// review: with both calls carrying a `done`, this test still passed
    /// with the entire sweep deleted — it wasn't exercising the code under
    /// test.)
    #[test]
    fn parallel_calls_emit_one_named_delta_each() {
        let mut t = ResponsesTranslator::new();

        let mut all = Vec::new();
        all.extend(
            t.consume(added_event("fc_a", "call_a", "get_weather"))
                .unwrap(),
        );
        all.extend(
            t.consume(added_event("fc_b", "call_b", "get_time"))
                .unwrap(),
        );
        // Only B streams arguments.
        all.extend(t.consume(delta_event("fc_b", "{}")).unwrap());
        all.extend(
            t.consume(done_event("fc_b", "call_b", "get_time", "{}"))
                .unwrap(),
        );
        all.extend(
            t.consume(completed_event(
                r#"[{"id":"fc_a","type":"function_call","status":"completed",
                     "arguments":"{\"city\":\"Rome\"}","call_id":"call_a","name":"get_weather"},
                    {"id":"fc_b","type":"function_call","status":"completed",
                     "arguments":"{}","call_id":"call_b","name":"get_time"}]"#,
            ))
            .unwrap(),
        );

        let mut named: Vec<(&str, &str)> = all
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
        named.sort_unstable();
        assert_eq!(
            named,
            vec![("call_a", "get_weather"), ("call_b", "get_time")],
            "expected exactly one named delta per call_id, got {all:?}"
        );

        // Args must be attributed to the right call: A is emitted exactly
        // once, entirely by the terminal reconciliation sweep (it has no
        // `done` event to double-count against).
        let a_args: String = all
            .iter()
            .filter_map(|e| match e {
                ModelEvent::ToolCallDelta {
                    call_id,
                    args_delta,
                    ..
                } if call_id == "call_a" => Some(args_delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(a_args, "{\"city\":\"Rome\"}");
    }

    /// SMA-957: an `incomplete` entry of `response.output` gives its
    /// `ToolCallDelta` and `Length`, so the loop refuses the call. This
    /// replaces SMA-562 spec §4.3 for the terminal event.
    #[test]
    fn completed_emits_and_refuses_incomplete_output_item() {
        let mut t = ResponsesTranslator::new();

        assert!(t
            .consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap()
            .is_empty());

        let evs = t
            .consume(completed_event(
                r#"[{"id":"fc_1","type":"function_call","status":"incomplete",
                     "arguments":"{\"cit","call_id":"call_1","name":"get_weather"}]"#,
            ))
            .unwrap();

        assert!(
            matches!(
                evs.as_slice(),
                [
                    ModelEvent::ToolCallDelta { call_id, .. },
                    ModelEvent::Usage { .. },
                    ModelEvent::Finish {
                        reason: FinishReason::Length
                    }
                ] if call_id == "call_1"
            ),
            "got {evs:?}"
        );
    }

    /// SMA-957: `OutputStatus` has a second cut value. An `in_progress` entry
    /// of `response.output` gives its `ToolCallDelta` and `Length`.
    #[test]
    fn completed_emits_and_refuses_in_progress_output_item() {
        let mut t = ResponsesTranslator::new();

        assert!(t
            .consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap()
            .is_empty());

        let evs = t
            .consume(completed_event(
                r#"[{"id":"fc_1","type":"function_call","status":"in_progress",
                     "arguments":"{\"cit","call_id":"call_1","name":"get_weather"}]"#,
            ))
            .unwrap();

        assert!(
            matches!(
                evs.as_slice(),
                [
                    ModelEvent::ToolCallDelta { call_id, .. },
                    ModelEvent::Usage { .. },
                    ModelEvent::Finish {
                        reason: FinishReason::Length
                    }
                ] if call_id == "call_1"
            ),
            "got {evs:?}"
        );
    }

    /// Regression for controller finding 1 (Task 2 review): `has_tool_calls`
    /// must read `emitted_items`, not `item_to_call`, evaluated after the
    /// reconciliation sweep. `output_item.added` registers `fc_1` into
    /// `item_to_call` unconditionally, but the call never appears in
    /// `response.output` (a truncated/empty `output` array) and is therefore
    /// never emitted by the sweep either. Gating on
    /// `!item_to_call.is_empty()` would still report `Finish { ToolCalls }`
    /// here with zero `ToolCallDelta`s — the exact defect this ticket exists
    /// to remove, reachable through a second path this task's original tests
    /// did not cover.
    #[test]
    fn added_then_completed_omitting_the_call_reports_stop() {
        let mut t = ResponsesTranslator::new();

        assert!(t
            .consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap()
            .is_empty());

        let evs = t.consume(completed_event("[]")).unwrap();

        assert!(
            !evs.iter()
                .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. })),
            "no call was ever described in response.output nor emitted; got {evs:?}"
        );
        assert!(
            matches!(
                evs.last(),
                Some(ModelEvent::Finish {
                    reason: FinishReason::Stop
                })
            ),
            "a call registered by `added` but omitted from response.output must report Stop, \
             not ToolCalls; got {evs:?}"
        );
    }

    /// Every `name` carried by a `ToolCallDelta` for `call_id`, in emission order.
    fn names_for<'a>(evs: &'a [ModelEvent], call_id: &str) -> Vec<&'a str> {
        evs.iter()
            .filter_map(|e| match e {
                ModelEvent::ToolCallDelta {
                    call_id: c,
                    name: Some(n),
                    ..
                } if c == call_id => Some(n.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Every `args_delta` for `call_id`, concatenated in emission order.
    fn args_for(evs: &[ModelEvent], call_id: &str) -> String {
        evs.iter()
            .filter_map(|e| match e {
                ModelEvent::ToolCallDelta {
                    call_id: c,
                    args_delta,
                    ..
                } if c == call_id => Some(args_delta.as_str()),
                _ => None,
            })
            .collect()
    }

    /// SMA-617 acceptance test. Two `output_item.added` events carry
    /// different `item.id`s but one `call_id`. The core contract allows
    /// exactly one name-carrying `ToolCallDelta` per non-blank `call_id`.
    /// The arguments of both items still reach the call, in wire order
    /// (merge, spec §4.2).
    ///
    /// SYNTHETIC: the shape is malformed and has no capture (SMA-533
    /// provenance rule), so it is a unit test, not a conformance fixture.
    #[test]
    fn two_items_one_call_id_emit_one_name() {
        let mut t = ResponsesTranslator::new();
        let mut all = Vec::new();
        all.extend(
            t.consume(added_event("fc_1", "call_A", "get_weather"))
                .unwrap(),
        );
        all.extend(
            t.consume(added_event("fc_2", "call_A", "get_weather"))
                .unwrap(),
        );
        all.extend(t.consume(delta_event("fc_1", "{\"a\":")).unwrap());
        all.extend(t.consume(delta_event("fc_2", "1}")).unwrap());

        assert_eq!(
            names_for(&all, "call_A"),
            vec!["get_weather"],
            "exactly one name-carrying delta per call_id; got {all:?}"
        );
        assert_eq!(args_for(&all, "call_A"), "{\"a\":1}");
    }

    /// SMA-617 §4.1: `output_item.done` for a second item of an already
    /// named call carries that item's arguments, with no name.
    #[test]
    fn alias_item_reconciled_on_done_carries_no_name() {
        let mut t = ResponsesTranslator::new();
        let mut all = Vec::new();
        all.extend(
            t.consume(added_event("fc_1", "call_A", "get_weather"))
                .unwrap(),
        );
        all.extend(t.consume(delta_event("fc_1", "{\"a\":1}")).unwrap());

        let done = t
            .consume(done_event("fc_2", "call_A", "get_weather", "{\"b\":2}"))
            .unwrap();
        assert_eq!(done.len(), 1, "got {done:?}");
        match &done[0] {
            ModelEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            } => {
                assert_eq!(call_id, "call_A");
                assert!(name.is_none(), "the call is already named; got {name:?}");
                assert_eq!(args_delta, "{\"b\":2}");
            }
            other => panic!("expected ToolCallDelta, got {other:?}"),
        }
        all.extend(done);
        assert_eq!(names_for(&all, "call_A"), vec!["get_weather"]);
    }

    /// SMA-617 §4.1: the `response.completed` sweep names a call shared by
    /// two items once, and delivers both items' arguments in output order.
    #[test]
    fn completed_sweep_names_a_shared_call_once() {
        let mut t = ResponsesTranslator::new();
        let evs = t
            .consume(completed_event(
                r#"[{"id":"fc_1","type":"function_call","status":"completed",
                     "arguments":"{\"a\":1}","call_id":"call_A","name":"get_weather"},
                    {"id":"fc_2","type":"function_call","status":"completed",
                     "arguments":"{\"b\":2}","call_id":"call_A","name":"get_weather"}]"#,
            ))
            .unwrap();

        assert_eq!(
            names_for(&evs, "call_A"),
            vec!["get_weather"],
            "got {evs:?}"
        );
        assert_eq!(args_for(&evs, "call_A"), "{\"a\":1}{\"b\":2}");
        assert!(
            matches!(
                evs.last(),
                Some(ModelEvent::Finish {
                    reason: FinishReason::ToolCalls
                })
            ),
            "expected Finish(ToolCalls) last, got {evs:?}"
        );
    }

    /// SMA-617: arguments buffered for a second item before its
    /// `output_item.added` are flushed with no name when the call is
    /// already named.
    #[test]
    fn buffered_alias_flush_carries_no_name() {
        let mut t = ResponsesTranslator::new();
        let mut all = Vec::new();
        all.extend(
            t.consume(added_event("fc_1", "call_A", "get_weather"))
                .unwrap(),
        );
        all.extend(t.consume(delta_event("fc_1", "{}")).unwrap());
        assert!(t
            .consume(delta_event("fc_2", "{\"b\":2}"))
            .unwrap()
            .is_empty());

        let flush = t
            .consume(added_event("fc_2", "call_A", "get_weather"))
            .unwrap();
        assert_eq!(flush.len(), 1, "got {flush:?}");
        match &flush[0] {
            ModelEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            } => {
                assert_eq!(call_id, "call_A");
                assert!(name.is_none(), "the call is already named; got {name:?}");
                assert_eq!(args_delta, "{\"b\":2}");
            }
            other => panic!("expected ToolCallDelta, got {other:?}"),
        }
        all.extend(flush);
        assert_eq!(names_for(&all, "call_A"), vec!["get_weather"]);
    }

    /// SMA-617 §3.3: a blank `call_id` is not an identity. The core
    /// contract forbids merging two parallel blank-id calls, so each item
    /// keeps its own name. Passes before and after the fix (regression
    /// guard).
    #[test]
    fn blank_call_ids_are_not_merged() {
        let mut t = ResponsesTranslator::new();
        let mut all = Vec::new();
        all.extend(t.consume(added_event("fc_1", "", "get_weather")).unwrap());
        all.extend(t.consume(added_event("fc_2", "", "get_time")).unwrap());
        all.extend(t.consume(delta_event("fc_1", "{}")).unwrap());
        all.extend(t.consume(delta_event("fc_2", "{}")).unwrap());

        let mut names = names_for(&all, "");
        names.sort_unstable();
        assert_eq!(names, vec!["get_time", "get_weather"], "got {all:?}");
    }

    /// SMA-617 §4.1: reconciliation dedup stays per item. An alias item
    /// that already streamed its deltas must not be re-emitted by its
    /// `done` or by the `completed` sweep. Kills the mutant "dedup keyed
    /// on name ownership", which passes every other test here.
    #[test]
    fn streamed_alias_is_not_re_emitted_by_reconciliation() {
        let mut t = ResponsesTranslator::new();
        let mut all = Vec::new();
        all.extend(
            t.consume(added_event("fc_1", "call_A", "get_weather"))
                .unwrap(),
        );
        all.extend(
            t.consume(added_event("fc_2", "call_A", "get_weather"))
                .unwrap(),
        );
        all.extend(t.consume(delta_event("fc_1", "{\"a\":1}")).unwrap());
        all.extend(t.consume(delta_event("fc_2", "{\"b\":2}")).unwrap());

        let mut tail = Vec::new();
        tail.extend(
            t.consume(done_event("fc_2", "call_A", "get_weather", "{\"b\":2}"))
                .unwrap(),
        );
        tail.extend(
            t.consume(completed_event(
                r#"[{"id":"fc_1","type":"function_call","status":"completed",
                     "arguments":"{\"a\":1}","call_id":"call_A","name":"get_weather"},
                    {"id":"fc_2","type":"function_call","status":"completed",
                     "arguments":"{\"b\":2}","call_id":"call_A","name":"get_weather"}]"#,
            ))
            .unwrap(),
        );

        assert!(
            !tail
                .iter()
                .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. })),
            "items whose deltas already streamed must not be re-emitted; got {tail:?}"
        );
        assert!(
            matches!(
                tail.last(),
                Some(ModelEvent::Finish {
                    reason: FinishReason::ToolCalls
                })
            ),
            "expected Finish(ToolCalls) last, got {tail:?}"
        );
        all.extend(tail);
        assert_eq!(names_for(&all, "call_A"), vec!["get_weather"]);
    }

    /// SMA-617 §3.2: the alias shape is malformed, so it is logged. Exactly
    /// one WARN per alias item (not per delta, and never for the owner),
    /// naming both items. Uses the crate-wide capture: see
    /// `crate::test_tracing` for why a per-test subscriber is not allowed.
    #[test]
    fn alias_item_warns_once() {
        use crate::test_tracing;

        test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(added_event("fc_1", "call_A", "get_weather"))
            .unwrap();
        t.consume(added_event("fc_2", "call_A", "get_weather"))
            .unwrap();
        t.consume(delta_event("fc_1", "{\"a\":")).unwrap();
        t.consume(delta_event("fc_2", "1")).unwrap();
        t.consume(delta_event("fc_2", "}")).unwrap();

        let alias_warns: Vec<_> = test_tracing::captured()
            .into_iter()
            .filter(|(target, fields)| {
                target == "paigasus::openai::responses"
                    && fields.contains("fc_1")
                    && fields.contains("fc_2")
            })
            .collect();
        assert_eq!(
            alias_warns.len(),
            1,
            "expected exactly one alias warning naming both items; got {alias_warns:?}"
        );
    }

    /// The warns this translator logged on this thread.
    fn orphan_warns() -> Vec<(String, String)> {
        crate::test_tracing::captured()
            .into_iter()
            .filter(|(target, _)| target == "paigasus::openai::responses")
            .collect()
    }

    /// The warns that `incomplete_finish` logged on this thread.
    fn incomplete_warns() -> Vec<String> {
        crate::test_tracing::captured()
            .into_iter()
            .filter(|(t, f)| {
                t == "paigasus::openai::responses" && f.contains("response.incomplete")
            })
            .map(|(_, f)| f)
            .collect()
    }

    #[test]
    fn incomplete_unknown_reason_warns_with_the_reason() {
        crate::test_tracing::start();
        incomplete_finish(Some("some_future_reason"), &Status::Incomplete);
        let w = incomplete_warns();
        assert_eq!(w.len(), 1, "got {w:?}");
        assert!(w[0].contains("some_future_reason"), "got {w:?}");
    }

    #[test]
    fn incomplete_unsafe_reason_warns_invalid_not_the_text() {
        let long_utf8 = "\u{fc}".repeat(40); // 80 bytes, multi-byte
        for raw in ["SMA880_SENTINEL Not Safe", "", long_utf8.as_str()] {
            crate::test_tracing::start();
            incomplete_finish(Some(raw), &Status::Incomplete);
            let w = incomplete_warns();
            assert_eq!(w.len(), 1, "raw {raw:?}: got {w:?}");
            assert!(w[0].contains("invalid"), "raw {raw:?}: got {w:?}");
            assert!(
                !w[0].contains("SMA880_SENTINEL") && !w[0].contains('\u{fc}'),
                "raw {raw:?}: got {w:?}"
            );
        }
    }

    /// The warns that `completed_finish` logged on this thread.
    fn completed_warns() -> Vec<String> {
        crate::test_tracing::captured()
            .into_iter()
            .filter(|(t, f)| t == "paigasus::openai::responses" && f.contains("response.completed"))
            .map(|(_, f)| f)
            .collect()
    }

    /// The five statuses other than `completed`, with their wire names.
    fn odd_statuses() -> [(Status, &'static str); 5] {
        [
            (Status::Failed, "failed"),
            (Status::Cancelled, "cancelled"),
            (Status::Queued, "queued"),
            (Status::InProgress, "in_progress"),
            (Status::Incomplete, "incomplete"),
        ]
    }

    /// SMA-945: status `completed` keeps the SMA-562 mapping. Real traffic
    /// confirms that a turn whose sole output is a function call still
    /// reports `status: "completed"` (see
    /// `tests/fixtures/responses_tool_call.txt`), so `has_tool_calls` picks
    /// `ToolCalls` over `Stop`.
    #[test]
    fn completed_finish_completed_status_keeps_tool_calls_and_stop() {
        assert_eq!(
            completed_finish(&Status::Completed, None, true),
            FinishReason::ToolCalls
        );
        assert_eq!(
            completed_finish(&Status::Completed, None, false),
            FinishReason::Stop
        );
    }

    /// SMA-945: a status other than `completed` gives `Length`, so the loop
    /// refuses the tool calls. Before, `failed`, `cancelled`, `queued` and
    /// `in_progress` gave `Other(status)`, and the tool calls ran.
    #[test]
    fn completed_finish_odd_status_with_tool_calls_gives_length() {
        for (status, wire) in odd_statuses() {
            assert_eq!(
                completed_finish(&status, None, true),
                FinishReason::Length,
                "status {wire}"
            );
        }
    }

    /// SMA-945: the text-only half of the upgrade note. A turn with no tool
    /// call also gives `Length`, not `Other(status)`.
    #[test]
    fn completed_finish_text_only_odd_status_gives_length() {
        for (status, wire) in odd_statuses() {
            assert_eq!(
                completed_finish(&status, None, false),
                FinishReason::Length,
                "status {wire}"
            );
        }
    }

    /// SMA-945: status `incomplete` uses the `response.incomplete` rule
    /// (SMA-880), so `content_filter` stays `ContentFilter`.
    #[test]
    fn completed_finish_incomplete_status_uses_incomplete_reason() {
        assert_eq!(
            completed_finish(&Status::Incomplete, Some("content_filter"), true),
            FinishReason::ContentFilter
        );
        assert_eq!(
            completed_finish(&Status::Incomplete, Some("max_output_tokens"), true),
            FinishReason::Length
        );
        assert_eq!(
            completed_finish(&Status::Incomplete, None, true),
            FinishReason::Length
        );
    }

    #[test]
    fn completed_finish_odd_status_warns_with_the_wire_name() {
        for (status, wire) in odd_statuses() {
            crate::test_tracing::start();
            completed_finish(&status, None, true);
            let w = completed_warns();
            assert_eq!(w.len(), 1, "status {wire}: got {w:?}");
            assert!(w[0].contains(wire), "status {wire}: got {w:?}");
        }
    }

    #[test]
    fn completed_finish_completed_status_does_not_warn() {
        for has_tool_calls in [true, false] {
            crate::test_tracing::start();
            completed_finish(&Status::Completed, None, has_tool_calls);
            assert!(
                completed_warns().is_empty(),
                "has_tool_calls {has_tool_calls}: got {:?}",
                completed_warns()
            );
        }
    }

    #[test]
    fn incomplete_null_reason_with_odd_status_warns_with_the_status() {
        crate::test_tracing::start();
        incomplete_finish(None, &Status::Failed);
        let w = incomplete_warns();
        assert_eq!(w.len(), 1, "got {w:?}");
        assert!(w[0].to_lowercase().contains("failed"), "got {w:?}");
    }

    #[test]
    fn incomplete_expected_values_do_not_warn() {
        for reason in [Some("max_output_tokens"), Some("content_filter"), None] {
            crate::test_tracing::start();
            incomplete_finish(reason, &Status::Incomplete);
            assert!(
                incomplete_warns().is_empty(),
                "{reason:?}: got {:?}",
                incomplete_warns()
            );
        }
    }

    #[test]
    fn completed_with_orphans_warns_once() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(delta_event("x", "SECRET")).unwrap();
        t.consume(completed_event("[]")).unwrap();
        let warns = orphan_warns();
        assert_eq!(warns.len(), 1, "got {warns:?}");
        assert!(warns[0].1.contains("orphans=1"), "got {warns:?}");
        assert!(!warns[0].1.contains("SECRET"), "got {warns:?}");
    }

    #[test]
    fn completed_with_two_orphans_reports_the_count() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(delta_event("x", "SECRET")).unwrap();
        t.consume(delta_event("y", "SECRET")).unwrap();
        t.consume(completed_event("[]")).unwrap();
        let warns = orphan_warns();
        assert_eq!(warns.len(), 1, "got {warns:?}");
        assert!(warns[0].1.contains("orphans=2"), "got {warns:?}");
    }

    #[test]
    fn completed_then_eof_warns_once() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(delta_event("x", "SECRET")).unwrap();
        t.consume(completed_event("[]")).unwrap();
        t.warn_unresolved_pending();
        assert_eq!(orphan_warns().len(), 1, "got {:?}", orphan_warns());
    }

    #[test]
    fn incomplete_then_eof_warns_once() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(delta_event("x", "SECRET")).unwrap();
        let evs = t.consume(incomplete_event()).unwrap();
        assert_eq!(
            orphan_warns().len(),
            1,
            "the incomplete arm must log; got {:?}",
            orphan_warns()
        );
        t.warn_unresolved_pending();
        assert!(
            matches!(
                evs.as_slice(),
                [
                    ModelEvent::Usage { .. },
                    ModelEvent::Finish {
                        reason: FinishReason::Length
                    }
                ]
            ),
            "got {evs:?}"
        );
        let warns = orphan_warns();
        assert_eq!(warns.len(), 1, "got {warns:?}");
        assert!(warns[0].1.contains("orphans=1"), "got {warns:?}");
        assert!(!warns[0].1.contains("SECRET"), "got {warns:?}");
    }

    #[test]
    fn eof_with_orphans_warns_once() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(delta_event("x", "SECRET")).unwrap();
        t.warn_unresolved_pending();
        t.warn_unresolved_pending();
        assert_eq!(orphan_warns().len(), 1, "got {:?}", orphan_warns());
    }

    #[test]
    fn resolved_orphans_do_not_warn() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(delta_event("x", "a")).unwrap();
        t.consume(added_event("x", "c1", "fn")).unwrap();
        t.consume(completed_event("[]")).unwrap();
        t.warn_unresolved_pending();
        assert!(orphan_warns().is_empty(), "got {:?}", orphan_warns());
    }

    #[test]
    fn no_orphans_no_warn() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(completed_event("[]")).unwrap();
        t.warn_unresolved_pending();
        assert!(orphan_warns().is_empty(), "got {:?}", orphan_warns());
    }

    /// A stream that ends with no terminal event logs the orphans once and
    /// emits no `Finish`.
    #[tokio::test]
    async fn truncated_stream_warns_about_orphans() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        crate::test_tracing::start();
        let body = concat!(
            "data: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_01\",\"object\":\"response\",\"created_at\":1,\"model\":\"gpt-5\",\"output\":[],\"status\":\"in_progress\"}}\n\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"sequence_number\":1,\"item_id\":\"fc_x\",\"output_index\":0,\"delta\":\"SECRET\"}\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/event-stream"),
            )
            .mount(&server)
            .await;
        let model = OpenAiModel::responses("gpt-5")
            .api_key("sk-test")
            .base_url(server.uri())
            .build()
            .unwrap();
        let stream = invoke(&model, ModelRequest::new(), CancellationToken::new())
            .await
            .unwrap();
        let items: Vec<_> = stream.collect().await;
        assert!(items.iter().all(|i| i.is_ok()), "got {items:?}");
        assert!(
            !items
                .iter()
                .any(|i| matches!(i, Ok(ModelEvent::Finish { .. }))),
            "got {items:?}"
        );
        let warns = orphan_warns();
        assert_eq!(warns.len(), 1, "got {warns:?}");
        assert!(warns[0].1.contains("orphans=1"), "got {warns:?}");
        assert!(!warns[0].1.contains("SECRET"), "got {warns:?}");
    }

    #[test]
    fn provider_type_is_ignored() {
        use paigasus_helikon_core::{ProviderToolType, ToolDef};
        let model = OpenAiModel::responses("gpt-4o")
            .api_key("sk-test")
            .build()
            .unwrap();
        let plain = ToolDef::new("memory", "d", serde_json::json!({"type": "object"}));
        let typed = plain
            .clone()
            .with_provider_types(vec![ProviderToolType::new("anthropic", "memory_20250818")]);
        let body = |def: ToolDef| {
            let mut req = ModelRequest::new();
            req.tools = vec![def];
            serde_json::to_value(build_request(&model, &req, true).unwrap()).unwrap()
        };
        assert_eq!(body(typed), body(plain));
    }

    fn event_from_json(raw: &str) -> ResponseStreamEvent {
        serde_json::from_str(raw).expect("event JSON must parse")
    }

    fn text_delta_event() -> ResponseStreamEvent {
        event_from_json(
            r#"{"type":"response.output_text.delta","sequence_number":3,"item_id":"msg_01","output_index":0,"content_index":0,"delta":"late"}"#,
        )
    }

    fn failed_event() -> ResponseStreamEvent {
        event_from_json(
            r#"{"type":"response.failed","sequence_number":3,"response":{"id":"resp_04","object":"response","created_at":1,"model":"gpt-5","output":[],"status":"failed","error":{"code":"server_error","message":"upstream model unavailable"}}}"#,
        )
    }

    /// A raw `error` event. `invoke` gives it to `on_error_event`.
    fn error_event() -> Value {
        serde_json::json!({
            "type": "error",
            "sequence_number": 3,
            "code": "server_error",
            "message": "late error",
            "param": null,
        })
    }

    /// Like `incomplete_event`, with a chosen `status` and raw JSON for
    /// `incomplete_details` (`"null"` or `{"reason":"x"}`).
    fn incomplete_event_with(status: &str, details: &str) -> ResponseStreamEvent {
        event_from_json(&format!(
            r#"{{"type":"response.incomplete","sequence_number":2,"response":{{"id":"resp_02","object":"response","created_at":1,"model":"gpt-5","output":[],"status":"{status}","incomplete_details":{details},"usage":{{"input_tokens":10,"output_tokens":50,"input_tokens_details":{{"cached_tokens":0}},"output_tokens_details":{{"reasoning_tokens":0}},"total_tokens":60}}}}}}"#
        ))
    }

    fn incomplete_event() -> ResponseStreamEvent {
        event_from_json(
            r#"{"type":"response.incomplete","sequence_number":2,"response":{"id":"resp_02","object":"response","created_at":1,"model":"gpt-5","output":[],"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"usage":{"input_tokens":10,"output_tokens":50,"input_tokens_details":{"cached_tokens":0},"output_tokens_details":{"reasoning_tokens":0},"total_tokens":60}}}"#,
        )
    }

    fn refusal_delta_event() -> ResponseStreamEvent {
        event_from_json(
            r#"{"type":"response.refusal.delta","sequence_number":3,"item_id":"msg_01","output_index":0,"content_index":0,"delta":"no"}"#,
        )
    }

    fn reasoning_summary_delta_event() -> ResponseStreamEvent {
        event_from_json(
            r#"{"type":"response.reasoning_summary_text.delta","sequence_number":3,"item_id":"rs_01","output_index":0,"summary_index":0,"delta":"hm"}"#,
        )
    }

    fn reasoning_text_delta_event() -> ResponseStreamEvent {
        event_from_json(
            r#"{"type":"response.reasoning_text.delta","sequence_number":3,"item_id":"rs_01","output_index":0,"content_index":0,"delta":"hm"}"#,
        )
    }

    /// SMA-896: every `consume_inner` arm has an entry in `USED_TYPES`.
    #[test]
    fn used_types_match_listed_events() {
        let events = [
            text_delta_event(),
            refusal_delta_event(),
            reasoning_summary_delta_event(),
            reasoning_text_delta_event(),
            added_event("fc_1", "call_1", "search"),
            done_event("fc_1", "call_1", "search", "{}"),
            delta_event("fc_1", "{}"),
            completed_event("[]"),
            incomplete_event(),
            failed_event(),
        ];
        assert_eq!(events.len(), USED_TYPES.len());
        let mut seen = HashSet::new();
        for ev in &events {
            assert!(USED_TYPES.contains(&ev.event_type()), "{}", ev.event_type());
            seen.insert(ev.event_type());
        }
        assert_eq!(seen.len(), 10);
    }

    /// SMA-896: a known but unused type is dropped by the list gate.
    #[test]
    fn unused_type_is_dropped_by_list_gate() {
        let mut t = ResponsesTranslator::new();
        let ev = event_from_json(
            r#"{"type":"response.content_part.added","sequence_number":1,"item_id":"msg_01","output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}"#,
        );
        assert!(!USED_TYPES.contains(&ev.event_type()));
        assert!(t.consume(ev).unwrap().is_empty());
        let out = t.consume(text_delta_event()).unwrap();
        assert!(matches!(out.as_slice(), [ModelEvent::TokenDelta { .. }]));
    }

    fn fail(json: &str) -> ParseFailure {
        crate::backend::event::parse_event::<ResponseStreamEvent>(json).unwrap_err()
    }

    fn unknown_failure() -> ParseFailure {
        fail(r#"{"type":"response.sma896_new","x":1}"#)
    }

    fn unused_bad_shape_failure() -> ParseFailure {
        fail(r#"{"type":"response.content_part.added","sequence_number":1}"#)
    }

    fn used_bad_shape_failure() -> ParseFailure {
        fail(
            r#"{"type":"response.output_text.delta","sequence_number":1,"item_id":"m","output_index":0,"content_index":0,"delta":7}"#,
        )
    }

    fn error_class_failures() -> Vec<ParseFailure> {
        vec![
            fail("{"),
            fail(r#"{"sequence_number":1}"#),
            fail(r#"{"type":5}"#),
            fail(r#"{"type":null}"#),
            fail("[]"),
        ]
    }

    #[test]
    fn decide_unknown_type_is_drop() {
        let t = ResponsesTranslator::new();
        let f = unknown_failure();
        assert!(matches!(f, ParseFailure::UnknownType { .. }));
        assert_eq!(t.decide(&f), ParseAction::Drop);
    }

    #[test]
    fn decide_unknown_invalid_string_type_is_drop() {
        let t = ResponsesTranslator::new();
        let f = fail(r#"{"type":"Response.NEW"}"#);
        assert!(matches!(f, ParseFailure::UnknownType { .. }));
        assert_eq!(f.event_type().unwrap().as_str(), "invalid");
        assert_eq!(t.decide(&f), ParseAction::Drop);
    }

    #[test]
    fn decide_bad_shape_unused_type_is_drop() {
        let t = ResponsesTranslator::new();
        let f = unused_bad_shape_failure();
        assert!(matches!(f, ParseFailure::BadShape { .. }));
        assert_eq!(t.decide(&f), ParseAction::Drop);
    }

    #[test]
    fn decide_bad_shape_used_type_is_error() {
        let t = ResponsesTranslator::new();
        let f = used_bad_shape_failure();
        assert!(matches!(f, ParseFailure::BadShape { .. }));
        assert_eq!(t.decide(&f), ParseAction::Error);
    }

    #[test]
    fn decide_not_json_missing_and_non_string_type_are_error() {
        let t = ResponsesTranslator::new();
        for f in error_class_failures() {
            assert_eq!(t.decide(&f), ParseAction::Error, "{f:?}");
        }
    }

    #[test]
    fn decide_after_terminal_is_after_terminal() {
        let mut t = ResponsesTranslator::new();
        t.consume(completed_event("[]")).unwrap();
        let mut all = error_class_failures();
        all.extend([
            unknown_failure(),
            unused_bad_shape_failure(),
            used_bad_shape_failure(),
        ]);
        for f in all {
            assert_eq!(t.decide(&f), ParseAction::AfterTerminal, "{f:?}");
        }
    }

    #[test]
    fn every_used_type_with_bad_shape_is_error() {
        let t = ResponsesTranslator::new();
        for ty in USED_TYPES {
            let json = format!(r#"{{"type":"{ty}","sequence_number":1}}"#);
            let f = fail(&json);
            assert_eq!(t.decide(&f), ParseAction::Error, "{ty}");
        }
    }

    #[test]
    fn drop_then_delta_still_translates() {
        let mut t = ResponsesTranslator::new();
        assert!(t.on_parse_failure(unknown_failure()).is_none());
        let out = t.consume(text_delta_event()).unwrap();
        assert!(matches!(out.as_slice(), [ModelEvent::TokenDelta { .. }]));
    }

    #[test]
    fn error_then_consume_gives_nothing() {
        let mut t = ResponsesTranslator::new();
        assert!(t.on_parse_failure(used_bad_shape_failure()).is_some());
        assert!(t.consume(text_delta_event()).unwrap().is_empty());
    }

    #[test]
    fn end_of_stream_cases() {
        let text = "openai responses stream ended before a terminal event";
        let mut t = ResponsesTranslator::new();
        t.on_parse_failure(unknown_failure());
        match t.end_of_stream() {
            Some(ModelError::Other(e)) => assert_eq!(e.to_string(), text),
            other => panic!("expected Other, got {other:?}"),
        }

        let mut t = ResponsesTranslator::new();
        assert!(t.end_of_stream().is_none());

        let mut t = ResponsesTranslator::new();
        t.on_parse_failure(unknown_failure());
        t.consume(completed_event("[]")).unwrap();
        assert!(t.end_of_stream().is_none());

        let mut t = ResponsesTranslator::new();
        t.on_parse_failure(unused_bad_shape_failure());
        assert!(t.end_of_stream().is_some());
    }

    const DROP_WARN: &str = "dropped stream events that did not parse";

    fn drop_warns() -> Vec<String> {
        crate::test_tracing::captured()
            .into_iter()
            .filter(|(target, f)| target == "paigasus::openai::responses" && f.contains(DROP_WARN))
            .map(|(_, f)| f)
            .collect()
    }

    #[test]
    fn drop_warn_once_at_completed() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.on_parse_failure(unknown_failure());
        t.on_parse_failure(unused_bad_shape_failure());
        t.consume(completed_event("[]")).unwrap();
        assert!(t.end_of_stream().is_none());
        drop(t); // a second WARN from `Drop` would show here
        let w = drop_warns();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("response.sma896_new"), "{w:?}");
        assert!(w[0].contains("response.content_part.added"), "{w:?}");
        assert!(w[0].contains("dropped=2"), "{w:?}");
    }

    #[test]
    fn drop_warn_once_at_gated_stream_error() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.on_parse_failure(unknown_failure());
        assert!(t
            .gate_stream_error(ModelError::Transport("x".into()), "transport")
            .is_some());
        drop(t); // a second WARN from `Drop` would show here
        assert_eq!(drop_warns().len(), 1);
    }

    #[test]
    fn drop_warn_once_at_parse_error() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.on_parse_failure(unknown_failure());
        assert!(t.on_parse_failure(used_bad_shape_failure()).is_some());
        assert!(t.end_of_stream().is_none());
        drop(t); // a second WARN from `Drop` would show here
        assert_eq!(drop_warns().len(), 1);
    }

    #[test]
    fn drop_warn_once_at_translator_drop() {
        crate::test_tracing::start();
        {
            let mut t = ResponsesTranslator::new();
            t.on_parse_failure(unknown_failure());
        }
        assert_eq!(drop_warns().len(), 1);
    }

    #[test]
    fn drop_warn_caps_names_at_eight() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        for i in 0..10 {
            t.on_parse_failure(fail(&format!(r#"{{"type":"response.sma896_n{i}"}}"#)));
        }
        t.consume(completed_event("[]")).unwrap();
        let w = drop_warns();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("dropped=10"), "{w:?}");
        assert_eq!(w[0].matches("response.sma896_n").count(), 8, "{w:?}");
    }

    /// The `malformed` list has the same cap. These 10 types are known to
    /// async-openai, are not in `USED_TYPES`, and fail to parse with no fields.
    #[test]
    fn drop_warn_caps_malformed_names_at_eight() {
        crate::test_tracing::start();
        let types = [
            "response.web_search_call.completed",
            "response.web_search_call.in_progress",
            "response.web_search_call.searching",
            "response.file_search_call.completed",
            "response.file_search_call.in_progress",
            "response.file_search_call.searching",
            "response.mcp_call.completed",
            "response.mcp_call.failed",
            "response.mcp_call.in_progress",
            "response.content_part.added",
        ];
        let mut t = ResponsesTranslator::new();
        for ty in types {
            let f = fail(&format!(r#"{{"type":"{ty}","sequence_number":1}}"#));
            assert!(matches!(f, ParseFailure::BadShape { .. }), "{ty}");
            assert!(t.on_parse_failure(f).is_none(), "{ty}");
        }
        t.consume(completed_event("[]")).unwrap();
        drop(t);
        let w = drop_warns();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("dropped=10"), "{w:?}");
        let malformed = w[0].split("malformed=").nth(1).expect("malformed field");
        assert_eq!(malformed.matches("response.").count(), 8, "{w:?}");
    }

    #[test]
    fn no_drop_no_warn() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(completed_event("[]")).unwrap();
        drop(t);
        assert!(drop_warns().is_empty());
    }

    #[test]
    fn drop_debug_line_has_no_sentinel() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.on_parse_failure(fail(
            r#"{"type":"response.sma896_new","x":"SMA896_SENTINEL_d1"}"#,
        ));
        let lines = crate::test_tracing::captured_with_debug();
        let dropped = lines
            .iter()
            .filter(|(_, f)| f.contains("action=\"dropped\""))
            .count();
        assert_eq!(dropped, 1, "{lines:?}");
        assert!(lines.iter().all(|(_, f)| !f.contains("SMA896_SENTINEL_d1")));
    }

    /// SMA-892: nothing follows `Finish` after `response.completed`.
    #[test]
    fn consume_after_completed_drops_events() {
        let mut t = ResponsesTranslator::new();
        let first = t.consume(completed_event("[]")).unwrap();
        assert!(matches!(first.last(), Some(ModelEvent::Finish { .. })));
        assert!(t.consume(text_delta_event()).unwrap().is_empty());
        assert!(t.consume(failed_event()).unwrap().is_empty());
        assert!(t.on_error_event(&error_event()).is_none());
        assert!(t.consume(completed_event("[]")).unwrap().is_empty());
    }

    /// SMA-892: `response.incomplete` is a terminal event too.
    #[test]
    fn consume_after_incomplete_drops_events() {
        let mut t = ResponsesTranslator::new();
        let first = t.consume(incomplete_event()).unwrap();
        assert!(matches!(first.last(), Some(ModelEvent::Finish { .. })));
        assert!(t.consume(text_delta_event()).unwrap().is_empty());
    }

    /// SMA-892: `response.failed` is terminal; a later delta gives nothing.
    #[test]
    fn consume_after_failed_drops_events() {
        let mut t = ResponsesTranslator::new();
        assert!(t.consume(failed_event()).is_err());
        assert!(t.consume(text_delta_event()).unwrap().is_empty());
    }

    /// SMA-892: an `error` event is terminal; a later delta gives nothing.
    #[test]
    fn consume_after_error_event_drops_events() {
        let mut t = ResponsesTranslator::new();
        assert!(t.on_error_event(&error_event()).is_some());
        assert!(t.consume(text_delta_event()).unwrap().is_empty());
    }

    /// SMA-892: after `Finish { ToolCalls }`, a late `error` gives no `Err`.
    #[test]
    fn consume_after_tool_call_completed_drops_error() {
        let mut t = ResponsesTranslator::new();
        t.consume(added_event("fc_1", "call_1", "search")).unwrap();
        t.consume(delta_event("fc_1", "{}")).unwrap();
        let evs = t
            .consume(completed_event(
                r#"[{"id":"fc_1","type":"function_call","status":"completed",
                     "arguments":"{}","call_id":"call_1","name":"search"}]"#,
            ))
            .unwrap();
        assert!(matches!(
            evs.last(),
            Some(ModelEvent::Finish {
                reason: FinishReason::ToolCalls
            })
        ));
        assert!(t.on_error_event(&error_event()).is_none());
    }

    /// The SMA-892 fixtures parse to the intended event variants.
    #[test]
    fn new_fixtures_parse_to_intended_variants() {
        for (fixture, expected) in [
            (
                include_str!("../../tests/fixtures/responses_failed_after_completed.txt"),
                [
                    "response.output_text.delta",
                    "response.completed",
                    "response.failed",
                ],
            ),
            (
                include_str!("../../tests/fixtures/responses_error_after_completed.txt"),
                ["response.output_text.delta", "response.completed", "error"],
            ),
            (
                include_str!("../../tests/fixtures/responses_delta_after_completed.txt"),
                [
                    "response.output_text.delta",
                    "response.completed",
                    "response.output_text.delta",
                ],
            ),
        ] {
            let types: Vec<String> = fixture
                .lines()
                .filter_map(|l| l.strip_prefix("data: "))
                .map(|l| {
                    // `invoke` reads an `error` event from the raw JSON and
                    // does not parse it.
                    let raw: Value = serde_json::from_str(l).expect("line must be JSON");
                    if raw["type"] == "error" {
                        "error".to_owned()
                    } else {
                        event_from_json(l).event_type().to_owned()
                    }
                })
                .collect();
            assert_eq!(types, expected);
        }
    }

    /// SMA-892: before the terminal event the gate gives the error once.
    #[test]
    fn gate_before_terminal_gives_error_once() {
        let mut t = ResponsesTranslator::new();
        let e = ModelError::Transport("x".into());
        assert!(matches!(
            t.gate_stream_error(e, "reqwest"),
            Some(ModelError::Transport(_))
        ));
        let e = ModelError::Transport("y".into());
        assert!(t.gate_stream_error(e, "reqwest").is_none());
    }

    /// SMA-892: after `response.completed` the gate drops the error.
    #[test]
    fn gate_after_completed_gives_none() {
        let mut t = ResponsesTranslator::new();
        t.consume(completed_event("[]")).unwrap();
        let e = ModelError::Transport("x".into());
        assert!(t.gate_stream_error(e, "reqwest").is_none());
    }

    /// SMA-892: after `response.incomplete` the gate drops the error.
    #[test]
    fn gate_after_incomplete_gives_none() {
        let mut t = ResponsesTranslator::new();
        t.consume(incomplete_event()).unwrap();
        let e = ModelError::Transport("x".into());
        assert!(t.gate_stream_error(e, "reqwest").is_none());
    }

    /// SMA-892: after `response.failed` the gate drops the error.
    #[test]
    fn gate_after_failed_gives_none() {
        let mut t = ResponsesTranslator::new();
        assert!(t.consume(failed_event()).is_err());
        let e = ModelError::Transport("x".into());
        assert!(t.gate_stream_error(e, "reqwest").is_none());
    }

    /// SMA-892: after an `error` event the gate drops the error.
    #[test]
    fn gate_after_error_event_gives_none() {
        let mut t = ResponsesTranslator::new();
        assert!(t.on_error_event(&error_event()).is_some());
        let e = ModelError::Transport("x".into());
        assert!(t.gate_stream_error(e, "reqwest").is_none());
    }

    /// SMA-892: a gated `Some` is terminal, so `consume` drops later events.
    #[test]
    fn gate_some_then_consume_drops_events() {
        let mut t = ResponsesTranslator::new();
        let e = ModelError::Transport("x".into());
        assert!(t.gate_stream_error(e, "reqwest").is_some());
        assert!(t.consume(text_delta_event()).unwrap().is_empty());
    }

    /// The unknown-type fixture line does not parse; the other lines do.
    #[test]
    fn unknown_fixture_third_line_does_not_parse() {
        let fixture = include_str!("../../tests/fixtures/responses_unknown_after_completed.txt");
        let lines: Vec<&str> = fixture
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .collect();
        assert_eq!(lines.len(), 4);
        for (i, l) in lines.iter().enumerate() {
            let parsed = serde_json::from_str::<ResponseStreamEvent>(l);
            assert_eq!(parsed.is_ok(), i != 2, "line {i}");
        }
    }

    /// SMA-901: each fixture line that carries an unread shape fails the
    /// plain async-openai parse. So the stream tests for these fixtures
    /// fail on code without the pre-pass.
    #[test]
    fn sma901_unknown_lines_do_not_parse_today() {
        for name in [
            include_str!("../../tests/fixtures/responses_unknown_item_in_completed.txt"),
            include_str!("../../tests/fixtures/responses_unknown_item_in_incomplete.txt"),
            include_str!("../../tests/fixtures/responses_unknown_item_in_failed.txt"),
            include_str!("../../tests/fixtures/responses_unknown_caller.txt"),
        ] {
            let unknown: Vec<&str> = name
                .lines()
                .filter_map(|l| l.strip_prefix("data: "))
                .filter(|l| l.contains("sma901_new"))
                .collect();
            assert!(!unknown.is_empty(), "fixture has no sma901_new line");
            for l in unknown {
                assert!(
                    serde_json::from_str::<ResponseStreamEvent>(l).is_err(),
                    "line parses: {l}"
                );
            }
        }
    }

    // ---- SMA-893: no payload text in logs or error texts ----------------

    use crate::backend::test_support::{assert_canary, assert_no_sentinel, run_sse};
    use crate::test_tracing;
    use wiremock::MockServer;

    const CREATED: &str = "data: {\"type\":\"response.in_progress\",\"sequence_number\":0,\"response\":{\"id\":\"resp_01\",\"object\":\"response\",\"created_at\":1,\"model\":\"gpt-5\",\"output\":[],\"status\":\"in_progress\"}}\n\n";
    const GOOD_DELTA: &str = "data: {\"type\":\"response.output_text.delta\",\"sequence_number\":1,\"item_id\":\"msg_01\",\"output_index\":0,\"content_index\":0,\"delta\":\"Hello\"}\n\n";
    const COMPLETED: &str = "data: {\"type\":\"response.completed\",\"sequence_number\":2,\"response\":{\"id\":\"resp_05\",\"object\":\"response\",\"created_at\":1,\"model\":\"gpt-5\",\"output\":[],\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":50,\"input_tokens_details\":{\"cached_tokens\":0},\"output_tokens_details\":{\"reasoning_tokens\":0},\"total_tokens\":60}}}\n\n";

    fn unknown_event(sentinel: &str) -> String {
        format!("data: {{\"type\":\"response.sma893_unknown\",\"x\":\"{sentinel}\"}}\n\n")
    }

    fn bad_delta(sentinel: &str) -> String {
        format!(
            "data: {{\"type\":\"response.output_text.delta\",\"sequence_number\":3,\"item_id\":\"{sentinel}\",\"output_index\":0,\"content_index\":0,\"delta\":7}}\n\n"
        )
    }

    async fn run_responses(body: &str) -> Vec<Result<ModelEvent, ModelError>> {
        let server = MockServer::start().await;
        let model = OpenAiModel::responses("gpt-5")
            .api_key("sk-test")
            .base_url(server.uri())
            .build()
            .unwrap();
        run_sse(model, &server, "/responses", body).await
    }

    fn last_err_text(items: &[Result<ModelEvent, ModelError>]) -> String {
        match items.last() {
            Some(Err(e)) => e.to_string(),
            other => panic!("expected a final Err, got {other:?}"),
        }
    }

    fn assert_dropped_after_terminal(items: &[Result<ModelEvent, ModelError>]) {
        assert!(
            matches!(items.last(), Some(Ok(ModelEvent::Finish { .. }))),
            "{items:?}"
        );
        assert!(items.iter().all(|i| i.is_ok()), "{items:?}");
    }

    #[tokio::test]
    async fn unknown_type_then_end_gives_end_of_stream_err_without_payload() {
        test_tracing::start();
        assert_canary().await;
        let body = format!("{CREATED}{}", unknown_event("SMA893_SENTINEL_r6"));
        let items = run_responses(&body).await;
        assert_no_sentinel(&items, "SMA893_SENTINEL_r6");
        let text = last_err_text(&items);
        assert_eq!(
            text, "openai responses stream ended before a terminal event",
            "{text}"
        );
        assert_eq!(drop_warns().len(), 1);
    }

    #[tokio::test]
    async fn unknown_type_before_completed_is_dropped_through_invoke() {
        test_tracing::start();
        assert_canary().await;
        let body = format!(
            "{GOOD_DELTA}{}{COMPLETED}",
            unknown_event("SMA896_SENTINEL_r1")
        );
        let items = run_responses(&body).await;
        assert_no_sentinel(&items, "SMA896_SENTINEL_r1");
        assert!(items.iter().all(|i| i.is_ok()), "{items:?}");
        assert!(
            matches!(
                items.as_slice(),
                [
                    Ok(ModelEvent::TokenDelta { .. }),
                    Ok(ModelEvent::Usage { .. }),
                    Ok(ModelEvent::Finish { .. })
                ]
            ),
            "{items:?}"
        );
        assert_eq!(drop_warns().len(), 1);
    }

    #[tokio::test]
    async fn bad_delta_before_terminal_gives_err_without_payload() {
        test_tracing::start();
        assert_canary().await;
        let body = format!("{CREATED}{}", bad_delta("SMA893_SENTINEL_r7"));
        let items = run_responses(&body).await;
        assert_no_sentinel(&items, "SMA893_SENTINEL_r7");
        let text = last_err_text(&items);
        assert!(text.contains("bad shape at `delta`"), "{text}");
    }

    #[tokio::test]
    async fn bad_delta_after_terminal_is_dropped() {
        test_tracing::start();
        assert_canary().await;
        let body = format!("{GOOD_DELTA}{COMPLETED}{}", bad_delta("SMA893_SENTINEL_r8"));
        let items = run_responses(&body).await;
        assert_no_sentinel(&items, "SMA893_SENTINEL_r8");
        assert_dropped_after_terminal(&items);
    }

    #[tokio::test]
    async fn unknown_type_after_terminal_is_dropped() {
        test_tracing::start();
        assert_canary().await;
        let body = format!(
            "{GOOD_DELTA}{COMPLETED}{}",
            unknown_event("SMA893_SENTINEL_r9")
        );
        let items = run_responses(&body).await;
        assert_no_sentinel(&items, "SMA893_SENTINEL_r9");
        assert_dropped_after_terminal(&items);
    }

    #[tokio::test]
    async fn lone_surrogate_after_terminal_is_dropped() {
        test_tracing::start();
        assert_canary().await;
        let body = format!(
            "{GOOD_DELTA}{COMPLETED}data: {{\"type\":\"response.output_text.delta\",\"sequence_number\":3,\"item_id\":\"msg_01\",\"output_index\":0,\"content_index\":0,\"delta\":\"SMA893_SENTINEL_r10 \\ud83d\"}}\n\n"
        );
        let items = run_responses(&body).await;
        assert_no_sentinel(&items, "SMA893_SENTINEL_r10");
        assert_dropped_after_terminal(&items);
    }

    // ---- SMA-901: unread output items -----------------------------------

    const UNKNOWN_ITEM_WARN: &str = "removed output items of an unknown type";

    fn unknown_item_warns() -> Vec<String> {
        test_tracing::captured()
            .into_iter()
            .filter(|(target, f)| {
                target == "paigasus::openai::responses" && f.contains(UNKNOWN_ITEM_WARN)
            })
            .map(|(_, f)| f)
            .collect()
    }

    fn added_unknown(sentinel: &str, t: &str) -> String {
        format!(
            "data: {{\"type\":\"response.output_item.added\",\"sequence_number\":3,\"output_index\":0,\"item\":{{\"type\":\"{t}\",\"id\":\"x\",\"secret\":\"{sentinel}\"}}}}\n\n"
        )
    }

    fn done_unknown(sentinel: &str, t: &str) -> String {
        format!(
            "data: {{\"type\":\"response.output_item.done\",\"sequence_number\":4,\"output_index\":0,\"item\":{{\"type\":\"{t}\",\"id\":\"x\",\"secret\":\"{sentinel}\"}}}}\n\n"
        )
    }

    fn completed_with_unknown(sentinel: &str, t: &str) -> String {
        COMPLETED.replace(
            "\"output\":[]",
            &format!("\"output\":[{{\"type\":\"{t}\",\"secret\":\"{sentinel}\"}}]"),
        )
    }

    #[tokio::test]
    async fn unknown_item_then_eof_gives_no_err() {
        test_tracing::start();
        let body = format!("{GOOD_DELTA}{}", added_unknown("S1", "sma901_new"));
        let items = run_responses(&body).await;
        assert!(items.iter().all(|i| i.is_ok()), "{items:?}");
        assert!(
            matches!(items.as_slice(), [Ok(ModelEvent::TokenDelta { .. })]),
            "{items:?}"
        );
        assert!(drop_warns().is_empty());
    }

    #[tokio::test]
    async fn unknown_items_do_not_count_as_drops() {
        test_tracing::start();
        let body = format!(
            "{GOOD_DELTA}{}{}",
            added_unknown("S1", "sma901_new"),
            completed_with_unknown("S2", "sma901_new")
        );
        let items = run_responses(&body).await;
        assert!(items.iter().all(|i| i.is_ok()), "{items:?}");
        assert!(
            matches!(items.last(), Some(Ok(ModelEvent::Finish { .. }))),
            "{items:?}"
        );
        assert!(drop_warns().is_empty());
    }

    /// SMA-901: many new type names do not make the seen set grow without
    /// limit. It stops when the unknown list is full.
    #[test]
    fn seen_items_stop_growing_when_unknown_list_is_full() {
        let mut t = ResponsesTranslator::new();
        let types: Vec<SafeType> = (0..20)
            .map(|i| SafeType::new(&format!("sma901_new_{i}")))
            .collect();
        t.note_removed_items(&types);
        t.note_removed_items(&[SafeType::new("sma901_new_late")]);
        assert_eq!(t.unknown_items.len(), MAX_DROPPED_NAMES);
        assert_eq!(t.seen_items.len(), MAX_DROPPED_NAMES);
        assert!(!t.seen_items.contains("sma901_new_late"));
    }

    #[tokio::test]
    async fn unknown_item_warn_names_type_once() {
        test_tracing::start();
        let body = format!(
            "{GOOD_DELTA}{}{}{}",
            added_unknown("S1", "sma901_new"),
            done_unknown("S2", "sma901_new"),
            completed_with_unknown("S3", "sma901_new")
        );
        let items = run_responses(&body).await;
        assert!(items.iter().all(|i| i.is_ok()), "{items:?}");
        let w = unknown_item_warns();
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(w[0].matches("sma901_new").count(), 1, "{w:?}");
    }

    #[tokio::test]
    async fn known_unread_item_gives_no_warn() {
        test_tracing::start();
        let body = format!("{GOOD_DELTA}{}", completed_with_unknown("S1", "message"));
        let items = run_responses(&body).await;
        assert!(items.iter().all(|i| i.is_ok()), "{items:?}");
        assert!(unknown_item_warns().is_empty());
    }

    #[tokio::test]
    async fn unsafe_item_type_shows_invalid() {
        test_tracing::start();
        let body = format!("{GOOD_DELTA}{}", completed_with_unknown("S1", "Bad-Type"));
        let items = run_responses(&body).await;
        assert!(items.iter().all(|i| i.is_ok()), "{items:?}");
        let w = unknown_item_warns();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("invalid"), "{w:?}");
        assert!(!w[0].contains("Bad-Type"), "{w:?}");
    }

    #[tokio::test]
    async fn unknown_item_after_terminal_gives_nothing() {
        test_tracing::start();
        let body = format!(
            "{GOOD_DELTA}{COMPLETED}{}",
            added_unknown("S1", "sma901_new")
        );
        let items = run_responses(&body).await;
        assert_dropped_after_terminal(&items);
        assert!(drop_warns().is_empty());
        assert!(unknown_item_warns().is_empty());
    }

    #[tokio::test]
    async fn removed_items_leak_no_payload() {
        test_tracing::start();
        assert_canary().await;
        let body = format!(
            "{GOOD_DELTA}{}{}",
            added_unknown("SMA901_SENTINEL_a", "sma901_new"),
            completed_with_unknown("SMA901_SENTINEL_b", "sma901_new")
        );
        let items = run_responses(&body).await;
        assert_no_sentinel(&items, "SMA901_SENTINEL_a");
        assert_no_sentinel(&items, "SMA901_SENTINEL_b");
    }

    #[tokio::test]
    async fn failed_with_unknown_item_still_parses_and_maps_by_type() {
        test_tracing::start();
        let failed = "data: {\"type\":\"response.failed\",\"sequence_number\":2,\"response\":{\"id\":\"resp_05\",\"object\":\"response\",\"created_at\":1,\"model\":\"gpt-5\",\"output\":[{\"type\":\"sma901_new\"}],\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"upstream model unavailable\"}}}\n\n";
        let body = format!("{GOOD_DELTA}{failed}");
        let items = run_responses(&body).await;
        // SMA-902: code server_error now maps to Unavailable.
        assert!(
            matches!(items.last(), Some(Err(ModelError::Unavailable))),
            "{items:?}"
        );
    }

    // SMA-902: the bodies below are HAND-AUTHORED after the async-openai 0.43
    // `ResponseErrorEvent` and `ResponseError` types, not captured from the wire.
    fn sse_error(code: &str, message: &str) -> String {
        format!(
            "data: {{\"type\":\"error\",\"sequence_number\":1,\"code\":{code},\"message\":\"{message}\",\"param\":null}}\n\n"
        )
    }

    fn sse_failed(error: &str) -> String {
        format!(
            "data: {{\"type\":\"response.failed\",\"sequence_number\":2,\"response\":{{\"id\":\"resp_06\",\"object\":\"response\",\"created_at\":1,\"model\":\"gpt-5\",\"output\":[],\"status\":\"failed\"{error}}}}}\n\n"
        )
    }

    #[tokio::test]
    async fn error_event_rate_limit() {
        let items = run_responses(&sse_error("\"rate_limit_exceeded\"", "m")).await;
        assert!(
            matches!(
                items.last(),
                Some(Err(ModelError::RateLimited {
                    retry_after_ms: None
                }))
            ),
            "{items:?}"
        );
    }

    #[tokio::test]
    async fn error_event_without_code_is_other() {
        let items = run_responses(&sse_error("null", "m")).await;
        assert!(
            matches!(items.last(), Some(Err(ModelError::Other(_)))),
            "{items:?}"
        );
        assert_eq!(last_err_text(&items), "openai stream error: m");
    }

    #[tokio::test]
    async fn failed_unknown_code_is_other_without_code() {
        let body = sse_failed(r#","error":{"code":"invalid_prompt","message":"m"}"#);
        let items = run_responses(&body).await;
        assert!(
            matches!(items.last(), Some(Err(ModelError::Other(_)))),
            "{items:?}"
        );
        let text = last_err_text(&items);
        assert!(text.starts_with("openai stream error:"), "{text}");
        assert!(!text.contains("invalid_prompt"), "{text}");
    }

    #[tokio::test]
    async fn failed_with_type_api_error_is_unavailable() {
        let body =
            sse_failed(r#","error":{"code":"upstream-error","type":"api_error","message":"m"}"#);
        let items = run_responses(&body).await;
        assert!(
            matches!(items.last(), Some(Err(ModelError::Unavailable))),
            "{items:?}"
        );
    }

    #[tokio::test]
    async fn failed_without_error_object() {
        let items = run_responses(&sse_failed("")).await;
        assert!(
            matches!(items.last(), Some(Err(ModelError::Other(_)))),
            "{items:?}"
        );
        assert_eq!(
            last_err_text(&items),
            "response.failed with no error details"
        );
    }

    /// The bytes of `RESPONSES_TERMINAL_SSE_ERROR` of the Paigasus gateway.
    /// The frame has no `sequence_number` (SMA-983).
    const GATEWAY_ERROR_FRAME: &str = "\n\nevent: error\ndata: {\"type\":\"error\",\"code\":\"upstream-error\",\"message\":\"upstream stream error\",\"param\":null}\n\n";

    #[tokio::test]
    async fn the_gateway_error_frame_is_unavailable() {
        test_tracing::start();
        let body = format!("{GOOD_DELTA}{GATEWAY_ERROR_FRAME}");
        let items = run_responses(&body).await;
        assert!(
            matches!(items.last(), Some(Err(ModelError::Unavailable))),
            "{items:?}"
        );
        assert_eq!(items.len(), 2, "{items:?}");
        let warns = test_tracing::captured();
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert!(warns[0].1.contains("api_error"), "{warns:?}");
        assert!(warns[0].1.contains("unavailable"), "{warns:?}");
        crate::backend::test_support::assert_no_sentinel_in_logs("upstream stream error");
    }

    #[tokio::test]
    async fn an_error_event_reads_an_integer_code() {
        let items = run_responses("data: {\"type\":\"error\",\"code\":503}\n\n").await;
        assert!(
            matches!(items.last(), Some(Err(ModelError::Unavailable))),
            "{items:?}"
        );
    }

    #[tokio::test]
    async fn an_error_key_that_is_not_an_object_reads_the_event() {
        let body = "data: {\"type\":\"error\",\"code\":503,\"error\":null}\n\n";
        let items = run_responses(body).await;
        assert!(
            matches!(items.last(), Some(Err(ModelError::Unavailable))),
            "{items:?}"
        );
    }

    /// An `error` event with every field of the typed event keeps the variant
    /// that the typed parse gave before SMA-983.
    #[tokio::test]
    async fn a_full_error_event_keeps_its_variant() {
        type Check = fn(&ModelError) -> bool;
        let table: [(&str, Check); 3] = [
            ("context_length_exceeded", |e| {
                matches!(e, ModelError::ContextLengthExceeded)
            }),
            (
                "insufficient_quota",
                |e| matches!(e, ModelError::QuotaExceeded { message } if message == "m"),
            ),
            ("server_error", |e| matches!(e, ModelError::Unavailable)),
        ];
        for (code, check) in table {
            let items = run_responses(&sse_error(&format!("\"{code}\""), "m")).await;
            assert!(
                matches!(items.as_slice(), [Err(e)] if check(e)),
                "{code}: {items:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_error_event_reads_a_nested_error_object() {
        let body = "data: {\"type\":\"error\",\"error\":{\"type\":\"server_error\",\"message\":\"m\"}}\n\n";
        let items = run_responses(body).await;
        assert!(
            matches!(items.last(), Some(Err(ModelError::Unavailable))),
            "{items:?}"
        );
    }

    #[tokio::test]
    async fn an_error_event_after_the_terminal_event_is_dropped() {
        let body = format!("{GOOD_DELTA}{COMPLETED}{GATEWAY_ERROR_FRAME}");
        let items = run_responses(&body).await;
        assert_dropped_after_terminal(&items);
    }

    /// A terminal event of type `response.{status}`. `extra` is more keys of
    /// its `response` object. The response model is not the configured model.
    fn terminal_with(status: &str, extra: &str) -> String {
        format!(
            "data: {{\"type\":\"response.{status}\",\"sequence_number\":2,\"response\":{{\"id\":\"resp_07\",\"object\":\"response\",\"created_at\":1,\"model\":\"vendor-model\",\"output\":[],\"status\":\"{status}\"{extra}}}}}\n\n"
        )
    }

    fn removed_input_lines() -> Vec<(String, String)> {
        test_tracing::captured_with_debug()
            .into_iter()
            .filter(|(_, f)| f.contains("removed_items="))
            .collect()
    }

    const TWO_REMOVED: &str = r#","input_transformations":[{"type":"x","reason":"SENTINEL"},{}]"#;

    #[tokio::test]
    async fn removed_input_items_are_logged_once() {
        for status in ["completed", "incomplete"] {
            test_tracing::start();
            // The second terminal event comes after the end. It logs nothing.
            let event = terminal_with(status, TWO_REMOVED);
            let items = run_responses(&format!("{event}{event}")).await;
            assert!(items.iter().all(|i| i.is_ok()), "{items:?}");
            let lines = removed_input_lines();
            assert_eq!(lines.len(), 1, "{status}: {lines:?}");
            assert_eq!(test_tracing::captured_info(), lines, "{status}");
            let (target, fields) = &lines[0];
            assert_eq!(target, "paigasus::openai::responses");
            assert!(fields.contains("removed_items=2;"), "{fields}");
            assert!(fields.contains("model=\"gpt-5\";"), "{fields}");
            assert_no_sentinel(&items, "SENTINEL");
        }
    }

    #[tokio::test]
    async fn no_removed_input_items_give_no_log_line() {
        let bodies = [
            terminal_with("completed", ""),
            terminal_with("completed", r#","input_transformations":[]"#),
            terminal_with("completed", r#","input_transformations":null"#),
            terminal_with("completed", r#","input_transformations":{"a":1}"#),
            terminal_with("failed", TWO_REMOVED),
        ];
        for body in bodies {
            test_tracing::start();
            let items = run_responses(&body).await;
            assert!(!items.is_empty(), "{body}");
            let lines = removed_input_lines();
            assert!(lines.is_empty(), "{body}: {lines:?}");
        }
    }

    #[tokio::test]
    async fn error_event_message_and_code_not_logged() {
        test_tracing::start();
        assert_canary().await;
        let body = sse_error("\"sma902_resp_code\"", "SMA902_SENTINEL_RESP");
        let _items = run_responses(&body).await;
        crate::backend::test_support::assert_no_sentinel_in_logs("SMA902_SENTINEL_RESP");
        crate::backend::test_support::assert_not_in_paigasus_logs("sma902_resp_code");
    }

    // HAND-AUTHORED after the async-openai 0.43 `ResponseError` type.
    #[tokio::test]
    async fn failed_event_message_and_code_not_logged() {
        test_tracing::start();
        assert_canary().await;
        let body = sse_failed(
            ",\"error\":{\"code\":\"sma902_failed_code\",\"message\":\"SMA902_SENTINEL_FAILED\"}",
        );
        let _items = run_responses(&body).await;
        crate::backend::test_support::assert_no_sentinel_in_logs("SMA902_SENTINEL_FAILED");
        crate::backend::test_support::assert_not_in_paigasus_logs("sma902_failed_code");
        assert!(
            test_tracing::captured_with_debug()
                .iter()
                .any(|(t, f)| t == "paigasus::openai::responses" && f.contains("api_error")),
            "no api_error log line: {:?}",
            test_tracing::captured_with_debug()
        );
    }

    /// SMA-980: the retry after a refused reasoning item logs one WARN line.
    /// The vendor text of the first answer is in no log line and no error.
    #[tokio::test]
    async fn a_refused_reasoning_item_does_not_leak() {
        test_tracing::start();
        assert_canary().await;
        let server = MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(400).set_body_raw(
                br#"{"error":{"message":"SMA980_SENTINEL","type":"invalid_request_error","code":"invalid_encrypted_content"}}"#
                    .to_vec(),
                "application/json",
            ))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let model = OpenAiModel::responses("gpt-5")
            .api_key("sk-test")
            .base_url(server.uri())
            .build()
            .unwrap();
        // The canary lines are not part of the count.
        test_tracing::start();
        let items: Vec<_> = model
            .invoke(replay_request(replay_data(true)), CancellationToken::new())
            .await
            .unwrap()
            .collect()
            .await;

        assert!(
            matches!(items.as_slice(), [Err(ModelError::Unavailable)]),
            "{items:?}"
        );
        assert_no_sentinel(&items, "SMA980_SENTINEL");
        crate::backend::test_support::assert_not_in_paigasus_logs("invalid_encrypted_content");
        let warns = test_tracing::captured();
        assert_eq!(warns.len(), 1, "{warns:?}");
        let (target, fields) = &warns[0];
        assert_eq!(target, "paigasus::openai::responses");
        assert!(fields.contains("model=gpt-5;"), "{fields}");
        assert!(fields.contains("status=400;"), "{fields}");
    }

    /// A tool that accepts all arguments.
    struct NoopTool {
        schema: Value,
    }

    #[async_trait::async_trait]
    impl paigasus_helikon_core::Tool<()> for NoopTool {
        fn name(&self) -> &str {
            "noop"
        }
        fn description(&self) -> &str {
            "Do nothing"
        }
        fn schema(&self) -> &Value {
            &self.schema
        }
        async fn invoke(
            &self,
            _ctx: &paigasus_helikon_core::ToolContext<()>,
            _args: Value,
        ) -> Result<paigasus_helikon_core::ToolOutput, paigasus_helikon_core::ToolError> {
            Ok(paigasus_helikon_core::ToolOutput::new(serde_json::json!(
                "done"
            )))
        }
    }

    /// A stream of one reasoning item with `encrypted_content` and one call.
    fn reasoning_call_sse(call_id: &str, encrypted: &str) -> String {
        let items = [
            serde_json::json!({"type":"reasoning","id":format!("rs_{call_id}"),"summary":[],
                "encrypted_content":encrypted}),
            serde_json::json!({"type":"function_call","id":format!("fc_{call_id}"),"call_id":call_id,
                "name":"noop","arguments":"{}","status":"completed"}),
        ];
        let mut body: String = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let event = serde_json::json!({"type":"response.output_item.done",
                    "sequence_number":index,"output_index":index,"item":item});
                format!("data: {event}\n\n")
            })
            .collect();
        body.push_str(COMPLETED);
        body
    }

    /// SMA-980: a full tool loop sends the encrypted content back, and no log
    /// line holds it.
    #[tokio::test]
    async fn the_encrypted_content_is_in_no_log_line() {
        use paigasus_helikon_core::Runner as _;
        const MARKER: &str = "SMA980_ENCRYPTED_MARKER";

        test_tracing::start();
        assert_canary().await;
        let server = MockServer::start().await;
        for body in [
            reasoning_call_sse("c1", MARKER),
            reasoning_call_sse("c2", MARKER),
            format!("{GOOD_DELTA}{COMPLETED}"),
        ] {
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(
                    wiremock::ResponseTemplate::new(200)
                        .set_body_raw(body.into_bytes(), "text/event-stream"),
                )
                .up_to_n_times(1)
                .expect(1)
                .mount(&server)
                .await;
        }
        let model = OpenAiModel::responses("gpt-5")
            .api_key("sk-test")
            .base_url(server.uri())
            .store(false)
            .build()
            .unwrap();
        let agent = paigasus_helikon_core::LlmAgent::builder::<()>()
            .name("noop")
            .model(model)
            .instructions("Use the tool.")
            .tool(NoopTool {
                schema: serde_json::json!({"type":"object","properties":{}}),
            })
            .build();

        let result = paigasus_helikon_runtime_tokio::TokioRunner
            .run(
                &agent,
                paigasus_helikon_core::RunContext::ephemeral(()),
                paigasus_helikon_core::AgentInput::from_user_text("hi"),
                paigasus_helikon_core::RunConfig::default(),
            )
            .await
            .expect("the run ends");
        assert_eq!(result.final_output, "Hello");

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 3);
        let second: Value = requests[1].body_json().unwrap();
        assert!(second.to_string().contains(MARKER), "{second:#}");
        crate::backend::test_support::assert_no_sentinel_in_logs(MARKER);
    }

    #[test]
    fn refused_reasoning_needs_the_status_and_a_reasoning_item() {
        let model = OpenAiModel::responses("gpt-5")
            .api_key("sk-test")
            .build()
            .unwrap();
        let body = |request: &ModelRequest| build_request(&model, request, true).unwrap();
        let encrypted = body(&replay_request(replay_data(true)));
        let bare = body(&replay_request(replay_data(false)));
        // The encrypted item first, the bare item second.
        let mut data = replay_data(true);
        data["items"].as_array_mut().unwrap().insert(
            1,
            serde_json::json!({"type":"reasoning","item":{"id":"rs_2","summary":[]}}),
        );
        let mixed = body(&replay_request(data));
        assert_eq!(
            input_types(&mixed)[..2],
            ["reasoning", "reasoning"],
            "control: the mixed body has both items"
        );
        let none = body(&ModelRequest::new());
        let code = Some("invalid_encrypted_content");
        let other = Some("invalid_prompt");
        let table = [
            (Some(400), code, &encrypted, true),
            (Some(400), code, &bare, true),
            (Some(400), code, &none, false),
            (Some(400), other, &encrypted, false),
            (Some(400), None, &encrypted, false),
            (Some(400), other, &bare, true),
            (Some(400), None, &bare, true),
            (Some(400), other, &mixed, true),
            (Some(400), other, &none, false),
            (Some(404), None, &bare, true),
            (Some(404), other, &bare, true),
            (Some(404), None, &mixed, true),
            (Some(404), None, &encrypted, false),
            (Some(404), None, &none, false),
            (Some(422), None, &bare, true),
            (Some(422), code, &bare, true),
            (Some(422), None, &mixed, true),
            (Some(422), code, &encrypted, false),
            (Some(422), None, &none, false),
            (Some(401), code, &bare, false),
            (Some(429), code, &bare, false),
            (Some(503), code, &bare, false),
            (None, code, &bare, false),
        ];
        for (row, (status, code, body, expected)) in table.into_iter().enumerate() {
            let error = PostError {
                error: ModelError::Unavailable,
                status: status.map(|s| reqwest::StatusCode::from_u16(s).unwrap()),
                code: code.map(str::to_owned),
            };
            assert_eq!(refused_reasoning(&error, body), expected, "row {row}");
        }
    }

    #[test]
    fn build_request_sets_stream_true() {
        let model = OpenAiModel::responses("gpt-5")
            .api_key("sk-test")
            .build()
            .unwrap();
        let body = build_request(&model, &ModelRequest::new(), true).unwrap();
        assert_eq!(body.stream, Some(true));
    }

    /// Build the request for `messages` and return the `input` array as JSON.
    fn request_input(messages: Vec<paigasus_helikon_core::Item>) -> serde_json::Value {
        let model = OpenAiModel::responses("gpt-5")
            .api_key("sk-test")
            .build()
            .unwrap();
        let mut req = ModelRequest::new();
        req.messages = messages;
        let body = build_request(&model, &req, true).unwrap();
        serde_json::to_value(body).unwrap()["input"].clone()
    }

    fn msg_text(t: &str) -> paigasus_helikon_core::ContentPart {
        paigasus_helikon_core::ContentPart::Text { text: t.to_owned() }
    }

    fn user_msg(t: &str) -> paigasus_helikon_core::Item {
        paigasus_helikon_core::Item::UserMessage {
            content: vec![msg_text(t)],
        }
    }

    fn assistant_with_tool_use() -> paigasus_helikon_core::Item {
        paigasus_helikon_core::Item::AssistantMessage {
            content: vec![
                msg_text("I check the balance."),
                paigasus_helikon_core::ContentPart::ToolUse {
                    call_id: "c1".to_owned(),
                    name: "get_balance".to_owned(),
                    args: serde_json::json!({}),
                },
            ],
            agent: None,
        }
    }

    fn balance_result() -> paigasus_helikon_core::Item {
        paigasus_helikon_core::Item::ToolResult {
            call_id: "c1".to_owned(),
            content: vec![msg_text("1234.56 USD")],
        }
    }

    /// SMA-968: `async-openai` rejects `output_text` parts in a message without
    /// `id` and `status`. The request must accept an assistant text between user
    /// messages.
    #[test]
    fn build_request_accepts_assistant_text_between_user_messages() {
        let input = request_input(vec![
            user_msg("What is my balance?"),
            paigasus_helikon_core::Item::AssistantMessage {
                content: vec![msg_text("Your balance is 1234.56 USD.")],
                agent: None,
            },
            user_msg("And in EUR?"),
        ]);
        assert_eq!(
            input,
            serde_json::json!([
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "What is my balance?"}]},
                {"type": "message", "role": "assistant", "content": "Your balance is 1234.56 USD."},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "And in EUR?"}]},
            ])
        );
    }

    #[test]
    fn build_request_accepts_assistant_text_with_nested_tool_use() {
        let input = request_input(vec![assistant_with_tool_use(), balance_result()]);
        assert_eq!(
            input,
            serde_json::json!([
                {"type": "message", "role": "assistant", "content": "I check the balance."},
                {"type": "function_call", "call_id": "c1", "name": "get_balance", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "1234.56 USD"},
            ])
        );
    }

    #[test]
    fn build_request_accepts_assistant_text_then_tool_call_item() {
        let nested = request_input(vec![assistant_with_tool_use(), balance_result()]);
        let separate = request_input(vec![
            paigasus_helikon_core::Item::AssistantMessage {
                content: vec![msg_text("I check the balance.")],
                agent: None,
            },
            paigasus_helikon_core::Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "get_balance".to_owned(),
                args: serde_json::json!({}),
            },
            balance_result(),
        ]);
        assert_eq!(separate, nested);
    }

    #[test]
    fn build_request_accepts_every_item_form() {
        let input = request_input(vec![
            paigasus_helikon_core::Item::System {
                content: vec![msg_text("You are a budget helper.")],
            },
            paigasus_helikon_core::Item::UserMessage {
                content: vec![
                    msg_text("Check this receipt."),
                    paigasus_helikon_core::ContentPart::Image {
                        source: paigasus_helikon_core::MediaSource::Url {
                            url: "https://example.com/receipt.png".to_owned(),
                        },
                    },
                ],
            },
            paigasus_helikon_core::Item::AssistantMessage {
                content: vec![msg_text("I check the balance.")],
                agent: None,
            },
            paigasus_helikon_core::Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "get_balance".to_owned(),
                args: serde_json::json!({}),
            },
            balance_result(),
            user_msg("Thanks."),
        ]);
        assert_eq!(
            input,
            serde_json::json!([
                {"type": "message", "role": "system", "content": [{"type": "input_text", "text": "You are a budget helper."}]},
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "Check this receipt."},
                    {"type": "input_image", "image_url": "https://example.com/receipt.png", "detail": "auto"},
                ]},
                {"type": "message", "role": "assistant", "content": "I check the balance."},
                {"type": "function_call", "call_id": "c1", "name": "get_balance", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "1234.56 USD"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Thanks."}]},
            ])
        );
    }

    #[test]
    fn build_request_accepts_an_empty_assistant_text() {
        let input = request_input(vec![
            user_msg("Hello."),
            paigasus_helikon_core::Item::AssistantMessage {
                content: vec![msg_text("")],
                agent: None,
            },
            user_msg("Are you there?"),
        ]);
        assert_eq!(
            input,
            serde_json::json!([
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Hello."}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Are you there?"}]},
            ])
        );
    }

    // ---- SMA-980: replay ------------------------------------------------

    /// One assistant turn with a layout of `entries`, and the call `c1`.
    fn replay_request(data: serde_json::Value) -> ModelRequest {
        let mut req = ModelRequest::new();
        req.messages = vec![
            paigasus_helikon_core::Item::AssistantMessage {
                content: vec![
                    msg_text("I check the balance."),
                    paigasus_helikon_core::ContentPart::ProviderData {
                        provider: crate::translate::layout::PROVIDER_DATA_KEY.to_owned(),
                        call_id: None,
                        data,
                    },
                ],
                agent: None,
            },
            paigasus_helikon_core::Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "get_balance".to_owned(),
                args: serde_json::json!({}),
            },
            balance_result(),
        ];
        req
    }

    fn replay_data(encrypted: bool) -> serde_json::Value {
        let mut data = serde_json::json!({
            "v": 1,
            "origin": {"provider": "openai", "model": "gpt-5"},
            "items": [
                {"type":"reasoning","item":{"id":"rs_1","summary":[],"encrypted_content":"enc"}},
                {"type":"message","id":"msg_1","phase":"commentary","chars":20},
                {"type":"call","id":"fc_1","call_id":"c1","arguments":"{ }"}
            ]
        });
        if !encrypted {
            data["items"][0]["item"]
                .as_object_mut()
                .unwrap()
                .remove("encrypted_content");
        }
        data
    }

    /// The `type` of each item of the `input` array.
    fn input_types(body: &CreateResponse) -> Vec<String> {
        serde_json::to_value(body).unwrap()["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["type"].as_str().unwrap().to_owned())
            .collect()
    }

    fn replay_types(
        builder: crate::OpenAiModelBuilder,
        req: &ModelRequest,
        reasoning: bool,
    ) -> Vec<String> {
        let model = builder.api_key("sk-test").build().unwrap();
        input_types(&build_request(&model, req, reasoning).unwrap())
    }

    /// `build_request` gives the model name, the provider name, `store`, the
    /// `reasoning` flag and `previous_response_id` to the replay.
    #[test]
    fn build_request_replays_the_reasoning() {
        const WITH: [&str; 4] = [
            "reasoning",
            "message",
            "function_call",
            "function_call_output",
        ];
        const WITHOUT: [&str; 3] = ["message", "function_call", "function_call_output"];
        let gpt_5 = || OpenAiModel::responses("gpt-5");
        let req = replay_request(replay_data(true));
        let bare = replay_request(replay_data(false));

        assert_eq!(replay_types(gpt_5(), &req, true), WITH);
        assert_eq!(replay_types(gpt_5().store(false), &req, true), WITH);
        assert_eq!(replay_types(gpt_5(), &req, false), WITHOUT);
        assert_eq!(
            replay_types(OpenAiModel::responses("gpt-6"), &req, true),
            WITHOUT
        );
        assert_eq!(
            replay_types(gpt_5().provider_name("openai_compatible"), &req, true),
            WITHOUT
        );
        assert_eq!(replay_types(gpt_5(), &bare, true), WITH);
        assert_eq!(replay_types(gpt_5().store(true), &bare, true), WITH);
        assert_eq!(replay_types(gpt_5().store(false), &bare, true), WITHOUT);

        // The vendor has the items. The request has the form of today.
        let mut req = req;
        req.model_settings.previous_response_id = Some("resp_1".to_owned());
        let model = gpt_5().api_key("sk-test").build().unwrap();
        let body = build_request(&model, &req, true).unwrap();
        assert_eq!(input_types(&body), WITHOUT);
        let input = serde_json::to_value(&body).unwrap()["input"].clone();
        assert_eq!(input[0].get("phase"), None, "{input}");
        assert_eq!(input[1]["arguments"], "{}");
    }

    #[test]
    fn an_unusable_layout_never_fails_the_request() {
        use serde_json::json;

        let model = OpenAiModel::responses("gpt-5")
            .api_key("sk-test")
            .store(false)
            .build()
            .unwrap();
        let check = |data: serde_json::Value| {
            let got = build_request(&model, &replay_request(data.clone()), true);
            assert!(got.is_ok(), "{data}: {:?}", got.err());
            let input = serde_json::to_value(got.unwrap()).unwrap()["input"].clone();
            let items = input.as_array().unwrap();
            let text: String = items
                .iter()
                .filter(|item| item["role"] == "assistant")
                .map(|item| item["content"].as_str().unwrap())
                .collect();
            assert_eq!(text, "I check the balance.", "{data}: {input}");
            for kind in ["function_call", "function_call_output"] {
                let ids: Vec<&Value> = items
                    .iter()
                    .filter(|item| item["type"] == kind)
                    .map(|item| &item["call_id"])
                    .collect();
                assert_eq!(ids, ["c1"], "{kind} {data}: {input}");
            }
        };
        let values = [
            json!(null),
            json!(true),
            json!(7),
            json!(-1),
            json!(1.5),
            json!(u64::MAX),
            json!("x"),
            json!([]),
            json!([7]),
            json!({}),
            json!({"type": "x"}),
        ];
        let fields = [
            "/v",
            "/origin",
            "/origin/provider",
            "/origin/model",
            "/items",
            "/items/0",
            "/items/0/type",
            "/items/0/item",
            "/items/0/item/id",
            "/items/0/item/summary",
            "/items/0/item/encrypted_content",
            "/items/1/id",
            "/items/1/phase",
            "/items/1/chars",
            "/items/2/id",
            "/items/2/call_id",
            "/items/2/arguments",
        ];
        for value in values {
            check(value.clone());
            for field in fields {
                let mut data = replay_data(true);
                *data.pointer_mut(field).expect("a field of the layout") = value.clone();
                check(data);
            }
        }
        // Two lengths whose sum does not fit in `usize`.
        let mut data = replay_data(true);
        data["items"][0] = json!({"type":"message","chars":u64::MAX});
        data["items"][1]["chars"] = json!(u64::MAX);
        check(data);
    }

    // ---- SMA-983: the store option --------------------------------------

    fn store_body(builder: crate::OpenAiModelBuilder) -> serde_json::Value {
        let model = builder.api_key("sk-test").build().unwrap();
        serde_json::to_value(build_request(&model, &ModelRequest::new(), true).unwrap()).unwrap()
    }

    #[test]
    fn store_reaches_the_responses_body() {
        let body = store_body(OpenAiModel::responses("gpt-5"));
        assert!(body.get("store").is_none(), "{body}");
        assert!(body.get("include").is_none(), "{body}");

        let body = store_body(OpenAiModel::responses("gpt-5").store(false));
        assert_eq!(body["store"], false);
        assert_eq!(
            body["include"],
            serde_json::json!(["reasoning.encrypted_content"])
        );

        let body = store_body(OpenAiModel::responses("gpt-5").store(true));
        assert_eq!(body["store"], true);
        assert!(body.get("include").is_none(), "{body}");
    }

    // ---- SMA-981: the reasoning effort option ---------------------------

    #[test]
    fn reasoning_effort_reaches_the_responses_body() {
        use crate::ReasoningEffort as E;
        let body = store_body(OpenAiModel::responses("gpt-6-luna"));
        assert!(body.get("reasoning").is_none(), "{body}");
        assert!(body.get("reasoning_effort").is_none(), "{body}");
        for (effort, wire) in [
            (E::None, "none"),
            (E::Minimal, "minimal"),
            (E::Low, "low"),
            (E::Medium, "medium"),
            (E::High, "high"),
            (E::XHigh, "xhigh"),
            (E::Max, "max"),
        ] {
            let body = store_body(OpenAiModel::responses("gpt-6-luna").reasoning_effort(effort));
            assert_eq!(body["reasoning"], serde_json::json!({"effort": wire}));
            assert!(body.get("reasoning_effort").is_none(), "{body}");
        }
    }

    #[test]
    fn an_effort_keeps_the_temperature() {
        let model = OpenAiModel::responses("gpt-6-luna")
            .api_key("sk-test")
            .reasoning_effort(crate::ReasoningEffort::High)
            .build()
            .unwrap();
        let mut req = ModelRequest::new();
        req.model_settings.temperature = Some(0.5);
        req.model_settings.top_p = Some(0.5);
        let body = serde_json::to_value(build_request(&model, &req, true).unwrap()).unwrap();
        assert_eq!(body["reasoning"], serde_json::json!({"effort": "high"}));
        assert_eq!(body["temperature"], 0.5);
        assert_eq!(body["top_p"], 0.5);
    }

    // ---- SMA-980: the layout of a response ------------------------------

    /// One SSE `data:` line.
    fn sse(event: serde_json::Value) -> String {
        format!("data: {event}\n\n")
    }

    /// A `done` event of a reasoning item, then a terminal event of `kind`.
    fn reasoning_then_terminal(kind: &str, status: &str) -> String {
        let done = serde_json::json!({
            "type":"response.output_item.done","sequence_number":1,"output_index":0,
            "item":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"enc"}
        });
        let terminal = serde_json::json!({
            "type":kind,"sequence_number":2,
            "response":{
                "id":"resp_01","object":"response","created_at":1,"model":"gpt-5",
                "output":[],"status":status,
                "usage":{
                    "input_tokens":10,"output_tokens":50,
                    "input_tokens_details":{"cached_tokens":0},
                    "output_tokens_details":{"reasoning_tokens":0},
                    "total_tokens":60
                }
            }
        });
        format!("{}{}", sse(done), sse(terminal))
    }

    #[tokio::test]
    async fn provider_data_comes_before_usage_and_finish() {
        for (kind, status) in [
            ("response.completed", "completed"),
            ("response.incomplete", "incomplete"),
        ] {
            let items = run_responses(&reasoning_then_terminal(kind, status)).await;
            let [Ok(ModelEvent::ProviderData {
                provider,
                call_id,
                data,
            }), Ok(ModelEvent::Usage { .. }), Ok(ModelEvent::Finish { .. })] = items.as_slice()
            else {
                panic!("{kind}: {items:?}");
            };
            assert_eq!(provider, "openai_responses", "{kind}");
            assert_eq!(*call_id, None, "{kind}");
            assert_eq!(
                *data,
                serde_json::json!({
                    "v":1,
                    "origin":{"provider":"openai","model":"gpt-5"},
                    "items":[{
                        "type":"reasoning",
                        "item":{"id":"rs_1","summary":[],"encrypted_content":"enc"}
                    }]
                }),
                "{kind}"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_response_gives_no_provider_data() {
        let body = reasoning_then_terminal("response.failed", "failed");
        let items = run_responses(&body).await;
        assert!(matches!(items.as_slice(), [Err(_)]), "{items:?}");
    }

    #[tokio::test]
    async fn the_recorded_stream_gives_a_layout() {
        const RECORDED: &str =
            include_str!("../../tests/fixtures/responses_reasoning_then_call_recorded.txt");
        // The expected reasoning item is the one of the `done` event. The
        // terminal event has another `encrypted_content`.
        let mut reasoning = RECORDED
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str::<Value>(data).unwrap())
            .find(|event| {
                event["type"] == "response.output_item.done" && event["item"]["type"] == "reasoning"
            })
            .expect("a reasoning item")["item"]
            .clone();
        reasoning.as_object_mut().unwrap().remove("type");

        let items = run_responses(RECORDED).await;
        let layouts: Vec<&Value> = items
            .iter()
            .filter_map(|item| match item {
                Ok(ModelEvent::ProviderData { data, .. }) => Some(data),
                _ => None,
            })
            .collect();
        assert_eq!(
            layouts,
            [&serde_json::json!({
                "v":1,
                "origin":{"provider":"openai","model":"gpt-5"},
                "items":[
                    {"type":"reasoning","item":reasoning},
                    {
                        "type":"call",
                        "id":"fc_0224549faa6981de006af880e75b6c87d2b70d638d726edce1",
                        "call_id":"call_pWcQsnwOb3ELYRerIHi8UbHO",
                        "arguments":"{\"city\":\"Lima\",\"unit\":\"c\"}"
                    }
                ]
            })]
        );
    }

    const ARGS: &str = r#"{"city":"Berlin"}"#;

    /// The two item statuses of a cut call, with their wire names (SMA-957).
    fn cut_statuses() -> [(OutputStatus, &'static str); 2] {
        [
            (OutputStatus::Incomplete, "incomplete"),
            (OutputStatus::InProgress, "in_progress"),
        ]
    }

    /// A function call item.
    fn named_item(
        name: &str,
        id: Option<&str>,
        call_id: &str,
        status: Option<OutputStatus>,
        arguments: &str,
    ) -> OutputItem {
        OutputItem::FunctionCall(FunctionToolCall {
            arguments: arguments.to_owned(),
            call_id: call_id.to_owned(),
            namespace: None,
            name: name.to_owned(),
            id: id.map(str::to_owned),
            status,
            caller: None,
            r#async: None,
        })
    }

    /// A `get_weather` function call item.
    fn item_with(
        id: Option<&str>,
        call_id: &str,
        status: Option<OutputStatus>,
        arguments: &str,
    ) -> OutputItem {
        named_item("get_weather", id, call_id, status, arguments)
    }

    fn done_with(item: OutputItem) -> ResponseStreamEvent {
        ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
            sequence_number: 2,
            output_index: 0,
            item,
        })
    }

    fn output_json(items: &[OutputItem]) -> String {
        serde_json::to_string(items).expect("items must serialize")
    }

    /// Stream one call: `output_item.added`, then its full arguments.
    fn stream_call(t: &mut ResponsesTranslator, item_id: &str, call_id: &str) {
        t.consume(added_event(item_id, call_id, "get_weather"))
            .unwrap();
        let evs = t.consume(delta_event(item_id, ARGS)).unwrap();
        assert!(
            matches!(evs.as_slice(), [ModelEvent::ToolCallDelta { .. }]),
            "the streamed call was not emitted: {evs:?}"
        );
    }

    fn finish_is(evs: &[ModelEvent], want: FinishReason) -> bool {
        matches!(evs.last(), Some(ModelEvent::Finish { reason }) if *reason == want)
    }

    fn has_tool_delta(evs: &[ModelEvent]) -> bool {
        evs.iter()
            .any(|e| matches!(e, ModelEvent::ToolCallDelta { .. }))
    }

    fn assert_rows(bad: &[String]) {
        assert!(
            bad.is_empty(),
            "{} row(s) failed:\n{}",
            bad.len(),
            bad.join("\n")
        );
    }

    /// The warns that `warn_cut_calls` logged on this thread.
    fn cut_call_warns() -> Vec<String> {
        crate::test_tracing::captured()
            .into_iter()
            .filter(|(t, f)| t == "paigasus::openai::responses" && f.contains("did not complete"))
            .map(|(_, f)| f)
            .collect()
    }

    /// SMA-957: a streamed call whose item does not complete gives `Length`.
    #[test]
    fn streamed_cut_call_gives_length() {
        let mut bad: Vec<String> = Vec::new();
        for (cut, wire) in cut_statuses() {
            let entry = |status| vec![item_with(Some("fc_1"), "call_1", status, ARGS)];
            let done = OutputStatus::Completed;
            // (row, `done` status, `response.output`)
            let rows = [
                ("done cut, output []", Some(cut), vec![]),
                ("done cut, output cut", Some(cut), entry(Some(cut))),
                ("no done, output cut", None, entry(Some(cut))),
                ("done completed, output cut", Some(done), entry(Some(cut))),
                ("done cut, output no status", Some(cut), entry(None)),
            ];
            for (row, done_status, output) in rows {
                let mut t = ResponsesTranslator::new();
                stream_call(&mut t, "fc_1", "call_1");
                if let Some(status) = done_status {
                    let item = item_with(Some("fc_1"), "call_1", Some(status), ARGS);
                    t.consume(done_with(item)).unwrap();
                }
                let evs = t.consume(completed_event(&output_json(&output))).unwrap();
                if !matches!(
                    evs.as_slice(),
                    [
                        ModelEvent::Usage { .. },
                        ModelEvent::Finish {
                            reason: FinishReason::Length
                        }
                    ]
                ) {
                    bad.push(format!("{wire}, {row}: got {evs:?}"));
                }
            }
        }
        assert_rows(&bad);
    }

    /// A later `completed` entry clears a cut, with or without an `id`.
    #[test]
    fn later_completed_entry_clears_a_cut() {
        let mut bad: Vec<String> = Vec::new();
        for (cut, wire) in cut_statuses() {
            for id in [Some("fc_1"), None] {
                let mut t = ResponsesTranslator::new();
                stream_call(&mut t, "fc_1", "call_1");
                t.consume(done_with(item_with(
                    Some("fc_1"),
                    "call_1",
                    Some(cut),
                    ARGS,
                )))
                .unwrap();
                let output =
                    output_json(&[item_with(id, "call_1", Some(OutputStatus::Completed), ARGS)]);
                let evs = t.consume(completed_event(&output)).unwrap();
                if has_tool_delta(&evs) || !finish_is(&evs, FinishReason::ToolCalls) {
                    bad.push(format!("{wire}, id {id:?}: got {evs:?}"));
                }
            }
        }
        assert_rows(&bad);
    }

    /// A cut record with no `id`, or with an `id` that was never added,
    /// matches by `call_id`.
    #[test]
    fn cut_entry_matches_by_call_id() {
        let mut bad: Vec<String> = Vec::new();
        for (cut, wire) in cut_statuses() {
            let mut t = ResponsesTranslator::new();
            stream_call(&mut t, "fc_1", "call_1");
            let output = output_json(&[item_with(None, "call_1", Some(cut), ARGS)]);
            let evs = t.consume(completed_event(&output)).unwrap();
            if !finish_is(&evs, FinishReason::Length) {
                bad.push(format!("{wire}, output entry with no id: got {evs:?}"));
            }

            let mut t = ResponsesTranslator::new();
            stream_call(&mut t, "fc_1", "call_1");
            t.consume(done_with(item_with(
                Some("fc_X"),
                "call_1",
                Some(cut),
                ARGS,
            )))
            .unwrap();
            let evs = t.consume(completed_event("[]")).unwrap();
            if !finish_is(&evs, FinishReason::Length) {
                bad.push(format!("{wire}, done with an unknown id: got {evs:?}"));
            }
        }
        assert_rows(&bad);
    }

    #[test]
    fn cut_done_without_id_before_added_gives_length() {
        let mut t = ResponsesTranslator::new();
        t.consume(delta_event("fc_1", ARGS)).unwrap();
        t.consume(done_with(item_with(
            None,
            "call_1",
            Some(OutputStatus::Incomplete),
            ARGS,
        )))
        .unwrap();
        let flushed = t
            .consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap();
        assert!(
            matches!(flushed.as_slice(), [ModelEvent::ToolCallDelta { .. }]),
            "got {flushed:?}"
        );
        let evs = t.consume(completed_event("[]")).unwrap();
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    /// With two emitted items on one `call_id` (SMA-617), a `completed` entry
    /// with no `id` does not say which item it is. So it clears no cut.
    #[test]
    fn shared_call_id_is_not_cleared_without_an_id() {
        let mut t = ResponsesTranslator::new();
        stream_call(&mut t, "fc_1", "call_1");
        stream_call(&mut t, "fc_2", "call_1");
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::Incomplete),
            ARGS,
        )))
        .unwrap();
        let output = output_json(&[item_with(
            None,
            "call_1",
            Some(OutputStatus::Completed),
            ARGS,
        )]);
        let evs = t.consume(completed_event(&output)).unwrap();
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    #[test]
    fn one_cut_parallel_call_refuses_the_turn() {
        let mut t = ResponsesTranslator::new();
        stream_call(&mut t, "fc_1", "call_1");
        stream_call(&mut t, "fc_2", "call_2");
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::Incomplete),
            ARGS,
        )))
        .unwrap();
        t.consume(done_with(item_with(
            Some("fc_2"),
            "call_2",
            Some(OutputStatus::Completed),
            ARGS,
        )))
        .unwrap();
        let evs = t.consume(completed_event("[]")).unwrap();
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    #[test]
    fn delta_after_cut_done_gives_length() {
        let mut t = ResponsesTranslator::new();
        t.consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap();
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::Incomplete),
            ARGS,
        )))
        .unwrap();
        let late = t.consume(delta_event("fc_1", ARGS)).unwrap();
        assert!(
            matches!(late.as_slice(), [ModelEvent::ToolCallDelta { .. }]),
            "got {late:?}"
        );
        let evs = t.consume(completed_event("[]")).unwrap();
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    /// An empty delta is emitted, and core reads blank arguments as `{}`.
    #[test]
    fn empty_delta_then_cut_done_gives_length() {
        let mut t = ResponsesTranslator::new();
        t.consume(added_event("fc_1", "call_1", "get_weather"))
            .unwrap();
        t.consume(delta_event("fc_1", "")).unwrap();
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::Incomplete),
            "",
        )))
        .unwrap();
        let evs = t.consume(completed_event("[]")).unwrap();
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    /// An absent status never clears a cut, also when the entry emits the call.
    #[test]
    fn swept_entry_without_status_does_not_clear_a_cut() {
        let mut t = ResponsesTranslator::new();
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::InProgress),
            "",
        )))
        .unwrap();
        let output = output_json(&[item_with(Some("fc_1"), "call_1", None, ARGS)]);
        let evs = t.consume(completed_event(&output)).unwrap();
        assert!(
            matches!(
                evs.as_slice(),
                [
                    ModelEvent::ToolCallDelta { args_delta, .. },
                    ModelEvent::Usage { .. },
                    ModelEvent::Finish {
                        reason: FinishReason::Length
                    }
                ] if args_delta == ARGS
            ),
            "got {evs:?}"
        );
    }

    #[test]
    fn text_before_a_cut_call_is_kept() {
        let mut t = ResponsesTranslator::new();
        let text = t.consume(text_delta_event()).unwrap();
        assert!(
            matches!(text.as_slice(), [ModelEvent::TokenDelta { .. }]),
            "got {text:?}"
        );
        stream_call(&mut t, "fc_1", "call_1");
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::Incomplete),
            ARGS,
        )))
        .unwrap();
        let evs = t.consume(completed_event("[]")).unwrap();
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    /// The WARN holds the status, and no id, name or argument text.
    #[test]
    fn cut_call_warns_once_without_arguments() {
        for (cut, wire) in cut_statuses() {
            crate::test_tracing::start();
            let mut t = ResponsesTranslator::new();
            stream_call(&mut t, "fc_1", "call_1");
            t.consume(done_with(item_with(
                Some("fc_1"),
                "call_1",
                Some(cut),
                ARGS,
            )))
            .unwrap();
            t.consume(completed_event("[]")).unwrap();

            let w = cut_call_warns();
            assert_eq!(w.len(), 1, "{wire}: got {w:?}");
            assert!(w[0].contains(wire), "{wire}: got {w:?}");
            for secret in ["Berlin", "fc_1", "call_1", "get_weather"] {
                assert!(!w[0].contains(secret), "{wire}: got {w:?}");
            }
            assert!(completed_warns().is_empty(), "got {:?}", completed_warns());
        }
    }

    #[test]
    fn complete_call_logs_no_cut_warn() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        stream_call(&mut t, "fc_1", "call_1");
        t.consume(done_event("fc_1", "call_1", "get_weather", ARGS))
            .unwrap();
        t.consume(completed_event("[]")).unwrap();
        assert!(cut_call_warns().is_empty(), "got {:?}", cut_call_warns());
    }

    const CUT_ARGS: &str = r#"{"cit"#;

    fn is_cut_delta(event: &ModelEvent) -> bool {
        matches!(
            event,
            ModelEvent::ToolCallDelta { call_id, name, args_delta }
                if call_id == "call_1"
                    && name.as_deref() == Some("get_weather")
                    && args_delta == CUT_ARGS
        )
    }

    /// The `call_id` and the name of each `ToolCallDelta`.
    fn tool_deltas(evs: &[ModelEvent]) -> Vec<(&str, Option<&str>)> {
        evs.iter()
            .filter_map(|e| match e {
                ModelEvent::ToolCallDelta { call_id, name, .. } => {
                    Some((call_id.as_str(), name.as_deref()))
                }
                _ => None,
            })
            .collect()
    }

    /// SMA-957: a cut call that streamed nothing is emitted once, and the turn
    /// gives `Length`.
    #[test]
    fn dropped_cut_call_is_emitted_and_refused() {
        let mut bad: Vec<String> = Vec::new();
        for (cut, wire) in cut_statuses() {
            let entry = |id| item_with(id, "call_1", Some(cut), CUT_ARGS);
            // (row, has a cut `done`, `response.output`)
            let rows = [
                ("done cut, output []", true, vec![]),
                ("output only", false, vec![entry(Some("fc_1"))]),
                ("done and output", true, vec![entry(Some("fc_1"))]),
                ("output with no id", false, vec![entry(None)]),
            ];
            for (row, has_done, output) in rows {
                let mut t = ResponsesTranslator::new();
                if has_done {
                    let done = t.consume(done_with(entry(Some("fc_1")))).unwrap();
                    assert!(done.is_empty(), "{wire}, {row}: got {done:?}");
                }
                let evs = t.consume(completed_event(&output_json(&output))).unwrap();
                if !matches!(
                    evs.as_slice(),
                    [
                        delta,
                        ModelEvent::Usage { .. },
                        ModelEvent::Finish {
                            reason: FinishReason::Length
                        }
                    ] if is_cut_delta(delta)
                ) {
                    bad.push(format!("{wire}, {row}: got {evs:?}"));
                }
            }
        }
        assert_rows(&bad);
    }

    #[test]
    fn dropped_cut_call_refuses_a_complete_parallel_call() {
        let mut t = ResponsesTranslator::new();
        let mut evs = t
            .consume(done_with(item_with(
                Some("fc_2"),
                "call_2",
                Some(OutputStatus::Completed),
                ARGS,
            )))
            .unwrap();
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::Incomplete),
            CUT_ARGS,
        )))
        .unwrap();
        evs.extend(t.consume(completed_event("[]")).unwrap());
        assert_eq!(
            tool_deltas(&evs),
            [
                ("call_2", Some("get_weather")),
                ("call_1", Some("get_weather"))
            ],
            "got {evs:?}"
        );
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    /// A `completed` entry with no `id` does not emit the call.
    #[test]
    fn completed_entry_without_id_does_not_clear_a_dropped_cut() {
        let mut t = ResponsesTranslator::new();
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::Incomplete),
            CUT_ARGS,
        )))
        .unwrap();
        let output = output_json(&[item_with(
            None,
            "call_1",
            Some(OutputStatus::Completed),
            ARGS,
        )]);
        let evs = t.consume(completed_event(&output)).unwrap();
        assert_eq!(
            tool_deltas(&evs),
            [("call_1", Some("get_weather"))],
            "got {evs:?}"
        );
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    /// A blank `call_id` is not an identity.
    #[test]
    fn blank_call_ids_of_dropped_cuts_are_not_merged() {
        let mut t = ResponsesTranslator::new();
        for id in ["fc_1", "fc_2"] {
            t.consume(done_with(item_with(
                Some(id),
                "",
                Some(OutputStatus::Incomplete),
                CUT_ARGS,
            )))
            .unwrap();
        }
        let evs = t.consume(completed_event("[]")).unwrap();
        assert_eq!(
            tool_deltas(&evs),
            [("", Some("get_weather")), ("", Some("get_weather"))],
            "got {evs:?}"
        );
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    #[test]
    fn dropped_cut_call_uses_the_buffered_deltas() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(delta_event("fc_1", CUT_ARGS)).unwrap();
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::Incomplete),
            "",
        )))
        .unwrap();
        let evs = t.consume(completed_event("[]")).unwrap();
        assert!(evs.first().is_some_and(is_cut_delta), "got {evs:?}");
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
        let warns = orphan_warns();
        assert_eq!(warns.len(), 1, "got {warns:?}");
        assert!(warns[0].1.contains("did not complete"), "got {warns:?}");
    }

    /// A later record with no arguments does not erase the known arguments.
    #[test]
    fn later_empty_record_keeps_the_arguments_of_a_dropped_cut() {
        let mut t = ResponsesTranslator::new();
        let cut = |arguments| {
            item_with(
                Some("fc_1"),
                "call_1",
                Some(OutputStatus::Incomplete),
                arguments,
            )
        };
        t.consume(done_with(cut(ARGS))).unwrap();
        let evs = t
            .consume(completed_event(&output_json(&[cut("")])))
            .unwrap();
        assert!(
            matches!(
                evs.as_slice(),
                [
                    ModelEvent::ToolCallDelta { args_delta, .. },
                    ModelEvent::Usage { .. },
                    ModelEvent::Finish {
                        reason: FinishReason::Length
                    }
                ] if args_delta == ARGS
            ),
            "got {evs:?}"
        );
    }

    /// A later record with no `id` does not lose the buffer of an earlier one.
    #[test]
    fn later_record_without_id_keeps_the_buffer_of_a_dropped_cut() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(delta_event("fc_1", CUT_ARGS)).unwrap();
        let cut = |id| item_with(id, "call_1", Some(OutputStatus::Incomplete), "");
        t.consume(done_with(cut(Some("fc_1")))).unwrap();
        let evs = t
            .consume(completed_event(&output_json(&[cut(None)])))
            .unwrap();
        assert!(evs.first().is_some_and(is_cut_delta), "got {evs:?}");
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
        let warns = orphan_warns();
        assert_eq!(warns.len(), 1, "got {warns:?}");
        assert!(warns[0].1.contains("did not complete"), "got {warns:?}");
    }

    /// An emitted item already has the `call_id`, so the alias adds no delta.
    #[test]
    fn cut_registered_alias_of_an_emitted_call_adds_no_delta() {
        let mut t = ResponsesTranslator::new();
        stream_call(&mut t, "fc_1", "call_1");
        t.consume(added_event("fc_2", "call_1", "get_weather"))
            .unwrap();
        t.consume(done_with(item_with(
            Some("fc_2"),
            "call_1",
            Some(OutputStatus::Incomplete),
            CUT_ARGS,
        )))
        .unwrap();
        let evs = t.consume(completed_event("[]")).unwrap();
        assert!(!has_tool_delta(&evs), "got {evs:?}");
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    /// A response status other than `completed` keeps its own reason.
    #[test]
    fn dropped_cut_call_keeps_the_reason_of_an_odd_status() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        t.consume(done_with(item_with(
            Some("fc_1"),
            "call_1",
            Some(OutputStatus::Incomplete),
            CUT_ARGS,
        )))
        .unwrap();
        let raw = r#"{"type":"response.completed","sequence_number":9,"response":{"id":"resp_test","object":"response","created_at":1787416935,"model":"gpt-4o-mini","status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[],"usage":{"input_tokens":57,"input_tokens_details":{"cached_tokens":0},"output_tokens":2,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":59}}}"#;
        let evs = t.consume(event_from_json(raw)).unwrap();
        assert_eq!(
            tool_deltas(&evs),
            [("call_1", Some("get_weather"))],
            "got {evs:?}"
        );
        assert!(finish_is(&evs, FinishReason::ContentFilter), "got {evs:?}");
        assert!(cut_call_warns().is_empty(), "got {:?}", cut_call_warns());
    }

    /// Two blank `call_id`s are not one call, so an entry with no `id` clears
    /// no cut.
    #[test]
    fn blank_call_id_is_not_cleared_without_an_id() {
        let mut t = ResponsesTranslator::new();
        stream_call(&mut t, "fc_1", "");
        t.consume(done_with(item_with(
            Some("fc_1"),
            "",
            Some(OutputStatus::Incomplete),
            ARGS,
        )))
        .unwrap();
        let output = output_json(&[item_with(None, "", Some(OutputStatus::Completed), ARGS)]);
        let evs = t.consume(completed_event(&output)).unwrap();
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    /// A cut call with a blank `call_id` and no `id` is not the emitted call
    /// that also has a blank `call_id`. A later `completed` entry of the
    /// emitted call must not hide it.
    #[test]
    fn blank_call_id_without_an_id_is_its_own_cut_call() {
        let mut t = ResponsesTranslator::new();
        stream_call(&mut t, "fc_1", "");
        t.consume(done_with(item_with(
            None,
            "",
            Some(OutputStatus::Incomplete),
            "{\"cit",
        )))
        .unwrap();
        let output = output_json(&[item_with(
            Some("fc_1"),
            "",
            Some(OutputStatus::Completed),
            ARGS,
        )]);
        let evs = t.consume(completed_event(&output)).unwrap();
        assert_eq!(args_for(&evs, ""), "{\"cit", "got {evs:?}");
        assert!(finish_is(&evs, FinishReason::Length), "got {evs:?}");
    }

    #[test]
    fn cut_calls_warn_lists_count_and_distinct_statuses() {
        crate::test_tracing::start();
        let mut t = ResponsesTranslator::new();
        stream_call(&mut t, "fc_1", "call_1");
        stream_call(&mut t, "fc_2", "call_2");
        stream_call(&mut t, "fc_3", "call_3");
        for (id, call_id, status) in [
            ("fc_1", "call_1", OutputStatus::Incomplete),
            ("fc_2", "call_2", OutputStatus::InProgress),
            ("fc_3", "call_3", OutputStatus::Incomplete),
        ] {
            t.consume(done_with(item_with(Some(id), call_id, Some(status), ARGS)))
                .unwrap();
        }
        t.consume(completed_event("[]")).unwrap();

        let w = cut_call_warns();
        assert_eq!(w.len(), 1, "got {w:?}");
        assert!(w[0].contains("cut_calls=3;"), "got {w:?}");
        assert!(
            w[0].contains("statuses=in_progress,incomplete;"),
            "got {w:?}"
        );
    }
}
