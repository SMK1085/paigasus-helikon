//! Map from the tool names that Nova 1 returns to the names the caller declared.
//!
//! Nova 1 models remove leading underscores from tool names (SMA-877). This map
//! restores the declared name when the model returns the stripped name.
//!
//! The same models also remove leading underscores from top-level argument
//! names (SMA-881). [`ArgNameRestore`] restores the declared argument names.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use aws_sdk_bedrockruntime::types::{Tool, ToolInputSchema};
use paigasus_helikon_core::ModelError;
use serde_json::value::RawValue;
use serde_json::Value;

use crate::document::document_to_value;
use crate::family::strips_leading_underscores;
use crate::translate::tools::SYNTHESIZED_TOOL_NAME;

/// Maps a stripped tool name to the declared tool name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ToolNameRestore {
    /// Stripped name to declared name. Only names with a leading underscore.
    map: HashMap<String, String>,
}

impl ToolNameRestore {
    /// Build the map for one request.
    ///
    /// The map is empty when the model does not remove leading underscores.
    /// Returns an error when two different declared names are equal after the
    /// leading underscores are removed.
    /// The error names the first name in request order whose stripped form
    /// was already seen. It also names the earlier name that has that form.
    pub(crate) fn for_request<'a>(
        model_id: &str,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, ModelError> {
        if !strips_leading_underscores(model_id) {
            return Ok(Self::default());
        }
        let mut seen: HashMap<&'a str, &'a str> = HashMap::new();
        for name in names {
            let stripped = name.trim_start_matches('_');
            match seen.get(stripped) {
                Some(first) if *first != name => {
                    return Err(ModelError::Other(anyhow::anyhow!(
                        "tool names '{first}' and '{name}' are equal without their leading underscores. \
                         Nova 1 models remove leading underscores from tool names, so the model cannot tell these tools apart. \
                         Rename one of the tools."
                    )));
                }
                Some(_) => {}
                None => {
                    seen.insert(stripped, name);
                }
            }
        }
        let map = seen
            .into_iter()
            .filter(|(_, declared)| declared.starts_with('_'))
            .map(|(stripped, declared)| (stripped.to_owned(), declared.to_owned()))
            .collect();
        Ok(Self { map })
    }

    /// Return the declared name for a returned name, if the map has one.
    pub(crate) fn restore(&self, returned: &str) -> Option<&str> {
        self.map.get(returned).map(String::as_str)
    }

    /// Return `true` when the map has no entry.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Build a map from `(stripped, declared)` pairs.
    #[cfg(test)]
    pub(crate) fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        Self {
            map: pairs
                .iter()
                .map(|(s, d)| ((*s).to_owned(), (*d).to_owned()))
                .collect(),
        }
    }
}

/// The name maps for one request.
///
/// It holds the tool-name map and the argument-name maps. The argument maps
/// are keyed by the declared tool name. Only a non-empty map is stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NameRestore {
    /// Stripped tool name to declared tool name.
    tools: ToolNameRestore,
    /// Declared tool name to the argument-name map of that tool.
    args: HashMap<String, ArgNameRestore>,
}

impl NameRestore {
    /// Build the maps for one request.
    pub(crate) fn new(tools: ToolNameRestore, args: HashMap<String, ArgNameRestore>) -> Self {
        Self { tools, args }
    }

    /// Return the declared tool name for a returned tool name, if the map has one.
    pub(crate) fn restore_tool(&self, returned: &str) -> Option<&str> {
        self.tools.restore(returned)
    }

    /// Return the argument-name map of a declared tool.
    ///
    /// `Some` means that the tool has at least one underscore-led argument.
    pub(crate) fn args_for(&self, declared_tool: &str) -> Option<&ArgNameRestore> {
        self.args.get(declared_tool)
    }

    /// Return `true` when no tool-name map and no argument-name map has an entry.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.args.is_empty()
    }

    /// Build the maps from `(stripped, declared)` tool pairs and argument maps.
    #[cfg(test)]
    pub(crate) fn from_parts(tools: &[(&str, &str)], args: Vec<(&str, ArgNameRestore)>) -> Self {
        Self {
            tools: ToolNameRestore::from_pairs(tools),
            args: args.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
        }
    }
}

/// Maps stripped top-level argument names to the declared argument names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ArgNameRestore {
    /// All declared top-level names.
    declared: BTreeSet<String>,
    /// Stripped name to declared name. Only declared names with a leading underscore.
    map: BTreeMap<String, String>,
}

impl ArgNameRestore {
    /// Build the map from the top-level `properties` of a JSON schema.
    ///
    /// `label` names the tool or schema in the error text. A schema without an
    /// object `properties` gives an empty map. Returns an error when two
    /// declared names are equal without their leading underscores. The error
    /// names the pair in sorted order.
    pub(crate) fn from_schema(label: &str, schema: &Value) -> Result<Self, ModelError> {
        let Some(props) = schema.get("properties").and_then(Value::as_object) else {
            return Ok(Self::default());
        };
        let declared: BTreeSet<String> = props.keys().cloned().collect();
        let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
        let mut map = BTreeMap::new();
        for name in &declared {
            let stripped = name.trim_start_matches('_');
            if let Some(first) = seen.get(stripped) {
                return Err(ModelError::Other(anyhow::anyhow!(
                    "{label}: the top-level argument names '{first}' and '{name}' are equal without their leading underscores. \
                     Nova 1 models remove leading underscores from top-level argument names, so the model cannot tell these arguments apart. \
                     Rename one of the arguments."
                )));
            }
            seen.insert(stripped, name);
            if name.starts_with('_') {
                map.insert(stripped.to_owned(), name.clone());
            }
        }
        Ok(Self { declared, map })
    }

    /// Return `true` when no declared name starts with an underscore.
    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Return the declared name that `key` can restore to, with its underscore count.
    ///
    /// The key must be undeclared. Its stripped form must be in the map. The
    /// declared name must be absent from `present`. The key must have fewer
    /// leading underscores than the declared name.
    fn candidate<'a>(
        &'a self,
        key: &str,
        present: &dyn Fn(&str) -> bool,
    ) -> Option<(&'a str, usize)> {
        if self.declared.contains(key) {
            return None;
        }
        let stripped = key.trim_start_matches('_');
        let declared = self.map.get(stripped)?;
        let underscores = key.len() - stripped.len();
        let declared_underscores = declared.len() - declared.trim_start_matches('_').len();
        if underscores >= declared_underscores || present(declared) {
            return None;
        }
        Some((declared.as_str(), underscores))
    }

    /// Rename the stripped top-level keys of a JSON object text.
    ///
    /// A key is renamed when it is not declared and its stripped form is in the
    /// map. The declared name must not be a key of the object. The key must
    /// have fewer leading underscores than the declared name, because Nova 1
    /// only removes underscores.
    /// Each declared name is the target of one rename only. When two keys map
    /// to the same declared name, the key with the fewest leading underscores
    /// wins. The other key keeps its own name.
    /// Returns `None` when the text is not a JSON object, a member name occurs
    /// twice at the top level, or no key changed.
    /// In a renamed object the keys come out sorted, and every value keeps its exact text.
    pub(crate) fn restore(&self, input: &str) -> Option<String> {
        if self.map.is_empty() {
            return None;
        }
        let pairs = serde_json::from_str::<Members>(input).ok()?.0;
        let mut obj: BTreeMap<String, Box<RawValue>> = BTreeMap::new();
        for (key, value) in pairs {
            if obj.insert(key, value).is_some() {
                return None;
            }
        }
        let present = |name: &str| obj.contains_key(name);
        // Nova 1 removes all leading underscores, so the key with the fewest
        // leading underscores is the expected one for a declared name.
        // Choose one winner key per declared name before the rename pass.
        let mut winners: HashMap<&str, (&str, usize)> = HashMap::new();
        for key in obj.keys() {
            let Some((declared, underscores)) = self.candidate(key, &present) else {
                continue;
            };
            let better = winners
                .get(declared)
                .is_none_or(|(_, best)| underscores < *best);
            if better {
                winners.insert(declared, (key.as_str(), underscores));
            }
        }
        let mut changed = false;
        let mut out: BTreeMap<String, Box<RawValue>> = BTreeMap::new();
        for (key, value) in obj.iter() {
            let new_key = self.candidate(key, &present).filter(|(declared, _)| {
                winners
                    .get(declared)
                    .is_some_and(|(winner, _)| *winner == key.as_str())
            });
            match new_key {
                Some((declared, _)) => {
                    changed = true;
                    out.insert(declared.to_owned(), value.clone());
                }
                None => {
                    out.insert(key.clone(), value.clone());
                }
            }
        }
        if !changed {
            return None;
        }
        serde_json::to_string(&out).ok()
    }

    /// Build the maps for all tools of one request, keyed by tool name.
    ///
    /// The result is empty when the model does not remove leading underscores.
    /// A tool with no underscore-led argument has no entry.
    pub(crate) fn for_tools(
        model_id: &str,
        tools: &[Tool],
        format_name: Option<&str>,
    ) -> Result<HashMap<String, Self>, ModelError> {
        let mut out = HashMap::new();
        if !strips_leading_underscores(model_id) {
            return Ok(out);
        }
        for tool in tools {
            let Tool::ToolSpec(spec) = tool else { continue };
            let Some(ToolInputSchema::Json(doc)) = spec.input_schema() else {
                continue;
            };
            let name = spec.name();
            let label = if name == SYNTHESIZED_TOOL_NAME {
                format!(
                    "structured-output schema '{}'",
                    format_name.unwrap_or("json_object")
                )
            } else {
                format!("tool '{name}'")
            };
            let restore = Self::from_schema(&label, &document_to_value(doc))?;
            if !restore.is_empty() {
                out.insert(name.to_owned(), restore);
            }
        }
        Ok(out)
    }
}

/// The members of a JSON object in text order, with duplicate names kept.
struct Members(Vec<(String, Box<RawValue>)>);

impl<'de> serde::Deserialize<'de> for Members {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Members;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> Result<Members, A::Error> {
                let mut out = Vec::new();
                while let Some(pair) = m.next_entry::<String, Box<RawValue>>()? {
                    out.push(pair);
                }
                Ok(Members(out))
            }
        }
        d.deserialize_map(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_sdk_bedrockruntime::types::ToolSpecification;

    const NOVA_PRO: &str = "eu.amazon.nova-pro-v1:0";

    fn err_text(names: &[&str]) -> String {
        ToolNameRestore::for_request(NOVA_PRO, names.iter().copied())
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn nova_1_maps_a_leading_underscore_name() {
        let r = ToolNameRestore::for_request(NOVA_PRO, ["_x_tool", "plain"]).unwrap();
        assert_eq!(r.restore("x_tool"), Some("_x_tool"));
        assert_eq!(r.restore("plain"), None);
        assert_eq!(r.restore("_x_tool"), None);
    }

    #[test]
    fn all_leading_underscores_are_removed_and_trailing_ones_kept() {
        let r = ToolNameRestore::for_request(NOVA_PRO, ["__a__"]).unwrap();
        assert_eq!(r.restore("a__"), Some("__a__"));
        assert_eq!(r.restore("_a__"), None);
    }

    #[test]
    fn collision_names_both_tools_and_the_cause() {
        let m = err_text(&["x", "_x"]);
        assert!(m.contains("'x'"), "{m}");
        assert!(m.contains("'_x'"), "{m}");
        assert!(m.contains("leading underscores"), "{m}");
    }

    #[test]
    fn collision_between_two_underscore_forms() {
        let m = err_text(&["_x", "__x"]);
        assert!(m.contains("'_x'") && m.contains("'__x'"), "{m}");
    }

    #[test]
    fn three_colliding_names_give_the_first_pair() {
        let m = err_text(&["a", "_b", "_a", "__a"]);
        assert!(m.contains("'a'") && m.contains("'_a'"), "{m}");
        assert!(!m.contains("'__a'"), "{m}");
    }

    #[test]
    fn repeat_name_before_its_underscore_form_gives_that_pair() {
        let m = err_text(&["_x", "_x", "x"]);
        assert!(m.contains("'_x' and 'x'"), "{m}");
    }

    #[test]
    fn repeat_name_before_its_plain_form_gives_that_pair() {
        let m = err_text(&["x", "x", "_x"]);
        assert!(m.contains("'x' and '_x'"), "{m}");
    }

    #[test]
    fn equal_declared_names_are_not_a_collision() {
        assert!(ToolNameRestore::for_request(NOVA_PRO, ["_x", "_x"]).is_ok());
    }

    #[test]
    fn not_nova_1_gives_an_empty_map_and_no_error() {
        for id in [
            "global.amazon.nova-2-lite-v1:0",
            "eu.anthropic.claude-sonnet-4-6",
            "arn:aws:bedrock:eu-central-1:123456789012:application-inference-profile/abc123",
        ] {
            let r = ToolNameRestore::for_request(id, ["x", "_x"]).unwrap();
            assert!(r.is_empty(), "{id}");
        }
    }

    #[test]
    fn only_underscores_name_maps_from_empty() {
        let r = ToolNameRestore::for_request(NOVA_PRO, ["_"]).unwrap();
        assert_eq!(r.restore(""), Some("_"));
    }

    fn args(schema: Value) -> ArgNameRestore {
        ArgNameRestore::from_schema("tool 't'", &schema).unwrap()
    }
    fn props(names: &[&str]) -> Value {
        let mut p = serde_json::Map::new();
        for n in names {
            p.insert((*n).into(), serde_json::json!({"type":"string"}));
        }
        serde_json::json!({"type":"object","properties":p})
    }
    fn parsed(s: Option<String>) -> Value {
        serde_json::from_str(&s.expect("renamed")).unwrap()
    }
    fn spec(name: &str, schema: &Value) -> Tool {
        Tool::ToolSpec(
            ToolSpecification::builder()
                .name(name)
                .input_schema(ToolInputSchema::Json(crate::document::value_to_document(
                    schema,
                )))
                .build()
                .unwrap(),
        )
    }

    #[test]
    fn restore_renames_a_stripped_top_level_key() {
        assert_eq!(
            parsed(args(props(&["_id", "name"])).restore(r#"{"id":1,"name":"a"}"#)),
            serde_json::json!({"_id":1,"name":"a"})
        );
    }
    #[test]
    fn restore_keeps_value_text_when_renaming() {
        let out = args(props(&["_id", "n"]))
            .restore(r#"{"id":"a","n":18446744073709551617,"f":4.50}"#)
            .expect("the id key is renamed");
        assert!(out.contains("18446744073709551617"), "{out}");
        assert!(out.contains("4.50"), "{out}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let obj = v.as_object().unwrap();
        assert!(obj.contains_key("_id"));
        assert!(!obj.contains_key("id"));
    }
    #[test]
    fn restore_keeps_key_when_declared_name_present() {
        assert_eq!(args(props(&["_id"])).restore(r#"{"id":1,"_id":2}"#), None);
    }
    #[test]
    fn restore_returns_none_when_nothing_changes() {
        let a = args(props(&["_id", "name"]));
        assert_eq!(a.restore(r#"{"name":"a","other":4.50}"#), None);
        assert_eq!(a.restore(r#"{"_id":"x"}"#), None);
    }
    #[test]
    fn restore_matches_any_count_of_removed_underscores() {
        assert_eq!(
            parsed(args(props(&["__x"])).restore(r#"{"x":1}"#)),
            serde_json::json!({"__x":1})
        );
        assert_eq!(
            parsed(args(props(&["__x"])).restore(r#"{"_x":1}"#)),
            serde_json::json!({"__x":1})
        );
    }
    #[test]
    fn restore_does_not_map_two_keys_to_one_name() {
        let out = parsed(args(props(&["__id"])).restore(r#"{"id":1,"_id":2}"#));
        let obj = out.as_object().unwrap();
        assert_eq!(obj.len(), 2, "{out}");
        assert_eq!(obj["__id"], 1, "{out}");
        assert_eq!(obj["_id"], 2, "{out}");
    }
    #[test]
    fn restore_prefers_the_key_with_fewest_underscores() {
        assert_eq!(
            parsed(args(props(&["___id"])).restore(r#"{"__id":"other","id":"abc-1"}"#)),
            serde_json::json!({"___id":"abc-1","__id":"other"})
        );
    }
    #[test]
    fn restore_does_not_rename_a_key_with_more_underscores() {
        assert_eq!(args(props(&["_id"])).restore(r#"{"__id":"extra"}"#), None);
    }
    #[test]
    fn restore_maps_a_partly_stripped_key() {
        let a = args(props(&["__x"]));
        assert_eq!(
            parsed(a.restore(r#"{"_x":1}"#)),
            serde_json::json!({"__x":1})
        );
        assert_eq!(
            parsed(a.restore(r#"{"x":1}"#)),
            serde_json::json!({"__x":1})
        );
    }
    #[test]
    fn restore_leaves_objects_with_duplicate_keys_unchanged() {
        assert_eq!(
            args(props(&["_id"])).restore(r#"{"id":"a","n":1,"n":2}"#),
            None
        );
    }
    #[test]
    fn restore_leaves_invalid_json_and_arrays() {
        let a = args(props(&["_id"]));
        assert_eq!(a.restore(r#"{"id":"#), None);
        assert_eq!(a.restore(r#"[{"id":1}]"#), None);
    }
    #[test]
    fn restore_renames_only_the_top_level() {
        assert_eq!(
            parsed(args(props(&["_meta"])).restore(r#"{"meta":{"_k":1,"k":2}}"#)),
            serde_json::json!({"_meta":{"_k":1,"k":2}})
        );
    }
    #[test]
    fn nested_underscore_names_are_not_in_the_map() {
        let s = serde_json::json!({"type":"object","properties":{"meta":{"type":"object","properties":{"_k":{"type":"string"}}},"tags":{"type":"array","items":{"type":"object","properties":{"_v":{"type":"string"}}}}}});
        assert!(args(s).is_empty());
    }
    #[test]
    fn schema_without_properties_gives_empty_map() {
        assert!(args(serde_json::json!({"type":"object"})).is_empty());
    }
    #[test]
    fn collision_names_label_both_properties_and_cause() {
        for (names, a, b) in [(["id", "_id"], "_id", "id"), (["_x", "__x"], "__x", "_x")] {
            let m = ArgNameRestore::from_schema("tool 'lookup'", &props(&names))
                .unwrap_err()
                .to_string();
            assert!(m.contains("tool 'lookup'"), "{m}");
            assert!(m.contains(&format!("'{a}' and '{b}'")), "{m}");
            assert!(
                m.contains(
                    "Nova 1 models remove leading underscores from top-level argument names"
                ),
                "{m}"
            );
        }
    }
    #[test]
    fn for_tools_labels_the_structured_output_schema() {
        let tools = [spec(SYNTHESIZED_TOOL_NAME, &props(&["id", "_id"]))];
        let m = ArgNameRestore::for_tools(NOVA_PRO, &tools, Some("City"))
            .unwrap_err()
            .to_string();
        assert!(m.contains("structured-output schema 'City'"), "{m}");
    }
    #[test]
    fn for_tools_keys_by_spec_name_and_skips_empty() {
        let tools = [
            spec("_x_tool", &props(&["_id"])),
            spec("plain", &props(&["a"])),
        ];
        let m = ArgNameRestore::for_tools(NOVA_PRO, &tools, None).unwrap();
        assert_eq!(m.len(), 1);
        assert!(m.contains_key("_x_tool"));
    }
    #[test]
    fn not_nova_1_gives_empty_maps_and_no_error() {
        let tools = [spec("t", &props(&["id", "_id"]))];
        for id in [
            "global.amazon.nova-2-lite-v1:0",
            "eu.anthropic.claude-sonnet-4-6",
            "arn:aws:bedrock:eu-central-1:123456789012:application-inference-profile/abc123",
        ] {
            assert!(
                ArgNameRestore::for_tools(id, &tools, None)
                    .unwrap()
                    .is_empty(),
                "{id}"
            );
        }
    }
}
