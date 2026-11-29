//! The `additionalModelRequestFields` document of a request.
//!
//! The Converse API has no field for some Anthropic request options. The
//! provider sends these options in `additionalModelRequestFields`. This
//! module holds the data and builds the JSON value.

use serde_json::{json, Map, Value};

use crate::settings::{ExtendedThinking, ReasoningFields, BINDING_BETA};

/// A tool choice that the provider sends in `additionalModelRequestFields`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AdditionalToolChoice {
    /// `{"type": "none"}`: the model must not call a tool.
    None,
    /// `{"type": "any"}`: the model must call a tool.
    Any,
    /// `{"type": "tool", "name": ...}`: the model must call the named tool.
    Tool(String),
    /// Like `Tool`, for the synthesized structured-output tool. It adds
    /// `"disable_parallel_tool_use": true`, because the stream translator
    /// rejects a response that also calls a real tool.
    Synthesized(String),
}

/// The fields that the provider sends in `additionalModelRequestFields`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct AdditionalFields {
    /// Typed tool entries, in the order that the request lists them.
    pub(crate) tools: Vec<Value>,
    /// The tool choice, if the request needs one in this document.
    pub(crate) tool_choice: Option<AdditionalToolChoice>,
    /// The Claude reasoning keys (`thinking`, `output_config`, `anthropic_beta`).
    pub(crate) reasoning: ReasoningFields,
}

impl AdditionalFields {
    /// The JSON object to send, or `None` when no field is set.
    pub(crate) fn to_value(&self) -> Option<Value> {
        let mut fields = Map::new();
        if !self.tools.is_empty() {
            fields.insert("tools".to_owned(), Value::Array(self.tools.clone()));
        }
        if let Some(choice) = &self.tool_choice {
            let value = match choice {
                AdditionalToolChoice::None => json!({"type": "none"}),
                AdditionalToolChoice::Any => json!({"type": "any"}),
                AdditionalToolChoice::Tool(name) => json!({"type": "tool", "name": name}),
                AdditionalToolChoice::Synthesized(name) => {
                    json!({"type": "tool", "name": name, "disable_parallel_tool_use": true})
                }
            };
            fields.insert("tool_choice".to_owned(), value);
        }
        let r = &self.reasoning;
        match r.thinking {
            ExtendedThinking::Enabled { budget_tokens } => {
                fields.insert(
                    "thinking".to_owned(),
                    json!({"type": "enabled", "budget_tokens": budget_tokens}),
                );
            }
            ExtendedThinking::Adaptive => {
                fields.insert(
                    "thinking".to_owned(),
                    json!({
                        "type": "adaptive",
                        "block_binding": {"prefix_mismatch_behavior": "drop_block"}
                    }),
                );
            }
            ExtendedThinking::Disabled => {}
        }
        if let Some(effort) = r.effort {
            fields.insert(
                "output_config".to_owned(),
                json!({"effort": effort.as_str()}),
            );
        }
        let mut beta = r.anthropic_beta.clone();
        if r.thinking == ExtendedThinking::Adaptive && !beta.iter().any(|b| b == BINDING_BETA) {
            beta.push(BINDING_BETA.to_owned());
        }
        if !beta.is_empty() {
            fields.insert("anthropic_beta".to_owned(), json!(beta));
        }
        (!fields.is_empty()).then_some(Value::Object(fields))
    }

    /// `true` when the tool choice forces a tool call (`any` or `tool`).
    pub(crate) fn is_forced(&self) -> bool {
        matches!(
            self.tool_choice,
            Some(
                AdditionalToolChoice::Any
                    | AdditionalToolChoice::Tool(_)
                    | AdditionalToolChoice::Synthesized(_)
            )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Effort, ExtendedThinking};

    #[test]
    fn empty_fields_give_no_value() {
        assert_eq!(AdditionalFields::default().to_value(), None);
    }

    #[test]
    fn choices_have_the_anthropic_shape() {
        let f = |c| {
            AdditionalFields {
                tool_choice: Some(c),
                ..Default::default()
            }
            .to_value()
            .unwrap()
        };
        assert_eq!(
            f(AdditionalToolChoice::None),
            json!({"tool_choice": {"type": "none"}})
        );
        assert_eq!(
            f(AdditionalToolChoice::Any),
            json!({"tool_choice": {"type": "any"}})
        );
        assert_eq!(
            f(AdditionalToolChoice::Tool("memory".into())),
            json!({"tool_choice": {"type": "tool", "name": "memory"}})
        );
    }

    #[test]
    fn tools_are_sent_in_order() {
        let v = AdditionalFields {
            tools: vec![json!({"a":1}), json!({"b":2})],
            ..Default::default()
        }
        .to_value();
        assert_eq!(v, Some(json!({"tools": [{"a":1}, {"b":2}]})));
    }

    #[test]
    fn synthesized_choice_disables_parallel_calls() {
        let v = AdditionalFields {
            tool_choice: Some(AdditionalToolChoice::Synthesized("out".into())),
            ..Default::default()
        };
        assert_eq!(
            v.to_value(),
            Some(json!({"tool_choice": {
                "type": "tool", "name": "out", "disable_parallel_tool_use": true
            }}))
        );
        assert!(v.is_forced());
    }

    #[test]
    fn only_any_and_tool_are_forced() {
        let f = |c| {
            AdditionalFields {
                tool_choice: c,
                ..Default::default()
            }
            .is_forced()
        };
        assert!(!f(None));
        assert!(!f(Some(AdditionalToolChoice::None)));
        assert!(f(Some(AdditionalToolChoice::Any)));
        assert!(f(Some(AdditionalToolChoice::Tool("x".into()))));
    }

    fn f(reasoning: ReasoningFields) -> Option<Value> {
        AdditionalFields {
            reasoning,
            ..Default::default()
        }
        .to_value()
    }

    fn rf(thinking: ExtendedThinking, beta: &[&str]) -> ReasoningFields {
        ReasoningFields {
            thinking,
            effort: None,
            anthropic_beta: beta.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn disabled_writes_no_reasoning_key() {
        assert_eq!(f(ReasoningFields::default()), None);
    }

    #[test]
    fn enabled_writes_budget() {
        assert_eq!(
            f(rf(
                ExtendedThinking::Enabled {
                    budget_tokens: 2048
                },
                &[]
            )),
            Some(json!({"thinking": {"type": "enabled", "budget_tokens": 2048}}))
        );
    }

    #[test]
    fn adaptive_writes_binding_and_beta() {
        assert_eq!(
            f(rf(ExtendedThinking::Adaptive, &[])),
            Some(json!({
                "thinking": {"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}},
                "anthropic_beta": ["thinking-binding-controls-2026-08-01"]
            }))
        );
    }

    #[test]
    fn effort_writes_output_config() {
        for e in [
            Effort::Low,
            Effort::Medium,
            Effort::High,
            Effort::XHigh,
            Effort::Max,
        ] {
            let r = ReasoningFields {
                effort: Some(e),
                ..Default::default()
            };
            assert_eq!(f(r), Some(json!({"output_config": {"effort": e.as_str()}})));
        }
    }

    #[test]
    fn beta_order_then_binding_once() {
        let v = f(rf(
            ExtendedThinking::Adaptive,
            &[
                "interleaved-thinking-2025-05-14",
                "thinking-binding-controls-2026-08-01",
            ],
        ))
        .unwrap();
        assert_eq!(
            v["anthropic_beta"],
            json!([
                "interleaved-thinking-2025-05-14",
                "thinking-binding-controls-2026-08-01"
            ])
        );
        let v = f(rf(ExtendedThinking::Adaptive, &["b"])).unwrap();
        assert_eq!(
            v["anthropic_beta"],
            json!(["b", "thinking-binding-controls-2026-08-01"])
        );
        assert_eq!(
            f(rf(ExtendedThinking::Disabled, &["b"])),
            Some(json!({"anthropic_beta": ["b"]}))
        );
    }

    #[test]
    fn reasoning_keys_join_tool_choice() {
        let v = AdditionalFields {
            tool_choice: Some(AdditionalToolChoice::None),
            reasoning: rf(ExtendedThinking::Adaptive, &[]),
            ..Default::default()
        }
        .to_value()
        .unwrap();
        assert_eq!(v["tool_choice"], json!({"type": "none"}));
        assert_eq!(v["thinking"]["type"], json!("adaptive"));
    }

    #[test]
    fn reasoning_never_forces() {
        for thinking in [
            ExtendedThinking::Disabled,
            ExtendedThinking::Enabled { budget_tokens: 1 },
            ExtendedThinking::Adaptive,
        ] {
            let a = AdditionalFields {
                reasoning: ReasoningFields {
                    thinking,
                    effort: Some(Effort::Max),
                    anthropic_beta: vec!["b".into()],
                },
                ..Default::default()
            };
            assert!(!a.is_forced());
        }
    }
}
