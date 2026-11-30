//! Per-handle policy for the forced tool choice and the structured-output path.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::family::{rejects_forced_tool_choice, ModelFamily};

/// The wire path that carries a structured-output or forced-tool request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputPath {
    /// Use a synthetic forced tool.
    ForcedTool,
    /// Use the native structured-output field.
    Native,
}

/// A notice that the native path changes the request. Each kind is logged once per handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeNotice {
    /// `ToolChoice::Required` is omitted.
    RequiredOmitted,
    /// `ToolChoice::Tool` is omitted.
    ToolOmitted,
    /// `ResponseFormat::JsonObject` degrades to text.
    JsonObjectAsText,
}

/// State that selects the output path for one model handle.
#[derive(Debug)]
pub(crate) struct ForcedChoicePolicy {
    rejects_static: bool,
    thinking: bool,
    learned: AtomicBool,
    family: ModelFamily,
    warned: [AtomicBool; 3],
}

impl ForcedChoicePolicy {
    /// Make a policy. The static rule comes from the model id.
    /// It applies only when `family` supports a forced tool choice.
    /// With `thinking` set, the policy selects the native path from the first request.
    pub(crate) fn new(model_id: &str, family: ModelFamily, thinking: bool) -> Self {
        Self::with_rule(
            family.supports_forced_tool_choice() && rejects_forced_tool_choice(model_id),
            family,
            thinking,
        )
    }

    /// Make a policy with no static rule.
    #[cfg(test)]
    pub(crate) fn without_static_rule(family: ModelFamily) -> Self {
        Self::with_rule(false, family, false)
    }

    fn with_rule(rejects_static: bool, family: ModelFamily, thinking: bool) -> Self {
        Self {
            rejects_static,
            thinking,
            learned: AtomicBool::new(false),
            family,
            warned: [
                AtomicBool::new(false),
                AtomicBool::new(false),
                AtomicBool::new(false),
            ],
        }
    }

    /// The model family of this handle.
    pub(crate) fn family(&self) -> ModelFamily {
        self.family
    }

    /// The output path for the next request.
    pub(crate) fn path(&self) -> OutputPath {
        if self.thinking || self.rejects_static || self.learned.load(Ordering::SeqCst) {
            OutputPath::Native
        } else {
            OutputPath::ForcedTool
        }
    }

    /// Record that the service rejected a forced tool choice. Returns `true` only for the first call.
    pub(crate) fn record_rejection(&self) -> bool {
        !self.learned.swap(true, Ordering::SeqCst)
    }

    /// Returns `true` only the first time for each notice kind.
    pub(crate) fn first_notice(&self, n: NativeNotice) -> bool {
        !self.warned[n as usize].swap(true, Ordering::SeqCst)
    }

    /// The text of a notice. With thinking on, it names thinking as the cause.
    pub(crate) fn notice_text(&self, n: NativeNotice) -> &'static str {
        match (n, self.thinking) {
            (NativeNotice::RequiredOmitted, true) => {
                "ToolChoice::Required is omitted: extended thinking is on, and the API rejects a forced tool choice with thinking"
            }
            (NativeNotice::ToolOmitted, true) => {
                "ToolChoice::Tool is omitted: extended thinking is on, and the API rejects a forced tool choice with thinking"
            }
            (NativeNotice::RequiredOmitted, false) => {
                "ToolChoice::Required is omitted: this model rejects a forced tool choice"
            }
            (NativeNotice::ToolOmitted, false) => {
                "ToolChoice::Tool is omitted: this model rejects a forced tool choice"
            }
            (NativeNotice::JsonObjectAsText, _) => {
                "ResponseFormat::JsonObject degrades to text: native output cannot express a free-form object"
            }
        }
    }

    /// Log the notice once per handle.
    pub(crate) fn note(&self, n: NativeNotice, model_id: &str) {
        if !self.first_notice(n) {
            return;
        }
        let text = self.notice_text(n);
        tracing::warn!(target: "paigasus::bedrock::translate", model_id = %model_id, "{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ModelFamily::Anthropic;

    #[test]
    fn path_for_each_combination() {
        assert_eq!(
            ForcedChoicePolicy::new("global.anthropic.claude-sonnet-5-5", Anthropic, false).path(),
            OutputPath::Native
        );
        assert_eq!(
            ForcedChoicePolicy::new("global.anthropic.claude-sonnet-5", Anthropic, false).path(),
            OutputPath::ForcedTool
        );
        let p = ForcedChoicePolicy::without_static_rule(Anthropic);
        assert_eq!(p.path(), OutputPath::ForcedTool);
        assert!(p.record_rejection());
        assert_eq!(p.path(), OutputPath::Native);
        let both = ForcedChoicePolicy::new("us.anthropic.claude-opus-5-5", Anthropic, false);
        both.record_rejection();
        assert_eq!(both.path(), OutputPath::Native);
    }

    const HAIKU45: &str = "anthropic.claude-haiku-4-5-20251001-v1:0";
    const FORCED_TEXT: &str =
        "extended thinking is on, and the API rejects a forced tool choice with thinking";

    #[test]
    fn thinking_selects_native_from_the_first_request() {
        assert_eq!(
            ForcedChoicePolicy::new(HAIKU45, Anthropic, true).path(),
            OutputPath::Native
        );
        assert_eq!(
            ForcedChoicePolicy::new(HAIKU45, Anthropic, false).path(),
            OutputPath::ForcedTool
        );
    }

    #[test]
    fn thinking_notice_text_names_thinking() {
        let p = ForcedChoicePolicy::new(HAIKU45, Anthropic, true);
        assert_eq!(
            p.notice_text(NativeNotice::RequiredOmitted),
            format!("ToolChoice::Required is omitted: {FORCED_TEXT}")
        );
        assert_eq!(
            p.notice_text(NativeNotice::ToolOmitted),
            format!("ToolChoice::Tool is omitted: {FORCED_TEXT}")
        );
        assert_eq!(
            p.notice_text(NativeNotice::JsonObjectAsText),
            "ResponseFormat::JsonObject degrades to text: native output cannot express a free-form object"
        );
    }

    #[test]
    fn static_rule_notice_text_is_unchanged() {
        let p = ForcedChoicePolicy::new("global.anthropic.claude-sonnet-5-5", Anthropic, false);
        assert_eq!(
            p.notice_text(NativeNotice::RequiredOmitted),
            "ToolChoice::Required is omitted: this model rejects a forced tool choice"
        );
    }

    #[test]
    fn record_rejection_is_true_only_once_across_threads() {
        let p = std::sync::Arc::new(ForcedChoicePolicy::without_static_rule(Anthropic));
        let firsts: usize = (0..8)
            .map(|_| {
                let p = p.clone();
                std::thread::spawn(move || p.record_rejection())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap() as usize)
            .sum();
        assert_eq!(firsts, 1);
    }

    #[test]
    fn first_notice_is_true_once_per_kind() {
        let p = ForcedChoicePolicy::without_static_rule(Anthropic);
        assert!(p.first_notice(NativeNotice::RequiredOmitted));
        assert!(!p.first_notice(NativeNotice::RequiredOmitted));
        assert!(p.first_notice(NativeNotice::ToolOmitted));
        assert!(p.first_notice(NativeNotice::JsonObjectAsText));
    }
}
