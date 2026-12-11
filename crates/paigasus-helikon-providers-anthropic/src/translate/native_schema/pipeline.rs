//! The closed-schema transform (R2.4). `transform` runs steps 0 to 8 so far; the test helper
//! `upto` runs steps 0 to 1, 2, 5 or 8.

use serde_json::Value;

use super::close::{close, Position};
use super::distribute::normalize;
use super::error::Budget;
use super::error::UnsupportedSchema;
use super::input::check_input;
use super::input::is_draft07;
#[cfg(test)]
use super::merge::merge_all_of;
use super::node::{parse, to_value, Node};
use super::refs::{finish, Defs, Kept};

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
/// the removed branches of the root and of the `$ref` targets. `last_step == 8` is the path of
/// [`transform`]: it also runs steps 6 to 8 (`close`) on the root and on each kept entry.
///
/// # Panics
///
/// Panics for a step that is not implemented yet.
#[cfg(test)]
pub(super) fn upto(schema: &Value, last_step: u8) -> Result<(Value, Report), UnsupportedSchema> {
    match last_step {
        1 => {
            check_input(schema)?;
            let root = parse(schema, schema, "#", is_draft07(schema));
            Ok((to_value(&root), Report::default()))
        }
        2 => {
            check_input(schema)?;
            let draft07 = is_draft07(schema);
            let root = parse(schema, schema, "#", draft07);
            let mut defs = Defs::new(schema, draft07);
            let mut budget = Budget::new();
            let root = merge_all_of(root, &mut defs, &mut budget)?;
            let (root, kept) = finish(root, &mut defs, &mut budget)?;
            Ok((serialize(&root, &kept), Report::default()))
        }
        5 | 8 => steps(schema, last_step == 8),
        _ => panic!("upto: step {last_step} is not implemented"),
    }
}

/// Steps 0 to 5 and step 2, then steps 6 to 8 when `close_objects` is `true`. Serialize the root
/// with its kept entries.
fn steps(schema: &Value, close_objects: bool) -> Result<(Value, Report), UnsupportedSchema> {
    check_input(schema)?;
    let draft07 = is_draft07(schema);
    let root = parse(schema, schema, "#", draft07);
    let mut defs = Defs::new(schema, draft07);
    let mut budget = Budget::new();
    let mut report = Report::default();
    let root = normalize(root, &mut defs, &mut budget, &mut report)?;
    let (mut root, mut kept) = finish(root, &mut defs, &mut budget)?;
    report
        .removed_branches
        .extend(defs.take_report().removed_branches);
    if close_objects {
        // Step 8 reports its own removed branches after those of step 5.
        let mut closed = Report::default();
        root = close(root, Position::Root, &mut closed)?;
        for entry in kept.entries.values_mut() {
            let e = std::mem::replace(entry, Node::never("#"));
            *entry = close(e, Position::Entry, &mut closed)?;
        }
        for p in closed.removed_branches {
            if !report.removed_branches.contains(&p) {
                report.removed_branches.push(p);
            }
        }
        report.closed_free_objects = closed.closed_free_objects;
    }
    Ok((serialize(&root, &kept), report))
}

/// Serialize `root` and write the kept entries under it.
fn serialize(root: &Node, kept: &Kept) -> Value {
    let mut v = to_value(root);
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
    v
}

/// Transform a raw JSON schema into a closed schema.
///
/// # Errors
///
/// Returns [`UnsupportedSchema`] for a schema that native structured output cannot accept.
pub(crate) fn transform(schema: &Value) -> Result<NativeSchema, UnsupportedSchema> {
    let (schema, report) = steps(schema, true)?;
    Ok(NativeSchema {
        schema,
        removed_branches: report.removed_branches,
        closed_free_objects: report.closed_free_objects,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transform_runs_steps_0_to_8() {
        let s = json!({"type":"object","properties":{"a":{"type":"string"}}});
        let out = transform(&s).unwrap();
        assert_eq!(
            out,
            NativeSchema {
                schema: json!({"type":"object","properties":{"a":{"type":"string"}},
                    "additionalProperties":false}),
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
