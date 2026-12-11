//! The closed-schema transform (R2.4). `transform` runs only step 0 so far; the test helper
//! `upto` runs steps 0 to 5.

use serde_json::Value;

#[cfg(test)]
use super::distribute::normalize;
#[cfg(test)]
use super::error::Budget;
use super::error::UnsupportedSchema;
use super::input::check_input;
#[cfg(test)]
use super::input::is_draft07;
#[cfg(test)]
use super::merge::merge_all_of;
#[cfg(test)]
use super::node::{parse, to_value};
#[cfg(test)]
use super::refs::{finish, Defs};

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
/// `last_step == 1` runs step 0 (`check_input`), then step 1 (`parse`) from the root at `#`, then
/// `to_value`. `last_step == 2` also runs step 3 (`merge_all_of`, bottom-up) and then step 2
/// (`finish`), and writes the kept entries under the root; its report is empty. The `$ref`
/// targets that it reads come from the `Defs` cache, so they are already normalized (steps 3 and
/// 5), while the root has only step 3. `last_step == 5`
/// runs steps 3 and 5 to a fixpoint (`normalize`) in place of `merge_all_of`, and its report has
/// the removed branches of the root and of the `$ref` targets. Later tasks add step 8.
///
/// # Panics
///
/// Panics for a step that is not implemented yet.
#[cfg(test)]
pub(super) fn upto(schema: &Value, last_step: u8) -> Result<(Value, Report), UnsupportedSchema> {
    check_input(schema)?;
    let draft07 = is_draft07(schema);
    let root = parse(schema, schema, "#", draft07);
    match last_step {
        1 => Ok((to_value(&root), Report::default())),
        2 | 5 => {
            let mut defs = Defs::new(schema, draft07);
            let mut budget = Budget::new();
            let mut report = Report::default();
            let root = if last_step == 2 {
                merge_all_of(root, &mut defs, &mut budget)?
            } else {
                normalize(root, &mut defs, &mut budget, &mut report)?
            };
            let (root, kept) = finish(root, &mut defs, &mut budget)?;
            let mut v = to_value(&root);
            if !kept.entries.is_empty() {
                let entries = kept
                    .entries
                    .iter()
                    .map(|(name, n)| (name.clone(), to_value(n)))
                    .collect();
                if let Value::Object(m) = &mut v {
                    m.insert(kept.keyword.into(), Value::Object(entries));
                }
            }
            if last_step == 5 {
                report
                    .removed_branches
                    .extend(defs.take_report().removed_branches);
            }
            Ok((v, report))
        }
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
