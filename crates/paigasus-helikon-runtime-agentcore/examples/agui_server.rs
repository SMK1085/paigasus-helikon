//! An agent that speaks **AG-UI 1.0** outside AgentCore, on a path of your choice. The
//! agent has one tool and an offline model, so it needs no key and no network.
//!
//! ```text
//! AGENT_BEARER="$(openssl rand -hex 32)"; export AGENT_BEARER
//! cargo run -p paigasus-helikon-runtime-agentcore --example agui_server --features ag-ui
//!
//! curl -s localhost:8080/healthz
//!
//! # The answer is an SSE stream of AG-UI events, with one call of the tool `add`.
//! curl -N -X POST localhost:8080/ag-ui -H "Authorization: Bearer $AGENT_BEARER" \
//!   -H 'content-type: application/json' -d '{
//!   "threadId": "thread-123",
//!   "runId": "run-456",
//!   "messages": [{"id": "msg-1", "role": "user", "content": "What is 2 + 3?"}]
//! }'
//! ```
//!
//! `agui_client.mjs` in this directory runs one turn with the official AG-UI client.
//!
//! # Register the agent
//!
//! A platform that calls external agents, such as paigasus, needs the URL of the AG-UI
//! path (`https://HOST/ag-ui`), the bearer value, and `/healthz` as the health path. The
//! example reads the value from the file in `AGENT_BEARER_FILE` or from the variable
//! `AGENT_BEARER`. With no value, it stops with an error.
//!
//! It listens on the loopback address by default. Give a different listen address as the
//! first argument, for example `0.0.0.0:8080` in a container. Use TLS in front of it.
//!
//! # AgentCore
//!
//! For AgentCore's `AG_UI` protocol, replace the last lines of `main` with
//! `server.serve_agui().await?`. It serves `POST /invocations`, `GET /ws` and
//! `GET /ping` on port 8080.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt as _};
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, LlmAgent, Model, ModelCapabilities,
    ModelError, ModelEvent, ModelRequest, Tool, ToolContext, ToolEffect, ToolError, ToolOutput,
};
use paigasus_helikon_runtime_agentcore::AgentCoreServer;
use paigasus_helikon_runtime_axum::BearerAuth;
use serde_json::{json, Value};

/// Takes the place of a real model: it calls `add` with the numbers in the last user
/// message, and then it says the result.
struct OfflineModel;

#[async_trait]
impl Model for OfflineModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        let events = match request.messages.last() {
            Some(Item::ToolResult { content, .. }) => vec![
                ModelEvent::TokenDelta {
                    text: "The sum is ".to_owned(),
                },
                ModelEvent::TokenDelta {
                    text: format!("{}.", text_of(content)),
                },
                ModelEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ],
            last => {
                let question = match last {
                    Some(Item::UserMessage { content }) => text_of(content),
                    _ => String::new(),
                };
                let numbers: Vec<i64> = question
                    .split(|c: char| !c.is_ascii_digit())
                    .filter_map(|n| n.parse().ok())
                    .collect();
                vec![
                    ModelEvent::TokenDelta {
                        text: "I add the numbers. ".to_owned(),
                    },
                    ModelEvent::ToolCallDelta {
                        call_id: "call_0".to_owned(),
                        name: Some("add".to_owned()),
                        args_delta: json!({"numbers": numbers}).to_string(),
                    },
                    ModelEvent::Finish {
                        reason: FinishReason::ToolCalls,
                    },
                ]
            }
        };
        Ok(stream::iter(events.into_iter().map(Ok))
            .take_until(cancel.cancelled_owned())
            .boxed())
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// The text parts of a message.
fn text_of(content: &[ContentPart]) -> String {
    content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Adds numbers.
struct Add {
    schema: Value,
}

#[async_trait]
impl Tool<()> for Add {
    fn name(&self) -> &str {
        "add"
    }

    fn description(&self) -> &str {
        "Adds whole numbers."
    }

    fn schema(&self) -> &Value {
        &self.schema
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn invoke(&self, _ctx: &ToolContext<()>, args: Value) -> Result<ToolOutput, ToolError> {
        let numbers = args["numbers"].as_array().into_iter().flatten();
        let sum = numbers
            .filter_map(Value::as_i64)
            .fold(0_i64, i64::saturating_add);
        Ok(ToolOutput::new(json!(sum)))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // The `?` is important: with no value, the server must not start.
    let auth = match std::env::var_os("AGENT_BEARER_FILE") {
        Some(path) => BearerAuth::from_file(path)?,
        None => BearerAuth::from_env("AGENT_BEARER")?,
    };

    let add = Add {
        schema: json!({
            "type": "object",
            "properties": {"numbers": {"type": "array", "items": {"type": "integer"}}},
            "required": ["numbers"],
        }),
    };
    let agent = LlmAgent::builder::<()>()
        .name("calculator")
        .description("Adds whole numbers.")
        .shared_model(Arc::new(OfflineModel))
        .shared_tool(Arc::new(add) as Arc<dyn Tool<()>>)
        .build();
    let server = AgentCoreServer::<()>::builder()
        .agent(Arc::new(agent))
        .with_default_context()
        .build()?;

    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:8080".to_owned());
    let listener = tokio::net::TcpListener::bind(&address).await?;
    tracing::info!("AG-UI at http://{}/ag-ui", listener.local_addr()?);
    let app = server.agui_route("/ag-ui").auth(Arc::new(auth)).router();
    axum::serve(listener, app).await?;
    Ok(())
}
