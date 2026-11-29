//! Bedrock model family detection and capability routing.

/// Identifies the model family of a Bedrock Converse model ID.
///
/// The model family selects the capability flags, the schema rewriter rulesets
/// and the tool-choice support. The builder detects the family from the model
/// ID, or takes it from [`crate::BedrockModelBuilder::family`]. The
/// `#[non_exhaustive]` attribute allows future additions without a breaking
/// change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ModelFamily {
    /// Anthropic Claude model family (e.g. `anthropic.claude-*`).
    Anthropic,
    /// Amazon Nova model family (e.g. `amazon.nova-*`).
    AmazonNova,
    /// Amazon Titan model family (e.g. `amazon.titan-*`).
    AmazonTitan,
    /// Meta Llama model family (e.g. `meta.llama*`).
    Llama,
    /// Mistral model family (e.g. `mistral.mistral-*`).
    Mistral,
    /// Cohere Command model family (e.g. `cohere.command-*`).
    Cohere,
    /// Unknown or unrecognized model family.
    Unknown,
}

/// How a model family receives a `ToolChoice::None` request when the
/// conversation already holds tool use or tool result blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolChoiceNoneStrategy {
    /// Send the Anthropic `tool_choice: {"type": "none"}` request field.
    AnthropicNoneField,
    /// Replay the tool history as plain text. Nova rejects the field (P4).
    /// The other families are not known to accept it, so they get the text
    /// history as a conservative default.
    TextHistory,
}

impl ModelFamily {
    /// Detect the model family from a Bedrock model ID.
    ///
    /// When the first segment is not a known provider name, detection reads
    /// the second segment. So a geographic prefix such as `us.`, `eu.`,
    /// `apac.`, `jp.`, `au.`, `ca.`, `in.` or `global.` is skipped, and a
    /// future prefix is skipped too. An ARN is classified by its resource ID
    /// (the text after the last `/`). Opaque IDs, such as application
    /// inference profile ARNs, give [`ModelFamily::Unknown`]. To set the family for
    /// such an ID, use [`crate::BedrockModelBuilder::family`].
    ///
    /// # Examples
    ///
    /// ```
    /// use paigasus_helikon_providers_bedrock::ModelFamily;
    /// assert_eq!(
    ///     ModelFamily::from_model_id("anthropic.claude-haiku-5-5"),
    ///     ModelFamily::Anthropic,
    /// );
    /// assert_eq!(
    ///     ModelFamily::from_model_id("global.anthropic.claude-sonnet-5-5"),
    ///     ModelFamily::Anthropic,
    /// );
    /// ```
    pub fn from_model_id(model_id: &str) -> Self {
        let lowered = model_id.to_ascii_lowercase();
        let Some(id) = resource_id(&lowered) else {
            return Self::Unknown;
        };

        let (first, rest1) = id.split_once('.').unwrap_or((id, ""));
        let (second, rest2) = rest1.split_once('.').unwrap_or((rest1, ""));

        Self::classify(first, rest1)
            .or_else(|| Self::classify(second, rest2))
            .unwrap_or(if first.contains("llama") || second.contains("llama") {
                Self::Llama
            } else {
                Self::Unknown
            })
    }

    /// Map a provider segment (and the text after it) to a family, or `None`
    /// when the segment is not a known provider name.
    fn classify(provider: &str, rest: &str) -> Option<Self> {
        match provider {
            "anthropic" => Some(Self::Anthropic),
            "amazon" => Some(if rest.starts_with("nova") {
                Self::AmazonNova
            } else if rest.starts_with("titan") {
                Self::AmazonTitan
            } else {
                Self::Unknown
            }),
            "meta" => Some(Self::Llama),
            "mistral" => Some(Self::Mistral),
            "cohere" => Some(Self::Cohere),
            _ => None,
        }
    }

    /// Returns `true` when the family supports Bedrock's forced-tool-choice
    /// (`toolChoice: { tool: { name } }`) request field.
    ///
    /// Families that do not support it will have the `tool_choice` field
    /// omitted and a `debug!` log emitted instead.
    ///
    /// Some Anthropic models reject it. See [`rejects_forced_tool_choice`].
    pub(crate) fn supports_forced_tool_choice(self) -> bool {
        matches!(self, Self::Anthropic | Self::Mistral | Self::AmazonNova)
    }

    /// Returns the strategy for a `ToolChoice::None` request that carries a
    /// tool history.
    ///
    /// Only Anthropic models accept the `tool_choice: {"type": "none"}` field.
    /// Other families get the history as text (probes P4 and P9, spec section 3).
    pub(crate) fn tool_choice_none_strategy(self) -> ToolChoiceNoneStrategy {
        match self {
            Self::Anthropic => ToolChoiceNoneStrategy::AnthropicNoneField,
            Self::AmazonNova
            | Self::AmazonTitan
            | Self::Llama
            | Self::Mistral
            | Self::Cohere
            | Self::Unknown => ToolChoiceNoneStrategy::TextHistory,
        }
    }
}

/// Returns the resource ID of a lowercased model ID.
///
/// For an ARN, this is the text after the last `/`, or `None` when the ARN has
/// no `/`. Any other ID is returned unchanged.
fn resource_id(lowered: &str) -> Option<&str> {
    if lowered.starts_with("arn:") {
        lowered.rsplit_once('/').map(|(_, resource)| resource)
    } else {
        Some(lowered)
    }
}

/// Returns `true` when the model is known to reject a forced `toolChoice`.
///
/// The models in this list are Claude Sonnet 5.5 and Claude Opus 5.5. A stale
/// list costs one rejected request, because rule B recovers from it.
pub(crate) fn rejects_forced_tool_choice(model_id: &str) -> bool {
    if ModelFamily::from_model_id(model_id) != ModelFamily::Anthropic {
        return false;
    }
    let lowered = model_id.to_ascii_lowercase();
    resource_id(&lowered)
        .is_some_and(|id| id.contains("claude-sonnet-5-5") || id.contains("claude-opus-5-5"))
}

/// Returns `true` when the model removes leading underscores from a tool name.
///
/// Nova Pro, Lite, Micro and Premier (v1) remove all leading underscores from
/// a tool name in a tool call (SMA-877 probe; Premier was not tested). The
/// function reads only the model ID. An opaque ARN gives `false`.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used by the SMA-877 tool-name restore map")
)]
pub(crate) fn strips_leading_underscores(model_id: &str) -> bool {
    if ModelFamily::from_model_id(model_id) != ModelFamily::AmazonNova {
        return false;
    }
    let lowered = model_id.to_ascii_lowercase();
    let Some(id) = resource_id(&lowered) else {
        return false;
    };
    let rest = match id.strip_prefix("amazon.") {
        Some(rest) => rest,
        None => match id.split_once('.') {
            Some((_, after)) => after.strip_prefix("amazon.").unwrap_or(""),
            None => "",
        },
    };
    [
        "nova-pro-v1",
        "nova-lite-v1",
        "nova-micro-v1",
        "nova-premier-v1",
    ]
    .iter()
    .any(|name| rest.starts_with(name))
}

#[cfg(test)]
mod tests {
    use super::ModelFamily::*;
    use super::*;

    #[test]
    fn detects_families_from_bedrock_model_ids() {
        for (id, want) in [
            ("anthropic.claude-haiku-5-5", Anthropic),
            ("us.anthropic.claude-sonnet-4-6", Anthropic), // cross-region inference profile prefix
            ("apac.anthropic.claude-haiku-5-5", Anthropic), // apac prefix
            ("amazon.nova-pro-v1:0", AmazonNova),
            ("amazon.titan-text-express-v1", AmazonTitan),
            ("meta.llama3-1-70b-instruct-v1:0", Llama),
            ("mistral.mistral-large-2407-v1:0", Mistral),
            ("cohere.command-r-plus-v1:0", Cohere),
            ("some.future-model", Unknown),
        ] {
            assert_eq!(ModelFamily::from_model_id(id), want, "id={id}");
        }
    }

    #[test]
    fn strips_leading_underscores_matches_only_nova_1() {
        for id in [
            "amazon.nova-pro-v1:0",
            "eu.amazon.nova-lite-v1:0",
            "us.amazon.nova-micro-v1:0",
            "apac.amazon.nova-pro-v1:0",
            "us-gov.amazon.nova-pro-v1:0",
            "us.amazon.nova-premier-v1:0",
            "amazon.nova-pro-v1:0:300k",
            "amazon.nova-lite-v1:0:24k",
            "amazon.nova-micro-v1:0:128k",
            "amazon.nova-premier-v1:0:1000k",
            "EU.Amazon.Nova-Pro-V1:0",
            "arn:aws:bedrock:eu-central-1::foundation-model/amazon.nova-pro-v1:0",
        ] {
            assert!(strips_leading_underscores(id), "id={id}");
        }
        for id in [
            "amazon.nova-2-lite-v1:0",
            "global.amazon.nova-2-lite-v1:0",
            "amazon.nova-sonic-v1:0",
            "amazon.nova-canvas-v1:0",
            "amazon.nova-pro-v2:0",
            "amazon.titan-text-express-v1",
            "eu.anthropic.claude-sonnet-4-6",
            "arn:aws:bedrock:us-east-1:123456789012:default-prompt-router/amazon.nova:1",
            "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/a1b2c3d4e5f6",
            "",
        ] {
            assert!(!strips_leading_underscores(id), "id={id}");
        }
    }

    #[test]
    fn rejects_forced_tool_choice_matches_only_sonnet_and_opus_5_5() {
        for id in [
            "anthropic.claude-sonnet-5-5",
            "anthropic.claude-opus-5-5",
            "us.anthropic.claude-sonnet-5-5",
            "global.anthropic.claude-sonnet-5-5",
            "eu.anthropic.claude-opus-5-5",
            "us.anthropic.claude-opus-5-5-20261101-v1:0",
            "GLOBAL.Anthropic.Claude-Sonnet-5-5",
            "arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-sonnet-5-5",
            "arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-opus-5-5",
        ] {
            assert!(rejects_forced_tool_choice(id), "id={id}");
        }
        for id in [
            "global.anthropic.claude-sonnet-5",
            "us.anthropic.claude-opus-5",
            "global.anthropic.claude-haiku-5-5",
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "amazon.nova-pro-v1:0",
            "mistral.mistral-large-2407-v1:0",
            "meta.claude-sonnet-5-5",
            "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/a1b2c3d4e5f6",
            "",
        ] {
            assert!(!rejects_forced_tool_choice(id), "id={id}");
        }
    }

    #[test]
    fn detects_family_behind_any_leading_segment() {
        for (id, want) in [
            ("us.anthropic.claude-sonnet-4-5-20250929-v1:0", Anthropic),
            ("eu.anthropic.claude-haiku-4-5-20251001-v1:0", Anthropic),
            ("apac.amazon.nova-pro-v1:0", AmazonNova),
            ("jp.anthropic.claude-sonnet-4-5-20250929-v1:0", Anthropic),
            ("au.anthropic.claude-sonnet-5-5", Anthropic),
            ("ca.anthropic.claude-sonnet-5-5", Anthropic),
            ("in.anthropic.claude-haiku-4-5-20251001-v1:0", Anthropic),
            ("global.anthropic.claude-sonnet-4-5-20250929-v1:0", Anthropic),
            ("global.anthropic.claude-sonnet-5-5", Anthropic),
            ("ap.anthropic.claude-x", Anthropic),
            ("us-gov.anthropic.claude-haiku-5-5", Anthropic),
            ("global.amazon.nova-2-lite-v1:0", AmazonNova),
            ("us.meta.llama3-2-90b-instruct-v1:0", Llama),
            ("eu.mistral.pixtral-large-2502-v1:0", Mistral),
            ("zz.anthropic.claude-x", Anthropic),
            ("us.deepseek.r1-v1:0", Unknown),
            ("us.writer.palmyra-x5-v1:0", Unknown),
            ("amazon.anthropic.x", Unknown),
            ("us.llama3-x", Llama),
            ("GLOBAL.Anthropic.claude-x", Anthropic),
            ("US.anthropic.x", Anthropic),
            ("", Unknown),
            (".", Unknown),
            ("..anthropic.x", Unknown),
            ("global.", Unknown),
            ("global.anthropic", Anthropic),
            ("arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-haiku-5-5", Anthropic),
            ("ARN:aws:bedrock:us-east-1::foundation-model/anthropic.claude-x", Anthropic),
            ("arn:aws:bedrock:us-east-1:123456789012:inference-profile/us.anthropic.claude-sonnet-4-6", Anthropic),
            ("arn:aws:bedrock:us-east-1:123456789012:default-prompt-router/anthropic.claude:1", Anthropic),
            ("arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/a1b2c3d4e5f6", Unknown),
            ("arn:aws:bedrock:us-east-1:123456789012:inference-profile/", Unknown),
            ("arn:aws:bedrock", Unknown),
        ] {
            assert_eq!(ModelFamily::from_model_id(id), want, "id={id}");
        }
    }

    #[test]
    fn forced_tool_choice_support() {
        assert!(Anthropic.supports_forced_tool_choice());
        assert!(Mistral.supports_forced_tool_choice());
        assert!(AmazonNova.supports_forced_tool_choice());
        assert!(!Llama.supports_forced_tool_choice());
        assert!(!AmazonTitan.supports_forced_tool_choice());
    }

    #[test]
    fn tool_choice_none_strategy_per_family() {
        use ToolChoiceNoneStrategy::*;
        assert_eq!(Anthropic.tool_choice_none_strategy(), AnthropicNoneField);
        for f in [AmazonNova, AmazonTitan, Llama, Mistral, Cohere, Unknown] {
            assert_eq!(f.tool_choice_none_strategy(), TextHistory, "{f:?}");
        }
    }
}
