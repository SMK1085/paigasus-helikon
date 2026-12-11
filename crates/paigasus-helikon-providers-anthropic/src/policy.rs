//! Per-handle policy for the forced tool choice and the structured-output path.

use std::sync::atomic::{AtomicBool, Ordering};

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
    /// The schema transform removed `anyOf` branches that accept no value.
    BranchesRemoved,
    /// The schema transform closed an object schema that declares no `properties`.
    FreeObjectClosed,
}

/// The input pointers that the schema transform reports for the pointer notices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SchemaPointers {
    /// Input pointers of the removed branches ([`NativeNotice::BranchesRemoved`]).
    pub(crate) removed_branches: Vec<String>,
    /// Input pointers of the closed free-form objects ([`NativeNotice::FreeObjectClosed`]).
    pub(crate) closed_free_objects: Vec<String>,
}

/// Returns `true` when the model is known to reject a forced `tool_choice`.
///
/// The models in this list are Claude Sonnet 5.5, Claude Opus 5.5 and Claude
/// Fable 5.2. A stale list costs one rejected request, because the policy
/// learns the rejection at run time.
pub(crate) fn rejects_forced_tool_choice(model_id: &str) -> bool {
    let id = model_id.to_ascii_lowercase();
    ["claude-sonnet-5-5", "claude-opus-5-5", "claude-fable-5-2"]
        .iter()
        .any(|name| id.contains(name))
}

/// State that selects the output path for one model handle.
#[derive(Debug)]
pub(crate) struct ForcedChoicePolicy {
    rejects_static: bool,
    manual_thinking: bool,
    learned: AtomicBool,
    warned: [AtomicBool; 5],
}

impl ForcedChoicePolicy {
    /// Make a policy. The static rule comes from the model id.
    /// With `manual_thinking` set, the policy selects the native path from the first request.
    pub(crate) fn new(model_id: &str, manual_thinking: bool) -> Self {
        Self::with_rule(rejects_forced_tool_choice(model_id), manual_thinking)
    }

    /// Make a policy with no static rule.
    #[cfg(test)]
    pub(crate) fn without_static_rule(manual_thinking: bool) -> Self {
        Self::with_rule(false, manual_thinking)
    }

    fn with_rule(rejects_static: bool, manual_thinking: bool) -> Self {
        Self {
            rejects_static,
            manual_thinking,
            learned: AtomicBool::new(false),
            warned: std::array::from_fn(|_| AtomicBool::new(false)),
        }
    }

    /// The output path for the next request.
    pub(crate) fn path(&self) -> OutputPath {
        if self.manual_thinking || self.rejects_static || self.learned.load(Ordering::SeqCst) {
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

    /// The text of a notice. With manual thinking on, it names thinking as the cause.
    pub(crate) fn notice_text(&self, n: NativeNotice) -> &'static str {
        match (n, self.manual_thinking) {
            (NativeNotice::RequiredOmitted, true) => {
                "ToolChoice::Required is omitted: manual extended thinking is on, and the API rejects a forced tool choice with it"
            }
            (NativeNotice::ToolOmitted, true) => {
                "ToolChoice::Tool is omitted: manual extended thinking is on, and the API rejects a forced tool choice with it"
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
            (NativeNotice::BranchesRemoved, _) => {
                "native output removed schema branches that accept no value"
            }
            (NativeNotice::FreeObjectClosed, _) => {
                "native output closed an object schema that declares no properties; it accepts only {}"
            }
        }
    }

    /// Log the notice once per handle.
    pub(crate) fn note(&self, n: NativeNotice, model_id: &str) {
        if !self.first_notice(n) {
            return;
        }
        let text = self.notice_text(n);
        tracing::warn!(target: "paigasus::anthropic::translate", model_id = %model_id, "{text}");
    }

    /// Log each notice once per handle and kind. A pointer notice also logs its input pointers
    /// from `pointers` as the field `pointers`, joined with `, `.
    pub(crate) fn note_all(
        &self,
        notices: &[NativeNotice],
        pointers: &SchemaPointers,
        model_id: &str,
    ) {
        for &n in notices {
            let list = match n {
                NativeNotice::BranchesRemoved => &pointers.removed_branches,
                NativeNotice::FreeObjectClosed => &pointers.closed_free_objects,
                _ => {
                    self.note(n, model_id);
                    continue;
                }
            };
            if !self.first_notice(n) {
                continue;
            }
            let text = self.notice_text(n);
            let pointers = list.join(", ");
            tracing::warn!(
                target: "paigasus::anthropic::translate",
                model_id = %model_id,
                pointers = %pointers,
                "{text}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn rejects_forced_tool_choice_matches_known_models() {
        for id in [
            "claude-sonnet-5-5",
            "claude-opus-5-5",
            "claude-fable-5-2",
            "claude-sonnet-5-5-20261101",
            "CLAUDE-OPUS-5-5",
            "us.anthropic.claude-sonnet-5-5",
            "anthropic/claude-opus-5-5",
            "claude-fable-5-2@20261101",
        ] {
            assert!(rejects_forced_tool_choice(id), "id={id}");
        }
    }

    #[test]
    fn rejects_forced_tool_choice_skips_other_models() {
        for id in [
            "claude-sonnet-5",
            "claude-opus-5",
            "claude-haiku-5-5",
            "claude-fable-5",
            "claude-fable-5-1",
            "claude-sonnet-4-6",
            "",
        ] {
            assert!(!rejects_forced_tool_choice(id), "id={id}");
        }
    }

    #[test]
    fn path_for_each_input() {
        for rejects_static in [false, true] {
            for manual_thinking in [false, true] {
                for learned in [false, true] {
                    let p = ForcedChoicePolicy::with_rule(rejects_static, manual_thinking);
                    if learned {
                        p.record_rejection();
                    }
                    let want = if rejects_static || manual_thinking || learned {
                        OutputPath::Native
                    } else {
                        OutputPath::ForcedTool
                    };
                    assert_eq!(
                        p.path(),
                        want,
                        "{rejects_static} {manual_thinking} {learned}"
                    );
                }
            }
        }
    }

    #[test]
    fn record_rejection_true_only_once() {
        let p = ForcedChoicePolicy::without_static_rule(false);
        assert!(p.record_rejection());
        assert!(!p.record_rejection());
    }

    #[test]
    fn record_rejection_once_across_two_threads() {
        let p = Arc::new(ForcedChoicePolicy::without_static_rule(false));
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let (p, b) = (p.clone(), barrier.clone());
                std::thread::spawn(move || {
                    b.wait();
                    p.record_rejection()
                })
            })
            .collect();
        let firsts = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|first| *first)
            .count();
        assert_eq!(firsts, 1);
    }

    #[test]
    fn first_notice_once_per_kind() {
        let p = ForcedChoicePolicy::without_static_rule(false);
        assert!(p.first_notice(NativeNotice::RequiredOmitted));
        assert!(!p.first_notice(NativeNotice::RequiredOmitted));
        assert!(p.first_notice(NativeNotice::ToolOmitted));
        assert!(p.first_notice(NativeNotice::JsonObjectAsText));
    }

    #[test]
    fn notice_text_names_thinking_when_manual() {
        let manual = ForcedChoicePolicy::without_static_rule(true);
        let plain = ForcedChoicePolicy::without_static_rule(false);
        for n in [NativeNotice::RequiredOmitted, NativeNotice::ToolOmitted] {
            assert!(manual.notice_text(n).contains("thinking"));
            assert!(plain
                .notice_text(n)
                .contains("rejects a forced tool choice"));
        }
    }

    #[test]
    fn pointer_notices_have_text_and_are_logged_once() {
        let p = ForcedChoicePolicy::without_static_rule(false);
        assert_eq!(
            p.notice_text(NativeNotice::BranchesRemoved),
            "native output removed schema branches that accept no value"
        );
        assert_eq!(
            p.notice_text(NativeNotice::FreeObjectClosed),
            "native output closed an object schema that declares no properties; it accepts only {}"
        );
        assert!(p.first_notice(NativeNotice::BranchesRemoved));
        assert!(!p.first_notice(NativeNotice::BranchesRemoved));
        assert!(p.first_notice(NativeNotice::FreeObjectClosed));
    }

    #[test]
    fn note_all_marks_each_kind_once() {
        let p = ForcedChoicePolicy::without_static_rule(false);
        let pointers = SchemaPointers {
            removed_branches: vec!["/anyOf/1".into()],
            closed_free_objects: vec![],
        };
        let all = [
            NativeNotice::BranchesRemoved,
            NativeNotice::RequiredOmitted,
            NativeNotice::BranchesRemoved,
        ];
        p.note_all(&all, &pointers, "m");
        assert!(!p.first_notice(NativeNotice::BranchesRemoved));
        assert!(!p.first_notice(NativeNotice::RequiredOmitted));
        assert!(p.first_notice(NativeNotice::FreeObjectClosed));
        assert!(p.first_notice(NativeNotice::ToolOmitted));
    }
}
