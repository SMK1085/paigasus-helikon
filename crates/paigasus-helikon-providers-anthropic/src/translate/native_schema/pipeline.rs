//! The closed-schema transform (R2.4). `transform` runs only step 0 so far; the test helper
//! `upto` runs steps 0 and 1.

use serde_json::Value;

use super::error::UnsupportedSchema;
use super::input::check_input;
#[cfg(test)]
use super::input::is_draft07;
#[cfg(test)]
use super::node::{parse, to_value};

/// The transform result (R2.7).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NativeSchema {
    /// The schema to send.
    pub(crate) schema: Value,
    /// Input pointers of the removed unsatisfiable branches, for the `warn!` of step 5.
    pub(crate) removed_branches: Vec<String>,
    /// Input pointers of the free objects that step 8 closed, for its `warn!`.
    pub(crate) closed_free_objects: Vec<String>,
}

/// The lists that the steps collect for the `warn!` lines (R2.7).
#[derive(Debug, Default)]
pub(super) struct Report {
    /// Input pointers of the removed unsatisfiable branches (step 5).
    pub(super) removed_branches: Vec<String>,
    /// Input pointers of the free objects that step 8 closed.
    pub(super) closed_free_objects: Vec<String>,
}

/// Test helper: run the transform up to and including step `last_step`, then serialize.
///
/// Only `last_step == 1` exists so far: step 0 (`check_input`), then step 1 (`parse`) from the
/// root at `#`, then `to_value`. Later tasks add steps 2, 5 and 8.
///
/// # Panics
///
/// Panics for a step that is not implemented yet.
#[cfg(test)]
pub(super) fn upto(schema: &Value, last_step: u8) -> Result<(Value, Report), UnsupportedSchema> {
    check_input(schema)?;
    let root = parse(schema, schema, "#", is_draft07(schema));
    match last_step {
        1 => Ok((to_value(&root), Report::default())),
        _ => panic!("upto: step {last_step} is not implemented"),
    }
}

/// Transform a raw JSON schema into a closed schema.
///
/// # Errors
///
/// Returns [`UnsupportedSchema`] for a schema that native structured output cannot accept.
pub(crate) fn transform(schema: &Value) -> Result<NativeSchema, UnsupportedSchema> {
    check_input(schema)?;
    Ok(NativeSchema {
        schema: schema.clone(),
        removed_branches: vec![],
        closed_free_objects: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transform_returns_the_input_after_step_0() {
        let s = json!({"type":"object","properties":{"a":{"type":"string"}}});
        let out = transform(&s).unwrap();
        assert_eq!(
            out,
            NativeSchema {
                schema: s,
                removed_branches: vec![],
                closed_free_objects: vec![]
            }
        );
    }

    #[test]
    fn upto_step_1_checks_then_normalizes() {
        let (v, report) = upto(
            &json!({"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object",
                "properties":{"a":{"type":"integer","minimum":0},"b":{"oneOf":[{"type":"null"}]}},
                "$defs":{"A":{"type":"string"}}}),
            1,
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"type":"object","properties":{"a":{"type":"integer"},"b":{"anyOf":[{"type":"null"}]}}})
        );
        assert!(report.removed_branches.is_empty() && report.closed_free_objects.is_empty());
        let e = upto(&json!({"type":"object","additionalProperties":true}), 1).unwrap_err();
        assert_eq!(e.keyword, "additionalProperties");
    }

    #[test]
    fn transform_gives_the_step_0_error() {
        let e = transform(&json!({"type":"object","additionalProperties":true})).unwrap_err();
        assert_eq!(
            (e.keyword, e.pointer.as_str()),
            ("additionalProperties", "#")
        );
    }
}
