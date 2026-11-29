//! The private `data` shapes of the `ProviderData` parts and events.
//!
//! The stream writes these shapes under [`PROVIDER_DATA_KEY`]. The shapes are
//! private to this crate and can change. A host must not parse them.

use aws_sdk_bedrockruntime::types::{ContentBlock, ReasoningContentBlock, ReasoningTextBlock};
use aws_smithy_types::Blob;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use paigasus_helikon_core::{ContentPart, ModelEvent};
use serde::{Deserialize, Serialize};

use crate::PROVIDER_DATA_KEY;

/// One reasoning block of a response, as Bedrock sent it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ReasoningBlock {
    /// A reasoning text block with its text and its signature.
    ReasoningText {
        /// The joined reasoning text. It can be empty.
        text: String,
        /// The signature that Bedrock checks on a later request.
        signature: String,
    },
    /// A redacted reasoning block with its opaque bytes.
    Redacted {
        /// The opaque bytes, as standard base64 with padding.
        data: String,
    },
}

impl ReasoningBlock {
    /// Make a redacted block from the bytes that Bedrock sent.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn redacted(bytes: &[u8]) -> Self {
        Self::Redacted {
            data: STANDARD.encode(bytes),
        }
    }

    /// A block is valid when Bedrock can check it on a later request.
    ///
    /// A reasoning text block needs a non-empty signature. Its text can be
    /// empty. A redacted block needs data that decodes to at least one byte.
    pub(crate) fn is_valid(&self) -> bool {
        match self {
            Self::ReasoningText { signature, .. } => !signature.is_empty(),
            Self::Redacted { data } => STANDARD.decode(data).is_ok_and(|b| !b.is_empty()),
        }
    }

    /// The block type, for log lines.
    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            Self::ReasoningText { .. } => "reasoning_text",
            Self::Redacted { .. } => "redacted",
        }
    }

    /// The block in its request form.
    ///
    /// The form holds only the known fields of the block. Returns `None`
    /// when the SDK block does not build or the data does not decode.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn to_content_block(&self) -> Option<ContentBlock> {
        let block = match self {
            Self::ReasoningText { text, signature } => ReasoningContentBlock::ReasoningText(
                ReasoningTextBlock::builder()
                    .text(text)
                    .signature(signature)
                    .build()
                    .ok()?,
            ),
            Self::Redacted { data } => {
                ReasoningContentBlock::RedactedContent(Blob::new(STANDARD.decode(data).ok()?))
            }
        };
        Some(ContentBlock::ReasoningContent(block))
    }
}

/// The `data` of one `ProviderData` part or event of this crate.
///
/// `index` is the Bedrock content-block index in the response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum BedrockData {
    /// A reasoning block.
    Block {
        /// The content-block index of the block.
        index: u32,
        /// The block itself.
        block: ReasoningBlock,
    },
    /// The position of one text block of the response.
    Text {
        /// The content-block index of the text block.
        index: u32,
        /// The UTF-8 byte length of the text of the block.
        bytes: u64,
    },
    /// The position of a tool-use block.
    ToolUse {
        /// The content-block index of the tool-use block.
        index: u32,
    },
}

impl BedrockData {
    /// Make the `ModelEvent` that carries this data.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn into_event(self, call_id: Option<String>) -> ModelEvent {
        ModelEvent::ProviderData {
            provider: PROVIDER_DATA_KEY.to_owned(),
            call_id,
            data: serde_json::to_value(self).expect("BedrockData serializes"),
        }
    }
}

/// Read the data of one part of this crate.
///
/// Returns `None` with no log for a part that is not `ProviderData` or that
/// has the key of another provider. Returns `None` with a debug log for a part
/// with this key that does not parse, or that holds a block that is not valid.
/// The log never holds the content of the part.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn from_part(part: &ContentPart) -> Option<(BedrockData, Option<&str>)> {
    let ContentPart::ProviderData {
        provider,
        call_id,
        data,
    } = part
    else {
        return None;
    };
    if provider != PROVIDER_DATA_KEY {
        return None;
    }
    // The parse error is not logged, because it can hold a value of the data.
    let Ok(parsed) = BedrockData::deserialize(data) else {
        tracing::debug!(
            target: "paigasus::bedrock::translate",
            "skipping bedrock provider data that does not parse",
        );
        return None;
    };
    if let BedrockData::Block { index, block } = &parsed {
        if !block.is_valid() {
            tracing::debug!(
                target: "paigasus::bedrock::translate",
                index = *index,
                block_type = block.type_name(),
                "skipping bedrock reasoning block that is not valid",
            );
            return None;
        }
    }
    Some((parsed, call_id.as_deref()))
}

/// Make a `ProviderData` part of this crate (test helper).
#[cfg(test)]
#[allow(dead_code)] // Task 7 uses it.
pub(crate) fn part(data: BedrockData, call_id: Option<&str>) -> ContentPart {
    ContentPart::ProviderData {
        provider: PROVIDER_DATA_KEY.to_owned(),
        call_id: call_id.map(str::to_owned),
        data: serde_json::to_value(data).expect("BedrockData serializes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text_block(signature: &str) -> ReasoningBlock {
        ReasoningBlock::ReasoningText {
            text: String::new(),
            signature: signature.to_owned(),
        }
    }

    fn raw(data: serde_json::Value) -> ContentPart {
        ContentPart::ProviderData {
            provider: PROVIDER_DATA_KEY.to_owned(),
            call_id: None,
            data,
        }
    }

    #[test]
    fn data_serializes_to_the_documented_shapes() {
        let a = BedrockData::Block {
            index: 0,
            block: text_block("SIG_FAKE_1"),
        };
        assert_eq!(
            serde_json::to_value(a).unwrap(),
            json!({"kind":"block","index":0,"block":{"type":"reasoning_text","text":"","signature":"SIG_FAKE_1"}})
        );
        let b = BedrockData::Block {
            index: 1,
            block: ReasoningBlock::redacted(b"FAKE_REDACTED_1"),
        };
        assert_eq!(
            serde_json::to_value(b).unwrap(),
            json!({"kind":"block","index":1,"block":{"type":"redacted","data":"RkFLRV9SRURBQ1RFRF8x"}})
        );
        assert_eq!(
            serde_json::to_value(BedrockData::Text { index: 2, bytes: 5 }).unwrap(),
            json!({"kind":"text","index":2,"bytes":5})
        );
        assert_eq!(
            serde_json::to_value(BedrockData::ToolUse { index: 3 }).unwrap(),
            json!({"kind":"tool_use","index":3})
        );
    }

    #[test]
    fn text_position_without_bytes_does_not_parse() {
        assert!(from_part(&raw(json!({"kind":"text","index":1}))).is_none());
    }

    #[test]
    fn unknown_field_still_parses() {
        let part = raw(json!({"kind":"tool_use","index":3,"family":"x"}));
        let (data, _) = from_part(&part).expect("parses");
        assert_eq!(data, BedrockData::ToolUse { index: 3 });
    }

    #[test]
    fn index_outside_u32_does_not_parse() {
        for index in [json!(4294967296u64), json!(-1)] {
            assert!(from_part(&raw(json!({"kind":"tool_use","index":index}))).is_none());
        }
    }

    #[test]
    fn is_valid_needs_a_signature_or_bytes() {
        assert!(!text_block("").is_valid());
        assert!(text_block("SIG_FAKE_1").is_valid());
        let red = |d: &str| ReasoningBlock::Redacted { data: d.to_owned() };
        assert!(!red("").is_valid());
        assert!(!red("@@@").is_valid());
        assert!(red("RkFL").is_valid());
    }

    #[test]
    fn foreign_key_gives_none() {
        let part = ContentPart::ProviderData {
            provider: "anthropic".to_owned(),
            call_id: None,
            data: json!({"kind":"tool_use","index":3}),
        };
        assert!(from_part(&part).is_none());
    }

    #[test]
    fn into_event_uses_the_carrier_key_and_call_id() {
        let event = BedrockData::ToolUse { index: 3 }.into_event(Some("t1".into()));
        match event {
            ModelEvent::ProviderData {
                provider, call_id, ..
            } => {
                assert_eq!(provider, "bedrock");
                assert_eq!(call_id.as_deref(), Some("t1"));
            }
            _ => panic!("expected a ProviderData event"),
        }
    }

    #[test]
    fn to_content_block_rebuilds_known_fields() {
        let Some(ContentBlock::ReasoningContent(ReasoningContentBlock::ReasoningText(t))) =
            text_block("SIG_FAKE_1").to_content_block()
        else {
            panic!("expected reasoning text");
        };
        assert_eq!(t.text(), "");
        assert_eq!(t.signature(), Some("SIG_FAKE_1"));
        let Some(ContentBlock::ReasoningContent(ReasoningContentBlock::RedactedContent(b))) =
            ReasoningBlock::redacted(b"FAKE_REDACTED_1").to_content_block()
        else {
            panic!("expected redacted content");
        };
        assert_eq!(b.as_ref(), b"FAKE_REDACTED_1");
    }

    #[test]
    fn provider_data_key_is_bedrock() {
        assert_eq!(crate::PROVIDER_DATA_KEY, "bedrock");
    }
}
