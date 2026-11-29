//! Map from the tool names that Nova 1 returns to the names the caller declared.
//!
//! Nova 1 models remove leading underscores from tool names (SMA-877). This map
//! restores the declared name when the model returns the stripped name.

use std::collections::HashMap;

use paigasus_helikon_core::ModelError;

use crate::family::strips_leading_underscores;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
