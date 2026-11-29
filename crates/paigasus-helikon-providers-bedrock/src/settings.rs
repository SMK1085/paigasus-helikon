//! Claude reasoning settings for the Bedrock Converse provider.
//!
//! The settings go in `additionalModelRequestFields` of the Converse request.
//! They apply to the Anthropic model family only.

/// The beta flag that turns on the `block_binding` controls.
// A later task reads it in the request translation.
#[allow(dead_code)]
pub(crate) const BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// Configuration for Claude extended and adaptive thinking on Bedrock.
///
/// The provider sends the keys in `additionalModelRequestFields`.
///
/// **Model compatibility.** The probes of this provider found these results:
/// - Claude Sonnet 5.5 accepts `Adaptive` and an effort level.
/// - Claude Sonnet 4.6 and Claude Opus 4.6 accept `Adaptive`.
/// - Claude Haiku 4.5 accepts `Enabled { .. }` and takes no effort level.
///
/// Newer models reject `Enabled { .. }` with a validation error. Use
/// `Adaptive` for them.
///
/// **Prefix check.** With `Adaptive`, the provider also sends
/// `block_binding.prefix_mismatch_behavior = "drop_block"` and the
/// `thinking-binding-controls-2026-08-01` flag in `anthropic_beta`.
/// Sometimes the history before a thinking block changed, for example after
/// a hand-off with other `system` text or tools. Then the API drops that
/// block and every later thinking block. The model loses that reasoning. The
/// request does not fail.
///
/// With `Enabled`, the provider sends no binding.
///
/// Bedrock requires `budget_tokens` to be less than `max_tokens` for
/// `Enabled`. The builder checks this when you set
/// `max_output_tokens_default`.
///
/// On Bedrock, Claude does not think unless you set this value. The
/// `reasoning` capability of the model follows this setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExtendedThinking {
    /// No `thinking` field in the request. Claude on Bedrock does not think.
    #[default]
    Disabled,
    /// `thinking: { type: "enabled", budget_tokens: N }`.
    Enabled {
        /// Maximum tokens the model may spend on internal reasoning.
        budget_tokens: u32,
    },
    /// `thinking: { type: "adaptive", block_binding: { prefix_mismatch_behavior: "drop_block" } }`.
    /// The model picks the budget. The provider adds the binding flag to
    /// `anthropic_beta`.
    Adaptive,
}

/// Effort level of the model. The provider sends it as
/// `output_config: { effort: "<level>" }` in `additionalModelRequestFields`.
///
/// The builder sends no effort by default. The model then uses its own
/// default. A higher effort makes thinking more likely. Some models reject
/// the field. For example, Claude Haiku 4.5 takes no effort level. Set it
/// only for a model that supports effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Effort {
    /// `"low"`. The model spends the least effort.
    Low,
    /// `"medium"`. This is the default of some models.
    Medium,
    /// `"high"`. The model thinks more often and more deeply.
    High,
    /// `"xhigh"`. A level above `High`.
    XHigh,
    /// `"max"`. The model spends the most effort.
    Max,
}

impl Effort {
    /// The wire string of the level.
    // A later task reads it in the request translation.
    #[allow(dead_code)]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        }
    }
}

/// The reasoning settings of one built model.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ReasoningFields {
    /// The thinking mode.
    pub(crate) thinking: ExtendedThinking,
    /// The effort level, when set.
    pub(crate) effort: Option<Effort>,
    /// The `anthropic_beta` flags the caller set.
    pub(crate) anthropic_beta: Vec<String>,
}

impl ReasoningFields {
    /// `true` when thinking is on.
    pub(crate) fn is_thinking(&self) -> bool {
        self.thinking != ExtendedThinking::Disabled
    }

    /// `true` when the caller set any reasoning setting.
    pub(crate) fn is_set(&self) -> bool {
        self.is_thinking() || self.effort.is_some() || !self.anthropic_beta.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_thinking_default_is_disabled() {
        assert_eq!(ExtendedThinking::default(), ExtendedThinking::Disabled);
    }

    #[test]
    fn effort_wire_strings() {
        assert_eq!(Effort::Low.as_str(), "low");
        assert_eq!(Effort::Medium.as_str(), "medium");
        assert_eq!(Effort::High.as_str(), "high");
        assert_eq!(Effort::XHigh.as_str(), "xhigh");
        assert_eq!(Effort::Max.as_str(), "max");
    }
}
