//! Echo agent behind one bearer value.
//!
//! The server reads the value from the file in `AGENT_BEARER_FILE` or, if that
//! variable is not set, from the variable `AGENT_BEARER`. With no value, the
//! program stops with an error.
//!
//! # Running
//!
//! ```text
//! AGENT_BEARER="$(openssl rand -hex 32)"; export AGENT_BEARER
//! cargo run -p paigasus-helikon-runtime-axum --example bearer_server
//! ```
//!
//! # curl examples
//!
//! ```text
//! curl http://localhost:8080/healthz
//! curl -i http://localhost:8080/agents
//! curl -H "Authorization: Bearer $AGENT_BEARER" http://localhost:8080/agents
//! ```

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt as _};
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, ContentPart, Item, RunContext, TokenUsage,
};
use paigasus_helikon_runtime_axum::{AgentServer, BearerAuth};

/// A minimal agent that echoes the caller's input back as an assistant message.
struct EchoAgent;

#[async_trait]
impl Agent<()> for EchoAgent {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "Echoes the caller's input back as an assistant message."
    }

    async fn run(
        &self,
        _ctx: RunContext<()>,
        input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        // Extract the last user message's text, falling back to a fixed string.
        let text = input
            .messages
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::UserMessage { content } => content.iter().find_map(|part| match part {
                    ContentPart::Text { text } => Some(text.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .unwrap_or_else(|| "echo".to_owned());

        let events = vec![
            AgentEvent::MessageOutput {
                item: Item::AssistantMessage {
                    content: vec![ContentPart::Text { text }],
                    agent: None,
                },
            },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ];
        Ok(stream::iter(events).boxed())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The `?` is important: with no value, the server must not start.
    let auth = match std::env::var_os("AGENT_BEARER_FILE") {
        Some(path) => BearerAuth::from_file(path)?,
        None => BearerAuth::from_env("AGENT_BEARER")?,
    };

    let server = AgentServer::<()>::builder()
        .with_default_context()
        .auth(Arc::new(auth))
        .agent(Arc::new(EchoAgent))
        .build()?;

    println!("Listening on http://127.0.0.1:8080");
    server.serve("127.0.0.1:8080").await?;
    Ok(())
}
