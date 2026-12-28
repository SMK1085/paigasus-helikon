//! AG-UI wire types: the `RunAgentInput` request body and the outbound event frames.
//!
//! The shapes follow the AG-UI 1.0 schema, <https://docs.ag-ui.com/spec/1.0/schema.json>.
//!
//! # What happens to each request field
//!
//! No field is dropped in silence:
//!
//! | Field | Result |
//! | --- | --- |
//! | `threadId`, `runId` | Used in `RUN_STARTED` and `RUN_FINISHED` |
//! | `parentRunId` | Comes back in `RUN_STARTED` |
//! | `protocolVersion` | A version that is not 1.x gives a warning in the log |
//! | `messages` | The conversation. Necessary |
//! | `context` | Reaches the model as a user message, after the leading system messages |
//! | `tools`, `state`, `forwardedProps` | A value is ignored with a warning in the log |
//! | `resume` | Answers the open interrupts of the thread, see [`crate::agui::interrupt`]. Refused on `/ws` and when interrupts are off |
//! | An unknown field | Ignored with a warning in the log, as AG-UI 1.0 demands |
//!
//! A run with `resume` continues the stored conversation. The server checks the form of
//! `messages`, and uses neither `messages` nor `context`. A new user message after the
//! interrupt is refused, so that it does not get lost.
//!
//! `context` is client data, so it does not become a system message. A gateway that
//! refuses system messages of a client can thus pass `context`.

use std::{
    collections::{HashMap, HashSet},
    fmt,
};

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use paigasus_helikon_core::{AgentInput, ContentPart, Item, MediaSource};
use serde::{
    de::{IgnoredAny, MapAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{json, Map, Value};

/// The AG-UI protocol version that this server speaks.
pub(crate) const PROTOCOL_VERSION: &str = "1.0";

/// The result text for a tool call in the history that has no result. The same text
/// that core stores in a session for such a call.
const NO_RESULT_TEXT: &str = "tool call did not complete (run cancelled/timed out)";

/// How strict the server is about fields that AG-UI 1.0 makes necessary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rules {
    /// The AgentCore routes. A missing `threadId`, `runId`, message `id` or message
    /// `content` is accepted, as it was before AG-UI 1.0.
    AgentCore,
    /// [`crate::AgUiRoute`]. The 1.0 schema decides.
    Protocol,
}

/// A request that the server does not run. No run starts, so no event stream exists.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    /// `400` for a body that the AG-UI 1.0 schema rejects. `422` for a body that the
    /// schema accepts and this server cannot run.
    pub(crate) status: StatusCode,
    /// What is wrong, for the developer of the client.
    pub(crate) message: String,
    /// The class of the error, for the program of the client. Only for interrupts.
    pub(crate) code: Option<&'static str>,
}

impl Refusal {
    /// An error about an interrupt.
    pub(crate) fn with_code(
        status: StatusCode,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            message: message.into(),
            code: Some(code),
        }
    }

    /// The body does not follow the schema.
    pub(crate) fn malformed(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
            code: None,
        }
    }

    /// The body follows the schema, and this server cannot run it.
    fn unsupported(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: message.into(),
            code: None,
        }
    }
}

impl Refusal {
    fn no_conversation() -> Self {
        Self::unsupported("`messages` holds no message that the agent can answer")
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut body = json!({"error": self.message});
        if let Some(code) = self.code {
            body["code"] = code.into();
        }
        (self.status, Json(body)).into_response()
    }
}

/// AG-UI's `RunAgentInput` request body, as it is on the wire.
///
/// An explicit `null` in an optional field counts as an absent field: clients from
/// before 1.0 send it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunAgentInput {
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    parent_run_id: Option<String>,
    #[serde(default)]
    protocol_version: Option<String>,
    /// The full conversation. AG-UI clients resend the entire history each request.
    #[serde(default)]
    messages: Option<Vec<AgUiMessage>>,
    #[serde(default)]
    context: Option<Vec<ContextEntry>>,
    #[serde(default)]
    tools: Option<Vec<Value>>,
    #[serde(default)]
    state: Option<Value>,
    #[serde(default)]
    forwarded_props: Option<Value>,
    #[serde(default)]
    resume: Option<Vec<ResumeEntry>>,
    /// Fields that AG-UI 1.0 does not define.
    #[serde(flatten)]
    unknown: Map<String, Value>,
}

/// One entry of `RunAgentInput.resume`: the answer for one interrupt.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResumeEntry {
    pub(crate) interrupt_id: String,
    pub(crate) status: ResumeStatus,
    #[serde(default)]
    pub(crate) payload: Option<Payload>,
}

/// The payload of an answer.
///
/// It is not a [`Value`], because a map keeps only the last of two equal keys. A proxy
/// that reads the first one would then see a different decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Payload {
    /// Exactly `{"approved": true}` or `{"approved": false}`.
    Approved(bool),
    /// All other values. They are no answer.
    Other,
}

impl<'de> Deserialize<'de> for Payload {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        /// The entries of an object in their order, with equal keys. Not a map.
        struct Entries(Vec<(String, Value)>);

        impl<'de> Visitor<'de> for Entries {
            type Value = Entries;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<Entries, A::Error> {
                while let Some(entry) = map.next_entry()? {
                    self.0.push(entry);
                }
                Ok(self)
            }
        }

        impl<'de> Deserialize<'de> for Entries {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                deserializer.deserialize_map(Entries(Vec::new()))
            }
        }

        /// `untagged` keeps the entries as they are on the wire until a variant fits.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Object(Entries),
            Other(IgnoredAny),
        }

        Ok(match Wire::deserialize(deserializer)? {
            Wire::Object(Entries(entries)) => match &entries[..] {
                [(key, Value::Bool(approved))] if key == "approved" => Payload::Approved(*approved),
                _ => Payload::Other,
            },
            Wire::Other(_) => Payload::Other,
        })
    }
}

/// Whether the person answered an interrupt or left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ResumeStatus {
    /// The payload has the decision.
    Resolved,
    /// A denial, whatever the payload says.
    Cancelled,
}

/// One entry of `RunAgentInput.context`.
#[derive(Debug, Deserialize)]
struct ContextEntry {
    description: String,
    value: String,
}

/// One entry of `RunAgentInput.messages`, for all roles.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgUiMessage {
    #[serde(default)]
    id: Option<String>,
    role: String,
    /// A text or a list of content parts. An object for the role `activity`.
    #[serde(default)]
    content: Option<Value>,
    /// Role `assistant` only.
    #[serde(default)]
    tool_calls: Option<Vec<AgUiToolCall>>,
    /// Role `tool` only.
    #[serde(default)]
    tool_call_id: Option<String>,
    /// Role `tool` only: why the call failed.
    #[serde(default)]
    error: Option<String>,
}

/// One tool call of an assistant message.
#[derive(Debug, Deserialize)]
struct AgUiToolCall {
    id: String,
    function: AgUiFunctionCall,
}

/// The name and the arguments of a tool call.
#[derive(Debug, Deserialize)]
struct AgUiFunctionCall {
    name: String,
    /// JSON text. A model can produce text that is not valid JSON.
    arguments: String,
}

/// A request that the server can run.
#[derive(Debug)]
pub(crate) struct RunRequest {
    /// The thread id of the body, if it has one.
    pub(crate) thread_id: Option<String>,
    /// The run id of the body, if it has one.
    pub(crate) run_id: Option<String>,
    /// The run that started this one, for `RUN_STARTED`.
    pub(crate) parent_run_id: Option<String>,
    /// Each tool call id of the history. An event of the new run must not use one of
    /// them for a different call.
    pub(crate) tool_call_ids: HashSet<String>,
    /// The conversation for the agent. A resumed run does not use it.
    pub(crate) input: AgentInput,
    /// Whether `input` has something to answer. It can be `false` only with a `resume`.
    has_conversation: bool,
    /// The answers for the open interrupts of the thread.
    pub(crate) resume: Vec<ResumeEntry>,
    /// What the body says about the end of the conversation.
    history: History,
}

/// The facts about `messages` that show a new user message next to a `resume`.
#[derive(Debug, Default)]
struct History {
    /// The last message of the conversation is a user message.
    ends_with_user: bool,
    /// The tool calls with a user message after them.
    calls_before_user: HashSet<String>,
    /// There is a user message.
    has_user: bool,
    /// `context` has entries.
    has_context: bool,
}

impl History {
    fn of(messages: &[AgUiMessage], context: Option<&[ContextEntry]>) -> Self {
        let mut history = Self {
            has_context: context.is_some_and(|c| !c.is_empty()),
            ..Self::default()
        };
        let mut calls = HashSet::new();
        for message in messages {
            match message.role.as_str() {
                "user" => {
                    history.has_user = true;
                    history.ends_with_user = true;
                    history.calls_before_user.clone_from(&calls);
                }
                "assistant" | "tool" => {
                    history.ends_with_user = false;
                    let ids = message.tool_calls.iter().flatten().map(|c| c.id.clone());
                    calls.extend(ids);
                }
                // The other roles do not answer a user message.
                _ => {}
            }
        }
        history
    }
}

impl RunRequest {
    /// Parse and check a request body. `interrupts` says if the route can resume a run.
    pub(crate) fn parse(body: &[u8], rules: Rules, interrupts: bool) -> Result<Self, Refusal> {
        let input: RunAgentInput = serde_json::from_slice(body)
            .map_err(|e| Refusal::malformed(format!("invalid RunAgentInput body: {e}")))?;
        input.into_request(rules, interrupts)
    }

    /// Check a request whose `resume` answers nothing: it starts a normal run.
    pub(crate) fn check_run(&self) -> Result<(), Refusal> {
        if self.has_conversation {
            Ok(())
        } else {
            Err(Refusal::no_conversation())
        }
    }

    /// Check the rest of a request that continues the calls `interrupted`.
    ///
    /// The run uses the stored conversation. A new user message would disappear, so the
    /// request is refused: nothing ran, and the client can send the message later.
    pub(crate) fn check_resume<'a>(
        &self,
        interrupted: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), Refusal> {
        let history = &self.history;
        let mut known = false;
        let mut new_message = history.ends_with_user;
        for id in interrupted {
            known |= self.tool_call_ids.contains(id);
            new_message |= history.calls_before_user.contains(id);
        }
        if new_message {
            return Err(Refusal::unsupported(
                "a request with `resume` cannot have a new user message: send the message \
                 after the resumed run",
            ));
        }
        if history.has_context || (history.has_user && !known) {
            tracing::warn!(
                target: "paigasus::runtime_agentcore::agui",
                has_context = history.has_context,
                "a resumed run uses the stored conversation; `messages` and `context` of the \
                 request are ignored"
            );
        }
        Ok(())
    }
}

impl RunAgentInput {
    /// Check the fields and convert the whole conversation.
    ///
    /// AG-UI mode is stateless per request (the client owns thread state), so *every*
    /// message becomes part of the input rather than only the newest turn.
    fn into_request(self, rules: Rules, interrupts: bool) -> Result<RunRequest, Refusal> {
        if rules == Rules::Protocol {
            for (name, value) in [("threadId", &self.thread_id), ("runId", &self.run_id)] {
                if value.is_none() {
                    return Err(Refusal::malformed(format!("`{name}` is missing")));
                }
            }
        }
        let messages = self
            .messages
            .ok_or_else(|| Refusal::malformed("`messages` is missing"))?;

        let resume = self.resume.unwrap_or_default();
        if !resume.is_empty() && !interrupts {
            return Err(Refusal::unsupported(
                "`resume` is not supported: this agent has no interrupts",
            ));
        }
        let history = History::of(&messages, self.context.as_deref());
        // Normal clients fill these fields, so a value must not stop the run.
        for (field, value) in [
            ("tools", self.tools.map(Value::Array)),
            ("state", self.state),
            ("forwardedProps", self.forwarded_props),
        ] {
            if let Some(value) = value.filter(|v| !is_empty(v)) {
                tracing::warn!(
                    target: "paigasus::runtime_agentcore::agui",
                    field,
                    names = ?names_in(field, &value),
                    "the agent does not read this request field; its value is ignored"
                );
            }
        }
        if let Some(version) = &self.protocol_version {
            if version.split('.').next() != Some("1") {
                tracing::warn!(
                    target: "paigasus::runtime_agentcore::agui",
                    ?version,
                    "the client speaks a different AG-UI version; the server answers with {PROTOCOL_VERSION}"
                );
            }
        }
        if !self.unknown.is_empty() {
            let fields: Vec<&String> = self.unknown.keys().collect();
            tracing::warn!(
                target: "paigasus::runtime_agentcore::agui",
                ?fields,
                "ignored request fields that AG-UI 1.0 does not define"
            );
        }

        let (mut items, tool_call_ids) = convert_messages(messages, rules)?;
        // Without this check the result depends on the model: one vendor refuses a
        // request with no conversation, and a different one runs it.
        let has_conversation = items.iter().any(is_conversation);
        if !has_conversation && resume.is_empty() {
            return Err(Refusal::no_conversation());
        }
        let context: Vec<ContentPart> = self
            .context
            .unwrap_or_default()
            .into_iter()
            .map(|c| ContentPart::Text {
                text: format!(
                    "Context from the application: {}\n{}",
                    c.description, c.value
                ),
            })
            .collect();
        if !context.is_empty() {
            // After the system messages, so that they stay the start of the prompt.
            let at = items
                .iter()
                .take_while(|i| matches!(i, Item::System { .. }))
                .count();
            items.insert(at, Item::UserMessage { content: context });
        }

        let mut input = AgentInput::new();
        input.messages = items;
        Ok(RunRequest {
            thread_id: self.thread_id,
            run_id: self.run_id,
            parent_run_id: self.parent_run_id,
            tool_call_ids,
            input,
            has_conversation,
            resume,
            history,
        })
    }
}

/// Whether a value says nothing: `null`, an empty object or an empty list.
fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Object(map) => map.is_empty(),
        Value::Array(list) => list.is_empty(),
        _ => false,
    }
}

/// The keys of an object, or the `name` of each entry of `tools`. For the log, which must
/// not get a value of the client.
fn names_in<'a>(field: &str, value: &'a Value) -> Vec<&'a str> {
    match value {
        Value::Object(map) => map.keys().map(String::as_str).collect(),
        Value::Array(list) if field == "tools" => {
            list.iter().filter_map(|v| v["name"].as_str()).collect()
        }
        _ => Vec::new(),
    }
}

/// Whether an item gives the model something to answer.
fn is_conversation(item: &Item) -> bool {
    match item {
        Item::System { .. } => false,
        Item::UserMessage { content } | Item::AssistantMessage { content, .. } => {
            content.iter().any(|part| match part {
                ContentPart::Text { text } => !text.trim().is_empty(),
                _ => true,
            })
        }
        _ => true,
    }
}

/// Convert the messages to items, and return each tool call id of the history.
///
/// The history is a record: the server never runs a call from it. The results come
/// directly after the calls of their assistant message, because a model API refuses a
/// different order. A call with no result gets a result that says so: a stream that was
/// cut in a tool call leaves such a call at the client.
fn convert_messages(
    messages: Vec<AgUiMessage>,
    rules: Rules,
) -> Result<(Vec<Item>, HashSet<String>), Refusal> {
    // Tool call id → the index of its result in `items`, or `None` after the result.
    let mut calls: HashMap<String, Option<usize>> = HashMap::new();
    let mut items = Vec::new();

    for (index, message) in messages.into_iter().enumerate() {
        let at = format!("messages[{index}]");
        if rules == Rules::Protocol {
            if message.id.is_none() {
                return Err(Refusal::malformed(format!("`{at}.id` is missing")));
            }
            let optional_content = message.role == "assistant" || !is_known_role(&message.role);
            if message.content.is_none() && !optional_content {
                return Err(Refusal::malformed(format!("`{at}.content` is missing")));
            }
        }
        match message.role.as_str() {
            "user" => {
                let content = content_parts(message.content, &at)?;
                if !content.is_empty() {
                    items.push(Item::UserMessage { content });
                }
            }
            "system" | "developer" => {
                let content = text_parts(message.content, &at)?;
                if !content.is_empty() {
                    items.push(Item::System { content });
                }
            }
            "assistant" => {
                let mut content = text_parts(message.content, &at)?;
                // A message that carries only tool calls can have an empty text.
                content.retain(|p| !matches!(p, ContentPart::Text { text } if text.is_empty()));
                if !content.is_empty() {
                    items.push(Item::AssistantMessage {
                        content,
                        agent: None,
                    });
                }
                let mut results = Vec::new();
                for call in message.tool_calls.unwrap_or_default() {
                    if calls.insert(call.id.clone(), None).is_some() {
                        return Err(Refusal::unsupported(format!(
                            "`{at}` repeats the tool call id {:?}",
                            call.id
                        )));
                    }
                    results.push(call.id.clone());
                    items.push(Item::ToolCall {
                        args: call_args(&call),
                        call_id: call.id,
                        name: call.function.name,
                    });
                }
                for call_id in results {
                    calls.insert(call_id.clone(), Some(items.len()));
                    items.push(Item::ToolResult {
                        call_id,
                        content: vec![ContentPart::Text {
                            text: NO_RESULT_TEXT.to_owned(),
                        }],
                    });
                }
            }
            "tool" => {
                let call_id = message
                    .tool_call_id
                    .ok_or_else(|| Refusal::malformed(format!("`{at}.toolCallId` is missing")))?;
                let result = match calls.get_mut(&call_id) {
                    Some(result) => result.take(),
                    None => {
                        return Err(Refusal::unsupported(format!(
                            "`{at}` is a result for the tool call {call_id:?}, and no \
                             assistant message before it has that call"
                        )));
                    }
                };
                let mut content = content_parts(message.content, &at)?;
                content.retain(|p| !matches!(p, ContentPart::Text { text } if text.is_empty()));
                if let Some(error) = message.error {
                    content.push(ContentPart::Text {
                        text: format!("Error: {error}"),
                    });
                }
                match result {
                    Some(result) => items[result] = Item::ToolResult { call_id, content },
                    // Parallel branches can use one provider id, so this server itself
                    // can send two results for one call.
                    None => tracing::warn!(
                        target: "paigasus::runtime_agentcore::agui",
                        ?call_id,
                        "ignored a second result for a tool call in the history"
                    ),
                }
            }
            // Material for the display of the client. The server sends no
            // `REASONING_ENCRYPTED_VALUE`, so a reasoning message holds nothing that a
            // model can use again.
            "reasoning" | "activity" => tracing::debug!(
                target: "paigasus::runtime_agentcore::agui",
                role = message.role,
                "a display message does not go to the model"
            ),
            // Dropped, not reassigned: a message with a new role would say something
            // that its author did not say.
            _ => tracing::warn!(
                target: "paigasus::runtime_agentcore::agui",
                role = ?message.role,
                "ignored a message with a role that AG-UI 1.0 does not define"
            ),
        }
    }
    let open: Vec<&String> = calls
        .iter()
        .filter_map(|(id, result)| result.map(|_| id))
        .collect();
    if !open.is_empty() {
        tracing::warn!(
            target: "paigasus::runtime_agentcore::agui",
            call_ids = ?open,
            "tool calls in the history have no result; the model gets a note"
        );
    }
    Ok((items, calls.into_keys().collect()))
}

/// Whether AG-UI 1.0 defines the role.
fn is_known_role(role: &str) -> bool {
    matches!(
        role,
        "user" | "assistant" | "system" | "developer" | "tool" | "reasoning" | "activity"
    )
}

/// The arguments of a call as JSON. A model API accepts only an object here.
fn call_args(call: &AgUiToolCall) -> Value {
    let text = call.function.arguments.trim();
    match serde_json::from_str::<Value>(text) {
        Ok(args @ Value::Object(_)) => args,
        _ => {
            if !text.is_empty() {
                tracing::warn!(
                    target: "paigasus::runtime_agentcore::agui",
                    call_id = ?call.id,
                    "the arguments of a tool call in the history are not a JSON object; \
                     the model gets an empty object"
                );
            }
            Value::Object(Map::new())
        }
    }
}

/// The text parts of a message content.
fn text_parts(content: Option<Value>, at: &str) -> Result<Vec<ContentPart>, Refusal> {
    let mut parts = content_parts(content, at)?;
    let before = parts.len();
    parts.retain(|p| matches!(p, ContentPart::Text { .. }));
    if parts.len() != before {
        warn_skipped(at, "a media part in a message that holds only text");
    }
    Ok(parts)
}

/// Convert a message content: a text, or a list of AG-UI content parts.
///
/// A part that core cannot carry is skipped with a warning. AG-UI 1.0 does not permit
/// a failed run because of such a part. A known part with a wrong value is malformed.
fn content_parts(content: Option<Value>, at: &str) -> Result<Vec<ContentPart>, Refusal> {
    let parts = match content {
        None => return Ok(Vec::new()),
        Some(Value::String(text)) => return Ok(vec![ContentPart::Text { text }]),
        Some(Value::Array(parts)) => parts,
        Some(_) => {
            return Err(Refusal::malformed(format!(
                "`{at}.content` must be a text or a list of content parts"
            )));
        }
    };
    let mut out = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let at = format!("{at}.content[{index}]");
        match text_field(part, "type", &at)? {
            "text" => out.push(ContentPart::Text {
                text: text_field(part, "text", &at)?.to_owned(),
            }),
            "image" => {
                out.extend(media_source(part, &at)?.map(|source| ContentPart::Image { source }))
            }
            "audio" => {
                out.extend(media_source(part, &at)?.map(|source| ContentPart::Audio { source }))
            }
            _ => warn_skipped(&at, "a part of a type that the agent cannot use"),
        }
    }
    Ok(out)
}

/// The source of a media part. `None` for a source that core cannot carry, for example
/// a file handle of a model vendor.
fn media_source(part: &Value, at: &str) -> Result<Option<MediaSource>, Refusal> {
    let at = format!("{at}.source");
    let source = part
        .get("source")
        .ok_or_else(|| Refusal::malformed(format!("`{at}` is missing")))?;
    Ok(match text_field(source, "type", &at)? {
        "data" => Some(MediaSource::Base64 {
            mime_type: text_field(source, "mimeType", &at)?.to_owned(),
            data: text_field(source, "value", &at)?.to_owned(),
        }),
        "url" => Some(MediaSource::Url {
            url: text_field(source, "value", &at)?.to_owned(),
        }),
        _ => {
            warn_skipped(&at, "a media source that the agent cannot use");
            None
        }
    })
}

/// A necessary text field of an object in the body.
fn text_field<'a>(object: &'a Value, name: &str, at: &str) -> Result<&'a str, Refusal> {
    object
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::malformed(format!("`{at}.{name}` must be a text")))
}

/// Log a content part that does not reach the model.
fn warn_skipped(at: &str, what: &str) {
    tracing::warn!(
        target: "paigasus::runtime_agentcore::agui",
        at,
        "skipped {what}"
    );
}

/// Constructors for the outbound AG-UI event frames.
///
/// Frames are `serde_json::Value` because they flow straight into the frame budget,
/// which works on `Value`; a typed enum would be converted right back.
pub(crate) mod event {
    use paigasus_helikon_core::PendingToolCall;
    use paigasus_helikon_runtime_axum::ServerError;
    use serde_json::{json, Value};

    /// `RUN_STARTED`, with the protocol version that this server speaks.
    ///
    /// `protocolVersion` is always the version of this server, never an echo of the
    /// version in the request.
    pub(crate) fn run_started(thread_id: &str, run_id: &str, parent_run_id: Option<&str>) -> Value {
        let mut frame = json!({
            "type": "RUN_STARTED",
            "threadId": thread_id,
            "runId": run_id,
            "protocolVersion": super::PROTOCOL_VERSION,
        });
        if let Some(parent) = parent_run_id {
            frame["parentRunId"] = Value::String(parent.to_owned());
        }
        frame
    }

    /// `RUN_FINISHED` of a run that completed. An absent `outcome` means success.
    pub(crate) fn run_finished(thread_id: &str, run_id: &str) -> Value {
        json!({"type": "RUN_FINISHED", "threadId": thread_id, "runId": run_id})
    }

    /// `RUN_FINISHED` of a run that the host stopped before it completed.
    ///
    /// AG-UI 1.0 does not permit a stopped run to look like a success.
    pub(crate) fn run_cancelled(thread_id: &str, run_id: &str) -> Value {
        json!({
            "type": "RUN_FINISHED",
            "threadId": thread_id,
            "runId": run_id,
            "outcome": {"type": "cancelled"},
        })
    }

    /// `RUN_FINISHED` of a run that waits for approvals.
    pub(crate) fn run_interrupted(thread_id: &str, run_id: &str, interrupts: Vec<Value>) -> Value {
        let mut frame = run_finished(thread_id, run_id);
        frame["outcome"] = json!({"type": "interrupt", "interrupts": interrupts});
        frame
    }

    /// One entry of `outcome.interrupts`, in the form of the Strands adapter 1.2.0.
    ///
    /// `ag-ui:tool-execution` tells the client that the server runs the tool, so the
    /// client must not make a tool result from the decision.
    ///
    /// `redacted` says that `call` does not show the real arguments or the real prompt.
    pub(crate) fn tool_approval(
        call: &PendingToolCall,
        tool_call_id: &str,
        redacted: bool,
        expires_at: &str,
    ) -> Value {
        let tool = call.tool();
        let message = match call.prompt().trim() {
            "" => format!("Approve call to {tool}?"),
            _ => call.prompt().to_owned(),
        };
        let mut interrupt = json!({
            "id": call.deferral_id(),
            "reason": "tool_call",
            "message": message,
            "toolCallId": tool_call_id,
            "responseSchema": {
                "type": "object",
                "properties": {"approved": {"type": "boolean"}},
                "required": ["approved"],
            },
            "expiresAt": expires_at,
            "metadata": {
                "tool_name": tool,
                "tool_input": call.args(),
                "ag-ui:tool-execution": "server",
            },
        });
        if redacted {
            interrupt["metadata"]["helikon:redacted"] = true.into();
        }
        interrupt
    }

    /// `RUN_ERROR`.
    // Called by `EventMapper::push` (src/agui/map.rs) for an in-stream
    // `AGENT_ERROR`, and by the AG-UI WebSocket endpoint (src/agui/ws.rs) for a
    // refused inbound frame or a session/context failure, neither of which closes the
    // connection. The SSE endpoint answers a refused request with an HTTP error.
    pub(crate) fn run_error(code: &str, message: &str) -> Value {
        json!({"type": "RUN_ERROR", "code": code, "message": message})
    }

    /// `RUN_ERROR` for a run that did not start because of a [`ServerError`]. The detail
    /// of a fault of the server goes only to the log.
    pub(crate) fn server_error(error: &ServerError) -> Value {
        match error {
            ServerError::BadRequest(_)
            | ServerError::Unauthorized(_)
            | ServerError::UnknownAgent(_) => run_error("INTERNAL_ERROR", &error.to_string()),
            _ => {
                tracing::error!(
                    target: "paigasus::runtime_agentcore::agui",
                    %error,
                    "a run did not start"
                );
                run_error("INTERNAL_ERROR", "internal error")
            }
        }
    }

    /// `STEP_STARTED`.
    // Called by `EventMapper::push` (src/agui/map.rs) when a turn opens.
    pub(crate) fn step_started(name: &str) -> Value {
        json!({"type": "STEP_STARTED", "stepName": name})
    }

    /// `STEP_FINISHED`.
    // Called by `EventMapper::push`/`finish` (src/agui/map.rs) when a turn closes.
    pub(crate) fn step_finished(name: &str) -> Value {
        json!({"type": "STEP_FINISHED", "stepName": name})
    }

    /// `TEXT_MESSAGE_START`.
    // Called by `EventMapper::push` (src/agui/map.rs) when a text block opens.
    pub(crate) fn text_message_start(message_id: &str) -> Value {
        json!({"type": "TEXT_MESSAGE_START", "messageId": message_id, "role": "assistant"})
    }

    /// `TEXT_MESSAGE_CONTENT`.
    // Called by `EventMapper::push` (src/agui/map.rs) per text delta.
    pub(crate) fn text_message_content(message_id: &str, delta: &str) -> Value {
        json!({"type": "TEXT_MESSAGE_CONTENT", "messageId": message_id, "delta": delta})
    }

    /// `TEXT_MESSAGE_END`.
    // Called by `EventMapper::push`/`finish` (src/agui/map.rs) when a text block
    // closes.
    pub(crate) fn text_message_end(message_id: &str) -> Value {
        json!({"type": "TEXT_MESSAGE_END", "messageId": message_id})
    }

    /// `REASONING_START`: opens a reasoning span.
    pub(crate) fn reasoning_start(message_id: &str) -> Value {
        json!({"type": "REASONING_START", "messageId": message_id})
    }

    /// `REASONING_MESSAGE_START`: opens the message in a reasoning span.
    pub(crate) fn reasoning_message_start(message_id: &str) -> Value {
        json!({"type": "REASONING_MESSAGE_START", "messageId": message_id, "role": "reasoning"})
    }

    /// `REASONING_MESSAGE_CONTENT`.
    pub(crate) fn reasoning_message_content(message_id: &str, delta: &str) -> Value {
        json!({"type": "REASONING_MESSAGE_CONTENT", "messageId": message_id, "delta": delta})
    }

    /// `REASONING_MESSAGE_END`.
    pub(crate) fn reasoning_message_end(message_id: &str) -> Value {
        json!({"type": "REASONING_MESSAGE_END", "messageId": message_id})
    }

    /// `REASONING_END`: closes a reasoning span.
    pub(crate) fn reasoning_end(message_id: &str) -> Value {
        json!({"type": "REASONING_END", "messageId": message_id})
    }

    /// `TOOL_CALL_START`.
    // Called by `EventMapper::push` (src/agui/map.rs) on the first delta for a
    // call id (or, absent any deltas, when a `ToolCallItem` synthesizes the
    // whole triple).
    ///
    /// `parentMessageId` is **omitted** when no message is open rather than emitted as
    /// `""`. A tool call can precede any assistant text, and AG-UI treats the field as
    /// optional; an empty string is a present-but-unresolvable reference, so a client
    /// resolving the parent by id would find nothing where absence would have told it
    /// there is no parent.
    pub(crate) fn tool_call_start(call_id: &str, name: &str, parent: &str) -> Value {
        let mut frame = json!({
            "type": "TOOL_CALL_START",
            "toolCallId": call_id,
            "toolCallName": name,
        });
        if !parent.is_empty() {
            frame["parentMessageId"] = Value::String(parent.to_owned());
        }
        frame
    }

    /// `TOOL_CALL_ARGS`.
    // Called by `EventMapper::push` (src/agui/map.rs) per tool-call argument
    // delta.
    pub(crate) fn tool_call_args(call_id: &str, delta: &str) -> Value {
        json!({"type": "TOOL_CALL_ARGS", "toolCallId": call_id, "delta": delta})
    }

    /// `TOOL_CALL_END`.
    // Called by `EventMapper::push` (src/agui/map.rs) once a tool-call item is
    // materialized.
    pub(crate) fn tool_call_end(call_id: &str) -> Value {
        json!({"type": "TOOL_CALL_END", "toolCallId": call_id})
    }

    /// `TOOL_CALL_RESULT`. The result is a message, so it has a `messageId` of its own.
    pub(crate) fn tool_call_result(message_id: &str, call_id: &str, content: &str) -> Value {
        json!({
            "type": "TOOL_CALL_RESULT",
            "messageId": message_id,
            "toolCallId": call_id,
            "content": content,
        })
    }

    /// `CUSTOM` — the escape hatch for Helikon events AG-UI has no native type for.
    // Called by `EventMapper::push` (src/agui/map.rs) for any `AgentEvent` with no
    // direct AG-UI equivalent, including unknown (`#[non_exhaustive]`) variants.
    pub(crate) fn custom(name: &str, value: Value) -> Value {
        json!({"type": "CUSTOM", "name": name, "value": value})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(rules: Rules, body: Value) -> Result<RunRequest, Refusal> {
        RunRequest::parse(body.to_string().as_bytes(), rules, false)
    }

    /// A valid 1.0 body with one more field.
    fn with_field(name: &str, value: Value) -> Value {
        let mut body = json!({
            "threadId": "t1",
            "runId": "r1",
            "messages": [{"id": "m1", "role": "user", "content": "hi"}],
        });
        body[name] = value;
        body
    }

    fn items(messages: Value) -> Vec<Item> {
        parse(Rules::Protocol, with_field("messages", messages))
            .unwrap()
            .input
            .messages
    }

    fn refusal(name: &str, value: Value) -> Refusal {
        parse(Rules::Protocol, with_field(name, value)).unwrap_err()
    }

    /// `Item` has no `PartialEq`, so compare the JSON forms.
    fn assert_items(got: &[Item], want: &[Item]) {
        assert_eq!(
            serde_json::to_value(got).unwrap(),
            serde_json::to_value(want).unwrap()
        );
    }

    fn text(text: &str) -> ContentPart {
        ContentPart::Text {
            text: text.to_owned(),
        }
    }

    #[test]
    fn the_documented_agentcore_body_runs_on_both_rule_sets() {
        for rules in [Rules::AgentCore, Rules::Protocol] {
            let request = parse(
                rules,
                json!({
                    "threadId": "thread-123",
                    "runId": "run-456",
                    "messages": [{"id": "msg-1", "role": "user", "content": "Hello, agent!"}],
                    "tools": [],
                    "context": [],
                    "state": {},
                    "forwardedProps": {}
                }),
            )
            .unwrap();
            assert_eq!(request.thread_id.as_deref(), Some("thread-123"));
            assert_eq!(request.run_id.as_deref(), Some("run-456"));
            assert_items(
                &request.input.messages,
                &[Item::UserMessage {
                    content: vec![text("Hello, agent!")],
                }],
            );
        }
    }

    #[test]
    fn a_missing_id_is_refused_only_by_the_protocol_rules() {
        let body = json!({"messages": [{"role": "user", "content": "hi"}]});
        assert!(parse(Rules::AgentCore, body.clone()).is_ok());
        assert_eq!(
            parse(Rules::Protocol, body).unwrap_err(),
            Refusal::malformed("`threadId` is missing")
        );
        for (name, expected) in [("threadId", "`threadId`"), ("runId", "`runId`")] {
            let refusal = refusal(name, Value::Null);
            assert_eq!(refusal.status, StatusCode::BAD_REQUEST);
            assert!(refusal.message.contains(expected), "{refusal:?}");
        }
        let refusal = refusal("messages", json!([{"role": "user", "content": "hi"}]));
        assert_eq!(refusal, Refusal::malformed("`messages[0].id` is missing"));
    }

    #[test]
    fn a_body_with_no_conversation_is_refused() {
        for rules in [Rules::AgentCore, Rules::Protocol] {
            assert_eq!(
                parse(rules, json!({"threadId": "t1", "runId": "r1"})).unwrap_err(),
                Refusal::malformed("`messages` is missing")
            );
            for messages in [
                json!([]),
                json!([{"id": "m1", "role": "system", "content": "be nice"}]),
                json!([{"id": "m1", "role": "user", "content": " "}]),
                json!([{"id": "m1", "role": "reasoning", "content": "hm"}]),
            ] {
                let refusal = parse(rules, with_field("messages", messages)).unwrap_err();
                assert_eq!(refusal.status, StatusCode::UNPROCESSABLE_ENTITY);
            }
        }
    }

    /// The body that `@copilotkit/core` 1.93.2 sends for an agent with no tools and no
    /// properties, recorded on 2026-12-28. Changed: the values of the ids. It always has
    /// a value in `forwardedProps`.
    #[test]
    fn the_body_of_copilotkit_runs() {
        let body = br#"{"threadId":"t-1","runId":"00000000-0000-4000-8000-000000000001","protocolVersion":"1.0","state":{},"messages":[{"id":"00000000-0000-4000-8000-000000000002","role":"user","content":"What is 2 + 3?"}],"tools":[],"context":[],"forwardedProps":{"__copilotkitRequestId":"00000000-0000-4000-8000-000000000003"}}"#;
        let request = RunRequest::parse(body, Rules::Protocol, false).unwrap();
        assert_eq!(request.input.messages.len(), 1);
    }

    /// Normal clients fill these fields, so a value must not stop the run. The model
    /// does not get it.
    #[test]
    fn a_field_that_the_agent_does_not_read_does_not_stop_the_run() {
        for (name, value) in [
            (
                "tools",
                json!([{"name": "confirm", "description": "Ask the user"}]),
            ),
            ("state", json!({"count": 1})),
            ("state", json!([1, 2])),
            ("forwardedProps", json!({"command": {}})),
        ] {
            let request = parse(Rules::Protocol, with_field(name, value)).unwrap();
            assert_items(
                &request.input.messages,
                &[Item::UserMessage {
                    content: vec![text("hi")],
                }],
            );
        }
    }

    /// The log gets names only: a value can be personal data.
    #[test]
    fn the_log_text_of_an_ignored_value_has_names_only() {
        assert_eq!(
            names_in("state", &json!({"b": "secret", "a": 1})),
            ["a", "b"]
        );
        assert_eq!(
            names_in(
                "tools",
                &json!([{"name": "confirm", "description": "secret"}, {"x": 1}])
            ),
            ["confirm"]
        );
        // In a list that is not `tools`, `name` is a value of the client.
        for field in ["state", "forwardedProps"] {
            assert!(names_in(field, &json!([{"name": "Alice"}])).is_empty());
            assert!(names_in(field, &json!("secret")).is_empty());
        }
    }

    /// An answer to an interrupt changes what the run must do, so the server refuses it.
    #[test]
    fn resume_accepts_an_empty_value_and_refuses_a_value() {
        for empty in [json!([]), Value::Null] {
            assert!(parse(Rules::Protocol, with_field("resume", empty)).is_ok());
        }
        let refusal = refusal(
            "resume",
            json!([{"interruptId": "i1", "status": "resolved"}]),
        );
        assert_eq!(refusal.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(refusal.message.contains("`resume`"), "{refusal:?}");
    }

    #[test]
    fn a_known_field_with_a_wrong_type_is_malformed() {
        for (name, value) in [
            ("threadId", json!(1)),
            ("parentRunId", json!({})),
            ("protocolVersion", json!(1.0)),
            ("messages", json!("hi")),
            ("tools", json!({})),
            ("context", json!([{"description": "no value"}])),
            ("resume", json!("yes")),
            (
                "messages",
                json!([{"id": "m1", "role": "user", "content": 1}]),
            ),
            (
                "messages",
                json!([{"id": "m1", "role": "user", "content": [{"type": "text"}]}]),
            ),
            (
                "messages",
                json!([{"id": "m1", "role": "user", "content": [{"type": "image"}]}]),
            ),
        ] {
            let refusal = refusal(name, value.clone());
            assert_eq!(refusal.status, StatusCode::BAD_REQUEST, "{name}: {value}");
        }
    }

    /// Only the client's own mistakes come back in detail.
    #[test]
    fn a_server_error_is_public_only_when_it_describes_the_request() {
        use paigasus_helikon_runtime_axum::ServerError;
        let secret = || "db.internal.example refused".to_owned();
        for error in [
            ServerError::Internal(secret()),
            ServerError::RunStart(secret()),
            ServerError::Unavailable(secret()),
        ] {
            assert_eq!(event::server_error(&error)["message"], "internal error");
        }
        let frame = event::server_error(&ServerError::BadRequest("no tenant".to_owned()));
        assert_eq!(frame["message"], "bad request: no tenant");
    }

    #[test]
    fn a_repeated_field_is_malformed() {
        let body = br#"{"threadId":"a","threadId":"b","runId":"r","messages":[]}"#;
        let refusal = RunRequest::parse(body, Rules::Protocol, false).unwrap_err();
        assert!(refusal.message.contains("duplicate field"), "{refusal:?}");
    }

    #[test]
    fn context_reaches_the_model_as_a_user_message() {
        let request = parse(
            Rules::Protocol,
            with_field(
                "context",
                json!([{"description": "The open page", "value": "/orders/7"}]),
            ),
        )
        .unwrap();
        assert_items(
            &request.input.messages[..1],
            &[Item::UserMessage {
                content: vec![text(
                    "Context from the application: The open page\n/orders/7",
                )],
            }],
        );
        assert_eq!(request.input.messages.len(), 2);
    }

    #[test]
    fn parent_run_id_and_versions_are_accepted() {
        let request = parse(
            Rules::Protocol,
            with_field("parentRunId", json!("parent-1")),
        )
        .unwrap();
        assert_eq!(request.parent_run_id.as_deref(), Some("parent-1"));
        for version in ["1.0", "1.7", "2.0", "draft"] {
            assert!(parse(
                Rules::Protocol,
                with_field("protocolVersion", json!(version))
            )
            .is_ok());
        }
    }

    #[test]
    fn unknown_fields_do_not_fail_the_request() {
        let request = parse(Rules::Protocol, with_field("thread_id", json!("other"))).unwrap();
        assert_eq!(request.thread_id.as_deref(), Some("t1"));
    }

    #[test]
    fn maps_roles_onto_items() {
        let messages = items(json!([
            {"id": "1", "role": "system", "content": "be nice"},
            {"id": "2", "role": "developer", "content": "be short"},
            {"id": "3", "role": "user", "content": "hi"},
            {"id": "4", "role": "assistant", "content": "hello"},
            {"id": "5", "role": "reasoning", "content": "hm"},
            {"id": "6", "role": "activity", "activityType": "PLAN", "content": {"a": 1}},
            {"id": "7", "role": "narrator", "content": "meanwhile"},
        ]));
        assert_items(
            &messages,
            &[
                Item::System {
                    content: vec![text("be nice")],
                },
                Item::System {
                    content: vec![text("be short")],
                },
                Item::UserMessage {
                    content: vec![text("hi")],
                },
                Item::AssistantMessage {
                    content: vec![text("hello")],
                    agent: None,
                },
            ],
        );
    }

    #[test]
    fn agentcore_messages_without_content_are_skipped() {
        let body = json!({"messages": [{"role": "user"}, {"role": "user", "content": "real"}]});
        let request = parse(Rules::AgentCore, body.clone()).unwrap();
        assert_eq!(request.input.messages.len(), 1);
    }

    #[test]
    fn content_parts_reach_the_model_and_unknown_parts_do_not_fail_the_request() {
        let messages = items(json!([{"id": "1", "role": "user", "content": [
            {"type": "text", "text": "look"},
            {"type": "image", "source": {"type": "data", "value": "QUJD", "mimeType": "image/png"}},
            {"type": "image", "source": {"type": "url", "value": "https://example.com/a.png"}},
            {"type": "audio", "source": {"type": "data", "value": "QUJD", "mimeType": "audio/wav"}},
            {"type": "image", "source": {"type": "file", "value": "file-1"}},
            {"type": "document", "source": {"type": "file", "value": "file-1"}},
            {"type": "hologram"},
        ]}]));
        assert_items(
            &messages,
            &[Item::UserMessage {
                content: vec![
                    text("look"),
                    ContentPart::Image {
                        source: MediaSource::Base64 {
                            mime_type: "image/png".to_owned(),
                            data: "QUJD".to_owned(),
                        },
                    },
                    ContentPart::Image {
                        source: MediaSource::Url {
                            url: "https://example.com/a.png".to_owned(),
                        },
                    },
                    ContentPart::Audio {
                        source: MediaSource::Base64 {
                            mime_type: "audio/wav".to_owned(),
                            data: "QUJD".to_owned(),
                        },
                    },
                ],
            }],
        );
    }

    fn call(id: &str, args: &str) -> Value {
        json!({"id": id, "type": "function", "function": {"name": "search", "arguments": args}})
    }

    fn call_item(id: &str, args: Value) -> Item {
        Item::ToolCall {
            call_id: id.to_owned(),
            name: "search".to_owned(),
            args,
        }
    }

    fn result_item(id: &str, content: Vec<ContentPart>) -> Item {
        Item::ToolResult {
            call_id: id.to_owned(),
            content,
        }
    }

    #[test]
    fn a_tool_round_of_the_history_reaches_the_model() {
        let request = parse(
            Rules::Protocol,
            with_field(
                "messages",
                json!([
                    {"id": "1", "role": "user", "content": "find it"},
                    {"id": "2", "role": "assistant", "content": "",
                     "toolCalls": [call("c1", r#"{"q":1}"#), call("c2", "")]},
                    {"id": "3", "role": "tool", "toolCallId": "c1", "content": "found"},
                    {"id": "4", "role": "tool", "toolCallId": "c2", "content": "", "error": "no net"},
                ]),
            ),
        )
        .unwrap();
        assert_items(
            &request.input.messages[1..],
            &[
                call_item("c1", json!({"q": 1})),
                call_item("c2", json!({})),
                result_item("c1", vec![text("found")]),
                result_item("c2", vec![text("Error: no net")]),
            ],
        );
        assert_eq!(
            request.tool_call_ids,
            HashSet::from(["c1".to_owned(), "c2".to_owned()])
        );
    }

    /// A cut stream leaves a call with no result at the client. The next run must work.
    #[test]
    fn a_call_with_no_result_gets_a_note_directly_after_its_calls() {
        let messages = items(json!([
            {"id": "1", "role": "assistant", "toolCalls": [call("c1", "{\"q\":"), call("c2", "{}")]},
            {"id": "2", "role": "tool", "toolCallId": "c2", "content": "ok"},
            {"id": "3", "role": "user", "content": "go on"},
        ]));
        assert_items(
            &messages,
            &[
                call_item("c1", json!({})),
                call_item("c2", json!({})),
                result_item("c1", vec![text(NO_RESULT_TEXT)]),
                result_item("c2", vec![text("ok")]),
                Item::UserMessage {
                    content: vec![text("go on")],
                },
            ],
        );
    }

    /// A model API refuses a user message or a new round between a call and its result.
    #[test]
    fn a_late_result_moves_to_its_call() {
        let messages = items(json!([
            {"id": "1", "role": "assistant", "toolCalls": [call("c1", "{}")]},
            {"id": "2", "role": "user", "content": "go on"},
            {"id": "3", "role": "assistant", "toolCalls": [call("c2", "{}")]},
            {"id": "4", "role": "tool", "toolCallId": "c1", "content": "late"},
        ]));
        assert_items(
            &messages,
            &[
                call_item("c1", json!({})),
                result_item("c1", vec![text("late")]),
                Item::UserMessage {
                    content: vec![text("go on")],
                },
                call_item("c2", json!({})),
                result_item("c2", vec![text(NO_RESULT_TEXT)]),
            ],
        );
    }

    /// Parallel branches can use one provider id, so the server itself can send two
    /// results for one call. The client then has both in its history.
    #[test]
    fn the_first_result_of_a_call_stays() {
        let messages = items(json!([
            {"id": "1", "role": "assistant", "toolCalls": [call("c1", "{}")]},
            {"id": "2", "role": "tool", "toolCallId": "c1", "content": "first"},
            {"id": "3", "role": "tool", "toolCallId": "c1", "content": "second"},
        ]));
        assert_items(
            &messages,
            &[
                call_item("c1", json!({})),
                result_item("c1", vec![text("first")]),
            ],
        );
    }

    #[test]
    fn context_comes_after_the_system_messages_of_the_client() {
        let mut body = with_field(
            "messages",
            json!([
                {"id": "1", "role": "system", "content": "be nice"},
                {"id": "2", "role": "developer", "content": "be short"},
                {"id": "3", "role": "user", "content": "hi"},
            ]),
        );
        body["context"] = json!([{"description": "page", "value": "/"}]);
        let messages = parse(Rules::Protocol, body).unwrap().input.messages;
        let system: Vec<bool> = messages
            .iter()
            .map(|i| matches!(i, Item::System { .. }))
            .collect();
        assert_eq!(system, [true, true, false, false]);
        assert!(format!("{:?}", messages[2]).contains("Context from the application"));
    }

    #[test]
    fn a_history_with_ambiguous_calls_is_refused() {
        let round =
            |id: &str| json!({"id": id, "role": "assistant", "toolCalls": [call("c1", "{}")]});
        let result =
            |id: &str| json!({"id": id, "role": "tool", "toolCallId": "c1", "content": "x"});
        for messages in [
            json!([result("1")]),
            json!([result("1"), round("2")]),
            json!([round("1"), result("2"), round("3")]),
        ] {
            let refusal = refusal("messages", messages);
            assert_eq!(refusal.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(refusal.message.contains("c1"), "{refusal:?}");
        }
        let refusal = refusal(
            "messages",
            json!([{"id": "1", "role": "tool", "content": "x"}]),
        );
        assert_eq!(refusal.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn run_started_declares_the_version_of_the_server() {
        let e = event::run_started("t1", "r1", None);
        assert_eq!(
            e,
            json!({"type": "RUN_STARTED", "threadId": "t1", "runId": "r1", "protocolVersion": "1.0"})
        );
        let e = event::run_started("t1", "r1", Some("r0"));
        assert_eq!(e["parentRunId"], "r0");
    }
}
