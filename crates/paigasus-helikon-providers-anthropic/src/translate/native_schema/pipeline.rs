//! The closed-schema transform (R2.4). Only step 0 runs so far.

use serde_json::Value;

use super::error::UnsupportedSchema;
use super::input::check_input;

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
    fn transform_gives_the_step_0_error() {
        let e = transform(&json!({"type":"object","additionalProperties":true})).unwrap_err();
        assert_eq!(
            (e.keyword, e.pointer.as_str()),
            ("additionalProperties", "#")
        );
    }
}
