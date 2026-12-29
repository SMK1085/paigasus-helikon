//! KNOWN_MODELS capability lookup.
//!
//! Hardcoded table per [SMA-316 spec § Capabilities] — OpenAI exposes no
//! machine-readable capability manifest. Unknown ids fall through to
//! conservative defaults; callers can override via
//! [`crate::OpenAiModelBuilder::with_capabilities`].
//!
//! [SMA-316 spec § Capabilities]: ../../../../docs/superpowers/specs/2026-05-26-sma-316-openai-provider-design.md

use crate::builder::ReasoningEffort;
use paigasus_helikon_core::ModelCapabilities;

/// Which OpenAI endpoint family a model targets.
///
/// Crate-internal because it lives on the `OpenAiModel`'s
/// backend-dispatch surface, not the public builder API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Backend {
    /// Chat Completions (`/v1/chat/completions`).
    Chat,
    /// Responses API (`/v1/responses`).
    Responses,
}

/// Conservative capability defaults for ids absent from [`KNOWN_MODELS`].
///
/// `parallel_tool_calls` is intentionally `false` — most OpenAI-compatible
/// proxies (vLLM, LiteLLM, Ollama, llama.cpp) don't support parallel tool
/// calls, and a loop that expects multiple-call responses fails worse than
/// one that expects single-call.
pub(crate) const fn conservative_defaults() -> ModelCapabilities {
    ModelCapabilities::empty().with_streaming().with_tools()
    // parallel_tool_calls intentionally not set — see doc comment
}

/// The ids that keep `tools` on Chat Completions with the effort `none`.
///
/// For these ids, OpenAI accepts function tools there only with this effort. A
/// live run showed that `gpt-6-luna`, `gpt-6-sol` and `gpt-5.6-terra` accept
/// tools with it, and that OpenAI refuses `gpt-5.6-terra` with no effort. The
/// other `gpt-5.6` ids follow by family.
const CHAT_TOOLS_WITH_EFFORT_NONE: [&str; 6] = [
    "gpt-5.6",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-6-sol",
    "gpt-6-luna",
];

/// Capability snapshot keyed by exact model id.
///
/// Cross-check entries against OpenAI's published model docs at
/// implementation time. Entries that diverge are bugs — file follow-up
/// chore-PRs to keep this table aligned with reality.
pub(crate) const KNOWN_MODELS: &[(&str, ModelCapabilities)] = &[
    // Chat Completions family
    (
        "gpt-4o",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_parallel_tool_calls()
            .with_structured_output()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-4o-mini",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_parallel_tool_calls()
            .with_structured_output()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-4.1",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_parallel_tool_calls()
            .with_structured_output()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-4.1-mini",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_parallel_tool_calls()
            .with_structured_output()
            .with_vision()
            .with_prompt_caching(),
    ),
    // Current Responses-family reasoning models. server_managed_state /
    // reasoning are masked off when paired with Backend::Chat in
    // `mask_for_backend`. GPT-6 and gpt-5.6 models also lose tools there. Only
    // the ids in `CHAT_TOOLS_WITH_EFFORT_NONE` keep them, with the reasoning
    // effort `none`.
    (
        "gpt-5.4",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-5.4-mini",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_parallel_tool_calls()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-5.5",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_parallel_tool_calls()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-5.6",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-5.6-sol",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-5.6-terra",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-5.6-luna",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-6-luna",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-6-sol",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-6-astra",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-6.1-sol",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-6.1-terra",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-6.2-sol",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-6.2-astra",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
    (
        "gpt-6.3-astra",
        ModelCapabilities::empty()
            .with_streaming()
            .with_tools()
            .with_structured_output()
            .with_server_managed_state()
            .with_reasoning()
            .with_vision()
            .with_prompt_caching(),
    ),
];

/// Look up the capability snapshot for a model id.
///
/// Returns the [`KNOWN_MODELS`] entry when present, else
/// [`conservative_defaults`]. Callers apply [`mask_for_backend`] after
/// this to clear Responses-only capabilities when the caller chose the
/// Chat backend.
pub(crate) fn lookup(model_id: &str) -> ModelCapabilities {
    KNOWN_MODELS
        .iter()
        .find(|(id, _)| *id == model_id)
        .map(|(_, caps)| *caps)
        .unwrap_or_else(conservative_defaults)
}

/// Mask off capabilities that don't make sense for the chosen backend.
///
/// `server_managed_state` and `reasoning` are Responses-API features;
/// they get cleared when paired with [`Backend::Chat`]. Ids that start with
/// `gpt-6` or `gpt-5.6` also lose `tools` and `parallel_tool_calls` on the
/// chat backend. `gpt-5.6`, `gpt-5.6-sol`, `gpt-5.6-terra`, `gpt-5.6-luna`,
/// `gpt-6-sol` and `gpt-6-luna` are the exception. They keep `tools` if
/// `effort` is [`ReasoningEffort::None`]. The match on these six ids is exact.
/// Forwards-compatible: add new masking rules here when future capabilities
/// turn out to be backend-specific.
pub(crate) fn mask_for_backend(
    mut caps: ModelCapabilities,
    backend: Backend,
    model_id: &str,
    effort: Option<ReasoningEffort>,
) -> ModelCapabilities {
    match backend {
        Backend::Chat => {
            caps.server_managed_state = false;
            caps.reasoning = false;
            if model_id.starts_with("gpt-6") || model_id.starts_with("gpt-5.6") {
                let keeps_tools = effort == Some(ReasoningEffort::None)
                    && CHAT_TOOLS_WITH_EFFORT_NONE.contains(&model_id);
                caps.tools &= keeps_tools;
                caps.parallel_tool_calls = false;
            }
            caps
        }
        Backend::Responses => caps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_known_id_returns_table_entry() {
        let caps = lookup("gpt-4o");
        assert!(caps.streaming);
        assert!(caps.tools);
        assert!(caps.parallel_tool_calls);
        assert!(caps.vision);
        assert!(caps.structured_output);
    }

    #[test]
    fn lookup_unknown_id_returns_conservative_defaults() {
        let caps = lookup("some-mystery-model-9000");
        assert!(caps.streaming);
        assert!(caps.tools);
        assert!(
            !caps.parallel_tool_calls,
            "conservative default must be false"
        );
        assert!(!caps.structured_output);
        assert!(!caps.server_managed_state);
        assert!(!caps.reasoning);
        assert!(!caps.vision);
        assert!(!caps.audio);
    }

    #[test]
    fn mask_for_chat_backend_clears_responses_only_capabilities() {
        // server_managed_state=true, reasoning=true, all others false
        let raw = ModelCapabilities::empty()
            .with_server_managed_state()
            .with_reasoning();
        let masked = mask_for_backend(raw, Backend::Chat, "gpt-4o", None);
        assert!(!masked.server_managed_state);
        assert!(!masked.reasoning);
    }

    #[test]
    fn mask_for_responses_backend_preserves_responses_only_capabilities() {
        // server_managed_state=true, reasoning=true, all others false
        let raw = ModelCapabilities::empty()
            .with_server_managed_state()
            .with_reasoning();
        let masked = mask_for_backend(raw, Backend::Responses, "gpt-4o", None);
        assert!(masked.server_managed_state);
        assert!(masked.reasoning);
    }

    #[test]
    fn known_models_table_has_no_duplicates() {
        let mut ids: Vec<&str> = KNOWN_MODELS.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        let len_before = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), len_before, "KNOWN_MODELS has duplicate ids");
    }

    const FULL_IDS: [&str; 15] = [
        "gpt-5.4",
        "gpt-5.4-mini",
        "gpt-5.5",
        "gpt-5.6",
        "gpt-5.6-sol",
        "gpt-5.6-terra",
        "gpt-5.6-luna",
        "gpt-6-luna",
        "gpt-6-sol",
        "gpt-6-astra",
        "gpt-6.1-sol",
        "gpt-6.2-astra",
        "gpt-6.1-terra",
        "gpt-6.2-sol",
        "gpt-6.3-astra",
    ];

    #[test]
    fn cache_eligible_models_advertise_prompt_caching() {
        // OpenAI's automatic prompt-caching covers the gpt-4o, gpt-4.1,
        // gpt-5.x and gpt-6.x families. Verify each table entry advertises the flag.
        for id in ["gpt-4o", "gpt-4o-mini", "gpt-4.1", "gpt-4.1-mini"]
            .into_iter()
            .chain(FULL_IDS)
        {
            let caps = lookup(id);
            assert!(
                caps.prompt_caching,
                "model {id} must advertise prompt_caching=true",
            );
        }
    }

    #[test]
    fn current_models_have_full_rows() {
        for id in FULL_IDS {
            let c = lookup(id);
            assert!(
                c.streaming
                    && c.tools
                    && c.structured_output
                    && c.server_managed_state
                    && c.reasoning
                    && c.vision
                    && c.prompt_caching,
                "{id}"
            );
            assert!(!c.audio, "{id}");
            let parallel = matches!(id, "gpt-5.4-mini" | "gpt-5.5");
            assert_eq!(c.parallel_tool_calls, parallel, "{id}");
        }
    }

    #[test]
    fn retired_ids_fall_back_to_conservative_defaults() {
        for id in ["gpt-5", "o1", "o1-mini", "o3", "o3-mini", "gpt-3.5-turbo"] {
            assert!(
                KNOWN_MODELS.iter().all(|(k, _)| *k != id),
                "{id} still in table"
            );
            assert_eq!(lookup(id), conservative_defaults(), "{id}");
        }
    }

    fn gpt6_and_gpt56_ids() -> impl Iterator<Item = &'static str> {
        FULL_IDS
            .into_iter()
            .filter(|id| id.starts_with("gpt-6") || id.starts_with("gpt-5.6"))
    }

    #[test]
    fn mask_clears_tools_for_gpt6_and_gpt56_on_chat() {
        for id in gpt6_and_gpt56_ids() {
            let c = mask_for_backend(lookup(id), Backend::Chat, id, None);
            assert!(
                !c.tools && !c.parallel_tool_calls && !c.reasoning && !c.server_managed_state,
                "{id}"
            );
            assert!(c.streaming && c.structured_output, "{id}");
            assert!(
                mask_for_backend(lookup(id), Backend::Responses, id, None).tools,
                "{id}"
            );
        }
        let c = mask_for_backend(lookup("gpt-5.4-mini"), Backend::Chat, "gpt-5.4-mini", None);
        assert!(c.tools && c.parallel_tool_calls);
    }

    #[test]
    fn effort_none_keeps_tools_for_the_listed_ids_on_chat() {
        use ReasoningEffort as E;
        for id in gpt6_and_gpt56_ids() {
            let tools = |effort| mask_for_backend(lookup(id), Backend::Chat, id, effort).tools;
            assert!(!tools(None), "{id}");
            assert!(!tools(Some(E::Low)), "{id}");
            assert_eq!(
                tools(Some(E::None)),
                matches!(
                    id,
                    "gpt-5.6"
                        | "gpt-5.6-sol"
                        | "gpt-5.6-terra"
                        | "gpt-5.6-luna"
                        | "gpt-6-sol"
                        | "gpt-6-luna"
                ),
                "{id}"
            );
            let chat = mask_for_backend(lookup(id), Backend::Chat, id, Some(E::None));
            assert!(
                !chat.reasoning && !chat.server_managed_state && !chat.parallel_tool_calls,
                "{id}"
            );
            let responses = mask_for_backend(lookup(id), Backend::Responses, id, Some(E::None));
            assert_eq!(responses, lookup(id), "{id}");
        }
        for dated in ["gpt-6-luna-2026-01-01", "gpt-5.6-terra-2026-01-01"] {
            let c = mask_for_backend(lookup(dated), Backend::Chat, dated, Some(E::None));
            assert!(!c.tools, "{dated}");
        }
    }

    #[test]
    fn other_models_keep_tools_on_chat_with_no_effort() {
        for id in [
            "gpt-5.4",
            "gpt-5.4-mini",
            "gpt-5.5",
            "gpt-4o",
            "some-mystery-model-9000",
        ] {
            for effort in [None, Some(ReasoningEffort::Low)] {
                let c = mask_for_backend(lookup(id), Backend::Chat, id, effort);
                assert!(c.tools, "{id} {effort:?}");
            }
        }
    }
}
