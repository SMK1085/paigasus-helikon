//! Translation layer between the Paigasus core types and Bedrock Converse API types.

pub mod schema;

pub(crate) mod additional;
mod native;
pub(crate) mod native_schema;
pub(crate) mod request;
pub(crate) mod response_format;
pub(crate) mod tool_choice_none;
pub(crate) mod tool_names;
pub(crate) mod tools;

use aws_sdk_bedrockruntime::types::{
    AnyToolChoice, AutoToolChoice, InferenceConfiguration, Message, OutputConfig,
    SpecificToolChoice, SystemContentBlock, Tool, ToolChoice as BedrockToolChoice,
    ToolConfiguration,
};
use paigasus_helikon_core::{Item, ModelError, ModelRequest, ToolChoice};

use crate::builder::Config;
use crate::family::ModelFamily; // used by translate_tool_choice
use crate::policy::{NativeNotice, OutputPath, SchemaPointers};
use crate::translate::additional::{AdditionalFields, AdditionalToolChoice};
use crate::translate::request::{
    items_to_messages, items_to_messages_with_replay, TranslatedMessages,
};
use crate::translate::response_format::{synthesize, Synthesized};
use crate::translate::schema::Ruleset;
use crate::translate::tool_choice_none::{apply_tool_choice_none, has_tool_round};
use crate::translate::tool_names::{ArgNameRestore, NameRestore, ToolNameRestore};
use crate::translate::tools::{partition_tools, placeholder_spec, ToolSet, SYNTHESIZED_TOOL_NAME};

/// A fully-assembled Bedrock Converse request, ready to send.
///
/// The fields map onto the Bedrock SDK `converse` / `converse_stream` input
/// parameters. Callers should inspect `synthesizing` to decide how to route
/// stream events (synthesized structured output → `TokenDelta` remapping).
#[derive(Debug)]
pub(crate) struct PreparedConverse {
    /// Bedrock model identifier (may include cross-region profile prefix).
    pub(crate) model_id: String,
    /// System prompt blocks.
    pub(crate) system: Vec<SystemContentBlock>,
    /// Conversation turns. Adjacent same-role turns are joined.
    pub(crate) messages: Vec<Message>,
    /// Tool configuration (tools list + optional tool_choice).
    pub(crate) tool_config: Option<ToolConfiguration>,
    /// Base inference parameters.
    pub(crate) inference_config: Option<InferenceConfiguration>,
    /// Whether the stream translator should remap the synthesized tool's
    /// output to `TokenDelta`.
    pub(crate) synthesizing: bool,
    /// Native structured-output configuration. Only the native path sets it.
    pub(crate) output_config: Option<OutputConfig>,
    /// The changes of meaning that the native path made to the request.
    /// The forced-tool path always leaves this empty.
    pub(crate) notices: Vec<NativeNotice>,
    /// The input pointers of the pointer notices (`BranchesRemoved`, `FreeObjectClosed`).
    /// Only the native path with a `JsonSchema` format fills them.
    pub(crate) schema_pointers: SchemaPointers,
    /// The fields for `additionalModelRequestFields`.
    pub(crate) additional: AdditionalFields,
    /// Maps a tool name that a Nova 1 model returned without its leading
    /// underscores back to the declared name. It also holds the maps for the
    /// top-level argument names of each tool. Empty on every other path.
    pub(crate) tool_names: NameRestore,
}

impl PreparedConverse {
    /// Returns `true` when the tool configuration forces a tool call
    /// (`toolChoice` is `any` or `tool`).
    pub(crate) fn has_forced_tool_choice(&self) -> bool {
        matches!(
            self.tool_config
                .as_ref()
                .and_then(ToolConfiguration::tool_choice),
            Some(BedrockToolChoice::Any(_) | BedrockToolChoice::Tool(_))
        ) || self.additional.is_forced()
    }

    /// Returns `true` when the request is the native `JsonSchema` anchor
    /// request with `tool_choice: none`.
    ///
    /// Only the native `JsonSchema` anchor branch makes this pair.
    pub(crate) fn anchor_tool_choice_none(&self) -> bool {
        self.output_config.is_some()
            && self.additional.tool_choice == Some(AdditionalToolChoice::None)
    }
}

/// The error for `ToolChoice::Required` when the tool list is empty.
fn required_without_tools_error() -> ModelError {
    ModelError::Other(anyhow::anyhow!(
        "ToolChoice::Required requires at least one tool to be defined",
    ))
}

/// Make sure that `name` is the name of a tool in `tools`.
///
/// A name is valid when a generic tool in `tools` or a typed tool in `typed`
/// has it.
///
/// # Errors
/// Returns [`ModelError::Other`] when no tool has the name `name`.
fn check_tool_name(tools: &[Tool], typed: &ToolSet, name: &str) -> Result<(), ModelError> {
    let defined = typed.is_typed_name(name)
        || tools
            .iter()
            .any(|t| matches!(t, Tool::ToolSpec(spec) if spec.name() == name));
    if defined {
        Ok(())
    } else {
        Err(ModelError::Other(anyhow::anyhow!(
            "ToolChoice::Tool references tool {:?} which is not defined in the tool list",
            name,
        )))
    }
}

/// Assemble the [`ToolConfiguration`] from the tool list and the optional tool choice.
///
/// Returns `None` when `tools` is empty. A `tool_choice` with no tools is then
/// omitted, because a `ToolConfiguration` needs at least one tool.
///
/// # Errors
/// Returns [`ModelError::Other`] when the SDK builder fails.
fn assemble_tool_config(
    tools: Vec<Tool>,
    tool_choice: Option<BedrockToolChoice>,
) -> Result<Option<ToolConfiguration>, ModelError> {
    if tools.is_empty() {
        if tool_choice.is_some() {
            tracing::debug!(
                target: "paigasus::bedrock::translate",
                "tool_choice requested but no tools provided; omitting ToolConfiguration",
            );
        }
        return Ok(None);
    }
    let mut builder = ToolConfiguration::builder();
    for t in tools {
        builder = builder.tools(t);
    }
    if let Some(tc) = tool_choice {
        builder = builder.tool_choice(tc);
    }
    Ok(Some(builder.build().map_err(|e| {
        ModelError::Other(anyhow::anyhow!("failed to build ToolConfiguration: {e}"))
    })?))
}

/// Build an [`InferenceConfiguration`] from per-request settings and the builder config.
///
/// `maxTokens` is set only when the caller explicitly provided
/// `max_output_tokens` on the request or the builder was configured with
/// [`crate::BedrockModelBuilder::max_output_tokens_default`]. Omitting
/// `maxTokens` lets each Bedrock model apply its own correct default, which
/// avoids `ValidationException` on models whose limit is below any hardcoded
/// value.
///
/// Returns `None` when all three fields (temperature, top_p, max_tokens) are
/// absent — Bedrock accepts a missing `inferenceConfig` and all its fields are
/// individually optional.
fn build_inference_config(req: &ModelRequest, cfg: &Config) -> Option<InferenceConfiguration> {
    let max_tokens = req
        .model_settings
        .max_output_tokens
        .or(cfg.max_output_default);

    // When no inference field is set, omit the config block entirely.
    if req.model_settings.temperature.is_none()
        && req.model_settings.top_p.is_none()
        && max_tokens.is_none()
    {
        return None;
    }

    let mut b = InferenceConfiguration::builder();
    if let Some(t) = req.model_settings.temperature {
        b = b.temperature(t);
    }
    if let Some(p) = req.model_settings.top_p {
        b = b.top_p(p);
    }
    if let Some(mt) = max_tokens {
        b = b.max_tokens(mt as i32);
    }
    Some(b.build())
}

/// Assemble a [`PreparedConverse`] from the builder `Config` and a [`ModelRequest`].
///
/// `path` selects the wire path. On [`OutputPath::Native`] the request goes to
/// the native builder, which sends structured output in `outputConfig` and
/// never forces a tool choice. The errors below are for
/// [`OutputPath::ForcedTool`], except the first one.
///
/// # Errors
/// - On [`OutputPath::Native`]: a `JsonSchema` schema that has no closed form
///   (for example a map, a recursive type or `serde_json::Value`). The error is
///   `ModelError::Other` before any request. Its message starts with
///   `the output schema has no form that native structured output accepts:`,
///   followed by the keyword, the pointer into the schema and a remedy. The
///   remedy is to change the output type, for example to use `Vec<Entry>` with
///   a key field in place of a map.
///   A type that nests too deeply gives the keyword `size`, with a pointer. The
///   remedy is to make the type smaller or less deeply nested.
/// - Reserved tool name (`paigasus_structured_output` or the legacy `__paigasus_structured_output__` used by the caller).
/// - `ResponseFormat::JsonSchema`/`JsonObject` combined with `ToolChoice::Tool` (conflict).
/// - `ResponseFormat::JsonSchema`/`JsonObject` combined with `ToolChoice::None` (conflict).
/// - No message with content after empty/whitespace-only text is dropped.
/// - The last user message had only empty/whitespace-only text and the request would end with an assistant message.
pub(crate) fn build_request(
    cfg: &Config,
    req: &ModelRequest,
    path: OutputPath,
) -> Result<PreparedConverse, ModelError> {
    // One history for both paths, built before the path split.
    let history = History::new(cfg, &req.messages);
    let mut prepared = build_prepared(cfg, req, path, &history)?;
    // The one place that adds the reasoning keys, for every path.
    prepared.additional.reasoning = cfg.reasoning.clone();
    Ok(prepared)
}

/// Copy of `items` without the `ProviderData` parts of this crate.
///
/// Every other part and item stays as it is. Only tests use it: the pass with
/// no replay ignores these parts.
#[cfg(test)]
pub(crate) fn strip_bedrock_parts(items: &[Item]) -> Vec<Item> {
    items
        .iter()
        .map(|item| match item {
            Item::AssistantMessage { content, agent } => Item::AssistantMessage {
                content: content
                    .iter()
                    .filter(|p| {
                        !matches!(p, paigasus_helikon_core::ContentPart::ProviderData { provider, .. }
                            if provider == crate::PROVIDER_DATA_KEY)
                    })
                    .cloned()
                    .collect(),
                agent: agent.clone(),
            },
            other => other.clone(),
        })
        .collect()
}

/// The history of one request, gated on the thinking setting.
///
/// With thinking off, the provider sends no reasoning block back. The pass with
/// no replay reads no `ProviderData` part of this crate, so the history builds
/// as if it had none.
pub(crate) struct History<'a> {
    /// The items to translate.
    pub(crate) items: &'a [Item],
    /// `true` when thinking is on and the history may carry reasoning blocks.
    pub(crate) replay: bool,
}

impl<'a> History<'a> {
    /// Apply the gate: `replay` follows the thinking setting of `cfg`.
    pub(crate) fn new(cfg: &Config, items: &'a [Item]) -> Self {
        let replay = cfg.reasoning.is_thinking();
        Self { items, replay }
    }

    /// Translate the items into Converse messages.
    ///
    /// # Errors
    /// The message errors of `items_to_messages`.
    pub(crate) fn translate(&self) -> Result<TranslatedMessages, ModelError> {
        if self.replay {
            items_to_messages_with_replay(self.items)
        } else {
            items_to_messages(self.items)
        }
    }
}

/// Build the request without the reasoning keys.
fn build_prepared(
    cfg: &Config,
    req: &ModelRequest,
    path: OutputPath,
    history: &History<'_>,
) -> Result<PreparedConverse, ModelError> {
    if path == OutputPath::Native {
        return native::build_native(cfg, req, history);
    }
    let family = cfg.family;
    let ruleset = Ruleset::for_family(family);

    // Guard: ResponseFormat::JsonSchema / JsonObject + ToolChoice::Tool → conflict.
    let synthesizing_rf = matches!(
        req.model_settings.response_format.as_ref(),
        Some(paigasus_helikon_core::ResponseFormat::JsonSchema { .. })
            | Some(paigasus_helikon_core::ResponseFormat::JsonObject),
    );
    let forced_tool = matches!(
        req.model_settings.tool_choice.as_ref(),
        Some(ToolChoice::Tool { .. }),
    );
    if synthesizing_rf && family.supports_forced_tool_choice() && forced_tool {
        return Err(ModelError::Other(anyhow::anyhow!(
            "ResponseFormat::JsonSchema/JsonObject and ToolChoice::Tool are mutually \
             exclusive on Bedrock — use one or the other",
        )));
    }

    // Guard: ResponseFormat::JsonSchema / JsonObject + ToolChoice::None → conflict.
    // With None the crate cannot force the synthesized tool, so the structured
    // format conflicts with None.
    let none_choice = matches!(
        req.model_settings.tool_choice.as_ref(),
        Some(ToolChoice::None),
    );
    if synthesizing_rf && family.supports_forced_tool_choice() && none_choice {
        return Err(ModelError::Other(anyhow::anyhow!(
            "ResponseFormat::JsonSchema/JsonObject and ToolChoice::None are mutually \
             exclusive on Bedrock — structured-output synthesis requires a tool call",
        )));
    }

    // ToolChoice::None means the model MUST NOT call any tool this turn.
    // Without a tool round in the history, omit toolConfig entirely. With a
    // tool round, Converse needs a toolConfig, so the family strategy decides
    // (a none field for Anthropic models, a text history for the others).
    if none_choice {
        let translated = history.translate()?;
        let outcome = apply_tool_choice_none(
            translated.messages,
            &req.tools,
            ruleset,
            cfg.sends_typed_tools(),
            family,
        )?;
        let tool_config = assemble_tool_config(outcome.tools, None)?;
        let inference_config = build_inference_config(req, cfg);
        return Ok(PreparedConverse {
            model_id: cfg.model_id.clone(),
            system: translated.system,
            messages: outcome.messages,
            tool_config,
            inference_config,
            synthesizing: false,
            output_config: None,
            notices: Vec::new(),
            schema_pointers: SchemaPointers::default(),
            additional: outcome.additional,
            tool_names: NameRestore::default(),
        });
    }

    // Translate messages.
    let translated = history.translate()?;

    // Split the user tools (also validates the reserved name).
    let set = partition_tools(&req.tools, ruleset, cfg.sends_typed_tools())?;
    let tool_names =
        ToolNameRestore::for_request(&cfg.model_id, req.tools.iter().map(|t| t.name.as_str()))?;

    // Synthesize structured output tool (if applicable).
    let Synthesized {
        tool: synth_tool,
        tool_choice: synth_tc,
        synthesizing,
    } = synthesize(req.model_settings.response_format.as_ref(), family, ruleset)?;

    // Merge tool lists: user tools first, synthesized appended.
    let mut all_tools: Vec<Tool> = set.generic.iter().cloned().map(Tool::ToolSpec).collect();
    if let Some(st) = synth_tool {
        all_tools.push(Tool::ToolSpec(st));
    }

    // Argument-name maps for Nova 1. The synthesized tool is in `all_tools`.
    let format_name = match req.model_settings.response_format.as_ref() {
        Some(paigasus_helikon_core::ResponseFormat::JsonSchema { name, .. }) => Some(name.as_str()),
        _ => None,
    };
    let arg_names = ArgNameRestore::for_tools(&cfg.model_id, &all_tools, format_name)?;
    let tool_names = NameRestore::new(tool_names, arg_names);

    // Build ToolConfiguration (only when there are tools or a tool_choice).
    let caller_tc = req
        .model_settings
        .tool_choice
        .as_ref()
        .and_then(|tc| translate_tool_choice(tc, family));

    // Synthesis overrides caller tool_choice.
    // synth_tool.is_some() always pushes to all_tools above, so a synthesized tool_choice is never silently dropped here.
    let effective_tc = synth_tc.or(caller_tc);
    let typed = set.has_typed();

    // Validate forced tool choices on supported families.
    // (On unsupported families, forced choices were already omitted by translate_tool_choice.)
    if family.supports_forced_tool_choice() {
        match req.model_settings.tool_choice.as_ref() {
            Some(ToolChoice::Required) if !synthesizing => {
                if !set.has_any() {
                    return Err(required_without_tools_error());
                }
            }
            Some(ToolChoice::Tool { name }) => check_tool_name(&all_tools, &set, name)?,
            _ => {}
        }
    }

    // Typed tools: the tool choice moves to `additionalModelRequestFields`,
    // because Converse `toolChoice` cannot name a typed tool. A request that
    // sends only typed tools after a tool round gets a placeholder spec, so
    // `toolConfig.tools` is not empty.
    let mut additional = AdditionalFields::default();
    let effective_tc = if typed {
        additional.tool_choice = if synthesizing {
            Some(AdditionalToolChoice::Synthesized(
                SYNTHESIZED_TOOL_NAME.to_owned(),
            ))
        } else if family.supports_forced_tool_choice() {
            match req.model_settings.tool_choice.as_ref() {
                Some(ToolChoice::Required) => Some(AdditionalToolChoice::Any),
                Some(ToolChoice::Tool { name }) => Some(AdditionalToolChoice::Tool(name.clone())),
                _ => None,
            }
        } else {
            None
        };
        additional.tools = set.typed_entries();
        if all_tools.is_empty() && has_tool_round(&translated.messages) {
            all_tools.push(Tool::ToolSpec(placeholder_spec()?));
        }
        None
    } else {
        effective_tc
    };

    let tool_config = assemble_tool_config(all_tools, effective_tc)?;

    // Build InferenceConfiguration.
    let inference_config = build_inference_config(req, cfg);

    Ok(PreparedConverse {
        model_id: cfg.model_id.clone(),
        system: translated.system,
        messages: translated.messages,
        tool_config,
        inference_config,
        synthesizing,
        output_config: None,
        notices: Vec::new(),
        schema_pointers: SchemaPointers::default(),
        additional,
        tool_names,
    })
}

/// Translate a core [`ToolChoice`] into a Bedrock [`BedrockToolChoice`].
///
/// Returns `None` when the family does not support forced tool choice (the
/// `tool_choice` field is omitted from the request). `ToolChoice::None` is
/// handled before this function.
fn translate_tool_choice(tc: &ToolChoice, family: ModelFamily) -> Option<BedrockToolChoice> {
    match tc {
        ToolChoice::Auto => Some(BedrockToolChoice::Auto(AutoToolChoice::builder().build())),
        ToolChoice::Required => {
            if !family.supports_forced_tool_choice() {
                tracing::debug!(
                    target: "paigasus::bedrock::translate",
                    ?family,
                    "ToolChoice::Required requested but family does not support forced tool choice; omitting",
                );
                return None;
            }
            Some(BedrockToolChoice::Any(AnyToolChoice::builder().build()))
        }
        ToolChoice::None => {
            // ToolChoice::None is handled before this function; unreachable here.
            None
        }
        ToolChoice::Tool { name } => {
            if !family.supports_forced_tool_choice() {
                tracing::debug!(
                    target: "paigasus::bedrock::translate",
                    ?family,
                    tool = %name,
                    "ToolChoice::Tool requested but family does not support forced tool choice; omitting",
                );
                return None;
            }
            match SpecificToolChoice::builder().name(name).build() {
                Ok(s) => Some(BedrockToolChoice::Tool(s)),
                Err(e) => {
                    tracing::warn!(
                        target: "paigasus::bedrock::translate",
                        err = %e,
                        "failed to build SpecificToolChoice; omitting tool_choice",
                    );
                    None
                }
            }
        }
        _ => {
            tracing::debug!(
                target: "paigasus::bedrock::translate",
                "unknown ToolChoice variant; omitting",
            );
            None
        }
    }
}

// ── Wire-projection (snapshot tests) ─────────────────────────────────────────

/// Project a [`PreparedConverse`] into a stable [`serde_json::Value`] for
/// snapshot tests.
///
/// This projection is deliberately **not** based on `Debug` output of the SDK
/// types, which can change across SDK version bumps. Instead, it is a hand-written
/// extraction of the semantically relevant fields.
#[cfg(test)]
pub(crate) fn to_wire_json(p: &PreparedConverse) -> serde_json::Value {
    use aws_sdk_bedrockruntime::types::{
        ContentBlock, SystemContentBlock, ToolChoice as SdkToolChoice, ToolResultContentBlock,
    };
    use serde_json::{json, Value};

    // System blocks
    let system: Vec<Value> = p
        .system
        .iter()
        .map(|s| match s {
            SystemContentBlock::Text(t) => json!({"text": t}),
            _ => json!({"unknown": true}),
        })
        .collect();

    // Messages
    let messages: Vec<Value> = p
        .messages
        .iter()
        .map(|m| {
            let role = match m.role {
                aws_sdk_bedrockruntime::types::ConversationRole::User => "user",
                aws_sdk_bedrockruntime::types::ConversationRole::Assistant => "assistant",
                _ => "unknown",
            };
            let content: Vec<Value> = m
                .content
                .iter()
                .map(|b| match b {
                    ContentBlock::Text(t) => json!({"text": t}),
                    ContentBlock::ToolUse(tu) => json!({
                        "toolUse": {
                            "toolUseId": tu.tool_use_id,
                            "name": tu.name,
                        }
                    }),
                    ContentBlock::ToolResult(tr) => {
                        let text_content = tr
                            .content
                            .iter()
                            .find_map(|c| {
                                if let ToolResultContentBlock::Text(t) = c {
                                    Some(t.as_str())
                                } else {
                                    None
                                }
                            })
                            .unwrap_or("");
                        json!({
                            "toolResult": {
                                "toolUseId": tr.tool_use_id,
                                "content": [{"text": text_content}],
                            }
                        })
                    }
                    ContentBlock::ReasoningContent(rc) => {
                        use aws_sdk_bedrockruntime::types::ReasoningContentBlock;
                        use base64::Engine as _;
                        match rc {
                            ReasoningContentBlock::ReasoningText(t) => json!({
                                "reasoningContent": {
                                    "reasoningText": {
                                        "text": t.text(),
                                        "signature": t.signature(),
                                    }
                                }
                            }),
                            ReasoningContentBlock::RedactedContent(b) => json!({
                                "reasoningContent": {
                                    "redactedContent":
                                        base64::engine::general_purpose::STANDARD.encode(b.as_ref()),
                                }
                            }),
                            _ => json!({"unknown": true}),
                        }
                    }
                    _ => json!({"unknown": true}),
                })
                .collect();
            json!({"role": role, "content": content})
        })
        .collect();

    // Tool config
    let tool_config: Value = match &p.tool_config {
        None => Value::Null,
        Some(tc) => {
            let tools: Vec<Value> = tc
                .tools()
                .iter()
                .map(|t| match t {
                    Tool::ToolSpec(spec) => {
                        let schema_placeholder = match spec.input_schema() {
                            Some(s) if s.is_json() => json!("<Document>"),
                            _ => Value::Null,
                        };
                        json!({
                            "toolSpec": {
                                "name": spec.name(),
                                "description": spec.description(),
                                "inputSchema": {"json": schema_placeholder},
                            }
                        })
                    }
                    _ => json!({"unknown": true}),
                })
                .collect();
            let tc_value: Value = match tc.tool_choice() {
                None => Value::Null,
                Some(SdkToolChoice::Auto(_)) => json!({"auto": {}}),
                Some(SdkToolChoice::Any(_)) => json!({"any": {}}),
                Some(SdkToolChoice::Tool(s)) => json!({"tool": {"name": s.name()}}),
                _ => json!({"unknown": true}),
            };
            json!({
                "tools": tools,
                "toolChoice": tc_value,
            })
        }
    };

    // Inference config
    let inference_config: Value = match &p.inference_config {
        None => Value::Null,
        Some(ic) => {
            let mut m = serde_json::Map::new();
            if let Some(t) = ic.temperature() {
                m.insert("temperature".into(), json!(t));
            }
            if let Some(p) = ic.top_p() {
                m.insert("topP".into(), json!(p));
            }
            if let Some(mt) = ic.max_tokens() {
                m.insert("maxTokens".into(), json!(mt));
            }
            Value::Object(m)
        }
    };

    let mut wire = json!({
        "modelId": p.model_id,
        "system": system,
        "messages": messages,
        "toolConfig": tool_config,
        "inferenceConfig": inference_config,
        "synthesizing": p.synthesizing,
    });

    // Extra request fields: present only when set, so the other snapshots do
    // not change.
    if let Some(v) = p.additional.to_value() {
        wire["additionalModelRequestFields"] = v;
    }

    // Output config: the key is present only on the native path, so the
    // forced-tool snapshots do not change.
    if let Some(oc) = &p.output_config {
        let text_format = oc.text_format().map(|tf| {
            let structure = tf
                .structure()
                .and_then(|s| s.as_json_schema().ok())
                .map(|js| {
                    let schema: Value = serde_json::from_str(js.schema())
                        .expect("the native output schema is a JSON string");
                    json!({"jsonSchema": {"name": js.name(), "schema": schema}})
                });
            json!({"type": tf.r#type().as_str(), "structure": structure})
        });
        wire["outputConfig"] = json!({"textFormat": text_format});
    }
    wire
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod replay_tests;

#[cfg(test)]
mod typed_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::additional::AdditionalToolChoice;
    use crate::translate::tools::SYNTHESIZED_TOOL_NAME;
    use insta::assert_json_snapshot;
    use paigasus_helikon_core::{
        ContentPart, Item, ModelRequest, ResponseFormat, ToolChoice, ToolDef,
    };
    use serde_json::json;

    use crate::capabilities::caps_for;
    use crate::family::ModelFamily;
    use crate::policy::{ForcedChoicePolicy, NativeNotice, SchemaPointers};

    fn make_cfg(model_id: &str) -> Config {
        crate::builder::offline_config(model_id)
    }

    /// A minimal Config for tests — uses a Claude model so synthesis works.
    fn claude_cfg() -> Config {
        make_cfg("anthropic.claude-sonnet-4-6")
    }

    /// A Llama config for testing unsupported-family degradation.
    fn llama_cfg() -> Config {
        make_cfg("meta.llama3-1-70b-instruct-v1:0")
    }

    /// Build the request on the path that the policy of `cfg` selects.
    fn build(cfg: &Config, req: &ModelRequest) -> Result<PreparedConverse, ModelError> {
        build_request(
            cfg,
            req,
            ForcedChoicePolicy::new(&cfg.model_id, cfg.family, cfg.reasoning.is_thinking()).path(),
        )
    }

    /// A model that rejects a forced tool choice (the native path).
    fn sonnet55_cfg() -> Config {
        make_cfg("global.anthropic.claude-sonnet-5-5")
    }

    fn none_choice_of(p: &PreparedConverse) -> bool {
        p.additional.tool_choice == Some(AdditionalToolChoice::None)
    }

    fn assert_no_forced_choice(p: &PreparedConverse) {
        assert!(
            !p.has_forced_tool_choice(),
            "forced tool choice on the native path"
        );
    }

    fn bedrock_part(call_id: Option<&str>) -> ContentPart {
        ContentPart::ProviderData {
            provider: crate::PROVIDER_DATA_KEY.to_owned(),
            call_id: call_id.map(str::to_owned),
            data: json!({"kind": "FAKE"}),
        }
    }

    fn other_part() -> ContentPart {
        ContentPart::ProviderData {
            provider: "anthropic".to_owned(),
            call_id: None,
            data: json!({"x": 1}),
        }
    }

    #[test]
    fn strip_removes_only_bedrock_parts() {
        let user = user_text("hi");
        let items = vec![
            user.clone(),
            Item::AssistantMessage {
                content: vec![
                    ContentPart::Text { text: "a".into() },
                    bedrock_part(None),
                    other_part(),
                ],
                agent: Some("ag".into()),
            },
        ];
        let out = strip_bedrock_parts(&items);
        let as_json = |i: &Item| serde_json::to_value(i).unwrap();
        assert_eq!(as_json(&out[0]), as_json(&user));
        assert_eq!(
            as_json(&out[1]),
            as_json(&Item::AssistantMessage {
                content: vec![ContentPart::Text { text: "a".into() }, other_part()],
                agent: Some("ag".into()),
            })
        );
    }

    fn cfg_with(t: crate::settings::ExtendedThinking) -> Config {
        let mut cfg = claude_cfg();
        cfg.reasoning.thinking = t;
        cfg
    }

    #[test]
    fn gate_follows_the_thinking_setting() {
        use crate::settings::{Effort, ExtendedThinking};
        let items = vec![user_text("hi")];
        let mut disabled = cfg_with(ExtendedThinking::Disabled);
        assert!(!History::new(&disabled, &items).replay);
        disabled.reasoning.effort = Some(Effort::High);
        disabled.reasoning.anthropic_beta = vec!["b".to_owned()];
        assert!(!History::new(&disabled, &items).replay);
        let enabled = cfg_with(ExtendedThinking::Enabled {
            budget_tokens: 1024,
        });
        assert!(History::new(&enabled, &items).replay);
        assert!(History::new(&cfg_with(ExtendedThinking::Adaptive), &items).replay);
    }

    #[test]
    fn disabled_with_bedrock_data_gives_main_messages() {
        let tool_args = json!({"a": 1});
        let build_items = |with: bool| {
            let extra = |c: ContentPart| {
                if with {
                    vec![bedrock_part(None), c]
                } else {
                    vec![c]
                }
            };
            let mut first = extra(ContentPart::Text { text: "t".into() });
            if with {
                first.push(bedrock_part(Some("tu_1")));
            }
            let mut second = vec![ContentPart::ToolUse {
                call_id: "tu_1".into(),
                name: "lookup".into(),
                args: tool_args.clone(),
            }];
            if with {
                second.insert(0, bedrock_part(Some("tu_1")));
            }
            vec![
                user_text("q"),
                Item::AssistantMessage {
                    content: first,
                    agent: None,
                },
                Item::AssistantMessage {
                    content: second,
                    agent: None,
                },
                Item::ToolResult {
                    call_id: "tu_1".into(),
                    content: vec![ContentPart::Text { text: "r".into() }],
                },
                user_text("go on"),
            ]
        };
        let cfg = claude_cfg();
        for path in [OutputPath::ForcedTool, OutputPath::Native] {
            let mut with = ModelRequest::new();
            with.messages = build_items(true);
            let mut without = ModelRequest::new();
            without.messages = build_items(false);
            assert_eq!(
                to_wire_json(&build_request(&cfg, &with, path).unwrap()),
                to_wire_json(&build_request(&cfg, &without, path).unwrap()),
            );
        }
    }

    fn user_text(s: &str) -> Item {
        Item::UserMessage {
            content: vec![ContentPart::Text { text: s.to_owned() }],
        }
    }

    // ── Nova 1 leading-underscore tool names (SMA-877) ────────────────────────

    fn tools_req(names: &[&str]) -> ModelRequest {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = names
            .iter()
            .map(|n| ToolDef::new(*n, "A tool", json!({"type": "object"})))
            .collect();
        req
    }

    #[test]
    fn nova_1_collision_fails_at_build() {
        let req = tools_req(&["x", "_x"]);
        let err = build(&make_cfg("eu.amazon.nova-pro-v1:0"), &req).unwrap_err();
        assert!(err.to_string().contains("leading underscores"), "{err}");
    }

    #[test]
    fn nova_2_and_claude_accept_the_same_tool_set() {
        let req = tools_req(&["x", "_x"]);
        for id in [
            "global.amazon.nova-2-lite-v1:0",
            "eu.anthropic.claude-haiku-4-5-20251001-v1:0",
        ] {
            let p = build(&make_cfg(id), &req).unwrap();
            assert!(p.tool_names.is_empty(), "{id}");
        }
    }

    #[test]
    fn nova_1_sends_the_declared_name_and_keeps_a_map() {
        let req = tools_req(&["_x_tool"]);
        let p = build(&make_cfg("eu.amazon.nova-pro-v1:0"), &req).unwrap();
        let w = to_wire_json(&p);
        assert_eq!(w["toolConfig"]["tools"][0]["toolSpec"]["name"], "_x_tool");
        assert_eq!(p.tool_names.restore_tool("x_tool"), Some("_x_tool"));
    }

    #[test]
    fn nova_1_tool_choice_tool_name_is_unchanged() {
        let mut req = tools_req(&["_x_tool"]);
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "_x_tool".to_owned(),
        });
        let p = build(&make_cfg("eu.amazon.nova-pro-v1:0"), &req).unwrap();
        let w = to_wire_json(&p);
        assert_eq!(w["toolConfig"]["toolChoice"]["tool"]["name"], "_x_tool");
    }

    const NOVA_PRO_ID: &str = "eu.amazon.nova-pro-v1:0";

    fn prop(name: &str) -> serde_json::Value {
        json!({"type":"object","properties":{ name: {"type":"string"} }})
    }

    fn schema_tool(name: &str, schema: serde_json::Value) -> ToolDef {
        ToolDef::new(name, "A tool", schema)
    }

    fn parsed_text(s: Option<String>) -> serde_json::Value {
        serde_json::from_str(&s.expect("renamed")).unwrap()
    }

    #[test]
    fn nova_1_request_builds_argument_maps_for_tools_and_structured_output() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![schema_tool("_x_tool", prop("_id"))];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Rec".to_owned(),
            schema: prop("_id"),
            strict: false,
        });
        let p = build(&make_cfg(NOVA_PRO_ID), &req).unwrap();
        let tool = p.tool_names.args_for("_x_tool").unwrap();
        assert_eq!(
            parsed_text(tool.restore(r#"{"id":"a"}"#)),
            json!({"_id":"a"})
        );
        let synth = p.tool_names.args_for(SYNTHESIZED_TOOL_NAME).unwrap();
        assert_eq!(
            parsed_text(synth.restore(r#"{"id":"a"}"#)),
            json!({"_id":"a"})
        );
        assert_eq!(p.tool_names.restore_tool("x_tool"), Some("_x_tool"));
    }

    #[test]
    fn nova_1_root_ref_and_any_of_schemas_are_mapped() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![
            schema_tool(
                "a_tool",
                json!({"$ref":"#/$defs/R","$defs":{"R":{"type":"object","properties":{"_id":{"type":"string"}}}}}),
            ),
            schema_tool(
                "b_tool",
                json!({"anyOf":[
                    {"type":"object","properties":{"_a":{"type":"string"}}},
                    {"type":"object","properties":{"b":{"type":"string"}}}
                ]}),
            ),
            schema_tool(
                "c_tool",
                json!({"anyOf":[{"type":"object","properties":{"x":{"type":"string"}}}],
                       "properties":{"_s":{"type":"string"}}}),
            ),
        ];
        let p = build(&make_cfg(NOVA_PRO_ID), &req).unwrap();
        let a = p.tool_names.args_for("a_tool").unwrap();
        assert_eq!(parsed_text(a.restore(r#"{"id":"1"}"#)), json!({"_id":"1"}));
        let b = p.tool_names.args_for("b_tool").unwrap();
        assert_eq!(parsed_text(b.restore(r#"{"a":"1"}"#)), json!({"_a":"1"}));
        // The map must follow the schema that is on the wire.
        let tools = p.tool_config.as_ref().unwrap().tools();
        let aws_sdk_bedrockruntime::types::Tool::ToolSpec(spec) = &tools[2] else {
            panic!("third tool must be a tool spec");
        };
        let Some(aws_sdk_bedrockruntime::types::ToolInputSchema::Json(doc)) = spec.input_schema()
        else {
            panic!("third tool must have a JSON schema");
        };
        let c_schema = crate::document::document_to_value(doc);
        let on_wire = c_schema["properties"].get("_s").is_some();
        let renames = p
            .tool_names
            .args_for("c_tool")
            .and_then(|c| c.restore(r#"{"s":"1"}"#))
            .is_some();
        // The rewrite replaces a root combinator with its first branch and
        // drops the sibling `properties`, so `_s` is not on the wire.
        assert!(!on_wire, "wire schema: {c_schema}");
        assert_eq!(on_wire, renames, "wire schema: {c_schema}");
    }

    #[test]
    fn nova_1_argument_collision_fails_the_build() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![schema_tool(
            "lookup",
            json!({"type":"object","properties":{"id":{"type":"string"},"_id":{"type":"string"}}}),
        )];
        let err = build(&make_cfg(NOVA_PRO_ID), &req).unwrap_err().to_string();
        assert!(err.contains("tool 'lookup'"), "{err}");
        assert!(err.contains("'_id' and 'id'"), "{err}");

        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Rec".to_owned(),
            schema: json!({"type":"object","properties":{"id":{"type":"string"},"_id":{"type":"string"}}}),
            strict: false,
        });
        let err = build(&make_cfg(NOVA_PRO_ID), &req).unwrap_err().to_string();
        assert!(err.contains("structured-output schema 'Rec'"), "{err}");
    }

    #[test]
    fn tool_choice_none_and_other_families_have_no_argument_maps() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![schema_tool("t", prop("_id"))];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let p = build(&make_cfg(NOVA_PRO_ID), &req).unwrap();
        assert!(p.tool_names.args_for("t").is_none());

        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![schema_tool(
            "t",
            json!({"type":"object","properties":{"id":{"type":"string"},"_id":{"type":"string"}}}),
        )];
        let p = build(&make_cfg("global.amazon.nova-2-lite-v1:0"), &req).unwrap();
        assert!(p.tool_names.args_for("t").is_none());
    }

    #[test]
    fn family_override_does_not_change_nova_1_detection() {
        let mut cfg = make_cfg("amazon.nova-pro-v1:0");
        cfg.family = ModelFamily::Mistral;
        let req = tools_req(&["x", "_x"]);
        let err = build(&cfg, &req).unwrap_err();
        assert!(err.to_string().contains("leading underscores"), "{err}");
    }

    #[test]
    fn opaque_arn_with_nova_override_gets_no_map() {
        let arn =
            "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/a1b2c3d4e5f6";
        let mut cfg = make_cfg(arn);
        cfg.family = ModelFamily::AmazonNova;
        let req = tools_req(&["x", "_x"]);
        let p = build(&cfg, &req).unwrap();
        assert!(p.tool_names.is_empty());
    }

    #[test]
    fn tool_choice_none_with_history_skips_the_collision_check() {
        let mut req = tools_req(&["x", "_x"]);
        req.messages = vec![
            user_text("go"),
            Item::AssistantMessage {
                content: vec![ContentPart::ToolUse {
                    call_id: "tu_1".to_owned(),
                    name: "x".to_owned(),
                    args: json!({}),
                }],
                agent: None,
            },
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![ContentPart::Text {
                    text: "done".to_owned(),
                }],
            },
        ];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let p = build(&make_cfg("eu.amazon.nova-pro-v1:0"), &req).unwrap();
        assert!(p.tool_names.is_empty());
    }

    #[test]
    fn build_request_rejects_trailing_blank_user() {
        for tool_choice in [None, Some(ToolChoice::None)] {
            let mut req = ModelRequest::new();
            req.messages = vec![
                user_text("q"),
                Item::AssistantMessage {
                    content: vec![ContentPart::Text {
                        text: "a".to_owned(),
                    }],
                    agent: None,
                },
                user_text(""),
            ];
            if let Some(tc) = tool_choice {
                req.model_settings.tool_choice = Some(tc);
            }
            let err = build(&claude_cfg(), &req).unwrap_err();
            assert!(matches!(err, ModelError::Other(_)));
            assert!(
                err.to_string()
                    .contains("would end with an assistant message"),
                "{err}"
            );
        }
    }

    #[test]
    fn empty_messages_returns_error() {
        let req = ModelRequest::new();
        let err = build(&claude_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn plain_text_turn_no_tools() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hello")];
        let p = build(&claude_cfg(), &req).unwrap();
        assert_eq!(p.model_id, "anthropic.claude-sonnet-4-6");
        assert_eq!(p.messages.len(), 1);
        assert!(p.tool_config.is_none());
        assert!(!p.synthesizing);
    }

    #[test]
    fn inference_config_fields_mapped() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.temperature = Some(0.7);
        req.model_settings.top_p = Some(0.9);
        req.model_settings.max_output_tokens = Some(512);
        let p = build(&claude_cfg(), &req).unwrap();
        let ic = p.inference_config.as_ref().unwrap();
        assert!((ic.temperature().unwrap() - 0.7f32).abs() < 1e-5);
        assert!((ic.top_p().unwrap() - 0.9f32).abs() < 1e-5);
        assert_eq!(ic.max_tokens(), Some(512));
    }

    #[test]
    fn json_schema_on_claude_synthesizes() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("make a person")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Person".to_owned(),
            schema: json!({"type": "object"}),
            strict: false,
        });
        let p = build(&claude_cfg(), &req).unwrap();
        assert!(p.synthesizing);
        let tc = p.tool_config.as_ref().unwrap();
        assert_eq!(tc.tools().len(), 1);
        assert_eq!(
            tc.tools()[0].as_tool_spec().unwrap().name(),
            SYNTHESIZED_TOOL_NAME,
        );
        // tool_choice should be Tool variant pointing to synthesized name.
        let tc_choice = tc.tool_choice().unwrap();
        assert!(tc_choice.is_tool());
        assert_eq!(tc_choice.as_tool().unwrap().name(), SYNTHESIZED_TOOL_NAME,);
    }

    #[test]
    fn json_schema_on_global_sonnet_5_synthesizes() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("make a person")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Person".to_owned(),
            schema: json!({"type": "object"}),
            strict: false,
        });
        let p = build(&make_cfg("global.anthropic.claude-sonnet-5"), &req).unwrap();
        assert!(p.synthesizing);
        let tc = p.tool_config.as_ref().unwrap();
        assert_eq!(tc.tools().len(), 1);
        assert_eq!(
            tc.tools()[0].as_tool_spec().unwrap().name(),
            SYNTHESIZED_TOOL_NAME,
        );
        let tc_choice = tc.tool_choice().unwrap();
        assert!(tc_choice.is_tool());
        assert_eq!(tc_choice.as_tool().unwrap().name(), SYNTHESIZED_TOOL_NAME,);
    }

    #[test]
    fn json_schema_on_llama_degrades_to_no_synthesis() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("make a thing")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "X".to_owned(),
            schema: json!({"type": "object"}),
            strict: false,
        });
        let p = build(&llama_cfg(), &req).unwrap();
        assert!(!p.synthesizing);
        assert!(p.tool_config.is_none());
    }

    #[test]
    fn json_schema_plus_tool_choice_tool_is_conflict() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "X".to_owned(),
            schema: json!({}),
            strict: false,
        });
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "search".to_owned(),
        });
        let err = build(&claude_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn json_schema_plus_tool_choice_none_is_conflict() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "X".to_owned(),
            schema: json!({}),
            strict: false,
        });
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let err = build(&claude_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn json_object_plus_tool_choice_none_is_conflict() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.response_format = Some(ResponseFormat::JsonObject);
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let err = build(&claude_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn tool_choice_none_with_user_tools_omits_tool_config() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "Ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let p = build(&claude_cfg(), &req).unwrap();
        // toolConfig must be absent — None suppresses tool calls entirely.
        assert!(p.tool_config.is_none());
        assert!(!p.synthesizing);
    }

    #[test]
    fn tool_choice_auto_maps_to_bedrock_auto() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Auto);
        let p = build(&claude_cfg(), &req).unwrap();
        let tc = p.tool_config.as_ref().unwrap();
        assert!(tc.tool_choice().unwrap().is_auto());
    }

    #[test]
    fn tool_choice_required_maps_to_bedrock_any() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        let p = build(&claude_cfg(), &req).unwrap();
        let tc = p.tool_config.as_ref().unwrap();
        assert!(tc.tool_choice().unwrap().is_any());
    }

    #[test]
    fn tool_choice_tool_maps_to_bedrock_specific_on_claude() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "ping".to_owned(),
        });
        let p = build(&claude_cfg(), &req).unwrap();
        let tc = p.tool_config.as_ref().unwrap();
        let choice = tc.tool_choice().unwrap();
        assert!(choice.is_tool());
        assert_eq!(choice.as_tool().unwrap().name(), "ping");
    }

    #[test]
    fn reserved_tool_name_rejected() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new(SYNTHESIZED_TOOL_NAME, "bad", json!({}))];
        let err = build(&claude_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn to_wire_json_projection_is_stable() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hello")];
        let p = build(&claude_cfg(), &req).unwrap();
        let w = to_wire_json(&p);
        assert_eq!(w["modelId"], "anthropic.claude-sonnet-4-6");
        assert_eq!(w["messages"][0]["role"], "user");
        assert_eq!(w["messages"][0]["content"][0]["text"], "hello");
        assert!(!w["synthesizing"].as_bool().unwrap());
    }

    // ── Snapshot tests (migrated from tests/converse_request.rs) ─────────────

    #[test]
    fn snap_plain_text_turn() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hello")];
        let p = build(&claude_cfg(), &req).unwrap();
        assert_json_snapshot!(to_wire_json(&p));
    }

    #[test]
    fn snap_tool_call_and_result() {
        let mut req = ModelRequest::new();
        req.tools = vec![ToolDef::new(
            "get_balance",
            "Get account balance",
            json!({"type": "object", "properties": {"account_id": {"type": "string"}}}),
        )];
        req.messages = vec![
            user_text("What's my balance?"),
            Item::AssistantMessage {
                content: vec![ContentPart::ToolUse {
                    call_id: "tu_1".to_owned(),
                    name: "get_balance".to_owned(),
                    args: json!({"account_id": "acc_123"}),
                }],
                agent: None,
            },
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![ContentPart::Text {
                    text: "$1,234.56".to_owned(),
                }],
            },
        ];
        let p = build(&claude_cfg(), &req).unwrap();
        assert_json_snapshot!(to_wire_json(&p));
    }

    #[test]
    fn snap_structured_output_json_schema_on_claude_synthesizes() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Extract the transaction data.")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Transaction".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "amount": {"type": "number"},
                    "currency": {"type": "string"},
                },
                "required": ["amount", "currency"]
            }),
            strict: false,
        });
        let p = build(&claude_cfg(), &req).unwrap();
        assert_json_snapshot!(to_wire_json(&p));
    }

    #[test]
    fn snap_tool_choice_auto() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "Ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Auto);
        let p = build(&claude_cfg(), &req).unwrap();
        assert_json_snapshot!(to_wire_json(&p));
    }

    #[test]
    fn snap_tool_choice_required() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "Ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        let p = build(&claude_cfg(), &req).unwrap();
        assert_json_snapshot!(to_wire_json(&p));
    }

    #[test]
    fn snap_tool_choice_specific_tool() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "Ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "ping".to_owned(),
        });
        let p = build(&claude_cfg(), &req).unwrap();
        assert_json_snapshot!(to_wire_json(&p));
    }

    #[test]
    fn snap_inference_config_temperature_top_p_max_tokens() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.temperature = Some(0.7);
        req.model_settings.top_p = Some(0.9);
        req.model_settings.max_output_tokens = Some(256);
        let p = build(&claude_cfg(), &req).unwrap();
        assert_json_snapshot!(to_wire_json(&p));
    }

    #[test]
    fn snap_unsupported_family_json_schema_degrades_to_no_synthesis() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("classify this")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Category".to_owned(),
            schema: json!({"type": "object", "properties": {"label": {"type": "string"}}}),
            strict: false,
        });
        let p = build(&llama_cfg(), &req).unwrap();
        let wire = to_wire_json(&p);
        assert_eq!(wire["synthesizing"], false);
        assert_json_snapshot!(wire);
    }

    #[test]
    fn snap_conflict_json_schema_plus_tool_choice_tool_returns_err() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "X".to_owned(),
            schema: json!({}),
            strict: false,
        });
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "some_tool".to_owned(),
        });
        let err = build(&claude_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn snap_tool_choice_none_with_user_tools_omits_tool_config() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "Ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let p = build(&claude_cfg(), &req).unwrap();
        // toolConfig must be null in wire representation
        assert_json_snapshot!(to_wire_json(&p));
    }

    // ── maxTokens omission tests ──────────────────────────────────────────────

    #[test]
    fn no_max_output_tokens_omits_max_tokens_from_wire() {
        // When the caller sets neither max_output_tokens nor builder default,
        // inferenceConfig must be absent (no maxTokens, no temperature, no topP).
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hello")];
        let p = build(&claude_cfg(), &req).unwrap();
        // inferenceConfig should be None — no fields to populate.
        assert!(
            p.inference_config.is_none(),
            "inferenceConfig should be absent when no inference fields are set",
        );
        // Wire JSON must not contain maxTokens.
        let w = to_wire_json(&p);
        assert_eq!(
            w["inferenceConfig"],
            serde_json::Value::Null,
            "wire inferenceConfig should be null when nothing is set",
        );
    }

    #[test]
    fn explicit_max_output_tokens_sets_max_tokens_on_wire() {
        // When the caller sets max_output_tokens the wire must carry maxTokens.
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hello")];
        req.model_settings.max_output_tokens = Some(512);
        let p = build(&claude_cfg(), &req).unwrap();
        let ic = p
            .inference_config
            .as_ref()
            .expect("inferenceConfig present");
        assert_eq!(ic.max_tokens(), Some(512));
        let w = to_wire_json(&p);
        assert_eq!(w["inferenceConfig"]["maxTokens"], 512);
    }

    #[test]
    fn builder_default_max_output_tokens_sets_max_tokens_on_wire() {
        // When only the builder default is set (no per-request value), the wire
        // must carry that default as maxTokens.
        let family = ModelFamily::from_model_id("anthropic.claude-sonnet-4-6");
        let capabilities = caps_for(family);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio rt");
        let client = rt.block_on(async {
            let sdk_cfg = aws_config::defaults(crate::builder::pinned_behavior_version())
                .region(aws_config::Region::new("us-east-1"))
                .test_credentials()
                .load()
                .await;
            aws_sdk_bedrockruntime::Client::new(&sdk_cfg)
        });
        let cfg_with_default = Config {
            client,
            model_id: "anthropic.claude-sonnet-4-6".to_owned(),
            family,
            capabilities,
            max_output_default: Some(2048),
            native_tool_types: true,
            reasoning: crate::settings::ReasoningFields::default(),
        };

        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hello")];
        // No per-request max_output_tokens — builder default should apply.
        let p = build(&cfg_with_default, &req).unwrap();
        let ic = p
            .inference_config
            .as_ref()
            .expect("inferenceConfig present");
        assert_eq!(ic.max_tokens(), Some(2048));
        let w = to_wire_json(&p);
        assert_eq!(w["inferenceConfig"]["maxTokens"], 2048);
    }

    // ── Fix A tests: family-gated conflict guards + ToolChoice::Required ─────

    #[test]
    fn json_schema_plus_tool_choice_tool_on_unsupported_family_is_ok() {
        // On a family that doesn't support synthesis, JsonSchema + ToolChoice::Tool must NOT error
        // (the format degrades to text, so there's no real conflict).
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "X".to_owned(),
            schema: json!({}),
            strict: false,
        });
        req.tools = vec![ToolDef::new("search", "search", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "search".to_owned(),
        });
        // Must succeed: on Llama there's no synthesis, so no conflict
        let p = build(&llama_cfg(), &req).unwrap();
        assert!(!p.synthesizing);
    }

    #[test]
    fn json_schema_plus_tool_choice_none_on_unsupported_family_is_ok() {
        // On a family that doesn't support synthesis, JsonSchema + ToolChoice::None must NOT error.
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "X".to_owned(),
            schema: json!({}),
            strict: false,
        });
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let p = build(&llama_cfg(), &req).unwrap();
        assert!(!p.synthesizing);
        assert!(p.tool_config.is_none()); // None suppresses tool_config
    }

    #[test]
    fn tool_choice_required_on_unsupported_family_omits_tool_choice() {
        // ToolChoice::Required on Llama must NOT produce toolChoice: {any:{}}
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        let p = build(&llama_cfg(), &req).unwrap();
        // tool_config should still be present (tools exist) but toolChoice should be omitted
        let tc = p.tool_config.as_ref().unwrap();
        // toolChoice absent (None) because family doesn't support it
        assert!(tc.tool_choice().is_none());
    }

    #[test]
    fn tool_choice_required_on_supported_family_maps_to_any() {
        // Sanity check: Required still works on Claude
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        let p = build(&claude_cfg(), &req).unwrap();
        let tc = p.tool_config.as_ref().unwrap();
        assert!(tc.tool_choice().unwrap().is_any());
    }

    // ── Fix B tests: validate forced tool choices ─────────────────────────────

    #[test]
    fn forced_tool_choice_tool_missing_tool_name_returns_error() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("ping", "ping", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "nonexistent".to_owned(),
        });
        let err = build(&claude_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn forced_tool_choice_required_no_tools_returns_error() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        // No tools added, ToolChoice::Required on supported family
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        let err = build(&claude_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn per_request_max_output_overrides_builder_default() {
        // Per-request value takes precedence over builder default.
        let family = ModelFamily::from_model_id("anthropic.claude-sonnet-4-6");
        let capabilities = caps_for(family);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio rt");
        let client = rt.block_on(async {
            let sdk_cfg = aws_config::defaults(crate::builder::pinned_behavior_version())
                .region(aws_config::Region::new("us-east-1"))
                .test_credentials()
                .load()
                .await;
            aws_sdk_bedrockruntime::Client::new(&sdk_cfg)
        });
        let cfg_with_default = Config {
            client,
            model_id: "anthropic.claude-sonnet-4-6".to_owned(),
            family,
            capabilities,
            max_output_default: Some(2048),
            native_tool_types: true,
            reasoning: crate::settings::ReasoningFields::default(),
        };

        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hello")];
        req.model_settings.max_output_tokens = Some(256);
        let p = build(&cfg_with_default, &req).unwrap();
        let ic = p
            .inference_config
            .as_ref()
            .expect("inferenceConfig present");
        assert_eq!(ic.max_tokens(), Some(256));
    }

    // ── Native path (SMA-839) ─────────────────────────────────────────────────

    fn transaction_format() -> ResponseFormat {
        ResponseFormat::JsonSchema {
            name: "Transaction".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "amount": {"type": "number"},
                    "currency": {"type": "string"},
                },
                "required": ["amount", "currency"]
            }),
            strict: false,
        }
    }

    fn search_tool() -> ToolDef {
        ToolDef::new(
            "search",
            "Search",
            json!({"type": "object", "properties": {"q": {"type": "string"}}}),
        )
    }

    fn get_balance_tool() -> ToolDef {
        ToolDef::new(
            "get_balance",
            "Get account balance",
            json!({"type": "object", "properties": {"account_id": {"type": "string"}}}),
        )
    }

    /// A user turn, one tool call and its result.
    fn tool_round_history() -> Vec<Item> {
        vec![
            user_text("What's my balance?"),
            Item::AssistantMessage {
                content: vec![ContentPart::ToolUse {
                    call_id: "tu_1".to_owned(),
                    name: "get_balance".to_owned(),
                    args: json!({"account_id": "acc_123"}),
                }],
                agent: None,
            },
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![ContentPart::Text {
                    text: "$1,234.56".to_owned(),
                }],
            },
        ]
    }

    fn tool_names(w: &serde_json::Value) -> Vec<String> {
        w["toolConfig"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["toolSpec"]["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn native_json_schema_anchor_sends_tool_choice_none_for_every_caller_choice() {
        for choice in [
            None,
            Some(ToolChoice::None),
            Some(ToolChoice::Auto),
            Some(ToolChoice::Required),
        ] {
            let mut req = ModelRequest::new();
            req.messages = tool_round_history();
            req.model_settings.response_format = Some(transaction_format());
            req.model_settings.tool_choice = choice.clone();
            let p = build(&sonnet55_cfg(), &req).unwrap();
            let w = to_wire_json(&p);
            assert_eq!(
                tool_names(&w),
                vec![SYNTHESIZED_TOOL_NAME.to_owned()],
                "{choice:?}"
            );
            assert!(w["toolConfig"]["toolChoice"].is_null(), "{choice:?}");
            assert_eq!(
                w["additionalModelRequestFields"]["tool_choice"],
                json!({"type": "none"}),
                "{choice:?}"
            );
            assert!(!p.synthesizing, "{choice:?}");
            assert!(p.anchor_tool_choice_none(), "{choice:?}");
            if choice == Some(ToolChoice::Required) {
                assert_eq!(p.notices, vec![NativeNotice::RequiredOmitted]);
            }
        }
    }

    #[test]
    fn native_anchor_keeps_tool_choice_none_with_thinking() {
        use crate::settings::ExtendedThinking;
        for (id, t) in [
            (
                "global.anthropic.claude-sonnet-5-5",
                ExtendedThinking::Adaptive,
            ),
            (
                "anthropic.claude-haiku-4-5-20251001-v1:0",
                ExtendedThinking::Enabled {
                    budget_tokens: 1024,
                },
            ),
        ] {
            let mut cfg = make_cfg(id);
            cfg.reasoning.thinking = t;
            let mut req = ModelRequest::new();
            req.messages = tool_round_history();
            req.model_settings.response_format = Some(transaction_format());
            let w = to_wire_json(&build(&cfg, &req).unwrap());
            let f = &w["additionalModelRequestFields"];
            assert_eq!(f["tool_choice"], json!({"type": "none"}), "{id}");
            assert!(f["thinking"].is_object(), "{id}");
        }
    }

    #[test]
    fn native_anchor_sends_tool_choice_none_with_a_family_override() {
        let mut cfg = sonnet55_cfg();
        cfg.family = ModelFamily::Mistral;
        let mut req = ModelRequest::new();
        req.messages = tool_round_history();
        req.model_settings.response_format = Some(transaction_format());
        let p = build_request(&cfg, &req, crate::policy::OutputPath::Native).unwrap();
        assert!(none_choice_of(&p));
        assert!(p.anchor_tool_choice_none());
    }

    #[test]
    fn native_json_schema_none_without_round_has_no_anchor_rule() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![get_balance_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert!(p.tool_config.is_none());
        assert!(!none_choice_of(&p));
        assert!(!p.anchor_tool_choice_none());
    }

    #[test]
    fn json_object_anchor_has_no_anchor_rule() {
        let mut req = ModelRequest::new();
        req.messages = tool_round_history();
        req.model_settings.response_format = Some(ResponseFormat::JsonObject);
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert!(p.synthesizing);
        assert!(!none_choice_of(&p));
        assert!(!p.anchor_tool_choice_none());
    }

    #[test]
    fn json_schema_on_global_sonnet_5_5_uses_native_output() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("make a person")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Person".to_owned(),
            schema: json!({"type": "object"}),
            strict: false,
        });
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(p.tool_config.is_none());
        assert!(!p.synthesizing);
        let js = p
            .output_config
            .as_ref()
            .unwrap()
            .text_format()
            .unwrap()
            .structure()
            .unwrap()
            .as_json_schema()
            .unwrap();
        assert_eq!(js.name(), Some("Person"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(js.schema()).unwrap(),
            json!({"type": "object", "additionalProperties": false})
        );
    }

    #[test]
    fn snap_native_json_schema() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Extract the transaction data.")];
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(!p.synthesizing);
        let w = to_wire_json(&p);
        assert!(w["toolConfig"].is_null());
        assert_eq!(w["outputConfig"]["textFormat"]["type"], "json_schema");
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_json_schema_finalizing_turn_anchor() {
        let mut req = ModelRequest::new();
        req.messages = tool_round_history();
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(!p.synthesizing);
        assert!(none_choice_of(&p));
        let w = to_wire_json(&p);
        assert_eq!(tool_names(&w), vec![SYNTHESIZED_TOOL_NAME.to_owned()]);
        assert!(w["toolConfig"]["toolChoice"].is_null());
        assert_eq!(w["outputConfig"]["textFormat"]["type"], "json_schema");
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_json_object_degrades_to_text() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Give me a JSON object.")];
        req.model_settings.response_format = Some(ResponseFormat::JsonObject);
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(!p.synthesizing);
        assert_eq!(p.notices, vec![NativeNotice::JsonObjectAsText]);
        let w = to_wire_json(&p);
        assert!(w.get("outputConfig").is_none());
        assert!(w["toolConfig"].is_null());
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_json_object_finalizing_turn_anchor() {
        // Ruling P6: tool history + no user tools → the synthesized tool is the anchor.
        let mut req = ModelRequest::new();
        req.messages = tool_round_history();
        req.model_settings.response_format = Some(ResponseFormat::JsonObject);
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(p.synthesizing);
        assert_eq!(p.notices, vec![NativeNotice::JsonObjectAsText]);
        let w = to_wire_json(&p);
        assert!(w.get("outputConfig").is_none());
        assert_eq!(tool_names(&w), vec![SYNTHESIZED_TOOL_NAME.to_owned()]);
        assert!(w["toolConfig"]["toolChoice"].is_null());
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_tool_choice_required_omitted() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![search_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert_eq!(p.notices, vec![NativeNotice::RequiredOmitted]);
        let w = to_wire_json(&p);
        assert!(w["toolConfig"]["toolChoice"].is_null());
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_tool_choice_tool_omitted() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![search_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "search".to_owned(),
        });
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert_eq!(p.notices, vec![NativeNotice::ToolOmitted]);
        let w = to_wire_json(&p);
        assert!(w["toolConfig"]["toolChoice"].is_null());
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_tool_choice_auto() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![search_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::Auto);
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(p.notices.is_empty());
        let w = to_wire_json(&p);
        assert_eq!(w["toolConfig"]["toolChoice"], json!({"auto": {}}));
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_tool_choice_none_with_json_schema() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Extract the transaction data.")];
        req.tools = vec![search_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(!p.synthesizing);
        let w = to_wire_json(&p);
        assert!(w["toolConfig"].is_null());
        assert_eq!(w["outputConfig"]["textFormat"]["type"], "json_schema");
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_tool_choice_none_json_schema_finalizing_anchor() {
        let mut req = ModelRequest::new();
        req.messages = tool_round_history();
        req.tools = vec![get_balance_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(!p.synthesizing);
        assert!(none_choice_of(&p));
        let w = to_wire_json(&p);
        assert_eq!(tool_names(&w), vec![SYNTHESIZED_TOOL_NAME.to_owned()]);
        assert!(w["toolConfig"]["toolChoice"].is_null());
        assert_eq!(w["outputConfig"]["textFormat"]["type"], "json_schema");
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_json_schema_plus_tool_choice_tool() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Extract the transaction data.")];
        req.tools = vec![search_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "search".to_owned(),
        });
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert_eq!(p.notices, vec![NativeNotice::ToolOmitted]);
        let w = to_wire_json(&p);
        assert!(w["toolConfig"]["toolChoice"].is_null());
        assert_eq!(w["outputConfig"]["textFormat"]["type"], "json_schema");
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_json_schema_plus_required() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Extract the transaction data.")];
        req.tools = vec![search_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert_eq!(p.notices, vec![NativeNotice::RequiredOmitted]);
        let w = to_wire_json(&p);
        assert!(w["toolConfig"]["toolChoice"].is_null());
        assert_eq!(w["outputConfig"]["textFormat"]["type"], "json_schema");
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_native_user_tools_plus_json_schema() {
        let mut req = ModelRequest::new();
        req.messages = tool_round_history();
        req.tools = vec![get_balance_tool()];
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(!p.synthesizing);
        let w = to_wire_json(&p);
        assert_eq!(tool_names(&w), vec!["get_balance".to_owned()]);
        assert_eq!(w["outputConfig"]["textFormat"]["type"], "json_schema");
        assert_json_snapshot!(w);
    }

    #[test]
    fn native_tool_choice_required_no_tools_is_error() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        let err = build(&sonnet55_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
        assert!(
            err.to_string().contains("requires at least one tool"),
            "{err}"
        );
    }

    #[test]
    fn native_tool_choice_required_json_object_no_tools_is_omitted() {
        // Ruling P7: no error; the choice is omitted with a notice.
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        req.model_settings.response_format = Some(ResponseFormat::JsonObject);
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_no_forced_choice(&p);
        assert!(p.tool_config.is_none());
        assert!(p.output_config.is_none());
        assert!(!p.synthesizing);
        assert_eq!(
            p.notices,
            vec![
                NativeNotice::JsonObjectAsText,
                NativeNotice::RequiredOmitted
            ]
        );
    }

    #[test]
    fn native_tool_choice_tool_unknown_name_is_error() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![search_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: "missing".to_owned(),
        });
        let err = build(&sonnet55_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
        assert!(
            err.to_string().contains("not defined in the tool list"),
            "{err}"
        );
    }

    #[test]
    fn native_tool_choice_tool_cannot_select_the_anchor() {
        // The anchor is not a user tool. Selecting it by name is an error, also
        // when the history has a tool round and the anchor is sent.
        let mut req = ModelRequest::new();
        req.messages = tool_round_history();
        req.model_settings.response_format = Some(transaction_format());
        req.model_settings.tool_choice = Some(ToolChoice::Tool {
            name: SYNTHESIZED_TOOL_NAME.to_owned(),
        });
        let err = build(&sonnet55_cfg(), &req).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
        assert!(
            err.to_string().contains("not defined in the tool list"),
            "{err}"
        );
    }

    #[test]
    fn native_map_schema_fails_and_forced_map_schema_builds() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Count the words.")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "m".into(),
            schema: json!({"type":"object","properties":{"m":{"type":"object",
                "additionalProperties":{"type":"integer"}}}}),
            strict: false,
        });
        let cfg = make_cfg("global.anthropic.claude-sonnet-5-5");
        let e = build_request(&cfg, &req, OutputPath::Native).err().unwrap();
        assert!(matches!(e, ModelError::Other(_)), "{e:?}");
        let text = e.to_string();
        assert!(text.starts_with(native_schema::ERROR_PREFIX), "{text}");
        assert!(
            text.starts_with(
                "the output schema has no form that native structured output accepts:"
            ),
            "{text}"
        );
        assert!(
            text.contains("`additionalProperties` at /properties/m"),
            "{text}"
        );
        // The forced path sends the raw schema and does not run the transform.
        let p = build_request(&cfg, &req, OutputPath::ForcedTool).unwrap();
        assert!(p.notices.is_empty());
        assert_eq!(p.schema_pointers, SchemaPointers::default());
    }

    #[test]
    fn native_request_reports_a_closed_free_object() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Extract the metadata.")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "M".into(),
            schema: json!({"type":"object","properties":{"meta":{"type":"object"}}}),
            strict: false,
        });
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_eq!(
            p.notices,
            vec![
                NativeNotice::FreeObjectClosed,
                NativeNotice::RequiredOmitted
            ]
        );
        assert_eq!(p.schema_pointers.closed_free_objects, ["/properties/meta"]);
        assert!(p.schema_pointers.removed_branches.is_empty());
        let w = to_wire_json(&p);
        assert_eq!(
            w["outputConfig"]["textFormat"]["structure"]["jsonSchema"]["schema"]["properties"]
                ["meta"],
            json!({"type":"object","additionalProperties":false})
        );
    }

    #[test]
    fn native_request_reports_a_removed_branch() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Extract the value.")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "B".into(),
            schema: json!({"type":"object","properties":{"x":{"anyOf":[{"type":"string"},false]}},
                "required":["x"]}),
            strict: false,
        });
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_eq!(p.notices, vec![NativeNotice::BranchesRemoved]);
        assert_eq!(
            p.schema_pointers.removed_branches,
            ["/properties/x/anyOf/1"]
        );
        assert!(p.schema_pointers.closed_free_objects.is_empty());
    }

    #[test]
    fn native_path_reports_no_notices_for_plain_requests() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hello")];
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert!(p.notices.is_empty());
        assert!(p.output_config.is_none());
        assert!(p.tool_config.is_none());
        assert!(!p.synthesizing);
    }

    #[test]
    fn forced_path_reports_no_output_config_or_notices() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Extract the transaction data.")];
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&claude_cfg(), &req).unwrap();
        assert!(p.output_config.is_none());
        assert!(p.notices.is_empty());
        assert!(p.has_forced_tool_choice());
    }

    fn assert_forced_path_kept(model_id: &str) -> serde_json::Value {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Extract the transaction data.")];
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&make_cfg(model_id), &req).unwrap();
        let w = to_wire_json(&p);
        assert_eq!(
            w["toolConfig"]["toolChoice"],
            json!({"tool": {"name": SYNTHESIZED_TOOL_NAME}})
        );
        assert!(w.get("outputConfig").is_none());
        w
    }

    #[test]
    fn snap_forced_path_kept_on_sonnet_5() {
        assert_json_snapshot!(assert_forced_path_kept("global.anthropic.claude-sonnet-5"));
    }

    #[test]
    fn snap_forced_path_kept_on_haiku_5_5() {
        assert_json_snapshot!(assert_forced_path_kept("global.anthropic.claude-haiku-5-5"));
    }

    // ── ToolChoice::None with a tool history (SMA-833) ────────────────────────

    fn nova_cfg() -> Config {
        make_cfg("global.amazon.nova-2-lite-v1:0")
    }

    fn haiku55_cfg() -> Config {
        make_cfg("global.anthropic.claude-haiku-5-5")
    }

    fn none_after_tool_round() -> ModelRequest {
        let mut req = ModelRequest::new();
        req.messages = tool_round_history();
        req.tools = vec![get_balance_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        req
    }

    #[test]
    fn snap_forced_path_tool_choice_none_after_tool_round_on_claude() {
        let p = build(&haiku55_cfg(), &none_after_tool_round()).unwrap();
        assert!(none_choice_of(&p));
        assert!(!p.synthesizing);
        let w = to_wire_json(&p);
        assert_eq!(tool_names(&w), vec!["get_balance".to_owned()]);
        assert!(w["toolConfig"]["toolChoice"].is_null());
        assert_eq!(
            w["additionalModelRequestFields"],
            json!({"tool_choice": {"type": "none"}})
        );
        assert_json_snapshot!(w);
    }

    #[test]
    fn snap_tool_choice_none_after_tool_round_on_nova() {
        let p = build(&nova_cfg(), &none_after_tool_round()).unwrap();
        assert!(!none_choice_of(&p));
        let w = to_wire_json(&p);
        assert!(w["toolConfig"].is_null());
        assert!(w.get("additionalModelRequestFields").is_none());
        let texts: Vec<String> = w["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().unwrap().iter())
            .filter_map(|b| b["text"].as_str().map(str::to_owned))
            .collect();
        assert!(
            texts.contains(&r#"[tool call tu_1: get_balance {"account_id":"acc_123"}]"#.to_owned())
        );
        assert!(texts.contains(&r#"[tool result tu_1: "$1,234.56"]"#.to_owned()));
        assert_json_snapshot!(w);
    }

    #[test]
    fn native_tool_choice_none_after_tool_round_on_claude() {
        let p = build(&sonnet55_cfg(), &none_after_tool_round()).unwrap();
        assert!(none_choice_of(&p));
        assert!(p.output_config.is_none());
        let w = to_wire_json(&p);
        assert_eq!(tool_names(&w), vec!["get_balance".to_owned()]);
        assert!(w.get("outputConfig").is_none());
        assert!(w["toolConfig"]["toolChoice"].is_null());
    }

    #[test]
    fn native_json_object_tool_choice_none_keeps_anchor() {
        let mut req = none_after_tool_round();
        req.model_settings.response_format = Some(ResponseFormat::JsonObject);
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert!(p.synthesizing);
        assert!(!none_choice_of(&p));
        let w = to_wire_json(&p);
        assert_eq!(tool_names(&w), vec![SYNTHESIZED_TOOL_NAME.to_owned()]);
    }

    #[test]
    fn native_text_history_through_build_native_on_nova() {
        let req = none_after_tool_round();
        let cfg = nova_cfg();
        let history = History::new(&cfg, &req.messages);
        let p = native::build_native(&cfg, &req, &history).unwrap();
        assert!(!none_choice_of(&p));
        let w = to_wire_json(&p);
        assert!(w["toolConfig"].is_null());
        assert!(!crate::translate::tool_choice_none::has_tool_round(
            &p.messages
        ));
    }

    #[test]
    fn none_shape_is_the_same_on_both_paths() {
        let req = none_after_tool_round();
        let cfg = haiku55_cfg();
        let forced = to_wire_json(&build_request(&cfg, &req, OutputPath::ForcedTool).unwrap());
        let native = to_wire_json(&build_request(&cfg, &req, OutputPath::Native).unwrap());
        assert_eq!(forced["toolConfig"], native["toolConfig"]);
        assert_eq!(
            forced["additionalModelRequestFields"],
            native["additionalModelRequestFields"]
        );
    }

    #[test]
    fn none_shape_is_the_same_on_both_paths_with_typed_tool() {
        let mut req = ModelRequest::new();
        req.messages = vec![
            user_text("remember this"),
            Item::AssistantMessage {
                content: vec![ContentPart::ToolUse {
                    call_id: "tu_1".to_owned(),
                    name: "memory".to_owned(),
                    args: json!({"command": "view", "path": "/memories"}),
                }],
                agent: None,
            },
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![ContentPart::Text {
                    text: "empty".to_owned(),
                }],
            },
        ];
        req.tools = vec![ToolDef::new("memory", "memory", json!({"type": "object"}))
            .with_provider_types(vec![paigasus_helikon_core::ProviderToolType::new(
                "anthropic",
                "memory_20250818",
            )])];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let cfg = haiku55_cfg();
        let forced = to_wire_json(&build_request(&cfg, &req, OutputPath::ForcedTool).unwrap());
        let native = to_wire_json(&build_request(&cfg, &req, OutputPath::Native).unwrap());
        assert_eq!(forced["toolConfig"], native["toolConfig"]);
        assert_eq!(
            forced["additionalModelRequestFields"],
            native["additionalModelRequestFields"]
        );
        assert_eq!(tool_names(&forced), vec![SYNTHESIZED_TOOL_NAME.to_owned()]);
        assert_eq!(
            forced["additionalModelRequestFields"],
            json!({
                "tools": [{"type": "memory_20250818", "name": "memory"}],
                "tool_choice": {"type": "none"}
            })
        );
    }

    #[test]
    fn structured_native_none_accepts_a_reserved_name_tool() {
        let mut req = none_after_tool_round();
        req.tools = vec![ToolDef::new(
            SYNTHESIZED_TOOL_NAME,
            "reserved",
            json!({"type": "object"}),
        )];
        req.model_settings.response_format = Some(transaction_format());
        let p = build(&sonnet55_cfg(), &req).unwrap();
        assert_eq!(
            p.additional,
            AdditionalFields {
                tool_choice: Some(AdditionalToolChoice::None),
                ..Default::default()
            }
        );
        let w = to_wire_json(&p);
        // Only the anchor goes out. The user tool is not sent.
        assert_eq!(tool_names(&w), vec![SYNTHESIZED_TOOL_NAME.to_owned()]);
    }

    #[test]
    fn none_without_round_accepts_a_reserved_name_tool_on_the_forced_path() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new(
            SYNTHESIZED_TOOL_NAME,
            "reserved",
            json!({"type": "object"}),
        )];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let p = build(&haiku55_cfg(), &req).unwrap();
        assert!(!none_choice_of(&p));
        assert!(to_wire_json(&p)["toolConfig"].is_null());
    }

    #[test]
    fn none_without_tool_round_keeps_shape_on_nova() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![get_balance_tool()];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let p = build(&nova_cfg(), &req).unwrap();
        assert!(!none_choice_of(&p));
        assert!(to_wire_json(&p)["toolConfig"].is_null());
    }

    #[test]
    fn other_tool_choices_never_set_the_flag() {
        let choices = [
            None,
            Some(ToolChoice::Auto),
            Some(ToolChoice::Required),
            Some(ToolChoice::Tool {
                name: "get_balance".to_owned(),
            }),
        ];
        for cfg in [claude_cfg(), sonnet55_cfg()] {
            for tc in &choices {
                let mut req = none_after_tool_round();
                req.model_settings.tool_choice = tc.clone();
                let p = build(&cfg, &req).unwrap();
                assert!(!none_choice_of(&p), "{tc:?}");
            }
        }
    }

    // ── reasoning keys (SMA-846) ──────────────────────────────────────────────

    use crate::settings::{Effort, ExtendedThinking, ReasoningFields};

    fn reasoning_cfg(id: &str, r: ReasoningFields) -> Config {
        let mut cfg = make_cfg(id);
        cfg.reasoning = r;
        cfg
    }

    fn adaptive() -> ReasoningFields {
        ReasoningFields {
            thinking: ExtendedThinking::Adaptive,
            ..Default::default()
        }
    }

    fn plain_text_request() -> ModelRequest {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hello")];
        req
    }

    #[test]
    fn effort_keys_on_forced_path() {
        let cfg = reasoning_cfg(
            "anthropic.claude-sonnet-4-6",
            ReasoningFields {
                effort: Some(Effort::Max),
                ..Default::default()
            },
        );
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("go")];
        req.tools = vec![ToolDef::new("t", "t", json!({"type": "object"}))];
        req.model_settings.tool_choice = Some(ToolChoice::Required);
        let w = to_wire_json(&build_request(&cfg, &req, OutputPath::ForcedTool).unwrap());
        assert_eq!(w["toolConfig"]["toolChoice"], json!({"any": {}}));
        assert_eq!(
            w["additionalModelRequestFields"],
            json!({"output_config": {"effort": "max"}})
        );
    }

    #[test]
    fn thinking_keys_on_native_path() {
        let cfg = reasoning_cfg("global.anthropic.claude-sonnet-5-5", adaptive());
        let mut req = plain_text_request();
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "T".to_owned(),
            schema: json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]}),
            strict: false,
        });
        let w = to_wire_json(&build_request(&cfg, &req, OutputPath::Native).unwrap());
        assert!(!w["outputConfig"].is_null());
        assert_eq!(
            w["additionalModelRequestFields"]["thinking"]["type"],
            json!("adaptive")
        );
    }

    #[test]
    fn thinking_keys_with_anthropic_none_field() {
        let cfg = reasoning_cfg("global.anthropic.claude-haiku-5-5", adaptive());
        for path in [OutputPath::ForcedTool, OutputPath::Native] {
            let w = to_wire_json(&build_request(&cfg, &none_after_tool_round(), path).unwrap());
            let a = &w["additionalModelRequestFields"];
            assert_eq!(a["tool_choice"], json!({"type": "none"}));
            assert_eq!(a["thinking"]["type"], json!("adaptive"));
        }
    }

    #[test]
    fn thinking_keys_with_typed_tools() {
        let cfg = reasoning_cfg("global.anthropic.claude-haiku-5-5", adaptive());
        let mut req = plain_text_request();
        req.tools = vec![ToolDef::new("memory", "memory", json!({"type": "object"}))
            .with_provider_types(vec![paigasus_helikon_core::ProviderToolType::new(
                "anthropic",
                "memory_20250818",
            )])];
        let w = to_wire_json(&build_request(&cfg, &req, OutputPath::Native).unwrap());
        let a = &w["additionalModelRequestFields"];
        assert!(a["tools"].is_array());
        assert_eq!(a["thinking"]["type"], json!("adaptive"));
    }

    #[test]
    fn no_setting_gives_main_additional_fields() {
        let cfg = make_cfg("anthropic.claude-sonnet-4-6");
        for req in [plain_text_request(), none_after_tool_round()] {
            for path in [OutputPath::ForcedTool, OutputPath::Native] {
                let p = build_request(&cfg, &req, path).unwrap();
                assert_eq!(p.additional.reasoning, ReasoningFields::default());
            }
        }
    }

    #[test]
    fn snap_adaptive_thinking_fields() {
        let cfg = reasoning_cfg("global.anthropic.claude-sonnet-5-5", adaptive());
        let p = build_request(&cfg, &plain_text_request(), OutputPath::Native).unwrap();
        assert_json_snapshot!(to_wire_json(&p));
    }

    #[test]
    fn snap_enabled_thinking_with_effort_and_beta() {
        let cfg = reasoning_cfg(
            "anthropic.claude-haiku-4-5",
            ReasoningFields {
                thinking: ExtendedThinking::Enabled {
                    budget_tokens: 2048,
                },
                effort: Some(Effort::High),
                anthropic_beta: vec!["interleaved-thinking-2025-05-14".to_owned()],
            },
        );
        let p = build_request(&cfg, &plain_text_request(), OutputPath::Native).unwrap();
        assert_json_snapshot!(to_wire_json(&p));
    }
}
