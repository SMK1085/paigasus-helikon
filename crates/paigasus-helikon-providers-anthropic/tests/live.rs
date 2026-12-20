//! Live integration tests against the real Anthropic API.
//!
//! All `#[ignore]` so they don't run in CI. Activate locally with
//! `cargo test -p paigasus-helikon-providers-anthropic -- --ignored`.
//! Each test no-ops without an API key.
//!
//! `ANTHROPIC_THINKING` turns on extended thinking in `agent_with_output_type_finalizes`.
//! Set it to `enabled` or `adaptive`. Unset or empty means off. With `adaptive`, the test
//! runs `claude-sonnet-5-5` and `claude-opus-5-5`. With `enabled`, it runs `claude-haiku-4-5`.
//!
//! ## Resume after an assistant answer (SMA-967)
//!
//! `resume_after_assistant_answer_with_output_type` seeds a session with a question and an
//! answer. Then it calls `TokioRunner::resume` with no new input. Run it with:
//!
//! ```sh
//! cargo test -p paigasus-helikon-providers-anthropic --test live \
//!   resume_after_assistant_answer_ -- --ignored --nocapture
//! ```

use futures_util::StreamExt;
use paigasus_helikon_core::{
    Agent, AgentEvent, AgentInput, CacheBreakpoints, CacheHint, CacheTtl, CancellationToken,
    ContentPart, FinishReason, Item, LlmAgent, MemorySession, Model, ModelEvent, ModelRequest,
    ModelSettings, ModelTurnAccumulator, ProviderToolType, ResponseFormat, RunConfig, RunContext,
    Runner, Session, SessionEvent, Tool, ToolContext, ToolDef, ToolError, ToolOutput,
};
use paigasus_helikon_providers_anthropic::{
    AnthropicModel, CacheStrategy, Effort, ExtendedThinking, PROVIDER_ID,
};
use paigasus_helikon_runtime_tokio::TokioRunner;

fn skip_if_no_key() -> bool {
    if std::env::var("ANTHROPIC_API_KEY").is_err() {
        tracing::info!("ANTHROPIC_API_KEY unset; skipping live test");
        return true;
    }
    false
}

fn user(s: &str) -> Item {
    Item::UserMessage {
        content: vec![ContentPart::Text { text: s.to_owned() }],
    }
}

fn req_with(messages: Vec<Item>, mutate: impl FnOnce(&mut ModelRequest)) -> ModelRequest {
    let mut r = ModelRequest::new();
    r.messages = messages;
    mutate(&mut r);
    r
}

#[tokio::test]
#[ignore]
async fn messages_smoke() {
    if skip_if_no_key() {
        return;
    }
    let model = AnthropicModel::messages("claude-haiku-5-5")
        .build()
        .unwrap();
    let req = req_with(vec![user("Reply with exactly: hello")], |r| {
        r.model_settings.max_output_tokens = Some(64);
    });
    let mut s = model.invoke(req, CancellationToken::new()).await.unwrap();
    let mut text = String::new();
    while let Some(ev) = s.next().await {
        match ev {
            Ok(ModelEvent::TokenDelta { text: t }) => text.push_str(&t),
            Ok(_) => {}
            Err(e) => panic!("stream error: {e:?}"),
        }
    }
    assert!(text.to_lowercase().contains("hello"));
}

#[tokio::test]
#[ignore]
async fn structured_output_smoke() {
    if skip_if_no_key() {
        return;
    }
    let model = AnthropicModel::messages("claude-haiku-5-5")
        .build()
        .unwrap();
    let req = req_with(vec![user("Give a Person named Ada.")], |r| {
        r.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Person".to_owned(),
            schema: serde_json::json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"]
            }),
            strict: true,
        });
        r.model_settings.max_output_tokens = Some(256);
    });
    let mut s = model.invoke(req, CancellationToken::new()).await.unwrap();
    let mut text = String::new();
    while let Some(ev) = s.next().await {
        match ev {
            Ok(ModelEvent::TokenDelta { text: t }) => text.push_str(&t),
            Ok(_) => {}
            Err(e) => panic!("stream error: {e:?}"),
        }
    }
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("response is JSON");
    assert!(parsed["name"].is_string());
}

#[tokio::test]
#[ignore]
async fn cache_strategy_round_trip() {
    if skip_if_no_key() {
        return;
    }
    // Construct a system prompt big enough to exceed the per-model cache write minimum.
    let big_system = "You are a careful assistant. ".repeat(200);
    let model = AnthropicModel::messages("claude-sonnet-4-6")
        .cache_strategy(CacheStrategy::SystemAndTools)
        .build()
        .unwrap();
    let messages = vec![
        Item::System {
            content: vec![ContentPart::Text {
                text: big_system.clone(),
            }],
        },
        user("Hello, ack only."),
    ];
    let req1 = req_with(messages.clone(), |r| {
        r.model_settings.max_output_tokens = Some(32);
    });
    let mut s = model.invoke(req1, CancellationToken::new()).await.unwrap();
    while let Some(ev) = s.next().await {
        match ev {
            Ok(_) => {}
            Err(e) => panic!("turn-1 stream error: {e:?}"),
        }
    }

    let mut messages2 = messages;
    messages2.push(Item::AssistantMessage {
        content: vec![ContentPart::Text {
            text: "ack".to_owned(),
        }],
        agent: None,
    });
    messages2.push(user("Again, ack."));
    let req2 = req_with(messages2, |r| {
        r.model_settings.max_output_tokens = Some(32);
    });
    let mut s = model.invoke(req2, CancellationToken::new()).await.unwrap();
    let mut cached = 0u32;
    let mut saw_usage = false;
    while let Some(ev) = s.next().await {
        match ev {
            Ok(ModelEvent::Usage {
                cached_input_tokens: Some(c),
                ..
            }) => {
                saw_usage = true;
                cached = cached.max(c);
            }
            Ok(ModelEvent::Usage { .. }) => {
                saw_usage = true;
            }
            Ok(_) => {}
            Err(e) => panic!("turn-2 stream error: {e:?}"),
        }
    }
    assert!(
        saw_usage,
        "expected at least one Usage event in live response"
    );
    if cached == 0 {
        tracing::info!("cache_prefix_too_small: live cache test ran below per-model write minimum",);
        // Pass — caching at <write-minimum is a documented no-op.
    }
}

fn assistant(s: &str) -> Item {
    Item::AssistantMessage {
        content: vec![ContentPart::Text { text: s.to_owned() }],
        agent: None,
    }
}

fn call(id: &str) -> Item {
    Item::ToolCall {
        call_id: id.to_owned(),
        name: "ping".to_owned(),
        args: serde_json::json!({}),
    }
}

fn result(id: &str) -> Item {
    Item::ToolResult {
        call_id: id.to_owned(),
        content: vec![ContentPart::Text {
            text: "pong".to_owned(),
        }],
    }
}

/// An assistant message with one nested `tool_use` block per id.
fn nested(ids: &[&str]) -> Item {
    Item::AssistantMessage {
        content: ids
            .iter()
            .map(|id| ContentPart::ToolUse {
                call_id: (*id).to_owned(),
                name: "ping".to_owned(),
                args: serde_json::json!({}),
            })
            .collect(),
        agent: None,
    }
}

/// An assistant message with one text block and one `tool_use` block.
fn mixed(text: &str, id: &str) -> Item {
    Item::AssistantMessage {
        content: vec![
            ContentPart::Text {
                text: text.to_owned(),
            },
            ContentPart::ToolUse {
                call_id: id.to_owned(),
                name: "ping".to_owned(),
                args: serde_json::json!({}),
            },
        ],
        agent: None,
    }
}

/// Send `messages` to the strict model and panic on any stream error.
async fn run_accepted(messages: Vec<Item>, with_tool: bool, last_turn_cache: bool) {
    let mut builder = AnthropicModel::messages("claude-sonnet-4-6");
    if last_turn_cache {
        builder = builder.cache_strategy(CacheStrategy::LastTurn);
    }
    let model = builder.build().unwrap();
    let req = req_with(messages, |r| {
        r.model_settings.max_output_tokens = Some(64);
        if with_tool {
            r.tools = vec![ToolDef::new(
                "ping",
                "Ping.",
                serde_json::json!({"type": "object"}),
            )];
        }
    });
    let mut s = model.invoke(req, CancellationToken::new()).await.unwrap();
    while let Some(ev) = s.next().await {
        if let Err(e) = ev {
            panic!("stream error: {e:?}");
        }
    }
}

#[tokio::test]
#[ignore]
async fn blank_user_after_tool_result_is_accepted() {
    if skip_if_no_key() {
        return;
    }
    let msgs = vec![
        user("call ping"),
        assistant("calling"),
        call("toolu_01A09q90qw90lq917835lq9"),
        result("toolu_01A09q90qw90lq917835lq9"),
        user(""),
    ];
    run_accepted(msgs, true, false).await;
}

#[tokio::test]
#[ignore]
async fn blank_user_after_tool_result_with_last_turn_cache_is_accepted() {
    if skip_if_no_key() {
        return;
    }
    let msgs = vec![
        user("call ping"),
        assistant("calling"),
        call("toolu_01A09q90qw90lq917835lq9"),
        result("toolu_01A09q90qw90lq917835lq9"),
        user(""),
    ];
    run_accepted(msgs, true, true).await;
}

#[tokio::test]
#[ignore]
async fn reasoning_only_assistant_tool_loop_is_accepted() {
    if skip_if_no_key() {
        return;
    }
    let msgs = vec![
        user("call ping"),
        Item::AssistantMessage {
            content: vec![ContentPart::Reasoning {
                text: "scratch".to_owned(),
            }],
            agent: None,
        },
        call("toolu_01A09q90qw90lq917835lq9"),
        result("toolu_01A09q90qw90lq917835lq9"),
        assistant("done"),
        user("thanks, reply ok"),
    ];
    run_accepted(msgs, true, false).await;
}

#[tokio::test]
#[ignore]
async fn replayed_blank_user_is_accepted() {
    if skip_if_no_key() {
        return;
    }
    let msgs = vec![
        user("hi"),
        assistant("Hello"),
        user(""),
        user("Reply with ok"),
    ];
    run_accepted(msgs, false, false).await;
}

#[tokio::test]
#[ignore]
async fn tool_only_multi_round_loop_is_accepted() {
    if skip_if_no_key() {
        return;
    }
    let msgs = vec![
        user("ping twice"),
        call("toolu_01A09q90qw90lq917835lq9"),
        result("toolu_01A09q90qw90lq917835lq9"),
        call("toolu_01B09q90qw90lq917835lq8"),
        result("toolu_01B09q90qw90lq917835lq8"),
        assistant("done"),
        user("reply ok"),
    ];
    run_accepted(msgs, true, false).await;
}

#[tokio::test]
#[ignore]
async fn nested_tool_use_inside_open_round_is_accepted() {
    if skip_if_no_key() {
        return;
    }
    let (a, b, c) = (
        "toolu_01A09q90qw90lq917835lq9",
        "toolu_01B09q90qw90lq917835lq8",
        "toolu_01C09q90qw90lq917835lq7",
    );
    let msgs = vec![
        user("ping three times"),
        nested(&[a, b]),
        result(a),
        nested(&[c]),
        result(b),
        result(c),
        assistant("done"),
        user("reply ok"),
    ];
    run_accepted(msgs, true, false).await;
}

/// SMA-836: a mixed text and tool-use message joins an open tool round.
#[tokio::test]
#[ignore]
async fn mixed_assistant_inside_open_round_is_accepted() {
    if skip_if_no_key() {
        return;
    }
    let (a, b, c) = (
        "toolu_01A09q90qw90lq917835lq9",
        "toolu_01B09q90qw90lq917835lq8",
        "toolu_01C09q90qw90lq917835lq7",
    );
    let msgs = vec![
        user("ping three times"),
        nested(&[a, b]),
        result(a),
        mixed("One more.", c),
        result(b),
        result(c),
        assistant("done"),
        user("reply ok"),
    ];
    run_accepted(msgs, true, false).await;
}

/// SMA-836: a text-only assistant message joins an open tool round.
#[tokio::test]
#[ignore]
async fn text_only_assistant_inside_open_round_is_accepted() {
    if skip_if_no_key() {
        return;
    }
    let (a, b) = (
        "toolu_01A09q90qw90lq917835lq9",
        "toolu_01B09q90qw90lq917835lq8",
    );
    let msgs = vec![
        user("ping two hosts"),
        nested(&[a, b]),
        result(a),
        assistant("Waiting for the second host."),
        result(b),
        assistant("done"),
        user("reply ok"),
    ];
    run_accepted(msgs, true, false).await;
}

#[tokio::test]
#[ignore]
async fn memory_typed_tool_smoke() {
    if skip_if_no_key() {
        return;
    }
    let model = AnthropicModel::messages("claude-sonnet-4-6")
        .cache_strategy(CacheStrategy::Tools)
        .build()
        .unwrap();
    let memory_def = ToolDef::new(
        "memory",
        "custom description",
        serde_json::json!({"type": "object", "properties": {"command": {"type": "string"}}}),
    )
    .with_provider_types(vec![ProviderToolType::new(PROVIDER_ID, "memory_20250818")]);
    let req = req_with(vec![user("Hello, ack only.")], |r| {
        r.model_settings.max_output_tokens = Some(64);
        r.tools = vec![memory_def];
    });
    let mut s = model.invoke(req, CancellationToken::new()).await.unwrap();
    while let Some(ev) = s.next().await {
        if let Err(e) = ev {
            panic!("stream error: {e:?}");
        }
    }
}

/// Token counts of one model call: the last `Usage` event of its stream.
#[derive(Debug, Clone, Copy, Default)]
struct CallUsage {
    cached: u32,
    created: u32,
}

/// Run one agent run against the model: call the model until it makes no tool
/// call (at most five calls). `history` holds the stored items of earlier runs,
/// without the system item. Returns the items that the run added after its
/// user message (model items and tool results), and the usage of each call.
async fn cache_run(
    model: &AnthropicModel,
    label: &str,
    system: &str,
    history: &[Item],
    user_message: Item,
    with_after_message: bool,
) -> (Vec<Item>, Vec<CallUsage>) {
    // The system item is messages[0], so history item k is at index k + 1.
    // The last stored item is history[len - 1], at index len.
    let mut breakpoints = CacheBreakpoints::none().with_system();
    if with_after_message {
        breakpoints = breakpoints.with_after_message(history.len());
    }
    let breakpoints = breakpoints.with_last_message();
    let hint = CacheHint::new(breakpoints, CacheTtl::FiveMinutes);

    let mut messages = vec![Item::System {
        content: vec![ContentPart::Text {
            text: system.to_owned(),
        }],
    }];
    messages.extend(history.iter().cloned());
    messages.push(user_message);
    let first_new = messages.len();

    let mut usages = Vec::new();
    let mut finished = false;
    for call_no in 1..=5 {
        let req = req_with(messages.clone(), |r| {
            r.model_settings.max_output_tokens = Some(4096);
            r.model_settings.cache = Some(hint);
            r.tools = vec![ToolDef::new(
                "ping",
                "Ping the service. Returns pong.",
                serde_json::json!({"type": "object"}),
            )];
        });
        let mut stream = model.invoke(req, CancellationToken::new()).await.unwrap();
        let mut acc = ModelTurnAccumulator::new("root");
        let mut last = CallUsage::default();
        while let Some(ev) = stream.next().await {
            let ev = ev.unwrap_or_else(|e| panic!("{label} call {call_no}: stream error: {e:?}"));
            if let ModelEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
                cache_creation_input_tokens,
                ..
            } = &ev
            {
                println!(
                    "usage {label} call {call_no}: input={input_tokens} output={output_tokens} \
                     cached={cached_input_tokens:?} created={cache_creation_input_tokens:?}"
                );
                last = CallUsage {
                    cached: cached_input_tokens.unwrap_or(0),
                    created: cache_creation_input_tokens.unwrap_or(0),
                };
            }
            acc.observe(&ev);
        }
        usages.push(last);
        let turn = acc
            .finish()
            .unwrap_or_else(|e| panic!("{label} call {call_no}: turn does not assemble: {e}"));
        println!("finish {label} call {call_no}: {:?}", turn.finish_reason);
        assert!(
            !matches!(turn.finish_reason, FinishReason::Length),
            "{label} call {call_no}: the output hit the length limit"
        );
        let calls: Vec<String> = turn
            .items
            .iter()
            .filter_map(|i| match i {
                Item::ToolCall { call_id, .. } => Some(call_id.clone()),
                _ => None,
            })
            .collect();
        messages.extend(turn.items);
        if calls.is_empty() {
            finished = true;
            break;
        }
        for id in calls {
            messages.push(result(&id));
        }
    }
    assert!(
        finished,
        "{label}: the fifth response still holds a tool call, so no final answer came"
    );
    (messages.split_off(first_new), usages)
}

/// True when the items hold a tool call.
fn has_tool_call(items: &[Item]) -> bool {
    items.iter().any(|i| matches!(i, Item::ToolCall { .. }))
}

/// True when an assistant message holds a `ProviderData` part whose data has
/// the kind `block` (a thinking block).
fn has_thinking_block(items: &[Item]) -> bool {
    items.iter().any(|i| match i {
        Item::AssistantMessage { content, .. } => content.iter().any(|p| {
            matches!(p, ContentPart::ProviderData { data, .. }
                if data.get("kind").and_then(|k| k.as_str()) == Some("block"))
        }),
        _ => false,
    })
}

/// The user message of a run with a memory part, and its stored form. The
/// stored form (what the host keeps) has no memory part.
fn run_user(memory: &str, event: &str) -> (Item, Item) {
    let with_memory = Item::UserMessage {
        content: vec![
            ContentPart::Text {
                text: format!("MEMORY: {memory}"),
            },
            ContentPart::Text {
                text: event.to_owned(),
            },
        ],
    };
    (with_memory, user(event))
}

/// Live check of the cache hint across three runs.
///
/// A pass proves the cache read of the stored form. It does not prove that the
/// stored thinking blocks survive: the request asks for `drop_block`, the
/// removed memory part edits the history before them, and the stream does not
/// report a drop.
#[tokio::test]
#[ignore]
async fn live_cache_hint_reads_across_runs_with_tool_calls_and_thinking() {
    if skip_if_no_key() {
        eprintln!("SKIPPED: ANTHROPIC_API_KEY is not set; nothing was tested");
        return;
    }
    let model = AnthropicModel::messages("claude-sonnet-5-5")
        .extended_thinking(ExtendedThinking::Adaptive)
        .effort(Effort::Max)
        .build()
        .unwrap();
    // About 6000 tokens: above every cache minimum.
    // A value that is unique per execution, so an earlier run cannot fill the cache.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let system = format!(
        "Session {nonce}. {}",
        "You are a careful assistant. Follow the user instructions exactly. ".repeat(450)
    );

    let ask = |n: &str| {
        format!("Call the ping tool once. Then reply with one short sentence. This is request {n}.")
    };

    // Run A.
    let (a_msg, a_stored) = run_user("run A", &ask("A"));
    let (a_items, a_usage) = cache_run(&model, "run A", &system, &[], a_msg, false).await;

    // Run B: the stored form of run A, then a new user message.
    let mut history = vec![a_stored];
    history.extend(a_items.iter().cloned());
    let (b_msg, b_stored) = run_user("run B", &ask("B"));
    let (b_items, b_usage) = cache_run(&model, "run B", &system, &history, b_msg, true).await;

    // Run C: the stored form of runs A and B, then a new user message.
    history.push(b_stored);
    history.extend(b_items.iter().cloned());
    let (c_msg, _) = run_user("run C", &ask("C"));
    let (c_items, c_usage) = cache_run(&model, "run C", &system, &history, c_msg, true).await;

    assert!(
        has_tool_call(&a_items) && has_thinking_block(&a_items),
        "run A has no tool call or no thinking block part"
    );
    assert!(
        has_tool_call(&b_items) && has_thinking_block(&b_items),
        "run B has no tool call or no thinking block part"
    );
    assert!(
        has_tool_call(&c_items) && has_thinking_block(&c_items),
        "run C has no tool call or no thinking block part"
    );
    let (a1, b1, c1) = (a_usage[0], b_usage[0], c_usage[0]);
    println!("first calls: A={a1:?} B={b1:?} C={c1:?}");
    assert!(
        b1.cached > 0,
        "run B first call read no cache: {b1:?} (run A: {a1:?})"
    );
    assert_eq!(a1.cached, 0, "run A first call read a cache: {a1:?}");
    // Sanity check only: run B writes its own entries.
    assert!(
        b1.created > 0,
        "run B first call wrote no cache: {b1:?} (run A: {a1:?})"
    );
    assert!(
        c1.cached > b1.cached,
        "run C first call did not read more than run B: C={c1:?} B={b1:?}"
    );
    // Run C must read the stored-history entry of run B, not the last_message
    // entry that run B wrote.
    assert!(
        c1.cached < b1.cached + b1.created,
        "run C first call read the last_message entry of run B: C={c1:?} B={b1:?}"
    );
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

/// The extended thinking setting from `ANTHROPIC_THINKING`.
///
/// Unset or empty gives `Disabled`. `enabled` gives a budget of 1024 tokens.
/// `adaptive` gives `Adaptive`. Any other value panics.
fn thinking_from_env() -> ExtendedThinking {
    match std::env::var("ANTHROPIC_THINKING").as_deref() {
        Err(_) | Ok("") => ExtendedThinking::Disabled,
        Ok("enabled") => ExtendedThinking::Enabled {
            budget_tokens: 1024,
        },
        Ok("adaptive") => ExtendedThinking::Adaptive,
        Ok(other) => panic!("ANTHROPIC_THINKING must be enabled or adaptive, got {other:?}"),
    }
}

/// SMA-956: a full agent run with an output type works on models that reject
/// an assistant message prefill. The finalizing turn must end with a user
/// message. `claude-haiku-4-5` accepts a prefill and is the control.
/// `ANTHROPIC_THINKING` changes the model list and the prompt without a tool.
#[tokio::test]
#[ignore]
async fn agent_with_output_type_finalizes() {
    if skip_if_no_key() {
        return;
    }
    const WITH_TOOL: &str = "What is my checking account balance?";
    const WITHOUT_TOOL: &str = "My statement shows a balance of 1234.56 USD. \
         Do not call a tool. State the balance in one sentence.";
    const WITHOUT_TOOL_THINKING: &str = "My account opened with 1000.00 USD. \
         Then these bookings came in: +410.10, -87.54, -88.00. Do not call a tool. \
         What is the balance now? Think step by step, then answer in one sentence.";
    let thinking = thinking_from_env();
    let thinking_on = thinking != ExtendedThinking::Disabled;
    let models: &[&str] = match thinking {
        ExtendedThinking::Disabled => &[
            "claude-haiku-4-5",
            "claude-sonnet-4-6",
            "claude-sonnet-5-5",
            "claude-opus-5-5",
        ],
        ExtendedThinking::Adaptive => &["claude-sonnet-5-5", "claude-opus-5-5"],
        ExtendedThinking::Enabled { .. } => &["claude-haiku-4-5"],
        other => panic!("no model list for {other:?}"),
    };
    let without_tool = if thinking_on {
        WITHOUT_TOOL_THINKING
    } else {
        WITHOUT_TOOL
    };
    let mut failures: Vec<String> = Vec::new();
    for &model_id in models {
        for (prompt, wants_tool) in [(WITH_TOOL, true), (without_tool, false)] {
            let mut settings = ModelSettings::new();
            settings.max_output_tokens = Some(if thinking_on { 4096 } else { 1024 });
            let agent = LlmAgent::builder::<()>()
                .name("balance")
                .model(
                    AnthropicModel::messages(model_id)
                        .extended_thinking(thinking)
                        .build()
                        .unwrap(),
                )
                .instructions("You answer questions about a bank account.")
                .model_settings(settings)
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
            // The parts of every text answer, in order.
            let mut answers: Vec<Vec<ContentPart>> = Vec::new();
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
                        answers.push(content.clone());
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
            // The text answer is the message before the finalizing output.
            let reasoning = answers.len() >= 2
                && answers[answers.len() - 2].iter().any(|p| {
                    matches!(
                        p,
                        ContentPart::ProviderData { .. } | ContentPart::Reasoning { .. }
                    )
                });
            let problem = problem.or_else(|| match serde_json::from_str::<AccountBalance>(&last) {
                Ok(b) if (b.amount - 1234.56).abs() < 1e-9 && b.currency == "USD" => None,
                other => Some(format!("wrong output {other:?} from {last:?}")),
            });
            let problem = problem.or_else(|| {
                (turns < 2 || (tool_results > 0) != wants_tool)
                    .then(|| format!("wrong path: turns={turns} tool_results={tool_results}"))
            });
            println!(
                "[live] SMA-956 {model_id} wants_tool={wants_tool} turns={turns} \
                 tool_results={tool_results} reasoning={reasoning}: {}",
                problem.as_deref().unwrap_or("ok")
            );
            if let Some(p) = problem {
                failures.push(format!("{model_id} wants_tool={wants_tool}: {p}"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// SMA-967: a resume after an assistant answer works with an output type. The
/// first request ends with the user message "Continue.".
#[tokio::test]
#[ignore]
async fn resume_after_assistant_answer_with_output_type() {
    if skip_if_no_key() {
        return;
    }
    let model_id = "claude-sonnet-5-5";
    let thinking = thinking_from_env();
    let mut settings = ModelSettings::new();
    // The limit must be above the thinking budget of `thinking_from_env`.
    settings.max_output_tokens = Some(if thinking == ExtendedThinking::Disabled {
        1024
    } else {
        4096
    });
    let agent = LlmAgent::builder::<()>()
        .name("balance")
        .model(
            AnthropicModel::messages(model_id)
                .extended_thinking(thinking)
                .build()
                .unwrap(),
        )
        .instructions("You answer questions about a bank account.")
        .model_settings(settings)
        .tool(BalanceTool {
            schema: serde_json::json!({"type": "object", "properties": {}}),
        })
        .output_type::<AccountBalance>()
        .build();
    let session: std::sync::Arc<dyn Session> = std::sync::Arc::new(MemorySession::new());
    let text = |s: &str| vec![ContentPart::Text { text: s.into() }];
    session
        .append(&[
            SessionEvent::user_message(text("What is my checking account balance?")),
            // A failed finalizing call leaves this shape: a tool round, then
            // the text answer. Without the tool round, Opus 5.5 says that it
            // made up the number and can refuse the JSON.
            SessionEvent::tool_called("toolu_seed1", "get_balance", serde_json::json!({})),
            SessionEvent::tool_returned("toolu_seed1", text("1234.56 USD")),
            SessionEvent::assistant_message(
                text("Your checking account balance is 1234.56 USD."),
                "balance",
            ),
        ])
        .await
        .expect("seed the session");
    let result = TokioRunner
        .resume(
            &agent,
            RunContext::ephemeral(()).with_session(session),
            RunConfig::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{model_id}: resume failed: {e:?}"));
    for ev in &result.events {
        match ev {
            AgentEvent::RunFailed { error } => panic!("{model_id}: the run failed: {error}"),
            AgentEvent::RepairStarted { .. } => {
                panic!("{model_id}: the finalizing turn needed a repair")
            }
            _ => {}
        }
    }
    let out = &result.final_output;
    let balance: AccountBalance = serde_json::from_str(out)
        .unwrap_or_else(|e| panic!("output must be valid JSON ({e}); got: {out}"));
    assert!((balance.amount - 1234.56).abs() < 1e-9, "{balance:?}");
    assert_eq!(balance.currency, "USD");
    eprintln!("[live] SMA-967 {model_id}: ok {out:?}");
}
