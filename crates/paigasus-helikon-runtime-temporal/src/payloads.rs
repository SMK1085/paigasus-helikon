//! Wire-format payload types exchanged between the Temporal workflow and its activities.

use paigasus_helikon_core::{AgentEvent, ContentPart, Item, ModelTurn, TokenUsage};
use serde::{Deserialize, Serialize};

use crate::error::ErrorKindPayload;

/// Driver configuration for the Temporal runtime.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriverConfig {
    /// Maximum number of turns the agent may execute before hitting the budget.
    pub max_turns: u32,
    /// Limit on concurrent tool calls; None = no limit.
    pub parallel_tool_call_limit: Option<usize>,
}

/// Input envelope for the Temporal workflow.
///
/// Seeds the durable run with the agent name, conversation history,
/// configuration, and timeout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowInput {
    /// Agent name to invoke.
    pub agent_name: String,
    /// Session snapshot plus new-turn messages.
    ///
    /// The workflow seeds the system message from the render_instructions
    /// activity result; this field contains user messages and prior turn
    /// items but NOT a system item.
    pub conversation: Vec<Item>,
    /// Runtime configuration (turn budget, tool call limits).
    pub config: DriverConfig,
    /// Run timeout as milliseconds; None = no deadline.
    pub timeout_ms: Option<u64>,
    /// Optional, explicit request-scoped seed the worker's seeded ctx factory
    /// reconstitutes into a `Ctx`. `#[serde(default)]` so pre-SMA-455 payloads
    /// (which lack the field) still deserialize. Recorded in Temporal history —
    /// keep it small and secret-free.
    #[serde(default)]
    pub ctx_seed: Option<serde_json::Value>,
}

/// A reassembled model turn, wrapped for Temporal serialization.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelTurnResult(
    /// The underlying [`ModelTurn`] produced by the model.
    pub ModelTurn,
);

/// The final successful output of an agent run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalOutputPayload {
    /// Content items the agent produced (text, tool calls, etc.).
    pub content: Vec<ContentPart>,
    /// Cumulative token usage for the run.
    pub usage: TokenUsage,
}

/// The terminal status of a durable run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RunStatusPayload {
    /// Run succeeded with a final output.
    Completed(FinalOutputPayload),
    /// Run failed with an agent error.
    AgentFailed(ErrorKindPayload),
    /// Run was externally cancelled.
    Cancelled,
    /// Run exceeded its timeout deadline.
    TimedOut,
}

/// The complete outcome of a durable agent run.
///
/// Combines the terminal status, event stream history, and cumulative usage.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DurableRunOutcome {
    /// The terminal run status.
    pub status: RunStatusPayload,
    /// All agent events emitted during the run.
    pub events: Vec<AgentEvent>,
    /// Cumulative token usage across the entire run.
    pub usage: TokenUsage,
}

/// The input of the `live_events` query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LiveEventsQuery {
    /// The number of events that the client already has.
    pub(crate) offset: u64,
}

/// The result of the `live_events` query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LiveEventsPage {
    /// The next events. A page never holds a terminal event.
    pub(crate) events: Vec<AgentEvent>,
    /// `true` if one more event exists for a later page.
    pub(crate) has_more: bool,
}

/// The limit for the sum of the serialized events in one [`LiveEventsPage`].
pub(crate) const LIVE_EVENTS_PAGE_MAX_BYTES: usize = 1_048_576;

/// The page of `log` that starts at `offset`.
///
/// The page stops before the first terminal event, because that event comes
/// only from the run outcome. It holds at least one event, if one exists, also
/// when that event is larger than `max_bytes`.
pub(crate) fn live_events_page(
    log: &[AgentEvent],
    offset: u64,
    max_bytes: usize,
) -> LiveEventsPage {
    let end = log
        .iter()
        .position(AgentEvent::is_terminal)
        .unwrap_or(log.len());
    let start = usize::try_from(offset).map_or(end, |offset| offset.min(end));

    let mut events = Vec::new();
    let mut bytes = 0_usize;
    for event in &log[start..end] {
        let size = serde_json::to_vec(event).map_or(0, |json| json.len());
        bytes = bytes.saturating_add(size);
        if bytes > max_bytes && !events.is_empty() {
            break;
        }
        events.push(event.clone());
    }

    let has_more = start + events.len() < end;
    LiveEventsPage { events, has_more }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_input_ctx_seed_roundtrips_and_defaults() {
        // present
        let input = WorkflowInput {
            agent_name: "a".to_owned(),
            conversation: vec![],
            config: DriverConfig {
                max_turns: 4,
                parallel_tool_call_limit: None,
            },
            timeout_ms: None,
            ctx_seed: Some(serde_json::json!({"tenant": "acme"})),
        };
        let json = serde_json::to_string(&input).expect("serialize");
        let back: WorkflowInput = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.ctx_seed, Some(serde_json::json!({"tenant": "acme"})));

        // legacy payload without the field deserializes to None
        let legacy = r#"{"agent_name":"a","conversation":[],"config":{"max_turns":4,"parallel_tool_call_limit":null},"timeout_ms":null}"#;
        let back: WorkflowInput = serde_json::from_str(legacy).expect("legacy deserialize");
        assert_eq!(back.ctx_seed, None);
    }

    fn turns(count: u32) -> Vec<AgentEvent> {
        (0..count)
            .map(|_| AgentEvent::TurnStarted { turn: 0 })
            .collect()
    }

    fn run_to_completion() -> Vec<AgentEvent> {
        vec![
            AgentEvent::RunStarted {
                agent: "a".to_owned(),
            },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ]
    }

    #[test]
    fn page_starts_at_the_offset() {
        let page = live_events_page(&turns(3), 1, LIVE_EVENTS_PAGE_MAX_BYTES);
        assert_eq!(page.events.len(), 2);
        assert!(!page.has_more);
    }

    #[test]
    fn page_past_the_end_is_empty() {
        for offset in [9, u64::MAX] {
            let page = live_events_page(&turns(3), offset, LIVE_EVENTS_PAGE_MAX_BYTES);
            assert!(page.events.is_empty(), "offset {offset}");
            assert!(!page.has_more, "offset {offset}");
        }
    }

    #[test]
    fn page_stops_before_a_terminal() {
        let log = run_to_completion();

        let page = live_events_page(&log, 0, LIVE_EVENTS_PAGE_MAX_BYTES);
        assert_eq!(page.events.len(), 1);
        assert!(!page.has_more);

        let page = live_events_page(&log, 1, LIVE_EVENTS_PAGE_MAX_BYTES);
        assert!(page.events.is_empty());
        assert!(!page.has_more);
    }

    #[test]
    fn page_respects_the_byte_limit() {
        let log = turns(3);
        let one = serde_json::to_vec(&log[0]).expect("serialize").len();

        let page = live_events_page(&log, 0, one * 3 / 2);
        assert_eq!(page.events.len(), 1);
        assert!(page.has_more);

        let two = one + serde_json::to_vec(&log[1]).expect("serialize").len();
        let page = live_events_page(&log, 0, two);
        assert_eq!(page.events.len(), 2);
        assert!(page.has_more);
    }

    #[test]
    fn page_returns_one_oversized_event() {
        let page = live_events_page(&turns(1), 0, 1);
        assert_eq!(page.events.len(), 1);
        assert!(!page.has_more);
    }

    #[test]
    fn test_durable_run_outcome_completed_roundtrip() {
        let outcome = DurableRunOutcome {
            status: RunStatusPayload::Completed(FinalOutputPayload {
                content: vec![ContentPart::Text {
                    text: "Hello".to_string(),
                }],
                usage: TokenUsage::default(),
            }),
            events: vec![],
            usage: TokenUsage::default(),
        };

        let json = serde_json::to_string(&outcome).expect("serialize");
        let deserialized: DurableRunOutcome = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(
            serde_json::to_value(&outcome).unwrap(),
            serde_json::to_value(&deserialized).unwrap()
        );
    }

    #[test]
    fn test_durable_run_outcome_cancelled_roundtrip() {
        let outcome = DurableRunOutcome {
            status: RunStatusPayload::Cancelled,
            events: vec![],
            usage: TokenUsage::default(),
        };

        let json = serde_json::to_string(&outcome).expect("serialize");
        let deserialized: DurableRunOutcome = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(
            serde_json::to_value(&outcome).unwrap(),
            serde_json::to_value(&deserialized).unwrap()
        );
    }

    #[test]
    fn test_durable_run_outcome_timedout_roundtrip() {
        let outcome = DurableRunOutcome {
            status: RunStatusPayload::TimedOut,
            events: vec![],
            usage: TokenUsage::default(),
        };

        let json = serde_json::to_string(&outcome).expect("serialize");
        let deserialized: DurableRunOutcome = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(
            serde_json::to_value(&outcome).unwrap(),
            serde_json::to_value(&deserialized).unwrap()
        );
    }

    #[test]
    fn test_durable_run_outcome_agent_failed_roundtrip() {
        let outcome = DurableRunOutcome {
            status: RunStatusPayload::AgentFailed(ErrorKindPayload::MaxTurnsExceeded(16)),
            events: vec![],
            usage: TokenUsage::default(),
        };

        let json = serde_json::to_string(&outcome).expect("serialize");
        let deserialized: DurableRunOutcome = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(
            serde_json::to_value(&outcome).unwrap(),
            serde_json::to_value(&deserialized).unwrap()
        );
    }

    /// An old history holds `Other("malformed_tool_use")` for a malformed stop.
    /// This guards that the old payload still decodes as `Other`; a serde alias
    /// to `MalformedOutput` would change replay (SMA-870 section 8).
    #[test]
    fn malformed_tool_use_old_other_value_still_decodes_as_other() {
        use paigasus_helikon_core::FinishReason;
        let json = r#"{"finish_reason":{"Other":"malformed_tool_use"},"items":[],"usage":{"cached_input_tokens":0,"input_tokens":0,"output_tokens":0,"reasoning_tokens":0,"total_tokens":0}}"#;
        let back: ModelTurnResult = serde_json::from_str(json).expect("deserialize");
        assert_eq!(
            back.0.finish_reason,
            FinishReason::Other("malformed_tool_use".into())
        );
    }

    #[test]
    fn model_turn_result_malformed_output_roundtrips() {
        use paigasus_helikon_core::FinishReason;
        let result = ModelTurnResult(ModelTurn::new(
            vec![],
            TokenUsage::default(),
            FinishReason::MalformedOutput("x".into()),
        ));
        let json = serde_json::to_string(&result).expect("serialize");
        assert!(json.contains(r#"{"MalformedOutput":"x"}"#), "got: {json}");
        let back: ModelTurnResult = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            back.0.finish_reason,
            FinishReason::MalformedOutput("x".into())
        );
    }
}
