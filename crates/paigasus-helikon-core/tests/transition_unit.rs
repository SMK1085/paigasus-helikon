//! Pure-function unit tests on `transition(...)`. No tokio, no async,
//! no IO. Locks SMA-314's state-machine determinism guarantees.

use paigasus_helikon_core::{
    transition, AgentError, AgentEvent, ContentPart, FinishReason, HandoffDef, Item, LoopState,
    ModelSettings, NextAction, OutputType, PendingToolCall, ResponseFormat, TokenUsage,
    ToolCallOutcome, ToolCallRequest, ToolChoice, ToolDef, TransitionCtx, TransitionInput,
};

/// Minimal schema struct for structured-output tests.
#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Answer {
    #[allow(dead_code)]
    value: u32,
}

macro_rules! assert_matches {
    ($expr:expr, $pat:pat $(,)?) => {
        let val = $expr;
        match val {
            $pat => {}
            other => panic!(
                "assertion failed: {other:?} does not match {}",
                stringify!($pat)
            ),
        }
    };
}

/// One registered tool, so a tool call reaches the fan-out (SMA-903).
fn one_tool() -> &'static [ToolDef] {
    static TOOLS: std::sync::OnceLock<Vec<ToolDef>> = std::sync::OnceLock::new();
    TOOLS.get_or_init(|| vec![ToolDef::new("search", "test tool", serde_json::json!({}))])
}

fn ctx_with<'a>(
    max_turns: u32,
    conversation: &'a [Item],
    settings: &'a ModelSettings,
) -> TransitionCtx<'a> {
    TransitionCtx {
        tools: one_tool(),
        model_settings: settings,
        max_turns,
        conversation,
        output: None,
        handoffs: &[],
    }
}

#[test]
fn start_seeds_turn_zero_and_emits_call_model() {
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let user_msg = Item::UserMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
    };
    let conversation = vec![user_msg.clone()];
    let input = TransitionInput::Start {
        messages: vec![user_msg],
    };
    let settings = ModelSettings::new();

    let outcome = transition(&state, input, &ctx_with(16, &conversation, &settings));

    assert_matches!(outcome.next_state, LoopState::CallingModel { turn: 0, .. });
    assert_matches!(outcome.next_action, NextAction::CallModel { .. });
    assert_eq!(outcome.events.len(), 1);
    assert_matches!(&outcome.events[0], AgentEvent::TurnStarted { turn: 0 });
}

#[test]
fn model_response_without_tool_calls_terminates() {
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let assistant = Item::AssistantMessage {
        content: vec![ContentPart::Text {
            text: "hello".into(),
        }],
        agent: Some("test".into()),
    };
    let conversation = vec![];
    let settings = ModelSettings::new();
    let input = TransitionInput::ModelResponse {
        items: vec![assistant.clone()],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
    };

    let outcome = transition(&state, input, &ctx_with(16, &conversation, &settings));

    assert_matches!(outcome.next_state, LoopState::Done(_));
    assert_matches!(outcome.next_action, NextAction::Terminate);
    // Expected events: ModelUsage, MessageOutput { item: AssistantMessage }, RunCompleted { .. }.
    assert_eq!(outcome.events.len(), 3);
    assert_matches!(&outcome.events[0], AgentEvent::ModelUsage { .. });
    assert_matches!(&outcome.events[1], AgentEvent::MessageOutput { .. });
    assert_matches!(&outcome.events[2], AgentEvent::RunCompleted { .. });
}

#[test]
fn model_response_with_tool_calls_fans_out() {
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let assistant = Item::AssistantMessage {
        content: vec![ContentPart::Text {
            text: "calling tools".into(),
        }],
        agent: Some("test".into()),
    };
    let call_a = Item::ToolCall {
        call_id: "1".into(),
        name: "a".into(),
        args: serde_json::json!({}),
    };
    let call_b = Item::ToolCall {
        call_id: "2".into(),
        name: "b".into(),
        args: serde_json::json!({}),
    };
    let conversation = vec![];
    let settings = ModelSettings::new();
    let input = TransitionInput::ModelResponse {
        items: vec![assistant, call_a, call_b],
        usage: paigasus_helikon_core::TokenUsage::default(),
        finish_reason: paigasus_helikon_core::FinishReason::ToolCalls,
    };

    let outcome = transition(&state, input, &ctx_with(16, &conversation, &settings));

    match outcome.next_state {
        LoopState::ExecutingTools {
            ref calls, turn, ..
        } => {
            assert_eq!(calls.len(), 2);
            assert_eq!(turn, 0);
        }
        other => panic!("expected ExecutingTools, got {other:?}"),
    }
    match outcome.next_action {
        NextAction::ExecuteTools { ref calls } => assert_eq!(calls.len(), 2),
        ref other => panic!("expected ExecuteTools, got {other:?}"),
    }
    // Expected events: ModelUsage, MessageOutput, ToolCallItem, ToolCallItem.
    assert_eq!(outcome.events.len(), 4);
    assert_matches!(&outcome.events[0], AgentEvent::ModelUsage { .. });
    assert_matches!(&outcome.events[1], AgentEvent::MessageOutput { .. });
    assert_matches!(&outcome.events[2], AgentEvent::ToolCallItem { .. });
    assert_matches!(&outcome.events[3], AgentEvent::ToolCallItem { .. });
}

#[test]
fn tool_results_advance_to_next_call_model() {
    let calls = vec![
        ToolCallRequest {
            call_id: "1".into(),
            name: "a".into(),
            args: serde_json::json!({}),
        },
        ToolCallRequest {
            call_id: "2".into(),
            name: "b".into(),
            args: serde_json::json!({}),
        },
    ];
    let state = LoopState::ExecutingTools {
        calls: calls.clone(),
        turn: 0,
        usage: TokenUsage::default(),
    };
    let outcomes = vec![
        ToolCallOutcome {
            call_id: "1".into(),
            result: Ok(vec![ContentPart::Text {
                text: "ok-a".into(),
            }]),
        },
        ToolCallOutcome {
            call_id: "2".into(),
            result: Ok(vec![ContentPart::Text {
                text: "ok-b".into(),
            }]),
        },
    ];
    let conversation = vec![];
    let settings = ModelSettings::new();
    let input = TransitionInput::ToolResults { outcomes };

    let outcome = transition(&state, input, &ctx_with(16, &conversation, &settings));

    assert_matches!(outcome.next_state, LoopState::CallingModel { turn: 1, .. });
    assert_matches!(outcome.next_action, NextAction::CallModel { .. });
    // Expected: ToolOutputItem × 2 + TurnStarted { turn: 1 }
    assert_eq!(outcome.events.len(), 3);
    assert_matches!(&outcome.events[0], AgentEvent::ToolOutputItem { .. });
    assert_matches!(&outcome.events[1], AgentEvent::ToolOutputItem { .. });
    assert_matches!(&outcome.events[2], AgentEvent::TurnStarted { turn: 1 });
}

#[test]
fn tool_results_batch_ends_with_turn_started() {
    // The turn-boundary checkpoint in the driver depends on this order:
    // every ToolOutputItem first, TurnStarted last.
    let calls = vec![
        ToolCallRequest {
            call_id: "1".into(),
            name: "a".into(),
            args: serde_json::json!({}),
        },
        ToolCallRequest {
            call_id: "2".into(),
            name: "b".into(),
            args: serde_json::json!({}),
        },
    ];
    let state = LoopState::ExecutingTools {
        calls,
        turn: 0,
        usage: TokenUsage::default(),
    };
    let outcomes = ["1", "2"]
        .into_iter()
        .map(|id| ToolCallOutcome {
            call_id: id.into(),
            result: Ok(vec![ContentPart::Text { text: "ok".into() }]),
        })
        .collect();
    let conversation = vec![];
    let settings = ModelSettings::new();
    let outcome = transition(
        &state,
        TransitionInput::ToolResults { outcomes },
        &ctx_with(5, &conversation, &settings),
    );
    assert_matches!(outcome.next_action, NextAction::CallModel { .. });
    assert_eq!(outcome.events.len(), 3);
    assert_matches!(&outcome.events[0], AgentEvent::ToolOutputItem { .. });
    assert_matches!(&outcome.events[1], AgentEvent::ToolOutputItem { .. });
    assert_matches!(&outcome.events[2], AgentEvent::TurnStarted { turn: 1 });
}

#[test]
fn calling_model_at_max_turns_fails() {
    let max_turns = 4;
    let state = LoopState::CallingModel {
        turn: max_turns,
        usage: TokenUsage::default(),
    };
    let conversation = vec![];
    let settings = ModelSettings::new();
    let input = TransitionInput::Start { messages: vec![] };

    let outcome = transition(
        &state,
        input,
        &ctx_with(max_turns, &conversation, &settings),
    );

    match outcome.next_state {
        LoopState::Failed(paigasus_helikon_core::AgentError::MaxTurnsExceeded(n)) => {
            assert_eq!(n, max_turns);
        }
        other => panic!("expected Failed(MaxTurnsExceeded), got {other:?}"),
    }
    assert_matches!(outcome.next_action, NextAction::Terminate);
    assert_eq!(outcome.events.len(), 1);
    assert_matches!(&outcome.events[0], AgentEvent::RunFailed { .. });
}

#[test]
fn compacting_surfaces_not_implemented() {
    let state = LoopState::Compacting;
    let conversation = vec![];
    let settings = ModelSettings::new();
    let outcome = transition(
        &state,
        TransitionInput::Start { messages: vec![] },
        &ctx_with(16, &conversation, &settings),
    );

    match outcome.next_state {
        LoopState::Failed(paigasus_helikon_core::AgentError::NotImplemented { feature }) => {
            assert_eq!(feature, "compaction");
        }
        other => panic!("expected Failed(NotImplemented), got {other:?}"),
    }
    assert_matches!(outcome.next_action, NextAction::Terminate);
}

#[test]
fn needs_approval_is_terminal() {
    let state = LoopState::NeedsApproval { pending: vec![] };
    let conversation = vec![];
    let settings = ModelSettings::new();
    let outcome = transition(
        &state,
        TransitionInput::Start { messages: vec![] },
        &ctx_with(16, &conversation, &settings),
    );

    assert_matches!(
        outcome.next_state,
        LoopState::Failed(paigasus_helikon_core::AgentError::Other(_))
    );
    assert_matches!(outcome.next_action, NextAction::Terminate);
}

#[test]
fn tool_results_with_deferrals_emits_approval_then_run_deferred() {
    let calls = vec![
        ToolCallRequest {
            call_id: "a".into(),
            name: "tool_a".into(),
            args: serde_json::json!({}),
        },
        ToolCallRequest {
            call_id: "b".into(),
            name: "tool_b".into(),
            args: serde_json::json!({"x": 1}),
        },
    ];
    let mut usage = TokenUsage::default();
    usage.input_tokens = 5;
    // turn 15 of 16: a plain ToolResults would trip MaxTurnsExceeded here.
    let state = LoopState::ExecutingTools {
        calls,
        turn: 15,
        usage,
    };
    let outcomes = vec![ToolCallOutcome {
        call_id: "a".into(),
        result: Ok(vec![ContentPart::Text {
            text: "ok-a".into(),
        }]),
    }];
    let deferred = vec![PendingToolCall::new(
        "d-1",
        "b",
        "tool_b",
        serde_json::json!({"x": 1}),
        "wait",
        vec!["root".to_owned()],
    )];
    let conversation = vec![];
    let settings = ModelSettings::new();
    let outcome = transition(
        &state,
        TransitionInput::ToolResultsWithDeferrals {
            outcomes,
            deferred: deferred.clone(),
        },
        &ctx_with(16, &conversation, &settings),
    );

    assert_eq!(outcome.events.len(), 3, "{:?}", outcome.events);
    assert!(
        matches!(
            &outcome.events[0],
            AgentEvent::ToolOutputItem { item: Item::ToolResult { call_id, .. } } if call_id == "a"
        ),
        "{:?}",
        outcome.events[0]
    );
    assert!(
        matches!(
            &outcome.events[1],
            AgentEvent::ApprovalRequested { call_id, tool, args }
                if call_id == "b" && tool == "tool_b" && *args == serde_json::json!({"x": 1})
        ),
        "{:?}",
        outcome.events[1]
    );
    assert!(
        matches!(
            &outcome.events[2],
            AgentEvent::RunDeferred { calls, usage }
                if *calls == deferred && usage.input_tokens == 5
        ),
        "{:?}",
        outcome.events[2]
    );
    match outcome.next_state {
        LoopState::NeedsApproval { pending } => {
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].call_id, "b");
        }
        other => panic!("expected NeedsApproval, got {other:?}"),
    }
    assert_matches!(outcome.next_action, NextAction::Terminate);
}

#[test]
fn tool_results_at_max_turns_preserves_outputs_before_failing() {
    let max_turns = 4u32;
    let calls = vec![
        ToolCallRequest {
            call_id: "1".into(),
            name: "a".into(),
            args: serde_json::json!({}),
        },
        ToolCallRequest {
            call_id: "2".into(),
            name: "b".into(),
            args: serde_json::json!({}),
        },
    ];
    // turn = max_turns - 1, so next_turn = max_turns trips the budget.
    let state = LoopState::ExecutingTools {
        calls: calls.clone(),
        turn: max_turns - 1,
        usage: TokenUsage::default(),
    };
    let outcomes = vec![
        ToolCallOutcome {
            call_id: "1".into(),
            result: Ok(vec![ContentPart::Text {
                text: "ok-a".into(),
            }]),
        },
        ToolCallOutcome {
            call_id: "2".into(),
            result: Ok(vec![ContentPart::Text {
                text: "ok-b".into(),
            }]),
        },
    ];
    let conversation = vec![];
    let settings = ModelSettings::new();
    let input = TransitionInput::ToolResults { outcomes };

    let outcome = transition(
        &state,
        input,
        &ctx_with(max_turns, &conversation, &settings),
    );

    match outcome.next_state {
        LoopState::Failed(paigasus_helikon_core::AgentError::MaxTurnsExceeded(n)) => {
            assert_eq!(n, max_turns);
        }
        other => panic!("expected Failed(MaxTurnsExceeded), got {other:?}"),
    }
    assert_matches!(outcome.next_action, NextAction::Terminate);
    // Expected events: ToolOutputItem × 2, then RunFailed.
    assert_eq!(outcome.events.len(), 3);
    assert_matches!(&outcome.events[0], AgentEvent::ToolOutputItem { .. });
    assert_matches!(&outcome.events[1], AgentEvent::ToolOutputItem { .. });
    assert_matches!(&outcome.events[2], AgentEvent::RunFailed { .. });
}

// --- SMA-320 structured-output finalizing request shape tests ---

/// AC#1: when `output` is `Some` and `tools` is empty, the Start arm emits a
/// `Finalizing` next-state whose `CallModel` request carries `response_format:
/// JsonSchema { strict: true, name: "Answer", .. }` and an empty tools list.
#[test]
fn finalizing_request_carries_response_format_and_no_tools() {
    let output_type = OutputType::from_schema::<Answer>();
    let settings = ModelSettings::new();
    let conversation: Vec<Item> = vec![];
    let ctx = TransitionCtx {
        tools: &[],
        model_settings: &settings,
        max_turns: 16,
        conversation: &conversation,
        output: Some(&output_type),
        handoffs: &[],
    };

    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let input = TransitionInput::Start { messages: vec![] };
    let outcome = transition(&state, input, &ctx);

    // State must become Finalizing.
    assert_matches!(outcome.next_state, LoopState::Finalizing { .. });

    // Action must be CallModel with an empty tools list and JsonSchema response_format.
    match outcome.next_action {
        NextAction::CallModel { request } => {
            assert!(
                request.tools.is_empty(),
                "finalizing request must have no tools, got {:?}",
                request.tools
            );
            match request.model_settings.response_format {
                Some(ResponseFormat::JsonSchema { name, strict, .. }) => {
                    assert_eq!(name, "Answer");
                    assert!(strict, "strict must be true on the finalizing request");
                }
                other => panic!("expected ResponseFormat::JsonSchema, got {:?}", other),
            }
        }
        other => panic!("expected NextAction::CallModel, got {:?}", other),
    }
}

/// SMA-402: the running usage total is carried forward and summed across
/// turns by `transition`, surfacing the cumulative total on `Done` /
/// `RunCompleted` — not the last turn only.
#[test]
fn usage_accumulates_across_turns() {
    // TokenUsage is #[non_exhaustive]: build via default + field assignment.
    let mut u0 = TokenUsage::default();
    u0.input_tokens = 100;
    u0.output_tokens = 20;
    u0.total_tokens = 120;

    let mut u1 = TokenUsage::default();
    u1.input_tokens = 200;
    u1.output_tokens = 8;
    u1.total_tokens = 208;

    let settings = ModelSettings::new();
    let conversation: Vec<Item> = vec![];

    // Turn 0: model emits a tool call (usage u0) → ExecutingTools carries u0.
    let assistant = Item::AssistantMessage {
        content: vec![ContentPart::Text {
            text: "calling".into(),
        }],
        agent: Some("test".into()),
    };
    let call = Item::ToolCall {
        call_id: "1".into(),
        name: "a".into(),
        args: serde_json::json!({}),
    };
    let state0 = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let out0 = transition(
        &state0,
        TransitionInput::ModelResponse {
            items: vec![assistant, call],
            usage: u0,
            finish_reason: FinishReason::ToolCalls,
        },
        &ctx_with(16, &conversation, &settings),
    );
    let exec_usage = match &out0.next_state {
        LoopState::ExecutingTools { usage, .. } => *usage,
        other => panic!("expected ExecutingTools, got {other:?}"),
    };
    assert_eq!(exec_usage.input_tokens, 100);
    assert_eq!(exec_usage.total_tokens, 120);

    // Tool results → CallingModel { turn: 1 } carries u0 forward unchanged.
    let out1 = transition(
        &out0.next_state,
        TransitionInput::ToolResults {
            outcomes: vec![ToolCallOutcome {
                call_id: "1".into(),
                result: Ok(vec![ContentPart::Text { text: "ok".into() }]),
            }],
        },
        &ctx_with(16, &conversation, &settings),
    );
    let call1_usage = match &out1.next_state {
        LoopState::CallingModel { turn: 1, usage } => *usage,
        other => panic!("expected CallingModel turn 1, got {other:?}"),
    };
    assert_eq!(call1_usage.input_tokens, 100, "tools add no tokens");

    // Turn 1: final text (usage u1) → Done with cumulative u0 + u1.
    let final_assistant = Item::AssistantMessage {
        content: vec![ContentPart::Text {
            text: "done".into(),
        }],
        agent: Some("test".into()),
    };
    let out2 = transition(
        &out1.next_state,
        TransitionInput::ModelResponse {
            items: vec![final_assistant],
            usage: u1,
            finish_reason: FinishReason::Stop,
        },
        &ctx_with(16, &conversation, &settings),
    );
    let final_usage = match &out2.next_state {
        LoopState::Done(fo) => fo.usage,
        other => panic!("expected Done, got {other:?}"),
    };
    assert_eq!(final_usage.input_tokens, 300);
    assert_eq!(final_usage.output_tokens, 28);
    assert_eq!(final_usage.total_tokens, 328);

    // The RunCompleted event carries the same cumulative total.
    match out2
        .events
        .iter()
        .find(|e| matches!(e, AgentEvent::RunCompleted { .. }))
    {
        Some(AgentEvent::RunCompleted { usage }) => {
            assert_eq!(usage.input_tokens, 300);
            assert_eq!(usage.total_tokens, 328);
        }
        _ => panic!("expected a RunCompleted event"),
    }
}

/// D6 precedence: when the caller pre-sets `model_settings.response_format`
/// to `Text`, the finalizing request must still carry `JsonSchema` derived
/// from `output_type` — the output_type wins.
#[test]
fn output_type_overrides_caller_response_format_on_finalizing_turn() {
    let output_type = OutputType::from_schema::<Answer>();
    // Caller explicitly sets Text — should be overridden.
    let mut settings = ModelSettings::new();
    settings.response_format = Some(ResponseFormat::Text);
    let conversation: Vec<Item> = vec![];
    let ctx = TransitionCtx {
        tools: &[],
        model_settings: &settings,
        max_turns: 16,
        conversation: &conversation,
        output: Some(&output_type),
        handoffs: &[],
    };

    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let input = TransitionInput::Start { messages: vec![] };
    let outcome = transition(&state, input, &ctx);

    assert_matches!(outcome.next_state, LoopState::Finalizing { .. });

    match outcome.next_action {
        NextAction::CallModel { request } => {
            match request.model_settings.response_format {
                Some(ResponseFormat::JsonSchema { name, strict, .. }) => {
                    assert_eq!(name, "Answer", "output_type name must prevail over caller Text");
                    assert!(strict);
                }
                other => panic!(
                    "expected ResponseFormat::JsonSchema (output_type must win over caller Text), got {:?}",
                    other
                ),
            }
        }
        other => panic!("expected NextAction::CallModel, got {:?}", other),
    }
}

#[test]
fn model_response_with_transfer_call_routes_to_applying_handoff() {
    use paigasus_helikon_core::{
        transition, AgentEvent, ContentPart, HandoffDef, Item, LoopState, ModelSettings,
        NextAction, TokenUsage, TransitionCtx, TransitionInput,
    };

    let defs = vec![HandoffDef {
        tool_name: "transfer_to_budgeting_specialist".to_owned(),
        target: "budgeting specialist".to_owned(),
        description: "Handles budgeting.".to_owned(),
    }];
    let conversation = vec![
        Item::System {
            content: vec![ContentPart::Text {
                text: "sys".to_owned(),
            }],
        },
        Item::UserMessage {
            content: vec![ContentPart::Text {
                text: "help me budget".to_owned(),
            }],
        },
        Item::AssistantMessage {
            content: vec![ContentPart::Text {
                text: "routing".to_owned(),
            }],
            agent: Some("triage".to_owned()),
        },
        Item::ToolCall {
            call_id: "c1".to_owned(),
            name: "transfer_to_budgeting_specialist".to_owned(),
            args: serde_json::json!({}),
        },
    ];
    let settings = ModelSettings::default();
    let ctx = TransitionCtx {
        tools: &[],
        model_settings: &settings,
        max_turns: 16,
        conversation: &conversation,
        output: None,
        handoffs: &defs,
    };
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let input = TransitionInput::ModelResponse {
        items: vec![
            Item::AssistantMessage {
                content: vec![ContentPart::Text {
                    text: "routing".to_owned(),
                }],
                agent: Some("triage".to_owned()),
            },
            Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "transfer_to_budgeting_specialist".to_owned(),
                args: serde_json::json!({}),
            },
        ],
        usage: TokenUsage::default(),
        finish_reason: paigasus_helikon_core::FinishReason::ToolCalls,
    };

    let outcome = transition(&state, input, &ctx);
    assert!(matches!(outcome.next_action, NextAction::Handoff));
    match outcome.next_state {
        LoopState::ApplyingHandoff {
            target, transcript, ..
        } => {
            assert_eq!(target, "budgeting specialist");
            assert!(!transcript
                .iter()
                .any(|i| matches!(i, Item::System { .. } | Item::ToolCall { .. })));
            match transcript.last() {
                Some(Item::UserMessage { content }) => {
                    let text = match &content[0] {
                        ContentPart::Text { text } => text.as_str(),
                        _ => "",
                    };
                    assert!(text.to_lowercase().contains("transferred"));
                }
                other => panic!("expected trailing transfer note, got {other:?}"),
            }
        }
        other => panic!("expected ApplyingHandoff, got {other:?}"),
    }
    assert!(outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolCallItem { .. })));
}

#[test]
fn model_response_prefers_handoff_over_regular_tool_call() {
    use paigasus_helikon_core::{
        transition, ContentPart, HandoffDef, Item, LoopState, ModelSettings, NextAction,
        TokenUsage, TransitionCtx, TransitionInput,
    };

    let defs = vec![HandoffDef {
        tool_name: "transfer_to_budgeting_specialist".to_owned(),
        target: "budgeting specialist".to_owned(),
        description: "Handles budgeting.".to_owned(),
    }];
    let conversation = vec![
        Item::System {
            content: vec![ContentPart::Text {
                text: "sys".to_owned(),
            }],
        },
        Item::UserMessage {
            content: vec![ContentPart::Text {
                text: "help me budget".to_owned(),
            }],
        },
    ];
    let settings = ModelSettings::default();
    let ctx = TransitionCtx {
        tools: &[],
        model_settings: &settings,
        max_turns: 16,
        conversation: &conversation,
        output: None,
        handoffs: &defs,
    };
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    // Response contains BOTH a regular tool call AND a handoff tool call.
    // The handoff must win; the regular call is dropped.
    let input = TransitionInput::ModelResponse {
        items: vec![
            Item::AssistantMessage {
                content: vec![ContentPart::Text {
                    text: "let me look that up and route you".to_owned(),
                }],
                agent: Some("triage".to_owned()),
            },
            Item::ToolCall {
                call_id: "c0".to_owned(),
                name: "lookup_spending".to_owned(),
                args: serde_json::json!({"period": "last_month"}),
            },
            Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "transfer_to_budgeting_specialist".to_owned(),
                args: serde_json::json!({}),
            },
        ],
        usage: TokenUsage::default(),
        finish_reason: paigasus_helikon_core::FinishReason::ToolCalls,
    };

    let outcome = transition(&state, input, &ctx);

    // Handoff must win: action is Handoff, not ExecuteTools.
    assert!(
        matches!(outcome.next_action, NextAction::Handoff),
        "expected Handoff, got {:?}",
        outcome.next_action
    );
    match outcome.next_state {
        LoopState::ApplyingHandoff { target, .. } => {
            assert_eq!(
                target, "budgeting specialist",
                "handoff target must be the budgeting specialist"
            );
        }
        other => panic!("expected ApplyingHandoff, got {other:?}"),
    }
}

// --- SMA-864: a cut or filtered turn must not run its tool calls. ---

fn cut_turn_text() -> Item {
    Item::AssistantMessage {
        content: vec![ContentPart::Text {
            text: "partial".into(),
        }],
        agent: Some("test".into()),
    }
}

fn call_item(call_id: &str, name: &str) -> Item {
    Item::ToolCall {
        call_id: call_id.into(),
        name: name.into(),
        args: serde_json::json!({}),
    }
}

fn respond(
    items: Vec<Item>,
    finish_reason: FinishReason,
    handoffs: &[HandoffDef],
) -> paigasus_helikon_core::TransitionOutcome {
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let conversation = vec![];
    let settings = ModelSettings::new();
    let ctx = TransitionCtx {
        tools: one_tool(),
        model_settings: &settings,
        max_turns: 16,
        conversation: &conversation,
        output: None,
        handoffs,
    };
    let input = TransitionInput::ModelResponse {
        items,
        usage: TokenUsage::default(),
        finish_reason,
    };
    transition(&state, input, &ctx)
}

fn assert_not_run(
    outcome: &paigasus_helikon_core::TransitionOutcome,
    reason: FinishReason,
    names: &[&str],
) {
    match &outcome.next_state {
        LoopState::Failed(AgentError::ToolCallsNotRun {
            finish_reason,
            tool_names,
            ..
        }) => {
            assert_eq!(finish_reason.as_ref(), Some(&reason));
            assert_eq!(tool_names, names);
        }
        other => panic!("expected Failed(ToolCallsNotRun), got {other:?}"),
    }
    assert_matches!(&outcome.next_action, NextAction::Terminate);
    assert!(outcome.conversation_appends.is_empty());
    assert_matches!(outcome.events.last().unwrap(), AgentEvent::RunFailed { .. });
    assert!(!outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolCallItem { .. })));
}

#[test]
fn length_with_one_tool_call_fails_without_running_it() {
    let outcome = respond(
        vec![cut_turn_text(), call_item("1", "search")],
        FinishReason::Length,
        &[],
    );
    assert_not_run(&outcome, FinishReason::Length, &["search"]);
}

#[test]
fn content_filter_with_one_tool_call_fails_without_running_it() {
    let outcome = respond(
        vec![call_item("1", "search")],
        FinishReason::ContentFilter,
        &[],
    );
    assert_not_run(&outcome, FinishReason::ContentFilter, &["search"]);
}

#[test]
fn length_with_three_tool_calls_runs_none() {
    let outcome = respond(
        vec![
            call_item("a", "x"),
            call_item("b", "y"),
            call_item("c", "z"),
        ],
        FinishReason::Length,
        &[],
    );
    assert_not_run(&outcome, FinishReason::Length, &["x", "y", "z"]);
}

#[test]
fn length_with_text_and_handoff_fails_without_handoff() {
    let defs = vec![HandoffDef {
        tool_name: "transfer_to_budgeting_specialist".to_owned(),
        target: "budgeting specialist".to_owned(),
        description: "Handles budgeting.".to_owned(),
    }];
    let outcome = respond(
        vec![
            cut_turn_text(),
            call_item("c1", "transfer_to_budgeting_specialist"),
        ],
        FinishReason::Length,
        &defs,
    );
    assert_not_run(
        &outcome,
        FinishReason::Length,
        &["transfer_to_budgeting_specialist"],
    );
    assert_eq!(outcome.events.len(), 3);
    assert_matches!(&outcome.events[0], AgentEvent::ModelUsage { .. });
    assert_matches!(&outcome.events[1], AgentEvent::MessageOutput { .. });
    assert_matches!(&outcome.events[2], AgentEvent::RunFailed { .. });
}

#[test]
fn length_without_tool_calls_still_completes() {
    let outcome = respond(vec![cut_turn_text()], FinishReason::Length, &[]);
    assert_matches!(outcome.next_state, LoopState::Done(_));
}

#[test]
fn stop_with_tool_call_still_executes() {
    let outcome = respond(vec![call_item("1", "search")], FinishReason::Stop, &[]);
    assert_matches!(outcome.next_state, LoopState::ExecutingTools { .. });
    match &outcome.next_action {
        NextAction::ExecuteTools { calls } => {
            assert_eq!(calls.len(), 1);
            // `calls` is `Vec<ToolCallRequest>` (`loop_state.rs:90`).
            assert_eq!(calls[0].call_id, "1");
            assert_eq!(calls[0].name, "search");
        }
        other => panic!("expected ExecuteTools, got {other:?}"),
    }
    assert!(outcome.events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolCallItem { item: Item::ToolCall { call_id, .. } } if call_id == "1"
    )));
}

#[test]
fn stop_with_handoff_call_routes_to_applying_handoff() {
    let defs = vec![HandoffDef {
        tool_name: "transfer_to_budgeting_specialist".to_owned(),
        target: "budgeting specialist".to_owned(),
        description: "Handles budgeting.".to_owned(),
    }];
    let outcome = respond(
        vec![call_item("c1", "transfer_to_budgeting_specialist")],
        FinishReason::Stop,
        &defs,
    );
    assert!(matches!(outcome.next_action, NextAction::Handoff));
    assert!(
        matches!(&outcome.next_state, LoopState::ApplyingHandoff { target, .. } if target == "budgeting specialist")
    );
}

#[test]
fn other_function_call_with_tool_call_still_executes() {
    let outcome = respond(
        vec![call_item("1", "search")],
        FinishReason::Other("function_call".into()),
        &[],
    );
    assert_matches!(outcome.next_state, LoopState::ExecutingTools { .. });
}

// --- SMA-870: a turn that ends with malformed output must fail. ---

fn malformed() -> FinishReason {
    FinishReason::MalformedOutput("malformed_tool_use".into())
}

fn json_message(text: &str) -> Item {
    Item::AssistantMessage {
        content: vec![ContentPart::Text { text: text.into() }],
        agent: Some("test".into()),
    }
}

fn assert_malformed_turn(outcome: &paigasus_helikon_core::TransitionOutcome) {
    match &outcome.next_state {
        LoopState::Failed(AgentError::MalformedModelTurn { finish_reason, .. }) => {
            assert_eq!(finish_reason, &malformed());
        }
        other => panic!("expected Failed(MalformedModelTurn), got {other:?}"),
    }
    assert_matches!(&outcome.next_action, NextAction::Terminate);
    assert!(outcome.conversation_appends.is_empty());
}

#[test]
fn malformed_with_tool_call_fails_without_running_it() {
    let outcome = respond(vec![call_item("1", "search")], malformed(), &[]);
    assert_not_run(&outcome, malformed(), &["search"]);
}

#[test]
fn malformed_with_handoff_only_fails_without_handoff() {
    let defs = vec![HandoffDef {
        tool_name: "transfer_to_budgeting_specialist".to_owned(),
        target: "budgeting specialist".to_owned(),
        description: "Handles budgeting.".to_owned(),
    }];
    let outcome = respond(
        vec![call_item("c1", "transfer_to_budgeting_specialist")],
        malformed(),
        &defs,
    );
    assert_not_run(&outcome, malformed(), &["transfer_to_budgeting_specialist"]);
    assert!(!matches!(
        outcome.next_state,
        LoopState::ApplyingHandoff { .. }
    ));
}

#[test]
fn malformed_text_only_fails_with_malformed_model_turn() {
    let outcome = respond(vec![cut_turn_text()], malformed(), &[]);
    assert_malformed_turn(&outcome);
    assert_eq!(outcome.events.len(), 3);
    assert_matches!(&outcome.events[0], AgentEvent::ModelUsage { .. });
    assert_matches!(&outcome.events[1], AgentEvent::MessageOutput { .. });
    assert_matches!(&outcome.events[2], AgentEvent::RunFailed { .. });
}

#[test]
fn malformed_no_items_fails_with_malformed_model_turn() {
    let outcome = respond(vec![], malformed(), &[]);
    assert_malformed_turn(&outcome);
    assert_eq!(outcome.events.len(), 2);
    assert_matches!(&outcome.events[0], AgentEvent::ModelUsage { .. });
    assert_matches!(&outcome.events[1], AgentEvent::RunFailed { .. });
}

#[test]
fn malformed_at_max_turns_reports_max_turns() {
    let state = LoopState::CallingModel {
        turn: 16,
        usage: TokenUsage::default(),
    };
    let conversation = vec![];
    let settings = ModelSettings::new();
    let ctx = ctx_with(16, &conversation, &settings);
    let input = TransitionInput::ModelResponse {
        items: vec![cut_turn_text()],
        usage: TokenUsage::default(),
        finish_reason: malformed(),
    };
    let outcome = transition(&state, input, &ctx);
    assert_matches!(
        outcome.next_state,
        LoopState::Failed(AgentError::MaxTurnsExceeded(_))
    );
}

#[test]
fn other_missing_thought_signature_with_tool_call_still_executes() {
    let outcome = respond(
        vec![call_item("1", "search")],
        FinishReason::Other("MISSING_THOUGHT_SIGNATURE".into()),
        &[],
    );
    assert_matches!(outcome.next_state, LoopState::ExecutingTools { .. });
}

fn structured_respond(
    state: LoopState,
    items: Vec<Item>,
    finish_reason: FinishReason,
) -> paigasus_helikon_core::TransitionOutcome {
    let output_type = OutputType::from_schema::<Answer>();
    let settings = ModelSettings::new();
    let conversation: Vec<Item> = vec![];
    let ctx = TransitionCtx {
        tools: &[],
        model_settings: &settings,
        max_turns: 16,
        conversation: &conversation,
        output: Some(&output_type),
        handoffs: &[],
    };
    let input = TransitionInput::ModelResponse {
        items,
        usage: TokenUsage::default(),
        finish_reason,
    };
    transition(&state, input, &ctx)
}

fn repair_text(outcome: &paigasus_helikon_core::TransitionOutcome) -> String {
    match &outcome.next_action {
        NextAction::CallModel { request } => match request.messages.last() {
            Some(Item::UserMessage { content }) => match &content[0] {
                ContentPart::Text { text } => text.clone(),
                other => panic!("expected text, got {other:?}"),
            },
            other => panic!("expected user message, got {other:?}"),
        },
        other => panic!("expected CallModel, got {other:?}"),
    }
}

#[test]
fn finalizing_malformed_valid_json_goes_to_repair() {
    let state = LoopState::Finalizing {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let outcome = structured_respond(state, vec![json_message("{\"value\": 1}")], malformed());
    assert_matches!(outcome.next_state, LoopState::RepairingOutput { .. });
    assert!(outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::RepairStarted { attempt: 1 })));
    assert!(!outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::RunCompleted { .. })));
}

#[test]
fn malformed_calling_model_with_output_type_fails_not_repairs() {
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let outcome = structured_respond(state, vec![json_message("{\"value\": 1}")], malformed());
    assert_matches!(
        outcome.next_state,
        LoopState::Failed(AgentError::MalformedModelTurn { .. })
    );
    assert!(!outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::RepairStarted { .. })));
}

#[test]
fn finalizing_malformed_with_tool_call_lists_both_errors() {
    let state = LoopState::Finalizing {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let outcome = structured_respond(
        state,
        vec![json_message("{\"value\": 1}"), call_item("1", "search")],
        malformed(),
    );
    assert!(matches!(
        outcome.next_state,
        LoopState::RepairingOutput { .. }
    ));
    let text = repair_text(&outcome);
    let a = text
        .find("the provider reported malformed output (malformed_tool_use)")
        .expect("malformed text missing");
    let b = text
        .find("model called a tool on the constrained finalizing turn")
        .expect("tool text missing");
    assert!(a < b, "malformed text must come first: {text}");
}

#[test]
fn repairing_malformed_valid_json_fails_invalid_structured_output() {
    let state = LoopState::RepairingOutput {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let outcome = structured_respond(state, vec![json_message("{\"value\": 1}")], malformed());
    match &outcome.next_state {
        LoopState::Failed(AgentError::InvalidStructuredOutput { schema_errors, .. }) => {
            assert_eq!(
                schema_errors[0],
                "the provider reported malformed output (malformed_tool_use)"
            );
        }
        other => panic!("expected Failed(InvalidStructuredOutput), got {other:?}"),
    }
    let n = outcome.events.len();
    assert_matches!(
        &outcome.events[n - 2],
        AgentEvent::StructuredOutputFailed { .. }
    );
    assert_matches!(&outcome.events[n - 1], AgentEvent::RunFailed { .. });
}

#[test]
fn model_response_emits_model_usage_first() {
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let assistant = Item::AssistantMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
        agent: Some("test".into()),
    };
    let mut usage = TokenUsage::default();
    usage.input_tokens = 42;
    let conversation = vec![];
    let settings = ModelSettings::new();
    let input = TransitionInput::ModelResponse {
        items: vec![assistant],
        usage,
        finish_reason: FinishReason::Stop,
    };

    let outcome = transition(&state, input, &ctx_with(16, &conversation, &settings));

    match &outcome.events[0] {
        AgentEvent::ModelUsage { usage } => assert_eq!(usage.input_tokens, 42),
        other => panic!("expected ModelUsage first, got {other:?}"),
    }
    assert_matches!(&outcome.events[1], AgentEvent::MessageOutput { .. });
}

// --- SMA-871: a tool call under `ToolChoice::None` fails the run. ---

fn none_settings() -> ModelSettings {
    let mut settings = ModelSettings::new();
    settings.tool_choice = Some(ToolChoice::None);
    settings
}

fn respond_with(
    settings: &ModelSettings,
    items: Vec<Item>,
    finish_reason: FinishReason,
    handoffs: &[HandoffDef],
    output: Option<&OutputType>,
) -> paigasus_helikon_core::TransitionOutcome {
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let conversation = vec![];
    let ctx = TransitionCtx {
        tools: one_tool(),
        model_settings: settings,
        max_turns: 16,
        conversation: &conversation,
        output,
        handoffs,
    };
    let input = TransitionInput::ModelResponse {
        items,
        usage: TokenUsage::default(),
        finish_reason,
    };
    transition(&state, input, &ctx)
}

fn assert_forbidden(outcome: &paigasus_helikon_core::TransitionOutcome, names: &[&str]) {
    match &outcome.next_state {
        LoopState::Failed(AgentError::ToolCallsForbidden { tool_names, .. }) => {
            assert_eq!(tool_names, names);
        }
        other => panic!("expected Failed(ToolCallsForbidden), got {other:?}"),
    }
    assert_matches!(&outcome.next_action, NextAction::Terminate);
    assert!(!outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolCallItem { .. })));
}

#[test]
fn tool_choice_none_fails_a_tool_call_turn() {
    let settings = none_settings();
    let outcome = respond_with(
        &settings,
        vec![cut_turn_text(), call_item("c1", "search")],
        FinishReason::ToolCalls,
        &[],
        None,
    );
    assert_forbidden(&outcome, &["search"]);
    let kinds: Vec<&AgentEvent> = outcome
        .events
        .iter()
        .filter(|e| !matches!(e, AgentEvent::ModelUsage { .. }))
        .collect();
    assert_eq!(kinds.len(), 2);
    assert_matches!(kinds[0], AgentEvent::MessageOutput { .. });
    match kinds[1] {
        AgentEvent::RunFailed { error, .. } => {
            assert!(error.contains("ToolChoice::None"), "{error}");
            assert!(error.contains("search"), "{error}");
        }
        other => panic!("expected RunFailed, got {other:?}"),
    }
}

#[test]
fn tool_choice_none_fails_a_stop_turn_with_a_tool_call() {
    let settings = none_settings();
    let outcome = respond_with(
        &settings,
        vec![call_item("c1", "search")],
        FinishReason::Stop,
        &[],
        None,
    );
    assert_forbidden(&outcome, &["search"]);
    let kinds: Vec<&AgentEvent> = outcome
        .events
        .iter()
        .filter(|e| !matches!(e, AgentEvent::ModelUsage { .. }))
        .collect();
    assert_eq!(kinds.len(), 1);
    assert_matches!(kinds[0], AgentEvent::RunFailed { .. });
}

#[test]
fn tool_choice_none_blocks_a_handoff_call() {
    let defs = vec![HandoffDef {
        tool_name: "transfer_to_budgeting_specialist".to_owned(),
        target: "budgeting specialist".to_owned(),
        description: "Handles budgeting.".to_owned(),
    }];
    let settings = none_settings();
    let outcome = respond_with(
        &settings,
        vec![call_item("c1", "transfer_to_budgeting_specialist")],
        FinishReason::ToolCalls,
        &defs,
        None,
    );
    assert_forbidden(&outcome, &["transfer_to_budgeting_specialist"]);
}

#[test]
fn tool_choice_none_keeps_tool_calls_not_run_for_a_length_turn() {
    let settings = none_settings();
    let outcome = respond_with(
        &settings,
        vec![call_item("c1", "search")],
        FinishReason::Length,
        &[],
        None,
    );
    assert_matches!(
        outcome.next_state,
        LoopState::Failed(AgentError::ToolCallsNotRun { .. })
    );
}

#[test]
fn tool_choice_none_text_turn_completes() {
    let settings = none_settings();
    let outcome = respond_with(
        &settings,
        vec![cut_turn_text()],
        FinishReason::Stop,
        &[],
        None,
    );
    assert_matches!(outcome.next_state, LoopState::Done(_));
}

#[test]
fn tool_choice_none_text_turn_with_output_type_finalizes() {
    let settings = none_settings();
    let output_type = OutputType::from_schema::<Answer>();
    let outcome = respond_with(
        &settings,
        vec![cut_turn_text()],
        FinishReason::Stop,
        &[],
        Some(&output_type),
    );
    assert_matches!(outcome.next_state, LoopState::Finalizing { .. });
}

#[test]
fn unset_and_auto_tool_choice_still_execute_tools() {
    for choice in [None, Some(ToolChoice::Auto)] {
        let mut settings = ModelSettings::new();
        settings.tool_choice = choice;
        let outcome = respond_with(
            &settings,
            vec![call_item("c1", "search")],
            FinishReason::ToolCalls,
            &[],
            None,
        );
        assert_matches!(outcome.next_state, LoopState::ExecutingTools { .. });
    }
}

#[test]
fn call_model_request_carries_ctx_tool_choice() {
    // After the start input.
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let user_msg = Item::UserMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
    };
    let conversation = vec![user_msg.clone()];
    let settings = none_settings();
    let outcome = transition(
        &state,
        TransitionInput::Start {
            messages: vec![user_msg],
        },
        &ctx_with(16, &conversation, &settings),
    );
    match &outcome.next_action {
        NextAction::CallModel { request } => {
            assert_eq!(request.model_settings.tool_choice, Some(ToolChoice::None));
        }
        other => panic!("expected CallModel, got {other:?}"),
    }

    // After a tool-results input, for both settings.
    for choice in [ToolChoice::None, ToolChoice::Auto] {
        let state = LoopState::ExecutingTools {
            calls: vec![ToolCallRequest {
                call_id: "1".into(),
                name: "a".into(),
                args: serde_json::json!({}),
            }],
            turn: 0,
            usage: TokenUsage::default(),
        };
        let mut settings = ModelSettings::new();
        settings.tool_choice = Some(choice.clone());
        let conversation = vec![];
        let outcome = transition(
            &state,
            TransitionInput::ToolResults {
                outcomes: vec![ToolCallOutcome {
                    call_id: "1".into(),
                    result: Ok(vec![ContentPart::Text { text: "ok".into() }]),
                }],
            },
            &ctx_with(16, &conversation, &settings),
        );
        match &outcome.next_action {
            NextAction::CallModel { request } => {
                assert_eq!(request.model_settings.tool_choice, Some(choice));
            }
            other => panic!("expected CallModel, got {other:?}"),
        }
    }
}

// --- SMA-903: a tool call from an agent with no tools and no handoffs. ---

fn respond_no_tools(
    settings: &ModelSettings,
    items: Vec<Item>,
    finish_reason: FinishReason,
    handoffs: &[HandoffDef],
    output: Option<&OutputType>,
) -> paigasus_helikon_core::TransitionOutcome {
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let conversation = vec![];
    let ctx = TransitionCtx {
        tools: &[],
        model_settings: settings,
        max_turns: 16,
        conversation: &conversation,
        output,
        handoffs,
    };
    let input = TransitionInput::ModelResponse {
        items,
        usage: TokenUsage::default(),
        finish_reason,
    };
    transition(&state, input, &ctx)
}

fn assert_without_tools(outcome: &paigasus_helikon_core::TransitionOutcome, names: &[&str]) {
    match &outcome.next_state {
        LoopState::Failed(AgentError::ToolCallsWithoutTools { tool_names, .. }) => {
            assert_eq!(tool_names, names);
        }
        other => panic!("expected ToolCallsWithoutTools, got {other:?}"),
    }
    assert_matches!(&outcome.next_action, NextAction::Terminate);
    assert!(outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::ModelUsage { .. })));
    assert!(!outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolCallItem { .. })));
    assert_matches!(outcome.events.last().unwrap(), AgentEvent::RunFailed { .. });
}

#[test]
fn no_tools_tool_call_fails_for_stop_and_tool_calls() {
    for reason in [FinishReason::Stop, FinishReason::ToolCalls] {
        let outcome = respond_no_tools(
            &ModelSettings::new(),
            vec![cut_turn_text(), call_item("c1", "x")],
            reason,
            &[],
            None,
        );
        assert_without_tools(&outcome, &["x"]);
        assert!(outcome
            .events
            .iter()
            .any(|e| matches!(e, AgentEvent::MessageOutput { .. })));
    }
}

#[test]
fn handoffs_only_unknown_call_still_fans_out() {
    let defs = vec![HandoffDef {
        tool_name: "transfer_to_budgeting_specialist".to_owned(),
        target: "budgeting specialist".to_owned(),
        description: "Handles budgeting.".to_owned(),
    }];
    let outcome = respond_no_tools(
        &ModelSettings::new(),
        vec![call_item("c1", "x")],
        FinishReason::ToolCalls,
        &defs,
        None,
    );
    assert_matches!(outcome.next_state, LoopState::ExecutingTools { .. });
}

#[test]
fn tool_choice_none_without_tools_keeps_forbidden() {
    let settings = none_settings();
    let outcome = respond_no_tools(
        &settings,
        vec![call_item("c1", "x")],
        FinishReason::ToolCalls,
        &[],
        None,
    );
    assert_forbidden(&outcome, &["x"]);
}

#[test]
fn cut_or_malformed_turn_without_tools_keeps_not_run() {
    let outcome = respond_no_tools(
        &ModelSettings::new(),
        vec![call_item("c1", "x")],
        FinishReason::Length,
        &[],
        None,
    );
    assert_not_run(&outcome, FinishReason::Length, &["x"]);

    let outcome = respond_no_tools(
        &ModelSettings::new(),
        vec![call_item("c1", "x")],
        malformed(),
        &[],
        None,
    );
    assert_not_run(&outcome, malformed(), &["x"]);
}

#[test]
fn output_type_without_tools_starts_finalizing() {
    let output_type = OutputType::from_schema::<Answer>();
    let settings = ModelSettings::new();
    let conversation: Vec<Item> = vec![];
    let ctx = TransitionCtx {
        tools: &[],
        model_settings: &settings,
        max_turns: 16,
        conversation: &conversation,
        output: Some(&output_type),
        handoffs: &[],
    };
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let outcome = transition(
        &state,
        TransitionInput::Start {
            messages: vec![Item::UserMessage {
                content: vec![ContentPart::Text { text: "hi".into() }],
            }],
        },
        &ctx,
    );
    assert_matches!(outcome.next_state, LoopState::Finalizing { .. });
    let NextAction::CallModel { request } = outcome.next_action else {
        panic!("expected CallModel");
    };
    assert!(request.tools.is_empty());
    assert!(matches!(
        request.model_settings.response_format,
        Some(ResponseFormat::JsonSchema { .. })
    ));
}

fn budgeting_handoff() -> Vec<HandoffDef> {
    vec![HandoffDef {
        tool_name: "transfer_to_budgeting_specialist".to_owned(),
        target: "budgeting specialist".to_owned(),
        description: "Handles budgeting.".to_owned(),
    }]
}

fn text_response() -> TransitionInput {
    TransitionInput::ModelResponse {
        items: vec![Item::AssistantMessage {
            content: vec![ContentPart::Text { text: "ok".into() }],
            agent: Some("test".into()),
        }],
        finish_reason: FinishReason::Stop,
        usage: TokenUsage::default(),
    }
}

fn run_handoff_output(
    max_turns: u32,
    input: TransitionInput,
) -> paigasus_helikon_core::TransitionOutcome {
    let output_type = OutputType::from_schema::<Answer>();
    let mut settings = ModelSettings::new();
    settings.tool_choice = Some(ToolChoice::Auto);
    let conversation: Vec<Item> = vec![];
    let handoffs = budgeting_handoff();
    let ctx = TransitionCtx {
        tools: &[],
        model_settings: &settings,
        max_turns,
        conversation: &conversation,
        output: Some(&output_type),
        handoffs: &handoffs,
    };
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    transition(&state, input, &ctx)
}

#[test]
fn output_type_with_handoff_and_no_tools_starts_normal_turn() {
    let outcome = run_handoff_output(
        16,
        TransitionInput::Start {
            messages: vec![Item::UserMessage {
                content: vec![ContentPart::Text { text: "hi".into() }],
            }],
        },
    );
    assert_matches!(outcome.next_state, LoopState::CallingModel { turn: 0, .. });
    let NextAction::CallModel { request } = outcome.next_action else {
        panic!("expected CallModel");
    };
    assert_eq!(request.tools.len(), 1);
    assert_eq!(request.tools[0].name, "transfer_to_budgeting_specialist");
    assert!(matches!(
        request.model_settings.tool_choice,
        Some(ToolChoice::Auto)
    ));
    assert!(request.model_settings.response_format.is_none());
    assert!(outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::TurnStarted { turn: 0 })));
}

#[test]
fn output_type_with_handoff_text_turn_then_finalizes() {
    let outcome = run_handoff_output(16, text_response());
    assert_matches!(outcome.next_state, LoopState::Finalizing { turn: 1, .. });
    let NextAction::CallModel { request } = outcome.next_action else {
        panic!("expected CallModel");
    };
    assert!(request.tools.is_empty());
    assert!(matches!(
        request.model_settings.response_format,
        Some(ResponseFormat::JsonSchema { strict: true, .. })
    ));
}

#[test]
fn output_type_with_handoff_transfer_call_applies_handoff() {
    let outcome = run_handoff_output(
        16,
        TransitionInput::ModelResponse {
            items: vec![call_item("c1", "transfer_to_budgeting_specialist")],
            finish_reason: FinishReason::ToolCalls,
            usage: TokenUsage::default(),
        },
    );
    match &outcome.next_state {
        LoopState::ApplyingHandoff { target, .. } => {
            assert_eq!(target, "budgeting specialist");
        }
        other => panic!("expected ApplyingHandoff, got {other:?}"),
    }
    assert_matches!(outcome.next_action, NextAction::Handoff);
}

#[test]
fn output_type_with_handoff_max_turns_one_still_finalizes() {
    let outcome = run_handoff_output(1, text_response());
    assert_matches!(outcome.next_state, LoopState::Finalizing { turn: 1, .. });
}

// --- SMA-908: a run fails after three turns in sequence with only unknown tool calls. ---

fn call(id: &str, name: &str) -> Item {
    Item::ToolCall {
        call_id: id.into(),
        name: name.into(),
        args: serde_json::json!({}),
    }
}

fn result(id: &str, text: &str) -> Item {
    Item::ToolResult {
        call_id: id.into(),
        content: vec![ContentPart::Text { text: text.into() }],
    }
}

/// One earlier turn with only the unknown call `name`.
fn unknown_round(id: &str, name: &str) -> Vec<Item> {
    vec![call(id, name), result(id, &format!("unknown tool: {name}"))]
}

/// One earlier turn with a call to the registered tool `search`.
fn known_round(id: &str) -> Vec<Item> {
    vec![call(id, "search"), result(id, "found")]
}

fn user(text: &str) -> Item {
    Item::UserMessage {
        content: vec![ContentPart::Text { text: text.into() }],
    }
}

fn assistant(text: &str) -> Item {
    Item::AssistantMessage {
        content: vec![ContentPart::Text { text: text.into() }],
        agent: Some("test".into()),
    }
}

/// Run `transition` on the model response `current`, with `earlier` items
/// before it in the conversation. The caller supplies the whole `earlier`
/// layout, including any `user("go")` item. Only `run_unknown` adds that item.
#[allow(clippy::too_many_arguments)]
fn unknown_turn_outcome(
    earlier: Vec<Item>,
    current: Vec<Item>,
    finish: FinishReason,
    max_turns: u32,
    turn: u32,
    tools: &[ToolDef],
    handoffs: &[HandoffDef],
    settings: &ModelSettings,
) -> paigasus_helikon_core::TransitionOutcome {
    let mut conversation = earlier;
    conversation.extend(current.iter().cloned());
    let ctx = TransitionCtx {
        tools,
        model_settings: settings,
        max_turns,
        conversation: &conversation,
        output: None,
        handoffs,
    };
    let state = LoopState::CallingModel {
        turn,
        usage: TokenUsage::default(),
    };
    transition(
        &state,
        TransitionInput::ModelResponse {
            items: current,
            usage: TokenUsage::default(),
            finish_reason: finish,
        },
        &ctx,
    )
}

fn run_unknown(
    earlier: Vec<Vec<Item>>,
    current: Vec<Item>,
) -> paigasus_helikon_core::TransitionOutcome {
    let mut conv = vec![user("go")];
    for round in earlier {
        conv.extend(round);
    }
    unknown_turn_outcome(
        conv,
        current,
        FinishReason::ToolCalls,
        16,
        2,
        one_tool(),
        &[],
        &ModelSettings::new(),
    )
}

fn assert_repeated(outcome: &paigasus_helikon_core::TransitionOutcome, names: &[&str]) {
    match &outcome.next_state {
        LoopState::Failed(AgentError::UnknownToolCallsRepeated {
            turns, tool_names, ..
        }) => {
            assert_eq!(*turns, 3);
            assert_eq!(tool_names, names);
        }
        other => panic!("expected UnknownToolCallsRepeated, got {other:?}"),
    }
    assert_matches!(&outcome.next_action, NextAction::Terminate);
}

fn assert_fans_out(outcome: &paigasus_helikon_core::TransitionOutcome) {
    assert_matches!(&outcome.next_state, LoopState::ExecutingTools { .. });
}

#[test]
fn unknown_turns_third_turn_fails() {
    let outcome = run_unknown(
        vec![unknown_round("c1", "x"), unknown_round("c2", "x")],
        vec![assistant("hm"), call("c3", "x")],
    );
    assert_repeated(&outcome, &["x"]);
    let kinds: Vec<&AgentEvent> = outcome.events.iter().collect();
    assert_eq!(kinds.len(), 3);
    assert_matches!(kinds[0], AgentEvent::ModelUsage { .. });
    assert_matches!(kinds[1], AgentEvent::MessageOutput { .. });
    assert_matches!(kinds[2], AgentEvent::RunFailed { .. });
    assert!(!outcome
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolCallItem { .. })));
}

#[test]
fn unknown_turns_second_turn_fans_out() {
    let outcome = run_unknown(vec![unknown_round("c1", "x")], vec![call("c2", "x")]);
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_known_call_resets() {
    let outcome = run_unknown(
        vec![unknown_round("c1", "x"), unknown_round("c2", "x")],
        vec![call("c3", "search")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_mixed_turn_fans_out() {
    let outcome = run_unknown(
        vec![unknown_round("c1", "x"), unknown_round("c2", "x")],
        vec![call("c3", "search"), call("c4", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_known_round_in_between_resets() {
    let outcome = run_unknown(
        vec![
            unknown_round("c1", "x"),
            unknown_round("c2", "x"),
            known_round("c3"),
            unknown_round("c4", "x"),
        ],
        vec![call("c5", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_user_message_resets() {
    let outcome = run_unknown(
        vec![
            unknown_round("c1", "x"),
            unknown_round("c2", "x"),
            vec![user("again")],
        ],
        vec![call("c3", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_injected_user_after_results_resets() {
    let outcome = run_unknown(
        vec![
            unknown_round("c1", "x"),
            unknown_round("c2", "x"),
            vec![user("inject")],
            unknown_round("c3", "x"),
        ],
        vec![call("c4", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_system_item_in_counted_segment_stops_walk() {
    let outcome = run_unknown(
        vec![
            unknown_round("c1", "x"),
            vec![
                Item::System {
                    content: vec![ContentPart::Text { text: "sys".into() }],
                },
                call("c2", "x"),
                result("c2", "unknown tool: x"),
            ],
        ],
        vec![call("c3", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_assistant_text_after_call_still_counts() {
    let round = |id: &str| {
        vec![
            call(id, "x"),
            assistant("after"),
            result(id, "unknown tool: x"),
        ]
    };
    let outcome = run_unknown(vec![round("c1"), round("c2")], vec![call("c3", "x")]);
    assert_repeated(&outcome, &["x"]);
}

#[test]
fn unknown_turns_renamed_tool_with_real_result_is_known() {
    let outcome = run_unknown(
        vec![
            vec![call("c1", "old"), result("c1", "42")],
            unknown_round("c2", "x"),
        ],
        vec![call("c3", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_result_from_another_turn_is_not_used() {
    // Call ids can repeat across turns. The older turn calls "x" as "c1" and
    // gets a real result. The newer turn reuses the id "c1" and gets the
    // unknown-tool result. The older call must be judged only against its own
    // result group, so it is known and the count stops at 2. A search of the
    // whole conversation would find the newer "c1" result, count 3 and fail.
    let outcome = run_unknown(
        vec![
            vec![call("c1", "x"), result("c1", "42")],
            unknown_round("c1", "x"),
        ],
        vec![call("c3", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_call_without_result_is_known() {
    // Two unknown rounds (c0, c2) surround the deferred call "c1", which has no
    // result. "c1" and "c2" share one segment, and "c1" is known because it has
    // no recorded unknown result. The walk stops there: count 1. If a missing
    // result counted as unknown, the count would reach 3 and the run would fail.
    let outcome = run_unknown(
        vec![
            unknown_round("c0", "x"),
            vec![call("c1", "x")],
            unknown_round("c2", "x"),
        ],
        vec![call("c3", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_result_text_must_name_the_call() {
    let outcome = run_unknown(
        vec![
            vec![call("c1", "x"), result("c1", "unknown tool: y")],
            unknown_round("c2", "x"),
        ],
        vec![call("c3", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_resume_layout_fans_out() {
    let outcome = run_unknown(
        vec![known_round("c1"), unknown_round("c2", "x")],
        vec![call("c3", "x")],
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_empty_input_continuation_fails() {
    // Pins the documented behaviour (spec 5.2): a text answer does not end the
    // sequence for a continuation with no new input. The earlier run ended with
    // a text answer, and the current turn is the first turn of the next run.
    let outcome = unknown_turn_outcome(
        [
            vec![user("go")],
            unknown_round("c1", "x"),
            unknown_round("c2", "x"),
            vec![assistant("I cannot find that tool.")],
        ]
        .concat(),
        vec![call("c3", "x")],
        FinishReason::ToolCalls,
        16,
        2,
        one_tool(),
        &[],
        &ModelSettings::new(),
    );
    assert_repeated(&outcome, &["x"]);
}

#[test]
fn unknown_turns_conversation_without_current_turn_fails_open() {
    // The conversation ends with a text answer. It does not hold the current
    // turn, so the walk must not count the two earlier turns.
    let settings = ModelSettings::new();
    let conversation: Vec<Item> = [
        vec![user("go")],
        unknown_round("c1", "x"),
        unknown_round("c2", "x"),
        vec![assistant("I cannot find that tool.")],
    ]
    .concat();
    let state = LoopState::CallingModel {
        turn: 2,
        usage: TokenUsage::default(),
    };
    let outcome = transition(
        &state,
        TransitionInput::ModelResponse {
            items: vec![call("c3", "x")],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
        },
        &ctx_with(16, &conversation, &settings),
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_empty_conversation_fans_out() {
    let settings = ModelSettings::new();
    let conversation = vec![];
    let state = LoopState::CallingModel {
        turn: 2,
        usage: TokenUsage::default(),
    };
    let outcome = transition(
        &state,
        TransitionInput::ModelResponse {
            items: vec![call("c3", "x")],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
        },
        &ctx_with(16, &conversation, &settings),
    );
    assert_fans_out(&outcome);

    // The conversation does not hold the current turn: it ends with a result.
    let conversation: Vec<Item> = [
        vec![user("go")],
        unknown_round("c1", "x"),
        unknown_round("c2", "x"),
    ]
    .concat();
    let outcome = transition(
        &state,
        TransitionInput::ModelResponse {
            items: vec![call("c3", "x")],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
        },
        &ctx_with(16, &conversation, &settings),
    );
    assert_fans_out(&outcome);
}

#[test]
fn unknown_turns_all_finish_reasons_fail() {
    for finish in [
        FinishReason::Stop,
        FinishReason::ToolCalls,
        FinishReason::Other("function_call".into()),
    ] {
        let earlier = [
            vec![user("go")],
            unknown_round("c1", "x"),
            unknown_round("c2", "x"),
        ]
        .concat();
        let outcome = unknown_turn_outcome(
            earlier,
            vec![call("c3", "x")],
            finish,
            16,
            2,
            one_tool(),
            &[],
            &ModelSettings::new(),
        );
        assert_repeated(&outcome, &["x"]);
    }
}

fn transfer_defs() -> Vec<HandoffDef> {
    vec![HandoffDef {
        tool_name: "transfer_to_b".to_owned(),
        target: "b".to_owned(),
        description: "Hand off to b.".to_owned(),
    }]
}

#[test]
fn unknown_turns_handoffs_only_agent_fails() {
    let defs = transfer_defs();
    let earlier = [
        vec![user("go")],
        unknown_round("c1", "x"),
        unknown_round("c2", "x"),
    ]
    .concat();
    let outcome = unknown_turn_outcome(
        earlier,
        vec![call("c3", "x")],
        FinishReason::ToolCalls,
        16,
        2,
        &[],
        &defs,
        &ModelSettings::new(),
    );
    assert_repeated(&outcome, &["x"]);
}

#[test]
fn unknown_turns_handoff_call_wins() {
    let defs = transfer_defs();
    let earlier = [
        vec![user("go")],
        unknown_round("c1", "x"),
        unknown_round("c2", "x"),
    ]
    .concat();
    let outcome = unknown_turn_outcome(
        earlier,
        vec![call("c3", "transfer_to_b"), call("c4", "x")],
        FinishReason::ToolCalls,
        16,
        2,
        one_tool(),
        &defs,
        &ModelSettings::new(),
    );
    assert_matches!(outcome.next_state, LoopState::ApplyingHandoff { .. });
}

#[test]
fn unknown_turns_arm_order() {
    let earlier = || {
        [
            vec![user("go")],
            unknown_round("c1", "x"),
            unknown_round("c2", "x"),
        ]
        .concat()
    };
    // (a) no tools and no handoffs.
    let outcome = unknown_turn_outcome(
        earlier(),
        vec![call("c3", "x")],
        FinishReason::ToolCalls,
        16,
        2,
        &[],
        &[],
        &ModelSettings::new(),
    );
    assert_matches!(
        outcome.next_state,
        LoopState::Failed(AgentError::ToolCallsWithoutTools { .. })
    );
    // (b) ToolChoice::None.
    let mut settings = ModelSettings::new();
    settings.tool_choice = Some(ToolChoice::None);
    let outcome = unknown_turn_outcome(
        earlier(),
        vec![call("c3", "x")],
        FinishReason::ToolCalls,
        16,
        2,
        one_tool(),
        &[],
        &settings,
    );
    assert_matches!(
        outcome.next_state,
        LoopState::Failed(AgentError::ToolCallsForbidden { .. })
    );
    // (c) Length.
    let outcome = unknown_turn_outcome(
        earlier(),
        vec![call("c3", "x")],
        FinishReason::Length,
        16,
        2,
        one_tool(),
        &[],
        &ModelSettings::new(),
    );
    assert_matches!(
        outcome.next_state,
        LoopState::Failed(AgentError::ToolCallsNotRun { .. })
    );
    // (d) MalformedOutput.
    let outcome = unknown_turn_outcome(
        earlier(),
        vec![call("c3", "x")],
        malformed(),
        16,
        2,
        one_tool(),
        &[],
        &ModelSettings::new(),
    );
    assert_matches!(
        outcome.next_state,
        LoopState::Failed(AgentError::ToolCallsNotRun { .. })
    );
}

#[test]
fn unknown_turns_beats_max_turns_three() {
    let earlier = [
        vec![user("go")],
        unknown_round("c1", "x"),
        unknown_round("c2", "x"),
    ]
    .concat();
    let outcome = unknown_turn_outcome(
        earlier,
        vec![call("c3", "x")],
        FinishReason::ToolCalls,
        3,
        2,
        one_tool(),
        &[],
        &ModelSettings::new(),
    );
    assert_repeated(&outcome, &["x"]);
}

const FINALIZING: &str = "Give your final answer as a JSON value that matches the `Answer` schema. Reply with ONLY the JSON value — no prose, no code fences.";

fn text_msg(role: &str, text: &str) -> Item {
    let content = vec![ContentPart::Text { text: text.into() }];
    match role {
        "user" => Item::UserMessage { content },
        _ => Item::AssistantMessage {
            content,
            agent: None,
        },
    }
}

fn finalizing_item() -> Item {
    text_msg("user", FINALIZING)
}

/// Compare item lists through their JSON form (`Item` has no `PartialEq`).
fn json_of(items: &[Item]) -> serde_json::Value {
    serde_json::to_value(items).unwrap()
}

fn tool_round() -> Vec<Item> {
    vec![
        text_msg("user", "q"),
        Item::ToolCall {
            call_id: "c1".into(),
            name: "search".into(),
            args: serde_json::json!({}),
        },
        Item::ToolResult {
            call_id: "c1".into(),
            content: vec![ContentPart::Text { text: "1".into() }],
        },
    ]
}

fn finalizing_outcome(
    conversation: &[Item],
    response: Vec<Item>,
) -> paigasus_helikon_core::TransitionOutcome {
    let output_type = OutputType::from_schema::<Answer>();
    let settings = ModelSettings::new();
    let ctx = TransitionCtx {
        tools: one_tool(),
        model_settings: &settings,
        max_turns: 16,
        conversation,
        output: Some(&output_type),
        handoffs: &[],
    };
    let state = LoopState::CallingModel {
        turn: 1,
        usage: TokenUsage::default(),
    };
    transition(
        &state,
        TransitionInput::ModelResponse {
            items: response,
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
        },
        &ctx,
    )
}

fn assert_ends_with_finalizing(outcome: paigasus_helikon_core::TransitionOutcome, base: &[Item]) {
    assert_matches!(outcome.next_state, LoopState::Finalizing { .. });
    let mut expected = base.to_vec();
    expected.push(finalizing_item());
    match outcome.next_action {
        NextAction::CallModel { request } => {
            assert_eq!(json_of(&request.messages), json_of(&expected));
        }
        other => panic!("expected CallModel, got {other:?}"),
    }
    assert_eq!(
        json_of(&outcome.conversation_appends),
        json_of(&[finalizing_item()])
    );
}

/// SMA-956: after a text answer, the finalizing request ends with a user message.
#[test]
fn finalizing_request_after_text_answer_ends_with_user_message() {
    let answer = text_msg("assistant", "It is 1.");
    let mut conversation = tool_round();
    conversation.push(answer.clone());
    let outcome = finalizing_outcome(&conversation, vec![answer]);
    assert_ends_with_finalizing(outcome, &conversation);
}

/// SMA-956: an empty answer after a tool result still gets the message.
#[test]
fn finalizing_request_after_empty_answer_ends_with_user_message() {
    let conversation = tool_round();
    let outcome = finalizing_outcome(&conversation, vec![]);
    assert_ends_with_finalizing(outcome, &conversation);
}

/// SMA-956: the `Start` to `Finalizing` arm appends nothing.
#[test]
fn start_to_finalizing_appends_nothing() {
    let output_type = OutputType::from_schema::<Answer>();
    let settings = ModelSettings::new();
    let conversation = vec![text_msg("user", "q")];
    let ctx = TransitionCtx {
        tools: &[],
        model_settings: &settings,
        max_turns: 16,
        conversation: &conversation,
        output: Some(&output_type),
        handoffs: &[],
    };
    let state = LoopState::CallingModel {
        turn: 0,
        usage: TokenUsage::default(),
    };
    let outcome = transition(
        &state,
        TransitionInput::Start {
            messages: conversation.clone(),
        },
        &ctx,
    );
    assert!(outcome.conversation_appends.is_empty());
    match outcome.next_action {
        NextAction::CallModel { request } => {
            assert_eq!(json_of(&request.messages), json_of(&conversation));
        }
        other => panic!("expected CallModel, got {other:?}"),
    }
}

/// SMA-956: without an output type, a text answer appends nothing.
#[test]
fn text_answer_without_output_type_appends_nothing() {
    let answer = text_msg("assistant", "It is 1.");
    let mut conversation = tool_round();
    conversation.push(answer.clone());
    let settings = ModelSettings::new();
    let ctx = ctx_with(16, &conversation, &settings);
    let state = LoopState::CallingModel {
        turn: 1,
        usage: TokenUsage::default(),
    };
    let outcome = transition(
        &state,
        TransitionInput::ModelResponse {
            items: vec![answer],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
        },
        &ctx,
    );
    assert_matches!(outcome.next_state, LoopState::Done(_));
    assert!(outcome.conversation_appends.is_empty());
}
