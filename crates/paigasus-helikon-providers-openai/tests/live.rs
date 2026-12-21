//! Live integration tests hit the real OpenAI API.
//!
//! Skipped silently if `OPENAI_API_KEY` is unset. Annotated `#[ignore]`
//! so `cargo test` doesn't run them by default; opt-in via
//! `cargo test -p paigasus-helikon-providers-openai -- --ignored`.
//!
//! Cost: a few cents per `cargo test --ignored` run, because the models use reasoning tokens.

use std::sync::Arc;

use futures_util::StreamExt;
use paigasus_helikon_core::{
    Agent, AgentEvent, AgentInput, CancellationToken, ContentPart, Item, LlmAgent, MemorySession,
    Model, ModelEvent, ModelRequest, ModelSettings, ResponseFormat, RunConfig, RunContext, Runner,
    Session, Tool, ToolChoice, ToolContext, ToolDef, ToolError, ToolOutput,
};
use paigasus_helikon_providers_openai::{OpenAiModel, OpenAiModelBuilder};
use paigasus_helikon_runtime_tokio::TokioRunner;

/// Starts a model builder for a model id.
type ModelMaker = fn(&str) -> OpenAiModelBuilder;

fn key_set() -> bool {
    std::env::var("OPENAI_API_KEY")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

fn user(text: &str) -> Item {
    Item::UserMessage {
        content: vec![ContentPart::Text {
            text: text.to_owned(),
        }],
    }
}

#[tokio::test]
#[ignore]
async fn chat_smoke() {
    if !key_set() {
        return;
    }
    let model = OpenAiModel::chat("gpt-5.4-mini").build().unwrap();
    let mut req = ModelRequest::new();
    req.messages = vec![user("Reply with the single word HELLO.")];
    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let events: Vec<_> = stream.collect().await;
    assert!(!events.is_empty(), "live API returned empty stream");
    assert!(events
        .iter()
        .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))));
}

#[tokio::test]
#[ignore]
async fn responses_smoke() {
    if !key_set() {
        return;
    }
    let model = OpenAiModel::responses("gpt-6-luna").build().unwrap();
    let mut req = ModelRequest::new();
    req.messages = vec![user("Reply with the single word HELLO.")];
    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let events: Vec<_> = stream.collect().await;
    assert!(events
        .iter()
        .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))));
}

/// An end-to-end pin against the live API for a zero-argument tool call.
///
/// `responses_tool_call_zero_args.txt` pins the 2026-08-22 capture as a frozen
/// fixture; this test re-drives the same shape against the real endpoint.
///
/// **What this test can no longer notice (final-review correction):** it was
/// originally framed as "if OpenAI ever elides the `{}` delta, this is where
/// it surfaces." That framing predates SMA-562's reconciliation logic. For
/// this real captured stream shape (which does carry a
/// `response.output_item.done`), it is the `output_item.done` arm — and, for
/// a stream lacking one, the `response.completed` sweep — that synthesises a
/// `ToolCallDelta` from the terminal item for any call that streamed no
/// argument deltas at all, so a live response *with* the `{}` delta and one
/// *without* it now produce
/// byte-identical `ModelEvent` sequences through the public API — the two
/// shapes are indistinguishable downstream of the translator, which is the
/// fix working as intended, not a gap. This test therefore cannot detect
/// OpenAI eliding the delta, and is also blind to a regression that deleted
/// the argument-delta emission path entirely (the reconciliation sweep would
/// silently cover for it). Its real value is pinning the end-to-end shape —
/// name, args and finish reason — against the live API, not distinguishing
/// which wire path produced it.
#[tokio::test]
#[ignore]
async fn responses_zero_arg_tool_streams_a_delta() {
    if !key_set() {
        return;
    }
    let model = OpenAiModel::responses("gpt-6-luna").build().unwrap();
    let mut req = ModelRequest::new();
    req.messages = vec![user("What time is it right now? Use the tool.")];
    req.tools = vec![ToolDef::new(
        "get_current_time",
        "Return the current server time. Takes no arguments.",
        serde_json::json!({"type": "object", "properties": {}}),
    )];
    // Force the call rather than relying on the prompt to persuade the model.
    // Without this the model may answer in prose and the assertions below fail
    // as a flake rather than as a real signal — and the 2026-08-22 capture this
    // test mirrors was taken with `tool_choice: "required"` for the same reason.
    let mut settings = ModelSettings::new();
    settings.tool_choice = Some(ToolChoice::Required);
    req.model_settings = settings;
    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let events: Vec<ModelEvent> = stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .map(|r| r.expect("live stream emitted Err"))
        .collect();

    let tool_call_deltas: Vec<&ModelEvent> = events
        .iter()
        .filter(|e| matches!(e, ModelEvent::ToolCallDelta { .. }))
        .collect();
    assert_eq!(
        tool_call_deltas.len(),
        1,
        "expected exactly one ToolCallDelta for a single zero-argument tool call; got {events:#?}"
    );
    match tool_call_deltas[0] {
        ModelEvent::ToolCallDelta {
            name, args_delta, ..
        } => {
            assert_eq!(name.as_deref(), Some("get_current_time"));
            assert_eq!(args_delta, "{}");
        }
        other => panic!("expected ToolCallDelta, got {other:?}"),
    }
    assert!(
        matches!(
            events.last(),
            Some(ModelEvent::Finish {
                reason: paigasus_helikon_core::FinishReason::ToolCalls
            })
        ),
        "expected a terminal Finish {{ ToolCalls }}; got {events:#?}"
    );
}

#[tokio::test]
#[ignore]
async fn chat_tool_call_round_trip() {
    if !key_set() {
        return;
    }
    let model = OpenAiModel::chat("gpt-5.4-mini").build().unwrap();
    let mut req = ModelRequest::new();
    req.messages = vec![user("Call the `ping` tool with no arguments.")];
    req.tools = vec![ToolDef::new(
        "ping",
        "Returns pong.",
        serde_json::json!({"type": "object", "properties": {}}),
    )];
    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let events: Vec<_> = stream.collect().await;
    let has_tool_call = events
        .iter()
        .any(|r| matches!(r, Ok(ModelEvent::ToolCallDelta { .. })));
    assert!(has_tool_call, "expected a tool-call delta, got {events:#?}");
}

#[tokio::test]
#[ignore]
async fn chat_structured_output_round_trip() {
    if !key_set() {
        return;
    }
    let model = OpenAiModel::chat("gpt-5.4-mini").build().unwrap();
    let schema = serde_json::json!({
        "type": "object",
        "properties": {"answer": {"type": "string"}},
    });
    let mut req = ModelRequest::new();
    req.messages = vec![user("What's the capital of France? Answer as JSON.")];
    let mut settings = ModelSettings::new();
    settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "Answer".to_owned(),
        schema,
        strict: true,
    });
    req.model_settings = settings;
    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let events: Vec<ModelEvent> = stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .map(|r| r.expect("live stream emitted Err"))
        .collect();

    let text: String = events
        .iter()
        .filter_map(|e| match e {
            ModelEvent::TokenDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let v: serde_json::Value = serde_json::from_str(&text).expect("response was not valid JSON");
    assert!(v.get("answer").is_some(), "missing `answer` key in: {v}");
}

#[tokio::test]
#[ignore]
async fn streaming_round_trip() {
    if !key_set() {
        return;
    }
    let model = OpenAiModel::chat("gpt-5.4-mini").build().unwrap();
    let mut req = ModelRequest::new();
    req.messages = vec![user("Count to 5.")];
    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let mut deltas = 0;
    let mut finishes = 0;
    let mut s = stream;
    while let Some(item) = s.next().await {
        match item {
            Ok(ModelEvent::TokenDelta { .. }) => deltas += 1,
            Ok(ModelEvent::Finish { .. }) => finishes += 1,
            _ => {}
        }
    }
    assert!(
        deltas > 1,
        "expected multiple TokenDelta events, got {deltas}"
    );
    assert_eq!(finishes, 1, "expected exactly one Finish event");
}

/// The typed final output of the agent test (SMA-956).
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct AccountBalance {
    amount: f64,
    currency: String,
}

/// A tool that always returns the same balance.
struct BalanceTool {
    schema: serde_json::Value,
}

#[async_trait::async_trait]
impl Tool<()> for BalanceTool {
    fn name(&self) -> &str {
        "get_balance"
    }
    fn description(&self) -> &str {
        "Get the current balance of the user's checking account"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(serde_json::json!("1234.56 USD")))
    }
}

/// SMA-956: a full agent run with an output type ends the finalizing turn with
/// a user message. Chat Completions and Responses must accept it.
#[tokio::test]
#[ignore]
async fn agent_with_output_type_finalizes() {
    if !key_set() {
        return;
    }
    const WITH_TOOL: &str = "What is my checking account balance?";
    const WITHOUT_TOOL: &str = "My statement shows a balance of 1234.56 USD. \
         Do not call a tool. State the balance in one sentence.";
    let mut failures: Vec<String> = Vec::new();
    let backends: [(&str, ModelMaker, &str); 2] = [
        ("openai-chat", |id| OpenAiModel::chat(id), "gpt-5.4-mini"),
        (
            "openai-responses",
            |id| OpenAiModel::responses(id),
            "gpt-6-luna",
        ),
    ];
    for (backend, make, model_id) in backends {
        for (prompt, wants_tool) in [(WITH_TOOL, true), (WITHOUT_TOOL, false)] {
            let agent = LlmAgent::builder::<()>()
                .name("balance")
                .model(make(model_id).build().unwrap())
                .instructions("You answer questions about a bank account.")
                .tool(BalanceTool {
                    schema: serde_json::json!({"type": "object", "properties": {}}),
                })
                .output_type::<AccountBalance>()
                .build();
            let events: Vec<AgentEvent> = agent
                .run(
                    RunContext::ephemeral(()),
                    AgentInput::from_user_text(prompt),
                )
                .await
                .expect("run starts")
                .collect()
                .await;
            let mut turns = 0;
            let mut tool_results = 0;
            let mut last = String::new();
            let mut problem: Option<String> = None;
            for ev in &events {
                match ev {
                    AgentEvent::RunFailed { error } => problem = Some(error.clone()),
                    AgentEvent::RepairStarted { .. } => problem = Some(format!("repair: {last}")),
                    AgentEvent::TurnStarted { .. } => turns += 1,
                    AgentEvent::ToolOutputItem { .. } => tool_results += 1,
                    AgentEvent::MessageOutput {
                        item: Item::AssistantMessage { content, .. },
                    } => {
                        last = content
                            .iter()
                            .filter_map(|p| match p {
                                ContentPart::Text { text } => Some(text.as_str()),
                                _ => None,
                            })
                            .collect();
                    }
                    _ => {}
                }
            }
            let problem = problem.or_else(|| match serde_json::from_str::<AccountBalance>(&last) {
                Ok(b) if (b.amount - 1234.56).abs() < 1e-9 && b.currency == "USD" => None,
                other => Some(format!("wrong output {other:?} from {last:?}")),
            });
            let problem = problem.or_else(|| {
                (turns < 2 || (tool_results > 0) != wants_tool)
                    .then(|| format!("wrong path: turns={turns} tool_results={tool_results}"))
            });
            println!(
                "[live] SMA-956 {backend} wants_tool={wants_tool} turns={turns} \
                 tool_results={tool_results}: {}",
                problem.as_deref().unwrap_or("ok")
            );
            if let Some(p) = problem {
                failures.push(format!("{backend} wants_tool={wants_tool}: {p}"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// SMA-968: the second turn of a session replays the first assistant text.
/// The Responses backend must accept that history.
#[tokio::test]
#[ignore]
async fn responses_two_user_turns() {
    if !key_set() {
        return;
    }
    let agent = LlmAgent::builder::<()>()
        .name("savings")
        .model(OpenAiModel::responses("gpt-6-luna").build().unwrap())
        .instructions("You answer short questions about the savings of the user.")
        .build();
    let session = Arc::new(MemorySession::new());
    let mut outputs: Vec<String> = Vec::new();
    for prompt in [
        "My monthly savings target is 250 EUR. Confirm it in one sentence.",
        "What is my monthly savings target?",
    ] {
        let result = TokioRunner
            .run(
                &agent,
                RunContext::ephemeral(()).with_session(session.clone() as Arc<dyn Session>),
                AgentInput::from_user_text(prompt),
                RunConfig::default(),
            )
            .await
            .unwrap_or_else(|e| panic!("openai-responses run failed on {prompt:?}: {e:?}"));
        outputs.push(result.final_output);
    }
    println!("[live] SMA-968 openai-responses two turns: {outputs:?}");
    assert!(
        !outputs[0].trim().is_empty(),
        "openai-responses: turn 1 gave no text"
    );
    assert!(
        outputs[1].contains("250"),
        "openai-responses: turn 2 does not contain 250: {:?}",
        outputs[1]
    );
}

/// SMA-968: the Responses backend replays an assistant text that sits in one
/// message with a tool call. The model must still read that text.
#[tokio::test]
#[ignore]
async fn responses_replays_text_with_tool_call() {
    if !key_set() {
        return;
    }
    let model = OpenAiModel::responses("gpt-6-luna").build().unwrap();
    let mut req = ModelRequest::new();
    req.messages = vec![
        user("What is my balance?"),
        Item::AssistantMessage {
            content: vec![
                ContentPart::Text {
                    text: "I check the balance. The reference number of this request is 48213."
                        .to_owned(),
                },
                ContentPart::ToolUse {
                    call_id: "call_1".to_owned(),
                    name: "get_balance".to_owned(),
                    args: serde_json::json!({}),
                },
            ],
            agent: None,
        },
        Item::ToolResult {
            call_id: "call_1".to_owned(),
            content: vec![ContentPart::Text {
                text: "1234.56 USD".to_owned(),
            }],
        },
        user("Which reference number did you give me? Reply with the number only."),
    ];
    req.tools = vec![ToolDef::new(
        "get_balance",
        "Get the current balance of the user's checking account",
        serde_json::json!({"type": "object", "properties": {}}),
    )];
    let mut settings = ModelSettings::new();
    settings.tool_choice = Some(ToolChoice::None);
    req.model_settings = settings;
    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let events: Vec<_> = stream.collect().await;
    assert!(
        events.iter().all(Result::is_ok),
        "openai-responses: stream held an error: {events:#?}"
    );
    let events: Vec<ModelEvent> = events.into_iter().map(Result::unwrap).collect();
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            ModelEvent::TokenDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    println!("[live] SMA-968 openai-responses replay text: {text:?}");
    assert!(
        text.contains("48213"),
        "openai-responses: answer does not contain 48213: {text:?}"
    );
    assert!(
        matches!(events.last(), Some(ModelEvent::Finish { .. })),
        "openai-responses: last event is not Finish: {events:#?}"
    );
}
